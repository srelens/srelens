import { describe, it, expect, vi, beforeEach } from "vitest";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import { getContexts, setContexts } from "../lib/clusters";
import userEvent from "@testing-library/user-event";

// Everything this hook reaches into core for. Mocked so a test can control
// what a write "does" without a real cluster, and can make one fail on
// demand — the dialog's error path is the whole point of half these tests.
type ActionResult = { ok?: boolean; error?: string };

/**
 * The Roll back dialog's revision picker is the kit's `Combobox`, which opens a
 * Radix popover (positioned with a ResizeObserver) over a cmdk list (which
 * scrolls the highlighted row into view). jsdom implements neither, so both are
 * stubbed here, as the kit's own `Combobox.test.tsx` does, rather than
 * globally: a global stub would hide from the next component that it needs one.
 */
if (!("ResizeObserver" in window)) {
  (window as unknown as { ResizeObserver: unknown }).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
}
{
  const proto = window.HTMLElement.prototype as unknown as Record<string, unknown>;
  proto.scrollIntoView ??= () => {};
  proto.hasPointerCapture ??= () => false;
}

/** One `k8s.listReplicaSets` row, as far as the rollback dialog reads it. */
type Revision = {
  name: string;
  revision: string;
  desired: number;
  ready: number;
  current: number;
  age: string;
  images?: string[];
  changeCause?: string;
  currentTemplate?: boolean;
};

const {
  deleteResource,
  scaleResource,
  rolloutRestart,
  rolloutUndo,
  listReplicaSets,
  evictPod,
  debugPod,
  cronjobSetSuspend,
  cronjobTriggerNow,
  getObject,
  cordonNode,
  drainNode,
  isTauri,
  notifySuccess,
  listCrds,
} =
  vi.hoisted(() => ({
    deleteResource: vi.fn(async (): Promise<ActionResult> => ({ ok: true })),
    // A custom kind's Delete looks its CRD up first; none by default.
    listCrds: vi.fn(async (): Promise<{ crds?: CrdRef[]; error?: string }> => ({ crds: [] })),
    scaleResource: vi.fn(async (): Promise<ActionResult> => ({ ok: true })),
    rolloutRestart: vi.fn(async (): Promise<ActionResult> => ({ ok: true })),
    rolloutUndo: vi.fn(async (): Promise<ActionResult> => ({ ok: true })),
    listReplicaSets: vi.fn(async (): Promise<{ replicasets?: Revision[]; error?: string }> => ({ replicasets: [] })),
    evictPod: vi.fn(async (): Promise<ActionResult> => ({ ok: true })),
    debugPod: vi.fn(async (): Promise<{ container?: string; error?: string }> => ({ container: "debugger-1" })),
    cronjobSetSuspend: vi.fn(async (): Promise<ActionResult> => ({ ok: true })),
    cronjobTriggerNow: vi.fn(async (): Promise<{ jobName?: string; error?: string }> => ({
      jobName: "nightly-manual-1",
    })),
    cordonNode: vi.fn(async (): Promise<ActionResult> => ({ ok: true })),
    drainNode: vi.fn(async (): Promise<ActionResult & { evicted?: number; skipped?: number }> => ({
      ok: true,
      evicted: 4,
      skipped: 2,
    })),
    // The browser unless a case says otherwise: the local PTY a node action
    // runs in exists on the desktop only.
    isTauri: vi.fn(() => false),
    notifySuccess: vi.fn(),
    // `Open shell` looks the pod up fresh, off the live cluster, to find out
    // which containers are worth asking about — a list row carries no
    // container names. Real by default (one running "app" container); tests
    // that care about the shape override it per-call.
    getObject: vi.fn(
      async (): Promise<{ object?: { spec: { containers: { name: string }[] } }; error?: string }> => ({
        object: { spec: { containers: [{ name: "app" }] } },
      }),
    ),
  }));

// `Open shell` starts a session in the module-level store rather than
// minting a route — mocked so a test can see exactly what it was asked to
// start, without a real xterm instance or a real PTY behind it.
const startPodSession = vi.hoisted(() => vi.fn(async () => 1));
// A node action on the desktop starts a local one, with its command queued.
const startLocalSession = vi.hoisted(() => vi.fn(async () => 2));
// ...and listens for that session's output to settle. The double hands back
// the listener it was given, so a test can settle the session itself.
const settle = vi.hoisted(() => ({
  listeners: new Map<number, () => void>(),
  release: vi.fn(),
}));
const onSessionSettled = vi.hoisted(() =>
  vi.fn((id: number, listener: () => void) => {
    settle.listeners.set(id, listener);
    return settle.release;
  }),
);
vi.mock("../lib/sessions", () => ({ startPodSession, startLocalSession, onSessionSettled }));

// Direct references, not `(...a) => fn(...a)` wrappers: each mock above is
// typed by its own implementation (zero declared params), and TypeScript
// refuses to spread a variable-length `unknown[]` into a call with no rest
// parameter to receive it. A bare reference is structurally assignable to
// the real (many-parameter) core signature — a mock that ignores its
// arguments is still a valid stand-in for a function that takes some.
// What §A.4's forward dialog reaches for, once `Port forward` opens it rather
// than minting a tab. `toKubectl` and `kindToForwardTarget` stay real.
const forwardCore = vi.hoisted(() => ({
  listNamespaces: vi.fn(async () => ({ namespaces: ["kube-system", "default"] })),
  listServices: vi.fn(async () => ({ services: [] })),
  listPods: vi.fn(async () => ({ pods: [{ name: "web-0", namespace: "kube-system" }] })),
  startPortForward: vi.fn(async () => ({ id: 1, localPort: 9090 })),
}));

vi.mock("@srelens/core", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@srelens/core")>();
  return {
  ...actual,
  cordonNode,
  drainNode,
  isTauri,
  notify: { ...actual.notify, success: notifySuccess },
  deleteResource,
  scaleResource,
  rolloutRestart,
  rolloutUndo,
  listReplicaSets,
  evictPod,
  debugPod,
  cronjobSetSuspend,
  cronjobTriggerNow,
  getObject,
  listCrds,
  ...forwardCore,
  };
});

import { useRowMenu, type UseRowMenuArgs } from "./ResourceMenu";
import type { ContextMenuItem } from "@srelens/ui-kit";
import type { CrdRef } from "@srelens/core";
import { descriptorFor } from "../lib/kinds/descriptors";
import type { ListRow } from "../lib/kinds/types";
import * as store from "../lib/tabsStore";
import { defaultState } from "../lib/tabs";

/**
 * Renders the menu's items as plain buttons (a right-click menu is Table's
 * concern, tested in `Table.test.tsx`; this hook is tested on its own
 * contract) plus the dialog it opens. Separators are skipped — nothing to
 * click, nothing to assert on.
 */
function Harness({ args, row }: { args: UseRowMenuArgs; row: ListRow }) {
  const { items, dialog } = useRowMenu(args);
  return (
    <div>
      {items(row).map((item, i) =>
        item.kind === "sep" ? null : (
          <button key={i} onClick={item.onPick}>
            {item.label}
          </button>
        ),
      )}
      {dialog}
    </div>
  );
}

function menuItems(args: UseRowMenuArgs, row: ListRow): ContextMenuItem[] {
  let captured: ContextMenuItem[] = [];
  function Capture() {
    captured = useRowMenu(args).items(row);
    return null;
  }
  render(<Capture />);
  return captured;
}

const POD_ROW: ListRow = { name: "web-0", namespace: "kube-system" };
const CM_ROW: ListRow = { name: "app-config", namespace: "default" };
const DEPLOY_ROW: ListRow = { name: "web", namespace: "default" };
const CRON_ROW: ListRow & { suspended: boolean } = { name: "nightly", namespace: "ops", suspended: false };
const NODE_ROW: ListRow = { name: "worker-1" };

const POD_ARGS: UseRowMenuArgs = {
  context: "prod",
  kind: "Pod",
  actions: { logs: true, shell: true, forward: true, evict: true },
};
const CM_ARGS: UseRowMenuArgs = { context: "prod", kind: "ConfigMap", actions: {} };
const DEPLOY_ARGS: UseRowMenuArgs = { context: "prod", kind: "Deployment", actions: { scale: true, restart: true } };
const CRON_ARGS: UseRowMenuArgs = { context: "prod", kind: "CronJob", actions: { suspend: true, trigger: true } };
const NODE_ARGS: UseRowMenuArgs = { context: "prod", kind: "Node", actions: {} };
/** A node as the Nodes list offers it: the two actions only a node has. */
const NODE_OPS_ARGS: UseRowMenuArgs = { context: "prod", kind: "Node", actions: { cordon: true, drain: true } };
const CORDONED_ROW: ListRow & { unschedulable: boolean } = { name: "worker-1", unschedulable: true };

beforeEach(() => {
  vi.clearAllMocks();
  settle.listeners.clear();
  isTauri.mockReturnValue(false);
  store.setState(defaultState([]));
});

describe("useRowMenu", () => {
  it("offers logs, a shell and a forward on a pod, and none of them on a ConfigMap", () => {
    const podLabels = menuItems(POD_ARGS, POD_ROW).map((i) => (i.kind === "sep" ? "—" : i.label));
    expect(podLabels).toEqual(
      expect.arrayContaining(["Open in new tab", "Follow logs", "Open shell", "Debug container", "Port forward", "Edit", "Copy as kubectl", "Evict", "Delete"]),
    );

    const cmLabels = menuItems(CM_ARGS, CM_ROW).map((i) => (i.kind === "sep" ? "—" : i.label));
    expect(cmLabels).not.toContain("Follow logs");
    expect(cmLabels).not.toContain("Open shell");
    expect(cmLabels).not.toContain("Debug container");
    expect(cmLabels).not.toContain("Port forward");
    expect(cmLabels).not.toContain("Evict");
    // Edit, Open in new tab and Delete are not gated by KindActions at all —
    // every kind gets them, custom resources included.
    expect(cmLabels).toEqual(expect.arrayContaining(["Open in new tab", "Edit", "Copy as kubectl", "Delete"]));
  });

  describe("Delete on a custom resource", () => {
    const WIDGET_ARGS: UseRowMenuArgs = { context: "prod", kind: "Widget", actions: {}, group: "example.com" };
    const WIDGET_ROW: ListRow = { name: "left", namespace: "default" };

    it("asks as it does for a built-in, then deletes through the CRD's group, version and plural", async () => {
      listCrds.mockResolvedValue({
        crds: [{ name: "widgets.example.com", group: "example.com", version: "v1", kind: "Widget", plural: "widgets", namespaced: true }],
      });
      render(<Harness args={WIDGET_ARGS} row={WIDGET_ROW} />);
      await userEvent.click(screen.getByRole("button", { name: "Delete" }));
      const dialog = within(screen.getByRole("dialog", { name: "Delete Widget?" }));
      expect(dialog.getByText(/This cannot be undone/).textContent).toBe("Delete left in default? This cannot be undone.");
      await userEvent.click(dialog.getByRole("button", { name: "Delete" }));
      await waitFor(() =>
        expect(deleteResource).toHaveBeenCalledWith("prod", "Widget", "default", "left", undefined, {
          group: "example.com",
          version: "v1",
          plural: "widgets",
        }),
      );
    });

    it("shows the kubectl for the CRD's own resource, not a built-in of the same name", async () => {
      // Lowercased to `deployments`, kubectl would delete the built-in.
      render(
        <Harness args={{ context: "prod", kind: "Deployment", actions: {}, group: "acme.io" }} row={{ name: "api", namespace: "default" }} />,
      );
      await userEvent.click(screen.getByRole("button", { name: "Delete" }));
      expect(screen.getByText("kubectl delete deployment.acme.io api -n default --context prod")).toBeDefined();
    });

    it("deletes nothing, and says why, when the kind's CRD is not on the cluster", async () => {
      listCrds.mockResolvedValue({ crds: [] });
      render(<Harness args={WIDGET_ARGS} row={WIDGET_ROW} />);
      await userEvent.click(screen.getByRole("button", { name: "Delete" }));
      const dialog = within(screen.getByRole("dialog"));
      await userEvent.click(dialog.getByRole("button", { name: "Delete" }));
      expect(await dialog.findByText(/no matching CustomResourceDefinition/)).toBeDefined();
      expect(deleteResource).not.toHaveBeenCalled();
    });
  });

  it("opens the resource in a tab, at its /k/<kind>/<namespace>/<name> route", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Open in new tab" }));
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/k/prod/Pod/kube-system/web-0")).toBe(true);
  });

  it("carries a custom kind's group into Open in new tab's route (#919)", async () => {
    const args: UseRowMenuArgs = { context: "prod", kind: "Deployment", actions: {}, group: "acme.io" };
    render(<Harness args={args} row={{ name: "api", namespace: "default" }} />);
    await userEvent.click(screen.getByRole("button", { name: "Open in new tab" }));
    expect(
      store.currentWorkspace().tabs.some((t) => t.route === "/k/prod/acme.io%2FDeployment/default/api"),
    ).toBe(true);
  });

  /**
   * `Edit` used to mint `/edit/<name>` — the NAME alone, while `Open in new
   * tab` and `Follow logs` beside it both carry kind, namespace and name.
   * `openTab` dedupes by route string, so `Edit` on `default/api` and on
   * `staging/api` collapsed into ONE tab titled "Edit api", and the second
   * click focused the FIRST resource's editor. A Pod `api` and a Deployment
   * `api` collapsed the same way.
   */
  it("opens Edit at a route carrying the cluster, the kind, the namespace and the name", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    expect(
      store.currentWorkspace().tabs.some((t) => t.route === `/edit/${POD_ARGS.context}/Pod/kube-system/web-0`),
    ).toBe(true);
  });

  it("gives Edit on two clusters' same-named resources two tabs, not one", async () => {
    // The editor pins the cluster it was opened on, so a second cluster's
    // same-named resource must not land on the first cluster's pinned draft.
    const row = { name: "web", namespace: "default" };
    const { unmount } = render(<Harness args={{ context: "prod", kind: "ConfigMap", actions: {} }} row={row} />);
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    unmount();
    render(<Harness args={{ context: "staging", kind: "ConfigMap", actions: {} }} row={row} />);
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    const edits = store.currentWorkspace().tabs.filter((t) => t.route.startsWith("/edit/"));
    expect(edits.map((t) => t.route)).toEqual([
      "/edit/prod/ConfigMap/default/web",
      "/edit/staging/ConfigMap/default/web",
    ]);
  });

  it("carries a custom kind's group into Edit's route, so a CRD reusing a built-in's name opens its own object", async () => {
    const args: UseRowMenuArgs = { context: "prod", kind: "Deployment", actions: {}, group: "acme.io" };
    render(<Harness args={args} row={{ name: "api", namespace: "default" }} />);
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    expect(
      store.currentWorkspace().tabs.some((t) => t.route === "/edit/prod/acme.io%2FDeployment/default/api"),
    ).toBe(true);
  });

  it("gives Edit on two namespaces' same-named resources two tabs, not one", async () => {
    const args: UseRowMenuArgs = { context: "prod", kind: "Deployment", actions: {} };
    const { unmount } = render(<Harness args={args} row={{ name: "api", namespace: "default" }} />);
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    unmount();
    render(<Harness args={args} row={{ name: "api", namespace: "staging" }} />);
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    const edits = store.currentWorkspace().tabs.filter((t) => t.route.startsWith("/edit/"));
    expect(edits.map((t) => t.route)).toEqual([
      "/edit/prod/Deployment/default/api",
      "/edit/prod/Deployment/staging/api",
    ]);
  });

  it("gives Edit on a cluster-scoped kind the same arity, with the placeholder segment", async () => {
    render(<Harness args={NODE_ARGS} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    expect(
      store.currentWorkspace().tabs.some((t) => t.route === `/edit/${NODE_ARGS.context}/Node/-/worker-1`),
    ).toBe(true);
  });

  it("opens Follow logs at the Logs screen's route, not the placeholder one", async () => {
    // The row menu is the screen's front door — the bare `/logs` empty state
    // tells the reader to come through it. It used to mint
    // `/resources/<name>/logs`, which carries a name and no kind or namespace,
    // so it could not name a subject and rendered a Placeholder: an empty pane
    // where the logs should be.
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Follow logs" }));
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/logs/Pod/kube-system/web-0")).toBe(true);
  });

  /**
   * `Port forward` used to mint `/resources/<name>/forward` — a route no
   * screen is registered for, so the menu's own entry opened a Placeholder.
   * That is the mistake the Logs entry above shipped with and had fixed later
   * (#346); this is the same front door, on the same menu.
   *
   * The dialog goes through the hook's `dialog` slot, which every write action
   * here already uses — so the peek's and the tab's action bars, which render
   * that slot too, get the door for free rather than growing a second one.
   */
  it("brings the row's cluster into focus before Follow logs, when the rail shows another (#834)", async () => {
    // A detail tab pinned to prod, with the rail moved on to stage: the Logs
    // screen reads the rail's cluster, so without the focus it would follow
    // stage's pod under a prod-labelled tab.
    const contexts = ["prod", "stage"].map((name) => ({ name, stableId: `id-${name}`, key: `id-${name}`, cluster: name, server: "", isCurrent: false, sourceFile: "", authKind: "token" }));
    setContexts(contexts);
    store.setState(defaultState(contexts));
    store.setActiveCluster("id-stage", "stage");
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Follow logs" }));
    expect(store.currentWorkspace().activeCluster).toBe("id-prod");
    expect(store.activeRoute()).toBe("/logs/Pod/kube-system/web-0");
  });

  it("opens the access explorer on a ServiceAccount, on the cluster it was picked on (#157)", async () => {
    const contexts = ["prod", "stage"].map((name) => ({ name, stableId: `id-${name}`, key: `id-${name}`, cluster: name, server: "", isCurrent: false, sourceFile: "", authKind: "token" }));
    setContexts(contexts);
    store.setState(defaultState(contexts));
    store.setActiveCluster("id-stage", "stage");
    const { actions } = descriptorFor("serviceaccounts")!;
    render(<Harness args={{ context: "prod", kind: "ServiceAccount", actions }} row={{ name: "builder", namespace: "ci" }} />);
    await userEvent.click(screen.getByRole("button", { name: "Show access" }));
    expect(store.currentWorkspace().activeCluster).toBe("id-prod");
    expect(store.activeRoute()).toBe("/access/ci/builder");
  });

  it("offers no access entry on any other kind", () => {
    expect(menuItems(CM_ARGS, CM_ROW).map((i) => ("label" in i ? i.label : ""))).not.toContain("Show access");
  });

  it("opens §A.4's forward dialog on Port forward, rather than a placeholder tab", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    // Nothing is mounted until the entry is picked: a dialog that were always
    // there would pass every assertion below.
    expect(screen.queryByRole("dialog")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Port forward" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText("New port forward")).toBeDefined();
    expect(store.currentWorkspace().tabs.some((t) => t.route.endsWith("/forward"))).toBe(false);
  });

  it("hands the dialog the row it was picked on — the kind, the name, the namespace", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Port forward" }));
    await screen.findByRole("dialog");
    // `pod/`, from the list's KIND through `kindToForwardTarget`.
    await waitFor(() =>
      expect((screen.getByLabelText("Target") as HTMLSelectElement).value).toBe("pod/web-0"),
    );
    await waitFor(() =>
      expect((screen.getByLabelText("Namespace") as HTMLSelectElement).value).toBe("kube-system"),
    );
    // A list row knows no ports, so BOTH are the reader's to name — and the
    // dialog is where they name them.
    expect((screen.getByLabelText("Remote port") as HTMLInputElement).value).toBe("");
    expect((screen.getByLabelText("Local port") as HTMLInputElement).value).toBe("");
  });

  it("starts nothing on the pick, and closes on Cancel", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Port forward" }));
    await screen.findByRole("dialog");
    expect(forwardCore.startPortForward).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  /**
   * `Open shell` used to mint `/resources/<name>/shell` — a route no screen
   * is registered for, the same dead end Follow logs and Port forward shipped
   * with (#346, #349). Sessions live in a module-level store, so the fix is
   * to start one there and open the screen that shows it, not to design the
   * route the other two needed.
   *
   * Both effects are asserted, deliberately: a test that checked only the
   * `/terminals` tab would still pass with the session start deleted, and a
   * test that checked only `startPodSession` would still pass with the
   * navigation deleted. Neither promise implies the other.
   */
  it("starts a session for the pod and opens /terminals on it — a one-container pod is not interrogated", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    expect(screen.queryByRole("dialog")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Open shell" }));

    await waitFor(() =>
      expect(startPodSession).toHaveBeenCalledWith({
        context: "prod",
        namespace: "kube-system",
        pod: "web-0",
        container: "app",
      }),
    );
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/terminals")).toBe(true);
    // The pod has one candidate container — nothing was asked.
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("asks which container on a pod with more than one, and starts nothing until the pick is confirmed", async () => {
    getObject.mockResolvedValueOnce({
      object: { spec: { containers: [{ name: "app" }, { name: "proxy" }] } },
    });
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Open shell" }));

    const dialog = within(await screen.findByRole("dialog"));
    expect(startPodSession).not.toHaveBeenCalled();
    // No annotation and neither container reported running: the first app
    // container is the default offered.
    await waitFor(() => expect((dialog.getByLabelText("Container") as HTMLSelectElement).value).toBe("app"));

    await userEvent.selectOptions(dialog.getByLabelText("Container"), "proxy");
    await userEvent.click(dialog.getByRole("button", { name: "Open" }));

    await waitFor(() =>
      expect(startPodSession).toHaveBeenCalledWith({
        context: "prod",
        namespace: "kube-system",
        pod: "web-0",
        container: "proxy",
      }),
    );
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/terminals")).toBe(true);
  });

  it("reports the pod lookup's failure through describeError, and starts nothing", async () => {
    getObject.mockResolvedValueOnce({ error: "pods \"web-0\" is forbidden" });
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Open shell" }));

    await waitFor(() => expect(getObject).toHaveBeenCalled());
    expect(startPodSession).not.toHaveBeenCalled();
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/terminals")).toBe(false);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  /** `app` runs, `job` has stopped, `proxy` is a native sidecar, and `debugger-0` an earlier debug container. */
  const RUNNING_POD = {
    object: {
      spec: {
        containers: [{ name: "job" }, { name: "app" }],
        initContainers: [{ name: "proxy", restartPolicy: "Always" }],
        ephemeralContainers: [{ name: "debugger-0" }],
      },
      status: {
        containerStatuses: [{ name: "app", state: { running: {} } }, { name: "job", state: { terminated: {} } }],
        initContainerStatuses: [{ name: "proxy", state: { running: {} } }],
        ephemeralContainerStatuses: [{ name: "debugger-0", state: { running: {} } }],
      },
    },
  };

  it("attaches a debug container to a pod once confirmed, and opens a shell in it", async () => {
    getObject.mockResolvedValueOnce(RUNNING_POD);
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Debug container" }));

    const dialog = within(await screen.findByRole("dialog"));
    expect(debugPod).not.toHaveBeenCalled();
    expect(dialog.getByText(/stays until the pod is replaced/)).toBeTruthy();
    // Only what is running has processes to share, a sidecar included. Not a
    // debug container: the API server refuses one as a target.
    const target = dialog.getByRole("combobox", { name: "See the processes of" });
    expect(target.textContent).toBe("app");
    await userEvent.click(target);
    expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual(["No container", "app", "proxy"]);
    await userEvent.keyboard("{Escape}");
    expect(
      dialog.getByText("kubectl debug -it web-0 --image=busybox --target=app -n kube-system --context prod -- /bin/sh"),
    ).toBeTruthy();

    await userEvent.clear(dialog.getByLabelText("Image"));
    await userEvent.type(dialog.getByLabelText("Image"), "nicolaka/netshoot");
    await userEvent.click(dialog.getByRole("button", { name: "Attach and open shell" }));

    await waitFor(() => expect(debugPod).toHaveBeenCalledWith("prod", "kube-system", "web-0", "nicolaka/netshoot", "app"));
    await waitFor(() =>
      expect(startPodSession).toHaveBeenCalledWith({
        context: "prod",
        namespace: "kube-system",
        pod: "web-0",
        container: "debugger-1",
      }),
    );
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/terminals")).toBe(true);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shares no container's processes when none is chosen, and attaches nothing without an image", async () => {
    getObject.mockResolvedValueOnce(RUNNING_POD);
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Debug container" }));
    const dialog = within(await screen.findByRole("dialog"));
    await userEvent.click(dialog.getByRole("combobox", { name: "See the processes of" }));
    await userEvent.click(screen.getByRole("option", { name: "No container" }));
    await userEvent.clear(dialog.getByLabelText("Image"));
    await userEvent.click(dialog.getByRole("button", { name: "Attach and open shell" }));
    expect(dialog.getByText("Enter an image.")).toBeTruthy();
    expect(debugPod).not.toHaveBeenCalled();

    await userEvent.type(dialog.getByLabelText("Image"), "busybox");
    await userEvent.click(dialog.getByRole("button", { name: "Attach and open shell" }));
    await waitFor(() => expect(debugPod).toHaveBeenCalledWith("prod", "kube-system", "web-0", "busybox", null));
  });

  it("keeps the debug dialog up with the reason when the container is refused, and opens no shell", async () => {
    debugPod.mockResolvedValueOnce({ error: "admission webhook denied the request" });
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Debug container" }));
    const dialog = within(await screen.findByRole("dialog"));
    await userEvent.click(dialog.getByRole("button", { name: "Attach and open shell" }));
    expect(await dialog.findByText(/admission webhook denied/)).toBeTruthy();
    expect(startPodSession).not.toHaveBeenCalled();
  });

  it("asks nothing about a debug container on a pod it could not read", async () => {
    getObject.mockResolvedValueOnce({ error: "pods \"web-0\" is forbidden" });
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Debug container" }));
    await waitFor(() => expect(getObject).toHaveBeenCalled());
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("opens a cluster-scoped resource with the placeholder namespace segment", async () => {
    render(<Harness args={NODE_ARGS} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Open in new tab" }));
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/k/prod/Node/-/worker-1")).toBe(true);
  });

  it("asks before deleting, and calls nothing until the confirm is taken", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(await screen.findByRole("dialog")).toBeDefined();
    expect(deleteResource).not.toHaveBeenCalled();

    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(deleteResource).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("deletes the row that was right-clicked, namespace and all", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    const dialog = within(screen.getByRole("dialog"));
    await userEvent.click(dialog.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(deleteResource).toHaveBeenCalledWith("prod", "Pod", "kube-system", "web-0", undefined, undefined));
  });

  it("shows the kubectl the action is equivalent to, so the reader can check it first", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(screen.getByText("kubectl delete pods web-0 -n kube-system --context prod")).toBeDefined();
  });

  it("keeps the dialog open with the message when the action fails", async () => {
    deleteResource.mockResolvedValueOnce({ error: "forbidden" });
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    const dialog = within(screen.getByRole("dialog"));
    await userEvent.click(dialog.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(screen.getByText(/forbidden/)).toBeDefined());
    // Still up: the dialog did not close as though the delete had happened.
    expect(screen.getByRole("dialog")).toBeDefined();
  });

  it("takes a replica count before scaling, and refuses a negative one", async () => {
    render(<Harness args={DEPLOY_ARGS} row={DEPLOY_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Scale" }));
    const dialog = within(screen.getByRole("dialog"));
    const input = dialog.getByRole("textbox", { name: "Replica count" });

    await userEvent.type(input, "-1");
    await userEvent.click(dialog.getByRole("button", { name: "Scale" }));
    expect(scaleResource).not.toHaveBeenCalled();
    expect(screen.getByText(/non-negative/i)).toBeDefined();

    await userEvent.clear(input);
    await userEvent.type(input, "3");
    await userEvent.click(dialog.getByRole("button", { name: "Scale" }));
    await waitFor(() => expect(scaleResource).toHaveBeenCalledWith("prod", "Deployment", "default", "web", 3));
  });

  it("marks every destructive entry as danger, not just delete", () => {
    // #335 fixed the tab menu's version of this bug; this is the row menu's.
    const podItems = menuItems(POD_ARGS, POD_ROW);
    const deployItems = menuItems(DEPLOY_ARGS, DEPLOY_ROW);
    const destructiveLabels = ["Scale", "Restart rollout", "Evict", "Delete"];
    for (const item of [...podItems, ...deployItems]) {
      if (item.kind !== "sep" && destructiveLabels.includes(item.label)) {
        expect(item.danger).toBe(true);
      }
    }
    // Sanity: every destructive label above was actually exercised at least
    // once, so the assertion isn't vacuously true.
    const seen = [...podItems, ...deployItems]
      .filter((i): i is Extract<ContextMenuItem, { label: string }> => i.kind !== "sep")
      .map((i) => i.label);
    for (const label of destructiveLabels) expect(seen).toContain(label);
  });

  it("offers Suspend/Resume and Run now for a CronJob only, labelled from the row's state", () => {
    const active = menuItems(CRON_ARGS, CRON_ROW);
    expect(active.some((i) => i.kind !== "sep" && i.label === "Suspend")).toBe(true);
    expect(active.some((i) => i.kind !== "sep" && i.label === "Run now")).toBe(true);

    const suspendedRow: ListRow & { suspended: boolean } = { ...CRON_ROW, suspended: true };
    const suspended = menuItems(CRON_ARGS, suspendedRow);
    expect(suspended.some((i) => i.kind !== "sep" && i.label === "Resume")).toBe(true);
    expect(suspended.some((i) => i.kind !== "sep" && i.label === "Suspend")).toBe(false);

    // No other kind offers either.
    const podLabels = menuItems(POD_ARGS, POD_ROW).map((i) => (i.kind === "sep" ? "—" : i.label));
    const deployLabels = menuItems(DEPLOY_ARGS, DEPLOY_ROW).map((i) => (i.kind === "sep" ? "—" : i.label));
    expect(podLabels).not.toContain("Suspend");
    expect(podLabels).not.toContain("Run now");
    expect(deployLabels).not.toContain("Suspend");
    expect(deployLabels).not.toContain("Run now");
  });

  it("suspends the row that was picked", async () => {
    render(<Harness args={CRON_ARGS} row={CRON_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Suspend" }));
    const dialog = within(screen.getByRole("dialog"));
    await userEvent.click(dialog.getByRole("button", { name: "Suspend" }));
    await waitFor(() => expect(cronjobSetSuspend).toHaveBeenCalledWith("prod", "ops", "nightly", true));
  });

  it("resumes the row when it is already suspended, inverting the direction rather than repeating it", async () => {
    // The other half of the pair above: a regression that broke the
    // inversion specifically on the resume side (e.g. always passing `true`)
    // would still pass a test that only ever exercised `suspended: false`.
    const suspendedRow: ListRow & { suspended: boolean } = { ...CRON_ROW, suspended: true };
    render(<Harness args={CRON_ARGS} row={suspendedRow} />);
    await userEvent.click(screen.getByRole("button", { name: "Resume" }));
    const dialog = within(screen.getByRole("dialog"));
    await userEvent.click(dialog.getByRole("button", { name: "Resume" }));
    await waitFor(() => expect(cronjobSetSuspend).toHaveBeenCalledWith("prod", "ops", "nightly", false));
  });

  it("runs a CronJob now with no confirm at all", async () => {
    render(<Harness args={CRON_ARGS} row={CRON_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Run now" }));
    await waitFor(() => expect(cronjobTriggerNow).toHaveBeenCalledWith("prod", "ops", "nightly"));
    // No dialog appeared for it — Cancel is not on screen.
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  });
});

/**
 * Cordon and Drain on a node (#820).
 *
 * The Nodes list offered neither while Overview's node rows offered both. They
 * are the row menu's now, so the list, the peek and the full tab all reach one
 * confirm — and on the desktop that confirm runs the command it printed in a
 * local terminal, where a drain can be watched, instead of answering once with
 * a toast.
 */
describe("useRowMenu — Cordon and Drain on a node (#820)", () => {
  const labelsOf = (items: ContextMenuItem[]) => items.map((i) => (i.kind === "sep" ? "—" : i.label));
  const box = () => within(screen.getByRole("dialog"));

  it("offers Cordon and Drain on a node, and neither on any other kind", () => {
    const node = labelsOf(menuItems(NODE_OPS_ARGS, NODE_ROW));
    expect(node).toContain("Cordon");
    expect(node).toContain("Drain");
    expect(node).not.toContain("Uncordon");

    for (const [args, row] of [
      [POD_ARGS, POD_ROW],
      [DEPLOY_ARGS, DEPLOY_ROW],
      [CRON_ARGS, CRON_ROW],
      [CM_ARGS, CM_ROW],
    ] as const) {
      const labels = labelsOf(menuItems(args, row));
      expect(labels).not.toContain("Cordon");
      expect(labels).not.toContain("Uncordon");
      expect(labels).not.toContain("Drain");
    }
  });

  it("offers a cordoned node the other direction, not the same action again", () => {
    const labels = labelsOf(menuItems(NODE_OPS_ARGS, CORDONED_ROW));
    expect(labels).toContain("Uncordon");
    expect(labels).not.toContain("Cordon");
  });

  it("marks Drain as danger and sits it with the destructive entries; Cordon is neither", () => {
    const items = menuItems(NODE_OPS_ARGS, NODE_ROW);
    const labels = labelsOf(items);
    const find = (label: string) =>
      items.find((i): i is Extract<ContextMenuItem, { label: string }> => i.kind !== "sep" && i.label === label);

    expect(find("Drain")?.danger).toBe(true);
    expect(find("Cordon")?.danger).toBeFalsy();
    // Below the separator with Delete, and Cordon above it.
    expect(labels.indexOf("Drain")).toBeGreaterThan(labels.indexOf("—"));
    expect(labels.indexOf("Cordon")).toBeLessThan(labels.indexOf("—"));
  });

  it("asks before draining, names the node and the cluster, and does nothing on Cancel", async () => {
    isTauri.mockReturnValue(true);
    render(<Harness args={NODE_OPS_ARGS} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Drain" }));

    expect(box().getByText("Drain node?")).toBeDefined();
    expect(box().getByText("worker-1")).toBeDefined();
    // The line for reading and copying carries the cluster.
    expect(
      box().getByText("kubectl drain worker-1 --ignore-daemonsets --delete-emptydir-data --force --context prod"),
    ).toBeDefined();

    await userEvent.click(box().getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(startLocalSession).not.toHaveBeenCalled();
    expect(drainNode).not.toHaveBeenCalled();
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/terminals")).toBe(false);
  });

  it("on the desktop, runs the confirmed drain in a local terminal and opens it", async () => {
    isTauri.mockReturnValue(true);
    render(<Harness args={NODE_OPS_ARGS} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Drain" }));
    expect(box().getByText(/Runs in a terminal scoped to/)).toBeDefined();
    await userEvent.click(box().getByRole("button", { name: "Drain" }));

    await waitFor(() =>
      expect(startLocalSession).toHaveBeenCalledWith({
        context: "prod",
        title: "Drain worker-1",
        // No `--context`: the shell is scoped to the one cluster already.
        command: "kubectl drain worker-1 --ignore-daemonsets --delete-emptydir-data --force",
      }),
    );
    await waitFor(() => expect(store.currentWorkspace().tabs.some((t) => t.route === "/terminals")).toBe(true));
    expect(screen.queryByRole("dialog")).toBeNull();
    // The terminal IS the action: the call that answers with a toast is not
    // made as well, or the node would be drained twice over.
    expect(drainNode).not.toHaveBeenCalled();
    expect(notifySuccess).not.toHaveBeenCalled();
  });

  it("on the desktop, cordons in a terminal, and uncordons a cordoned node", async () => {
    isTauri.mockReturnValue(true);
    const view = render(<Harness args={NODE_OPS_ARGS} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Cordon" }));
    expect(box().getByText("Cordon node?")).toBeDefined();
    expect(box().getByText("kubectl cordon worker-1 --context prod")).toBeDefined();
    await userEvent.click(box().getByRole("button", { name: "Cordon" }));
    await waitFor(() =>
      expect(startLocalSession).toHaveBeenCalledWith({
        context: "prod",
        title: "Cordon worker-1",
        command: "kubectl cordon worker-1",
      }),
    );
    expect(cordonNode).not.toHaveBeenCalled();

    view.rerender(<Harness args={NODE_OPS_ARGS} row={CORDONED_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Uncordon" }));
    expect(box().getByText("Uncordon node?")).toBeDefined();
    await userEvent.click(box().getByRole("button", { name: "Uncordon" }));
    await waitFor(() =>
      expect(startLocalSession).toHaveBeenLastCalledWith({
        context: "prod",
        title: "Uncordon worker-1",
        command: "kubectl uncordon worker-1",
      }),
    );
  });

  it("on a Windows desktop, which has no /bin/sh to run it under, drains through the call instead (PR #831 review)", async () => {
    isTauri.mockReturnValue(true);
    const agent = vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
    );
    try {
      render(<Harness args={NODE_OPS_ARGS} row={NODE_ROW} />);
      await userEvent.click(screen.getByRole("button", { name: "Drain" }));
      // No promise of a terminal that could not start.
      expect(box().queryByText(/Runs in a terminal/)).toBeNull();
      await userEvent.click(box().getByRole("button", { name: "Drain" }));

      await waitFor(() => expect(drainNode).toHaveBeenCalledWith("prod", "worker-1"));
      await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Drained worker-1", "4 evicted, 2 skipped"));
      expect(startLocalSession).not.toHaveBeenCalled();
    } finally {
      agent.mockRestore();
    }
  });

  it("in the browser, where there is no local shell, drains through the call and says how it went", async () => {
    render(<Harness args={NODE_OPS_ARGS} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Drain" }));
    // No promise of a terminal the browser cannot open.
    expect(box().queryByText(/Runs in a terminal/)).toBeNull();
    await userEvent.click(box().getByRole("button", { name: "Drain" }));

    await waitFor(() => expect(drainNode).toHaveBeenCalledWith("prod", "worker-1"));
    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Drained worker-1", "4 evicted, 2 skipped"));
    expect(startLocalSession).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("in the browser, cordons and uncordons through the call, in the direction picked", async () => {
    const view = render(<Harness args={NODE_OPS_ARGS} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Cordon" }));
    await userEvent.click(box().getByRole("button", { name: "Cordon" }));
    await waitFor(() => expect(cordonNode).toHaveBeenCalledWith("prod", "worker-1", true));
    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Cordoned worker-1"));

    view.rerender(<Harness args={NODE_OPS_ARGS} row={CORDONED_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Uncordon" }));
    await userEvent.click(box().getByRole("button", { name: "Uncordon" }));
    await waitFor(() => expect(cordonNode).toHaveBeenLastCalledWith("prod", "worker-1", false));
    await waitFor(() => expect(notifySuccess).toHaveBeenLastCalledWith("Uncordoned worker-1"));
  });

  it("in the browser, keeps the dialog open with the reason when the drain is refused", async () => {
    drainNode.mockResolvedValueOnce({ error: "forbidden" });
    render(<Harness args={NODE_OPS_ARGS} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Drain" }));
    await userEvent.click(box().getByRole("button", { name: "Drain" }));

    await waitFor(() => expect(screen.getByText(/forbidden/)).toBeDefined());
    expect(screen.getByRole("dialog")).toBeDefined();
    expect(notifySuccess).not.toHaveBeenCalled();
  });

  it("drains the cluster the node was picked on, after the reader confirms which, when the rail has moved", async () => {
    isTauri.mockReturnValue(true);
    const on = (context: string): UseRowMenuArgs => ({ ...NODE_OPS_ARGS, context });
    const view = render(<Harness args={on("prod-eu")} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Drain" }));
    await screen.findByRole("dialog");
    view.rerender(<Harness args={on("stage-eu")} row={NODE_ROW} />);

    // One click must not drain a node on a cluster the reader has left.
    await userEvent.click(box().getByRole("button", { name: "Drain" }));
    expect(startLocalSession).not.toHaveBeenCalled();

    await userEvent.click(screen.getByRole("checkbox", { name: "Yes, still drain on prod-eu." }));
    await userEvent.click(box().getByRole("button", { name: "Drain" }));
    await waitFor(() => expect(startLocalSession).toHaveBeenCalledTimes(1));
    expect(startLocalSession).toHaveBeenCalledWith(expect.objectContaining({ context: "prod-eu" }));
    // And the tab it opens is that cluster's, not the one the rail is on.
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/terminals" && t.sub === "prod-eu")).toBe(true);
  });
});

/**
 * A write made from the detail pane's bar has to bring the pane a new object:
 * the pane reads its subject once, and labels Suspend/Resume and
 * Cordon/Uncordon from it. Without `onChanged` a node cordoned from its own
 * detail view went on being offered Cordon (PR #831 review).
 */
describe("useRowMenu — telling its host the subject changed", () => {
  const box = () => within(screen.getByRole("dialog"));
  const withChanged = (args: UseRowMenuArgs, onChanged: () => void): UseRowMenuArgs => ({ ...args, onChanged });

  it("says so after a browser cordon goes through, and after a drain", async () => {
    const onChanged = vi.fn();
    render(<Harness args={withChanged(NODE_OPS_ARGS, onChanged)} row={NODE_ROW} />);

    await userEvent.click(screen.getByRole("button", { name: "Cordon" }));
    await userEvent.click(box().getByRole("button", { name: "Cordon" }));
    await waitFor(() => expect(onChanged).toHaveBeenCalledTimes(1));

    await userEvent.click(screen.getByRole("button", { name: "Drain" }));
    await userEvent.click(box().getByRole("button", { name: "Drain" }));
    await waitFor(() => expect(onChanged).toHaveBeenCalledTimes(2));
  });

  it("says so for the other label read off the object — a CronJob's Suspend", async () => {
    const onChanged = vi.fn();
    render(<Harness args={withChanged(CRON_ARGS, onChanged)} row={CRON_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Suspend" }));
    await userEvent.click(box().getByRole("button", { name: "Suspend" }));
    await waitFor(() => expect(onChanged).toHaveBeenCalledTimes(1));
  });

  it("says nothing when the write was refused, or cancelled", async () => {
    const onChanged = vi.fn();
    cordonNode.mockResolvedValueOnce({ error: "forbidden" });
    render(<Harness args={withChanged(NODE_OPS_ARGS, onChanged)} row={NODE_ROW} />);

    await userEvent.click(screen.getByRole("button", { name: "Cordon" }));
    await userEvent.click(box().getByRole("button", { name: "Cordon" }));
    await waitFor(() => expect(screen.getByText(/forbidden/)).toBeDefined());
    await userEvent.click(box().getByRole("button", { name: "Cancel" }));

    expect(onChanged).not.toHaveBeenCalled();
  });

  it("says nothing after a delete — there is nothing left to read again", async () => {
    const onChanged = vi.fn();
    render(<Harness args={withChanged(POD_ARGS, onChanged)} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    await userEvent.click(box().getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(deleteResource).toHaveBeenCalled());
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(onChanged).not.toHaveBeenCalled();
  });

  it("on the desktop, says so each time the terminal's output settles, not when the command is started", async () => {
    isTauri.mockReturnValue(true);
    const onChanged = vi.fn();
    render(<Harness args={withChanged(NODE_OPS_ARGS, onChanged)} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Drain" }));
    await userEvent.click(box().getByRole("button", { name: "Drain" }));

    // Listening to the session the command was started in...
    await waitFor(() => expect(onSessionSettled).toHaveBeenCalledWith(2, expect.any(Function)));
    // ...and nothing has changed yet: the command has only just been started.
    expect(onChanged).not.toHaveBeenCalled();

    act(() => settle.listeners.get(2)!());
    expect(onChanged).toHaveBeenCalledTimes(1);
    // A drain waiting on a disruption budget settles more than once.
    act(() => settle.listeners.get(2)!());
    expect(onChanged).toHaveBeenCalledTimes(2);
  });

  it("stops listening to the terminal when the menu's host goes away", async () => {
    isTauri.mockReturnValue(true);
    const view = render(<Harness args={withChanged(NODE_OPS_ARGS, vi.fn())} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Cordon" }));
    await userEvent.click(box().getByRole("button", { name: "Cordon" }));
    await waitFor(() => expect(onSessionSettled).toHaveBeenCalled());
    expect(settle.release).not.toHaveBeenCalled();

    view.unmount();
    expect(settle.release).toHaveBeenCalledTimes(1);
  });
});

/**
 * **Every write here runs on the cluster the row was picked on.**
 *
 * Until #357 a dialog was window-modal: its overlay covered the cluster rail,
 * so the reader could not switch clusters while one was open, and reading the
 * live `context` prop inside `confirm` was accidentally right. It is not any
 * more — `setActiveCluster` switches the active cluster in place, globally,
 * and no screen carries `key={name}`, so nothing here remounts and `pending`
 * survives the switch with the other cluster's row still in it.
 *
 * Reproduced by execution before this suite existed: Delete opened on
 * `prod-eu`'s `checkout`, the rail moved to `stage-eu`, Delete confirmed, and
 * `deleteResource` was called with `[ 'stage-eu', 'Deployment', 'default',
 * 'checkout' ]`. Two clicks and staging's Deployment is gone, with the dialog
 * still naming production's row.
 *
 * The rule, from `lib/clusterMoved`: the cluster is pinned when the entry is
 * picked, the write runs against the pinned one, the divergence is stated —
 * and, unlike Helm's dialog, the confirmation is re-armed. These confirms take
 * one click (Scale takes one number, and it is kept), so asking again costs
 * the reader a tick.
 */
describe("useRowMenu — Roll back (#389)", () => {
  const ROLLBACK_ARGS: UseRowMenuArgs = { context: "prod", kind: "Deployment", actions: { restart: true, rollback: true } };
  const REV3: Revision = { name: "web-c", revision: "3", desired: 2, ready: 2, current: 2, age: "2d", images: ["api:3"], currentTemplate: true };
  const REV2: Revision = { name: "web-b", revision: "2", desired: 0, ready: 0, current: 0, age: "2d", images: ["api:2"], changeCause: "bump api" };
  const REV1: Revision = { name: "web-a", revision: "1", desired: 0, ready: 0, current: 0, age: "2d", images: ["api:1"] };
  const REV2_LABEL = "rev 2 · api:2 · 2d ago · “bump api”";

  async function openRollback() {
    render(<Harness args={ROLLBACK_ARGS} row={DEPLOY_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Roll back" }));
    return within(await screen.findByRole("dialog"));
  }

  /** The revision picker — a searchable `Combobox`, whose trigger reads the choice. */
  const picker = (dialog: ReturnType<typeof within>) => dialog.getByRole("combobox", { name: "Revision" });

  it("offers Roll back on a Deployment, and not on a kind without revision history", () => {
    const labels = (args: UseRowMenuArgs, row: ListRow) =>
      menuItems(args, row).map((i) => (i.kind === "sep" ? "—" : i.label));
    expect(labels(ROLLBACK_ARGS, DEPLOY_ROW)).toContain("Roll back");
    expect(labels(DEPLOY_ARGS, DEPLOY_ROW)).not.toContain("Roll back");
    expect(labels(POD_ARGS, POD_ROW)).not.toContain("Roll back");
  });

  it("lists the earlier revisions, starts on the one before current, and shows the kubectl it will run", async () => {
    listReplicaSets.mockResolvedValueOnce({ replicasets: [REV3, REV2, REV1] });
    const dialog = await openRollback();
    expect(await dialog.findByText("rev 3 · api:3 · 2d ago")).toBeDefined();
    await waitFor(() => expect(picker(dialog).textContent).toContain(REV2_LABEL));
    expect(dialog.getByText("kubectl rollout undo deployments/web --to-revision=2 -n default --context prod")).toBeDefined();
    // The revision the Deployment runs is shown, never offered.
    await userEvent.click(picker(dialog));
    expect(screen.getByRole("option", { name: REV2_LABEL })).toBeDefined();
    expect(screen.queryByRole("option", { name: /^rev 3/ })).toBeNull();
    // Cluster-supplied, so searchable (AGENTS.md, PR #810 review).
    await userEvent.type(screen.getByPlaceholderText("Search revisions…"), "bump");
    expect(screen.getByRole("option", { name: REV2_LABEL })).toBeDefined();
    expect(screen.queryByRole("option", { name: /^rev 1/ })).toBeNull();
    expect(listReplicaSets).toHaveBeenCalledWith("prod", "default", "web");
  });

  it("rolls back to the revision chosen", async () => {
    listReplicaSets.mockResolvedValueOnce({ replicasets: [REV3, REV2, REV1] });
    const dialog = await openRollback();
    await waitFor(() => expect(picker(dialog).textContent).toContain(REV2_LABEL));
    await userEvent.click(picker(dialog));
    await userEvent.click(screen.getByRole("option", { name: "rev 1 · api:1 · 2d ago" }));
    expect(dialog.getByText("kubectl rollout undo deployments/web --to-revision=1 -n default --context prod")).toBeDefined();
    await userEvent.click(dialog.getByRole("button", { name: "Roll back" }));
    await waitFor(() => expect(rolloutUndo).toHaveBeenCalledWith("prod", "default", "web", 1));
  });

  it("offers every revision, newest first, when none is the template the Deployment runs yet (PR #810 review)", async () => {
    // Right after a template change the newest ReplicaSet can still be the
    // previous template: nothing is "current", and it is a real target.
    listReplicaSets.mockResolvedValueOnce({ replicasets: [{ ...REV3, currentTemplate: false }, REV2, REV1] });
    const dialog = await openRollback();
    await waitFor(() => expect(picker(dialog).textContent).toContain("rev 3 · api:3 · 2d ago"));
    expect(dialog.queryByText(/^Current:/)).toBeNull();
    await userEvent.click(picker(dialog));
    expect(screen.getByRole("option", { name: "rev 3 · api:3 · 2d ago" })).toBeDefined();
  });

  it("says so when there is no earlier revision, and writes nothing", async () => {
    listReplicaSets.mockResolvedValueOnce({ replicasets: [REV3] });
    const dialog = await openRollback();
    expect(await dialog.findByText("This Deployment has no earlier revision to roll back to.")).toBeDefined();
    await userEvent.click(dialog.getByRole("button", { name: "Roll back" }));
    expect(await dialog.findByText("Choose an earlier revision to roll back to.")).toBeDefined();
    expect(rolloutUndo).not.toHaveBeenCalled();
  });

  it("keeps the dialog open with the refusal when the rollback is refused", async () => {
    listReplicaSets.mockResolvedValueOnce({ replicasets: [REV3, REV2] });
    rolloutUndo.mockResolvedValueOnce({ error: "Deployment default/web already runs revision 2" });
    const dialog = await openRollback();
    await waitFor(() => expect(picker(dialog).textContent).toContain(REV2_LABEL));
    await userEvent.click(dialog.getByRole("button", { name: "Roll back" }));
    await waitFor(() => expect(screen.getByText(/already runs revision 2/)).toBeDefined());
    expect(screen.getByRole("dialog")).toBeDefined();
  });

  it("offers Retry when the revisions could not be read, and reads them again (PR #810 review)", async () => {
    listReplicaSets
      .mockResolvedValueOnce({ error: "forbidden: cannot list replicasets" })
      .mockResolvedValueOnce({ replicasets: [REV3, REV2] });
    const dialog = await openRollback();
    expect(await dialog.findByText(/forbidden/)).toBeDefined();
    await userEvent.click(dialog.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(picker(dialog).textContent).toContain(REV2_LABEL));
    expect(listReplicaSets).toHaveBeenCalledTimes(2);
  });

  it("says why when reading the revisions rejects, rather than reading forever", async () => {
    listReplicaSets.mockRejectedValueOnce(new Error("socket closed"));
    const dialog = await openRollback();
    expect(await dialog.findByText(/socket closed/)).toBeDefined();
    expect(dialog.queryByRole("status", { name: "Reading revisions" })).toBeNull();
  });

  it("says why the revisions could not be listed, and writes nothing", async () => {
    listReplicaSets.mockResolvedValueOnce({ error: "forbidden: cannot list replicasets" });
    const dialog = await openRollback();
    expect(await dialog.findByText(/forbidden/)).toBeDefined();
    await userEvent.click(dialog.getByRole("button", { name: "Roll back" }));
    expect(rolloutUndo).not.toHaveBeenCalled();
  });
});

describe("useRowMenu — the cluster the row was picked on", () => {
  const PINNED = "prod-eu";
  const MOVED = "stage-eu";
  const ROW: ListRow = { name: "checkout", namespace: "default" };

  const argsOn = (context: string): UseRowMenuArgs => ({
    context,
    kind: "Deployment",
    actions: { scale: true, restart: true },
  });

  const box = () => within(screen.getByRole("dialog"));
  const tickFor = (verb: string) => screen.getByRole("checkbox", { name: `Yes, still ${verb} on ${PINNED}.` });
  const REFUSAL = `This runs on ${PINNED}, not ${MOVED}. Confirm the cluster above, or cancel.`;
  it("dismisses a pending write when its captured cluster is paused", async () => {
    const contexts = [PINNED, MOVED].map(name => ({ name, stableId: `id-${name}`, key: `id-${name}`, cluster: name, server: "", isCurrent: false, sourceFile: "", authKind: "token" }));
    setContexts(contexts);
    store.setState(defaultState(contexts));
    await pickThenMove("Delete");
    act(() => store.setClusterPaused(store.currentWorkspace().id, `id-${PINNED}`, true));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(deleteResource).not.toHaveBeenCalled();
  });

  /** Pick an entry on `prod-eu`, then move the rail to `stage-eu` under it. */
  async function pickThenMove(label: string, args: (context: string) => UseRowMenuArgs = argsOn) {
    const view = render(<Harness args={args(PINNED)} row={ROW} />);
    await userEvent.click(screen.getByRole("button", { name: label }));
    await screen.findByRole("dialog");
    view.rerender(<Harness args={args(MOVED)} row={ROW} />);
    return view;
  }

  it("deletes on the cluster the row was picked on, not the one the rail moved to", async () => {
    await pickThenMove("Delete");
    await userEvent.click(tickFor("delete"));
    await userEvent.click(box().getByRole("button", { name: "Delete" }));

    await waitFor(() => expect(deleteResource).toHaveBeenCalledTimes(1));
    expect(deleteResource).toHaveBeenCalledWith(PINNED, "Deployment", "default", "checkout", undefined, undefined);
  });

  it("refuses the write until the reader confirms which cluster, and says why", async () => {
    await pickThenMove("Delete");
    await userEvent.click(box().getByRole("button", { name: "Delete" }));

    // Nothing went out, and the dialog is still up with the reason in it —
    // the same path a validation message this hook wrote itself takes.
    expect(deleteResource).not.toHaveBeenCalled();
    expect(box().getByText(REFUSAL)).toBeTruthy();
    expect(screen.getByRole("dialog")).toBeTruthy();

    // And the tick is all it takes: the question is which cluster, not
    // whether to ask the whole confirm again.
    await userEvent.click(tickFor("delete"));
    await userEvent.click(box().getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(deleteResource).toHaveBeenCalledTimes(1));
    expect(deleteResource).toHaveBeenCalledWith(PINNED, "Deployment", "default", "checkout", undefined, undefined);
  });

  it("says the rail moved, first, above the row's own name", async () => {
    await pickThenMove("Delete");
    const alert = screen.getByText(`This still runs against ${PINNED}, not ${MOVED}`).closest("[data-tone]");
    expect(alert).toBeTruthy();
    expect(alert?.getAttribute("data-tone")).toBe("warn");
    // Toned `warn`, so the kit gives it `role="status"` — a polite live
    // region, which is what announces a fact that appears while the dialog is
    // already open.
    expect(alert?.getAttribute("role")).toBe("status");
    expect(alert?.textContent?.replace(/\s+/g, " ")).toContain(
      `the same names on ${MOVED} are different objects`,
    );

    // First in the message, above `Delete checkout in default?`: it changes
    // what that name refers to.
    const message = alert?.parentElement;
    expect(message?.firstElementChild).toBe(alert);
    expect(message?.textContent).toContain("This cannot be undone.");
  });

  it("keeps naming the cluster the write will reach in the kubectl preview", async () => {
    await pickThenMove("Delete");
    expect(box().getByText(new RegExp(`^kubectl delete .* --context ${PINNED}$`))).toBeTruthy();
    expect(box().queryByText(new RegExp(`--context ${MOVED}`))).toBeNull();
  });

  it("says nothing, and asks nothing, while the rail has not moved", async () => {
    render(<Harness args={argsOn(PINNED)} row={ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    await screen.findByRole("dialog");

    expect(document.querySelector('[role="dialog"] [data-tone]')).toBeNull();
    expect(screen.queryByRole("checkbox")).toBeNull();
    // One click, exactly as before this fix existed.
    await userEvent.click(box().getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(deleteResource).toHaveBeenCalledTimes(1));
    expect(deleteResource).toHaveBeenCalledWith(PINNED, "Deployment", "default", "checkout", undefined, undefined);
  });

  it("re-arms when the rail moves on again, rather than carrying the tick over", async () => {
    const view = await pickThenMove("Delete");
    await userEvent.click(tickFor("delete"));
    expect((tickFor("delete") as HTMLInputElement).checked).toBe(true);

    // A third cluster. The reader confirmed a divergence that no longer
    // exists, and was never asked about this one.
    view.rerender(<Harness args={argsOn("dev-eu")} row={ROW} />);
    const again = screen.getByRole("checkbox", { name: `Yes, still delete on ${PINNED}.` }) as HTMLInputElement;
    expect(again.checked).toBe(false);
    await userEvent.click(box().getByRole("button", { name: "Delete" }));
    expect(deleteResource).not.toHaveBeenCalled();
    expect(box().getByText(`This runs on ${PINNED}, not dev-eu. Confirm the cluster above, or cancel.`)).toBeTruthy();
  });

  /**
   * Caught by mutation testing: making the gate's `reset` a no-op left every
   * assertion above green. An acknowledgement is about ONE open question, and
   * a dialog that cancelled and a dialog that opened next are two.
   */
  it("forgets an acknowledgement when the dialog it was given for closes", async () => {
    const view = await pickThenMove("Delete");
    await userEvent.click(tickFor("delete"));
    await userEvent.click(box().getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();

    // Back on the cluster the row belongs to, and a fresh Delete on it.
    view.rerender(<Harness args={argsOn(PINNED)} row={ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    await screen.findByRole("dialog");
    view.rerender(<Harness args={argsOn(MOVED)} row={ROW} />);

    expect((tickFor("delete") as HTMLInputElement).checked).toBe(false);
    await userEvent.click(box().getByRole("button", { name: "Delete" }));
    expect(deleteResource).not.toHaveBeenCalled();
    expect(box().getByText(REFUSAL)).toBeTruthy();
  });

  it("scales the cluster it was picked on, and keeps the replica count typed for it", async () => {
    const view = render(<Harness args={argsOn(PINNED)} row={ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Scale" }));
    await screen.findByRole("dialog");
    await userEvent.type(box().getByLabelText("Replica count"), "3");
    view.rerender(<Harness args={argsOn(MOVED)} row={ROW} />);

    // The number survives the switch — the gate re-arms the confirmation, it
    // does not reset the dialog.
    expect((box().getByLabelText("Replica count") as HTMLInputElement).value).toBe("3");
    await userEvent.click(tickFor("scale"));
    await userEvent.click(box().getByRole("button", { name: "Scale" }));
    await waitFor(() => expect(scaleResource).toHaveBeenCalledTimes(1));
    expect(scaleResource).toHaveBeenCalledWith(PINNED, "Deployment", "default", "checkout", 3);
  });

  it("restarts the cluster it was picked on", async () => {
    // The other destructive entries share one `confirm`, but each names its
    // own core call: a fix applied to Delete alone would still retarget these.
    await pickThenMove("Restart rollout");
    await userEvent.click(tickFor("restart"));
    await userEvent.click(box().getByRole("button", { name: "Restart" }));
    await waitFor(() => expect(rolloutRestart).toHaveBeenCalledTimes(1));
    expect(rolloutRestart).toHaveBeenCalledWith(PINNED, "Deployment", "default", "checkout");
  });

  it("evicts on the cluster the pod was picked on", async () => {
    const podArgs = (context: string): UseRowMenuArgs => ({ context, kind: "Pod", actions: { evict: true } });
    await pickThenMove("Evict", podArgs);
    await userEvent.click(tickFor("evict"));
    await userEvent.click(box().getByRole("button", { name: "Evict" }));
    await waitFor(() => expect(evictPod).toHaveBeenCalledTimes(1));
    expect(evictPod).toHaveBeenCalledWith(PINNED, "default", "checkout");
  });

  it("debugs the pod on the cluster it was picked on", async () => {
    const podArgs = (context: string): UseRowMenuArgs => ({ context, kind: "Pod", actions: { shell: true } });
    await pickThenMove("Debug container", podArgs);
    await userEvent.click(tickFor("attach"));
    await userEvent.click(box().getByRole("button", { name: "Attach and open shell" }));
    await waitFor(() => expect(debugPod).toHaveBeenCalledTimes(1));
    expect(debugPod).toHaveBeenCalledWith(PINNED, "default", "checkout", "busybox", null);
    await waitFor(() => expect(startPodSession).toHaveBeenCalledWith(expect.objectContaining({ context: PINNED })));
  });

  it("suspends on the cluster the CronJob was picked on, and says which way in the tick", async () => {
    const cronArgs = (context: string): UseRowMenuArgs => ({ context, kind: "CronJob", actions: { suspend: true } });
    await pickThenMove("Suspend", cronArgs);
    // The acknowledgement carries the button's own word, so a Resume can
    // never be confirmed with a sentence that says "suspend".
    await userEvent.click(tickFor("suspend"));
    await userEvent.click(box().getByRole("button", { name: "Suspend" }));
    await waitFor(() => expect(cronjobSetSuspend).toHaveBeenCalledTimes(1));
    expect(cronjobSetSuspend).toHaveBeenCalledWith(PINNED, "default", "checkout", true);
  });

  /**
   * `Open shell` is the one entry with a round trip between the click and the
   * dialog — the exact case Helm's own fix singles out. It writes nothing, so
   * it states the divergence and asks for no tick; what was wrong before is
   * which cluster's pod the terminal attached to.
   */
  it("attaches a shell to the pod on the cluster it was picked on", async () => {
    getObject.mockResolvedValue({ object: { spec: { containers: [{ name: "app" }, { name: "sidecar" }] } } });
    const podArgs = (context: string): UseRowMenuArgs => ({ context, kind: "Pod", actions: { shell: true } });
    await pickThenMove("Open shell", podArgs);

    // Stated, with no acknowledgement to give: nothing is written by opening
    // a terminal, and the terminal itself is labelled with its cluster.
    expect(screen.getByText(`This still runs against ${PINNED}, not ${MOVED}`)).toBeTruthy();
    expect(screen.queryByRole("checkbox")).toBeNull();

    await userEvent.click(box().getByRole("button", { name: "Open" }));
    await waitFor(() => expect(startPodSession).toHaveBeenCalledTimes(1));
    expect(startPodSession).toHaveBeenCalledWith({
      context: PINNED,
      namespace: "default",
      pod: "checkout",
      container: "app",
    });
    // The tab the session opens is labelled with the same cluster: a
    // terminal captioned `stage-eu` over a `prod-eu` pod is the same lie one
    // layer up.
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/terminals" && t.sub === PINNED)).toBe(true);
  });

  /**
   * `Port forward` is the one entry whose dialog is not a confirm — it is
   * §A.4's own form, with its own fields, its own equivalent command and its
   * own submit. So the pin has to travel INTO it: the cluster its namespace
   * list comes from, the cluster the equivalent command names, and the cluster
   * `startPortForward` reaches must all be the one the row was picked on.
   *
   * Following the rail here does not delete anything — it opens a tunnel to a
   * DIFFERENT cluster's workload of the same name, on the reader's own
   * loopback, while the dialog still names the row they picked. A forward is a
   * write with a consequence, so it gets the tick, not just the banner.
   */
  const forwardArgs = (context: string): UseRowMenuArgs => ({
    context,
    kind: "Pod",
    actions: { forward: true },
  });

  /** Open the forward dialog on `prod-eu`, move the rail, then name a port. */
  async function pickForwardThenMove() {
    const view = await pickThenMove("Port forward", forwardArgs);
    await waitFor(() =>
      expect((screen.getByLabelText("Target") as HTMLSelectElement).value).toBe("pod/checkout"),
    );
    await userEvent.type(screen.getByLabelText("Remote port"), "8080");
    return view;
  }

  it("forwards the workload on the cluster the row was picked on, not the one the rail moved to", async () => {
    await pickForwardThenMove();
    await userEvent.click(tickFor("forward"));
    await userEvent.click(box().getByRole("button", { name: "Start forward" }));

    await waitFor(() => expect(forwardCore.startPortForward).toHaveBeenCalledTimes(1));
    expect(forwardCore.startPortForward).toHaveBeenCalledWith({
      context: PINNED,
      namespace: "default",
      kind: "Pod",
      name: "checkout",
      remotePort: 8080,
    });
  });

  it("refuses to start the forward until the reader confirms which cluster, and says why", async () => {
    await pickForwardThenMove();
    await userEvent.click(box().getByRole("button", { name: "Start forward" }));

    expect(forwardCore.startPortForward).not.toHaveBeenCalled();
    expect(box().getByText(REFUSAL)).toBeTruthy();

    // And the tick is all it takes — the question is which cluster, not
    // whether to forward at all.
    await userEvent.click(tickFor("forward"));
    await userEvent.click(box().getByRole("button", { name: "Start forward" }));
    await waitFor(() => expect(forwardCore.startPortForward).toHaveBeenCalledTimes(1));
  });

  it("says the rail moved, and keeps naming the pinned cluster in the equivalent command", async () => {
    await pickForwardThenMove();
    expect(box().getByText(`This still runs against ${PINNED}, not ${MOVED}`)).toBeTruthy();
    // The command under the fields is the one that would be run: same cluster
    // as the banner names, not the one in focus.
    await waitFor(() =>
      expect(box().getByText(new RegExp(`--context ${PINNED}\\b`))).toBeTruthy(),
    );
    expect(box().queryByText(new RegExp(`--context ${MOVED}\\b`))).toBeNull();
  });

  it("lists the pinned cluster's namespaces, and does not re-list when the rail moves", async () => {
    // The dialog's own listings are the other half of the same promise: a
    // namespace select that followed the rail would offer another cluster's
    // namespaces under a prefilled row from this one.
    await pickForwardThenMove();
    expect(forwardCore.listNamespaces).toHaveBeenCalledTimes(1);
    expect(forwardCore.listNamespaces).toHaveBeenCalledWith(PINNED);
    expect(forwardCore.listPods).toHaveBeenCalledWith(PINNED, "default");
  });

  it("says nothing, and asks nothing, while the rail has not moved under the forward", async () => {
    render(<Harness args={forwardArgs(PINNED)} row={ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Port forward" }));
    await screen.findByRole("dialog");
    expect(screen.queryByText(new RegExp(`This still runs against`))).toBeNull();
    expect(box().queryByRole("checkbox", { name: /Yes, still/ })).toBeNull();
  });
});

/**
 * On a protected cluster (#101) every write here asks for the cluster's name,
 * typed — the rail's name for it, which for these fixtures is the context
 * name. Delete already shares the gate; Run now, the node actions and Open
 * shell are the entries that had no such confirm, or ran where no confirm
 * reached.
 */
describe("useRowMenu — on a protected cluster (#101)", () => {
  const box = () => within(screen.getByRole("dialog"));
  const typed = () => box().getByRole("textbox", { name: "Type prod to confirm" });

  beforeEach(() => {
    const contexts = ["prod"].map((name) => ({ name, stableId: `id-${name}`, key: `id-${name}`, cluster: name, server: "", isCurrent: false, sourceFile: "", authKind: "token" }));
    setContexts(contexts);
    store.setState(defaultState(contexts));
    store.setWorkspaceProtected(store.getState().currentId, true);
    // One container, so Open shell would otherwise start without asking.
    getObject.mockResolvedValue({ object: { spec: { containers: [{ name: "app" }] } } });
  });

  it("deletes nothing until the cluster's name is typed, exactly", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(box().getByText("prod is protected (workspace Default).")).toBeTruthy();

    await userEvent.click(box().getByRole("button", { name: "Delete" }));
    expect(deleteResource).not.toHaveBeenCalled();
    expect(box().getByText("Type prod to confirm.")).toBeTruthy();

    await userEvent.type(typed(), "Prod");
    await userEvent.click(box().getByRole("button", { name: "Delete" }));
    expect(deleteResource).not.toHaveBeenCalled();

    await userEvent.clear(typed());
    await userEvent.type(typed(), "prod");
    await userEvent.click(box().getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(deleteResource).toHaveBeenCalledWith("prod", "Pod", "kube-system", "web-0", undefined, undefined));
  });

  it("puts Run now behind a confirm that asks for the cluster's name", async () => {
    render(<Harness args={CRON_ARGS} row={CRON_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Run now" }));
    await screen.findByRole("dialog");
    expect(cronjobTriggerNow).not.toHaveBeenCalled();
    expect(box().getByText("Run CronJob now?")).toBeTruthy();
    expect(
      box().getByText("kubectl create job --from=cronjob/nightly nightly-manual-$(date +%s) -n ops --context prod"),
    ).toBeTruthy();
    // It starts one Job and stops nothing: not a danger button.
    expect(box().getByRole("button", { name: "Run now" }).className).not.toContain("btn-danger");

    await userEvent.click(box().getByRole("button", { name: "Run now" }));
    expect(cronjobTriggerNow).not.toHaveBeenCalled();
    expect(box().getByText("Type prod to confirm.")).toBeTruthy();

    await userEvent.type(typed(), "prod");
    await userEvent.click(box().getByRole("button", { name: "Run now" }));
    await waitFor(() => expect(cronjobTriggerNow).toHaveBeenCalledWith("prod", "ops", "nightly"));
    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Triggered nightly", "Created job nightly-manual-1"));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("on the desktop, drains through the call rather than in a terminal", async () => {
    isTauri.mockReturnValue(true);
    render(<Harness args={NODE_OPS_ARGS} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Drain" }));
    // No promise of a terminal: a shell on this cluster is what is avoided.
    expect(box().queryByText(/Runs in a terminal/)).toBeNull();

    await userEvent.type(typed(), "prod");
    await userEvent.click(box().getByRole("button", { name: "Drain" }));

    await waitFor(() => expect(drainNode).toHaveBeenCalledWith("prod", "worker-1"));
    expect(startLocalSession).not.toHaveBeenCalled();
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/terminals")).toBe(false);
  });

  it("on the desktop, cordons and uncordons through the call too", async () => {
    isTauri.mockReturnValue(true);
    const view = render(<Harness args={NODE_OPS_ARGS} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Cordon" }));
    await userEvent.type(typed(), "prod");
    await userEvent.click(box().getByRole("button", { name: "Cordon" }));
    await waitFor(() => expect(cordonNode).toHaveBeenCalledWith("prod", "worker-1", true));

    view.rerender(<Harness args={NODE_OPS_ARGS} row={CORDONED_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Uncordon" }));
    // A fresh question: the name typed for the cordon went with its dialog.
    expect((typed() as HTMLInputElement).value).toBe("");
    await userEvent.type(typed(), "prod");
    await userEvent.click(box().getByRole("button", { name: "Uncordon" }));
    await waitFor(() => expect(cordonNode).toHaveBeenLastCalledWith("prod", "worker-1", false));
    expect(startLocalSession).not.toHaveBeenCalled();
  });

  it("asks for the cluster's name before attaching a debug container", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Debug container" }));
    await screen.findByRole("dialog");
    await userEvent.click(box().getByRole("button", { name: "Attach and open shell" }));
    expect(box().getByText("Type prod to confirm.")).toBeTruthy();
    expect(debugPod).not.toHaveBeenCalled();
  });

  it("asks for the cluster's name before opening a shell, even in a one-container pod", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Open shell" }));
    await screen.findByRole("dialog");
    expect(box().getByText("prod is protected (workspace Default).")).toBeTruthy();
    // One container: nothing to pick, so no picker.
    expect(box().queryByLabelText("Container")).toBeNull();

    await userEvent.click(box().getByRole("button", { name: "Open" }));
    expect(startPodSession).not.toHaveBeenCalled();
    expect(box().getByText("Type prod to confirm.")).toBeTruthy();

    // Cancelled and asked again: what was typed, and the refusal, went with
    // that question. The typed state lives in the hook, not in the dialog.
    await userEvent.type(typed(), "prod");
    await userEvent.click(box().getByRole("button", { name: "Cancel" }));
    await userEvent.click(screen.getByRole("button", { name: "Open shell" }));
    await screen.findByRole("dialog");
    expect((typed() as HTMLInputElement).value).toBe("");
    expect(box().queryByText("Type prod to confirm.")).toBeNull();

    await userEvent.type(typed(), "prod");
    await userEvent.click(box().getByRole("button", { name: "Open" }));
    await waitFor(() =>
      expect(startPodSession).toHaveBeenCalledWith({ context: "prod", namespace: "kube-system", pod: "web-0", container: "app" }),
    );
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/terminals")).toBe(true);
  });

  /** `prod` is protected and in the workspace; `stage` is neither. */
  function withUnprotectedStage() {
    const stage = { name: "stage", stableId: "id-stage", key: "id-stage", cluster: "stage", server: "", isCurrent: false, sourceFile: "", authKind: "token" };
    setContexts([...getContexts(), stage]);
  }

  it("keeps a node action off the terminal when the rail has moved to a cluster that is not protected", async () => {
    // The dialog was opened on prod, and prod is what it runs on: that the
    // cluster in focus now asks for nothing does not make it a shell.
    isTauri.mockReturnValue(true);
    withUnprotectedStage();
    const view = render(<Harness args={NODE_OPS_ARGS} row={NODE_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Drain" }));
    view.rerender(<Harness args={{ ...NODE_OPS_ARGS, context: "stage" }} row={NODE_ROW} />);
    expect(box().queryByText(/Runs in a terminal/)).toBeNull();

    await userEvent.click(box().getByRole("checkbox", { name: "Yes, still drain on prod." }));
    await userEvent.type(typed(), "prod");
    await userEvent.click(box().getByRole("button", { name: "Drain" }));
    await waitFor(() => expect(drainNode).toHaveBeenCalledWith("prod", "worker-1"));
    expect(startLocalSession).not.toHaveBeenCalled();
  });

  it("asks Run now's moved-rail question as well as the name, and runs it on the cluster it was picked on", async () => {
    withUnprotectedStage();
    const view = render(<Harness args={CRON_ARGS} row={CRON_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Run now" }));
    view.rerender(<Harness args={{ ...CRON_ARGS, context: "stage" }} row={CRON_ROW} />);

    await userEvent.type(typed(), "prod");
    await userEvent.click(box().getByRole("button", { name: "Run now" }));
    expect(cronjobTriggerNow).not.toHaveBeenCalled();
    expect(box().getByText("This runs on prod, not stage. Confirm the cluster above, or cancel.")).toBeTruthy();

    await userEvent.click(box().getByRole("checkbox", { name: "Yes, still run on prod." }));
    await userEvent.click(box().getByRole("button", { name: "Run now" }));
    await waitFor(() => expect(cronjobTriggerNow).toHaveBeenCalledWith("prod", "ops", "nightly"));
  });
});

/** The row menu's door into the forward dialog, on a protected cluster (#101). */
describe("useRowMenu — a forward on a protected cluster (#101)", () => {
  beforeEach(() => {
    const contexts = ["prod"].map((name) => ({ name, stableId: `id-${name}`, key: `id-${name}`, cluster: name, server: "", isCurrent: false, sourceFile: "", authKind: "token" }));
    setContexts(contexts);
    store.setState(defaultState(contexts));
    store.setWorkspaceProtected(store.getState().currentId, true);
  });

  it("starts no forward until the cluster's name is typed", async () => {
    render(<Harness args={POD_ARGS} row={POD_ROW} />);
    await userEvent.click(screen.getByRole("button", { name: "Port forward" }));
    await screen.findByRole("dialog");
    await waitFor(() => expect((screen.getByLabelText("Target") as HTMLSelectElement).value).toBe("pod/web-0"));
    await userEvent.type(screen.getByLabelText("Remote port"), "8080");
    expect(screen.getByText("prod is protected (workspace Default).")).toBeTruthy();

    await userEvent.click(screen.getByRole("button", { name: "Start forward" }));
    expect(forwardCore.startPortForward).not.toHaveBeenCalled();
    expect(screen.getByText("Type prod to confirm.")).toBeTruthy();

    await userEvent.type(screen.getByRole("textbox", { name: "Type prod to confirm" }), "prod");
    await userEvent.click(screen.getByRole("button", { name: "Start forward" }));
    await waitFor(() => expect(forwardCore.startPortForward).toHaveBeenCalledTimes(1));
  });
});
