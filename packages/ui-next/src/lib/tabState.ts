import {
  useCallback,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type Dispatch,
  type SetStateAction,
} from "react";
import { isWorkspaceSealed } from "../shell/LockGate";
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
  /** Put aside by a lock, for the next mount to take: {@link useLockState}. */
  aside?: true;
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

/**
 * The route a tab is on, whether it is open in any workspace or put away with
 * a cluster that is not in focus. `undefined` once it is closed.
 */
function routeOf(tab: string): string | undefined {
  return getState()
    .workspaces.flatMap((w) => [w.tabs, ...Object.values(w.shelved ?? {}).map((strip) => strip.tabs)])
    .flat()
    .find((t) => t.id === tab)?.route;
}

function isOpen(tab: string, route: string): boolean {
  return routeOf(tab) === route;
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

/**
 * `useState` that a lock does not lose, and that everything else does (#367).
 *
 * For what closing should throw away: a dialog's fields, the value being
 * edited in a pane. {@link useTabState} would hand those back the next time
 * the dialog opened. Here the value is put aside only when the lock screen is
 * what took the component away, and the next mount in the same tab takes it.
 *
 * Leave a confirmation in `useState`: a question answered before the lock is
 * asked again after it.
 */
export function useLockState<T>(name: string, initial: () => T): [T, Dispatch<SetStateAction<T>>] {
  const tab = useTabScope();
  const key = JSON.stringify([tab, name]);
  const [value, setValue] = useState<T>(() =>
    tab !== null && kept.has(key) ? (kept.get(key)!.value as T) : initial(),
  );
  const latest = useRef(value);
  latest.current = value;
  useLayoutEffect(() => {
    kept.delete(key);
    return () => {
      const route = tab === null ? undefined : routeOf(tab);
      if (route !== undefined && isWorkspaceSealed()) keep(key, { tab, route, value: latest.current, aside: true });
    };
  }, [key, tab]);
  return [value, setValue];
}

/**
 * For a pane that loads before it draws the parts that use {@link useLockState}
 * (#367). Until those mount, nothing takes what the lock put aside, so a pane
 * closed or moved to another `subject` first drops it here. Otherwise a
 * discarded edit would come back the next time that subject was opened.
 */
export function useLockStateOwner(subject: string): void {
  const tab = useTabScope();
  useLayoutEffect(
    () => () => {
      if (tab === null || isWorkspaceSealed()) return;
      for (const [key, entry] of kept) if (entry.aside && entry.tab === tab) kept.delete(key);
    },
    [tab, subject],
  );
}
