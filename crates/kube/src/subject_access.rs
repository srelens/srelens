//! `k8s.rbacSubjects` and `k8s.subjectAccess` — what RBAC grants one
//! ServiceAccount, User or Group, joined where the objects are (#157).
//!
//! `k8s.bindingsForServiceAccount` cannot answer this: it reads RoleBindings
//! only in the ServiceAccount's own namespace and sees only bindings that name
//! it directly, so a grant in another namespace, or one made to
//! `system:serviceaccounts`, is missing. The list capabilities return counts of
//! rules and subjects rather than the rules and subjects.
//!
//! The matching rules are the RBAC authorizer's own
//! (`plugin/pkg/auth/authorizer/rbac` in Kubernetes):
//!
//! - A ServiceAccount is the user `system:serviceaccount:<ns>:<name>`, in the
//!   groups `system:serviceaccounts`, `system:serviceaccounts:<ns>` and
//!   `system:authenticated`.
//! - A ServiceAccount subject with no namespace takes its RoleBinding's.
//! - A RoleBinding grants in its own namespace whatever role it names, and
//!   never grants `nonResourceURLs`.
//!
//! This is what RBAC grants, not everything an identity can do: a webhook or
//! node authorizer, a cloud IAM, and the `system:masters` bypass are outside
//! it. A user's own groups come from the identity provider and are nowhere in
//! the API, so the caller supplies them.
//!
//! ponytail: a cluster-scoped resource (`nodes`) granted through a RoleBinding
//! is reported in that namespace, where it has no effect. Telling the two apart
//! needs API discovery; add it if the row misleads.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use k8s_openapi::api::core::v1::ServiceAccount;
use k8s_openapi::api::rbac::v1::{
    ClusterRole, ClusterRoleBinding, PolicyRule, Role, RoleBinding, RoleRef, Subject,
};
use kube::api::ListParams;
use kube::Api;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use srelens_capability::{Annotations, Capability, CapabilityError};

use crate::client_cache::ClientCache;
use crate::connect::request_timeout;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub enum SubjectKind {
    ServiceAccount,
    User,
    Group,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
pub struct SubjectRef {
    pub kind: SubjectKind,
    pub name: String,
    /// Set for a ServiceAccount only.
    pub namespace: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SubjectAccessIn {
    pub context: String,
    pub kind: SubjectKind,
    pub name: String,
    /// The ServiceAccount's namespace. Required for one, ignored otherwise.
    #[serde(default)]
    pub namespace: String,
    /// Groups a User is in. The cluster does not know them, so name the ones
    /// that matter; the groups Kubernetes adds itself are always included.
    #[serde(default)]
    pub groups: Vec<String>,
}

/// Whether the role a binding names could be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RoleState {
    Found,
    /// The cluster has no such role, so the binding grants nothing.
    Missing,
    /// The roles could not be listed, so what this grants is not known.
    Unread,
}

/// One binding that applies to the subject.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Grant {
    /// "RoleBinding" or "ClusterRoleBinding".
    pub kind: String,
    pub name: String,
    /// Where the binding grants. Absent means the whole cluster.
    pub namespace: Option<String>,
    /// "Role" or "ClusterRole".
    #[serde(rename = "roleKind")]
    pub role_kind: String,
    #[serde(rename = "roleName")]
    pub role_name: String,
    #[serde(rename = "roleState")]
    pub role_state: RoleState,
    /// The binding's subjects that matched: the subject itself, or a group it is in.
    pub matched: Vec<SubjectRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct VerbGrant {
    pub verb: String,
    /// Indexes into `grants`: which bindings allow this verb.
    pub grants: Vec<usize>,
}

/// The verbs allowed on one resource (or one non-resource URL) in one scope.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Permission {
    /// Absent means the whole cluster.
    pub namespace: Option<String>,
    /// The API group: empty for the core group, `*` for every group.
    pub group: String,
    /// `pods`, `pods/log`, or `*`. Empty for a non-resource URL.
    pub resource: String,
    /// When not empty, only the objects with these names.
    #[serde(rename = "resourceNames")]
    pub resource_names: Vec<String>,
    /// A URL such as `/metrics`, for a rule that is not about a resource.
    pub url: Option<String>,
    pub verbs: Vec<VerbGrant>,
}

/// A kind the answer needed and could not list, so the answer is incomplete.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct UnreadKind {
    pub kind: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SubjectAccessOut {
    pub grants: Vec<Grant>,
    pub permissions: Vec<Permission>,
    pub unread: Vec<UnreadKind>,
}

/// What was listed. An `Err` is a kind that could not be read, with the reason.
struct Rbac {
    role_bindings: Result<Vec<RoleBinding>, String>,
    cluster_role_bindings: Result<Vec<ClusterRoleBinding>, String>,
    roles: Result<Vec<Role>, String>,
    cluster_roles: Result<Vec<ClusterRole>, String>,
}

/// The user name and groups the authorizer would see for a subject.
struct Identity {
    /// Absent for a Group, which is not a user.
    user: Option<String>,
    groups: BTreeSet<String>,
}

fn service_account_user(namespace: &str, name: &str) -> String {
    format!("system:serviceaccount:{namespace}:{name}")
}

fn identity(input: &SubjectAccessIn) -> Identity {
    let mut groups: BTreeSet<String> = BTreeSet::new();
    let user = match input.kind {
        SubjectKind::Group => {
            groups.insert(input.name.clone());
            None
        }
        SubjectKind::ServiceAccount => {
            groups.insert("system:serviceaccounts".into());
            groups.insert(format!("system:serviceaccounts:{}", input.namespace));
            groups.insert("system:authenticated".into());
            Some(service_account_user(&input.namespace, &input.name))
        }
        SubjectKind::User => {
            groups.extend(input.groups.iter().cloned());
            groups.insert(
                if input.name == "system:anonymous" {
                    "system:unauthenticated"
                } else {
                    "system:authenticated"
                }
                .into(),
            );
            Some(input.name.clone())
        }
    };
    Identity { user, groups }
}

/// A binding's subject as we name it, or nothing for one that can match nobody.
fn subject_ref(subject: &Subject, binding_namespace: Option<&str>) -> Option<SubjectRef> {
    let (kind, namespace) = match subject.kind.as_str() {
        "User" => (SubjectKind::User, None),
        "Group" => (SubjectKind::Group, None),
        "ServiceAccount" => {
            let own = subject.namespace.as_deref().filter(|ns| !ns.is_empty());
            (
                SubjectKind::ServiceAccount,
                Some(own.or(binding_namespace)?.to_string()),
            )
        }
        _ => return None,
    };
    Some(SubjectRef {
        kind,
        name: subject.name.clone(),
        namespace,
    })
}

impl Identity {
    fn is(&self, subject: &SubjectRef) -> bool {
        match (subject.kind, &subject.namespace) {
            (SubjectKind::Group, _) => self.groups.contains(&subject.name),
            (SubjectKind::ServiceAccount, Some(ns)) => {
                self.user.as_deref() == Some(&service_account_user(ns, &subject.name))
            }
            _ => self.user.as_deref() == Some(&subject.name),
        }
    }
}

/// The rules a binding's role holds, and whether that role could be read.
fn rules_of<'a>(
    rbac: &'a Rbac,
    role_ref: &RoleRef,
    namespace: Option<&str>,
) -> (RoleState, &'a [PolicyRule]) {
    // Only a RoleBinding can name a Role, and only one in its own namespace.
    let found = match (role_ref.kind.as_str(), namespace) {
        ("ClusterRole", _) => rbac.cluster_roles.as_ref().map(|roles| {
            roles
                .iter()
                .find(|r| r.metadata.name.as_deref() == Some(&role_ref.name))
                .map(|r| r.rules.as_deref().unwrap_or_default())
        }),
        ("Role", Some(ns)) => rbac.roles.as_ref().map(|roles| {
            roles
                .iter()
                .find(|r| {
                    r.metadata.name.as_deref() == Some(&role_ref.name)
                        && r.metadata.namespace.as_deref() == Some(ns)
                })
                .map(|r| r.rules.as_deref().unwrap_or_default())
        }),
        _ => Ok(None),
    };
    match found {
        Ok(Some(rules)) => (RoleState::Found, rules),
        Ok(None) => (RoleState::Missing, &[]),
        Err(_) => (RoleState::Unread, &[]),
    }
}

/// Scope, group, resource, URL and object names: what makes a row its own.
type PermissionKey = (Option<String>, String, String, Option<String>, Vec<String>);

fn resolve(input: &SubjectAccessIn, rbac: &Rbac) -> SubjectAccessOut {
    let identity = identity(input);
    let cluster_wide = rbac.cluster_role_bindings.iter().flatten().map(|b| {
        (
            "ClusterRoleBinding",
            &b.metadata.name,
            None,
            &b.role_ref,
            &b.subjects,
        )
    });
    let namespaced = rbac.role_bindings.iter().flatten().map(|b| {
        (
            "RoleBinding",
            &b.metadata.name,
            b.metadata.namespace.as_deref(),
            &b.role_ref,
            &b.subjects,
        )
    });
    let mut applies: Vec<(Grant, &[PolicyRule])> = cluster_wide
        .chain(namespaced)
        .filter_map(|(kind, name, namespace, role_ref, subjects)| {
            let matched: BTreeSet<SubjectRef> = subjects
                .iter()
                .flatten()
                .filter_map(|s| subject_ref(s, namespace))
                .filter(|s| identity.is(s))
                .collect();
            if matched.is_empty() {
                return None;
            }
            let (role_state, rules) = rules_of(rbac, role_ref, namespace);
            let grant = Grant {
                kind: kind.into(),
                name: name.clone().unwrap_or_default(),
                namespace: namespace.map(Into::into),
                role_kind: role_ref.kind.clone(),
                role_name: role_ref.name.clone(),
                role_state,
                matched: matched.into_iter().collect(),
            };
            Some((grant, rules))
        })
        .collect();
    applies.sort_by(|(a, _), (b, _)| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));

    let mut rows: BTreeMap<PermissionKey, BTreeMap<String, BTreeSet<usize>>> = BTreeMap::new();
    for (index, (grant, rules)) in applies.iter().enumerate() {
        for rule in *rules {
            let mut names = rule.resource_names.clone().unwrap_or_default();
            names.sort();
            names.dedup();
            let mut keys: Vec<PermissionKey> = Vec::new();
            for group in rule.api_groups.iter().flatten() {
                for resource in rule.resources.iter().flatten() {
                    keys.push((
                        grant.namespace.clone(),
                        group.clone(),
                        resource.clone(),
                        None,
                        names.clone(),
                    ));
                }
            }
            // The authorizer asks only ClusterRoleBindings about a URL.
            if grant.namespace.is_none() {
                for url in rule.non_resource_urls.iter().flatten() {
                    keys.push((
                        None,
                        String::new(),
                        String::new(),
                        Some(url.clone()),
                        vec![],
                    ));
                }
            }
            for key in keys {
                let verbs = rows.entry(key).or_default();
                for verb in &rule.verbs {
                    verbs.entry(verb.clone()).or_default().insert(index);
                }
            }
        }
    }

    let mut unread = Vec::new();
    let mut note = |kind: &str, error: Option<&String>| {
        if let Some(reason) = error {
            unread.push(UnreadKind {
                kind: kind.into(),
                reason: reason.clone(),
            });
        }
    };
    note(
        "ClusterRoleBinding",
        rbac.cluster_role_bindings.as_ref().err(),
    );
    note("RoleBinding", rbac.role_bindings.as_ref().err());
    note("ClusterRole", rbac.cluster_roles.as_ref().err());
    note("Role", rbac.roles.as_ref().err());

    SubjectAccessOut {
        grants: applies.into_iter().map(|(grant, _)| grant).collect(),
        permissions: rows
            .into_iter()
            .map(
                |((namespace, group, resource, url, resource_names), verbs)| Permission {
                    namespace,
                    group,
                    resource,
                    resource_names,
                    url,
                    verbs: verbs
                        .into_iter()
                        .map(|(verb, grants)| VerbGrant {
                            verb,
                            grants: grants.into_iter().collect(),
                        })
                        .collect(),
                },
            )
            .collect(),
        unread,
    }
}

fn subjects_of(
    service_accounts: &[ServiceAccount],
    role_bindings: &[RoleBinding],
    cluster_role_bindings: &[ClusterRoleBinding],
) -> Vec<SubjectRef> {
    let accounts = service_accounts.iter().map(|sa| SubjectRef {
        kind: SubjectKind::ServiceAccount,
        name: sa.metadata.name.clone().unwrap_or_default(),
        namespace: sa.metadata.namespace.clone(),
    });
    let namespaced = role_bindings.iter().flat_map(|b| {
        let ns = b.metadata.namespace.as_deref();
        b.subjects
            .iter()
            .flatten()
            .filter_map(move |s| subject_ref(s, ns))
    });
    let cluster_wide = cluster_role_bindings.iter().flat_map(|b| {
        b.subjects
            .iter()
            .flatten()
            .filter_map(|s| subject_ref(s, None))
    });
    accounts
        .chain(namespaced)
        .chain(cluster_wide)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Every object of a kind in the cluster, or why it could not be listed.
async fn list_all<K>(client: kube::Client) -> Result<Vec<K>, String>
where
    K: kube::Resource<DynamicType = ()> + Clone + std::fmt::Debug + serde::de::DeserializeOwned,
{
    let api: Api<K> = Api::all(client);
    match tokio::time::timeout(request_timeout(), api.list(&ListParams::default())).await {
        Ok(Ok(list)) => Ok(list.items),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("list {} timed out", K::plural(&()))),
    }
}

/// `k8s.subjectAccess` — the effective RBAC permissions of one subject.
pub fn subject_access_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<SubjectAccessIn, SubjectAccessOut, _, _>(
        "k8s.subjectAccess",
        "show what RBAC grants a ServiceAccount, User or Group across the cluster, and which bindings grant it",
        Annotations::READ_ONLY,
        move |input: SubjectAccessIn| {
            let cache = cache.clone();
            async move {
                check(&input)?;
                let client = cache.get(&input.context).await.map_err(CapabilityError::Handler)?;
                let (role_bindings, cluster_role_bindings, roles, cluster_roles) = tokio::join!(
                    list_all(client.clone()),
                    list_all(client.clone()),
                    list_all(client.clone()),
                    list_all(client),
                );
                let rbac = Rbac { role_bindings, cluster_role_bindings, roles, cluster_roles };
                Ok(resolve(&input, &rbac))
            }
        },
    )
}

fn check(input: &SubjectAccessIn) -> Result<(), CapabilityError> {
    if input.name.is_empty() {
        return Err(CapabilityError::InvalidInput(
            "a subject needs a name".into(),
        ));
    }
    if input.kind == SubjectKind::ServiceAccount && input.namespace.is_empty() {
        return Err(CapabilityError::InvalidInput(
            "a ServiceAccount needs a namespace".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RbacSubjectsIn {
    pub context: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RbacSubjectsOut {
    pub subjects: Vec<SubjectRef>,
    pub unread: Vec<UnreadKind>,
}

/// `k8s.rbacSubjects` — who there is to ask about. Users and Groups are not
/// objects in Kubernetes, so the only ones it can name are those in a binding.
pub fn rbac_subjects_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<RbacSubjectsIn, RbacSubjectsOut, _, _>(
        "k8s.rbacSubjects",
        "list every ServiceAccount, and every User and Group that an RBAC binding names",
        Annotations::READ_ONLY,
        move |input: RbacSubjectsIn| {
            let cache = cache.clone();
            async move {
                let client = cache
                    .get(&input.context)
                    .await
                    .map_err(CapabilityError::Handler)?;
                let (accounts, role_bindings, cluster_role_bindings) = tokio::join!(
                    list_all(client.clone()),
                    list_all(client.clone()),
                    list_all(client),
                );
                let mut unread = Vec::new();
                let accounts = or_unread(accounts, "ServiceAccount", &mut unread);
                let cluster_role_bindings =
                    or_unread(cluster_role_bindings, "ClusterRoleBinding", &mut unread);
                let role_bindings = or_unread(role_bindings, "RoleBinding", &mut unread);
                Ok(RbacSubjectsOut {
                    subjects: subjects_of(&accounts, &role_bindings, &cluster_role_bindings),
                    unread,
                })
            }
        },
    )
}

fn or_unread<K>(list: Result<Vec<K>, String>, kind: &str, unread: &mut Vec<UnreadKind>) -> Vec<K> {
    list.unwrap_or_else(|reason| {
        unread.push(UnreadKind {
            kind: kind.into(),
            reason,
        });
        vec![]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kube::core::ObjectMeta;
    use serde_json::json;

    fn meta(name: &str, namespace: Option<&str>) -> ObjectMeta {
        ObjectMeta {
            name: Some(name.into()),
            namespace: namespace.map(Into::into),
            ..Default::default()
        }
    }

    fn subject(kind: &str, name: &str, namespace: Option<&str>) -> Subject {
        Subject {
            kind: kind.into(),
            name: name.into(),
            namespace: namespace.map(Into::into),
            ..Default::default()
        }
    }

    fn role_ref(role: &str) -> RoleRef {
        let (kind, name) = role.split_once('/').unwrap();
        RoleRef {
            api_group: "rbac.authorization.k8s.io".into(),
            kind: kind.into(),
            name: name.into(),
        }
    }

    fn rb(ns: &str, name: &str, role: &str, subjects: Vec<Subject>) -> RoleBinding {
        RoleBinding {
            metadata: meta(name, Some(ns)),
            role_ref: role_ref(role),
            subjects: Some(subjects),
        }
    }

    fn crb(name: &str, role: &str, subjects: Vec<Subject>) -> ClusterRoleBinding {
        ClusterRoleBinding {
            metadata: meta(name, None),
            role_ref: role_ref(role),
            subjects: Some(subjects),
        }
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn rule(verbs: &[&str], groups: &[&str], resources: &[&str]) -> PolicyRule {
        PolicyRule {
            verbs: strings(verbs),
            api_groups: Some(strings(groups)),
            resources: Some(strings(resources)),
            ..Default::default()
        }
    }

    fn role(ns: &str, name: &str, rules: Vec<PolicyRule>) -> Role {
        Role {
            metadata: meta(name, Some(ns)),
            rules: Some(rules),
        }
    }

    fn cluster_role(name: &str, rules: Vec<PolicyRule>) -> ClusterRole {
        ClusterRole {
            metadata: meta(name, None),
            rules: Some(rules),
            ..Default::default()
        }
    }

    fn rbac(
        rbs: Vec<RoleBinding>,
        crbs: Vec<ClusterRoleBinding>,
        roles: Vec<Role>,
        cluster_roles: Vec<ClusterRole>,
    ) -> Rbac {
        Rbac {
            role_bindings: Ok(rbs),
            cluster_role_bindings: Ok(crbs),
            roles: Ok(roles),
            cluster_roles: Ok(cluster_roles),
        }
    }

    fn who(kind: SubjectKind, name: &str, namespace: &str) -> SubjectAccessIn {
        SubjectAccessIn {
            context: "c".into(),
            kind,
            name: name.into(),
            namespace: namespace.into(),
            groups: vec![],
        }
    }

    fn builder() -> SubjectAccessIn {
        who(SubjectKind::ServiceAccount, "builder", "ci")
    }

    fn builder_subject() -> Subject {
        subject("ServiceAccount", "builder", Some("ci"))
    }

    fn grant_names(out: &SubjectAccessOut) -> Vec<&str> {
        out.grants.iter().map(|g| g.name.as_str()).collect()
    }

    /// "ns|group|resource: verb[grants] …", one line per permission.
    fn lines(out: &SubjectAccessOut) -> Vec<String> {
        out.permissions
            .iter()
            .map(|p| {
                let verbs: Vec<String> = p
                    .verbs
                    .iter()
                    .map(|v| format!("{}{:?}", v.verb, v.grants))
                    .collect();
                format!(
                    "{}|{}|{}: {}",
                    p.namespace.as_deref().unwrap_or("<cluster>"),
                    p.group,
                    p.url.as_deref().unwrap_or(&p.resource),
                    verbs.join(" ")
                )
            })
            .collect()
    }

    #[test]
    fn reads_the_payload_the_core_wrapper_sends() {
        let input: SubjectAccessIn = serde_json::from_value(json!({
            "context": "c", "kind": "ServiceAccount", "name": "builder",
            "namespace": "ci", "groups": ["ops"],
        }))
        .unwrap();
        assert_eq!(input.kind, SubjectKind::ServiceAccount);
        assert_eq!(input.namespace, "ci");
        assert_eq!(input.groups, ["ops"]);
    }

    #[test]
    fn a_sample_binding_set_aggregates_into_effective_permissions_with_their_source() {
        let out = resolve(
            &builder(),
            &rbac(
                vec![
                    rb("ci", "deploy", "Role/deployer", vec![builder_subject()]),
                    // Another namespace than the ServiceAccount's own.
                    rb("prod", "look", "ClusterRole/view", vec![builder_subject()]),
                    rb(
                        "ci",
                        "other",
                        "Role/deployer",
                        vec![subject("ServiceAccount", "other", Some("ci"))],
                    ),
                ],
                vec![crb(
                    "everywhere",
                    "ClusterRole/view",
                    vec![builder_subject()],
                )],
                vec![
                    role(
                        "ci",
                        "deployer",
                        vec![
                            rule(&["patch", "get"], &["apps"], &["deployments"]),
                            rule(&["get"], &[""], &["pods", "pods/log"]),
                            rule(&["list"], &[""], &["pods"]),
                        ],
                    ),
                    // The same name in another namespace is another role.
                    role("prod", "deployer", vec![rule(&["*"], &["*"], &["*"])]),
                ],
                vec![cluster_role("view", vec![rule(&["get"], &[""], &["pods"])])],
            ),
        );
        assert_eq!(grant_names(&out), ["everywhere", "deploy", "look"]);
        assert_eq!(
            lines(&out),
            [
                "<cluster>||pods: get[0]",
                "ci||pods: get[1] list[1]",
                "ci||pods/log: get[1]",
                "ci|apps|deployments: get[1] patch[1]",
                "prod||pods: get[2]",
            ]
        );
        assert!(out.unread.is_empty());
    }

    #[test]
    fn two_bindings_that_allow_the_same_verb_are_both_named() {
        let out = resolve(
            &builder(),
            &rbac(
                vec![],
                vec![
                    crb("a", "ClusterRole/view", vec![builder_subject()]),
                    crb("b", "ClusterRole/edit", vec![builder_subject()]),
                ],
                vec![],
                vec![
                    cluster_role("view", vec![rule(&["get"], &[""], &["pods"])]),
                    cluster_role("edit", vec![rule(&["get", "delete"], &[""], &["pods"])]),
                ],
            ),
        );
        assert_eq!(lines(&out), ["<cluster>||pods: delete[1] get[0, 1]"]);
    }

    #[test]
    fn a_service_account_holds_what_its_built_in_groups_and_user_name_are_granted() {
        let out = resolve(
            &builder(),
            &rbac(
                vec![],
                vec![
                    crb(
                        "1-all-sas",
                        "ClusterRole/view",
                        vec![subject("Group", "system:serviceaccounts", None)],
                    ),
                    crb(
                        "2-ci-sas",
                        "ClusterRole/view",
                        vec![subject("Group", "system:serviceaccounts:ci", None)],
                    ),
                    crb(
                        "3-authed",
                        "ClusterRole/view",
                        vec![subject("Group", "system:authenticated", None)],
                    ),
                    crb(
                        "4-user",
                        "ClusterRole/view",
                        vec![subject("User", "system:serviceaccount:ci:builder", None)],
                    ),
                    crb(
                        "5-prod-sas",
                        "ClusterRole/view",
                        vec![subject("Group", "system:serviceaccounts:prod", None)],
                    ),
                    crb(
                        "6-same-name",
                        "ClusterRole/view",
                        vec![subject("User", "builder", None)],
                    ),
                    crb(
                        "7-anon",
                        "ClusterRole/view",
                        vec![subject("Group", "system:unauthenticated", None)],
                    ),
                ],
                vec![],
                vec![cluster_role("view", vec![rule(&["get"], &[""], &["pods"])])],
            ),
        );
        assert_eq!(
            grant_names(&out),
            ["1-all-sas", "2-ci-sas", "3-authed", "4-user"]
        );
        assert_eq!(
            out.grants[0].matched,
            [SubjectRef {
                kind: SubjectKind::Group,
                name: "system:serviceaccounts".into(),
                namespace: None
            }]
        );
    }

    #[test]
    fn a_service_account_subject_without_a_namespace_takes_its_role_bindings() {
        let bare = || vec![subject("ServiceAccount", "builder", None)];
        let out = resolve(
            &builder(),
            &rbac(
                vec![
                    rb("ci", "here", "Role/r", bare()),
                    rb("prod", "there", "Role/r", bare()),
                ],
                vec![crb("nowhere", "ClusterRole/r", bare())],
                vec![],
                vec![],
            ),
        );
        assert_eq!(grant_names(&out), ["here"]);
        assert_eq!(out.grants[0].matched[0].namespace.as_deref(), Some("ci"));
    }

    #[test]
    fn a_user_is_matched_by_name_by_the_groups_given_and_as_authenticated() {
        let mut input = who(SubjectKind::User, "ana", "");
        input.groups = vec!["ops".into()];
        let data = rbac(
            vec![],
            vec![
                crb(
                    "1-user",
                    "ClusterRole/r",
                    vec![subject("User", "ana", None)],
                ),
                crb(
                    "2-group",
                    "ClusterRole/r",
                    vec![subject("Group", "ops", None)],
                ),
                crb(
                    "3-authed",
                    "ClusterRole/r",
                    vec![subject("Group", "system:authenticated", None)],
                ),
                crb(
                    "4-group-named-ana",
                    "ClusterRole/r",
                    vec![subject("Group", "ana", None)],
                ),
                crb(
                    "5-sas",
                    "ClusterRole/r",
                    vec![subject("Group", "system:serviceaccounts", None)],
                ),
                crb(
                    "6-anon",
                    "ClusterRole/r",
                    vec![subject("Group", "system:unauthenticated", None)],
                ),
            ],
            vec![],
            vec![],
        );
        assert_eq!(
            grant_names(&resolve(&input, &data)),
            ["1-user", "2-group", "3-authed"]
        );
        // The one user who is not authenticated.
        let anonymous = who(SubjectKind::User, "system:anonymous", "");
        assert_eq!(grant_names(&resolve(&anonymous, &data)), ["6-anon"]);
    }

    #[test]
    fn a_group_is_only_itself() {
        let out = resolve(
            &who(SubjectKind::Group, "ops", ""),
            &rbac(
                vec![],
                vec![
                    crb(
                        "1-group",
                        "ClusterRole/r",
                        vec![subject("Group", "ops", None)],
                    ),
                    crb(
                        "2-user",
                        "ClusterRole/r",
                        vec![subject("User", "ops", None)],
                    ),
                    crb(
                        "3-authed",
                        "ClusterRole/r",
                        vec![subject("Group", "system:authenticated", None)],
                    ),
                ],
                vec![],
                vec![],
            ),
        );
        assert_eq!(grant_names(&out), ["1-group"]);
    }

    #[test]
    fn a_role_binding_never_grants_non_resource_urls() {
        let metrics = || PolicyRule {
            verbs: strings(&["get"]),
            non_resource_urls: Some(strings(&["/metrics"])),
            ..Default::default()
        };
        let out = resolve(
            &builder(),
            &rbac(
                vec![rb(
                    "ci",
                    "scoped",
                    "ClusterRole/metrics",
                    vec![builder_subject()],
                )],
                vec![crb("wide", "ClusterRole/metrics", vec![builder_subject()])],
                vec![],
                vec![cluster_role("metrics", vec![metrics()])],
            ),
        );
        assert_eq!(lines(&out), ["<cluster>||/metrics: get[0]"]);
    }

    #[test]
    fn a_rule_limited_to_named_objects_stays_apart_from_an_unlimited_one() {
        let named = PolicyRule {
            resource_names: Some(strings(&["b", "a"])),
            ..rule(&["update"], &[""], &["secrets"])
        };
        let out = resolve(
            &builder(),
            &rbac(
                vec![rb("ci", "x", "Role/r", vec![builder_subject()])],
                vec![],
                vec![role(
                    "ci",
                    "r",
                    vec![rule(&["get"], &[""], &["secrets"]), named],
                )],
                vec![],
            ),
        );
        assert_eq!(out.permissions.len(), 2);
        assert_eq!(
            lines(&out),
            ["ci||secrets: get[0]", "ci||secrets: update[0]"]
        );
        assert!(out.permissions[0].resource_names.is_empty());
        assert_eq!(out.permissions[1].resource_names, ["a", "b"]);
    }

    #[test]
    fn a_binding_to_a_role_that_does_not_exist_is_shown_and_grants_nothing() {
        let out = resolve(
            &builder(),
            &rbac(
                vec![rb("ci", "dangling", "Role/gone", vec![builder_subject()])],
                vec![],
                vec![],
                vec![],
            ),
        );
        assert_eq!(out.grants[0].role_state, RoleState::Missing);
        assert!(out.permissions.is_empty());
    }

    #[test]
    fn a_refused_list_is_reported_and_never_read_as_an_absence() {
        let mut data = rbac(
            vec![rb("ci", "deploy", "Role/deployer", vec![builder_subject()])],
            vec![],
            vec![],
            vec![],
        );
        data.roles = Err("roles is forbidden".into());
        data.cluster_role_bindings = Err("timed out".into());
        let out = resolve(&builder(), &data);
        assert_eq!(out.grants[0].role_state, RoleState::Unread);
        assert_eq!(
            out.unread,
            [
                UnreadKind {
                    kind: "ClusterRoleBinding".into(),
                    reason: "timed out".into()
                },
                UnreadKind {
                    kind: "Role".into(),
                    reason: "roles is forbidden".into()
                },
            ]
        );
    }

    #[test]
    fn subjects_are_the_service_accounts_and_everyone_a_binding_names_once_each() {
        let sa = ServiceAccount {
            metadata: meta("builder", Some("ci")),
            ..Default::default()
        };
        let out = subjects_of(
            &[sa],
            &[rb(
                "ci",
                "x",
                "Role/r",
                vec![
                    builder_subject(),
                    subject("ServiceAccount", "bare", None),
                    subject("User", "ana", None),
                ],
            )],
            &[crb(
                "y",
                "ClusterRole/r",
                vec![subject("Group", "ops", None), subject("User", "ana", None)],
            )],
        );
        let labels: Vec<String> = out
            .iter()
            .map(|s| {
                format!(
                    "{:?} {}/{}",
                    s.kind,
                    s.namespace.as_deref().unwrap_or("-"),
                    s.name
                )
            })
            .collect();
        assert_eq!(
            labels,
            [
                "ServiceAccount ci/bare",
                "ServiceAccount ci/builder",
                "User -/ana",
                "Group -/ops"
            ]
        );
    }

    #[test]
    fn a_subject_that_names_nobody_is_refused() {
        assert!(check(&builder()).is_ok());
        assert!(check(&who(SubjectKind::User, "ana", "")).is_ok());
        assert!(check(&who(SubjectKind::User, "", "")).is_err());
        assert!(check(&who(SubjectKind::ServiceAccount, "builder", "")).is_err());
    }

    #[test]
    fn capabilities_are_read_only_with_their_ids() {
        let cache = ClientCache::new(std::path::PathBuf::from("/x"));
        let access = subject_access_capability(cache.clone());
        let subjects = rbac_subjects_capability(cache);
        assert_eq!(access.id, "k8s.subjectAccess");
        assert_eq!(subjects.id, "k8s.rbacSubjects");
        assert!(access.annotations.read_only && subjects.annotations.read_only);
    }
}
