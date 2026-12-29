import type { NodeMetric } from "@srelens/core";
import { rowKey } from "./kinds/types";

/**
 * The last hour of each pod's and node's CPU and memory, kept so a screen can
 * draw where a figure has been and not only where it is (#864, #154).
 *
 * metrics-server answers with one reading and no past. The past here is the
 * readings this window has itself been given, kept as they arrive: it starts
 * when a screen first reads usage for a cluster and fills from there. A graph
 * that has just started is one point, drawn as a flat line, and that is the
 * truth — nothing is invented to fill the time before it.
 *
 * Module-level, like the session and forward stores: it outlives the screen,
 * so leaving the Pods list and coming back does not start the graph again.
 */

/** How much past a list draws, and how much is kept at every reading. */
export const USAGE_WINDOW_MS = 10 * 60 * 1000;

/** How much past is kept in all. Beyond {@link USAGE_WINDOW_MS} it is one reading a minute. */
export const USAGE_KEPT_MS = 60 * 60 * 1000;

/** How often a screen that draws usage asks for a new reading: the Pods list and a pod's detail alike. */
export const USAGE_POLL_MS = 10_000;

/**
 * Readings closer together than this are one reading. Two tabs on the same
 * list poll on their own clocks, and a point per poll per tab would draw the
 * same ten minutes twice as densely for no more information. The one kept has
 * the later figures at the earlier time: moved to the later time, readings
 * that keep coming this close together would replace each other for ever.
 */
const MIN_SPACING_MS = 5_000;

export interface UsageSample {
  /** When the reading was taken, in epoch milliseconds. */
  at: number;
  cpu: number;
  memory: number;
}

/** Cluster, then the pod's or node's own key within it. */
const history = new Map<string, Map<string, UsageSample[]>>();

/**
 * `samples` with everything outside the window dropped: older than `span`, and — after a clock has been put back — stamped later than now. A
 * reading "from the future" would otherwise sit at the end of the line as the
 * current one until the clock caught up with it.
 */
function inWindow(samples: UsageSample[], now: number, span: number): UsageSample[] {
  const from = now - span;
  return samples.filter((s) => s.at >= from && s.at <= now);
}

/**
 * What is worth holding: every reading of the last ten minutes, and the first
 * of each minute before that, back to an hour. About 110 readings at the
 * usual cadence, where an hour of all of them would be 360, for every pod of
 * the cluster.
 */
function thinned(samples: UsageSample[], now: number): UsageSample[] {
  const recent = now - USAGE_WINDOW_MS;
  let minute = -1;
  return inWindow(samples, now, USAGE_KEPT_MS).filter((s) => {
    if (s.at >= recent) return true;
    const its = Math.floor(s.at / 60_000);
    if (its === minute) return false;
    minute = its;
    return true;
  });
}

/**
 * Keep a batch of readings taken together — one poll of one scope.
 *
 * Returns each pod's last ten minutes including the new reading, oldest first,
 * as fresh arrays: a row that is handed one re-renders, which is what a new
 * point is for.
 *
 * A pod absent from the batch is NOT forgotten here: a batch is one namespace
 * of several, and the pods of the others are simply not in it. A pod's past
 * goes when its last reading has aged out, which a deleted pod's does within
 * the hour, swept as later batches arrive.
 *
 * Nor is a pod told apart here from one of the same name created after it: a
 * reading carries a name and no identity. The row knows when its pod was
 * created, and draws only what is newer than that — see `PodUsageCell`.
 *
 * `asked` is when the read was sent, and the time its readings are kept at.
 * Several screens read on their own clocks, so a slow read can come back after
 * a later one: its figures are the older ones, and are left out rather than
 * drawn as the newest.
 */
export function recordUsage(
  context: string,
  readings: ReadonlyArray<{ key: string; cpu: number; memory: number }>,
  now: number = Date.now(),
  asked: number = now,
): Map<string, UsageSample[]> {
  let pods = history.get(context);
  if (!pods) history.set(context, (pods = new Map()));
  const out = new Map<string, UsageSample[]>();
  for (const { key, cpu, memory } of readings) {
    const kept = inWindow(pods.get(key) ?? [], now, USAGE_KEPT_MS);
    const last = kept[kept.length - 1];
    if (last && last.at > asked) {
      out.set(key, inWindow(kept, now, USAGE_WINDOW_MS));
      continue;
    }
    // Nothing kept was asked for later, so the new reading is always the newest
    // and the points stay in order.
    const next: UsageSample[] =
      last && asked - last.at < MIN_SPACING_MS
        ? [...kept.slice(0, -1), { at: last.at, cpu, memory }]
        : [...kept, { at: asked, cpu, memory }];
    pods.set(key, next);
    out.set(key, inWindow(next, now, USAGE_WINDOW_MS));
  }
  // The sweep: whatever has had no reading inside the hour is a pod that is
  // gone, or a scope nobody is looking at any more. Every cluster, not only
  // the one just read — a cluster the reader has left is never read again,
  // and would otherwise keep its last readings for as long as the window stays
  // open.
  for (const [cluster, held] of history) {
    for (const [key, samples] of held) {
      const kept = thinned(samples, now);
      if (kept.length === 0) held.delete(key);
      else held.set(key, kept);
    }
    if (held.size === 0) history.delete(cluster);
  }
  return out;
}

/** A node's key: no namespace, which every pod has, so never a pod's. */
export const nodeUsageKey = (name: string) => rowKey({ name });

/** {@link recordUsage} for one read of a cluster's nodes, by {@link nodeUsageKey}. */
export function recordNodeUsage(context: string, metrics: readonly NodeMetric[], now?: number, asked?: number) {
  return recordUsage(
    context,
    metrics.map((m) => ({ key: nodeUsageKey(m.name), cpu: m.cpuMillicores, memory: m.memoryMiB })),
    now,
    asked,
  );
}

/** The hour held for one pod or node, oldest first; empty when nothing is. */
export function usageHistory(context: string, key: string, now: number = Date.now()): UsageSample[] {
  return inWindow(history.get(context)?.get(key) ?? [], now, USAGE_KEPT_MS);
}

/** How much is held, so a test can see that what should be forgotten is. */
export function __usageHistorySizeForTests(): { clusters: number; pods: number } {
  let pods = 0;
  for (const held of history.values()) pods += held.size;
  return { clusters: history.size, pods };
}

/** Forget everything, so a test starts with no past. */
export function __resetUsageHistoryForTests(): void {
  history.clear();
}
