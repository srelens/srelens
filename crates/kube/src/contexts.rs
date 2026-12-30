//! The `k8s.listContexts` capability — reads the kubeconfig and returns its
//! contexts. Surfaced to both the UI and MCP via the shared registry.

use std::path::PathBuf;
use std::sync::Arc;

use srelens_capability::yaml;
use srelens_capability::{Annotations, Capability, CapabilityError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::client_cache::ClientCache;
use crate::cluster_distribution::classify_distribution;
use crate::context_resolve::{resolve_context, resolve_from, ResolvedContext, SourceConfig};
use crate::local_cluster::classify;

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ListContextsIn {
    /// Additional kubeconfig files merged after the default files.
    pub paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContextDto {
    pub name: String,
    /// Identity that survives a rename: the declaring file plus the context's
    /// name within it. `name` is presentation only — it gains a `file/` prefix
    /// as soon as another kubeconfig declares the same context name, so
    /// anything the app remembers per context must key on this instead (#265).
    #[serde(rename = "stableId")]
    pub stable_id: String,
    /// The identity an app's cluster list holds: `stableId` with `#` and `%` encoded in the
    /// file and the name, so no two contexts share it (`ResolvedContext::key`).
    pub key: String,
    /// What an app page asks the host by (#695): `ResolvedContext::pinned_id`, which names
    /// this context alone and is never read as a name or another context's ID. Absolute, so
    /// it depends on the host's working directory: never persist it. Absent when the path
    /// cannot be made absolute, and the host refuses such a context's app requests anyway.
    #[serde(rename = "pinnedId", skip_serializing_if = "Option::is_none")]
    pub pinned_id: Option<String>,
    pub cluster: String,
    pub server: String,
    /// The context's default namespace from the kubeconfig
    /// (`contexts[].context.namespace`); empty when unset — used to scope
    /// views for namespace-restricted credentials that can't list namespaces.
    pub namespace: String,
    #[serde(rename = "isCurrent")]
    pub is_current: bool,
    /// Whether this context points at a local development cluster (kind, k3d,
    /// minikube, docker-desktop, kiac, vind, …). Classified precision-first:
    /// only a tool-generated name earns this, and cloud auth always wins as
    /// remote, so a production cluster is never marked local. See
    /// [`crate::local_cluster`].
    #[serde(rename = "isLocal")]
    pub is_local: bool,
    /// The detected local provider (e.g. `"kind"`, `"vind"`), when `isLocal`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The Kubernetes distribution when the kubeconfig carries a strong,
    /// provider-generated signature (for example `gke`, `eks`, `aks`, or a
    /// precise local provider). Absent rather than guessed for everything else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distribution: Option<String>,
    /// The kubeconfig this context was declared in. Taken from
    /// `ResolvedContext.source` directly — the same field `stable_id` reads —
    /// rather than parsed back out of an identity string, which is fragile
    /// regardless of that string's current format. (`stable_id` itself is
    /// always `{file}#{name}`, unconditionally; it's `name` — this DTO's
    /// presentation field, above — that gains a collision-only prefix (#265),
    /// so don't reach for that distinction here either.)
    #[serde(rename = "sourceFile")]
    pub source_file: String,
    /// The credential MECHANISM, never the credential and never the account.
    /// One of `client certificate`, `token`, `basic`, `impersonation`, `none`,
    /// `exec plugin · <command's basename>` (or bare `exec plugin`), or a
    /// legacy auth-provider's own name (`gcp`, `azure`, `oidc`, …) — or bare
    /// `auth provider` when that name is not shaped like an identifier. See
    /// `context_resolve::auth_kind_of` for the exact mapping and
    /// `context_resolve::identifier` for the shape gate.
    ///
    /// Deliberately excluded: exec ARGUMENTS, the exec command's directory,
    /// and every value in an auth-provider's config map INCLUDING `email`.
    /// The account used to be appended and no longer is — `k8s.listContexts`
    /// is read-only and so not consent-gated, which makes every field here
    /// readable by any connected agent, and the account was decoration on a
    /// string whose job is naming a mechanism.
    #[serde(rename = "authKind")]
    pub auth_kind: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ListContextsOut {
    pub contexts: Vec<ContextDto>,
    /// A partial inventory is usable, but cannot establish legacy ownership.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Build the capability over the shared cache. Supplying `paths` replaces the
/// additional kubeconfig files and invalidates authenticated clients.
/// `managed_dir` is the app's own kubeconfig folder, or `None` to disable that
/// discovery. It is passed in rather than looked up globally so the capability
/// stays hermetic — a global lookup makes every test depend on whatever is in
/// the developer's real config directory. The DIRECTORY is fixed but its
/// CONTENTS are read on each call, which is what lets a config pasted or
/// dropped in while the app runs resolve without a restart (#256).
pub fn list_contexts_capability(
    cache: Arc<ClientCache>,
    default_paths: Vec<PathBuf>,
    managed_dir: Option<PathBuf>,
) -> Capability {
    Capability::typed::<ListContextsIn, ListContextsOut, _, _>(
        "k8s.listContexts",
        "list the kube contexts available in the kubeconfig",
        Annotations::READ_ONLY,
        move |input: ListContextsIn| {
            let cache = cache.clone();
            let default_paths = default_paths.clone();
            let managed_dir = managed_dir.clone();
            async move {
                // A caller that names its own files rebuilds from the static
                // defaults; one that doesn't keeps whatever is already active,
                // so an MCP `{}` call never discards paths the desktop set.
                let mut paths = match input.paths {
                    Some(additional) => {
                        let mut paths = default_paths;
                        for path in additional.into_iter().map(PathBuf::from) {
                            if !paths.contains(&path) {
                                paths.push(path);
                            }
                        }
                        paths
                    }
                    None => cache.paths().await,
                };
                // Both branches then reconcile with the disk, so discovery
                // behaves the same however the capability is invoked.
                //
                // Read HERE, not captured at registry-build time: the folder's
                // contents change while the app runs, and a startup snapshot
                // would miss anything pasted or dropped in afterwards (#256).
                if let Some(dir) = &managed_dir {
                    for managed in crate::connect::kubeconfig_files_in(dir) {
                        if !paths.contains(&managed) {
                            paths.push(managed);
                        }
                    }
                }
                list_from(&cache, paths).await
            }
        },
    )
}

/// `k8s.listContexts` over exactly `paths` — for a host where the caller must
/// not choose the files: the web server, where every user's registry runs in
/// one process as one UID. Unlike [`list_contexts_capability`] it merges no
/// managed folder (that folder is the host's, not the user's) and refuses a
/// caller's `paths`, since another user's kubeconfig sits at a path the server
/// can read. Refused rather than ignored, so a caller that named files is told
/// they were not read instead of being answered from a different set. An empty
/// list, which the web app sends, and an absent one are the same request.
pub fn list_own_contexts_capability(cache: Arc<ClientCache>, paths: Vec<PathBuf>) -> Capability {
    Capability::typed::<ListContextsIn, ListContextsOut, _, _>(
        "k8s.listContexts",
        "list the kube contexts available in the kubeconfig",
        Annotations::READ_ONLY,
        move |input: ListContextsIn| {
            let cache = cache.clone();
            let paths = paths.clone();
            async move {
                if input.paths.is_some_and(|named| !named.is_empty()) {
                    return Err(CapabilityError::InvalidInput(
                        "`paths` is not accepted here: this host lists only the kubeconfigs it \
                         holds for you"
                            .to_string(),
                    ));
                }
                list_from(&cache, paths).await
            }
        },
    )
}

/// Make `paths` the cache's active set and list every context across them.
async fn list_from(
    cache: &ClientCache,
    mut paths: Vec<PathBuf>,
) -> Result<ListContextsOut, CapabilityError> {
    // The paths a capability starts from and the cache seed are both
    // snapshots, so a kubeconfig deleted while the app runs would otherwise be
    // reintroduced on every call and sit in the cache forever — where
    // `load_kubeconfigs` is strict and fails the merged-resolution fallback on
    // the missing file. Only ABSENT files are dropped: one that exists but is
    // malformed still reaches the reader and surfaces its parse error, which
    // the caller needs to see.
    paths.retain(|path| !matches!(path.try_exists(), Ok(false)));
    cache.set_paths(paths).await;
    // Enumerate every context across all files with duplicate-name
    // disambiguation, so contexts that share a name (e.g. `default` across
    // per-cluster kubeconfigs) are all visible and each resolves to its own
    // file — kube-rs merge would drop them.
    let paths = cache.paths().await;
    let mut configs = Vec::new();
    let mut failed = Vec::new();
    for path in &paths {
        match kube::config::Kubeconfig::read_from(path) {
            Ok(config) => configs.push(SourceConfig { source: path.clone(), config }),
            // Parser errors may quote credential values. Report the source,
            // never its contents, on this read-only surface.
            Err(_) => failed.push(path.display().to_string()),
        }
    }
    if configs.is_empty() {
        return Err(CapabilityError::Handler(
            "no kubeconfig contexts could be read".to_string(),
        ));
    }
    let contexts = resolve_from(&configs).into_iter().map(build_context_dto).collect();
    let error = if failed.is_empty() { None } else {
        Some(format!("Could not read kubeconfig files: {}", failed.join(", ")))
    };
    Ok(ListContextsOut { contexts, error })
}

/// Build the DTO for one resolved context. Shared by the capability above and
/// by `dto_for` in tests, so the fixture exercises the exact same mapping
/// rather than a hand-rolled duplicate of it.
fn build_context_dto(rc: ResolvedContext) -> ContextDto {
    // Classify on the raw in-file name (the disambiguating prefix is a file
    // stem, not a signal of local/remote).
    let class = classify(
        &rc.original_name,
        &rc.cluster,
        &rc.server,
        rc.exec_command.as_deref(),
        rc.auth_provider.as_deref(),
    );
    let distribution = classify_distribution(
        class.provider,
        &rc.original_name,
        &rc.cluster,
        &rc.server,
        rc.exec_command.as_deref(),
        rc.auth_provider.as_deref(),
    );
    ContextDto {
        is_current: rc.is_current,
        stable_id: rc.stable_id(),
        key: rc.key(),
        pinned_id: rc.pinned_id(),
        source_file: rc.source.display().to_string(),
        name: rc.display_name,
        cluster: rc.cluster,
        server: rc.server,
        namespace: rc.namespace,
        is_local: class.is_local,
        provider: class.provider.map(|provider| provider.as_str().to_string()),
        distribution,
        auth_kind: rc.auth_kind,
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteContextIn {
    pub context: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DeleteContextOut {
    pub success: bool,
}

/// Build the capability that deletes a context (and its now-unused cluster and
/// user entries) from whichever kubeconfig file it was found in.
///
/// The kubeconfig is parsed and written back, so any existing YAML comments
/// or formatting in the source file are not preserved — this is a known
/// limitation. The write itself is atomic: the new contents are written to a
/// temporary file in the same directory and then renamed over the original,
/// so a failure mid-write cannot leave the kubeconfig truncated or corrupted.
pub fn delete_context_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<DeleteContextIn, DeleteContextOut, _, _>(
        "k8s.deleteContext",
        "delete a context and its associated cluster and user from its kubeconfig source",
        Annotations::DESTRUCTIVE,
        move |input: DeleteContextIn| {
            let cache = cache.clone();
            async move {
                let paths = cache.paths().await;
                // Map the display name back to its owning file + in-file name, so
                // a disambiguated duplicate (`kube_prod/default`) deletes the right
                // context and only from its own file — never a same-named sibling.
                let resolved = resolve_context(&paths, &input.context);
                let (context_name, scan_paths): (String, Vec<PathBuf>) = match resolved {
                    Some(target) => (target.original_name, vec![target.source]),
                    None => (input.context, paths),
                };
                let mut found = false;

                for path in scan_paths {
                    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
                        continue;
                    }
                    let content = match tokio::fs::read_to_string(&path).await {
                        Ok(c) => c,
                        Err(_) => continue,
                    };

                    let mut yaml_value: yaml::Value = match yaml::from_str(&content) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };

                    if let Some(mapping) = yaml_value.as_mapping_mut() {
                        if let Some(contexts) = mapping.get_mut("contexts").and_then(|c| c.as_sequence_mut()) {
                            let mut target_index = None;
                            let mut cluster_to_remove = None;
                            let mut user_to_remove = None;

                            for (i, ctx) in contexts.iter().enumerate() {
                                if let Some(name) = ctx.get("name").and_then(|n| n.as_str()) {
                                    if name == context_name {
                                        target_index = Some(i);
                                        if let Some(context_data) = ctx.get("context") {
                                            cluster_to_remove = context_data.get("cluster").and_then(|c| c.as_str()).map(String::from);
                                            user_to_remove = context_data.get("user").and_then(|u| u.as_str()).map(String::from);
                                        }
                                        break;
                                    }
                                }
                            }

                            if let Some(idx) = target_index {
                                contexts.remove(idx);

                                // Check if cluster or user are used by any other contexts in this file
                                let mut cluster_used = false;
                                let mut user_used = false;
                                for ctx in contexts.iter() {
                                    if let Some(context_data) = ctx.get("context") {
                                        if let Some(c) = context_data.get("cluster").and_then(|c| c.as_str()) {
                                            if Some(c) == cluster_to_remove.as_deref() {
                                                cluster_used = true;
                                            }
                                        }
                                        if let Some(u) = context_data.get("user").and_then(|u| u.as_str()) {
                                            if Some(u) == user_to_remove.as_deref() {
                                                user_used = true;
                                            }
                                        }
                                    }
                                }

                                // Remove the cluster if no longer used
                                if !cluster_used {
                                    if let Some(cluster_name) = cluster_to_remove {
                                        if let Some(clusters) = mapping.get_mut("clusters").and_then(|c| c.as_sequence_mut()) {
                                            if let Some(pos) = clusters.iter().position(|c| c.get("name").and_then(|n| n.as_str()) == Some(&cluster_name)) {
                                                clusters.remove(pos);
                                            }
                                        }
                                    }
                                }

                                // Remove the user if no longer used
                                if !user_used {
                                    if let Some(user_name) = user_to_remove {
                                        if let Some(users) = mapping.get_mut("users").and_then(|u| u.as_sequence_mut()) {
                                            if let Some(pos) = users.iter().position(|u| u.get("name").and_then(|n| n.as_str()) == Some(&user_name)) {
                                                users.remove(pos);
                                            }
                                        }
                                    }
                                }

                                // Update current-context if needed
                                if let Some(current_context) = mapping.get_mut("current-context") {
                                    if current_context.as_str() == Some(&context_name) {
                                        mapping.shift_remove("current-context");
                                    }
                                }

                                // Write back atomically: write to a temp file in the same
                                // directory, then rename over the original so a mid-write
                                // failure can't truncate or corrupt the kubeconfig.
                                let updated_yaml = yaml::to_string(&yaml_value)
                                    .map_err(|e| CapabilityError::Handler(e.to_string()))?;
                                let dir =
                                    path.parent().unwrap_or_else(|| std::path::Path::new("."));
                                let tmp = dir.join(format!(
                                    ".{}.srelens-tmp",
                                    path.file_name()
                                        .and_then(|f| f.to_str())
                                        .unwrap_or("kubeconfig")
                                ));
                                tokio::fs::write(&tmp, &updated_yaml)
                                    .await
                                    .map_err(|e| CapabilityError::Handler(e.to_string()))?;
                                #[cfg(unix)]
                                {
                                    use std::os::unix::fs::PermissionsExt;
                                    if let Ok(meta) = tokio::fs::metadata(&path).await {
                                        let _ = tokio::fs::set_permissions(
                                            &tmp,
                                            std::fs::Permissions::from_mode(
                                                meta.permissions().mode(),
                                            ),
                                        )
                                        .await;
                                    }
                                }
                                tokio::fs::rename(&tmp, &path)
                                    .await
                                    .map_err(|e| CapabilityError::Handler(e.to_string()))?;

                                found = true;
                                break;
                            }
                        }
                    }
                }

                if found {
                    cache.invalidate(&context_name).await;
                    Ok(DeleteContextOut { success: true })
                } else {
                    Err(CapabilityError::Handler(format!(
                        "Context '{}' not found in any loaded kubeconfigs",
                        context_name
                    )))
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use srelens_capability::Registry;
    use serde_json::json;

    /// Build the DTO for a context declared in `file`, carrying `auth_kind`
    /// through from the resolved context — enough to exercise
    /// `build_context_dto`'s file/id/auth handling.
    ///
    /// **`auth_kind` is a parameter, not a placeholder.** It used to be a fixed
    /// `"none"` on the reasoning that the MAPPING is pinned in
    /// `context_resolve.rs`. The mapping is; the JOIN was not — replacing
    /// `auth_kind: rc.auth_kind` with a literal `"none"` in
    /// `build_context_dto` passed the whole crate, which on screen is the
    /// `Auth` column reading `none` for every cluster on every platform with
    /// nothing noticing. Every caller now names the value it expects out the
    /// other end.
    fn dto_for(name: &str, file: &str, auth_kind: &str) -> ContextDto {
        build_context_dto(ResolvedContext {
            display_name: name.to_string(),
            original_name: name.to_string(),
            source: PathBuf::from(file),
            cluster: String::new(),
            server: String::new(),
            user: String::new(),
            namespace: String::new(),
            is_current: false,
            exec_command: None,
            auth_provider: None,
            auth_kind: auth_kind.to_string(),
        })
    }

    #[test]
    fn context_dto_names_the_file_it_was_declared_in() {
        let dto = dto_for("prod-eu", "/home/dana/.kube/config", "exec plugin · gcloud");
        assert_eq!(dto.source_file, "/home/dana/.kube/config");
    }

    #[test]
    fn a_unique_context_name_still_carries_its_file() {
        // `display_name` (the DTO's `name`) gains a `stem/` prefix only on a
        // cross-file collision (#265); a unique name carries none. `stable_id`
        // itself is unconditionally `{source}#{original_name}` — it always
        // embeds the path, collision or not — so it can't be what
        // distinguishes this case. The point stands regardless: `source_file`
        // must come from `ResolvedContext.source` directly, the same place
        // `stable_id` takes it, not by parsing either string back apart.
        let dto = dto_for("only-one", "/home/dana/.kube/edge.yaml", "token");
        assert_eq!(dto.name, "only-one", "unique name carries no collision prefix");
        assert_eq!(dto.source_file, "/home/dana/.kube/edge.yaml");
    }

    #[test]
    fn context_dto_carries_the_resolved_credential_kind() {
        // The JOIN, not the mapping. `auth_kind_of` and every string it can
        // produce are pinned in `context_resolve.rs`; this pins that
        // `build_context_dto` hands the resolved value over untouched, which
        // is the one step between the mapping and the wire. A literal in
        // `build_context_dto` (`auth_kind: "none".to_string()`) used to pass
        // the whole crate — a dead `Auth` column nothing noticed.
        let dto = dto_for("prod-eu", "/home/dana/.kube/config", "exec plugin · gcloud");
        assert_eq!(dto.auth_kind, "exec plugin · gcloud");
        assert_ne!(dto.auth_kind, "none", "the placeholder is not an answer");
    }

    /// **The field NAMES the UI reads, pinned against the JSON rather than
    /// against the struct.**
    ///
    /// Every camelCase name here comes from a `#[serde(rename = …)]`, and a
    /// rename is invisible to every other test in this crate: renaming
    /// `authKind` to `auth_kind`, or `sourceFile` to `source_file`, passed the
    /// whole crate while emptying the column that reads it in
    /// `packages/ui-next`. `stableId` and `isCurrent` were unpinned the same
    /// way. Asserting the serialized keys as a SET closes all of them at once
    /// and fails on a new field arriving unnamed, too.
    #[test]
    fn the_wire_names_every_field_the_ui_reads_by() {
        let dto = dto_for("prod-eu", "/home/dana/.kube/config", "exec plugin · gcloud");
        let json = serde_json::to_value(&dto).expect("ContextDto serializes");
        let object = json.as_object().expect("a JSON object");

        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "authKind",
                "cluster",
                "isCurrent",
                "isLocal",
                "key",
                "name",
                "namespace",
                "pinnedId",
                "server",
                "sourceFile",
                "stableId",
            ],
            "the serialized field names are the UI's contract"
        );

        // And the values arrive under those names rather than merely the names
        // existing: a rename plus a re-add elsewhere would satisfy the set.
        assert_eq!(json["authKind"], "exec plugin · gcloud");
        assert_eq!(json["sourceFile"], "/home/dana/.kube/config");
        assert_eq!(json["stableId"], "/home/dana/.kube/config#prod-eu");
        assert_eq!(json["key"], "/home/dana/.kube/config#prod-eu");
        #[cfg(unix)]
        assert_eq!(json["pinnedId"], "srelens-context:/home/dana/.kube/config#prod-eu");
        assert_eq!(json["isCurrent"], false);
        assert_eq!(json["isLocal"], false);
        assert_eq!(json["name"], "prod-eu");
    }

    /// App pages ask the host by pinned ID (#695): unlike the stable ID, which `a` + `b#c` and
    /// `a#b` + `c` share, it names one context, and its reserved prefix is never read as a
    /// name or another context's ID. A context whose path cannot be made absolute has none,
    /// and the field is absent rather than a relative stand-in the host would refuse.
    #[cfg(unix)]
    #[test]
    fn each_of_two_contexts_sharing_a_stable_id_reports_its_own_pinned_id() {
        let first = serde_json::to_value(dto_for("b#c", "/kube/a", "token")).unwrap();
        let second = serde_json::to_value(dto_for("c", "/kube/a#b", "token")).unwrap();
        assert_eq!(first["stableId"], second["stableId"]);
        assert_eq!(first["pinnedId"], "srelens-context:/kube/a#b%23c");
        assert_eq!(second["pinnedId"], "srelens-context:/kube/a%23b#c");
        let unplaceable = serde_json::to_value(dto_for("default", "", "token")).unwrap();
        assert!(!unplaceable.as_object().unwrap().contains_key("pinnedId"));
    }

    /// The classification fields are optional — `skip_serializing_if` means
    /// they are ABSENT rather than `null` for a cluster the classifier cannot
    /// name, and present under their exact wire names for a local one. Pinned
    /// separately so the set above stays a set of fields that are always there.
    #[test]
    fn a_local_cluster_names_its_provider_and_a_remote_one_omits_the_key() {
        let remote = dto_for("prod-eu", "/home/dana/.kube/config", "token");
        let json = serde_json::to_value(&remote).expect("serializes");
        assert!(!json.as_object().unwrap().contains_key("provider"));
        assert!(!json.as_object().unwrap().contains_key("distribution"));

        let local = build_context_dto(ResolvedContext {
            display_name: "kind-lab".to_string(),
            original_name: "kind-lab".to_string(),
            source: PathBuf::from("/home/dana/.kube/config"),
            cluster: "kind-kind-lab".to_string(),
            server: "https://127.0.0.1:6443".to_string(),
            user: "kind-lab".to_string(),
            namespace: String::new(),
            is_current: false,
            exec_command: None,
            auth_provider: None,
            auth_kind: "client certificate".to_string(),
        });
        let json = serde_json::to_value(&local).expect("serializes");
        assert_eq!(json["isLocal"], true);
        assert_eq!(json["provider"], "kind");
        assert_eq!(json["distribution"], "kind");
        assert_eq!(json["authKind"], "client certificate");
    }

    /// Distribution is deliberately narrower than a context-name guess. A
    /// generated provider signature may group a managed cluster; a human name
    /// that merely contains the same letters must not.
    #[test]
    fn managed_cluster_distributions_use_provider_signatures_not_loose_names() {
        let dto = |name: &str, server: &str, exec: Option<&str>, auth_provider: Option<&str>| {
            build_context_dto(ResolvedContext {
                display_name: name.to_string(),
                original_name: name.to_string(),
                source: PathBuf::from("/home/dana/.kube/config"),
                cluster: name.to_string(),
                server: server.to_string(),
                user: name.to_string(),
                namespace: String::new(),
                is_current: false,
                exec_command: exec.map(str::to_string),
                auth_provider: auth_provider.map(str::to_string),
                auth_kind: "exec plugin".to_string(),
            })
        };

        assert_eq!(
            dto(
                "gke_acme_europe-west4_prod",
                "https://34.1.2.3",
                Some("/usr/local/bin/gke-gcloud-auth-plugin"),
                None,
            )
            .distribution
            .as_deref(),
            Some("gke"),
        );
        assert_eq!(
            dto(
                "prod",
                "https://abc.gr7.us-east-1.eks.amazonaws.com",
                Some("aws"),
                None,
            )
            .distribution
            .as_deref(),
            Some("eks"),
        );
        assert_eq!(
            dto(
                "prod",
                "https://prod-abcd.hcp.westeurope.azmk8s.io:443",
                Some("kubelogin"),
                None,
            )
            .distribution
            .as_deref(),
            Some("aks"),
        );

        assert_eq!(
            dto("my-eks-lab", "https://cluster.example", None, None).distribution,
            None,
            "a human label is not provider evidence",
        );
        assert_eq!(
            dto("prod", "https://cluster.example", None, Some("oidc")).distribution,
            None,
            "generic OIDC is not a distribution",
        );
    }

    #[test]
    fn capability_has_expected_id_and_annotations() {
        let path = PathBuf::from("/nonexistent");
        let cap = list_contexts_capability(ClientCache::new(path.clone()), vec![path], None);
        assert_eq!(cap.id, "k8s.listContexts");
        assert!(cap.annotations.read_only);
    }

    fn one_context(name: &str) -> String {
        format!("clusters:\n- name: {name}\n  cluster: {{ server: https://{name} }}\ncontexts:\n- name: {name}\n  context: {{ cluster: {name}, user: {name} }}\n")
    }

    fn names(out: &serde_json::Value) -> Vec<&str> {
        out["contexts"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect()
    }

    #[tokio::test]
    async fn own_contexts_refuse_a_caller_named_file_and_keep_it_out_of_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine.yaml");
        let theirs = dir.path().join("theirs.yaml");
        std::fs::write(&mine, one_context("mine")).unwrap();
        std::fs::write(&theirs, one_context("theirs")).unwrap();
        let cache = ClientCache::new(mine.clone());
        let mut reg = Registry::new();
        reg.register(list_own_contexts_capability(cache.clone(), vec![mine.clone()]));

        let err = reg.invoke("k8s.listContexts", json!({ "paths": [theirs] })).await.unwrap_err();

        assert!(matches!(err, CapabilityError::InvalidInput(_)), "{err:?}");
        assert_eq!(cache.paths().await, [mine]);
    }

    #[tokio::test]
    async fn own_contexts_list_exactly_the_files_they_were_built_with() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine.yaml");
        let stray = dir.path().join("stray.yaml");
        std::fs::write(&mine, one_context("mine")).unwrap();
        std::fs::write(&stray, one_context("stray")).unwrap();
        // Whatever else reached the cache, the listing puts it back to the
        // capability's own files.
        let cache = ClientCache::new_many(vec![mine.clone(), stray]);
        let mut reg = Registry::new();
        reg.register(list_own_contexts_capability(cache.clone(), vec![mine.clone()]));

        for input in [json!({ "paths": [] }), json!({})] {
            let out = reg.invoke("k8s.listContexts", input.clone()).await.unwrap();
            assert_eq!(names(&out), ["mine"], "{input}");
            assert_eq!(cache.paths().await, [mine.clone()], "{input}");
        }
    }

    #[tokio::test]
    async fn reads_and_parses_a_kubeconfig_file() {
        let dir = std::env::temp_dir();
        let path = dir.join("srelens-test-kubeconfig.yaml");
        tokio::fs::write(
            &path,
            "clusters:\n  - name: a\n    cluster: { server: https://a }\ncontexts:\n  - name: ctx-a\n    context: { cluster: a, user: user-a }\n",
        )
        .await
        .unwrap();

        let mut reg = Registry::new();
        reg.register(list_contexts_capability(ClientCache::new(path.clone()), vec![path.clone()], None));
        let out = reg.invoke("k8s.listContexts", json!({})).await.unwrap();

        assert_eq!(out["contexts"][0]["name"], "ctx-a");
        assert_eq!(out["contexts"][0]["server"], "https://a");
        let _ = tokio::fs::remove_file(&path).await;
    }

    #[tokio::test]
    async fn partial_inventory_reports_unreadable_sources_until_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.yaml");
        let bad = dir.path().join("bad.yaml");
        let yaml = "contexts:\n- name: prod\n  context: { cluster: c }\n";
        std::fs::write(&good, yaml).unwrap();
        std::fs::write(&bad, "contexts: [invalid").unwrap();
        let mut reg = Registry::new();
        reg.register(list_contexts_capability(ClientCache::new(good.clone()), vec![good, bad.clone()], None));
        let partial = reg.invoke("k8s.listContexts", json!({"paths": []})).await.unwrap();
        assert_eq!(partial["contexts"].as_array().unwrap().len(), 1);
        assert!(partial["error"].as_str().unwrap().contains("bad.yaml"));
        std::fs::write(&bad, yaml).unwrap();
        let complete = reg.invoke("k8s.listContexts", json!({"paths": []})).await.unwrap();
        assert_eq!(complete["contexts"].as_array().unwrap().len(), 2);
        assert!(complete.get("error").is_none());
    }

    #[tokio::test]
    async fn missing_file_is_a_handler_error() {
        let mut reg = Registry::new();
        let path = PathBuf::from("/no/such/kubeconfig");
        reg.register(list_contexts_capability(ClientCache::new(path.clone()), vec![path], None));
        let err = reg.invoke("k8s.listContexts", json!({})).await.unwrap_err();
        assert!(matches!(err, CapabilityError::Handler(_)));
    }

    #[tokio::test]
    async fn exposes_the_context_declared_namespace() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "srelens-ctx-namespace-kubeconfig-{}.yaml",
            std::process::id()
        ));
        tokio::fs::write(
            &path,
            r#"apiVersion: v1
kind: Config
clusters:
- name: c
  cluster: { server: "https://example.com" }
contexts:
- name: team-a-ctx
  context: { cluster: c, user: u, namespace: team-a }
- name: no-ns-ctx
  context: { cluster: c, user: u }
users:
- name: u
  user: {}
"#,
        )
        .await
        .unwrap();

        let mut reg = Registry::new();
        reg.register(list_contexts_capability(ClientCache::new(path.clone()), vec![path.clone()], None));
        let out = reg.invoke("k8s.listContexts", json!({})).await.unwrap();
        let contexts = out["contexts"].as_array().unwrap();

        let team_a = contexts.iter().find(|c| c["name"] == "team-a-ctx").unwrap();
        assert_eq!(team_a["namespace"], "team-a");

        let no_ns = contexts.iter().find(|c| c["name"] == "no-ns-ctx").unwrap();
        assert_eq!(no_ns["namespace"], "");

        let _ = tokio::fs::remove_file(&path).await;
    }

    #[tokio::test]
    async fn classifies_local_and_remote_contexts() {
        let dir = std::env::temp_dir();
        // Unique per process so concurrent test runs don't collide on the path.
        let path = dir.join(format!("srelens-classify-kubeconfig-{}.yaml", std::process::id()));
        // A local kind cluster (client-cert auth) and a managed EKS cluster
        // (aws exec plugin) side by side.
        tokio::fs::write(
            &path,
            r#"apiVersion: v1
kind: Config
clusters:
- name: kind-dev
  cluster: { server: "https://127.0.0.1:6443" }
- name: eks-prod
  cluster: { server: "https://abc123.gr7.us-east-1.eks.amazonaws.com" }
contexts:
- name: kind-dev
  context: { cluster: kind-dev, user: kind-dev }
- name: eks-prod
  context: { cluster: eks-prod, user: eks-prod }
users:
- name: kind-dev
  user: { client-certificate-data: abc }
- name: eks-prod
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      command: aws
      args: ["eks", "get-token"]
"#,
        )
        .await
        .unwrap();

        let mut reg = Registry::new();
        reg.register(list_contexts_capability(ClientCache::new(path.clone()), vec![path.clone()], None));
        let out = reg.invoke("k8s.listContexts", json!({})).await.unwrap();
        let contexts = out["contexts"].as_array().unwrap();

        let kind = contexts.iter().find(|c| c["name"] == "kind-dev").unwrap();
        assert_eq!(kind["isLocal"], true);
        assert_eq!(kind["provider"], "kind");

        // Managed EKS: remote despite reachability. The local-provider field is
        // omitted while the independent distribution field names EKS.
        let eks = contexts.iter().find(|c| c["name"] == "eks-prod").unwrap();
        assert_eq!(eks["isLocal"], false);
        assert!(eks["provider"].is_null());
        assert_eq!(eks["distribution"], "eks");

        let _ = tokio::fs::remove_file(&path).await;
    }

    #[tokio::test]
    async fn a_kubeconfig_dropped_into_the_managed_folder_resolves_without_a_restart() {
        // The #256 case: the capability is built once at startup, and the file
        // appears afterwards. Reading the folder per call — rather than
        // capturing its contents — is what makes it visible.
        let dir = std::env::temp_dir().join(format!("srelens-managed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("base.yaml");
        tokio::fs::write(
            &base,
            "clusters:\n- name: a\n  cluster: { server: https://a }\ncontexts:\n- name: ctx-a\n  context: { cluster: a, user: user-a }\n",
        ).await.unwrap();

        let managed = dir.join("managed");
        std::fs::create_dir_all(&managed).unwrap();

        let cache = ClientCache::new(base.clone());
        let mut reg = Registry::new();
        reg.register(list_contexts_capability(
            cache,
            vec![base.clone()],
            Some(managed.clone()),
        ));

        // Registered while the folder is empty.
        let before = reg.invoke("k8s.listContexts", json!({ "paths": [] })).await.unwrap();
        assert_eq!(before["contexts"].as_array().unwrap().len(), 1);

        // Now a config is pasted in, long after the capability was built.
        tokio::fs::write(
            managed.join("pasted.yaml"),
            "clusters:\n- name: b\n  cluster: { server: https://b }\ncontexts:\n- name: ctx-b\n  context: { cluster: b, user: user-b }\n",
        ).await.unwrap();

        let after = reg.invoke("k8s.listContexts", json!({ "paths": [] })).await.unwrap();
        let names: Vec<String> = after["contexts"].as_array().unwrap().iter()
            .map(|c| c["name"].as_str().unwrap().to_string()).collect();
        assert!(names.iter().any(|n| n == "ctx-b"), "pasted context missing: {names:?}");

        // …and removing it takes the context away again, no restart either.
        std::fs::remove_file(managed.join("pasted.yaml")).unwrap();
        let removed = reg.invoke("k8s.listContexts", json!({ "paths": [] })).await.unwrap();
        let names: Vec<String> = removed["contexts"].as_array().unwrap().iter()
            .map(|c| c["name"].as_str().unwrap().to_string()).collect();
        assert!(!names.iter().any(|n| n == "ctx-b"), "deleted context lingered: {names:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_managed_file_deleted_at_runtime_leaves_the_active_path_set() {
        let dir = std::env::temp_dir().join(format!("srelens-repro-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("base.yaml");
        std::fs::write(&base, "clusters:\n- name: a\n  cluster: { server: https://a }\ncontexts:\n- name: ctx-a\n  context: { cluster: a, user: user-a }\n").unwrap();
        let managed = dir.join("managed");
        std::fs::create_dir_all(&managed).unwrap();
        let pasted = managed.join("pasted.yaml");
        std::fs::write(&pasted, "clusters:\n- name: b\n  cluster: { server: https://b }\ncontexts:\n- name: ctx-b\n  context: { cluster: b, user: user-b }\n").unwrap();

        // Startup: default_kubeconfig_paths() included the managed file.
        let startup_paths = vec![base.clone(), pasted.clone()];
        let cache = ClientCache::new(base.clone());
        let mut reg = Registry::new();
        reg.register(list_contexts_capability(cache.clone(), startup_paths, Some(managed.clone())));

        // The user deletes it while the app runs.
        std::fs::remove_file(&pasted).unwrap();

        let out = reg.invoke("k8s.listContexts", json!({ "paths": [] })).await.unwrap();
        let names: Vec<String> = out["contexts"].as_array().unwrap().iter()
            .map(|c| c["name"].as_str().unwrap().to_string()).collect();
        assert_eq!(names, ["ctx-a"], "the deleted context must be gone");

        // The important half: default_paths is a startup SNAPSHOT that still
        // holds the deleted file, so without pruning it would be reintroduced
        // on every call and linger in the cache — where the strict merged
        // fallback in load_kubeconfigs fails on the missing file.
        let active = cache.paths().await;
        assert!(
            !active.contains(&pasted),
            "deleted kubeconfig still active: {active:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn discovery_self_heals_for_a_caller_that_sends_no_paths() {
        // An MCP client calls k8s.listContexts with {}. Reconciliation used to
        // run only when `paths` was present, so such a caller kept whatever
        // the startup cache seed held — including files since deleted.
        let dir = std::env::temp_dir().join(format!("srelens-nopaths-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("base.yaml");
        std::fs::write(&base, "clusters:\n- name: a\n  cluster: { server: https://a }\ncontexts:\n- name: ctx-a\n  context: { cluster: a, user: user-a }\n").unwrap();
        let managed = dir.join("managed");
        std::fs::create_dir_all(&managed).unwrap();
        let seeded = managed.join("seeded.yaml");
        std::fs::write(&seeded, "clusters:\n- name: b\n  cluster: { server: https://b }\ncontexts:\n- name: ctx-b\n  context: { cluster: b, user: user-b }\n").unwrap();

        // Cache seeded at startup with the managed file, as the desktop does.
        let cache = ClientCache::new_many(vec![base.clone(), seeded.clone()]);
        let mut reg = Registry::new();
        reg.register(list_contexts_capability(
            cache.clone(),
            vec![base.clone()],
            Some(managed.clone()),
        ));

        // A NEW file appears, and the seeded one is deleted.
        std::fs::write(managed.join("added.yaml"), "clusters:\n- name: c\n  cluster: { server: https://c }\ncontexts:\n- name: ctx-c\n  context: { cluster: c, user: user-c }\n").unwrap();
        std::fs::remove_file(&seeded).unwrap();

        // Invoked with NO paths key at all.
        let out = reg.invoke("k8s.listContexts", json!({})).await.unwrap();
        let names: Vec<String> = out["contexts"].as_array().unwrap().iter()
            .map(|c| c["name"].as_str().unwrap().to_string()).collect();
        assert!(names.iter().any(|n| n == "ctx-c"), "new file not discovered: {names:?}");
        assert!(!names.iter().any(|n| n == "ctx-b"), "deleted file lingered: {names:?}");

        let active = cache.paths().await;
        assert!(!active.contains(&seeded), "deleted path still active: {active:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn merges_additional_kubeconfig_files() {
        let dir = std::env::temp_dir();
        let first = dir.join("srelens-contexts-first.yaml");
        let second = dir.join("srelens-contexts-second.yaml");
        tokio::fs::write(
            &first,
            "clusters:\n- name: a\n  cluster: { server: https://a }\ncontexts:\n- name: ctx-a\n  context: { cluster: a, user: user-a }\n",
        ).await.unwrap();
        tokio::fs::write(
            &second,
            "clusters:\n- name: b\n  cluster: { server: https://b }\ncontexts:\n- name: ctx-b\n  context: { cluster: b, user: user-b }\n",
        ).await.unwrap();

        let cache = ClientCache::new(first.clone());
        let mut reg = Registry::new();
        reg.register(list_contexts_capability(cache, vec![first.clone()], None));
        let out = reg.invoke(
            "k8s.listContexts",
            json!({ "paths": [second.to_string_lossy()] }),
        ).await.unwrap();
        assert_eq!(out["contexts"].as_array().unwrap().len(), 2);
        assert_eq!(out["contexts"][1]["name"], "ctx-b");

        let _ = tokio::fs::remove_file(first).await;
        let _ = tokio::fs::remove_file(second).await;
    }

    #[tokio::test]
    async fn deletes_a_context_from_kubeconfig_file() {
        let dir = std::env::temp_dir();
        let unique = format!(
            "srelens-test-delete-{}-{}.yaml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let path = dir.join(unique);
        tokio::fs::write(
            &path,
            "clusters:\n  - name: a\n    cluster: { server: https://a }\ncontexts:\n  - name: ctx-a\n    context: { cluster: a, user: user-a }\nusers:\n  - name: user-a\n    user: {}\n",
        )
        .await
        .unwrap();

        let cache = ClientCache::new(path.clone());
        let mut reg = Registry::new();
        reg.register(delete_context_capability(cache.clone()));
        reg.register(list_contexts_capability(cache.clone(), vec![path.clone()], None));

        // Delete the context
        let out = reg.invoke("k8s.deleteContext", json!({ "context": "ctx-a" })).await.unwrap();
        assert_eq!(out["success"], true);

        // List contexts to check that it is empty
        let out_list = reg.invoke("k8s.listContexts", json!({})).await.unwrap();
        assert_eq!(out_list["contexts"].as_array().unwrap().len(), 0);

        // Verify the file content on disk has no clusters, contexts, or users
        let file_content = tokio::fs::read_to_string(&path).await.unwrap();
        assert!(!file_content.contains("ctx-a"));
        assert!(!file_content.contains("https://a"));
        assert!(!file_content.contains("user-a"));

        let _ = tokio::fs::remove_file(&path).await;
    }

    /// The file is the user's own kubeconfig: what stays must stay where it
    /// was, in the user's key order, with values that still read as text.
    #[tokio::test]
    async fn deleting_the_current_context_leaves_the_rest_of_the_file_in_order() {
        let path = std::env::temp_dir().join(format!(
            "srelens-test-delete-order-{}-{}.yaml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        tokio::fs::write(
            &path,
            concat!(
                "current-context: ctx-a\n",
                "kind: Config\n",
                "apiVersion: v1\n",
                "preferences: {}\n",
                "clusters:\n",
                "- name: a\n  cluster:\n    server: https://a\n",
                "- name: b\n  cluster:\n    server: https://b\n    insecure-skip-tls-verify: true\n",
                "contexts:\n",
                "- name: ctx-a\n  context:\n    cluster: a\n    user: user-a\n",
                "- name: ctx-b\n  context:\n    user: user-b\n    cluster: b\n    namespace: \"012\"\n",
                "users:\n",
                "- name: user-a\n  user: {}\n",
                "- name: user-b\n  user:\n    token: \"yes\"\n",
            ),
        )
        .await
        .unwrap();

        let cache = ClientCache::new(path.clone());
        let mut reg = Registry::new();
        reg.register(delete_context_capability(cache.clone()));
        let out = reg.invoke("k8s.deleteContext", json!({ "context": "ctx-a" })).await.unwrap();
        assert_eq!(out["success"], true);

        let rewritten = tokio::fs::read_to_string(&path).await.unwrap();
        let _ = tokio::fs::remove_file(&path).await;
        assert_eq!(
            rewritten,
            concat!(
                "kind: Config\n",
                "apiVersion: v1\n",
                "preferences: {}\n",
                "clusters:\n",
                "- name: b\n  cluster:\n    server: https://b\n    insecure-skip-tls-verify: true\n",
                "contexts:\n",
                "- name: ctx-b\n  context:\n    user: user-b\n    cluster: b\n    namespace: \"012\"\n",
                "users:\n",
                "- name: user-b\n  user:\n    token: \"yes\"\n",
            )
        );
    }
}
