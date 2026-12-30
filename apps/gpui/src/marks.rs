//! What a cluster looks like on the rail before anyone has customised it: up
//! to three initials and one of eight colours, both worked out from its name.
//!
//! The two apps share one settings document (#1172), so a cluster must not
//! change its letters or its colour when a reader moves between them. These
//! are therefore the rules of `packages/core/src/lib/contextAppearance.ts`,
//! and the expected values in the tests were produced by that file.

/// The eight colours a cluster can start with, in the current app's order.
const COLORS: [u32; 8] = [
    0x3d90ce, 0x5bb85b, 0xe8a33d, 0xcd6bd0, 0xe85555, 0x3bb6a8, 0x7c83ff, 0xd4795b,
];

/// Up to three initials for a cluster name: the first letter of each of its
/// first three parts, or the first two letters when it has one part.
///
/// A part that is a generated id says nothing about the cluster, so it is
/// skipped. When every part is one, they are all kept: some label beats none.
pub fn initials(name: &str) -> String {
    let parts: Vec<&str> = name
        .split(|c: char| matches!(c, '-' | '_' | '/') || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .collect();
    let meaningful: Vec<&str> = parts
        .iter()
        .copied()
        .filter(|part| !is_generated(part))
        .collect();
    let chosen = if meaningful.is_empty() {
        parts
    } else {
        meaningful
    };
    match chosen.as_slice() {
        [] => "?".to_string(),
        [only] => only.chars().take(2).collect::<String>().to_uppercase(),
        many => many
            .iter()
            .take(3)
            .filter_map(|part| part.chars().next())
            .collect::<String>()
            .to_uppercase(),
    }
}

/// Whether a part of a name is a generated id: eight or more hex characters
/// with a digit among them (`6bcb8b63`), or a number of six or more digits.
/// Narrow on purpose. `cafebabe` has no digit and `c0ffee` is short, so both
/// are words; `cluster-1` keeps its `1`, which is all that tells it from
/// `cluster-2`.
fn is_generated(part: &str) -> bool {
    let hex_id = part.len() >= 8
        && part.bytes().all(|b| b.is_ascii_hexdigit())
        && part.bytes().any(|b| b.is_ascii_digit());
    let long_number = part.len() >= 6 && part.bytes().all(|b| b.is_ascii_digit());
    hex_id || long_number
}

/// The colour a cluster gets until its owner picks one, as `0xRRGGBB`.
pub fn color(name: &str) -> u32 {
    // djb2 over UTF-16 units in 32 bits, which is what the current app's
    // JavaScript computes. A different hash here would recolour every cluster
    // the moment a reader opened the other app.
    let hash = name.encode_utf16().fold(5381u32, |hash, unit| {
        hash.wrapping_mul(33) ^ u32::from(unit)
    });
    COLORS[hash as usize % COLORS.len()]
}

#[cfg(test)]
mod tests {
    use super::{color, initials};

    #[test]
    fn two_or_three_segments_give_their_first_letters() {
        assert_eq!(initials("prod-eu-1"), "PE1");
        assert_eq!(initials("staging-us"), "SU");
        assert_eq!(initials("kind-srelens-demo"), "KSD");
        assert_eq!(initials("team_a/payments cluster"), "TAP");
    }

    #[test]
    fn a_single_segment_gives_its_first_two_letters() {
        assert_eq!(initials("minikube"), "MI");
        assert_eq!(initials("x"), "X");
    }

    #[test]
    fn generated_ids_are_skipped_so_similar_names_stay_apart() {
        // #209: two initials gave `DL` for both of these.
        assert_eq!(initials("dev-lon-nrtc-6bcb8b63"), "DLN");
        assert_eq!(initials("dev-lon-workload-15d9c530"), "DLW");
        assert_eq!(initials("billing-20261230"), "BI");
        assert_eq!(initials("k3d-7f3a9b21"), "K3");
    }

    #[test]
    fn words_and_short_numbers_that_look_like_ids_still_count() {
        // Hex letters without a digit are a word; a short number is often the
        // only thing telling two clusters apart.
        assert_eq!(initials("cafebabe-east"), "CE");
        assert_eq!(initials("cluster-1"), "C1");
        assert_eq!(initials("c0ffee-west"), "CW");
    }

    #[test]
    fn a_name_made_only_of_generated_ids_keeps_a_label() {
        assert_eq!(initials("7f3a9b21"), "7F");
        assert_eq!(initials("7f3a9b21-15d9c530"), "71");
    }

    #[test]
    fn a_name_with_nothing_in_it_is_a_question_mark() {
        assert_eq!(initials(""), "?");
        assert_eq!(initials("--_/ "), "?");
    }

    #[test]
    fn letters_outside_ascii_are_kept_whole() {
        assert_eq!(initials("été-nord"), "ÉN");
        assert_eq!(initials("données"), "DO");
        // Upper-casing can lengthen a letter, as it does in the current app.
        assert_eq!(initials("ßeta"), "SSE");
    }

    #[test]
    fn the_colour_is_the_one_the_current_app_gives_the_same_name() {
        assert_eq!(color("kind-srelens-demo"), 0x7c83ff);
        assert_eq!(color("prod-eu-1"), 0x3bb6a8);
        assert_eq!(color("staging-us"), 0xd4795b);
        // Hashed over UTF-16 units, as the current app does.
        assert_eq!(color("données-été"), 0x3d90ce);
        // Long enough for the hash to wrap many times.
        assert_eq!(
            color("a-very-long-cluster-name-that-overflows-thirty-two-bits-of-hash"),
            0x5bb85b
        );
    }
}
