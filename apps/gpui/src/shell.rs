//! The window frame of the 1.5 design: title bar, cluster rail, navigation,
//! the page with its tab strip, and the status bar.
//!
//! Written down before the screen:
//!
//! - **Primary task.** See which clusters this machine knows, choose one, and
//!   reach any screen of it from the navigation.
//! - **What it knows.** The kubeconfigs and the settings shared with the
//!   Tauri app. The frame itself connects to no cluster, a screen does, so
//!   it draws no health or connection it has not measured.
//! - **States.** Reading the kubeconfigs; a read that failed, in the
//!   backend's words, with a way to try again; kubeconfigs that name no
//!   cluster, which is an absence and not a failure; clusters; and clusters
//!   from a read that could not open every kubeconfig, which says on every
//!   page that some may be missing, why, and offers to read again.
//! - **Keyboard path.** The rail's marks and the home button are kit buttons
//!   and the navigation is the kit's tree, so Tab reaches each and the tree
//!   takes the arrow keys.
//! - **A screen of more than one kind.** Jobs and CronJobs are one entry of
//!   the navigation. The page offers its kinds in a row over the list, kit
//!   tabs: one stop for Tab, the arrows go along them and Enter opens one.
//!   A press replaces the list, which is of one kind, with a list of the
//!   other on the namespaces chosen for the cluster. The row is the frame's
//!   so that it outlives that: the keyboard stays where it was, and a kind
//!   the cluster refuses leaves the other a press away. The frame keeps
//!   which kind a reader left such a screen on, while the app runs.
//! - **The overview.** The first entry of the navigation is not a list: the
//!   frame keeps one overview for the cluster being shown, as it keeps a
//!   list, and opens the list a count on it asks for. The count that was
//!   pressed goes with the overview, so the keyboard is put on the list.
//!
//! What is shown is keyed by a cluster's key, never its name or its place on
//! the rail: a name can change in the kubeconfig and several clusters will be
//! shown at once (#1172). Settings are saved by a cluster's id, which two
//! clusters can share (#623); the key is what tells every one apart.

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex, StyledExt as _};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, TitleBar};
use gpui_kit::prelude::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::{
    div, px, AnyElement, AnyView, App, Context, Entity, EventEmitter, ListState, Role,
    SharedString, Window,
};
use serde_json::{Map, Value};
use srelens_kube::contexts::ContextDto;
use std::collections::{HashMap, HashSet};

use crate::access::{Access, Subject};
use crate::backend::{Backend, Clusters};
use crate::components::{
    nav_heading, nav_row, Chosen, ClusterMark, ErrorNotice, Facts, GoTo, NavList, NavTitle,
    ReadFailure, StateLine, Went,
};
use crate::kinds::{self, Kind};
use crate::logs::{Logs, Target};
use crate::manifest::{Back, Manifest, Of};
use crate::nav::{self, Screen};
use crate::overview::{Open, Overview};
use crate::resources::ResourceList;
use crate::settings::{self, Mark, Mode};
use crate::theme;

/// How far a read of the kubeconfigs has got.
enum Read {
    Reading,
    /// In the backend's words.
    Failed(String),
    /// In the order of the rail.
    Done(Vec<ContextDto>),
}

/// What the Logs screen is for: a cluster, by what it is asked by, and the
/// pod chosen on it, if one was.
type Reading = (String, Option<Target>);

pub struct Shell {
    /// The settings shared with the Tauri app; empty when they could not be read.
    settings: Map<String, Value>,
    /// Why they could not be read, when they could not.
    settings_problem: Option<String>,
    read: Read,
    /// Why some kubeconfigs could not be read, when the rest could: the
    /// clusters on the rail are then not known to be all there are.
    unread: Option<String>,
    /// The key of the cluster being shown: what the backend's list tells
    /// its clusters apart by. Two can share an id (#623).
    current: Option<String>,
    /// The screen in the page; none is home.
    screen: Option<&'static Screen>,
    /// The list of a kind while it is the page, with what it was opened
    /// for. Another kind, or another cluster, gets a list of its own, so an
    /// answer that arrives late has nowhere to show but the list that asked.
    list: Option<(Listed, Entity<ResourceList>)>,
    /// The namespaces the reader chose, by what their cluster is asked by.
    /// A cluster's lists all open on its own, whatever the kind. For the
    /// session: this app saves nothing.
    scopes: HashMap<String, Vec<String>>,
    /// The kind the reader switched to on a screen that stands for more
    /// than one. It counts while that screen is the page, and again when
    /// the reader comes back to it.
    part: Option<&'static Kind>,
    /// The overview of the cluster being shown, with what it is asked by,
    /// while the overview is the screen.
    overview: Option<(String, Entity<Overview>)>,
    /// The pod whose log a reader last asked for, for each cluster by what
    /// it is asked by. It outlives a look at another screen or cluster.
    reading: HashMap<String, Target>,
    /// The Logs screen while it is the page, with the cluster it is for and
    /// the pod it reads, if one was chosen there.
    logs: Option<(Reading, Entity<Logs>)>,
    /// What a reader asked for from a pane, shown in place of the list it
    /// was asked from until they go back or turn elsewhere: a manifest, or
    /// what a subject is granted.
    over: Option<AnyView>,
    /// "Filter kinds" over the navigation, made when the window first
    /// draws, as the title bar's search is.
    nav_filter: Option<Entity<InputState>>,
    /// The title bar's search, made when the window first draws: it needs
    /// the window. It is offered the screens, then the clusters read.
    go_to: Option<Entity<GoTo>>,
    /// The other tabs, each as it was left, with an empty place where the
    /// one shown belongs: its state is the fields above while it is shown.
    tabs: Vec<Page>,
    /// Which of the tabs is shown.
    at: usize,
    /// The next list opened takes the keyboard: it was asked for from a
    /// control that is gone by the time it is drawn.
    land: bool,
    /// The groups of the navigation that show their heading alone, by label.
    closed: HashSet<&'static str>,
    /// Where the navigation is scrolled to.
    nav_scroll: ListState,
}

/// What one tab holds: the cluster it is of, the screen, and whatever that
/// screen had read. Set aside whole, a tab comes back as it was left and
/// nothing is read from the cluster again.
#[derive(Default)]
struct Page {
    current: Option<String>,
    screen: Option<&'static Screen>,
    list: Option<(Listed, Entity<ResourceList>)>,
    part: Option<&'static Kind>,
    overview: Option<(String, Entity<Overview>)>,
    logs: Option<(Reading, Entity<Logs>)>,
    over: Option<AnyView>,
}

/// What a list on the page was opened for: the capability its kind is
/// read by, which no two kinds share, what its cluster is asked by, and the
/// cluster's name.
type Listed = (&'static str, String, String);

impl Shell {
    /// The frame, saying the kubeconfigs are being read. Reading them is
    /// [`Shell::load`], so a test can show a state without a backend.
    pub fn new(settings: Result<Map<String, Value>, String>, _cx: &mut Context<Self>) -> Self {
        let (settings, settings_problem) = match settings {
            Ok(values) => (values, None),
            Err(reason) => (Map::new(), Some(reason)),
        };
        Self {
            settings,
            settings_problem,
            read: Read::Reading,
            unread: None,
            current: None,
            screen: None,
            list: None,
            scopes: HashMap::new(),
            part: None,
            overview: None,
            reading: HashMap::new(),
            logs: None,
            over: None,
            nav_filter: None,
            go_to: None,
            tabs: vec![Page::default()],
            at: 0,
            land: false,
            closed: nav::GROUPS
                .iter()
                .filter(|group| !group.open)
                .map(|group| group.label)
                .collect(),
            nav_scroll: NavList::scroll(),
        }
    }

    /// Open a group of the navigation that is closed, close one that is open.
    fn toggle(&mut self, group: &'static str, cx: &mut Context<Self>) {
        if !self.closed.remove(group) {
            self.closed.insert(group);
        }
        cx.notify();
    }

    /// Ask the backend for the clusters and show them when they arrive.
    ///
    /// Settings that could not be read are read again first. They name
    /// kubeconfig files of their own, so a read of the clusters without them
    /// would leave those clusters out until the app was started again.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.read = Read::Reading;
        self.unread = None;
        cx.notify();
        let unread = self.settings_problem.is_some();
        let again = unread.then(|| cx.global::<Backend>().settings());
        cx.spawn(async move |this, cx| {
            if let Some(again) = again {
                let read = again.await;
                this.update(cx, |this, cx| this.settings_read(read, cx))
                    .ok();
            }
            let Ok(clusters) = this.update(cx, |this, cx| {
                let added = settings::kubeconfig_files(&this.settings);
                cx.global::<Backend>().clusters(added)
            }) else {
                // The window closed while the settings were read.
                return;
            };
            let result = clusters.await;
            // The window may have closed while the kubeconfigs were read.
            this.update(cx, |this, cx| this.loaded(result, cx)).ok();
        })
        .detach();
    }

    /// Take what another read of the settings came back with: the settings
    /// and the ground they name, or why they are still unread.
    pub fn settings_read(
        &mut self,
        result: Result<Map<String, Value>, String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(values) => {
                theme::follow(&values, cx);
                if let Some(seconds) = settings::request_timeout_secs(&values) {
                    srelens_kube::connect::set_request_timeout_secs(seconds);
                }
                self.settings = values;
                self.settings_problem = None;
            }
            Err(reason) => self.settings_problem = Some(reason),
        }
        cx.notify();
    }

    /// Show what a read of the kubeconfigs came back with.
    pub fn loaded(&mut self, result: Result<Clusters, String>, cx: &mut Context<Self>) {
        self.read = match result {
            Ok(Clusters { listed, unread }) => {
                self.unread = unread;
                let clusters = settings::in_saved_order(&self.settings, listed);
                // Stay on the cluster being shown if it is still there, else
                // the kubeconfig's current one, else the first on the rail.
                let shown = clusters
                    .iter()
                    .find(|c| Some(&c.key) == self.current.as_ref());
                let opens_on = shown
                    .or_else(|| clusters.iter().find(|c| c.is_current))
                    .or(clusters.first());
                self.current = opens_on.map(|c| c.key.clone());
                Read::Done(clusters)
            }
            Err(reason) => Read::Failed(reason),
        };
        cx.notify();
    }

    fn choose(&mut self, cluster: String, cx: &mut Context<Self>) {
        self.current = Some(cluster);
        cx.notify();
    }

    /// Show what `subject` is granted in place of the subjects, with the
    /// others to go on to from there.
    fn ask_about(&mut self, subject: &Subject, window: &mut Window, cx: &mut Context<Self>) {
        let others = self
            .list
            .as_ref()
            .map(|(_, list)| list.read(cx).subjects(cx));
        let access = cx.new(|cx| {
            let mut access = Access::new(subject.clone(), window, cx);
            access.among(others.unwrap_or_default(), window, cx);
            access.load(cx);
            // What was pressed goes with what it was on.
            access.focus(window, cx);
            access
        });
        cx.subscribe_in(&access, window, |this, _, other: &Subject, window, cx| {
            this.ask_about(other, window, cx)
        })
        .detach();
        self.cover(access, window, cx);
    }

    /// Show `view` in place of the list until the reader goes back.
    fn cover<V>(&mut self, view: Entity<V>, window: &mut Window, cx: &mut Context<Self>)
    where
        V: Render + EventEmitter<Back>,
    {
        cx.subscribe_in(&view, window, |this, _, _: &Back, window, cx| {
            this.over = None;
            // The button pressed goes with what it was on.
            if let Some((_, list)) = &this.list {
                list.update(cx, |list, cx| list.focus(window, cx));
            }
            cx.notify();
        })
        .detach();
        self.over = Some(view.into());
        cx.notify();
    }

    /// Set the tab shown aside and give back what it held.
    fn leave(&mut self) -> Page {
        Page {
            current: self.current.clone(),
            screen: self.screen.take(),
            list: self.list.take(),
            part: self.part.take(),
            overview: self.overview.take(),
            logs: self.logs.take(),
            over: self.over.take(),
        }
    }

    /// Show the tab at `to`, as it was left.
    fn turn(&mut self, to: usize, cx: &mut Context<Self>) {
        if to == self.at || to >= self.tabs.len() {
            return;
        }
        self.tabs[self.at] = self.leave();
        let page = std::mem::take(&mut self.tabs[to]);
        self.at = to;
        self.current = page.current;
        self.screen = page.screen;
        self.list = page.list;
        self.part = page.part;
        self.overview = page.overview;
        self.logs = page.logs;
        self.over = page.over;
        cx.notify();
    }

    /// A new tab after the others, on the cluster being shown, and shown.
    fn new_tab(&mut self, cx: &mut Context<Self>) {
        let current = self.current.clone();
        self.tabs.push(Page {
            current,
            ..Page::default()
        });
        self.turn(self.tabs.len() - 1, cx);
    }

    /// Close the tab at `ix`. The last one stays: the window has a page.
    fn close_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 || ix >= self.tabs.len() {
            return;
        }
        if ix == self.at {
            // The one beside it is shown: the next, or the one before the last.
            self.turn(
                if ix + 1 < self.tabs.len() {
                    ix + 1
                } else {
                    ix - 1
                },
                cx,
            );
        }
        self.tabs.remove(ix);
        if self.at > ix {
            self.at -= 1;
        }
        cx.notify();
    }

    /// The navigation's filter field.
    fn keep_nav_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_filter.is_none() {
            let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter kinds"));
            cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
            self.nav_filter = Some(filter);
        }
    }

    /// A cluster as the title bar's search offers it, apart from a screen
    /// of the same name.
    fn cluster_named(name: &str) -> String {
        format!("Cluster {name}")
    }

    /// The title bar's search, offering what there is to go to now.
    fn keep_go_to(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<GoTo> {
        let go_to = match &self.go_to {
            Some(go_to) => go_to.clone(),
            None => {
                let go_to = cx.new(|cx| GoTo::new(window, cx));
                cx.subscribe(&go_to, |this, _, to: &Went, cx| this.go(&to.0, cx))
                    .detach();
                self.go_to = Some(go_to.clone());
                go_to
            }
        };
        let screens = nav::GROUPS.iter().flat_map(|group| group.screens);
        let screens = screens.map(|screen| screen.label.to_string());
        let clusters = self.clusters().iter();
        let clusters = clusters.map(|cluster| Self::cluster_named(&self.mark(cluster, cx).name));
        let names: Vec<String> = screens.chain(clusters).collect();
        go_to.update(cx, |go_to, cx| go_to.offer(names, window, cx));
        go_to
    }

    /// Go to what the title bar's search said: a screen, or a cluster.
    fn go(&mut self, to: &str, cx: &mut Context<Self>) {
        let mut screens = nav::GROUPS.iter().flat_map(|group| group.screens);
        if let Some(screen) = screens.find(|screen| screen.label == to) {
            self.land = true;
            return self.open(Some(screen), cx);
        }
        let clusters = self.clusters().iter();
        let mut named = clusters.filter(|c| Self::cluster_named(&self.mark(c, cx).name) == to);
        if let Some(key) = named.next().map(|cluster| cluster.key.clone()) {
            self.choose(key, cx);
        }
    }

    fn open(&mut self, screen: Option<&'static Screen>, cx: &mut Context<Self>) {
        self.screen = screen;
        // Asked for from the navigation, a screen is its list, not a
        // manifest left open on it.
        self.over = None;
        cx.notify();
    }

    fn clusters(&self) -> &[ContextDto] {
        match &self.read {
            Read::Done(clusters) => clusters,
            _ => &[],
        }
    }

    /// Open, keep or close the list of the page, so that it is the page
    /// exactly while a kind is chosen for a cluster, and reads that cluster.
    fn keep_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = match (self.screen, self.current()) {
            (Some(screen), Some(cluster)) => {
                // By its pinned ID: the name can mean another cluster once
                // the kubeconfig files change, and the backend refuses a
                // pinned ID whose cluster is gone. One that has none (a path
                // that could not be made absolute) is asked by name.
                let asks = cluster.pinned_id.as_ref().unwrap_or(&cluster.name);
                // The screen's kind: the one the reader switched to there,
                // or its first.
                let switched = self.part.filter(|kind| kind.screen == screen.id);
                let kind = switched.or_else(|| kinds::of(screen.id));
                kind.map(|kind| (kind, asks.clone(), cluster.name.clone()))
            }
            _ => None,
        };

        self.keep_overview(cx);
        self.keep_logs(window, cx);
        let list = wanted.map(|(kind, asks, name)| ((kind.capability, asks, name), kind));
        if self.list.as_ref().map(|(of, _)| of) != list.as_ref().map(|(of, _)| of) {
            // A manifest, or a subject's answer, is of the list it was
            // asked from: under another cluster's mark it would be read as
            // that cluster's.
            self.over = None;
            // What a credential that may not list namespaces is shown.
            let declared = self.current().map(|cluster| cluster.namespace.clone());
            let declared = declared.unwrap_or_default();
            self.list = list.map(|(of, kind)| {
                let (_, asks, name) = of.clone();
                let chosen = self.scopes.get(&asks).cloned().unwrap_or_default();
                let list = cx.new(|cx| {
                    let mut list = ResourceList::new(kind, name, asks.clone(), &chosen, window, cx)
                        .declaring(&declared);
                    list.load(window, cx);
                    list
                });
                if std::mem::take(&mut self.land) {
                    list.update(cx, |list, cx| list.focus(window, cx));
                }
                cx.subscribe(&list, move |this, _, chosen: &Chosen, _| {
                    this.scopes.insert(asks.clone(), chosen.0.clone());
                })
                .detach();
                // YAML, pressed in the pane.
                cx.subscribe_in(&list, window, |this, _, of: &Of, window, cx| {
                    let manifest = cx.new(|cx| {
                        let mut manifest = Manifest::new(of.clone(), cx);
                        manifest.load(cx);
                        // The button pressed goes with the list.
                        manifest.focus(window, cx);
                        manifest
                    });
                    this.cover(manifest, window, cx);
                })
                .detach();
                // Permissions, pressed in the pane about a subject.
                cx.subscribe_in(&list, window, |this, _, subject: &Subject, window, cx| {
                    this.ask_about(subject, window, cx)
                })
                .detach();
                // Logs, pressed in the pane about a pod.
                cx.subscribe(&list, |this, _, target: &Target, cx| {
                    this.reading.insert(target.asks.clone(), target.clone());
                    // The button pressed goes with the list.
                    this.land = true;
                    let mut screens = nav::GROUPS.iter().flat_map(|group| group.screens);
                    let logs = screens.find(|screen| screen.id == "logs");
                    // In a tab of its own: the pods stay open beside it.
                    this.new_tab(cx);
                    this.open(logs, cx);
                })
                .detach();
                (of, list)
            });
        }
    }

    /// Open, keep or close the Logs screen, so that there is one exactly
    /// while it is the page, reading the pod chosen on the cluster shown.
    fn keep_logs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = match (self.screen, self.current()) {
            (Some(screen), Some(cluster)) if screen.id == "logs" => {
                let asks = cluster.pinned_id.as_ref().unwrap_or(&cluster.name);
                Some((asks.clone(), self.reading.get(asks).cloned()))
            }
            _ => None,
        };
        if self.logs.as_ref().map(|(of, _)| of) == wanted.as_ref() {
            return;
        }
        self.logs = wanted.map(|of| {
            let logs = cx.new(|cx| {
                let mut logs = Logs::new(of.1.clone(), cx);
                logs.load(cx);
                logs
            });
            if std::mem::take(&mut self.land) {
                logs.update(cx, |logs, cx| logs.focus(window, cx));
            }
            (of, logs)
        });
    }

    /// Open, keep or close the overview, so that there is one exactly while
    /// the overview is the screen, and it is of the cluster being shown.
    fn keep_overview(&mut self, cx: &mut Context<Self>) {
        let wanted = match (self.screen, self.current()) {
            (Some(screen), Some(cluster)) if screen.id == "overview" => {
                let asks = cluster.pinned_id.as_ref().unwrap_or(&cluster.name);
                Some((asks.clone(), cluster.name.clone()))
            }
            _ => None,
        };
        if self.overview.as_ref().map(|(asks, _)| asks) == wanted.as_ref().map(|(asks, _)| asks) {
            return;
        }
        self.overview = wanted.map(|(asks, name)| {
            let overview = cx.new(|cx| {
                let mut overview = Overview::new(name, asks.clone());
                overview.load(cx);
                overview
            });
            cx.subscribe(&overview, |this, _, open: &Open, cx| {
                let screens = nav::GROUPS.iter().flat_map(|group| group.screens);
                let screen = screens.into_iter().find(|screen| screen.id == open.0);
                this.land = screen.is_some();
                this.open(screen.or(this.screen), cx);
            })
            .detach();
            (asks, overview)
        });
    }

    fn current(&self) -> Option<&ContextDto> {
        self.clusters()
            .iter()
            .find(|c| Some(&c.key) == self.current.as_ref())
    }

    fn mark(&self, cluster: &ContextDto, cx: &App) -> Mark {
        // A colour saved by name is a different shade on each ground.
        let ground = match cx.theme().is_dark() {
            true => Mode::Dark,
            false => Mode::Light,
        };
        settings::mark(&self.settings, cluster, ground, self.unread.is_none())
    }

    fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let marks = self.clusters().iter().enumerate().map(|(ix, cluster)| {
            let mark = self.mark(cluster, cx);
            let is_current = Some(&cluster.key) == self.current.as_ref();
            let id = cluster.key.clone();
            Button::new(SharedString::from(format!("rail-{ix}")))
                .ghost()
                .compact()
                .accessibility_label(mark.name.clone())
                .tooltip(mark.name)
                .aria_selected(is_current)
                .size(px(40.))
                .flex_none()
                .p_0()
                .rounded(px(12.))
                // The ring on the mark is the design's sign of the cluster
                // being shown; the navigation and the status bar name it in
                // words. It is the mark's and not the button's own border,
                // which the kit repaints while the pointer is over it.
                .child(ClusterMark::new(mark.short, mark.color).chosen(is_current))
                .on_click(cx.listener(move |this, _, _, cx| this.choose(id.clone(), cx)))
        });
        v_flex()
            .id("rail")
            .test_support()
            .w(px(48.))
            .flex_none()
            .h_full()
            .items_center()
            .gap_1p5()
            .pt_1()
            .pb_2p5()
            // The marks scroll in a region of their own, so a machine with
            // more clusters than the window is tall still reaches each of
            // them, and home below them stays where it is.
            .child(
                div()
                    .id("rail-marks")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        v_flex()
                            .size_full()
                            .items_center()
                            .gap_1p5()
                            .children(marks)
                            // The kit's scroll area, not the plain one: it
                            // follows the keyboard to a mark below the fold.
                            .overflow_y_scrollbar(),
                    ),
            )
            .child(
                Button::new("home")
                    .ghost()
                    .icon(IconName::House)
                    .accessibility_label("Home")
                    .tooltip("Home")
                    .on_click(cx.listener(|this, _, _, cx| this.open(None, cx))),
            )
    }

    fn render_nav(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.current().map(|cluster| {
            NavTitle::new(
                "cluster-name",
                self.mark(cluster, cx).name,
                cluster.server.clone(),
            )
        });
        // A cluster's screens are offered once there is a cluster to show.
        let shown = title.is_some();
        let typed = self
            .nav_filter
            .as_ref()
            .map(|filter| filter.read(cx).value());
        let typed = typed
            .map(|typed| typed.trim().to_string())
            .unwrap_or_default();
        let wanted = typed.to_lowercase();
        let named = |screen: &&Screen| screen.label.to_lowercase().contains(&wanted);
        let mut rows = Vec::new();
        for group in nav::GROUPS.iter().filter(|_| shown) {
            let matching = group.screens.iter().filter(named).count();
            // Filtered, a group is the screens it has of that name, shown
            // whether it was open or not, and no group at all without one.
            if matching == 0 {
                continue;
            }
            let open = !wanted.is_empty() || !self.closed.contains(group.label);
            rows.push(
                nav_heading(group.label, group.icon, open, matching)
                    .id(SharedString::from(format!("nav-group-{}", group.label)))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(group.label, cx))),
            );
            // A closed group keeps its screens to itself, the one in the
            // page included: its tab still names it.
            let screens = group.screens.iter().filter(named);
            rows.extend(screens.filter(|_| open).map(|screen| {
                nav_row(screen.label)
                    .id(SharedString::from(format!("nav-{}", screen.id)))
                    .active(self.screen == Some(screen))
                    .on_click(cx.listener(move |this, _, _, cx| this.open(Some(screen), cx)))
            }));
        }
        v_flex()
            .id("nav")
            .test_support()
            .w(px(236.))
            .flex_none()
            .h_full()
            .children(title.map(|title| div().flex_none().px_2().pt_0p5().pb_2().child(title)))
            .children(self.nav_filter.as_ref().filter(|_| shown).map(|filter| {
                div().flex_none().pl_2().pr_2().pb_1().child(
                    Input::new(filter)
                        .id("nav-filter")
                        .aria_label("Filter kinds")
                        .small()
                        .prefix(Icon::new(IconName::Search))
                        .cleanable(true),
                )
            }))
            .children((shown && rows.is_empty()).then(|| {
                div().px_4().py_2().child(StateLine::new(
                    "nav-none",
                    format!("No screen is named \"{typed}\"."),
                ))
            }))
            // The rows scroll under the title when a window is too short
            // for them.
            .child(div().flex_1().min_h_0().pr_2().pb_2p5().child(NavList::new(
                "screens",
                &self.nav_scroll,
                rows,
            )))
    }

    /// What the page is about, said once for the eye and for a screen reader.
    fn state(text: impl Into<SharedString>) -> StateLine {
        StateLine::new("page-state", text)
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = v_flex().flex_1().min_h_0().p_5().gap_3();
        let heading = |text: SharedString| Label::new(text).text_xl().font_semibold();
        match (&self.read, self.current(), self.screen) {
            (Read::Reading, ..) => body.child(Self::state("Reading the kubeconfigs")),
            (Read::Failed(reason), ..) => {
                body.child(heading("Clusters".into()))
                    .child(ReadFailure::new(
                        "The kubeconfigs could not be read.",
                        reason.clone(),
                        cx.listener(|this, _, _, cx| this.load(cx)),
                    ))
            }
            // With a kubeconfig unread, no cluster here is not yet none.
            (Read::Done(_), None, _) => {
                body.child(heading("Clusters".into()))
                    .child(Self::state(match self.unread {
                        Some(_) => "The kubeconfigs that could be read name no clusters.",
                        None => "The kubeconfigs on this machine name no clusters.",
                    }))
            }
            // A screen is the page's region and sets its own text in. A
            // manifest is shown in place of the list it was asked from,
            // which is kept as it was left.
            (Read::Done(_), Some(_), Some(_)) if self.over.is_some() => {
                v_flex().flex_1().min_h_0().children(self.over.clone())
            }
            (Read::Done(_), Some(_), Some(_)) if self.list.is_some() => v_flex()
                .flex_1()
                .min_h_0()
                .children(self.list.as_ref().map(|(_, list)| list.clone())),
            (Read::Done(_), Some(_), Some(_)) if self.overview.is_some() => v_flex()
                .flex_1()
                .min_h_0()
                .children(self.overview.as_ref().map(|(_, overview)| overview.clone())),
            (Read::Done(_), Some(_), Some(_)) if self.logs.is_some() => v_flex()
                .flex_1()
                .min_h_0()
                .children(self.logs.as_ref().map(|(_, logs)| logs.clone())),
            (Read::Done(_), Some(_), Some(screen)) => body
                .child(heading(screen.label.into()))
                .child(Self::state(format!(
                    "{} is not in this build yet.",
                    screen.label
                )))
                .child(
                    Label::new("The screens are moving to this app one at a time.")
                        .text_color(cx.theme().muted_foreground),
                ),
            (Read::Done(_), Some(cluster), None) => {
                let namespace = match cluster.namespace.as_str() {
                    "" => "None set in the kubeconfig",
                    namespace => namespace,
                };
                let facts = Facts::new("facts")
                    .fact("Context", cluster.name.clone())
                    .fact("Server", cluster.server.clone())
                    .fact("Namespace", namespace.to_string())
                    .fact("Kubeconfig", cluster.source_file.clone())
                    .fact("Authentication", cluster.auth_kind.clone());
                body.child(heading(self.mark(cluster, cx).name.into()))
                    .child(Self::state("Read from the kubeconfig."))
                    .child(div().pt_2().child(facts))
            }
        }
        .into_any_element()
    }

    /// Said above every page while a kubeconfig is unread: the rail is then
    /// not known to hold every cluster.
    fn render_unread(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let reason = self.unread.clone()?;
        let again = Button::new("partial-read-retry")
            .outline()
            .label("Try again")
            .on_click(cx.listener(|this, _, _, cx| this.load(cx)));
        Some(
            v_flex()
                .flex_none()
                .px_5()
                .pt_4()
                .gap_2()
                .child(StateLine::new(
                    "partial-read",
                    "Some kubeconfigs could not be read, so clusters may be missing.",
                ))
                .child(ErrorNotice::new("partial-read-error", reason))
                .child(h_flex().child(again)),
        )
    }

    /// The kinds the screen stands for, when it stands for more than one,
    /// in a row over the list. Here and not in the list, which is replaced
    /// by the press: the keyboard stays on a switch that stays, and a kind
    /// that cannot be read does not keep a reader from the other.
    fn render_switch(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (_, list) = self.list.as_ref()?;
        let shown = list.read(cx).kind();
        let beside: Vec<&'static Kind> = kinds::on(shown.screen).collect();
        if beside.len() < 2 {
            return None;
        }
        let at = beside.iter().position(|kind| std::ptr::eq(*kind, shown))?;
        let bar = TabBar::new("kind")
            .segmented()
            .children(beside.iter().map(|kind| kind.title))
            .selected_index(at)
            .on_click(cx.listener(move |this, to: &usize, _, cx| {
                this.part = Some(beside[*to]);
                cx.notify();
            }));
        let row = h_flex().id("kinds").test_support().flex_none();
        Some(row.px_5().pt_4().child(bar))
    }

    fn render_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = |screen: Option<&'static Screen>| screen.map_or("Home", |screen| screen.label);
        let several = self.tabs.len() > 1;
        // ponytail: a tab says its screen and not its cluster or pod. Add
        // them once two tabs of one name are common.
        let tabs = (0..self.tabs.len()).map(|ix| {
            let shown = match ix == self.at {
                true => self.screen,
                false => self.tabs[ix].screen,
            };
            let tab = Tab::new().label(title(shown));
            match several {
                false => tab,
                true => tab.suffix(
                    Button::new(SharedString::from(format!("close-tab-{ix}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(format!("Close {}", title(shown)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_tab(ix, cx);
                        })),
                ),
            }
        });
        let strip = TabBar::new("tab-strip")
            // ponytail: the kit's pills are 24 or 32 tall and the design's
            // 28. A tab of our own once the 4px is worth one.
            .pill()
            .small()
            .selected_index(self.at)
            .children(tabs)
            .on_click(cx.listener(|this, to: &usize, _, cx| this.turn(*to, cx)))
            .suffix(
                Button::new("new-tab")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .tooltip("New tab")
                    .on_click(cx.listener(|this, _, _, cx| this.new_tab(cx))),
            );
        v_flex()
            .id("page")
            .test_support()
            .flex_1()
            .min_w_0()
            .h_full()
            .mr_1p5()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .rounded(px(10.))
            .overflow_hidden()
            // The design's strip: pills set in from its edges, over a line.
            .child(
                h_flex()
                    .id("tabs")
                    .test_support()
                    .flex_none()
                    .h(px(38.))
                    .px_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().flex_1().min_w_0().child(strip)),
            )
            .children(self.render_unread(cx))
            .children(self.render_switch(cx))
            .child(self.render_body(cx))
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let quiet = |text: SharedString| Label::new(text).text_xs().text_color(muted);
        let mut bar = StatusBar::new().h(px(28.));
        if let Some(cluster) = self.current() {
            // The cluster's name and no word about a connection: nothing
            // holds one open yet, so there is none to report.
            bar = bar.left(Label::new(self.mark(cluster, cx).name).text_xs());
            // The namespaces a reader chose for it, which its lists are of.
            // Kept by what the cluster is asked by.
            let asks = cluster.pinned_id.as_ref().unwrap_or(&cluster.name);
            let chosen = self.scopes.get(asks).map(Vec::as_slice);
            // Said only of a choice: with none, a list is of every
            // namespace or of the one the kubeconfig declares, and which
            // is the list's to say.
            let named = chosen.unwrap_or_default();
            if let Some(few) = named.chunks(3).next() {
                let more = match named.len() - few.len() {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };
                let of = format!("Namespaces: {}{more}", few.join(", "));
                bar = bar.left(quiet(of.into()));
            }
        }
        if let Some(reason) = &self.settings_problem {
            let text = SharedString::from(format!(
                "Saved settings could not be read, so defaults are shown: {reason}"
            ));
            bar = bar
                .right(
                    div()
                        .id("settings-problem")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .child(Label::new(text).text_xs().text_color(cx.theme().warning)),
                )
                // Reading again reads the settings first, then the clusters
                // with the kubeconfig files the settings name. One read at a
                // time: of two side by side, the older can finish last and
                // put back the clusters it knew of.
                .right(
                    Button::new("settings-retry")
                        .xsmall()
                        .outline()
                        .label("Try again")
                        .disabled(matches!(self.read, Read::Reading))
                        .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
                );
        }
        if let Read::Done(clusters) = &self.read {
            let count = match clusters.len() {
                1 => "1 cluster in the kubeconfigs".to_string(),
                n => format!("{n} clusters in the kubeconfigs"),
            };
            bar = bar.right(quiet(count.into()));
        }
        div().id("status").test_support().flex_none().child(bar)
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Here and not where a cluster or a screen is chosen: a table needs
        // the window, and this is the one place every such change passes.
        self.keep_page(window, cx);
        let go_to = self.keep_go_to(window, cx);
        self.keep_nav_filter(window, cx);
        v_flex()
            .size_full()
            .bg(cx.theme().title_bar)
            .text_color(cx.theme().foreground)
            .child(
                TitleBar::new()
                    .child(
                        div()
                            .id("app-name")
                            .test_support()
                            .child(Label::new("srelens").text_sm().font_semibold()),
                    )
                    // In the middle of the bar, as the design draws it.
                    .child(div().flex_1())
                    .child(div().w(px(460.)).flex_shrink(1.).child(go_to))
                    .child(div().flex_1())
                    // What is wrong with the cluster shown, from any screen.
                    .children(self.current().is_some().then(|| {
                        Button::new("title-problems")
                            .ghost()
                            .small()
                            .icon(IconName::TriangleAlert)
                            .tooltip("Problems")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut screens = nav::GROUPS.iter().flat_map(|g| g.screens);
                                this.land = true;
                                this.open(screens.find(|screen| screen.id == "problems"), cx);
                            }))
                    }))
                    .child(div().w_2()),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.render_rail(cx))
                    .child(self.render_nav(cx))
                    .child(self.render_page(cx)),
            )
            .child(self.render_status(cx))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::Duration;

    use gpui_kit::base::test_support::texts;
    use gpui_kit::base::Root;
    use gpui_kit::test::{ElementSnapshot, TestEventExt, TestQueryExt, TestWindowExt};
    use gpui_kit::{
        point, px, size, App, AppContext, Bounds, Entity, KeyUpEvent, Keystroke, MouseButton,
        Pixels, PlatformInput, Role, ScrollDelta, TestAppContext, Window, WindowHandle,
    };
    use serde_json::{json, Map, Value};
    use srelens_kube::contexts::ContextDto;

    use super::Shell;
    use crate::backend::Clusters;
    use crate::fixtures::{
        a_cluster, backend_answering, backend_listing_kinds, backend_listing_pods, backend_over,
        backend_with_settings, cluster, event, pod, pods, TWO_CLUSTERS,
    };
    use crate::kinds::Kind;
    use crate::settings::Mode;
    use crate::theme;
    use gpui_kit::component::Theme;

    type Opened = (WindowHandle<Root>, Entity<Shell>);

    /// The frame in a headless window of the design's size, with these
    /// settings and no clusters read yet.
    fn open(cx: &mut TestAppContext, settings: Result<Map<String, Value>, String>) -> Opened {
        cx.update(gpui_kit::init);
        let mut shell = None;
        let window = cx.open_window(size(px(1440.), px(900.)), |window, cx| {
            let view = cx.new(|cx| Shell::new(settings, cx));
            shell = Some(view.clone());
            Root::new(view, window, cx)
        });
        (window, shell.unwrap())
    }

    /// `alpha` and `beta` from one kubeconfig, `beta` its current context.
    fn two() -> Vec<ContextDto> {
        let mut beta = cluster("/k/config", "beta");
        beta.is_current = true;
        beta.namespace = "payments".into();
        vec![cluster("/k/config", "alpha"), beta]
    }

    fn opened_with(
        cx: &mut TestAppContext,
        settings: Map<String, Value>,
        result: Result<Vec<ContextDto>, String>,
    ) -> Opened {
        let (window, shell) = open(cx, Ok(settings));
        let result = result.map(Clusters::from);
        cx.update(|cx| shell.update(cx, |shell, cx| shell.loaded(result, cx)));
        (window, shell)
    }

    /// The frame after a read that came back with `listed` and could not
    /// open one kubeconfig.
    fn opened_partly(
        cx: &mut TestAppContext,
        settings: Map<String, Value>,
        listed: Vec<ContextDto>,
    ) -> Opened {
        let why = "/k/broken.yaml: did not find expected node content";
        opened_unread(cx, settings, listed, why)
    }

    /// The frame after a read that says why some kubeconfigs went unread.
    fn opened_unread(
        cx: &mut TestAppContext,
        settings: Map<String, Value>,
        listed: Vec<ContextDto>,
        why: &str,
    ) -> Opened {
        let (window, shell) = open(cx, Ok(settings));
        let read = Clusters {
            listed,
            unread: Some(why.into()),
        };
        cx.update(|cx| shell.update(cx, |shell, cx| shell.loaded(Ok(read), cx)));
        (window, shell)
    }

    /// Look at the window's next frame.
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

    /// The text drawn inside the element called `scope`, in the order it was painted.
    fn drawn(window: &Window, scope: &'static str) -> Vec<String> {
        texts(window)
            .iter()
            .filter(|text| text.visible() && text.path().contains(&scope.into()))
            .map(|text| text.text().to_string())
            .collect()
    }

    fn labels(elements: Vec<ElementSnapshot>) -> Vec<String> {
        elements
            .iter()
            .map(|element| element.label().unwrap_or_default().to_string())
            .collect()
    }

    /// The titles on the tab strip. The kit's tabs and tree paint their own
    /// text, so they are read the way a screen reader reads them.
    fn tabs(window: &mut Window) -> Vec<String> {
        labels(window.within("tab-strip").find_all_by_role(Role::Tab))
    }

    fn screen(window: &mut Window, label: &str) -> ElementSnapshot {
        window.within("nav").find_by_label(label)
    }

    /// Press the row of the navigation a screen reader calls `label`.
    fn open_screen(window: &mut Window, label: &str, cx: &mut App) {
        let at = screen(window, label).bounds().center();
        window.pointer_down(at, MouseButton::Left, cx);
        window.pointer_up(at, MouseButton::Left, cx);
    }

    /// A group's heading says whether it is open, which no screen's row does.
    fn is_heading(label: &str) -> bool {
        label.ends_with(", open") || label.ends_with(", closed")
    }

    fn rows(window: &mut Window) -> Vec<String> {
        labels(window.within("nav").find_all_by_role(Role::TreeItem))
    }

    /// The screens the navigation offers.
    fn screens(window: &mut Window) -> Vec<String> {
        let mut rows = rows(window);
        rows.retain(|label| !is_heading(label));
        rows
    }

    /// The groups of the navigation, as a screen reader hears their headings.
    fn headings(window: &mut Window) -> Vec<String> {
        let mut rows = rows(window);
        rows.retain(|label| is_heading(label));
        rows
    }

    fn marks(window: &Window) -> Vec<ElementSnapshot> {
        (0..)
            .map_while(|ix| window.try_find(format!("rail-{ix}")))
            .collect()
    }

    fn mark_names(window: &Window) -> Vec<String> {
        labels(marks(window))
    }

    #[gpui_kit::test]
    fn the_rail_the_navigation_and_the_page_sit_between_the_title_and_status_bars(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, _| {
            let [title, rail, nav, page, status] =
                ["app-name", "rail", "nav", "page", "status"].map(|id| window.find(id).bounds());
            assert!(
                title.bottom() <= rail.top() && title.bottom() <= page.top(),
                "{title:?} {rail:?} {page:?}"
            );
            assert!(
                rail.right() <= nav.left() && nav.right() <= page.left(),
                "{rail:?} {nav:?} {page:?}"
            );
            assert!(
                page.bottom() <= status.top() && nav.bottom() <= status.top(),
                "{page:?} {nav:?} {status:?}"
            );
            assert_eq!(rail.left(), px(0.));
            // The design's status bar: one line of small text.
            assert_eq!(status.size.height, px(28.), "{status:?}");
            assert!(
                status.bottom() <= px(900.) && page.right() <= px(1440.),
                "{status:?} {page:?}"
            );
            // The page gets the room: the frame around it is narrow.
            assert!(
                page.size.width >= px(1100.) && page.size.height >= px(780.),
                "{page:?}"
            );
        });
    }

    #[gpui_kit::test]
    fn the_rail_has_one_mark_for_each_cluster_named_for_it(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, _| {
            assert_eq!(mark_names(window), ["alpha", "beta"]);
            assert_eq!(marks(window)[0].role(), Some(Role::Button));
            assert_eq!(drawn(window, "rail"), ["AL", "BE"]);
        });
    }

    #[gpui_kit::test]
    fn it_opens_on_the_cluster_the_kubeconfig_calls_current(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, _| {
            let chosen: Vec<_> = marks(window)
                .iter()
                .map(ElementSnapshot::selected)
                .collect();
            assert_eq!(chosen, [Some(false), Some(true)]);
            assert_eq!(window.find("cluster-name").label(), Some("beta"));
        });
    }

    #[gpui_kit::test]
    fn with_no_current_context_it_opens_on_the_first_cluster_of_the_rail(cx: &mut TestAppContext) {
        let saved = Map::from_iter([(
            "srelens.contextOrder".to_string(),
            json!(["/k/config#beta"]),
        )]);
        let clusters = vec![cluster("/k/config", "alpha"), cluster("/k/config", "beta")];
        let opened = opened_with(cx, saved, Ok(clusters));
        see(cx, &opened, |window, _| {
            assert_eq!(window.find("cluster-name").label(), Some("beta"));
        });
    }

    #[gpui_kit::test]
    fn clicking_a_mark_shows_that_cluster_everywhere_the_frame_names_one(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, cx| {
            window.click("rail-0", cx);
            let chosen: Vec<_> = marks(window)
                .iter()
                .map(ElementSnapshot::selected)
                .collect();
            assert_eq!(chosen, [Some(true), Some(false)]);
            assert_eq!(window.find("cluster-name").label(), Some("alpha"));
            assert!(
                drawn(window, "status").contains(&"alpha".to_string()),
                "{:?}",
                drawn(window, "status")
            );
            assert!(drawn(window, "page").contains(&"https://alpha.example.test:6443".to_string()));
        });
    }

    #[gpui_kit::test]
    fn the_keyboard_alone_reaches_every_control_and_works_it(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, cx| {
            let mut tab = |window: &mut Window| {
                window.dispatch_keystroke(Keystroke::parse("tab").unwrap(), cx);
                window.render_frame(cx);
                let focused = window
                    .elements()
                    .into_iter()
                    .find(|element| element.focused() == Some(true))
                    .unwrap();
                (
                    // The kit's text field says its name and no role.
                    focused.role().unwrap_or(Role::TextInput),
                    focused.label().unwrap_or_default().to_string(),
                )
            };
            // Tab from nothing, once round.
            let mut stops = vec![tab(window)];
            while stops.len() < 20 {
                let stop = tab(window);
                if stop == stops[0] {
                    break;
                }
                stops.push(stop);
            }
            let button = |label: &str| (Role::Button, label.to_string());
            assert_eq!(
                stops,
                [
                    // The title bar's search. ponytail: the kit gives its
                    // combobox no name of its own, here as in the namespace
                    // picker; the group around it says what it is.
                    (Role::ComboBox, String::new()),
                    button("Problems"),
                    button("alpha"),
                    button("beta"),
                    button("Home"),
                    // The filter over the navigation: the part of the kit's
                    // text field that holds the keyboard carries no name.
                    (Role::TextInput, String::new()),
                    // One stop for all the screens: the arrow keys move among them.
                    (Role::Tree, String::new()),
                    (Role::Tab, "Home".to_string()),
                    button("New tab"),
                ]
            );

            // Round again to the search, then past Problems to the first
            // cluster, and choose it.
            tab(window);
            tab(window);
            assert_eq!(window.find("rail-0").focused(), Some(true));
            // A press is the key going down and coming up again.
            let enter = Keystroke::parse("enter").unwrap();
            window.dispatch_keystroke(enter.clone(), cx);
            window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: enter }), cx);
            window.render_frame(cx);
            assert_eq!(window.find("cluster-name").label(), Some("alpha"));
        });
    }

    #[gpui_kit::test]
    fn the_rail_follows_the_order_and_the_names_saved_in_the_shared_settings(
        cx: &mut TestAppContext,
    ) {
        let saved = Map::from_iter([
            (
                "srelens.contextOrder".to_string(),
                json!(["/k/config#beta", "/k/config#alpha"]),
            ),
            (
                "srelens.next.marks".to_string(),
                json!({ "/k/config#alpha": { "name": "Staging", "short": "ST", "color": "#e85555", "mark": "text" } }),
            ),
        ]);
        let opened = opened_with(cx, saved, Ok(two()));
        see(cx, &opened, |window, _| {
            assert_eq!(mark_names(window), ["beta", "Staging"]);
            assert_eq!(drawn(window, "rail"), ["BE", "ST"]);
        });
    }

    #[gpui_kit::test]
    fn home_shows_what_the_kubeconfig_says_about_the_cluster(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, _| {
            let page = drawn(window, "page");
            // Each fact under the name the current app gives it, in its order.
            assert_eq!(
                drawn(window, "facts"),
                [
                    "Context",
                    "beta",
                    "Server",
                    "https://beta.example.test:6443",
                    "Namespace",
                    "payments",
                    "Kubeconfig",
                    "/k/config",
                    "Authentication",
                    "token"
                ]
            );
            assert!(page.contains(&"beta".to_string()), "{page:?}");
            assert_eq!(
                window.find("page-state").label(),
                Some("Read from the kubeconfig.")
            );
            assert_eq!(tabs(window), ["Home"]);
        });
    }

    #[gpui_kit::test]
    fn a_cluster_whose_kubeconfig_sets_no_namespace_says_so(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(vec![cluster("/k/config", "alpha")]));
        see(cx, &opened, |window, _| {
            assert!(
                drawn(window, "page").contains(&"None set in the kubeconfig".to_string()),
                "{:?}",
                drawn(window, "page")
            );
        });
    }

    #[gpui_kit::test]
    fn while_the_kubeconfigs_are_being_read_it_says_so_and_offers_nothing_to_click(
        cx: &mut TestAppContext,
    ) {
        let opened = open(cx, Ok(Map::new()));
        see(cx, &opened, |window, _| {
            let state = window.find("page-state");
            assert_eq!(state.role(), Some(Role::Status));
            assert_eq!(state.label(), Some("Reading the kubeconfigs"));
            assert!(marks(window).is_empty());
            assert!(window.try_find("retry").is_none());
            assert!(window.try_find("cluster-name").is_none());
            // A cluster's screens are offered once there is a cluster.
            assert_eq!(screens(window), [] as [&str; 0]);
        });
    }

    #[gpui_kit::test]
    fn kubeconfigs_that_name_no_cluster_are_an_absence_not_a_failure(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(vec![]));
        see(cx, &opened, |window, _| {
            assert_eq!(
                window.find("page-state").label(),
                Some("The kubeconfigs on this machine name no clusters.")
            );
            assert!(window.try_find("load-error").is_none());
            assert!(marks(window).is_empty());
            assert_eq!(screens(window), [] as [&str; 0]);
        });
    }

    #[gpui_kit::test]
    fn a_read_that_missed_a_kubeconfig_shows_its_clusters_and_says_some_may_be_missing(
        cx: &mut TestAppContext,
    ) {
        // A name saved before clusters had ids, which is not known to be
        // this cluster's while a kubeconfig is unread.
        let mut saved = Map::new();
        saved.insert(
            "srelens.contextProfiles".into(),
            json!({ "alpha": { "displayName": "Production" } }),
        );
        let opened = opened_partly(cx, saved, two());
        see(cx, &opened, |window, cx| {
            assert_eq!(mark_names(window), ["alpha", "beta"]);
            let said = window.find("partial-read");
            assert_eq!(said.role(), Some(Role::Status));
            assert_eq!(
                said.label(),
                Some("Some kubeconfigs could not be read, so clusters may be missing.")
            );
            let why = window.find("partial-read-error");
            assert_eq!(why.role(), Some(Role::Alert));
            assert!(
                drawn(window, "page")
                    .iter()
                    .any(|text| text.contains("/k/broken.yaml: did not find expected node")),
                "{:?}",
                drawn(window, "page")
            );
            assert_eq!(window.find("partial-read-retry").label(), Some("Try again"));
            // It is said on every page, not only the one the frame opens on.
            open_screen(window, "Topology", cx);
        });
        see(cx, &opened, |window, _| {
            assert!(window.try_find("partial-read").is_some());
        });
    }

    #[gpui_kit::test]
    fn a_read_of_every_kubeconfig_says_nothing_is_missing(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, _| {
            assert!(window.try_find("partial-read").is_none());
            assert!(window.try_find("partial-read-retry").is_none());
        });
    }

    #[gpui_kit::test]
    fn no_cluster_is_not_called_an_absence_while_a_kubeconfig_is_unread(cx: &mut TestAppContext) {
        let opened = opened_partly(cx, Map::new(), vec![]);
        see(cx, &opened, |window, _| {
            assert_eq!(
                window.find("page-state").label(),
                Some("The kubeconfigs that could be read name no clusters.")
            );
            assert!(window.try_find("partial-read").is_some());
        });
    }

    #[gpui_kit::test]
    fn trying_again_after_a_partial_read_reads_the_kubeconfigs_again(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::write(&config, TWO_CLUSTERS).unwrap();
        let opened = opened_partly(cx, Map::new(), vec![cluster("/k/config", "old")]);
        cx.update(|cx| cx.set_global(backend_over(vec![config])));
        cx.executor().allow_parking();

        see(cx, &opened, |window, cx| {
            window.click("partial-read-retry", cx)
        });
        for _ in 0..500 {
            cx.run_until_parked();
            if see(cx, &opened, |window, _| {
                mark_names(window) == ["alpha", "beta"]
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Every kubeconfig opened this time, so nothing is said to be missing.
        see(cx, &opened, |window, _| {
            assert_eq!(mark_names(window), ["alpha", "beta"]);
            assert!(window.try_find("partial-read").is_none());
        });
    }

    #[gpui_kit::test]
    fn a_long_list_of_unread_kubeconfigs_leaves_try_again_and_the_page_in_reach(
        cx: &mut TestAppContext,
    ) {
        let why = (1..=200)
            .map(|n| format!("/home/dev/.kube/cluster-{n}.yaml"))
            .collect::<Vec<_>>()
            .join(", ");
        let opened = opened_unread(cx, Map::new(), two(), &why);
        see(cx, &opened, |window, _| {
            let page = window.find("page").bounds();
            let again = window.find("partial-read-retry").bounds();
            assert!(again.bottom() <= page.bottom(), "{again:?} {page:?}");
            // And what the page is for is still on it.
            let facts = window.find("facts").bounds();
            assert!(facts.top() < page.bottom(), "{facts:?} {page:?}");
        });
    }

    #[gpui_kit::test]
    fn a_rail_longer_than_the_window_scrolls_its_marks_and_keeps_home_in_reach(
        cx: &mut TestAppContext,
    ) {
        let many = (0..40)
            .map(|ix| cluster("/k/config", &format!("cluster-{ix:02}")))
            .collect();
        let opened = opened_with(cx, Map::new(), Ok(many));
        let inside = |inner: Bounds<Pixels>, outer: Bounds<Pixels>| {
            inner.top() >= outer.top() && inner.bottom() <= outer.bottom()
        };
        see(cx, &opened, |window, cx| {
            let rail = window.find("rail").bounds();
            let home = window.find("home").bounds();
            assert!(inside(home, rail), "{home:?} {rail:?}");
            // No mark is squeezed to make room for the others.
            let sizes: Vec<_> = marks(window).iter().map(|m| m.bounds().size).collect();
            assert_eq!(sizes, vec![size(px(40.), px(40.)); 40]);
            // The marks have a region of their own, which ends above home,
            // and the last of them is below its fold until it is scrolled to.
            let list = window.find("rail-marks").bounds();
            assert!(list.bottom() <= home.top(), "{list:?} {home:?}");
            assert!(!inside(window.find("rail-39").bounds(), list));
            window.scroll(
                "rail-marks",
                ScrollDelta::Pixels(point(px(0.), px(-4000.))),
                cx,
            );
        });
        see(cx, &opened, |window, _| {
            let list = window.find("rail-marks").bounds();
            assert!(inside(window.find("rail-39").bounds(), list));
            assert!(!inside(window.find("rail-0").bounds(), list));
        });
    }

    #[gpui_kit::test]
    fn the_keyboard_brings_a_mark_below_the_fold_into_view(cx: &mut TestAppContext) {
        let many = (0..40)
            .map(|ix| cluster("/k/config", &format!("cluster-{ix:02}")))
            .collect();
        let opened = opened_with(cx, Map::new(), Ok(many));
        // After the title bar's search and its Problems button the rail is
        // next in the Tab order, a mark at a time.
        for _ in 0..42 {
            see(cx, &opened, |window, cx| {
                window.dispatch_keystroke(Keystroke::parse("tab").unwrap(), cx);
            });
        }
        see(cx, &opened, |window, _| {
            let last = window.find("rail-39");
            assert_eq!(last.focused(), Some(true));
            let (last, list) = (last.bounds(), window.find("rail-marks").bounds());
            assert!(
                last.top() >= list.top() && last.bottom() <= list.bottom(),
                "{last:?} {list:?}"
            );
        });
    }

    #[gpui_kit::test]
    fn two_clusters_that_share_an_id_are_chosen_apart(cx: &mut TestAppContext) {
        // A kubeconfig `a` declaring `b#c` and a kubeconfig `a#b` declaring
        // `c` have one id between them (#623). Their keys differ.
        let mut first = cluster("a", "b#c");
        let mut second = cluster("a#b", "c");
        (first.key, second.key) = ("a#b%23c".into(), "a%23b#c".into());
        assert_eq!(first.stable_id, second.stable_id);
        let opened = opened_with(cx, Map::new(), Ok(vec![first, second]));

        see(cx, &opened, |window, cx| window.click("rail-1", cx));
        see(cx, &opened, |window, _| {
            let chosen = [0, 1].map(|ix| window.find(format!("rail-{ix}")).selected());
            assert_eq!(chosen, [Some(false), Some(true)]);
            assert_eq!(
                drawn(window, "cluster-name"),
                ["c", "https://c.example.test:6443"]
            );
        });
    }

    #[gpui_kit::test]
    fn a_read_that_failed_shows_the_backends_reason(cx: &mut TestAppContext) {
        let opened = opened_with(
            cx,
            Map::new(),
            Err("the kubeconfig at /k/config is not YAML".into()),
        );
        see(cx, &opened, |window, _| {
            let page = drawn(window, "page");
            assert!(
                page.iter()
                    .any(|text| text.contains("the kubeconfig at /k/config is not YAML")),
                "{page:?}"
            );
            assert_eq!(
                window.find("page-state").label(),
                Some("The kubeconfigs could not be read.")
            );
            assert_eq!(window.find("load-error").role(), Some(Role::Alert));
            assert_eq!(window.find("retry").label(), Some("Try again"));
            assert!(marks(window).is_empty());
            assert_eq!(screens(window), [] as [&str; 0]);
        });
    }

    #[gpui_kit::test]
    fn a_kubeconfig_file_added_in_the_current_app_puts_its_clusters_on_the_rail(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (own, added) = (dir.path().join("config"), dir.path().join("added.yaml"));
        std::fs::write(&own, TWO_CLUSTERS).unwrap();
        // The same clusters under other names, in a file of the reader's own.
        std::fs::write(
            &added,
            TWO_CLUSTERS
                .replace("alpha", "gamma")
                .replace("beta", "delta"),
        )
        .unwrap();
        let saved = Map::from_iter([(
            "srelens.kubeconfigFiles".to_string(),
            json!([added.to_string_lossy()]),
        )]);
        let opened = open(cx, Ok(saved));
        cx.update(|cx| cx.set_global(backend_over(vec![own])));
        cx.executor().allow_parking();

        cx.update(|cx| opened.1.update(cx, |shell, cx| shell.load(cx)));
        for _ in 0..500 {
            cx.run_until_parked();
            if see(cx, &opened, |window, _| !marks(window).is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        see(cx, &opened, |window, _| {
            assert_eq!(mark_names(window), ["alpha", "beta", "gamma", "delta"]);
        });
    }

    #[gpui_kit::test]
    fn try_again_reads_the_kubeconfigs_through_the_backend_and_shows_them(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config");
        std::fs::write(&path, TWO_CLUSTERS).unwrap();
        let opened = opened_with(cx, Map::new(), Err("it was not there a moment ago".into()));
        cx.update(|cx| cx.set_global(backend_over(vec![path])));
        // The answer comes from the backend's own threads, which the test
        // scheduler otherwise reports as a test that is not deterministic.
        cx.executor().allow_parking();

        see(cx, &opened, |window, cx| {
            window.click("retry", cx);
            assert_eq!(
                window.find("page-state").label(),
                Some("Reading the kubeconfigs")
            );
            assert!(window.try_find("retry").is_none());
        });

        // The read finishes on the backend's own threads, in real time.
        for _ in 0..500 {
            cx.run_until_parked();
            if see(cx, &opened, |window, _| !marks(window).is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        see(cx, &opened, |window, _| {
            assert_eq!(mark_names(window), ["alpha", "beta"]);
            assert_eq!(window.find("cluster-name").label(), Some("beta"));
        });
    }

    #[gpui_kit::test]
    fn the_navigation_lists_the_designs_groups_and_opens_on_none_of_them(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, _| {
            // The design opens on the everyday groups and keeps three closed,
            // each saying how many kinds it holds.
            assert_eq!(
                headings(window),
                [
                    "Cluster, open",
                    "Workloads, open",
                    "Config, open",
                    "Network, 4 kinds, closed",
                    "Storage, 3 kinds, closed",
                    "Access control, 5 kinds, closed",
                    "Investigate and operate, open"
                ]
            );
            assert_eq!(
                drawn(window, "nav"),
                [
                    "beta",
                    "https://beta.example.test:6443",
                    "4 kinds",
                    "3 kinds",
                    "5 kinds"
                ]
            );
            assert_eq!(
                screens(window)[..6],
                [
                    "Overview",
                    "Problems",
                    "Nodes",
                    "Namespaces",
                    "Events",
                    "Pods"
                ]
            );
            assert!(screens(window).iter().all(|screen| screen != "Services"));
            let pods = screen(window, "Pods");
            assert_eq!(pods.role(), Some(Role::TreeItem));
            assert_eq!(pods.label(), Some("Pods"));
            assert_eq!(pods.selected(), Some(false));

            // As the design draws it, all of this fits its window: the last
            // screen is on show without scrolling.
            let nav = window.find("nav").bounds();
            let last = screen(window, "Toolbox").bounds();
            assert!(last.bottom() <= nav.bottom(), "{last:?} {nav:?}");
        });
    }

    #[gpui_kit::test]
    fn a_closed_group_opens_on_its_heading_and_closes_on_it_again(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, cx| {
            open_screen(window, "Network, 4 kinds, closed", cx)
        });
        see(cx, &opened, |window, cx| {
            assert_eq!(headings(window)[3], "Network, open");
            // Its screens come under it, after the group before.
            let screens = screens(window);
            let secrets = screens.iter().position(|s| s == "Secrets").unwrap();
            assert_eq!(
                screens[secrets + 1..secrets + 5],
                ["Services", "Ingresses", "EndpointSlices", "NetworkPolicies"]
            );
            // An open group has no count to show.
            assert!(!drawn(window, "nav").contains(&"4 kinds".to_string()));
            // Opening a group opens no screen.
            assert_eq!(tabs(window), ["Home"]);
            open_screen(window, "Network, open", cx);
        });
        see(cx, &opened, |window, _| {
            assert_eq!(headings(window)[3], "Network, 4 kinds, closed");
            assert!(screens(window).iter().all(|screen| screen != "Services"));
        });
    }

    #[gpui_kit::test]
    fn with_every_group_open_the_last_screens_are_a_scroll_away(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        for closed in [
            "Network, 4 kinds, closed",
            "Storage, 3 kinds, closed",
            "Access control, 5 kinds, closed",
        ] {
            see(cx, &opened, |window, cx| open_screen(window, closed, cx));
        }
        see(cx, &opened, |window, cx| {
            let nav = window.find("nav").bounds();
            let last = screen(window, "Toolbox").bounds();
            assert!(last.bottom() > nav.bottom(), "{last:?} {nav:?}");
            window.scroll("nav", ScrollDelta::Pixels(point(px(0.), px(-4000.))), cx);
        });
        see(cx, &opened, |window, _| {
            let nav = window.find("nav").bounds();
            let last = screen(window, "Toolbox").bounds();
            assert!(last.bottom() <= nav.bottom(), "{last:?} {nav:?}");
        });
    }

    #[gpui_kit::test]
    fn the_arrow_keys_bring_a_screen_below_the_fold_into_view(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        for closed in [
            "Network, 4 kinds, closed",
            "Storage, 3 kinds, closed",
            "Access control, 5 kinds, closed",
        ] {
            see(cx, &opened, |window, cx| open_screen(window, closed, cx));
        }
        // The clicks above left the keyboard somewhere of their own, so Tab
        // until the navigation has it rather than count the stops.
        let reached = (0..8).any(|_| {
            see(cx, &opened, |window, cx| {
                let nav = window.within("nav");
                let reached = nav.find_all_by_role(Role::Tree)[0].focused() == Some(true);
                if !reached {
                    window.dispatch_keystroke(Keystroke::parse("tab").unwrap(), cx);
                }
                reached
            })
        });
        assert!(reached, "Tab never reached the navigation");
        see(cx, &opened, |window, cx| {
            let below = screen(window, "Toolbox").bounds().top();
            assert!(below > window.find("nav").bounds().bottom(), "{below:?}");
            window.dispatch_keystroke(Keystroke::parse("end").unwrap(), cx);
        });
        see(cx, &opened, |window, _| {
            let nav = window.find("nav").bounds();
            let last = screen(window, "Toolbox").bounds();
            assert!(
                last.top() >= nav.top() && last.bottom() <= nav.bottom(),
                "{last:?} {nav:?}"
            );
        });
    }

    #[gpui_kit::test]
    fn the_keyboard_opens_a_closed_group_from_its_heading(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let mut key = |key: &'static str| {
            let key = Keystroke::parse(key).unwrap();
            see(cx, &opened, |window, cx| {
                window.dispatch_keystroke(key, cx);
            })
        };
        // Past the title bar's two stops, both clusters, Home and the
        // filter to the navigation, which is one stop.
        for _ in 0..7 {
            key("tab");
        }
        key("home");
        // Three headings and twelve screens lie above Network's heading.
        for _ in 0..15 {
            key("down");
        }
        key("enter");
        see(cx, &opened, |window, _| {
            assert_eq!(headings(window)[3], "Network, open");
            assert!(screens(window).iter().any(|screen| screen == "Services"));
        });
    }

    #[gpui_kit::test]
    fn the_rows_of_the_navigation_are_as_close_as_the_design_draws_them(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, _| {
            let nav = window.find("nav").bounds();
            let overview = screen(window, "Overview").bounds();
            let problems = screen(window, "Problems").bounds();
            assert_eq!(overview.size.height, px(24.));
            assert_eq!(problems.top() - overview.bottom(), px(1.));
            // A row runs from the navigation's edge to 8px short of the page.
            assert_eq!(
                (overview.left(), overview.right()),
                (nav.left(), nav.right() - px(8.))
            );
            // A heading stands a little clear of the group above it.
            let heading = screen(window, "Workloads, open").bounds();
            let above = screen(window, "Events").bounds();
            assert_eq!(heading.top() - above.bottom(), px(7.));
        });
    }

    #[gpui_kit::test]
    fn a_screen_that_is_not_built_yet_opens_and_says_so(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, cx| {
            open_screen(window, "Topology", cx);
            assert_eq!(screen(window, "Topology").selected(), Some(true));
            assert_eq!(tabs(window), ["Topology"]);
            assert_eq!(
                window.find("page-state").label(),
                Some("Topology is not in this build yet.")
            );
            // The cluster it would show is still named.
            assert_eq!(window.find("cluster-name").label(), Some("beta"));
        });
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
        panic!("the window never got there");
    }

    /// The pods on the page, each row as a screen reader reads it.
    fn pod_rows(window: &mut Window) -> Vec<String> {
        labels(window.within("page").find_all_by_role(Role::Row))
            .into_iter()
            .filter(|row| !row.is_empty())
            .collect()
    }

    /// What a stand-in cluster answers: one pod, named after the cluster.
    fn its_pod(asked: &Value) -> Value {
        let cluster = asked["context"].as_str().unwrap();
        pods(&[pod(
            "payments",
            &format!("api-of-{cluster}"),
            "Running",
            "Running",
        )])
    }

    #[gpui_kit::test]
    fn opening_pods_lists_the_pods_of_the_cluster_being_shown(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let record = asked.clone();
        cx.update(|cx| {
            cx.set_global(backend_listing_pods(vec![], move |input| {
                record.lock().unwrap().push(input.clone());
                Ok(its_pod(input))
            }))
        });
        cx.executor().allow_parking();

        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        see(cx, &opened, |window, _| {
            assert_eq!(
                pod_rows(window),
                ["api-of-beta, payments, Running, 1/1, 0, 3d"]
            );
            assert_eq!(tabs(window), ["Pods"]);
            assert_eq!(screen(window, "Pods").selected(), Some(true));
        });
        // By the name the backend lists the cluster under, in every
        // namespace, and once: drawing the page again reads nothing again.
        let beta = json!({ "context": "beta", "namespace": "" });
        assert_eq!(
            asked.lock().unwrap().as_slice(),
            std::slice::from_ref(&beta)
        );

        // Another cluster's pods are another read.
        see(cx, &opened, |window, cx| window.click("rail-0", cx));
        until(cx, &opened, |window| {
            pod_rows(window) == ["api-of-alpha, payments, Running, 1/1, 0, 3d"]
        });
        assert_eq!(
            *asked.lock().unwrap(),
            [beta, json!({ "context": "alpha", "namespace": "" })]
        );
    }

    #[gpui_kit::test]
    fn the_pods_table_reaches_the_edges_of_the_page(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        cx.update(|cx| cx.set_global(backend_listing_pods(vec![], |input| Ok(its_pod(input)))));
        cx.executor().allow_parking();
        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        see(cx, &opened, |window, _| {
            let page = window.find("page").bounds();
            let screen = window.find("list").bounds();
            // The one pixel is the page's own outline.
            let edge = px(1.);
            assert_eq!(
                (screen.left(), screen.right(), screen.bottom()),
                (
                    page.left() + edge,
                    page.right() - edge,
                    page.bottom() - edge
                )
            );
        });
    }

    #[gpui_kit::test]
    fn an_answer_that_arrives_after_another_cluster_was_chosen_is_never_shown(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        // `beta` does not answer until the test lets it.
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let answered = Arc::new(AtomicUsize::new(0));
        let counted = answered.clone();
        cx.update(|cx| {
            cx.set_global(backend_listing_pods(vec![], move |input| {
                if input["context"] == "beta" {
                    held.lock().unwrap().recv().ok();
                }
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(its_pod(input))
            }))
        });
        cx.executor().allow_parking();

        see(cx, &opened, |window, cx| {
            open_screen(window, "Pods", cx);
            assert_eq!(
                window.find("page-state").label(),
                Some("Reading the pods of beta")
            );
            window.click("rail-0", cx);
        });
        let alphas = ["api-of-alpha, payments, Running, 1/1, 0, 3d"];
        until(cx, &opened, |window| pod_rows(window) == alphas);

        // Now `beta` answers, and its answer gets every chance to land.
        release.send(()).unwrap();
        for _ in 0..500 {
            if answered.load(Ordering::SeqCst) == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(answered.load(Ordering::SeqCst), 2);
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        see(cx, &opened, |window, _| {
            assert_eq!(pod_rows(window), alphas);
            assert_eq!(window.find("cluster-name").label(), Some("alpha"));
        });
    }

    #[gpui_kit::test]
    fn home_on_the_rail_returns_from_a_screen(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, cx| {
            open_screen(window, "Topology", cx);
            window.click("home", cx);
            assert_eq!(tabs(window), ["Home"]);
            assert_eq!(screen(window, "Topology").selected(), Some(false));
            assert_eq!(window.find("home").label(), Some("Home"));
        });
    }

    #[gpui_kit::test]
    fn choosing_another_cluster_keeps_the_screen_that_was_open(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, cx| {
            open_screen(window, "Topology", cx);
            window.click("rail-0", cx);
            assert_eq!(tabs(window), ["Topology"]);
            assert_eq!(window.find("cluster-name").label(), Some("alpha"));
        });
    }

    #[gpui_kit::test]
    fn the_status_bar_names_the_cluster_and_counts_them_and_claims_nothing_it_has_not_measured(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, _| {
            assert_eq!(
                drawn(window, "status"),
                // No word on namespaces where none was chosen: a list may
                // be of all of them, or of the one the kubeconfig declares.
                ["beta", "2 clusters in the kubeconfigs"]
            );
        });
        // The namespaces a reader chose for the cluster, which every list
        // of it is of: a few by name, and how many more.
        let mut choose = |chosen: &[&str]| {
            cx.update(|cx| {
                opened.1.update(cx, |shell, cx| {
                    let asks = shell.current().unwrap().name.clone();
                    let chosen = chosen.iter().map(|one| one.to_string()).collect();
                    shell.scopes.insert(asks, chosen);
                    cx.notify();
                })
            });
            see(cx, &opened, |window, _| drawn(window, "status")[1].clone())
        };
        assert_eq!(
            choose(&["payments", "checkout"]),
            "Namespaces: payments, checkout"
        );
        assert_eq!(
            choose(&["a", "b", "c", "d", "e"]),
            "Namespaces: a, b, c and 2 more"
        );
        let one = opened_with(cx, Map::new(), Ok(vec![cluster("/k/config", "alpha")]));
        see(cx, &one, |window, _| {
            assert_eq!(
                drawn(window, "status"),
                ["alpha", "1 cluster in the kubeconfigs"]
            );
        });
    }

    #[gpui_kit::test]
    fn settings_that_could_not_be_read_are_reported_and_the_clusters_still_show(
        cx: &mut TestAppContext,
    ) {
        let (window, shell) = open(cx, Err("settings.json: expected value at line 1".into()));
        cx.update(|cx| shell.update(cx, |shell, cx| shell.loaded(Ok(two().into()), cx)));
        see(cx, &(window, shell), |window, _| {
            let problem = window.find("settings-problem");
            assert_eq!(problem.role(), Some(Role::Status));
            assert_eq!(
                problem.label(),
                Some("Saved settings could not be read, so defaults are shown: settings.json: expected value at line 1")
            );
            assert_eq!(mark_names(window), ["alpha", "beta"]);
        });
        let fine = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &fine, |window, _| {
            assert!(window.try_find("settings-problem").is_none())
        });
    }

    #[gpui_kit::test]
    fn settings_that_could_not_be_read_offer_to_read_them_again(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        std::fs::write(&settings, "{ not json").unwrap();
        let opened = open(cx, Err("settings.json: expected value at line 1".into()));
        cx.update(|cx| cx.set_global(backend_with_settings(vec![], settings)));
        // The click asks the backend, which answers from threads of its own.
        cx.executor().allow_parking();
        cx.update(|cx| {
            opened
                .1
                .update(cx, |shell, cx| shell.loaded(Ok(two().into()), cx))
        });

        see(cx, &opened, |window, cx| {
            assert_eq!(window.find("settings-retry").label(), Some("Try again"));
            // A button must not make the bar taller than the design's.
            assert_eq!(window.find("status").bounds().size.height, px(28.));
            window.click("settings-retry", cx);
            assert_eq!(
                window.find("page-state").label(),
                Some("Reading the kubeconfigs")
            );
        });
        let fine = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &fine, |window, _| {
            assert!(window.try_find("settings-retry").is_none())
        });
    }

    #[gpui_kit::test]
    fn settings_are_not_read_again_while_a_read_is_under_way(cx: &mut TestAppContext) {
        // Two reads side by side can finish in either order, and the older
        // one would put back the clusters it knew of.
        let opened = open(cx, Err("settings.json: expected value at line 1".into()));
        let retry_is_off = |window: &mut Window| window.find("settings-retry").disabled();

        // Opened, and still reading.
        see(cx, &opened, |window, cx| {
            assert_eq!(retry_is_off(window), Some(true));
            // There is no backend here, so a click that got through panics.
            window.click("settings-retry", cx);
        });
        cx.update(|cx| {
            opened
                .1
                .update(cx, |shell, cx| shell.loaded(Ok(two().into()), cx))
        });
        see(cx, &opened, |window, _| {
            assert_ne!(retry_is_off(window), Some(true))
        });
    }

    #[gpui_kit::test]
    fn reading_again_reads_unread_settings_first_and_the_kubeconfig_files_they_name(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (own, added) = (dir.path().join("config"), dir.path().join("added.yaml"));
        let settings = dir.path().join("settings.json");
        std::fs::write(&own, TWO_CLUSTERS).unwrap();
        std::fs::write(
            &added,
            TWO_CLUSTERS
                .replace("alpha", "gamma")
                .replace("beta", "delta"),
        )
        .unwrap();
        std::fs::write(&settings, "{ not json").unwrap();
        let opened = open(cx, Err("what the first read said".into()));
        cx.update(|cx| cx.set_global(backend_with_settings(vec![own], settings.clone())));
        cx.executor().allow_parking();
        let problem = |window: &mut Window| {
            let notice = window.try_find("settings-problem")?;
            Some(notice.label()?.to_string())
        };

        // Still unreadable: the clusters of the machine's own kubeconfigs
        // show, and the reason is the one this read gave.
        cx.update(|cx| opened.1.update(cx, |shell, cx| shell.load(cx)));
        until(cx, &opened, |window| !marks(window).is_empty());
        see(cx, &opened, |window, _| {
            assert_eq!(mark_names(window), ["alpha", "beta"]);
            let said = problem(window).unwrap();
            assert!(
                said.contains("settings.json: key must be a string"),
                "{said}"
            );
        });

        // Repaired, as the current app does when it saves them again.
        let saved = json!({ "srelens.kubeconfigFiles": [added.to_string_lossy()] });
        std::fs::write(&settings, saved.to_string()).unwrap();
        cx.update(|cx| opened.1.update(cx, |shell, cx| shell.load(cx)));
        until(cx, &opened, |window| marks(window).len() == 4);
        see(cx, &opened, |window, _| {
            assert_eq!(mark_names(window), ["alpha", "beta", "gamma", "delta"]);
            assert_eq!(problem(window), None);
        });
    }

    #[gpui_kit::test]
    fn settings_read_at_a_second_try_put_the_window_on_the_ground_they_name(
        cx: &mut TestAppContext,
    ) {
        let (_window, shell) = open(cx, Err("settings.json: expected value at line 1".into()));
        cx.update(|cx| theme::apply(Mode::Dark, cx));
        let light = Map::from_iter([("fl-theme-v2".to_string(), json!({ "mode": "light" }))]);

        cx.update(|cx| shell.update(cx, |shell, cx| shell.settings_read(Ok(light), cx)));

        cx.update(|cx| assert!(!Theme::global(cx).mode.is_dark()));
    }

    #[gpui_kit::test]
    fn settings_read_at_a_second_try_set_the_request_timeout_they_name(cx: &mut TestAppContext) {
        let (_window, shell) = open(cx, Err("settings.json: expected value at line 1".into()));
        let saved = Map::from_iter([("srelens.requestTimeoutSecs".to_string(), json!(42))]);

        cx.update(|cx| shell.update(cx, |shell, cx| shell.settings_read(Ok(saved), cx)));

        // No other test sets or reads it, so this one may look at the
        // process's own.
        assert_eq!(srelens_kube::connect::request_timeout_secs(), 42);
    }

    /// What a stand-in cluster answers for any kind: one of it.
    fn one_of(kind: &Kind) -> Value {
        let one =
            json!({ "name": format!("a-{}", kind.one), "namespace": "payments", "age": "3d" });
        json!({ kind.answer: [one] })
    }

    /// A backend that answers every kind with one of it, and what it was
    /// asked: the kind's screen and the capability's input.
    fn listing_kinds(cx: &mut TestAppContext) -> Asked {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let record = asked.clone();
        cx.update(|cx| {
            cx.set_global(backend_listing_kinds(move |kind, input| {
                record.lock().unwrap().push((kind.screen, input.clone()));
                Ok(one_of(kind))
            }))
        });
        cx.executor().allow_parking();
        asked
    }

    type Asked = Arc<Mutex<Vec<(&'static str, Value)>>>;

    /// What was asked for rows. A list of a kind that lives in a namespace
    /// also asks which namespaces the cluster has, to offer them: left out.
    fn rows_asked(asked: &Asked) -> Vec<(&'static str, Value)> {
        let mut asked = asked.lock().unwrap().clone();
        asked.retain(|(kind, _)| *kind != "namespaces");
        asked
    }

    /// Tick `namespace` in the namespace picker of the list on the page.
    fn choose(cx: &mut TestAppContext, opened: &Opened, namespace: &str) {
        let press = |cx: &mut TestAppContext, find: &dyn Fn(&mut Window) -> ElementSnapshot| {
            see(cx, opened, |window, cx| {
                let at = find(window).bounds().center();
                window.pointer_down(at, MouseButton::Left, cx);
                window.pointer_up(at, MouseButton::Left, cx);
            })
        };
        let offered = |window: &mut Window| {
            let rows = window.find_all_by_role(Role::ListItem);
            rows.into_iter().find(|row| row.label() == Some(namespace))
        };
        press(cx, &|window| {
            window
                .within("page")
                .find_all_by_role(Role::ComboBox)
                .remove(0)
        });
        // Offered once the cluster has said which namespaces it has.
        until(cx, opened, |window| offered(window).is_some());
        press(cx, &|window| offered(window).unwrap());
        // It stays open for another tick, and a press elsewhere would only
        // close it.
        see(cx, opened, |window, cx| window.press("escape", cx));
        see(cx, opened, |window, _| {
            assert!(window.find_all_by_role(Role::ListItem).is_empty())
        });
    }

    fn chosen(cx: &mut TestAppContext, opened: &Opened) -> String {
        see(cx, opened, |window, _| {
            window.find("namespaces").label().unwrap().to_string()
        })
    }

    #[gpui_kit::test]
    fn the_namespaces_a_reader_chose_stay_with_the_cluster_from_one_kind_to_the_next(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked = listing_kinds(cx);
        let last = || rows_asked(&asked).pop().unwrap();
        let of = |kind: &str| -> Vec<Value> {
            let asked = rows_asked(&asked).into_iter();
            asked
                .filter(|(of, _)| *of == kind)
                .map(|(_, input)| input)
                .collect()
        };
        let chose = json!({ "context": "beta", "namespace": "a-namespace" });

        see(cx, &opened, |window, cx| {
            open_screen(window, "Deployments", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        choose(cx, &opened, "a-namespace");
        until(cx, &opened, |_| last() == ("deployments", chose.clone()));
        // The status bar says so as soon as it is chosen.
        see(cx, &opened, |window, _| {
            assert_eq!(drawn(window, "status")[1], "Namespaces: a-namespace");
        });

        // Another kind of that cluster opens on what was chosen, and is not
        // read for every namespace first.
        see(cx, &opened, |window, cx| {
            open_screen(window, "ConfigMaps", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        assert_eq!(chosen(cx, &opened), "Namespaces: a-namespace");
        assert_eq!(of("configmaps"), std::slice::from_ref(&chose));

        // Another cluster has its own choice: none yet.
        see(cx, &opened, |window, cx| window.click("rail-0", cx));
        until(cx, &opened, |_| of("configmaps").len() == 2);
        assert_eq!(chosen(cx, &opened), "Namespaces: all");
        assert_eq!(
            of("configmaps")[1],
            json!({ "context": "alpha", "namespace": "" })
        );

        // And the first cluster's is as the reader left it.
        see(cx, &opened, |window, cx| window.click("rail-1", cx));
        until(cx, &opened, |_| of("configmaps").len() == 3);
        assert_eq!(chosen(cx, &opened), "Namespaces: a-namespace");
        assert_eq!(of("configmaps")[2], chose);
    }

    /// The pane about a picked row, inside the frame: beside the rail and
    /// the navigation, at the window the app opens with and at the smallest
    /// it allows (`window_min_size` in `main.rs`). Nodes has the columns
    /// that ask for the most room.
    #[gpui_kit::test]
    fn a_pane_beside_a_list_fits_the_page_and_leaves_the_table_the_larger_part(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        listing_kinds(cx);
        see(cx, &opened, |window, cx| open_screen(window, "Nodes", cx));
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        let pick = |cx: &mut TestAppContext| {
            see(cx, &opened, |window, cx| {
                let rows = window.within("page").find_all_by_role(Role::Row);
                let mut named = rows
                    .iter()
                    .filter(|row| row.label().is_some_and(|l| !l.is_empty()));
                let at = named.next_back().unwrap().bounds().center();
                window.pointer_down(at, MouseButton::Left, cx);
                window.pointer_up(at, MouseButton::Left, cx);
            })
        };
        let pane = |cx: &mut TestAppContext| {
            see(cx, &opened, |window, _| {
                window.try_find("peek").map(|pane| pane.bounds())
            })
        };
        for (wide, tall) in [(1440., 900.), (960., 600.)] {
            cx.simulate_window_resize(opened.0.into(), size(px(wide), px(tall)));
            pick(cx);
            let beside = pane(cx).expect("no pane");
            see(cx, &opened, |window, _| {
                let page = window.find("page").bounds();
                assert!(
                    page.right() <= px(wide) && page.bottom() <= px(tall),
                    "{page:?}"
                );
                assert!(
                    page.right() - beside.right() < px(2.),
                    "{page:?} {beside:?}"
                );
                assert!(beside.bottom() <= page.bottom(), "{page:?} {beside:?}");
                for row in window.within("page").find_all_by_role(Role::Row) {
                    let row = row.bounds();
                    assert_eq!(row.right(), beside.left());
                    assert!(
                        row.size.width > beside.size.width,
                        "{wide}: {row:?} {beside:?}"
                    );
                }
            });
            // Its button is in reach, and Escape in the table closes it too.
            see(cx, &opened, |window, cx| window.click("pane-close", cx));
            assert_eq!(pane(cx), None);
            pick(cx);
            assert!(pane(cx).is_some());
            see(cx, &opened, |window, cx| window.press("escape", cx));
            assert_eq!(pane(cx), None);
        }
    }

    /// The one screen that stands for two kinds: the frame opens the kind
    /// the list says was asked for, on what the reader chose for the
    /// cluster, and comes back to it.
    #[gpui_kit::test]
    fn the_screen_for_jobs_and_cronjobs_switches_between_them_on_what_the_reader_chose(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked: Arc<Mutex<Vec<(&'static str, Value)>>> = Arc::default();
        let record = asked.clone();
        cx.update(|cx| {
            cx.set_global(backend_listing_kinds(move |kind, input| {
                if kind.screen != "namespaces" {
                    let asked = (kind.capability, input.clone());
                    record.lock().unwrap().push(asked);
                }
                Ok(one_of(kind))
            }))
        });
        cx.executor().allow_parking();
        let last = || asked.lock().unwrap().last().cloned().unwrap();
        let kinds = |cx: &mut TestAppContext| {
            see(cx, &opened, |window, _| {
                let tabs = window.within("kinds").find_all_by_role(Role::Tab);
                let shown = tabs.iter().filter(|tab| tab.selected() == Some(true));
                labels(shown.cloned().collect())
            })
        };
        let press_kind = |cx: &mut TestAppContext, title: &str| {
            see(cx, &opened, |window, cx| {
                let tabs = window.within("kinds").find_all_by_role(Role::Tab);
                let tab = tabs.iter().find(|tab| tab.label() == Some(title));
                let at = tab.expect("offered").bounds().center();
                window.pointer_down(at, MouseButton::Left, cx);
                window.pointer_up(at, MouseButton::Left, cx);
            })
        };
        let every = json!({ "context": "beta", "namespace": "" });
        let chose = json!({ "context": "beta", "namespace": "a-namespace" });

        see(cx, &opened, |window, cx| {
            open_screen(window, "Jobs and CronJobs", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        assert_eq!(last(), ("k8s.listJobs", every));
        assert_eq!(kinds(cx), ["Jobs"]);
        // Over the list it switches, and the kind that is shown is nothing
        // to switch to: it is not read again.
        see(cx, &opened, |window, _| {
            let (switch, list) = (window.find("kinds").bounds(), window.find("list").bounds());
            assert!(switch.bottom() <= list.top(), "{switch:?} {list:?}");
        });
        press_kind(cx, "Jobs");
        see(cx, &opened, |_, _| ());
        assert_eq!(asked.lock().unwrap().len(), 1);
        choose(cx, &opened, "a-namespace");
        until(cx, &opened, |_| last() == ("k8s.listJobs", chose.clone()));

        press_kind(cx, "CronJobs");
        until(cx, &opened, |_| last().0 == "k8s.listCronJobs");
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        assert_eq!(last(), ("k8s.listCronJobs", chose.clone()));
        assert_eq!(kinds(cx), ["CronJobs"]);
        assert_eq!(chosen(cx, &opened), "Namespaces: a-namespace");
        see(cx, &opened, |window, _| {
            assert_eq!(pod_rows(window).len(), 1);
            let headings = window.within("page").find_all_by_role(Role::ColumnHeader);
            assert!(labels(headings).contains(&"Schedule".to_string()));
        });

        // Another screen and back: the kind the reader left it on.
        let read = asked.lock().unwrap().len();
        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        until(cx, &opened, |_| last().0 == "k8s.listPods");
        // A screen of one kind has nothing to switch between.
        see(cx, &opened, |window, _| {
            assert!(window.try_find("kinds").is_none())
        });
        see(cx, &opened, |window, cx| {
            open_screen(window, "Jobs and CronJobs", cx)
        });
        until(cx, &opened, |_| asked.lock().unwrap().len() == read + 2);
        assert_eq!(last(), ("k8s.listCronJobs", chose.clone()));
        assert_eq!(kinds(cx), ["CronJobs"]);
        press_kind(cx, "Jobs");
        until(cx, &opened, |_| last() == ("k8s.listJobs", chose.clone()));
        assert_eq!(kinds(cx), ["Jobs"]);
    }

    /// The frame remembers the kind a reader left the screen on, so one
    /// that cannot be read must not be where they are left: the other is a
    /// press away, over the failure too.
    #[gpui_kit::test]
    fn a_kind_the_cluster_refuses_leaves_the_other_of_its_screen_a_press_away(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        cx.update(|cx| {
            cx.set_global(backend_listing_kinds(|kind, _| match kind.capability {
                "k8s.listCronJobs" => Err("cronjobs.batch is forbidden".to_string()),
                _ => Ok(one_of(kind)),
            }))
        });
        cx.executor().allow_parking();
        let press_kind = |cx: &mut TestAppContext, title: &str| {
            see(cx, &opened, |window, cx| {
                let tabs = window.within("kinds").find_all_by_role(Role::Tab);
                let tab = tabs.iter().find(|tab| tab.label() == Some(title));
                let at = tab.expect("offered").bounds().center();
                window.pointer_down(at, MouseButton::Left, cx);
                window.pointer_up(at, MouseButton::Left, cx);
            })
        };
        let refused = |window: &mut Window| window.within("page").try_find("retry").is_some();
        see(cx, &opened, |window, cx| {
            open_screen(window, "Jobs and CronJobs", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        press_kind(cx, "CronJobs");
        until(cx, &opened, refused);
        // Away and back: the refusal again, and the way out of it.
        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        see(cx, &opened, |window, cx| {
            open_screen(window, "Jobs and CronJobs", cx)
        });
        until(cx, &opened, refused);
        press_kind(cx, "Jobs");
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        see(cx, &opened, |window, _| assert!(!refused(window)));
    }

    /// Pressed from the keyboard, the switch replaces the list that held
    /// the key. The keyboard stays in the page, on the kind now shown.
    #[gpui_kit::test]
    fn the_keyboard_stays_on_the_switch_when_it_changes_the_kind(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        listing_kinds(cx);
        see(cx, &opened, |window, cx| {
            open_screen(window, "Jobs and CronJobs", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        let focused = |cx: &mut TestAppContext| {
            see(cx, &opened, |window, _| {
                let tabs = window.within("kinds").find_all_by_role(Role::Tab);
                let focused = tabs.into_iter().find(|tab| tab.focused() == Some(true));
                focused.and_then(|tab| tab.label().map(str::to_string))
            })
        };
        let press = |cx: &mut TestAppContext, key: &str| {
            see(cx, &opened, |window, cx| window.press(key, cx));
        };
        for _ in 0..60 {
            press(cx, "tab");
            if focused(cx).is_some() {
                break;
            }
        }
        assert_eq!(focused(cx).as_deref(), Some("Jobs"));
        press(cx, "right");
        press(cx, "enter");
        until(cx, &opened, |window| {
            let headings = window.within("page").find_all_by_role(Role::ColumnHeader);
            labels(headings).contains(&"Schedule".to_string())
        });
        assert_eq!(focused(cx).as_deref(), Some("CronJobs"));
        // The switch is one stop, and the next is in the list under it,
        // not at the top of the window.
        press(cx, "tab");
        assert_eq!(focused(cx), None);
        see(cx, &opened, |window, _| {
            let picker = window.within("list").find_all_by_role(Role::ComboBox);
            assert_eq!(picker[0].focused(), Some(true));
        });
    }

    type Answered = Arc<Mutex<Vec<(&'static str, Value)>>>;

    /// Stand in for the clusters with `answer`, for everything the overview
    /// reads and every list. Gives what was asked.
    fn answering(
        cx: &mut TestAppContext,
        answer: impl Fn(&'static str, &Value) -> Result<Value, String> + Send + Sync + 'static,
    ) -> Answered {
        let asked = Answered::default();
        let record = asked.clone();
        cx.update(|cx| {
            cx.set_global(backend_answering(move |capability, input| {
                record.lock().unwrap().push((capability, input.clone()));
                answer(capability, input)
            }))
        });
        cx.executor().allow_parking();
        asked
    }

    /// What a part of the page with this id is called, once it is there.
    fn called(window: &mut Window, id: &'static str) -> Option<String> {
        let found = window.within("page").try_find(id);
        found.and_then(|found| found.label().map(str::to_string))
    }

    /// Whether the overview has read all it reads.
    fn overview_read(window: &mut Window) -> bool {
        let parts = ["stat-nodes", "stat-pods", "count-services"].map(|id| called(window, id));
        let facts = texts(window).iter().any(|text| text.text() == "Reading");
        !facts
            && parts
                .iter()
                .all(|part| matches!(part, Some(said) if !said.contains("Reading")))
    }

    #[gpui_kit::test]
    fn the_overview_is_of_the_cluster_being_shown_asked_by_its_identity_and_read_again_for_another(
        cx: &mut TestAppContext,
    ) {
        let mut clusters = two();
        clusters[1].pinned_id = Some("srelens-context:/k/config#beta".into());
        let opened = opened_with(cx, Map::new(), Ok(clusters));
        let asked = answering(cx, a_cluster);

        see(cx, &opened, |window, cx| {
            open_screen(window, "Overview", cx)
        });
        until(cx, &opened, overview_read);
        see(cx, &opened, |window, _| {
            assert_eq!(
                called(window, "overview-of").as_deref(),
                Some("beta · kind · v1.36.1")
            );
            assert_eq!(
                called(window, "stat-nodes").as_deref(),
                Some("Nodes: 3, All ready")
            );
            assert_eq!(
                called(window, "stat-pods").as_deref(),
                Some("Pods: 38, 2 not ready")
            );
            assert_eq!(
                called(window, "count-services").as_deref(),
                Some("Services, 21")
            );
            assert_eq!(tabs(window), ["Overview"]);
            assert_eq!(screen(window, "Overview").selected(), Some(true));
        });
        // Seven reads, each of the cluster by its pinned ID.
        let contexts = |asked: &Answered| -> Vec<String> {
            let asked = asked.lock().unwrap();
            let contexts = asked.iter().map(|(_, input)| input["context"].as_str());
            contexts
                .map(|context| context.unwrap().to_string())
                .collect()
        };
        assert_eq!(contexts(&asked), ["srelens-context:/k/config#beta"; 7]);

        // Another cluster is chosen: the overview is read again, of it. It
        // has no pinned ID, so it is asked by name.
        see(cx, &opened, |window, cx| window.click("rail-0", cx));
        until(cx, &opened, |window| {
            overview_read(window)
                && called(window, "overview-of").as_deref() == Some("alpha · kind · v1.36.1")
        });
        assert_eq!(contexts(&asked)[7..], ["alpha"; 7]);
    }

    #[gpui_kit::test]
    fn a_count_on_the_overview_opens_its_list_and_the_keyboard_goes_to_the_list(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        // A cluster whose every list has one row.
        answering(cx, |capability, input| {
            let mut kinds = crate::kinds::KINDS.iter();
            match kinds.find(|kind| kind.capability == capability) {
                Some(kind) if kind.screen != "nodes" => Ok(one_of(kind)),
                _ => a_cluster(capability, input),
            }
        });
        see(cx, &opened, |window, cx| {
            open_screen(window, "Overview", cx)
        });
        until(cx, &opened, overview_read);

        // Tab reaches the count; Enter presses it.
        let press = |cx: &mut TestAppContext, key: &str| {
            see(cx, &opened, |window, cx| window.press(key, cx));
        };
        let on_the_count = |cx: &mut TestAppContext| {
            see(cx, &opened, |window, _| {
                window.find("count-deployments").focused() == Some(true)
            })
        };
        for _ in 0..80 {
            press(cx, "tab");
            if on_the_count(cx) {
                break;
            }
        }
        assert!(on_the_count(cx));
        press(cx, "enter");
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        see(cx, &opened, |window, _| {
            assert_eq!(tabs(window), ["Deployments"]);
            assert_eq!(screen(window, "Deployments").selected(), Some(true));
            assert_eq!(screen(window, "Overview").selected(), Some(false));
            // The row that was pressed is gone with the overview: the
            // keyboard is in the list it opened, not nowhere.
            let focused = window.elements().into_iter();
            let focused: Vec<_> = focused
                .filter(|element| element.try_focused() == Ok(Some(true)))
                .collect();
            let list = gpui_kit::ElementId::from("list");
            assert!(
                focused.iter().any(|element| element.path().contains(&list)),
                "{:?}",
                focused
                    .iter()
                    .map(|element| element.path().to_vec())
                    .collect::<Vec<_>>()
            );
            assert!(window.within("page").try_find("pane-close").is_none());
        });
        // On its table, so an arrow picks a row: the pane about it opens.
        press(cx, "down");
        see(cx, &opened, |window, _| {
            assert!(window.within("page").try_find("pane-close").is_some());
        });
    }

    /// The figures in the frame with the most they can say: a node list cut
    /// at its cap with nearly every node not ready and cordoned, and more
    /// pods than could be described.
    #[gpui_kit::test]
    fn the_overviews_figures_stay_inside_the_page_with_the_most_they_can_say(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        answering(cx, |capability, input| match capability {
            "k8s.listNodes" => {
                let node = |at: usize| json!({ "name": format!("node-{at}"), "status": "NotReady", "unschedulable": true });
                let nodes: Vec<Value> = (0..2000).map(node).collect();
                Ok(json!({ "nodes": nodes, "truncated": true }))
            }
            "k8s.podOverview" => {
                let pod = |at: usize| {
                    json!({ "name": format!("pod-{at}"), "namespace": "checkout",
                    "phase": "Running", "status": "CrashLoopBackOff", "waitingReason": "CrashLoopBackOff", "ready": "0/1" })
                };
                let unsettled: Vec<Value> = (0..200).map(pod).collect();
                Ok(json!({ "total": 123_456, "byNode": [], "truncated": true,
                    "readyRestarts": [], "unsettled": unsettled }))
            }
            _ => a_cluster(capability, input),
        });
        see(cx, &opened, |window, cx| {
            open_screen(window, "Overview", cx)
        });
        until(cx, &opened, overview_read);

        for (wide, tall) in [(1440., 900.), (960., 600.)] {
            cx.simulate_window_resize(opened.0.into(), size(px(wide), px(tall)));
            see(cx, &opened, |window, _| {
                assert_eq!(
                    called(window, "stat-nodes").as_deref(),
                    Some("Nodes: 2000+, At least 2000 not ready, 2000 cordoned")
                );
                assert_eq!(
                    called(window, "stat-pods").as_deref(),
                    Some("Pods: 123456, At least 200 not ready")
                );
                let page = window.find("page").bounds();
                let inside = window.within("page");
                let (nodes, pods) = (
                    inside.find("stat-nodes").bounds(),
                    inside.find("stat-pods").bounds(),
                );
                for tile in [nodes, pods] {
                    assert!(
                        tile.left() >= page.left() && tile.right() <= page.right(),
                        "{wide}: {tile:?} outside {page:?}"
                    );
                }
                assert!(nodes.right() <= pods.left(), "{wide}: {nodes:?} {pods:?}");
                // What a figure says is on one line inside its own tile.
                let figures = gpui_kit::ElementId::from("figures");
                let said = texts(window);
                let said: Vec<_> = said
                    .iter()
                    .filter(|text| text.path().contains(&figures))
                    .collect();
                let held = |tile: Bounds<Pixels>, text: &str| {
                    let one = said.iter().find(|said| said.text() == text);
                    let one = one
                        .unwrap_or_else(|| panic!("{wide}: no {text:?}"))
                        .bounds();
                    assert!(
                        one.left() >= tile.left() && one.right() <= tile.right(),
                        "{wide}: {text:?} at {one:?} outside {tile:?}"
                    );
                    // The design's five tiles are a fifth of the row each:
                    // the most a figure can say wraps in its own, and no
                    // further than three lines where there is room.
                    assert!(
                        wide < 1440. || one.size.height <= px(60.),
                        "{wide}: {text:?} wraps: {one:?}"
                    );
                };
                held(nodes, "At least 2000 not ready, 2000 cordoned");
                held(nodes, "2000+");
                held(pods, "At least 200 not ready");
                held(pods, "123456");
            });
        }
    }

    /// The overview in the frame, at the window the app opens with and at
    /// the smallest it allows, with the longest of what it can say above its
    /// parts: a long cluster name beside the heading, and every part
    /// refused, each for its own long reason.
    #[gpui_kit::test]
    fn the_overview_keeps_what_it_says_inside_the_page_and_scrolls_to_what_does_not_fit(
        cx: &mut TestAppContext,
    ) {
        const NAME: &str =
            "arn:aws:eks:eu-central-1:000000000000:cluster/payments-production-blue-a-very-long-name";
        const REFUSAL: &str = "is forbidden: User \"system:serviceaccount:payments:overview-viewer\" cannot list resource at the cluster scope: RBAC: clusterrole.rbac.authorization.k8s.io \"view-everything\" not found";
        let mut long = cluster("/k/config", NAME);
        long.is_current = true;
        let opened = opened_with(cx, Map::new(), Ok(vec![long]));
        answering(cx, |capability, _| Err(format!("{capability} {REFUSAL}")));
        see(cx, &opened, |window, cx| {
            open_screen(window, "Overview", cx)
        });
        until(cx, &opened, overview_read);

        for (wide, tall) in [(1440., 900.), (960., 600.)] {
            cx.simulate_window_resize(opened.0.into(), size(px(wide), px(tall)));
            see(cx, &opened, |window, cx| {
                let page = window.find("page").bounds();
                let inside = window.within("page");
                // The head: all of it in the page, the name cut to fit
                // between the heading and Refresh, and still said whole.
                let (of, refresh) = (inside.find("overview-of"), inside.find("refresh"));
                assert_eq!(of.label(), Some(NAME));
                for one in [of.bounds(), refresh.bounds()] {
                    assert!(
                        one.left() >= page.left()
                            && one.right() <= page.right()
                            && one.top() >= page.top()
                            && one.bottom() <= page.bottom(),
                        "{wide}: {one:?} outside {page:?}"
                    );
                }
                assert!(of.bounds().right() <= refresh.bounds().left());
                assert_eq!(of.bounds().size.height, px(20.));
                // Each part's own reason, none wider than the page.
                for at in 0..7 {
                    let id: &'static str = format!("unread-{at}-reason").leak();
                    let why = inside.find(id).bounds();
                    assert!(
                        why.left() >= page.left() && why.right() <= page.right(),
                        "{wide}: {why:?} outside {page:?}"
                    );
                }
                assert!(inside.try_find("unread-7").is_none());
                let tile = inside.find("stat-pods").bounds();
                assert!(tile.left() >= page.left() && tile.right() <= page.right());

                // Five reasons are more than the page is tall: the last row
                // is below it, and the wheel brings it in.
                let last =
                    |window: &mut Window| window.within("page").find("count-services").bounds();
                assert!(
                    last(window).bottom() > page.bottom(),
                    "{wide}: {:?}",
                    last(window)
                );
                window.scroll(
                    "unread-0",
                    ScrollDelta::Pixels(point(px(0.), px(-4000.))),
                    cx,
                );
                window.render_frame(cx);
                let row = last(window);
                assert!(
                    row.bottom() <= page.bottom() && row.top() >= page.top(),
                    "{wide}: {row:?} outside {page:?}"
                );
                assert!(row.left() >= page.left() && row.right() <= page.right());
                // The head stays where it was.
                assert_eq!(
                    window.within("page").find("refresh").bounds(),
                    refresh.bounds()
                );
                window.scroll(
                    "count-services",
                    ScrollDelta::Pixels(point(px(0.), px(4000.))),
                    cx,
                );
            });
        }
    }

    /// Press the tab a screen reader calls `label`.
    fn press_tab(window: &mut Window, label: &str, cx: &mut App) {
        let tabs = window.within("tab-strip").find_all_by_role(Role::Tab);
        let tab = tabs.iter().find(|tab| tab.label() == Some(label));
        let at = tab.expect("a tab of that name").bounds().center();
        window.pointer_down(at, MouseButton::Left, cx);
        window.pointer_up(at, MouseButton::Left, cx);
    }

    /// The design's strip of tabs: 38 tall, each tab a pill (the kit's 24,
    /// the nearest it has to the design's 28) set in
    /// from the strip's edge, and not a row of folder tabs edge to edge.
    #[gpui_kit::test]
    fn the_tabs_are_the_designs_pills(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, cx| window.click("new-tab", cx));
        see(cx, &opened, |window, _| {
            let strip = window.find("tabs").bounds();
            assert_eq!(strip.size.height, px(38.));
            let tabs = window.within("tab-strip").find_all_by_role(Role::Tab);
            assert_eq!(tabs.len(), 2);
            for tab in &tabs {
                let tab = tab.bounds();
                assert_eq!(tab.size.height, px(24.), "{tab:?}");
                assert!((tab.center().y - strip.center().y).abs() <= px(1.));
            }
            assert!(tabs[0].bounds().left() >= strip.left() + px(8.));
        });
    }

    /// The tab shown, as a screen reader says it.
    fn shown_tab(window: &mut Window) -> Vec<String> {
        let tabs = window.within("tab-strip").find_all_by_role(Role::Tab);
        let shown = tabs.into_iter().filter(|tab| tab.selected() == Some(true));
        labels(shown.collect())
    }

    /// A page is left open, not left: a reader looks at something else in a
    /// tab of its own and comes back to the rows they had, which are not
    /// read from the cluster a second time.
    #[gpui_kit::test]
    fn a_new_tab_opens_beside_the_page_which_is_there_to_come_back_to(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked = a_worker_writing(cx, "ledger-worker-7f88", String::new());
        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        let read = asked.lock().unwrap().len();
        see(cx, &opened, |window, _| {
            assert_eq!(tabs(window), ["Pods"]);
            // The only tab is not one to close: the window always has a page.
            assert!(window.try_find("close-tab-0").is_none());
        });

        see(cx, &opened, |window, cx| window.click("new-tab", cx));
        see(cx, &opened, |window, _| {
            assert_eq!(tabs(window), ["Pods", "Home"]);
            assert_eq!(shown_tab(window), ["Home"]);
            assert_eq!(screen(window, "Pods").selected(), Some(false));
            assert!(pod_rows(window).is_empty());
        });
        // What is opened now is opened in the new tab.
        see(cx, &opened, |window, cx| open_screen(window, "Nodes", cx));
        see(cx, &opened, |window, _| {
            assert_eq!(tabs(window), ["Pods", "Nodes"])
        });

        see(cx, &opened, |window, cx| press_tab(window, "Pods", cx));
        see(cx, &opened, |window, _| {
            assert_eq!(shown_tab(window), ["Pods"]);
            assert_eq!(screen(window, "Pods").selected(), Some(true));
            assert!(!pod_rows(window).is_empty());
        });
        let pods = |asked: &Answered| {
            let asked = asked.lock().unwrap();
            asked
                .iter()
                .filter(|(one, _)| *one == "k8s.listPods")
                .count()
        };
        assert_eq!(pods(&asked), 1, "coming back read the pods again");
        assert!(
            asked.lock().unwrap().len() > read,
            "the other tab read nothing"
        );

        // Closing the tab shown shows the one beside it.
        see(cx, &opened, |window, cx| window.click("close-tab-0", cx));
        see(cx, &opened, |window, _| {
            assert_eq!(tabs(window), ["Nodes"]);
            assert_eq!(shown_tab(window), ["Nodes"]);
            assert_eq!(screen(window, "Nodes").selected(), Some(true));
            assert!(window.try_find("close-tab-0").is_none());
        });
    }

    /// Everything the navigation and the rail lead to is one search away
    /// from the title bar, whichever group is closed.
    #[gpui_kit::test]
    fn go_to_anything_in_the_title_bar_opens_a_screen_or_a_cluster_by_name(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let _asked = answering(cx, a_cluster);
        let press = |cx: &mut TestAppContext, label: Option<&str>| {
            see(cx, &opened, |window, cx| {
                let at = match label {
                    Some(label) => window.find_by_label(label),
                    None => window
                        .within("go-to")
                        .find_all_by_role(Role::ComboBox)
                        .remove(0),
                }
                .bounds()
                .center();
                window.pointer_down(at, MouseButton::Left, cx);
                window.pointer_up(at, MouseButton::Left, cx);
            });
        };
        let offered = |cx: &mut TestAppContext, typed: &str| {
            see(cx, &opened, |window, cx| window.input(typed, cx));
            see(cx, &opened, |window, _| {
                labels(window.find_all_by_role(Role::ListItem))
            })
        };
        press(cx, None);
        // A screen of a group that is closed in the navigation.
        assert_eq!(offered(cx, "servi"), ["Services", "ServiceAccounts"]);
        press(cx, Some("Services"));
        see(cx, &opened, |window, _| {
            assert_eq!(tabs(window), ["Services"])
        });

        press(cx, None);
        assert_eq!(offered(cx, "alph"), ["Cluster alpha"]);
        press(cx, Some("Cluster alpha"));
        see(cx, &opened, |window, _| {
            assert_eq!(window.find("rail-0").selected(), Some(true));
            // The screen stays: it is the other cluster's services now.
            assert_eq!(tabs(window), ["Services"]);
        });
    }

    /// The title bar's way to what is wrong, from any screen.
    #[gpui_kit::test]
    fn problems_in_the_title_bar_opens_the_problems_of_the_cluster_shown(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let _asked = answering(cx, a_cluster);
        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        see(cx, &opened, |window, cx| {
            assert_eq!(window.find("title-problems").label(), Some("Problems"));
            window.click("title-problems", cx);
        });
        see(cx, &opened, |window, _| {
            assert_eq!(tabs(window), ["Problems"]);
            assert_eq!(screen(window, "Problems").selected(), Some(true));
        });
    }

    /// A reader who knows the kind's name need not know its group, nor
    /// open it: typing narrows the navigation to the screens so named.
    #[gpui_kit::test]
    fn filter_kinds_narrows_the_navigation_to_the_screens_named_in_any_group(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        see(cx, &opened, |window, cx| {
            // Network is closed: its screens are not in the navigation.
            assert!(!screens(window).contains(&"Services".to_string()));
            assert_eq!(window.find("nav-filter").label(), Some("Filter kinds"));
            window.click("nav-filter", cx);
            window.input("serv", cx);
        });
        see(cx, &opened, |window, _| {
            assert_eq!(screens(window), ["Services", "ServiceAccounts"]);
            assert_eq!(
                headings(window),
                ["Network, open", "Access control, open"],
                "only the groups that hold one, open whatever they were"
            );
        });
        // What is typed is matched whatever its case, and a name no screen
        // has leaves nothing, said as that.
        see(cx, &opened, |window, cx| window.input("XYZ", cx));
        see(cx, &opened, |window, _| {
            assert!(screens(window).is_empty());
            assert_eq!(
                window.find("nav-none").label(),
                Some("No screen is named \"servXYZ\".")
            );
        });
    }

    /// Each tab is of the cluster it was opened on: the rail follows the tab.
    #[gpui_kit::test]
    fn a_tab_keeps_the_cluster_it_was_opened_on(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let _asked = answering(cx, a_cluster);
        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        see(cx, &opened, |window, cx| window.click("new-tab", cx));
        see(cx, &opened, |window, cx| window.click("rail-0", cx));
        see(cx, &opened, |window, _| {
            assert_eq!(window.find("rail-0").selected(), Some(true));
        });
        see(cx, &opened, |window, cx| press_tab(window, "Pods", cx));
        see(cx, &opened, |window, _| {
            assert_eq!(window.find("rail-1").selected(), Some(true));
            assert_eq!(window.find("rail-0").selected(), Some(false));
        });
    }

    /// The switch between kinds is one more row above the table: in the
    /// frame, at the window the app opens with and at the smallest it
    /// allows, it is in the page, and going from one kind to the other
    /// moves nothing above the table.
    #[gpui_kit::test]
    fn the_switch_between_kinds_fits_the_page_and_moves_nothing_when_it_is_pressed(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        listing_kinds(cx);
        see(cx, &opened, |window, cx| {
            open_screen(window, "Jobs and CronJobs", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        let shown = |window: &mut Window| {
            let tabs = window.within("kinds").find_all_by_role(Role::Tab);
            let shown = tabs.into_iter().filter(|tab| tab.selected() == Some(true));
            labels(shown.collect())
        };
        for (wide, tall) in [(1440., 900.), (960., 600.)] {
            cx.simulate_window_resize(opened.0.into(), size(px(wide), px(tall)));
            let mut above = Vec::new();
            for kind in ["CronJobs", "Jobs"] {
                see(cx, &opened, |window, cx| {
                    let tabs = window.within("kinds").find_all_by_role(Role::Tab);
                    let tab = tabs.iter().find(|tab| tab.label() == Some(kind));
                    let at = tab.expect("offered").bounds().center();
                    window.pointer_down(at, MouseButton::Left, cx);
                    window.pointer_up(at, MouseButton::Left, cx);
                });
                until(cx, &opened, |window| {
                    shown(window) == [kind] && !pod_rows(window).is_empty()
                });
                above.push(see(cx, &opened, |window, _| {
                    let page = window.find("page").bounds();
                    let tabs = window.within("kinds").find_all_by_role(Role::Tab);
                    let inside = window.within("list");
                    let mut above = vec![
                        inside.find_all_by_role(Role::ComboBox).remove(0).bounds(),
                        inside.find("refresh").bounds(),
                        inside.find("filter").bounds(),
                    ];
                    above.extend(tabs.iter().map(|tab| tab.bounds()));
                    for one in &above {
                        assert!(
                            one.left() >= page.left() && one.right() <= page.right(),
                            "{wide} {kind}: {one:?} outside {page:?}"
                        );
                    }
                    let headings = inside.find_all_by_role(Role::ColumnHeader);
                    let last = headings.last().unwrap();
                    if wide > 1000. {
                        // No column of either kind is off to the side in
                        // the window the app opens with. In the smallest
                        // the table scrolls sideways.
                        assert_eq!(last.label(), Some("Age"));
                        assert!(
                            last.bounds().right() <= page.right(),
                            "{kind}: {:?} {page:?}",
                            last.bounds()
                        );
                    }
                    // And where the table starts.
                    (above, headings[0].bounds().origin)
                }));
            }
            assert_eq!(above[0], above[1], "{wide}");
        }
    }

    /// Events have the most to say above their table and the widest row:
    /// a read that was cut short, in the frame, at the window the app opens
    /// with and at the smallest it allows.
    #[gpui_kit::test]
    fn events_keep_what_is_above_the_table_in_the_page_and_their_columns_in_view(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        cx.update(|cx| {
            cx.set_global(backend_listing_kinds(|kind, _| match kind.screen {
                "events" => Ok(json!({
                    "events": [event("BackOff", "Warning", "20s", "2026-12-31T09:59:40Z")],
                    "truncated": true,
                })),
                _ => Ok(one_of(kind)),
            }))
        });
        cx.executor().allow_parking();
        see(cx, &opened, |window, cx| open_screen(window, "Events", cx));
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        for (wide, tall) in [(1440., 900.), (960., 600.)] {
            cx.simulate_window_resize(opened.0.into(), size(px(wide), px(tall)));
            see(cx, &opened, |window, _| {
                let page = window.find("page").bounds();
                let inside = window.within("page");
                let picker = inside.find_all_by_role(Role::ComboBox).remove(0).bounds();
                let above = [
                    inside.find("list-count").bounds(),
                    picker,
                    inside.find("refresh").bounds(),
                    inside.find("filter").bounds(),
                    inside.find("list-cut").bounds(),
                ];
                for one in above {
                    assert!(
                        one.left() >= page.left() && one.right() <= page.right(),
                        "{wide}: {one:?} outside {page:?}"
                    );
                }
                // The count is not drawn under the picker.
                assert!(
                    above[0].right() <= picker.left(),
                    "{wide}: {:?} {picker:?}",
                    above[0]
                );
                // That the read was cut is said on one line.
                assert!(above[4].size.height <= px(32.), "{wide}: {:?}", above[4]);
                if wide > 1000. {
                    // At the window the app opens with, no column is off to
                    // the side: when it was last seen is the last of them.
                    let headings = inside.find_all_by_role(Role::ColumnHeader);
                    let last = headings.last().unwrap();
                    assert_eq!(last.label(), Some("Last seen"));
                    assert!(
                        last.bounds().right() <= page.right(),
                        "{:?} {page:?}",
                        last.bounds()
                    );
                }
            });
        }
    }

    /// A cluster with two pods and one Secret with the longest of names,
    /// where any manifest is `yaml`.
    fn a_cluster_with_manifests(cx: &mut TestAppContext, yaml: String) -> Answered {
        let pod = |namespace: &str, name: &str| {
            json!({
                "name": name, "namespace": namespace, "phase": "Running", "status": "Running",
                "ready": "1/1", "restarts": 0, "age": "3d",
            })
        };
        answering(cx, move |capability, input| match capability {
            "k8s.listPods" => Ok(json!({ "pods": [
                pod("checkout", "cart-5d4f"), pod("payments", "ledger-worker-7f88"),
            ] })),
            "k8s.listSecrets" => Ok(json!({ "secrets": [{
                "name": LONG_NAME, "namespace": "payments", "type": "Opaque", "keys": 2, "age": "3d",
            }] })),
            "k8s.getManifest" => Ok(json!({ "yaml": yaml })),
            _ => a_cluster(capability, input),
        })
    }

    const LONG_NAME: &str =
        "ledger-reconciliation-worker-database-credentials-for-the-reporting-replica-7f88d9c5b6";

    /// Pick the last row of the list and press `button` in its pane.
    fn press_in_its_pane(cx: &mut TestAppContext, opened: &Opened, button: &'static str) {
        until(cx, opened, |window| !pod_rows(window).is_empty());
        see(cx, opened, |window, cx| {
            let rows = window.within("page").find_all_by_role(Role::Row);
            let mut named = rows
                .iter()
                .filter(|row| row.label().is_some_and(|l| !l.is_empty()));
            let at = named.next_back().unwrap().bounds().center();
            window.pointer_down(at, MouseButton::Left, cx);
            window.pointer_up(at, MouseButton::Left, cx);
        });
        see(cx, opened, |window, cx| window.click(button, cx));
    }

    fn how_often(asked: &Answered, capability: &str) -> usize {
        let asked = asked.lock().unwrap();
        asked.iter().filter(|(one, _)| *one == capability).count()
    }

    #[gpui_kit::test]
    fn yaml_in_a_pane_shows_the_manifest_in_place_of_the_list_and_back_returns_to_the_list_as_it_was(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked = a_cluster_with_manifests(cx, "kind: Pod\nmetadata:\n  name: ledger\n".into());
        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        until(cx, &opened, |window| pod_rows(window).len() == 2);
        see(cx, &opened, |window, cx| {
            window.click("filter", cx);
            window.input("ledger", cx);
        });
        until(cx, &opened, |window| pod_rows(window).len() == 1);
        press_in_its_pane(cx, &opened, "pane-yaml");
        until(cx, &opened, |window| window.try_find("yaml").is_some());
        see(cx, &opened, |window, _| {
            assert_eq!(called(window, "yaml").as_deref(), Some("Manifest, 3 lines"));
            assert_eq!(
                called(window, "yaml-name").as_deref(),
                Some("ledger-worker-7f88")
            );
            assert_eq!(
                called(window, "yaml-of").as_deref(),
                Some("Pod · payments · beta")
            );
            // In place of the list, on the screen it was opened from.
            assert!(pod_rows(window).is_empty());
            assert_eq!(screen(window, "Pods").selected(), Some(true));
            // The button pressed went with the list: the keyboard is on
            // the manifest it opened.
            assert_eq!(window.find("yaml").focused(), Some(true));
        });
        {
            let asked = asked.lock().unwrap();
            let of = |capability: &str| {
                let mut asked = asked.iter().filter(|(one, _)| *one == capability);
                asked.next().map(|(_, input)| input.clone()).unwrap()
            };
            // Of the cluster the list was read from, by what that was asked.
            let (listed, manifest) = (of("k8s.listPods"), of("k8s.getManifest"));
            assert_eq!(manifest["context"], listed["context"]);
            assert_eq!(
                (&manifest["kind"], &manifest["namespace"], &manifest["name"]),
                (
                    &json!("Pod"),
                    &json!("payments"),
                    &json!("ledger-worker-7f88")
                )
            );
        }

        // Back: the list as it was left, not read again, with the keyboard.
        see(cx, &opened, |window, cx| window.click("yaml-back", cx));
        see(cx, &opened, |window, _| {
            assert!(window.try_find("yaml").is_none());
            assert_eq!(pod_rows(window).len(), 1);
            assert!(window.try_find("peek").is_some());
            let focused = window.elements().into_iter();
            let mut focused = focused.filter(|element| element.try_focused() == Ok(Some(true)));
            let list = gpui_kit::ElementId::from("list");
            assert!(
                focused.any(|element| element.path().contains(&list)),
                "the keyboard is nowhere in the list"
            );
        });
        assert_eq!(how_often(&asked, "k8s.listPods"), 1);
    }

    /// One cluster's manifest under another's mark, or a manifest under a
    /// screen it is not of, would be read as what it is not.
    #[gpui_kit::test]
    fn a_manifest_goes_when_the_reader_turns_to_another_cluster_or_screen(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        a_cluster_with_manifests(cx, "kind: Pod\n".into());
        let open_one = |cx: &mut TestAppContext| {
            press_in_its_pane(cx, &opened, "pane-yaml");
            until(cx, &opened, |window| window.try_find("yaml").is_some());
        };
        let gone = |cx: &mut TestAppContext| {
            until(cx, &opened, |window| !pod_rows(window).is_empty());
            see(cx, &opened, |window, _| {
                assert!(window.try_find("yaml").is_none())
            });
        };
        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        open_one(cx);
        // Another cluster, and back to the first: its list, not the manifest.
        see(cx, &opened, |window, cx| window.click("rail-0", cx));
        gone(cx);
        see(cx, &opened, |window, cx| window.click("rail-1", cx));
        gone(cx);
        // Another screen.
        open_one(cx);
        see(cx, &opened, |window, cx| open_screen(window, "Secrets", cx));
        gone(cx);
        // The same screen, asked for again from the navigation.
        open_one(cx);
        see(cx, &opened, |window, cx| open_screen(window, "Secrets", cx));
        gone(cx);
    }

    /// A manifest in the frame with the worst it can hold: the longest of
    /// names, the note about a Secret, twenty thousand lines and one of
    /// them unbroken and thousands of characters long.
    #[gpui_kit::test]
    fn a_manifest_stays_inside_the_page_whatever_it_is_of(cx: &mut TestAppContext) {
        let mut yaml = format!(
            "apiVersion: v1\nkind: Secret\ndata:\n  key: {}\n",
            "x".repeat(5000)
        );
        for at in 0..20_000 {
            yaml.push_str(&format!("  key-{at}: ''\n"));
        }
        let opened = opened_with(cx, Map::new(), Ok(two()));
        a_cluster_with_manifests(cx, yaml);
        see(cx, &opened, |window, cx| open_screen(window, "Secrets", cx));
        press_in_its_pane(cx, &opened, "pane-yaml");
        until(cx, &opened, |window| window.try_find("yaml").is_some());

        for (wide, tall) in [(1440., 900.), (960., 600.)] {
            cx.simulate_window_resize(opened.0.into(), size(px(wide), px(tall)));
            see(cx, &opened, |window, _| {
                let page = window.find("page").bounds();
                let inside = window.within("page");
                let (back, name, of, refresh, note, yaml) = (
                    inside.find("yaml-back").bounds(),
                    inside.find("yaml-name").bounds(),
                    inside.find("yaml-of").bounds(),
                    inside.find("refresh").bounds(),
                    inside.find("yaml-note").bounds(),
                    inside.find("yaml").bounds(),
                );
                for one in [back, name, of, refresh, note, yaml] {
                    assert!(
                        one.left() >= page.left() && one.right() <= page.right(),
                        "{wide}: {one:?} outside {page:?}"
                    );
                }
                // One row: back, whose it is, and refresh, none over another.
                assert!(back.right() <= name.left(), "{wide}: {back:?} {name:?}");
                assert!(name.right() <= of.left(), "{wide}: {name:?} {of:?}");
                assert!(of.right() <= refresh.left(), "{wide}: {of:?} {refresh:?}");
                assert!(name.size.width > px(100.), "{wide}: {name:?}");
                assert!(name.size.height <= px(32.) && of.size.height <= px(32.));
                assert!(note.top() >= back.bottom() && note.bottom() <= yaml.top());
                // The manifest is the rest of the page, to its foot.
                assert!(
                    page.bottom() - yaml.bottom() < px(2.),
                    "{wide}: {yaml:?} {page:?}"
                );
                assert!(yaml.bottom() <= page.bottom(), "{wide}: {yaml:?} {page:?}");
                assert!(yaml.size.height > px(300.), "{wide}: {yaml:?}");
                // Its lines are inside it, and few of the thousands are drawn.
                let said = texts(window);
                assert!(said.len() < 400, "{} texts drawn", said.len());
                let top = said.iter().find(|one| one.text() == "apiVersion: v1");
                let top = top.expect("starts at its top").bounds();
                assert!(top.left() >= yaml.left() && top.right() <= yaml.right());
            });
        }
    }

    /// A cluster with two subjects, where what one is granted is what
    /// `granted` says of its name.
    fn a_cluster_with_subjects(
        cx: &mut TestAppContext,
        long: &'static str,
        granted: impl Fn(&str) -> Value + Send + Sync + 'static,
    ) -> Answered {
        answering(cx, move |capability, input| match capability {
            "k8s.rbacSubjects" => Ok(json!({ "unread": [], "subjects": [
                { "kind": "User", "name": long, "namespace": null },
                { "kind": "ServiceAccount", "name": "builder", "namespace": "payments" },
            ] })),
            "k8s.subjectAccess" => Ok(granted(input["name"].as_str().unwrap())),
            _ => a_cluster(capability, input),
        })
    }

    /// One binding that lets its subject do `verb` to pods.
    fn may(verb: &str) -> Value {
        json!({
            "grants": [{
                "kind": "ClusterRoleBinding", "name": "view-all", "namespace": null,
                "roleKind": "ClusterRole", "roleName": "view", "roleState": "found", "matched": [],
            }],
            "permissions": [{
                "namespace": null, "group": "", "resource": "pods", "resourceNames": [],
                "url": null, "verbs": [{ "verb": verb, "grants": [0] }],
            }],
            "unread": [],
        })
    }

    /// The navigation keeps the access screens in a group that starts shut.
    fn open_the_access_explorer(cx: &mut TestAppContext, opened: &Opened) {
        see(cx, opened, |window, cx| {
            open_screen(window, "Access control, 5 kinds, closed", cx)
        });
        see(cx, opened, |window, cx| {
            open_screen(window, "Access explorer", cx)
        });
        until(cx, opened, |window| pod_rows(window).len() == 2);
    }

    /// The design's subject picker: from one subject's page to another's
    /// without going back to the list.
    #[gpui_kit::test]
    fn another_subject_is_chosen_from_the_page_of_one(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked = a_cluster_with_subjects(cx, "alice", |name| match name {
            "alice" => may("list"),
            _ => may("get"),
        });
        open_the_access_explorer(cx, &opened);
        press_in_its_pane(cx, &opened, "pane-access");
        until(cx, &opened, |window| {
            called(window, "access-name").as_deref() == Some("builder")
        });
        let press = |cx: &mut TestAppContext, label: Option<&str>| {
            see(cx, &opened, |window, cx| {
                let at = match label {
                    Some(label) => window.find_by_label(label),
                    None => {
                        let picker = window.within("access-subject");
                        picker.find_all_by_role(Role::ComboBox).remove(0)
                    }
                }
                .bounds()
                .center();
                window.pointer_down(at, MouseButton::Left, cx);
                window.pointer_up(at, MouseButton::Left, cx);
            });
        };
        see(cx, &opened, |window, _| {
            assert_eq!(window.find("access-subject").label(), Some("Subject"));
        });
        press(cx, None);
        // Every subject the list read, each told from any other of its name.
        see(cx, &opened, |window, _| {
            assert_eq!(
                labels(window.find_all_by_role(Role::ListItem)),
                ["alice · User", "payments/builder · ServiceAccount"]
            );
        });
        press(cx, Some("alice · User"));
        until(cx, &opened, |window| {
            pod_rows(window) == ["pods, Whole cluster, —, —, list, —, —, —, —, —, ClusterRole view"]
        });
        see(cx, &opened, |window, _| {
            assert_eq!(called(window, "access-name").as_deref(), Some("alice"));
        });
        // Asked of the cluster the subjects were read from, which were not
        // read again.
        {
            let asked = asked.lock().unwrap();
            let mut access = asked.iter().filter(|(one, _)| *one == "k8s.subjectAccess");
            let (first, second) = (&access.next().unwrap().1, &access.next().unwrap().1);
            assert_eq!(
                *second,
                json!({
                    "context": first["context"], "kind": "User", "name": "alice",
                })
            );
        }
        assert_eq!(how_often(&asked, "k8s.rbacSubjects"), 1);
        // And from there too, and back to the list as it was.
        press(cx, None);
        press(cx, Some("payments/builder · ServiceAccount"));
        until(cx, &opened, |window| {
            called(window, "access-name").as_deref() == Some("builder")
        });
        see(cx, &opened, |window, cx| window.click("access-back", cx));
        see(cx, &opened, |window, _| {
            assert_eq!(pod_rows(window).len(), 2)
        });
        assert_eq!(how_often(&asked, "k8s.rbacSubjects"), 1);
    }

    #[gpui_kit::test]
    fn permissions_in_a_subjects_pane_shows_what_it_is_granted_in_place_of_the_list_and_back_returns(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked = a_cluster_with_subjects(cx, "alice", |_| may("get"));
        open_the_access_explorer(cx, &opened);
        // The account is the last row.
        press_in_its_pane(cx, &opened, "pane-access");
        until(cx, &opened, |window| {
            pod_rows(window) == ["pods, Whole cluster, —, get, —, —, —, —, —, —, ClusterRole view"]
        });
        see(cx, &opened, |window, _| {
            assert_eq!(called(window, "access-name").as_deref(), Some("builder"));
            assert_eq!(
                called(window, "access-of").as_deref(),
                Some("ServiceAccount · payments · beta")
            );
            // In place of the list, on the screen it was opened from, with
            // the keyboard: the button pressed went with the list.
            assert_eq!(screen(window, "Access explorer").selected(), Some(true));
            let focused = window.elements().into_iter();
            let mut focused = focused.filter(|element| element.try_focused() == Ok(Some(true)));
            let list = gpui_kit::ElementId::from("list");
            assert!(
                focused.any(|element| element.path().contains(&list)),
                "the keyboard is nowhere in the permissions"
            );
        });
        {
            let asked = asked.lock().unwrap();
            let of = |capability: &str| {
                let mut asked = asked.iter().filter(|(one, _)| *one == capability);
                asked.next().map(|(_, input)| input.clone()).unwrap()
            };
            // Of the cluster the subjects were read from, by what that was
            // asked.
            let (listed, access) = (of("k8s.rbacSubjects"), of("k8s.subjectAccess"));
            assert_eq!(
                access,
                json!({
                    "context": listed["context"], "kind": "ServiceAccount",
                    "namespace": "payments", "name": "builder",
                })
            );
        }

        // Back: the subjects as they were left, not read again.
        see(cx, &opened, |window, cx| window.click("access-back", cx));
        see(cx, &opened, |window, _| {
            assert!(window.within("page").try_find("access-name").is_none());
            assert_eq!(pod_rows(window).len(), 2);
            assert!(window.try_find("peek").is_some());
        });
        assert_eq!(how_often(&asked, "k8s.rbacSubjects"), 1);
        assert_eq!(how_often(&asked, "k8s.subjectAccess"), 1);

        // And it goes with the cluster it is of, as a manifest does.
        see(cx, &opened, |window, cx| window.click("pane-access", cx));
        until(cx, &opened, |window| {
            called(window, "access-name").is_some()
        });
        see(cx, &opened, |window, cx| window.click("rail-0", cx));
        until(cx, &opened, |window| pod_rows(window).len() == 2);
        see(cx, &opened, |window, _| {
            assert!(called(window, "access-name").is_none())
        });
    }

    /// What one subject may do, under another's name, is the worst this
    /// page could say. An answer still on its way when the reader turns to
    /// somebody else has nowhere to land.
    #[gpui_kit::test]
    fn an_answer_about_one_subject_is_never_shown_under_another(cx: &mut TestAppContext) {
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let held = gate.clone();
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked = a_cluster_with_subjects(cx, "alice", move |name| {
            if name == "builder" {
                // Held back until the reader has moved on.
                let (open, turned) = &*held;
                let wait = Duration::from_secs(20);
                let open = open.lock().unwrap();
                drop(
                    turned
                        .wait_timeout_while(open, wait, |open| !*open)
                        .unwrap(),
                );
                return may("delete");
            }
            may("get")
        });
        open_the_access_explorer(cx, &opened);
        press_in_its_pane(cx, &opened, "pane-access");
        until(cx, &opened, |window| {
            called(window, "access-name").is_some()
        });
        until(cx, &opened, |_| how_often(&asked, "k8s.subjectAccess") == 1);
        // Back, and to alice, while the account's answer is on its way.
        see(cx, &opened, |window, cx| window.click("access-back", cx));
        see(cx, &opened, |window, cx| {
            let rows = window.within("page").find_all_by_role(Role::Row);
            let alice = rows
                .iter()
                .find(|row| row.label() == Some("alice, User, —"));
            let at = alice.expect("listed").bounds().center();
            window.pointer_down(at, MouseButton::Left, cx);
            window.pointer_up(at, MouseButton::Left, cx);
        });
        see(cx, &opened, |window, cx| window.click("pane-access", cx));
        let hers = ["pods, Whole cluster, —, get, —, —, —, —, —, —, ClusterRole view"];
        until(cx, &opened, |window| pod_rows(window) == hers);
        // The account's answer arrives now.
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        for _ in 0..30 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        see(cx, &opened, |window, _| {
            assert_eq!(called(window, "access-name").as_deref(), Some("alice"));
            assert_eq!(pod_rows(window), hers);
        });
    }

    /// A subject's answer in the frame with the worst it can hold: a name
    /// as long as a ServiceAccount's user name, the note a user is given,
    /// several things unread, and hundreds of permissions with long groups,
    /// many verbs and named objects.
    #[gpui_kit::test]
    fn what_a_subject_is_granted_stays_inside_the_page_whatever_it_holds(cx: &mut TestAppContext) {
        const LONG: &str = "system:serviceaccount:ledger-reconciliation-and-reporting:ledger-reconciliation-worker-for-the-reporting-replica";
        let opened = opened_with(cx, Map::new(), Ok(two()));
        a_cluster_with_subjects(cx, LONG, |_| {
            let verbs = [
                "get",
                "list",
                "watch",
                "create",
                "update",
                "patch",
                "delete",
                "deletecollection",
                "impersonate",
            ];
            let verbs: Vec<Value> = verbs
                .iter()
                .map(|verb| json!({ "verb": verb, "grants": [0] }))
                .collect();
            let permission = |at: usize| {
                json!({
                    "namespace": "ledger-reconciliation-and-reporting",
                    "group": "reconciliation.ledger.reporting.example.internal",
                    "resource": format!("ledgerreconciliationreportingschedules-{at}/status"),
                    "resourceNames": ["the-first-of-the-named-objects", "the-second-of-the-named-objects"],
                    "url": null, "verbs": verbs,
                })
            };
            let mut answer = may("get");
            answer["permissions"] = (0..300).map(permission).collect();
            answer["unread"] = json!([
                { "kind": "Role", "reason": "roles.rbac.authorization.k8s.io is forbidden: User \"dev\" cannot list resource \"roles\" in API group \"rbac.authorization.k8s.io\" at the cluster scope", "namespaces": ["payments", "batch", "checkout"] },
                { "kind": "ClusterRoleBinding", "reason": "the cluster did not answer in time", "namespaces": [] },
                { "kind": "RoleBinding", "reason": "rolebindings is forbidden", "namespaces": [] },
            ]);
            answer
        });
        open_the_access_explorer(cx, &opened);
        see(cx, &opened, |window, cx| {
            window.click("filter", cx);
            window.input("system:", cx);
        });
        until(cx, &opened, |window| pod_rows(window).len() == 1);
        press_in_its_pane(cx, &opened, "pane-access");
        until(cx, &opened, |window| called(window, "list-count").is_some());

        for (wide, tall) in [(1440., 900.), (960., 600.)] {
            cx.simulate_window_resize(opened.0.into(), size(px(wide), px(tall)));
            see(cx, &opened, |window, _| {
                let page = window.find("page").bounds();
                let inside = window.within("page");
                let (back, name, of, shows, note) = (
                    inside.find("access-back").bounds(),
                    inside.find("access-name").bounds(),
                    inside.find("access-of").bounds(),
                    inside.find("access-shows").bounds(),
                    inside.find("access-note").bounds(),
                );
                let gaps =
                    ["list-gap-0", "list-gap-1", "list-gap-2"].map(|id| inside.find(id).bounds());
                let (count, refresh, list, unread) = (
                    inside.find("list-count").bounds(),
                    inside.find("refresh").bounds(),
                    inside.find("list").bounds(),
                    inside.find("list-gaps").bounds(),
                );
                for one in [back, name, of, shows, note, count, refresh, list, unread] {
                    assert!(
                        one.left() >= page.left() && one.right() <= page.right(),
                        "{wide}: {one:?} outside {page:?}"
                    );
                    assert!(
                        one.top() >= page.top() && one.bottom() <= page.bottom(),
                        "{wide}: {one:?} outside {page:?}"
                    );
                }
                // One row: back, who, and which list, none over another.
                assert!(back.right() <= name.left(), "{wide}: {back:?} {name:?}");
                assert!(name.right() <= of.left(), "{wide}: {name:?} {of:?}");
                assert!(of.right() <= shows.left(), "{wide}: {of:?} {shows:?}");
                assert!(name.size.width > px(100.), "{wide}: {name:?}");
                assert!(name.size.height <= px(32.) && of.size.height <= px(32.));
                // Then what the answer covers, the list's own head, what
                // was not read, and the rows: each below the one before.
                assert!(note.top() >= back.bottom(), "{wide}: {note:?} {back:?}");
                assert!(count.top() >= note.bottom(), "{wide}: {count:?} {note:?}");
                assert!(
                    unread.top() >= count.bottom(),
                    "{wide}: {unread:?} {count:?}"
                );
                assert_eq!(gaps[0].top(), unread.top(), "{wide}: the first is in view");
                assert!(gaps[1].top() >= gaps[0].bottom() && gaps[2].top() >= gaps[1].bottom());
                // With room, every notice is whole. Without, the notices
                // give way and scroll, so that the rows keep some.
                if tall > 800. {
                    assert!(gaps[2].bottom() <= unread.bottom(), "{gaps:?} {unread:?}");
                }
                let rows = inside.find_all_by_role(Role::Row);
                let rows = rows
                    .iter()
                    .filter(|row| row.label().is_some_and(|l| !l.is_empty()));
                let rows: Vec<_> = rows.map(|row| row.bounds()).collect();
                let (first, last) = (rows[0], rows[rows.len() - 1]);
                assert!(
                    first.top() >= unread.bottom(),
                    "{wide}: {first:?} {unread:?}"
                );
                // The last row drawn is the one the page's foot cuts.
                assert!(last.top() < page.bottom(), "{wide}: {last:?} {page:?}");
                assert!(first.left() >= page.left(), "{wide}: {first:?} {page:?}");
                assert_eq!(
                    called(window, "list-count").as_deref(),
                    Some("At least 300 permissions")
                );
                // The rows have room, and few of the hundreds are drawn.
                let room = page.bottom() - first.top();
                assert!(room > px(120.), "{wide}: {room:?} for the rows");
                let drawn = pod_rows(window).len();
                assert!((1..60).contains(&drawn), "{wide}: {drawn} rows drawn");
            });
        }
        // At the smaller size the last notice is out of view, and the wheel
        // brings it in: nothing unread goes unsaid.
        see(cx, &opened, |window, cx| {
            let last =
                |window: &mut Window| window.within("page").find("list-gap-2-reason").bounds();
            let unread = window.within("page").find("list-gaps").bounds();
            assert!(
                last(window).bottom() > unread.bottom(),
                "{:?} {unread:?}",
                last(window)
            );
            window.scroll(
                "list-gap-0",
                ScrollDelta::Pixels(point(px(0.), px(-4000.))),
                cx,
            );
            window.render_frame(cx);
            assert!(
                last(window).bottom() <= unread.bottom(),
                "{:?} {unread:?}",
                last(window)
            );
            assert!(
                last(window).top() >= unread.top(),
                "{:?} {unread:?}",
                last(window)
            );
        });
    }

    /// A cluster with one pod, crash-looping, whose containers are an init
    /// container and `worker`, and whose log is `wrote`.
    fn a_worker_writing(cx: &mut TestAppContext, pod: &'static str, wrote: String) -> Answered {
        answering(cx, move |capability, input| match capability {
            "k8s.listPods" => Ok(json!({ "pods": [{
                "name": pod, "namespace": "payments", "phase": "Running",
                "status": "CrashLoopBackOff", "ready": "0/1", "restarts": 14, "age": "3d",
                "containers": [{ "name": "migrate", "kind": "init" }, { "name": "worker", "kind": "app" }],
            }] })),
            "k8s.podLogs" => Ok(json!({ "logs": wrote })),
            _ => a_cluster(capability, input),
        })
    }

    /// Pick the pod of the list and press Logs in its pane.
    fn ask_for_its_log(cx: &mut TestAppContext, opened: &Opened) {
        until(cx, opened, |window| !pod_rows(window).is_empty());
        see(cx, opened, |window, cx| {
            let rows = window.within("page").find_all_by_role(Role::Row);
            let mut named = rows
                .iter()
                .filter(|row| row.label().is_some_and(|l| !l.is_empty()));
            let at = named.next_back().unwrap().bounds().center();
            window.pointer_down(at, MouseButton::Left, cx);
            window.pointer_up(at, MouseButton::Left, cx);
        });
        see(cx, opened, |window, cx| window.click("pane-logs", cx));
    }

    #[gpui_kit::test]
    fn logs_in_a_pods_pane_opens_the_logs_screen_on_that_pod_and_keeps_it_for_that_cluster(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked = a_worker_writing(
            cx,
            "ledger-worker-7f88",
            "starting\nFATAL: no database\n".into(),
        );
        // From the navigation, before any pod was chosen.
        see(cx, &opened, |window, cx| open_screen(window, "Logs", cx));
        see(cx, &opened, |window, _| {
            let state = called(window, "page-state").unwrap_or_default();
            assert!(state.starts_with("No pod is chosen."), "{state}");
        });

        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        ask_for_its_log(cx, &opened);
        until(cx, &opened, |window| window.try_find("log").is_some());
        see(cx, &opened, |window, _| {
            // In a tab of its own: the pods it was asked from stay open.
            assert_eq!(tabs(window), ["Pods", "Logs"]);
            assert_eq!(shown_tab(window), ["Logs"]);
            assert_eq!(screen(window, "Logs").selected(), Some(true));
            assert_eq!(
                called(window, "logs-of").as_deref(),
                Some("ledger-worker-7f88 · worker · payments · beta")
            );
            assert_eq!(called(window, "log").as_deref(), Some("Log, 2 lines"));
            // The button pressed went with the list: the keyboard is on
            // the log it opened, not nowhere.
            assert_eq!(window.find("log").focused(), Some(true));
        });
        {
            let asked = asked.lock().unwrap();
            let of = |capability: &str| {
                let mut asked = asked.iter().filter(|(one, _)| *one == capability);
                asked.next().map(|(_, input)| input.clone()).unwrap()
            };
            // Of the cluster the list was read from, by what that was asked.
            let (listed, log) = (of("k8s.listPods"), of("k8s.podLogs"));
            assert_eq!(log["context"], listed["context"]);
            assert_eq!(
                (&log["namespace"], &log["pod"], &log["container"]),
                (
                    &json!("payments"),
                    &json!("ledger-worker-7f88"),
                    &json!("worker")
                )
            );
        }

        // It is still the pod of the screen after a look elsewhere.
        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        see(cx, &opened, |window, cx| open_screen(window, "Logs", cx));
        until(cx, &opened, |window| window.try_find("log").is_some());
        // Another cluster has no pod of that choice.
        see(cx, &opened, |window, cx| window.click("rail-0", cx));
        see(cx, &opened, |window, _| {
            assert_eq!(screen(window, "Logs").selected(), Some(true));
            let state = called(window, "page-state").unwrap_or_default();
            assert!(state.starts_with("No pod is chosen."), "{state}");
            assert!(window.try_find("log").is_none());
        });
        // And back on its own cluster it is chosen still.
        see(cx, &opened, |window, cx| window.click("rail-1", cx));
        until(cx, &opened, |window| window.try_find("log").is_some());
    }

    /// The log in the frame with the worst it can hold: a pod with a long
    /// name, as many lines as are read, one of them unbroken and thousands
    /// of characters long.
    #[gpui_kit::test]
    fn a_log_stays_inside_the_page_and_starts_at_its_newest_line(cx: &mut TestAppContext) {
        const POD: &str = "ledger-reconciliation-worker-with-a-very-long-name-7f88d9c5b6-x2k9q";
        let mut wrote = String::new();
        for at in 0..498 {
            wrote.push_str(&format!(
                "2026-12-31T10:00:{:02}Z INFO line {at}\n",
                at % 60
            ));
        }
        wrote.push_str(&"x".repeat(5000));
        wrote.push_str("\nthe newest line\n");
        let opened = opened_with(cx, Map::new(), Ok(two()));
        a_worker_writing(cx, POD, wrote);
        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        ask_for_its_log(cx, &opened);
        until(cx, &opened, |window| window.try_find("log").is_some());

        for (wide, tall) in [(1440., 900.), (960., 600.)] {
            cx.simulate_window_resize(opened.0.into(), size(px(wide), px(tall)));
            see(cx, &opened, |window, _| {
                let page = window.find("page").bounds();
                let inside = window.within("page");
                assert_eq!(
                    inside.find("logs-count").label(),
                    Some("The last 500 lines of this run")
                );
                let (of, run, refresh, log) = (
                    inside.find("logs-of").bounds(),
                    inside.find("run").bounds(),
                    inside.find("refresh").bounds(),
                    inside.find("log").bounds(),
                );
                for one in [of, run, refresh, inside.find("logs-count").bounds(), log] {
                    assert!(
                        one.left() >= page.left() && one.right() <= page.right(),
                        "{wide}: {one:?} outside {page:?}"
                    );
                }
                // Whose log it is gives way to the controls, on one line.
                assert!(of.right() <= run.left(), "{wide}: {of:?} {run:?}");
                assert!(run.right() <= refresh.left(), "{wide}: {run:?} {refresh:?}");
                assert!(of.size.height <= px(32.), "{wide}: {of:?}");
                // The log is the rest of the page, to its foot.
                assert!(log.bottom() <= page.bottom(), "{wide}: {log:?} {page:?}");
                assert!(
                    page.bottom() - log.bottom() < px(2.),
                    "{wide}: {log:?} {page:?}"
                );
                assert!(log.size.height > px(300.), "{wide}: {log:?}");
            });
        }
        // After the read the newest line is the one in view.
        cx.simulate_window_resize(opened.0.into(), size(px(1440.), px(900.)));
        see(cx, &opened, |window, _| {
            let log = window.find("log").bounds();
            let said = texts(window);
            let newest = said.iter().find(|one| one.text() == "the newest line");
            let newest = newest.expect("drawn");
            assert!(newest.visible());
            assert!(
                newest.bounds().bottom() <= log.bottom() && newest.bounds().top() >= log.top(),
                "{:?} {log:?}",
                newest.bounds()
            );
        });
    }

    /// Problems in the frame with the most they say above their table: one
    /// list refused in many words and one cut short, a count that is no more
    /// than a floor, and a filter on.
    #[gpui_kit::test]
    fn problems_keep_what_was_not_read_and_their_count_inside_the_page(cx: &mut TestAppContext) {
        const REFUSAL: &str = "nodes is forbidden: User \"system:serviceaccount:payments:release-viewer\" cannot list resource \"nodes\" in API group \"\" at the cluster scope";
        let opened = opened_with(cx, Map::new(), Ok(two()));
        cx.update(|cx| {
            cx.set_global(backend_listing_kinds(|kind, _| match kind.screen {
                "pods" => {
                    let pod = |name: String, status: &str, ready: &str| {
                        json!({ "name": name, "namespace": "payments-reconciliation-eu-west-1",
                            "phase": "Running", "status": status, "ready": ready, "restarts": 1234,
                            "waitingReason": status.replace("Running", ""), "age": "3d",
                            "created": "2026-12-27T08:00:00Z" })
                    };
                    let mut pods: Vec<Value> = (0..12)
                        .map(|at| pod(format!("ledger-reconciliation-worker-7f88d9c5b6-{at:05}"), "CrashLoopBackOff", "0/3"))
                        .collect();
                    pods.push(pod("cart".into(), "Running", "1/1"));
                    Ok(json!({ "pods": pods }))
                }
                "nodes" => Err(REFUSAL.to_string()),
                "events" => {
                    // Problems are of the last hour by the clock.
                    let now = (srelens_kube::k8s_openapi::jiff::Timestamp::now() - Duration::from_secs(60)).to_string();
                    let warned = |name: &str, about: &str, reason: &str| {
                        json!({ "name": name, "namespace": "payments-reconciliation-eu-west-1",
                            "type": "Warning", "reason": reason, "object": about,
                            "objectApiVersion": "v1", "count": 4096, "created": now, "age": "1m",
                            "message": "Back-off restarting failed container ledger-reconciliation-worker in pod ledger-reconciliation-worker-7f88d9c5b6-00000_payments-reconciliation-eu-west-1" })
                    };
                    let worker = "Pod/ledger-reconciliation-worker-7f88d9c5b6-00000";
                    Ok(json!({ "truncated": true, "events": [
                        warned("a", worker, "BackOff"),
                        warned("b", worker, "Unhealthy"),
                        warned("c", worker, "FailedMount"),
                        warned("d", "Pod/cart", "Unhealthy"),
                        warned("e", "Pod/gone", "FailedScheduling"),
                        warned("f", "Pod/gone", "FailedMount"),
                        warned("g", "Pod/gone", "Unhealthy"),
                    ] }))
                }
                _ => Ok(one_of(kind)),
            }))
        });
        cx.executor().allow_parking();
        see(cx, &opened, |window, cx| {
            open_screen(window, "Problems", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        see(cx, &opened, |window, cx| {
            window.click("filter", cx);
            window.input("ledger", cx);
        });

        for (wide, tall) in [(1440., 940.), (960., 600.)] {
            cx.simulate_window_resize(opened.0.into(), size(px(wide), px(tall)));
            see(cx, &opened, |window, _| {
                let first = pod_rows(window).remove(0);
                // Where the window shows every row, the longest reason is
                // among them: several warnings about a pod that is gone.
                let drawn = pod_rows(window);
                let gone = |row: &String| row.contains(" + 2 other warnings, Earlier, Pod gone, ");
                assert!(wide < 1000. || drawn.iter().any(gone), "{drawn:#?}");
                let page = window.find("page").bounds();
                let inside = window.within("page");
                assert_eq!(
                    inside.find("list-count").label(),
                    Some("At least 13 current problems, 1 earlier warning · 14 shown")
                );
                assert_eq!(
                    inside.find("list-gap-0").label(),
                    Some("The nodes could not be read.")
                );
                assert_eq!(inside.find("list-gap-0-reason").label(), Some(REFUSAL));
                assert_eq!(
                    inside.find("list-gap-1").label(),
                    Some("The events past the first 2000 could not be read.")
                );
                assert!(
                    first.starts_with("CrashLoopBackOff, Critical, Pod ledger-reconciliation-worker-7f88d9c5b6-00000, payments-reconciliation-eu-west-1, 0/3 ready · 1234 restarts · Back-off restarting failed container ledger-reconciliation-worker in pod ledger-reconciliation-worker-7f88d9c5b6-00000_payments-reconciliation-eu-west-1 · 12288 occurrences, "),
                    "{first}"
                );
                let picker = inside.find_all_by_role(Role::ComboBox).remove(0).bounds();
                let count = inside.find("list-count").bounds();
                let above = [
                    count,
                    picker,
                    inside.find("refresh").bounds(),
                    inside.find("filter").bounds(),
                    inside.find("list-gap-0").bounds(),
                    inside.find("list-gap-0-reason").bounds(),
                    inside.find("list-gap-1").bounds(),
                    inside.find("list-gap-1-reason").bounds(),
                ];
                for one in above {
                    assert!(
                        one.left() >= page.left() && one.right() <= page.right(),
                        "{wide}: {one:?} outside {page:?}"
                    );
                }
                // The count is a sentence: on a line of its own, under the
                // heading's row, where it has the page's width.
                assert!(
                    count.top() >= picker.bottom() && count.size.height <= px(32.),
                    "{wide}: {count:?} {picker:?}"
                );
                // Under all of that there are still rows to read.
                let rows = inside.find_all_by_role(Role::Row);
                let row = rows.first().unwrap().bounds();
                assert!(
                    row.top() >= above[7].bottom() && row.bottom() <= page.bottom(),
                    "{wide}: {row:?} {:?} {page:?}",
                    above[7]
                );
                if wide > 1000. {
                    let headings = inside.find_all_by_role(Role::ColumnHeader);
                    let last = headings.last().unwrap();
                    assert_eq!(last.label(), Some("Age"));
                    assert!(
                        last.bounds().right() <= page.right(),
                        "{:?} {page:?}",
                        last.bounds()
                    );
                }
            });
        }
    }

    /// Helm releases in the frame, at the window the app opens with and at
    /// the smallest it allows: every column in view at the first, and a
    /// read the cluster refuses, which names Secrets and not releases
    /// because that is where Helm keeps them, said whole inside the page.
    #[gpui_kit::test]
    fn helm_releases_keep_their_columns_in_view_and_a_refusal_inside_the_page(
        cx: &mut TestAppContext,
    ) {
        const REFUSAL: &str = "secrets is forbidden: User \"system:serviceaccount:payments:release-viewer\" cannot list resource \"secrets\" in API group \"\" at the cluster scope";
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let refuse = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let refusing = refuse.clone();
        cx.update(|cx| {
            cx.set_global(backend_listing_kinds(move |kind, _| {
                match (
                    kind.screen,
                    refusing.load(std::sync::atomic::Ordering::SeqCst),
                ) {
                    ("helm", true) => Err(REFUSAL.to_string()),
                    ("helm", false) => Ok(json!({ "releases": [{
                        "name": "kube-prometheus-stack", "namespace": "observability",
                        "revision": 14, "status": "pending-rollback",
                        "chart": "kube-prometheus-stack", "chartVersion": "67.2.0",
                        "appVersion": "v0.79.2", "updated": "2026-12-01T08:00:00.123456789+02:00",
                    }] })),
                    _ => Ok(one_of(kind)),
                }
            }))
        });
        cx.executor().allow_parking();
        see(cx, &opened, |window, cx| {
            open_screen(window, "Helm releases", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        see(cx, &opened, |window, _| {
            let row = pod_rows(window).remove(0);
            assert!(
                row.starts_with("kube-prometheus-stack, observability, kube-prometheus-stack-67.2.0, 14, pending-rollback, "),
                "{row}"
            );
            let page = window.find("page").bounds();
            let headings = window.within("page").find_all_by_role(Role::ColumnHeader);
            assert_eq!(
                labels(headings.clone()),
                ["Release", "Namespace", "Chart", "Rev", "Status", "Updated"]
            );
            let last = headings.last().unwrap().bounds();
            assert!(last.right() <= page.right(), "{last:?} {page:?}");
            assert_eq!(
                window.within("page").find("list-count").label(),
                Some("1 Helm release")
            );
        });

        for (wide, tall) in [(1440., 900.), (960., 600.)] {
            cx.simulate_window_resize(opened.0.into(), size(px(wide), px(tall)));
            see(cx, &opened, |window, _| {
                let page = window.find("page").bounds();
                let inside = window.within("page");
                // Releases live in namespaces: the picker is there.
                let picker = inside.find_all_by_role(Role::ComboBox).remove(0).bounds();
                let count = inside.find("list-count").bounds();
                let above = [
                    count,
                    picker,
                    inside.find("refresh").bounds(),
                    inside.find("filter").bounds(),
                ];
                for one in above {
                    assert!(
                        one.left() >= page.left() && one.right() <= page.right(),
                        "{wide}: {one:?} outside {page:?}"
                    );
                }
                assert!(
                    count.right() <= picker.left(),
                    "{wide}: {count:?} {picker:?}"
                );
            });
        }
        cx.simulate_window_resize(opened.0.into(), size(px(1440.), px(900.)));

        refuse.store(true, std::sync::atomic::Ordering::SeqCst);
        see(cx, &opened, |window, cx| window.click("refresh", cx));
        until(cx, &opened, |window| {
            window.within("page").try_find("retry").is_some()
        });
        for (wide, tall) in [(1440., 900.), (960., 600.)] {
            cx.simulate_window_resize(opened.0.into(), size(px(wide), px(tall)));
            see(cx, &opened, |window, _| {
                let page = window.find("page").bounds();
                let inside = window.within("page");
                assert_eq!(
                    inside.find("page-state").label(),
                    Some("The Helm releases of beta could not be listed.")
                );
                let why = inside.find("load-error");
                assert_eq!(why.label(), Some(REFUSAL));
                for one in [why.bounds(), inside.find("retry").bounds()] {
                    assert!(
                        one.left() >= page.left()
                            && one.right() <= page.right()
                            && one.bottom() <= page.bottom(),
                        "{wide}: {one:?} outside {page:?}"
                    );
                }
            });
        }
    }

    /// A credential kept to one namespace: the frame tells the list which
    /// namespace the cluster's kubeconfig entry declares, and carries what
    /// the list fell back to over to the next kind.
    #[gpui_kit::test]
    fn a_cluster_that_will_not_list_namespaces_is_shown_for_the_one_its_kubeconfig_declares(
        cx: &mut TestAppContext,
    ) {
        // `beta` declares `payments`.
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked = Asked::default();
        let record = asked.clone();
        cx.update(|cx| {
            cx.set_global(backend_listing_kinds(move |kind, input| {
                record.lock().unwrap().push((kind.screen, input.clone()));
                match (kind.screen, input["namespace"].as_str()) {
                    ("namespaces", _) => Err("namespaces is forbidden".into()),
                    (_, Some("payments")) => Ok(one_of(kind)),
                    _ => Err(format!("{} is forbidden at the cluster scope", kind.many)),
                }
            }))
        });
        cx.executor().allow_parking();

        see(cx, &opened, |window, cx| {
            open_screen(window, "Deployments", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        assert_eq!(chosen(cx, &opened), "Namespaces: payments");

        see(cx, &opened, |window, cx| {
            open_screen(window, "ConfigMaps", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        assert_eq!(chosen(cx, &opened), "Namespaces: payments");
        // Not asked for every namespace again, to be refused again.
        let configmaps: Vec<_> = rows_asked(&asked)
            .into_iter()
            .filter(|(kind, _)| *kind == "configmaps")
            .collect();
        assert_eq!(
            configmaps,
            [(
                "configmaps",
                json!({ "context": "beta", "namespace": "payments" })
            )]
        );
    }

    #[gpui_kit::test]
    fn opening_a_kind_lists_it_for_the_cluster_being_shown_asked_by_its_identity(
        cx: &mut TestAppContext,
    ) {
        let mut clusters = two();
        clusters[1].pinned_id = Some("srelens-context:/k/config#beta".into());
        let opened = opened_with(cx, Map::new(), Ok(clusters));
        let asked = listing_kinds(cx);

        see(cx, &opened, |window, cx| {
            open_screen(window, "Deployments", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        see(cx, &opened, |window, _| {
            assert_eq!(pod_rows(window), ["a-deployment, payments, —, —, —, 3d"]);
            assert_eq!(tabs(window), ["Deployments"]);
            assert_eq!(screen(window, "Deployments").selected(), Some(true));
            // The list is the page's region, edge to edge.
            let (page, list) = (window.find("page").bounds(), window.find("list").bounds());
            let edge = px(1.);
            assert_eq!(
                (list.left(), list.right(), list.bottom()),
                (
                    page.left() + edge,
                    page.right() - edge,
                    page.bottom() - edge
                )
            );
        });
        // By the cluster's pinned ID, in every namespace, and once.
        let beta = (
            "deployments",
            json!({ "context": "srelens-context:/k/config#beta", "namespace": "" }),
        );
        assert_eq!(rows_asked(&asked), std::slice::from_ref(&beta));

        // Another cluster's are another read; one with no pinned ID is asked
        // by name.
        see(cx, &opened, |window, cx| window.click("rail-0", cx));
        until(cx, &opened, |_| rows_asked(&asked).len() == 2);
        assert_eq!(
            rows_asked(&asked)[1],
            (
                "deployments",
                json!({ "context": "alpha", "namespace": "" })
            )
        );
    }

    #[gpui_kit::test]
    fn a_kind_that_lives_in_no_namespace_is_asked_for_without_one(cx: &mut TestAppContext) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked = listing_kinds(cx);

        see(cx, &opened, |window, cx| open_screen(window, "Nodes", cx));
        until(cx, &opened, |window| !pod_rows(window).is_empty());

        see(cx, &opened, |window, _| {
            assert_eq!(pod_rows(window), ["a-node, Unknown, —, —, —, 3d"]);
        });
        assert_eq!(
            *asked.lock().unwrap(),
            [("nodes", json!({ "context": "beta" }))]
        );
    }

    #[gpui_kit::test]
    fn going_to_another_kind_shows_that_kind_and_nothing_of_the_one_before(
        cx: &mut TestAppContext,
    ) {
        let opened = opened_with(cx, Map::new(), Ok(two()));
        let asked = listing_kinds(cx);

        see(cx, &opened, |window, cx| {
            open_screen(window, "Deployments", cx)
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        see(cx, &opened, |window, cx| {
            open_screen(window, "ConfigMaps", cx);
            // At once, before any answer: the deployments are gone.
            assert_eq!(
                window.find("page-state").label(),
                Some("Reading the ConfigMaps of beta")
            );
            assert!(pod_rows(window).is_empty());
        });
        until(cx, &opened, |window| !pod_rows(window).is_empty());
        see(cx, &opened, |window, _| {
            assert_eq!(pod_rows(window), ["a-ConfigMap, payments, —, 3d"]);
            assert_eq!(tabs(window), ["ConfigMaps"]);
        });
        let kinds: Vec<_> = rows_asked(&asked).iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, ["deployments", "configmaps"]);

        // And a screen that is not a list takes the list off the page.
        see(cx, &opened, |window, cx| {
            open_screen(window, "Topology", cx);
            assert!(window.try_find("list").is_none());
            assert_eq!(
                window.find("page-state").label(),
                Some("Topology is not in this build yet.")
            );
        });
    }

    #[gpui_kit::test]
    fn pods_are_asked_for_by_the_identity_of_the_cluster_and_shown_under_its_name(
        cx: &mut TestAppContext,
    ) {
        // The name a cluster is listed under can mean another cluster once
        // the kubeconfig files change; its pinned ID cannot.
        let mut clusters = two();
        clusters[1].pinned_id = Some("srelens-context:/k/config#beta".into());
        let opened = opened_with(cx, Map::new(), Ok(clusters));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let record = asked.clone();
        cx.update(|cx| {
            cx.set_global(backend_listing_pods(vec![], move |input| {
                record.lock().unwrap().push(input.clone());
                Ok(pods(&[]))
            }))
        });
        cx.executor().allow_parking();

        see(cx, &opened, |window, cx| open_screen(window, "Pods", cx));
        until(cx, &opened, |window| {
            window
                .try_find("page-state")
                .is_some_and(|state| state.label() == Some("No pods in any namespace of beta."))
        });

        assert_eq!(
            *asked.lock().unwrap(),
            [json!({ "context": "srelens-context:/k/config#beta", "namespace": "" })]
        );
    }
}
