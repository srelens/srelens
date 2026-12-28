import { useMemo, useState } from "react";
import {
  describeError,
  listChanges,
  plural,
  selectsNothing,
  type ChangesReport,
  type ClusterContext,
  type HealthKind,
  type IncidentStatus,
  type WorkloadChange,
} from "@srelens/core";
import { useNamespaceOptions } from "@srelens/core/react";
import {
  Alert,
  Button,
  EmptyState,
  Eyebrow,
  FilterBar,
  LoadingState,
  Screen,
  StatusPill,
  Table,
  Tabs,
  filterTableData,
  type Column,
  type TabItem,
} from "@srelens/ui-kit";
import { eachLimited } from "../lib/attention";
import { useCachedResource } from "../lib/cachedResource";
import { getKubeconfigFiles, useActiveContext } from "../lib/clusters";
import { ContextLabel } from "../lib/contextLabel";
import { detailRoute } from "../lib/detailRoute";
import { FailureAlert, FailureState } from "../lib/errorCopy";
import { isContextPaused } from "../lib/pausedContext";
import { describe } from "../lib/routes";
import { openTab, useTabs } from "../lib/tabsStore";
import { useFallbackNamespace, useNamespaces } from "../lib/workspace";
import { CollectionScopeNotice, NamespaceScopePicker } from "./collections/NamespaceScope";
import { logsRoute } from "./Logs";
import { NamespaceErrorAlert, NoClusterScreen, PausedClusterScreen } from "./resourceShell";

const PERIODS: TabItem[] = [
  { id: "1h", label: "1 hour" },
  { id: "6h", label: "6 hours" },
  { id: "24h", label: "24 hours" },
];

const STATUS: Record<IncidentStatus, { label: string; health: HealthKind; failing?: true }> = {
  crashLoop: { label: "CrashLoop", health: "danger", failing: true },
  oomKilled: { label: "OOMKilled", health: "danger", failing: true },
  configError: { label: "ConfigError", health: "danger", failing: true },
  imageError: { label: "ImageError", health: "danger", failing: true },
  pending: { label: "Pending", health: "danger", failing: true },
  stalled: { label: "Stalled", health: "danger", failing: true },
  probeFailure: { label: "ProbeFailure", health: "warning", failing: true },
  rolling: { label: "Rolling", health: "info" },
  healthy: { label: "Healthy", health: "success" },
  scaledDown: { label: "Scaled down", health: "neutral" },
  unknown: { label: "Unknown", health: "neutral" },
};

const NOTHING: ChangesReport = { deployments: [], omitted: [], argo: { state: "none" } };

/**
 * `/incidents` — the workloads that are failing, why, and what changed.
 *
 * Problems lists objects, live. This answers the next question, one row per
 * workload: what its log said, and whether a release, a scale or a config
 * change came before it. It is `k8s.listChanges`, the check behind srectl's
 * Changed view, so it is read on open and on Refresh rather than watched.
 */
export function Incidents({ route }: { route: string }) {
  const context = useActiveContext();
  const { workspace } = useTabs();
  const title = describe(route, context?.name).title;

  if (!context) return <NoClusterScreen title={title} noun="incidents" />;
  if (workspace.pausedClusters?.includes(context.stableId)) {
    return <PausedClusterScreen title={title} noun="incidents" context={context} />;
  }
  return <ClusterIncidents title={title} context={context} />;
}

function ClusterIncidents({ title, context }: { title: string; context: ClusterContext }) {
  const name = context.name;
  const selection = useNamespaces(context.stableId);
  const namespaceOptions = useNamespaceOptions(name, getKubeconfigFiles());
  useFallbackNamespace(context.stableId, namespaceOptions.scope);
  const [since, setSince] = useState("1h");
  const [filter, setFilter] = useState("");

  const emptyScope = selectsNothing(selection);
  const changes = useCachedResource(
    ["incidents", name, since, emptyScope ? "nothing" : `in:${[...selection].sort().join(",")}`].join("\u0000"),
    () => (emptyScope ? Promise.resolve(NOTHING) : checkNamespaces(name, since, selection)),
    () => false,
  );
  const report = changes.data;

  const rows = useMemo(
    () => [...(report?.deployments ?? [])]
      // Stable, so the report's own order holds within each half.
      .sort((a, b) => Number(isFailing(b)) - Number(isFailing(a))),
    [report],
  );
  const failing = rows.filter(isFailing).length;
  const omitted = report?.omitted ?? [];
  const columns = useMemo(() => incidentColumns(name), [name]);
  const shown = useMemo(() => filterTableData(rows, columns, filter, null, false), [rows, columns, filter]);

  return (
    <Screen
      title={title}
      eyebrow={<ContextLabel context={context} />}
      fill
      actions={
        <>
          {report && !emptyScope && (
            <Eyebrow>
              <span>{omitted.length === 0
                ? plural(failing, "failing workload")
                : failing > 0 ? `At least ${plural(failing, "failing workload")}` : "Not fully checked"}</span>
              {changes.updatedAt !== undefined && <span> · checked {new Date(changes.updatedAt).toLocaleTimeString()}</span>}
            </Eyebrow>
          )}
          <Button variant="secondary" size="sm" aria-label="Refresh incidents" onClick={changes.reload}>Refresh</Button>
        </>
      }
    >
      <p className="rule-b shrink-0 px-3 py-2 text-[0.8125rem] text-muted">
        Workloads that are failing or changed recently, why they fail, and what changed before it.
      </p>
      <FilterBar
        value={filter}
        onValueChange={setFilter}
        label="Filter incidents"
        placeholder="Filter by workload, cause, or change"
      >
        <Tabs tabs={PERIODS} active={since} onChange={setSince} label="Period" variant="segmented" />
        <NamespaceScopePicker context={context} options={namespaceOptions} />
      </FilterBar>

      <NamespaceErrorAlert error={namespaceOptions.error} />
      <CollectionScopeNotice context={context} />
      {changes.stale && (
        <FailureAlert title="These incidents are from an earlier check" error={changes.error} onRetry={changes.reload} className="mx-3 mt-3" />
      )}
      {omitted.length > 0 && (
        <Alert tone="warn" title="Not everything could be checked" className="mx-3 mt-3">
          {omitted.map((o) => <div key={`${o.kind} ${o.reason}`}>{o.kind}: {o.reason}</div>)}
        </Alert>
      )}
      {report && report.argo.state !== "complete" && report.argo.state !== "none" && (
        <p className="rule-b px-3 py-2 text-xs text-muted" role="status">
          Argo CD could not be read in full, so a sync may be missing from What changed.
          {report.argo.error && ` ${report.argo.error}`}
        </p>
      )}

      <div className="scroll min-h-0 flex-1">
        {emptyScope ? (
          <EmptyState title="No namespaces in scope" hint="Choose a namespace to check." />
        ) : changes.status === "error" ? (
          <FailureState title="Incidents could not be checked" error={changes.error} onRetry={changes.reload} />
        ) : !report ? (
          <LoadingState label="Checking workloads, their events and logs" />
        ) : rows.length > 0 ? (
          <Table
            columns={columns}
            data={shown}
            getRowKey={(row) => `${row.kind}/${row.namespace}/${row.appName}`}
            onRowClick={(row) => openWorkload(row, name)}
            onRowActivate={(row) => openWorkload(row, name)}
            rowGroup={(row) => isFailing(row)
              ? { key: "failing", label: "Failing" }
              : { key: "changed", label: "Changed, not failing" }}
            emptyText="No matching workloads"
            emptyHint="Change the period, namespace, or text filter."
          />
        ) : omitted.length === 0 ? (
          <EmptyState
            title="No failing workloads"
            hint={`Nothing failed or changed on ${name} in the last ${PERIODS.find((p) => p.id === since)?.label}.`}
          />
        ) : null}
      </div>
    </Screen>
  );
}

/**
 * One check for the whole cluster, or one for each namespace in scope: a reader
 * who may list those namespaces may still be refused the cluster.
 */
async function checkNamespaces(context: string, since: string, selection: readonly string[]): Promise<ChangesReport> {
  if (selection.length <= 1) return listChanges(context, { since, namespace: selection[0] ?? "" });
  const checks: PromiseSettledResult<ChangesReport>[] = [];
  // A few at a time: each check is a dozen lists and the failing pods' logs.
  await eachLimited([...selection.entries()], 3, async ([i, namespace]) => {
    // A cluster disconnected meanwhile is not read again. Thrown, so a partial
    // answer is never cached as a whole one.
    if (isContextPaused(context)) throw new Error(`${context} was disconnected`);
    [checks[i]] = await Promise.allSettled([listChanges(context, { since, namespace })]);
  });
  const reports = checks.flatMap((check) => check.status === "fulfilled" ? [check.value] : []);
  if (reports.length === 0) throw (checks[0] as PromiseRejectedResult).reason;
  return {
    deployments: reports.flatMap((report) => report.deployments),
    omitted: checks.flatMap((check, i) => check.status === "fulfilled"
      ? check.value.omitted.map((o) => ({ ...o, kind: `${o.kind} in ${selection[i]}` }))
      : [{ kind: selection[i], reason: describeError(check.reason).detail }]),
    // They all ask the same Argo CD, so any that fell short speaks for it.
    argo: (reports.find((r) => r.argo.state !== "complete" && r.argo.state !== "none") ?? reports[0]).argo,
  };
}

function isFailing(row: WorkloadChange): boolean {
  return STATUS[row.incidentStatus]?.failing === true;
}

function openWorkload(row: WorkloadChange, context: string) {
  openTab(detailRoute(row.kind, row.namespace, row.appName, { cluster: context }), { clusterName: context });
}

function changeLine(row: WorkloadChange): string {
  if (row.changeKind === "failing") return `No rollout or scale, last rollout ${row.deployedAge} ago`;
  // `scaled` with no detail is the report's word for "something happened to it in
  // the period", which for a CronJob is a run.
  return `${row.changeKind === "scaled" ? row.changeDetail || "Last event" : "Rollout"} ${row.changedAge} ago`;
}

/** The sync that rolled this workload out, or why none can be named. */
function argoCause({ gitops, gitopsUnresolved }: WorkloadChange): string | null {
  if (!gitops) return gitopsUnresolved;
  const { appName, rollout, rolloutUnmatched } = gitops;
  if (!rollout) return rolloutUnmatched && `Argo CD ${appName}: ${rolloutUnmatched}`;
  const revision = rollout.isChart ? rollout.revision : rollout.revision.slice(0, 7);
  return `Argo CD ${appName} ${rollout.approximate ? "probably " : ""}synced ${revision}`;
}

function changeCauses(row: WorkloadChange): string {
  return [
    row.imageDiff,
    row.localCause,
    argoCause(row),
    ...row.configChanges.map((c) => `${c.kind} ${c.name} changed ${c.age} ago`),
  ].filter(Boolean).join(" · ");
}

function incidentColumns(context: string): Column<WorkloadChange>[] {
  return [
    {
      key: "status",
      header: "Status",
      sortable: false,
      render: (row) => {
        const { label, health } = STATUS[row.incidentStatus] ?? STATUS.unknown;
        return <StatusPill status={label} kind={health} tinted />;
      },
      getValue: (row) => (STATUS[row.incidentStatus] ?? STATUS.unknown).label,
    },
    {
      key: "name",
      header: "Workload",
      sortable: false,
      render: (row) => (
        <span className="block min-w-36">
          <span className="block truncate font-medium" title={row.appName}>{row.appName}</span>
          <span className="block truncate text-xs text-muted">{row.kind}</span>
        </span>
      ),
      getValue: (row) => `${row.kind} ${row.appName}`,
    },
    {
      key: "namespace",
      header: "Namespace",
      sortable: false,
      render: (row) => <span className="path">{row.namespace}</span>,
      getValue: (row) => row.namespace,
    },
    {
      key: "ready",
      header: "Ready",
      sortable: false,
      filterable: false,
      // A CronJob's and a Job's figures count runs, not replicas.
      render: (row) => (
        <span className="path">
          {row.kind === "CronJob" || row.kind === "Job" ? "—" : `${row.readyReplicas}/${row.desiredReplicas}`}
        </span>
      ),
    },
    {
      key: "why",
      header: "What is wrong",
      sortable: false,
      render: (row) => {
        if (!isFailing(row)) return <span className="text-faint">—</span>;
        const log = row.errorLogSnippet ?? [];
        return (
          <span className="block max-w-[22rem]">
            <span className="block truncate" title={row.failureDetail}>{row.failureDetail || "—"}</span>
            {log.length > 0 && (
              <span className="path block truncate text-xs text-muted" title={log.join("\n")}>{log[log.length - 1]}</span>
            )}
          </span>
        );
      },
      getValue: (row) => isFailing(row) ? [row.failureDetail, ...(row.errorLogSnippet ?? [])].join(" ") : "",
    },
    {
      key: "change",
      header: "What changed",
      sortable: false,
      render: (row) => {
        const causes = changeCauses(row);
        return (
          <span className="block max-w-[20rem]">
            <span className="block truncate">{changeLine(row)}</span>
            {causes && <span className="block truncate text-xs text-muted" title={causes}>{causes}</span>}
          </span>
        );
      },
      getValue: (row) => `${changeLine(row)} ${changeCauses(row)}`,
    },
    {
      key: "actions",
      header: "",
      sortable: false,
      filterable: false,
      sticky: "end",
      render: (row) => (
        // Neither button may also set off the row's own open gesture.
        <span
          className="flex justify-end gap-1"
          onClick={(event) => event.stopPropagation()}
          onDoubleClick={(event) => event.stopPropagation()}
          onKeyDown={(event) => event.stopPropagation()}
        >
          {row.errorLogPod && (
            <Button
              variant="secondary"
              size="xs"
              aria-label={`Follow logs for Pod ${row.namespace}/${row.errorLogPod}`}
              onClick={() => openTab(logsRoute("Pod", row.namespace, row.errorLogPod!), { clusterName: context })}
            >
              Logs
            </Button>
          )}
          <Button
            variant="secondary"
            size="xs"
            aria-label={`Open ${row.kind} ${row.namespace}/${row.appName}`}
            onClick={() => openWorkload(row, context)}
          >
            Open
          </Button>
        </span>
      ),
    },
  ];
}
