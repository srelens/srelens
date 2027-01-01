//! The one place this app reaches the service layer.
//!
//! **The registry is the desktop host's own.** Every capability the Tauri app
//! serves its WebView is called here in process, so a list, a setting or an
//! action behaves the same in both apps while both ship (#1172).
//!
//! **kube-rs needs a tokio reactor and GPUI has its own executor.** One tokio
//! runtime is built at startup and every call is spawned onto it; what comes
//! back is the join handle, an ordinary future any executor can await. State
//! is then changed on GPUI's foreground, never from a tokio thread.

use std::future::Future;
use std::sync::Arc;

use serde_json::{json, Map, Value};
use srelens_capability::{CapabilityError, Registry};
use srelens_kube::contexts::{ContextDto, ListContextsOut};

use crate::kinds::{self, Kind};

/// What `answer` says it could not list, each as a reader names it with
/// why: the access capabilities answer with what they could read, and an
/// `unread` of the kinds they could not. Such an answer is not all there is.
pub fn gaps(answer: &Value) -> Vec<(String, String)> {
    let unread = answer["unread"].as_array().into_iter().flatten();
    let gap = |unread: &Value| {
        let said = |key: &str| unread[key].as_str().unwrap_or_default();
        let places = unread["namespaces"].as_array().into_iter().flatten();
        let places = places.filter_map(Value::as_str).map(String::from);
        let places: Vec<String> = places.collect();
        let what = match places[..] {
            [] => format!("the {}s", said("kind")),
            _ => format!("the {}s in {}", said("kind"), phrase(&places)),
        };
        (what, said("reason").to_string())
    };
    unread.map(gap).collect()
}

/// How `namespaces` are named in a sentence: the current app's
/// `namespacePhrase`. A few are all named, and of many the first few.
pub fn phrase(namespaces: &[String]) -> String {
    const NAMED: usize = 3;
    match namespaces {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] if namespaces.len() <= NAMED => {
            format!("{} and {last}", first.join(", "))
        }
        many => format!(
            "{} namespaces: {} and {} more",
            many.len(),
            many[..NAMED].join(", "),
            many.len() - NAMED
        ),
    }
}

/// What a read of a list came back with.
#[derive(Debug, Default, PartialEq)]
pub struct Listed {
    pub rows: Vec<Value>,
    /// The chosen namespaces that could not be read, each with the cluster's
    /// reason. The rows are those of the others.
    pub unread: Vec<(String, String)>,
    /// Whether a read stopped at the most rows a capability returns, with
    /// more left in the cluster: the rows are then some of them, and which
    /// is not for a reader to guess.
    pub cut: bool,
    /// For rows worked out from several reads: what of those could not be
    /// read, each as a reader names it ("the nodes", "the pods in payments")
    /// with why. The rows are what the rest says.
    pub gaps: Vec<(String, String)>,
}

#[cfg(test)]
impl From<Vec<Value>> for Listed {
    /// Rows that were all read.
    fn from(rows: Vec<Value>) -> Self {
        Self {
            rows,
            ..Self::default()
        }
    }
}

/// The part of `settings.get`'s answer this app reads. The registry keeps its
/// own type for it private, and the rest of the answer describes the file.
#[derive(serde::Deserialize)]
struct SettingsDocument {
    values: Map<String, Value>,
}

/// What a read of the kubeconfigs came back with.
#[derive(Debug, Default)]
pub struct Clusters {
    /// In the order the kubeconfigs declare them.
    pub listed: Vec<ContextDto>,
    /// Why some kubeconfigs could not be read, when the rest could. The
    /// clusters listed are then not known to be all there are.
    pub unread: Option<String>,
}

impl From<Vec<ContextDto>> for Clusters {
    fn from(listed: Vec<ContextDto>) -> Self {
        Self {
            listed,
            unread: None,
        }
    }
}

pub struct Backend {
    runtime: tokio::runtime::Runtime,
    registry: Arc<Registry>,
}

/// One backend for the whole app, reached from any view.
impl gpui_kit::Global for Backend {}

impl Backend {
    pub fn new(registry: Registry) -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .thread_name("srelens-backend")
            .build()?;
        Ok(Self {
            runtime,
            registry: Arc::new(registry),
        })
    }

    /// Stop this thread until `work` is done. For startup, before there is a
    /// window to keep responsive; a view awaits instead.
    pub fn wait<T>(&self, work: impl Future<Output = T>) -> T {
        self.runtime.block_on(work)
    }

    /// Every cluster the kubeconfigs name, in the order they declare them:
    /// the machine's own kubeconfigs, then `added`, the files the reader
    /// added in the current app.
    pub fn clusters(
        &self,
        added: Vec<String>,
    ) -> impl Future<Output = Result<Clusters, String>> + Send + 'static {
        // The current app's own call: its files are named every time, so one
        // the reader removed there stops being listed here too.
        let listed = self.call::<ListContextsOut>("k8s.listContexts", json!({ "paths": added }));
        async {
            listed.await.map(|out| Clusters {
                listed: out.contexts,
                unread: out.error,
            })
        }
    }

    /// The rows of `kind` in `cluster`, each as the capability describes it.
    ///
    /// A kind that lives in a namespace is read from each of `namespaces`,
    /// once, and the answers are put together in the order they were chosen
    /// (the current app's `scopesFor`); with none chosen it is read from all
    /// of them in one go. A namespace that could not be read is named in the
    /// answer beside the rows of the others, and the read fails, with the
    /// first reason, only when nothing could be read.
    ///
    /// `cluster` is the pinned ID [`Backend::clusters`] listed it with, which
    /// names that cluster and no other; the name it is listed under also
    /// reads, but can come to mean another cluster.
    ///
    /// A list worked out from others ([`crate::kinds::Derived`]) is each of
    /// those read so, and what they add up to.
    pub fn list(
        &self,
        kind: &'static Kind,
        cluster: &str,
        namespaces: &[String],
    ) -> impl Future<Output = Result<Listed, String>> + Send + 'static {
        let derived = kind.derived.as_ref();
        let from = |screen: &&str| kinds::of(screen).expect("a list is worked out from kinds");
        // Every read is on its way before the first is waited for.
        let reads: Vec<_> = match derived {
            Some(derived) => {
                let parts = derived.from.iter().map(from);
                parts
                    .map(|part| self.read(part, cluster, namespaces))
                    .collect()
            }
            None => vec![self.read(kind, cluster, namespaces)],
        };
        async move {
            let mut parts = Vec::with_capacity(reads.len());
            for read in reads {
                parts.push(read.await);
            }
            match derived {
                Some(derived) => (derived.read)(parts),
                None => parts.remove(0),
            }
        }
    }

    /// The rows of one kind that a capability lists.
    fn read(
        &self,
        kind: &'static Kind,
        cluster: &str,
        namespaces: &[String],
    ) -> impl Future<Output = Result<Listed, String>> + Send + 'static {
        // What to ask for: the cluster, every namespace of it, or each one
        // chosen.
        let mut scopes: Vec<Option<String>> = Vec::new();
        match (kind.namespaced, namespaces) {
            (false, _) => scopes.push(None),
            (true, []) => scopes.push(Some(String::new())),
            (true, chosen) => {
                for namespace in chosen.iter().cloned().map(Some) {
                    if !scopes.contains(&namespace) {
                        scopes.push(namespace);
                    }
                }
            }
        }
        // Every read is on its way before the first is waited for.
        let reads: Vec<_> = scopes
            .into_iter()
            .map(|scope| {
                let mut input = json!({ "context": cluster });
                if let Some(namespace) = &scope {
                    input["namespace"] = json!(namespace);
                }
                let read = self.call::<Value>(kind.capability, input);
                (scope.unwrap_or_default(), read)
            })
            .collect();
        async move {
            let asked = reads.len();
            let mut listed = Listed::default();
            for (namespace, read) in reads {
                let rows = read.await.and_then(|mut answer| {
                    listed.cut |= answer["truncated"] == true;
                    listed.gaps.extend(gaps(&answer));
                    match answer.get_mut(kind.answer).map(Value::take) {
                        Some(Value::Array(rows)) => Ok(rows),
                        _ => Err(format!(
                            "{} answered without its {}",
                            kind.capability, kind.answer
                        )),
                    }
                });
                match rows {
                    Ok(rows) => listed.rows.extend(rows),
                    Err(reason) => listed.unread.push((namespace, reason)),
                }
            }
            match listed.unread.len() == asked {
                true => Err(listed.unread.remove(0).1),
                false => Ok(listed),
            }
        }
    }

    /// The values of the settings document shared with the Tauri app.
    pub fn settings(
        &self,
    ) -> impl Future<Output = Result<Map<String, Value>, String>> + Send + 'static {
        let read = self.call::<SettingsDocument>("settings.get", json!({}));
        async { read.await.map(|document| document.values) }
    }

    /// Call a capability and read its answer as `T`.
    ///
    /// Every failure arrives as one sentence a screen can show: the
    /// capability's own words, an answer of another shape, or a call that was
    /// cut short. A screen has nothing different to do about the three.
    pub(crate) fn call<T>(
        &self,
        id: &'static str,
        input: Value,
    ) -> impl Future<Output = Result<T, String>> + Send + 'static
    where
        T: serde::de::DeserializeOwned + Send + 'static,
    {
        let registry = self.registry.clone();
        let join = self
            .runtime
            .spawn(async move { registry.invoke(id, input).await });
        async move {
            let answer = join
                .await
                .map_err(|interrupted| format!("{id} was interrupted: {interrupted}"))?
                .map_err(|error| match error {
                    // The capability's own sentence. Printing the error would
                    // put the name of its variant in front of it.
                    CapabilityError::Handler(said) => said,
                    wiring => wiring.to_string(),
                })?;
            serde_json::from_value(answer).map_err(|error| {
                format!("{id} answered in a shape this build cannot read: {error}")
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::path::Path;

    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use srelens_capability::Registry;
    use srelens_kube::client_cache::ClientCache;

    use super::{gaps, Backend, Listed};
    use crate::fixtures::{backend_listing_kinds, backend_listing_pods, pod, pods};
    use crate::kinds::{self, Kind};
    use srelens_kube::contexts::ContextDto;

    /// A credential kept to a few namespaces is refused in all the others,
    /// and a sentence that named each would be the page.
    #[test]
    fn what_an_answer_could_not_list_is_named_with_a_few_of_the_places_it_was_refused_in() {
        let unread = |namespaces: &[&str]| json!({ "unread": [{ "kind": "Role", "reason": "roles is forbidden", "namespaces": namespaces }] });
        let named = |namespaces: &[&str]| gaps(&unread(namespaces)).remove(0).0;
        assert_eq!(named(&[]), "the Roles");
        assert_eq!(named(&["payments"]), "the Roles in payments");
        assert_eq!(
            named(&["payments", "batch"]),
            "the Roles in payments and batch"
        );
        assert_eq!(
            named(&["a", "b", "c", "d", "e"]),
            "the Roles in 5 namespaces: a, b, c and 2 more"
        );
        assert_eq!(gaps(&unread(&[]))[0].1, "roles is forbidden");
        assert_eq!(gaps(&json!({ "subjects": [] })), []);
    }

    /// Ask the backend and wait for its answer, as startup does.
    fn read<T, F: Future<Output = T>>(backend: &Backend, ask: impl FnOnce(&Backend) -> F) -> T {
        backend.wait(ask(backend))
    }
    use crate::fixtures::{backend_over as over_kubeconfigs, TWO_CLUSTERS};

    /// The desktop host's registry over a settings file in a folder of the
    /// test's own. Only `settings.get` is called on it.
    fn over_settings(path: &Path) -> Backend {
        let registry = srelens_registry::build_registry_with_paths_and_settings(
            ClientCache::new_many(vec![]),
            vec![],
            Some(path.to_path_buf()),
        );
        Backend::new(registry).unwrap()
    }

    #[test]
    fn clusters_lists_every_context_of_the_kubeconfigs_it_was_given() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config");
        std::fs::write(&path, TWO_CLUSTERS).unwrap();

        let clusters = read(&over_kubeconfigs(vec![path]), |b| b.clusters(vec![]))
            .unwrap()
            .listed;

        let seen: Vec<_> = clusters
            .iter()
            .map(|c| {
                (
                    c.name.as_str(),
                    c.server.as_str(),
                    c.namespace.as_str(),
                    c.is_current,
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("alpha", "https://alpha.example.test:6443", "", false),
                ("beta", "https://beta.example.test:6443", "payments", true),
            ]
        );
        // What the app remembers a cluster by is not its name.
        assert_ne!(clusters[0].stable_id, clusters[1].stable_id);
        assert!(
            clusters[0].stable_id.ends_with("#alpha"),
            "{}",
            clusters[0].stable_id
        );
    }

    /// One cluster, `gamma`, in a kubeconfig of its own.
    const ONE_MORE: &str = "\
apiVersion: v1
kind: Config
clusters:
- name: gamma
  cluster: { server: https://gamma.example.test:6443 }
contexts:
- name: gamma
  context: { cluster: gamma, user: nobody }
users:
- name: nobody
  user: {}
";

    #[test]
    fn clusters_lists_the_kubeconfig_files_the_reader_added_after_the_machines_own() {
        let dir = tempfile::tempdir().unwrap();
        let (own, added) = (dir.path().join("config"), dir.path().join("added.yaml"));
        std::fs::write(&own, TWO_CLUSTERS).unwrap();
        std::fs::write(&added, ONE_MORE).unwrap();
        let added = added.to_string_lossy().into_owned();

        let backend = over_kubeconfigs(vec![own]);
        let names = |clusters: Vec<ContextDto>| -> Vec<String> {
            clusters.into_iter().map(|c| c.name).collect()
        };

        assert_eq!(
            names(
                read(&backend, |b| b.clusters(vec![added.clone()]))
                    .unwrap()
                    .listed
            ),
            ["alpha", "beta", "gamma"]
        );
        // A file the reader has since removed in the current app is gone here.
        assert_eq!(
            names(read(&backend, |b| b.clusters(vec![])).unwrap().listed),
            ["alpha", "beta"]
        );
    }

    #[test]
    fn clusters_keeps_the_reason_when_only_some_kubeconfigs_could_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let (good, broken) = (dir.path().join("config"), dir.path().join("broken.yaml"));
        std::fs::write(&good, TWO_CLUSTERS).unwrap();
        std::fs::write(&broken, "contexts: [ this is not a kubeconfig").unwrap();

        let read = read(&over_kubeconfigs(vec![good, broken]), |b| {
            b.clusters(vec![])
        })
        .unwrap();

        // The clusters that could be read are still listed, and the read
        // says it is not known to be all of them, in the backend's words.
        let names: Vec<_> = read.listed.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["alpha", "beta"]);
        let unread = read.unread.expect("the reason is kept");
        assert!(unread.contains("broken.yaml"), "{unread}");
    }

    #[test]
    fn clusters_fails_in_the_backends_words_when_no_kubeconfig_can_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not-there");

        let error = read(&over_kubeconfigs(vec![missing]), |b| b.clusters(vec![])).unwrap_err();

        // What the capability said, without the wrapper its error type prints
        // in front of it: that prefix is the plumbing's, not news to a reader.
        assert_eq!(error, "no kubeconfig contexts could be read");
    }

    #[test]
    fn a_list_asks_by_cluster_in_every_namespace_and_reads_the_rows_back() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let record = asked.clone();
        let backend = backend_listing_pods(vec![], move |input| {
            record.lock().unwrap().push(input.clone());
            Ok(pods(&[
                pod("payments", "api-7d9", "Running", "Running"),
                pod("payments", "legacy-4wc", "Running", "CrashLoopBackOff"),
            ]))
        });

        let rows = read(&backend, |b| b.list(pods_kind(), "kind-demo", &[]))
            .unwrap()
            .rows;

        assert_eq!(
            *asked.lock().unwrap(),
            [json!({ "context": "kind-demo", "namespace": "" })]
        );
        let seen: Vec<_> = rows
            .iter()
            .map(|p| (&p["name"], &p["status"], &p["ready"], &p["restarts"]))
            .collect();
        assert_eq!(
            seen,
            [
                (
                    &json!("api-7d9"),
                    &json!("Running"),
                    &json!("1/1"),
                    &json!(0)
                ),
                (
                    &json!("legacy-4wc"),
                    &json!("CrashLoopBackOff"),
                    &json!("0/1"),
                    &json!(7)
                ),
            ]
        );
    }

    fn pods_kind() -> &'static Kind {
        kinds::of("pods").unwrap()
    }

    /// Problems are no capability's answer: they are what the pods, the
    /// nodes and the events add up to, each read as a list of its own.
    #[test]
    fn a_list_worked_out_from_others_reads_each_of_them_for_what_was_chosen() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let backend = backend_listing_kinds(move |kind, input| {
            let namespace = input.get("namespace").and_then(|one| one.as_str());
            seen.lock()
                .unwrap()
                .push((kind.screen, namespace.map(String::from)));
            match kind.screen {
                "pods" => Ok(pods(&[pod(
                    namespace.unwrap(),
                    "web",
                    "Running",
                    "CrashLoopBackOff",
                )])),
                "nodes" => Ok(json!({ "nodes": [] })),
                "events" => Err("events is forbidden".to_string()),
                other => panic!("{other} was read"),
            }
        });
        let problems = kinds::of("problems").expect("problems are a kind");
        let both = chosen(&["checkout", "payments"]);
        let listed = read(&backend, |b| b.list(problems, "kind-demo", &both)).unwrap();

        let said = |row: &serde_json::Value| {
            format!("{} {} in {}", row["reason"], row["name"], row["namespace"])
        };
        assert_eq!(
            listed.rows.iter().map(said).collect::<Vec<_>>(),
            [
                "\"CrashLoopBackOff\" \"Pod/web\" in \"checkout\"",
                "\"CrashLoopBackOff\" \"Pod/web\" in \"payments\"",
            ]
        );
        // The events of neither namespace: a gap, beside what was read.
        assert_eq!(
            listed.gaps,
            [("the events".to_string(), "events is forbidden".to_string())]
        );
        let mut asked = asked.lock().unwrap().clone();
        asked.sort();
        let of =
            |screen: &'static str, namespace: Option<&str>| (screen, namespace.map(String::from));
        assert_eq!(
            asked,
            [
                of("events", Some("checkout")),
                of("events", Some("payments")),
                // Nodes are the cluster's, whatever namespaces were chosen.
                of("nodes", None),
                of("pods", Some("checkout")),
                of("pods", Some("payments")),
            ]
        );
        // Not one of the three read: the list failed, for the first reason.
        let refusing = backend_listing_kinds(|kind, _| Err(format!("{} is forbidden", kind.many)));
        assert_eq!(
            read(&refusing, |b| b.list(problems, "kind-demo", &[])),
            Err("pods is forbidden".to_string())
        );
    }

    fn chosen(namespaces: &[&str]) -> Vec<String> {
        namespaces.iter().map(|one| one.to_string()).collect()
    }

    /// A cluster where each namespace has one pod, named after it, and
    /// `refused` may not be read. Answers with what it was asked, in order.
    fn a_pod_in_each(refused: &'static [&'static str]) -> (Backend, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let record = asked.clone();
        let backend = backend_listing_pods(vec![], move |input| {
            let namespace = input["namespace"].as_str().unwrap().to_string();
            record.lock().unwrap().push(namespace.clone());
            match refused.contains(&namespace.as_str()) {
                true => Err(format!("pods is forbidden in {namespace}")),
                false => Ok(pods(&[pod(
                    &namespace,
                    &format!("{namespace}-pod"),
                    "Running",
                    "Running",
                )])),
            }
        });
        (backend, asked)
    }

    fn names(listed: &Listed) -> Vec<&str> {
        listed
            .rows
            .iter()
            .map(|row| row["name"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn a_list_of_chosen_namespaces_asks_for_each_once_and_puts_the_answers_together() {
        let (backend, asked) = a_pod_in_each(&[]);

        let listed = read(&backend, |b| {
            b.list(
                pods_kind(),
                "kind-demo",
                &chosen(&["payments", "checkout", "payments"]),
            )
        })
        .unwrap();

        // In the order they were chosen, whichever answered first.
        assert_eq!(names(&listed), ["payments-pod", "checkout-pod"]);
        assert_eq!(listed.unread, []);
        let mut asked = asked.lock().unwrap().clone();
        asked.sort();
        assert_eq!(asked, ["checkout", "payments"]);
    }

    /// A capability that stops at a number of rows says so (`truncated`).
    /// One namespace cut is the list cut.
    #[test]
    fn a_read_that_was_cut_short_says_so_whichever_namespace_it_was() {
        let cut_in = |cut: &'static str| {
            backend_listing_pods(vec![], move |input| {
                let namespace = input["namespace"].as_str().unwrap();
                let mut answer = pods(&[pod(namespace, "a-pod", "Running", "Running")]);
                if namespace == cut {
                    answer["truncated"] = json!(true);
                }
                Ok(answer)
            })
        };
        let both = chosen(&["checkout", "payments"]);
        let list = |backend: &Backend, namespaces: &[String]| {
            read(backend, |b| b.list(pods_kind(), "kind-demo", namespaces)).unwrap()
        };

        assert!(list(&cut_in("payments"), &both).cut);
        assert!(list(&cut_in("checkout"), &both).cut);
        assert!(list(&cut_in(""), &[]).cut);
        let whole = list(&cut_in("no such"), &both);
        assert!(!whole.cut);
        assert_eq!(whole.rows.len(), 2);
    }

    #[test]
    fn a_namespace_that_could_not_be_read_is_named_beside_the_rows_of_the_others() {
        let (backend, _) = a_pod_in_each(&["checkout", "batch"]);

        let listed = read(&backend, |b| {
            b.list(
                pods_kind(),
                "kind-demo",
                &chosen(&["checkout", "payments", "batch"]),
            )
        })
        .unwrap();

        assert_eq!(names(&listed), ["payments-pod"]);
        assert_eq!(
            listed.unread,
            [
                (
                    "checkout".to_string(),
                    "pods is forbidden in checkout".to_string()
                ),
                (
                    "batch".to_string(),
                    "pods is forbidden in batch".to_string()
                ),
            ]
        );
    }

    #[test]
    fn a_list_fails_only_when_no_chosen_namespace_could_be_read_and_gives_the_first_reason() {
        let (backend, _) = a_pod_in_each(&["checkout", "batch"]);

        let error = read(&backend, |b| {
            b.list(pods_kind(), "kind-demo", &chosen(&["checkout", "batch"]))
        })
        .unwrap_err();

        assert_eq!(error, "pods is forbidden in checkout");
    }

    #[test]
    fn a_kind_that_lives_in_no_namespace_is_asked_for_once_whatever_is_chosen() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let record = asked.clone();
        let backend = backend_listing_kinds(move |kind, input| {
            record.lock().unwrap().push(input.clone());
            Ok(json!({ kind.answer: [{ "name": "node-a" }] }))
        });

        let listed = read(&backend, |b| {
            b.list(
                kinds::of("nodes").unwrap(),
                "kind-demo",
                &chosen(&["payments", "checkout"]),
            )
        })
        .unwrap();

        assert_eq!(names(&listed), ["node-a"]);
        assert_eq!(*asked.lock().unwrap(), [json!({ "context": "kind-demo" })]);
    }

    #[test]
    fn an_answer_without_the_kinds_rows_is_a_failure_not_an_empty_list() {
        let backend = backend_listing_pods(vec![], |_| Ok(json!({ "items": [] })));

        let error = read(&backend, |b| b.list(pods_kind(), "kind-demo", &[])).unwrap_err();

        assert_eq!(error, "k8s.listPods answered without its pods");
    }

    #[test]
    fn a_list_fails_in_the_clusters_own_words() {
        let backend = backend_listing_pods(vec![], |_| {
            Err("pods is forbidden: User \"dev\" cannot list resource \"pods\"".into())
        });

        let error = read(&backend, |b| b.list(pods_kind(), "kind-demo", &[])).unwrap_err();

        assert_eq!(
            error,
            "pods is forbidden: User \"dev\" cannot list resource \"pods\""
        );
    }

    /// The real capability over a stand-in API server: what this app sends is
    /// input it accepts, and what it answers is a shape this app reads.
    #[test]
    fn pods_come_from_every_namespace_of_a_cluster_through_the_real_capability() {
        let cache = ClientCache::new_many(vec![]);
        let mut registry = Registry::new();
        registry.register(srelens_kube::workloads::list_pods_capability(cache.clone()));
        let backend = Backend::new(registry).unwrap();
        let requests = backend.wait(async {
            let (client, requests) = srelens_kube::test_support::fake_api(|_| {
                json!({ "apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": [{
                    "metadata": { "name": "legacy-4wc", "namespace": "payments" },
                    "spec": { "containers": [{ "name": "app", "image": "acme/legacy:1" }] },
                    "status": { "phase": "Running", "containerStatuses": [{
                        "name": "app", "image": "x", "imageID": "", "ready": false,
                        "restartCount": 1123,
                        "state": { "waiting": { "reason": "CrashLoopBackOff" } },
                    }] },
                }] })
            });
            cache.preload("kind-demo", client).await;
            requests
        });

        let rows = read(&backend, |b| b.list(pods_kind(), "kind-demo", &[]))
            .unwrap()
            .rows;

        let asked: Vec<_> = requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.path.clone())
            .collect();
        assert_eq!(asked, ["/api/v1/pods"]);
        assert_eq!(rows.len(), 1);

        // A chosen namespace is asked for where the cluster keeps it.
        requests.lock().unwrap().clear();
        read(&backend, |b| {
            b.list(pods_kind(), "kind-demo", &chosen(&["payments"]))
        })
        .unwrap();
        let asked: Vec<_> = requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.path.clone())
            .collect();
        assert_eq!(asked, ["/api/v1/namespaces/payments/pods"]);
        // As the list shows it: the columns of the kind, in order, bar the
        // age, which moves.
        let shown: Vec<_> = pods_kind()
            .columns
            .iter()
            .map(|column| column.show(&rows[0]).0)
            .collect();
        assert_eq!(
            shown[..5],
            ["legacy-4wc", "payments", "CrashLoopBackOff", "0/1", "1123"]
        );
        assert_eq!(rows[0]["phase"], "Running");
    }

    #[test]
    fn settings_returns_the_values_of_the_shared_document() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"schema_version":1,"local_storage_migrated":true,"values":{"srelens.next.appearance":{"theme":"paper"},"srelens.uiScale":110}}"#,
        )
        .unwrap();

        let values = read(&over_settings(&path), Backend::settings).unwrap();

        assert_eq!(values["srelens.next.appearance"]["theme"], "paper");
        assert_eq!(values["srelens.uiScale"], 110);
        assert_eq!(values.len(), 2);
    }

    #[test]
    fn reading_settings_nobody_has_saved_yet_gives_none_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // A value in the map would mean the test passed on the stub.
        let other = tempfile::tempdir().unwrap();
        let written = other.path().join("settings.json");
        std::fs::write(&written, r#"{"schema_version":1,"values":{"k":1}}"#).unwrap();
        assert_eq!(
            read(&over_settings(&written), Backend::settings)
                .unwrap()
                .len(),
            1
        );

        let values = read(&over_settings(&path), Backend::settings).unwrap();

        assert!(values.is_empty());
        let left_behind: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert!(left_behind.is_empty(), "reading created {left_behind:?}");
    }

    #[test]
    fn a_settings_document_that_cannot_be_read_is_an_error_not_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ not json").unwrap();

        let error = read(&over_settings(&path), Backend::settings).unwrap_err();

        assert!(!error.is_empty());
    }
}
