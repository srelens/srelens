//! Integration tests for `App`'s input handling: construction, key handling,
//! command and filter modes, modals, navigation and the background-update
//! handlers that feed state back into the app. Nothing here talks to a
//! cluster; every cluster-bound path ends in the error/toast state the app
//! shows when the context cannot be resolved.

mod common;

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Style;
use serde_json::{json, Value};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

use srectl::app::{ActiveView, App, SuspendAction};
use srectl::commands::{
    command_suggestions_with_crds, CommandTarget, CrdMeta, PrinterColumn, ResourceKind,
};
use srectl::event::AppEvent;
use srectl::ui::{ContainerAction, InputMode, Modal};
use srectl::views::metrics_panel_view::MetricsTimeRange;
use srectl::views::overview_view::ClusterOverviewData;
use srectl::views::resource_table::WorkloadSegment;
use srectl::views::{
    DescribeViewState, LogsViewState, NodeInspectorState, ResourceTableState, YamlViewState,
};
use srectl::CommandPopupDensity;
use srelens_kube::contexts::ContextDto;

use common::{ch, ctrl, key, press, shift, type_str};

// ---------------------------------------------------------------------------
// Local helpers
// ---------------------------------------------------------------------------

fn table(app: &App) -> &ResourceTableState {
    match &app.active_view {
        ActiveView::Table(t) => t,
        _ => panic!("expected a table view"),
    }
}

fn table_mut(app: &mut App) -> &mut ResourceTableState {
    match &mut app.active_view {
        ActiveView::Table(t) => t,
        _ => panic!("expected a table view"),
    }
}

fn set_table(app: &mut App, kind: ResourceKind, items: Vec<Value>) {
    let mut t = ResourceTableState::new(kind);
    t.set_items(items, "");
    app.active_view = ActiveView::Table(t);
}

/// Set the active table *and* prime the informer cache for its kind. Popping
/// back to a table re-runs `restart_active_watch`, which clears the rows
/// unless the cache can re-prime them, so any test that navigates away and
/// comes back needs the cache seeded too.
fn seed_table(app: &mut App, kind: ResourceKind, items: Vec<Value>) {
    if let Some(watch_kind) = kind.watch_kind() {
        app.resource_cache.insert(
            (
                app.active_context.clone(),
                app.active_namespace.clone(),
                watch_kind.to_string(),
            ),
            items.clone(),
        );
    }
    set_table(app, kind, items);
}

fn toast(app: &App) -> String {
    app.toast
        .as_ref()
        .map(|(m, _, _)| m.clone())
        .unwrap_or_default()
}

fn ago(secs: u64) -> Instant {
    Instant::now()
        .checked_sub(Duration::from_secs(secs))
        .expect("monotonic clock older than a few seconds")
}

fn ctx(name: &str, cluster: &str, namespace: &str) -> ContextDto {
    ContextDto {
        name: name.to_string(),
        stable_id: format!("file/{}", name),
        key: format!("file/{}", name),
        pinned_id: None,
        cluster: cluster.to_string(),
        server: format!("https://{}.example.invalid", cluster),
        namespace: namespace.to_string(),
        is_current: false,
        is_local: false,
        provider: None,
        distribution: None,
        // Deliberately free of the substrings the picker tests filter on:
        // the picker matches the source file too, so "kubeconfig" (which
        // contains "be") would match every context.
        source_file: "cluster-config.yaml".to_string(),
        auth_kind: "token".to_string(),
    }
}

fn pods(names: &[&str]) -> Vec<Value> {
    names
        .iter()
        .map(|n| json!({ "name": n, "namespace": "default", "status": "Running" }))
        .collect()
}

fn widget_crd() -> CrdMeta {
    CrdMeta {
        crd_name: "widgets.example.com".to_string(),
        group: "example.com".to_string(),
        version: "v1".to_string(),
        kind: "Widget".to_string(),
        plural: "widgets".to_string(),
        singular: "widget".to_string(),
        namespaced: true,
        short_names: vec!["wd".to_string()],
        printer_columns: vec![PrinterColumn {
            name: "Size".to_string(),
            json_path: ".spec.size".to_string(),
            col_type: "integer".to_string(),
            priority: 0,
            description: None,
        }],
        created_at: None,
    }
}

/// Wait (bounded) for the background task that emits `title` to report in.
async fn await_action_result(
    rx: &mut UnboundedReceiver<AppEvent>,
    title: &str,
) -> Result<String, String> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match rx.recv().await {
                Some(AppEvent::ActionResult { title: t, result })
                    if t == title
                        || t.split_once(':').map(|(a, _)| a == title).unwrap_or(false) =>
                {
                    return result
                }
                Some(_) => continue,
                None => panic!("event channel closed"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no '{}' event within 10s", title))
}

// ---------------------------------------------------------------------------
// App::new
// ---------------------------------------------------------------------------

#[tokio::test]
async fn new_with_an_explicit_namespace_opens_the_pods_table_and_starts_its_watch() {
    let _settings = common::env::isolate_settings();
    let (app, _rx) = common::app().await;
    assert_eq!(app.active_context, "test-cluster");
    assert_eq!(app.active_namespace, "default");
    assert_eq!(app.last_active_namespace, "default");
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert!(
        table(&app).is_loading,
        "no cache yet, so the table is loading"
    );
    assert!(app.nav_stack.is_empty());
    assert!(app.is_running);
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.cluster_version, "Connecting...");
    assert_eq!(
        app.cluster_name, "kubernetes",
        "unknown context falls back to a generic cluster name"
    );
    assert_eq!(
        app.current_watch_channel.as_deref(),
        Some("watch:test-cluster:default:pods")
    );
    assert!(app
        .active_watch_channels
        .contains("watch:test-cluster:default:pods"));
    assert_eq!(
        app.active_watch_pool,
        vec!["watch:test-cluster:default:pods".to_string()]
    );
}

#[tokio::test]
async fn new_without_a_namespace_opens_namespaces_and_all_namespaces_clears_the_namespace() {
    let _settings = common::env::isolate_settings();
    let (tx, _rx) = unbounded_channel();
    let app = common::theme::new_app(None, None, true, None, vec![], tx)
        .await
        .expect("app");
    assert_eq!(
        app.active_context, "default",
        "no kubeconfig means the fallback context"
    );
    assert_eq!(app.active_namespace, "");
    assert_eq!(app.last_active_namespace, "default");
    assert_eq!(table(&app).kind, ResourceKind::Namespaces);
    assert_eq!(
        app.current_watch_channel.as_deref(),
        Some("watch:default::namespaces")
    );

    let (tx, _rx) = unbounded_channel();
    let app = common::theme::new_app(
        Some("c".into()),
        None,
        false,
        Some(ResourceKind::Nodes),
        vec![],
        tx,
    )
    .await
    .expect("app");
    assert_eq!(app.active_namespace, "");
    assert_eq!(
        table(&app).kind,
        ResourceKind::Nodes,
        "an explicit initial resource wins"
    );
}

#[tokio::test]
async fn new_reads_contexts_from_kubeconfig_and_prefers_the_current_one() {
    let _settings = common::env::isolate_settings();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config");
    std::fs::write(
        &path,
        r#"apiVersion: v1
kind: Config
current-context: staging
clusters:
- name: staging-cluster
  cluster: {server: "https://127.0.0.1:1"}
- name: prod-cluster
  cluster: {server: "https://127.0.0.1:2"}
contexts:
- name: staging
  context: {cluster: staging-cluster, user: u, namespace: team-a}
- name: prod
  context: {cluster: prod-cluster, user: u}
users:
- name: u
  user: {token: abc}
"#,
    )
    .expect("write kubeconfig");

    let (tx, _rx) = unbounded_channel();
    let app = common::theme::new_app(None, None, false, None, vec![path.clone()], tx)
        .await
        .expect("app");
    assert_eq!(app.contexts.len(), 2);
    assert_eq!(app.active_context, "staging");
    assert_eq!(app.cluster_name, "staging-cluster");
    assert_eq!(app.server_url, "https://127.0.0.1:1");
    let staging = app
        .contexts
        .iter()
        .find(|c| c.name == "staging")
        .expect("staging");
    assert!(staging.is_current);
    assert_eq!(staging.namespace, "team-a");
    assert_eq!(staging.source_file, path.to_string_lossy());
    assert_eq!(staging.auth_kind, "token");
    assert_eq!(app.kubeconfig_paths, vec![path]);

    let (tx, _rx) = unbounded_channel();
    let app = common::theme::new_app(
        Some("prod".into()),
        None,
        false,
        None,
        vec![dir.path().join("config")],
        tx,
    )
    .await
    .expect("app");
    assert_eq!(app.cluster_name, "prod-cluster");
    assert_eq!(app.server_url, "https://127.0.0.1:2");
}

#[tokio::test]
async fn startup_background_fetches_report_failures_that_the_handlers_apply() {
    let _settings = common::env::isolate_settings();
    let (mut app, mut rx) = common::app().await;

    let info = await_action_result(&mut rx, "cluster_info_failed").await;
    let err = info.expect_err("no cluster means the info fetch fails");
    assert!(!err.is_empty());
    app.handle_cluster_info_failure(&err);
    assert!(!app.is_connected);
    assert!(
        !app.cluster_unreachable,
        "still inside the connection grace period"
    );

    let overview = await_action_result(&mut rx, "cluster_overview_updated")
        .await
        .expect("overview payload");
    app.handle_cluster_overview_update(&overview);
    let data = app
        .cluster_overview_data
        .as_ref()
        .expect("overview data stored");
    assert_eq!(data.context_name, "test-cluster");
    assert_eq!(data.cluster_name, "kubernetes");
    assert!(!data.is_reachable);
    assert_eq!(data.node_count, 0);
    assert!(!app.is_connected);
}

#[tokio::test]
async fn any_keypress_dismisses_the_drag_to_copy_selection() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.screen_selection = Some(((0, 0), (5, 5)));
    app.screen_selecting = true;
    press(&mut app, key(KeyCode::Null)).await;
    assert!(app.screen_selection.is_none());
    assert!(!app.screen_selecting);
}

// ---------------------------------------------------------------------------
// Tick and metric updates
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tick_expires_toasts_and_marks_the_cluster_unreachable_after_the_grace_period() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.toast = Some(("old".to_string(), ago(4), Style::default()));
    app.handle_tick();
    assert!(app.toast.is_none(), "toasts older than 3s are dropped");
    assert!(!app.cluster_unreachable);
    assert!(table(&app).is_loading);

    app.connection_attempt_start = ago(9);
    app.handle_tick();
    assert!(app.cluster_unreachable);
    assert!(!app.is_connected);
    assert!(
        !table(&app).is_loading,
        "an empty table stops spinning once the cluster is unreachable"
    );

    let screen = common::render_app(&mut app, 100, 30);
    assert!(screen.contains("test-cluster"), "screen: {}", screen);
}

#[tokio::test]
async fn tick_schedules_metric_refreshes_for_pod_and_node_views_and_modals() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.handle_tick();
    assert_eq!(
        app.pod_metrics_tick_counter, 1,
        "pods table wants pod metrics"
    );
    assert_eq!(app.node_metrics_tick_counter, 0);

    set_table(&mut app, ResourceKind::Nodes, vec![]);
    app.handle_tick();
    assert_eq!(app.pod_metrics_tick_counter, 1);
    assert_eq!(
        app.node_metrics_tick_counter, 1,
        "nodes table wants node metrics"
    );

    app.active_view = ActiveView::NodeInspector(NodeInspectorState::new("node-1".into()));
    app.handle_tick();
    assert_eq!(app.node_metrics_tick_counter, 2);

    app.active_view = ActiveView::Assistant;
    app.modal = Some(Modal::MetricsTimeline(
        srectl::views::MetricsPanelState::new(
            "Pod".into(),
            "pod-a".into(),
            Some("default".into()),
            vec![],
        ),
    ));
    app.handle_tick();
    assert_eq!(
        app.pod_metrics_tick_counter, 2,
        "a pod timeline modal wants pod metrics"
    );

    app.modal = Some(Modal::MetricsTimeline(
        srectl::views::MetricsPanelState::new("Node".into(), "node-1".into(), None, vec![]),
    ));
    app.handle_tick();
    assert_eq!(app.node_metrics_tick_counter, 3);

    app.modal = None;
    app.handle_tick();
    assert_eq!(
        app.pod_metrics_tick_counter, 2,
        "the assistant view needs neither"
    );
    assert_eq!(app.node_metrics_tick_counter, 3);
}

#[tokio::test]
async fn tick_schedules_helm_refreshes_and_keys_trigger_manual_refresh() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    let mut helm_state = srectl::views::helm_view::HelmViewState::new();
    let release_1 = srectl::views::helm_view::HelmReleaseItem {
        name: "nginx".into(),
        namespace: "default".into(),
        revision: 1,
        status: "deployed".into(),
        chart: "nginx-1.0.0".into(),
        chart_version: "1.0.0".into(),
        app_version: "1.25".into(),
        updated: "2026-01-01".into(),
    };
    helm_state.set_releases(vec![release_1.clone()]);
    app.active_view = ActiveView::Helm(helm_state);

    // 1. Tick increments helm_tick_counter and triggers fetch on tick 1
    app.handle_tick();
    assert_eq!(app.helm_tick_counter, 1);
    assert!(
        app.helm_refreshing,
        "helm_refreshing is set while fetch is in-flight"
    );

    // Existing releases remain visible during background refresh (zero flicker)
    if let ActiveView::Helm(h) = &app.active_view {
        assert!(
            !h.is_loading,
            "is_loading should stay false when releases are already loaded"
        );
        assert_eq!(h.releases.len(), 1);
    } else {
        panic!("expected Helm view");
    }

    // 2. handle_helm_releases_result finishes the refresh and preserves selection
    let summary_1 = srelens_kube::helm::HelmReleaseSummary {
        name: "nginx".into(),
        namespace: "default".into(),
        revision: 1,
        status: "deployed".into(),
        chart: "nginx-1.0.0".into(),
        chart_version: "1.0.0".into(),
        app_version: "1.25".into(),
        updated: "2026-01-01".into(),
    };
    let summary_2 = srelens_kube::helm::HelmReleaseSummary {
        name: "redis".into(),
        namespace: "default".into(),
        revision: 1,
        status: "deployed".into(),
        chart: "redis-1.0.0".into(),
        chart_version: "1.0.0".into(),
        app_version: "7.0".into(),
        updated: "2026-01-01".into(),
    };
    app.handle_helm_releases_result("test-cluster", "default", Ok(vec![summary_1, summary_2]));
    assert!(!app.helm_refreshing);
    if let ActiveView::Helm(h) = &app.active_view {
        assert_eq!(h.releases.len(), 2);
    } else {
        panic!("expected Helm view");
    }

    // 3. Advancing ticks: at tick 36 (35 ticks later), refresh fires again
    for _ in 0..34 {
        app.handle_tick();
    }
    assert_eq!(app.helm_tick_counter, 35);
    app.handle_tick();
    assert_eq!(app.helm_tick_counter, 36);
    assert!(app.helm_refreshing, "tick 36 triggers another refresh");

    // 4. Leaving Helm view resets the tick counter, while the in-flight guard is safely preserved until result handling
    app.active_view = ActiveView::Assistant;
    app.handle_tick();
    assert_eq!(app.helm_tick_counter, 0);
    assert!(
        app.helm_refreshing,
        "fetch initiated on tick 36 is still in-flight"
    );

    app.handle_helm_releases_result("test-cluster", "default", Ok(vec![]));
    assert!(
        !app.helm_refreshing,
        "handling result clears in-flight guard"
    );

    // 5. Manual refresh keys: 'R' (Shift+R) and Ctrl+r trigger immediate refresh with toast
    app.active_view = ActiveView::Helm(srectl::views::helm_view::HelmViewState::new());
    app.handle_key_event(common::ch('R')).await;
    assert!(app.helm_refreshing);
    assert!(app
        .toast
        .as_ref()
        .map(|(msg, _, _)| msg.contains("Refreshing Helm releases"))
        .unwrap_or(false));

    // While refresh is in-flight, subsequent 'R' does not spawn duplicate or reset guard
    app.toast = None;
    app.handle_key_event(common::ch('R')).await;
    assert!(app.helm_refreshing);
    assert!(app
        .toast
        .as_ref()
        .map(|(msg, _, _)| msg.contains("already in progress"))
        .unwrap_or(false));

    app.handle_helm_releases_result("test-cluster", "default", Ok(vec![]));
    assert!(!app.helm_refreshing);
    app.toast = None;
    app.handle_key_event(common::ctrl('r')).await;
    assert!(app.helm_refreshing);
    assert!(app
        .toast
        .as_ref()
        .map(|(msg, _, _)| msg.contains("Refreshing Helm releases"))
        .unwrap_or(false));

    // Lowercase 'r' on empty releases shows warn toast or rollback
    app.toast = None;
    app.handle_key_event(common::ch('r')).await;
    assert!(app.modal.is_none());
}

/// Put `app` in the Argo detail view of "payments", as Enter on it in
/// `:argo` would.
fn open_argo_detail(app: &mut App) {
    let mut state = srectl::views::argo_detail_view::ArgoDetailViewState::new(
        "payments".to_string(),
        "argocd".to_string(),
        None,
    );
    state.set_application(srelens_kube::argo::ArgoApplication::from_json(
        &serde_json::json!({
            "metadata": { "name": "payments", "namespace": "argocd" },
            "status": { "health": { "status": "Healthy" }, "sync": { "status": "Synced" } }
        }),
    ));
    app.active_view = ActiveView::ArgoDetail(state);
}

#[tokio::test]
async fn argo_detail_a_without_a_ui_url_points_at_config() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;
    open_argo_detail(&mut app);
    app.tui_config.argo_ui_url = None;

    let screen = common::render_app(&mut app, 220, 40);
    assert!(
        !screen.contains("<a> ArgoCD"),
        "not advertised without a URL"
    );

    press(&mut app, ch('a')).await;

    assert_eq!(
        toast(&app),
        "Set the ArgoCD UI URL in :config to open apps in the browser"
    );
    assert!(
        matches!(app.active_view, ActiveView::ArgoDetail(_)),
        "stays put"
    );
}

#[tokio::test]
async fn argo_detail_advertises_a_once_a_ui_url_is_set() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;
    open_argo_detail(&mut app);
    app.tui_config.argo_ui_url = Some("https://argocd.example.com".to_string());

    let screen = common::render_app(&mut app, 220, 40);
    assert!(screen.contains("<a> ArgoCD"), "title hint: {screen}");
    assert!(
        screen.contains("<a> ArgoCD UI"),
        "status-bar hint: {screen}"
    );
    // The link `a` opens (not pressed here: it would launch a real browser).
    assert_eq!(
        app.tui_config.argo_app_url("argocd", "payments").as_deref(),
        Some("https://argocd.example.com/applications/payments")
    );
}

#[tokio::test]
async fn config_edit_keys_reach_every_text_field() {
    // The gate once named fields "4 or 5"; after a field was inserted at 4,
    // the hub kubeconfig (6) could not be edited or cleared from the keys.
    use srectl::views::tui_config_view::{
        FIELD_ARGO_HUB_CONTEXT, FIELD_ARGO_HUB_KUBECONFIG, FIELD_ARGO_UI_URL, FIELD_STARTUP_UPDATES,
    };
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;
    common::type_str(&mut app, ":config").await;
    press(&mut app, key(KeyCode::Enter)).await;

    for field in [
        FIELD_ARGO_HUB_CONTEXT,
        FIELD_ARGO_HUB_KUBECONFIG,
        FIELD_ARGO_UI_URL,
    ] {
        if let ActiveView::TuiConfig(ref mut c) = app.active_view {
            c.selected_field = field;
        }
        press(&mut app, ch('e')).await;
        match &app.active_view {
            ActiveView::TuiConfig(c) => assert!(c.is_editing, "field {field} opens the editor"),
            _ => panic!("expected :config"),
        }
        press(&mut app, key(KeyCode::Esc)).await;
    }

    // A toggle is not a text field: `e` does not open the editor on it.
    if let ActiveView::TuiConfig(ref mut c) = app.active_view {
        c.selected_field = FIELD_STARTUP_UPDATES;
    }
    press(&mut app, ch('e')).await;
    match &app.active_view {
        ActiveView::TuiConfig(c) => assert!(!c.is_editing),
        _ => panic!("expected :config"),
    }

    // A rejected URL keeps the modal open and says why; nothing is saved.
    if let ActiveView::TuiConfig(ref mut c) = app.active_view {
        c.selected_field = FIELD_ARGO_UI_URL;
    }
    press(&mut app, ch('e')).await;
    common::type_str(&mut app, "argo.local").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(
        toast(&app).contains("must start with https://"),
        "{}",
        toast(&app)
    );
    match &app.active_view {
        ActiveView::TuiConfig(c) => assert!(c.is_editing, "modal stays open"),
        _ => panic!("expected :config"),
    }
    assert_eq!(app.tui_config.argo_ui_url, None);

    // Fixed and saved: the toast names the field.
    if let ActiveView::TuiConfig(ref mut c) = app.active_view {
        c.clear_input();
    }
    common::type_str(&mut app, "https://argocd.example.com").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(toast(&app), "Saved ArgoCD UI URL");
    assert_eq!(
        app.tui_config.argo_ui_url.as_deref(),
        Some("https://argocd.example.com")
    );
}

#[tokio::test]
async fn config_timeout_change_says_the_value_now_in_effect() {
    use srectl::views::tui_config_view::FIELD_ARGO_TIMEOUT;
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;
    common::type_str(&mut app, ":config").await;
    press(&mut app, key(KeyCode::Enter)).await;
    if let ActiveView::TuiConfig(ref mut c) = app.active_view {
        c.selected_field = FIELD_ARGO_TIMEOUT;
    }

    press(&mut app, ch('l')).await;
    assert_eq!(toast(&app), "ArgoCD fetch timeout: 5s");
    press(&mut app, ch('l')).await;
    assert_eq!(toast(&app), "ArgoCD fetch timeout: 10s");
    assert_eq!(
        srelens_kube::argo::argo_timeout(),
        std::time::Duration::from_secs(10)
    );

    press(&mut app, ch('c')).await;
    assert!(
        toast(&app).starts_with("Reset ArgoCD fetch timeout to inherit ("),
        "{}",
        toast(&app)
    );
    assert_eq!(app.tui_config.argo_timeout_secs, None);
}

#[tokio::test]
async fn tick_schedules_argo_detail_refreshes_silently() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    let mut state = srectl::views::argo_detail_view::ArgoDetailViewState::new(
        "my-app".to_string(),
        "argocd".to_string(),
        None,
    );

    let mut app_data = srelens_kube::argo::ArgoApplication::from_json(&serde_json::json!({
        "metadata": { "name": "my-app", "namespace": "argocd" },
        "status": {
            "health": { "status": "Degraded", "message": "1 pod crashing" },
            "sync": { "status": "OutOfSync" }
        }
    }));
    state.set_application(app_data.clone());
    app.active_view = ActiveView::ArgoDetail(state);

    // 1. First tick triggers silent refresh
    app.handle_tick();
    assert_eq!(app.argo_tick_counter, 1);
    assert!(
        app.argo_refreshing,
        "argo_refreshing must be true while detail fetch is in-flight"
    );

    if let ActiveView::ArgoDetail(detail) = &app.active_view {
        assert!(
            !detail.is_loading,
            "silent background refresh must not trigger loading spinner flicker"
        );
        assert_eq!(
            detail.application.as_ref().unwrap().health_status,
            "Degraded"
        );
    } else {
        panic!("expected ArgoDetail view");
    }

    // 2. Updated application payload arrives (e.g. app recovered to Healthy & Synced)
    app_data.health_status = "Healthy".to_string();
    app_data.sync_status = "Synced".to_string();
    app.handle_argo_detail_result("fake-cluster", "argocd", "my-app", Ok(app_data));

    assert!(
        !app.argo_refreshing,
        "argo_refreshing is cleared after result is applied"
    );
    if let ActiveView::ArgoDetail(detail) = &app.active_view {
        assert_eq!(
            detail.application.as_ref().unwrap().health_status,
            "Healthy"
        );
        assert_eq!(detail.application.as_ref().unwrap().sync_status, "Synced");
    } else {
        panic!("expected ArgoDetail view");
    }

    // 3. Advancing 40 ticks triggers the next periodic background refresh
    for _ in 0..39 {
        app.handle_tick();
    }
    assert_eq!(app.argo_tick_counter, 40);
    app.handle_tick();
    assert_eq!(app.argo_tick_counter, 41);
    assert!(
        app.argo_refreshing,
        "tick 41 triggers another periodic refresh"
    );
}

#[tokio::test]
async fn failed_helm_refresh_keeps_rows_stale_and_blocks_rollback_until_success() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::Helm(srectl::views::helm_view::HelmViewState::new());
    let release = srelens_kube::helm::HelmReleaseSummary {
        name: "web".into(),
        namespace: "default".into(),
        revision: 3,
        status: "deployed".into(),
        chart: "web".into(),
        chart_version: "1".into(),
        app_version: "1".into(),
        updated: "today".into(),
    };
    app.handle_helm_releases_result("test-cluster", "default", Ok(vec![release.clone()]));
    app.handle_helm_releases_result("test-cluster", "default", Err("access denied".into()));
    let text = common::render_app(&mut app, 160, 30);
    assert!(
        text.contains("stale") && text.contains("access denied") && text.contains("web"),
        "{text}"
    );
    press(&mut app, ch('r')).await;
    assert!(app.modal.is_none());
    // A confirmation opened before the refresh failed must be blocked too.
    app.execute_modal_confirm("helm-rollback:web:default:2".into())
        .await;
    assert!(app
        .toast
        .as_ref()
        .unwrap()
        .0
        .contains("Refresh Helm releases successfully"));
    app.refresh_helm_releases();
    if let ActiveView::Helm(helm) = &app.active_view {
        assert!(helm.error.is_some());
    }
    press(&mut app, ch('r')).await;
    assert!(app.modal.is_none());
    app.handle_helm_releases_result("test-cluster", "default", Ok(vec![release]));
    press(&mut app, ch('r')).await;
    assert!(
        matches!(app.modal, Some(Modal::Confirm { ref action_name, .. }) if action_name == "helm-rollback:web:default:2")
    );
}

#[tokio::test]
async fn helm_refresh_in_flight_survives_namespace_switch_and_refetches_new_target() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::Helm(srectl::views::helm_view::HelmViewState::new());
    app.active_context = "test-cluster".into();
    app.active_namespace = "default".into();

    // 1. Initial refresh starts for "default"
    app.refresh_helm_releases();
    assert!(app.helm_refreshing);

    // 2. User switches namespace to "kube-system" while refresh is in-flight
    app.switch_namespace("kube-system".into()).await;
    assert_eq!(app.active_namespace, "kube-system");
    // In-flight guard prevented duplicate concurrent fetch during switch
    assert!(app.helm_refreshing);

    // 3. Stale result for "default" arrives
    let summary = srelens_kube::helm::HelmReleaseSummary {
        name: "stale-nginx".into(),
        namespace: "default".into(),
        revision: 1,
        status: "deployed".into(),
        chart: "nginx-1.0.0".into(),
        chart_version: "1.0.0".into(),
        app_version: "1.25".into(),
        updated: "2026-01-01".into(),
    };
    app.handle_helm_releases_result("test-cluster", "default", Ok(vec![summary]));

    // Stale result is NOT applied to kube-system, and a fresh refresh is triggered for kube-system
    if let ActiveView::Helm(h) = &app.active_view {
        assert!(
            h.releases.is_empty(),
            "stale releases for old namespace should not be applied"
        );
    } else {
        panic!("expected Helm view");
    }
    assert!(
        app.helm_refreshing,
        "new fetch for kube-system was immediately triggered"
    );

    // 4. Fresh result for "kube-system" arrives
    let ks_summary = srelens_kube::helm::HelmReleaseSummary {
        name: "cilium".into(),
        namespace: "kube-system".into(),
        revision: 1,
        status: "deployed".into(),
        chart: "cilium-1.14.0".into(),
        chart_version: "1.14.0".into(),
        app_version: "1.14.0".into(),
        updated: "2026-01-01".into(),
    };
    app.handle_helm_releases_result("test-cluster", "kube-system", Ok(vec![ks_summary]));
    assert!(!app.helm_refreshing);
    if let ActiveView::Helm(h) = &app.active_view {
        assert_eq!(h.releases.len(), 1);
        assert_eq!(h.releases[0].name, "cilium");
    } else {
        panic!("expected Helm view");
    }
}

#[tokio::test]
async fn pod_metrics_update_fills_the_table_the_cache_and_an_open_timeline() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(&mut app, ResourceKind::Pods, pods(&["pod-a", "pod-b"]));
    app.resource_cache.insert(
        ("test-cluster".into(), "default".into(), "pods".into()),
        pods(&["pod-a"]),
    );
    app.modal = Some(Modal::MetricsTimeline(
        srectl::views::MetricsPanelState::new(
            "Pod".into(),
            "pod-a".into(),
            Some("default".into()),
            vec![],
        ),
    ));

    app.handle_pod_metrics_update("not json");
    app.handle_pod_metrics_update("[]");
    assert!(
        app.pod_metrics_history.is_empty(),
        "bad and empty payloads are ignored"
    );

    let payload = json!([
        { "name": "pod-a", "namespace": "default", "cpuMillicores": 250, "memoryMiB": 2048 },
        { "name": "pod-b", "namespace": "default", "cpuMillicores": 5, "memoryMiB": 64 },
    ])
    .to_string();
    app.handle_pod_metrics_update(&payload);

    let t = table(&app);
    assert_eq!(t.raw_items[0]["cpu"], "250m");
    assert_eq!(t.raw_items[0]["memory"], "2.0Gi");
    assert_eq!(t.raw_items[1]["cpu"], "5m");
    assert_eq!(t.raw_items[1]["memory"], "64Mi");
    let cached = &app.resource_cache[&("test-cluster".into(), "default".into(), "pods".into())];
    assert_eq!(
        cached[0]["memory"], "2.0Gi",
        "the informer cache keeps the metrics too"
    );
    assert_eq!(app.pod_metrics_history["pod-a"].len(), 1);
    match &app.modal {
        Some(Modal::MetricsTimeline(panel)) => assert_eq!(panel.samples.len(), 1),
        _ => panic!("timeline modal should still be open"),
    }
}

#[tokio::test]
async fn pod_metrics_update_only_touches_pod_rows_of_the_workloads_table() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![
            json!({ "name": "web", "namespace": "default", "kind": "Deployment" }),
            json!({ "name": "web-1", "namespace": "default", "kind": "Pod" }),
        ],
    );
    let payload = json!([
        { "name": "web", "namespace": "default", "cpuMillicores": 1, "memoryMiB": 1 },
        { "name": "web-1", "namespace": "default", "cpuMillicores": 100, "memoryMiB": 1536 },
    ])
    .to_string();
    app.handle_pod_metrics_update(&payload);
    let t = table(&app);
    assert!(
        t.raw_items[0].get("cpu").is_none(),
        "controller rows carry no usage"
    );
    assert_eq!(t.raw_items[1]["cpu"], "100m");
    assert_eq!(t.raw_items[1]["memory"], "1.5Gi");
}

#[tokio::test]
async fn pod_metrics_history_is_capped_at_720_samples() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::Assistant;
    let payload =
        json!([{ "name": "p", "namespace": "default", "cpuMillicores": 1, "memoryMiB": 1 }])
            .to_string();
    for _ in 0..725 {
        app.handle_pod_metrics_update(&payload);
    }
    assert_eq!(app.pod_metrics_history["p"].len(), 720);
}

#[tokio::test]
async fn node_metrics_update_feeds_the_node_inspector_and_an_open_timeline() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::NodeInspector(NodeInspectorState::new("node-1".into()));

    app.handle_node_metrics_update("nope");
    app.handle_node_metrics_update("[]");
    assert!(app.node_metrics_history.is_empty());

    let payload = json!([
        { "name": "node-1", "cpuMillicores": 1500, "memoryMiB": 4096 },
        { "name": "node-2", "cpuMillicores": -5, "memoryMiB": -1 },
    ])
    .to_string();
    app.handle_node_metrics_update(&payload);
    assert_eq!(app.node_metrics_history["node-1"].len(), 1);
    assert_eq!(
        app.node_metrics_history["node-2"][0].cpu_millicores, 0,
        "negative usage clamps to zero"
    );
    match &app.active_view {
        ActiveView::NodeInspector(ni) => {
            assert_eq!(ni.cpu_history, vec![1500]);
            assert_eq!(ni.mem_history, vec![4096]);
        }
        _ => panic!("expected the node inspector"),
    }

    app.active_view = ActiveView::Assistant;
    app.modal = Some(Modal::MetricsTimeline(
        srectl::views::MetricsPanelState::new("Node".into(), "node-1".into(), None, vec![]),
    ));
    app.handle_node_metrics_update(&payload);
    match &app.modal {
        Some(Modal::MetricsTimeline(panel)) => assert_eq!(panel.samples.len(), 2),
        _ => panic!("timeline modal should still be open"),
    }
}

// ---------------------------------------------------------------------------
// Cluster info, overview and CRD handlers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cluster_info_update_marks_the_cluster_connected_and_fills_the_overview() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.handle_cluster_info_update("garbage");
    assert!(!app.is_connected);
    app.handle_cluster_info_update("unknown|0|0");
    assert!(!app.is_connected, "an unknown version is not a connection");

    app.switch_view_to_kind(ResourceKind::Overview).await;
    app.handle_cluster_info_update("v1.30.2|3|42");
    assert!(app.is_connected);
    assert_eq!(app.cluster_version, "v1.30.2");
    assert_eq!((app.node_count, app.pod_count), (3, 42));
    match &app.active_view {
        ActiveView::Overview(ov) => {
            assert_eq!(ov.data.k8s_version, "v1.30.2");
            assert_eq!(ov.data.node_count, 3);
            assert_eq!(ov.data.total_pods, 42);
            assert!(ov.data.is_reachable);
            assert_eq!(ov.data.context_name, "test-cluster");
        }
        _ => panic!("expected the overview"),
    }
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("v1.30.2"), "screen: {}", screen);
}

#[tokio::test]
async fn cluster_info_failure_only_marks_unreachable_after_the_grace_period() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.is_connected = true;
    app.handle_cluster_info_failure("boom");
    assert!(!app.is_connected);
    assert!(!app.cluster_unreachable);
    assert!(table(&app).is_loading);

    app.connection_attempt_start = ago(9);
    app.handle_cluster_info_failure("boom");
    assert!(app.cluster_unreachable);
    assert!(!table(&app).is_loading);
}

#[tokio::test]
async fn cluster_overview_update_ignores_other_contexts_and_applies_its_own() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let mut other = ClusterOverviewData::default();
    other.context_name = "somewhere-else".into();
    other.k8s_version = "v9".into();
    other.is_reachable = true;
    app.handle_cluster_overview_update(&serde_json::to_string(&other).unwrap());
    assert!(app.cluster_overview_data.is_none());
    assert_eq!(app.cluster_version, "Connecting...");

    app.switch_view_to_kind(ResourceKind::Overview).await;
    app.cluster_unreachable = true;
    let mut mine = ClusterOverviewData::default();
    mine.context_name = "test-cluster".into();
    mine.k8s_version = "v1.31.0".into();
    mine.is_reachable = true;
    mine.node_count = 2;
    mine.total_pods = 7;
    app.handle_cluster_overview_update(&serde_json::to_string(&mine).unwrap());
    assert_eq!(app.cluster_version, "v1.31.0");
    assert_eq!((app.node_count, app.pod_count), (2, 7));
    assert!(app.is_connected);
    assert!(!app.cluster_unreachable);
    match &app.active_view {
        ActiveView::Overview(ov) => assert_eq!(ov.data.total_pods, 7),
        _ => panic!("expected the overview"),
    }
    app.handle_cluster_overview_update("{ not json");
    assert_eq!(app.cluster_version, "v1.31.0", "bad payloads are ignored");
}

#[tokio::test]
async fn crd_updates_populate_the_registry_and_instances_fill_the_crd_table() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.handle_crds_update("[nonsense");
    assert!(app.crds.is_empty());
    app.handle_crds_update(&serde_json::to_string(&vec![widget_crd()]).unwrap());
    assert_eq!(app.crds.len(), 1);

    let mut bare = widget_crd();
    bare.printer_columns.clear();
    app.switch_view_to_crd(bare).await;
    assert_eq!(app.nav_stack.len(), 1);
    assert!(table(&app).is_loading);
    match &table(&app).kind {
        ResourceKind::CustomResource(crd) => {
            assert_eq!(crd.printer_columns.len(), 1, "columns come from discovery")
        }
        other => panic!("expected a CRD table, got {}", other),
    }

    app.handle_crd_instances_update("crd_instances:Widget", "oops");
    assert!(table(&app).raw_items.is_empty());
    app.handle_crd_instances_update(
        "crd_instances:Widget",
        &json!([{ "name": "w-1", "namespace": "default", "spec": { "size": 3 } }]).to_string(),
    );
    assert_eq!(table(&app).raw_items.len(), 1);
    assert!(!table(&app).is_loading);
    assert!(app.resource_cache.contains_key(&(
        "test-cluster".into(),
        "default".into(),
        "Widget".into()
    )));

    // A table whose CRD was built without columns picks them up from the registry on first data.
    if let ActiveView::Table(t) = &mut app.active_view {
        if let ResourceKind::CustomResource(crd) = &mut t.kind {
            crd.printer_columns.clear();
        }
    }
    app.handle_crd_instances_update(
        "crd_instances:widgets",
        &json!([{ "name": "w-2" }]).to_string(),
    );
    match &table(&app).kind {
        ResourceKind::CustomResource(crd) => assert_eq!(crd.printer_columns[0].name, "Size"),
        other => panic!("expected a CRD table, got {}", other),
    }
    assert_eq!(table(&app).raw_items.len(), 1);
    let screen = common::render_app(&mut app, 120, 30);
    assert!(screen.contains("w-2"), "screen: {}", screen);
}

// ---------------------------------------------------------------------------
// Context and namespace switching
// ---------------------------------------------------------------------------

#[tokio::test]
async fn switch_namespace_updates_state_toast_and_watch_channel() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.switch_namespace("kube-system".into()).await;
    assert_eq!(app.active_namespace, "kube-system");
    assert_eq!(app.last_active_namespace, "kube-system");
    assert_eq!(toast(&app), "Switched to namespace [kube-system]");
    assert_eq!(
        app.current_watch_channel.as_deref(),
        Some("watch:test-cluster:kube-system:pods")
    );
    let screen = common::render_app(&mut app, 120, 30);
    assert!(
        screen.contains("Switched to namespace [kube-system]"),
        "screen: {}",
        screen
    );

    app.switch_namespace(String::new()).await;
    assert_eq!(app.active_namespace, "");
    assert_eq!(
        app.last_active_namespace, "kube-system",
        "'all' does not overwrite the remembered namespace"
    );
    assert_eq!(toast(&app), "Switched to namespace [all]");
}

#[tokio::test]
async fn switch_context_swaps_assistant_state_and_resets_cluster_info() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.contexts = vec![
        ctx("test-cluster", "c-test", ""),
        ctx("staging", "c-staging", "team-a"),
    ];
    app.assistant_state.input = "draft question".into();
    app.cluster_version = "v1.29.0".into();
    app.is_connected = true;
    app.resource_cache.insert(
        ("test-cluster".into(), "default".into(), "pods".into()),
        pods(&["p"]),
    );

    app.switch_context("test-cluster".into()).await;
    assert!(
        app.toast.is_none(),
        "switching to the current context is a no-op"
    );

    app.switch_context("staging".into()).await;
    assert_eq!(app.active_context, "staging");
    assert_eq!(app.cluster_name, "c-staging");
    assert_eq!(app.server_url, "https://c-staging.example.invalid");
    assert_eq!(
        app.active_namespace, "team-a",
        "the context's default namespace applies"
    );
    assert_eq!(
        app.assistant_state.input, "",
        "a fresh assistant for the new context"
    );
    assert_eq!(app.assistant_state.context_name, "staging");
    assert_eq!(app.assistant_states["test-cluster"].input, "draft question");
    assert_eq!(app.cluster_version, "Connecting...");
    assert!(!app.is_connected);
    assert!(app.resource_cache.is_empty());
    assert_eq!(toast(&app), "Switched to context 'staging'");
    assert_eq!(
        app.current_watch_channel.as_deref(),
        Some("watch:staging:team-a:pods")
    );

    app.switch_context("test-cluster".into()).await;
    assert_eq!(
        app.assistant_state.input, "draft question",
        "the saved assistant comes back"
    );
    assert!(!app.assistant_states.contains_key("test-cluster"));
    assert_eq!(
        app.active_namespace, "",
        "a context without a default namespace shows all"
    );
}

#[tokio::test]
async fn switch_context_while_on_the_overview_resets_the_panel() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.contexts = vec![ctx("prod", "c-prod", "")];
    app.switch_view_to_kind(ResourceKind::Overview).await;
    app.switch_context("prod".into()).await;
    match &app.active_view {
        ActiveView::Overview(ov) => {
            assert_eq!(ov.data.context_name, "prod");
            assert_eq!(ov.data.cluster_name, "c-prod");
            assert_eq!(ov.data.k8s_version, "Connecting...");
            assert!(ov.data.is_reachable);
        }
        _ => panic!("expected the overview"),
    }
}

#[tokio::test]
async fn function_keys_switch_to_the_nth_context() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.contexts = vec![ctx("test-cluster", "a", ""), ctx("second", "b", "")];
    press(&mut app, key(KeyCode::F(2))).await;
    assert_eq!(app.active_context, "second");
    press(&mut app, key(KeyCode::F(9))).await;
    assert_eq!(
        app.active_context, "second",
        "a hotkey without a context does nothing"
    );
    press(&mut app, key(KeyCode::F(1))).await;
    assert_eq!(app.active_context, "test-cluster");
}

#[tokio::test]
async fn ctrl_a_toggles_between_all_namespaces_and_the_last_one() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    press(&mut app, ctrl('a')).await;
    assert_eq!(app.active_namespace, "");
    assert_eq!(app.last_active_namespace, "default");
    press(&mut app, ctrl('a')).await;
    assert_eq!(app.active_namespace, "default");

    app.active_namespace.clear();
    app.last_active_namespace.clear();
    press(&mut app, ctrl('a')).await;
    assert_eq!(
        app.active_namespace, "default",
        "nothing remembered falls back to default"
    );
}

#[tokio::test]
async fn ctrl_x_opens_the_context_picker_whose_keys_navigate_filter_and_select() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.contexts = vec![
        ctx("alpha", "c-alpha", ""),
        ctx("beta", "c-beta", ""),
        ctx("gamma", "c-gamma", ""),
    ];

    press(&mut app, ctrl('x')).await;
    let sel = |app: &App| match &app.modal {
        Some(Modal::ContextPicker {
            selected_idx,
            filter,
            ..
        }) => (*selected_idx, filter.clone()),
        other => panic!("expected the context picker, got {:?}", other),
    };
    assert_eq!(sel(&app), (0, String::new()));
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(sel(&app).0, 1);
    press(&mut app, key(KeyCode::Down)).await;
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(sel(&app).0, 0, "down wraps");
    press(&mut app, key(KeyCode::Up)).await;
    assert_eq!(sel(&app).0, 2, "up wraps");
    press(&mut app, ctrl('j')).await;
    assert_eq!(sel(&app).0, 0);
    press(&mut app, ctrl('k')).await;
    assert_eq!(sel(&app).0, 2);
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("gamma"), "screen: {}", screen);

    type_str(&mut app, "bet").await;
    assert_eq!(sel(&app), (0, "bet".to_string()));
    press(&mut app, key(KeyCode::Backspace)).await;
    assert_eq!(sel(&app).1, "be");
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(sel(&app).0, 0, "only one match, so it wraps to itself");
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.modal.is_none());
    assert_eq!(app.active_context, "beta");

    press(&mut app, ctrl('x')).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());

    press(&mut app, ctrl('x')).await;
    type_str(&mut app, "zzz").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.active_context, "beta",
        "enter with no match keeps the context"
    );

    press(&mut app, ch(':')).await;
    type_str(&mut app, "ctx").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(
        matches!(app.modal, Some(Modal::ContextPicker { .. })),
        ":ctx opens the same picker"
    );
}

#[tokio::test]
async fn namespace_picker_filters_navigates_and_switches() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces = vec!["default".into(), "kube-system".into(), "monitoring".into()];
    let sel = |app: &App| match &app.modal {
        Some(Modal::NamespacePicker {
            selected_idx,
            filter,
            ..
        }) => (*selected_idx, filter.clone()),
        other => panic!("expected the namespace picker, got {:?}", other),
    };

    press(&mut app, ch(':')).await;
    type_str(&mut app, "ns").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(sel(&app), (0, String::new()));
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(sel(&app).0, 1);
    press(&mut app, key(KeyCode::Down)).await;
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(sel(&app).0, 0);
    press(&mut app, key(KeyCode::Up)).await;
    assert_eq!(sel(&app).0, 2);
    press(&mut app, ctrl('j')).await;
    assert_eq!(sel(&app).0, 0);
    press(&mut app, ctrl('k')).await;
    assert_eq!(sel(&app).0, 2);
    press(&mut app, key(KeyCode::Home)).await;
    assert_eq!(sel(&app).0, 0, "Home moves to the start");
    press(&mut app, ctrl('g')).await;
    assert_eq!(sel(&app).0, 2, "Ctrl+g moves to the end");
    press(&mut app, key(KeyCode::Home)).await;
    assert_eq!(sel(&app).0, 0);
    press(&mut app, key(KeyCode::End)).await;
    assert_eq!(sel(&app).0, 2, "End moves to the end");
    press(&mut app, key(KeyCode::Null)).await;
    assert_eq!(sel(&app).0, 2, "unknown keys leave the picker alone");

    type_str(&mut app, "kube sys").await;
    assert_eq!(sel(&app), (0, "kube sys".to_string()));
    press(&mut app, ctrl('w')).await;
    assert_eq!(sel(&app).1, "kube ");
    press(&mut app, ctrl('u')).await;
    assert_eq!(sel(&app).1, "");
    type_str(&mut app, "monx").await;
    press(&mut app, key(KeyCode::Backspace)).await;
    assert_eq!(sel(&app).1, "mon");
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("monitoring"), "screen: {}", screen);
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.modal.is_none());
    assert_eq!(app.active_namespace, "monitoring");

    press(&mut app, ch(':')).await;
    type_str(&mut app, "namespaces").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(sel(&app).0, 2, "the picker starts on the active namespace");
    press(&mut app, ch('0')).await;
    assert!(app.modal.is_none());
    assert_eq!(app.active_namespace, "", "'0' means all namespaces");

    press(&mut app, ch(':')).await;
    type_str(&mut app, "ns").await;
    press(&mut app, key(KeyCode::Enter)).await;
    type_str(&mut app, "nothing-here").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.active_namespace, "", "no match keeps the namespace");

    press(&mut app, ch(':')).await;
    type_str(&mut app, "ns").await;
    press(&mut app, key(KeyCode::Enter)).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());
}

// ---------------------------------------------------------------------------
// Command mode
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pressing_colon_enters_command_mode_and_esc_leaves_it() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    press(&mut app, ch(':')).await;
    assert_eq!(app.input_mode, InputMode::Command);
    type_str(&mut app, "pods").await;
    assert_eq!(app.command_buffer, "pods");
    let screen = common::render_app(&mut app, 120, 30);
    assert!(screen.contains(":pods"), "screen: {}", screen);
    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.command_buffer, "");
    assert_eq!(app.command_suggestion_idx, 0);
}

#[tokio::test]
async fn command_mode_tab_and_arrow_keys_cycle_the_suggestions() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    press(&mut app, ch(':')).await;
    let suggestions = command_suggestions_with_crds("s", &app.crds);
    let len = suggestions.len();
    assert!(len > 1, "':s' should offer several commands");

    // Tab completes the text, so selection resets for the newly filtered list.
    app.command_buffer = "s".to_string();
    app.command_suggestion_idx = 0;
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(app.command_buffer, suggestions[0].0.name);
    assert_eq!(
        app.command_suggestion_idx, 0,
        "the cursor stays on the completed command in the new list"
    );

    // Down arrow and Ctrl-N advance selection index in popup
    for k in [key(KeyCode::Down), ctrl('n')] {
        app.command_buffer = "s".to_string();
        app.command_suggestion_idx = 0;
        press(&mut app, k).await;
        assert_eq!(
            app.command_suggestion_idx, 1,
            "the cursor advances to the next candidate"
        );
    }
    // Up arrow and Ctrl-P step back selection index
    for k in [key(KeyCode::BackTab), key(KeyCode::Up), ctrl('p')] {
        app.command_buffer = "s".to_string();
        app.command_suggestion_idx = 0;
        press(&mut app, k).await;
        assert_eq!(
            app.command_suggestion_idx,
            len - 1,
            "stepping back from the first wraps to the last"
        );
    }

    app.command_buffer = "qqqqqq".into();
    app.command_suggestion_idx = 3;
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(
        app.command_buffer, "qqqqqq",
        "no suggestions, nothing changes"
    );
    assert_eq!(app.command_suggestion_idx, 3);
}

#[tokio::test]
async fn command_mode_editing_keys_delete_words_clear_and_backspace_out() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    press(&mut app, ch(':')).await;
    type_str(&mut app, "get pods").await;
    press(&mut app, ctrl('w')).await;
    assert_eq!(app.command_buffer, "get ");
    type_str(&mut app, "svc").await;
    press(
        &mut app,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT),
    )
    .await;
    assert_eq!(app.command_buffer, "get ");
    press(
        &mut app,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL),
    )
    .await;
    assert_eq!(app.command_buffer, "");
    assert_eq!(
        app.input_mode,
        InputMode::Command,
        "deleting the last word keeps the prompt open"
    );
    press(&mut app, ctrl('w')).await;
    assert_eq!(
        app.input_mode,
        InputMode::Normal,
        "a word delete on an empty prompt closes it"
    );

    press(&mut app, ch(':')).await;
    type_str(&mut app, "deploy").await;
    press(&mut app, ctrl('u')).await;
    assert_eq!(app.command_buffer, "");
    assert_eq!(app.input_mode, InputMode::Command);
    type_str(&mut app, "po").await;
    press(&mut app, key(KeyCode::Backspace)).await;
    assert_eq!(app.command_buffer, "p");
    press(&mut app, key(KeyCode::Backspace)).await;
    assert_eq!(
        app.input_mode,
        InputMode::Normal,
        "backspacing the last character leaves command mode"
    );

    press(&mut app, ch(':')).await;
    type_str(&mut app, "po").await;
    press(
        &mut app,
        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT),
    )
    .await;
    assert_eq!(app.command_buffer, "po", "alt-chords are not typed");
    press(&mut app, ctrl('v')).await;
    assert!(
        app.command_buffer.starts_with("po"),
        "paste appends (or is a no-op headless)"
    );
    assert!(!app.command_buffer.contains('\n'));
    press(&mut app, key(KeyCode::Null)).await;
    assert_eq!(
        app.input_mode,
        InputMode::Command,
        "unknown keys are ignored"
    );
}

#[tokio::test]
async fn command_enter_runs_the_command_and_unknown_commands_toast() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    press(&mut app, ch(':')).await;
    type_str(&mut app, "zzzz").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.command_buffer, "");
    assert!(
        toast(&app).starts_with("Unknown command: 'zzzz'"),
        "toast: {}",
        toast(&app)
    );

    press(&mut app, ch(':')).await;
    type_str(&mut app, "help").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.show_help);
    press(&mut app, ch('?')).await;
    assert!(!app.show_help);

    press(&mut app, ch(':')).await;
    type_str(&mut app, "nodes").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::Nodes);
    assert_eq!(app.nav_stack.len(), 1);
    assert_eq!(
        app.current_watch_channel.as_deref(),
        Some("watch:test-cluster:default:nodes")
    );

    press(&mut app, ch(':')).await;
    type_str(&mut app, "deplo").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        table(&app).kind,
        ResourceKind::Deployments,
        "prefixes resolve"
    );

    press(&mut app, ch(':')).await;
    type_str(&mut app, "q").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(!app.is_running);
}

#[tokio::test]
async fn command_tab_then_enter_executes_the_completed_command() {
    let _settings = common::env::isolate_settings();
    for query in ["serv", "s"] {
        let (mut app, _rx) = common::app().await;
        press(&mut app, ch(':')).await;
        type_str(&mut app, query).await;
        let suggestions = command_suggestions_with_crds(query, &app.crds);
        let selected = suggestions
            .iter()
            .position(|(cmd, _)| cmd.name == "services")
            .unwrap();
        for _ in 0..selected {
            press(&mut app, key(KeyCode::Down)).await;
        }
        press(&mut app, key(KeyCode::Tab)).await;
        assert_eq!(app.command_buffer, "services");
        assert_eq!(app.command_suggestion_idx, 0);
        let screen = common::render_app(&mut app, 120, 30);
        assert!(screen.contains(":services"), "screen: {screen}");
        // Repeated Tab must not move to a secondary match for the completed text.
        press(&mut app, key(KeyCode::Tab)).await;
        assert_eq!(app.command_buffer, "services");
        press(&mut app, key(KeyCode::Enter)).await;
        assert_eq!(table(&app).kind, ResourceKind::Services);
        assert_eq!(app.input_mode, InputMode::Normal);
    }
}

#[tokio::test]
async fn command_completion_preserves_crd_identity_across_alias_and_group_collisions() {
    let _settings = common::env::isolate_settings();
    for group in ["management.cattle.io", "example.io"] {
        let (mut app, _rx) = common::app().await;
        app.crds = ["management.cattle.io", "example.io"]
            .into_iter()
            .map(|group| CrdMeta {
                crd_name: format!("settings.{group}"),
                group: group.into(),
                version: "v1".into(),
                kind: "Setting".into(),
                plural: "settings".into(),
                singular: "setting".into(),
                namespaced: false,
                short_names: vec![],
                printer_columns: vec![],
                created_at: None,
            })
            .collect();
        let expected = CommandTarget::CustomResource(
            app.crds
                .iter()
                .find(|crd| crd.group == group)
                .unwrap()
                .clone(),
        );
        press(&mut app, ch(':')).await;
        type_str(&mut app, "sett").await;
        let selected = command_suggestions_with_crds("sett", &app.crds)
            .iter()
            .position(|(cmd, _)| cmd.target == expected)
            .unwrap();
        for _ in 0..selected {
            press(&mut app, key(KeyCode::Down)).await;
        }
        for _ in 0..2 {
            press(&mut app, key(KeyCode::Tab)).await;
            assert_eq!(app.command_buffer, "settings");
            let suggestions = command_suggestions_with_crds(&app.command_buffer, &app.crds);
            assert_eq!(suggestions[app.command_suggestion_idx].0.target, expected);
        }
        press(&mut app, key(KeyCode::Enter)).await;
        assert_eq!(
            table(&app).kind,
            ResourceKind::CustomResource(match expected {
                CommandTarget::CustomResource(crd) => crd,
                _ => unreachable!(),
            })
        );
    }
}

#[tokio::test]
async fn empty_command_enter_runs_highlighted_suggestion_and_arrow_selection() {
    let _settings = common::env::isolate_settings();
    let _theme = common::theme::lock();
    let (mut app, _rx) = common::app().await;

    // 1. ':' + Esc returns to Normal with no view change
    press(&mut app, ch(':')).await;
    assert_eq!(app.input_mode, InputMode::Command);
    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(table(&app).kind, ResourceKind::Pods);

    // 2. ':' with empty buffer + Enter on index 0 executes the first suggestion (themes)
    press(&mut app, ch(':')).await;
    assert_eq!(app.input_mode, InputMode::Command);
    assert_eq!(app.command_suggestion_idx, 0);
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(
        matches!(app.modal, Some(Modal::ThemePicker { .. })),
        "expected ThemePicker modal, got {:?}",
        app.modal
    );
    // Dismiss theme modal
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());

    // 3. ':' + Down until highlighted suggestion is pods + Enter -> opens Pods
    press(&mut app, ch(':')).await;
    type_str(&mut app, "nodes").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::Nodes);

    press(&mut app, ch(':')).await;
    assert_eq!(app.input_mode, InputMode::Command);
    assert_eq!(app.command_buffer, "");
    let suggestions = command_suggestions_with_crds("", &app.crds);
    let pods_idx = suggestions
        .iter()
        .position(|(def, _)| def.name == "pods")
        .expect("pods must be in command suggestions");
    for _ in 0..pods_idx {
        press(&mut app, key(KeyCode::Down)).await;
    }
    assert_eq!(app.command_suggestion_idx, pods_idx);
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(table(&app).kind, ResourceKind::Pods);

    // 4. Non-empty :po + Enter still opens pods
    press(&mut app, ch(':')).await;
    type_str(&mut app, "po").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::Pods);

    // 5. Non-empty :zzzz + Enter still toasts unknown
    press(&mut app, ch(':')).await;
    type_str(&mut app, "zzzz").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(toast(&app).starts_with("Unknown command: 'zzzz'"));
}

#[tokio::test]
async fn namespace_colon_command_switches_namespace_directly_without_leaving_modal_open() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces = vec![
        "default".to_string(),
        "kube-system".to_string(),
        "tools".to_string(),
    ];

    // :ns default + Enter switches namespace directly without leaving modal open
    press(&mut app, ch(':')).await;
    type_str(&mut app, "ns default").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.active_namespace, "default");
    assert!(app.modal.is_none(), "Modal must not be left open");
    assert_eq!(app.input_mode, InputMode::Normal);

    // :ns tools + Enter switches to tools
    press(&mut app, ch(':')).await;
    type_str(&mut app, "ns tools").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.active_namespace, "tools");
    assert!(app.modal.is_none(), "Modal must not be left open");

    // :ns -A + Enter switches to all namespaces ("")
    press(&mut app, ch(':')).await;
    type_str(&mut app, "ns -A").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.active_namespace, "",
        ":ns -A must select all namespaces"
    );

    // :ns * + Enter switches to all namespaces ("")
    app.active_namespace = "tools".to_string();
    press(&mut app, ch(':')).await;
    type_str(&mut app, "ns *").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.active_namespace, "", ":ns * must select all namespaces");

    // :ns all + Enter switches to all namespaces ("")
    app.active_namespace = "tools".to_string();
    press(&mut app, ch(':')).await;
    type_str(&mut app, "ns all").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.active_namespace, "",
        ":ns all must select all namespaces"
    );

    // When discovery is pending (empty namespaces), :ns -A still switches to all namespaces ("")
    app.namespaces.clear();
    app.active_namespace = "tools".to_string();
    press(&mut app, ch(':')).await;
    type_str(&mut app, "ns -A").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.active_namespace, "",
        ":ns -A with empty namespaces must select all namespaces"
    );
}

#[tokio::test]
async fn namespace_command_tab_autocompletes_and_cycles_namespaces() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces = vec![
        "cattle-fleet-system".to_string(),
        "cattle-impersonation-system".to_string(),
        "cattle-system".to_string(),
        "default".to_string(),
    ];

    // :pods cattl + Tab repeatedly cycles through all cattle namespaces
    press(&mut app, ch(':')).await;
    type_str(&mut app, "pods cattl").await;

    // 1st Tab: first matching candidate
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(app.command_buffer, "pods cattle-fleet-system");

    // 2nd Tab: cycles to second matching candidate
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(app.command_buffer, "pods cattle-impersonation-system");

    // 3rd Tab: cycles to third matching candidate
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(app.command_buffer, "pods cattle-system");

    // 4th Tab: wraps around to first candidate
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(app.command_buffer, "pods cattle-fleet-system");

    // BackTab (Shift+Tab): cycles backwards to third candidate
    press(&mut app, key(KeyCode::BackTab)).await;
    assert_eq!(app.command_buffer, "pods cattle-system");

    // Enter executes the currently cycled selection
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.active_namespace, "cattle-system");
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn namespace_command_tab_preserves_target_when_cluster_namespaces_update_before_enter() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces = vec!["dev-b".to_string(), "dev-c".to_string()];

    // Tab to dev-b
    press(&mut app, ch(':')).await;
    type_str(&mut app, "pods dev").await;
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(app.command_buffer, "pods dev-b");

    // Asynchronous cluster discovery adds dev-a in the background before Enter
    app.namespaces = vec![
        "dev-a".to_string(),
        "dev-b".to_string(),
        "dev-c".to_string(),
    ];

    // Enter must open dev-b as shown on screen, not shift to dev-a
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.active_namespace, "dev-b");
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn namespace_loading_placeholder_hint_not_completed_on_tab() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces.clear();

    // While namespaces are not loaded, typing ":ns " shows "<namespace>" hint.
    // Pressing Tab must NOT copy "<namespace>" into the buffer.
    press(&mut app, ch(':')).await;
    type_str(&mut app, "ns ").await;
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(
        app.command_buffer, "ns ",
        "Tab on placeholder hint must leave buffer unchanged"
    );

    // Enter must not switch to literal namespace "<namespace>"
    press(&mut app, key(KeyCode::Enter)).await;
    assert_ne!(
        app.active_namespace, "<namespace>",
        "Must not switch to literal <namespace>"
    );
}

#[tokio::test]
async fn wildcard_all_selected_even_when_substring_namespace_matches() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces = vec!["small".to_string(), "default".to_string()];

    // Cluster contains namespace "small" (which contains "all").
    // Typing ":pods all" + Enter must select all namespaces (""), NOT "small".
    press(&mut app, ch(':')).await;
    type_str(&mut app, "pods all").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.active_namespace, "",
        ":pods all must switch to all namespaces, not small"
    );
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn wildcard_not_triggered_by_lowercase_dash_a_and_matches_team_a() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces = vec!["team-a".to_string(), "default".to_string()];

    // Typing ":pods -a" must match team-a without being intercepted by a fake "All namespaces" row
    press(&mut app, ch(':')).await;
    type_str(&mut app, "pods -a").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.active_namespace, "team-a",
        ":pods -a must select team-a"
    );
    assert_eq!(table(&app).kind, ResourceKind::Pods);
}

#[tokio::test]
async fn literal_all_namespace_targeted_when_cluster_has_all_namespace() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces = vec![
        "all".to_string(),
        "small".to_string(),
        "default".to_string(),
    ];

    // When a namespace literally named "all" exists in the cluster, ":pods all" targets "all"
    press(&mut app, ch(':')).await;
    type_str(&mut app, "pods all").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.active_namespace, "all",
        ":pods all must target literal namespace all when it exists"
    );
    assert_eq!(table(&app).kind, ResourceKind::Pods);
}

#[tokio::test]
async fn pasted_command_clears_tab_base_and_runs_full_pasted_query() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces = vec!["prod".to_string(), "prod-blue".to_string()];

    // Complete ":pods prod" with Tab
    press(&mut app, ch(':')).await;
    type_str(&mut app, "pods prod").await;
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(app.command_buffer, "pods prod");

    // Paste "-blue"
    app.handle_paste("-blue".to_string());
    assert_eq!(app.command_buffer, "pods prod-blue");

    // Enter must search "pods prod-blue" and open prod-blue, not cached "pods prod"
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.active_namespace, "prod-blue");
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn highlighted_row_tracks_target_when_namespaces_update() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces = vec!["dev-b".to_string(), "dev-c".to_string()];

    // Type ":pods dev" and press Down to select dev-c
    press(&mut app, ch(':')).await;
    type_str(&mut app, "pods dev").await;
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(app.command_suggestion_idx, 1);

    // Asynchronous discovery adds dev-a
    let ch_name = format!("discovery:namespaces:{}", app.active_context);
    app.handle_stream_event(
        ch_name,
        json!([{"name": "dev-a"}, {"name": "dev-b"}, {"name": "dev-c"}]),
    );

    // Rendering frame re-evaluates suggestions and ensures command_suggestion_idx tracks dev-c (now index 2)
    let _ = common::render_app(&mut app, 100, 40);
    assert_eq!(
        app.command_suggestion_idx, 2,
        "Highlighted row must follow dev-c to index 2"
    );

    // Enter executes dev-c
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.active_namespace, "dev-c");
    assert_eq!(table(&app).kind, ResourceKind::Pods);
}

#[tokio::test]
async fn single_matching_namespace_autoselects_on_enter() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces = vec![
        "airflow-edge".to_string(),
        "monitoring".to_string(),
        "default".to_string(),
    ];

    // :svc airflo has exactly 1 cluster match (airflow-edge).
    // Hitting Enter directly without Down arrow must autoselect and run it.
    press(&mut app, ch(':')).await;
    type_str(&mut app, "svc airflo").await;
    press(&mut app, key(KeyCode::Enter)).await;

    assert_eq!(app.active_namespace, "airflow-edge");
    assert_eq!(table(&app).kind, ResourceKind::Services);
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn resource_namespace_command_switches_namespace_and_view() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.namespaces = vec!["default".to_string(), "tools".to_string()];

    // :pods tools + Enter switches namespace to tools and view to Pods
    press(&mut app, ch(':')).await;
    type_str(&mut app, "pods tools").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.active_namespace, "tools");
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert!(app.modal.is_none());

    // :pods -A + Enter switches namespace to all ("") and view to Pods
    press(&mut app, ch(':')).await;
    type_str(&mut app, "pods -A").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.active_namespace, "",
        ":pods -A must switch to all namespaces"
    );
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn changed_duration_command_does_not_corrupt_active_namespace() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_namespace = "default".to_string();

    // :changed 1h must NOT overwrite active_namespace to "1h"
    press(&mut app, ch(':')).await;
    type_str(&mut app, "changed 1h").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.active_namespace, "default",
        "active_namespace must not be corrupted by duration"
    );
    assert!(matches!(app.active_view, ActiveView::Changed(_)));
}

#[tokio::test]
async fn crd_selection_down_arrow_then_space_commits_selected_crd() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    let crd_agent = CrdMeta {
        crd_name: "prometheusagents.monitoring.coreos.com".to_string(),
        group: "monitoring.coreos.com".to_string(),
        version: "v1alpha1".to_string(),
        kind: "PrometheusAgent".to_string(),
        plural: "prometheusagents".to_string(),
        singular: "prometheusagent".to_string(),
        namespaced: true,
        short_names: vec![],
        printer_columns: vec![],
        created_at: None,
    };
    let crd_prom = CrdMeta {
        crd_name: "prometheuses.monitoring.coreos.com".to_string(),
        group: "monitoring.coreos.com".to_string(),
        version: "v1".to_string(),
        kind: "Prometheus".to_string(),
        plural: "prometheuses".to_string(),
        singular: "prometheus".to_string(),
        namespaced: true,
        short_names: vec![],
        printer_columns: vec![],
        created_at: None,
    };
    let crd_rules = CrdMeta {
        crd_name: "prometheusrules.monitoring.coreos.com".to_string(),
        group: "monitoring.coreos.com".to_string(),
        version: "v1".to_string(),
        kind: "PrometheusRule".to_string(),
        plural: "prometheusrules".to_string(),
        singular: "prometheusrule".to_string(),
        namespaced: true,
        short_names: vec![],
        printer_columns: vec![],
        created_at: None,
    };

    app.crds = vec![crd_agent.clone(), crd_prom.clone(), crd_rules.clone()];
    app.namespaces = vec!["default".to_string(), "monitoring".to_string()];

    // 1. Type :prome
    press(&mut app, ch(':')).await;
    type_str(&mut app, "prome").await;

    // 2. Press Down twice to select prometheusrules (index 2)
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(app.command_suggestion_idx, 1);
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(app.command_suggestion_idx, 2);

    // 3. Press Space: must commit "prometheusrules " into command_buffer
    press(&mut app, ch(' ')).await;
    assert_eq!(app.command_buffer, "prometheusrules ");
    assert_eq!(app.command_suggestion_idx, 0);

    // 4. Press Enter: must execute prometheusrules, NOT prometheusagents!
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::CustomResource(crd_rules));
}

#[tokio::test]
async fn crd_selection_down_arrow_space_then_namespace_switches_namespace() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    let crd_rules = CrdMeta {
        crd_name: "prometheusrules.monitoring.coreos.com".to_string(),
        group: "monitoring.coreos.com".to_string(),
        version: "v1".to_string(),
        kind: "PrometheusRule".to_string(),
        plural: "prometheusrules".to_string(),
        singular: "prometheusrule".to_string(),
        namespaced: true,
        short_names: vec![],
        printer_columns: vec![],
        created_at: None,
    };

    app.crds = vec![crd_rules.clone()];
    app.namespaces = vec!["default".to_string(), "monitoring".to_string()];

    press(&mut app, ch(':')).await;
    type_str(&mut app, "prome").await;
    press(&mut app, key(KeyCode::Down)).await;
    press(&mut app, ch(' ')).await;
    assert_eq!(app.command_buffer, "prometheusrules ");

    type_str(&mut app, "moni").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.active_namespace, "monitoring");
    assert_eq!(table(&app).kind, ResourceKind::CustomResource(crd_rules));
}

#[tokio::test]
async fn static_command_selection_down_arrow_then_space_commits_selected_command() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    // Type :po and navigate down to pdb (PodDisruptionBudgets)
    press(&mut app, ch(':')).await;
    type_str(&mut app, "po").await;
    let suggestions = command_suggestions_with_crds("po", &app.crds);
    let pdb_idx = suggestions
        .iter()
        .position(|(def, _)| {
            def.target == CommandTarget::Resource(ResourceKind::PodDisruptionBudgets)
        })
        .expect("poddisruptionbudgets must be suggested for :po");

    for _ in 0..pdb_idx {
        press(&mut app, key(KeyCode::Down)).await;
    }
    assert_eq!(app.command_suggestion_idx, pdb_idx);

    // Press Space: commits "pdb "
    press(&mut app, ch(' ')).await;
    assert_eq!(app.command_buffer, "pdb ");

    // Press Enter: opens PodDisruptionBudgets
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::PodDisruptionBudgets);
}

#[tokio::test]
async fn empty_argument_with_trailing_space_leaves_active_namespace_unchanged() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_namespace = "prod".to_string();
    app.namespaces = vec!["default".to_string(), "prod".to_string()];

    // Type ":pods " with trailing space and hit Enter.
    // Active namespace must remain "prod", NOT switch to "default"!
    press(&mut app, ch(':')).await;
    type_str(&mut app, "pods ").await;
    press(&mut app, key(KeyCode::Enter)).await;

    assert_eq!(
        app.active_namespace, "prod",
        "Empty argument with trailing space must leave active_namespace unchanged"
    );
    assert_eq!(table(&app).kind, ResourceKind::Pods);
}

#[tokio::test]
async fn crd_plural_collision_space_preserves_full_crd_name_with_group() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    let widget_a = CrdMeta {
        crd_name: "widgets.a.io".to_string(),
        group: "a.io".to_string(),
        version: "v1".to_string(),
        kind: "Widget".to_string(),
        plural: "widgets".to_string(),
        singular: "widget".to_string(),
        namespaced: true,
        short_names: vec![],
        printer_columns: vec![],
        created_at: None,
    };
    let widget_b = CrdMeta {
        crd_name: "widgets.b.io".to_string(),
        group: "b.io".to_string(),
        version: "v1".to_string(),
        kind: "Widget".to_string(),
        plural: "widgets".to_string(),
        singular: "widget".to_string(),
        namespaced: true,
        short_names: vec![],
        printer_columns: vec![],
        created_at: None,
    };

    app.crds = vec![widget_a.clone(), widget_b.clone()];
    app.namespaces = vec!["default".to_string()];

    // Type widgets.b.io and select it
    press(&mut app, ch(':')).await;
    type_str(&mut app, "widgets.b.io").await;
    press(&mut app, key(KeyCode::Down)).await;

    // Press Space: must preserve full CRD name "widgets.b.io " rather than stripping to ambiguous "widgets "
    press(&mut app, ch(' ')).await;
    assert_eq!(app.command_buffer, "widgets.b.io ");

    // Press Enter: must open widgets.b.io, NOT widgets.a.io!
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::CustomResource(widget_b));
}

#[tokio::test]
async fn crd_plural_collision_tab_then_space_preserves_full_crd_name_with_group() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    let widget_a = CrdMeta {
        crd_name: "widgets.a.io".to_string(),
        group: "a.io".to_string(),
        version: "v1".to_string(),
        kind: "Widget".to_string(),
        plural: "widgets".to_string(),
        singular: "widget".to_string(),
        namespaced: true,
        short_names: vec![],
        printer_columns: vec![],
        created_at: None,
    };
    let widget_b = CrdMeta {
        crd_name: "widgets.b.io".to_string(),
        group: "b.io".to_string(),
        version: "v1".to_string(),
        kind: "Widget".to_string(),
        plural: "widgets".to_string(),
        singular: "widget".to_string(),
        namespaced: true,
        short_names: vec![],
        printer_columns: vec![],
        created_at: None,
    };

    app.crds = vec![widget_a.clone(), widget_b.clone()];
    app.namespaces = vec!["default".to_string()];

    // Type ":widg" prefix
    press(&mut app, ch(':')).await;
    type_str(&mut app, "widg").await;

    // Tab completes to common command name "widgets" while pointing to widgets.a.io
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(app.command_buffer, "widgets");

    // Select the second colliding CRD (widgets.b.io) with Down arrow
    press(&mut app, key(KeyCode::Down)).await;

    // Press Space: because Tab completed "widgets" without group, Space must resolve and preserve full "widgets.b.io "
    press(&mut app, ch(' ')).await;
    assert_eq!(app.command_buffer, "widgets.b.io ");

    // Press Enter: must open widgets.b.io
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::CustomResource(widget_b));
}

#[tokio::test]
async fn first_suggestion_space_without_arrows_completes_deployments_and_services() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    // Type ":deplo" prefix without touching arrow keys, then press Space
    press(&mut app, ch(':')).await;
    type_str(&mut app, "deplo").await;
    press(&mut app, ch(' ')).await;
    assert_eq!(
        app.command_buffer, "deployments ",
        "Space on highlighted index 0 must complete :deplo to :deployments "
    );

    // Escape and test :serv (serviceaccounts ranks before services alphabetically)
    press(&mut app, key(KeyCode::Esc)).await;
    press(&mut app, ch(':')).await;
    type_str(&mut app, "serv").await;
    press(&mut app, ch(' ')).await;
    assert_eq!(
        app.command_buffer, "serviceaccounts ",
        "Space on highlighted index 0 must complete whatever command is highlighted at index 0"
    );
}

#[tokio::test]
async fn first_suggestion_space_without_arrows_completes_crd_command() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    let crd = CrdMeta {
        crd_name: "prometheuses.monitoring.coreos.com".to_string(),
        group: "monitoring.coreos.com".to_string(),
        version: "v1".to_string(),
        kind: "Prometheus".to_string(),
        plural: "prometheuses".to_string(),
        singular: "prometheus".to_string(),
        namespaced: true,
        short_names: vec![],
        printer_columns: vec![],
        created_at: None,
    };
    app.crds = vec![crd.clone()];

    // Type ":prome" prefix and press Space directly
    press(&mut app, ch(':')).await;
    type_str(&mut app, "prome").await;
    press(&mut app, ch(' ')).await;
    assert_eq!(
        app.command_buffer, "prometheuses ",
        "Space on highlighted CRD at index 0 must complete to full CRD name"
    );

    // Press Enter to verify navigation
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::CustomResource(crd));
}

#[tokio::test]
async fn negative_space_on_empty_colon_does_not_commit_themes() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    // Type ":" followed immediately by Space: must NOT complete "themes "
    press(&mut app, ch(':')).await;
    press(&mut app, ch(' ')).await;
    assert_ne!(
        app.command_buffer.trim(),
        "themes",
        "Space on empty command bar must not commit first registry entry"
    );
    assert_eq!(app.command_buffer, " ");
}

#[tokio::test]
async fn negative_space_on_exact_name_or_alias_preserves_typed_command() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    // Type ":ns " - must remain ":ns " and NOT rewrite to ":namespaces "
    press(&mut app, ch(':')).await;
    type_str(&mut app, "ns").await;
    press(&mut app, ch(' ')).await;
    assert_eq!(app.command_buffer, "ns ");

    // Type ":theme " - must remain ":theme " and NOT rewrite to ":themes "
    press(&mut app, key(KeyCode::Esc)).await;
    press(&mut app, ch(':')).await;
    type_str(&mut app, "theme").await;
    press(&mut app, ch(' ')).await;
    assert_eq!(app.command_buffer, "theme ");

    // Type ":ctx " - must remain ":ctx "
    press(&mut app, key(KeyCode::Esc)).await;
    press(&mut app, ch(':')).await;
    type_str(&mut app, "ctx").await;
    press(&mut app, ch(' ')).await;
    assert_eq!(app.command_buffer, "ctx ");
}

#[tokio::test]
async fn negative_space_on_substring_only_match_does_not_commit() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    // Type ":drac" which only matches "Dracula" in theme descriptions (score < 80)
    press(&mut app, ch(':')).await;
    type_str(&mut app, "drac").await;
    press(&mut app, ch(' ')).await;

    // Must NOT complete "themes ", should stay literal "drac "
    assert_eq!(app.command_buffer, "drac ");
}

#[tokio::test]
async fn space_then_enter_parity_with_bare_enter() {
    let _settings = common::env::isolate_settings();

    for prefix in ["deplo", "serv", "ing"] {
        // Run 1: Bare Enter on prefix
        let (mut app1, _rx1) = common::app().await;
        press(&mut app1, ch(':')).await;
        type_str(&mut app1, prefix).await;
        press(&mut app1, key(KeyCode::Enter)).await;
        let expected_kind = table(&app1).kind.clone();

        // Run 2: Space then Enter on prefix
        let (mut app2, _rx2) = common::app().await;
        press(&mut app2, ch(':')).await;
        type_str(&mut app2, prefix).await;
        press(&mut app2, ch(' ')).await;
        press(&mut app2, key(KeyCode::Enter)).await;
        let actual_kind = table(&app2).kind.clone();

        assert_eq!(
            actual_kind, expected_kind,
            "Space then Enter on '{}' must yield identical view as bare Enter",
            prefix
        );
    }
}

#[tokio::test]
async fn crd_plural_colliding_with_static_command_preserves_full_crd_name_on_space() {
    let _settings = common::env::isolate_settings();

    let custom_deployment = CrdMeta {
        crd_name: "deployments.acme.io".to_string(),
        group: "acme.io".to_string(),
        version: "v1".to_string(),
        kind: "Deployment".to_string(),
        plural: "deployments".to_string(),
        singular: "deployment".to_string(),
        namespaced: true,
        short_names: vec![],
        printer_columns: vec![],
        created_at: None,
    };

    // Run 1: Bare Enter on :deployments.acme with CRD present
    let (mut app1, _rx1) = common::app().await;
    app1.crds = vec![custom_deployment.clone()];
    press(&mut app1, ch(':')).await;
    type_str(&mut app1, "deployments.acme").await;
    press(&mut app1, key(KeyCode::Enter)).await;
    let expected_kind = table(&app1).kind.clone();
    assert_eq!(
        expected_kind,
        ResourceKind::CustomResource(custom_deployment.clone())
    );

    // Run 2: Space then Enter on :deplo with CRD present (when selecting the CRD)
    let (mut app2, _rx2) = common::app().await;
    app2.crds = vec![custom_deployment.clone()];
    press(&mut app2, ch(':')).await;
    type_str(&mut app2, "deplo").await;

    // The CRD deployments.acme.io has score 105 (crd prefix) vs 100 (static prefix), so it is at index 0.
    // Space must expand to the full CRD name "deployments.acme.io " rather than ambiguous "deployments "
    press(&mut app2, ch(' ')).await;
    assert_eq!(app2.command_buffer, "deployments.acme.io ");
    press(&mut app2, key(KeyCode::Enter)).await;
    let actual_kind = table(&app2).kind.clone();

    assert_eq!(
        actual_kind, expected_kind,
        "Space then Enter on CRD colliding with static command must yield identical view as bare Enter"
    );
}

#[tokio::test]
async fn colon_commands_that_need_a_selection_warn_when_the_table_is_empty() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    for (cmd, expected) in [
        (
            "tree",
            "Select a resource in table to view its relationship tree",
        ),
        (
            "actions",
            "Select a resource in table to open its actions palette",
        ),
        (
            "metrics",
            "Select a Pod or Node to view its live metrics timeline",
        ),
        (
            "reasons",
            ":reasons is only available when viewing Events (:events)",
        ),
    ] {
        press(&mut app, ch(':')).await;
        type_str(&mut app, cmd).await;
        press(&mut app, key(KeyCode::Enter)).await;
        assert_eq!(toast(&app), expected, "for :{}", cmd);
        assert!(app.modal.is_none());
    }
}

#[tokio::test]
async fn colon_commands_open_tree_palette_metrics_and_reasons_for_the_selection() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(&mut app, ResourceKind::Pods, pods(&["pod-a"]));

    press(&mut app, ch(':')).await;
    type_str(&mut app, "act").await;
    press(&mut app, key(KeyCode::Enter)).await;
    match &app.modal {
        Some(Modal::ActionPalette {
            resource_kind,
            resource_name,
            ..
        }) => {
            assert_eq!(resource_kind, "Pods");
            assert_eq!(resource_name, "pod-a");
        }
        other => panic!("expected the action palette, got {:?}", other),
    }
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch(':')).await;
    type_str(&mut app, "metrics").await;
    press(&mut app, key(KeyCode::Enter)).await;
    match &app.modal {
        Some(Modal::MetricsTimeline(panel)) => {
            assert_eq!(panel.target_name, "pod-a");
            assert_eq!(panel.namespace.as_deref(), Some("default"));
        }
        other => panic!("expected the metrics timeline, got {:?}", other),
    }
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch(':')).await;
    type_str(&mut app, "tree").await;
    press(&mut app, key(KeyCode::Enter)).await;
    match &app.active_view {
        ActiveView::Tree(t) => {
            assert_eq!(t.root_kind, "Pods");
            assert_eq!(t.root_name, "pod-a");
            assert_eq!(t.namespace.as_deref(), Some("default"));
        }
        _ => panic!("expected the tree view"),
    }
    assert_eq!(app.nav_stack.len(), 1);

    set_table(
        &mut app,
        ResourceKind::Events,
        vec![
            json!({ "name": "e1", "reason": "BackOff", "type": "Warning", "object": "Pod/web-1" }),
        ],
    );
    press(&mut app, ch(':')).await;
    type_str(&mut app, "reasons").await;
    press(&mut app, key(KeyCode::Enter)).await;
    match &app.modal {
        Some(Modal::ReasonRail { tallies, .. }) => assert_eq!(tallies[0].reason, "BackOff"),
        other => panic!("expected the reason rail, got {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// Filter mode
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slash_filter_narrows_the_table_and_esc_clears_it() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(
        &mut app,
        ResourceKind::Pods,
        pods(&["api-1", "api-2", "db-1"]),
    );
    press(&mut app, ch('/')).await;
    assert_eq!(app.input_mode, InputMode::Filter);
    type_str(&mut app, "api").await;
    assert_eq!(table(&app).filtered_indices.len(), 2);
    let screen = common::render_app(&mut app, 120, 30);
    assert!(screen.contains("api"), "screen: {}", screen);
    assert!(
        !screen.contains("db-1"),
        "filtered rows disappear: {}",
        screen
    );
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.filter_buffer, "api", "enter keeps the filter applied");
    assert_eq!(table(&app).filtered_indices.len(), 2);

    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(
        app.filter_buffer, "",
        "esc in normal mode clears an active filter first"
    );
    assert_eq!(table(&app).filtered_indices.len(), 3);

    press(&mut app, ch('/')).await;
    type_str(&mut app, "db").await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.filter_buffer, "");
    assert_eq!(table(&app).filtered_indices.len(), 3);
}

#[tokio::test]
async fn filter_editing_keys_delete_words_clear_backspace_and_paste() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(
        &mut app,
        ResourceKind::Pods,
        pods(&["foo bar", "foo", "baz"]),
    );
    press(&mut app, ch('/')).await;
    type_str(&mut app, "foo bar").await;
    assert_eq!(table(&app).filtered_indices.len(), 1);
    press(&mut app, ctrl('w')).await;
    assert_eq!(app.filter_buffer, "foo ");
    assert_eq!(
        table(&app).filtered_indices.len(),
        2,
        "the filter is trimmed before matching"
    );
    press(&mut app, key(KeyCode::Backspace)).await;
    assert_eq!(app.filter_buffer, "foo");
    press(&mut app, ctrl('u')).await;
    assert_eq!(app.filter_buffer, "");
    assert_eq!(table(&app).filtered_indices.len(), 3);
    press(&mut app, ctrl('v')).await;
    assert!(!app.filter_buffer.contains('\n'));
    press(
        &mut app,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT),
    )
    .await;
    press(&mut app, key(KeyCode::Null)).await;
    assert_eq!(
        app.input_mode,
        InputMode::Filter,
        "chords and unknown keys are ignored"
    );
}

#[tokio::test]
async fn slash_in_text_views_seeds_the_filter_with_the_current_search() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;

    let mut yaml = YamlViewState::new(
        "p".into(),
        "Pod".into(),
        None,
        "kind: Pod\nname: x\n".into(),
    );
    yaml.set_search_query("kind");
    app.active_view = ActiveView::Yaml(yaml);
    press(&mut app, ch('/')).await;
    assert_eq!(app.filter_buffer, "kind");
    type_str(&mut app, "s").await;
    match &app.active_view {
        ActiveView::Yaml(y) => assert_eq!(y.search_query, "kinds"),
        _ => panic!("expected yaml"),
    }
    press(&mut app, key(KeyCode::Esc)).await;
    match &app.active_view {
        ActiveView::Yaml(y) => assert_eq!(y.search_query, ""),
        _ => panic!("expected yaml"),
    }

    let mut desc = DescribeViewState::new(
        "p".into(),
        "Pod".into(),
        None,
        "Name: p\nStatus: Running\n".into(),
    );
    desc.set_search_query("status");
    app.active_view = ActiveView::Describe(desc);
    press(&mut app, ch('/')).await;
    assert_eq!(app.filter_buffer, "status");
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.input_mode, InputMode::Normal);
    match &app.active_view {
        ActiveView::Describe(d) => assert_eq!(d.search_matches.len(), 1),
        _ => panic!("expected describe"),
    }

    let mut logs = LogsViewState::new("p".into(), "default".into(), None, "logs:x".into());
    logs.push_line("error one".into());
    logs.set_search_query("error");
    app.active_view = ActiveView::Logs(logs);
    press(&mut app, ch('/')).await;
    assert_eq!(app.filter_buffer, "error");
    press(&mut app, ctrl('u')).await;
    match &app.active_view {
        ActiveView::Logs(l) => assert!(l.search_matches.is_empty()),
        _ => panic!("expected logs"),
    }
}

#[tokio::test]
async fn n_and_shift_n_step_through_search_matches_in_text_views() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let text = "x1\ny\nx2\nx3\n";
    let idx = |app: &App| match &app.active_view {
        ActiveView::Yaml(v) => v.current_match_idx,
        ActiveView::Describe(v) => v.current_match_idx,
        ActiveView::Logs(v) => v.current_match_idx,
        _ => panic!("expected a text view"),
    };

    let mut yaml = YamlViewState::new("p".into(), "Pod".into(), None, text.into());
    yaml.set_search_query("x");
    app.active_view = ActiveView::Yaml(yaml);
    assert_eq!(idx(&app), Some(0));
    press(&mut app, ch('n')).await;
    assert_eq!(idx(&app), Some(1));
    press(&mut app, ch('N')).await;
    assert_eq!(idx(&app), Some(0));
    press(&mut app, ch('N')).await;
    assert_eq!(idx(&app), Some(2), "previous wraps to the last match");

    let mut desc = DescribeViewState::new("p".into(), "Pod".into(), None, text.into());
    desc.set_search_query("x");
    app.active_view = ActiveView::Describe(desc);
    press(&mut app, ch('n')).await;
    assert_eq!(idx(&app), Some(1));
    press(&mut app, ch('N')).await;
    assert_eq!(idx(&app), Some(0));

    let mut logs = LogsViewState::new("p".into(), "default".into(), None, "logs:x".into());
    for l in text.lines() {
        logs.push_line(l.into());
    }
    logs.set_search_query("x");
    app.active_view = ActiveView::Logs(logs);
    press(&mut app, ch('n')).await;
    assert_eq!(idx(&app), Some(1));
    press(&mut app, ch('N')).await;
    assert_eq!(idx(&app), Some(0));
}

#[tokio::test]
async fn esc_in_text_views_clears_selection_and_search_before_popping_the_view() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.switch_view_to_kind(ResourceKind::Nodes).await;
    let base_depth = app.nav_stack.len();

    let mut yaml = YamlViewState::new("p".into(), "Pod".into(), None, "a\nb\nc\n".into());
    yaml.start_selection(0);
    yaml.update_selection(1);
    yaml.set_search_query("b");
    let prev = std::mem::replace(&mut app.active_view, ActiveView::Yaml(yaml));
    app.nav_stack.push(prev);
    app.filter_buffer = "b".into();

    press(&mut app, key(KeyCode::Esc)).await;
    match &app.active_view {
        ActiveView::Yaml(y) => {
            assert!(y.selection.is_none(), "first esc drops the selection");
            assert_eq!(y.search_query, "b");
        }
        _ => panic!("expected yaml"),
    }
    press(&mut app, key(KeyCode::Esc)).await;
    match &app.active_view {
        ActiveView::Yaml(y) => assert_eq!(y.search_query, "", "second esc drops the search"),
        _ => panic!("expected yaml"),
    }
    assert_eq!(app.filter_buffer, "");
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(
        matches!(app.active_view, ActiveView::Table(_)),
        "third esc pops the view"
    );
    assert_eq!(app.nav_stack.len(), base_depth);

    let mut desc = DescribeViewState::new("p".into(), "Pod".into(), None, "Name: p\n".into());
    desc.set_search_query("name");
    let prev = std::mem::replace(&mut app.active_view, ActiveView::Describe(desc));
    app.nav_stack.push(prev);
    press(&mut app, key(KeyCode::Esc)).await;
    match &app.active_view {
        ActiveView::Describe(d) => assert_eq!(d.search_query, ""),
        _ => panic!("expected describe"),
    }
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::Table(_)));

    let mut logs = LogsViewState::new("p".into(), "default".into(), None, "logs:x".into());
    logs.push_line("hello".into());
    logs.set_search_query("hello");
    let prev = std::mem::replace(&mut app.active_view, ActiveView::Logs(logs));
    app.nav_stack.push(prev);
    app.active_log_channel = Some("logs:x".into());
    press(&mut app, key(KeyCode::Esc)).await;
    match &app.active_view {
        ActiveView::Logs(l) => assert_eq!(l.search_query, ""),
        _ => panic!("expected logs"),
    }
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::Table(_)));
    assert!(
        app.active_log_channel.is_none(),
        "leaving the logs view stops the stream"
    );
}

#[tokio::test]
async fn q_in_logs_view_exits_and_stops_stream() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let logs = LogsViewState::new("pod-1".into(), "default".into(), None, "logs:q-test".into());
    let prev = std::mem::replace(&mut app.active_view, ActiveView::Logs(logs));
    app.nav_stack.push(prev);
    app.active_log_channel = Some("logs:q-test".into());

    press(&mut app, ch('q')).await;
    assert!(matches!(app.active_view, ActiveView::Table(_)));
    assert!(
        app.active_log_channel.is_none(),
        "pressing q in logs view should exit and stop stream"
    );
}

#[tokio::test]
async fn switch_namespace_while_in_logs_stops_stream_and_returns_to_table() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let logs = LogsViewState::new(
        "istio-pod".into(),
        "istio-system".into(),
        None,
        "logs:istio".into(),
    );
    let prev = std::mem::replace(&mut app.active_view, ActiveView::Logs(logs));
    app.nav_stack.push(prev);
    app.active_log_channel = Some("logs:istio".into());

    app.switch_namespace("default".into()).await;
    assert!(matches!(app.active_view, ActiveView::Table(_)));
    assert!(
        app.active_log_channel.is_none(),
        "switching namespace should stop active log stream and leave logs view"
    );
    assert_eq!(app.active_namespace, "default");
}

#[tokio::test]
async fn switch_view_to_kind_while_in_logs_stops_stream() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let logs = LogsViewState::new(
        "test-pod".into(),
        "default".into(),
        None,
        "logs:test".into(),
    );
    let prev = std::mem::replace(&mut app.active_view, ActiveView::Logs(logs));
    app.nav_stack.push(prev);
    app.active_log_channel = Some("logs:test".into());

    app.switch_view_to_kind(ResourceKind::Nodes).await;
    assert!(matches!(app.active_view, ActiveView::Table(_)));
    assert!(
        app.active_log_channel.is_none(),
        "switching view to another kind should stop active log stream"
    );
}

#[tokio::test]
async fn switch_context_while_in_logs_stops_stream() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let logs = LogsViewState::new(
        "test-pod".into(),
        "default".into(),
        None,
        "logs:test".into(),
    );
    let prev = std::mem::replace(&mut app.active_view, ActiveView::Logs(logs));
    app.nav_stack.push(prev);
    app.active_log_channel = Some("logs:test".into());

    app.switch_context("other-ctx".into()).await;
    assert!(
        app.active_log_channel.is_none(),
        "switching context should stop active log stream"
    );
}

#[tokio::test]
async fn switch_context_while_in_argo_view_handles_stale_results_and_refreshes() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let argo_state = srectl::views::argo_view::ArgoViewState::new();
    app.active_view = ActiveView::Argo(argo_state);
    app.active_context = "cluster-1".to_string();
    app.argo_refreshing = true; // In-flight refresh for cluster-1

    let make_app = |name: &str, dest: &str| srelens_kube::argo::ArgoApplication {
        name: name.to_string(),
        namespace: "argocd".to_string(),
        uid: String::new(),
        resource_version: String::new(),
        project: "default".to_string(),
        destination_server: "".to_string(),
        destination_name: dest.to_string(),
        destination_namespace: "default".to_string(),
        repo_url: "https://github.com/example/repo".to_string(),
        target_revision: "HEAD".to_string(),
        path: "apps".to_string(),
        sync_status: "Synced".to_string(),
        health_status: "Healthy".to_string(),
        health_message: "".to_string(),
        sync_revision: "123".to_string(),
        operation_phase: "".to_string(),
        operation_message: "".to_string(),
        auto_sync_enabled: true,
        self_heal_enabled: false,
        prune_enabled: false,
        last_sync_time: "".to_string(),
        created_at: "".to_string(),
        resources: vec![],
        sync_history: vec![],
    };

    // Switch to cluster-2
    app.switch_context("cluster-2".to_string()).await;
    assert_eq!(app.active_context, "cluster-2");
    if let ActiveView::Argo(ref argo) = app.active_view {
        assert!(
            argo.applications.is_empty(),
            "apps cleared on context switch"
        );
        assert!(argo.is_loading, "loading true on context switch");
    } else {
        panic!("expected ActiveView::Argo");
    }

    // Stale result from cluster-1 arrives
    let app1 = make_app("app-1", "cluster-1");
    app.handle_argo_applications_result(
        "cluster-1",
        false,
        None,
        Ok(srelens_kube::argo::ArgoApplicationsFetchResult {
            all_apps: vec![app1.clone()],
            filtered_apps: vec![app1.clone()],
            is_remote_hub: false,
            truncated: false,
            fetched_at: None,
        }),
    );

    // Stale result must NOT be accepted on cluster-2
    if let ActiveView::Argo(ref argo) = app.active_view {
        assert!(
            argo.applications.is_empty(),
            "stale cluster-1 apps must not populate cluster-2"
        );
    }

    // The real result for cluster-2 arrives
    let app2 = make_app("app-2", "cluster-2");
    app.handle_argo_applications_result(
        "cluster-2",
        true,
        Some("tools".to_string()),
        Ok(srelens_kube::argo::ArgoApplicationsFetchResult {
            all_apps: vec![app1.clone(), app2.clone()],
            filtered_apps: vec![app2.clone()],
            is_remote_hub: true,
            truncated: false,
            fetched_at: None,
        }),
    );

    if let ActiveView::Argo(ref mut argo) = app.active_view {
        assert_eq!(argo.applications.len(), 1);
        assert_eq!(argo.applications[0].name, "app-2");
        assert_eq!(argo.all_applications.len(), 2);
        assert_eq!(argo.displayed_applications().len(), 1);
        assert!(!argo.is_loading);
        assert!(argo.is_remote_hub);

        // Toggle 'a' to show all hub apps
        argo.toggle_show_all();
        assert_eq!(argo.displayed_applications().len(), 2);
        assert_eq!(argo.displayed_applications()[0].name, "app-1");
        assert_eq!(argo.displayed_applications()[1].name, "app-2");

        // Toggle back to spoke filtered apps
        argo.toggle_show_all();
        assert_eq!(argo.displayed_applications().len(), 1);
    } else {
        panic!("expected ActiveView::Argo");
    }

    // Switch back to cluster-1
    app.switch_context("cluster-1".to_string()).await;
    assert_eq!(app.active_context, "cluster-1");
    if let ActiveView::Argo(ref argo) = app.active_view {
        assert!(argo.applications.is_empty());
        assert!(argo.all_applications.is_empty());
        assert!(argo.is_loading);
    }

    // Cluster-1 result arrives
    let app1 = make_app("app-1", "cluster-1");
    app.handle_argo_applications_result(
        "cluster-1",
        true,
        Some("tools".to_string()),
        Ok(srelens_kube::argo::ArgoApplicationsFetchResult {
            all_apps: vec![app1.clone(), app2.clone()],
            filtered_apps: vec![app1.clone()],
            is_remote_hub: true,
            truncated: false,
            fetched_at: None,
        }),
    );
    if let ActiveView::Argo(ref argo) = app.active_view {
        assert_eq!(argo.applications.len(), 1);
        assert_eq!(argo.applications[0].name, "app-1");
        assert!(!argo.is_loading);
    }
}

#[tokio::test]
async fn argo_streaming_chunks_and_disk_cache_load_instantly() {
    let _settings = common::env::isolate_settings();
    let (mut app, mut rx) = common::app().await;
    let ctx = "test-cluster-disk-cache";
    app.active_context = ctx.to_string();

    let make_app = |name: &str| srelens_kube::argo::ArgoApplication {
        name: name.to_string(),
        namespace: "argocd".to_string(),
        uid: "uid-1".to_string(),
        resource_version: "1".to_string(),
        project: "default".to_string(),
        destination_server: "".to_string(),
        destination_name: ctx.to_string(),
        destination_namespace: "default".to_string(),
        repo_url: "https://github.com/example/repo".to_string(),
        target_revision: "HEAD".to_string(),
        path: "apps".to_string(),
        sync_status: "Synced".to_string(),
        health_status: "Healthy".to_string(),
        health_message: "".to_string(),
        sync_revision: "123".to_string(),
        operation_phase: "".to_string(),
        operation_message: "".to_string(),
        auto_sync_enabled: true,
        self_heal_enabled: false,
        prune_enabled: false,
        last_sync_time: "".to_string(),
        created_at: "".to_string(),
        resources: vec![],
        sync_history: vec![],
    };

    let cached_app = make_app("cached-app-1");
    let fetch_result = srelens_kube::argo::ArgoApplicationsFetchResult {
        all_apps: vec![cached_app.clone()],
        filtered_apps: vec![cached_app.clone()],
        is_remote_hub: false,
        truncated: false,
        fetched_at: None,
    };
    srelens_kube::argo::save_argo_apps_disk_cache(ctx, &fetch_result);

    // 1. Switch to Argo view: loads disk cache via background task
    app.switch_view_to_kind(ResourceKind::ArgoApplications)
        .await;
    let mut got = false;
    while let Ok(Some(event)) =
        tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await
    {
        if let srectl::event::AppEvent::ArgoDiskSnapshot {
            context,
            result,
            written_at,
            hub_context,
        } = event
        {
            app.handle_argo_disk_snapshot(&context, result, written_at, hub_context);
            got = true;
            break;
        }
    }
    assert!(got, "no ArgoDiskSnapshot event received within 500ms");
    if let ActiveView::Argo(ref argo) = app.active_view {
        assert_eq!(argo.applications.len(), 1, "disk cache loaded on frame 1");
        assert_eq!(argo.applications[0].name, "cached-app-1");
        assert!(
            !argo.displayed_applications().is_empty(),
            "cache items displayed immediately"
        );
    } else {
        panic!("expected ActiveView::Argo");
    }

    // 2. Progressive streaming chunk arrives
    let chunk_app = make_app("chunk-app-2");
    app.handle_argo_applications_chunk(
        ctx,
        false,
        None,
        srelens_kube::argo::ArgoApplicationsFetchResult {
            all_apps: vec![cached_app.clone(), chunk_app.clone()],
            filtered_apps: vec![cached_app.clone(), chunk_app.clone()],
            is_remote_hub: false,
            truncated: false,
            fetched_at: None,
        },
    );

    if let ActiveView::Argo(ref argo) = app.active_view {
        assert!(argo.is_streaming, "streaming flag set on chunk arrival");
        assert_eq!(
            argo.displayed_applications().len(),
            2,
            "chunk apps rendered immediately"
        );
    } else {
        panic!("expected ActiveView::Argo");
    }

    // 3. Final result arrives
    app.handle_argo_applications_result(
        ctx,
        false,
        None,
        Ok(srelens_kube::argo::ArgoApplicationsFetchResult {
            all_apps: vec![cached_app.clone(), chunk_app.clone()],
            filtered_apps: vec![cached_app.clone(), chunk_app.clone()],
            is_remote_hub: false,
            truncated: false,
            fetched_at: None,
        }),
    );

    if let ActiveView::Argo(ref argo) = app.active_view {
        assert!(!argo.is_streaming, "streaming stopped on completion");
        assert!(!argo.is_loading, "loading stopped on completion");
        assert_eq!(argo.applications.len(), 2);
    } else {
        panic!("expected ActiveView::Argo");
    }

    // 4. Background refresh error when applications already exist does not wipe view
    app.handle_argo_applications_result(ctx, false, None, Err("temporary timeout".to_string()));

    if let ActiveView::Argo(ref argo) = app.active_view {
        assert_eq!(
            argo.applications.len(),
            2,
            "applications preserved despite refresh error"
        );
        assert!(
            argo.error.is_none(),
            "error screen suppressed when apps are present"
        );
        assert!(!argo.is_loading);
    } else {
        panic!("expected ActiveView::Argo");
    }

    // Cleanup disk cache
    srelens_kube::argo::invalidate_argo_disk_cache(ctx);
}

#[tokio::test]
async fn reopening_argo_view_with_recent_disk_cache_preserves_disk_age() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let ctx = "test-cluster-disk-age";
    app.active_context = ctx.to_string();

    let make_app = |name: &str| srelens_kube::argo::ArgoApplication {
        name: name.to_string(),
        namespace: "argocd".to_string(),
        uid: "uid-1".to_string(),
        resource_version: "1".to_string(),
        project: "default".to_string(),
        destination_server: "".to_string(),
        destination_name: ctx.to_string(),
        destination_namespace: "default".to_string(),
        repo_url: "https://github.com/example/repo".to_string(),
        target_revision: "HEAD".to_string(),
        path: "apps".to_string(),
        sync_status: "Synced".to_string(),
        health_status: "Healthy".to_string(),
        health_message: "".to_string(),
        sync_revision: "123".to_string(),
        operation_phase: "".to_string(),
        operation_message: "".to_string(),
        auto_sync_enabled: true,
        self_heal_enabled: false,
        prune_enabled: false,
        last_sync_time: "".to_string(),
        created_at: "".to_string(),
        resources: vec![],
        sync_history: vec![],
    };

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let written_at = now_secs.saturating_sub(45); // 45 seconds ago

    let fetch_result = srelens_kube::argo::ArgoApplicationsFetchResult {
        all_apps: vec![make_app("cached-app")],
        filtered_apps: vec![make_app("cached-app")],
        is_remote_hub: false,
        truncated: false,
        fetched_at: Some(written_at),
    };
    srelens_kube::argo::save_argo_apps_disk_cache(ctx, &fetch_result);

    app.active_view = ActiveView::Argo(srectl::views::argo_view::ArgoViewState::new());
    app.handle_argo_disk_snapshot(ctx, fetch_result.clone(), written_at, None);

    if let ActiveView::Argo(ref argo) = app.active_view {
        assert_eq!(argo.fetched_at, Some(written_at));
    }

    // Now simulate background task returning the cached result (which also carries fetched_at = written_at)
    app.handle_argo_applications_result(ctx, false, None, Ok(fetch_result));

    if let ActiveView::Argo(ref argo) = app.active_view {
        assert_eq!(
            argo.fetched_at,
            Some(written_at),
            "cached result must NOT overwrite argo.fetched_at to now"
        );
    }

    srelens_kube::argo::invalidate_argo_disk_cache(ctx);
}

#[tokio::test]
async fn argo_late_disk_snapshot_does_not_overwrite_completed_live_snapshot() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let ctx = "test-cluster";
    app.active_context = ctx.to_string();

    let make_app = |name: &str| srelens_kube::argo::ArgoApplication {
        name: name.to_string(),
        namespace: "argocd".to_string(),
        uid: "uid-1".to_string(),
        resource_version: "1".to_string(),
        project: "default".to_string(),
        destination_server: "".to_string(),
        destination_name: "".to_string(),
        destination_namespace: "default".to_string(),
        repo_url: "https://github.com/example/repo".to_string(),
        target_revision: "HEAD".to_string(),
        path: "apps".to_string(),
        sync_status: "Synced".to_string(),
        health_status: "Healthy".to_string(),
        health_message: "".to_string(),
        sync_revision: "123".to_string(),
        operation_phase: "".to_string(),
        operation_message: "".to_string(),
        auto_sync_enabled: true,
        self_heal_enabled: false,
        prune_enabled: false,
        last_sync_time: "".to_string(),
        created_at: "".to_string(),
        resources: vec![],
        sync_history: vec![],
    };

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let disk_secs = now_secs.saturating_sub(60);

    let fresh_result = srelens_kube::argo::ArgoApplicationsFetchResult {
        all_apps: vec![make_app("fresh-app")],
        filtered_apps: vec![make_app("fresh-app")],
        is_remote_hub: false,
        truncated: false,
        fetched_at: Some(now_secs),
    };
    let stale_result = srelens_kube::argo::ArgoApplicationsFetchResult {
        all_apps: vec![make_app("stale-app")],
        filtered_apps: vec![make_app("stale-app")],
        is_remote_hub: false,
        truncated: false,
        fetched_at: Some(disk_secs),
    };

    app.active_view = ActiveView::Argo(srectl::views::argo_view::ArgoViewState::new());
    // Live result finishes first
    app.handle_argo_applications_result(ctx, false, None, Ok(fresh_result));

    // Stale disk snapshot arrives late
    app.handle_argo_disk_snapshot(ctx, stale_result.clone(), disk_secs, None);

    if let ActiveView::Argo(ref argo) = app.active_view {
        assert_eq!(
            argo.fetched_at,
            Some(now_secs),
            "stale disk snapshot must not overwrite fetched_at"
        );
        assert_eq!(argo.applications.len(), 1);
        assert_eq!(
            argo.applications[0].name, "fresh-app",
            "stale disk snapshot must not overwrite fresh applications"
        );
    } else {
        panic!("expected ActiveView::Argo");
    }

    // Late chunk arrives after completion
    app.handle_argo_applications_chunk(ctx, false, None, stale_result);
    if let ActiveView::Argo(ref argo) = app.active_view {
        assert_eq!(
            argo.applications[0].name, "fresh-app",
            "late chunk must not overwrite fresh applications"
        );
    }
}

#[tokio::test]
async fn argo_disk_snapshot_on_hub_context_is_not_remote_hub_and_keeps_all_apps() {
    let _settings = common::env::isolate_settings();
    let (mut app, mut rx) = common::app().await;
    let hub = "hub-cluster-test";
    app.active_context = hub.to_string();
    app.tui_config.argo_hub_context = Some(hub.to_string());

    let make_app = |name: &str, dest: &str| srelens_kube::argo::ArgoApplication {
        name: name.to_string(),
        namespace: "argocd".to_string(),
        uid: "uid-1".to_string(),
        resource_version: "1".to_string(),
        project: "default".to_string(),
        destination_server: "".to_string(),
        destination_name: dest.to_string(),
        destination_namespace: "default".to_string(),
        repo_url: "https://github.com/example/repo".to_string(),
        target_revision: "HEAD".to_string(),
        path: "apps".to_string(),
        sync_status: "Synced".to_string(),
        health_status: "Healthy".to_string(),
        health_message: "".to_string(),
        sync_revision: "123".to_string(),
        operation_phase: "".to_string(),
        operation_message: "".to_string(),
        auto_sync_enabled: true,
        self_heal_enabled: false,
        prune_enabled: false,
        last_sync_time: "".to_string(),
        created_at: "".to_string(),
        resources: vec![],
        sync_history: vec![],
    };

    let all_apps = vec![
        make_app("hub-own-app", hub),
        make_app("spoke-app", "spoke-cluster"),
    ];

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let written_at = now_secs.saturating_sub(45);

    let hub_res = srelens_kube::argo::ArgoApplicationsFetchResult {
        all_apps: all_apps.clone(),
        filtered_apps: all_apps.clone(),
        is_remote_hub: false,
        truncated: false,
        fetched_at: Some(written_at),
    };
    srelens_kube::argo::save_argo_hub_disk_cache(hub, &hub_res);
    srelens_kube::argo::save_argo_apps_disk_cache(hub, &hub_res);

    app.switch_view_to_kind(ResourceKind::ArgoApplications)
        .await;
    while let Ok(Some(event)) =
        tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await
    {
        if let srectl::event::AppEvent::ArgoDiskSnapshot {
            context,
            result,
            written_at,
            hub_context,
        } = event
        {
            app.handle_argo_disk_snapshot(&context, result, written_at, hub_context);
            break;
        }
    }

    if let ActiveView::Argo(ref argo) = app.active_view {
        assert!(
            !argo.is_remote_hub,
            "on hub cluster, is_remote_hub must be false"
        );
        assert_eq!(argo.hub_context_name, None);
        assert_eq!(
            argo.displayed_applications().len(),
            2,
            "hub cluster must display all apps, not filter for spoke"
        );
    } else {
        panic!("expected ActiveView::Argo");
    }

    srelens_kube::argo::invalidate_argo_disk_cache(hub);
    srelens_kube::argo::invalidate_argo_disk_cache(&format!("hub-{}", hub));
}

#[tokio::test]
async fn switching_context_during_hub_listing_starts_no_duplicate_and_fills_spoke_view() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.tui_config.argo_hub_context = Some("tools".to_string());
    app.active_context = "spoke1".to_string();
    app.active_view = ActiveView::Argo(srectl::views::argo_view::ArgoViewState::new());

    // 1. Refresh is in flight for spoke1
    app.argo_refreshing = true;

    // 2. User switches context to spoke2 and then spoke3 while in flight
    app.switch_context("spoke2".to_string()).await;
    assert!(
        app.argo_refreshing,
        "switch to spoke2 preserves in-flight flag"
    );
    assert_eq!(app.active_context, "spoke2");

    app.switch_context("spoke3".to_string()).await;
    assert!(
        app.argo_refreshing,
        "switch to spoke3 preserves in-flight flag"
    );
    assert_eq!(app.active_context, "spoke3");

    // 3. Hub result arrives for the initial request (triggered on spoke1)
    let make_app = |name: &str, dest: &str| srelens_kube::argo::ArgoApplication {
        name: name.to_string(),
        namespace: "argocd".to_string(),
        uid: "uid-1".to_string(),
        resource_version: "1".to_string(),
        project: "default".to_string(),
        destination_server: "".to_string(),
        destination_name: dest.to_string(),
        destination_namespace: "default".to_string(),
        repo_url: "https://github.com/example/repo".to_string(),
        target_revision: "HEAD".to_string(),
        path: "apps".to_string(),
        sync_status: "Synced".to_string(),
        health_status: "Healthy".to_string(),
        health_message: "".to_string(),
        sync_revision: "123".to_string(),
        operation_phase: "".to_string(),
        operation_message: "".to_string(),
        auto_sync_enabled: true,
        self_heal_enabled: false,
        prune_enabled: false,
        last_sync_time: "".to_string(),
        created_at: "".to_string(),
        resources: vec![],
        sync_history: vec![],
    };

    let app_spoke1 = make_app("app-spoke1", "spoke1");
    let app_spoke2 = make_app("app-spoke2", "spoke2");
    let app_spoke3 = make_app("app-spoke3", "spoke3");
    let all_hub_apps = vec![app_spoke1.clone(), app_spoke2.clone(), app_spoke3.clone()];

    app.handle_argo_applications_result(
        "spoke1",
        true,
        Some("tools".to_string()),
        Ok(srelens_kube::argo::ArgoApplicationsFetchResult {
            all_apps: all_hub_apps.clone(),
            filtered_apps: vec![app_spoke1.clone()],
            is_remote_hub: true,
            truncated: false,
            fetched_at: None,
        }),
    );

    assert!(!app.argo_refreshing, "refresh flag cleared on completion");

    // spoke3 view is now active and populated from the shared hub apps!
    if let ActiveView::Argo(ref argo) = app.active_view {
        assert_eq!(argo.applications.len(), 1);
        assert_eq!(argo.applications[0].name, "app-spoke3");
        assert_eq!(argo.all_applications.len(), 3);
        assert!(!argo.is_loading);
        assert!(argo.fetched_at.is_some());
    } else {
        panic!("expected ActiveView::Argo");
    }

    // Snapshots for hub and active spoke are both present and complete
    assert!(app
        .argo_snapshots
        .get("tools")
        .map(|s| s.complete)
        .unwrap_or(false));
    assert!(app
        .argo_snapshots
        .get("spoke3")
        .map(|s| s.complete)
        .unwrap_or(false));
}

#[tokio::test]
async fn argo_view_timer_spaces_out_by_fresh_for_instead_of_frequent_polling() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_context = "ctx-timer".to_string();
    app.active_view = ActiveView::Argo(srectl::views::argo_view::ArgoViewState::new());

    // Fresh snapshot marks attempted_at = now
    let snap = app
        .argo_snapshots
        .entry("ctx-timer".to_string())
        .or_default();
    snap.attempted_at = Some(std::time::Instant::now());

    // Run 50 ticks (would previously trigger every 40 ticks = 4s)
    for _ in 0..50 {
        app.handle_tick();
    }

    // No background refresh was started because attempted_at < ARGO_FRESH_FOR (10 min)
    assert!(
        !app.argo_refreshing,
        "tick did not start refresh during fresh window"
    );
}

#[tokio::test]
async fn changed_view_shares_argo_snapshot_from_hub() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.tui_config.argo_hub_context = Some("tools-hub".to_string());
    app.active_context = "spoke-changed".to_string();

    let make_app = |name: &str, dest: &str| srelens_kube::argo::ArgoApplication {
        name: name.to_string(),
        namespace: "argocd".to_string(),
        uid: "uid-1".to_string(),
        resource_version: "1".to_string(),
        project: "default".to_string(),
        destination_server: "".to_string(),
        destination_name: dest.to_string(),
        destination_namespace: "default".to_string(),
        repo_url: "https://github.com/example/repo".to_string(),
        target_revision: "HEAD".to_string(),
        path: "apps".to_string(),
        sync_status: "Synced".to_string(),
        health_status: "Healthy".to_string(),
        health_message: "".to_string(),
        sync_revision: "123".to_string(),
        operation_phase: "".to_string(),
        operation_message: "".to_string(),
        auto_sync_enabled: true,
        self_heal_enabled: false,
        prune_enabled: false,
        last_sync_time: "".to_string(),
        created_at: "".to_string(),
        resources: vec![],
        sync_history: vec![],
    };

    let app_changed = make_app("spoke-app", "spoke-changed");
    let hub_snap = app
        .argo_snapshots
        .entry("tools-hub".to_string())
        .or_default();
    hub_snap.complete = true;
    hub_snap.result = srelens_kube::argo::ArgoApplicationsFetchResult {
        all_apps: vec![app_changed.clone()],
        filtered_apps: vec![app_changed.clone()],
        is_remote_hub: true,
        truncated: false,
        fetched_at: None,
    };
    hub_snap.fetched_at = Some(srelens_kube::k8s_openapi::jiff::Timestamp::now());

    // ensure_argo_snapshot on spoke-changed populates from tools-hub snapshot immediately
    app.ensure_argo_snapshot();
    let spoke_snap = app
        .argo_snapshots
        .get("spoke-changed")
        .expect("spoke snapshot populated");
    assert!(spoke_snap.complete);
    assert_eq!(spoke_snap.result.filtered_apps.len(), 1);
    assert_eq!(spoke_snap.result.filtered_apps[0].name, "spoke-app");
    assert_eq!(spoke_snap.hub.as_deref(), Some("tools-hub"));
}

#[tokio::test]
async fn argo_view_prioritizes_local_argocd_when_installed_even_if_hub_context_is_set() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_context = "cluster-local".to_string();
    app.tui_config.argo_hub_context = Some("tools-hub".to_string());

    let argo_state = srectl::views::argo_view::ArgoViewState::new();
    app.active_view = ActiveView::Argo(argo_state);

    let local_app = srelens_kube::argo::ArgoApplication {
        name: "local-app".to_string(),
        namespace: "argocd".to_string(),
        uid: String::new(),
        resource_version: String::new(),
        project: "default".to_string(),
        destination_server: "https://kubernetes.default.svc".to_string(),
        destination_name: "".to_string(),
        destination_namespace: "default".to_string(),
        repo_url: "https://github.com/example/repo".to_string(),
        target_revision: "main".to_string(),
        path: "k8s".to_string(),
        sync_status: "Synced".to_string(),
        health_status: "Healthy".to_string(),
        health_message: "".to_string(),
        sync_revision: "a1b2c3d".to_string(),
        operation_phase: "".to_string(),
        operation_message: "".to_string(),
        auto_sync_enabled: true,
        self_heal_enabled: true,
        prune_enabled: false,
        last_sync_time: "2026-03-01T10:00:00Z".to_string(),
        created_at: "2026-01-01T10:00:00Z".to_string(),
        resources: vec![],
        sync_history: vec![],
    };

    // When ArgoCD is installed locally, is_remote_hub is false even though hub_context is set.
    app.handle_argo_applications_result(
        "cluster-local",
        false,
        Some("tools-hub".to_string()),
        Ok(srelens_kube::argo::ArgoApplicationsFetchResult {
            all_apps: vec![local_app.clone()],
            filtered_apps: vec![local_app.clone()],
            is_remote_hub: false,
            truncated: false,
            fetched_at: None,
        }),
    );

    if let ActiveView::Argo(ref argo) = app.active_view {
        assert_eq!(argo.applications.len(), 1);
        assert_eq!(argo.applications[0].name, "local-app");
        assert!(
            !argo.is_remote_hub,
            "local cluster must not be treated as remote hub"
        );
        assert_eq!(
            argo.hub_context_name, None,
            "hub context name must be None for local cluster"
        );
    } else {
        panic!("expected ActiveView::Argo");
    }

    // Opening detail for local app must have hub_context = None so queries target local cluster
    if let ActiveView::Argo(ref argo) = app.active_view {
        let hub_ctx = argo.hub_context_name.clone();
        app.open_argo_detail(local_app.clone(), hub_ctx);
    }
    if let ActiveView::ArgoDetail(ref detail) = app.active_view {
        assert_eq!(
            detail.hub_context, None,
            "detail view for local app must have None hub_context"
        );
        assert_eq!(detail.app_name, "local-app");
    } else {
        panic!("expected ActiveView::ArgoDetail");
    }

    // Navigate back
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::Argo(_)));

    // Now test spoke cluster without local ArgoCD (falls back to hub, is_remote_hub = true)
    let hub_app = srelens_kube::argo::ArgoApplication {
        name: "spoke-app".to_string(),
        namespace: "argocd".to_string(),
        uid: String::new(),
        resource_version: String::new(),
        project: "default".to_string(),
        destination_server: "https://10.0.0.2:6443".to_string(),
        destination_name: "".to_string(),
        destination_namespace: "default".to_string(),
        repo_url: "https://github.com/example/repo".to_string(),
        target_revision: "main".to_string(),
        path: "k8s".to_string(),
        sync_status: "Synced".to_string(),
        health_status: "Healthy".to_string(),
        health_message: "".to_string(),
        sync_revision: "a1b2c3d".to_string(),
        operation_phase: "".to_string(),
        operation_message: "".to_string(),
        auto_sync_enabled: true,
        self_heal_enabled: true,
        prune_enabled: false,
        last_sync_time: "2026-03-01T10:00:00Z".to_string(),
        created_at: "2026-01-01T10:00:00Z".to_string(),
        resources: vec![],
        sync_history: vec![],
    };

    app.handle_argo_applications_result(
        "cluster-local",
        true,
        Some("tools-hub".to_string()),
        Ok(srelens_kube::argo::ArgoApplicationsFetchResult {
            all_apps: vec![hub_app.clone()],
            filtered_apps: vec![hub_app.clone()],
            is_remote_hub: true,
            truncated: false,
            fetched_at: None,
        }),
    );

    if let ActiveView::Argo(ref argo) = app.active_view {
        assert!(
            argo.is_remote_hub,
            "spoke cluster falling back to hub must have is_remote_hub = true"
        );
        assert_eq!(argo.hub_context_name.as_deref(), Some("tools-hub"));
        let hub_ctx = argo.hub_context_name.clone();
        app.open_argo_detail(hub_app.clone(), hub_ctx);
    } else {
        panic!("expected ActiveView::Argo");
    }

    if let ActiveView::ArgoDetail(ref detail) = app.active_view {
        assert_eq!(detail.hub_context.as_deref(), Some("tools-hub"));
    } else {
        panic!("expected ActiveView::ArgoDetail");
    }
}

#[tokio::test]
async fn test_argo_app_handlers_and_interactions() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_context = "test-cluster".to_string();
    app.active_view = ActiveView::Argo(srectl::views::argo_view::ArgoViewState::new());

    // 1. Handle applications error result
    app.handle_argo_applications_result(
        "test-cluster",
        false,
        None,
        Err("Cluster connection failed".to_string()),
    );
    if let ActiveView::Argo(ref argo) = app.active_view {
        assert_eq!(argo.error.as_deref(), Some("Cluster connection failed"));
        assert!(!argo.is_loading);
    } else {
        panic!("expected ActiveView::Argo");
    }

    // 2. Handle action results
    app.handle_argo_action_result("Sync", Ok("Sync initiated".to_string()));
    assert!(app
        .toast
        .as_ref()
        .map(|(msg, _, _)| msg.contains("Sync initiated"))
        .unwrap_or(false));

    app.handle_argo_action_result("Hard Refresh", Err("Refresh failed".to_string()));
    assert!(app
        .toast
        .as_ref()
        .map(|(msg, _, _)| msg.contains("Refresh failed"))
        .unwrap_or(false));

    // 3. Populate applications and navigate
    let test_app = srelens_kube::argo::ArgoApplication {
        name: "test-service".to_string(),
        namespace: "argocd".to_string(),
        uid: String::new(),
        resource_version: String::new(),
        project: "default".to_string(),
        destination_server: "https://10.0.0.1:6443".to_string(),
        destination_name: "".to_string(),
        destination_namespace: "default".to_string(),
        repo_url: "https://github.com/org/repo".to_string(),
        target_revision: "main".to_string(),
        path: "deploy".to_string(),
        sync_status: "Synced".to_string(),
        health_status: "Healthy".to_string(),
        health_message: "".to_string(),
        sync_revision: "1234567".to_string(),
        operation_phase: "".to_string(),
        operation_message: "".to_string(),
        auto_sync_enabled: false,
        self_heal_enabled: false,
        prune_enabled: false,
        last_sync_time: "2026-03-01T00:00:00Z".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        resources: vec![],
        sync_history: vec![],
    };

    app.handle_argo_applications_result(
        "test-cluster",
        false,
        None,
        Ok(srelens_kube::argo::ArgoApplicationsFetchResult {
            all_apps: vec![test_app.clone()],
            filtered_apps: vec![test_app.clone()],
            is_remote_hub: false,
            truncated: false,
            fetched_at: None,
        }),
    );

    // Press Enter to open detail
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.active_view, ActiveView::ArgoDetail(_)));

    // Handle detail result (Ok and Err)
    app.handle_argo_detail_result(
        "test-cluster",
        "argocd",
        "test-service",
        Ok(test_app.clone()),
    );
    if let ActiveView::ArgoDetail(ref detail) = app.active_view {
        assert_eq!(detail.app_name, "test-service");
        assert!(!detail.is_loading);
    }

    app.handle_argo_detail_result(
        "test-cluster",
        "argocd",
        "test-service",
        Err("Failed to fetch detail".to_string()),
    );
    if let ActiveView::ArgoDetail(ref detail) = app.active_view {
        assert_eq!(detail.error.as_deref(), Some("Failed to fetch detail"));
    }

    // Tab navigation in detail view
    press(&mut app, key(KeyCode::Tab)).await;
    if let ActiveView::ArgoDetail(ref detail) = app.active_view {
        assert_eq!(
            detail.active_tab,
            srectl::views::argo_detail_view::ArgoDetailTab::ManagedResources
        );
    }

    press(&mut app, key(KeyCode::Char('3'))).await;
    if let ActiveView::ArgoDetail(ref detail) = app.active_view {
        assert_eq!(
            detail.active_tab,
            srectl::views::argo_detail_view::ArgoDetailTab::Drift
        );
    }

    // Press Esc to return to Argo list view
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::Argo(_)));
}

#[tokio::test]
async fn assistant_modified_enter_breaks_the_line_and_plain_enter_sends() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::Assistant;

    for modifier in [
        KeyModifiers::CONTROL,
        KeyModifiers::SHIFT,
        KeyModifiers::ALT,
    ] {
        app.assistant_state.input.clear();
        app.assistant_state.input_cursor = None;
        press(&mut app, ch('a')).await;
        press(&mut app, KeyEvent::new(KeyCode::Enter, modifier)).await;
        press(&mut app, ch('b')).await;
        assert_eq!(
            app.assistant_state.input, "a\nb",
            "{modifier:?}+Enter is a line break"
        );
        assert!(
            !app.assistant_state.is_busy,
            "{modifier:?}+Enter did not send"
        );
    }

    // Plain Enter sends: the input is taken for the turn.
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.assistant_state.input.is_empty(), "plain Enter submits");
}

#[tokio::test]
async fn assistant_paste_keeps_line_breaks_and_lands_at_the_cursor() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::Assistant;
    app.assistant_state.input = "see: ".to_string();
    app.assistant_state.input_cursor = None;

    app.handle_paste("line one\r\nline two\rline three".to_string());

    assert_eq!(
        app.assistant_state.input,
        "see: line one\nline two\nline three"
    );
}

#[tokio::test]
async fn assistant_opens_in_caveman_ultra_until_the_user_chooses() {
    let _settings = common::env::isolate_settings();
    let (app, _rx) = common::app().await;
    assert_eq!(
        app.assistant_state.caveman_level,
        Some(srectl::ai_skills::CavemanLevel::Ultra)
    );
}

#[tokio::test]
async fn assistant_view_cursor_navigation_and_word_skipping() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::Assistant;
    app.active_namespace = "default".to_string();

    app.assistant_state.input = "hello world foo".to_string();
    app.assistant_state.input_cursor = None; // Cursor at end (15)
    assert_eq!(app.assistant_state.cursor_pos(), 15);

    // 1. Option+Left (Alt+Left) skips word left -> before "foo" (index 12)
    press(&mut app, KeyEvent::new(KeyCode::Left, KeyModifiers::ALT)).await;
    assert_eq!(app.assistant_state.cursor_pos(), 12);

    // 2. Alt+b (macOS terminal word left) -> before "world" (index 6)
    press(
        &mut app,
        KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT),
    )
    .await;
    assert_eq!(app.assistant_state.cursor_pos(), 6);

    // 3. Ctrl+Left (Windows/Linux word left) -> start of "hello" (index 0)
    press(
        &mut app,
        KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL),
    )
    .await;
    assert_eq!(app.assistant_state.cursor_pos(), 0);

    // 4. Option+Right (Alt+Right) skips word right -> start of "world" (index 6)
    press(&mut app, KeyEvent::new(KeyCode::Right, KeyModifiers::ALT)).await;
    assert_eq!(app.assistant_state.cursor_pos(), 6);

    // 5. Alt+f (macOS terminal word right) -> start of "foo" (index 12)
    press(
        &mut app,
        KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT),
    )
    .await;
    assert_eq!(app.assistant_state.cursor_pos(), 12);

    // 6. Ctrl+A moves cursor to start (0) and does NOT toggle cluster namespace
    let ns_before = app.active_namespace.clone();
    press(
        &mut app,
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
    )
    .await;
    assert_eq!(
        app.assistant_state.cursor_pos(),
        0,
        "Ctrl+A must move cursor to start of text"
    );
    assert_eq!(
        app.active_namespace, ns_before,
        "Ctrl+A in Assistant must not toggle cluster namespace"
    );

    // 7. Ctrl+E moves cursor to end (15) and does NOT trigger conversation save
    press(
        &mut app,
        KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
    )
    .await;
    assert_eq!(
        app.assistant_state.cursor_pos(),
        15,
        "Ctrl+E must move cursor to end of text"
    );
    assert!(
        app.toast.is_none(),
        "Ctrl+E must not trigger conversation save toast"
    );

    // 8. Cmd+Left (Super+Left on macOS) moves cursor to start (0)
    press(&mut app, KeyEvent::new(KeyCode::Left, KeyModifiers::SUPER)).await;
    assert_eq!(
        app.assistant_state.cursor_pos(),
        0,
        "Cmd+Left must move cursor to start"
    );

    // 9. Cmd+Right (Super+Right on macOS) moves cursor to end (15)
    press(&mut app, KeyEvent::new(KeyCode::Right, KeyModifiers::SUPER)).await;
    assert_eq!(
        app.assistant_state.cursor_pos(),
        15,
        "Cmd+Right must move cursor to end"
    );

    // 10. Ctrl+O triggers conversation save and displays toast
    press(
        &mut app,
        KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
    )
    .await;
    assert!(app.toast.is_some(), "Ctrl+O must trigger conversation save");
}

// ---------------------------------------------------------------------------
// Help, quit, toasts, assistant drawer, settings
// ---------------------------------------------------------------------------

#[tokio::test]
async fn question_mark_opens_help_and_esc_q_or_question_mark_close_it() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    press(&mut app, ch('?')).await;
    assert!(app.show_help);
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("Cheat Sheet"), "screen: {}", screen);
    press(&mut app, ch('j')).await;
    assert!(app.show_help, "other keys are swallowed while help is open");
    press(&mut app, ch('q')).await;
    assert!(!app.show_help);
    press(&mut app, ch('?')).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(!app.show_help);
    press(&mut app, ch('?')).await;
    press(&mut app, ch('?')).await;
    assert!(!app.show_help);
}

#[tokio::test]
async fn ctrl_c_stops_the_app_even_inside_a_modal_or_help() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.show_help = true;
    app.modal = Some(Modal::Confirm {
        title: "t".into(),
        message: "m".into(),
        action_name: "noop".into(),
        is_destructive: false,
    });
    press(&mut app, ctrl('c')).await;
    assert!(!app.is_running);
    assert!(app.show_help, "nothing else is touched");
}

#[tokio::test]
async fn a_toast_older_than_four_seconds_is_dropped_on_the_next_keypress() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.toast = Some(("stale".into(), ago(5), Style::default()));
    press(&mut app, ch('?')).await;
    assert!(app.toast.is_none());
    app.toast = Some(("fresh".into(), Instant::now(), Style::default()));
    press(&mut app, ch('?')).await;
    assert_eq!(toast(&app), "fresh");
}

#[tokio::test]
async fn tab_toggles_the_assistant_drawer_and_its_esc_clears_suggestions_and_selection() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    press(&mut app, key(KeyCode::Tab)).await;
    assert!(matches!(app.active_view, ActiveView::Assistant));
    assert_eq!(app.nav_stack.len(), 1);
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("AI Assistant"), "screen: {}", screen);
    press(&mut app, key(KeyCode::Tab)).await;
    assert!(matches!(app.active_view, ActiveView::Table(_)));
    assert!(app.nav_stack.is_empty());

    press(&mut app, key(KeyCode::Tab)).await;
    app.assistant_state.input = "/cr".into();
    app.assistant_state.update_slash_suggestions();
    assert!(!app.assistant_state.slash_suggestions.is_empty());
    press(&mut app, ch(':')).await;
    assert_eq!(
        app.input_mode,
        InputMode::Normal,
        "':' with a draft goes to the composer, not the prompt"
    );
    assert_eq!(
        app.assistant_state.input, "/cr:",
        "the character lands in the composer"
    );
    press(&mut app, ch('?')).await;
    assert!(
        !app.show_help,
        "'?' with a draft goes to the composer, not help"
    );
    assert_eq!(app.assistant_state.input, "/cr:?");

    app.assistant_state.input = "/cr".into();
    app.assistant_state.update_slash_suggestions();
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(
        app.assistant_state.slash_suggestions.is_empty(),
        "esc first drops the suggestions"
    );
    assert!(matches!(app.active_view, ActiveView::Assistant));

    app.assistant_state.update_slash_suggestions();
    press(&mut app, key(KeyCode::Tab)).await;
    assert!(app.assistant_state.input.starts_with('/'));
    assert!(
        app.assistant_state.input.ends_with(' '),
        "tab completes the slash command"
    );
    assert!(matches!(app.active_view, ActiveView::Assistant));

    app.assistant_state.start_selection(0, 0);
    app.assistant_state.update_selection(0, 4);
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(
        app.assistant_state.selection.is_none(),
        "esc drops the selection"
    );
    assert!(matches!(app.active_view, ActiveView::Assistant));

    app.assistant_state.input.clear();
    press(&mut app, ch('/')).await;
    assert_eq!(
        app.input_mode,
        InputMode::Normal,
        "'/' in the assistant is a slash command, not a filter"
    );
    assert_eq!(app.assistant_state.input, "/");
    app.assistant_state.input.clear();
    app.assistant_state.update_slash_suggestions();
    press(&mut app, ch(':')).await;
    assert_eq!(
        app.input_mode,
        InputMode::Command,
        "an empty composer lets ':' open the prompt"
    );
}

#[tokio::test]
async fn tab_on_workloads_cycles_segments_and_on_wide_events_focuses_the_reason_rail() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![
            json!({ "name": "web", "namespace": "default", "kind": "Deployment" }),
            json!({ "name": "web-1", "namespace": "default", "kind": "Pod" }),
        ],
    );
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(table(&app).workload_segment, WorkloadSegment::Deployment);
    assert_eq!(table(&app).filtered_indices.len(), 1);
    assert_eq!(toast(&app), "Segment: Deployment");
    assert!(matches!(app.active_view, ActiveView::Table(_)));

    set_table(
        &mut app,
        ResourceKind::Events,
        vec![json!({ "name": "e", "reason": "Pulled", "object": "Pod/p" })],
    );
    table_mut(&mut app).last_area_width.set(120);
    press(&mut app, key(KeyCode::Tab)).await;
    assert!(table(&app).reason_rail_focused);
    press(&mut app, key(KeyCode::Tab)).await;
    assert!(
        !table(&app).reason_rail_focused,
        "tab in the rail hands focus back"
    );

    table_mut(&mut app).last_area_width.set(80);
    press(&mut app, key(KeyCode::Tab)).await;
    assert!(
        matches!(app.active_view, ActiveView::Assistant),
        "a narrow events table opens the assistant"
    );
}

#[tokio::test]
async fn with_cursor_as_the_agent_the_assistant_turns_to_cursor_agent_not_the_provider() {
    let mut settings = common::env::isolate_settings();
    // Nowhere to find cursor-agent (`common::app` looks for no agent), and
    // no provider key to fall back on.
    settings.remove_env("ANTHROPIC_API_KEY");
    let (mut app, _rx) = common::app().await;
    app.ai_settings.agent = srelens_agent::adapter::AgentKind::Cursor;
    app.ai_settings.default_provider = srectl::AiProvider::Anthropic;
    app.ai_settings.api_keys.clear();

    app.submit_assistant_query("why?".to_string(), "why?".to_string());

    let last = &app.assistant_state.messages.last().unwrap().content;
    assert!(last.contains("Cursor CLI was not found"), "{last}");
    assert!(
        last.contains("https://docs.cursor.com/en/cli/overview"),
        "{last}"
    );
}

#[tokio::test]
async fn asking_a_local_agent_that_is_not_installed_says_where_to_get_it() {
    use srelens_agent::adapter::AgentKind;
    let mut settings = common::env::isolate_settings();
    settings.remove_env("ANTHROPIC_API_KEY");
    let (mut app, _rx) = common::app().await;
    app.ai_settings.api_keys.clear();

    for (kind, name, url) in [
        (
            AgentKind::Claude,
            "Claude Code",
            "https://docs.anthropic.com/en/docs/claude-code/setup",
        ),
        (
            AgentKind::Codex,
            "Codex",
            "https://developers.openai.com/codex/cli/",
        ),
    ] {
        app.ai_settings.agent = kind;
        app.submit_assistant_query("hi".to_string(), "hi".to_string());

        let last = &app.assistant_state.messages.last().unwrap().content;
        assert!(last.contains(name), "{last}");
        assert!(last.contains(url), "{last}");
        assert!(
            !last.contains("No API key"),
            "a local agent never falls back to the provider path: {last}"
        );
    }
}

/// A do-nothing `program` in `dir`, named as this platform runs it.
fn plant_fake_agent(dir: &std::path::Path, program: &str) {
    let (name, body) = if cfg!(windows) {
        (format!("{program}.cmd"), "@echo off\r\n")
    } else {
        (program.to_string(), "#!/bin/sh\n")
    };
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[tokio::test]
async fn agents_are_looked_for_where_the_app_is_told_not_on_the_process_path() {
    use srectl::views::settings_view::PickerTarget;
    use srelens_agent::adapter::AgentKind;
    let mut settings = common::env::isolate_settings();
    // Claude Code and Codex on PATH, as on a dev box or CI image with them...
    let installed = tempfile::tempdir().unwrap();
    plant_fake_agent(installed.path(), "claude");
    plant_fake_agent(installed.path(), "codex");
    settings.set_env("PATH", installed.path());
    settings.set_env("HOME", installed.path());
    let (mut app, mut rx) = common::app().await;
    // ...but the app is told to look in an empty directory.
    let empty = tempfile::tempdir().unwrap();
    app.agent_search = common::agents_only_in(empty.path());

    // The Assistant does not run the one on PATH.
    app.ai_settings.agent = AgentKind::Claude;
    app.submit_assistant_query("hi".to_string(), "hi".to_string());
    let last = &app.assistant_state.messages.last().unwrap().content;
    assert!(last.contains("Claude Code CLI was not found"), "{last}");

    // The Agent card does not list it.
    app.switch_view_to_kind(ResourceKind::Settings).await;
    assert_eq!(settings_view(&app).agent_paths, Vec::new());

    // The model picker does not run it to list models.
    app.open_model_picker(PickerTarget::Agent(AgentKind::Codex));
    let result = loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), rx.recv())
            .await
            .expect("the list comes back")
            .expect("the channel stays open");
        if let AppEvent::ModelsLoaded { result, .. } = ev {
            break result;
        }
    };
    assert_eq!(result, Err("Codex is not installed".to_string()));
}

/// Sets its flag when dropped, as a turn's agent guard ends the agent.
struct Ended(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A turn that runs until it is stopped, and the flag its end sets.
fn endless_turn() -> (
    tokio::task::AbortHandle,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let guard = Ended(ended.clone());
    let task = tokio::spawn(async move {
        let _guard = guard;
        std::future::pending::<()>().await;
    });
    (task.abort_handle(), ended)
}

/// On exit srectl removes its Cursor chat root, which a live agent may be
/// running in (on Windows a directory in use cannot be removed): every turn,
/// in the open context and in the background, has ended first.
#[tokio::test]
async fn stopping_the_assistant_turns_ends_every_one_before_returning() {
    use std::sync::atomic::Ordering;
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let (here, here_ended) = endless_turn();
    let (there, there_ended) = endless_turn();
    app.assistant_state.task = Some(here);
    let mut background =
        srectl::views::assistant_view::AssistantViewState::for_context("other-cluster");
    background.task = Some(there);
    app.assistant_states
        .insert("other-cluster".to_string(), background);

    app.stop_assistant_turns().await;

    assert!(here_ended.load(Ordering::SeqCst), "the open context's turn");
    assert!(there_ended.load(Ordering::SeqCst), "a background turn");
}

/// #1120: srectl keeps no conversation past its own exit, so every Copilot
/// session it is still holding, in the open context and in the background,
/// goes from Copilot's store then; another agent's session id is left alone.
#[tokio::test]
async fn leaving_srectl_removes_the_copilot_sessions_it_was_holding() {
    use srelens_agent::adapter::AgentKind;
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let home = tempfile::tempdir().unwrap();
    let dir = |id: &str| home.path().join("session-state").join(id);
    let (here, there, codex) = (
        "a4f16191-3faf-498d-88d0-f62020151070",
        "8d9c6120-8070-4229-9146-7460f1faa612",
        "01a15e55-92e4-7cb3-81c4-9688adf89849",
    );
    for id in [here, there, codex] {
        std::fs::create_dir_all(dir(id)).unwrap();
    }
    app.assistant_state.chat_agent = Some(AgentKind::Copilot);
    app.assistant_state.cli_resume_id = Some(here.to_string());
    for (ctx, agent, id) in [("b", AgentKind::Copilot, there), ("c", AgentKind::Codex, codex)] {
        let mut background = srectl::views::assistant_view::AssistantViewState::for_context(ctx);
        background.chat_agent = Some(agent);
        background.cli_resume_id = Some(id.to_string());
        app.assistant_states.insert(ctx.to_string(), background);
    }

    app.remove_copilot_sessions(home.path());

    assert!(!dir(here).exists(), "the open context's session");
    assert!(!dir(there).exists(), "a background context's session");
    assert!(dir(codex).exists(), "a Codex thread id is not a Copilot session");
}

#[tokio::test]
async fn clearing_the_conversation_starts_the_agent_afresh() {
    use srelens_agent::adapter::AgentKind;
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::Assistant;
    let before = app.assistant_state.conversation_id.clone();
    app.assistant_state.cli_resume_id = Some("s-1".to_string());
    app.assistant_state.chat_agent = Some(AgentKind::Claude);

    press(&mut app, ctrl('l')).await;

    assert_eq!(app.assistant_state.cli_resume_id, None);
    assert_ne!(app.assistant_state.conversation_id, before);
    assert_eq!(app.assistant_state.chat_agent, None);
}

#[tokio::test]
async fn switching_agent_starts_the_new_one_afresh() {
    use srelens_agent::adapter::AgentKind;
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let before = app.assistant_state.conversation_id.clone();
    app.assistant_state.cli_resume_id = Some("claude-session".to_string());
    app.assistant_state.chat_agent = Some(AgentKind::Claude);
    app.assistant_state
        .messages
        .push(srectl::views::assistant_view::ChatMessage {
            role: "user".to_string(),
            content: "earlier question".to_string(),
            timestamp: "10:00:00".to_string(),
            tool_calls: Vec::new(),
            token_usage: None,
        });
    app.ai_settings.agent = AgentKind::Codex;

    app.submit_assistant_query("hi".to_string(), "hi".to_string());

    let ai = &app.assistant_state;
    assert_eq!(
        ai.cli_resume_id, None,
        "Codex cannot resume Claude's session"
    );
    assert_ne!(ai.conversation_id, before);
    assert_eq!(ai.chat_agent, Some(AgentKind::Codex));
    assert!(
        ai.messages.iter().any(|m| m.content == "earlier question"),
        "the transcript stays on screen when the agent changes"
    );
}

#[tokio::test]
async fn asking_the_same_agent_again_keeps_its_conversation() {
    use srelens_agent::adapter::AgentKind;
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.ai_settings.agent = AgentKind::Codex;
    let before = app.assistant_state.conversation_id.clone();

    // The first turn marks the conversation as Codex's and keeps its id.
    app.submit_assistant_query("one".to_string(), "one".to_string());
    assert_eq!(app.assistant_state.chat_agent, Some(AgentKind::Codex));
    assert_eq!(app.assistant_state.conversation_id, before);

    // A later turn with the same agent resumes it.
    app.assistant_state.cli_resume_id = Some("s-1".to_string());
    app.submit_assistant_query("two".to_string(), "two".to_string());
    assert_eq!(app.assistant_state.cli_resume_id.as_deref(), Some("s-1"));
    assert_eq!(app.assistant_state.conversation_id, before);
}

#[tokio::test]
async fn switching_agent_leaves_the_old_agents_history_behind() {
    use srelens_agent::adapter::AgentKind;
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    // srelens's own agent has talked here...
    app.assistant_state.chat_agent = Some(AgentKind::Srelens);
    let old = app.assistant_state.native_history.clone();
    old.try_lock()
        .unwrap()
        .push(srelens_llm::types::Turn::User("earlier".to_string()));
    app.ai_settings.agent = AgentKind::Claude;

    // ...and the user moves to Claude.
    app.submit_assistant_query("hi".to_string(), "hi".to_string());

    let now = &app.assistant_state.native_history;
    assert!(
        !std::sync::Arc::ptr_eq(&old, now),
        "a fresh history, so a late write from the old native turn lands in the old one"
    );
    assert!(now.try_lock().unwrap().is_empty());
    assert_eq!(old.try_lock().unwrap().len(), 1, "the old one is untouched");
}

#[tokio::test]
async fn clearing_the_conversation_gives_the_native_agent_a_fresh_history() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::Assistant;
    let old = app.assistant_state.native_history.clone();
    old.try_lock()
        .unwrap()
        .push(srelens_llm::types::Turn::User("earlier".to_string()));

    press(&mut app, ctrl('l')).await;

    let now = &app.assistant_state.native_history;
    assert!(!std::sync::Arc::ptr_eq(&old, now));
    assert!(now.try_lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_installed_local_agent_gets_the_turn_and_its_session_comes_back() {
    use srelens_agent::adapter::AgentKind;
    let mut settings = common::env::isolate_settings();
    // A fake `claude` first on PATH: a batch shim on Windows (as npm installs
    // it), a shell script elsewhere. It answers with Claude's stream-json.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("transcript.jsonl"),
        concat!(
            r#"{"type":"system","subtype":"init","session_id":"s-1"}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hello"}]},"session_id":"s-1"}"#,
            "\n",
            r#"{"type":"result","subtype":"success","session_id":"s-1"}"#,
            "\n",
        ),
    )
    .unwrap();
    // It also records what it was started with: the Cursor key variable in
    // `env.txt`, and one argv entry per line in `argv.txt`.
    let (name, script) = if cfg!(windows) {
        (
            "claude.cmd",
            concat!(
                "@echo off\r\n",
                "setlocal enabledelayedexpansion\r\n",
                // `shift` moves %0 too, so the directory is taken first.
                "set \"d=%~dp0\"\r\n",
                "echo [!CURSOR_API_KEY!]> \"%d%env.txt\"\r\n",
                ":next\r\n",
                "if \"%~1\"==\"\" goto done\r\n",
                "set \"arg=%~1\"\r\n",
                "echo !arg!>> \"%d%argv.txt\"\r\n",
                "shift\r\n",
                "goto next\r\n",
                ":done\r\n",
                "more > \"%d%stdin.txt\"\r\n",
                "type \"%d%transcript.jsonl\"\r\n",
            )
            .to_string(),
        )
    } else {
        (
            "claude",
            concat!(
                "#!/bin/sh\n",
                "d=\"$(dirname \"$0\")\"\n",
                "printf '[%s]\\n' \"$CURSOR_API_KEY\" > \"$d/env.txt\"\n",
                "printf '%s\\n' \"$@\" > \"$d/argv.txt\"\n",
                "cat > \"$d/stdin.txt\"\n",
                "cat \"$d/transcript.jsonl\"\n",
            )
            .to_string(),
        )
    };
    let bin = dir.path().join(name);
    std::fs::write(&bin, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(std::iter::once(dir.path().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    settings.set_env("PATH", path);
    settings.set_env("HOME", dir.path());
    settings.remove_env("CURSOR_API_KEY");
    let (mut app, mut rx) = common::app().await;
    app.agent_search = common::agents_only_in(dir.path());
    app.ai_settings.agent = AgentKind::Claude;
    // A Cursor key is stored, and Claude has its own model and a session to
    // resume. The key must stay out of Claude's environment; the model and
    // the session must reach its command line.
    app.ai_settings
        .api_keys
        .insert("cursor".to_string(), "cursor-secret-123".to_string());
    app.ai_settings
        .set_agent_model(AgentKind::Claude, Some("sonnet".to_string()));
    app.assistant_state.chat_agent = Some(AgentKind::Claude);
    app.assistant_state.cli_resume_id = Some("resume-1".to_string());
    let conversation = app.assistant_state.conversation_id.clone();

    app.submit_assistant_query("why?".to_string(), "why?".to_string());

    assert!(app.assistant_state.is_busy, "the turn is under way");
    let mut results = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), rx.recv())
            .await
            .expect("the turn ends")
            .expect("the channel stays open");
        if let AppEvent::ActionResult { title, result } = ev {
            let done = title.starts_with("ai_done:");
            results.push((title, result));
            if done {
                break;
            }
        }
    }
    let ctx = &app.active_context;
    assert!(
        results
            .iter()
            .any(|(t, r)| *t == format!("ai_chunk:{ctx}") && r.as_deref() == Ok("hello")),
        "Claude's answer reaches the Assistant: {results:?}"
    );
    assert!(
        results
            .iter()
            .any(|(t, r)| *t == format!("ai_session:{ctx}")
                && r.as_deref() == Ok(format!("{conversation}|s-1").as_str())),
        "the session is kept for the next turn: {results:?}"
    );

    let seen_env = std::fs::read_to_string(dir.path().join("env.txt")).unwrap();
    assert!(
        !seen_env.contains("cursor-secret-123"),
        "the Cursor key reaches only a Cursor child: {seen_env:?}"
    );
    let argv: Vec<String> = std::fs::read_to_string(dir.path().join("argv.txt"))
        .unwrap()
        .lines()
        .map(|l| l.trim().to_string())
        .collect();
    assert!(
        argv.windows(2).any(|w| w == ["--model", "sonnet"]),
        "Claude runs on its own model: {argv:?}"
    );
    assert!(
        argv.windows(2).any(|w| w == ["--resume", "resume-1"]),
        "Claude resumes its own session: {argv:?}"
    );
}

/// A local agent's turn runs under the agent's own timeout, not the
/// provider's.
#[tokio::test]
async fn a_local_agents_turn_runs_under_its_own_timeout() {
    use srelens_agent::adapter::AgentKind;
    let _settings = common::env::isolate_settings();
    let dir = tempfile::tempdir().unwrap();
    let (name, script) = if cfg!(windows) {
        ("claude.cmd", "@ping -n 60 127.0.0.1 >nul\r\n")
    } else {
        ("claude", "#!/bin/sh\nexec sleep 60\n")
    };
    let bin = dir.path().join(name);
    std::fs::write(&bin, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (mut app, mut rx) = common::app().await;
    app.agent_search = common::agents_only_in(dir.path());
    app.ai_settings.agent = AgentKind::Claude;
    app.ai_settings
        .set_agent_timeout_seconds(AgentKind::Claude, 5);
    let provider = app.ai_settings.default_provider;
    app.ai_settings.set_timeout_seconds(provider, 3600);

    app.submit_assistant_query("why?".to_string(), "why?".to_string());

    let chunk = format!("ai_chunk:{}", app.active_context);
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), rx.recv())
            .await
            .expect("the turn times out under Claude's own timeout")
            .expect("the channel stays open");
        if let AppEvent::ActionResult { title, result } = ev {
            if title == chunk
                && result
                    .as_deref()
                    .is_ok_and(|m| m.contains("timed out after 5 seconds"))
            {
                break;
            }
            assert!(!title.starts_with("ai_done:"), "{title}: {result:?}");
        }
    }
}

#[tokio::test]
async fn the_title_names_the_agent_and_its_model() {
    use srelens_agent::adapter::AgentKind;
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::Assistant;
    app.ai_settings.agent = AgentKind::Codex;
    app.ai_settings
        .set_agent_model(AgentKind::Codex, Some("gpt-5.6-sol".to_string()));

    let text = common::render_app(&mut app, 200, 30);
    assert!(text.contains("[Codex · gpt-5.6-sol]"), "{text}");

    app.ai_settings.set_agent_model(AgentKind::Codex, None);
    let text = common::render_app(&mut app, 200, 30);
    assert!(text.contains("[Codex · Default]"), "{text}");
}

#[tokio::test]
async fn settings_view_lets_colon_open_the_prompt_unless_a_field_is_being_edited() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.switch_view_to_kind(ResourceKind::Settings).await;
    press(&mut app, ch(':')).await;
    assert_eq!(app.input_mode, InputMode::Command);
    press(&mut app, key(KeyCode::Esc)).await;

    if let ActiveView::Settings(s) = &mut app.active_view {
        s.is_editing = true;
    }
    press(&mut app, ch(':')).await;
    assert_eq!(
        app.input_mode,
        InputMode::Normal,
        "while editing, ':' is text"
    );
}

// ---------------------------------------------------------------------------
// Settings: the model picker
// ---------------------------------------------------------------------------

/// Open the Settings view on Anthropic's Model field. Callers hold the
/// settings guard with `ANTHROPIC_API_KEY` removed, so opening the picker
/// never reaches the network.
async fn open_settings_on_the_model_field(app: &mut App) {
    app.switch_view_to_kind(ResourceKind::Settings).await;
    let ActiveView::Settings(s) = &mut app.active_view else {
        panic!("expected the settings view")
    };
    s.selected_provider_idx = 0;
    s.selected_field = srectl::views::SettingField::Model;
}

fn settings_view(app: &App) -> &srectl::views::SettingsViewState {
    match &app.active_view {
        ActiveView::Settings(s) => s,
        _ => panic!("expected the settings view"),
    }
}

fn picker(app: &App) -> &srectl::views::settings_view::ModelPicker {
    settings_view(app)
        .picker
        .as_ref()
        .expect("the model picker is open")
}

fn model(id: &str, label: &str) -> srelens_agent::adapter::ModelChoice {
    srelens_agent::adapter::ModelChoice {
        id: id.into(),
        label: label.into(),
    }
}

#[tokio::test]
async fn a_failed_list_still_lets_you_type_a_model() {
    use srectl::views::settings_view::PickerLoad;
    let mut settings = common::env::isolate_settings();
    settings.remove_env("ANTHROPIC_API_KEY");
    let (mut app, _rx) = common::app().await;
    open_settings_on_the_model_field(&mut app).await;

    press(&mut app, ch('e')).await;
    assert_eq!(picker(&app).load, PickerLoad::Loading);
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("Loading models…"), "{screen}");

    let list_key = picker(&app).key.clone();
    app.handle_models_loaded(&list_key, Err("offline".into()));
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("offline"), "{screen}");

    // The `:` is part of the id, not the command prompt.
    type_str(&mut app, "my-proxy:claude").await;
    assert_eq!(app.input_mode, InputMode::Normal);
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(settings_view(&app).picker.is_none());
    assert_eq!(
        app.ai_settings.get_model(srectl::AiProvider::Anthropic),
        "my-proxy:claude"
    );
}

#[tokio::test]
async fn a_paste_into_the_picker_filters_by_the_pasted_id() {
    let mut settings = common::env::isolate_settings();
    settings.remove_env("ANTHROPIC_API_KEY");
    let (mut app, _rx) = common::app().await;
    open_settings_on_the_model_field(&mut app).await;
    press(&mut app, ch('e')).await;
    let list_key = picker(&app).key.clone();
    app.handle_models_loaded(
        &list_key,
        Ok(vec![model("claude-a", "Claude A"), model("my-model", "")]),
    );
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(picker(&app).selected, 1);

    app.handle_paste("my-model\r\n".to_string());

    assert_eq!(picker(&app).query, "my-model");
    assert_eq!(
        picker(&app).selected,
        0,
        "the highlight goes back to the top"
    );
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.ai_settings.get_model(srectl::AiProvider::Anthropic),
        "my-model"
    );
}

#[tokio::test]
async fn a_listed_model_picked_in_settings_is_what_the_agent_uses() {
    let mut settings = common::env::isolate_settings();
    settings.remove_env("ANTHROPIC_API_KEY");
    let (mut app, _rx) = common::app().await;
    open_settings_on_the_model_field(&mut app).await;

    press(&mut app, key(KeyCode::Enter)).await;
    let list_key = picker(&app).key.clone();
    app.handle_models_loaded(
        &list_key,
        Ok(vec![
            model("claude-a", "Claude A"),
            model("claude-b", "Claude B"),
        ]),
    );
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("Claude B"), "{screen}");

    press(&mut app, key(KeyCode::Down)).await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.ai_settings.get_model(srectl::AiProvider::Anthropic),
        "claude-b"
    );
    let saved = std::fs::read_to_string(srectl::AiSettings::config_path()).expect("saved");
    let saved = srectl::AiSettings::from_json(&saved).unwrap();
    assert_eq!(saved.get_model(srectl::AiProvider::Anthropic), "claude-b");
}

#[tokio::test]
async fn an_open_picker_reuses_the_list_it_already_has() {
    use srectl::views::settings_view::PickerLoad;
    let mut settings = common::env::isolate_settings();
    settings.remove_env("ANTHROPIC_API_KEY");
    let (mut app, _rx) = common::app().await;
    open_settings_on_the_model_field(&mut app).await;

    press(&mut app, ch('e')).await;
    let list_key = picker(&app).key.clone();
    app.handle_models_loaded(&list_key, Ok(vec![model("claude-a", "Claude A")]));
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(settings_view(&app).picker.is_none());
    assert_eq!(
        app.ai_settings.get_model(srectl::AiProvider::Anthropic),
        srectl::AiSettings::default().get_model(srectl::AiProvider::Anthropic),
        "Esc picks nothing"
    );

    press(&mut app, ch('e')).await;
    assert_eq!(picker(&app).load, PickerLoad::Ready);
    assert_eq!(picker(&app).items, [model("claude-a", "Claude A")]);
}

#[tokio::test]
async fn a_list_outlives_leaving_settings() {
    use srectl::views::settings_view::PickerLoad;
    let mut settings = common::env::isolate_settings();
    settings.remove_env("ANTHROPIC_API_KEY");
    let (mut app, _rx) = common::app().await;
    open_settings_on_the_model_field(&mut app).await;
    press(&mut app, ch('e')).await;
    let list_key = picker(&app).key.clone();
    app.handle_models_loaded(&list_key, Ok(vec![model("claude-a", "Claude A")]));
    press(&mut app, key(KeyCode::Esc)).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(!matches!(app.active_view, ActiveView::Settings(_)));

    open_settings_on_the_model_field(&mut app).await;
    press(&mut app, ch('e')).await;
    assert_eq!(picker(&app).load, PickerLoad::Ready);
    assert_eq!(picker(&app).items, [model("claude-a", "Claude A")]);
}

#[tokio::test]
async fn a_failed_list_is_fetched_again_next_time() {
    use srectl::views::settings_view::PickerLoad;
    let mut settings = common::env::isolate_settings();
    settings.remove_env("ANTHROPIC_API_KEY");
    let (mut app, _rx) = common::app().await;
    open_settings_on_the_model_field(&mut app).await;
    press(&mut app, ch('e')).await;
    let list_key = picker(&app).key.clone();
    app.handle_models_loaded(&list_key, Err("offline".into()));
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('e')).await;
    assert_eq!(
        picker(&app).load,
        PickerLoad::Loading,
        "a failure is not kept"
    );
    app.handle_models_loaded(&list_key, Ok(vec![model("claude-a", "Claude A")]));
    press(&mut app, key(KeyCode::Esc)).await;
    press(&mut app, ch('e')).await;
    assert_eq!(picker(&app).load, PickerLoad::Ready, "a list is kept");
}

#[tokio::test]
async fn reopening_while_a_list_loads_does_not_fetch_it_twice() {
    use srectl::views::settings_view::PickerLoad;
    let mut settings = common::env::isolate_settings();
    settings.remove_env("ANTHROPIC_API_KEY");
    let (mut app, mut rx) = common::app().await;
    open_settings_on_the_model_field(&mut app).await;

    press(&mut app, ch('e')).await;
    press(&mut app, key(KeyCode::Esc)).await;
    press(&mut app, ch('e')).await;
    assert_eq!(picker(&app).load, PickerLoad::Loading);

    // With no key a fetch ends at once; count the fetches that reported.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    let mut fetches = 0;
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, rx.recv()).await {
        if matches!(event, AppEvent::ModelsLoaded { .. }) {
            fetches += 1;
        }
    }
    assert_eq!(fetches, 1);
}

#[tokio::test]
async fn a_provider_without_a_key_says_so_without_calling_out() {
    let mut settings = common::env::isolate_settings();
    settings.remove_env("ANTHROPIC_API_KEY");
    let err = srectl::model_list::provider_models(
        &srectl::AiSettings::default(),
        srectl::AiProvider::Anthropic,
    )
    .await
    .unwrap_err();
    // Any HTTP attempt would end in a network or API error instead.
    assert_eq!(err, "Add an API key for Anthropic (Claude) first");
}

#[tokio::test]
async fn a_provider_list_is_kept_per_base_url_and_key() {
    use srectl::model_list::provider_cache_key;
    use srectl::AiProvider::OpenAi;
    let mut settings = common::env::isolate_settings();
    settings.remove_env("OPENAI_API_KEY");
    let mut s = srectl::AiSettings::default();
    let no_key = provider_cache_key(&s, OpenAi);

    s.api_keys.insert("openai".into(), "sk-test-one".into());
    let with_key = provider_cache_key(&s, OpenAi);
    assert_ne!(no_key, with_key);
    assert!(!with_key.contains("sk-test"), "never the key itself");
    s.api_keys.insert("openai".into(), "sk-test-two".into());
    assert_ne!(
        provider_cache_key(&s, OpenAi),
        with_key,
        "another account may list other models"
    );
    s.api_keys.insert("openai".into(), "sk-test-one".into());
    assert_eq!(provider_cache_key(&s, OpenAi), with_key);

    s.base_urls
        .insert("openai".into(), "https://proxy.example/v1".into());
    assert_ne!(provider_cache_key(&s, OpenAi), with_key);
}

#[tokio::test]
async fn cursors_list_is_kept_per_cursor_key() {
    use srectl::model_list::agent_cache_key;
    use srelens_agent::adapter::AgentKind::{Codex, Cursor};
    let mut settings = common::env::isolate_settings();
    settings.remove_env("CURSOR_API_KEY");
    let mut s = srectl::AiSettings::default();
    let no_key = agent_cache_key(&s, Cursor);
    let codex = agent_cache_key(&s, Codex);

    s.api_keys.insert("cursor".into(), "cur-test-one".into());
    let one = agent_cache_key(&s, Cursor);
    assert_ne!(no_key, one);
    assert!(!one.contains("cur-test"), "never the key itself");
    s.api_keys.insert("cursor".into(), "cur-test-two".into());
    assert_ne!(agent_cache_key(&s, Cursor), one);
    assert_eq!(agent_cache_key(&s, Codex), codex, "not Cursor's key");
}

// ---------------------------------------------------------------------------
// Table keys that open modals
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ctrl_d_asks_to_confirm_deletion_and_n_cancels_while_y_runs_it() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    press(&mut app, ctrl('d')).await;
    assert!(app.modal.is_none(), "nothing selected, nothing to delete");

    set_table(&mut app, ResourceKind::Pods, pods(&["pod-a"]));
    press(&mut app, ctrl('d')).await;
    match &app.modal {
        Some(Modal::Confirm {
            title,
            action_name,
            is_destructive,
            ..
        }) => {
            assert_eq!(title, "Delete Pod [pod-a]");
            assert_eq!(action_name, "delete:Pod:default:pod-a");
            assert!(is_destructive);
        }
        other => panic!("expected a confirm dialog, got {:?}", other),
    }
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("Delete Pod [pod-a]"), "screen: {}", screen);
    press(&mut app, ch('x')).await;
    assert!(app.modal.is_some(), "unrelated keys keep the dialog");
    press(&mut app, ch('n')).await;
    assert!(app.modal.is_none());
    assert!(app.toast.is_none());

    press(&mut app, ctrl('d')).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());

    press(&mut app, ctrl('d')).await;
    press(&mut app, ch('y')).await;
    assert!(app.modal.is_none());
    assert!(
        toast(&app).starts_with("Connection error"),
        "toast: {}",
        toast(&app)
    );

    app.active_namespace.clear();
    set_table(
        &mut app,
        ResourceKind::Nodes,
        vec![json!({ "name": "node-1" })],
    );
    press(&mut app, ctrl('d')).await;
    match &app.modal {
        Some(Modal::Confirm { action_name, .. }) => {
            assert_eq!(action_name, "delete:Node:default:node-1")
        }
        other => panic!("expected a confirm dialog, got {:?}", other),
    }
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(toast(&app).starts_with("Connection error"));
}

#[tokio::test]
async fn r_on_a_workload_asks_to_confirm_a_rollout_restart() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(
        &mut app,
        ResourceKind::Deployments,
        vec![json!({ "name": "web", "namespace": "shop" })],
    );
    press(&mut app, ch('r')).await;
    match &app.modal {
        Some(Modal::Confirm {
            title,
            action_name,
            is_destructive,
            ..
        }) => {
            assert_eq!(title, "Restart Workload [web]");
            assert_eq!(action_name, "restart:Deployment:shop:web");
            assert!(!is_destructive);
        }
        other => panic!("expected a confirm dialog, got {:?}", other),
    }
    press(&mut app, ch('Y')).await;
    assert!(
        toast(&app).starts_with("Connection error"),
        "toast: {}",
        toast(&app)
    );

    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![json!({ "name": "web-1", "namespace": "shop", "kind": "Pod" })],
    );
    press(&mut app, ch('r')).await;
    assert!(app.modal.is_none());
    assert!(
        toast(&app).starts_with("Rollout restart is only available"),
        "toast: {}",
        toast(&app)
    );

    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![json!({ "name": "agent", "namespace": "shop", "kind": "DaemonSet" })],
    );
    press(&mut app, ch('r')).await;
    match &app.modal {
        Some(Modal::Confirm { action_name, .. }) => {
            assert_eq!(action_name, "restart:DaemonSet:shop:agent")
        }
        other => panic!("expected a confirm dialog, got {:?}", other),
    }
}

#[tokio::test]
async fn r_on_an_empty_or_unreachable_table_retries_the_connection() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.cluster_unreachable = true;
    app.connection_attempt_start = ago(30);
    table_mut(&mut app).is_loading = false;
    press(&mut app, ch('r')).await;
    assert!(app.modal.is_none());
    assert!(!app.cluster_unreachable);
    assert!(table(&app).is_loading);
    assert!(app.connection_attempt_start.elapsed() < Duration::from_secs(5));
    assert_eq!(toast(&app), "Retrying cluster connection...");
}

#[tokio::test]
async fn ctrl_s_opens_the_scale_dialog_which_digits_backspace_and_enter_drive() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(
        &mut app,
        ResourceKind::Deployments,
        vec![json!({ "name": "web", "namespace": "default" })],
    );
    let input = |app: &App| match &app.modal {
        Some(Modal::Scale {
            input,
            workload_name,
            ..
        }) => {
            assert_eq!(workload_name, "web");
            input.clone()
        }
        other => panic!("expected the scale dialog, got {:?}", other),
    };
    press(&mut app, ctrl('s')).await;
    assert_eq!(input(&app), "1");
    press(&mut app, ch('5')).await;
    assert_eq!(input(&app), "15");
    press(&mut app, ch('x')).await;
    assert_eq!(input(&app), "15", "letters are not replicas");
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("15"), "screen: {}", screen);
    press(&mut app, key(KeyCode::Backspace)).await;
    press(&mut app, key(KeyCode::Backspace)).await;
    assert_eq!(input(&app), "");
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.modal.is_none());
    assert!(app.toast.is_none(), "an empty count is silently dropped");

    press(&mut app, ctrl('s')).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());

    press(&mut app, ctrl('s')).await;
    press(&mut app, ch('3')).await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(
        toast(&app).starts_with("Connection error"),
        "toast: {}",
        toast(&app)
    );

    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![json!({ "name": "web-1", "namespace": "default", "kind": "Pod" })],
    );
    press(&mut app, ctrl('s')).await;
    assert!(app.modal.is_none());
    assert!(
        toast(&app).starts_with("Scale is only available"),
        "toast: {}",
        toast(&app)
    );
}

#[tokio::test]
async fn f_opens_port_forward_with_the_detected_port_and_enter_starts_it() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(
        &mut app,
        ResourceKind::Services,
        vec![
            json!({ "name": "web-svc", "namespace": "shop", "spec": { "ports": [{ "port": 443 }] } }),
        ],
    );
    let input = |app: &App| match &app.modal {
        Some(Modal::PortForward {
            local_port_input,
            container_port,
            ..
        }) => (*container_port, local_port_input.clone()),
        other => panic!("expected the port-forward dialog, got {:?}", other),
    };
    let target = |app: &App| match &app.modal {
        Some(Modal::PortForward {
            pod_name,
            namespace,
            ..
        }) => (pod_name.clone(), namespace.clone()),
        other => panic!("expected the port-forward dialog, got {:?}", other),
    };
    press(&mut app, ch('F')).await;
    assert_eq!(target(&app), ("web-svc".to_string(), "shop".to_string()));
    assert_eq!(input(&app), (443, "443".to_string()));
    press(&mut app, ch('1')).await;
    press(&mut app, ch('a')).await;
    assert_eq!(input(&app).1, "4431");
    press(&mut app, key(KeyCode::Backspace)).await;
    assert_eq!(input(&app).1, "443");
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("443"), "screen: {}", screen);
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.modal.is_none());
    assert!(
        toast(&app) == "Port forward started on 127.0.0.1:443 -> web-svc:443"
            || toast(&app).starts_with("Failed to port forward: Permission denied"),
        "toast: {}",
        toast(&app)
    );

    press(&mut app, ch('f')).await;
    press(&mut app, key(KeyCode::Backspace)).await;
    press(&mut app, key(KeyCode::Backspace)).await;
    press(&mut app, key(KeyCode::Backspace)).await;
    app.toast = None;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.toast.is_none(), "an unparsable port does nothing");

    press(&mut app, ch('f')).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());

    set_table(&mut app, ResourceKind::Pods, pods(&["plain"]));
    press(&mut app, ch('f')).await;
    assert_eq!(input(&app).0, 8080, "no declared port falls back to 8080");
    press(&mut app, key(KeyCode::Esc)).await;

    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![json!({ "name": "web", "namespace": "default", "kind": "Deployment" })],
    );
    press(&mut app, ch('f')).await;
    assert!(app.modal.is_none());
    assert!(
        toast(&app).starts_with("Port forward is only available for Pods"),
        "toast: {}",
        toast(&app)
    );
}

#[tokio::test]
async fn container_picker_cycles_and_enter_opens_logs_or_a_shell() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let multi = vec![json!({
        "name": "multi",
        "namespace": "default",
        "spec": { "containers": [{ "name": "app" }, { "name": "sidecar" }], "initContainers": [{ "name": "init" }] }
    })];
    // `get_pod_containers` looks the pod up under a "Pods" cache key; the
    // informer cache the table is re-primed from uses the watch kind "pods".
    app.resource_cache.insert(
        ("test-cluster".into(), "default".into(), "Pods".into()),
        multi.clone(),
    );
    seed_table(&mut app, ResourceKind::Pods, multi);

    let picker = |app: &App| match &app.modal {
        Some(Modal::ContainerPicker {
            containers,
            selected_idx,
            action,
            ..
        }) => {
            assert_eq!(containers, &["app", "sidecar", "init"]);
            (*selected_idx, *action)
        }
        other => panic!("expected the container picker, got {:?}", other),
    };
    press(&mut app, ch('l')).await;
    assert_eq!(picker(&app), (0, ContainerAction::Logs));
    press(&mut app, ch('j')).await;
    assert_eq!(picker(&app).0, 1);
    press(&mut app, key(KeyCode::Down)).await;
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(picker(&app).0, 0, "down wraps");
    press(&mut app, ch('k')).await;
    assert_eq!(picker(&app).0, 2, "up wraps");
    press(&mut app, key(KeyCode::Up)).await;
    assert_eq!(picker(&app).0, 1);
    press(&mut app, ch('z')).await;
    assert_eq!(picker(&app).0, 1);
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("sidecar"), "screen: {}", screen);
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.modal.is_none());
    match &app.active_view {
        ActiveView::Logs(l) => {
            assert_eq!(l.pod_name, "multi");
            assert_eq!(l.container.as_deref(), Some("sidecar"));
            assert_eq!(l.namespace, "default");
        }
        _ => panic!("expected the logs view"),
    }
    assert!(app
        .active_log_channel
        .as_deref()
        .unwrap()
        .starts_with("logs:multi:"));
    assert_eq!(app.nav_stack.len(), 1);
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::Table(_)));
    assert!(app.active_log_channel.is_none());

    press(&mut app, ch('s')).await;
    assert_eq!(picker(&app), (0, ContainerAction::Shell));
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());
    press(&mut app, ch('s')).await;
    press(&mut app, key(KeyCode::Enter)).await;
    match &app.requires_terminal_suspend {
        Some(SuspendAction::PodShell { pod, container, .. }) => {
            assert_eq!(pod, "multi");
            assert_eq!(container.as_deref(), Some("app"));
        }
        _ => panic!("expected a pending pod shell"),
    }
}

#[tokio::test]
async fn l_and_s_on_a_single_container_pod_go_straight_to_logs_and_shell() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    seed_table(&mut app, ResourceKind::Pods, pods(&["pod-a"]));
    press(&mut app, ch('l')).await;
    assert!(app.modal.is_none());
    match &app.active_view {
        ActiveView::Logs(l) => {
            assert_eq!(l.pod_name, "pod-a");
            assert!(l.container.is_none());
            assert!(
                l.lines[0].contains("Streaming logs for pod default/pod-a"),
                "line: {}",
                l.lines[0]
            );
        }
        _ => panic!("expected the logs view"),
    }
    let channel = app.active_log_channel.clone().expect("log channel");
    app.handle_stream_event(
        channel,
        json!({ "seq": 1, "lines": [{ "source": "", "line": "hello from the pod" }, { "source": "", "line": "and again" }] }),
    );
    let screen = common::render_app(&mut app, 120, 30);
    assert!(screen.contains("hello from the pod"), "screen: {}", screen);
    assert!(screen.contains("and again"), "screen: {}", screen);
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('s')).await;
    match &app.requires_terminal_suspend {
        Some(SuspendAction::PodShell { pod, container, .. }) => {
            assert_eq!(pod, "pod-a");
            assert!(container.is_none());
        }
        _ => panic!("expected a pending pod shell"),
    }
    app.requires_terminal_suspend = None;

    press(&mut app, key(KeyCode::Enter)).await;
    assert!(
        matches!(app.active_view, ActiveView::Logs(_)),
        "enter on a pod opens its logs"
    );
    press(&mut app, key(KeyCode::Esc)).await;

    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![json!({ "name": "web", "namespace": "default", "kind": "Deployment" })],
    );
    press(&mut app, ch('l')).await;
    assert!(matches!(app.active_view, ActiveView::Table(_)));
    assert!(
        toast(&app).starts_with("Logs only available for Pods")
            || toast(&app).starts_with("No running pods found"),
        "toast: {}",
        toast(&app)
    );
    press(&mut app, ch('s')).await;
    assert!(app.requires_terminal_suspend.is_none());
    assert!(
        toast(&app).starts_with("Shell only available for Pods"),
        "toast: {}",
        toast(&app)
    );

    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![json!({ "name": "web-1", "namespace": "default", "kind": "Pod" })],
    );
    press(&mut app, ch('l')).await;
    assert!(matches!(app.active_view, ActiveView::Logs(_)));
}

#[tokio::test]
async fn action_palette_opens_with_x_filters_navigates_and_runs_the_chosen_action() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    seed_table(&mut app, ResourceKind::Pods, pods(&["pod-a"]));
    let palette = |app: &App| match &app.modal {
        Some(Modal::ActionPalette {
            actions,
            selected_idx,
            filter,
            resource_kind,
            ..
        }) => {
            assert_eq!(resource_kind, "Pod");
            (actions.len(), *selected_idx, filter.clone())
        }
        other => panic!("expected the action palette, got {:?}", other),
    };

    press(&mut app, ch('x')).await;
    let (count, _, _) = palette(&app);
    assert_eq!(count, 12);
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(palette(&app).1, 1);
    press(&mut app, key(KeyCode::Up)).await;
    assert_eq!(palette(&app).1, 0);
    press(&mut app, key(KeyCode::Up)).await;
    assert_eq!(palette(&app).1, count - 1, "up wraps");
    press(&mut app, ctrl('j')).await;
    assert_eq!(palette(&app).1, 0, "down wraps");
    press(&mut app, ctrl('k')).await;
    assert_eq!(palette(&app).1, count - 1);
    press(&mut app, key(KeyCode::Null)).await;
    assert_eq!(palette(&app).1, count - 1);
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("pod-a"), "screen: {}", screen);

    type_str(&mut app, "shells").await;
    assert_eq!(palette(&app).1, 0, "typing resets the selection");
    press(&mut app, key(KeyCode::Backspace)).await;
    assert_eq!(palette(&app).2, "shell");
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.modal.is_none());
    assert!(matches!(
        app.requires_terminal_suspend,
        Some(SuspendAction::PodShell { .. })
    ));
    app.requires_terminal_suspend = None;

    press(&mut app, ch('x')).await;
    type_str(&mut app, "port").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(
        app.modal,
        Some(Modal::PortForward {
            container_port: 8080,
            ..
        })
    ));
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('x')).await;
    type_str(&mut app, "del").await;
    press(&mut app, key(KeyCode::Enter)).await;
    match &app.modal {
        Some(Modal::Confirm {
            action_name,
            is_destructive,
            ..
        }) => {
            assert_eq!(action_name, "delete:Pod:default:pod-a");
            assert!(is_destructive);
        }
        other => panic!("expected a confirm dialog, got {:?}", other),
    }
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('x')).await;
    type_str(&mut app, "no such action").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.modal.is_none(), "enter on an empty list just closes");

    press(&mut app, ch('x')).await;
    type_str(&mut app, "/crashloop").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.active_view, ActiveView::Assistant));
    assert_eq!(app.assistant_state.input, "/crashloop pod-a");
    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(
        table(&app).kind,
        ResourceKind::Pods,
        "esc pops back to the table it was opened from"
    );
    assert_eq!(
        table(&app).raw_items.len(),
        1,
        "the informer cache re-primes the restored table"
    );

    press(&mut app, ch('x')).await;
    // "logs" alone would hit the CrashLoop playbook, whose description
    // mentions container logs and which sorts first.
    type_str(&mut app, "view live logs").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.active_view, ActiveView::Logs(_)));
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('x')).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn action_palette_offers_kind_specific_actions_for_workloads_and_nodes() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    seed_table(
        &mut app,
        ResourceKind::Deployments,
        vec![json!({ "name": "web", "namespace": "default" })],
    );
    press(&mut app, ch('x')).await;
    type_str(&mut app, "scale").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.modal, Some(Modal::Scale { .. })));
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('x')).await;
    type_str(&mut app, "restart").await;
    press(&mut app, key(KeyCode::Enter)).await;
    match &app.modal {
        Some(Modal::Confirm { action_name, .. }) => {
            assert_eq!(action_name, "restart:Deployment:default:web")
        }
        other => panic!("expected a confirm dialog, got {:?}", other),
    }
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('x')).await;
    type_str(&mut app, "/rollout").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.active_view, ActiveView::Assistant));
    assert_eq!(app.assistant_state.input, "/rollout web");
    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(table(&app).kind, ResourceKind::Deployments);

    press(&mut app, ch('x')).await;
    // Plain "pods" would hit the relationship tree, whose description maps
    // "Workload -> ReplicaSets -> Pods -> Services" and which sorts first.
    type_str(&mut app, "view pods").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert_eq!(app.filter_buffer, "web");
    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(
        app.filter_buffer, "",
        "esc clears the filter the jump left behind"
    );

    seed_table(
        &mut app,
        ResourceKind::Nodes,
        vec![json!({ "name": "node-1" })],
    );
    press(&mut app, ch('x')).await;
    type_str(&mut app, "inspect").await;
    press(&mut app, key(KeyCode::Enter)).await;
    match &app.active_view {
        ActiveView::NodeInspector(ni) => assert_eq!(ni.node_name, "node-1"),
        _ => panic!("expected the node inspector"),
    }
    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(table(&app).kind, ResourceKind::Nodes);

    press(&mut app, ch('x')).await;
    type_str(&mut app, "tree").await;
    press(&mut app, key(KeyCode::Enter)).await;
    match &app.active_view {
        ActiveView::Tree(t) => assert_eq!(
            (t.root_kind.as_str(), t.root_name.as_str()),
            ("Node", "node-1")
        ),
        _ => panic!("expected the tree view"),
    }
    press(&mut app, key(KeyCode::Esc)).await;

    set_table(
        &mut app,
        ResourceKind::ConfigMaps,
        vec![json!({ "name": "cfg", "namespace": "default" })],
    );
    press(&mut app, ch('x')).await;
    type_str(&mut app, "ask ai").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.active_view, ActiveView::Assistant));
    assert!(
        app.assistant_state.input.contains("ConfigMap 'cfg'"),
        "input: {}",
        app.assistant_state.input
    );
}

#[tokio::test]
async fn m_opens_the_metrics_timeline_and_keys_change_its_range() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(&mut app, ResourceKind::Pods, pods(&["pod-a"]));
    let panel = |app: &App| match &app.modal {
        Some(Modal::MetricsTimeline(p)) => (p.target_kind.clone(), p.namespace.clone(), p.range),
        other => panic!("expected the metrics timeline, got {:?}", other),
    };
    press(&mut app, ch('m')).await;
    assert_eq!(
        panel(&app),
        (
            "Pod".to_string(),
            Some("default".to_string()),
            MetricsTimeRange::FiveMin
        )
    );
    press(&mut app, key(KeyCode::Tab)).await;
    assert_eq!(panel(&app).2, MetricsTimeRange::TenMin);
    press(&mut app, ch('3')).await;
    assert_eq!(panel(&app).2, MetricsTimeRange::ThirtyMin);
    press(&mut app, ch('4')).await;
    assert_eq!(panel(&app).2, MetricsTimeRange::OneHour);
    press(&mut app, ch('1')).await;
    assert_eq!(panel(&app).2, MetricsTimeRange::FiveMin);
    press(&mut app, ch('2')).await;
    assert_eq!(panel(&app).2, MetricsTimeRange::TenMin);
    press(&mut app, ch('r')).await;
    assert_eq!(toast(&app), "Refreshing metrics...");
    press(&mut app, ch('z')).await;
    assert!(app.modal.is_some());
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("pod-a"), "screen: {}", screen);
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());

    set_table(
        &mut app,
        ResourceKind::Nodes,
        vec![json!({ "name": "node-1" })],
    );
    press(&mut app, ch('m')).await;
    assert_eq!(panel(&app).0, "Node");
    assert!(panel(&app).1.is_none());
    press(&mut app, ch('r')).await;
    assert_eq!(toast(&app), "Refreshing metrics...");
    press(&mut app, key(KeyCode::Esc)).await;

    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![json!({ "name": "web", "namespace": "default", "kind": "Deployment" })],
    );
    press(&mut app, ch('m')).await;
    assert!(app.modal.is_none());
    assert!(
        toast(&app).starts_with("Metrics timeline is only available for Pods"),
        "toast: {}",
        toast(&app)
    );

    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![json!({ "name": "web-1", "namespace": "default", "kind": "Pod" })],
    );
    press(&mut app, ch('m')).await;
    assert_eq!(panel(&app).0, "Pod");
}

fn events() -> Vec<Value> {
    vec![
        json!({ "name": "e1", "namespace": "default", "reason": "BackOff", "type": "Warning", "object": "Pod/web-1", "message": "restarting", "age": "1m" }),
        json!({ "name": "e2", "namespace": "default", "reason": "BackOff", "type": "Warning", "object": "Pod/web-2", "message": "restarting", "age": "2m" }),
        json!({ "name": "e3", "namespace": "default", "reason": "Pulled", "type": "Normal", "object": "Pod/web-1", "message": "pulled", "age": "3m" }),
    ]
}

#[tokio::test]
async fn shift_r_on_a_narrow_events_table_opens_the_reason_rail_modal() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(&mut app, ResourceKind::Events, events());
    let rail = |app: &App| match &app.modal {
        Some(Modal::ReasonRail {
            tallies,
            selected_idx,
            ..
        }) => (tallies.len(), *selected_idx),
        other => panic!("expected the reason rail, got {:?}", other),
    };
    press(&mut app, ch('R')).await;
    assert_eq!(rail(&app), (2, 0));
    press(&mut app, ch('j')).await;
    assert_eq!(rail(&app).1, 1);
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(rail(&app).1, 1, "no wrap past the end");
    press(&mut app, ch('z')).await;
    assert_eq!(rail(&app).1, 1);
    press(&mut app, ch('k')).await;
    assert_eq!(rail(&app).1, 0);
    press(&mut app, key(KeyCode::Up)).await;
    assert_eq!(rail(&app).1, 0);
    let screen = common::render_app(&mut app, 100, 40);
    assert!(screen.contains("BackOff"), "screen: {}", screen);
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.modal.is_none());
    assert_eq!(table(&app).active_reason_filter.as_deref(), Some("BackOff"));
    assert_eq!(table(&app).filtered_indices.len(), 2);
    assert_eq!(toast(&app), "Filtered events by reason: BackOff");

    press(&mut app, ch('R')).await;
    press(&mut app, ch('c')).await;
    assert!(table(&app).active_reason_filter.is_none());
    assert_eq!(table(&app).filtered_indices.len(), 3);
    assert_eq!(toast(&app), "Cleared event reason filter");

    press(&mut app, ch('R')).await;
    press(&mut app, key(KeyCode::Enter)).await;
    press(&mut app, ch('R')).await;
    press(&mut app, key(KeyCode::Backspace)).await;
    assert!(table(&app).active_reason_filter.is_none());

    press(&mut app, ch('R')).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn shift_r_on_a_wide_events_table_focuses_the_rail_whose_keys_pick_a_reason() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(&mut app, ResourceKind::Events, events());
    table_mut(&mut app).last_area_width.set(120);
    press(&mut app, ch('R')).await;
    assert!(table(&app).reason_rail_focused);
    assert!(app.modal.is_none());
    press(&mut app, ch('j')).await;
    assert_eq!(table(&app).selected_reason_idx, 1);
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(table(&app).selected_reason_idx, 1);
    press(&mut app, ch('k')).await;
    assert_eq!(table(&app).selected_reason_idx, 0);
    press(&mut app, key(KeyCode::Up)).await;
    assert_eq!(table(&app).selected_reason_idx, 0);
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(!table(&app).reason_rail_focused);
    assert_eq!(table(&app).active_reason_filter.as_deref(), Some("BackOff"));
    assert_eq!(toast(&app), "Filtered events by reason: BackOff");

    press(&mut app, ch('R')).await;
    press(&mut app, ch('c')).await;
    assert!(!table(&app).reason_rail_focused);
    assert!(table(&app).active_reason_filter.is_none());
    assert_eq!(toast(&app), "Cleared event reason filter");

    press(&mut app, ch('R')).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(
        table(&app).reason_rail_focused,
        "Esc never reaches the rail: the global back/clear handler claims it first, \
         so the rail's own Esc arm (app.rs:2145) is dead"
    );
    press(&mut app, ch('R')).await;
    assert!(!table(&app).reason_rail_focused, "'R' does leave the rail");

    press(&mut app, ch('R')).await;
    press(&mut app, ch('w')).await;
    assert!(
        table(&app).reason_rail_focused,
        "unhandled keys fall through without leaving the rail"
    );
    assert!(
        toast(&app).starts_with("Warning Triage"),
        "toast: {}",
        toast(&app)
    );
    press(&mut app, ch('R')).await;

    set_table(&mut app, ResourceKind::Events, vec![]);
    table_mut(&mut app).last_area_width.set(120);
    press(&mut app, ch('R')).await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(
        !table(&app).reason_rail_focused,
        "enter with no reasons just unfocuses"
    );
    assert!(table(&app).active_reason_filter.is_none());
}

#[tokio::test]
async fn w_toggles_warning_triage_on_the_events_table() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(&mut app, ResourceKind::Events, events());
    press(&mut app, ch('w')).await;
    assert!(table(&app).warning_triage);
    assert_eq!(table(&app).filtered_indices.len(), 2);
    assert_eq!(toast(&app), "Warning Triage: ON (2 warnings)");
    press(&mut app, ch('w')).await;
    assert!(!table(&app).warning_triage);
    assert_eq!(toast(&app), "Warning Triage: OFF (all 3 events)");

    set_table(&mut app, ResourceKind::Pods, pods(&["p"]));
    press(&mut app, ch('w')).await;
    assert!(
        !table(&app).warning_triage,
        "'w' means nothing outside events"
    );
}

#[tokio::test]
async fn events_table_keys_act_on_the_involved_object() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    seed_table(&mut app, ResourceKind::Events, events());

    press(&mut app, ch('c')).await;
    assert_eq!(toast(&app), "✓ Copied event message to clipboard");
    press(&mut app, ctrl('y')).await;
    assert!(
        toast(&app).starts_with("✓ Copied deep link: "),
        "toast: {}",
        toast(&app)
    );
    assert!(toast(&app).contains("web-1"));

    press(&mut app, ch('l')).await;
    match &app.active_view {
        ActiveView::Logs(l) => assert_eq!(l.pod_name, "web-1"),
        _ => panic!("expected the logs view"),
    }
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('x')).await;
    match &app.modal {
        Some(Modal::ActionPalette {
            resource_kind,
            resource_name,
            ..
        }) => {
            assert_eq!(
                (resource_kind.as_str(), resource_name.as_str()),
                ("Pod", "web-1")
            );
        }
        other => panic!("expected the action palette, got {:?}", other),
    }
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('t')).await;
    match &app.active_view {
        ActiveView::Tree(t) => assert_eq!(
            (t.root_kind.as_str(), t.root_name.as_str()),
            ("Pod", "web-1")
        ),
        _ => panic!("expected the tree view"),
    }
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert_eq!(app.filter_buffer, "web-1");
    assert_eq!(toast(&app), "Jumped to Pod 'web-1'");
    press(&mut app, key(KeyCode::Esc)).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(table(&app).kind, ResourceKind::Events);

    seed_table(
        &mut app,
        ResourceKind::Events,
        vec![
            json!({ "name": "e", "namespace": "default", "reason": "ScalingReplicaSet", "type": "Normal", "involvedObject": { "kind": "Deployment", "name": "api" } }),
            json!({ "name": "e2", "namespace": "default", "reason": "Odd", "type": "Normal", "message": "no object" }),
        ],
    );
    press(&mut app, ch('l')).await;
    assert!(matches!(app.active_view, ActiveView::Table(_)));
    assert_eq!(
        toast(&app),
        "Logs only available for Pods (event target is Deployment)"
    );
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::Deployments);
    assert_eq!(app.filter_buffer, "api");
    assert_eq!(toast(&app), "Jumped to Deployment 'api'");
    press(&mut app, key(KeyCode::Esc)).await;
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('j')).await;
    app.toast = None;
    for k in [ch('x'), ch('t'), ctrl('y'), key(KeyCode::Enter)] {
        press(&mut app, k).await;
        assert!(app.modal.is_none());
        assert!(matches!(app.active_view, ActiveView::Table(_)));
        assert!(
            app.toast.is_none(),
            "an event without an object has nothing to act on"
        );
    }
}

#[tokio::test]
async fn table_navigation_keys_move_page_and_mark_rows() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(
        &mut app,
        ResourceKind::Pods,
        pods(&["a", "b", "c", "d", "e"]),
    );
    app.set_toast("hello".into(), Style::default());
    press(&mut app, ch('j')).await;
    assert_eq!(table(&app).selected_idx, 1);
    assert!(app.toast.is_none(), "moving dismisses the toast");
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(table(&app).selected_idx, 2);
    press(&mut app, ch('k')).await;
    press(&mut app, key(KeyCode::Up)).await;
    assert_eq!(table(&app).selected_idx, 0);
    press(&mut app, ch('k')).await;
    assert_eq!(table(&app).selected_idx, 0, "no wrap at the top");
    press(&mut app, ch('G')).await;
    assert_eq!(table(&app).selected_idx, 4);
    press(&mut app, ch('g')).await;
    assert_eq!(table(&app).selected_idx, 0);
    press(&mut app, key(KeyCode::End)).await;
    assert_eq!(table(&app).selected_idx, 4);
    press(&mut app, key(KeyCode::Home)).await;
    assert_eq!(table(&app).selected_idx, 0);
    press(&mut app, key(KeyCode::PageDown)).await;
    assert_eq!(table(&app).selected_idx, 4);
    press(&mut app, key(KeyCode::PageUp)).await;
    assert_eq!(table(&app).selected_idx, 0);
    press(&mut app, key(KeyCode::PageDown)).await;
    press(&mut app, ctrl('u')).await;
    assert_eq!(table(&app).selected_idx, 0);

    press(&mut app, ch(' ')).await;
    assert!(table(&app).marked_indices.contains(&0));
    press(&mut app, ch(' ')).await;
    assert!(table(&app).marked_indices.is_empty());
    press(&mut app, key(KeyCode::Null)).await;
    assert_eq!(table(&app).selected_idx, 0);
    let screen = common::render_app(&mut app, 120, 30);
    assert!(screen.contains("e"), "screen: {}", screen);
}

#[tokio::test]
async fn c_copies_the_selection_or_marked_names_and_shift_c_copies_yaml() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    press(&mut app, ch('c')).await;
    assert!(app.toast.is_none(), "nothing to copy on an empty table");
    press(&mut app, ch('C')).await;
    assert!(app.toast.is_none());
    press(&mut app, ctrl('y')).await;
    assert!(app.toast.is_none());

    set_table(
        &mut app,
        ResourceKind::Pods,
        pods(&["pod-a", "pod-b", "pod-c"]),
    );
    press(&mut app, ch('c')).await;
    assert_eq!(toast(&app), "✓ Copied 'pod-a' to clipboard");
    press(&mut app, ch(' ')).await;
    press(&mut app, ch('j')).await;
    press(&mut app, ch(' ')).await;
    press(&mut app, ch('c')).await;
    assert_eq!(toast(&app), "✓ Copied 2 resource names to clipboard");
    press(&mut app, shift(KeyCode::Char('C'))).await;
    assert_eq!(toast(&app), "✓ Copied resource YAML to clipboard");
    press(&mut app, ctrl('y')).await;
    assert!(
        toast(&app).starts_with("✓ Copied deep link: "),
        "toast: {}",
        toast(&app)
    );
    assert!(toast(&app).contains("pod-b"));
    assert!(toast(&app).contains("test-cluster"));
}

#[tokio::test]
async fn enter_drills_into_namespaces_crds_controllers_and_nodes() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(
        &mut app,
        ResourceKind::Namespaces,
        vec![json!({ "name": "team-a" })],
    );
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.active_namespace, "team-a");
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert_eq!(app.nav_stack.len(), 1);

    app.crds = vec![widget_crd()];
    set_table(
        &mut app,
        ResourceKind::CustomResourceDefinitions,
        vec![json!({ "name": "widgets.example.com" })],
    );
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(&table(&app).kind, ResourceKind::CustomResource(c) if c.kind == "Widget"));

    set_table(
        &mut app,
        ResourceKind::CustomResourceDefinitions,
        vec![json!({ "name": "unknown.example.com" })],
    );
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        table(&app).kind,
        ResourceKind::CustomResourceDefinitions,
        "an undiscovered CRD stays put"
    );

    set_table(
        &mut app,
        ResourceKind::StatefulSets,
        vec![json!({ "name": "db", "namespace": "team-a" })],
    );
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert_eq!(app.filter_buffer, "db");

    set_table(
        &mut app,
        ResourceKind::Nodes,
        vec![json!({ "name": "node-1" })],
    );
    app.node_metrics_history.insert(
        "node-1".into(),
        std::iter::once(srelens_kube::metrics::MetricSample {
            timestamp_epoch_ms: 1,
            cpu_millicores: 7,
            memory_mib: 9,
        })
        .collect(),
    );
    press(&mut app, key(KeyCode::Enter)).await;
    match &app.active_view {
        ActiveView::NodeInspector(ni) => {
            assert_eq!(ni.node_name, "node-1");
            assert_eq!(
                ni.cpu_history,
                vec![7],
                "existing history seeds the inspector"
            );
        }
        _ => panic!("expected the node inspector"),
    }
    let screen = common::render_app(&mut app, 120, 40);
    assert!(screen.contains("node-1"), "screen: {}", screen);

    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![json!({ "name": "web", "namespace": "team-a", "kind": "Deployment" })],
    );
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert_eq!(app.filter_buffer, "web");

    set_table(
        &mut app,
        ResourceKind::Workloads,
        vec![json!({ "name": "web-1", "namespace": "team-a", "kind": "Pod" })],
    );
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.active_view, ActiveView::Logs(_)));

    set_table(&mut app, ResourceKind::Pods, vec![]);
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(
        matches!(app.active_view, ActiveView::Table(_)),
        "enter on an empty table does nothing"
    );
}

#[tokio::test]
async fn esc_pops_the_navigation_stack_after_clearing_filters() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(&mut app, ResourceKind::Pods, pods(&["a", "b"]));
    app.switch_view_to_kind(ResourceKind::Nodes).await;
    assert_eq!(app.nav_stack.len(), 1);
    table_mut(&mut app).set_items(
        vec![
            json!({ "name": "beta-1" }),
            json!({ "name": "beta-2" }),
            json!({ "name": "gamma" }),
        ],
        "",
    );

    press(&mut app, ch('/')).await;
    // Two matches, not one: a single match makes Enter drill into the row.
    type_str(&mut app, "beta").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).filtered_indices.len(), 2);
    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(
        table(&app).kind,
        ResourceKind::Nodes,
        "the first esc only clears the filter"
    );
    assert_eq!(table(&app).filtered_indices.len(), 3);

    table_mut(&mut app).active_reason_filter = Some("x".into());
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(table(&app).active_reason_filter.is_none());
    assert_eq!(table(&app).kind, ResourceKind::Nodes);

    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(table(&app).kind, ResourceKind::Pods);
    assert!(app.nav_stack.is_empty());
    assert_eq!(
        app.current_watch_channel.as_deref(),
        Some("watch:test-cluster:default:pods")
    );
    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(
        table(&app).kind,
        ResourceKind::Pods,
        "esc on the root view is a no-op"
    );
}

#[tokio::test]
async fn yaml_view_keys_scroll_copy_and_flag_an_edit() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let content: String = (0..40).map(|i| format!("line-{}\n", i)).collect();
    app.active_view = ActiveView::Yaml(YamlViewState::new(
        "p".into(),
        "Pod".into(),
        Some("default".into()),
        content,
    ));
    let offset = |app: &App| match &app.active_view {
        ActiveView::Yaml(y) => y.scroll_offset,
        _ => panic!("expected yaml"),
    };
    press(&mut app, ch('j')).await;
    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(offset(&app), 2);
    press(&mut app, ch('k')).await;
    assert_eq!(offset(&app), 1);
    press(&mut app, ctrl('d')).await;
    assert_eq!(offset(&app), 11);
    press(&mut app, ctrl('u')).await;
    assert_eq!(offset(&app), 1);
    press(&mut app, ch('G')).await;
    assert!(offset(&app) > 1);
    press(&mut app, ch('g')).await;
    assert_eq!(offset(&app), 0);
    press(&mut app, ch('c')).await;
    assert_eq!(toast(&app), "✓ Copied YAML to clipboard");
    press(&mut app, ch('e')).await;
    assert!(matches!(
        app.requires_terminal_suspend,
        Some(SuspendAction::EditYaml)
    ));
    let screen = common::render_app(&mut app, 120, 30);
    assert!(screen.contains("line-0"), "screen: {}", screen);
}

// ---------------------------------------------------------------------------
// Watch pool bookkeeping
// ---------------------------------------------------------------------------

#[tokio::test]
async fn restart_active_watch_primes_from_the_cache_and_keeps_channels_pooled() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.resource_cache.insert(
        ("test-cluster".into(), "default".into(), "pods".into()),
        pods(&["cached"]),
    );
    app.restart_active_watch().await;
    assert!(!table(&app).is_loading);
    assert_eq!(
        table(&app).selected_resource_name().as_deref(),
        Some("cached")
    );

    app.switch_view_to_kind(ResourceKind::Nodes).await;
    assert!(table(&app).is_loading, "no cache for nodes");
    assert_eq!(app.active_watch_pool.len(), 2);
    assert_eq!(app.active_watch_pool[1], "watch:test-cluster:default:nodes");
    app.switch_view_to_kind(ResourceKind::Pods).await;
    assert_eq!(
        app.active_watch_pool.len(),
        2,
        "revisiting a kind does not duplicate its channel"
    );
    assert_eq!(
        app.active_watch_pool[1], "watch:test-cluster:default:pods",
        "most recently used goes last"
    );

    app.switch_view_to_kind(ResourceKind::Overview).await;
    let before = app.active_watch_pool.clone();
    app.restart_active_watch().await;
    assert_eq!(
        app.active_watch_pool, before,
        "non-table views start no watch"
    );
}

#[tokio::test]
async fn the_watch_pool_evicts_its_oldest_channel_past_twenty() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_watch_pool = (0..20)
        .map(|i| format!("watch:test-cluster:default:fake{}", i))
        .collect();
    app.active_watch_channels = app.active_watch_pool.iter().cloned().collect();
    app.switch_view_to_kind(ResourceKind::Services).await;
    assert_eq!(app.active_watch_pool.len(), 20);
    assert!(!app
        .active_watch_pool
        .contains(&"watch:test-cluster:default:fake0".to_string()));
    assert!(!app
        .active_watch_channels
        .contains("watch:test-cluster:default:fake0"));
    assert_eq!(
        app.active_watch_pool[19],
        "watch:test-cluster:default:services"
    );
}

#[tokio::test]
async fn the_workloads_view_watches_every_constituent_kind_and_rebuilds_from_the_cache() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    press(&mut app, ch(':')).await;
    type_str(&mut app, "wl").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(table(&app).kind, ResourceKind::Workloads);
    assert_eq!(
        app.current_watch_channel.as_deref(),
        Some("workloads:test-cluster:default")
    );
    assert!(table(&app).is_loading);
    for kind in [
        "deployments",
        "statefulsets",
        "daemonsets",
        "pods",
        "cronjobs",
    ] {
        let ch = format!("watch:test-cluster:default:{}", kind);
        assert!(app.active_watch_pool.contains(&ch), "missing {}", ch);
    }

    app.handle_stream_event(
        "watch:test-cluster:default:deployments".into(),
        json!([{ "name": "web", "namespace": "default", "ready": "1/2", "age": "5m" }]),
    );
    // A pod row as the backend sends it: `status` is kubectl's word for a
    // container that has exited and is not yet backed off.
    app.handle_stream_event(
        "watch:test-cluster:default:pods".into(),
        json!([{ "name": "web-1", "namespace": "default", "phase": "Running", "ready": "0/1", "restarts": 3, "waitingReason": "", "status": "Error" }]),
    );
    assert!(!table(&app).is_loading);
    assert_eq!(table(&app).raw_items.len(), 2);
    assert_eq!(table(&app).raw_items[0]["status"], "Degraded");
    assert_eq!(table(&app).raw_items[1]["status"], "Error");

    app.restart_active_watch().await;
    assert_eq!(
        table(&app).raw_items.len(),
        2,
        "restarting rebuilds from the cache"
    );
    let mut channels: Vec<String> = app.active_watch_channels.iter().cloned().collect();
    channels.sort();
    assert_eq!(
        channels,
        vec![
            "watch:test-cluster:default:cronjobs".to_string(),
            "watch:test-cluster:default:daemonsets".to_string(),
            "watch:test-cluster:default:deployments".to_string(),
            "watch:test-cluster:default:pods".to_string(),
            "watch:test-cluster:default:statefulsets".to_string(),
        ],
        "the workloads view watches exactly its five constituent kinds"
    );
}

#[tokio::test]
async fn test_nodes_table_press_s_triggers_node_shell() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    seed_table(
        &mut app,
        ResourceKind::Nodes,
        vec![json!({ "name": "node-a", "status": "Ready", "roles": "master" })],
    );
    press(&mut app, ch('s')).await;
    match &app.requires_terminal_suspend {
        Some(SuspendAction::NodeShell { node }) => {
            assert_eq!(node, "node-a");
        }
        _ => panic!("expected NodeShell suspend action"),
    }
}

#[tokio::test]
async fn test_node_inspector_press_s_on_selected_pod() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let mut ni = NodeInspectorState::new("node-1".into());
    let details = srelens_kube::node_inspector::NodeInspectorDetails {
        name: "node-1".into(),
        status: "Ready".into(),
        pods: vec![srelens_kube::node_inspector::NodePodItem {
            name: "test-pod".into(),
            namespace: "custom-ns".into(),
            phase: "Running".into(),
            ready_containers: "1/1".into(),
            restarts: 0,
            age: "1d".into(),
            cpu_requests_millicores: 100,
            mem_requests_mib: 256,
            gpu_requests: 0,
            gpu_mem_requests_mib: 0,
            pod_ip: "10.244.0.5".into(),
        }],
        ..Default::default()
    };
    ni.set_details(details);
    app.active_view = ActiveView::NodeInspector(ni);

    press(&mut app, ch('s')).await;
    match &app.requires_terminal_suspend {
        Some(SuspendAction::PodShell { pod, namespace, .. }) => {
            assert_eq!(pod, "test-pod");
            assert_eq!(namespace.as_deref(), Some("custom-ns"));
        }
        _ => panic!("expected PodShell suspend action with custom-ns namespace"),
    }
}

#[tokio::test]
async fn test_node_inspector_press_s_when_no_pods_triggers_node_shell() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let mut ni = NodeInspectorState::new("node-empty".into());
    let details = srelens_kube::node_inspector::NodeInspectorDetails {
        name: "node-empty".into(),
        status: "Ready".into(),
        pods: vec![],
        ..Default::default()
    };
    ni.set_details(details);
    app.active_view = ActiveView::NodeInspector(ni);

    press(&mut app, ch('s')).await;
    match &app.requires_terminal_suspend {
        Some(SuspendAction::NodeShell { node }) => {
            assert_eq!(node, "node-empty");
        }
        _ => panic!("expected NodeShell suspend action when no pods scheduled"),
    }
}

#[tokio::test]
async fn test_node_inspector_press_capital_s_triggers_node_shell_even_with_pods() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let mut ni = NodeInspectorState::new("node-2".into());
    let details = srelens_kube::node_inspector::NodeInspectorDetails {
        name: "node-2".into(),
        status: "Ready".into(),
        pods: vec![srelens_kube::node_inspector::NodePodItem {
            name: "test-pod-2".into(),
            namespace: "default".into(),
            phase: "Running".into(),
            ready_containers: "1/1".into(),
            restarts: 0,
            age: "1d".into(),
            cpu_requests_millicores: 100,
            mem_requests_mib: 256,
            gpu_requests: 0,
            gpu_mem_requests_mib: 0,
            pod_ip: "10.244.0.6".into(),
        }],
        ..Default::default()
    };
    ni.set_details(details);
    app.active_view = ActiveView::NodeInspector(ni);

    press(&mut app, ch('S')).await;
    match &app.requires_terminal_suspend {
        Some(SuspendAction::NodeShell { node }) => {
            assert_eq!(node, "node-2");
        }
        _ => panic!("expected NodeShell suspend action when pressing capital S"),
    }
}

#[tokio::test]
async fn non_pod_and_custom_resources_reject_pod_actions() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let secret_store_crd = ResourceKind::CustomResource(CrdMeta {
        crd_name: "secretstores.external-secrets.io".to_string(),
        group: "external-secrets.io".to_string(),
        version: "v1beta1".to_string(),
        kind: "SecretStore".to_string(),
        plural: "secretstores".to_string(),
        singular: "secretstore".to_string(),
        namespaced: true,
        short_names: vec![],
        printer_columns: vec![],
        created_at: None,
    });

    for kind in [
        secret_store_crd,
        ResourceKind::ConfigMaps,
        ResourceKind::Secrets,
    ] {
        set_table(
            &mut app,
            kind.clone(),
            vec![json!({ "name": "my-resource", "namespace": "default" })],
        );

        // 1. Port forward rejected
        press(&mut app, ch('f')).await;
        assert!(app.modal.is_none());
        assert_eq!(
            toast(&app),
            "Port forward is only available for Pods and Services"
        );

        press(&mut app, ch('F')).await;
        assert!(app.modal.is_none());
        assert_eq!(
            toast(&app),
            "Port forward is only available for Pods and Services"
        );

        // 2. Logs rejected
        press(&mut app, ch('l')).await;
        assert_eq!(
            toast(&app),
            "Logs are only available for Pods and Workloads"
        );

        // 3. Rollout restart rejected
        press(&mut app, ch('r')).await;
        assert!(app.modal.is_none());
        assert_eq!(
            toast(&app),
            "Rollout restart is only available for Deployments, StatefulSets, and DaemonSets"
        );

        // 4. Scale rejected
        press(&mut app, ctrl('s')).await;
        assert!(app.modal.is_none());
        assert_eq!(
            toast(&app),
            "Scale is only available for Deployments and StatefulSets"
        );

        // 5. Shell rejected
        press(&mut app, ch('s')).await;
        assert_eq!(toast(&app), "Shell only available for Pods and Nodes");
    }
}

#[tokio::test]
async fn helm_detail_manifest_search_and_navigation_input_flow() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let mut detail_state =
        srectl::views::HelmDetailViewState::new("my-release".into(), "default".into());
    detail_state.set_detail(srelens_kube::helm::HelmReleaseDetail {
        name: "my-release".into(),
        namespace: "default".into(),
        revision: 1,
        status: "deployed".into(),
        chart: "my-chart".into(),
        chart_version: "1.0.0".into(),
        app_version: "1.0.0".into(),
        updated: "2026-09-10T12:00:00Z".into(),
        values_yaml: "".into(),
        chart_values_yaml: "".into(),
        computed_values_yaml: "".into(),
        manifest: "---\napiVersion: v1\nkind: Secret\nmetadata:\n  name: app-token\ndata:\n  github_token: Z2hw...\n---\napiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: app\n".into(),
        notes: "".into(),
        history: vec![],
    });
    detail_state.set_tab(srectl::views::HelmDetailTab::Manifest);
    app.active_view = srectl::app::ActiveView::HelmDetail(detail_state);

    // 1. Press '/' to enter search mode
    press(&mut app, ch('/')).await;
    assert_eq!(app.input_mode, srectl::ui::statusbar::InputMode::Filter);

    // 2. Type "token"
    for c in "token".chars() {
        press(&mut app, ch(c)).await;
    }
    assert_eq!(app.filter_buffer, "token");
    if let srectl::app::ActiveView::HelmDetail(ref detail) = app.active_view {
        assert_eq!(detail.search_query, "token");
        assert_eq!(detail.search_matches.len(), 2);
        assert_eq!(detail.current_match_idx, Some(0));
        assert_eq!(detail.scroll_offset, detail.search_matches[0]);
    } else {
        panic!("expected HelmDetail view");
    }

    // 3. Press Enter to return to Normal mode with search query active
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(app.input_mode, srectl::ui::statusbar::InputMode::Normal);
    assert_eq!(app.filter_buffer, "token");

    // 4. Press 'n' to go to next match
    press(&mut app, ch('n')).await;
    if let srectl::app::ActiveView::HelmDetail(ref detail) = app.active_view {
        assert_eq!(detail.current_match_idx, Some(1));
        assert_eq!(detail.scroll_offset, detail.search_matches[1]);
    } else {
        panic!("expected HelmDetail view");
    }

    // 5. Press 'N' to go to previous match
    press(&mut app, ch('N')).await;
    if let srectl::app::ActiveView::HelmDetail(ref detail) = app.active_view {
        assert_eq!(detail.current_match_idx, Some(0));
        assert_eq!(detail.scroll_offset, detail.search_matches[0]);
    } else {
        panic!("expected HelmDetail view");
    }

    // 6. Press Esc to clear filter
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.filter_buffer.is_empty());
    if let srectl::app::ActiveView::HelmDetail(ref detail) = app.active_view {
        assert!(detail.search_query.is_empty());
        assert!(detail.search_matches.is_empty());
        assert!(detail.current_match_idx.is_none());
    } else {
        panic!("expected HelmDetail view");
    }
}

#[tokio::test]
async fn config_command_opens_tui_config_view_and_keys_adjust_values() {
    let mut env = common::env::lock();
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("tui.json");
    env.set("SRECTL_CONFIG_PATH", &config_path);

    let (tx, _rx) = unbounded_channel();
    let mut app = common::theme::new_app(
        Some("test-ctx".into()),
        Some("default".into()),
        false,
        None,
        vec![],
        tx,
    )
    .await
    .expect("app");

    // Initial state: pods table
    assert!(matches!(app.active_view, ActiveView::Table(_)));

    // Open :config
    press(&mut app, ch(':')).await;
    assert_eq!(app.input_mode, InputMode::Command);
    type_str(&mut app, "config").await;
    press(&mut app, key(KeyCode::Enter)).await;

    // Active view is now TuiConfig
    assert!(matches!(app.active_view, ActiveView::TuiConfig(_)));

    // Initial config values
    assert_eq!(app.tui_config.command_popup_max_width, 65);
    assert_eq!(app.tui_config.command_popup_max_visible, 6);
    assert_eq!(
        app.tui_config.command_popup_density,
        CommandPopupDensity::Compact
    );

    // Adjust width (+5 with 'l')
    press(&mut app, ch('l')).await;
    assert_eq!(app.tui_config.command_popup_max_width, 70);

    // Adjust width (-5 with 'h')
    press(&mut app, ch('h')).await;
    assert_eq!(app.tui_config.command_popup_max_width, 65);

    // Switch to visible rows field with 'j'
    press(&mut app, ch('j')).await;
    if let ActiveView::TuiConfig(ref s) = app.active_view {
        assert_eq!(s.selected_field, 1);
    }

    // Adjust visible rows (+1 with '+')
    press(&mut app, ch('+')).await;
    assert_eq!(app.tui_config.command_popup_max_visible, 7);

    // Switch to text size/density field with 'j'
    press(&mut app, ch('j')).await;
    if let ActiveView::TuiConfig(ref s) = app.active_view {
        assert_eq!(s.selected_field, 2);
    }

    // Step density to Standard with 'l'
    press(&mut app, ch('l')).await;
    assert_eq!(
        app.tui_config.command_popup_density,
        CommandPopupDensity::Standard
    );

    // Step to Large with 'l'
    press(&mut app, ch('l')).await;
    assert_eq!(
        app.tui_config.command_popup_density,
        CommandPopupDensity::Large
    );

    // Step back to Standard with 'h'
    press(&mut app, ch('h')).await;
    assert_eq!(
        app.tui_config.command_popup_density,
        CommandPopupDensity::Standard
    );

    // Cycle forward with Space (Standard -> Large)
    press(&mut app, ch(' ')).await;
    assert_eq!(
        app.tui_config.command_popup_density,
        CommandPopupDensity::Large
    );

    // Cycle forward with Enter (Large -> ExtraLarge)
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.tui_config.command_popup_density,
        CommandPopupDensity::ExtraLarge
    );

    // Switch to startup banner field with 'j'
    press(&mut app, ch('j')).await;
    if let ActiveView::TuiConfig(ref s) = app.active_view {
        assert_eq!(s.selected_field, 3);
    }

    // Toggle startup banner with Space
    assert!(app.tui_config.show_feature_banner);
    press(&mut app, ch(' ')).await;
    assert!(!app.tui_config.show_feature_banner);

    // Toggle back with Enter
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.tui_config.show_feature_banner);

    // Reset defaults with 'r'
    press(&mut app, ch('r')).await;
    assert_eq!(app.tui_config.command_popup_max_width, 65);
    assert_eq!(app.tui_config.command_popup_max_visible, 6);
    assert_eq!(
        app.tui_config.command_popup_density,
        CommandPopupDensity::Compact
    );
    assert!(app.tui_config.show_feature_banner);

    // Press Esc pops back to table view
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::Table(_)));
}

#[tokio::test]
async fn feature_banner_modal_interactive_navigation_toggle_and_jump() {
    let mut env = common::env::lock();
    let tmp = tempfile::tempdir().unwrap();
    let config_file = tmp.path().join("tui.json");
    env.set("SRECTL_CONFIG_PATH", &config_file);

    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    // Open via :banner command
    common::type_str(&mut app, ":banner").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.modal, Some(Modal::FeatureBanner { .. })));

    // Toggle startup banner with 't'
    assert!(app.tui_config.show_feature_banner);
    press(&mut app, ch('t')).await;
    assert!(!app.tui_config.show_feature_banner);
    assert!(matches!(
        app.modal,
        Some(Modal::FeatureBanner {
            show_on_startup: false,
            ..
        })
    ));

    // Toggle back with 'T'
    press(&mut app, ch('T')).await;
    assert!(app.tui_config.show_feature_banner);
    assert!(matches!(
        app.modal,
        Some(Modal::FeatureBanner {
            show_on_startup: true,
            ..
        })
    ));

    // A directory cannot be overwritten as the settings file.
    std::fs::remove_file(&config_file).unwrap();
    std::fs::create_dir(&config_file).unwrap();
    press(&mut app, ch('t')).await;
    assert!(app.toast.as_ref().unwrap().0.contains("Failed to write"));
    app.modal = None;
    app.active_view = ActiveView::TuiConfig(Default::default());
    for code in [KeyCode::Right, KeyCode::Enter, KeyCode::Char('r')] {
        app.toast = None;
        press(&mut app, key(code)).await;
        assert!(app.toast.as_ref().unwrap().0.contains("Failed to write"));
    }
    std::fs::remove_dir(&config_file).unwrap();
    app.modal = Some(Modal::FeatureBanner {
        show_on_startup: false,
        update_available: None,
    });

    // Press '1' jumps directly to Helm releases
    press(&mut app, ch('1')).await;
    assert!(app.modal.is_none());
    assert!(matches!(app.active_view, ActiveView::Helm(_)));

    // Re-open via :features and test '5' jumps to ArgoCD
    common::type_str(&mut app, ":features").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.modal, Some(Modal::FeatureBanner { .. })));

    press(&mut app, ch('5')).await;
    assert!(app.modal.is_none());
    assert!(matches!(app.active_view, ActiveView::Argo(_)));

    // Re-open via :features
    common::type_str(&mut app, ":features").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.modal, Some(Modal::FeatureBanner { .. })));

    // Press 'u' checks for updates or shows update notice
    press(&mut app, ch('u')).await;
    assert!(matches!(app.modal, Some(Modal::FeatureBanner { .. })));
    assert!(app
        .toast
        .as_ref()
        .unwrap()
        .0
        .contains("Checking for updates"));

    app.tui_config.update_available = Some("0.99.0".to_string());
    press(&mut app, ch('u')).await;
    assert!(matches!(app.modal, Some(Modal::FeatureBanner { .. })));
    assert!(app
        .toast
        .as_ref()
        .unwrap()
        .0
        .contains("Update available: 0.99.0"));
    assert!(app.toast.as_ref().unwrap().0.contains("srectl update"));

    // Press '9' keeps banner open and shows a toast
    press(&mut app, ch('9')).await;
    assert!(matches!(app.modal, Some(Modal::FeatureBanner { .. })));
    assert!(app
        .toast
        .as_ref()
        .unwrap()
        .0
        .contains("Already viewing feature banner"));

    // Press '0' switches to Nodes view and closes banner
    press(&mut app, ch('0')).await;
    assert!(app.modal.is_none());
    assert!(matches!(&app.active_view, ActiveView::Table(t) if t.kind == ResourceKind::Nodes));

    // Re-open via :features and test 'b' jumps to BGP Peering view
    common::type_str(&mut app, ":features").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.modal, Some(Modal::FeatureBanner { .. })));

    press(&mut app, ch('b')).await;
    assert!(app.modal.is_none());
    assert!(matches!(app.active_view, ActiveView::Bgp(_)));

    // Re-open via :features and test 'p' jumps to Incident Triage (:page / :changed)
    common::type_str(&mut app, ":features").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.modal, Some(Modal::FeatureBanner { .. })));

    press(&mut app, ch('p')).await;
    assert!(app.modal.is_none());
    assert!(matches!(app.active_view, ActiveView::Changed(_)));

    // Re-open via :features and test 'i' jumps to Import / AddCluster modal
    common::type_str(&mut app, ":features").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.modal, Some(Modal::FeatureBanner { .. })));

    press(&mut app, ch('i')).await;
    assert!(matches!(app.modal, Some(Modal::AddCluster { .. })));

    // Re-open via :features and test 'c' jumps to ContextPicker modal
    app.modal = None;
    common::type_str(&mut app, ":features").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.modal, Some(Modal::FeatureBanner { .. })));

    press(&mut app, ch('c')).await;
    assert!(matches!(app.modal, Some(Modal::ContextPicker { .. })));

    // Re-open via :features and test 'h' jumps to Top Hotspots view
    app.modal = None;
    common::type_str(&mut app, ":features").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.modal, Some(Modal::FeatureBanner { .. })));

    press(&mut app, ch('h')).await;
    assert!(app.modal.is_none());
    assert!(matches!(app.active_view, ActiveView::Top(_)));
}

#[tokio::test]
async fn bgp_view_keys_open_yaml_and_describe_with_correct_crd_kind() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    // Navigate to :bgp
    common::type_str(&mut app, ":bgp").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.active_view, ActiveView::Bgp(_)));

    if let ActiveView::Bgp(ref mut bgp) = app.active_view {
        let summary = srelens_kube::bgp::BgpClusterSummary {
            engine: srelens_kube::bgp::BgpEngineType::CiliumV2,
            total_nodes: 2,
            bgp_nodes: 2,
            total_peers: 1,
            established_peers: 1,
            degraded_peers: 0,
            peers: vec![srelens_kube::bgp::BgpNeighbor {
                node_name: "data-processing-stage-master-1".to_string(),
                peer_address: "10.128.12.2".to_string(),
                peer_asn: 65101,
                local_asn: 65101,
                session_state: srelens_kube::bgp::BgpSessionState::Established,
                policy_name: "cilium-bgp-fabric-peering".to_string(),
                policy_kind: "CiliumBGPClusterConfig".to_string(),
                policy_api_version: String::new(),
                namespace: None,
                export_pod_cidr: true,
                hold_time_seconds: Some(90),
                keepalive_time_seconds: Some(30),
                connect_retry_seconds: Some(120),
                multihop_ttl: Some(64),
                graceful_restart: true,
                advertised_prefixes: vec!["10.244.0.0/24".to_string()],
                routes_count: 1,
                routes_received: 316,
                uptime_or_last_change: Some("344h".to_string()),
            }],
            advertised_services: vec![],
            ip_pools: vec![srelens_kube::bgp::BgpIpPool {
                name: "default-lb-pool".to_string(),
                namespace: None,
                cidrs: vec!["10.0.0.0/24".to_string()],
                service_selector: String::new(),
                disabled: false,
            }],
            error: None,
        };
        bgp.set_summary(summary);
    }

    // Press 'y' -> opens YAML view with CiliumBGPClusterConfig (not CiliumBGPNodeConfig)
    press(&mut app, ch('y')).await;
    match &app.active_view {
        ActiveView::Yaml(y) => {
            assert_eq!(y.resource_name, "cilium-bgp-fabric-peering");
            assert_eq!(y.resource_kind, "CiliumBGPClusterConfig");
        }
        _ => panic!("expected ActiveView::Yaml"),
    }

    // Press 'Esc' -> returns to Bgp view
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::Bgp(_)));

    // Press 'd' -> opens Describe view with CiliumBGPClusterConfig
    press(&mut app, ch('d')).await;
    match &app.active_view {
        ActiveView::Describe(d) => {
            assert_eq!(d.resource_name, "cilium-bgp-fabric-peering");
            assert_eq!(d.resource_kind, "CiliumBGPClusterConfig");
        }
        _ => panic!("expected ActiveView::Describe"),
    }

    // Press 'Esc' -> returns to Bgp view
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::Bgp(_)));

    // Switch to IP Pools tab (Tab twice: Peers -> Services -> IpPools)
    press(&mut app, key(KeyCode::Tab)).await;
    press(&mut app, key(KeyCode::Tab)).await;

    // Press 'y' on IP pool -> opens YAML view with CiliumLoadBalancerIPPool
    press(&mut app, ch('y')).await;
    match &app.active_view {
        ActiveView::Yaml(y) => {
            assert_eq!(y.resource_name, "default-lb-pool");
            assert_eq!(y.resource_kind, "CiliumLoadBalancerIPPool");
        }
        _ => panic!("expected ActiveView::Yaml"),
    }
}

#[tokio::test]
async fn bgp_view_namespaced_metallb_peer_and_pool_drilldown() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    // Open BGP view directly
    app.switch_view_to_kind(ResourceKind::BgpPeers).await;
    assert!(matches!(app.active_view, ActiveView::Bgp(_)));

    if let ActiveView::Bgp(ref mut bgp) = app.active_view {
        let summary = srelens_kube::bgp::BgpClusterSummary {
            engine: srelens_kube::bgp::BgpEngineType::MetalLB,
            total_nodes: 2,
            bgp_nodes: 2,
            total_peers: 1,
            established_peers: 0,
            degraded_peers: 0,
            peers: vec![srelens_kube::bgp::BgpNeighbor {
                node_name: "node-1".to_string(),
                peer_address: "10.0.0.1".to_string(),
                peer_asn: 64512,
                local_asn: 64512,
                session_state: srelens_kube::bgp::BgpSessionState::Configured,
                policy_name: "metallb-peer-1".to_string(),
                policy_kind: "BGPPeer".to_string(),
                policy_api_version: "metallb.io/v1beta2".to_string(),
                namespace: Some("metallb-system".to_string()),
                export_pod_cidr: false,
                hold_time_seconds: None,
                keepalive_time_seconds: None,
                connect_retry_seconds: None,
                multihop_ttl: None,
                graceful_restart: false,
                advertised_prefixes: vec![],
                routes_count: 0,
                routes_received: 0,
                uptime_or_last_change: None,
            }],
            advertised_services: vec![],
            ip_pools: vec![srelens_kube::bgp::BgpIpPool {
                name: "metallb-pool-1".to_string(),
                namespace: Some("metallb-system".to_string()),
                cidrs: vec!["192.168.1.0/24".to_string()],
                service_selector: String::new(),
                disabled: false,
            }],
            error: None,
        };
        bgp.set_summary(summary);
    }

    // Press 'd' -> opens describe view with namespace "metallb-system",
    // pinned to the MetalLB CRD the row came from. Resolving `BGPPeer` by
    // kind alone lands on Calico's cluster-scoped one.
    press(&mut app, ch('d')).await;
    match &app.active_view {
        ActiveView::Describe(d) => {
            assert_eq!(d.resource_name, "metallb-peer-1");
            assert_eq!(d.resource_kind, "BGPPeer");
            assert_eq!(d.namespace.as_deref(), Some("metallb-system"));
            assert_eq!(
                d.pinned_api_version.as_deref(),
                Some("metallb.io/v1beta2"),
                "describe must query the MetalLB group, not resolve BGPPeer by name"
            );
        }
        _ => panic!("expected ActiveView::Describe"),
    }

    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::Bgp(_)));

    // Press 'y' -> the YAML view pins the same CRD.
    press(&mut app, ch('y')).await;
    match &app.active_view {
        ActiveView::Yaml(y) => {
            assert_eq!(y.resource_name, "metallb-peer-1");
            assert_eq!(y.resource_kind, "BGPPeer");
            assert_eq!(y.namespace.as_deref(), Some("metallb-system"));
            assert_eq!(y.pinned_api_version.as_deref(), Some("metallb.io/v1beta2"));
        }
        _ => panic!("expected ActiveView::Yaml"),
    }

    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::Bgp(_)));

    // Switch to IP Pools tab
    press(&mut app, key(KeyCode::Tab)).await;
    press(&mut app, key(KeyCode::Tab)).await;

    // Press 'd' on pool -> opens describe with namespace "metallb-system" and kind "IPAddressPool"
    press(&mut app, ch('d')).await;
    match &app.active_view {
        ActiveView::Describe(d) => {
            assert_eq!(d.resource_name, "metallb-pool-1");
            assert_eq!(d.resource_kind, "IPAddressPool");
            assert_eq!(d.namespace.as_deref(), Some("metallb-system"));
        }
        _ => panic!("expected ActiveView::Describe"),
    }
}

#[tokio::test]
async fn changed_view_command_and_interaction_flow() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    // Type `:changed` to switch to Changed view
    press(&mut app, ch(':')).await;
    type_str(&mut app, "changed").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.active_view, ActiveView::Changed(_)));

    if let ActiveView::Changed(ref mut changed) = app.active_view {
        assert_eq!(changed.current_window_label(), "1h");
        assert_eq!(
            changed.active_tab,
            srectl::views::changed_view::ChangedTab::Deployments
        );
    } else {
        panic!("expected ActiveView::Changed");
    }

    // Cycle duration window with ']' and '['
    press(&mut app, ch(']')).await;
    if let ActiveView::Changed(ref changed) = app.active_view {
        assert_eq!(changed.current_window_label(), "3h");
    }

    press(&mut app, ch('[')).await;
    if let ActiveView::Changed(ref changed) = app.active_view {
        assert_eq!(changed.current_window_label(), "1h");
    }

    // Toggle tab with Tab
    press(&mut app, key(KeyCode::Tab)).await;
    if let ActiveView::Changed(ref changed) = app.active_view {
        assert_eq!(
            changed.active_tab,
            srectl::views::changed_view::ChangedTab::Infra
        );
    }

    press(&mut app, key(KeyCode::Tab)).await;
    if let ActiveView::Changed(ref changed) = app.active_view {
        assert_eq!(
            changed.active_tab,
            srectl::views::changed_view::ChangedTab::Deployments
        );
    }

    // Cycle filter with 'f'
    press(&mut app, ch('f')).await;
    if let ActiveView::Changed(ref changed) = app.active_view {
        assert_eq!(
            changed.incident_filter,
            srectl::views::changed_view::IncidentFilter::CrashingOnly
        );
    }

    // Test `:changed 15m` argument handling
    press(&mut app, ch(':')).await;
    type_str(&mut app, "changed 15m").await;
    press(&mut app, key(KeyCode::Enter)).await;
    if let ActiveView::Changed(ref changed) = app.active_view {
        assert_eq!(changed.current_window_label(), "15m");
    }

    // Press 'r' to refresh triage and force-refresh argo
    press(&mut app, ch('r')).await;
    assert!(
        app.argo_refreshing,
        "pressing 'r' in :changed must trigger argo refresh"
    );

    // When argo_refreshing is already true, pressing 'r' reports refresh in progress
    press(&mut app, ch('r')).await;
    assert_eq!(toast(&app), "Refresh already in progress");

    // Press Esc to exit back to previous view (pops both :changed invocations)
    press(&mut app, key(KeyCode::Esc)).await;
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(!matches!(app.active_view, ActiveView::Changed(_)));
}

#[tokio::test]
async fn changed_view_drops_a_result_for_a_window_it_no_longer_shows() {
    use srelens_kube::changed::{ChangedTriageReport, TriageSummary};
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    press(&mut app, ch(':')).await;
    type_str(&mut app, "changed").await;
    press(&mut app, key(KeyCode::Enter)).await;

    let report = |window_seconds: u64| ChangedTriageReport {
        window_seconds,
        window_label: String::new(),
        namespace: Some("default".to_string()),
        summary: TriageSummary {
            total_deployments: 0,
            crashing_count: 0,
            oom_count: 0,
            error_count: 0,
            pending_count: 0,
            probe_failure_count: 0,
            rolling_count: 0,
            healthy_count: 0,
            headline_message: String::new(),
        },
        deployments: vec![],
        infra_changes: vec![],
        includes_failing: true,
        includes_scaled: true,
        argo: Default::default(),
        omitted: vec![],
    };

    // The view shows 1h; a 15m answer from before a window change is stale.
    app.handle_changed_triage_result("fake-cluster", Some("default"), Ok(report(900)));
    match &app.active_view {
        ActiveView::Changed(c) => {
            assert!(c.report.is_none(), "a stale window's report was shown");
            assert!(c.is_loading);
        }
        _ => panic!("expected ActiveView::Changed"),
    }
    assert!(
        app.changed_refreshing,
        "the current window is fetched again"
    );

    app.handle_changed_triage_result("fake-cluster", Some("default"), Ok(report(3600)));
    match &app.active_view {
        ActiveView::Changed(c) => assert!(c.report.is_some()),
        _ => panic!("expected ActiveView::Changed"),
    }
}

/// A report with one failing workload, as the `:changed` view receives it.
fn changed_report_with_one_workload() -> srelens_kube::changed::ChangedTriageReport {
    serde_json::from_value(serde_json::json!({
        "windowSeconds": 3600, "windowLabel": "1h", "namespace": "default",
        "summary": {"totalDeployments": 1, "crashingCount": 1, "pendingCount": 0,
                    "rollingCount": 0, "healthyCount": 0, "headlineMessage": ""},
        "deployments": [{
            "appName": "payment-api", "kind": "Deployment", "namespace": "default",
            "incidentStatus": "crashLoop", "failureCategory": "app",
            "failureDetail": "payment terminated with Exit Code 1",
            "deployedAge": "5d", "currentRevision": "3",
            "currentImages": [], "previousImages": [], "imageDiff": "payment:v2",
            "desiredReplicas": 2, "updatedReplicas": 2, "readyReplicas": 0, "availableReplicas": 0,
            "rolloutStatus": "failed", "failingPodsCount": 1, "crashLoopCount": 1,
            "oomKilledCount": 0, "probeFailureCount": 0, "restartCount": 9,
            "primarySymptoms": [], "failingPodNames": ["payment-api-1"], "topEvents": [],
            "errorLogPod": "payment-api-1", "errorLogContainer": "payment"
        }],
        "infraChanges": [],
        "includesFailing": true,
        "includesScaled": true
    }))
    .expect("report JSON matches the wire shape")
}

async fn changed_app_with_report(
    settings: &common::env::SettingsGuard,
) -> (
    srectl::App,
    tokio::sync::mpsc::UnboundedReceiver<srectl::event::AppEvent>,
) {
    let _ = settings;
    let (mut app, rx) = common::app_with("fake-cluster", "default").await;
    press(&mut app, ch(':')).await;
    type_str(&mut app, "changed").await;
    press(&mut app, key(KeyCode::Enter)).await;
    app.handle_changed_triage_result(
        "fake-cluster",
        Some("default"),
        Ok(changed_report_with_one_workload()),
    );
    (app, rx)
}

fn only_rca(app: &srectl::App) -> srectl::views::changed_view::QuickRca {
    match &app.active_view {
        ActiveView::Changed(c) => {
            assert_eq!(c.ai_summaries.len(), 1, "exactly one RCA entry");
            c.ai_summaries.values().next().unwrap().clone()
        }
        _ => panic!("expected ActiveView::Changed"),
    }
}

#[tokio::test]
async fn quick_rca_without_a_key_names_the_setting_and_the_variable() {
    use srectl::views::changed_view::QuickRcaStatus;
    let mut settings = common::env::isolate_settings();
    settings.remove_env("ANTHROPIC_API_KEY");
    let (mut app, _rx) = changed_app_with_report(&settings).await;
    app.ai_settings.default_provider = srectl::AiProvider::Anthropic;
    app.ai_settings.api_keys.clear();

    press(&mut app, ch('s')).await;

    match only_rca(&app).status {
        QuickRcaStatus::Error(msg) => {
            assert!(msg.contains("No API key configured"), "{msg}");
            assert!(msg.contains(":ai-settings"), "{msg}");
            assert!(msg.contains("ANTHROPIC_API_KEY"), "{msg}");
            assert!(!msg.contains("Ctrl+s"), "{msg}");
        }
        other => panic!("expected an error, got {other:?}"),
    }
}

#[tokio::test]
async fn quick_rca_reply_lands_on_its_entry_and_errors_offer_a_retry() {
    use srectl::views::changed_view::{QuickRca, QuickRcaStatus};
    let settings = common::env::isolate_settings();
    let (mut app, _rx) = changed_app_with_report(&settings).await;

    let key = match &mut app.active_view {
        ActiveView::Changed(c) => {
            let d = c.selected_deployment().unwrap().clone();
            let key = c.rca_key(&d);
            assert_eq!(key, "fake-cluster|default/Deployment/payment-api@3");
            c.ai_summaries.insert(
                key.clone(),
                QuickRca {
                    pod_name: d.error_log_pod.clone(),
                    provider: "Anthropic (Claude)".to_string(),
                    status: QuickRcaStatus::Loading,
                    updated_at: std::time::Instant::now(),
                },
            );
            key
        }
        _ => panic!("expected ActiveView::Changed"),
    };

    // A second press while one is in flight does not start another.
    press(&mut app, ch('s')).await;
    assert_eq!(only_rca(&app).status, QuickRcaStatus::Loading);

    app.handle_changed_quick_rca_result(
        &key,
        Ok("**Root Cause:** DB_HOST points nowhere.\nAction Item: Fix the ConfigMap.".to_string()),
    );
    assert_eq!(
        only_rca(&app).status,
        QuickRcaStatus::Ready {
            root_cause: "DB_HOST points nowhere.".to_string(),
            action_item: "Fix the ConfigMap.".to_string(),
        }
    );

    app.handle_changed_quick_rca_result(&key, Err("rate limited (429)".to_string()));
    match only_rca(&app).status {
        QuickRcaStatus::Error(msg) => {
            assert!(
                msg.contains("Anthropic (Claude) did not answer: rate limited (429)"),
                "{msg}"
            );
            assert!(msg.contains("Press [s] to retry"), "{msg}");
        }
        other => panic!("expected an error, got {other:?}"),
    }

    // A reply for an entry that no longer exists changes nothing.
    app.handle_changed_quick_rca_result("other|x/Deployment/y@1", Ok("Root Cause: z".to_string()));
    assert_eq!(
        match &app.active_view {
            ActiveView::Changed(c) => c.ai_summaries.len(),
            _ => 0,
        },
        1
    );
}

/// The same one-workload report, twice, so selection can move.
fn changed_report_with_two_workloads(
    includes_failing: bool,
) -> srelens_kube::changed::ChangedTriageReport {
    let mut report = changed_report_with_one_workload();
    let mut second = report.deployments[0].clone();
    second.app_name = "payment-worker".to_string();
    report.deployments.push(second);
    report.includes_failing = includes_failing;
    report.includes_scaled = true;
    report
}

fn changed_state(app: &srectl::App) -> &srectl::views::changed_view::ChangedViewState {
    match &app.active_view {
        ActiveView::Changed(c) => c,
        _ => panic!("expected ActiveView::Changed"),
    }
}

#[tokio::test]
async fn changed_view_moves_with_arrows_and_ignores_j_and_k() {
    let settings = common::env::isolate_settings();
    let (mut app, _rx) = changed_app_with_report(&settings).await;
    app.handle_changed_triage_result(
        "fake-cluster",
        Some("default"),
        Ok(changed_report_with_two_workloads(true)),
    );
    assert_eq!(changed_state(&app).selected_idx, 0);

    press(&mut app, ch('j')).await;
    assert_eq!(
        changed_state(&app).selected_idx,
        0,
        "j is not bound in :changed"
    );

    press(&mut app, key(KeyCode::Down)).await;
    assert_eq!(changed_state(&app).selected_idx, 1);

    press(&mut app, ch('k')).await;
    assert_eq!(
        changed_state(&app).selected_idx,
        1,
        "k is not bound in :changed"
    );

    press(&mut app, key(KeyCode::Up)).await;
    assert_eq!(changed_state(&app).selected_idx, 0);
}

#[tokio::test]
async fn changed_view_u_and_s_are_not_bound_and_t_toggles_band_focus() {
    let settings = common::env::isolate_settings();
    let (mut app, _rx) = changed_app_with_report(&settings).await;
    app.changed_refreshing = false;

    // 'u' and 'S' are not bound
    press(&mut app, ch('u')).await;
    assert!(!app.changed_refreshing);

    press(&mut app, ch('S')).await;
    assert!(!app.changed_refreshing);

    // 't' toggles band focus
    assert_eq!(
        changed_state(&app).effective_band_focus(),
        srectl::views::changed_view::TriageBandFocus::Incidents
    );
    press(&mut app, ch('t')).await;
    assert_eq!(
        changed_state(&app).effective_band_focus(),
        srectl::views::changed_view::TriageBandFocus::Timeline
    );
    press(&mut app, ch('t')).await;
    assert_eq!(
        changed_state(&app).effective_band_focus(),
        srectl::views::changed_view::TriageBandFocus::Incidents
    );
}

#[tokio::test]
async fn changed_view_status_bar_keeps_only_app_wide_keys() {
    let settings = common::env::isolate_settings();
    let (mut app, _rx) = changed_app_with_report(&settings).await;

    let screen = common::render_app(&mut app, 200, 50);
    let status = screen
        .lines()
        .rev()
        .find(|l| l.contains("<:>"))
        .expect("a status bar with hints");
    assert!(status.contains("<:> Cmd"), "{status}");
    assert!(status.contains("<?> Help"), "{status}");
    assert!(status.contains("<Esc> Back"), "{status}");
    for gone in [
        "<j/k>", "<l>", "<y>", "<s>", "<a>", "<Enter>", "<f>", "<Tab>",
    ] {
        assert!(
            !status.contains(gone),
            "{gone} belongs to the view, not the status bar: {status}"
        );
    }
}

#[tokio::test]
async fn node_inspector_press_b_jumps_to_bgp_dashboard() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    app.open_node_inspector("node-1".to_string());
    assert!(matches!(app.active_view, ActiveView::NodeInspector(_)));

    // Press 'b' -> navigates to BgpPeers
    press(&mut app, ch('b')).await;
    assert!(matches!(app.active_view, ActiveView::Bgp(_)));
}

#[tokio::test]
async fn tui_config_hub_dialog_left_right_cursor_and_paste() {
    let mut env = common::env::lock();
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("tui.json");
    env.set("SRECTL_CONFIG_PATH", &cfg_path);

    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    // Navigate to :config
    common::type_str(&mut app, ":config").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.active_view, ActiveView::TuiConfig(_)));

    // Select Hub Context field
    if let ActiveView::TuiConfig(ref mut cfg) = app.active_view {
        cfg.selected_field = srectl::views::tui_config_view::FIELD_ARGO_HUB_CONTEXT;
    }

    // Press 'e' to start editing
    press(&mut app, ch('e')).await;
    if let ActiveView::TuiConfig(ref cfg) = app.active_view {
        assert!(cfg.is_editing);
    }

    // Type "hub-prod"
    common::type_str(&mut app, "hub-prod").await;
    if let ActiveView::TuiConfig(ref cfg) = app.active_view {
        assert_eq!(cfg.edit_buffer, "hub-prod");
        assert_eq!(cfg.cursor_pos(), 8);
    }

    // Press Left arrow 4 times (cursor should be before "-prod", at pos 4)
    press(&mut app, key(KeyCode::Left)).await;
    press(&mut app, key(KeyCode::Left)).await;
    press(&mut app, key(KeyCode::Left)).await;
    press(&mut app, key(KeyCode::Left)).await;
    if let ActiveView::TuiConfig(ref cfg) = app.active_view {
        assert_eq!(cfg.cursor_pos(), 4);
    }

    // Type "-mgmt" in the middle
    common::type_str(&mut app, "-mgmt").await;
    if let ActiveView::TuiConfig(ref cfg) = app.active_view {
        assert_eq!(cfg.edit_buffer, "hub--mgmtprod");
        assert_eq!(cfg.cursor_pos(), 9);
    }

    // Press Left arrow 5 times, then Delete 1 time (to delete the extra '-')
    for _ in 0..5 {
        press(&mut app, key(KeyCode::Left)).await;
    }
    press(&mut app, key(KeyCode::Delete)).await;
    if let ActiveView::TuiConfig(ref cfg) = app.active_view {
        assert_eq!(cfg.edit_buffer, "hub-mgmtprod");
    }

    // Press End, then Left 4 times, then insert '-' so it becomes "hub-mgmt-prod"
    press(&mut app, key(KeyCode::End)).await;
    for _ in 0..4 {
        press(&mut app, key(KeyCode::Left)).await;
    }
    press(&mut app, ch('-')).await;
    if let ActiveView::TuiConfig(ref cfg) = app.active_view {
        assert_eq!(cfg.edit_buffer, "hub-mgmt-prod");
    }

    // Test bracketed paste on TuiConfig edit mode
    app.handle_paste("/custom/path/kubeconfig".to_string());
    if let ActiveView::TuiConfig(ref cfg) = app.active_view {
        assert!(cfg.edit_buffer.contains("/custom/path/kubeconfig"));
    }

    // Save with Enter
    press(&mut app, key(KeyCode::Enter)).await;
    if let ActiveView::TuiConfig(ref cfg) = app.active_view {
        assert!(!cfg.is_editing);
    }
    assert!(app.tui_config.argo_hub_context.is_some());
}

#[tokio::test]
async fn argo_detail_view_managed_resources_enter_opens_describe_and_esc_returns() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    let mut state = srectl::views::argo_detail_view::ArgoDetailViewState::new(
        "my-app".to_string(),
        "argocd".to_string(),
        None,
    );

    let mut app_data = srelens_kube::argo::ArgoApplication::from_json(&serde_json::json!({
        "metadata": { "name": "my-app", "namespace": "argocd" }
    }));
    app_data.resources = vec![
        srelens_kube::argo::ArgoResourceItem {
            group: "apps".to_string(),
            version: "v1".to_string(),
            kind: "Deployment".to_string(),
            namespace: "trv-data-apps".to_string(),
            name: "data-cards-ui-app".to_string(),
            status: "Synced".to_string(),
            health: "Healthy".to_string(),
            message: String::new(),
            hook: None,
        },
        srelens_kube::argo::ArgoResourceItem {
            group: "".to_string(),
            version: "v1".to_string(),
            kind: "Service".to_string(),
            namespace: "trv-data-apps".to_string(),
            name: "data-cards-ui".to_string(),
            status: "Synced".to_string(),
            health: "Healthy".to_string(),
            message: String::new(),
            hook: None,
        },
    ];
    state.set_application(app_data);
    state.active_tab = srectl::views::argo_detail_view::ArgoDetailTab::ManagedResources;

    // Verify selected_resource helper
    assert_eq!(state.selected_resource().unwrap().name, "data-cards-ui-app");
    assert_eq!(state.selected_resource().unwrap().kind, "Deployment");

    app.active_view = ActiveView::ArgoDetail(state);

    // Press Enter to open describe view
    press(&mut app, key(KeyCode::Enter)).await;
    match &app.active_view {
        ActiveView::Describe(desc) => {
            assert_eq!(desc.resource_name, "data-cards-ui-app");
            assert_eq!(desc.resource_kind, "Deployment");
            assert_eq!(desc.namespace.as_deref(), Some("trv-data-apps"));
        }
        other => panic!(
            "expected Describe view, got {:?}",
            std::mem::discriminant(other)
        ),
    }

    // Press Esc to return to ArgoDetail
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::ArgoDetail(_)));

    // Select second item ('j')
    press(&mut app, ch('j')).await;
    if let ActiveView::ArgoDetail(ref detail) = app.active_view {
        assert_eq!(detail.selected_resource().unwrap().name, "data-cards-ui");
        assert_eq!(detail.selected_resource().unwrap().kind, "Service");
    }

    // Press 'd' to open describe view
    press(&mut app, ch('d')).await;
    match &app.active_view {
        ActiveView::Describe(desc) => {
            assert_eq!(desc.resource_name, "data-cards-ui");
            assert_eq!(desc.resource_kind, "Service");
        }
        _ => panic!("expected Describe view"),
    }

    // Press Esc to return
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::ArgoDetail(_)));

    // Press 'y' to open YAML view
    press(&mut app, ch('y')).await;
    match &app.active_view {
        ActiveView::Yaml(yaml) => {
            assert_eq!(yaml.resource_name, "data-cards-ui");
            assert_eq!(yaml.resource_kind, "Service");
        }
        _ => panic!("expected Yaml view"),
    }

    // Press Esc to return
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::ArgoDetail(_)));
}

#[tokio::test]
async fn argo_detail_revision_history_renders_long_path_without_truncation() {
    let mut state = srectl::views::argo_detail_view::ArgoDetailViewState::new(
        "my-app".to_string(),
        "argocd".to_string(),
        None,
    );

    let long_path = "kubernetes/manifests/prod/europe-dus1/datacards/deploy";
    let mut app_data = srelens_kube::argo::ArgoApplication::from_json(&serde_json::json!({
        "metadata": { "name": "my-app", "namespace": "argocd" }
    }));
    app_data.sync_history = vec![srelens_kube::argo::ArgoSyncHistoryItem {
        id: 1,
        revision: "32945947352e".to_string(),
        deployed_at: "2026-07-08T16:13:05Z".to_string(),
        repo_url: "https://github.com/trivago/gcp-data-cards-webapp.git".to_string(),
        path: long_path.to_string(),
        ..Default::default()
    }];
    state.set_application(app_data);
    state.active_tab = srectl::views::argo_detail_view::ArgoDetailTab::RevisionHistory;

    let text = common::render_text(180, 25, |f| {
        srectl::views::argo_detail_view::render_argo_detail_view(f, f.area(), &state);
    });

    assert!(
        text.contains(long_path),
        "rendered text should contain the full path without truncation, got:\n{}",
        text
    );
    assert!(text.contains("32945947352e"));
    assert!(text.contains("gcp-data-cards-webapp.git"));
}

#[tokio::test]
async fn argo_detail_managed_resources_renders_long_kind_without_truncation() {
    let mut state = srectl::views::argo_detail_view::ArgoDetailViewState::new(
        "my-app".to_string(),
        "argocd".to_string(),
        None,
    );

    let mut app_data = srelens_kube::argo::ArgoApplication::from_json(&serde_json::json!({
        "metadata": { "name": "my-app", "namespace": "argocd" }
    }));
    app_data.resources = vec![srelens_kube::argo::ArgoResourceItem {
        group: "policy".to_string(),
        version: "v1".to_string(),
        kind: "PodDisruptionBudget".to_string(),
        namespace: "agentgateway-production-namespace".to_string(),
        name: "dcr-shim-default-super-long-name".to_string(),
        status: "Synced".to_string(),
        health: "Healthy".to_string(),
        message: String::new(),
        hook: None,
    }];
    state.set_application(app_data);
    state.active_tab = srectl::views::argo_detail_view::ArgoDetailTab::ManagedResources;

    let text = common::render_text(180, 25, |f| {
        srectl::views::argo_detail_view::render_argo_detail_view(f, f.area(), &state);
    });

    assert!(
        text.contains("PodDisruptionBudget"),
        "rendered text must contain full 'PodDisruptionBudget' without cut, got:\n{}",
        text
    );
    assert!(
        text.contains("agentgateway-production-namespace"),
        "rendered text must contain full namespace without cut, got:\n{}",
        text
    );
    assert!(
        text.contains("dcr-shim-default-super-long-name"),
        "rendered text must contain full resource name without cut, got:\n{}",
        text
    );
}

#[tokio::test]
async fn argo_view_x_opens_action_palette_with_ai_diagnose_and_actions() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    let mut argo_state = srectl::views::argo_view::ArgoViewState::new();
    let app_json = serde_json::json!({
        "metadata": {
            "name": "payment-processor",
            "namespace": "argocd",
            "creationTimestamp": "2026-05-10T10:00:00Z"
        },
        "spec": {
            "project": "fintech-prod",
            "source": {
                "repoURL": "https://github.com/myorg/payment-service.git",
                "targetRevision": "main",
                "path": "deploy/k8s"
            },
            "destination": {
                "name": "prod-dus1-k8s",
                "namespace": "payments"
            },
            "syncPolicy": {
                "automated": {
                    "prune": false,
                    "selfHeal": true
                }
            }
        },
        "status": {
            "sync": {
                "status": "OutOfSync",
                "revision": "abc1234"
            },
            "health": {
                "status": "Progressing",
                "message": "Deployment payments/payment-api has 1/3 replicas available"
            },
            "operationState": {
                "phase": "Running",
                "message": "Sync operation in progress: applying Deployment/payment-api"
            },
            "resources": [
                {
                    "group": "apps",
                    "version": "v1",
                    "kind": "Deployment",
                    "namespace": "payments",
                    "name": "payment-api",
                    "status": "OutOfSync",
                    "health": { "status": "Progressing", "message": "Waiting for rollout to finish: 1 of 3 updated replicas are available..." }
                }
            ]
        }
    });

    let app_obj = srelens_kube::argo::ArgoApplication::from_json(&app_json);
    argo_state.set_applications(vec![app_obj.clone()], vec![app_obj], false, None);
    app.active_view = ActiveView::Argo(argo_state);

    // Press 'x' on the selected application
    press(&mut app, ch('x')).await;

    // Verify ActionPalette modal is open for this application
    match &app.modal {
        Some(Modal::ActionPalette {
            resource_kind,
            resource_name,
            namespace,
            actions,
            ..
        }) => {
            assert_eq!(resource_kind, "Application");
            assert_eq!(resource_name, "payment-processor");
            assert_eq!(namespace.as_deref(), Some("argocd"));

            // Check actions
            let action_ids: Vec<_> = actions.iter().map(|a| a.id).collect();
            assert!(action_ids.contains(&srectl::ui::dialogs::QuickActionId::AskAi));
            assert!(
                action_ids.contains(&srectl::ui::dialogs::QuickActionId::PlaybookArgoProgressing)
            );
            assert!(action_ids.contains(&srectl::ui::dialogs::QuickActionId::ArgoSync));
            assert!(action_ids.contains(&srectl::ui::dialogs::QuickActionId::ArgoRefresh));
            assert!(action_ids.contains(&srectl::ui::dialogs::QuickActionId::ArgoOpenGit));
        }
        other => panic!("expected ActionPalette modal, got {:?}", other),
    }

    // Execute first action: AskAi
    app.execute_action_palette().await;

    // Verify view changed to Assistant with rich context in input
    match &app.active_view {
        ActiveView::Assistant => {
            assert!(
                app.assistant_state.input.contains("payment-processor"),
                "input must contain app name"
            );
            assert!(
                app.assistant_state.input.contains("OutOfSync"),
                "input must contain sync status"
            );
            assert!(
                app.assistant_state.input.contains("Progressing"),
                "input must contain health status"
            );
            assert!(
                app.assistant_state.input.contains("prod-dus1-k8s"),
                "input must contain destination"
            );
        }
        other => panic!(
            "expected Assistant view, got {:?}",
            std::mem::discriminant(other)
        ),
    }
}

#[tokio::test]
async fn argo_view_x_playbook_argo_progressing_seeds_assistant() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    let mut argo_state = srectl::views::argo_view::ArgoViewState::new();
    let app_json = serde_json::json!({
        "metadata": {
            "name": "cart-checkout",
            "namespace": "argocd"
        },
        "spec": {
            "project": "ecommerce",
            "destination": {
                "name": "prod-cluster-east",
                "namespace": "shop"
            }
        },
        "status": {
            "sync": { "status": "Synced" },
            "health": { "status": "Degraded", "message": "CrashLoopBackOff in pod cart-checkout-7df84" }
        }
    });

    let app_obj = srelens_kube::argo::ArgoApplication::from_json(&app_json);
    argo_state.set_applications(vec![app_obj.clone()], vec![app_obj], false, None);
    app.active_view = ActiveView::Argo(argo_state);

    // Press 'x' to open ActionPalette
    press(&mut app, ch('x')).await;

    // Select second item: PlaybookArgoProgressing
    if let Some(Modal::ActionPalette {
        ref mut selected_idx,
        ..
    }) = app.modal
    {
        *selected_idx = 1; // PlaybookArgoProgressing
    }

    // Execute action
    app.execute_action_palette().await;

    // Verify view changed to Assistant with /argo command
    match &app.active_view {
        ActiveView::Assistant => {
            assert!(
                app.assistant_state.input.starts_with("/argo cart-checkout"),
                "prompt must begin with /argo slash command, got: {}",
                app.assistant_state.input
            );
            assert!(
                app.assistant_state.input.contains("Degraded"),
                "prompt must contain health state"
            );
        }
        _ => panic!("expected Assistant view"),
    }
}

#[tokio::test]
async fn argo_detail_view_x_opens_action_palette_for_resource_and_app() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    let mut state = srectl::views::argo_detail_view::ArgoDetailViewState::new(
        "auth-service".to_string(),
        "argocd".to_string(),
        None,
    );

    let mut app_data = srelens_kube::argo::ArgoApplication::from_json(&serde_json::json!({
        "metadata": { "name": "auth-service", "namespace": "argocd" }
    }));
    app_data.resources = vec![srelens_kube::argo::ArgoResourceItem {
        group: "apps".to_string(),
        version: "v1".to_string(),
        kind: "StatefulSet".to_string(),
        namespace: "auth-prod".to_string(),
        name: "auth-redis".to_string(),
        status: "Synced".to_string(),
        health: "Healthy".to_string(),
        message: String::new(),
        hook: None,
    }];
    state.set_application(app_data);
    state.active_tab = srectl::views::argo_detail_view::ArgoDetailTab::ManagedResources;

    app.active_view = ActiveView::ArgoDetail(state);

    // On ManagedResources tab with resource selected: 'x' opens palette for StatefulSet
    press(&mut app, ch('x')).await;
    match &app.modal {
        Some(Modal::ActionPalette {
            resource_kind,
            resource_name,
            namespace,
            ..
        }) => {
            assert_eq!(resource_kind, "StatefulSet");
            assert_eq!(resource_name, "auth-redis");
            assert_eq!(namespace.as_deref(), Some("auth-prod"));
        }
        other => panic!(
            "expected ActionPalette modal for StatefulSet, got {:?}",
            other
        ),
    }

    // Dismiss modal
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());

    // Switch to Overview tab ('1')
    press(&mut app, ch('1')).await;

    // Press 'x' on Overview tab: opens palette for Application
    press(&mut app, ch('x')).await;
    match &app.modal {
        Some(Modal::ActionPalette {
            resource_kind,
            resource_name,
            namespace,
            ..
        }) => {
            assert_eq!(resource_kind, "Application");
            assert_eq!(resource_name, "auth-service");
            assert_eq!(namespace.as_deref(), Some("argocd"));
        }
        other => panic!(
            "expected ActionPalette modal for Application, got {:?}",
            other
        ),
    }
}

#[tokio::test]
async fn argo_view_column_prioritization_and_no_clipping() {
    let mut argo_state = srectl::views::argo_view::ArgoViewState::new();
    argo_state.is_remote_hub = true;

    let app_json = serde_json::json!({
        "metadata": {
            "name": "super-long-mission-critical-application-gateway",
            "namespace": "argocd",
            "creationTimestamp": "2026-05-10T10:00:00Z"
        },
        "spec": {
            "project": "global-infrastructure",
            "source": {
                "repoURL": "https://github.com/myorg/giant-monorepo.git",
                "targetRevision": "feature/refactor-v2-production-stable-branch",
                "path": "kubernetes/deployments/production/clusters/europe-west1/gateways/app"
            },
            "destination": {
                "name": "gke-production-cluster-eu-west1-prod-01",
                "namespace": "enterprise-gateway-production-namespace"
            }
        },
        "status": {
            "sync": { "status": "Synced" },
            "health": { "status": "Healthy" }
        }
    });

    let app_obj = srelens_kube::argo::ArgoApplication::from_json(&app_json);
    argo_state.set_applications(
        vec![app_obj.clone()],
        vec![app_obj],
        true,
        Some("hub-cluster".to_string()),
    );

    // Render in a 180-column terminal (constrained width for these long strings: 152 primary vs 185 all)
    let text = common::render_text(180, 25, |f| {
        srectl::views::argo_view::render_argo_view(f, f.area(), &argo_state);
    });

    // Primary identifying columns MUST NOT be clipped!
    assert!(
        text.contains("gke-production-cluster-eu-west1-prod-01"),
        "DEST CLUSTER must be shown in full without cut, got:\n{}",
        text
    );
    assert!(
        text.contains("enterprise-gateway-production-namespace"),
        "DEST NS must be shown in full without cut, got:\n{}",
        text
    );
    assert!(
        text.contains("super-long-mission-critical-application-gateway"),
        "APPLICATION name must be shown in full without cut, got:\n{}",
        text
    );
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Renders the argo view, asserts its header shows `[{prefix}as of <age> ago]`
/// and returns the text. The view reads the wall clock itself, so an exact age
/// races the clock (#895): accept every age between the clock reads either
/// side of the render.
fn assert_argo_age_tag(state: &srectl::views::argo_view::ArgoViewState, prefix: &str) -> String {
    let fetched_at = state.fetched_at.expect("fetched_at is set");
    let before = unix_now();
    let text = common::render_text(160, 25, |f| {
        srectl::views::argo_view::render_argo_view(f, f.area(), state);
    });
    let ages: Vec<String> = (before..=unix_now())
        .map(|now| srelens_kube::format_age(now.saturating_sub(fetched_at) as i64))
        .collect();
    assert!(
        ages.iter()
            .any(|age| text.contains(&format!("[{prefix}as of {age} ago]"))),
        "header must show [{prefix}as of {ages:?} ago], got:\n{text}"
    );
    text
}

#[tokio::test]
async fn argo_view_renders_header_with_age_tag_and_hub_spoke_filtering() {
    let mut argo_state = srectl::views::argo_view::ArgoViewState::new();
    argo_state.fetched_at = Some(unix_now() - 30); // 30s ago

    // 1. Remote hub with spoke filter
    argo_state.set_applications(vec![], vec![], true, Some("tools".to_string()));
    let text = assert_argo_age_tag(&argo_state, "Hub: tools · Spoke Filtered, ");
    assert!(!text.contains("View All Hub Apps"));
    assert!(!text.contains("Hard refresh"));

    // 2. Remote hub with all hub apps
    argo_state.show_all_hub_apps = true;
    assert_argo_age_tag(&argo_state, "Hub: tools · All Hub Apps, ");

    // 3. Local argo cluster (not remote hub): no Hub: prefix
    argo_state.is_remote_hub = false;
    argo_state.hub_context_name = None;
    assert_argo_age_tag(&argo_state, "");
}

#[test]
fn open_browser_url_runs_the_browser_env_command_on_the_url() {
    // $BROWSER names a program that cannot exist, so the spawn fails and no
    // browser opens. The quoted form also exercises the shlex split.
    let mut env = common::env::lock();
    env.set("BROWSER", "\"srelens-no-such-browser-0x380\" --new-tab");
    let result = srectl::app::open_browser_url("https://example.invalid/srelens-896");
    drop(env);
    let err = result.expect_err("a nonexistent browser cannot be spawned");
    assert!(
        err.starts_with(
            "Failed to open https://example.invalid/srelens-896 with \
             '\"srelens-no-such-browser-0x380\" --new-tab':"
        ),
        "{err}"
    );
}

#[test]
fn browser_env_command_passes_the_options_then_the_url() {
    // Built, never spawned: the program, its options and the URL arrive as
    // separate arguments.
    let cmd = srectl::app::browser_env_command(
        "\"srelens-no-such-browser-0x380\" --new-tab",
        "https://example.invalid/srelens-896",
    )
    .expect("a non-empty $BROWSER is a command");
    assert_eq!(cmd.get_program(), "srelens-no-such-browser-0x380");
    let args: Vec<_> = cmd.get_args().collect();
    assert_eq!(args, ["--new-tab", "https://example.invalid/srelens-896"]);
    assert!(srectl::app::browser_env_command("  ", "https://example.invalid").is_none());
}

#[tokio::test]
async fn argo_view_key_bindings_and_actions() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    let app1 = srelens_kube::argo::ArgoApplication::from_json(&serde_json::json!({
        "metadata": { "name": "app-one", "namespace": "argocd" },
        "spec": {
            "source": { "repoURL": "https://github.com/example/repo" },
            "destination": { "name": "prod", "namespace": "default" }
        },
        "status": {
            "sync": { "status": "Synced" },
            "health": { "status": "Healthy" }
        }
    }));
    let app2 = srelens_kube::argo::ArgoApplication::from_json(&serde_json::json!({
        "metadata": { "name": "app-two", "namespace": "argocd" },
        "spec": {
            "source": { "repoURL": "" },
            "destination": { "name": "staging", "namespace": "default" }
        },
        "status": {
            "sync": { "status": "OutOfSync" },
            "health": { "status": "Progressing" }
        }
    }));

    let mut argo_state = srectl::views::argo_view::ArgoViewState::new();
    argo_state.set_applications(
        vec![app1.clone(), app2.clone()],
        vec![app1.clone(), app2.clone()],
        true,
        Some("hub-cluster".to_string()),
    );
    app.active_view = ActiveView::Argo(argo_state);

    // 1. Navigation down and up (Down/j, Up/k)
    press(&mut app, ch('j')).await;
    if let ActiveView::Argo(ref a) = app.active_view {
        assert_eq!(a.selected_idx, 1);
        assert_eq!(
            a.selected_application().map(|a| a.name.as_str()),
            Some("app-two")
        );
    }
    press(&mut app, ch('k')).await;
    if let ActiveView::Argo(ref a) = app.active_view {
        assert_eq!(a.selected_idx, 0);
        assert_eq!(
            a.selected_application().map(|a| a.name.as_str()),
            Some("app-one")
        );
    }

    // 2. Hub view toggle ('a')
    press(&mut app, ch('a')).await;
    assert!(
        toast(&app).contains("Showing all Hub cluster applications")
            || toast(&app).contains("Showing spoke cluster")
    );
    press(&mut app, ch('a')).await;

    // 3. Sync modal ('s' - non-destructive)
    press(&mut app, ch('s')).await;
    assert!(matches!(
        app.modal,
        Some(Modal::Confirm {
            is_destructive: false,
            ..
        })
    ));
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());

    // 4. Sync with Prune modal ('S' - destructive)
    press(&mut app, ch('S')).await;
    assert!(matches!(
        app.modal,
        Some(Modal::Confirm {
            is_destructive: true,
            ..
        })
    ));
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());

    // 5. Toggle Auto-Sync modal ('p')
    press(&mut app, ch('p')).await;
    assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());

    // 6. Hard refresh ('R')
    press(&mut app, ch('R')).await;
    assert!(toast(&app).contains("Triggering hard refresh"));

    // 7. Refresh ('r')
    press(&mut app, ch('r')).await;
    assert!(toast(&app).contains("Refreshing ArgoCD applications"));

    // 8. Open Git repo ('g') - app1 has repo_url configured. The settings
    // guard's $BROWSER cannot exist, so the repo is tried but never opened.
    press(&mut app, ch('g')).await;
    let want = format!(
        "Could not open browser: Failed to open https://github.com/example/repo with '{}':",
        common::env::NO_BROWSER
    );
    assert!(toast(&app).starts_with(&want), "{}", toast(&app));

    // 9. Config view ('c')
    press(&mut app, ch('c')).await;
    assert!(matches!(app.active_view, ActiveView::TuiConfig(_)));
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.active_view, ActiveView::Argo(_)));

    // 10. Open detail view (Enter)
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(matches!(app.active_view, ActiveView::ArgoDetail(_)));
}

#[tokio::test]
async fn argo_detail_view_key_navigation_and_actions() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    let mut state = srectl::views::argo_detail_view::ArgoDetailViewState::new(
        "payment-service".to_string(),
        "argocd".to_string(),
        Some("hub-ctx".to_string()),
    );

    let mut app_data = srelens_kube::argo::ArgoApplication::from_json(&serde_json::json!({
        "metadata": { "name": "payment-service", "namespace": "argocd" },
        "spec": {
            "source": { "repoURL": "https://github.com/example/payments" },
            "destination": { "name": "prod", "namespace": "payments" }
        },
        "status": {
            "sync": { "status": "Synced" },
            "health": { "status": "Healthy" }
        }
    }));
    app_data.resources = vec![
        srelens_kube::argo::ArgoResourceItem {
            group: "apps".to_string(),
            version: "v1".to_string(),
            kind: "Deployment".to_string(),
            namespace: "payments".to_string(),
            name: "payment-api".to_string(),
            status: "Synced".to_string(),
            health: "Healthy".to_string(),
            message: String::new(),
            hook: None,
        },
        srelens_kube::argo::ArgoResourceItem {
            group: "".to_string(),
            version: "v1".to_string(),
            kind: "Service".to_string(),
            namespace: "payments".to_string(),
            name: "payment-api-svc".to_string(),
            status: "Synced".to_string(),
            health: "Healthy".to_string(),
            message: String::new(),
            hook: None,
        },
    ];
    state.set_application(app_data);
    app.active_view = ActiveView::ArgoDetail(state);

    // 1. Direct tab switching (1, 2, 3, 4)
    press(&mut app, ch('2')).await;
    if let ActiveView::ArgoDetail(ref d) = app.active_view {
        assert_eq!(
            d.active_tab,
            srectl::views::argo_detail_view::ArgoDetailTab::ManagedResources
        );
    }
    press(&mut app, ch('3')).await;
    if let ActiveView::ArgoDetail(ref d) = app.active_view {
        assert_eq!(
            d.active_tab,
            srectl::views::argo_detail_view::ArgoDetailTab::Drift
        );
    }
    press(&mut app, ch('4')).await;
    if let ActiveView::ArgoDetail(ref d) = app.active_view {
        assert_eq!(
            d.active_tab,
            srectl::views::argo_detail_view::ArgoDetailTab::RevisionHistory
        );
    }
    press(&mut app, ch('1')).await;
    if let ActiveView::ArgoDetail(ref d) = app.active_view {
        assert_eq!(
            d.active_tab,
            srectl::views::argo_detail_view::ArgoDetailTab::Overview
        );
    }

    // 2. Tab cycling (Tab, BackTab, l, h)
    press(&mut app, key(KeyCode::Tab)).await;
    if let ActiveView::ArgoDetail(ref d) = app.active_view {
        assert_eq!(
            d.active_tab,
            srectl::views::argo_detail_view::ArgoDetailTab::ManagedResources
        );
    }
    press(&mut app, key(KeyCode::BackTab)).await;
    if let ActiveView::ArgoDetail(ref d) = app.active_view {
        assert_eq!(
            d.active_tab,
            srectl::views::argo_detail_view::ArgoDetailTab::Overview
        );
    }
    press(&mut app, ch('l')).await;
    if let ActiveView::ArgoDetail(ref d) = app.active_view {
        assert_eq!(
            d.active_tab,
            srectl::views::argo_detail_view::ArgoDetailTab::ManagedResources
        );
    }
    press(&mut app, ch('h')).await;
    if let ActiveView::ArgoDetail(ref d) = app.active_view {
        assert_eq!(
            d.active_tab,
            srectl::views::argo_detail_view::ArgoDetailTab::Overview
        );
    }

    // Switch to ManagedResources to test row selection
    press(&mut app, ch('2')).await;
    press(&mut app, ch('j')).await;
    if let ActiveView::ArgoDetail(ref d) = app.active_view {
        assert_eq!(d.selected_resource_idx, 1);
    }
    press(&mut app, ch('k')).await;
    if let ActiveView::ArgoDetail(ref d) = app.active_view {
        assert_eq!(d.selected_resource_idx, 0);
    }

    // 3. Modals and action triggers
    press(&mut app, ch('s')).await;
    assert!(matches!(
        app.modal,
        Some(Modal::Confirm {
            is_destructive: false,
            ..
        })
    ));
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('S')).await;
    assert!(matches!(
        app.modal,
        Some(Modal::Confirm {
            is_destructive: true,
            ..
        })
    ));
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('p')).await;
    assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
    press(&mut app, key(KeyCode::Esc)).await;

    press(&mut app, ch('R')).await;
    assert!(toast(&app).contains("Triggering hard refresh"));

    press(&mut app, ch('r')).await;
    assert!(toast(&app).contains("Refreshing application details"));

    press(&mut app, ch('c')).await;
    assert!(toast(&app).contains("Copied deep link"));

    press(&mut app, ch('g')).await;
    let want = format!(
        "Could not open browser: Failed to open https://github.com/example/payments with '{}':",
        common::env::NO_BROWSER
    );
    assert!(toast(&app).starts_with(&want), "{}", toast(&app));

    // 4. Exit detail view via 'q'
    press(&mut app, ch('q')).await;
    assert!(
        matches!(app.active_view, ActiveView::Argo(_))
            || matches!(app.active_view, ActiveView::Table(_))
    );
}

#[tokio::test]
async fn argo_modal_confirm_and_action_results() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    // 1. Sync confirm execution
    app.execute_modal_confirm(
        "argo_sync:{\"ctx\":\"prod-cluster\",\"ns\":\"argocd\",\"name\":\"billing-service\",\"uid\":\"u-1\",\"resource_version\":\"7\",\"prune\":false,\"dry_run\":false}".to_string(),
    )
    .await;
    assert!(toast(&app).contains("Triggering sync for 'billing-service'"));

    // 2. Toggle auto-sync confirm execution (enable: true)
    app.execute_modal_confirm(
        "argo_toggle_auto:{\"ctx\":\"prod-cluster\",\"ns\":\"argocd\",\"name\":\"billing-service\",\"uid\":\"u-1\",\"resource_version\":\"7\",\"enable\":true}".to_string(),
    )
    .await;
    assert!(toast(&app).contains("Enabling auto-sync for 'billing-service'"));

    // 3. Toggle auto-sync confirm execution (enable: false)
    app.execute_modal_confirm(
        "argo_toggle_auto:{\"ctx\":\"prod-cluster\",\"ns\":\"argocd\",\"name\":\"billing-service\",\"uid\":\"u-1\",\"resource_version\":\"7\",\"enable\":false}".to_string(),
    )
    .await;
    assert!(toast(&app).contains("Pausing auto-sync for 'billing-service'"));

    // 4. Action result handling (Success)
    app.handle_argo_action_result(
        "Sync 'billing-service'",
        Ok("Sync operation queued".to_string()),
    );
    assert!(toast(&app).contains("✓ Sync operation queued"));

    // 5. Action result handling (Failure)
    app.handle_argo_action_result(
        "Sync 'billing-service'",
        Err("connection refused".to_string()),
    );
    assert!(toast(&app).contains("⚠ Sync 'billing-service' failed: connection refused"));
}

/// An Argo view listing one Application with a known uid and resourceVersion.
fn argo_view_with_reviewed_app(namespace: &str, name: &str) -> ActiveView {
    let listed = srelens_kube::argo::ArgoApplication::from_json(&json!({
        "metadata": {
            "name": name,
            "namespace": namespace,
            "uid": "uid-as-listed",
            "resourceVersion": "4242",
        },
        "spec": {"project": "default", "destination": {"name": "in-cluster"}},
        "status": {"sync": {"status": "OutOfSync"}, "health": {"status": "Healthy"}}
    }));
    let mut state = srectl::views::argo_view::ArgoViewState::new();
    state.set_applications(vec![listed.clone()], vec![listed], false, None);
    ActiveView::Argo(state)
}

fn confirm_payload(app: &App, prefix: &str) -> Value {
    match &app.modal {
        Some(Modal::Confirm { action_name, .. }) => serde_json::from_str(
            action_name
                .strip_prefix(prefix)
                .unwrap_or_else(|| panic!("expected {prefix}, got {action_name}")),
        )
        .unwrap(),
        other => panic!("expected a {prefix} confirmation, got {other:?}"),
    }
}

#[tokio::test]
async fn argo_confirmations_carry_the_listed_applications_uid_and_resource_version() {
    let _settings = common::env::isolate_settings();
    // #620: the confirmation named the Application by namespace and name only,
    // so one deleted and recreated while the dialog was open received the
    // confirmed write. Every Argo write confirmation now carries the listed
    // object's identity and version, for the write to be pinned to.
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;
    app.active_view = argo_view_with_reviewed_app("team", "billing");

    for (key, prefix, field, value) in [
        (ch('s'), "argo_sync:", "prune", json!(false)),
        (
            shift(KeyCode::Char('S')),
            "argo_sync:",
            "prune",
            json!(true),
        ),
        (ch('p'), "argo_toggle_auto:", "enable", json!(true)),
    ] {
        press(&mut app, key).await;
        let payload = confirm_payload(&app, prefix);
        assert_eq!(payload["ns"], "team", "{prefix}");
        assert_eq!(payload["name"], "billing", "{prefix}");
        assert_eq!(payload["uid"], "uid-as-listed", "{prefix}");
        assert_eq!(payload["resource_version"], "4242", "{prefix}");
        assert_eq!(payload[field], value, "{prefix}");
        app.modal = None;
    }

    // The action palette's Sync is pinned the same way.
    press(&mut app, ch('x')).await;
    if let Some(Modal::ActionPalette {
        actions,
        selected_idx,
        ..
    }) = &mut app.modal
    {
        *selected_idx = actions
            .iter()
            .position(|a| a.id == srectl::ui::dialogs::QuickActionId::ArgoSync)
            .expect("the palette offers Sync");
    } else {
        panic!("expected the action palette, got {:?}", app.modal);
    }
    app.execute_action_palette().await;
    let payload = confirm_payload(&app, "argo_sync:");
    assert_eq!(payload["uid"], "uid-as-listed");
    assert_eq!(payload["resource_version"], "4242");
    assert_eq!(payload["prune"], false);
}

#[tokio::test]
async fn palette_sync_of_an_application_no_longer_listed_is_refused() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;
    app.active_view = argo_view_with_reviewed_app("team", "billing");
    press(&mut app, ch('x')).await;
    if let Some(Modal::ActionPalette {
        actions,
        selected_idx,
        ..
    }) = &mut app.modal
    {
        *selected_idx = actions
            .iter()
            .position(|a| a.id == srectl::ui::dialogs::QuickActionId::ArgoSync)
            .unwrap();
    }
    // The list refreshed while the palette was open and the Application went.
    app.active_view = argo_view_with_reviewed_app("team", "other");

    app.execute_action_palette().await;
    assert!(
        app.modal.is_none(),
        "no confirmation without a reviewed object"
    );
    assert!(
        toast(&app).contains("Cannot sync 'team/billing'"),
        "{}",
        toast(&app)
    );
}

#[tokio::test]
async fn argo_writes_without_a_reviewed_identity_are_refused() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    for (action, expected) in [
        (
            r#"argo_sync:{"ctx":"prod","ns":"argocd","name":"billing","prune":true,"dry_run":false}"#,
            "⚠ Sync 'billing' failed: the Application's reviewed identity is unknown",
        ),
        (
            r#"argo_sync:{"ctx":"prod","ns":"argocd","name":"billing","uid":"u","prune":true,"dry_run":false}"#,
            "⚠ Sync 'billing' failed: the Application's reviewed identity is unknown",
        ),
        (
            r#"argo_toggle_auto:{"ctx":"prod","ns":"argocd","name":"billing","resource_version":"7","enable":false}"#,
            "⚠ Pause Auto-Sync for 'billing' failed: the Application's reviewed identity is unknown",
        ),
    ] {
        app.execute_modal_confirm(action.to_string()).await;
        assert!(toast(&app).contains(expected), "{action}: {}", toast(&app));
    }

    // The old colon-separated form cannot carry an identity and is not acted on.
    app.toast = None;
    app.execute_modal_confirm("argo_sync:prod:argocd:billing:true:false".to_string())
        .await;
    app.execute_modal_confirm("argo_toggle_auto:prod:argocd:billing:false".to_string())
        .await;
    assert!(app.toast.is_none(), "{}", toast(&app));
}

#[tokio::test]
async fn a_write_refused_as_stale_reloads_the_applications() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;
    app.active_view = argo_view_with_reviewed_app("team", "billing");

    app.handle_argo_action_result("Sync 'billing'", Err("connection refused".to_string()));
    assert!(!app.argo_refreshing, "an unrelated failure reloads nothing");
    // A proxy's plain-text 404 is an endpoint failure, not a gone Application.
    app.handle_argo_action_result(
        "Sync 'billing'",
        Err("Failed to trigger sync for 'team/billing': ApiError: 404 page not found: Failed to parse error data (ErrorResponse { status: \"Failure\", message: \"404 page not found\", reason: \"Failed to parse error data\", code: 404 })".to_string()),
    );
    assert!(!app.argo_refreshing, "an endpoint 404 reloads nothing");

    let err = format!(
        "Failed to trigger sync for 'team/billing': {}",
        srelens_kube::argo::APPLICATION_CHANGED
    );
    app.handle_argo_action_result("Sync 'billing'", Err(err));
    assert_eq!(
        toast(&app),
        "⚠ Sync 'billing' failed: Failed to trigger sync for 'team/billing': the Application changed since you reviewed it; refresh and try again"
    );
    assert!(
        app.argo_refreshing,
        "the list reloads so the retry is made against what is there now"
    );
}

#[tokio::test]
async fn node_ssh_modal_keys_and_submit() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;

    app.modal = Some(Modal::NodeSsh {
        node_name: "node-worker-01".to_string(),
        destination_input: "user@host".to_string(),
        cursor_pos: 9,
    });

    // 1. Cursor navigation
    press(&mut app, key(KeyCode::Home)).await;
    match &app.modal {
        Some(Modal::NodeSsh { cursor_pos, .. }) => assert_eq!(*cursor_pos, 0),
        other => panic!("expected NodeSsh modal, got {:?}", other),
    }

    press(&mut app, key(KeyCode::End)).await;
    match &app.modal {
        Some(Modal::NodeSsh { cursor_pos, .. }) => assert_eq!(*cursor_pos, 9),
        other => panic!("expected NodeSsh modal, got {:?}", other),
    }

    press(&mut app, key(KeyCode::Left)).await;
    match &app.modal {
        Some(Modal::NodeSsh { cursor_pos, .. }) => assert_eq!(*cursor_pos, 8),
        other => panic!("expected NodeSsh modal, got {:?}", other),
    }

    press(&mut app, key(KeyCode::Right)).await;
    match &app.modal {
        Some(Modal::NodeSsh { cursor_pos, .. }) => assert_eq!(*cursor_pos, 9),
        other => panic!("expected NodeSsh modal, got {:?}", other),
    }

    // 2. Typing characters
    press(&mut app, ch(':')).await;
    press(&mut app, ch('2')).await;
    press(&mut app, ch('2')).await;
    match &app.modal {
        Some(Modal::NodeSsh {
            destination_input,
            cursor_pos,
            ..
        }) => {
            assert_eq!(destination_input, "user@host:22");
            assert_eq!(*cursor_pos, 12);
        }
        other => panic!("expected NodeSsh modal, got {:?}", other),
    }

    // 3. Backspace
    press(&mut app, key(KeyCode::Backspace)).await;
    match &app.modal {
        Some(Modal::NodeSsh {
            destination_input,
            cursor_pos,
            ..
        }) => {
            assert_eq!(destination_input, "user@host:2");
            assert_eq!(*cursor_pos, 11);
        }
        other => panic!("expected NodeSsh modal, got {:?}", other),
    }

    // 4. Enter -> triggers terminal suspend with SuspendAction::NodeSsh
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.modal.is_none());
    assert!(matches!(
        app.requires_terminal_suspend,
        Some(SuspendAction::NodeSsh {
            ref destination
        }) if destination == "user@host:2"
    ));

    // 5. Esc dismisses modal
    app.modal = Some(Modal::NodeSsh {
        node_name: "node-worker-01".to_string(),
        destination_input: "test".to_string(),
        cursor_pos: 4,
    });
    press(&mut app, key(KeyCode::Esc)).await;
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn tui_config_view_key_interactions() {
    // Every adjustment below saves. With no path of its own this test wrote the
    // developer's real `tui.json` (#671).
    let mut env = common::env::lock();
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("tui.json");
    env.set("SRECTL_CONFIG_PATH", &cfg_path);
    let (mut app, _rx) = common::app_with("fake-cluster", "default").await;
    app.tui_config = srectl::tui_config::TuiConfig::default();

    let cfg = srectl::views::TuiConfigViewState::new();
    app.active_view = ActiveView::TuiConfig(cfg);

    // 1. Field navigation
    press(&mut app, ch('j')).await;
    if let ActiveView::TuiConfig(ref c) = app.active_view {
        assert_eq!(c.selected_field, 1);
    }
    press(&mut app, ch('k')).await;
    if let ActiveView::TuiConfig(ref c) = app.active_view {
        assert_eq!(c.selected_field, 0);
    }
    press(&mut app, key(KeyCode::Tab)).await;
    if let ActiveView::TuiConfig(ref c) = app.active_view {
        assert_eq!(c.selected_field, 1);
    }
    press(&mut app, key(KeyCode::BackTab)).await;
    if let ActiveView::TuiConfig(ref c) = app.active_view {
        assert_eq!(c.selected_field, 0);
    }

    // 2. Adjusting options (h, l, -, +)
    press(&mut app, ch('l')).await;
    press(&mut app, ch('h')).await;
    press(&mut app, ch('+')).await;
    press(&mut app, ch('-')).await;

    // 2b. Field 4 toggle (Startup update check)
    if let ActiveView::TuiConfig(ref mut c) = app.active_view {
        c.selected_field = srectl::views::tui_config_view::FIELD_STARTUP_UPDATES;
    }
    assert!(app.tui_config.check_updates);
    press(&mut app, ch(' ')).await;
    assert!(!app.tui_config.check_updates);
    press(&mut app, ch(' ')).await;
    assert!(app.tui_config.check_updates);

    // 2c. Field 5 toggle (Changed SRE Guide banner)
    if let ActiveView::TuiConfig(ref mut c) = app.active_view {
        c.selected_field = srectl::views::tui_config_view::FIELD_CHANGED_GUIDE;
    }
    assert!(app.tui_config.show_changed_guide);
    press(&mut app, ch(' ')).await;
    assert!(!app.tui_config.show_changed_guide);
    press(&mut app, ch(' ')).await;
    assert!(app.tui_config.show_changed_guide);

    // 3. Edit Argo hub context field
    if let ActiveView::TuiConfig(ref mut c) = app.active_view {
        c.selected_field = srectl::views::tui_config_view::FIELD_ARGO_HUB_CONTEXT;
    }
    // Enter editing mode
    press(&mut app, key(KeyCode::Enter)).await;
    if let ActiveView::TuiConfig(ref c) = app.active_view {
        assert!(c.is_editing);
    }

    // Typing in editing mode
    press(&mut app, ch('h')).await;
    press(&mut app, ch('u')).await;
    press(&mut app, ch('b')).await;
    press(&mut app, key(KeyCode::Home)).await;
    press(&mut app, key(KeyCode::End)).await;
    press(&mut app, key(KeyCode::Left)).await;
    press(&mut app, key(KeyCode::Right)).await;

    // Esc cancels editing
    press(&mut app, key(KeyCode::Esc)).await;
    if let ActiveView::TuiConfig(ref c) = app.active_view {
        assert!(!c.is_editing);
    }

    // Start editing again and save with Enter
    press(&mut app, key(KeyCode::Enter)).await;
    press(&mut app, ch('x')).await;
    press(&mut app, key(KeyCode::Enter)).await;
    if let ActiveView::TuiConfig(ref c) = app.active_view {
        assert!(!c.is_editing);
    }
    let saved = std::fs::read_to_string(&cfg_path).expect("the save landed in the test's own file");
    assert!(saved.contains(r#""argoHubContext": "x""#), "{saved}");

    // 4. Exit config view with 'q'
    press(&mut app, ch('q')).await;
    assert!(matches!(app.active_view, ActiveView::Table(_)));
}

#[tokio::test]
async fn test_node_inspector_ctrl_d_deletes_selected_pod_and_updates_view() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let mut ni = NodeInspectorState::new("node-1".into());
    let details = srelens_kube::node_inspector::NodeInspectorDetails {
        name: "node-1".into(),
        status: "Ready".into(),
        pods: vec![
            srelens_kube::node_inspector::NodePodItem {
                name: "pod-1".into(),
                namespace: "default".into(),
                phase: "Running".into(),
                ready_containers: "1/1".into(),
                restarts: 0,
                age: "5m".into(),
                cpu_requests_millicores: 100,
                mem_requests_mib: 128,
                gpu_requests: 0,
                gpu_mem_requests_mib: 0,
                pod_ip: "10.244.0.1".into(),
            },
            srelens_kube::node_inspector::NodePodItem {
                name: "pod-2".into(),
                namespace: "default".into(),
                phase: "Running".into(),
                ready_containers: "1/1".into(),
                restarts: 0,
                age: "10m".into(),
                cpu_requests_millicores: 200,
                mem_requests_mib: 256,
                gpu_requests: 0,
                gpu_mem_requests_mib: 0,
                pod_ip: "10.244.0.2".into(),
            },
        ],
        ..Default::default()
    };
    ni.set_details(details);
    app.active_view = ActiveView::NodeInspector(ni);

    // Press Ctrl+d on pod-1
    press(&mut app, ctrl('d')).await;

    // Verify confirmation modal is opened
    match &app.modal {
        Some(Modal::Confirm {
            title,
            action_name,
            is_destructive,
            ..
        }) => {
            assert!(title.contains("pod-1"));
            assert_eq!(action_name, "delete:Pod:default:pod-1");
            assert!(is_destructive);
        }
        _ => panic!(
            "expected Modal::Confirm for pod-1 deletion, got {:?}",
            app.modal
        ),
    }

    // Cancel with 'n'
    press(&mut app, ch('n')).await;
    assert!(app.modal.is_none());

    // Press Ctrl+d again and confirm with Enter
    press(&mut app, ctrl('d')).await;
    assert!(app.modal.is_some());
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn test_node_inspector_ctrl_d_when_no_pods_safely_noops() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let mut ni = NodeInspectorState::new("node-empty".into());
    let details = srelens_kube::node_inspector::NodeInspectorDetails {
        name: "node-empty".into(),
        status: "Ready".into(),
        pods: vec![],
        ..Default::default()
    };
    ni.set_details(details);
    app.active_view = ActiveView::NodeInspector(ni);

    press(&mut app, ctrl('d')).await;
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn test_table_ctrl_d_bulk_delete_tagged_pods_opens_confirm_modal() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    set_table(
        &mut app,
        ResourceKind::Pods,
        pods(&["pod-a", "pod-b", "pod-c"]),
    );

    // Mark pod-a (idx 0) and pod-c (idx 2)
    press(&mut app, ch(' ')).await; // mark pod-a
    press(&mut app, ch('j')).await; // move to pod-b
    press(&mut app, ch('j')).await; // move to pod-c
    press(&mut app, ch(' ')).await; // mark pod-c

    if let ActiveView::Table(ref t) = app.active_view {
        assert_eq!(t.marked_indices.len(), 2);
    }

    // Press Ctrl+d to trigger bulk deletion modal
    press(&mut app, ctrl('d')).await;

    match &app.modal {
        Some(Modal::Confirm {
            title,
            message,
            action_name,
            is_destructive,
        }) => {
            assert!(title.contains("2"), "title should show count: {}", title);
            assert!(
                message.contains("2"),
                "message should show count: {}",
                message
            );
            assert!(
                action_name.starts_with("bulk_delete:"),
                "action_name: {}",
                action_name
            );
            assert!(action_name.contains("pod-a") && action_name.contains("pod-c"));
            assert!(is_destructive);
        }
        other => panic!("expected Modal::Confirm for bulk delete, got {:?}", other),
    }

    // Dismiss with 'n'
    press(&mut app, ch('n')).await;
    assert!(app.modal.is_none());

    // Marked indices remain intact after cancel
    if let ActiveView::Table(ref t) = app.active_view {
        assert_eq!(t.marked_indices.len(), 2);
    }

    // Press Ctrl+d again and confirm with Enter
    press(&mut app, ctrl('d')).await;
    assert!(app.modal.is_some());
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn switch_context_while_in_changed_view_clears_report_and_handles_stale_results() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let mut changed_state = srectl::views::changed_view::ChangedViewState::new();
    changed_state.window_idx = 2;
    changed_state.context = "cluster-1".to_string();
    changed_state.set_report(srelens_kube::changed::ChangedTriageReport {
        window_seconds: 3600,
        window_label: "1h".to_string(),
        namespace: None,
        summary: srelens_kube::changed::TriageSummary {
            total_deployments: 1,
            crashing_count: 0,
            oom_count: 0,
            error_count: 0,
            pending_count: 0,
            probe_failure_count: 0,
            rolling_count: 0,
            healthy_count: 1,
            headline_message: "OK".to_string(),
        },
        deployments: vec![],
        infra_changes: vec![],
        includes_failing: true,
        includes_scaled: true,
        argo: Default::default(),
        omitted: vec![],
    });
    app.active_view = ActiveView::Changed(changed_state);
    app.active_context = "cluster-1".to_string();
    app.active_namespace = String::new();
    app.changed_refreshing = true; // In-flight refresh for cluster-1

    // Switch to cluster-2
    app.switch_context("cluster-2".to_string()).await;
    assert_eq!(app.active_context, "cluster-2");
    if let ActiveView::Changed(ref mut changed) = app.active_view {
        assert!(changed.report.is_none(), "report cleared on context switch");
        assert!(changed.is_loading, "loading true on context switch");
        assert_eq!(changed.context, "cluster-2");
        changed.window_idx = 2;
    } else {
        panic!("expected ActiveView::Changed");
    }

    // Stale result from cluster-1 arrives
    let stale_report = srelens_kube::changed::ChangedTriageReport {
        window_seconds: 3600,
        window_label: "1h".to_string(),
        namespace: None,
        summary: srelens_kube::changed::TriageSummary {
            total_deployments: 1,
            crashing_count: 1,
            oom_count: 0,
            error_count: 0,
            pending_count: 0,
            probe_failure_count: 0,
            rolling_count: 0,
            healthy_count: 0,
            headline_message: "CRITICAL".to_string(),
        },
        deployments: vec![],
        infra_changes: vec![],
        includes_failing: true,
        includes_scaled: true,
        argo: Default::default(),
        omitted: vec![],
    };
    app.handle_changed_triage_result("cluster-1", None, Ok(stale_report));

    // Stale result must NOT be accepted on cluster-2
    if let ActiveView::Changed(ref changed) = app.active_view {
        assert!(
            changed.report.is_none(),
            "stale cluster-1 report must not populate cluster-2"
        );
    }

    // Valid cluster-2 result arrives
    let cluster2_report = srelens_kube::changed::ChangedTriageReport {
        window_seconds: 3600,
        window_label: "1h".to_string(),
        namespace: None,
        summary: srelens_kube::changed::TriageSummary {
            total_deployments: 2,
            crashing_count: 0,
            oom_count: 0,
            error_count: 0,
            pending_count: 0,
            probe_failure_count: 0,
            rolling_count: 0,
            healthy_count: 2,
            headline_message: "ALL HEALTHY".to_string(),
        },
        deployments: vec![],
        infra_changes: vec![],
        includes_failing: true,
        includes_scaled: true,
        argo: Default::default(),
        omitted: vec![],
    };
    app.handle_changed_triage_result("cluster-2", None, Ok(cluster2_report));

    if let ActiveView::Changed(ref changed) = app.active_view {
        assert!(changed.report.is_some());
        assert!(!changed.is_loading);
        assert_eq!(
            changed.report.as_ref().unwrap().summary.headline_message,
            "ALL HEALTHY"
        );
    }
}

#[tokio::test]
async fn switch_namespace_while_in_changed_view_clears_stale_report() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let mut changed_state = srectl::views::changed_view::ChangedViewState::new();
    changed_state.window_idx = 2;
    changed_state.context = "cluster-1".to_string();
    changed_state.set_report(srelens_kube::changed::ChangedTriageReport {
        window_seconds: 3600,
        window_label: "1h".to_string(),
        namespace: Some("default".to_string()),
        summary: srelens_kube::changed::TriageSummary {
            total_deployments: 1,
            crashing_count: 0,
            oom_count: 0,
            error_count: 0,
            pending_count: 0,
            probe_failure_count: 0,
            rolling_count: 0,
            healthy_count: 1,
            headline_message: "OK".to_string(),
        },
        deployments: vec![],
        infra_changes: vec![],
        includes_failing: true,
        includes_scaled: true,
        argo: Default::default(),
        omitted: vec![],
    });
    app.active_view = ActiveView::Changed(changed_state);
    app.active_context = "cluster-1".to_string();
    app.active_namespace = "default".to_string();

    // Switch namespace to staging
    app.switch_namespace("staging".to_string()).await;
    assert_eq!(app.active_namespace, "staging");
    if let ActiveView::Changed(ref changed) = app.active_view {
        assert!(
            changed.report.is_none(),
            "stale namespace report cleared on namespace switch"
        );
        assert!(changed.is_loading, "loading set true on namespace switch");
    } else {
        panic!("expected ActiveView::Changed");
    }
}

fn argo_list(names: &[&str], truncated: bool) -> srelens_kube::argo::ArgoApplicationsFetchResult {
    let apps: Vec<_> = names
        .iter()
        .map(|n| {
            srelens_kube::argo::ArgoApplication::from_json(&serde_json::json!({
                "metadata": {"name": n, "namespace": "argocd"}
            }))
        })
        .collect();
    srelens_kube::argo::ArgoApplicationsFetchResult {
        all_apps: apps.clone(),
        filtered_apps: apps,
        is_remote_hub: true,
        truncated,
        fetched_at: None,
    }
}

#[test]
fn an_argo_snapshot_keeps_a_complete_list_over_a_partial_newer_one() {
    use srectl::app::ArgoSnapshotState;
    let hub = || Some("tools".to_string());
    let mut snap = ArgoSnapshotState::default();

    // Pages fill an empty snapshot, incomplete.
    snap.apply_chunk(argo_list(&["a"], false), hub());
    assert_eq!(snap.result.filtered_apps.len(), 1);
    assert!(!snap.complete);

    // A finished listing makes it complete.
    snap.apply_result(Ok(argo_list(&["a", "b", "c"], false)), hub());
    assert!(snap.complete);
    assert_eq!(snap.hub.as_deref(), Some("tools"));

    // The next refresh's first page does not replace the complete list...
    snap.apply_chunk(argo_list(&["a"], false), hub());
    assert_eq!(snap.result.filtered_apps.len(), 3);
    // ...nor does a refresh that stopped early; it is noted instead.
    snap.apply_result(Ok(argo_list(&["a"], true)), hub());
    assert_eq!(snap.result.filtered_apps.len(), 3);
    assert!(snap
        .error
        .as_deref()
        .is_some_and(|e| e.contains("stopped early")));

    // A failed refresh keeps the apps and says why.
    snap.apply_result(Err("hub unreachable".to_string()), hub());
    assert_eq!(snap.result.filtered_apps.len(), 3);
    assert_eq!(snap.error.as_deref(), Some("hub unreachable"));

    // No Argo at all is an answer: complete, nothing in it.
    snap.apply_result(Err(srelens_kube::argo::NO_ARGO.to_string()), None);
    assert!(snap.complete && snap.result.filtered_apps.is_empty());
    assert_eq!(
        snap.to_triage_snapshot().error.as_deref(),
        Some(srelens_kube::argo::NO_ARGO)
    );
}

#[test]
fn the_argo_disk_cache_fills_only_a_context_with_no_complete_list() {
    use srectl::app::ArgoSnapshotState;
    let mut snap = ArgoSnapshotState::default();
    snap.apply_chunk(argo_list(&["a"], false), None);
    snap.apply_disk(
        argo_list(&["a", "b"], false),
        1_700_000_000,
        Some("tools".into()),
    );
    assert!(snap.complete);
    assert_eq!(snap.result.filtered_apps.len(), 2);
    assert_eq!(
        snap.fetched_at.map(|t| t.as_second()),
        Some(1_700_000_000),
        "the snapshot's age is the file's"
    );

    snap.apply_disk(argo_list(&["x"], false), 1_600_000_000, None);
    assert_eq!(
        snap.result.filtered_apps.len(),
        2,
        "an older file does not replace it"
    );
}

#[tokio::test]
async fn a_complete_argo_result_rematches_changed_and_refreshes_are_spaced() {
    let settings = common::env::isolate_settings();
    let (mut app, _rx) = changed_app_with_report(&settings).await;
    assert!(
        app.argo_snapshots.contains_key("fake-cluster"),
        "opening :changed asks Argo"
    );
    app.changed_refreshing = false;

    app.handle_argo_applications_result(
        "fake-cluster",
        true,
        Some("tools".to_string()),
        Ok(argo_list(&["payment-prod"], false)),
    );
    let snap = &app.argo_snapshots["fake-cluster"];
    assert!(snap.complete);
    assert_eq!(snap.result.filtered_apps.len(), 1);
    assert!(
        app.changed_refreshing,
        "the rows re-match against the new apps"
    );

    // A refresh was attempted when :changed opened; another waits its turn.
    app.argo_refreshing = false;
    let attempted = app.argo_snapshots["fake-cluster"].attempted_at;
    assert!(attempted.is_some());
    app.ensure_argo_snapshot();
    assert_eq!(app.argo_snapshots["fake-cluster"].attempted_at, attempted);
    assert!(
        !app.argo_refreshing,
        "no second Argo refresh within two minutes"
    );
}

#[tokio::test]
async fn g_in_changed_says_why_there_is_no_pr_to_open() {
    let settings = common::env::isolate_settings();
    let (mut app, _rx) = changed_app_with_report(&settings).await;
    press(&mut app, ch('g')).await;
    assert_eq!(toast(&app), "No Argo sync to trace for payment-api");
}

#[tokio::test]
async fn a_github_answer_lands_on_the_changed_view_under_describe() {
    use srectl::views::changed_view::CauseLookup;
    let settings = common::env::isolate_settings();
    let (mut app, _rx) = changed_app_with_report(&settings).await;
    if let ActiveView::Changed(changed) = &mut app.active_view {
        changed.causes.insert("k".into(), CauseLookup::Loading);
    }
    // Enter opened Describe on top of `:changed` while GitHub was answering.
    let changed = std::mem::replace(
        &mut app.active_view,
        ActiveView::Changed(srectl::views::changed_view::ChangedViewState::new()),
    );
    app.nav_stack.push(changed);

    app.handle_changed_cause_result("k", Err("could not reach GitHub: timed out".into()));
    let Some(ActiveView::Changed(parked)) = app.nav_stack.last() else {
        panic!("expected the parked :changed view");
    };
    assert_eq!(
        parked.causes.get("k"),
        Some(&CauseLookup::Failed(
            "could not reach GitHub: timed out".into()
        ))
    );
    app.handle_changed_cause_result("unasked", Err("x".into()));
    let Some(ActiveView::Changed(parked)) = app.nav_stack.last() else {
        unreachable!()
    };
    assert!(
        !parked.causes.contains_key("unasked"),
        "an answer nobody asked for is dropped"
    );
}

// ---------------------------------------------------------------------------
// Agent approval prompts: a local agent's gated tool call, asked over every view
// ---------------------------------------------------------------------------

use srectl::consent::PendingConsent;
use srelens_mcp::policy::{ConsentKind, ConsentRequest, Decision};
use tokio::sync::oneshot::{self, error::TryRecvError};

fn delete_pod_request(pod: &str) -> ConsentRequest {
    ConsentRequest {
        tool: "k8s.deletePod".into(),
        args: json!({ "name": pod, "namespace": "prod" }),
        kind: ConsentKind::Destructive,
        impact: srelens_capability::Impact::High,
        confirm_text: Some(format!("Delete pod prod/{pod}?")),
        caller: None,
    }
}

/// A prompt as srectl's consent policy raises it, and the end the policy
/// waits on for the answer.
fn consent_for(request: ConsentRequest) -> (PendingConsent, oneshot::Receiver<Decision>) {
    let (reply, answer) = oneshot::channel();
    let pending = PendingConsent {
        request,
        agent: "claude".into(),
        context: "kind-dev".into(),
        reply,
    };
    (pending, answer)
}

fn delete_pod_consent(pod: &str) -> (PendingConsent, oneshot::Receiver<Decision>) {
    consent_for(delete_pod_request(pod))
}

fn screen(app: &mut App) -> String {
    common::render_app(app, 120, 40)
}

#[tokio::test]
async fn an_approval_prompt_shows_what_the_agent_wants() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let (prompt, _answer) = delete_pod_consent("api-0");

    app.consents.push(prompt);

    let screen = screen(&mut app);
    for shown in [
        "claude",
        "kind-dev",
        "Delete pod prod/api-0?",
        "k8s.deletePod",
        "high",
        "change",
        "s left",
        "[y] Approve",
        "[n/Esc] Decline",
    ] {
        assert!(screen.contains(shown), "missing {shown:?} in:\n{screen}");
    }
}

#[tokio::test]
async fn the_answer_keys_stay_on_screen_in_a_small_terminal() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let mut request = delete_pod_request("api-0");
    request.confirm_text = Some(
        "Delete pod prod/api-0? Its controller will start a new one, and any \
         data the pod kept outside a volume is lost."
            .into(),
    );
    let (prompt, _answer) = consent_for(request);

    app.consents.push(prompt);

    let screen = common::render_app(&mut app, 80, 24);
    assert!(screen.contains("[y] Approve"), "screen:\n{screen}");
    assert!(screen.contains("[n/Esc] Decline"), "screen:\n{screen}");
}

#[tokio::test]
async fn a_secret_read_prompt_says_it_is_one() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let (prompt, _answer) = consent_for(ConsentRequest {
        tool: "k8s.getSecret".into(),
        args: json!({ "name": "db", "namespace": "prod" }),
        kind: ConsentKind::SensitiveRead,
        impact: srelens_capability::Impact::Medium,
        confirm_text: None,
        caller: None,
    });

    app.consents.push(prompt);

    let screen = screen(&mut app);
    assert!(screen.contains("Secret read"), "screen:\n{screen}");
    assert!(screen.contains("k8s.getSecret"), "screen:\n{screen}");
}

#[tokio::test]
async fn y_approves_once_the_prompt_is_armed() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.consent_arm_delay = Duration::ZERO;

    for y in ['y', 'Y'] {
        let (prompt, mut answer) = delete_pod_consent("api-0");
        app.consents.push(prompt);

        press(&mut app, ch(y)).await;

        assert_eq!(answer.try_recv(), Ok(Decision::Approved), "{y:?} approves");
        assert!(app.consents.is_empty());
        assert!(
            !screen(&mut app).contains("[y] Approve"),
            "the prompt is gone"
        );
    }
}

#[tokio::test]
async fn n_and_esc_decline() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.consent_arm_delay = Duration::ZERO;

    for no in [ch('n'), ch('N'), key(KeyCode::Esc)] {
        let (prompt, mut answer) = delete_pod_consent("api-0");
        app.consents.push(prompt);

        press(&mut app, no).await;

        assert_eq!(
            answer.try_recv(),
            Ok(Decision::Denied("declined in srectl".into())),
            "{no:?} declines"
        );
        assert!(app.consents.is_empty());
    }
}

#[tokio::test]
async fn enter_never_approves() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.consent_arm_delay = Duration::ZERO;
    let (prompt, mut answer) = delete_pod_consent("api-0");
    app.consents.push(prompt);

    press(&mut app, key(KeyCode::Enter)).await;
    press(&mut app, ch('x')).await;

    assert_eq!(answer.try_recv(), Err(TryRecvError::Empty));
    assert!(screen(&mut app).contains("[y] Approve"), "still asking");
}

/// Windows reports a key's release as well as its press. The release of the
/// Ctrl+C that answered one prompt must not decline the next.
#[tokio::test]
async fn a_released_key_does_not_answer_a_prompt() {
    use crossterm::event::KeyEventKind;
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.consent_arm_delay = Duration::ZERO;
    let (prompt, mut answer) = delete_pod_consent("api-0");
    app.consents.push(prompt);

    for released in [ch('y'), ch('n'), key(KeyCode::Esc), ctrl('c')] {
        let released = KeyEvent {
            kind: KeyEventKind::Release,
            ..released
        };
        press(&mut app, released).await;
        assert_eq!(
            answer.try_recv(),
            Err(TryRecvError::Empty),
            "{released:?} answers nothing"
        );
    }
    assert!(screen(&mut app).contains("[y] Approve"), "still asking");
}

#[tokio::test]
async fn a_y_typed_ahead_in_the_assistant_does_not_approve() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    assert_eq!(app.consent_arm_delay, Duration::from_secs(1));
    app.active_view = ActiveView::Assistant;
    app.assistant_state.is_busy = true;
    let (prompt, mut answer) = delete_pod_consent("api-0");
    app.consents.push(prompt);

    type_str(&mut app, "yes").await;

    assert_eq!(answer.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(
        app.assistant_state.input, "",
        "keys during the prompt's first second go nowhere"
    );
    let screen = screen(&mut app);
    assert!(screen.contains("[y] Approve"), "still asking:\n{screen}");
    assert!(screen.contains("ready in 1s"), "screen:\n{screen}");
}

#[tokio::test]
async fn the_next_prompt_arms_from_when_it_is_shown() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.consent_arm_delay = Duration::from_millis(50);
    let (first, mut first_answer) = delete_pod_consent("api-0");
    let (second, mut second_answer) = delete_pod_consent("api-1");
    app.consents.push(first);
    app.consents.push(second);
    screen(&mut app);
    tokio::time::sleep(Duration::from_millis(80)).await;

    press(&mut app, ch('y')).await;
    screen(&mut app);
    press(&mut app, ch('y')).await;

    assert_eq!(first_answer.try_recv(), Ok(Decision::Approved));
    assert_eq!(
        second_answer.try_recv(),
        Err(TryRecvError::Empty),
        "the second prompt only just appeared"
    );
}

/// The screen is redrawn only after a batch of events, and one event in the
/// batch can take a while (a context switch awaits); a `y` typed before the
/// prompt was ever drawn must not answer it, however long that took.
#[tokio::test]
async fn a_prompt_never_drawn_cannot_be_approved() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.consent_arm_delay = Duration::from_millis(50);
    let (prompt, mut answer) = delete_pod_consent("api-0");
    app.consents.push(prompt);
    tokio::time::sleep(Duration::from_millis(80)).await;

    press(&mut app, ch('y')).await;
    assert_eq!(answer.try_recv(), Err(TryRecvError::Empty), "never drawn");

    screen(&mut app);
    tokio::time::sleep(Duration::from_millis(80)).await;
    press(&mut app, ch('y')).await;
    assert_eq!(
        answer.try_recv(),
        Ok(Decision::Approved),
        "drawn, then armed"
    );
}

#[tokio::test]
async fn a_click_under_the_prompt_does_nothing() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    *app.context_chip_rects.borrow_mut() = vec![(
        ratatui::layout::Rect::new(0, 0, 10, 1),
        "other-cluster".to_string(),
    )];
    let (prompt, _answer) = delete_pod_consent("api-0");
    app.consents.push(prompt);

    app.handle_mouse(common::click(1, 0)).await;

    assert_eq!(app.active_context, "test-cluster");
}

#[tokio::test]
async fn a_paste_under_the_prompt_goes_nowhere() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.consent_arm_delay = Duration::ZERO;
    app.active_view = ActiveView::Assistant;
    let (prompt, mut answer) = delete_pod_consent("api-0");
    app.consents.push(prompt);

    app.handle_paste("y".to_string());

    assert_eq!(app.assistant_state.input, "");
    assert_eq!(answer.try_recv(), Err(TryRecvError::Empty));
}

/// Ctrl+C on a prompt is "stop": it declines, and it cancels the turn of the
/// chat that asked, wherever that chat is. srectl keeps running.
#[tokio::test]
async fn ctrl_c_declines_and_cancels_the_turn_that_asked() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.assistant_state.is_busy = true;
    let mut other = srectl::views::assistant_view::AssistantViewState::for_context("kind-dev");
    other.is_busy = true;
    app.assistant_states.insert("kind-dev".into(), other);
    let (mut here, mut here_answer) = delete_pod_consent("api-0");
    here.context = "test-cluster".into();
    let (there, mut there_answer) = delete_pod_consent("api-1");
    app.consents.push(here);
    app.consents.push(there);

    press(&mut app, ctrl('c')).await;
    press(&mut app, ctrl('c')).await;

    let declined = Ok(Decision::Denied("declined in srectl".into()));
    assert_eq!(here_answer.try_recv(), declined);
    assert_eq!(there_answer.try_recv(), declined);
    assert!(
        !app.assistant_state.is_busy,
        "the active chat's turn stopped"
    );
    assert!(
        !app.assistant_states["kind-dev"].is_busy,
        "the other chat's turn stopped"
    );
    assert!(app.consents.is_empty());
    assert!(app.is_running, "Ctrl+C on a prompt does not quit");
}

#[tokio::test]
async fn ctrl_c_for_a_closed_request_stops_nothing_else() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.assistant_state.is_busy = true;
    let (gone, gone_answer) = delete_pod_consent("api-0");
    let (mut next, mut next_answer) = delete_pod_consent("api-1");
    next.context = "test-cluster".into();
    app.consents.push(gone);
    app.consents.push(next);

    drop(gone_answer);
    press(&mut app, ctrl('c')).await;

    assert_eq!(
        next_answer.try_recv(),
        Err(TryRecvError::Empty),
        "the Ctrl+C was meant for a prompt that had already closed"
    );
    assert!(app.assistant_state.is_busy, "nobody else's turn stopped");
}

/// The prompt names the chat the turn started in; the call itself may name
/// another cluster, and that is the one it would change.
#[tokio::test]
async fn a_call_aimed_at_another_cluster_says_so() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let (prompt, _answer) = consent_for(ConsentRequest {
        tool: "k8s.deletePod".into(),
        args: json!({ "context": "prod-eu", "name": "api-0", "namespace": "shop" }),
        kind: ConsentKind::Destructive,
        impact: srelens_capability::Impact::High,
        confirm_text: Some("Delete pod shop/api-0?".into()),
        caller: None,
    });
    app.consents.push(prompt);

    let buffer = common::render_app_buffer(&mut app, 120, 40);

    let screen = common::buffer_lines(&buffer).join("\n");
    assert!(screen.contains("targets prod-eu"), "screen:\n{screen}");
    assert!(screen.contains("kind-dev"), "screen:\n{screen}");
    let (x, y) = find_cells(&buffer, "targets prod-eu").expect("on screen");
    let target = &buffer[(x + "targets ".len() as u16, y)];
    assert_eq!(
        target.fg,
        srectl::theme::Theme::status_warn().fg.unwrap(),
        "the cluster it would change stands out"
    );
}

/// Where `text` starts on screen, read cell by cell.
fn find_cells(buffer: &ratatui::buffer::Buffer, text: &str) -> Option<(u16, u16)> {
    let area = buffer.area;
    for y in 0..area.height {
        for x in 0..area.width {
            let fits = text.chars().enumerate().all(|(i, c)| {
                let cx = x + i as u16;
                cx < area.width && buffer[(cx, y)].symbol() == c.to_string()
            });
            if fits {
                return Some((x, y));
            }
        }
    }
    None
}

#[tokio::test]
async fn a_call_without_the_hosts_sentence_shows_what_it_acts_on() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let (prompt, _answer) = consent_for(ConsentRequest {
        tool: "k8s.getSecret".into(),
        args: json!({ "namespace": "payments", "name": "stripe-key" }),
        kind: ConsentKind::SensitiveRead,
        impact: srelens_capability::Impact::Medium,
        confirm_text: None,
        caller: None,
    });
    app.consents.push(prompt);

    let screen = screen(&mut app);

    assert!(screen.contains("payments"), "screen:\n{screen}");
    assert!(screen.contains("stripe-key"), "screen:\n{screen}");
}

#[tokio::test]
async fn the_arguments_shown_leave_out_the_hint_and_stay_short() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let mut request = delete_pod_request("api-0");
    request.args = json!({
        "name": "api-0",
        "namespace": "prod",
        "_confirm": "HINT-FOR-THE-POLICY",
        "gracePeriodSeconds": 0,
        "label": "a\u{202E}b",
        // Each of these is eight characters once escaped: long, and longer
        // still after escaping.
        "manifest": "\u{202E}".repeat(5000),
    });
    let (prompt, _answer) = consent_for(request);
    app.consents.push(prompt);

    let screen = screen(&mut app);

    assert!(screen.contains("gracePeriodSeconds"), "screen:\n{screen}");
    assert!(!screen.contains("HINT-FOR-THE-POLICY"), "screen:\n{screen}");
    assert!(!screen.contains('\u{202E}'), "screen:\n{screen}");
    assert!(
        screen.contains("\\u{202e}"),
        "the hidden character is shown, not obeyed:\n{screen}"
    );
    let rows = screen
        .lines()
        .filter(|l| l.contains("\\u{202e}\\u{202e}"))
        .count();
    assert!(
        (1..=4).contains(&rows),
        "{rows} rows of arguments:\n{screen}"
    );
}

#[tokio::test]
async fn the_prompt_wins_over_an_open_dialog() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.consent_arm_delay = Duration::ZERO;
    app.modal = Some(Modal::Scale {
        workload_name: "web".into(),
        current_replicas: 1,
        input: "1".into(),
    });
    let (approve, mut approved) = delete_pod_consent("api-0");
    let (decline, mut declined) = delete_pod_consent("api-1");
    app.consents.push(approve);
    app.consents.push(decline);
    assert!(
        screen(&mut app).contains("[y] Approve"),
        "drawn over the dialog"
    );

    press(&mut app, ch('y')).await;
    press(&mut app, key(KeyCode::Esc)).await;

    assert_eq!(approved.try_recv(), Ok(Decision::Approved));
    assert_eq!(
        declined.try_recv(),
        Ok(Decision::Denied("declined in srectl".into()))
    );
    assert!(
        matches!(app.modal, Some(Modal::Scale { ref input, .. }) if input == "1"),
        "the dialog never saw the keys: {:?}",
        app.modal
    );
}

#[tokio::test]
async fn a_closed_request_leaves_the_screen_on_the_next_tick() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let (prompt, answer) = delete_pod_consent("api-0");
    app.consents.push(prompt);

    drop(answer);
    app.handle_tick();

    assert!(app.consents.is_empty());
    assert!(!screen(&mut app).contains("[y] Approve"));
}

#[tokio::test]
async fn a_y_for_a_closed_request_approves_nothing() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.consent_arm_delay = Duration::ZERO;
    let (gone, gone_answer) = delete_pod_consent("api-0");
    let (next, mut next_answer) = delete_pod_consent("api-1");
    app.consents.push(gone);
    app.consents.push(next);

    drop(gone_answer);
    press(&mut app, ch('y')).await;

    assert_eq!(
        next_answer.try_recv(),
        Err(TryRecvError::Empty),
        "the y was meant for a prompt that had already closed"
    );
    assert!(screen(&mut app).contains("Delete pod prod/api-1?"));
}

#[tokio::test]
async fn prompts_queue_one_at_a_time() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.consent_arm_delay = Duration::ZERO;
    let (first, mut first_answer) = delete_pod_consent("api-0");
    let (second, mut second_answer) = delete_pod_consent("api-1");
    app.consents.push(first);
    app.consents.push(second);

    let before = screen(&mut app);
    assert!(
        before.contains("Delete pod prod/api-0?"),
        "screen:\n{before}"
    );
    assert!(
        !before.contains("Delete pod prod/api-1?"),
        "screen:\n{before}"
    );

    press(&mut app, ch('y')).await;

    assert_eq!(first_answer.try_recv(), Ok(Decision::Approved));
    assert_eq!(second_answer.try_recv(), Err(TryRecvError::Empty));
    let after = screen(&mut app);
    assert!(after.contains("Delete pod prod/api-1?"), "screen:\n{after}");
}

#[tokio::test]
async fn the_seconds_left_count_from_when_the_agent_asked() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.consent_arm_delay = Duration::ZERO;
    let (first, _first_answer) = delete_pod_consent("api-0");
    let (second, _second_answer) = delete_pod_consent("api-1");
    app.consents.push(first);
    app.consents.push(second);
    tokio::time::sleep(Duration::from_millis(1100)).await;

    press(&mut app, ch('y')).await;

    let screen = screen(&mut app);
    assert!(
        screen.contains("Delete pod prod/api-1?"),
        "screen:\n{screen}"
    );
    assert!(screen.contains("s left"), "screen:\n{screen}");
    assert!(
        !screen.contains("60s left") && !screen.contains("59s left"),
        "the second prompt has waited over a second already:\n{screen}"
    );
}
