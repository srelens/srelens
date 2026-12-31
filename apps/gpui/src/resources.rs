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
//! - **Order and filter.** A heading orders the list: down, up, and back to
//!   the cluster's order; a heading pressed with Shift adds to the order.
//!   The filter keeps the rows that say what was typed in any column. Both
//!   stay through a read. Which columns order the list, and by what, is the
//!   kind's ([`crate::kinds::Column::order`]).
//! - **Keyboard path.** Refresh and Try again are kit buttons and the filter
//!   a kit input, so Tab reaches them; past the filter it reaches the table
//!   and then each heading's control, which Enter presses.

use gpui_kit::base::{h_flex, v_flex, StyledExt as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::table::{Column, ColumnSort, DataTable, TableDelegate, TableState};
use gpui_kit::component::SelectionKey;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName};
use gpui_kit::prelude::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::{div, px, AnyElement, App, Context, Entity, SharedString, Window};
use serde_json::Value;
use std::hash::{Hash as _, Hasher as _};

use crate::backend::Backend;
use crate::components::{ReadFailure, StateLine, StatusMark};
use crate::kinds::{Kind, Order};
use crate::status::Tone;

/// How far a read of the list has got. The rows themselves are the table's.
enum Read {
    Reading,
    /// In the cluster's words.
    Failed(String),
    Done,
}

/// One resource, as its row shows it.
struct Row {
    /// Per column, the text that is drawn and read out, and the tone of a
    /// status.
    cells: Vec<(SharedString, Option<Tone>)>,
    /// Per column, what the row is ordered by.
    order: Vec<Order>,
    /// Everything the row shows, in small letters: what a filter looks in.
    said: String,
    /// Which resource this is, whatever row it is shown in: its namespace
    /// and name, hashed.
    id: u64,
}

impl Row {
    fn of(kind: &Kind, resource: &Value) -> Self {
        let cell = |column: &crate::kinds::Column| {
            let (text, tone) = column.show(resource);
            (text.into(), tone)
        };
        let cells: Vec<(SharedString, Option<Tone>)> = kind.columns.iter().map(cell).collect();
        let said: Vec<String> = cells.iter().map(|(text, _)| text.to_lowercase()).collect();
        let named = |key: &str| resource.get(key).and_then(Value::as_str);
        let mut id = std::hash::DefaultHasher::new();
        (named("namespace"), named("name")).hash(&mut id);
        Self {
            id: id.finish(),
            // A line apart, so no filter matches across two cells.
            said: said.join("\n"),
            cells,
            order: kind.columns.iter().map(|c| c.order(resource)).collect(),
        }
    }
}

/// The rows the kit's table draws.
pub struct Rows {
    kind: &'static Kind,
    cluster: SharedString,
    /// Every row of the last read, in the cluster's order.
    read: Vec<Row>,
    /// The rows shown, as places in `read`, in the order they are shown.
    shown: Vec<usize>,
    /// The columns the reader ordered the list by, the one that counts most
    /// first. It outlives a read: the next rows come in the same order.
    order: Vec<(usize, ColumnSort)>,
    /// What the reader typed to narrow the list, without the space around
    /// it. It outlives a read as the order does.
    filter: String,
    reading: bool,
}

impl Rows {
    /// Work out the rows shown from the rows read: those that say the
    /// filter in any column, whatever its case (the current app's filter, but
    /// over what a row shows and not the fields behind it), in the reader's
    /// order. Rows alike in every column they are ordered by stay as the
    /// cluster sent them.
    fn arrange(&mut self) {
        let (read, order) = (&self.read, &self.order);
        let filter = self.filter.to_lowercase();
        let mut shown: Vec<usize> = (0..read.len())
            .filter(|&row| read[row].said.contains(&filter))
            .collect();
        shown.sort_by(|&a, &b| {
            let by = |&(column, sort): &(usize, ColumnSort)| {
                let by = read[a].order[column].compare(&read[b].order[column]);
                match sort {
                    ColumnSort::Descending => by.reverse(),
                    _ => by,
                }
            };
            order
                .iter()
                .map(by)
                .find(|by| by.is_ne())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        self.shown = shown;
    }

    fn row(&self, row_ix: usize) -> &Row {
        &self.read[self.shown[row_ix]]
    }
}

impl TableDelegate for Rows {
    fn columns_count(&self, _: &App) -> usize {
        self.kind.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.shown.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let column = &self.kind.columns[col_ix];
        let shown = Column::new(column.key, column.heading).width(px(column.width));
        match column.sorts() {
            true => shown.sortable(),
            false => shown,
        }
    }

    fn perform_multi_sort(
        &mut self,
        columns: &[(SharedString, ColumnSort)],
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) {
        let place = |key: &SharedString| self.kind.columns.iter().position(|c| *key == c.key);
        self.order = columns
            .iter()
            .filter_map(|(key, sort)| Some((place(key)?, *sort)))
            .collect();
        self.arrange();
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
        let (text, tone) = self.row(row_ix).cells[col_ix].clone();
        match tone {
            Some(tone) => StatusMark::new(text, tone).into_any_element(),
            None => div().truncate().child(text).into_any_element(),
        }
    }

    /// The kit follows a picked row by this through its own ordering.
    fn row_key(&self, row_ix: usize, _: &App) -> Option<SelectionKey> {
        Some(self.row(row_ix).id.into())
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        Some(self.row(row_ix).cells[col_ix].0.clone())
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
        let empty = match (self.read.is_empty(), self.kind.namespaced) {
            // The cluster has some, and the filter keeps none of them.
            (false, _) => format!("No {many} match \"{}\".", self.filter),
            (true, true) => format!("No {many} in any namespace of {cluster}."),
            (true, false) => format!("No {many} in {cluster}."),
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
    filter: Entity<InputState>,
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
            read: Vec::new(),
            shown: Vec::new(),
            order: Vec::new(),
            filter: String::new(),
            reading: true,
        };
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(format!("Filter {}", kind.many)));
        cx.subscribe(&filter, |this, filter, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let typed = filter.read(cx).value().trim().to_string();
                this.rearrange(cx, |rows| rows.filter = typed);
            }
        })
        .detach();
        Self {
            kind,
            cluster,
            asks: asks.into(),
            read: Read::Reading,
            // With more than one column to order by, the kit also lets the
            // keyboard reach a heading's control.
            // A press on a heading orders the list. It does not pick the
            // column, which would also let go of the row the reader picked.
            table: cx.new(|cx| {
                TableState::new(rows, window, cx)
                    .multi_sort(true)
                    .col_selectable(false)
            }),
            filter,
        }
    }

    /// Ask the backend for the cluster's rows and show them when they arrive.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.show(Read::Reading, Vec::new(), cx);
        let listed = cx.global::<Backend>().list(self.kind, &self.asks, &[]);
        cx.spawn(async move |this, cx| {
            let result = listed.await.map(|listed| listed.rows);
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
        self.rearrange(cx, |shown| {
            shown.read = rows;
            shown.reading = reading;
        });
    }

    /// Change what the rows shown are worked out from, and work them out
    /// again. The row the reader picked is the one picked after, when it is
    /// still shown, and nothing is picked in its place when it is not.
    fn rearrange(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Rows)) {
        self.table.update(cx, |table, cx| {
            let rows = table.delegate();
            let picked = table
                .selected_row()
                .filter(|&row| row < rows.shown.len())
                .map(|row| rows.row(row).id);
            let rows = table.delegate_mut();
            change(rows);
            rows.arrange();
            let now =
                picked.and_then(|id| (0..rows.shown.len()).find(|&row| rows.row(row).id == id));
            match now {
                Some(row) => table.set_selected_row(row, cx),
                None => table.clear_selection(cx),
            }
            cx.notify();
        });
        cx.notify();
    }
}

impl Render for ResourceList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (kind, cluster) = (self.kind, &self.cluster);
        let listed = matches!(self.read, Read::Done);
        let rows = self.table.read(cx).delegate();
        let (read, shown) = (rows.read.len(), rows.shown.len());
        let noun = if read == 1 { kind.one } else { kind.many };
        let count = match rows.filter.is_empty() || read == 0 {
            true => format!("{read} {noun}"),
            false => format!("{shown} of {read} {noun}"),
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
                // There while the rows are read, so a reader can type ahead.
                .child(
                    div().flex_none().px_5().child(
                        div().max_w(px(420.)).child(
                            Input::new(&self.filter)
                                .id("filter")
                                .aria_label(format!("Filter {}", kind.many))
                                .prefix(Icon::new(IconName::Search))
                                .cleanable(true),
                        ),
                    ),
                )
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
    use gpui_kit::test::{TestEventExt, TestQueryExt, TestWindowExt};
    use gpui_kit::{
        px, size, App, AppContext, Entity, Modifiers, MouseButton, Role, TestAppContext, Window,
        WindowHandle,
    };
    use serde_json::{json, Value};

    use super::ResourceList;
    use crate::fixtures::{backend_listing_kinds, pod};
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
    fn pods_are_a_list_like_any_other_with_kubectls_word_for_each(cx: &mut TestAppContext) {
        // A row from a backend that sends no kubectl word: the word is worked
        // out as the current app does.
        let mut creating = pod("batch", "import-x2k", "Pending", "");
        creating["waitingReason"] = json!("ContainerCreating");
        let opened = showing(
            cx,
            "pods",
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
            assert!(words.iter().any(|drawn| drawn == "Pods"));
            assert_eq!(label(window, "list-count").as_deref(), Some("3 pods"));
        });
    }

    /// The names of the rows that are picked.
    fn picked(window: &mut Window) -> Vec<String> {
        window
            .find_all_by_role(Role::Row)
            .iter()
            .filter(|row| row.selected() == Some(true))
            .filter_map(|row| row.label())
            .map(|row| row.split(", ").next().unwrap_or_default().to_string())
            .collect()
    }

    #[gpui_kit::test]
    fn a_row_a_reader_picked_is_still_the_one_picked_when_the_rows_move(cx: &mut TestAppContext) {
        let opened = showing(cx, "deployments", Ok(three()));
        see(cx, &opened, |window, cx| {
            let api = window
                .find_all_by_role(Role::Row)
                .iter()
                .find(|row| row.label().is_some_and(|label| label.starts_with("api, ")))
                .map(|row| row.bounds().center())
                .unwrap();
            window.pointer_down(api, MouseButton::Left, cx);
            window.pointer_up(api, MouseButton::Left, cx);
        });
        see(cx, &opened, |window, cx| {
            assert_eq!(picked(window), ["api"]);
            // Put in order, the second row is another deployment.
            window.click(("icon-sort", 0usize), cx);
        });
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["web", "cart", "api"]);
            assert_eq!(picked(window), ["api"]);
        });
        // Narrowed to it, it is the first row.
        filter(cx, &opened, "pay");
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["api"]);
            assert_eq!(picked(window), ["api"]);
        });
        see(cx, &opened, |window, cx| window.click("clean", cx));
        see(cx, &opened, |window, _| assert_eq!(picked(window), ["api"]));
        // New rows, with one before it.
        let mut more = three();
        more.push(deployment("payments", "zebra", "1/1"));
        cx.update(|cx| opened.1.update(cx, |list, cx| list.loaded(Ok(more), cx)));
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["zebra", "web", "cart", "api"]);
            assert_eq!(picked(window), ["api"]);
        });
        // Narrowed away from it, nothing else is picked in its place.
        filter(cx, &opened, "checkout");
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["web", "cart"]);
            assert!(picked(window).is_empty());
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

    /// The first cell of each row: its name.
    fn names(window: &mut Window) -> Vec<String> {
        let name = |row: String| row.split(", ").next().unwrap_or_default().to_string();
        rows(window).into_iter().map(name).collect()
    }

    /// Three deployments, in an order that is no order of any column.
    fn three() -> Vec<Value> {
        vec![
            deployment("checkout", "cart", "1/2"),
            deployment("payments", "api", "2/2"),
            deployment("checkout", "web", "0/2"),
        ]
    }

    #[gpui_kit::test]
    fn a_heading_orders_the_list_down_then_up_then_as_the_cluster_sent_it(cx: &mut TestAppContext) {
        let opened = showing(cx, "deployments", Ok(three()));
        see(cx, &opened, |window, cx| {
            assert_eq!(names(window), ["cart", "api", "web"]);
            let by_name = window.find(("icon-sort", 0usize));
            assert_eq!(by_name.role(), Some(Role::Button));
            assert_eq!(by_name.label(), Some("Sort by Name"));

            window.click(("icon-sort", 0usize), cx);
            assert_eq!(names(window), ["web", "cart", "api"]);
            window.click(("icon-sort", 0usize), cx);
            assert_eq!(names(window), ["api", "cart", "web"]);
            window.click(("icon-sort", 0usize), cx);
            assert_eq!(names(window), ["cart", "api", "web"]);
            // The whole row moves, not its name.
            window.click(("icon-sort", 2usize), cx);
            assert_eq!(
                rows(window),
                [
                    "api, payments, 2/2, 2, 2, 3d",
                    "cart, checkout, 1/2, 2, 2, 3d",
                    "web, checkout, 0/2, 2, 2, 3d",
                ]
            );
        });
    }

    #[gpui_kit::test]
    fn another_heading_takes_the_order_over_and_one_held_with_shift_adds_to_it(
        cx: &mut TestAppContext,
    ) {
        let opened = showing(cx, "deployments", Ok(three()));
        see(cx, &opened, |window, cx| {
            window.click(("icon-sort", 0usize), cx);
            assert_eq!(names(window), ["web", "cart", "api"]);
            // By namespace alone: the two of checkout as the cluster sent them.
            window.click(("icon-sort", 1usize), cx);
            assert_eq!(names(window), ["api", "cart", "web"]);
            // And by name within a namespace.
            window.click_with_modifiers(("icon-sort", 0usize), Modifiers::shift(), cx);
            assert_eq!(names(window), ["api", "web", "cart"]);
        });
    }

    #[gpui_kit::test]
    fn a_column_the_current_app_does_not_order_by_offers_no_way_to(cx: &mut TestAppContext) {
        let opened = showing(cx, "nodes", Ok(vec![node("node-a", "Ready", false)]));
        see(cx, &opened, |window, _| {
            assert!(window.try_find(("icon-sort", 0usize)).is_some());
            // Internal IP.
            assert!(window.try_find(("icon-sort", 3usize)).is_none());
        });
    }

    #[gpui_kit::test]
    fn an_order_stays_when_the_list_is_read_again(cx: &mut TestAppContext) {
        let opened = showing(cx, "deployments", Ok(three()));
        see(cx, &opened, |window, cx| {
            window.click(("icon-sort", 0usize), cx)
        });
        let mut more = three();
        more.push(deployment("payments", "ledger", "1/1"));
        cx.update(|cx| opened.1.update(cx, |list, cx| list.loaded(Ok(more), cx)));
        see(cx, &opened, |window, cx| {
            assert_eq!(names(window), ["web", "ledger", "cart", "api"]);
            // The heading knows where it was: the next press turns it over.
            window.click(("icon-sort", 0usize), cx);
            assert_eq!(names(window), ["api", "cart", "ledger", "web"]);
        });
    }

    /// Type `text` into the filter, as a reader would: a press on it first.
    /// What was typed reaches the rows once the press and the keys are over,
    /// so the next look is a look of its own.
    fn filter(cx: &mut TestAppContext, opened: &Opened, text: &str) {
        see(cx, opened, |window, cx| {
            window.click("filter", cx);
            window.input(text, cx);
        });
    }

    fn count(cx: &mut TestAppContext, opened: &Opened) -> Option<String> {
        see(cx, opened, |window, _| label(window, "list-count"))
    }

    #[gpui_kit::test]
    fn a_filter_keeps_the_rows_that_say_it_in_any_column_whatever_its_case(
        cx: &mut TestAppContext,
    ) {
        let opened = showing(cx, "deployments", Ok(three()));
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "filter").as_deref(),
                Some("Filter deployments")
            );
        });
        // A namespace, in capitals.
        filter(cx, &opened, "CHECK");
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["cart", "web"]);
            assert!(window.try_find("page-state").is_none());
        });
        assert_eq!(count(cx, &opened).as_deref(), Some("2 of 3 deployments"));
        // No filter reaches from one cell into the next.
        see(cx, &opened, |window, cx| window.input("out, 1", cx));
        see(cx, &opened, |window, cx| {
            assert!(names(window).is_empty());
            window.click("clean", cx);
        });
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["cart", "api", "web"])
        });
        assert_eq!(count(cx, &opened).as_deref(), Some("3 deployments"));
        // What a column shows, not only a name, and without the space around it.
        filter(cx, &opened, " 2/2 ");
        see(cx, &opened, |window, _| assert_eq!(names(window), ["api"]));
        assert_eq!(count(cx, &opened).as_deref(), Some("1 of 3 deployments"));
    }

    #[gpui_kit::test]
    fn a_filter_that_keeps_nothing_says_so_and_is_not_an_empty_cluster(cx: &mut TestAppContext) {
        let opened = showing(cx, "deployments", Ok(three()));
        filter(cx, &opened, "ledger");
        see(cx, &opened, |window, _| {
            assert!(rows(window).is_empty());
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("No deployments match \"ledger\".")
            );
            // The way back is still there.
            assert!(window.try_find("filter").is_some());
            assert!(window.try_find("clean").is_some());
        });
        assert_eq!(count(cx, &opened).as_deref(), Some("0 of 3 deployments"));

        // A cluster with none says that, whatever the filter.
        let empty = showing(cx, "deployments", Ok(vec![]));
        filter(cx, &empty, "ledger");
        see(cx, &empty, |window, _| {
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("No deployments in any namespace of kind-demo.")
            );
        });
        assert_eq!(count(cx, &empty).as_deref(), Some("0 deployments"));
    }

    #[gpui_kit::test]
    fn a_filter_goes_with_an_order_and_stays_when_the_list_is_read_again(cx: &mut TestAppContext) {
        let opened = showing(cx, "deployments", Ok(three()));
        filter(cx, &opened, "checkout");
        see(cx, &opened, |window, cx| {
            window.click(("icon-sort", 0usize), cx);
            assert_eq!(names(window), ["web", "cart"]);
        });
        let mut more = three();
        more.push(deployment("checkout", "search", "1/1"));
        more.push(deployment("payments", "ledger", "1/1"));
        cx.update(|cx| opened.1.update(cx, |list, cx| list.loaded(Ok(more), cx)));
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["web", "search", "cart"]);
        });
        assert_eq!(count(cx, &opened).as_deref(), Some("3 of 5 deployments"));
    }

    #[gpui_kit::test]
    fn the_filter_is_there_to_type_in_while_the_list_is_read_but_not_over_a_failure(
        cx: &mut TestAppContext,
    ) {
        let reading = open(cx, "deployments");
        filter(cx, &reading, "api");
        see(cx, &reading, |window, _| {
            // Nothing is known to match or not while the rows are read.
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("Reading the deployments of kind-demo")
            );
        });
        cx.update(|cx| {
            reading
                .1
                .update(cx, |list, cx| list.loaded(Ok(three()), cx))
        });
        see(cx, &reading, |window, _| assert_eq!(names(window), ["api"]));

        let failed = showing(cx, "deployments", Err("list deployments timed out"));
        see(cx, &failed, |window, _| {
            assert!(window.try_find("filter").is_none());
        });
    }

    #[gpui_kit::test]
    fn the_keyboard_reaches_the_filter_and_a_headings_order(cx: &mut TestAppContext) {
        let opened = showing(cx, "deployments", Ok(three()));
        let press = |cx: &mut TestAppContext, key: &str| {
            see(cx, &opened, |window, cx| window.press(key, cx));
        };
        see(cx, &opened, |window, cx| window.click("filter", cx));
        // Past the filter, Tab stops at the table and then at its first heading.
        press(cx, "tab");
        press(cx, "tab");
        press(cx, "enter");
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["web", "cart", "api"])
        });
        press(cx, "enter");
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["api", "cart", "web"])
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
