import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor, within, type RenderOptions } from "@testing-library/react";
import { render as renderBare } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement, ReactNode } from "react";
import type { CrdRef, K8sObject, NodeMetric, PodMetric } from "@srelens/core";
import type { KindDescriptor, ListRow } from "../../lib/kinds/types";

// The reads behind the tab: the object itself, the pod usage its CPU and
// Memory tiles show, and the two pane fetches it inherits from the shared
// pane machinery.
const { getObject, getManifest, getSecret, updateConfigData, saveOrDownload, listEvents, listCrds, nodeMetrics, podMetrics, podsForSelector, podsOnNode, cordonNode } = vi.hoisted(() => ({
  getSecret: vi.fn(async (): Promise<{ data?: Record<string, string>; yaml?: string; error?: string }> => ({ data: {} })),
  updateConfigData: vi.fn(async (): Promise<{ error?: string }> => ({})),
  saveOrDownload: vi.fn(async () => {}),
  cordonNode: vi.fn(async (): Promise<{ ok?: boolean; error?: string }> => ({ ok: true })),
  getObject: vi.fn(async (): Promise<{ object?: K8sObject; error?: string }> => ({})),
  getManifest: vi.fn(async (): Promise<{ yaml?: string; error?: string }> => ({ yaml: "" })),
  listEvents: vi.fn(async () => ({ events: [] })),
  listCrds: vi.fn(async (): Promise<{ crds?: CrdRef[]; error?: string }> => ({ crds: [] })),
  podMetrics: vi.fn(async (): Promise<{ metrics?: PodMetric[]; error?: string }> => ({ metrics: [] })),
  nodeMetrics: vi.fn(async (): Promise<{ metrics?: NodeMetric[]; error?: string }> => ({ metrics: [] })),
  podsForSelector: vi.fn(async () => ({ pods: [] })),
  podsOnNode: vi.fn(async () => ({ pods: [] })),
}));

vi.mock("@srelens/core", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@srelens/core")>()),
  getObject,
  getManifest,
  getSecret,
  updateConfigData,
  listEvents,
  listCrds,
  nodeMetrics,
  podMetrics,
  podsForSelector,
  podsOnNode,
  cordonNode,
  // The web server's answer for a user with no apps (#515): the app slot stays empty.
  listExtensions: async () => ({ schemaVersion: 1, nextRevision: 1, plugins: [] }),
}));

const { descriptorFor } = vi.hoisted(() => ({
  descriptorFor: vi.fn((_slug: string): KindDescriptor<ListRow> | undefined => undefined),
}));

vi.mock("../../lib/kinds/descriptors", () => ({ descriptorFor }));
vi.mock("../../lib/saveOrDownload", () => ({ saveOrDownload }));
vi.mock("../../extensions/ExtensionPanelSlot", () => ({
  ExtensionPanelSlot: ({resource}:{resource:K8sObject}) => <section className="section" data-testid="extension-panel-slot">{resource.kind} app panels</section>,
}));
vi.mock("../../extensions/ExtensionRelatedSlot", () => ({
  ExtensionRelatedSlot: ({context,resource}:{context:string;resource:K8sObject}) => <section className="section" data-testid="extension-related-slot">{resource.kind} related on {context}</section>,
}));
vi.mock("../../extensions/ExtensionProviderSlot", () => ({
  ExtensionProviderSlot: ({context,resource}:{context:string;resource:K8sObject}) => <section className="section" data-testid="extension-provider-slot">{resource.kind} metrics and traces on {context}</section>,
}));

import { ConsoleProvider } from "../../console";
import { loadSectionFolds, setSectionOpen } from "../../lib/sectionFolds";
import { __resetUsageHistoryForTests, nodeUsageKey, recordNodeUsage, recordUsage, usageHistory } from "../../lib/usageHistory";
import { detailFacts } from "./detailData";
import { ResourceTabView } from "./ResourceTabView";

function Wrapper({ children }: { children: ReactNode }) {
  return <ConsoleProvider>{children}</ConsoleProvider>;
}

function render_(ui: ReactElement, options?: Omit<RenderOptions, "wrapper">) {
  return renderBare(ui, { wrapper: Wrapper, ...options });
}

const DAY_MS = 24 * 60 * 60 * 1000;
const daysAgo = (days: number) => new Date(Date.now() - days * DAY_MS).toISOString();

/** The mock's own subject: a healthy Pod with two containers. */
const POD: K8sObject = {
  kind: "Pod",
  apiVersion: "v1",
  metadata: {
    name: "cart-session-store-1",
    namespace: "checkout",
    creationTimestamp: daysAgo(211),
    labels: { app: "cart-session-store" },
    annotations: { "srelens.io/last-applied-by": "dana@acme.io" },
  },
  spec: {
    nodeName: "eu-w4-c3-standard-a3",
    serviceAccountName: "cart-session-store",
    containers: [
      {
        name: "app",
        image: "redis:7.4-alpine",
        ports: [{ containerPort: 8080 }, { containerPort: 9090 }],
        resources: { requests: { cpu: "250m", memory: "512Mi" }, limits: { cpu: "2", memory: "1Gi" } },
        readinessProbe: { httpGet: { path: "/healthz", port: 8080 }, periodSeconds: 5 },
      },
      {
        name: "otel-sidecar",
        image: "otel/opentelemetry-collector:0.112.0",
        ports: [{ containerPort: 4317 }],
        resources: { requests: { cpu: "50m", memory: "96Mi" }, limits: { cpu: "200m", memory: "256Mi" } },
      },
    ],
  },
  status: {
    phase: "Running",
    podIP: "10.44.21.4",
    qosClass: "Burstable",
    containerStatuses: [
      { name: "app", ready: true, restartCount: 0, state: { running: { startedAt: daysAgo(1) } } },
      { name: "otel-sidecar", ready: true, restartCount: 0, state: { running: { startedAt: daysAgo(1) } } },
    ],
  },
};

/** A kind `resourceStatusLine` has no verdict for, and which has no containers. */
const CONFIGMAP: K8sObject = {
  kind: "ConfigMap",
  apiVersion: "v1",
  metadata: { name: "cm-1", namespace: "default", creationTimestamp: daysAgo(30) },
};

function podDescriptor(overrides: Partial<KindDescriptor<ListRow>> = {}): KindDescriptor<ListRow> {
  return {
    k8sKind: "Pod",
    columns: [],
    source: "watch",
    scope: "namespaced",
    actions: { logs: true, shell: true, forward: true, evict: true },
    panes: { containers: true },
    ...overrides,
  };
}

/** One metric tile, read the way the design draws it: label, figure, caption. */
function tiles() {
  return Array.from(document.querySelectorAll<HTMLElement>("[data-slot='metric-strip'] .stat")).map((tile) => ({
    label: tile.querySelector(".eyebrow")?.textContent ?? "",
    value: tile.querySelector(".stat-value")?.textContent ?? "",
    caption: tile.querySelector(".num")?.textContent ?? "",
  }));
}

const tabNames = () => screen.getAllByRole("tab").map((t) => t.textContent);

async function openPod(props: Partial<{ kind: string; namespace: string | null; name: string }> = {}) {
  const view = render_(
    <ResourceTabView
      context="prod-eu"
      kind={props.kind ?? "Pod"}
      namespace={props.namespace === undefined ? "checkout" : props.namespace}
      name={props.name ?? "cart-session-store-1"}
    />,
  );
  await waitFor(() => expect(document.querySelector(".pane-body")?.textContent).not.toMatch(/^Loading /));
  return view;
}

/**
 * Open a titled block, the way a reader does. Every one of them opens shut on
 * a first visit — the reader asked for that — so a test reading what is inside
 * one asks for it first.
 */
async function expand(name: string) {
  await userEvent.click(screen.getByRole("button", { name }));
}

describe("ResourceTabView — the full tab the design draws", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    getObject.mockResolvedValue({ object: POD });
    getManifest.mockResolvedValue({ yaml: "kind: Pod\n" });
    listEvents.mockResolvedValue({ events: [] });
    listCrds.mockResolvedValue({ crds: [] });
    podMetrics.mockResolvedValue({ metrics: [] });
    // The usage history outlives a render, as it outlives a screen.
    __resetUsageHistoryForTests();
    podsForSelector.mockResolvedValue({ pods: [] });
    descriptorFor.mockReturnValue(podDescriptor());
    // The fold memory is a module-level store, so a block one test opens
    // would still be open in the next one.
    localStorage.clear();
    loadSectionFolds();
  });

  it("heads a custom resource's first pane Overview, opened from a route with no group (#919)", async () => {
    listCrds.mockResolvedValue({
      crds: [{ name: "widgets.example.com", group: "example.com", version: "v1", kind: "Widget", plural: "widgets", namespaced: true }],
    });
    getObject.mockResolvedValue({ object: { kind: "Widget", metadata: { name: "w-1", namespace: "default" } } });
    descriptorFor.mockReturnValue(undefined);
    await openPod({ kind: "Widget", namespace: "default", name: "w-1" });
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["Overview", "Events", "YAML"]);
  });

  it("reads no pod usage for a custom kind that happens to be called Pod (#919)", async () => {
    listCrds.mockResolvedValue({
      crds: [{ name: "pods.acme.io", group: "acme.io", version: "v1", kind: "Pod", plural: "pods", namespaced: true }],
    });
    getObject.mockResolvedValue({ object: { kind: "Pod", metadata: { name: "p-1", namespace: "default" } } });
    descriptorFor.mockReturnValue(undefined);
    render_(<ResourceTabView context="prod-eu" kind="Pod" group="acme.io" namespace="default" name="p-1" />);
    await waitFor(() => expect(getObject).toHaveBeenCalled());
    await waitFor(() => expect(document.querySelector(".pane-body")?.textContent).not.toMatch(/^Loading /));
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["Overview", "Events", "YAML"]);
    // The built-in pod of the same name's usage is not this resource's.
    expect(podMetrics).not.toHaveBeenCalled();
  });

  it("puts a TLS Secret's Download menu in the header, beside its other actions (#1128)", async () => {
    getObject.mockResolvedValue({
      object: { kind: "Secret", apiVersion: "v1", type: "kubernetes.io/tls", metadata: { name: "web-tls", namespace: "default" }, data: { "tls.crt": "", "tls.key": "" } },
    });
    render_(<ResourceTabView context="prod-eu" kind="Secret" namespace="default" name="web-tls" />);
    expect(await screen.findByRole("button", { name: "Download" })).toBeDefined();
  });

  it("offers no Download for a custom resource whose kind is Secret, and reads no Secret for it", async () => {
    listCrds.mockResolvedValue({
      crds: [{ name: "secrets.acme.io", group: "acme.io", version: "v1", kind: "Secret", plural: "secrets", namespaced: true }],
    });
    getObject.mockResolvedValue({
      object: { kind: "Secret", apiVersion: "acme.io/v1", type: "kubernetes.io/tls", metadata: { name: "web-tls", namespace: "default" } },
    });
    getSecret.mockClear();
    render_(<ResourceTabView context="prod-eu" kind="Secret" group="acme.io" namespace="default" name="web-tls" />);
    await waitFor(() => expect(getObject).toHaveBeenCalled());
    await screen.findByRole("button", { name: /^Edit/ });
    expect(screen.queryByRole("button", { name: "Download" })).toBeNull();
    // The core Secret of the same name is another object, with its own key.
    expect(getSecret).not.toHaveBeenCalled();
  });

  describe("a Secret's other surfaces follow its newest read (#1128)", () => {
    const pem = (body: string) => `-----BEGIN CERTIFICATE-----\n${btoa(body)}\n-----END CERTIFICATE-----\n`;
    const tabTo = (name: string) => userEvent.click(screen.getByRole("tab", { name }));

    it("shows the saved value in YAML after an inline edit", async () => {
      getObject.mockResolvedValue({
        object: { kind: "Secret", apiVersion: "v1", type: "Opaque", metadata: { name: "s-1", namespace: "default" }, data: { token: "" } },
      });
      getSecret.mockResolvedValue({ data: { token: btoa("old-value") }, yaml: "token: old-value" });
      render_(<ResourceTabView context="prod-eu" kind="Secret" namespace="default" name="s-1" />);
      await screen.findByRole("heading", { level: 1, name: "s-1" });
      await tabTo("YAML");
      await screen.findByText(/old-value/);
      await tabTo("Overview");
      await waitFor(() => expect((screen.getByRole("button", { name: "Reveal" }) as HTMLButtonElement).disabled).toBe(false));
      await userEvent.click(screen.getByRole("button", { name: "Reveal" }));
      await userEvent.click(screen.getByRole("button", { name: "Edit token" }));
      getSecret.mockResolvedValue({ data: { token: btoa("new-value") }, yaml: "token: new-value" });
      await userEvent.click(screen.getByRole("button", { name: "Save" }));
      await waitFor(() => expect(screen.queryByRole("textbox", { name: "Value for token" })).toBeNull());
      await tabTo("YAML");
      expect(await screen.findByText(/new-value/)).toBeDefined();
    });

    it("downloads the certificate Overview read last, not the one the header first read", async () => {
      getObject.mockResolvedValue({
        object: { kind: "Secret", apiVersion: "v1", type: "kubernetes.io/tls", metadata: { name: "web-tls", namespace: "default" }, data: { "tls.crt": "" } },
      });
      getSecret.mockResolvedValue({ data: { "tls.crt": btoa(pem("first")) } });
      render_(<ResourceTabView context="prod-eu" kind="Secret" namespace="default" name="web-tls" />);
      const trigger = await screen.findByRole("button", { name: "Download" });
      await waitFor(() => expect(trigger.hasAttribute("disabled")).toBe(false));
      await tabTo("Events");
      getSecret.mockResolvedValue({ data: { "tls.crt": btoa(pem("rotated")) } });
      await tabTo("Overview");
      await waitFor(() => expect(getSecret).toHaveBeenCalledTimes(2));
      await userEvent.click(screen.getByRole("button", { name: "Download" }));
      await userEvent.click(await screen.findByRole("button", { name: "Download certificate (.crt)" }));
      expect(saveOrDownload).toHaveBeenCalledWith("web-tls.crt", pem("rotated"));
    });
  });

  it("draws no Download for a kind that has nothing to download", async () => {
    getObject.mockResolvedValue({ object: CONFIGMAP });
    render_(<ResourceTabView context="prod-eu" kind="ConfigMap" namespace="default" name="cm-1" />);
    await screen.findByRole("heading", { level: 1, name: "cm-1" });
    expect(screen.queryByRole("button", { name: "Download" })).toBeNull();
  });

  describe("the breadcrumb header", () => {
    it("heads the page with the name, then cluster / namespace / kind", async () => {
      await openPod();
      // The name is the page's heading, not a pane's: this IS the tab.
      expect(screen.getByRole("heading", { level: 1, name: "cart-session-store-1" })).toBeDefined();
      const crumb = screen.getByRole("navigation", { name: "Breadcrumb" });
      expect(Array.from(crumb.querySelectorAll("li")).map((li) => li.textContent?.replace("/", ""))).toEqual([
        "prod-eu",
        "checkout",
        "Pod",
      ]);
    });

    it("drops the namespace from the trail for a cluster-scoped subject", async () => {
      getObject.mockResolvedValue({
        object: { kind: "Node", apiVersion: "v1", metadata: { name: "worker-1" } },
      });
      descriptorFor.mockReturnValue(podDescriptor({ k8sKind: "Node", panes: {} }));
      await openPod({ kind: "Node", namespace: null, name: "worker-1" });
      const crumb = screen.getByRole("navigation", { name: "Breadcrumb" });
      expect(Array.from(crumb.querySelectorAll("li")).map((li) => li.textContent?.replace("/", ""))).toEqual([
        "prod-eu",
        "Node",
      ]);
    });

    it("places a Node's scheduled pods before the Labels/Annotations pair", async () => {
      getObject.mockResolvedValue({
        object: {
          kind: "Node",
          apiVersion: "v1",
          metadata: { name: "worker-1", labels: { zone: "east" }, annotations: { owner: "sre" } },
        },
      });
      podsOnNode.mockResolvedValue({ pods: [] });
      descriptorFor.mockReturnValue(podDescriptor({ k8sKind: "Node", panes: {} }));
      setSectionOpen("Node", "Pods", true);
      await openPod({ kind: "Node", namespace: null, name: "worker-1" });

      const pair = document.querySelector<HTMLElement>('[data-slot="metadata-pair"]')!;
      const pods = (await screen.findByRole("heading", { level: 3, name: "Pods (0)" })).closest("section")!;
      expect(pair.compareDocumentPosition(pods) & Node.DOCUMENT_POSITION_PRECEDING).not.toBe(0);
    });

    it.each([
      ["while the read is out", () => new Promise<never>(() => {}), /^Loading Pod checkout\/cart-session-store-1/],
      ["after it failed", async () => ({ error: "the cluster went away" }), /^Could not load Pod checkout\/cart-session-store-1/],
    ])("keeps the name and the trail %s", async (_, read, pane) => {
      getObject.mockImplementation(read);
      render_(<ResourceTabView context="prod-eu" kind="Pod" namespace="checkout" name="cart-session-store-1" />);
      await waitFor(() => expect(document.querySelector(".pane-body")?.textContent).toMatch(pane));
      expect(screen.getByRole("heading", { level: 1, name: "cart-session-store-1" })).toBeDefined();
      expect(screen.getByRole("button", { name: "Copy name cart-session-store-1" })).toBeDefined();
      expect(screen.getByRole("navigation", { name: "Breadcrumb" }).textContent).toContain("checkout");
      expect(tiles()).toEqual([]);
    });

    it("offers Retry on a read that failed, and draws the page when it lands", async () => {
      getObject.mockResolvedValue({ error: "the cluster went away" });
      await openPod();
      getObject.mockResolvedValue({ object: POD });
      await userEvent.click(screen.getByRole("button", { name: "Retry" }));
      await waitFor(() => expect(document.querySelector("[data-slot='fact-grid']")).not.toBeNull());
      expect(getObject).toHaveBeenCalledTimes(2);
    });

    it("rules the header, the tab strip and the figures at the sections' weight", async () => {
      await openPod();
      const frame = document.querySelector("[data-slot='resource-tab']")!;
      const rows = [frame.querySelector("header")!, frame.querySelector(".utabs")!.parentElement!, frame.querySelector("[data-slot='metric-strip']")!];
      for (const row of rows) {
        expect(row.className).toContain("border-b border-rule-strong");
        expect(row.className).not.toContain("rule-b");
      }
    });

    it("offers the name to copy, directly after the heading, in the row that reveals it (#827)", async () => {
      await openPod();
      const heading = screen.getByRole("heading", { level: 1, name: "cart-session-store-1" });
      const copy = screen.getByRole("button", { name: "Copy name cart-session-store-1" });

      // After the name, not somewhere else in the header.
      expect(heading.nextElementSibling?.contains(copy)).toBe(true);
      // `.name-row` is what the stylesheet shows the control on hover and
      // focus of; outside one it would never appear.
      expect(copy.closest(".name-action")).not.toBeNull();
      expect(copy.closest(".name-row")?.contains(heading)).toBe(true);
    });

    it("puts the actions in the header row, not in a footer bar", async () => {
      await openPod();
      const header = document.querySelector("header")!;
      // The actions, and not the copy control that sits beside the name: that
      // one acts on the heading, and is not part of this row (#827).
      const words = Array.from(header.querySelectorAll("button"))
        .filter((b) => !b.closest('[data-slot="tab-name-action"]'))
        .map((b) => b.textContent);
      // The design's row: Ask first, then the kind's own, then the overflow.
      expect(words[0]).toBe("Ask");
      expect(words).toContain("Logs");
      expect(words).toContain("Shell");
      expect(words).toContain("Edit");
      expect(document.querySelector("footer")).toBeNull();
    });

    it("re-reads the node after a cordon made from the header, so the action becomes Uncordon (PR #831 review)", async () => {
      // The page reads its subject once. Cordoned from here, the node went on
      // being offered Cordon until the reader reopened the page.
      const node = (unschedulable: boolean) => ({
        object: {
          kind: "Node",
          apiVersion: "v1",
          metadata: { name: "worker-1" },
          spec: unschedulable ? { unschedulable } : {},
        },
      });
      const header = () => document.querySelector("header")!;
      const headerWords = () => Array.from(header().querySelectorAll("button")).map((b) => b.textContent);
      descriptorFor.mockReturnValue(
        podDescriptor({ k8sKind: "Node", panes: {}, actions: { cordon: true, drain: true } }),
      );
      getObject.mockResolvedValue(node(false));
      await openPod({ kind: "Node", namespace: null, name: "worker-1" });
      expect(headerWords()).toContain("Cordon");

      // What the cluster answers once the write has landed.
      getObject.mockResolvedValue(node(true));
      const readsBefore = getObject.mock.calls.length;
      await userEvent.click(within(header()).getByRole("button", { name: "Cordon" }));
      await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Cordon" }));

      await waitFor(() => expect(cordonNode).toHaveBeenCalledWith("prod-eu", "worker-1", true));
      await waitFor(() => expect(headerWords()).toContain("Uncordon"));
      expect(headerWords()).not.toContain("Cordon");
      expect(getObject.mock.calls.length).toBe(readsBefore + 1);
      // And the page was never taken away to do it: its tabs are still there.
      expect(screen.getAllByRole("tab").length).toBeGreaterThan(0);
    });

    it("offers a node Cordon and Drain in the header row, and Uncordon once it is cordoned (#820)", async () => {
      const node = (unschedulable: boolean) => ({
        object: {
          kind: "Node",
          apiVersion: "v1",
          metadata: { name: "worker-1" },
          spec: unschedulable ? { unschedulable } : {},
        },
      });
      const headerWords = () =>
        Array.from(document.querySelector("header")!.querySelectorAll("button")).map((b) => b.textContent);
      descriptorFor.mockReturnValue(
        podDescriptor({ k8sKind: "Node", panes: {}, actions: { cordon: true, drain: true } }),
      );

      getObject.mockResolvedValue(node(false));
      const view = await openPod({ kind: "Node", namespace: null, name: "worker-1" });
      expect(headerWords()).toContain("Cordon");
      expect(headerWords()).toContain("Drain");
      expect(headerWords()).not.toContain("Uncordon");
      view.unmount();

      // The pane's own `spec.unschedulable`, not a default: a cordoned node
      // offered Cordon again is an action that does nothing.
      getObject.mockResolvedValue(node(true));
      await openPod({ kind: "Node", namespace: null, name: "worker-1" });
      expect(headerWords()).toContain("Uncordon");
      expect(headerWords()).not.toContain("Cordon");
    });
  });

  describe("the tab strip", () => {
    it("reads Overview, Events then YAML, and shows only the panes that exist", async () => {
      await openPod();
      // Relations, Drill and Metrics are deferred and have no body; the strip
      // names a pane only when there is something behind it.
      expect(tabNames()).toEqual(["Overview", "Events", "YAML"]);
    });

    it("puts a kind's own panes after Overview, with YAML still last", async () => {
      descriptorFor.mockReturnValue(podDescriptor({ panes: { containers: true, metrics: true } }));
      await openPod();
      expect(tabNames()).toEqual(["Overview", "Metrics", "Events", "YAML"]);
    });

    it("keeps Containers off the strip — its table is inline on Overview", async () => {
      await openPod();
      expect(screen.queryByRole("tab", { name: "Containers" })).toBeNull();
    });

    it("rules the active tab rather than filling it", async () => {
      await openPod();
      expect(document.querySelector(".utabs")).toBeTruthy();
    });
  });

  describe("the metric strip", () => {
    it("reads the ready figure, restarts and age off the object", async () => {
      podMetrics.mockResolvedValue({
        metrics: [{ name: "cart-session-store-1", cpuMillicores: 101, memoryMiB: 962 }] as PodMetric[],
      });
      await openPod();
      await waitFor(() => expect(tiles().length).toBe(5));
      const strip = tiles();
      expect(strip.map((t) => t.label)).toEqual(["Ready", "Restarts", "CPU", "Memory", "Age"]);
      expect(strip[0].value).toBe("2/2 ready");
      // The caption is core's own verdict, never a phrase paired with a tone
      // here — that pairing has been found and removed six times on this
      // branch.
      expect(strip[0].caption).toBe("Running");
      expect(strip[1].value).toBe("0");
      expect(strip[1].caption).toBe("none");
      expect(strip[4].value).toBe("211d");
    });

    it("shows the usage the metrics server reports, against the pod's limits, with a graph of each (#1074)", async () => {
      podMetrics.mockResolvedValue({
        metrics: [{ name: "cart-session-store-1", cpuMillicores: 101, memoryMiB: 962 }] as PodMetric[],
      });
      await openPod();
      await waitFor(() => expect(tiles()[2].value).not.toBe("—"));
      const strip = tiles();
      expect(strip[2].value).toBe("101m");
      // 101m of 2 + 0.2 cores, and 962 Mi of 1 Gi + 256 Mi: both containers set
      // both limits, so the pod has a whole ceiling for each.
      expect(strip[2].caption).toBe("5% of limit");
      expect(strip[3].caption).toBe("75% of limit");
      const graphs = Array.from(document.querySelectorAll("[data-slot='metric-strip'] .stat svg"));
      expect(graphs.map((g) => g.getAttribute("aria-label"))).toEqual(["CPU", "Memory"]);
    });

    it("shows a node's usage against what it can allocate, with a graph of the hour held (#154)", async () => {
      const now = Date.now();
      recordNodeUsage("prod-eu", [{ name: "worker-1", cpuMillicores: 400, memoryMiB: 2048 }], now - 40 * 60_000);
      nodeMetrics.mockResolvedValue({ metrics: [{ name: "worker-1", cpuMillicores: 1000, memoryMiB: 6144 }] });
      getObject.mockResolvedValue({
        object: { kind: "Node", apiVersion: "v1", metadata: { name: "worker-1" }, status: { allocatable: { cpu: "4", memory: "8Gi" } } } as K8sObject,
      });
      descriptorFor.mockReturnValue(podDescriptor({ k8sKind: "Node", panes: {} }));
      await openPod({ kind: "Node", namespace: null, name: "worker-1" });
      await waitFor(() => expect(tiles().find((t) => t.label === "CPU")?.value).toBe("1 core"));
      expect(tiles().find((t) => t.label === "CPU")?.caption).toBe("25% of allocatable");
      expect(tiles().find((t) => t.label === "Memory")).toMatchObject({ value: "6.0 Gi", caption: "75% of allocatable" });
      expect(screen.getByRole("img", { name: "CPU over the last 40 minutes" })).toBeDefined();
      expect(podMetrics).not.toHaveBeenCalled();
    });

    it.each([
      ["Node", null, "worker-1", nodeMetrics, "worker-1"],
      ["Pod", "checkout", "cart-session-store-1", podMetrics, "checkout/cart-session-store-1"],
    ] as const)("does not put a slow read of a %s over one another screen has made since", async (kind, namespace, name, metrics, key) => {
      let answer!: (value: { metrics: never[] }) => void;
      metrics.mockReturnValue(new Promise((resolve) => (answer = resolve)) as never);
      if (kind === "Node") {
        getObject.mockResolvedValue({ object: { kind, apiVersion: "v1", metadata: { name }, status: {} } as K8sObject });
        descriptorFor.mockReturnValue(podDescriptor({ k8sKind: kind, panes: {} }));
      }
      await openPod({ kind, namespace, name });
      await waitFor(() => expect(metrics).toHaveBeenCalled());
      await new Promise((resolve) => setTimeout(resolve, 5));
      const usageKey = kind === "Node" ? nodeUsageKey(key) : key;
      recordUsage("prod-eu", [{ key: usageKey, cpu: 200, memory: 1 }]);
      answer({ metrics: [{ name, namespace, cpuMillicores: 100, memoryMiB: 1 }] as never[] });
      await waitFor(() => expect(tiles().some((t) => t.label === "CPU")).toBe(true));
      expect(usageHistory("prod-eu", usageKey).map((s) => s.cpu)).toEqual([200]);
    });

    it("omits the usage tiles rather than drawing em dashes when nothing reports any", async () => {
      // A cluster with no metrics-server costs the reader two tiles, not the
      // page — the same best-effort treatment the related-pods table gives
      // this very call.
      await openPod();
      expect(tiles().map((t) => t.label)).toEqual(["Ready", "Restarts", "Age"]);
    });

    it("draws only the tiles a kind actually has", async () => {
      getObject.mockResolvedValue({ object: CONFIGMAP });
      descriptorFor.mockReturnValue(podDescriptor({ k8sKind: "ConfigMap", panes: {} }));
      await openPod({ kind: "ConfigMap", namespace: "default", name: "cm-1" });
      // A ConfigMap has no health, no containers and no usage — one tile, not
      // four em dashes pretending to be figures.
      expect(tiles().map((t) => t.label)).toEqual(["Age"]);
    });

    it.each([
      ["a Node", "Node", null, "worker-1", { kind: "Node", apiVersion: "v1", metadata: { name: "worker-1" }, status: { conditions: [{ type: "Ready", status: "True" }] } }, "Ready"],
      ["a CronJob", "CronJob", "default", "nightly", { kind: "CronJob", apiVersion: "batch/v1", metadata: { name: "nightly", namespace: "default" }, spec: {} }, "Active"],
      ["a Pod the kubelet has not reported", "Pod", "checkout", "just-made", { kind: "Pod", apiVersion: "v1", metadata: { name: "just-made", namespace: "checkout" }, status: { phase: "Pending" } }, "Pending"],
    ])("says the verdict of %s, which has no ready figure to hang it on", async (_, kind, namespace, name, object, word) => {
      getObject.mockResolvedValue({ object: object as K8sObject });
      descriptorFor.mockReturnValue(podDescriptor({ k8sKind: kind, panes: {} }));
      await openPod({ kind, namespace, name });
      expect(tiles().find((tile) => tile.label === "Status")?.value).toBe(word);
    });

    it("does not ask the metrics server about a kind that has no pod usage", async () => {
      getObject.mockResolvedValue({ object: CONFIGMAP });
      descriptorFor.mockReturnValue(podDescriptor({ k8sKind: "ConfigMap", panes: {} }));
      await openPod({ kind: "ConfigMap", namespace: "default", name: "cm-1" });
      expect(podMetrics).not.toHaveBeenCalled();
    });
  });

  describe("Overview", () => {
    it("places declared app panels after the host's Overview sections", async () => {
      await openPod();
      const slot = screen.getByTestId("extension-panel-slot");
      expect(slot.textContent).toBe("Pod app panels");
      const facts = document.querySelector("[data-slot='fact-grid']")!;
      expect(facts.compareDocumentPosition(slot) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    });
    it("places app metrics and traces after the host's Overview sections (#569)", async () => {
      await openPod();
      const slot = screen.getByTestId("extension-provider-slot");
      expect(slot.textContent).toContain("Pod metrics and traces on");
      const facts = document.querySelector("[data-slot='fact-grid']")!;
      expect(facts.compareDocumentPosition(slot) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    });
    it("places the Related section after the host's Overview sections (#545)", async () => {
      await openPod();
      const related = screen.getByTestId("extension-related-slot");
      expect(related.textContent).toBe("Pod related on prod-eu");
      const facts = document.querySelector("[data-slot='fact-grid']")!;
      expect(facts.compareDocumentPosition(related) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    });
    it("lays the facts out as three columns of label-above-value, in a grid of its own", async () => {
      await openPod();
      // THIS SCREEN'S grid, built here — not the peek's rows restyled from
      // above, which is what `FactGrid` did. The rows say so themselves:
      // `stacked` is the form a row takes, so the label sits over the value
      // and the pair is ruled off beneath.
      const grid = document.querySelector<HTMLElement>("[data-slot='fact-grid']")!;
      expect(grid).toBeTruthy();
      expect(grid.className).toContain("grid-cols-3");
      const rows = [...grid.querySelectorAll<HTMLElement>(".kv")];
      expect(rows.length).toBeGreaterThan(0);
      expect(rows.every((row) => row.dataset.stacked === "true")).toBe(true);
      // The very facts the peek reads down a column — one derivation, two
      // layouts.
      expect(within(grid).getByText("QoS class")).toBeDefined();
      expect(within(grid).getByText("Burstable")).toBeDefined();
    });

    it("draws every fact it was handed, bar what the strip above it says", async () => {
      await openPod();
      // EQUALS the derived list, in its order. A screen that filtered three
      // facts out of the list it shares with the peek would pass every other
      // assertion in this file, and the two screens would silently disagree
      // about what a pod is — the drift the retired both-hosts comparison
      // used to catch, caught here without either screen's markup standing in
      // for the other's.
      const derived = detailFacts({ kind: "Pod", object: POD }).map((f) => f.label);
      expect(derived).toContain("Created");
      expect(derived).toContain("Restarts");
      const drawn = [...document.querySelectorAll("[data-slot='fact-grid'] .kv-k")].map(
        (el) => el.textContent ?? "",
      );
      expect(drawn).toEqual(derived.filter((label) => label !== "Created" && label !== "Restarts"));
    });

    it("drops a custom resource's Age column, which the strip already says", async () => {
      listCrds.mockResolvedValue({
        crds: [{
          name: "widgets.example.com", group: "example.com", version: "v1", kind: "Widget", plural: "widgets", namespaced: true,
          printerColumns: [{ name: "Age", type: "date", jsonPath: ".metadata.creationTimestamp" }, { name: "Phase", type: "string", jsonPath: ".status.phase" }],
        }],
      });
      getObject.mockResolvedValue({
        object: { kind: "Widget", metadata: { name: "w-1", namespace: "default", creationTimestamp: daysAgo(3) }, status: { phase: "Up" } },
      });
      descriptorFor.mockReturnValue(undefined);
      await openPod({ kind: "Widget", namespace: "default", name: "w-1" });
      expect([...document.querySelectorAll("[data-slot='fact-grid'] .kv-k")].map((el) => el.textContent)).toEqual(["Phase"]);
    });

    it("keeps an operator's column named like a tile, which reads another field", async () => {
      listCrds.mockResolvedValue({
        crds: [{
          name: "widgets.example.com", group: "example.com", version: "v1", kind: "Widget", plural: "widgets", namespaced: true,
          printerColumns: [{ name: "Created", type: "string", jsonPath: ".status.createdAt" }, { name: "Restarts", type: "string", jsonPath: ".status.restarts" }],
        }],
      });
      getObject.mockResolvedValue({
        object: {
          kind: "Widget",
          metadata: { name: "w-1", namespace: "default", creationTimestamp: daysAgo(3) },
          status: { createdAt: "upstream-2024", restarts: "upstream-7", containerStatuses: [{ name: "c", restartCount: 1 }] },
        },
      });
      descriptorFor.mockReturnValue(undefined);
      await openPod({ kind: "Widget", namespace: "default", name: "w-1" });
      const rows = [...document.querySelectorAll("[data-slot='fact-grid'] .kv")].map((el) => el.textContent);
      // Two rows, so the generated Created is still the Age tile's alone.
      expect(rows).toEqual(["Createdupstream-2024", "Restartsupstream-7"]);
    });

    it("draws no fact of the peek's own form, so nothing here is the peek's markup", async () => {
      await openPod();
      const grid = document.querySelector<HTMLElement>("[data-slot='fact-grid']")!;
      // Every row in the grid is this screen's form. A row here in the peek's
      // form would mean the tab was showing something the peek built.
      expect(grid.querySelectorAll(".kv:not([data-stacked])")).toHaveLength(0);
    });

    it("puts the containers table on Overview, with the design's columns", async () => {
      await openPod();
      await expand("Containers");
      // Scoped by the block's own heading: `Table` names no table, and the
      // Overview holds more than one.
      const block = screen
        .getByRole("heading", { name: "Containers" })
        .closest("section.section") as HTMLElement;
      const table = within(block).getByRole("table");
      expect(Array.from(table.querySelectorAll("thead th")).map((th) => th.textContent?.trim())).toEqual([
        "Name",
        "Image",
        "Ports",
        "Requests",
        "Limits",
        "Probe",
        "State",
        // Beyond the design's seven: why the previous run ended (#1112).
        "Last exit",
      ]);
      const rows = Array.from(table.querySelectorAll("tbody tr.tbl-row"));
      expect(rows.length).toBe(2);
      const cells = Array.from(rows[0].querySelectorAll("td")).map((td) => td.textContent);
      expect(cells[0]).toBe("app");
      expect(cells[1]).toBe("redis:7.4-alpine");
      expect(cells[3]).toBe("250m · 512Mi");
      expect(cells[4]).toBe("2 · 1Gi");
      // The state word and its tone are `containerStateText`'s, the one rule
      // every container state in srelens is read through.
      expect(cells[6]).toContain("running");
    });

    it("compensates by hand for the one hairline it breaks on purpose", async () => {
      await openPod();
      const body = document.querySelector<HTMLElement>(".pane-body")!;
      // Every block of Overview is a `.section` sibling of every other, which
      // is what `.section + .section` draws the hairlines between — with one
      // exception, and the exception is the point: Labels and Annotations read
      // side by side here, so neither can be the other's adjacent sibling and
      // the rule between them would run down the middle of the row instead of
      // across it.
      const breaks = [...body.children].filter((el) => !el.matches("section.section"));
      expect(breaks.map((el) => el.getAttribute("data-slot"))).toEqual(["metadata-pair"]);

      // Which means this block owes the run the two rules it took away, drawn
      // by hand: one above the row, where the sibling rule would have drawn
      // against the block before it, and one down the middle, between the two
      // columns. The peek needs neither and has neither — it stacks them.
      // Both at the sibling rule's own weight, --rule-strong (#1001), or the
      // two hand-drawn rules are the only faint dividers in the tab.
      const pair = breaks[0];
      expect(pair.className).toContain("border-t border-rule-strong");
      expect([...pair.children].map((column) => column.className)).toEqual(["", "border-l border-rule-strong"]);
    });

    it("reads Labels and Annotations side by side", async () => {
      await openPod();
      const pair = document.querySelector<HTMLElement>("[data-slot='metadata-pair']")!;
      expect(pair).toBeTruthy();
      expect(pair.className).toContain("grid-cols-2");
      expect(within(pair).getByRole("heading", { name: "Labels" })).toBeDefined();
      expect(within(pair).getByRole("heading", { name: "Annotations" })).toBeDefined();
      // Two columns, so neither is the other's `.section` sibling — an
      // adjacent-sibling rule would draw a hairline down the middle of a row.
      expect(pair.querySelectorAll(":scope > .section").length).toBe(0);
    });
  });

  describe("what it shares with the peek", () => {
    it("reads the subject once, however many panes are opened", async () => {
      await openPod();
      expect(getObject).toHaveBeenCalledTimes(1);
      expect(getObject).toHaveBeenCalledWith("prod-eu", "Pod", "checkout", "cart-session-store-1");
    });

    it("fetches a pane's own data only once that pane is opened", async () => {
      const view = await openPod();
      expect(getManifest).not.toHaveBeenCalled();
      await view.rerender(
        <ResourceTabView context="prod-eu" kind="Pod" namespace="checkout" name="cart-session-store-1" />,
      );
      expect(getManifest).not.toHaveBeenCalled();
    });

    it("opens every titled block shut, here as in the peek", async () => {
      await openPod();
      for (const name of ["Containers", "Labels", "Annotations"]) {
        expect(screen.getByRole("button", { name }).getAttribute("aria-expanded")).toBe("false");
      }
      // The lead fact grid has no heading, so it has no control and stays
      // open — a tab that opened showing nothing at all is hostile.
      expect(screen.getByText("Burstable")).toBeDefined();
    });

    it("reads the same memory the peek writes, since a block is the same block in both", async () => {
      // The two hosts lay a subject out differently and remember it once. The
      // memory is per KIND, so this is what a reader who opened Annotations
      // on some other Pod sees here.
      setSectionOpen("Pod", "Annotations", true);
      await openPod();
      expect(screen.getByRole("button", { name: "Annotations" }).getAttribute("aria-expanded")).toBe("true");
      expect(screen.getByText("dana@acme.io")).toBeDefined();
      expect(screen.getByRole("button", { name: "Labels" }).getAttribute("aria-expanded")).toBe("false");
    });
  });
});
