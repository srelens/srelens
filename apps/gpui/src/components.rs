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
use gpui_kit::component::label::Label;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::{div, px, rgb, App, ClickEvent, ElementId, Hsla, Role, SharedString, Window};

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
}

impl StateLine {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
        }
    }
}

impl RenderOnce for StateLine {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .id(self.id)
            .test_support()
            .role(Role::Status)
            .aria_label(self.text.clone())
            .child(Label::new(self.text).text_color(cx.theme().muted_foreground))
    }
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
}

impl StatusMark {
    pub fn new(word: impl Into<SharedString>, tone: Tone) -> Self {
        Self {
            word: word.into(),
            tone,
        }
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
        h_flex()
            .gap(px(7.))
            .child(
                div()
                    .id("status-dot")
                    .test_support()
                    .flex_none()
                    .size(px(7.))
                    .rounded_full()
                    .bg(Self::dot(self.tone, cx)),
            )
            .child(Label::new(self.word).whitespace_nowrap())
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

#[cfg(test)]
mod tests {
    use gpui_kit::base::test_support::texts;
    use gpui_kit::base::Root;
    use gpui_kit::prelude::*;
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::TestSupportExt as _;
    use gpui_kit::{
        div, point, px, size, AnyElement, App, AppContext, Context, Role, ScrollDelta,
        TestAppContext, Window, WindowHandle,
    };

    use super::{ClusterMark, ErrorNotice, Facts, ReadFailure, StateLine, StatusMark};
    use crate::status::Tone;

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
}
