import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { K8sObject, NodeMetric, PodMetric } from "@srelens/core";

const core = vi.hoisted(() => ({
  podMetrics: vi.fn(async (): Promise<{ metrics?: PodMetric[]; error?: string }> => ({ metrics: [] })),
  nodeMetrics: vi.fn(async (): Promise<{ metrics?: NodeMetric[]; error?: string }> => ({ metrics: [] })),
  podsForSelector: vi.fn(async (): Promise<{ pods?: { name: string }[]; error?: string }> => ({ pods: [] })),
}));
vi.mock("@srelens/core", async (orig) => ({ ...(await orig<typeof import("@srelens/core")>()), ...core }));

import { __resetUsageHistoryForTests, recordUsage } from "../../lib/usageHistory";
import { MetricsBody } from "./MetricsBody";

const MIN = 60_000;
/** Written in en-US, and shown in the reader's own locale. */
const decimal = new Intl.NumberFormat(undefined).formatToParts(1.5).find((p) => p.type === "decimal")!.value;
const localized = (text: string) => text.replace(/(\d)\.(?=\d)/g, (_, digit: string) => digit + decimal);
const pod = (over: Record<string, unknown> = {}, limits: Record<string, string> = { cpu: "500m", memory: "1Gi" }): K8sObject => ({
  kind: "Pod",
  apiVersion: "v1",
  metadata: { name: "web-0", namespace: "shop", ...over },
  spec: { containers: [{ name: "web", resources: { limits } }] },
});
const reading = (name: string, cpuMillicores: number, memoryMiB: number) =>
  ({ name, namespace: "shop", cpuMillicores, memoryMiB }) as PodMetric;
const show = (object: K8sObject) => render(<MetricsBody kind={object.kind!} object={object} context="dev" />);
const charts = () => screen.getAllByRole("img").map((c) => c.getAttribute("aria-label") ?? "");
const stats = () => screen.getAllByRole("list", { name: "Series" }).map((l) => l.textContent);

beforeEach(() => {
  vi.clearAllMocks();
  __resetUsageHistoryForTests();
  core.podMetrics.mockResolvedValue({ metrics: [reading("web-0", 400, 100), reading("other", 9, 9)] });
});
afterEach(cleanup);

describe("a pod's Metrics tab", () => {
  it("charts CPU and memory from the readings held, and says how much time they cover", async () => {
    recordUsage("dev", [{ key: "shop/web-0", cpu: 200, memory: 90 }], Date.now() - 12 * MIN);
    show(pod());
    await waitFor(() => expect(stats()[0]).toContain(localized("latest 0.4 cores · min 0.2 cores · max 0.4 cores")));
    expect(charts()[0]).toContain("CPU (cores)");
    expect(charts()[1]).toContain("Memory (bytes)");
    expect(stats()[1]).toContain("latest 100 MiB");
    expect(screen.getByText(/^The last 12 minutes, read while srelens was open/)).toBeDefined();
  });

  it("draws the limit when usage is near it, and names it in words when it is far above", async () => {
    show(pod());
    // 400m of 500m, and 100 Mi of 1 Gi.
    await waitFor(() => expect(charts()[0]).toContain(localized("limit above 0.5 cores")));
    expect(charts()[1]).not.toContain("limit");
    expect(screen.getByText("10% of the limit, 1 GiB, which is above the top of this chart.")).toBeDefined();
  });

  it("breaks the line where nothing was read, instead of drawing across it", async () => {
    const now = Date.now();
    for (const ago of [40, 39, 38]) recordUsage("dev", [{ key: "shop/web-0", cpu: 100, memory: 90 }], now - ago * MIN);
    show(pod());
    await waitFor(() => expect(stats()[0]).toContain(localized("latest 0.4 cores")));
    const plot = screen.getAllByRole("img")[0];
    // One run of three, which the new reading is not joined to.
    const runs = [...plot.querySelectorAll("path[data-dash]")].map((p) => p.getAttribute("d")!.match(/[ML]/g)!.join(""));
    expect(runs).toEqual(["MLL"]);
  });

  it("leaves out the readings of a pod of the same name before this one", async () => {
    recordUsage("dev", [{ key: "shop/web-0", cpu: 900, memory: 90 }], Date.now() - 30 * MIN);
    show(pod({ creationTimestamp: new Date(Date.now() - 5 * MIN).toISOString() }));
    await waitFor(() => expect(stats()[0]).toContain(localized("latest 0.4 cores")));
    expect(stats()[0]).toContain(localized("max 0.4 cores"));
  });

  it("says why usage could not be read, and reads it again on Retry", async () => {
    core.podMetrics.mockResolvedValue({ error: "ApiError: pods.metrics.k8s.io is forbidden: Forbidden" });
    show(pod());
    expect(await screen.findByText("Could not read usage")).toBeDefined();
    expect(screen.queryByRole("img")).toBeNull();
    core.podMetrics.mockResolvedValue({ metrics: [reading("web-0", 400, 100)] });
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(charts()).toHaveLength(2));
    expect(screen.queryByText("Could not read usage")).toBeNull();
  });

  it("keeps the charts it has when a later read fails, and says so above them", async () => {
    recordUsage("dev", [{ key: "shop/web-0", cpu: 200, memory: 90 }], Date.now() - 2 * MIN);
    core.podMetrics.mockResolvedValue({ error: "connection refused" });
    show(pod());
    expect(await screen.findByText("Could not read usage")).toBeDefined();
    expect(charts()).toHaveLength(2);
  });

  it("says when usage is no longer reported, above the charts it has", async () => {
    recordUsage("dev", [{ key: "shop/web-0", cpu: 200, memory: 90 }], Date.now() - 2 * MIN);
    core.podMetrics.mockResolvedValue({ metrics: [] });
    show(pod());
    expect(await screen.findByText("No usage reported now. These are earlier readings.")).toBeDefined();
    expect(charts()).toHaveLength(2);
    expect(screen.queryByText("Could not read usage")).toBeNull();
  });

  it("keeps no reading that a later one has overtaken", async () => {
    let answer!: (value: { metrics: PodMetric[] }) => void;
    core.podMetrics.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    show(pod());
    await new Promise((resolve) => setTimeout(resolve, 5));
    // The same pod, read by another screen since.
    recordUsage("dev", [{ key: "shop/web-0", cpu: 200, memory: 90 }]);
    answer({ metrics: [reading("web-0", 400, 100)] });
    await waitFor(() => expect(stats()[0]).toContain(localized("latest 0.2 cores")));
  });

  it("tells a pod with no reading yet from a read that failed", async () => {
    core.podMetrics.mockResolvedValue({ metrics: [] });
    show(pod());
    expect(await screen.findByText("No usage reported")).toBeDefined();
    expect(screen.queryByText("Could not read usage")).toBeNull();
  });
});

describe("other kinds", () => {
  it("measures a node against what it can allocate", async () => {
    core.nodeMetrics.mockResolvedValue({ metrics: [{ name: "n1", cpuMillicores: 3000, memoryMiB: 1024 }] });
    show({ kind: "Node", metadata: { name: "n1" }, status: { allocatable: { cpu: "4", memory: "16Gi" } } } as K8sObject);
    await waitFor(() => expect(charts()[0]).toContain("allocatable above 4 cores"));
    expect(core.podMetrics).not.toHaveBeenCalled();
  });

  it("adds up a workload's own pods, and says it is a sum of how many", async () => {
    core.podsForSelector.mockResolvedValue({ pods: [{ name: "web-0" }, { name: "web-1" }, { name: "starting" }] });
    core.podMetrics.mockResolvedValue({ metrics: [reading("web-0", 400, 100), reading("web-1", 100, 50), reading("other", 900, 900)] });
    show({ kind: "Deployment", metadata: { name: "web", namespace: "shop" }, spec: { selector: { matchLabels: { app: "web" } } } } as K8sObject);
    await waitFor(() => expect(stats()[0]).toContain(localized("latest 0.5 cores")));
    expect(stats()[1]).toContain("latest 150 MiB");
    expect(within(document.body).getByText(/The sum of 2 of its 3 pods; the others report no usage\./)).toBeDefined();
    expect(core.podsForSelector).toHaveBeenCalledWith("dev", "shop", { app: "web" }, []);
  });

  it("does not put its pods of now to readings from before it was scaled to zero", async () => {
    recordUsage("dev", [{ key: "shop/Deployment/web", cpu: 500, memory: 150 }], Date.now() - 2 * MIN);
    core.podsForSelector.mockResolvedValue({ pods: [] });
    show({ kind: "Deployment", metadata: { name: "web", namespace: "shop" }, spec: { selector: { matchLabels: { app: "web" } } } } as K8sObject);
    expect(await screen.findByText("It has no pods right now. These are earlier readings.")).toBeDefined();
    expect(screen.queryByText(/The sum of/)).toBeNull();
    expect(charts()).toHaveLength(2);
  });

  it("says a workload's pods could not be listed, rather than that they use nothing", async () => {
    core.podsForSelector.mockResolvedValue({ error: "pods is forbidden: Forbidden" });
    show({ kind: "Deployment", metadata: { name: "web", namespace: "shop" }, spec: { selector: { matchLabels: { app: "web" } } } } as K8sObject);
    expect(await screen.findByText("Could not read usage")).toBeDefined();
  });
});
