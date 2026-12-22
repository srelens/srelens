import { useEffect, useRef } from "react";
import { broadcast, isTauri, on } from "@srelens/core";
import { followIdleLock, getIdleLockMinutes } from "../lib/idleLock";
import { useCanLockWorkspace } from "./LockGate";

/** Broadcast when a window sees input: the vault is one per process, so a
 *  window left alone must not lock the one the reader is working in. */
export const WORKSPACE_ACTIVITY = "workspace-activity";

const CHECK_MS = 5_000;
/** At most one broadcast in this long, so another window can be this much early. */
const SHARE_MS = 10_000;
/** §25's three. Pointer movement is left out: a nudged desk is not a reader. */
const INPUT = ["mousedown", "keydown", "wheel"];
/** What an overdue lock keeps from the workspace: every way in, and the rest
 *  of a press whose first half was kept. */
const HELD = [...INPUT, "pointerdown", "pointerup", "mouseup", "click", "dblclick", "contextmenu", "keyup"];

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
 * the wait again. It goes no further either: the cover is up only once the
 * vault has answered, and until then an Enter would still run in a terminal.
 */
export function useIdleLock(lock: () => Promise<void>, onRefused: (error: unknown) => void): void {
  // No vault, a vault not set up, and a cover already up: nothing to lock.
  const armed = useCanLockWorkspace();
  const latest = useRef({ lock, onRefused });
  useEffect(() => {
    latest.current = { lock, onRefused };
  });

  // Not only while armed: a choice made before the vault opens counts too.
  useEffect(() => (isTauri() ? followIdleLock() : undefined), []);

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

    function onInput(event: Event) {
      if (lockIfIdle()) {
        // Not after a refusal: with no cover there is nothing to unlock, and
        // holding input would shut the reader out of the app.
        if (refused) return;
        event.stopImmediatePropagation();
        if (event.type !== "wheel") event.preventDefault();
        return;
      }
      if (!INPUT.includes(event.type)) return;
      last = Date.now();
      if (last - shared < SHARE_MS) return;
      shared = last;
      broadcast(WORKSPACE_ACTIVITY).catch((error) =>
        console.warn("could not tell the other windows about input", error),
      );
    }

    // Capture, on the window: a terminal and an editor keep their keys.
    // A wheel listener stays passive, or it would slow every scroll.
    for (const type of HELD)
      window.addEventListener(type, onInput, { capture: true, passive: type === "wheel" });
    const timer = setInterval(lockIfIdle, CHECK_MS);
    const offActivity = on(WORKSPACE_ACTIVITY, () => {
      last = Date.now();
    });
    return () => {
      for (const type of HELD) window.removeEventListener(type, onInput, { capture: true });
      clearInterval(timer);
      offActivity();
    };
  }, [armed]);
}
