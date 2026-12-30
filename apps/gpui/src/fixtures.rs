//! What more than one module's tests need: clusters as the backend describes
//! them, and a backend over kubeconfigs of the test's own.

use std::path::PathBuf;

use serde_json::json;
use srelens_capability::Registry;
use srelens_kube::client_cache::ClientCache;
use srelens_kube::contexts::ContextDto;

use crate::backend::Backend;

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
    let mut registry = Registry::new();
    registry.register(srelens_kube::contexts::list_contexts_capability(
        ClientCache::new_many(kubeconfigs.clone()),
        kubeconfigs,
        None,
    ));
    Backend::new(registry).unwrap()
}
