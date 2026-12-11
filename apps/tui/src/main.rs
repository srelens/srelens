#![allow(dead_code, unused_imports)]

use std::io::{self, stdout, Write};
use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use crossterm::{
    cursor::{MoveTo, Show},
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    style::ResetColor,
    terminal::{
        disable_raw_mode, enable_raw_mode, Clear, ClearType, EnterAlternateScreen,
        LeaveAlternateScreen,
    },
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

/// Whether the enhanced keyboard protocol is on, so every exit path (normal,
/// the `$EDITOR` suspend, a panic) turns it off exactly when it turned on.
static KEY_ENHANCEMENT_ON: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Cache whether keyboard enhancement is supported so subsequent returns
/// (such as resuming from `$EDITOR`) do not poll stdin for 2 seconds.
static KEYBOARD_ENHANCEMENT_SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Ask the terminal to report modified keys distinctly (kitty's protocol, as
/// crossterm's disambiguate flag). Without it Ctrl+Enter arrives as plain
/// Enter and the Assistant cannot tell a line break from a send. Only the
/// disambiguate flag: no release or repeat events, so every other binding
/// sees the same presses as before. Terminals without it are left alone.
fn push_key_enhancement(out: &mut impl std::io::Write) {
    let supported = *KEYBOARD_ENHANCEMENT_SUPPORTED.get_or_init(|| {
        matches!(
            crossterm::terminal::supports_keyboard_enhancement(),
            Ok(true)
        )
    });
    if supported
        && execute!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .is_ok()
    {
        KEY_ENHANCEMENT_ON.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Undo [`push_key_enhancement`], if it took effect.
fn pop_key_enhancement(out: &mut impl std::io::Write) {
    if KEY_ENHANCEMENT_ON.swap(false, std::sync::atomic::Ordering::Relaxed) {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
}

/// RAII guard that restores raw mode, alternate screen, mouse capture,
/// bracketed paste, and keyboard enhancement if `main` returns early via `?`.
struct TerminalCleanupGuard {
    defused: bool,
}

impl Drop for TerminalCleanupGuard {
    fn drop(&mut self) {
        if !self.defused {
            pop_key_enhancement(&mut std::io::stdout());
            let _ = crossterm::terminal::disable_raw_mode();
            let _ = execute!(
                std::io::stdout(),
                LeaveAlternateScreen,
                DisableMouseCapture,
                DisableBracketedPaste,
                crossterm::cursor::Show
            );
        }
        crate::agent::cleanup_process_cursor_chats();
    }
}

mod agent;
mod ai_config;
mod ai_skills;
mod app;
mod cli;
mod commands;
mod consent;
mod deep_link;
mod event;
mod mcp_server;
mod model_list;
mod mux;
mod quick_rca;
mod sink;
mod theme;
mod tui_config;
mod ui;
mod views;

use srectl::self_update;

use app::{App, SuspendAction};
use cli::{Cli, CliCommand};
use commands::ResourceKind;
use deep_link::DeepLink;
use event::{AppEvent, EventHandler};
use srelens_kube::kube;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Install rustls crypto provider immediately so any reqwest client (e.g. update check)
    // has a provider available without panicking.
    let _ = rustls::crypto::ring::default_provider().install_default();

    // BEFORE parsing: clap exits during `--version` and `--help`, which is
    // exactly what someone whose binary vanished is likely to type first.
    //
    // An update interrupted between its two renames leaves this binary at
    // `.srectl.exe.srelens-update.old` with nothing at the real name — and no
    // run `update` to repair it, since there is nothing left to run. If
    // this process IS that displaced file, put it back. A no-op anywhere
    // else, and off Windows entirely.
    if let Ok(exe) = std::env::current_exe() {
        match srectl::self_update::recover_interrupted_update(&exe) {
            Ok(Some(restored)) => eprintln!(
                "srectl: an interrupted update left this binary beside its own name; restored it to {}",
                restored.display()
            ),
            Ok(None) => {}
            // Needed and failed, which is not the same as nothing to do.
            // The command path is still missing, so say so rather than
            // letting someone rediscover it later.
            Err(why) => eprintln!(
                "srectl: an interrupted update left this binary at {}, and it could not be moved back: {why}. Rename it yourself to restore the command.",
                exe.display()
            ),
        }
        // This build is the last one published as srelens-tui. Running it
        // from that name installs srectl beside it and continues as srectl,
        // so the next update can fetch srectl archives.
        if srectl::rebrand::should_rebrand(&exe) {
            match srectl::rebrand::apply_rebrand(&exe, env!("CARGO_PKG_VERSION")) {
                Ok(next) => {
                    use std::io::IsTerminal;
                    if std::io::stderr().is_terminal() {
                        eprintln!("{}", srectl::rebrand::notice());
                    }
                    let why = srectl::rebrand::exec_next(&next);
                    eprintln!("srelens-tui: could not start {}: {why}", next.display());
                    std::process::exit(1);
                }
                Err(why) => eprintln!("srelens-tui: {why}"),
            }
        }
    }

    let cli = Cli::parse();
    srelens_kube::connect::init_timeout_from_env();

    // Resolved BEFORE the subcommand match, because those arms return early.
    // `info` used to call `all_kubeconfig_paths()` itself and so ignored
    // `--kubeconfig` entirely: a user pointing at a file outside the default
    // locations was shown the contexts of the DEFAULT kubeconfig and told they
    // were theirs.
    let kubeconfig_paths = match &cli.kubeconfig {
        Some(path) => vec![path.clone()],
        None => srelens_registry::all_kubeconfig_paths(),
    };

    // Run headless Model Context Protocol (MCP) server over stdio if requested via --mcp-stdio flag
    if cli.mcp_stdio {
        let server = mcp_server::build_stdio_mcp_server(
            kubeconfig_paths,
            cli.mcp_allow_destructive,
            cli.mcp_allow_sensitive_reads,
        );
        mcp_server::run_mcp_stdio(server, tokio::io::stdin(), tokio::io::stdout()).await?;
        return Ok(());
    }

    // Handle non-interactive CLI subcommands if requested
    if let Some(cmd) = cli.command {
        match cmd {
            CliCommand::Mcp {
                allow_destructive,
                allow_sensitive_reads,
            } => {
                let server = mcp_server::build_stdio_mcp_server(
                    kubeconfig_paths,
                    allow_destructive,
                    allow_sensitive_reads,
                );
                mcp_server::run_mcp_stdio(server, tokio::io::stdin(), tokio::io::stdout()).await?;
                return Ok(());
            }
            CliCommand::Version => {
                println!("srectl v{}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            CliCommand::Info => {
                println!("srectl");
                let contexts = srelens_kube::context_resolve::resolve_contexts(&kubeconfig_paths);
                println!("Found {} contexts across kubeconfigs:", contexts.len());
                for ctx in contexts {
                    let mark = if ctx.is_current { "* " } else { "  " };
                    println!(
                        "{}{} -> cluster: {}, server: {}",
                        mark, ctx.display_name, ctx.cluster, ctx.server
                    );
                }
                return Ok(());
            }
            CliCommand::Update { check, channel } => {
                return run_update(check, channel);
            }
            CliCommand::Toolbox => {
                let state = views::ToolboxViewState::new();
                println!("SRElens Toolbox Status:");
                for tool in &state.tools {
                    let status = if tool.installed {
                        format!(
                            "available ({})",
                            tool.version.as_deref().unwrap_or("unknown version")
                        )
                    } else if tool.required {
                        "missing (required)".to_string()
                    } else {
                        "not installed (optional)".to_string()
                    };
                    let path_info = tool
                        .path
                        .as_deref()
                        .map(|p| format!(" [{}]", p))
                        .unwrap_or_default();
                    println!("  {:<8} : {}{}", tool.name, status, path_info);
                }
                return Ok(());
            }
            CliCommand::Skill { subcommand } => {
                return run_skill_command(subcommand);
            }
        }
    }

    // Install panic hook to restore terminal on panic
    let default_panic = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        pop_key_enhancement(&mut stdout());
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), LeaveAlternateScreen, DisableMouseCapture);
        default_panic(panic_info);
    }));

    // Setup terminal
    enable_raw_mode()?;
    let mut stdout = stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    push_key_enhancement(&mut stdout);
    let mut cleanup_guard = TerminalCleanupGuard { defused: false };
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // Initialize event loop and application state
    let mut events = EventHandler::new(Duration::from_millis(250));

    // Parse target deep link if provided
    let parsed_target = cli.target.as_deref().and_then(|t| DeepLink::parse(t).ok());

    let target_context = cli.context.or_else(|| match &parsed_target {
        Some(DeepLink::Cluster { context }) => Some(context.clone()),
        Some(DeepLink::Resource { context, .. }) if !context.is_empty() => Some(context.clone()),
        Some(DeepLink::View { context, .. }) => context.clone(),
        _ => None,
    });

    let target_namespace = cli.namespace.or_else(|| match &parsed_target {
        Some(DeepLink::Resource { namespace, .. }) => namespace.clone(),
        Some(DeepLink::View { namespace, .. }) => namespace.clone(),
        _ => None,
    });

    let initial_resource = match &parsed_target {
        Some(DeepLink::Resource { kind, .. }) => {
            commands::resolve_command(kind).and_then(|t| match t {
                commands::CommandTarget::Resource(k) => Some(k),
                _ => None,
            })
        }
        Some(DeepLink::View { target, .. }) => match target {
            commands::CommandTarget::Resource(k) => Some(k.clone()),
            _ => None,
        },
        _ => None,
    };

    let mut app = App::new(
        target_context,
        target_namespace,
        cli.all_namespaces,
        initial_resource,
        kubeconfig_paths,
        events.tx.clone(),
    )
    .await
    .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;

    if parsed_target.is_none() && app.tui_config.show_feature_banner {
        app.modal = Some(ui::Modal::FeatureBanner {
            show_on_startup: true,
            update_available: app.tui_config.update_available.clone(),
        });
    }

    if app.tui_config.check_updates {
        app.spawn_update_check();
    }

    if let Some(link) = parsed_target {
        let _ = app.navigate_deep_link(&link).await;
    }

    // Main TUI Event Loop
    while app.is_running {
        terminal.draw(|f| app.render(f))?;

        if let Some(first_event) = events.recv().await {
            let mut current_event = Some(first_event);
            let mut batch_count = 0;

            while let Some(event) = current_event {
                match event {
                    AppEvent::Key(key) => {
                        app.handle_key_event(key).await;
                    }
                    AppEvent::Mouse(mouse) => {
                        use crossterm::event::MouseEventKind;
                        match mouse.kind {
                            MouseEventKind::ScrollUp => {
                                // Scrolling moves content under a screen-anchored
                                // drag selection; drop the stale highlight.
                                app.screen_selection = None;
                                match &mut app.active_view {
                                    app::ActiveView::Assistant => app.assistant_state.scroll_up(3),
                                    app::ActiveView::Logs(logs) => logs.scroll_up(3),
                                    app::ActiveView::Describe(desc) => desc.scroll_up(3),
                                    app::ActiveView::Yaml(yaml) => yaml.scroll_up(3),
                                    app::ActiveView::Table(table) => table.select_prev(),
                                    app::ActiveView::Helm(helm) => helm.select_prev(),
                                    app::ActiveView::HelmDetail(detail) => {
                                        if detail.active_tab == views::HelmDetailTab::Revisions {
                                            detail.select_prev_revision();
                                        } else {
                                            detail.scroll_up(3);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            MouseEventKind::ScrollDown => {
                                app.screen_selection = None;
                                match &mut app.active_view {
                                    app::ActiveView::Assistant => {
                                        app.assistant_state.scroll_down(3)
                                    }
                                    app::ActiveView::Logs(logs) => logs.scroll_down(3),
                                    app::ActiveView::Describe(desc) => desc.scroll_down(3),
                                    app::ActiveView::Yaml(yaml) => yaml.scroll_down(3),
                                    app::ActiveView::Table(table) => table.select_next(),
                                    app::ActiveView::Helm(helm) => helm.select_next(),
                                    app::ActiveView::HelmDetail(detail) => {
                                        if detail.active_tab == views::HelmDetailTab::Revisions {
                                            detail.select_next_revision();
                                        } else {
                                            detail.scroll_down(3);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            _ => {
                                app.handle_mouse(mouse).await;
                            }
                        }
                    }
                    AppEvent::Paste(text) => {
                        app.handle_paste(text);
                    }
                    AppEvent::Resize(_, _) => {}
                    AppEvent::Tick => {
                        app.handle_tick();
                    }
                    AppEvent::StreamEvent { channel, payload } => {
                        app.handle_stream_event(channel, payload);
                    }
                    AppEvent::ActionResult { title, result } => {
                        let (action, event_ctx) = if let Some((act, c)) = title.split_once(':') {
                            (act, Some(c))
                        } else {
                            (title.as_str(), None)
                        };

                        match result {
                            Ok(msg) => {
                                if action == "cluster_info_updated"
                                    || title == "cluster_info_updated"
                                {
                                    app.handle_cluster_info_update_for_context(event_ctx, &msg);
                                } else if action == "cluster_overview_updated"
                                    || title == "cluster_overview_updated"
                                {
                                    app.handle_cluster_overview_update(&msg);
                                } else if action == "crds_updated" || title == "crds_updated" {
                                    app.handle_crds_update_for_context(event_ctx, &msg);
                                } else if title == "update_available" {
                                    app.handle_update_available(&msg);
                                } else if action.starts_with("ai_") {
                                    let target_state =
                                        app.assistant_state_mut_for_context(event_ctx);

                                    if action == "ai_reply" {
                                        target_state.add_assistant_message(msg);
                                    } else if action == "ai_tool_start" {
                                        let mut parts = msg.splitn(3, '|');
                                        let id = parts.next().unwrap_or_default().to_string();
                                        let tool = parts.next().unwrap_or_default().to_string();
                                        let args = parts.next().unwrap_or_default().to_string();
                                        target_state.add_tool_call_start(id, tool, args);
                                    } else if action == "ai_tool_done" {
                                        let mut parts = msg.splitn(2, '|');
                                        let id = parts.next().unwrap_or_default();
                                        let status_str = parts.next().unwrap_or_default();
                                        let status = if status_str == "ok" {
                                            views::assistant_view::ToolCallStatus::Success
                                        } else {
                                            views::assistant_view::ToolCallStatus::Error(
                                                status_str.to_string(),
                                            )
                                        };
                                        target_state.finish_tool_call(id, status);
                                    } else if action == "ai_session" {
                                        let (target_conv, session_id) =
                                            if let Some((c, s)) = msg.split_once('|') {
                                                (c, s)
                                            } else {
                                                ("", msg.as_str())
                                            };
                                        if target_conv.is_empty()
                                            || target_conv == target_state.conversation_id
                                        {
                                            target_state.cli_resume_id = if session_id.is_empty() {
                                                None
                                            } else {
                                                Some(session_id.to_string())
                                            };
                                        }
                                    } else if action == "ai_usage" {
                                        let parts: Vec<&str> = msg.split('|').collect();
                                        if parts.len() >= 4 {
                                            let prompt = parts[0].parse().unwrap_or(0);
                                            let comp = parts[1].parse().unwrap_or(0);
                                            let cached = parts[2].parse().unwrap_or(0);
                                            let total = parts[3].parse().unwrap_or(prompt + comp);
                                            let duration =
                                                parts.get(4).and_then(|s| s.parse().ok());
                                            target_state.set_token_usage(
                                                views::assistant_view::TokenUsage {
                                                    prompt_tokens: prompt,
                                                    completion_tokens: comp,
                                                    cached_tokens: cached,
                                                    total_tokens: total,
                                                    duration_ms: duration,
                                                },
                                            );
                                        }
                                    } else if action == "ai_chunk" {
                                        target_state.append_stream_chunk(&msg);
                                    } else if action == "ai_status" {
                                        target_state.set_status(msg);
                                    } else if action == "ai_done" {
                                        target_state.finish_turn();
                                    }
                                } else if action == "pod_metrics_updated"
                                    || title == "pod_metrics_updated"
                                {
                                    app.handle_pod_metrics_update_for_context(event_ctx, &msg);
                                } else if action == "node_metrics_updated"
                                    || title == "node_metrics_updated"
                                {
                                    app.handle_node_metrics_update_for_context(event_ctx, &msg);
                                } else if title.starts_with("yaml_applied") {
                                    app.handle_yaml_applied(&title, &msg);
                                } else {
                                    if title.starts_with("helm_rollback:")
                                        || title.starts_with("helm_uninstall:")
                                    {
                                        app.refresh_helm_releases();
                                        if let app::ActiveView::HelmDetail(detail) =
                                            &app.active_view
                                        {
                                            let name = detail.release_name.clone();
                                            let ns = detail.namespace.clone();
                                            app.reload_helm_detail(&name, &ns);
                                        }
                                    }
                                    app.set_toast(msg, theme::Theme::status_ok());
                                }
                            }
                            Err(err) => {
                                if action == "cluster_info_updated"
                                    || action == "cluster_info_failed"
                                    || title == "cluster_info_updated"
                                    || title == "cluster_info_failed"
                                {
                                    app.handle_cluster_info_failure_for_context(event_ctx, &err);
                                } else if action == "crds_updated"
                                    || action == "crds_failed"
                                    || title == "crds_updated"
                                    || title == "crds_failed"
                                {
                                    app.handle_crds_failed_for_context(event_ctx, &err);
                                } else if action == "cluster_overview_updated"
                                    || title == "cluster_overview_updated"
                                {
                                    // Best-effort: ignore if cluster overview cannot connect
                                } else if action == "pod_metrics_updated"
                                    || action == "node_metrics_updated"
                                    || title == "pod_metrics_updated"
                                    || title == "node_metrics_updated"
                                {
                                    // Best-effort: ignore if metrics-server is unavailable
                                } else if action.starts_with("ai_") {
                                    let target_state =
                                        app.assistant_state_mut_for_context(event_ctx);
                                    target_state
                                        .append_stream_chunk(&format!("\n[Error: {}]", err));
                                    target_state.finish_turn();
                                    app.set_toast(err, theme::Theme::status_error());
                                } else if title.starts_with("yaml_error") {
                                    app.handle_yaml_error(&err);
                                } else {
                                    app.set_toast(err, theme::Theme::status_error());
                                }
                            }
                        }
                    }
                    AppEvent::CrdInstancesResult {
                        context,
                        namespace,
                        crd,
                        result,
                    } => {
                        match result {
                            Ok(rows) => app
                                .handle_crd_instances_update_for(&context, &namespace, &crd, &rows),
                            Err(err) => app
                                .handle_crd_instances_failed_for(&context, &namespace, &crd, &err),
                        }
                    }
                    AppEvent::LineageResult {
                        context,
                        kind,
                        name,
                        result,
                    } => {
                        app.handle_lineage_result_for(&context, &kind, &name, result);
                    }
                    AppEvent::NodeInspectorResult {
                        context,
                        node_name,
                        result,
                    } => {
                        app.handle_node_inspector_result_for(&context, &node_name, result);
                    }
                    AppEvent::TopologyResult {
                        context,
                        namespaces,
                        result,
                    } => {
                        app.handle_topology_result(&context, namespaces, result);
                    }
                    AppEvent::GpuInfoResult { context, result } => {
                        app.handle_gpu_info_result(&context, result);
                    }
                    AppEvent::HelmReleasesResult {
                        context,
                        namespace,
                        result,
                    } => {
                        app.handle_helm_releases_result(&context, &namespace, result);
                    }
                    AppEvent::HelmDetailResult {
                        context,
                        namespace,
                        name,
                        revision,
                        result,
                    } => {
                        app.handle_helm_detail_result(
                            &context, &namespace, &name, revision, result,
                        );
                    }
                    AppEvent::ArgoApplicationsChunk {
                        context,
                        is_remote_hub,
                        hub_context,
                        chunk,
                    } => {
                        app.handle_argo_applications_chunk(
                            &context,
                            is_remote_hub,
                            hub_context,
                            chunk,
                        );
                    }
                    AppEvent::ArgoDiskSnapshot {
                        context,
                        result,
                        written_at,
                        hub_context,
                    } => {
                        app.handle_argo_disk_snapshot(&context, result, written_at, hub_context);
                    }
                    AppEvent::ArgoApplicationsResult {
                        context,
                        is_remote_hub,
                        hub_context,
                        result,
                    } => {
                        app.handle_argo_applications_result(
                            &context,
                            is_remote_hub,
                            hub_context,
                            result,
                        );
                    }
                    AppEvent::ArgoDetailResult {
                        context,
                        namespace,
                        name,
                        result,
                    } => {
                        app.handle_argo_detail_result(&context, &namespace, &name, result);
                    }
                    AppEvent::ArgoActionResult { action, result } => {
                        app.handle_argo_action_result(&action, result);
                    }
                    AppEvent::BgpResult { context, result } => {
                        app.handle_bgp_result(&context, result);
                    }
                    AppEvent::ChangedTriageResult {
                        context,
                        namespace,
                        result,
                    } => {
                        app.handle_changed_triage_result(&context, namespace.as_deref(), result);
                    }
                    AppEvent::ChangedQuickRcaResult { key, result } => {
                        app.handle_changed_quick_rca_result(&key, result);
                    }
                    AppEvent::ChangedCauseResult { key, result } => {
                        app.handle_changed_cause_result(&key, result);
                    }
                    AppEvent::AgentConsent(pending) => app.consents.push(pending),
                    AppEvent::ModelsLoaded { key, result } => {
                        app.handle_models_loaded(&key, result)
                    }
                }

                if !app.is_running {
                    break;
                }

                batch_count += 1;
                if batch_count >= 256 {
                    break;
                }

                current_event = events.try_recv().ok();
            }
        }

        // The selected `:changed` row's GitHub cause, asked once per rollout.
        app.ensure_changed_cause();

        // Handle external tool suspend actions ($EDITOR, Pod shell, etc.)
        // Refuse an edit with nothing to edit before leaving the screen, so a
        // failed fetch reads as its reason, not a flash and "No YAML documents".
        if matches!(app.requires_terminal_suspend, Some(SuspendAction::EditYaml))
            && app.refuse_edit_without_manifest()
        {
            app.requires_terminal_suspend = None;
        }
        if let Some(action) = app.requires_terminal_suspend.take() {
            // 1. Pause background event listener and wait for it to release stdin
            events.pause();
            tokio::time::sleep(Duration::from_millis(20)).await;
            while events.try_recv().is_ok() {}

            // Temporarily restore terminal for external interactive session on primary screen
            pop_key_enhancement(terminal.backend_mut());
            disable_raw_mode()?;
            execute!(
                terminal.backend_mut(),
                LeaveAlternateScreen,
                DisableMouseCapture,
                DisableBracketedPaste
            )?;
            execute!(std::io::stdout(), Show)?;
            let _ = terminal.flush();
            let _ = std::io::stdout().flush();

            // 2. Run external action
            match action {
                SuspendAction::EditYaml => {
                    let (editor_res, res_kind, res_ns) =
                        if let app::ActiveView::Yaml(yaml) = &mut app.active_view {
                            (
                                yaml.spawn_editor(),
                                yaml.resource_kind.clone(),
                                yaml.namespace.clone(),
                            )
                        } else {
                            (Ok(None), String::new(), None)
                        };

                    match editor_res {
                        Ok(Some(new_yaml)) => {
                            let ctx = app.active_context.clone();
                            let active_ns = app.active_namespace.clone();
                            let fallback_ns = res_ns.as_deref().or_else(|| {
                                if active_ns.is_empty() || active_ns == "all" {
                                    None
                                } else {
                                    Some(active_ns.as_str())
                                }
                            });

                            let client = match app.client_cache.get(&ctx).await {
                                Ok(c) => Some(c),
                                Err(e) => {
                                    app.handle_yaml_error(&format!("Cluster connect error: {}", e));
                                    None
                                }
                            };

                            if let Some(client) = client {
                                match srelens_kube::manifest::split_documents(&new_yaml) {
                                    Ok(docs) if !docs.is_empty() => {
                                        // The documents are consumed by the apply, so the
                                        // copy the invalidation reads is taken first. One
                                        // result comes back per document, in order.
                                        let applied_from = docs.clone();
                                        let results = srelens_kube::manifest::apply_documents(
                                            &client,
                                            docs,
                                            fallback_ns,
                                            true,
                                        )
                                        .await;
                                        let applied_docs: Vec<_> =
                                            results.iter().filter(|d| d.applied).collect();
                                        let failed_docs: Vec<_> =
                                            results.iter().filter(|d| !d.applied).collect();

                                        // Every applied document, in ITS namespace — not the
                                        // view's (`app::applied_document_scopes`).
                                        app.invalidate_applied_documents(
                                            &applied_from,
                                            fallback_ns,
                                            &results,
                                        );

                                        if failed_docs.is_empty() && !applied_docs.is_empty() {
                                            let updated_names: Vec<String> = applied_docs
                                                .iter()
                                                .map(|d| format!("{}/{}", d.kind, d.name))
                                                .collect();
                                            let msg = format!(
                                                "Updated {} in cluster",
                                                updated_names.join(", ")
                                            );
                                            if let app::ActiveView::Yaml(yaml) =
                                                &mut app.active_view
                                            {
                                                yaml.commit_content(new_yaml);
                                            }
                                            app.handle_yaml_applied(
                                                &format!(
                                                    "yaml_applied:{}:{}",
                                                    res_kind,
                                                    res_ns.as_deref().unwrap_or("")
                                                ),
                                                &msg,
                                            );
                                        } else if !applied_docs.is_empty() {
                                            let applied_names: Vec<String> = applied_docs
                                                .iter()
                                                .map(|d| format!("{}/{}", d.kind, d.name))
                                                .collect();
                                            let error_msgs: Vec<String> = failed_docs
                                                .iter()
                                                .map(|d| {
                                                    let err = d
                                                        .error
                                                        .as_deref()
                                                        .unwrap_or("unknown apply error");
                                                    if !d.kind.is_empty() && !d.name.is_empty() {
                                                        format!("{}/{}: {}", d.kind, d.name, err)
                                                    } else {
                                                        err.to_string()
                                                    }
                                                })
                                                .collect();
                                            if let app::ActiveView::Yaml(yaml) =
                                                &mut app.active_view
                                            {
                                                yaml.commit_content(new_yaml);
                                            }
                                            app.handle_yaml_partial_applied(
                                                &applied_names.join(", "),
                                                &error_msgs.join("; "),
                                            );
                                        } else {
                                            let errors: Vec<String> = failed_docs
                                                .iter()
                                                .map(|d| {
                                                    let err = d
                                                        .error
                                                        .as_deref()
                                                        .unwrap_or("unknown apply error");
                                                    if !d.kind.is_empty() && !d.name.is_empty() {
                                                        format!("{}/{}: {}", d.kind, d.name, err)
                                                    } else {
                                                        err.to_string()
                                                    }
                                                })
                                                .collect();
                                            app.handle_yaml_error(&errors.join("; "));
                                        }
                                    }
                                    Ok(_) => {
                                        app.handle_yaml_error("No YAML documents found in file");
                                    }
                                    Err(e) => {
                                        app.handle_yaml_error(&format!("YAML parse error: {}", e));
                                    }
                                }
                            }
                        }
                        Ok(None) => {
                            app.set_toast(
                                "No changes made in $EDITOR".to_string(),
                                theme::Theme::status_dim(),
                            );
                        }
                        Err(e) => {
                            app.set_toast(
                                format!("Editor error: {}", e),
                                theme::Theme::status_error(),
                            );
                        }
                    }
                }
                SuspendAction::PodShell {
                    pod,
                    namespace,
                    container,
                } => {
                    let target_ns = namespace
                        .as_deref()
                        .unwrap_or(app.active_namespace.as_str());
                    if let Err(e) = views::ExecRunner::run_pod_shell(
                        &app.active_context,
                        target_ns,
                        &pod,
                        container.as_deref(),
                        None,
                    ) {
                        app.set_toast(e, theme::Theme::status_error());
                    }
                }
                SuspendAction::DebugShell {
                    pod,
                    namespace,
                    container,
                } => {
                    let target_ns = namespace
                        .as_deref()
                        .unwrap_or(app.active_namespace.as_str());
                    if let Err(e) = views::ExecRunner::run_debug_shell(
                        &app.active_context,
                        target_ns,
                        &pod,
                        container.as_deref(),
                    ) {
                        app.set_toast(e, theme::Theme::status_error());
                    }
                }
                SuspendAction::NodeShell { node } => {
                    if let Err(e) = views::ExecRunner::run_node_shell(&app.active_context, &node) {
                        app.set_toast(e, theme::Theme::status_error());
                    }
                }
                SuspendAction::NodeSsh { destination } => {
                    if let Err(e) = views::ExecRunner::run_node_ssh(&destination) {
                        app.set_toast(e, theme::Theme::status_error());
                    }
                }
            }

            // 3. Flush any leftover leaked sequences from child process (e.g. vim OSC queries)
            #[cfg(unix)]
            unsafe {
                libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
            }

            // 4. Re-enter TUI mode
            enable_raw_mode()?;
            execute!(
                terminal.backend_mut(),
                EnterAlternateScreen,
                ResetColor,
                EnableMouseCapture,
                EnableBracketedPaste
            )?;
            push_key_enhancement(terminal.backend_mut());
            terminal.hide_cursor()?;
            terminal.clear()?;
            let _ = terminal.flush();

            // Drain any pending crossterm events before resuming the event handler
            while crossterm::event::poll(Duration::from_millis(15)).unwrap_or(false) {
                let _ = crossterm::event::read();
            }
            while events.try_recv().is_ok() {}

            // 5. Resume background event listener
            events.resume();
        }
    }

    // Clean exit
    cleanup_guard.defused = true;
    pop_key_enhancement(terminal.backend_mut());
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableBracketedPaste
    )?;
    terminal.show_cursor()?;
    // No agent may still be running in the chat root it removes.
    app.stop_assistant_turns().await;
    crate::agent::cleanup_process_cursor_chats();
    if let Some(home) = srelens_agent::copilot_home() {
        crate::agent::cleanup_process_copilot_sessions(&home);
    }

    Ok(())
}

/// `srectl update` — see `self_update` for why each step is where it is.
///
/// Written as a plain synchronous function: it runs before the terminal is
/// touched and exits, so there is nothing to interleave with.
fn run_update(check_only: bool, channel: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
    // `#[tokio::main]` means this function is called ON a runtime worker
    // thread. `reqwest::blocking` drives its own runtime on a private thread
    // and parks the caller on a channel until it answers; doing that from a
    // worker ties up a thread the runtime owns, and reqwest documents using it
    // from inside a runtime as unsupported. It does not in fact panic here —
    // the command was run end to end against the real API before this was
    // written — but there is no reason to depend on that. Nothing in the update
    // path is async, so it runs on a thread of its own and the question does
    // not arise.
    // `String` rather than `Box<dyn Error>`: the boxed trait object is not
    // `Send`, so it cannot come back across a thread boundary.
    std::thread::spawn(move || update_off_the_runtime(check_only, channel))
        .join()
        .map_err(|_| "the update thread panicked")??;
    Ok(())
}

fn update_off_the_runtime(check_only: bool, channel: Option<String>) -> Result<(), String> {
    use srectl::self_update::{self, Channel, Check, UpdateError};

    // reqwest is built with `rustls-no-provider`, which does NOT pick a
    // provider on its own: building a client without one panics inside
    // reqwest's runtime thread, which surfaces as "event loop thread panicked"
    // and tells the user nothing. Elsewhere in the app a kube client is built
    // first and leaves a provider installed as a side effect; `update` runs
    // before anything touches a cluster, so it has to say so itself.
    //
    // `ring` to match kube-rs. Installing a SECOND provider would be worse than
    // installing none: rustls refuses to choose between two and panics on the
    // first handshake. `Err` here means one is already installed, which is the
    // state we want.
    let _ = rustls::crypto::ring::default_provider().install_default();

    let current = env!("CARGO_PKG_VERSION");
    // Default to the channel this binary came from, so `update` keeps someone
    // where they are instead of quietly moving a dev user onto stable.
    let requested = channel.is_some();
    let channel = match channel {
        Some(name) => Channel::parse(&name)
            .ok_or_else(|| format!("unknown channel {name:?} — use \"stable\" or \"dev\""))?,
        None => Channel::of_version(current),
    };
    let exe =
        std::env::current_exe().map_err(|e| format!("could not find this binary on disk: {e}"))?;
    // After a recovery this process is still reported as running from the
    // displaced name; updating that path would leave the real one alone.
    let exe = self_update::installed_path(&exe);

    let fetch = |url: &str| -> Result<Vec<u8>, UpdateError> {
        let client = reqwest::blocking::Client::builder()
            .user_agent(concat!("srectl/", env!("CARGO_PKG_VERSION")))
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map_err(|e| UpdateError::Download(e.to_string()))?;
        let response = client
            .get(url)
            .send()
            .map_err(|e| UpdateError::Download(e.to_string()))?;
        if !response.status().is_success() {
            return Err(UpdateError::Download(format!(
                "{} for {url}",
                response.status()
            )));
        }
        response
            .bytes()
            .map(|b| b.to_vec())
            .map_err(|e| UpdateError::Download(e.to_string()))
    };

    // Errors are printed here rather than returned. `main` reports a
    // `Box<dyn Error>` with its DEBUG formatting, so returning one turns a
    // written-out sentence into `Download("404 Not Found for https://…")` —
    // the quotes and the variant name are noise, and the message is the part
    // that tells the user what to do.
    let plan = match self_update::plan(current, channel, requested, exe.clone(), &fetch) {
        Ok(Check::Available(plan)) => *plan,
        Ok(Check::UpToDate { channel, .. }) => {
            println!(
                "srectl {current} is the latest {} release.",
                channel.as_str()
            );
            return Ok(());
        }
        Ok(Check::AheadOfChannel { channel, latest }) => {
            // Only this channel was consulted, so that is all that can be
            // claimed. Naming the other one turns a dead end into a next step.
            print!(
                "srectl {current} is ahead of the latest {} release ({latest}); there is no {} update to install.",
                channel.as_str(),
                channel.as_str()
            );
            match channel {
                Channel::Stable => println!(" Try `srectl update --channel dev`."),
                Channel::Dev => println!(),
            }
            return Ok(());
        }
        Err(error) => fail(error),
    };

    if check_only {
        // The hint has to carry the channel when it is not the default one, or
        // copying the line installs from a channel the user did not ask about —
        // which for a stable binary checking dev is the whole point of asking.
        let flag = if channel == Channel::of_version(current) {
            String::new()
        } else {
            format!(" --channel {}", channel.as_str())
        };
        println!(
            "srectl {} is available (you have {}).\n  {}\nRun `srectl update{}` to install it.",
            plan.latest, plan.current, plan.archive_url, flag
        );
        return Ok(());
    }

    let verb = if self_update::is_newer(&plan.current, &plan.latest) {
        "Updating"
    } else {
        "Switching"
    };
    println!(
        "{verb} srectl {} -> {} ({} channel)…",
        plan.current,
        plan.latest,
        channel.as_str()
    );
    let signer = match self_update::apply(&plan, &fetch) {
        Ok(signer) => signer,
        Err(error) => fail(error),
    };
    println!("Installed {} to {}", plan.latest, exe.display());
    // What was proved, in the terms the install guide uses to check a
    // download by hand: the key's full fingerprint.
    println!("Verified: its checksums are signed by srelens release key {signer}.");
    Ok(())
}

/// Report an update failure the way a command-line tool should: the sentence
/// the error carries, on stderr, and a non-zero status so a script wrapping
/// this can tell.
fn fail(error: srectl::self_update::UpdateError) -> ! {
    eprintln!("srectl: {error}");
    std::process::exit(1);
}

fn run_skill_command(
    subcommand: Option<cli::SkillSubcommand>,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::ai_skills::{
        builtin_skills, delete_skill, fallback_name_from_url, fetch_skill_url, list_all_skills,
        load_skill_or_builtin, load_user_skills_dir, parse_skill_content, to_markdown,
        user_skill_file, validate_custom_skill_name, validate_name, write_skill_atomic,
    };
    use crate::cli::SkillSubcommand;
    use std::io::{IsTerminal, Read};

    let subcmd = subcommand.unwrap_or(SkillSubcommand::List { json: false });

    match subcmd {
        SkillSubcommand::Path => {
            println!("{}", load_user_skills_dir().display());
            Ok(())
        }
        SkillSubcommand::List { json } => {
            let dir = load_user_skills_dir();
            let skills = list_all_skills(&dir).map_err(|e| format!("{e}"))?;

            if json {
                println!("{}", serde_json::to_string_pretty(&skills)?);
                return Ok(());
            }

            if skills.is_empty() {
                println!("No diagnostic skills found.");
                return Ok(());
            }

            println!("{:<24} {:<10} {}", "NAME", "TYPE", "DESCRIPTION");
            println!("{}", "-".repeat(70));
            for s in &skills {
                let kind = if s.overrides_builtin {
                    "override"
                } else if s.builtin {
                    "builtin"
                } else {
                    "user"
                };
                println!("{:<24} {:<10} {}", s.name, kind, s.description);
            }
            println!("\nUse 'srectl skill show <NAME>' to view instructions, or 'srectl skill path' for storage.");
            Ok(())
        }
        SkillSubcommand::Show { name, raw } => {
            validate_name(&name).map_err(|e| format!("{e}"))?;
            let dir = load_user_skills_dir();
            let skill = load_skill_or_builtin(&dir, &name).map_err(|e| format!("{e}"))?;

            if raw {
                println!("{}", to_markdown(&skill));
                return Ok(());
            }

            let meta = list_all_skills(&dir)
                .map_err(|e| format!("{e}"))?
                .into_iter()
                .find(|m| m.name == name);

            let kind = if meta.as_ref().map_or(false, |m| m.overrides_builtin) {
                "override"
            } else if meta.as_ref().map_or(false, |m| m.builtin) {
                "builtin"
            } else {
                "user"
            };

            let path_str = meta
                .and_then(|m| m.path)
                .unwrap_or_else(|| "(built-in playbook)".to_string());

            println!("{:<14} {}", "Name:", skill.name);
            println!("{:<14} {}", "Type:", kind);
            println!("{:<14} {}", "Path:", path_str);
            println!("{:<14} {}", "Description:", skill.description);
            println!("\nInstructions:");
            println!("{}", "-".repeat(70));
            println!("{}", skill.body.trim());
            Ok(())
        }
        SkillSubcommand::Add {
            name,
            file,
            url,
            desc,
        } => {
            if file.is_some() && url.is_some() {
                return Err("cannot specify both --file and --url".into());
            }

            let (content, fallback_name) = if let Some(path) = file {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("could not read file {}: {e}", path.display()))?;
                let fb = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_string());
                (text, fb)
            } else if let Some(ref url_str) = url {
                let text = fetch_skill_url(url_str).map_err(|e| format!("{e}"))?;
                let fb = fallback_name_from_url(url_str);
                (text, fb)
            } else {
                if std::io::stdin().is_terminal() {
                    return Err(
                        "no skill content provided: specify --file <PATH>, --url <URL>, or pipe content via stdin"
                            .into(),
                    );
                }
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                if buf.trim().is_empty() {
                    return Err("stdin was empty".into());
                }
                (buf, None)
            };

            let effective_name = name.as_deref().or(fallback_name.as_deref());
            let mut skill = parse_skill_content(&content, effective_name, desc.as_deref())
                .map_err(|e| format!("{e}"))?;

            if let Some(n) = name {
                skill.name = n;
            }
            if let Some(d) = desc {
                skill.description = d;
            }

            validate_custom_skill_name(&skill.name).map_err(|e| format!("{e}"))?;

            let dir = load_user_skills_dir();
            let is_builtin = builtin_skills().iter().any(|b| b.name == skill.name);
            let saved_path = write_skill_atomic(&dir, &skill).map_err(|e| format!("{e}"))?;

            if is_builtin {
                println!(
                    "Added skill '{}' (overriding built-in playbook) at {}",
                    skill.name,
                    saved_path.display()
                );
            } else {
                println!("Added skill '{}' at {}", skill.name, saved_path.display());
            }

            Ok(())
        }
        SkillSubcommand::Delete { name } => {
            validate_name(&name).map_err(|e| format!("{e}"))?;
            let dir = load_user_skills_dir();
            let is_builtin = builtin_skills().iter().any(|b| b.name == name);
            let had_user_file = user_skill_file(&dir, &name).is_some();

            if !is_builtin && !had_user_file {
                return Err(format!("skill '{name}' not found").into());
            }

            if is_builtin && !had_user_file {
                return Err(format!(
                    "cannot delete built-in skill '{name}' (built-in playbooks cannot be deleted)"
                )
                .into());
            }

            delete_skill(&dir, &name).map_err(|e| format!("{e}"))?;

            if is_builtin && had_user_file {
                println!(
                    "Deleted user override for built-in skill '{name}' (restored built-in playbook)."
                );
            } else {
                println!("Deleted skill '{name}'.");
            }

            Ok(())
        }
    }
}
