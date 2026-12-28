//! `k8s.rbacSubjects` and `k8s.subjectAccess` — what RBAC grants one
//! ServiceAccount, User or Group — and `k8s.whoCan`, the same question in
//! reverse, joined where the objects are (#157).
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

use futures::StreamExt;
use k8s_openapi::api::core::v1::{Namespace, ServiceAccount};
use k8s_openapi::api::rbac::v1::{
    ClusterRole, ClusterRoleBinding, PolicyRule, Role, RoleBinding, RoleRef, Subject,
};
use k8s_openapi::NamespaceResourceScope;
use kube::api::ListParams;
use kube::Api;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use srelens_capability::{Annotations, Capability, CapabilityError};

use crate::client_cache::{ClientCache, DiscoveryIndex};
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
    /// The namespaces it could not be listed in, when the others were read.
    /// Empty when it is not known which are missing.
    pub namespaces: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SubjectAccessOut {
    pub grants: Vec<Grant>,
    pub permissions: Vec<Permission>,
    pub unread: Vec<UnreadKind>,
}

/// What could be listed of one kind.
struct Listed<K> {
    items: Vec<K>,
    gap: Option<Gap>,
}

/// What a list is missing.
struct Gap {
    reason: String,
    /// The namespaces that were read, one by one.
    read: BTreeSet<String>,
    /// Those known to have been refused. Empty when nothing says which.
    refused: Vec<String>,
}

impl<K> Listed<K> {
    fn failed(reason: String) -> Self {
        Listed {
            items: vec![],
            gap: Some(Gap {
                reason,
                read: BTreeSet::new(),
                refused: vec![],
            }),
        }
    }

    /// Whether an object that is not in `items` does not exist.
    fn covers(&self, namespace: Option<&str>) -> bool {
        match &self.gap {
            None => true,
            Some(gap) => namespace.is_some_and(|ns| gap.read.contains(ns)),
        }
    }

    fn note_unread(&self, kind: &str, unread: &mut Vec<UnreadKind>) {
        if let Some(gap) = &self.gap {
            unread.push(UnreadKind {
                kind: kind.into(),
                reason: gap.reason.clone(),
                namespaces: gap.refused.clone(),
            });
        }
    }
}

struct Rbac {
    role_bindings: Listed<RoleBinding>,
    cluster_role_bindings: Listed<ClusterRoleBinding>,
    roles: Listed<Role>,
    cluster_roles: Listed<ClusterRole>,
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
    let mut service_account = |namespace: &str| {
        groups.insert("system:serviceaccounts".into());
        groups.insert(format!("system:serviceaccounts:{namespace}"));
    };
    match input.kind {
        SubjectKind::ServiceAccount => service_account(&input.namespace),
        SubjectKind::User => {
            // A ServiceAccount's token signs in as a user of this name.
            let account = input.name.strip_prefix("system:serviceaccount:");
            if let Some((namespace, _)) = account.and_then(|a| a.split_once(':')) {
                service_account(namespace);
            }
        }
        SubjectKind::Group => {}
    }
    let user = match input.kind {
        SubjectKind::Group => {
            groups.insert(input.name.clone());
            None
        }
        SubjectKind::ServiceAccount => {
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
    let (rules, covered) = match (role_ref.kind.as_str(), namespace) {
        ("ClusterRole", _) => (
            rbac.cluster_roles
                .items
                .iter()
                .find(|r| r.metadata.name.as_deref() == Some(&role_ref.name))
                .map(|r| &r.rules),
            rbac.cluster_roles.covers(None),
        ),
        ("Role", Some(ns)) => (
            rbac.roles
                .items
                .iter()
                .find(|r| {
                    r.metadata.name.as_deref() == Some(&role_ref.name)
                        && r.metadata.namespace.as_deref() == Some(ns)
                })
                .map(|r| &r.rules),
            rbac.roles.covers(Some(ns)),
        ),
        _ => (None, true),
    };
    match rules {
        Some(rules) => (RoleState::Found, rules.as_deref().unwrap_or_default()),
        None if covered => (RoleState::Missing, &[]),
        None => (RoleState::Unread, &[]),
    }
}

/// Scope, group, resource, URL and object names: what makes a row its own.
type PermissionKey = (Option<String>, String, String, Option<String>, Vec<String>);

/// Every binding that names someone `keep` accepts, with its role's rules,
/// cluster-wide ones first. `matched` holds only the subjects kept.
fn bindings_of(rbac: &Rbac, keep: impl Fn(&SubjectRef) -> bool) -> Vec<(Grant, &[PolicyRule])> {
    let cluster_wide = rbac.cluster_role_bindings.items.iter().map(|b| {
        (
            "ClusterRoleBinding",
            &b.metadata.name,
            None,
            &b.role_ref,
            &b.subjects,
        )
    });
    let namespaced = rbac.role_bindings.items.iter().map(|b| {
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
                .filter(|s| keep(s))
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
    applies
}

fn unread_of(rbac: &Rbac) -> Vec<UnreadKind> {
    let mut unread = Vec::new();
    rbac.cluster_role_bindings
        .note_unread("ClusterRoleBinding", &mut unread);
    rbac.role_bindings.note_unread("RoleBinding", &mut unread);
    rbac.cluster_roles.note_unread("ClusterRole", &mut unread);
    rbac.roles.note_unread("Role", &mut unread);
    unread
}

/// The one verb whose request never carries an object's name, so that a rule
/// limited to named objects cannot match it. `create` is not another: a POST
/// has no name, but a server-side apply that creates the object does.
const NAMELESS: &str = "deletecollection";

fn resolve(input: &SubjectAccessIn, rbac: &Rbac) -> SubjectAccessOut {
    let identity = identity(input);
    let applies = bindings_of(rbac, |s| identity.is(s));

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
                for verb in &rule.verbs {
                    if !names.is_empty() && verb == NAMELESS {
                        continue;
                    }
                    let verbs = rows.entry(key.clone()).or_default();
                    verbs.entry(verb.clone()).or_default().insert(index);
                }
            }
        }
    }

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
        unread: unread_of(rbac),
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

/// How many namespaces are listed at once.
const IN_FLIGHT: usize = 8;

/// One list, or why it could not be had and whether that was a refusal.
async fn list<K>(api: Api<K>) -> Result<Vec<K>, (String, bool)>
where
    K: kube::Resource<DynamicType = ()> + Clone + std::fmt::Debug + serde::de::DeserializeOwned,
{
    match tokio::time::timeout(request_timeout(), api.list(&ListParams::default())).await {
        Ok(Ok(list)) => Ok(list.items),
        Ok(Err(e)) => {
            let refused = matches!(&e, kube::Error::Api(status) if status.code == 403);
            Err((e.to_string(), refused))
        }
        Err(_) => Err((format!("list {} timed out", K::plural(&())), false)),
    }
}

/// Every object of a cluster-scoped kind.
async fn list_all<K>(client: kube::Client) -> Listed<K>
where
    K: kube::Resource<DynamicType = ()> + Clone + std::fmt::Debug + serde::de::DeserializeOwned,
{
    match list(Api::all(client)).await {
        Ok(items) => Listed { items, gap: None },
        Err((reason, _)) => Listed::failed(reason),
    }
}

/// Where to read a namespaced kind.
struct Namespaces {
    /// The only namespace asked about, when there is one.
    only: Option<String>,
    /// Every namespace, or why they could not be listed. Asked for once.
    all: tokio::sync::OnceCell<Result<Vec<String>, String>>,
}

impl Namespaces {
    fn new(only: &str) -> Self {
        Namespaces {
            only: (!only.is_empty()).then(|| only.to_string()),
            all: tokio::sync::OnceCell::new(),
        }
    }

    /// Those to read when the whole cluster may not be, and why there may be others.
    async fn to_read(&self, client: &kube::Client) -> (Vec<String>, Option<String>) {
        let all = self.all.get_or_init(|| async {
            let names = list(Api::<Namespace>::all(client.clone())).await;
            let names = names.map_err(|(reason, _)| reason)?.into_iter();
            Ok(names.filter_map(|n| n.metadata.name).collect())
        });
        match all.await {
            Ok(names) => (names.clone(), None),
            Err(reason) => (
                vec![client.default_namespace().to_string()],
                Some(reason.clone()),
            ),
        }
    }
}

/// Every object of a namespaced kind, or those of the only namespace asked
/// about. When RBAC refuses the list for the whole
/// cluster, each namespace is asked instead: someone who runs a few namespaces
/// may still read those.
async fn list_namespaced<K>(client: kube::Client, namespaces: &Namespaces) -> Listed<K>
where
    K: kube::Resource<DynamicType = (), Scope = NamespaceResourceScope>
        + Clone
        + std::fmt::Debug
        + serde::de::DeserializeOwned,
{
    let api = match &namespaces.only {
        Some(only) => Api::namespaced(client.clone(), only),
        None => Api::all(client.clone()),
    };
    let refusal = match list(api).await {
        Ok(items) => return Listed { items, gap: None },
        Err((reason, true)) if namespaces.only.is_none() => reason,
        Err((reason, _)) => return Listed::failed(reason),
    };
    let (names, others) = namespaces.to_read(&client).await;
    // One limit for all of them, or a slow cluster with many namespaces would
    // hold the answer for as many timeouts.
    let deadline = tokio::time::Instant::now() + request_timeout();
    let answers: Vec<(String, Result<Vec<K>, String>)> = futures::stream::iter(names)
        .map(|ns| {
            let api = Api::namespaced(client.clone(), &ns);
            async move {
                let items = match tokio::time::timeout_at(deadline, list(api)).await {
                    Ok(items) => items.map_err(|(reason, _)| reason),
                    Err(_) => Err(format!("list {} in {ns} timed out", K::plural(&()))),
                };
                (ns, items)
            }
        })
        .buffered(IN_FLIGHT)
        .collect()
        .await;

    let mut items = Vec::new();
    let mut read = BTreeSet::new();
    let mut refused = Vec::new();
    let mut reason = None;
    for (ns, answer) in answers {
        match answer {
            Ok(found) => {
                items.extend(found);
                read.insert(ns);
            }
            Err(why) => {
                reason.get_or_insert(why);
                refused.push(ns);
            }
        }
    }
    if read.is_empty() {
        return Listed::failed(refusal);
    }
    if let Some(why) = others {
        let only: Vec<&str> = read.iter().map(String::as_str).collect();
        reason = Some(format!("{why}, so only {} was read", only.join(", ")));
    }
    Listed {
        items,
        gap: reason.map(|reason| Gap {
            reason,
            read,
            refused,
        }),
    }
}

/// `only` is the one namespace the answer is about, or empty for all of them.
async fn read_rbac(client: kube::Client, only: &str) -> Rbac {
    let namespaces = Namespaces::new(only);
    let (role_bindings, cluster_role_bindings, roles, cluster_roles) = tokio::join!(
        list_namespaced(client.clone(), &namespaces),
        list_all(client.clone()),
        list_namespaced(client.clone(), &namespaces),
        list_all(client),
    );
    Rbac {
        role_bindings,
        cluster_role_bindings,
        roles,
        cluster_roles,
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
                Ok(resolve(&input, &read_rbac(client, "").await))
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
pub struct WhoCanIn {
    pub context: String,
    /// `get`, `create`, `impersonate`, or `*` for those allowed every verb.
    pub verb: String,
    /// The resource's API group. Empty for the core group.
    #[serde(default)]
    pub group: String,
    /// The plural, with a subresource after a slash: `pods`, `pods/exec`.
    pub resource: String,
    /// Where it would be done. Empty asks about every namespace.
    #[serde(default)]
    pub namespace: String,
}

/// A binding that allows the action; its `matched` is everyone it names.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct WhoCanGrant {
    #[serde(flatten)]
    pub grant: Grant,
    /// When not empty, the action is allowed only on the objects with these names.
    #[serde(rename = "resourceNames")]
    pub resource_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct WhoCanOut {
    pub grants: Vec<WhoCanGrant>,
    pub unread: Vec<UnreadKind>,
}

impl WhoCanIn {
    /// The authorizer's own match of a rule against a request.
    fn is_allowed_by(&self, rule: &PolicyRule) -> bool {
        let has = |list: &Option<Vec<String>>, wanted: &str| {
            list.iter().flatten().any(|v| v == "*" || v == wanted)
        };
        let subresource = self.resource.split_once('/').map(|(_, sub)| sub);
        let resource = has(&rule.resources, &self.resource)
            || subresource.is_some_and(|sub| {
                let everywhere = format!("*/{sub}");
                rule.resources.iter().flatten().any(|r| *r == everywhere)
            });
        resource
            && rule.verbs.iter().any(|v| v == "*" || *v == self.verb)
            && has(&rule.api_groups, &self.group)
            && !(self.verb == NAMELESS && rule.resource_names.iter().flatten().next().is_some())
    }

    /// Whether a binding in this scope can grant the action at all.
    fn is_asked_in(&self, namespace: Option<&str>, cluster_scoped: bool) -> bool {
        let Some(namespace) = namespace else {
            return true;
        };
        // One Namespace is requested in itself, so a RoleBinding there can
        // grant it; every other cluster-scoped request has no namespace. The
        // group is not asked about on purpose: the API server takes the
        // namespace from `namespaces/<name>` in the URL whatever the group, so
        // this holds for a custom resource named `namespaces` too.
        let itself = self.resource.split('/').next() == Some("namespaces")
            && !matches!(
                self.verb.as_str(),
                "create" | "list" | "watch" | "deletecollection"
            );
        (!cluster_scoped || itself) && (self.namespace.is_empty() || self.namespace == namespace)
    }
}

/// Whether the resource has no namespace, so that no RoleBinding grants it.
/// `None` when `served` does not name it.
fn is_cluster_scoped(input: &WhoCanIn, served: &DiscoveryIndex) -> Option<bool> {
    let plural = input.resource.split('/').next().unwrap_or_default();
    // Users, groups and the rest are not served, only ServiceAccounts are.
    if input.verb == "impersonate" {
        return Some(plural != "serviceaccounts");
    }
    // A RoleBinding may refer to a ClusterRole, and `bind` is then asked in the
    // RoleBinding's namespace. `*` takes in `bind`.
    if matches!(input.verb.as_str(), "bind" | "*")
        && input.group == "rbac.authorization.k8s.io"
        && plural == "clusterroles"
    {
        return Some(false);
    }
    served
        .all_resources()
        .iter()
        .find(|r| r.ar.group == input.group && r.ar.plural == plural)
        .map(|r| !r.namespaced)
}

/// `is_cluster_scoped`, asking the cluster again about a resource that the
/// cached discovery does not name: its CRD may be newer than the cache.
async fn scope_of(cache: &ClientCache, input: &WhoCanIn) -> Result<bool, String> {
    let cached = cache.get_discovery(&input.context).await?;
    if let Some(scoped) = is_cluster_scoped(input, &cached) {
        return Ok(scoped);
    }
    let fresh = cache.discover_cluster(&input.context).await?;
    is_cluster_scoped(input, &fresh).ok_or_else(|| {
        let plural = input.resource.split('/').next().unwrap_or_default();
        let dot = if input.group.is_empty() { "" } else { "." };
        format!(
            "the cluster does not list {plural}{dot}{}, so a RoleBinding shown here may not grant it",
            input.group
        )
    })
}

fn who_can(input: &WhoCanIn, cluster_scoped: bool, rbac: &Rbac) -> WhoCanOut {
    let grants = bindings_of(rbac, |_| true)
        .into_iter()
        .filter(|(grant, _)| input.is_asked_in(grant.namespace.as_deref(), cluster_scoped))
        .filter_map(|(grant, rules)| {
            let names: Vec<&[String]> = rules
                .iter()
                .filter(|rule| input.is_allowed_by(rule))
                .map(|rule| rule.resource_names.as_deref().unwrap_or_default())
                .collect();
            if names.is_empty() {
                return None;
            }
            // One rule without names covers every object, whatever the others say.
            let every = names.iter().any(|n| n.is_empty());
            let resource_names = match &grant.namespace {
                // Asked in the Namespace it is about, so only that one is reached.
                Some(own) if cluster_scoped => {
                    if !every && !names.iter().any(|n| n.contains(own)) {
                        return None;
                    }
                    vec![own.clone()]
                }
                _ if every => vec![],
                _ => {
                    let all: BTreeSet<&String> = names.into_iter().flatten().collect();
                    all.into_iter().cloned().collect()
                }
            };
            Some(WhoCanGrant {
                grant,
                resource_names,
            })
        })
        .collect();
    WhoCanOut {
        grants,
        unread: unread_of(rbac),
    }
}

/// `k8s.whoCan` — the reverse of `k8s.subjectAccess`: who RBAC allows one action.
pub fn who_can_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<WhoCanIn, WhoCanOut, _, _>(
        "k8s.whoCan",
        "list the ServiceAccounts, Users and Groups that RBAC allows a verb on a resource, and which bindings allow it",
        Annotations::READ_ONLY,
        move |input: WhoCanIn| {
            let cache = cache.clone();
            async move {
                if input.verb.is_empty() || input.resource.is_empty() {
                    return Err(CapabilityError::InvalidInput(
                        "an action needs a verb and a resource".into(),
                    ));
                }
                let client = cache.get(&input.context).await.map_err(CapabilityError::Handler)?;
                let (scope, rbac) = tokio::join!(scope_of(&cache, &input), read_rbac(client, &input.namespace));
                // Unknown counts as namespaced: that lists a binding too many
                // rather than leaving one out, and the answer says so.
                let mut out = who_can(&input, *scope.as_ref().unwrap_or(&false), &rbac);
                if let Err(reason) = scope {
                    out.unread.push(UnreadKind { kind: "APIResource".into(), reason, namespaces: vec![] });
                }
                Ok(out)
            }
        },
    )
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
                let namespaces = Namespaces::new("");
                let (accounts, role_bindings, cluster_role_bindings) = tokio::join!(
                    list_namespaced(client.clone(), &namespaces),
                    list_namespaced(client.clone(), &namespaces),
                    list_all(client),
                );
                let mut unread = Vec::new();
                accounts.note_unread("ServiceAccount", &mut unread);
                cluster_role_bindings.note_unread("ClusterRoleBinding", &mut unread);
                role_bindings.note_unread("RoleBinding", &mut unread);
                Ok(RbacSubjectsOut {
                    subjects: subjects_of(
                        &accounts.items,
                        &role_bindings.items,
                        &cluster_role_bindings.items,
                    ),
                    unread,
                })
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_cache::DiscoveredResource;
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
        fn whole<K>(items: Vec<K>) -> Listed<K> {
            Listed { items, gap: None }
        }
        Rbac {
            role_bindings: whole(rbs),
            cluster_role_bindings: whole(crbs),
            roles: whole(roles),
            cluster_roles: whole(cluster_roles),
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
    fn a_rule_limited_to_named_objects_never_grants_a_whole_collection() {
        let named = |verbs: &[&str], resources: &[&str]| PolicyRule {
            resource_names: Some(strings(&["a"])),
            ..rule(verbs, &[""], resources)
        };
        let out = resolve(
            &builder(),
            &rbac(
                vec![rb("ci", "x", "Role/r", vec![builder_subject()])],
                vec![],
                vec![role(
                    "ci",
                    "r",
                    vec![
                        named(&["create", "deletecollection", "get"], &["secrets"]),
                        named(&["deletecollection"], &["configmaps"]),
                    ],
                )],
                vec![],
            ),
        );
        assert_eq!(lines(&out), ["ci||secrets: create[0] get[0]"]);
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
        data.roles = Listed::failed("roles is forbidden".into());
        data.cluster_role_bindings = Listed::failed("timed out".into());
        let out = resolve(&builder(), &data);
        assert_eq!(out.grants[0].role_state, RoleState::Unread);
        assert_eq!(
            out.unread,
            [
                UnreadKind {
                    kind: "ClusterRoleBinding".into(),
                    reason: "timed out".into(),
                    namespaces: vec![]
                },
                UnreadKind {
                    kind: "Role".into(),
                    reason: "roles is forbidden".into(),
                    namespaces: vec![]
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

    fn action(verb: &str, group: &str, resource: &str) -> WhoCanIn {
        WhoCanIn {
            context: "c".into(),
            verb: verb.into(),
            group: group.into(),
            resource: resource.into(),
            namespace: String::new(),
        }
    }

    /// "binding@scope: subject, subject [names]", one line per binding.
    fn who_lines(out: &WhoCanOut) -> Vec<String> {
        out.grants
            .iter()
            .map(|g| {
                let who: Vec<&str> = g.grant.matched.iter().map(|s| s.name.as_str()).collect();
                format!(
                    "{}@{}: {} {:?}",
                    g.grant.name,
                    g.grant.namespace.as_deref().unwrap_or("<cluster>"),
                    who.join(", "),
                    g.resource_names
                )
            })
            .collect()
    }

    /// One ClusterRoleBinding per rule, each to a User named after it.
    fn each_rule(rules: Vec<(&str, PolicyRule)>) -> Rbac {
        rbac(
            vec![],
            rules
                .iter()
                .map(|(n, _)| {
                    crb(
                        n,
                        &format!("ClusterRole/{n}"),
                        vec![subject("User", n, None)],
                    )
                })
                .collect(),
            vec![],
            rules
                .into_iter()
                .map(|(n, r)| cluster_role(n, vec![r]))
                .collect(),
        )
    }

    fn allowed(out: &WhoCanOut) -> Vec<&str> {
        out.grants.iter().map(|g| g.grant.name.as_str()).collect()
    }

    #[test]
    fn who_can_reads_the_payload_the_core_wrapper_sends() {
        let input: WhoCanIn = serde_json::from_value(json!({
            "context": "c", "verb": "get", "group": "apps", "resource": "deployments",
            "namespace": "ci",
        }))
        .unwrap();
        assert_eq!(
            (input.group.as_str(), input.namespace.as_str()),
            ("apps", "ci")
        );
    }

    #[test]
    fn who_can_names_everyone_in_each_binding_that_allows_the_action() {
        let out = who_can(
            &action("delete", "", "pods"),
            false,
            &rbac(
                vec![
                    rb(
                        "ci",
                        "deploy",
                        "Role/deployer",
                        vec![builder_subject(), subject("User", "ana", None)],
                    ),
                    rb("ci", "look", "ClusterRole/view", vec![builder_subject()]),
                    rb("ci", "dangling", "Role/gone", vec![builder_subject()]),
                    // Allows it, to nobody.
                    rb("ci", "empty", "Role/deployer", vec![]),
                ],
                vec![crb(
                    "admins",
                    "ClusterRole/admin",
                    vec![subject("Group", "ops", None)],
                )],
                vec![role(
                    "ci",
                    "deployer",
                    vec![rule(&["get", "delete"], &[""], &["pods"])],
                )],
                vec![
                    cluster_role("view", vec![rule(&["get"], &[""], &["pods"])]),
                    cluster_role("admin", vec![rule(&["*"], &["*"], &["*"])]),
                ],
            ),
        );
        assert_eq!(
            who_lines(&out),
            ["admins@<cluster>: ops []", "deploy@ci: builder, ana []"]
        );
        assert_eq!(out.grants[0].grant.role_state, RoleState::Found);
        assert!(out.unread.is_empty());
    }

    #[test]
    fn who_can_matches_a_rule_as_the_authorizer_does() {
        let data = each_rule(vec![
            ("a-exact", rule(&["create"], &[""], &["pods/exec"])),
            ("b-any-resource", rule(&["create"], &[""], &["*"])),
            ("c-any-exec", rule(&["create"], &[""], &["*/exec"])),
            ("d-any-group", rule(&["create"], &["*"], &["pods/exec"])),
            ("e-any-verb", rule(&["*"], &[""], &["pods/exec"])),
            // None of these reaches a pod's exec.
            ("f-parent", rule(&["create"], &[""], &["pods"])),
            ("g-every-subresource", rule(&["create"], &[""], &["pods/*"])),
            (
                "h-other-group",
                rule(&["create"], &["apps"], &["pods/exec"]),
            ),
            ("i-other-verb", rule(&["get"], &[""], &["pods/exec"])),
            ("j-suffix", rule(&["create"], &[""], &["*/xec"])),
        ]);
        assert_eq!(
            allowed(&who_can(&action("create", "", "pods/exec"), false, &data)),
            [
                "a-exact",
                "b-any-resource",
                "c-any-exec",
                "d-any-group",
                "e-any-verb"
            ]
        );
        // A rule for a subresource says nothing about the resource itself.
        assert_eq!(
            allowed(&who_can(&action("create", "", "pods"), false, &data)),
            ["b-any-resource", "f-parent"]
        );
        // Asked for every verb, only a rule that says so answers.
        assert_eq!(
            allowed(&who_can(&action("*", "", "pods/exec"), false, &data)),
            ["e-any-verb"]
        );
    }

    #[test]
    fn who_can_in_one_namespace_keeps_the_cluster_wide_bindings() {
        let data = rbac(
            vec![
                rb("ci", "in-ci", "ClusterRole/r", vec![builder_subject()]),
                rb("prod", "in-prod", "ClusterRole/r", vec![builder_subject()]),
            ],
            vec![crb("wide", "ClusterRole/r", vec![builder_subject()])],
            vec![],
            vec![cluster_role("r", vec![rule(&["get"], &[""], &["pods"])])],
        );
        let mut input = action("get", "", "pods");
        assert_eq!(
            allowed(&who_can(&input, false, &data)),
            ["wide", "in-ci", "in-prod"]
        );
        input.namespace = "prod".into();
        assert_eq!(allowed(&who_can(&input, false, &data)), ["wide", "in-prod"]);
    }

    #[test]
    fn a_role_binding_grants_no_cluster_scoped_resource_but_its_own_namespace() {
        let any = rule(&["*"], &["*"], &["*"]);
        let data = rbac(
            vec![rb("ci", "scoped", "ClusterRole/r", vec![builder_subject()])],
            vec![crb("wide", "ClusterRole/r", vec![builder_subject()])],
            vec![],
            vec![cluster_role("r", vec![any])],
        );
        let ask = |verb: &str, resource: &str| who_can(&action(verb, "", resource), true, &data);
        assert_eq!(allowed(&ask("get", "nodes")), ["wide"]);
        // A request for one Namespace is made in that namespace; a list is not.
        assert_eq!(allowed(&ask("delete", "namespaces")), ["wide", "scoped"]);
        assert_eq!(allowed(&ask("list", "namespaces")), ["wide"]);
        assert_eq!(allowed(&ask("create", "namespaces")), ["wide"]);
        // In any group: RBAC sees the namespace in the URL, not the resource's scope.
        let custom = action("get", "example.com", "namespaces");
        assert_eq!(allowed(&who_can(&custom, true, &data)), ["wide", "scoped"]);
    }

    #[test]
    fn a_role_binding_reaches_no_namespace_object_but_its_own() {
        let named = |names: &[&str]| PolicyRule {
            resource_names: Some(strings(names)),
            ..rule(&["get"], &[""], &["namespaces"])
        };
        let to = |ns: &str, name: &str| {
            rb(
                ns,
                name,
                &format!("ClusterRole/{name}"),
                vec![builder_subject()],
            )
        };
        let data = rbac(
            vec![to("ci", "any"), to("ci", "both"), to("ci", "other")],
            vec![crb("wide", "ClusterRole/other", vec![builder_subject()])],
            vec![],
            vec![
                cluster_role("any", vec![rule(&["get"], &[""], &["namespaces"])]),
                cluster_role("both", vec![named(&["ci", "prod"])]),
                cluster_role("other", vec![named(&["prod"])]),
            ],
        );
        assert_eq!(
            who_lines(&who_can(&action("get", "", "namespaces"), true, &data)),
            [
                "wide@<cluster>: builder [\"prod\"]",
                "any@ci: builder [\"ci\"]",
                "both@ci: builder [\"ci\"]",
            ]
        );
    }

    #[test]
    fn the_scope_of_a_resource_is_the_clusters_answer() {
        let mut index = DiscoveryIndex::new();
        for (group, kind, plural, namespaced) in [
            ("", "Node", "nodes", false),
            ("", "Pod", "pods", true),
            (
                "rbac.authorization.k8s.io",
                "ClusterRole",
                "clusterroles",
                false,
            ),
            // The same plural in two groups, with two scopes.
            ("metrics.k8s.io", "PodMetrics", "pods", false),
        ] {
            index.insert(DiscoveredResource {
                ar: kube::core::ApiResource {
                    group: group.into(),
                    version: "v1".into(),
                    api_version: String::new(),
                    kind: kind.into(),
                    plural: plural.into(),
                },
                namespaced,
            });
        }
        let scoped = |verb: &str, group: &str, resource: &str| {
            is_cluster_scoped(&action(verb, group, resource), &index)
        };
        assert_eq!(scoped("get", "", "nodes"), Some(true));
        assert_eq!(scoped("get", "", "nodes/proxy"), Some(true));
        assert_eq!(scoped("get", "", "pods"), Some(false));
        assert_eq!(scoped("create", "", "pods/exec"), Some(false));
        assert_eq!(scoped("get", "metrics.k8s.io", "pods"), Some(true));
        // A RoleBinding to a ClusterRole asks for `bind` in its own namespace.
        assert_eq!(
            scoped("bind", "rbac.authorization.k8s.io", "clusterroles"),
            Some(false)
        );
        assert_eq!(
            scoped("*", "rbac.authorization.k8s.io", "clusterroles"),
            Some(false)
        );
        assert_eq!(
            scoped("escalate", "rbac.authorization.k8s.io", "clusterroles"),
            Some(true)
        );
        // Nobody serves these; the API server asks about them with no namespace.
        assert_eq!(scoped("impersonate", "", "users"), Some(true));
        assert_eq!(scoped("impersonate", "", "serviceaccounts"), Some(false));
        // Not served, as far as this index knows.
        assert_eq!(scoped("get", "example.com", "widgets"), None);
    }

    /// The context `prod`, whose own namespace is `dev`: each list answers with
    /// the items `answer` gives for its path, or fails with that status.
    async fn cluster(
        answer: impl Fn(&str) -> Result<serde_json::Value, u16> + Send + 'static,
    ) -> Arc<ClientCache> {
        let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
            let path = request.uri().path().to_string();
            let (status, body) = match answer(&path) {
                Ok(items) => (
                    200,
                    json!({ "kind": "List", "apiVersion": "v1", "metadata": {}, "items": items }),
                ),
                Err(status) => (
                    status,
                    json!({
                        "kind": "Status", "apiVersion": "v1", "status": "Failure",
                        "message": format!("{path} says {status}"), "reason": "", "code": status,
                    }),
                ),
            };
            let response = http::Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(kube::client::Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap();
            async move { Ok::<_, std::convert::Infallible>(response) }
        });
        let cache = ClientCache::new_many(vec![]);
        cache
            .preload("prod", kube::Client::new(service, "dev"))
            .await;
        cache
    }

    /// A cluster where no namespaced list may cover every namespace. `readable`
    /// ones may be listed one by one, each with a binding to a Role of its own;
    /// `names` is what listing the namespaces answers.
    async fn limited(names: Result<&[&str], u16>, readable: &[&'static str]) -> Arc<ClientCache> {
        let names = names.map(|names| {
            let meta = |n: &&str| json!({ "metadata": { "name": n } });
            json!(names.iter().map(meta).collect::<Vec<_>>())
        });
        let readable = readable.to_vec();
        cluster(move |path| {
            let kind = path.rsplit('/').next().unwrap();
            match (kind, path.split_once("/namespaces/")) {
                ("clusterroles" | "clusterrolebindings", _) => Ok(json!([])),
                ("namespaces", _) => names.clone(),
                (_, Some((_, rest))) => {
                    let ns = rest.split('/').next().unwrap();
                    if !readable.contains(&ns) {
                        return Err(403);
                    }
                    Ok(match kind {
                        "rolebindings" => {
                            json!([rb(ns, "deploy", "Role/deployer", vec![builder_subject()])])
                        }
                        "roles" => json!([Role {
                            metadata: meta("deployer", Some(ns)),
                            rules: Some(vec![rule(&["get"], &[""], &["pods"])]),
                        }]),
                        _ => json!([{ "metadata": { "name": "app", "namespace": ns } }]),
                    })
                }
                _ => Err(403),
            }
        })
        .await
    }

    async fn builder_access(cache: Arc<ClientCache>) -> serde_json::Value {
        let input = json!({
            "context": "prod", "kind": "ServiceAccount", "name": "builder", "namespace": "ci",
        });
        (subject_access_capability(cache).handler)(input)
            .await
            .unwrap()
    }

    /// Each binding's namespace and whether its role was read.
    fn granted_in(out: &serde_json::Value) -> Vec<String> {
        let grants = out["grants"].as_array().unwrap().iter();
        grants
            .map(|g| {
                format!(
                    "{}: {}",
                    g["namespace"].as_str().unwrap(),
                    g["roleState"].as_str().unwrap()
                )
            })
            .collect()
    }

    fn unread_in(out: &serde_json::Value) -> Vec<String> {
        let unread = out["unread"].as_array().unwrap().iter();
        unread
            .map(|u| format!("{} {}", u["kind"].as_str().unwrap(), u["namespaces"]))
            .collect()
    }

    #[tokio::test]
    async fn a_refused_list_is_read_one_namespace_at_a_time() {
        let out = builder_access(limited(Ok(&["ci", "prod", "web"]), &["ci", "web"]).await).await;
        assert_eq!(granted_in(&out), ["ci: found", "web: found"]);
        assert_eq!(
            unread_in(&out),
            ["RoleBinding [\"prod\"]", "Role [\"prod\"]"]
        );
        let reason = out["unread"][0]["reason"].as_str().unwrap();
        assert!(reason.contains("/namespaces/prod/rolebindings"), "{reason}");
    }

    #[tokio::test]
    async fn namespaces_that_can_all_be_read_leave_nothing_unread() {
        let out = builder_access(limited(Ok(&["ci", "web"]), &["ci", "web"]).await).await;
        assert_eq!(granted_in(&out), ["ci: found", "web: found"]);
        assert_eq!(out["unread"], json!([]));
    }

    #[tokio::test]
    async fn no_readable_namespace_is_a_list_that_was_refused() {
        let out = builder_access(limited(Ok(&["ci", "web"]), &[]).await).await;
        assert_eq!(out["grants"], json!([]));
        assert_eq!(unread_in(&out), ["RoleBinding []", "Role []"]);
    }

    #[tokio::test]
    async fn the_contexts_own_namespace_is_read_when_namespaces_cannot_be_listed() {
        let out = builder_access(limited(Err(403), &["dev"]).await).await;
        assert_eq!(granted_in(&out), ["dev: found"]);
        assert_eq!(unread_in(&out), ["RoleBinding []", "Role []"]);
        let reason = out["unread"][0]["reason"].as_str().unwrap();
        assert!(reason.contains("only dev was read"), "{reason}");
    }

    #[tokio::test]
    async fn a_role_in_a_namespace_that_was_refused_is_unread_not_missing() {
        let bindings = |ns: &str| json!([rb(ns, "deploy", "Role/gone", vec![builder_subject()])]);
        let cache = cluster(move |path| match path.rsplit('/').next().unwrap() {
            "clusterroles" | "clusterrolebindings" => Ok(json!([])),
            "namespaces" => Ok(json!([
                { "metadata": { "name": "ci" } },
                { "metadata": { "name": "web" } },
            ])),
            "rolebindings" if path.contains("/ci/") => Ok(bindings("ci")),
            "rolebindings" if path.contains("/web/") => Ok(bindings("web")),
            "roles" if path.contains("/ci/") => Ok(json!([])),
            _ => Err(403),
        })
        .await;
        assert_eq!(
            granted_in(&builder_access(cache).await),
            ["ci: missing", "web: unread"]
        );
    }

    #[tokio::test]
    async fn a_list_that_failed_is_not_asked_for_again_in_every_namespace() {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = asked.clone();
        let cache = cluster(move |path| {
            log.lock().unwrap().push(path.to_string());
            match path.rsplit('/').next().unwrap() {
                "clusterroles" | "clusterrolebindings" => Ok(json!([])),
                _ => Err(500),
            }
        })
        .await;
        assert_eq!(
            unread_in(&builder_access(cache).await),
            ["RoleBinding []", "Role []"]
        );
        let asked = asked.lock().unwrap();
        assert!(!asked.iter().any(|p| p.contains("namespaces")), "{asked:?}");
    }

    #[tokio::test]
    async fn who_can_in_one_namespace_needs_no_other() {
        let cache = limited(Err(403), &["ci"]).await;
        cache.preload_discovery("prod", pods_only()).await;
        let input = json!({
            "context": "prod", "verb": "get", "resource": "pods", "namespace": "ci",
        });
        let out = (who_can_capability(cache).handler)(input).await.unwrap();
        assert_eq!(granted_in(&out), ["ci: found"]);
        assert_eq!(out["unread"], json!([]));
    }

    #[tokio::test]
    async fn who_can_in_one_namespace_never_lists_the_whole_cluster() {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = asked.clone();
        let cache = cluster(move |path| {
            log.lock().unwrap().push(path.to_string());
            Ok(json!([]))
        })
        .await;
        cache.preload_discovery("prod", pods_only()).await;
        let input = json!({
            "context": "prod", "verb": "get", "resource": "pods", "namespace": "ci",
        });
        (who_can_capability(cache).handler)(input).await.unwrap();
        let mut asked = asked.lock().unwrap().clone();
        asked.sort();
        let rbac = "/apis/rbac.authorization.k8s.io/v1";
        assert_eq!(
            asked,
            [
                format!("{rbac}/clusterrolebindings"),
                format!("{rbac}/clusterroles"),
                format!("{rbac}/namespaces/ci/rolebindings"),
                format!("{rbac}/namespaces/ci/roles"),
            ]
        );
    }

    #[tokio::test]
    async fn the_subjects_are_those_of_every_readable_namespace() {
        let cache = limited(Ok(&["ci", "prod"]), &["ci"]).await;
        let input = json!({ "context": "prod" });
        let out = (rbac_subjects_capability(cache).handler)(input)
            .await
            .unwrap();
        assert_eq!(
            out["subjects"],
            json!([
                { "kind": "ServiceAccount", "name": "app", "namespace": "ci" },
                { "kind": "ServiceAccount", "name": "builder", "namespace": "ci" },
            ])
        );
        assert_eq!(
            unread_in(&out),
            ["ServiceAccount [\"prod\"]", "RoleBinding [\"prod\"]"]
        );
    }

    fn pods_only() -> DiscoveryIndex {
        let mut index = DiscoveryIndex::new();
        index.insert(DiscoveredResource {
            ar: kube::core::ApiResource::erase::<k8s_openapi::api::core::v1::Pod>(&()),
            namespaced: true,
        });
        index
    }

    /// A token for a ServiceAccount signs in as this user, and Kubernetes adds
    /// the same groups however it is asked about.
    #[test]
    fn a_service_accounts_user_name_is_in_the_service_accounts_groups() {
        let user = who(SubjectKind::User, "system:serviceaccount:ci:builder", "");
        assert_eq!(identity(&user).groups, identity(&builder()).groups);
        assert_eq!(identity(&user).user, identity(&builder()).user);
    }

    /// `k8s.whoCan` for `get` on `plural`, on a cluster that has gained the
    /// cluster-scoped CRD `widgets` since its discovery was cached.
    async fn who_can_get_since_a_new_crd(plural: &str) -> serde_json::Value {
        let role = cluster_role(
            "custom",
            vec![rule(&["get"], &["example.com"], &["widgets", "gadgets"])],
        );
        let binding = rb(
            "ci",
            "custom",
            "ClusterRole/custom",
            vec![builder_subject()],
        );
        let cache = cluster(move |path| match path.rsplit('/').next().unwrap() {
            "customresourcedefinitions" => Ok(json!([{
                "metadata": { "name": "widgets.example.com" },
                "spec": {
                    "group": "example.com",
                    "scope": "Cluster",
                    "names": { "kind": "Widget", "plural": "widgets" },
                    "versions": [{ "name": "v1", "served": true, "storage": true }],
                },
            }])),
            "clusterroles" => Ok(json!([role])),
            "rolebindings" => Ok(json!([binding])),
            "roles" | "clusterrolebindings" => Ok(json!([])),
            _ => Err(404),
        })
        .await;
        cache.preload_discovery("prod", DiscoveryIndex::new()).await;
        let input = json!({
            "context": "prod", "verb": "get", "group": "example.com", "resource": plural,
        });
        (who_can_capability(cache).handler)(input).await.unwrap()
    }

    #[tokio::test]
    async fn who_can_asks_again_about_a_resource_added_since_discovery() {
        let out = who_can_get_since_a_new_crd("widgets").await;
        assert_eq!(
            out["grants"],
            json!([]),
            "no RoleBinding grants a cluster-scoped resource"
        );
        assert_eq!(out["unread"], json!([]));
    }

    #[tokio::test]
    async fn who_can_says_when_the_cluster_does_not_serve_the_resource() {
        let out = who_can_get_since_a_new_crd("gadgets").await;
        assert_eq!(out["grants"][0]["name"], "custom");
        assert_eq!(
            out["unread"],
            json!([{
                "kind": "APIResource",
                "reason": "the cluster does not list gadgets.example.com, so a RoleBinding shown here may not grant it",
                "namespaces": [],
            }])
        );
    }

    #[test]
    fn who_can_says_when_only_named_objects_are_covered() {
        let named = |verbs: &[&str], names: &[&str]| PolicyRule {
            resource_names: Some(strings(names)),
            ..rule(verbs, &[""], &["secrets"])
        };
        let data = rbac(
            vec![],
            vec![
                crb("1-named", "ClusterRole/named", vec![builder_subject()]),
                crb("2-both", "ClusterRole/both", vec![builder_subject()]),
            ],
            vec![],
            vec![
                cluster_role(
                    "named",
                    vec![
                        named(&["get", "create", "deletecollection"], &["b", "a"]),
                        named(&["get"], &["c", "a"]),
                    ],
                ),
                cluster_role(
                    "both",
                    vec![named(&["get"], &["a"]), rule(&["get"], &[""], &["secrets"])],
                ),
            ],
        );
        assert_eq!(
            who_lines(&who_can(&action("get", "", "secrets"), false, &data)),
            [
                "1-named@<cluster>: builder [\"a\", \"b\", \"c\"]",
                "2-both@<cluster>: builder []"
            ]
        );
        // A server-side apply creates an object by name, though a POST cannot.
        assert_eq!(
            who_lines(&who_can(&action("create", "", "secrets"), false, &data)),
            ["1-named@<cluster>: builder [\"a\", \"b\"]"]
        );
        assert!(
            who_can(&action("deletecollection", "", "secrets"), false, &data)
                .grants
                .is_empty()
        );
    }

    #[test]
    fn who_can_reports_a_refused_list() {
        let mut data = rbac(vec![], vec![], vec![], vec![]);
        data.roles = Listed::failed("roles is forbidden".into());
        assert_eq!(
            who_can(&action("get", "", "pods"), false, &data).unread,
            [UnreadKind {
                kind: "Role".into(),
                reason: "roles is forbidden".into(),
                namespaces: vec![]
            }]
        );
    }

    #[test]
    fn capabilities_are_read_only_with_their_ids() {
        let cache = ClientCache::new(std::path::PathBuf::from("/x"));
        let access = subject_access_capability(cache.clone());
        let subjects = rbac_subjects_capability(cache.clone());
        let who = who_can_capability(cache);
        assert_eq!(who.id, "k8s.whoCan");
        assert!(who.annotations.read_only);
        assert_eq!(access.id, "k8s.subjectAccess");
        assert_eq!(subjects.id, "k8s.rbacSubjects");
        assert!(access.annotations.read_only && subjects.annotations.read_only);
    }
}
