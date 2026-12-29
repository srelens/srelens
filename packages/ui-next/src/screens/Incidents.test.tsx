import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { SELECTS_NOTHING, describeError, type ClusterContext, type WorkloadChange } from "@srelens/core";

const context: ClusterContext = {
  stableId: "prod-id",
  key: "prod-key",
  name: "prod",
  cluster: "prod",
  server: "https://prod.example",
  isCurrent: false,
  sourceFile: "/mock/config",
  authKind: "client certificate",
};

const mocks = vi.hoisted(() => ({
  activeContext: vi.fn(),
  listChanges: vi.fn(),
  isContextPaused: vi.fn(),
  openTab: vi.fn(),
  useTabs: vi.fn(),
  namespaces: vi.fn(),
  namespaceOptions: vi.fn(),
}));

vi.mock("../lib/clusters", async (original) => ({
  ...(await original<typeof import("../lib/clusters")>()),
  getKubeconfigFiles: () => [],
  useActiveContext: mocks.activeContext,
}));
vi.mock("@srelens/core", async (original) => ({
  ...(await original<typeof import("@srelens/core")>()),
  listChanges: mocks.listChanges,
}));
vi.mock("../lib/pausedContext", async (original) => ({
  ...(await original<typeof import("../lib/pausedContext")>()),
  isContextPaused: mocks.isContextPaused,
}));
vi.mock("../lib/tabsStore", async (original) => ({
  ...(await original<typeof import("../lib/tabsStore")>()),
  openTab: mocks.openTab,
  useTabs: mocks.useTabs,
}));
vi.mock("@srelens/core/react", async (original) => ({
  ...(await original<typeof import("@srelens/core/react")>()),
  useNamespaceOptions: mocks.namespaceOptions,
}));
vi.mock("../lib/workspace", async (original) => ({
  ...(await original<typeof import("../lib/workspace")>()),
  useNamespaces: mocks.namespaces,
  useFallbackNamespace: () => undefined,
}));
vi.mock("./collections/NamespaceScope", () => ({
  NamespaceScopePicker: () => <button type="button">All namespaces</button>,
  CollectionScopeNotice: () => null,
}));

import { clearResourceCache } from "../lib/cachedResource";
import { detailRoute } from "../lib/detailRoute";
import { logsRoute } from "./Logs";
import { Incidents } from "./Incidents";

const change = (appName: string, over: Partial<WorkloadChange> = {}): WorkloadChange => ({
  appName,
  kind: "Deployment",
  namespace: "payments",
  incidentStatus: "healthy",
  failureDetail: "",
  gitops: null,
  gitopsUnresolved: null,
  localCause: null,
  errorLogSnippet: null,
  errorLogPod: null,
  changeKind: "rollout",
  changedAge: "5m",
  changeDetail: null,
  deployedAge: "5m",
  imageDiff: "web:1 → web:2",
  desiredReplicas: 1,
  readyReplicas: 1,
  configChanges: [],
  ...over,
});

const crashing = change("ledger", {
  incidentStatus: "crashLoop",
  failureDetail: "worker terminated with Exit Code 1",
  errorLogSnippet: ["starting", "ERROR: no DATABASE_URL"],
  errorLogPod: "ledger-abc",
  readyReplicas: 0,
});

function answer(deployments: WorkloadChange[], over: object = {}) {
  mocks.listChanges.mockResolvedValue({ deployments, omitted: [], argo: { state: "none", error: null }, ...over });
}

beforeEach(() => {
  vi.clearAllMocks();
  clearResourceCache();
  mocks.activeContext.mockReturnValue(context);
  mocks.isContextPaused.mockReturnValue(false);
  mocks.useTabs.mockReturnValue({ workspace: { pausedClusters: [] } });
  mocks.namespaces.mockReturnValue([]);
  mocks.namespaceOptions.mockReturnValue({ namespaces: ["payments"], items: [], complete: true, scope: "all", error: "" });
});

describe("Incidents", () => {
  it("lists failing workloads first, with the cause, the last log line and what changed", async () => {
    answer([change("web"), crashing]);
    render(<Incidents route="/incidents" />);

    const row = (await screen.findByText("ledger")).closest("tr")!;
    expect(within(row).getByText("CrashLoop")).toBeTruthy();
    expect(within(row).getByText("worker terminated with Exit Code 1")).toBeTruthy();
    expect(within(row).getByText("ERROR: no DATABASE_URL")).toBeTruthy();
    expect(within(row).getByText("Rollout 5m ago")).toBeTruthy();
    expect(within(row).getByText("web:1 → web:2")).toBeTruthy();
    expect(within(row).getByText("0/1")).toBeTruthy();
    expect(screen.getByText("1 failing workload")).toBeTruthy();
    expect(row.compareDocumentPosition(screen.getByText("web")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(screen.getByText("Changed, not failing")).toBeTruthy();
  });

  it("says when a failing workload did not change, and names config changes when there are any", async () => {
    answer([
      change("old", { incidentStatus: "oomKilled", changeKind: "failing", deployedAge: "64d" }),
      change("cfg", {
        incidentStatus: "configError",
        configChanges: [{ kind: "ConfigMap", name: "settings", age: "3m" }],
      }),
    ]);
    render(<Incidents route="/incidents" />);

    expect(await screen.findByText("No rollout or scale, last rollout 64d ago")).toBeTruthy();
    expect(screen.getByText(/ConfigMap settings changed 3m ago/)).toBeTruthy();
  });

  it("does not call it scaled when the report names only an event, as for a CronJob that ran", async () => {
    answer([change("cart-sync", { kind: "CronJob", changeKind: "scaled", changedAge: "3m", readyReplicas: 3 })]);
    render(<Incidents route="/incidents" />);
    expect(await screen.findByText("Last event 3m ago")).toBeTruthy();
    expect(screen.queryByText("3/1")).toBeNull();
  });

  it("opens the workload, and the logs of the pod that failed", async () => {
    answer([crashing]);
    render(<Incidents route="/incidents" />);

    await userEvent.click(await screen.findByRole("button", { name: "Follow logs for Pod payments/ledger-abc" }));
    expect(mocks.openTab).toHaveBeenCalledTimes(1);
    expect(mocks.openTab).toHaveBeenLastCalledWith(logsRoute("Pod", "payments", "ledger-abc"), { clusterName: "prod" });
    await userEvent.click(screen.getByRole("button", { name: "Open Deployment payments/ledger" }));
    expect(mocks.openTab).toHaveBeenLastCalledWith(
      detailRoute("Deployment", "payments", "ledger", { cluster: "prod" }),
      { clusterName: "prod" },
    );
  });

  it("asks once, and again only for another period or on Refresh", async () => {
    answer([crashing]);
    render(<Incidents route="/incidents" />);
    await screen.findByText("ledger");
    expect(mocks.listChanges).toHaveBeenCalledTimes(1);
    expect(mocks.listChanges).toHaveBeenLastCalledWith("prod", { since: "1h", namespace: "" });

    await userEvent.click(screen.getByRole("tab", { name: "24 hours" }));
    await waitFor(() => expect(mocks.listChanges).toHaveBeenLastCalledWith("prod", { since: "24h", namespace: "" }));
    await screen.findByText("ledger");
    await userEvent.click(screen.getByRole("button", { name: "Refresh incidents" }));
    await waitFor(() => expect(mocks.listChanges).toHaveBeenCalledTimes(3));
  });

  it("asks for each namespace in scope by name, never for the whole cluster instead", async () => {
    mocks.namespaces.mockReturnValue(["payments"]);
    answer([crashing]);
    const { unmount } = render(<Incidents route="/incidents" />);
    await screen.findByText("ledger");
    expect(mocks.listChanges).toHaveBeenLastCalledWith("prod", { since: "1h", namespace: "payments" });
    unmount();

    mocks.namespaces.mockReturnValue(["payments", "checkout"]);
    mocks.listChanges.mockClear();
    mocks.listChanges.mockImplementation(async (_: string, { namespace }: { namespace: string }) => ({
      deployments: [change(`${namespace}-app`, { namespace })],
      omitted: [],
      argo: { state: namespace === "checkout" ? "partial" : "none", error: null },
    }));
    render(<Incidents route="/incidents" />);
    await screen.findByText("payments-app");
    expect(screen.getByText("checkout-app")).toBeTruthy();
    expect(mocks.listChanges.mock.calls.map((call) => call[1].namespace).sort()).toEqual(["checkout", "payments"]);
    // What one of them could not read is still said.
    expect(screen.getByText(/Argo CD could not be read in full/)).toBeTruthy();
  });

  it("checks a few namespaces at a time, however many are in scope", async () => {
    const many = Array.from({ length: 12 }, (_, i) => `ns-${i}`);
    mocks.namespaces.mockReturnValue(many);
    let running = 0;
    let most = 0;
    mocks.listChanges.mockImplementation(async (_: string, { namespace }: { namespace: string }) => {
      most = Math.max(most, ++running);
      await new Promise((done) => setTimeout(done, 1));
      running--;
      return { deployments: [change(`${namespace}-app`, { namespace })], omitted: [], argo: { state: "none", error: null } };
    });
    render(<Incidents route="/incidents" />);
    expect(await screen.findByText("ns-11-app")).toBeTruthy();
    expect(screen.getAllByText(/^ns-\d+-app$/)).toHaveLength(12);
    expect(most).toBe(3);
  });

  it("starts no more checks once the cluster is disconnected", async () => {
    mocks.namespaces.mockReturnValue(Array.from({ length: 12 }, (_, i) => `ns-${i}`));
    const settle: (() => void)[] = [];
    mocks.listChanges.mockImplementation(() => new Promise((done) => {
      settle.push(() => done({ deployments: [], omitted: [], argo: { state: "none", error: null } }));
    }));
    render(<Incidents route="/incidents" />);
    await waitFor(() => expect(settle).toHaveLength(3));
    mocks.isContextPaused.mockReturnValue(true);
    await act(async () => {
      settle.forEach((done) => done());
      await new Promise((done) => setTimeout(done, 5));
    });
    expect(mocks.listChanges).toHaveBeenCalledTimes(3);
  });

  it("keeps the namespaces it could check when another is refused, and says which was not", async () => {
    mocks.namespaces.mockReturnValue(["payments", "checkout"]);
    mocks.listChanges.mockImplementation(async (_: string, { namespace }: { namespace: string }) => {
      if (namespace === "checkout") throw new Error("deployments.apps is forbidden");
      return { deployments: [crashing], omitted: [], argo: { state: "none", error: null } };
    });
    render(<Incidents route="/incidents" />);
    expect(await screen.findByText("ledger")).toBeTruthy();
    expect(screen.getByText(`checkout: ${describeError("deployments.apps is forbidden").detail}`)).toBeTruthy();
    expect(screen.getByText("At least 1 failing workload")).toBeTruthy();
  });

  it("names the Argo sync behind the rollout, not whatever the app is at now", async () => {
    const app = { appName: "shop", syncRevision: "9999999", rollout: null, rolloutUnmatched: null };
    const sync = { revision: "abc1234def5678", isChart: false, approximate: false };
    answer([
      change("matched", { gitops: { ...app, rollout: sync } }),
      change("chart", { gitops: { ...app, rollout: { revision: "18.3.0-rc.1", isChart: true, approximate: true } } }),
      change("unmatched", { gitops: { ...app, rolloutUnmatched: "every recorded sync is older than the rollout" } }),
      change("unread", { gitopsUnresolved: "Argo CD app billing could not be read" }),
    ]);
    render(<Incidents route="/incidents" />);
    expect(await screen.findByText(/Argo CD shop synced abc1234$/)).toBeTruthy();
    expect(screen.getByText(/Argo CD shop probably synced 18\.3\.0-rc\.1$/)).toBeTruthy();
    expect(screen.getByText(/Argo CD shop: every recorded sync is older than the rollout/)).toBeTruthy();
    expect(screen.getByText(/Argo CD app billing could not be read/)).toBeTruthy();
    expect(screen.queryByText(/9999999/)).toBeNull();
  });

  it("says nothing is failing only when everything was checked", async () => {
    answer([]);
    const { unmount } = render(<Incidents route="/incidents" />);
    expect(await screen.findByText("No failing workloads")).toBeTruthy();
    unmount();
    clearResourceCache();

    answer([], { omitted: [{ kind: "Deployment", reason: "deployments.apps is forbidden" }] });
    render(<Incidents route="/incidents" />);
    expect(await screen.findByText("Not everything could be checked")).toBeTruthy();
    expect(screen.getByText(/Deployment: deployments.apps is forbidden/)).toBeTruthy();
    expect(screen.queryByText("No failing workloads")).toBeNull();
    expect(screen.queryByText("0 failing workloads")).toBeNull();
  });

  it("says when Argo CD could not be read whole, so a missing sync is not taken for none", async () => {
    answer([crashing], { argo: { state: "unavailable", error: "timed out" } });
    render(<Incidents route="/incidents" />);
    expect(await screen.findByText(/Argo CD could not be read in full/)).toBeTruthy();
  });

  it("finds a workload by its cause, its log or what changed", async () => {
    answer([crashing, change("web", { imageDiff: "web:7 → web:8" })]);
    render(<Incidents route="/incidents" />);
    await screen.findByText("ledger");
    const filter = screen.getByRole("searchbox", { name: "Filter incidents" });
    await userEvent.type(filter, "DATABASE_URL");
    expect(screen.getByText("ledger")).toBeTruthy();
    expect(screen.queryByText("web")).toBeNull();
    await userEvent.clear(filter);
    await userEvent.type(filter, "web:8");
    expect(screen.queryByText("ledger")).toBeNull();
    expect(screen.getByText("web")).toBeTruthy();
  });

  it("offers a retry when the check failed", async () => {
    mocks.listChanges.mockRejectedValue(new Error("connection refused"));
    render(<Incidents route="/incidents" />);
    expect(await screen.findByText("Incidents could not be checked")).toBeTruthy();
    answer([crashing]);
    await userEvent.click(screen.getByRole("button", { name: /retry/i }));
    expect(await screen.findByText("ledger")).toBeTruthy();
  });

  it("asks nothing when no namespace is in scope", () => {
    mocks.namespaces.mockReturnValue([...SELECTS_NOTHING]);
    render(<Incidents route="/incidents" />);
    expect(screen.getByText("No namespaces in scope")).toBeTruthy();
    expect(mocks.listChanges).not.toHaveBeenCalled();
  });
});
