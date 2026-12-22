import { useCallback, useId, useState, useSyncExternalStore } from "react";
import { useTabScope } from "./tabScope";
import { getState, subscribe } from "./tabsStore";

/**
 * `useState` whose value belongs to the tab instead of to the mounted screen
 * (#367).
 *
 * The lock screen replaces the tabs rather than covering them (see
 * `shell/LockGate`), so a screen's own state goes when the workspace locks.
 * What is kept here is there when the tab is drawn again, and is forgotten
 * when the tab closes or moves to another route.
 *
 * In memory only, and apart from `tabsStore` on purpose: that store is written
 * to settings.json, and a draft of a Secret holds its values.
 */
interface Kept {
  /** `null` outside any tab, where there is no tab to outlive the screen. */
  tab: string | null;
  route: string;
  value: unknown;
}

const kept = new Map<string, Kept>();
const listeners = new Set<() => void>();
let following = false;

function listen(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** Open in any workspace, or put away with a cluster that is not in focus. */
function isOpen(tab: string, route: string): boolean {
  return getState().workspaces.some((w) =>
    [w.tabs, ...Object.values(w.shelved ?? {}).map((strip) => strip.tabs)].some((tabs) =>
      tabs.some((t) => t.id === tab && t.route === route),
    ),
  );
}

function forgetClosed(): void {
  for (const [key, { tab, route }] of kept) if (tab !== null && !isOpen(tab, route)) kept.delete(key);
}

function keep(key: string, entry: Kept): void {
  // A write can land after its tab closed: an apply that was still running.
  if (entry.tab !== null && !isOpen(entry.tab, entry.route)) return;
  if (!following) {
    following = true;
    subscribe(forgetClosed);
  }
  kept.set(key, entry);
}

export function useTabState<T>(
  route: string,
  name: string,
  initial: () => T,
): [T, (next: T | ((now: T) => T)) => void] {
  const tab = useTabScope();
  const own = useId();
  const key = JSON.stringify([tab ?? own, route, name]);
  const [first] = useState(() => {
    if (!kept.has(key)) {
      const value = initial();
      keep(key, { tab, route, value });
      return value;
    }
    return kept.get(key)!.value as T;
  });
  const read = useCallback(() => (kept.has(key) ? (kept.get(key)!.value as T) : first), [key, first]);
  const value = useSyncExternalStore(listen, read, read);
  const set = useCallback(
    (next: T | ((now: T) => T)) => {
      keep(key, { tab, route, value: typeof next === "function" ? (next as (now: T) => T)(read()) : next });
      for (const listener of [...listeners]) listener();
    },
    [key, tab, route, read],
  );
  return [value, set];
}
