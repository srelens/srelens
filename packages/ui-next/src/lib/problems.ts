import { eventVerdict, nodeStatus, podStatus, type HealthKind, type NodeSummary } from "@srelens/core";
import { eventRouteGroup } from "./eventRoute";
import type { PodRow } from "./kinds/columns";
import { involvedObject, type EventRow } from "./kinds/events";

/** One hour: the same window Home uses for a warning that is still current. */
export const RECENT_WARNING_MS = 60 * 60 * 1000;

/**
 * Kubernetes defines no universal "high restart" threshold. Ten is a
 * deliberately conservative UI threshold: it ignores ordinary startup churn
 * while still surfacing a two-digit cumulative count that deserves triage.
 * Only a currently Running pod can qualify by this count; a completed pod
 * never becomes a current problem because of its history.
 */
export const HIGH_RESTART_COUNT = 10;

export type ProblemSource = "pod" | "node" | "event";
/** `past` is a recent warning about something that is healthy, finished or gone
 *  now: worth seeing, and not a current problem. */
export type ProblemSeverity = "critical" | "warning" | "unknown" | "past";

/** One actionable row on the cluster Problems screen. */
export interface ProblemRow {
  /** Stable within a cluster snapshot. */
  key: string;
  source: ProblemSource;
  severity: ProblemSeverity;
  health: HealthKind;
  kind: string;
  /** Set only for a custom involved object. */
  group?: string;
  /** Empty for a cluster-scoped object such as a Node. */
  namespace: string;
  name: string;
  /** Core's status word, or the warning event's reason. */
  reason: string;
  /** Supporting text that does not replace the reason. */
  detail?: string;
  created?: string | null;
  age?: string;
  /** Sum of repeated warning-event counts; absent where nothing warned. */
  count?: number;
  /** The recent warnings about a pod or node that has a row of its own. */
  warning?: string;
}

const SEVERITY: Record<ProblemSeverity, number> = {
  critical: 0,
  warning: 1,
  unknown: 2,
  past: 3,
};

function severity(health: HealthKind): ProblemSeverity {
  if (health === "danger") return "critical";
  if (health === "warning") return "warning";
  return "unknown";
}

function key(row: Pick<ProblemRow, "source" | "group" | "kind" | "namespace" | "name">): string {
  return [row.source, row.group ?? "", row.kind, row.namespace, row.name].join("\u0000");
}

const PRESSURE_TAINTS: Readonly<Record<string, string>> = {
  "node.kubernetes.io/memory-pressure": "MemoryPressure",
  "node.kubernetes.io/disk-pressure": "DiskPressure",
  "node.kubernetes.io/pid-pressure": "PIDPressure",
  "node.kubernetes.io/network-unavailable": "NetworkUnavailable",
};

function pressureWords(node: NodeSummary): string[] {
  return [...new Set(
    (node.taintDetails ?? [])
      .map((taint) => PRESSURE_TAINTS[taint.key])
      .filter((word): word is string => word !== undefined),
  )];
}

interface ProblemInput {
  pods: readonly PodRow[];
  nodes: readonly NodeSummary[];
  events: readonly EventRow[];
  now?: number;
  /**
   * Whether a pod or node missing from the lists above is known to be fine or
   * gone, rather than not read. Without that, a warning about it stays current.
   */
  podsKnown?: boolean;
  nodesKnown?: boolean;
}

interface EventGroup {
  latest: EventRow;
  latestAt: number;
  reasons: Set<string>;
  count: number;
  kind: string;
  group?: string;
  namespace: string;
  name: string;
}

interface RecentWarning {
  event: EventRow;
  at: number;
  object: ReturnType<typeof involvedObject>;
  group?: string;
}

function recentWarnings(events: readonly EventRow[], now: number): RecentWarning[] {
  const warnings: RecentWarning[] = [];
  for (const event of events) {
    if (!eventVerdict(event.type).bad) continue;
    const at = Date.parse(event.created ?? "");
    if (!Number.isFinite(at) || now - at > RECENT_WARNING_MS) continue;
    const object = involvedObject(event);
    if (!object.kind || !object.name) continue;
    const group = eventRouteGroup(object.kind, event.objectApiVersion);
    warnings.push({ event, at, object, ...(group ? { group } : {}) });
  }
  return warnings;
}

function podIdentity(namespace: string, name: string): string {
  return `${namespace}\u0000${name}`;
}

function readyCounts(text: string): { ready: number; total: number } | null {
  const match = /^(\d+)\/(\d+)$/.exec(text.trim());
  if (!match) return null;
  const ready = Number(match[1]);
  const total = Number(match[2]);
  return Number.isSafeInteger(ready) && Number.isSafeInteger(total) ? { ready, total } : null;
}

const NON_PROBLEM_POD_WORDS = new Set([
  "Completed",
  "ContainerCreating",
  "PodInitializing",
  "SchedulingGated",
  "Succeeded",
  "Terminating",
]);

/** Kubelet waits that cannot resolve through ordinary startup progress. */
const FAILED_WAITING_REASONS = new Set([
  "CreateContainerConfigError",
  "CreateContainerError",
  "ErrImagePull",
  "ImagePullBackOff",
  "InvalidImageName",
]);

/**
 * Derive the screen's rows from the three existing live-list surfaces.
 *
 * Health is never guessed from colour or copied predicates: pods and nodes use
 * the same core verdicts as their lists and detail headers. Warning events are
 * grouped by involved object, so a noisy object remains one row while its API
 * count is preserved — on the object's own row when it has one.
 *
 * An event says what happened, not how things are. A warning about a pod or
 * node that is fine now is therefore listed below every current problem: after
 * a cluster restart, dozens of those stood above the few pods that were broken.
 */
export function deriveProblems({
  pods, nodes, events, now = Date.now(), podsKnown = true, nodesKnown = true,
}: ProblemInput): ProblemRow[] {
  const rows: ProblemRow[] = [];
  const warnings = recentWarnings(events, now);
  const failedScheduling = new Set(
    warnings.flatMap(({ event, object, group }) =>
      group === undefined && object.kind === "Pod" && event.reason === "FailedScheduling"
        ? [podIdentity(event.namespace, object.name)]
        : [],
    ),
  );

  // The pods that are neither running and ready nor finished. A warning about one
  // of these is current even where the pod's own state is ordinary progress.
  const unsettled = new Set<string>();

  for (const pod of pods) {
    const verdict = podStatus(pod);
    const word = String(verdict.status);

    const counts = readyCounts(pod.ready);
    const ordinarilyRunning = pod.phase === "Running" && word === "Running";
    const unready = ordinarilyRunning && counts !== null && counts.total > 0 && counts.ready < counts.total;
    if (pod.phase !== "Succeeded" && word !== "Completed" && (!ordinarilyRunning || unready)) {
      unsettled.add(podIdentity(pod.namespace, pod.name));
    }

    // A finished pod is historical, even if it accumulated many restarts.
    // The other words are kubectl's ordinary progress/termination states, not
    // evidence that the pod is stuck. Pending is admitted only below, when a
    // recent scheduler warning names this exact pod.
    if (pod.phase === "Succeeded" || NON_PROBLEM_POD_WORDS.has(word)) continue;
    const unschedulable = word === "Pending" && failedScheduling.has(podIdentity(pod.namespace, pod.name));
    if (word === "Pending" && !unschedulable) continue;

    const highRestart = ordinarilyRunning && pod.restarts >= HIGH_RESTART_COUNT;
    const waitingReason = pod.waitingReason ?? "";
    const failedWaiting = FAILED_WAITING_REASONS.has(waitingReason);
    const explicitlyBroken = verdict.health === "danger";
    const unreadable = verdict.health === "neutral" && verdict.flagged;
    if (!unschedulable && !unready && !highRestart && !failedWaiting && !explicitlyBroken && !unreadable) continue;

    // A pod that cannot be placed or cannot start its container is down, as a
    // crash-looping one is, and none of these clears by waiting.
    const down = explicitlyBroken || failedWaiting || unschedulable;
    const health: HealthKind = down ? "danger" : unreadable ? "neutral" : "warning";
    const reasons: string[] = [];
    if (explicitlyBroken || unreadable) reasons.push(word);
    if (failedWaiting) reasons.push(waitingReason);
    if (unschedulable) reasons.push("Pending", "FailedScheduling");
    if (unready) reasons.push("NotReady");
    if (highRestart) reasons.push("HighRestartCount");
    const row: ProblemRow = {
      key: "",
      source: "pod",
      severity: severity(health),
      health,
      kind: "Pod",
      namespace: pod.namespace,
      name: pod.name,
      reason: [...new Set(reasons)].join(","),
      detail: `${pod.ready} ready · ${pod.restarts} restarts`,
      created: pod.created,
      age: pod.age,
    };
    row.key = key(row);
    rows.push(row);
  }

  for (const node of nodes) {
    const verdict = nodeStatus(node.status, node.unschedulable);
    const pressure = pressureWords(node);
    if (!verdict.flagged && pressure.length === 0) continue;
    const health: HealthKind = pressure.length > 0 ? "danger" : verdict.health;
    const words = [...new Set([...(verdict.flagged ? [String(verdict.status)] : []), ...pressure])];
    const row: ProblemRow = {
      key: "",
      source: "node",
      severity: severity(health),
      health,
      kind: "Node",
      namespace: "",
      name: node.name,
      reason: words.join(","),
      detail: node.roles ? `${node.roles} · ${node.version}` : node.version,
      created: node.created,
      age: node.age,
    };
    row.key = key(row);
    rows.push(row);
  }

  const grouped = new Map<string, EventGroup>();
  for (const { event, at, object, group } of warnings) {
    // An event about a Node is recorded in some namespace; the Node has none.
    const namespace = group === undefined && object.kind === "Node" ? "" : event.namespace;
    const groupKey = [group ?? "", object.kind, namespace, object.name].join("\u0000");
    const held = grouped.get(groupKey);
    if (!held) {
      grouped.set(groupKey, {
        latest: event,
        latestAt: at,
        reasons: new Set([event.reason]),
        count: Math.max(1, event.count),
        kind: object.kind,
        ...(group ? { group } : {}),
        namespace,
        name: object.name,
      });
      continue;
    }
    held.reasons.add(event.reason);
    held.count += Math.max(1, event.count);
    if (at > held.latestAt) {
      held.latest = event;
      held.latestAt = at;
    }
  }

  const own = new Map(rows.map((row) => [row.key, row]));
  for (const event of grouped.values()) {
    const otherReasons = event.reasons.size - 1;
    const reason = otherReasons > 0
      ? `${event.latest.reason} + ${otherReasons} other ${otherReasons === 1 ? "warning" : "warnings"}`
      : event.latest.reason;
    const source = event.group ? "event" : event.kind === "Pod" ? "pod" : event.kind === "Node" ? "node" : "event";
    const ownRow = own.get(key({ ...event, source }));
    if (ownRow) {
      ownRow.warning = reason;
      ownRow.count = event.count;
      ownRow.detail = [ownRow.detail, event.latest.message].filter(Boolean).join(" · ");
      continue;
    }
    const past =
      (source === "pod" && podsKnown && !unsettled.has(podIdentity(event.namespace, event.name))) ||
      (source === "node" && nodesKnown);
    const row: ProblemRow = {
      key: "",
      source: "event",
      severity: past ? "past" : "warning",
      health: past ? "neutral" : "warning",
      kind: event.kind,
      ...(event.group ? { group: event.group } : {}),
      namespace: event.namespace,
      name: event.name,
      reason,
      detail: event.latest.message,
      created: event.latest.created,
      age: event.latest.age,
      count: event.count,
    };
    row.key = key(row);
    rows.push(row);
  }

  return rows.sort((a, b) =>
    SEVERITY[a.severity] - SEVERITY[b.severity]
      || a.kind.localeCompare(b.kind)
      || a.namespace.localeCompare(b.namespace)
      || a.name.localeCompare(b.name)
      || a.source.localeCompare(b.source),
  );
}
