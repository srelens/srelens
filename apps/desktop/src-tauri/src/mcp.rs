//! In-app MCP HTTP server lifecycle and `srelens` CLI install, driven from the
//! Settings → MCP section. The HTTP server shares the app's authenticated
//! client cache, so an MCP client can drive the same clusters the GUI sees.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use srelens_kube::client_cache::ClientCache;
use tauri::{Manager, State};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::capabilities::build_registry_with;

struct Running {
    addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    handle: JoinHandle<()>,
    /// The session registry belonging to this exact listener generation.
    /// Keeping it on `Running` makes the liveness check and snapshot atomic
    /// with respect to stop/restart/token-rotation transitions.
    sessions: srelens_mcp::http::HttpSessionRegistry,
    // The Settings token: what an external MCP client presents. The
    // assistant's own CLIs present a per-turn token instead (#393, see
    // `McpHttpManager::mint_turn_token`).
    token: srelens_mcp::auth::Token,
}

/// One point-in-time view of the in-app HTTP server and the sessions owned by
/// that exact listener generation. Keeping liveness, address, and sessions in
/// one value prevents Settings from combining an old `running` read with a
/// newer (empty) session list after another window stops the server.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpHttpSnapshot {
    pub running: bool,
    pub url: Option<String>,
    pub clients: Vec<srelens_mcp::http::ConnectedHttpClient>,
}

impl McpHttpSnapshot {
    fn stopped() -> Self {
        Self {
            running: false,
            url: None,
            clients: Vec::new(),
        }
    }
}

/// Tauri-managed state owning the running MCP HTTP server (if any).
pub struct McpHttpManager {
    cache: Arc<ClientCache>,
    running: Mutex<Option<Running>>,
    /// Serializes whole lifecycle transitions. `running` is a std mutex that
    /// cannot be held across an await, so on its own it only makes each
    /// individual read/write atomic — not the stop-then-rebind sequence around
    /// them. Two overlapping transitions (the Settings toggle and a token
    /// rotate are separate controls) could therefore both pass teardown and
    /// then both bind the same port, or the later one could overwrite a live
    /// `Running` and orphan a task still holding the listener.
    lifecycle: tokio::sync::Mutex<()>,
    /// The per-chat tokens every server this manager builds accepts (#393):
    /// one set for the process, so a token `chat_send` mints is recognised by
    /// the HTTP server whatever restarts it has had, and by nothing else.
    caller_tokens: srelens_mcp::auth::CallerTokens,
}

impl McpHttpManager {
    pub fn new(cache: Arc<ClientCache>) -> Self {
        Self {
            cache,
            running: Mutex::new(None),
            lifecycle: tokio::sync::Mutex::new(()),
            caller_tokens: srelens_mcp::auth::CallerTokens::new(),
        }
    }

    /// For tests to mint against the same set the server is built over;
    /// production code mints through [`mint_turn_token`](Self::mint_turn_token).
    #[cfg(test)]
    pub fn caller_tokens(&self) -> &srelens_mcp::auth::CallerTokens {
        &self.caller_tokens
    }

    /// A bearer token for one chat turn (#393): accepted by the running
    /// server as that chat's, and revoked when the guard is dropped. The
    /// Settings token is never handed to a CLI — it authenticates a client
    /// without saying which one.
    ///
    /// Under the lifecycle lock (PR #802 review): a revoke or rotate clears
    /// the turn tokens while holding it, so a mint that checked the server
    /// before the clear and inserted after it would outlive the revocation.
    pub async fn mint_turn_token(&self, session: &str) -> Result<srelens_mcp::auth::CallerTokenGuard, String> {
        let _lifecycle = self.lifecycle().await;
        self.session_token()
            .ok_or("Start the MCP server in Settings → MCP before using the assistant.")?;
        Ok(self.caller_tokens.mint(session))
    }

    /// Take the lifecycle lock for the duration of a start/stop/rotate. The
    /// resulting guard is threaded into [`stop_running`] and [`start_server`]
    /// as a witness, so neither can be called without it being held.
    async fn lifecycle(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.lifecycle.lock().await
    }

    /// The Settings bearer token the running loopback MCP server accepts, as
    /// hex, or `None` if no server is running. It grants only the loopback MCP
    /// surface, never cluster credentials. The assistant does not hand it to
    /// its CLIs any more — see [`mint_turn_token`](Self::mint_turn_token).
    pub fn session_token(&self) -> Option<String> {
        let running = self.running.lock().unwrap();
        running
            .as_ref()
            .filter(|r| !r.handle.is_finished())
            .map(|r| r.token.as_str().to_string())
    }

    /// The running loopback MCP server's URL (already including the `/mcp`
    /// path, per `url_for`), or `None` if it isn't running. The assistant's
    /// `chat_send` passes this straight into the agent's MCP config.
    pub fn status_url(&self) -> Option<String> {
        let running = self.running.lock().unwrap();
        running
            .as_ref()
            .filter(|r| !r.handle.is_finished())
            .map(|r| url_for(r.addr))
    }

    /// Atomically identify the current listener generation and snapshot its
    /// active sessions. The registry's public shape contains bounded
    /// `clientInfo` and server timestamps, never session credentials, headers,
    /// tokens or peer addresses. A second liveness check prevents a task that
    /// finishes while its registry is read from being reported as running.
    pub fn http_snapshot(&self) -> McpHttpSnapshot {
        let running = self.running.lock().unwrap();
        let Some(server) = running
            .as_ref()
            .filter(|server| !server.handle.is_finished())
        else {
            return McpHttpSnapshot::stopped();
        };

        let clients = server.sessions.connected_clients();
        if server.handle.is_finished() {
            return McpHttpSnapshot::stopped();
        }

        McpHttpSnapshot {
            running: true,
            url: Some(url_for(server.addr)),
            clients,
        }
    }

    /// Build an `McpServer` wired with the same registry, consent policy, audit,
    /// prompts, and resources the HTTP transport uses. Both the loopback HTTP
    /// server (for the CLI agents) and the in-process native agent build their
    /// server this way, so all agents get identical tools, the same
    /// destructive-tool confirm dialog, and the same audit log — the native
    /// agent just calls `handle_request` directly instead of over the wire.
    pub fn build_server<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        pending: &Arc<crate::mcp_confirm::Pending>,
        audit_path: &std::path::Path,
        prompts_dir: &std::path::Path,
    ) -> srelens_mcp::McpServer {
        // ONE sink per process, and it is the one the UI bridge writes to.
        //
        // `JsonlAuditLog` serializes rotate-then-append behind a `Mutex` it
        // OWNS, so two instances over one path do not coordinate at all. Near
        // the 5 MB cap that is a real race: one can be holding an open handle
        // while the other renames `audit.jsonl` to `audit.jsonl.1`, and the
        // line written through the stale handle lands in a file the next
        // rotation replaces. Building a second sink here also meant the UI's
        // records and MCP's were written by two locks that had never heard of
        // each other.
        //
        // `AppAudit` (`bridge.rs`) is managed in `setup`, before any server is
        // built, so in the app this always resolves. The fallback is for a
        // host that manages none — a test harness — where a private sink is
        // better than a silently dropped trail. A separate PROCESS (headless
        // `--mcp-http` / `--mcp-stdio`) still has its own sink over the same
        // path; that needs inter-process locking and is not this issue.
        let audit: Arc<dyn srelens_capability::audit::AuditSink> =
            match app.try_state::<crate::bridge::AppAudit>() {
                Some(managed) => managed.0.clone(),
                None => Arc::new(srelens_mcp::audit::JsonlAuditLog::new(
                    audit_path.to_path_buf(),
                    5 * 1024 * 1024,
                )),
            };
        // Apps' secrets (#543) in the same vault-backed store the UI's
        // registry uses, so an agent sees the same state and a removal made
        // here deletes the app's secrets too. Installed apps' tools (#574) are
        // the ones every registry over this inventory shares, so an app the
        // GUI installs reaches the agent with `tools/list_changed`.
        let (registry, streams) = match app.try_state::<crate::ExtensionSecrets>() {
            Some(secrets) => crate::registry_and_app_streams_for(
                self.cache.clone(),
                crate::capabilities::default_kubeconfig_paths(),
                crate::capabilities::default_settings_path(),
                secrets.0.clone(),
            ),
            None => (build_registry_with(self.cache.clone()), None),
        };
        let registry = Arc::new(registry);
        let prompt = Arc::new(crate::mcp_confirm::PromptUser::new(
            app.clone(),
            pending.clone(),
            std::time::Duration::from_secs(60),
        ));
        let server = srelens_mcp::McpServer::new(registry.clone());
        let server = match streams {
            Some(streams) => {
                let tools = streams.app_tools();
                // An app's sidecar calls back through this registry, and a write it
                // asks for is put to the person through the same prompt an agent's
                // gated call is (#573, #552), naming the app.
                tools.serve_sidecars(srelens_registry::SidecarHost {
                    registry,
                    consent: prompt.clone(),
                    audit: audit.clone(),
                    pods: Arc::new(srelens_registry::PodTunnels::new(&streams, audit.clone())),
                });
                server.with_app_tools(tools)
            }
            None => server,
        };
        server
            .with_policy(prompt)
            // #968: the AI Assistant switches, read from the settings file per call.
            .with_assistant(std::sync::Arc::new(srelens_registry::assistant::SettingsAssistant::new(
                crate::capabilities::default_settings_path(),
                self.cache.clone(),
            )))
            .with_caller_tokens(self.caller_tokens.clone())
            .with_audit(audit)
            .with_prompts(srelens_mcp::prompts::PromptLibrary::new(Some(prompts_dir.to_path_buf())))
            .with_kind_resolver(srelens_registry::kind_resolver())
            .with_watcher(std::sync::Arc::new(crate::mcp_watch::CacheWatcher::new(self.cache.clone())))
    }
}

/// Proof that the caller holds `McpHttpManager::lifecycle`. Only exists to make
/// "you must hold the lock" a compile-time requirement rather than a comment.
type Lifecycle<'a> = tokio::sync::MutexGuard<'a, ()>;

/// Stop whatever server is currently registered, if any, and wait for its
/// task to actually finish before returning. Signals graceful shutdown first
/// (axum's graceful shutdown waits on in-flight keep-alive connections, which
/// an idle MCP client may be holding open) and only falls back to `abort()`
/// if that doesn't finish promptly — aborting alone does not synchronously
/// drop the task's future, so the old listener fd can still be open when the
/// caller immediately tries to rebind the same port.
async fn stop_running(
    manager: &McpHttpManager,
    pending: &crate::mcp_confirm::Pending,
    _lifecycle: &Lifecycle<'_>,
) {
    // Release every in-flight confirm as denied first, so a call blocked on a
    // dialog fails fast instead of hanging until its timeout once the
    // transport it belongs to is gone.
    pending.deny_all();
    let running = manager.running.lock().unwrap().take();
    if let Some(mut running) = running {
        if let Some(tx) = running.shutdown.take() {
            let _ = tx.send(());
        }
        let mut handle = running.handle;
        if tokio::time::timeout(std::time::Duration::from_secs(2), &mut handle)
            .await
            .is_err()
        {
            handle.abort();
            let _ = handle.await;
        }
    }
}

fn url_for(addr: SocketAddr) -> String {
    format!("http://{addr}/mcp")
}

/// Bind `port` and serve the MCP HTTP transport on it, replacing whatever was
/// previously running. Shared by `mcp_http_start` (a fresh start/restart from
/// the toggle) and `mcp_token_rotate` (a same-port restart so a freshly
/// rotated token takes effect at once instead of leaving the old token
/// accepted by an already-running listener). Bind happens before anything
/// else so a port conflict is reported to the caller immediately.
async fn start_server<R: tauri::Runtime>(
    port: u16,
    app: &tauri::AppHandle<R>,
    manager: &McpHttpManager,
    pending: &Arc<crate::mcp_confirm::Pending>,
    token: srelens_mcp::auth::Token,
    audit_path: &std::path::Path,
    prompts_dir: &std::path::Path,
    lifecycle: &Lifecycle<'_>,
) -> Result<String, String> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    if let Some(r) = manager.running.lock().unwrap().as_ref() {
        // A finished task is not a live listener: the record can outlive a
        // panic or serve error. Treat that as "not running" so we tear down
        // the stale entry and bind again instead of returning a dead URL.
        if r.addr == addr && r.token.matches(token.as_str()) && !r.handle.is_finished() {
            return Ok(url_for(addr));
        }
    }

    stop_running(manager, pending, lifecycle).await;

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("Could not bind {addr}: {e}"))?;

    let server = manager.build_server(app, pending, audit_path, prompts_dir);
    let sessions = srelens_mcp::http::HttpSessionRegistry::default();
    let server_sessions = sessions.clone();
    let running_token = token.clone();
    let (tx, rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        let _ = srelens_mcp::http::serve_http_with_shutdown_and_sessions(
            server,
            listener,
            async {
                let _ = rx.await;
            },
            token,
            server_sessions,
        )
        .await;
    });

    *manager.running.lock().unwrap() = Some(Running {
        addr,
        shutdown: Some(tx),
        handle,
        sessions,
        token: running_token,
    });
    Ok(url_for(addr))
}

/// Start (or restart) the loopback MCP HTTP server on `port`. Returns its URL.
#[tauri::command]
pub async fn mcp_http_start(
    port: u16,
    app: tauri::AppHandle,
    manager: State<'_, McpHttpManager>,
    pending: State<'_, Arc<crate::mcp_confirm::Pending>>,
    token_store: State<'_, Arc<dyn srelens_mcp::auth::TokenStore>>,
    audit_path: State<'_, McpAuditPath>,
    prompts_dir: State<'_, McpPromptsDir>,
) -> Result<String, String> {
    // Taken BEFORE the token is read, not just around the restart: a rotate
    // that lands in between would persist a new token and restart the server
    // with it, and then this start would rebind with the token it had already
    // loaded — leaving the transport serving a value the store no longer holds,
    // so every client configured from Settings gets a 401.
    let lifecycle = manager.lifecycle().await;

    // The HTTP transport must never serve unauthenticated: mint a token on
    // first use if one hasn't been generated yet.
    let token = match token_store.load() {
        Some(t) => t,
        None => {
            let t = srelens_mcp::auth::Token::generate();
            token_store.save(&t).map_err(|e| e.to_string())?;
            t
        }
    };

    start_server(
        port,
        &app,
        &manager,
        pending.inner(),
        token,
        &audit_path.0,
        &prompts_dir.0,
        &lifecycle,
    )
    .await
}

/// Stop the MCP HTTP server if running.
#[tauri::command]
pub async fn mcp_http_stop(
    manager: State<'_, McpHttpManager>,
    pending: State<'_, Arc<crate::mcp_confirm::Pending>>,
) -> Result<(), String> {
    let lifecycle = manager.lifecycle().await;
    stop_running(&manager, &pending, &lifecycle).await;
    Ok(())
}

/// The MCP HTTP server's URL if it's currently running.
#[tauri::command]
pub fn mcp_http_status(manager: State<'_, McpHttpManager>) -> Option<String> {
    manager.status_url()
}

/// The local Settings pane's atomic HTTP-server/session snapshot. This is a
/// Tauri command only; the MCP listener has no introspection route that could
/// reveal which other clients are using it.
#[tauri::command]
pub fn mcp_http_snapshot(manager: State<'_, McpHttpManager>) -> McpHttpSnapshot {
    manager.http_snapshot()
}

/// Resolve a pending MCP confirm dialog. `approved` decides whether the
/// blocked tool call proceeds or is refused.
#[tauri::command]
pub fn mcp_confirm_respond(
    id: String,
    approved: bool,
    pending: State<'_, Arc<crate::mcp_confirm::Pending>>,
) -> Result<(), String> {
    if pending.resolve(&id, approved) {
        Ok(())
    } else {
        Err("that confirmation is no longer waiting (it timed out or was already answered)".into())
    }
}

/// Every confirmation still waiting on an answer, with enough to draw each
/// prompt. For a listener that subscribed AFTER `mcp://confirm-request` was
/// emitted — the frontend's consent component mounts once the new design's
/// chunks have downloaded, and the emit is not repeated — so it can be handed
/// what it missed rather than letting those calls time out with nothing on
/// screen. The frontend subscribes first and reads this second, and merges by
/// id: see `AgentConsent` (`packages/ui-next/src/shell/AgentConsent.tsx`).
#[tauri::command]
pub fn mcp_confirm_pending(
    pending: State<'_, Arc<crate::mcp_confirm::Pending>>,
) -> Vec<crate::mcp_confirm::PendingRequest> {
    pending.snapshot()
}

/// The current MCP bearer token, if one has been generated.
#[tauri::command]
pub fn mcp_token_get(store: State<'_, Arc<dyn srelens_mcp::auth::TokenStore>>) -> Option<String> {
    store.load().map(|t| t.as_str().to_string())
}

/// The persisting half of a rotation: a fresh Settings token, saved, and every
/// live turn token ended with the old one (PR #802 review). Rotating is a
/// reader saying "these credentials may be out", and a turn's token is one of
/// them.
fn rotate_settings_token(
    store: &dyn srelens_mcp::auth::TokenStore,
    manager: &McpHttpManager,
) -> Result<srelens_mcp::auth::Token, String> {
    let t = srelens_mcp::auth::Token::generate();
    store.save(&t).map_err(|e| e.to_string())?;
    manager.caller_tokens.revoke_all();
    Ok(t)
}

/// Generate and persist a fresh MCP bearer token, replacing any existing one.
/// If the HTTP server is currently running, restarts it on the same port so
/// the new token takes effect immediately — the previously running listener
/// had the old token baked into its middleware state and would otherwise
/// keep accepting it until the app restarted. If the server is not running,
/// it is left stopped: rotating a token must never switch the server on.
#[tauri::command]
pub async fn mcp_token_rotate(
    app: tauri::AppHandle,
    store: State<'_, Arc<dyn srelens_mcp::auth::TokenStore>>,
    manager: State<'_, McpHttpManager>,
    pending: State<'_, Arc<crate::mcp_confirm::Pending>>,
    audit_path: State<'_, McpAuditPath>,
    prompts_dir: State<'_, McpPromptsDir>,
) -> Result<String, String> {
    // Held across persist-then-restart, not just the restart: a revoke landing
    // between the two would clear the store and stop the server, and this
    // rotate would then leave a freshly persisted token behind it — Settings
    // showing a live token for a server that was deliberately switched off.
    let lifecycle = manager.lifecycle().await;

    let t = rotate_settings_token(store.inner().as_ref(), &manager)?;

    let running_port = manager.running.lock().unwrap().as_ref().map(|r| r.addr.port());
    if let Some(port) = running_port {
        start_server(
            port,
            &app,
            &manager,
            pending.inner(),
            t.clone(),
            &audit_path.0,
            &prompts_dir.0,
            &lifecycle,
        )
        .await?;
    }

    Ok(t.as_str().to_string())
}

/// Where the MCP bearer token is actually stored right now: `"keychain"` when
/// the OS keychain is serving, `"file"` once it has fallen back to the 0600
/// Where the vault's MASTER KEY lives — `"keychain"`, or `"file"` when the
/// keychain genuinely failed at startup and the 0600 fallback took over.
/// Settings shows the file case so the reduced trust model (the vault is
/// then only obfuscation) is never silent.
#[tauri::command]
pub fn mcp_token_storage(vault: State<'_, Arc<crate::vault::Vault>>) -> &'static str {
    vault.key_source()
}

/// Revoke the MCP bearer token and stop the HTTP transport — it must never
/// serve unauthenticated.
#[tauri::command]
pub async fn mcp_token_revoke(
    store: State<'_, Arc<dyn srelens_mcp::auth::TokenStore>>,
    manager: State<'_, McpHttpManager>,
    pending: State<'_, Arc<crate::mcp_confirm::Pending>>,
) -> Result<(), String> {
    // Same ordering rule as rotate: clear and stop are one transition, so a
    // concurrent start can't load the token between them and bring the server
    // back up on a value that has just been revoked.
    let lifecycle = manager.lifecycle().await;
    store.clear().map_err(|e| e.to_string())?;
    // The turn tokens are MCP credentials too (#393): a revocation that left
    // them live would let a copy of one in on the next server started.
    manager.caller_tokens.revoke_all();
    stop_running(&manager, &pending, &lifecycle).await;
    Ok(())
}

/// The most recent `limit` MCP audit records, newest first. Reading is owned by
/// `srelens_mcp::audit`, which also writes the format and so knows how to tail
/// it without parsing the whole 5 MB file.
///
/// **Refuses rather than answering with an empty trail.** `audit::tail` returns
/// `Ok(vec![])` only for a log that does not exist — a fresh install has made
/// no calls — and an `Err` for a log that exists and cannot be read. Both used
/// to arrive here as an empty vector, and the Settings pane reads an empty
/// vector as "no capability calls yet, this is not an error": exactly the wrong
/// answer for a trail made unreadable by a permissions change or a filesystem
/// fault, on the screen an incident is investigated from.
#[tauri::command]
pub fn mcp_audit_tail(
    limit: usize,
    path: State<'_, McpAuditPath>,
) -> Result<Vec<serde_json::Value>, String> {
    audit_tail_at(&path.0, limit)
}

/// The command's whole body, off the `State` extractor so it can be tested.
/// Names the file in the refusal: the reader's next step is looking at it, and
/// the path is theirs.
fn audit_tail_at(path: &std::path::Path, limit: usize) -> Result<Vec<serde_json::Value>, String> {
    srelens_mcp::audit::tail(path, limit)
        .map_err(|e| format!("the MCP audit log at {} could not be read: {e}", path.display()))
}

/// Path to the audit log, managed so the command can read it without
/// reconstructing the app config dir.
pub struct McpAuditPath(pub std::path::PathBuf);

/// Where user-authored prompt files live, managed so the commands and the
/// server builder agree on one path without recomputing the config dir.
pub struct McpPromptsDir(pub std::path::PathBuf);

/// Prompt files that could not be loaded, so Settings can say which file was
/// skipped and why — a silently-ignored file is a miserable authoring
/// experience. Re-reads the directory, so it reflects the files on disk now.
#[tauri::command]
pub fn mcp_prompt_issues(
    dir: State<'_, McpPromptsDir>,
) -> Vec<srelens_mcp::prompts::LoadIssue> {
    srelens_mcp::prompts::PromptLibrary::new(Some(dir.0.clone())).issues()
}

/// Where the `srelens` CLI symlink is installed, and whether it points at us.
#[derive(Debug, Serialize)]
pub struct CliStatus {
    installed: bool,
    /// The usable command path (`~/.local/bin/srelens` on Unix, the running
    /// desktop executable on Windows).
    path: String,
    /// What the symlink resolves to, if present.
    links_to: Option<String>,
    /// Whether the install directory is on the current `$PATH`.
    on_path: bool,
}

/// User-writable install dir — no elevation needed, unlike `/usr/local/bin`.
fn cli_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".local").join("bin"))
}

fn cli_path() -> Option<std::path::PathBuf> {
    cli_dir().map(|dir| dir.join("srelens"))
}

/// Whether `dir` is one of the entries in `$PATH`.
fn dir_on_path(dir: &std::path::Path) -> bool {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|entry| entry == dir))
        .unwrap_or(false)
}

fn executable_file(path: &std::path::Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    true
}

fn usable_cli_path(path: &std::path::Path, expected_exe: &std::path::Path) -> bool {
    if !executable_file(path) {
        return false;
    }
    match (
        std::fs::canonicalize(path),
        std::fs::canonicalize(expected_exe),
    ) {
        (Ok(candidate), Ok(expected)) => candidate == expected,
        _ => false,
    }
}

#[cfg(any(target_os = "linux", test))]
fn select_linux_cli_source(
    current_exe: std::path::PathBuf,
    appimage: Option<std::path::PathBuf>,
    appdir: Option<std::path::PathBuf>,
) -> Result<std::path::PathBuf, String> {
    if let Some(launcher) = crate::snap::launcher(&current_exe) {
        return Ok(launcher);
    }
    let Some(path) = appimage else {
        return Ok(current_exe);
    };
    let Some(mount) = appdir else {
        return Err("APPIMAGE is set without its APPDIR mount".to_string());
    };
    if !path.is_absolute() || !executable_file(&path) {
        return Err(format!(
            "APPIMAGE does not name an executable file: {}",
            path.display()
        ));
    }
    let inside_mount = match (
        std::fs::canonicalize(&current_exe),
        std::fs::canonicalize(&mount),
    ) {
        (Ok(current), Ok(mount)) => current.starts_with(mount),
        _ => false,
    };
    if !inside_mount {
        return Err("APPIMAGE and APPDIR do not belong to the running executable".to_string());
    }
    Ok(path)
}

fn cli_source_executable() -> Result<std::path::PathBuf, String> {
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    #[cfg(target_os = "linux")]
    {
        return select_linux_cli_source(
            current,
            std::env::var_os("APPIMAGE").map(std::path::PathBuf::from),
            std::env::var_os("APPDIR").map(std::path::PathBuf::from),
        );
    }
    #[cfg(not(target_os = "linux"))]
    Ok(current)
}

/// Report whether the `srelens` CLI is installed and where it points.
#[tauri::command]
pub fn srelens_cli_status() -> Result<CliStatus, String> {
    #[cfg(windows)]
    {
        let path = std::env::current_exe().map_err(|e| e.to_string())?;
        return Ok(CliStatus {
            installed: usable_cli_path(&path, &path),
            path: path.to_string_lossy().to_string(),
            links_to: None,
            on_path: path.parent().is_some_and(dir_on_path),
        });
    }
    #[cfg(not(windows))]
    {
        let dir = cli_dir();
        let path = cli_path();
        let source_exe = cli_source_executable()?;
        Ok(CliStatus {
            installed: path
                .as_ref()
                .is_some_and(|candidate| usable_cli_path(candidate, &source_exe)),
            path: path
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
            links_to: path
                .as_ref()
                .and_then(|p| std::fs::read_link(p).ok())
                .map(|p| p.to_string_lossy().to_string()),
            on_path: dir.as_deref().is_some_and(dir_on_path),
        })
    }
}

#[cfg(unix)]
fn posix_shell_path(path: &std::path::Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

/// Symlink the persistent executable to `~/.local/bin/srelens` so MCP clients
/// can spawn `srelens --mcp-stdio`. AppImage builds use `$APPIMAGE`, not the
/// temporary FUSE-mounted process path, and a snap uses the command snapd
/// keeps. Creates the directory if needed (no elevation); returns the install
/// path on success, or the manual command on failure.
#[tauri::command]
pub fn install_srelens_cli() -> Result<String, String> {
    let exe = cli_source_executable()?;

    #[cfg(unix)]
    {
        let dir = cli_dir().ok_or("Could not resolve $HOME")?;
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Could not create {} ({e})", dir.display()))?;
        let target = dir.join("srelens");
        // Replace any existing symlink/file at the target.
        if target.symlink_metadata().is_ok() {
            let _ = std::fs::remove_file(&target);
        }
        match std::os::unix::fs::symlink(&exe, &target) {
            Ok(()) => Ok(target.to_string_lossy().to_string()),
            Err(e) => Err(format!(
                "Could not write {} ({e}). Run this in a terminal:\n  ln -sf {} {}",
                target.display(),
                posix_shell_path(&exe),
                posix_shell_path(&target)
            )),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = exe;
        Err("Installing the srelens CLI is only supported on macOS/Linux.".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[cfg(unix)]
    #[test]
    fn fallback_command_quotes_shell_active_paths() {
        let path = std::path::Path::new("/tmp/Srelens $HOME O'Brien\\build");
        assert_eq!(
            posix_shell_path(path),
            "'/tmp/Srelens $HOME O'\\''Brien\\build'"
        );
    }

    #[test]
    fn running_executable_is_a_usable_cli_path() {
        let current = std::env::current_exe().unwrap();
        assert!(usable_cli_path(&current, &current));
    }

    #[test]
    fn a_directory_is_not_a_usable_cli_path() {
        let current = std::env::current_exe().unwrap();
        assert!(!usable_cli_path(current.parent().unwrap(), &current));
    }

    #[cfg(unix)]
    #[test]
    fn an_unrelated_executable_is_not_a_usable_cli_path() {
        let current = std::env::current_exe().unwrap();
        assert!(!usable_cli_path(std::path::Path::new("/bin/sh"), &current));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_path_replaces_the_temporary_process_path() {
        let appimage = std::env::current_exe().unwrap();
        let mount = appimage.parent().unwrap().to_path_buf();
        assert_eq!(
            select_linux_cli_source(appimage.clone(), Some(appimage.clone()), Some(mount))
                .unwrap(),
            appimage
        );
    }

    #[test]
    fn a_snap_installs_the_launcher_that_survives_a_refresh() {
        assert_eq!(
            select_linux_cli_source("/snap/srelens/12/usr/bin/srelens".into(), None, None)
                .unwrap(),
            std::path::PathBuf::from("/snap/bin/srelens")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn invalid_appimage_path_is_not_silently_replaced_by_the_fuse_path() {
        let current = std::env::current_exe().unwrap();
        let invalid = current.parent().unwrap().to_path_buf();
        assert!(select_linux_cli_source(current, Some(invalid.clone()), Some(invalid)).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn inherited_appimage_environment_is_rejected() {
        let current = std::env::current_exe().unwrap();
        let unrelated_mount = std::path::PathBuf::from("/definitely-not-this-appimage-mount");
        assert!(select_linux_cli_source(
            current.clone(),
            Some(current),
            Some(unrelated_mount)
        )
        .is_err());
    }

    /// The command boundary, where the distinction has to survive: the pane
    /// only ever sees what `mcp_audit_tail` returns. An absent log resolves to
    /// an empty trail — a fresh install has made no calls — and a log that
    /// exists and cannot be read REJECTS, naming the file, so the pane draws
    /// its failure state instead of "A fresh install has made none".
    #[test]
    fn an_absent_audit_log_reads_as_an_empty_trail_at_the_command_boundary() {
        let dir = std::env::temp_dir().join(format!("srelens-cmd-audit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("never-written.jsonl");
        let _ = std::fs::remove_file(&path);

        let out = audit_tail_at(&path, 50).expect("a fresh install is not a failure");

        assert!(out.is_empty());
    }

    #[test]
    fn an_unreadable_audit_log_is_refused_at_the_command_boundary() {
        // A directory at the log's path: a file that is there and cannot be
        // read, at any euid. See `audit::tail`'s own tests for why not a
        // permission bit.
        let dir = std::env::temp_dir().join(format!("srelens-cmd-audit2-{}", std::process::id()));
        let path = dir.join("as-a-directory.jsonl");
        std::fs::create_dir_all(&path).unwrap();

        let err = audit_tail_at(&path, 50)
            .expect_err("a trail that could not be read is not an empty trail");

        assert!(err.contains("could not be read"), "got: {err}");
        assert!(err.contains("as-a-directory.jsonl"), "the reader's next step is the file: {err}");
    }

    #[test]
    fn a_library_pointed_at_a_user_dir_reports_that_dirs_issues() {
        let dir = std::env::temp_dir().join(format!("srelens-pd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("broken.md"), "not a prompt\n").unwrap();

        let lib = srelens_mcp::prompts::PromptLibrary::new(Some(dir));
        let issues = lib.issues();
        assert!(
            issues.iter().any(|i| i.file == "broken.md"),
            "Settings needs the reason a file was skipped, got: {issues:?}"
        );
    }

    /// The bug this closes: `stop_running` used to send the shutdown signal
    /// and `abort()` the task without waiting for either to actually finish,
    /// so `start_server`'s immediate rebind on the same port raced the old
    /// listener's fd closing — the reviewer reproduced 38/50 failures. This
    /// drives the exact shape of that race (bind, register as `Running`,
    /// `stop_running`, rebind the identical port) 50 times in a row; with the
    /// fix (`await` the handle, with a bounded `abort()` fallback) every
    /// rebind must succeed.
    /// Mirrors `start_server`'s lifecycle shape (take the lock, tear the old
    /// server down, rebind, register) without the Tauri bits `start_server`
    /// needs — an `AppHandle` can't be built in a unit test. The listener-owning
    /// task stands in for axum holding the socket.
    async fn restart_on(
        manager: &McpHttpManager,
        pending: &crate::mcp_confirm::Pending,
        addr: SocketAddr,
    ) -> std::io::Result<()> {
        let guard = manager.lifecycle().await;
        stop_running(manager, pending, &guard).await;
        let listener = tokio::net::TcpListener::bind(addr).await?;
        let (tx, rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = rx.await;
            drop(listener);
        });
        *manager.running.lock().unwrap() = Some(Running {
            addr,
            shutdown: Some(tx),
            handle,
            sessions: srelens_mcp::http::HttpSessionRegistry::default(),
            token: srelens_mcp::auth::Token::generate(),
        });
        Ok(())
    }

    /// Rotating a token restarts the server, and the Settings toggle starts and
    /// stops it — two separate controls that can overlap. Without a lock around
    /// the whole transition, both can complete teardown (each seeing no running
    /// server) and then race to bind the same port, so one loses with
    /// `Address already in use` and the user sees a spurious failure.
    #[tokio::test]
    async fn concurrent_lifecycle_transitions_do_not_race_the_bind() {
        let manager = Arc::new(McpHttpManager::new(ClientCache::new(
            std::path::PathBuf::from("/dev/null"),
        )));
        let pending = Arc::new(crate::mcp_confirm::Pending::default());

        // Start with a server ALREADY running on the port. This is what opens
        // the window: the first transition's teardown awaits the old task's
        // JoinHandle, and that await is where the second transition gets in —
        // finding `running` already taken, so it sails past teardown and binds
        // the port the first one is about to rebind. With no server running
        // there is no await in teardown, the two never interleave, and the test
        // would pass against the racy code.
        let addr = {
            let listener = tokio::net::TcpListener::bind(SocketAddr::from((
                Ipv4Addr::LOCALHOST,
                0,
            )))
            .await
            .unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = oneshot::channel::<()>();
            let handle = tokio::spawn(async move {
                let _ = rx.await;
                // Mirror axum's unhurried release of the socket.
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                drop(listener);
            });
            *manager.running.lock().unwrap() = Some(Running {
                addr,
                shutdown: Some(tx),
                handle,
                sessions: srelens_mcp::http::HttpSessionRegistry::default(),
                token: srelens_mcp::auth::Token::generate(),
            });
            addr
        };

        let a = tokio::spawn({
            let (m, p) = (manager.clone(), pending.clone());
            async move { restart_on(&m, &p, addr).await }
        });
        let b = tokio::spawn({
            let (m, p) = (manager.clone(), pending.clone());
            async move { restart_on(&m, &p, addr).await }
        });

        a.await.unwrap().expect("first transition must bind");
        b.await.unwrap().expect("second transition must bind after the first tore down");
    }

    #[tokio::test]
    async fn stop_running_releases_the_port_before_returning() {
        let cache = ClientCache::new(std::path::PathBuf::from("/dev/null"));
        let manager = McpHttpManager::new(cache);
        let pending = crate::mcp_confirm::Pending::default();

        for i in 0..50 {
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 0)); // OS-assigned port
            let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
            let bound_addr = listener.local_addr().unwrap();
            let (tx, rx) = oneshot::channel::<()>();
            // Mirrors `serve_http_with_shutdown`: the task owns the listener
            // and only lets go of it once told to shut down, just like axum
            // holding the socket open for an idle keep-alive connection.
            let handle = tokio::spawn(async move {
                let _ = rx.await;
                drop(listener);
            });
            *manager.running.lock().unwrap() = Some(Running {
                addr: bound_addr,
                shutdown: Some(tx),
                handle,
                sessions: srelens_mcp::http::HttpSessionRegistry::default(),
                token: srelens_mcp::auth::Token::generate(),
            });

            {
                let guard = manager.lifecycle().await;
                stop_running(&manager, &pending, &guard).await;
            }

            tokio::net::TcpListener::bind(bound_addr).await.unwrap_or_else(|e| {
                panic!("rebind attempt {i} on {bound_addr} failed: {e}")
            });
        }
    }

    #[tokio::test]
    async fn desktop_manager_reports_the_clients_from_its_running_server() {
        let app = tauri::test::mock_app();
        let manager = McpHttpManager::new(ClientCache::new_many(vec![]));
        let pending = Arc::new(crate::mcp_confirm::Pending::default());
        let dir = scratch("connected-clients");
        let probe = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let token = srelens_mcp::auth::Token::generate();

        {
            let lifecycle = manager.lifecycle().await;
            start_server(
                port,
                app.handle(),
                &manager,
                &pending,
                token.clone(),
                &dir.join("audit.jsonl"),
                &dir.join("prompts"),
                &lifecycle,
            )
            .await
            .unwrap();
        }

        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "Cursor", "version": "2.0" }
            }
        })
        .to_string();
        let mut connection = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        connection
            .write_all(
                format!(
                    "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\n\
                     Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    token.as_str(),
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut response = String::new();
        connection.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");

        let snapshot = manager.http_snapshot();
        let expected_url = format!("http://127.0.0.1:{port}/mcp");
        assert!(snapshot.running);
        assert_eq!(snapshot.url.as_deref(), Some(expected_url.as_str()));
        assert_eq!(snapshot.clients.len(), 1);
        assert_eq!(snapshot.clients[0].name, "Cursor");
        assert_eq!(snapshot.clients[0].version.as_deref(), Some("2.0"));

        let lifecycle = manager.lifecycle().await;
        stop_running(&manager, &pending, &lifecycle).await;
        let stopped = manager.http_snapshot();
        assert!(!stopped.running);
        assert_eq!(stopped.url, None);
        assert!(stopped.clients.is_empty());
    }

    #[tokio::test]
    async fn snapshot_command_distinguishes_running_empty_from_stopped() {
        let app = tauri::test::mock_app();
        app.manage(McpHttpManager::new(ClientCache::new_many(vec![])));

        let stopped = mcp_http_snapshot(app.state());
        assert!(!stopped.running);
        assert_eq!(stopped.url, None);
        assert!(stopped.clients.is_empty());

        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = rx.await;
            drop(listener);
        });
        let manager = app.state::<McpHttpManager>();
        *manager.running.lock().unwrap() = Some(Running {
            addr,
            shutdown: Some(tx),
            handle,
            sessions: srelens_mcp::http::HttpSessionRegistry::default(),
            token: srelens_mcp::auth::Token::generate(),
        });

        let running = mcp_http_snapshot(app.state());
        let expected_url = url_for(addr);
        assert!(running.running);
        assert_eq!(running.url.as_deref(), Some(expected_url.as_str()));
        assert!(
            running.clients.is_empty(),
            "running-empty must not collapse into stopped"
        );

        let pending = crate::mcp_confirm::Pending::default();
        let lifecycle = manager.lifecycle().await;
        stop_running(&manager, &pending, &lifecycle).await;
    }

    #[tokio::test]
    async fn session_token_is_none_when_the_server_is_stopped() {
        let cache = srelens_kube::client_cache::ClientCache::new(std::path::PathBuf::from("/dev/null"));
        let mgr = McpHttpManager::new(cache);
        assert!(mgr.session_token().is_none());
    }

    #[tokio::test]
    async fn session_token_is_the_running_servers_token() {
        let cache = srelens_kube::client_cache::ClientCache::new(std::path::PathBuf::from("/dev/null"));
        let mgr = McpHttpManager::new(cache);

        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 0)); // OS-assigned port
        let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
        let bound_addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = rx.await;
            drop(listener);
        });
        let t = srelens_mcp::auth::Token::generate();
        *mgr.running.lock().unwrap() = Some(Running {
            addr: bound_addr,
            shutdown: Some(tx),
            handle,
            sessions: srelens_mcp::http::HttpSessionRegistry::default(),
            token: t.clone(),
        });

        assert_eq!(mgr.session_token(), Some(t.as_str().to_string()));
    }

    #[tokio::test]
    async fn a_finished_server_task_is_not_treated_as_live() {
        let cache = srelens_kube::client_cache::ClientCache::new(std::path::PathBuf::from("/dev/null"));
        let mgr = McpHttpManager::new(cache);
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 9));
        let handle = tokio::spawn(async {});
        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }
        *mgr.running.lock().unwrap() = Some(Running {
            addr,
            shutdown: None,
            handle,
            sessions: srelens_mcp::http::HttpSessionRegistry::default(),
            token: srelens_mcp::auth::Token::generate(),
        });
        // `start_server` and `mcp_http_status` both require `!is_finished()`;
        // a panic/serve exit must not keep returning a URL as if listening.
        let live = mgr
            .running
            .lock()
            .unwrap()
            .as_ref()
            .filter(|r| !r.handle.is_finished())
            .map(|r| url_for(r.addr));
        assert!(live.is_none());
    }

    #[derive(Default)]
    struct Spy(Mutex<Vec<srelens_capability::audit::AuditRecord>>);

    impl srelens_capability::audit::AuditSink for Spy {
        fn record(&self, rec: srelens_capability::audit::AuditRecord) {
            self.0.lock().unwrap().push(rec);
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("srelens-pr660-mcp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// One `JsonlAuditLog` per process, and it is the one the UI bridge
    /// writes to. `JsonlAuditLog` serializes rotate-then-append behind a
    /// `Mutex` it OWNS, so a second instance over the same path does not
    /// coordinate with the first at all — near the 5 MB cap one can hold an
    /// open handle while the other renames the file out from under it. Both
    /// in-process servers (the loopback transport and the native agent) come
    /// through here, so this is the assertion that keeps them on one lock.
    #[tokio::test]
    async fn build_server_records_into_the_managed_sink() {
        let dir = scratch("managed");
        let app = tauri::test::mock_app();
        let spy = Arc::new(Spy::default());
        app.manage(crate::bridge::AppAudit(spy.clone()));
        let manager = McpHttpManager::new(ClientCache::new_many(vec![]));
        let pending = Arc::new(crate::mcp_confirm::Pending::default());

        let server = manager.build_server(
            app.handle(),
            &pending,
            &dir.join("audit.jsonl"),
            &dir.join("prompts"),
        );
        // An unregistered tool: MCP records the attempt (that is what the
        // trail is read for) and nothing touches a cluster to do it.
        let _ = server
            .call_tool_audited(
                "k8s.nope",
                serde_json::json!({}),
                srelens_mcp::Transport::Http,
                "auto",
            )
            .await;

        let seen = spy.0.lock().unwrap();
        assert_eq!(seen.len(), 1, "the managed sink must get the record");
        assert_eq!(seen[0].tool, "k8s.nope");
        assert!(
            !dir.join("audit.jsonl").exists(),
            "a second sink must not have been built over the same path"
        );
    }

    /// Review of #543: an agent's registry uses the store the app manages —
    /// the same vault the UI's registry and the unlock commands use — so it
    /// sees the same state. Read-only on purpose: this registry points at the
    /// real default inventory, and any change there sweeps the vault.
    #[tokio::test]
    async fn build_server_gives_the_agent_the_apps_secret_store() {
        let dir = scratch("secrets");
        let app = tauri::test::mock_app();
        let vault = Arc::new(crate::vault::Vault::with_backend(
            &dir.join("vault"),
            Box::new(crate::vault::test_support::MemKeychain::empty()),
        ));
        app.manage(crate::ExtensionSecrets(Arc::new(
            crate::extension_secrets::VaultSecretStore::with(vault),
        )));
        let manager = McpHttpManager::new(ClientCache::new_many(vec![]));
        let pending = Arc::new(crate::mcp_confirm::Pending::default());

        let server = manager.build_server(
            app.handle(),
            &pending,
            &dir.join("audit.jsonl"),
            &dir.join("prompts"),
        );
        let listed = server
            .call_tool("extensions.list", serde_json::json!({}))
            .await
            .expect("extensions.list answers");
        assert_eq!(
            listed["secretStore"],
            serde_json::json!({"available": true}),
            "the agent's registry must use the managed store, not none"
        );
    }

    /// The fallback is for a host that manages no sink — a test harness —
    /// where a private log is better than a silently dropped trail.
    #[tokio::test]
    async fn build_server_writes_its_own_trail_when_no_sink_is_managed() {
        let dir = scratch("unmanaged");
        let path = dir.join("audit.jsonl");
        let app = tauri::test::mock_app();
        let manager = McpHttpManager::new(ClientCache::new_many(vec![]));
        let pending = Arc::new(crate::mcp_confirm::Pending::default());

        let server = manager.build_server(app.handle(), &pending, &path, &dir.join("prompts"));
        let _ = server
            .call_tool_audited(
                "k8s.nope",
                serde_json::json!({}),
                srelens_mcp::Transport::Http,
                "auto",
            )
            .await;

        let body = std::fs::read_to_string(&path).expect("a trail, not silence");
        assert!(body.contains("k8s.nope"), "unexpected line: {body}");
    }

    /// #393: the server every agent reaches is built over the manager's own
    /// caller tokens, so a token `chat_send` mints is one that server accepts.
    #[tokio::test]
    async fn a_server_it_builds_recognises_the_tokens_it_mints() {
        let app = tauri::test::mock_app();
        let mgr = McpHttpManager::new(ClientCache::new(std::path::PathBuf::from("/dev/null")));
        let pending = Arc::new(crate::mcp_confirm::Pending::default());
        let dir = std::env::temp_dir();
        let server = mgr.build_server(app.handle(), &pending, &dir.join("srelens-test-audit.jsonl"), &dir);
        let guard = mgr.caller_tokens().mint("sess-7");
        assert_eq!(
            server.caller_tokens().caller_for(guard.token()),
            Some(srelens_mcp::policy::Caller::Chat("sess-7".into()))
        );
    }

    /// PR #802 review: revoking the MCP credentials ends the turn tokens too.
    /// Otherwise a turn token minted before the revocation would authenticate
    /// against the next server started, despite the reader revoking access.
    #[tokio::test]
    async fn revoking_mcp_credentials_ends_every_live_turn_token() {
        let app = tauri::test::mock_app();
        let dir = std::env::temp_dir().join(format!("srelens-revoke-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store: Arc<dyn srelens_mcp::auth::TokenStore> =
            Arc::new(srelens_mcp::auth::FileTokenStore::new(dir.join("token")));
        app.manage(store);
        app.manage(McpHttpManager::new(ClientCache::new(std::path::PathBuf::from("/dev/null"))));
        app.manage(Arc::new(crate::mcp_confirm::Pending::default()));
        let guard = app.state::<McpHttpManager>().caller_tokens().mint("sess-7");

        mcp_token_revoke(app.state(), app.state(), app.state()).await.expect("revoke");

        assert_eq!(app.state::<McpHttpManager>().caller_tokens().caller_for(guard.token()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Rotating is the other deliberate "these credentials may be out": the
    /// new Settings token is saved, and every live turn token ends with the
    /// old one.
    #[test]
    fn rotating_the_settings_token_ends_every_live_turn_token() {
        use srelens_mcp::auth::TokenStore as _;
        let dir = std::env::temp_dir().join(format!("srelens-rotate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = srelens_mcp::auth::FileTokenStore::new(dir.join("token"));
        let mgr = McpHttpManager::new(ClientCache::new(std::path::PathBuf::from("/dev/null")));
        let guard = mgr.caller_tokens().mint("sess-7");

        let fresh = rotate_settings_token(&store, &mgr).expect("rotate");

        assert_eq!(store.load().map(|t| t.as_str().to_string()), Some(fresh.as_str().to_string()));
        assert_eq!(mgr.caller_tokens().caller_for(guard.token()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A listener standing in for the MCP server, recorded as running under a
    /// fresh Settings token, which is returned.
    async fn a_running_server(mgr: &McpHttpManager) -> srelens_mcp::auth::Token {
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = rx.await;
            drop(listener);
        });
        let settings = srelens_mcp::auth::Token::generate();
        *mgr.running.lock().unwrap() = Some(Running {
            addr,
            shutdown: Some(tx),
            handle,
            sessions: srelens_mcp::http::HttpSessionRegistry::default(),
            token: settings.clone(),
        });
        settings
    }

    /// A turn is handed a token of its own, never the Settings token, and only
    /// while the server it would talk to is running.
    #[tokio::test]
    async fn a_turn_token_is_its_chat_s_and_not_the_settings_token() {
        let mgr = McpHttpManager::new(ClientCache::new(std::path::PathBuf::from("/dev/null")));
        assert!(mgr.mint_turn_token("sess-7").await.is_err(), "no server, no token");

        let settings = a_running_server(&mgr).await;

        let guard = mgr.mint_turn_token("sess-7").await.expect("server running");
        assert_ne!(guard.token(), settings.as_str());
        assert_eq!(
            mgr.caller_tokens().caller_for(guard.token()),
            Some(srelens_mcp::policy::Caller::Chat("sess-7".into()))
        );
    }

    /// PR #802 review: a mint that races a revocation waits for it. Checking
    /// the server and inserting the token outside the lifecycle lock let a
    /// token land just after `revoke_all`, live for the next server started.
    #[tokio::test]
    async fn a_turn_token_minted_during_a_revocation_does_not_outlive_it() {
        let mgr = Arc::new(McpHttpManager::new(ClientCache::new(std::path::PathBuf::from("/dev/null"))));
        let pending = crate::mcp_confirm::Pending::default();
        a_running_server(&mgr).await;
        // A revocation under way: the lock held, the turn tokens just cleared.
        let lifecycle = mgr.lifecycle().await;
        mgr.caller_tokens.revoke_all();

        let minting = tokio::spawn({
            let mgr = mgr.clone();
            async move { mgr.mint_turn_token("sess-7").await }
        });
        tokio::task::yield_now().await;
        stop_running(&mgr, &pending, &lifecycle).await;
        drop(lifecycle);

        let minted = minting.await.unwrap();
        assert!(
            minted.as_ref().map_or(true, |g| mgr.caller_tokens().caller_for(g.token()).is_none()),
            "a token minted during the revocation outlived it"
        );
    }

    /// The same race against a rotation: no token is issued while the old
    /// credentials are being retired, so none minted against them survives
    /// into the server that replaces them.
    #[tokio::test]
    async fn no_turn_token_is_issued_while_a_rotation_is_under_way() {
        let dir = std::env::temp_dir().join(format!("srelens-rotate-race-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = srelens_mcp::auth::FileTokenStore::new(dir.join("token"));
        let mgr = Arc::new(McpHttpManager::new(ClientCache::new(std::path::PathBuf::from("/dev/null"))));
        a_running_server(&mgr).await;
        let lifecycle = mgr.lifecycle().await;
        rotate_settings_token(&store, &mgr).expect("rotate");

        let minting = tokio::spawn({
            let mgr = mgr.clone();
            async move { mgr.mint_turn_token("sess-7").await }
        });
        tokio::task::yield_now().await;
        assert!(!minting.is_finished(), "a token was issued mid-rotation");

        drop(lifecycle);
        let guard = minting.await.unwrap().expect("the server is still running");
        assert_eq!(
            mgr.caller_tokens().caller_for(guard.token()),
            Some(srelens_mcp::policy::Caller::Chat("sess-7".into()))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
