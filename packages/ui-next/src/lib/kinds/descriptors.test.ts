import { describe, it, expect, vi, beforeEach } from "vitest";
import { __resetUsageHistoryForTests, nodeUsageKey, usageHistory } from "../usageHistory";
import { WATCHABLE_KINDS, type ResourceKind } from "@srelens/core";

// Hoisted for the same reason resourceList.test.tsx hoists its doubles:
// `vi.mock` is lifted above every declaration in the file.
const { listNamespaces, listNodes, nodeMetrics, podMetrics } = vi.hoisted(() => ({
  listNamespaces: vi.fn(),
  listNodes: vi.fn(),
  nodeMetrics: vi.fn(),
  podMetrics: vi.fn(),
}));
vi.mock("@srelens/core", async (orig) => ({
  ...(await orig<typeof import("@srelens/core")>()),
  listNamespaces,
  listNodes,
  nodeMetrics,
  podMetrics,
}));

import { CLUSTER_KINDS, NAV_GROUPS } from "../tree";
import { descriptorFor, CLUSTER_SCOPED } from "./descriptors";
import { rowKey } from "./types";

/** Every kind the sidebar offers, minus Events, which routes to its own screen. */
const SIDEBAR_KINDS = [...CLUSTER_KINDS, ...NAV_GROUPS.flatMap((g) => g.kinds)].filter((k) => k !== "events");

describe("descriptors", () => {
  // This asserts coverage only: no sidebar route resolves to `undefined`. It
  // cannot catch a kind that *should* have typed columns shipping the generic
  // three instead — `NAV_GROUPS.kinds` is typed `ResourceKind[]`, `tree.ts`
  // already routes the three screen-kinds elsewhere, and `descriptorFor` falls
  // back to the generic descriptor for anything absent from `TYPED`, so every
  // element of `SIDEBAR_KINDS` resolves by construction. That guard belongs at
  // the end of Task 5, once `TYPED` is populated and "resolves" and "resolves
  // to something typed" are different claims.
  it("resolves every kind the sidebar can reach, rather than leaving a route with no descriptor", () => {
    const missing = SIDEBAR_KINDS.filter((k) => !descriptorFor(k));
    expect(missing).toEqual([]);
  });

  // Genuine fallback coverage at this stage, before any kind is typed: `leases`
  // and `runtimeclasses` are outside `WATCHABLE_KINDS` and are not `nodes` —
  // the only kinds Tasks 4-5 (which only add entries for watchable kinds, plus
  // `nodes` as the one named exception) will ever move out of the generic set.
  it("gives a namespaced kind with no typed entry the generic columns", () => {
    expect(descriptorFor("leases")!.columns.map((c) => c.key)).toEqual(["name", "namespace", "age"]);
  });

  it("gives a cluster-scoped kind with no typed entry the generic columns, minus namespace", () => {
    expect(descriptorFor("runtimeclasses")!.columns.map((c) => c.key)).toEqual(["name", "age"]);
  });

  it("asks for no per-column funnel on the generic columns either — one search box, not per-column", () => {
    expect(descriptorFor("leases")!.columns.some((c) => c.filterable)).toBe(false);
  });

  it("streams exactly the kinds the backend can watch, and polls the rest", () => {
    for (const kind of SIDEBAR_KINDS) {
      const watchable = (WATCHABLE_KINDS as readonly string[]).includes(kind);
      expect(descriptorFor(kind)!.source).toBe(watchable ? "watch" : "poll");
    }
  });

  it("names the identifier column first, for every kind", () => {
    for (const kind of SIDEBAR_KINDS) {
      expect(descriptorFor(kind)!.columns[0].key).toBe("name");
    }
  });

  it("marks the cluster-scoped kinds, and only those", () => {
    for (const kind of SIDEBAR_KINDS) {
      const expected = (CLUSTER_SCOPED as readonly string[]).includes(kind) ? "cluster" : "namespaced";
      expect(descriptorFor(kind)!.scope).toBe(expected);
    }
  });

  it("has no namespace column on a cluster-scoped kind, which would always be blank", () => {
    for (const kind of CLUSTER_SCOPED) {
      const d = descriptorFor(kind);
      if (!d) continue;
      expect(d.columns.some((c) => c.key === "namespace")).toBe(false);
    }
  });

  it("does not answer for a slug that is not a kind", () => {
    expect(descriptorFor("overview")).toBeUndefined();
    expect(descriptorFor("widgets.example.com")).toBeUndefined();
    expect(descriptorFor("constructor")).toBeUndefined();
  });

  /**
   * The kinds that must have a typed view: every kind the backend streams, plus
   * nodes and the richer polled Namespace summary.
   * A kind added to that set without columns falls back to the generic table and
   * silently loses its detail — this is what catches that.
   */
  const MUST_BE_TYPED = [...WATCHABLE_KINDS, "nodes", "namespaces"].filter((k) => k !== "events");

  it("gives every kind that should have a typed view one, rather than the generic table", () => {
    const generic = ["name", "namespace", "age"];
    const genericCluster = ["name", "age"];
    const untyped = MUST_BE_TYPED.filter((kind) => {
      const keys = descriptorFor(kind)!.columns.map((c) => c.key);
      return keys.join() === generic.join() || keys.join() === genericCluster.join();
    });
    expect(untyped).toEqual([]);
  });

  it("polls typed namespace summaries without turning their server-computed Age into a frozen watch field", async () => {
    const summaries = [
      {
        name: "legacy-billing",
        phase: "Terminating",
        labels: { env: "prod", team: "payments" },
        age: "17m",
      },
    ];
    listNamespaces.mockResolvedValue({ summaries });
    const descriptor = descriptorFor("namespaces")!;

    expect(descriptor.source).toBe("poll");
    expect(descriptor.scope).toBe("cluster");
    expect(descriptor.columns.map((column) => column.key)).toEqual([
      "name",
      "phase",
      "labels",
      "age",
    ]);
    expect(await descriptor.load!("prod", "ignored")).toEqual({ rows: summaries });
    expect(listNamespaces).toHaveBeenCalledWith("prod");
  });

  describe("flagged rows — the design's unhealthy dot", () => {
    it("flags a Pod that is not Running", () => {
      const flagged = descriptorFor("pods")!.flagged!;
      const running = { name: "p", namespace: "d", phase: "Running", ready: "1/1", restarts: 0, node: "n", age: "1d" };
      const crashing = { ...running, phase: "CrashLoopBackOff" };
      expect(flagged(running)).toBe(false);
      expect(flagged(crashing)).toBe(true);
    });

    it("flags a Deployment, StatefulSet or DaemonSet short of its desired ready count", () => {
      const shortDeployment = { name: "d", namespace: "ns", ready: "2/3", upToDate: 3, available: 2, age: "1d" };
      const shortStatefulSet = { name: "s", namespace: "ns", ready: "0/1", updated: 1, service: "", age: "1d" };
      const shortDaemonSet = {
        name: "n", namespace: "ns", desired: 3, current: 3, ready: 2, upToDate: 3, available: 3, age: "1d",
      };
      expect(descriptorFor("deployments")!.flagged!(shortDeployment)).toBe(true);
      expect(descriptorFor("statefulsets")!.flagged!(shortStatefulSet)).toBe(true);
      expect(descriptorFor("daemonsets")!.flagged!(shortDaemonSet)).toBe(true);
    });

    it("leaves a kind with no sensible notion of unhealthy — a Secret — with no flagged rule", () => {
      expect(descriptorFor("secrets")!.flagged).toBeUndefined();
      expect(descriptorFor("services")!.flagged).toBeUndefined();
    });

    it("flags a Job with a failed pod, and leaves CronJob with no flagged rule at all", () => {
      const job = { name: "j", namespace: "ns", completions: "1/1", active: 0, failed: 0, duration: "1m", owner: "", age: "1d" };
      const failed = { ...job, failed: 1 };
      expect(descriptorFor("jobs")!.flagged!(job)).toBe(false);
      expect(descriptorFor("jobs")!.flagged!(failed)).toBe(true);
      expect(descriptorFor("cronjobs")!.flagged).toBeUndefined();
    });
  });

  describe("node actions (#820)", () => {
    it("offers Cordon and Drain on nodes, and on no other kind", () => {
      expect(descriptorFor("nodes")!.actions).toMatchObject({ cordon: true, drain: true });
      for (const slug of ["pods", "deployments", "statefulsets", "daemonsets", "cronjobs", "namespaces", "configmaps"]) {
        const actions = descriptorFor(slug)!.actions;
        expect(actions.cordon).toBeUndefined();
        expect(actions.drain).toBeUndefined();
      }
    });
  });

  it("offers a Metrics tab for pods, nodes and the workloads that run pods", () => {
    const offered = SIDEBAR_KINDS.filter((slug) => descriptorFor(slug)?.panes?.metrics);
    expect([...offered].sort()).toEqual(["daemonsets", "deployments", "jobs", "nodes", "pods", "statefulsets"]);
  });

  it("hands each node its readings so far, and none to one the metrics do not mention", async () => {
    __resetUsageHistoryForTests();
    listNodes.mockResolvedValue({ nodes: [{ name: "a" }, { name: "b" }] });
    nodeMetrics.mockResolvedValue({ metrics: [{ name: "a", cpuMillicores: 500, memoryMiB: 900 }] });
    const { rows } = await descriptorFor("nodes")!.load!("prod", "");
    expect(rows).toEqual([
      { name: "a", cpu: 500, memory: 900, usageHistory: [{ at: expect.any(Number), cpu: 500, memory: 900 }] },
      { name: "b" },
    ]);
  });

  it.each([
    ["nodes", "load", nodeMetrics, nodeUsageKey("a")],
    ["pods", "enrich", podMetrics, "shop/a"],
  ] as const)("keeps no reading of %s that a later poll has overtaken", async (kind, read, metrics, key) => {
    vi.useFakeTimers();
    try {
      __resetUsageHistoryForTests();
      listNodes.mockResolvedValue({ nodes: [{ name: "a" }] });
      const reading = (cpuMillicores: number) => ({ metrics: [{ name: "a", namespace: "shop", cpuMillicores, memoryMiB: 1 }] });
      let late!: (value: unknown) => void;
      metrics.mockReturnValueOnce(new Promise((resolve) => (late = resolve)));
      const first = descriptorFor(kind)![read]!("prod", "shop");
      vi.advanceTimersByTime(10_000);
      metrics.mockResolvedValueOnce(reading(200));
      await descriptorFor(kind)![read]!("prod", "shop");
      vi.advanceTimersByTime(10_000);
      late(reading(100));
      await first;
      expect(usageHistory("prod", key).map((s) => s.cpu)).toEqual([200]);
    } finally {
      vi.useRealTimers();
    }
  });

  describe("pod metrics enrichment", () => {
    beforeEach(() => {
      podMetrics.mockReset();
      __resetUsageHistoryForTests();
    });

    /**
     * The collision: in all-namespaces mode `podMetrics` returns every
     * namespace's pods, so a map keyed by name alone gives both `api-0`s the
     * reading of whichever arrived last — and the table sorts on it.
     */
    it("keys each pod's usage by namespace and name, so two namespaces' api-0 do not collide", async () => {
      podMetrics.mockResolvedValue({
        metrics: [
          { name: "api-0", namespace: "shop", cpuMillicores: 10, memoryMiB: 100 },
          { name: "api-0", namespace: "billing", cpuMillicores: 20, memoryMiB: 200 },
        ],
      });

      const out = await descriptorFor("pods")!.enrich!("prod", "");

      expect(out.size).toBe(2);
      expect(out.get(rowKey({ name: "api-0", namespace: "shop" }))).toMatchObject({ cpu: 10, memory: 100 });
      expect(out.get(rowKey({ name: "api-0", namespace: "billing" }))).toMatchObject({ cpu: 20, memory: 200 });
    });

    /**
     * #864: metrics-server has no past, so the row's graph is drawn from the
     * readings this window has been handed, one per poll.
     */
    it("hands each row its readings so far, oldest first, ending in the current one", async () => {
      vi.useFakeTimers();
      try {
        const key = rowKey({ name: "api-0", namespace: "shop" });
        const reading = (cpu: number, memory: number) =>
          podMetrics.mockResolvedValue({ metrics: [{ name: "api-0", namespace: "shop", cpuMillicores: cpu, memoryMiB: memory }] });
        vi.setSystemTime(new Date("2026-10-09T10:00:00Z"));
        reading(10, 100);
        const first = await descriptorFor("pods")!.enrich!("prod", "shop");
        const t0 = Date.parse("2026-10-09T10:00:00Z");
        expect(first.get(key)).toEqual({ cpu: 10, memory: 100, usageHistory: [{ at: t0, cpu: 10, memory: 100 }] });

        vi.setSystemTime(new Date("2026-10-09T10:00:10Z"));
        reading(30, 120);
        const second = await descriptorFor("pods")!.enrich!("prod", "shop");
        // Each with the time it was taken, so the row can place it and can tell
        // what was read before its own pod existed.
        expect(second.get(key)).toEqual({
          cpu: 30,
          memory: 120,
          usageHistory: [
            { at: t0, cpu: 10, memory: 100 },
            { at: t0 + 10_000, cpu: 30, memory: 120 },
          ],
        });

        // Another cluster's pod of the same name has its own past.
        const other = await descriptorFor("pods")!.enrich!("staging", "shop");
        expect(other.get(key)).toMatchObject({ usageHistory: [expect.objectContaining({ cpu: 30 })] });
      } finally {
        vi.useRealTimers();
      }
    });

    it("lists no reading at all when the metrics call answers with nothing", async () => {
      podMetrics.mockResolvedValue({});
      expect((await descriptorFor("pods")!.enrich!("prod", "shop")).size).toBe(0);
    });
  });
});
