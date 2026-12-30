import { beforeEach, describe, expect, it, vi } from "vitest";
import type { PrometheusSource } from "@srelens/core";

const core = vi.hoisted(() => ({ prometheusQueryRange: vi.fn() }));
vi.mock("@srelens/core", async (orig) => ({ ...(await orig<typeof import("@srelens/core")>()), ...core }));

import { PAST_RANGES, readPast, usageQueries } from "./usagePast";

const hour = PAST_RANGES[0];
const at = (kind: string, name: string) => ({ kind, context: "dev", namespace: kind === "Node" ? "" : "shop", name });
/** The pod-name pattern a workload's query carries, anchored as PromQL anchors it. */
const pattern = (kind: string, name: string, indexed?: boolean) => {
  const { cpu } = usageQueries({ ...at(kind, name), indexed }, hour);
  return new RegExp(`^(?:${JSON.parse(cpu.match(/pod=~("[^"]*")/)![1])})$`);
};
const source = (service: string): PrometheusSource => ({ namespace: "monitoring", service, port: 9090 });
const answer = (value: number) => ({ series: [{ labels: {}, points: [{ at: 1000, value }] }] });

beforeEach(() => vi.clearAllMocks());

describe("usageQueries", () => {
  it("adds up a pod's containers once each, however many times they are scraped", () => {
    const { cpu, memory } = usageQueries(at("Pod", "web-0"), hour);
    expect(cpu).toBe('sum(max by (pod, container) (rate(container_cpu_usage_seconds_total{namespace="shop",pod="web-0",container!="",container!="POD"}[300s])))');
    expect(memory).toBe('sum(max by (pod, container) (container_memory_working_set_bytes{namespace="shop",pod="web-0",container!="",container!="POD"}))');
  });

  it("averages CPU over the whole step, so a long range skips nothing", () => {
    const week = PAST_RANGES[PAST_RANGES.length - 1];
    expect(usageQueries(at("Pod", "web-0"), week).cpu).toContain(`[${week.step}s]`);
  });

  it("knows a workload's pods by name, the ones that are gone included", () => {
    const deployment = pattern("Deployment", "web");
    expect(deployment.test("web-7d9f8c6b5d-x2x4z")).toBe(true);
    // Another Deployment, a DaemonSet called web-db, and a StatefulSet's pod.
    expect(deployment.test("web-api-7d9f8c6b5d-x2x4z")).toBe(false);
    expect(deployment.test("web-db-x2x4z")).toBe(false);
    expect(deployment.test("web-0")).toBe(false);
    expect(pattern("StatefulSet", "web").test("web-12")).toBe(true);
    expect(pattern("StatefulSet", "web").test("web-x2x4z")).toBe(false);
    expect(pattern("DaemonSet", "web").test("web-x2x4z")).toBe(true);
    expect(pattern("DaemonSet", "web").test("web-0")).toBe(false);
    expect(pattern("Job", "web").test("web-x2x4z")).toBe(true);
    // One of a Job called web-3, unless this Job numbers its own.
    expect(pattern("Job", "web").test("web-3-x2x4z")).toBe(false);
    expect(pattern("Job", "web", true).test("web-3-x2x4z")).toBe(true);
    expect(pattern("Job", "web", true).test("web-x2x4z")).toBe(false);
    // A dot in a name is a dot.
    expect(pattern("StatefulSet", "a.b").test("axb-0")).toBe(false);
  });

  it("follows the API server in cutting a long name short", () => {
    const name = "a".repeat(63);
    expect(pattern("DaemonSet", name).test(`${"a".repeat(58)}x2x4z`)).toBe(true);
    expect(pattern("Deployment", name).test(`${"a".repeat(58)}x2x4z`)).toBe(true);
    // An indexed Job's name makes room for the number, however many digits it has.
    const job = pattern("Job", "c".repeat(56), true);
    expect(job.test(`${"c".repeat(55)}-0-x2x4z`)).toBe(true);
    expect(job.test(`${"c".repeat(53)}-120-x2x4z`)).toBe(true);
    expect(job.test(`${"c".repeat(55)}-120-x2x4z`)).toBe(false);
    const fifty = "b".repeat(50);
    expect(pattern("Deployment", fifty).test(`${`${fifty}-7d9f8c6b5d-`.slice(0, 58)}x2x4z`)).toBe(true);
  });

  it("finds a node under each of the labels and exporters it may be kept by", () => {
    const { cpu, memory } = usageQueries(at("Node", "n1.lan"), hour);
    for (const query of [cpu, memory]) {
      expect(query).toContain('node="n1.lan"');
      expect(query).toContain('kubernetes_io_hostname="n1.lan"');
      expect(query).toContain('nodename="n1.lan"');
    }
  });

  it("counts a node-exporter that two jobs scrape once", () => {
    const { cpu } = usageQueries(at("Node", "n1"), hour);
    expect(cpu).toContain("sum by (instance) (max by (instance, cpu, mode) (rate(node_cpu_seconds_total{");
  });
});

describe("readPast", () => {
  it("covers the range up to now", async () => {
    core.prometheusQueryRange.mockResolvedValue(answer(1));
    const now = 1_710_000_012_345;
    const { past } = await readPast(at("Pod", "web-0"), hour, [source("a")], now);
    const { start, end } = core.prometheusQueryRange.mock.calls[0][2];
    expect(end - start).toBe(3600);
    // Not rounded down to a step: on 7d that would leave out the newest half
    // hour, which is all there is of a pod made since.
    expect(end).toBe(1_710_000_012);
    expect(past).toMatchObject({ start: start * 1000, end: end * 1000, cpu: [{ at: 1000, value: 1 }], source: source("a") });
  });

  it("moves on from a Prometheus that has nothing for it to one that does", async () => {
    core.prometheusQueryRange.mockImplementation(async (_c, s: PrometheusSource) => (s.service === "b" ? answer(2) : { series: [] }));
    const { past } = await readPast(at("Pod", "web-0"), hour, [source("a"), source("b")]);
    expect(past?.source.service).toBe("b");
  });

  it("reports a failure over an emptiness, since the one that failed may have had it", async () => {
    core.prometheusQueryRange.mockImplementation(async (_c, s: PrometheusSource) => (s.service === "a" ? { error: "forbidden" } : { series: [] }));
    expect(await readPast(at("Pod", "web-0"), hour, [source("a"), source("b")])).toEqual({ error: "forbidden" });
  });

  it("answers with nothing, not a failure, when no Prometheus has a reading", async () => {
    core.prometheusQueryRange.mockResolvedValue({ series: [] });
    const { past, error } = await readPast(at("Pod", "web-0"), hour, [source("a")]);
    expect(error).toBeUndefined();
    expect(past).toMatchObject({ cpu: [], memory: [] });
  });
});
