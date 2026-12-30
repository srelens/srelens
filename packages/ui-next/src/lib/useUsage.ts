import { useEffect, useState } from "react";
import { nodeMetrics, podMetrics, podsForSelector } from "@srelens/core";
import { rowKey } from "./kinds/types";
import { recordNodeUsage, recordUsage, usageHistory, USAGE_POLL_MS, type UsageSample } from "./usageHistory";
import type { WorkloadSelector } from "./workloadSelector";

/** What usage is read for. Any kind but Pod and Node is a workload, whose usage is its pods' together. */
export interface UsageSubject {
  kind: string;
  context: string;
  /** Empty for a node. */
  namespace: string;
  name: string;
  /** Which pods are a workload's. */
  selector?: WorkloadSelector;
  /** A Job that numbers its pods, which puts the number in their names. */
  indexed?: boolean;
}

export interface Usage {
  /** The hour held, oldest first, whatever became of the last read. */
  samples: UsageSample[];
  /** What the last read came to. `none`: it was answered, with no reading for this subject. */
  status: "loading" | "ready" | "none" | "error";
  error?: string;
  /** For a workload: how many pods it has, and how many of them reported. */
  pods?: { total: number; reporting: number };
  retry: () => void;
}

type Outcome = Pick<Usage, "status" | "error" | "pods">;

/**
 * Where a subject's readings are kept. A pod's and a node's are the lists' own.
 * A workload's has three parts, which neither of those has.
 */
function usageKey({ kind, namespace, name }: UsageSubject): string {
  return kind === "Pod" || kind === "Node" ? rowKey({ name, namespace }) : `${namespace}/${kind}/${name}`;
}

/** Read the cluster once, keep what it said, and report how that went. */
async function readUsage(subject: UsageSubject): Promise<Outcome> {
  const { kind, context, namespace, name, selector } = subject;
  const asked = Date.now();
  if (kind === "Node") {
    const { metrics, error } = await nodeMetrics(context);
    if (error) return { status: "error", error };
    recordNodeUsage(context, metrics ?? [], Date.now(), asked);
    return { status: metrics?.some((m) => m.name === name) ? "ready" : "none" };
  }
  const [{ metrics = [], error }, own] = await Promise.all([
    podMetrics(context, namespace),
    kind === "Pod"
      ? { pods: [{ name }], error: undefined }
      : podsForSelector(context, namespace, selector?.matchLabels ?? {}, selector?.matchExpressions ?? []),
  ]);
  const failed = error ?? own.error;
  if (failed) return { status: "error", error: failed };
  const names = new Set((own.pods ?? []).map((p) => p.name));
  const mine = metrics.filter((m) => names.has(m.name));
  const pods = kind === "Pod" ? undefined : { total: names.size, reporting: mine.length };
  if (mine.length === 0) return { status: "none", pods };
  const reading = {
    key: usageKey(subject),
    cpu: mine.reduce((sum, m) => sum + m.cpuMillicores, 0),
    memory: mine.reduce((sum, m) => sum + m.memoryMiB, 0),
  };
  recordUsage(context, [reading], Date.now(), asked);
  return { status: "ready", pods };
}

/** What is being drawn now, by subject, so that a detail's tiles and its Metrics tab read it once between them. */
const shared = new Map<string, { users: number; asked: number; pending: boolean; read?: Promise<Outcome> }>();

/**
 * A subject's last hour of CPU and memory, kept moving while something draws
 * it (#1074, #154). `null` reads nothing.
 *
 * The past is the lists' own (`lib/usageHistory`), so a detail opened from a
 * list starts with what the list has already read rather than with one point.
 * From there it reads for itself, on the list's cadence: a full tab is often
 * open with no list behind it, and a figure fetched once and labelled
 * "current" stops being current ten seconds later.
 */
export function useUsage(subject: UsageSubject | null): Usage {
  // The subject by value, so a caller may build it afresh on every render.
  const id = subject && JSON.stringify([subject.kind, subject.context, subject.namespace, subject.name, subject.selector]);
  const [last, setLast] = useState<{ id: string; outcome: Outcome } | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (!id) return;
    const [kind, context, namespace, name, selector] = JSON.parse(id);
    const own = shared.get(id) ?? { users: 0, asked: 0, pending: false };
    own.users += 1;
    shared.set(id, own);
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // One read out at a time: the next is asked for only once this one has
    // settled. Overlapping reads (a request timeout can be far longer than
    // the cadence) could settle out of order, and a slow old failure would
    // then hide the newer reading that beat it back.
    const settle = (outcome: Outcome) => {
      if (!live) return;
      setLast({ id, outcome });
      timer = setTimeout(poll, USAGE_POLL_MS);
    };
    const poll = (fresh = false) => {
      if (!own.read || (!own.pending && (fresh || Date.now() - own.asked >= USAGE_POLL_MS))) {
        own.asked = Date.now();
        own.pending = true;
        own.read = readUsage({ kind, context, namespace, name, selector: selector ?? undefined })
          .catch((e): Outcome => ({ status: "error", error: String(e) }))
          .finally(() => (own.pending = false));
      }
      void own.read.then(settle);
    };
    poll(attempt > 0);
    return () => {
      live = false;
      clearTimeout(timer);
      own.users -= 1;
      if (own.users === 0) shared.delete(id);
    };
  }, [id, attempt]);

  // Keyed by the subject, so nothing drawn is ever the previous subject's.
  const outcome: Outcome = last && last.id === id ? last.outcome : { status: "loading" };
  return {
    ...outcome,
    samples: subject ? usageHistory(subject.context, usageKey(subject)) : [],
    retry: () => setAttempt((n) => n + 1),
  };
}
