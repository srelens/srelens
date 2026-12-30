import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { PodMetric } from "@srelens/core";

const core = vi.hoisted(() => ({ podMetrics: vi.fn(async (): Promise<{ metrics?: PodMetric[]; error?: string }> => ({})) }));
vi.mock("@srelens/core", async (orig) => ({ ...(await orig<typeof import("@srelens/core")>()), ...core }));

import { __resetUsageHistoryForTests, USAGE_POLL_MS } from "./usageHistory";
import { useUsage } from "./useUsage";

const tiles = { kind: "Pod", context: "dev", namespace: "shop", name: "web-0" };
/** The same pod, as another caller happens to write it. */
const charts = { name: "web-0", namespace: "shop", context: "dev", kind: "Pod" };

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  vi.clearAllMocks();
  __resetUsageHistoryForTests();
  core.podMetrics.mockResolvedValue({ metrics: [{ name: "web-0", namespace: "shop", cpuMillicores: 5, memoryMiB: 9 } as PodMetric] });
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

it("reads a subject once for everything that draws it", async () => {
  const first = renderHook(() => useUsage(tiles));
  await waitFor(() => expect(first.result.current.status).toBe("ready"));
  await act(() => vi.advanceTimersByTimeAsync(USAGE_POLL_MS / 2));
  const second = renderHook(() => useUsage(charts));
  await waitFor(() => expect(second.result.current.status).toBe("ready"));
  expect(core.podMetrics).toHaveBeenCalledTimes(1);
  await act(() => vi.advanceTimersByTimeAsync(USAGE_POLL_MS * 3));
  expect(core.podMetrics.mock.calls.length).toBeLessThanOrEqual(4);
  expect(core.podMetrics.mock.calls.length).toBeGreaterThanOrEqual(3);
});

it("reads again on Retry, not what another reader was told", async () => {
  core.podMetrics.mockResolvedValue({ error: "forbidden" });
  renderHook(() => useUsage(tiles));
  const second = renderHook(() => useUsage(charts));
  await waitFor(() => expect(second.result.current.status).toBe("error"));
  core.podMetrics.mockResolvedValue({ metrics: [{ name: "web-0", cpuMillicores: 5, memoryMiB: 9 } as PodMetric] });
  act(() => second.result.current.retry());
  await waitFor(() => expect(second.result.current.status).toBe("ready"));
});

it("keeps no answer once nothing draws the subject", async () => {
  const first = renderHook(() => useUsage(tiles));
  await waitFor(() => expect(first.result.current.status).toBe("ready"));
  first.unmount();
  const again = renderHook(() => useUsage(tiles));
  await waitFor(() => expect(again.result.current.status).toBe("ready"));
  expect(core.podMetrics).toHaveBeenCalledTimes(2);
});

it("waits for a slow read with whoever else is waiting for it, however old it is", async () => {
  let answer!: (value: { metrics: PodMetric[] }) => void;
  core.podMetrics.mockReturnValue(new Promise((resolve) => (answer = resolve)));
  const first = renderHook(() => useUsage(tiles));
  await act(() => vi.advanceTimersByTimeAsync(USAGE_POLL_MS * 2));
  const second = renderHook(() => useUsage(charts));
  expect(core.podMetrics).toHaveBeenCalledTimes(1);
  answer({ metrics: [{ name: "web-0", cpuMillicores: 5, memoryMiB: 9 } as PodMetric] });
  await waitFor(() => expect([first, second].map((h) => h.result.current.status)).toEqual(["ready", "ready"]));
});
