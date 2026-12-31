//! The list screen: every resource of one kind in one cluster.
//!
//! One screen for every kind. What a kind is called, how it is asked for and
//! what its columns are is a row of [`crate::kinds::KINDS`]; nothing here
//! names a kind.
//!
//! Written down before the screen:
//!
//! - **Primary task.** See everything of one kind in the cluster, and for a
//!   kind that has a status, tell at a glance which are not well.
//! - **What it knows.** One read of the kind's list capability, over every
//!   namespace for a kind that lives in one, taken when the screen opens and
//!   when the reader asks again. Nothing is watched yet, so the rows are as
//!   old as that read.
//! - **States.** Reading; a read that failed, in the cluster's own words,
//!   with a way to try again; nothing of the kind, which is an absence and
//!   not a failure; rows.
//! - **Keyboard path.** Refresh and Try again are kit buttons, so Tab
//!   reaches them; the table is the kit's.
//!
//! Pods has this screen's shape in a file of its own (`pods.rs`) until it
//! moves onto the table of kinds (#1175).

use gpui_kit::base::{h_flex, v_flex, StyledExt as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::label::Label;
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableState};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::{div, px, AnyElement, App, Context, Entity, SharedString, Window};
use serde_json::Value;

use crate::backend::Backend;
use crate::components::{ReadFailure, StateLine, StatusMark};
use crate::kinds::Kind;
use crate::status::Tone;

/// How far a read of the list has got. The rows themselves are the table's.
enum Read {
    Reading,
    /// In the cluster's words.
    Failed(String),
    Done,
}

/// One resource, as its row shows it: per column, the text that is drawn
/// and read out, and the tone of a status.
struct Row(Vec<(SharedString, Option<Tone>)>);

impl Row {
    fn of(kind: &Kind, resource: &Value) -> Self {
        Self(
            kind.columns
                .iter()
                .map(|column| {
                    let (text, tone) = column.show(resource);
                    (text.into(), tone)
                })
                .collect(),
        )
    }
}

/// The rows the kit's table draws.
pub struct Rows {
    kind: &'static Kind,
    cluster: SharedString,
    rows: Vec<Row>,
    reading: bool,
}

impl TableDelegate for Rows {
    fn columns_count(&self, _: &App) -> usize {
        self.kind.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let column = &self.kind.columns[col_ix];
        Column::new(column.key, column.heading).width(px(column.width))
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
        let (text, tone) = self.rows[row_ix].0[col_ix].clone();
        match tone {
            Some(tone) => StatusMark::new(text, tone).into_any_element(),
            None => div().truncate().child(text).into_any_element(),
        }
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        Some(self.rows[row_ix].0[col_ix].0.clone())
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
        let (many, cluster) = (self.kind.many, &self.cluster);
        let empty = match self.kind.namespaced {
            true => format!("No {many} in any namespace of {cluster}."),
            false => format!("No {many} in {cluster}."),
        };
        div()
            .p_5()
            .child(StateLine::new("page-state", empty))
            .into_any_element()
    }
}

pub struct ResourceList {
    kind: &'static Kind,
    /// The name the cluster is listed under: what the reader is told.
    cluster: SharedString,
    /// What the backend is asked by, which is the cluster and no other.
    asks: String,
    read: Read,
    table: Entity<TableState<Rows>>,
}

impl ResourceList {
    /// The screen for `kind` in `cluster`, saying its rows are being read.
    /// Reading them is [`ResourceList::load`], so a test can show a state
    /// without a backend. `asks` is what the backend is asked by.
    pub fn new(
        kind: &'static Kind,
        cluster: impl Into<SharedString>,
        asks: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cluster = cluster.into();
        let rows = Rows {
            kind,
            cluster: cluster.clone(),
            rows: Vec::new(),
            reading: true,
        };
        Self {
            kind,
            cluster,
            asks: asks.into(),
            read: Read::Reading,
            table: cx.new(|cx| TableState::new(rows, window, cx)),
        }
    }

    /// Ask the backend for the cluster's rows and show them when they arrive.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.show(Read::Reading, Vec::new(), cx);
        let listed = cx.global::<Backend>().list(self.kind, &self.asks);
        cx.spawn(async move |this, cx| {
            let result = listed.await;
            // The reader may have left the screen, or chosen another cluster,
            // while the list was read: then there is nothing to show it on.
            this.update(cx, |this, cx| this.loaded(result, cx)).ok();
        })
        .detach();
    }

    /// Show what a read came back with: each resource as the capability
    /// describes it.
    pub fn loaded(&mut self, result: Result<Vec<Value>, String>, cx: &mut Context<Self>) {
        match result {
            Ok(listed) => {
                let rows = listed.iter().map(|one| Row::of(self.kind, one)).collect();
                self.show(Read::Done, rows, cx)
            }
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

impl Render for ResourceList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (kind, cluster) = (self.kind, &self.cluster);
        let listed = matches!(self.read, Read::Done);
        let count = match self.table.read(cx).delegate().rows.len() {
            1 => format!("1 {}", kind.one),
            n => format!("{n} {}", kind.many),
        };
        let head = h_flex()
            // As tall as the refresh button, so nothing moves when it arrives.
            .h(px(32.))
            .flex_none()
            .mx_5()
            .mt_4()
            .gap_3()
            .child(Label::new(kind.title).text_xl().font_semibold())
            .children(listed.then(|| StateLine::new("list-count", count)))
            .child(div().flex_1())
            // Every namespace, for a kind that lives in one: choosing some of
            // them comes with the picker.
            .children(
                kind.namespaced
                    .then(|| StateLine::new("list-scope", "All namespaces")),
            )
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
                    format!("The {} of {cluster} could not be listed.", kind.many),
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
                        format!("Reading the {} of {cluster}", kind.many),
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
                                .accessibility_label(format!("{} of {cluster}", kind.title)),
                        ),
                )
                .into_any_element(),
        };
        v_flex()
            .id("list")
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

    use super::ResourceList;
    use crate::fixtures::backend_listing_kinds;
    use crate::kinds;

    type Opened = (WindowHandle<Root>, Entity<ResourceList>);

    /// The list of the kind `screen` opens, alone in a window, for
    /// `kind-demo`, with nothing read yet.
    fn open(cx: &mut TestAppContext, screen: &str) -> Opened {
        cx.update(gpui_kit::init);
        let kind = kinds::of(screen).unwrap();
        let mut list = None;
        let window = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
            let view = cx.new(|cx| ResourceList::new(kind, "kind-demo", "kind-demo", window, cx));
            list = Some(view.clone());
            Root::new(view, window, cx)
        });
        (window, list.unwrap())
    }

    /// The list after a read came back with `result`.
    fn showing(cx: &mut TestAppContext, screen: &str, result: Result<Vec<Value>, &str>) -> Opened {
        let opened = open(cx, screen);
        let result = result.map_err(String::from);
        cx.update(|cx| opened.1.update(cx, |list, cx| list.loaded(result, cx)));
        opened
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

    /// Each row as a screen reader reads it: its cells, in order.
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

    /// A deployment as `k8s.listDeployments` describes one.
    fn deployment(namespace: &str, name: &str, ready: &str) -> Value {
        json!({
            "name": name, "namespace": namespace, "ready": ready, "upToDate": 2,
            "available": 2, "age": "3d", "createdAt": "2026-12-27T08:00:00Z",
        })
    }

    /// A node as `k8s.listNodes` describes one.
    fn node(name: &str, status: &str, cordoned: bool) -> Value {
        json!({
            "name": name, "status": status, "unschedulable": cordoned, "roles": "worker",
            "internalIp": "10.0.0.7", "version": "v1.34.1", "age": "41d",
        })
    }

    #[gpui_kit::test]
    fn while_a_list_is_read_the_screen_says_so_and_offers_nothing_to_press(
        cx: &mut TestAppContext,
    ) {
        let opened = open(cx, "deployments");
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("Reading the deployments of kind-demo")
            );
            assert!(drawn(window).iter().any(|text| text == "Deployments"));
            assert!(rows(window).is_empty());
            assert!(window.try_find("list-count").is_none());
            assert!(window.try_find("refresh").is_none());
            assert!(window.try_find("retry").is_none());
        });
    }

    #[gpui_kit::test]
    fn each_resource_is_a_row_of_its_kinds_columns(cx: &mut TestAppContext) {
        let opened = showing(
            cx,
            "deployments",
            Ok(vec![
                deployment("payments", "api", "2/2"),
                deployment("checkout", "cart", "1/2"),
            ]),
        );
        see(cx, &opened, |window, _| {
            assert_eq!(
                rows(window),
                [
                    "api, payments, 2/2, 2, 2, 3d",
                    "cart, checkout, 1/2, 2, 2, 3d"
                ]
            );
            let columns: Vec<_> = window
                .find_all_by_role(Role::ColumnHeader)
                .iter()
                .map(|column| column.label().unwrap_or_default().to_string())
                .collect();
            assert_eq!(
                columns,
                [
                    "Name",
                    "Namespace",
                    "Ready",
                    "Up-to-date",
                    "Available",
                    "Age"
                ]
            );
            assert_eq!(
                label(window, "list-count").as_deref(),
                Some("2 deployments")
            );
            assert_eq!(
                label(window, "list-scope").as_deref(),
                Some("All namespaces")
            );
            assert!(window.try_find("page-state").is_none());
            assert_eq!(label(window, "refresh").as_deref(), Some("Refresh"));
        });
    }

    #[gpui_kit::test]
    fn a_status_is_drawn_as_its_word_and_read_with_the_row(cx: &mut TestAppContext) {
        let opened = showing(
            cx,
            "nodes",
            Ok(vec![
                node("node-a", "Ready", false),
                node("node-b", "Ready", true),
                node("node-c", "NotReady", false),
            ]),
        );
        see(cx, &opened, |window, _| {
            assert_eq!(
                rows(window),
                [
                    "node-a, Ready, worker, 10.0.0.7, v1.34.1, 41d",
                    "node-b, Ready,SchedulingDisabled, worker, 10.0.0.7, v1.34.1, 41d",
                    "node-c, NotReady, worker, 10.0.0.7, v1.34.1, 41d",
                ]
            );
            let words = drawn(window);
            for word in ["Ready", "Ready,SchedulingDisabled", "NotReady"] {
                assert!(words.iter().any(|drawn| drawn == word), "{word}: {words:?}");
            }
            assert_eq!(label(window, "list-count").as_deref(), Some("3 nodes"));
        });
    }

    #[gpui_kit::test]
    fn a_kind_that_lives_in_no_namespace_says_nothing_about_namespaces(cx: &mut TestAppContext) {
        let listed = showing(cx, "nodes", Ok(vec![node("node-a", "Ready", false)]));
        see(cx, &listed, |window, _| {
            assert_eq!(label(window, "list-count").as_deref(), Some("1 node"));
            assert!(window.try_find("list-scope").is_none());
        });
        let empty = showing(cx, "nodes", Ok(vec![]));
        see(cx, &empty, |window, _| {
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("No nodes in kind-demo.")
            );
        });
    }

    #[gpui_kit::test]
    fn a_cluster_with_none_of_a_kind_says_what_is_empty_and_where(cx: &mut TestAppContext) {
        let opened = showing(cx, "configmaps", Ok(vec![]));
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("No ConfigMaps in any namespace of kind-demo.")
            );
            assert!(rows(window).is_empty());
            assert!(window.try_find("load-error").is_none());
            assert_eq!(label(window, "list-count").as_deref(), Some("0 ConfigMaps"));
            // The cluster may have some a moment later.
            assert!(window.try_find("refresh").is_some());
        });
    }

    #[gpui_kit::test]
    fn a_read_that_failed_gives_the_clusters_reason_and_a_way_to_try_again(
        cx: &mut TestAppContext,
    ) {
        let reason = "secrets is forbidden: User \"dev\" cannot list resource \"secrets\" at the cluster scope";
        let opened = showing(cx, "secrets", Err(reason));
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("The secrets of kind-demo could not be listed.")
            );
            assert_eq!(label(window, "load-error").as_deref(), Some(reason));
            assert_eq!(label(window, "retry").as_deref(), Some("Try again"));
            assert!(rows(window).is_empty());
            assert!(window.try_find("list-count").is_none());
            // One way to read again, not two.
            assert!(window.try_find("refresh").is_none());
        });
    }

    #[gpui_kit::test]
    fn the_heading_stays_where_it_is_when_the_rows_arrive(cx: &mut TestAppContext) {
        let scope = |cx: &mut TestAppContext, opened: &Opened| {
            see(cx, opened, |window, _| window.find("list-scope").bounds())
        };
        let reading = open(cx, "deployments");
        let before = scope(cx, &reading);
        let listed = showing(
            cx,
            "deployments",
            Ok(vec![deployment("payments", "api", "2/2")]),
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
            "deployments",
            Ok(vec![deployment("payments", "api", "2/2")]),
        );
        see(cx, &listed, |window, _| {
            let screen = window.find("list").bounds();
            let rows = window.find_all_by_role(Role::Row);
            for row in [rows.first().unwrap(), rows.last().unwrap()] {
                let row = row.bounds();
                assert_eq!((row.left(), row.right()), (screen.left(), screen.right()));
            }
            let count = window.find("list-count").bounds();
            assert!(count.left() - screen.left() >= px(16.), "{count:?}");
            assert!(count.top() - screen.top() >= px(12.), "{count:?}");
        });
    }

    #[gpui_kit::test]
    fn try_again_and_refresh_each_read_the_list_again_through_the_backend(cx: &mut TestAppContext) {
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        let opened = open(cx, "deployments");
        cx.update(|cx| {
            cx.set_global(backend_listing_kinds(move |kind, asked| {
                assert_eq!(kind.screen, "deployments");
                assert_eq!(*asked, json!({ "context": "kind-demo", "namespace": "" }));
                match counted.fetch_add(1, Ordering::SeqCst) {
                    0 => Err("list deployments timed out".into()),
                    1 => Ok(json!({ "deployments": [deployment("payments", "api", "2/2")] })),
                    _ => Ok(json!({ "deployments": [
                        deployment("payments", "api", "2/2"),
                        deployment("checkout", "cart", "0/2"),
                    ] })),
                }
            }))
        });
        // The answers come from the backend's own threads.
        cx.executor().allow_parking();

        cx.update(|cx| opened.1.update(cx, |list, cx| list.load(cx)));
        until(cx, &opened, |window| window.try_find("retry").is_some());
        see(cx, &opened, |window, cx| {
            window.click("retry", cx);
            // At once, before any answer: the failure is gone.
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("Reading the deployments of kind-demo")
            );
            assert!(window.try_find("load-error").is_none());
        });
        until(cx, &opened, |window| !rows(window).is_empty());
        see(cx, &opened, |window, cx| {
            assert_eq!(rows(window), ["api, payments, 2/2, 2, 2, 3d"]);
            window.click("refresh", cx);
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("Reading the deployments of kind-demo")
            );
        });
        until(cx, &opened, |window| rows(window).len() == 2);
        assert_eq!(reads.load(Ordering::SeqCst), 3);
    }
}
