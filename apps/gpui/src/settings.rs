//! What this app reads out of the settings document it shares with the Tauri
//! app (#1172): `settings.json`, served by the registry's `settings.get`.
//!
//! Read-only for now. The document's keys and shapes belong to the current
//! app, which wrote every one of them, so a value this build cannot read is
//! treated as absent and never rewritten.

use serde_json::{Map, Value};
use srelens_kube::contexts::ContextDto;

use crate::marks;

/// Where the current app keeps the theme, accent and density, as one object.
pub const APPEARANCE_KEY: &str = "srelens.next.appearance";

/// The two grounds the 1.5 design is drawn on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Dark,
    Light,
}

/// Where the current app keeps light, dark or "system" from before its themes
/// had names. It still reads it for a reader who has named no theme.
const OLDER_THEME_KEY: &str = "fl-theme-v2";

/// The ground to draw on, by the current app's own rule, so both apps open on
/// the same one: the theme the reader named, else their older choice of
/// light, dark or following the computer (`system`), else dark.
///
/// The current app has six themes and this design has two grounds, so each
/// theme maps to the ground it is drawn on there. A theme this build cannot
/// read counts as none named.
pub fn theme_mode(values: &Map<String, Value>, system: Mode) -> Mode {
    let text = |key: &str, field: &str| {
        values
            .get(key)
            .and_then(|value| value.get(field))
            .and_then(Value::as_str)
    };
    match text(APPEARANCE_KEY, "theme") {
        Some("light" | "paper" | "contrast") => return Mode::Light,
        Some("dark" | "midnight" | "glass") => return Mode::Dark,
        _ => {}
    }
    match text(OLDER_THEME_KEY, "mode") {
        Some("light") => Mode::Light,
        Some("system") => system,
        _ => Mode::Dark,
    }
}

/// Where the current app keeps how long one request to a cluster may take.
pub const REQUEST_TIMEOUT_KEY: &str = "srelens.requestTimeoutSecs";

/// The saved request timeout in whole seconds, or `None` when none is saved
/// or it is not a number. The backend keeps it inside its own limits.
pub fn request_timeout_secs(values: &Map<String, Value>) -> Option<u64> {
    let seconds = match values.get(REQUEST_TIMEOUT_KEY)? {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim().parse().ok()?,
        _ => return None,
    };
    // A float cast saturates, so a negative number is 0 and not a wrap.
    seconds.is_finite().then(|| seconds.round() as u64)
}

/// Where the current app keeps the kubeconfig files the reader added to the
/// machine's own.
pub const KUBECONFIG_FILES_KEY: &str = "srelens.kubeconfigFiles";

/// The kubeconfig files the reader added in the current app, each once, in
/// the order they were added. The current app lists its clusters with these,
/// so this app must too, or a cluster added there is missing here.
pub fn kubeconfig_files(values: &Map<String, Value>) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    let saved = values.get(KUBECONFIG_FILES_KEY).and_then(Value::as_array);
    for file in saved.into_iter().flatten().filter_map(Value::as_str) {
        if !file.trim().is_empty() && !files.iter().any(|seen| seen == file) {
            files.push(file.to_string());
        }
    }
    files
}

/// Where the current app keeps the order the reader dragged the clusters into.
pub const CLUSTER_ORDER_KEY: &str = "srelens.contextOrder";

/// Where the current app's new design kept each cluster's mark before it
/// shared the profiles below. It still reads it for a cluster with no profile.
pub const MARKS_KEY: &str = "srelens.next.marks";

/// A cluster as the reader sees it on the rail and in headings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// The name shown for the cluster, which its owner may have changed.
    pub name: String,
    /// The few letters drawn on the mark.
    pub short: String,
    /// The mark's colour as `0xRRGGBB`.
    pub color: u32,
}

/// The clusters in the order the reader left them in, then the rest in the
/// order the kubeconfigs declare them.
///
/// The current app saves a cluster by its id, and saved it by name before
/// ids existed. It rewrites the old entries as it meets them; this build only
/// reads, so it understands both and leaves the list as it found it.
pub fn in_saved_order(
    values: &Map<String, Value>,
    mut clusters: Vec<ContextDto>,
) -> Vec<ContextDto> {
    let saved: Vec<&str> = values
        .get(CLUSTER_ORDER_KEY)
        .and_then(Value::as_array)
        .map(|keys| keys.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let place = |cluster: &ContextDto| {
        saved
            .iter()
            .position(|key| *key == cluster.stable_id)
            .or_else(|| saved.iter().position(|key| *key == cluster.name))
            .unwrap_or(usize::MAX)
    };
    // A stable sort: clusters nobody placed keep the order they arrived in.
    clusters.sort_by_key(place);
    clusters
}

/// Where the current app keeps a cluster's name, letters and colour. Both of
/// its designs read and write this record, keyed by the cluster's id, or by
/// its name in entries from before ids existed.
pub const PROFILES_KEY: &str = "srelens.contextProfiles";

/// The names the current app found on more than one cluster, so a profile
/// saved under such a name belongs to none of them.
const SHARED_NAMES_KEY: &str = "srelens.next.ambiguousContextProfiles";

/// The colours the current app's picker offers. It saves the name, as
/// `var(--mark-green)`, and draws a different shade on each ground: these are
/// the values in `packages/ui-kit/src/styles/tokens.css`, light then dark.
const NAMED_COLORS: [(&str, u32, u32); 11] = [
    ("red", 0xb4342a, 0xf2776c),
    ("orange", 0xb0530f, 0xf0955e),
    ("amber", 0xa2670f, 0xdda446),
    ("green", 0x1f7a52, 0x55cd97),
    ("teal", 0x0f6f6a, 0x55c9bd),
    ("blue", 0x2a5fa8, 0x7aa9ea),
    ("indigo", 0x4b3bd6, 0x8f80ff),
    ("purple", 0x6d2fb0, 0xc08ae8),
    ("pink", 0xad2456, 0xef7fa4),
    ("slate", 0x5c586a, 0xa5a0b3),
    ("ink", 0x141219, 0xe7e5ed),
];

/// A saved colour as `0xRRGGBB`: `#rrggbb`, or one of the picker's names.
/// Anything else the current app accepts as a CSS colour is one this build
/// cannot draw.
fn color(saved: &str, ground: Mode) -> Option<u32> {
    if let Some(name) = saved
        .strip_prefix("var(--mark-")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let (_, light, dark) = NAMED_COLORS.iter().find(|(known, ..)| *known == name)?;
        return Some(match ground {
            Mode::Light => *light,
            Mode::Dark => *dark,
        });
    }
    let digits = saved
        .strip_prefix('#')
        .filter(|digits| digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()))?;
    u32::from_str_radix(digits, 16).ok()
}

/// What a cluster looks like, by the current app's own rule, so it does not
/// change its name, letters or colour between the two apps: its profile if it
/// has one, else the mark saved for it before profiles were shared, else the
/// name's own initials and colour. A profile replaces the earlier mark whole.
///
/// Each part falls back on its own, so one unreadable part does not cost the
/// cluster the rest of what was saved for it.
///
/// `complete` is whether every kubeconfig could be read. A profile saved by
/// name, from before clusters had ids, is a cluster's own only then: a
/// kubeconfig that did not open may hold another cluster of that name.
// ponytail: a saved icon or picture is drawn as its letters. They arrive
// with the screen that edits a cluster's mark.
pub fn mark(
    values: &Map<String, Value>,
    cluster: &ContextDto,
    ground: Mode,
    complete: bool,
) -> Mark {
    let entry = |key: &str, of: &str| values.get(key)?.get(of).filter(|saved| !saved.is_null());
    let shared_name = values
        .get(SHARED_NAMES_KEY)
        .and_then(Value::as_array)
        .is_some_and(|names| {
            names
                .iter()
                .any(|name| name.as_str() == Some(&cluster.name))
        });
    let profile = entry(PROFILES_KEY, &cluster.stable_id)
        .or_else(|| entry(PROFILES_KEY, &cluster.name).filter(|_| complete && !shared_name))
        .filter(|profile| profile.is_object());
    let (saved, name, short) = match profile {
        Some(profile) => (Some(profile), "displayName", "shortName"),
        None => (entry(MARKS_KEY, &cluster.stable_id), "name", "short"),
    };
    let text = |part: &str| {
        saved
            .and_then(|mark| mark.get(part))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    Mark {
        name: text(name).unwrap_or(&cluster.name).to_string(),
        short: text(short)
            .map(str::to_string)
            .unwrap_or_else(|| marks::initials(&cluster.name)),
        color: text("color")
            .and_then(|saved| color(saved, ground))
            .unwrap_or_else(|| marks::color(&cluster.name)),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        in_saved_order, kubeconfig_files, mark, request_timeout_secs, theme_mode, Mark, Mode,
    };
    use srelens_kube::contexts::ContextDto;

    use crate::fixtures::cluster;

    fn names(clusters: &[ContextDto]) -> Vec<&str> {
        clusters.iter().map(|c| c.name.as_str()).collect()
    }

    fn three() -> Vec<ContextDto> {
        vec![
            cluster("/k/a", "alpha"),
            cluster("/k/a", "beta"),
            cluster("/k/b", "gamma"),
        ]
    }

    #[test]
    fn the_saved_request_timeout_is_read_in_whole_seconds() {
        let saved = |value: Value| {
            request_timeout_secs(&Map::from_iter([(
                "srelens.requestTimeoutSecs".to_string(),
                value,
            )]))
        };
        assert_eq!(saved(json!(30)), Some(30));
        assert_eq!(saved(json!(12.6)), Some(13));
        // The current app reads a number written as text too.
        assert_eq!(saved(json!("45")), Some(45));
        // Below the least the backend allows: it lifts this to its minimum.
        assert_eq!(saved(json!(-4)), Some(0));
    }

    #[test]
    fn no_saved_request_timeout_and_one_that_is_no_number_are_both_none() {
        assert_eq!(request_timeout_secs(&Map::new()), None);
        for unreadable in [json!("soon"), json!(null), json!([30]), json!(true)] {
            let saved = Map::from_iter([("srelens.requestTimeoutSecs".to_string(), unreadable)]);
            assert_eq!(request_timeout_secs(&saved), None);
        }
    }

    #[test]
    fn the_kubeconfig_files_the_reader_added_are_read_each_once_in_order() {
        let saved = Map::from_iter([(
            "srelens.kubeconfigFiles".to_string(),
            json!(["/k/extra.yaml", "  ", 7, "/k/other", "/k/extra.yaml"]),
        )]);
        assert_eq!(kubeconfig_files(&saved), ["/k/extra.yaml", "/k/other"]);
    }

    #[test]
    fn no_added_kubeconfig_files_and_an_unreadable_list_are_both_none() {
        assert_eq!(kubeconfig_files(&Map::new()), [] as [&str; 0]);
        let unreadable = Map::from_iter([(
            "srelens.kubeconfigFiles".to_string(),
            json!("/k/extra.yaml"),
        )]);
        assert_eq!(kubeconfig_files(&unreadable), [] as [&str; 0]);
    }

    #[test]
    fn clusters_nobody_ordered_stay_in_kubeconfig_order() {
        assert_eq!(
            names(&in_saved_order(&Map::new(), three())),
            ["alpha", "beta", "gamma"]
        );
    }

    #[test]
    fn saved_clusters_come_first_in_the_order_they_were_left_in() {
        let saved = Map::from_iter([(
            "srelens.contextOrder".to_string(),
            json!(["/k/b#gamma", "/k/a#alpha"]),
        )]);
        assert_eq!(
            names(&in_saved_order(&saved, three())),
            ["gamma", "alpha", "beta"]
        );
    }

    #[test]
    fn an_order_saved_by_name_before_ids_existed_still_applies() {
        let saved = Map::from_iter([(
            "srelens.contextOrder".to_string(),
            json!(["beta", "/k/b#gamma"]),
        )]);
        assert_eq!(
            names(&in_saved_order(&saved, three())),
            ["beta", "gamma", "alpha"]
        );
    }

    #[test]
    fn a_saved_cluster_that_is_gone_and_an_unreadable_order_change_nothing() {
        let gone = Map::from_iter([(
            "srelens.contextOrder".to_string(),
            json!(["/k/z#deleted", 7, "beta"]),
        )]);
        assert_eq!(
            names(&in_saved_order(&gone, three())),
            ["beta", "alpha", "gamma"]
        );
        let unreadable =
            Map::from_iter([("srelens.contextOrder".to_string(), json!({ "beta": 0 }))]);
        assert_eq!(
            names(&in_saved_order(&unreadable, three())),
            ["alpha", "beta", "gamma"]
        );
    }

    #[test]
    fn a_cluster_nobody_customised_gets_its_names_initials_and_colour() {
        assert_eq!(
            mark(&Map::new(), &cluster("/k/a", "prod-eu-1"), Mode::Dark, true),
            Mark {
                name: "prod-eu-1".into(),
                short: "PE1".into(),
                color: 0x3bb6a8
            }
        );
    }

    #[test]
    fn a_cluster_keeps_the_name_letters_and_colour_its_owner_saved() {
        let saved = Map::from_iter([(
            "srelens.next.marks".to_string(),
            json!({ "/k/a#prod-eu-1": { "name": "Production", "short": "PR", "color": "#E85555", "mark": "text", "withText": true } }),
        )]);
        assert_eq!(
            mark(&saved, &cluster("/k/a", "prod-eu-1"), Mode::Dark, true),
            Mark {
                name: "Production".into(),
                short: "PR".into(),
                color: 0xe85555
            }
        );
        // Saved for that cluster, not for another one of the same name.
        assert_eq!(
            mark(&saved, &cluster("/k/b", "prod-eu-1"), Mode::Dark, true).name,
            "prod-eu-1"
        );
    }

    #[test]
    fn a_saved_mark_this_build_cannot_draw_falls_back_part_by_part() {
        let saved = Map::from_iter([(
            "srelens.next.marks".to_string(),
            json!({
                "/k/a#alpha": { "name": "  ", "short": "", "color": "var(--accent)", "mark": "text" },
                "/k/a#beta": "blue",
            }),
        )]);
        assert_eq!(
            mark(&saved, &cluster("/k/a", "alpha"), Mode::Dark, true),
            Mark {
                name: "alpha".into(),
                short: "AL".into(),
                color: crate::marks::color("alpha")
            }
        );
        assert_eq!(
            mark(&saved, &cluster("/k/a", "beta"), Mode::Dark, true).short,
            "BE"
        );
    }

    fn profiles(profiles: Value) -> Map<String, Value> {
        Map::from_iter([("srelens.contextProfiles".to_string(), profiles)])
    }

    #[test]
    fn a_colour_saved_by_name_is_the_shade_the_current_app_draws_on_that_ground() {
        // The current app's picker saves `var(--mark-green)`, not a hex colour.
        let saved = Map::from_iter([(
            "srelens.next.marks".to_string(),
            json!({ "/k/a#alpha": { "name": "alpha", "short": "AL", "color": "var(--mark-green)", "mark": "text" } }),
        )]);
        let alpha = cluster("/k/a", "alpha");
        assert_eq!(mark(&saved, &alpha, Mode::Light, true).color, 0x1f7a52);
        assert_eq!(mark(&saved, &alpha, Mode::Dark, true).color, 0x55cd97);
    }

    #[test]
    fn a_cluster_keeps_what_the_profile_shared_with_the_older_design_says() {
        // Where the current app saves a mark today: keyed by the cluster's id.
        let saved = profiles(json!({
            "/k/a#alpha": { "displayName": "Production", "shortName": "PR", "color": "var(--mark-green)", "logo": "initials" },
        }));
        assert_eq!(
            mark(&saved, &cluster("/k/a", "alpha"), Mode::Light, true),
            Mark {
                name: "Production".into(),
                short: "PR".into(),
                color: 0x1f7a52
            }
        );
        // A profile that only sets a colour leaves the name and letters alone.
        let colour_only = profiles(json!({ "/k/a#alpha": { "color": "#e85555" } }));
        assert_eq!(
            mark(&colour_only, &cluster("/k/a", "alpha"), Mode::Dark, true),
            Mark {
                name: "alpha".into(),
                short: "AL".into(),
                color: 0xe85555
            }
        );
    }

    #[test]
    fn a_profile_saved_by_name_applies_unless_two_clusters_share_that_name() {
        let by_name =
            profiles(json!({ "alpha": { "displayName": "Old name", "color": "#e85555" } }));
        assert_eq!(
            mark(&by_name, &cluster("/k/a", "alpha"), Mode::Dark, true).name,
            "Old name"
        );
        // The current app lists the names it could not give to one cluster.
        let mut shared = by_name.clone();
        shared.insert(
            "srelens.next.ambiguousContextProfiles".into(),
            json!(["alpha"]),
        );
        assert_eq!(
            mark(&shared, &cluster("/k/a", "alpha"), Mode::Dark, true),
            mark(&Map::new(), &cluster("/k/a", "alpha"), Mode::Dark, true)
        );
        // A profile under the cluster's own id is never in doubt.
        shared.insert(
            "srelens.contextProfiles".into(),
            json!({ "alpha": { "displayName": "Old name" }, "/k/a#alpha": { "displayName": "Mine" } }),
        );
        assert_eq!(
            mark(&shared, &cluster("/k/a", "alpha"), Mode::Dark, true).name,
            "Mine"
        );
    }

    #[test]
    fn a_profile_saved_by_name_waits_for_a_read_of_every_kubeconfig() {
        let saved = profiles(json!({
            "alpha": { "displayName": "Old name" },
            "/k/a#beta": { "displayName": "Mine" },
        }));
        // With a kubeconfig unread, another cluster of that name may be in it.
        assert_eq!(
            mark(&saved, &cluster("/k/a", "alpha"), Mode::Dark, false).name,
            "alpha"
        );
        assert_eq!(
            mark(&saved, &cluster("/k/a", "alpha"), Mode::Dark, true).name,
            "Old name"
        );
        // A profile under the cluster's own id is its own either way.
        assert_eq!(
            mark(&saved, &cluster("/k/a", "beta"), Mode::Dark, false).name,
            "Mine"
        );
    }

    #[test]
    fn a_profile_replaces_a_mark_saved_before_it_as_in_the_current_app() {
        let mut saved = profiles(json!({ "/k/a#alpha": { "color": "#e85555" } }));
        saved.insert(
            "srelens.next.marks".into(),
            json!({ "/k/a#alpha": { "name": "Earlier", "short": "EA", "color": "#3d90ce", "mark": "text" } }),
        );
        assert_eq!(
            mark(&saved, &cluster("/k/a", "alpha"), Mode::Dark, true),
            Mark {
                name: "alpha".into(),
                short: "AL".into(),
                color: 0xe85555
            }
        );
        // A profile this build cannot read is no profile: the mark stands.
        saved.insert(
            "srelens.contextProfiles".into(),
            json!({ "/k/a#alpha": "red" }),
        );
        assert_eq!(
            mark(&saved, &cluster("/k/a", "alpha"), Mode::Dark, true).name,
            "Earlier"
        );
    }

    use serde_json::{json, Map, Value};

    fn values(appearance: Value) -> Map<String, Value> {
        Map::from_iter([("srelens.next.appearance".to_string(), appearance)])
    }

    /// Settings holding the older light or dark choice as well.
    fn with_older(mut values: Map<String, Value>, older: Value) -> Map<String, Value> {
        values.insert("fl-theme-v2".into(), older);
        values
    }

    #[test]
    fn the_dark_themes_of_the_current_app_open_dark() {
        for theme in ["dark", "midnight", "glass"] {
            assert_eq!(
                theme_mode(&values(json!({ "theme": theme })), Mode::Light),
                Mode::Dark,
                "{theme}"
            );
        }
    }

    #[test]
    fn the_light_themes_of_the_current_app_open_light() {
        for theme in ["light", "paper", "contrast"] {
            assert_eq!(
                theme_mode(&values(json!({ "theme": theme })), Mode::Dark),
                Mode::Light,
                "{theme}"
            );
        }
    }

    #[test]
    fn a_reader_who_named_no_theme_keeps_the_light_or_dark_they_chose_before_themes_had_names() {
        // The current app falls back to this older choice, so a reader on
        // light there opens light here.
        let light = with_older(Map::new(), json!({ "name": "slate", "mode": "light" }));
        assert_eq!(theme_mode(&light, Mode::Dark), Mode::Light);
        let dark = with_older(Map::new(), json!({ "name": "slate", "mode": "dark" }));
        assert_eq!(theme_mode(&dark, Mode::Light), Mode::Dark);
        // Another axis was chosen, the theme was not.
        let accent_only = with_older(
            values(json!({ "accent": "teal" })),
            json!({ "mode": "light" }),
        );
        assert_eq!(theme_mode(&accent_only, Mode::Dark), Mode::Light);
    }

    #[test]
    fn an_older_choice_to_follow_the_computer_follows_it() {
        let follows = with_older(Map::new(), json!({ "name": "slate", "mode": "system" }));
        assert_eq!(theme_mode(&follows, Mode::Light), Mode::Light);
        assert_eq!(theme_mode(&follows, Mode::Dark), Mode::Dark);
    }

    #[test]
    fn a_named_theme_wins_over_the_older_choice() {
        let both = with_older(
            values(json!({ "theme": "midnight" })),
            json!({ "mode": "light" }),
        );
        assert_eq!(theme_mode(&both, Mode::Light), Mode::Dark);
    }

    #[test]
    fn a_reader_who_never_chose_anything_gets_dark_as_in_the_current_app() {
        assert_eq!(theme_mode(&Map::new(), Mode::Light), Mode::Dark);
        assert_eq!(
            theme_mode(
                &with_older(Map::new(), json!({ "name": "slate" })),
                Mode::Light
            ),
            Mode::Dark
        );
        assert_eq!(
            theme_mode(&with_older(Map::new(), json!("light")), Mode::Light),
            Mode::Dark
        );
    }

    #[test]
    fn a_theme_this_build_cannot_read_is_treated_as_never_named() {
        for unreadable in [
            json!({ "theme": "sepia" }),
            json!({ "theme": 7 }),
            json!("light"),
        ] {
            assert_eq!(
                theme_mode(&values(unreadable.clone()), Mode::Light),
                Mode::Dark,
                "{unreadable}"
            );
            let older = with_older(values(unreadable.clone()), json!({ "mode": "light" }));
            assert_eq!(theme_mode(&older, Mode::Dark), Mode::Light, "{unreadable}");
        }
    }
}
