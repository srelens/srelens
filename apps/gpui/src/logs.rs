//! What a pod last wrote: the Logs screen.
//!
//! One read of `k8s.podLogs` for one container of one pod: its last
//! [`LINES`] lines, or those of the run before its last restart, which is
//! where a pod that crash-loops says why it died. Nothing follows the log
//! and nothing is kept: a reader reads again with Refresh.

use gpui_kit::base::{h_flex, v_flex, StyledExt as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::label::Label;
use gpui_kit::component::tab::TabBar;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::{div, px, AnyElement, Context, FocusHandle, ListState, Window};
use serde_json::{json, Value};

use crate::backend::Backend;
use crate::components::{LogView, ReadFailure, StateLine};

/// How many lines are read, counted back from the newest.
pub const LINES: i64 = 500;

/// The container whose log is read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// What the backend is asked for the cluster by: its pinned ID.
    pub asks: String,
    /// The cluster's name, as the navigation shows it.
    pub cluster: String,
    pub namespace: String,
    pub pod: String,
    /// The API server refuses a pod with several containers unless one is
    /// named, so one always is.
    pub container: String,
}

impl Target {
    /// The container of `pod`, a row of `k8s.listPods`, that a reader means
    /// by the pod's log: its first that is not an init container, or its
    /// first. None when the row names no container.
    pub fn of(asks: &str, cluster: &str, pod: &Value) -> Option<Self> {
        let text = |of: &Value, key: &str| of[key].as_str().unwrap_or_default().to_string();
        let containers = pod["containers"].as_array()?;
        let app = containers.iter().find(|one| one["kind"] != "init");
        let container = text(app.or(containers.first())?, "name");
        Some(Self {
            asks: asks.to_string(),
            cluster: cluster.to_string(),
            namespace: text(pod, "namespace"),
            pod: text(pod, "name"),
            container,
        })
    }
}

/// What `k8s.podLogs` is asked for `target`: its last lines, or the last of
/// the run before (`previous`).
pub fn asks(target: &Target, previous: bool) -> Value {
    json!({
        "context": target.asks,
        "namespace": target.namespace,
        "pod": target.pod,
        "container": target.container,
        "tail_lines": LINES,
        "previous": previous,
    })
}

/// What was read of the log so far.
enum Read {
    Reading,
    Done(String),
    Failed(String),
}

/// The Logs screen: the last lines of one container, or the word that none
/// was chosen.
pub struct Logs {
    target: Option<Target>,
    /// Whether the run before the last restart is the one read.
    previous: bool,
    /// How many times it was read: an answer to an earlier read is late.
    asked: usize,
    read: Read,
    scroll: ListState,
    /// The log's hold on the keyboard.
    focus: FocusHandle,
}

impl Logs {
    pub fn new(target: Option<Target>, cx: &mut Context<Self>) -> Self {
        Self {
            target,
            previous: false,
            asked: 0,
            read: Read::Reading,
            scroll: LogView::scroll(),
            focus: cx.focus_handle(),
        }
    }

    /// Put the keyboard on the log: the control that opened this screen is
    /// gone by the time it is drawn.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    /// Read the log again, as an answer to this time of asking.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        let Some(target) = &self.target else {
            return;
        };
        self.asked += 1;
        self.read = Read::Reading;
        let asked = self.asked;
        let answer = cx
            .global::<Backend>()
            .call::<Value>("k8s.podLogs", asks(target, self.previous));
        cx.spawn(async move |this, cx| {
            let wrote = answer
                .await
                .and_then(|answer| match answer["logs"].as_str() {
                    Some(logs) => Ok(logs.to_string()),
                    None => Err("k8s.podLogs answered without the log".to_string()),
                });
            // The reader may have left the screen meanwhile.
            this.update(cx, |this, cx| this.arrived(asked, wrote, cx))
                .ok();
        })
        .detach();
        cx.notify();
    }

    /// Read the other run.
    fn turn(&mut self, previous: bool, cx: &mut Context<Self>) {
        if self.previous != previous {
            self.previous = previous;
            self.load(cx);
        }
    }

    /// The answer to the read numbered `asked`. One of an earlier time is
    /// late: the reader asked again, or for the other run, since.
    fn arrived(&mut self, asked: usize, read: Result<String, String>, cx: &mut Context<Self>) {
        if asked != self.asked {
            return;
        }
        self.read = match read {
            Ok(wrote) => {
                // The newest line is the one a reader came for.
                self.scroll.reset(wrote.lines().count());
                self.scroll.scroll_to_end();
                Read::Done(wrote)
            }
            Err(reason) => Read::Failed(reason),
        };
        cx.notify();
    }

    /// How many lines are shown, and whether they are all there are.
    fn counted(&self, lines: usize) -> String {
        let count = match lines {
            1 => "1 line".to_string(),
            lines => format!("{lines} lines"),
        };
        match (lines as i64 >= LINES, self.previous) {
            (true, false) => format!("The last {count} of this run"),
            (true, true) => format!("The last {count} of the run before the last restart"),
            (false, false) => format!("{count}, all this run wrote"),
            (false, true) => format!("{count}, all the run before the last restart wrote"),
        }
    }
}

impl Render for Logs {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = v_flex().size_full().min_h_0();
        let title = || Label::new("Logs").text_xl().font_semibold();
        let Some(target) = &self.target else {
            return page.p_5().gap_3().child(title()).child(StateLine::new(
                "page-state",
                "No pod is chosen. Pick a pod in Pods and press Logs in its pane to read what it last wrote.",
            ));
        };
        let Target {
            cluster,
            namespace,
            pod,
            container,
            ..
        } = target;
        let run = TabBar::new("runs")
            .segmented()
            .children(["Last run", "Previous run"])
            .selected_index(usize::from(self.previous))
            .on_click(cx.listener(|this, to: &usize, _, cx| this.turn(*to == 1, cx)));
        let head = h_flex()
            .flex_none()
            .min_h(px(32.))
            .mx_5()
            .mt_4()
            .gap_3()
            .child(title())
            // Whose log this is, cut where the row has no room for it.
            .child(
                StateLine::new(
                    "logs-of",
                    format!("{pod} · {container} · {namespace} · {cluster}"),
                )
                .one_line(),
            )
            .child(div().flex_1())
            .child(h_flex().id("run").test_support().flex_none().child(run))
            .child(
                Button::new("refresh")
                    .outline()
                    .label("Refresh")
                    .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
            );
        let said = |text: String| {
            div()
                .px_5()
                .child(StateLine::new("page-state", text))
                .into_any_element()
        };
        let body: AnyElement = match &self.read {
            Read::Reading => said(format!("Reading what {pod} last wrote")),
            // The API server's refusal when there is no run before, or
            // what it wrote is gone.
            Read::Failed(reason)
                if self.previous
                    && reason.contains("previous terminated container")
                    && reason.contains("not found") =>
            {
                said(format!("{pod} has no earlier run to read."))
            }
            Read::Failed(reason) => div()
                .px_5()
                .child(ReadFailure::new(
                    format!("The log of {pod} could not be read."),
                    reason.clone(),
                    cx.listener(|this, _, _, cx| this.load(cx)),
                ))
                .into_any_element(),
            Read::Done(wrote) if wrote.is_empty() => said(match self.previous {
                false => format!("{pod} wrote nothing in this run."),
                true => format!("{pod} wrote nothing in the run before its last restart."),
            }),
            Read::Done(wrote) => v_flex()
                .flex_1()
                .min_h_0()
                .gap_3()
                .child(div().flex_none().px_5().child(StateLine::new(
                    "logs-count",
                    self.counted(wrote.lines().count()),
                )))
                .child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(LogView::new("log", wrote.clone(), &self.scroll).keys(&self.focus)),
                )
                .into_any_element(),
        };
        page.gap_3().child(head).child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use gpui_kit::base::Root;
    use gpui_kit::prelude::*;
    use gpui_kit::test::{TestEventExt as _, TestWindowExt as _};
    use gpui_kit::{
        px, size, App, Entity, MouseButton, Role, TestAppContext, Window, WindowHandle,
    };
    use serde_json::{json, Value};
    use srelens_kube::client_cache::ClientCache;
    use srelens_kube::test_support::fake_api;

    use super::{asks, Logs, Target, LINES};
    use crate::backend::Backend;
    use crate::fixtures::backend_answering;

    type Opened = (WindowHandle<Root>, Entity<Logs>);

    /// The Logs screen alone in a window, with nothing asked.
    fn open(cx: &mut TestAppContext, target: Option<Target>) -> Opened {
        cx.update(gpui_kit::init);
        let mut logs = None;
        let window = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
            let view = cx.new(|cx| Logs::new(target, cx));
            logs = Some(view.clone());
            Root::new(view, window, cx)
        });
        (window, logs.unwrap())
    }

    fn see<R>(
        cx: &mut TestAppContext,
        opened: &Opened,
        look: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> R {
        cx.update_window(opened.0.into(), |_, window, cx| {
            window.render_frame(cx);
            look(window, cx)
        })
        .unwrap()
    }

    /// Wait for an answer from the backend's own threads, in real time.
    fn until(cx: &mut TestAppContext, opened: &Opened, done: impl Fn(&mut Window) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if see(cx, opened, |window, _| done(window)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the screen never got there");
    }

    type Asked = Arc<Mutex<Vec<Value>>>;

    /// Stand in for the cluster's logs with `answer`, which is told whether
    /// the run before was asked for. Gives what was asked.
    fn answering(
        cx: &mut TestAppContext,
        answer: impl Fn(bool) -> Result<&'static str, &'static str> + Send + Sync + 'static,
    ) -> Asked {
        let asked = Asked::default();
        let record = asked.clone();
        cx.update(|cx| {
            cx.set_global(backend_answering(move |capability, input| {
                assert_eq!(capability, "k8s.podLogs");
                record.lock().unwrap().push(input.clone());
                let wrote = answer(input["previous"] == true);
                wrote
                    .map(|logs| json!({ "logs": logs }))
                    .map_err(String::from)
            }))
        });
        cx.executor().allow_parking();
        asked
    }

    fn called(window: &Window, id: &'static str) -> Option<String> {
        let found = window.try_find(id)?;
        found.label().map(str::to_string)
    }

    /// Read, and wait until something other than "Reading" is said.
    fn read(cx: &mut TestAppContext, opened: &Opened) {
        cx.update(|cx| opened.1.update(cx, |logs, cx| logs.load(cx)));
        settle(cx, opened);
    }

    fn settle(cx: &mut TestAppContext, opened: &Opened) {
        until(cx, opened, |window| {
            let state = called(window, "page-state").unwrap_or_default();
            window.try_find("log").is_some() || (!state.is_empty() && !state.starts_with("Reading"))
        });
    }

    /// Press the run a screen reader calls `run`.
    fn press_run(cx: &mut TestAppContext, opened: &Opened, run: &str) {
        see(cx, opened, |window, cx| {
            let tabs = window.within("run").find_all_by_role(Role::Tab);
            let tab = tabs.iter().find(|tab| tab.label() == Some(run));
            let at = tab.expect("offered").bounds().center();
            window.pointer_down(at, MouseButton::Left, cx);
            window.pointer_up(at, MouseButton::Left, cx);
        })
    }

    fn run(window: &mut Window) -> Vec<String> {
        let tabs = window.within("run").find_all_by_role(Role::Tab);
        let shown = tabs.iter().filter(|tab| tab.selected() == Some(true));
        shown
            .filter_map(|tab| tab.label().map(str::to_string))
            .collect()
    }

    #[gpui_kit::test]
    fn a_pods_last_lines_are_read_and_shown_with_whose_they_are(cx: &mut TestAppContext) {
        let asked = answering(cx, |_| Ok("starting\nlistening on :8080\n"));
        let opened = open(cx, Some(worker()));
        read(cx, &opened);
        see(cx, &opened, |window, _| {
            assert_eq!(
                called(window, "logs-of").as_deref(),
                Some("ledger-worker-7f88 · worker · payments · kind-demo")
            );
            assert_eq!(called(window, "log").as_deref(), Some("Log, 2 lines"));
            // Fewer than were asked for: all there is.
            assert_eq!(
                called(window, "logs-count").as_deref(),
                Some("2 lines, all this run wrote")
            );
            assert_eq!(run(window), ["Last run"]);
            assert!(window.try_find("page-state").is_none());
        });
        assert_eq!(*asked.lock().unwrap(), [asks(&worker(), false)]);

        // Refresh reads again.
        see(cx, &opened, |window, cx| window.click("refresh", cx));
        until(cx, &opened, |_| asked.lock().unwrap().len() == 2);
        assert_eq!(asked.lock().unwrap()[1], asks(&worker(), false));
    }

    #[gpui_kit::test]
    fn as_many_lines_as_were_asked_for_are_said_to_be_the_last_of_more(cx: &mut TestAppContext) {
        let full: &'static str = "a line\n".repeat(LINES as usize).leak();
        answering(cx, move |_| Ok(full));
        let opened = open(cx, Some(worker()));
        read(cx, &opened);
        see(cx, &opened, |window, _| {
            assert_eq!(
                called(window, "logs-count").as_deref(),
                Some("The last 500 lines of this run")
            );
        });
    }

    /// Where a pod that crash-loops says why it died.
    #[gpui_kit::test]
    fn the_run_before_the_last_restart_is_read_on_request_and_said_to_be_that(
        cx: &mut TestAppContext,
    ) {
        let asked = answering(cx, |previous| match previous {
            true => Ok("FATAL: no database\n"),
            false => Ok("starting\nlistening\n"),
        });
        let opened = open(cx, Some(worker()));
        read(cx, &opened);
        press_run(cx, &opened, "Previous run");
        until(cx, &opened, |window| {
            called(window, "log").as_deref() == Some("Log, 1 line")
        });
        see(cx, &opened, |window, _| {
            assert_eq!(run(window), ["Previous run"]);
            assert_eq!(
                called(window, "logs-count").as_deref(),
                Some("1 line, all the run before the last restart wrote")
            );
        });
        assert_eq!(asked.lock().unwrap()[1], asks(&worker(), true));
        // Refresh keeps the run.
        see(cx, &opened, |window, cx| window.click("refresh", cx));
        until(cx, &opened, |_| asked.lock().unwrap().len() == 3);
        assert_eq!(asked.lock().unwrap()[2], asks(&worker(), true));
        press_run(cx, &opened, "Last run");
        until(cx, &opened, |window| {
            called(window, "log").as_deref() == Some("Log, 2 lines")
        });
    }

    #[gpui_kit::test]
    fn a_pod_that_wrote_nothing_is_said_to_have_written_nothing(cx: &mut TestAppContext) {
        answering(cx, |_| Ok(""));
        let opened = open(cx, Some(worker()));
        read(cx, &opened);
        let state =
            |cx: &mut TestAppContext| see(cx, &opened, |window, _| called(window, "page-state"));
        assert_eq!(
            state(cx).as_deref(),
            Some("ledger-worker-7f88 wrote nothing in this run.")
        );
        see(cx, &opened, |window, _| {
            assert!(window.try_find("log").is_none())
        });
        press_run(cx, &opened, "Previous run");
        until(cx, &opened, |window| {
            called(window, "page-state").is_some_and(|state| state.contains("before"))
        });
        assert_eq!(
            state(cx).as_deref(),
            Some("ledger-worker-7f88 wrote nothing in the run before its last restart.")
        );
    }

    #[gpui_kit::test]
    fn a_log_that_cannot_be_read_says_why_and_reads_again_on_request(cx: &mut TestAppContext) {
        const REFUSAL: &str = "pods \"ledger-worker-7f88\" is forbidden: User \"dev\" cannot get resource \"pods/log\"";
        let asked = answering(cx, |_| Err(REFUSAL));
        let opened = open(cx, Some(worker()));
        read(cx, &opened);
        see(cx, &opened, |window, cx| {
            assert_eq!(
                called(window, "page-state").as_deref(),
                Some("The log of ledger-worker-7f88 could not be read.")
            );
            assert_eq!(called(window, "load-error").as_deref(), Some(REFUSAL));
            // The other run may still be readable.
            assert_eq!(run(window), ["Last run"]);
            window.click("retry", cx);
        });
        until(cx, &opened, |_| asked.lock().unwrap().len() == 2);
    }

    /// Not after a redraw or two: a reader must not see the oldest lines
    /// first and then be moved.
    #[gpui_kit::test]
    fn the_newest_line_is_in_view_on_the_first_frame_the_log_is_drawn(cx: &mut TestAppContext) {
        let mut wrote = String::new();
        for at in 0..400 {
            wrote.push_str(&format!("line {at}\n"));
        }
        wrote.push_str("the newest line\n");
        let wrote: &'static str = wrote.leak();
        answering(cx, move |_| Ok(wrote));
        let opened = open(cx, Some(worker()));
        cx.update(|cx| opened.1.update(cx, |logs, cx| logs.load(cx)));
        for _ in 0..500 {
            cx.run_until_parked();
            let newest = see(cx, &opened, |window, _| {
                let log = window.try_find("log")?.bounds();
                let said = gpui_kit::base::test_support::texts(window);
                let newest = said.iter().find(|one| one.text() == "the newest line");
                Some(
                    newest
                        .is_some_and(|one| one.visible() && one.bounds().bottom() <= log.bottom()),
                )
            });
            match newest {
                Some(in_view) => return assert!(in_view, "drawn at the oldest line first"),
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        panic!("the log was never drawn");
    }

    /// What a pod's row says of its containers is what `Target::of` reads:
    /// if the two disagreed, the Logs button would be gone from every pod
    /// and nothing would say so. So: the real registry's row.
    #[test]
    fn the_container_is_chosen_from_what_the_real_capability_says_of_a_pod() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ClientCache::new_many(vec![]);
        let registry = srelens_registry::build_registry_with_paths_and_settings(
            cache.clone(),
            vec![],
            Some(dir.path().join("settings.json")),
        );
        let backend = Backend::new(registry).unwrap();
        backend.wait(async {
            let (client, _) = fake_api(|_| {
                json!({ "kind": "PodList", "apiVersion": "v1", "metadata": {}, "items": [{
                    "metadata": {
                        "name": "ledger-worker-7f88", "namespace": "payments",
                        "creationTimestamp": "2026-12-27T08:00:00Z",
                    },
                    "spec": {
                        "initContainers": [{ "name": "migrate", "image": "acme/migrate:1" }],
                        "containers": [
                            { "name": "worker", "image": "acme/worker:1" },
                            { "name": "metrics", "image": "acme/metrics:1" },
                        ],
                    },
                    "status": { "phase": "Running" },
                }] })
            });
            cache.preload("kind-demo", client).await;
        });
        let pods = crate::kinds::of("pods").unwrap();
        let listed = backend.wait(backend.list(pods, "kind-demo", &[])).unwrap();
        let containers = listed.rows[0]["containers"].as_array().unwrap();
        let containers: Vec<_> = containers
            .iter()
            .map(|one| (one["name"].as_str().unwrap(), one["kind"].as_str().unwrap()))
            .collect();
        assert_eq!(
            containers,
            [("worker", "app"), ("metrics", "app"), ("migrate", "init")]
        );
        assert_eq!(
            Target::of("kind-demo", "kind-demo", &listed.rows[0]),
            Some(worker())
        );
    }

    /// The API server refuses the run before in these words when a
    /// container never restarted, and when what it wrote before is gone.
    /// Either is ordinary, not a fault, and neither is told from the other.
    #[gpui_kit::test]
    fn a_container_with_no_earlier_run_to_read_is_said_to_have_none(cx: &mut TestAppContext) {
        const NONE: &str = "ApiError: previous terminated container \"worker\" in pod \"ledger-worker-7f88\" not found: BadRequest (Status { status: Some(Failure), code: 400 })";
        answering(cx, |previous| match previous {
            true => Err(NONE),
            false => Ok("starting\n"),
        });
        let opened = open(cx, Some(worker()));
        read(cx, &opened);
        press_run(cx, &opened, "Previous run");
        until(cx, &opened, |window| {
            called(window, "page-state").is_some_and(|state| !state.starts_with("Reading"))
        });
        see(cx, &opened, |window, _| {
            assert_eq!(
                called(window, "page-state").as_deref(),
                Some("ledger-worker-7f88 has no earlier run to read.")
            );
            assert!(window.try_find("load-error").is_none());
            assert_eq!(run(window), ["Previous run"]);
        });
        // The same words about the last run are a fault like any other.
        answering(cx, |_| Err(NONE));
        read(cx, &opened);
        press_run(cx, &opened, "Last run");
        until(cx, &opened, |window| {
            window.try_find("load-error").is_some()
        });
    }

    /// The reader asked for the other run, or again, before the first
    /// answer came: that answer is not the one to show.
    #[gpui_kit::test]
    fn an_answer_to_an_earlier_read_is_not_shown(cx: &mut TestAppContext) {
        answering(cx, |_| Ok("the run shown\n"));
        let opened = open(cx, Some(worker()));
        read(cx, &opened);
        cx.update(|cx| {
            opened.1.update(cx, |logs, cx| {
                let late = logs.asked - 1;
                logs.arrived(late, Ok("the other run\nsecond line\n".into()), cx);
                logs.arrived(late, Err("late refusal".into()), cx);
            })
        });
        see(cx, &opened, |window, _| {
            assert_eq!(called(window, "log").as_deref(), Some("Log, 1 line"));
            assert!(window.try_find("load-error").is_none());
        });
    }

    #[gpui_kit::test]
    fn with_no_pod_chosen_the_screen_says_how_to_choose_one_and_asks_nothing(
        cx: &mut TestAppContext,
    ) {
        let asked = answering(cx, |_| Ok("unasked"));
        let opened = open(cx, None);
        cx.update(|cx| opened.1.update(cx, |logs, cx| logs.load(cx)));
        cx.run_until_parked();
        see(cx, &opened, |window, _| {
            assert_eq!(
                called(window, "page-state").as_deref(),
                Some("No pod is chosen. Pick a pod in Pods and press Logs in its pane to read what it last wrote.")
            );
            assert!(window.try_find("refresh").is_none());
            assert!(window.try_find("run").is_none());
        });
        assert!(asked.lock().unwrap().is_empty());
    }

    fn worker() -> Target {
        Target {
            asks: "kind-demo".into(),
            cluster: "kind-demo".into(),
            namespace: "payments".into(),
            pod: "ledger-worker-7f88".into(),
            container: "worker".into(),
        }
    }

    /// Every field of the capability's input has a default, so one named
    /// wrongly reads the wrong run or the wrong container and says nothing.
    /// So: the real registry, and what reaches the API server.
    #[test]
    fn the_api_server_is_asked_for_the_last_lines_of_the_container_and_for_the_run_before_on_request(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let cache = ClientCache::new_many(vec![]);
        let registry = srelens_registry::build_registry_with_paths_and_settings(
            cache.clone(),
            vec![],
            Some(dir.path().join("settings.json")),
        );
        let backend = Backend::new(registry).unwrap();
        let requests = backend.wait(async {
            let (client, requests) = fake_api(|_| json!("started"));
            cache.preload("kind-demo", client).await;
            requests
        });

        // Not the capability's own default, which a misnamed field would
        // fall back to unseen.
        assert_ne!(LINES, 200);
        for previous in [false, true] {
            requests.lock().unwrap().clear();
            let answer =
                backend.wait(backend.call::<Value>("k8s.podLogs", asks(&worker(), previous)));
            assert!(answer.is_ok(), "{answer:?}");
            let seen = requests.lock().unwrap();
            assert_eq!(seen.len(), 1);
            assert_eq!(
                seen[0].path,
                "/api/v1/namespaces/payments/pods/ledger-worker-7f88/log"
            );
            let query = seen[0].query.split('&').filter(|one| !one.is_empty());
            let mut query: Vec<&str> = query.collect();
            query.sort_unstable();
            let mut expected = vec!["container=worker", "tailLines=500"];
            if previous {
                expected.push("previous=true");
                expected.sort_unstable();
            }
            assert_eq!(query, expected);
        }
    }

    #[test]
    fn a_pods_log_is_that_of_its_first_container_that_is_not_an_init_container() {
        let pod = |containers: Value| json!({ "name": "web", "namespace": "checkout", "containers": containers });
        let named =
            |pod: &Value| Target::of("id-1", "kind-demo", pod).map(|target| target.container);
        let one = |name: &str, kind: &str| json!({ "name": name, "kind": kind });
        assert_eq!(
            Target::of("id-1", "kind-demo", &pod(json!([one("app", "app")]))),
            Some(Target {
                asks: "id-1".into(),
                cluster: "kind-demo".into(),
                namespace: "checkout".into(),
                pod: "web".into(),
                container: "app".into(),
            })
        );
        let several = pod(json!([
            one("migrate", "init"),
            one("proxy", "sidecar"),
            one("app", "app"),
            one("metrics", "app")
        ]));
        assert_eq!(named(&several).as_deref(), Some("proxy"));
        // Only init containers: the first of them.
        assert_eq!(
            named(&pod(json!([one("migrate", "init")]))).as_deref(),
            Some("migrate")
        );
        // A row that names no container has no log to ask for.
        assert_eq!(named(&pod(json!([]))), None);
        assert_eq!(
            named(&json!({ "name": "web", "namespace": "checkout" })),
            None
        );
    }
}
