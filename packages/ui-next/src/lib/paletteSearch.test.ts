import { beforeEach, describe, expect, it, vi } from "vitest";
import { K8S_KIND, type CrdRef } from "@srelens/core";
import { indexCluster, MAX_OBJECTS, objectCommands, screenCommands } from "./paletteSearch";

const { listResource, listCrds } = vi.hoisted(() => ({ listResource: vi.fn(), listCrds: vi.fn() }));
vi.mock("@srelens/core", async (orig) => ({ ...(await orig<typeof import("@srelens/core")>()), listResource, listCrds }));

const CERT: CrdRef = {
  name: "certificates.cert-manager.io", group: "cert-manager.io", version: "v1",
  kind: "Certificate", plural: "certificates", namespaced: true,
} as CrdRef;

const openTab = vi.fn();
const deps = { context: "prod-eu", openTab };
const screens = (query: string, crds: CrdRef[] = [], agent = true) => screenCommands({ ...deps, crds, agent }, query);
const labels = (cs: readonly { label: string }[]) => cs.map((c) => c.label);

beforeEach(() => {
  openTab.mockReset();
  listResource.mockReset().mockResolvedValue({ items: [] });
  listCrds.mockReset().mockResolvedValue({ crds: [] });
});

describe("screenCommands", () => {
  it("opens a kind's list on the cluster in focus", () => {
    screens("deployments")[0].run();
    expect(openTab).toHaveBeenCalledWith("/k/deployments", { clusterName: "prod-eu" });
  });

  it("finds the screens the sidebar lists, not only kinds", () => {
    screens("problems")[0].run();
    expect(openTab).toHaveBeenCalledWith("/problems", { clusterName: "prod-eu" });
  });

  it("opens Settings with no cluster on its tab", () => {
    screens("settings")[0].run();
    expect(openTab).toHaveBeenCalledWith("/settings", undefined);
  });

  it("puts the kind a short name or singular stands for first", () => {
    // Alphabetically "Pod disruption budgets" comes before "Pods".
    expect(labels(screens("pod"))[0]).toBe("Pods");
    expect(labels(screens("svc"))[0]).toBe("Services");
  });

  it("ranks a label that starts with the query over one that contains it", () => {
    const found = labels(screens("role"));
    expect(found.indexOf("Roles")).toBeLessThan(found.indexOf("Cluster roles"));
  });

  it("offers a discovered custom resource, naming its group", () => {
    const [found] = screens("certif", [CERT]);
    expect(found).toMatchObject({ label: "Certificate", hint: "cert-manager.io" });
    found.run();
    expect(openTab).toHaveBeenCalledWith("/k/certificates.cert-manager.io", { clusterName: "prod-eu" });
  });

  it("offers nothing until something is typed, so a bare slash stays the short command list", () => {
    expect(screens(" ")).toEqual([]);
  });

  it("does not offer the Agent where the assistant is off", () => {
    expect(labels(screens("agent"))).toContain("Agent");
    expect(labels(screens("agent", [], false))).not.toContain("Agent");
  });
});

describe("objectCommands", () => {
  const objects = [
    { kind: "deployments" as const, namespace: "shop", name: "my-nginx" },
    { kind: "pods" as const, namespace: "shop", name: "nginx-1" },
    { kind: "services" as const, namespace: "shop", name: "nginx" },
    { kind: "nodes" as const, namespace: "", name: "worker-1" },
    { kind: "daemonsets" as const, namespace: "kube-system", name: "node-exporter" },
  ];
  const find = (query: string) => objectCommands(deps, objects, query);

  it("finds objects of any kind by name, prefix matches first", () => {
    expect(labels(find("nginx").commands)).toEqual(["nginx", "nginx-1", "my-nginx"]);
  });

  it("opens the object it names, on the cluster it was found on", () => {
    const [service] = find("nginx").commands;
    expect(service.hint).toBe("Service · shop");
    service.run();
    expect(openTab).toHaveBeenCalledWith("/k/prod-eu/Service/shop/nginx", { clusterName: "prod-eu" });
  });

  it("opens a cluster-scoped object with no namespace", () => {
    const [node] = find("worker").commands;
    expect(node.hint).toBe("Node");
    node.run();
    expect(openTab).toHaveBeenCalledWith("/k/prod-eu/Node/-/worker-1", { clusterName: "prod-eu" });
  });

  it("narrows to a kind named before the name", () => {
    expect(labels(find("po nginx").commands)).toEqual(["nginx-1"]);
    expect(labels(find("deployment nginx").commands)).toEqual(["my-nginx"]);
  });

  it("still searches names when the only word is also a kind", () => {
    expect(labels(find("node").commands)).toEqual(["node-exporter"]);
  });

  it("caps the list and says how many it left out", () => {
    const many = Array.from({ length: MAX_OBJECTS + 7 }, (_, i) => ({ kind: "pods" as const, namespace: "a", name: `web-${i}` }));
    const found = objectCommands(deps, many, "web");
    expect(found.commands).toHaveLength(MAX_OBJECTS);
    expect(found.more).toBe(7);
  });
});

describe("with no cluster in focus", () => {
  it("offers only the screens that need none", () => {
    const labels = (query: string) => screenCommands({ ...deps, context: "", crds: [], agent: true }, query).map((c) => c.label);
    expect(labels("settings")).toEqual(["Settings"]);
    expect(labels("home")).toEqual(["Home"]);
    expect(labels("pods")).toEqual([]);
  });
});

describe("indexCluster", () => {
  it("keeps what could be listed, and names what could not", async () => {
    listResource.mockImplementation(async (_c: string, kind: string) =>
      kind === "Secret" ? { error: "forbidden" } : kind === "Pod" ? { items: [{ name: "web", namespace: "a", age: "1d" }] } : { items: [] });
    listCrds.mockResolvedValue({ error: "forbidden" });
    const index = await indexCluster("prod-eu", []);
    expect(index.objects).toEqual([{ kind: "pods", namespace: "a", name: "web" }]);
    expect(index.failed).toEqual([{ label: "Secrets", error: "forbidden" }, { label: "Custom resources", error: "forbidden" }]);
    expect(index.crds).toEqual([]);
  });

  it("falls back to the chosen namespaces where the whole cluster may not be listed", async () => {
    listResource.mockImplementation(async (_c: string, kind: string, ns: string) =>
      ns === "" ? { error: "forbidden" } : { items: kind === K8S_KIND.pods ? [{ name: `web-${ns}`, namespace: ns, age: "1d" }] : [] });
    const index = await indexCluster("prod-eu", ["a", "b"]);
    expect(index.objects.map((o) => o.name)).toEqual(["web-a", "web-b"]);
    expect(index.failed).toEqual([]);
  });
});
