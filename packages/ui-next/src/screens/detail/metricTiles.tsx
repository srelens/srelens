import {
  ageFromTimestamp,
  asRecord,
  parseQuantity,
  podBounds,
  podContainerStatuses,
  podUsage,
  restartTotal,
  str,
  type K8sObject,
  type PodBound,
  type ResourceStatusLine,
} from "@srelens/core";
import { Sparkline, StatusPill, statusTone } from "@srelens/ui-kit";
import { formatCpu, formatMemory, formatNodeCpu, ownHistory, spanWords, usageTone } from "../../lib/kinds/columns";
import type { UsageSample } from "../../lib/usageHistory";
import { useUsage } from "../../lib/useUsage";
import type { DetailSubject } from "./detailData";
import type { DetailFact } from "./facts";
import type { Tile } from "./ResourceFrame";

/** What a figure is measured against: core's for a pod, and a node's own capacity. */
export type Bound = { percent: number; of: PodBound | "allocatable"; bound: number };

/** A node's reading against its allocatable, read off the object; null where it states none. */
function nodeShare(object: K8sObject, latest: UsageSample): { cpu: Bound | null; memory: Bound | null } {
  const allocatable = asRecord(asRecord(object.status).allocatable);
  const share = (used: number, quantity: unknown, scale: number): Bound | null => {
    const bound = (parseQuantity(str(quantity)) ?? 0) * scale;
    return bound > 0 ? { percent: (used / bound) * 100, of: "allocatable", bound } : null;
  };
  return {
    cpu: share(latest.cpu, allocatable.cpu, 1000),
    memory: share(latest.memory, allocatable.memory, 1 / 2 ** 20),
  };
}

/** One reading of a pod or node against what it has. Null for a workload, whose pods each have their own. */
export function usageBounds(kind: string, object: K8sObject, latest: UsageSample): { cpu: Bound | null; memory: Bound | null } {
  if (kind === "Node") return nodeShare(object, latest);
  if (kind === "Pod") return podUsage(podBounds(object), { cpuMillicores: latest.cpu, memoryMiB: latest.memory });
  return { cpu: null, memory: null };
}

/**
 * The CPU and Memory tiles: the latest reading, a graph of the ones before it,
 * and how it stands against what the pod was given, or what the node can
 * allocate.
 *
 * Measured exactly as the lists measure it: a node against its allocatable, and
 * a pod through core's `podUsage` over the pod's own bounds, so the two cannot mean different things by a
 * percentage: against the limit where every container sets one, else against
 * the request, else against nothing, when the caption says what the figure is
 * instead. The tone is the list's too, and colours the caption and the graph.
 */
function usageTiles(kind: string, object: K8sObject, samples: UsageSample[]): Tile[] {
  const created = str(asRecord(object.metadata).creationTimestamp);
  const own = ownHistory({ created: created || undefined, usageHistory: samples });
  const latest = own[own.length - 1];
  if (!latest) return [];
  const usage = usageBounds(kind, object, latest);
  const elapsed = latest.at - own[0].at;
  const tile = (
    key: string,
    label: string,
    value: string,
    of: (sample: UsageSample) => number,
    bound: Bound | null,
    plainly: string,
  ): Tile => ({
    key,
    label,
    value,
    delta: bound ? `${Math.round(bound.percent)}% of ${bound.of}` : plainly,
    tone: usageTone(bound),
    children: (
      <Sparkline
        points={own.map(of)}
        at={own.map((s) => s.at)}
        height={24}
        ceiling={bound?.bound}
        tone={usageTone(bound)}
        // What the graph covers, which is less than an hour until the history
        // has been kept that long.
        ariaLabel={elapsed > 0 ? `${label} over the last ${spanWords(elapsed)}` : label}
      />
    ),
  });
  return [
    tile("cpu", "CPU", (kind === "Node" ? formatNodeCpu : formatCpu)(latest.cpu), (s) => s.cpu, usage.cpu, "current"),
    tile("memory", "Memory", formatMemory(latest.memory), (s) => s.memory, usage.memory, "working set"),
  ];
}

/**
 * The design's strip: Ready, Restarts, CPU, Memory, Age, and only the ones
 * this subject actually has. Drawn by both screens: across the full tab, and
 * at the top of the peek's Overview (#1074).
 *
 * A ConfigMap has no health, no containers and no usage, so it gets one tile
 * rather than four em dashes dressed up as figures.
 *
 * THE READY TILE TAKES NO OPINION OF ITS OWN. Its figure, its caption and its
 * tone are all `resourceStatusLine`'s: core's single verdict on a subject,
 * the very one the peek's header word and the list row's pill are drawn from.
 * The figure is core's whole ready PHRASE ("1/1 ready", "3/3 complete") rather
 * than a ratio cut out of it, because the noun is not "ready" for every kind.
 */
function metricTiles(statusLine: ResourceStatusLine | null, object: K8sObject, usage: Tile[]): Tile[] {
  const tiles: Tile[] = [];
  if (statusLine?.readyText) {
    tiles.push({
      key: "ready",
      label: "Ready",
      value: statusLine.readyText,
      delta: statusLine.status,
      tone: statusTone(statusLine.health),
    });
  } else if (statusLine) {
    // A verdict with no ready figure to hang it on: a Node, a CronJob, a Pod the
    // kubelet has not reported yet.
    tiles.push({
      key: "status",
      label: "Status",
      value: <StatusPill status={statusLine.status} kind={statusLine.health} tinted />,
    });
  }
  const statuses = podContainerStatuses(object.status);
  if (statuses.length > 0) {
    const restarts = restartTotal(statuses);
    tiles.push({
      key: "restarts",
      label: "Restarts",
      // "none" for zero, and nothing at all otherwise: the count is already
      // on the tile, and a caption repeating it in words says nothing. It is
      // NOT toned: how many restarts are too many is the reader's judgement
      // about their own workload, and core has no verdict to lend here.
      value: str(restarts),
      ...(restarts === 0 ? { delta: "none" } : {}),
    });
  }
  tiles.push(...usage);
  const created = str(asRecord(object.metadata).creationTimestamp);
  if (created) tiles.push({ key: "age", label: "Age", value: ageFromTimestamp(created) });
  return tiles;
}

/**
 * A subject's tiles, for either screen. A hook, and called before a screen's
 * early returns, so the usage reading is never conditional on the object
 * having arrived; there are no tiles until it has.
 */
export function useMetricTiles(
  subject: DetailSubject,
  { context, kind, namespace, name }: { context: string; kind: string; namespace: string | null; name: string },
): Tile[] {
  // Only what metrics-server reports on itself: a workload's usage is the sum of
  // its pods', which its Metrics tab draws. Never for a custom kind called Pod or
  // Node, whose usage would be the built-in one's (#919).
  const reported = !subject.custom && (kind === "Node" || (kind === "Pod" && namespace !== null));
  const read = useUsage(reported ? { kind, context, namespace: namespace ?? "", name } : null);
  // A read that fails, or no longer mentions the subject, takes the tiles away
  // until one succeeds, as a failed poll takes a list row's figures away: the
  // last good reading is not "current" once the next one has failed. A cluster
  // with no metrics-server so costs the reader two tiles, not the page.
  const samples = read.status === "ready" || read.status === "loading" ? read.samples : [];
  const { object, statusLine } = subject;
  return object ? metricTiles(statusLine, object, usageTiles(kind, object, samples)) : [];
}

/** The facts a screen still has to say once its tiles have said theirs. */
export function factsBelow(facts: DetailFact[], tiles: Tile[]): DetailFact[] {
  const said = new Set(tiles.map((tile) => tile.key));
  return facts.filter((fact) => !fact.tile || !said.has(fact.tile));
}
