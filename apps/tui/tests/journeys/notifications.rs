//! Journeys through alerts: the toast, the header badge and `:notifications`.
//!
//! D1 input disorder, D3 late arrivals, D4 boundaries, D5 re-entry, D6
//! truthfulness and D7 narrow screens apply. D2 (ambiguity) does not: there is
//! one command with fixed aliases and no names to collide.
use crossterm::event::{KeyCode, MouseButton, MouseEventKind};
use serde_json::{json, Value};
use srectl::app::ActiveView;
use srectl::commands::ResourceKind;
use srectl::notifications::Level;
use srectl::theme::Theme;
use srectl::views::cost_view::CostViewState;

use crate::common::{self, ch, context_named, key, press, run_command};

fn pod(name: &str, status: &str) -> Value {
    json!({ "name": name, "namespace": "prod", "status": status, "restarts": 0 })
}

fn watch(ctx: &str) -> String {
    format!("watch:{ctx}:prod:pods")
}

/// D1: a person opens the alerts, mashes keys that mean nothing there, clears,
/// closes with `q`, and reopens. Nothing sticks half-open, and a second `:alerts`
/// right after closing works.
#[tokio::test]
async fn journey_alerts_overlay_survives_key_mashing_and_reopening() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.set_toast("it broke".into(), Theme::status_error());

    run_command(&mut app, "alerts").await;
    assert!(app.show_notifications);
    for k in [KeyCode::Down, KeyCode::Up, KeyCode::Tab, KeyCode::Enter, KeyCode::Char(' '), KeyCode::Char('j')] {
        press(&mut app, key(k)).await;
    }
    assert!(app.show_notifications, "keys that mean nothing here do not close it");
    press(&mut app, ch('c')).await;
    assert_eq!(app.notifications.items().count(), 0);
    press(&mut app, ch('q')).await;
    assert!(!app.show_notifications);

    run_command(&mut app, "notifications").await;
    assert!(app.show_notifications, "reopens straight after closing");
}

/// The `failure N` rows on screen, top to bottom. Not the whole screen: the
/// header's unread badge counts down as rows are read.
fn listed(app: &mut srectl::app::App, width: u16, height: u16) -> Vec<u32> {
    common::render_app(app, width, height)
        .split("failure ")
        .skip(1)
        .filter_map(|rest| rest.get(..3)?.parse().ok())
        .collect()
}

/// D1, D4, D7: a person scrolls a long history with the wheel, on a wide and on
/// a narrow screen. The list on screen moves, the dashboard hidden behind it
/// does not, and the wheel stops where the End key does.
#[tokio::test]
async fn journey_the_wheel_scrolls_the_history_and_not_the_view_behind_it() {
    let _settings = common::env::isolate_settings();
    for (width, height) in [(120, 40), (80, 24)] {
        let (mut app, _rx) = common::app().await;
        app.active_view = ActiveView::Cost(CostViewState::new("test-cluster"));
        for i in 100..200 {
            app.notifications.push(Level::Error, "x", format!("failure {i}"));
        }
        run_command(&mut app, "notifications").await;
        let top = listed(&mut app, width, height);
        assert_eq!(top[0], 199, "newest first");

        app.handle_wheel(false);
        assert_eq!(listed(&mut app, width, height)[0], 196, "three rows down");
        app.handle_wheel(true);
        assert_eq!(listed(&mut app, width, height), top, "and back");

        press(&mut app, key(KeyCode::End)).await;
        let end = listed(&mut app, width, height);
        assert_eq!(end.last(), Some(&100), "the oldest");
        app.handle_wheel(false);
        assert_eq!(listed(&mut app, width, height), end, "nothing past the end");
        app.handle_wheel(true);
        assert_eq!(listed(&mut app, width, height).last(), Some(&103), "one notch back moves at once");

        match &app.active_view {
            ActiveView::Cost(cost) => assert_eq!(cost.scroll, 0, "the hidden dashboard stays put"),
            _ => panic!("the view behind the history changed"),
        }
    }
}

/// D1, D5: a person clicks on an alert, or on the help, over a pod list. The pod
/// picked underneath stays picked, dragging still copies the text on screen,
/// and the list takes clicks again once the overlay is closed.
#[tokio::test]
async fn journey_a_click_on_an_overlay_does_not_reach_the_list_behind_it() {
    let _settings = common::env::isolate_settings();
    for (overlay, words) in [("notifications", "failure 2"), ("help", "GPU nodes list")] {
        let (mut app, _rx) = common::app().await;
        let mut table = srectl::views::ResourceTableState::new(ResourceKind::Pods);
        table.set_items(
            (0..20)
                .map(|i| pod(&format!("web-{i}"), "Running"))
                .collect(),
            "",
        );
        table.is_loading = false;
        app.active_view = ActiveView::Table(table);
        for i in 0..8 {
            app.notifications
                .push(Level::Error, "x", format!("failure {i}"));
        }
        let selected = |app: &srectl::app::App| match &app.active_view {
            ActiveView::Table(t) => (t.selected_idx, t.last_viewport_rect.get()),
            _ => panic!("the list is gone"),
        };
        common::render_app(&mut app, 120, 40);
        let (before, list) = selected(&app);

        run_command(&mut app, overlay).await;
        assert!(app.show_notifications || app.show_help, "{overlay} opened");
        let screen = common::render_app(&mut app, 120, 40);
        let (y, line) = screen
            .lines()
            .enumerate()
            .skip(list.y as usize + 3)
            .find(|(_, line)| line.contains(words))
            .unwrap_or_else(|| panic!("{overlay}: no {words:?} in\n{screen}"));
        let x = line[..line.find(words).unwrap()].chars().count() as u16;
        let (y, end) = (y as u16, x + words.len() as u16 - 1);
        let row = (y - list.y - 2) as usize;
        assert!(row < 20, "{overlay}: a pod is behind the words");
        app.handle_mouse(common::click(x, y)).await;
        assert_eq!(
            selected(&app).0,
            before,
            "{overlay}: the hidden list stays put"
        );
        app.handle_mouse(common::mouse(
            MouseEventKind::Drag(MouseButton::Left),
            end,
            y,
        ))
        .await;
        common::render_app(&mut app, 120, 40);
        assert_eq!(app.screen_selection_text.borrow().as_str(), words);
        app.handle_mouse(common::mouse(
            MouseEventKind::Up(MouseButton::Left),
            end,
            y,
        ))
        .await;
        assert!(!app.screen_selecting, "{overlay}: the drag is over");
        let (toast, _, _) = app.toast.clone().expect("a toast");
        assert_eq!(toast, "✓ Copied selection to clipboard", "{overlay}");

        press(&mut app, key(KeyCode::Esc)).await;
        assert!(!app.show_notifications && !app.show_help);
        app.handle_mouse(common::click(x, y)).await;
        assert_eq!(
            selected(&app).0,
            row,
            "{overlay}: closed, so the list is clickable"
        );
    }
}

/// D3: a pod breaks while the overlay is open. It lands in the list at once,
/// and after closing the badge is not left claiming it was read.
#[tokio::test]
async fn journey_an_alert_arriving_while_the_overlay_is_open_is_not_lost() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.handle_stream_event(watch("test-cluster"), json!([pod("web", "Running")]));
    run_command(&mut app, "notifications").await;

    app.handle_stream_event(watch("test-cluster"), json!([pod("web", "CrashLoopBackOff")]));
    let screen = common::render_app(&mut app, 140, 40);
    assert!(screen.contains("prod/web"), "listed while open:\n{screen}");

    press(&mut app, key(KeyCode::Esc)).await;
    assert_eq!(app.notifications.unread(), 1, "arrived after it was read, so still unread");
}

/// D4: nothing at all to report, and far too much.
#[tokio::test]
async fn journey_an_empty_history_and_a_flood_both_render() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    run_command(&mut app, "alerts").await;
    assert!(common::render_app(&mut app, 120, 30).contains("Nothing to report"));

    for i in 0..1000 {
        app.notifications.push(Level::Error, "x", format!("failure {i}"));
    }
    assert!(app.notifications.items().count() <= 200, "history is bounded");
    let screen = common::render_app(&mut app, 120, 30);
    assert!(screen.contains("failure 999"), "newest is shown:\n{screen}");
}

/// D5: alerts follow the cluster you are on. Pods first seen on the other
/// cluster only set its baseline, and one that then breaks alerts there.
#[tokio::test]
async fn journey_switching_clusters_gives_the_new_one_its_own_baseline() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.contexts = vec![context_named("test-cluster"), context_named("staging")];
    app.switch_context("staging".into()).await;

    app.handle_stream_event(watch("staging"), json!([pod("api", "CrashLoopBackOff")]));
    assert_eq!(app.notifications.items().filter(|n| n.message.contains("api")).count(), 0,
        "already broken when first seen: no alert");

    app.handle_stream_event(watch("staging"), json!([pod("api", "Running")]));
    app.handle_stream_event(watch("staging"), json!([pod("api", "Error")]));
    assert!(app.notifications.items().any(|n| n.message.contains("prod/api") && n.level == Level::Error));

    let before = app.notifications.items().count();
    app.handle_stream_event(watch("test-cluster"), json!([pod("old", "Running")]));
    app.handle_stream_event(watch("test-cluster"), json!([pod("old", "Error")]));
    assert_eq!(app.notifications.items().count(), before, "the cluster we left raises nothing");
}

/// D6: failures are reported as failures, with their reason.
#[tokio::test]
async fn journey_a_watch_error_reaches_the_toast_and_the_history() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.current_watch_channel = Some(watch("test-cluster"));
    app.handle_stream_event(watch("test-cluster"), json!({ "error": "connection refused" }));
    let (msg, _, _) = app.toast.clone().expect("a toast");
    assert!(msg.contains("Watch error") && msg.contains("connection refused"), "{msg}");
    assert!(app.notifications.items().any(|n| n.message.contains("connection refused")));
}

/// D7: the header badge and the overlay on a small and a large terminal.
#[tokio::test]
async fn journey_badge_and_overlay_render_at_80x24_and_200x50() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.set_toast("it broke".into(), Theme::status_error());
    for (w, h) in [(80, 24), (200, 50), (40, 10)] {
        assert!(!common::render_app(&mut app, w, h).trim().is_empty());
    }
    assert!(common::render_app(&mut app, 120, 30).contains("! 1"), "the badge is in the header");
    run_command(&mut app, "alerts").await;
    for (w, h) in [(80, 24), (200, 50), (40, 10)] {
        assert!(!common::render_app(&mut app, w, h).trim().is_empty());
    }
}

/// D2: cluster names may contain colons (an EKS context is a whole ARN). Their
/// pods alert like any other cluster's.
#[tokio::test]
async fn journey_a_cluster_whose_name_contains_colons_still_alerts() {
    let _settings = common::env::isolate_settings();
    let arn = "arn:aws:eks:us-east-1:123456789012:cluster/prod";
    let (mut app, _rx) = common::app_with(arn, "prod").await;

    app.handle_stream_event(watch(arn), json!([pod("web", "Running")]));
    app.handle_stream_event(watch(arn), json!([pod("web", "CrashLoopBackOff")]));

    assert_eq!(app.notifications.items().filter(|n| n.message.contains("prod/web")).count(), 1);
}
