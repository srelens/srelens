import { useEffect, useRef } from "react";
import { broadcast, on } from "@srelens/core";
import { followIdleLock, getIdleLockMinutes } from "../lib/idleLock";
import { useCanLockWorkspace } from "./LockGate";

/** Broadcast when a window sees input: the vault is one per process, so a
 *  window left alone must not lock the one the reader is working in. */
export const WORKSPACE_ACTIVITY = "workspace-activity";

const CHECK_MS = 5_000;
/** At most one broadcast in this long, so another window can be this much early. */
const SHARE_MS = 10_000;
/** §25's three. Pointer movement is left out: a nudged desk is not a reader. */
const INPUT = ["mousedown", "keydown", "wheel"] as const;

/**
 * Lock the workspace when no window has seen input for the chosen time (#367).
 *
 * **Idle means no input, whatever is running.** Port-forwards, shells and helm
 * operations live in module stores and in the backend, and a lock ends none of
 * them, so none of them holds it off either.
 *
 * **The clock is compared, not counted down.** Timers stop while a machine
 * sleeps, so the first key after a two-hour sleep can arrive before any timer
 * does. It is checked against the clock first, and locks instead of starting
 * the wait again.
 */
export function useIdleLock(lock: () => Promise<void>, onRefused: (error: unknown) => void): void {
  // No vault, a vault not set up, and a cover already up: nothing to lock.
  const armed = useCanLockWorkspace();
  const latest = useRef({ lock, onRefused });
  useEffect(() => {
    latest.current = { lock, onRefused };
  });

  useEffect(() => {
    if (!armed) return;
    let last = Date.now();
    let shared = -Infinity;
    let asking = false;
    let refused = false;

    /** Lock if the time is up. Whether it was. */
    function lockIfIdle(): boolean {
      const minutes = getIdleLockMinutes();
      if (minutes === 0 || Date.now() - last < minutes * 60_000) return false;
      if (asking) return true;
      asking = true;
      latest.current
        .lock()
        .catch((error) => {
          // Tried again at the next check, and said once.
          if (!refused) latest.current.onRefused(error);
          refused = true;
        })
        .finally(() => {
          asking = false;
        });
      return true;
    }

    function onInput() {
      if (lockIfIdle()) return;
      last = Date.now();
      if (last - shared < SHARE_MS) return;
      shared = last;
      broadcast(WORKSPACE_ACTIVITY).catch((error) =>
        console.warn("could not tell the other windows about input", error),
      );
    }

    // Capture, on the window: a terminal and an editor keep their keys.
    const options = { capture: true, passive: true };
    for (const type of INPUT) window.addEventListener(type, onInput, options);
    const timer = setInterval(lockIfIdle, CHECK_MS);
    const offActivity = on(WORKSPACE_ACTIVITY, () => {
      last = Date.now();
    });
    const offSetting = followIdleLock();
    return () => {
      for (const type of INPUT) window.removeEventListener(type, onInput, options);
      clearInterval(timer);
      offActivity();
      offSetting();
    };
  }, [armed]);
}
