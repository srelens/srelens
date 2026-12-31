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

use crate::kinds::Kind;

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

    /// The rows of `kind` in `cluster`, each as the capability describes it:
    /// from every namespace, for a kind that lives in one. `cluster` is the
    /// pinned ID [`Backend::clusters`] listed it with, which names that
    /// cluster and no other; the name it is listed under also reads, but can
    /// come to mean another cluster.
    pub fn list(
        &self,
        kind: &'static Kind,
        cluster: &str,
    ) -> impl Future<Output = Result<Vec<Value>, String>> + Send + 'static {
        let mut input = json!({ "context": cluster });
        if kind.namespaced {
            // Every namespace: choosing some of them comes with the picker.
            input["namespace"] = json!("");
        }
        let answered = self.call::<Value>(kind.capability, input);
        async move {
            match answered.await?.get_mut(kind.answer).map(Value::take) {
                Some(Value::Array(rows)) => Ok(rows),
                _ => Err(format!(
                    "{} answered without its {}",
                    kind.capability, kind.answer
                )),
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
    fn call<T>(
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

    use super::Backend;
    use crate::fixtures::{backend_listing_pods, pod, pods};
    use crate::kinds::{self, Kind};
    use srelens_kube::contexts::ContextDto;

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

        let rows = read(&backend, |b| b.list(pods_kind(), "kind-demo")).unwrap();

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

    #[test]
    fn an_answer_without_the_kinds_rows_is_a_failure_not_an_empty_list() {
        let backend = backend_listing_pods(vec![], |_| Ok(json!({ "items": [] })));

        let error = read(&backend, |b| b.list(pods_kind(), "kind-demo")).unwrap_err();

        assert_eq!(error, "k8s.listPods answered without its pods");
    }

    #[test]
    fn a_list_fails_in_the_clusters_own_words() {
        let backend = backend_listing_pods(vec![], |_| {
            Err("pods is forbidden: User \"dev\" cannot list resource \"pods\"".into())
        });

        let error = read(&backend, |b| b.list(pods_kind(), "kind-demo")).unwrap_err();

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

        let rows = read(&backend, |b| b.list(pods_kind(), "kind-demo")).unwrap();

        let asked: Vec<_> = requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.path.clone())
            .collect();
        assert_eq!(asked, ["/api/v1/pods"]);
        assert_eq!(rows.len(), 1);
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
