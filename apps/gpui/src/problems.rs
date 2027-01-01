//! What is wrong in a cluster, worked out from three lists the app already
//! reads: its pods, its nodes and its events.
//!
//! **A port, not a second opinion.** The rules are `deriveProblems` in
//! `packages/ui-next/src/lib/problems.ts`, rule for rule, and the tests
//! below are that function's own (`problems.test.ts`). A cluster has to show
//! the same problems in both apps while both ship (#1172), so the two change
//! together.
//!
//! **An event says what happened, not how things are.** A warning about a
//! pod or node that is fine now is listed below every current problem, as
//! "past". It is only called that where the list that would show the object
//! was read whole ([`Known`]): of a list that failed, was cut short or missed
//! a namespace, a missing row says nothing.

use std::collections::HashSet;

use serde_json::{json, Value};
use srelens_kube::k8s_openapi::jiff::Timestamp;
use srelens_kube::list_cap::APP_LIST_CAP;

use crate::backend::Listed;
use crate::status::{node_status, pod_status, Tone};

/// A warning is still current for this long: the current app's
/// `RECENT_WARNING_MS`.
pub const RECENT_WARNING_SECONDS: i64 = 60 * 60;

/// Kubernetes defines no "high restart" count. Ten is the current app's:
/// past ordinary startup churn, and only for a pod that is running.
pub const HIGH_RESTART_COUNT: i64 = 10;

/// Whether a pod or node missing from its list is known to be fine or gone,
/// and not merely unread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Known {
    pub pods: bool,
    pub nodes: bool,
}

/// The problems that the reads of the pods, the nodes and the events, in
/// that order, add up to at `now`; or why not one of the three was read.
///
/// A list that failed, missed a namespace or was cut short is a gap, named
/// with its reason, and is not [`Known`].
pub fn read(parts: Vec<Result<Listed, String>>, now: Timestamp) -> Result<Listed, String> {
    if parts.iter().all(Result::is_err) {
        // Not a cluster with no problems: a read that failed.
        return Err(parts.into_iter().find_map(Result::err).unwrap_or_default());
    }
    let mut gaps = Vec::new();
    let mut whole = Vec::new();
    let mut rows = Vec::new();
    for (many, part) in FROM.iter().zip(parts) {
        let before = gaps.len();
        let listed = part.unwrap_or_else(|reason| {
            gaps.push((format!("the {many}"), reason));
            Listed::default()
        });
        for (namespace, reason) in listed.unread {
            gaps.push((format!("the {many} in {namespace}"), reason));
        }
        if listed.cut {
            gaps.push((
                format!("the {many} past the first {APP_LIST_CAP}"),
                format!("A read returns no more than {APP_LIST_CAP} rows."),
            ));
        }
        whole.push(gaps.len() == before);
        rows.push(listed.rows);
    }
    let known = Known {
        pods: whole[0],
        nodes: whole[1],
    };
    Ok(Listed {
        rows: derive(&rows[0], &rows[1], &rows[2], now, known),
        gaps,
        ..Listed::default()
    })
}

/// How many problems `rows` are, as the page says it: those of now, then
/// the warnings about what is fine now. `whole` is whether nothing was left
/// unread: over a gap there may be more, and none found is not none.
pub fn counted(rows: &[&Value], whole: bool) -> String {
    let earlier = rows.iter().filter(|row| text(row, "severity") == "past");
    let earlier = earlier.count();
    let now = match (rows.len() - earlier, whole) {
        (0, true) => "No current problems".to_string(),
        (0, false) if earlier == 0 => "No problems found in what was read".to_string(),
        (0, false) => "No current problems found in what was read".to_string(),
        (1, true) => "1 current problem".to_string(),
        (some, true) => format!("{some} current problems"),
        (1, false) => "At least 1 current problem".to_string(),
        (some, false) => format!("At least {some} current problems"),
    };
    match earlier {
        0 => now,
        1 => format!("{now}, 1 earlier warning"),
        some => format!("{now}, {some} earlier warnings"),
    }
}

/// [`read`] at this moment.
pub fn read_now(parts: Vec<Result<Listed, String>>) -> Result<Listed, String> {
    read(parts, Timestamp::now())
}

/// The lists [`read`] is handed, in order: the screens of their kinds, which
/// is also what a reader calls each.
pub const FROM: [&str; 3] = ["pods", "nodes", "events"];

/// The cluster's problems, worst first, from the rows of `k8s.listPods`,
/// `k8s.listNodes` and `k8s.listEvents` as those capabilities describe them.
pub fn derive(
    pods: &[Value],
    nodes: &[Value],
    events: &[Value],
    now: Timestamp,
    known: Known,
) -> Vec<Value> {
    let warnings = recent_warnings(events, now);
    let cannot_be_placed: HashSet<(&str, &str)> = warnings
        .iter()
        .filter(|warning| warning.is("Pod") && text(warning.event, "reason") == "FailedScheduling")
        .map(|warning| (text(warning.event, "namespace"), warning.name))
        .collect();

    let mut rows: Vec<Value> = Vec::new();
    // The pods that are neither running and ready nor finished. A warning
    // about one of these is current even where the pod's own state is
    // ordinary progress.
    let mut unsettled: HashSet<(&str, &str)> = HashSet::new();
    for pod in pods {
        let (namespace, name) = (text(pod, "namespace"), text(pod, "name"));
        let (phase, waiting) = (text(pod, "phase"), text(pod, "waitingReason"));
        let (word, tone) = pod_status(phase, text(pod, "status"), waiting);
        let ready = text(pod, "ready");
        let running = phase == "Running" && word == "Running";
        let unready = running && short_of_ready(ready);
        if phase != "Succeeded" && word != "Completed" && (!running || unready) {
            unsettled.insert((namespace, name));
        }

        // A finished pod is history, whatever it restarted. The other words
        // are kubectl's for ordinary progress and for going away. Pending is
        // a problem only when the scheduler has just said it cannot place
        // this pod.
        if phase == "Succeeded" || NO_PROBLEM.contains(&word.as_str()) {
            continue;
        }
        let unplaced = word == "Pending" && cannot_be_placed.contains(&(namespace, name));
        if word == "Pending" && !unplaced {
            continue;
        }
        let restarts = pod["restarts"].as_i64().unwrap_or(0);
        let restarting = running && restarts >= HIGH_RESTART_COUNT;
        let stuck = FAILED_WAITS.contains(&waiting);
        let broken = tone == Tone::Danger;
        // A word nobody has given a meaning.
        let unreadable = tone == Tone::Neutral;
        if !(unplaced || unready || restarting || stuck || broken || unreadable) {
            continue;
        }
        // A pod that cannot be placed or cannot start its container is down,
        // as a crash-looping one is, and none of these clears by waiting.
        let severity = match (broken || stuck || unplaced, unreadable) {
            (true, _) => "critical",
            (false, true) => "unknown",
            (false, false) => "warning",
        };
        let mut reasons: Vec<&str> = Vec::new();
        if broken || unreadable {
            reasons.push(&word);
        }
        if stuck {
            reasons.push(waiting);
        }
        if unplaced {
            reasons.extend(["Pending", "FailedScheduling"]);
        }
        if unready {
            reasons.push("NotReady");
        }
        if restarting {
            reasons.push("HighRestartCount");
        }
        rows.push(json!({
            "name": "Pod/".to_string() + name,
            "namespace": namespace,
            "source": "pod",
            "severity": severity,
            "kind": "Pod",
            "group": "",
            "object": name,
            "reason": once(reasons).join(","),
            "detail": format!("{ready} ready · {restarts} restarts"),
            "created": pod["created"],
            "age": pod["age"],
        }));
    }

    for node in nodes {
        let (word, tone) = node_status(text(node, "status"), node["unschedulable"] == true);
        let taints = node["taintDetails"].as_array().into_iter().flatten();
        let pressure = taints.filter_map(|taint| {
            let under = |(key, _): &&(&str, &str)| *key == text(taint, "key");
            PRESSURE.iter().find(under).map(|(_, word)| *word)
        });
        let pressure: Vec<&str> = once(pressure.collect());
        let flagged = tone != Tone::Success;
        if !flagged && pressure.is_empty() {
            continue;
        }
        let severity = match tone {
            _ if !pressure.is_empty() => "critical",
            Tone::Danger => "critical",
            Tone::Warning => "warning",
            _ => "unknown",
        };
        let mut words: Vec<&str> = Vec::new();
        if flagged {
            words.push(&word);
        }
        words.extend(pressure);
        // A node with no role says "<none>", which is kubectl's word for
        // nothing, and one with no kubelet yet says no version.
        let detail = [text(node, "roles"), text(node, "version")];
        let detail: Vec<&str> = detail
            .into_iter()
            .filter(|said| !matches!(*said, "" | "<none>"))
            .collect();
        let name = text(node, "name");
        rows.push(json!({
            "name": "Node/".to_string() + name,
            "namespace": "",
            "source": "node",
            "severity": severity,
            "kind": "Node",
            "group": "",
            "object": name,
            "reason": once(words).join(","),
            "detail": detail.join(" · "),
            "created": node["created"],
            "age": node["age"],
        }));
    }

    // One row for each object warned about, however often and for whatever.
    struct Warned<'a> {
        latest: &'a Warning<'a>,
        reasons: Vec<&'a str>,
        count: i64,
        namespace: &'a str,
    }
    let mut warned: Vec<Warned> = Vec::new();
    for warning in &warnings {
        // A Node's event is recorded in some namespace; the Node has none.
        let namespace = match warning.is("Node") {
            true => "",
            false => text(warning.event, "namespace"),
        };
        let count = warning.event["count"].as_i64().unwrap_or(1).max(1);
        let reason = text(warning.event, "reason");
        let same = |held: &&mut Warned| {
            (
                held.latest.group,
                held.latest.kind,
                held.namespace,
                held.latest.name,
            ) == (warning.group, warning.kind, namespace, warning.name)
        };
        match warned.iter_mut().find(same) {
            Some(held) => {
                held.count += count;
                if !held.reasons.contains(&reason) {
                    held.reasons.push(reason);
                }
                if warning.at > held.latest.at {
                    held.latest = warning;
                }
            }
            None => warned.push(Warned {
                latest: warning,
                reasons: vec![reason],
                count,
                namespace,
            }),
        }
    }
    for held in warned {
        let Warning {
            event,
            kind,
            name,
            group,
            ..
        } = *held.latest;
        let reason = match held.reasons.len() - 1 {
            0 => text(event, "reason").to_string(),
            1 => format!("{} + 1 other warning", text(event, "reason")),
            others => format!("{} + {others} other warnings", text(event, "reason")),
        };
        let message = text(event, "message");
        // The pod or node of that name, and no custom resource called so.
        let source = match kind {
            "Pod" if group.is_empty() => "pod",
            "Node" if group.is_empty() => "node",
            _ => "event",
        };
        let own = rows.iter_mut().find(|row| {
            row["source"] == source && row["namespace"] == held.namespace && row["object"] == name
        });
        if let Some(own) = own.filter(|_| source != "event") {
            let detail = [text(own, "detail"), message];
            let detail: Vec<&str> = detail.into_iter().filter(|part| !part.is_empty()).collect();
            own["detail"] = json!(detail.join(" · "));
            own["warning"] = json!(reason);
            own["count"] = json!(held.count);
            continue;
        }
        // Fine now, or gone: only where its list was read whole.
        let past = match source {
            "pod" => known.pods && !unsettled.contains(&(text(event, "namespace"), name)),
            "node" => known.nodes,
            _ => false,
        };
        let of = if group.is_empty() {
            kind.to_string()
        } else {
            format!("{kind}.{group}")
        };
        rows.push(json!({
            "name": format!("{of}/{name}"),
            "namespace": held.namespace,
            "source": "event",
            "severity": if past { "past" } else { "warning" },
            "kind": kind,
            "group": group,
            "object": name,
            "reason": reason,
            "detail": message,
            "created": event["created"],
            "age": event["age"],
            "count": held.count,
        }));
    }

    let rank = |row: &Value| {
        SEVERITIES
            .iter()
            .position(|one| *one == text(row, "severity"))
    };
    rows.sort_by(|a, b| {
        let key = |row: &Value| {
            let said = |key| text(row, key).to_string();
            (
                rank(row),
                said("kind"),
                said("namespace"),
                said("object"),
                said("source"),
            )
        };
        key(a).cmp(&key(b))
    });
    rows
}

/// Worst first.
const SEVERITIES: [&str; 4] = ["critical", "warning", "unknown", "past"];

/// kubectl's words for a pod that is on its way, going or done.
const NO_PROBLEM: [&str; 6] = [
    "Completed",
    "ContainerCreating",
    "PodInitializing",
    "SchedulingGated",
    "Succeeded",
    "Terminating",
];

/// The kubelet's waits that ordinary startup does not get past.
const FAILED_WAITS: [&str; 5] = [
    "CreateContainerConfigError",
    "CreateContainerError",
    "ErrImagePull",
    "ImagePullBackOff",
    "InvalidImageName",
];

/// The taints a node under pressure carries, and the condition each is of.
const PRESSURE: [(&str, &str); 4] = [
    ("node.kubernetes.io/memory-pressure", "MemoryPressure"),
    ("node.kubernetes.io/disk-pressure", "DiskPressure"),
    ("node.kubernetes.io/pid-pressure", "PIDPressure"),
    (
        "node.kubernetes.io/network-unavailable",
        "NetworkUnavailable",
    ),
];

/// A warning event of the last hour about an object it names.
struct Warning<'a> {
    event: &'a Value,
    at: Timestamp,
    kind: &'a str,
    name: &'a str,
    /// The API group of a kind that is not Kubernetes' own; else empty.
    group: &'a str,
}

impl Warning<'_> {
    /// Whether it is about one of Kubernetes' own `kind`.
    fn is(&self, kind: &str) -> bool {
        self.kind == kind && self.group.is_empty()
    }
}

fn recent_warnings(events: &[Value], now: Timestamp) -> Vec<Warning<'_>> {
    let recent = |event| {
        if text(event, "type") != "Warning" {
            return None;
        }
        let at: Timestamp = text(event, "created").parse().ok()?;
        if now.duration_since(at).as_secs() > RECENT_WARNING_SECONDS {
            return None;
        }
        // "Pod/web-1": the kind, then the name.
        let (kind, name) = text(event, "object").split_once('/')?;
        if kind.is_empty() || name.is_empty() {
            return None;
        }
        let version = text(event, "objectApiVersion");
        let group = version.rsplit_once('/').map_or("", |(group, _)| group);
        // ponytail: the current app also asks whether the kind is one of
        // Kubernetes' own (`eventRouteGroup`), so a custom kind in a
        // `*.k8s.io` group keeps its group there and loses it here. Nothing
        // reads the group but the pane; carry the table over when a row
        // opens its object.
        let own = matches!(group, "" | "apps" | "batch" | "autoscaling" | "policy")
            || group.ends_with(".k8s.io");
        Some(Warning {
            event,
            at,
            kind,
            name,
            group: if own { "" } else { group },
        })
    };
    events.iter().filter_map(recent).collect()
}

/// Whether a pod's `ready`, such as "1/2", says fewer are ready than there
/// are. One that says nothing a number can be read from is not called short.
pub(crate) fn short_of_ready(ready: &str) -> bool {
    let Some((ready, of)) = ready.trim().split_once('/') else {
        return false;
    };
    matches!((ready.parse::<u32>(), of.parse::<u32>()), (Ok(ready), Ok(of)) if ready < of)
}

/// `words` in order, each once.
fn once(words: Vec<&str>) -> Vec<&str> {
    let mut said = Vec::new();
    for word in words {
        if !said.contains(&word) {
            said.push(word);
        }
    }
    said
}

/// A text field of a row; empty when the row has none.
fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use srelens_kube::k8s_openapi::jiff::Timestamp;

    use super::{counted, derive, read, Known, HIGH_RESTART_COUNT};
    use crate::backend::Listed;

    const NOW: &str = "2026-11-04T12:00:00Z";
    const ALL: Known = Known {
        pods: true,
        nodes: true,
    };

    fn now() -> Timestamp {
        NOW.parse().unwrap()
    }

    /// `row` with the fields of `over` in place of its own.
    fn with(mut row: Value, over: Value) -> Value {
        for (key, value) in over.as_object().unwrap() {
            row[key] = value.clone();
        }
        row
    }

    fn pod(name: &str, status: &str, over: Value) -> Value {
        let pod = json!({
            "name": name, "namespace": "checkout", "phase": "Running", "status": status,
            "ready": "0/1", "restarts": 3, "node": "worker-1", "image": "example/web:1",
            "age": "3m", "created": "2026-11-04T11:57:00Z", "waitingReason": "",
        });
        with(pod, over)
    }

    fn node(name: &str, over: Value) -> Value {
        let node = json!({
            "name": name, "status": "Ready", "unschedulable": false, "taints": 0,
            "taintDetails": [], "version": "v1.34.0", "roles": "worker", "age": "3d",
            "created": "2026-11-01T12:00:00Z",
        });
        with(node, over)
    }

    fn warning(name: &str, object: &str, reason: &str, minutes_ago: u64, over: Value) -> Value {
        let at = now() - std::time::Duration::from_secs(minutes_ago * 60);
        let event = json!({
            "name": name, "namespace": "checkout", "type": "Warning", "reason": reason,
            "object": object, "objectApiVersion": "v1", "message": format!("{reason} happened"),
            "created": at.to_string(), "age": format!("{minutes_ago}m"), "count": 1,
        });
        with(event, over)
    }

    fn text<'a>(row: &'a Value, key: &str) -> &'a str {
        row[key].as_str().unwrap_or_default()
    }

    fn brief(rows: &[Value]) -> Vec<String> {
        let one = |row: &Value| {
            format!(
                "{}:{}:{}:{}/{}:{}",
                text(row, "source"),
                text(row, "severity"),
                text(row, "kind"),
                text(row, "namespace"),
                text(row, "object"),
                text(row, "reason")
            )
        };
        rows.iter().map(one).collect()
    }

    fn of_pods(pods: Vec<Value>) -> Vec<Value> {
        derive(&pods, &[], &[], now(), ALL)
    }

    #[test]
    fn explicit_pod_failures_are_kept_and_progress_termination_success_and_plain_pending_are_not() {
        let done = json!({ "phase": "Succeeded", "ready": "0/1", "restarts": HIGH_RESTART_COUNT });
        let rows = of_pods(vec![
            pod("crashing", "CrashLoopBackOff", json!({})),
            pod("failed", "Failed", json!({ "phase": "Failed" })),
            pod(
                "creating",
                "ContainerCreating",
                json!({ "phase": "Pending" }),
            ),
            pod("waiting", "Pending", json!({ "phase": "Pending" })),
            pod("terminating", "Terminating", json!({})),
            pod("healthy", "Running", json!({ "ready": "1/1" })),
            pod("completed", "Completed", done.clone()),
            pod("succeeded", "Succeeded", done),
        ]);
        assert_eq!(
            brief(&rows),
            [
                "pod:critical:Pod:checkout/crashing:CrashLoopBackOff",
                "pod:critical:Pod:checkout/failed:Failed",
            ]
        );
    }

    #[test]
    fn waits_that_cannot_come_good_are_failures_and_ordinary_startup_waits_are_not() {
        let waiting = |name: &str, reason: &str| {
            pod(
                name,
                reason,
                json!({ "phase": "Pending", "waitingReason": reason }),
            )
        };
        let rows = of_pods(vec![
            waiting("bad-config", "CreateContainerConfigError"),
            waiting("create-error", "CreateContainerError"),
            waiting("pull-error", "ErrImagePull"),
            waiting("bad-image", "InvalidImageName"),
            waiting("pull-backoff", "ImagePullBackOff"),
            waiting("creating", "ContainerCreating"),
            waiting("initializing", "PodInitializing"),
        ]);
        assert_eq!(
            brief(&rows),
            [
                "pod:critical:Pod:checkout/bad-config:CreateContainerConfigError",
                "pod:critical:Pod:checkout/bad-image:InvalidImageName",
                "pod:critical:Pod:checkout/create-error:CreateContainerError",
                "pod:critical:Pod:checkout/pull-backoff:ImagePullBackOff",
                "pod:critical:Pod:checkout/pull-error:ErrImagePull",
            ]
        );
    }

    #[test]
    fn both_failures_of_a_pod_with_several_containers_are_said() {
        let rows = of_pods(vec![pod(
            "multi-failure",
            "OOMKilled",
            json!({ "waitingReason": "ImagePullBackOff" }),
        )]);
        assert_eq!(
            brief(&rows),
            ["pod:critical:Pod:checkout/multi-failure:OOMKilled,ImagePullBackOff"]
        );
    }

    #[test]
    fn a_pending_pod_cannot_be_placed_only_when_a_recent_scheduling_warning_names_it() {
        let pending = |name: &str| pod(name, "Pending", json!({ "phase": "Pending" }));
        let rows = derive(
            &[
                pending("blocked"),
                pending("old-warning"),
                pending("different-warning"),
            ],
            &[],
            &[
                warning("a", "Pod/blocked", "FailedScheduling", 2, json!({})),
                warning("b", "Pod/old-warning", "FailedScheduling", 61, json!({})),
                warning("c", "Pod/different-warning", "FailedMount", 2, json!({})),
            ],
            now(),
            ALL,
        );
        let pods: Vec<Value> = rows
            .into_iter()
            .filter(|row| row["source"] == "pod")
            .collect();
        assert_eq!(
            brief(&pods),
            ["pod:critical:Pod:checkout/blocked:Pending,FailedScheduling"]
        );
    }

    #[test]
    fn a_running_pod_is_a_problem_when_short_of_ready_or_restarted_ten_times() {
        let running = |name: &str, ready: &str, restarts: i64| {
            pod(
                name,
                "Running",
                json!({ "ready": ready, "restarts": restarts }),
            )
        };
        let rows = of_pods(vec![
            running("unready", "1/2", 0),
            running("high-restart", "1/1", HIGH_RESTART_COUNT),
            running("both", "0/1", HIGH_RESTART_COUNT + 4),
            running("below-threshold", "1/1", HIGH_RESTART_COUNT - 1),
        ]);
        assert_eq!(
            brief(&rows),
            [
                "pod:warning:Pod:checkout/both:NotReady,HighRestartCount",
                "pod:warning:Pod:checkout/high-restart:HighRestartCount",
                "pod:warning:Pod:checkout/unready:NotReady",
            ]
        );
        assert_eq!(rows[0]["detail"], "0/1 ready · 14 restarts");
        assert_eq!(rows[0]["age"], "3m");
        assert_eq!(rows[0]["created"], "2026-11-04T11:57:00Z");
    }

    #[test]
    fn a_node_is_a_problem_when_not_ready_cordoned_or_under_pressure() {
        let taint = |key: &str| json!({ "key": key, "value": "", "effect": "NoSchedule" });
        let rows = derive(
            &[],
            &[
                node("not-ready", json!({ "status": "NotReady" })),
                node("cordoned", json!({ "unschedulable": true })),
                node(
                    "pressured",
                    json!({ "taints": 2, "taintDetails": [
                        taint("node.kubernetes.io/memory-pressure"),
                        taint("node.kubernetes.io/disk-pressure"),
                    ] }),
                ),
                node("healthy", json!({})),
            ],
            &[],
            now(),
            ALL,
        );
        assert_eq!(
            brief(&rows),
            [
                "node:critical:Node:/not-ready:NotReady",
                "node:critical:Node:/pressured:MemoryPressure,DiskPressure",
                "node:warning:Node:/cordoned:Ready,SchedulingDisabled",
            ]
        );
        assert_eq!(rows[0]["detail"], "worker · v1.34.0");
    }

    #[test]
    fn only_recent_warnings_count_one_row_for_each_object_and_a_custom_group_is_kept() {
        let rows = derive(
            &[],
            &[],
            &[
                warning("a", "Pod/web-7d4b", "BackOff", 2, json!({ "count": 3 })),
                warning("b", "Pod/web-7d4b", "FailedMount", 4, json!({ "count": 2 })),
                warning(
                    "c",
                    "Deployment/api",
                    "ReconcileFailed",
                    5,
                    json!({ "objectApiVersion": "acme.io/v1" }),
                ),
                warning("d", "Pod/old", "BackOff", 61, json!({})),
                warning(
                    "e",
                    "Pod/normal",
                    "Scheduled",
                    1,
                    json!({ "type": "Normal" }),
                ),
                warning("f", "unparseable", "Odd", 1, json!({})),
            ],
            now(),
            ALL,
        );
        assert_eq!(rows.len(), 2, "{rows:?}");
        let of = |kind: &str| rows.iter().find(|row| row["kind"] == kind).unwrap();
        let pod = of("Pod");
        // No such pod is listed: it is gone, and so is what the warning was
        // about.
        assert_eq!(
            brief(std::slice::from_ref(pod)),
            ["event:past:Pod:checkout/web-7d4b:BackOff + 1 other warning"]
        );
        assert_eq!(pod["count"], 5);
        assert_eq!(pod["detail"], "BackOff happened");
        assert_eq!(pod["age"], "2m");
        let custom = of("Deployment");
        // Nothing says how the object is now, only that it was warned about.
        assert_eq!(
            brief(std::slice::from_ref(custom)),
            ["event:warning:Deployment:checkout/api:ReconcileFailed"]
        );
        assert_eq!(custom["group"], "acme.io");
        assert_eq!(custom["count"], 1);
    }

    #[test]
    fn the_warnings_about_a_broken_pod_or_node_are_on_its_own_row() {
        let rows = derive(
            &[pod(
                "bad-image",
                "ImagePullBackOff",
                json!({ "phase": "Pending", "waitingReason": "ImagePullBackOff", "restarts": 0 }),
            )],
            &[node("worker-1", json!({ "status": "NotReady" }))],
            &[
                warning(
                    "a",
                    "Pod/bad-image",
                    "Failed",
                    3,
                    json!({ "count": 4, "message": "Failed to pull image" }),
                ),
                warning(
                    "b",
                    "Pod/bad-image",
                    "BackOff",
                    1,
                    json!({ "count": 2, "message": "Back-off pulling image" }),
                ),
                // A Node's event is recorded in `default`, though a Node has
                // no namespace.
                warning(
                    "c",
                    "Node/worker-1",
                    "NodeNotReady",
                    2,
                    json!({ "namespace": "default" }),
                ),
            ],
            now(),
            ALL,
        );
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(brief(&rows[..1]), ["node:critical:Node:/worker-1:NotReady"]);
        assert_eq!(rows[0]["warning"], "NodeNotReady");
        assert_eq!(
            brief(&rows[1..]),
            ["pod:critical:Pod:checkout/bad-image:ImagePullBackOff"]
        );
        assert_eq!(
            rows[1]["detail"],
            "0/1 ready · 0 restarts · Back-off pulling image"
        );
        assert_eq!(rows[1]["warning"], "BackOff + 1 other warning");
        assert_eq!(rows[1]["count"], 6);
    }

    #[test]
    fn a_warning_about_what_is_fine_now_is_below_everything_current() {
        let rows = derive(
            &[
                pod("recovered", "Running", json!({ "ready": "1/1" })),
                pod("finished", "Completed", json!({ "phase": "Succeeded" })),
                pod("z-crash", "CrashLoopBackOff", json!({})),
            ],
            &[node("worker-1", json!({}))],
            &[
                warning("a", "Pod/recovered", "Unhealthy", 20, json!({})),
                warning("b", "Pod/finished", "BackOff", 20, json!({})),
                warning("c", "Pod/deleted", "BackOff", 20, json!({})),
                warning(
                    "d",
                    "Node/worker-1",
                    "Rebooted",
                    20,
                    json!({ "namespace": "default" }),
                ),
            ],
            now(),
            ALL,
        );
        assert_eq!(
            brief(&rows),
            [
                "pod:critical:Pod:checkout/z-crash:CrashLoopBackOff",
                "event:past:Node:/worker-1:Rebooted",
                "event:past:Pod:checkout/deleted:BackOff",
                "event:past:Pod:checkout/finished:BackOff",
                "event:past:Pod:checkout/recovered:Unhealthy",
            ]
        );
    }

    #[test]
    fn a_warning_stays_current_for_a_pod_that_has_not_come_up_yet() {
        let rows = derive(
            &[pod(
                "no-volume",
                "ContainerCreating",
                json!({ "phase": "Pending", "waitingReason": "ContainerCreating" }),
            )],
            &[],
            &[warning("a", "Pod/no-volume", "FailedMount", 1, json!({}))],
            now(),
            ALL,
        );
        assert_eq!(
            brief(&rows),
            ["event:warning:Pod:checkout/no-volume:FailedMount"]
        );
    }

    #[test]
    fn a_pod_or_node_is_not_called_fine_when_its_list_was_not_read_whole() {
        let events = [
            warning("a", "Pod/web", "BackOff", 1, json!({})),
            warning(
                "b",
                "Node/worker-1",
                "NodeNotReady",
                1,
                json!({ "namespace": "default" }),
            ),
        ];
        let severities = |known: Known| -> Vec<String> {
            let rows = derive(&[], &[], &events, now(), known);
            rows.iter()
                .map(|row| text(row, "severity").to_string())
                .collect()
        };
        let unknown = Known {
            pods: false,
            nodes: false,
        };
        assert_eq!(severities(unknown), ["warning", "warning"]);
        assert_eq!(severities(ALL), ["past", "past"]);
        // Each list answers for its own.
        let pods_only = Known {
            pods: true,
            nodes: false,
        };
        assert_eq!(severities(pods_only), ["warning", "past"]);
    }

    /// The three reads together. A list is known only when it was read
    /// whole: every case here but the first leaves the pod's warning current.
    #[test]
    fn a_list_that_was_not_read_whole_is_a_gap_and_leaves_its_warnings_current() {
        let events = || {
            Ok(Listed::from(vec![
                warning("a", "Pod/web", "BackOff", 1, json!({})),
                warning(
                    "b",
                    "Node/worker-1",
                    "NodeNotReady",
                    1,
                    json!({ "namespace": "default" }),
                ),
            ]))
        };
        let whole = || Ok(Listed::default());
        let said = |pods: Result<Listed, String>, nodes: Result<Listed, String>| {
            let listed = read(vec![pods, nodes, events()], now()).unwrap();
            // The rows are whole as far as they go: what is missing is in
            // the gaps alone.
            assert!(listed.unread.is_empty() && !listed.cut);
            (brief(&listed.rows), listed.gaps)
        };
        let gap = |what: &str, why: &str| vec![(what.to_string(), why.to_string())];
        let (pod_now, pod_past) = (
            "event:warning:Pod:checkout/web:BackOff",
            "event:past:Pod:checkout/web:BackOff",
        );
        let (node_now, node_past) = (
            "event:warning:Node:/worker-1:NodeNotReady",
            "event:past:Node:/worker-1:NodeNotReady",
        );

        assert_eq!(
            said(whole(), whole()),
            (vec![node_past.into(), pod_past.into()], vec![])
        );
        let refused = "pods is forbidden";
        assert_eq!(
            said(Err(refused.into()), whole()),
            (
                vec![pod_now.into(), node_past.into()],
                gap("the pods", refused)
            )
        );
        let partly = Listed {
            unread: vec![("payments".into(), refused.into())],
            ..Listed::default()
        };
        assert_eq!(
            said(Ok(partly), whole()),
            (
                vec![pod_now.into(), node_past.into()],
                gap("the pods in payments", refused)
            )
        );
        let cut = Listed {
            cut: true,
            ..Listed::default()
        };
        assert_eq!(
            said(Ok(cut), whole()),
            (
                vec![pod_now.into(), node_past.into()],
                gap(
                    "the pods past the first 2000",
                    "A read returns no more than 2000 rows."
                )
            )
        );
        assert_eq!(
            said(whole(), Err("nodes is forbidden".into())),
            (
                vec![node_now.into(), pod_past.into()],
                gap("the nodes", "nodes is forbidden")
            )
        );
    }

    #[test]
    fn the_problems_are_of_what_was_read_and_of_nothing_when_nothing_was() {
        let crashing = || {
            Ok(Listed::from(vec![pod(
                "web",
                "CrashLoopBackOff",
                json!({}),
            )]))
        };
        let unready = || {
            Ok(Listed::from(vec![node(
                "worker-1",
                json!({ "status": "NotReady" }),
            )]))
        };
        // The events refused: the pods and the nodes still say theirs.
        let listed = read(
            vec![crashing(), unready(), Err("events is forbidden".into())],
            now(),
        );
        let listed = listed.unwrap();
        assert_eq!(
            brief(&listed.rows),
            [
                "node:critical:Node:/worker-1:NotReady",
                "pod:critical:Pod:checkout/web:CrashLoopBackOff",
            ]
        );
        assert_eq!(
            listed.gaps,
            [("the events".to_string(), "events is forbidden".to_string())]
        );
        // Not one of the three: that is a read that failed, for the first
        // reason, and not a cluster with no problems.
        let refused = |what: &str| Err(format!("{what} is forbidden"));
        assert_eq!(
            read(
                vec![refused("pods"), refused("nodes"), refused("events")],
                now()
            ),
            Err("pods is forbidden".to_string())
        );
    }

    #[test]
    fn the_count_is_of_what_is_wrong_now_and_at_least_that_over_a_gap() {
        let of = |severity: &str| json!({ "severity": severity });
        let said = |rows: &[Value], whole: bool| {
            let rows: Vec<&Value> = rows.iter().collect();
            counted(&rows, whole)
        };
        assert_eq!(said(&[], true), "No current problems");
        assert_eq!(said(&[of("critical")], true), "1 current problem");
        assert_eq!(
            said(&[of("critical"), of("warning"), of("unknown")], true),
            "3 current problems"
        );
        // A warning about what is fine now is not a problem of now.
        assert_eq!(
            said(&[of("critical"), of("past"), of("past")], true),
            "1 current problem, 2 earlier warnings"
        );
        assert_eq!(
            said(&[of("past")], true),
            "No current problems, 1 earlier warning"
        );
        // Over a gap there may be more, and none found is not none.
        assert_eq!(
            said(&[of("critical"), of("past")], false),
            "At least 1 current problem, 1 earlier warning"
        );
        assert_eq!(said(&[], false), "No problems found in what was read");
        assert_eq!(
            said(&[of("past")], false),
            "No current problems found in what was read, 1 earlier warning"
        );
    }

    #[test]
    fn a_custom_resource_called_pod_is_not_the_pod_of_that_name() {
        let rows = derive(
            &[pod("web", "CrashLoopBackOff", json!({}))],
            &[],
            &[warning(
                "a",
                "Pod/web",
                "ReconcileFailed",
                1,
                json!({ "objectApiVersion": "acme.io/v1" }),
            )],
            now(),
            ALL,
        );
        let said: Vec<String> = rows
            .iter()
            .map(|row| format!("{}:{}", text(row, "source"), text(row, "severity")))
            .collect();
        assert_eq!(said, ["pod:critical", "event:warning"]);
    }

    #[test]
    fn critical_is_before_warning_before_unknown_and_each_row_has_a_name_of_its_own() {
        let rows = derive(
            &[
                pod("z-unready", "Running", json!({ "ready": "0/1" })),
                pod("a-crash", "CrashLoopBackOff", json!({})),
                pod(
                    "unknown",
                    "BrandNewState",
                    json!({ "phase": "BrandNewState" }),
                ),
            ],
            &[node("b-node", json!({ "status": "NotReady" }))],
            &[
                warning("a", "Service/web", "Odd", 1, json!({})),
                warning("b", "Deployment/web", "Odd", 1, json!({})),
            ],
            now(),
            ALL,
        );
        let said: Vec<String> = rows
            .iter()
            .map(|row| {
                format!(
                    "{}:{}/{}",
                    text(row, "severity"),
                    text(row, "kind"),
                    text(row, "object")
                )
            })
            .collect();
        assert_eq!(
            said,
            [
                "critical:Node/b-node",
                "critical:Pod/a-crash",
                "warning:Deployment/web",
                "warning:Pod/z-unready",
                "warning:Service/web",
                "unknown:Pod/unknown",
            ]
        );
        // The list tells its rows apart by namespace and name: two objects
        // of one name in one namespace are two rows.
        let mut names: Vec<(&str, &str)> = rows
            .iter()
            .map(|row| (text(row, "namespace"), text(row, "name")))
            .collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), rows.len());
    }

    #[test]
    fn an_event_with_no_time_or_with_no_object_is_no_problem() {
        let rows = derive(
            &[],
            &[],
            &[
                warning("a", "Pod/web", "BackOff", 1, json!({ "created": null })),
                warning(
                    "b",
                    "Pod/web",
                    "BackOff",
                    1,
                    json!({ "created": "yesterday" }),
                ),
                warning("c", "/web", "BackOff", 1, json!({})),
                warning("d", "Pod/", "BackOff", 1, json!({})),
            ],
            now(),
            ALL,
        );
        assert_eq!(brief(&rows), Vec::<String>::new());
    }
}
