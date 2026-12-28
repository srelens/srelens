import { invokeCapability, type Invoker } from "../transport/transport";

/** `IncidentStatus` in `crates/kube/src/changed.rs`. */
export type IncidentStatus =
  | "crashLoop" | "oomKilled" | "configError" | "imageError" | "pending" | "probeFailure" | "stalled"
  | "rolling" | "healthy" | "scaledDown" | "unknown";

/** The fields srelens reads of one workload in a `k8s.listChanges` report. */
export interface WorkloadChange {
  /** The workload's own name; an Argo app's is `gitops.appName`. */
  appName: string;
  kind: string;
  namespace: string;
  incidentStatus: IncidentStatus;
  failureDetail: string;
  gitops: {
    appName: string;
    /** The sync behind the workload's current rollout: not always the app's latest. */
    rollout: { revision: string; isChart: boolean; approximate: boolean } | null;
    /** Why no sync could be named, when `rollout` is null. */
    rolloutUnmatched: string | null;
  } | null;
  /** Argo CD manages this workload, but its app could not be read. */
  gitopsUnresolved: string | null;
  /** A cause the cluster itself records, such as a rollout restart. */
  localCause: string | null;
  errorLogSnippet: string[] | null;
  errorLogPod: string | null;
  /** `failing`: nothing changed in the period, but it is failing in it. */
  changeKind: "rollout" | "scaled" | "failing";
  changedAge: string;
  /** What changed when it is not a rollout, e.g. "Scaled 3→4". */
  changeDetail: string | null;
  deployedAge: string;
  imageDiff: string;
  desiredReplicas: number;
  readyReplicas: number;
  configChanges: Array<{ kind: string; name: string; age: string }>;
}

export interface ChangesReport {
  deployments: WorkloadChange[];
  /** The kinds that could not be read, so silence about them is not health. */
  omitted: Array<{ kind: string; reason: string }>;
  argo: { state: "complete" | "partial" | "stale" | "unavailable" | "none"; error?: string | null };
}

/**
 * The workloads that are failing or changed in the last `since` ("1h"), via
 * `k8s.listChanges`. Rejects when the check itself failed.
 *
 * Not something to poll: it tails the failing pods' logs, and waits up to
 * twenty seconds for Argo CD.
 */
export function listChanges(
  context: string,
  { since, namespace = "" }: { since: string; namespace?: string },
  invoke: Invoker = invokeCapability,
): Promise<ChangesReport> {
  return invoke<ChangesReport>("k8s.listChanges", {
    context,
    namespace,
    since,
    includeFailing: true,
    includeScaled: true,
  });
}
