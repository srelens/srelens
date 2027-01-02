//! The app's own components: what the 1.5 design needs and GPUI Kit does not
//! have.
//!
//! The rule for this module, and for every screen that follows (#1172): a
//! piece of interface the kit does not provide is built here once, as a
//! component any screen can use, and never inside the screen that first
//! needed it. A component here
//!
//! - takes what it shows as plain values, and knows nothing of the frame, the
//!   settings or the backend;
//! - takes its colours from the kit's theme, so it follows light and dark;
//! - says what it is to a screen reader, not only to the eye;
//! - has its own tests below, drawn alone in a window.
//!
//! Reach for the kit first. Something belongs here only when the kit has no
//! component for it, or has one that cannot do what the design asks.

use gpui_kit::base::{h_flex, v_flex, StyledExt as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::combobox::{Combobox, ComboboxEvent, ComboboxState};
use gpui_kit::component::label::Label;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::sidebar::{SidebarItem as _, SidebarMenu, SidebarMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::FocusHandle;
use gpui_kit::TestSupportExt as _;
use gpui_kit::{
    div, list, px, relative, rgb, AnyElement, App, ClickEvent, Context, ElementId, Entity,
    EventEmitter, FontWeight, Hsla, ListAlignment, ListOffset, ListState, Role, SharedString,
    StyleRefinement, Window,
};

use crate::status::Tone;
use crate::theme::ink_on;

/// A cluster's mark: its letters on its colour, with a ring when it is the
/// cluster being shown.
///
/// It takes the same room with and without the ring, so choosing a cluster
/// moves nothing. It is a picture: the control that holds it names the
/// cluster.
#[derive(IntoElement)]
pub struct ClusterMark {
    short: SharedString,
    color: u32,
    chosen: bool,
}

impl ClusterMark {
    /// `color` is `0xRRGGBB`.
    pub fn new(short: impl Into<SharedString>, color: u32) -> Self {
        Self {
            short: short.into(),
            color,
            chosen: false,
        }
    }

    /// Whether this is the cluster being shown.
    pub fn chosen(mut self, chosen: bool) -> Self {
        self.chosen = chosen;
        self
    }
}

impl RenderOnce for ClusterMark {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let ground: Hsla = rgb(self.color).into();
        let ring = cx.theme().ring;
        // The ring has its room whether or not it is drawn.
        h_flex()
            .size(px(36.))
            .flex_none()
            .rounded(px(10.))
            .justify_center()
            .border_2()
            .border_color(if self.chosen { ring } else { ring.opacity(0.) })
            .child(
                h_flex()
                    .size(px(28.))
                    .flex_none()
                    .rounded(px(7.))
                    .justify_center()
                    .bg(ground)
                    .child(
                        Label::new(self.short)
                            .text_xs()
                            .font_semibold()
                            .text_color(ink_on(ground)),
                    ),
            )
    }
}

/// One line saying what a page or a region is showing: that it is loading,
/// that it is empty, what it was read from.
#[derive(IntoElement)]
pub struct StateLine {
    id: ElementId,
    text: SharedString,
    one_line: bool,
    /// What a pill draws, where that is shorter than what it is called.
    pill: Option<SharedString>,
}

impl StateLine {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            one_line: false,
            pill: None,
        }
    }
}

impl StateLine {
    /// Draw it as the design's tag, a small pill that holds `drawn`: a
    /// count beside a heading that says of what. It is still called all of
    /// what it says.
    pub fn pill(mut self, drawn: impl Into<SharedString>) -> Self {
        self.pill = Some(drawn.into());
        self
    }

    /// Keep it to one line, cut where it does not fit what holds it: for a
    /// line beside a heading, where a second line has no room. A screen
    /// reader still hears all of it.
    pub fn one_line(mut self) -> Self {
        self.one_line = true;
        self
    }
}

impl RenderOnce for StateLine {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .id(self.id)
            .test_support()
            .role(Role::Status)
            .aria_label(self.text.clone())
            .when(self.one_line, |line| line.min_w_0())
            .when(self.pill.is_some(), |line| {
                line.flex()
                    .flex_none()
                    .items_center()
                    .h_5()
                    .px_2()
                    .rounded_full()
                    .bg(cx.theme().muted)
                    .text_size(px(11.))
                    .font_medium()
            })
            .child(
                Label::new(self.pill.unwrap_or(self.text))
                    .text_color(cx.theme().muted_foreground)
                    .when(self.one_line, |text| text.truncate()),
            )
    }
}

/// The thing the navigation is about, by name, with a line of detail under
/// it: a cluster and its server.
///
/// Drawn in the shape of the design's cluster picker. It is not a control
/// yet, so it has no chevron and no state dot to promise one.
#[derive(IntoElement)]
pub struct NavTitle {
    id: ElementId,
    name: SharedString,
    detail: SharedString,
}

impl NavTitle {
    pub fn new(
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        detail: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            detail: detail.into(),
        }
    }
}

impl RenderOnce for NavTitle {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        v_flex()
            .id(self.id)
            .test_support()
            .role(Role::Heading)
            .aria_label(self.name.clone())
            .w_full()
            .gap_1()
            .child(
                h_flex()
                    .id("nav-title-name")
                    .test_support()
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(self.name).font_semibold().truncate()),
                    ),
            )
            .child(
                div().px_0p5().child(
                    Label::new(self.detail)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .truncate(),
                ),
            )
    }
}

/// The height of a row of the navigation. The design's stylesheet says 26px
/// and its artboards squeeze that to about 22 to fit the window: at 24 the
/// design's opening state fits a 900px window with room for the filter field.
const NAV_ROW: f32 = 24.;

/// The rows of a navigation: the kit's menu with its keyboard (one tab stop,
/// arrow keys among the rows, Enter to press one), a hairline between rows,
/// and nothing of the kit's sidebar around it.
///
/// It fills what holds it and scrolls when the rows are taller. The rows are
/// one item of a list because a list is what follows the keyboard: the menu
/// asks for the row in focus to be shown, and only a list answers that.
#[derive(IntoElement)]
pub struct NavList {
    id: ElementId,
    scroll: ListState,
    rows: Vec<SidebarMenuItem>,
}

impl NavList {
    /// `scroll` is where the list is scrolled to, kept by whoever draws it
    /// from one frame to the next: [`NavList::scroll`] makes one.
    pub fn new(
        id: impl Into<ElementId>,
        scroll: &ListState,
        rows: impl IntoIterator<Item = SidebarMenuItem>,
    ) -> Self {
        Self {
            id: id.into(),
            scroll: scroll.clone(),
            rows: rows.into_iter().collect(),
        }
    }

    pub fn scroll() -> ListState {
        ListState::new(1, ListAlignment::Top, px(1000.))
    }
}

impl RenderOnce for NavList {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self { id, scroll, rows } = self;
        let menu = move |_: usize, window: &mut Window, cx: &mut App| {
            SidebarMenu::new()
                .w_full()
                .gap_px()
                .children(rows.clone())
                .render(id.clone(), window, cx)
                .into_any_element()
        };
        div()
            .size_full()
            .child(list(scroll.clone(), menu).size_full())
            .vertical_scrollbar(&scroll)
    }
}

/// The kit's menu item at the design's size. The kit fixes a row at 28px
/// with 8px of padding all round, which a cap on the height brings down.
fn nav_item(label: SharedString) -> SidebarMenuItem {
    SidebarMenuItem::new(label)
        .max_h(px(NAV_ROW))
        .py_0()
        // In pixels, as the design gives them: the kit's named sizes follow
        // the window's base size, which is not the design's.
        .px(px(8.))
        .gap_x(px(8.))
        .text_size(px(13.))
}

/// A screen's row in the navigation: the kit's menu item, at the design's
/// height and set in under its group's heading.
pub fn nav_row(label: impl Into<SharedString>) -> SidebarMenuItem {
    nav_item(label.into()).pl(px(32.))
}

/// A group's heading in the navigation: its icon and name, and, while the
/// group is closed, how many kinds it holds.
///
/// The kit's menu item, not its submenu: a submenu's rows cannot be brought
/// to the design's spacing. So whether the group is open is in the name a
/// screen reader is given, and the caller shows or leaves out the rows.
pub fn nav_heading(
    label: impl Into<SharedString>,
    icon: impl Into<Icon>,
    open: bool,
    holds: usize,
) -> SidebarMenuItem {
    let label = label.into();
    let said = if open {
        format!("{label}, open")
    } else {
        format!("{label}, {holds} kinds, closed")
    };
    let icon: Icon = icon.into();
    let heading = nav_item(label)
        .icon(icon.size(px(16.)))
        .label_style(
            StyleRefinement::default()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(12.)),
        )
        .accessibility_label(said)
        .mt_1p5();
    if open {
        return heading;
    }
    heading.suffix(move |_, cx| {
        Label::new(format!("{holds} kinds"))
            .text_size(px(11.))
            .text_color(cx.theme().muted_foreground)
    })
}

/// About five lines of a reason, with its padding.
const REASON_MAX_HEIGHT: f32 = 132.;

/// Why something failed, in the words of whatever failed.
///
/// Not the kit's `Alert`: a reason from a backend can be long, so it is
/// drawn as plain text that wraps inside whatever holds it. A very long one,
/// such as a list of files, keeps to a few lines and scrolls the rest, so it
/// never pushes what follows it (a "Try again") off the page.
#[derive(IntoElement)]
pub struct ErrorNotice {
    id: ElementId,
    reason: SharedString,
}

impl ErrorNotice {
    pub fn new(id: impl Into<ElementId>, reason: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            reason: reason.into(),
        }
    }
}

impl RenderOnce for ErrorNotice {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let danger = cx.theme().danger;
        div()
            .id(self.id)
            .test_support()
            .role(Role::Alert)
            .aria_label(self.reason.clone())
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(danger)
            .bg(danger.opacity(0.12))
            // ponytail: the rest is reached by the wheel only (a screen reader
            // has it all in the label). Give it a tab stop and arrow keys if
            // reasons this long turn out to be common.
            .child(
                div()
                    .max_h(px(REASON_MAX_HEIGHT))
                    .p_3()
                    .child(Label::new(self.reason))
                    .overflow_y_scrollbar(),
            )
    }
}

/// A read that failed: what could not be read, why in the words of whatever
/// failed, and a way to try again.
///
/// A page shows one of these at a time, in place of what it could not read,
/// so its parts carry the ids every page's tests look for: `page-state`,
/// `load-error` and `retry`.
#[derive(IntoElement)]
pub struct ReadFailure {
    said: SharedString,
    reason: SharedString,
    retry: OnClick,
}

/// What a press does, as the kit's button takes it.
type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

impl ReadFailure {
    /// `said` is the page's own sentence, such as "The pods could not be
    /// listed."; `reason` is the backend's.
    pub fn new(
        said: impl Into<SharedString>,
        reason: impl Into<SharedString>,
        retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            said: said.into(),
            reason: reason.into(),
            retry: Box::new(retry),
        }
    }
}

impl RenderOnce for ReadFailure {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        v_flex()
            .gap_3()
            .child(StateLine::new("page-state", self.said))
            .child(ErrorNotice::new("load-error", self.reason))
            .child(
                h_flex().child(
                    Button::new("retry")
                        .outline()
                        .label("Try again")
                        .on_click(self.retry),
                ),
            )
    }
}

/// A status word after a dot in the colour of what it means, as the design
/// draws a status in a list.
///
/// The word says everything; the dot only repeats it, so nothing is lost to
/// a reader who cannot tell the colours apart or hears the word read.
#[derive(IntoElement)]
pub struct StatusMark {
    word: SharedString,
    tone: Tone,
    wraps: bool,
}

impl StatusMark {
    pub fn new(word: impl Into<SharedString>, tone: Tone) -> Self {
        Self {
            word: word.into(),
            tone,
            wraps: false,
        }
    }

    /// Let what it says go onto more lines where it is held narrower than
    /// its words: for a sentence in a tile, not a word in a table's cell.
    pub fn wraps(mut self) -> Self {
        self.wraps = true;
        self
    }

    /// The theme's colour for a tone.
    fn dot(tone: Tone, cx: &App) -> Hsla {
        let theme = cx.theme();
        match tone {
            Tone::Success => theme.success,
            Tone::Warning => theme.warning,
            Tone::Danger => theme.danger,
            Tone::Neutral => theme.muted_foreground,
        }
    }
}

impl RenderOnce for StatusMark {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let word = match self.wraps {
            true => Label::new(self.word).flex_1().min_w_0(),
            false => Label::new(self.word).whitespace_nowrap(),
        };
        h_flex()
            .gap(px(7.))
            // The dot stays beside the first line of what wraps.
            .when(self.wraps, |mark| mark.items_start())
            .child(
                div()
                    .id("status-dot")
                    .test_support()
                    .flex_none()
                    .size(px(7.))
                    .when(self.wraps, |dot| dot.mt(px(6.5)))
                    .rounded_full()
                    .bg(Self::dot(self.tone, cx)),
            )
            .child(word)
    }
}

/// Named facts about one thing, each name beside its value.
///
/// A value such as a server address or a path is one long word: it runs on
/// and the list scrolls sideways, it is never broken into lines.
#[derive(IntoElement)]
pub struct Facts {
    id: ElementId,
    rows: Vec<(SharedString, SharedString)>,
}

impl Facts {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            rows: Vec::new(),
        }
    }

    pub fn fact(mut self, name: impl Into<SharedString>, value: impl Into<SharedString>) -> Self {
        self.rows.push((name.into(), value.into()));
        self
    }
}

impl RenderOnce for Facts {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id(self.id)
            .test_support()
            .gap_1p5()
            .overflow_x_scroll()
            .children(self.rows.into_iter().map(|(name, value)| {
                h_flex()
                    .gap_4()
                    .child(Label::new(name).w(px(120.)).flex_none().text_color(muted))
                    .child(Label::new(value).whitespace_nowrap())
            }))
    }
}

/// One figure about a thing, as the design draws a tile: what it counts in
/// small, how many in large, and under that a line on how it stands, with
/// the dot of its tone.
///
/// It knows nothing of reading: a screen that has no figure yet hands it a
/// dash and says so in the line.
#[derive(IntoElement)]
pub struct Stat {
    id: ElementId,
    counts: SharedString,
    figure: SharedString,
    stands: Option<(SharedString, Tone)>,
    share: Option<u8>,
}

impl Stat {
    pub fn new(
        id: impl Into<ElementId>,
        counts: impl Into<SharedString>,
        figure: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            counts: counts.into(),
            figure: figure.into(),
            stands: None,
            share: None,
        }
    }

    /// The figure is `share` in a hundred of something: draw the design's
    /// meter and say the share, in place of how it stands.
    pub fn meter(mut self, share: u8) -> Self {
        self.share = Some(share);
        self
    }

    /// How the figure stands, such as "All ready".
    pub fn stands(mut self, said: impl Into<SharedString>, tone: Tone) -> Self {
        self.stands = Some((said.into(), tone));
        self
    }
}

impl RenderOnce for Stat {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let said = match (&self.stands, self.share) {
            (_, Some(share)) => format!("{}: {}, {share}%", self.counts, self.figure),
            (Some((stands, _)), None) => format!("{}: {}, {stands}", self.counts, self.figure),
            (None, None) => format!("{}: {}", self.counts, self.figure),
        };
        let muted = cx.theme().muted_foreground;
        // The design's meter: a bar of 72 by 4 filled by the share, and the
        // share after it.
        let meter = self.share.map(|share| {
            h_flex()
                .gap_2()
                .child(
                    div()
                        .id("stat-meter")
                        .test_support()
                        .flex_none()
                        .w(px(72.))
                        .child(
                            Progress::new("stat-meter-bar")
                                .value(share.into())
                                .h(px(4.)),
                        ),
                )
                .child(
                    Label::new(format!("{share}%"))
                        .text_size(px(11.))
                        .text_color(muted),
                )
        });
        v_flex()
            .id(self.id)
            .test_support()
            .role(Role::Group)
            .aria_label(said)
            // The design's tile: 14px by 16px around it, 4px between lines,
            // what it counts at 11px in capitals, the figure at 24px.
            .px_4()
            .py(px(14.))
            .gap_1()
            .child(
                Label::new(self.counts.to_uppercase())
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .font_medium()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                Label::new(self.figure)
                    .text_2xl()
                    .line_height(px(28.))
                    .font_semibold(),
            )
            .children(
                self.stands
                    .filter(|_| meter.is_none())
                    .map(|(stands, tone)| StatusMark::new(stands, tone).wraps()),
            )
            .children(meter)
    }
}

/// Figures side by side between two lines, as the design's row of tiles:
/// each a fifth of the row, or as much as a figure needs where that is
/// more, with a line after it.
#[derive(IntoElement)]
pub struct Stats {
    id: SharedString,
    stats: Vec<Stat>,
}

impl Stats {
    pub fn new(id: impl Into<SharedString>, stats: impl IntoIterator<Item = Stat>) -> Self {
        Self {
            id: id.into(),
            stats: stats.into_iter().collect(),
        }
    }
}

impl RenderOnce for Stats {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let line = cx.theme().border;
        let tile = |stat: Stat| {
            // As wide as what it says where there is room, and no narrower
            // than a fifth where there is not.
            div()
                .min_w(relative(0.2))
                .border_r_1()
                .border_color(line)
                .child(stat)
        };
        // Not the kit's row, which centres: each tile starts at the top and
        // its line runs the height of the tallest.
        div()
            .flex()
            .id(self.id)
            .test_support()
            .flex_none()
            .border_y_1()
            .border_color(line)
            .children(self.stats.into_iter().map(tile))
    }
}

/// The band that heads a section of a page, as the design draws it: its
/// title in semibold over a line, and a note beside it where there is one.
#[derive(IntoElement)]
pub struct SectionHead {
    title: SharedString,
    note: Option<SharedString>,
    divided: bool,
}

impl SectionHead {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            note: None,
            divided: false,
        }
    }

    /// Draw a line over it too: for a head that follows a section's content
    /// and not a line.
    pub fn divided(mut self) -> Self {
        self.divided = true;
        self
    }

    /// A few words on what the section covers, such as "In every namespace".
    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }
}

impl RenderOnce for SectionHead {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        h_flex()
            .id(SharedString::from(format!("section-{}", self.title)))
            .test_support()
            .role(Role::Heading)
            .aria_label(self.title.clone())
            .flex_none()
            .gap_2()
            .px_5()
            .py_2p5()
            .border_b_1()
            .when(self.divided, |head| head.border_t_1())
            .border_color(cx.theme().border)
            .child(Label::new(self.title).font_semibold().flex_none())
            .children(self.note.map(|note| Label::new(note).text_color(muted)))
    }
}

/// `said`, with a capital to start it.
pub(crate) fn sentence(said: &str) -> String {
    let mut letters = said.chars();
    let first = letters.next().map(|first| first.to_uppercase().to_string());
    format!("{}{}", first.unwrap_or_default(), letters.as_str())
}

/// What to say of the parts that could not be read: one sentence for each
/// reason, naming every part that failed for it, in the order given.
///
/// A capability can put words of its own before the reason another gives
/// bare ("the cluster did not answer: ..."), so a reason that ends with
/// another is that reason: an unreachable cluster is said once, in the words
/// met first.
fn unread(failed: &[(String, String)]) -> Vec<(String, String)> {
    // No reason ends every reason, and is none of them.
    let same =
        |a: &str, b: &str| a.is_empty() == b.is_empty() && (a.ends_with(b) || b.ends_with(a));
    // Each part goes with the first reason met that is its own.
    let mut groups: Vec<(&String, Vec<&str>)> = Vec::new();
    for (what, why) in failed {
        match groups.iter_mut().find(|(reason, _)| same(reason, why)) {
            Some((_, parts)) => parts.push(what),
            None => groups.push((why, vec![what])),
        }
    }
    let said = |(reason, parts): (&String, Vec<&str>)| {
        let list = match parts.split_last() {
            Some((last, [])) => last.to_string(),
            Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
            None => String::new(),
        };
        (
            format!("{} could not be read.", sentence(&list)),
            reason.clone(),
        )
    };
    groups.into_iter().map(said).collect()
}

/// What a program wrote, line for line as it wrote it, in the fixed-width
/// face: a log.
///
/// It takes the room it is given and scrolls inside it; `scroll` is the
/// caller's, so a screen can start at the newest line. A line too long for
/// its width goes on to the next. A screen reader hears how many lines
/// there are, and each line as text.
#[derive(IntoElement)]
pub struct LogView {
    id: ElementId,
    text: SharedString,
    scroll: ListState,
    keys: Option<FocusHandle>,
    called: &'static str,
}

/// The most characters of one line of a log that are drawn. A line is laid
/// out again on every frame, and one of a megabyte stalls the window.
const LONGEST_LINE: usize = 10_000;

/// What is drawn of one line of a log: all of it, or its start and how
/// much more there is.
fn shown(line: &str) -> String {
    match line.char_indices().nth(LONGEST_LINE) {
        Some((cut, _)) => format!(
            "{} … {} more characters of this line are not shown",
            &line[..cut],
            line[cut..].chars().count()
        ),
        None => line.to_string(),
    }
}

impl LogView {
    pub fn new(
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        scroll: &ListState,
    ) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            scroll: scroll.clone(),
            keys: None,
            called: "Log",
        }
    }

    /// What a screen reader is told this is, where it is not a log: the
    /// same view shows any text that is read line by line.
    pub fn called(self, what: &'static str) -> Self {
        Self {
            called: what,
            ..self
        }
    }

    /// Where a log is scrolled to, kept by whoever draws it from one frame
    /// to the next. When the text changes, its keeper says so with `reset`
    /// and the number of lines, and `scroll_to_end` to start at the newest.
    pub fn scroll() -> ListState {
        ListState::new(0, ListAlignment::Top, px(600.))
    }

    /// Let the log hold the keyboard through `focus`, and scroll by it:
    /// the arrows by a line, Page Up and Page Down by what is in view, Home
    /// and End to the oldest and newest line.
    pub fn keys(mut self, focus: &FocusHandle) -> Self {
        self.keys = Some(focus.clone());
        self
    }
}

impl RenderOnce for LogView {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let (face, size) = (
            cx.theme().mono_font_family.clone(),
            cx.theme().mono_font_size,
        );
        let count = self.text.lines().count();
        let called = match count {
            1 => format!("{}, 1 line", self.called),
            count => format!("{}, {count} lines", self.called),
        };
        // A keeper that did not say the text changed still sees all of it.
        if self.scroll.item_count() != count {
            self.scroll.reset(count);
        }
        // Where each line is in the text: only the lines in view are drawn,
        // and a manifest can be twenty thousand. Colour codes are shown as
        // written.
        let text = self.text.clone();
        let start = text.as_ptr() as usize;
        let found = text.lines().map(|line| {
            let at = line.as_ptr() as usize - start;
            at..at + line.len()
        });
        let found: Vec<_> = found.collect();
        let lines = list(self.scroll.clone(), move |line, _, _| {
            div()
                .w_full()
                .px_5()
                .line_height(size * 1.5)
                .child(Label::new(shown(&text[found[line].clone()])))
                .into_any_element()
        });
        div()
            .id(self.id)
            .test_support()
            .role(Role::Log)
            .aria_label(called)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .font_family(face)
            .text_size(size)
            .when_some(self.keys, |log, focus| {
                let (scroll, line) = (self.scroll.clone(), size * 1.5);
                log.track_focus(&focus)
                    .tab_stop(true)
                    .border_1()
                    .border_color(gpui_kit::transparent_black())
                    .focus(|log| log.border_color(cx.theme().ring))
                    .on_key_down(move |event, window, cx| {
                        let page = scroll.viewport_bounds().size.height;
                        // The list keeps it between its two ends.
                        match event.keystroke.key.as_str() {
                            "up" => scroll.scroll_by(-line),
                            "down" => scroll.scroll_by(line),
                            "pageup" => scroll.scroll_by(-page),
                            "pagedown" => scroll.scroll_by(page),
                            "home" => scroll.scroll_to(ListOffset::default()),
                            "end" => scroll.scroll_to_end(),
                            _ => return,
                        }
                        window.refresh();
                        cx.stop_propagation();
                    })
            })
            .child(lines.size_full())
            .vertical_scrollbar(&self.scroll)
    }
}

/// What could not be read and why, in the words of whatever failed, where
/// the way to read again is elsewhere on the page. A page of several parts,
/// each read on its own, says one of these for each reason; a page that is
/// one read says a [`ReadFailure`].
///
/// The sentence has the id given and the reason that id with `-reason`
/// after it.
#[derive(IntoElement)]
pub struct Unread {
    id: SharedString,
    said: SharedString,
    reason: SharedString,
}

impl Unread {
    pub fn new(
        id: impl Into<SharedString>,
        said: impl Into<SharedString>,
        reason: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            said: said.into(),
            reason: reason.into(),
        }
    }

    /// The notices for `failed`, each a part that could not be read with
    /// why: one for each reason, naming every part that failed for it. Their
    /// ids are `id` with their place after it, from `-0`.
    pub fn each(id: &str, failed: &[(String, String)]) -> Vec<Self> {
        let said = unread(failed).into_iter().enumerate();
        said.map(|(at, (said, reason))| Self::new(format!("{id}-{at}"), said, reason))
            .collect()
    }
}

impl RenderOnce for Unread {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let reason = SharedString::from(format!("{}-reason", self.id));
        v_flex()
            .gap_2()
            .child(StateLine::new(self.id, self.said))
            .child(ErrorNotice::new(reason, self.reason))
    }
}

/// A row that names a thing and says how many of it there are, and opens
/// what it counts when pressed.
#[derive(IntoElement)]
pub struct CountRow {
    id: ElementId,
    name: SharedString,
    count: SharedString,
    open: OnClick,
}

impl CountRow {
    /// `count` is said as it is given: a number, or why there is none.
    pub fn new(
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        count: impl Into<SharedString>,
        open: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            count: count.into(),
            open: Box::new(open),
        }
    }
}

impl RenderOnce for CountRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        // The kit's button: it takes Tab, Enter and Space, and says it is
        // one. Its own label would sit in the middle, so the row lays out
        // its two ends itself and names itself whole.
        let muted = cx.theme().muted_foreground;
        Button::new(self.id)
            .ghost()
            .w_full()
            .accessibility_label(format!("{}, {}", self.name, self.count))
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .gap_4()
                    .child(Label::new(self.name))
                    .child(Label::new(self.count).text_color(muted)),
            )
            .on_click(self.open)
    }
}

/// How wide the design draws a pane beside a page.
const SIDE_PANE_WIDTH: f32 = 372.;
/// The most of what holds it that a pane takes: the page keeps the larger
/// part however narrow the window.
const SIDE_PANE_MOST: f32 = 0.4;

/// A pane beside a page, about one thing picked in it: what the thing is at
/// the top with a way to close the pane, and under that whatever the page
/// puts there.
///
/// It is as wide as the design draws it whatever it holds, or two fifths of
/// what holds it where that is less, and as tall as what holds it. A name too long for one line goes on to the next, since
/// this is where a reader comes to read it whole; what is under the heading
/// scrolls. A screen reader hears the name and what kind of thing
/// it is as the pane's own name.
#[derive(IntoElement)]
pub struct SidePane {
    id: ElementId,
    name: SharedString,
    about: SharedString,
    close: OnClick,
    children: Vec<AnyElement>,
}

impl SidePane {
    /// `name` is the thing's own, `about` what kind of thing it is and
    /// where, such as "Pod · payments".
    pub fn new(
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        about: impl Into<SharedString>,
        close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            about: about.into(),
            close: Box::new(close),
            children: Vec::new(),
        }
    }
}

impl ParentElement for SidePane {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for SidePane {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let (border, muted) = (cx.theme().border, cx.theme().muted_foreground);
        let heading = h_flex()
            .flex_none()
            .gap_2()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(border)
            .child(
                v_flex()
                    .flex_1()
                    // Or a long name makes the heading as wide as itself
                    // and pushes the button out of the pane.
                    .min_w_0()
                    .child(Label::new(self.name.clone()).font_semibold())
                    .child(Label::new(self.about.clone()).text_sm().text_color(muted)),
            )
            .child(
                Button::new("pane-close")
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    // Icon-only: a screen reader has nothing else to say.
                    .accessibility_label("Close")
                    .on_click(self.close),
            );
        v_flex()
            .id(self.id)
            .test_support()
            .role(Role::Complementary)
            .aria_label(format!("{}, {}", self.name, self.about))
            .flex_none()
            .w(px(SIDE_PANE_WIDTH))
            .max_w(relative(SIDE_PANE_MOST))
            .h_full()
            .border_l_1()
            .border_color(border)
            .child(heading)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .gap_4()
                    .children(self.children)
                    .overflow_y_scrollbar(),
            )
    }
}

/// What a reader chose in a [`GoTo`]: one of the names it offered.
pub struct Went(pub String);

/// The title bar's "Go to anything by name": one searchable list of
/// everything a reader can be taken to, which says the one chosen and is
/// ready for the next. What the names are, and where each leads, is the
/// screen's that offers them.
pub struct GoTo {
    list: Entity<ComboboxState<SearchableVec<SharedString>>>,
    /// What is offered now. Offering it again is nothing: the kit starts a
    /// search over when it is given its rows, whatever a reader had typed.
    offered: Vec<String>,
    /// What it is called, what it says while nothing is typed, and what
    /// its search asks for.
    called: [SharedString; 3],
    id: &'static str,
}

impl EventEmitter<Went> for GoTo {}

impl GoTo {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let list = cx.new(|cx| {
            ComboboxState::new(SearchableVec::new(Vec::new()), Vec::new(), window, cx)
                .searchable(true)
        });
        type Event = ComboboxEvent<SearchableVec<SharedString>>;
        cx.subscribe_in(&list, window, |_, list, event: &Event, window, cx| {
            let ComboboxEvent::Change(chosen) = event else {
                return;
            };
            // Letting go of the choice is a change too, to nothing.
            if let Some(to) = chosen.first() {
                cx.emit(Went(to.to_string()));
                // And of what was typed to find it: the next search is new.
                list.update(cx, |list, cx| {
                    list.clear_selection(cx);
                    list.set_query("", window, cx);
                });
            }
        })
        .detach();
        Self {
            list,
            offered: Vec::new(),
            called: [
                "Go to anything by name".into(),
                "Go to anything by name".into(),
                "Search screens and clusters".into(),
            ],
            id: "go-to",
        }
    }

    /// The same list over other names: called `name`, saying `empty`
    /// while nothing is typed, and asking for `search`.
    pub fn called(mut self, id: &'static str, name: &str, empty: &str, search: &str) -> Self {
        self.id = id;
        self.called = [name, empty, search].map(SharedString::new);
        self
    }

    /// Everything there is to go to, in the order to offer it.
    pub fn offer(&mut self, names: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if names == self.offered {
            return;
        }
        let rows: Vec<SharedString> = names.iter().map(Into::into).collect();
        self.offered = names;
        self.list.update(cx, |list, cx| {
            list.set_items(SearchableVec::new(rows), window, cx)
        });
    }
}

impl Render for GoTo {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let [name, empty, search] = self.called.clone();
        div()
            .id(self.id)
            .test_support()
            .role(Role::Group)
            .aria_label(name)
            .child(
                Combobox::new(&self.list)
                    .placeholder(empty)
                    .search_placeholder(search),
            )
    }
}

/// What a reader chose in a [`NamespacePicker`], in the order they chose
/// it. No namespace is all of them.
pub struct Chosen(pub Vec<String>);

/// The namespaces a screen shows: any number of a cluster's namespaces, or
/// all of them.
///
/// It is the kit's searchable multi-select, set up one way for every screen
/// that is scoped to namespaces, and given the name the kit's has none of: a
/// screen reader hears "Namespaces" and what is chosen.
///
/// The choice is the reader's, not the cluster's. A namespace chosen
/// elsewhere is shown before the cluster has said which it has, and stays
/// chosen, and offered, when the cluster does not list it.
pub struct NamespacePicker {
    list: Entity<ComboboxState<SearchableVec<SharedString>>>,
    /// The namespaces the cluster has: what the search says it is over.
    has: Vec<String>,
}

impl EventEmitter<Chosen> for NamespacePicker {}

impl NamespacePicker {
    /// A picker with `chosen` chosen. What else the cluster has is
    /// [`NamespacePicker::offer`], when it is known.
    pub fn new(chosen: &[String], window: &mut Window, cx: &mut Context<Self>) -> Self {
        let list = cx.new(|cx| {
            ComboboxState::new(SearchableVec::new(Vec::new()), Vec::new(), window, cx)
                .multiple(true)
                .searchable(true)
        });
        cx.subscribe(&list, |_, _, event, cx| {
            // Every tick, and the clear button: the screen follows at once.
            if let ComboboxEvent::Change(chosen) = event {
                cx.emit(Chosen(chosen.iter().map(ToString::to_string).collect()));
                cx.notify();
            }
        })
        .detach();
        let mut picker = Self {
            list,
            has: Vec::new(),
        };
        picker.choose(chosen, window, cx);
        picker
    }

    /// The namespaces the cluster has, in the order to offer them.
    pub fn offer(&mut self, namespaces: &[String], window: &mut Window, cx: &mut Context<Self>) {
        self.has = namespaces.to_vec();
        self.fill(&self.chosen(cx), window, cx);
    }

    /// Make `chosen` what is chosen, as the screen's doing and not the
    /// reader's: nothing is said of it.
    pub fn choose(&mut self, chosen: &[String], window: &mut Window, cx: &mut Context<Self>) {
        self.fill(chosen, window, cx);
    }

    pub fn chosen(&self, cx: &App) -> Vec<String> {
        let chosen = self.list.read(cx).selected_values();
        chosen.iter().map(ToString::to_string).collect()
    }

    /// Offer what the cluster has, then whatever is chosen that is not among
    /// it: the kit lets go of a chosen value its rows no longer have.
    fn fill(&mut self, chosen: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let unlisted = chosen.iter().filter(|one| !self.has.contains(one));
        let rows: Vec<SharedString> = self.has.iter().chain(unlisted).map(Into::into).collect();
        let chosen: Vec<SharedString> = chosen.iter().map(Into::into).collect();
        self.list.update(cx, |list, cx| {
            list.set_items(SearchableVec::new(rows), window, cx);
            list.set_selected_values(&chosen, window, cx);
        });
        cx.notify();
    }
}

impl Render for NamespacePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chosen = self.chosen(cx);
        let says = match chosen.is_empty() {
            true => "all".to_string(),
            false => chosen.join(", "),
        };
        div()
            .id("namespaces")
            .test_support()
            .role(Role::Group)
            .aria_label(format!("Namespaces: {says}"))
            .child(
                Combobox::new(&self.list)
                    .placeholder("All namespaces")
                    .search_placeholder(format!("Filter {} namespaces", self.has.len()))
                    .cleanable(true),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::base::test_support::texts;
    use gpui_kit::base::Root;
    use gpui_kit::prelude::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::test::{TestEventExt, TestQueryExt, TestWindowExt};
    use gpui_kit::TestSupportExt as _;
    use gpui_kit::{
        div, point, px, size, AnyElement, App, AppContext, Context, Entity, MouseButton, Role,
        ScrollDelta, TestAppContext, Window, WindowHandle,
    };

    use super::{
        nav_heading, nav_row, unread, Chosen, ClusterMark, CountRow, ErrorNotice, Facts, GoTo,
        LogView, NamespacePicker, NavList, NavTitle, ReadFailure, SectionHead, SidePane, Stat,
        StateLine, Stats, StatusMark, Unread, Went,
    };
    use crate::status::Tone;
    use gpui_kit::assets::IconName;

    /// A window that draws whatever a test hands it, and nothing else: no
    /// frame, no settings, no backend.
    struct Alone(Box<dyn Fn() -> AnyElement>);

    impl Render for Alone {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            // Only as wide and as tall as what it holds.
            div()
                .id("holder")
                .test_support()
                .absolute()
                .max_w(px(300.))
                .child((self.0)())
        }
    }

    fn alone(
        cx: &mut TestAppContext,
        draw: impl Fn() -> AnyElement + 'static,
    ) -> WindowHandle<Root> {
        cx.update(gpui_kit::init);
        cx.open_window(size(px(600.), px(400.)), |window, cx| {
            let view = cx.new(|_| Alone(Box::new(draw)));
            Root::new(view, window, cx)
        })
    }

    fn see<R>(
        cx: &mut TestAppContext,
        window: WindowHandle<Root>,
        look: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> R {
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            look(window, cx)
        })
        .unwrap()
    }

    fn drawn(window: &Window) -> Vec<String> {
        texts(window)
            .iter()
            .filter(|text| text.visible())
            .map(|text| text.text().to_string())
            .collect()
    }

    #[gpui_kit::test]
    fn a_cluster_mark_draws_its_letters_and_takes_the_same_room_chosen_or_not(
        cx: &mut TestAppContext,
    ) {
        for chosen in [false, true] {
            let window = alone(cx, move || {
                ClusterMark::new("PE1", 0x3bb6a8)
                    .chosen(chosen)
                    .into_any_element()
            });
            see(cx, window, |window, _| {
                assert_eq!(drawn(window), ["PE1"], "chosen: {chosen}");
                assert_eq!(
                    window.find("holder").bounds().size,
                    size(px(36.), px(36.)),
                    "chosen: {chosen}"
                );
            });
        }
    }

    #[gpui_kit::test]
    fn a_state_line_says_its_text_to_the_eye_and_to_a_screen_reader(cx: &mut TestAppContext) {
        let window = alone(cx, || {
            StateLine::new("pods-state", "No pods in this namespace.").into_any_element()
        });
        see(cx, window, |window, _| {
            let line = window.find("pods-state");
            assert_eq!(line.role(), Some(Role::Status));
            assert_eq!(line.label(), Some("No pods in this namespace."));
            assert_eq!(drawn(window), ["No pods in this namespace."]);
        });
    }

    #[gpui_kit::test]
    fn a_nav_title_is_a_heading_with_the_name_boxed_over_its_detail(cx: &mut TestAppContext) {
        let window = alone(cx, || {
            NavTitle::new(
                "cluster-name",
                "a-cluster-with-a-name-far-longer-than-the-navigation-is-wide",
                "https://prod-eu-1.example.test:6443",
            )
            .into_any_element()
        });
        see(cx, window, |window, _| {
            let title = window.find("cluster-name");
            assert_eq!(title.role(), Some(Role::Heading));
            assert_eq!(
                title.label(),
                Some("a-cluster-with-a-name-far-longer-than-the-navigation-is-wide")
            );
            assert_eq!(
                drawn(window),
                [
                    "a-cluster-with-a-name-far-longer-than-the-navigation-is-wide",
                    "https://prod-eu-1.example.test:6443"
                ]
            );
            // The name's box is the design's 30px, and a long name is cut
            // off inside it, never wrapped or pushed past what holds it.
            let boxed = window.find("nav-title-name").bounds();
            assert_eq!(boxed.size.height, px(30.));
            assert!(
                title.bounds().size.width <= px(300.),
                "{:?}",
                title.bounds()
            );
            let [name, detail] = [0, 1].map(|ix| texts(window)[ix].bounds());
            assert!(boxed.bottom() <= detail.top(), "{boxed:?} {detail:?}");
            assert!(name.size.height < px(24.), "{name:?}");
        });
    }

    #[gpui_kit::test]
    fn a_nav_heading_says_whether_its_group_is_open_and_counts_what_a_closed_one_holds(
        cx: &mut TestAppContext,
    ) {
        let window = alone(cx, || {
            div()
                .w(px(228.))
                .h(px(200.))
                .child(NavList::new(
                    "kinds",
                    &NavList::scroll(),
                    [
                        nav_heading("Config", IconName::File, true, 2),
                        nav_row("Secrets"),
                        nav_heading("Network", IconName::Network, false, 4),
                    ],
                ))
                .into_any_element()
        });
        see(cx, window, |window, _| {
            let found = |label: &str| window.within("holder").find_by_label(label);
            let [open, row, closed] =
                ["Config, open", "Secrets", "Network, 4 kinds, closed"].map(found);
            assert!([&open, &row, &closed]
                .iter()
                .all(|item| item.role() == Some(Role::TreeItem)));
            // Only the closed group's count is drawn.
            assert_eq!(drawn(window), ["4 kinds"]);
            // Every row is the design's height, a hairline apart, and a
            // heading stands clear of what is above it.
            for item in [&open, &row, &closed] {
                assert_eq!(item.bounds().size.height, px(24.));
            }
            assert_eq!(row.bounds().top() - open.bounds().bottom(), px(1.));
            assert_eq!(closed.bounds().top() - row.bounds().bottom(), px(7.));
        });
    }

    #[gpui_kit::test]
    fn an_error_notice_is_an_alert_and_a_long_reason_wraps_inside_what_holds_it(
        cx: &mut TestAppContext,
    ) {
        let reason = "the server at https://prod-eu-1.example.test:6443 closed the connection \
                      before it answered, after three attempts over thirty seconds";
        let window = alone(cx, move || {
            ErrorNotice::new("pods-error", reason).into_any_element()
        });
        see(cx, window, |window, _| {
            let notice = window.find("pods-error");
            assert_eq!(notice.role(), Some(Role::Alert));
            assert_eq!(notice.label(), Some(reason));
            assert_eq!(drawn(window), [reason]);
            // The holder is 300 wide at most: the reason took several lines
            // and did not push past it.
            let bounds = notice.bounds();
            assert!(
                bounds.size.width <= px(300.) && bounds.size.height > px(60.),
                "{bounds:?}"
            );
        });
    }

    #[gpui_kit::test]
    fn a_read_failure_says_what_failed_and_why_and_its_button_tries_again(cx: &mut TestAppContext) {
        let tries = Rc::new(Cell::new(0));
        let counted = tries.clone();
        let window = alone(cx, move || {
            let counted = counted.clone();
            ReadFailure::new(
                "The pods could not be listed.",
                "list pods timed out",
                move |_, _, _| counted.set(counted.get() + 1),
            )
            .into_any_element()
        });
        see(cx, window, |window, cx| {
            assert_eq!(
                drawn(window),
                ["The pods could not be listed.", "list pods timed out"]
            );
            let said = window.find("page-state");
            assert_eq!(said.role(), Some(Role::Status));
            assert_eq!(said.label(), Some("The pods could not be listed."));
            let reason = window.find("load-error");
            assert_eq!(reason.role(), Some(Role::Alert));
            assert_eq!(reason.label(), Some("list pods timed out"));
            // Read top to bottom: what, why, what to do about it.
            let retry = window.find("retry");
            assert_eq!(retry.label(), Some("Try again"));
            assert!(said.bounds().bottom() <= reason.bounds().top());
            assert!(reason.bounds().bottom() <= retry.bounds().top());

            window.click("retry", cx);
        });
        assert_eq!(tries.get(), 1);
    }

    #[gpui_kit::test]
    fn a_status_mark_draws_a_dot_and_then_its_word(cx: &mut TestAppContext) {
        let window = alone(cx, || {
            StatusMark::new("CrashLoopBackOff", Tone::Danger).into_any_element()
        });
        see(cx, window, |window, _| {
            assert_eq!(drawn(window), ["CrashLoopBackOff"]);
            let dot = window.find("status-dot").bounds();
            assert_eq!(dot.size, size(px(7.), px(7.)));
            let word = texts(window)[0].bounds();
            assert!(dot.right() < word.left(), "{dot:?} {word:?}");
            // The dot sits in the middle of the word's line.
            assert!(dot.top() > word.top() && dot.bottom() < word.bottom());
        });
    }

    #[gpui_kit::test]
    fn a_status_marks_dot_takes_the_themes_colour_for_its_tone(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let colours = [Tone::Success, Tone::Warning, Tone::Danger, Tone::Neutral]
                .map(|tone| StatusMark::dot(tone, cx));
            let theme = cx.theme();
            assert_eq!(
                colours,
                [
                    theme.success,
                    theme.warning,
                    theme.danger,
                    theme.muted_foreground
                ]
            );
            // Four tones, four colours: none stands in for another.
            for (ix, colour) in colours.iter().enumerate() {
                assert!(!colours[..ix].contains(colour), "{colours:?}");
            }
        });
    }

    #[gpui_kit::test]
    fn an_error_notice_keeps_a_very_long_reason_to_a_few_lines_and_scrolls_the_rest(
        cx: &mut TestAppContext,
    ) {
        let reason = (1..=60)
            .map(|n| format!("/home/dev/.kube/cluster-{n}.yaml"))
            .collect::<Vec<_>>()
            .join(", ");
        let said = reason.clone();
        let window = alone(cx, move || {
            ErrorNotice::new("pods-error", said.clone()).into_any_element()
        });
        let text_bottom = |window: &Window| texts(window)[0].bounds().bottom();
        see(cx, window, |window, cx| {
            let notice = window.find("pods-error");
            // A screen reader is still told all of it.
            assert_eq!(notice.label(), Some(reason.as_str()));
            let bounds = notice.bounds();
            assert!(bounds.size.height <= px(160.), "{bounds:?}");
            assert!(text_bottom(window) > bounds.bottom());
            window.scroll(
                "pods-error",
                ScrollDelta::Pixels(point(px(0.), px(-4000.))),
                cx,
            );
        });
        see(cx, window, |window, _| {
            let bounds = window.find("pods-error").bounds();
            assert!(
                text_bottom(window) <= bounds.bottom(),
                "{:?} {bounds:?}",
                text_bottom(window)
            );
        });
    }

    /// A pane about `name` beside a page, in a holder as wide as the window.
    fn beside(name: &'static str, closed: Rc<Cell<usize>>) -> AnyElement {
        beside_in(600., name, closed)
    }

    /// The same, in a holder `wide`.
    fn beside_in(wide: f32, name: &'static str, closed: Rc<Cell<usize>>) -> AnyElement {
        let pane = SidePane::new("pane", name, "Pod · payments", move |_, _, _| {
            closed.set(closed.get() + 1)
        })
        .child(Facts::new("facts").fact("Node", "worker-1"));
        // A row that does not stretch what it holds.
        gpui_kit::base::h_flex()
            .w(px(wide))
            .h(px(300.))
            .child(div().id("page").test_support().flex_1())
            .child(pane)
            .into_any_element()
    }

    #[gpui_kit::test]
    fn a_side_pane_names_the_thing_it_is_about_and_holds_what_a_page_puts_in_it(
        cx: &mut TestAppContext,
    ) {
        let window = alone(cx, || beside("ledger-worker", Rc::default()));
        see(cx, window, |window, _| {
            let pane = window.find("pane");
            assert_eq!(pane.role(), Some(Role::Complementary));
            assert_eq!(pane.label(), Some("ledger-worker, Pod · payments"));
            assert_eq!(
                drawn(window),
                ["ledger-worker", "Pod · payments", "Node", "worker-1"]
            );
            // What the page put in it is inside it, under the heading.
            let (facts, heading) = (window.find("facts").bounds(), texts(window)[1].bounds());
            assert!(facts.top() > heading.bottom());
            assert!(facts.left() > pane.bounds().left() && facts.right() <= pane.bounds().right());
        });
    }

    #[gpui_kit::test]
    fn a_side_pane_closes_by_a_button_that_says_so(cx: &mut TestAppContext) {
        let closed = Rc::new(Cell::new(0));
        let window = alone(cx, {
            let closed = closed.clone();
            move || beside("ledger-worker", closed.clone())
        });
        see(cx, window, |window, cx| {
            let close = window.find("pane-close");
            assert_eq!(close.role(), Some(Role::Button));
            assert_eq!(close.label(), Some("Close"));
            window.click("pane-close", cx);
        });
        assert_eq!(closed.get(), 1);
    }

    #[gpui_kit::test]
    fn a_side_pane_is_as_wide_as_the_design_draws_it_whatever_its_name_and_fills_the_height(
        cx: &mut TestAppContext,
    ) {
        let long = "ledger-worker-with-a-name-far-too-long-for-any-pane-7f8847c54d-qvqmz";
        // Wider than the window it is drawn in: only where it is matters.
        let window = alone(cx, move || beside_in(1000., long, Rc::default()));
        see(cx, window, |window, _| {
            let (pane, page) = (window.find("pane").bounds(), window.find("page").bounds());
            assert_eq!(pane.size.width, px(372.));
            assert_eq!(pane.size.height, px(300.));
            // Beside the page, which has the rest of the width.
            assert_eq!(pane.left(), page.right());
            assert_eq!(page.size.width, px(1000. - 372.));
            // The name is whole, on more lines than one, and not under the
            // button.
            let (name, about) = (texts(window)[0].bounds(), texts(window)[1].bounds());
            assert!(name.left() > pane.left());
            assert!(name.right() <= window.find("pane-close").bounds().left());
            assert!(name.size.height > about.size.height * 1.5);
        });
    }

    /// Where there is not the room for the design's width, the page keeps
    /// the larger part: the pane is never more than two fifths.
    #[gpui_kit::test]
    fn a_side_pane_leaves_the_page_the_larger_part_of_a_narrow_holder(cx: &mut TestAppContext) {
        let window = alone(cx, || beside_in(600., "ledger-worker", Rc::default()));
        see(cx, window, |window, cx| {
            let (pane, page) = (window.find("pane").bounds(), window.find("page").bounds());
            assert_eq!(pane.size.width, px(240.));
            assert_eq!(page.size.width, px(360.));
            assert_eq!(pane.left(), page.right());
            // Its button is still inside it.
            let close = window.find("pane-close").bounds();
            assert!(close.right() < pane.right(), "{close:?} {pane:?}");
            let _ = cx;
        });
    }

    #[gpui_kit::test]
    fn facts_put_each_name_beside_its_value_in_order_and_never_break_a_long_value(
        cx: &mut TestAppContext,
    ) {
        let server = "https://a-very-long-cluster-name.eu-central-1.example.test:6443/with/a/path";
        let window = alone(cx, move || {
            Facts::new("facts")
                .fact("Context", "prod-eu-1")
                .fact("Server", server)
                .into_any_element()
        });
        see(cx, window, |window, _| {
            assert_eq!(drawn(window), ["Context", "prod-eu-1", "Server", server]);
            let rows = texts(window);
            let [name, value, long_name, long_value] = &rows[..] else {
                panic!("{} texts", rows.len())
            };
            assert_eq!(name.bounds().top(), value.bounds().top());
            assert!(value.bounds().left() > name.bounds().right());
            // Names share one column, so the values line up.
            assert_eq!(value.bounds().left(), long_value.bounds().left());
            // One line, though the holder is narrower than the address.
            assert_eq!(long_value.bounds().size.height, name.bounds().size.height);
            assert!(long_value.bounds().size.width > px(300.));
            assert_eq!(long_name.bounds().top(), long_value.bounds().top());
            assert!(window.find("facts").bounds().size.width <= px(300.));
        });
    }

    /// A figure that is a share of something draws the design's meter, a
    /// bar filled by the share, and says the share after it.
    #[gpui_kit::test]
    fn a_figure_that_is_a_share_draws_a_meter_and_says_the_share(cx: &mut TestAppContext) {
        let window = alone(cx, || {
            div()
                .w(px(300.))
                .child(Stat::new("cpu", "CPU in use", "4.1 of 72 cores").meter(6))
                .into_any_element()
        });
        see(cx, window, |window, _| {
            assert_eq!(drawn(window), ["CPU IN USE", "4.1 of 72 cores", "6%"]);
            let tile = window.find("cpu");
            assert_eq!(tile.label(), Some("CPU in use: 4.1 of 72 cores, 6%"));
            let (meter, share) = (
                window.find("stat-meter").bounds(),
                texts(window)[2].bounds(),
            );
            // The bar, then the share beside it, under the figure.
            assert!(meter.size.width >= px(60.) && meter.size.height <= px(8.));
            assert!(meter.right() <= share.left());
            assert!((meter.center().y - share.center().y).abs() <= px(1.));
            assert!(meter.top() >= texts(window)[1].bounds().bottom());
            assert!(tile.bounds().contains(&meter.origin));
        });
    }

    #[gpui_kit::test]
    fn a_figure_says_what_it_counts_how_many_and_how_that_stands(cx: &mut TestAppContext) {
        let window = alone(cx, || {
            div()
                .child(Stat::new("nodes", "Nodes", "3").stands("All ready", Tone::Success))
                .child(Stat::new("pods", "Pods running", "30"))
                .into_any_element()
        });
        see(cx, window, |window, _| {
            // What it counts is drawn in capitals, as the design's tiles.
            assert_eq!(
                drawn(window),
                ["NODES", "3", "All ready", "PODS RUNNING", "30"]
            );
            // One thing to a screen reader, said whole.
            let tile = window.find("nodes");
            assert_eq!(tile.role(), Some(Role::Group));
            assert_eq!(tile.label(), Some("Nodes: 3, All ready"));
            assert_eq!(window.find("pods").label(), Some("Pods running: 30"));

            let rows = texts(window);
            let [counts, figure, stands] = [0, 1, 2].map(|ix| rows[ix].bounds());
            // What it counts, the figure under it and larger, then how it
            // stands, after the dot of its tone.
            assert!(counts.bottom() <= figure.top() && figure.bottom() <= stands.top());
            assert!(
                figure.size.height >= counts.size.height * 1.5,
                "{figure:?} {counts:?}"
            );
            assert_eq!(counts.left(), figure.left());
            let dot = window.within("nodes").find("status-dot").bounds();
            assert!(dot.left() >= counts.left() && dot.right() < stands.left());
            // One without that line has no dot either.
            assert!(window.within("pods").try_find("status-dot").is_none());
            for text in [counts, figure, stands] {
                assert!(tile.bounds().contains(&text.origin), "{text:?}");
            }
        });
    }

    #[gpui_kit::test]
    fn figures_stand_side_by_side_between_two_lines_each_with_room_for_itself(
        cx: &mut TestAppContext,
    ) {
        let window = alone(cx, || {
            div()
                .w(px(300.))
                .child(Stats::new(
                    "figures",
                    [
                        Stat::new("nodes", "Nodes", "3").stands("All ready", Tone::Success),
                        Stat::new("pods", "Pods", "38"),
                    ],
                ))
                .into_any_element()
        });
        see(cx, window, |window, _| {
            let (nodes, pods) = (window.find("nodes").bounds(), window.find("pods").bounds());
            assert_eq!(nodes.top(), pods.top());
            // Room for a figure and its line, though a fifth of what holds
            // them is less; and a line between the two, not a gap.
            assert!(nodes.size.width > px(60.), "{nodes:?}");
            let line = texts(window)[2].bounds();
            assert!(line.right() <= nodes.right(), "{line:?} {nodes:?}");
            assert_eq!(pods.left() - nodes.right(), px(1.));
            // The row is as tall as its tallest figure, with a line over
            // and under it.
            let row = window.find("figures").bounds();
            assert_eq!(row.size.height, nodes.size.height + px(2.));
            assert_eq!(row.size.width, px(300.));
        });
    }

    /// Figures that say more than the row is wide give way: none leaves the
    /// row, and how one stands goes onto a second line inside its own tile.
    #[gpui_kit::test]
    fn figures_that_say_more_than_the_row_is_wide_wrap_inside_it(cx: &mut TestAppContext) {
        const LONG: &str = "At least 2000 not ready, 2000 cordoned";
        let window = alone(cx, || {
            div()
                .w(px(300.))
                .child(Stats::new(
                    "figures",
                    [
                        Stat::new("nodes", "Nodes", "2000+").stands(LONG, Tone::Danger),
                        Stat::new("pods", "Pods", "123456")
                            .stands("At least 200 not ready", Tone::Danger),
                    ],
                ))
                .into_any_element()
        });
        see(cx, window, |window, _| {
            let row = window.find("figures").bounds();
            assert_eq!(row.size.width, px(300.));
            let (nodes, pods) = (window.find("nodes").bounds(), window.find("pods").bounds());
            assert!(nodes.right() <= pods.left(), "{nodes:?} {pods:?}");
            assert!(pods.right() <= row.right(), "{pods:?} outside {row:?}");
            let said = texts(window);
            let long = said
                .iter()
                .find(|said| said.text() == LONG)
                .unwrap()
                .bounds();
            assert!(
                long.left() >= nodes.left() && long.right() <= nodes.right(),
                "{long:?} outside {nodes:?}"
            );
            assert!(long.size.height >= px(40.), "{long:?}");
            // The dot is beside the first of its lines, not between them.
            let dot = window.within("nodes").find("status-dot").bounds();
            assert_eq!(dot.top() - long.top(), px(6.5));
            // The row is as tall as the taller tile, and both run its height.
            assert_eq!(
                row.size.height,
                nodes.size.height.max(pods.size.height) + px(2.)
            );
        });
    }

    #[gpui_kit::test]
    fn a_section_is_headed_by_its_title_with_a_note_beside_it(cx: &mut TestAppContext) {
        let window = alone(cx, || {
            div()
                .w(px(300.))
                .child(SectionHead::new("Control plane"))
                .child(SectionHead::new("Objects by kind").note("In every namespace"))
                .child(SectionHead::new("Node versions").divided())
                .into_any_element()
        });
        see(cx, window, |window, _| {
            assert_eq!(
                drawn(window),
                [
                    "Control plane",
                    "Objects by kind",
                    "In every namespace",
                    "Node versions"
                ]
            );
            let heads = window.find_all_by_role(Role::Heading);
            let said: Vec<_> = heads.iter().filter_map(|head| head.label()).collect();
            assert_eq!(said, ["Control plane", "Objects by kind", "Node versions"]);
            // One that follows a section's content has a line over it too.
            assert_eq!(
                heads[2].bounds().size.height,
                heads[0].bounds().size.height + px(1.)
            );
            // A band across what holds it, the same height with a note and
            // without.
            let (plain, noted) = (heads[0].bounds(), heads[1].bounds());
            assert_eq!(plain.size.width, px(300.));
            assert_eq!(plain.size.height, noted.size.height);
            assert_eq!(noted.top(), plain.bottom());
            let rows = texts(window);
            let (title, note) = (rows[1].bounds(), rows[2].bounds());
            assert!(title.right() < note.left(), "{title:?} {note:?}");
            assert!(title.top() < note.bottom() && note.top() < title.bottom());
        });
    }

    #[test]
    fn what_could_not_be_read_is_said_once_for_each_reason() {
        let failed = |what: &str, why: &str| (what.to_string(), why.to_string());
        assert_eq!(unread(&[]), []);
        // One capability's reason inside another's words is one reason: a
        // cluster that cannot be reached is said once, in the words met
        // first. (What a real one answers, with the server down.)
        let down = "ServiceError: client error (Connect)";
        assert_eq!(
            unread(&[
                failed("the nodes", down),
                failed("the counts", &format!("the cluster did not answer: {down}")),
                failed("the pods", down),
            ]),
            [failed(
                "The nodes, the counts and the pods could not be read.",
                down
            )]
        );
        // A part that gave no reason is not every other reason's.
        assert_eq!(
            unread(&[
                failed("the nodes", ""),
                failed("the pods", "connection refused"),
                failed("the counts", ""),
            ]),
            [
                failed("The nodes and the counts could not be read.", ""),
                failed("The pods could not be read.", "connection refused"),
            ]
        );
        // A part is named once, though its reason is inside two others.
        assert_eq!(
            unread(&[
                failed("the nodes", &format!("list nodes: {down}")),
                failed("the counts", &format!("the cluster did not answer: {down}")),
                failed("the pods", down),
            ]),
            [
                failed(
                    "The nodes and the pods could not be read.",
                    &format!("list nodes: {down}")
                ),
                failed(
                    "The counts could not be read.",
                    &format!("the cluster did not answer: {down}")
                ),
            ]
        );
        assert_eq!(
            unread(&[
                failed("the counts", &format!("the cluster did not answer: {down}")),
                failed("the pods", down),
                failed("the nodes", "nodes is forbidden"),
            ]),
            [
                failed(
                    "The counts and the pods could not be read.",
                    &format!("the cluster did not answer: {down}")
                ),
                failed("The nodes could not be read.", "nodes is forbidden"),
            ]
        );
        assert_eq!(
            unread(&[failed("the nodes", "connection refused")]),
            [failed("The nodes could not be read.", "connection refused")]
        );
        assert_eq!(
            unread(&[
                failed("the server's version", "connection refused"),
                failed("the nodes", "connection refused"),
                failed("the count of Services", "services is forbidden"),
                failed("the pods", "connection refused"),
            ]),
            [
                failed(
                    "The server's version, the nodes and the pods could not be read.",
                    "connection refused"
                ),
                failed(
                    "The count of Services could not be read.",
                    "services is forbidden"
                ),
            ]
        );
    }

    #[gpui_kit::test]
    fn a_line_view_is_called_what_it_holds(cx: &mut TestAppContext) {
        let scroll = LogView::scroll();
        let window = alone(cx, move || {
            div()
                .flex()
                .flex_col()
                .w(px(280.))
                .h(px(300.))
                .child(LogView::new("yaml", "kind: Pod\n", &scroll).called("Manifest"))
                .into_any_element()
        });
        see(cx, window, |window, _| {
            assert_eq!(window.find("yaml").label(), Some("Manifest, 1 line"));
        });
    }

    /// A manifest can be twenty thousand lines, and every line drawn on
    /// every frame took over a second a frame.
    #[gpui_kit::test]
    fn only_the_lines_in_view_are_drawn_however_many_there_are(cx: &mut TestAppContext) {
        let scroll = LogView::scroll();
        let mut text = String::new();
        for at in 0..20_000 {
            text.push_str(&format!("    key-{at}: value\n"));
        }
        let window = alone(cx, move || {
            div()
                .flex()
                .flex_col()
                .w(px(280.))
                .h(px(300.))
                .child(LogView::new("log", text.clone(), &scroll))
                .into_any_element()
        });
        see(cx, window, |window, _| {
            assert_eq!(window.find("log").label(), Some("Log, 20000 lines"));
            let said = texts(window);
            assert!(said.len() < 200, "{} lines drawn", said.len());
            // What a line is set in by is kept: YAML means nothing without it.
            assert_eq!(said[0].text(), "    key-0: value");
        });
    }

    /// Five hundred lines are not read with a pointer alone.
    #[gpui_kit::test]
    fn a_log_that_holds_the_keyboard_scrolls_by_it(cx: &mut TestAppContext) {
        let scroll = LogView::scroll();
        let mut text = String::from("first\n");
        for at in 0..200 {
            text.push_str(&format!("line {at}\n"));
        }
        text.push_str("last\n");
        let focus = cx.update(|cx| cx.focus_handle());
        let (handle, keys) = (scroll.clone(), focus.clone());
        let window = alone(cx, move || {
            div()
                .flex()
                .flex_col()
                .w(px(280.))
                .h(px(300.))
                .child(LogView::new("log", text.clone(), &handle).keys(&keys))
                .into_any_element()
        });
        see(cx, window, |window, cx| {
            assert_eq!(window.find("log").focused(), Some(false));
            focus.focus(window, cx);
        });
        let press = |cx: &mut TestAppContext, key: &str| {
            see(cx, window, |window, cx| window.press(key, cx));
            let shows = see(cx, window, |window, _| drawn(window));
            let shows = |line: &str| shows.contains(&line.to_string());
            (shows("first"), shows("last"))
        };
        see(cx, window, |window, _| {
            assert_eq!(window.find("log").focused(), Some(true))
        });
        assert_eq!(press(cx, "end"), (false, true));
        assert_eq!(press(cx, "home"), (true, false));
        assert_eq!(at(&scroll), px(0.));
        // An arrow moves by a line, a page key by what is in view.
        press(cx, "down");
        let line = at(&scroll);
        assert!(line > px(10.) && line < px(40.), "{line:?}");
        press(cx, "pagedown");
        assert!(at(&scroll) > px(250.), "{:?}", at(&scroll));
        press(cx, "pageup");
        assert_eq!(at(&scroll), line);
        // And not past either end.
        press(cx, "up");
        press(cx, "up");
        assert_eq!(at(&scroll), px(0.));
        assert_eq!(press(cx, "end"), (false, true));
        let end = at(&scroll);
        assert_eq!(press(cx, "pagedown"), (false, true));
        assert_eq!(at(&scroll), end);
    }

    /// How far down a log is scrolled.
    fn at(scroll: &gpui_kit::ListState) -> gpui_kit::Pixels {
        -scroll.scroll_px_offset_for_scrollbar().y
    }

    /// One line can be a megabyte, and a megabyte laid out again on every
    /// frame stalls the window.
    #[gpui_kit::test]
    fn a_line_too_long_to_draw_is_cut_and_says_how_much_of_it_is_not_shown(
        cx: &mut TestAppContext,
    ) {
        let scroll = LogView::scroll();
        // Not cut inside a character.
        let text = format!("{}\nshort\n", "é".repeat(50_000));
        let window = alone(cx, move || {
            div()
                .flex()
                .flex_col()
                .w(px(280.))
                .h(px(300.))
                .child(LogView::new("log", text.clone(), &scroll))
                .into_any_element()
        });
        see(cx, window, |window, _| {
            assert_eq!(window.find("log").label(), Some("Log, 2 lines"));
            let said = texts(window);
            let said: Vec<&str> = said.iter().map(|one| one.text()).collect();
            let cut = format!(
                "{} … 40000 more characters of this line are not shown",
                "é".repeat(10_000)
            );
            assert!(
                said.contains(&cut.as_str()),
                "{:?}",
                said.iter().map(|one| one.len()).collect::<Vec<_>>()
            );
        });
        // As long as is drawn is drawn whole.
        let whole = "y".repeat(10_000);
        assert_eq!(super::shown(&whole), whole);
    }

    #[gpui_kit::test]
    fn a_log_is_drawn_line_for_line_inside_its_room_and_scrolls_to_its_newest_line(
        cx: &mut TestAppContext,
    ) {
        let scroll = LogView::scroll();
        let long = "x".repeat(3000);
        let mut text = format!("first\n\n\tindented \u{1b}[31mred\u{1b}[0m\n{long}\n");
        for at in 0..60 {
            text.push_str(&format!("line {at}\n"));
        }
        text.push_str("last\n");
        let handle = scroll.clone();
        let window = alone(cx, move || {
            div()
                .flex()
                .flex_col()
                .w(px(280.))
                .h(px(300.))
                .child(LogView::new("log", text.clone(), &handle))
                .into_any_element()
        });
        see(cx, window, |window, _| {
            let log = window.find("log");
            // A line that ends the text is not one more, empty, line.
            assert_eq!(log.label(), Some("Log, 65 lines"));
            let room = log.bounds();
            assert_eq!((room.size.width, room.size.height), (px(280.), px(300.)));
            let said = texts(window);
            let at = |text: &str| {
                let one = said.iter().find(|one| one.text() == text);
                one.unwrap_or_else(|| panic!("no {text:?}")).bounds()
            };
            // An empty line takes a line's room: the third starts two down.
            let (first, third) = (at("first"), at("\tindented \u{1b}[31mred\u{1b}[0m"));
            assert_eq!(third.top() - first.top(), first.size.height * 2.);
            // The long line goes on to the next lines, inside the log.
            let long = at(&long);
            assert!(long.size.height > first.size.height * 10., "{long:?}");
            for one in &said {
                let one = one.bounds();
                assert!(
                    one.left() >= room.left() && one.right() <= room.right(),
                    "{one:?} outside {room:?}"
                );
            }
            assert!(!drawn(window).contains(&"last".to_string()));
        });
        scroll.scroll_to_end();
        see(cx, window, |window, _| {
            let room = window.find("log").bounds();
            let last = texts(window);
            let last = last.iter().find(|one| one.text() == "last").unwrap();
            assert!(last.visible());
            assert!(
                last.bounds().bottom() <= room.bottom(),
                "{:?} {room:?}",
                last.bounds()
            );
        });
    }

    #[gpui_kit::test]
    fn what_was_not_read_is_said_over_its_reason_each_with_an_id_of_its_own(
        cx: &mut TestAppContext,
    ) {
        let reason = "nodes is forbidden: User \"dev\" cannot list resource \"nodes\"";
        let window = alone(cx, move || {
            Unread::new("unread-0", "The nodes could not be read.", reason).into_any_element()
        });
        see(cx, window, |window, _| {
            assert_eq!(drawn(window), ["The nodes could not be read.", reason]);
            let (said, why) = (window.find("unread-0"), window.find("unread-0-reason"));
            assert_eq!(said.role(), Some(Role::Status));
            assert_eq!(said.label(), Some("The nodes could not be read."));
            assert_eq!(why.role(), Some(Role::Alert));
            assert_eq!(why.label(), Some(reason));
            assert!(said.bounds().bottom() < why.bounds().top());
            assert!(why.bounds().size.width <= px(300.));
        });
    }

    #[gpui_kit::test]
    fn a_counted_row_names_a_thing_says_how_many_and_opens_it_from_the_pointer_or_the_keyboard(
        cx: &mut TestAppContext,
    ) {
        let opened = Rc::new(Cell::new(0));
        let count = opened.clone();
        let window = alone(cx, move || {
            let (first, second) = (count.clone(), count.clone());
            div()
                .w(px(300.))
                .child(CountRow::new("count-pods", "Pods", "38", move |_, _, _| {
                    first.set(first.get() + 1)
                }))
                .child(CountRow::new(
                    "count-services",
                    "Services",
                    "Could not be counted",
                    move |_, _, _| second.set(second.get() + 100),
                ))
                .into_any_element()
        });
        see(cx, window, |window, cx| {
            assert_eq!(
                drawn(window),
                ["Pods", "38", "Services", "Could not be counted"]
            );
            let row = window.find("count-pods");
            assert_eq!(row.role(), Some(Role::Button));
            assert_eq!(row.label(), Some("Pods, 38"));
            assert_eq!(
                window.find("count-services").label(),
                Some("Services, Could not be counted")
            );
            // As wide as what holds it: the name at one end, the count at
            // the other, on one line.
            assert_eq!(row.bounds().size.width, px(300.));
            let rows = texts(window);
            let (name, count) = (rows[0].bounds(), rows[1].bounds());
            assert!(name.right() < count.left());
            assert!(count.right() > row.bounds().right() - px(24.), "{count:?}");
            assert!(name.top() < count.bottom() && count.top() < name.bottom());
            window.click("count-pods", cx);
        });
        assert_eq!(opened.get(), 1);
        // Tab reaches the rows in order, and Enter presses the one it is on.
        see(cx, window, |window, cx| {
            window.press("tab", cx);
            window.press("tab", cx);
        });
        see(cx, window, |window, cx| {
            assert_eq!(window.find("count-services").focused(), Some(true));
            window.press("enter", cx);
        });
        assert_eq!(opened.get(), 101);
    }

    #[gpui_kit::test]
    fn a_state_line_kept_to_one_line_is_cut_where_it_does_not_fit_and_still_said_whole(
        cx: &mut TestAppContext,
    ) {
        let long = "arn:aws:eks:eu-central-1:000000000000:cluster/a-very-long-cluster-name · eks · v1.36.1";
        let window = alone(cx, move || {
            div()
                .child(StateLine::new("wrapped", long))
                .child(StateLine::new("cut", long).one_line())
                .into_any_element()
        });
        see(cx, window, |window, _| {
            let (wrapped, cut) = (window.find("wrapped"), window.find("cut"));
            // Left alone it goes on to more lines; kept to one, it does not.
            assert!(
                wrapped.bounds().size.height >= px(40.),
                "{:?}",
                wrapped.bounds()
            );
            assert_eq!(cut.bounds().size.height, px(20.));
            assert!(cut.bounds().size.width <= px(300.), "{:?}", cut.bounds());
            assert_eq!(cut.label(), Some(long));
        });
    }

    /// A reader is taken to what they choose, once, and the field is
    /// empty again for the next place: it is a way there, not a setting.
    #[gpui_kit::test]
    fn go_to_offers_every_name_and_says_the_one_chosen_then_waits_for_the_next(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let mut made = None;
        let window = cx.open_window(size(px(600.), px(400.)), |window, cx| {
            let go = cx.new(|cx| GoTo::new(window, cx));
            made = Some(go.clone());
            Root::new(go, window, cx)
        });
        let go = made.unwrap();
        let went = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let went = went.clone();
            cx.subscribe(&go, move |_, to: &Went, _| {
                went.borrow_mut().push(to.0.clone())
            })
            .detach()
        });
        see(cx, window, |window, cx| {
            go.update(cx, |go, cx| {
                go.offer(names(&["Pods", "Nodes", "beta"]), window, cx)
            })
        });
        see(cx, window, |window, _| {
            let field = window.find("go-to");
            assert_eq!(field.label(), Some("Go to anything by name"));
            assert_eq!(field.role(), Some(Role::Group));
        });

        press(cx, window, None);
        see(cx, window, |window, _| {
            assert_eq!(offered(window), ["Pods", "Nodes", "beta"])
        });
        // What a reader typed outlives the same names being offered again,
        // as a screen does on every draw.
        see(cx, window, |window, cx| window.input("no", cx));
        see(cx, window, |window, cx| {
            go.update(cx, |go, cx| {
                go.offer(names(&["Pods", "Nodes", "beta"]), window, cx)
            })
        });
        see(cx, window, |window, _| {
            assert_eq!(offered(window), ["Nodes"])
        });
        press(cx, window, Some("Nodes"));
        assert_eq!(*went.borrow(), ["Nodes"]);
        // Nothing stays chosen, so the same place can be gone to again.
        press(cx, window, None);
        // Nor does what was typed: everything is offered again.
        see(cx, window, |window, _| {
            assert_eq!(offered(window), ["Pods", "Nodes", "beta"])
        });
        press(cx, window, Some("Nodes"));
        assert_eq!(*went.borrow(), ["Nodes", "Nodes"]);
    }

    type Said = Rc<RefCell<Vec<Vec<String>>>>;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|one| one.to_string()).collect()
    }

    /// A namespace picker alone in a window with `chosen` chosen, and what
    /// it says a reader chose, in order.
    fn picker(
        cx: &mut TestAppContext,
        chosen: &[&str],
    ) -> (WindowHandle<Root>, Entity<NamespacePicker>, Said) {
        cx.update(gpui_kit::init);
        let mut made = None;
        let window = cx.open_window(size(px(600.), px(400.)), |window, cx| {
            let picker = cx.new(|cx| NamespacePicker::new(&names(chosen), window, cx));
            made = Some(picker.clone());
            Root::new(picker, window, cx)
        });
        let picker = made.unwrap();
        let said = Said::default();
        cx.update(|cx| {
            let said = said.clone();
            cx.subscribe(&picker, move |_, chosen: &Chosen, _| {
                said.borrow_mut().push(chosen.0.clone())
            })
            .detach()
        });
        (window, picker, said)
    }

    fn offer(
        cx: &mut TestAppContext,
        window: WindowHandle<Root>,
        picker: &Entity<NamespacePicker>,
        namespaces: &[&str],
    ) {
        see(cx, window, |window, cx| {
            picker.update(cx, |picker, cx| {
                picker.offer(&names(namespaces), window, cx)
            })
        });
    }

    /// Press what a screen reader calls `label`, or the picker itself to open
    /// it.
    fn press(cx: &mut TestAppContext, window: WindowHandle<Root>, label: Option<&str>) {
        see(cx, window, |window, cx| {
            let at = match label {
                Some(label) => window.find_by_label(label),
                None => window.find_all_by_role(Role::ComboBox).remove(0),
            }
            .bounds()
            .center();
            window.pointer_down(at, MouseButton::Left, cx);
            window.pointer_up(at, MouseButton::Left, cx);
        });
    }

    /// Each namespace the open picker offers. Which of them are ticked is the
    /// kit's to draw from what is chosen, and it tells a test, and a screen
    /// reader, nothing of it: what is chosen is read off the picker's name.
    fn offered(window: &Window) -> Vec<String> {
        window
            .find_all_by_role(Role::ListItem)
            .iter()
            .map(|row| row.label().unwrap().to_string())
            .collect()
    }

    #[gpui_kit::test]
    fn a_namespace_picker_says_all_namespaces_until_one_is_chosen(cx: &mut TestAppContext) {
        let (window, picker, _) = picker(cx, &[]);
        offer(cx, window, &picker, &["payments", "checkout"]);

        see(cx, window, |window, _| {
            let all = window.find("namespaces");
            assert_eq!(all.label(), Some("Namespaces: all"));
            assert_eq!(all.role(), Some(Role::Group));
            // Nothing to go back from.
            assert!(window.try_find("clean").is_none());
        });
    }

    #[gpui_kit::test]
    fn an_open_namespace_picker_offers_each_namespace_the_cluster_has_to_search_among(
        cx: &mut TestAppContext,
    ) {
        let (window, picker, _) = picker(cx, &["checkout"]);
        offer(
            cx,
            window,
            &picker,
            &["payments", "checkout", "kube-system"],
        );

        press(cx, window, None);

        see(cx, window, |window, _| {
            assert_eq!(offered(window), ["payments", "checkout", "kube-system"]);
            assert_eq!(
                window.find("namespaces").label(),
                Some("Namespaces: checkout")
            );
            // The count is of what the cluster has.
            assert!(window.try_find_by_label("Filter 3 namespaces").is_some());
        });
    }

    #[gpui_kit::test]
    fn a_tick_in_a_namespace_picker_says_what_is_chosen_now_and_leaves_it_open(
        cx: &mut TestAppContext,
    ) {
        let (window, picker, said) = picker(cx, &[]);
        offer(
            cx,
            window,
            &picker,
            &["payments", "checkout", "kube-system"],
        );
        press(cx, window, None);

        press(cx, window, Some("checkout"));
        press(cx, window, Some("payments"));
        press(cx, window, Some("checkout"));

        assert_eq!(
            *said.borrow(),
            [
                names(&["checkout"]),
                names(&["checkout", "payments"]),
                names(&["payments"]),
            ]
        );
        see(cx, window, |window, _| {
            assert_eq!(
                window.find("namespaces").label(),
                Some("Namespaces: payments")
            );
            assert_eq!(offered(window).len(), 3, "still open");
        });
    }

    #[gpui_kit::test]
    fn clearing_a_namespace_picker_goes_back_to_all_namespaces(cx: &mut TestAppContext) {
        let (window, picker, said) = picker(cx, &["payments", "checkout"]);
        offer(cx, window, &picker, &["payments", "checkout"]);
        see(cx, window, |window, _| {
            assert_eq!(
                window.find("namespaces").label(),
                Some("Namespaces: payments, checkout")
            );
        });

        see(cx, window, |window, cx| window.click("clean", cx));

        assert_eq!(*said.borrow(), [names(&[])]);
        see(cx, window, |window, _| {
            assert_eq!(window.find("namespaces").label(), Some("Namespaces: all"));
            assert!(window.try_find("clean").is_none());
        });
    }

    #[gpui_kit::test]
    fn a_screen_can_set_what_is_chosen_and_that_is_not_the_reader_choosing(
        cx: &mut TestAppContext,
    ) {
        let (window, picker, said) = picker(cx, &["payments"]);
        offer(cx, window, &picker, &["payments", "checkout"]);

        see(cx, window, |window, cx| {
            picker.update(cx, |picker, cx| {
                picker.choose(&names(&["checkout"]), window, cx)
            })
        });

        see(cx, window, |window, cx| {
            assert_eq!(
                window.find("namespaces").label(),
                Some("Namespaces: checkout")
            );
            assert_eq!(picker.read(cx).chosen(cx), ["checkout"]);
        });
        assert_eq!(*said.borrow(), Vec::<Vec<String>>::new());
    }

    /// A choice comes from the reader, not from what the cluster lists: one
    /// carried over from another screen is shown before the cluster has said
    /// which namespaces it has, and kept when it does not list that one.
    #[gpui_kit::test]
    fn a_chosen_namespace_is_shown_whether_or_not_the_cluster_lists_it(cx: &mut TestAppContext) {
        let (window, picker, said) = picker(cx, &["gone", "payments"]);
        see(cx, window, |window, _| {
            assert_eq!(
                window.find("namespaces").label(),
                Some("Namespaces: gone, payments")
            );
        });

        offer(cx, window, &picker, &["payments", "checkout"]);
        press(cx, window, None);

        see(cx, window, |window, _| {
            assert_eq!(
                window.find("namespaces").label(),
                Some("Namespaces: gone, payments")
            );
            // After the cluster's own, so those keep their places.
            assert_eq!(offered(window), ["payments", "checkout", "gone"]);
            assert!(window.try_find_by_label("Filter 2 namespaces").is_some());
        });
        // Being told what the cluster has is not the reader choosing.
        assert_eq!(*said.borrow(), Vec::<Vec<String>>::new());
    }
}
