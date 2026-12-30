//! The navigation of the 1.5 design: the screens a cluster has, in the groups
//! and the order the design draws them.
//!
//! Custom resources are not here. They are the cluster's own list, so they
//! arrive with the screen that asks a cluster for it.

use gpui_kit::assets::{AllAssets, IconName};

/// The icons the app loads. The kit's default set is about a hundred of
/// them and leaves out most of the groups' icons below, and an icon that is
/// not in the set draws as nothing, without a word.
pub fn icons() -> AllAssets {
    AllAssets
}

pub struct Group {
    pub label: &'static str,
    pub icon: IconName,
    /// Whether the design opens on this group's screens or on its heading
    /// alone.
    pub open: bool,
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
        icon: IconName::Server,
        open: true,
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
        icon: IconName::Layers,
        open: true,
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
        icon: IconName::File,
        open: true,
        screens: &[
            screen("configmaps", "ConfigMaps"),
            screen("secrets", "Secrets"),
        ],
    },
    Group {
        label: "Network",
        icon: IconName::Network,
        open: false,
        screens: &[
            screen("services", "Services"),
            screen("ingresses", "Ingresses"),
            screen("endpointslices", "EndpointSlices"),
            screen("networkpolicies", "NetworkPolicies"),
        ],
    },
    Group {
        label: "Storage",
        icon: IconName::Database,
        open: false,
        screens: &[
            screen("persistentvolumeclaims", "PersistentVolumeClaims"),
            screen("persistentvolumes", "PersistentVolumes"),
            screen("storageclasses", "StorageClasses"),
        ],
    },
    Group {
        label: "Access control",
        icon: IconName::Shield,
        open: false,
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
        icon: IconName::Compass,
        open: true,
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

#[cfg(test)]
mod tests {
    use super::{icons, GROUPS};
    use gpui_kit::assets::IconName;
    use gpui_kit::AssetSource as _;

    #[test]
    fn every_icon_the_frame_draws_is_in_the_set_the_app_loads() {
        // The groups' icons, and the home button's.
        for icon in GROUPS
            .iter()
            .map(|group| group.icon)
            .chain([IconName::House])
        {
            let path = icon.path();
            assert!(matches!(icons().load(&path), Ok(Some(_))), "{path}");
        }
    }
}
