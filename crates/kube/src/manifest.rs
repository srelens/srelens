//! The `k8s.getManifest` capability — fetch any supported resource as YAML via
//! kube-rs's dynamic API, so a single capability serves every resource type.

use std::collections::BTreeMap;
use std::sync::Arc;

use kube::api::{Api, DynamicObject, ListParams, Patch, PatchParams, ValidationDirective};
use kube::core::{discovery::Scope, ApiResource, GroupVersionKind};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};
use srelens_capability::yaml;
use srelens_capability::{Annotations, Capability, CapabilityError};

use crate::client_cache::ClientCache;
use crate::connect::request_timeout;

/// Identifying fields of a manifest document.
#[derive(Debug, Clone)]
pub struct ResourceRef {
    pub api_version: String,
    pub kind: String,
    pub name: String,
    pub namespace: Option<String>,
}

/// Pull the identifying fields from a parsed manifest document.
pub fn resource_ref(value: &serde_json::Value) -> Option<ResourceRef> {
    let s = |path: &[&str]| -> Option<String> {
        let mut cur = value;
        for key in path {
            cur = cur.get(key)?;
        }
        cur.as_str().map(String::from)
    };
    Some(ResourceRef {
        api_version: s(&["apiVersion"])?,
        kind: s(&["kind"])?,
        name: s(&["metadata", "name"])?,
        namespace: s(&["metadata", "namespace"]),
    })
}

/// Side-by-side alignment tag for one diff row.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DiffTag {
    Same,
    Insert,
    Delete,
    Replace,
}

/// One aligned row of a side-by-side diff. `left` is the current (live) line,
/// `right` the proposed line; either is `None` for a pure insert/delete.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct DiffRow {
    pub tag: DiffTag,
    pub left: Option<String>,
    pub right: Option<String>,
}

/// Compute line-aligned side-by-side rows. Consecutive deletes followed by
/// inserts pair into `Replace` rows; leftovers become `Delete`/`Insert`.
pub fn align_rows(current: &str, proposed: &str) -> Vec<DiffRow> {
    let diff = TextDiff::from_lines(current, proposed);
    let mut rows = Vec::new();
    let mut pending: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let flush = |rows: &mut Vec<DiffRow>, pending: &mut std::collections::VecDeque<String>| {
        while let Some(left) = pending.pop_front() {
            rows.push(DiffRow {
                tag: DiffTag::Delete,
                left: Some(left),
                right: None,
            });
        }
    };
    for change in diff.iter_all_changes() {
        let line = change
            .value()
            .strip_suffix('\n')
            .unwrap_or(change.value())
            .to_string();
        match change.tag() {
            ChangeTag::Equal => {
                flush(&mut rows, &mut pending);
                rows.push(DiffRow {
                    tag: DiffTag::Same,
                    left: Some(line.clone()),
                    right: Some(line),
                });
            }
            ChangeTag::Delete => pending.push_back(line),
            ChangeTag::Insert => {
                if let Some(left) = pending.pop_front() {
                    rows.push(DiffRow {
                        tag: DiffTag::Replace,
                        left: Some(left),
                        right: Some(line),
                    });
                } else {
                    rows.push(DiffRow {
                        tag: DiffTag::Insert,
                        left: None,
                        right: Some(line),
                    });
                }
            }
        }
    }
    flush(&mut rows, &mut pending);
    rows
}

/// Split a multi-document YAML string into parsed JSON values, skipping empty
/// or whitespace/comment-only documents. Single source of truth for apply-all.
pub fn split_documents(yaml: &str) -> Result<Vec<serde_json::Value>, CapabilityError> {
    yaml::documents(yaml).map_err(|e| CapabilityError::Handler(format!("parse yaml: {e}")))
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ManifestIn {
    pub context: String,
    /// Kubernetes Kind, e.g. "Pod", "Deployment", "Node".
    pub kind: String,
    /// Namespace (ignored for cluster-scoped kinds).
    #[serde(default)]
    pub namespace: Option<String>,
    pub name: String,
    // Optional dynamic GVK + plural for custom resources not in `gvk_for`.
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub plural: Option<String>,
}

/// Build the dynamic `ApiResource` for an `apiVersion` (`group/version`, or a
/// bare `version` for the core group) that a caller has already discovered.
///
/// `gvk_for` resolves by kind name alone, and a kind name is not an identity:
/// MetalLB's `metallb.io/v1beta2 BGPPeer` and Calico's cluster-scoped
/// `crd.projectcalico.org/v1 BGPPeer` share one. The table can only name one
/// of them, so a caller that knows which CRD a row came from — the BGP
/// dashboard carries it on the row — says so here instead of resolving by
/// name and hoping. Returns `None` for an empty or malformed `apiVersion`,
/// where the name-only table remains the caller's answer.
pub fn api_resource_for_api_version(api_version: &str, kind: &str) -> Option<ApiResource> {
    let api_version = api_version.trim();
    if api_version.is_empty() || kind.trim().is_empty() {
        return None;
    }
    // `version` or `group/version`, both parts present and neither carrying
    // whitespace. `Some` means "pinned" to the caller, which then queries
    // this resource instead of falling back to the name-only table, so a
    // shape that is not an apiVersion — `/v1`, `metallb.io/v1/extra` — is
    // refused here rather than handed to `from_gvk` to make something of.
    let parts: Vec<&str> = api_version.split('/').collect();
    let (group, version) = match parts.as_slice() {
        [version] => ("", *version),
        [group, version] if !group.is_empty() => (*group, *version),
        _ => return None,
    };
    if version.is_empty()
        || group.chars().any(char::is_whitespace)
        || version.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some(ApiResource::from_gvk(&GroupVersionKind::gvk(
        group, version, kind,
    )))
}

/// Resolve the (ApiResource, namespaced) for a request: a dynamic CRD GVK if
/// group/version/plural are supplied, else the static `gvk_for` table.
#[allow(dead_code)]
fn resolve_api_resource(input: &ManifestIn) -> Result<(ApiResource, bool), CapabilityError> {
    resolve_kind(
        &input.kind,
        input.namespace.as_deref(),
        input.group.as_deref(),
        input.version.as_deref(),
        input.plural.as_deref(),
    )
}

/// The one resolver `getObject`, `getManifest` and `listResource` share, so a
/// kind one of them can reach the others can too (#932). `deleteResource`
/// resolves through it as well (#1025), so what can be listed can be deleted.
///
/// With group, version and plural all given it is a custom resource, built
/// from them; its scope is not known here, so a namespace given means
/// namespaced and none means cluster-wide — which for a list is also "every
/// namespace". Otherwise the kind must be in the built-in table, and the
/// refusal says what to pass for one that is not: an agent that is told only
/// "unsupported kind" does not learn that the tool can read it.
pub(crate) fn resolve_kind(
    kind: &str,
    namespace: Option<&str>,
    group: Option<&str>,
    version: Option<&str>,
    plural: Option<&str>,
) -> Result<(ApiResource, bool), CapabilityError> {
    if let (Some(g), Some(v), Some(p)) = (group, version, plural) {
        // Each becomes a path segment of the request, so each must be a name
        // Kubernetes could have given it; the core group is the empty one.
        use crate::collections::{check_name, NameRule};
        for (what, value, rule) in [
            ("group", g, NameRule::Subdomain),
            ("version", v, NameRule::Label),
            ("plural", p, NameRule::Label),
        ] {
            if !(what == "group" && value.is_empty()) {
                check_name(value, rule)
                    .map_err(|why| CapabilityError::Handler(format!("{what} {value:?} is not valid: {why}")))?;
            }
        }
        let namespaced = namespace.is_some_and(|s| !s.is_empty());
        // The plural decides what the request reaches; the caller's kind is
        // only a label. Where the group and plural are a built-in kind's, that
        // kind is the identity, so every check made on it — a Secret's values
        // being blanked above all — sees what is actually being read.
        let kind = match gvk_for(p) {
            Some((gvk, _)) if gvk.group == g => gvk.kind,
            _ => kind.to_string(),
        };
        return Ok((crate::crds::custom_api_resource(g, v, &kind, p), namespaced));
    }
    let (gvk, namespaced) = gvk_for(kind).ok_or_else(|| {
        CapabilityError::Handler(format!(
            "unsupported kind: {kind}; for a custom resource, pass its group, version and plural \
             (e.g. group \"traefik.io\", version \"v1alpha1\", plural \"ingressroutes\")"
        ))
    })?;
    Ok((ApiResource::from_gvk(&gvk), namespaced))
}

/// Resolve the (ApiResource, namespaced) dynamically using ClientCache, with fallback to discovery.
async fn resolve_manifest_in(
    cache: &ClientCache,
    input: &ManifestIn,
) -> Result<(ApiResource, bool), CapabilityError> {
    cache
        .resolve_resource(
            &input.context,
            &input.kind,
            input.group.as_deref(),
            input.version.as_deref(),
            input.plural.as_deref(),
            input.namespace.as_deref().is_some_and(|ns| !ns.is_empty()),
        )
        .await
        .map_err(CapabilityError::Handler)
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ManifestOut {
    pub yaml: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ObjectOut {
    pub object: serde_json::Value,
}

/// What a `fields` entry means, said once for both tools that take it.
/// What a `fields` entry means, for the error that refuses one. The
/// arguments' doc comments say the same to an MCP client through the schema.
const FIELDS_HELP: &str = "kubectl-style JSONPath, each starting with '.', e.g. \
    .status.allocatable, .metadata.labels['app.kubernetes.io/name'] or \
    .status.conditions[?(@.type==\"Ready\")].status";

/// Bounds on what a caller may ask for (#633): every path is walked once per
/// item. Thirty-two matches the printer columns `listCustomResource` evaluates.
const MAX_FIELDS: usize = 32;
const MAX_FIELD_CHARS: usize = 256;
const MAX_SELECTOR_CHARS: usize = 1024;

/// Refuse `fields` the walker could only ever resolve to nothing — a JSON
/// Pointer (`/status/x`), a kubectl template (`{.x}`), a wildcard, a broken
/// bracket. Each would come back `null` on every item, and a column of nulls
/// reads as "none of them have it": a confident answer to a malformed question.
fn check_fields(fields: &[String]) -> Result<(), CapabilityError> {
    if fields.len() > MAX_FIELDS {
        return Err(CapabilityError::InvalidInput(format!(
            "fields: {} paths requested, at most {MAX_FIELDS}",
            fields.len()
        )));
    }
    for f in fields {
        if f.len() > MAX_FIELD_CHARS {
            return Err(CapabilityError::InvalidInput(format!(
                "fields: a path is longer than {MAX_FIELD_CHARS} characters"
            )));
        }
        if let Some(problem) = crate::crds::json_path_problem(f) {
            return Err(CapabilityError::InvalidInput(format!(
                "fields: {f:?} is not a supported path: it {problem}. Use {FIELDS_HELP}"
            )));
        }
    }
    Ok(())
}

fn check_selectors(input: &ListResourceIn) -> Result<(), CapabilityError> {
    for (name, value) in [
        ("labelSelector", &input.label_selector),
        ("fieldSelector", &input.field_selector),
    ] {
        if value.as_ref().is_some_and(|s| s.len() > MAX_SELECTOR_CHARS) {
            return Err(CapabilityError::InvalidInput(format!(
                "{name}: longer than {MAX_SELECTOR_CHARS} characters"
            )));
        }
    }
    if let Some(ref filter) = input.field_filter {
        if filter.len() > MAX_FIELDS {
            return Err(CapabilityError::InvalidInput(format!(
                "fieldFilter: {} filters requested, at most {MAX_FIELDS}",
                filter.len()
            )));
        }
    }
    Ok(())
}

/// An object as any ungated reader may see it: `managedFields` dropped, and
/// a Secret's values blanked — the consent-gated `k8s.getSecret` is the only
/// way to them. Every projection runs on this, never on the raw object.
fn readable_object(
    mut obj: DynamicObject,
    ar: &ApiResource,
) -> Result<serde_json::Value, CapabilityError> {
    obj.metadata.managed_fields = None;
    let mut object =
        serde_json::to_value(obj).map_err(|e| CapabilityError::Handler(e.to_string()))?;
    if is_core_secret(ar) {
        crate::secrets::redact_secret_data(&mut object);
    }
    Ok(object)
}

/// Whether a resolved resource is the core `Secret`, whose values the
/// ungated readers blank.
///
/// By the plural as well as the kind, because the plural is what the request
/// is sent to. A caller naming a custom resource supplies both, and the kind
/// is only a label the API server never checks: `kind: "Anything"` with an
/// empty group, `v1` and plural `secrets` reads core Secrets. `resolve_kind`
/// already puts the real kind back for a built-in plural; this is the second
/// lock on the same door, at the place the values leave.
fn is_core_secret(ar: &ApiResource) -> bool {
    ar.group.is_empty() && (ar.kind == "Secret" || ar.plural == "secrets")
}

/// Each requested path mapped to what it lands on — a scalar, a map or a
/// list — and `null` where the object has nothing there.
fn project(object: &serde_json::Value, fields: &[String]) -> BTreeMap<String, serde_json::Value> {
    fields
        .iter()
        .map(|f| {
            let value = crate::crds::json_path_value(object, f).cloned();
            (f.clone(), value.unwrap_or(serde_json::Value::Null))
        })
        .collect()
}

/// `getObject`'s answer: the readable object, or with `fields`, only those
/// paths keyed by path.
fn object_out(
    obj: DynamicObject,
    ar: &ApiResource,
    fields: &[String],
) -> Result<ObjectOut, CapabilityError> {
    let object = readable_object(obj, ar)?;
    if fields.is_empty() {
        return Ok(ObjectOut { object });
    }
    let projected = project(&object, fields);
    serde_json::to_value(projected)
        .map(|object| ObjectOut { object })
        .map_err(|e| CapabilityError::Handler(e.to_string()))
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetObjectIn {
    #[serde(flatten)]
    pub target: ManifestIn,
    /// Return only these paths instead of the whole object: kubectl-style
    /// JSONPath, each starting with '.', e.g. `.status.allocatable`,
    /// `.metadata.labels['app.kubernetes.io/name']`, `.spec.containers[0].image`
    /// or `.status.conditions[?(@.type=="Ready")].status`. The result maps each
    /// path to its value, `null` where the object has none. Wildcards `[*]`,
    /// slices, `..` and filters other than one `==` are not supported: ask for
    /// the parent, e.g. `.spec.containers`. At most 32 paths.
    #[serde(default)]
    pub fields: Vec<String>,
}

/// `k8s.getObject` — fetch a resource as a structured JSON object (for rich
/// detail rendering, vs. `k8s.getManifest` which returns YAML).
pub fn get_object_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<GetObjectIn, ObjectOut, _, _>(
        "k8s.getObject",
        "fetch one resource as a structured JSON object (any supported kind). Pass `fields` \
         (kubectl-style JSONPath such as .status.allocatable) to get only those paths, keyed by \
         path, with null where the object has none. To read a field across many objects, use \
         k8s.listResource with `fields` instead of calling this once per object.",
        Annotations::READ_ONLY,
        move |GetObjectIn {
                  target: input,
                  fields,
              }: GetObjectIn| {
            let cache = cache.clone();
            async move {
                check_fields(&fields)?;
                let (ar, namespaced) = resolve_manifest_in(&cache, &input).await?;
                let client = cache
                    .get(&input.context)
                    .await
                    .map_err(CapabilityError::Handler)?;
                let api: Api<DynamicObject> = if namespaced {
                    let ns = input
                        .namespace
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("default");
                    Api::namespaced_with(client, ns, &ar)
                } else {
                    Api::all_with(client, &ar)
                };
                let obj = tokio::time::timeout(request_timeout(), api.get(&input.name))
                    .await
                    .map_err(|_| CapabilityError::Handler("get object timed out".into()))?
                    .map_err(|e| CapabilityError::Handler(e.to_string()))?;
                object_out(obj, &ar, &fields)
            }
        },
    )
}

/// Map a server-side-apply patch outcome to a per-document result: success,
/// a structured 409 conflict, or a cleaned error. Pure, so it is unit-testable.
fn apply_doc_from_result(kind: String, name: String, result: Result<(), kube::Error>) -> ApplyDoc {
    match result {
        Ok(()) => ApplyDoc {
            kind,
            name,
            applied: true,
            conflict: None,
            error: None,
        },
        Err(kube::Error::Api(resp)) if resp.code == 409 => ApplyDoc {
            kind,
            name,
            applied: false,
            conflict: Some(parse_conflict(&resp.message)),
            error: None,
        },
        Err(e) => ApplyDoc {
            kind,
            name,
            applied: false,
            conflict: None,
            error: Some(clean_kube_error(e)),
        },
    }
}

/// Map a supported Kind to its GroupVersionKind and whether it is namespaced.
pub fn gvk_for(kind: &str) -> Option<(GroupVersionKind, bool)> {
    let normalized = kind.trim().to_lowercase();
    let (group, version, k, namespaced) = match normalized.as_str() {
        "pod" | "pods" => ("", "v1", "Pod", true),
        "service" | "services" | "svc" => ("", "v1", "Service", true),
        "configmap" | "configmaps" | "cm" => ("", "v1", "ConfigMap", true),
        "secret" | "secrets" | "sec" => ("", "v1", "Secret", true),
        "namespace" | "namespaces" | "ns" => ("", "v1", "Namespace", false),
        "node" | "nodes" | "no" => ("", "v1", "Node", false),
        "deployment" | "deployments" | "deploy" | "dp" => ("apps", "v1", "Deployment", true),
        "statefulset" | "statefulsets" | "sts" => ("apps", "v1", "StatefulSet", true),
        "daemonset" | "daemonsets" | "ds" => ("apps", "v1", "DaemonSet", true),
        "replicaset" | "replicasets" | "rs" => ("apps", "v1", "ReplicaSet", true),
        "job" | "jobs" => ("batch", "v1", "Job", true),
        "cronjob" | "cronjobs" | "cj" => ("batch", "v1", "CronJob", true),
        "ingress" | "ingresses" | "ing" => ("networking.k8s.io", "v1", "Ingress", true),
        "networkpolicy" | "networkpolicies" | "netpol" | "np" => {
            ("networking.k8s.io", "v1", "NetworkPolicy", true)
        }
        "endpoints" | "endpoint" | "ep" => ("", "v1", "Endpoints", true),
        "event" | "events" | "ev" => ("", "v1", "Event", true),
        "serviceaccount" | "serviceaccounts" | "sa" => ("", "v1", "ServiceAccount", true),
        "persistentvolumeclaim" | "persistentvolumeclaims" | "pvc" | "pvcs" => {
            ("", "v1", "PersistentVolumeClaim", true)
        }
        "persistentvolume" | "persistentvolumes" | "pv" | "pvs" => {
            ("", "v1", "PersistentVolume", false)
        }
        "role" | "roles" => ("rbac.authorization.k8s.io", "v1", "Role", true),
        "rolebinding" | "rolebindings" | "rb" => {
            ("rbac.authorization.k8s.io", "v1", "RoleBinding", true)
        }
        "clusterrole" | "clusterroles" | "cr" => {
            ("rbac.authorization.k8s.io", "v1", "ClusterRole", false)
        }
        "clusterrolebinding" | "clusterrolebindings" | "crb" => (
            "rbac.authorization.k8s.io",
            "v1",
            "ClusterRoleBinding",
            false,
        ),
        "resourcequota" | "resourcequotas" | "quota" => ("", "v1", "ResourceQuota", true),
        "limitrange" | "limitranges" | "limits" => ("", "v1", "LimitRange", true),
        "horizontalpodautoscaler" | "horizontalpodautoscalers" | "hpa" => {
            ("autoscaling", "v2", "HorizontalPodAutoscaler", true)
        }
        "poddisruptionbudget" | "poddisruptionbudgets" | "pdb" => {
            ("policy", "v1", "PodDisruptionBudget", true)
        }
        "priorityclass" | "priorityclasses" | "pc" => {
            ("scheduling.k8s.io", "v1", "PriorityClass", false)
        }
        "runtimeclass" | "runtimeclasses" => ("node.k8s.io", "v1", "RuntimeClass", false),
        "lease" | "leases" => ("coordination.k8s.io", "v1", "Lease", true),
        "mutatingwebhookconfiguration" | "mutatingwebhookconfigurations" | "mwc" => (
            "admissionregistration.k8s.io",
            "v1",
            "MutatingWebhookConfiguration",
            false,
        ),
        "validatingwebhookconfiguration" | "validatingwebhookconfigurations" | "vwc" => (
            "admissionregistration.k8s.io",
            "v1",
            "ValidatingWebhookConfiguration",
            false,
        ),
        "endpointslice" | "endpointslices" => ("discovery.k8s.io", "v1", "EndpointSlice", true),
        "ingressclass" | "ingressclasses" => ("networking.k8s.io", "v1", "IngressClass", false),
        "storageclass" | "storageclasses" | "sc" => ("storage.k8s.io", "v1", "StorageClass", false),
        "customresourcedefinition" | "customresourcedefinitions" | "crd" | "crds" => (
            "apiextensions.k8s.io",
            "v1",
            "CustomResourceDefinition",
            false,
        ),
        "ciliumbgpnodeconfig" | "ciliumbgpnodeconfigs" => {
            ("cilium.io", "v2", "CiliumBGPNodeConfig", false)
        }
        "ciliumbgpclusterconfig" | "ciliumbgpclusterconfigs" => {
            ("cilium.io", "v2", "CiliumBGPClusterConfig", false)
        }
        "ciliumbgppeerconfig" | "ciliumbgppeerconfigs" => {
            ("cilium.io", "v2", "CiliumBGPPeerConfig", false)
        }
        "ciliumbgpadvertisement" | "ciliumbgpadvertisements" => {
            ("cilium.io", "v2", "CiliumBGPAdvertisement", false)
        }
        "ciliumbgpnodeconfigoverride" | "ciliumbgpnodeconfigoverrides" => {
            ("cilium.io", "v2", "CiliumBGPNodeConfigOverride", false)
        }
        "ciliumbgppeeringpolicy" | "ciliumbgppeeringpolicies" => {
            ("cilium.io", "v2alpha1", "CiliumBGPPeeringPolicy", false)
        }
        "ciliumloadbalancerippool" | "ciliumloadbalancerippools" => {
            ("cilium.io", "v2", "CiliumLoadBalancerIPPool", false)
        }
        "ciliumnode" | "ciliumnodes" => ("cilium.io", "v2", "CiliumNode", false),
        "ciliumclusterwidenetworkpolicy" | "ciliumclusterwidenetworkpolicies" | "ccnp" => {
            ("cilium.io", "v2", "CiliumClusterwideNetworkPolicy", false)
        }
        "ciliumnetworkpolicy" | "ciliumnetworkpolicies" | "cnp" => {
            ("cilium.io", "v2", "CiliumNetworkPolicy", true)
        }
        "ciliumendpoint" | "ciliumendpoints" | "cep" => ("cilium.io", "v2", "CiliumEndpoint", true),
        "ciliumidentity" | "ciliumidentities" => ("cilium.io", "v2", "CiliumIdentity", false),
        // MetalLB ships a `BGPPeer` too (`metallb.io/v1beta2`, namespaced).
        // This table is keyed by name, so it can only answer with one of
        // them; a caller that knows which CRD it means resolves through
        // `api_resource_for_api_version` instead.
        "bgppeer" | "bgppeers" => ("crd.projectcalico.org", "v1", "BGPPeer", false),
        "bgpconfiguration" | "bgpconfigurations" => {
            ("crd.projectcalico.org", "v1", "BGPConfiguration", false)
        }
        "ippool" | "ippools" => ("crd.projectcalico.org", "v1", "IPPool", false),
        "ipaddresspool" | "ipaddresspools" => ("metallb.io", "v1beta1", "IPAddressPool", true),
        "bgpadvertisement" | "bgpadvertisements" => {
            ("metallb.io", "v1beta1", "BGPAdvertisement", true)
        }
        _ => return None,
    };
    Some((GroupVersionKind::gvk(group, version, k), namespaced))
}

/// Serialize a fetched object as the YAML `k8s.getManifest` returns, with a
/// core-group `Secret`'s values and annotations blanked by
/// [`crate::secrets::redact_secret_data`] first.
///
/// Takes the [`ApiResource`] rather than a `bool` so a caller cannot reach
/// this without answering "is this a Secret?" — which is the shape the leak
/// this closes had. `k8s.getObject` redacted; this path, written beside it,
/// serialized the object straight to YAML and simply never asked, so every
/// Secret's `data`, `stringData` and annotations reached any MCP client
/// outside the consent-gated `k8s.getSecret`.
///
/// The object comes in as [`get_in_server_order`] read it and leaves through
/// [`readable_manifest`], so the YAML reads in the server's order. Only a
/// Secret takes the JSON round trip, which sorts its keys:
/// `serde_json::Value`'s maps are `BTreeMap`s.
fn manifest_yaml(object: yaml::Mapping, ar: &ApiResource) -> Result<String, CapabilityError> {
    let ordered = readable_manifest(object);
    if is_core_secret(ar) {
        let mut object =
            serde_json::to_value(&ordered).map_err(|e| CapabilityError::Handler(e.to_string()))?;
        crate::secrets::redact_secret_data(&mut object);
        return yaml::to_string(&object).map_err(|e| CapabilityError::Handler(e.to_string()));
    }
    yaml::to_string(&ordered).map_err(|e| CapabilityError::Handler(e.to_string()))
}

/// GET `name` through `api` as the map the API server sent, in its key order,
/// as Freelens and Lens show a manifest (#1046). `api.get` decodes into a
/// `DynamicObject` and loses that order: `ObjectMeta` serializes its fields
/// alphabetically and the rest is a `serde_json::Value`, whose maps are
/// `BTreeMap`s.
pub async fn get_in_server_order(
    api: Api<DynamicObject>,
    name: &str,
) -> kube::Result<yaml::Mapping> {
    let request = kube::core::Request::new(api.resource_url())
        .get(name, &kube::api::GetParams::default())
        .map_err(kube::Error::BuildRequest)?;
    api.into_client().request(request).await
}

/// `object` as a reader wants it: `managedFields` dropped, `apiVersion` and
/// `kind` on top as kubectl prints them, every other key where it was.
pub fn readable_manifest(mut object: yaml::Mapping) -> yaml::Mapping {
    if let Some(metadata) = object.get_mut("metadata").and_then(|m| m.as_mapping_mut()) {
        metadata.shift_remove("managedFields");
    }
    let mut ordered = yaml::Mapping::new();
    for key in ["apiVersion", "kind"] {
        if let Some(value) = object.shift_remove(key) {
            ordered.insert(key.into(), value);
        }
    }
    ordered.extend(object);
    ordered
}

/// `k8s.getManifest` — return a resource's manifest as YAML.
pub fn get_manifest_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<ManifestIn, ManifestOut, _, _>(
        "k8s.getManifest",
        "fetch a resource's manifest as YAML (any supported kind)",
        Annotations::READ_ONLY,
        move |input: ManifestIn| {
            let cache = cache.clone();
            async move {
                let (ar, namespaced) = resolve_manifest_in(&cache, &input).await?;
                let client = cache
                    .get(&input.context)
                    .await
                    .map_err(CapabilityError::Handler)?;
                let api: Api<DynamicObject> = if namespaced {
                    let ns = input
                        .namespace
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("default");
                    Api::namespaced_with(client, ns, &ar)
                } else {
                    Api::all_with(client, &ar)
                };
                let object =
                    tokio::time::timeout(request_timeout(), get_in_server_order(api, &input.name))
                        .await
                        .map_err(|_| CapabilityError::Handler("get manifest timed out".into()))?
                        .map_err(|e| CapabilityError::Handler(e.to_string()))?;
                Ok(ManifestOut {
                    yaml: manifest_yaml(object, &ar)?,
                })
            }
        },
    )
}

fn field_value_as_str(val: Option<&serde_json::Value>) -> Option<String> {
    match val {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(serde_json::Value::Bool(b)) => Some(b.to_string()),
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        Some(serde_json::Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

/// Match a Kubernetes JSON object against a comma-separated fieldSelector expression
/// (e.g. `status.nodeName=worker-1,status.phase!=Failed`).
pub fn matches_field_selector(obj_val: &serde_json::Value, selector: &str) -> bool {
    for clause in selector.split(',') {
        let clause = clause.trim();
        if clause.is_empty() {
            continue;
        }
        let (key, val, equals) = if let Some((k, v)) = clause.split_once("!=") {
            (k.trim(), v.trim(), false)
        } else if let Some((k, v)) = clause.split_once("==") {
            (k.trim(), v.trim(), true)
        } else if let Some((k, v)) = clause.split_once('=') {
            (k.trim(), v.trim(), true)
        } else {
            return false;
        };

        let actual = field_value_as_str(crate::crds::json_path_value(obj_val, key));
        let actual_str = match actual.as_deref() {
            Some(s) => s,
            None if key == "spec.unschedulable" => "false",
            None => "",
        };
        if equals {
            if actual_str != val {
                return false;
            }
        } else {
            if actual_str == val {
                return false;
            }
        }
    }
    true
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListResourceIn {
    pub context: String,
    /// Kubernetes Kind, e.g. "ConfigMap", "Job".
    pub kind: String,
    #[serde(default)]
    pub namespace: Option<String>,
    /// Optional API group override / hint for disambiguation
    #[serde(default)]
    pub group: Option<String>,
    /// Optional API version override / hint
    #[serde(default)]
    pub version: Option<String>,
    /// Optional plural name override / hint
    #[serde(default)]
    pub plural: Option<String>,
    /// Label selector the API server filters by, as `kubectl get -l` takes
    /// it, e.g. `app=web,tier!=cache`.
    #[serde(default, rename = "labelSelector")]
    pub label_selector: Option<String>,
    /// Field selector the API server filters by, as `kubectl get
    /// --field-selector` takes it, e.g. `spec.nodeName=worker-1`.
    #[serde(default, rename = "fieldSelector")]
    pub field_selector: Option<String>,
    /// Optional client-side field filters, e.g. `{"status.nodeName": "worker-1"}`.
    /// Evaluated in-memory when the API server rejects server-side field selectors on CRDs.
    #[serde(default, rename = "fieldFilter")]
    pub field_filter: Option<BTreeMap<String, String>>,
    /// Paths to return for every item, in its row's `fields`: kubectl-style
    /// JSONPath, each starting with '.', e.g. `.status.allocatable`,
    /// `.metadata.labels['app.kubernetes.io/name']`, `.spec.containers[0].image`
    /// or `.status.conditions[?(@.type=="Ready")].status`. Each row maps a path
    /// to its value, `null` where that item has none. Wildcards `[*]`, slices,
    /// `..` and filters other than one `==` are not supported: ask for the
    /// parent, e.g. `.spec.containers`. At most 32 paths.
    #[serde(default)]
    pub fields: Vec<String>,
}

/// The selectors a caller gave, an empty one meaning none.
fn list_params(input: &ListResourceIn) -> ListParams {
    let given = |s: &Option<String>| s.as_deref().filter(|s| !s.is_empty()).map(String::from);
    ListParams {
        label_selector: given(&input.label_selector),
        field_selector: given(&input.field_selector),
        ..ListParams::default()
    }
}

/// One row of `listResource`, carrying the requested `fields` when there
/// are any — read from the readable object, so a Secret's values never ride
/// along — and the bare row the UI lists by when there are none.
fn resource_row(
    o: DynamicObject,
    ar: &ApiResource,
    fields: &[String],
) -> Result<ResourceRow, CapabilityError> {
    let created = o.metadata.creation_timestamp.as_ref();
    let mut row = ResourceRow {
        name: o.metadata.name.clone().unwrap_or_default(),
        namespace: o.metadata.namespace.clone().unwrap_or_default(),
        created: crate::creation_rfc3339(created),
        age: crate::humanize_age(created),
        created_at: crate::creation_timestamp_iso(created),
        fields: None,
    };
    if !fields.is_empty() {
        row.fields = Some(project(&readable_object(o, ar)?, fields));
    }
    Ok(row)
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct ResourceRow {
    pub name: String,
    pub namespace: String,
    /// `creationTimestamp` (RFC 3339), so the frontend can derive a LIVE age.
    /// `age` below is rendered once, when this summary is built, and only
    /// rebuilt when a watch event arrives — so it goes stale (#405).
    pub created: Option<String>,
    pub age: String,
    /// Raw ISO 8601 timestamp `age` derives from, so UIs can recompute the
    /// age live at render time. Empty when the resource carries none.
    #[serde(rename = "createdAt")]
    pub created_at: String,
    /// What `fields` asked for, keyed by path: `null` where this item has
    /// nothing there. Absent when the caller asked for no fields.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, serde_json::Value>>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ListResourceOut {
    pub items: Vec<ResourceRow>,
}

/// `k8s.listResource` — list any kind generically, a custom resource's too:
/// name and namespace, filtered by selectors, plus the `fields` a caller names.
pub fn list_resource_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<ListResourceIn, ListResourceOut, _, _>(
        "k8s.listResource",
        "list resources of a kind (name + namespace), optionally filtered by \
         `labelSelector`/`fieldSelector` or client-side `fieldFilter` (e.g. {\"status.nodeName\": \"node-1\"}). \
         For a custom resource, pass its `group`, `version` and \
         `plural` as well as `kind` (e.g. traefik.io / v1alpha1 / ingressroutes for IngressRoute), \
         as getObject takes them. Pass `fields` (kubectl-style JSONPath such as \
         .status.allocatable or .spec.taints) to get those paths for every item in one call, \
         keyed by path in each row's `fields`, with null where an item has none. Prefer this \
         over one getObject call per item when a summary tool lacks a field you need.",
        Annotations::READ_ONLY,
        move |input: ListResourceIn| {
            let cache = cache.clone();
            async move {
                check_fields(&input.fields)?;
                check_selectors(&input)?;
                let (ar, namespaced) = cache
                    .resolve_resource(
                        &input.context,
                        &input.kind,
                        input.group.as_deref(),
                        input.version.as_deref(),
                        input.plural.as_deref(),
                        input.namespace.as_deref().is_some_and(|ns| !ns.is_empty()),
                    )
                    .await
                    .map_err(CapabilityError::Handler)?;
                let client = cache
                    .get(&input.context)
                    .await
                    .map_err(CapabilityError::Handler)?;
                list_resource(client, &ar, namespaced, &input).await
            }
        },
    )
}

/// The list itself, against a client already in hand.
async fn list_resource(
    client: kube::Client,
    ar: &ApiResource,
    namespaced: bool,
    input: &ListResourceIn,
) -> Result<ListResourceOut, CapabilityError> {
    let ns = input.namespace.as_deref().unwrap_or("");
    // Empty namespace on a namespaced kind => all namespaces.
    let api: Api<DynamicObject> = if namespaced && !ns.is_empty() {
        Api::namespaced_with(client, ns, ar)
    } else {
        Api::all_with(client, ar)
    };
    let mut params = list_params(input);
    let mut fallback_field_selector = false;
    let list_res = tokio::time::timeout(request_timeout(), api.list(&params)).await;
    let list = match list_res {
        Ok(Ok(l)) => l,
        Ok(Err(e)) => {
            let err_str = e.to_string();
            if input.field_selector.is_some()
                && (err_str.contains("field label not supported")
                    || err_str.contains("fieldSelector")
                    || err_str.contains("field selector"))
            {
                params.field_selector = None;
                fallback_field_selector = true;
                tokio::time::timeout(request_timeout(), api.list(&params))
                    .await
                    .map_err(|_| CapabilityError::Handler("list resource timed out".into()))?
                    .map_err(|e| CapabilityError::Handler(e.to_string()))?
            } else {
                return Err(CapabilityError::Handler(err_str));
            }
        }
        Err(_) => return Err(CapabilityError::Handler("list resource timed out".into())),
    };
    let mut items = Vec::new();
    for o in list.items {
        if (fallback_field_selector && input.field_selector.is_some())
            || input.field_filter.is_some()
        {
            let obj_val = readable_object(o.clone(), ar)?;
            if fallback_field_selector {
                if let Some(ref sel) = input.field_selector {
                    if !matches_field_selector(&obj_val, sel) {
                        continue;
                    }
                }
            }
            if let Some(ref filter) = input.field_filter {
                let matches = filter.iter().all(|(path, val)| {
                    let actual = field_value_as_str(crate::crds::json_path_value(&obj_val, path));
                    actual.as_deref().unwrap_or("") == val.as_str()
                });
                if !matches {
                    continue;
                }
            }
        }
        items.push(resource_row(o, ar, &input.fields)?);
    }
    Ok(ListResourceOut { items })
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ApplyIn {
    pub context: String,
    /// One or more resource manifests as YAML (documents separated by `---`).
    pub yaml: String,
    /// Namespace used when a namespaced document omits `metadata.namespace`.
    #[serde(default)]
    pub namespace: Option<String>,
    /// Force apply, taking ownership of fields held by other managers.
    #[serde(default)]
    pub force: bool,
    /// Apply only if the live object is still at this `resourceVersion`;
    /// otherwise it comes back as a conflict. Takes exactly one document. A
    /// `resourceVersion` in the YAML itself is ignored.
    #[serde(default, rename = "resourceVersion")]
    pub resource_version: Option<String>,
}

/// Fields owned by other managers that block a non-forced apply.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Conflict {
    pub managers: Vec<String>,
    pub fields: Vec<String>,
    pub message: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ApplyDoc {
    pub kind: String,
    pub name: String,
    pub applied: bool,
    pub conflict: Option<Conflict>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ApplyOut {
    pub documents: Vec<ApplyDoc>,
    /// True only when every document applied with no conflict or error.
    pub applied: bool,
}

/// Where a quoted name that starts at the beginning of `text` ends, past any
/// quote the API server escaped (`\"`).
fn closing_quote(text: &str) -> Option<usize> {
    let mut escaped = false;
    text.char_indices().find_map(|(at, c)| {
        let closes = c == '"' && !escaped;
        escaped = c == '\\' && !escaped;
        closes.then_some(at)
    })
}

/// Best-effort parse of an apiserver SSA conflict message into managers
/// (quoted names) and field paths (leading-dot tokens).
pub fn parse_conflict(message: &str) -> Conflict {
    // Managers are the quoted names in each "conflict(s) with \"…\"" clause.
    // There is one clause per manager
    // (`conflicts with "kubectl" with subresource "scale" using apps/v1:`), so
    // every clause is read, and only its names: from quote to closing quote,
    // whatever is between, since a manager may be called anything. What follows
    // is not a manager even when quoted, as a subresource is, and nor is a
    // quoted name or value elsewhere in the message.
    let mut managers = Vec::new();
    for (start, clause) in message
        .match_indices("conflict with \"")
        .chain(message.match_indices("conflicts with \""))
    {
        let mut rest = &message[start + clause.len()..];
        while let Some(end) = closing_quote(rest) {
            managers.push(rest[..end].to_string());
            match rest[end + 1..].strip_prefix(" and \"") {
                Some(next) => rest = next,
                None => break,
            }
        }
    }
    let fields = message
        .split_whitespace()
        .map(|t| t.trim_start_matches('-').trim())
        .filter(|t| t.starts_with('.') && t.len() > 1)
        .map(String::from)
        .collect();
    Conflict {
        managers,
        fields,
        message: message.to_string(),
    }
}

/// The namespace a manifest document must be applied in — `None` meaning the
/// cluster-scoped endpoint.
///
/// The scope of a request is decided by the KIND, never by whether the author
/// happened to type a `metadata.namespace`. Reading it off the document is what
/// #404 was: a Secret written without a namespace produced
/// `PATCH /api/v1/secrets/<name>`, which matches no route on the API server, so
/// it answered `404 the server could not find the requested resource` — while
/// `kubectl apply -f` accepts the very same file. The read paths
/// (`get_manifest_capability`, `get_object_capability`) have always resolved
/// scope from `gvk_for`'s `namespaced` flag; this is the write paths catching
/// up.
///
/// `fallback` is the namespace the request is scoped to (the tab's), used when
/// the document names none. It is threaded in from the caller rather than
/// hardcoded so a New-resource tab pointed at `staging` creates in `staging`.
/// With no fallback either, `default` — the same last resort the read paths
/// take.
///
/// A kind `gvk_for` does not know is a custom resource whose scope cannot be
/// decided here (nothing in this process knows a CRD's `scope` without asking
/// the cluster). Those keep exactly the behaviour they had: the document's own
/// namespace, or cluster-scoped. Guessing would break applying a cluster-scoped
/// CRD, which works today.
///
/// `gvk_for` keys on the kind alone, so it is only trusted when the document's
/// group and version match the entry it returns — a custom `Service` in another
/// group must not be mistaken for the core one.
pub fn apply_namespace(
    kind: &str,
    group: &str,
    version: &str,
    doc_namespace: Option<&str>,
    fallback: Option<&str>,
) -> Option<String> {
    let known = gvk_for(kind).filter(|(gvk, _)| gvk.group == group && gvk.version == version);
    let non_empty = |s: &str| (!s.is_empty()).then(|| s.to_string());
    match known {
        // Namespaced kind: the document's namespace, else the caller's, else
        // `default`. Never the cluster-scoped path — that is the 404.
        Some((_, true)) => doc_namespace
            .and_then(non_empty)
            .or_else(|| fallback.and_then(non_empty))
            .or_else(|| Some("default".to_string())),
        // Cluster-scoped kind: no namespace, even if the document carries one
        // (the API server ignores it there, and a namespaced path 404s).
        Some((_, false)) => None,
        // Unknown kind (a custom resource): unchanged from before.
        None => doc_namespace.and_then(non_empty),
    }
}

/// Split an `apiVersion` into (group, version). Core resources ("v1") have an
/// empty group.
pub fn parse_api_version(api_version: &str) -> (String, String) {
    match api_version.split_once('/') {
        Some((group, version)) => (group.to_string(), version.to_string()),
        None => (String::new(), api_version.to_string()),
    }
}

/// Resolve both the resource name and its scope from the document's GVK.
///
/// The static table avoids discovery for built-in kinds. Unknown kinds use
/// discovery because `ApiResource::from_gvk` only guesses their plural and
/// cannot tell a namespaced CRD from a cluster-scoped one.
async fn resolve_manifest_resource(
    client: &kube::Client,
    resource: &ResourceRef,
) -> Result<(ApiResource, bool), CapabilityError> {
    let (group, version) = parse_api_version(&resource.api_version);
    let gvk = GroupVersionKind::gvk(&group, &version, &resource.kind);
    if let Some((known_gvk, namespaced)) = gvk_for(&resource.kind) {
        // A CRD may reuse a built-in kind name in another API group or at a
        // version the static table does not know. Only an exact built-in G/V
        // match is safe to resolve without discovery.
        if known_gvk.group == group && known_gvk.version == version {
            return Ok((ApiResource::from_gvk(&gvk), namespaced));
        }
    }
    let (ar, capabilities) = tokio::time::timeout(
        request_timeout(),
        kube::discovery::pinned_kind(client, &gvk),
    )
    .await
    .map_err(|_| CapabilityError::Handler("resource discovery timed out".into()))?
    .map_err(|e| CapabilityError::Handler(format!("discover {}: {e}", resource.kind)))?;
    Ok((ar, capabilities.scope == Scope::Namespaced))
}

/// Build the correctly-scoped dynamic API and report the namespace it uses.
/// An explicit document namespace wins, then the caller's tab/context scope,
/// then the kubeconfig context's default namespace. Cluster-scoped kinds
/// ignore all three so a fallback can never put a Node or cluster-scoped CRD
/// on a bad URL.
fn manifest_api(
    client: kube::Client,
    ar: &ApiResource,
    namespaced: bool,
    document_namespace: Option<&str>,
    fallback_namespace: Option<&str>,
) -> (Api<DynamicObject>, Option<String>) {
    if !namespaced {
        return (Api::all_with(client, ar), None);
    }
    let namespace = document_namespace
        .filter(|namespace| !namespace.is_empty())
        .or_else(|| fallback_namespace.filter(|namespace| !namespace.is_empty()))
        .map(str::to_string)
        .unwrap_or_else(|| client.default_namespace().to_string());
    (
        Api::namespaced_with(client, &namespace, ar),
        Some(namespace),
    )
}

/// True only when there is at least one document and every one applied.
fn overall_applied(docs: &[ApplyDoc]) -> bool {
    !docs.is_empty() && docs.iter().all(|d| d.applied)
}

/// Strip server-managed status and metadata noise before applying
pub fn strip_server_managed_fields(value: &mut serde_json::Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.remove("status");
        if let Some(meta) = obj.get_mut("metadata").and_then(|m| m.as_object_mut()) {
            for k in [
                "managedFields",
                "resourceVersion",
                "generation",
                "uid",
                "creationTimestamp",
                "deletionTimestamp",
                "deletionGracePeriodSeconds",
                "selfLink",
            ] {
                meta.remove(k);
            }
        }
    }
}

/// Apply every parsed document while preserving one result per document.
///
/// Manifest application is deliberately non-atomic: an earlier document may
/// already be committed when a later one fails. Discovery failures therefore
/// belong in that document's result just like API patch failures; returning
/// early would hide prior mutations and skip the remaining documents.
///
/// `resource_version` is sent with every document, so the API server refuses
/// the write if that object has moved on. It only makes sense for one document.
pub async fn apply_documents(
    client: &kube::Client,
    docs: Vec<serde_json::Value>,
    fallback_namespace: Option<&str>,
    force: bool,
    resource_version: Option<&str>,
) -> Vec<ApplyDoc> {
    let mut documents = Vec::with_capacity(docs.len());
    for mut value in docs {
        strip_server_managed_fields(&mut value);
        let r = match resource_ref(&value) {
            Some(r) => r,
            None => {
                documents.push(ApplyDoc {
                    kind: String::new(),
                    name: String::new(),
                    applied: false,
                    conflict: None,
                    error: Some("document missing apiVersion/kind/metadata.name".into()),
                });
                continue;
            }
        };
        if let Some(version) = resource_version {
            value["metadata"]["resourceVersion"] = version.into();
        }
        let (ar, namespaced) = match resolve_manifest_resource(client, &r).await {
            Ok(resolved) => resolved,
            Err(error) => {
                documents.push(ApplyDoc {
                    kind: r.kind,
                    name: r.name,
                    applied: false,
                    conflict: None,
                    error: Some(clean_capability_error(error)),
                });
                continue;
            }
        };
        let (api, _) = manifest_api(
            client.clone(),
            &ar,
            namespaced,
            r.namespace.as_deref(),
            fallback_namespace,
        );
        let mut params = PatchParams::apply("srelens");
        if force {
            params = params.force();
        }
        let result = match tokio::time::timeout(
            request_timeout(),
            api.patch(&r.name, &params, &Patch::Apply(&value)),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => {
                documents.push(ApplyDoc {
                    kind: r.kind,
                    name: r.name,
                    applied: false,
                    conflict: None,
                    error: Some("apply timed out".into()),
                });
                continue;
            }
        };
        documents.push(apply_doc_from_result(r.kind, r.name, result.map(|_| ())));
    }
    documents
}

/// `k8s.applyManifest` — server-side apply one or more YAML documents with field
/// manager `srelens`. Non-forcing by default: field conflicts come back as
/// structured `Conflict` data (per document) rather than a raw 409.
pub fn apply_manifest_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<ApplyIn, ApplyOut, _, _>(
        "k8s.applyManifest",
        "server-side apply resource manifests (YAML, multi-doc); creates or updates",
        Annotations::MUTATING.with_confirm(
            "Apply these manifests[ in cluster {cluster}]? Existing objects are updated in place.",
        ),
        move |input: ApplyIn| {
            let cache = cache.clone();
            async move {
                let docs = split_documents(&input.yaml)?;
                if input.resource_version.is_some() && docs.len() != 1 {
                    return Err(CapabilityError::InvalidInput(
                        "resourceVersion can only be given for a single document".into(),
                    ));
                }
                let client = cache
                    .get(&input.context)
                    .await
                    .map_err(CapabilityError::Handler)?;
                let documents = apply_documents(
                    &client,
                    docs,
                    input.namespace.as_deref(),
                    input.force,
                    input.resource_version.as_deref(),
                )
                .await;
                let applied = overall_applied(&documents);
                Ok(ApplyOut { documents, applied })
            }
        },
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ValidateIn {
    pub context: String,
    pub yaml: String,
    /// Namespace used when a namespaced document omits `metadata.namespace`.
    #[serde(default)]
    pub namespace: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ValidateOut {
    /// True when the API server accepts the manifest (dry-run).
    pub valid: bool,
    /// Validation errors (empty when valid).
    pub errors: Vec<ValidateError>,
}

/// A single validation error, tagged with the document it belongs to so the
/// editor can surface it against the right document in a multi-doc manifest.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ValidateError {
    /// Index of the document (in split order, skipping empty docs) the error
    /// belongs to. Serializes as `docIndex`.
    pub doc_index: usize,
    pub message: String,
}

/// Extract a clean, human message from a kube error — the API server's
/// `message` for API errors (dropping the `ErrorResponse {…}` debug noise),
/// and a plain string otherwise.
pub fn clean_kube_error(e: kube::Error) -> String {
    match e {
        kube::Error::Api(resp) if !resp.message.is_empty() => resp.message,
        other => other.to_string(),
    }
}

/// Extract the actionable payload for an inline editor diagnostic without
/// changing `CapabilityError`'s structured variants or their boundary-facing
/// `Display` implementation elsewhere.
fn clean_capability_error(error: CapabilityError) -> String {
    match error {
        CapabilityError::NotFound(message)
        | CapabilityError::InvalidInput(message)
        | CapabilityError::Handler(message) => message,
    }
}

/// Validate one already-parsed document against the API server (dry-run,
/// strict field validation). `None` means the document has no
/// apiVersion/kind/metadata.name yet — nothing to validate, not an error.
/// `Some(Err(_))` carries the cleaned server error message.
async fn validate_document(
    client: &kube::Client,
    value: &serde_json::Value,
    fallback_namespace: Option<&str>,
) -> Option<Result<(), String>> {
    let r = resource_ref(value)?;
    let (ar, namespaced) = match resolve_manifest_resource(client, &r).await {
        Ok(resolved) => resolved,
        Err(error) => return Some(Err(clean_capability_error(error))),
    };
    let (api, _) = manifest_api(
        client.clone(),
        &ar,
        namespaced,
        r.namespace.as_deref(),
        fallback_namespace,
    );
    let params = PatchParams {
        field_manager: Some("srelens".into()),
        dry_run: true,
        force: true,
        field_validation: Some(ValidationDirective::Strict),
    };
    // Apply drops the version in the YAML, so a stale one is not a problem with
    // it: with it left in, any status write made the editor's text invalid.
    let mut value = value.clone();
    if let Some(meta) = value["metadata"].as_object_mut() {
        meta.remove("resourceVersion");
    }
    let result = match tokio::time::timeout(
        request_timeout(),
        api.patch(&r.name, &params, &Patch::Apply(&value)),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => return Some(Err("validation timed out".into())),
    };
    Some(result.map(|_| ()).map_err(clean_kube_error))
}

/// Build the validation result from per-document outcomes. `None` = the
/// document had no identity yet (skipped, not a failure); `Some(Ok(()))` =
/// valid; a `Some(Err(message))` becomes a `ValidateError` tagged with its
/// doc index. Pure, so it is unit-testable independent of the API server.
fn aggregate_validation(results: Vec<(usize, Option<Result<(), String>>)>) -> ValidateOut {
    let mut errors = Vec::new();
    for (doc_index, r) in results {
        if let Some(Err(message)) = r {
            errors.push(ValidateError { doc_index, message });
        }
    }
    ValidateOut {
        valid: errors.is_empty(),
        errors,
    }
}

/// `k8s.validateManifest` — server-side dry-run apply with strict field
/// validation, one or more `---`-separated documents. Returns the API
/// server's real verdict (unknown fields, wrong types, invalid values,
/// admission errors) as data for every document, so the editor can surface
/// Kubernetes-aware diagnostics anywhere in a multi-document manifest — CRDs
/// included, no bundled schema needed. `valid` is true only when every
/// document validates (documents without enough identity to validate yet are
/// skipped, not treated as failures).
pub fn validate_manifest_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<ValidateIn, ValidateOut, _, _>(
        "k8s.validateManifest",
        "validate a resource manifest against the API server (dry-run, strict)",
        Annotations::READ_ONLY,
        move |input: ValidateIn| {
            let cache = cache.clone();
            async move {
                let docs = match split_documents(&input.yaml) {
                    Ok(docs) => docs,
                    Err(e) => {
                        return Ok(ValidateOut {
                            valid: false,
                            errors: vec![ValidateError {
                                doc_index: 0,
                                message: e.to_string(),
                            }],
                        })
                    }
                };
                let mut client: Option<kube::Client> = None;
                let mut results: Vec<(usize, Option<Result<(), String>>)> = Vec::new();
                for (doc_index, value) in docs.iter().enumerate() {
                    if resource_ref(value).is_none() {
                        // Nothing to validate against the server yet; not an error.
                        results.push((doc_index, None));
                        continue;
                    }
                    if client.is_none() {
                        client = Some(
                            cache
                                .get(&input.context)
                                .await
                                .map_err(CapabilityError::Handler)?,
                        );
                    }
                    results.push((
                        doc_index,
                        validate_document(
                            client.as_ref().unwrap(),
                            value,
                            input.namespace.as_deref(),
                        )
                        .await,
                    ));
                }
                Ok(aggregate_validation(results))
            }
        },
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DiffIn {
    pub context: String,
    pub yaml: String,
    /// Namespace used when a namespaced document omits `metadata.namespace`.
    #[serde(default)]
    pub namespace: Option<String>,
}

/// `k8s.diffSecret`'s input: the one Secret the confirm names, and its draft.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct DiffSecretIn {
    pub context: String,
    /// The Secret's namespace. Named in the confirm and the audit record.
    pub namespace: String,
    /// The Secret's name. Named in the confirm and the audit record.
    pub name: String,
    /// The draft: exactly one document, the Secret named above.
    pub yaml: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DiffDoc {
    pub kind: String,
    pub name: String,
    pub namespace: Option<String>,
    /// False when the resource does not exist yet (a create).
    pub exists: bool,
    /// True when current and proposed differ.
    pub changed: bool,
    pub rows: Vec<DiffRow>,
    /// Live resourceVersion, for stale-edit detection (None when creating).
    /// Serializes as `currentResourceVersion` (camelCase) for the frontend.
    pub current_resource_version: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DiffOut {
    pub documents: Vec<DiffDoc>,
}

/// Drop server-managed noise and status so the diff shows only meaningful
/// spec/metadata changes. Redacts Secret values when `is_secret`.
pub fn normalize_for_diff(value: &mut serde_json::Value, is_secret: bool) {
    if let Some(obj) = value.as_object_mut() {
        obj.remove("status");
        if let Some(meta) = obj.get_mut("metadata").and_then(|m| m.as_object_mut()) {
            for k in [
                "managedFields",
                "resourceVersion",
                "generation",
                "uid",
                "creationTimestamp",
            ] {
                meta.remove(k);
            }
        }
    }
    if is_secret {
        crate::secrets::redact_secret_data(value);
    }
    canonicalize_diff_strings(value);
}

/// For diff display only: strip trailing whitespace from each line of every
/// multi-line string value, recursively. YAML block scalars (`|`) cannot carry
/// trailing spaces, so a YAML writer may fall back to an escaped single-line quoted
/// string on whichever side has them — producing a spurious whole-block diff.
/// Canonicalizing both sides keeps equal multi-line strings in readable block
/// style and drops whitespace-only noise.
fn canonicalize_diff_strings(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(s) if s.contains('\n') => {
            *s = s
                .split('\n')
                .map(|line| line.trim_end())
                .collect::<Vec<_>>()
                .join("\n");
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(canonicalize_diff_strings),
        serde_json::Value::Object(o) => o.values_mut().for_each(canonicalize_diff_strings),
        _ => {}
    }
}

/// Build one document's diff from its already-fetched current + proposed JSON.
/// Pure (no I/O) so it is unit-testable; the capability supplies the fetched
/// values. `current_json` is `json!({})` when the resource does not exist.
fn diff_document(
    kind: String,
    name: String,
    namespace: Option<String>,
    exists: bool,
    current_resource_version: Option<String>,
    mut current_json: serde_json::Value,
    mut proposed_json: serde_json::Value,
    is_secret: bool,
) -> Result<DiffDoc, CapabilityError> {
    normalize_for_diff(&mut current_json, is_secret);
    normalize_for_diff(&mut proposed_json, is_secret);
    let current_yaml = if exists {
        yaml::to_string(&current_json).map_err(|e| CapabilityError::Handler(e.to_string()))?
    } else {
        String::new()
    };
    let proposed_yaml = yaml::to_string(&proposed_json)
        .map_err(|e| CapabilityError::Handler(e.to_string()))?;
    let rows = align_rows(&current_yaml, &proposed_yaml);
    let changed = rows.iter().any(|row| row.tag != DiffTag::Same);
    Ok(DiffDoc {
        kind,
        name,
        namespace,
        exists,
        changed,
        rows,
        current_resource_version,
    })
}

/// Diff every document in `input` against the cluster: the live object
/// (current) against a server dry-run apply (proposed), as aligned rows. A
/// Secret is blanked on both sides unless `reveal`, which only the gated
/// `k8s.diffSecret` passes, and which takes Secrets only.
async fn diff_documents(
    cache: Arc<ClientCache>,
    input: DiffIn,
    reveal: bool,
) -> Result<DiffOut, CapabilityError> {
    let docs = split_documents(&input.yaml)?;
    let client = cache
        .get(&input.context)
        .await
        .map_err(CapabilityError::Handler)?;
    let mut documents = Vec::with_capacity(docs.len());
    for value in docs {
        let r = match resource_ref(&value) {
            Some(r) => r,
            // Incomplete document (e.g. still being typed) — skip
            // it rather than aborting the whole diff.
            None => continue,
        };
        let (group, _) = parse_api_version(&r.api_version);
        // Refused before any request, so a non-Secret never reaches the
        // cluster through the gated read.
        let is_secret = r.kind == "Secret" && group.is_empty();
        if reveal && !is_secret {
            return Err(CapabilityError::Handler(format!(
                "k8s.diffSecret compares Secrets only; {} {} is not a core Secret — use k8s.diffManifest",
                r.kind, r.name
            )));
        }
        let (ar, namespaced) = resolve_manifest_resource(&client, &r).await?;
        let (api, effective_namespace) = manifest_api(
            client.clone(),
            &ar,
            namespaced,
            r.namespace.as_deref(),
            input.namespace.as_deref(),
        );

        // Current live object (may not exist).
        let current = tokio::time::timeout(request_timeout(), api.get_opt(&r.name))
            .await
            .map_err(|_| CapabilityError::Handler("diff get timed out".into()))?
            .map_err(|e| CapabilityError::Handler(e.to_string()))?;
        let current_resource_version = current
            .as_ref()
            .and_then(|o| o.metadata.resource_version.clone());
        let exists = current.is_some();
        let current_json = match current {
            Some(o) => serde_json::to_value(o)
                .map_err(|e| CapabilityError::Handler(e.to_string()))?,
            None => serde_json::json!({}),
        };

        // Proposed = server dry-run apply (force to compute merged end-state).
        let params = PatchParams {
            field_manager: Some("srelens".into()),
            dry_run: true,
            force: true,
            field_validation: None,
        };
        let proposed = tokio::time::timeout(
            request_timeout(),
            api.patch(&r.name, &params, &Patch::Apply(&value)),
        )
        .await
        .map_err(|_| CapabilityError::Handler("diff dry-run timed out".into()))?
        .map_err(|e| CapabilityError::Handler(clean_kube_error(e)))?;
        let proposed_json = serde_json::to_value(proposed)
            .map_err(|e| CapabilityError::Handler(e.to_string()))?;

        documents.push(diff_document(
            r.kind,
            r.name,
            effective_namespace,
            exists,
            current_resource_version,
            current_json,
            proposed_json,
            is_secret && !reveal,
        )?);
    }
    Ok(DiffOut { documents })
}

/// `k8s.diffManifest` — for each document, diff the live object against the
/// server dry-run apply result (current | proposed) as aligned rows. A Secret's
/// values are blanked on both sides, for every caller.
pub fn diff_manifest_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<DiffIn, DiffOut, _, _>(
        "k8s.diffManifest",
        "diff a manifest against the cluster via server dry-run apply (per document)",
        // Sensitive but deliberately ungated: a server dry-run changes nothing,
        // so it stays `Low` and authors no confirmation text. `sensitive` here
        // is a redaction flag for the audit log, not a safety class.
        Annotations {
            sensitive: true,
            ..Annotations::READ_ONLY
        },
        move |input: DiffIn| diff_documents(cache.clone(), input, false),
    )
}

/// `k8s.diffSecret` — `k8s.diffManifest` for Secrets, with the values left
/// in (#1085). The desktop's Edit screen uses it while its diff panel is open
/// on a Secret, so a changed value shows as changed. `SENSITIVE_READ`, like
/// `k8s.getSecret`: audited, and over MCP behind
/// `--mcp-allow-sensitive-reads` and a confirm.
pub fn diff_secret_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<DiffSecretIn, DiffOut, _, _>(
        "k8s.diffSecret",
        "diff one Secret's draft against the cluster via server dry-run apply, values included (sensitive)",
        Annotations::SENSITIVE_READ,
        move |input: DiffSecretIn| {
            let cache = cache.clone();
            async move {
                one_named_secret(&input)?;
                let input = DiffIn {
                    context: input.context,
                    yaml: input.yaml,
                    namespace: Some(input.namespace),
                };
                diff_documents(cache, input, true).await
            }
        },
    )
}

/// Hold a `k8s.diffSecret` call to the Secret its confirm names: the prompt is
/// built from `namespace`/`name`, so the YAML must be exactly one document,
/// and that document that Secret. A second document would be revealed under a
/// prompt that never named it.
fn one_named_secret(input: &DiffSecretIn) -> Result<(), CapabilityError> {
    let wanted = format!("{}/{}", input.namespace, input.name);
    let docs = split_documents(&input.yaml)?;
    if docs.len() > 1 {
        return Err(CapabilityError::Handler(format!(
            "k8s.diffSecret compares one Secret per call ({wanted}); the YAML has {} documents",
            docs.len()
        )));
    }
    // An empty or half-typed document reveals nothing; diff_documents skips it.
    let Some(r) = docs.first().and_then(resource_ref) else {
        return Ok(());
    };
    let namespace = r.namespace.as_deref().unwrap_or(&input.namespace);
    if r.name != input.name || namespace != input.namespace {
        return Err(CapabilityError::Handler(format!(
            "k8s.diffSecret was asked for {wanted}, but the YAML is {namespace}/{}",
            r.name
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A stand-in API server that records the request line it was sent, so a
    /// test can assert the PATH a capability actually built — the level #404
    /// went wrong at. Answers everything 200 with an empty object.
    async fn recording_server() -> (kube::Client, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_task = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let seen = seen_task.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let line = req.lines().next().unwrap_or("").to_string();
                    seen.lock().unwrap().push(line);
                    let body = "{}";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let config = kube::Config::new(format!("http://{addr}").parse().unwrap());
        (kube::Client::try_from(config).unwrap(), seen)
    }

    /// #404 at the wire: a valid TLS Secret with NO `metadata.namespace` must
    /// be sent to the NAMESPACED endpoint. Before the fix this went to
    /// `/api/v1/secrets/test-secret`, which matches no route on the API server
    /// — hence "the server could not find the requested resource".
    #[tokio::test(flavor = "multi_thread")]
    async fn a_namespaceless_secret_is_sent_to_the_namespaced_path() {
        let (client, seen) = recording_server().await;
        let doc: serde_json::Value = yaml::from_str(
            "apiVersion: v1\nkind: Secret\nmetadata:\n  name: test-secret\ntype: kubernetes.io/tls\n",
        )
        .unwrap();
        let _ = validate_document(&client, &doc, None).await;

        let lines = seen.lock().unwrap().clone();
        assert!(!lines.is_empty(), "no request was sent");
        let line = &lines[0];
        assert!(
            line.contains("/api/v1/namespaces/default/secrets/test-secret"),
            "expected the namespaced path, got: {line}",
        );
        // The exact shape of the bug: the cluster-scoped collection path with a
        // name hung off it.
        assert!(
            !line.contains("/api/v1/secrets/test-secret"),
            "still building the cluster-scoped path: {line}",
        );
    }

    /// The caller's namespace reaches the wire, so a New-resource tab scoped to
    /// one namespace does not silently create in `default`.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_callers_namespace_reaches_the_request_path() {
        let (client, seen) = recording_server().await;
        let doc: serde_json::Value =
            yaml::from_str("apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: my-config\n")
                .unwrap();
        let _ = validate_document(&client, &doc, Some("staging")).await;

        let lines = seen.lock().unwrap().clone();
        assert!(
            lines[0].contains("/api/v1/namespaces/staging/configmaps/my-config"),
            "expected the caller's namespace in the path, got: {}",
            lines[0],
        );
    }

    /// A cluster-scoped kind must NOT gain a namespace segment.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cluster_scoped_kind_keeps_the_cluster_path() {
        let (client, seen) = recording_server().await;
        let doc: serde_json::Value =
            yaml::from_str("apiVersion: v1\nkind: Namespace\nmetadata:\n  name: my-ns\n")
                .unwrap();
        let _ = validate_document(&client, &doc, Some("staging")).await;

        let lines = seen.lock().unwrap().clone();
        assert!(
            lines[0].contains("/api/v1/namespaces/my-ns"),
            "got: {}",
            lines[0]
        );
        assert!(
            !lines[0].contains("/namespaces/staging/"),
            "got: {}",
            lines[0]
        );
    }

    #[test]
    fn parses_api_version_groups() {
        assert_eq!(parse_api_version("v1"), ("".to_string(), "v1".to_string()));
        assert_eq!(
            parse_api_version("apps/v1"),
            ("apps".to_string(), "v1".to_string())
        );
    }

    #[test]
    fn apply_capability_requires_confirm_and_is_not_read_only() {
        let cap = apply_manifest_capability(ClientCache::new(PathBuf::from("/x")));
        assert_eq!(cap.id, "k8s.applyManifest");
        assert!(cap.annotations.requires_confirm);
        assert!(!cap.annotations.read_only);
    }

    #[test]
    fn maps_known_kinds_with_scope() {
        let (_, ns) = gvk_for("Pod").unwrap();
        assert!(ns);
        let (gvk, ns) = gvk_for("Node").unwrap();
        assert!(!ns);
        assert_eq!(gvk.kind, "Node");
        let (gvk, _) = gvk_for("Deployment").unwrap();
        assert_eq!(gvk.group, "apps");
        assert!(gvk_for("Bogus").is_none());
    }

    #[test]
    fn capability_has_expected_id() {
        let cap = get_manifest_capability(ClientCache::new(PathBuf::from("/x")));
        assert_eq!(cap.id, "k8s.getManifest");
        assert!(cap.annotations.read_only);
    }

    /// `obj` as the map `get_manifest_capability` decodes the response into.
    fn fetched(obj: &DynamicObject) -> yaml::Mapping {
        // Through JSON text, as the client decodes the response: a streamed
        // read keeps the order a `serde_json::Value` would sort away.
        serde_json::from_str(&serde_json::to_string(obj).unwrap()).unwrap()
    }

    /// Build a fetched Secret as the API server hands one back: base64 `data`,
    /// plaintext `stringData`, and the whole applied manifest echoed into the
    /// annotation `kubectl` writes.
    fn fetched_secret() -> (ApiResource, DynamicObject) {
        let (gvk, _) = gvk_for("Secret").expect("Secret is a supported kind");
        let ar = ApiResource::from_gvk(&gvk);
        let mut obj = DynamicObject::new("db", &ar).within("team");
        obj.metadata.annotations = Some(std::collections::BTreeMap::from([(
            "kubectl.kubernetes.io/last-applied-configuration".to_string(),
            r#"{"kind":"Secret","data":{"password":"aHVudGVyMg=="}}"#.to_string(),
        )]));
        obj.data = serde_json::json!({
            "type": "Opaque",
            "data": { "password": "aHVudGVyMg==" },
            "stringData": { "plain": "hunter2" },
        });
        (ar, obj)
    }

    /// PR #661 review (CodeRabbit, CWE-200). `k8s.getObject` ran
    /// `redact_secret_data`; `k8s.getManifest` — the *other* ungated reader,
    /// and the one an MCP client reaches for — serialized the fetched object
    /// straight to YAML. `docs/MCP.md` and `redact_secret_data`'s own doc
    /// comment both claimed it ran the redactor. It did not, so every Secret
    /// value and every annotation came back in the clear outside the
    /// consent-gated `k8s.getSecret` path.
    #[test]
    fn get_manifest_redacts_a_secrets_values_and_annotations() {
        let (ar, obj) = fetched_secret();
        let yaml = manifest_yaml(fetched(&obj), &ar).expect("serializes");
        assert!(
            !yaml.contains("aHVudGVyMg=="),
            "the base64 `data` value leaked: {yaml}"
        );
        assert!(
            !yaml.contains("hunter2"),
            "the plaintext `stringData` value leaked: {yaml}"
        );
        // Keys survive so the reader still sees which fields a Secret has —
        // the same trade `k8s.getObject` and the diff path already make.
        assert!(yaml.contains("password"), "keys must survive: {yaml}");
        assert!(yaml.contains("plain"), "keys must survive: {yaml}");
    }

    /// PR #661 follow-up review. The test above drives `manifest_yaml`, so it
    /// would still pass if `get_manifest_capability` stopped calling it and
    /// serialized the fetched object itself — which is the leak this PR
    /// closes, arriving back by the door it came in. This one drives the
    /// capability end to end against a fake API server and asserts on what
    /// `ManifestOut` actually carries.
    #[tokio::test]
    async fn the_get_manifest_handler_never_returns_a_secrets_plaintext() {
        let served = serde_json::json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {
                "name": "db",
                "namespace": "team",
                "annotations": {
                    "kubectl.kubernetes.io/last-applied-configuration":
                        r#"{"kind":"Secret","data":{"password":"aHVudGVyMg=="}}"#,
                },
            },
            "type": "Opaque",
            "data": { "password": "aHVudGVyMg==" },
            "stringData": { "plain": "hunter2" },
        });
        let (client, _uris) =
            crate::list_cap::test_support::mock_slow_pages(vec![served], std::time::Duration::ZERO);
        let cache = ClientCache::new(PathBuf::from("/x"));
        cache.preload("fake", client).await;
        let capability = get_manifest_capability(cache);

        let out = (capability.handler)(serde_json::json!({
            "context": "fake", "kind": "Secret", "namespace": "team", "name": "db"
        }))
        .await
        .expect("the fake API server answers");
        let yaml = out["yaml"].as_str().expect("the capability returns YAML");

        assert!(
            !yaml.contains("aHVudGVyMg=="),
            "the base64 `data` value left the handler: {yaml}"
        );
        assert!(
            !yaml.contains("hunter2"),
            "the plaintext `stringData` value left the handler: {yaml}"
        );
        assert!(yaml.contains("password"), "keys must survive: {yaml}");
        assert!(yaml.contains("plain"), "keys must survive: {yaml}");
        assert!(
            yaml.contains("last-applied-configuration"),
            "the annotation key survives, only its value is blanked: {yaml}"
        );
    }

    /// #1046: the YAML keeps the order the API server sent, as Freelens and
    /// Lens show it, with `apiVersion` and `kind` on top as kubectl puts them.
    /// The body is raw text because `mock_slow_pages` serves a
    /// `serde_json::Value`, which has sorted its keys already.
    #[tokio::test]
    async fn the_get_manifest_handler_keeps_the_servers_key_order() {
        let served = r#"{"kind":"ConfigMap","apiVersion":"v1","metadata":{"name":"web","namespace":"team","uid":"u1","resourceVersion":"7","labels":{"tier":"web","app":"shop"},"managedFields":[{"manager":"kubectl"}]},"data":{"zeta":"1","alpha":"2"}}"#;
        let service = tower::service_fn(move |_: http::Request<kube::client::Body>| async move {
            Ok::<_, std::convert::Infallible>(
                http::Response::builder()
                    .header("content-type", "application/json")
                    .body(kube::client::Body::from(served.as_bytes().to_vec()))
                    .unwrap(),
            )
        });
        let cache = ClientCache::new(PathBuf::from("/x"));
        cache
            .preload("fake", kube::Client::new(service, "default"))
            .await;

        let out = (get_manifest_capability(cache).handler)(serde_json::json!({
            "context": "fake", "kind": "ConfigMap", "namespace": "team", "name": "web"
        }))
        .await
        .expect("the fake API server answers");

        assert_eq!(
            out["yaml"].as_str().expect("the capability returns YAML"),
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: web\n  namespace: team\n  uid: u1\n  resourceVersion: \"7\"\n  labels:\n    tier: web\n    app: shop\ndata:\n  zeta: \"1\"\n  alpha: \"2\"\n",
        );
    }

    /// #980 review: a custom kind read by its hints, whose scope the cluster
    /// cannot give (discovery refused, or not listing it), is read where the
    /// namespace asked for says, as before discovery was consulted. Assuming
    /// namespaced sent a read with no namespace to `namespaces/default/`, a
    /// 404 for a cluster-scoped kind.
    #[tokio::test]
    async fn a_hinted_kind_the_cluster_cannot_scope_is_read_where_its_namespace_says() {
        let served = serde_json::json!({
            "apiVersion": "acme.io/v1", "kind": "ClusterWidget", "metadata": { "name": "w" },
        });
        let (client, uris) =
            crate::list_cap::test_support::mock_slow_pages(vec![served], std::time::Duration::ZERO);
        let cache = ClientCache::new(PathBuf::from("/x"));
        cache.preload("fake", client).await;
        let capability = get_object_capability(cache);
        let read = |namespace: serde_json::Value| {
            serde_json::json!({
                "context": "fake", "kind": "ClusterWidget", "group": "acme.io",
                "version": "v1", "plural": "clusterwidgets", "name": "w", "namespace": namespace,
            })
        };
        let last = || uris.lock().unwrap().last().cloned().unwrap_or_default();

        (capability.handler)(read(serde_json::Value::Null))
            .await
            .expect("the fake API server answers");
        assert!(
            last().starts_with("/apis/acme.io/v1/clusterwidgets/w"),
            "{}",
            last()
        );

        (capability.handler)(read("team".into()))
            .await
            .expect("the fake API server answers");
        assert!(
            last().starts_with("/apis/acme.io/v1/namespaces/team/clusterwidgets/w"),
            "{}",
            last()
        );
    }

    /// The redactor runs for core-group `Secret` and nothing else: a ConfigMap
    /// carries no secret material and its manifest must come back byte for
    /// byte as it always has.
    #[test]
    fn get_manifest_leaves_a_non_secret_manifest_exactly_as_serialized() {
        let (gvk, _) = gvk_for("ConfigMap").expect("ConfigMap is a supported kind");
        let ar = ApiResource::from_gvk(&gvk);
        let mut obj = DynamicObject::new("app", &ar).within("team");
        obj.data = serde_json::json!({ "data": { "greeting": "hello" } });
        assert_eq!(
            manifest_yaml(fetched(&obj), &ar).expect("serializes"),
            yaml::to_string(&obj).expect("serializes"),
        );
    }

    #[test]
    fn splits_multiple_documents_skipping_empty() {
        let yaml = "\
apiVersion: v1
kind: ConfigMap
metadata:
  name: a
---

---
apiVersion: v1
kind: ConfigMap
metadata:
  name: b
";
        let docs = split_documents(yaml).unwrap();
        assert_eq!(docs.len(), 2);
        assert_eq!(docs[0]["metadata"]["name"], "a");
        assert_eq!(docs[1]["metadata"]["name"], "b");
    }

    // ---- #404: request scope comes from the KIND, not from the document ----

    /// The bug itself, at the level it was decided: a namespaced kind with no
    /// `metadata.namespace` must still resolve to a namespace. Reading the
    /// document instead produced `/api/v1/secrets/<name>`, which matches no
    /// route, so the API server answered "the server could not find the
    /// requested resource".
    #[test]
    fn a_namespaced_kind_without_a_namespace_is_not_cluster_scoped() {
        assert_eq!(
            apply_namespace("Secret", "", "v1", None, None).as_deref(),
            Some("default"),
        );
        // The caller's namespace wins over the `default` last resort, so a
        // New-resource tab pointed at `staging` creates in `staging`.
        assert_eq!(
            apply_namespace("Secret", "", "v1", None, Some("staging")).as_deref(),
            Some("staging"),
        );
        // An explicit namespace still wins over both.
        assert_eq!(
            apply_namespace("Secret", "", "v1", Some("prod"), Some("staging")).as_deref(),
            Some("prod"),
        );
        // Empty strings are not namespaces.
        assert_eq!(
            apply_namespace("Secret", "", "v1", Some(""), Some("")).as_deref(),
            Some("default"),
        );
        // Not Secret-specific.
        assert_eq!(
            apply_namespace("ConfigMap", "", "v1", None, None).as_deref(),
            Some("default")
        );
        assert_eq!(
            apply_namespace("Deployment", "apps", "v1", None, None).as_deref(),
            Some("default"),
        );
    }

    /// A cluster-scoped kind stays cluster-scoped even when the document names
    /// a namespace — the API server ignores one there, and a namespaced path
    /// would 404 the same way.
    #[test]
    fn a_cluster_scoped_kind_ignores_any_namespace() {
        assert_eq!(
            apply_namespace("Namespace", "", "v1", None, Some("prod")),
            None
        );
        assert_eq!(apply_namespace("Node", "", "v1", Some("prod"), None), None);
        assert_eq!(
            apply_namespace(
                "ClusterRole",
                "rbac.authorization.k8s.io",
                "v1",
                Some("prod"),
                None
            ),
            None,
        );
    }

    /// A kind this process cannot classify (a custom resource — nothing here
    /// knows a CRD's `scope` without asking the cluster) keeps exactly the
    /// behaviour it had. Guessing would break applying a cluster-scoped CRD,
    /// which works today.
    #[test]
    fn an_unknown_kind_keeps_its_previous_behaviour() {
        assert_eq!(
            apply_namespace("Widget", "acme.io", "v1", Some("prod"), Some("staging")).as_deref(),
            Some("prod"),
        );
        assert_eq!(
            apply_namespace("Widget", "acme.io", "v1", None, Some("staging")),
            None
        );
    }

    /// `gvk_for` keys on the kind alone, so a custom `Service` in someone
    /// else's group must not be mistaken for the core one and forced into a
    /// namespace it may not have.
    #[test]
    fn a_same_named_kind_in_another_group_is_not_the_core_one() {
        assert_eq!(
            apply_namespace("Service", "", "v1", None, None).as_deref(),
            Some("default")
        );
        assert_eq!(
            apply_namespace("Service", "acme.io", "v1", None, None),
            None
        );
    }

    #[test]
    fn resource_ref_pulls_identity() {
        let value: serde_json::Value = yaml::from_str(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n  namespace: prod\n",
        )
        .unwrap();
        let r = resource_ref(&value).unwrap();
        assert_eq!(r.api_version, "apps/v1");
        assert_eq!(r.kind, "Deployment");
        assert_eq!(r.name, "web");
        assert_eq!(r.namespace.as_deref(), Some("prod"));
    }

    #[test]
    fn align_rows_pairs_a_changed_line() {
        let rows = align_rows("spec:\n  replicas: 3\n", "spec:\n  replicas: 5\n");
        assert_eq!(rows.len(), 2);
        assert!(matches!(rows[0].tag, DiffTag::Same));
        assert_eq!(rows[0].left.as_deref(), Some("spec:"));
        assert!(matches!(rows[1].tag, DiffTag::Replace));
        assert_eq!(rows[1].left.as_deref(), Some("  replicas: 3"));
        assert_eq!(rows[1].right.as_deref(), Some("  replicas: 5"));
    }

    #[test]
    fn align_rows_marks_pure_insert_and_delete() {
        let rows = align_rows("a\n", "a\nb\n");
        assert!(matches!(rows[1].tag, DiffTag::Insert));
        assert_eq!(rows[1].left, None);
        assert_eq!(rows[1].right.as_deref(), Some("b"));

        let rows = align_rows("a\nb\n", "a\n");
        assert!(matches!(rows[1].tag, DiffTag::Delete));
        assert_eq!(rows[1].left.as_deref(), Some("b"));
        assert_eq!(rows[1].right, None);
    }

    #[test]
    fn normalize_for_diff_strips_noise_and_status() {
        let mut v: serde_json::Value = yaml::from_str(
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: a\n  resourceVersion: \"7\"\n  managedFields: [x]\n  uid: u\nstatus:\n  phase: Running\ndata:\n  k: v\n",
        ).unwrap();
        normalize_for_diff(&mut v, false);
        assert!(v.get("status").is_none());
        assert!(v["metadata"].get("resourceVersion").is_none());
        assert!(v["metadata"].get("managedFields").is_none());
        assert!(v["metadata"].get("uid").is_none());
        assert_eq!(v["data"]["k"], "v");
    }

    #[test]
    fn normalize_for_diff_redacts_secret_values() {
        let mut v: serde_json::Value = yaml::from_str(
            "apiVersion: v1\nkind: Secret\nmetadata:\n  name: s\ndata:\n  token: c2VjcmV0\n",
        )
        .unwrap();
        normalize_for_diff(&mut v, true);
        assert_ne!(v["data"]["token"], "c2VjcmV0");
    }

    #[test]
    fn canonicalize_strips_trailing_line_whitespace() {
        let mut v = serde_json::json!({ "args": ["# c \nmkdir -p /app \nwhile true; do sleep 30; done;\n"] });
        canonicalize_diff_strings(&mut v);
        assert_eq!(
            v["args"][0],
            "# c\nmkdir -p /app\nwhile true; do sleep 30; done;\n"
        );
    }

    #[test]
    fn normalize_makes_multiline_serialize_as_block_not_quoted() {
        // Same logical script; one side has trailing spaces (would force a writer
        // into escaped quoted style), the other is clean. After normalize_for_diff,
        // both must serialize identically in readable block style — no spurious diff.
        let mut clean = serde_json::json!({ "args": ["# c\nmkdir -p /app\ndone;\n"] });
        let mut spaced = serde_json::json!({ "args": ["# c \nmkdir -p /app \ndone;\n"] });
        normalize_for_diff(&mut clean, false);
        normalize_for_diff(&mut spaced, false);
        let cy = yaml::to_string(&clean).unwrap();
        let sy = yaml::to_string(&spaced).unwrap();
        assert_eq!(cy, sy);
        assert!(cy.contains("- |"), "expected block scalar, got:\n{cy}");
        // And align_rows over the two now shows no changes.
        let rows = align_rows(&cy, &sy);
        assert!(rows.iter().all(|r| matches!(r.tag, DiffTag::Same)));
    }

    /// A stand-in API server for a diff: a GET answers with the live object, a
    /// PATCH (the dry-run apply) with the merged one.
    async fn diff_server(current: serde_json::Value, proposed: serde_json::Value) -> kube::Client {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (current, proposed) = (current.clone(), proposed.clone());
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let body = if req.starts_with("PATCH") { proposed } else { current }.to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let config = kube::Config::new(format!("http://{addr}").parse().unwrap());
        kube::Client::try_from(config).unwrap()
    }

    fn secret_with(token_b64: &str) -> serde_json::Value {
        serde_json::json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": { "name": "db", "namespace": "team", "resourceVersion": "7" },
            "type": "Opaque",
            "data": { "token": token_b64 },
        })
    }

    const OLD_TOKEN: &str = "b2xkLWZpeHR1cmUtdmFsdWU="; // old-fixture-value
    const NEW_TOKEN: &str = "bmV3LWZpeHR1cmUtdmFsdWU="; // new-fixture-value
    const SECRET_DRAFT: &str =
        "apiVersion: v1\nkind: Secret\nmetadata:\n  name: db\n  namespace: team\ndata:\n  token: bmV3LWZpeHR1cmUtdmFsdWU=\n";

    async fn diff_with(capability: Capability, yaml: &str) -> Result<serde_json::Value, CapabilityError> {
        (capability.handler)(serde_json::json!({ "context": "fake", "namespace": "team", "name": "db", "yaml": yaml })).await
    }

    async fn cache_for_secret_diff() -> Arc<ClientCache> {
        let cache = ClientCache::new(PathBuf::from("/x"));
        cache
            .preload("fake", diff_server(secret_with(OLD_TOKEN), secret_with(NEW_TOKEN)).await)
            .await;
        cache
    }

    /// The desktop's Edit screen compares a Secret's draft with the cluster
    /// through this read (#1085), so a changed value shows as changed. It is
    /// the audited, consent-gated twin of `k8s.diffManifest`.
    #[test]
    fn diff_secret_capability_is_a_sensitive_read() {
        let cap = diff_secret_capability(ClientCache::new(PathBuf::from("/x")));
        assert_eq!(cap.id, "k8s.diffSecret");
        assert_eq!(cap.annotations, Annotations::SENSITIVE_READ);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_diff_secret_handler_shows_a_changed_value_on_both_sides() {
        let out = diff_with(diff_secret_capability(cache_for_secret_diff().await), SECRET_DRAFT)
            .await
            .expect("the fake API server answers");
        let doc = &out["documents"][0];
        assert_eq!(doc["changed"], true, "a changed value is a change");
        let text = doc["rows"].to_string();
        assert!(text.contains(OLD_TOKEN), "the live value is on the left");
        assert!(text.contains(NEW_TOKEN), "the draft's value is on the right");
        assert_eq!(doc["currentResourceVersion"], "7");
    }

    /// The ungated diff is unchanged by the gated one: still blanked, so what
    /// an MCP client can read without the gate is what it was.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ungated_diff_still_blanks_the_same_secret() {
        let out = diff_with(diff_manifest_capability(cache_for_secret_diff().await), SECRET_DRAFT)
            .await
            .expect("the fake API server answers");
        let text = out.to_string();
        assert!(!text.contains(OLD_TOKEN), "the live value left the ungated diff");
        assert!(!text.contains(NEW_TOKEN), "the draft's value left the ungated diff");
    }

    /// The confirm names one Secret, from the arguments, so the call is held to
    /// it: one document, that Secret. A second Secret in the same YAML would be
    /// revealed under a prompt that never named it.
    #[tokio::test(flavor = "multi_thread")]
    async fn diff_secret_refuses_more_than_one_document() {
        let two = format!("{SECRET_DRAFT}---
{}", SECRET_DRAFT.replace("name: db", "name: other"));
        let err = diff_with(diff_secret_capability(cache_for_secret_diff().await), &two)
            .await
            .expect_err("two documents under one confirm");
        assert!(err.to_string().contains("one"), "says why: {err}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn diff_secret_refuses_a_document_that_names_another_secret() {
        for draft in [
            SECRET_DRAFT.replace("name: db", "name: other"),
            SECRET_DRAFT.replace("namespace: team", "namespace: elsewhere"),
        ] {
            let err = diff_with(diff_secret_capability(cache_for_secret_diff().await), &draft)
                .await
                .expect_err("the document must be the Secret the confirm names");
            assert!(err.to_string().contains("team/db"), "says which Secret it was asked for: {err}");
        }
    }

    #[test]
    fn diff_secrets_confirm_names_the_secret() {
        let cap = diff_secret_capability(ClientCache::new(PathBuf::from("/x")));
        let fields = srelens_capability::confirm_fields(
            &serde_json::json!({ "context": "prod", "namespace": "team", "name": "db", "yaml": SECRET_DRAFT }),
        );
        let text = srelens_capability::render_confirm(cap.annotations.confirm.unwrap(), &fields).unwrap();
        assert!(text.contains("team/db"), "{text}");
        assert!(text.contains("prod"), "{text}");
    }

    /// Its confirm says it reveals secret material, so it takes Secrets only.
    #[tokio::test(flavor = "multi_thread")]
    async fn diff_secret_refuses_a_document_that_is_not_a_secret() {
        let err = diff_with(
            diff_secret_capability(cache_for_secret_diff().await),
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: db\n  namespace: team\n",
        )
        .await
        .expect_err("a ConfigMap is not a Secret");
        assert!(err.to_string().contains("Secret"), "says why: {err}");
    }

    #[test]
    fn diff_capability_is_read_only() {
        let cap = diff_manifest_capability(ClientCache::new(PathBuf::from("/x")));
        assert_eq!(cap.id, "k8s.diffManifest");
        assert!(cap.annotations.read_only);
        assert!(cap.annotations.sensitive);
    }

    /// The finding on #661: blanking `data` left the same base64 map visible
    /// in `kubectl.kubernetes.io/last-applied-configuration`, which an
    /// `apply`-managed Secret carries in full. A server dry-run apply returns
    /// the merged object, so the LIVE annotation comes back on the proposed
    /// side too — both sides have to be clean.
    ///
    /// Asserted here as well as in `secrets.rs` because this is the reader the
    /// finding was filed against: the redactor being right is one fact, and
    /// the diff path running it over both documents is another.
    #[test]
    fn diff_never_renders_secret_values_hidden_in_an_annotation() {
        let applied = serde_json::json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": { "name": "web-tls", "namespace": "prod" },
            "data": { "token": "U0VDUkVU", "tls.key": "TU9SRQ==" }
        })
        .to_string();
        let live = serde_json::json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {
                "name": "web-tls",
                "namespace": "prod",
                "resourceVersion": "12",
                "annotations": { "kubectl.kubernetes.io/last-applied-configuration": applied }
            },
            "data": { "token": "U0VDUkVU", "tls.key": "TU9SRQ==" }
        });

        let doc = diff_document(
            "Secret".into(),
            "web-tls".into(),
            Some("prod".into()),
            true,
            Some("12".into()),
            live.clone(),
            live,
            true,
        )
        .unwrap();

        // Every rendered cell, both sides: the rows ARE what the panel draws.
        let rendered: String = doc
            .rows
            .iter()
            .flat_map(|r| [r.left.clone(), r.right.clone()])
            .flatten()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !rendered.contains("U0VDUkVU"),
            "leaked a Secret value:\n{rendered}"
        );
        assert!(
            !rendered.contains("TU9SRQ=="),
            "leaked a Secret value:\n{rendered}"
        );
        // The key still names the controller that wrote it — the reader learns
        // the Secret is apply-managed without learning what is in it.
        assert!(rendered.contains("kubectl.kubernetes.io/last-applied-configuration"));
        assert!(rendered.contains("token"), "key names survive: {rendered}");
    }

    /// Where the new rule stops. The SAME annotation is blanked on a Secret
    /// and kept on a ConfigMap, asserted together because either half alone
    /// says nothing: the ConfigMap side holds on the unredacted code this
    /// replaced, and the Secret side would hold on a redactor that blanked
    /// every kind's annotations and hid real changes in the one panel a
    /// reader consults before applying.
    #[test]
    fn diff_blanks_an_annotation_on_a_secret_and_leaves_other_kinds_alone() {
        let annotated = |kind: &str| {
            serde_json::json!({
                "kind": kind,
                "metadata": { "name": "app", "annotations": { "note": "hunter2" } },
                "data": { "key": "value" }
            })
        };

        let mut config_map = annotated("ConfigMap");
        normalize_for_diff(&mut config_map, false);
        assert_eq!(
            config_map["metadata"]["annotations"]["note"],
            serde_json::json!("hunter2")
        );
        assert_eq!(config_map["data"]["key"], serde_json::json!("value"));

        let mut secret = annotated("Secret");
        normalize_for_diff(&mut secret, true);
        assert_eq!(
            secret["metadata"]["annotations"]["note"],
            serde_json::json!(""),
            "a Secret's annotation values are blanked, keys kept"
        );
        assert!(secret["metadata"]["annotations"]
            .as_object()
            .unwrap()
            .contains_key("note"));
    }

    #[test]
    fn parse_conflict_extracts_managers_and_fields() {
        let msg = "Apply failed with 2 conflicts: conflicts with \"kubectl\" using apps/v1:\n- .spec.replicas\n- .spec.template.spec.containers[0].image";
        let c = parse_conflict(msg);
        assert!(c.managers.contains(&"kubectl".to_string()));
        assert!(c.fields.iter().any(|f| f == ".spec.replicas"));
        assert!(c
            .fields
            .iter()
            .any(|f| f == ".spec.template.spec.containers[0].image"));
        assert_eq!(c.message, msg);
    }

    #[test]
    fn parse_conflict_scopes_managers_to_the_with_clause() {
        // Two managers in the "conflicts with ... and ..." clause, plus a
        // quoted value AFTER the clause-ending ':' that must NOT be picked up
        // as a manager.
        let msg = "Apply failed with 2 conflicts: conflicts with \"kubectl\" and \"helm\" using apps/v1:\n- .spec.replicas\n- .metadata.labels.\"app\": \"web\"";
        let c = parse_conflict(msg);
        assert!(c.managers.contains(&"kubectl".to_string()));
        assert!(c.managers.contains(&"helm".to_string()));
        assert_eq!(c.managers.len(), 2);
        assert!(!c.managers.contains(&"web".to_string()));
        assert!(!c.managers.contains(&"app".to_string()));
        assert_eq!(c.message, msg);
    }

    /// Both messages below are an API server's own words (v1.36.1).
    #[test]
    fn parse_conflict_does_not_read_a_subresource_as_a_manager() {
        let msg = "Apply failed with 1 conflict: conflict with \"kubectl.exe\" with subresource \"scale\" using apps/v1: .spec.replicas";
        let c = parse_conflict(msg);
        assert_eq!(c.managers, ["kubectl.exe"]);
        assert_eq!(c.fields, [".spec.replicas"]);
    }

    #[test]
    fn parse_conflict_names_every_manager_when_each_has_its_own_clause() {
        let msg = "Apply failed with 3 conflicts: conflicts with \"helm\" using apps/v1:\n- .metadata.labels.tier\nconflicts with \"kubectl-create\" using apps/v1:\n- .metadata.labels.app\nconflicts with \"kubectl.exe\" with subresource \"scale\" using apps/v1:\n- .spec.replicas";
        let c = parse_conflict(msg);
        assert_eq!(c.managers, ["helm", "kubectl-create", "kubectl.exe"]);
        assert_eq!(
            c.fields,
            [
                ".metadata.labels.tier",
                ".metadata.labels.app",
                ".spec.replicas"
            ]
        );
    }

    #[test]
    fn parse_conflict_keeps_a_manager_with_a_colon_in_its_name() {
        let msg = "Apply failed with 2 conflicts: conflicts with \"kubectl-create\" using v1:\n- .data.a\nconflicts with \"acme:sync\":\n- .data.b";
        assert_eq!(
            parse_conflict(msg).managers,
            ["kubectl-create", "acme:sync"]
        );
    }

    #[test]
    fn parse_conflict_reads_a_manager_whole_whatever_is_in_its_name() {
        let msg = "Apply failed with 1 conflict: conflict with \"kubectl using \\\"acme: x\" using v1: .data.a";
        assert_eq!(parse_conflict(msg).managers, ["kubectl using \\\"acme: x"]);
    }

    /// A ConfigMap API that answers every request, and the PATCH bodies it was sent.
    async fn recording_cache() -> (Arc<ClientCache>, Arc<Mutex<Vec<serde_json::Value>>>) {
        use std::convert::Infallible;

        let bodies = Arc::new(Mutex::new(Vec::new()));
        let recorded = bodies.clone();
        let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
            let recorded = recorded.clone();
            async move {
                let body = request.into_body().collect_bytes().await.unwrap();
                recorded
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(&body).unwrap());
                let answer = r#"{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"web"}}"#;
                Ok::<_, Infallible>(
                    http::Response::builder()
                        .header("content-type", "application/json")
                        .body(kube::client::Body::from(answer.as_bytes().to_vec()))
                        .unwrap(),
                )
            }
        });
        let cache = ClientCache::new(PathBuf::from("/x"));
        cache
            .preload("fake", kube::Client::new(service, "default"))
            .await;
        (cache, bodies)
    }

    const VERSIONED: &str =
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: web\n  resourceVersion: \"6\"\n";

    #[tokio::test]
    async fn apply_sends_the_expected_version_so_the_server_refuses_a_moved_object() {
        let (cache, bodies) = recording_cache().await;
        let apply = apply_manifest_capability(cache);
        for input in [
            serde_json::json!({"context": "fake", "yaml": VERSIONED, "resourceVersion": "7"}),
            serde_json::json!({"context": "fake", "yaml": VERSIONED}),
        ] {
            (apply.handler)(input).await.unwrap();
        }
        let sent: Vec<_> = bodies
            .lock()
            .unwrap()
            .iter()
            .map(|b| b["metadata"]["resourceVersion"].clone())
            .collect();
        // The one asked for, and never the one that happens to be in the YAML.
        assert_eq!(sent, [serde_json::json!("7"), serde_json::Value::Null]);
    }

    #[tokio::test]
    async fn apply_refuses_an_expected_version_for_more_than_one_document() {
        let (cache, bodies) = recording_cache().await;
        let yaml = format!("{VERSIONED}---\n{VERSIONED}");
        let out = (apply_manifest_capability(cache).handler)(
            serde_json::json!({"context": "fake", "yaml": yaml, "resourceVersion": "7"}),
        )
        .await;
        assert!(matches!(out, Err(CapabilityError::InvalidInput(_))));
        assert!(bodies.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn validate_ignores_the_version_in_the_yaml_as_apply_does() {
        let (cache, bodies) = recording_cache().await;
        (validate_manifest_capability(cache).handler)(
            serde_json::json!({"context": "fake", "yaml": VERSIONED}),
        )
        .await
        .unwrap();
        let bodies = bodies.lock().unwrap();
        assert_eq!(bodies.len(), 1);
        assert!(bodies[0]["metadata"].get("resourceVersion").is_none());
    }

    #[test]
    fn overall_applied_requires_nonempty_all_applied() {
        assert!(!overall_applied(&[]));
        let ok = ApplyDoc {
            kind: "Pod".into(),
            name: "a".into(),
            applied: true,
            conflict: None,
            error: None,
        };
        let bad = ApplyDoc {
            kind: "Pod".into(),
            name: "b".into(),
            applied: false,
            conflict: None,
            error: Some("x".into()),
        };
        assert!(overall_applied(std::slice::from_ref(&ok)));
        assert!(!overall_applied(&[ok, bad]));
    }

    #[test]
    fn apply_in_defaults_force_false() {
        let input: ApplyIn = serde_json::from_value(serde_json::json!({
            "context": "c", "yaml": "kind: Pod"
        }))
        .unwrap();
        assert!(!input.force);
    }

    #[test]
    fn manifest_inputs_accept_a_fallback_namespace() {
        let apply: ApplyIn = serde_json::from_value(serde_json::json!({
            "context": "c", "yaml": "kind: ConfigMap", "namespace": "team-a"
        }))
        .unwrap();
        let validate: ValidateIn = serde_json::from_value(serde_json::json!({
            "context": "c", "yaml": "kind: ConfigMap", "namespace": "team-a"
        }))
        .unwrap();
        let diff: DiffIn = serde_json::from_value(serde_json::json!({
            "context": "c", "yaml": "kind: ConfigMap", "namespace": "team-a"
        }))
        .unwrap();
        assert_eq!(apply.namespace.as_deref(), Some("team-a"));
        assert_eq!(validate.namespace.as_deref(), Some("team-a"));
        assert_eq!(diff.namespace.as_deref(), Some("team-a"));
    }

    #[tokio::test]
    async fn namespaced_manifest_without_metadata_namespace_uses_fallback_path() {
        use std::convert::Infallible;
        use std::sync::{Arc, Mutex};

        let seen = Arc::new(Mutex::new(String::new()));
        let captured = seen.clone();
        let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
            *captured.lock().unwrap() = request.uri().path().to_string();
            async move {
                let body = serde_json::json!({
                    "apiVersion": "v1",
                    "kind": "ConfigMap",
                    "metadata": { "name": "cfg", "namespace": "team-a" }
                })
                .to_string();
                Ok::<_, Infallible>(
                    http::Response::builder()
                        .header("content-type", "application/json")
                        .body(kube::client::Body::from(body.into_bytes()))
                        .unwrap(),
                )
            }
        });
        let client = kube::Client::new(service, "client-default");
        let ar = ApiResource::from_gvk(&GroupVersionKind::gvk("", "v1", "ConfigMap"));
        let (api, namespace) = manifest_api(client, &ar, true, None, Some("team-a"));
        let value = serde_json::json!({
            "apiVersion": "v1", "kind": "ConfigMap", "metadata": { "name": "cfg" }
        });
        api.patch("cfg", &PatchParams::apply("srelens"), &Patch::Apply(&value))
            .await
            .unwrap();

        assert_eq!(namespace.as_deref(), Some("team-a"));
        assert_eq!(
            &*seen.lock().unwrap(),
            "/api/v1/namespaces/team-a/configmaps/cfg"
        );
    }

    #[tokio::test]
    async fn explicit_namespace_wins_and_cluster_scope_ignores_fallback() {
        use std::convert::Infallible;

        let service = tower::service_fn(|_: http::Request<kube::client::Body>| async move {
            Ok::<_, Infallible>(http::Response::new(kube::client::Body::empty()))
        });
        let client = kube::Client::new(service, "client-default");
        let config_maps = ApiResource::from_gvk(&GroupVersionKind::gvk("", "v1", "ConfigMap"));
        let (_, explicit) = manifest_api(
            client.clone(),
            &config_maps,
            true,
            Some("from-yaml"),
            Some("from-tab"),
        );
        let (_, context_default) = manifest_api(client.clone(), &config_maps, true, None, None);
        let nodes = ApiResource::from_gvk(&GroupVersionKind::gvk("", "v1", "Node"));
        let (_, cluster_scoped) = manifest_api(client, &nodes, false, None, Some("from-tab"));
        assert_eq!(explicit.as_deref(), Some("from-yaml"));
        assert_eq!(context_default.as_deref(), Some("client-default"));
        assert_eq!(cluster_scoped, None);
    }

    #[tokio::test]
    async fn discovers_unknown_kind_plural_and_cluster_scope() {
        use std::convert::Infallible;

        let service = tower::service_fn(|_: http::Request<kube::client::Body>| async move {
            let body = serde_json::json!({
                "apiVersion": "v1",
                "groupVersion": "example.com/v1",
                "kind": "APIResourceList",
                "resources": [{
                    "name": "people",
                    "singularName": "person",
                    "namespaced": false,
                    "kind": "Person",
                    "verbs": ["get", "patch"]
                }]
            })
            .to_string();
            Ok::<_, Infallible>(
                http::Response::builder()
                    .header("content-type", "application/json")
                    .body(kube::client::Body::from(body.into_bytes()))
                    .unwrap(),
            )
        });
        let client = kube::Client::new(service, "default");
        let resource = ResourceRef {
            api_version: "example.com/v1".into(),
            kind: "Person".into(),
            name: "ada".into(),
            namespace: None,
        };
        let (ar, namespaced) = resolve_manifest_resource(&client, &resource).await.unwrap();
        assert_eq!(ar.plural, "people");
        assert!(!namespaced);
    }

    #[tokio::test]
    async fn discovers_same_named_kind_at_an_unrecognised_version() {
        use std::convert::Infallible;

        let service = tower::service_fn(|_: http::Request<kube::client::Body>| async move {
            let body = serde_json::json!({
                "apiVersion": "v1",
                "groupVersion": "apps/v2",
                "kind": "APIResourceList",
                "resources": [{
                    "name": "deploymentrecords",
                    "singularName": "deploymentrecord",
                    "namespaced": false,
                    "kind": "Deployment",
                    "verbs": ["get", "patch"]
                }]
            })
            .to_string();
            Ok::<_, Infallible>(
                http::Response::builder()
                    .header("content-type", "application/json")
                    .body(kube::client::Body::from(body.into_bytes()))
                    .unwrap(),
            )
        });
        let client = kube::Client::new(service, "default");
        let resource = ResourceRef {
            api_version: "apps/v2".into(),
            kind: "Deployment".into(),
            name: "web".into(),
            namespace: None,
        };

        let (ar, namespaced) = resolve_manifest_resource(&client, &resource).await.unwrap();

        assert_eq!(ar.plural, "deploymentrecords");
        assert!(!namespaced);
    }

    #[test]
    fn capability_error_messages_drop_transport_prefixes() {
        assert_eq!(
            clean_capability_error(CapabilityError::Handler(
                "resource discovery timed out".into(),
            )),
            "resource discovery timed out",
        );
        assert_eq!(
            clean_capability_error(CapabilityError::InvalidInput("bad manifest".into())),
            "bad manifest",
        );
        assert_eq!(
            clean_capability_error(CapabilityError::NotFound("k8s.example".into())),
            "k8s.example",
        );
    }

    #[tokio::test]
    async fn validation_discovery_error_is_clean_for_editor() {
        use std::convert::Infallible;

        let service = tower::service_fn(|_: http::Request<kube::client::Body>| async move {
            let body = serde_json::json!({
                "apiVersion": "v1",
                "kind": "Status",
                "status": "Failure",
                "message": "the server could not find the requested resource",
                "reason": "NotFound",
                "code": 404
            })
            .to_string();
            Ok::<_, Infallible>(
                http::Response::builder()
                    .status(404)
                    .header("content-type", "application/json")
                    .body(kube::client::Body::from(body.into_bytes()))
                    .unwrap(),
            )
        });
        let client = kube::Client::new(service, "default");
        let document = serde_json::json!({
            "apiVersion": "example.com/v1",
            "kind": "Person",
            "metadata": { "name": "ada" }
        });

        let message = validate_document(&client, &document, None)
            .await
            .expect("document has an identity")
            .expect_err("discovery must fail");

        assert!(message.starts_with("discover Person:"), "got: {message}");
        assert!(!message.contains("handler error:"), "got: {message}");
    }

    #[tokio::test]
    async fn apply_keeps_prior_results_and_continues_after_discovery_error() {
        use std::convert::Infallible;

        let seen = Arc::new(Mutex::new(Vec::new()));
        let captured = seen.clone();
        let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
            captured
                .lock()
                .unwrap()
                .push(format!("{} {}", request.method(), request.uri().path()));
            async move {
                let is_discovery = request.uri().path() == "/apis/missing.example/v1";
                let (status, body) = if is_discovery {
                    (
                        404,
                        serde_json::json!({
                            "apiVersion": "v1",
                            "kind": "Status",
                            "status": "Failure",
                            "message": "the server could not find the requested resource",
                            "reason": "NotFound",
                            "code": 404
                        }),
                    )
                } else {
                    (
                        200,
                        serde_json::json!({
                            "apiVersion": "v1",
                            "kind": "ConfigMap",
                            "metadata": { "name": "applied" }
                        }),
                    )
                };
                Ok::<_, Infallible>(
                    http::Response::builder()
                        .status(status)
                        .header("content-type", "application/json")
                        .body(kube::client::Body::from(body.to_string().into_bytes()))
                        .unwrap(),
                )
            }
        });
        let client = kube::Client::new(service, "default");
        let docs = vec![
            serde_json::json!({
                "apiVersion": "v1",
                "kind": "ConfigMap",
                "metadata": { "name": "first" }
            }),
            serde_json::json!({
                "apiVersion": "missing.example/v1",
                "kind": "Widget",
                "metadata": { "name": "missing" }
            }),
            serde_json::json!({
                "apiVersion": "v1",
                "kind": "ConfigMap",
                "metadata": { "name": "third" }
            }),
        ];

        let documents = apply_documents(&client, docs, Some("team-a"), false, None).await;

        assert_eq!(documents.len(), 3);
        assert!(documents[0].applied);
        assert!(!documents[1].applied);
        assert!(
            documents[1]
                .error
                .as_deref()
                .is_some_and(|message| message.starts_with("discover Widget:")),
            "got: {:?}",
            documents[1].error,
        );
        assert!(!documents[1]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("handler error:"),);
        assert!(
            documents[2].applied,
            "processing stopped after discovery failed"
        );
        assert!(!overall_applied(&documents));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "PATCH /api/v1/namespaces/team-a/configmaps/first",
                "GET /apis/missing.example/v1",
                "PATCH /api/v1/namespaces/team-a/configmaps/third",
            ],
        );
    }

    #[tokio::test]
    async fn apply_cluster_scoped_crd_resolves_to_non_namespaced_path_and_strips_noise() {
        use std::convert::Infallible;

        let seen = Arc::new(Mutex::new(Vec::new()));
        let patched_bodies = Arc::new(Mutex::new(Vec::new()));
        let captured = seen.clone();
        let captured_bodies = patched_bodies.clone();

        let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
            let captured = captured.clone();
            let bodies = captured_bodies.clone();
            async move {
                let path = request.uri().path().to_string();
                let method = request.method().to_string();
                captured.lock().unwrap().push(format!("{method} {path}"));
                let body_bytes = request.into_body().collect_bytes().await.unwrap();
                if method == "PATCH" {
                    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_bytes) {
                        bodies.lock().unwrap().push(val);
                    }
                }
                let (status, resp_body) = if path == "/apis/external-secrets.io/v1beta1" {
                    (
                        200,
                        serde_json::json!({
                            "apiVersion": "v1",
                            "kind": "APIResourceList",
                            "groupVersion": "external-secrets.io/v1beta1",
                            "resources": [
                                {
                                    "name": "clustersecretstores",
                                    "singularName": "clustersecretstore",
                                    "namespaced": false,
                                    "kind": "ClusterSecretStore",
                                    "verbs": ["get", "list", "watch", "create", "update", "patch", "delete"]
                                },
                                {
                                    "name": "externalsecrets",
                                    "singularName": "externalsecret",
                                    "namespaced": true,
                                    "kind": "ExternalSecret",
                                    "verbs": ["get", "list", "watch", "create", "update", "patch", "delete"]
                                }
                            ]
                        }),
                    )
                } else {
                    (
                        200,
                        serde_json::json!({
                            "apiVersion": "external-secrets.io/v1beta1",
                            "kind": "Resource",
                            "metadata": { "name": "applied" }
                        }),
                    )
                };
                Ok::<_, Infallible>(
                    http::Response::builder()
                        .status(status)
                        .header("content-type", "application/json")
                        .body(kube::client::Body::from(resp_body.to_string().into_bytes()))
                        .unwrap(),
                )
            }
        });
        let client = kube::Client::new(service, "default");

        let docs = vec![
            serde_json::json!({
                "apiVersion": "external-secrets.io/v1beta1",
                "kind": "ClusterSecretStore",
                "metadata": {
                    "name": "global-vault",
                    "resourceVersion": "999",
                    "managedFields": [{"manager": "old"}],
                    "uid": "1234",
                },
                "status": { "conditions": [] },
                "spec": { "provider": { "vault": {} } }
            }),
            serde_json::json!({
                "apiVersion": "external-secrets.io/v1beta1",
                "kind": "ExternalSecret",
                "metadata": {
                    "name": "db-pass",
                    "namespace": "team-b",
                },
                "spec": { "secretStoreRef": { "name": "global-vault", "kind": "ClusterSecretStore" } }
            }),
        ];

        let documents = apply_documents(&client, docs, Some("team-a"), true, None).await;

        assert_eq!(documents.len(), 2);
        assert!(
            documents[0].applied,
            "ClusterSecretStore apply failed: {:?}",
            documents[0].error
        );
        assert!(
            documents[1].applied,
            "ExternalSecret apply failed: {:?}",
            documents[1].error
        );
        assert!(overall_applied(&documents));

        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "GET /apis/external-secrets.io/v1beta1",
                "PATCH /apis/external-secrets.io/v1beta1/clustersecretstores/global-vault",
                "GET /apis/external-secrets.io/v1beta1",
                "PATCH /apis/external-secrets.io/v1beta1/namespaces/team-b/externalsecrets/db-pass",
            ],
            "cluster-scoped CRD must never route under /namespaces/ even when fallback_namespace is provided"
        );

        let bodies = patched_bodies.lock().unwrap();
        assert_eq!(bodies.len(), 2);
        assert!(
            bodies[0].get("status").is_none(),
            "status should be stripped before apply"
        );
        assert!(
            bodies[0]["metadata"].get("resourceVersion").is_none(),
            "resourceVersion should be stripped"
        );
        assert!(
            bodies[0]["metadata"].get("managedFields").is_none(),
            "managedFields should be stripped"
        );
    }

    // -- aggregate_validation -----------------------------------------------

    #[test]
    fn aggregate_validation_empty_input_is_valid() {
        let out = aggregate_validation(vec![]);
        assert!(out.valid);
        assert!(out.errors.is_empty());
    }

    #[test]
    fn aggregate_validation_identityless_and_valid_docs_are_valid() {
        let out = aggregate_validation(vec![(0, None), (1, Some(Ok(())))]);
        assert!(out.valid);
        assert!(out.errors.is_empty());
    }

    #[test]
    fn aggregate_validation_tags_error_with_doc_index() {
        let out = aggregate_validation(vec![(0, Some(Ok(()))), (2, Some(Err("boom".to_string())))]);
        assert!(!out.valid);
        assert_eq!(out.errors.len(), 1);
        assert_eq!(out.errors[0].doc_index, 2);
        assert_eq!(out.errors[0].message, "boom");
    }

    // -- diff_document -----------------------------------------------------

    #[test]
    fn diff_document_marks_changed_replica_update() {
        let current = serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": { "name": "web" },
            "spec": { "replicas": 3 }
        });
        let proposed = serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": { "name": "web" },
            "spec": { "replicas": 5 }
        });
        let doc = diff_document(
            "Deployment".into(),
            "web".into(),
            None,
            true,
            Some("42".into()),
            current,
            proposed,
            false,
        )
        .unwrap();
        assert!(doc.exists);
        assert!(doc.changed);
        assert_eq!(doc.current_resource_version.as_deref(), Some("42"));
        assert!(doc.rows.iter().any(|r| matches!(r.tag, DiffTag::Replace)));
    }

    #[test]
    fn diff_document_handles_create_with_empty_current() {
        let proposed = serde_json::json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": { "name": "cfg" },
            "data": { "k": "v" }
        });
        let doc = diff_document(
            "ConfigMap".into(),
            "cfg".into(),
            None,
            false,
            None,
            serde_json::json!({}),
            proposed,
            false,
        )
        .unwrap();
        assert!(!doc.exists);
        assert!(doc.changed);
        assert!(doc.current_resource_version.is_none());
        // The current side is empty, so every row is an insert (or the doc
        // has no "same" rows at all since there's nothing to align against).
        assert!(doc.rows.iter().all(|r| r.left.is_none()));
    }

    #[test]
    fn diff_document_redacts_secret_values_on_both_sides() {
        let current = serde_json::json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": { "name": "s" },
            "data": { "token": "c2VjcmV0" }
        });
        let proposed = serde_json::json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": { "name": "s" },
            "data": { "token": "bmV3c2VjcmV0" }
        });
        let doc = diff_document(
            "Secret".into(),
            "s".into(),
            None,
            true,
            None,
            current,
            proposed,
            true,
        )
        .unwrap();
        for row in &doc.rows {
            if let Some(left) = &row.left {
                assert!(!left.contains("c2VjcmV0"));
            }
            if let Some(right) = &row.right {
                assert!(!right.contains("bmV3c2VjcmV0"));
            }
        }
    }

    // -- apply_doc_from_result ----------------------------------------------

    #[test]
    fn apply_doc_from_result_ok_is_applied() {
        let doc = apply_doc_from_result("Pod".into(), "web".into(), Ok(()));
        assert!(doc.applied);
        assert!(doc.conflict.is_none());
        assert!(doc.error.is_none());
    }

    #[test]
    fn apply_doc_from_result_409_becomes_conflict() {
        let err = kube::Error::Api(Box::new(kube::core::Status {
            status: Some(kube::core::response::StatusSummary::Failure),
            message: "conflict with \"kubectl\": .spec.replicas".into(),
            reason: "Conflict".into(),
            code: 409,
            ..Default::default()
        }));
        let doc = apply_doc_from_result("Deployment".into(), "web".into(), Err(err));
        assert!(!doc.applied);
        assert!(doc.error.is_none());
        let conflict = doc.conflict.expect("expected a conflict");
        assert!(conflict.managers.contains(&"kubectl".to_string()));
    }

    #[test]
    fn apply_doc_from_result_other_error_is_cleaned() {
        let err = kube::Error::Api(Box::new(kube::core::Status {
            status: Some(kube::core::response::StatusSummary::Failure),
            message: "boom".into(),
            reason: "InternalError".into(),
            code: 500,
            ..Default::default()
        }));
        let doc = apply_doc_from_result("Deployment".into(), "web".into(), Err(err));
        assert!(!doc.applied);
        assert!(doc.conflict.is_none());
        assert!(doc.error.as_deref().unwrap_or_default().contains("boom"));
    }

    // -- gvk_for extra arms ---------------------------------------------------

    #[test]
    fn gvk_for_covers_more_kinds() {
        let (gvk, ns) = gvk_for("Service").unwrap();
        assert_eq!(gvk.kind, "Service");
        assert!(ns);
        let (gvk, ns) = gvk_for("Ingress").unwrap();
        assert_eq!(gvk.group, "networking.k8s.io");
        assert!(ns);
        let (gvk, ns) = gvk_for("ClusterRole").unwrap();
        assert_eq!(gvk.group, "rbac.authorization.k8s.io");
        assert!(!ns);
        let (gvk, ns) = gvk_for("StorageClass").unwrap();
        assert_eq!(gvk.group, "storage.k8s.io");
        assert!(!ns);
        let (gvk, ns) = gvk_for("HorizontalPodAutoscaler").unwrap();
        assert_eq!(gvk.group, "autoscaling");
        assert!(ns);
        let (gvk, ns) = gvk_for("EndpointSlice").unwrap();
        assert_eq!(gvk.group, "discovery.k8s.io");
        assert!(ns);
        let (gvk, ns) = gvk_for("MutatingWebhookConfiguration").unwrap();
        assert_eq!(gvk.group, "admissionregistration.k8s.io");
        assert!(!ns);

        assert_eq!(
            gvk_for("horizontalpodautoscalers").unwrap().0.kind,
            "HorizontalPodAutoscaler"
        );
        assert_eq!(
            gvk_for("poddisruptionbudgets").unwrap().0.kind,
            "PodDisruptionBudget"
        );
        assert_eq!(gvk_for("priorityclasses").unwrap().0.kind, "PriorityClass");
        assert_eq!(gvk_for("pc").unwrap().0.kind, "PriorityClass");
        assert_eq!(gvk_for("runtimeclasses").unwrap().0.kind, "RuntimeClass");
        assert_eq!(
            gvk_for("mutatingwebhookconfigurations").unwrap().0.kind,
            "MutatingWebhookConfiguration"
        );
        assert_eq!(
            gvk_for("mwc").unwrap().0.kind,
            "MutatingWebhookConfiguration"
        );
        assert_eq!(
            gvk_for("validatingwebhookconfigurations").unwrap().0.kind,
            "ValidatingWebhookConfiguration"
        );
        assert_eq!(
            gvk_for("vwc").unwrap().0.kind,
            "ValidatingWebhookConfiguration"
        );
    }

    // -- resolve_api_resource --------------------------------------------------

    #[test]
    fn resolve_api_resource_uses_static_table_when_no_crd_fields() {
        let input = ManifestIn {
            context: "c".into(),
            kind: "Deployment".into(),
            namespace: Some("prod".into()),
            name: "web".into(),
            group: None,
            version: None,
            plural: None,
        };
        let (ar, namespaced) = resolve_api_resource(&input).unwrap();
        assert_eq!(ar.group, "apps");
        assert_eq!(ar.kind, "Deployment");
        assert!(namespaced);
    }

    #[test]
    fn resolve_api_resource_uses_dynamic_crd_fields_when_supplied() {
        let input = ManifestIn {
            context: "c".into(),
            kind: "Widget".into(),
            namespace: Some("prod".into()),
            name: "w1".into(),
            group: Some("example.com".into()),
            version: Some("v1alpha1".into()),
            plural: Some("widgets".into()),
        };
        let (ar, namespaced) = resolve_api_resource(&input).unwrap();
        assert_eq!(ar.group, "example.com");
        assert_eq!(ar.version, "v1alpha1");
        assert_eq!(ar.kind, "Widget");
        assert_eq!(ar.plural, "widgets");
        assert!(namespaced);
    }

    #[test]
    fn resolve_api_resource_cluster_scoped_when_namespace_empty_for_crd() {
        let input = ManifestIn {
            context: "c".into(),
            kind: "Widget".into(),
            namespace: None,
            name: "w1".into(),
            group: Some("example.com".into()),
            version: Some("v1alpha1".into()),
            plural: Some("widgets".into()),
        };
        let (_, namespaced) = resolve_api_resource(&input).unwrap();
        assert!(!namespaced);
    }

    #[test]
    fn an_unknown_kind_is_refused_with_what_to_pass_for_a_custom_resource() {
        let input = ManifestIn {
            context: "c".into(),
            kind: "IngressRoute".into(),
            namespace: None,
            name: "x".into(),
            group: None,
            version: None,
            plural: None,
        };
        let Err(CapabilityError::Handler(message)) = resolve_api_resource(&input) else {
            panic!("an unknown kind with no group/version/plural must be refused");
        };
        assert!(
            message.starts_with("unsupported kind: IngressRoute"),
            "{message}"
        );
        for word in ["group", "version", "plural"] {
            assert!(message.contains(word), "{message} must name {word}");
        }
    }

    // -- listResource: custom resources (#932) ----------------------------------

    /// A custom resource's kind is the caller's word, and the API server
    /// never checks it: the plural is what the request reaches. A caller
    /// naming core Secrets by group, version and plural, under any kind, must
    /// get a resource that is a Secret, or every check made on the kind —
    /// blanking a Secret's values above all — is skipped.
    #[test]
    fn a_built_in_plural_resolves_to_its_own_kind_whatever_kind_the_caller_names() {
        let (ar, _) = resolve_kind(
            "Anything",
            Some("team"),
            Some(""),
            Some("v1"),
            Some("secrets"),
        )
        .unwrap();
        assert_eq!(ar.kind, "Secret");
        assert!(is_core_secret(&ar));
        // getObject and getManifest resolve through the same function.
        let input = ManifestIn {
            context: "c".into(),
            kind: "Anything".into(),
            namespace: Some("team".into()),
            name: "db".into(),
            group: Some(String::new()),
            version: Some("v1".into()),
            plural: Some("secrets".into()),
        };
        assert_eq!(resolve_api_resource(&input).unwrap().0.kind, "Secret");
        // A custom resource keeps the kind the caller named.
        let (ar, _) = resolve_kind(
            "Widget",
            None,
            Some("example.com"),
            Some("v1"),
            Some("widgets"),
        )
        .unwrap();
        assert_eq!(ar.kind, "Widget");
        // And a plural that only shares a built-in name in another group is not that kind.
        let (ar, _) = resolve_kind(
            "Secret",
            None,
            Some("example.com"),
            Some("v1"),
            Some("secrets"),
        )
        .unwrap();
        assert!(!is_core_secret(&ar));
    }

    /// The payload from review of #934: core Secrets listed under another
    /// kind, asking for `.data`. The values must come back blanked, as they
    /// do for `kind: Secret`; this tool is not consent-gated.
    #[tokio::test]
    async fn listing_secrets_under_another_kind_still_blanks_their_values() {
        let input = list_input(serde_json::json!({
            "context": "c", "kind": "Anything", "namespace": "team",
            "group": "", "version": "v1", "plural": "secrets",
            "fields": [".data", ".metadata.annotations"],
        }));
        let (ar, namespaced) = resolve_kind(
            &input.kind,
            input.namespace.as_deref(),
            input.group.as_deref(),
            input.version.as_deref(),
            input.plural.as_deref(),
        )
        .unwrap();
        let (client, _) = listing_client(serde_json::json!({
            "apiVersion": "v1", "kind": "SecretList", "metadata": {},
            "items": [{
                "apiVersion": "v1", "kind": "Secret",
                "metadata": {"name": "db", "namespace": "team", "annotations": {"note": "hunter2"}},
                "data": {"password": "aHVudGVyMg=="},
            }],
        }));

        let out = list_resource(client, &ar, namespaced, &input)
            .await
            .unwrap();

        let shown = serde_json::to_string(&out.items).unwrap();
        assert!(!shown.contains("aHVudGVyMg=="), "{shown}");
        assert!(!shown.contains("hunter2"), "{shown}");
        assert_eq!(out.items[0].name, "db");
    }

    /// The second lock: whatever kind a resolved resource carries, the core
    /// `secrets` plural is a Secret to the redactor.
    #[test]
    fn the_redactor_knows_a_core_secret_by_its_plural_too() {
        let ar = crate::crds::custom_api_resource("", "v1", "Anything", "secrets");
        assert!(is_core_secret(&ar));
        let object = serde_json::from_value::<DynamicObject>(serde_json::json!({
            "apiVersion": "v1", "kind": "Secret",
            "metadata": {"name": "db", "annotations": {"note": "hunter2"}},
            "data": {"password": "aHVudGVyMg=="},
        }))
        .unwrap();
        let readable =
            serde_json::to_string(&readable_object(object.clone(), &ar).unwrap()).unwrap();
        assert!(
            !readable.contains("aHVudGVyMg==") && !readable.contains("hunter2"),
            "{readable}"
        );
        let yaml = manifest_yaml(fetched(&object), &ar).unwrap();
        assert!(
            !yaml.contains("aHVudGVyMg==") && !yaml.contains("hunter2"),
            "{yaml}"
        );
    }

    /// A client that records each request line and answers every one with
    /// `body`.
    fn listing_client(body: serde_json::Value) -> (kube::Client, Arc<Mutex<Vec<String>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let body = Arc::new(body.to_string());
        let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
            let seen = seen.clone();
            let body = body.clone();
            async move {
                seen.lock()
                    .unwrap()
                    .push(format!("{} {}", request.method(), request.uri()));
                Ok::<_, std::convert::Infallible>(
                    http::Response::builder()
                        .status(200)
                        .header("content-type", "application/json")
                        .body(kube::client::Body::from(body.as_bytes().to_vec()))
                        .unwrap(),
                )
            }
        });
        (kube::Client::new(service, "default"), requests)
    }

    fn ingress_routes() -> serde_json::Value {
        serde_json::json!({
            "apiVersion": "traefik.io/v1alpha1",
            "kind": "IngressRouteList",
            "metadata": {},
            "items": [{
                "apiVersion": "traefik.io/v1alpha1",
                "kind": "IngressRoute",
                "metadata": {"name": "dashboard", "namespace": "edge", "labels": {"app": "web"}},
                "spec": {"entryPoints": ["websecure"]},
            }],
        })
    }

    fn list_input(value: serde_json::Value) -> ListResourceIn {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn list_resource_in_reads_a_custom_resources_group_version_and_plural() {
        let input = list_input(serde_json::json!({
            "context": "c", "kind": "IngressRoute",
            "group": "traefik.io", "version": "v1alpha1", "plural": "ingressroutes",
        }));
        assert_eq!(input.group.as_deref(), Some("traefik.io"));
        assert_eq!(input.version.as_deref(), Some("v1alpha1"));
        assert_eq!(input.plural.as_deref(), Some("ingressroutes"));
        // And a built-in kind needs none of them.
        let plain = list_input(serde_json::json!({"context": "c", "kind": "Pod"}));
        assert_eq!(
            (plain.group, plain.version, plain.plural),
            (None, None, None)
        );
    }

    /// The bug in #932: every custom resource was refused as an unsupported
    /// kind, though getObject and getManifest could already read one. Listed
    /// here through the same resolver, at the custom resource's own path,
    /// with the selector and the projected fields the built-in kinds get.
    #[tokio::test]
    async fn lists_a_custom_resource_in_a_namespace_with_selectors_and_fields() {
        let input = list_input(serde_json::json!({
            "context": "c", "kind": "IngressRoute", "namespace": "edge",
            "group": "traefik.io", "version": "v1alpha1", "plural": "ingressroutes",
            "labelSelector": "app=web", "fields": [".spec.entryPoints"],
        }));
        let (ar, namespaced) = resolve_kind(
            &input.kind,
            input.namespace.as_deref(),
            input.group.as_deref(),
            input.version.as_deref(),
            input.plural.as_deref(),
        )
        .expect("a custom resource with group/version/plural resolves");
        let (client, requests) = listing_client(ingress_routes());

        let out = list_resource(client, &ar, namespaced, &input)
            .await
            .unwrap();

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with("GET /apis/traefik.io/v1alpha1/namespaces/edge/ingressroutes?"),
            "{}",
            requests[0]
        );
        assert!(
            requests[0].contains("labelSelector=app%3Dweb"),
            "{}",
            requests[0]
        );
        assert_eq!(out.items.len(), 1);
        assert_eq!(out.items[0].name, "dashboard");
        assert_eq!(out.items[0].namespace, "edge");
        assert_eq!(
            out.items[0].fields.as_ref().unwrap()[".spec.entryPoints"],
            serde_json::json!(["websecure"])
        );
    }

    #[tokio::test]
    async fn lists_a_custom_resource_across_every_namespace_when_none_is_given() {
        let input = list_input(serde_json::json!({
            "context": "c", "kind": "IngressRoute",
            "group": "traefik.io", "version": "v1alpha1", "plural": "ingressroutes",
        }));
        let (ar, namespaced) = resolve_kind(
            &input.kind,
            None,
            input.group.as_deref(),
            input.version.as_deref(),
            input.plural.as_deref(),
        )
        .unwrap();
        let (client, requests) = listing_client(ingress_routes());

        list_resource(client, &ar, namespaced, &input)
            .await
            .unwrap();

        let line = requests.lock().unwrap()[0].clone();
        assert!(
            line.starts_with("GET /apis/traefik.io/v1alpha1/ingressroutes"),
            "{line}"
        );
    }

    /// A built-in kind is resolved from the table as before, and the extra
    /// fields are only needed for a kind that is not in it.
    #[tokio::test]
    async fn lists_a_built_in_kind_from_the_table_as_before() {
        let input = list_input(
            serde_json::json!({"context": "c", "kind": "Deployment", "namespace": "prod"}),
        );
        let (ar, namespaced) =
            resolve_kind(&input.kind, input.namespace.as_deref(), None, None, None).unwrap();
        let (client, requests) = listing_client(serde_json::json!({
            "apiVersion": "apps/v1", "kind": "DeploymentList", "metadata": {}, "items": [],
        }));

        list_resource(client, &ar, namespaced, &input)
            .await
            .unwrap();

        let line = requests.lock().unwrap()[0].clone();
        assert!(
            line.starts_with("GET /apis/apps/v1/namespaces/prod/deployments"),
            "{line}"
        );
    }

    /// `tools/list` is where an agent learns how to call the tool, so the
    /// three fields have to be in the schema and the description, or the
    /// agent goes on believing custom resources need another tool.
    #[test]
    fn the_tool_tells_an_agent_how_to_list_a_custom_resource() {
        let cap = list_resource_capability(ClientCache::new(PathBuf::from("/x")));
        for field in ["group", "version", "plural"] {
            assert!(
                cap.input_schema["properties"][field]["description"]
                    .as_str()
                    .is_some_and(|d| !d.is_empty()),
                "{field} must be described in the input schema"
            );
        }
        assert!(cap.summary.contains("custom resource"), "{}", cap.summary);
        assert!(cap.summary.contains("`plural`"), "{}", cap.summary);
    }

    // -- listResource / getObject: selectors and projected fields ---------------

    /// The payload an MCP client sends, spelled the way the tool schema
    /// advertises it. The snake_case spelling must not quietly fill the
    /// field: an ignored selector returns the whole, unfiltered list as if it
    /// were the answer.
    #[test]
    fn list_resource_in_reads_the_callers_camel_case_selectors_and_fields() {
        let input: ListResourceIn = serde_json::from_value(serde_json::json!({
            "context": "c", "kind": "Pod", "namespace": "prod",
            "labelSelector": "app=web", "fieldSelector": "spec.nodeName=worker-1",
            "fields": [".spec.nodeName", ".status.phase"],
        }))
        .unwrap();
        assert_eq!(input.label_selector.as_deref(), Some("app=web"));
        assert_eq!(
            input.field_selector.as_deref(),
            Some("spec.nodeName=worker-1")
        );
        assert_eq!(input.fields, [".spec.nodeName", ".status.phase"]);

        let snake: ListResourceIn = serde_json::from_value(serde_json::json!({
            "context": "c", "kind": "Pod", "label_selector": "app=web",
        }))
        .unwrap();
        assert_eq!(snake.label_selector, None);
        assert!(snake.fields.is_empty());
    }

    #[test]
    fn list_resource_in_reads_dynamic_gvk_hints() {
        let input: ListResourceIn = serde_json::from_value(serde_json::json!({
            "context": "c",
            "kind": "VirtualMachine",
            "group": "kubevirt.io",
            "version": "v1",
            "plural": "virtualmachines",
            "namespace": "vms",
        }))
        .unwrap();
        assert_eq!(input.group.as_deref(), Some("kubevirt.io"));
        assert_eq!(input.version.as_deref(), Some("v1"));
        assert_eq!(input.plural.as_deref(), Some("virtualmachines"));
    }

    #[tokio::test]
    async fn resolve_manifest_in_resolves_via_preloaded_discovery() {
        let cache = ClientCache::new(std::path::PathBuf::from("/nonexistent"));
        let mut index = crate::client_cache::DiscoveryIndex::new();
        let crd_res = crate::client_cache::DiscoveredResource {
            ar: crate::crds::custom_api_resource(
                "cert-manager.io",
                "v1",
                "Certificate",
                "certificates",
            ),
            namespaced: true,
        };
        index.insert(crd_res.clone());
        index.insert_alias("cert", &crd_res);
        cache.preload_discovery("ctx", index).await;

        let input = ManifestIn {
            context: "ctx".into(),
            kind: "Certificate".into(),
            namespace: Some("default".into()),
            name: "my-cert".into(),
            group: None,
            version: None,
            plural: None,
        };
        let (ar, ns) = resolve_manifest_in(&cache, &input).await.unwrap();
        assert_eq!(ar.kind, "Certificate");
        assert_eq!(ar.group, "cert-manager.io");
        assert!(ns);

        let input_alias = ManifestIn {
            context: "ctx".into(),
            kind: "cert".into(),
            namespace: Some("default".into()),
            name: "my-cert".into(),
            group: None,
            version: None,
            plural: None,
        };
        let (ar_alias, _) = resolve_manifest_in(&cache, &input_alias).await.unwrap();
        assert_eq!(ar_alias.kind, "Certificate");
    }

    #[test]
    fn list_params_carry_the_selectors_and_skip_empty_ones() {
        let input: ListResourceIn = serde_json::from_value(serde_json::json!({
            "context": "c", "kind": "Pod",
            "labelSelector": "app=web", "fieldSelector": "",
        }))
        .unwrap();
        let lp = list_params(&input);
        assert_eq!(lp.label_selector.as_deref(), Some("app=web"));
        assert_eq!(lp.field_selector, None);
    }

    /// A path the walker cannot read resolves to nothing on every item, and a
    /// column of nulls reads as "none of them have it". Refused up front, so
    /// a malformed request is an error and not an answer about the cluster.
    #[test]
    fn check_fields_refuses_paths_that_could_only_resolve_to_nothing() {
        for bad in [
            "/status/allocatable",
            "{.metadata.name}",
            "status",
            "",
            ".spec.ports[0",
            ".a][",
            ".spec.containers[*].image",
            "..image",
            ".status.conditions[?(@.type==\"Ready\"&&@.status==\"True\")].status",
        ] {
            assert!(
                matches!(
                    check_fields(&[bad.to_string()]),
                    Err(CapabilityError::InvalidInput(_))
                ),
                "{bad:?} must be refused"
            );
        }
        let good = [
            ".status.allocatable",
            ".metadata.labels['node.kubernetes.io/instance-type']",
            ".status.conditions[?(@.type==\"Ready\")].status",
        ]
        .map(String::from);
        assert!(check_fields(&good).is_ok());
        assert!(check_fields(&[".".to_string()]).is_ok(), "root is a path");
    }

    /// Every path is walked once per item, so the count and length a caller
    /// may send are bounded, like every other caller-supplied size (#633).
    #[test]
    fn check_fields_bounds_how_many_paths_and_how_long() {
        let at_limit: Vec<String> = (0..MAX_FIELDS).map(|i| format!(".a{i}")).collect();
        assert!(check_fields(&at_limit).is_ok());
        let over: Vec<String> = (0..=MAX_FIELDS).map(|i| format!(".a{i}")).collect();
        assert!(matches!(
            check_fields(&over),
            Err(CapabilityError::InvalidInput(_))
        ));
        let long = format!(".{}", "a".repeat(MAX_FIELD_CHARS));
        assert!(matches!(
            check_fields(&[long]),
            Err(CapabilityError::InvalidInput(_))
        ));
    }

    #[test]
    fn selectors_longer_than_the_bound_are_refused() {
        let input = |label: String| -> ListResourceIn {
            serde_json::from_value(serde_json::json!({
                "context": "c", "kind": "Pod", "labelSelector": label,
            }))
            .unwrap()
        };
        assert!(check_selectors(&input("a".repeat(MAX_SELECTOR_CHARS))).is_ok());
        assert!(matches!(
            check_selectors(&input("a".repeat(MAX_SELECTOR_CHARS + 1))),
            Err(CapabilityError::InvalidInput(_))
        ));
    }

    /// `tools/list` hands an MCP client the input schema, whose property
    /// descriptions come from these doc comments: the `fields` argument has
    /// to explain its own syntax there, not point at a Rust constant the
    /// client never sees.
    #[test]
    fn the_fields_argument_explains_its_syntax_to_an_mcp_client() {
        for schema in [
            serde_json::to_value(schemars::schema_for!(ListResourceIn)).unwrap(),
            serde_json::to_value(schemars::schema_for!(GetObjectIn)).unwrap(),
        ] {
            let text = schema["properties"]["fields"]["description"]
                .as_str()
                .unwrap();
            assert!(text.contains(".status.allocatable"), "{text}");
            assert!(text.contains("[?(@.type"), "{text}");
            assert!(
                text.contains("[*]"),
                "says wildcards are unsupported: {text}"
            );
            assert!(!text.contains("FIELDS_HELP"), "{text}");
        }
    }

    fn node_object() -> DynamicObject {
        let (gvk, _) = gvk_for("Node").unwrap();
        let mut node =
            DynamicObject::new("worker-1", &ApiResource::from_gvk(&gvk)).data(serde_json::json!({
                "status": { "allocatable": { "cpu": "4", "example.com/fpga": "2" } },
            }));
        node.metadata.managed_fields = Some(vec![Default::default()]);
        node
    }

    #[test]
    fn a_row_carries_each_requested_path_and_null_where_the_item_has_none() {
        let (gvk, _) = gvk_for("Node").unwrap();
        let fields = [".status.allocatable", ".spec.taints"].map(String::from);
        let row = resource_row(node_object(), &ApiResource::from_gvk(&gvk), &fields).unwrap();
        assert_eq!(row.name, "worker-1");
        let projected = row.fields.unwrap();
        assert_eq!(
            projected[".status.allocatable"],
            serde_json::json!({ "cpu": "4", "example.com/fpga": "2" })
        );
        assert_eq!(projected[".spec.taints"], serde_json::Value::Null);
    }

    #[test]
    fn a_row_without_fields_keeps_the_shape_the_ui_reads() {
        let (gvk, _) = gvk_for("Node").unwrap();
        let row = resource_row(node_object(), &ApiResource::from_gvk(&gvk), &[]).unwrap();
        assert_eq!(row.fields, None);
        assert!(serde_json::to_value(&row).unwrap().get("fields").is_none());
    }

    #[test]
    fn projected_metadata_leaves_managed_fields_behind() {
        let (gvk, _) = gvk_for("Node").unwrap();
        let fields = [".metadata".to_string()];
        let row = resource_row(node_object(), &ApiResource::from_gvk(&gvk), &fields).unwrap();
        let projected = row.fields.unwrap();
        assert_eq!(projected[".metadata"]["name"], "worker-1");
        assert!(projected[".metadata"].get("managedFields").is_none());
    }

    fn secret_object() -> (DynamicObject, ApiResource) {
        let (gvk, _) = gvk_for("Secret").unwrap();
        let ar = ApiResource::from_gvk(&gvk);
        let mut secret = DynamicObject::new("db", &ar)
            .within("prod")
            .data(serde_json::json!({ "data": { "password": "aHVudGVyMg==" } }));
        secret.metadata.annotations = Some(
            [("note".to_string(), "hunter2".to_string())]
                .into_iter()
                .collect(),
        );
        (secret, ar)
    }

    /// `listResource` reads Secrets without consent, so a projected `.data`
    /// must arrive blanked like `getObject`'s does — the consent-gated
    /// `k8s.getSecret` stays the only way to the values.
    #[test]
    fn a_secrets_values_never_leave_through_projected_fields() {
        let (secret, ar) = secret_object();
        let fields = [".data", ".metadata.annotations", ".data.password"].map(String::from);
        let row = serde_json::to_string(&resource_row(secret, &ar, &fields).unwrap()).unwrap();
        assert!(!row.contains("aHVudGVyMg=="), "{row}");
        assert!(!row.contains("hunter2"), "{row}");
        assert!(
            row.contains("password"),
            "the key stays, only the value goes: {row}"
        );
    }

    #[test]
    fn get_objects_projection_runs_after_the_secret_is_blanked() {
        let (secret, ar) = secret_object();
        let fields = [".data.password".to_string()];
        let out = serde_json::to_string(&object_out(secret, &ar, &fields).unwrap()).unwrap();
        assert!(!out.contains("aHVudGVyMg=="), "{out}");

        let (secret, ar) = secret_object();
        let whole = serde_json::to_string(&object_out(secret, &ar, &[]).unwrap()).unwrap();
        assert!(
            !whole.contains("aHVudGVyMg==") && !whole.contains("hunter2"),
            "{whole}"
        );
    }

    #[test]
    fn get_object_with_fields_returns_only_those_paths() {
        let (gvk, _) = gvk_for("Node").unwrap();
        let fields = [".status.allocatable".to_string()];
        let out = object_out(node_object(), &ApiResource::from_gvk(&gvk), &fields).unwrap();
        assert_eq!(
            out.object,
            serde_json::json!({ ".status.allocatable": { "cpu": "4", "example.com/fpga": "2" } })
        );
    }

    /// `getObject` takes its target flat, beside `fields` — the shape the
    /// desktop wrapper already sends — and its tool schema lists every
    /// argument as a plain property, which is what an MCP client reads.
    #[test]
    fn get_object_in_takes_the_target_flat_beside_fields() {
        let input: GetObjectIn = serde_json::from_value(serde_json::json!({
            "context": "c", "kind": "Node", "name": "worker-1",
            "fields": [".status.allocatable"],
        }))
        .unwrap();
        assert_eq!(input.target.name, "worker-1");
        assert_eq!(input.fields, [".status.allocatable"]);

        let schema = serde_json::to_value(schemars::schema_for!(GetObjectIn)).unwrap();
        for property in ["context", "kind", "namespace", "name", "group", "fields"] {
            assert!(
                schema["properties"].get(property).is_some(),
                "{property} missing from {schema}"
            );
        }
        let required: Vec<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(
            required.contains(&"context") && required.contains(&"name"),
            "{schema}"
        );
        assert!(!required.contains(&"fields"), "{schema}");
    }

    #[test]
    fn resolve_api_resource_rejects_unsupported_kind() {
        let input = ManifestIn {
            context: "c".into(),
            kind: "Bogus".into(),
            namespace: None,
            name: "x".into(),
            group: None,
            version: None,
            plural: None,
        };
        assert!(resolve_api_resource(&input).is_err());
    }

    #[test]
    fn a_discovered_api_version_resolves_the_bgppeer_the_caller_meant() {
        // The name-only table can only name one of the two BGPPeer CRDs.
        let (gvk, namespaced) = gvk_for("BGPPeer").unwrap();
        assert_eq!(gvk.group, "crd.projectcalico.org");
        assert!(!namespaced);

        let metallb = api_resource_for_api_version("metallb.io/v1beta2", "BGPPeer").unwrap();
        assert_eq!(metallb.group, "metallb.io");
        assert_eq!(metallb.version, "v1beta2");
        assert_eq!(metallb.kind, "BGPPeer");
        assert_eq!(metallb.plural, "bgppeers");
        assert_eq!(metallb.api_version, "metallb.io/v1beta2");

        let calico = api_resource_for_api_version("crd.projectcalico.org/v1", "BGPPeer").unwrap();
        assert_eq!(calico.group, "crd.projectcalico.org");
        assert_eq!(calico.version, "v1");
        assert_ne!(calico.api_version, metallb.api_version);

        // A core-group apiVersion carries no slash.
        let node = api_resource_for_api_version("v1", "Node").unwrap();
        assert_eq!(node.group, "");
        assert_eq!(node.version, "v1");

        // Nothing pinned: the caller falls back to the name-only table.
        assert!(api_resource_for_api_version("", "BGPPeer").is_none());
        assert!(api_resource_for_api_version("   ", "BGPPeer").is_none());
        assert!(api_resource_for_api_version("metallb.io/", "BGPPeer").is_none());
        assert!(api_resource_for_api_version("metallb.io/v1beta2", "").is_none());
    }

    /// The doc promises `None` for a malformed `apiVersion`, and a caller
    /// takes `Some` as "pinned": YAML and Describe then query that resource
    /// instead of the name-only fallback. So a string that is not
    /// `version` or `group/version` must not become a resource.
    #[test]
    fn a_malformed_api_version_pins_nothing() {
        // An empty group beside a slash is not the core group.
        assert!(api_resource_for_api_version("/v1", "BGPPeer").is_none());
        // A second slash is not a version.
        assert!(api_resource_for_api_version("metallb.io/v1/extra", "BGPPeer").is_none());
        assert!(api_resource_for_api_version("a/b/c/d", "BGPPeer").is_none());
        // Whitespace inside either part.
        assert!(api_resource_for_api_version("metallb.io/v1 beta2", "BGPPeer").is_none());
        assert!(api_resource_for_api_version("metal lb.io/v1beta2", "BGPPeer").is_none());
        assert!(api_resource_for_api_version("v 1", "Node").is_none());
        // The well-formed shapes still resolve.
        assert!(api_resource_for_api_version("v1", "Node").is_some());
        assert!(api_resource_for_api_version("metallb.io/v1beta2", "BGPPeer").is_some());
    }

    // -- parse_api_version edge cases ------------------------------------------

    #[test]
    fn parse_api_version_handles_multi_segment_group() {
        // Only the first "/" is a separator; the rest of the string is the version.
        let (group, version) = parse_api_version("networking.k8s.io/v1");
        assert_eq!(group, "networking.k8s.io");
        assert_eq!(version, "v1");
    }

    #[test]
    fn parse_api_version_handles_empty_string() {
        let (group, version) = parse_api_version("");
        assert_eq!(group, "");
        assert_eq!(version, "");
    }

    // -- align_rows additional cases --------------------------------------------

    #[test]
    fn align_rows_pairs_multi_line_replace_group() {
        let current = "a\nb\nc\n";
        let proposed = "a\nx\ny\nc\n";
        let rows = align_rows(current, proposed);
        // First and last rows are unchanged; the two middle lines pair up as
        // Replace rows (delete "b"/insert "x" paired, "c" stays Same-ish since
        // there's no leftover "y" to pair — it becomes a pure Insert).
        assert!(matches!(rows[0].tag, DiffTag::Same));
        assert!(rows
            .iter()
            .any(|r| matches!(r.tag, DiffTag::Replace) && r.left.as_deref() == Some("b")));
        assert!(matches!(rows.last().unwrap().tag, DiffTag::Same));
    }

    #[test]
    fn align_rows_handles_asymmetric_insert_delete_counts() {
        // Two deletes, one insert: one Replace pair, one leftover Delete.
        let rows = align_rows("a\nb\nc\n", "a\nz\n");
        let replace_count = rows
            .iter()
            .filter(|r| matches!(r.tag, DiffTag::Replace))
            .count();
        let delete_count = rows
            .iter()
            .filter(|r| matches!(r.tag, DiffTag::Delete))
            .count();
        assert_eq!(replace_count, 1);
        assert_eq!(delete_count, 1);

        // One delete, two inserts: one Replace pair, one leftover Insert.
        let rows = align_rows("a\nb\n", "a\ny\nz\n");
        let replace_count = rows
            .iter()
            .filter(|r| matches!(r.tag, DiffTag::Replace))
            .count();
        let insert_count = rows
            .iter()
            .filter(|r| matches!(r.tag, DiffTag::Insert))
            .count();
        assert_eq!(replace_count, 1);
        assert_eq!(insert_count, 1);
    }

    // -- normalize_for_diff on stringData --------------------------------------

    #[test]
    fn normalize_for_diff_redacts_string_data() {
        // redact_secret_data blanks BOTH the `data` map and the `stringData`
        // map so no Secret material leaks through the diff path — only the
        // keys survive (so the UI can still show which fields changed).
        let mut v: serde_json::Value = yaml::from_str(
            "apiVersion: v1\nkind: Secret\nmetadata:\n  name: s\n  uid: u\nstringData:\n  password: hunter2\ndata:\n  token: c2VjcmV0\nstatus:\n  phase: Active\n",
        )
        .unwrap();
        normalize_for_diff(&mut v, true);
        assert!(v.get("status").is_none());
        assert!(v["metadata"].get("uid").is_none());
        assert_eq!(v["data"]["token"], "");
        assert!(v["stringData"]
            .as_object()
            .unwrap()
            .contains_key("password"));
        assert_eq!(v["stringData"]["password"], "");
    }

    #[test]
    fn test_cilium_bgp_gvk_scoping() {
        let (gvk, namespaced) =
            gvk_for("CiliumBGPNodeConfig").expect("gvk for CiliumBGPNodeConfig");
        assert_eq!(gvk.group, "cilium.io");
        assert_eq!(gvk.version, "v2");
        assert_eq!(gvk.kind, "CiliumBGPNodeConfig");
        assert!(
            !namespaced,
            "CiliumBGPNodeConfig must be cluster-scoped (non-namespaced)"
        );

        let (gvk, namespaced) =
            gvk_for("CiliumBGPClusterConfig").expect("gvk for CiliumBGPClusterConfig");
        assert_eq!(gvk.group, "cilium.io");
        assert_eq!(gvk.version, "v2");
        assert_eq!(gvk.kind, "CiliumBGPClusterConfig");
        assert!(!namespaced, "CiliumBGPClusterConfig must be cluster-scoped");

        let (gvk, namespaced) =
            gvk_for("CiliumBGPPeerConfig").expect("gvk for CiliumBGPPeerConfig");
        assert_eq!(gvk.group, "cilium.io");
        assert_eq!(gvk.version, "v2");
        assert_eq!(gvk.kind, "CiliumBGPPeerConfig");
        assert!(!namespaced, "CiliumBGPPeerConfig must be cluster-scoped");

        let (gvk, namespaced) =
            gvk_for("CiliumBGPAdvertisement").expect("gvk for CiliumBGPAdvertisement");
        assert_eq!(gvk.group, "cilium.io");
        assert_eq!(gvk.version, "v2");
        assert_eq!(gvk.kind, "CiliumBGPAdvertisement");
        assert!(!namespaced, "CiliumBGPAdvertisement must be cluster-scoped");

        let (gvk, namespaced) =
            gvk_for("CiliumLoadBalancerIPPool").expect("gvk for CiliumLoadBalancerIPPool");
        assert_eq!(gvk.group, "cilium.io");
        assert_eq!(gvk.version, "v2");
        assert_eq!(gvk.kind, "CiliumLoadBalancerIPPool");
        assert!(
            !namespaced,
            "CiliumLoadBalancerIPPool must be cluster-scoped"
        );

        let (gvk, namespaced) =
            gvk_for("CiliumNetworkPolicy").expect("gvk for CiliumNetworkPolicy");
        assert_eq!(gvk.group, "cilium.io");
        assert_eq!(gvk.version, "v2");
        assert_eq!(gvk.kind, "CiliumNetworkPolicy");
        assert!(namespaced, "CiliumNetworkPolicy must be namespaced");
    }

    #[test]
    fn test_matches_field_selector_equality_and_inequality() {
        let obj = serde_json::json!({
            "metadata": {
                "name": "vm-production-1",
                "namespace": "default"
            },
            "status": {
                "nodeName": "harvester-amd008-eu-dus1",
                "phase": "Running"
            }
        });

        // Exact match
        assert!(matches_field_selector(
            &obj,
            "status.nodeName=harvester-amd008-eu-dus1"
        ));
        assert!(matches_field_selector(
            &obj,
            "status.nodeName==harvester-amd008-eu-dus1"
        ));
        assert!(!matches_field_selector(
            &obj,
            "status.nodeName=harvester-amd009-eu-dus1"
        ));

        // Inequality
        assert!(matches_field_selector(
            &obj,
            "status.nodeName!=harvester-amd009-eu-dus1"
        ));
        assert!(!matches_field_selector(
            &obj,
            "status.nodeName!=harvester-amd008-eu-dus1"
        ));

        // Multi-clause
        assert!(matches_field_selector(
            &obj,
            "status.nodeName=harvester-amd008-eu-dus1,status.phase=Running"
        ));
        assert!(!matches_field_selector(
            &obj,
            "status.nodeName=harvester-amd008-eu-dus1,status.phase=Failed"
        ));

        // Missing field
        assert!(!matches_field_selector(
            &obj,
            "spec.nodeName=harvester-amd008-eu-dus1"
        ));
        assert!(matches_field_selector(
            &obj,
            "spec.nodeName!=harvester-amd008-eu-dus1"
        ));
    }

    #[test]
    fn test_matches_field_selector_spec_unschedulable_default_false() {
        let node_without_unschedulable = serde_json::json!({
            "metadata": { "name": "node-schedulable" },
            "spec": {}
        });
        let node_with_unschedulable_true = serde_json::json!({
            "metadata": { "name": "node-cordoned" },
            "spec": { "unschedulable": true }
        });
        let node_with_unschedulable_false = serde_json::json!({
            "metadata": { "name": "node-explicit-schedulable" },
            "spec": { "unschedulable": false }
        });

        assert!(matches_field_selector(
            &node_without_unschedulable,
            "spec.unschedulable=false"
        ));
        assert!(!matches_field_selector(
            &node_without_unschedulable,
            "spec.unschedulable=true"
        ));

        assert!(!matches_field_selector(
            &node_with_unschedulable_true,
            "spec.unschedulable=false"
        ));
        assert!(matches_field_selector(
            &node_with_unschedulable_true,
            "spec.unschedulable=true"
        ));

        assert!(matches_field_selector(
            &node_with_unschedulable_false,
            "spec.unschedulable=false"
        ));
        assert!(!matches_field_selector(
            &node_with_unschedulable_false,
            "spec.unschedulable=true"
        ));
    }

    #[test]
    fn test_list_resource_in_deserializes_camel_case_field_filter() {
        let json = serde_json::json!({
            "context": "c1",
            "kind": "VirtualMachineInstance",
            "fieldFilter": {
                "status.nodeName": "harvester-amd008-eu-dus1"
            }
        });
        let parsed: ListResourceIn = serde_json::from_value(json).unwrap();
        assert_eq!(
            parsed
                .field_filter
                .as_ref()
                .unwrap()
                .get("status.nodeName")
                .unwrap(),
            "harvester-amd008-eu-dus1"
        );
    }
}
