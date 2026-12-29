import { asRecord, str, type K8sObject } from "@srelens/core";
import type { NativeTimeseriesData, NativeTimeseriesThreshold } from "@srelens/core/lib/nativeComponents";
import { EmptyState, LoadingState } from "@srelens/ui-kit";
import { FailureAlert } from "../../lib/errorCopy";
import { ownHistory, spanWords } from "../../lib/kinds/columns";
import type { UsageSample } from "../../lib/usageHistory";
import { useUsage, type Usage } from "../../lib/useUsage";
import { selectorOf } from "../../lib/workloadSelector";
import { NativeTimeseries } from "../../native-components/NativeTimeseries";
import { formatValue } from "../../native-components/timeseries";
import { usageBounds, type Bound } from "./metricTiles";

/**
 * Readings further apart than this were not taken one after the other: nothing
 * was reading in between. Kept readings are a minute apart at most.
 */
const GAP_MS = 3 * 60_000;

/** One resource's chart, in the units the chart draws: cores and bytes. */
function chartOf(
  label: string,
  unit: "cores" | "bytes",
  samples: UsageSample[],
  valueOf: (sample: UsageSample) => number,
  bound: { of: Bound["of"]; value: number } | null,
): NativeTimeseriesData {
  const times: number[] = [];
  const values: (number | null)[] = [];
  for (const sample of samples) {
    // To the second: finer says nothing here, and every time shown would carry it.
    const at = Math.floor(sample.at / 1000) * 1000;
    const before = times[times.length - 1];
    if (before !== undefined && at - before > GAP_MS) {
      times.push(Math.floor((before + at) / 2));
      values.push(null);
    }
    times.push(at);
    values.push(valueOf(sample));
  }
  const start = times[0];
  // Drawn only when usage is near it. Far above, it would press the line flat
  // against the bottom of a chart whose point is how the figure moves.
  const threshold: NativeTimeseriesThreshold | null =
    bound && Math.max(...samples.map(valueOf)) >= bound.value / 2
      ? { label: bound.of, value: bound.value, direction: "above", tone: bound.of === "request" ? "info" : "sev" }
      : null;
  return {
    label,
    unit,
    // At least a minute, so that a first reading alone has an axis to sit on.
    range: { start, end: Math.max(times[times.length - 1], start + 60_000) },
    times,
    series: [{ name: label, values }],
    thresholds: threshold ? [threshold] : [],
  };
}

function UsageChart({ data, bound }: { data: NativeTimeseriesData; bound: { of: Bound["of"]; value: number; percent: number } | null }) {
  return (
    <div className="border-t border-rule text-[0.8125rem]">
      <NativeTimeseries data={data} />
      {bound && data.thresholds?.length === 0 && (
        <p className="px-3 pb-2 text-[0.75rem] text-muted">
          {`${Math.round(bound.percent)}% of the ${bound.of === "allocatable" ? "allocatable amount" : bound.of}, ${formatValue(bound.value, data.unit)}, which is above the top of this chart.`}
        </p>
      )}
    </div>
  );
}

/** What the charts cover and, for a workload that reports usage now, whose usage they add up. */
function coverage(samples: UsageSample[], { status, pods }: Usage): string {
  const elapsed = samples[samples.length - 1].at - samples[0].at;
  const over = elapsed > 0 ? `The last ${spanWords(elapsed)}, read` : "One reading so far, taken";
  const sum = !pods || status === "none"
    ? ""
    : pods.reporting === pods.total
      ? ` The sum of its ${pods.total} ${pods.total === 1 ? "pod" : "pods"}.`
      : ` The sum of ${pods.reporting} of its ${pods.total} pods; the others report no usage.`;
  return `${over} while srelens was open. It keeps up to an hour.${sum}`;
}

/**
 * The Metrics tab of a pod, a node or a workload: CPU and memory over the time
 * srelens has been reading them, up to an hour (#154).
 *
 * metrics-server has no past, so the charts start when this window first read
 * the subject and say so, and a stretch with no readings is a gap in the line.
 */
export function MetricsBody({ kind, object, context }: { kind: string; object: K8sObject; context: string }) {
  const metadata = asRecord(object.metadata);
  const workload = kind !== "Pod" && kind !== "Node";
  const usage = useUsage({
    kind,
    context,
    namespace: str(metadata.namespace),
    name: str(metadata.name),
    ...(workload ? { selector: selectorOf(object) } : {}),
  });
  const samples = ownHistory({ created: str(metadata.creationTimestamp) || undefined, usageHistory: usage.samples });
  const latest = samples[samples.length - 1];

  const failure = usage.status === "error" && (
    <FailureAlert title="Could not read usage" error={usage.error} onRetry={usage.retry} className="m-3" />
  );
  if (!latest) {
    if (failure) return failure;
    if (usage.status === "loading") return <LoadingState label="Reading usage" />;
    return (
      <EmptyState
        title="No usage reported"
        hint={
          usage.pods?.total === 0
            ? "It has no pods right now."
            : workload
              ? "metrics-server has no reading for any of its pods. A new pod takes about a minute to get one."
              : `metrics-server has no reading for this ${kind.toLowerCase()}. A new one takes about a minute to appear.`
        }
      />
    );
  }

  const { cpu, memory } = usageBounds(kind, object, latest);
  const cpuBound = cpu && { of: cpu.of, percent: cpu.percent, value: cpu.bound / 1000 };
  const memoryBound = memory && { of: memory.of, percent: memory.percent, value: memory.bound * 2 ** 20 };
  return (
    <div>
      {failure}
      {usage.status === "none" && (
        <p role="status" className="px-3 pt-2 text-[0.8125rem]">
          {`${usage.pods?.total === 0 ? "It has no pods right now." : "No usage reported now."} These are earlier readings.`}
        </p>
      )}
      <p className="px-3 py-2 text-[0.75rem] text-muted">{coverage(samples, usage)}</p>
      <UsageChart data={chartOf("CPU", "cores", samples, (s) => s.cpu / 1000, cpuBound)} bound={cpuBound} />
      <UsageChart data={chartOf("Memory", "bytes", samples, (s) => s.memory * 2 ** 20, memoryBound)} bound={memoryBound} />
    </div>
  );
}
