//! What a resource's status word means: the tone it is drawn in.
//!
//! **A port, not a second opinion.** A pod's word and tone are `podStatus` in
//! `packages/core/src/lib/k8sStatus.ts`, rule for rule, and the tests below
//! are that function's own (`k8sStatus.test.ts`). A pod has to read the same
//! in both apps while both ship (#1172), so the two change together.
//!
//! That function also says whether a pod earns the "needs attention" dot.
//! Nothing here draws one yet, so the verdict's flag is not carried over; it
//! follows from the tone when a list needs it (every tone but
//! [`Tone::Success`] is flagged, for a pod).

/// The tone a status word is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Success,
    Warning,
    Danger,
    /// A word nobody has given a meaning: no colour it has not earned.
    Neutral,
}

/// A pod's status word and tone, from three facts of a `k8s.listPods` row:
/// its `phase`, kubectl's word for it (`status`), and its first waiting
/// container's reason (`waitingReason`).
pub fn pod_status(phase: &str, kubectl_word: &str, waiting_reason: &str) -> (String, Tone) {
    let phase = if phase.is_empty() { "Unknown" } else { phase };
    let finished = matches!(phase, "Succeeded" | "Failed");
    // kubectl's word, or for a row without one, what the row can say itself.
    let word = match (kubectl_word, waiting_reason) {
        ("", _) if finished => phase,
        ("", "") => phase,
        ("", waiting) => waiting,
        (word, _) => word,
    };
    (word.to_string(), word_tone(word, phase, waiting_reason))
}

/// The tone of one of kubectl's words, first rule that matches. A finished
/// pod keeps its phase's colour whatever its word.
fn word_tone(word: &str, phase: &str, waiting_reason: &str) -> Tone {
    match phase {
        "Succeeded" => return Tone::Success,
        "Failed" => return Tone::Danger,
        _ => {}
    }
    if word == "Running" {
        return Tone::Success;
    }
    if !waiting_reason.is_empty() && word == waiting_reason {
        return waiting_tone(word);
    }
    // A back-off is a failure whichever container it came from: kubectl's
    // word can name a later container than the row's waiting reason does.
    if waiting_tone(word) == Tone::Danger {
        return Tone::Danger;
    }
    if let Some(rest) = word.strip_prefix("Init:") {
        return match rest {
            rest if is_count(rest) => Tone::Warning,
            rest if is_failure(rest) => Tone::Danger,
            rest => waiting_tone(rest),
        };
    }
    if is_failure(word) {
        return Tone::Danger;
    }
    match word {
        // On its way somewhere. `Completed` only gets here on a pod that is
        // not finished: a container that exited 0 and is about to restart.
        "PodInitializing" | "SchedulingGated" | "ContainerCreating" | "Completed" => Tone::Warning,
        // The phase table, which a node's readiness shares.
        word => phase_tone(word),
    }
}

/// The tone of a phase word (`phaseKind` in `k8sHealth.ts`): a namespace's
/// phase, a node's readiness, a volume's binding.
pub fn phase_tone(word: &str) -> Tone {
    match word {
        "Running" | "Succeeded" | "Ready" | "Active" => Tone::Success,
        "Pending" | "Terminating" => Tone::Warning,
        "Failed" | "Unknown" | "NotReady" => Tone::Danger,
        _ => Tone::Neutral,
    }
}

/// A node's status word and tone (`nodeStatus`), from its readiness as
/// `k8s.listNodes` derives it and whether it is cordoned. A cordoned node is
/// said the way kubectl prints it.
pub fn node_status(readiness: &str, unschedulable: bool) -> (String, Tone) {
    let word = if readiness.is_empty() {
        "Unknown"
    } else {
        readiness
    };
    match (unschedulable, phase_tone(word)) {
        (false, tone) => (word.to_string(), tone),
        (true, Tone::Danger) => (format!("{word},SchedulingDisabled"), Tone::Danger),
        (true, _) => (format!("{word},SchedulingDisabled"), Tone::Warning),
    }
}

/// A waiting container's tone (`waitingKind`): a back-off has failed, any
/// other wait may still come good.
fn waiting_tone(reason: &str) -> Tone {
    if reason.contains("BackOff") {
        Tone::Danger
    } else {
        Tone::Warning
    }
}

/// kubectl's words for a container that has failed, or a pod that has.
/// `ExitCode:<n>` and `Signal:<n>` are its words for a terminated container
/// that gave no reason.
fn is_failure(word: &str) -> bool {
    matches!(
        word,
        "Error"
            | "OOMKilled"
            | "ContainerCannotRun"
            | "DeadlineExceeded"
            | "ContainerStatusUnknown"
            | "StartError"
            | "Evicted"
    ) || word.starts_with("ExitCode:")
        || word.starts_with("Signal:")
}

/// `2/3`: how many init containers have finished, which is progress.
fn is_count(text: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    text.split_once('/')
        .is_some_and(|(done, of)| digits(done) && digits(of))
}

/// A Job's status word and tone (`jobStatus` in `k8sStatus.ts`), from how
/// many of its pods failed and how many are running. One with neither is
/// said to be complete, as the current app says it, whatever it completed.
pub fn job_status(failed: i64, active: i64) -> (&'static str, Tone) {
    match (failed, active) {
        (1.., _) => ("Failed", Tone::Danger),
        (_, 1..) => ("Active", Tone::Warning),
        _ => ("Complete", Tone::Success),
    }
}

/// A CronJob's state (`cronJobStatus`): suspended or not. How its runs
/// went is said of the Jobs it made.
pub fn cronjob_status(suspended: bool) -> (&'static str, Tone) {
    match suspended {
        true => ("Suspended", Tone::Neutral),
        false => ("Active", Tone::Success),
    }
}

/// The tone of a Helm release's status. The word is Helm's own and is shown
/// as it is.
///
/// The current app's table (`helmStatus.ts`). A word that is not in it,
/// "unknown" and whatever a later Helm writes among them, is neutral: it
/// may be a failure this table has no name for, and it may be fine.
pub fn helm_status(word: &str) -> Tone {
    match word {
        "deployed" => Tone::Success,
        "failed" => Tone::Danger,
        "pending-install" | "pending-upgrade" | "pending-rollback" | "uninstalling" => {
            Tone::Warning
        }
        _ => Tone::Neutral,
    }
}

#[cfg(test)]
mod tests {
    use super::Tone::{Danger, Neutral, Success, Warning};
    use super::{
        cronjob_status, helm_status, job_status, node_status, phase_tone, pod_status, Tone,
    };

    #[test]
    fn a_job_has_failed_if_any_pod_did_and_is_else_active_or_complete() {
        assert_eq!(job_status(1, 2), ("Failed", Danger));
        assert_eq!(job_status(0, 2), ("Active", Warning));
        assert_eq!(job_status(0, 0), ("Complete", Success));
    }

    #[test]
    fn a_cronjob_is_suspended_or_active() {
        assert_eq!(cronjob_status(true), ("Suspended", Neutral));
        assert_eq!(cronjob_status(false), ("Active", Success));
    }

    #[test]
    fn a_helm_release_is_toned_by_helms_own_word_and_a_word_not_known_is_neither_good_nor_bad() {
        let toned = [
            ("deployed", Success),
            ("failed", Danger),
            ("pending-install", Warning),
            ("pending-upgrade", Warning),
            ("pending-rollback", Warning),
            ("uninstalling", Warning),
            ("superseded", Neutral),
            ("uninstalled", Neutral),
            ("unknown", Neutral),
            ("a-word-of-a-later-helm", Neutral),
            ("", Neutral),
        ];
        for (word, tone) in toned {
            assert_eq!(helm_status(word), tone, "{word}");
        }
    }

    /// A row from before the backend sent kubectl's word.
    fn from_phase(phase: &str, waiting_reason: &str) -> (String, Tone) {
        pod_status(phase, "", waiting_reason)
    }

    fn tone(phase: &str, word: &str, waiting_reason: &str) -> Tone {
        let (shown, tone) = pod_status(phase, word, waiting_reason);
        assert_eq!(shown, word, "kubectl's word is the one shown");
        tone
    }

    #[test]
    fn a_crash_looping_pod_is_red_though_its_phase_is_running() {
        assert_eq!(
            from_phase("Running", "CrashLoopBackOff"),
            ("CrashLoopBackOff".into(), Danger)
        );
    }

    #[test]
    fn a_pod_still_pulling_or_creating_warns_rather_than_fails() {
        assert_eq!(
            from_phase("Pending", "ContainerCreating"),
            ("ContainerCreating".into(), Warning)
        );
        assert_eq!(
            from_phase("Pending", "ImagePullBackOff"),
            ("ImagePullBackOff".into(), Danger)
        );
    }

    #[test]
    fn the_phase_is_the_word_when_no_container_is_waiting() {
        assert_eq!(from_phase("Running", ""), ("Running".into(), Success));
    }

    #[test]
    fn a_finished_pod_stays_finished_whatever_a_stale_waiting_entry_says() {
        assert_eq!(
            from_phase("Succeeded", "CrashLoopBackOff"),
            ("Succeeded".into(), Success)
        );
        assert_eq!(
            from_phase("Failed", "CrashLoopBackOff"),
            ("Failed".into(), Danger)
        );
    }

    #[test]
    fn an_empty_phase_is_unknown_not_a_blank() {
        assert_eq!(from_phase("", ""), ("Unknown".into(), Danger));
    }

    #[test]
    fn a_phase_nobody_knows_gets_no_colour_invented_for_it() {
        assert_eq!(from_phase("Mystery", ""), ("Mystery".into(), Neutral));
    }

    #[test]
    fn kubectls_word_is_shown_over_the_waiting_reason_and_the_phase() {
        assert_eq!(tone("Running", "OOMKilled", ""), Danger);
    }

    #[test]
    fn a_finished_pod_keeps_its_phases_colour_whatever_word_kubectl_gives_it() {
        assert_eq!(tone("Succeeded", "Completed", ""), Success);
        for word in ["Evicted", "Error", "OOMKilled"] {
            assert_eq!(tone("Failed", word, ""), Danger, "{word}");
        }
    }

    #[test]
    fn a_waiting_containers_word_is_toned_by_the_back_off_rule() {
        assert_eq!(
            tone("Running", "CrashLoopBackOff", "CrashLoopBackOff"),
            Danger
        );
        for word in ["CreateContainerConfigError", "ErrImagePull"] {
            assert_eq!(tone("Pending", word, word), Warning, "{word}");
        }
    }

    #[test]
    fn a_back_off_is_red_even_when_the_waiting_reason_names_another_container() {
        assert_eq!(tone("Running", "CrashLoopBackOff", ""), Danger);
        assert_eq!(
            tone("Pending", "ImagePullBackOff", "ContainerCreating"),
            Danger
        );
    }

    #[test]
    fn an_init_containers_word_is_read_by_what_follows_the_prefix() {
        assert_eq!(tone("Pending", "Init:0/2", ""), Warning);
        for word in [
            "Init:Error",
            "Init:ExitCode:2",
            "Init:OOMKilled",
            "Init:CrashLoopBackOff",
        ] {
            assert_eq!(tone("Pending", word, ""), Danger, "{word}");
        }
        assert_eq!(tone("Pending", "Init:ErrImagePull", ""), Warning);
    }

    #[test]
    fn a_terminated_containers_failure_is_red_on_a_pod_still_running() {
        for word in [
            "Error",
            "OOMKilled",
            "ExitCode:1",
            "Signal:9",
            "ContainerCannotRun",
            "DeadlineExceeded",
            "ContainerStatusUnknown",
            "StartError",
        ] {
            assert_eq!(tone("Running", word, ""), Danger, "{word}");
        }
    }

    #[test]
    fn a_pod_on_its_way_somewhere_is_amber() {
        for word in [
            "Pending",
            "PodInitializing",
            "SchedulingGated",
            "Terminating",
            "ContainerCreating",
        ] {
            assert_eq!(tone("Pending", word, ""), Warning, "{word}");
        }
        // A container that exited 0 and is about to be restarted, not done.
        assert_eq!(tone("Running", "Completed", ""), Warning);
    }

    #[test]
    fn the_phase_tables_red_words_stay_red() {
        for word in ["Unknown", "NotReady", "Failed"] {
            assert_eq!(tone("Running", word, ""), Danger, "{word}");
        }
    }

    #[test]
    fn kubectls_running_is_green() {
        assert_eq!(tone("Running", "Running", ""), Success);
    }

    #[test]
    fn a_settled_phase_is_green_one_on_its_way_amber_and_a_failed_one_red() {
        for word in ["Running", "Succeeded", "Ready", "Active"] {
            assert_eq!(phase_tone(word), Success, "{word}");
        }
        for word in ["Pending", "Terminating"] {
            assert_eq!(phase_tone(word), Warning, "{word}");
        }
        for word in ["Failed", "Unknown", "NotReady"] {
            assert_eq!(phase_tone(word), Danger, "{word}");
        }
        for word in ["CrashLoopBackOff", ""] {
            assert_eq!(phase_tone(word), Neutral, "{word}");
        }
    }

    #[test]
    fn a_node_reads_by_its_readiness_and_a_cordoned_one_says_so_and_warns() {
        assert_eq!(node_status("Ready", false), ("Ready".into(), Success));
        assert_eq!(node_status("NotReady", false), ("NotReady".into(), Danger));
        assert_eq!(
            node_status("Ready", true),
            ("Ready,SchedulingDisabled".into(), Warning)
        );
        // Cordoning does not soften a node that is not ready.
        assert_eq!(
            node_status("NotReady", true),
            ("NotReady,SchedulingDisabled".into(), Danger)
        );
        // No Ready condition at all.
        assert_eq!(node_status("", false), ("Unknown".into(), Danger));
    }

    #[test]
    fn a_word_nobody_knows_gets_no_colour_invented_for_it() {
        assert_eq!(tone("Running", "Mystery", ""), Neutral);
    }
}
