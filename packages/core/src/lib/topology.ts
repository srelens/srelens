import { invokeCapability, type Invoker } from "../transport/transport";

/**
 * The Topology screen's graph — mirrors `crates/kube/src/topology.rs`.
 *
 * The joins live in Rust because the list capabilities do not carry the fields
 * they need: no Service summary has `spec.selector`, no Ingress summary names
 * its backend Services. Doing it here would mean one `getObject` per object on
 * every render. See that module for the reasoning, and for why the graph has
 * four lanes rather than the mock's seven.
 */

/** Which column a node stands in, left to right. */
export type TopologyLane = "gateway" | "route" | "service" | "workload" | "replicaset" | "external";

/**
 * How well a node is serving, from ready-over-desired and nothing else.
 *
 * `unknown` is not a failure to read: an Ingress and a Service have no
 * replicas of their own, and a workload scaled to zero has none to judge.
 */
export type TopologyHealth = "ok" | "degraded" | "failing" | "unknown";

/**
 * `routes` is traffic reaching something, `owns` is a controller having made
 * it, `calls` is one thing depending on another.
 */
export type TopologyEdgeKind = "routes" | "owns" | "calls";

/**
 * HOW an edge is known.
 *
 * `topology` is the API server saying so outright — an ownerReference, a
 * selector, an Ingress rule. `declared` is a host named in configuration: the
 * workload was BUILT to reach it, which is not the same as it ever having done
 * so. `allowed` is a NetworkPolicy permitting it, and `observed` is telemetry
 * having measured it — neither has a producer yet.
 *
 * The screen must draw these differently. A diagram that renders a measured
 * call and a string found in an environment variable identically is worse than
 * one with fewer edges, because a reader trusts both equally.
 */
export type TopologyProvenance = "topology" | "declared" | "allowed" | "observed";

export interface TopologyNode {
  /** `Kind/namespace/name`, and what every edge refers to. */
  id: string;
  kind: string;
  /**
   * What to draw. A ReplicaSet shows its revision (`rev 119`) rather than the
   * generated hash nobody reads; {@link id} keeps the real name.
   */
  name: string;
  namespace: string;
  lane: TopologyLane;
  /** The line under the name: `9/12`, `:80`, `3/3 ready`. */
  detail: string;
  /** Present only for kinds that have replicas to count. */
  ready: number | null;
  desired: number | null;
  health: TopologyHealth;
}

/**
 * What a measurement counted.
 *
 * Carried beside the number because the two sources do not measure the same
 * thing: a metrics backend reports a rate, a socket table reports how many
 * connections are open. Five idle pooled connections and five requests a
 * second are not comparable, so a screen drawing volume must scale them apart.
 */
export type TopologyEdgeUnit = "rps" | "connections";

export interface TopologyEdge {
  from: string;
  to: string;
  kind: TopologyEdgeKind;
  provenance: TopologyProvenance;
  /** What to write along the edge — a measured rate, and empty for an edge
   *  nobody measured. Only `observed` can fill it. */
  detail: string;
  /** The number behind {@link detail}, so the screen can draw volume rather
   *  than only write it. Null on every edge nobody measured. */
  weight: number | null;
  /** What {@link weight} counts. Null exactly when `weight` is. */
  unit: TopologyEdgeUnit | null;
  /** The health of the node this edge points at, so a path can be coloured
   *  without walking back to the node table. */
  health: TopologyHealth;
}

/** What the connection probe managed, when it ran. */
export interface TopologyProbe {
  /** Pods whose socket table was read. */
  read: number;
  /** Pods that could not be read, and why — a refused exec, an image with
   *  no `cat`, a timeout. Reported so a graph missing edges is never taken
   *  for one where those pods talk to nothing. */
  unreadable: { pod: string; reason: string }[];
  /** Namespaces whose pods could not be listed at all; nothing in them was
   *  probed. */
  unlisted: { namespace: string; reason: string }[];
  /** Eligible pods left unread because the cap was reached. */
  skipped: number;
}

export interface TopologyGraph {
  nodes: TopologyNode[];
  edges: TopologyEdge[];
  /** Present only when the reader asked for the connection probe. */
  probe?: TopologyProbe | null;
  /** Gateway API kinds that could not be listed in a namespace, and why: their
   *  gateways and routes are missing, which is not the same as none (#1089). */
  unread?: { namespace: string; kind: string; reason: string }[];
}

/**
 * The route/service/workload/revision/dependency graph of one or more
 * namespaces, via `k8s.topologyGraph`.
 *
 * Several namespaces, because a dependency rarely respects the boundary: a
 * `checkout` calling `payments-api.payments.svc` is only half a picture with
 * `payments` left out. Still a list rather than "all" — every namespace on a
 * real cluster is thousands of nodes, which is not a picture of anything — and
 * an empty list draws nothing rather than everything.
 */
export async function topologyGraph(
  context: string,
  namespaces: string[],
  /** Where measured traffic might be read from, best first; the capability
   *  takes the first that answers with any series. Empty means the graph is
   *  built from the API alone — telemetry only ever adds observed edges. */
  prometheus: PrometheusSource[] = [],
  /** Read each pod's own socket table over `pods/exec`. Off unless the
   *  reader asks: one exec per pod, and an audit-log entry on each. */
  connections = false,
  invoke: Invoker = invokeCapability,
): Promise<{ graph?: TopologyGraph; error?: string }> {
  try {
    // Two capabilities, not a flag: the probe is an exec in every pod, and
    // it has to be a thing an MCP client is asked to consent to — which the
    // consent layer decides per capability, not per field.
    const out = await invoke<TopologyGraph>(
      connections ? "k8s.topologyProbe" : "k8s.topologyGraph",
      { context, namespaces, prometheus },
    );
    return { graph: { nodes: out.nodes, edges: out.edges, probe: out.probe ?? null, unread: out.unread ?? [] } };
  } catch (e) {
    return { error: String(e) };
  }
}

/** Where a Prometheus-compatible query API lives. */
export interface PrometheusSource {
  namespace: string;
  service: string;
  port: number;
}

/** One moment of a series, in Unix milliseconds. */
export interface PrometheusPoint {
  at: number;
  value: number;
}

export interface PrometheusSeries {
  labels: Record<string, string>;
  points: PrometheusPoint[];
}

export interface PrometheusCandidate extends PrometheusSource {
  flavour: "prometheus" | "thanos" | "mimir" | "victoria-metrics";
}

/**
 * One PromQL query over a stretch of time, via `k8s.prometheusQueryRange`.
 * `start`, `end` and `step` are whole seconds.
 */
export async function prometheusQueryRange(
  context: string,
  { namespace, service, port }: PrometheusSource,
  ask: { query: string; start: number; end: number; step: number },
  invoke: Invoker = invokeCapability,
): Promise<{ series?: PrometheusSeries[]; error?: string }> {
  try {
    const out = await invoke<{ series: PrometheusSeries[] }>("k8s.prometheusQueryRange", { context, namespace, service, port, ...ask });
    return { series: out.series };
  } catch (e) {
    return { error: String(e) };
  }
}

/**
 * Metrics backends the cluster already runs, via `k8s.prometheusDiscover`.
 *
 * An empty list is the ordinary answer — most clusters run none — and every
 * caller works without one. Nothing here installs anything.
 */
export async function prometheusDiscover(
  context: string,
  invoke: Invoker = invokeCapability,
): Promise<{ candidates?: PrometheusCandidate[]; error?: string }> {
  try {
    const out = await invoke<{ candidates: PrometheusCandidate[] }>("k8s.prometheusDiscover", {
      context,
    });
    return { candidates: out.candidates };
  } catch (e) {
    return { error: String(e) };
  }
}
