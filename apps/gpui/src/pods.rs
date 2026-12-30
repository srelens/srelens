//! The Pods screen: the pods of one cluster.
//!
//! Written down before the screen:
//!
//! - **Primary task.** See every pod of the cluster and tell at a glance
//!   which are not well.
//! - **What it knows.** One read of `k8s.listPods` over every namespace,
//!   taken when the screen opens and when the reader asks again. Nothing is
//!   watched yet, so the rows are as old as that read.
//! - **States.** Reading; a read that failed, in the cluster's own words,
//!   with a way to try again; a cluster with no pods, which is an absence
//!   and not a failure; pods.
//! - **Keyboard path.** Refresh and Try again are kit buttons, so Tab
//!   reaches them; the table is the kit's.

use gpui_kit::base::{h_flex, v_flex, StyledExt as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::label::Label;
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableState};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::{div, px, AnyElement, App, Context, Entity, SharedString, Window};
use srelens_kube::workloads::PodSummary;

use crate::backend::Backend;
use crate::components::{ReadFailure, StateLine, StatusMark};
use crate::status::{pod_status, Tone};

/// How far a read of the pods has got. The rows themselves are the table's.
enum Read {
    Reading,
    /// In the cluster's words.
    Failed(String),
    Done,
}

/// The columns, in the design's order: key, heading and width. The first
/// takes whatever width the others leave.
const COLUMNS: [(&str, &str, f32); 6] = [
    ("name", "Name", 260.),
    ("namespace", "Namespace", 180.),
    ("status", "Status", 190.),
    ("ready", "Ready", 80.),
    ("restarts", "Restarts", 90.),
    ("age", "Age", 80.),
];
const STATUS: usize = 2;

/// One pod, as its row shows it.
struct Row {
    /// One text per column: what is drawn and what a screen reader reads.
    cells: [SharedString; COLUMNS.len()],
    tone: Tone,
}

impl Row {
    fn of(pod: PodSummary) -> Self {
        let (status, tone) = pod_status(&pod.phase, &pod.status, &pod.waiting_reason);
        Self {
            // ponytail: the age is as old as the read. A live age comes with
            // the watch, from the row's creation time.
            cells: [
                pod.name,
                pod.namespace,
                status,
                pod.ready,
                pod.restarts.to_string(),
                pod.age,
            ]
            .map(SharedString::from),
            tone,
        }
    }
}

/// The pods the kit's table draws.
pub struct Rows {
    cluster: SharedString,
    rows: Vec<Row>,
    reading: bool,
}

impl TableDelegate for Rows {
    fn columns_count(&self, _: &App) -> usize {
        COLUMNS.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let (key, name, width) = COLUMNS[col_ix];
        Column::new(key, name).width(px(width))
    }

    fn fill_column(&self, col_ix: usize, _: &App) -> bool {
        col_ix == 0
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let row = &self.rows[row_ix];
        let text = row.cells[col_ix].clone();
        if col_ix == STATUS {
            StatusMark::new(text, row.tone).into_any_element()
        } else {
            div().truncate().child(text).into_any_element()
        }
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        Some(self.rows[row_ix].cells[col_ix].clone())
    }

    fn loading(&self, _: &App) -> bool {
        self.reading
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        // The table asks for this whenever it has no rows, and it has none
        // while they are read: nothing is known to be empty yet.
        if self.reading {
            return div().into_any_element();
        }
        let empty = format!("No pods in any namespace of {}.", self.cluster);
        div()
            .p_5()
            .child(StateLine::new("page-state", empty))
            .into_any_element()
    }
}

pub struct PodsScreen {
    /// The name the cluster is listed under: what the reader is told.
    cluster: SharedString,
    /// What the backend is asked by, which is the cluster and no other.
    asks: String,
    read: Read,
    table: Entity<TableState<Rows>>,
}

impl PodsScreen {
    /// The screen for `cluster`, saying its pods are being read. Reading them
    /// is [`PodsScreen::load`], so a test can show a state without a backend.
    /// `asks` is what the backend is asked by.
    pub fn new(
        cluster: impl Into<SharedString>,
        asks: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cluster = cluster.into();
        let rows = Rows {
            cluster: cluster.clone(),
            rows: Vec::new(),
            reading: true,
        };
        Self {
            cluster,
            asks: asks.into(),
            read: Read::Reading,
            table: cx.new(|cx| TableState::new(rows, window, cx)),
        }
    }

    /// Ask the backend for the cluster's pods and show them when they arrive.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.show(Read::Reading, Vec::new(), cx);
        // Every namespace: choosing some of them comes with the picker.
        let pods = cx.global::<Backend>().pods(&self.asks, "");
        cx.spawn(async move |this, cx| {
            let result = pods.await;
            // The reader may have left the screen, or chosen another cluster,
            // while the pods were read: then there is nothing to show them on.
            this.update(cx, |this, cx| this.loaded(result, cx)).ok();
        })
        .detach();
    }

    /// Show what a read of the pods came back with.
    pub fn loaded(&mut self, result: Result<Vec<PodSummary>, String>, cx: &mut Context<Self>) {
        match result {
            Ok(pods) => self.show(Read::Done, pods.into_iter().map(Row::of).collect(), cx),
            Err(reason) => self.show(Read::Failed(reason), Vec::new(), cx),
        }
    }

    fn show(&mut self, read: Read, rows: Vec<Row>, cx: &mut Context<Self>) {
        let reading = matches!(read, Read::Reading);
        self.read = read;
        self.table.update(cx, |table, cx| {
            let shown = table.delegate_mut();
            shown.rows = rows;
            shown.reading = reading;
            cx.notify();
        });
        cx.notify();
    }
}

impl Render for PodsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cluster = &self.cluster;
        let listed = matches!(self.read, Read::Done);
        let count = match self.table.read(cx).delegate().rows.len() {
            1 => "1 pod".to_string(),
            n => format!("{n} pods"),
        };
        let head = h_flex()
            // As tall as the refresh button, so nothing moves when it arrives.
            .h(px(32.))
            .flex_none()
            .mx_5()
            .mt_4()
            .gap_3()
            .child(Label::new("Pods").text_xl().font_semibold())
            .children(listed.then(|| StateLine::new("pods-count", count)))
            .child(div().flex_1())
            .child(StateLine::new("pods-scope", "All namespaces"))
            .children(listed.then(|| {
                Button::new("refresh")
                    .outline()
                    .label("Refresh")
                    .on_click(cx.listener(|this, _, _, cx| this.load(cx)))
            }));
        let body: AnyElement = match &self.read {
            Read::Failed(reason) => div()
                .px_5()
                .child(ReadFailure::new(
                    format!("The pods of {cluster} could not be listed."),
                    reason.clone(),
                    cx.listener(|this, _, _, cx| this.load(cx)),
                ))
                .into_any_element(),
            read => v_flex()
                .flex_1()
                .min_h_0()
                .gap_3()
                .children(matches!(read, Read::Reading).then(|| {
                    div().px_5().child(StateLine::new(
                        "page-state",
                        format!("Reading the pods of {cluster}"),
                    ))
                }))
                // The table is the page's region, not a card on it: it runs
                // to the edges, under one hairline.
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            DataTable::new(&self.table)
                                .bordered(false)
                                .accessibility_label(format!("Pods of {cluster}")),
                        ),
                )
                .into_any_element(),
        };
        v_flex()
            .id("pods")
            .test_support()
            .size_full()
            .gap_3()
            .child(head)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::base::test_support::texts;
    use gpui_kit::base::Root;
    use gpui_kit::test::{TestQueryExt, TestWindowExt};
    use gpui_kit::{px, size, App, AppContext, Entity, Role, TestAppContext, Window, WindowHandle};
    use serde_json::{json, Value};
    use srelens_kube::workloads::PodSummary;

    use super::PodsScreen;
    use crate::fixtures::{backend_listing_pods, pod, pods};

    type Opened = (WindowHandle<Root>, Entity<PodsScreen>);

    /// The screen alone in a window, for `kind-demo`, with nothing read yet.
    fn open(cx: &mut TestAppContext) -> Opened {
        cx.update(gpui_kit::init);
        let mut screen = None;
        let window = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
            let view = cx.new(|cx| PodsScreen::new("kind-demo", "kind-demo", window, cx));
            screen = Some(view.clone());
            Root::new(view, window, cx)
        });
        (window, screen.unwrap())
    }

    /// The screen after a read came back with `result`.
    fn showing(cx: &mut TestAppContext, result: Result<Vec<Value>, &str>) -> Opened {
        let opened = open(cx);
        let result = result.map(rows_of).map_err(String::from);
        cx.update(|cx| opened.1.update(cx, |screen, cx| screen.loaded(result, cx)));
        opened
    }

    fn rows_of(listed: Vec<Value>) -> Vec<PodSummary> {
        listed
            .into_iter()
            .map(|pod| serde_json::from_value(pod).unwrap())
            .collect()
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

    /// Each pod's row as a screen reader reads it: its cells, in order.
    fn rows(window: &mut Window) -> Vec<String> {
        window
            .find_all_by_role(Role::Row)
            .iter()
            .filter_map(|row| row.label().map(str::to_string))
            .collect()
    }

    fn label(window: &Window, id: &'static str) -> Option<String> {
        window
            .try_find(id)
            .and_then(|found| found.label().map(str::to_string))
    }

    fn drawn(window: &Window) -> Vec<String> {
        texts(window)
            .iter()
            .filter(|text| text.visible())
            .map(|text| text.text().to_string())
            .collect()
    }

    #[gpui_kit::test]
    fn while_the_pods_are_read_the_screen_says_so_and_offers_nothing_to_press(
        cx: &mut TestAppContext,
    ) {
        let opened = open(cx);
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("Reading the pods of kind-demo")
            );
            assert!(rows(window).is_empty());
            assert!(window.try_find("refresh").is_none());
            assert!(window.try_find("retry").is_none());
        });
    }

    #[gpui_kit::test]
    fn each_pod_is_a_row_of_what_kubectl_would_say_about_it(cx: &mut TestAppContext) {
        // A row from a backend that sends no kubectl word: the screen works
        // the word out as the current app does.
        let mut creating = pod("batch", "import-x2k", "Pending", "");
        creating["waitingReason"] = json!("ContainerCreating");
        let opened = showing(
            cx,
            Ok(vec![
                pod("payments", "api-7d9", "Running", "Running"),
                pod("payments", "legacy-4wc", "Running", "CrashLoopBackOff"),
                creating,
            ]),
        );
        see(cx, &opened, |window, _| {
            assert_eq!(
                rows(window),
                [
                    "api-7d9, payments, Running, 1/1, 0, 3d",
                    "legacy-4wc, payments, CrashLoopBackOff, 0/1, 7, 3d",
                    "import-x2k, batch, ContainerCreating, 0/1, 7, 3d",
                ]
            );
            let columns: Vec<_> = window
                .find_all_by_role(Role::ColumnHeader)
                .iter()
                .map(|column| column.label().unwrap_or_default().to_string())
                .collect();
            assert_eq!(
                columns,
                ["Name", "Namespace", "Status", "Ready", "Restarts", "Age"]
            );
            // The status is drawn as its word, after its dot.
            let words = drawn(window);
            for word in ["Running", "CrashLoopBackOff", "ContainerCreating"] {
                assert!(words.iter().any(|drawn| drawn == word), "{word}: {words:?}");
            }
            assert_eq!(label(window, "pods-count").as_deref(), Some("3 pods"));
            assert_eq!(
                label(window, "pods-scope").as_deref(),
                Some("All namespaces")
            );
            assert!(window.try_find("page-state").is_none());
            assert_eq!(label(window, "refresh").as_deref(), Some("Refresh"));
        });
    }

    #[gpui_kit::test]
    fn the_heading_stays_where_it_is_when_the_pods_arrive(cx: &mut TestAppContext) {
        let scope = |cx: &mut TestAppContext, opened: &Opened| {
            see(cx, opened, |window, _| window.find("pods-scope").bounds())
        };
        let reading = open(cx);
        let before = scope(cx, &reading);
        let listed = showing(
            cx,
            Ok(vec![pod("payments", "api-7d9", "Running", "Running")]),
        );
        let after = scope(cx, &listed);
        // The refresh button arrives beside it and is taller than the text.
        assert_eq!(before.top(), after.top());
        assert!(before.right() > after.right());
    }

    #[gpui_kit::test]
    fn the_table_fills_the_screen_and_only_the_heading_is_set_in(cx: &mut TestAppContext) {
        let listed = showing(
            cx,
            Ok(vec![pod("payments", "api-7d9", "Running", "Running")]),
        );
        see(cx, &listed, |window, _| {
            let screen = window.find("pods").bounds();
            let rows = window.find_all_by_role(Role::Row);
            for row in [rows.first().unwrap(), rows.last().unwrap()] {
                let row = row.bounds();
                assert_eq!((row.left(), row.right()), (screen.left(), screen.right()));
            }
            let count = window.find("pods-count").bounds();
            assert!(count.left() - screen.left() >= px(16.), "{count:?}");
            assert!(count.top() - screen.top() >= px(12.), "{count:?}");
        });
    }

    #[gpui_kit::test]
    fn one_pod_is_counted_as_one(cx: &mut TestAppContext) {
        let opened = showing(
            cx,
            Ok(vec![pod("payments", "api-7d9", "Running", "Running")]),
        );
        see(cx, &opened, |window, _| {
            assert_eq!(label(window, "pods-count").as_deref(), Some("1 pod"));
        });
    }

    #[gpui_kit::test]
    fn a_cluster_with_no_pods_says_what_is_empty_and_where(cx: &mut TestAppContext) {
        let opened = showing(cx, Ok(vec![]));
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("No pods in any namespace of kind-demo.")
            );
            assert!(rows(window).is_empty());
            assert!(window.try_find("load-error").is_none());
            // The cluster may have pods a moment later.
            assert!(window.try_find("refresh").is_some());
        });
    }

    #[gpui_kit::test]
    fn a_read_that_failed_gives_the_clusters_reason_and_a_way_to_try_again(
        cx: &mut TestAppContext,
    ) {
        let reason =
            "pods is forbidden: User \"dev\" cannot list resource \"pods\" at the cluster scope";
        let opened = showing(cx, Err(reason));
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("The pods of kind-demo could not be listed.")
            );
            assert_eq!(label(window, "load-error").as_deref(), Some(reason));
            assert_eq!(label(window, "retry").as_deref(), Some("Try again"));
            assert!(rows(window).is_empty());
            assert!(window.try_find("pods-count").is_none());
            // One way to read again, not two.
            assert!(window.try_find("refresh").is_none());
        });
    }

    #[gpui_kit::test]
    fn try_again_and_refresh_each_read_the_pods_again_through_the_backend(cx: &mut TestAppContext) {
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        let opened = open(cx);
        cx.update(|cx| {
            cx.set_global(backend_listing_pods(vec![], move |asked| {
                assert_eq!(*asked, json!({ "context": "kind-demo", "namespace": "" }));
                match counted.fetch_add(1, Ordering::SeqCst) {
                    0 => Err("list pods timed out".into()),
                    1 => Ok(pods(&[pod("payments", "api-7d9", "Running", "Running")])),
                    _ => Ok(pods(&[
                        pod("payments", "api-7d9", "Running", "Running"),
                        pod("payments", "api-9qq", "Pending", "ContainerCreating"),
                    ])),
                }
            }))
        });
        // The answers come from the backend's own threads.
        cx.executor().allow_parking();

        cx.update(|cx| opened.1.update(cx, |screen, cx| screen.load(cx)));
        until(cx, &opened, |window| window.try_find("retry").is_some());
        see(cx, &opened, |window, cx| {
            window.click("retry", cx);
            // At once, before any answer: the failure is gone.
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("Reading the pods of kind-demo")
            );
            assert!(window.try_find("load-error").is_none());
        });
        until(cx, &opened, |window| !rows(window).is_empty());
        see(cx, &opened, |window, cx| {
            assert_eq!(rows(window), ["api-7d9, payments, Running, 1/1, 0, 3d"]);
            window.click("refresh", cx);
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("Reading the pods of kind-demo")
            );
        });
        until(cx, &opened, |window| rows(window).len() == 2);
        assert_eq!(reads.load(Ordering::SeqCst), 3);
    }
}
