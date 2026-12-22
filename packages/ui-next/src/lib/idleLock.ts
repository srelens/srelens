import { useSyncExternalStore } from "react";
import { broadcast, flushSettingsWrites, refreshSetting, settingsStorage, subscribe } from "@srelens/core";

/**
 * How long the workspace waits without input before it locks itself (#367).
 * `shell/useIdleLock` is the timer; this is the choice it reads.
 */
export const IDLE_LOCK_KEY = "srelens.next.idleLockMinutes";
/** Broadcast once a new choice is on disk, for the other windows to read. */
export const IDLE_LOCK_CHANGED = "idle-lock-changed";

/** Minutes. 0 is Never. */
export const IDLE_LOCK_CHOICES = [0, 5, 15, 30, 60] as const;
const DEFAULT_MINUTES = 15;

const listeners = new Set<() => void>();
function changed(): void {
  for (const listener of [...listeners]) listener();
}
function listen(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/**
 * Anything but one of the choices reads as the default, not as Never: a
 * damaged settings file must not switch the lock off.
 */
export function getIdleLockMinutes(storage: Pick<Storage, "getItem"> = settingsStorage): number {
  let raw: string | null = null;
  try {
    raw = storage.getItem(IDLE_LOCK_KEY);
  } catch (error) {
    console.error("could not read the idle lock setting", error);
  }
  return IDLE_LOCK_CHOICES.find((minutes) => String(minutes) === raw) ?? DEFAULT_MINUTES;
}

/** The choice, redrawn when it changes here or in another window. */
export function useIdleLockMinutes(): number {
  return useSyncExternalStore(listen, () => getIdleLockMinutes(), () => getIdleLockMinutes());
}

/**
 * Save the choice, then tell the other windows. In that order: each window
 * keeps its own copy of the settings and re-reads this one from disk. Rejects
 * when it could not be written.
 */
export async function setIdleLockMinutes(minutes: number): Promise<void> {
  settingsStorage.setItem(IDLE_LOCK_KEY, String(minutes));
  changed();
  await flushSettingsWrites({ throwOnError: true });
  await broadcast(IDLE_LOCK_CHANGED);
}

/**
 * Pick up a choice made in another window. Returns the release.
 *
 * Reads once more when the listener has landed: this window loaded its
 * settings before that, and a change in between reached nobody.
 */
export function followIdleLock(): () => void {
  const reread = () =>
    refreshSetting(IDLE_LOCK_KEY).then(changed, (error) =>
      console.warn("could not re-read the idle lock setting", error),
    );
  const landed = subscribe(IDLE_LOCK_CHANGED, () => void reread());
  landed.then(reread, (error) => console.warn("could not follow the idle lock setting", error));
  return () => void landed.then((off) => off(), () => {});
}
