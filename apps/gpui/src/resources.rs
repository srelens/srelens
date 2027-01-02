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
//! - **What it knows.** One read of the kind's list capability, taken when
//!   the screen opens, when the reader asks again and when they choose
//!   namespaces. Nothing is watched yet, so the rows are as old as that read.
//! - **Namespaces.** A kind that lives in a namespace is shown for all of
//!   them until the reader chooses some in the picker; then it is read once
//!   for each. The choice is the reader's for the cluster, so the screen says
//!   it ([`Chosen`]) for whoever opens the next list to carry over. A
//!   credential that may not list namespaces is given the one its kubeconfig
//!   entry declares, as in the current app.
//! - **States.** Reading; a read that failed, in the cluster's own words,
//!   with a way to try again; nothing of the kind, which is an absence and
//!   not a failure; rows; rows with the chosen namespaces that could not be
//!   read named above them; rows that are not all there are, because a read
//!   stops at a number of them, which a line above them says.
//! - **The picked row.** Picking a row opens a pane beside the table about
//!   that resource: its name, its kind and namespace, the sentence the
//!   table cuts short when its kind has one ([`Kind::note`], an event's
//!   message), and what the kind says of its row ([`Kind::says`]), which
//!   is every column in full and, for some kinds, more than the table has
//!   room for. Nothing more is read for
//!   it, so it says no more than the list knows: of a Secret, its type and
//!   how many keys. The pane is about the resource and not the row: it stays
//!   while the list is read again and says the new values after, stays under
//!   a filter that hides the row, and goes when a read comes back without
//!   the resource.
//! - **Order and filter.** The rows start in the order their kind gives
//!   them ([`Kind::arrange`]): the cluster's, or newest first for events.
//!   A heading orders the list: down, up, and back to that order; a
//!   heading pressed with Shift adds to the order.
//!   The filter keeps the rows that say what was typed in any column. Both
//!   stay through a read. Which columns order the list, and by what, is the
//!   kind's ([`crate::kinds::Column::order`]).
//! - **Keyboard path.** Refresh and Try again are kit buttons and the filter
//!   a kit input, so Tab reaches them; past the filter it reaches the table
//!   and then each heading's control, which Enter presses. The namespace
//!   picker comes before Refresh: Enter opens it, the arrows move in it,
//!   Enter ticks, and Escape closes it with the keyboard still on it. In
//!   the table the arrows move the pick and the pane follows; Escape lets go
//!   of the row, which closes the pane. Tab reaches the pane's close button
//!   after the table, and closing leaves the keyboard on the table.

use gpui_kit::base::{h_flex, v_flex, StyledExt as _};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::table::{
    Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState,
};
use gpui_kit::component::SelectionKey;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::{
    div, px, AnyElement, App, Context, Entity, EventEmitter, Focusable as _, SharedString, Window,
};
use serde_json::Value;
use std::hash::{Hash as _, Hasher as _};

use crate::access::Subject;
use crate::backend::{phrase, Backend, Listed};
use crate::components::{
    Chosen, ErrorNotice, Facts, NamespacePicker, ReadFailure, SidePane, StateLine, StatusMark,
    Unread,
};
use crate::kinds::{self, Kind, Order};
use crate::logs::Target;
use crate::manifest::Of;
use crate::status::Tone;
use srelens_kube::list_cap::APP_LIST_CAP;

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
    /// The resource as the capability described it, for what its kind says
    /// of it beside the list when a reader picks it.
    resource: Value,
}

impl Row {
    fn of(kind: &Kind, described: Value) -> Self {
        let resource = &described;
        let cell = |column: &crate::kinds::Column| {
            let (text, tone) = column.show(resource);
            (text.into(), tone)
        };
        let cells: Vec<(SharedString, Option<Tone>)> = kind.columns.iter().map(cell).collect();
        let said: Vec<String> = cells.iter().map(|(text, _)| text.to_lowercase()).collect();
        let named = |key: &str| resource.get(key).and_then(Value::as_str);
        let mut id = std::hash::DefaultHasher::new();
        // The kind too, where a row says one: a User and a Group can share
        // a name. And a row that is no object says what tells it apart.
        let its = (named("kind"), named("namespace"), named("name"));
        (named("key"), its).hash(&mut id);
        Self {
            id: id.finish(),
            // A line apart, so no filter matches across two cells.
            said: said.join("\n"),
            cells,
            order: kind.columns.iter().map(|c| c.order(resource)).collect(),
            resource: described,
        }
    }
}

/// The row a reader picked, as the pane beside the list is about it: which
/// resource it is, and what its kind says of it.
struct Picked {
    id: u64,
    namespace: String,
    name: SharedString,
    about: SharedString,
    /// The sentence its kind says of it, which the table cuts short.
    note: Option<SharedString>,
    says: Vec<(&'static str, String)>,
    /// A pod's own: the namespace, pod and container its log is read from.
    logs: Option<Target>,
    /// What its manifest is asked for by, where it has one.
    yaml: Option<Of>,
    /// A subject's own: who is asked about.
    access: Option<Subject>,
}

impl Picked {
    fn of(kind: &Kind, row: &Row) -> Self {
        let named = |key: &str| row.resource.get(key).and_then(Value::as_str);
        Self {
            id: row.id,
            namespace: named("namespace").unwrap_or_default().to_string(),
            name: kind.name(&row.resource).into(),
            about: kind.about(&row.resource).into(),
            note: kind.note(&row.resource).map(Into::into),
            says: kind.says(&row.resource),
            // Of no cluster yet: the list knows which it reads.
            logs: (kind.screen == "pods")
                .then(|| Target::of("", "", &row.resource))
                .flatten(),
            yaml: Of::row(kind, "", "", &row.resource),
            access: (kind.screen == "access")
                .then(|| Subject::row("", "", &row.resource))
                .flatten(),
        }
    }
}

/// The rows the kit's table draws.
pub struct Rows {
    kind: &'static Kind,
    cluster: SharedString,
    /// Every row of the last read, in the order its kind starts from.
    read: Vec<Row>,
    /// The rows shown, as places in `read`, in the order they are shown.
    shown: Vec<usize>,
    /// The columns the reader ordered the list by, the one that counts most
    /// first. It outlives a read: the next rows come in the same order.
    order: Vec<(usize, ColumnSort)>,
    /// What the reader typed to narrow the list, without the space around
    /// it. It outlives a read as the order does.
    filter: String,
    /// " in" and the chosen namespaces, or nothing when all are shown.
    within: String,
    reading: bool,
    /// Whether the read left something out, so that no rows is not none.
    partial: bool,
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

    /// Where the row of the resource `id` is shown, when it is.
    fn place(&self, id: u64) -> Option<usize> {
        (0..self.shown.len()).find(|&row| self.row(row).id == id)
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
        // The column that fills takes what the others leave, and that can
        // be next to nothing. Its own width is the least it is drawn at:
        // the table scrolls sideways before a name is cut to a letter.
        let shown = match col_ix == self.kind.filling() {
            true => shown.min_width(px(column.width)),
            false => shown,
        };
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
        col_ix == self.kind.filling()
    }

    /// The design's heading: small, and quieter than the rows under it.
    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        // The first column is set in by the design's 20: the kit's 8 and
        // these 12.
        div().pl(px(if col_ix == 0 { 12. } else { 0. })).child(
            Label::new(self.kind.columns[col_ix].heading)
                .text_size(px(11.))
                .font_medium()
                .text_color(cx.theme().muted_foreground),
        )
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let (text, tone) = self.row(row_ix).cells[col_ix].clone();
        // A verb of a matrix: the cell is called the verb, and what is
        // drawn is the design's mark for allowed or not.
        if let Some(allowed) = self.kind.columns[col_ix].marked(&text) {
            let theme = cx.theme();
            // Each as tall as a line of the row's words, and in its middle.
            let line = || div().flex().items_center().h_full();
            let mark = match allowed {
                true => line()
                    .id("verb-allowed")
                    .child(Icon::new(IconName::Check).text_color(theme.success)),
                false => line()
                    .id("verb-not")
                    .text_color(theme.muted_foreground)
                    .child("–"),
            };
            return mark.test_support().into_any_element();
        }
        // In the middle of the row's height, whatever it is made of: the
        // kit sets a cell's content at its top.
        let middle = div()
            .size_full()
            .flex()
            .items_center()
            .pl(px(if col_ix == 0 { 12. } else { 0. }));
        match tone {
            Some(tone) => middle.child(StatusMark::new(text, tone)),
            None => middle.child(div().w_full().child(Label::new(text).truncate())),
        }
        .into_any_element()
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
        let (many, cluster, within) = (self.kind.many, &self.cluster, &self.within);
        let all = within.is_empty();
        let empty = match (self.read.is_empty(), self.kind.namespaced) {
            // The cluster has some, and the filter keeps none of them.
            (false, _) => format!("No {many}{within} match \"{}\".", self.filter),
            (true, _) if self.partial => format!("No {many} in what could be read of {cluster}."),
            (true, true) if all => format!("No {many} in any namespace of {cluster}."),
            (true, true) => format!("No {many}{within} of {cluster}."),
            (true, false) => format!("No {many} in {cluster}."),
        };
        div()
            .p_5()
            .child(StateLine::new("page-state", empty))
            .into_any_element()
    }
}

/// The least height of the table: its heading and four rows.
const TABLE_LEAST: f32 = 160.;

pub struct ResourceList {
    kind: &'static Kind,
    /// The name the cluster is listed under: what the reader is told.
    cluster: SharedString,
    /// What the backend is asked by, which is the cluster and no other.
    asks: String,
    /// The namespaces the reader chose. None is all of them.
    chosen: Vec<String>,
    /// The namespace the cluster's kubeconfig entry declares, if it does.
    declared: String,
    /// How many reads were asked for: an answer to any but the last is late.
    asked: usize,
    /// Whether its keeper reads for it ([`Self::fed`]).
    fed: bool,
    read: Read,
    /// The chosen namespaces the rows shown are missing, each with why.
    unread: Vec<(String, String)>,
    /// Whether the read stopped at the most rows it returns, with more left.
    cut: bool,
    /// What a list worked out from others could not read of them, with why.
    gaps: Vec<(String, String)>,
    table: Entity<TableState<Rows>>,
    /// The row the reader picked, which the pane beside the list is about.
    /// It is the screen's and not the table's: the table has no rows while
    /// they are read, and none for it under a filter that hides it.
    picked: Option<Picked>,
    filter: Entity<InputState>,
    /// For a kind that lives in a namespace.
    picker: Option<Entity<NamespacePicker>>,
}

/// What a sentence about the list adds for the namespaces `chosen`: nothing
/// when it is all of them.
fn within(chosen: &[String]) -> String {
    match chosen {
        [] => String::new(),
        chosen => format!(" in {}", phrase(chosen)),
    }
}

/// Whether `reason` is the cluster refusing, as the current app's
/// `isForbidden` tells it: the word, or the status code on its own.
fn refused(reason: &str) -> bool {
    let reason = reason.to_lowercase();
    let mut words = reason.split(|c: char| !c.is_alphanumeric() && c != '_');
    reason.contains("forbidden") || words.any(|word| word == "403")
}

/// Said when the reader chooses namespaces: what is chosen now.
impl EventEmitter<Chosen> for ResourceList {}

/// The reader asked for the manifest of a resource, from its pane.
impl EventEmitter<Of> for ResourceList {}

/// The reader asked for the log of a pod, from its pane.
impl EventEmitter<Target> for ResourceList {}

/// "Permissions", pressed in the pane about a subject.
impl EventEmitter<Subject> for ResourceList {}

/// A list that is given its rows asks whoever gives them to read again.
pub struct Reload;

impl EventEmitter<Reload> for ResourceList {}

impl ResourceList {
    /// The screen for `kind` in `cluster`, saying its rows are being read.
    /// Reading them is [`ResourceList::load`], so a test can show a state
    /// without a backend. `asks` is what the backend is asked by, and
    /// `chosen` the namespaces the reader chose for this cluster before.
    pub fn new(
        kind: &'static Kind,
        cluster: impl Into<SharedString>,
        asks: impl Into<String>,
        chosen: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cluster = cluster.into();
        // The choice is the cluster's, handed to every list opened there. A
        // kind that lives in no namespace has no use for it.
        let chosen = if kind.namespaced { chosen } else { &[] };
        let rows = Rows {
            kind,
            cluster: cluster.clone(),
            read: Vec::new(),
            shown: Vec::new(),
            order: Vec::new(),
            filter: String::new(),
            within: within(chosen),
            reading: true,
            partial: false,
        };
        let picker = kind.namespaced.then(|| {
            let picker = cx.new(|cx| NamespacePicker::new(chosen, window, cx));
            cx.subscribe(&picker, |this, _, chosen: &Chosen, cx| {
                this.scope(chosen.0.clone(), cx)
            })
            .detach();
            picker
        });
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(format!("Filter {}", kind.many)));
        cx.subscribe(&filter, |this, filter, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let typed = filter.read(cx).value().trim().to_string();
                this.rearrange(cx, |rows| rows.filter = typed);
            }
        })
        .detach();
        // With more than one column to order by, the kit also lets the
        // keyboard reach a heading's control.
        // A press on a heading orders the list. It does not pick the
        // column, which would also let go of the row the reader picked.
        let table = cx.new(|cx| {
            TableState::new(rows, window, cx)
                .multi_sort(true)
                .col_selectable(false)
        });
        cx.subscribe(&table, |this, _, event: &TableEvent, cx| {
            this.pick(event, cx)
        })
        .detach();
        Self {
            kind,
            cluster,
            asks: asks.into(),
            chosen: chosen.to_vec(),
            declared: String::new(),
            asked: 0,
            fed: false,
            unread: Vec::new(),
            cut: false,
            gaps: Vec::new(),
            picker,
            read: Read::Reading,
            table,
            picked: None,
            filter,
        }
    }

    /// A list that does not read for itself: its keeper reads, and gives it
    /// the rows with [`Self::loaded`].
    pub fn fed(mut self) -> Self {
        self.fed = true;
        self
    }

    /// A read is on its way, as the keeper of a list that is given its
    /// rows says when it begins one.
    pub fn reading(&mut self, cx: &mut Context<Self>) {
        self.begin(cx);
    }

    /// The namespace the cluster's kubeconfig entry declares, if it does.
    pub fn declaring(mut self, namespace: &str) -> Self {
        self.declared = namespace.trim().to_string();
        self
    }

    /// Ask the backend for the cluster's rows and show them when they
    /// arrive; and, for a kind that lives in a namespace, for the namespaces
    /// the cluster has, to offer them.
    pub fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.read(cx);
        if self.picker.is_none() {
            return;
        }
        let namespaces = kinds::of("namespaces").expect("namespaces are a kind");
        let listed = cx.global::<Backend>().list(namespaces, &self.asks, &[]);
        cx.spawn_in(window, async move |this, cx| {
            let has = listed.await.map(|listed| {
                let name = |one: &Value| one["name"].as_str().map(String::from);
                listed.rows.iter().filter_map(name).collect()
            });
            this.update_in(cx, |this, window, cx| this.offer(has, window, cx))
                .ok();
        })
        .detach();
    }

    /// The cluster said which namespaces it has, or why it will not.
    fn offer(
        &mut self,
        has: Result<Vec<String>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self.picker.clone() else {
            return;
        };
        match has {
            Ok(has) => picker.update(cx, |picker, cx| picker.offer(&has, window, cx)),
            // A credential kept to some namespaces usually may not list
            // namespaces, nor anything across them, so every list of "all"
            // fails the same way. The current app's fallback: the namespace
            // the kubeconfig entry declares, unless the reader chose already.
            Err(reason)
                if self.chosen.is_empty() && !self.declared.is_empty() && refused(&reason) =>
            {
                let only = vec![self.declared.clone()];
                picker.update(cx, |picker, cx| {
                    picker.offer(&only, window, cx);
                    picker.choose(&only, window, cx);
                });
                self.scope(only, cx);
            }
            // ponytail: the picker then offers only what is chosen and nothing
            // says why. Say it in the picker when a reader meets this without
            // the list itself failing for the same reason.
            Err(_) => {}
        }
    }

    /// Show the namespaces `chosen` from here on, and say so.
    fn scope(&mut self, chosen: Vec<String>, cx: &mut Context<Self>) {
        let within = within(&chosen);
        self.table
            .update(cx, |table, _| table.delegate_mut().within = within);
        self.chosen = chosen.clone();
        cx.emit(Chosen(chosen));
        self.read(cx);
    }

    /// Ask the backend for the rows of the chosen namespaces.
    fn read(&mut self, cx: &mut Context<Self>) {
        if self.fed {
            return cx.emit(Reload);
        }
        let read = self.begin(cx);
        let listed = cx
            .global::<Backend>()
            .list(self.kind, &self.asks, &self.chosen);
        cx.spawn(async move |this, cx| {
            let result = listed.await;
            // The reader may have left the screen, or chosen another cluster,
            // while the list was read: then there is nothing to show it on.
            this.update(cx, |this, cx| this.arrived(read, result, cx))
                .ok();
        })
        .detach();
    }

    /// A read is on its way: say so, and give it its number.
    fn begin(&mut self, cx: &mut Context<Self>) -> usize {
        self.show(Read::Reading, Listed::default(), cx);
        self.asked += 1;
        self.asked
    }

    /// The answer to the read numbered `read`. One that is not the last
    /// asked for is late: the reader chose again, or asked again, since.
    fn arrived(&mut self, read: usize, result: Result<Listed, String>, cx: &mut Context<Self>) {
        if read == self.asked {
            self.loaded(result, cx)
        }
    }

    /// Show what a read came back with: each resource as the capability
    /// describes it.
    pub fn loaded(&mut self, result: Result<Listed, String>, cx: &mut Context<Self>) {
        match result {
            Ok(listed) => self.show(Read::Done, listed, cx),
            Err(reason) => self.show(Read::Failed(reason), Listed::default(), cx),
        }
    }

    fn show(&mut self, read: Read, listed: Listed, cx: &mut Context<Self>) {
        let reading = matches!(read, Read::Reading);
        let mut rows = listed.rows;
        self.kind.arrange(&mut rows);
        let rows = rows.into_iter().map(|one| Row::of(self.kind, one));
        let rows: Vec<Row> = rows.collect();
        self.read = read;
        self.unread = listed.unread;
        self.cut = listed.cut;
        self.gaps = listed.gaps;
        let partial = !self.gaps.is_empty();
        self.rearrange(cx, |shown| {
            shown.read = rows;
            shown.reading = reading;
            shown.partial = partial;
        });
    }

    /// Change what the rows shown are worked out from, and work them out
    /// again. The row the reader picked is the one picked after, when it is
    /// still shown, and nothing is picked in its place when it is not.
    ///
    /// The pane is about that row as the last read has it. It stays while
    /// the rows are read and under a filter that hides its row, and goes
    /// when a read comes back without the resource. A read that could not
    /// reach the resource's namespace says nothing of it either way, and
    /// nor does one that left out any of what its rows are worked out from.
    fn rearrange(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Rows)) {
        // ponytail: any gap keeps the pane, whichever list it is in, so a
        // reader who may not list nodes keeps a pod's pane after the pod is
        // fixed, until they close it. Let a kind say which gaps a row
        // hangs on when that is in the way.
        let reached = |picked: &Picked| {
            self.gaps.is_empty() && !self.unread.iter().any(|(one, _)| *one == picked.namespace)
        };
        let done = matches!(self.read, Read::Done) && self.picked.as_ref().is_some_and(reached);
        let picked = &mut self.picked;
        self.table.update(cx, |table, cx| {
            let rows = table.delegate_mut();
            change(rows);
            rows.arrange();
            if let Some(id) = picked.as_ref().map(|picked| picked.id) {
                match rows.read.iter().find(|row| row.id == id) {
                    Some(row) => *picked = Some(Picked::of(rows.kind, row)),
                    None if done => *picked = None,
                    None => {}
                }
            }
            let now = picked.as_ref().and_then(|picked| rows.place(picked.id));
            match now {
                Some(row) => table.set_selected_row(row, cx),
                None => table.clear_selection(cx),
            }
            cx.notify();
        });
        cx.notify();
    }

    /// The table says a row was picked, or that none is. The first is the
    /// reader's doing and what the pane is about from now on. The second is
    /// theirs too (Escape) when the pane's row is there to be let go of;
    /// when it is not, it was this screen clearing the table's pick for a
    /// row a filter or a read took away, and the pane keeps it.
    fn pick(&mut self, event: &TableEvent, cx: &mut Context<Self>) {
        let table = self.table.read(cx);
        let rows = table.delegate();
        match (event, table.selected_row()) {
            (TableEvent::SelectRow(_), Some(row)) if row < rows.shown.len() => {
                self.picked = Some(Picked::of(self.kind, rows.row(row)))
            }
            (TableEvent::ClearSelection, None) => {
                let shown = |picked: &Picked| rows.place(picked.id).is_some();
                if !self.picked.as_ref().is_some_and(shown) {
                    return;
                }
                self.picked = None
            }
            _ => return,
        }
        cx.notify();
    }

    /// The kind this list is of.
    /// Every subject among the rows read, as this list would ask about it.
    pub fn subjects(&self, cx: &App) -> Vec<Subject> {
        let rows = &self.table.read(cx).delegate().read;
        let subject = |row: &Row| Subject::row(&self.asks, &self.cluster, &row.resource);
        rows.iter().filter_map(subject).collect()
    }

    pub fn kind(&self) -> &'static Kind {
        self.kind
    }

    /// Put the keyboard on the table: for a list opened from a control that
    /// is gone once the list is drawn.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.table
            .update(cx, |table, cx| table.focus_handle(cx).focus(window, cx));
    }

    /// Close the pane: let go of the row, and leave the keyboard on the
    /// table it was picked in.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picked = None;
        self.table.update(cx, |table, cx| {
            table.clear_selection(cx);
            table.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }
}

impl Render for ResourceList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (kind, cluster) = (self.kind, &self.cluster);
        let within = within(&self.chosen);
        let listed = matches!(self.read, Read::Done);
        let rows = self.table.read(cx).delegate();
        let (read, shown) = (rows.read.len(), rows.shown.len());
        let noun = if read == 1 { kind.one } else { kind.many };
        let all = rows.filter.is_empty() || read == 0;
        let count = match &kind.derived {
            // Counted its own way, and no further than was read.
            Some(derived) => {
                let read: Vec<&Value> = rows.read.iter().map(|row| &row.resource).collect();
                let count = (derived.counted)(&read, self.gaps.is_empty());
                match all {
                    true => count,
                    false => format!("{count} · {shown} shown"),
                }
            }
            // No further than was read, here too: and none read is not none.
            None if read == 0 && !self.gaps.is_empty() => format!("No {} read", kind.many),
            None if all && !self.gaps.is_empty() => format!("At least {read} {noun}"),
            None if all => format!("{read} {noun}"),
            None if !self.gaps.is_empty() => format!("{shown} of at least {read} {noun}"),
            None => format!("{shown} of {read} {noun}"),
        };

        let head = h_flex()
            // As tall as the refresh button, so nothing moves when it arrives.
            .h(px(32.))
            .flex_none()
            .mx_5()
            .mt_4()
            .gap_3()
            .child(Label::new(kind.title).text_xl().font_semibold())
            // A count in a few words. One that is a sentence has a line of
            // its own below.
            .children((listed && kind.derived.is_none()).then(|| {
                // The number alone where the count is only a number: the
                // heading beside it says of what.
                let plain = all && self.gaps.is_empty();
                let drawn = match plain {
                    true => read.to_string(),
                    false => count.clone(),
                };
                StateLine::new("list-count", count.clone()).pill(drawn)
            }))
            // Which cluster's, as the design's crumb. A list given its rows
            // is a part of a page that says so itself.
            .children(
                (!kind.capability.is_empty())
                    .then(|| StateLine::new("list-cluster", cluster.clone()).one_line()),
            )
            .child(div().flex_1())
            .children(
                self.picker
                    .clone()
                    .map(|picker| div().w(px(220.)).child(picker)),
            );
        // The design's refresh: an icon at the far end of the band of
        // tools, called what it does.
        let refresh = listed.then(|| {
            Button::new("refresh")
                .ghost()
                .icon(IconName::RefreshCw)
                .tooltip("Refresh")
                .on_click(cx.listener(|this, _, window, cx| this.load(window, cx)))
        });
        let body: AnyElement = match &self.read {
            Read::Failed(reason) => div()
                .px_5()
                .child(ReadFailure::new(
                    format!(
                        "The {}{within} of {cluster} could not be listed.",
                        kind.many
                    ),
                    reason.clone(),
                    cx.listener(|this, _, window, cx| this.load(window, cx)),
                ))
                .into_any_element(),
            read => v_flex()
                .flex_1()
                .min_h_0()
                .gap_3()
                // There while the rows are read, so a reader can type ahead.
                .child(
                    h_flex()
                        .flex_none()
                        .px_5()
                        .gap_2()
                        .child(
                            div().flex_1().max_w(px(420.)).child(
                                Input::new(&self.filter)
                                    .id("filter")
                                    .aria_label(format!("Filter {}", kind.many))
                                    .prefix(Icon::new(IconName::Search))
                                    .cleanable(true),
                            ),
                        )
                        .child(div().flex_1())
                        .children(refresh),
                )
                .children(matches!(read, Read::Reading).then(|| {
                    div().px_5().child(StateLine::new(
                        "page-state",
                        format!("Reading the {}{within} of {cluster}", kind.many),
                    ))
                }))
                .children(self.unread.first().map(|(_, reason)| {
                    let unread: Vec<String> =
                        self.unread.iter().map(|(one, _)| one.clone()).collect();
                    // ponytail: the first reason stands for all of them. They
                    // are nearly always the same refusal; give each its own
                    // when they are not.
                    div().flex_none().px_5().child(ErrorNotice::new(
                        "list-unread",
                        format!(
                            "Could not list {} in {}: {reason}",
                            kind.many,
                            phrase(&unread)
                        ),
                    ))
                }))
                .children((listed && kind.derived.is_some()).then(|| {
                    div()
                        .flex_none()
                        .px_5()
                        .child(StateLine::new("list-count", count))
                }))
                // Every notice whole while the page has the room. When it
                // has not, they give way and scroll: the rows keep some.
                // ponytail: scrolled by the wheel only (a screen reader has
                // every notice in its label). Give the region a tab stop
                // and arrow keys if notices this many turn out common.
                .children((!self.gaps.is_empty()).then(|| {
                    div()
                        .id("list-gaps")
                        .test_support()
                        .flex()
                        .flex_col()
                        .flex_shrink(1.)
                        .min_h(px(48.))
                        .child(
                            v_flex()
                                .gap_3()
                                .px_5()
                                .children(Unread::each("list-gap", &self.gaps))
                                .overflow_y_scrollbar(),
                        )
                }))
                // Or the newest of these reads as the newest there is, and a
                // filter that finds nothing as nothing to find. On a line of
                // its own: the heading's row has no room for a sentence.
                .children(self.cut.then(|| {
                    div().flex_none().px_5().child(StateLine::new(
                        "list-cut",
                        format!(
                            "There are more {} than these: a read stops at {APP_LIST_CAP}",
                            kind.many
                        ),
                    ))
                }))
                // The table is the page's region, not a card on it: it runs
                // to the edges, under one hairline, and gives the pane about
                // a picked row its width.
                .child(
                    div()
                        .flex()
                        .flex_1()
                        // The heading and a few rows, whatever is above.
                        .min_h(px(TABLE_LEAST))
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            // Or a table whose columns ask for more room
                            // than is left pushes the pane off the screen.
                            div().flex_1().min_w_0().child(
                                DataTable::new(&self.table)
                                    // The design's row.
                                    .with_size(px(34.))
                                    .header_row_height(px(32.))
                                    .bordered(false)
                                    .accessibility_label(format!("{} of {cluster}", kind.title)),
                            ),
                        )
                        .children(self.picked.as_ref().map(|picked| {
                            let says = picked.says.iter().cloned();
                            let facts = says
                                .fold(Facts::new("peek-facts"), |facts, (name, value)| {
                                    facts.fact(name, value)
                                });
                            let close = cx.listener(|this, _, window, cx| this.close(window, cx));
                            let logs = picked.logs.clone().map(|target| {
                                let target = Target {
                                    asks: self.asks.clone(),
                                    cluster: cluster.to_string(),
                                    ..target
                                };
                                let ask = cx.listener(move |_, _, _, cx| cx.emit(target.clone()));
                                Button::new("pane-logs")
                                    .outline()
                                    .label("Logs")
                                    .on_click(ask)
                            });
                            let yaml = picked.yaml.clone().map(|of| {
                                let of = Of {
                                    asks: self.asks.clone(),
                                    cluster: cluster.to_string(),
                                    ..of
                                };
                                let ask = cx.listener(move |_, _, _, cx| cx.emit(of.clone()));
                                Button::new("pane-yaml")
                                    .outline()
                                    .label("YAML")
                                    .on_click(ask)
                            });
                            let access = picked.access.clone().map(|subject| {
                                let subject = Subject {
                                    asks: self.asks.clone(),
                                    cluster: cluster.to_string(),
                                    ..subject
                                };
                                let ask = cx.listener(move |_, _, _, cx| cx.emit(subject.clone()));
                                Button::new("pane-access")
                                    .outline()
                                    .label("Permissions")
                                    .on_click(ask)
                            });
                            // Each its own width, not the pane's.
                            let more = h_flex().gap_2().children(yaml).children(logs);
                            let more = more.children(access);
                            SidePane::new("peek", picked.name.clone(), picked.about.clone(), close)
                                // Whole, on as many lines as it takes.
                                .children(picked.note.clone().map(Label::new))
                                .child(facts)
                                .child(more)
                        })),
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
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Mutex;

    use gpui_kit::test::{TestEventExt, TestQueryExt, TestWindowExt};
    use gpui_kit::{
        px, size, App, AppContext, Entity, Modifiers, MouseButton, Role, TestAppContext, Window,
        WindowHandle,
    };
    use serde_json::{json, Value};

    use super::{phrase, refused, Of, Reload, ResourceList, Subject, Target};
    use crate::backend::Listed;
    use crate::components::Chosen;
    use crate::fixtures::backend_answering;
    use crate::fixtures::{backend_listing_kinds, event, pod};
    use crate::kinds;

    type Opened = (WindowHandle<Root>, Entity<ResourceList>);

    /// The list of the kind `screen` opens, alone in a window, for
    /// `kind-demo`, with nothing read yet.
    fn open(cx: &mut TestAppContext, screen: &str) -> Opened {
        open_on(cx, screen, &[], "")
    }

    /// The same, for a reader who chose `chosen` on this cluster before, and
    /// a cluster whose kubeconfig entry declares the namespace `declared`.
    fn open_on(cx: &mut TestAppContext, screen: &str, chosen: &[&str], declared: &str) -> Opened {
        cx.update(gpui_kit::init);
        let kind = kinds::of(screen).unwrap();
        let chosen = strings(chosen);
        let mut list = None;
        let window = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
            let view = cx.new(|cx| {
                ResourceList::new(kind, "kind-demo", "kind-demo", &chosen, window, cx)
                    .declaring(declared)
            });
            list = Some(view.clone());
            Root::new(view, window, cx)
        });
        (window, list.unwrap())
    }

    fn strings(of: &[&str]) -> Vec<String> {
        of.iter().map(|one| one.to_string()).collect()
    }

    /// The list after a read came back with `result`.
    fn showing(cx: &mut TestAppContext, screen: &str, result: Result<Vec<Value>, &str>) -> Opened {
        let opened = open(cx, screen);
        show(cx, &opened, result.map(Listed::from));
        opened
    }

    /// A read of `opened` came back with `result`.
    fn show(cx: &mut TestAppContext, opened: &Opened, result: Result<Listed, &str>) {
        let result = result.map_err(String::from);
        cx.update(|cx| opened.1.update(cx, |list, cx| list.loaded(result, cx)));
    }

    /// What the list says the reader chose, each time it says so.
    fn said(cx: &mut TestAppContext, opened: &Opened) -> Rc<RefCell<Vec<Vec<String>>>> {
        let said = Rc::new(RefCell::new(Vec::new()));
        let heard = said.clone();
        cx.update(|cx| {
            cx.subscribe(&opened.1, move |_, chosen: &Chosen, _| {
                heard.borrow_mut().push(chosen.0.clone())
            })
            .detach()
        });
        said
    }

    /// Stand in for a cluster that has `namespaces`, each holding one
    /// deployment named after it. Gives the namespaces deployments were asked
    /// for in, in order.
    fn cluster_of(
        cx: &mut TestAppContext,
        namespaces: &'static [&'static str],
    ) -> Arc<Mutex<Vec<String>>> {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let record = asked.clone();
        cx.update(|cx| {
            cx.set_global(backend_listing_kinds(move |kind, input| {
                if kind.screen == "namespaces" {
                    let all: Vec<_> = namespaces
                        .iter()
                        .map(|one| json!({ "name": one }))
                        .collect();
                    return Ok(json!({ kind.answer: all }));
                }
                let namespace = input["namespace"].as_str().unwrap();
                record.lock().unwrap().push(namespace.to_string());
                let rows: Vec<_> = namespaces
                    .iter()
                    .filter(|one| namespace.is_empty() || **one == namespace)
                    .map(|one| deployment(one, &format!("{one}-api"), "2/2"))
                    .collect();
                Ok(json!({ kind.answer: rows }))
            }))
        });
        // The answers come from the backend's own threads.
        cx.executor().allow_parking();
        asked
    }

    fn load(cx: &mut TestAppContext, opened: &Opened) {
        see(cx, opened, |window, cx| {
            opened.1.update(cx, |list, cx| list.load(window, cx))
        });
    }

    fn press(window: &mut Window, at: gpui_kit::Bounds<gpui_kit::Pixels>, cx: &mut App) {
        window.pointer_down(at.center(), MouseButton::Left, cx);
        window.pointer_up(at.center(), MouseButton::Left, cx);
    }

    /// Open the namespace picker, or close it.
    fn picker(cx: &mut TestAppContext, opened: &Opened) {
        see(cx, opened, |window, cx| {
            let picker = window.find_all_by_role(Role::ComboBox).remove(0);
            press(window, picker.bounds(), cx)
        });
    }

    /// The namespaces the open picker offers.
    fn offered(window: &mut Window) -> Vec<String> {
        window
            .find_all_by_role(Role::ListItem)
            .iter()
            .filter_map(|row| row.label().map(str::to_string))
            .collect()
    }

    /// Tick, or untick, a namespace in the open picker.
    fn tick(cx: &mut TestAppContext, opened: &Opened, namespace: &str) {
        see(cx, opened, |window, cx| {
            let rows = window.find_all_by_role(Role::ListItem);
            let row = rows.iter().find(|row| row.label() == Some(namespace));
            press(window, row.expect("offered").bounds(), cx)
        });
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
                label(window, "namespaces").as_deref(),
                Some("Namespaces: all")
            );
            assert!(window.try_find("page-state").is_none());
            assert_eq!(label(window, "refresh").as_deref(), Some("Refresh"));
        });
    }

    /// The design's page: the count a pill of the number beside the
    /// heading, the cluster it is of after it, quiet small headings over
    /// rows 34 tall.
    #[gpui_kit::test]
    fn a_list_is_drawn_to_the_designs_measures(cx: &mut TestAppContext) {
        let nodes = ["node-a", "node-b", "node-c"].map(|name| node(name, "Ready", false));
        let opened = showing(cx, "nodes", Ok(nodes.to_vec()));
        see(cx, &opened, |window, _| {
            let count = window.find("list-count");
            // Called what it counts, and drawn as the number: the heading
            // beside it says of what.
            assert_eq!(count.label(), Some("3 nodes"));
            assert_eq!(count.bounds().size.height, px(20.));
            let words = drawn(window);
            assert!(words.iter().any(|drawn| drawn == "3"), "{words:?}");
            assert!(!words.iter().any(|drawn| drawn == "3 nodes"), "{words:?}");
            let cluster = window.find("list-cluster");
            assert_eq!(cluster.label(), Some("kind-demo"));
            assert!(cluster.bounds().left() >= count.bounds().right());

            // The design's band of tools under the head: the filter, and
            // at its far end the refresh, an icon called what it does.
            let (filter, refresh) = (window.find("filter"), window.find("refresh"));
            assert_eq!(refresh.label(), Some("Refresh"));
            let (filter, refresh) = (filter.bounds(), refresh.bounds());
            assert_eq!(refresh.size.width, refresh.size.height);
            assert!((filter.center().y - refresh.center().y).abs() <= px(1.));
            assert!(refresh.left() >= filter.right());
            assert!(filter.top() >= count.bounds().bottom());

            let rows = window.find_all_by_role(Role::Row);
            assert_eq!(rows[0].bounds().size.height, px(34.));
            let all = texts(window);
            // A heading is the list's own to draw, small and quiet. How
            // small is not in what a test can measure: a line is as tall
            // whatever its letters, so that is looked at in the window.
            let name = all.iter().find(|text| text.text() == "Name").unwrap();
            // The first column is set in as the head over it is, by 20,
            // its heading and its cells alike.
            let edge = window.find("list").bounds().left() + px(20.);
            assert_eq!(name.bounds().left(), edge);
            let cell = all.iter().find(|text| text.text() == "node-a").unwrap();
            assert_eq!(cell.bounds().left(), edge);
            // A status sits on the row's line, as the row's other words do.
            let status = all.iter().find(|text| text.text() == "Ready").unwrap();
            let off = (status.bounds().center().y - rows[0].bounds().center().y).abs();
            assert!(off <= px(1.), "{off:?}");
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
        cx.update(|cx| {
            opened
                .1
                .update(cx, |list, cx| list.loaded(Ok(more.into()), cx))
        });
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
            assert!(window.try_find("namespaces").is_none());
            assert!(window.find_all_by_role(Role::ComboBox).is_empty());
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
        cx.update(|cx| {
            opened
                .1
                .update(cx, |list, cx| list.loaded(Ok(more.into()), cx))
        });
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
        cx.update(|cx| {
            opened
                .1
                .update(cx, |list, cx| list.loaded(Ok(more.into()), cx))
        });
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
                .update(cx, |list, cx| list.loaded(Ok(three().into()), cx))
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
        // Past the filter, Tab stops at the refresh, the table, and then
        // the table's first heading.
        press(cx, "tab");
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

    #[test]
    fn namespaces_are_named_in_a_sentence_as_the_current_app_names_them() {
        let said = |of: &[&str]| phrase(&strings(of));
        assert_eq!(said(&["payments"]), "payments");
        assert_eq!(said(&["payments", "checkout"]), "payments and checkout");
        assert_eq!(said(&["a", "b", "c"]), "a, b and c");
        assert_eq!(
            said(&["a", "b", "c", "d"]),
            "4 namespaces: a, b, c and 1 more"
        );
        assert_eq!(
            said(&["a", "b", "c", "d", "e", "f"]),
            "6 namespaces: a, b, c and 3 more"
        );
    }

    #[test]
    fn a_refusal_is_told_by_the_word_or_by_the_status_code_on_its_own() {
        assert!(refused(
            "namespaces is forbidden: User \"dev\" cannot list resource \"namespaces\""
        ));
        assert!(refused("Forbidden"));
        assert!(refused("the server answered 403"));
        assert!(refused("ApiError: 403: no"));
        // A number that only holds the code is not the code.
        assert!(!refused("read 14031 bytes and timed out"));
        assert!(!refused("list namespaces timed out"));
    }

    #[gpui_kit::test]
    fn a_list_shows_every_namespace_and_offers_the_clusters_own_to_choose_from(
        cx: &mut TestAppContext,
    ) {
        let opened = open(cx, "deployments");
        let asked = cluster_of(cx, &["payments", "checkout", "batch"]);

        load(cx, &opened);
        until(cx, &opened, |window| rows(window).len() == 3);

        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "namespaces").as_deref(),
                Some("Namespaces: all")
            );
        });
        picker(cx, &opened);
        until(cx, &opened, |window| offered(window).len() == 3);
        see(cx, &opened, |window, _| {
            assert_eq!(offered(window), ["payments", "checkout", "batch"])
        });
        assert_eq!(*asked.lock().unwrap(), [""]);
    }

    #[gpui_kit::test]
    fn choosing_namespaces_reads_the_list_again_for_those_alone_and_says_what_is_chosen(
        cx: &mut TestAppContext,
    ) {
        let opened = open(cx, "deployments");
        let said = said(cx, &opened);
        let asked = cluster_of(cx, &["payments", "checkout", "batch"]);
        load(cx, &opened);
        picker(cx, &opened);
        until(cx, &opened, |window| offered(window).len() == 3);

        tick(cx, &opened, "checkout");
        until(cx, &opened, |window| names(window) == ["checkout-api"]);
        tick(cx, &opened, "batch");
        until(cx, &opened, |window| {
            names(window) == ["checkout-api", "batch-api"]
        });

        assert_eq!(
            *said.borrow(),
            [strings(&["checkout"]), strings(&["checkout", "batch"])]
        );
        let mut asked = asked.lock().unwrap().clone();
        // One read for each chosen namespace, in whichever order they ran.
        asked[2..].sort();
        assert_eq!(asked, ["", "checkout", "batch", "checkout"]);
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "namespaces").as_deref(),
                Some("Namespaces: checkout, batch")
            );
            assert_eq!(
                label(window, "list-count").as_deref(),
                Some("2 deployments")
            );
        });

        // The clear button is the way back to all of them.
        see(cx, &opened, |window, cx| window.click("clean", cx));
        until(cx, &opened, |window| rows(window).len() == 3);
        assert_eq!(said.borrow().last(), Some(&strings(&[])));
    }

    #[gpui_kit::test]
    fn a_list_opens_on_the_namespaces_the_reader_chose_before(cx: &mut TestAppContext) {
        let opened = open_on(cx, "deployments", &["checkout"], "");
        let said = said(cx, &opened);
        let asked = cluster_of(cx, &["payments", "checkout"]);

        load(cx, &opened);
        until(cx, &opened, |window| !rows(window).is_empty());

        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["checkout-api"]);
            assert_eq!(
                label(window, "namespaces").as_deref(),
                Some("Namespaces: checkout")
            );
        });
        assert_eq!(*asked.lock().unwrap(), ["checkout"]);
        // It was chosen before: nothing new to say.
        assert_eq!(*said.borrow(), Vec::<Vec<String>>::new());
    }

    #[gpui_kit::test]
    fn what_a_list_says_of_its_state_names_the_chosen_namespaces(cx: &mut TestAppContext) {
        let opened = open_on(cx, "deployments", &["payments", "checkout"], "");
        let state = |cx: &mut TestAppContext| {
            see(cx, &opened, |window, _| label(window, "page-state")).unwrap()
        };
        assert_eq!(
            state(cx),
            "Reading the deployments in payments and checkout of kind-demo"
        );

        show(cx, &opened, Ok(vec![].into()));
        assert_eq!(
            state(cx),
            "No deployments in payments and checkout of kind-demo."
        );

        show(cx, &opened, Err("the cluster did not answer"));
        assert_eq!(
            state(cx),
            "The deployments in payments and checkout of kind-demo could not be listed."
        );

        show(cx, &opened, Ok(three().into()));
        filter(cx, &opened, "zzz");
        assert_eq!(
            state(cx),
            "No deployments in payments and checkout match \"zzz\"."
        );
    }

    /// The choice is kept for the cluster, and the frame hands it to every
    /// list it opens there: one of a kind that lives in no namespace has no
    /// use for it.
    #[gpui_kit::test]
    fn a_kind_that_lives_in_no_namespace_says_nothing_of_the_namespaces_chosen_for_the_cluster(
        cx: &mut TestAppContext,
    ) {
        let opened = open_on(cx, "nodes", &["payments"], "payments");
        let state = |cx: &mut TestAppContext| {
            see(cx, &opened, |window, _| label(window, "page-state")).unwrap()
        };
        assert_eq!(state(cx), "Reading the nodes of kind-demo");

        show(cx, &opened, Ok(vec![].into()));
        assert_eq!(state(cx), "No nodes in kind-demo.");

        show(cx, &opened, Err("the cluster did not answer"));
        assert_eq!(state(cx), "The nodes of kind-demo could not be listed.");

        show(cx, &opened, Ok(vec![node("node-a", "Ready", false)].into()));
        filter(cx, &opened, "zzz");
        assert_eq!(state(cx), "No nodes match \"zzz\".");
    }

    #[gpui_kit::test]
    fn a_namespace_that_could_not_be_read_is_named_above_the_rows_of_the_others(
        cx: &mut TestAppContext,
    ) {
        let opened = open_on(cx, "deployments", &["payments", "checkout", "batch"], "");
        let refused = |namespace: &str| {
            (
                namespace.to_string(),
                format!("deployments is forbidden in {namespace}"),
            )
        };

        let partly = Listed {
            rows: vec![deployment("payments", "api", "2/2")],
            unread: vec![refused("checkout"), refused("batch")],
            ..Listed::default()
        };
        show(cx, &opened, Ok(partly));

        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "list-unread").as_deref(),
                Some("Could not list deployments in checkout and batch: deployments is forbidden in checkout")
            );
            assert_eq!(window.find("list-unread").role(), Some(Role::Alert));
            assert_eq!(names(window), ["api"]);
            assert_eq!(label(window, "list-count").as_deref(), Some("1 deployment"));
        });

        // It is about the rows it stands over: gone as soon as they are, when
        // the list is read again.
        cx.update(|cx| opened.1.update(cx, |list, cx| list.begin(cx)));
        see(cx, &opened, |window, _| {
            assert!(rows(window).is_empty());
            assert!(window.try_find("list-unread").is_none());
        });
        show(cx, &opened, Ok(three().into()));
        see(cx, &opened, |window, _| {
            assert!(window.try_find("list-unread").is_none())
        });
    }

    /// The reader ticks a second namespace while the first is still read, or
    /// presses Refresh twice: whichever answer comes last, the list shows the
    /// answer to what was asked last.
    #[gpui_kit::test]
    fn an_answer_that_comes_late_does_not_land_over_a_newer_one(cx: &mut TestAppContext) {
        let opened = open(cx, "deployments");
        let begin = |cx: &mut TestAppContext| {
            cx.update(|cx| opened.1.update(cx, |list, cx| list.begin(cx)))
        };
        let arrive = |cx: &mut TestAppContext, read: usize, result: Result<Listed, String>| {
            cx.update(|cx| {
                opened
                    .1
                    .update(cx, |list, cx| list.arrived(read, result, cx))
            })
        };
        let (older, newer) = (begin(cx), begin(cx));

        arrive(
            cx,
            newer,
            Ok(vec![deployment("checkout", "cart", "1/2")].into()),
        );
        arrive(cx, older, Ok(three().into()));
        see(cx, &opened, |window, _| assert_eq!(names(window), ["cart"]));

        // Nor does an old failure take the rows away.
        let (older, newer) = (begin(cx), begin(cx));
        arrive(
            cx,
            newer,
            Ok(vec![deployment("checkout", "cart", "1/2")].into()),
        );
        arrive(cx, older, Err("the cluster did not answer".into()));
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["cart"]);
            assert!(window.try_find("retry").is_none());
        });

        // While the newest is still on its way the list is being read,
        // whatever came back for an older one.
        let (older, _newest) = (begin(cx), begin(cx));
        arrive(cx, older, Ok(three().into()));
        see(cx, &opened, |window, _| {
            assert!(rows(window).is_empty());
            assert_eq!(
                label(window, "page-state").as_deref(),
                Some("Reading the deployments of kind-demo")
            );
        });
    }

    /// A stand-in for a cluster whose credential may read the namespace
    /// `team-a` and nothing across namespaces, and fails to list namespaces
    /// with `reason`.
    fn team_a_only(cx: &mut TestAppContext, reason: &'static str) {
        cx.update(|cx| {
            cx.set_global(backend_listing_kinds(move |kind, input| {
                match (kind.screen, input["namespace"].as_str()) {
                    ("namespaces", _) => Err(reason.into()),
                    (_, Some("team-a")) => {
                        Ok(json!({ kind.answer: [deployment("team-a", "api", "2/2")] }))
                    }
                    _ => Err("deployments is forbidden at the cluster scope".into()),
                }
            }))
        });
        cx.executor().allow_parking();
    }

    const REFUSED: &str =
        "namespaces is forbidden: User \"dev\" cannot list resource \"namespaces\"";

    /// The current app's fallback: a credential kept to some namespaces
    /// usually may not list namespaces either, and every list of all of them
    /// would fail the same way.
    #[gpui_kit::test]
    fn a_credential_that_may_not_list_namespaces_gets_the_one_its_kubeconfig_declares(
        cx: &mut TestAppContext,
    ) {
        let opened = open_on(cx, "deployments", &[], "team-a");
        let said = said(cx, &opened);
        team_a_only(cx, REFUSED);

        load(cx, &opened);
        until(cx, &opened, |window| !rows(window).is_empty());

        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["api"]);
            assert_eq!(
                label(window, "namespaces").as_deref(),
                Some("Namespaces: team-a")
            );
        });
        // So the next list of this cluster starts there.
        assert_eq!(*said.borrow(), [strings(&["team-a"])]);
        picker(cx, &opened);
        see(cx, &opened, |window, _| {
            assert_eq!(offered(window), ["team-a"])
        });
    }

    #[gpui_kit::test]
    fn a_failure_to_list_namespaces_narrows_nothing_unless_it_is_a_refusal_with_one_declared(
        cx: &mut TestAppContext,
    ) {
        for (reason, declared, chosen) in [
            // Not a refusal: the cluster may answer a moment later.
            ("list namespaces timed out", "team-a", &[][..]),
            // Nothing to fall back to.
            (REFUSED, "", &[][..]),
        ] {
            let opened = open_on(cx, "deployments", chosen, declared);
            let said = said(cx, &opened);
            team_a_only(cx, reason);

            load(cx, &opened);
            until(cx, &opened, |window| window.try_find("retry").is_some());

            see(cx, &opened, |window, _| {
                assert_eq!(
                    label(window, "namespaces").as_deref(),
                    Some("Namespaces: all"),
                    "{reason}"
                );
                assert_eq!(
                    label(window, "load-error").as_deref(),
                    Some("deployments is forbidden at the cluster scope")
                );
            });
            assert_eq!(*said.borrow(), Vec::<Vec<String>>::new(), "{reason}");
        }
    }

    /// The reader's own choice is not overruled by the fallback.
    #[gpui_kit::test]
    fn a_refusal_to_list_namespaces_leaves_what_the_reader_chose(cx: &mut TestAppContext) {
        let opened = open_on(cx, "deployments", &["team-b"], "team-a");
        let said = said(cx, &opened);
        team_a_only(cx, REFUSED);

        load(cx, &opened);
        until(cx, &opened, |window| window.try_find("retry").is_some());

        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "namespaces").as_deref(),
                Some("Namespaces: team-b")
            );
        });
        assert_eq!(*said.borrow(), Vec::<Vec<String>>::new());
    }

    #[gpui_kit::test]
    fn the_keyboard_reaches_the_namespace_picker_and_chooses_in_it(cx: &mut TestAppContext) {
        let opened = open(cx, "deployments");
        let said = said(cx, &opened);
        cluster_of(cx, &["payments", "checkout"]);
        load(cx, &opened);
        until(cx, &opened, |window| rows(window).len() == 2);
        let press = |cx: &mut TestAppContext, key: &str| {
            see(cx, &opened, |window, cx| window.press(key, cx));
        };
        let picker = |cx: &mut TestAppContext| {
            see(cx, &opened, |window, _| {
                window.find_all_by_role(Role::ComboBox).remove(0)
            })
        };

        // Back from the filter: the picker is the stop before it.
        see(cx, &opened, |window, cx| window.click("filter", cx));
        press(cx, "shift-tab");
        assert_eq!(picker(cx).focused(), Some(true));

        press(cx, "enter");
        until(cx, &opened, |window| offered(window).len() == 2);
        // Down to a namespace and Enter ticks it; the list stays open for
        // the next.
        press(cx, "down");
        press(cx, "enter");
        press(cx, "down");
        press(cx, "enter");
        until(cx, &opened, |_| said.borrow().len() == 2);
        assert_eq!(
            *said.borrow(),
            [strings(&["payments"]), strings(&["payments", "checkout"])]
        );

        // Escape closes it and leaves the keyboard where it was.
        press(cx, "escape");
        see(cx, &opened, |window, _| assert!(offered(window).is_empty()));
        assert_eq!(picker(cx).expanded(), Some(false));
        assert_eq!(picker(cx).focused(), Some(true));
        // Refresh is there once the read the last choice began is back.
        // It is the stop after the filter.
        until(cx, &opened, |window| window.try_find("refresh").is_some());
        press(cx, "tab");
        press(cx, "tab");
        see(cx, &opened, |window, _| {
            assert_eq!(window.find("refresh").focused(), Some(true))
        });
    }

    /// Press the row of the resource called `name`, as a reader picks one.
    fn pick(cx: &mut TestAppContext, opened: &Opened, name: &str) {
        see(cx, opened, |window, cx| {
            let row = window
                .find_all_by_role(Role::Row)
                .iter()
                .find(|row| {
                    row.label()
                        .is_some_and(|label| label.split(", ").next() == Some(name))
                })
                .map(|row| row.bounds().center())
                .unwrap();
            window.pointer_down(row, MouseButton::Left, cx);
            window.pointer_up(row, MouseButton::Left, cx);
        });
    }

    /// What the pane beside the list says, in order. Nothing when there is
    /// no pane.
    fn peek(cx: &mut TestAppContext, opened: &Opened) -> Vec<String> {
        see(cx, opened, |window, _| {
            texts(window)
                .iter()
                .filter(|text| text.path().contains(&"peek".into()))
                .map(|text| text.text().to_string())
                .collect()
        })
    }

    /// What the pane is called, which is what it is about.
    fn about(cx: &mut TestAppContext, opened: &Opened) -> Option<String> {
        see(cx, opened, |window, _| label(window, "peek"))
    }

    /// A problem as [`crate::problems::derive`] gives one.
    fn problem(severity: &str, kind: &str, namespace: &str, object: &str, reason: &str) -> Value {
        json!({
            "name": format!("{kind}/{object}"), "namespace": namespace, "severity": severity,
            "kind": kind, "group": "", "object": object, "reason": reason,
            "detail": "0/1 ready · 14 restarts", "age": "3m", "created": "2026-12-27T08:00:00Z",
        })
    }

    fn three_problems() -> Vec<Value> {
        vec![
            problem("critical", "Pod", "checkout", "web", "CrashLoopBackOff"),
            problem("warning", "Node", "", "worker", "Ready,SchedulingDisabled"),
            problem("past", "Pod", "payments", "ledger", "BackOff"),
        ]
    }

    fn gap(what: &str, why: &str) -> (String, String) {
        (what.to_string(), why.to_string())
    }

    /// Problems are worked out from three lists. One of them missing is not
    /// a list with fewer problems: the page says what it could not read,
    /// and counts no further than it read.
    #[gpui_kit::test]
    fn problems_are_counted_as_far_as_was_read_and_what_was_not_read_is_said(
        cx: &mut TestAppContext,
    ) {
        let opened = showing(cx, "problems", Ok(three_problems()));
        assert_eq!(
            count(cx, &opened).as_deref(),
            Some("2 current problems, 1 earlier warning")
        );
        see(cx, &opened, |window, _| {
            // Worst first, as they were worked out: no column leads.
            let reasons: Vec<_> = rows(window)
                .iter()
                .map(|row| row.split(", ").next().unwrap().to_string())
                .collect();
            assert_eq!(
                reasons,
                ["CrashLoopBackOff", "Ready,SchedulingDisabled", "BackOff"]
            );
            assert!(window.try_find("list-gap-0").is_none());
        });

        let partly = Listed {
            rows: three_problems(),
            gaps: vec![
                gap("the events in payments", "events is forbidden"),
                gap(
                    "the pods past the first 2000",
                    "A read returns no more than 2000 rows.",
                ),
                gap("the events in batch", "events is forbidden"),
            ],
            ..Listed::default()
        };
        show(cx, &opened, Ok(partly));
        assert_eq!(
            count(cx, &opened).as_deref(),
            Some("At least 2 current problems, 1 earlier warning")
        );
        see(cx, &opened, |window, _| {
            // One notice for each reason, naming everything it kept back.
            assert_eq!(
                label(window, "list-gap-0").as_deref(),
                Some("The events in payments and the events in batch could not be read.")
            );
            assert_eq!(
                label(window, "list-gap-0-reason").as_deref(),
                Some("events is forbidden")
            );
            assert_eq!(
                label(window, "list-gap-1").as_deref(),
                Some("The pods past the first 2000 could not be read.")
            );
            assert!(window.try_find("list-gap-2").is_none());
            assert_eq!(rows(window).len(), 3);
        });

        // Under a filter the count stays the cluster's, and says how many
        // of them are shown.
        filter(cx, &opened, "backoff");
        assert_eq!(
            count(cx, &opened).as_deref(),
            Some("At least 2 current problems, 1 earlier warning · 2 shown")
        );
    }

    #[gpui_kit::test]
    fn no_problems_is_said_of_the_cluster_only_when_all_of_it_was_read(cx: &mut TestAppContext) {
        let opened = showing(cx, "problems", Ok(vec![]));
        let state =
            |cx: &mut TestAppContext| see(cx, &opened, |window, _| label(window, "page-state"));
        assert_eq!(count(cx, &opened).as_deref(), Some("No current problems"));
        assert_eq!(
            state(cx).as_deref(),
            Some("No problems in any namespace of kind-demo.")
        );

        let partly = Listed {
            gaps: vec![gap("the nodes", "nodes is forbidden")],
            ..Listed::default()
        };
        show(cx, &opened, Ok(partly));
        assert_eq!(
            count(cx, &opened).as_deref(),
            Some("No problems found in what was read")
        );
        assert_eq!(
            state(cx).as_deref(),
            Some("No problems in what could be read of kind-demo.")
        );
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "list-gap-0").as_deref(),
                Some("The nodes could not be read.")
            )
        });
    }

    /// The pane is about what the problem is about. A read that left
    /// something out says nothing of a problem it does not list.
    #[gpui_kit::test]
    fn a_problems_pane_names_what_it_is_about_and_outlasts_a_read_with_a_gap(
        cx: &mut TestAppContext,
    ) {
        let opened = showing(cx, "problems", Ok(three_problems()));
        pick(cx, &opened, "CrashLoopBackOff");
        assert_eq!(
            about(cx, &opened).as_deref(),
            Some("CrashLoopBackOff, Pod · checkout")
        );
        assert_eq!(
            peek(cx, &opened),
            [
                "CrashLoopBackOff",
                "Pod · checkout",
                "0/1 ready · 14 restarts",
                "Severity",
                "Critical",
                "Resource",
                "Pod web",
                "Age",
                "3m",
                "Warnings",
                "—",
            ]
        );
        pick(cx, &opened, "Ready,SchedulingDisabled");
        assert_eq!(
            about(cx, &opened).as_deref(),
            Some("Ready,SchedulingDisabled, Node")
        );

        let without = |gaps: Vec<(String, String)>| Listed {
            rows: three_problems().split_off(2),
            gaps,
            ..Listed::default()
        };
        show(
            cx,
            &opened,
            Ok(without(vec![gap("the nodes", "nodes is forbidden")])),
        );
        assert_eq!(
            about(cx, &opened).as_deref(),
            Some("Ready,SchedulingDisabled, Node")
        );
        // Read whole, and the node is no problem any more.
        show(cx, &opened, Ok(without(vec![])));
        assert_eq!(about(cx, &opened), None);
    }

    /// A security page must not say "3 subjects" of a cluster whose bindings
    /// it could not all read, and a User and a Group of one name are two.
    #[gpui_kit::test]
    fn subjects_are_counted_as_far_as_was_read_and_two_of_one_name_are_told_apart(
        cx: &mut TestAppContext,
    ) {
        let subjects = || {
            vec![
                json!({ "kind": "User", "name": "alice", "namespace": null }),
                json!({ "kind": "Group", "name": "alice", "namespace": null }),
                json!({ "kind": "ServiceAccount", "name": "builder", "namespace": "payments" }),
            ]
        };
        let opened = showing(cx, "access", Ok(subjects()));
        assert_eq!(count(cx, &opened).as_deref(), Some("3 subjects"));
        see(cx, &opened, |window, cx| {
            // It is asked of the cluster: there are no namespaces to choose.
            assert!(window.find_all_by_role(Role::ComboBox).is_empty());
            let rows = window.find_all_by_role(Role::Row);
            let group = rows
                .iter()
                .find(|row| row.label() == Some("alice, Group, —"));
            let at = group.expect("a row for the group").bounds().center();
            window.pointer_down(at, MouseButton::Left, cx);
            window.pointer_up(at, MouseButton::Left, cx);
        });
        let about = |cx: &mut TestAppContext| {
            let said = peek(cx, &opened);
            (
                said.contains(&"Group".to_string()),
                said.contains(&"User".to_string()),
            )
        };
        assert_eq!(about(cx), (true, false));
        // Read again: the pane is still about the group, not its namesake.
        show(cx, &opened, Ok(Listed::from(subjects())));
        assert_eq!(about(cx), (true, false));

        let partly = Listed {
            rows: subjects(),
            gaps: vec![gap("the RoleBindings", "rolebindings is forbidden")],
            ..Listed::default()
        };
        show(cx, &opened, Ok(partly));
        assert_eq!(count(cx, &opened).as_deref(), Some("At least 3 subjects"));
        see(cx, &opened, |window, cx| {
            assert!(window.try_find("list-gap-0").is_some());
            window.click("filter", cx);
            window.input("builder", cx);
        });
        assert_eq!(
            count(cx, &opened).as_deref(),
            Some("1 of at least 3 subjects")
        );
    }

    /// The pane says a few facts; the manifest says the rest. The list says
    /// which resource of which cluster is meant, and whoever holds the
    /// list shows it.
    #[gpui_kit::test]
    fn a_pane_offers_the_manifest_of_what_it_is_about_where_there_is_one(cx: &mut TestAppContext) {
        let heard = |cx: &mut TestAppContext, opened: &Opened| {
            let asked = Rc::new(RefCell::new(Vec::new()));
            let record = asked.clone();
            cx.update(|cx| {
                cx.subscribe(&opened.1, move |_, of: &Of, _| {
                    record.borrow_mut().push(of.clone())
                })
                .detach()
            });
            asked
        };
        let of = |kind: &'static str, namespace: &str, name: &str| Of {
            asks: "kind-demo".into(),
            cluster: "kind-demo".into(),
            kind,
            namespace: namespace.into(),
            name: name.into(),
        };
        let worker = pod("payments", "ledger-worker", "Pending", "CrashLoopBackOff");
        let opened = showing(cx, "pods", Ok(vec![worker]));
        let asked = heard(cx, &opened);
        pick(cx, &opened, "ledger-worker");
        see(cx, &opened, |window, cx| {
            assert_eq!(label(window, "pane-yaml").as_deref(), Some("YAML"));
            window.click("pane-yaml", cx);
        });
        assert_eq!(*asked.borrow(), [of("Pod", "payments", "ledger-worker")]);

        // One that lives in no namespace is asked for without one.
        let opened = showing(
            cx,
            "nodes",
            Ok(vec![json!({ "name": "node-1", "status": "Ready" })]),
        );
        let asked = heard(cx, &opened);
        pick(cx, &opened, "node-1");
        see(cx, &opened, |window, cx| window.click("pane-yaml", cx));
        assert_eq!(*asked.borrow(), [of("Node", "", "node-1")]);

        // An event's row is not named as its object is: no manifest.
        let opened = showing(
            cx,
            "events",
            Ok(vec![event(
                "BackOff",
                "Warning",
                "2m",
                "2026-12-30T10:00:00Z",
            )]),
        );
        pick(cx, &opened, "BackOff");
        see(cx, &opened, |window, _| {
            assert!(window.try_find("peek").is_some());
            assert!(window.try_find("pane-yaml").is_none());
        });
    }

    /// The permissions of a subject are one answer's, with its bindings:
    /// the list that shows them does not read, it asks its keeper to. And
    /// a resource is a row again for each place it may be acted on in.
    #[gpui_kit::test]
    fn a_list_given_its_rows_asks_its_keeper_to_read_and_tells_rows_of_one_name_apart(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            cx.set_global(backend_answering(|_, _| {
                Err("the list read for itself".into())
            }))
        });
        let mut list = None;
        let window = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
            let view = cx.new(|cx| {
                let kind = &kinds::PERMISSIONS;
                ResourceList::new(kind, "kind-demo", "kind-demo", &[], window, cx).fed()
            });
            list = Some(view.clone());
            Root::new(view, window, cx)
        });
        let opened: Opened = (window, list.unwrap());
        let asked = Rc::new(RefCell::new(0));
        let count_it = asked.clone();
        cx.update(|cx| {
            cx.subscribe(&opened.1, move |_, _: &Reload, _| {
                *count_it.borrow_mut() += 1
            })
            .detach()
        });
        see(cx, &opened, |window, cx| {
            opened.1.update(cx, |list, cx| list.load(window, cx))
        });
        cx.run_until_parked();
        assert_eq!(*asked.borrow(), 1);
        see(cx, &opened, |window, _| {
            let said = label(window, "page-state").unwrap_or_default();
            assert!(said.starts_with("Reading"), "{said}");
        });

        let permission = |scope: &str, names: &str| {
            json!({
                "key": format!("{scope}/{names}"), "name": "pods", "get": "get", "by": "Role r",
                "scope": scope, "names": names, "via": "RoleBinding one, Role r: get",
            })
        };
        let both = || {
            vec![
                permission("Whole cluster", ""),
                permission("payments", "api"),
            ]
        };
        show(cx, &opened, Ok(Listed::from(both())));
        assert_eq!(count(cx, &opened).as_deref(), Some("2 permissions"));
        see(cx, &opened, |window, cx| {
            let rows = window.find_all_by_role(Role::Row);
            let second = rows.iter().find(|row| {
                row.label() == Some("pods, payments, api, get, —, —, —, —, —, —, Role r")
            });
            let at = second.expect("a row for the namespace").bounds().center();
            window.pointer_down(at, MouseButton::Left, cx);
            window.pointer_up(at, MouseButton::Left, cx);
        });
        let named = |cx: &mut TestAppContext| peek(cx, &opened).contains(&"api".to_string());
        assert!(named(cx), "{:?}", peek(cx, &opened));
        // Given its rows again, the pane is still about the second.
        show(cx, &opened, Ok(Listed::from(both())));
        assert!(named(cx), "{:?}", peek(cx, &opened));

        see(cx, &opened, |window, cx| window.click("refresh", cx));
        cx.run_until_parked();
        assert_eq!(*asked.borrow(), 2);
    }

    /// The pane about a subject is where a reader asks what it may do. The
    /// list says who of which cluster is meant; whoever holds the list
    /// shows the answer.
    #[gpui_kit::test]
    fn a_subjects_pane_offers_what_it_is_granted_where_it_can_be_asked_about(
        cx: &mut TestAppContext,
    ) {
        let opened = showing(
            cx,
            "access",
            Ok(vec![
                json!({ "kind": "ServiceAccount", "name": "builder", "namespace": "payments" }),
                json!({ "kind": "ServiceAccount", "name": "stray", "namespace": null }),
            ]),
        );
        let asked = Rc::new(RefCell::new(Vec::new()));
        let record = asked.clone();
        cx.update(|cx| {
            cx.subscribe(&opened.1, move |_, subject: &Subject, _| {
                record.borrow_mut().push(subject.clone())
            })
            .detach()
        });
        pick(cx, &opened, "builder");
        see(cx, &opened, |window, cx| {
            assert_eq!(label(window, "pane-access").as_deref(), Some("Permissions"));
            // A subject is no object of the cluster's: it has no manifest.
            assert!(window.try_find("pane-yaml").is_none());
            window.click("pane-access", cx);
        });
        assert_eq!(
            *asked.borrow(),
            [Subject {
                asks: "kind-demo".into(),
                cluster: "kind-demo".into(),
                kind: "ServiceAccount".into(),
                namespace: "payments".into(),
                name: "builder".into(),
            }]
        );
        // The pane says who: an account's name is its namespace's, and the
        // cluster has a "default" in each.
        assert_eq!(
            about(cx, &opened).as_deref(),
            Some("builder, ServiceAccount · payments")
        );
        // An account in no namespace is nobody to ask about.
        pick(cx, &opened, "stray");
        see(cx, &opened, |window, _| {
            assert!(window.try_find("peek").is_some());
            assert!(window.try_find("pane-access").is_none());
        });
    }

    /// The pane about a pod is where a reader asks what it last wrote. The
    /// list says which container of which pod of which cluster is meant;
    /// whoever holds the list opens the log.
    #[gpui_kit::test]
    fn a_pods_pane_offers_its_log_and_names_the_container_it_means(cx: &mut TestAppContext) {
        let mut worker = pod("payments", "ledger-worker", "Pending", "CrashLoopBackOff");
        worker["containers"] = json!([
            { "name": "migrate", "kind": "init" },
            { "name": "worker", "kind": "app" },
        ]);
        // A row that names no container has no log to ask for.
        let cart = pod("checkout", "cart", "Running", "Running");
        let opened = showing(cx, "pods", Ok(vec![cart, worker.clone()]));
        let asked = Rc::new(RefCell::new(Vec::new()));
        let heard = asked.clone();
        cx.update(|cx| {
            cx.subscribe(&opened.1, move |_, target: &Target, _| {
                heard.borrow_mut().push(target.clone())
            })
            .detach()
        });

        pick(cx, &opened, "cart");
        see(cx, &opened, |window, _| {
            assert!(window.try_find("pane-logs").is_none())
        });
        pick(cx, &opened, "ledger-worker");
        see(cx, &opened, |window, cx| {
            assert_eq!(label(window, "pane-logs").as_deref(), Some("Logs"));
            window.click("pane-logs", cx);
        });
        assert_eq!(
            *asked.borrow(),
            [Target {
                asks: "kind-demo".into(),
                cluster: "kind-demo".into(),
                namespace: "payments".into(),
                pod: "ledger-worker".into(),
                container: "worker".into(),
            }]
        );

        // Only a pod has a log, whatever a row of another kind carries.
        let mut api = deployment("payments", "api", "2/2");
        api["containers"] = worker["containers"].clone();
        let opened = showing(cx, "deployments", Ok(vec![api]));
        pick(cx, &opened, "api");
        see(cx, &opened, |window, _| {
            assert!(window.try_find("peek").is_some());
            assert!(window.try_find("pane-logs").is_none());
        });
    }

    fn two_pods() -> Vec<Value> {
        vec![
            pod("checkout", "cart", "Running", "Running"),
            pod("payments", "ledger-worker", "Pending", "CrashLoopBackOff"),
        ]
    }

    #[gpui_kit::test]
    fn picking_a_row_opens_a_pane_beside_the_list_that_says_what_the_row_carries(
        cx: &mut TestAppContext,
    ) {
        let opened = showing(cx, "pods", Ok(two_pods()));
        assert_eq!(about(cx, &opened), None);

        pick(cx, &opened, "ledger-worker");
        assert_eq!(
            about(cx, &opened).as_deref(),
            Some("ledger-worker, Pod · payments")
        );
        assert_eq!(
            peek(cx, &opened),
            [
                "ledger-worker",
                "Pod · payments",
                "Status",
                "CrashLoopBackOff",
                "Ready",
                "0/1",
                "Restarts",
                "7",
                "Age",
                "3d",
                "Node",
                "node-1",
                "Pod IP",
                "—",
                "Image",
                "acme/app:1",
            ]
        );

        // It is about the row picked, and follows the pick to another.
        pick(cx, &opened, "cart");
        assert_eq!(about(cx, &opened).as_deref(), Some("cart, Pod · checkout"));
        see(cx, &opened, |window, _| {
            assert_eq!(picked(window), ["cart"])
        });
    }

    /// A secret's row says how many keys it has. The pane says what the
    /// kind declares of a row, never the row.
    #[gpui_kit::test]
    fn a_secrets_pane_says_its_type_and_how_many_keys_and_nothing_of_what_they_hold(
        cx: &mut TestAppContext,
    ) {
        let secret = json!({
            "name": "ledger-db", "namespace": "payments", "type": "Opaque", "keys": 2,
            "age": "9d", "data": { "password": "aHVudGVyMg==" },
        });
        let opened = showing(cx, "secrets", Ok(vec![secret]));
        pick(cx, &opened, "ledger-db");
        assert_eq!(
            peek(cx, &opened),
            [
                "ledger-db",
                "Secret · payments",
                "Type",
                "Opaque",
                "Keys",
                "2",
                "Age",
                "9d"
            ]
        );
    }

    #[gpui_kit::test]
    fn the_pane_closes_by_its_button_or_by_escape_and_lets_go_of_the_row(cx: &mut TestAppContext) {
        let opened = showing(cx, "pods", Ok(two_pods()));
        let gone = |cx: &mut TestAppContext| {
            assert_eq!(about(cx, &opened), None);
            see(cx, &opened, |window, _| assert!(picked(window).is_empty()));
        };

        pick(cx, &opened, "ledger-worker");
        see(cx, &opened, |window, cx| window.click("pane-close", cx));
        gone(cx);

        pick(cx, &opened, "ledger-worker");
        assert!(about(cx, &opened).is_some());
        see(cx, &opened, |window, cx| window.press("escape", cx));
        gone(cx);
    }

    #[gpui_kit::test]
    fn the_pane_stays_while_the_list_is_read_again_and_says_what_the_row_carries_after(
        cx: &mut TestAppContext,
    ) {
        let opened = showing(cx, "pods", Ok(two_pods()));
        pick(cx, &opened, "ledger-worker");
        let begin = |cx: &mut TestAppContext| {
            cx.update(|cx| opened.1.update(cx, |list, cx| list.begin(cx)));
        };
        let restarts = |cx: &mut TestAppContext| {
            let says = peek(cx, &opened);
            let at = says.iter().position(|said| said == "Restarts").unwrap();
            says[at + 1].clone()
        };

        // No rows while they are read, and the pane as it was.
        begin(cx);
        see(cx, &opened, |window, _| assert!(rows(window).is_empty()));
        assert_eq!(restarts(cx), "7");

        // The rows come back with the pod restarted once more, and another
        // pod before it.
        let mut again = two_pods();
        again[1]["restarts"] = json!(8);
        again.insert(0, pod("checkout", "api", "Running", "Running"));
        show(cx, &opened, Ok(again.clone().into()));
        assert_eq!(restarts(cx), "8");
        see(cx, &opened, |window, _| {
            assert_eq!(picked(window), ["ledger-worker"])
        });

        // A read that failed has no list to be beside. The pane is back
        // with the rows.
        begin(cx);
        show(cx, &opened, Err("the cluster did not answer"));
        assert_eq!(about(cx, &opened), None);
        show(cx, &opened, Ok(again.into()));
        assert_eq!(restarts(cx), "8");
    }

    /// The resource the table has picked, whether or not its row is drawn:
    /// a long list draws only the rows in view.
    fn picked_in_table(cx: &mut TestAppContext, opened: &Opened) -> Option<String> {
        cx.update(|cx| {
            let table = opened.1.read(cx).table.read(cx);
            let row = table.delegate().row(table.selected_row()?);
            Some(row.resource["name"].as_str().unwrap().to_string())
        })
    }

    #[gpui_kit::test]
    fn a_row_picked_in_a_long_list_is_still_picked_when_a_read_puts_it_out_of_view(
        cx: &mut TestAppContext,
    ) {
        let pods = |from: usize| -> Vec<Value> {
            (from..60)
                .map(|n| pod("payments", &format!("pod-{n:02}"), "Running", "Running"))
                .collect()
        };
        let opened = showing(cx, "pods", Ok(pods(40)));
        pick(cx, &opened, "pod-41");
        assert_eq!(picked_in_table(cx, &opened).as_deref(), Some("pod-41"));

        // Read again, there are forty more before it: too many to draw.
        cx.update(|cx| opened.1.update(cx, |list, cx| list.begin(cx)));
        assert_eq!(picked_in_table(cx, &opened), None);
        show(cx, &opened, Ok(pods(0).into()));
        see(cx, &opened, |window, _| {
            assert!(rows(window).len() < 60);
            assert!(picked(window).is_empty());
        });
        assert_eq!(picked_in_table(cx, &opened).as_deref(), Some("pod-41"));
        assert_eq!(
            about(cx, &opened).as_deref(),
            Some("pod-41, Pod · payments")
        );

        // And when a filter that hid it is taken away.
        filter(cx, &opened, "pod-0");
        assert_eq!(picked_in_table(cx, &opened), None);
        see(cx, &opened, |window, cx| window.click("clean", cx));
        cx.run_until_parked();
        assert_eq!(picked_in_table(cx, &opened).as_deref(), Some("pod-41"));
    }

    /// A read that could not reach a namespace says nothing of what is in
    /// it: a resource picked there is not gone.
    #[gpui_kit::test]
    fn the_pane_stays_when_the_namespace_of_what_it_is_about_could_not_be_read(
        cx: &mut TestAppContext,
    ) {
        let opened = open_on(cx, "pods", &["payments", "checkout"], "");
        show(cx, &opened, Ok(two_pods().into()));
        pick(cx, &opened, "ledger-worker");
        let cart = || vec![pod("checkout", "cart", "Running", "Running")];
        let partly = |unread: &str| Listed {
            rows: cart(),
            unread: vec![(unread.to_string(), "pods is forbidden".to_string())],
            ..Listed::default()
        };

        show(cx, &opened, Ok(partly("payments")));
        assert_eq!(
            about(cx, &opened).as_deref(),
            Some("ledger-worker, Pod · payments")
        );
        // Another namespace unread is no reason to keep it.
        show(cx, &opened, Ok(partly("checkout")));
        assert_eq!(about(cx, &opened), None);
    }

    #[gpui_kit::test]
    fn the_pane_closes_when_the_list_no_longer_has_what_it_is_about(cx: &mut TestAppContext) {
        let opened = showing(cx, "pods", Ok(two_pods()));
        pick(cx, &opened, "ledger-worker");
        assert!(about(cx, &opened).is_some());
        let cart = vec![pod("checkout", "cart", "Running", "Running")];
        show(cx, &opened, Ok(cart.into()));
        assert_eq!(about(cx, &opened), None);

        // A pod of that name made later is not the one the reader picked
        // up: nothing opens by itself.
        show(cx, &opened, Ok(two_pods().into()));
        assert_eq!(about(cx, &opened), None);
        see(cx, &opened, |window, _| assert!(picked(window).is_empty()));
    }

    #[gpui_kit::test]
    fn a_filter_that_hides_the_picked_row_leaves_its_pane_and_the_row_is_picked_when_it_shows_again(
        cx: &mut TestAppContext,
    ) {
        let opened = showing(cx, "pods", Ok(two_pods()));
        pick(cx, &opened, "ledger-worker");
        filter(cx, &opened, "cart");
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), ["cart"]);
            assert!(picked(window).is_empty());
        });
        assert_eq!(
            about(cx, &opened).as_deref(),
            Some("ledger-worker, Pod · payments")
        );

        // Read again behind the filter, the pane says what the row carries
        // now, though no row shows it.
        let mut again = two_pods();
        again[1]["restarts"] = json!(8);
        show(cx, &opened, Ok(again.into()));
        let says = peek(cx, &opened);
        let restarts = says.iter().position(|said| said == "Restarts").unwrap();
        assert_eq!(says[restarts + 1], "8");

        see(cx, &opened, |window, cx| window.click("clean", cx));
        see(cx, &opened, |window, _| {
            assert_eq!(picked(window), ["ledger-worker"])
        });
        assert!(about(cx, &opened).is_some());
    }

    #[gpui_kit::test]
    fn the_keyboard_moves_the_pick_and_reaches_the_panes_close_button(cx: &mut TestAppContext) {
        let opened = showing(cx, "pods", Ok(two_pods()));
        let press = |cx: &mut TestAppContext, key: &str| {
            see(cx, &opened, |window, cx| window.press(key, cx));
        };
        pick(cx, &opened, "cart");
        press(cx, "down");
        assert_eq!(
            about(cx, &opened).as_deref(),
            Some("ledger-worker, Pod · payments")
        );

        // Past the table and its headings, Tab comes to the pane.
        let closes = |cx: &mut TestAppContext| {
            see(cx, &opened, |window, _| {
                window.find("pane-close").focused() == Some(true)
            })
        };
        let mut tabs = 0;
        while !closes(cx) {
            tabs += 1;
            assert!(tabs < 12, "Tab never came to the pane's close button");
            press(cx, "tab");
        }
        press(cx, "enter");
        assert_eq!(about(cx, &opened), None);

        // The keyboard is back on the table: an arrow picks a row again.
        press(cx, "down");
        assert_eq!(about(cx, &opened).as_deref(), Some("cart, Pod · checkout"));
    }

    /// Nodes: the kind whose columns ask for the most room, more than the
    /// pane leaves the table.
    #[gpui_kit::test]
    fn the_pane_takes_its_width_from_the_table_and_moves_nothing_above_them(
        cx: &mut TestAppContext,
    ) {
        let nodes = vec![
            node("node-a", "Ready", false),
            node("node-b", "Ready", true),
        ];
        let opened = showing(cx, "nodes", Ok(nodes));
        let above = |cx: &mut TestAppContext| {
            see(cx, &opened, |window, _| {
                ["list-count", "refresh", "filter"].map(|id| window.find(id).bounds())
            })
        };
        let before = above(cx);
        pick(cx, &opened, "node-a");
        assert_eq!(above(cx), before);
        see(cx, &opened, |window, _| {
            let (screen, pane) = (window.find("list").bounds(), window.find("peek").bounds());
            assert_eq!(pane.right(), screen.right());
            assert_eq!(pane.bottom(), screen.bottom());
            let rows = window.find_all_by_role(Role::Row);
            // The heading row and the rows run from the screen's edge to
            // the pane, which starts where they do.
            for row in &rows {
                let row = row.bounds();
                assert_eq!((row.left(), row.right()), (screen.left(), pane.left()));
            }
            assert!(pane.top() <= rows[0].bounds().top());
            assert!(pane.top() > window.find("filter").bounds().bottom());
        });
    }

    /// Four events as a cluster sends them: in no order.
    fn four_events() -> Vec<Value> {
        vec![
            event("Pulled", "Normal", "5m", "2026-12-31T09:55:00Z"),
            event("Scheduled", "Normal", "38m", "2026-12-31T09:22:00Z"),
            event("BackOff", "Warning", "20s", "2026-12-31T09:59:40Z"),
            // As old as another by what it shows, and seen later.
            event("Started", "Normal", "5m", "2026-12-31T09:55:20Z"),
        ]
    }

    const NEWEST_FIRST: [&str; 4] = ["BackOff", "Started", "Pulled", "Scheduled"];

    #[gpui_kit::test]
    fn events_start_newest_first_and_a_headings_third_press_goes_back_to_that(
        cx: &mut TestAppContext,
    ) {
        let opened = showing(cx, "events", Ok(four_events()));
        see(cx, &opened, |window, cx| {
            assert_eq!(names(window), NEWEST_FIRST);
            window.click(("icon-sort", 0usize), cx);
            assert_eq!(names(window), ["Started", "Scheduled", "Pulled", "BackOff"]);
            window.click(("icon-sort", 0usize), cx);
            assert_eq!(names(window), ["BackOff", "Pulled", "Scheduled", "Started"]);
            window.click(("icon-sort", 0usize), cx);
            assert_eq!(names(window), NEWEST_FIRST);
            // A sentence is nothing to order a list by.
            assert!(window.try_find(("icon-sort", 4usize)).is_none());
        });
        // And the next read, which comes in another order.
        let mut again = four_events();
        again.reverse();
        show(cx, &opened, Ok(again.into()));
        see(cx, &opened, |window, _| {
            assert_eq!(names(window), NEWEST_FIRST)
        });
    }

    /// How wide the column under `heading` is drawn.
    fn wide(cx: &mut TestAppContext, opened: &Opened, heading: &str) -> gpui_kit::Pixels {
        see(cx, opened, |window, _| {
            let headings = window.find_all_by_role(Role::ColumnHeader);
            let heading = headings.iter().find(|one| one.label() == Some(heading));
            heading.expect("a column").bounds().size.width
        })
    }

    #[gpui_kit::test]
    fn an_events_message_takes_the_room_its_other_columns_leave(cx: &mut TestAppContext) {
        let opened = showing(cx, "events", Ok(four_events()));
        // The other columns leave it less than it asks for: it keeps that.
        let before = (wide(cx, &opened, "Reason"), wide(cx, &opened, "Message"));
        assert_eq!(before, (px(160.), px(280.)));
        cx.simulate_window_resize(opened.0.into(), size(px(1400.), px(700.)));
        let after = (wide(cx, &opened, "Reason"), wide(cx, &opened, "Message"));
        assert_eq!(after, (px(160.), px(560.)));
    }

    /// The pane leaves the nodes table less than its columns ask for. The
    /// name is what a reader knows a row by: the table scrolls sideways
    /// before the name is cut to nothing.
    #[gpui_kit::test]
    fn the_column_that_fills_is_never_narrower_than_its_kind_asks(cx: &mut TestAppContext) {
        let opened = showing(cx, "nodes", Ok(vec![node("node-a", "Ready", false)]));
        assert_eq!(wide(cx, &opened, "Name"), px(360.));
        pick(cx, &opened, "node-a");
        assert_eq!(wide(cx, &opened, "Name"), px(260.));
    }

    #[gpui_kit::test]
    fn a_list_that_was_cut_short_says_these_are_not_all_of_them(cx: &mut TestAppContext) {
        let opened = open(cx, "events");
        let cut = Listed {
            rows: four_events(),
            cut: true,
            ..Listed::default()
        };
        let said =
            |cx: &mut TestAppContext| see(cx, &opened, |window, _| label(window, "list-cut"));
        assert_eq!(said(cx), None);
        show(cx, &opened, Ok(cut));
        let more = "There are more events than these: a read stops at 2000";
        assert_eq!(said(cx).as_deref(), Some(more));
        assert_eq!(count(cx, &opened).as_deref(), Some("4 events"));
        see(cx, &opened, |window, _| {
            // Above the rows it is about, and not in the heading's row,
            // which has no room for a sentence in a narrow window.
            let line = window.find("list-cut");
            assert_eq!(line.role(), Some(Role::Status));
            assert!(line.bounds().top() >= window.find("filter").bounds().bottom());
            let rows = window.find_all_by_role(Role::Row);
            assert!(line.bounds().bottom() <= rows[0].bounds().top());
        });
        // What a filter finds, it finds among those that were read.
        filter(cx, &opened, "backoff");
        assert_eq!(count(cx, &opened).as_deref(), Some("1 of 4 events"));
        assert_eq!(said(cx).as_deref(), Some(more));
        // A read that got them all says no such thing.
        show(cx, &opened, Ok(four_events().into()));
        assert_eq!(said(cx), None);
    }

    #[gpui_kit::test]
    fn an_events_pane_is_headed_by_its_reason_and_gives_its_message_whole(cx: &mut TestAppContext) {
        let long = "Back-off restarting failed container ledger-worker in pod \
                    ledger-worker-7f8847c54d-qvqmz_payments(0a1b2c3d-4e5f-6789)";
        let mut events = four_events();
        events[2]["message"] = json!(long);
        let opened = showing(cx, "events", Ok(events));

        pick(cx, &opened, "BackOff");

        assert_eq!(
            about(cx, &opened).as_deref(),
            Some("BackOff, Event · payments")
        );
        assert_eq!(
            peek(cx, &opened),
            [
                "BackOff",
                "Event · payments",
                long,
                "Type",
                "Warning",
                "Object",
                "Pod/ledger-worker-7f88",
                "Count",
                "14",
                "Last seen",
                "20s",
                "Source",
                "kubelet",
                "First seen",
                "38m",
            ]
        );
        see(cx, &opened, |window, _| {
            let pane = window.find("peek").bounds();
            let said = texts(window);
            let in_pane = |text: &str| {
                let one = said
                    .iter()
                    .find(|one| one.text() == text && one.path().contains(&"peek".into()));
                one.expect("said in the pane").bounds()
            };
            // Whole, on as many lines as it takes, inside the pane.
            let (message, line) = (in_pane(long), in_pane("Type"));
            assert!(message.size.height > line.size.height * 1.5);
            assert!(message.left() > pane.left() && message.right() < pane.right());
            assert!(message.bottom() < line.top());
        });
        // Another kind has no sentence to give.
        let pods = showing(cx, "pods", Ok(two_pods()));
        pick(cx, &pods, "cart");
        assert_eq!(peek(cx, &pods)[..3], ["cart", "Pod · checkout", "Status"]);
    }

    #[gpui_kit::test]
    fn the_heading_stays_where_it_is_when_the_rows_arrive(cx: &mut TestAppContext) {
        let scope = |cx: &mut TestAppContext, opened: &Opened| {
            see(cx, opened, |window, _| window.find("namespaces").bounds())
        };
        let reading = open(cx, "deployments");
        let before = scope(cx, &reading);
        let listed = showing(
            cx,
            "deployments",
            Ok(vec![deployment("payments", "api", "2/2")]),
        );
        let after = scope(cx, &listed);
        // Nothing arrives beside it: the refresh is in the band below.
        assert_eq!(before, after);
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
                // The cluster's namespaces are asked for beside the rows.
                if kind.screen == "namespaces" {
                    return Ok(json!({ kind.answer: [] }));
                }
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

        load(cx, &opened);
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
