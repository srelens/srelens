import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, renderHook } from "@testing-library/react";

const { bus, broadcast } = vi.hoisted(() => ({
  bus: new Map<string, Set<() => void>>(),
  broadcast: vi.fn(),
}));
vi.mock("@srelens/core", async (orig) => ({
  ...(await orig<typeof import("@srelens/core")>()),
  isTauri: () => true,
  broadcast,
  subscribe: async (channel: string, handler: () => void) => {
    const handlers = bus.get(channel) ?? new Set();
    bus.set(channel, handlers.add(handler));
    return () => handlers.delete(handler);
  },
  on: (channel: string, handler: () => void) => {
    const handlers = bus.get(channel) ?? new Set();
    bus.set(channel, handlers.add(handler));
    return () => handlers.delete(handler);
  },
}));

import { settingsStorage } from "@srelens/core";
import { IDLE_LOCK_CHANGED, IDLE_LOCK_KEY } from "../lib/idleLock";
import { __setKnownVaultMode, lockWorkspace, resetLock } from "./LockGate";
import { useIdleLock, WORKSPACE_ACTIVITY } from "./useIdleLock";

const MINUTE = 60_000;
const lock = vi.fn<() => Promise<void>>();
const onRefused = vi.fn();
const start = () => renderHook(() => useIdleLock(lock, onRefused));
const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

beforeEach(() => {
  vi.useFakeTimers();
  bus.clear();
  broadcast.mockReset().mockResolvedValue(undefined);
  onRefused.mockReset();
  lock.mockReset().mockImplementation(async () => lockWorkspace());
  settingsStorage.removeItem(IDLE_LOCK_KEY);
  resetLock();
  __setKnownVaultMode("unlocked");
});
afterEach(() => vi.useRealTimers());

describe("useIdleLock", () => {
  it("locks after the chosen time without input, and not before", async () => {
    settingsStorage.setItem(IDLE_LOCK_KEY, "5");
    start();
    await pass(4 * MINUTE);
    expect(lock).not.toHaveBeenCalled();
    await pass(MINUTE + 10_000);
    expect(lock).toHaveBeenCalledTimes(1);
  });

  it.each(["mouseDown", "keyDown", "wheel"] as const)("starts again on %s", async (event) => {
    start();
    await pass(14 * MINUTE);
    fireEvent[event](document.body);
    await pass(14 * MINUTE);
    expect(lock).not.toHaveBeenCalled();
  });

  it("hears a key that a terminal or an editor keeps to itself", async () => {
    const terminal = document.body.appendChild(document.createElement("textarea"));
    terminal.addEventListener("keydown", (e) => e.stopPropagation());
    start();
    await pass(14 * MINUTE);
    fireEvent.keyDown(terminal);
    await pass(14 * MINUTE);
    expect(lock).not.toHaveBeenCalled();
    terminal.remove();
  });

  it("never locks when the reader chose Never", async () => {
    settingsStorage.setItem(IDLE_LOCK_KEY, "0");
    start();
    await pass(24 * 60 * MINUTE);
    expect(lock).not.toHaveBeenCalled();
  });

  it("locks on the first key after a sleep, which stopped the timer, instead of starting again", () => {
    start();
    // The clock moves and no timer runs: a laptop with its lid shut.
    vi.setSystemTime(Date.now() + 120 * MINUTE);
    fireEvent.keyDown(document.body);
    expect(lock).toHaveBeenCalledTimes(1);
    expect(broadcast).not.toHaveBeenCalled();
  });

  it.each(["pointerDown", "mouseDown", "click", "keyDown"] as const)(
    "keeps an overdue %s from the workspace, also while the lock is being answered",
    (event) => {
      lock.mockReturnValue(new Promise(() => {}));
      const workspace = vi.fn();
      const type = event.toLowerCase();
      window.addEventListener(type, workspace);
      start();
      vi.setSystemTime(Date.now() + 120 * MINUTE);
      // `fireEvent` answers false for an event whose default was prevented.
      expect(fireEvent[event](document.body)).toBe(false);
      expect(fireEvent[event](document.body)).toBe(false);
      expect(workspace).not.toHaveBeenCalled();
      window.removeEventListener(type, workspace);
    },
  );

  it("gives the workspace back when the lock is refused, so the reader is not shut out", async () => {
    lock.mockRejectedValue(new Error("the vault did not answer"));
    const workspace = vi.fn();
    window.addEventListener("keydown", workspace);
    start();
    await pass(16 * MINUTE);
    fireEvent.keyDown(document.body);
    expect(workspace).toHaveBeenCalledTimes(1);
    window.removeEventListener("keydown", workspace);
  });

  it("listens for a changed setting before there is an open vault to lock", async () => {
    __setKnownVaultMode(null);
    start();
    await pass(0);
    expect(bus.get(IDLE_LOCK_CHANGED)?.size).toBe(1);
  });

  it("stays open while another window is in use", async () => {
    start();
    await pass(14 * MINUTE);
    for (const heard of bus.get(WORKSPACE_ACTIVITY) ?? []) heard();
    await pass(14 * MINUTE);
    expect(lock).not.toHaveBeenCalled();
  });

  it("tells the other windows about input, without one message per key", async () => {
    start();
    for (let i = 0; i < 50; i++) fireEvent.keyDown(document.body);
    expect(broadcast).toHaveBeenCalledTimes(1);
    expect(broadcast).toHaveBeenCalledWith(WORKSPACE_ACTIVITY);
    await pass(10_000);
    fireEvent.keyDown(document.body);
    expect(broadcast).toHaveBeenCalledTimes(2);
  });

  it.each(["setup-required", "locked", null] as const)("does nothing over a %s vault", async (mode) => {
    __setKnownVaultMode(mode);
    start();
    await pass(60 * MINUTE);
    expect(lock).not.toHaveBeenCalled();
  });

  it("counts from the unlock, not from the input before the lock", async () => {
    start();
    await pass(16 * MINUTE);
    expect(lock).toHaveBeenCalledTimes(1);
    await pass(60 * MINUTE);
    act(() => {
      resetLock();
      __setKnownVaultMode("unlocked");
    });
    await pass(14 * MINUTE);
    expect(lock).toHaveBeenCalledTimes(1);
  });

  it("keeps trying a refused lock, and reports it once", async () => {
    lock.mockRejectedValue(new Error("the vault did not answer"));
    start();
    await pass(17 * MINUTE);
    expect(lock.mock.calls.length).toBeGreaterThan(1);
    expect(onRefused).toHaveBeenCalledTimes(1);
  });

  it("does not ask again while a lock is still being answered", async () => {
    lock.mockReturnValue(new Promise(() => {}));
    start();
    await pass(17 * MINUTE);
    expect(lock).toHaveBeenCalledTimes(1);
  });
});
