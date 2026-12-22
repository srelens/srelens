import { act, renderHook } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const core = vi.hoisted(() => ({
  broadcast: vi.fn(),
  flushSettingsWrites: vi.fn(),
  refreshSetting: vi.fn(),
  subscribe: vi.fn(),
}));
vi.mock("@srelens/core", async (orig) => ({
  ...(await orig<typeof import("@srelens/core")>()),
  ...core,
}));

import { settingsStorage } from "@srelens/core";
import {
  followIdleLock,
  getIdleLockMinutes,
  IDLE_LOCK_CHANGED,
  IDLE_LOCK_KEY,
  setIdleLockMinutes,
  useIdleLockMinutes,
} from "./idleLock";

beforeEach(() => {
  vi.clearAllMocks();
  core.broadcast.mockResolvedValue(undefined);
  core.flushSettingsWrites.mockResolvedValue(undefined);
  core.refreshSetting.mockResolvedValue(undefined);
  settingsStorage.removeItem(IDLE_LOCK_KEY);
});

describe("the idle lock setting", () => {
  it("is 15 minutes until the reader chooses", () => {
    expect(getIdleLockMinutes()).toBe(15);
  });

  it.each([0, 5, 15, 30, 60])("keeps a choice of %i", async (minutes) => {
    await setIdleLockMinutes(minutes);
    expect(getIdleLockMinutes()).toBe(minutes);
  });

  // Falling to Never would switch a security control off on a damaged file.
  it.each(["", "null", "-5", "7", "soon", "[]"])("reads a stored %j as the default", (raw) => {
    settingsStorage.setItem(IDLE_LOCK_KEY, raw);
    expect(getIdleLockMinutes()).toBe(15);
  });

  it("falls back to the default when storage will not answer", () => {
    const storage = {
      getItem: () => {
        throw new Error("storage disabled");
      },
    };
    expect(getIdleLockMinutes(storage)).toBe(15);
  });

  it("tells the other windows only once the choice is on disk", async () => {
    let written = () => {};
    core.flushSettingsWrites.mockReturnValue(new Promise<void>((r) => (written = r)));
    const saved = setIdleLockMinutes(30);
    await Promise.resolve();
    expect(core.broadcast).not.toHaveBeenCalled();
    written();
    await saved;
    expect(core.flushSettingsWrites).toHaveBeenCalledWith({ throwOnError: true });
    expect(core.broadcast).toHaveBeenCalledWith(IDLE_LOCK_CHANGED);
  });

  it("rejects when the choice could not be written", async () => {
    core.flushSettingsWrites.mockRejectedValue(new Error("read-only"));
    await expect(setIdleLockMinutes(30)).rejects.toThrow("read-only");
  });

  it("reads the setting again when another window changes it, and shows it", async () => {
    const off = vi.fn();
    core.subscribe.mockResolvedValue(off);
    const { result } = renderHook(() => useIdleLockMinutes());
    const release = followIdleLock();
    await act(async () => {});
    core.refreshSetting.mockImplementation(async () => settingsStorage.setItem(IDLE_LOCK_KEY, "5"));
    const [channel, changed] = core.subscribe.mock.calls[0];
    expect(channel).toBe(IDLE_LOCK_CHANGED);
    await act(async () => changed());
    expect(core.refreshSetting).toHaveBeenCalledWith(IDLE_LOCK_KEY);
    expect(result.current).toBe(5);
    release();
    await Promise.resolve();
    expect(off).toHaveBeenCalled();
  });

  // The window loaded its settings before it could hear about a change.
  it("reads the setting once more as soon as it can hear about changes", async () => {
    let landed = (_off: () => void) => {};
    core.subscribe.mockReturnValue(new Promise((r) => (landed = r)));
    followIdleLock();
    await Promise.resolve();
    expect(core.refreshSetting).not.toHaveBeenCalled();
    landed(() => {});
    await vi.waitFor(() => expect(core.refreshSetting).toHaveBeenCalledWith(IDLE_LOCK_KEY));
  });
});
