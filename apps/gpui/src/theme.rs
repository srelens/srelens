//! The 1.5 design's two grounds, handed to the kit as its own kind of theme.
//!
//! The colours live in `theme.json`, in the kit's theme-file format, so every
//! kit component is drawn from the design's tokens without this app restyling
//! any of them. Both grounds are registered whichever one is shown: the kit
//! reloads a mode's theme when it switches, and it must find the design's.

use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeMode, ThemeSet};
use gpui_kit::{rgb, App, Hsla, Rgba, WindowAppearance};
use serde_json::{Map, Value};

use crate::settings::{theme_mode, Mode};

/// Draw every window on the ground these settings name, following the
/// computer's own light or dark where they say to.
pub fn follow(values: &Map<String, Value>, cx: &mut App) {
    let system = match cx.window_appearance() {
        WindowAppearance::Light | WindowAppearance::VibrantLight => Mode::Light,
        WindowAppearance::Dark | WindowAppearance::VibrantDark => Mode::Dark,
    };
    apply(theme_mode(values, system), cx);
}

/// Draw every window on the design's ground for `mode`.
pub fn apply(mode: Mode, cx: &mut App) {
    let set: ThemeSet =
        serde_json::from_str(include_str!("theme.json")).expect("theme.json is a kit theme file");
    let shown = match mode {
        Mode::Dark => ThemeMode::Dark,
        Mode::Light => ThemeMode::Light,
    };
    Theme::update(cx, |theme| {
        // The ground being shown goes last: applying a theme switches to it.
        let (shown, other): (Vec<_>, Vec<_>) = set
            .themes
            .into_iter()
            .partition(|config| config.mode == shown);
        for config in other.into_iter().chain(shown) {
            theme.apply_config(&Rc::new(config));
        }
    });
}

/// The colour to write in on a mark of this colour: the darker or the
/// lighter ink, whichever is easier to read there.
pub fn ink_on(color: Hsla) -> Hsla {
    let (dark, light): (Hsla, Hsla) = (rgb(0x0a0b0f).into(), rgb(0xffffff).into());
    if contrast(dark, color) >= contrast(light, color) {
        dark
    } else {
        light
    }
}

/// WCAG contrast between two solid colours.
pub fn contrast(one: Hsla, other: Hsla) -> f32 {
    let luminance = |color: Hsla| {
        let Rgba { r, g, b, .. } = color.into();
        let linear = |c: f32| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    };
    let (a, b) = (luminance(one), luminance(other));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::{rgb, Hsla, Rgba, TestAppContext};

    use super::{apply, contrast, ink_on};
    use crate::settings::Mode;

    fn hex(color: Hsla) -> String {
        let Rgba { r, g, b, .. } = color.into();
        let byte = |channel: f32| (channel * 255.0).round() as u8;
        format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b))
    }

    #[test]
    fn the_letters_on_a_mark_are_readable_whatever_its_colour() {
        let saved_by_hand = [0x000000, 0xffffff, 0x808080, 0x767676, 0x0000ff, 0xffff00];
        let defaults = [
            "prod-eu-1",
            "staging-us",
            "kind-srelens-demo",
            "a",
            "b",
            "c",
            "d",
            "e",
            "f",
            "g",
            "h",
            "i",
            "j",
        ]
        .map(crate::marks::color);
        for color in saved_by_hand.into_iter().chain(defaults) {
            let ground: Hsla = rgb(color).into();
            let ratio = contrast(ink_on(ground), ground);
            assert!(ratio >= 4.5, "the letters on #{color:06x} are {ratio:.2}:1");
        }
    }

    #[gpui_kit::test]
    fn dark_draws_the_designs_dark_ground(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply(Mode::Dark, cx);
            let theme = Theme::global(cx);
            assert!(theme.mode.is_dark());
            assert_eq!(hex(theme.background), "#111319");
            assert_eq!(hex(theme.title_bar), "#0a0b0f");
            assert_eq!(hex(theme.sidebar), "#0a0b0f");
            assert_eq!(hex(theme.status_bar), "#0a0b0f");
            assert_eq!(hex(theme.foreground), "#eceef3");
            assert_eq!(hex(theme.border), "#222632");
        });
    }

    #[gpui_kit::test]
    fn light_draws_the_designs_light_ground(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply(Mode::Light, cx);
            let theme = Theme::global(cx);
            assert!(!theme.mode.is_dark());
            assert_eq!(hex(theme.background), "#ffffff");
            assert_eq!(hex(theme.title_bar), "#eceef2");
            assert_eq!(hex(theme.sidebar), "#eceef2");
            assert_eq!(hex(theme.status_bar), "#eceef2");
            assert_eq!(hex(theme.foreground), "#14161c");
            assert_eq!(hex(theme.border), "#dfe2e8");
        });
    }

    #[gpui_kit::test]
    fn a_mode_switched_by_the_kit_lands_on_the_designs_other_ground(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply(Mode::Dark, cx);
            Theme::change(ThemeMode::Light, None, cx);
            assert_eq!(hex(Theme::global(cx).background), "#ffffff");
            assert_eq!(hex(Theme::global(cx).sidebar), "#eceef2");
            Theme::change(ThemeMode::Dark, None, cx);
            assert_eq!(hex(Theme::global(cx).background), "#111319");
        });
    }

    #[gpui_kit::test]
    fn text_is_readable_on_every_ground_it_is_drawn_on(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            for mode in [Mode::Dark, Mode::Light] {
                apply(mode, cx);
                let theme = Theme::global(cx);
                for (what, text, ground) in [
                    ("text on the page", theme.foreground, theme.background),
                    (
                        "quiet text on the page",
                        theme.muted_foreground,
                        theme.background,
                    ),
                    ("text on the frame", theme.sidebar_foreground, theme.sidebar),
                    (
                        "quiet text on the frame",
                        theme.muted_foreground,
                        theme.sidebar,
                    ),
                    (
                        "quiet text on a hovered row",
                        theme.muted_foreground,
                        theme.list_hover,
                    ),
                    (
                        "text on the chosen row",
                        theme.sidebar_accent_foreground,
                        theme.sidebar_accent,
                    ),
                    (
                        "text on a primary button",
                        theme.primary_foreground,
                        theme.primary,
                    ),
                ] {
                    let ratio = contrast(text, ground);
                    assert!(ratio >= 4.5, "{what} in {mode:?} is {ratio:.2}:1");
                }
            }
        });
    }
}
