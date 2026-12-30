import { useEffect, useRef, useState } from "react";
import { prometheusDiscover, prometheusQueryRange, type PrometheusPoint, type PrometheusSource } from "@srelens/core";
import type { UsageSubject } from "./useUsage";

export interface PastRange {
  id: string;
  /** As it reads after "the last". */
  words: string;
  seconds: number;
  /** Seconds between points: a few hundred of them, whatever the range. */
  step: number;
}

export const PAST_RANGES: PastRange[] = [
  { id: "1h", words: "hour", seconds: 3600, step: 30 },
  { id: "6h", words: "6 hours", seconds: 6 * 3600, step: 120 },
  { id: "24h", words: "24 hours", seconds: 24 * 3600, step: 300 },
  { id: "7d", words: "7 days", seconds: 7 * 24 * 3600, step: 1800 },
];

export interface Past {
  source: PrometheusSource;
  range: PastRange;
  /** The stretch asked for, in Unix milliseconds, whatever part of it has readings. */
  start: number;
  end: number;
  /** In cores. */
  cpu: PrometheusPoint[];
  /** In bytes. */
  memory: PrometheusPoint[];
}

/** What Kubernetes makes generated names from: no vowels, and no 0, 1 or 3. */
const HASH = "bcdfghjklmnpqrstvwxz2456789";
/** The API server cuts a name to this before it adds five characters of its own. */
const GENERATED_FROM = 58;

/**
 * The names a workload's pods have, the ones already gone included: those are
 * in no list any more, and Prometheus keeps no owner beside a pod's usage.
 */
function podNames({ kind, name, indexed }: UsageSubject): string {
  const cut = (text: string) => text.slice(0, GENERATED_FROM).replaceAll(".", "[.]");
  switch (kind) {
    case "StatefulSet":
      return `${name.replaceAll(".", "[.]")}-[0-9]+`;
    case "Deployment":
      // ponytail: a name long enough to be cut into the hash is matched on what
      // is left of it, which takes in another Deployment sharing those 58
      // characters. kube_pod_owner would settle it, where kube-state-metrics runs.
      return name.length + 12 > GENERATED_FROM ? `${cut(name)}[-${HASH}]+` : `${cut(name)}-[${HASH}]{6,10}-[${HASH}]{5}`;
    case "Job":
      if (!indexed) return `${cut(`${name}-`)}[${HASH}]{5}`;
      if (name.length + 12 <= GENERATED_FROM) return `${cut(name)}-[0-9]+-[${HASH}]{5}`;
      // The name is cut to leave room for the number, so by how many digits that has.
      return `(${Array.from({ length: 10 }, (_, i) => `${cut(name.slice(0, GENERATED_FROM - 3 - i))}-[0-9]{${i + 1}}`).join("|")})-[${HASH}]{5}`;
    default:
      return `${cut(`${name}-`)}[${HASH}]{5}`;
  }
}

/** The PromQL for a subject's CPU, in cores, and memory, in bytes. */
export function usageQueries(subject: UsageSubject, { step }: PastRange): { cpu: string; memory: string } {
  const { kind, namespace, name } = subject;
  // Never shorter than the step, or a long range would show one moment in
  // every step; never shorter than five minutes, or a slow scrape has no rate.
  const rate = (selector: string) => `rate(${selector}[${Math.max(300, step)}s])`;
  if (kind === "Node") {
    // Which of these a cluster has depends on how its Prometheus was set up:
    // the kubelet's own figures under one of two labels (kube-prometheus-stack
    // drops these), its resource endpoint, or node-exporter, which knows the
    // node only by a second metric.
    const root = (metric: string, by: string) => `${metric}{id="/",${by}="${name}"}`;
    const named = `* on (instance) group_left () max by (instance) (node_uname_info{nodename="${name}"})`;
    return {
      cpu: [
        `max(${rate(root("container_cpu_usage_seconds_total", "node"))})`,
        `max(${rate(root("container_cpu_usage_seconds_total", "kubernetes_io_hostname"))})`,
        `max(${rate(`node_cpu_usage_seconds_total{node="${name}"}`)})`,
        `max(sum by (instance) (max by (instance, cpu, mode) (${rate('node_cpu_seconds_total{mode!~"idle|iowait|steal"}')})) ${named})`,
      ].join(" or "),
      memory: [
        `max(${root("container_memory_working_set_bytes", "node")})`,
        `max(${root("container_memory_working_set_bytes", "kubernetes_io_hostname")})`,
        `max(node_memory_working_set_bytes{node="${name}"})`,
        `max((node_memory_MemTotal_bytes - node_memory_MemAvailable_bytes) ${named})`,
      ].join(" or "),
    };
  }
  const pods = kind === "Pod" ? `pod="${name}"` : `pod=~"${podNames(subject)}"`;
  // container!="" leaves out the pod's own total, which the containers add up to.
  const containers = `{namespace="${namespace}",${pods},container!="",container!="POD"}`;
  // One of each container first: two scrapers, or a replica pair, would double it.
  const total = (series: string) => `sum(max by (pod, container) (${series}))`;
  return {
    cpu: total(rate(`container_cpu_usage_seconds_total${containers}`)),
    memory: total(`container_memory_working_set_bytes${containers}`),
  };
}

/**
 * A subject's usage over a range, from the first of `sources` that has any.
 * A Prometheus found may be a shard that watches something else.
 */
export async function readPast(
  subject: UsageSubject,
  range: PastRange,
  sources: PrometheusSource[],
  now = Date.now(),
): Promise<{ past?: Past; error?: string }> {
  const end = Math.floor(now / 1000);
  const over = { start: end - range.seconds, end, step: range.step };
  const queries = usageQueries(subject, range);
  let past: Past | undefined;
  let error: string | undefined;
  for (const source of sources) {
    const [cpu, memory] = await Promise.all(
      [queries.cpu, queries.memory].map((query) => prometheusQueryRange(subject.context, source, { query, ...over })),
    );
    const failed = cpu.error ?? memory.error;
    if (failed) {
      error ??= failed;
      continue;
    }
    past = {
      source,
      range,
      start: over.start * 1000,
      end: end * 1000,
      cpu: cpu.series?.[0]?.points ?? [],
      memory: memory.series?.[0]?.points ?? [],
    };
    if (past.cpu.length > 0 || past.memory.length > 0) return { past };
  }
  return error ? { error } : { past };
}

export interface UsagePast {
  /** Whether the cluster runs a Prometheus. Undefined until that is known. */
  found?: boolean;
  /** The last history read, which is an earlier range's until `reading` ends. */
  past?: Past;
  /** Why the last look for a Prometheus failed (`found` undefined), or the last read of one. */
  error?: string;
  /** The range picked has not been answered yet. */
  reading: boolean;
  retry: () => void;
}

interface Read {
  id: string;
  range: PastRange;
  found?: boolean;
  past?: Past;
  error?: string;
}

/**
 * A subject's usage over `range`, from a Prometheus the cluster already runs
 * (#154), read again as time passes. `null` reads nothing.
 */
export function useUsagePast(subject: UsageSubject, range: PastRange | null): UsagePast {
  const id = JSON.stringify(subject);
  const { context } = subject;
  const [last, setLast] = useState<Read | null>(null);
  const [attempt, setAttempt] = useState(0);
  /** Looked for once per cluster: it lists every Service there is. */
  const known = useRef<{ context: string; sources: PrometheusSource[] } | null>(null);

  useEffect(() => {
    if (!range) return;
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const read = async (): Promise<Omit<Read, "id" | "range">> => {
      if (known.current?.context !== context) {
        const { candidates, error } = await prometheusDiscover(context);
        if (error) return { error };
        known.current = { context, sources: candidates ?? [] };
      }
      const { sources } = known.current!;
      if (sources.length === 0) return { found: false };
      return { found: true, ...(await readPast(JSON.parse(id) as UsageSubject, range, sources)) };
    };
    const poll = async () => {
      const result = await read().catch((e) => ({ error: String(e) }) as Omit<Read, "id" | "range">);
      if (!live) return;
      // A refresh that failed leaves the same range's charts where they are.
      setLast((before) => ({
        ...(result.error && before?.id === id && before.range === range ? { past: before.past } : {}),
        ...result,
        id,
        range,
      }));
      if (result.found) timer = setTimeout(poll, Math.max(60, range.step) * 1000);
    };
    void poll();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [id, context, range, attempt]);

  const own = last?.id === id ? last : undefined;
  return {
    found: own?.found,
    past: own?.past,
    error: own?.error,
    reading: range !== null && own?.range !== range,
    retry: () => {
      // Looked for again too: it may have moved to another Service or port.
      known.current = null;
      setAttempt((n) => n + 1);
    },
  };
}
