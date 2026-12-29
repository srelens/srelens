import { beforeEach, describe, expect, it } from "vitest";
import {
  USAGE_KEPT_MS,
  USAGE_WINDOW_MS,
  __resetUsageHistoryForTests,
  __usageHistorySizeForTests,
  nodeUsageKey,
  recordNodeUsage,
  recordUsage,
  usageHistory,
} from "./usageHistory";

const T0 = Date.UTC(2026, 9, 9, 10, 0, 0);
const S = 1000;
const one = (cpu: number, memory = 100) => [{ key: "shop/web-0", cpu, memory }];

beforeEach(() => __resetUsageHistoryForTests());

describe("recordUsage", () => {
  it("starts a pod's history with its first reading, and nothing before it", () => {
    const out = recordUsage("dev", one(120), T0);
    expect(out.get("shop/web-0")).toEqual([{ at: T0, cpu: 120, memory: 100 }]);
  });

  it("adds each later reading to the end, oldest first", () => {
    recordUsage("dev", one(120), T0);
    recordUsage("dev", one(150), T0 + 10 * S);
    const out = recordUsage("dev", one(90), T0 + 20 * S);
    expect(out.get("shop/web-0")?.map((s) => s.cpu)).toEqual([120, 150, 90]);
  });

  it("hands back a new array each time, so a row given it draws the new point", () => {
    const first = recordUsage("dev", one(120), T0).get("shop/web-0");
    const second = recordUsage("dev", one(150), T0 + 10 * S).get("shop/web-0");
    expect(second).not.toBe(first);
    expect(first).toHaveLength(1);
  });

  it("hands a list ten minutes and no more", () => {
    recordUsage("dev", one(1), T0);
    recordUsage("dev", one(2), T0 + 60 * S);
    const out = recordUsage("dev", one(3), T0 + USAGE_WINDOW_MS + 30 * S);
    // The first is past the window; the second, a minute later, is not.
    expect(out.get("shop/web-0")?.map((s) => s.cpu)).toEqual([2, 3]);
  });

  it("keeps a reading taken exactly ten minutes ago", () => {
    recordUsage("dev", one(1), T0);
    expect(recordUsage("dev", one(2), T0 + USAGE_WINDOW_MS).get("shop/web-0")).toHaveLength(2);
  });

  it("takes two readings moments apart as one, the later replacing the earlier", () => {
    // Two tabs on one list, each polling on its own clock.
    recordUsage("dev", one(120), T0);
    const out = recordUsage("dev", one(125), T0 + 2 * S);
    expect(out.get("shop/web-0")).toEqual([{ at: T0, cpu: 125, memory: 100 }]);
  });

  it("still grows when several screens together read more often than that", () => {
    // Each reading used to push the last one's time along, so the next was
    // always too close to it and the line stayed one point for ever.
    for (let i = 0; i <= 20; i++) recordUsage("dev", one(i), T0 + i * 3 * S);
    expect(usageHistory("dev", "shop/web-0", T0 + 60 * S).length).toBeGreaterThan(8);
  });

  it("leaves out a reading asked for before the last one was taken, however late it arrives", () => {
    recordUsage("dev", one(120), T0);
    // Asked for at 10 s and answered at 11 s, while one asked for at 5 s is still out.
    recordUsage("dev", one(150), T0 + 11 * S, T0 + 10 * S);
    const out = recordUsage("dev", one(90), T0 + 40 * S, T0 + 5 * S);
    expect(out.get("shop/web-0")?.map((s) => s.cpu)).toEqual([120, 150]);
    // One that was only slow, with nothing taken since it was asked for, counts.
    const slow = recordUsage("dev", one(80), T0 + 60 * S, T0 + 41 * S);
    expect(slow.get("shop/web-0")?.map((s) => s.cpu)).toEqual([120, 150, 80]);
  });

  it("keeps both of two overlapping reads that come back in the order they were asked for", () => {
    recordUsage("dev", one(120), T0 + 8 * S, T0);
    const out = recordUsage("dev", one(150), T0 + 9 * S, T0 + 6 * S);
    // Each at the time it was asked for, so how long an answer took moves no point.
    expect(out.get("shop/web-0")).toEqual([
      { at: T0, cpu: 120, memory: 100 },
      { at: T0 + 6 * S, cpu: 150, memory: 100 },
    ]);
  });

  it("keeps an hour, as one reading a minute once they are ten minutes old", () => {
    const MIN = 60 * S;
    for (let t = 0; t <= 90 * MIN; t += 10 * S) recordUsage("dev", one(t / S), T0 + t);
    const now = T0 + 90 * MIN;
    const held = usageHistory("dev", "shop/web-0", now);
    expect(now - held[0].at).toBeGreaterThanOrEqual(USAGE_KEPT_MS - MIN);
    expect(now - held[0].at).toBeLessThanOrEqual(USAGE_KEPT_MS);
    const recent = held.filter((s) => s.at >= now - USAGE_WINDOW_MS);
    const older = held.filter((s) => s.at < now - USAGE_WINDOW_MS);
    expect(recent).toHaveLength(61);
    expect(older.length).toBeGreaterThanOrEqual(49);
    expect(older.length).toBeLessThanOrEqual(51);
    // Real readings, not averages, and still in order.
    expect(older.every((s) => s.cpu === (s.at - T0) / S)).toBe(true);
    expect(held.map((s) => s.at)).toEqual([...held.map((s) => s.at)].sort((a, b) => a - b));
  });

  it("thins the past of a pod that is no longer read, too", () => {
    for (let i = 0; i <= 60; i++) recordUsage("dev", one(i), T0 + i * 10 * S);
    recordUsage("dev", [{ key: "pay/api-0", cpu: 1, memory: 1 }], T0 + 30 * 60 * S);
    expect(usageHistory("dev", "shop/web-0", T0 + 30 * 60 * S)).toHaveLength(11);
  });

  it("keeps a node's readings apart from every pod's", () => {
    recordUsage("dev", [{ key: "worker-1/worker-1", cpu: 1, memory: 1 }], T0);
    const out = recordNodeUsage("dev", [{ name: "worker-1", cpuMillicores: 900, memoryMiB: 2048 }], T0);
    expect(out.get(nodeUsageKey("worker-1"))).toEqual([{ at: T0, cpu: 900, memory: 2048 }]);
    expect(usageHistory("dev", "worker-1/worker-1", T0).map((s) => s.cpu)).toEqual([1]);
  });

  it("keeps pods apart, and clusters apart", () => {
    recordUsage("dev", [{ key: "shop/web-0", cpu: 1, memory: 1 }, { key: "shop/web-1", cpu: 2, memory: 2 }], T0);
    recordUsage("prod", [{ key: "shop/web-0", cpu: 9, memory: 9 }], T0);
    expect(usageHistory("dev", "shop/web-0", T0).map((s) => s.cpu)).toEqual([1]);
    expect(usageHistory("dev", "shop/web-1", T0).map((s) => s.cpu)).toEqual([2]);
    expect(usageHistory("prod", "shop/web-0", T0).map((s) => s.cpu)).toEqual([9]);
  });

  it("does not forget a pod for being absent from one batch", () => {
    // A batch is one namespace of several; the others' pods are not in it.
    recordUsage("dev", [{ key: "shop/web-0", cpu: 1, memory: 1 }], T0);
    recordUsage("dev", [{ key: "pay/api-0", cpu: 5, memory: 5 }], T0 + 10 * S);
    expect(usageHistory("dev", "shop/web-0", T0 + 10 * S)).toHaveLength(1);
  });

  it("forgets a pod whose last reading has aged out, as a deleted pod's does", () => {
    recordUsage("dev", [{ key: "shop/gone-0", cpu: 1, memory: 1 }], T0);
    recordUsage("dev", [{ key: "shop/web-0", cpu: 2, memory: 2 }], T0 + USAGE_KEPT_MS + S);
    expect(usageHistory("dev", "shop/gone-0", T0 + USAGE_KEPT_MS + S)).toEqual([]);
    // And a pod of the same name created later starts afresh.
    const out = recordUsage("dev", [{ key: "shop/gone-0", cpu: 7, memory: 7 }], T0 + USAGE_KEPT_MS + 20 * S);
    expect(out.get("shop/gone-0")).toHaveLength(1);
  });

  it("never leaves points out of order when the clock is put back", () => {
    recordUsage("dev", one(1), T0);
    recordUsage("dev", one(2), T0 + 30 * S);
    const out = recordUsage("dev", one(3), T0 + 28 * S).get("shop/web-0")!;
    expect(out.map((s) => s.at)).toEqual([...out.map((s) => s.at)].sort((a, b) => a - b));
    expect(out[out.length - 1]).toEqual({ at: T0 + 28 * S, cpu: 3, memory: 100 });
  });

  /**
   * A clock put back by half an hour leaves readings stamped in the future.
   * Kept, the last of them would stand as the current one, and every new
   * reading would overwrite it without the line growing, until the clock
   * caught up.
   */
  it("drops readings stamped later than now, and carries on from the new time", () => {
    recordUsage("dev", one(1), T0);
    recordUsage("dev", one(2), T0 + 10 * S);
    const back = T0 - 30 * 60 * S;
    const first = recordUsage("dev", one(3), back).get("shop/web-0")!;
    expect(first).toEqual([{ at: back, cpu: 3, memory: 100 }]);
    // And the line grows again from there, a point per reading.
    const second = recordUsage("dev", one(4), back + 10 * S).get("shop/web-0")!;
    expect(second.map((s) => s.cpu)).toEqual([3, 4]);
    expect(usageHistory("dev", "shop/web-0", back + 10 * S)).toHaveLength(2);
  });

  it("forgets a cluster nobody reads any more, when another is read", () => {
    recordUsage("left", [{ key: "shop/web-0", cpu: 1, memory: 1 }], T0);
    // The reader has moved to another cluster and never comes back.
    recordUsage("dev", one(2), T0 + USAGE_KEPT_MS + S);
    expect(__usageHistorySizeForTests()).toEqual({ clusters: 1, pods: 1 });
    // A cluster still inside its window is kept.
    recordUsage("other", one(3), T0 + USAGE_KEPT_MS + 2 * S);
    expect(__usageHistorySizeForTests()).toEqual({ clusters: 2, pods: 2 });
  });
});

describe("usageHistory", () => {
  it("is empty for a pod nothing has been read for", () => {
    expect(usageHistory("dev", "shop/web-0", T0)).toEqual([]);
  });

  it("shows only what is inside the hour at the moment it is asked", () => {
    recordUsage("dev", one(1), T0);
    expect(usageHistory("dev", "shop/web-0", T0 + USAGE_KEPT_MS + S)).toEqual([]);
  });
});
