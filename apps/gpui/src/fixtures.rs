//! What more than one module's tests need: clusters as the backend describes
//! them, and a backend over kubeconfigs of the test's own.

use std::path::PathBuf;

use serde_json::{json, Value};
use srelens_capability::{Capability, CapabilityError, Registry};
use srelens_kube::client_cache::ClientCache;
use srelens_kube::contexts::ContextDto;

use crate::backend::Backend;
use crate::kinds::{Kind, KINDS};

/// A cluster as `k8s.listContexts` describes one, declared in `file`.
pub fn cluster(file: &str, name: &str) -> ContextDto {
    serde_json::from_value(json!({
        "name": name, "stableId": format!("{file}#{name}"), "key": format!("{file}#{name}"),
        "cluster": name, "server": format!("https://{name}.example.test:6443"), "namespace": "",
        "isCurrent": false, "isLocal": false, "sourceFile": file, "authKind": "token",
    }))
    .unwrap()
}

/// A kubeconfig naming `alpha` and `beta`, with `beta` current and set to the
/// `payments` namespace.
pub const TWO_CLUSTERS: &str = "\
apiVersion: v1
kind: Config
current-context: beta
clusters:
- name: alpha
  cluster: { server: https://alpha.example.test:6443 }
- name: beta
  cluster: { server: https://beta.example.test:6443 }
contexts:
- name: alpha
  context: { cluster: alpha, user: nobody }
- name: beta
  context: { cluster: beta, user: nobody, namespace: payments }
users:
- name: nobody
  user: {}
";

/// A backend over these kubeconfig files and nothing else on the machine:
/// no managed folder, so a test never lists the developer's own clusters.
pub fn backend_over(kubeconfigs: Vec<PathBuf>) -> Backend {
    Backend::new(registry_over(kubeconfigs)).unwrap()
}

/// [`backend_over`], with settings read from `settings` each time they are
/// asked for. The host's own registry would do, but it also lists the
/// kubeconfigs in the developer's managed folder, so this stands in for its
/// `settings.get`: the file's values, or why it could not be read.
pub fn backend_with_settings(kubeconfigs: Vec<PathBuf>, settings: PathBuf) -> Backend {
    let mut registry = registry_over(kubeconfigs);
    registry.register(Capability::read_only(
        "settings.get",
        "The settings file of a test.",
        move |_| {
            let settings = settings.clone();
            async move {
                let unread =
                    |why: String| CapabilityError::Handler(format!("settings.json: {why}"));
                let text = std::fs::read_to_string(settings).map_err(|e| unread(e.to_string()))?;
                let values: Value =
                    serde_json::from_str(&text).map_err(|e| unread(e.to_string()))?;
                Ok(json!({ "values": values }))
            }
        },
    ));
    Backend::new(registry).unwrap()
}

fn registry_over(kubeconfigs: Vec<PathBuf>) -> Registry {
    let mut registry = Registry::new();
    registry.register(srelens_kube::contexts::list_contexts_capability(
        ClientCache::new_many(kubeconfigs.clone()),
        kubeconfigs,
        None,
    ));
    registry
}

/// [`backend_over`], with `answer` standing in for the clusters: it is given
/// what `k8s.listPods` was asked and says what comes back. No test connects.
pub fn backend_listing_pods(
    kubeconfigs: Vec<PathBuf>,
    answer: impl Fn(&Value) -> Result<Value, String> + Send + Sync + 'static,
) -> Backend {
    let mut registry = registry_over(kubeconfigs);
    let answer = std::sync::Arc::new(answer);
    registry.register(Capability::read_only(
        "k8s.listPods",
        "stands in for a cluster",
        move |asked| {
            let answer = answer.clone();
            async move { answer(&asked).map_err(CapabilityError::Handler) }
        },
    ));
    Backend::new(registry).unwrap()
}

/// One pod as `k8s.listPods` describes it, with one container.
pub fn pod(namespace: &str, name: &str, phase: &str, status: &str) -> Value {
    json!({
        "name": name, "namespace": namespace, "phase": phase, "status": status,
        "ready": if status == "Running" { "1/1" } else { "0/1" },
        "restarts": if status == "Running" { 0 } else { 7 },
        "node": "node-1", "age": "3d", "createdAt": "2026-12-27T08:00:00Z",
        "image": "acme/app:1", "waitingReason": "",
    })
}

/// One event as `k8s.listEvents` describes it: about a pod of `payments`,
/// last seen at `last`, which was `age` ago.
pub fn event(reason: &str, kind: &str, age: &str, last: &str) -> Value {
    json!({
        "name": format!("payments/ledger-worker.{reason}.{age}"), "namespace": "payments",
        "type": kind, "reason": reason, "object": "Pod/ledger-worker-7f88",
        "objectApiVersion": "v1", "source": "kubelet", "firstAge": "38m",
        "message": "Back-off restarting failed container ledger-worker",
        "created": last, "age": age, "createdAt": last, "count": 14,
    })
}

/// What `k8s.listPods` answers with these pods.
pub fn pods(pods: &[Value]) -> Value {
    json!({ "pods": pods })
}

/// What the overview, the logs and a manifest read besides lists.
const OVERVIEW_READS: [&str; 10] = [
    "k8s.clusterInfo",
    "k8s.clusterFacts",
    "k8s.podOverview",
    "k8s.nodeCapacityOverview",
    "k8s.nodeMetrics",
    "k8s.countResources",
    "k8s.podLogs",
    "k8s.getManifest",
    "k8s.rbacSubjects",
    "k8s.subjectAccess",
];

/// A backend where `answer` stands in for the clusters, for everything the
/// overview reads and every list of the table: it is given the capability
/// and what it was asked, and says what comes back. No test connects.
pub fn backend_answering(
    answer: impl Fn(&'static str, &Value) -> Result<Value, String> + Send + Sync + 'static,
) -> Backend {
    let mut registry = registry_over(vec![]);
    let answer = std::sync::Arc::new(answer);
    let lists = KINDS.iter().map(|kind| kind.capability);
    for capability in OVERVIEW_READS.into_iter().chain(lists) {
        let answer = answer.clone();
        registry.register(Capability::read_only(
            capability,
            "stands in for a cluster",
            move |asked| {
                let answer = answer.clone();
                async move { answer(capability, &asked).map_err(CapabilityError::Handler) }
            },
        ));
    }
    Backend::new(registry).unwrap()
}

/// What a small cluster in good order but for two pods answers the overview
/// with, for [`backend_answering`]: three nodes, 38 pods, and no rows in any
/// other list.
pub fn a_cluster(capability: &'static str, asked: &Value) -> Result<Value, String> {
    let pod = |name: &str, phase: &str, status: &str| {
        json!({ "name": name, "namespace": "payments", "phase": phase, "status": status,
            "waitingReason": if phase == "Running" { status } else { "" } })
    };
    Ok(match capability {
        "k8s.clusterInfo" => json!({
            "context": asked["context"], "reachable": true, "version": "v1.36.1", "error": null,
        }),
        "k8s.clusterFacts" => json!({
            "context": asked["context"], "provider": "kind", "region": "",
            "metricsServer": { "state": "present", "version": "v1beta1" },
        }),
        "k8s.podOverview" => json!({
            "total": 38, "byNode": [], "truncated": false, "readyRestarts": [],
            "unsettled": [
                pod("ledger-worker", "Running", "CrashLoopBackOff"),
                pod("checkout-api", "Pending", "Pending"),
                pod("cart-sync", "Succeeded", "Completed"),
            ],
        }),
        "k8s.countResources" => {
            let count = |kind: &Value| match kind["kind"].as_str() {
                Some("Pod") => 38,
                Some("Deployment") => 16,
                Some("StatefulSet") => 2,
                Some("DaemonSet") => 3,
                _ => 21,
            };
            let kinds = asked["kinds"].as_array().cloned().unwrap_or_default();
            let counts: Vec<Value> = kinds
                .iter()
                .map(|kind| json!({ "kind": kind["kind"], "group": kind["group"], "count": count(kind) }))
                .collect();
            json!({ "counts": counts })
        }
        // Two nodes: a quarter of their CPU asked for, 61% of their memory.
        "k8s.nodeCapacityOverview" => {
            let node = |name: &str, memory: i64| {
                json!({ "name": name, "status": "Ready",
                    "allocatableCpuMillicores": 2000, "requestedCpuMillicores": 500,
                    "allocatableMemoryMiB": 4096, "requestedMemoryMiB": memory,
                    "podCount": 14, "allocatablePods": 110 })
            };
            json!({ "nodes": [node("worker", 3000), node("worker2", 1998)] })
        }
        // In use: half a core of their four, 2 Gi of their 8.
        "k8s.nodeMetrics" => {
            let node =
                |name: &str| json!({ "name": name, "cpuMillicores": 250, "memoryMiB": 1024 });
            json!({ "metrics": [node("worker"), node("worker2")] })
        }
        "k8s.listNodes" => {
            let node = |name: &str| json!({ "name": name, "status": "Ready", "age": "9d" });
            json!({ "nodes": [node("control-plane"), node("worker"), node("worker2")] })
        }
        list => {
            let kind = KINDS.iter().find(|kind| kind.capability == list);
            json!({ kind.map_or("rows", |kind| kind.answer): [] })
        }
    })
}

/// A backend where `answer` stands in for the clusters, for every kind of
/// the table: it is given the kind and what its list capability was asked,
/// and says what comes back. No test connects.
pub fn backend_listing_kinds(
    answer: impl Fn(&'static Kind, &Value) -> Result<Value, String> + Send + Sync + 'static,
) -> Backend {
    let mut registry = registry_over(vec![]);
    let answer = std::sync::Arc::new(answer);
    for kind in KINDS {
        let answer = answer.clone();
        registry.register(Capability::read_only(
            kind.capability,
            "stands in for a cluster",
            move |asked| {
                let answer = answer.clone();
                async move { answer(kind, &asked).map_err(CapabilityError::Handler) }
            },
        ));
    }
    Backend::new(registry).unwrap()
}
