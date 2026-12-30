import { useSyncExternalStore } from "react";
import type { ClusterContext } from "@srelens/core";
import type { TableSort } from "@srelens/ui-kit";
import {
  CLOSED_CAP,
  defaultState,
  focusStrip,
  followsFocus,
  makeTab,
  newId,
  reconcile,
  relabel,
  withClusters,
  withOverview,
  type Tab,
  type TabsState,
  type Workspace,
} from "./tabs";
import { isPaletteColor } from "./markSymbols";

/**
 * The tab store: module-level state, one hook, plain functions for actions.
 *
 * Mock-style on purpose — the shell's state lives in ui-next, not in core. What
 * is not the mock's: ids are random rather than counted (see `newId`), the
 * closed list is per workspace rather than global, and nothing here persists
 * or reads persistence. `tabsPersist.ts` subscribes to this store and owns
 * the file; keeping the two apart is what lets this one be tested with no
 * storage at all.
 *
 * Every action returns the workspace it was given when it would change
 * nothing, and `emit` skips an unchanged state, so a no-op never wakes a
 * subscriber — which matters because one of those subscribers writes a file.
 */
/**
 * Built on first read rather than while this module is evaluating.
 *
 * `defaultState` calls `describe`, which lives in `lib/routes` — the same
 * module that holds the table of screens, and screens read their state back
 * out of this store. A call made from the module body runs in the middle of
 * that cycle, when whichever module happened to load first has not yet
 * assigned its imports, and it took half the package down with it. Deferring
 * it by one call is enough: nothing asks for the state until something
 * renders, by which time every module has finished loading.
 */
let _state: TabsState | null = null;
const listeners = new Set<() => void>();

function cur(): TabsState {
  return (_state ??= defaultState([]));
}

function emit(next: TabsState) {
  if (next === cur()) return;
  // The tab the session started on, which no change of tab ever arrived at.
  if (history().at < 0) recordVisit();
  _state = next;
  recordVisit();
  for (const l of listeners) l();
}

/**
 * The tabs that have been on screen, oldest first, and where in that list the
 * reader is: what Back and Forward walk. Recorded here because every way of
 * changing the active tab ends in {@link emit}. Ids only, and for this session
 * only: a tab closed since is not in the strip and is stepped over.
 *
 * One list per strip, which is a workspace on one cluster. With one for the
 * window, a look at another workspace dropped the way forward in this one.
 */
const histories = new Map<string, { visited: string[]; at: number }>();
const VISITED_CAP = 100;

function history() {
  const w = currentWorkspace();
  const strip = JSON.stringify([w?.id, w?.activeCluster]);
  let held = histories.get(strip);
  if (!held) histories.set(strip, (held = { visited: [], at: -1 }));
  return held;
}

function recordVisit() {
  const h = history();
  const id = currentWorkspace()?.activeId;
  // Already there: nothing moved, or Back and Forward moved here themselves.
  if (id === undefined || id === h.visited[h.at]) return;
  h.visited = [...h.visited.slice(0, h.at + 1), id].slice(-VISITED_CAP);
  h.at = h.visited.length - 1;
}

/** The nearest place in the strip's history to go to in one direction, or -1. */
function nextVisit(delta: 1 | -1): number {
  const w = currentWorkspace();
  const { visited, at } = history();
  for (let i = at + delta; i >= 0 && i < visited.length; i += delta) {
    if (visited[i] !== w.activeId && w.tabs.some((t) => t.id === visited[i])) return i;
  }
  return -1;
}

function visit(delta: 1 | -1): void {
  const at = nextVisit(delta);
  if (at < 0) return;
  const h = history();
  // Moved first, so that activating the tab does not count as a new visit.
  h.at = at;
  activateTab(h.visited[at]);
}

export const goBack = (): void => visit(-1);
export const goForward = (): void => visit(1);

const canGoBack = () => nextVisit(-1) >= 0;
const canGoForward = () => nextVisit(1) >= 0;

/** Whether there is anywhere to go, each way. */
export function useTabHistory(): { back: boolean; forward: boolean } {
  return {
    back: useSyncExternalStore(subscribe, canGoBack, canGoBack),
    forward: useSyncExternalStore(subscribe, canGoForward, canGoForward),
  };
}

export function getState(): TabsState {
  return cur();
}

/**
 * Replace the whole state — for boot and for tests.
 *
 * **A `currentId` naming no workspace is repaired here rather than refused.**
 * The store had two answers to "which workspace is current" and they disagreed
 * on exactly that document: the readers fall back — {@link currentWorkspace}
 * and {@link useTabs} both end `?? s.workspaces[0]` — while the writers do
 * not, since {@link patchCurrent} hands the dangling id to `patchWorkspace`,
 * which bails on `at < 0`. So the window drew a full strip and was inert:
 * `openTab`, `newTab`, every close, `activateTab`, `togglePin`, `cycleTab`,
 * `setTabView` and `setActiveCluster` all did nothing, and because no `emit`
 * fired nothing was persisted either. No error appeared anywhere.
 *
 * It is a real document, not a hypothetical: `parseStoredState` drops a
 * malformed workspace on its own and never checks `currentId` against the
 * survivors, and `Window`'s boot has a branch that deliberately skips
 * `reconcile` — the only other thing that repairs this — to keep the saved
 * clusters when the context listing failed. Fixing that branch would have
 * left the next caller of this function to find the same hole, so the repair
 * lives at the invariant instead.
 *
 * An empty document is left alone: there is no workspace to point at, and
 * `Window` guards that case by installing a default. And a sound document is
 * handed through by identity, which is what the rest of this store depends on
 * — `emit` skips an unchanged state so the subscriber that writes the settings
 * file stays asleep.
 */
export function setState(next: TabsState): void {
  const currentId = next.workspaces.some((w) => w.id === next.currentId)
    ? next.currentId
    : (next.workspaces[0]?.id ?? next.currentId);
  emit(currentId === next.currentId ? next : { ...next, currentId });
}

/**
 * Make every workspace consistent with the clusters that actually exist.
 *
 * **Called after a listing that answered, from the contexts store rather than
 * from a screen.** `Window` does this at boot against the restored state, and
 * for a while it was the only caller: `/connections`' `Refresh all` and
 * `/connect`'s `reload` both replaced the context list and left the workspace
 * pointing at whatever it had, so removing or renaming the ACTIVE context and
 * refreshing left `activeCluster` naming a context nobody declares —
 * `useActiveContext()` `undefined`, and every cluster-scoped screen on its
 * no-cluster state while other clusters sat in the table. `reconcile` is what
 * picks the first survivor, and it did not run.
 *
 * It lives behind the contexts store's own write (see `setContexts`) so that
 * every listing goes through it, including a fourth caller nobody has written
 * yet. `reconcile` returns the state untouched when nothing needed changing and
 * `emit` skips an unchanged state, so a refresh that answers with the same
 * clusters wakes nobody — one of the subscribers writes a file.
 */
export function reconcileClusters(contexts: readonly ClusterContext[]): void {
  emit(reconcile(cur(), [...contexts]));
}

export function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function currentWorkspace(): Workspace {
  const state = cur();
  return state.workspaces.find((w) => w.id === state.currentId) ?? state.workspaces[0];
}

/**
 * The cluster the sidebar and status bar are about, per workspace and
 * persisted with it: which cluster you were looking at is worth surviving a
 * restart, the way the open tabs are.
 */
export function activeCluster(): string | null {
  return currentWorkspace().activeCluster ?? null;
}

export function useActiveCluster(): string | null {
  return useSyncExternalStore(subscribe, activeCluster, activeCluster);
}

export function activeRoute(): string {
  const w = currentWorkspace();
  return w.tabs.find((t) => t.id === w.activeId)?.route ?? "/";
}

function patchWorkspace(id: string, patch: (w: Workspace) => Workspace) {
  const state = cur();
  const at = state.workspaces.findIndex((w) => w.id === id);
  if (at < 0) return;
  const next = patch(state.workspaces[at]);
  // Identity is the signal for "nothing changed" — no new array, no emit.
  if (next === state.workspaces[at]) return;
  const workspaces = state.workspaces.slice();
  workspaces[at] = next;
  emit({ ...state, workspaces });
}

function patchCurrent(patch: (w: Workspace) => Workspace) {
  patchWorkspace(cur().currentId, patch);
}

function remember(w: Workspace, dropped: Tab[]): Tab[] {
  // Stamped, so lists kept per cluster can be put back in order: see
  // `Tab.closedAt`.
  const closedAt = Date.now();
  return [...dropped.map((tab) => ({ ...tab, closedAt })), ...w.closed].slice(0, CLOSED_CAP);
}

export function useTabs() {
  const s = useSyncExternalStore(subscribe, getState, getState);
  const workspace = s.workspaces.find((w) => w.id === s.currentId) ?? s.workspaces[0];
  return {
    tabs: workspace.tabs,
    activeId: workspace.activeId,
    workspace,
    workspaces: s.workspaces,
    closed: workspace.closed,
  };
}

const NO_TABS: readonly Tab[] = [];
let closedFor: Workspace | null = null;
let closedAll: readonly Tab[] = NO_TABS;

/**
 * Every recently closed tab in the workspace: the list for the cluster in
 * focus, then those put away with the other clusters' tabs (#908).
 *
 * For a surface that offers closed tabs across clusters — Home's "Pick up
 * where you left off" — and brings one back on its own cluster by focusing
 * that cluster first, which is what moves it into the list `reopenClosed`
 * reads. The same array until the workspace changes, as `useSyncExternalStore`
 * requires.
 */
function closedEverywhere(): readonly Tab[] {
  const w = currentWorkspace();
  if (w !== closedFor) {
    closedFor = w;
    const away = Object.values(w.shelved ?? {}).flatMap((strip) => strip.closed);
    closedAll = away.length > 0 ? [...w.closed, ...away] : w.closed;
  }
  return closedAll;
}

export function useClosedEverywhere(): readonly Tab[] {
  return useSyncExternalStore(subscribe, closedEverywhere, closedEverywhere);
}

/**
 * The tab for a route: the one already open, or a new one.
 *
 * **The dedupe is by route, and a reused tab is relabelled for the cluster the
 * caller named.** Route-only dedupe is what most callers want — one tab per
 * detail route, per list route, per `/overview` — and it stays. What did not
 * hold was returning that tab untouched: `makeTab` fixes the `sub` at creation
 * from `clusterName`, so opening a second cluster onto an `/overview` tab left
 * the strip reading the first cluster while the screen rendered the second.
 *
 * The relabel lives here rather than in `openCluster` because HERE is where the
 * reuse decision is made, and every caller that names a cluster had the same
 * hole: `Nav`, `Status`, `openCluster` and the six screens that open a detail
 * or logs route from a row. Fixing it in one caller would have left the others
 * to find it again. See {@link relabel} for why the new label comes back
 * through the route table rather than from the argument.
 */
export function openTab(route: string, opts: { preview?: boolean; clusterName?: string } = {}): void {
  patchCurrent((w) => {
    // The tab the reader is opening this FROM — see `inheritNamespaces`.
    const source = w.tabs.find((t) => t.id === w.activeId);
    const existing = w.tabs.find((t) => t.route === route);
    if (existing) {
      // Opening for real promotes a preview; re-previewing leaves it be.
      const promoted =
        !opts.preview && existing.preview ? { ...existing, preview: false } : existing;
      const next = inheritNamespaces(relabel(promoted, opts.clusterName), source);
      // Identity is the signal, as everywhere else in this store: nothing to
      // promote, relabel or inherit means no new array and no emit.
      const tabs = next === existing ? w.tabs : w.tabs.map((t) => (t.id === existing.id ? next : t));
      if (tabs === w.tabs && w.activeId === existing.id) return w;
      return { ...w, tabs, activeId: existing.id };
    }
    const next = inheritNamespaces(makeTab(route, opts), source);
    const previewAt = w.tabs.findIndex((t) => t.preview);
    const tabs =
      opts.preview && previewAt >= 0 ? w.tabs.map((t, i) => (i === previewAt ? next : t)) : [...w.tabs, next];
    return { ...w, tabs, activeId: next.id };
  });
}

/**
 * Carry the namespace selection from the tab a reader navigates FROM onto the
 * tab they land on (#839).
 *
 * The selection is per tab, deliberately: narrowing one tab must not narrow
 * another behind the reader's back. But a tab opened from another started
 * with no selection at all, so Pods narrowed to two namespaces and then
 * Deployments from the sidebar was Deployments on "all namespaces" — and for
 * a reader whose credentials are namespace-scoped, that is not a wider list
 * but a refusal ("You don't have permission to list deployments at the
 * cluster scope"), on every kind they visit, until they pick the same
 * namespaces again.
 *
 * So a tab STARTS from where the reader came from, and is its own from then
 * on. This is a copy at the moment of opening; nothing links the two tabs
 * afterwards, and changing either leaves the other as it is.
 *
 * Per cluster, by `stableId`, and only into the gaps:
 * - a cluster the source has an entry for and the target does not is copied,
 *   an explicit empty array — "all namespaces", chosen — included;
 * - a cluster the target already has an entry for keeps it. That is the
 *   reader's own choice on that tab, and opening it again from somewhere else
 *   is not a reason to overrule it;
 * - a cluster the source has no entry for is left unset, so the target goes on
 *   following the default-namespace preference there.
 *
 * The gaps of an EXISTING tab are filled too, not only a new one's. Tabs
 * persist across restarts, so the Deployments tab a reader reaches from the
 * sidebar is as often yesterday's as a fresh one, and one that was never
 * narrowed is in exactly the state a new tab is.
 *
 * The same reference back when there is nothing to carry, which is what
 * `openTab` reads to decide whether anything changed.
 */
function inheritNamespaces(target: Tab, source: Tab | undefined): Tab {
  if (!source || source.id === target.id) return target;
  // A cluster the target has made its own choice for, either way, keeps it.
  const chosen = (clusterId: string) =>
    clusterId in (target.namespaces ?? {}) || clusterId in (target.namespaceCollections ?? {});
  const missing = Object.entries(source.namespaces ?? {}).filter(([clusterId]) => !chosen(clusterId));
  // A collection scope travels the same way (#881): Deployments opened from
  // Pods scoped to "prod" is Deployments in prod.
  const scoped = Object.entries(source.namespaceCollections ?? {}).filter(
    ([clusterId, names]) => names.length > 0 && !chosen(clusterId),
  );
  if (missing.length === 0 && scoped.length === 0) return target;
  const next: Tab = { ...target };
  if (missing.length > 0) {
    const namespaces = { ...target.namespaces };
    // A copy of each list, not the list: the two tabs must not share an array
    // one of them could be handed back to mutate.
    for (const [clusterId, selection] of missing) namespaces[clusterId] = [...selection];
    next.namespaces = namespaces;
  }
  if (scoped.length > 0) {
    const namespaceCollections = { ...target.namespaceCollections };
    for (const [clusterId, names] of scoped) namespaceCollections[clusterId] = [...names];
    next.namespaceCollections = namespaceCollections;
  }
  return next;
}

/**
 * Always a new tab, even for a route already open — that is what "new tab" means.
 *
 * Never pinned: `pinned` belongs to the seed home tab that must always be there,
 * not to the route, and `makeTab("/")` — what Cmd+T asks for — would otherwise
 * hand back a tab that every close path refuses.
 */
export function newTab(route = "/", clusterName?: string): void {
  patchCurrent((w) => {
    const t: Tab = { ...makeTab(route, { clusterName }), pinned: false };
    return { ...w, tabs: [...w.tabs, t], activeId: t.id };
  });
}

export function activateTab(id: string): void {
  const w = currentWorkspace();
  if (w.activeId === id || !w.tabs.some((t) => t.id === id)) return;
  patchCurrent((w) => ({ ...w, activeId: id }));
}

export function closeTab(id: string): void {
  const w = currentWorkspace();
  const at = w.tabs.findIndex((t) => t.id === id);
  const tab = w.tabs[at];
  if (!tab || tab.pinned || w.tabs.length === 1) return;
  patchCurrent((w) => {
    const tabs = w.tabs.filter((t) => t.id !== id);
    // The right neighbour takes over, then the left at the end of the strip.
    const activeId = w.activeId === id ? (tabs[Math.min(at, tabs.length - 1)] ?? tabs[0]).id : w.activeId;
    return { ...w, tabs, activeId, closed: remember(w, [tab]) };
  });
}

export function closeOthers(id: string): void {
  patchCurrent((w) => {
    if (!w.tabs.some((t) => t.id === id)) return w;
    const dropped = w.tabs.filter((t) => t.id !== id && !t.pinned);
    if (!dropped.length && w.activeId === id) return w;
    return { ...w, tabs: w.tabs.filter((t) => t.id === id || t.pinned), activeId: id, closed: remember(w, dropped) };
  });
}

export function closeToRight(id: string): void {
  patchCurrent((w) => {
    const at = w.tabs.findIndex((t) => t.id === id);
    if (at < 0) return w;
    const dropped = w.tabs.slice(at + 1).filter((t) => !t.pinned);
    if (!dropped.length && w.activeId === id) return w;
    return { ...w, tabs: w.tabs.filter((t, i) => i <= at || t.pinned), activeId: id, closed: remember(w, dropped) };
  });
}

export function closeAll(): void {
  patchCurrent((w) => {
    const keep = w.tabs.filter((t) => t.pinned);
    const dropped = w.tabs.filter((t) => !t.pinned);
    const tabs = keep.length ? keep : [makeTab("/")];
    if (!dropped.length && w.activeId === tabs[0].id) return w;
    return { ...w, tabs, activeId: tabs[0].id, closed: remember(w, dropped) };
  });
}

/**
 * Bring a closed tab back as it was — its view and namespace selection with
 * it — under a fresh id. The most recent by default, which is what the
 * shortcut asks for; Home's list names the one the reader picked.
 */
export function reopenClosed(id?: string): void {
  const w = currentWorkspace();
  const tab = id === undefined ? w.closed[0] : w.closed.find((t) => t.id === id);
  if (!tab) return;
  patchCurrent((w) => {
    const revived: Tab = { ...tab, id: newId() };
    delete revived.closedAt;
    return { ...w, tabs: [...w.tabs, revived], activeId: revived.id, closed: w.closed.filter((t) => t !== tab) };
  });
}

export function duplicateTab(id: string): void {
  patchCurrent((w) => {
    const at = w.tabs.findIndex((t) => t.id === id);
    if (at < 0) return w;
    const copy: Tab = { ...w.tabs[at], id: newId(), preview: false, pinned: false };
    const tabs = [...w.tabs.slice(0, at + 1), copy, ...w.tabs.slice(at + 1)];
    return { ...w, tabs, activeId: copy.id };
  });
}

/** Move a document without selecting it; array order is persisted as-is. */
export function moveTab(id: string, toIndex: number): void {
  if (!Number.isFinite(toIndex)) return;
  patchCurrent(w => {
    const from = w.tabs.findIndex(tab => tab.id === id);
    const to = Math.max(0, Math.min(w.tabs.length - 1, Math.trunc(toIndex)));
    if (from < 0 || from === to) return w;
    const tabs = [...w.tabs];
    const [tab] = tabs.splice(from, 1);
    tabs.splice(to, 0, tab);
    return { ...w, tabs };
  });
}

export function togglePin(id: string): void {
  patchCurrent((w) => {
    if (!w.tabs.some((t) => t.id === id)) return w;
    return { ...w, tabs: w.tabs.map((t) => (t.id === id ? { ...t, pinned: !t.pinned } : t)) };
  });
}

export function cycleTab(delta: 1 | -1): void {
  const w = currentWorkspace();
  const i = w.tabs.findIndex((t) => t.id === w.activeId);
  const next = w.tabs[(i + delta + w.tabs.length) % w.tabs.length];
  if (next) activateTab(next.id);
}

export function selectIndex(n: number): void {
  const tab = currentWorkspace().tabs[n];
  if (tab) activateTab(tab.id);
}

export function switchWorkspace(id: string): void {
  const state = cur();
  if (id === state.currentId || !state.workspaces.some((w) => w.id === id)) return;
  emit({ ...state, currentId: id });
}

export function createWorkspace(name: string, clusters: string[]): string {
  const home = makeTab("/");
  const w: Workspace = { id: newId(), name, clusters, tabs: [home], activeId: home.id, closed: [] };
  if (clusters[0]) w.activeCluster = clusters[0];
  emit({ workspaces: [...cur().workspaces, w], currentId: w.id });
  return w.id;
}

/** Trimmed; a blank name keeps the one it has, since a workspace with no name cannot be told apart. */
export function renameWorkspace(id: string, name: string): void {
  const trimmed = name.trim();
  if (!trimmed) return;
  patchWorkspace(id, (w) => (w.name === trimmed ? w : { ...w, name: trimmed }));
}

/** `undefined` clears it. A colour outside the mark palette is refused, as the parser would drop it. */
export function setWorkspaceColor(id: string, color: string | undefined): void {
  if (color !== undefined && !isPaletteColor(color)) return;
  patchWorkspace(id, (w) => {
    if (w.color === color) return w;
    const next: Workspace = { ...w };
    if (color) next.color = color;
    else delete next.color;
    return next;
  });
}

/**
 * Protect a workspace's clusters, or stop (#101). Off deletes the key rather
 * than storing `false`, as clearing a colour does. The state it already has
 * returns the workspace untouched, so nothing is emitted and nothing saved.
 */
export function setWorkspaceProtected(id: string, on: boolean): void {
  patchWorkspace(id, (w) => {
    if ((w.protected === true) === on) return w;
    const next: Workspace = { ...w };
    if (on) next.protected = true;
    else delete next.protected;
    return next;
  });
}

export function removeWorkspace(id: string): void {
  const state = cur();
  if (state.workspaces.length <= 1) return;
  const at = state.workspaces.findIndex((w) => w.id === id);
  if (at < 0) return;
  const workspaces = state.workspaces.filter((w) => w.id !== id);
  const currentId =
    state.currentId === id ? (workspaces[Math.min(at, workspaces.length - 1)] ?? workspaces[0]).id : state.currentId;
  emit({ workspaces, currentId });
}

export function setWorkspaceClusters(id: string, clusters: string[]): void {
  patchWorkspace(id, (w) => {
    const same = w.clusters.length === clusters.length && w.clusters.every((c, i) => c === clusters[i]);
    // The active cluster is an index into this list, so taking a cluster away
    // has to move it — `reconcile` only knows about clusters that vanished
    // from the machine, not ones dropped from a workspace. Its tabs go with
    // it, and the next cluster's come back: see `withClusters`.
    const active = w.activeCluster && clusters.includes(w.activeCluster) ? w.activeCluster : clusters[0];
    if (same && active === w.activeCluster) return w;
    return {
      ...withClusters(w, clusters),
      clusters: [...clusters],
      pausedClusters: (w.pausedClusters ?? []).filter((cluster) => clusters.includes(cluster)),
    };
  });
}

/** A pause belongs to one workspace: another workspace may still use this cluster. */
export function setClusterPaused(workspaceId: string, clusterId: string, paused: boolean): void {
  patchWorkspace(workspaceId, (w) => {
    if (!w.clusters.includes(clusterId)) return w;
    const current = w.pausedClusters ?? [];
    const next = paused ? (current.includes(clusterId) ? current : [...current, clusterId]) : current.filter((id) => id !== clusterId);
    if (next.length === current.length && next.every((id, index) => id === current[index])) return w;
    return { ...w, pausedClusters: next };
  });
}

export function isClusterPaused(clusterId: string, workspaceId = currentWorkspace().id): boolean {
  const workspace = getState().workspaces.find((w) => w.id === workspaceId);
  return (workspace?.pausedClusters ?? []).includes(clusterId);
}

const EMPTY_VIEW: NonNullable<Tab["view"]> = {};

function sortEqual(a: TableSort | null | undefined, b: TableSort | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.key === b.key && a.direction === b.direction;
}

/**
 * A resource list's sort, filter string, mode and active filter column, merged
 * into whatever the tab already has. Guarded like every other action here:
 * one subscriber writes a file, so patching a view with values it already
 * holds must not emit.
 */
export function setTabView(tabId: string, patch: Partial<NonNullable<Tab["view"]>>): void {
  patchCurrent((w) => {
    const at = w.tabs.findIndex((t) => t.id === tabId);
    if (at < 0) return w;
    const current = w.tabs[at].view ?? EMPTY_VIEW;
    const next: NonNullable<Tab["view"]> = { ...current, ...patch };
    if (
      sortEqual(current.sort, next.sort) &&
      current.filter === next.filter &&
      current.filterKey === next.filterKey &&
      current.regex === next.regex &&
      // An empty box and no query at all are the same query: a Logs tab writes
      // its box when it opens, and that must not give it a view.
      (current.query ?? "") === (next.query ?? "")
    ) {
      return w;
    }
    const tabs = w.tabs.map((t, i) => (i === at ? { ...t, view: next } : t));
    return { ...w, tabs };
  });
}

export function useTabView(tabId: string): NonNullable<Tab["view"]> {
  const getView = () => currentWorkspace().tabs.find((t) => t.id === tabId)?.view ?? EMPTY_VIEW;
  return useSyncExternalStore(subscribe, getView, getView);
}

/**
 * A tab's namespace selection for one cluster, or `undefined` when that tab
 * has made no choice for it. The stored array itself, so a caller reading it
 * through `useSyncExternalStore` sees the same reference until it changes.
 */
export function tabNamespaces(tabId: string, clusterId: string): string[] | undefined {
  return currentWorkspace().tabs.find((t) => t.id === tabId)?.namespaces?.[clusterId];
}

/**
 * Sets one tab's namespace selection for one cluster. Every other tab keeps
 * its own. Guarded like `setTabView`: the same selection again does not emit.
 */
export function setTabNamespaces(tabId: string, clusterId: string, namespaces: readonly string[]): void {
  patchCurrent((w) => {
    const at = w.tabs.findIndex((t) => t.id === tabId);
    if (at < 0) return w;
    const tab = w.tabs[at];
    const current = tab.namespaces?.[clusterId];
    const scoped = (tab.namespaceCollections?.[clusterId]?.length ?? 0) > 0;
    if (!scoped && current && sameList(current, namespaces)) return w;
    // Picking namespaces by hand replaces a collection scope (#881): the two
    // are one choice, made one way or the other.
    const next: Tab = { ...tab, namespaces: { ...tab.namespaces, [clusterId]: [...namespaces] } };
    if (scoped) next.namespaceCollections = withoutCluster(tab.namespaceCollections, clusterId);
    if (next.namespaceCollections === undefined) delete next.namespaceCollections;
    return { ...w, tabs: w.tabs.map((t, i) => (i === at ? next : t)) };
  });
}

/**
 * The namespace collections a tab is scoped to on a cluster, by name, or
 * `undefined` when it has none there (#881).
 */
export function tabNamespaceCollections(tabId: string, clusterId: string): string[] | undefined {
  const names = currentWorkspace().tabs.find((t) => t.id === tabId)?.namespaceCollections?.[clusterId];
  return names && names.length > 0 ? names : undefined;
}

/**
 * Scope a tab to namespace collections on one cluster, replacing the
 * namespaces it had picked there — or, with none, drop the scope and go back
 * to all namespaces. Guarded like `setTabNamespaces`.
 */
export function setTabNamespaceCollections(tabId: string, clusterId: string, names: readonly string[]): void {
  patchCurrent((w) => {
    const at = w.tabs.findIndex((t) => t.id === tabId);
    if (at < 0) return w;
    const tab = w.tabs[at];
    const current = tab.namespaceCollections?.[clusterId] ?? [];
    const picked = tab.namespaces !== undefined && clusterId in tab.namespaces;
    if (sameList(current, names) && (names.length === 0 || !picked)) return w;
    // The namespaces picked by hand go: the collections replace them, and
    // with no entry left the cluster follows the default-namespace
    // preference again should every one of those collections be deleted.
    const namespaces = withoutCluster(tab.namespaces, clusterId);
    const next: Tab = { ...tab };
    if (namespaces === undefined) delete next.namespaces;
    else next.namespaces = namespaces;
    if (names.length > 0) next.namespaceCollections = { ...tab.namespaceCollections, [clusterId]: [...names] };
    else next.namespaceCollections = withoutCluster(tab.namespaceCollections, clusterId);
    if (next.namespaceCollections === undefined) delete next.namespaceCollections;
    return { ...w, tabs: w.tabs.map((t, i) => (i === at ? next : t)) };
  });
}

/** Whether two tabs chose the same namespaces, or collections, on a cluster. */
function sameScope(a: Tab, b: Tab, clusterId: string): boolean {
  return (["namespaces", "namespaceCollections"] as const).every((key) => {
    const x = a[key]?.[clusterId];
    const y = b[key]?.[clusterId];
    // Sorted, because the order they were picked in changes nothing on screen.
    return x === y || (x !== undefined && y !== undefined && sameList([...x].sort(), [...y].sort()));
  });
}

/** Whether every open tab already looks at the namespaces this one does. */
export function namespacesShared(tabId: string, clusterId: string): boolean {
  const { tabs } = currentWorkspace();
  const source = tabs.find((t) => t.id === tabId);
  return !source || tabs.every((t) => sameScope(source, t, clusterId));
}

/**
 * Give every open tab this one's namespaces on a cluster, or its collections
 * where it is scoped to those: whichever it has, and neither where it has made
 * no choice. Only because the reader asked: a tab keeps its own selection
 * otherwise, and does again from here on.
 */
export function shareTabNamespaces(tabId: string, clusterId: string): void {
  if (namespacesShared(tabId, clusterId)) return;
  patchCurrent((w) => {
    const source = w.tabs.find((t) => t.id === tabId)!;
    const tabs = w.tabs.map((tab) => {
      if (sameScope(source, tab, clusterId)) return tab;
      const next: Tab = { ...tab };
      for (const key of ["namespaces", "namespaceCollections"] as const) {
        const chosen = source[key]?.[clusterId];
        const record = chosen ? { ...tab[key], [clusterId]: [...chosen] } : withoutCluster(tab[key], clusterId);
        if (record === undefined) delete next[key];
        else next[key] = record;
      }
      return next;
    });
    return { ...w, tabs };
  });
}

/**
 * Move every tab scoped to the namespace collection `from` onto `to`, in
 * every workspace, open, recently closed or put away with another cluster's
 * tabs (#881). A collection renamed in Settings is the same collection, and a
 * tab scoped to it must not read the old name as "deleted" and fall back.
 */
export function renameNamespaceCollection(from: string, to: string): void {
  if (from === to) return;
  const move = (tabs: Tab[]) => {
    if (!tabs.some((t) => Object.values(t.namespaceCollections ?? {}).some((names) => names.includes(from)))) return tabs;
    return tabs.map((t) => {
      if (!t.namespaceCollections) return t;
      const namespaceCollections = Object.fromEntries(
        Object.entries(t.namespaceCollections).map(([clusterId, names]) => [
          clusterId,
          [...new Set(names.map((n) => (n === from ? to : n)))],
        ]),
      );
      return { ...t, namespaceCollections };
    });
  };
  const state = cur();
  let changed = false;
  const workspaces = state.workspaces.map((w) => {
    const tabs = move(w.tabs);
    const closed = move(w.closed);
    let shelved = w.shelved;
    for (const [id, strip] of Object.entries(w.shelved ?? {})) {
      const put = { tabs: move(strip.tabs), closed: move(strip.closed) };
      if (put.tabs !== strip.tabs || put.closed !== strip.closed) shelved = { ...shelved, [id]: { ...strip, ...put } };
    }
    if (tabs === w.tabs && closed === w.closed && shelved === w.shelved) return w;
    changed = true;
    return { ...w, tabs, closed, ...(shelved ? { shelved } : {}) };
  });
  if (changed) emit({ ...state, workspaces });
}

function sameList(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((x, i) => x === b[i]);
}

/** A per-cluster record less one cluster, or `undefined` once it is empty. */
function withoutCluster(record: Record<string, string[]> | undefined, clusterId: string) {
  if (!record || !(clusterId in record)) return record;
  const next = { ...record };
  delete next[clusterId];
  return Object.keys(next).length > 0 ? next : undefined;
}

/** Forget a removed cluster's selection in every tab of every workspace, open or recently closed. */
export function forgetClusterNamespaces(clusterId: string): void {
  const holds = (t: Tab) =>
    (t.namespaces !== undefined && clusterId in t.namespaces) ||
    (t.namespaceCollections !== undefined && clusterId in t.namespaceCollections);
  const strip = (tabs: Tab[]) => {
    if (!tabs.some(holds)) return tabs;
    return tabs.map((t) => {
      if (!holds(t)) return t;
      const next: Tab = { ...t };
      if (t.namespaces && clusterId in t.namespaces) {
        const namespaces = { ...t.namespaces };
        delete namespaces[clusterId];
        next.namespaces = namespaces;
      }
      next.namespaceCollections = withoutCluster(t.namespaceCollections, clusterId);
      if (next.namespaceCollections === undefined) delete next.namespaceCollections;
      return next;
    });
  };
  const state = cur();
  let changed = false;
  const workspaces = state.workspaces.map((w) => {
    const tabs = strip(w.tabs);
    const closed = strip(w.closed);
    // The strips put away are tabs too: a cluster's selection can sit in a
    // tab shelved under another cluster, from when a tab followed the rail.
    let shelved = w.shelved;
    for (const [id, was] of Object.entries(w.shelved ?? {})) {
      const put = { tabs: strip(was.tabs), closed: strip(was.closed) };
      if (put.tabs !== was.tabs || put.closed !== was.closed) shelved = { ...shelved, [id]: { ...was, ...put } };
    }
    if (tabs === w.tabs && closed === w.closed && shelved === w.shelved) return w;
    changed = true;
    return { ...w, tabs, closed, ...(shelved ? { shelved } : {}) };
  });
  if (changed) emit({ ...state, workspaces });
}

/**
 * `null` for "no cluster in focus"; anything the workspace does not have is
 * refused rather than stored, so the field is always an id in `clusters`.
 *
 * **The strip changes with the cluster (#908).** Almost no tab names a
 * cluster of its own: every cluster-scoped screen but a detail tab and the
 * editor reads `useActiveContext()`, so the instant this field moves, a
 * mounted screen is rendering the new cluster.
 * For a long while the answer to that was to relabel every tab for the
 * cluster switched to — one strip that followed the rail — which kept the
 * labels true and meant that Pods, ConfigMaps and Services opened on one
 * cluster were all still open on the next, where nobody had opened them.
 * Each cluster now has its own strip: the outgoing cluster's tabs are put
 * away with their order, their active tab and their recently-closed list,
 * and the incoming cluster's come back as they were left. See `focusStrip`
 * for what stays on screen throughout — the app-wide tabs, and the tabs that
 * name a cluster of their own in the route: the editor, and a detail tab
 * (#834).
 *
 * **A cluster with nothing remembered opens on its overview**, since the
 * reader asked to look at it and its strip would otherwise have nothing of
 * its own.
 *
 * **`clusterName` rather than a lookup here.** Workspaces hold `stableId`s
 * (#265) and tabs carry context *names*; the store that translates between them
 * is `lib/clusters`, which imports THIS module, so reaching back for the name
 * would be a cycle. The caller who knows the cluster passes its name, exactly
 * as {@link openTab} takes it. It labels the tabs that come back, because a
 * context can be renamed while its tabs are away, and the same cluster's own
 * tabs when the focus does not move — a rename with the cluster in focus.
 *
 * The refusal above covers the labels too: a cluster this workspace does not
 * have does not become the label of tabs it did not switch.
 */
export function setActiveCluster(id: string | null, clusterName?: string): void {
  patchCurrent((w) => {
    if (id !== null && !w.clusters.includes(id)) return w;
    if ((w.activeCluster ?? null) !== id) {
      return withOverview(focusStrip(w, id ?? undefined, clusterName), clusterName);
    }
    if (!clusterName) return w;
    const relabelled = w.tabs.map((t) => (followsFocus(t) ? relabel(t, clusterName) : t));
    // Identity, as everywhere else here: a strip that needed no relabelling
    // keeps its array, so an unchanged switch still emits nothing and the
    // subscriber that writes the settings file stays asleep.
    return relabelled.some((t, i) => t !== w.tabs[i]) ? { ...w, tabs: relabelled } : w;
  });
}
