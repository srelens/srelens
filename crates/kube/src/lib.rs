pub use k8s_openapi;
pub use kube;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::Timestamp;
use kube::core::NamespaceResourceScope;
use kube::{Api, Client, Resource};

/// Format a duration (seconds) as a compact srelens age string (5s, 3m,
/// 2h, 4d, 1y).
pub fn format_age(secs: i64) -> String {
    let s = secs.max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h", s / 3600)
    } else if s < 86_400 * 365 {
        format!("{}d", s / 86_400)
    } else {
        format!("{}y", s / (86_400 * 365))
    }
}

/// Compact age of a resource from its `creationTimestamp` ("-" if unset).
pub fn humanize_age(creation: Option<&Time>) -> String {
    match creation {
        Some(t) => format_age(Timestamp::now().duration_since(t.0).as_secs()),
        None => "-".to_string(),
    }
}

/// A resource's `creationTimestamp` as RFC 3339, for a caller that must
/// compute the age itself rather than read one someone else already rendered.
///
/// `humanize_age` above resolves `now` at the moment it is called, so what it
/// returns is a SNAPSHOT. A summary is built once per watch event and then
/// cached, so an object nothing is changing keeps the age string it was born
/// with — a Secret created while its list is open reads `0s` for as long as the
/// list stays open (#405). Sending the timestamp instead lets the frontend
/// re-derive the age against a clock that ticks, which is the only place that
/// can be done: the backend cannot re-render a string for an object no event
/// is arriving for.
///
/// `None` for an object with no timestamp, so a caller renders nothing rather
/// than a wrong number.
pub(crate) fn creation_rfc3339(creation: Option<&Time>) -> Option<String> {
    creation.map(|t| t.0.to_string())
}

/// Return the raw ISO 8601 timestamp string from a `creationTimestamp`
/// (empty string if unset). The TUI uses this to dynamically recompute
/// the human-readable age at render time so it never goes stale.
pub fn creation_timestamp_iso(creation: Option<&Time>) -> String {
    match creation {
        Some(t) => t.0.to_string(),
        None => String::new(),
    }
}

/// Abbreviate PV/PVC access modes ("ReadWriteOnce" → "RWO"), comma-joined.
pub(crate) fn abbreviate_access_modes(modes: Option<&Vec<String>>) -> String {
    modes
        .map(|m| {
            m.iter()
                .map(|mode| match mode.as_str() {
                    "ReadWriteOnce" => "RWO",
                    "ReadOnlyMany" => "ROX",
                    "ReadWriteMany" => "RWX",
                    "ReadWriteOncePod" => "RWOP",
                    other => other,
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod access_mode_tests {
    use super::abbreviate_access_modes;

    #[test]
    fn abbreviates_known_modes() {
        let modes = vec!["ReadWriteOnce".to_string(), "ReadOnlyMany".to_string()];
        assert_eq!(abbreviate_access_modes(Some(&modes)), "RWO, ROX");
        assert_eq!(abbreviate_access_modes(None), "");
    }
}

/// Build a namespaced API, or an all-namespaces API when `namespace` is empty.
/// An empty namespace is how the UI requests "All namespaces".
pub(crate) fn scoped_api<K>(client: Client, namespace: &str) -> Api<K>
where
    K: Resource<Scope = NamespaceResourceScope>,
    <K as Resource>::DynamicType: Default,
{
    if namespace.is_empty() {
        Api::all(client)
    } else {
        Api::namespaced(client, namespace)
    }
}

#[cfg(test)]
mod age_tests {
    use super::format_age;

    #[test]
    fn formats_compact_age() {
        assert_eq!(format_age(-5), "0s");
        assert_eq!(format_age(42), "42s");
        assert_eq!(format_age(120), "2m");
        assert_eq!(format_age(3 * 3600), "3h");
        assert_eq!(format_age(5 * 86_400), "5d");
        assert_eq!(format_age(400 * 86_400), "1y");
    }
}

pub mod access;
pub mod app_pods;
pub mod action_primitives;
pub mod actions;
pub mod argo;
pub mod auth_resolver;
pub mod bgp;
pub mod changed;
pub mod client_cache;
mod cluster_distribution;
pub mod cluster;
pub mod cluster_synth;
pub mod configmaps;
pub mod connect;
pub mod collections;
pub mod connections;
pub mod context_resolve;
pub mod contexts;
pub mod count;
pub mod crds;
pub mod cost;
pub mod opencost;
pub mod cronjobs;
pub mod daemonsets;
pub mod debug;
pub mod deployments;
pub mod endpoint_query;
pub mod endpoints;
pub mod endpointslices;
pub mod events;
pub mod exec;
pub mod forward;
pub mod gitops;
pub mod gpu_info;
pub mod helm;
pub mod helm_cli;
pub mod ingresses;
pub mod jobs;
pub mod kubebench;
pub mod kubecost_install;
pub mod kubeconfig;
pub mod limitranges;
pub mod lineage;
pub mod list_cap;
pub mod local_cluster;
pub mod log_pages;
pub mod logs;
pub mod manifest;
pub mod metrics;
pub mod networkpolicies;
pub mod node_inspector;
pub mod node_ssh;
pub mod nodes;
pub mod oidc_detect;
pub mod path_lookup;
pub mod persistentvolumes;
pub mod pod_count;
pub mod pod_overview;
pub mod prometheus;
pub mod pvcs;
pub mod resourcequotas;
pub mod rolebindings;
pub mod roles;
pub mod schema;
pub mod secrets;
pub mod service_health;
pub mod serviceaccounts;
pub mod services;
pub mod statefulsets;
pub mod storageclasses;
pub mod subject_access;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod toolbox;
pub mod toolbox_install;
pub mod topology;
pub mod watch;
pub mod why_not_ready;
pub mod why_pending;
pub mod workloads;
pub mod workload_images;
