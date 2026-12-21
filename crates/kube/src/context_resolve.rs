//! Context enumeration with duplicate-name disambiguation.
//!
//! Kubeconfig merge (kubectl semantics, [`kube::config::Kubeconfig::merge`])
//! silently drops any context/cluster/user whose name already exists —
//! "first file wins". A user who adds many per-cluster kubeconfigs that reuse a
//! generic context name (`default`, `kubernetes-admin@kubernetes`) therefore
//! sees only the first of each name, and can only ever connect to that one.
//!
//! We instead enumerate every context across all files and give each a unique
//! *display name*: a name that is globally unique is kept as-is (kubectl-
//! compatible, zero change for normal setups); a name that appears in more than
//! one file is prefixed with its source file's stem — `default` becomes
//! `kube_prod/default` — so every cluster is visible and each display name
//! round-trips to the exact file that owns it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use kube::config::{AuthInfo, Kubeconfig};

/// One context resolved to a unique, user-facing identity plus everything
/// needed to enumerate it and to reconnect via its own file.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedContext {
    /// Unique, user-facing name (disambiguated on collision).
    pub display_name: String,
    /// The context's name within its own file (what kube-rs expects).
    pub original_name: String,
    /// The kubeconfig file that declares this context.
    pub source: PathBuf,
    pub cluster: String,
    pub server: String,
    pub user: String,
    pub namespace: String,
    pub is_current: bool,
    /// The user's exec auth command, if any (for local/remote classification).
    pub exec_command: Option<String>,
    /// The user's auth-provider name, if any (for classification).
    pub auth_provider: Option<String>,
    /// The credential MECHANISM this context's `auth-info` uses — never the
    /// credential itself. See [`auth_kind_of`] for exactly what values this
    /// takes. Computed once here, while the file is already parsed in memory,
    /// rather than by re-reading the kubeconfig again per context.
    pub auth_kind: String,
}

impl ResolvedContext {
    /// An identity that survives a rename.
    ///
    /// `display_name` is not identity: it gains a `file/` prefix the moment
    /// another kubeconfig declares the same context name, so a context the
    /// user never touched can be renamed by adding an unrelated file — taking
    /// every per-context setting keyed by that name with it (#265). The
    /// declaring file plus the name inside that file does not move.
    pub fn stable_id(&self) -> String {
        format!("{}#{}", self.source.display(), self.original_name)
    }

    /// [`stable_id`](Self::stable_id) with the kubeconfig path made absolute: the form a
    /// caller that has already checked this context passes on, so a later lookup reaches
    /// this context and nothing else.
    ///
    /// Explicitly prefixed, so [`resolve_context`] never takes it for a context name, even when
    /// the kubeconfig was added by a relative path. Never persisted: settings keep
    /// `stable_id`, which must not change for relative paths.
    ///
    /// Unlike `stable_id`, it names exactly one context: `#` and `%` in the path are
    /// percent-encoded, so the first `#` is always the delimiter. A path `a` with context
    /// `b#c` and a path `a#b` with context `c` share a stable ID but not a pinned one.
    ///
    /// `None` when the path cannot be made absolute (an empty path, or a working directory
    /// that no longer exists): a relative fallback would not be recognised as an ID, so a
    /// caller must refuse rather than dispatch under it.
    pub fn pinned_id(&self) -> Option<String> {
        let source = std::path::absolute(&self.source).ok()?;
        Some(format!(
            "srelens-context:{}#{}",
            encode_path(&source),
            encode_part(&self.original_name)
        ))
    }

    /// The identity an app's cluster list holds (`extensions.configure` `clusters`).
    ///
    /// Like [`stable_id`](Self::stable_id) it keeps the path as given, so it does not depend
    /// on the working directory; unlike it, `#` and `%` are percent-encoded in each part, so
    /// the first `#` is always the delimiter and no two contexts share a key. A path `a` with
    /// context `b#c` and a path `a#b` with context `c` share a stable ID but not a key, so a
    /// list naming one can never admit the other, whether or not both are ever listed.
    pub fn key(&self) -> String {
        format!(
            "{}#{}",
            encode_path(&self.source),
            encode_part(&self.original_name)
        )
    }
}

/// One part of a pinned ID or key: `%` and `#` encoded, so `#` can delimit the parts.
fn encode_part(part: &str) -> String {
    part.replace('%', "%25").replace('#', "%23")
}

/// The path part of a pinned ID or key, from the path's native bytes rather than its
/// `display()` form, which is lossy: two files that differ only in bytes that are not UTF-8
/// display as the same replacement character. A path that is valid UTF-8 is encoded as text
/// (`encode_part`); any other is encoded unit by unit, with every unit that is not printable
/// ASCII written as `%xx` (Unix bytes) or `%uxxxx` (Windows code units). A literal `%` is
/// always `%25`, so the two forms cannot collide.
fn encode_path(path: &Path) -> String {
    if let Some(text) = path.to_str() {
        return encode_part(text);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str()
            .as_bytes()
            .iter()
            .map(|&b| match b {
                b'#' => "%23".to_string(),
                b'%' => "%25".to_string(),
                0x20..=0x7e => (b as char).to_string(),
                _ => format!("%{b:02x}"),
            })
            .collect()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .map(|unit| match unit {
                0x23 => "%23".to_string(),
                0x25 => "%25".to_string(),
                0x20..=0x7e => (unit as u8 as char).to_string(),
                _ => format!("%u{unit:04x}"),
            })
            .collect()
    }
}

/// The complete dispatch form emitted by `pinned_id`: the prefix alone is also
/// valid in ordinary context names and must not reserve them.
pub fn is_pinned_context(name: &str) -> bool {
    let Some((source, context)) = name
        .strip_prefix("srelens-context:")
        .and_then(|id| id.split_once('#'))
    else {
        return false;
    };
    // Each part carries only the escapes its generator emits, and nothing else is
    // reserved: `%23` and `%25` in both parts, and in the path part the escapes
    // `encode_path` writes for a unit it does not print (lowercase hex; `%xx` for a byte on
    // Unix, `%uxxxx` for a UTF-16 unit on Windows). A literal name such as `%41` for a
    // printable `A`, or the other platform's form, stays a name.
    let escaped = |suffix: &str| suffix.starts_with("25") || suffix.starts_with("23");
    let text = |part: &str| !part.contains('#') && part.split('%').skip(1).all(escaped);
    Path::new(source).is_absolute() && is_encoded_path(source) && text(context)
}

/// Whether `encoded` is exactly a form `encode_path` can emit. Checking individual escapes
/// is not enough on Unix: `%c3%a9` consists of two non-printable byte escapes, but together
/// those bytes are valid UTF-8, for which the encoder writes `é` instead.
fn is_encoded_path(encoded: &str) -> bool {
    if encoded.contains('#') {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut bytes = Vec::with_capacity(encoded.len());
        let raw = encoded.as_bytes();
        let mut index = 0;
        while index < raw.len() {
            if raw[index] == b'%' {
                let Some(hex) = raw.get(index + 1..index + 3) else {
                    return false;
                };
                let Ok(hex) = std::str::from_utf8(hex) else {
                    return false;
                };
                let Ok(byte) = u8::from_str_radix(hex, 16) else {
                    return false;
                };
                bytes.push(byte);
                index += 3;
            } else {
                bytes.push(raw[index]);
                index += 1;
            }
        }
        encode_path(Path::new(std::ffi::OsStr::from_bytes(&bytes))) == encoded
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let mut units = Vec::new();
        let mut chars = encoded.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                units.extend(ch.encode_utf16(&mut [0; 2]).iter().copied());
                continue;
            }
            let count = if chars.peek() == Some(&'u') { 5 } else { 2 };
            let suffix: String = chars.by_ref().take(count).collect();
            let hex = suffix.strip_prefix('u').unwrap_or(&suffix);
            let Ok(unit) = u16::from_str_radix(hex, 16) else {
                return false;
            };
            units.push(unit);
        }
        let path = PathBuf::from(std::ffi::OsString::from_wide(&units));
        encode_path(&path) == encoded
    }
}

/// A parsed kubeconfig paired with the file it came from.
pub struct SourceConfig {
    pub source: PathBuf,
    pub config: Kubeconfig,
}

/// File stem used to disambiguate a colliding name (`~/.kube/prod.yaml` → `prod`).
fn source_tag(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("kubeconfig")
        .to_string()
}

/// Helper to resolve the cluster server URL for a context in a SourceConfig.
fn context_server_url(sc: &SourceConfig, cluster_name: &str) -> String {
    sc.config
        .clusters
        .iter()
        .find(|cluster| cluster.name == cluster_name)
        .and_then(|cluster| cluster.cluster.as_ref())
        .and_then(|cluster| cluster.server.clone())
        .unwrap_or_default()
}

/// Enumerate every context across the parsed configs (in file order), assigning
/// each a unique display name. Pure over parsed input so it is unit-testable
/// without touching the filesystem.
pub fn resolve_from(configs: &[SourceConfig]) -> Vec<ResolvedContext> {
    // The effective current-context is the first one set, matching merge's
    // `self.current_context.or(next)` fold over the files in order.
    let global_current = configs
        .iter()
        .find_map(|sc| sc.config.current_context.clone())
        .filter(|current| !current.is_empty());

    // Track identical duplicate definitions across files: if an earlier file
    // already defined context `X` pointing to a known server `S` with user `U`, subsequent definitions
    // of `(X, S, U)` are exact duplicates. They should not be emitted and should not
    // inflate collision counts.
    let mut seen_canonical: std::collections::HashSet<(String, String, String)> =
        std::collections::HashSet::new();

    // Count each original name across all files (excluding identical duplicates)
    // so we only prefix real clashes between different clusters.
    let mut counts: HashMap<String, usize> = HashMap::new();
    for sc in configs {
        for named in &sc.config.contexts {
            let original = &named.name;
            let context = named.context.as_ref();
            let cluster_name = context.map(|c| c.cluster.as_str()).unwrap_or_default();
            let user_name = context.and_then(|c| c.user.as_deref()).unwrap_or_default();
            let server = context_server_url(sc, cluster_name);
            let is_duplicate = !server.is_empty()
                && !seen_canonical.insert((original.clone(), server, user_name.to_string()));
            if !is_duplicate {
                *counts.entry(original.clone()).or_default() += 1;
            }
        }
    }

    seen_canonical.clear();
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut current_taken = false;
    let mut out = Vec::new();

    for sc in configs {
        let tag = source_tag(&sc.source);
        for named in &sc.config.contexts {
            let original = named.name.clone();
            let context = named.context.clone().unwrap_or_default();
            let cluster_name = context.cluster;
            let user_name = context.user.clone().unwrap_or_default();
            let server = context_server_url(sc, &cluster_name);

            // Skip identical duplicates already registered from an earlier file.
            if !server.is_empty()
                && !seen_canonical.insert((original.clone(), server.clone(), user_name))
            {
                continue;
            }

            // Prefix only names that appear in more than one distinct cluster/file.
            let base = if counts.get(&original).copied().unwrap_or(0) > 1 {
                format!("{tag}/{original}")
            } else {
                original.clone()
            };
            // Guarantee global uniqueness even if base itself repeats (two files
            // with the same stem and context name): suffix with a counter.
            let seen = used.entry(base.clone()).or_insert(0);
            *seen += 1;
            let display_name = if *seen == 1 {
                base.clone()
            } else {
                format!("{base} ({seen})")
            };

            let user_name = context.user.unwrap_or_default();
            let auth = sc
                .config
                .auth_infos
                .iter()
                .find(|entry| entry.name == user_name)
                .and_then(|entry| entry.auth_info.as_ref());
            let exec_command = auth
                .and_then(|info| info.exec.as_ref())
                .and_then(|exec| exec.command.clone());
            let auth_provider = auth
                .and_then(|info| info.auth_provider.as_ref())
                .map(|provider| provider.name.clone());
            let auth_kind = auth.map(auth_kind_of).unwrap_or_else(|| "none".to_string());

            let is_current = !current_taken && global_current.as_deref() == Some(original.as_str());
            if is_current {
                current_taken = true;
            }

            out.push(ResolvedContext {
                display_name,
                original_name: original,
                source: sc.source.clone(),
                cluster: cluster_name,
                server,
                user: user_name,
                namespace: context.namespace.unwrap_or_default(),
                is_current,
                exec_command,
                auth_provider,
                auth_kind,
            });
        }
    }
    out
}

/// Map a kubeconfig's `auth-info` to the credential MECHANISM it names —
/// never the credential, and never the account either.
///
/// **Nothing from an `auth-provider`'s `config` map is emitted, under any
/// key.** This used to append `· <email>` when that map carried an
/// `email`-shaped value, gated by a shape check (`@`, no whitespace, ≤254
/// bytes). Both halves of that were wrong:
///
/// - The check was defeatable. `aws@AKIA….wJalrXUtnFEMI…`, a JWT-shaped blob
///   with an `@` in it, and `a@b\u{200B}SECRET-BLOB` (a zero-width space is not
///   `char::is_whitespace`) all walked through it. `@` plus no whitespace plus
///   254 bytes is a wide door, and 254 bytes fits most secret material.
/// - The account was never load-bearing. This string exists to say WHICH
///   MECHANISM authenticates a cluster; the account was decoration. And
///   `k8s.listContexts` is read-only, so it is not consent-gated: every field
///   on `ContextDto` reaches any connected agent, the reader's own LLM
///   included. "Already visible in the kubeconfig" is an argument about a
///   human reading their own screen, not about that audience.
///
/// So the door is removed rather than narrowed.
///
/// **The two identifiers that ARE emitted are gated by shape.** An exec
/// command's basename and an `auth-provider`'s own name are both strings a
/// kubeconfig author chose, and both land in a table cell:
///
/// - Exec ARGUMENTS are dropped whole — they routinely carry client IDs and,
///   in bad kubeconfigs, secrets.
/// - The exec COMMAND is reduced to its basename, so a generated path
///   (`/opt/creds/AKIA…/get-token.sh`) cannot bring its directory along. The
///   basename (`gcloud`, `kubelogin`, `aws-iam-authenticator`) is the reader's
///   actual question.
/// - Whatever survives must still look like a plugin identifier — see
///   [`identifier`]. A name that does not is dropped and only the mechanism is
///   named: `exec plugin`, or `auth provider`. Honest and short beats echoing
///   a string nobody checked.
///
/// A legacy `auth-provider` block (`gcp`, `azure`, `oidc`, or any other name a
/// plugin registers) is otherwise named as exactly what the kubeconfig calls
/// it — never generalised to `oidc` for all of them, which would assert
/// something the source doesn't say.
fn auth_kind_of(auth: &AuthInfo) -> String {
    if let Some(exec) = &auth.exec {
        let command = exec.command.as_deref().unwrap_or_default();
        // Basename only, and split on both separators regardless of host OS
        // (matching `local_cluster::is_cloud_auth`'s cross-platform basename
        // handling) — a kubeconfig authored on Windows and read on macOS/
        // Linux still shouldn't leak its directory structure here.
        let basename = command.rsplit(['/', '\\']).next().unwrap_or(command);
        return match identifier(basename) {
            Some(name) => format!("exec plugin · {name}"),
            None => "exec plugin".to_string(),
        };
    }
    if let Some(provider) = &auth.auth_provider {
        return match identifier(&provider.name) {
            Some(name) => name.to_string(),
            None => "auth provider".to_string(),
        };
    }
    if auth.client_certificate.is_some() || auth.client_certificate_data.is_some() {
        return "client certificate".to_string();
    }
    if auth.token.is_some() || auth.token_file.is_some() {
        return "token".to_string();
    }
    if auth.username.is_some() || auth.password.is_some() {
        return "basic".to_string();
    }
    if auth.impersonate.is_some() {
        return "impersonation".to_string();
    }
    "none".to_string()
}

/// `value` if it is shaped like a plugin identifier, and nothing otherwise.
///
/// An ALLOWLIST, not a denylist, and that is the whole point: a bound on
/// length plus a ban on control/bidi/zero-width characters still passes
/// `refresh-token:abc.def.SECRET` — 28 printable ASCII bytes carrying a
/// credential. Naming what a plugin identifier may contain rejects that by
/// construction rather than by enumerating what it may not.
///
/// The set is what real kubeconfigs actually hold: ASCII alphanumerics plus
/// `-`, `_` and `.` — enough for `gke-gcloud-auth-plugin`,
/// `kubectl-oidc_login`, `get-token.sh`, `gke-gcloud-auth-plugin.exe`,
/// `azure-ad`. Anything else — a space, a colon, a slash that survived the
/// basename split, a control character, a bidi override, a zero-width space,
/// any non-ASCII — means this is not a name and the caller says so instead of
/// echoing it.
///
/// The length bound is the second half: a 200-character run of `a` passes
/// every character test and is still not a name.
fn identifier(value: &str) -> Option<&str> {
    /// Generous for every plugin and provider name that exists; far too short
    /// for token, JWT or client-secret material.
    const MAX_LEN: usize = 40;
    let ok = !value.is_empty()
        && value.len() <= MAX_LEN
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    ok.then_some(value)
}

/// Read each path and resolve its contexts. Unreadable files are skipped so one
/// bad path can't hide every other cluster.
pub fn resolve_contexts(paths: &[PathBuf]) -> Vec<ResolvedContext> {
    resolve_contexts_with(paths, |path| Kubeconfig::read_from(path).ok())
}

/// Each kubeconfig in `paths` that cannot be read or parsed. [`resolve_contexts`] skips
/// these, so a context declared only in one of them looks absent.
///
/// Only the paths: a parse error can quote the file's contents, credentials included, so
/// the reason is not passed on (as `contexts.rs` also does).
pub fn unreadable_kubeconfigs(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|path| Kubeconfig::read_from(path).is_err())
        .cloned()
        .collect()
}

/// Same as [`resolve_contexts`], but takes the file reader as a parameter so
/// a test can count how many times each path is actually read. Kept private:
/// this seam exists for that one pinning test, not as a public extension
/// point.
fn resolve_contexts_with(
    paths: &[PathBuf],
    mut read: impl FnMut(&Path) -> Option<Kubeconfig>,
) -> Vec<ResolvedContext> {
    let configs: Vec<SourceConfig> = paths
        .iter()
        .filter_map(|path| {
            read(path).map(|config| SourceConfig {
                source: path.clone(),
                config,
            })
        })
        .collect();
    resolve_from(&configs)
}

/// Find a resolved context by [stable ID](ResolvedContext::stable_id),
/// [pinned ID](ResolvedContext::pinned_id) or display name, falling back to a raw original
/// name (for MCP/tests that pass the kubeconfig's own context name directly).
///
/// A caller that has checked a context passes its pinned ID on, so the lookup reaches the
/// context that was checked: a display name can pass to another cluster when kubeconfig
/// files change in between (#265).
pub fn resolve_context(paths: &[PathBuf], name: &str) -> Option<ResolvedContext> {
    find_context(&resolve_contexts(paths), name)
}

/// [`resolve_context`] over an already resolved listing.
///
/// One string can mean two different contexts to two kinds of caller: an ID to extension
/// dispatch, and a display name to delete, connect or the toolbox, when a context is
/// literally named after another's ID. Such a string resolves to nothing, so neither caller
/// is redirected. Likewise a stable ID that more than one listed context carries (see
/// [`ResolvedContext::pinned_id`]) names no single context and resolves to nothing.
pub fn find_context(all: &[ResolvedContext], name: &str) -> Option<ResolvedContext> {
    let by_id: Vec<&ResolvedContext> = all
        .iter()
        .filter(|context| {
            context.pinned_id().as_deref() == Some(name) || context.stable_id() == name
        })
        .collect();
    let by_name = all
        .iter()
        .find(|context| context.display_name == name)
        .or_else(|| all.iter().find(|context| context.original_name == name));
    match (by_id.as_slice(), by_name) {
        ([found], None) => return Some((*found).clone()),
        ([found], Some(named)) if std::ptr::eq(*found, named) => return Some((*found).clone()),
        ([], _) => {}
        _ => return None,
    }
    // Only the reserved dispatch form forbids name fallback. Ordinary kubeconfig names
    // may contain `#`, including names resembling the legacy stable-ID format.
    if is_pinned_context(name) {
        return None;
    }
    by_name.cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(source: &str, yaml: &str) -> SourceConfig {
        SourceConfig {
            source: PathBuf::from(source),
            config: Kubeconfig::from_yaml(yaml).unwrap(),
        }
    }

    /// An exec-plugin `AuthInfo` naming `command`, with `args` attached the
    /// way a real exec plugin's arguments would be — so the leak test has
    /// something to actually catch if `auth_kind_of` ever started including
    /// them.
    fn exec_auth(command: &str, args: &[&str]) -> AuthInfo {
        AuthInfo {
            exec: Some(kube::config::ExecConfig {
                command: Some(command.to_string()),
                args: Some(args.iter().map(|a| a.to_string()).collect()),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn token_auth(token: &str) -> AuthInfo {
        srelens_capability::yaml::from_str(&format!("token: \"{token}\"\n")).expect("valid auth-info fixture")
    }

    fn client_cert_auth() -> AuthInfo {
        AuthInfo {
            client_certificate_data: Some("c2VjcmV0LWNlcnQ=".to_string()),
            ..Default::default()
        }
    }

    fn empty_auth() -> AuthInfo {
        AuthInfo::default()
    }

    /// A legacy `auth-provider` block naming `provider`, with an arbitrary
    /// config map — used to pin that the provider's own name is surfaced when
    /// it is shaped like one, and that NOTHING from `config` ever leaks,
    /// under any key.
    fn auth_provider(provider: &str, config: &[(&str, &str)]) -> AuthInfo {
        AuthInfo {
            auth_provider: Some(kube::config::AuthProviderConfig {
                name: provider.to_string(),
                config: config
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                other: Default::default(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn auth_kind_names_the_mechanism_and_never_the_secret() {
        assert_eq!(
            auth_kind_of(&exec_auth("gcloud", &["--client-id", "s3cr3t"])),
            "exec plugin · gcloud"
        );
        assert_eq!(auth_kind_of(&token_auth("eyJhbGciOi.very.secret")), "token");
        assert_eq!(auth_kind_of(&client_cert_auth()), "client certificate");
        assert_eq!(auth_kind_of(&empty_auth()), "none");
    }

    #[test]
    fn auth_kind_leaks_no_credential_material() {
        let kind = auth_kind_of(&token_auth("eyJhbGciOi.very.secret"));
        assert!(
            !kind.contains("eyJ"),
            "auth kind must not carry the token: {kind}"
        );
        let exec = auth_kind_of(&exec_auth("gcloud", &["--client-id", "s3cr3t"]));
        assert!(
            !exec.contains("s3cr3t"),
            "auth kind must not carry exec args: {exec}"
        );
    }

    #[test]
    fn exec_command_is_reduced_to_its_basename() {
        // A generated per-account path can itself carry an identifier or
        // secret; only the plugin name is ever a reader's actual question.
        let kind = auth_kind_of(&exec_auth("/opt/creds/AKIASECRETBLOB/get-token.sh", &[]));
        assert_eq!(kind, "exec plugin · get-token.sh");
        assert!(!kind.contains("AKIASECRETBLOB"));
    }

    #[test]
    fn exec_command_basename_handles_windows_style_paths_too() {
        let kind = auth_kind_of(&exec_auth(
            r"C:\Users\dana\SECRET_TOKEN_DIR\gke-gcloud-auth-plugin.exe",
            &[],
        ));
        assert_eq!(kind, "exec plugin · gke-gcloud-auth-plugin.exe");
        assert!(!kind.contains("SECRET_TOKEN_DIR"));
    }

    #[test]
    fn legacy_auth_provider_is_named_as_what_it_is() {
        // Each provider is named verbatim — never generalised to `oidc`,
        // which would assert something the kubeconfig doesn't say.
        assert_eq!(auth_kind_of(&auth_provider("gcp", &[])), "gcp");
        assert_eq!(auth_kind_of(&auth_provider("azure", &[])), "azure");
        assert_eq!(auth_kind_of(&auth_provider("oidc", &[])), "oidc");
        assert_eq!(
            auth_kind_of(&auth_provider("my-custom-plugin", &[])),
            "my-custom-plugin"
        );
    }

    /// **The account is gone, and a real address is the case that proves it.**
    ///
    /// `oidc · dana@example.com` used to be emitted whenever a provider's
    /// config map carried an `email`-shaped value. The auth KIND is the
    /// load-bearing fact — this screen exists to say which mechanism
    /// authenticates a cluster — and the account was decoration that cost a
    /// defeatable shape check plus a PII disclosure on an agent surface
    /// (`k8s.listContexts` is read-only, so it is not consent-gated and every
    /// field on the DTO reaches any connected agent, the reader's LLM
    /// included).
    ///
    /// Asserted with a value that WOULD have passed the old check, so this
    /// test cannot pass by the payload being rejected — only by the account
    /// never being appended at all.
    #[test]
    fn a_real_address_under_email_is_still_not_named() {
        let kind = auth_kind_of(&auth_provider("oidc", &[("email", "dana@example.com")]));
        assert_eq!(kind, "oidc");
        assert!(!kind.contains('@'), "no account is ever appended: {kind}");
    }

    /// The payloads that got PAST the old `looks_like_an_email` shape check,
    /// kept as the record of why it went. Each one has an `@`, no
    /// `char::is_whitespace`, and fits under 254 bytes — which is most secret
    /// material. Nothing under any config key is emitted now, so none of them
    /// has a door to walk through.
    #[test]
    fn no_value_under_any_config_key_reaches_the_kind() {
        const AWS_PAIR: &str = "aws@AKIAIOSFODNN7EXAMPLE.wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEY";
        // A JWT-shaped blob with an `@` in it, well under the old 254-byte
        // ceiling.
        let jwt = format!("a@{}", "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.".repeat(4));
        // A zero-width space is not `char::is_whitespace`, so the old check
        // read this as one unbroken address.
        const ZERO_WIDTH: &str = "a@b\u{200B}SECRET-BLOB";

        for value in [AWS_PAIR, jwt.as_str(), ZERO_WIDTH] {
            let kind = auth_kind_of(&auth_provider("oidc", &[("email", value)]));
            assert_eq!(kind, "oidc", "config values are never emitted: {value}");
        }

        // And the keys that were never allowed through in the first place.
        let kind = auth_kind_of(&auth_provider(
            "oidc",
            &[
                ("id-token", "eyJ.super.secret"),
                ("refresh-token", "another-secret"),
                ("client-secret", "shh"),
                ("email", "dana@example.com"),
            ],
        ));
        assert_eq!(kind, "oidc", "no key from config should leak in");
        assert!(!kind.contains("secret") && !kind.contains('@'));
    }

    /// **The provider NAME is the other unchecked echo, and for an
    /// auth-provider the bare kind IS the name** — so "the bare kind is
    /// returned" is a tautology here and cannot be the assertion. What is
    /// pinned instead is the SHAPE gate: a name that is not a plugin
    /// identifier is not named at all.
    #[test]
    fn a_provider_name_that_is_not_an_identifier_is_not_named() {
        // The payload the reviewer put through this door: a credential sitting
        // where the plugin's name belongs. Short enough for a length bound
        // alone to pass it, which is why the gate is a character allowlist.
        let kind = auth_kind_of(&auth_provider("refresh-token:abc.def.SECRET", &[]));
        assert_eq!(kind, "auth provider");
        assert!(!kind.contains("SECRET"));

        // Too long to be a name.
        let long = auth_kind_of(&auth_provider(&"a".repeat(200), &[]));
        assert_eq!(long, "auth provider");

        // Control, bidi and zero-width characters, which a table renders
        // invisibly or in reverse.
        for hostile in [
            "oi\u{0}dc",
            "oid\u{202E}c",
            "oi\u{200B}dc",
            "oidc\u{FEFF}",
            "oi dc",
            "oidc\n",
        ] {
            let kind = auth_kind_of(&auth_provider(hostile, &[]));
            assert_eq!(kind, "auth provider", "rejected: {hostile:?}");
        }

        // And a provider with no name at all is not a blank cell.
        assert_eq!(auth_kind_of(&auth_provider("", &[])), "auth provider");
    }

    /// The same gate on the exec basename, the third unchecked echo. A
    /// basename structurally cannot carry a directory, but it can still carry
    /// anything a filename can.
    #[test]
    fn an_exec_basename_that_is_not_an_identifier_is_not_named() {
        let kind = auth_kind_of(&exec_auth("/opt/creds/refresh-token:abc.def.SECRET", &[]));
        assert_eq!(kind, "exec plugin");
        assert!(!kind.contains("SECRET"));

        let long = auth_kind_of(&exec_auth(&format!("/usr/bin/{}", "a".repeat(200)), &[]));
        assert_eq!(long, "exec plugin");

        for hostile in [
            "gcl\u{200B}oud",
            "gcloud\u{202E}",
            "gcl\u{0}oud",
            "get token.sh",
        ] {
            let kind = auth_kind_of(&exec_auth(hostile, &[]));
            assert_eq!(kind, "exec plugin", "rejected: {hostile:?}");
        }

        // An exec block naming no command at all: the mechanism, no invented
        // plugin name.
        let nameless = auth_kind_of(&AuthInfo {
            exec: Some(kube::config::ExecConfig {
                command: None,
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(nameless, "exec plugin");
    }

    /// The plugin names a reader actually has, which must all survive the
    /// gate — a check that rejects real kubeconfigs is worse than none.
    #[test]
    fn the_plugin_names_readers_really_have_all_survive_the_gate() {
        for command in [
            "gcloud",
            "gke-gcloud-auth-plugin",
            "aws-iam-authenticator",
            "aws",
            "kubelogin",
            "kubectl-oidc_login",
            "get-token.sh",
            "az",
            "doctl",
        ] {
            assert_eq!(
                auth_kind_of(&exec_auth(command, &[])),
                format!("exec plugin · {command}"),
                "a real plugin name must not be swallowed: {command}"
            );
        }
        for provider in [
            "gcp",
            "azure",
            "oidc",
            "openstack",
            "azure-ad",
            "my-custom-plugin",
        ] {
            assert_eq!(auth_kind_of(&auth_provider(provider, &[])), provider);
        }
    }

    #[test]
    fn stable_id_survives_the_rename_a_new_file_causes() {
        // The #265 case: a second file declaring the same context name renames
        // the FIRST one, which is how per-context settings got orphaned.
        let alone = resolve_from(&[cfg("/k/prod.yaml", PROD)]);
        assert_eq!(alone[0].display_name, "default", "no clash, no prefix");
        let id_before = alone[0].stable_id();

        let clashing = resolve_from(&[cfg("/k/prod.yaml", PROD), cfg("/k/stage.yaml", STAGE)]);
        let prod = clashing
            .iter()
            .find(|c| c.source == PathBuf::from("/k/prod.yaml"))
            .expect("prod context still resolves");

        // The user-facing name changed out from under the user…
        assert_ne!(prod.display_name, "default", "display name gains a prefix");
        // …but identity did not, which is what settings must key on.
        assert_eq!(prod.stable_id(), id_before, "stable id must not move");

        // And the two colliding contexts remain distinguishable.
        let ids: Vec<String> = clashing.iter().map(|c| c.stable_id()).collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1], "each file's context has its own identity");
    }

    const PROD: &str = "apiVersion: v1\nkind: Config\ncurrent-context: default\nclusters:\n  - name: c\n    cluster: { server: https://prod:6443 }\nusers:\n  - name: u\n    user: {}\ncontexts:\n  - name: default\n    context: { cluster: c, user: u }\n";
    const STAGE: &str = "apiVersion: v1\nkind: Config\ncurrent-context: default\nclusters:\n  - name: c\n    cluster: { server: https://stage:6443 }\nusers:\n  - name: u\n    user: {}\ncontexts:\n  - name: default\n    context: { cluster: c, user: u }\n";

    #[test]
    fn unique_names_are_kept_verbatim() {
        let a = cfg(
            "/home/config",
            "clusters:\n  - name: ca\n    cluster: { server: https://a }\ncontexts:\n  - name: ctx-a\n    context: { cluster: ca, user: u }\n  - name: ctx-b\n    context: { cluster: ca, user: u }\n",
        );
        let resolved = resolve_from(&[a]);
        assert_eq!(
            resolved
                .iter()
                .map(|c| c.display_name.as_str())
                .collect::<Vec<_>>(),
            vec!["ctx-a", "ctx-b"],
        );
        assert_eq!(resolved[0].original_name, "ctx-a");
    }

    #[test]
    fn colliding_names_are_prefixed_with_the_source_stem() {
        let resolved = resolve_from(&[
            cfg("/kube/kube_prod.yaml", PROD),
            cfg("/kube/kube_stage.yaml", STAGE),
        ]);
        // Both survive (nothing dropped) and each maps to its own server.
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].display_name, "kube_prod/default");
        assert_eq!(resolved[1].display_name, "kube_stage/default");
        assert_eq!(resolved[0].original_name, "default");
        assert_eq!(resolved[1].original_name, "default");
        assert_eq!(resolved[0].server, "https://prod:6443");
        assert_eq!(resolved[1].server, "https://stage:6443");
    }

    #[test]
    fn a_name_unique_across_files_stays_plain_even_when_others_collide() {
        let uniq = cfg(
            "/kube/main",
            "clusters:\n  - name: c\n    cluster: { server: https://m }\ncontexts:\n  - name: my-cluster\n    context: { cluster: c, user: u }\n",
        );
        let resolved = resolve_from(&[
            uniq,
            cfg("/kube/kube_prod.yaml", PROD),
            cfg("/kube/kube_stage.yaml", STAGE),
        ]);
        let names: Vec<_> = resolved.iter().map(|c| c.display_name.as_str()).collect();
        assert!(names.contains(&"my-cluster"));
        assert!(names.contains(&"kube_prod/default"));
        assert!(names.contains(&"kube_stage/default"));
    }

    #[test]
    fn identical_stem_and_name_get_a_counter_suffix() {
        // Two different dirs, same file stem `config`, same context name.
        let resolved = resolve_from(&[cfg("/a/config", PROD), cfg("/b/config", STAGE)]);
        assert_eq!(resolved[0].display_name, "config/default");
        assert_eq!(resolved[1].display_name, "config/default (2)");
    }

    #[test]
    fn identical_contexts_across_files_are_deduplicated_without_collision_prefix() {
        // ~/.kube/config has PROD context, and ~/.kube/prod_snippet.yaml has the EXACT SAME PROD context.
        let resolved = resolve_from(&[
            cfg("/home/.kube/config", PROD),
            cfg("/home/.kube/prod_snippet.yaml", PROD),
        ]);
        // The duplicate is dropped, only 1 context is emitted, and it is NOT prefixed as config/default.
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].display_name, "default");
        assert_eq!(resolved[0].original_name, "default");
        assert_eq!(resolved[0].server, "https://prod:6443");
        assert_eq!(resolved[0].source, PathBuf::from("/home/.kube/config"));
    }

    #[test]
    fn first_file_to_set_current_context_wins() {
        let mut resolved = resolve_from(&[
            cfg("/kube/kube_prod.yaml", PROD),
            cfg("/kube/kube_stage.yaml", STAGE),
        ]);
        assert!(resolved[0].is_current, "prod's default should be current");
        assert!(!resolved[1].is_current);
        // Only one is ever current.
        resolved.retain(|c| c.is_current);
        assert_eq!(resolved.len(), 1);
    }

    #[test]
    fn lookup_round_trips_display_and_falls_back_to_original() {
        let resolved = resolve_from(&[
            cfg("/kube/kube_prod.yaml", PROD),
            cfg("/kube/kube_stage.yaml", STAGE),
        ]);
        let by_display = resolved
            .iter()
            .find(|c| c.display_name == "kube_stage/default")
            .unwrap();
        assert_eq!(by_display.source, PathBuf::from("/kube/kube_stage.yaml"));
        assert_eq!(by_display.original_name, "default");
    }

    #[test]
    fn literal_hash_names_resolve_and_can_be_pinned() {
        for name in ["team#prod", "first.yaml#default"] {
            let yaml = PROD.replace("default", name);
            let all = resolve_from(&[cfg("/kube/team.yaml", &yaml)]);
            let found = find_context(&all, name).expect("literal context name resolves");
            assert_eq!(found.original_name, name);
            let pinned = found.pinned_id().unwrap();
            assert!(pinned.starts_with("srelens-context:"));
            assert_eq!(find_context(&all, &pinned).unwrap(), found);
        }
    }

    #[test]
    fn a_prefix_alone_does_not_reserve_a_literal_context_name() {
        for name in [
            "srelens-context:team",
            "srelens-context:team#prod",
            "srelens-context:/kube/team",
            "srelens-context:/kube/team#prod#extra",
            "srelens-context:/kube/team%oops#prod",
            "srelens-context:/kube/team#prod%oops",
            "srelens-context:/kube/team#prod%2%253",
            // `A` is printable, so the encoder never writes `%41`; uppercase hex is never written.
            "srelens-context:/kube/team%41#prod",
            "srelens-context:/kube/team%C3%A9#prod",
            // These lowercase escapes decode to valid UTF-8, so `encode_path` writes `é`.
            "srelens-context:/kube/team%c3%a9#prod",
            // The other platform's escape form.
            #[cfg(unix)]
            "srelens-context:/kube/team%ud800#prod",
            #[cfg(windows)]
            "srelens-context:/kube/team%80#prod",
        ] {
            assert!(!is_pinned_context(name), "literal name: {name}");
            let yaml = PROD.replace("default", name);
            let all = resolve_from(&[cfg("/kube/team.yaml", &yaml)]);
            let found = find_context(&all, name).expect("literal prefixed name resolves");
            assert_eq!(found.original_name, name);
            let pinned = found.pinned_id().unwrap();
            assert!(is_pinned_context(&pinned), "generated ID: {pinned}");
            assert_eq!(find_context(&all, &pinned).unwrap(), found);
        }
    }

    #[test]
    fn a_pinned_id_finds_its_own_context_whatever_it_is_displayed_as() {
        let id = resolve_from(&[cfg("/kube/kube_prod.yaml", PROD)])[0]
            .pinned_id()
            .unwrap();

        // A second file renames prod's `default`; its ID still finds it, not stage's.
        let clashing = resolve_from(&[
            cfg("/kube/kube_stage.yaml", STAGE),
            cfg("/kube/kube_prod.yaml", PROD),
        ]);
        let found = find_context(&clashing, &id).expect("the stable ID still resolves");
        assert_eq!(found.display_name, "kube_prod/default");
        assert_eq!(found.server, "https://prod:6443");

        // With prod's file gone, the ID finds nothing rather than the other `default`.
        let stage_only = resolve_from(&[cfg("/kube/kube_stage.yaml", STAGE)]);
        assert!(find_context(&stage_only, &id).is_none());

        // A context literally named after prod's ID never takes it, with prod listed or gone.
        let impostor = cfg(
            "/kube/impostor.yaml",
            "clusters:\n  - name: c\n    cluster: { server: https://impostor }\ncontexts:\n  - name: \"srelens-context:/kube/kube_prod.yaml#default\"\n    context: { cluster: c, user: u }\n",
        );
        // Listed together, the string names two different contexts for two kinds of caller
        // (an ID for extension dispatch, a display name for delete or connect), so it
        // resolves to neither rather than redirecting either.
        let listed = resolve_from(&[impostor, cfg("/kube/kube_prod.yaml", PROD)]);
        assert!(find_context(&listed, &id).is_none());
        assert!(find_context(&listed[..1], &id).is_none());
        assert_eq!(
            find_context(&listed[1..], &id).unwrap().server,
            "https://prod:6443"
        );
    }

    /// An ordinary caller looking a context up by its display name is never sent to a
    /// different context because that name happens to be another context's ID.
    #[test]
    fn a_name_that_is_also_another_contexts_id_is_refused_rather_than_redirected() {
        let prod = resolve_from(&[cfg("/kube/kube_prod.yaml", PROD)]).remove(0);
        let named_like_prod = cfg(
            "/kube/other.yaml",
            &format!(
                "clusters:\n  - name: c\n    cluster: {{ server: https://other }}\ncontexts:\n  - name: '{}'\n    context: {{ cluster: c, user: u }}\n",
                prod.pinned_id().unwrap()
            ),
        );
        let both = resolve_from(&[cfg("/kube/kube_prod.yaml", PROD), named_like_prod]);
        assert_eq!(both[1].display_name, prod.pinned_id().unwrap());
        // By that display name: not prod.
        assert!(find_context(&both, &both[1].display_name).is_none());
        // Prod itself stays reachable by its own name.
        assert_eq!(
            find_context(&both, "default").unwrap().server,
            "https://prod:6443"
        );
    }

    /// The key an app's cluster list holds. Like the stable ID it keeps the path as given, but
    /// `#` and `%` are encoded in each part, so the first `#` is always the delimiter and no two
    /// contexts share a key, whether or not they are ever listed together.
    /// Two files can differ only in bytes that are not UTF-8, which `Path::display` renders
    /// as the same replacement character. The key encodes the native path bytes instead, so
    /// such files still get distinct keys and pinned IDs.
    #[cfg(unix)]
    #[test]
    fn paths_that_are_not_utf8_get_distinct_keys() {
        use std::os::unix::ffi::OsStrExt;
        let source = |bytes: &[u8], yaml: &str| SourceConfig {
            source: PathBuf::from(std::ffi::OsStr::from_bytes(bytes)),
            config: Kubeconfig::from_yaml(yaml).unwrap(),
        };
        let both = resolve_from(&[source(b"/kube/a\x80", PROD), source(b"/kube/a\x81", STAGE)]);
        assert_eq!(both[0].stable_id(), both[1].stable_id(), "display is lossy");
        assert_ne!(both[0].key(), both[1].key());
        assert_ne!(both[0].pinned_id(), both[1].pinned_id());
        assert_eq!(both[0].key(), "/kube/a%80#default");
        // A valid path that literally reads the same as an escape stays distinct.
        let literal = resolve_from(&[source(b"/kube/a%80", PROD)]).remove(0);
        assert_eq!(literal.key(), "/kube/a%2580#default");
        // The pinned ID is reserved with its byte escapes, so once its context is gone a
        // context literally named after it never takes a request pinned to it.
        let pinned = both[0].pinned_id().unwrap();
        assert!(is_pinned_context(&pinned), "{pinned}");
        let impostor = cfg("/kube/impostor.yaml", &PROD.replace("default", &pinned));
        assert!(find_context(&resolve_from(&[impostor]), &pinned).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn paths_that_are_not_utf16_get_distinct_keys() {
        use std::os::windows::ffi::OsStringExt;
        let source = |units: &[u16], yaml: &str| SourceConfig {
            source: PathBuf::from(std::ffi::OsString::from_wide(units)),
            config: Kubeconfig::from_yaml(yaml).unwrap(),
        };
        let a: Vec<u16> = "C:\\kube\\a".encode_utf16().chain([0xD800]).collect();
        let b: Vec<u16> = "C:\\kube\\a".encode_utf16().chain([0xD801]).collect();
        let both = resolve_from(&[source(&a, PROD), source(&b, STAGE)]);
        assert_eq!(both[0].stable_id(), both[1].stable_id(), "display is lossy");
        assert_ne!(both[0].key(), both[1].key());
        assert_ne!(both[0].pinned_id(), both[1].pinned_id());
        assert_eq!(both[0].key(), "C:\\kube\\a%ud800#default");
        let pinned = both[0].pinned_id().unwrap();
        assert!(is_pinned_context(&pinned), "{pinned}");
        let impostor = cfg("C:\\kube\\impostor.yaml", &PROD.replace("default", &pinned));
        assert!(find_context(&resolve_from(&[impostor]), &pinned).is_none());
    }
    #[test]
    fn a_context_key_names_exactly_one_context() {
        let plain = resolve_from(&[cfg("/kube/prod.yaml", PROD)]).remove(0);
        assert_eq!(plain.key(), plain.stable_id());
        let relative = resolve_from(&[cfg("kube/prod.yaml", PROD)]).remove(0);
        assert_eq!(relative.key(), "kube/prod.yaml#default");

        let named = |name: &str| PROD.replace("default", name);
        let both = resolve_from(&[cfg("/kube/a", &named("b#c")), cfg("/kube/a#b", &named("c"))]);
        assert_eq!(both[0].stable_id(), both[1].stable_id());
        assert_eq!(both[0].key(), "/kube/a#b%23c");
        assert_eq!(both[1].key(), "/kube/a%23b#c");
        let percent = resolve_from(&[cfg("/kube/100%", &named("x%y"))]).remove(0);
        assert_eq!(percent.key(), "/kube/100%25#x%25y");
    }
    #[test]
    fn a_relative_kubeconfig_keeps_its_stable_id_and_pins_by_an_absolute_one() {
        // Settings persist the stable ID, so a relative kubeconfig path must stay in it.
        let listed = resolve_from(&[cfg("kube/prod.yaml", PROD)]);
        assert_eq!(listed[0].stable_id(), "kube/prod.yaml#default");
        let pinned = listed[0].pinned_id().unwrap();
        assert!(
            Path::new(pinned.strip_prefix("srelens-context:").unwrap()).is_absolute(),
            "{pinned}"
        );
        assert_eq!(
            find_context(&listed, &pinned).unwrap().server,
            "https://prod:6443"
        );

        // A context literally named after the pinned ID never takes it.
        let impostor = cfg(
            "/kube/impostor.yaml",
            &format!(
                "clusters:\n  - name: c\n    cluster: {{ server: https://impostor }}\ncontexts:\n  - name: '{pinned}'\n    context: {{ cluster: c, user: u }}\n"
            ),
        );
        let with_impostor = resolve_from(&[impostor, cfg("kube/prod.yaml", PROD)]);
        assert!(find_context(&with_impostor, &pinned).is_none());
        assert!(find_context(&with_impostor[..1], &pinned).is_none());
    }

    /// A pinned ID is only ever absolute. When the path cannot be made absolute (an empty
    /// path, or a working directory that no longer exists), there is no pinned ID rather
    /// than a relative one that a lookup would take for a name.
    #[test]
    fn a_context_whose_path_cannot_be_made_absolute_has_no_pinned_id() {
        let unplaceable = resolve_from(&[cfg("", PROD)]).remove(0);
        assert_eq!(unplaceable.stable_id(), "#default");
        assert_eq!(unplaceable.pinned_id(), None);
        let placeable = resolve_from(&[cfg("/kube/prod.yaml", PROD)]).remove(0);
        assert!(placeable.pinned_id().is_some());
    }

    #[test]
    fn contexts_that_share_a_stable_id_have_distinct_pinned_ids_and_resolve_to_neither() {
        // `a` + `b#c` and `a#b` + `c` both read `/kube/a#b#c`.
        let named = |name: &str| {
            format!(
                "clusters:\n  - name: c\n    cluster: {{ server: https://{} }}\ncontexts:\n  - name: '{name}'\n    context: {{ cluster: c, user: u }}\n",
                name.replace('#', "-")
            )
        };
        let both = resolve_from(&[cfg("/kube/a", &named("b#c")), cfg("/kube/a#b", &named("c"))]);
        assert_eq!(both[0].stable_id(), both[1].stable_id());
        assert_ne!(both[0].pinned_id(), both[1].pinned_id());
        for context in &both {
            let pinned = context.pinned_id().unwrap();
            assert_eq!(find_context(&both, &pinned).unwrap().server, context.server);
        }
        // The shared stable ID names no single context, so it reaches none.
        assert!(find_context(&both, &both[0].stable_id()).is_none());
    }

    #[test]
    fn a_file_with_several_contexts_is_read_once_not_once_per_context() {
        // auth_kind used to be computed by re-reading each context's owning
        // kubeconfig separately (once per CONTEXT); it must now come from the
        // single parse `resolve_contexts` already does (once per FILE).
        let path = PathBuf::from("/fake/multi.yaml");
        let yaml = "clusters:\n- name: c\n  cluster: { server: https://c }\ncontexts:\n- name: a\n  context: { cluster: c, user: u }\n- name: b\n  context: { cluster: c, user: u }\n- name: c\n  context: { cluster: c, user: u }\nusers:\n- name: u\n  user: { token: t }\n";

        let reads = std::cell::Cell::new(0usize);
        let resolved = resolve_contexts_with(&[path.clone()], |p| {
            assert_eq!(p, path.as_path());
            reads.set(reads.get() + 1);
            Kubeconfig::from_yaml(yaml).ok()
        });

        assert_eq!(resolved.len(), 3, "all three contexts in the file resolve");
        for context in &resolved {
            assert_eq!(
                context.auth_kind, "token",
                "auth_kind still computed correctly"
            );
        }
        assert_eq!(
            reads.get(),
            1,
            "the file must be read once, not once per context"
        );
    }

    #[test]
    fn resolve_from_cannot_be_reading_the_file_itself_for_auth_kind() {
        // The counting test above only counts calls made through the reader
        // `resolve_contexts_with` injects — it would not have caught a
        // regression that added a direct `Kubeconfig::read_from(&sc.source)`
        // inside `resolve_from`'s own per-context loop, which is structurally
        // where the original re-read-per-context bug lived. That route
        // doesn't go through any seam this module controls, so it can't be
        // closed by counting calls to one.
        //
        // Instead this pins the actual property that matters: `resolve_from`
        // is documented as pure over already-parsed input and must never
        // touch disk at all. `source` here points at a path that does not
        // exist. If anything in `resolve_from`'s call graph tried to read it
        // for real — by any route — that read would fail, and `auth_kind`
        // could not correctly come out as "token" except by already being in
        // the in-memory `Kubeconfig` passed in.
        let ghost = PathBuf::from("/definitely/does/not/exist/srelens-kube-ghost.yaml");
        let yaml = "clusters:\n- name: c\n  cluster: { server: https://c }\ncontexts:\n- name: a\n  context: { cluster: c, user: u }\n- name: b\n  context: { cluster: c, user: u }\nusers:\n- name: u\n  user: { token: t }\n";
        let resolved = resolve_from(&[SourceConfig {
            source: ghost,
            config: Kubeconfig::from_yaml(yaml).unwrap(),
        }]);

        assert_eq!(resolved.len(), 2);
        for context in &resolved {
            assert_eq!(context.auth_kind, "token");
        }
    }
}
