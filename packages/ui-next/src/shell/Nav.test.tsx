import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import { setAssistantEnabled, setClusterAssistant } from "../lib/assistant";
import userEvent from "@testing-library/user-event";
import type { ClusterContext, CrdRef } from "@srelens/core";
import { Nav } from "./Nav";
import { currentWorkspace, openTab, setState } from "../lib/tabsStore";
import { defaultState } from "../lib/tabs";
import { pinContextKey } from "../lib/clusters";
import { loadExpanded, resetView, setLink } from "../lib/workspace";
import { clearResourceCache } from "../lib/cachedResource";

// The CRD list is the one thing here that talks to a cluster. Mocked at the
// module boundary — partially, so `RESOURCE_LABELS` and the rest of core stay
// real and the tree is labelled the way the app labels it.
const { listCrds, countResources, extensionState } = vi.hoisted(() => ({
  listCrds: vi.fn(),
  countResources: vi.fn(),
  extensionState: { data: undefined as any },
}));
vi.mock("../extensions/Extensions", () => ({ useExtensions: () => extensionState }));
vi.mock("@srelens/core", async (orig) => ({
  ...(await orig<typeof import("@srelens/core")>()),
  listCrds,
  countResources,
}));

const ctx = (name: string): ClusterContext => ({
  name,
  stableId: `id:${name}`,
  key: `id:${name}`,
  cluster: name,
  server: "https://example",
  isCurrent: false,
  sourceFile: "/home/dana/.kube/config",
  authKind: "client certificate",
});

const PROD = ctx("prod-eu");

const CERTS: CrdRef = {
  name: "certificates.cert-manager.io",
  group: "cert-manager.io",
  version: "v1",
  kind: "Certificate",
  plural: "certificates",
  namespaced: true,
};

beforeEach(() => {
  setState(defaultState([PROD]));
  localStorage.clear();
  resetView();
  vi.clearAllMocks();
  extensionState.data = undefined;
  listCrds.mockResolvedValue({ crds: [] });
  countResources.mockResolvedValue({ counts: [] });
  clearResourceCache();
});

/** The backend counting every kind asked for: `table[kind]`, or 2. */
function counting(table: Record<string, number | null>) {
  countResources.mockImplementation(async (_context: string, kinds: { kind: string }[]) => ({
    counts: kinds.map((k) => ({ kind: k.kind, group: "", count: k.kind in table ? table[k.kind] : 2 })),
  }));
}

describe("Nav counts (#402)", () => {
  it("shows a kind's count at the end of its row", async () => {
    counting({ Pod: 38 });
    render(<Nav contexts={[PROD]} />);

    await userEvent.click(screen.getByRole("treeitem", { name: "Workloads" }));
    const pods = await screen.findByRole("treeitem", { name: /^Pods/ });
    await waitFor(() => expect(pods.querySelector(".tree-count")?.textContent).toBe("38"));
  });

  /** A refused list and an empty cluster are the same picture and opposite facts. */
  it("a refused kind shows no count, never 0", async () => {
    counting({ Deployment: null });
    render(<Nav contexts={[PROD]} />);

    await userEvent.click(screen.getByRole("treeitem", { name: "Workloads" }));
    const pods = await screen.findByRole("treeitem", { name: /^Pods/ });
    await waitFor(() => expect(pods.querySelector(".tree-count")?.textContent).toBe("2"));
    const deployments = screen.getByRole("treeitem", { name: /^Deployments/ });
    expect(deployments.querySelector(".tree-count")).toBeNull();
    // Port forwards' 0 is an answer (no tunnels open); a kind's would be a guess.
    const zeros = [...document.querySelectorAll('[role="treeitem"][aria-level="2"] .tree-count')].filter((c) => c.textContent === "0");
    expect(zeros).toHaveLength(0);
  });

  it("counts the cluster band's kinds without a fold being opened", async () => {
    counting({ Node: 3 });
    render(<Nav contexts={[PROD]} />);

    const nodes = screen.getByRole("treeitem", { name: /^Nodes/ });
    await waitFor(() => expect(nodes.querySelector(".tree-count")?.textContent).toBe("3"));
  });

  it("a paused cluster shows no counts and asks for none", async () => {
    counting({});
    const paused = defaultState([PROD]);
    paused.workspaces[0].pausedClusters = [PROD.stableId];
    setState(paused);
    render(<Nav contexts={[PROD]} />);

    await userEvent.click(screen.getByRole("treeitem", { name: "Workloads" }));
    await screen.findByRole("treeitem", { name: "Pods" });
    await new Promise((r) => setTimeout(r, 20));
    expect(countResources).not.toHaveBeenCalled();
    expect(document.querySelector(".tree-count")).toBeNull();
  });
});

const tabFor = (route: string) => currentWorkspace().tabs.find((t) => t.route === route);

describe("Nav", () => {
  it("keeps a tab per kind, so clicking four leaves four", async () => {
    // The property, not the flag. Under the preview pattern each click
    // replaced the last, so comparing four kinds left one tab — which is the
    // opposite of what a tab strip is for.
    render(<Nav contexts={[PROD]} />);

    for (const group of ["Workloads", "Network"]) {
      await userEvent.click(screen.getByRole("treeitem", { name: group }));
    }
    for (const kind of ["Pods", "Deployments", "Services", "Nodes"]) {
      await userEvent.click(await screen.findByRole("treeitem", { name: kind }));
    }

    const routes = currentWorkspace().tabs.map((t) => t.route);
    expect(routes).toContain("/k/pods");
    expect(routes).toContain("/k/deployments");
    expect(routes).toContain("/k/services");
    expect(routes).toContain("/k/nodes");
  });

  it("lists a built-in kind and opens it in a tab of its own", async () => {
    render(<Nav contexts={[PROD]} />);

    await userEvent.click(screen.getByRole("treeitem", { name: "Workloads" }));
    await userEvent.click(await screen.findByRole("treeitem", { name: "Pods" }));

    const tab = tabFor("/k/pods");
    // Not a preview: a second kind must not replace the first.
    expect(tab?.preview).toBeFalsy();
    expect(tab?.sub).toBe("prod-eu");
    expect(currentWorkspace().activeId).toBe(tab?.id);
  });

  it("says so when no cluster is in focus", () => {
    setState(defaultState([]));
    render(<Nav contexts={[]} />);

    expect(screen.getByText("No cluster selected")).toBeTruthy();
    expect(screen.queryByRole("tree")).toBeNull();
  });

  it("shows a discovered CRD under Custom resources, by API group", async () => {
    listCrds.mockResolvedValue({ crds: [CERTS] });
    render(<Nav contexts={[PROD]} />);

    // Both folds start shut: a cluster with a few operators would otherwise
    // bury the built-in kinds under a few hundred custom ones.
    await userEvent.click(await screen.findByRole("treeitem", { name: "Custom resources" }));
    await userEvent.click(await screen.findByRole("treeitem", { name: "cert-manager.io" }));

    expect(await screen.findByRole("treeitem", { name: "Certificate" })).toBeTruthy();
    expect(listCrds).toHaveBeenCalledWith("prod-eu");
  });

  it("opens a tool screen from the last band", async () => {
    render(<Nav contexts={[PROD]} />);

    await userEvent.click(await screen.findByRole("treeitem", { name: "Incidents" }));

    expect(tabFor("/incidents")?.preview).toBeFalsy();
  });

  it("lists Agent only while the AI Assistant is on for the cluster (#968)", async () => {
    const view = render(<Nav contexts={[PROD]} />);
    expect(await screen.findByRole("treeitem", { name: "Agent" })).toBeDefined();

    act(() => { setClusterAssistant(PROD.stableId, false); });
    expect(screen.queryByRole("treeitem", { name: "Agent" })).toBeNull();
    expect(screen.getByRole("treeitem", { name: "Topology" })).toBeDefined();

    act(() => {
      setClusterAssistant(PROD.stableId, true);
      setAssistantEnabled(false);
    });
    view.rerender(<Nav contexts={[PROD]} />);
    expect(screen.queryByRole("treeitem", { name: "Agent" })).toBeNull();
  });

  it("names the cluster and how it is linked", async () => {
    setLink(PROD.stableId, "connected");
    render(<Nav contexts={[PROD]} />);

    expect(await screen.findByText("prod-eu")).toBeTruthy();
    expect(screen.getByText("Connected")).toBeTruthy();
  });

  it("marks the node whose route the active tab is on", async () => {
    openTab("/k/deployments", { clusterName: PROD.name });
    render(<Nav contexts={[PROD]} />);

    await userEvent.click(screen.getByRole("treeitem", { name: "Workloads" }));
    const row = await screen.findByRole("treeitem", { name: "Deployments" });
    expect(row.getAttribute("aria-selected")).toBe("true");
    expect((await screen.findByRole("treeitem", { name: "Pods" })).getAttribute("aria-selected")).toBe("false");
  });

  it("opens no tab for a group", async () => {
    render(<Nav contexts={[PROD]} />);
    const before = currentWorkspace().tabs.length;

    await userEvent.click(await screen.findByRole("treeitem", { name: "Workloads" }));

    expect(currentWorkspace().tabs).toHaveLength(before);
  });

  it("filters the tree by the sidebar's search box", async () => {
    render(<Nav contexts={[PROD]} />);
    await screen.findByRole("treeitem", { name: "Workloads" });

    await userEvent.type(screen.getByRole("searchbox", { name: "Filter resources" }), "secre");

    expect(screen.getByRole("treeitem", { name: "Secrets" })).toBeTruthy();
    expect(screen.queryByRole("treeitem", { name: "Pods" })).toBeNull();
  });

  it("keeps the whole tree when CRD discovery fails, and retries from inside Custom resources", async () => {
    listCrds.mockResolvedValue({ error: "crds forbidden" });
    render(<Nav contexts={[PROD]} />);

    // The built-ins are not RBAC-gated the way CRD discovery is: an ordinary
    // user who cannot list CRDs must still get Pods and the rest of the tree.
    await userEvent.click(screen.getByRole("treeitem", { name: "Workloads" }));
    expect(await screen.findByRole("treeitem", { name: "Pods" })).toBeTruthy();

    await userEvent.click(await screen.findByRole("treeitem", { name: "Custom resources" }));
    const retry = await screen.findByRole("treeitem", { name: "Custom resources unavailable — retry" });

    const before = currentWorkspace().tabs.length;
    await userEvent.click(retry);

    expect(listCrds).toHaveBeenCalledTimes(2);
    expect(currentWorkspace().tabs).toHaveLength(before);
  });

  it("asks the new cluster for its CRDs when the cluster changes", async () => {
    const other = ctx("staging");
    const { rerender } = render(<Nav contexts={[PROD, other]} />);
    await screen.findByRole("treeitem", { name: "Workloads" });

    setState(defaultState([other]));
    rerender(<Nav contexts={[PROD, other]} />);

    await vi.waitFor(() => expect(listCrds).toHaveBeenCalledWith("staging"));
  });

  it("starts every group collapsed for a cluster without saved preferences", () => {
    render(<Nav contexts={[PROD]} />);
    const groups = screen.getAllByRole("treeitem").filter((row) => row.hasAttribute("aria-expanded"));
    expect(groups.length).toBeGreaterThan(0);
    for (const row of groups) expect(row.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("treeitem", { name: "Pods" })).toBeNull();
  });

  it("restores each cluster's groups after switching, renaming, and restarting", async () => {
    const other = { ...ctx("prod-eu"), stableId: "another-context" };
    const first = render(<Nav contexts={[PROD, other]} />);
    await userEvent.click(screen.getByRole("treeitem", { name: "Workloads" }));
    expect(screen.getByRole("treeitem", { name: "Pods" })).toBeTruthy();

    setState(defaultState([other]));
    first.rerender(<Nav contexts={[PROD, other]} />);
    expect(screen.queryByRole("treeitem", { name: "Pods" })).toBeNull();
    await userEvent.click(screen.getByRole("treeitem", { name: "Network" }));
    first.unmount();

    resetView();
    loadExpanded();
    const renamed = { ...PROD, name: "renamed-prod" };
    setState(defaultState([renamed]));
    const restarted = render(<Nav contexts={[renamed, other]} />);
    expect(screen.getByRole("treeitem", { name: "Pods" })).toBeTruthy();
    expect(screen.queryByRole("treeitem", { name: "Services" })).toBeNull();

    setState(defaultState([other]));
    restarted.rerender(<Nav contexts={[renamed, other]} />);
    expect(screen.queryByRole("treeitem", { name: "Pods" })).toBeNull();
    expect(screen.getByRole("treeitem", { name: "Services" })).toBeTruthy();
  });

  it("keeps every group shut after closing the last one and restarting", async () => {
    const { unmount } = render(<Nav contexts={[PROD]} />);
    await userEvent.click(screen.getByRole("treeitem", { name: "Workloads" }));
    await userEvent.click(screen.getByRole("treeitem", { name: "Workloads" }));
    unmount();
    resetView();
    loadExpanded();
    render(<Nav contexts={[PROD]} />);
    expect(screen.queryByRole("treeitem", { name: "Pods" })).toBeNull();
    expect(screen.getByRole("treeitem", { name: "Workloads" }).getAttribute("aria-expanded")).toBe("false");
  });
});

it("groups app pages under their display name", async () => {
  extensionState.data = { plugins: [
    { enabled: true, manifest: { capabilities: [], id: "org.srelens.flux", name: "Flux", contributions: { pages: [
      { id: "kustomizations", title: "Kustomizations" },
      { id: "repositories", title: "Git repositories", group: "Sources" },
    ] } } },
  ] };
  render(<Nav contexts={[PROD]} />);
  const fluxNode = await screen.findByRole("treeitem", { name: "Flux" });
  // After the built-ins, as in Lens: the cluster's own kinds come first.
  expect(screen.getByRole("treeitem",{name:"Custom resources"}).compareDocumentPosition(fluxNode) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  // No package, so no logo but initials: nothing is chosen by the app's ID (#562).
  expect(fluxNode.querySelector("[data-extension-logo]")?.getAttribute("data-extension-logo")).toBe("initials");
  await userEvent.click(fluxNode);
  await userEvent.click(await screen.findByRole("treeitem", { name: "Kustomizations" }));
  expect(tabFor("/extension-contexts/id%3Aprod-eu/org.srelens.flux/kustomizations/")?.sub).toBe("prod-eu");
  expect(screen.queryByText("org.srelens.flux")).toBeNull();
  await userEvent.click(screen.getByRole("treeitem", { name: "Sources" }));
  await userEvent.click(screen.getByRole("treeitem", { name: "Git repositories" }));
  expect(tabFor("/extension-contexts/id%3Aprod-eu/org.srelens.flux/repositories/")?.sub).toBe("prod-eu");
});

const packageIcon = `data:image/svg+xml;base64,${btoa("<svg xmlns=\"http://www.w3.org/2000/svg\"/>")}`;
it("draws an installed package's logo on its app in the sidebar (#562)", async () => {
  extensionState.data = { plugins: [
    { enabled: true, icon: packageIcon, manifest: { capabilities: [], id: "org.example.packaged", name: "Packaged", contributions: { pages: [
      { id: "applications", title: "Applications" },
    ] } } },
  ] };
  render(<Nav contexts={[PROD]} />);
  // One page: the app is the row, its logo in the same 13px box as every icon (#1001).
  const app = await screen.findByRole("treeitem", { name: "Packaged" });
  expect(app.getAttribute("aria-expanded")).toBeNull();
  expect(app.querySelector("[data-extension-logo]")?.getAttribute("data-extension-logo")).toBe("package");
  expect(app.querySelector("[data-extension-logo]")?.getAttribute("width")).toBe("13");
  expect(app.querySelector("image")?.getAttribute("href")).toBe(packageIcon);
});

describe("Gateway API (#1089)", () => {
  const GATEWAYS: CrdRef = {
    name: "gateways.gateway.networking.k8s.io",
    group: "gateway.networking.k8s.io",
    version: "v1",
    kind: "Gateway",
    plural: "gateways",
    namespaced: true,
  };

  it("lists the served kinds in a group of their own, and not under Custom resources", async () => {
    listCrds.mockResolvedValue({ crds: [GATEWAYS, CERTS] });
    render(<Nav contexts={[PROD]} />);

    await userEvent.click(await screen.findByRole("treeitem", { name: "Gateway API" }));
    await userEvent.click(await screen.findByRole("treeitem", { name: /^Gateways/ }));
    expect(currentWorkspace().tabs.at(-1)?.route).toBe("/k/gateways.gateway.networking.k8s.io");

    await userEvent.click(screen.getByRole("treeitem", { name: "Custom resources" }));
    expect(await screen.findByRole("treeitem", { name: "cert-manager.io" })).toBeTruthy();
    expect(screen.queryByRole("treeitem", { name: "gateway.networking.k8s.io" })).toBeNull();
  });

  it("has no such group on a cluster without the CRDs", async () => {
    listCrds.mockResolvedValue({ crds: [CERTS] });
    render(<Nav contexts={[PROD]} />);
    await userEvent.click(screen.getByRole("treeitem", { name: "Custom resources" }));
    await screen.findByRole("treeitem", { name: "cert-manager.io" });
    expect(screen.queryByRole("treeitem", { name: "Gateway API" })).toBeNull();
  });

  it("has no such group when discovery fails", async () => {
    listCrds.mockResolvedValue({ error: "forbidden" });
    render(<Nav contexts={[PROD]} />);
    await waitFor(() => expect(listCrds).toHaveBeenCalled());
    expect(screen.queryByRole("treeitem", { name: "Gateway API" })).toBeNull();
    expect(screen.getByRole("treeitem", { name: "Network" })).toBeTruthy();
  });
});

describe("two contexts that share a stable ID (#695)", () => {
  // `/kube/a` declaring `b#c` and `/kube/a#b` declaring `c` share `/kube/a#b#c` (#623);
  // a window opened for one of them pins its key.
  const first = { ...ctx("b#c"), stableId: "/kube/a#b#c", key: "/kube/a#b%23c" };
  const second = { ...ctx("c"), stableId: "/kube/a#b#c", key: "/kube/a%23b#c" };
  const flux = { enabled: true, manifest: { capabilities: [], id: "org.srelens.flux", name: "Flux", contributions: { pages: [
    { id: "kustomizations", title: "Kustomizations" },
  ] } } };
  beforeEach(() => setState(defaultState([first, second])));
  afterEach(() => pinContextKey(null));

  it("opens each one's app page in a tab of its own", async () => {
    extensionState.data = { plugins: [flux] };
    // One page, so Flux is the row that opens it.
    const open = async () => {
      await userEvent.click(await screen.findByRole("treeitem", { name: "Flux" }));
    };
    pinContextKey(first.key);
    const mounted = render(<Nav contexts={[first, second]} />);
    await open();
    mounted.unmount();
    pinContextKey(second.key);
    render(<Nav contexts={[first, second]} />);
    await open();
    expect(tabFor("/extension-contexts/%2Fkube%2Fa%23b%2523c/org.srelens.flux/kustomizations/")?.sub).toBe("b#c");
    expect(tabFor("/extension-contexts/%2Fkube%2Fa%2523b%23c/org.srelens.flux/kustomizations/")?.sub).toBe("c");
  });

  it("offers an app limited to one of them on that one only", () => {
    extensionState.data = { plugins: [{ ...flux, contexts: [second.key] }] };
    pinContextKey(first.key);
    const mounted = render(<Nav contexts={[first, second]} />);
    expect(screen.queryByRole("treeitem", { name: "Flux" })).toBeNull();
    pinContextKey(second.key);
    mounted.rerender(<Nav contexts={[first, second]} />);
    expect(screen.getByRole("treeitem", { name: "Flux" })).toBeTruthy();
  });
});

/** #1001: three bands, and where you are even with every group shut. */
describe("Nav arrangement", () => {
  it("draws the cluster, its resources, then apps and tools, with a rule between each", async () => {
    extensionState.data = { plugins: [
      { enabled: true, manifest: { capabilities: [], id: "org.srelens.flux", name: "Flux", contributions: { pages: [
        { id: "kustomizations", title: "Kustomizations" },
        { id: "helmreleases", title: "Helm releases" },
      ] } } },
    ] };
    render(<Nav contexts={[PROD]} />);
    await screen.findByRole("treeitem", { name: "Flux" });

    const tree = screen.getByRole("tree", { name: "Cluster resources" });
    const sequence = [...tree.querySelectorAll(":scope > li")].map((li) =>
      li.getAttribute("data-slot") === "band-rule" ? "—" : li.querySelector(".truncate")?.textContent);
    expect(sequence).toEqual([
      "Overview", "Problems", "Nodes", "Namespaces", "Events",
      "—",
      "Workloads", "Config", "Network", "Storage", "Access control", "Custom resources",
      "—",
      "Flux", "Helm releases", "Port forwards", "Topology", "Access explorer", "Incidents", "Agent",
    ]);
    expect(screen.queryByRole("treeitem", { name: "Home" })).toBeNull();
  });

  it("marks the closed group that holds the open page, and leaves it closed", () => {
    openTab("/k/pods", { clusterName: PROD.name });
    render(<Nav contexts={[PROD]} />);

    const workloads = screen.getByRole("treeitem", { name: "Workloads" });
    expect(workloads.getAttribute("aria-current")).toBe("location");
    expect(workloads.getAttribute("aria-expanded")).toBe("false");
    expect(screen.getByRole("treeitem", { name: "Config" }).getAttribute("aria-current")).toBeNull();
  });
});

// #1024: a page reading a CRD this cluster doesn't serve is not offered. With
// one page left the app is a row of its own, with both a group of two.
describe("app pages on a cluster without their CRDs", () => {
  const certManager = { enabled: true, manifest: { id: "org.example.certs", name: "Cert manager", capabilities: [
    { name: "certs", target: "k8s.listCustomResource", arguments: { group: "cert-manager.io", version: "v1", plural: "certificates", kind: "Certificate", namespaced: true } },
    { name: "pods", target: "k8s.listPods", arguments: {} },
  ], contributions: { pages: [
    { id: "certs", title: "Certs", capability: "certs" },
    { id: "pods", title: "Issuer pods", capability: "pods" },
  ] } } };
  const pages = async () => {
    await screen.findByRole("treeitem", { name: "Cert manager" });
    await waitFor(() => expect(listCrds).toHaveBeenCalled());
    await act(async () => {});
    // A row of its own has no fold.
    return screen.getByRole("treeitem", { name: "Cert manager" }).hasAttribute("aria-expanded") ? 2 : 1;
  };
  beforeEach(() => { extensionState.data = { plugins: [certManager] }; });

  it("leaves out the page whose CRD is missing", async () => {
    render(<Nav contexts={[PROD]} />);
    expect(await pages()).toBe(1);
  });
  it("offers it once the cluster serves the CRD", async () => {
    listCrds.mockResolvedValue({ crds: [{ ...CERTS, versions: ["v1"] }] });
    render(<Nav contexts={[PROD]} />);
    expect(await pages()).toBe(2);
  });
  it("asks again when the window gets focus, so an operator installed since shows its page", async () => {
    render(<Nav contexts={[PROD]} />);
    expect(await pages()).toBe(1);
    listCrds.mockResolvedValue({ crds: [{ ...CERTS, versions: ["v1"] }] });
    act(() => { window.dispatchEvent(new Event("focus")); });
    await waitFor(() => expect(screen.getByRole("treeitem", { name: "Cert manager" }).hasAttribute("aria-expanded")).toBe(true));
    expect(listCrds).toHaveBeenCalledTimes(2);
  });
  it("offers every page when discovery fails", async () => {
    listCrds.mockResolvedValue({ error: "crds forbidden" });
    render(<Nav contexts={[PROD]} />);
    expect(await pages()).toBe(2);
  });
  it("offers every page on a paused cluster, which is not asked", async () => {
    const paused = defaultState([PROD]);
    paused.workspaces[0].pausedClusters = [PROD.stableId];
    setState(paused);
    render(<Nav contexts={[PROD]} />);
    const row = await screen.findByRole("treeitem", { name: "Cert manager" });
    await act(async () => {});
    expect(row.getAttribute("aria-expanded")).toBe("false");
    expect(listCrds).not.toHaveBeenCalled();
  });
  it("holds a CRD's page back until discovery answers, rather than drawing a row that may vanish", async () => {
    listCrds.mockReturnValue(new Promise(() => {}));
    render(<Nav contexts={[PROD]} />);
    expect(await pages()).toBe(1);
  });
});
