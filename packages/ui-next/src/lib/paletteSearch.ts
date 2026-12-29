import { K8S_KIND, RESOURCE_LABELS, listCrds, listResource, type CrdRef, type ResourceKind } from "@srelens/core";
import type { ResourceNode } from "@srelens/ui-kit";
import type { Command, CommandDeps } from "./agentCommands";
import { detailRoute } from "./detailRoute";
import { crdNodes, navLabel, navNodes, routeForNode } from "./tree";

/**
 * Finding things by name in the `/` palette: the screens the sidebar lists, and
 * the objects on the cluster. Classic's palette had both; `agentCommands.ts`
 * holds what is built without asking the cluster anything.
 */

/** The kinds whose objects are searched by name, as classic's palette did. */
const SEARCH_KINDS: readonly ResourceKind[] = [
  "pods", "deployments", "statefulsets", "daemonsets", "replicasets", "jobs", "cronjobs",
  "services", "ingresses", "configmaps", "secrets", "persistentvolumeclaims", "serviceaccounts", "nodes",
];

/** How many objects one query draws. The rest are counted, never silently dropped. */
export const MAX_OBJECTS = 50;

/** A word that names a kind: its slug, its singular, or kubectl's short name. */
const KIND_WORDS = new Map<string, ResourceKind>([
  ...(Object.entries(K8S_KIND) as [ResourceKind, string][])
    .filter(([, k8sKind]) => k8sKind !== "")
    .flatMap(([slug, k8sKind]): [string, ResourceKind][] => [[slug, slug], [k8sKind.toLowerCase(), slug]]),
  ["po", "pods"], ["deploy", "deployments"], ["sts", "statefulsets"], ["ds", "daemonsets"],
  ["rs", "replicasets"], ["cj", "cronjobs"], ["svc", "services"], ["ing", "ingresses"],
  ["cm", "configmaps"], ["pvc", "persistentvolumeclaims"], ["pv", "persistentvolumes"],
  ["sa", "serviceaccounts"], ["no", "nodes"], ["ns", "namespaces"], ["hpa", "horizontalpodautoscalers"],
  ["pdb", "poddisruptionbudgets"], ["netpol", "networkpolicies"], ["sc", "storageclasses"],
]);

export interface FoundObject {
  kind: ResourceKind;
  namespace: string;
  name: string;
}

export interface ClusterIndex {
  objects: FoundObject[];
  crds: CrdRef[];
  /** What could not be listed, as the sidebar names it, and the error it gave. */
  failed: { label: string; error: string }[];
}

type SearchDeps = Pick<CommandDeps, "context" | "openTab">;

/** Names that start with the query, then the rest, each alphabetically. */
function byName<T>(q: string, nameOf: (item: T) => string) {
  const rank = (item: T) => (nameOf(item).toLowerCase().startsWith(q) ? 0 : 1);
  return (a: T, b: T) => rank(a) - rank(b) || nameOf(a).localeCompare(nameOf(b));
}

const leaves = (nodes: readonly ResourceNode[]): ResourceNode[] =>
  nodes.flatMap((n) => (n.children ? leaves(n.children) : [n]));

/**
 * Every screen the sidebar offers, plus the three it does not list, matched by
 * label. With no cluster in focus, only the ones that need none.
 */
export function screenCommands(
  { context, openTab, crds, agent }: SearchDeps & { crds: CrdRef[]; agent: boolean },
  query: string,
): Command[] {
  const q = query.trim().toLowerCase();
  if (!q) return [];
  const groupOf = new Map(crds.map((c) => [`crd:${c.name}`, c.group]));
  const named = `kind:${KIND_WORDS.get(q)}`;
  const onCluster = { clusterName: context };
  const screens = [
    ...leaves(navNodes({ crds: crdNodes(crds), agent })).map((n) => ({
      id: n.id, label: String(n.label), route: routeForNode(n.id, crds), hint: groupOf.get(n.id) ?? "", tab: onCluster,
    })),
    { id: "route:/", label: "Home", route: "/", hint: "", tab: undefined },
    { id: "route:/terminals", label: "Shell", route: "/terminals", hint: "", tab: onCluster },
    { id: "route:/settings", label: "Settings", route: "/settings", hint: "", tab: undefined },
  ];
  return screens
    .filter((s) => (context !== "" || s.tab === undefined) && (s.id === named || s.label.toLowerCase().includes(q)))
    .sort((a, b) => Number(b.id === named) - Number(a.id === named) || byName<{ label: string }>(q, (s) => s.label)(a, b))
    .flatMap(({ id, label, route, hint, tab }) =>
      route === null ? [] : [{ id, group: "Open" as const, label, hint, run: () => openTab(route, tab) }]);
}

/** Objects by name. A kind named first (`po web`) narrows it to that kind. */
export function objectCommands(
  { context, openTab }: SearchDeps,
  objects: readonly FoundObject[],
  query: string,
): { commands: Command[]; more: number } {
  const q = query.trim().toLowerCase();
  if (!q) return { commands: [], more: 0 };
  const [first, ...rest] = q.split(/\s+/);
  const kind = rest.length > 0 ? KIND_WORDS.get(first) : undefined;
  const name = kind ? rest.join(" ") : q;
  const found = objects
    .filter((o) => (!kind || o.kind === kind) && o.name.toLowerCase().includes(name))
    .sort(byName(name, (o) => o.name));
  return {
    commands: found.slice(0, MAX_OBJECTS).map((o) => ({
      id: `object:${o.kind}/${o.namespace}/${o.name}`,
      group: "Resources",
      label: o.name,
      hint: [K8S_KIND[o.kind], o.namespace].filter(Boolean).join(" · "),
      run: () => openTab(detailRoute(K8S_KIND[o.kind], o.namespace || null, o.name, { cluster: context }), { clusterName: context }),
    })),
    more: Math.max(0, found.length - MAX_OBJECTS),
  };
}

/**
 * Reads what the palette searches. One kind that cannot be listed costs only
 * itself. Where the whole cluster may not be listed, the namespaces the reader
 * has chosen are asked for one by one instead.
 */
export async function indexCluster(context: string, namespaces: readonly string[]): Promise<ClusterIndex> {
  const list = async (kind: ResourceKind) => {
    const all = await listResource(context, K8S_KIND[kind], "");
    if (!all.error || namespaces.length === 0) return [all];
    return Promise.all(namespaces.map((ns) => listResource(context, K8S_KIND[kind], ns)));
  };
  const [custom, ...kinds] = await Promise.all([listCrds(context), ...SEARCH_KINDS.map(list)]);
  return {
    objects: kinds.flatMap((answers, i) =>
      answers.flatMap((a) => a.items ?? []).map(({ name, namespace }) => ({ kind: SEARCH_KINDS[i], namespace, name }))),
    crds: custom.crds ?? [],
    failed: [
      ...SEARCH_KINDS.flatMap((k, i) => {
        const error = kinds[i].find((a) => a.error)?.error;
        return error ? [{ label: navLabel(RESOURCE_LABELS[k]), error }] : [];
      }),
      ...(custom.error ? [{ label: "Custom resources", error: custom.error }] : []),
    ],
  };
}
