//! The overview of one cluster (#1184): the first screen of a cluster, and
//! the first that is not a list.
//!
//! It is made of parts, each read on its own and each saying its own state:
//! there is no moment when "the overview" is loaded or has failed as a whole.
//! What could not be read is said once, above the parts, with the reason in
//! the words of whatever failed; parts that failed for one reason share one
//! notice, since an unreachable cluster fails all of them alike.
//!
//! A count that could not be had is never drawn as zero: a refused count and
//! an empty cluster are the same picture and opposite facts.

use std::future::Future;

use gpui_kit::base::{h_flex, v_flex, StyledExt as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::label::Label;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::{div, px, Context, EventEmitter, SharedString, Window};
use serde_json::{json, Value};

use crate::backend::{Backend, Listed};
use crate::components::{sentence, CountRow, Facts, SectionHead, Stat, StateLine, Stats, Unread};
use crate::kinds;
use crate::problems::short_of_ready;
use crate::status::{pod_status, Tone};

/// What stands for a figure there is none of yet.
const NO_FIGURE: &str = "—";

/// A kind the overview counts: where the API serves it, and the screen that
/// lists it. Said in full so that counting asks the cluster nothing about
/// what kinds it has.
struct Counted {
    kind: &'static str,
    group: &'static str,
    plural: &'static str,
    screen: &'static str,
}

const fn counted(
    kind: &'static str,
    group: &'static str,
    plural: &'static str,
    screen: &'static str,
) -> Counted {
    Counted {
        kind,
        group,
        plural,
        screen,
    }
}

/// The design's "Objects by kind", in its order.
const COUNTED: &[Counted] = &[
    counted("Pod", "", "pods", "pods"),
    counted("Deployment", "apps", "deployments", "deployments"),
    counted("StatefulSet", "apps", "statefulsets", "statefulsets"),
    counted("DaemonSet", "apps", "daemonsets", "daemonsets"),
    counted("Service", "", "services", "services"),
];

/// Whether the cluster serves metrics. Not being able to ask is not the
/// same as there being none.
#[derive(Debug, PartialEq)]
enum Metrics {
    /// With the version of the metrics API it serves, where it said one.
    Served(String),
    NotServed,
    Unasked,
}

/// What `k8s.clusterFacts` says of a cluster. An empty provider or region
/// is one the cluster did not give.
#[derive(Debug, PartialEq)]
struct ControlPlane {
    provider: String,
    region: String,
    metrics: Metrics,
}

/// How a figure stands, and in what tone; nothing where there is nothing to
/// say, as of no pods at all.
type Stands = Option<(String, Tone)>;

fn text<'a>(of: &'a Value, key: &str) -> &'a str {
    of[key].as_str().unwrap_or_default()
}

/// The server's version from `k8s.clusterInfo`, which answers a cluster it
/// could not reach with the reason and no version.
fn version(answer: &Value) -> Result<String, String> {
    match (answer["reachable"].as_bool(), answer["version"].as_str()) {
        (Some(true), Some(version)) => Ok(version.to_string()),
        _ => Err(match text(answer, "error") {
            "" => "k8s.clusterInfo answered without a version".to_string(),
            reason => reason.to_string(),
        }),
    }
}

fn control_plane(answer: &Value) -> ControlPlane {
    let metrics = &answer["metricsServer"];
    ControlPlane {
        provider: text(answer, "provider").to_string(),
        region: text(answer, "region").to_string(),
        metrics: match text(metrics, "state") {
            "present" => Metrics::Served(text(metrics, "version").to_string()),
            "absent" => Metrics::NotServed,
            _ => Metrics::Unasked,
        },
    }
}

/// How many nodes, and whether all are ready, from what `k8s.listNodes`
/// listed. A list cut short has not seen every node: there are more than it
/// holds, and it cannot say that all are ready.
fn nodes(listed: &Listed) -> (String, Stands) {
    let rows = &listed.rows;
    let unready = rows.iter().filter(|row| text(row, "status") != "Ready");
    let unready = unready.count();
    let cordoned = rows.iter().filter(|row| row["unschedulable"] == true);
    let cordoned = cordoned.count();
    let mut said = Vec::new();
    match unready {
        0 if listed.cut => {}
        0 => said.push("all ready".to_string()),
        some => said.push(format!("{some} not ready")),
    }
    if cordoned > 0 {
        said.push(format!("{cordoned} cordoned"));
    }
    let tone = match (unready, cordoned) {
        (0, 0) => Tone::Success,
        (0, _) => Tone::Warning,
        _ => Tone::Danger,
    };
    // Nothing is said of no nodes, nor of a cut list with nothing amiss.
    let stands = (!rows.is_empty() && !said.is_empty()).then(|| {
        let said = said.join(", ");
        match listed.cut {
            true => (sentence(&format!("at least {said}")), tone),
            false => (sentence(&said), tone),
        }
    });
    let more = if listed.cut { "+" } else { "" };
    (format!("{}{more}", rows.len()), stands)
}

/// How many pods, and how many of them are not ready, from
/// `k8s.podOverview`: every pod of the cluster, with each that is not
/// simply running described. Not ready are those the pods list marks as
/// failing or waiting, and those running with fewer containers ready than
/// they have, which that list shows in its Ready column alone.
fn pods(answer: &Value) -> Result<(i64, Stands), String> {
    let total = answer["total"].as_i64();
    let total = total.ok_or("k8s.podOverview answered without its total")?;
    // The pods list's own reading of each, so that one it marks is counted
    // here.
    let tones = answer["unsettled"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|pod| {
            let phase = text(pod, "phase");
            let tone = pod_status(phase, text(pod, "status"), text(pod, "waitingReason")).1;
            match tone {
                Tone::Success if phase == "Running" && short_of_ready(text(pod, "ready")) => {
                    Tone::Warning
                }
                tone => tone,
            }
        });
    let flagged: Vec<Tone> = tones
        .filter(|tone| matches!(tone, Tone::Danger | Tone::Warning))
        .collect();
    let worst = match flagged.contains(&Tone::Danger) {
        true => Tone::Danger,
        false => Tone::Warning,
    };
    let cut = answer["truncated"] == true;
    let stands = match (total, flagged.len(), cut) {
        (0, ..) | (_, 0, true) => None,
        (_, 0, false) => Some(("All ready".to_string(), Tone::Success)),
        (_, some, true) => Some((format!("At least {some} not ready"), worst)),
        (_, some, false) => Some((format!("{some} not ready"), worst)),
    };
    Ok((total, stands))
}

/// How much of what the nodes can give the pods have asked for, from
/// `k8s.nodeCapacityOverview`: the fuller of CPU and memory over every
/// node together, and which of the two it is.
fn promised(answer: &Value) -> Result<(String, Stands), String> {
    let nodes = answer["nodes"].as_array();
    let nodes = nodes.ok_or("k8s.nodeCapacityOverview answered without its nodes")?;
    let sum = |field: &str| {
        nodes
            .iter()
            .filter_map(|node| node[field].as_i64())
            .sum::<i64>()
    };
    // A share of nothing is not a share: no node said what it can give.
    let share = |asked: &str, gives: &str| match sum(gives) {
        0 => Err("No node says how much CPU and memory it can give".to_string()),
        gives => Ok((sum(asked) * 100 + gives / 2) / gives),
    };
    let cpu = share("requestedCpuMillicores", "allocatableCpuMillicores")?;
    let memory = share("requestedMemoryMiB", "allocatableMemoryMiB")?;
    // More asked for than there is: the next pod may find no node.
    let tone = match cpu.max(memory) > 100 {
        true => Tone::Danger,
        false => Tone::Neutral,
    };
    let tight = match cpu.cmp(&memory) {
        std::cmp::Ordering::Greater => Some("CPU is the tight one"),
        std::cmp::Ordering::Less => Some("Memory is the tight one"),
        std::cmp::Ordering::Equal => None,
    };
    let stands = tight.map(|tight| (tight.to_string(), tone));
    Ok((format!("{}%", cpu.max(memory)), stands))
}

/// The CPU in millicores and the memory in MiB the nodes use, from
/// `k8s.nodeMetrics`.
fn in_use(answer: &Value) -> Result<[i64; 2], String> {
    let nodes = answer["metrics"]
        .as_array()
        .filter(|nodes| !nodes.is_empty());
    let nodes = nodes.ok_or("k8s.nodeMetrics measured no node")?;
    let sum = |field: &str| nodes.iter().filter_map(|node| node[field].as_i64()).sum();
    Ok([sum("cpuMillicores"), sum("memoryMiB")])
}

/// The CPU in millicores and the memory in MiB the nodes can give, from
/// `k8s.nodeCapacityOverview`; nothing where it did not say.
fn gives(answer: &Value) -> Option<[i64; 2]> {
    let nodes = answer["nodes"].as_array()?;
    let sum = |field: &str| nodes.iter().filter_map(|node| node[field].as_i64()).sum();
    Some([sum("allocatableCpuMillicores"), sum("allocatableMemoryMiB")])
}

/// What is in use of what the nodes give, as a tile says it, and the share
/// where what they give is known: `per` of the read's unit to one of `unit`.
fn used(used: i64, gives: Option<i64>, per: f64, unit: &str) -> (String, Option<u8>) {
    // To one place, and a whole number without its ".0".
    let in_unit = |amount: i64| {
        let said = format!("{:.1}", amount as f64 / per);
        said.strip_suffix(".0").map(str::to_string).unwrap_or(said)
    };
    match gives.filter(|gives| *gives > 0) {
        Some(gives) => {
            let share = ((used * 100 + gives / 2) / gives).clamp(0, 100) as u8;
            (
                format!("{} of {} {unit}", in_unit(used), in_unit(gives)),
                Some(share),
            )
        }
        None => (format!("{} {unit}", in_unit(used)), None),
    }
}

/// The count of each of [`COUNTED`], or why that one could not be counted,
/// from `k8s.countResources`.
fn counts(answer: &Value) -> Result<Vec<Result<i64, String>>, String> {
    match answer["counts"].as_array() {
        Some(counts) if counts.len() == COUNTED.len() => Ok(counts
            .iter()
            .map(|one| match (one["count"].as_i64(), text(one, "error")) {
                (Some(count), _) => Ok(count),
                (None, "") => Err("k8s.countResources gave no count and no reason".to_string()),
                (None, reason) => Err(reason.to_string()),
            })
            .collect()),
        _ => Err("k8s.countResources answered without its counts".to_string()),
    }
}

/// What `k8s.countResources` is asked of `cluster`: each of [`COUNTED`], in
/// every namespace.
fn count_input(cluster: &str) -> Value {
    let kinds: Vec<Value> = COUNTED
        .iter()
        .map(|one| {
            json!({
                "kind": one.kind, "group": one.group, "version": "v1",
                "plural": one.plural, "namespaced": true,
            })
        })
        .collect();
    json!({ "context": cluster, "kinds": kinds })
}

/// One part of the overview: being read, read, or not read and why.
enum Part<T> {
    Reading,
    Done(T),
    Failed(String),
}

impl<T> From<Result<T, String>> for Part<T> {
    fn from(read: Result<T, String>) -> Self {
        match read {
            Ok(read) => Part::Done(read),
            Err(reason) => Part::Failed(reason),
        }
    }
}

/// The answer to one of the overview's reads.
enum Arrived {
    Version(Result<String, String>),
    Plane(Result<ControlPlane, String>),
    Nodes(Result<(String, Stands), String>),
    Pods(Result<(i64, Stands), String>),
    /// With what the nodes can give, where the same answer said.
    Promised(Result<(String, Stands), String>, Option<[i64; 2]>),
    Uses(Result<[i64; 2], String>),
    Counts(Result<Vec<Result<i64, String>>, String>),
}

/// The reader asked for the list of a screen, by pressing its count.
pub struct Open(pub &'static str);

/// The overview of one cluster.
pub struct Overview {
    /// The cluster's name, as the navigation shows it.
    cluster: String,
    /// What the backend is asked for it by: its pinned ID.
    asks: String,
    /// How many times it was read: an answer to an earlier read is late.
    asked: usize,
    version: Part<String>,
    plane: Part<ControlPlane>,
    nodes: Part<(String, Stands)>,
    pods: Part<(i64, Stands)>,
    /// How much of what the nodes can give is asked for.
    promised: Part<(String, Stands)>,
    /// The CPU and memory the nodes can give, and what they use of it.
    gives: Option<[i64; 2]>,
    uses: Part<[i64; 2]>,
    counts: Part<Vec<Result<i64, String>>>,
}

impl EventEmitter<Open> for Overview {}

impl Overview {
    pub fn new(cluster: impl Into<String>, asks: impl Into<String>) -> Self {
        Self {
            cluster: cluster.into(),
            asks: asks.into(),
            asked: 0,
            version: Part::Reading,
            plane: Part::Reading,
            nodes: Part::Reading,
            pods: Part::Reading,
            promised: Part::Reading,
            gives: None,
            uses: Part::Reading,
            counts: Part::Reading,
        }
    }

    /// Ask the backend for every part, each on its own, and show each as it
    /// arrives.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        *self = Self {
            asked: self.asked + 1,
            ..Self::new(self.cluster.clone(), self.asks.clone())
        };
        let backend = cx.global::<Backend>();
        let cluster = json!({ "context": self.asks });
        let ask = |capability, input| backend.call::<Value>(capability, input);
        // Every read is on its way before any is waited for.
        let info = ask("k8s.clusterInfo", cluster.clone());
        let facts = ask("k8s.clusterFacts", cluster.clone());
        let capacity = ask("k8s.nodeCapacityOverview", cluster.clone());
        let metrics = ask("k8s.nodeMetrics", cluster.clone());
        let overview = ask("k8s.podOverview", cluster);
        let counted = ask("k8s.countResources", count_input(&self.asks));
        let listed = kinds::of("nodes").expect("nodes are a kind");
        let listed = backend.list(listed, &self.asks, &[]);

        self.when(cx, async {
            Arrived::Version(info.await.and_then(|answer| version(&answer)))
        });
        self.when(cx, async {
            Arrived::Plane(facts.await.map(|answer| control_plane(&answer)))
        });
        self.when(cx, async {
            Arrived::Nodes(listed.await.map(|listed| nodes(&listed)))
        });
        self.when(cx, async {
            Arrived::Pods(overview.await.and_then(|answer| pods(&answer)))
        });
        self.when(cx, async {
            let capacity = capacity.await;
            let gives = capacity.as_ref().ok().and_then(gives);
            Arrived::Promised(capacity.and_then(|answer| promised(&answer)), gives)
        });
        self.when(cx, async {
            Arrived::Uses(metrics.await.and_then(|answer| in_use(&answer)))
        });
        self.when(cx, async {
            Arrived::Counts(counted.await.and_then(|answer| counts(&answer)))
        });
        cx.notify();
    }

    /// Show what `read` comes back with, as an answer to this time of
    /// asking.
    fn when(&self, cx: &mut Context<Self>, read: impl Future<Output = Arrived> + 'static) {
        let asked = self.asked;
        cx.spawn(async move |this, cx| {
            let part = read.await;
            // The reader may have left the overview meanwhile.
            this.update(cx, |this, cx| this.arrived(asked, part, cx))
                .ok();
        })
        .detach();
    }

    /// The answer to one read of the time numbered `asked`. One of an
    /// earlier time is late: the reader asked again since.
    fn arrived(&mut self, asked: usize, part: Arrived, cx: &mut Context<Self>) {
        if asked != self.asked {
            return;
        }
        match part {
            Arrived::Version(read) => self.version = read.into(),
            Arrived::Plane(read) => self.plane = read.into(),
            Arrived::Nodes(read) => self.nodes = read.into(),
            Arrived::Pods(read) => self.pods = read.into(),
            Arrived::Promised(read, gives) => {
                self.promised = read.into();
                self.gives = gives;
            }
            Arrived::Uses(read) => self.uses = read.into(),
            Arrived::Counts(read) => self.counts = read.into(),
        }
        cx.notify();
    }

    /// The cluster this is about, with what is known of it so far.
    fn of(&self) -> String {
        let mut of = vec![self.cluster.as_str()];
        if let Part::Done(plane) = &self.plane {
            of.push(&plane.provider);
        }
        if let Part::Done(version) = &self.version {
            of.push(version);
        }
        of.retain(|part| !part.is_empty());
        of.join(" · ")
    }

    /// Each part that could not be read, and why.
    fn failed(&self) -> Vec<(String, String)> {
        fn why<T>(part: &Part<T>) -> Option<&String> {
            match part {
                Part::Failed(reason) => Some(reason),
                _ => None,
            }
        }
        let parts = [
            ("the server's version", why(&self.version)),
            ("the control plane's facts", why(&self.plane)),
            ("the nodes", why(&self.nodes)),
            ("the pods", why(&self.pods)),
            ("what the pods ask of the nodes", why(&self.promised)),
            // A cluster that serves no metrics has none to read.
            (
                "what the nodes use",
                why(&self.uses).filter(|_| !self.unmeasured()),
            ),
            ("the counts", why(&self.counts)),
        ];
        let mut failed: Vec<(String, String)> = parts
            .into_iter()
            .filter_map(|(what, why)| Some((what.to_string(), why?.clone())))
            .collect();
        if let Part::Done(counts) = &self.counts {
            for (one, count) in COUNTED.iter().zip(counts) {
                if let Err(reason) = count {
                    failed.push((format!("the count of {}", one.title()), reason.clone()));
                }
            }
        }
        failed
    }

    /// The cluster said it serves no metrics.
    fn unmeasured(&self) -> bool {
        matches!(&self.plane, Part::Done(plane) if plane.metrics == Metrics::NotServed)
    }

    /// The tile for what the nodes use of their CPU (`of` 0) or memory (1).
    fn in_use(
        &self,
        id: &'static str,
        counts: &'static str,
        of: usize,
        per: f64,
        unit: &str,
    ) -> Stat {
        let none = Stat::new(id, counts, NO_FIGURE);
        match &self.uses {
            Part::Reading => none.stands("Reading", Tone::Neutral),
            Part::Failed(_) if self.unmeasured() => none.stands("No metrics-server", Tone::Neutral),
            Part::Failed(_) => none.stands("Not read", Tone::Danger),
            Part::Done(uses) => {
                let gives = self.gives.map(|gives| gives[of]);
                let (figure, share) = used(uses[of], gives, per, unit);
                let stat = Stat::new(id, counts, figure);
                match share {
                    Some(share) => stat.meter(share),
                    None => stat,
                }
            }
        }
    }

    fn figure<N: ToString>(
        id: &'static str,
        counts: &'static str,
        part: &Part<(N, Stands)>,
    ) -> Stat {
        match part {
            Part::Reading => Stat::new(id, counts, NO_FIGURE).stands("Reading", Tone::Neutral),
            Part::Failed(_) => Stat::new(id, counts, NO_FIGURE).stands("Not read", Tone::Danger),
            Part::Done((figure, stands)) => {
                let stat = Stat::new(id, counts, figure.to_string());
                match stands {
                    Some((said, tone)) => stat.stands(said.clone(), *tone),
                    None => stat,
                }
            }
        }
    }

    fn render_plane(&self) -> Facts {
        let facts = Facts::new("plane").fact(
            "Version",
            match &self.version {
                Part::Reading => "Reading".to_string(),
                Part::Done(version) => version.clone(),
                Part::Failed(_) => "Not read".to_string(),
            },
        );
        let plane = match &self.plane {
            Part::Reading => return facts.fact("Metrics", "Reading"),
            Part::Failed(_) => return facts.fact("Metrics", "Not read"),
            Part::Done(plane) => plane,
        };
        // What the cluster did not give is left out: a word in its place
        // would look like an answer.
        let given = [("Provider", &plane.provider), ("Region", &plane.region)];
        let facts = given
            .into_iter()
            .filter(|(_, value)| !value.is_empty())
            .fold(facts, |facts, (name, value)| {
                facts.fact(name, value.clone())
            });
        facts.fact(
            "Metrics",
            match &plane.metrics {
                Metrics::Served(version) => format!("metrics-server {version}").trim().to_string(),
                Metrics::NotServed => "Not served".to_string(),
                Metrics::Unasked => "Could not be asked".to_string(),
            },
        )
    }

    fn render_counts(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = COUNTED.iter().enumerate().map(|(at, one)| {
            let count = match &self.counts {
                Part::Reading => "Reading".to_string(),
                Part::Done(counts) => match &counts[at] {
                    Ok(count) => count.to_string(),
                    Err(_) => "Not counted".to_string(),
                },
                Part::Failed(_) => "Not counted".to_string(),
            };
            let screen = one.screen;
            CountRow::new(
                SharedString::from(format!("count-{screen}")),
                one.title(),
                count,
                cx.listener(move |_, _, _, cx| cx.emit(Open(screen))),
            )
        });
        // As wide as the design's rail, however wide the page.
        v_flex()
            .id("counts")
            .test_support()
            .max_w(px(320.))
            .px_3()
            .py_1p5()
            .children(rows)
    }
}

impl Counted {
    /// What the row is called: the title of the list it opens.
    fn title(&self) -> &'static str {
        kinds::of(self.screen).map_or(self.kind, |kind| kind.title)
    }
}

impl Render for Overview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let head = h_flex()
            // As the head of a list, so nothing moves between screens.
            .h(px(32.))
            .flex_none()
            .mx_5()
            .mt_4()
            .gap_3()
            .child(
                Label::new("Cluster overview")
                    .text_xl()
                    .font_semibold()
                    .flex_none(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(StateLine::new("overview-of", self.of()).one_line()),
            )
            .child(
                Button::new("refresh")
                    .outline()
                    .label("Refresh")
                    .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
            );

        let unread = Unread::each("unread", &self.failed());
        let tiles = Stats::new(
            "figures",
            [
                Self::figure("stat-nodes", "Nodes", &self.nodes),
                Self::figure("stat-pods", "Pods", &self.pods),
                self.in_use("stat-cpu", "CPU in use", 0, 1000., "cores"),
                self.in_use("stat-memory", "Memory in use", 1, 1024., "Gi"),
                Self::figure("stat-promised", "Requests promised", &self.promised),
            ],
        );

        v_flex().size_full().child(head).child(
            // The room under the head is inside what scrolls: a margin
            // on it would push its foot below the page.
            v_flex()
                .flex_1()
                .min_h_0()
                .pt_4()
                .child(v_flex().flex_none().mx_5().mb_4().gap_3().children(unread))
                .child(tiles)
                .child(SectionHead::new("Control plane"))
                .child(div().flex_none().px_5().py_3().child(self.render_plane()))
                // The counts are of the whole cluster, whatever namespaces
                // the lists they open are on.
                .child(
                    SectionHead::new("Objects by kind")
                        .note("In every namespace")
                        .divided(),
                )
                .child(div().flex_none().child(self.render_counts(cx)))
                .overflow_y_scrollbar(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use gpui_kit::base::test_support::texts;
    use gpui_kit::base::Root;
    use gpui_kit::prelude::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{px, size, App, ElementId, Entity, Role, TestAppContext, Window, WindowHandle};
    use serde_json::{json, Value};
    use srelens_kube::client_cache::ClientCache;
    use srelens_kube::test_support::{fake_api, Seen};

    use super::{
        control_plane, count_input, counts, in_use, nodes, pods, promised, used, version, Arrived,
        ControlPlane, Metrics, Open, Overview,
    };
    use crate::backend::{Backend, Listed};
    use crate::fixtures::{a_cluster, backend_answering};
    use crate::kinds;
    use crate::status::Tone;

    type Opened = (WindowHandle<Root>, Entity<Overview>);

    /// The overview of `kind-demo`, alone in a window, with nothing asked.
    fn open(cx: &mut TestAppContext) -> Opened {
        cx.update(gpui_kit::init);
        let mut overview = None;
        let window = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
            let view = cx.new(|_| Overview::new("kind-demo", "/k/config#kind-demo"));
            overview = Some(view.clone());
            Root::new(view, window, cx)
        });
        (window, overview.unwrap())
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

    type Asked = Arc<Mutex<Vec<(&'static str, Value)>>>;

    /// Stand in for the clusters with `answer`. Gives what was asked.
    fn answering(
        cx: &mut TestAppContext,
        answer: impl Fn(&'static str, &Value) -> Result<Value, String> + Send + Sync + 'static,
    ) -> Asked {
        let asked = Asked::default();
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

    /// Read the overview and wait until no part is still being read.
    fn read(cx: &mut TestAppContext, opened: &Opened) {
        cx.update(|cx| opened.1.update(cx, |overview, cx| overview.load(cx)));
        until(cx, opened, |window| {
            let parts = said(window);
            !parts.is_empty() && parts.iter().all(|part| !part.contains("Reading"))
        });
    }

    fn label(window: &Window, id: &'static str) -> Option<String> {
        window
            .try_find(id)
            .and_then(|found| found.label().map(str::to_string))
    }

    /// The figures, then the facts, then the counts, as a reader meets them.
    fn said(window: &mut Window) -> Vec<String> {
        let mut said: Vec<String> = [
            "stat-nodes",
            "stat-pods",
            "stat-cpu",
            "stat-memory",
            "stat-promised",
        ]
        .into_iter()
        .filter_map(|id| label(window, id))
        .collect();
        said.extend(facts(window));
        said.extend(rows(window));
        said
    }

    /// The control plane's facts: each name, then its value.
    fn facts(window: &mut Window) -> Vec<String> {
        let plane = ElementId::from("plane");
        texts(window)
            .iter()
            .filter(|text| text.path().contains(&plane))
            .map(|text| text.text().to_string())
            .collect()
    }

    /// The counted rows, as a screen reader names them.
    fn rows(window: &mut Window) -> Vec<String> {
        let counts = window.within("counts");
        counts
            .find_all_by_role(Role::Button)
            .iter()
            .filter_map(|row| row.label().map(str::to_string))
            .collect()
    }

    const READ: [&str; 12] = [
        "Nodes: 3, All ready",
        "Pods: 38, 2 not ready",
        "CPU in use: 0.5 of 4 cores, 13%",
        "Memory in use: 2 of 8 Gi, 25%",
        "Requests promised: 61%, Memory is the tight one",
        "Version",
        "v1.36.1",
        "Provider",
        "kind",
        "Metrics",
        "metrics-server v1beta1",
        "Pods, 38",
    ];

    #[gpui_kit::test]
    fn every_part_says_what_was_read_of_the_cluster_by_what_it_is_asked_by(
        cx: &mut TestAppContext,
    ) {
        let asked = answering(cx, a_cluster);
        let opened = open(cx);
        read(cx, &opened);
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "overview-of").as_deref(),
                Some("kind-demo · kind · v1.36.1")
            );
            let said = said(window);
            assert_eq!(said[..12], READ);
            assert_eq!(
                said[12..],
                [
                    "Deployments, 16",
                    "StatefulSets, 2",
                    "DaemonSets, 3",
                    "Services, 21"
                ]
            );
            // Nothing could not be read, so nothing is said of that.
            assert!(window.try_find("unread-0").is_none());
            let drawn: Vec<String> = texts(window).iter().map(|t| t.text().to_string()).collect();
            for heading in [
                "Cluster overview",
                "Control plane",
                "Objects by kind",
                "In every namespace",
            ] {
                assert!(
                    drawn.iter().any(|text| text == heading),
                    "{heading}: {drawn:?}"
                );
            }
        });
        // Each part was asked for once, of the cluster by its pinned ID.
        let mut asked = asked.lock().unwrap().clone();
        asked.sort_by_key(|(capability, _)| *capability);
        let capabilities: Vec<&str> = asked.iter().map(|(capability, _)| *capability).collect();
        assert_eq!(
            capabilities,
            [
                "k8s.clusterFacts",
                "k8s.clusterInfo",
                "k8s.countResources",
                "k8s.listNodes",
                "k8s.nodeCapacityOverview",
                "k8s.nodeMetrics",
                "k8s.podOverview"
            ]
        );
        for (capability, input) in &asked {
            assert_eq!(input["context"], "/k/config#kind-demo", "{capability}");
        }
        // Counted where the API serves each, so the cluster is asked nothing
        // about what kinds it has; and in every namespace.
        assert_eq!(asked[2].1, count_input("/k/config#kind-demo"));
        assert_eq!(
            asked[2].1["kinds"][1],
            json!({ "kind": "Deployment", "group": "apps", "version": "v1",
                "plural": "deployments", "namespaced": true })
        );
        assert_eq!(asked[2].1.get("namespaces"), None);
    }

    #[gpui_kit::test]
    fn a_part_says_it_is_being_read_until_its_own_answer_arrives(cx: &mut TestAppContext) {
        let opened = open(cx);
        see(cx, &opened, |window, _| {
            assert_eq!(label(window, "overview-of").as_deref(), Some("kind-demo"));
            assert_eq!(
                said(window),
                [
                    "Nodes: —, Reading",
                    "Pods: —, Reading",
                    "CPU in use: —, Reading",
                    "Memory in use: —, Reading",
                    "Requests promised: —, Reading",
                    "Version",
                    "Reading",
                    "Metrics",
                    "Reading",
                    "Pods, Reading",
                    "Deployments, Reading",
                    "StatefulSets, Reading",
                    "DaemonSets, Reading",
                    "Services, Reading",
                ]
            );
        });
        // The nodes arrive: the other parts are still on their way.
        let nodes = Arrived::Nodes(Ok(("3".into(), Some(("All ready".into(), Tone::Success)))));
        cx.update(|cx| {
            opened
                .1
                .update(cx, |overview, cx| overview.arrived(0, nodes, cx))
        });
        see(cx, &opened, |window, _| {
            assert_eq!(
                said(window)[..2],
                ["Nodes: 3, All ready", "Pods: —, Reading"]
            );
        });
        // No pods at all is a nought with nothing said of it.
        let pods = Arrived::Pods(Ok((0, None)));
        cx.update(|cx| {
            opened
                .1
                .update(cx, |overview, cx| overview.arrived(0, pods, cx))
        });
        see(cx, &opened, |window, _| {
            assert_eq!(said(window)[1], "Pods: 0");
        });
    }

    #[gpui_kit::test]
    fn an_answer_to_an_earlier_read_changes_nothing(cx: &mut TestAppContext) {
        answering(cx, a_cluster);
        let opened = open(cx);
        read(cx, &opened);
        // The read before this one answers at last.
        let late = Arrived::Nodes(Ok(("99".into(), None)));
        cx.update(|cx| {
            opened
                .1
                .update(cx, |overview, cx| overview.arrived(0, late, cx))
        });
        see(cx, &opened, |window, _| {
            assert_eq!(said(window)[..12], READ);
        });
    }

    #[gpui_kit::test]
    fn what_could_not_be_read_is_said_once_with_its_reason_and_reading_again_clears_it(
        cx: &mut TestAppContext,
    ) {
        let down = "error trying to connect: tcp connect error: No connection could be made                     because the target machine actively refused it. (os error 10061)";
        let forbidden = "services is forbidden: User \"dev\" cannot list resource \"services\"                          in API group \"\" at the cluster scope";
        let mended = Arc::new(AtomicBool::new(false));
        let now = mended.clone();
        let asked = answering(cx, move |capability, input| {
            if now.load(Ordering::SeqCst) {
                return a_cluster(capability, input);
            }
            match capability {
                // The counts come back, with one kind refused.
                "k8s.countResources" => a_cluster(capability, input).map(|mut answer| {
                    answer["counts"][4] =
                        json!({ "kind": "Service", "group": "", "count": null, "error": forbidden });
                    answer
                }),
                // A cluster not reached still answers, saying so.
                "k8s.clusterInfo" => Ok(json!({
                    "context": input["context"], "reachable": false, "version": null, "error": down,
                })),
                _ => Err(down.to_string()),
            }
        });
        let opened = open(cx);
        read(cx, &opened);
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "unread-0").as_deref(),
                Some(
                    "The server's version, the control plane's facts, the nodes, the pods, \
                     what the pods ask of the nodes and what the nodes use could not be read."
                )
            );
            assert_eq!(label(window, "unread-0-reason").as_deref(), Some(down));
            assert_eq!(
                label(window, "unread-1").as_deref(),
                Some("The count of Services could not be read.")
            );
            assert_eq!(label(window, "unread-1-reason").as_deref(), Some(forbidden));
            assert!(window.try_find("unread-2").is_none());
            assert_eq!(label(window, "overview-of").as_deref(), Some("kind-demo"));
            assert_eq!(
                said(window),
                [
                    "Nodes: —, Not read",
                    "Pods: —, Not read",
                    "CPU in use: —, Not read",
                    "Memory in use: —, Not read",
                    "Requests promised: —, Not read",
                    "Version",
                    "Not read",
                    "Metrics",
                    "Not read",
                    "Pods, 38",
                    "Deployments, 16",
                    "StatefulSets, 2",
                    "DaemonSets, 3",
                    // Refused is not none.
                    "Services, Not counted",
                ]
            );
            // What was not read is said above the parts.
            let notice = window.find("unread-0").bounds();
            assert!(notice.bottom() <= window.find("stat-nodes").bounds().top());
        });

        // The cluster comes back, and the reader asks again.
        mended.store(true, Ordering::SeqCst);
        let before = asked.lock().unwrap().len();
        see(cx, &opened, |window, cx| window.click("refresh", cx));
        until(cx, &opened, |window| {
            said(window).first().map(String::as_str) == Some("Nodes: 3, All ready")
                && said(window).iter().all(|part| !part.contains("Reading"))
        });
        see(cx, &opened, |window, _| {
            assert!(window.try_find("unread-0").is_none());
            assert_eq!(said(window)[..12], READ);
        });
        assert_eq!(asked.lock().unwrap().len(), before + 7);
    }

    #[gpui_kit::test]
    fn a_count_that_could_not_be_had_at_all_leaves_every_row_uncounted(cx: &mut TestAppContext) {
        answering(cx, |capability, input| match capability {
            "k8s.countResources" => Err("the count timed out".to_string()),
            _ => a_cluster(capability, input),
        });
        let opened = open(cx);
        read(cx, &opened);
        see(cx, &opened, |window, _| {
            assert_eq!(
                label(window, "unread-0").as_deref(),
                Some("The counts could not be read.")
            );
            assert_eq!(
                rows(window),
                [
                    "Pods, Not counted",
                    "Deployments, Not counted",
                    "StatefulSets, Not counted",
                    "DaemonSets, Not counted",
                    "Services, Not counted",
                ]
            );
        });
    }

    #[gpui_kit::test]
    fn the_facts_leave_out_what_the_cluster_did_not_give_and_say_how_metrics_stand(
        cx: &mut TestAppContext,
    ) {
        let opened = open(cx);
        let plane = |provider: &str, region: &str, metrics| {
            Arrived::Plane(Ok(ControlPlane {
                provider: provider.into(),
                region: region.into(),
                metrics,
            }))
        };
        let mut show = |arrived: Arrived| {
            cx.update(|cx| {
                opened
                    .1
                    .update(cx, |overview, cx| overview.arrived(0, arrived, cx))
            });
            see(cx, &opened, |window, _| facts(window)[2..].to_vec())
        };
        assert_eq!(
            show(plane("eks", "eu-central-1", Metrics::Served(String::new()))),
            [
                "Provider",
                "eks",
                "Region",
                "eu-central-1",
                "Metrics",
                "metrics-server"
            ]
        );
        assert_eq!(
            show(plane("", "", Metrics::NotServed)),
            ["Metrics", "Not served"]
        );
        assert_eq!(
            show(plane("", "", Metrics::Unasked)),
            ["Metrics", "Could not be asked"]
        );
        // The version stands with the facts, and names the cluster's line
        // once it is known.
        let version = Arrived::Version(Ok("v1.36.1".into()));
        cx.update(|cx| {
            opened
                .1
                .update(cx, |overview, cx| overview.arrived(0, version, cx))
        });
        see(cx, &opened, |window, _| {
            assert_eq!(facts(window)[..2], ["Version", "v1.36.1"]);
            assert_eq!(
                label(window, "overview-of").as_deref(),
                Some("kind-demo · v1.36.1")
            );
        });
    }

    #[gpui_kit::test]
    fn pressing_a_count_asks_for_the_list_of_what_it_counts(cx: &mut TestAppContext) {
        answering(cx, a_cluster);
        let opened = open(cx);
        let heard = Rc::new(RefCell::new(Vec::new()));
        let hears = heard.clone();
        cx.update(|cx| {
            cx.subscribe(&opened.1, move |_, open: &Open, _| {
                hears.borrow_mut().push(open.0)
            })
            .detach()
        });
        read(cx, &opened);
        see(cx, &opened, |window, cx| {
            window.click("count-deployments", cx);
            window.click("count-services", cx);
        });
        assert_eq!(*heard.borrow(), ["deployments", "services"]);
        // Every row opens a screen that lists a kind.
        see(cx, &opened, |window, _| {
            for screen in [
                "pods",
                "deployments",
                "statefulsets",
                "daemonsets",
                "services",
            ] {
                assert!(kinds::of(screen).is_some(), "{screen}");
                let id: &'static str = format!("count-{screen}").leak();
                assert!(window.try_find(id).is_some(), "{id}");
            }
        });
    }

    /// The desktop host's registry, whole, over a stand-in API server: what
    /// the overview reads of an answer is what the real capability puts
    /// there.
    #[test]
    fn the_real_capabilities_answer_in_the_shapes_the_overview_reads() {
        fn api(asked: &Seen) -> Value {
            let listed = |items: Value| json!({ "apiVersion": "v1", "kind": "List", "metadata": {}, "items": items });
            let pending = json!({
                "metadata": { "name": "checkout-api", "namespace": "checkout" },
                "status": { "phase": "Pending" },
            });
            match asked.path.as_str() {
                "/version" => json!({
                    "major": "1", "minor": "36", "gitVersion": "v1.36.1", "gitCommit": "c",
                    "gitTreeState": "clean", "buildDate": "2026-12-01T00:00:00Z",
                    "goVersion": "go1.26", "compiler": "gc", "platform": "linux/amd64",
                }),
                "/apis" => json!({ "kind": "APIGroupList", "apiVersion": "v1", "groups": [{
                    "name": "metrics.k8s.io",
                    "versions": [{ "groupVersion": "metrics.k8s.io/v1beta1", "version": "v1beta1" }],
                    "preferredVersion": { "groupVersion": "metrics.k8s.io/v1beta1", "version": "v1beta1" },
                }] }),
                // Two ready nodes, one of them cordoned.
                "/api/v1/nodes" => listed(json!([{
                    "metadata": { "name": "worker", "creationTimestamp": "2026-12-27T08:00:00Z" },
                    "spec": { "providerID": "kind://docker/demo/worker" },
                    "status": { "conditions": [{ "type": "Ready", "status": "True" }] },
                }, {
                    "metadata": { "name": "worker2", "creationTimestamp": "2026-12-27T08:00:00Z" },
                    "spec": { "providerID": "kind://docker/demo/worker2", "unschedulable": true },
                    "status": { "conditions": [{ "type": "Ready", "status": "True" }] },
                }])),
                "/api/v1/pods" if asked.accept.contains("as=Table") => json!({
                    "kind": "Table", "apiVersion": "meta.k8s.io/v1",
                    "columnDefinitions": [
                        { "name": "Name" }, { "name": "Ready" }, { "name": "Status" },
                        { "name": "Restarts" }, { "name": "Age" }, { "name": "IP" }, { "name": "Node" },
                    ],
                    "rows": [
                        { "cells": ["ledger-api", "1/1", "Running", "0", "9d", "10.0.0.4", "worker"] },
                        { "cells": ["checkout-api", "0/1", "Pending", "0", "9d", "<none>", "<none>"] },
                        { "cells": ["cart-api", "0/1", "Running", "0", "9d", "10.0.0.5", "worker"] },
                    ],
                }),
                // The pod that runs and fails its readiness check: nothing
                // waits, so only its Ready column says so. It is read by name.
                "/api/v1/pods" if asked.query.contains("cart-api") => listed(json!([{
                    "metadata": { "name": "cart-api", "namespace": "checkout" },
                    "spec": { "containers": [{ "name": "api" }] },
                    "status": { "phase": "Running", "containerStatuses": [{
                        "name": "api", "ready": false, "restartCount": 0, "image": "i", "imageID": "",
                        "state": { "running": { "startedAt": "2026-12-27T08:00:00Z" } },
                    }] },
                }])),
                "/api/v1/pods" if asked.query.contains("fieldSelector") => listed(json!([pending])),
                // A count: one object, and how many more there are.
                _ => json!({
                    "apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadataList",
                    "metadata": { "remainingItemCount": 4 },
                    "items": [{ "metadata": { "name": "one", "namespace": "checkout" } }],
                }),
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let cache = ClientCache::new_many(vec![]);
        let registry = srelens_registry::build_registry_with_paths_and_settings(
            cache.clone(),
            vec![],
            Some(dir.path().join("settings.json")),
        );
        let backend = Backend::new(registry).unwrap();
        backend.wait(async {
            let (client, _) = fake_api(api);
            cache.preload("kind-demo", client).await;
        });
        let ask = |capability: &'static str, input: Value| {
            backend
                .wait(backend.call::<Value>(capability, input))
                .unwrap_or_else(|error| panic!("{capability}: {error}"))
        };
        let cluster = json!({ "context": "kind-demo" });

        assert_eq!(
            version(&ask("k8s.clusterInfo", cluster.clone())),
            Ok("v1.36.1".to_string())
        );
        assert_eq!(
            control_plane(&ask("k8s.clusterFacts", cluster.clone())),
            ControlPlane {
                provider: "kind".into(),
                region: String::new(),
                metrics: Metrics::Served("v1beta1".into()),
            }
        );
        let listed = backend
            .wait(backend.list(kinds::of("nodes").unwrap(), "kind-demo", &[]))
            .unwrap();
        assert_eq!(
            nodes(&listed),
            (
                "2".to_string(),
                Some(("All ready, 1 cordoned".to_string(), Tone::Warning))
            )
        );
        let overview = ask("k8s.podOverview", cluster);
        let running = overview["unsettled"].as_array().unwrap().iter();
        let running: Vec<_> = running.filter(|pod| pod["phase"] == "Running").collect();
        assert_eq!(running.len(), 1, "{overview}");
        assert_eq!(running[0]["ready"], "0/1");
        assert_eq!(running[0]["waitingReason"], "");
        assert_eq!(
            pods(&overview),
            Ok((3, Some(("2 not ready".to_string(), Tone::Warning))))
        );
        assert_eq!(
            counts(&ask("k8s.countResources", count_input("kind-demo"))),
            Ok(vec![Ok(5); 5])
        );
    }

    /// What the nodes use, of what they can give, as the design's tiles
    /// say it: so many cores or Gi of so many, and the share.
    #[test]
    fn what_is_in_use_is_said_of_what_the_nodes_can_give() {
        let node = |cpu: i64, memory: i64| json!({ "cpuMillicores": cpu, "memoryMiB": memory });
        let read = in_use(&json!({ "metrics": [node(1200, 6000), node(2900, 6083)] }));
        assert_eq!(read, Ok([4100, 12083]));
        // No node measured is not nothing in use.
        assert!(in_use(&json!({ "metrics": [] })).is_err());
        assert!(in_use(&json!({})).is_err());

        let said = |figure: &str, share: u8| (figure.to_string(), Some(share));
        assert_eq!(
            used(4100, Some(72000), 1000., "cores"),
            said("4.1 of 72 cores", 6)
        );
        assert_eq!(
            used(12083, Some(41370), 1024., "Gi"),
            said("11.8 of 40.4 Gi", 29)
        );
        // More in use than a node says it gives is all of it, not more.
        assert_eq!(
            used(900, Some(500), 1000., "cores"),
            said("0.9 of 0.5 cores", 100)
        );
        // What they can give was not read: what is used is still known.
        assert_eq!(
            used(4100, None, 1000., "cores"),
            ("4.1 cores".to_string(), None)
        );
        assert_eq!(
            used(4100, Some(0), 1000., "cores"),
            ("4.1 cores".to_string(), None)
        );
    }

    /// A cluster with no metrics-server has no use to read: that is said
    /// in the tiles, and is not a read that failed.
    #[gpui_kit::test]
    fn a_cluster_that_serves_no_metrics_says_so_in_place_of_what_is_in_use(
        cx: &mut TestAppContext,
    ) {
        answering(cx, |capability, input| match capability {
            "k8s.nodeMetrics" => Err("the server could not find the requested resource".into()),
            "k8s.clusterFacts" => Ok(json!({ "metricsServer": { "state": "absent" } })),
            _ => a_cluster(capability, input),
        });
        let opened = open(cx);
        read(cx, &opened);
        see(cx, &opened, |window, _| {
            assert_eq!(
                said(window)[2..4],
                [
                    "CPU in use: —, No metrics-server",
                    "Memory in use: —, No metrics-server"
                ]
            );
            assert!(window.try_find("unread-0").is_none());
        });
    }

    /// What the pods ask for, of what the nodes can give: the fuller of
    /// CPU and memory, and which it is.
    #[test]
    fn requests_promised_is_the_fuller_of_cpu_and_memory_over_every_node() {
        let node = |cpu: [i64; 2], memory: [i64; 2]| {
            json!({ "allocatableCpuMillicores": cpu[0], "requestedCpuMillicores": cpu[1],
                "allocatableMemoryMiB": memory[0], "requestedMemoryMiB": memory[1] })
        };
        let of = |nodes: Vec<Value>| promised(&json!({ "nodes": nodes }));
        let said = |figure: &str, tight: &str| {
            Ok((figure.to_string(), Some((tight.to_string(), Tone::Neutral))))
        };
        // Over the nodes together, not the mean of each one's share.
        assert_eq!(
            of(vec![
                node([1000, 100], [1000, 900]),
                node([3000, 900], [3000, 300])
            ]),
            said("30%", "Memory is the tight one")
        );
        assert_eq!(
            of(vec![node([1000, 800], [1000, 100])]),
            said("80%", "CPU is the tight one")
        );
        // Neither is tighter, so neither is named.
        assert_eq!(
            of(vec![node([1000, 500], [1000, 500])]),
            Ok(("50%".to_string(), None))
        );
        // More asked for than there is reads as more than all of it.
        assert_eq!(
            of(vec![node([1000, 1500], [1000, 100])]),
            Ok((
                "150%".to_string(),
                Some(("CPU is the tight one".to_string(), Tone::Danger))
            ))
        );
        // No node, or none that says what it holds: not 0%.
        assert!(of(vec![]).is_err());
        assert!(of(vec![node([0, 0], [0, 0])]).is_err());
        assert!(promised(&json!({ "rows": [] })).is_err());
    }

    #[test]
    fn the_version_is_the_servers_and_a_cluster_not_reached_is_a_failure_with_its_reason() {
        let reached =
            json!({ "context": "a", "reachable": true, "version": "v1.36.1", "error": null });
        assert_eq!(version(&reached), Ok("v1.36.1".to_string()));
        let refused = "error trying to connect: tcp connect error: Connection refused";
        let unreached =
            json!({ "context": "a", "reachable": false, "version": null, "error": refused });
        assert_eq!(version(&unreached), Err(refused.to_string()));
        // An answer that says neither is not a version.
        assert_eq!(
            version(&json!({ "context": "a" })),
            Err("k8s.clusterInfo answered without a version".to_string())
        );
    }

    #[test]
    fn the_control_plane_says_metrics_served_not_served_or_not_asked() {
        let said = |state: &str, version: &str| {
            control_plane(&json!({
                "context": "a", "provider": "kind", "region": "",
                "metricsServer": { "state": state, "version": version },
            }))
        };
        assert_eq!(
            said("present", "v1beta1"),
            ControlPlane {
                provider: "kind".into(),
                region: String::new(),
                metrics: Metrics::Served("v1beta1".into()),
            }
        );
        assert_eq!(said("absent", "").metrics, Metrics::NotServed);
        assert_eq!(said("unknown", "").metrics, Metrics::Unasked);
        // A word this build does not know is not an absence.
        assert_eq!(said("degraded", "").metrics, Metrics::Unasked);
        let region = control_plane(&json!({ "provider": "", "region": "eu-central-1" })).region;
        assert_eq!(region, "eu-central-1");
    }

    #[test]
    fn nodes_are_all_ready_or_say_how_many_are_not_and_how_many_are_cordoned() {
        let node = |status: &str, cordoned: bool| json!({ "name": "n", "status": status, "unschedulable": cordoned });
        let stands = |said: &str, tone| Some((said.to_string(), tone));
        let said = |rows: Vec<Value>, cut: bool| {
            let mut listed = Listed::from(rows);
            listed.cut = cut;
            nodes(&listed)
        };
        assert_eq!(said(vec![], false), ("0".to_string(), None));
        assert_eq!(
            said(vec![node("Ready", false), node("Ready", false)], false),
            ("2".to_string(), stands("All ready", Tone::Success))
        );
        assert_eq!(
            said(
                vec![
                    node("Ready", false),
                    node("NotReady", false),
                    node("", false)
                ],
                false
            ),
            ("3".to_string(), stands("2 not ready", Tone::Danger))
        );
        // A cordoned node is ready, and worth a word.
        assert_eq!(
            said(vec![node("Ready", true), node("Ready", false)], false),
            (
                "2".to_string(),
                stands("All ready, 1 cordoned", Tone::Warning)
            )
        );
        assert_eq!(
            said(vec![node("Ready", true), node("NotReady", true)], false),
            (
                "2".to_string(),
                stands("1 not ready, 2 cordoned", Tone::Danger)
            )
        );
        // A list cut short has not seen every node: there are more than
        // these, and it cannot say that all are ready.
        assert_eq!(
            said(vec![node("Ready", false), node("Ready", false)], true),
            ("2+".to_string(), None)
        );
        assert_eq!(
            said(vec![node("Ready", true), node("NotReady", false)], true),
            (
                "2+".to_string(),
                stands("At least 1 not ready, 1 cordoned", Tone::Danger)
            )
        );
        assert_eq!(
            said(vec![node("Ready", true), node("Ready", false)], true),
            (
                "2+".to_string(),
                stands("At least 1 cordoned", Tone::Warning)
            )
        );
    }

    #[test]
    fn pods_are_counted_whole_and_flagged_as_the_pods_list_flags_them() {
        let pod = |phase: &str, status: &str, waiting: &str| json!({ "name": "p", "namespace": "n", "phase": phase, "status": status, "waitingReason": waiting });
        let overview = |total: i64, unsettled: Vec<serde_json::Value>, truncated: bool| json!({ "total": total, "byNode": [], "unsettled": unsettled, "truncated": truncated, "readyRestarts": [] });
        let stands = |said: &str, tone| Some((said.to_string(), tone));

        // No pods at all: a nought, and nothing to say of it.
        assert_eq!(pods(&overview(0, vec![], false)), Ok((0, None)));
        // A finished pod is not simply running, and nothing is wrong with it.
        let done = pod("Succeeded", "Completed", "");
        assert_eq!(
            pods(&overview(31, vec![done.clone()], false)),
            Ok((31, stands("All ready", Tone::Success)))
        );
        let waiting = pod("Pending", "Pending", "");
        let crashing = pod("Running", "CrashLoopBackOff", "CrashLoopBackOff");
        assert_eq!(
            pods(&overview(38, vec![done.clone(), waiting.clone()], false)),
            Ok((38, stands("1 not ready", Tone::Warning)))
        );
        // Running, and short of ready with nothing waiting: a readiness
        // check that fails. It is not ready, whatever its status word.
        let unready = json!({ "name": "p", "namespace": "n", "phase": "Running",
            "status": "Running", "waitingReason": "", "ready": "0/1" });
        assert_eq!(
            pods(&overview(38, vec![unready, done.clone()], false)),
            Ok((38, stands("1 not ready", Tone::Warning)))
        );
        let whole = json!({ "name": "p", "namespace": "n", "phase": "Running",
            "status": "Running", "waitingReason": "", "ready": "2/2" });
        assert_eq!(
            pods(&overview(38, vec![whole], false)),
            Ok((38, stands("All ready", Tone::Success)))
        );
        // The count takes the worse tone of those it counts.
        assert_eq!(
            pods(&overview(
                38,
                vec![waiting.clone(), crashing.clone(), done.clone()],
                false
            )),
            Ok((38, stands("2 not ready", Tone::Danger)))
        );
        // A list cut short has not seen every pod: it found at least these,
        // and cannot say that all are ready.
        assert_eq!(
            pods(&overview(900, vec![crashing], true)),
            Ok((900, stands("At least 1 not ready", Tone::Danger)))
        );
        assert_eq!(pods(&overview(900, vec![done], true)), Ok((900, None)));
        // An answer without its total counted nothing: not a nought.
        assert_eq!(
            pods(&json!({ "unsettled": [] })),
            Err("k8s.podOverview answered without its total".to_string())
        );
    }

    #[test]
    fn each_kind_has_its_count_or_its_own_reason_and_never_a_nought_for_a_refusal() {
        let forbidden = "services is forbidden: User \"dev\" cannot list resource \"services\"";
        let answer = json!({ "counts": [
            { "kind": "Pod", "group": "", "count": 38 },
            { "kind": "Deployment", "group": "apps", "count": 0 },
            { "kind": "StatefulSet", "group": "apps", "count": 2 },
            { "kind": "DaemonSet", "group": "apps", "count": null },
            { "kind": "Service", "group": "", "count": null, "error": forbidden },
        ] });
        assert_eq!(
            counts(&answer),
            Ok(vec![
                Ok(38),
                // The cluster's own nought.
                Ok(0),
                Ok(2),
                Err("k8s.countResources gave no count and no reason".to_string()),
                Err(forbidden.to_string()),
            ])
        );
        // An answer that is not one count for each kind asked is no answer.
        let short = json!({ "counts": [{ "kind": "Pod", "group": "", "count": 38 }] });
        let wrong = Err("k8s.countResources answered without its counts".to_string());
        assert_eq!(counts(&short), wrong);
        assert_eq!(counts(&json!({})), wrong);
    }
}
