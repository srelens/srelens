import { useState } from "react";
import { asRecord, str, type K8sObject, type PrometheusPoint } from "@srelens/core";
import type { NativeTimeseriesData, NativeTimeseriesThreshold } from "@srelens/core/lib/nativeComponents";
import { EmptyState, LoadingState, Tabs } from "@srelens/ui-kit";
import { FailureAlert } from "../../lib/errorCopy";
import { ownHistory, spanWords } from "../../lib/kinds/columns";
import type { UsageSample } from "../../lib/usageHistory";
import { PAST_RANGES, useUsagePast, type Past } from "../../lib/usagePast";
import { useUsage, type Usage, type UsageSubject } from "../../lib/useUsage";
import { selectorOf } from "../../lib/workloadSelector";
import { NativeTimeseries } from "../../native-components/NativeTimeseries";
import { formatValue } from "../../native-components/timeseries";
import { usageBounds, type Bound } from "./metricTiles";

/**
 * Readings further apart than this were not taken one after the other: nothing
 * was reading in between. Kept readings are a minute apart at most.
 */
const GAP_MS = 3 * 60_000;

const LIVE = "live";
const CHOICES = [{ id: LIVE, label: "Live" }, ...PAST_RANGES.map(({ id }) => ({ id, label: id }))];

/** One resource's chart, in the units the chart draws: cores and bytes. */
function chartOf(
  label: string,
  unit: "cores" | "bytes",
  points: PrometheusPoint[],
  bound: { of: Bound["of"]; value: number } | null,
  /** The stretch history was asked for. This session's readings are their own. */
  past?: Past,
): NativeTimeseriesData {
  const gap = Math.max(GAP_MS, past ? past.range.step * 1500 : 0);
  const times: number[] = [];
  const values: (number | null)[] = [];
  for (const point of points) {
    // To the second: finer says nothing here, and every time shown would carry it.
    const at = Math.floor(point.at / 1000) * 1000;
    const before = times[times.length - 1];
    if (before !== undefined && at - before > gap) {
      times.push(Math.floor((before + at) / 2));
      values.push(null);
    }
    times.push(at);
    values.push(point.value);
  }
  const start = times[0];
  // Drawn only when usage is near it. Far above, it would press the line flat
  // against the bottom of a chart whose point is how the figure moves.
  const threshold: NativeTimeseriesThreshold | null =
    bound && Math.max(...points.map((p) => p.value)) >= bound.value / 2
      ? { label: bound.of, value: bound.value, direction: "above", tone: bound.of === "request" ? "info" : "sev" }
      : null;
  return {
    label,
    unit,
    // At least a minute, so that a first reading alone has an axis to sit on.
    range: past ? { start: past.start, end: past.end } : { start, end: Math.max(times[times.length - 1], start + 60_000) },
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

/** The two charts, each against its own bound. A resource with no readings has no chart. */
function Charts({ kind, object, cpu, memory, past }: { kind: string; object: K8sObject; cpu: PrometheusPoint[]; memory: PrometheusPoint[]; past?: Past }) {
  const latest = {
    at: 0,
    cpu: (cpu[cpu.length - 1]?.value ?? 0) * 1000,
    memory: (memory[memory.length - 1]?.value ?? 0) / 2 ** 20,
  };
  const bounds = usageBounds(kind, object, latest);
  const cpuBound = bounds.cpu && { of: bounds.cpu.of, percent: bounds.cpu.percent, value: bounds.cpu.bound / 1000 };
  const memoryBound = bounds.memory && { of: bounds.memory.of, percent: bounds.memory.percent, value: bounds.memory.bound * 2 ** 20 };
  return (
    <>
      {cpu.length > 0 && <UsageChart data={chartOf("CPU", "cores", cpu, cpuBound, past)} bound={cpuBound} />}
      {memory.length > 0 && <UsageChart data={chartOf("Memory", "bytes", memory, memoryBound, past)} bound={memoryBound} />}
    </>
  );
}

const NOTE = "px-3 py-2 text-[0.75rem] text-muted";

/**
 * The Metrics tab of a pod, a node or a workload: CPU and memory over time (#154).
 *
 * From a Prometheus the cluster already runs, over the range picked. Without
 * one, or when it cannot be read, from what this window has read itself:
 * metrics-server has no past, so those charts start when it first read the
 * subject and say so. A stretch with no readings is a gap in the line.
 */
export function MetricsBody({ kind, object, context }: { kind: string; object: K8sObject; context: string }) {
  const metadata = asRecord(object.metadata);
  const workload = kind !== "Pod" && kind !== "Node";
  const subject: UsageSubject = {
    kind,
    context,
    namespace: str(metadata.namespace),
    name: str(metadata.name),
    ...(workload ? { selector: selectorOf(object) } : {}),
    ...(kind === "Job" ? { indexed: asRecord(object.spec).completionMode === "Indexed" } : {}),
  };
  const [choice, setChoice] = useState(PAST_RANGES[0].id);
  const range = PAST_RANGES.find((r) => r.id === choice) ?? null;
  const history = useUsagePast(subject, range);
  // One of the same name before this one is not this one's past.
  const born = Date.parse(str(metadata.creationTimestamp));
  const own = (points: PrometheusPoint[]) => (Number.isNaN(born) ? points : points.filter((p) => p.at >= born));
  const past = range ? history.past : undefined;
  const cpu = own(past?.cpu ?? []);
  const memory = own(past?.memory ?? []);
  const drawn = past && (cpu.length > 0 || memory.length > 0) ? past : undefined;
  // Read only while its charts are the ones shown.
  const usage = useUsage(drawn ? null : subject);

  const header = (
    <>
      {history.found && (
        <div className="px-3 pt-2">
          <Tabs tabs={CHOICES} active={choice} onChange={setChoice} label="Time range" variant="segmented" mode="radio" />
        </div>
      )}
      {history.reading && history.found && <p role="status" className={NOTE}>{`Reading the last ${range!.words}…`}</p>}
      {range && !history.reading && history.error !== undefined && (
        <FailureAlert
          title={history.found ? "Could not read Prometheus" : "Could not look for a Prometheus"}
          error={history.error}
          onRetry={history.retry}
          className="m-3"
        />
      )}
      {past && !drawn && !history.reading && (
        <p className={NOTE}>{`Prometheus has no CPU or memory readings for it in the last ${past.range.words}.`}</p>
      )}
    </>
  );
  if (drawn) {
    const { source } = drawn;
    return (
      <div>
        {header}
        <p className={NOTE}>
          {`The last ${drawn.range.words}, from Prometheus (${source.namespace}/${source.service}).${workload ? " The sum of its pods, which are found by name." : ""}`}
        </p>
        <Charts kind={kind} object={object} cpu={cpu} memory={memory} past={drawn} />
      </div>
    );
  }
  return (
    <div>
      {header}
      <Live kind={kind} object={object} usage={usage} older={history.reading && history.found === undefined ? "looking" : history.found === false ? "none" : undefined} />
    </div>
  );
}

/** What this window has read itself, up to an hour. */
function Live({ kind, object, usage, older }: { kind: string; object: K8sObject; usage: Usage; older?: "looking" | "none" }) {
  const workload = kind !== "Pod" && kind !== "Node";
  const created = str(asRecord(object.metadata).creationTimestamp) || undefined;
  const samples = ownHistory({ created, usageHistory: usage.samples });

  const failure = usage.status === "error" && (
    <FailureAlert title="Could not read usage" error={usage.error} onRetry={usage.retry} className="m-3" />
  );
  const olderNote =
    older === "looking"
      ? "Looking for older readings in Prometheus…"
      : older === "none"
        ? "No Prometheus was found in this cluster, so there is nothing older."
        : undefined;
  if (samples.length === 0) {
    return (
      <>
        {failure}
        {usage.status === "loading" && <LoadingState label="Reading usage" />}
        {!failure && usage.status !== "loading" && (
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
        )}
        {olderNote && <p className={NOTE}>{olderNote}</p>}
      </>
    );
  }

  return (
    <>
      {failure}
      {usage.status === "none" && (
        <p role="status" className="px-3 pt-2 text-[0.8125rem]">
          {`${usage.pods?.total === 0 ? "It has no pods right now." : "No usage reported now."} These are earlier readings.`}
        </p>
      )}
      <p className={NOTE}>
        {coverage(samples, usage)}
        {olderNote && ` ${olderNote}`}
      </p>
      <Charts
        kind={kind}
        object={object}
        cpu={samples.map((s) => ({ at: s.at, value: s.cpu / 1000 }))}
        memory={samples.map((s) => ({ at: s.at, value: s.memory * 2 ** 20 }))}
      />
    </>
  );
}
