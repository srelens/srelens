use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    Frame,
};
use tokio::sync::mpsc::UnboundedSender;

use srelens_agent::adapter::AgentKind;
use srelens_capability::Registry;
use srelens_kube::client_cache::ClientCache;
use srelens_kube::contexts::ContextDto;
use srelens_kube::{k8s_openapi, kube};
use srelens_streams::forward::ForwardManager;
use srelens_streams::logs::LogStreamManager;
use srelens_streams::watch::WatchManager;

use crate::commands::{
    command_suggestions_full, command_suggestions_with_crds, is_exact_name_or_alias,
    resolve_command_with_crds, CommandTarget, CrdMeta, DynamicCommandDef, ResourceKind,
    COMMAND_REGISTRY,
};
use crate::event::AppEvent;
use crate::sink::TuiSink;
use crate::theme::Theme;
use crate::ui::{
    render_header, render_help_modal, render_modal, render_statusbar, ContainerAction, HeaderProps,
    InputMode, Modal, StatusBarProps,
};
use crate::views::*;

pub enum ActiveView {
    Table(ResourceTableState),
    Yaml(YamlViewState),
    Describe(DescribeViewState),
    Logs(LogsViewState),
    PortForwards(PortForwardViewState),
    Helm(HelmViewState),
    HelmDetail(HelmDetailViewState),
    Argo(argo_view::ArgoViewState),
    ArgoDetail(argo_detail_view::ArgoDetailViewState),
    Overview(OverviewViewState),
    Toolbox(ToolboxViewState),
    Assistant,
    Settings(SettingsViewState),
    TuiConfig(TuiConfigViewState),
    Tree(tree_view::TreeViewState),
    NodeInspector(node_inspector_view::NodeInspectorState),
    Topology(topology_view::TopologyViewState),
    GpuInfo(gpu_view::GpuViewState),
    Cost(cost_view::CostViewState),
    Bgp(bgp_view::BgpViewState),
    Top(top_view::TopViewState),
    Changed(changed_view::ChangedViewState),
}

/// The Argo Applications last seen for one context, shared by `:argo` and
/// `:changed`, so `:changed` matches workloads against what is already known
/// instead of waiting on a hub that lists thousands of apps.
#[derive(Debug, Clone, Default)]
pub struct ArgoSnapshotState {
    pub result: srelens_kube::argo::ArgoApplicationsFetchResult,
    pub fetched_at: Option<k8s_openapi::jiff::Timestamp>,
    /// `result` holds every Application: a finished, untruncated listing.
    pub complete: bool,
    pub error: Option<String>,
    pub hub: Option<String>,
    /// When `:changed` last started an Argo refresh; it waits
    /// [`ARGO_REFRESH_EVERY`] before starting another, failed or not.
    pub attempted_at: Option<Instant>,
    pub disk_checked: bool,
}

/// How often `:changed` asks Argo again for a context it already has.
pub const ARGO_REFRESH_EVERY: Duration = Duration::from_secs(120);

impl ArgoSnapshotState {
    /// A page of a refresh in flight. It replaces the apps only while no
    /// complete list is held: matching against a complete older list beats
    /// matching against the first 250 apps of a newer one.
    pub fn apply_chunk(
        &mut self,
        chunk: srelens_kube::argo::ArgoApplicationsFetchResult,
        hub: Option<String>,
    ) {
        if !self.complete {
            self.result = chunk;
            self.hub = hub;
        }
    }

    /// A finished refresh. A truncated one does not replace a complete list.
    pub fn apply_result(
        &mut self,
        result: Result<srelens_kube::argo::ArgoApplicationsFetchResult, String>,
        hub: Option<String>,
    ) {
        match result {
            Ok(r) if r.truncated && self.complete => {
                self.error = Some(format!(
                    "the latest Argo refresh stopped early ({} apps)",
                    r.all_apps.len()
                ));
            }
            Ok(r) => {
                self.complete = !r.truncated;
                let ts_opt = r.fetched_at;
                self.result = r;
                self.hub = hub;
                self.fetched_at = ts_opt
                    .and_then(|ts| k8s_openapi::jiff::Timestamp::from_second(ts as i64).ok())
                    .or_else(|| Some(k8s_openapi::jiff::Timestamp::now()));
                self.error = None;
            }
            Err(e) if e == srelens_kube::argo::NO_ARGO => {
                *self = Self {
                    error: Some(e),
                    complete: true,
                    fetched_at: Some(k8s_openapi::jiff::Timestamp::now()),
                    attempted_at: self.attempted_at,
                    disk_checked: self.disk_checked,
                    ..Default::default()
                };
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// The disk cache, written `written_at` (Unix seconds). Only fills a
    /// context with no complete list yet.
    pub fn apply_disk(
        &mut self,
        result: srelens_kube::argo::ArgoApplicationsFetchResult,
        written_at: u64,
        hub: Option<String>,
    ) -> bool {
        if self.complete {
            return false;
        }
        self.complete = !result.truncated;
        self.result = result;
        self.hub = hub;
        self.fetched_at = k8s_openapi::jiff::Timestamp::from_second(written_at as i64).ok();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let age = now.saturating_sub(written_at);
        self.attempted_at = Some(
            std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(age))
                .unwrap_or_else(std::time::Instant::now),
        );
        true
    }

    /// What `:changed` matches against.
    pub fn to_triage_snapshot(&self) -> srelens_kube::changed::ArgoSnapshot {
        srelens_kube::changed::ArgoSnapshot {
            apps: self.result.filtered_apps.clone(),
            fetched_at: self.fetched_at,
            complete: self.complete,
            error: self.error.clone(),
            hub: self.hub.clone(),
        }
    }
}

pub struct App {
    pub active_context: String,
    pub active_namespace: String,
    pub kubeconfig_paths: Vec<PathBuf>,
    pub contexts: Vec<ContextDto>,
    pub namespaces: Vec<String>,
    pub namespace_discovery_error: Option<String>,
    pub active_view: ActiveView,
    pub nav_stack: Vec<ActiveView>,
    pub input_mode: InputMode,
    pub command_buffer: String,
    pub command_suggestion_idx: usize,
    pub command_tab_base: Option<String>,
    pub command_tab_target: Option<CommandTarget>,
    pub filter_buffer: String,
    pub modal: Option<Modal>,
    pub show_help: bool,
    /// The notification history overlay (`:notifications`).
    pub show_notifications: bool,
    /// First history entry shown in that overlay (0 = newest), and how many
    /// rows it had last frame, so keys can page by the real viewport.
    pub notifications_scroll: usize,
    pub notifications_rows: usize,
    /// Alerts raised up to this bookmark were there when the reader last opened
    /// or moved the overlay; only those are marked read as they are drawn.
    pub notifications_seen_upto: u64,
    /// What the one-slot toast loses, plus alerts raised by the pod watcher.
    pub notifications: crate::notifications::NotificationCenter,
    pub toast: Option<(String, Instant, Style)>,
    pub client_cache: Arc<ClientCache>,
    pub watch_manager: Arc<WatchManager>,
    pub logs_manager: Arc<LogStreamManager>,
    pub forward_manager: Arc<ForwardManager>,
    pub event_tx: UnboundedSender<AppEvent>,
    pub current_watch_channel: Option<String>,
    pub active_watch_channels: HashSet<String>,
    pub active_watch_pool: Vec<String>,
    pub resource_cache: HashMap<(String, String, String), Vec<serde_json::Value>>,
    pub active_log_channel: Option<String>,
    pub last_active_namespace: String,
    pub crds: Vec<CrdMeta>,
    pub is_running: bool,
    pub requires_terminal_suspend: Option<SuspendAction>,
    pub context_chip_rects: std::cell::RefCell<Vec<(ratatui::layout::Rect, String)>>,
    pub close_pf_button_rect: std::cell::RefCell<Option<ratatui::layout::Rect>>,
    // Dynamic Cluster Metrics & Information
    pub cluster_version: String,
    pub cluster_name: String,
    pub server_url: String,
    pub node_count: usize,
    pub pod_count: usize,
    pub is_connected: bool,
    pub connection_attempt_start: std::time::Instant,
    pub cluster_unreachable: bool,
    /// The context for which the "pick a cluster" dialog was already offered
    /// after it timed out, so it opens once rather than on every retry.
    pub unreachable_offered_for: Option<String>,
    /// Clusters `:cost` has already offered to install Kubecost into this
    /// session, so a refresh or a declined offer is not repeated.
    pub kubecost_offered: std::collections::HashSet<String>,
    /// Where each cluster's Kubecost install stands. Held here, not in a view,
    /// so a dashboard parked under another screen (and one reopened later)
    /// shows the install's real state instead of the one it was left in.
    pub kubecost_installs: std::collections::HashMap<String, (cost_view::InstallState, Option<Instant>)>,
    /// Numbers cost fetches, so a reply is accepted only from the latest one.
    pub cost_request_seq: u64,
    /// The install started from `:cost`. Never aborted on a cluster switch:
    /// killing Helm half way leaves a half-installed release behind.
    pub kubecost_install_task: Option<tokio::task::AbortHandle>,
    pub ai_settings: crate::ai_config::AiSettings,
    pub tui_config: crate::tui_config::TuiConfig,
    pub assistant_state: AssistantViewState,
    pub assistant_states: HashMap<String, AssistantViewState>,
    pub pod_metrics_tick_counter: usize,
    pub node_metrics_tick_counter: usize,
    pub helm_tick_counter: usize,
    pub helm_refreshing: bool,
    pub argo_tick_counter: usize,
    pub argo_refreshing: bool,
    /// Argo Applications by context, fed by every Argo refresh.
    pub argo_snapshots: HashMap<String, ArgoSnapshotState>,
    pub changed_tick_counter: usize,
    pub changed_refreshing: bool,
    pub node_metrics_history:
        HashMap<String, std::collections::VecDeque<srelens_kube::metrics::MetricSample>>,
    pub pod_metrics_history:
        HashMap<String, std::collections::VecDeque<srelens_kube::metrics::MetricSample>>,
    pub cluster_overview_data: Option<crate::views::overview_view::ClusterOverviewData>,
    /// Global drag-to-copy selection as (anchor, cursor) screen cells. Active
    /// in every view without its own selection handler (YAML and Assistant
    /// keep theirs); the render pass highlights the range on the final buffer
    /// and captures its text so mouse-up copies exactly what is on screen.
    pub screen_selection: Option<((u16, u16), (u16, u16))>,
    pub screen_selecting: bool,
    pub screen_selection_text: std::cell::RefCell<String>,
    /// Local agents' gated tool calls waiting on a yes or no. While any is
    /// waiting, its prompt is drawn over everything and takes every key;
    /// clicks and pastes go nowhere.
    pub consents: crate::consent::ConsentQueue,
    /// How long a prompt ignores keys once it is first drawn, so a key typed
    /// before the user could see it (a `y` mid-sentence in the Assistant)
    /// cannot answer it.
    pub consent_arm_delay: Duration,
    /// Model lists for the Settings picker, kept for the run by cache key;
    /// `None` while that list's one fetch is in flight. Failures are not kept.
    pub model_lists: HashMap<String, Option<Vec<srelens_agent::adapter::ModelChoice>>>,
    /// Where the Assistant, the Agent card and the model picker look for
    /// local agent CLIs; a test points it at its own directory.
    pub agent_search: srelens_kube::toolbox::SearchPaths,
    /// Multi-cluster terminal multiplexer state (`:mux`).
    pub mux_state: Option<crate::mux::MuxState>,
}

pub enum SuspendAction {
    EditYaml,
    PodShell {
        pod: String,
        namespace: Option<String>,
        container: Option<String>,
    },
    DebugShell {
        pod: String,
        namespace: Option<String>,
        container: Option<String>,
    },
    NodeShell {
        node: String,
    },
    NodeSsh {
        destination: String,
    },
}

/// Deletes the preceding word from a string buffer, matching Unix readline / k9s / vim `<Ctrl+w>`.
/// Strips trailing whitespace, then removes non-whitespace characters until the next whitespace boundary.
pub fn delete_prev_word(s: &mut String) {
    // 1. Pop trailing whitespace
    while let Some(c) = s.chars().last() {
        if c.is_whitespace() {
            s.pop();
        } else {
            break;
        }
    }
    // 2. Pop preceding non-whitespace word characters
    while let Some(c) = s.chars().last() {
        if !c.is_whitespace() {
            s.pop();
        } else {
            break;
        }
    }
}

/// One CRD table row from a listed object: its fields and metadata, the
/// `name`/`namespace`/`age`/`createdAt` the table reads, and `apiVersion` and
/// `kind`, as the watch path's rows carry. A list returns objects without
/// their type (it is on the list), so without these a row could not say what
/// it is.
pub fn crd_row_value(
    item: kube::core::DynamicObject,
    api_version: &str,
    kind: &str,
) -> serde_json::Value {
    let mut val = item.data;
    if !val.is_object() {
        val = serde_json::Value::Object(Default::default());
    }
    if let Some(obj) = val.as_object_mut() {
        let (av, k) = match &item.types {
            Some(t) => (t.api_version.clone(), t.kind.clone()),
            None => (api_version.to_string(), kind.to_string()),
        };
        obj.insert("apiVersion".to_string(), serde_json::Value::String(av));
        obj.insert("kind".to_string(), serde_json::Value::String(k));
        if let Ok(meta_val) = serde_json::to_value(&item.metadata) {
            obj.insert("metadata".to_string(), meta_val);
        }
        if let Some(n) = &item.metadata.name {
            obj.insert("name".to_string(), serde_json::Value::String(n.clone()));
        }
        if let Some(ns_name) = &item.metadata.namespace {
            obj.insert(
                "namespace".to_string(),
                serde_json::Value::String(ns_name.clone()),
            );
        }
        if let Some(ts) = &item.metadata.creation_timestamp {
            obj.insert(
                "age".to_string(),
                serde_json::Value::String(srelens_kube::humanize_age(Some(ts))),
            );
            obj.insert(
                "createdAt".to_string(),
                serde_json::Value::String(srelens_kube::creation_timestamp_iso(Some(ts))),
            );
        }
    }
    val
}

/// `\r\n` and lone `\r` as `\n`, for text entering a multi-line input.
/// Why a live manifest could not be fetched: the object, its namespace when
/// it has one, and each attempt's own error, one per line.
pub fn manifest_fetch_error(
    kind: &str,
    name: &str,
    namespace: Option<&str>,
    failures: &[String],
) -> String {
    let mut msg = match namespace.filter(|ns| !ns.is_empty()) {
        Some(ns) => format!("Unable to fetch live manifest for {kind}/{name} in namespace {ns}"),
        None => format!("Unable to fetch live manifest for {kind}/{name}"),
    };
    if failures.is_empty() {
        msg.push_str(": no lookup applied to this kind");
    } else {
        msg.push(':');
        for f in failures {
            let f = f.trim();
            if !f.is_empty() {
                msg.push_str("\n  ");
                msg.push_str(f);
            }
        }
    }
    msg
}

pub fn normalize_line_breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The command a `$BROWSER` value runs on `url`, shell-split like `$EDITOR`.
/// `None` when the value names no program.
pub fn browser_env_command(browser: &str, url: &str) -> Option<std::process::Command> {
    let parts: Vec<String> = shlex::split(browser)
        .unwrap_or_else(|| browser.split_whitespace().map(String::from).collect());
    let (prog, args) = parts.split_first()?;
    let mut cmd = std::process::Command::new(prog);
    cmd.args(args).arg(url);
    Some(cmd)
}

/// Opens `url` with `$BROWSER` when it is set, else with the platform's opener.
pub fn open_browser_url(url: &str) -> Result<(), String> {
    if let Ok(browser) = std::env::var("BROWSER") {
        if let Some(mut cmd) = browser_env_command(&browser, url) {
            return cmd
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("Failed to open {url} with '{browser}': {e}"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("Failed to open browser: {}", e))?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("Failed to open browser: {}", e))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(&["/c", "start", url])
            .spawn()
            .map_err(|e| format!("Failed to open browser: {}", e))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Err("Unsupported operating system for opening browser".to_string())
    }
}

/// Returns true if the key event represents a word deletion command:
/// - Unix / Readline / Vim: `<Ctrl+w>`
/// - macOS: `<Option+Backspace>` (Alt+Backspace)
/// - Windows / Linux: `<Ctrl+Backspace>`
/// - Terminal fallback: `<Ctrl+h>`
pub fn is_word_delete_key(key: &KeyEvent) -> bool {
    (key.code == KeyCode::Char('w') || key.code == KeyCode::Char('W'))
        && key.modifiers.contains(KeyModifiers::CONTROL)
        || (key.code == KeyCode::Backspace
            && (key.modifiers.contains(KeyModifiers::CONTROL)
                || key.modifiers.contains(KeyModifiers::ALT)))
        || (key.code == KeyCode::Char('h') && key.modifiers.contains(KeyModifiers::CONTROL))
}

/// The confirmation payload for an Argo CD write on `app`: the context to send
/// it to, the Application as listed — namespace, name, `uid` and
/// `resourceVersion` — and the operation's own fields from `extra`.
///
/// The identity and version travel with the confirmation so the write is
/// pinned to the object the operator reviewed: if it is deleted and recreated
/// under the same name, or changes, while the dialog is open, the API server
/// refuses the write instead of applying it to something unreviewed (#620).
fn argo_confirm_payload(
    ctx: &str,
    app: &srelens_kube::argo::ArgoApplication,
    extra: serde_json::Value,
) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "ctx": ctx,
        "ns": app.namespace,
        "name": app.name,
        "uid": app.uid,
        "resource_version": app.resource_version,
    });
    if let (Some(payload), serde_json::Value::Object(extra)) = (payload.as_object_mut(), extra) {
        payload.extend(extra);
    }
    payload
}

/// Reads back what [`argo_confirm_payload`] wrote: the context, and the
/// Application the operator reviewed. `None` when the payload names no
/// Application. A missing identity is read as empty, which the caller refuses.
fn parse_argo_confirm_payload(
    payload: &serde_json::Value,
) -> Option<(String, srelens_kube::argo::ReviewedApplication)> {
    let field = |key: &str| {
        payload
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let name = field("name");
    if name.is_empty() {
        return None;
    }
    Some((
        field("ctx"),
        srelens_kube::argo::ReviewedApplication {
            namespace: field("ns"),
            name,
            uid: field("uid"),
            resource_version: field("resource_version"),
        },
    ))
}

impl App {
    pub async fn new(
        initial_context: Option<String>,
        initial_namespace: Option<String>,
        all_namespaces: bool,
        initial_resource: Option<ResourceKind>,
        kubeconfig_paths: Vec<PathBuf>,
        event_tx: UnboundedSender<AppEvent>,
    ) -> Result<Self, String> {
        let client_cache = ClientCache::new_many(kubeconfig_paths.clone());
        let watch_manager = Arc::new(WatchManager::new(client_cache.clone()));
        let logs_manager = Arc::new(LogStreamManager::new(client_cache.clone()));
        let forward_manager = Arc::new(ForwardManager::new(client_cache.clone()));

        // Resolve contexts
        let resolved = srelens_kube::context_resolve::resolve_contexts(&kubeconfig_paths);
        let contexts: Vec<ContextDto> = resolved
            .iter()
            .map(|rc| ContextDto {
                name: rc.display_name.clone(),
                stable_id: rc.stable_id().to_string(),
                key: rc.key(),
                pinned_id: rc.pinned_id(),
                cluster: rc.cluster.clone(),
                server: rc.server.clone(),
                namespace: rc.namespace.clone(),
                is_current: rc.is_current,
                is_local: false,
                provider: None,
                distribution: None,
                source_file: rc.source.to_string_lossy().into_owned(),
                auth_kind: "token".to_string(),
            })
            .collect();

        let active_context = initial_context.unwrap_or_else(|| {
            contexts
                .iter()
                .find(|c| c.is_current)
                .map(|c| c.name.clone())
                .or_else(|| contexts.first().map(|c| c.name.clone()))
                .unwrap_or_else(|| "default".to_string())
        });

        let current_ctx_dto = contexts.iter().find(|c| c.name == active_context);
        let cluster_name = current_ctx_dto
            .map(|c| c.cluster.clone())
            .unwrap_or_else(|| "kubernetes".to_string());
        let server_url = current_ctx_dto
            .map(|c| c.server.clone())
            .unwrap_or_default();

        let has_explicit_ns = initial_namespace.is_some();
        let active_namespace = if all_namespaces {
            String::new()
        } else {
            initial_namespace.unwrap_or_default()
        };

        let initial_kind = initial_resource.unwrap_or_else(|| {
            if has_explicit_ns {
                ResourceKind::Pods
            } else {
                ResourceKind::Namespaces
            }
        });
        let initial_table = ResourceTableState::new(initial_kind);

        let last_active_namespace = if active_namespace.is_empty() {
            "default".to_string()
        } else {
            active_namespace.clone()
        };

        let tui_config = crate::tui_config::TuiConfig::load();
        // Every ArgoCD read consults the kube crate's timeout; give it the
        // configured one before the first `:argo` fetch.
        tui_config.apply_argo_timeout();

        let mut app = Self {
            active_context: active_context.clone(),
            active_namespace,
            kubeconfig_paths,
            contexts,
            namespaces: Vec::new(),
            namespace_discovery_error: None,
            active_view: ActiveView::Table(initial_table),
            nav_stack: Vec::new(),
            input_mode: InputMode::Normal,
            command_buffer: String::new(),
            command_suggestion_idx: 0,
            command_tab_base: None,
            command_tab_target: None,
            filter_buffer: String::new(),
            modal: None,
            show_help: false,
            show_notifications: false,
            notifications_scroll: 0,
            notifications_rows: 10,
            notifications_seen_upto: 0,
            notifications: Default::default(),
            toast: None,
            client_cache,
            watch_manager,
            logs_manager,
            forward_manager,
            event_tx,
            current_watch_channel: None,
            active_watch_channels: HashSet::new(),
            active_watch_pool: Vec::new(),
            resource_cache: HashMap::new(),
            active_log_channel: None,
            last_active_namespace,
            crds: crate::commands::load_cached_crds(&active_context),
            is_running: true,
            requires_terminal_suspend: None,
            context_chip_rects: std::cell::RefCell::new(Vec::new()),
            close_pf_button_rect: std::cell::RefCell::new(None),
            cluster_version: "Connecting...".to_string(),
            cluster_name,
            server_url,
            node_count: 0,
            pod_count: 0,
            is_connected: false,
            connection_attempt_start: Instant::now(),
            cluster_unreachable: false,
            unreachable_offered_for: None,
            kubecost_offered: Default::default(),
            kubecost_installs: Default::default(),
            cost_request_seq: 0,
            kubecost_install_task: None,
            ai_settings: crate::ai_config::AiSettings::load(),
            tui_config,
            assistant_state: AssistantViewState::for_context(&active_context),
            assistant_states: HashMap::new(),
            pod_metrics_tick_counter: 0,
            node_metrics_tick_counter: 0,
            helm_tick_counter: 0,
            helm_refreshing: false,
            argo_tick_counter: 0,
            argo_refreshing: false,
            argo_snapshots: HashMap::new(),
            changed_tick_counter: 0,
            changed_refreshing: false,
            node_metrics_history: HashMap::new(),
            pod_metrics_history: HashMap::new(),
            cluster_overview_data: None,
            screen_selection: None,
            screen_selecting: false,
            screen_selection_text: std::cell::RefCell::new(String::new()),
            consents: Default::default(),
            consent_arm_delay: Duration::from_secs(1),
            model_lists: HashMap::new(),
            agent_search: srelens_kube::toolbox::SearchPaths::from_env(),
            mux_state: None,
        };

        if let Some(lvl) = app.ai_settings.get_caveman_level() {
            app.assistant_state.caveman_level = Some(lvl);
        }

        if let Some(theme_name) = &app.ai_settings.theme {
            Theme::set_theme_by_name(theme_name);
        }

        app.refresh_cluster_info();
        app.refresh_cluster_overview();
        app.refresh_crds();
        app.refresh_namespaces();
        app.restart_active_watch().await;

        // Pre-warm ArgoCD Hub connection in the background if configured
        if let Some(ref hub_kc) = app.tui_config.resolved_argo_hub_kubeconfig() {
            let cache_init = app.client_cache.clone();
            let path_clone = hub_kc.clone();
            let hub_ctx_init = app.tui_config.resolved_argo_hub_context();
            tokio::spawn(async move {
                cache_init.ensure_paths(vec![path_clone]).await;
                if let Some(ctx) = hub_ctx_init {
                    let _ = cache_init.get(&ctx).await;
                }
            });
        } else if let Some(ref hub_ctx) = app.tui_config.resolved_argo_hub_context() {
            let cache_init = app.client_cache.clone();
            let ctx_clone = hub_ctx.clone();
            tokio::spawn(async move {
                let _ = cache_init.get(&ctx_clone).await;
            });
        }

        Ok(app)
    }

    pub fn set_toast(&mut self, msg: String, style: Style) {
        self.notifications.push(
            crate::notifications::Level::from_style(style),
            &self.active_context,
            msg.clone(),
        );
        self.toast = Some((msg, Instant::now(), style));
    }

    pub fn copy_selection_and_toast(&mut self, text: String) {
        let trimmed = text.trim_end_matches('\n');
        if trimmed.trim().is_empty() {
            return;
        }
        let copy_text = trimmed.to_string();
        tokio::spawn(async move {
            let _ = copy_to_clipboard(&copy_text);
        });
        self.set_toast(
            "✓ Copied selection to clipboard".to_string(),
            Theme::status_ok(),
        );
    }

    pub fn handle_tick(&mut self) {
        // An overlay takes the button's release, so end a drag in the chat
        // behind it here, or the chat keeps scrolling.
        if (self.show_notifications || self.show_help) && self.assistant_state.is_selecting {
            self.assistant_state.clear_selection();
        }
        if matches!(self.active_view, ActiveView::Assistant) {
            self.assistant_state.tick();
        } else {
            // Cancel active drag-scroll if Assistant lost input focus
            if self.assistant_state.drag_scroll.is_some() {
                self.assistant_state.drag_scroll = None;
            }
            if self.assistant_state.is_busy {
                self.assistant_state.spinner_frame = (self.assistant_state.spinner_frame + 1) % 10;
            }
        }

        if let Some(mux) = &mut self.mux_state {
            if let Some(inactive) = &mut mux.inactive_pane {
                if matches!(inactive.active_view, ActiveView::Assistant) {
                    inactive.assistant_state.tick();
                } else {
                    if inactive.assistant_state.drag_scroll.is_some() {
                        inactive.assistant_state.drag_scroll = None;
                    }
                    if inactive.assistant_state.is_busy {
                        inactive.assistant_state.spinner_frame =
                            (inactive.assistant_state.spinner_frame + 1) % 10;
                    }
                }

                // Inactive cluster connection timeout detection
                if (!inactive.is_connected
                    || inactive.cluster_version == "Connecting..."
                    || inactive.cluster_version == "unknown")
                    && inactive.connection_attempt_start.elapsed() >= Duration::from_secs(8)
                    && !inactive.cluster_unreachable
                {
                    inactive.cluster_unreachable = true;
                    inactive.is_connected = false;
                    if let ActiveView::Table(table) = &mut inactive.active_view {
                        if table.raw_items.is_empty() {
                            table.is_loading = false;
                        }
                    }
                }
            }
        }
        self.consents.prune_closed();

        // Clear expired toasts (auto-dismiss after 3s)
        if let Some((_, created, _)) = &self.toast {
            if created.elapsed() > Duration::from_secs(3) {
                self.toast = None;
            }
        }

        // Detect cluster unreachable after 8 seconds of attempting to connect
        if (!self.is_connected
            || self.cluster_version == "Connecting..."
            || self.cluster_version == "unknown")
            && self.connection_attempt_start.elapsed() >= Duration::from_secs(8)
            && !self.cluster_unreachable
        {
            self.cluster_unreachable = true;
            self.is_connected = false;
            if let ActiveView::Table(table) = &mut self.active_view {
                if table.raw_items.is_empty() {
                    table.is_loading = false;
                }
            }
        }
        // Every tick, not only the first: it waits for whatever is open over
        // the screen (the startup banner, say) to close.
        if self.cluster_unreachable {
            self.offer_context_picker_when_unreachable();
        }

        // Periodically refresh pod metrics (CPU/MEM) every ~4 seconds (40 ticks at 100ms)
        let need_pod_metrics = if let ActiveView::Table(table) = &self.active_view {
            table.kind == ResourceKind::Pods || table.kind == ResourceKind::Workloads
        } else if matches!(self.active_view, ActiveView::Top(_)) {
            true
        } else if let Some(Modal::MetricsTimeline(ref panel)) = self.modal {
            panel.target_kind == "Pod"
        } else {
            false
        };
        if need_pod_metrics {
            self.pod_metrics_tick_counter = self.pod_metrics_tick_counter.saturating_add(1);
            if self.pod_metrics_tick_counter % 40 == 1 {
                self.refresh_pod_metrics();
            }
        }

        // The cost dashboard refreshes itself about every 30 seconds.
        if matches!(self.active_view, ActiveView::Cost(_)) {
            self.node_metrics_tick_counter = self.node_metrics_tick_counter.saturating_add(1);
            if self.node_metrics_tick_counter.is_multiple_of(300) {
                self.refresh_cost_view_if_idle();
            }
        }

        // While Kubecost has installed but not yet reported, ask again every
        // ~10 seconds; give up quietly after 15 minutes.
        let waiting_since = match (&self.active_view, self.kubecost_installs.get(&self.active_context)) {
            (
                ActiveView::Cost(_),
                Some((
                    cost_view::InstallState::Running(srelens_kube::kubecost_install::Step::WaitingForData),
                    since,
                )),
            ) => Some(*since),
            _ => None,
        };
        if let Some(since) = waiting_since {
            if since.is_some_and(|t| t.elapsed() > Duration::from_secs(15 * 60)) {
                let ctx = self.active_context.clone();
                self.set_install(&ctx, cost_view::InstallState::Idle, None);
                self.set_toast(
                    "Kubecost is installed but has no data yet; run :cost again in a while".to_string(),
                    Theme::status_warn(),
                );
            } else if self.node_metrics_tick_counter.is_multiple_of(100)
                && !self.node_metrics_tick_counter.is_multiple_of(300)
            {
                self.refresh_cost_view_if_idle();
            }
        }

        // Periodically refresh node metrics every ~4 seconds
        let need_node_metrics = if let ActiveView::Table(table) = &self.active_view {
            table.kind == ResourceKind::Nodes
        } else if matches!(
            self.active_view,
            ActiveView::NodeInspector(_) | ActiveView::Top(_)
        ) {
            true
        } else if let Some(Modal::MetricsTimeline(ref panel)) = self.modal {
            panel.target_kind == "Node"
        } else {
            false
        };
        if need_node_metrics {
            self.node_metrics_tick_counter = self.node_metrics_tick_counter.saturating_add(1);
            if self.node_metrics_tick_counter % 40 == 1 {
                self.refresh_node_metrics();
            }
        }

        // A pane `:mux` parked on Pods, Nodes or Top is still on screen: keep
        // asking its own cluster on the same cadence, or its readings freeze
        // beside the focused pane's live ones (#1083). Replies already route
        // to it by context.
        let parked_due = self.mux_state.as_mut().and_then(|mux| {
            let pane = mux.inactive_pane.as_ref()?;
            let (pods, nodes) = match &pane.active_view {
                ActiveView::Table(t) => (
                    t.kind == ResourceKind::Pods || t.kind == ResourceKind::Workloads,
                    t.kind == ResourceKind::Nodes,
                ),
                ActiveView::Top(_) => (true, true),
                ActiveView::NodeInspector(_) => (false, true),
                _ => (false, false),
            };
            if !(pods || nodes) {
                return None;
            }
            mux.parked_metrics_tick_counter = mux.parked_metrics_tick_counter.saturating_add(1);
            (mux.parked_metrics_tick_counter % 40 == 1)
                .then(|| (pane.context.clone(), pane.namespace.clone(), pods, nodes))
        });
        // The same for a cost dashboard parked there, on the focused one's
        // cadence: about 30 seconds, or 10 while Kubecost has no figures yet.
        let parked_cost = self.mux_state.as_mut().and_then(|mux| {
            let ActiveView::Cost(cost) = &mux.inactive_pane.as_ref()?.active_view else {
                return None;
            };
            let waiting = cost.install
                == cost_view::InstallState::Running(srelens_kube::kubecost_install::Step::WaitingForData)
                && cost.install_since.is_some_and(|t| t.elapsed() <= Duration::from_secs(15 * 60));
            mux.parked_metrics_tick_counter = mux.parked_metrics_tick_counter.saturating_add(1);
            let due = mux.parked_metrics_tick_counter.is_multiple_of(if waiting { 100 } else { 300 });
            (due && !cost.is_loading).then(|| cost.context.clone())
        });
        if let Some(ctx) = parked_cost {
            let request = self.spawn_cost_fetch(ctx);
            let pane = self.mux_state.as_mut().and_then(|mux| mux.inactive_pane.as_mut());
            if let Some(ActiveView::Cost(cost)) = pane.map(|p| &mut p.active_view) {
                cost.start_reload();
                cost.request = request;
            }
        }
        if let Some((ctx, ns, pods, nodes)) = parked_due {
            if pods {
                self.refresh_pod_metrics_for(ctx.clone(), ns);
            }
            if nodes {
                self.refresh_node_metrics_for(ctx);
            }
        }

        if matches!(self.active_view, ActiveView::PortForwards(_)) {
            self.sync_port_forwards();
        }

        // Periodically refresh Helm releases or Helm release detail every ~3.5 seconds (35 ticks at 100ms)
        if matches!(self.active_view, ActiveView::Helm(_)) {
            self.helm_tick_counter = self.helm_tick_counter.saturating_add(1);
            if self.helm_tick_counter % 35 == 1 && !self.helm_refreshing {
                self.refresh_helm_releases();
            }
        } else if let ActiveView::HelmDetail(detail) = &self.active_view {
            self.helm_tick_counter = self.helm_tick_counter.saturating_add(1);
            if self.helm_tick_counter % 35 == 1 && !self.helm_refreshing {
                let name = detail.release_name.clone();
                let ns = detail.namespace.clone();
                self.refresh_helm_detail_silent(&name, &ns);
            }
        } else {
            self.helm_tick_counter = 0;
        }

        // A parked Helm list or release is still on screen too: keep asking
        // its own cluster, or an upgrade or rollback never shows there (#1097).
        // One fetch at a time, under the pane's own guard.
        let parked_helm = self.mux_state.as_mut().and_then(|mux| {
            let pane = mux.inactive_pane.as_mut()?;
            let release = match &pane.active_view {
                ActiveView::Helm(_) => None,
                ActiveView::HelmDetail(d) => Some((d.release_name.clone(), d.namespace.clone())),
                _ => return None,
            };
            mux.parked_helm_tick_counter = mux.parked_helm_tick_counter.saturating_add(1);
            if mux.parked_helm_tick_counter % 35 != 1 || pane.helm_refreshing {
                return None;
            }
            pane.helm_refreshing = true;
            Some((pane.context.clone(), pane.namespace.clone(), release))
        });
        match parked_helm {
            Some((ctx, ns, None)) => self.refresh_helm_releases_for(ctx, ns),
            Some((ctx, _, Some((name, release_ns)))) => {
                self.fetch_helm_detail(ctx, release_ns, name, None)
            }
            None => {}
        }

        // Periodically refresh ArgoCD applications or ArgoCD Application detail
        if let ActiveView::Argo(argo) = &self.active_view {
            self.argo_tick_counter = self.argo_tick_counter.saturating_add(1);
            let snap = self.argo_snapshots.get(&self.active_context);
            let due = snap
                .and_then(|s| s.attempted_at)
                .is_none_or(|t| t.elapsed() >= srelens_kube::argo::ARGO_FRESH_FOR);
            if due && !self.argo_refreshing && argo.error.is_none() {
                self.refresh_argo_applications();
            }
        } else if let ActiveView::ArgoDetail(detail) = &self.active_view {
            self.argo_tick_counter = self.argo_tick_counter.saturating_add(1);
            if self.argo_tick_counter % 40 == 1 && !self.argo_refreshing {
                let name = detail.app_name.clone();
                let ns = detail.app_namespace.clone();
                self.refresh_argo_detail_silent(&name, &ns);
            }
        } else {
            self.argo_tick_counter = 0;
        }

        // Refresh the Changed triage report every 5 seconds while active.
        if let ActiveView::Changed(changed) = &mut self.active_view {
            let due = changed
                .last_refreshed_at
                .map_or(true, |t| t.elapsed() >= std::time::Duration::from_secs(5));
            if due && !self.changed_refreshing {
                self.refresh_changed_triage();
            }
        }
    }

    pub fn assistant_state_mut_for_context(
        &mut self,
        ctx: Option<&str>,
    ) -> &mut crate::views::assistant_view::AssistantViewState {
        let ctx = match ctx {
            Some(c) => c,
            None => return &mut self.assistant_state,
        };
        if ctx == self.active_context {
            return &mut self.assistant_state;
        }
        if let Some(mux) = &mut self.mux_state {
            if let Some(inactive) = &mut mux.inactive_pane {
                if inactive.context == ctx {
                    return &mut inactive.assistant_state;
                }
            }
        }
        self.assistant_states
            .entry(ctx.to_string())
            .or_insert_with(|| crate::views::assistant_view::AssistantViewState::for_context(ctx))
    }

    /// The view, CRDs and filter of the pane showing `context`: the focused
    /// pane, or the one `:mux` parked. A result that comes back after Ctrl+b
    /// still belongs to the pane that asked for it (#1079).
    fn pane_for_context(&mut self, context: &str) -> Option<(&mut ActiveView, &[CrdMeta], &str)> {
        if self.active_context == context {
            return Some((
                &mut self.active_view,
                self.crds.as_slice(),
                self.filter_buffer.as_str(),
            ));
        }
        let pane = self.mux_state.as_mut()?.inactive_pane.as_mut()?;
        (pane.context == context).then_some((
            &mut pane.active_view,
            pane.crds.as_slice(),
            pane.filter_buffer.as_str(),
        ))
    }

    /// The namespace the pane showing `context` is on now.
    fn namespace_for_context(&self, context: &str) -> Option<&str> {
        if self.active_context == context {
            return Some(self.active_namespace.as_str());
        }
        let pane = self.mux_state.as_ref()?.inactive_pane.as_ref()?;
        (pane.context == context).then_some(pane.namespace.as_str())
    }

    pub fn refresh_pod_metrics(&self) {
        self.refresh_pod_metrics_for(self.active_context.clone(), self.active_namespace.clone());
    }

    /// Ask `ctx` for the pod metrics of `ns`; the reply names `ctx`.
    pub fn refresh_pod_metrics_for(&self, ctx: String, ns: String) {
        let event_tx = self.event_tx.clone();
        let cache = self.client_cache.clone();

        tokio::spawn(async move {
            if let Ok(metrics) = srelens_kube::metrics::fetch_pod_metrics(cache, &ctx, &ns).await {
                if let Ok(json_str) = serde_json::to_string(&metrics) {
                    let _ = event_tx.send(crate::event::AppEvent::ActionResult {
                        title: format!("pod_metrics_updated:{}", ctx),
                        result: Ok(json_str),
                    });
                }
            }
        });
    }

    pub fn handle_pod_metrics_update(&mut self, payload: &str) {
        self.handle_pod_metrics_update_for_context(None, payload);
    }

    pub fn handle_pod_metrics_update_for_context(&mut self, ctx: Option<&str>, payload: &str) {
        let metrics: Vec<srelens_kube::metrics::PodMetric> = match serde_json::from_str(payload) {
            Ok(m) => m,
            Err(_) => return,
        };

        if metrics.is_empty() {
            return;
        }

        let target_ctx = ctx.unwrap_or(&self.active_context);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        if target_ctx == self.active_context {
            for m in &metrics {
                let sample = srelens_kube::metrics::MetricSample {
                    timestamp_epoch_ms: now_ms,
                    cpu_millicores: m.cpu_millicores.max(0) as u64,
                    memory_mib: m.memory_mib.max(0) as u64,
                };
                let history = self
                    .pod_metrics_history
                    .entry(m.name.clone())
                    .or_insert_with(std::collections::VecDeque::new);
                history.push_back(sample);
                if history.len() > 720 {
                    history.pop_front();
                }
            }

            if let Some(Modal::MetricsTimeline(ref mut panel)) = self.modal {
                if panel.target_kind == "Pod" {
                    if let Some(hist) = self.pod_metrics_history.get(&panel.target_name) {
                        panel.update_samples(&hist.iter().cloned().collect::<Vec<_>>());
                    }
                }
            }

            let metric_map: std::collections::HashMap<String, (i64, i64)> = metrics
                .into_iter()
                .map(|m| (m.name, (m.cpu_millicores, m.memory_mib)))
                .collect();

            // 1. Update in active table view if currently viewing Pods or Workloads
            if let ActiveView::Table(table) = &mut self.active_view {
                if table.kind == ResourceKind::Pods {
                    for item in table.raw_items.iter_mut() {
                        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        if let Some(&(cpu, mem)) = metric_map.get(name) {
                            if let Some(obj) = item.as_object_mut() {
                                let mem_str = if mem >= 1024 {
                                    format!("{:.1}Gi", mem as f64 / 1024.0)
                                } else {
                                    format!("{}Mi", mem)
                                };
                                obj.insert(
                                    "cpu".to_string(),
                                    serde_json::Value::String(format!("{}m", cpu)),
                                );
                                obj.insert(
                                    "memory".to_string(),
                                    serde_json::Value::String(mem_str),
                                );
                            }
                        }
                    }
                    table.apply_filter(&self.filter_buffer);
                } else if table.kind == ResourceKind::Workloads {
                    for item in table.raw_items.iter_mut() {
                        let kind = item.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                        if kind != "Pod" {
                            continue;
                        }
                        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        if let Some(&(cpu, mem)) = metric_map.get(name) {
                            if let Some(obj) = item.as_object_mut() {
                                let mem_str = if mem >= 1024 {
                                    format!("{:.1}Gi", mem as f64 / 1024.0)
                                } else {
                                    format!("{}Mi", mem)
                                };
                                obj.insert(
                                    "cpu".to_string(),
                                    serde_json::Value::String(format!("{}m", cpu)),
                                );
                                obj.insert(
                                    "memory".to_string(),
                                    serde_json::Value::String(mem_str),
                                );
                            }
                        }
                    }
                    table.apply_filter(&self.filter_buffer);
                }
            }

            // 2. Also update in-memory resource_cache so switching views retains metrics
            let key = (
                self.active_context.clone(),
                self.active_namespace.clone(),
                "pods".to_string(),
            );
            if let Some(cached_items) = self.resource_cache.get_mut(&key) {
                for item in cached_items.iter_mut() {
                    let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    if let Some(&(cpu, mem)) = metric_map.get(name) {
                        if let Some(obj) = item.as_object_mut() {
                            let mem_str = if mem >= 1024 {
                                format!("{:.1}Gi", mem as f64 / 1024.0)
                            } else {
                                format!("{}Mi", mem)
                            };
                            obj.insert(
                                "cpu".to_string(),
                                serde_json::Value::String(format!("{}m", cpu)),
                            );
                            obj.insert("memory".to_string(), serde_json::Value::String(mem_str));
                        }
                    }
                }
            }
            self.refresh_top_view_data();
        } else if let Some(mux) = &mut self.mux_state {
            if let Some(inactive) = &mut mux.inactive_pane {
                if inactive.context == target_ctx {
                    for m in &metrics {
                        let sample = srelens_kube::metrics::MetricSample {
                            timestamp_epoch_ms: now_ms,
                            cpu_millicores: m.cpu_millicores.max(0) as u64,
                            memory_mib: m.memory_mib.max(0) as u64,
                        };
                        let history = inactive
                            .pod_metrics_history
                            .entry(m.name.clone())
                            .or_insert_with(std::collections::VecDeque::new);
                        history.push_back(sample);
                        if history.len() > 720 {
                            history.pop_front();
                        }
                    }

                    let metric_map: std::collections::HashMap<String, (i64, i64)> = metrics
                        .into_iter()
                        .map(|m| (m.name, (m.cpu_millicores, m.memory_mib)))
                        .collect();

                    if let ActiveView::Table(table) = &mut inactive.active_view {
                        if table.kind == ResourceKind::Pods {
                            for item in table.raw_items.iter_mut() {
                                let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                                if let Some(&(cpu, mem)) = metric_map.get(name) {
                                    if let Some(obj) = item.as_object_mut() {
                                        let mem_str = if mem >= 1024 {
                                            format!("{:.1}Gi", mem as f64 / 1024.0)
                                        } else {
                                            format!("{}Mi", mem)
                                        };
                                        obj.insert(
                                            "cpu".to_string(),
                                            serde_json::Value::String(format!("{}m", cpu)),
                                        );
                                        obj.insert(
                                            "memory".to_string(),
                                            serde_json::Value::String(mem_str),
                                        );
                                    }
                                }
                            }
                            table.apply_filter(&inactive.filter_buffer);
                        } else if table.kind == ResourceKind::Workloads {
                            for item in table.raw_items.iter_mut() {
                                let kind = item.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                                if kind != "Pod" {
                                    continue;
                                }
                                let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                                if let Some(&(cpu, mem)) = metric_map.get(name) {
                                    if let Some(obj) = item.as_object_mut() {
                                        let mem_str = if mem >= 1024 {
                                            format!("{:.1}Gi", mem as f64 / 1024.0)
                                        } else {
                                            format!("{}Mi", mem)
                                        };
                                        obj.insert(
                                            "cpu".to_string(),
                                            serde_json::Value::String(format!("{}m", cpu)),
                                        );
                                        obj.insert(
                                            "memory".to_string(),
                                            serde_json::Value::String(mem_str),
                                        );
                                    }
                                }
                            }
                            table.apply_filter(&inactive.filter_buffer);
                        }
                    }

                    let key = (
                        inactive.context.clone(),
                        inactive.namespace.clone(),
                        "pods".to_string(),
                    );
                    if let Some(cached_items) = self.resource_cache.get_mut(&key) {
                        for item in cached_items.iter_mut() {
                            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                            if let Some(&(cpu, mem)) = metric_map.get(name) {
                                if let Some(obj) = item.as_object_mut() {
                                    let mem_str = if mem >= 1024 {
                                        format!("{:.1}Gi", mem as f64 / 1024.0)
                                    } else {
                                        format!("{}Mi", mem)
                                    };
                                    obj.insert(
                                        "cpu".to_string(),
                                        serde_json::Value::String(format!("{}m", cpu)),
                                    );
                                    obj.insert(
                                        "memory".to_string(),
                                        serde_json::Value::String(mem_str),
                                    );
                                }
                            }
                        }
                    }

                    if let ActiveView::Top(top) = &mut inactive.active_view {
                        let (pods, nodes) = Self::build_top_rows_for(
                            &self.resource_cache,
                            &inactive.context,
                            &inactive.namespace,
                            &inactive.pod_metrics_history,
                            &inactive.node_metrics_history,
                        );
                        top.set_data(pods, nodes);
                    }
                }
            }
        }
    }

    pub fn rebuild_workloads_data(
        resource_cache: &std::collections::HashMap<
            (String, String, String),
            Vec<serde_json::Value>,
        >,
        ctx: &str,
        ns: &str,
    ) -> (Vec<serde_json::Value>, bool) {
        let mut unified: Vec<serde_json::Value> = Vec::new();

        // 1. Deployments
        if let Some(items) =
            resource_cache.get(&(ctx.to_string(), ns.to_string(), "deployments".to_string()))
        {
            for it in items {
                let name = it.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let namespace = it.get("namespace").and_then(|v| v.as_str()).unwrap_or(ns);
                let ready = it.get("ready").and_then(|v| v.as_str()).unwrap_or("0/0");
                let age = it.get("age").and_then(|v| v.as_str()).unwrap_or("");
                let created_at = it.get("createdAt").and_then(|v| v.as_str()).unwrap_or("");

                let (have, want) = parse_ready_ratio(ready);
                let status = if want == 0 {
                    "Scaled down"
                } else if have < want {
                    "Degraded"
                } else {
                    "Running"
                };

                unified.push(serde_json::json!({
                    "name": name,
                    "namespace": namespace,
                    "kind": "Deployment",
                    "ready": ready,
                    "status": status,
                    "restarts": serde_json::Value::Null,
                    "cpu": serde_json::Value::Null,
                    "memory": serde_json::Value::Null,
                    "age": age,
                    "createdAt": created_at,
                    "image": serde_json::Value::Null,
                }));
            }
        }

        // 2. StatefulSets
        if let Some(items) =
            resource_cache.get(&(ctx.to_string(), ns.to_string(), "statefulsets".to_string()))
        {
            for it in items {
                let name = it.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let namespace = it.get("namespace").and_then(|v| v.as_str()).unwrap_or(ns);
                let ready = it.get("ready").and_then(|v| v.as_str()).unwrap_or("0/0");
                let age = it.get("age").and_then(|v| v.as_str()).unwrap_or("");
                let created_at = it.get("createdAt").and_then(|v| v.as_str()).unwrap_or("");

                let (have, want) = parse_ready_ratio(ready);
                let status = if want == 0 {
                    "Scaled down"
                } else if have < want {
                    "Degraded"
                } else {
                    "Running"
                };

                unified.push(serde_json::json!({
                    "name": name,
                    "namespace": namespace,
                    "kind": "StatefulSet",
                    "ready": ready,
                    "status": status,
                    "restarts": serde_json::Value::Null,
                    "cpu": serde_json::Value::Null,
                    "memory": serde_json::Value::Null,
                    "age": age,
                    "createdAt": created_at,
                    "image": serde_json::Value::Null,
                }));
            }
        }

        // 3. DaemonSets
        if let Some(items) =
            resource_cache.get(&(ctx.to_string(), ns.to_string(), "daemonsets".to_string()))
        {
            for it in items {
                let name = it.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let namespace = it.get("namespace").and_then(|v| v.as_str()).unwrap_or(ns);
                let desired = it
                    .get("desired")
                    .and_then(|v| v.as_i64())
                    .or_else(|| {
                        it.get("desired")
                            .and_then(|v| v.as_str())
                            .and_then(|s| s.parse::<i64>().ok())
                    })
                    .unwrap_or(0);
                let ready_num = it
                    .get("ready")
                    .and_then(|v| v.as_i64())
                    .or_else(|| {
                        it.get("ready")
                            .and_then(|v| v.as_str())
                            .and_then(|s| s.parse::<i64>().ok())
                    })
                    .unwrap_or(0);
                let ready_str = format!("{}/{}", ready_num, desired);
                let age = it.get("age").and_then(|v| v.as_str()).unwrap_or("");
                let created_at = it.get("createdAt").and_then(|v| v.as_str()).unwrap_or("");

                let status = if desired == 0 {
                    "Not scheduled"
                } else if ready_num < desired {
                    "Degraded"
                } else {
                    "Running"
                };

                unified.push(serde_json::json!({
                    "name": name,
                    "namespace": namespace,
                    "kind": "DaemonSet",
                    "ready": ready_str,
                    "status": status,
                    "restarts": serde_json::Value::Null,
                    "cpu": serde_json::Value::Null,
                    "memory": serde_json::Value::Null,
                    "age": age,
                    "createdAt": created_at,
                    "image": serde_json::Value::Null,
                }));
            }
        }

        // 4. Pods
        if let Some(items) =
            resource_cache.get(&(ctx.to_string(), ns.to_string(), "pods".to_string()))
        {
            for it in items {
                let name = it.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let namespace = it.get("namespace").and_then(|v| v.as_str()).unwrap_or(ns);
                let phase = it
                    .get("phase")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Unknown");
                let ready = it.get("ready").and_then(|v| v.as_str()).unwrap_or("0/0");
                let restarts = it.get("restarts").and_then(|v| v.as_i64()).unwrap_or(0);
                let waiting_reason = it
                    .get("waitingReason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let age = it.get("age").and_then(|v| v.as_str()).unwrap_or("");
                let created_at = it.get("createdAt").and_then(|v| v.as_str()).unwrap_or("");
                let image = it.get("image").and_then(|v| v.as_str()).unwrap_or("");
                let cpu = it.get("cpu").cloned().unwrap_or(serde_json::Value::Null);
                let memory = it.get("memory").cloned().unwrap_or(serde_json::Value::Null);

                let status = match it.get("status").and_then(|v| v.as_str()) {
                    Some(word) if !word.is_empty() => word.to_string(),
                    _ if phase == "Succeeded" || phase == "Failed" => phase.to_string(),
                    _ if !waiting_reason.is_empty() => waiting_reason.to_string(),
                    _ => phase.to_string(),
                };

                unified.push(serde_json::json!({
                    "name": name,
                    "namespace": namespace,
                    "kind": "Pod",
                    "ready": ready,
                    "status": status,
                    "restarts": restarts,
                    "cpu": cpu,
                    "memory": memory,
                    "age": age,
                    "createdAt": created_at,
                    "image": if image.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(image.to_string()) },
                }));
            }
        }

        // 5. CronJobs
        if let Some(items) =
            resource_cache.get(&(ctx.to_string(), ns.to_string(), "cronjobs".to_string()))
        {
            for it in items {
                let name = it.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let namespace = it.get("namespace").and_then(|v| v.as_str()).unwrap_or(ns);
                let suspended = it
                    .get("suspended")
                    .and_then(|v| v.as_bool())
                    .or_else(|| it.get("suspend").and_then(|v| v.as_bool()))
                    .unwrap_or(false);
                let age = it.get("age").and_then(|v| v.as_str()).unwrap_or("");
                let created_at = it.get("createdAt").and_then(|v| v.as_str()).unwrap_or("");

                let status = if suspended { "Suspended" } else { "Active" };

                unified.push(serde_json::json!({
                    "name": name,
                    "namespace": namespace,
                    "kind": "CronJob",
                    "ready": "—",
                    "status": status,
                    "restarts": serde_json::Value::Null,
                    "cpu": serde_json::Value::Null,
                    "memory": serde_json::Value::Null,
                    "age": age,
                    "createdAt": created_at,
                    "image": serde_json::Value::Null,
                }));
            }
        }

        unified.sort_by(|a, b| {
            let ns_a = a.get("namespace").and_then(|v| v.as_str()).unwrap_or("");
            let ns_b = b.get("namespace").and_then(|v| v.as_str()).unwrap_or("");
            let cmp = ns_a.cmp(ns_b);
            if cmp != std::cmp::Ordering::Equal {
                return cmp;
            }
            let name_a = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let name_b = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
            name_a.cmp(name_b)
        });

        let has_any_cache = [
            "deployments",
            "statefulsets",
            "daemonsets",
            "pods",
            "cronjobs",
        ]
        .iter()
        .any(|k| resource_cache.contains_key(&(ctx.to_string(), ns.to_string(), k.to_string())));

        (unified, has_any_cache)
    }

    pub fn rebuild_workloads_table(&mut self) {
        let (unified, has_any_cache) = Self::rebuild_workloads_data(
            &self.resource_cache,
            &self.active_context,
            &self.active_namespace,
        );

        if let ActiveView::Table(table) = &mut self.active_view {
            if table.kind == ResourceKind::Workloads {
                if !has_any_cache {
                    table.is_loading = true;
                    table.raw_items.clear();
                    table.filtered_indices.clear();
                } else {
                    table.set_items(unified, &self.filter_buffer);
                    table.is_loading = false;
                }
            }
        }
    }

    pub fn rebuild_workloads_table_into(
        resource_cache: &std::collections::HashMap<
            (String, String, String),
            Vec<serde_json::Value>,
        >,
        ctx: &str,
        ns: &str,
        filter: &str,
        table: &mut crate::views::resource_table::ResourceTableState,
    ) {
        let (unified, has_any_cache) = Self::rebuild_workloads_data(resource_cache, ctx, ns);
        if !has_any_cache {
            table.is_loading = true;
            table.raw_items.clear();
            table.filtered_indices.clear();
        } else {
            table.set_items(unified, filter);
            table.is_loading = false;
        }
    }

    pub fn refresh_node_metrics(&self) {
        self.refresh_node_metrics_for(self.active_context.clone());
    }

    /// Ask `ctx` for its node metrics; the reply names `ctx`.
    pub fn refresh_node_metrics_for(&self, ctx: String) {
        let event_tx = self.event_tx.clone();
        let cache = self.client_cache.clone();

        tokio::spawn(async move {
            if let Ok(metrics) = srelens_kube::metrics::fetch_node_metrics(cache, &ctx).await {
                if let Ok(json_str) = serde_json::to_string(&metrics) {
                    let _ = event_tx.send(crate::event::AppEvent::ActionResult {
                        title: format!("node_metrics_updated:{}", ctx),
                        result: Ok(json_str),
                    });
                }
            }
        });
    }

    pub fn handle_node_metrics_update(&mut self, payload: &str) {
        self.handle_node_metrics_update_for_context(None, payload);
    }

    pub fn handle_node_metrics_update_for_context(&mut self, ctx: Option<&str>, payload: &str) {
        let metrics: Vec<srelens_kube::metrics::NodeMetric> = match serde_json::from_str(payload) {
            Ok(m) => m,
            Err(_) => return,
        };

        if metrics.is_empty() {
            return;
        }

        let target_ctx = ctx.unwrap_or(&self.active_context);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        if target_ctx == self.active_context {
            for m in &metrics {
                let sample = srelens_kube::metrics::MetricSample {
                    timestamp_epoch_ms: now_ms,
                    cpu_millicores: m.cpu_millicores.max(0) as u64,
                    memory_mib: m.memory_mib.max(0) as u64,
                };
                let history = self
                    .node_metrics_history
                    .entry(m.name.clone())
                    .or_insert_with(std::collections::VecDeque::new);
                history.push_back(sample);
                if history.len() > 720 {
                    history.pop_front();
                }
            }

            // If viewing NodeInspector, update its history:
            if let ActiveView::NodeInspector(ref mut ni) = self.active_view {
                if let Some(hist) = self.node_metrics_history.get(&ni.node_name) {
                    let cpu: Vec<u64> = hist.iter().map(|s| s.cpu_millicores).collect();
                    let mem: Vec<u64> = hist.iter().map(|s| s.memory_mib).collect();
                    ni.update_metrics_history(&cpu, &mem);
                }
            }

            // If MetricsTimeline modal is open for a Node, update its samples!
            if let Some(Modal::MetricsTimeline(ref mut panel)) = self.modal {
                if panel.target_kind == "Node" {
                    if let Some(hist) = self.node_metrics_history.get(&panel.target_name) {
                        panel.update_samples(&hist.iter().cloned().collect::<Vec<_>>());
                    }
                }
            }

            self.refresh_top_view_data();
        } else if let Some(mux) = &mut self.mux_state {
            if let Some(inactive) = &mut mux.inactive_pane {
                if inactive.context == target_ctx {
                    for m in &metrics {
                        let sample = srelens_kube::metrics::MetricSample {
                            timestamp_epoch_ms: now_ms,
                            cpu_millicores: m.cpu_millicores.max(0) as u64,
                            memory_mib: m.memory_mib.max(0) as u64,
                        };
                        let history = inactive
                            .node_metrics_history
                            .entry(m.name.clone())
                            .or_insert_with(std::collections::VecDeque::new);
                        history.push_back(sample);
                        if history.len() > 720 {
                            history.pop_front();
                        }
                    }

                    if let ActiveView::NodeInspector(ref mut ni) = inactive.active_view {
                        if let Some(hist) = inactive.node_metrics_history.get(&ni.node_name) {
                            let cpu: Vec<u64> = hist.iter().map(|s| s.cpu_millicores).collect();
                            let mem: Vec<u64> = hist.iter().map(|s| s.memory_mib).collect();
                            ni.update_metrics_history(&cpu, &mem);
                        }
                    }

                    if let ActiveView::Top(top) = &mut inactive.active_view {
                        let (pods, nodes) = Self::build_top_rows_for(
                            &self.resource_cache,
                            &inactive.context,
                            &inactive.namespace,
                            &inactive.pod_metrics_history,
                            &inactive.node_metrics_history,
                        );
                        top.set_data(pods, nodes);
                    }
                }
            }
        }
    }

    pub fn refresh_cluster_info(&self) {
        let context = self.active_context.clone();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();

        tokio::spawn(async move {
            match cache.get(&context).await {
                Ok(client) => match client.apiserver_version().await {
                    Ok(v) => {
                        let version = v.git_version;
                        let node_count =
                            kube::Api::<k8s_openapi::api::core::v1::Node>::all(client.clone())
                                .list_metadata(&kube::api::ListParams::default())
                                .await
                                .map(|list| list.items.len())
                                .unwrap_or(0);

                        let pod_count =
                            kube::Api::<k8s_openapi::api::core::v1::Pod>::all(client.clone())
                                .list_metadata(&kube::api::ListParams::default())
                                .await
                                .map(|list| list.items.len())
                                .unwrap_or(0);

                        let _ = event_tx.send(AppEvent::ActionResult {
                            title: format!("cluster_info_updated:{}", context),
                            result: Ok(format!("{}|{}|{}", version, node_count, pod_count)),
                        });
                    }
                    Err(err) => {
                        let _ = event_tx.send(AppEvent::ActionResult {
                            title: format!("cluster_info_failed:{}", context),
                            result: Err(err.to_string()),
                        });
                    }
                },
                Err(err) => {
                    let _ = event_tx.send(AppEvent::ActionResult {
                        title: format!("cluster_info_failed:{}", context),
                        result: Err(err.to_string()),
                    });
                }
            }
        });
    }

    pub fn refresh_crds(&self) {
        let ctx = self.active_context.clone();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();

        tokio::spawn(async move {
            let fetch = async {
                let client = cache.get(&ctx).await.map_err(|e| e.to_string())?;
                let gvk = kube::core::GroupVersionKind::gvk(
                    "apiextensions.k8s.io",
                    "v1",
                    "CustomResourceDefinition",
                );
                let ar = kube::core::ApiResource::from_gvk(&gvk);
                let api: kube::Api<kube::core::DynamicObject> = kube::Api::all_with(client, &ar);
                let list = api
                    .list(&kube::api::ListParams::default())
                    .await
                    .map_err(|e| e.to_string())?;
                let mut crds = Vec::new();
                for o in list.items {
                    let spec = &o.data["spec"];
                    let group = spec["group"].as_str().unwrap_or_default().to_string();
                    let kind = spec["names"]["kind"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let plural = spec["names"]["plural"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let singular = spec["names"]["singular"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let namespaced = spec["scope"].as_str().unwrap_or("Namespaced") == "Namespaced";
                    let short_names: Vec<String> = spec["names"]["shortNames"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();

                    let (version, printer_columns) = spec["versions"]
                        .as_array()
                        .and_then(|vs| {
                            let ver_obj = vs
                                .iter()
                                .find(|v| v["storage"].as_bool().unwrap_or(false))
                                .or_else(|| {
                                    vs.iter().find(|v| v["served"].as_bool().unwrap_or(false))
                                })?;
                            let ver_name = ver_obj["name"].as_str()?.to_string();
                            let cols = ver_obj["additionalPrinterColumns"]
                                .as_array()
                                .or_else(|| spec["additionalPrinterColumns"].as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|col| {
                                            Some(crate::commands::PrinterColumn {
                                                name: col["name"].as_str()?.to_string(),
                                                json_path: col["jsonPath"].as_str()?.to_string(),
                                                col_type: col["type"]
                                                    .as_str()
                                                    .unwrap_or("string")
                                                    .to_string(),
                                                priority: col["priority"].as_i64().unwrap_or(0)
                                                    as i32,
                                                description: col["description"]
                                                    .as_str()
                                                    .map(String::from),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            Some((ver_name, cols))
                        })
                        .unwrap_or_else(|| ("v1".to_string(), Vec::new()));

                    let iso = srelens_kube::creation_timestamp_iso(
                        o.metadata.creation_timestamp.as_ref(),
                    );
                    let created_at = if iso.is_empty() { None } else { Some(iso) };

                    if !group.is_empty() && !kind.is_empty() && !plural.is_empty() {
                        crds.push(CrdMeta {
                            crd_name: o.metadata.name.unwrap_or_default(),
                            group,
                            version,
                            kind,
                            plural,
                            singular,
                            namespaced,
                            short_names,
                            printer_columns,
                            created_at,
                        });
                    }
                }
                Ok::<Vec<CrdMeta>, String>(crds)
            };

            match tokio::time::timeout(std::time::Duration::from_secs(15), fetch).await {
                Ok(Ok(crds)) => {
                    crate::commands::save_cached_crds(&ctx, &crds);
                    if let Ok(json_str) = serde_json::to_string(&crds) {
                        let _ = event_tx.send(AppEvent::ActionResult {
                            title: format!("crds_updated:{}", ctx),
                            result: Ok(json_str),
                        });
                    }
                }
                Ok(Err(err)) => {
                    let _ = event_tx.send(AppEvent::ActionResult {
                        title: format!("crds_failed:{}", ctx),
                        result: Err(err),
                    });
                }
                Err(_) => {
                    let _ = event_tx.send(AppEvent::ActionResult {
                        title: format!("crds_failed:{}", ctx),
                        result: Err("CRD discovery timed out after 15s".to_string()),
                    });
                }
            }
        });
    }

    pub fn crds_to_table_items_from(crds: &[CrdMeta]) -> Vec<serde_json::Value> {
        crds.iter()
            .map(|c| {
                let age = if let Some(ts) = &c.created_at {
                    if let Ok(parsed_ts) = ts.parse::<srelens_kube::k8s_openapi::jiff::Timestamp>()
                    {
                        srelens_kube::humanize_age(Some(
                            &srelens_kube::k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
                                parsed_ts,
                            ),
                        ))
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                serde_json::json!({
                    "name": c.crd_name,
                    "group": c.group,
                    "version": c.version,
                    "scope": if c.namespaced { "Namespaced" } else { "Cluster" },
                    "age": age,
                    "createdAt": c.created_at.clone().unwrap_or_default(),
                    "kind": c.kind,
                    "plural": c.plural,
                })
            })
            .collect()
    }

    pub fn crds_to_table_items(&self) -> Vec<serde_json::Value> {
        Self::crds_to_table_items_from(&self.crds)
    }

    pub fn handle_crds_update(&mut self, json_str: &str) {
        self.handle_crds_update_for_context(None, json_str);
    }

    pub fn handle_crds_update_for_context(&mut self, ctx: Option<&str>, json_str: &str) {
        if let Ok(crds) = serde_json::from_str::<Vec<CrdMeta>>(json_str) {
            let target_ctx = ctx.unwrap_or(&self.active_context);
            crate::commands::save_cached_crds(target_ctx, &crds);
            if target_ctx == self.active_context {
                self.crds = crds;

                let is_crd_view = matches!(self.active_view, ActiveView::Table(ref table) if table.kind == ResourceKind::CustomResourceDefinitions);
                if is_crd_view {
                    let items = self.crds_to_table_items();
                    if let ActiveView::Table(ref mut table) = self.active_view {
                        table.set_items(items, &self.filter_buffer);
                        table.is_loading = false;
                    }
                }
            } else if let Some(mux) = &mut self.mux_state {
                if let Some(inactive) = &mut mux.inactive_pane {
                    if inactive.context == target_ctx {
                        inactive.crds = crds;
                        if let ActiveView::Table(ref mut table) = inactive.active_view {
                            if table.kind == ResourceKind::CustomResourceDefinitions {
                                let items = Self::crds_to_table_items_from(&inactive.crds);
                                table.set_items(items, &inactive.filter_buffer);
                                table.is_loading = false;
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn handle_crds_failed(&mut self, err: &str) {
        self.handle_crds_failed_for_context(None, err);
    }

    pub fn handle_crds_failed_for_context(&mut self, ctx: Option<&str>, err: &str) {
        let target_ctx = ctx.unwrap_or(&self.active_context);
        if target_ctx == self.active_context {
            if let ActiveView::Table(ref mut table) = self.active_view {
                if table.kind == ResourceKind::CustomResourceDefinitions {
                    table.is_loading = false;
                    self.set_toast(
                        format!("Failed to load CRDs: {}", err),
                        Theme::status_error(),
                    );
                }
            }
        } else if let Some(mux) = &mut self.mux_state {
            if let Some(inactive) = &mut mux.inactive_pane {
                if inactive.context == target_ctx {
                    if let ActiveView::Table(ref mut table) = inactive.active_view {
                        if table.kind == ResourceKind::CustomResourceDefinitions {
                            table.is_loading = false;
                        }
                    }
                }
            }
        }
    }

    /// A list of `title`'s custom resource for the focused pane.
    pub fn handle_crd_instances_update(&mut self, title: &str, json_str: &str) {
        let crd_identifier = title.strip_prefix("crd_instances:").unwrap_or(title);
        let (ctx, ns) = (self.active_context.clone(), self.active_namespace.clone());
        self.handle_crd_instances_update_for(&ctx, &ns, crd_identifier, json_str);
    }

    /// A list of `crd_identifier`'s instances that `fetch_crd_instances` read
    /// on `context` and `namespace`. It is cached for that context and shown
    /// in the pane showing it, even one `:mux` parked while it was in flight.
    pub fn handle_crd_instances_update_for(
        &mut self,
        context: &str,
        namespace: &str,
        crd_identifier: &str,
        json_str: &str,
    ) {
        let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(json_str) else {
            return;
        };
        let discovered = self.pane_for_context(context).and_then(|(_, crds, _)| {
            crds.iter()
                .find(|c| c.crd_name == crd_identifier)
                .or_else(|| {
                    crds.iter()
                        .find(|c| c.kind == crd_identifier || c.plural == crd_identifier)
                })
                .cloned()
        });
        // Cache under the scope `restart_active_watch` reads: a cluster-
        // scoped CRD's list belongs to no namespace. Keyed by the active
        // namespace instead, it was never found again, and a table shown
        // after an apply sat on Loading.
        let cluster_scoped = discovered.as_ref().is_some_and(|c| !c.namespaced);
        let ns = if cluster_scoped {
            String::new()
        } else {
            namespace.to_string()
        };
        let ctx = context.to_string();
        self.resource_cache.insert(
            (ctx.clone(), ns.clone(), crd_identifier.to_string()),
            items.clone(),
        );
        if let Some(ref d) = discovered {
            self.resource_cache
                .insert((ctx.clone(), ns.clone(), d.crd_name.clone()), items.clone());
            self.resource_cache
                .insert((ctx.clone(), ns.clone(), d.kind.clone()), items.clone());
            self.resource_cache
                .insert((ctx.clone(), ns.clone(), d.plural.clone()), items.clone());
        }

        // Rows read from a namespace the pane has since left are cached above
        // for that namespace, but must not stand in for the one it shows now.
        let shown_ns = self.namespace_for_context(context).map(str::to_owned);
        if let Some((ActiveView::Table(table), _, filter)) = self.pane_for_context(context) {
            if let ResourceKind::CustomResource(crd) = &mut table.kind {
                let matches_table = crd.crd_name == crd_identifier
                    || (discovered
                        .as_ref()
                        .is_some_and(|d| d.crd_name == crd.crd_name))
                    || crd.kind == crd_identifier
                    || crd.plural == crd_identifier;
                let current = !crd.namespaced || shown_ns.as_deref() == Some(namespace);
                if matches_table && current {
                    if crd.printer_columns.is_empty() {
                        if let Some(ref d) = discovered {
                            crd.printer_columns = d.printer_columns.clone();
                            table.columns =
                                crate::views::resource_table::default_columns_for_kind(&table.kind);
                        }
                    }
                    table.set_items(items, filter);
                    table.is_loading = false;
                    table.error = None;
                }
            }
        }
    }

    /// A failed list of `title`'s custom resource for the focused pane.
    pub fn handle_crd_instances_failed(&mut self, title: &str, err: &str) {
        let crd_identifier = title
            .strip_prefix("crd_instances_failed:")
            .or_else(|| title.strip_prefix("crd_instances:"))
            .unwrap_or(title);
        let ctx = self.active_context.clone();
        let ns = self.active_namespace.clone();
        self.handle_crd_instances_failed_for(&ctx, &ns, crd_identifier, err);
    }

    /// A failed list of `crd_identifier` in `namespace` on `context`: the
    /// table of the pane showing it keeps the error, as a failed watch does,
    /// so a parked pane shows it on return and no pane passes old rows off as
    /// current. The focused pane also toasts it. A failure for a namespace
    /// the pane has since left is not its table's, and is dropped.
    pub fn handle_crd_instances_failed_for(
        &mut self,
        context: &str,
        namespace: &str,
        crd_identifier: &str,
        err: &str,
    ) {
        let focused = self.active_context == context;
        // A failure for a namespace the pane has since left is not the
        // table's: setting it would clear the rows it shows now.
        let shown_ns = self.namespace_for_context(context).map(str::to_owned);
        let mut toast_kind = None;
        if let Some((ActiveView::Table(table), _, _)) = self.pane_for_context(context) {
            if let ResourceKind::CustomResource(crd) = &table.kind {
                if (crd.crd_name == crd_identifier
                    || crd.kind == crd_identifier
                    || crd.plural == crd_identifier)
                    && (!crd.namespaced || shown_ns.as_deref() == Some(namespace))
                {
                    toast_kind = Some(crd.kind.clone());
                    table.set_error(err.to_string());
                }
            }
        }
        if let Some(kind) = toast_kind.filter(|_| focused) {
            self.set_toast(
                format!("Failed to list {}: {}", kind, err),
                Theme::status_error(),
            );
        }
    }

    pub fn handle_yaml_applied(&mut self, title: &str, msg: &str) {
        let (mut kind, mut ns) = if let Some(stripped) = title.strip_prefix("yaml_applied:") {
            let parts: Vec<&str> = stripped.split(':').collect();
            let k = parts.first().unwrap_or(&"").to_string();
            let n = parts.get(1).unwrap_or(&"").to_string();
            (k, n)
        } else {
            (String::new(), String::new())
        };

        if let ActiveView::Yaml(yaml) = &mut self.active_view {
            yaml.commit_content(yaml.yaml_content.clone());
            if kind.is_empty() {
                kind = yaml.resource_kind.clone();
            }
            if ns.is_empty() {
                ns = yaml.namespace.clone().unwrap_or_default();
            }
        }

        self.invalidate_resource_cache_for(&kind, &ns);
        self.set_toast(msg.to_string(), Theme::status_ok());
    }

    /// Invalidate the cached lists an apply changed: one `(kind, namespace)`
    /// per applied document, in that document's own namespace. See
    /// `applied_document_scopes`.
    pub fn invalidate_applied_documents(
        &mut self,
        docs: &[serde_json::Value],
        fallback_ns: Option<&str>,
        results: &[srelens_kube::manifest::ApplyDoc],
    ) {
        for (kind, ns) in applied_document_scopes(docs, fallback_ns, results) {
            self.invalidate_resource_cache_for(&kind, &ns);
        }
    }

    pub fn invalidate_resource_cache_for(&mut self, kind: &str, ns: &str) {
        if kind.is_empty() {
            return;
        }
        let ctx = self.active_context.clone();
        let candidate_namespaces = [ns.to_string(), self.active_namespace.clone(), String::new()];
        let crd_match = self
            .crds
            .iter()
            .find(|c| c.kind.eq_ignore_ascii_case(kind) || c.plural.eq_ignore_ascii_case(kind))
            .cloned();

        for c_ns in &candidate_namespaces {
            self.resource_cache
                .remove(&(ctx.clone(), c_ns.clone(), kind.to_string()));
            if let Some(ref crd) = crd_match {
                self.resource_cache
                    .remove(&(ctx.clone(), c_ns.clone(), crd.crd_name.clone()));
                self.resource_cache
                    .remove(&(ctx.clone(), c_ns.clone(), crd.plural.clone()));
            }
        }

        if let Some(crd) = crd_match {
            self.fetch_crd_instances(crd);
        }
    }

    pub fn handle_yaml_partial_applied(&mut self, applied_summary: &str, error_summary: &str) {
        if let ActiveView::Yaml(yaml) = &mut self.active_view {
            yaml.commit_content(yaml.yaml_content.clone());
        }
        self.set_toast(
            format!(
                "Partial apply: updated {}; failed {}",
                applied_summary, error_summary
            ),
            Theme::status_error(),
        );
    }

    /// When the YAML view holds no manifest because the fetch failed, say
    /// why and return true: the caller must not open `$EDITOR` on it.
    pub fn refuse_edit_without_manifest(&mut self) -> bool {
        let reason = match &self.active_view {
            ActiveView::Yaml(yaml) => yaml.load_error.as_ref().map(|reason| {
                format!(
                    "Can't edit {}/{}: {}",
                    yaml.resource_kind,
                    yaml.resource_name,
                    reason.replace('\n', " ")
                )
            }),
            _ => None,
        };
        match reason {
            Some(msg) => {
                self.set_toast(msg, Theme::status_error());
                true
            }
            None => false,
        }
    }

    pub fn handle_yaml_error(&mut self, err: &str) {
        if let ActiveView::Yaml(yaml) = &mut self.active_view {
            yaml.revert_content();
        }
        self.set_toast(
            format!("Apply failed (reverted): {}", err),
            Theme::status_error(),
        );
    }

    pub fn spawn_update_check(&self) {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let event_tx = self.event_tx.clone();
        let current_version = env!("CARGO_PKG_VERSION").to_string();
        tokio::task::spawn_blocking(move || {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let channel = crate::self_update::Channel::of_version(&current_version);
                let exe =
                    std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("srectl"));
                let target = crate::self_update::installed_path(&exe);

                let client = match reqwest::blocking::Client::builder()
                    .user_agent(format!("srectl/{}", current_version))
                    .timeout(std::time::Duration::from_secs(5))
                    .build()
                {
                    Ok(c) => c,
                    Err(_) => return,
                };

                let fetch = |url: &str| -> Result<Vec<u8>, crate::self_update::UpdateError> {
                    let response = client
                        .get(url)
                        .send()
                        .map_err(|e| crate::self_update::UpdateError::Download(e.to_string()))?;
                    if !response.status().is_success() {
                        return Err(crate::self_update::UpdateError::Download(format!(
                            "{} for {url}",
                            response.status()
                        )));
                    }
                    response
                        .bytes()
                        .map(|b| b.to_vec())
                        .map_err(|e| crate::self_update::UpdateError::Download(e.to_string()))
                };

                if let Ok(crate::self_update::Check::Available(plan)) =
                    crate::self_update::plan(&current_version, channel, false, target, &fetch)
                {
                    let _ = event_tx.send(crate::event::AppEvent::ActionResult {
                        title: "update_available".to_string(),
                        result: Ok(plan.latest),
                    });
                }
            }));
        });
    }

    pub fn handle_update_available(&mut self, version: &str) {
        self.tui_config.update_available = Some(version.to_string());
        if let Some(Modal::FeatureBanner {
            ref mut update_available,
            ..
        }) = self.modal
        {
            *update_available = Some(version.to_string());
        }
        self.set_toast(
            format!("▲ Update available: {} (run 'srectl update')", version),
            Theme::status_warn(),
        );
    }

    pub fn handle_cluster_info_update(&mut self, payload: &str) {
        self.handle_cluster_info_update_for_context(None, payload);
    }

    pub fn handle_cluster_info_update_for_context(&mut self, ctx: Option<&str>, payload: &str) {
        let parts: Vec<&str> = payload.split('|').collect();
        if parts.len() == 3 {
            let target_ctx = ctx.unwrap_or(&self.active_context);
            let version = parts[0].to_string();
            let node_count = parts[1].parse().unwrap_or(0);
            let pod_count = parts[2].parse().unwrap_or(0);

            if target_ctx == self.active_context {
                self.cluster_version = version;
                self.node_count = node_count;
                self.pod_count = pod_count;
                if self.cluster_version != "unknown" && !self.cluster_version.is_empty() {
                    self.is_connected = true;
                    self.cluster_unreachable = false;
                }

                if let ActiveView::Overview(ov) = &mut self.active_view {
                    ov.data.context_name = self.active_context.clone();
                    ov.data.cluster_name = self.cluster_name.clone();
                    ov.data.server_url = self.server_url.clone();
                    ov.data.k8s_version = self.cluster_version.clone();
                    ov.data.is_reachable = true;
                    if ov.data.node_count == 0 {
                        ov.data.node_count = self.node_count;
                    }
                    if ov.data.total_pods == 0 {
                        ov.data.total_pods = self.pod_count;
                    }
                }
            } else if let Some(mux) = &mut self.mux_state {
                if let Some(inactive) = &mut mux.inactive_pane {
                    if inactive.context == target_ctx {
                        inactive.cluster_version = version;
                        inactive.node_count = node_count;
                        inactive.pod_count = pod_count;
                        if inactive.cluster_version != "unknown"
                            && !inactive.cluster_version.is_empty()
                        {
                            inactive.is_connected = true;
                            inactive.cluster_unreachable = false;
                        }
                        if let ActiveView::Overview(ov) = &mut inactive.active_view {
                            ov.data.context_name = inactive.context.clone();
                            ov.data.cluster_name = inactive.cluster_name.clone();
                            ov.data.server_url = inactive.server_url.clone();
                            ov.data.k8s_version = inactive.cluster_version.clone();
                            ov.data.is_reachable = true;
                            if ov.data.node_count == 0 {
                                ov.data.node_count = inactive.node_count;
                            }
                            if ov.data.total_pods == 0 {
                                ov.data.total_pods = inactive.pod_count;
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn handle_cluster_info_failure(&mut self, err: &str) {
        self.handle_cluster_info_failure_for_context(None, err);
    }

    pub fn handle_cluster_info_failure_for_context(&mut self, ctx: Option<&str>, _err: &str) {
        let target_ctx = ctx.unwrap_or(&self.active_context);
        if target_ctx == self.active_context {
            self.is_connected = false;
            if self.connection_attempt_start.elapsed() >= Duration::from_secs(8) {
                self.cluster_unreachable = true;
                if let ActiveView::Table(table) = &mut self.active_view {
                    if table.raw_items.is_empty() {
                        table.is_loading = false;
                    }
                }
                self.offer_context_picker_when_unreachable();
            }
        } else if let Some(mux) = &mut self.mux_state {
            if let Some(inactive) = &mut mux.inactive_pane {
                if inactive.context == target_ctx {
                    inactive.is_connected = false;
                    if inactive.connection_attempt_start.elapsed() >= Duration::from_secs(8) {
                        inactive.cluster_unreachable = true;
                        if let ActiveView::Table(table) = &mut inactive.active_view {
                            if table.raw_items.is_empty() {
                                table.is_loading = false;
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn handle_cluster_overview_update(&mut self, payload: &str) {
        if let Ok(data) =
            serde_json::from_str::<crate::views::overview_view::ClusterOverviewData>(payload)
        {
            if data.context_name == self.active_context {
                self.cluster_version = data.k8s_version.clone();
                self.node_count = data.node_count;
                self.pod_count = data.total_pods;
                self.is_connected = data.is_reachable;
                if data.is_reachable {
                    self.cluster_unreachable = false;
                }
                if let ActiveView::Overview(ov) = &mut self.active_view {
                    ov.set_data(data.clone());
                }
                self.cluster_overview_data = Some(data);
            } else if let Some(mux) = &mut self.mux_state {
                if let Some(inactive) = &mut mux.inactive_pane {
                    if inactive.context == data.context_name {
                        inactive.cluster_version = data.k8s_version.clone();
                        inactive.node_count = data.node_count;
                        inactive.pod_count = data.total_pods;
                        inactive.is_connected = data.is_reachable;
                        if data.is_reachable {
                            inactive.cluster_unreachable = false;
                        }
                        if let ActiveView::Overview(ov) = &mut inactive.active_view {
                            ov.set_data(data.clone());
                        }
                        inactive.cluster_overview_data = Some(data);
                    }
                }
            }
        }
    }
}

/// The cluster, namespace and kind of a `watch:<context>:<namespace>:<kind>`
/// channel. Read from the right: a context name may itself contain colons (an
/// EKS one is a whole ARN), a namespace or a kind cannot.
fn watch_channel_parts(channel: &str) -> Option<(&str, &str, &str)> {
    let (rest, kind) = channel.strip_prefix("watch:")?.rsplit_once(':')?;
    let (ctx, ns) = rest.rsplit_once(':')?;
    Some((ctx, ns, kind))
}

fn is_physical_gpu_key(k: &str) -> bool {
    let lower = k.to_lowercase();
    (lower == "nvidia.com/gpu"
        || lower == "amd.com/gpu"
        || lower == "intel.com/gpu"
        || lower.ends_with("/gpu"))
        && !lower.contains("mem")
        && !lower.contains("core")
        && !lower.contains("vgpu")
}

fn is_gpu_memory_key(k: &str) -> bool {
    let lower = k.to_lowercase();
    lower.contains("gpu") && (lower.contains("mem") || lower.contains("vram"))
}

fn parse_gpu_mem_mib(s: &str) -> i64 {
    let s = s.trim();
    let num = |suffix: &str| {
        s.trim_end_matches(suffix)
            .trim()
            .parse::<f64>()
            .unwrap_or(0.0)
    };
    if s.ends_with("Ki") || s.ends_with("ki") || s.ends_with('k') || s.ends_with('K') {
        (num("Ki").max(num("ki")).max(num("k")).max(num("K")) / 1024.0) as i64
    } else if s.ends_with("Mi") || s.ends_with("mi") || s.ends_with('m') || s.ends_with('M') {
        num("Mi").max(num("mi")).max(num("m")).max(num("M")) as i64
    } else if s.ends_with("Gi") || s.ends_with("gi") || s.ends_with('g') || s.ends_with('G') {
        (num("Gi").max(num("gi")).max(num("g")).max(num("G")) * 1024.0) as i64
    } else if s.ends_with("Ti") || s.ends_with("ti") || s.ends_with('t') || s.ends_with('T') {
        (num("Ti").max(num("ti")).max(num("t")).max(num("T")) * 1024.0 * 1024.0) as i64
    } else if let Ok(val) = s.parse::<i64>() {
        if val > 100_000_000 {
            val / (1024 * 1024)
        } else {
            val
        }
    } else {
        0
    }
}

impl App {
    pub fn refresh_cluster_overview(&self) {
        let context = self.active_context.clone();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        let cluster_name = self.cluster_name.clone();
        let server_url = self.server_url.clone();

        tokio::spawn(async move {
            let client = match cache.get(&context).await {
                Ok(c) => c,
                Err(_) => {
                    let data = crate::views::overview_view::ClusterOverviewData {
                        context_name: context,
                        cluster_name,
                        server_url,
                        k8s_version: String::new(),
                        is_reachable: false,
                        node_count: 0,
                        ready_nodes: 0,
                        total_pods: 0,
                        running_pods: 0,
                        pending_pods: 0,
                        failed_pods: 0,
                        total_cpu_millicores: 0,
                        used_cpu_millicores: 0,
                        total_mem_mib: 0,
                        used_mem_mib: 0,
                        total_gpus: 0,
                        allocated_gpus: 0,
                        total_gpu_mem_mib: 0,
                        used_gpu_mem_mib: 0,
                    };
                    if let Ok(ser) = serde_json::to_string(&data) {
                        let _ = event_tx.send(AppEvent::ActionResult {
                            title: "cluster_overview_updated".to_string(),
                            result: Ok(ser),
                        });
                    }
                    return;
                }
            };

            let apiserver_res = client.apiserver_version().await;
            let is_reachable = apiserver_res.is_ok();
            let k8s_version = apiserver_res
                .map(|v| v.git_version)
                .unwrap_or_else(|_| "unknown".to_string());

            let mut data = crate::views::overview_view::ClusterOverviewData {
                context_name: context.clone(),
                cluster_name: cluster_name.clone(),
                server_url: server_url.clone(),
                k8s_version,
                is_reachable,
                node_count: 0,
                ready_nodes: 0,
                total_pods: 0,
                running_pods: 0,
                pending_pods: 0,
                failed_pods: 0,
                total_cpu_millicores: 0,
                used_cpu_millicores: 0,
                total_mem_mib: 0,
                used_mem_mib: 0,
                total_gpus: 0,
                allocated_gpus: 0,
                total_gpu_mem_mib: 0,
                used_gpu_mem_mib: 0,
            };

            // Fetch Nodes
            let node_api = kube::Api::<k8s_openapi::api::core::v1::Node>::all(client.clone());
            if let Ok(nodes) = node_api.list(&kube::api::ListParams::default()).await {
                data.node_count = nodes.items.len();
                for node in nodes.items {
                    let summary = srelens_kube::nodes::summarise(node.clone());
                    if summary.status == "Ready" {
                        data.ready_nodes += 1;
                    }
                    data.total_cpu_millicores += summary.allocatable_cpu_millicores;
                    data.total_mem_mib += summary.allocatable_memory_mib;

                    if let Some(status) = &node.status {
                        if let Some(alloc) = &status.allocatable {
                            for (k, v) in alloc {
                                if is_physical_gpu_key(k) {
                                    if let Ok(count) = v.0.parse::<usize>() {
                                        data.total_gpus += count;
                                    }
                                } else if is_gpu_memory_key(k) {
                                    data.total_gpu_mem_mib += parse_gpu_mem_mib(&v.0);
                                }
                            }
                        }
                    }
                }
            }

            // Check NodeMetrics (if metrics-server is available)
            let gvk = kube::core::GroupVersionKind::gvk("metrics.k8s.io", "v1beta1", "NodeMetrics");
            let ar = kube::core::ApiResource::from_gvk(&gvk);
            let node_metrics_api: kube::Api<kube::core::DynamicObject> =
                kube::Api::all_with(client.clone(), &ar);
            let mut got_node_metrics = false;
            if let Ok(list) = node_metrics_api
                .list(&kube::api::ListParams::default())
                .await
            {
                if !list.items.is_empty() {
                    got_node_metrics = true;
                    for o in list.items {
                        let usage = &o.data["usage"];
                        data.used_cpu_millicores += srelens_kube::metrics::cpu_millicores(
                            usage["cpu"].as_str().unwrap_or("0"),
                        );
                        data.used_mem_mib +=
                            srelens_kube::metrics::mem_mib(usage["memory"].as_str().unwrap_or("0"));
                    }
                }
            }

            // Fetch Pods
            let pod_api = kube::Api::<k8s_openapi::api::core::v1::Pod>::all(client.clone());
            if let Ok(pods) = pod_api.list(&kube::api::ListParams::default()).await {
                data.total_pods = pods.items.len();
                let mut pod_req_cpu = 0i64;
                let mut pod_req_mem = 0i64;

                for pod in pods.items {
                    let phase = pod
                        .status
                        .as_ref()
                        .and_then(|s| s.phase.as_deref())
                        .unwrap_or("Unknown");
                    let mut is_unhealthy = false;

                    if let Some(status) = &pod.status {
                        if let Some(cs_list) = &status.container_statuses {
                            for cs in cs_list {
                                if let Some(state) = &cs.state {
                                    if let Some(waiting) = &state.waiting {
                                        let r = waiting.reason.as_deref().unwrap_or_default();
                                        if r == "CrashLoopBackOff"
                                            || r == "OOMKilled"
                                            || r == "Error"
                                            || r == "ImagePullBackOff"
                                            || r == "CreateContainerConfigError"
                                        {
                                            is_unhealthy = true;
                                            break;
                                        }
                                    }
                                    if let Some(terminated) = &state.terminated {
                                        if terminated.exit_code != 0
                                            || terminated.reason.as_deref() == Some("OOMKilled")
                                            || terminated.reason.as_deref() == Some("Error")
                                        {
                                            is_unhealthy = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if is_unhealthy || phase == "Failed" {
                        data.failed_pods += 1;
                    } else if phase == "Pending" {
                        data.pending_pods += 1;
                    } else if phase == "Running" {
                        data.running_pods += 1;
                    }

                    if let Some(spec) = &pod.spec {
                        let mut containers = spec.containers.clone();
                        if let Some(init) = &spec.init_containers {
                            containers.extend(init.clone());
                        }
                        for c in containers {
                            if let Some(res) = &c.resources {
                                if let Some(reqs) = &res.requests {
                                    if let Some(q) = reqs.get("cpu") {
                                        pod_req_cpu += srelens_kube::metrics::cpu_millicores(&q.0);
                                    }
                                    if let Some(q) = reqs.get("memory") {
                                        pod_req_mem += srelens_kube::metrics::mem_mib(&q.0);
                                    }
                                    for (k, v) in reqs {
                                        if is_physical_gpu_key(k) {
                                            if let Ok(g) = v.0.parse::<usize>() {
                                                data.allocated_gpus += g;
                                            }
                                        } else if is_gpu_memory_key(k) {
                                            data.used_gpu_mem_mib += parse_gpu_mem_mib(&v.0);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if !got_node_metrics {
                    data.used_cpu_millicores = pod_req_cpu;
                    data.used_mem_mib = pod_req_mem;
                }
            }

            if let Ok(ser) = serde_json::to_string(&data) {
                let _ = event_tx.send(AppEvent::ActionResult {
                    title: "cluster_overview_updated".to_string(),
                    result: Ok(ser),
                });
            }
        });
    }

    pub async fn switch_context(&mut self, new_context: String) {
        self.switch_context_internal(new_context, false).await;
    }

    pub async fn switch_context_forced(&mut self, new_context: String) {
        self.switch_context_internal(new_context, true).await;
    }

    async fn switch_context_internal(&mut self, new_context: String, force: bool) {
        if !force && self.active_context == new_context {
            return;
        }
        let context_changed = self.active_context != new_context;

        if let Some(mux) = &self.mux_state {
            if let Some(inactive) = &mux.inactive_pane {
                if inactive.context == new_context {
                    self.set_toast(
                        format!(
                            "Cannot switch to '{}': already open in the other pane",
                            new_context
                        ),
                        Theme::status_error(),
                    );
                    return;
                }
            }
        }

        self.stop_active_log_stream();
        if self.mux_state.is_some() {
            for ch in &self.active_watch_channels {
                self.watch_manager.stop(ch);
            }
            self.active_watch_channels.clear();
            self.active_watch_pool.clear();
            self.current_watch_channel = None;
        } else {
            self.logs_manager.shutdown_all();
            self.watch_manager.shutdown_all();
            self.active_watch_channels.clear();
            self.active_watch_pool.clear();
            self.resource_cache.clear();
            self.current_watch_channel = None;
        }

        if self.active_context != new_context {
            // 1. Save outgoing context's assistant view state into map
            let old_state = std::mem::replace(
                &mut self.assistant_state,
                AssistantViewState::for_context(&new_context),
            );
            self.assistant_states
                .insert(self.active_context.clone(), old_state);

            // 2. Switch context and namespace
            self.active_context = new_context;
            // A Helm fetch still out is for the cluster just left, and its
            // answer frees nothing (#1097), so free the guard here.
            self.helm_refreshing = false;

            // 3. Restore or initialize assistant state for the target context
            if let Some(saved_state) = self.assistant_states.remove(&self.active_context) {
                self.assistant_state = saved_state;
                self.assistant_state.caveman_level = self.ai_settings.get_caveman_level();
            } else {
                self.assistant_state = AssistantViewState::for_context(&self.active_context);
                self.assistant_state.caveman_level = self.ai_settings.get_caveman_level();
            }
        } else {
            self.assistant_state.caveman_level = self.ai_settings.get_caveman_level();
        }

        if let Some(ctx) = self.contexts.iter().find(|c| c.name == self.active_context) {
            self.cluster_name = ctx.cluster.clone();
            self.server_url = ctx.server.clone();
            if !ctx.namespace.is_empty() {
                self.active_namespace = ctx.namespace.clone();
            } else {
                self.active_namespace = String::new();
            }
        }

        if context_changed {
            self.leave_old_cluster_screens();
        }

        self.cluster_version = "Connecting...".to_string();
        self.cluster_overview_data = None;
        self.is_connected = false;
        self.connection_attempt_start = Instant::now();
        self.cluster_unreachable = false;
        if let ActiveView::Overview(ov) = &mut self.active_view {
            let mut d = crate::views::overview_view::ClusterOverviewData::default();
            d.context_name = self.active_context.clone();
            d.cluster_name = self.cluster_name.clone();
            d.server_url = self.server_url.clone();
            d.k8s_version = "Connecting...".to_string();
            d.is_reachable = true;
            ov.set_data(d);
        }
        if let ActiveView::Table(table) = &mut self.active_view {
            table.error = None;
            table.raw_items.clear();
            table.filtered_indices.clear();
            table.selected_idx = 0;
            table.scroll_offset = 0;
            table.is_loading = true;
        }
        if let ActiveView::Helm(helm) = &mut self.active_view {
            helm.releases.clear();
            helm.is_loading = true;
        }
        if matches!(self.active_view, ActiveView::Argo(_)) {
            // Keep self.argo_refreshing intact across context switches so an in-flight
            // hub fetch continues and populates the active context upon completion.
            let argo = argo_view::ArgoViewState::new();
            self.load_argo_disk_snapshot_async(&self.active_context);
            self.refresh_argo_applications();
            self.active_view = ActiveView::Argo(argo);
        }
        if let ActiveView::Changed(changed) = &mut self.active_view {
            self.changed_refreshing = false;
            changed.context = self.active_context.clone();
            changed.report = None;
            changed.error = None;
            changed.is_loading = true;
            self.refresh_changed_triage();
        }
        if matches!(self.active_view, ActiveView::Cost(_)) {
            // The dashboard follows the cluster: drop the old numbers, load these.
            self.active_view = ActiveView::Cost(cost_view::CostViewState::new(&self.active_context));
            self.sync_cost_install();
            self.reload_cost_view();
        }
        self.set_toast(
            format!("Switched to context '{}'", self.active_context),
            Theme::status_ok(),
        );
        self.refresh_cluster_info();
        self.refresh_cluster_overview();
        self.crds = crate::commands::load_cached_crds(&self.active_context);
        self.refresh_crds();
        self.namespaces.clear();
        self.namespace_discovery_error = None;
        self.refresh_namespaces();
        self.restart_active_watch().await;
    }

    /// Whether a dialog the user did not ask for may open now. Not over another
    /// dialog, not over an overlay that would keep the keys, and not while
    /// they are typing.
    fn can_open_dialog_unasked(&self) -> bool {
        self.modal.is_none()
            && !self.show_help
            && !self.show_notifications
            && self.input_mode == InputMode::Normal
    }

    /// The active context timed out and there is somewhere else to go: open
    /// the context picker once, instead of leaving the user on "Connecting..."
    /// to discover `:ctx` themselves.
    fn offer_context_picker_when_unreachable(&mut self) {
        if self.contexts.len() < 2
            || self.unreachable_offered_for.as_deref() == Some(self.active_context.as_str())
        {
            return;
        }
        // One the user opened is the offer; do not open another when it closes.
        let already_open = matches!(self.modal, Some(Modal::ContextPicker { .. }));
        if !already_open && !self.can_open_dialog_unasked() {
            return;
        }
        self.unreachable_offered_for = Some(self.active_context.clone());
        if already_open {
            return;
        }
        self.open_context_picker();
        self.set_toast(
            format!("'{}' is unreachable - pick a cluster", self.active_context),
            Theme::status_warn(),
        );
    }

    /// After a real context change, nothing on screen may still describe the
    /// cluster we left: detail views (manifest, logs, topology, ...) go back to
    /// a fresh pods table, and the history, modals and filter that pointed at
    /// the old cluster's objects are dropped. Views that reload themselves
    /// (tables, Helm, Argo, overview, changed) and the cluster-independent
    /// screens (assistant, settings, port forwards) are kept.
    fn leave_old_cluster_screens(&mut self) {
        let keeps_screen = matches!(
            self.active_view,
            ActiveView::Table(_)
                | ActiveView::Helm(_)
                | ActiveView::Argo(_)
                | ActiveView::Overview(_)
                | ActiveView::Changed(_)
                | ActiveView::Cost(_)
                | ActiveView::Assistant
                | ActiveView::Settings(_)
                | ActiveView::TuiConfig(_)
                | ActiveView::PortForwards(_)
        );
        if !keeps_screen {
            self.active_view = ActiveView::Table(crate::views::ResourceTableState::new(
                ResourceKind::Pods,
            ));
        }
        self.nav_stack.clear();
        self.filter_buffer.clear();
        self.modal = None;
    }

    pub fn set_namespace_raw(&mut self, new_namespace: String) {
        self.stop_active_log_stream();
        if matches!(self.active_view, ActiveView::Logs(_)) {
            if let Some(prev) = self.nav_stack.pop() {
                self.active_view = prev;
            } else {
                self.active_view = ActiveView::Table(crate::views::ResourceTableState::new(
                    crate::app::ResourceKind::Pods,
                ));
            }
        }
        if !new_namespace.is_empty() {
            self.last_active_namespace = new_namespace.clone();
        }
        self.active_namespace = new_namespace;
    }

    pub async fn switch_namespace(&mut self, new_namespace: String) {
        self.set_namespace_raw(new_namespace);
        let display_ns = if self.active_namespace.is_empty() {
            "all"
        } else {
            &self.active_namespace
        };
        self.set_toast(
            format!("Switched to namespace [{}]", display_ns),
            Theme::status_ok(),
        );
        self.restart_active_watch().await;
    }

    pub fn refresh_namespaces(&self) {
        let ctx = self.active_context.clone();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();

        tokio::spawn(async move {
            let cap = srelens_kube::workloads::list_namespaces_capability(cache);
            let input = serde_json::json!({ "context": ctx });
            let ch = format!("discovery:namespaces:{}", ctx);
            match (cap.handler)(input).await {
                Ok(val) => {
                    let payload = val
                        .get("summaries")
                        .cloned()
                        .unwrap_or(serde_json::Value::Array(vec![]));
                    let _ = event_tx.send(AppEvent::StreamEvent {
                        channel: ch,
                        payload,
                    });
                }
                Err(err) => {
                    let _ = event_tx.send(AppEvent::StreamEvent {
                        channel: ch,
                        payload: serde_json::json!({ "error": err.to_string() }),
                    });
                }
            }
        });
    }

    pub async fn restart_active_watch(&mut self) {
        if matches!(self.active_view, ActiveView::Top(_)) {
            let ctx = self.active_context.clone();
            let ns = self.active_namespace.clone();

            // Ensure "nodes" watch is running so node allocatable CPU & Memory are populated
            let node_ch = format!("watch:{}:{}:nodes", ctx, "");
            if !self.watch_manager.has_channel(&node_ch) {
                if self.active_watch_pool.len() >= 20 {
                    let evicted = self.active_watch_pool.remove(0);
                    self.watch_manager.stop(&evicted);
                    self.active_watch_channels.remove(&evicted);
                }
                let sink = TuiSink::arc(self.event_tx.clone());
                let paths = self.kubeconfig_paths.clone();
                self.active_watch_channels.insert(node_ch.clone());
                self.active_watch_pool.push(node_ch.clone());
                let _ = self
                    .watch_manager
                    .start(
                        sink,
                        ctx.clone(),
                        "".to_string(),
                        "nodes".to_string(),
                        node_ch,
                        paths,
                    )
                    .await;
            } else if let Some(pos) = self.active_watch_pool.iter().position(|c| c == &node_ch) {
                let c = self.active_watch_pool.remove(pos);
                self.active_watch_pool.push(c);
            }

            // Ensure "pods" watch is running so pod requests & limits are populated
            let pod_ch = format!("watch:{}:{}:pods", ctx, ns);
            if !self.watch_manager.has_channel(&pod_ch) {
                if self.active_watch_pool.len() >= 20 {
                    let evicted = self.active_watch_pool.remove(0);
                    self.watch_manager.stop(&evicted);
                    self.active_watch_channels.remove(&evicted);
                }
                let sink = TuiSink::arc(self.event_tx.clone());
                let paths = self.kubeconfig_paths.clone();
                self.active_watch_channels.insert(pod_ch.clone());
                self.active_watch_pool.push(pod_ch.clone());
                let _ = self
                    .watch_manager
                    .start(
                        sink,
                        ctx.clone(),
                        ns.clone(),
                        "pods".to_string(),
                        pod_ch,
                        paths,
                    )
                    .await;
            } else if let Some(pos) = self.active_watch_pool.iter().position(|c| c == &pod_ch) {
                let c = self.active_watch_pool.remove(pos);
                self.active_watch_pool.push(c);
            }

            self.refresh_pod_metrics();
            self.refresh_node_metrics();
            self.refresh_top_view_data();
            return;
        }

        if matches!(self.active_view, ActiveView::Helm(_)) {
            self.refresh_helm_releases();
            return;
        }

        if let ActiveView::HelmDetail(detail) = &self.active_view {
            let name = detail.release_name.clone();
            let ns = detail.namespace.clone();
            self.reload_helm_detail(&name, &ns);
            return;
        }

        if matches!(self.active_view, ActiveView::Argo(_)) {
            self.refresh_argo_applications();
            return;
        }

        if let ActiveView::ArgoDetail(detail) = &self.active_view {
            let name = detail.app_name.clone();
            let ns = detail.app_namespace.clone();
            self.reload_argo_detail(&name, &ns);
            return;
        }

        if let ActiveView::Changed(changed) = &mut self.active_view {
            let cur_ns = if self.active_namespace.is_empty() {
                None
            } else {
                Some(self.active_namespace.as_str())
            };
            let is_stale_ns = changed
                .report
                .as_ref()
                .is_some_and(|r| r.namespace.as_deref() != cur_ns);
            if changed.context != self.active_context || is_stale_ns {
                self.changed_refreshing = false;
                changed.context = self.active_context.clone();
                changed.report = None;
                changed.error = None;
                changed.is_loading = true;
            }
            self.refresh_changed_triage();
            return;
        }

        let is_crd_table = matches!(self.active_view, ActiveView::Table(ref table) if table.kind == ResourceKind::CustomResourceDefinitions);
        if is_crd_table {
            let items = self.crds_to_table_items();
            if let ActiveView::Table(ref mut table) = self.active_view {
                table.set_items(items, &self.filter_buffer);
                table.is_loading = false;
            }
            return;
        }

        if let ActiveView::Table(table) = &mut self.active_view {
            if table.kind == ResourceKind::Workloads {
                let ctx = self.active_context.clone();
                let ns = self.active_namespace.clone();
                let channel = format!("workloads:{}:{}", ctx, ns);
                self.current_watch_channel = Some(channel);

                self.rebuild_workloads_table();

                let constituent_kinds = [
                    "deployments",
                    "statefulsets",
                    "daemonsets",
                    "pods",
                    "cronjobs",
                ];
                for kind in &constituent_kinds {
                    let ch = format!("watch:{}:{}:{}", ctx, ns, kind);
                    if !self.watch_manager.has_channel(&ch) {
                        if self.active_watch_pool.len() >= 20 {
                            let evicted = self.active_watch_pool.remove(0);
                            self.watch_manager.stop(&evicted);
                            self.active_watch_channels.remove(&evicted);
                        }
                        let sink = TuiSink::arc(self.event_tx.clone());
                        let paths = self.kubeconfig_paths.clone();
                        self.active_watch_channels.insert(ch.clone());
                        self.active_watch_pool.push(ch.clone());
                        let _ = self
                            .watch_manager
                            .start(sink, ctx.clone(), ns.clone(), kind.to_string(), ch, paths)
                            .await;
                    } else if let Some(pos) = self.active_watch_pool.iter().position(|c| c == &ch) {
                        let c = self.active_watch_pool.remove(pos);
                        self.active_watch_pool.push(c);
                    }
                }

                self.refresh_pod_metrics();
                return;
            }

            if let Some(watch_kind) = table.kind.watch_kind() {
                let ctx = self.active_context.clone();
                let ns = self.active_namespace.clone();
                let kind = watch_kind.to_string();
                let channel = format!("watch:{}:{}:{}", ctx, ns, kind);
                self.current_watch_channel = Some(channel.clone());

                // 1. Instant Cache Render: If we already have items in memory, render immediately!
                if let Some(cached) =
                    self.resource_cache
                        .get(&(ctx.clone(), ns.clone(), kind.clone()))
                {
                    table.set_items(cached.clone(), &self.filter_buffer);
                    table.is_loading = false;
                } else {
                    table.is_loading = true;
                    table.raw_items.clear();
                    table.filtered_indices.clear();
                    table.selected_idx = 0;
                    table.scroll_offset = 0;
                }

                // 2. Informer Pool: Check if watch is already running for this channel
                if !self.watch_manager.has_channel(&channel) {
                    // Evict oldest if pool exceeded (keeps max 20 watches warm)
                    if self.active_watch_pool.len() >= 20 {
                        let evicted = self.active_watch_pool.remove(0);
                        self.watch_manager.stop(&evicted);
                        self.active_watch_channels.remove(&evicted);
                    }

                    let sink = TuiSink::arc(self.event_tx.clone());
                    let paths = self.kubeconfig_paths.clone();
                    self.active_watch_channels.insert(channel.clone());
                    self.active_watch_pool.push(channel.clone());
                    let _ = self
                        .watch_manager
                        .start(sink, ctx, ns, kind.clone(), channel, paths)
                        .await;
                } else {
                    // Move to most-recently-used in pool
                    if let Some(pos) = self.active_watch_pool.iter().position(|c| c == &channel) {
                        let ch = self.active_watch_pool.remove(pos);
                        self.active_watch_pool.push(ch);
                    }
                }

                if kind == "pods" {
                    self.refresh_pod_metrics();
                }
                return;
            }

            let crd_opt = if let ResourceKind::CustomResource(crd) = &table.kind {
                Some(crd.clone())
            } else {
                None
            };
            if let Some(crd) = crd_opt {
                let ctx = self.active_context.clone();
                let ns = if crd.namespaced {
                    self.active_namespace.clone()
                } else {
                    String::new()
                };
                let res_key = crd.crd_name.clone();
                let channel = format!("watch:{}:{}:{}", ctx, ns, res_key);
                self.current_watch_channel = Some(channel.clone());

                // 1. Instant Cache Render: If we already have items in memory, render immediately!
                let cached = self
                    .resource_cache
                    .get(&(ctx.clone(), ns.clone(), res_key.clone()))
                    .or_else(|| {
                        self.resource_cache
                            .get(&(ctx.clone(), ns.clone(), crd.kind.clone()))
                    })
                    .or_else(|| {
                        self.resource_cache
                            .get(&(ctx.clone(), ns.clone(), crd.plural.clone()))
                    });
                let cache_missed = cached.is_none();
                if let Some(cached) = cached {
                    table.set_items(cached.clone(), &self.filter_buffer);
                    table.is_loading = false;
                } else {
                    table.is_loading = true;
                    table.raw_items.clear();
                    table.filtered_indices.clear();
                    table.selected_idx = 0;
                    table.scroll_offset = 0;
                }

                // 2. Informer Pool: Check if watch is already running for this channel
                if !self.watch_manager.has_channel(&channel) {
                    // Evict oldest if pool exceeded (keeps max 20 watches warm)
                    if self.active_watch_pool.len() >= 20 {
                        let evicted = self.active_watch_pool.remove(0);
                        self.watch_manager.stop(&evicted);
                        self.active_watch_channels.remove(&evicted);
                    }

                    let sink = TuiSink::arc(self.event_tx.clone());
                    let paths = self.kubeconfig_paths.clone();
                    self.active_watch_channels.insert(channel.clone());
                    self.active_watch_pool.push(channel.clone());
                    let target = srelens_kube::watch::CustomWatchTarget {
                        group: crd.group.clone(),
                        version: crd.version.clone(),
                        kind: crd.kind.clone(),
                        plural: crd.plural.clone(),
                        namespaced: crd.namespaced,
                    };
                    let _ = self
                        .watch_manager
                        .start_custom(sink, ctx, ns, target, channel, paths)
                        .await;
                } else {
                    // Move to most-recently-used in pool
                    if let Some(pos) = self.active_watch_pool.iter().position(|c| c == &channel) {
                        let ch = self.active_watch_pool.remove(pos);
                        self.active_watch_pool.push(ch);
                    }
                    // A warm watch sends only changes, not the list. After an
                    // apply cleared the cache, nothing would refill the table
                    // until the next change: fetch it now.
                    if cache_missed {
                        self.fetch_crd_instances(crd.clone());
                    }
                }
            }
        }
    }

    fn resolve_completion_command_name(&self, sugg: &DynamicCommandDef, query: &str) -> String {
        if let CommandTarget::CustomResource(ref crd) = sugg.target {
            let query_clean = query.trim_start().trim_start_matches(':').trim();
            if query_clean.contains('.') || query_clean.contains(&crd.group) {
                return crd.crd_name.clone();
            }
            let collides_with_static = COMMAND_REGISTRY.iter().any(|cmd| {
                cmd.name.eq_ignore_ascii_case(&crd.plural)
                    || cmd
                        .aliases
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(&crd.plural))
            });
            let has_plural_collision = collides_with_static
                || self
                    .crds
                    .iter()
                    .filter(|c| c.plural.eq_ignore_ascii_case(&crd.plural))
                    .count()
                    > 1;
            if has_plural_collision {
                return crd.crd_name.clone();
            }
        }
        sugg.name.clone()
    }

    pub async fn handle_key_event(&mut self, key: KeyEvent) {
        // Any keypress dismisses the drag-to-copy selection highlight.
        self.screen_selection = None;
        self.screen_selecting = false;

        // An agent's approval prompt is drawn over everything and takes
        // every key until it is answered or gone. Ctrl+C there means stop:
        // decline, and cancel the turn that asked (srectl keeps running).
        // Only presses answer: Windows also reports each key's release, and
        // the release of the key that answered one prompt must not answer
        // the next.
        if !self.consents.is_empty() {
            if key.kind != crossterm::event::KeyEventKind::Press {
                return;
            }
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                if let Some(context) = self.consents.cancel() {
                    // The focused pane, the parked one, or another chat (#1087).
                    self.assistant_state_mut_for_context(Some(&context))
                        .cancel_turn();
                }
            } else {
                self.consents.press(key, self.consent_arm_delay);
            }
            return;
        }

        // Global Ctrl+C handler -> Immediately kill/exit TUI cleanly,
        // unless in Assistant view where Ctrl+C is used to copy selection or assistant reply.
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            if !matches!(self.active_view, ActiveView::Assistant)
                || self.modal.is_some()
                || self.show_help
                || self.show_notifications
            {
                self.is_running = false;
                return;
            }
        }

        // Clear expired toasts
        if let Some((_, created, _)) = &self.toast {
            if created.elapsed() > Duration::from_secs(4) {
                self.toast = None;
            }
        }

        // 0. Notification history open
        if self.show_notifications {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.show_notifications = false,
                KeyCode::Char('c') => {
                    self.notifications.clear();
                    self.notifications_scroll = 0;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.notifications_scroll = self.notifications_scroll.saturating_sub(1)
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.notifications_scroll = self.notifications_scroll.saturating_add(1)
                }
                KeyCode::PageUp => {
                    let page = self.notifications_rows.max(1);
                    self.notifications_scroll = self.notifications_scroll.saturating_sub(page)
                }
                KeyCode::PageDown => {
                    let page = self.notifications_rows.max(1);
                    self.notifications_scroll = self.notifications_scroll.saturating_add(page)
                }
                KeyCode::Home | KeyCode::Char('g') => self.notifications_scroll = 0,
                KeyCode::End | KeyCode::Char('G') => self.notifications_scroll = usize::MAX,
                _ => {}
            }
            self.settle_notifications_scroll();
            return;
        }

        // 1. Help Modal Open
        if self.show_help {
            if key.code == KeyCode::Esc
                || key.code == KeyCode::Char('q')
                || key.code == KeyCode::Char('?')
            {
                self.show_help = false;
            }
            return;
        }

        // 2. Interactive Dialog Modal Open
        if let Some(modal) = self.modal.clone() {
            match modal {
                Modal::FeatureBanner { .. } => {
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        || key.modifiers.contains(KeyModifiers::ALT)
                    {
                        return;
                    }
                    match key.code {
                        KeyCode::Esc
                        | KeyCode::Enter
                        | KeyCode::Char(' ')
                        | KeyCode::Char('q')
                        | KeyCode::Char('Q') => {
                            self.modal = None;
                        }
                        KeyCode::Char('t') | KeyCode::Char('T') => {
                            self.tui_config.show_feature_banner =
                                !self.tui_config.show_feature_banner;
                            let save_result = self.tui_config.save();
                            let is_enabled = self.tui_config.show_feature_banner;
                            self.modal = Some(Modal::FeatureBanner {
                                show_on_startup: is_enabled,
                                update_available: self.tui_config.update_available.clone(),
                            });
                            if let Err(err) = save_result {
                                self.set_toast(
                                    format!(
                                        "Settings applied for this session but not saved: {err}"
                                    ),
                                    Theme::status_error(),
                                );
                            } else if is_enabled {
                                self.set_toast(
                                    "Startup feature banner: Enabled".to_string(),
                                    Theme::status_ok(),
                                );
                            } else {
                                self.set_toast(
                                    "Startup feature banner: Disabled".to_string(),
                                    Theme::status_warn(),
                                );
                            }
                        }
                        KeyCode::Char(':') => {
                            self.modal = None;
                            self.input_mode = InputMode::Command;
                            self.command_buffer.clear();
                        }
                        KeyCode::Char('/') => {
                            self.modal = None;
                            self.input_mode = InputMode::Filter;
                            self.filter_buffer.clear();
                        }
                        KeyCode::Char('1') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::HelmReleases).await;
                        }
                        KeyCode::Char('2') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::Overview).await;
                        }
                        KeyCode::Char('3') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::GpuInfo).await;
                        }
                        KeyCode::Char('4') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::Workloads).await;
                        }
                        KeyCode::Char('5') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::ArgoApplications)
                                .await;
                        }
                        KeyCode::Char('6') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::Assistant).await;
                        }
                        KeyCode::Char('7') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::Settings).await;
                        }
                        KeyCode::Char('8') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::TuiConfig).await;
                        }
                        KeyCode::Char('9') => {
                            self.set_toast(
                                "Already viewing feature banner (:banner)".to_string(),
                                Theme::status_ok(),
                            );
                        }
                        KeyCode::Char('0') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::Nodes).await;
                        }
                        KeyCode::Char('b') | KeyCode::Char('B') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::BgpPeers).await;
                        }
                        KeyCode::Char('p') | KeyCode::Char('P') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::Changed).await;
                        }
                        KeyCode::Char('i') | KeyCode::Char('I') => {
                            self.modal = None;
                            self.open_add_cluster_modal();
                        }
                        KeyCode::Char('c') | KeyCode::Char('C') => {
                            self.modal = None;
                            self.open_context_picker();
                        }
                        KeyCode::Char('h')
                        | KeyCode::Char('H')
                        | KeyCode::Char('o')
                        | KeyCode::Char('O') => {
                            self.modal = None;
                            self.switch_view_to_kind(ResourceKind::TopPods).await;
                        }
                        KeyCode::Char('u') | KeyCode::Char('U') => {
                            if let Some(ref ver) = self.tui_config.update_available {
                                self.set_toast(
                                    format!(
                                        "▲ Update available: {} — run 'srectl update' in your terminal to install",
                                        ver
                                    ),
                                    Theme::status_warn(),
                                );
                            } else {
                                self.set_toast(
                                    "Checking for updates...".to_string(),
                                    Theme::status_ok(),
                                );
                                self.spawn_update_check();
                            }
                        }
                        _ => {}
                    }
                }
                Modal::Confirm { action_name, .. } => match key.code {
                    KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                        self.modal = None;
                        self.execute_modal_confirm(action_name).await;
                    }
                    KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                        self.modal = None;
                    }
                    _ => {}
                },
                Modal::InputConfirm {
                    title,
                    message,
                    action_name,
                    required_input,
                    mut current_input,
                    is_destructive,
                } => match key.code {
                    KeyCode::Enter => {
                        if current_input.trim().eq_ignore_ascii_case(&required_input) {
                            self.modal = None;
                            self.execute_modal_confirm(action_name).await;
                        }
                    }
                    KeyCode::Esc => {
                        self.modal = None;
                    }
                    KeyCode::Backspace => {
                        current_input.pop();
                        self.modal = Some(Modal::InputConfirm {
                            title,
                            message,
                            action_name,
                            required_input,
                            current_input,
                            is_destructive,
                        });
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        current_input.push(c);
                        self.modal = Some(Modal::InputConfirm {
                            title,
                            message,
                            action_name,
                            required_input,
                            current_input,
                            is_destructive,
                        });
                    }
                    _ => {}
                },
                Modal::Scale {
                    workload_name,
                    mut input,
                    current_replicas,
                } => match key.code {
                    KeyCode::Char(c) if c.is_ascii_digit() => {
                        input.push(c);
                        self.modal = Some(Modal::Scale {
                            workload_name,
                            input,
                            current_replicas,
                        });
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        self.modal = Some(Modal::Scale {
                            workload_name,
                            input,
                            current_replicas,
                        });
                    }
                    KeyCode::Enter => {
                        self.modal = None;
                        if let Ok(count) = input.parse::<i32>() {
                            self.execute_scale_workload(workload_name, count).await;
                        }
                    }
                    KeyCode::Esc => {
                        self.modal = None;
                    }
                    _ => {}
                },
                Modal::NodeSsh {
                    node_name,
                    mut destination_input,
                    mut cursor_pos,
                } => {
                    let char_count = destination_input.chars().count();
                    cursor_pos = cursor_pos.min(char_count);

                    match key.code {
                        // 1. Skip word left: Option+Left, Ctrl+Left, or Alt+b / Alt+B
                        KeyCode::Left
                            if key.modifiers.contains(KeyModifiers::ALT)
                                || key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            let chars: Vec<char> = destination_input.chars().collect();
                            let mut pos = cursor_pos.min(chars.len());
                            while pos > 0 && chars[pos - 1].is_whitespace() {
                                pos -= 1;
                            }
                            while pos > 0 && !chars[pos - 1].is_whitespace() {
                                pos -= 1;
                            }
                            cursor_pos = pos;
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }
                        KeyCode::Char('b') | KeyCode::Char('B')
                            if key.modifiers.contains(KeyModifiers::ALT) =>
                        {
                            let chars: Vec<char> = destination_input.chars().collect();
                            let mut pos = cursor_pos.min(chars.len());
                            while pos > 0 && chars[pos - 1].is_whitespace() {
                                pos -= 1;
                            }
                            while pos > 0 && !chars[pos - 1].is_whitespace() {
                                pos -= 1;
                            }
                            cursor_pos = pos;
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }

                        // 2. Skip word right: Option+Right, Ctrl+Right, or Alt+f / Alt+F
                        KeyCode::Right
                            if key.modifiers.contains(KeyModifiers::ALT)
                                || key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            let chars: Vec<char> = destination_input.chars().collect();
                            let len = chars.len();
                            let mut pos = cursor_pos.min(len);
                            while pos < len && !chars[pos].is_whitespace() {
                                pos += 1;
                            }
                            while pos < len && chars[pos].is_whitespace() {
                                pos += 1;
                            }
                            cursor_pos = pos;
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }
                        KeyCode::Char('f') | KeyCode::Char('F')
                            if key.modifiers.contains(KeyModifiers::ALT) =>
                        {
                            let chars: Vec<char> = destination_input.chars().collect();
                            let len = chars.len();
                            let mut pos = cursor_pos.min(len);
                            while pos < len && !chars[pos].is_whitespace() {
                                pos += 1;
                            }
                            while pos < len && chars[pos].is_whitespace() {
                                pos += 1;
                            }
                            cursor_pos = pos;
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }

                        // 3. Start of Text: Ctrl+A, Cmd+A, Cmd+Left, Home
                        KeyCode::Char('a') | KeyCode::Char('A')
                            if key.modifiers.contains(KeyModifiers::CONTROL)
                                || key.modifiers.contains(KeyModifiers::SUPER) =>
                        {
                            cursor_pos = 0;
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }
                        KeyCode::Left if key.modifiers.contains(KeyModifiers::SUPER) => {
                            cursor_pos = 0;
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }
                        KeyCode::Home => {
                            cursor_pos = 0;
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }

                        // 4. End of Text: Ctrl+E, Cmd+E, Cmd+Right, End
                        KeyCode::Char('e') | KeyCode::Char('E')
                            if key.modifiers.contains(KeyModifiers::CONTROL)
                                || key.modifiers.contains(KeyModifiers::SUPER) =>
                        {
                            cursor_pos = destination_input.chars().count();
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }
                        KeyCode::Right if key.modifiers.contains(KeyModifiers::SUPER) => {
                            cursor_pos = destination_input.chars().count();
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }
                        KeyCode::End => {
                            cursor_pos = destination_input.chars().count();
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }

                        // 5. Single character Left / Right
                        KeyCode::Left => {
                            cursor_pos = cursor_pos.saturating_sub(1);
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }
                        KeyCode::Right => {
                            let len = destination_input.chars().count();
                            if cursor_pos < len {
                                cursor_pos += 1;
                            }
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }

                        // 6. Delete word backwards (Ctrl+W, Option+Backspace, etc.)
                        _ if is_word_delete_key(&key) => {
                            let chars: Vec<char> = destination_input.chars().collect();
                            let pos = cursor_pos.min(chars.len());
                            if pos > 0 {
                                let mut i = pos;
                                while i > 0 && chars[i - 1].is_whitespace() {
                                    i -= 1;
                                }
                                while i > 0 && !chars[i - 1].is_whitespace() {
                                    i -= 1;
                                }
                                let mut new_chars = chars[..i].to_vec();
                                new_chars.extend_from_slice(&chars[pos..]);
                                destination_input = new_chars.into_iter().collect();
                                cursor_pos = i;
                            }
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }

                        // 7. Backspace
                        KeyCode::Backspace => {
                            let mut chars: Vec<char> = destination_input.chars().collect();
                            let pos = cursor_pos.min(chars.len());
                            if pos > 0 {
                                chars.remove(pos - 1);
                                destination_input = chars.into_iter().collect();
                                cursor_pos = pos - 1;
                            }
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }

                        // 8. Delete
                        KeyCode::Delete => {
                            let mut chars: Vec<char> = destination_input.chars().collect();
                            let pos = cursor_pos.min(chars.len());
                            if pos < chars.len() {
                                chars.remove(pos);
                                destination_input = chars.into_iter().collect();
                            }
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }

                        // 9. Typed characters
                        KeyCode::Char(c)
                            if !key.modifiers.contains(KeyModifiers::CONTROL)
                                && !key.modifiers.contains(KeyModifiers::ALT) =>
                        {
                            let mut chars: Vec<char> = destination_input.chars().collect();
                            let pos = cursor_pos.min(chars.len());
                            chars.insert(pos, c);
                            destination_input = chars.into_iter().collect();
                            cursor_pos = pos + 1;
                            self.modal = Some(Modal::NodeSsh {
                                node_name,
                                destination_input,
                                cursor_pos,
                            });
                        }

                        // 10. Submit
                        KeyCode::Enter => {
                            self.modal = None;
                            let trimmed = destination_input.trim();
                            if !trimmed.is_empty() {
                                self.requires_terminal_suspend = Some(SuspendAction::NodeSsh {
                                    destination: trimmed.to_string(),
                                });
                            }
                        }

                        // 11. Dismiss
                        KeyCode::Esc => {
                            self.modal = None;
                        }
                        _ => {}
                    }
                }
                Modal::PortForward {
                    pod_name,
                    namespace,
                    container_port,
                    mut local_port_input,
                    kind,
                } => match key.code {
                    KeyCode::Char(c) if c.is_ascii_digit() => {
                        local_port_input.push(c);
                        self.modal = Some(Modal::PortForward {
                            pod_name,
                            namespace,
                            container_port,
                            local_port_input,
                            kind,
                        });
                    }
                    KeyCode::Backspace => {
                        local_port_input.pop();
                        self.modal = Some(Modal::PortForward {
                            pod_name,
                            namespace,
                            container_port,
                            local_port_input,
                            kind,
                        });
                    }
                    KeyCode::Enter => {
                        self.modal = None;
                        if let Ok(local_port) = local_port_input.parse::<u16>() {
                            self.execute_start_port_forward(
                                pod_name,
                                kind,
                                namespace,
                                local_port,
                                container_port,
                            )
                            .await;
                        }
                    }
                    KeyCode::Esc => {
                        self.modal = None;
                    }
                    _ => {}
                },
                Modal::ContainerPicker {
                    containers,
                    mut selected_idx,
                    action,
                    pod_name,
                    namespace,
                } => match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        if selected_idx > 0 {
                            selected_idx -= 1;
                        } else {
                            selected_idx = containers.len().saturating_sub(1);
                        }
                        self.modal = Some(Modal::ContainerPicker {
                            containers,
                            selected_idx,
                            action,
                            pod_name,
                            namespace,
                        });
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if selected_idx + 1 < containers.len() {
                            selected_idx += 1;
                        } else {
                            selected_idx = 0;
                        }
                        self.modal = Some(Modal::ContainerPicker {
                            containers,
                            selected_idx,
                            action,
                            pod_name,
                            namespace,
                        });
                    }
                    KeyCode::Char('g') | KeyCode::Char('G')
                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        selected_idx = containers.len().saturating_sub(1);
                        self.modal = Some(Modal::ContainerPicker {
                            containers,
                            selected_idx,
                            action,
                            pod_name,
                            namespace,
                        });
                    }
                    KeyCode::End | KeyCode::Char('G') => {
                        selected_idx = containers.len().saturating_sub(1);
                        self.modal = Some(Modal::ContainerPicker {
                            containers,
                            selected_idx,
                            action,
                            pod_name,
                            namespace,
                        });
                    }
                    KeyCode::Home | KeyCode::Char('g') => {
                        selected_idx = 0;
                        self.modal = Some(Modal::ContainerPicker {
                            containers,
                            selected_idx,
                            action,
                            pod_name,
                            namespace,
                        });
                    }
                    KeyCode::Enter => {
                        let chosen_container = containers.get(selected_idx).cloned();
                        self.modal = None;
                        match action {
                            ContainerAction::Logs => {
                                self.open_logs_view(pod_name, namespace, chosen_container)
                                    .await;
                            }
                            ContainerAction::Shell => {
                                self.requires_terminal_suspend = Some(SuspendAction::PodShell {
                                    pod: pod_name,
                                    namespace,
                                    container: chosen_container,
                                });
                            }
                        }
                    }
                    KeyCode::Esc => {
                        self.modal = None;
                    }
                    _ => {}
                },
                Modal::ContextPicker {
                    contexts,
                    mut selected_idx,
                    mut filter,
                    current_context,
                } => {
                    let lower_filter = filter.to_lowercase();
                    let filtered_indices: Vec<usize> = contexts
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| {
                            if lower_filter.is_empty() {
                                true
                            } else {
                                c.name.to_lowercase().contains(&lower_filter)
                                    || c.cluster.to_lowercase().contains(&lower_filter)
                                    || c.provider
                                        .as_deref()
                                        .unwrap_or("")
                                        .to_lowercase()
                                        .contains(&lower_filter)
                                    || c.source_file.to_lowercase().contains(&lower_filter)
                            }
                        })
                        .map(|(i, _)| i)
                        .collect();
                    let filtered_count = filtered_indices.len();

                    match key.code {
                        KeyCode::Up => {
                            if selected_idx > 0 {
                                selected_idx -= 1;
                            } else {
                                selected_idx = filtered_count.saturating_sub(1);
                            }
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::Down => {
                            if selected_idx + 1 < filtered_count {
                                selected_idx += 1;
                            } else {
                                selected_idx = 0;
                            }
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if selected_idx > 0 {
                                selected_idx -= 1;
                            } else {
                                selected_idx = filtered_count.saturating_sub(1);
                            }
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if selected_idx + 1 < filtered_count {
                                selected_idx += 1;
                            } else {
                                selected_idx = 0;
                            }
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::Char('g') | KeyCode::Char('G')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            selected_idx = filtered_count.saturating_sub(1);
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::End => {
                            selected_idx = filtered_count.saturating_sub(1);
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::Home => {
                            selected_idx = 0;
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::PageDown => {
                            selected_idx = (selected_idx + 5).min(filtered_count.saturating_sub(1));
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::PageUp => {
                            selected_idx = selected_idx.saturating_sub(5);
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            selected_idx = (selected_idx + 5).min(filtered_count.saturating_sub(1));
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::Char('a')
                        | KeyCode::Char('A')
                        | KeyCode::Char('i')
                        | KeyCode::Char('I')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            self.open_add_cluster_modal();
                        }
                        KeyCode::Char(c)
                            if !key.modifiers.contains(KeyModifiers::CONTROL)
                                && !key.modifiers.contains(KeyModifiers::ALT) =>
                        {
                            filter.push(c);
                            selected_idx = 0;
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::Backspace => {
                            filter.pop();
                            selected_idx = 0;
                            self.modal = Some(Modal::ContextPicker {
                                contexts,
                                selected_idx,
                                filter,
                                current_context,
                            });
                        }
                        KeyCode::Enter => {
                            let target_ctx = filtered_indices
                                .get(selected_idx)
                                .and_then(|&orig_idx| contexts.get(orig_idx))
                                .map(|c| c.name.clone());
                            self.modal = None;
                            if let Some(ctx) = target_ctx {
                                self.switch_context(ctx).await;
                            }
                        }
                        KeyCode::Esc => {
                            self.modal = None;
                        }
                        _ => {}
                    }
                }
                Modal::AddCluster {
                    mut input,
                    mut cursor_pos,
                    mut error_message,
                    mut preview_contexts,
                } => match key.code {
                    KeyCode::Esc => {
                        self.modal = None;
                    }
                    KeyCode::Enter => match self.import_kubeconfig(&input).await {
                        Ok(ctx_name) => {
                            self.modal = None;
                            self.switch_context_forced(ctx_name.clone()).await;
                            self.set_toast(
                                format!("✓ Imported and switched to context '{}'", ctx_name),
                                Theme::status_ok(),
                            );
                        }
                        Err(err) => {
                            error_message = Some(err);
                            self.modal = Some(Modal::AddCluster {
                                input,
                                cursor_pos,
                                error_message,
                                preview_contexts,
                            });
                        }
                    },
                    KeyCode::Char('v') | KeyCode::Char('V')
                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        if let Some(clip) = get_clipboard_text() {
                            match Self::apply_add_cluster_paste(
                                &mut input,
                                &mut cursor_pos,
                                &clip,
                                "Clipboard content exceeds 1 MB limit",
                            ) {
                                Ok(()) => {
                                    let (preview, err) = Self::parse_add_cluster_preview(&input);
                                    preview_contexts = preview;
                                    error_message = err;
                                }
                                Err(msg) => {
                                    error_message = Some(msg);
                                }
                            }
                            self.modal = Some(Modal::AddCluster {
                                input,
                                cursor_pos,
                                error_message,
                                preview_contexts,
                            });
                        }
                    }
                    _ if is_word_delete_key(&key) => {
                        delete_prev_word(&mut input);
                        cursor_pos = input.chars().count();
                        let (preview, err) = Self::parse_add_cluster_preview(&input);
                        preview_contexts = preview;
                        error_message = err;
                        self.modal = Some(Modal::AddCluster {
                            input,
                            cursor_pos,
                            error_message,
                            preview_contexts,
                        });
                    }
                    KeyCode::Char('u') | KeyCode::Char('U')
                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        input.clear();
                        cursor_pos = 0;
                        preview_contexts.clear();
                        error_message = None;
                        self.modal = Some(Modal::AddCluster {
                            input,
                            cursor_pos,
                            error_message,
                            preview_contexts,
                        });
                    }
                    KeyCode::Backspace => {
                        let mut chars: Vec<char> = input.chars().collect();
                        if cursor_pos > 0 && !chars.is_empty() {
                            chars.remove(cursor_pos - 1);
                            cursor_pos -= 1;
                            input = chars.into_iter().collect();
                            let (preview, err) = Self::parse_add_cluster_preview(&input);
                            preview_contexts = preview;
                            error_message = err;
                        }
                        self.modal = Some(Modal::AddCluster {
                            input,
                            cursor_pos,
                            error_message,
                            preview_contexts,
                        });
                    }
                    KeyCode::Left => {
                        cursor_pos = cursor_pos.saturating_sub(1);
                        self.modal = Some(Modal::AddCluster {
                            input,
                            cursor_pos,
                            error_message,
                            preview_contexts,
                        });
                    }
                    KeyCode::Right => {
                        cursor_pos = (cursor_pos + 1).min(input.chars().count());
                        self.modal = Some(Modal::AddCluster {
                            input,
                            cursor_pos,
                            error_message,
                            preview_contexts,
                        });
                    }
                    KeyCode::Home => {
                        cursor_pos = 0;
                        self.modal = Some(Modal::AddCluster {
                            input,
                            cursor_pos,
                            error_message,
                            preview_contexts,
                        });
                    }
                    KeyCode::End => {
                        cursor_pos = input.chars().count();
                        self.modal = Some(Modal::AddCluster {
                            input,
                            cursor_pos,
                            error_message,
                            preview_contexts,
                        });
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        if input.len() < 1024 * 1024 {
                            let mut chars: Vec<char> = input.chars().collect();
                            let pos = cursor_pos.min(chars.len());
                            chars.insert(pos, c);
                            cursor_pos += 1;
                            input = chars.into_iter().collect();
                            let (preview, err) = Self::parse_add_cluster_preview(&input);
                            preview_contexts = preview;
                            error_message = err;
                        }
                        self.modal = Some(Modal::AddCluster {
                            input,
                            cursor_pos,
                            error_message,
                            preview_contexts,
                        });
                    }
                    _ => {}
                },
                Modal::NamespacePicker {
                    namespaces,
                    mut selected_idx,
                    mut filter,
                    current_namespace,
                } => {
                    let all_filtered: Vec<String> = namespaces
                        .iter()
                        .filter(|n| n.contains(filter.as_str()))
                        .cloned()
                        .collect();
                    let filtered_count = all_filtered.len();

                    match key.code {
                        KeyCode::Up => {
                            if selected_idx > 0 {
                                selected_idx -= 1;
                            } else {
                                selected_idx = filtered_count.saturating_sub(1);
                            }
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::Down => {
                            if selected_idx + 1 < filtered_count {
                                selected_idx += 1;
                            } else {
                                selected_idx = 0;
                            }
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if selected_idx > 0 {
                                selected_idx -= 1;
                            } else {
                                selected_idx = filtered_count.saturating_sub(1);
                            }
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if selected_idx + 1 < filtered_count {
                                selected_idx += 1;
                            } else {
                                selected_idx = 0;
                            }
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::Char('g') | KeyCode::Char('G')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            selected_idx = filtered_count.saturating_sub(1);
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::End => {
                            selected_idx = filtered_count.saturating_sub(1);
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::Home => {
                            selected_idx = 0;
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::PageDown => {
                            selected_idx =
                                (selected_idx + 10).min(filtered_count.saturating_sub(1));
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::PageUp => {
                            selected_idx = selected_idx.saturating_sub(10);
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            selected_idx =
                                (selected_idx + 10).min(filtered_count.saturating_sub(1));
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::Char('0') if filter.is_empty() => {
                            self.modal = None;
                            self.switch_namespace(String::new()).await;
                        }
                        KeyCode::Char('r') | KeyCode::Char('R')
                            if filter.is_empty()
                                || key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            self.refresh_namespaces();
                            self.set_toast(
                                "Refreshing namespaces...".to_string(),
                                Theme::status_ok(),
                            );
                        }
                        _ if is_word_delete_key(&key) => {
                            delete_prev_word(&mut filter);
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx: 0,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::Char('u') | KeyCode::Char('U')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            filter.clear();
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx: 0,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::Backspace => {
                            filter.pop();
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx: 0,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::Char(c)
                            if !key.modifiers.contains(KeyModifiers::CONTROL)
                                && !key.modifiers.contains(KeyModifiers::ALT) =>
                        {
                            filter.push(c);
                            self.modal = Some(Modal::NamespacePicker {
                                namespaces,
                                selected_idx: 0,
                                filter,
                                current_namespace,
                            });
                        }
                        KeyCode::Enter => {
                            let target_ns = all_filtered.get(selected_idx).cloned();
                            self.modal = None;
                            if let Some(ns) = target_ns {
                                self.switch_namespace(ns).await;
                            }
                        }
                        KeyCode::Esc => {
                            self.modal = None;
                        }
                        _ => {}
                    }
                }
                Modal::ActionPalette {
                    resource_kind,
                    resource_name,
                    namespace,
                    actions,
                    mut selected_idx,
                    mut filter,
                } => {
                    let lower_filter = filter.to_lowercase();
                    let filtered_count = actions
                        .iter()
                        .filter(|a| {
                            if lower_filter.is_empty() {
                                true
                            } else {
                                a.title.to_lowercase().contains(&lower_filter)
                                    || a.key_hint.to_lowercase().contains(&lower_filter)
                                    || a.description.to_lowercase().contains(&lower_filter)
                            }
                        })
                        .count();

                    match key.code {
                        KeyCode::Up => {
                            if selected_idx > 0 {
                                selected_idx -= 1;
                            } else {
                                selected_idx = filtered_count.saturating_sub(1);
                            }
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::Down => {
                            if selected_idx + 1 < filtered_count {
                                selected_idx += 1;
                            } else {
                                selected_idx = 0;
                            }
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if selected_idx > 0 {
                                selected_idx -= 1;
                            } else {
                                selected_idx = filtered_count.saturating_sub(1);
                            }
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if selected_idx + 1 < filtered_count {
                                selected_idx += 1;
                            } else {
                                selected_idx = 0;
                            }
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::Char('g') | KeyCode::Char('G')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            selected_idx = filtered_count.saturating_sub(1);
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::End => {
                            selected_idx = filtered_count.saturating_sub(1);
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::Home => {
                            selected_idx = 0;
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::PageDown => {
                            selected_idx = (selected_idx + 5).min(filtered_count.saturating_sub(1));
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::PageUp => {
                            selected_idx = selected_idx.saturating_sub(5);
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            selected_idx = (selected_idx + 5).min(filtered_count.saturating_sub(1));
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::Backspace => {
                            filter.pop();
                            selected_idx = 0;
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::Char(c)
                            if !key.modifiers.contains(KeyModifiers::CONTROL)
                                && !key.modifiers.contains(KeyModifiers::ALT) =>
                        {
                            filter.push(c);
                            selected_idx = 0;
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                        }
                        KeyCode::Enter => {
                            self.modal = Some(Modal::ActionPalette {
                                resource_kind,
                                resource_name,
                                namespace,
                                actions,
                                selected_idx,
                                filter,
                            });
                            self.execute_action_palette().await;
                        }
                        KeyCode::Esc => {
                            self.modal = None;
                        }
                        _ => {}
                    }
                }
                Modal::MetricsTimeline(mut state) => match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        self.modal = None;
                    }
                    KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                        state.cycle_time_range();
                        self.modal = Some(Modal::MetricsTimeline(state));
                    }
                    KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                        state.cycle_time_range_prev();
                        self.modal = Some(Modal::MetricsTimeline(state));
                    }
                    KeyCode::Char('1') => {
                        state.range = crate::views::metrics_panel_view::MetricsTimeRange::FiveMin;
                        self.modal = Some(Modal::MetricsTimeline(state));
                    }
                    KeyCode::Char('2') => {
                        state.range = crate::views::metrics_panel_view::MetricsTimeRange::TenMin;
                        self.modal = Some(Modal::MetricsTimeline(state));
                    }
                    KeyCode::Char('3') => {
                        state.range = crate::views::metrics_panel_view::MetricsTimeRange::ThirtyMin;
                        self.modal = Some(Modal::MetricsTimeline(state));
                    }
                    KeyCode::Char('4') => {
                        state.range = crate::views::metrics_panel_view::MetricsTimeRange::OneHour;
                        self.modal = Some(Modal::MetricsTimeline(state));
                    }
                    KeyCode::Char('r') => {
                        if state.target_kind == "Node" {
                            self.refresh_node_metrics();
                        } else {
                            self.refresh_pod_metrics();
                        }
                        self.modal = Some(Modal::MetricsTimeline(state));
                        self.set_toast("Refreshing metrics...".to_string(), Theme::status_ok());
                    }
                    _ => {
                        self.modal = Some(Modal::MetricsTimeline(state));
                    }
                },
                Modal::ReasonRail {
                    tallies,
                    mut selected_idx,
                    active_filter,
                } => match key.code {
                    KeyCode::Esc => {
                        self.modal = None;
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        if selected_idx > 0 {
                            selected_idx -= 1;
                        }
                        self.modal = Some(Modal::ReasonRail {
                            tallies,
                            selected_idx,
                            active_filter,
                        });
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        if !tallies.is_empty() && selected_idx + 1 < tallies.len() {
                            selected_idx += 1;
                        }
                        self.modal = Some(Modal::ReasonRail {
                            tallies,
                            selected_idx,
                            active_filter,
                        });
                    }
                    KeyCode::Char('g') | KeyCode::Char('G')
                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        if !tallies.is_empty() {
                            selected_idx = tallies.len().saturating_sub(1);
                        }
                        self.modal = Some(Modal::ReasonRail {
                            tallies,
                            selected_idx,
                            active_filter,
                        });
                    }
                    KeyCode::End => {
                        if !tallies.is_empty() {
                            selected_idx = tallies.len().saturating_sub(1);
                        }
                        self.modal = Some(Modal::ReasonRail {
                            tallies,
                            selected_idx,
                            active_filter,
                        });
                    }
                    KeyCode::Home => {
                        selected_idx = 0;
                        self.modal = Some(Modal::ReasonRail {
                            tallies,
                            selected_idx,
                            active_filter,
                        });
                    }
                    KeyCode::Enter => {
                        if let Some(tally) = tallies.get(selected_idx) {
                            if let ActiveView::Table(table) = &mut self.active_view {
                                table.set_reason_filter(
                                    Some(tally.reason.clone()),
                                    &self.filter_buffer,
                                );
                                self.set_toast(
                                    format!("Filtered events by reason: {}", tally.reason),
                                    Theme::status_ok(),
                                );
                            }
                        }
                        self.modal = None;
                    }
                    KeyCode::Char('c') | KeyCode::Backspace => {
                        if let ActiveView::Table(table) = &mut self.active_view {
                            table.set_reason_filter(None, &self.filter_buffer);
                            self.set_toast(
                                "Cleared event reason filter".to_string(),
                                Theme::status_ok(),
                            );
                        }
                        self.modal = None;
                    }
                    _ => {
                        self.modal = Some(Modal::ReasonRail {
                            tallies,
                            selected_idx,
                            active_filter,
                        });
                    }
                },
                Modal::KubecostInstall { context, removal, scroll } => {
                    let max = crate::ui::dialogs::kubecost_note_max_scroll();
                    let to = |scroll: u16| {
                        Some(Modal::KubecostInstall {
                            context: context.clone(),
                            removal: removal.clone(),
                            scroll: scroll.min(max),
                        })
                    };
                    match key.code {
                        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                            self.modal = None;
                            self.start_kubecost_install();
                        }
                        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                            self.modal = None;
                        }
                        KeyCode::Down | KeyCode::Char('j') => self.modal = to(scroll.saturating_add(1)),
                        KeyCode::Up | KeyCode::Char('k') => self.modal = to(scroll.saturating_sub(1)),
                        KeyCode::PageDown => self.modal = to(scroll.saturating_add(8)),
                        KeyCode::PageUp => self.modal = to(scroll.saturating_sub(8)),
                        KeyCode::Home | KeyCode::Char('g') => self.modal = to(0),
                        KeyCode::End | KeyCode::Char('G') => self.modal = to(max),
                        _ => {}
                    }
                }
                Modal::PersonaPicker {
                    mut selected_idx,
                    active_idx,
                } => {
                    let total = crate::ai_personas::all().len() + 1;
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => {
                            self.modal = None;
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            selected_idx = if selected_idx > 0 { selected_idx - 1 } else { total - 1 };
                            self.modal = Some(Modal::PersonaPicker { selected_idx, active_idx });
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            selected_idx = if selected_idx + 1 < total { selected_idx + 1 } else { 0 };
                            self.modal = Some(Modal::PersonaPicker { selected_idx, active_idx });
                        }
                        KeyCode::Enter => {
                            self.modal = None;
                            if selected_idx == 0 {
                                self.set_persona("off");
                            } else if let Some(p) = crate::ai_personas::all().get(selected_idx - 1) {
                                self.set_persona(p.id);
                            }
                        }
                        _ => {
                            self.modal = Some(Modal::PersonaPicker { selected_idx, active_idx });
                        }
                    }
                }
                Modal::ThemePicker {
                    mut selected_idx,
                    initial_theme_idx,
                } => {
                    let total = Theme::all_themes().len();
                    match key.code {
                        KeyCode::Esc => {
                            Theme::set_theme_by_index(initial_theme_idx);
                            self.modal = None;
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            if selected_idx > 0 {
                                selected_idx -= 1;
                            } else {
                                selected_idx = total.saturating_sub(1);
                            }
                            Theme::set_theme_by_index(selected_idx);
                            self.modal = Some(Modal::ThemePicker {
                                selected_idx,
                                initial_theme_idx,
                            });
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            if selected_idx + 1 < total {
                                selected_idx += 1;
                            } else {
                                selected_idx = 0;
                            }
                            Theme::set_theme_by_index(selected_idx);
                            self.modal = Some(Modal::ThemePicker {
                                selected_idx,
                                initial_theme_idx,
                            });
                        }
                        KeyCode::Char('g') | KeyCode::Char('G')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            selected_idx = total.saturating_sub(1);
                            Theme::set_theme_by_index(selected_idx);
                            self.modal = Some(Modal::ThemePicker {
                                selected_idx,
                                initial_theme_idx,
                            });
                        }
                        KeyCode::End => {
                            selected_idx = total.saturating_sub(1);
                            Theme::set_theme_by_index(selected_idx);
                            self.modal = Some(Modal::ThemePicker {
                                selected_idx,
                                initial_theme_idx,
                            });
                        }
                        KeyCode::Home => {
                            selected_idx = 0;
                            Theme::set_theme_by_index(selected_idx);
                            self.modal = Some(Modal::ThemePicker {
                                selected_idx,
                                initial_theme_idx,
                            });
                        }
                        KeyCode::Enter => {
                            Theme::set_theme_by_index(selected_idx);
                            let palette = Theme::active_palette();
                            self.ai_settings.theme = Some(palette.name.to_string());
                            let _ = self.ai_settings.save();
                            self.set_toast(
                                format!("Theme set to {}", palette.display_name),
                                Theme::status_ok(),
                            );
                            self.modal = None;
                        }
                        _ => {
                            self.modal = Some(Modal::ThemePicker {
                                selected_idx,
                                initial_theme_idx,
                            });
                        }
                    }
                }
            }
            return;
        }

        // Mux Global shortcut: Ctrl+b cycles focus between panes in any mode when no modal is open
        if self.mux_state.is_some()
            && key.code == KeyCode::Char('b')
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            self.switch_mux_focus();
            return;
        }

        // 3. Command Mode (`:`)
        if self.input_mode == InputMode::Command {
            match key.code {
                KeyCode::Esc => {
                    self.input_mode = InputMode::Normal;
                    self.command_buffer.clear();
                    self.command_suggestion_idx = 0;
                    self.command_tab_base = None;
                    self.command_tab_target = None;
                }
                KeyCode::Enter => {
                    let trimmed = self.command_buffer.trim().trim_start_matches(':').trim();

                    // Special contextual colon commands handled directly by execute_colon_command
                    if !trimmed.is_empty()
                        && (trimmed == "save-ai"
                            || trimmed == "export-ai"
                            || (trimmed == "save"
                                && matches!(self.active_view, ActiveView::Assistant))
                            || trimmed == "clear-ai"
                            || (trimmed == "clear"
                                && matches!(self.active_view, ActiveView::Assistant))
                            || trimmed == "tree"
                            || trimmed == "lineage"
                            || trimmed == "related"
                            || trimmed == "actions"
                            || trimmed == "act"
                            || trimmed == "metrics"
                            || trimmed == "metric"
                            || trimmed == "reasons"
                            || trimmed == "reason")
                    {
                        let cmd = self.command_buffer.clone();
                        self.input_mode = InputMode::Normal;
                        self.command_buffer.clear();
                        self.command_suggestion_idx = 0;
                        self.command_tab_base = None;
                        self.command_tab_target = None;
                        self.execute_colon_command(&cmd).await;
                        return;
                    }

                    let target = self.command_tab_target.take().or_else(|| {
                        let raw = self.command_buffer.trim_start().trim_start_matches(':');
                        // If input has whitespace and the argument portion is empty (e.g. ":pods " or ":prometheusrules "),
                        // resolve the base command directly rather than picking the first candidate in the namespace list.
                        if let Some(pos) = raw.find(char::is_whitespace) {
                            let arg = raw[pos..].trim();
                            if arg.is_empty() {
                                let cmd_prefix = raw[..pos].trim();
                                return resolve_command_with_crds(cmd_prefix, &self.crds);
                            }
                        }

                        let query = if self.command_buffer.contains(char::is_whitespace) {
                            self.command_tab_base
                                .as_deref()
                                .unwrap_or(&self.command_buffer)
                        } else {
                            &self.command_buffer
                        };
                        let suggestions = command_suggestions_full(
                            query,
                            &self.crds,
                            &self.namespaces,
                            self.namespace_discovery_error.as_deref(),
                        );
                        if !suggestions.is_empty()
                            && self.command_suggestion_idx < suggestions.len()
                        {
                            let (sugg, _) = &suggestions[self.command_suggestion_idx];
                            if !sugg.name.ends_with(" <namespace>") {
                                Some(sugg.target.clone())
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    });
                    let fallback_cmd = self.command_buffer.clone();
                    self.input_mode = InputMode::Normal;
                    self.command_buffer.clear();
                    self.command_suggestion_idx = 0;
                    self.command_tab_base = None;
                    self.command_tab_target = None;
                    if let Some(target) = target {
                        self.execute_command_target(target).await;
                    } else if !fallback_cmd
                        .trim()
                        .trim_start_matches(':')
                        .trim()
                        .is_empty()
                    {
                        self.execute_colon_command(&fallback_cmd).await;
                    }
                }
                KeyCode::Tab => {
                    let has_whitespace = self.command_buffer.contains(char::is_whitespace);
                    if has_whitespace {
                        let is_first_tab = self.command_tab_base.is_none();
                        let query = self
                            .command_tab_base
                            .get_or_insert_with(|| self.command_buffer.clone())
                            .clone();
                        let suggestions = command_suggestions_full(
                            &query,
                            &self.crds,
                            &self.namespaces,
                            self.namespace_discovery_error.as_deref(),
                        );
                        if !suggestions.is_empty() {
                            let next_idx = if is_first_tab {
                                self.command_suggestion_idx % suggestions.len()
                            } else {
                                (self.command_suggestion_idx + 1) % suggestions.len()
                            };
                            self.command_suggestion_idx = next_idx;
                            let name = &suggestions[next_idx].0.name;
                            if !name.ends_with(" <namespace>") {
                                self.command_buffer = name.clone();
                                self.command_tab_target =
                                    Some(suggestions[next_idx].0.target.clone());
                            }
                        }
                    } else {
                        self.command_tab_base = None;
                        let suggestions = command_suggestions_full(
                            &self.command_buffer,
                            &self.crds,
                            &self.namespaces,
                            self.namespace_discovery_error.as_deref(),
                        );
                        if !suggestions.is_empty() {
                            let idx = self.command_suggestion_idx % suggestions.len();
                            let sugg = &suggestions[idx].0;
                            if !sugg.name.ends_with(" <namespace>") {
                                self.command_buffer = sugg.name.clone();
                                let target = &sugg.target;
                                self.command_tab_target = Some(target.clone());
                                self.command_suggestion_idx = command_suggestions_full(
                                    &self.command_buffer,
                                    &self.crds,
                                    &self.namespaces,
                                    self.namespace_discovery_error.as_deref(),
                                )
                                .iter()
                                .position(|(command, _)| &command.target == target)
                                .unwrap_or(idx);
                            }
                        }
                    }
                }
                KeyCode::BackTab => {
                    let has_whitespace = self.command_buffer.contains(char::is_whitespace);
                    if has_whitespace {
                        let is_first_tab = self.command_tab_base.is_none();
                        let query = self
                            .command_tab_base
                            .get_or_insert_with(|| self.command_buffer.clone())
                            .clone();
                        let suggestions = command_suggestions_full(
                            &query,
                            &self.crds,
                            &self.namespaces,
                            self.namespace_discovery_error.as_deref(),
                        );
                        if !suggestions.is_empty() {
                            let len = suggestions.len();
                            let prev_idx = if is_first_tab {
                                (self.command_suggestion_idx + len - 1) % len
                            } else {
                                (self.command_suggestion_idx + len - 1) % len
                            };
                            self.command_suggestion_idx = prev_idx;
                            let name = &suggestions[prev_idx].0.name;
                            if !name.ends_with(" <namespace>") {
                                self.command_buffer = name.clone();
                                self.command_tab_target =
                                    Some(suggestions[prev_idx].0.target.clone());
                            }
                        }
                    } else {
                        self.command_tab_base = None;
                        let suggestions = command_suggestions_full(
                            &self.command_buffer,
                            &self.crds,
                            &self.namespaces,
                            self.namespace_discovery_error.as_deref(),
                        );
                        if !suggestions.is_empty() {
                            let len = suggestions.len();
                            let idx = (self.command_suggestion_idx + len - 1) % len;
                            self.command_suggestion_idx = idx;
                            let name = &suggestions[idx].0.name;
                            if !name.ends_with(" <namespace>") {
                                self.command_tab_target = Some(suggestions[idx].0.target.clone());
                            }
                        }
                    }
                }
                KeyCode::Down | KeyCode::Char('n') | KeyCode::Char('N')
                    if key.code == KeyCode::Down
                        || key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    let query = self
                        .command_tab_base
                        .as_deref()
                        .unwrap_or(&self.command_buffer);
                    let suggestions = command_suggestions_full(
                        query,
                        &self.crds,
                        &self.namespaces,
                        self.namespace_discovery_error.as_deref(),
                    );
                    if !suggestions.is_empty() {
                        let next_idx = (self.command_suggestion_idx + 1) % suggestions.len();
                        self.command_suggestion_idx = next_idx;
                        let name = &suggestions[next_idx].0.name;
                        if !name.ends_with(" <namespace>") {
                            if self.command_tab_base.is_some() {
                                self.command_buffer = name.clone();
                            }
                            self.command_tab_target = Some(suggestions[next_idx].0.target.clone());
                        }
                    }
                }
                KeyCode::Up | KeyCode::Char('p') | KeyCode::Char('P')
                    if key.code == KeyCode::Up || key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    let query = self
                        .command_tab_base
                        .as_deref()
                        .unwrap_or(&self.command_buffer);
                    let suggestions = command_suggestions_full(
                        query,
                        &self.crds,
                        &self.namespaces,
                        self.namespace_discovery_error.as_deref(),
                    );
                    if !suggestions.is_empty() {
                        let len = suggestions.len();
                        let prev_idx = (self.command_suggestion_idx + len - 1) % len;
                        self.command_suggestion_idx = prev_idx;
                        let name = &suggestions[prev_idx].0.name;
                        if !name.ends_with(" <namespace>") {
                            if self.command_tab_base.is_some() {
                                self.command_buffer = name.clone();
                            }
                            self.command_tab_target = Some(suggestions[prev_idx].0.target.clone());
                        }
                    }
                }
                _ if is_word_delete_key(&key) => {
                    self.command_tab_base = None;
                    self.command_tab_target = None;
                    if self.command_buffer.is_empty() {
                        self.input_mode = InputMode::Normal;
                    } else {
                        delete_prev_word(&mut self.command_buffer);
                        self.command_suggestion_idx = 0;
                    }
                }
                KeyCode::Char('u') | KeyCode::Char('U')
                    if key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    self.command_tab_base = None;
                    self.command_tab_target = None;
                    self.command_buffer.clear();
                    self.command_suggestion_idx = 0;
                }
                KeyCode::Backspace => {
                    self.command_tab_base = None;
                    self.command_tab_target = None;
                    self.command_buffer.pop();
                    self.command_suggestion_idx = 0;
                    if self.command_buffer.is_empty() {
                        self.input_mode = InputMode::Normal;
                    }
                }
                KeyCode::Char('v') | KeyCode::Char('V')
                    if key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    self.command_tab_base = None;
                    self.command_tab_target = None;
                    if let Some(clip) = get_clipboard_text() {
                        let cleaned = clip.replace("\r\n", " ").replace('\n', " ");
                        self.command_buffer.push_str(&cleaned);
                        self.command_suggestion_idx = 0;
                    }
                }
                KeyCode::Char(' ')
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    let raw = self
                        .command_buffer
                        .trim_start()
                        .trim_start_matches(':')
                        .trim();
                    let first_word_done = self.command_buffer.contains(char::is_whitespace);

                    // Space is a literal separator when:
                    // 1. already past the first word
                    // 2. nothing typed yet (":" then Space)
                    // 3. no explicit arrow selection, and the word is already an exact command name or alias (e.g. ":ns", ":theme", ":ctx")
                    let word_is_complete = first_word_done
                        || raw.is_empty()
                        || (self.command_tab_target.is_none()
                            && is_exact_name_or_alias(raw, &self.crds));

                    if !word_is_complete {
                        let query = self
                            .command_tab_base
                            .as_deref()
                            .unwrap_or(&self.command_buffer);
                        let suggestions = command_suggestions_full(
                            query,
                            &self.crds,
                            &self.namespaces,
                            self.namespace_discovery_error.as_deref(),
                        );
                        let matched_sugg = match &self.command_tab_target {
                            Some(t) => suggestions.iter().find(|(s, _)| &s.target == t),
                            None => suggestions.get(self.command_suggestion_idx),
                        };
                        // Only prefix matches (score >= 80) complete on Space; substring/description hits are for browsing.
                        if let Some((sugg, score)) = matched_sugg {
                            if *score >= 80 && !sugg.name.ends_with(" <namespace>") {
                                let name = self.resolve_completion_command_name(sugg, query);
                                self.command_buffer = format!("{} ", name);
                                self.command_tab_base = None;
                                self.command_tab_target = None;
                                self.command_suggestion_idx = 0;
                                return;
                            }
                        }
                    }

                    self.command_tab_base = None;
                    self.command_tab_target = None;
                    self.command_buffer.push(' ');
                    self.command_suggestion_idx = 0;
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.command_tab_base = None;
                    self.command_tab_target = None;
                    self.command_buffer.push(c);
                    self.command_suggestion_idx = 0;
                }
                _ => {}
            }
            return;
        }

        // 4. Filter / Search Mode (`/`)
        if self.input_mode == InputMode::Filter {
            match key.code {
                KeyCode::Esc => {
                    self.input_mode = InputMode::Normal;
                    self.clear_current_filter();
                }
                KeyCode::Enter => {
                    self.input_mode = InputMode::Normal;
                    let only_one = if let ActiveView::Table(table) = &self.active_view {
                        table.filtered_indices.len() == 1
                    } else {
                        false
                    };

                    if only_one {
                        self.handle_view_key_event(KeyEvent::new(
                            KeyCode::Enter,
                            KeyModifiers::NONE,
                        ))
                        .await;
                    }
                }
                _ if is_word_delete_key(&key) => {
                    delete_prev_word(&mut self.filter_buffer);
                    self.apply_current_filter();
                }
                KeyCode::Char('u') | KeyCode::Char('U')
                    if key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    self.filter_buffer.clear();
                    self.apply_current_filter();
                }
                KeyCode::Backspace => {
                    self.filter_buffer.pop();
                    self.apply_current_filter();
                }
                KeyCode::Char('v') | KeyCode::Char('V')
                    if key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    if let Some(clip) = get_clipboard_text() {
                        let cleaned = clip.replace("\r\n", "").replace('\n', "");
                        self.filter_buffer.push_str(&cleaned);
                        self.apply_current_filter();
                    }
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.filter_buffer.push(c);
                    self.apply_current_filter();
                }
                _ => {}
            }
            return;
        }

        // Mux Right Pane Context Picker handling when right pane is focused (precedence over view handlers)
        if let Some(mux) = &mut self.mux_state {
            if mux.focused_pane == 1 && mux.picker.is_some() {
                let picker = mux.picker.as_mut().unwrap();
                match key.code {
                    KeyCode::Up => {
                        picker.selected_idx = picker.selected_idx.saturating_sub(1);
                        return;
                    }
                    KeyCode::Down => {
                        let max_idx = picker.filtered_items().len().saturating_sub(1);
                        picker.selected_idx = (picker.selected_idx + 1).min(max_idx);
                        return;
                    }
                    KeyCode::Char('k') if picker.filter.is_empty() => {
                        picker.selected_idx = picker.selected_idx.saturating_sub(1);
                        return;
                    }
                    KeyCode::Char('j') if picker.filter.is_empty() => {
                        let max_idx = picker.filtered_items().len().saturating_sub(1);
                        picker.selected_idx = (picker.selected_idx + 1).min(max_idx);
                        return;
                    }
                    KeyCode::Char('b') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.switch_mux_focus();
                        return;
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        picker.filter.push(c);
                        picker.selected_idx = 0;
                        return;
                    }
                    KeyCode::Backspace => {
                        picker.filter.pop();
                        picker.selected_idx = 0;
                        return;
                    }
                    KeyCode::Esc => {
                        self.mux_state = None;
                        self.set_toast("MUX split cancelled".to_string(), Theme::status_ok());
                        return;
                    }
                    KeyCode::Enter => {
                        self.activate_mux_right_context().await;
                        return;
                    }
                    _ => return,
                }
            }
        }

        // 5. Settings View Dedicated Key Handling
        if matches!(self.active_view, ActiveView::Settings(_)) {
            if let ActiveView::Settings(s) = &self.active_view {
                // A model id can hold a `:` (`llama3.2:3b`), so the picker
                // keeps it as text too.
                if !s.is_editing && s.picker.is_none() && key.code == KeyCode::Char(':') {
                    self.input_mode = InputMode::Command;
                    self.command_buffer.clear();
                    return;
                }
            }
            self.handle_view_key_event(key).await;
            return;
        }

        if let ActiveView::TuiConfig(cfg) = &self.active_view {
            // While a value is being typed, `:` is text (every URL has one),
            // not the command palette. Settings guards the same way above.
            if !cfg.is_editing && key.code == KeyCode::Char(':') {
                self.input_mode = InputMode::Command;
                self.command_buffer.clear();
                return;
            }
            self.handle_view_key_event(key).await;
            return;
        }

        // 6. Normal Mode - k9s Global & View Keybindings

        // Shift+D prompts to close the active mux split
        if self.mux_state.is_some()
            && !matches!(self.active_view, ActiveView::Assistant)
            && key.code == KeyCode::Char('D')
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT)
        {
            self.modal = Some(Modal::Confirm {
                title: "Close MUX Split".to_string(),
                message: "Close split pane and return to single cluster view?".to_string(),
                action_name: "close_mux".to_string(),
                is_destructive: false,
            });
            return;
        }

        // Mux dynamic pane resize with Alt+Left / Alt+Right or Alt+h / Alt+l
        if let Some(mux) = &mut self.mux_state {
            if key.modifiers.contains(KeyModifiers::ALT) {
                match key.code {
                    KeyCode::Left | KeyCode::Char('h') => {
                        mux.split_ratio = mux.split_ratio.saturating_sub(5).max(20);
                        return;
                    }
                    KeyCode::Right | KeyCode::Char('l') => {
                        mux.split_ratio = (mux.split_ratio + 5).min(80);
                        return;
                    }
                    _ => {}
                }
            }
        }

        match key.code {
            // Enter Command Mode
            KeyCode::Char(':')
                if !matches!(self.active_view, ActiveView::Assistant)
                    || self.assistant_state.input.is_empty() =>
            {
                self.input_mode = InputMode::Command;
                self.command_buffer.clear();
            }
            // Enter Filter / Search Mode
            KeyCode::Char('/') if !matches!(self.active_view, ActiveView::Assistant) => {
                self.input_mode = InputMode::Filter;
                match &self.active_view {
                    ActiveView::Describe(desc) => self.filter_buffer = desc.search_query.clone(),
                    ActiveView::Yaml(yaml) => self.filter_buffer = yaml.search_query.clone(),
                    ActiveView::Logs(logs) => self.filter_buffer = logs.search_query.clone(),
                    ActiveView::Top(top) => self.filter_buffer = top.filter.clone(),
                    ActiveView::Helm(helm) => self.filter_buffer = helm.filter_query.clone(),
                    ActiveView::HelmDetail(detail) => {
                        self.filter_buffer = detail.search_query.clone()
                    }
                    ActiveView::Argo(argo) => self.filter_buffer = argo.filter_query.clone(),
                    ActiveView::ArgoDetail(detail) => {
                        self.filter_buffer = detail.search_query.clone()
                    }
                    ActiveView::Bgp(bgp) => self.filter_buffer = bgp.search_query.clone(),
                    ActiveView::Changed(changed) => {
                        self.filter_buffer = changed.filter_query.clone()
                    }
                    _ => {}
                }
            }
            // Next search match in text views (Describe, YAML, Logs, HelmDetail)
            KeyCode::Char('n')
                if matches!(
                    self.active_view,
                    ActiveView::Describe(_)
                        | ActiveView::Yaml(_)
                        | ActiveView::Logs(_)
                        | ActiveView::HelmDetail(_)
                ) =>
            {
                match &mut self.active_view {
                    ActiveView::Describe(desc) => desc.next_match(),
                    ActiveView::Yaml(yaml) => yaml.next_match(),
                    ActiveView::Logs(logs) => logs.next_match(),
                    ActiveView::HelmDetail(detail) => detail.next_match(),
                    _ => {}
                }
            }
            // Previous search match in text views (Describe, YAML, Logs, HelmDetail)
            KeyCode::Char('N')
                if matches!(
                    self.active_view,
                    ActiveView::Describe(_)
                        | ActiveView::Yaml(_)
                        | ActiveView::Logs(_)
                        | ActiveView::HelmDetail(_)
                ) =>
            {
                match &mut self.active_view {
                    ActiveView::Describe(desc) => desc.prev_match(),
                    ActiveView::Yaml(yaml) => yaml.prev_match(),
                    ActiveView::Logs(logs) => logs.prev_match(),
                    ActiveView::HelmDetail(detail) => detail.prev_match(),
                    _ => {}
                }
            }
            // Open Help Modal
            KeyCode::Char('?')
                if !matches!(self.active_view, ActiveView::Assistant)
                    || self.assistant_state.input.is_empty() =>
            {
                self.show_help = true;
            }
            // Toggle All Namespaces vs Active Namespace (or Summarise in Overview)
            KeyCode::Char('a')
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && !matches!(self.active_view, ActiveView::Assistant) =>
            {
                if matches!(self.active_view, ActiveView::Overview(_)) {
                    self.handle_view_key_event(key).await;
                    return;
                }
                if self.active_namespace.is_empty() {
                    let target = if self.last_active_namespace.is_empty() {
                        "default".to_string()
                    } else {
                        self.last_active_namespace.clone()
                    };
                    self.switch_namespace(target).await;
                } else {
                    self.last_active_namespace = self.active_namespace.clone();
                    self.switch_namespace(String::new()).await;
                }
            }
            // Quick context hotkeys F1-F10
            KeyCode::F(n) => {
                let idx = (n.saturating_sub(1)) as usize;
                if let Some(ctx) = self.contexts.get(idx) {
                    self.switch_context(ctx.name.clone()).await;
                }
            }
            // Switch context picker dialog
            KeyCode::Char('x') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_context_picker();
            }
            // Pop View Stack / Back
            KeyCode::Esc => {
                if matches!(self.active_view, ActiveView::Assistant) {
                    if !self.assistant_state.slash_suggestions.is_empty() {
                        self.assistant_state.slash_suggestions.clear();
                        return;
                    }
                    if self.assistant_state.selection.is_some() {
                        self.assistant_state.clear_selection();
                        return;
                    }
                    // A busy turn is not cancelled here: Esc leaves it running
                    // in the background, and only Ctrl+c cancels it.
                }
                if let ActiveView::Yaml(ref mut yaml) = self.active_view {
                    if yaml.selection.is_some() {
                        yaml.clear_selection();
                        return;
                    }
                    if !yaml.search_query.is_empty() {
                        yaml.clear_search();
                        self.filter_buffer.clear();
                        return;
                    }
                }
                if let ActiveView::Describe(ref mut desc) = self.active_view {
                    if !desc.search_query.is_empty() {
                        desc.clear_search();
                        self.filter_buffer.clear();
                        return;
                    }
                }
                if let ActiveView::Logs(ref mut logs) = self.active_view {
                    if !logs.search_query.is_empty() {
                        logs.clear_search();
                        self.filter_buffer.clear();
                        return;
                    }
                }
                let has_table_filter = if let ActiveView::Table(t) = &self.active_view {
                    t.filtered_indices.len() != t.raw_items.len()
                        || t.active_reason_filter.is_some()
                } else {
                    false
                };
                if !self.filter_buffer.is_empty() || has_table_filter {
                    self.clear_current_filter();
                } else if let Some(prev_view) = self.nav_stack.pop() {
                    self.stop_active_log_stream();
                    self.active_view = prev_view;
                    self.restart_active_watch().await;
                } else if matches!(self.active_view, ActiveView::Top(_)) {
                    self.switch_view_to_kind(ResourceKind::Pods).await;
                }
            }
            // Toggle AI Assistant Drawer (or Reason Rail on wide Events table, or cycle segment on Workloads)
            KeyCode::Tab => {
                if matches!(self.active_view, ActiveView::Assistant) {
                    if !self.assistant_state.slash_suggestions.is_empty() {
                        self.assistant_state.apply_selected_slash_suggestion();
                        return;
                    }
                    if let Some(prev) = self.nav_stack.pop() {
                        self.active_view = prev;
                    }
                    return;
                }
                let mut cycled_segment = None;
                if let ActiveView::Table(ref mut table) = self.active_view {
                    if table.kind == ResourceKind::Workloads {
                        table.workload_segment = table.workload_segment.next();
                        cycled_segment = Some(table.workload_segment.display_name());
                        table.apply_filter(&self.filter_buffer);
                    } else if table.kind == ResourceKind::Events {
                        let width = table.last_area_width.get();
                        if width >= 110 {
                            table.toggle_reason_rail_focus();
                            return;
                        }
                    }
                }
                if let ActiveView::GpuInfo(ref mut gpu) = self.active_view {
                    gpu.toggle_pane();
                    return;
                }
                if let ActiveView::Bgp(ref mut bgp) = self.active_view {
                    bgp.next_tab();
                    return;
                }
                if let ActiveView::Topology(ref mut topo) = self.active_view {
                    topo.select_next_lane();
                    return;
                }
                if let ActiveView::Top(ref mut top) = self.active_view {
                    top.toggle_tab();
                    return;
                }
                if let ActiveView::HelmDetail(ref mut detail) = self.active_view {
                    detail.next_tab();
                    return;
                }
                if let ActiveView::ArgoDetail(ref mut detail) = self.active_view {
                    detail.next_tab();
                    return;
                }
                if let ActiveView::Changed(ref mut changed) = self.active_view {
                    changed.toggle_tab();
                    return;
                }
                if let Some(seg_name) = cycled_segment {
                    self.set_toast(format!("Segment: {}", seg_name), Theme::status_ok());
                    return;
                }
                let prev = std::mem::replace(&mut self.active_view, ActiveView::Assistant);
                self.nav_stack.push(prev);
            }
            // View-specific keybindings
            _ => self.handle_view_key_event(key).await,
        }
    }

    async fn handle_view_key_event(&mut self, key: KeyEvent) {
        match &mut self.active_view {
            ActiveView::Table(table) => {
                let sel_name = table.selected_resource_name();
                let sel_ns = table.selected_namespace();
                let row_kind = table.selected_resource_kind().unwrap_or_default();
                let kind_str = if table.kind == ResourceKind::Workloads && !row_kind.is_empty() {
                    row_kind.clone()
                } else {
                    table
                        .kind
                        .k8s_kind()
                        .map(String::from)
                        .unwrap_or_else(|| table.kind.to_string())
                };
                let table_kind = table.kind.clone();
                // A CRD row knows its group and version. Pin them, so the
                // object is fetched from that CRD and not from whichever
                // CRD in discovery happens to share its kind name.
                let crd_api_version = match &table.kind {
                    ResourceKind::CustomResource(crd) if crd.group.is_empty() => {
                        Some(crd.version.clone())
                    }
                    ResourceKind::CustomResource(crd) => {
                        Some(format!("{}/{}", crd.group, crd.version))
                    }
                    _ => None,
                };

                if table.kind == ResourceKind::Events && table.reason_rail_focused {
                    let tallies = crate::views::reason_rail::tally_event_reasons(&table.raw_items);
                    match key.code {
                        KeyCode::Esc | KeyCode::Tab | KeyCode::Char('R') => {
                            table.reason_rail_focused = false;
                            return;
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            table.select_prev_reason();
                            return;
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            table.select_next_reason(tallies.len());
                            return;
                        }
                        KeyCode::Enter => {
                            let reason_opt = tallies
                                .get(table.selected_reason_idx)
                                .map(|t| t.reason.clone());
                            if let Some(r) = reason_opt {
                                table.set_reason_filter(Some(r.clone()), &self.filter_buffer);
                                table.reason_rail_focused = false;
                                self.set_toast(
                                    format!("Filtered events by reason: {}", r),
                                    Theme::status_ok(),
                                );
                            } else {
                                table.reason_rail_focused = false;
                            }
                            return;
                        }
                        KeyCode::Char('c') | KeyCode::Backspace => {
                            table.set_reason_filter(None, &self.filter_buffer);
                            table.reason_rail_focused = false;
                            self.set_toast(
                                "Cleared event reason filter".to_string(),
                                Theme::status_ok(),
                            );
                            return;
                        }
                        _ => {}
                    }
                }

                match key.code {
                    KeyCode::Char('j') | KeyCode::Down => {
                        self.toast = None;
                        table.select_next();
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        self.toast = None;
                        table.select_prev();
                    }
                    KeyCode::Char('g') | KeyCode::Home => {
                        self.toast = None;
                        table.select_top();
                    }
                    KeyCode::Char('G') | KeyCode::End => {
                        self.toast = None;
                        table.select_bottom();
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.toast = None;
                        table.page_up(10);
                    }
                    KeyCode::PageUp => {
                        self.toast = None;
                        table.page_up(10);
                    }
                    KeyCode::PageDown => {
                        self.toast = None;
                        table.page_down(10);
                    }
                    KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        // Ctrl+d -> Delete resource confirmation (single or bulk marked)
                        if !table.marked_indices.is_empty() {
                            let mut targets: Vec<(String, String, String)> = Vec::new();
                            let mut sorted_indices: Vec<usize> =
                                table.marked_indices.iter().copied().collect();
                            sorted_indices.sort_unstable();
                            for idx in sorted_indices {
                                if let Some(item) = table.raw_items.get(idx) {
                                    let item_name = crate::views::resource_table::extract_field_str(
                                        item, "name",
                                    );
                                    let mut item_ns =
                                        crate::views::resource_table::extract_field_str(
                                            item,
                                            "namespace",
                                        );
                                    if item_ns.is_empty() {
                                        item_ns = if self.active_namespace.is_empty() {
                                            "default".to_string()
                                        } else {
                                            self.active_namespace.clone()
                                        };
                                    }
                                    let item_kind = item
                                        .get("kind")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or(&kind_str)
                                        .to_string();
                                    if !item_name.is_empty() {
                                        targets.push((item_kind, item_ns, item_name));
                                    }
                                }
                            }
                            if !targets.is_empty() {
                                let count = targets.len();
                                let title = format!("Delete {} Marked Resources", count);
                                let message = format!(
                                    "Are you sure you want to delete {} marked resources?",
                                    count
                                );
                                let action_name = format!(
                                    "bulk_delete:{}",
                                    serde_json::to_string(&targets).unwrap_or_default()
                                );
                                self.modal = Some(Modal::Confirm {
                                    title,
                                    message,
                                    action_name,
                                    is_destructive: true,
                                });
                            }
                        } else if let Some(name) = sel_name {
                            let ns = sel_ns
                                .clone()
                                .unwrap_or_else(|| self.active_namespace.clone());
                            let query_ns = if ns.is_empty() {
                                "default".to_string()
                            } else {
                                ns
                            };
                            self.modal = Some(Modal::Confirm {
                                title: format!("Delete {} [{}]", kind_str, name),
                                message: format!(
                                    "Are you sure you want to delete {} '{}' in namespace '{}'?",
                                    kind_str, name, query_ns
                                ),
                                action_name: format!("delete:{}:{}:{}", kind_str, query_ns, name),
                                is_destructive: true,
                            });
                        }
                    }
                    KeyCode::Char(' ') => table.toggle_mark_selected(),
                    KeyCode::Char('r') => {
                        if self.cluster_unreachable || table.raw_items.is_empty() {
                            self.connection_attempt_start = Instant::now();
                            self.cluster_unreachable = false;
                            table.is_loading = true;
                            self.set_toast(
                                "Retrying cluster connection...".to_string(),
                                Theme::status_ok(),
                            );
                            self.refresh_cluster_info();
                            self.refresh_cluster_overview();
                            self.refresh_crds();
                            self.restart_active_watch().await;
                            return;
                        }

                        // Rollout restart (r or Ctrl+r)
                        let is_restartable = matches!(
                            table_kind,
                            ResourceKind::Deployments
                                | ResourceKind::StatefulSets
                                | ResourceKind::DaemonSets
                        ) || (table_kind == ResourceKind::Workloads
                            && matches!(
                                row_kind.as_str(),
                                "Deployment" | "StatefulSet" | "DaemonSet"
                            ));

                        if !is_restartable {
                            if table_kind == ResourceKind::Workloads {
                                self.set_toast(format!("Rollout restart is only available for Deployments, StatefulSets, and DaemonSets (selected is {})", row_kind), Theme::status_warn());
                            } else {
                                self.set_toast("Rollout restart is only available for Deployments, StatefulSets, and DaemonSets".to_string(), Theme::status_warn());
                            }
                            return;
                        }
                        if let Some(name) = sel_name {
                            let ns = sel_ns
                                .clone()
                                .unwrap_or_else(|| self.active_namespace.clone());
                            let query_ns = if ns.is_empty() {
                                "default".to_string()
                            } else {
                                ns
                            };
                            self.modal = Some(Modal::Confirm {
                                title: format!("Restart Workload [{}]", name),
                                message: format!("Trigger zero-downtime rollout restart for {} '{}' in namespace '{}'?", kind_str, name, query_ns),
                                action_name: format!("restart:{}:{}:{}", kind_str, query_ns, name),
                                is_destructive: false,
                            });
                        }
                    }
                    KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        // Scale workload (Ctrl+s)
                        let is_scalable = matches!(
                            table_kind,
                            ResourceKind::Deployments | ResourceKind::StatefulSets
                        ) || (table_kind == ResourceKind::Workloads
                            && matches!(row_kind.as_str(), "Deployment" | "StatefulSet"));

                        if !is_scalable {
                            if table_kind == ResourceKind::Workloads {
                                self.set_toast(format!("Scale is only available for Deployments and StatefulSets (selected is {})", row_kind), Theme::status_warn());
                            } else {
                                self.set_toast(
                                    "Scale is only available for Deployments and StatefulSets"
                                        .to_string(),
                                    Theme::status_warn(),
                                );
                            }
                            return;
                        }
                        if let Some(name) = sel_name {
                            self.modal = Some(Modal::Scale {
                                workload_name: name,
                                current_replicas: 1,
                                input: "1".to_string(),
                            });
                        }
                    }
                    KeyCode::Char('f') | KeyCode::Char('F') => {
                        // Port forward (f, Shift+f)
                        let is_pf_allowed = table_kind == ResourceKind::Pods
                            || table_kind == ResourceKind::Services
                            || (table_kind == ResourceKind::Workloads && row_kind == "Pod");

                        if !is_pf_allowed {
                            if table_kind == ResourceKind::Workloads {
                                self.set_toast(
                                    format!(
                                        "Port forward is only available for Pods (selected is {})",
                                        row_kind
                                    ),
                                    Theme::status_warn(),
                                );
                            } else {
                                self.set_toast(
                                    "Port forward is only available for Pods and Services"
                                        .to_string(),
                                    Theme::status_warn(),
                                );
                            }
                            return;
                        }

                        let target_kind = if table_kind == ResourceKind::Services {
                            "Service"
                        } else {
                            "Pod"
                        }
                        .to_string();
                        let ns = sel_ns
                            .clone()
                            .unwrap_or_else(|| self.active_namespace.clone());

                        if key.code == KeyCode::Char('F') {
                            let has_active = if let Some(target_name) = &sel_name {
                                table
                                    .active_port_forwards
                                    .contains_key(&(ns.clone(), target_name.clone()))
                                    || table
                                        .active_port_forwards
                                        .contains_key(&(String::new(), target_name.clone()))
                            } else {
                                false
                            };
                            if has_active {
                                self.close_selected_port_forward().await;
                                return;
                            }
                        }

                        if let Some(target_name) = sel_name {
                            let mut detected_port = table.selected_item().and_then(|item| {
                                item.pointer("/spec/containers/0/ports/0/containerPort")
                                    .and_then(|v| v.as_u64())
                                    .map(|p| p as u16)
                                    .or_else(|| {
                                        item.pointer("/spec/ports/0/port")
                                            .and_then(|v| v.as_u64())
                                            .map(|p| p as u16)
                                    })
                            });

                            if detected_port.is_none() {
                                if let Ok(client) =
                                    self.client_cache.get(&self.active_context).await
                                {
                                    if target_kind == "Service" {
                                        let api: kube::Api<k8s_openapi::api::core::v1::Service> =
                                            kube::Api::namespaced(client, &ns);
                                        if let Ok(svc) = api.get(&target_name).await {
                                            if let Some(spec) = svc.spec {
                                                if let Some(ports) = spec.ports {
                                                    if let Some(p) = ports.first() {
                                                        detected_port = Some(p.port as u16);
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        let api: kube::Api<k8s_openapi::api::core::v1::Pod> =
                                            kube::Api::namespaced(client, &ns);
                                        if let Ok(pod) = api.get(&target_name).await {
                                            if let Some(spec) = pod.spec {
                                                for container in spec.containers {
                                                    if let Some(ports) = container.ports {
                                                        if let Some(p) = ports.first() {
                                                            detected_port =
                                                                Some(p.container_port as u16);
                                                            break;
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            let target_port = detected_port.unwrap_or(8080);
                            self.modal = Some(Modal::PortForward {
                                pod_name: target_name,
                                namespace: ns,
                                container_port: target_port,
                                local_port_input: target_port.to_string(),
                                kind: target_kind,
                            });
                        }
                    }
                    KeyCode::Char('w') if table_kind == ResourceKind::Events => {
                        let active = table.toggle_warning_triage(&self.filter_buffer);
                        let count = table.filtered_indices.len();
                        if active {
                            self.set_toast(
                                format!("Warning Triage: ON ({} warnings)", count),
                                Theme::status_warn(),
                            );
                        } else {
                            self.set_toast(
                                format!("Warning Triage: OFF (all {} events)", count),
                                Theme::status_ok(),
                            );
                        }
                    }
                    KeyCode::Char('R') if table_kind == ResourceKind::Events => {
                        let width = table.last_area_width.get();
                        if width >= 110 {
                            table.toggle_reason_rail_focus();
                        } else {
                            let tallies =
                                crate::views::reason_rail::tally_event_reasons(&table.raw_items);
                            self.modal = Some(Modal::ReasonRail {
                                tallies,
                                selected_idx: table.selected_reason_idx,
                                active_filter: table.active_reason_filter.clone(),
                            });
                        }
                    }
                    KeyCode::Char('m')
                        if table_kind == ResourceKind::Pods
                            || table_kind == ResourceKind::Nodes
                            || table_kind == ResourceKind::Workloads =>
                    {
                        if table_kind == ResourceKind::Workloads && row_kind != "Pod" {
                            self.set_toast(
                                format!(
                                    "Metrics timeline is only available for Pods (selected is {})",
                                    row_kind
                                ),
                                Theme::status_warn(),
                            );
                            return;
                        }
                        if let Some(name) = sel_name {
                            let target_kind = if table_kind == ResourceKind::Nodes {
                                "Node".to_string()
                            } else {
                                "Pod".to_string()
                            };
                            let ns = if table_kind == ResourceKind::Nodes {
                                None
                            } else {
                                sel_ns.or_else(|| {
                                    if self.active_namespace.is_empty() {
                                        None
                                    } else {
                                        Some(self.active_namespace.clone())
                                    }
                                })
                            };
                            let samples = if target_kind == "Node" {
                                self.refresh_node_metrics();
                                self.node_metrics_history
                                    .get(&name)
                                    .map(|h| h.iter().cloned().collect())
                                    .unwrap_or_default()
                            } else {
                                self.refresh_pod_metrics();
                                self.pod_metrics_history
                                    .get(&name)
                                    .map(|h| h.iter().cloned().collect())
                                    .unwrap_or_default()
                            };
                            let panel_state =
                                crate::views::metrics_panel_view::MetricsPanelState::new(
                                    target_kind,
                                    name,
                                    ns,
                                    samples,
                                );
                            self.modal = Some(Modal::MetricsTimeline(panel_state));
                        }
                    }
                    KeyCode::Char('l') => {
                        // 1. Multi-pod logs from marked items
                        if table.marked_indices.len() > 1 {
                            let mut marked_pods: Vec<String> = Vec::new();
                            let mut common_ns: Option<String> = None;
                            for &idx in &table.marked_indices {
                                if let Some(item) = table.raw_items.get(idx) {
                                    let kind =
                                        item.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                                    let is_pod = table_kind == ResourceKind::Pods
                                        || kind.eq_ignore_ascii_case("Pod");
                                    if is_pod {
                                        if let Some(pname) =
                                            item.get("name").and_then(|v| v.as_str())
                                        {
                                            marked_pods.push(pname.to_string());
                                            if common_ns.is_none() {
                                                common_ns = item
                                                    .get("namespace")
                                                    .and_then(|v| v.as_str())
                                                    .map(String::from);
                                            }
                                        }
                                    }
                                }
                            }
                            if marked_pods.len() > 1 {
                                let label = format!("{} pods", marked_pods.len());
                                self.open_multi_pod_logs_view(label, common_ns, marked_pods)
                                    .await;
                                return;
                            }
                        }

                        // 2. Workload multi-pod logs (Deployment, StatefulSet, DaemonSet, Job)
                        let is_workload = matches!(
                            table_kind,
                            ResourceKind::Deployments
                                | ResourceKind::StatefulSets
                                | ResourceKind::DaemonSets
                                | ResourceKind::Jobs
                        ) || (table_kind == ResourceKind::Workloads
                            && matches!(
                                row_kind.as_str(),
                                "Deployment" | "StatefulSet" | "DaemonSet" | "Job"
                            ));

                        if is_workload {
                            if let Some(wname) = sel_name {
                                let ns = sel_ns
                                    .clone()
                                    .or_else(|| {
                                        if self.active_namespace.is_empty() {
                                            None
                                        } else {
                                            Some(self.active_namespace.clone())
                                        }
                                    })
                                    .unwrap_or_else(|| "default".to_string());
                                let target_kind = if table_kind == ResourceKind::Workloads {
                                    row_kind.clone()
                                } else {
                                    table_kind.k8s_kind().unwrap_or("Deployment").to_string()
                                };
                                let pods = self.get_workload_pods(&target_kind, &wname, &ns).await;
                                if !pods.is_empty() {
                                    self.open_multi_pod_logs_view(wname, Some(ns), pods).await;
                                    return;
                                } else {
                                    self.set_toast(
                                        format!(
                                            "No running pods found for {}/{}",
                                            target_kind, wname
                                        ),
                                        Theme::status_warn(),
                                    );
                                    return;
                                }
                            }
                        }

                        // 3. Single pod logs
                        let (pod_name, target_ns) = if table_kind == ResourceKind::Events {
                            if let Some(item) = table.selected_item() {
                                let (obj_kind, obj_name) = parse_involved_object(item);
                                if obj_kind.eq_ignore_ascii_case("Pod") {
                                    (
                                        Some(obj_name),
                                        sel_ns.clone().or_else(|| {
                                            if self.active_namespace.is_empty() {
                                                None
                                            } else {
                                                Some(self.active_namespace.clone())
                                            }
                                        }),
                                    )
                                } else {
                                    self.set_toast(
                                        format!(
                                            "Logs only available for Pods (event target is {})",
                                            obj_kind
                                        ),
                                        Theme::status_warn(),
                                    );
                                    (None, None)
                                }
                            } else {
                                (None, None)
                            }
                        } else if table_kind == ResourceKind::Workloads {
                            if row_kind == "Pod" {
                                (
                                    sel_name.clone(),
                                    sel_ns.clone().or_else(|| {
                                        if self.active_namespace.is_empty() {
                                            None
                                        } else {
                                            Some(self.active_namespace.clone())
                                        }
                                    }),
                                )
                            } else {
                                self.set_toast(format!("Logs only available for Pods or Workloads (selected is {})", row_kind), Theme::status_warn());
                                (None, None)
                            }
                        } else if table_kind == ResourceKind::Pods {
                            (
                                sel_name.clone(),
                                sel_ns.clone().or_else(|| {
                                    if self.active_namespace.is_empty() {
                                        None
                                    } else {
                                        Some(self.active_namespace.clone())
                                    }
                                }),
                            )
                        } else {
                            self.set_toast(
                                "Logs are only available for Pods and Workloads".to_string(),
                                Theme::status_warn(),
                            );
                            (None, None)
                        };

                        if let Some(pod_name) = pod_name {
                            self.prompt_pod_logs(pod_name, target_ns).await;
                        }
                    }
                    KeyCode::Char('s') => {
                        // Shell / Exec
                        if table_kind == ResourceKind::Nodes {
                            if let Some(node_name) = sel_name {
                                self.requires_terminal_suspend =
                                    Some(SuspendAction::NodeShell { node: node_name });
                            }
                        } else if table_kind == ResourceKind::Workloads && row_kind != "Pod" {
                            self.set_toast(
                                format!("Shell only available for Pods (selected is {})", row_kind),
                                Theme::status_warn(),
                            );
                        } else if table_kind == ResourceKind::Pods
                            || (table_kind == ResourceKind::Workloads && row_kind == "Pod")
                        {
                            if let Some(pod_name) = sel_name {
                                let target_ns = sel_ns.or_else(|| {
                                    if self.active_namespace.is_empty() {
                                        None
                                    } else {
                                        Some(self.active_namespace.clone())
                                    }
                                });
                                self.prompt_pod_shell(pod_name, target_ns).await;
                            }
                        } else {
                            self.set_toast(
                                "Shell only available for Pods and Nodes".to_string(),
                                Theme::status_warn(),
                            );
                        }
                    }
                    KeyCode::Char('S') | KeyCode::Char('h') => {
                        if table_kind == ResourceKind::Nodes {
                            if let Some(node_name) = sel_name {
                                let destination = table
                                    .selected_item()
                                    .and_then(|item| {
                                        item.get("internalIp").and_then(|v| v.as_str()).or_else(
                                            || item.get("externalIp").and_then(|v| v.as_str()),
                                        )
                                    })
                                    .unwrap_or(&node_name)
                                    .to_string();
                                let cursor_pos = destination.chars().count();
                                self.modal = Some(Modal::NodeSsh {
                                    node_name,
                                    destination_input: destination,
                                    cursor_pos,
                                });
                            }
                        }
                    }
                    KeyCode::Char('c')
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        if table_kind == ResourceKind::Events {
                            if let Some(item) = table.selected_item() {
                                let summary = format_event_summary(item);
                                let sum_clone = summary.clone();
                                tokio::spawn(async move {
                                    let _ = copy_to_clipboard(&sum_clone);
                                });
                                self.set_toast(
                                    "✓ Copied event message to clipboard".to_string(),
                                    Theme::status_ok(),
                                );
                            }
                        } else {
                            let names_to_copy: Vec<String> = if !table.marked_indices.is_empty() {
                                table
                                    .marked_indices
                                    .iter()
                                    .filter_map(|&idx| {
                                        table.raw_items.get(idx).and_then(|item| {
                                            item.get("name")
                                                .or_else(|| item.pointer("/metadata/name"))
                                                .and_then(|v| v.as_str())
                                                .map(String::from)
                                        })
                                    })
                                    .collect()
                            } else if let Some(name) = sel_name.clone() {
                                vec![name]
                            } else {
                                Vec::new()
                            };

                            if !names_to_copy.is_empty() {
                                let text = names_to_copy.join("\n");
                                let count = names_to_copy.len();
                                let first_name = names_to_copy[0].clone();
                                tokio::spawn(async move {
                                    let _ = copy_to_clipboard(&text);
                                });
                                if count == 1 {
                                    self.set_toast(
                                        format!("✓ Copied '{}' to clipboard", first_name),
                                        Theme::status_ok(),
                                    );
                                } else {
                                    self.set_toast(
                                        format!("✓ Copied {} resource names to clipboard", count),
                                        Theme::status_ok(),
                                    );
                                }
                            }
                        }
                    }
                    KeyCode::Char('C')
                        if key.modifiers.contains(KeyModifiers::SHIFT)
                            || key.modifiers.contains(KeyModifiers::NONE) =>
                    {
                        if let Some(item) = table.selected_item() {
                            let yaml_str = srelens_capability::yaml::to_string(item).unwrap_or_default();
                            tokio::spawn(async move {
                                let _ = copy_to_clipboard(&yaml_str);
                            });
                            self.set_toast(
                                "✓ Copied resource YAML to clipboard".to_string(),
                                Theme::status_ok(),
                            );
                        }
                    }
                    KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if table_kind == ResourceKind::Events {
                            if let Some(item) = table.selected_item() {
                                let (obj_kind, obj_name) = parse_involved_object(item);
                                if !obj_name.is_empty() {
                                    let link = crate::deep_link::DeepLink::Resource {
                                        context: self.active_context.clone(),
                                        namespace: sel_ns.clone(),
                                        kind: obj_kind,
                                        name: obj_name,
                                    };
                                    let url = link.to_url();
                                    let url_clone = url.clone();
                                    tokio::spawn(async move {
                                        let _ = copy_to_clipboard(&url_clone);
                                    });
                                    self.set_toast(
                                        format!("✓ Copied deep link: {}", url),
                                        Theme::status_ok(),
                                    );
                                }
                            }
                        } else if let Some(name) = sel_name.clone() {
                            let link = crate::deep_link::DeepLink::Resource {
                                context: self.active_context.clone(),
                                namespace: sel_ns.clone(),
                                kind: kind_str.clone(),
                                name,
                            };
                            let url = link.to_url();
                            let url_clone = url.clone();
                            tokio::spawn(async move {
                                let _ = copy_to_clipboard(&url_clone);
                            });
                            self.set_toast(
                                format!("✓ Copied deep link: {}", url),
                                Theme::status_ok(),
                            );
                        }
                    }
                    KeyCode::Char('y') | KeyCode::Char('v') => {
                        // View YAML manifest
                        if table_kind == ResourceKind::Events {
                            if let Some(item) = table.selected_item() {
                                let (obj_kind, obj_name) = parse_involved_object(item);
                                if !obj_name.is_empty() {
                                    self.open_yaml_view(obj_name, obj_kind, sel_ns.clone())
                                        .await;
                                }
                            }
                        } else if let Some(name) = sel_name.clone() {
                            self.open_yaml_view_in_group(
                                name,
                                kind_str.clone(),
                                sel_ns.clone(),
                                crd_api_version.clone(),
                            )
                            .await;
                        }
                    }
                    KeyCode::Char('d') => {
                        // Describe resource
                        if table_kind == ResourceKind::Events {
                            if let Some(item) = table.selected_item() {
                                let (obj_kind, obj_name) = parse_involved_object(item);
                                if !obj_name.is_empty() {
                                    self.open_describe_view(obj_name, obj_kind, sel_ns.clone())
                                        .await;
                                }
                            }
                        } else if let Some(name) = sel_name.clone() {
                            self.open_describe_view_in_group(
                                name,
                                kind_str.clone(),
                                sel_ns.clone(),
                                crd_api_version.clone(),
                            )
                            .await;
                        }
                    }
                    KeyCode::Char('e') => {
                        // Edit YAML in $EDITOR
                        if let Some(name) = sel_name.clone() {
                            self.open_yaml_view_in_group(
                                name,
                                kind_str.clone(),
                                sel_ns.clone(),
                                crd_api_version.clone(),
                            )
                            .await;
                            self.requires_terminal_suspend = Some(SuspendAction::EditYaml);
                        }
                    }
                    KeyCode::Char('x') => {
                        // Open Quick Actions & Incident Palette
                        if table_kind == ResourceKind::Events {
                            if let Some(item) = table.selected_item() {
                                let (obj_kind, obj_name) = parse_involved_object(item);
                                if !obj_name.is_empty() {
                                    self.open_action_palette(obj_kind, obj_name, sel_ns.clone());
                                }
                            }
                        } else if let Some(name) = sel_name.clone() {
                            self.open_action_palette(kind_str.clone(), name, sel_ns.clone());
                        }
                    }
                    KeyCode::Char('t') => {
                        // Open Resource Relationship Tree
                        if table_kind == ResourceKind::Events {
                            if let Some(item) = table.selected_item() {
                                let (obj_kind, obj_name) = parse_involved_object(item);
                                if !obj_name.is_empty() {
                                    self.open_resource_tree(
                                        obj_kind,
                                        obj_name,
                                        sel_ns.clone(),
                                        None,
                                    );
                                }
                            }
                        } else if let Some(name) = sel_name.clone() {
                            self.open_resource_tree(
                                kind_str.clone(),
                                name,
                                sel_ns.clone(),
                                crd_api_version.clone(),
                            );
                        }
                    }
                    KeyCode::Enter => {
                        // Drill-down / Activate resource
                        if table_kind == ResourceKind::Namespaces {
                            if let Some(ns_name) = sel_name {
                                self.switch_namespace(ns_name).await;
                                self.switch_view_to_kind(ResourceKind::Pods).await;
                            }
                        } else if table_kind == ResourceKind::CustomResourceDefinitions {
                            if let Some(crd_name) = sel_name {
                                if let Some(crd) = self
                                    .crds
                                    .iter()
                                    .find(|c| {
                                        c.crd_name == crd_name
                                            || c.kind.eq_ignore_ascii_case(&crd_name)
                                            || c.plural.eq_ignore_ascii_case(&crd_name)
                                    })
                                    .cloned()
                                {
                                    self.switch_view_to_crd(crd).await;
                                }
                            }
                        } else if table_kind == ResourceKind::Pods {
                            if let Some(pod_name) = sel_name {
                                let target_ns = sel_ns.or_else(|| {
                                    if self.active_namespace.is_empty() {
                                        None
                                    } else {
                                        Some(self.active_namespace.clone())
                                    }
                                });
                                self.prompt_pod_logs(pod_name, target_ns).await;
                            }
                        } else if matches!(
                            table_kind,
                            ResourceKind::Deployments
                                | ResourceKind::DaemonSets
                                | ResourceKind::StatefulSets
                        ) {
                            if let Some(name) = sel_name {
                                self.switch_view_to_kind(ResourceKind::Pods).await;
                                if let ActiveView::Table(t) = &mut self.active_view {
                                    t.apply_filter(&name);
                                }
                                self.filter_buffer = name;
                            }
                        } else if table_kind == ResourceKind::Events {
                            if let Some(item) = table.selected_item() {
                                let (obj_kind, obj_name) = parse_involved_object(item);
                                if !obj_kind.is_empty() && !obj_name.is_empty() {
                                    if obj_kind.eq_ignore_ascii_case("Pod") {
                                        self.switch_view_to_kind(ResourceKind::Pods).await;
                                        if let ActiveView::Table(t) = &mut self.active_view {
                                            t.apply_filter(&obj_name);
                                        }
                                        self.filter_buffer = obj_name.clone();
                                        self.set_toast(
                                            format!("Jumped to Pod '{}'", obj_name),
                                            Theme::status_ok(),
                                        );
                                    } else if let Some(target_cmd) =
                                        crate::commands::resolve_command_with_crds(
                                            &obj_kind, &self.crds,
                                        )
                                    {
                                        self.execute_view_target(target_cmd).await;
                                        if let ActiveView::Table(t) = &mut self.active_view {
                                            t.apply_filter(&obj_name);
                                        }
                                        self.filter_buffer = obj_name.clone();
                                        self.set_toast(
                                            format!("Jumped to {} '{}'", obj_kind, obj_name),
                                            Theme::status_ok(),
                                        );
                                    } else {
                                        self.open_describe_view(obj_name, obj_kind, sel_ns.clone())
                                            .await;
                                    }
                                }
                            }
                        } else if table_kind == ResourceKind::Workloads {
                            if let Some(name) = sel_name {
                                let target_ns = sel_ns.or_else(|| {
                                    if self.active_namespace.is_empty() {
                                        None
                                    } else {
                                        Some(self.active_namespace.clone())
                                    }
                                });
                                match row_kind.as_str() {
                                    "Pod" => {
                                        self.prompt_pod_logs(name, target_ns).await;
                                    }
                                    "Deployment" | "StatefulSet" | "DaemonSet" => {
                                        self.switch_view_to_kind(ResourceKind::Pods).await;
                                        if let ActiveView::Table(t) = &mut self.active_view {
                                            t.apply_filter(&name);
                                        }
                                        self.filter_buffer = name;
                                    }
                                    "CronJob" => {
                                        self.open_describe_view(
                                            name,
                                            "CronJob".to_string(),
                                            target_ns,
                                        )
                                        .await;
                                    }
                                    _ => {
                                        self.open_describe_view(name, row_kind.clone(), target_ns)
                                            .await;
                                    }
                                }
                            }
                        } else if table_kind == ResourceKind::Nodes {
                            if let Some(name) = sel_name {
                                self.open_node_inspector(name);
                            }
                        } else {
                            if let Some(name) = sel_name {
                                self.open_describe_view_in_group(
                                    name,
                                    kind_str,
                                    sel_ns,
                                    crd_api_version,
                                )
                                .await;
                            }
                        }
                    }
                    _ => {}
                }
            }
            ActiveView::Yaml(yaml) => match key.code {
                KeyCode::Char('j') | KeyCode::Down => yaml.scroll_down(1),
                KeyCode::Char('k') | KeyCode::Up => yaml.scroll_up(1),
                KeyCode::Char('g') | KeyCode::Home => yaml.scroll_top(),
                KeyCode::Char('G') | KeyCode::End => yaml.scroll_bottom(),
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    yaml.scroll_up(10)
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    yaml.scroll_down(10)
                }
                KeyCode::Char('e') => {
                    self.requires_terminal_suspend = Some(SuspendAction::EditYaml);
                }
                KeyCode::Char('c') | KeyCode::Char('y')
                    if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    if let Some(selected) = yaml.selected_text() {
                        tokio::spawn(async move {
                            let _ = copy_to_clipboard(&selected);
                        });
                        self.set_toast(
                            "✓ Copied selection to clipboard".to_string(),
                            Theme::status_ok(),
                        );
                    } else {
                        let content = yaml.yaml_content.clone();
                        tokio::spawn(async move {
                            let _ = copy_to_clipboard(&content);
                        });
                        self.set_toast(
                            "✓ Copied YAML to clipboard".to_string(),
                            Theme::status_ok(),
                        );
                    }
                }
                KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let link = crate::deep_link::DeepLink::Resource {
                        context: self.active_context.clone(),
                        namespace: yaml.namespace.clone(),
                        kind: yaml.resource_kind.clone(),
                        name: yaml.resource_name.clone(),
                    };
                    let url = link.to_url();
                    let url_clone = url.clone();
                    tokio::spawn(async move {
                        let _ = copy_to_clipboard(&url_clone);
                    });
                    self.set_toast(format!("Copied deep link: {}", url), Theme::status_ok());
                }
                _ => {}
            },
            ActiveView::Describe(desc) => match key.code {
                KeyCode::Char('j') | KeyCode::Down => desc.scroll_down(1),
                KeyCode::Char('k') | KeyCode::Up => desc.scroll_up(1),
                KeyCode::Char('g') | KeyCode::Home => desc.scroll_top(),
                KeyCode::Char('G') | KeyCode::End => desc.scroll_bottom(),
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    desc.scroll_up(10)
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    desc.scroll_down(10)
                }
                KeyCode::Char('c') | KeyCode::Char('y')
                    if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    let content = desc.content.clone();
                    tokio::spawn(async move {
                        let _ = copy_to_clipboard(&content);
                    });
                    self.set_toast(
                        "Copied describe output to clipboard".to_string(),
                        Theme::status_ok(),
                    );
                }
                KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let link = crate::deep_link::DeepLink::Resource {
                        context: self.active_context.clone(),
                        namespace: desc.namespace.clone(),
                        kind: desc.resource_kind.clone(),
                        name: desc.resource_name.clone(),
                    };
                    let url = link.to_url();
                    let url_clone = url.clone();
                    tokio::spawn(async move {
                        let _ = copy_to_clipboard(&url_clone);
                    });
                    self.set_toast(format!("Copied deep link: {}", url), Theme::status_ok());
                }
                _ => {}
            },
            ActiveView::Logs(logs) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    if !logs.search_query.is_empty() {
                        logs.clear_search();
                        self.filter_buffer.clear();
                    } else {
                        self.stop_active_log_stream();
                        if let Some(prev) = self.nav_stack.pop() {
                            self.active_view = prev;
                        } else {
                            self.switch_view_to_kind(ResourceKind::Pods).await;
                        }
                        self.restart_active_watch().await;
                    }
                }
                KeyCode::Char('j') | KeyCode::Down => logs.scroll_down(1),
                KeyCode::Char('k') | KeyCode::Up => logs.scroll_up(1),
                KeyCode::Char('g') | KeyCode::Home => logs.scroll_top(),
                KeyCode::Char('G') | KeyCode::End => logs.scroll_to_bottom(),
                KeyCode::Char('h') | KeyCode::Left => logs.scroll_left(8),
                KeyCode::Char('l') | KeyCode::Right => logs.scroll_right(8),
                KeyCode::Char('0') => logs.horizontal_scroll = 0,
                KeyCode::PageUp => logs.scroll_up(10),
                KeyCode::PageDown => logs.scroll_down(10),
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    logs.scroll_up(10)
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    logs.scroll_down(10)
                }
                KeyCode::Char('f') => logs.toggle_follow(),
                KeyCode::Char('t') => logs.toggle_timestamps(),
                KeyCode::Char('p') => logs.toggle_previous(),
                KeyCode::Char('w') => logs.toggle_wrap(),
                KeyCode::Char('s') => match logs.save_to_file() {
                    Ok(path) => {
                        self.set_toast(format!("Logs saved to {}", path), Theme::status_ok())
                    }
                    Err(e) => {
                        self.set_toast(format!("Failed to save logs: {}", e), Theme::status_error())
                    }
                },
                KeyCode::Char('c') | KeyCode::Char('y')
                    if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    let text = logs.lines.join("\n");
                    let count = logs.lines.len();
                    tokio::spawn(async move {
                        let _ = copy_to_clipboard(&text);
                    });
                    self.set_toast(
                        format!("Copied {} log lines to clipboard", count),
                        Theme::status_ok(),
                    );
                }
                KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let link = crate::deep_link::DeepLink::Resource {
                        context: self.active_context.clone(),
                        namespace: Some(logs.namespace.clone()),
                        kind: "Pod".to_string(),
                        name: logs.pod_name.clone(),
                    };
                    let url = link.to_url();
                    let url_clone = url.clone();
                    tokio::spawn(async move {
                        let _ = copy_to_clipboard(&url_clone);
                    });
                    self.set_toast(format!("Copied deep link: {}", url), Theme::status_ok());
                }
                _ => {}
            },
            ActiveView::PortForwards(pf) => {
                let sel_entry = pf.selected_forward().cloned();
                match key.code {
                    KeyCode::Char('j') | KeyCode::Down => pf.select_next(),
                    KeyCode::Char('k') | KeyCode::Up => pf.select_prev(),
                    KeyCode::Char('c') | KeyCode::Char('y')
                        if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        if let Some(entry) = sel_entry {
                            let url = format!("http://127.0.0.1:{}", entry.local_port);
                            let url_clone = url.clone();
                            tokio::spawn(async move {
                                let _ = copy_to_clipboard(&url_clone);
                            });
                            self.set_toast(
                                format!("Copied forward URL: {}", url),
                                Theme::status_ok(),
                            );
                        }
                    }
                    KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if let Some(entry) = sel_entry {
                            let link = crate::deep_link::DeepLink::Resource {
                                context: self.active_context.clone(),
                                namespace: Some(entry.namespace.clone()),
                                kind: entry.target_type.clone(),
                                name: entry.target_name.clone(),
                            };
                            let url = link.to_url();
                            let url_clone = url.clone();
                            tokio::spawn(async move {
                                let _ = copy_to_clipboard(&url_clone);
                            });
                            self.set_toast(
                                format!("Copied deep link: {}", url),
                                Theme::status_ok(),
                            );
                        }
                    }
                    KeyCode::Char('d') => {
                        if let Some(entry) = sel_entry {
                            let id = entry.id.clone();
                            self.modal = Some(Modal::Confirm {
                                title: format!(
                                    "Stop Port Forward [127.0.0.1:{}]",
                                    entry.local_port
                                ),
                                message: format!(
                                    "Stop port-forward to {}/{}?",
                                    entry.target_type, entry.target_name
                                ),
                                action_name: format!("stop-pf:{}", id),
                                is_destructive: false,
                            });
                        }
                    }
                    _ => {}
                }
            }
            ActiveView::Helm(helm) => {
                let sel_rel = helm.selected_release().cloned();
                match key.code {
                    KeyCode::Char('j') | KeyCode::Down => helm.select_next(),
                    KeyCode::Char('k') | KeyCode::Up => helm.select_prev(),
                    KeyCode::Enter => {
                        if let Some(rel) = sel_rel {
                            self.open_helm_detail(rel.name, rel.namespace, HelmDetailTab::Overview);
                        }
                    }
                    KeyCode::Char('c') => {
                        if let Some(rel) = sel_rel {
                            let link = crate::deep_link::DeepLink::Resource {
                                context: self.active_context.clone(),
                                namespace: Some(rel.namespace.clone()),
                                kind: "HelmRelease".to_string(),
                                name: rel.name.clone(),
                            };
                            let url = link.to_url();
                            let url_clone = url.clone();
                            tokio::spawn(async move {
                                let _ = copy_to_clipboard(&url_clone);
                            });
                            self.set_toast(
                                format!("Copied deep link: {}", url),
                                Theme::status_ok(),
                            );
                        }
                    }
                    KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if let Some(rel) = sel_rel {
                            let link = crate::deep_link::DeepLink::Resource {
                                context: self.active_context.clone(),
                                namespace: Some(rel.namespace.clone()),
                                kind: "HelmRelease".to_string(),
                                name: rel.name.clone(),
                            };
                            let url = link.to_url();
                            let url_clone = url.clone();
                            tokio::spawn(async move {
                                let _ = copy_to_clipboard(&url_clone);
                            });
                            self.set_toast(
                                format!("Copied deep link: {}", url),
                                Theme::status_ok(),
                            );
                        }
                    }
                    KeyCode::Char('v') => {
                        if let Some(rel) = sel_rel {
                            self.open_helm_detail(
                                rel.name,
                                rel.namespace,
                                HelmDetailTab::ValuesDiff,
                            );
                        }
                    }
                    KeyCode::Char('y') => {
                        if let Some(rel) = sel_rel {
                            self.open_helm_detail(rel.name, rel.namespace, HelmDetailTab::Manifest);
                        }
                    }
                    KeyCode::Char('d') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if let Some(rel) = sel_rel {
                            self.open_helm_detail(
                                rel.name,
                                rel.namespace,
                                HelmDetailTab::Revisions,
                            );
                        }
                    }
                    KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if let Some(rel) = sel_rel {
                            self.modal = Some(Modal::Confirm {
                                title: format!("Uninstall Helm Release [{}]", rel.name),
                                message: format!(
                                    "Uninstall release '{}' from namespace '{}'?",
                                    rel.name, rel.namespace
                                ),
                                action_name: format!(
                                    "helm-uninstall:{}:{}",
                                    rel.name, rel.namespace
                                ),
                                is_destructive: true,
                            });
                        }
                    }
                    KeyCode::Char('R') => {
                        if self.helm_refreshing {
                            self.set_toast(
                                "Helm releases refresh already in progress...".to_string(),
                                Theme::status_warn(),
                            );
                        } else {
                            self.refresh_helm_releases();
                            self.set_toast(
                                "Refreshing Helm releases...".to_string(),
                                Theme::status_ok(),
                            );
                        }
                    }
                    KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if self.helm_refreshing {
                            self.set_toast(
                                "Helm releases refresh already in progress...".to_string(),
                                Theme::status_warn(),
                            );
                        } else {
                            self.refresh_helm_releases();
                            self.set_toast(
                                "Refreshing Helm releases...".to_string(),
                                Theme::status_ok(),
                            );
                        }
                    }
                    KeyCode::Char('r') => {
                        if helm.error.is_some() || self.helm_refreshing {
                            self.set_toast(
                                "Refresh Helm releases successfully before rollback (R to retry)"
                                    .to_string(),
                                Theme::status_warn(),
                            );
                            return;
                        }
                        if let Some(rel) = sel_rel {
                            if rel.revision > 1 {
                                let target_rev = rel.revision - 1;
                                self.modal = Some(Modal::Confirm {
                                    title: format!("Rollback Helm Release [{}]", rel.name),
                                    message: format!(
                                        "Rollback '{}' in namespace '{}' to previous revision {}?",
                                        rel.name, rel.namespace, target_rev
                                    ),
                                    action_name: format!(
                                        "helm-rollback:{}:{}:{}",
                                        rel.name, rel.namespace, target_rev
                                    ),
                                    is_destructive: true,
                                });
                            } else {
                                self.set_toast(
                                    format!(
                                        "Release '{}' is at revision 1 (no previous revision)",
                                        rel.name
                                    ),
                                    Theme::status_warn(),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            ActiveView::Argo(argo) => {
                let sel_app = argo.selected_application().cloned();
                let hub_ctx = argo.hub_context_name.clone();
                let query_ctx = hub_ctx
                    .as_deref()
                    .unwrap_or(&self.active_context)
                    .to_string();

                match key.code {
                    KeyCode::Char('j') | KeyCode::Down => argo.select_next(),
                    KeyCode::Char('k') | KeyCode::Up => argo.select_prev(),
                    KeyCode::Enter => {
                        if let Some(app) = sel_app {
                            self.open_argo_detail(app, hub_ctx);
                        }
                    }
                    KeyCode::Char('x') => {
                        if let Some(app) = sel_app {
                            self.open_action_palette(
                                "Application".to_string(),
                                app.name.clone(),
                                Some(app.namespace.clone()),
                            );
                        }
                    }
                    KeyCode::Char('s') => {
                        if let Some(ref app) = sel_app {
                            let hub_info = if query_ctx != self.active_context {
                                format!(" on hub cluster '{}'", query_ctx)
                            } else {
                                String::new()
                            };
                            let payload = argo_confirm_payload(
                                &query_ctx,
                                app,
                                serde_json::json!({"prune": false, "dry_run": false}),
                            );
                            self.modal = Some(Modal::Confirm {
                                title: format!("Sync ArgoCD Application [{}]", app.name),
                                message: format!(
                                    "Trigger sync for '{}/{}'{hub_info}? (Prune: false)",
                                    app.namespace, app.name
                                ),
                                action_name: format!("argo_sync:{}", payload),
                                is_destructive: false,
                            });
                        }
                    }
                    KeyCode::Char('S') => {
                        if let Some(ref app) = sel_app {
                            let hub_info = if query_ctx != self.active_context {
                                format!(" on hub cluster '{}'", query_ctx)
                            } else {
                                String::new()
                            };
                            let payload = argo_confirm_payload(
                                &query_ctx,
                                app,
                                serde_json::json!({"prune": true, "dry_run": false}),
                            );
                            self.modal = Some(Modal::Confirm {
                                title: format!("Sync ArgoCD Application with Prune [{}]", app.name),
                                message: format!(
                                    "Trigger sync with PRUNE for '{}/{}'{hub_info}?",
                                    app.namespace, app.name
                                ),
                                action_name: format!("argo_sync:{}", payload),
                                is_destructive: true,
                            });
                        }
                    }
                    KeyCode::Char('p') => {
                        if let Some(ref app) = sel_app {
                            let hub_info = if query_ctx != self.active_context {
                                format!(" on hub cluster '{}'", query_ctx)
                            } else {
                                String::new()
                            };
                            let enable = !app.auto_sync_enabled;
                            let label = if enable {
                                "Enable Auto-Sync"
                            } else {
                                "Pause Auto-Sync (Incident Lever)"
                            };
                            let payload = argo_confirm_payload(
                                &query_ctx,
                                app,
                                serde_json::json!({"enable": enable}),
                            );
                            self.modal = Some(Modal::Confirm {
                                title: format!("{} [{}]", label, app.name),
                                message: format!(
                                    "{} for '{}/{}'{hub_info}?",
                                    label, app.namespace, app.name
                                ),
                                action_name: format!("argo_toggle_auto:{}", payload),
                                is_destructive: !enable,
                            });
                        }
                    }
                    KeyCode::Char('R') => {
                        if let Some(app) = sel_app {
                            self.set_toast(
                                format!("Triggering hard refresh for '{}'...", app.name),
                                Theme::status_ok(),
                            );
                            self.trigger_argo_hard_refresh(&app.name, &app.namespace);
                        }
                    }
                    KeyCode::Char('g') => {
                        if let Some(app) = sel_app {
                            if !app.repo_url.is_empty() {
                                match open_browser_url(&app.repo_url) {
                                    Ok(_) => self.set_toast(
                                        format!("Opened Git repo: {}", app.repo_url),
                                        Theme::status_ok(),
                                    ),
                                    Err(err) => self.set_toast(
                                        format!("Could not open browser: {}", err),
                                        Theme::status_error(),
                                    ),
                                }
                            } else {
                                self.set_toast(
                                    "Application has no repoURL configured".to_string(),
                                    Theme::status_warn(),
                                );
                            }
                        }
                    }
                    KeyCode::Char('a') => {
                        if argo.is_remote_hub {
                            argo.toggle_show_all();
                            let msg = if argo.show_all_hub_apps {
                                "Showing all Hub cluster applications"
                            } else {
                                "Showing spoke cluster filtered applications"
                            };
                            self.set_toast(msg.to_string(), Theme::status_ok());
                        }
                    }
                    KeyCode::Char('r') => {
                        self.refresh_argo_applications_ext(true);
                        self.set_toast(
                            "Refreshing ArgoCD applications...".to_string(),
                            Theme::status_ok(),
                        );
                    }
                    KeyCode::Char('c') => {
                        let mut cfg = TuiConfigViewState::new();
                        cfg.available_contexts =
                            self.contexts.iter().map(|c| c.name.clone()).collect();
                        cfg.selected_field = 4;
                        let old_view =
                            std::mem::replace(&mut self.active_view, ActiveView::TuiConfig(cfg));
                        self.nav_stack.push(old_view);
                    }
                    KeyCode::Char('y') => {
                        if let Some(app) = sel_app {
                            let link = crate::deep_link::DeepLink::Resource {
                                context: query_ctx.clone(),
                                namespace: Some(app.namespace.clone()),
                                kind: "Application".to_string(),
                                name: app.name.clone(),
                            };
                            let url = link.to_url();
                            let url_clone = url.clone();
                            tokio::spawn(async move {
                                let _ = copy_to_clipboard(&url_clone);
                            });
                            self.set_toast(
                                format!("Copied deep link: {}", url),
                                Theme::status_ok(),
                            );
                        }
                    }
                    _ => {}
                }
            }
            ActiveView::Toolbox(tb) => {
                let sel_tool = tb.tools.get(tb.selected_idx).cloned();
                match key.code {
                    KeyCode::Char('j') | KeyCode::Down => tb.select_next(),
                    KeyCode::Char('k') | KeyCode::Up => tb.select_prev(),
                    KeyCode::Char('c') | KeyCode::Char('y') => {
                        if let Some(tool) = sel_tool {
                            let info = if let Some(path) = &tool.path {
                                path.clone()
                            } else {
                                tool.name.clone()
                            };
                            let info_clone = info.clone();
                            tokio::spawn(async move {
                                let _ = copy_to_clipboard(&info_clone);
                            });
                            self.set_toast(
                                format!("Copied tool info: {}", info),
                                Theme::status_ok(),
                            );
                        }
                    }
                    _ => {}
                }
            }
            ActiveView::Overview(ov) => match key.code {
                KeyCode::Char('r') => {
                    self.refresh_cluster_overview();
                    self.set_toast(
                        "Refreshing cluster overview...".to_string(),
                        Theme::status_ok(),
                    );
                }
                KeyCode::Char('c') | KeyCode::Char('y')
                    if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    let summary = ov.data.to_summary_text();
                    tokio::spawn(async move {
                        let _ = copy_to_clipboard(&summary);
                    });
                    self.set_toast(
                        "Copied cluster overview summary to clipboard".to_string(),
                        Theme::status_ok(),
                    );
                }
                KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let link = crate::deep_link::DeepLink::Cluster {
                        context: self.active_context.clone(),
                    };
                    let url = link.to_url();
                    let url_clone = url.clone();
                    tokio::spawn(async move {
                        let _ = copy_to_clipboard(&url_clone);
                    });
                    self.set_toast(format!("Copied deep link: {}", url), Theme::status_ok());
                }
                KeyCode::Char('s') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.summarise_cluster_health();
                }
                KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.summarise_cluster_health();
                }
                _ => {}
            },
            ActiveView::Assistant => {
                let ai = &mut self.assistant_state;
                if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.switch_view_to_kind(ResourceKind::Settings).await;
                    return;
                }
                if (key.code == KeyCode::Char('o') || key.code == KeyCode::Char('O'))
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                {
                    let prov = self.ai_settings.default_provider;
                    let prov_name = crate::ai_config::provider_display_name(prov);
                    let model = self.ai_settings.get_model(prov);
                    match ai.save_conversation_to_file(prov_name, &model, None) {
                        Ok(path) => self.set_toast(
                            format!("✓ Saved conversation to {}", path.display()),
                            Theme::status_ok(),
                        ),
                        Err(err) => self.set_toast(
                            format!("Failed to save conversation: {}", err),
                            Theme::status_error(),
                        ),
                    }
                    return;
                }
                if key.code == KeyCode::Char('l') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    ai.clear_conversation();
                    self.set_toast("✓ Conversation cleared".to_string(), Theme::status_ok());
                    return;
                }
                if (key.code == KeyCode::Char('c') || key.code == KeyCode::Char('C'))
                    && (key.modifiers.contains(KeyModifiers::CONTROL)
                        || key.modifiers.contains(KeyModifiers::SUPER))
                {
                    if ai.is_busy && ai.selection.is_none() {
                        self.cancel_assistant_turn();
                        return;
                    }
                    if let Some(selected) = ai.get_selected_text() {
                        let _ = copy_to_clipboard(&selected);
                        self.set_toast(
                            "✓ Copied selection to clipboard".to_string(),
                            Theme::status_ok(),
                        );
                        return;
                    } else if let Some(last_asst) =
                        ai.messages.iter().rev().find(|m| m.role == "assistant")
                    {
                        let _ = copy_to_clipboard(&last_asst.content);
                        self.set_toast(
                            "✓ Copied assistant answer to clipboard".to_string(),
                            Theme::status_ok(),
                        );
                        return;
                    } else {
                        self.set_toast("Nothing to copy".to_string(), Theme::status_warn());
                        return;
                    }
                }
                if key.code == KeyCode::Char('t') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    ai.toggle_tools_expansion();
                    return;
                }
                match key.code {
                    // Slash Suggestion Autocomplete: Tab
                    KeyCode::Tab => {
                        if !ai.slash_suggestions.is_empty() {
                            ai.apply_selected_slash_suggestion();
                            return;
                        }
                    }

                    // Prompt History / Slash Suggestions Navigation
                    KeyCode::Up => {
                        if !ai.slash_suggestions.is_empty() {
                            ai.slash_suggestion_up();
                            return;
                        }
                        ai.history_up();
                    }
                    KeyCode::Down => {
                        if !ai.slash_suggestions.is_empty() {
                            ai.slash_suggestion_down();
                            return;
                        }
                        ai.history_down();
                    }

                    // Cursor Navigation inside Input:
                    // 1. Skip word left: Option+Left, Ctrl+Left, or Alt+b / Alt+B (standard macOS/Unix terminal)
                    KeyCode::Left
                        if key.modifiers.contains(KeyModifiers::ALT)
                            || key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        ai.move_cursor_word_left();
                    }
                    KeyCode::Char('b') | KeyCode::Char('B')
                        if key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        ai.move_cursor_word_left();
                    }

                    // 2. Skip word right: Option+Right, Ctrl+Right, or Alt+f / Alt+F (standard macOS/Unix terminal)
                    KeyCode::Right
                        if key.modifiers.contains(KeyModifiers::ALT)
                            || key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        ai.move_cursor_word_right();
                    }
                    KeyCode::Char('f') | KeyCode::Char('F')
                        if key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        ai.move_cursor_word_right();
                    }

                    // 3. Start of Text: Ctrl+A or Cmd+Left
                    KeyCode::Char('a') | KeyCode::Char('A')
                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        ai.move_cursor_home();
                    }
                    KeyCode::Left if key.modifiers.contains(KeyModifiers::SUPER) => {
                        ai.move_cursor_home();
                    }

                    // 4. End of Text: Ctrl+E or Cmd+Right
                    KeyCode::Char('e') | KeyCode::Char('E')
                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        ai.move_cursor_end();
                    }
                    KeyCode::Right if key.modifiers.contains(KeyModifiers::SUPER) => {
                        ai.move_cursor_end();
                    }

                    // 5. Single character Left / Right
                    KeyCode::Left => ai.move_cursor_left(),
                    KeyCode::Right => ai.move_cursor_right(),

                    // Viewport Scrolling & Cursor Home/End
                    KeyCode::Home => {
                        if ai.input.is_empty() {
                            ai.scroll_to_top();
                        } else {
                            ai.move_cursor_home();
                        }
                    }
                    KeyCode::End => {
                        if ai.input.is_empty() {
                            ai.scroll_to_bottom();
                        } else {
                            ai.move_cursor_end();
                        }
                    }
                    KeyCode::PageUp => ai.scroll_up(10),
                    KeyCode::PageDown => ai.scroll_down(10),
                    KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        ai.scroll_up(2)
                    }
                    KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        ai.scroll_down(2)
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        ai.scroll_up(10)
                    }
                    KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        ai.scroll_down(10)
                    }

                    // Editing & Input
                    _ if is_word_delete_key(&key) => {
                        ai.delete_word_back();
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::ALT) => {
                        ai.clear_input();
                    }
                    KeyCode::Char('v') | KeyCode::Char('V')
                        if key.modifiers.contains(KeyModifiers::CONTROL)
                            || key.modifiers.contains(KeyModifiers::SUPER) =>
                    {
                        if let Some(clip) = get_clipboard_text() {
                            ai.insert_str(&normalize_line_breaks(&clip));
                        }
                    }
                    KeyCode::Backspace => {
                        ai.backspace();
                    }
                    KeyCode::Delete => {
                        ai.delete();
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT)
                            && !key.modifiers.contains(KeyModifiers::SUPER) =>
                    {
                        ai.insert_char(c);
                    }
                    // A line break, not a send. Ctrl+Enter and Shift+Enter
                    // reach us only on terminals that speak the enhanced
                    // keyboard protocol (enabled in main.rs); Alt+Enter works
                    // on the rest, where Option/Alt is sent as Meta.
                    KeyCode::Enter
                        if key.modifiers.intersects(
                            KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::ALT,
                        ) =>
                    {
                        ai.insert_char('\n');
                    }
                    KeyCode::Enter => {
                        if ai.is_busy {
                            self.set_toast("⚠️ Assistant is busy. Press <Ctrl+c> to cancel, or <Ctrl+l> to clear.".to_string(), Theme::status_warn());
                            return;
                        }
                        let raw_input = ai.input.trim().to_string();
                        if raw_input.is_empty() {
                            return;
                        }

                        // Check natural language triggers for caveman mode first
                        let trimmed_lower = raw_input.to_lowercase();
                        if trimmed_lower == "stop caveman"
                            || trimmed_lower == "normal mode"
                            || trimmed_lower == "disable caveman"
                        {
                            ai.caveman_level = None;
                            self.ai_settings.set_caveman_level(None);
                            let _ = self.ai_settings.save();
                            ai.input.clear();
                            ai.slash_suggestions.clear();
                            ai.add_assistant_message(
                                "Caveman mode disabled. Returning to standard conversational mode."
                                    .to_string(),
                            );
                            self.set_toast("Caveman mode disabled".to_string(), Theme::status_ok());
                            return;
                        }

                        if trimmed_lower == "caveman mode"
                            || trimmed_lower == "talk like caveman"
                            || trimmed_lower == "use caveman"
                            || trimmed_lower == "less tokens"
                            || trimmed_lower == "be brief"
                        {
                            ai.caveman_level = Some(crate::ai_skills::CavemanLevel::Full);
                            self.ai_settings
                                .set_caveman_level(Some(crate::ai_skills::CavemanLevel::Full));
                            let _ = self.ai_settings.save();
                            ai.input.clear();
                            ai.slash_suggestions.clear();
                            ai.add_assistant_message("🦖 Caveman mode active (level: **full**). Output tokens cut ~75%. Responses terse, no fluff. Type `/caveman off` or `stop caveman` to disable.".to_string());
                            self.set_toast("🦖 Caveman mode: full".to_string(), Theme::status_ok());
                            return;
                        }

                        let mut clean_query = raw_input.clone();
                        let mut agent_query = raw_input.clone();

                        if raw_input.starts_with('/') {
                            let parts: Vec<&str> = raw_input.split_whitespace().collect();
                            let cmd = parts
                                .first()
                                .map(|s| s.trim_start_matches('/'))
                                .unwrap_or("");
                            let arg = if parts.len() > 1 {
                                Some(parts[1..].join(" "))
                            } else {
                                None
                            };

                            // Check utility commands first
                            match cmd {
                                "clear" | "cls" | "reset" => {
                                    ai.clear_conversation();
                                    ai.input.clear();
                                    ai.slash_suggestions.clear();
                                    self.set_toast(
                                        "✓ Conversation cleared".to_string(),
                                        Theme::status_ok(),
                                    );
                                    return;
                                }
                                "save" | "export" => {
                                    let prov = self.ai_settings.default_provider;
                                    let prov_name = crate::ai_config::provider_display_name(prov);
                                    let model = self.ai_settings.get_model(prov);
                                    let save_res =
                                        ai.save_conversation_to_file(prov_name, &model, None);
                                    ai.input.clear();
                                    ai.slash_suggestions.clear();
                                    match save_res {
                                        Ok(path) => self.set_toast(
                                            format!("✓ Saved conversation to {}", path.display()),
                                            Theme::status_ok(),
                                        ),
                                        Err(err) => self.set_toast(
                                            format!("Failed to save conversation: {}", err),
                                            Theme::status_error(),
                                        ),
                                    }
                                    return;
                                }
                                "settings" | "config" | "model" => {
                                    ai.input.clear();
                                    ai.slash_suggestions.clear();
                                    self.switch_view_to_kind(ResourceKind::Settings).await;
                                    return;
                                }
                                "caveman" | "cave" | "terse" => {
                                    let action = crate::ai_skills::parse_caveman_command(
                                        arg.as_deref().unwrap_or(""),
                                    );
                                    match action {
                                        crate::ai_skills::CavemanCommandAction::Status => {
                                            if let Some(lvl) = ai.caveman_level {
                                                ai.add_assistant_message(format!(
                                                    "🦖 Caveman mode is currently active: **{}**.\n\nAvailable levels: `lite`, `full` (default), `ultra`, `wenyan-lite`, `wenyan-full`, `wenyan-ultra`.\nTo switch: `/caveman <level>`\nTo disable: `/caveman off` or `stop caveman`",
                                                    lvl.display_name()
                                                ));
                                                ai.input.clear();
                                                ai.slash_suggestions.clear();
                                            } else {
                                                ai.caveman_level =
                                                    Some(crate::ai_skills::CavemanLevel::Full);
                                                self.ai_settings.set_caveman_level(Some(
                                                    crate::ai_skills::CavemanLevel::Full,
                                                ));
                                                let _ = self.ai_settings.save();
                                                ai.add_assistant_message("🦖 Caveman mode activated (level: **full**). Output tokens cut ~75%. Responses terse, no fluff. Type `/caveman off` or `stop caveman` to disable.".to_string());
                                                ai.input.clear();
                                                ai.slash_suggestions.clear();
                                                self.set_toast(
                                                    "🦖 Caveman mode: full".to_string(),
                                                    Theme::status_ok(),
                                                );
                                            }
                                            return;
                                        }
                                        crate::ai_skills::CavemanCommandAction::Disable => {
                                            ai.caveman_level = None;
                                            self.ai_settings.set_caveman_level(None);
                                            let _ = self.ai_settings.save();
                                            ai.add_assistant_message("Caveman mode disabled. Returning to standard conversational mode.".to_string());
                                            ai.input.clear();
                                            ai.slash_suggestions.clear();
                                            self.set_toast(
                                                "Caveman mode disabled".to_string(),
                                                Theme::status_ok(),
                                            );
                                            return;
                                        }
                                        crate::ai_skills::CavemanCommandAction::SetLevel {
                                            level,
                                            remainder_query,
                                        } => {
                                            ai.caveman_level = Some(level);
                                            self.ai_settings.set_caveman_level(Some(level));
                                            let _ = self.ai_settings.save();

                                            match remainder_query {
                                                None => {
                                                    let desc = match level {
                                                        crate::ai_skills::CavemanLevel::Lite => "level: **lite** (no filler/hedging, tight professional sentences)",
                                                        crate::ai_skills::CavemanLevel::Full => "level: **full** (output tokens cut ~75%, terse fragments, no fluff)",
                                                        crate::ai_skills::CavemanLevel::Ultra => "level: **ultra** (maximum token reduction, arrows for causality)",
                                                        crate::ai_skills::CavemanLevel::WenyanLite => "level: **wenyan-lite** (semi-classical Chinese terseness)",
                                                        crate::ai_skills::CavemanLevel::WenyanFull => "level: **wenyan-full** (classical Chinese 文言文, 80-90% reduction)",
                                                        crate::ai_skills::CavemanLevel::WenyanUltra => "level: **wenyan-ultra** (ultra-compressed classical Chinese)",
                                                    };
                                                    ai.add_assistant_message(format!(
                                                        "🦖 Caveman mode active ({desc}). Type `/caveman off` or `stop caveman` to disable."
                                                    ));
                                                    ai.input.clear();
                                                    ai.slash_suggestions.clear();
                                                    self.set_toast(
                                                        format!(
                                                            "🦖 Caveman mode: {}",
                                                            level.display_name()
                                                        ),
                                                        Theme::status_ok(),
                                                    );
                                                    return;
                                                }
                                                Some(q) => {
                                                    clean_query = q.clone();
                                                    agent_query = q;
                                                    ai.slash_suggestions.clear();
                                                }
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }

                            // Check playbooks expansion
                            if let Some(expanded) = crate::ai_skills::expand_slash_command(
                                cmd,
                                arg.as_deref(),
                                &self.active_context,
                                &self.active_namespace,
                            ) {
                                agent_query = expanded;
                                ai.slash_suggestions.clear();
                            } else if !ai.slash_suggestions.is_empty()
                                && (!raw_input.contains(' ') || raw_input == "/")
                            {
                                ai.apply_selected_slash_suggestion();
                                return;
                            }
                        }

                        self.submit_assistant_query(clean_query, agent_query);
                    }
                    _ => {}
                }
            }
            ActiveView::Settings(settings) => {
                if let Some(picker) = settings.picker.as_mut() {
                    match key.code {
                        KeyCode::Esc => settings.picker = None,
                        KeyCode::Up => picker.move_up(),
                        KeyCode::Down => picker.move_down(),
                        KeyCode::Backspace => {
                            picker.query.pop();
                            picker.selected = 0;
                        }
                        KeyCode::Char(c)
                            if !key.modifiers.contains(KeyModifiers::CONTROL)
                                && !key.modifiers.contains(KeyModifiers::ALT) =>
                        {
                            picker.query.push(c);
                            picker.selected = 0;
                        }
                        KeyCode::Enter => match settings.pick_model() {
                            Err(e) => self.set_toast(e, Theme::status_error()),
                            Ok(model) => {
                                self.ai_settings = settings.settings.clone();
                                match settings.save() {
                                    Ok(_) => self.set_toast(
                                        format!(
                                            "✓ Model set to {} and saved",
                                            model.as_deref().unwrap_or("Default")
                                        ),
                                        Theme::status_ok(),
                                    ),
                                    Err(e) => self.set_toast(
                                        format!("Failed to save settings: {}", e),
                                        Theme::status_error(),
                                    ),
                                }
                            }
                        },
                        _ => {}
                    }
                } else if settings.is_editing {
                    match key.code {
                        KeyCode::Esc => settings.cancel_editing(),
                        KeyCode::Enter => {
                            settings.finish_editing();
                            self.ai_settings = settings.settings.clone();
                            if let Err(e) = settings.save() {
                                self.set_toast(
                                    format!("Failed to save settings: {}", e),
                                    Theme::status_error(),
                                );
                            } else {
                                self.set_toast(
                                    "✓ Setting updated and saved".to_string(),
                                    Theme::status_ok(),
                                );
                            }
                        }
                        _ if is_word_delete_key(&key) => {
                            delete_prev_word(&mut settings.edit_buffer);
                        }
                        KeyCode::Backspace => {
                            settings.edit_buffer.pop();
                        }
                        KeyCode::Char('v') | KeyCode::Char('V')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            if let Some(clip) = get_clipboard_text() {
                                let cleaned = clip.replace("\r\n", "").replace('\n', "");
                                settings.edit_buffer.push_str(&cleaned);
                            }
                        }
                        KeyCode::Char(c)
                            if !key.modifiers.contains(KeyModifiers::CONTROL)
                                && !key.modifiers.contains(KeyModifiers::ALT) =>
                        {
                            settings.edit_buffer.push(c);
                        }
                        _ => {}
                    }
                } else {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => {
                            self.ai_settings = settings.settings.clone();
                            let _ = settings.save();
                            if let Some(prev) = self.nav_stack.pop() {
                                self.active_view = prev;
                            } else {
                                self.switch_view_to_kind(ResourceKind::Pods).await;
                            }
                        }
                        KeyCode::Char('j') | KeyCode::Down => settings.select_next_row(),
                        KeyCode::Char('k') | KeyCode::Up => settings.select_prev_row(),
                        KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                            settings.select_next_field()
                        }
                        KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                            settings.select_prev_field()
                        }
                        // On an agent's row, Space makes it the Assistant's
                        // agent from any of its fields; `e`/Enter does from the
                        // Agent field, lists models from the Model field, and
                        // edits Cursor's API Key like a provider's.
                        KeyCode::Char(' ' | 'e') | KeyCode::Enter
                            if settings.agents_focused
                                && (key.code == KeyCode::Char(' ')
                                    || settings.selected_field == SettingField::Agent) =>
                        {
                            let agent = settings.use_focused_agent();
                            self.ai_settings = settings.settings.clone();
                            match settings.save() {
                                Ok(_) => self.set_toast(
                                    format!("✓ Assistant agent set to {}", agent.label()),
                                    Theme::status_ok(),
                                ),
                                Err(e) => self.set_toast(
                                    format!("Failed to save settings: {}", e),
                                    Theme::status_error(),
                                ),
                            }
                        }
                        KeyCode::Char('e') | KeyCode::Enter
                            if settings.agents_focused
                                && settings.selected_field == SettingField::Model =>
                        {
                            let target = settings.agent_picker_target();
                            self.open_model_picker(target);
                        }
                        KeyCode::Char(' ') => {
                            settings.set_active_provider();
                            self.ai_settings = settings.settings.clone();
                            let _ = settings.save();
                            let prov_name = crate::ai_config::provider_display_name(
                                settings.settings.default_provider,
                            );
                            self.set_toast(
                                format!("✓ Active provider set to {}", prov_name),
                                Theme::status_ok(),
                            );
                        }
                        KeyCode::Char('e') | KeyCode::Enter
                            if settings.selected_field == SettingField::Model =>
                        {
                            let provider = settings.current_provider();
                            self.open_model_picker(settings_view::PickerTarget::Provider(provider));
                        }
                        KeyCode::Char('e') | KeyCode::Enter => settings.start_editing(),
                        KeyCode::Char('s') => match settings.save() {
                            Ok(path) => {
                                self.ai_settings = settings.settings.clone();
                                self.set_toast(
                                    format!("Saved AI settings to {}", path.display()),
                                    Theme::status_ok(),
                                );
                            }
                            Err(err) => {
                                self.set_toast(
                                    format!("Failed to save settings: {}", err),
                                    Theme::status_error(),
                                );
                            }
                        },
                        _ => {}
                    }
                }
            }
            ActiveView::TuiConfig(cfg_state) => {
                if cfg_state.is_editing {
                    match key.code {
                        KeyCode::Esc => {
                            cfg_state.cancel_editing();
                        }
                        KeyCode::Enter => {
                            let label = cfg_state.field_label();
                            match cfg_state.finish_editing(&mut self.tui_config) {
                                Ok(()) => {
                                    self.set_toast(format!("Saved {label}"), Theme::status_ok())
                                }
                                // Still editing: the value was rejected and
                                // nothing changed. Say why; the modal stays.
                                Err(err) if cfg_state.is_editing => {
                                    self.set_toast(err, Theme::status_warn())
                                }
                                Err(err) => self.set_toast(
                                    format!(
                                        "Settings applied for this session but not saved: {err}"
                                    ),
                                    Theme::status_error(),
                                ),
                            }
                        }
                        KeyCode::Left => {
                            cfg_state.move_cursor_left();
                        }
                        KeyCode::Right => {
                            cfg_state.move_cursor_right();
                        }
                        KeyCode::Home => {
                            cfg_state.move_cursor_home();
                        }
                        KeyCode::End => {
                            cfg_state.move_cursor_end();
                        }
                        _ if is_word_delete_key(&key) => {
                            cfg_state.delete_word_back();
                        }
                        KeyCode::Backspace => {
                            cfg_state.backspace();
                        }
                        KeyCode::Delete => {
                            cfg_state.delete();
                        }
                        KeyCode::Char('v') | KeyCode::Char('V')
                            if key.modifiers.contains(KeyModifiers::CONTROL)
                                || key.modifiers.contains(KeyModifiers::SUPER) =>
                        {
                            if let Some(clip) = get_clipboard_text() {
                                let cleaned = clip.replace("\r\n", "").replace('\n', "");
                                cfg_state.insert_str(&cleaned);
                            }
                        }
                        KeyCode::Char('a') | KeyCode::Char('A')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            cfg_state.move_cursor_home();
                        }
                        KeyCode::Char('e') | KeyCode::Char('E')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            cfg_state.move_cursor_end();
                        }
                        KeyCode::Char('u') | KeyCode::Char('U')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            cfg_state.clear_input();
                        }
                        KeyCode::Char(c)
                            if !key.modifiers.contains(KeyModifiers::CONTROL)
                                && !key.modifiers.contains(KeyModifiers::ALT)
                                && !key.modifiers.contains(KeyModifiers::SUPER) =>
                        {
                            cfg_state.insert_char(c);
                        }
                        _ => {}
                    }
                    return;
                }

                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        if let Some(prev) = self.nav_stack.pop() {
                            self.active_view = prev;
                        } else {
                            self.switch_view_to_kind(ResourceKind::Pods).await;
                        }
                    }
                    KeyCode::Char('j') | KeyCode::Down | KeyCode::Tab => {
                        cfg_state.select_next_field()
                    }
                    KeyCode::Char('k') | KeyCode::Up | KeyCode::BackTab => {
                        cfg_state.select_prev_field()
                    }
                    KeyCode::Char('h') | KeyCode::Left | KeyCode::Char('-') => {
                        let field = cfg_state.selected_field;
                        let res = cfg_state.adjust_current(-1, &mut self.tui_config);
                        self.report_config_change(field, res);
                    }
                    KeyCode::Char('l')
                    | KeyCode::Right
                    | KeyCode::Char('+')
                    | KeyCode::Char('=') => {
                        let field = cfg_state.selected_field;
                        let res = cfg_state.adjust_current(1, &mut self.tui_config);
                        self.report_config_change(field, res);
                    }
                    KeyCode::Enter => {
                        if cfg_state.is_text_field() {
                            cfg_state.start_editing(&self.tui_config);
                        } else {
                            let field = cfg_state.selected_field;
                            let res = cfg_state.cycle_current(&mut self.tui_config);
                            self.report_config_change(field, res);
                        }
                    }
                    KeyCode::Char(' ') => {
                        let field = cfg_state.selected_field;
                        let res = cfg_state.cycle_current(&mut self.tui_config);
                        self.report_config_change(field, res);
                    }
                    KeyCode::Char('e') | KeyCode::Char('E') => {
                        if cfg_state.is_text_field() {
                            cfg_state.start_editing(&self.tui_config);
                        }
                    }
                    KeyCode::Char('c') | KeyCode::Char('C') => {
                        if cfg_state.is_clearable_field() {
                            let label = cfg_state.field_label();
                            let is_timeout = cfg_state.selected_field
                                == crate::views::tui_config_view::FIELD_ARGO_TIMEOUT;
                            match cfg_state.clear_current(&mut self.tui_config) {
                                Ok(()) if is_timeout => self.set_toast(
                                    format!(
                                        "Reset {label} to {}",
                                        self.tui_config.argo_timeout_label()
                                    ),
                                    Theme::status_ok(),
                                ),
                                Ok(()) => {
                                    self.set_toast(format!("Cleared {label}"), Theme::status_ok())
                                }
                                Err(err) => self.set_toast(
                                    format!(
                                        "Settings applied for this session but not saved: {err}"
                                    ),
                                    Theme::status_error(),
                                ),
                            }
                        }
                    }
                    KeyCode::Char('[') | KeyCode::Char('{') => {
                        let field = cfg_state.selected_field;
                        let res = cfg_state.adjust_current(-5, &mut self.tui_config);
                        self.report_config_change(field, res);
                    }
                    KeyCode::Char(']') | KeyCode::Char('}') => {
                        let field = cfg_state.selected_field;
                        let res = cfg_state.adjust_current(5, &mut self.tui_config);
                        self.report_config_change(field, res);
                    }
                    KeyCode::Char('r') | KeyCode::Char('R') | KeyCode::Char('d') => {
                        match cfg_state.reset_defaults(&mut self.tui_config) {
                            Ok(()) => self.set_toast(
                                "Reset TUI settings to defaults".to_string(),
                                Theme::status_ok(),
                            ),
                            Err(err) => self.set_toast(
                                format!("Settings applied for this session but not saved: {err}"),
                                Theme::status_error(),
                            ),
                        }
                    }
                    _ => {}
                }
            }
            ActiveView::Tree(tree) => match key.code {
                KeyCode::Char('j') | KeyCode::Down => tree.select_next(),
                KeyCode::Char('k') | KeyCode::Up => tree.select_prev(),
                KeyCode::Char('g') | KeyCode::Home => tree.select_first(),
                KeyCode::Char('G') | KeyCode::End => tree.select_last(),
                KeyCode::Char('c')
                    if !key.modifiers.contains(KeyModifiers::SHIFT)
                        && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    if let Some(node) = tree.selected_node() {
                        let name = node.name.clone();
                        let n_clone = name.clone();
                        tokio::spawn(async move {
                            let _ = copy_to_clipboard(&n_clone);
                        });
                        self.set_toast(
                            format!("✓ Copied '{}' to clipboard", name),
                            Theme::status_ok(),
                        );
                    }
                }
                KeyCode::Char('C') | KeyCode::Char('c')
                    if key.modifiers.contains(KeyModifiers::SHIFT) =>
                {
                    let text = tree.tree_as_text();
                    tokio::spawn(async move {
                        let _ = copy_to_clipboard(&text);
                    });
                    self.set_toast(
                        "✓ Copied resource relationship tree to clipboard".to_string(),
                        Theme::status_ok(),
                    );
                }
                KeyCode::Char('t') => {
                    if let Some(node) = tree.selected_node() {
                        if node.kind.eq_ignore_ascii_case("container") {
                            self.set_toast(
                                "Cannot re-root tree on a container (select a Kubernetes resource)"
                                    .to_string(),
                                Theme::status_warn(),
                            );
                        } else {
                            let name = node.name.clone();
                            let kind = node.kind.clone();
                            let ns = node.namespace.clone();
                            let api_ver = node.api_version.clone();
                            self.open_resource_tree(kind, name, ns, api_ver);
                        }
                    }
                }
                KeyCode::Enter | KeyCode::Char('d') => {
                    if let Some(node) = tree.selected_node() {
                        let name = node.name.clone();
                        let kind = node.kind.clone();
                        let ns = node.namespace.clone();
                        let api_ver = node.api_version.clone();
                        self.open_describe_view_in_group(name, kind, ns, api_ver)
                            .await;
                    }
                }
                KeyCode::Char('y') => {
                    if let Some(node) = tree.selected_node() {
                        let name = node.name.clone();
                        let kind = node.kind.clone();
                        let ns = node.namespace.clone();
                        let api_ver = node.api_version.clone();
                        self.open_yaml_view_in_group(name, kind, ns, api_ver).await;
                    }
                }
                KeyCode::Char('l') => {
                    if let Some(node) = tree.selected_node() {
                        let is_pod = node.kind.eq_ignore_ascii_case("Pod");
                        let kind = node.kind.clone();
                        let name = node.name.clone();
                        let ns = node.namespace.clone();
                        if is_pod {
                            self.prompt_pod_logs(name, ns).await;
                        } else {
                            self.set_toast(
                                format!("Logs only available for Pods (selected {})", kind),
                                Theme::status_warn(),
                            );
                        }
                    }
                }
                KeyCode::Char('x') => {
                    if let Some(node) = tree.selected_node() {
                        let name = node.name.clone();
                        let kind = node.kind.clone();
                        let ns = node.namespace.clone();
                        self.open_action_palette(kind, name, ns);
                    }
                }
                _ => {}
            },
            ActiveView::NodeInspector(inspector) => {
                let sel_pod = inspector
                    .selected_pod()
                    .map(|p| (p.name.clone(), p.namespace.clone()));
                let node_name = inspector.node_name.clone();
                let is_unsched = inspector
                    .details
                    .as_ref()
                    .map(|d| d.unschedulable)
                    .unwrap_or(false);

                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        if let Some(prev) = self.nav_stack.pop() {
                            self.active_view = prev;
                        } else {
                            self.switch_view_to_kind(ResourceKind::Nodes).await;
                        }
                    }
                    KeyCode::Char('j') | KeyCode::Down => inspector.select_next(),
                    KeyCode::Char('k') | KeyCode::Up => inspector.select_prev(),
                    KeyCode::Char('g') | KeyCode::Home => inspector.select_first(),
                    KeyCode::Char('G') | KeyCode::End => inspector.select_last(),
                    KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if let Some((p_name, p_ns)) = sel_pod {
                            let query_ns = if p_ns.is_empty() {
                                "default".to_string()
                            } else {
                                p_ns.clone()
                            };
                            self.modal = Some(Modal::Confirm {
                                title: format!("Delete Pod [{}]", p_name),
                                message: format!(
                                    "Are you sure you want to delete Pod '{}' in namespace '{}'?",
                                    p_name, query_ns
                                ),
                                action_name: format!("delete:Pod:{}:{}", query_ns, p_name),
                                is_destructive: true,
                            });
                        } else {
                            inspector.page_down(10);
                        }
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        inspector.page_up(10)
                    }
                    KeyCode::Char('r') => {
                        self.open_node_inspector(node_name);
                    }
                    KeyCode::Enter => {
                        // Jump to highlighted pod
                        if let Some((p_name, p_ns)) = sel_pod {
                            self.switch_namespace(p_ns).await;
                            self.switch_view_to_kind(ResourceKind::Pods).await;
                            if let ActiveView::Table(t) = &mut self.active_view {
                                t.apply_filter(&p_name);
                            }
                            self.filter_buffer = p_name.clone();
                            self.set_toast(
                                format!("Jumped to Pod '{}'", p_name),
                                Theme::status_ok(),
                            );
                        }
                    }
                    KeyCode::Char('l') => {
                        // Stream logs of highlighted pod
                        if let Some((p_name, p_ns)) = sel_pod {
                            self.prompt_pod_logs(p_name, Some(p_ns)).await;
                        }
                    }
                    KeyCode::Char('d') => {
                        // Describe highlighted pod (or node if no pods)
                        if let Some((p_name, p_ns)) = sel_pod {
                            self.open_describe_view(p_name, "Pod".to_string(), Some(p_ns))
                                .await;
                        } else {
                            self.open_describe_view(node_name, "Node".to_string(), None)
                                .await;
                        }
                    }
                    KeyCode::Char('D') => {
                        // Describe node
                        self.open_describe_view(node_name, "Node".to_string(), None)
                            .await;
                    }
                    KeyCode::Char('y') => {
                        // View YAML of highlighted pod (or node if no pods)
                        if let Some((p_name, p_ns)) = sel_pod {
                            self.open_yaml_view(p_name, "Pod".to_string(), Some(p_ns))
                                .await;
                        } else {
                            self.open_yaml_view(node_name, "Node".to_string(), None)
                                .await;
                        }
                    }
                    KeyCode::Char('Y') => {
                        // View YAML of node
                        self.open_yaml_view(node_name, "Node".to_string(), None)
                            .await;
                    }
                    KeyCode::Char('x') => {
                        // Open Action Palette
                        if let Some((p_name, p_ns)) = sel_pod {
                            self.open_action_palette("Pod".to_string(), p_name, Some(p_ns));
                        } else {
                            self.open_action_palette("Node".to_string(), node_name, None);
                        }
                    }
                    KeyCode::Char('s') => {
                        if let Some((p_name, p_ns)) = sel_pod {
                            self.prompt_pod_shell(p_name, Some(p_ns)).await;
                        } else {
                            self.requires_terminal_suspend = Some(SuspendAction::NodeShell {
                                node: node_name.clone(),
                            });
                        }
                    }
                    KeyCode::Char('S') => {
                        // Explicit node debug shell even if a pod is highlighted
                        self.requires_terminal_suspend = Some(SuspendAction::NodeShell {
                            node: node_name.clone(),
                        });
                    }
                    KeyCode::Char('h') | KeyCode::Char('H') => {
                        let destination = inspector
                            .details
                            .as_ref()
                            .and_then(|d| d.internal_ip.clone().or_else(|| d.external_ip.clone()))
                            .unwrap_or_else(|| node_name.clone());
                        let cursor_pos = destination.chars().count();
                        self.modal = Some(Modal::NodeSsh {
                            node_name: node_name.clone(),
                            destination_input: destination,
                            cursor_pos,
                        });
                    }
                    KeyCode::Char('c') => {
                        let target_unsched = !is_unsched;
                        let action_type = if target_unsched { "cordon" } else { "uncordon" };
                        let action_title = if target_unsched {
                            format!("Cordon Node [{}]", node_name)
                        } else {
                            format!("Uncordon Node [{}]", node_name)
                        };
                        let action_desc = if target_unsched {
                            format!(
                                "Mark node '{}' as unschedulable (cordon)? New pods will not be scheduled onto this node.",
                                node_name
                            )
                        } else {
                            format!(
                                "Mark node '{}' as schedulable (uncordon)? New workloads can resume scheduling.",
                                node_name
                            )
                        };
                        self.modal = Some(Modal::InputConfirm {
                            title: action_title,
                            message: action_desc,
                            action_name: format!("{}:{}", action_type, node_name),
                            required_input: "confirm".to_string(),
                            current_input: String::new(),
                            is_destructive: target_unsched,
                        });
                    }
                    KeyCode::Char('b') | KeyCode::Char('B') => {
                        self.switch_view_to_kind(ResourceKind::BgpPeers).await;
                    }
                    _ => {}
                }
            }
            ActiveView::Topology(topo) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    if let Some(prev) = self.nav_stack.pop() {
                        self.active_view = prev;
                    } else {
                        self.switch_view_to_kind(ResourceKind::Workloads).await;
                    }
                }
                KeyCode::Left | KeyCode::Char('h') => topo.select_prev_lane(),
                KeyCode::Right => topo.select_next_lane(),
                KeyCode::Up | KeyCode::Char('k') => topo.select_prev_node(),
                KeyCode::Down | KeyCode::Char('j') => topo.select_next_node(),
                KeyCode::Tab => topo.select_next_lane(),
                KeyCode::BackTab => topo.select_prev_lane(),
                KeyCode::Char('g') | KeyCode::Home => topo.select_first_node(),
                KeyCode::Char('G') | KeyCode::End => topo.select_last_node(),
                KeyCode::Char('r') => {
                    self.reload_topology_view();
                }
                KeyCode::Enter => {
                    if let Some(node) = topo.selected_node() {
                        let name = node.name.clone();
                        let kind = node.kind.clone();
                        let ns = node.namespace.clone();
                        let pin = crate::views::topology_view::pinned_api_version(node, &self.crds);
                        let is_workload = matches!(
                            kind.to_lowercase().as_str(),
                            "deployment" | "statefulset" | "daemonset" | "job" | "cronjob"
                        );
                        if is_workload {
                            self.nav_stack.push(ActiveView::Topology(topo.clone()));
                            if !ns.is_empty() && ns != self.active_namespace {
                                self.switch_namespace(ns.clone()).await;
                            }
                            self.switch_view_to_kind(ResourceKind::Pods).await;
                            if let ActiveView::Table(t) = &mut self.active_view {
                                t.apply_filter(&name);
                            }
                            self.filter_buffer = name.clone();
                            self.set_toast(
                                format!("Jumped to Pods for {}", name),
                                Theme::status_ok(),
                            );
                        } else if !kind.eq_ignore_ascii_case("External") {
                            self.open_describe_view_in_group(
                                name,
                                kind,
                                if ns.is_empty() {
                                    None
                                } else {
                                    Some(ns.clone())
                                },
                                pin,
                            )
                            .await;
                        }
                    }
                }
                KeyCode::Char('d') => {
                    if let Some(node) = topo.selected_node() {
                        let name = node.name.clone();
                        let kind = node.kind.clone();
                        let ns = node.namespace.clone();
                        let pin = crate::views::topology_view::pinned_api_version(node, &self.crds);
                        if !kind.eq_ignore_ascii_case("External") {
                            self.open_describe_view_in_group(
                                name,
                                kind,
                                if ns.is_empty() { None } else { Some(ns) },
                                pin,
                            )
                            .await;
                        }
                    }
                }
                KeyCode::Char('y') => {
                    if let Some(node) = topo.selected_node() {
                        let name = node.name.clone();
                        let kind = node.kind.clone();
                        let ns = node.namespace.clone();
                        let pin = crate::views::topology_view::pinned_api_version(node, &self.crds);
                        if !kind.eq_ignore_ascii_case("External") {
                            self.open_yaml_view_in_group(
                                name,
                                kind,
                                if ns.is_empty() { None } else { Some(ns) },
                                pin,
                            )
                            .await;
                        }
                    }
                }
                KeyCode::Char('l') => {
                    if let Some(node) = topo.selected_node() {
                        let name = node.name.clone();
                        let kind = node.kind.clone();
                        let ns = node.namespace.clone();
                        let is_workload = matches!(
                            kind.to_lowercase().as_str(),
                            "deployment" | "statefulset" | "daemonset" | "job" | "cronjob" | "pod"
                        );
                        if is_workload {
                            self.prompt_pod_logs(name, if ns.is_empty() { None } else { Some(ns) })
                                .await;
                        } else {
                            self.set_toast(
                                format!(
                                    "Logs only available for workloads/pods (selected {})",
                                    kind
                                ),
                                Theme::status_warn(),
                            );
                        }
                    }
                }
                _ => {}
            },
            ActiveView::Cost(cost) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    if let Some(prev) = self.nav_stack.pop() {
                        self.active_view = prev;
                    } else {
                        self.switch_view_to_kind(ResourceKind::Overview).await;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => cost.scroll_down(),
                KeyCode::Up | KeyCode::Char('k') => cost.scroll_up(),
                KeyCode::Right | KeyCode::Char('l') => cost.scroll_right(8),
                KeyCode::Left | KeyCode::Char('h') => cost.scroll_left(8),
                KeyCode::PageDown => cost.page_down(10),
                KeyCode::PageUp => cost.page_up(10),
                KeyCode::Home | KeyCode::Char('g') => {
                    cost.scroll_to_top();
                    cost.hscroll = 0;
                }
                KeyCode::End | KeyCode::Char('G') => cost.scroll_to_bottom(),
                KeyCode::Char('r') => {
                    self.reload_cost_view();
                    self.set_toast("Refreshing cost & compute...".to_string(), Theme::status_dim());
                }
                KeyCode::Char('i') => {
                    self.offer_kubecost_install_on_request();
                }
                _ => {}
            },
            ActiveView::GpuInfo(gpu) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    if let Some(prev) = self.nav_stack.pop() {
                        self.active_view = prev;
                    } else {
                        self.switch_view_to_kind(ResourceKind::Nodes).await;
                    }
                }
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                    gpu.toggle_pane();
                }
                KeyCode::Up | KeyCode::Char('k') => match gpu.focused_pane {
                    gpu_view::GpuPane::Nodes => gpu.select_prev_node(),
                    gpu_view::GpuPane::Pods => gpu.select_prev_pod(),
                },
                KeyCode::Down | KeyCode::Char('j') => match gpu.focused_pane {
                    gpu_view::GpuPane::Nodes => gpu.select_next_node(),
                    gpu_view::GpuPane::Pods => gpu.select_next_pod(),
                },
                KeyCode::Char('g') | KeyCode::Home => match gpu.focused_pane {
                    gpu_view::GpuPane::Nodes => gpu.select_first_node(),
                    gpu_view::GpuPane::Pods => gpu.select_first_pod(),
                },
                KeyCode::Char('G') | KeyCode::End => match gpu.focused_pane {
                    gpu_view::GpuPane::Nodes => gpu.select_last_node(),
                    gpu_view::GpuPane::Pods => gpu.select_last_pod(),
                },
                KeyCode::Char('r') => {
                    self.reload_gpu_info_view();
                }
                KeyCode::Enter => {
                    if gpu.focused_pane == gpu_view::GpuPane::Pods {
                        if let Some(pod) = gpu.selected_pod() {
                            let p_name = pod.name.clone();
                            let p_ns = pod.namespace.clone();
                            self.open_describe_view(p_name, "Pod".to_string(), Some(p_ns))
                                .await;
                        }
                    } else if let Some(node) = gpu.selected_node() {
                        let n_name = node.name.clone();
                        self.open_node_inspector(n_name);
                    }
                }
                KeyCode::Char('l') => {
                    if let Some(pod) = gpu.selected_pod() {
                        let p_name = pod.name.clone();
                        let p_ns = pod.namespace.clone();
                        self.prompt_pod_logs(p_name, Some(p_ns)).await;
                    } else {
                        self.set_toast(
                            "Select a pod to stream logs".to_string(),
                            Theme::status_warn(),
                        );
                    }
                }
                KeyCode::Char('d') => {
                    if gpu.focused_pane == gpu_view::GpuPane::Pods {
                        if let Some(pod) = gpu.selected_pod() {
                            let p_name = pod.name.clone();
                            let p_ns = pod.namespace.clone();
                            self.open_describe_view(p_name, "Pod".to_string(), Some(p_ns))
                                .await;
                        }
                    } else if let Some(node) = gpu.selected_node() {
                        let n_name = node.name.clone();
                        self.open_describe_view(n_name, "Node".to_string(), None)
                            .await;
                    }
                }
                KeyCode::Char('y') => {
                    if gpu.focused_pane == gpu_view::GpuPane::Pods {
                        if let Some(pod) = gpu.selected_pod() {
                            let p_name = pod.name.clone();
                            let p_ns = pod.namespace.clone();
                            self.open_yaml_view(p_name, "Pod".to_string(), Some(p_ns))
                                .await;
                        }
                    } else if let Some(node) = gpu.selected_node() {
                        let n_name = node.name.clone();
                        self.open_yaml_view(n_name, "Node".to_string(), None).await;
                    }
                }
                _ => {}
            },
            ActiveView::Bgp(bgp) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    if let Some(prev) = self.nav_stack.pop() {
                        self.active_view = prev;
                    } else {
                        self.switch_view_to_kind(ResourceKind::Nodes).await;
                    }
                }
                KeyCode::Tab | KeyCode::Right => {
                    bgp.next_tab();
                }
                KeyCode::BackTab | KeyCode::Left => {
                    bgp.prev_tab();
                }
                KeyCode::Char('1') => {
                    bgp.active_tab = bgp_view::BgpTab::Peers;
                }
                KeyCode::Char('2') => {
                    bgp.active_tab = bgp_view::BgpTab::Services;
                }
                KeyCode::Char('3') => {
                    bgp.active_tab = bgp_view::BgpTab::IpPools;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    bgp.select_prev();
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    bgp.select_next();
                }
                KeyCode::Char('g') | KeyCode::Home => {
                    bgp.select_first();
                }
                KeyCode::Char('G') | KeyCode::End => {
                    bgp.select_last();
                }
                KeyCode::Char('r') => {
                    self.reload_bgp_view();
                }
                KeyCode::Enter => match bgp.active_tab {
                    bgp_view::BgpTab::Peers => {
                        if let Some(peer) = bgp.selected_peer() {
                            let n_name = peer.node_name.clone();
                            self.open_node_inspector(n_name);
                        }
                    }
                    bgp_view::BgpTab::Services => {
                        if let Some(svc) = bgp.selected_service() {
                            let s_name = svc.service_name.clone();
                            let s_ns = svc.namespace.clone();
                            self.open_describe_view(s_name, "Service".to_string(), Some(s_ns))
                                .await;
                        }
                    }
                    bgp_view::BgpTab::IpPools => {
                        if let Some(pool) = bgp.selected_pool() {
                            let p_name = pool.name.clone();
                            let p_ns = pool.namespace.clone();
                            let p_kind = match bgp.summary.as_ref().map(|s| &s.engine) {
                                Some(srelens_kube::bgp::BgpEngineType::MetalLB) => {
                                    "IPAddressPool".to_string()
                                }
                                Some(srelens_kube::bgp::BgpEngineType::Calico) => {
                                    "IPPool".to_string()
                                }
                                _ => "CiliumLoadBalancerIPPool".to_string(),
                            };
                            self.open_describe_view(p_name, p_kind, p_ns).await;
                        }
                    }
                },
                KeyCode::Char('d') => match bgp.active_tab {
                    bgp_view::BgpTab::Peers => {
                        if let Some(peer) = bgp.selected_peer() {
                            let (target_name, target_kind, target_ns, target_api_version) =
                                bgp_view::peer_drilldown_target(
                                    peer,
                                    bgp.summary.as_ref().map(|s| &s.engine),
                                );

                            self.open_describe_view_in_group(
                                target_name,
                                target_kind,
                                target_ns,
                                target_api_version,
                            )
                            .await;
                        }
                    }
                    bgp_view::BgpTab::Services => {
                        if let Some(svc) = bgp.selected_service() {
                            let s_name = svc.service_name.clone();
                            let s_ns = svc.namespace.clone();
                            self.open_describe_view(s_name, "Service".to_string(), Some(s_ns))
                                .await;
                        }
                    }
                    bgp_view::BgpTab::IpPools => {
                        if let Some(pool) = bgp.selected_pool() {
                            let p_name = pool.name.clone();
                            let p_ns = pool.namespace.clone();
                            let p_kind = match bgp.summary.as_ref().map(|s| &s.engine) {
                                Some(srelens_kube::bgp::BgpEngineType::MetalLB) => {
                                    "IPAddressPool".to_string()
                                }
                                Some(srelens_kube::bgp::BgpEngineType::Calico) => {
                                    "IPPool".to_string()
                                }
                                _ => "CiliumLoadBalancerIPPool".to_string(),
                            };
                            self.open_describe_view(p_name, p_kind, p_ns).await;
                        }
                    }
                },
                KeyCode::Char('y') => match bgp.active_tab {
                    bgp_view::BgpTab::Peers => {
                        if let Some(peer) = bgp.selected_peer() {
                            let (target_name, target_kind, target_ns, target_api_version) =
                                bgp_view::peer_drilldown_target(
                                    peer,
                                    bgp.summary.as_ref().map(|s| &s.engine),
                                );

                            self.open_yaml_view_in_group(
                                target_name,
                                target_kind,
                                target_ns,
                                target_api_version,
                            )
                            .await;
                        }
                    }
                    bgp_view::BgpTab::Services => {
                        if let Some(svc) = bgp.selected_service() {
                            let s_name = svc.service_name.clone();
                            let s_ns = svc.namespace.clone();
                            self.open_yaml_view(s_name, "Service".to_string(), Some(s_ns))
                                .await;
                        }
                    }
                    bgp_view::BgpTab::IpPools => {
                        if let Some(pool) = bgp.selected_pool() {
                            let p_name = pool.name.clone();
                            let p_ns = pool.namespace.clone();
                            let p_kind = match bgp.summary.as_ref().map(|s| &s.engine) {
                                Some(srelens_kube::bgp::BgpEngineType::MetalLB) => {
                                    "IPAddressPool".to_string()
                                }
                                Some(srelens_kube::bgp::BgpEngineType::Calico) => {
                                    "IPPool".to_string()
                                }
                                _ => "CiliumLoadBalancerIPPool".to_string(),
                            };
                            self.open_yaml_view(p_name, p_kind, p_ns).await;
                        }
                    }
                },
                _ => {}
            },
            ActiveView::Top(top) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    if let Some(prev) = self.nav_stack.pop() {
                        self.active_view = prev;
                    } else {
                        self.switch_view_to_kind(ResourceKind::Pods).await;
                    }
                }
                KeyCode::Tab | KeyCode::BackTab => {
                    top.toggle_tab();
                }
                KeyCode::Char('1') => {
                    top.set_tab(top_view::TopTab::Pods);
                }
                KeyCode::Char('2') => {
                    top.set_tab(top_view::TopTab::Nodes);
                }
                KeyCode::Char('c') => {
                    top.set_sort_by(top_view::TopSortBy::Cpu);
                }
                KeyCode::Char('m') => {
                    top.set_sort_by(top_view::TopSortBy::Memory);
                }
                KeyCode::Char('S') => {
                    top.toggle_sort_direction();
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    top.select_prev();
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    top.select_next();
                }
                KeyCode::PageUp => {
                    top.scroll_page_up(10);
                }
                KeyCode::PageDown => {
                    top.scroll_page_down(10);
                }
                KeyCode::Char('g') | KeyCode::Home => {
                    top.select_first();
                }
                KeyCode::Char('G') | KeyCode::End => {
                    top.select_last();
                }
                KeyCode::Char('/') => {
                    self.input_mode = InputMode::Filter;
                    self.filter_buffer = top.filter.clone();
                }
                KeyCode::Char('r') => {
                    self.refresh_pod_metrics();
                    self.refresh_node_metrics();
                    self.refresh_top_view_data();
                    self.set_toast("Refreshed metrics".to_string(), Theme::status_ok());
                }
                KeyCode::Enter | KeyCode::Char('d') => match top.active_tab {
                    top_view::TopTab::Pods => {
                        if let Some(pod) = top.selected_pod() {
                            let p_name = pod.name.clone();
                            let p_ns = pod.namespace.clone();
                            self.open_describe_view(p_name, "Pod".to_string(), Some(p_ns))
                                .await;
                        }
                    }
                    top_view::TopTab::Nodes => {
                        if let Some(node) = top.selected_node() {
                            let n_name = node.name.clone();
                            self.open_describe_view(n_name, "Node".to_string(), None)
                                .await;
                        }
                    }
                },
                KeyCode::Char('l') => {
                    if top.active_tab == top_view::TopTab::Pods {
                        if let Some(pod) = top.selected_pod() {
                            let p_name = pod.name.clone();
                            let p_ns = pod.namespace.clone();
                            self.prompt_pod_logs(p_name, Some(p_ns)).await;
                        }
                    } else {
                        self.set_toast(
                            "Logs only available for Pods".to_string(),
                            Theme::status_warn(),
                        );
                    }
                }
                KeyCode::Char('f') | KeyCode::Char('F') => {
                    if top.active_tab == top_view::TopTab::Pods {
                        if let Some(pod) = top.selected_pod() {
                            let p_name = pod.name.clone();
                            let p_ns = pod.namespace.clone();

                            if key.code == KeyCode::Char('F')
                                && !self.active_forwards_for("Pod", &p_ns, &p_name).is_empty()
                            {
                                self.close_selected_port_forward().await;
                                return;
                            }

                            let mut detected_port = None;
                            if let Ok(client) = self.client_cache.get(&self.active_context).await {
                                let api: kube::Api<k8s_openapi::api::core::v1::Pod> =
                                    kube::Api::namespaced(client, &p_ns);
                                if let Ok(p) = api.get(&p_name).await {
                                    if let Some(spec) = p.spec {
                                        for container in spec.containers {
                                            if let Some(ports) = container.ports {
                                                if let Some(port) = ports.first() {
                                                    detected_port =
                                                        Some(port.container_port as u16);
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            let target_port = detected_port.unwrap_or(8080);
                            self.modal = Some(Modal::PortForward {
                                pod_name: p_name,
                                namespace: p_ns,
                                container_port: target_port,
                                local_port_input: target_port.to_string(),
                                kind: "Pod".to_string(),
                            });
                        }
                    } else {
                        self.set_toast(
                            "Port forward only available for Pods".to_string(),
                            Theme::status_warn(),
                        );
                    }
                }
                KeyCode::Char('y') => match top.active_tab {
                    top_view::TopTab::Pods => {
                        if let Some(pod) = top.selected_pod() {
                            let p_name = pod.name.clone();
                            let p_ns = pod.namespace.clone();
                            self.open_yaml_view(p_name, "Pod".to_string(), Some(p_ns))
                                .await;
                        }
                    }
                    top_view::TopTab::Nodes => {
                        if let Some(node) = top.selected_node() {
                            let n_name = node.name.clone();
                            self.open_yaml_view(n_name, "Node".to_string(), None).await;
                        }
                    }
                },
                _ => {}
            },
            ActiveView::Changed(changed) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    if let Some(prev) = self.nav_stack.pop() {
                        self.active_view = prev;
                    } else {
                        self.switch_view_to_kind(ResourceKind::Deployments).await;
                    }
                }
                KeyCode::Tab | KeyCode::BackTab => {
                    changed.toggle_tab();
                }
                // Arrows only: j/k are deliberately not bound in :changed.
                KeyCode::Up => {
                    changed.select_prev();
                }
                KeyCode::Down => {
                    changed.select_next();
                }
                KeyCode::Char('t') => {
                    changed.toggle_band_focus();
                }
                KeyCode::Char('b') | KeyCode::Char('?') => {
                    changed.show_guide_banner = !changed.show_guide_banner;
                    let banner_on = changed.show_guide_banner;
                    self.tui_config.show_changed_guide = banner_on;
                    let _ = self.tui_config.save();
                    self.set_toast(
                        if banner_on {
                            "Changed triage guide banner enabled"
                        } else {
                            "Changed triage guide banner hidden (press b to show)"
                        }
                        .to_string(),
                        Theme::status_ok(),
                    );
                }
                KeyCode::Home => {
                    changed.select_first();
                }
                KeyCode::Char('G') | KeyCode::End => {
                    changed.select_last();
                }
                KeyCode::Char('g') => match changed.cause_link() {
                    Ok((url, what)) => match open_browser_url(&url) {
                        Ok(()) => self.set_toast(format!("Opened {what}"), Theme::status_ok()),
                        Err(err) => self.set_toast(
                            format!("Could not open browser: {err}"),
                            Theme::status_error(),
                        ),
                    },
                    Err(why) => self.set_toast(why, Theme::status_warn()),
                },
                KeyCode::Char('[') => {
                    changed.prev_window();
                    self.refresh_changed_triage();
                }
                KeyCode::Char(']') => {
                    changed.next_window();
                    self.refresh_changed_triage();
                }
                KeyCode::Char('1') => {
                    changed.set_window_by_str("15m");
                    self.refresh_changed_triage();
                }
                KeyCode::Char('2') => {
                    changed.set_window_by_str("30m");
                    self.refresh_changed_triage();
                }
                KeyCode::Char('3') => {
                    changed.set_window_by_str("1h");
                    self.refresh_changed_triage();
                }
                KeyCode::Char('4') => {
                    changed.set_window_by_str("3h");
                    self.refresh_changed_triage();
                }
                KeyCode::Char('5') => {
                    changed.set_window_by_str("24h");
                    self.refresh_changed_triage();
                }
                KeyCode::Char('f') => {
                    changed.cycle_filter();
                }
                KeyCode::Char('/') => {
                    self.input_mode = InputMode::Filter;
                    self.filter_buffer = changed.filter_query.clone();
                }
                KeyCode::Char('r') => {
                    changed.is_refreshing = true;
                    let msg = if self.changed_refreshing || self.argo_refreshing {
                        "Refresh already in progress"
                    } else {
                        "Refreshing triage report..."
                    };
                    self.refresh_argo_applications_ext(true);
                    self.refresh_changed_triage();
                    self.set_toast(msg.to_string(), Theme::status_ok());
                }
                KeyCode::Enter | KeyCode::Char('d') => match changed.active_tab {
                    changed_view::ChangedTab::Deployments => {
                        let target = changed
                            .selected_deployment()
                            .map(|d| (d.app_name.clone(), d.kind.clone(), d.namespace.clone()));
                        if let Some((name, kind, ns)) = target {
                            self.open_describe_view(name, kind, Some(ns)).await;
                        }
                    }
                    changed_view::ChangedTab::Infra => {
                        let target = changed
                            .selected_infra()
                            .map(|i| (i.name.clone(), i.kind.clone(), i.namespace.clone()));
                        if let Some((name, kind, ns)) = target {
                            self.open_describe_view(name, kind, Some(ns)).await;
                        }
                    }
                },
                KeyCode::Char('y') => match changed.active_tab {
                    changed_view::ChangedTab::Deployments => {
                        let target = changed
                            .selected_deployment()
                            .map(|d| (d.app_name.clone(), d.kind.clone(), d.namespace.clone()));
                        if let Some((name, kind, ns)) = target {
                            self.open_yaml_view(name, kind, Some(ns)).await;
                        }
                    }
                    changed_view::ChangedTab::Infra => {
                        let target = changed
                            .selected_infra()
                            .map(|i| (i.name.clone(), i.kind.clone(), i.namespace.clone()));
                        if let Some((name, kind, ns)) = target {
                            self.open_yaml_view(name, kind, Some(ns)).await;
                        }
                    }
                },
                KeyCode::Char('l') => {
                    let target = changed.selected_deployment().map(|d| {
                        (
                            d.app_name.clone(),
                            d.namespace.clone(),
                            d.error_log_pod
                                .clone()
                                .or_else(|| d.pod_symptoms.first().map(|ps| ps.pod_name.clone()))
                                .or_else(|| d.failing_pod_names.first().cloned()),
                            d.error_log_container.clone(),
                        )
                    });
                    if let Some((app_name, ns, pod_opt, container_opt)) = target {
                        if let Some(pod_name) = pod_opt {
                            if let Some(container) = container_opt {
                                self.open_logs_view(pod_name, Some(ns), Some(container))
                                    .await;
                            } else {
                                self.prompt_pod_logs(pod_name, Some(ns)).await;
                            }
                        } else {
                            self.set_toast(
                                format!("No failing pods listed for {} to tail logs", app_name),
                                Theme::status_warn(),
                            );
                        }
                    }
                }
                KeyCode::Char('a') => {
                    let prompt_opt = changed.selected_deployment().map(|d| {
                        let symptoms_str = if !d.pod_symptoms.is_empty() {
                            d.pod_symptoms
                                .iter()
                                .map(|ps| {
                                    if !ps.detail_message.is_empty() {
                                        format!("{}: {} | {}", ps.pod_name, ps.status, ps.detail_message)
                                    } else {
                                        format!("{}: {}", ps.pod_name, ps.status)
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join("; ")
                        } else if !d.primary_symptoms.is_empty() {
                            d.primary_symptoms.join("; ")
                        } else {
                            "None".to_string()
                        };
                        format!(
                            "Analyze incident for {}/{} ({}):\nStatus: {}\nRoot Cause: {} {}\nRevision: {} (previous: {:?})\nImage Diff: {}\nReplicas: {}/{} Ready\nSymptoms: {}\nWhat is the root cause, and what steps should I take to remediate or rollback?",
                            d.namespace,
                            d.app_name,
                            d.kind,
                            d.incident_status.label(),
                            d.failure_category.badge(),
                            d.failure_detail,
                            d.current_revision,
                            d.previous_revision,
                            d.image_diff,
                            d.ready_replicas,
                            d.desired_replicas,
                            symptoms_str,
                        )
                    });
                    if let Some(prompt) = prompt_opt {
                        let old = std::mem::replace(&mut self.active_view, ActiveView::Assistant);
                        self.nav_stack.push(old);
                        self.submit_assistant_query(prompt.clone(), prompt);
                        self.set_toast(
                            "Diagnosing deployment failure with AI Assistant...".to_string(),
                            Theme::status_ok(),
                        );
                    }
                }
                KeyCode::Char('e') => {
                    self.switch_view_to_kind(ResourceKind::Events).await;
                }
                KeyCode::Char('s') => {
                    self.start_quick_rca();
                }
                _ => {}
            },
            ActiveView::HelmDetail(detail) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    if let Some(prev) = self.nav_stack.pop() {
                        self.active_view = prev;
                    } else {
                        self.switch_view_to_kind(ResourceKind::HelmReleases).await;
                    }
                }
                KeyCode::Tab => detail.next_tab(),
                KeyCode::BackTab => detail.prev_tab(),
                KeyCode::Right | KeyCode::Char('l')
                    if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    detail.next_tab();
                }
                KeyCode::Left | KeyCode::Char('h')
                    if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    detail.prev_tab();
                }
                KeyCode::Char('1') => detail.set_tab(HelmDetailTab::Overview),
                KeyCode::Char('2') => detail.set_tab(HelmDetailTab::ValuesDiff),
                KeyCode::Char('3') => detail.set_tab(HelmDetailTab::Revisions),
                KeyCode::Char('4') => detail.set_tab(HelmDetailTab::Manifest),
                KeyCode::Char('5') => detail.set_tab(HelmDetailTab::Notes),
                KeyCode::Up | KeyCode::Char('k') => {
                    if detail.active_tab == HelmDetailTab::Revisions {
                        detail.select_prev_revision();
                    } else {
                        detail.scroll_up(1);
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if detail.active_tab == HelmDetailTab::Revisions {
                        detail.select_next_revision();
                    } else {
                        detail.scroll_down(1);
                    }
                }
                KeyCode::PageUp => detail.scroll_up(15),
                KeyCode::PageDown => detail.scroll_down(15),
                KeyCode::Char('g') => detail.scroll_to_top(),
                KeyCode::Char('G') => detail.scroll_to_bottom(),
                KeyCode::Char('m') => {
                    if detail.active_tab == HelmDetailTab::ValuesDiff {
                        detail.toggle_diff_mode();
                    }
                }
                KeyCode::Char('r') => {
                    let rev_opt = if detail.active_tab == HelmDetailTab::Revisions {
                        detail.selected_revision().map(|r| r.revision)
                    } else if let Some(d) = &detail.detail {
                        if d.revision > 1 {
                            Some(d.revision - 1)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(rev) = rev_opt {
                        self.modal = Some(Modal::Confirm {
                            title: format!("Rollback Helm Release [{}]", detail.release_name),
                            message: format!(
                                "Rollback '{}' in namespace '{}' to revision {}?",
                                detail.release_name, detail.namespace, rev
                            ),
                            action_name: format!(
                                "helm-rollback:{}:{}:{}",
                                detail.release_name, detail.namespace, rev
                            ),
                            is_destructive: true,
                        });
                    } else {
                        self.set_toast(
                            "No previous revision available to rollback to".to_string(),
                            Theme::status_warn(),
                        );
                    }
                }
                KeyCode::Char('c') => {
                    let link = crate::deep_link::DeepLink::Resource {
                        context: self.active_context.clone(),
                        namespace: Some(detail.namespace.clone()),
                        kind: "HelmRelease".to_string(),
                        name: detail.release_name.clone(),
                    };
                    let url = link.to_url();
                    let url_clone = url.clone();
                    tokio::spawn(async move {
                        let _ = copy_to_clipboard(&url_clone);
                    });
                    self.set_toast(format!("Copied deep link: {}", url), Theme::status_ok());
                }
                KeyCode::Char('y') => {
                    let text_to_copy: Option<String> = match detail.active_tab {
                        HelmDetailTab::Manifest => {
                            detail.detail.as_ref().map(|d| d.manifest.clone())
                        }
                        HelmDetailTab::ValuesDiff => {
                            detail.detail.as_ref().map(|d| d.values_yaml.clone())
                        }
                        HelmDetailTab::Notes => detail.detail.as_ref().map(|d| d.notes.clone()),
                        _ => None,
                    };
                    if let Some(txt) = text_to_copy {
                        tokio::spawn(async move {
                            let _ = copy_to_clipboard(&txt);
                        });
                        self.set_toast(
                            "Copied tab content to clipboard".to_string(),
                            Theme::status_ok(),
                        );
                    }
                }
                _ => {}
            },
            ActiveView::ArgoDetail(detail) => {
                let hub_ctx = detail.hub_context.clone();
                let query_ctx = hub_ctx
                    .as_deref()
                    .unwrap_or(&self.active_context)
                    .to_string();
                let app_opt = detail.application.clone();

                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        if let Some(prev) = self.nav_stack.pop() {
                            self.active_view = prev;
                        } else {
                            self.switch_view_to_kind(ResourceKind::ArgoApplications)
                                .await;
                        }
                    }
                    KeyCode::Tab => detail.next_tab(),
                    KeyCode::BackTab => detail.prev_tab(),
                    KeyCode::Right | KeyCode::Char('l')
                        if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        detail.next_tab();
                    }
                    KeyCode::Left | KeyCode::Char('h')
                        if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        detail.prev_tab();
                    }
                    KeyCode::Char('1') => detail.set_tab(argo_detail_view::ArgoDetailTab::Overview),
                    KeyCode::Char('2') => {
                        detail.set_tab(argo_detail_view::ArgoDetailTab::ManagedResources)
                    }
                    KeyCode::Char('3') => detail.set_tab(argo_detail_view::ArgoDetailTab::Drift),
                    KeyCode::Char('4') => {
                        detail.set_tab(argo_detail_view::ArgoDetailTab::RevisionHistory)
                    }
                    KeyCode::Up | KeyCode::Char('k') => detail.select_prev(),
                    KeyCode::Down | KeyCode::Char('j') => detail.select_next(),
                    KeyCode::Char('s') => {
                        if let Some(ref app) = app_opt {
                            let hub_info = if query_ctx != self.active_context {
                                format!(" on hub cluster '{}'", query_ctx)
                            } else {
                                String::new()
                            };
                            let payload = argo_confirm_payload(
                                &query_ctx,
                                app,
                                serde_json::json!({"prune": false, "dry_run": false}),
                            );
                            self.modal = Some(Modal::Confirm {
                                title: format!("Sync ArgoCD Application [{}]", app.name),
                                message: format!(
                                    "Trigger sync for '{}/{}'{hub_info}? (Prune: false)",
                                    app.namespace, app.name
                                ),
                                action_name: format!("argo_sync:{}", payload),
                                is_destructive: false,
                            });
                        }
                    }
                    KeyCode::Char('S') => {
                        if let Some(ref app) = app_opt {
                            let hub_info = if query_ctx != self.active_context {
                                format!(" on hub cluster '{}'", query_ctx)
                            } else {
                                String::new()
                            };
                            let payload = argo_confirm_payload(
                                &query_ctx,
                                app,
                                serde_json::json!({"prune": true, "dry_run": false}),
                            );
                            self.modal = Some(Modal::Confirm {
                                title: format!("Sync ArgoCD Application with Prune [{}]", app.name),
                                message: format!(
                                    "Trigger sync with PRUNE for '{}/{}'{hub_info}?",
                                    app.namespace, app.name
                                ),
                                action_name: format!("argo_sync:{}", payload),
                                is_destructive: true,
                            });
                        }
                    }
                    KeyCode::Char('p') => {
                        if let Some(ref app) = app_opt {
                            let hub_info = if query_ctx != self.active_context {
                                format!(" on hub cluster '{}'", query_ctx)
                            } else {
                                String::new()
                            };
                            let enable = !app.auto_sync_enabled;
                            let label = if enable {
                                "Enable Auto-Sync"
                            } else {
                                "Pause Auto-Sync (Incident Lever)"
                            };
                            let payload = argo_confirm_payload(
                                &query_ctx,
                                app,
                                serde_json::json!({"enable": enable}),
                            );
                            self.modal = Some(Modal::Confirm {
                                title: format!("{} [{}]", label, app.name),
                                message: format!(
                                    "{} for '{}/{}'{hub_info}?",
                                    label, app.namespace, app.name
                                ),
                                action_name: format!("argo_toggle_auto:{}", payload),
                                is_destructive: !enable,
                            });
                        }
                    }
                    KeyCode::Char('R') => {
                        if let Some(ref app) = app_opt {
                            self.set_toast(
                                format!("Triggering hard refresh for '{}'...", app.name),
                                Theme::status_ok(),
                            );
                            self.trigger_argo_hard_refresh(&app.name, &app.namespace);
                        }
                    }
                    KeyCode::Char('a') => {
                        if let Some(ref app) = app_opt {
                            match self.tui_config.argo_app_url(&app.namespace, &app.name) {
                                Some(url) => match open_browser_url(&url) {
                                    Ok(_) => self.set_toast(
                                        format!("Opened ArgoCD: {url}"),
                                        Theme::status_ok(),
                                    ),
                                    Err(err) => self.set_toast(
                                        format!("Could not open browser: {err}"),
                                        Theme::status_error(),
                                    ),
                                },
                                None => self.set_toast(
                                    "Set the ArgoCD UI URL in :config to open apps in the browser"
                                        .to_string(),
                                    Theme::status_warn(),
                                ),
                            }
                        }
                    }
                    KeyCode::Char('g') => {
                        if let Some(ref app) = app_opt {
                            if !app.repo_url.is_empty() {
                                match open_browser_url(&app.repo_url) {
                                    Ok(_) => self.set_toast(
                                        format!("Opened Git repo: {}", app.repo_url),
                                        Theme::status_ok(),
                                    ),
                                    Err(err) => self.set_toast(
                                        format!("Could not open browser: {}", err),
                                        Theme::status_error(),
                                    ),
                                }
                            } else {
                                self.set_toast(
                                    "Application has no repoURL configured".to_string(),
                                    Theme::status_warn(),
                                );
                            }
                        }
                    }
                    KeyCode::Char('r') => {
                        let name = detail.app_name.clone();
                        let ns = detail.app_namespace.clone();
                        self.reload_argo_detail(&name, &ns);
                        self.set_toast(
                            "Refreshing application details...".to_string(),
                            Theme::status_ok(),
                        );
                    }
                    KeyCode::Char('c') => {
                        let link = crate::deep_link::DeepLink::Resource {
                            context: query_ctx.clone(),
                            namespace: Some(detail.app_namespace.clone()),
                            kind: "Application".to_string(),
                            name: detail.app_name.clone(),
                        };
                        let url = link.to_url();
                        let url_clone = url.clone();
                        tokio::spawn(async move {
                            let _ = copy_to_clipboard(&url_clone);
                        });
                        self.set_toast(format!("Copied deep link: {}", url), Theme::status_ok());
                    }
                    KeyCode::Enter | KeyCode::Char('d') => {
                        if let Some(res) = detail.selected_resource() {
                            let name = res.name.clone();
                            let kind = res.kind.clone();
                            let ns = if res.namespace.is_empty() {
                                None
                            } else {
                                Some(res.namespace.clone())
                            };
                            self.open_describe_view(name, kind, ns).await;
                        }
                    }
                    KeyCode::Char('y') | KeyCode::Char('v') => {
                        if let Some(res) = detail.selected_resource() {
                            let name = res.name.clone();
                            let kind = res.kind.clone();
                            let ns = if res.namespace.is_empty() {
                                None
                            } else {
                                Some(res.namespace.clone())
                            };
                            self.open_yaml_view(name, kind, ns).await;
                        }
                    }
                    KeyCode::Char('x') => {
                        let action_target = if let Some(res) = detail.selected_resource() {
                            let ns = if res.namespace.is_empty() {
                                Some(detail.app_namespace.clone())
                            } else {
                                Some(res.namespace.clone())
                            };
                            Some((res.kind.clone(), res.name.clone(), ns))
                        } else if let Some(ref app) = app_opt {
                            Some((
                                "Application".to_string(),
                                app.name.clone(),
                                Some(app.namespace.clone()),
                            ))
                        } else {
                            Some((
                                "Application".to_string(),
                                detail.app_name.clone(),
                                Some(detail.app_namespace.clone()),
                            ))
                        };

                        if let Some((kind, name, ns)) = action_target {
                            self.open_action_palette(kind, name, ns);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Stop every Assistant turn, the open context's, the background ones'
    /// and a split's parked pane's, and wait (a few seconds at most) until each has ended, its
    /// agent process with it: on exit srectl then removes the Cursor chat
    /// root, which a live agent may still be running in.
    pub async fn stop_assistant_turns(&mut self) {
        let parked = self.mux_state.as_mut().and_then(|mux| mux.inactive_pane.as_mut());
        let turns: Vec<_> = std::iter::once(&mut self.assistant_state)
            .chain(self.assistant_states.values_mut())
            .chain(parked.map(|pane| &mut pane.assistant_state))
            .filter_map(|ai| ai.task.take())
            .collect();
        for turn in &turns {
            turn.abort();
        }
        // A turn's task is finished once its future, and so its agent guard
        // (which ends the agent's process tree), has been dropped.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while turns.iter().any(|turn| !turn.is_finished()) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub fn cancel_assistant_turn(&mut self) {
        let ai = &mut self.assistant_state;
        if ai.is_busy {
            ai.cancel_turn();
            self.set_toast(
                "✓ Assistant generation cancelled".to_string(),
                Theme::status_ok(),
            );
        }
    }

    pub fn submit_assistant_query(&mut self, clean_query: String, agent_query: String) {
        let persona = self.ai_settings.persona.clone();
        let read_only = crate::ai_personas::is_read_only(persona.as_deref())
            .then(|| crate::ai_personas::scan_tools_for(persona.as_deref()));
        let ai = &mut self.assistant_state;
        ai.cancel_turn();
        ai.slash_suggestions.clear();
        ai.start_turn(clean_query);
        let query =
            crate::ai_personas::compose_turn_query(persona.as_deref(), ai.caveman_level, &agent_query);
        let provider = self.ai_settings.default_provider;
        let active_ctx = self.active_context.clone();
        let active_ns = self.active_namespace.clone();
        let argo_hub_ctx = self.tui_config.resolved_argo_hub_context();
        let argo_hub_kc = self.tui_config.resolved_argo_hub_kubeconfig();

        let mut kubeconfig_paths = self.kubeconfig_paths.clone();
        if let Some(ref hub_kc) = argo_hub_kc {
            if !kubeconfig_paths.contains(hub_kc) {
                kubeconfig_paths.push(hub_kc.clone());
            }
        }

        // One agent owns a conversation's resume id. Another one cannot pick
        // it up, so changing agent starts the conversation over (the
        // transcript on screen stays).
        let agent = self.ai_settings.agent;
        if ai.chat_agent.is_some_and(|owner| owner != agent) {
            ai.reset_agent_chat();
        }
        ai.chat_agent = Some(agent);

        if agent != AgentKind::Srelens {
            if let Some(binary) = crate::ai_config::find_agent_in(agent, &self.agent_search) {
                let turn = crate::agent::CliTurn {
                    kind: agent,
                    binary,
                    // The agent's own model, not the provider's: `None` is Default (no flag).
                    model: self.ai_settings.get_agent_model(agent),
                    cursor_key: (agent == AgentKind::Cursor)
                        .then(|| self.ai_settings.get_cursor_key())
                        .flatten(),
                    query,
                    active_ctx,
                    active_ns,
                    argo_hub_context: argo_hub_ctx,
                    cache: self.client_cache.clone(),
                    kubeconfig_paths,
                    event_tx: self.event_tx.clone(),
                    timeout_seconds: self.ai_settings.get_agent_timeout_seconds(agent),
                    conversation_id: ai.conversation_id.clone(),
                    resume: ai.cli_resume_id.clone(),
                    chat_root: crate::agent::process_cursor_chats_root(),
                    read_only,
                };
                let hub_kc_opt = argo_hub_kc.clone();
                let handle = tokio::spawn(async move {
                    if let Some(ref hub_kc) = hub_kc_opt {
                        turn.cache.ensure_paths(vec![hub_kc.clone()]).await;
                    }
                    crate::agent::run_cli_agent_turn(turn).await;
                });
                ai.task = Some(handle.abort_handle());
            } else {
                ai.add_assistant_message(format!(
                    "{} CLI was not found on PATH. Install it from {} or add its install folder to your PATH.",
                    agent.label(),
                    crate::ai_config::agent_install_url(agent)
                ));
            }
        } else if let Some(config) = self.ai_settings.resolve_provider_config(provider) {
            let event_tx = self.event_tx.clone();
            let cache = self.client_cache.clone();
            let history = ai.native_history.clone();
            let timeout_seconds = self.ai_settings.get_timeout_seconds(provider);
            let hub_kc_opt = argo_hub_kc.clone();
            // Writes and Secret reads ask the user on screen; the count tells
            // the turn's watchdog it is waiting on them, not stalled.
            let consent = crate::consent::TuiConsent::new(event_tx.clone(), "srelens", &active_ctx);
            let waiting = consent.waiting();
            let policy: std::sync::Arc<dyn srelens_mcp::policy::ConfirmPolicy> = match read_only {
                Some(scan_tools) => {
                    std::sync::Arc::new(crate::consent::ReadOnly::new(consent).allowing(scan_tools))
                }
                None => std::sync::Arc::new(consent),
            };

            let handle = tokio::spawn(async move {
                if let Some(ref hub_kc) = hub_kc_opt {
                    cache.ensure_paths(vec![hub_kc.clone()]).await;
                }
                let server = crate::agent::build_mcp_server(
                    cache,
                    kubeconfig_paths,
                    policy,
                );
                let invoker = std::sync::Arc::new(crate::agent::McpToolInvoker::new(server));
                crate::agent::run_native_agent_turn(
                    config,
                    invoker,
                    history,
                    query,
                    active_ctx,
                    active_ns,
                    argo_hub_ctx,
                    event_tx,
                    timeout_seconds,
                    waiting,
                )
                .await;
            });
            ai.task = Some(handle.abort_handle());
        } else {
            let env_var = crate::ai_config::env_var_for_provider(provider);
            let prov_name = crate::ai_config::provider_display_name(provider);
            let reply = format!(
                "No API key configured for {}. Press '<Ctrl+s>' to configure settings, or set the {} environment variable.",
                prov_name, env_var
            );
            ai.add_assistant_message(reply);
        }
    }

    pub fn summarise_cluster_health(&mut self) {
        if self.assistant_state.is_busy {
            self.set_toast(
                "⚠️ Assistant is busy processing a query. Please wait.".to_string(),
                Theme::status_warn(),
            );
            return;
        }
        let old = std::mem::replace(&mut self.active_view, ActiveView::Assistant);
        self.nav_stack.push(old);
        let prompt = "Summarise the health of this cluster".to_string();
        self.submit_assistant_query(prompt.clone(), prompt);
        self.set_toast(
            "Generating AI cluster health summary...".to_string(),
            Theme::status_ok(),
        );
    }

    /// Keep the offset inside the history so Down at the end does not wind up an
    /// invisible counter that Up then has to unwind.
    fn settle_notifications_scroll(&mut self) {
        let max = self.notifications.len().saturating_sub(self.notifications_rows);
        self.notifications_scroll = self.notifications_scroll.min(max);
        self.notifications_seen_upto = self.notifications.raised();
    }

    /// One step of the mouse wheel over the notification history while it is
    /// open, and over the active view otherwise.
    pub fn handle_wheel(&mut self, up: bool) {
        // Scrolling moves content under a screen-anchored drag selection; drop
        // the stale highlight.
        self.screen_selection = None;
        if self.show_notifications {
            self.notifications_scroll = if up {
                self.notifications_scroll.saturating_sub(3)
            } else {
                self.notifications_scroll.saturating_add(3)
            };
            self.settle_notifications_scroll();
            return;
        }
        macro_rules! scroll {
            ($view:expr) => {
                if up {
                    $view.scroll_up(3)
                } else {
                    $view.scroll_down(3)
                }
            };
        }
        match &mut self.active_view {
            ActiveView::Assistant => scroll!(self.assistant_state),
            ActiveView::Logs(logs) => scroll!(logs),
            ActiveView::Describe(desc) => scroll!(desc),
            ActiveView::Yaml(yaml) => scroll!(yaml),
            ActiveView::Table(table) if up => table.select_prev(),
            ActiveView::Table(table) => table.select_next(),
            ActiveView::Helm(helm) if up => helm.select_prev(),
            ActiveView::Helm(helm) => helm.select_next(),
            ActiveView::HelmDetail(detail)
                if detail.active_tab == crate::views::HelmDetailTab::Revisions =>
            {
                if up {
                    detail.select_prev_revision()
                } else {
                    detail.select_next_revision()
                }
            }
            ActiveView::HelmDetail(detail) => scroll!(detail),
            ActiveView::Cost(cost) if up => cost.page_up(3),
            ActiveView::Cost(cost) => cost.page_down(3),
            _ => {}
        }
    }

    pub async fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) {
        use crossterm::event::{MouseButton, MouseEventKind};

        // Nothing under an agent's approval prompt runs while it is up. The
        // wheel still scrolls (the event loop handles it before this).
        if !self.consents.is_empty() {
            return;
        }

        // Nor under the notification history or the help, which take every key
        // too. Their text can still be dragged over to copy it.
        if self.show_notifications || self.show_help {
            self.drag_to_copy(mouse);
            return;
        }

        // 0. Check if clicking on Close Port Forward button in status bar
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            let clicked_close_pf = {
                if let Some(rect) = *self.close_pf_button_rect.borrow() {
                    mouse.column >= rect.x
                        && mouse.column < rect.x + rect.width
                        && mouse.row >= rect.y
                        && mouse.row < rect.y + rect.height
                } else {
                    false
                }
            };

            if clicked_close_pf {
                self.close_selected_port_forward().await;
                return;
            }
        }

        // Mux split-pane focus, item click, and divider drag
        let mut mux_action = None;
        if self.modal.is_none() {
            if let Some(mux) = &mut self.mux_state {
                let (left_rect, right_rect) = mux.pane_rects;
                let total_w = left_rect.width + right_rect.width;

                if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                    mux.is_dragging_divider = false;
                }

                if mouse.kind == MouseEventKind::Drag(MouseButton::Left) {
                    if mux.is_dragging_divider
                        && total_w > 0
                        && mouse.row >= left_rect.y
                        && mouse.row < left_rect.y + left_rect.height
                    {
                        let col_offset = mouse.column.saturating_sub(left_rect.x);
                        let new_ratio = ((col_offset as u32 * 100) / total_w as u32) as u16;
                        mux.split_ratio = new_ratio.clamp(20, 80);
                        return;
                    }
                }

                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    let divider_col = left_rect.x + left_rect.width;
                    if total_w > 0
                        && mouse.row >= left_rect.y
                        && mouse.row < left_rect.y + left_rect.height
                        && (mouse.column as i32 - divider_col as i32).abs() <= 1
                    {
                        mux.is_dragging_divider = true;
                    } else {
                        mux.is_dragging_divider = false;
                    }

                    let in_left = mouse.column >= left_rect.x
                        && mouse.column < left_rect.x + left_rect.width
                        && mouse.row >= left_rect.y
                        && mouse.row < left_rect.y + left_rect.height;
                    let in_right = mouse.column >= right_rect.x
                        && mouse.column < right_rect.x + right_rect.width
                        && mouse.row >= right_rect.y
                        && mouse.row < right_rect.y + right_rect.height;

                    if in_left && mux.focused_pane != 0 {
                        mux_action = Some("switch");
                    } else if in_right && mux.focused_pane != 1 {
                        mux_action = Some("switch");
                    } else if in_right && mux.focused_pane == 1 && mux.picker.is_some() {
                        let list_y = right_rect.y.saturating_add(4);
                        let list_h = right_rect.height.saturating_sub(5);
                        if mouse.row >= list_y && mouse.row < list_y + list_h {
                            let click_row = (mouse.row - list_y) as usize;
                            let item_offset = click_row / 2;
                            let picker = mux.picker.as_mut().unwrap();
                            let filtered_len = picker.filtered_items().len();
                            let visible_items = (list_h as usize / 2).max(1);
                            let sel = picker.selected_idx.min(filtered_len.saturating_sub(1));
                            let start_idx = if sel >= visible_items {
                                sel + 1 - visible_items
                            } else {
                                0
                            };
                            let clicked_idx = start_idx + item_offset;
                            if clicked_idx < filtered_len {
                                if picker.selected_idx == clicked_idx {
                                    mux_action = Some("activate");
                                } else {
                                    picker.selected_idx = clicked_idx;
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        }
        match mux_action {
            Some("switch") => {
                self.switch_mux_focus();
                return;
            }
            Some("activate") => {
                self.activate_mux_right_context().await;
                return;
            }
            _ => {}
        }

        // 1. Check if clicking on header context chips
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            let clicked_ctx = self
                .context_chip_rects
                .borrow()
                .iter()
                .find_map(|(rect, name)| {
                    if mouse.column >= rect.x
                        && mouse.column < rect.x + rect.width
                        && mouse.row >= rect.y
                        && mouse.row < rect.y + rect.height
                    {
                        Some(name.clone())
                    } else {
                        None
                    }
                });

            if let Some(target) = clicked_ctx {
                if target == ":ctx" {
                    self.open_context_picker();
                } else if target != self.active_context {
                    self.switch_context(target).await;
                }
                return;
            }
        }

        // Check if clicking inside MetricsTimeline modal range buttons
        if let Some(Modal::MetricsTimeline(ref mut panel)) = self.modal {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                let clicked_range = {
                    if let Ok(lock) = panel.range_button_rects.lock() {
                        lock.iter().find_map(|(rect, r)| {
                            if mouse.column >= rect.x
                                && mouse.column < rect.x + rect.width
                                && mouse.row >= rect.y
                                && mouse.row < rect.y + rect.height
                            {
                                Some(*r)
                            } else {
                                None
                            }
                        })
                    } else {
                        None
                    }
                };
                if let Some(r) = clicked_range {
                    panel.range = r;
                    return;
                }
            }
        }

        if matches!(self.active_view, ActiveView::Assistant) {
            let vp = self.assistant_state.last_viewport_rect.get();
            let is_inside_vp = mouse.column >= vp.x
                && mouse.column < vp.x + vp.width
                && mouse.row >= vp.y
                && mouse.row < vp.y + vp.height;

            // Handle scroll wheel within assistant viewport
            if is_inside_vp {
                if mouse.kind == MouseEventKind::ScrollUp {
                    self.assistant_state.scroll_up(3);
                    return;
                } else if mouse.kind == MouseEventKind::ScrollDown {
                    self.assistant_state.scroll_down(3);
                    return;
                }
            }

            // Implicit release if mouse moved without buttons pressed while selecting:
            // finalize at the last recorded selection endpoint rather than overwriting with hover coordinates.
            if mouse.kind == MouseEventKind::Moved && self.assistant_state.is_selecting {
                if let Some(text) = self.assistant_state.finish_implicit_release() {
                    self.copy_selection_and_toast(text);
                }
                return;
            }

            if self.assistant_state.is_selecting {
                match mouse.kind {
                    MouseEventKind::Drag(MouseButton::Left) => {
                        self.assistant_state.mouse_drag(mouse.row, mouse.column);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if let Some(text) = self.assistant_state.mouse_up(mouse.row, mouse.column) {
                            self.copy_selection_and_toast(text);
                        }
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        self.assistant_state.clear_selection();
                        if is_inside_vp {
                            self.assistant_state.mouse_down(mouse.row, mouse.column);
                        }
                    }
                    _ => {}
                }
            } else if is_inside_vp {
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    self.assistant_state.mouse_down(mouse.row, mouse.column);
                }
            } else if matches!(mouse.kind, MouseEventKind::Down(_)) {
                self.assistant_state.clear_selection();
            }
        } else if self.assistant_state.is_selecting {
            // Mouse event arrived in another view while Assistant selection was pending:
            // cancel active drag-scroll and selection to prevent background drift.
            self.assistant_state.clear_selection();
        }

        if let ActiveView::Yaml(yaml) = &mut self.active_view {
            let vp = yaml.last_viewport_rect.get();
            if mouse.column >= vp.x
                && mouse.column < vp.x + vp.width
                && mouse.row >= vp.y
                && mouse.row < vp.y + vp.height
            {
                let screen_row = mouse.row.saturating_sub(vp.y) as usize;
                let line_idx = yaml.scroll_offset + screen_row;

                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        yaml.start_selection(line_idx);
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        yaml.update_selection(line_idx);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if let Some(selected) = yaml.finish_selection(line_idx) {
                            self.copy_selection_and_toast(selected);
                        }
                    }
                    MouseEventKind::ScrollDown => {
                        yaml.scroll_down(3);
                    }
                    MouseEventKind::ScrollUp => {
                        yaml.scroll_up(3);
                    }
                    _ => {}
                }
            } else if matches!(mouse.kind, MouseEventKind::Down(_)) {
                yaml.clear_selection();
            }
        }

        // Table mouse row selection and scrolling
        if let ActiveView::Table(table) = &mut self.active_view {
            let vp = table.last_viewport_rect.get();
            if mouse.column >= vp.x
                && mouse.column < vp.x + vp.width
                && mouse.row >= vp.y
                && mouse.row < vp.y + vp.height
            {
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        let data_start_y = vp.y + 2;
                        if mouse.row >= data_start_y {
                            let screen_row = (mouse.row - data_start_y) as usize;
                            let target_idx = table.last_start_idx.get() + screen_row;
                            if target_idx < table.filtered_indices.len() {
                                table.selected_idx = target_idx;
                            }
                        }
                    }
                    MouseEventKind::ScrollDown => {
                        for _ in 0..3 {
                            table.select_next();
                        }
                    }
                    MouseEventKind::ScrollUp => {
                        for _ in 0..3 {
                            table.select_prev();
                        }
                    }
                    _ => {}
                }
            }
        }

        // Node Inspector pods table mouse selection and scrolling
        if let ActiveView::NodeInspector(inspector) = &mut self.active_view {
            let vp = inspector.last_pods_table_rect.get();
            if mouse.column >= vp.x
                && mouse.column < vp.x + vp.width
                && mouse.row >= vp.y
                && mouse.row < vp.y + vp.height
            {
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        let data_start_y = vp.y + 1; // pods header is 1 line
                        if mouse.row >= data_start_y {
                            let screen_row = (mouse.row - data_start_y) as usize;
                            let target_idx = inspector.last_scroll_offset.get() + screen_row;
                            if let Some(d) = &inspector.details {
                                if target_idx < d.pods.len() {
                                    inspector.selected_pod_idx = target_idx;
                                }
                            }
                        }
                    }
                    MouseEventKind::ScrollDown => {
                        inspector.select_next();
                    }
                    MouseEventKind::ScrollUp => {
                        inspector.select_prev();
                    }
                    _ => {}
                }
            }
        }

        // Tree view scrolling
        if let ActiveView::Tree(tree) = &mut self.active_view {
            match mouse.kind {
                MouseEventKind::ScrollDown => {
                    tree.select_next();
                }
                MouseEventKind::ScrollUp => {
                    tree.select_prev();
                }
                _ => {}
            }
        }

        // Top view scrolling
        if let ActiveView::Top(top) = &mut self.active_view {
            match mouse.kind {
                MouseEventKind::ScrollDown => {
                    top.select_next();
                }
                MouseEventKind::ScrollUp => {
                    top.select_prev();
                }
                _ => {}
            }
        }

        // Logs view scrolling
        if let ActiveView::Logs(logs) = &mut self.active_view {
            match mouse.kind {
                MouseEventKind::ScrollDown => {
                    logs.scroll_down(3);
                }
                MouseEventKind::ScrollUp => {
                    logs.scroll_up(3);
                }
                _ => {}
            }
        }

        // Describe view scrolling
        if let ActiveView::Describe(desc) = &mut self.active_view {
            match mouse.kind {
                MouseEventKind::ScrollDown => {
                    desc.scroll_down(3);
                }
                MouseEventKind::ScrollUp => {
                    desc.scroll_up(3);
                }
                _ => {}
            }
        }

        // GPU View mouse selection, hover & scrolling
        if let ActiveView::GpuInfo(gpu) = &mut self.active_view {
            let left_vp = gpu.last_left_pane_rect.get();
            if mouse.column >= left_vp.x
                && mouse.column < left_vp.x + left_vp.width
                && mouse.row >= left_vp.y
                && mouse.row < left_vp.y + left_vp.height
            {
                let data_start_y = left_vp.y + 3;
                if mouse.row >= data_start_y {
                    let screen_row = (mouse.row - data_start_y) as usize;
                    let target_idx = gpu.last_nodes_start_idx.get() + screen_row;
                    if let Some(ci) = &gpu.cluster_info {
                        if target_idx < ci.nodes.len() {
                            gpu.selected_node_idx = target_idx;
                            gpu.selected_pod_idx = 0;
                            gpu.focused_pane = gpu_view::GpuPane::Nodes;
                        }
                    }
                }
                match mouse.kind {
                    MouseEventKind::ScrollDown => gpu.select_next_node(),
                    MouseEventKind::ScrollUp => gpu.select_prev_node(),
                    _ => {}
                }
            }

            let pods_vp = gpu.last_pods_pane_rect.get();
            if mouse.column >= pods_vp.x
                && mouse.column < pods_vp.x + pods_vp.width
                && mouse.row >= pods_vp.y
                && mouse.row < pods_vp.y + pods_vp.height
            {
                let data_start_y = pods_vp.y + 2;
                if mouse.row >= data_start_y {
                    let screen_row = (mouse.row - data_start_y) as usize;
                    let target_idx = gpu.last_pods_start_idx.get() + screen_row;
                    if let Some(node) = gpu.selected_node() {
                        if target_idx < node.pods.len() {
                            gpu.selected_pod_idx = target_idx;
                            gpu.focused_pane = gpu_view::GpuPane::Pods;
                        }
                    }
                }
                match mouse.kind {
                    MouseEventKind::ScrollDown => gpu.select_next_pod(),
                    MouseEventKind::ScrollUp => gpu.select_prev_pod(),
                    _ => {}
                }
            }
        }

        // Global drag-to-copy selection for every view without its own
        // handler (tables, logs, describe, helm, overview, ...). The text is
        // captured from the rendered buffer, so whatever is visible is what
        // gets copied.
        if !matches!(
            self.active_view,
            ActiveView::Assistant | ActiveView::Yaml(_)
        ) {
            self.drag_to_copy(mouse);
        }
    }

    /// Select what is on screen with a left drag, and copy it on release.
    fn drag_to_copy(&mut self, mouse: crossterm::event::MouseEvent) {
        use crossterm::event::{MouseButton, MouseEventKind};
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.screen_selection =
                    Some(((mouse.column, mouse.row), (mouse.column, mouse.row)));
                self.screen_selecting = true;
                self.screen_selection_text.borrow_mut().clear();
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.screen_selecting {
                    if let Some(sel) = &mut self.screen_selection {
                        sel.1 = (mouse.column, mouse.row);
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.screen_selecting {
                    self.screen_selecting = false;
                    match self.screen_selection {
                        Some((anchor, cursor)) if anchor != cursor => {
                            let text = self.screen_selection_text.borrow().clone();
                            if text.trim().is_empty() {
                                self.screen_selection = None;
                            } else {
                                tokio::spawn(async move {
                                    let _ = copy_to_clipboard(&text);
                                });
                                self.set_toast(
                                    "✓ Copied selection to clipboard".to_string(),
                                    Theme::status_ok(),
                                );
                            }
                        }
                        _ => self.screen_selection = None,
                    }
                }
            }
            _ => {}
        }
    }

    pub fn apply_current_filter(&mut self) {
        let filter = self.filter_buffer.clone();
        match &mut self.active_view {
            ActiveView::Table(table) => {
                table.apply_filter(&filter);
            }
            ActiveView::Describe(desc) => {
                desc.set_search_query(&filter);
            }
            ActiveView::Yaml(yaml) => {
                yaml.set_search_query(&filter);
            }
            ActiveView::Logs(logs) => {
                logs.set_search_query(&filter);
            }
            ActiveView::Top(top) => {
                top.filter = filter;
                top.clamp_selection();
            }
            ActiveView::Helm(helm) => {
                helm.filter_query = filter;
                let count = helm.filtered_indices().len();
                if helm.selected_idx >= count {
                    helm.selected_idx = count.saturating_sub(1);
                }
            }
            ActiveView::HelmDetail(detail) => {
                detail.set_search_query(&filter);
            }
            ActiveView::Argo(argo) => {
                argo.filter_query = filter;
                let count = argo.filtered_indices().len();
                if argo.selected_idx >= count {
                    argo.selected_idx = count.saturating_sub(1);
                }
            }
            ActiveView::ArgoDetail(detail) => {
                detail.search_query = filter;
            }
            ActiveView::Bgp(bgp) => {
                bgp.search_query = filter;
                bgp.clamp_selection();
            }
            ActiveView::Changed(changed) => {
                changed.filter_query = filter;
                changed.clamp_selection();
            }
            _ => {}
        }
    }

    pub fn clear_current_filter(&mut self) {
        self.filter_buffer.clear();
        match &mut self.active_view {
            ActiveView::Table(table) => {
                table.active_reason_filter = None;
                table.apply_filter("");
            }
            ActiveView::Describe(desc) => {
                desc.clear_search();
            }
            ActiveView::Yaml(yaml) => {
                yaml.clear_search();
            }
            ActiveView::Logs(logs) => {
                logs.clear_search();
            }
            ActiveView::Top(top) => {
                top.filter.clear();
                top.clamp_selection();
            }
            ActiveView::Helm(helm) => {
                helm.filter_query.clear();
            }
            ActiveView::HelmDetail(detail) => {
                detail.clear_search();
            }
            ActiveView::Argo(argo) => {
                argo.filter_query.clear();
            }
            ActiveView::ArgoDetail(detail) => {
                detail.search_query.clear();
            }
            ActiveView::Bgp(bgp) => {
                bgp.search_query.clear();
                bgp.clamp_selection();
            }
            ActiveView::Changed(changed) => {
                changed.filter_query.clear();
            }
            _ => {}
        }
    }

    pub fn handle_paste(&mut self, text: String) {
        // Nothing under an agent's approval prompt takes input while it is up.
        if !self.consents.is_empty() {
            return;
        }
        if self.input_mode == InputMode::Command {
            self.command_tab_base = None;
            self.command_tab_target = None;
            let cleaned = text.replace("\r\n", " ").replace('\n', " ");
            self.command_buffer.push_str(&cleaned);
            self.command_suggestion_idx = 0;
            return;
        }
        if self.input_mode == InputMode::Filter {
            let cleaned = text.replace("\r\n", "").replace('\n', "");
            self.filter_buffer.push_str(&cleaned);
            self.apply_current_filter();
            return;
        }
        if let Some(mux) = &mut self.mux_state {
            if mux.focused_pane == 1 && mux.picker.is_some() {
                let picker = mux.picker.as_mut().unwrap();
                let cleaned = text.replace(['\r', '\n'], "");
                picker.filter.push_str(&cleaned);
                picker.selected_idx = 0;
                return;
            }
        }
        if let ActiveView::Assistant = &mut self.active_view {
            // The Assistant input is multi-line: keep a pasted log's lines,
            // and paste at the cursor rather than at the end.
            self.assistant_state
                .insert_str(&normalize_line_breaks(&text));
            return;
        }
        if let ActiveView::Settings(ref mut settings) = self.active_view {
            if let Some(picker) = settings.picker.as_mut() {
                picker.query.push_str(&text.replace(['\r', '\n'], ""));
                picker.selected = 0;
                return;
            }
            if settings.is_editing {
                let cleaned = text.replace("\r\n", "").replace('\n', "");
                settings.edit_buffer.push_str(&cleaned);
                return;
            }
        }
        if let ActiveView::TuiConfig(ref mut cfg) = self.active_view {
            if cfg.is_editing {
                let cleaned = text.replace("\r\n", "").replace('\n', "");
                cfg.insert_str(&cleaned);
                return;
            }
        }
        if let Some(ref mut modal) = self.modal {
            match modal {
                Modal::Scale { ref mut input, .. } => {
                    let cleaned = text.replace("\r\n", "").replace('\n', "");
                    input.push_str(&cleaned);
                }
                Modal::NodeSsh {
                    ref mut destination_input,
                    ref mut cursor_pos,
                    ..
                } => {
                    let cleaned = text.replace("\r\n", "").replace('\n', "");
                    let pos = (*cursor_pos).min(destination_input.chars().count());
                    let mut chars: Vec<char> = destination_input.chars().collect();
                    let added_len = cleaned.chars().count();
                    for (i, c) in cleaned.chars().enumerate() {
                        chars.insert(pos + i, c);
                    }
                    *destination_input = chars.into_iter().collect();
                    *cursor_pos = pos + added_len;
                }
                Modal::PortForward {
                    ref mut local_port_input,
                    ..
                } => {
                    let cleaned = text.replace("\r\n", "").replace('\n', "");
                    local_port_input.push_str(&cleaned);
                }
                Modal::AddCluster {
                    ref mut input,
                    ref mut cursor_pos,
                    ref mut error_message,
                    ref mut preview_contexts,
                } => {
                    match Self::apply_add_cluster_paste(
                        input,
                        cursor_pos,
                        &text,
                        "Pasted content exceeds 1 MB limit",
                    ) {
                        Ok(()) => {
                            let (preview, err) = Self::parse_add_cluster_preview(input);
                            *preview_contexts = preview;
                            *error_message = err;
                        }
                        Err(msg) => {
                            *error_message = Some(msg);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub async fn execute_colon_command(&mut self, cmd: &str) {
        let trimmed = cmd.trim();
        if trimmed == "save-ai"
            || trimmed == "export-ai"
            || (trimmed == "save" && matches!(self.active_view, ActiveView::Assistant))
        {
            let prov = self.ai_settings.default_provider;
            let prov_name = crate::ai_config::provider_display_name(prov);
            let model = self.ai_settings.get_model(prov);
            match self
                .assistant_state
                .save_conversation_to_file(prov_name, &model, None)
            {
                Ok(path) => self.set_toast(
                    format!("✓ Saved conversation to {}", path.display()),
                    Theme::status_ok(),
                ),
                Err(err) => self.set_toast(
                    format!("Failed to save conversation: {}", err),
                    Theme::status_error(),
                ),
            }
            return;
        }
        if trimmed == "clear-ai"
            || (trimmed == "clear" && matches!(self.active_view, ActiveView::Assistant))
        {
            self.assistant_state.clear_conversation();
            self.set_toast("✓ Conversation cleared".to_string(), Theme::status_ok());
            return;
        }

        if trimmed == "tree" || trimmed == "lineage" || trimmed == "related" {
            if let ActiveView::Table(ref table) = self.active_view {
                if let Some(name) = table.selected_resource_name() {
                    let kind = table.kind.display_name().to_string();
                    let ns = table.selected_namespace().or_else(|| {
                        if self.active_namespace.is_empty() {
                            None
                        } else {
                            Some(self.active_namespace.clone())
                        }
                    });
                    self.open_resource_tree(kind, name, ns, None);
                    return;
                }
            }
            self.set_toast(
                "Select a resource in table to view its relationship tree".to_string(),
                Theme::status_warn(),
            );
            return;
        }
        if trimmed == "actions" || trimmed == "act" {
            if let ActiveView::Table(ref table) = self.active_view {
                if let Some(name) = table.selected_resource_name() {
                    let kind = table.kind.display_name().to_string();
                    let ns = table.selected_namespace().or_else(|| {
                        if self.active_namespace.is_empty() {
                            None
                        } else {
                            Some(self.active_namespace.clone())
                        }
                    });
                    self.open_action_palette(kind, name, ns);
                    return;
                }
            }
            self.set_toast(
                "Select a resource in table to open its actions palette".to_string(),
                Theme::status_warn(),
            );
            return;
        }

        if trimmed == "metrics" || trimmed == "metric" {
            if let ActiveView::Table(ref table) = self.active_view {
                if let Some(name) = table.selected_resource_name() {
                    let kind_str = table.kind.display_name().to_string();
                    if table.kind == ResourceKind::Nodes || table.kind == ResourceKind::Pods {
                        let ns = if table.kind == ResourceKind::Nodes {
                            None
                        } else {
                            table.selected_namespace().or_else(|| {
                                if self.active_namespace.is_empty() {
                                    None
                                } else {
                                    Some(self.active_namespace.clone())
                                }
                            })
                        };
                        let samples = if table.kind == ResourceKind::Nodes {
                            self.refresh_node_metrics();
                            self.node_metrics_history
                                .get(&name)
                                .map(|h| h.iter().cloned().collect())
                                .unwrap_or_default()
                        } else {
                            self.refresh_pod_metrics();
                            self.pod_metrics_history
                                .get(&name)
                                .map(|h| h.iter().cloned().collect())
                                .unwrap_or_default()
                        };
                        let panel_state = crate::views::metrics_panel_view::MetricsPanelState::new(
                            kind_str, name, ns, samples,
                        );
                        self.modal = Some(Modal::MetricsTimeline(panel_state));
                        return;
                    }
                }
            }
            self.set_toast(
                "Select a Pod or Node to view its live metrics timeline".to_string(),
                Theme::status_warn(),
            );
            return;
        }

        if trimmed == "reasons" || trimmed == "reason" {
            if let ActiveView::Table(ref table) = self.active_view {
                if table.kind == ResourceKind::Events {
                    let tallies = crate::views::reason_rail::tally_event_reasons(&table.raw_items);
                    self.modal = Some(Modal::ReasonRail {
                        tallies,
                        selected_idx: table.selected_reason_idx,
                        active_filter: table.active_reason_filter.clone(),
                    });
                    return;
                }
            }
            self.set_toast(
                ":reasons is only available when viewing Events (:events)".to_string(),
                Theme::status_warn(),
            );
            return;
        }

        let (cmd_base, arg_opt) = if let Some(pos) = trimmed.find(char::is_whitespace) {
            (&trimmed[..pos], Some(trimmed[pos..].trim()))
        } else {
            (trimmed, None)
        };

        let resolved = resolve_command_with_crds(trimmed, &self.crds).or_else(|| {
            resolve_command_with_crds(cmd_base, &self.crds).or_else(|| {
                let suggestions = command_suggestions_with_crds(cmd_base, &self.crds);
                if let Some((top, score)) = suggestions.first() {
                    if *score >= 80 {
                        return Some(top.target.clone());
                    }
                }
                None
            })
        });

        if let Some(target) = resolved {
            self.execute_command_target(target).await;
            if let Some(arg) = arg_opt {
                if !arg.is_empty() {
                    if let ActiveView::Argo(ref mut argo) = self.active_view {
                        argo.filter_query = arg.to_string();
                    } else if let ActiveView::Changed(ref mut changed) = self.active_view {
                        if srelens_kube::changed::parse_duration(arg).is_ok() {
                            changed.set_window_by_str(arg);
                            self.refresh_changed_triage();
                        } else {
                            changed.filter_query = arg.to_string();
                        }
                    }
                }
            }
        } else {
            self.set_toast(
                format!("Unknown command: '{}' (type :help or ?)", trimmed),
                Theme::status_warn(),
            );
        }
    }

    /// Set the Assistant's persona from what the user typed: an id, a name, or
    /// `off`. Saved with the AI settings; announced either way.
    pub fn set_persona(&mut self, key: &str) {
        if crate::ai_personas::is_off_word(key) {
            self.ai_settings.persona = None;
            let _ = self.ai_settings.save();
            self.set_toast("Assistant persona off".to_string(), Theme::status_ok());
            return;
        }
        match crate::ai_personas::find(key) {
            Some(p) => {
                self.ai_settings.persona = Some(p.id.to_string());
                let _ = self.ai_settings.save();
                let note = if p.read_only { " (read-only)" } else { "" };
                self.set_toast(
                    format!("Assistant persona: {}{}", p.name, note),
                    Theme::status_ok(),
                );
            }
            None => {
                let ids: Vec<&str> = crate::ai_personas::all().iter().map(|p| p.id).collect();
                self.set_toast(
                    format!("Unknown persona '{}'. Choose: {}, or off.", key, ids.join(", ")),
                    Theme::status_warn(),
                );
            }
        }
    }

    pub fn open_context_picker(&mut self) {
        let items: Vec<crate::ui::dialogs::ContextPickerItem> = self
            .contexts
            .iter()
            .map(|c| crate::ui::dialogs::ContextPickerItem {
                name: c.name.clone(),
                cluster: c.cluster.clone(),
                server: c.server.clone(),
                namespace: c.namespace.clone(),
                is_local: c.is_local,
                provider: c.provider.clone(),
                source_file: c.source_file.clone(),
            })
            .collect();
        self.modal = Some(Modal::ContextPicker {
            contexts: items,
            current_context: self.active_context.clone(),
            selected_idx: 0,
            filter: String::new(),
        });
    }

    pub fn open_mux_split(&mut self) {
        if self.mux_state.is_some() {
            self.set_toast("Already in mux split mode".to_string(), Theme::status_ok());
            return;
        }

        let items: Vec<crate::ui::dialogs::ContextPickerItem> = self
            .contexts
            .iter()
            .filter(|c| c.name != self.active_context)
            .map(|c| crate::ui::dialogs::ContextPickerItem {
                name: c.name.clone(),
                cluster: c.cluster.clone(),
                server: c.server.clone(),
                namespace: c.namespace.clone(),
                is_local: c.is_local,
                provider: c.provider.clone(),
                source_file: c.source_file.clone(),
            })
            .collect();

        if items.is_empty() {
            self.set_toast(
                "MUX split requires at least two contexts in kubeconfig".to_string(),
                Theme::status_error(),
            );
            return;
        }

        self.mux_state = Some(crate::mux::MuxState {
            focused_pane: 1, // Start focused on right pane context picker
            split_ratio: 50,
            is_dragging_divider: false,
            pane_rects: (
                ratatui::layout::Rect::default(),
                ratatui::layout::Rect::default(),
            ),
            picker: Some(crate::mux::ContextPickerState {
                contexts: items,
                selected_idx: 0,
                filter: String::new(),
            }),
            inactive_pane: None,
            parked_metrics_tick_counter: 0,
            parked_helm_tick_counter: 0,
        });

        self.set_toast(
            "MUX split: select a context for the right pane (Ctrl+b to switch, Shift+D to close)"
                .to_string(),
            Theme::status_ok(),
        );
    }

    pub async fn activate_mux_right_context(&mut self) {
        let (selected_ctx, target_ns) = if let Some(mux) = &self.mux_state {
            if let Some(picker) = &mux.picker {
                let filtered = picker.filtered_items();
                if let Some(chosen) = filtered.get(picker.selected_idx) {
                    (Some(chosen.name.clone()), chosen.namespace.clone())
                } else {
                    (None, String::new())
                }
            } else {
                (None, String::new())
            }
        } else {
            (None, String::new())
        };

        let Some(new_context) = selected_ctx else {
            return;
        };

        if new_context == self.active_context {
            self.set_toast(
                format!("Cluster '{}' is already active in left pane", new_context),
                Theme::status_error(),
            );
            return;
        }

        // 1. Snapshot the left pane from App into ClusterPaneState
        let left_pane = crate::mux::ClusterPaneState::extract_from_app(self);

        // Inherit the left pane's resource view kind if applicable (e.g. Pods, Deployments)
        let target_kind = match &left_pane.active_view {
            ActiveView::Table(t) => t.kind.clone(),
            _ => ResourceKind::Pods,
        };

        // 2. Park left pane in mux.inactive_pane, clear picker, keep focus on right (pane 1)
        if let Some(mux) = &mut self.mux_state {
            mux.picker = None;
            mux.inactive_pane = Some(left_pane);
            mux.focused_pane = 1;
        }

        // 3. Initialize the right cluster in App
        self.active_context = new_context.clone();
        if let Some(ctx) = self.contexts.iter().find(|c| c.name == new_context) {
            self.cluster_name = ctx.cluster.clone();
            self.server_url = ctx.server.clone();
            self.active_namespace = if !target_ns.is_empty() {
                target_ns
            } else {
                ctx.namespace.clone()
            };
        } else {
            self.active_namespace = target_ns;
        }

        self.cluster_version = "Connecting...".to_string();
        self.is_connected = false;
        self.connection_attempt_start = Instant::now();
        self.cluster_unreachable = false;
        self.active_view = ActiveView::Table(ResourceTableState::new(target_kind));
        self.nav_stack.clear();
        self.filter_buffer.clear();
        self.current_watch_channel = None;
        self.active_watch_channels.clear();
        self.active_watch_pool.clear();
        self.namespaces.clear();
        self.namespace_discovery_error = None;
        self.cluster_overview_data = None;
        // Bring back the conversation this cluster already had, as
        // `switch_context_internal` does (#1079).
        self.assistant_state = self
            .assistant_states
            .remove(&new_context)
            .unwrap_or_else(|| {
                crate::views::assistant_view::AssistantViewState::for_context(&new_context)
            });
        self.assistant_state.caveman_level = self.ai_settings.get_caveman_level();
        self.input_mode = crate::ui::statusbar::InputMode::Normal;
        self.command_buffer.clear();
        self.command_suggestion_idx = 0;
        self.command_tab_base = None;
        self.command_tab_target = None;
        self.active_log_channel = None;
        self.node_metrics_history.clear();
        self.pod_metrics_history.clear();

        self.set_toast(
            format!(
                "Right pane connected to '{}' (Click or Ctrl+b to switch focus)",
                new_context
            ),
            Theme::status_ok(),
        );

        self.refresh_cluster_info();
        self.refresh_cluster_overview();
        self.crds = crate::commands::load_cached_crds(&self.active_context);
        self.refresh_crds();
        self.refresh_namespaces();
        self.restart_active_watch().await;
    }

    pub fn switch_mux_focus(&mut self) {
        if self.modal.is_some() {
            return;
        }

        self.input_mode = crate::ui::statusbar::InputMode::Normal;
        self.command_buffer.clear();
        self.command_suggestion_idx = 0;
        self.command_tab_base = None;
        self.command_tab_target = None;
        // The button's release will reach the other pane, so end a drag in
        // this one's chat here, or its tick keeps scrolling it (#1087).
        if self.assistant_state.is_selecting {
            self.assistant_state.clear_selection();
        }

        let mut mux = match self.mux_state.take() {
            Some(m) => m,
            None => return,
        };

        if mux.picker.is_some() {
            mux.focused_pane = 1 - mux.focused_pane;
            self.mux_state = Some(mux);
            return;
        }

        if let Some(mut inactive) = mux.inactive_pane.take() {
            inactive.swap_with_app(self);
            mux.focused_pane = 1 - mux.focused_pane;
            let pane_idx = mux.focused_pane + 1;
            let ctx = self.active_context.clone();
            mux.inactive_pane = Some(inactive);
            self.mux_state = Some(mux);
            self.set_toast(
                format!("Focused pane {}: '{}'", pane_idx, ctx),
                Theme::status_ok(),
            );
        } else {
            self.mux_state = Some(mux);
        }
    }

    pub fn close_mux_split(&mut self) {
        if let Some(mux) = self.mux_state.take() {
            if let Some(inactive) = mux.inactive_pane {
                let closed_idx = mux.focused_pane + 1;
                let closed_ctx = self.active_context.clone();

                // 1. Stop active/focused pane's watch channels and log stream
                for ch in &self.active_watch_channels {
                    self.watch_manager.stop(ch);
                }
                if let Some(log_ch) = &self.active_log_channel {
                    self.logs_manager.stop(log_ch);
                }
                self.assistant_state.cancel_turn();
                // Keep the closed cluster's conversation for its next visit,
                // as a context switch does: `:mux` took it out of
                // `assistant_states` when the pane opened (#1079).
                let closed_state = std::mem::replace(
                    &mut self.assistant_state,
                    crate::views::assistant_view::AssistantViewState::new(),
                );
                self.assistant_states
                    .insert(closed_ctx.clone(), closed_state);

                // 2. Promote the parked/inactive pane into self as the surviving view
                inactive.apply_to_app(self);

                self.set_toast(
                    format!("Closed pane {}: '{}'", closed_idx, closed_ctx),
                    Theme::status_ok(),
                );
            } else {
                self.set_toast("Cancelled MUX split".to_string(), Theme::status_ok());
            }
        }
    }

    pub fn open_add_cluster_modal(&mut self) {
        let clip = get_clipboard_text().unwrap_or_default();
        let (input, preview_contexts, error_message) = if !clip.trim().is_empty() {
            let (preview, err) = Self::parse_add_cluster_preview(&clip);
            if err.is_none() && !preview.is_empty() {
                (clip, preview, None)
            } else {
                (String::new(), vec![], None)
            }
        } else {
            (String::new(), vec![], None)
        };

        let cursor_pos = input.chars().count();
        self.modal = Some(Modal::AddCluster {
            input,
            cursor_pos,
            error_message,
            preview_contexts,
        });
    }

    fn apply_add_cluster_paste(
        input: &mut String,
        cursor_pos: &mut usize,
        raw_text: &str,
        limit_error_message: &str,
    ) -> Result<(), String> {
        let cleaned = raw_text.replace("\r\n", "\n");
        if input.len().saturating_add(cleaned.len()) > 1024 * 1024 {
            return Err(limit_error_message.to_string());
        }
        let pos = (*cursor_pos).min(input.chars().count());
        let added_len = cleaned.chars().count();
        let byte_pos = input
            .char_indices()
            .nth(pos)
            .map(|(b, _)| b)
            .unwrap_or(input.len());
        input.insert_str(byte_pos, &cleaned);
        *cursor_pos = pos + added_len;
        Ok(())
    }

    fn parse_add_cluster_preview(input: &str) -> (Vec<String>, Option<String>) {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return (vec![], None);
        }

        if trimmed.contains('\n')
            || trimmed.starts_with("apiVersion:")
            || trimmed.starts_with("clusters:")
            || trimmed.starts_with("kind:")
        {
            match kube::config::Kubeconfig::from_yaml(trimmed) {
                Ok(cfg) => {
                    if cfg.contexts.is_empty() {
                        (vec![], Some("Kubeconfig contains no contexts".to_string()))
                    } else {
                        (cfg.contexts.into_iter().map(|c| c.name).collect(), None)
                    }
                }
                Err(e) => (vec![], Some(format!("Invalid YAML: {}", e))),
            }
        } else {
            let resolved_path = if trimmed.starts_with("~/") || trimmed == "~" {
                dirs::home_dir().map(|h| {
                    if trimmed == "~" {
                        h
                    } else {
                        h.join(&trimmed[2..])
                    }
                })
            } else {
                Some(PathBuf::from(trimmed))
            };

            if let Some(ref path) = resolved_path {
                if path.is_file() {
                    match std::fs::read_to_string(path) {
                        Ok(content) => match kube::config::Kubeconfig::from_yaml(&content) {
                            Ok(cfg) => {
                                if cfg.contexts.is_empty() {
                                    (vec![], Some("File contains no contexts".to_string()))
                                } else {
                                    (cfg.contexts.into_iter().map(|c| c.name).collect(), None)
                                }
                            }
                            Err(e) => (vec![], Some(format!("Invalid kubeconfig file: {}", e))),
                        },
                        Err(e) => (vec![], Some(format!("Cannot read file: {}", e))),
                    }
                } else if trimmed.contains('/')
                    || trimmed.starts_with('~')
                    || trimmed.starts_with('.')
                {
                    (vec![], Some("File does not exist".to_string()))
                } else {
                    match kube::config::Kubeconfig::from_yaml(trimmed) {
                        Ok(cfg) => {
                            if cfg.contexts.is_empty() {
                                (vec![], Some("Kubeconfig contains no contexts".to_string()))
                            } else {
                                (cfg.contexts.into_iter().map(|c| c.name).collect(), None)
                            }
                        }
                        Err(e) => (vec![], Some(format!("Invalid kubeconfig: {}", e))),
                    }
                }
            } else {
                (vec![], None)
            }
        }
    }

    pub async fn import_kubeconfig(&mut self, input: &str) -> Result<String, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("Input is empty".to_string());
        }

        let mut target_path: Option<PathBuf> = None;
        let mut parsed_config: Option<kube::config::Kubeconfig> = None;

        let config_dir = srelens_kube::connect::default_kubeconfig_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join(".kube").join("srelens-configs")))
            .ok_or_else(|| "Could not determine config directory to save kubeconfig".to_string())?;

        let resolved_path = if trimmed.starts_with("~/") || trimmed == "~" {
            dirs::home_dir().map(|h| {
                if trimmed == "~" {
                    h
                } else {
                    h.join(&trimmed[2..])
                }
            })
        } else {
            Some(PathBuf::from(trimmed))
        };

        if let Some(ref path) = resolved_path {
            if path.is_file() {
                match std::fs::read_to_string(path) {
                    Ok(content) => match kube::config::Kubeconfig::from_yaml(&content) {
                        Ok(cfg) => {
                            if cfg.contexts.is_empty() {
                                return Err("Kubeconfig file contains no contexts".to_string());
                            }
                            let first_ctx = cfg
                                .current_context
                                .as_deref()
                                .or_else(|| cfg.contexts.first().map(|c| c.name.as_str()))
                                .unwrap_or("cluster");

                            // Copy/persist into managed directory so it survives restarts
                            let saved_file = srelens_kube::connect::write_private_kubeconfig_file(
                                &config_dir,
                                first_ctx,
                                &content,
                            )?;
                            target_path = Some(saved_file);
                            parsed_config = Some(cfg);
                        }
                        Err(e) => {
                            return Err(format!("Invalid kubeconfig file: {}", e));
                        }
                    },
                    Err(e) => {
                        return Err(format!("Failed to read file: {}", e));
                    }
                }
            }
        }

        if parsed_config.is_none() {
            match kube::config::Kubeconfig::from_yaml(trimmed) {
                Ok(cfg) => {
                    if cfg.contexts.is_empty() {
                        return Err("Kubeconfig contains no contexts".to_string());
                    }

                    let first_ctx = cfg
                        .current_context
                        .as_deref()
                        .or_else(|| cfg.contexts.first().map(|c| c.name.as_str()))
                        .unwrap_or("cluster");

                    let saved_file = srelens_kube::connect::write_private_kubeconfig_file(
                        &config_dir,
                        first_ctx,
                        trimmed,
                    )?;
                    target_path = Some(saved_file);
                    parsed_config = Some(cfg);
                }
                Err(e) => {
                    if trimmed.contains('/') || trimmed.starts_with('~') || trimmed.starts_with('.')
                    {
                        return Err(format!("File does not exist or invalid: {}", trimmed));
                    }
                    return Err(format!("Invalid kubeconfig YAML: {}", e));
                }
            }
        }

        let target_path =
            target_path.ok_or_else(|| "Failed to resolve target kubeconfig path".to_string())?;
        let parsed = parsed_config.ok_or_else(|| "Failed to parse kubeconfig".to_string())?;

        if !self.kubeconfig_paths.contains(&target_path) {
            self.kubeconfig_paths.push(target_path.clone());
        }
        self.client_cache
            .ensure_paths(vec![target_path.clone()])
            .await;

        let resolved = srelens_kube::context_resolve::resolve_contexts(&self.kubeconfig_paths);
        self.contexts = resolved
            .iter()
            .map(|rc| ContextDto {
                name: rc.display_name.clone(),
                stable_id: rc.stable_id().to_string(),
                key: rc.key(),
                pinned_id: rc.pinned_id(),
                cluster: rc.cluster.clone(),
                server: rc.server.clone(),
                namespace: rc.namespace.clone(),
                is_current: rc.is_current,
                is_local: false,
                provider: None,
                distribution: None,
                source_file: rc.source.to_string_lossy().into_owned(),
                auth_kind: rc.auth_kind.clone(),
            })
            .collect();

        let target_context_name = parsed
            .current_context
            .as_deref()
            .or_else(|| parsed.contexts.first().map(|c| c.name.as_str()))
            .unwrap_or("");

        let target_dto = self
            .contexts
            .iter()
            .find(|c| {
                c.source_file == target_path.to_string_lossy()
                    && (c.name == target_context_name || c.key.ends_with(target_context_name))
            })
            .or_else(|| {
                self.contexts
                    .iter()
                    .find(|c| c.source_file == target_path.to_string_lossy())
            })
            .or_else(|| self.contexts.iter().find(|c| c.name == target_context_name));

        if let Some(dto) = target_dto {
            Ok(dto.name.clone())
        } else {
            Ok(target_context_name.to_string())
        }
    }

    pub async fn execute_view_target(&mut self, target: CommandTarget) {
        match target {
            CommandTarget::SwitchNamespace(new_ns) => {
                self.switch_namespace(new_ns).await;
                if matches!(self.active_view, ActiveView::Table(ref t) if t.kind == ResourceKind::Namespaces)
                {
                    self.switch_view_to_kind(ResourceKind::Pods).await;
                }
            }
            CommandTarget::ResourceInNamespace(kind, target_ns) => {
                let display_ns = if target_ns.is_empty() {
                    "all".to_string()
                } else {
                    target_ns.clone()
                };
                self.set_namespace_raw(target_ns);
                self.switch_view_to_kind(kind.clone()).await;
                self.set_toast(
                    format!("Switched to {} in [{}]", kind.display_name(), display_ns),
                    Theme::status_ok(),
                );
            }
            CommandTarget::CustomResourceInNamespace(crd, target_ns) => {
                let display_ns = if target_ns.is_empty() {
                    "all".to_string()
                } else {
                    target_ns.clone()
                };
                let crd_kind = crd.kind.clone();
                self.set_namespace_raw(target_ns);
                self.switch_view_to_crd(crd).await;
                self.set_toast(
                    format!("Switched to {} in [{}]", crd_kind, display_ns),
                    Theme::status_ok(),
                );
            }
            CommandTarget::Resource(kind) => self.switch_view_to_kind(kind).await,
            CommandTarget::CustomResource(crd) => self.switch_view_to_crd(crd).await,
            CommandTarget::Contexts => {
                self.open_context_picker();
            }
            CommandTarget::Mux => {
                self.open_mux_split();
            }
            CommandTarget::AddCluster => {
                self.open_add_cluster_modal();
            }
            CommandTarget::Namespaces => {
                if self.namespaces.is_empty() {
                    self.refresh_namespaces();
                }
                let initial_idx = self
                    .namespaces
                    .iter()
                    .position(|n| n == &self.active_namespace)
                    .unwrap_or(0);
                self.modal = Some(Modal::NamespacePicker {
                    namespaces: self.namespaces.clone(),
                    current_namespace: self.active_namespace.clone(),
                    selected_idx: initial_idx,
                    filter: String::new(),
                });
            }
            CommandTarget::Help => {
                self.show_help = true;
            }
            CommandTarget::Quit => {
                self.is_running = false;
            }
            CommandTarget::Notifications => {
                // Opening is not reading: entries are marked read as they are
                // drawn, so alerts below the fold stay unread until scrolled to.
                self.show_notifications = true;
                self.notifications_scroll = 0;
                self.notifications_seen_upto = self.notifications.raised();
            }
            CommandTarget::Persona => {
                let active = crate::ai_personas::row_of(self.ai_settings.persona.as_deref());
                self.modal = Some(Modal::PersonaPicker {
                    selected_idx: active,
                    active_idx: active,
                });
            }
            CommandTarget::SetPersona(key) => {
                self.set_persona(&key);
            }
            CommandTarget::ThemePicker => {
                let current_idx = Theme::active_index();
                self.modal = Some(Modal::ThemePicker {
                    selected_idx: current_idx,
                    initial_theme_idx: current_idx,
                });
            }
            CommandTarget::SetTheme(theme_name) => {
                if let Some(p) = Theme::set_theme_by_name(&theme_name) {
                    self.ai_settings.theme = Some(p.name.to_string());
                    let _ = self.ai_settings.save();
                    self.set_toast(
                        format!("Theme switched to {}", p.display_name),
                        Theme::status_ok(),
                    );
                } else {
                    self.set_toast(
                        format!("Unknown theme '{}'. Try :themes to pick.", theme_name),
                        Theme::status_warn(),
                    );
                }
            }
            CommandTarget::FeatureBanner => {
                self.modal = Some(Modal::FeatureBanner {
                    show_on_startup: self.tui_config.show_feature_banner,
                    update_available: self.tui_config.update_available.clone(),
                });
            }
            CommandTarget::Update => {
                if let Some(ref ver) = self.tui_config.update_available {
                    self.set_toast(
                        format!("▲ Update available: {} — run 'srectl update' in your terminal to install", ver),
                        Theme::status_warn(),
                    );
                } else {
                    self.set_toast("Checking for updates...".to_string(), Theme::status_ok());
                    self.spawn_update_check();
                }
            }
            CommandTarget::OpenUrl(_) => {}
        }
    }

    pub async fn execute_command_target(&mut self, target: CommandTarget) {
        match target {
            CommandTarget::OpenUrl(url) => {
                if url.is_empty() {
                    self.set_toast(
                        "Usage: :open <srelens://... or kind/name>".to_string(),
                        Theme::status_warn(),
                    );
                    return;
                }
                match crate::deep_link::DeepLink::parse(&url) {
                    Ok(link) => {
                        if let Err(err) = self.navigate_deep_link(&link).await {
                            self.set_toast(
                                format!("Navigation error: {}", err),
                                Theme::status_error(),
                            );
                        }
                    }
                    Err(err) => {
                        self.set_toast(format!("Invalid URL: {}", err), Theme::status_error());
                    }
                }
            }
            other => self.execute_view_target(other).await,
        }
    }

    pub async fn navigate_deep_link(
        &mut self,
        link: &crate::deep_link::DeepLink,
    ) -> Result<(), String> {
        match link {
            crate::deep_link::DeepLink::Cluster { context } => {
                if context != &self.active_context {
                    self.switch_context(context.clone()).await;
                }
                self.set_toast(
                    format!("Switched to cluster '{}'", context),
                    Theme::status_ok(),
                );
                Ok(())
            }
            crate::deep_link::DeepLink::View {
                context,
                namespace,
                target,
            } => {
                if let Some(ctx) = context {
                    if !ctx.is_empty() && ctx != &self.active_context {
                        self.switch_context(ctx.clone()).await;
                    }
                }
                if let Some(ns) = namespace {
                    if ns != &self.active_namespace {
                        self.switch_namespace(ns.clone()).await;
                    }
                }
                self.execute_view_target(target.clone()).await;
                Ok(())
            }
            crate::deep_link::DeepLink::Resource {
                context,
                namespace,
                kind,
                name,
            } => {
                if !context.is_empty() && context != &self.active_context {
                    self.switch_context(context.clone()).await;
                }
                if let Some(ns) = namespace {
                    if ns != &self.active_namespace {
                        self.switch_namespace(ns.clone()).await;
                    }
                }

                if kind.eq_ignore_ascii_case("helmrelease") || kind.eq_ignore_ascii_case("helm") {
                    let ns = namespace
                        .clone()
                        .unwrap_or_else(|| self.active_namespace.clone());
                    self.open_helm_detail(name.clone(), ns, HelmDetailTab::Overview);
                    self.set_toast(
                        format!("Navigated to Helm release '{}'", name),
                        Theme::status_ok(),
                    );
                    return Ok(());
                }

                // Resolve kind
                let target_cmd = crate::commands::resolve_command_with_crds(kind, &self.crds)
                    .or_else(|| {
                        crate::commands::resolve_command_with_crds(
                            format!(":{}", kind).as_str(),
                            &self.crds,
                        )
                    });

                if let Some(target) = target_cmd {
                    self.execute_view_target(target).await;
                } else {
                    return Err(format!("Unknown resource kind '{}'", kind));
                }

                // If table view, select or filter for the resource name
                if let ActiveView::Table(table) = &mut self.active_view {
                    if let Some(idx) = table.raw_items.iter().position(|item| {
                        item.get("name").and_then(|v| v.as_str()) == Some(name.as_str())
                            || item
                                .get("metadata")
                                .and_then(|m| m.get("name"))
                                .and_then(|v| v.as_str())
                                == Some(name.as_str())
                    }) {
                        table.selected_idx = idx;
                    } else {
                        table.apply_filter(name);
                    }
                }

                self.set_toast(
                    format!("Navigated to {} '{}'", kind, name),
                    Theme::status_ok(),
                );
                Ok(())
            }
        }
    }

    pub async fn switch_view_to_crd(&mut self, mut crd: CrdMeta) {
        self.stop_active_log_stream();
        if crd.printer_columns.is_empty() {
            if let Some(discovered) = self.crds.iter().find(|c| {
                c.crd_name == crd.crd_name || (c.group == crd.group && c.kind == crd.kind)
            }) {
                crd.printer_columns = discovered.printer_columns.clone();
            }
        }
        let kind = ResourceKind::CustomResource(crd.clone());
        let mut table = ResourceTableState::new(kind);
        let ctx = &self.active_context;
        let ns = if crd.namespaced {
            self.active_namespace.clone()
        } else {
            String::new()
        };
        let cached = self
            .resource_cache
            .get(&(ctx.clone(), ns.clone(), crd.crd_name.clone()))
            .or_else(|| {
                self.resource_cache
                    .get(&(ctx.clone(), ns.clone(), crd.kind.clone()))
            })
            .or_else(|| {
                self.resource_cache
                    .get(&(ctx.clone(), ns.clone(), crd.plural.clone()))
            });
        if let Some(cached) = cached {
            table.set_items(cached.clone(), &self.filter_buffer);
            table.is_loading = false;
        } else {
            table.is_loading = true;
        }
        let old_view = std::mem::replace(&mut self.active_view, ActiveView::Table(table));
        self.nav_stack.push(old_view);
        self.filter_buffer.clear();
        self.fetch_crd_instances(crd.clone());
        self.restart_active_watch().await;
    }

    pub fn fetch_crd_instances(&self, crd: CrdMeta) {
        let ctx = self.active_context.clone();
        let ns = self.active_namespace.clone();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();

        let crd_identifier = if crd.crd_name.is_empty() {
            crd.kind.clone()
        } else {
            crd.crd_name.clone()
        };

        tokio::spawn(async move {
            // The reply names the cluster and namespace it was read from, so
            // a list that lands after `:mux` moved focus reaches its own pane.
            let reply = |result| AppEvent::CrdInstancesResult {
                context: ctx.clone(),
                namespace: ns.clone(),
                crd: crd_identifier.clone(),
                result,
            };
            let client = match cache.get(&ctx).await {
                Ok(c) => c,
                Err(e) => {
                    let _ = event_tx.send(reply(Err(e.to_string())));
                    return;
                }
            };

            let api_version = if crd.group.is_empty() {
                crd.version.clone()
            } else {
                format!("{}/{}", crd.group, crd.version)
            };
            let ar = kube::core::ApiResource {
                group: crd.group.clone(),
                version: crd.version.clone(),
                api_version,
                kind: crd.kind.clone(),
                plural: crd.plural.clone(),
            };

            let api: kube::Api<kube::core::DynamicObject> =
                if crd.namespaced && !ns.is_empty() && ns != "all" {
                    kube::Api::namespaced_with(client, &ns, &ar)
                } else {
                    kube::Api::all_with(client, &ar)
                };

            match api.list(&kube::api::ListParams::default()).await {
                Ok(list) => {
                    let items: Vec<serde_json::Value> = list
                        .items
                        .into_iter()
                        .map(|item| crd_row_value(item, &ar.api_version, &crd.kind))
                        .collect();

                    let _ =
                        event_tx.send(reply(Ok(serde_json::to_string(&items).unwrap_or_default())));
                }
                Err(e) => {
                    let _ = event_tx.send(reply(Err(e.to_string())));
                }
            }
        });
    }

    pub async fn switch_view_to_kind(&mut self, kind: ResourceKind) {
        self.stop_active_log_stream();
        let new_view = match kind {
            ResourceKind::PortForwards => ActiveView::PortForwards(PortForwardViewState::new()),
            ResourceKind::HelmReleases => {
                self.refresh_helm_releases();
                ActiveView::Helm(HelmViewState::new())
            }
            ResourceKind::ArgoApplications => {
                let mut argo = argo_view::ArgoViewState::new();
                if let Some(snap) = self.argo_snapshots.get(&self.active_context) {
                    if snap.complete {
                        argo.set_applications(
                            snap.result.filtered_apps.clone(),
                            snap.result.all_apps.clone(),
                            snap.result.is_remote_hub,
                            snap.hub.clone(),
                        );
                        argo.fetched_at = snap.fetched_at.map(|ts| ts.as_second() as u64);
                    }
                } else if let Some(hub) = self.tui_config.resolved_argo_hub_context() {
                    if let Some(hub_snap) = self.argo_snapshots.get(&hub) {
                        if hub_snap.complete {
                            let filtered = srelens_kube::argo::filter_hub_apps_for_spoke_context(
                                &hub_snap.result.all_apps,
                                &self.active_context,
                                Some(&hub),
                            );
                            let now_ts = hub_snap.fetched_at.map(|ts| ts.as_second() as u64);
                            argo.set_applications(
                                filtered,
                                hub_snap.result.all_apps.clone(),
                                true,
                                Some(hub),
                            );
                            argo.fetched_at = now_ts;
                        }
                    }
                }
                let is_fresh = self
                    .argo_snapshots
                    .get(&self.active_context)
                    .is_some_and(|s| {
                        s.complete
                            && s.attempted_at
                                .is_some_and(|t| t.elapsed() < srelens_kube::argo::ARGO_FRESH_FOR)
                    });
                if !is_fresh {
                    self.load_argo_disk_snapshot_async(&self.active_context);
                    self.refresh_argo_applications();
                }
                ActiveView::Argo(argo)
            }
            ResourceKind::Overview => {
                let mut initial_data = self.cluster_overview_data.clone().unwrap_or_default();
                initial_data.context_name = self.active_context.clone();
                initial_data.cluster_name = self.cluster_name.clone();
                initial_data.server_url = self.server_url.clone();
                initial_data.k8s_version = self.cluster_version.clone();
                initial_data.is_reachable = self.is_connected;
                if initial_data.node_count == 0 {
                    initial_data.node_count = self.node_count;
                }
                if initial_data.total_pods == 0 {
                    initial_data.total_pods = self.pod_count;
                }
                self.refresh_cluster_overview();
                ActiveView::Overview(OverviewViewState::with_data(initial_data))
            }
            ResourceKind::Toolbox => ActiveView::Toolbox(ToolboxViewState::new()),
            ResourceKind::Assistant => ActiveView::Assistant,
            ResourceKind::Settings => ActiveView::Settings(SettingsViewState::with_settings(
                self.ai_settings.clone(),
                &self.agent_search,
            )),
            ResourceKind::TuiConfig => {
                let mut cfg = TuiConfigViewState::new();
                cfg.available_contexts = self.contexts.iter().map(|c| c.name.clone()).collect();
                ActiveView::TuiConfig(cfg)
            }
            ResourceKind::Topology => {
                let namespaces = if self.active_namespace.is_empty() {
                    vec![]
                } else {
                    vec![self.active_namespace.clone()]
                };
                let topo_state = topology_view::TopologyViewState::new(namespaces.clone());
                let ctx = self.active_context.clone();
                let cache = self.client_cache.clone();
                let event_tx = self.event_tx.clone();
                let ns_list = namespaces.clone();

                tokio::spawn(async move {
                    let input = srelens_kube::topology::TopologyGraphIn {
                        context: ctx.clone(),
                        namespaces: ns_list.clone(),
                        prometheus: vec![],
                    };
                    let res =
                        match srelens_kube::topology::build_topology(cache, input, false).await {
                            Ok(graph) => Ok(graph),
                            Err(e) => Err(format!("Failed to build topology: {}", e)),
                        };
                    let _ = event_tx.send(crate::event::AppEvent::TopologyResult {
                        context: ctx,
                        namespaces: ns_list,
                        result: res,
                    });
                });

                ActiveView::Topology(topo_state)
            }
            ResourceKind::Cost => {
                let mut state = cost_view::CostViewState::new(&self.active_context);
                state.request = self.spawn_cost_fetch(self.active_context.clone());
                if let Some((install, since)) = self.kubecost_installs.get(&self.active_context) {
                    state.install = install.clone();
                    state.install_since = *since;
                }
                ActiveView::Cost(state)
            }
            ResourceKind::GpuInfo => {
                let gpu_state = gpu_view::GpuViewState::new();
                let ctx = self.active_context.clone();
                let cache = self.client_cache.clone();
                let event_tx = self.event_tx.clone();

                tokio::spawn(async move {
                    let res = match cache.get(&ctx).await {
                        Ok(client) => srelens_kube::gpu_info::fetch_gpu_info(client).await,
                        Err(e) => Err(format!("Failed to connect to cluster: {}", e)),
                    };
                    let _ = event_tx.send(crate::event::AppEvent::GpuInfoResult {
                        context: ctx,
                        result: res,
                    });
                });

                ActiveView::GpuInfo(gpu_state)
            }
            ResourceKind::BgpPeers => {
                let bgp_state = bgp_view::BgpViewState::new();
                let ctx = self.active_context.clone();
                let cache = self.client_cache.clone();
                let event_tx = self.event_tx.clone();

                tokio::spawn(async move {
                    let res = match cache.get(&ctx).await {
                        Ok(client) => srelens_kube::bgp::fetch_bgp_summary(&client).await,
                        Err(e) => Err(format!("Failed to connect to cluster: {}", e)),
                    };
                    let _ = event_tx.send(crate::event::AppEvent::BgpResult {
                        context: ctx,
                        result: res,
                    });
                });

                ActiveView::Bgp(bgp_state)
            }
            ResourceKind::TopPods => {
                self.refresh_pod_metrics();
                self.refresh_node_metrics();
                let mut top_state = top_view::TopViewState::new(top_view::TopTab::Pods);
                let (pods, nodes) = self.build_top_rows();
                top_state.set_data(pods, nodes);
                ActiveView::Top(top_state)
            }
            ResourceKind::TopNodes => {
                self.refresh_pod_metrics();
                self.refresh_node_metrics();
                let mut top_state = top_view::TopViewState::new(top_view::TopTab::Nodes);
                let (pods, nodes) = self.build_top_rows();
                top_state.set_data(pods, nodes);
                ActiveView::Top(top_state)
            }
            ResourceKind::Changed => {
                let mut changed_state = changed_view::ChangedViewState::new();
                changed_state.show_guide_banner = self.tui_config.show_changed_guide;
                let window = changed_state.current_window();
                let opts = srelens_kube::changed::TriageOptions {
                    include_failing: changed_state.include_failing,
                    include_scaled: changed_state.include_scaled,
                    log_snippets: false,
                };
                let ctx = self.active_context.clone();
                let ns = if self.active_namespace.is_empty() {
                    None
                } else {
                    Some(self.active_namespace.clone())
                };
                let cache = self.client_cache.clone();
                let event_tx = self.event_tx.clone();
                self.ensure_argo_snapshot();
                let argo = self.changed_argo_source();
                self.changed_refreshing = true;

                tokio::spawn(async move {
                    let res = srelens_kube::changed::fetch_changed_triage(
                        &cache,
                        &ctx,
                        ns.as_deref(),
                        window,
                        opts,
                        argo,
                    )
                    .await;
                    let _ = event_tx.send(crate::event::AppEvent::ChangedTriageResult {
                        context: ctx,
                        namespace: ns,
                        result: res,
                    });
                });

                ActiveView::Changed(changed_state)
            }
            _ => {
                let mut table = ResourceTableState::new(kind.clone());
                if kind == ResourceKind::CustomResourceDefinitions {
                    let items = self.crds_to_table_items();
                    table.set_items(items, &self.filter_buffer);
                    table.is_loading = false;
                } else if let Some(watch_kind) = table.kind.watch_kind() {
                    let ctx = &self.active_context;
                    let ns = &self.active_namespace;
                    if let Some(cached) =
                        self.resource_cache
                            .get(&(ctx.clone(), ns.clone(), watch_kind.to_string()))
                    {
                        table.set_items(cached.clone(), &self.filter_buffer);
                        table.is_loading = false;
                    }
                }
                ActiveView::Table(table)
            }
        };

        let old_view = std::mem::replace(&mut self.active_view, new_view);
        self.nav_stack.push(old_view);
        self.filter_buffer.clear();
        self.restart_active_watch().await;
        if matches!(self.active_view, ActiveView::PortForwards(_)) {
            self.sync_port_forwards();
        }
    }

    pub async fn get_pod_containers(&self, pod_name: &str, namespace: Option<&str>) -> Vec<String> {
        let target_ns = namespace.or_else(|| {
            if self.active_namespace.is_empty() {
                None
            } else {
                Some(self.active_namespace.as_str())
            }
        });
        let query_ns = target_ns.unwrap_or("default");

        // 1. Check if full pod JSON is cached in resource_cache
        for ((_, ns, kind), items) in &self.resource_cache {
            if kind == "Pods" && (ns == query_ns || ns.is_empty()) {
                for item in items {
                    let name_match = item.get("name").and_then(|v| v.as_str()) == Some(pod_name)
                        || item.pointer("/metadata/name").and_then(|v| v.as_str())
                            == Some(pod_name);
                    if name_match {
                        let mut containers = Vec::new();
                        if let Some(conts) =
                            item.pointer("/spec/containers").and_then(|v| v.as_array())
                        {
                            for c in conts {
                                if let Some(n) = c.get("name").and_then(|v| v.as_str()) {
                                    containers.push(n.to_string());
                                }
                            }
                        }
                        if let Some(inits) = item
                            .pointer("/spec/initContainers")
                            .and_then(|v| v.as_array())
                        {
                            for c in inits {
                                if let Some(n) = c.get("name").and_then(|v| v.as_str()) {
                                    containers.push(n.to_string());
                                }
                            }
                        }
                        if let Some(ephems) = item
                            .pointer("/spec/ephemeralContainers")
                            .and_then(|v| v.as_array())
                        {
                            for c in ephems {
                                if let Some(n) = c.get("name").and_then(|v| v.as_str()) {
                                    containers.push(n.to_string());
                                }
                            }
                        }
                        if !containers.is_empty() {
                            return containers;
                        }
                    }
                }
            }
        }

        // 2. Query Kubernetes API
        let ctx = self.active_context.clone();
        let cache = self.client_cache.clone();

        if let Ok(client) = cache.get(&ctx).await {
            let api: kube::Api<k8s_openapi::api::core::v1::Pod> =
                kube::Api::namespaced(client, query_ns);
            if let Ok(pod) = api.get(pod_name).await {
                if let Some(spec) = pod.spec {
                    let mut containers: Vec<String> =
                        spec.containers.into_iter().map(|c| c.name).collect();
                    if let Some(inits) = spec.init_containers {
                        containers.extend(inits.into_iter().map(|c| c.name));
                    }
                    if let Some(ephems) = spec.ephemeral_containers {
                        containers.extend(ephems.into_iter().map(|c| c.name));
                    }
                    return containers;
                }
            }
        }
        Vec::new()
    }

    pub async fn prompt_pod_logs(&mut self, pod_name: String, namespace: Option<String>) {
        let containers = self
            .get_pod_containers(&pod_name, namespace.as_deref())
            .await;
        if containers.len() > 1 {
            self.modal = Some(Modal::ContainerPicker {
                pod_name,
                namespace,
                containers,
                selected_idx: 0,
                action: ContainerAction::Logs,
            });
        } else {
            self.open_logs_view(pod_name, namespace, containers.into_iter().next())
                .await;
        }
    }

    pub async fn prompt_pod_shell(&mut self, pod_name: String, namespace: Option<String>) {
        let containers = self
            .get_pod_containers(&pod_name, namespace.as_deref())
            .await;
        if containers.len() > 1 {
            self.modal = Some(Modal::ContainerPicker {
                pod_name,
                namespace,
                containers,
                selected_idx: 0,
                action: ContainerAction::Shell,
            });
        } else {
            self.requires_terminal_suspend = Some(SuspendAction::PodShell {
                pod: pod_name,
                namespace,
                container: containers.into_iter().next(),
            });
        }
    }

    pub fn stop_active_log_stream(&mut self) {
        if let Some(prev_ch) = self.active_log_channel.take() {
            self.logs_manager.stop(&prev_ch);
        }
    }

    pub async fn open_logs_view(
        &mut self,
        pod_name: String,
        namespace: Option<String>,
        container: Option<String>,
    ) {
        self.stop_active_log_stream();

        let channel = format!("logs:{}:{}", pod_name, uuid::Uuid::new_v4());
        self.active_log_channel = Some(channel.clone());

        let target_ns = namespace
            .or_else(|| {
                if self.active_namespace.is_empty() {
                    None
                } else {
                    Some(self.active_namespace.clone())
                }
            })
            .unwrap_or_else(|| "default".to_string());

        let mut logs_state = LogsViewState::new(
            pod_name.clone(),
            target_ns.clone(),
            container.clone(),
            channel.clone(),
        );
        logs_state.push_line(format!(
            "Streaming logs for pod {}/{} (container: {})...",
            target_ns,
            pod_name,
            container.as_deref().unwrap_or("default")
        ));

        let sink = TuiSink::arc(self.event_tx.clone());
        let ctx = self.active_context.clone();
        let target = srelens_streams::logs::LogTarget {
            pod: pod_name.clone(),
            container: container.clone(),
            label: container.clone().unwrap_or_default(),
        };

        let _ = self
            .logs_manager
            .start(
                sink,
                ctx,
                target_ns,
                vec![target],
                channel,
                Some(logs_state.timestamps),
                None,
                Some(200),
                None,
            )
            .await;

        let old_view = std::mem::replace(&mut self.active_view, ActiveView::Logs(logs_state));
        self.nav_stack.push(old_view);
    }

    pub async fn open_multi_pod_logs_view(
        &mut self,
        target_name: String,
        namespace: Option<String>,
        pod_names: Vec<String>,
    ) {
        self.stop_active_log_stream();

        let channel = format!("logs:multi:{}:{}", target_name, uuid::Uuid::new_v4());
        self.active_log_channel = Some(channel.clone());

        let target_ns = namespace
            .or_else(|| {
                if self.active_namespace.is_empty() {
                    None
                } else {
                    Some(self.active_namespace.clone())
                }
            })
            .unwrap_or_else(|| "default".to_string());

        let mut logs_state = LogsViewState::new_multi_pod(
            target_name.clone(),
            target_ns.clone(),
            pod_names.clone(),
            channel.clone(),
        );
        logs_state.push_line(format!(
            "Streaming logs for {} ({} pods in {})...",
            target_name,
            pod_names.len(),
            target_ns
        ));

        let sink = TuiSink::arc(self.event_tx.clone());
        let ctx = self.active_context.clone();
        let targets = pod_names
            .iter()
            .map(|p| srelens_streams::logs::LogTarget {
                pod: p.clone(),
                container: None,
                label: p.clone(),
            })
            .collect();

        let _ = self
            .logs_manager
            .start(
                sink,
                ctx,
                target_ns,
                targets,
                channel,
                Some(logs_state.timestamps),
                None,
                Some(200),
                None,
            )
            .await;

        let old_view = std::mem::replace(&mut self.active_view, ActiveView::Logs(logs_state));
        self.nav_stack.push(old_view);
    }

    pub async fn get_workload_pods(
        &self,
        workload_kind: &str,
        workload_name: &str,
        namespace: &str,
    ) -> Vec<String> {
        let mut matching_pods = Vec::new();

        // 1. Check in-memory resource_cache
        for ((ctx, ns, kind), items) in &self.resource_cache {
            if ctx != &self.active_context {
                continue;
            }
            if kind.eq_ignore_ascii_case("pods") && (ns == namespace || ns.is_empty()) {
                for item in items {
                    let pod_name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .or_else(|| item.pointer("/metadata/name").and_then(|v| v.as_str()));
                    if let Some(pname) = pod_name {
                        let owner_match = item
                            .pointer("/metadata/ownerReferences")
                            .and_then(|v| v.as_array())
                            .map(|owners| {
                                owners.iter().any(|o| {
                                    let oname =
                                        o.get("name").and_then(|v| v.as_str()).unwrap_or("");
                                    let okind =
                                        o.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                                    if okind.eq_ignore_ascii_case(workload_kind)
                                        && oname == workload_name
                                    {
                                        return true;
                                    }
                                    if workload_kind.eq_ignore_ascii_case("Deployment")
                                        && okind.eq_ignore_ascii_case("ReplicaSet")
                                        && oname.starts_with(workload_name)
                                    {
                                        return true;
                                    }
                                    false
                                })
                            })
                            .unwrap_or(false);

                        let prefix_match = pname.starts_with(workload_name);
                        if owner_match || prefix_match {
                            if !matching_pods.contains(&pname.to_string()) {
                                matching_pods.push(pname.to_string());
                            }
                        }
                    }
                }
            }
        }

        if !matching_pods.is_empty() {
            return matching_pods;
        }

        // 2. Query Kubernetes API
        let ctx = self.active_context.clone();
        if let Ok(client) = self.client_cache.get(&ctx).await {
            let api: kube::Api<k8s_openapi::api::core::v1::Pod> =
                kube::Api::namespaced(client, namespace);
            if let Ok(pod_list) = api.list(&kube::api::ListParams::default()).await {
                for pod in pod_list {
                    let pname = pod.metadata.name.unwrap_or_default();
                    let owner_match = pod
                        .metadata
                        .owner_references
                        .as_deref()
                        .unwrap_or(&[])
                        .iter()
                        .any(|o| {
                            if o.kind.eq_ignore_ascii_case(workload_kind) && o.name == workload_name
                            {
                                return true;
                            }
                            if workload_kind.eq_ignore_ascii_case("Deployment")
                                && o.kind.eq_ignore_ascii_case("ReplicaSet")
                                && o.name.starts_with(workload_name)
                            {
                                return true;
                            }
                            false
                        });
                    if owner_match || pname.starts_with(workload_name) {
                        if !matching_pods.contains(&pname) {
                            matching_pods.push(pname);
                        }
                    }
                }
            }
        }

        matching_pods
    }

    fn find_cached_node_allocatable_for(
        resource_cache: &std::collections::HashMap<
            (String, String, String),
            Vec<serde_json::Value>,
        >,
        target_ctx: &str,
        node_name: &str,
    ) -> (i64, i64) {
        for ((ctx, _, kind), items) in resource_cache {
            if ctx == target_ctx && kind.eq_ignore_ascii_case("nodes") {
                for item in items {
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .or_else(|| item.pointer("/metadata/name").and_then(|v| v.as_str()))
                        .unwrap_or("");
                    if name == node_name {
                        let alloc_cpu = item
                            .get("allocatableCpuMillicores")
                            .and_then(|v| v.as_i64())
                            .or_else(|| {
                                item.pointer("/status/allocatable/cpu")
                                    .and_then(|v| v.as_str())
                                    .map(srelens_kube::metrics::cpu_millicores)
                            })
                            .unwrap_or(0);
                        let alloc_mem = item
                            .get("allocatableMemoryMiB")
                            .and_then(|v| v.as_i64())
                            .or_else(|| {
                                item.pointer("/status/allocatable/memory")
                                    .and_then(|v| v.as_str())
                                    .map(srelens_kube::metrics::mem_mib)
                            })
                            .unwrap_or(0);
                        return (alloc_cpu, alloc_mem);
                    }
                }
            }
        }
        (0, 0)
    }

    fn find_cached_node_allocatable(&self, node_name: &str) -> (i64, i64) {
        Self::find_cached_node_allocatable_for(
            &self.resource_cache,
            &self.active_context,
            node_name,
        )
    }

    pub fn build_top_rows_for(
        resource_cache: &std::collections::HashMap<
            (String, String, String),
            Vec<serde_json::Value>,
        >,
        target_ctx: &str,
        active_namespace: &str,
        pod_metrics_history: &std::collections::HashMap<
            String,
            std::collections::VecDeque<srelens_kube::metrics::MetricSample>,
        >,
        node_metrics_history: &std::collections::HashMap<
            String,
            std::collections::VecDeque<srelens_kube::metrics::MetricSample>,
        >,
    ) -> (
        Vec<crate::views::top_view::TopPodRow>,
        Vec<crate::views::top_view::TopNodeRow>,
    ) {
        let mut pod_rows = Vec::new();

        for ((ctx, ns, kind), items) in resource_cache {
            if ctx != target_ctx {
                continue;
            }
            if kind.eq_ignore_ascii_case("pods") {
                for item in items {
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .or_else(|| item.pointer("/metadata/name").and_then(|v| v.as_str()))
                        .unwrap_or("")
                        .to_string();
                    if name.is_empty() {
                        continue;
                    }
                    let namespace = item
                        .get("namespace")
                        .and_then(|v| v.as_str())
                        .or_else(|| item.pointer("/metadata/namespace").and_then(|v| v.as_str()))
                        .unwrap_or(ns)
                        .to_string();

                    if !active_namespace.is_empty() && namespace != active_namespace {
                        continue;
                    }
                    if pod_rows
                        .iter()
                        .any(|r: &crate::views::top_view::TopPodRow| {
                            r.name == name && r.namespace == namespace
                        })
                    {
                        continue;
                    }

                    let (req_cpu, lim_cpu, req_mem, lim_mem) =
                        crate::views::top_view::TopViewState::extract_pod_resources(item);

                    let (cur_cpu, cur_mem) = pod_metrics_history
                        .get(&name)
                        .and_then(|h| h.back())
                        .map(|s| (s.cpu_millicores as i64, s.memory_mib as i64))
                        .unwrap_or((0, 0));

                    pod_rows.push(crate::views::top_view::TopPodRow {
                        namespace,
                        name,
                        cpu_millicores: cur_cpu,
                        cpu_req_millicores: req_cpu,
                        cpu_lim_millicores: lim_cpu,
                        mem_mib: cur_mem,
                        mem_req_mib: req_mem,
                        mem_lim_mib: lim_mem,
                    });
                }
            }
        }

        for (pname, history) in pod_metrics_history {
            if !pod_rows.iter().any(|r| &r.name == pname) {
                if let Some(latest) = history.back() {
                    pod_rows.push(crate::views::top_view::TopPodRow {
                        namespace: active_namespace.to_string(),
                        name: pname.clone(),
                        cpu_millicores: latest.cpu_millicores as i64,
                        cpu_req_millicores: 0,
                        cpu_lim_millicores: 0,
                        mem_mib: latest.memory_mib as i64,
                        mem_req_mib: 0,
                        mem_lim_mib: 0,
                    });
                }
            }
        }

        let mut node_rows = Vec::new();
        for ((ctx, _, kind), items) in resource_cache {
            if ctx != target_ctx {
                continue;
            }
            if kind.eq_ignore_ascii_case("nodes") {
                for item in items {
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .or_else(|| item.pointer("/metadata/name").and_then(|v| v.as_str()))
                        .unwrap_or("")
                        .to_string();
                    if name.is_empty() {
                        continue;
                    }
                    if node_rows
                        .iter()
                        .any(|r: &crate::views::top_view::TopNodeRow| r.name == name)
                    {
                        continue;
                    }
                    let status = item
                        .get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Ready")
                        .to_string();

                    let alloc_cpu = item
                        .get("allocatableCpuMillicores")
                        .and_then(|v| v.as_i64())
                        .or_else(|| {
                            item.pointer("/status/allocatable/cpu")
                                .and_then(|v| v.as_str())
                                .map(srelens_kube::metrics::cpu_millicores)
                        })
                        .unwrap_or(0);

                    let alloc_mem = item
                        .get("allocatableMemoryMiB")
                        .and_then(|v| v.as_i64())
                        .or_else(|| {
                            item.pointer("/status/allocatable/memory")
                                .and_then(|v| v.as_str())
                                .map(srelens_kube::metrics::mem_mib)
                        })
                        .unwrap_or(0);

                    let (cur_cpu, cur_mem) = node_metrics_history
                        .get(&name)
                        .and_then(|h| h.back())
                        .map(|s| (s.cpu_millicores as i64, s.memory_mib as i64))
                        .unwrap_or((0, 0));

                    node_rows.push(crate::views::top_view::TopNodeRow {
                        name,
                        status,
                        cpu_millicores: cur_cpu,
                        cpu_alloc_millicores: alloc_cpu,
                        mem_mib: cur_mem,
                        mem_alloc_mib: alloc_mem,
                    });
                }
            }
        }

        for (nname, history) in node_metrics_history {
            if !node_rows.iter().any(|r| &r.name == nname) {
                if let Some(latest) = history.back() {
                    let (alloc_cpu, alloc_mem) =
                        Self::find_cached_node_allocatable_for(resource_cache, target_ctx, nname);
                    node_rows.push(crate::views::top_view::TopNodeRow {
                        name: nname.clone(),
                        status: "Ready".to_string(),
                        cpu_millicores: latest.cpu_millicores as i64,
                        cpu_alloc_millicores: alloc_cpu,
                        mem_mib: latest.memory_mib as i64,
                        mem_alloc_mib: alloc_mem,
                    });
                }
            }
        }

        (pod_rows, node_rows)
    }

    pub fn build_top_rows(
        &self,
    ) -> (
        Vec<crate::views::top_view::TopPodRow>,
        Vec<crate::views::top_view::TopNodeRow>,
    ) {
        Self::build_top_rows_for(
            &self.resource_cache,
            &self.active_context,
            &self.active_namespace,
            &self.pod_metrics_history,
            &self.node_metrics_history,
        )
    }

    pub fn refresh_top_view_data(&mut self) {
        if matches!(self.active_view, ActiveView::Top(_)) {
            let (pods, nodes) = self.build_top_rows();
            if let ActiveView::Top(ref mut top) = self.active_view {
                top.set_data(pods, nodes);
            }
        }
    }

    /// `api_resource_for_api_version` guesses the plural from the kind
    /// ("Prometheus" -> ?). When discovery knows this CRD, use its real
    /// plural: the name-only path always did, and pinning must not regress
    /// a CRD whose plural is not the regular one.
    fn with_discovered_plural(&self, mut ar: kube::core::ApiResource) -> kube::core::ApiResource {
        if let Some(crd) = self
            .crds
            .iter()
            .find(|c| c.group == ar.group && c.kind.eq_ignore_ascii_case(&ar.kind))
        {
            ar.plural = crd.plural.clone();
        }
        ar
    }

    pub async fn open_yaml_view(&mut self, name: String, kind: String, namespace: Option<String>) {
        self.open_yaml_view_in_group(name, kind, namespace, None)
            .await;
    }

    /// As `open_yaml_view`, for a caller that already knows which CRD the row
    /// came from. A kind name is not an identity — MetalLB and Calico both
    /// ship a `BGPPeer` — so when `api_version` is given it decides the group,
    /// the version and the scope, rather than the name-only table picking one.
    pub async fn open_yaml_view_in_group(
        &mut self,
        name: String,
        kind: String,
        namespace: Option<String>,
        api_version: Option<String>,
    ) {
        let ctx = self.active_context.clone();
        let cache = self.client_cache.clone();
        let k = kind.clone();
        let n = name.clone();
        let kubeconfig_paths = self.kubeconfig_paths.clone();
        let pinned = api_version
            .as_deref()
            .and_then(|v| srelens_kube::manifest::api_resource_for_api_version(v, &k))
            .map(|ar| self.with_discovered_plural(ar));
        let crd_opt = if pinned.is_some() {
            None
        } else {
            self.crds
                .iter()
                .find(|c| c.kind.eq_ignore_ascii_case(&k) || c.plural.eq_ignore_ascii_case(&k))
                .cloned()
        };

        // A pinned CRD carries its own scope: the row knows whether its object
        // lives in a namespace.
        let is_cluster_scoped = if pinned.is_some() {
            !namespace.as_deref().is_some_and(|ns| !ns.is_empty())
        } else if namespace.is_some() {
            match srelens_kube::manifest::gvk_for(&k) {
                Some((gvk, false))
                    if gvk.group.is_empty()
                        || gvk.group == "rbac.authorization.k8s.io"
                        || gvk.group == "storage.k8s.io"
                        || gvk.group == "apiextensions.k8s.io"
                        || gvk.group == "admissionregistration.k8s.io"
                        || gvk.group == "scheduling.k8s.io"
                        || gvk.group == "node.k8s.io" =>
                {
                    true
                }
                _ => false,
            }
        } else {
            match srelens_kube::manifest::gvk_for(&k) {
                Some((_, namespaced)) => !namespaced,
                None => {
                    if let Some(ref crd) = crd_opt {
                        !crd.namespaced
                    } else {
                        true
                    }
                }
            }
        };
        let ns = if is_cluster_scoped {
            None
        } else {
            namespace.clone()
        };
        let ns_task = ns.clone();

        // kubectl resolves a bare kind by name too, so the fallback command
        // names the group as well: `bgppeers.metallb.io`.
        let kubectl_kind = match pinned {
            Some(ref ar) if !ar.group.is_empty() => format!("{}.{}", ar.plural, ar.group),
            _ => k.clone(),
        };
        let pinned_api_version = pinned.as_ref().map(|ar| ar.api_version.clone());

        let fetched = tokio::task::spawn(async move {
            let ns = ns_task;
            // Why each attempt failed, so a failure can say what happened
            // instead of "unable to fetch" (AGENTS.md: say what you know).
            let mut failures: Vec<String> = Vec::new();
            let client_res = cache.get(&ctx).await;
            if let Err(ref e) = client_res {
                failures.push(format!("connect to '{ctx}': {e}"));
            }
            if let Ok(client) = client_res {
                if let Some(ar) = pinned.clone() {
                    let api: kube::Api<kube::core::DynamicObject> = match ns.as_deref() {
                        Some(ns) if !ns.is_empty() => {
                            kube::Api::namespaced_with(client.clone(), ns, &ar)
                        }
                        _ => kube::Api::all_with(client.clone(), &ar),
                    };
                    match srelens_kube::manifest::get_in_server_order(api, &n).await {
                        Ok(obj) => {
                            if let Ok(y) = srelens_capability::yaml::to_string(
                                &srelens_kube::manifest::readable_manifest(obj),
                            ) {
                                return Ok(y);
                            }
                        }
                        Err(e) => failures.push(format!("apiserver ({}): {e}", ar.api_version)),
                    }
                }

                if let Some(crd) = crd_opt {
                    let api_version = if crd.group.is_empty() {
                        crd.version.clone()
                    } else {
                        format!("{}/{}", crd.group, crd.version)
                    };
                    let ar = kube::core::ApiResource {
                        group: crd.group,
                        version: crd.version,
                        api_version,
                        kind: crd.kind,
                        plural: crd.plural,
                    };
                    let api: kube::Api<kube::core::DynamicObject> = if crd.namespaced {
                        kube::Api::namespaced_with(
                            client.clone(),
                            ns.as_deref().unwrap_or("default"),
                            &ar,
                        )
                    } else {
                        kube::Api::all_with(client.clone(), &ar)
                    };
                    match srelens_kube::manifest::get_in_server_order(api, &n).await {
                        Ok(obj) => {
                            if let Ok(y) = srelens_capability::yaml::to_string(
                                &srelens_kube::manifest::readable_manifest(obj),
                            ) {
                                return Ok(y);
                            }
                        }
                        Err(e) => failures.push(format!("apiserver ({}): {e}", ar.api_version)),
                    }
                }

                // Only when the caller did not pin a CRD: resolving this kind
                // by name is what would reach the wrong group.
                if let Some((gvk, namespaced)) =
                    srelens_kube::manifest::gvk_for(&k).filter(|_| pinned.is_none())
                {
                    let ar = kube::core::ApiResource::from_gvk(&gvk);
                    let api: kube::Api<kube::core::DynamicObject> = if namespaced {
                        kube::Api::namespaced_with(
                            client.clone(),
                            ns.as_deref().unwrap_or("default"),
                            &ar,
                        )
                    } else {
                        kube::Api::all_with(client.clone(), &ar)
                    };
                    match srelens_kube::manifest::get_in_server_order(api, &n).await {
                        Ok(obj) => {
                            if let Ok(y) = srelens_capability::yaml::to_string(
                                &srelens_kube::manifest::readable_manifest(obj),
                            ) {
                                return Ok(y);
                            }
                        }
                        Err(e) => failures.push(format!("apiserver ({}): {e}", ar.api_version)),
                    }
                }

                if k.starts_with("CiliumBGP")
                    || k.starts_with("ciliumbgp")
                    || k.starts_with("CiliumLoadBalancer")
                {
                    let k_lower = k.to_lowercase();
                    let plural = if k_lower.ends_with('y') {
                        format!("{}ies", &k_lower[..k_lower.len() - 1])
                    } else if k_lower.ends_with('s') {
                        k_lower.clone()
                    } else {
                        format!("{}s", k_lower)
                    };
                    for v in ["v2", "v2alpha1"] {
                        let ar = kube::core::ApiResource {
                            group: "cilium.io".to_string(),
                            version: v.to_string(),
                            api_version: format!("cilium.io/{}", v),
                            kind: k.clone(),
                            plural: plural.clone(),
                        };
                        let api: kube::Api<kube::core::DynamicObject> =
                            kube::Api::all_with(client.clone(), &ar);
                        if let Ok(obj) = srelens_kube::manifest::get_in_server_order(api, &n).await
                        {
                            if let Ok(y) = srelens_capability::yaml::to_string(
                                &srelens_kube::manifest::readable_manifest(obj),
                            ) {
                                return Ok(y);
                            }
                        }
                    }
                }

                if k.eq_ignore_ascii_case("application") || k.eq_ignore_ascii_case("applications") {
                    let ar = srelens_kube::argo::argo_application_resource();
                    let api: kube::Api<kube::core::DynamicObject> = kube::Api::namespaced_with(
                        client.clone(),
                        ns.as_deref().unwrap_or("argocd"),
                        &ar,
                    );
                    if let Ok(obj) = srelens_kube::manifest::get_in_server_order(api, &n).await {
                        if let Ok(y) =
                            srelens_capability::yaml::to_string(&srelens_kube::manifest::readable_manifest(obj))
                        {
                            return Ok(y);
                        }
                    }
                }
            }

            // Fallback: try kubectl get <kind> <name> -o yaml
            let mut cmd = tokio::process::Command::new("kubectl");
            cmd.arg("get");
            cmd.arg(&kubectl_kind);
            cmd.arg(&n);
            if let Some(ref ns_val) = ns {
                if !ns_val.is_empty() {
                    cmd.arg("-n").arg(ns_val);
                }
            }
            if !ctx.is_empty() {
                cmd.arg("--context").arg(&ctx);
            }
            cmd.arg("-o").arg("yaml");

            if !kubeconfig_paths.is_empty() {
                let joined = kubeconfig_paths
                    .iter()
                    .map(|p| p.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(":");
                cmd.env("KUBECONFIG", joined);
            }

            match cmd.output().await {
                Ok(output) if output.status.success() => {
                    let text = String::from_utf8_lossy(&output.stdout).to_string();
                    if !text.trim().is_empty() {
                        return Ok(text);
                    }
                    failures.push("kubectl: returned an empty manifest".to_string());
                }
                Ok(output) => failures.push(format!(
                    "kubectl: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
                Err(e) => failures.push(format!("kubectl: could not run: {e}")),
            }

            let scope_ns = if is_cluster_scoped {
                None
            } else {
                ns.as_deref()
            };
            Err(manifest_fetch_error(&k, &n, scope_ns, &failures))
        })
        .await
        .unwrap_or_else(|e| Err(format!("Manifest fetch task failed: {e}")));

        // A failed fetch is shown as what it is, and edit refuses to open on
        // it: an editor on an error comment ended in "No YAML documents
        // found", which named nothing that went wrong.
        let (yaml_text, load_error) = match fetched {
            Ok(text) => (text, None),
            Err(reason) => (
                reason
                    .lines()
                    .map(|l| format!("# {l}\n"))
                    .collect::<String>(),
                Some(reason),
            ),
        };
        let mut yaml_state = YamlViewState::new(name, kind, ns, yaml_text);
        yaml_state.pinned_api_version = pinned_api_version;
        yaml_state.load_error = load_error;
        let old_view = std::mem::replace(&mut self.active_view, ActiveView::Yaml(yaml_state));
        self.nav_stack.push(old_view);
    }

    pub async fn open_describe_view(
        &mut self,
        name: String,
        kind: String,
        namespace: Option<String>,
    ) {
        self.open_describe_view_in_group(name, kind, namespace, None)
            .await;
    }

    /// As `open_describe_view`, for a caller that already knows which CRD the
    /// row came from. See `open_yaml_view_in_group`.
    pub async fn open_describe_view_in_group(
        &mut self,
        name: String,
        kind: String,
        namespace: Option<String>,
        api_version: Option<String>,
    ) {
        let ctx = self.active_context.clone();
        let cache = self.client_cache.clone();
        let k = kind.clone();
        let n = name.clone();
        let kubeconfig_paths = self.kubeconfig_paths.clone();
        let pinned = api_version
            .as_deref()
            .and_then(|v| srelens_kube::manifest::api_resource_for_api_version(v, &k))
            .map(|ar| self.with_discovered_plural(ar));
        let crd_opt = if pinned.is_some() {
            None
        } else {
            self.crds
                .iter()
                .find(|c| c.kind.eq_ignore_ascii_case(&k) || c.plural.eq_ignore_ascii_case(&k))
                .cloned()
        };

        let is_cluster_scoped = if pinned.is_some() {
            !namespace.as_deref().is_some_and(|ns| !ns.is_empty())
        } else if namespace.is_some() {
            match srelens_kube::manifest::gvk_for(&k) {
                Some((gvk, false))
                    if gvk.group.is_empty()
                        || gvk.group == "rbac.authorization.k8s.io"
                        || gvk.group == "storage.k8s.io"
                        || gvk.group == "apiextensions.k8s.io"
                        || gvk.group == "admissionregistration.k8s.io"
                        || gvk.group == "scheduling.k8s.io"
                        || gvk.group == "node.k8s.io" =>
                {
                    true
                }
                _ => false,
            }
        } else {
            match srelens_kube::manifest::gvk_for(&k) {
                Some((_, namespaced)) => !namespaced,
                None => {
                    if let Some(ref crd) = crd_opt {
                        !crd.namespaced
                    } else {
                        true
                    }
                }
            }
        };
        let ns = if is_cluster_scoped {
            None
        } else {
            namespace.clone()
        };
        let ns_task = ns.clone();

        // kubectl resolves a bare kind by name too, so the command names the
        // group as well: `bgppeers.metallb.io`.
        let kubectl_kind = match pinned {
            Some(ref ar) if !ar.group.is_empty() => format!("{}.{}", ar.plural, ar.group),
            _ => k.clone(),
        };
        let pinned_api_version = pinned.as_ref().map(|ar| ar.api_version.clone());

        let desc_text = tokio::task::spawn(async move {
            let ns = ns_task;
            // 1. Try kubectl describe for exact 100% fidelity
            let mut cmd = tokio::process::Command::new("kubectl");
            cmd.arg("describe");
            cmd.arg(&kubectl_kind);
            cmd.arg(&n);
            if let Some(ref ns_val) = ns {
                if !ns_val.is_empty() {
                    cmd.arg("-n").arg(ns_val);
                }
            }
            if !ctx.is_empty() {
                cmd.arg("--context").arg(&ctx);
            }
            if !kubeconfig_paths.is_empty() {
                let joined = kubeconfig_paths
                    .iter()
                    .map(|p| p.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(":");
                cmd.env("KUBECONFIG", joined);
            }

            if let Ok(output) = cmd.output().await {
                if output.status.success() {
                    let text = String::from_utf8_lossy(&output.stdout).to_string();
                    if !text.trim().is_empty() {
                        return text;
                    }
                }
            }

            // 2. Pure Rust native describe fallback
            if let Ok(client) = cache.get(&ctx).await {
                let maybe_ar = if let Some(ar) = pinned.clone() {
                    let namespaced = ns.as_deref().is_some_and(|ns| !ns.is_empty());
                    Some((ar, namespaced))
                } else if let Some(ref crd) = crd_opt {
                    let api_version = if crd.group.is_empty() {
                        crd.version.clone()
                    } else {
                        format!("{}/{}", crd.group, crd.version)
                    };
                    let ar = kube::core::ApiResource {
                        group: crd.group.clone(),
                        version: crd.version.clone(),
                        api_version,
                        kind: crd.kind.clone(),
                        plural: crd.plural.clone(),
                    };
                    Some((ar, crd.namespaced))
                } else if let Some((gvk, namespaced)) = srelens_kube::manifest::gvk_for(&k) {
                    Some((kube::core::ApiResource::from_gvk(&gvk), namespaced))
                } else if k.eq_ignore_ascii_case("application")
                    || k.eq_ignore_ascii_case("applications")
                {
                    Some((srelens_kube::argo::argo_application_resource(), true))
                } else {
                    None
                };

                if let Some((ar, namespaced)) = maybe_ar {
                    let api: kube::Api<kube::core::DynamicObject> = if namespaced {
                        kube::Api::namespaced_with(
                            client.clone(),
                            ns.as_deref().unwrap_or("default"),
                            &ar,
                        )
                    } else {
                        kube::Api::all_with(client.clone(), &ar)
                    };

                    if let Ok(obj) = api.get(&n).await {
                        let mut out = String::new();
                        out.push_str(&format!("{:<26}{}\n", "Name:", n));
                        if let Some(ref ns_val) = ns {
                            out.push_str(&format!("{:<26}{}\n", "Namespace:", ns_val));
                        }
                        if let Some(labels) = &obj.metadata.labels {
                            out.push_str(&format!("{:<26}", "Labels:"));
                            let mut first = true;
                            for (label_k, label_v) in labels {
                                if !first {
                                    out.push_str(&format!("\n{:<26}", ""));
                                }
                                out.push_str(&format!("{}={}", label_k, label_v));
                                first = false;
                            }
                            out.push('\n');
                        }
                        if let Some(annotations) = &obj.metadata.annotations {
                            out.push_str(&format!("{:<26}", "Annotations:"));
                            let mut first = true;
                            for (anno_k, anno_v) in annotations {
                                if anno_k.contains("managed-fields") {
                                    continue;
                                }
                                if !first {
                                    out.push_str(&format!("\n{:<26}", ""));
                                }
                                out.push_str(&format!("{}: {}", anno_k, anno_v));
                                first = false;
                            }
                            out.push('\n');
                        }

                        // Spec details
                        if let Some(spec) = obj.data.get("spec") {
                            if let Some(sel) = spec.get("selector").and_then(|v| v.as_object()) {
                                let sel_str = sel
                                    .iter()
                                    .map(|(k, v)| format!("{}={}", k, v.as_str().unwrap_or("")))
                                    .collect::<Vec<_>>()
                                    .join(",");
                                out.push_str(&format!("{:<26}{}\n", "Selector:", sel_str));
                            }
                            if let Some(typ) = spec.get("type").and_then(|v| v.as_str()) {
                                out.push_str(&format!("{:<26}{}\n", "Type:", typ));
                            }
                            if let Some(cluster_ip) = spec.get("clusterIP").and_then(|v| v.as_str())
                            {
                                out.push_str(&format!("{:<26}{}\n", "IP:", cluster_ip));
                            }
                            if let Some(ports) = spec.get("ports").and_then(|v| v.as_array()) {
                                for p in ports {
                                    let port_num =
                                        p.get("port").and_then(|v| v.as_i64()).unwrap_or(0);
                                    let proto =
                                        p.get("protocol").and_then(|v| v.as_str()).unwrap_or("TCP");
                                    let name_p =
                                        p.get("name").and_then(|v| v.as_str()).unwrap_or("");
                                    let target_p = p
                                        .get("targetPort")
                                        .map(|v| v.to_string())
                                        .unwrap_or_default();
                                    out.push_str(&format!(
                                        "{:<26}{}  {}/{}\n",
                                        "Port:", name_p, port_num, proto
                                    ));
                                    if !target_p.is_empty() {
                                        out.push_str(&format!(
                                            "{:<26}{}\n",
                                            "TargetPort:", target_p
                                        ));
                                    }
                                }
                            }
                        }

                        // Events
                        out.push_str("\nEvents:\n");
                        let events_api: kube::Api<k8s_openapi::api::core::v1::Event> = if namespaced
                        {
                            kube::Api::namespaced(client, ns.as_deref().unwrap_or("default"))
                        } else {
                            kube::Api::all(client)
                        };

                        let lp = kube::api::ListParams::default()
                            .fields(&format!("involvedObject.name={}", n));
                        if let Ok(event_list) = events_api.list(&lp).await {
                            if event_list.items.is_empty() {
                                out.push_str("  <none>\n");
                            } else {
                                out.push_str(
                                    "  Type     Reason      Age   From               Message\n",
                                );
                                out.push_str(
                                    "  ----     ------      ----  ----               -------\n",
                                );
                                for ev in event_list.items {
                                    let ev_type = ev.type_.unwrap_or_else(|| "Normal".to_string());
                                    let reason = ev.reason.unwrap_or_default();
                                    let from =
                                        ev.source.and_then(|s| s.component).unwrap_or_default();
                                    let msg = ev.message.unwrap_or_default();
                                    let age =
                                        srelens_kube::humanize_age(ev.last_timestamp.as_ref());
                                    out.push_str(&format!(
                                        "  {:<8} {:<11} {:<5} {:<18} {}\n",
                                        ev_type, reason, age, from, msg
                                    ));
                                }
                            }
                        } else {
                            out.push_str("  <none>\n");
                        }

                        return out;
                    }
                }
            }

            if is_cluster_scoped || ns.is_none() {
                format!("Error: Unable to describe {}/{}\n", k, n)
            } else {
                format!(
                    "Error: Unable to describe {}/{} in namespace {}\n",
                    k,
                    n,
                    ns.as_deref().unwrap_or("default")
                )
            }
        })
        .await
        .unwrap_or_default();

        let mut desc_state = DescribeViewState::new(name, kind, ns, desc_text);
        desc_state.pinned_api_version = pinned_api_version;
        let old_view = std::mem::replace(&mut self.active_view, ActiveView::Describe(desc_state));
        self.nav_stack.push(old_view);
    }

    pub fn open_resource_tree(
        &mut self,
        kind: String,
        name: String,
        namespace: Option<String>,
        api_version: Option<String>,
    ) {
        let tree_state = tree_view::TreeViewState::with_api_version(
            kind.clone(),
            name.clone(),
            namespace.clone(),
            api_version.clone(),
        );
        let old_view = std::mem::replace(&mut self.active_view, ActiveView::Tree(tree_state));
        self.nav_stack.push(old_view);

        let ctx = self.active_context.clone();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        let k = kind.clone();
        let n = name.clone();
        let ns = namespace.clone();
        let api_ver = api_version.clone();

        tokio::spawn(async move {
            let res = match cache.get(&ctx).await {
                Ok(_client) => {
                    srelens_kube::lineage::resolve_resource_lineage(
                        cache,
                        &ctx,
                        &k,
                        &n,
                        ns.as_deref(),
                        api_ver.as_deref(),
                        None,
                        None,
                    )
                    .await
                }
                Err(e) => Err(format!("Failed to connect to cluster: {}", e)),
            };
            let _ = event_tx.send(crate::event::AppEvent::LineageResult {
                context: ctx,
                kind: k,
                name: n,
                result: res,
            });
        });
    }

    /// A lineage result for the focused pane.
    pub fn handle_lineage_result(
        &mut self,
        kind: &str,
        name: &str,
        result: Result<srelens_kube::lineage::LineageNode, String>,
    ) {
        let ctx = self.active_context.clone();
        self.handle_lineage_result_for(&ctx, kind, name, result);
    }

    /// A lineage result read from `context`: it fills the Resource Tree of the
    /// pane showing that cluster, focused or parked by `:mux` (#1083).
    pub fn handle_lineage_result_for(
        &mut self,
        context: &str,
        kind: &str,
        name: &str,
        result: Result<srelens_kube::lineage::LineageNode, String>,
    ) {
        if let Some((ActiveView::Tree(tree), _, _)) = self.pane_for_context(context) {
            if tree.root_kind.eq_ignore_ascii_case(kind) && tree.root_name == name {
                match result {
                    Ok(node) => tree.set_tree(node),
                    Err(err) => tree.set_error(err),
                }
            }
        }
    }

    pub fn open_node_inspector(&mut self, node_name: String) {
        let mut inspector_state = node_inspector_view::NodeInspectorState::new(node_name.clone());
        if let Some(hist) = self.node_metrics_history.get(&node_name) {
            let cpu: Vec<u64> = hist.iter().map(|s| s.cpu_millicores).collect();
            let mem: Vec<u64> = hist.iter().map(|s| s.memory_mib).collect();
            inspector_state.update_metrics_history(&cpu, &mem);
        }
        let old_view = std::mem::replace(
            &mut self.active_view,
            ActiveView::NodeInspector(inspector_state),
        );
        self.nav_stack.push(old_view);
        self.refresh_node_metrics();

        let ctx = self.active_context.clone();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        let n = node_name.clone();

        tokio::spawn(async move {
            let res = match cache.get(&ctx).await {
                Ok(client) => srelens_kube::node_inspector::inspect_node(client, &n).await,
                Err(e) => Err(format!("Failed to connect to cluster: {}", e)),
            };
            let _ = event_tx.send(crate::event::AppEvent::NodeInspectorResult {
                context: ctx,
                node_name: n,
                result: res,
            });
        });
    }

    /// A Node Inspector result for the focused pane.
    pub fn handle_node_inspector_result(
        &mut self,
        node_name: &str,
        result: Result<srelens_kube::node_inspector::NodeInspectorDetails, String>,
    ) {
        let ctx = self.active_context.clone();
        self.handle_node_inspector_result_for(&ctx, node_name, result);
    }

    /// A Node Inspector result read from `context`: it fills the inspector of
    /// the pane showing that cluster, focused or parked by `:mux` (#1083).
    pub fn handle_node_inspector_result_for(
        &mut self,
        context: &str,
        node_name: &str,
        result: Result<srelens_kube::node_inspector::NodeInspectorDetails, String>,
    ) {
        if let Some((ActiveView::NodeInspector(inspector), _, _)) = self.pane_for_context(context) {
            if inspector.node_name == node_name {
                match result {
                    Ok(details) => inspector.set_details(details),
                    Err(err) => inspector.set_error(err),
                }
            }
        }
    }

    pub fn reload_topology_view(&mut self) {
        if let ActiveView::Topology(topo) = &mut self.active_view {
            topo.is_loading = true;
            topo.error = None;
            let namespaces = topo.namespaces.clone();
            let ctx = self.active_context.clone();
            let cache = self.client_cache.clone();
            let event_tx = self.event_tx.clone();
            let ns_list = namespaces.clone();

            tokio::spawn(async move {
                let input = srelens_kube::topology::TopologyGraphIn {
                    context: ctx.clone(),
                    namespaces: ns_list.clone(),
                    prometheus: vec![],
                };
                let res = match srelens_kube::topology::build_topology(cache, input, false).await {
                    Ok(graph) => Ok(graph),
                    Err(e) => Err(format!("Failed to build topology: {}", e)),
                };
                let _ = event_tx.send(crate::event::AppEvent::TopologyResult {
                    context: ctx,
                    namespaces: ns_list,
                    result: res,
                });
            });
        }
    }

    pub fn handle_topology_result(
        &mut self,
        context: &str,
        _namespaces: Vec<String>,
        result: Result<srelens_kube::topology::TopologyGraphOut, String>,
    ) {
        if let Some((ActiveView::Topology(topo), _, _)) = self.pane_for_context(context) {
            match result {
                Ok(graph) => topo.set_graph(graph),
                Err(err) => topo.set_error(err),
            }
        }
    }

    /// The per-hour prices the `:cost` estimate uses: the configured ones, or
    /// the placeholder defaults for any that is missing or not a positive
    /// number.
    pub fn cost_rates(&self) -> srelens_kube::cost::Rates {
        let defaults = srelens_kube::cost::Rates::default();
        // Each price is optional and falls back on its own: setting only the CPU
        // price must not discard it, nor leave the memory estimate unpriced.
        let ok = |v: Option<f64>| v.filter(|x| x.is_finite() && *x > 0.0);
        srelens_kube::cost::Rates {
            cpu_core_hour: ok(self.tui_config.cost_cpu_core_hour).unwrap_or(defaults.cpu_core_hour),
            mem_gib_hour: ok(self.tui_config.cost_mem_gib_hour).unwrap_or(defaults.mem_gib_hour),
        }
    }

    /// Start a cost fetch for cluster `ctx` and return its number. Only a
    /// reply carrying the latest number is accepted, so an older, slower fetch
    /// can neither replace newer figures nor turn a good refresh into an error.
    fn spawn_cost_fetch(&mut self, ctx: String) -> u64 {
        self.cost_request_seq += 1;
        let request = self.cost_request_seq;
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        let rates = self.cost_rates();
        tokio::spawn(async move {
            let result = srelens_kube::cost::fetch_compute(cache, &ctx, rates).await;
            let _ = event_tx.send(crate::event::AppEvent::CostResult { request, context: ctx, result });
        });
        request
    }

    /// The timed refreshes. A read still in flight is left to finish: starting
    /// another would renumber the view and make its slow answer look stale,
    /// so a read that takes longer than the refresh interval would never show.
    fn refresh_cost_view_if_idle(&mut self) {
        if matches!(&self.active_view, ActiveView::Cost(c) if !c.is_loading) {
            self.reload_cost_view();
        }
    }

    pub fn reload_cost_view(&mut self) {
        if matches!(self.active_view, ActiveView::Cost(_)) {
            let request = self.spawn_cost_fetch(self.active_context.clone());
            if let ActiveView::Cost(cost) = &mut self.active_view {
                cost.start_reload();
                cost.request = request;
            }
        }
    }

    /// Record where a cluster's Kubecost install stands and show it on every
    /// dashboard for that cluster, including ones parked under other screens.
    pub fn set_install(
        &mut self,
        context: &str,
        install: cost_view::InstallState,
        since: Option<Instant>,
    ) {
        if install == cost_view::InstallState::Idle {
            self.kubecost_installs.remove(context);
        } else {
            self.kubecost_installs.insert(context.to_string(), (install, since));
        }
        self.sync_cost_install();
    }

    fn sync_cost_install(&mut self) {
        let installs = std::mem::take(&mut self.kubecost_installs);
        for cost in self.cost_views_mut() {
            let (install, since) = installs
                .get(&cost.context)
                .cloned()
                .unwrap_or((cost_view::InstallState::Idle, None));
            cost.install = install;
            cost.install_since = since;
        }
        self.kubecost_installs = installs;
    }

    /// Every open cost dashboard: the one on screen, any parked under other
    /// screens, and those in the unfocused `:mux` pane.
    fn cost_views_mut(&mut self) -> impl Iterator<Item = &mut cost_view::CostViewState> {
        let other_pane = self
            .mux_state
            .as_mut()
            .and_then(|mux| mux.inactive_pane.as_mut())
            .into_iter()
            .flat_map(|pane| pane.nav_stack.iter_mut().chain(std::iter::once(&mut pane.active_view)));
        self.nav_stack
            .iter_mut()
            .chain(std::iter::once(&mut self.active_view))
            .chain(other_pane)
            .filter_map(|view| match view {
                ActiveView::Cost(cost) => Some(cost),
                _ => None,
            })
    }

    /// An answer for the cost dashboard's latest fetch. See `handle_cost_reply`.
    pub fn handle_cost_result(
        &mut self,
        context: &str,
        result: Result<srelens_kube::cost::ClusterCompute, String>,
    ) {
        let request = match &self.active_view {
            ActiveView::Cost(c) => c.request,
            _ => return,
        };
        self.handle_cost_reply(request, context, result);
    }

    /// An answer for fetch number `request`. It goes to the dashboard that asked,
    /// on screen or parked. One for an older fetch, or for a cluster we have
    /// since left, matches no dashboard and is dropped, so it can never put
    /// stale or another cluster's spend on the screen.
    pub fn handle_cost_reply(
        &mut self,
        request: u64,
        context: &str,
        result: Result<srelens_kube::cost::ClusterCompute, String>,
    ) {
        let is_target = |c: &cost_view::CostViewState| c.context == context && c.request == request;
        let on_screen = matches!(&self.active_view, ActiveView::Cost(c) if is_target(c));
        let Some(cost) = self.cost_views_mut().find(|c| is_target(c)) else {
            return;
        };
        let mut offer = false;
        let mut ready = false;
        match result {
            Ok(data) => {
                // Not found means the look succeeded and came back empty. If the
                // look itself failed we know nothing, so we do not offer an install.
                let nothing_found = data.provider.is_none()
                    && data.provider_note.is_none()
                    && data.discovery_note.is_none();
                let has_provider = data.provider.is_some();
                cost.set_data(data);
                // Offer only when nothing was found (not when something is
                // installed but quiet), no install is in hand, and the person is
                // looking at the dashboard.
                offer = on_screen && nothing_found && cost.install == cost_view::InstallState::Idle;
                ready = has_provider
                    && cost.install
                        == cost_view::InstallState::Running(srelens_kube::kubecost_install::Step::WaitingForData);
            }
            Err(err) => cost.set_error(err),
        }
        if ready {
            self.set_install(context, cost_view::InstallState::Idle, None);
            let msg = if on_screen {
                "Kubecost is ready: showing real spend".to_string()
            } else {
                format!("Kubecost on {context} is ready: :cost there shows real spend")
            };
            self.set_toast(msg, Theme::status_ok());
        }
        // If it cannot open now, the next refresh offers again.
        if offer && self.can_open_dialog_unasked() && self.kubecost_offered.insert(context.to_string()) {
            self.modal = Some(self.kubecost_install_modal(context));
        }
    }

    /// The install question for `context`, with removal commands that work outside
    /// srectl: they name the context as its own kubeconfig file does.
    fn kubecost_install_modal(&self, context: &str) -> Modal {
        use srelens_kube::kubecost_install::removal_steps;
        let removal = match srelens_kube::context_resolve::resolve_context(&self.kubeconfig_paths, context) {
            Some(found) => removal_steps(&found.original_name, Some(&found.source)),
            None => removal_steps(context, None),
        };
        Modal::KubecostInstall { context: context.to_string(), removal, scroll: 0 }
    }

    /// `i` on the cost dashboard: offer the install again, or say why not.
    fn offer_kubecost_install_on_request(&mut self) {
        let ctx = self.active_context.clone();
        let (install, loaded, nothing_found, has_provider, could_not_look) = match &self.active_view {
            ActiveView::Cost(c) => (
                c.install.clone(),
                c.data.is_some(),
                c.data.as_ref().is_some_and(|d| {
                    d.provider.is_none() && d.provider_note.is_none() && d.discovery_note.is_none()
                }),
                c.data.as_ref().is_some_and(|d| d.provider.is_some()),
                c.data.as_ref().is_some_and(|d| d.discovery_note.is_some()),
            ),
            _ => return,
        };
        let message = if matches!(install, cost_view::InstallState::Running(_)) {
            Some("Kubecost is already being installed")
        } else if has_provider {
            Some("Kubecost or OpenCost is already installed here and is being used")
        } else if !loaded {
            Some("Wait for the dashboard to load first")
        } else if could_not_look {
            // We never learned whether one is installed; say that, not the opposite.
            Some("Could not check for Kubecost or OpenCost; press r to retry")
        } else if !nothing_found {
            Some("A cost tool is already installed here; give it time to collect data")
        } else {
            None
        };
        match message {
            Some(msg) => self.set_toast(msg.to_string(), Theme::status_warn()),
            None => {
                if self.modal.is_none() {
                    self.kubecost_offered.insert(ctx.clone());
                    self.modal = Some(self.kubecost_install_modal(&ctx));
                }
            }
        }
    }

    /// Start the Kubecost install the user just confirmed, for the cluster the
    /// dashboard is showing. Runs in the background; the screen shows each step.
    pub fn start_kubecost_install(&mut self) {
        let ctx = self.active_context.clone();
        match &self.active_view {
            ActiveView::Cost(c) if c.context == ctx => {}
            _ => return,
        }
        if self.kubecost_install_task.as_ref().is_some_and(|t| !t.is_finished()) {
            self.set_toast("A Kubecost install is already running".to_string(), Theme::status_warn());
            return;
        }
        self.set_install(
            &ctx,
            cost_view::InstallState::Running(srelens_kube::kubecost_install::Step::AddingRepo),
            Some(Instant::now()),
        );
        let cache = self.client_cache.clone();
        let tx = self.event_tx.clone();
        let handle = tokio::spawn(async move {
            use srelens_kube::kubecost_install as kc;
            let done = |result: Result<(), String>| {
                let _ = tx.send(crate::event::AppEvent::CostInstallDone { context: ctx.clone(), result });
            };
            // Somebody's existing Kubecost is left alone. If we cannot tell, we do not install.
            let existing = match srelens_kube::helm::fetch_helm_releases(&cache, &ctx, None).await {
                Ok(releases) => releases.into_iter().find(|r| r.name == kc::RELEASE).map(|r| r.namespace),
                Err(e) => {
                    return done(Err(format!("Could not check whether Kubecost is already installed: {e}")));
                }
            };
            if existing.is_none() {
                if let Err(e) = srelens_kube::helm_cli::helm_binary() {
                    return done(Err(format!(
                        "{e}. Install Helm (srectl's :toolbox can install it into ~/.srelens/bin; add that folder to PATH), then press i to try again."
                    )));
                }
            }
            let run = |args: Vec<String>, scope: kc::Scope| {
                let cache = cache.clone();
                let ctx = ctx.clone();
                async move {
                    match scope {
                        kc::Scope::Local => srelens_kube::helm_cli::run_helm_local(&args).await,
                        kc::Scope::Cluster => srelens_kube::helm_cli::run_helm(&cache, &ctx, &args).await,
                    }
                }
            };
            let progress_tx = tx.clone();
            let progress_ctx = ctx.clone();
            let result = kc::install(&ctx, existing.as_deref(), run, move |step| {
                let _ = progress_tx.send(crate::event::AppEvent::CostInstallStep {
                    context: progress_ctx.clone(),
                    step,
                });
            })
            .await;
            done(result.map_err(|e| e.to_string()));
        });
        self.kubecost_install_task = Some(handle.abort_handle());
    }

    pub fn handle_cost_install_step(&mut self, context: &str, step: srelens_kube::kubecost_install::Step) {
        // Only an install in hand moves on; a late step after a failure or a
        // finish must not bring a dead install back.
        let since = match self.kubecost_installs.get(context) {
            Some((cost_view::InstallState::Running(_), since)) => *since,
            _ => return,
        };
        self.set_install(context, cost_view::InstallState::Running(step), since);
    }

    pub fn handle_cost_install_done(&mut self, context: &str, result: Result<(), String>) {
        let showing = self.active_context == context
            && matches!(&self.active_view, ActiveView::Cost(c) if c.context == context);
        match result {
            Ok(()) => {
                // Recorded for the cluster, so a dashboard left under another
                // screen comes back saying so instead of "running" forever.
                self.set_install(
                    context,
                    cost_view::InstallState::Running(srelens_kube::kubecost_install::Step::WaitingForData),
                    Some(Instant::now()),
                );
                if showing {
                    self.set_toast("Kubecost installed. Waiting for its first figures...".to_string(), Theme::status_ok());
                    self.reload_cost_view();
                } else {
                    self.set_toast(
                        format!("Kubecost installed on {context}. Open :cost there to see it."),
                        Theme::status_ok(),
                    );
                }
            }
            Err(e) => {
                self.set_install(context, cost_view::InstallState::Failed(e.clone()), None);
                let msg = if showing {
                    format!("Kubecost install failed: {e}")
                } else {
                    format!("Kubecost install on {context} failed: {e}")
                };
                self.set_toast(msg, Theme::status_error());
            }
        }
    }

    pub fn reload_gpu_info_view(&mut self) {
        if let ActiveView::GpuInfo(gpu) = &mut self.active_view {
            gpu.is_loading = true;
            gpu.error = None;
            let ctx = self.active_context.clone();
            let cache = self.client_cache.clone();
            let event_tx = self.event_tx.clone();

            tokio::spawn(async move {
                let res = match cache.get(&ctx).await {
                    Ok(client) => srelens_kube::gpu_info::fetch_gpu_info(client).await,
                    Err(e) => Err(format!("Failed to connect to cluster: {}", e)),
                };
                let _ = event_tx.send(crate::event::AppEvent::GpuInfoResult {
                    context: ctx,
                    result: res,
                });
            });
        }
    }

    pub fn handle_gpu_info_result(
        &mut self,
        context: &str,
        result: Result<srelens_kube::gpu_info::GpuClusterInfo, String>,
    ) {
        if let Some((ActiveView::GpuInfo(gpu), _, _)) = self.pane_for_context(context) {
            match result {
                Ok(info) => gpu.set_info(info),
                Err(err) => gpu.set_error(err),
            }
        }
    }

    pub fn reload_bgp_view(&mut self) {
        if let ActiveView::Bgp(bgp) = &mut self.active_view {
            bgp.is_loading = true;
            bgp.error = None;
            let ctx = self.active_context.clone();
            let cache = self.client_cache.clone();
            let event_tx = self.event_tx.clone();

            tokio::spawn(async move {
                let res = match cache.get(&ctx).await {
                    Ok(client) => srelens_kube::bgp::fetch_bgp_summary(&client).await,
                    Err(e) => Err(format!("Failed to connect to cluster: {}", e)),
                };
                let _ = event_tx.send(crate::event::AppEvent::BgpResult {
                    context: ctx,
                    result: res,
                });
            });
        }
    }

    pub fn handle_bgp_result(
        &mut self,
        context: &str,
        result: Result<srelens_kube::bgp::BgpClusterSummary, String>,
    ) {
        if let Some((ActiveView::Bgp(bgp), _, _)) = self.pane_for_context(context) {
            match result {
                Ok(summary) => bgp.set_summary(summary),
                Err(err) => bgp.set_error(err),
            }
        }
    }

    pub fn refresh_changed_triage(&mut self) {
        if self.changed_refreshing {
            return;
        }
        let (window, ns, opts) = if let ActiveView::Changed(changed) = &mut self.active_view {
            changed.is_refreshing = true;
            if changed.report.is_none() {
                changed.is_loading = true;
            }
            let ns = if self.active_namespace.is_empty() {
                None
            } else {
                Some(self.active_namespace.clone())
            };
            // The card links to full logs (`l`) and Quick RCA fetches its
            // own tail, so a refresh makes no log calls.
            let opts = srelens_kube::changed::TriageOptions {
                include_failing: changed.include_failing,
                include_scaled: changed.include_scaled,
                log_snippets: false,
            };
            (changed.current_window(), ns, opts)
        } else {
            return;
        };

        self.ensure_argo_snapshot();
        self.changed_refreshing = true;
        let ctx = self.active_context.clone();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        let argo = self.changed_argo_source();

        tokio::spawn(async move {
            let res = srelens_kube::changed::fetch_changed_triage(
                &cache,
                &ctx,
                ns.as_deref(),
                window,
                opts,
                argo,
            )
            .await;
            let _ = event_tx.send(crate::event::AppEvent::ChangedTriageResult {
                context: ctx,
                namespace: ns,
                result: res,
            });
        });
    }

    /// The Argo data `:changed` matches against for the active context: the
    /// shared snapshot as it stands, never a fresh hub listing.
    fn changed_argo_source(&self) -> srelens_kube::changed::ArgoSource {
        srelens_kube::changed::ArgoSource::Snapshot(
            self.argo_snapshots
                .get(&self.active_context)
                .map(ArgoSnapshotState::to_triage_snapshot)
                .unwrap_or_else(|| {
                    if let Some(hub) = self.tui_config.resolved_argo_hub_context() {
                        if let Some(hub_snap) = self.argo_snapshots.get(&hub) {
                            let filtered = srelens_kube::argo::filter_hub_apps_for_spoke_context(
                                &hub_snap.result.all_apps,
                                &self.active_context,
                                Some(&hub),
                            );
                            return srelens_kube::changed::ArgoSnapshot {
                                apps: filtered,
                                fetched_at: hub_snap.fetched_at,
                                complete: hub_snap.complete,
                                error: hub_snap.error.clone(),
                                hub: Some(hub),
                            };
                        }
                    }
                    srelens_kube::changed::ArgoSnapshot::default()
                }),
        )
    }

    pub fn load_argo_disk_snapshot_async(&self, context: &str) {
        let event_tx = self.event_tx.clone();
        let disk_ctx = context.to_string();
        let hub = self.tui_config.resolved_argo_hub_context();
        tokio::task::spawn_blocking(move || {
            let loaded = if let Some(ref hub_name) = hub {
                if hub_name != &disk_ctx {
                    if let Some((hub_res, written_at)) =
                        srelens_kube::argo::load_argo_hub_disk_cache_with_age(hub_name)
                    {
                        let filtered = srelens_kube::argo::filter_hub_apps_for_spoke_context(
                            &hub_res.all_apps,
                            &disk_ctx,
                            Some(hub_name),
                        );
                        let res = srelens_kube::argo::ArgoApplicationsFetchResult {
                            all_apps: hub_res.all_apps,
                            filtered_apps: filtered,
                            is_remote_hub: true,
                            truncated: hub_res.truncated,
                            fetched_at: Some(written_at),
                        };
                        Some((res, written_at))
                    } else {
                        srelens_kube::argo::load_argo_apps_disk_cache_with_age(&disk_ctx)
                    }
                } else {
                    srelens_kube::argo::load_argo_apps_disk_cache_with_age(&disk_ctx)
                }
            } else {
                srelens_kube::argo::load_argo_apps_disk_cache_with_age(&disk_ctx)
            };

            if let Some((result, written_at)) = loaded {
                let hub_out = if result.is_remote_hub { hub } else { None };
                let _ = event_tx.send(crate::event::AppEvent::ArgoDiskSnapshot {
                    context: disk_ctx,
                    result,
                    written_at,
                    hub_context: hub_out,
                });
            }
        });
    }

    /// Fill the active context's Argo snapshot: the disk cache once, off the
    /// UI thread, and a shared refresh at most every [`ARGO_REFRESH_EVERY`],
    /// so a failing hub is not asked again on every `:changed` tick.
    pub fn ensure_argo_snapshot(&mut self) {
        let ctx = self.active_context.clone();
        let hub = self.tui_config.resolved_argo_hub_context();
        let (complete, disk_checked, due) = {
            let snap = self.argo_snapshots.entry(ctx.clone()).or_default();
            let due = snap
                .attempted_at
                .is_none_or(|t| t.elapsed() >= ARGO_REFRESH_EVERY);
            (snap.complete, snap.disk_checked, due)
        };
        if !complete && !disk_checked {
            if let Some(ref h) = hub.filter(|h| h != &ctx) {
                let hub_data = self.argo_snapshots.get(h).and_then(|hub_snap| {
                    if hub_snap.complete {
                        Some((
                            hub_snap.result.all_apps.clone(),
                            hub_snap.result.truncated,
                            hub_snap.fetched_at,
                        ))
                    } else {
                        None
                    }
                });
                if let Some((all_apps, truncated, fetched_at)) = hub_data {
                    let filtered = srelens_kube::argo::filter_hub_apps_for_spoke_context(
                        &all_apps,
                        &ctx,
                        Some(h),
                    );
                    let snap = self.argo_snapshots.entry(ctx.clone()).or_default();
                    snap.complete = true;
                    snap.result = srelens_kube::argo::ArgoApplicationsFetchResult {
                        all_apps,
                        filtered_apps: filtered,
                        is_remote_hub: true,
                        truncated,
                        fetched_at: fetched_at.map(|ts| ts.as_second() as u64),
                    };
                    snap.hub = Some(h.clone());
                    snap.fetched_at = fetched_at;
                    snap.disk_checked = true;
                    return;
                }
            }
            if let Some(snap) = self.argo_snapshots.get_mut(&ctx) {
                snap.disk_checked = true;
            }
            self.load_argo_disk_snapshot_async(&ctx);
        }
        if due && !self.argo_refreshing {
            if let Some(snap) = self.argo_snapshots.get_mut(&ctx) {
                snap.attempted_at = Some(Instant::now());
            }
            self.refresh_argo_applications();
        }
    }

    /// The disk cache `ensure_argo_snapshot` read for `context`.
    pub fn handle_argo_disk_snapshot(
        &mut self,
        context: &str,
        result: srelens_kube::argo::ArgoApplicationsFetchResult,
        written_at: u64,
        hub_context: Option<String>,
    ) {
        let snap = self.argo_snapshots.entry(context.to_string()).or_default();
        let was_complete = snap.complete;
        let applied = snap.apply_disk(result.clone(), written_at, hub_context.clone());
        if !was_complete && snap.complete {
            self.rematch_changed(context);
        }
        if applied {
            if let ActiveView::Argo(argo) = &mut self.active_view {
                if self.active_context == context {
                    let effective_hub = if result.is_remote_hub {
                        hub_context
                    } else {
                        None
                    };
                    argo.set_applications(
                        result.filtered_apps,
                        result.all_apps,
                        result.is_remote_hub,
                        effective_hub,
                    );
                    argo.fetched_at = Some(written_at);
                }
            }
        }
    }

    /// New Argo data for `context`: re-run `:changed` if it is on screen for
    /// it, so its rows match against the data now, not on the next tick.
    fn rematch_changed(&mut self, context: &str) {
        if matches!(self.active_view, ActiveView::Changed(_)) && self.active_context == context {
            self.refresh_changed_triage();
        }
    }

    /// `s` on the `:changed` Deployments tab: one tool-less completion over
    /// the selected workload's card plus a 20-line log tail, rendered inline.
    /// A cached answer for the same revision is re-run on purpose: the key is
    /// how the reader asks for a fresh one.
    pub fn start_quick_rca(&mut self) {
        use changed_view::{QuickRca, QuickRcaStatus};
        let provider = self.ai_settings.default_provider;
        let provider_name = crate::ai_config::provider_display_name(provider).to_string();
        let timeout_seconds = self.ai_settings.get_timeout_seconds(provider);
        let config = self.ai_settings.resolve_provider_config(provider);

        let ActiveView::Changed(changed) = &mut self.active_view else {
            return;
        };
        if changed.active_tab != changed_view::ChangedTab::Deployments {
            self.set_toast(
                "Quick AI RCA works on workloads; press Tab for the Deployments tab".to_string(),
                Theme::status_warn(),
            );
            return;
        }
        let Some(d) = changed.selected_deployment().cloned() else {
            self.set_toast("Select a workload first".to_string(), Theme::status_warn());
            return;
        };
        let key = changed.rca_key(&d);
        if matches!(
            changed.ai_summaries.get(&key).map(|r| &r.status),
            Some(QuickRcaStatus::Loading)
        ) {
            self.set_toast(
                format!("Already analyzing {}", d.app_name),
                Theme::status_warn(),
            );
            return;
        }

        let entry = |status| QuickRca {
            pod_name: d.error_log_pod.clone(),
            provider: provider_name.clone(),
            status,
            updated_at: std::time::Instant::now(),
        };

        if let Some(direct) = crate::quick_rca::evaluate_direct_rca(&d) {
            changed.ai_summaries.insert(
                key,
                entry(QuickRcaStatus::Ready {
                    root_cause: direct.root_cause,
                    action_item: direct.action_item,
                }),
            );
            return;
        }

        // Said before any request goes out.
        let config = match config {
            Some(c) => c,
            None => {
                let msg = format!(
                    "No API key configured for {provider_name}. Add one in :ai-settings, or set {}.",
                    crate::ai_config::env_var_for_provider(provider)
                );
                changed
                    .ai_summaries
                    .insert(key, entry(QuickRcaStatus::Error(msg)));
                return;
            }
        };

        changed
            .ai_summaries
            .insert(key.clone(), entry(QuickRcaStatus::Loading));
        let cause = changed_view::cause_ask(&d)
            .and_then(Result::ok)
            .and_then(|ask| match changed.causes.get(&ask.key) {
                Some(changed_view::CauseLookup::Ready(c)) => Some(c.clone()),
                _ => None,
            });
        let context = changed.context.clone();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();

        tokio::spawn(async move {
            // Fetch the longer tail from the pod and container the report
            // chose. A failed fetch is said as such in the prompt, not
            // passed off as a pod that never ran.
            use crate::quick_rca::LogEvidence;
            let logs = match d.error_log_pod.as_deref() {
                Some(pod) => match srelens_kube::changed::fetch_error_log_tail(
                    &cache,
                    &context,
                    &d.namespace,
                    pod,
                    d.error_log_container.as_deref(),
                    crate::quick_rca::LOG_TAIL_LINES,
                )
                .await
                {
                    Ok(Some(lines)) => LogEvidence::Lines(lines),
                    Ok(None) => LogEvidence::NeverRan,
                    Err(e) => LogEvidence::Unavailable(e),
                },
                None => LogEvidence::NeverRan,
            };
            let prompt = crate::quick_rca::build_prompt_with_cause(&d, &logs, cause.as_ref());
            let result = crate::quick_rca::run(config, prompt, timeout_seconds).await;
            let _ = event_tx.send(crate::event::AppEvent::ChangedQuickRcaResult { key, result });
        });
    }

    /// After a `:config` adjust or cycle: a save error says so, and a change
    /// to the ArgoCD fetch timeout says the value now in effect, since the
    /// setting's whole point is the number the next `:argo` fetch will use.
    fn report_config_change(&mut self, field: usize, res: Result<(), String>) {
        match res {
            Err(err) => self.set_toast(
                format!("Settings applied for this session but not saved: {err}"),
                Theme::status_error(),
            ),
            Ok(()) if field == crate::views::tui_config_view::FIELD_ARGO_TIMEOUT => self.set_toast(
                format!(
                    "ArgoCD fetch timeout: {}",
                    self.tui_config.argo_timeout_label()
                ),
                Theme::status_ok(),
            ),
            Ok(()) => {}
        }
    }

    /// Ask GitHub why the selected `:changed` row's Argo sync rolled out,
    /// once per rollout: an answer about two fixed commits never changes.
    pub fn ensure_changed_cause(&mut self) {
        let ActiveView::Changed(changed) = &mut self.active_view else {
            return;
        };
        let Some(ask) = changed.next_cause_ask() else {
            return;
        };
        changed
            .causes
            .insert(ask.key.clone(), changed_view::CauseLookup::Loading);
        let event_tx = self.event_tx.clone();
        tokio::spawn(async move {
            let result = srelens_registry::github::rollout_cause(
                &ask.repo_url,
                &ask.revision,
                ask.previous.as_deref(),
                &ask.path,
            )
            .await
            .map_err(|e| e.to_string());
            let _ = event_tx.send(crate::event::AppEvent::ChangedCauseResult {
                key: ask.key,
                result,
            });
        });
    }

    /// Open the settings view's model picker on `target`: its list from
    /// [`App::model_lists`], or "Loading models…" while the list is fetched
    /// off the UI thread (once per key, however often the picker reopens).
    pub fn open_model_picker(&mut self, target: settings_view::PickerTarget) {
        use crate::model_list;
        use settings_view::PickerTarget;
        let ActiveView::Settings(settings) = &mut self.active_view else {
            return;
        };
        let key = match target {
            PickerTarget::Provider(p) => model_list::provider_cache_key(&settings.settings, p),
            PickerTarget::Agent(kind) => model_list::agent_cache_key(&settings.settings, kind),
        };
        let known = self.model_lists.get(&key).cloned();
        settings.open_picker(target, key.clone(), known.clone().flatten());
        if known.is_some() {
            return; // listed already, or being listed
        }
        self.model_lists.insert(key.clone(), None);
        let snapshot = settings.settings.clone();
        let binary = match target {
            PickerTarget::Agent(kind) => crate::ai_config::find_agent_in(kind, &self.agent_search),
            PickerTarget::Provider(_) => None,
        };
        let event_tx = self.event_tx.clone();
        tokio::spawn(async move {
            let result = match target {
                PickerTarget::Provider(p) => model_list::provider_models(&snapshot, p).await,
                PickerTarget::Agent(kind) => {
                    let cursor_key = snapshot.get_cursor_key();
                    model_list::agent_models(kind, binary.as_deref(), cursor_key).await
                }
            };
            let _ = event_tx.send(AppEvent::ModelsLoaded { key, result });
        });
    }

    /// A fetched model list (or why there is none): kept for the run when it
    /// is a list, and shown if the settings view's picker is waiting for it.
    pub fn handle_models_loaded(
        &mut self,
        key: &str,
        result: Result<Vec<srelens_agent::adapter::ModelChoice>, String>,
    ) {
        match &result {
            Ok(models) => {
                self.model_lists
                    .insert(key.to_string(), Some(models.clone()));
            }
            Err(_) => {
                self.model_lists.remove(key);
            }
        }
        if let ActiveView::Settings(settings) = &mut self.active_view {
            settings.models_loaded(key, result);
        }
    }

    /// Land a GitHub answer on the `:changed` view that asked, whether it is
    /// on screen or waiting under a Describe or YAML view opened from it.
    pub fn handle_changed_cause_result(
        &mut self,
        key: &str,
        result: Result<srelens_registry::github::RolloutCause, String>,
    ) {
        let lookup = match result {
            Ok(cause) => changed_view::CauseLookup::Ready(cause),
            Err(e) => changed_view::CauseLookup::Failed(e),
        };
        let views = std::iter::once(&mut self.active_view).chain(self.nav_stack.iter_mut());
        for view in views {
            if let ActiveView::Changed(changed) = view {
                if let Some(entry) = changed.causes.get_mut(key) {
                    *entry = lookup;
                    return;
                }
            }
        }
    }

    pub fn handle_changed_quick_rca_result(&mut self, key: &str, result: Result<String, String>) {
        use changed_view::QuickRcaStatus;
        // Left the view, or a different report took its place: nothing to
        // update. The key carries cluster and revision, so a late reply can
        // only land on the entry that asked for it.
        let ActiveView::Changed(changed) = &mut self.active_view else {
            return;
        };
        let Some(entry) = changed.ai_summaries.get_mut(key) else {
            return;
        };
        entry.status = match result.and_then(|text| crate::quick_rca::parse_reply(&text)) {
            Ok(reply) => QuickRcaStatus::Ready {
                root_cause: reply.root_cause,
                action_item: reply.action_item,
            },
            Err(e) => QuickRcaStatus::Error(format!(
                "{} did not answer: {}. Press [s] to retry.",
                entry.provider,
                e.trim_end_matches('.')
            )),
        };
        entry.updated_at = std::time::Instant::now();
    }

    pub fn handle_changed_triage_result(
        &mut self,
        context: &str,
        namespace: Option<&str>,
        result: Result<srelens_kube::changed::ChangedTriageReport, String>,
    ) {
        self.changed_refreshing = false;
        if let ActiveView::Changed(changed) = &mut self.active_view {
            changed.is_refreshing = false;
            changed.last_refreshed_at = Some(std::time::Instant::now());
            let cur_ns = if self.active_namespace.is_empty() {
                None
            } else {
                Some(self.active_namespace.as_str())
            };
            if self.active_context != context || cur_ns != namespace {
                self.refresh_changed_triage();
                return;
            }
            // A window change while a fetch was in flight could not start its
            // own fetch (one at a time); drop the old window's answer rather
            // than show it under the new window's label, and fetch again.
            // The same holds for the `u` scope toggle.
            let wanted = changed.current_window().as_secs();
            match result {
                Ok(report) if report.window_seconds != wanted => {
                    self.refresh_changed_triage();
                }
                Ok(report) => {
                    changed.context = context.to_string();
                    changed.set_report(report);
                }
                Err(err) => changed.set_error(err),
            }
        }
    }

    pub fn refresh_helm_releases(&mut self) {
        if self.helm_refreshing {
            return;
        }
        self.helm_refreshing = true;
        if let ActiveView::Helm(helm) = &mut self.active_view {
            if helm.releases.is_empty() {
                helm.is_loading = true;
            }
        }
        self.refresh_helm_releases_for(self.active_context.clone(), self.active_namespace.clone());
    }

    /// Ask `ctx` for its Helm releases in `ns` (every namespace when empty);
    /// the reply names both.
    pub fn refresh_helm_releases_for(&self, ctx: String, ns: String) {
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        tokio::spawn(async move {
            let scope = (!ns.is_empty()).then_some(ns.as_str());
            let res = srelens_kube::helm::fetch_helm_releases(&cache, &ctx, scope).await;
            let _ = event_tx.send(crate::event::AppEvent::HelmReleasesResult {
                context: ctx,
                namespace: ns,
                result: res,
            });
        });
    }

    pub fn handle_helm_releases_result(
        &mut self,
        context: &str,
        namespace: &str,
        result: Result<Vec<srelens_kube::helm::HelmReleaseSummary>, String>,
    ) {
        let parked = self.release_helm_guard(context);
        let shown_ns = self.namespace_for_context(context).map(str::to_owned);
        if let Some((ActiveView::Helm(helm), _, _)) = self.pane_for_context(context) {
            if shown_ns.as_deref() == Some(namespace) {
                match result {
                    Ok(summaries) => {
                        helm.set_releases(summaries.into_iter().map(Into::into).collect())
                    }
                    Err(err) => helm.set_error(err),
                }
                return;
            }
        }
        // An answer the focused list cannot use held its guard while it was
        // out, so ask again now. The parked pane's answers ask nothing of it.
        if !parked && matches!(self.active_view, ActiveView::Helm(_)) {
            self.refresh_helm_releases();
        }
    }

    /// A Helm answer ends the fetch of the pane that asked, and only that
    /// one: one fetch at a time is per pane (#1097). Says whether that was
    /// the parked pane. An answer for a cluster no pane shows frees nothing:
    /// switching cluster freed the guard already.
    fn release_helm_guard(&mut self, context: &str) -> bool {
        if self.active_context == context {
            self.helm_refreshing = false;
            return false;
        }
        match self
            .mux_state
            .as_mut()
            .and_then(|mux| mux.inactive_pane.as_mut())
        {
            Some(pane) if pane.context == context => {
                pane.helm_refreshing = false;
                true
            }
            _ => false,
        }
    }

    pub fn open_helm_detail(
        &mut self,
        name: String,
        namespace: String,
        initial_tab: HelmDetailTab,
    ) {
        let mut detail_state = HelmDetailViewState::new(name.clone(), namespace.clone());
        detail_state.set_tab(initial_tab);
        self.fetch_helm_detail(self.active_context.clone(), namespace, name, None);

        let old_view =
            std::mem::replace(&mut self.active_view, ActiveView::HelmDetail(detail_state));
        self.nav_stack.push(old_view);
    }

    pub fn reload_helm_detail(&mut self, name: &str, namespace: &str) {
        if let ActiveView::HelmDetail(detail) = &mut self.active_view {
            detail.is_loading = true;
            detail.error = None;
        }
        self.fetch_helm_detail(
            self.active_context.clone(),
            namespace.to_string(),
            name.to_string(),
            None,
        );
    }

    pub fn refresh_helm_detail_silent(&mut self, name: &str, namespace: &str) {
        if self.helm_refreshing {
            return;
        }
        self.helm_refreshing = true;
        self.fetch_helm_detail(
            self.active_context.clone(),
            namespace.to_string(),
            name.to_string(),
            None,
        );
    }

    /// Ask `ctx` for release `name` in `namespace`: its latest revision, or
    /// `revision`. The reply names all of them.
    fn fetch_helm_detail(
        &self,
        ctx: String,
        namespace: String,
        name: String,
        revision: Option<i64>,
    ) {
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = srelens_kube::helm::fetch_helm_release_detail(
                &cache, &ctx, &namespace, &name, revision,
            )
            .await;
            let _ = event_tx.send(crate::event::AppEvent::HelmDetailResult {
                context: ctx,
                namespace,
                name,
                revision,
                result: res,
            });
        });
    }

    pub fn handle_helm_detail_result(
        &mut self,
        context: &str,
        namespace: &str,
        name: &str,
        revision: Option<i64>,
        result: Result<srelens_kube::helm::HelmReleaseDetail, String>,
    ) {
        self.release_helm_guard(context);
        let mut previous = None;
        // The focused pane's release, or the parked pane's (#1097).
        if let Some((ActiveView::HelmDetail(detail), _, _)) = self.pane_for_context(context) {
            if detail.namespace == namespace && detail.release_name == name {
                match result {
                    Ok(rel_detail) => {
                        if let Some(rev) = revision {
                            if let Some(curr) = &detail.detail {
                                if curr.revision.saturating_sub(1) == rev {
                                    detail.set_previous_detail(rel_detail);
                                    return;
                                }
                            }
                        }
                        let curr_rev = rel_detail.revision;
                        detail.set_detail(rel_detail);

                        if curr_rev > 1 && detail.previous_detail.is_none() {
                            previous = Some(curr_rev - 1);
                        }
                    }
                    Err(err) => {
                        if revision.is_none() {
                            detail.set_error(err);
                        }
                    }
                }
            }
        }
        // From the cluster that answered, which may be the parked pane's.
        if let Some(rev) = previous {
            self.fetch_helm_detail(
                context.to_string(),
                namespace.to_string(),
                name.to_string(),
                Some(rev),
            );
        }
    }

    pub fn refresh_argo_applications(&mut self) {
        self.refresh_argo_applications_ext(false);
    }

    pub fn refresh_argo_applications_ext(&mut self, force_refresh: bool) {
        if self.argo_refreshing {
            return;
        }
        self.argo_refreshing = true;
        if force_refresh {
            srelens_kube::argo::invalidate_argo_applications_cache();
            srelens_kube::argo::invalidate_argo_cluster_mapping_cache();
            srelens_kube::argo::invalidate_argo_disk_cache(&self.active_context);
            if let Some(hub) = self.tui_config.resolved_argo_hub_context() {
                srelens_kube::argo::invalidate_argo_disk_cache(&hub);
                srelens_kube::argo::invalidate_argo_disk_cache(&format!("hub-{}", hub));
            }
        }
        self.argo_snapshots
            .entry(self.active_context.clone())
            .or_default()
            .attempted_at = Some(Instant::now());
        if let Some(hub) = self.tui_config.resolved_argo_hub_context() {
            self.argo_snapshots.entry(hub).or_default().attempted_at = Some(Instant::now());
        }
        if let ActiveView::Argo(argo) = &mut self.active_view {
            if argo.applications.is_empty() {
                argo.is_loading = true;
            }
            argo.error = None;
        }
        let current_context = self.active_context.clone();
        let current_cluster_name = self.cluster_name.clone();
        // Do not restrict cluster-level ArgoCD application listings by Pod active_namespace,
        // which causes applications to vanish whenever viewing non-default namespaces
        // or switching to contexts with a default namespace configured in kubeconfig.
        let target_ns: Option<String> = None;

        let hub_context = self.tui_config.resolved_argo_hub_context();
        let hub_kubeconfig = self.tui_config.resolved_argo_hub_kubeconfig();

        let current_server_url = self
            .contexts
            .iter()
            .find(|c| c.name == current_context)
            .map(|c| c.server.clone());

        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        let hub_ctx_clone = hub_context.clone();

        let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel::<
            srelens_kube::argo::ArgoApplicationsFetchResult,
        >();
        let event_tx_stream = event_tx.clone();
        let stream_context = current_context.clone();
        let stream_hub = hub_context.clone();

        tokio::spawn(async move {
            while let Some(chunk) = chunk_rx.recv().await {
                let is_remote = chunk.is_remote_hub;
                let _ = event_tx_stream.send(crate::event::AppEvent::ArgoApplicationsChunk {
                    context: stream_context.clone(),
                    is_remote_hub: is_remote,
                    hub_context: if is_remote { stream_hub.clone() } else { None },
                    chunk,
                });
            }
        });

        tokio::spawn(async move {
            if let Some(ref path) = hub_kubeconfig {
                cache.ensure_paths(vec![path.clone()]).await;
            }

            let res = srelens_kube::argo::fetch_argo_applications_cached_stream(
                &cache,
                &current_context,
                Some(&current_cluster_name),
                current_server_url.as_deref(),
                hub_ctx_clone.as_deref(),
                target_ns.as_deref(),
                true,
                force_refresh,
                Some(chunk_tx),
            )
            .await;

            match res {
                Ok(fetch_res) => {
                    let is_remote = fetch_res.is_remote_hub;
                    let _ = event_tx.send(crate::event::AppEvent::ArgoApplicationsResult {
                        context: current_context,
                        is_remote_hub: is_remote,
                        hub_context: if is_remote { hub_ctx_clone } else { None },
                        result: Ok(fetch_res),
                    });
                }
                Err(e) => {
                    let _ = event_tx.send(crate::event::AppEvent::ArgoApplicationsResult {
                        context: current_context,
                        is_remote_hub: false,
                        hub_context: None,
                        result: Err(e),
                    });
                }
            }
        });
    }

    pub fn handle_argo_applications_chunk(
        &mut self,
        context: &str,
        _is_remote_hub: bool,
        hub_context: Option<String>,
        chunk: srelens_kube::argo::ArgoApplicationsFetchResult,
    ) {
        let snap_hub = if chunk.is_remote_hub {
            hub_context.clone()
        } else {
            None
        };
        self.argo_snapshots
            .entry(context.to_string())
            .or_default()
            .apply_chunk(chunk.clone(), snap_hub);
        if !self.argo_refreshing {
            return;
        }
        if let ActiveView::Argo(argo) = &mut self.active_view {
            if self.active_context == context {
                let effective_hub = if chunk.is_remote_hub {
                    hub_context
                } else {
                    None
                };
                argo.is_streaming = true;
                argo.set_applications(
                    chunk.filtered_apps,
                    chunk.all_apps,
                    chunk.is_remote_hub,
                    effective_hub,
                );
            } else if chunk.is_remote_hub
                && self.tui_config.resolved_argo_hub_context().as_deref() == hub_context.as_deref()
            {
                let filtered = srelens_kube::argo::filter_hub_apps_for_spoke_context(
                    &chunk.all_apps,
                    &self.active_context,
                    hub_context.as_deref(),
                );
                argo.is_streaming = true;
                argo.set_applications(filtered, chunk.all_apps, chunk.is_remote_hub, hub_context);
            }
        }
    }

    pub fn handle_argo_applications_result(
        &mut self,
        context: &str,
        _is_remote_hub: bool,
        hub_context: Option<String>,
        result: Result<srelens_kube::argo::ArgoApplicationsFetchResult, String>,
    ) {
        self.argo_refreshing = false;
        let snap_hub = match &result {
            Ok(r) if r.is_remote_hub => hub_context.clone(),
            _ => None,
        };
        let snap = self.argo_snapshots.entry(context.to_string()).or_default();
        let before = (snap.complete, snap.fetched_at);
        snap.apply_result(result.clone(), snap_hub);
        if (snap.complete, snap.fetched_at) != before {
            self.rematch_changed(context);
        }

        if let Ok(fetch_res) = &result {
            if fetch_res.is_remote_hub {
                if let Some(ref hub) = hub_context {
                    let hub_snap = self.argo_snapshots.entry(hub.clone()).or_default();
                    hub_snap.apply_result(
                        Ok(srelens_kube::argo::ArgoApplicationsFetchResult {
                            all_apps: fetch_res.all_apps.clone(),
                            filtered_apps: fetch_res.all_apps.clone(),
                            is_remote_hub: false,
                            truncated: fetch_res.truncated,
                            fetched_at: fetch_res.fetched_at,
                        }),
                        None,
                    );
                }
            }
        }

        if let ActiveView::Argo(argo) = &mut self.active_view {
            argo.is_streaming = false;
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);

            if self.active_context == context {
                match result {
                    Ok(fetch_res) => {
                        let effective_hub = if fetch_res.is_remote_hub {
                            hub_context
                        } else {
                            None
                        };
                        argo.set_applications(
                            fetch_res.filtered_apps,
                            fetch_res.all_apps,
                            fetch_res.is_remote_hub,
                            effective_hub,
                        );
                        argo.fetched_at = fetch_res.fetched_at.or(Some(now_secs));
                    }
                    Err(err) => {
                        if argo.applications.is_empty() {
                            argo.set_error(err);
                        } else {
                            argo.is_loading = false;
                            self.set_toast(
                                format!("ArgoCD refresh failed: {}", err),
                                Theme::status_error(),
                            );
                        }
                    }
                }
            } else if let Ok(fetch_res) = result {
                let same_hub = fetch_res.is_remote_hub
                    && self.tui_config.resolved_argo_hub_context().as_deref()
                        == hub_context.as_deref();
                if same_hub {
                    let filtered = srelens_kube::argo::filter_hub_apps_for_spoke_context(
                        &fetch_res.all_apps,
                        &self.active_context,
                        hub_context.as_deref(),
                    );
                    let active_snap = self
                        .argo_snapshots
                        .entry(self.active_context.clone())
                        .or_default();
                    let active_result = srelens_kube::argo::ArgoApplicationsFetchResult {
                        all_apps: fetch_res.all_apps.clone(),
                        filtered_apps: filtered.clone(),
                        is_remote_hub: true,
                        truncated: fetch_res.truncated,
                        fetched_at: fetch_res.fetched_at,
                    };
                    active_snap.apply_result(Ok(active_result), hub_context.clone());

                    argo.set_applications(filtered, fetch_res.all_apps, true, hub_context);
                    argo.fetched_at = fetch_res.fetched_at.or(Some(now_secs));
                } else {
                    self.refresh_argo_applications();
                }
            } else {
                self.refresh_argo_applications();
            }
        }
    }

    pub fn open_argo_detail(
        &mut self,
        app: srelens_kube::argo::ArgoApplication,
        hub_context: Option<String>,
    ) {
        let hub_ctx = hub_context.clone();
        let hub_kubeconfig = if hub_ctx.is_some() {
            self.tui_config.resolved_argo_hub_kubeconfig()
        } else {
            None
        };

        let mut detail_state = argo_detail_view::ArgoDetailViewState::new(
            app.name.clone(),
            app.namespace.clone(),
            hub_ctx.clone(),
        );
        detail_state.set_application(app.clone());

        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        let query_ctx = hub_ctx
            .as_deref()
            .unwrap_or(&self.active_context)
            .to_string();
        let app_name = app.name.clone();
        let app_ns = app.namespace.clone();

        tokio::spawn(async move {
            if let Some(ref path) = hub_kubeconfig {
                cache.ensure_paths(vec![path.clone()]).await;
            }
            let res = srelens_kube::argo::fetch_argo_application_detail(
                &cache, &query_ctx, &app_name, &app_ns,
            )
            .await;
            let _ = event_tx.send(crate::event::AppEvent::ArgoDetailResult {
                context: query_ctx,
                namespace: app_ns,
                name: app_name,
                result: res,
            });
        });

        let old_view =
            std::mem::replace(&mut self.active_view, ActiveView::ArgoDetail(detail_state));
        self.nav_stack.push(old_view);
    }

    pub fn reload_argo_detail(&mut self, name: &str, namespace: &str) {
        let hub_ctx = if let ActiveView::ArgoDetail(detail) = &mut self.active_view {
            detail.is_loading = true;
            detail.error = None;
            detail.hub_context.clone()
        } else {
            None
        };
        let hub_kubeconfig = if hub_ctx.is_some() {
            self.tui_config.resolved_argo_hub_kubeconfig()
        } else {
            None
        };
        let query_ctx = hub_ctx
            .as_deref()
            .unwrap_or(&self.active_context)
            .to_string();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        let name_c = name.to_string();
        let ns_c = namespace.to_string();

        tokio::spawn(async move {
            if let Some(ref path) = hub_kubeconfig {
                cache.ensure_paths(vec![path.clone()]).await;
            }
            let res = srelens_kube::argo::fetch_argo_application_detail(
                &cache, &query_ctx, &name_c, &ns_c,
            )
            .await;
            let _ = event_tx.send(crate::event::AppEvent::ArgoDetailResult {
                context: query_ctx,
                namespace: ns_c,
                name: name_c,
                result: res,
            });
        });
    }

    pub fn refresh_argo_detail_silent(&mut self, name: &str, namespace: &str) {
        if self.argo_refreshing {
            return;
        }
        self.argo_refreshing = true;
        let hub_ctx = if let ActiveView::ArgoDetail(detail) = &self.active_view {
            detail.hub_context.clone()
        } else {
            self.argo_refreshing = false;
            return;
        };
        let hub_kubeconfig = if hub_ctx.is_some() {
            self.tui_config.resolved_argo_hub_kubeconfig()
        } else {
            None
        };
        let query_ctx = hub_ctx
            .as_deref()
            .unwrap_or(&self.active_context)
            .to_string();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        let name_c = name.to_string();
        let ns_c = namespace.to_string();

        tokio::spawn(async move {
            if let Some(ref path) = hub_kubeconfig {
                cache.ensure_paths(vec![path.clone()]).await;
            }
            let res = srelens_kube::argo::fetch_argo_application_detail(
                &cache, &query_ctx, &name_c, &ns_c,
            )
            .await;
            let _ = event_tx.send(crate::event::AppEvent::ArgoDetailResult {
                context: query_ctx,
                namespace: ns_c,
                name: name_c,
                result: res,
            });
        });
    }

    pub fn handle_argo_detail_result(
        &mut self,
        context: &str,
        namespace: &str,
        name: &str,
        result: Result<srelens_kube::argo::ArgoApplication, String>,
    ) {
        self.argo_refreshing = false;
        if let ActiveView::ArgoDetail(detail) = &mut self.active_view {
            let expected_ctx = detail
                .hub_context
                .as_deref()
                .unwrap_or(&self.active_context);
            if expected_ctx == context
                && detail.app_namespace == namespace
                && detail.app_name == name
            {
                match result {
                    Ok(app) => detail.set_application(app),
                    Err(err) => detail.set_error(err),
                }
            }
        }
    }

    pub fn trigger_argo_hard_refresh(&mut self, name: &str, namespace: &str) {
        let hub_ctx = match &self.active_view {
            ActiveView::Argo(argo) => argo.hub_context_name.clone(),
            ActiveView::ArgoDetail(detail) => detail.hub_context.clone(),
            _ => None,
        };
        let hub_kubeconfig = if hub_ctx.is_some() {
            self.tui_config.resolved_argo_hub_kubeconfig()
        } else {
            None
        };
        let query_ctx = hub_ctx
            .as_deref()
            .unwrap_or(&self.active_context)
            .to_string();
        let cache = self.client_cache.clone();
        let event_tx = self.event_tx.clone();
        let name_c = name.to_string();
        let ns_c = namespace.to_string();

        tokio::spawn(async move {
            if let Some(ref path) = hub_kubeconfig {
                cache.ensure_paths(vec![path.clone()]).await;
            }
            let res =
                srelens_kube::argo::trigger_argo_hard_refresh(&cache, &query_ctx, &name_c, &ns_c)
                    .await;
            let action = format!("Hard Refresh '{}'", name_c);
            let _ = event_tx.send(crate::event::AppEvent::ArgoActionResult {
                action,
                result: res.map(|_| format!("Hard refresh initiated for '{}'", name_c)),
            });
        });
    }

    pub fn handle_argo_action_result(&mut self, action: &str, result: Result<String, String>) {
        // A write refused because the Application changed since it was
        // reviewed reloads it too, so "refresh and try again" has something
        // current to try again on.
        let reload = match &result {
            Ok(_) => true,
            Err(err) => srelens_kube::argo::is_stale_review(err),
        };
        match result {
            Ok(msg) => self.set_toast(format!("✓ {}", msg), Theme::status_ok()),
            Err(err) => self.set_toast(
                format!("⚠ {} failed: {}", action, err),
                Theme::status_error(),
            ),
        }
        if reload {
            match &self.active_view {
                ActiveView::Argo(_) => self.refresh_argo_applications_ext(true),
                ActiveView::ArgoDetail(d) => {
                    let name = d.app_name.clone();
                    let ns = d.app_namespace.clone();
                    self.reload_argo_detail(&name, &ns);
                }
                _ => {}
            }
        }
    }

    pub fn open_action_palette(&mut self, kind: String, name: String, namespace: Option<String>) {
        use crate::ui::dialogs::{QuickActionId, QuickActionItem};

        let kind_lower = kind.to_lowercase();
        let actions = match kind_lower.as_str() {
            "pod" | "pods" => {
                let mut acts = vec![
                    QuickActionItem {
                        id: QuickActionId::AskAi,
                        key_hint: "ai".to_string(),
                        title: "🤖 Ask AI Assistant about this Pod".to_string(),
                        description: "Inspect pod status, errors, exit codes & recent events"
                            .to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::PlaybookCrashLoop,
                        key_hint: "/crashloop".to_string(),
                        title: "⚡ AI Triage CrashLoopBackOff".to_string(),
                        description:
                            "Fetch previous container logs, termination exit codes & recent events"
                                .to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::PlaybookPending,
                        key_hint: "/pending".to_string(),
                        title: "⚡ AI Diagnose Pending / Unschedulable".to_string(),
                        description:
                            "Analyze scheduling taints, node affinities, and PVC constraints"
                                .to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::PlaybookOom,
                        key_hint: "/oom".to_string(),
                        title: "⚡ AI Diagnose OOMKilled".to_string(),
                        description: "Inspect memory limits, usage peaks, and OOM terminations"
                            .to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::RelationshipTree,
                        key_hint: "t".to_string(),
                        title: "🌳 Resource Relationship Tree".to_string(),
                        description:
                            "Trace owner Deployment/ReplicaSet, Service, ConfigMaps & PVCs"
                                .to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::ViewLogs,
                        key_hint: "l".to_string(),
                        title: "📋 View Live Logs".to_string(),
                        description: "Stream logs from pod containers with tailing".to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::OpenShell,
                        key_hint: "s".to_string(),
                        title: "🐚 Open Shell".to_string(),
                        description: "Attach interactive terminal session inside container"
                            .to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::PortForward,
                        key_hint: "f".to_string(),
                        title: "🔌 Port Forward".to_string(),
                        description: "Forward local port to pod container".to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::Describe,
                        key_hint: "d".to_string(),
                        title: "📄 Describe Pod".to_string(),
                        description: "Formatted Kubernetes describe output & events".to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::ViewYaml,
                        key_hint: "y".to_string(),
                        title: "📝 View YAML".to_string(),
                        description: "Inspect live Kubernetes YAML manifest".to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::EditYaml,
                        key_hint: "e".to_string(),
                        title: "✏️  Edit YAML".to_string(),
                        description: "Open in external editor with server-side apply".to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::Delete,
                        key_hint: "del".to_string(),
                        title: "🗑️  Delete Pod".to_string(),
                        description: "Gracefully delete pod from the cluster".to_string(),
                    },
                ];

                let has_active_pf = !self
                    .active_forwards_for("Pod", namespace.as_deref().unwrap_or(""), &name)
                    .is_empty();
                if has_active_pf {
                    if let Some(pos) = acts.iter().position(|a| a.id == QuickActionId::PortForward)
                    {
                        acts.insert(
                            pos + 1,
                            QuickActionItem {
                                id: QuickActionId::StopPortForward,
                                key_hint: "F".to_string(),
                                title: "⏹ Close Active Port Forward".to_string(),
                                description: "Terminate running port forward tunnel for this pod"
                                    .to_string(),
                            },
                        );
                    }
                }

                acts
            }
            "deployment" | "deployments" | "statefulset" | "statefulsets" | "daemonset"
            | "daemonsets" => vec![
                QuickActionItem {
                    id: QuickActionId::AskAi,
                    key_hint: "ai".to_string(),
                    title: format!("🤖 Ask AI Assistant about this {}", kind),
                    description: "Analyze workload health, failing replicas & recent events"
                        .to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::PlaybookRollout,
                    key_hint: "/rollout".to_string(),
                    title: "⚡ AI Diagnose Stalled Rollout".to_string(),
                    description:
                        "Examine rollout progression, updated vs available replicas & blockers"
                            .to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::RelationshipTree,
                    key_hint: "t".to_string(),
                    title: "🌳 Resource Relationship Tree".to_string(),
                    description: "Map Workload -> ReplicaSets -> Pods -> Services".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::RolloutRestart,
                    key_hint: "r".to_string(),
                    title: "🔄 Rollout Restart".to_string(),
                    description: "Trigger zero-downtime rolling restart".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::Scale,
                    key_hint: "scale".to_string(),
                    title: "⚖️  Scale Workload".to_string(),
                    description: "Adjust replica count inline".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::JumpToPods,
                    key_hint: "pods".to_string(),
                    title: "📦 View Pods of this Workload".to_string(),
                    description: "Navigate to pods matching this workload".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::ViewLogs,
                    key_hint: "l".to_string(),
                    title: "📋 Aggregated Logs".to_string(),
                    description: "Stream logs from workload pods".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::Describe,
                    key_hint: "d".to_string(),
                    title: "📄 Describe Workload".to_string(),
                    description: "Formatted workload describe output".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::ViewYaml,
                    key_hint: "y".to_string(),
                    title: "📝 View YAML".to_string(),
                    description: "Inspect live Kubernetes YAML manifest".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::EditYaml,
                    key_hint: "e".to_string(),
                    title: "✏️  Edit YAML".to_string(),
                    description: "Edit workload in external editor".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::Delete,
                    key_hint: "del".to_string(),
                    title: "🗑️  Delete Workload".to_string(),
                    description: "Delete workload resource from the cluster".to_string(),
                },
            ],
            "service" | "services" => {
                let mut acts = vec![
                    QuickActionItem {
                        id: QuickActionId::RelationshipTree,
                        key_hint: "t".to_string(),
                        title: "🌳 Resource Relationship Tree".to_string(),
                        description: "View Service -> Ingress -> Endpoints -> Pods".to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::PlaybookEndpoints,
                        key_hint: "/endpoints".to_string(),
                        title: "⚡ AI Triage Missing Endpoints".to_string(),
                        description: "Check selector matching, readiness probes, and backend pods"
                            .to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::JumpToPods,
                        key_hint: "pods".to_string(),
                        title: "🎯 Jump to Backend Pods".to_string(),
                        description: "Navigate to pods matching this service's selector"
                            .to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::PortForward,
                        key_hint: "f".to_string(),
                        title: "🔌 Port Forward".to_string(),
                        description: "Forward local port to service".to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::Describe,
                        key_hint: "d".to_string(),
                        title: "📄 Describe Service".to_string(),
                        description: "Inspect service ports, endpoints & selectors".to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::ViewYaml,
                        key_hint: "y".to_string(),
                        title: "📝 View YAML".to_string(),
                        description: "Inspect live Kubernetes YAML manifest".to_string(),
                    },
                    QuickActionItem {
                        id: QuickActionId::Delete,
                        key_hint: "del".to_string(),
                        title: "🗑️  Delete Service".to_string(),
                        description: "Delete service from the cluster".to_string(),
                    },
                ];

                let has_active_pf = !self
                    .active_forwards_for("Service", namespace.as_deref().unwrap_or(""), &name)
                    .is_empty();
                if has_active_pf {
                    if let Some(pos) = acts.iter().position(|a| a.id == QuickActionId::PortForward)
                    {
                        acts.insert(
                            pos + 1,
                            QuickActionItem {
                                id: QuickActionId::StopPortForward,
                                key_hint: "F".to_string(),
                                title: "⏹ Close Active Port Forward".to_string(),
                                description:
                                    "Terminate running port forward tunnel for this service"
                                        .to_string(),
                            },
                        );
                    }
                }

                acts
            }
            "ingress" | "ingresses" => vec![
                QuickActionItem {
                    id: QuickActionId::RelationshipTree,
                    key_hint: "t".to_string(),
                    title: "🌳 Resource Relationship Tree".to_string(),
                    description: "View Ingress -> Upstream Services -> Pods".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::Describe,
                    key_hint: "d".to_string(),
                    title: "📄 Describe Ingress".to_string(),
                    description: "Inspect hosts, TLS certificates & backend rules".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::ViewYaml,
                    key_hint: "y".to_string(),
                    title: "📝 View YAML".to_string(),
                    description: "Inspect live Kubernetes YAML manifest".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::Delete,
                    key_hint: "del".to_string(),
                    title: "🗑️  Delete Ingress".to_string(),
                    description: "Delete ingress from the cluster".to_string(),
                },
            ],
            "node" | "nodes" => vec![
                QuickActionItem {
                    id: QuickActionId::InspectNode,
                    key_hint: "i".to_string(),
                    title: "🔍 Deep Node & GPU Inspector".to_string(),
                    description: "Hardware capacity, GPU cards, VRAM & scheduled pods".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::PlaybookNodePressure,
                    key_hint: "/nodepressure".to_string(),
                    title: "⚡ AI Triage Node Pressure & Health".to_string(),
                    description:
                        "Analyze Memory/Disk pressure conditions, kubelet health & pod evictions"
                            .to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::RelationshipTree,
                    key_hint: "t".to_string(),
                    title: "🌳 Resource Tree".to_string(),
                    description: "View all Pods running on this Node".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::JumpToPods,
                    key_hint: "pods".to_string(),
                    title: "📦 View Pods on this Node".to_string(),
                    description: "Filter pod table to pods on this node".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::NodeSsh,
                    key_hint: "S".to_string(),
                    title: "🔑 SSH into Node (Host OS)".to_string(),
                    description: "Direct SSH connection to host OS (works when kubelet is down)"
                        .to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::OpenShell,
                    key_hint: "s".to_string(),
                    title: "🐚 Privileged Node Shell".to_string(),
                    description: "Launch root debug container on node".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::Describe,
                    key_hint: "d".to_string(),
                    title: "📄 Describe Node".to_string(),
                    description: "Inspect node capacity, taints & conditions".to_string(),
                },
            ],
            "application" | "applications" | "argocd" => vec![
                QuickActionItem {
                    id: QuickActionId::AskAi,
                    key_hint: "ai".to_string(),
                    title: "🤖 Ask AI Assistant about this Application".to_string(),
                    description: "Analyze sync status, health, drift and recommended fixes"
                        .to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::PlaybookArgoProgressing,
                    key_hint: "/argo".to_string(),
                    title: "⚡ AI Diagnose Progressing / Stuck Sync / Degraded".to_string(),
                    description:
                        "Diagnose why application is stuck progressing, failing sync or degraded"
                            .to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::ArgoSync,
                    key_hint: "s".to_string(),
                    title: "🔄 Trigger Sync".to_string(),
                    description: "Trigger ArgoCD application synchronization".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::ArgoRefresh,
                    key_hint: "R".to_string(),
                    title: "⚡ Hard Refresh".to_string(),
                    description: "Force controller to re-evaluate Git & cluster state".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::ArgoOpenGit,
                    key_hint: "g".to_string(),
                    title: "🌐 Open Git Repository".to_string(),
                    description: "Open target Git repository and revision in browser".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::RelationshipTree,
                    key_hint: "t".to_string(),
                    title: "🌳 Resource Relationship Tree".to_string(),
                    description: "Trace managed cluster resources generated by this application"
                        .to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::Describe,
                    key_hint: "d".to_string(),
                    title: "📄 Describe Application".to_string(),
                    description: "Inspect formatted Application CR describe details and conditions"
                        .to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::ViewYaml,
                    key_hint: "y".to_string(),
                    title: "📝 View Application YAML".to_string(),
                    description: "Inspect live Kubernetes Application YAML manifest".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::Delete,
                    key_hint: "del".to_string(),
                    title: "🗑️  Delete Application".to_string(),
                    description: "Delete ArgoCD application from the cluster".to_string(),
                },
            ],
            _ => vec![
                QuickActionItem {
                    id: QuickActionId::AskAi,
                    key_hint: "ai".to_string(),
                    title: "🤖 Ask AI Assistant".to_string(),
                    description: "Troubleshoot and explain this resource".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::RelationshipTree,
                    key_hint: "t".to_string(),
                    title: "🌳 Resource Relationship Tree".to_string(),
                    description: "Trace ownerReferences and linked resources".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::Describe,
                    key_hint: "d".to_string(),
                    title: "📄 Describe".to_string(),
                    description: "Inspect formatted Kubernetes describe details".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::ViewYaml,
                    key_hint: "y".to_string(),
                    title: "📝 View YAML".to_string(),
                    description: "Inspect live Kubernetes YAML manifest".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::EditYaml,
                    key_hint: "e".to_string(),
                    title: "✏️  Edit YAML".to_string(),
                    description: "Edit manifest in external editor".to_string(),
                },
                QuickActionItem {
                    id: QuickActionId::Delete,
                    key_hint: "del".to_string(),
                    title: "🗑️  Delete".to_string(),
                    description: "Delete this resource from the cluster".to_string(),
                },
            ],
        };

        self.modal = Some(Modal::ActionPalette {
            resource_kind: kind,
            resource_name: name,
            namespace,
            actions,
            selected_idx: 0,
            filter: String::new(),
        });
    }

    pub async fn execute_action_palette(&mut self) {
        if let Some(Modal::ActionPalette {
            resource_kind,
            resource_name,
            namespace,
            actions,
            selected_idx,
            filter,
        }) = self.modal.take()
        {
            let lower_filter = filter.to_lowercase();
            let filtered: Vec<&crate::ui::dialogs::QuickActionItem> = actions
                .iter()
                .filter(|a| {
                    if lower_filter.is_empty() {
                        true
                    } else {
                        a.title.to_lowercase().contains(&lower_filter)
                            || a.key_hint.to_lowercase().contains(&lower_filter)
                            || a.description.to_lowercase().contains(&lower_filter)
                    }
                })
                .collect();

            if let Some(chosen) = filtered.get(selected_idx) {
                use crate::ui::dialogs::QuickActionId;
                match chosen.id {
                    QuickActionId::AskAi => {
                        let prompt = if resource_kind.eq_ignore_ascii_case("application")
                            || resource_kind.eq_ignore_ascii_case("applications")
                        {
                            let app_opt = if let ActiveView::Argo(ref argo) = self.active_view {
                                argo.applications
                                    .iter()
                                    .find(|a| a.name == resource_name)
                                    .cloned()
                            } else if let ActiveView::ArgoDetail(ref detail) = self.active_view {
                                detail.application.clone()
                            } else {
                                None
                            };

                            if let Some(app) = app_opt {
                                let dest = if !app.destination_name.is_empty() {
                                    &app.destination_name
                                } else if !app.destination_server.is_empty() {
                                    &app.destination_server
                                } else {
                                    "-"
                                };
                                let dest_ns = if app.destination_namespace.is_empty() {
                                    "(cluster-scoped)"
                                } else {
                                    &app.destination_namespace
                                };
                                let mut details = vec![
                                    format!("Destination: {} / {}", dest, dest_ns),
                                    format!(
                                        "Sync: {}",
                                        if app.sync_status.is_empty() {
                                            "Unknown"
                                        } else {
                                            &app.sync_status
                                        }
                                    ),
                                    format!(
                                        "Health: {}",
                                        if app.health_status.is_empty() {
                                            "Unknown"
                                        } else {
                                            &app.health_status
                                        }
                                    ),
                                ];
                                if !app.health_message.is_empty() {
                                    details.push(format!("Health Message: {}", app.health_message));
                                }
                                if !app.operation_message.is_empty() {
                                    details.push(format!(
                                        "Operation Message: {}",
                                        app.operation_message
                                    ));
                                }
                                let unhealthy: Vec<String> = app
                                    .resources
                                    .iter()
                                    .filter(|r| r.health != "Healthy" && !r.health.is_empty())
                                    .map(|r| {
                                        if r.message.is_empty() {
                                            format!("{}/{} [{}]", r.kind, r.name, r.health)
                                        } else {
                                            format!(
                                                "{}/{} [{} - {}]",
                                                r.kind, r.name, r.health, r.message
                                            )
                                        }
                                    })
                                    .collect();
                                if !unhealthy.is_empty() {
                                    details.push(format!(
                                        "Stuck/Unhealthy Resources: {}",
                                        unhealthy.join("; ")
                                    ));
                                }

                                format!(
                                    "Investigate ArgoCD Application '{}' in namespace '{}' ({}): what is causing its current status, why are resources stuck or degraded, and what are the recommended steps to resolve it?",
                                    resource_name,
                                    namespace.as_deref().unwrap_or("argocd"),
                                    details.join(", ")
                                )
                            } else {
                                format!(
                                    "Investigate ArgoCD Application '{}' in namespace '{}': what is its current sync and health status, are there any errors, and what are the recommended fixes?",
                                    resource_name,
                                    namespace.as_deref().unwrap_or("argocd")
                                )
                            }
                        } else {
                            format!(
                                "Investigate {} '{}' in namespace '{}': what is its current health status, are there any errors, crash loops or restarts, and what are the recommended fixes?",
                                resource_kind,
                                resource_name,
                                namespace.as_deref().unwrap_or("default")
                            )
                        };
                        self.assistant_state.input = prompt;
                        let old = std::mem::replace(&mut self.active_view, ActiveView::Assistant);
                        self.nav_stack.push(old);
                    }
                    QuickActionId::PlaybookArgoProgressing => {
                        let app_opt = if let ActiveView::Argo(ref argo) = self.active_view {
                            argo.applications
                                .iter()
                                .find(|a| a.name == resource_name)
                                .cloned()
                        } else if let ActiveView::ArgoDetail(ref detail) = self.active_view {
                            detail.application.clone()
                        } else {
                            None
                        };

                        let prompt = if let Some(app) = app_opt {
                            let dest = if !app.destination_name.is_empty() {
                                &app.destination_name
                            } else if !app.destination_server.is_empty() {
                                &app.destination_server
                            } else {
                                "-"
                            };
                            let dest_ns = if app.destination_namespace.is_empty() {
                                "(cluster-scoped)"
                            } else {
                                &app.destination_namespace
                            };
                            let mut details = vec![
                                format!("Destination: {} / {}", dest, dest_ns),
                                format!(
                                    "Sync: {}",
                                    if app.sync_status.is_empty() {
                                        "Unknown"
                                    } else {
                                        &app.sync_status
                                    }
                                ),
                                format!(
                                    "Health: {}",
                                    if app.health_status.is_empty() {
                                        "Unknown"
                                    } else {
                                        &app.health_status
                                    }
                                ),
                            ];
                            if !app.health_message.is_empty() {
                                details.push(format!("Health Message: {}", app.health_message));
                            }
                            if !app.operation_message.is_empty() {
                                details
                                    .push(format!("Operation Message: {}", app.operation_message));
                            }
                            let unhealthy: Vec<String> = app
                                .resources
                                .iter()
                                .filter(|r| r.health != "Healthy" && !r.health.is_empty())
                                .map(|r| {
                                    if r.message.is_empty() {
                                        format!("{}/{} [{}]", r.kind, r.name, r.health)
                                    } else {
                                        format!(
                                            "{}/{} [{} - {}]",
                                            r.kind, r.name, r.health, r.message
                                        )
                                    }
                                })
                                .collect();
                            if !unhealthy.is_empty() {
                                details.push(format!(
                                    "Stuck/Unhealthy Resources: {}",
                                    unhealthy.join("; ")
                                ));
                            }

                            format!("/argo {} (Context: {})", resource_name, details.join(", "))
                        } else {
                            format!("/argo {}", resource_name)
                        };

                        self.assistant_state.input = prompt;
                        self.assistant_state.update_slash_suggestions();
                        let old = std::mem::replace(&mut self.active_view, ActiveView::Assistant);
                        self.nav_stack.push(old);
                    }
                    QuickActionId::ArgoSync => {
                        let ns = namespace.unwrap_or_else(|| "argocd".to_string());
                        // The sync is pinned to the Application as listed, so
                        // it is looked up by namespace and name; one that is
                        // not on screen has no reviewed identity to pin to.
                        let is_reviewed = |a: &&srelens_kube::argo::ArgoApplication| {
                            a.name == resource_name && a.namespace == ns
                        };
                        let (app_opt, hub_ctx) =
                            if let ActiveView::Argo(ref argo) = self.active_view {
                                (
                                    argo.applications
                                        .iter()
                                        .chain(argo.all_applications.iter())
                                        .find(is_reviewed)
                                        .cloned(),
                                    argo.hub_context_name.clone(),
                                )
                            } else if let ActiveView::ArgoDetail(ref detail) = self.active_view {
                                (
                                    detail.application.as_ref().filter(is_reviewed).cloned(),
                                    detail.hub_context.clone(),
                                )
                            } else {
                                (None, None)
                            };
                        let Some(app) = app_opt else {
                            self.set_toast(
                                format!(
                                    "⚠ Cannot sync '{}/{}': the Application is not loaded; refresh and try again",
                                    ns, resource_name
                                ),
                                Theme::status_error(),
                            );
                            return;
                        };
                        let query_ctx = hub_ctx
                            .as_deref()
                            .unwrap_or(&self.active_context)
                            .to_string();
                        let payload = argo_confirm_payload(
                            &query_ctx,
                            &app,
                            serde_json::json!({"prune": false, "dry_run": false}),
                        );
                        let hub_info = if query_ctx != self.active_context {
                            format!(" on hub cluster '{}'", query_ctx)
                        } else {
                            String::new()
                        };
                        self.modal = Some(Modal::Confirm {
                            title: format!("Sync ArgoCD Application [{}]", app.name),
                            message: format!(
                                "Trigger sync for '{}/{}'{hub_info}? (Prune: false)",
                                app.namespace, app.name
                            ),
                            action_name: format!("argo_sync:{}", payload),
                            is_destructive: false,
                        });
                    }
                    QuickActionId::ArgoRefresh => {
                        let ns = namespace.unwrap_or_else(|| "argocd".to_string());
                        self.set_toast(
                            format!("Triggering hard refresh for '{}'...", resource_name),
                            Theme::status_ok(),
                        );
                        self.trigger_argo_hard_refresh(&resource_name, &ns);
                    }
                    QuickActionId::ArgoOpenGit => {
                        let app_opt = if let ActiveView::Argo(ref argo) = self.active_view {
                            argo.applications
                                .iter()
                                .find(|a| a.name == resource_name)
                                .cloned()
                        } else if let ActiveView::ArgoDetail(ref detail) = self.active_view {
                            detail.application.clone()
                        } else {
                            None
                        };
                        if let Some(app) = app_opt {
                            if !app.repo_url.is_empty() {
                                match open_browser_url(&app.repo_url) {
                                    Ok(_) => self.set_toast(
                                        format!("Opened Git repo: {}", app.repo_url),
                                        Theme::status_ok(),
                                    ),
                                    Err(err) => self.set_toast(
                                        format!("Could not open browser: {}", err),
                                        Theme::status_error(),
                                    ),
                                }
                            } else {
                                self.set_toast(
                                    "Application has no repoURL configured".to_string(),
                                    Theme::status_warn(),
                                );
                            }
                        }
                    }
                    QuickActionId::PlaybookCrashLoop => {
                        self.assistant_state.input = format!("/crashloop {}", resource_name);
                        self.assistant_state.update_slash_suggestions();
                        let old = std::mem::replace(&mut self.active_view, ActiveView::Assistant);
                        self.nav_stack.push(old);
                    }
                    QuickActionId::PlaybookPending => {
                        self.assistant_state.input = format!("/pending {}", resource_name);
                        self.assistant_state.update_slash_suggestions();
                        let old = std::mem::replace(&mut self.active_view, ActiveView::Assistant);
                        self.nav_stack.push(old);
                    }
                    QuickActionId::PlaybookOom => {
                        self.assistant_state.input = format!("/oom {}", resource_name);
                        self.assistant_state.update_slash_suggestions();
                        let old = std::mem::replace(&mut self.active_view, ActiveView::Assistant);
                        self.nav_stack.push(old);
                    }
                    QuickActionId::PlaybookRollout => {
                        self.assistant_state.input = format!("/rollout {}", resource_name);
                        self.assistant_state.update_slash_suggestions();
                        let old = std::mem::replace(&mut self.active_view, ActiveView::Assistant);
                        self.nav_stack.push(old);
                    }
                    QuickActionId::PlaybookEndpoints => {
                        self.assistant_state.input = format!("/endpoints {}", resource_name);
                        self.assistant_state.update_slash_suggestions();
                        let old = std::mem::replace(&mut self.active_view, ActiveView::Assistant);
                        self.nav_stack.push(old);
                    }
                    QuickActionId::PlaybookNodePressure => {
                        self.assistant_state.input = format!("/nodepressure {}", resource_name);
                        self.assistant_state.update_slash_suggestions();
                        let old = std::mem::replace(&mut self.active_view, ActiveView::Assistant);
                        self.nav_stack.push(old);
                    }
                    QuickActionId::RelationshipTree => {
                        self.open_resource_tree(resource_kind, resource_name, namespace, None);
                    }
                    QuickActionId::ViewLogs => {
                        self.prompt_pod_logs(resource_name, namespace).await;
                    }
                    QuickActionId::OpenShell => {
                        if resource_kind.eq_ignore_ascii_case("node")
                            || resource_kind.eq_ignore_ascii_case("nodes")
                        {
                            self.requires_terminal_suspend = Some(SuspendAction::NodeShell {
                                node: resource_name,
                            });
                        } else {
                            let target_ns = namespace.clone().or_else(|| {
                                if self.active_namespace.is_empty() {
                                    None
                                } else {
                                    Some(self.active_namespace.clone())
                                }
                            });
                            self.prompt_pod_shell(resource_name, target_ns).await;
                        }
                    }
                    QuickActionId::NodeSsh => {
                        let destination = match &self.active_view {
                            ActiveView::Table(t) if t.kind == ResourceKind::Nodes => t
                                .selected_item()
                                .and_then(|item| {
                                    item.get("internalIp")
                                        .and_then(|v| v.as_str())
                                        .or_else(|| item.get("externalIp").and_then(|v| v.as_str()))
                                })
                                .unwrap_or(&resource_name)
                                .to_string(),
                            ActiveView::NodeInspector(inspector) => inspector
                                .details
                                .as_ref()
                                .and_then(|d| {
                                    d.internal_ip.clone().or_else(|| d.external_ip.clone())
                                })
                                .unwrap_or_else(|| resource_name.clone()),
                            _ => resource_name.clone(),
                        };
                        let cursor_pos = destination.chars().count();
                        self.modal = Some(Modal::NodeSsh {
                            node_name: resource_name,
                            destination_input: destination,
                            cursor_pos,
                        });
                    }
                    QuickActionId::PortForward => {
                        let ns = namespace.unwrap_or_else(|| self.active_namespace.clone());
                        let mut detected_port = None;
                        let target_kind = if resource_kind.eq_ignore_ascii_case("service") {
                            "Service"
                        } else {
                            "Pod"
                        }
                        .to_string();
                        if let Ok(client) = self.client_cache.get(&self.active_context).await {
                            if target_kind == "Service" {
                                let api: kube::Api<k8s_openapi::api::core::v1::Service> =
                                    kube::Api::namespaced(client, &ns);
                                if let Ok(svc) = api.get(&resource_name).await {
                                    if let Some(spec) = svc.spec {
                                        if let Some(ports) = spec.ports {
                                            if let Some(p) = ports.first() {
                                                detected_port = Some(p.port as u16);
                                            }
                                        }
                                    }
                                }
                            } else {
                                let api: kube::Api<k8s_openapi::api::core::v1::Pod> =
                                    kube::Api::namespaced(client, &ns);
                                if let Ok(pod) = api.get(&resource_name).await {
                                    if let Some(spec) = pod.spec {
                                        for container in spec.containers {
                                            if let Some(ports) = container.ports {
                                                if let Some(p) = ports.first() {
                                                    detected_port = Some(p.container_port as u16);
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        let target_port = detected_port.unwrap_or(8080);
                        self.modal = Some(Modal::PortForward {
                            pod_name: resource_name,
                            namespace: ns,
                            container_port: target_port,
                            local_port_input: target_port.to_string(),
                            kind: target_kind,
                        });
                    }
                    QuickActionId::StopPortForward => {
                        let ns = namespace.unwrap_or_else(|| self.active_namespace.clone());
                        let forwards =
                            self.active_forwards_for(&resource_kind, &ns, &resource_name);
                        let count = forwards.len();
                        for f in forwards {
                            self.forward_manager.stop(f.id);
                        }
                        self.sync_port_forwards();
                        if count > 0 {
                            self.set_toast(
                                format!(
                                    "✓ Closed {} active port forward(s) for {}",
                                    count, resource_name
                                ),
                                Theme::status_ok(),
                            );
                        } else {
                            self.set_toast(
                                "No active port forward to close".to_string(),
                                Theme::status_warn(),
                            );
                        }
                    }
                    QuickActionId::Describe => {
                        self.open_describe_view(resource_name, resource_kind, namespace)
                            .await;
                    }
                    QuickActionId::ViewYaml => {
                        self.open_yaml_view(resource_name, resource_kind, namespace)
                            .await;
                    }
                    QuickActionId::EditYaml => {
                        self.open_yaml_view(resource_name, resource_kind, namespace)
                            .await;
                        self.requires_terminal_suspend = Some(SuspendAction::EditYaml);
                    }
                    QuickActionId::RolloutRestart => {
                        let ns = namespace.unwrap_or_else(|| self.active_namespace.clone());
                        self.modal = Some(Modal::Confirm {
                            title: "Rollout Restart Workload".to_string(),
                            message: format!(
                                "Trigger zero-downtime rolling restart for {} '{}/{}'?",
                                resource_kind, ns, resource_name
                            ),
                            action_name: format!(
                                "restart:{}:{}:{}",
                                resource_kind, ns, resource_name
                            ),
                            is_destructive: false,
                        });
                    }
                    QuickActionId::Scale => {
                        let cur_replicas = 1;
                        self.modal = Some(Modal::Scale {
                            workload_name: resource_name,
                            current_replicas: cur_replicas,
                            input: cur_replicas.to_string(),
                        });
                    }
                    QuickActionId::JumpToPods => {
                        self.switch_view_to_kind(ResourceKind::Pods).await;
                        self.filter_buffer = resource_name.clone();
                        if let ActiveView::Table(table) = &mut self.active_view {
                            table.apply_filter(&resource_name);
                        }
                    }
                    QuickActionId::InspectNode => {
                        self.open_node_inspector(resource_name);
                    }
                    QuickActionId::CordonNode => {
                        self.set_toast(
                            format!("Cordoned node {}", resource_name),
                            Theme::status_ok(),
                        );
                    }
                    QuickActionId::DrainNode => {
                        self.set_toast(
                            format!("Draining node {}", resource_name),
                            Theme::status_warn(),
                        );
                    }
                    QuickActionId::Delete => {
                        let ns = namespace.unwrap_or_else(|| self.active_namespace.clone());
                        self.modal = Some(Modal::Confirm {
                            title: format!("Delete {}", resource_kind),
                            message: format!(
                                "Are you sure you want to permanently delete {} '{}/{}'?",
                                resource_kind, ns, resource_name
                            ),
                            action_name: format!(
                                "delete:{}:{}:{}",
                                resource_kind, ns, resource_name
                            ),
                            is_destructive: true,
                        });
                    }
                }
            }
        }
    }

    pub async fn execute_modal_confirm(&mut self, action_name: String) {
        if action_name == "close_mux" {
            self.close_mux_split();
            return;
        }

        if action_name.starts_with("bulk_delete:") {
            let payload = &action_name["bulk_delete:".len()..];
            if let Ok(targets) = serde_json::from_str::<Vec<(String, String, String)>>(payload) {
                let total = targets.len();
                let mut succeeded: Vec<(String, String)> = Vec::new();
                let mut fail_count = 0;
                let mut last_err = String::new();

                let ctx = self.active_context.clone();
                let cache = self.client_cache.clone();

                match cache.get(&ctx).await {
                    Ok(client) => {
                        for (kind, ns, name) in &targets {
                            let maybe_ar = if let Some((gvk, namespaced)) =
                                srelens_kube::manifest::gvk_for(kind)
                            {
                                Some((kube::core::ApiResource::from_gvk(&gvk), namespaced))
                            } else if let Some(crd) = self.crds.iter().find(|c| {
                                c.kind.eq_ignore_ascii_case(kind)
                                    || c.plural.eq_ignore_ascii_case(kind)
                            }) {
                                let api_version = if crd.group.is_empty() {
                                    crd.version.clone()
                                } else {
                                    format!("{}/{}", crd.group, crd.version)
                                };
                                Some((
                                    kube::core::ApiResource {
                                        group: crd.group.clone(),
                                        version: crd.version.clone(),
                                        api_version,
                                        kind: crd.kind.clone(),
                                        plural: crd.plural.clone(),
                                    },
                                    crd.namespaced,
                                ))
                            } else if kind.eq_ignore_ascii_case("application")
                                || kind.eq_ignore_ascii_case("applications")
                            {
                                Some((srelens_kube::argo::argo_application_resource(), true))
                            } else {
                                None
                            };

                            if let Some((ar, namespaced)) = maybe_ar {
                                let api: kube::Api<kube::core::DynamicObject> =
                                    if namespaced && !ns.is_empty() {
                                        kube::Api::namespaced_with(client.clone(), ns, &ar)
                                    } else {
                                        kube::Api::all_with(client.clone(), &ar)
                                    };

                                match api.delete(name, &kube::api::DeleteParams::default()).await {
                                    Ok(_) => {
                                        succeeded.push((ns.clone(), name.clone()));
                                    }
                                    Err(err) => {
                                        fail_count += 1;
                                        last_err = err.to_string();
                                    }
                                }
                            } else {
                                fail_count += 1;
                                last_err = format!("Unknown kind '{}'", kind);
                            }
                        }

                        if let ActiveView::Table(table) = &mut self.active_view {
                            if !succeeded.is_empty() {
                                table.raw_items.retain(|item| {
                                    let item_name = crate::views::resource_table::extract_field_str(
                                        item, "name",
                                    );
                                    let item_ns = crate::views::resource_table::extract_field_str(
                                        item,
                                        "namespace",
                                    );
                                    !succeeded.iter().any(|(s_ns, s_name)| {
                                        s_name == &item_name
                                            && (s_ns == &item_ns
                                                || s_ns.is_empty()
                                                || item_ns.is_empty())
                                    })
                                });
                                table.marked_indices.clear();
                                let filter = self.filter_buffer.clone();
                                table.apply_filter(&filter);
                            }
                        }

                        if let ActiveView::Argo(_) = &self.active_view {
                            self.refresh_argo_applications_ext(true);
                        }

                        if fail_count == 0 {
                            self.set_toast(
                                format!("✓ Deleted {} resources", succeeded.len()),
                                Theme::status_ok(),
                            );
                        } else if !succeeded.is_empty() {
                            self.set_toast(
                                format!(
                                    "Deleted {}/{} resources ({} failed: {})",
                                    succeeded.len(),
                                    total,
                                    fail_count,
                                    last_err
                                ),
                                Theme::status_warn(),
                            );
                        } else {
                            self.set_toast(
                                format!("Delete failed: {}", last_err),
                                Theme::status_error(),
                            );
                        }
                    }
                    Err(err) => {
                        self.set_toast(format!("Connection error: {}", err), Theme::status_error());
                    }
                }
            }
            return;
        }

        if action_name.starts_with("delete:") {
            // Format: "delete:<kind>:<namespace>:<name>"
            let parts: Vec<&str> = action_name.splitn(4, ':').collect();
            if parts.len() == 4 {
                let kind = parts[1].to_string();
                let ns = parts[2].to_string();
                let name = parts[3].to_string();

                let ctx = self.active_context.clone();
                let cache = self.client_cache.clone();

                match cache.get(&ctx).await {
                    Ok(client) => {
                        let maybe_ar = if let Some((gvk, namespaced)) =
                            srelens_kube::manifest::gvk_for(&kind)
                        {
                            Some((kube::core::ApiResource::from_gvk(&gvk), namespaced))
                        } else if let Some(crd) = self.crds.iter().find(|c| {
                            c.kind.eq_ignore_ascii_case(&kind)
                                || c.plural.eq_ignore_ascii_case(&kind)
                        }) {
                            let api_version = if crd.group.is_empty() {
                                crd.version.clone()
                            } else {
                                format!("{}/{}", crd.group, crd.version)
                            };
                            Some((
                                kube::core::ApiResource {
                                    group: crd.group.clone(),
                                    version: crd.version.clone(),
                                    api_version,
                                    kind: crd.kind.clone(),
                                    plural: crd.plural.clone(),
                                },
                                crd.namespaced,
                            ))
                        } else if kind.eq_ignore_ascii_case("application")
                            || kind.eq_ignore_ascii_case("applications")
                        {
                            Some((srelens_kube::argo::argo_application_resource(), true))
                        } else {
                            None
                        };

                        if let Some((ar, namespaced)) = maybe_ar {
                            let api: kube::Api<kube::core::DynamicObject> =
                                if namespaced && !ns.is_empty() {
                                    kube::Api::namespaced_with(client, &ns, &ar)
                                } else {
                                    kube::Api::all_with(client, &ar)
                                };

                            match api.delete(&name, &kube::api::DeleteParams::default()).await {
                                Ok(_) => {
                                    self.set_toast(
                                        format!("✓ Deleted {} '{}' in '{}'", kind, name, ns),
                                        Theme::status_ok(),
                                    );
                                    // Remove from active table immediately
                                    if let ActiveView::Table(table) = &mut self.active_view {
                                        table.raw_items.retain(|item| {
                                            let item_name = item
                                                .get("name")
                                                .or_else(|| item.pointer("/metadata/name"))
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("");
                                            let item_ns = item
                                                .get("namespace")
                                                .or_else(|| item.pointer("/metadata/namespace"))
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("");
                                            !(item_name == name
                                                && (item_ns == ns
                                                    || item_ns.is_empty()
                                                    || ns.is_empty()))
                                        });
                                        let filter = self.filter_buffer.clone();
                                        table.apply_filter(&filter);
                                    }
                                    if let ActiveView::NodeInspector(ref mut ni) =
                                        &mut self.active_view
                                    {
                                        if let Some(ref mut details) = ni.details {
                                            details.pods.retain(|p| {
                                                !(p.name == name
                                                    && (p.namespace == ns
                                                        || ns.is_empty()
                                                        || p.namespace.is_empty()))
                                            });
                                            if ni.selected_pod_idx >= details.pods.len()
                                                && !details.pods.is_empty()
                                            {
                                                ni.selected_pod_idx = details.pods.len() - 1;
                                            }
                                        }
                                    }
                                    if let ActiveView::Argo(_) = &self.active_view {
                                        self.refresh_argo_applications_ext(true);
                                    }
                                    if let ActiveView::ArgoDetail(_) = &self.active_view {
                                        if let Some(prev) = self.nav_stack.pop() {
                                            self.active_view = prev;
                                        } else {
                                            self.switch_view_to_kind(
                                                ResourceKind::ArgoApplications,
                                            )
                                            .await;
                                        }
                                        self.refresh_argo_applications_ext(true);
                                    }
                                }
                                Err(err) => {
                                    self.set_toast(
                                        format!("Delete failed: {}", err),
                                        Theme::status_error(),
                                    );
                                }
                            }
                        } else {
                            self.set_toast(
                                format!("Cannot resolve resource kind '{}'", kind),
                                Theme::status_error(),
                            );
                        }
                    }
                    Err(err) => {
                        self.set_toast(format!("Connection error: {}", err), Theme::status_error());
                    }
                }
            } else {
                self.set_toast(
                    "Resource deleted successfully".to_string(),
                    Theme::status_ok(),
                );
            }
        } else if action_name.starts_with("restart:") {
            // Format: "restart:<kind>:<namespace>:<name>"
            let parts: Vec<&str> = action_name.splitn(4, ':').collect();
            if parts.len() == 4 {
                let kind = parts[1].to_string();
                let ns = parts[2].to_string();
                let name = parts[3].to_string();

                let ctx = self.active_context.clone();
                let cache = self.client_cache.clone();

                match cache.get(&ctx).await {
                    Ok(client) => {
                        let maybe_ar = if let Some((gvk, namespaced)) =
                            srelens_kube::manifest::gvk_for(&kind)
                        {
                            Some((kube::core::ApiResource::from_gvk(&gvk), namespaced))
                        } else {
                            None
                        };

                        if let Some((ar, namespaced)) = maybe_ar {
                            let api: kube::Api<kube::core::DynamicObject> =
                                if namespaced && !ns.is_empty() {
                                    kube::Api::namespaced_with(client, &ns, &ar)
                                } else {
                                    kube::Api::all_with(client, &ar)
                                };

                            let now = chrono::Utc::now().to_rfc3339();
                            let patch = serde_json::json!({
                                "spec": {
                                    "template": {
                                        "metadata": {
                                            "annotations": {
                                                "kubectl.kubernetes.io/restartedAt": now
                                            }
                                        }
                                    }
                                }
                            });

                            let patch_params = kube::api::PatchParams::default();
                            match api
                                .patch(&name, &patch_params, &kube::api::Patch::Merge(&patch))
                                .await
                            {
                                Ok(_) => {
                                    self.set_toast(
                                        format!(
                                            "✓ Rollout restart triggered for {} '{}'",
                                            kind, name
                                        ),
                                        Theme::status_ok(),
                                    );
                                }
                                Err(err) => {
                                    self.set_toast(
                                        format!("Restart failed: {}", err),
                                        Theme::status_error(),
                                    );
                                }
                            }
                        } else {
                            self.set_toast(
                                format!("Cannot restart resource kind '{}'", kind),
                                Theme::status_error(),
                            );
                        }
                    }
                    Err(err) => {
                        self.set_toast(format!("Connection error: {}", err), Theme::status_error());
                    }
                }
            } else {
                self.set_toast("Rollout restart triggered".to_string(), Theme::status_ok());
            }
        } else if action_name.starts_with("stop-pf:") {
            let id_str = action_name.strip_prefix("stop-pf:").unwrap_or("");
            if let Ok(id) = id_str.parse::<u64>() {
                self.forward_manager.stop(id);
                self.sync_port_forwards();
                self.set_toast(format!("Stopped port forward #{}", id), Theme::status_ok());
            } else {
                self.set_toast("Port forward stopped".to_string(), Theme::status_ok());
            }
        } else if action_name.starts_with("cordon:") {
            let node_name = action_name
                .strip_prefix("cordon:")
                .unwrap_or("")
                .to_string();
            let ctx = self.active_context.clone();
            let cache = self.client_cache.clone();
            let event_tx = self.event_tx.clone();
            let n_name = node_name.clone();

            tokio::spawn(async move {
                if let Ok(client) = cache.get(&ctx).await {
                    let api: kube::Api<k8s_openapi::api::core::v1::Node> = kube::Api::all(client);
                    let patch = serde_json::json!({ "spec": { "unschedulable": true } });
                    let res = api
                        .patch(
                            &n_name,
                            &kube::api::PatchParams::default(),
                            &kube::api::Patch::Merge(&patch),
                        )
                        .await;
                    let msg = format!("✓ Cordoned node '{}'", n_name);
                    let _ = event_tx.send(crate::event::AppEvent::ActionResult {
                        title: format!("cordon_node:{}", n_name),
                        result: res.map(|_| msg).map_err(|e| e.to_string()),
                    });
                }
            });
            self.set_toast(
                format!("Cordoning node '{}'...", node_name),
                Theme::status_warn(),
            );
        } else if action_name.starts_with("uncordon:") {
            let node_name = action_name
                .strip_prefix("uncordon:")
                .unwrap_or("")
                .to_string();
            let ctx = self.active_context.clone();
            let cache = self.client_cache.clone();
            let event_tx = self.event_tx.clone();
            let n_name = node_name.clone();

            tokio::spawn(async move {
                if let Ok(client) = cache.get(&ctx).await {
                    let api: kube::Api<k8s_openapi::api::core::v1::Node> = kube::Api::all(client);
                    let patch = serde_json::json!({ "spec": { "unschedulable": false } });
                    let res = api
                        .patch(
                            &n_name,
                            &kube::api::PatchParams::default(),
                            &kube::api::Patch::Merge(&patch),
                        )
                        .await;
                    let msg = format!("✓ Uncordoned node '{}'", n_name);
                    let _ = event_tx.send(crate::event::AppEvent::ActionResult {
                        title: format!("cordon_node:{}", n_name),
                        result: res.map(|_| msg).map_err(|e| e.to_string()),
                    });
                }
            });
            self.set_toast(
                format!("Uncordoning node '{}'...", node_name),
                Theme::status_warn(),
            );
        } else if action_name.starts_with("helm-rollback:") {
            if matches!(&self.active_view, ActiveView::Helm(helm) if helm.error.is_some() || self.helm_refreshing)
            {
                self.set_toast(
                    "Refresh Helm releases successfully before rollback (R to retry)".to_string(),
                    Theme::status_warn(),
                );
                return;
            }
            let parts: Vec<&str> = action_name.splitn(4, ':').collect();
            if parts.len() == 4 {
                let name = parts[1].to_string();
                let ns = parts[2].to_string();
                let rev_str = parts[3];
                let rev: Option<i64> = rev_str.parse().ok();

                let ctx = self.active_context.clone();
                let cache = self.client_cache.clone();
                let event_tx = self.event_tx.clone();
                let name_c = name.clone();
                let ns_c = ns.clone();
                let rev_val = rev_str.to_string();

                tokio::spawn(async move {
                    let args = srelens_kube::helm_cli::rollback_args(
                        &name_c,
                        rev.unwrap_or(1),
                        Some(&ns_c),
                    );
                    let res = srelens_kube::helm_cli::run_helm(&cache, &ctx, &args).await;
                    let title = format!("helm_rollback:{}:{}", ns_c, name_c);
                    match res {
                        Ok(output) => {
                            let msg = if output.trim().is_empty() {
                                format!("✓ Rolled back '{}' to revision {}", name_c, rev_val)
                            } else {
                                format!(
                                    "✓ Rolled back '{}' to revision {}: {}",
                                    name_c,
                                    rev_val,
                                    output.trim()
                                )
                            };
                            let _ = event_tx.send(crate::event::AppEvent::ActionResult {
                                title,
                                result: Ok(msg),
                            });
                        }
                        Err(e) => {
                            let _ = event_tx.send(crate::event::AppEvent::ActionResult {
                                title,
                                result: Err(format!("Rollback failed: {}", e)),
                            });
                        }
                    }
                });
                self.set_toast(
                    format!("Rolling back '{}' to revision {}...", name, rev_str),
                    Theme::status_warn(),
                );
            }
        } else if action_name.starts_with("helm-uninstall:") {
            let parts: Vec<&str> = action_name.splitn(3, ':').collect();
            if parts.len() == 3 {
                let name = parts[1].to_string();
                let ns = parts[2].to_string();

                let ctx = self.active_context.clone();
                let cache = self.client_cache.clone();
                let event_tx = self.event_tx.clone();
                let name_c = name.clone();
                let ns_c = ns.clone();

                tokio::spawn(async move {
                    let args = srelens_kube::helm_cli::uninstall_args(&name_c, Some(&ns_c));
                    let res = srelens_kube::helm_cli::run_helm(&cache, &ctx, &args).await;
                    let title = format!("helm_uninstall:{}:{}", ns_c, name_c);
                    match res {
                        Ok(output) => {
                            let msg = if output.trim().is_empty() {
                                format!("✓ Uninstalled release '{}'", name_c)
                            } else {
                                format!("✓ Uninstalled release '{}': {}", name_c, output.trim())
                            };
                            let _ = event_tx.send(crate::event::AppEvent::ActionResult {
                                title,
                                result: Ok(msg),
                            });
                        }
                        Err(e) => {
                            let _ = event_tx.send(crate::event::AppEvent::ActionResult {
                                title,
                                result: Err(format!("Uninstall failed: {}", e)),
                            });
                        }
                    }
                });
                self.set_toast(
                    format!("Uninstalling release '{}'...", name),
                    Theme::status_warn(),
                );
            }
        } else if let Some(payload) = action_name.strip_prefix("argo_sync:") {
            // Only the JSON payload carries the reviewed Application's uid and
            // resourceVersion; a write that cannot be pinned to them is refused
            // here rather than sent by namespace and name alone (#620).
            let parsed = serde_json::from_str::<serde_json::Value>(payload)
                .ok()
                .and_then(|v| {
                    let prune = v.get("prune").and_then(|b| b.as_bool()).unwrap_or(false);
                    let dry_run = v.get("dry_run").and_then(|b| b.as_bool()).unwrap_or(false);
                    parse_argo_confirm_payload(&v).map(|(ctx, app)| (ctx, app, prune, dry_run))
                });

            if let Some((ctx, app, prune, dry_run)) = parsed {
                let name = app.name.clone();
                if app.uid.is_empty() || app.resource_version.is_empty() {
                    self.set_toast(
                        format!(
                            "⚠ Sync '{}' failed: the Application's reviewed identity is unknown; refresh and try again",
                            name
                        ),
                        Theme::status_error(),
                    );
                    return;
                }
                let cache = self.client_cache.clone();
                let event_tx = self.event_tx.clone();
                let hub_kubeconfig = self.tui_config.resolved_argo_hub_kubeconfig();
                let app_name = name.clone();

                tokio::spawn(async move {
                    if let Some(ref path) = hub_kubeconfig {
                        cache.ensure_paths(vec![path.clone()]).await;
                    }
                    let res =
                        srelens_kube::argo::trigger_argo_sync(&cache, &ctx, &app, prune, dry_run)
                            .await;
                    let action = format!("Sync '{}'", app_name);
                    let _ = event_tx.send(crate::event::AppEvent::ArgoActionResult {
                        action,
                        result: res.map(|_| {
                            format!("Sync initiated for '{}' (prune={})", app_name, prune)
                        }),
                    });
                });
                self.set_toast(
                    format!("Triggering sync for '{}'...", name),
                    Theme::status_warn(),
                );
            }
        } else if let Some(payload) = action_name.strip_prefix("argo_toggle_auto:") {
            // Pinned like a sync: see the `argo_sync:` arm above.
            let parsed = serde_json::from_str::<serde_json::Value>(payload)
                .ok()
                .and_then(|v| {
                    let enable = v.get("enable").and_then(|b| b.as_bool()).unwrap_or(false);
                    parse_argo_confirm_payload(&v).map(|(ctx, app)| (ctx, app, enable))
                });

            if let Some((ctx, app, enable)) = parsed {
                let name = app.name.clone();
                if app.uid.is_empty() || app.resource_version.is_empty() {
                    let action = if enable { "Enable" } else { "Pause" };
                    self.set_toast(
                        format!(
                            "⚠ {} Auto-Sync for '{}' failed: the Application's reviewed identity is unknown; refresh and try again",
                            action, name
                        ),
                        Theme::status_error(),
                    );
                    return;
                }
                let cache = self.client_cache.clone();
                let event_tx = self.event_tx.clone();
                let hub_kubeconfig = self.tui_config.resolved_argo_hub_kubeconfig();
                let app_name = name.clone();

                tokio::spawn(async move {
                    if let Some(ref path) = hub_kubeconfig {
                        cache.ensure_paths(vec![path.clone()]).await;
                    }
                    let res =
                        srelens_kube::argo::toggle_argo_auto_sync(&cache, &ctx, &app, enable).await;
                    let action = if enable {
                        format!("Enable Auto-Sync for '{}'", app_name)
                    } else {
                        format!("Pause Auto-Sync for '{}'", app_name)
                    };
                    let _ = event_tx.send(crate::event::AppEvent::ArgoActionResult {
                        action,
                        result: res.map(|en| {
                            if en {
                                format!("Auto-sync enabled for '{}'", app_name)
                            } else {
                                format!("Auto-sync suspended / paused for '{}'", app_name)
                            }
                        }),
                    });
                });
                let toast_msg = if enable {
                    format!("Enabling auto-sync for '{}'...", name)
                } else {
                    format!("Pausing auto-sync for '{}'...", name)
                };
                self.set_toast(toast_msg, Theme::status_warn());
            }
        }
    }

    pub async fn execute_scale_workload(&mut self, name: String, replicas: i32) {
        let (kind, ns) = if let ActiveView::Table(table) = &self.active_view {
            let k = table.kind.to_string();
            let ns = table
                .selected_item()
                .and_then(|i| {
                    i.get("namespace")
                        .or_else(|| i.pointer("/metadata/namespace"))
                        .and_then(|v| v.as_str())
                        .map(String::from)
                })
                .unwrap_or_else(|| self.active_namespace.clone());
            (k, ns)
        } else {
            ("Deployment".to_string(), self.active_namespace.clone())
        };

        let ctx = self.active_context.clone();
        let cache = self.client_cache.clone();

        match cache.get(&ctx).await {
            Ok(client) => {
                let query_ns = if ns.is_empty() {
                    "default".to_string()
                } else {
                    ns
                };
                if let Some((gvk, _)) = srelens_kube::manifest::gvk_for(&kind) {
                    let ar = kube::core::ApiResource::from_gvk(&gvk);
                    let api: kube::Api<kube::core::DynamicObject> =
                        kube::Api::namespaced_with(client, &query_ns, &ar);
                    let patch = serde_json::json!({
                        "spec": {
                            "replicas": replicas
                        }
                    });
                    match api
                        .patch(
                            &name,
                            &kube::api::PatchParams::default(),
                            &kube::api::Patch::Merge(&patch),
                        )
                        .await
                    {
                        Ok(_) => {
                            self.set_toast(
                                format!("✓ Scaled {} '{}' to {} replicas", kind, name, replicas),
                                Theme::status_ok(),
                            );
                        }
                        Err(err) => {
                            self.set_toast(format!("Scale failed: {}", err), Theme::status_error());
                        }
                    }
                }
            }
            Err(err) => {
                self.set_toast(format!("Connection error: {}", err), Theme::status_error());
            }
        }
    }

    pub async fn execute_start_port_forward(
        &mut self,
        target_name: String,
        target_kind: String,
        ns: String,
        local_port: u16,
        target_port: u16,
    ) {
        let sink = TuiSink::arc(self.event_tx.clone());
        let ctx = self.active_context.clone();
        match self
            .forward_manager
            .start(
                sink,
                ctx,
                ns.clone(),
                target_kind.clone(),
                target_name.clone(),
                target_port,
                Some(local_port),
            )
            .await
        {
            Ok(info) => {
                self.set_toast(
                    format!(
                        "Port forward active: 127.0.0.1:{} -> {} {}:{}",
                        info.local_port, target_kind, target_name, target_port
                    ),
                    Theme::status_ok(),
                );
                self.sync_port_forwards();
            }
            Err(err) => {
                self.set_toast(
                    format!("Failed to port forward: {}", err),
                    Theme::status_error(),
                );
            }
        }
    }

    pub fn active_forwards_for(
        &self,
        kind: &str,
        namespace: &str,
        name: &str,
    ) -> Vec<srelens_streams::forward::ForwardEntry> {
        self.forward_manager
            .list()
            .into_iter()
            .filter(|f| {
                !f.ended
                    && f.context == self.active_context
                    && (f.namespace.is_empty() || namespace.is_empty() || f.namespace == namespace)
                    && f.kind.eq_ignore_ascii_case(kind)
                    && f.name == name
            })
            .collect()
    }

    pub async fn close_selected_port_forward(&mut self) {
        let selected_info = match &self.active_view {
            ActiveView::Table(table) => {
                if let Some(item) = table.selected_item() {
                    let name = item
                        .get("name")
                        .or_else(|| item.pointer("/metadata/name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let ns = item
                        .get("namespace")
                        .or_else(|| item.pointer("/metadata/namespace"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let kind = if table.kind == ResourceKind::Services {
                        "Service"
                    } else {
                        "Pod"
                    }
                    .to_string();
                    Some((kind, ns, name))
                } else {
                    None
                }
            }
            ActiveView::Top(top) => {
                if top.active_tab == top_view::TopTab::Pods {
                    let pods = top.filtered_pods();
                    if let Some(pod) = pods.get(top.selected_idx) {
                        Some(("Pod".to_string(), pod.namespace.clone(), pod.name.clone()))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        };

        if let Some((kind, ns, name)) = selected_info {
            let forwards = self.active_forwards_for(&kind, &ns, &name);
            if forwards.is_empty() {
                self.set_toast(
                    format!("No active port forward for {}/{}", kind, name),
                    Theme::status_warn(),
                );
                return;
            }

            let count = forwards.len();
            let first_loc = forwards[0].local_port;
            let first_rem = forwards[0].remote_port;

            for f in forwards {
                self.forward_manager.stop(f.id);
            }
            self.sync_port_forwards();

            if count == 1 {
                self.set_toast(
                    format!(
                        "✓ Closed port forward: 127.0.0.1:{} -> {}:{}",
                        first_loc, name, first_rem
                    ),
                    Theme::status_ok(),
                );
            } else {
                self.set_toast(
                    format!(
                        "✓ Closed {} active port forwards for {}/{}",
                        count, kind, name
                    ),
                    Theme::status_ok(),
                );
            }
        }
    }

    pub fn sync_port_forwards(&mut self) {
        let entries = self.forward_manager.list();
        let mut active_map: std::collections::HashMap<(String, String), Vec<(u16, u16, String)>> =
            std::collections::HashMap::new();
        for f in &entries {
            if !f.ended && f.context == self.active_context {
                active_map
                    .entry((f.namespace.clone(), f.name.clone()))
                    .or_default()
                    .push((f.local_port, f.remote_port, f.id.to_string()));
            }
        }

        if let ActiveView::Table(ref mut table) = self.active_view {
            if table.kind == ResourceKind::Pods
                || table.kind == ResourceKind::Services
                || table.kind == ResourceKind::Workloads
            {
                table.active_port_forwards = active_map.clone();
            } else {
                table.active_port_forwards.clear();
            }
        }
        if let ActiveView::Top(ref mut top) = self.active_view {
            top.active_port_forwards = active_map;
        }

        let view_entries: Vec<crate::views::port_forward_view::PortForwardEntry> = entries
            .into_iter()
            .map(|f| {
                let status = if let Some(err) = &f.error {
                    format!("Error: {}", err)
                } else if f.ended {
                    "Stopped".to_string()
                } else {
                    "Active".to_string()
                };
                crate::views::port_forward_view::PortForwardEntry {
                    id: f.id.to_string(),
                    context: f.context,
                    namespace: f.namespace,
                    target_type: f.kind,
                    target_name: f.name,
                    local_port: f.local_port,
                    container_port: f.remote_port,
                    active_connections: 0,
                    bytes_rx: f.bytes,
                    bytes_tx: 0,
                    status,
                }
            })
            .collect();

        if let ActiveView::PortForwards(ref mut state) = self.active_view {
            state.set_forwards(view_entries);
        }
    }

    pub fn handle_stream_event(&mut self, channel: String, payload: serde_json::Value) {
        if channel.starts_with("logs:") {
            let mut target_views: Vec<&mut crate::views::logs_view::LogsViewState> = Vec::new();
            if let ActiveView::Logs(logs) = &mut self.active_view {
                if logs.channel == channel {
                    target_views.push(logs);
                }
            }
            if let Some(mux) = &mut self.mux_state {
                if let Some(inactive) = &mut mux.inactive_pane {
                    if let ActiveView::Logs(logs) = &mut inactive.active_view {
                        if logs.channel == channel {
                            target_views.push(logs);
                        }
                    }
                }
            }
            for logs in target_views {
                if let Some(lines) = payload.get("lines").and_then(|v| v.as_array()) {
                    for l in lines {
                        let Some(text) = l.get("line").and_then(|v| v.as_str()) else {
                            continue;
                        };
                        let source = l.get("source").and_then(|v| v.as_str()).map(String::from);
                        let truncated = l.get("truncated").and_then(|v| v.as_bool()) == Some(true);
                        logs.push_log_line(source, text.to_string(), truncated);
                    }
                } else if let Some(status) = payload.get("status").and_then(|v| v.as_str()) {
                    let source = payload
                        .get("source")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    logs.push_entry(source, format!("--- log status: {} ---", status));
                }
            }
            return;
        }

        if channel.starts_with("forward:") {
            self.sync_port_forwards();
            if channel.starts_with("forward:closed:") {
                if let Some(err_str) = payload.as_str() {
                    self.set_toast(
                        format!("Port forward closed: {}", err_str),
                        Theme::status_error(),
                    );
                }
            }
            return;
        }

        if channel.starts_with("discovery:namespaces:") {
            let ctx = channel.strip_prefix("discovery:namespaces:").unwrap_or("");
            if ctx == self.active_context {
                if let Some(err_msg) = payload.get("error").and_then(|v| v.as_str()) {
                    self.namespace_discovery_error = Some(err_msg.to_string());
                } else if let Some(items) = payload.as_array() {
                    let mut ns_list: Vec<String> = items
                        .iter()
                        .filter_map(|item| {
                            item.get("name").and_then(|v| v.as_str()).map(String::from)
                        })
                        .collect();
                    ns_list.sort();
                    if !ns_list.is_empty() {
                        self.namespaces = ns_list;
                        self.namespace_discovery_error = None;
                        if self.input_mode == InputMode::Command {
                            if let Some(ref target) = self.command_tab_target {
                                let query = self
                                    .command_tab_base
                                    .as_deref()
                                    .unwrap_or(&self.command_buffer);
                                let suggs = command_suggestions_full(
                                    query,
                                    &self.crds,
                                    &self.namespaces,
                                    self.namespace_discovery_error.as_deref(),
                                );
                                if let Some(pos) =
                                    suggs.iter().position(|(cmd, _)| &cmd.target == target)
                                {
                                    self.command_suggestion_idx = pos;
                                }
                            }
                        }
                    }
                }
            } else if let Some(mux) = &mut self.mux_state {
                if let Some(inactive) = &mut mux.inactive_pane {
                    if ctx == inactive.context {
                        if let Some(err_msg) = payload.get("error").and_then(|v| v.as_str()) {
                            inactive.namespace_discovery_error = Some(err_msg.to_string());
                        } else if let Some(items) = payload.as_array() {
                            let mut ns_list: Vec<String> = items
                                .iter()
                                .filter_map(|item| {
                                    item.get("name").and_then(|v| v.as_str()).map(String::from)
                                })
                                .collect();
                            ns_list.sort();
                            if !ns_list.is_empty() {
                                inactive.namespaces = ns_list;
                                inactive.namespace_discovery_error = None;
                            }
                        }
                    }
                }
            }
            return;
        }

        if let Some(err_msg) = payload.get("error").and_then(|v| v.as_str()) {
            let clean_err =
                if err_msg.contains("404") || err_msg.to_ascii_lowercase().contains("not found") {
                    "Resource definition not found on cluster (404 Not Found)".to_string()
                } else if err_msg.to_ascii_lowercase().contains("forbidden") {
                    "Access forbidden by RBAC permissions (403 Forbidden)".to_string()
                } else {
                    let first_line = err_msg.lines().next().unwrap_or(err_msg);
                    first_line
                        .split(" (Status {")
                        .next()
                        .unwrap_or(first_line)
                        .trim()
                        .to_string()
                };

            if let Some(cur_ch) = &self.current_watch_channel {
                if *cur_ch == channel {
                    if let ActiveView::Table(table) = &mut self.active_view {
                        table.set_error(clean_err.clone());
                    }
                    self.set_toast(format!("Watch error: {}", clean_err), Theme::status_error());
                }
            }
            if let Some(mux) = &mut self.mux_state {
                if let Some(inactive) = &mut mux.inactive_pane {
                    if let Some(inact_ch) = &inactive.current_watch_channel {
                        if *inact_ch == channel {
                            if let ActiveView::Table(table) = &mut inactive.active_view {
                                table.set_error(clean_err);
                            }
                        }
                    }
                }
            }
            return;
        }

        if let Some(items) = payload.as_array() {
            let ch_ctx = watch_channel_parts(&channel).map(|(ctx, _, _)| ctx).or_else(|| {
                let (ctx, _ns) = channel.strip_prefix("workloads:")?.rsplit_once(':')?;
                Some(ctx)
            });

            if let Some(ctx) = ch_ctx {
                if ctx == self.active_context && !items.is_empty() {
                    self.is_connected = true;
                    self.cluster_unreachable = false;
                } else if let Some(mux) = &mut self.mux_state {
                    if let Some(inactive) = &mut mux.inactive_pane {
                        if inactive.context == ctx && !items.is_empty() {
                            inactive.is_connected = true;
                            inactive.cluster_unreachable = false;
                        }
                    }
                }
            } else if !items.is_empty() {
                self.is_connected = true;
                self.cluster_unreachable = false;
            }

            // Save to in-memory Informer Cache if this is a watch stream
            if let Some((ctx, ns, kind)) = watch_channel_parts(&channel) {
                let (ctx, ns, kind) = (ctx.to_string(), ns.to_string(), kind.to_string());
                if kind == "pods" && ctx == self.active_context {
                    let raised = self.notifications.observe_pods(&ctx, &ns, items);
                    // Already in the history; the toast is only the pop-up.
                    if let Some((level, msg)) = raised.last() {
                        let text = match raised.len() {
                            1 => msg.clone(),
                            n => format!("{n} pod alerts - latest: {msg}"),
                        };
                        self.toast = Some((text, Instant::now(), level.style()));
                    }
                }
                self.resource_cache
                    .insert((ctx.clone(), ns.clone(), kind.clone()), items.clone());

                if ctx == self.active_context {
                    let is_wl_table = if let ActiveView::Table(table) = &self.active_view {
                        table.kind == ResourceKind::Workloads
                    } else {
                        false
                    };
                    if is_wl_table
                        && matches!(
                            kind.as_str(),
                            "deployments" | "statefulsets" | "daemonsets" | "pods" | "cronjobs"
                        )
                    {
                        self.rebuild_workloads_table();
                    }
                    if matches!(self.active_view, ActiveView::Top(_))
                        && matches!(kind.as_str(), "nodes" | "pods")
                    {
                        self.refresh_top_view_data();
                    }
                } else if let Some(mux) = &mut self.mux_state {
                    if let Some(inactive) = &mut mux.inactive_pane {
                        if inactive.context == ctx {
                            if matches!(
                                kind.as_str(),
                                "deployments"
                                    | "statefulsets"
                                    | "daemonsets"
                                    | "pods"
                                    | "cronjobs"
                            ) {
                                if let ActiveView::Table(table) = &mut inactive.active_view {
                                    if table.kind == ResourceKind::Workloads {
                                        Self::rebuild_workloads_table_into(
                                            &self.resource_cache,
                                            &inactive.context,
                                            &inactive.namespace,
                                            &inactive.filter_buffer,
                                            table,
                                        );
                                    }
                                }
                            }
                            if matches!(kind.as_str(), "nodes" | "pods") {
                                if let ActiveView::Top(top) = &mut inactive.active_view {
                                    let (pods, nodes) = Self::build_top_rows_for(
                                        &self.resource_cache,
                                        &inactive.context,
                                        &inactive.namespace,
                                        &inactive.pod_metrics_history,
                                        &inactive.node_metrics_history,
                                    );
                                    top.set_data(pods, nodes);
                                }
                            }
                        }
                    }
                }
            }

            if let Some(cur_ch) = &self.current_watch_channel {
                if *cur_ch == channel {
                    if let ActiveView::Table(table) = &mut self.active_view {
                        if table.kind == ResourceKind::Pods {
                            let mut merged_items = items.clone();
                            let prev_metrics: std::collections::HashMap<
                                String,
                                (Option<String>, Option<String>),
                            > = table
                                .raw_items
                                .iter()
                                .filter_map(|it| {
                                    let name = it.get("name")?.as_str()?.to_string();
                                    let cpu =
                                        it.get("cpu").and_then(|v| v.as_str()).map(String::from);
                                    let mem =
                                        it.get("memory").and_then(|v| v.as_str()).map(String::from);
                                    Some((name, (cpu, mem)))
                                })
                                .collect();

                            for item in merged_items.iter_mut() {
                                if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                                    if let Some((cpu, mem)) = prev_metrics.get(name) {
                                        if let Some(obj) = item.as_object_mut() {
                                            if let Some(c) = cpu {
                                                obj.insert(
                                                    "cpu".to_string(),
                                                    serde_json::Value::String(c.clone()),
                                                );
                                            }
                                            if let Some(m) = mem {
                                                obj.insert(
                                                    "memory".to_string(),
                                                    serde_json::Value::String(m.clone()),
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            table.set_items(merged_items, &self.filter_buffer);
                        } else {
                            if let ResourceKind::CustomResource(crd) = &mut table.kind {
                                if crd.printer_columns.is_empty() {
                                    if let Some(discovered) = self.crds.iter().find(|c| {
                                        c.crd_name == crd.crd_name
                                            || (c.group == crd.group && c.kind == crd.kind)
                                    }) {
                                        crd.printer_columns = discovered.printer_columns.clone();
                                        table.columns =
                                            crate::views::resource_table::default_columns_for_kind(
                                                &table.kind,
                                            );
                                    }
                                }
                            }
                            table.set_items(items.clone(), &self.filter_buffer);
                        }
                    }
                }
            }

            if let Some(mux) = &mut self.mux_state {
                if let Some(inactive) = &mut mux.inactive_pane {
                    if let Some(inact_ch) = &inactive.current_watch_channel {
                        if *inact_ch == channel {
                            inactive.is_connected = true;
                            inactive.cluster_unreachable = false;
                            if let ActiveView::Table(table) = &mut inactive.active_view {
                                if table.kind == ResourceKind::Pods {
                                    let mut merged_items = items.clone();
                                    let prev_metrics: std::collections::HashMap<
                                        String,
                                        (Option<String>, Option<String>),
                                    > = table
                                        .raw_items
                                        .iter()
                                        .filter_map(|it| {
                                            let name = it.get("name")?.as_str()?.to_string();
                                            let cpu = it
                                                .get("cpu")
                                                .and_then(|v| v.as_str())
                                                .map(String::from);
                                            let mem = it
                                                .get("memory")
                                                .and_then(|v| v.as_str())
                                                .map(String::from);
                                            Some((name, (cpu, mem)))
                                        })
                                        .collect();

                                    for item in merged_items.iter_mut() {
                                        if let Some(name) =
                                            item.get("name").and_then(|v| v.as_str())
                                        {
                                            if let Some((cpu, mem)) = prev_metrics.get(name) {
                                                if let Some(obj) = item.as_object_mut() {
                                                    if let Some(c) = cpu {
                                                        obj.insert(
                                                            "cpu".to_string(),
                                                            serde_json::Value::String(c.clone()),
                                                        );
                                                    }
                                                    if let Some(m) = mem {
                                                        obj.insert(
                                                            "memory".to_string(),
                                                            serde_json::Value::String(m.clone()),
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    table.set_items(merged_items, &inactive.filter_buffer);
                                } else {
                                    if let ResourceKind::CustomResource(crd) = &mut table.kind {
                                        if crd.printer_columns.is_empty() {
                                            if let Some(discovered) =
                                                inactive.crds.iter().find(|c| {
                                                    c.crd_name == crd.crd_name
                                                        || (c.group == crd.group
                                                            && c.kind == crd.kind)
                                                })
                                            {
                                                crd.printer_columns =
                                                    discovered.printer_columns.clone();
                                                table.columns =
                                                    crate::views::resource_table::default_columns_for_kind(
                                                        &table.kind,
                                                    );
                                            }
                                        }
                                    }
                                    table.set_items(items.clone(), &inactive.filter_buffer);
                                }
                            }
                        }
                    }
                }
            }
        }

        if channel.starts_with("watch:") && channel.ends_with(":namespaces") {
            if let Some((watch_ctx, _, _)) = watch_channel_parts(&channel) {
                if let Some(items) = payload.as_array() {
                    let mut ns_list: Vec<String> = items
                        .iter()
                        .filter_map(|item| {
                            item.get("name").and_then(|v| v.as_str()).map(String::from)
                        })
                        .collect();
                    ns_list.sort();
                    if !ns_list.is_empty() {
                        if watch_ctx == self.active_context {
                            self.namespaces = ns_list;
                            self.namespace_discovery_error = None;
                            if self.input_mode == InputMode::Command {
                                if let Some(ref target) = self.command_tab_target {
                                    let query = self
                                        .command_tab_base
                                        .as_deref()
                                        .unwrap_or(&self.command_buffer);
                                    let suggs = command_suggestions_full(
                                        query,
                                        &self.crds,
                                        &self.namespaces,
                                        self.namespace_discovery_error.as_deref(),
                                    );
                                    if let Some(pos) =
                                        suggs.iter().position(|(cmd, _)| &cmd.target == target)
                                    {
                                        self.command_suggestion_idx = pos;
                                    }
                                }
                            }
                        } else if let Some(mux) = &mut self.mux_state {
                            if let Some(inactive) = &mut mux.inactive_pane {
                                if watch_ctx == inactive.context {
                                    inactive.namespaces = ns_list;
                                    inactive.namespace_discovery_error = None;
                                }
                            }
                        }
                    }
                }
            }
            return;
        }
    }

    pub fn render(&mut self, f: &mut Frame) {
        let size = f.area();

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3), // Top header (brand, context hotbar, status)
                Constraint::Min(10),   // Main view body
                Constraint::Length(2), // Bottom statusbar & key hints
            ])
            .split(size);

        // 1. Render Header
        let active_view_title = match &self.active_view {
            ActiveView::Table(t) => t.kind.display_name(),
            ActiveView::Yaml(_) => "YAML Manifest",
            ActiveView::Describe(_) => "Describe",
            ActiveView::Logs(_) => "Logs",
            ActiveView::PortForwards(_) => "Port Forwards",
            ActiveView::Helm(_) => "Helm Releases",
            ActiveView::HelmDetail(detail) => match detail.active_tab {
                HelmDetailTab::Overview => "Helm: Overview",
                HelmDetailTab::ValuesDiff => "Helm: Values Diff",
                HelmDetailTab::Revisions => "Helm: Revisions History",
                HelmDetailTab::Manifest => "Helm: Rendered Manifest",
                HelmDetailTab::Notes => "Helm: Release Notes",
            },
            ActiveView::Argo(_) => "ArgoCD Applications",
            ActiveView::ArgoDetail(detail) => match detail.active_tab {
                argo_detail_view::ArgoDetailTab::Overview => "ArgoCD: Overview",
                argo_detail_view::ArgoDetailTab::ManagedResources => "ArgoCD: Managed Resources",
                argo_detail_view::ArgoDetailTab::Drift => "ArgoCD: Drift / Out-of-Sync",
                argo_detail_view::ArgoDetailTab::RevisionHistory => "ArgoCD: Revision History",
            },
            ActiveView::Overview(_) => "Overview",
            ActiveView::Toolbox(_) => "Toolbox",
            ActiveView::Assistant => "AI Assistant",
            ActiveView::Settings(_) => "AI Settings",
            ActiveView::TuiConfig(_) => "TUI Configuration",
            ActiveView::Tree(_) => "Resource Relationship Tree",
            ActiveView::NodeInspector(_) => "Node & GPU Hardware Inspector",
            ActiveView::Topology(_) => "Workload & Traffic Topology Flow",
            ActiveView::GpuInfo(_) => "GPU Info & VRAM Allocation",
            ActiveView::Cost(_) => "Cost & Compute",
            ActiveView::Bgp(_) => "BGP Peering & Route Advertisements",
            ActiveView::Top(top) => match top.active_tab {
                top_view::TopTab::Pods => "Top Pods Hotspots",
                top_view::TopTab::Nodes => "Top Nodes Hotspots",
            },
            ActiveView::Changed(_) => "Changed & Triage",
        };

        let active_pods_count = if let ActiveView::Table(t) = &self.active_view {
            if t.kind == ResourceKind::Pods {
                t.raw_items.len()
            } else if self.pod_count > 0 {
                self.pod_count
            } else {
                t.raw_items.len()
            }
        } else {
            self.pod_count
        };

        let context_chips: Vec<crate::ui::header::ContextChipInfo> = self
            .contexts
            .iter()
            .enumerate()
            .map(|(i, c)| crate::ui::header::ContextChipInfo {
                name: c.name.clone(),
                is_current: c.name == self.active_context,
                is_local: c.is_local,
                index: i + 1,
            })
            .collect();

        render_header(
            f,
            chunks[0],
            HeaderProps {
                context: &self.active_context,
                cluster: &self.cluster_name,
                server: &self.server_url,
                namespace: &self.active_namespace,
                version: &self.cluster_version,
                node_count: self.node_count,
                pod_count: active_pods_count,
                is_connected: self.is_connected,
                active_view_name: active_view_title,
                contexts: &context_chips,
                context_chip_rects: Some(&self.context_chip_rects),
                update_available: self.tui_config.update_available.as_deref(),
                alert_badge: crate::ui::header::AlertBadge {
                    count: self.notifications.unread(),
                    has_error: self.notifications.unread_has_error(),
                },
            },
        );

        // 2. Render Main View Body — Clear first to prevent ghosting artifacts
        //    (e.g. log lines lingering below the table when switching views)
        if self.mux_state.is_none() {
            self.render_view_body(
                f,
                chunks[1],
                &self.active_view,
                &self.active_context,
                &self.cluster_name,
                &self.server_url,
                self.cluster_unreachable,
                self.connection_attempt_start,
                &self.assistant_state,
                &self.ai_settings,
            );
        } else {
            let split_ratio = self
                .mux_state
                .as_ref()
                .map(|m| m.split_ratio.clamp(20, 80))
                .unwrap_or(50);
            let h_chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(split_ratio),
                    Constraint::Percentage(100 - split_ratio),
                ])
                .split(chunks[1]);

            if let Some(mux) = self.mux_state.as_mut() {
                mux.pane_rects = (h_chunks[0], h_chunks[1]);
            }

            let mux = self.mux_state.as_ref().unwrap();

            let focused = mux.focused_pane;

            // 1. Left Pane
            let left_is_focused = focused == 0;
            let left_title = if left_is_focused {
                format!(" [1: {}] ● ACTIVE ", self.active_context)
            } else if let Some(inactive) = &mux.inactive_pane {
                format!(" [1: {}] ", inactive.context)
            } else {
                format!(" [1: {}] ", self.active_context)
            };

            let left_block = ratatui::widgets::Block::default()
                .borders(ratatui::widgets::Borders::ALL)
                .border_type(Theme::border_type())
                .border_style(Style::default().fg(Theme::BORDER_FOCUS))
                .title(ratatui::text::Span::styled(
                    left_title,
                    if left_is_focused {
                        Style::default()
                            .fg(Theme::CYAN)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Theme::DIM)
                    },
                ));
            let left_inner = left_block.inner(h_chunks[0]);
            f.render_widget(left_block, h_chunks[0]);

            if left_is_focused {
                self.render_view_body(
                    f,
                    left_inner,
                    &self.active_view,
                    &self.active_context,
                    &self.cluster_name,
                    &self.server_url,
                    self.cluster_unreachable,
                    self.connection_attempt_start,
                    &self.assistant_state,
                    &self.ai_settings,
                );
            } else if let Some(inactive) = &mux.inactive_pane {
                self.render_view_body(
                    f,
                    left_inner,
                    &inactive.active_view,
                    &inactive.context,
                    &inactive.cluster_name,
                    &inactive.server_url,
                    inactive.cluster_unreachable,
                    inactive.connection_attempt_start,
                    &inactive.assistant_state,
                    &inactive.ai_settings,
                );
            } else {
                self.render_view_body(
                    f,
                    left_inner,
                    &self.active_view,
                    &self.active_context,
                    &self.cluster_name,
                    &self.server_url,
                    self.cluster_unreachable,
                    self.connection_attempt_start,
                    &self.assistant_state,
                    &self.ai_settings,
                );
            }

            // 2. Right Pane
            let right_is_focused = focused == 1;
            if let Some(picker) = &mux.picker {
                let right_block = ratatui::widgets::Block::default()
                    .borders(ratatui::widgets::Borders::ALL)
                    .border_type(Theme::border_type())
                    .border_style(Style::default().fg(Theme::BORDER_FOCUS))
                    .title(ratatui::text::Span::styled(
                        if right_is_focused {
                            " [2: Select Context] ● ACTIVE "
                        } else {
                            " [2: Select Context] "
                        },
                        if right_is_focused {
                            Style::default()
                                .fg(Theme::CYAN)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(Theme::DIM)
                        },
                    ));
                let right_inner = right_block.inner(h_chunks[1]);
                f.render_widget(right_block, h_chunks[1]);
                crate::ui::render_context_picker_into(
                    f,
                    right_inner,
                    &picker.contexts,
                    &self.active_context,
                    picker.selected_idx,
                    &picker.filter,
                    true,
                );
            } else {
                let right_title = if right_is_focused {
                    format!(" [2: {}] ● ACTIVE ", self.active_context)
                } else if let Some(inactive) = &mux.inactive_pane {
                    format!(" [2: {}] ", inactive.context)
                } else {
                    format!(" [2: {}] ", self.active_context)
                };

                let right_block = ratatui::widgets::Block::default()
                    .borders(ratatui::widgets::Borders::ALL)
                    .border_type(Theme::border_type())
                    .border_style(Style::default().fg(Theme::BORDER_FOCUS))
                    .title(ratatui::text::Span::styled(
                        right_title,
                        if right_is_focused {
                            Style::default()
                                .fg(Theme::CYAN)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(Theme::DIM)
                        },
                    ));
                let right_inner = right_block.inner(h_chunks[1]);
                f.render_widget(right_block, h_chunks[1]);

                if right_is_focused {
                    self.render_view_body(
                        f,
                        right_inner,
                        &self.active_view,
                        &self.active_context,
                        &self.cluster_name,
                        &self.server_url,
                        self.cluster_unreachable,
                        self.connection_attempt_start,
                        &self.assistant_state,
                        &self.ai_settings,
                    );
                } else if let Some(inactive) = &mux.inactive_pane {
                    self.render_view_body(
                        f,
                        right_inner,
                        &inactive.active_view,
                        &inactive.context,
                        &inactive.cluster_name,
                        &inactive.server_url,
                        inactive.cluster_unreachable,
                        inactive.connection_attempt_start,
                        &inactive.assistant_state,
                        &inactive.ai_settings,
                    );
                }
            }
        }

        // 3. Render Status Bar
        let (matched_count, total_count, is_text_search) = match &self.active_view {
            ActiveView::Table(t) => (t.filtered_indices.len(), t.raw_items.len(), false),
            ActiveView::Describe(desc) => (desc.search_matches.len(), desc.lines.len(), true),
            ActiveView::Yaml(yaml) => (yaml.search_matches.len(), yaml.lines.len(), true),
            ActiveView::Logs(logs) => (logs.search_matches.len(), logs.lines.len(), true),
            ActiveView::Helm(helm) => (helm.filtered_indices().len(), helm.releases.len(), false),
            ActiveView::Argo(argo) => (
                argo.filtered_indices().len(),
                argo.applications.len(),
                false,
            ),
            ActiveView::Bgp(bgp) => {
                let count = match bgp.active_tab {
                    bgp_view::BgpTab::Peers => bgp.filtered_peers().len(),
                    bgp_view::BgpTab::Services => bgp.filtered_services().len(),
                    bgp_view::BgpTab::IpPools => bgp.filtered_pools().len(),
                };
                let total = match bgp.active_tab {
                    bgp_view::BgpTab::Peers => {
                        bgp.summary.as_ref().map(|s| s.peers.len()).unwrap_or(0)
                    }
                    bgp_view::BgpTab::Services => bgp
                        .summary
                        .as_ref()
                        .map(|s| s.advertised_services.len())
                        .unwrap_or(0),
                    bgp_view::BgpTab::IpPools => {
                        bgp.summary.as_ref().map(|s| s.ip_pools.len()).unwrap_or(0)
                    }
                };
                (count, total, false)
            }
            ActiveView::Top(top) => (
                top.visible_count(),
                if top.active_tab == top_view::TopTab::Pods {
                    top.pods.len()
                } else {
                    top.nodes.len()
                },
                false,
            ),
            ActiveView::HelmDetail(detail) => (
                detail.search_matches.len(),
                detail.total_lines_for_active_tab(),
                true,
            ),
            ActiveView::ArgoDetail(_) => (0, 0, false),
            ActiveView::Changed(changed) => match changed.active_tab {
                changed_view::ChangedTab::Deployments => (
                    changed.filtered_deployments().len(),
                    changed
                        .report
                        .as_ref()
                        .map(|r| r.deployments.len())
                        .unwrap_or(0),
                    false,
                ),
                changed_view::ChangedTab::Infra => (
                    changed.filtered_infra().len(),
                    changed
                        .report
                        .as_ref()
                        .map(|r| r.infra_changes.len())
                        .unwrap_or(0),
                    false,
                ),
            },
            _ => (0, 0, false),
        };

        // Unread alerts outlive the 3-4s toast: a standing hint until opened.
        let unread_hint = match self.notifications.unread() {
            0 => None,
            1 => Some("1 alert - :notifications".to_string()),
            n => Some(format!("{n} alerts - :notifications")),
        };
        let toast_prop = self
            .toast
            .as_ref()
            .map(|(msg, _, style)| (msg.as_str(), *style))
            .or_else(|| {
                unread_hint
                    .as_deref()
                    .map(|h| (h, crate::notifications::Level::Error.style()))
            });

        let suggestions = if self.input_mode == InputMode::Command {
            let query = self
                .command_tab_base
                .as_deref()
                .unwrap_or(&self.command_buffer);
            let suggs = command_suggestions_full(
                query,
                &self.crds,
                &self.namespaces,
                self.namespace_discovery_error.as_deref(),
            );
            if let Some(ref target) = self.command_tab_target {
                if let Some(pos) = suggs.iter().position(|(cmd, _)| &cmd.target == target) {
                    self.command_suggestion_idx = pos;
                }
            }
            Some(suggs)
        } else {
            None
        };
        let suggestions_prop = suggestions
            .as_ref()
            .map(|s| (s.as_slice(), self.command_suggestion_idx));

        let selected_active_forwards: Vec<srelens_streams::forward::ForwardEntry> =
            match &self.active_view {
                ActiveView::Table(table) => {
                    let is_pf_allowed = table.kind == ResourceKind::Pods
                        || table.kind == ResourceKind::Services
                        || (table.kind == ResourceKind::Workloads
                            && table
                                .selected_item()
                                .and_then(|item| item.get("kind"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                == "Pod");

                    if is_pf_allowed {
                        if let Some(item) = table.selected_item() {
                            let name = item
                                .get("name")
                                .or_else(|| item.pointer("/metadata/name"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let ns = item
                                .get("namespace")
                                .or_else(|| item.pointer("/metadata/namespace"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let kind = if table.kind == ResourceKind::Services {
                                "Service"
                            } else {
                                "Pod"
                            };
                            if !name.is_empty() {
                                self.active_forwards_for(kind, ns, name)
                            } else {
                                Vec::new()
                            }
                        } else {
                            Vec::new()
                        }
                    } else {
                        Vec::new()
                    }
                }
                ActiveView::Top(top) => {
                    if top.active_tab == top_view::TopTab::Pods {
                        let pods = top.filtered_pods();
                        if let Some(pod) = pods.get(top.selected_idx) {
                            self.active_forwards_for("Pod", &pod.namespace, &pod.name)
                        } else {
                            Vec::new()
                        }
                    } else {
                        Vec::new()
                    }
                }
                _ => Vec::new(),
            };

        let has_selected_pf = !selected_active_forwards.is_empty();
        let close_pf_button_data = if has_selected_pf {
            let label = if selected_active_forwards.len() == 1 {
                format!("✕ Close PF: {}", selected_active_forwards[0].local_port)
            } else {
                format!("✕ Close All PF ({})", selected_active_forwards.len())
            };
            let style = Style::default()
                .bg(Theme::red())
                .fg(ratatui::style::Color::White)
                .add_modifier(Modifier::BOLD);
            Some((label, style))
        } else {
            None
        };

        let custom_hints: Option<&[(&str, &str)]> = match &self.active_view {
            ActiveView::Top(_) => {
                if has_selected_pf {
                    Some(
                        &[
                            ("<:>", "Cmd"),
                            ("<Tab>", "Pods/Nodes"),
                            ("<c>", "Sort CPU"),
                            ("<m>", "Sort MEM"),
                            ("<f>", "New PF"),
                            ("<F>", "Close PF"),
                            ("<l>", "Logs"),
                            ("<d>", "Describe"),
                            ("<y>", "YAML"),
                            ("<r>", "Refresh"),
                            ("<Esc>", "Back"),
                            ("<?>", "Help"),
                        ][..],
                    )
                } else {
                    Some(
                        &[
                            ("<:>", "Cmd"),
                            ("<Tab>", "Pods/Nodes"),
                            ("<c>", "Sort CPU"),
                            ("<m>", "Sort MEM"),
                            ("<S>", "Rev"),
                            ("<l>", "Logs"),
                            ("<d>", "Describe"),
                            ("<y>", "YAML"),
                            ("<r>", "Refresh"),
                            ("<Esc>", "Back"),
                            ("<?>", "Help"),
                        ][..],
                    )
                }
            }
            ActiveView::Cost(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<↑/↓>", "Scroll"),
                    ("<←/→>", "Columns"),
                    ("<r>", "Refresh"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::GpuInfo(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<↑/↓>", "Select"),
                    ("<Tab>", "Pane"),
                    ("<Enter>", "Inspect"),
                    ("<l>", "Logs"),
                    ("<d>", "Describe"),
                    ("<y>", "YAML"),
                    ("<r>", "Refresh"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::Bgp(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<1-3/Tab>", "Tab"),
                    ("<↑/↓/j/k>", "Select"),
                    ("</>", "Filter"),
                    ("<Enter>", "Inspect Node/Svc"),
                    ("<d>", "Describe"),
                    ("<y>", "YAML"),
                    ("<r>", "Refresh"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            // The view's own footer and card carry its keys; only the
            // app-wide ones live here.
            ActiveView::Changed(_) => {
                Some(&[("<:>", "Cmd"), ("<?>", "Help"), ("<Esc>", "Back")][..])
            }
            ActiveView::Topology(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<←/→>", "Lane"),
                    ("<↑/↓>", "Node"),
                    ("<Enter>", "Inspect"),
                    ("<d>", "Describe"),
                    ("<y>", "YAML"),
                    ("<l>", "Logs"),
                    ("<r>", "Refresh"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::NodeInspector(_) => Some(&[("<:>", "Cmd"), ("<?>", "Help")][..]),
            ActiveView::Tree(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<↑/↓>", "Move"),
                    ("<t>", "Re-root"),
                    ("<Enter>", "Jump"),
                    ("<x>", "Actions"),
                    ("<l>", "Logs"),
                    ("<y>", "YAML"),
                    ("<d>", "Describe"),
                    ("<c>", "Copy"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::Assistant => Some(&[("<:>", "Cmd"), ("<?>", "Help")][..]),
            ActiveView::Describe(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<c>", "Copy"),
                    ("</>", "Search"),
                    ("<n/N>", "Next/Prev"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::Yaml(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<c>", "Copy"),
                    ("<e>", "Edit"),
                    ("</>", "Search"),
                    ("<n/N>", "Next/Prev"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::Table(table) => {
                if self.cluster_unreachable && table.raw_items.is_empty() {
                    Some(
                        &[
                            ("<:>", "Cmd"),
                            ("<r>", "Retry"),
                            ("<^x>", "SwitchCtx"),
                            ("<?>", "Help"),
                        ][..],
                    )
                } else {
                    match table.kind {
                        ResourceKind::Workloads => Some(
                            &[
                                ("<:>", "Cmd"),
                                ("<Tab>", "Segment"),
                                ("</>", "Filter"),
                                ("<Enter>", "Action"),
                                ("<l>", "Logs"),
                                ("<d>", "Describe"),
                                ("<y>", "YAML"),
                                ("<e>", "Edit"),
                                ("<^s>", "Scale"),
                                ("<^r>", "Restart"),
                                ("<^d>", "Delete"),
                                ("<?>", "Help"),
                            ][..],
                        ),
                        ResourceKind::Pods => {
                            if has_selected_pf {
                                Some(
                                    &[
                                        ("<:>", "Cmd"),
                                        ("</>", "Filter"),
                                        ("<l>", "Logs"),
                                        ("<s>", "Shell"),
                                        ("<m>", "Metrics"),
                                        ("<f>", "New PF"),
                                        ("<F>", "Close PF"),
                                        ("<d>", "Describe"),
                                        ("<y>", "YAML"),
                                        ("<e>", "Edit"),
                                        ("<^d>", "Delete"),
                                        ("<?>", "Help"),
                                    ][..],
                                )
                            } else {
                                Some(
                                    &[
                                        ("<:>", "Cmd"),
                                        ("</>", "Filter"),
                                        ("<l>", "Logs"),
                                        ("<s>", "Shell"),
                                        ("<m>", "Metrics"),
                                        ("<f>/<F>", "PortForward"),
                                        ("<d>", "Describe"),
                                        ("<y>", "YAML"),
                                        ("<e>", "Edit"),
                                        ("<^d>", "Delete"),
                                        ("<?>", "Help"),
                                    ][..],
                                )
                            }
                        }
                        ResourceKind::Deployments
                        | ResourceKind::DaemonSets
                        | ResourceKind::StatefulSets => Some(
                            &[
                                ("<:>", "Cmd"),
                                ("</>", "Filter"),
                                ("<Enter>", "Pods"),
                                ("<l>", "Logs"),
                                ("<d>", "Describe"),
                                ("<y>", "YAML"),
                                ("<e>", "Edit"),
                                ("<^s>", "Scale"),
                                ("<^r>", "Restart"),
                                ("<^d>", "Delete"),
                                ("<?>", "Help"),
                            ][..],
                        ),
                        ResourceKind::Jobs => Some(
                            &[
                                ("<:>", "Cmd"),
                                ("</>", "Filter"),
                                ("<l>", "Logs"),
                                ("<d>", "Describe"),
                                ("<y>", "YAML"),
                                ("<^d>", "Delete"),
                                ("<?>", "Help"),
                            ][..],
                        ),
                        ResourceKind::CronJobs => Some(
                            &[
                                ("<:>", "Cmd"),
                                ("</>", "Filter"),
                                ("<d>", "Describe"),
                                ("<y>", "YAML"),
                                ("<e>", "Edit"),
                                ("<^d>", "Delete"),
                                ("<?>", "Help"),
                            ][..],
                        ),
                        ResourceKind::Services => {
                            if has_selected_pf {
                                Some(
                                    &[
                                        ("<:>", "Cmd"),
                                        ("</>", "Filter"),
                                        ("<Enter>", "Endpoints"),
                                        ("<f>", "New PF"),
                                        ("<F>", "Close PF"),
                                        ("<d>", "Describe"),
                                        ("<y>", "YAML"),
                                        ("<e>", "Edit"),
                                        ("<^d>", "Delete"),
                                        ("<?>", "Help"),
                                    ][..],
                                )
                            } else {
                                Some(
                                    &[
                                        ("<:>", "Cmd"),
                                        ("</>", "Filter"),
                                        ("<Enter>", "Endpoints"),
                                        ("<f>/<F>", "PortForward"),
                                        ("<d>", "Describe"),
                                        ("<y>", "YAML"),
                                        ("<e>", "Edit"),
                                        ("<^d>", "Delete"),
                                        ("<?>", "Help"),
                                    ][..],
                                )
                            }
                        }
                        ResourceKind::Ingresses => Some(
                            &[
                                ("<:>", "Cmd"),
                                ("</>", "Filter"),
                                ("<d>", "Describe"),
                                ("<y>", "YAML"),
                                ("<e>", "Edit"),
                                ("<^d>", "Delete"),
                                ("<?>", "Help"),
                            ][..],
                        ),
                        ResourceKind::Namespaces => Some(
                            &[
                                ("<:>", "Cmd"),
                                ("</>", "Filter"),
                                ("<Enter>", "Pods"),
                                ("<y>", "YAML"),
                                ("<d>", "Describe"),
                                ("<^d>", "Delete"),
                                ("<?>", "Help"),
                            ][..],
                        ),
                        ResourceKind::Events => Some(
                            &[
                                ("<:>", "Cmd"),
                                ("</>", "Filter"),
                                ("<w>", "Triage"),
                                ("<R>", "Reasons"),
                                ("<Enter>", "Resource"),
                                ("<d>", "Describe"),
                                ("<l>", "Logs"),
                                ("<y>", "YAML"),
                                ("<c>", "Copy"),
                                ("<?>", "Help"),
                            ][..],
                        ),
                        ResourceKind::Nodes => Some(
                            &[
                                ("<:>", "Cmd"),
                                ("</>", "Filter"),
                                ("<Enter>", "Inspect"),
                                ("<m>", "Metrics"),
                                ("<d>", "Describe"),
                                ("<y>", "YAML"),
                                ("<x>", "Actions"),
                                ("<s>", "Shell"),
                                ("<S>", "SSH"),
                                ("<?>", "Help"),
                            ][..],
                        ),
                        _ => Some(
                            &[
                                ("<:>", "Cmd"),
                                ("</>", "Filter"),
                                ("<d>", "Describe"),
                                ("<y>", "YAML"),
                                ("<e>", "Edit"),
                                ("<^d>", "Delete"),
                                ("<?>", "Help"),
                            ][..],
                        ),
                    }
                }
            }
            ActiveView::Overview(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<s>", "Summarise"),
                    ("<c>", "Copy"),
                    ("<r>", "Refresh"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::Logs(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<c>", "Copy"),
                    ("<f>", "Follow"),
                    ("<t>", "Timestamps"),
                    ("</>", "Search"),
                    ("<n/N>", "Next/Prev"),
                    ("<s>", "Save"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::PortForwards(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<c>", "CopyURL"),
                    ("<d>", "Stop"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::Helm(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("</>", "Filter"),
                    ("<Enter>", "Inspect"),
                    ("<v>", "Values"),
                    ("<y>", "Manifest"),
                    ("<d>", "History"),
                    ("<R>", "Refresh"),
                    ("<r>", "Rollback"),
                    ("<^d>", "Uninstall"),
                    ("<c>", "CopyURL"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::HelmDetail(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("</>", "Search"),
                    ("<n/N>", "Next/Prev"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::Argo(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("</>", "Filter"),
                    ("<Enter>", "Details"),
                    ("<x>", "Actions / AI"),
                    ("<g>", "Git"),
                    ("<r>", "Reload"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            // `a` is advertised only when there is a UI URL to open.
            ActiveView::ArgoDetail(_) if self.tui_config.argo_ui_url.is_some() => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<1-4>", "Tabs"),
                    ("<x>", "Actions / AI"),
                    ("<s>", "Sync"),
                    ("<p>", "Auto-Sync"),
                    ("<R>", "Hard Refresh"),
                    ("<g>", "Git"),
                    ("<a>", "ArgoCD UI"),
                    ("<r>", "Reload"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::ArgoDetail(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<1-4>", "Tabs"),
                    ("<x>", "Actions / AI"),
                    ("<s>", "Sync"),
                    ("<p>", "Auto-Sync"),
                    ("<R>", "Hard Refresh"),
                    ("<g>", "Git"),
                    ("<r>", "Reload"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::Settings(_) => Some(&[("<:>", "Cmd"), ("<?>", "Help")][..]),
            ActiveView::TuiConfig(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<j/k>", "Select"),
                    ("<h/l>", "Adjust"),
                    ("<r>", "Reset"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
            ActiveView::Toolbox(_) => Some(
                &[
                    ("<:>", "Cmd"),
                    ("<c>", "CopyPath"),
                    ("<Esc>", "Back"),
                    ("<?>", "Help"),
                ][..],
            ),
        };

        render_statusbar(
            f,
            chunks[2],
            StatusBarProps {
                mode: &self.input_mode,
                command_input: &self.command_buffer,
                filter_input: &self.filter_buffer,
                matched_count,
                total_count,
                is_text_search,
                toast: toast_prop,
                custom_hints,
                suggestions: suggestions_prop,
                close_pf_button: close_pf_button_data.as_ref().map(|(l, s)| (l.as_str(), *s)),
                close_pf_rect: Some(&self.close_pf_button_rect),
                command_popup_max_width: Some(self.tui_config.command_popup_max_width),
                command_popup_max_visible: Some(self.tui_config.command_popup_max_visible),
                command_popup_density: Some(self.tui_config.command_popup_density),
            },
        );

        // 4. Render Modals & Overlays
        if let Some(modal) = &self.modal {
            render_modal(f, size, modal);
        } else if self.show_help {
            render_help_modal(f, size);
        } else if self.show_notifications {
            let shown = crate::ui::render_notifications_modal(
                f,
                size,
                &self.notifications,
                self.notifications_scroll,
            );
            self.notifications_rows = shown.rows;
            self.notifications_scroll = shown.scroll;
            self.notifications
                .mark_seen(shown.scroll, shown.rows, self.notifications_seen_upto);
        }

        // An agent's approval prompt, over every view and dialog. Before the
        // selection pass, so a drag still copies what is on screen.
        self.consents.shown();
        if let Some(pending) = self.consents.front() {
            crate::ui::dialogs::render_consent(
                f,
                size,
                pending,
                self.consents.seconds_left(),
                self.consents.ready_in(self.consent_arm_delay),
            );
        }

        // 5. Global drag-to-copy selection overlay: highlight the selected
        // cells on the final buffer and capture their text so mouse-up
        // copies exactly what the user sees.
        if let Some((anchor, cursor)) = self.screen_selection {
            let text = apply_screen_selection(f.buffer_mut(), anchor, cursor);
            *self.screen_selection_text.borrow_mut() = text;
        }
    }

    pub fn render_view_body(
        &self,
        f: &mut Frame,
        area: Rect,
        view: &ActiveView,
        context: &str,
        cluster_name: &str,
        server_url: &str,
        cluster_unreachable: bool,
        connection_attempt_start: Instant,
        assistant_state: &crate::views::assistant_view::AssistantViewState,
        ai_settings: &crate::ai_config::AiSettings,
    ) {
        f.render_widget(ratatui::widgets::Clear, area);
        match view {
            ActiveView::Table(table) => {
                if cluster_unreachable && table.raw_items.is_empty() {
                    let elapsed = connection_attempt_start.elapsed().as_secs();
                    crate::views::cracked_lens::render_cracked_lens(
                        f,
                        area,
                        context,
                        cluster_name,
                        server_url,
                        elapsed,
                    );
                } else {
                    render_resource_table(f, area, table);
                }
            }
            ActiveView::Yaml(yaml) => render_yaml_view(f, area, yaml),
            ActiveView::Describe(desc) => render_describe_view(f, area, desc),
            ActiveView::Logs(logs) => render_logs_view(f, area, logs),
            ActiveView::PortForwards(pf) => render_port_forward_view(f, area, pf),
            ActiveView::Helm(helm) => render_helm_view(f, area, helm),
            ActiveView::HelmDetail(detail) => render_helm_detail_view(f, area, detail),
            ActiveView::Argo(argo) => argo_view::render_argo_view(f, area, argo),
            ActiveView::ArgoDetail(detail) => argo_detail_view::render_argo_detail_view_with(
                f,
                area,
                detail,
                self.tui_config.argo_ui_url.is_some(),
            ),
            ActiveView::Overview(ov) => render_overview_view(f, area, ov),
            ActiveView::Toolbox(tb) => render_toolbox_view(f, area, tb),
            ActiveView::Assistant => render_assistant_view(f, area, assistant_state, ai_settings),
            ActiveView::Settings(s) => render_settings_view(f, area, s),
            ActiveView::TuiConfig(s) => render_tui_config_view(f, area, s, &self.tui_config),
            ActiveView::Tree(tree) => render_tree_view(f, area, tree),
            ActiveView::NodeInspector(ni) => render_node_inspector_view(f, area, ni),
            ActiveView::Topology(topo) => topology_view::render_topology_view(f, area, topo),
            ActiveView::GpuInfo(gpu) => gpu_view::render(f, area, gpu),
            ActiveView::Cost(cost) => cost_view::render(f, area, cost),
            ActiveView::Bgp(bgp) => render_bgp_view(f, area, bgp),
            ActiveView::Top(top) => top_view::render_top_view(f, area, top),
            ActiveView::Changed(changed) => render_changed_view(f, area, changed),
        }
    }
}

/// Highlight the terminal-style linear range between `anchor` and `cursor`
/// (both screen cells, in either order) directly on the buffer and return the
/// covered text, one string per row joined with newlines, trailing whitespace
/// trimmed per row. First row starts at the selection start column, middle
/// rows span the full width, last row ends at the selection end column.
pub fn apply_screen_selection(
    buf: &mut ratatui::buffer::Buffer,
    anchor: (u16, u16),
    cursor: (u16, u16),
) -> String {
    use ratatui::layout::Position;

    let area = buf.area;
    if area.width == 0 || area.height == 0 {
        return String::new();
    }
    let clamp = |(x, y): (u16, u16)| {
        (
            x.clamp(area.left(), area.right() - 1),
            y.clamp(area.top(), area.bottom() - 1),
        )
    };
    let a = clamp(anchor);
    let c = clamp(cursor);
    let (start, end) = if (a.1, a.0) <= (c.1, c.0) {
        (a, c)
    } else {
        (c, a)
    };

    let mut out = String::new();
    for y in start.1..=end.1 {
        let x0 = if y == start.1 { start.0 } else { area.left() };
        let x1 = if y == end.1 { end.0 } else { area.right() - 1 };
        let mut line = String::new();
        for x in x0..=x1 {
            if let Some(cell) = buf.cell(Position::new(x, y)) {
                line.push_str(cell.symbol());
            }
        }
        buf.set_style(
            ratatui::layout::Rect::new(x0, y, x1 - x0 + 1, 1),
            Style::default().add_modifier(Modifier::REVERSED),
        );
        out.push_str(line.trim_end());
        if y != end.1 {
            out.push('\n');
        }
    }
    out
}

fn base64_encode_bytes(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };
        out.push(ALPHABET[(b0 >> 2) as usize] as char);
        out.push(ALPHABET[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(((b1 & 15) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(b2 & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn copy_via_osc52(text: &str) {
    use std::io::Write;
    let b64 = base64_encode_bytes(text.as_bytes());
    let osc52 = format!("\x1b]52;c;{}\x07", b64);
    if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
        let _ = tty.write_all(osc52.as_bytes());
        let _ = tty.flush();
    } else {
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(osc52.as_bytes());
        let _ = stdout.flush();
    }
}

pub fn copy_to_clipboard(text: &str) -> std::io::Result<()> {
    // 1. Emit OSC 52 sequence directly to terminal emulator (works on macOS, Linux, Windows, iTerm2, Alacritty, Kitty, WezTerm, Ghostty, tmux, SSH)
    copy_via_osc52(text);

    // 2. Native OS clipboard command
    #[cfg(target_os = "macos")]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};
        if let Ok(mut child) = Command::new("pbcopy").stdin(Stdio::piped()).spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
                drop(stdin); // Explicitly close stdin so pbcopy gets EOF and doesn't hang!
            }
            let _ = child.wait();
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};
        if let Ok(mut child) = Command::new("wl-copy").stdin(Stdio::piped()).spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
                drop(stdin);
            }
            let _ = child.wait();
            return Ok(());
        }
        if let Ok(mut child) = Command::new("xclip")
            .arg("-selection")
            .arg("clipboard")
            .stdin(Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
                drop(stdin);
            }
            let _ = child.wait();
            return Ok(());
        }
        Ok(())
    }
}

pub fn get_clipboard_text() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("pbpaste").output() {
            if output.status.success() {
                let s = String::from_utf8_lossy(&output.stdout).to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Ok(output) = std::process::Command::new("wl-paste").output() {
            if output.status.success() {
                let s = String::from_utf8_lossy(&output.stdout).to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
        if let Ok(output) = std::process::Command::new("xclip")
            .arg("-selection")
            .arg("clipboard")
            .arg("-o")
            .output()
        {
            if output.status.success() {
                let s = String::from_utf8_lossy(&output.stdout).to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    None
}

pub fn parse_involved_object(item: &serde_json::Value) -> (String, String) {
    if let Some(obj_str) = item.get("object").and_then(|v| v.as_str()) {
        if let Some((kind, name)) = obj_str.split_once('/') {
            return (kind.to_string(), name.to_string());
        }
    }
    if let Some(inv) = item.get("involvedObject") {
        let kind = inv.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let name = inv.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if !kind.is_empty() || !name.is_empty() {
            return (kind.to_string(), name.to_string());
        }
    }
    ("".to_string(), "".to_string())
}

pub fn format_event_summary(item: &serde_json::Value) -> String {
    let age = item.get("age").and_then(|v| v.as_str()).unwrap_or("");
    let type_str = item
        .get("type")
        .or_else(|| item.get("type_"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let reason = item.get("reason").and_then(|v| v.as_str()).unwrap_or("");
    let (obj_kind, obj_name) = parse_involved_object(item);
    let obj = if !obj_kind.is_empty() {
        format!("{}/{}", obj_kind, obj_name)
    } else {
        "".to_string()
    };
    let ns = item.get("namespace").and_then(|v| v.as_str()).unwrap_or("");
    let msg = item.get("message").and_then(|v| v.as_str()).unwrap_or("");

    format!(
        "[{}] [{}] {} {} ({}): {}",
        age, type_str, reason, obj, ns, msg
    )
}

pub(crate) fn extract_usage_metrics(
    v: &serde_json::Value,
) -> Option<(usize, usize, usize, usize, Option<u64>)> {
    let usage = v
        .get("usage")
        .or_else(|| v.get("model_usage"))
        .or_else(|| v.get("token_usage"))
        .or_else(|| v.get("tokens"))?;

    let prompt = usage
        .get("inputTokens")
        .or_else(|| usage.get("prompt_tokens"))
        .or_else(|| usage.get("input_tokens"))
        .or_else(|| usage.get("promptTokens"))
        .and_then(|n| n.as_u64())
        .unwrap_or(0) as usize;

    let completion = usage
        .get("outputTokens")
        .or_else(|| usage.get("completion_tokens"))
        .or_else(|| usage.get("output_tokens"))
        .or_else(|| usage.get("completionTokens"))
        .and_then(|n| n.as_u64())
        .unwrap_or(0) as usize;

    let cached = usage
        .get("cacheReadTokens")
        .or_else(|| usage.get("cached_tokens"))
        .or_else(|| usage.get("cache_read_input_tokens"))
        .and_then(|n| n.as_u64())
        .unwrap_or(0) as usize;

    let total = usage
        .get("totalTokens")
        .or_else(|| usage.get("total_tokens"))
        .and_then(|n| n.as_u64())
        .map(|n| n as usize)
        .unwrap_or(prompt + completion);

    let duration = v
        .get("duration_ms")
        .or_else(|| v.get("durationMs"))
        .or_else(|| usage.get("duration_ms"))
        .or_else(|| usage.get("durationMs"))
        .and_then(|n| n.as_u64());

    Some((prompt, completion, cached, total, duration))
}

pub fn parse_ready_ratio(s: &str) -> (i64, i64) {
    let mut parts = s.split('/');
    let have = parts
        .next()
        .and_then(|p| p.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let want = parts
        .next()
        .and_then(|p| p.trim().parse::<i64>().ok())
        .unwrap_or(0);
    (have, want)
}

/// The `(kind, namespace)` pairs whose cached lists an apply invalidates:
/// one per document that was applied, in that document's EFFECTIVE
/// namespace — its own `metadata.namespace`, else `fallback_ns` — by the same
/// rule `apply_documents` uses to place it. Results arrive one per document,
/// in order, so the two are zipped.
///
/// Invalidating every applied document under the YAML view's namespace left a
/// multi-document manifest, or one editing a resource in another namespace,
/// showing the pre-apply list in the namespace that actually changed.
pub fn applied_document_scopes(
    docs: &[serde_json::Value],
    fallback_ns: Option<&str>,
    results: &[srelens_kube::manifest::ApplyDoc],
) -> Vec<(String, String)> {
    let fallback = fallback_ns.unwrap_or("");
    results
        .iter()
        .enumerate()
        .filter(|(_, result)| result.applied)
        .map(|(index, result)| {
            let ns = docs
                .get(index)
                .and_then(|doc| doc.get("metadata"))
                .and_then(|m| m.get("namespace"))
                .and_then(|ns| ns.as_str())
                .unwrap_or(fallback);
            (result.kind.clone(), ns.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applied(kind: &str, name: &str, applied: bool) -> srelens_kube::manifest::ApplyDoc {
        srelens_kube::manifest::ApplyDoc {
            kind: kind.to_string(),
            name: name.to_string(),
            applied,
            conflict: None,
            error: None,
        }
    }

    /// A manifest with documents in namespaces `a` and `b`, applied from a
    /// view in namespace `c`, invalidates `a` and `b` — not `c` twice. A
    /// document naming no namespace lands where the apply put it: the
    /// fallback.
    #[test]
    fn each_applied_document_is_invalidated_in_its_own_namespace() {
        let docs = vec![
            serde_json::json!({"kind": "Deployment", "metadata": {"name": "web", "namespace": "a"}}),
            serde_json::json!({"kind": "Service", "metadata": {"name": "web", "namespace": "b"}}),
            serde_json::json!({"kind": "ConfigMap", "metadata": {"name": "web"}}),
        ];
        let results = vec![
            applied("Deployment", "web", true),
            applied("Service", "web", true),
            applied("ConfigMap", "web", true),
        ];

        let scopes = applied_document_scopes(&docs, Some("c"), &results);

        assert_eq!(
            scopes,
            vec![
                ("Deployment".to_string(), "a".to_string()),
                ("Service".to_string(), "b".to_string()),
                ("ConfigMap".to_string(), "c".to_string()),
            ]
        );
    }

    #[test]
    fn a_document_that_failed_to_apply_invalidates_nothing() {
        let docs = vec![
            serde_json::json!({"kind": "Deployment", "metadata": {"name": "web", "namespace": "a"}}),
            serde_json::json!({"kind": "Service", "metadata": {"name": "web", "namespace": "b"}}),
        ];
        let results = vec![
            applied("Deployment", "web", false),
            applied("Service", "web", true),
        ];

        let scopes = applied_document_scopes(&docs, None, &results);

        assert_eq!(scopes, vec![("Service".to_string(), "b".to_string())]);
    }

    #[test]
    fn test_delete_prev_word_simple() {
        let mut s = String::from("pods");
        delete_prev_word(&mut s);
        assert_eq!(s, "");
    }

    #[test]
    fn test_delete_prev_word_multiple_words() {
        let mut s = String::from("pods -n default");
        delete_prev_word(&mut s);
        assert_eq!(s, "pods -n ");

        delete_prev_word(&mut s);
        assert_eq!(s, "pods ");

        delete_prev_word(&mut s);
        assert_eq!(s, "");
    }

    #[test]
    fn test_delete_prev_word_with_trailing_spaces() {
        let mut s = String::from("context my-cluster   ");
        delete_prev_word(&mut s);
        assert_eq!(s, "context ");
    }

    #[test]
    fn test_delete_prev_word_empty_or_whitespace() {
        let mut s = String::new();
        delete_prev_word(&mut s);
        assert_eq!(s, "");

        let mut s2 = String::from("     ");
        delete_prev_word(&mut s2);
        assert_eq!(s2, "");
    }

    #[test]
    fn test_delete_prev_word_crd_or_symbol_name() {
        let mut s = String::from("crds cilium.io");
        delete_prev_word(&mut s);
        assert_eq!(s, "crds ");
    }

    #[test]
    fn test_is_word_delete_key_variants() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        // macOS: Option + Backspace (Alt modifier)
        let opt_backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT);
        assert!(is_word_delete_key(&opt_backspace));

        // Windows / Linux: Ctrl + Backspace
        let ctrl_backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL);
        assert!(is_word_delete_key(&ctrl_backspace));

        // Unix / Readline: Ctrl + w
        let ctrl_w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert!(is_word_delete_key(&ctrl_w));

        let ctrl_upper_w = KeyEvent::new(KeyCode::Char('W'), KeyModifiers::CONTROL);
        assert!(is_word_delete_key(&ctrl_upper_w));

        // Terminal fallback: Ctrl + h
        let ctrl_h = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
        assert!(is_word_delete_key(&ctrl_h));

        // Regular Backspace should NOT trigger word deletion
        let regular_backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
        assert!(!is_word_delete_key(&regular_backspace));

        // Regular 'w' key should NOT trigger word deletion
        let regular_w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE);
        assert!(!is_word_delete_key(&regular_w));
    }
}
