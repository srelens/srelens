//! What each kind of resource is to the list screen: a row of data.
//!
//! The screen ([`crate::resources`]) names no kind. It is handed one of these
//! and draws it, so a kind is added here, as a line of a table a reviewer can
//! read, and not as a screen of its own.
//!
//! **The columns are the current app's** (`columns.tsx` in
//! `packages/ui-next/src/lib/kinds`), key for key and in its order, so a list
//! reads the same in both apps while both ship (#1172). A column's key is the
//! field of the row as the capability answers it; a test below asks the real
//! capabilities and fails on a key they do not send.
//!
//! Not here yet: Jobs and CronJobs, which the design draws with the other
//! workloads on one screen.

use serde_json::Value;

use crate::status::{node_status, phase_tone, pod_status, Tone};

pub struct Kind {
    /// The screen of the navigation this kind is the page of.
    pub screen: &'static str,
    /// The page's heading.
    pub title: &'static str,
    /// What one of them, and several, are called in a sentence.
    pub one: &'static str,
    pub many: &'static str,
    /// The capability that lists it.
    pub capability: &'static str,
    /// The field of that capability's answer that holds the rows.
    pub answer: &'static str,
    /// Whether it lives in a namespace. One that does not is asked for
    /// without one, and is never said to be in any.
    pub namespaced: bool,
    pub columns: &'static [Column],
}

pub struct Column {
    /// The field of a row this column shows, and the column's own key.
    pub key: &'static str,
    pub heading: &'static str,
    pub width: f32,
    cell: Cell,
}

enum Cell {
    /// The field as it is: a text or a number.
    Plain,
    /// The row through a wording of the column's own. With a tone, the cell
    /// is a status: a dot in that tone before the word.
    Worded(fn(&Value) -> (String, Option<Tone>)),
}

/// What stands in a cell that has nothing to say.
const NOTHING: &str = "—";

impl Column {
    /// What `row` shows in this column, and the tone of a status.
    pub fn show(&self, row: &Value) -> (String, Option<Tone>) {
        match self.cell {
            Cell::Worded(say) => say(row),
            Cell::Plain => {
                let said = match row.get(self.key) {
                    Some(Value::String(text)) if !text.is_empty() => text.clone(),
                    Some(Value::Number(number)) => number.to_string(),
                    _ => NOTHING.to_string(),
                };
                (said, None)
            }
        }
    }
}

const fn plain(key: &'static str, heading: &'static str, width: f32) -> Column {
    Column {
        key,
        heading,
        width,
        cell: Cell::Plain,
    }
}

const fn worded(
    key: &'static str,
    heading: &'static str,
    width: f32,
    say: fn(&Value) -> (String, Option<Tone>),
) -> Column {
    Column {
        key,
        heading,
        width,
        cell: Cell::Worded(say),
    }
}

/// The first column takes whatever width the others leave.
const NAME: Column = plain("name", "Name", 260.);
const NAMESPACE: Column = plain("namespace", "Namespace", 180.);
// ponytail: the age is as old as the read. A live age comes with the watch,
// from the row's creation time.
const AGE: Column = plain("age", "Age", 80.);

/// A text field of a row; empty when the row has none.
fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A status word in the tone `tone` gives it, or nothing for no word.
fn status(word: &str, tone: Tone) -> (String, Option<Tone>) {
    match word {
        "" => (NOTHING.to_string(), None),
        word => (word.to_string(), Some(tone)),
    }
}

fn node(row: &Value) -> (String, Option<Tone>) {
    let cordoned = row.get("unschedulable") == Some(&Value::Bool(true));
    let (word, tone) = node_status(text(row, "status"), cordoned);
    (word, Some(tone))
}

/// kubectl's word for a pod, worked out for a row that brings none.
fn pod(row: &Value) -> (String, Option<Tone>) {
    let (word, tone) = pod_status(
        text(row, "phase"),
        text(row, "status"),
        text(row, "waitingReason"),
    );
    (word, Some(tone))
}

fn phase(row: &Value) -> (String, Option<Tone>) {
    let word = text(row, "phase");
    status(word, phase_tone(word))
}

/// A namespace's labels as `key=value`, by key. The one every namespace is
/// given by the cluster, which only repeats its name, is left out.
fn labels(row: &Value) -> (String, Option<Tone>) {
    let mut said: Vec<String> = row
        .get("labels")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(key, _)| *key != "kubernetes.io/metadata.name")
        .map(|(key, value)| format!("{key}={}", value.as_str().unwrap_or_default()))
        .collect();
    said.sort();
    match said.is_empty() {
        true => (NOTHING.to_string(), None),
        false => (said.join(", "), None),
    }
}

fn hosts(row: &Value) -> (String, Option<Tone>) {
    match text(row, "hosts") {
        "" => ("*".to_string(), None),
        hosts => (hosts.to_string(), None),
    }
}

fn capacity(row: &Value) -> (String, Option<Tone>) {
    (storage_size(text(row, "capacity")), None)
}

/// A claim that is bound is as well as a claim gets.
fn claim_status(row: &Value) -> (String, Option<Tone>) {
    let word = text(row, "status");
    status(
        word,
        phase_tone(if word == "Bound" { "Ready" } else { word }),
    )
}

/// A volume is well bound, and well waiting for a claim.
fn volume_status(row: &Value) -> (String, Option<Tone>) {
    let word = text(row, "status");
    let well = matches!(word, "Bound" | "Available");
    status(word, phase_tone(if well { "Ready" } else { word }))
}

fn default(row: &Value) -> (String, Option<Tone>) {
    match row.get("default") == Some(&Value::Bool(true)) {
        true => ("Default".to_string(), Some(Tone::Success)),
        false => (NOTHING.to_string(), None),
    }
}

/// The kind whose list is the page of `screen`, when it is a list.
pub fn of(screen: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|kind| kind.screen == screen)
}

/// A storage quantity as a reader says it (`formatStorageSize` in
/// `packages/core/src/lib/storage.ts`): the nearest binary unit, at most one
/// decimal place.
pub fn storage_size(quantity: &str) -> String {
    if quantity.is_empty() {
        return NOTHING.to_string();
    }
    let Some(bytes) = bytes_of(quantity) else {
        return quantity.to_string();
    };
    for (unit, power) in [("Pi", 50), ("Ti", 40), ("Gi", 30), ("Mi", 20), ("Ki", 10)] {
        let factor = 2f64.powi(power);
        if bytes >= factor {
            let value = format!("{:.1}", bytes / factor);
            return format!("{}{unit}", value.strip_suffix(".0").unwrap_or(&value));
        }
    }
    format!("{bytes}")
}

/// A Kubernetes quantity in bytes: a number, then a binary or decimal unit
/// or none. `None` for anything else.
fn bytes_of(quantity: &str) -> Option<f64> {
    let quantity = quantity.trim();
    let digits = quantity
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(quantity.len());
    let (number, unit) = (&quantity[..digits], quantity[digits..].trim_start());
    if !unit.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let factor = match unit {
        "Ki" => 2f64.powi(10),
        "Mi" => 2f64.powi(20),
        "Gi" => 2f64.powi(30),
        "Ti" => 2f64.powi(40),
        "Pi" => 2f64.powi(50),
        "Ei" => 2f64.powi(60),
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "P" => 1e15,
        "E" => 1e18,
        // No unit, or one nobody knows: the number as it stands.
        _ => 1.,
    };
    number.parse::<f64>().ok().map(|number| number * factor)
}

/// In the order the navigation lists them.
pub const KINDS: &[Kind] = &[
    Kind {
        screen: "nodes",
        title: "Nodes",
        one: "node",
        many: "nodes",
        capability: "k8s.listNodes",
        answer: "nodes",
        namespaced: false,
        columns: &[
            NAME,
            worded("status", "Status", 220., node),
            plain("roles", "Roles", 160.),
            plain("internalIp", "Internal IP", 140.),
            plain("version", "Version", 140.),
            AGE,
        ],
    },
    Kind {
        screen: "namespaces",
        title: "Namespaces",
        one: "namespace",
        many: "namespaces",
        capability: "k8s.listNamespaces",
        answer: "summaries",
        namespaced: false,
        columns: &[
            NAME,
            worded("phase", "Status", 140., phase),
            worded("labels", "Labels", 320., labels),
            AGE,
        ],
    },
    Kind {
        screen: "pods",
        title: "Pods",
        one: "pod",
        many: "pods",
        capability: "k8s.listPods",
        answer: "pods",
        namespaced: true,
        columns: &[
            NAME,
            NAMESPACE,
            worded("status", "Status", 190., pod),
            plain("ready", "Ready", 80.),
            plain("restarts", "Restarts", 90.),
            AGE,
        ],
    },
    Kind {
        screen: "deployments",
        title: "Deployments",
        one: "deployment",
        many: "deployments",
        capability: "k8s.listDeployments",
        answer: "deployments",
        namespaced: true,
        columns: &[
            NAME,
            NAMESPACE,
            plain("ready", "Ready", 80.),
            plain("upToDate", "Up-to-date", 100.),
            plain("available", "Available", 100.),
            AGE,
        ],
    },
    Kind {
        screen: "statefulsets",
        title: "StatefulSets",
        one: "StatefulSet",
        many: "StatefulSets",
        capability: "k8s.listStatefulSets",
        answer: "statefulsets",
        namespaced: true,
        columns: &[
            NAME,
            NAMESPACE,
            plain("ready", "Ready", 80.),
            plain("updated", "Updated", 90.),
            plain("service", "Service", 200.),
            AGE,
        ],
    },
    Kind {
        screen: "daemonsets",
        title: "DaemonSets",
        one: "DaemonSet",
        many: "DaemonSets",
        capability: "k8s.listDaemonSets",
        answer: "daemonsets",
        namespaced: true,
        columns: &[
            NAME,
            NAMESPACE,
            plain("desired", "Desired", 80.),
            plain("current", "Current", 80.),
            plain("ready", "Ready", 80.),
            plain("upToDate", "Up-to-date", 100.),
            plain("available", "Available", 100.),
            AGE,
        ],
    },
    Kind {
        screen: "configmaps",
        title: "ConfigMaps",
        one: "ConfigMap",
        many: "ConfigMaps",
        capability: "k8s.listConfigMaps",
        answer: "configmaps",
        namespaced: true,
        columns: &[NAME, NAMESPACE, plain("keys", "Keys", 80.), AGE],
    },
    Kind {
        screen: "secrets",
        title: "Secrets",
        one: "secret",
        many: "secrets",
        capability: "k8s.listSecrets",
        answer: "secrets",
        namespaced: true,
        columns: &[
            NAME,
            NAMESPACE,
            plain("type", "Type", 260.),
            plain("keys", "Keys", 80.),
            AGE,
        ],
    },
    Kind {
        screen: "services",
        title: "Services",
        one: "service",
        many: "services",
        capability: "k8s.listServices",
        answer: "services",
        namespaced: true,
        columns: &[
            NAME,
            NAMESPACE,
            plain("type", "Type", 120.),
            plain("clusterIP", "Cluster IP", 140.),
            plain("externalIP", "External IP", 160.),
            plain("ports", "Ports", 200.),
            AGE,
        ],
    },
    Kind {
        screen: "ingresses",
        title: "Ingresses",
        one: "ingress",
        many: "ingresses",
        capability: "k8s.listIngresses",
        answer: "ingresses",
        namespaced: true,
        columns: &[
            NAME,
            NAMESPACE,
            plain("class", "Class", 120.),
            worded("hosts", "Hosts", 240., hosts),
            plain("address", "Address", 160.),
            plain("ports", "Ports", 100.),
            AGE,
        ],
    },
    Kind {
        screen: "endpointslices",
        title: "EndpointSlices",
        one: "EndpointSlice",
        many: "EndpointSlices",
        capability: "k8s.listEndpointSlices",
        answer: "endpointslices",
        namespaced: true,
        columns: &[
            NAME,
            NAMESPACE,
            plain("addressType", "Address Type", 120.),
            plain("endpoints", "Endpoints", 100.),
            plain("ports", "Ports", 160.),
            plain("service", "Service", 200.),
            AGE,
        ],
    },
    Kind {
        screen: "networkpolicies",
        title: "NetworkPolicies",
        one: "NetworkPolicy",
        many: "NetworkPolicies",
        capability: "k8s.listNetworkPolicies",
        answer: "networkpolicies",
        namespaced: true,
        columns: &[
            NAME,
            NAMESPACE,
            plain("podSelector", "Pod Selector", 240.),
            plain("ingress", "Ingress", 80.),
            plain("egress", "Egress", 80.),
            plain("policyTypes", "Policy Types", 140.),
            AGE,
        ],
    },
    Kind {
        screen: "persistentvolumeclaims",
        title: "PersistentVolumeClaims",
        one: "PersistentVolumeClaim",
        many: "PersistentVolumeClaims",
        capability: "k8s.listPersistentVolumeClaims",
        answer: "persistentvolumeclaims",
        namespaced: true,
        columns: &[
            NAME,
            NAMESPACE,
            worded("status", "Status", 120., claim_status),
            worded("capacity", "Capacity", 100., capacity),
            plain("accessModes", "Access Modes", 120.),
            plain("storageClass", "Storage Class", 160.),
            plain("volume", "Volume", 260.),
            AGE,
        ],
    },
    Kind {
        screen: "persistentvolumes",
        title: "PersistentVolumes",
        one: "PersistentVolume",
        many: "PersistentVolumes",
        capability: "k8s.listPersistentVolumes",
        answer: "persistentvolumes",
        namespaced: false,
        columns: &[
            NAME,
            worded("capacity", "Capacity", 100., capacity),
            plain("accessModes", "Access Modes", 120.),
            plain("reclaimPolicy", "Reclaim", 100.),
            worded("status", "Status", 120., volume_status),
            plain("claim", "Claim", 240.),
            plain("storageClass", "Storage Class", 160.),
            AGE,
        ],
    },
    Kind {
        screen: "storageclasses",
        title: "StorageClasses",
        one: "StorageClass",
        many: "StorageClasses",
        capability: "k8s.listStorageClasses",
        answer: "storageclasses",
        namespaced: false,
        columns: &[
            NAME,
            plain("provisioner", "Provisioner", 260.),
            plain("reclaimPolicy", "Reclaim", 100.),
            plain("volumeBindingMode", "Binding Mode", 180.),
            worded("default", "Default", 110., default),
            AGE,
        ],
    },
    Kind {
        screen: "serviceaccounts",
        title: "ServiceAccounts",
        one: "ServiceAccount",
        many: "ServiceAccounts",
        capability: "k8s.listServiceAccounts",
        answer: "serviceaccounts",
        namespaced: true,
        columns: &[NAME, NAMESPACE, plain("secrets", "Secrets", 80.), AGE],
    },
    Kind {
        screen: "roles",
        title: "Roles",
        one: "role",
        many: "roles",
        capability: "k8s.listRoles",
        answer: "roles",
        namespaced: true,
        columns: &[NAME, NAMESPACE, plain("rules", "Rules", 80.), AGE],
    },
    Kind {
        screen: "rolebindings",
        title: "RoleBindings",
        one: "RoleBinding",
        many: "RoleBindings",
        capability: "k8s.listRoleBindings",
        answer: "rolebindings",
        namespaced: true,
        columns: &[
            NAME,
            NAMESPACE,
            plain("role", "Role", 260.),
            plain("subjects", "Subjects", 90.),
            AGE,
        ],
    },
    Kind {
        screen: "clusterroles",
        title: "ClusterRoles",
        one: "ClusterRole",
        many: "ClusterRoles",
        capability: "k8s.listClusterRoles",
        answer: "clusterroles",
        namespaced: false,
        columns: &[NAME, plain("rules", "Rules", 80.), AGE],
    },
    Kind {
        screen: "clusterrolebindings",
        title: "ClusterRoleBindings",
        one: "ClusterRoleBinding",
        many: "ClusterRoleBindings",
        capability: "k8s.listClusterRoleBindings",
        answer: "clusterrolebindings",
        namespaced: false,
        columns: &[
            NAME,
            plain("role", "Role", 260.),
            plain("subjects", "Subjects", 90.),
            AGE,
        ],
    },
];

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use srelens_kube::client_cache::ClientCache;
    use srelens_kube::test_support::fake_api;

    use super::{of, storage_size, KINDS};
    use crate::backend::Backend;
    use crate::nav;
    use crate::status::Tone::{self, Danger, Success, Warning};

    /// The screens of the navigation that are not the plain list of one kind:
    /// each is, or will be, a screen of its own.
    const OWN: &[&str] = &[
        "overview",
        "problems",
        "events",
        "jobs",
        "incidents",
        "topology",
        "access",
        "helm",
        "forwards",
        "logs",
        "terminals",
        "agent",
        "toolbox",
    ];

    #[test]
    fn every_screen_of_the_navigation_is_a_kind_or_a_screen_of_its_own() {
        let screens: Vec<_> = nav::GROUPS.iter().flat_map(|group| group.screens).collect();
        for screen in &screens {
            match of(screen.id) {
                Some(kind) => {
                    assert_eq!(kind.title, screen.label);
                    assert!(!OWN.contains(&screen.id), "{} is both", screen.id);
                }
                None => assert!(OWN.contains(&screen.id), "{} opens nothing", screen.id),
            }
        }
        for kind in KINDS {
            assert!(
                screens.iter().any(|screen| screen.id == kind.screen),
                "nothing opens {}",
                kind.screen
            );
        }
    }

    /// One resource of any kind, as a stand-in API server lists it: the
    /// fields every kind has, and the ones some kinds cannot be read without.
    fn listed(path: &str) -> Value {
        let mut item = json!({
            "metadata": {
                "name": "one", "namespace": "payments",
                "creationTimestamp": "2026-12-27T08:00:00Z",
                "labels": { "team": "payments" },
            },
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": "view" },
            "addressType": "IPv4",
            "endpoints": [],
            "provisioner": "example.test/disk",
        });
        if path.ends_with("/nodes") {
            item["status"] =
                json!({ "addresses": [{ "type": "InternalIP", "address": "10.0.0.7" }] });
        }
        json!({ "apiVersion": "v1", "kind": "List", "metadata": {}, "items": [item] })
    }

    /// The desktop host's registry, whole, over a stand-in API server: what
    /// this table names is what that registry serves.
    #[test]
    fn every_column_is_a_field_the_real_capability_answers_with() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ClientCache::new_many(vec![]);
        let registry = srelens_registry::build_registry_with_paths_and_settings(
            cache.clone(),
            vec![],
            Some(dir.path().join("settings.json")),
        );
        let backend = Backend::new(registry).unwrap();
        let requests = backend.wait(async {
            let (client, requests) = fake_api(|asked| listed(&asked.path));
            cache.preload("kind-demo", client).await;
            requests
        });

        for kind in KINDS {
            let rows = backend
                .wait(backend.list(kind, "kind-demo"))
                .unwrap_or_else(|error| panic!("{}: {error}", kind.screen));
            assert_eq!(rows.len(), 1, "{}", kind.screen);
            for column in kind.columns {
                assert!(
                    rows[0].get(column.key).is_some(),
                    "{} has no {}: {}",
                    kind.screen,
                    column.key,
                    rows[0]
                );
            }
        }
        // Every namespace of the cluster, or the cluster: never one namespace.
        let asked = requests.lock().unwrap();
        assert!(asked.len() >= KINDS.len());
        for request in asked.iter() {
            assert!(!request.path.contains("/namespaces/"), "{}", request.path);
        }
    }

    /// Each column's text for `row`, in order.
    fn shown(screen: &str, row: Value) -> Vec<String> {
        let kind = of(screen).unwrap_or_else(|| panic!("no kind for {screen}"));
        kind.columns.iter().map(|c| c.show(&row).0).collect()
    }

    /// What one column shows for `row`.
    fn cell(screen: &str, key: &str, row: Value) -> (String, Option<Tone>) {
        let kind = of(screen).unwrap_or_else(|| panic!("no kind for {screen}"));
        let column = kind.columns.iter().find(|c| c.key == key).unwrap();
        column.show(&row)
    }

    #[test]
    fn a_cell_is_the_rows_field_as_text_and_a_dash_when_there_is_nothing_to_say() {
        assert_eq!(
            shown(
                "deployments",
                json!({ "name": "api", "namespace": "payments", "ready": "2/3",
                        "upToDate": 2, "available": 0, "age": "3d" }),
            ),
            ["api", "payments", "2/3", "2", "0", "3d"]
        );
        // A text that is empty, and a field the row does not have.
        assert_eq!(
            shown(
                "statefulsets",
                json!({ "name": "db", "namespace": "payments", "ready": "1/1",
                        "updated": 1, "service": "" }),
            ),
            ["db", "payments", "1/1", "1", "—", "—"]
        );
    }

    #[test]
    fn a_pod_is_a_row_of_what_kubectl_would_say_about_it() {
        let pod = |phase: &str, word: &str, waiting: &str| {
            json!({ "name": "api-7d9", "namespace": "payments", "phase": phase, "status": word,
                    "waitingReason": waiting, "ready": "0/1", "restarts": 7, "age": "3d" })
        };
        assert_eq!(
            shown(
                "pods",
                pod("Running", "CrashLoopBackOff", "CrashLoopBackOff")
            ),
            ["api-7d9", "payments", "CrashLoopBackOff", "0/1", "7", "3d"]
        );
        let status = |phase: &str, word: &str, waiting: &str| {
            cell("pods", "status", pod(phase, word, waiting))
        };
        assert_eq!(
            status("Running", "Running", ""),
            ("Running".into(), Some(Success))
        );
        assert_eq!(
            status("Running", "CrashLoopBackOff", "CrashLoopBackOff"),
            ("CrashLoopBackOff".into(), Some(Danger))
        );
        // A row from a backend that sends no kubectl word: the word is
        // worked out as the current app does.
        assert_eq!(
            status("Pending", "", "ContainerCreating"),
            ("ContainerCreating".into(), Some(Warning))
        );
    }

    #[test]
    fn an_ingress_with_no_host_answers_for_every_host() {
        assert_eq!(cell("ingresses", "hosts", json!({ "hosts": "" })).0, "*");
        assert_eq!(
            cell(
                "ingresses",
                "hosts",
                json!({ "hosts": "shop.example.test" })
            )
            .0,
            "shop.example.test"
        );
    }

    #[test]
    fn a_volumes_capacity_is_sized_and_its_binding_toned() {
        let claim = |status: &str| {
            cell(
                "persistentvolumeclaims",
                "status",
                json!({ "status": status }),
            )
        };
        assert_eq!(claim("Bound"), ("Bound".into(), Some(Success)));
        assert_eq!(claim("Pending"), ("Pending".into(), Some(Warning)));
        assert_eq!(claim("Lost"), ("Lost".into(), Some(Tone::Neutral)));
        assert_eq!(
            cell(
                "persistentvolumeclaims",
                "capacity",
                json!({ "capacity": "536870912" })
            )
            .0,
            "512Mi"
        );

        let volume =
            |status: &str| cell("persistentvolumes", "status", json!({ "status": status }));
        for free_or_bound in ["Bound", "Available"] {
            assert_eq!(volume(free_or_bound), (free_or_bound.into(), Some(Success)));
        }
        assert_eq!(volume("Failed"), ("Failed".into(), Some(Danger)));
        assert_eq!(volume("Released"), ("Released".into(), Some(Tone::Neutral)));
        assert_eq!(
            cell("persistentvolumes", "capacity", json!({ "capacity": "" })).0,
            "—"
        );
    }

    #[test]
    fn the_default_storage_class_says_so_and_the_others_say_nothing() {
        let default = |is: bool| cell("storageclasses", "default", json!({ "default": is }));
        assert_eq!(default(true), ("Default".into(), Some(Success)));
        assert_eq!(default(false), ("—".into(), None));
    }

    #[test]
    fn a_node_is_read_by_its_readiness_and_its_cordon() {
        let node = |status: &str, cordoned: bool| {
            cell(
                "nodes",
                "status",
                json!({ "status": status, "unschedulable": cordoned }),
            )
        };
        assert_eq!(node("Ready", false), ("Ready".into(), Some(Success)));
        assert_eq!(
            node("Ready", true),
            ("Ready,SchedulingDisabled".into(), Some(Warning))
        );
        assert_eq!(node("NotReady", false), ("NotReady".into(), Some(Danger)));
        // A node with no address of its kind.
        assert_eq!(cell("nodes", "internalIp", json!({})).0, "—");
    }

    #[test]
    fn a_namespace_shows_its_phase_and_the_labels_somebody_gave_it() {
        let phase = |phase: &str| cell("namespaces", "phase", json!({ "phase": phase }));
        assert_eq!(phase("Active"), ("Active".into(), Some(Success)));
        assert_eq!(phase("Terminating"), ("Terminating".into(), Some(Warning)));

        let labels = |labels: Value| cell("namespaces", "labels", json!({ "labels": labels })).0;
        // The label every namespace is given by the cluster is not news.
        assert_eq!(
            labels(
                json!({ "team": "payments", "kubernetes.io/metadata.name": "payments",
                           "env": "prod" })
            ),
            "env=prod, team=payments"
        );
        assert_eq!(
            labels(json!({ "kubernetes.io/metadata.name": "default" })),
            "—"
        );
    }

    #[test]
    fn a_storage_quantity_is_said_in_the_nearest_binary_unit() {
        // `formatStorageSize`'s own cases (`storage.test.ts`).
        for (quantity, said) in [
            ("7586630231655", "6.9Ti"),
            ("1073741824", "1Gi"),
            ("536870912", "512Mi"),
            ("10Gi", "10Gi"),
            ("500Mi", "500Mi"),
            ("5G", "4.7Gi"),
            ("512", "512"),
            ("", "—"),
            ("nonsense", "nonsense"),
        ] {
            assert_eq!(storage_size(quantity), said, "{quantity}");
        }
    }
}
