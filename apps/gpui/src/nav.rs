//! The navigation of the 1.5 design: the screens a cluster has, in the groups
//! and the order the design draws them.
//!
//! Custom resources are not here. They are the cluster's own list, so they
//! arrive with the screen that asks a cluster for it.

pub struct Group {
    pub label: &'static str,
    pub screens: &'static [Screen],
}

#[derive(Debug, PartialEq, Eq)]
pub struct Screen {
    /// Stable across renames of the label: what a saved tab will name.
    pub id: &'static str,
    pub label: &'static str,
}

const fn screen(id: &'static str, label: &'static str) -> Screen {
    Screen { id, label }
}

pub const GROUPS: &[Group] = &[
    Group {
        label: "Cluster",
        screens: &[
            screen("overview", "Overview"),
            screen("problems", "Problems"),
            screen("nodes", "Nodes"),
            screen("namespaces", "Namespaces"),
            screen("events", "Events"),
        ],
    },
    Group {
        label: "Workloads",
        screens: &[
            screen("pods", "Pods"),
            screen("deployments", "Deployments"),
            screen("statefulsets", "StatefulSets"),
            screen("daemonsets", "DaemonSets"),
            screen("jobs", "Jobs and CronJobs"),
        ],
    },
    Group {
        label: "Config",
        screens: &[
            screen("configmaps", "ConfigMaps"),
            screen("secrets", "Secrets"),
        ],
    },
    Group {
        label: "Network",
        screens: &[
            screen("services", "Services"),
            screen("ingresses", "Ingresses"),
            screen("endpointslices", "EndpointSlices"),
            screen("networkpolicies", "NetworkPolicies"),
        ],
    },
    Group {
        label: "Storage",
        screens: &[
            screen("persistentvolumeclaims", "PersistentVolumeClaims"),
            screen("persistentvolumes", "PersistentVolumes"),
            screen("storageclasses", "StorageClasses"),
        ],
    },
    Group {
        label: "Access control",
        screens: &[
            screen("serviceaccounts", "ServiceAccounts"),
            screen("roles", "Roles"),
            screen("rolebindings", "RoleBindings"),
            screen("clusterroles", "ClusterRoles"),
            screen("clusterrolebindings", "ClusterRoleBindings"),
        ],
    },
    Group {
        label: "Investigate and operate",
        screens: &[
            screen("incidents", "Incidents"),
            screen("topology", "Topology"),
            screen("access", "Access explorer"),
            screen("helm", "Helm releases"),
            screen("forwards", "Port forwards"),
            screen("logs", "Logs"),
            screen("terminals", "Terminals"),
            screen("agent", "Agent"),
            screen("toolbox", "Toolbox"),
        ],
    },
];
