import { describe, it, expect, vi, beforeEach } from "vitest";
import { cleanup, render, screen, waitFor, act, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { fireEvent } from "@testing-library/react";
import type { HostNotice } from "@srelens/core";
import { setAssistantEnabled } from "../lib/assistant";
import type { PendingClusterTerminal } from "../lib/clusterTerminal";
import { __resetHelmOpsForTests, getHelmOps, startHelmOperation } from "../lib/helmOps";
import { extensionClusterRoute, extensionOperationRoute, extensionRoute, notify, saveUpdateChannel, setNotifier } from "@srelens/core";

// `vi.hoisted` because `vi.mock` is hoisted above every declaration in the
// file, and the tabsPersist factory reads these the moment `./Window` imports
// the module — a plain `const` is still in its temporal dead zone by then.
const {
  listContexts,
  loadTabsState,
  scheduleSave,
  installFlushOnUnload,
  flushSave,
  connectCluster,
  listCrds,
  getForwards,
  rehydrateForwards,
  listenForHostNotices,
  subscribeForwards,
  isApplePlatform,
  isTauri,
  loadKubeconfigFiles,
  vaultStatus,
  vaultLock,
  vaultUnlockPassword,
  zoomSpy,
  createWorkspaceSpy,
  switchWorkspaceSpy,
  loadMcpSettings,
  startMcpHttp,
  respondToConfirm,
  pendingConfirms,
  deepLinks,
  takePendingDeepLinks,
  subscribeGates,
  getObjectSpy,
  updateCheck,
  closeCurrentWindow,
  refreshSetting,
  closeHelm,
  bus,
} = vi.hoisted(() => ({
  listContexts: vi.fn(),
  loadTabsState: vi.fn(),
  scheduleSave: vi.fn(),
  installFlushOnUnload: vi.fn(() => () => {}),
  flushSave: vi.fn(),
  connectCluster: vi.fn(),
  listCrds: vi.fn(),
  getForwards: vi.fn(() => []),
  rehydrateForwards: vi.fn(async () => {}),
  listenForHostNotices: vi.fn((_show?: (notice: HostNotice) => void) => () => {}),
  subscribeForwards: vi.fn(() => () => {}),
  isApplePlatform: vi.fn(() => true),
  isTauri: vi.fn(() => true),
  loadKubeconfigFiles: vi.fn((): string[] => []),
  vaultStatus: vi.fn(),
  vaultLock: vi.fn(),
  vaultUnlockPassword: vi.fn(),
  zoomSpy: vi.fn(),
  createWorkspaceSpy: vi.fn(),
  switchWorkspaceSpy: vi.fn(),
  loadMcpSettings: vi.fn<() => { enabled: boolean; port: number }>(() => ({
    enabled: false,
    port: 8765,
  })),
  startMcpHttp: vi.fn<(port: number) => Promise<string>>(async () => "http://127.0.0.1:8765/mcp"),
  respondToConfirm: vi.fn<(id: string, approved: boolean) => Promise<void>>(async () => {}),
  // What `AgentConsent` is handed at mount: nothing was waiting, unless a test
  // says otherwise. Unmocked, the real one's `invoke` rejects in jsdom and the
  // component says so on screen — over every window test.
  pendingConfirms: vi.fn<() => Promise<never[]>>(async () => []),
  // The backend's deep-link queue, handed out whole and emptied by each drain
  // the way `take_pending_deep_links` empties it.
  deepLinks: { queue: [] as string[] },
  takePendingDeepLinks: vi.fn<() => Promise<string[]>>(),
  // A channel listed here registers only once its promise settles, so a test
  // can hold one subscription open and see what happens before it lands.
  subscribeGates: new Map<string, Promise<void>>(),
  // A spy on the detail screen's read, passed through to the real one.
  getObjectSpy: vi.fn(),
  // The `update_check` round trip under core's automatic check: the boundary,
  // so the window's cadence and the core helper's dedupe both run for real.
  updateCheck: vi.fn<(channel: string) => Promise<{ version: string } | null>>(),
  closeCurrentWindow: vi.fn<() => Promise<void>>(async () => {}),
  // Core's re-read of one settings key: a context window asks for main's
  // saved workspaces when it is focused (#101).
  refreshSetting: vi.fn<(key: string) => Promise<void>>(async () => {}),
  // Closing a helm operation's handle kills helm (`lib/helmOps`).
  closeHelm: vi.fn(),
  // The backend event bus, captured per channel so a test can emit exactly
  // what `mcp_confirm.rs` emits.
  //
  // A SET of handlers per channel, not one. Tauri's `listen` — which core's
  // `on` and `subscribe` both wrap — delivers to every subscriber, and a mock
  // that kept only the last one would quietly absorb a second mount of a
  // listener: two `AgentConsent`s would look exactly like one. The mount point
  // is the whole of that component's design, so the mock has to be able to
  // show it wrong.
  bus: new Map<string, Set<(payload: unknown) => void>>(),
}));

vi.mock("@srelens/core", async (importOriginal) => {
  const real = await importOriginal<typeof import("@srelens/core")>();
  return {
    ...real,
    listContexts: (...a: unknown[]) => listContexts(...a),
    connectCluster: (...a: unknown[]) => connectCluster(...a),
    listCrds: (...a: unknown[]) => listCrds(...a),
    getForwards: () => getForwards(),
    rehydrateForwards: () => rehydrateForwards(),
    listenForHostNotices: (show?: (notice: HostNotice) => void) => listenForHostNotices(show),
    subscribeForwards: (...a: Parameters<typeof subscribeForwards>) => subscribeForwards(...a),
    isApplePlatform: () => isApplePlatform(),
    isTauri: () => isTauri(),
    closeCurrentWindow: () => closeCurrentWindow(),
    startHelmOp: async () => ({ close: closeHelm }),
    refreshSetting: (key: string) => refreshSetting(key),
    loadKubeconfigFiles: () => loadKubeconfigFiles(),
    vaultStatus: () => vaultStatus(),
    vaultLock: () => vaultLock(),
    vaultUnlockPassword: (...a: unknown[]) => vaultUnlockPassword(...a),
    loadMcpSettings: () => loadMcpSettings(),
    startMcpHttp: (port: number) => startMcpHttp(port),
    respondToConfirm: (id: string, approved: boolean) => respondToConfirm(id, approved),
    pendingConfirms: () => pendingConfirms(),
    checkForUpdateAndNotify: (...a: Parameters<typeof real.checkForUpdateAndNotify>) =>
      real.checkForUpdateAndNotify(a[0], a[1], {
        ...a[2],
        check: (channel) => updateCheck(channel) as ReturnType<typeof real.checkForUpdate>,
      }),
    invokeCommand: <T,>(command: string, args?: Record<string, unknown>): Promise<T> =>
      command === "take_pending_deep_links"
        ? (takePendingDeepLinks() as Promise<T>)
        : real.invokeCommand<T>(command, args),
    getObject: (...a: Parameters<typeof real.getObject>) => {
      getObjectSpy(...a);
      return real.getObject(...a);
    },
    // Tauri's `emit` reaches every listener, the sending window's included.
    broadcast: async (channel: string) => {
      for (const handler of bus.get(channel) ?? []) handler(null);
    },
    on: (channel: string, handler: (payload: unknown) => void) => {
      const handlers = bus.get(channel) ?? new Set<(payload: unknown) => void>();
      handlers.add(handler);
      bus.set(channel, handlers);
      return () => {
        handlers.delete(handler);
      };
    },
    // The same bus, behind the real one's contract: resolves once registered.
    // `AgentConsent` AWAITS its registrations (it uses `subscribe`, not `on`,
    // and the reason is in its file comment), so a mock without this would
    // leave the window's consent listener never installed and every test
    // below that asks it something with nothing to deliver to. The deferred
    // shape itself is pinned in `AgentConsent.test.tsx`; here one microtask
    // is enough, since these tests wait for boot before they ask.
    subscribe: async (channel: string, handler: (payload: unknown) => void) => {
      const gate = subscribeGates.get(channel);
      if (gate) await gate;
      const handlers = bus.get(channel) ?? new Set<(payload: unknown) => void>();
      handlers.add(handler);
      bus.set(channel, handlers);
      return () => {
        handlers.delete(handler);
      };
    },
  };
});

// The terminal chord's two halves — may one be opened, and opening it — are
// `lib/clusterTerminal`'s and tested there; here they are the boundary. So is
// the shell it holds for a typed name (#101): nothing, unless a test says so.
const clusterTerminal = vi.hoisted(() => ({
  can: true,
  open: vi.fn(),
  pending: null as PendingClusterTerminal | null,
  listeners: new Set<() => void>(),
}));
vi.mock("../lib/clusterTerminal", () => ({
  canOpenClusterTerminal: (cluster: unknown) => cluster !== undefined && clusterTerminal.can,
  openClusterTerminal: clusterTerminal.open,
  pendingClusterTerminal: () => clusterTerminal.pending,
  onClusterTerminalPending: (listener: () => void) => {
    clusterTerminal.listeners.add(listener);
    return () => {
      clusterTerminal.listeners.delete(listener);
    };
  },
  answerClusterTerminal: vi.fn(),
  localShellCanBeReadOnly: () => true,
}));

// The star button's start-up acts reach GitHub; a test of the window must not.
const starOnGitHub = vi.hoisted(() => ({ countLaunch: vi.fn(), useStarCountRefresh: vi.fn() }));
vi.mock("../lib/starOnGitHub", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../lib/starOnGitHub")>()),
  countLaunch: starOnGitHub.countLaunch,
  useStarCountRefresh: starOnGitHub.useStarCountRefresh,
}));

// `getStorageKey` is the real one: protection names main's saved workspaces
// by it when a context window is focused (#101).
vi.mock("../lib/tabsPersist", async (importOriginal) => ({
  getStorageKey: (await importOriginal<typeof import("../lib/tabsPersist")>()).getStorageKey,
  loadTabsState,
  scheduleSave,
  installFlushOnUnload,
  flushSave,
}));

// The zoom helper lives in Chrome (shared with its buttons); spied rather than
// replaced outright so Chrome itself still renders for real.
vi.mock("./Chrome", async (importOriginal) => {
  const real = await importOriginal<typeof import("./Chrome")>();
  return { ...real, zoom: (...a: Parameters<typeof real.zoom>) => zoomSpy(...a) };
});

// createWorkspace/switchWorkspace spied the same way — a pass-through so the
// real store still drives every other test in this file.
vi.mock("../lib/tabsStore", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/tabsStore")>();
  return {
    ...real,
    createWorkspace: (...a: Parameters<typeof real.createWorkspace>) => {
      createWorkspaceSpy(...a);
      return real.createWorkspace(...a);
    },
    switchWorkspace: (...a: Parameters<typeof real.switchWorkspace>) => {
      switchWorkspaceSpy(...a);
      return real.switchWorkspace(...a);
    },
  };
});

/**
 * One extra route, and nothing else changed.
 *
 * `/settings` has no entry in the real `SCREENS` table yet (Task 10 adds it),
 * so the only screen a reader can reach through this window is the
 * Placeholder — and the Placeholder is handed no `onLocked`. Diverting a route
 * that does not otherwise exist is what lets this file prove the whole
 * injection path Task 8 specified (`Window` -> `Body` -> the screen's
 * `onLocked`) without replacing `Body`, `screenFor` or the routes table for
 * the other forty tests here, every one of which still resolves its routes for
 * real.
 */
vi.mock("../lib/routes", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/routes")>();
  const workspaceHooks = await import("../lib/workspace");
  const LockProbe = ({ onLocked }: import("../lib/routes").RoutedScreenProps) => (
    <button type="button" onClick={onLocked}>
      seal the workspace
    </button>
  );
  // Reads and writes the namespace selection exactly as a list screen does,
  // with no provider of its own — whatever tab it sees is the one `Window` gave it.
  const NamespaceProbe = ({ route }: import("../lib/routes").RoutedScreenProps) => {
    const selection = workspaceHooks.useNamespaces("prod");
    const setNamespaces = workspaceHooks.useSetNamespaces();
    return (
      <>
        <span data-testid={`namespaces ${route}`}>{selection.join(",")}</span>
        <button type="button" onClick={() => setNamespaces("prod", ["payments"])}>narrow {route}</button>
      </>
    );
  };
  return {
    ...real,
    screenFor: (route: string) =>
      route === "/lock-probe" ? LockProbe : route.startsWith("/ns-probe") ? NamespaceProbe : real.screenFor(route),
  };
});

// jsdom has no ResizeObserver; TabStrip's overflow Popover wants one.
if (!("ResizeObserver" in globalThis)) {
  (globalThis as unknown as { ResizeObserver: unknown }).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
}

import { ConsoleProvider, useConsole } from "../console";
import { Window } from "./Window";
import * as store from "../lib/tabsStore";
import { resetProbes } from "../lib/probe";
import { EXPANDED_KEY, resetView } from "../lib/workspace";
import { defaultState, makeTab } from "../lib/tabs";
import { defaultMark, getMark, setMark, MARKS_KEY } from "../lib/marks";
import { contextFor, getContextsError, getContextsStatus, resetContexts, setContexts } from "../lib/clusters";
import { resetLock } from "./LockGate";
import { mcpAutoStartPhase, resetMcpAutoStart } from "../lib/mcpAutoStart";
import { openCluster } from "../lib/openCluster";

/** An open vault: the state every test in this file but the lock ones needs. */
const VAULT_OPEN = {
  mode: "unlocked" as const,
  keySource: "password" as const,
  biometricAvailable: false,
  biometricEnrolled: false,
};

/** A sealed one. `biometricEnrolled` is false so no Touch ID sheet is raised. */
const VAULT_SEALED = {
  mode: "locked" as const,
  keySource: "password-locked" as const,
  biometricAvailable: false,
  biometricEnrolled: false,
};

const ctx = (stableId: string, name = stableId) => ({
  name, stableId, key: stableId, cluster: name, server: "", isCurrent: false,
  sourceFile: "/home/dana/.kube/config", authKind: "client certificate",
});

beforeEach(() => {
  listContexts.mockReset().mockResolvedValue({ contexts: [ctx("prod")] });
  loadTabsState.mockReset().mockReturnValue(null);
  scheduleSave.mockReset();
  connectCluster.mockReset().mockImplementation(async (name: string) => ({ context: name, reachable: false }));
  listCrds.mockReset().mockResolvedValue({ crds: [] });
  getForwards.mockReset().mockReturnValue([]);
  listenForHostNotices.mockReset().mockReturnValue(() => {});
  subscribeForwards.mockReset().mockReturnValue(() => {});
  isApplePlatform.mockReset().mockReturnValue(true);
  isTauri.mockReset().mockReturnValue(true);
  loadKubeconfigFiles.mockReset().mockReturnValue(["/home/u/.kube/config", "/home/u/.kube/other"]);
  // Every test in this file but the lock ones runs with an OPEN vault: the
  // gate mounted above the tab strip covers the whole middle band while the
  // vault is sealed, so a file-wide default of `locked` would leave no strip
  // for any of them to find.
  vaultStatus.mockReset().mockResolvedValue(VAULT_OPEN);
  vaultLock.mockReset().mockResolvedValue(undefined);
  vaultUnlockPassword.mockReset().mockResolvedValue(undefined);
  loadMcpSettings.mockReset().mockReturnValue({ enabled: false, port: 8765 });
  startMcpHttp.mockReset().mockResolvedValue("http://127.0.0.1:8765/mcp");
  pendingConfirms.mockReset().mockResolvedValue([]);
  respondToConfirm.mockReset().mockResolvedValue(undefined);
  deepLinks.queue = [];
  takePendingDeepLinks.mockReset().mockImplementation(async () => {
    const drained = deepLinks.queue;
    deepLinks.queue = [];
    return drained;
  });
  subscribeGates.clear();
  getObjectSpy.mockReset();
  // Up to date unless a test says otherwise: an update toast would otherwise
  // sit in front of every notice another test asserts on.
  updateCheck.mockReset().mockResolvedValue(null);
  closeCurrentWindow.mockClear();
  refreshSetting.mockReset().mockResolvedValue(undefined);
  bus.clear();
  resetLock();
  resetMcpAutoStart();
  zoomSpy.mockReset();
  createWorkspaceSpy.mockReset();
  switchWorkspaceSpy.mockReset();
  // Cleared so "flushes on unload" can actually fail: a spy that is never
  // cleared stays called from the first test in the file onwards.
  installFlushOnUnload.mockClear();
  flushSave.mockClear();
  store.setState(defaultState([]));
  resetProbes();
  resetView();
  resetContexts();
});

/** What `install_macos_menu` (lib.rs) emits when the menu's Close takes ⌘W. */
function closeFromMenu() {
  act(() => {
    for (const handler of bus.get("close-active-tab") ?? []) handler(null);
  });
}

async function booted() {
  render(
    <ConsoleProvider>
      <Window ported={[]} onOpenInClassic={() => {}} />
    </ConsoleProvider>,
  );
  await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
}

describe("Window boot", () => {
  it.each([false, true])("probes only an unpaused restored active resource tab (paused: %s)", async paused => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
    const saved = defaultState([ctx("prod"), ctx("stage")]);
    const tab = makeTab("/overview", { clusterName: "prod" });
    saved.workspaces[0].tabs.push(tab);
    saved.workspaces[0].activeId = tab.id;
    saved.workspaces[0].pausedClusters = paused ? ["prod"] : [];
    loadTabsState.mockReturnValue(saved);
    await booted();
    if (paused) expect(connectCluster).not.toHaveBeenCalled();
    else {
      await waitFor(() => expect(connectCluster).toHaveBeenCalledWith("prod"));
      expect(connectCluster).toHaveBeenCalledTimes(1);
    }
  });

  it("probes a cluster when its overview is opened directly", async () => {
    await booted();
    act(() => { store.openTab("/overview", { clusterName: "prod" }); });
    await waitFor(() => expect(connectCluster).toHaveBeenCalledWith("prod"));
  });

  it("probes a pinned detail tab's own cluster, not the rail's (#834)", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
    loadTabsState.mockReturnValue(defaultState([ctx("prod"), ctx("stage")]));
    await booted();
    expect(store.activeCluster()).toBe("prod");
    act(() => { store.openTab("/k/stage/Node/-/worker-1", { clusterName: "stage" }); });
    await waitFor(() => expect(connectCluster).toHaveBeenCalledWith("stage"));
    expect(connectCluster).not.toHaveBeenCalledWith("prod");
  });

  it("pauses a pinned detail tab with its own cluster, not with the rail's (#834)", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
    loadTabsState.mockReturnValue(defaultState([ctx("prod"), ctx("stage")]));
    await booted();
    act(() => { store.openTab("/k/stage/Node/-/worker-1", { clusterName: "stage" }); });
    // What the rail does on a pick: relabel the whole strip for its cluster.
    act(() => { store.setActiveCluster("prod", "prod"); });
    const workspace = store.currentWorkspace().id;

    act(() => { store.setClusterPaused(workspace, "prod", true); });
    expect(screen.queryByText("stage is paused")).toBeNull();
    expect(screen.queryByText("prod is paused")).toBeNull();

    act(() => { store.setClusterPaused(workspace, "stage", true); });
    expect(screen.getByText("stage is paused")).toBeDefined();
  });

  it("keeps the agent console mounted when its explicitly scoped cluster is paused", async () => {
    await booted();
    act(() => { store.openTab("/agent", { clusterName: "prod" }); });
    expect(screen.getByRole("textbox", { name: "Console prompt" })).toBeDefined();
    act(() => { store.setClusterPaused(store.currentWorkspace().id, "prod", true); });
    expect(screen.getByRole("textbox", { name: "Console prompt" })).toBeDefined();
  });

  it("keeps the command bar on the agent screen where that screen has no agent to ask", async () => {
    isTauri.mockReturnValue(false);
    await booted();
    act(() => { store.openTab("/agent", { clusterName: "prod" }); });
    expect(screen.getByTestId("agent-desktop-only")).toBeDefined();
    expect(screen.getAllByRole("textbox", { name: "Console prompt" })).toHaveLength(1);
  });

  it("keeps the command bar on the agent screen where the assistant is off", async () => {
    setAssistantEnabled(false);
    try {
      await booted();
      act(() => { store.openTab("/agent", { clusterName: "prod" }); });
      expect(screen.getAllByRole("textbox", { name: "Console prompt" })).toHaveLength(1);
    } finally {
      setAssistantEnabled(true);
    }
  });

  it("does not contact configured clusters until the reader opens one", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
    await booted();
    expect(connectCluster).not.toHaveBeenCalled();
  });

  it("keeps a restored Home tab active after connecting", async () => {
    connectCluster.mockResolvedValue({ context: "prod", reachable: true });
    loadTabsState.mockReturnValue(defaultState([ctx("prod")]));
    await booted();
    expect(connectCluster).not.toHaveBeenCalled();
    expect(store.activeRoute()).toBe("/");
  });

  it("loads the cluster's saved sidebar groups before navigation mounts", async () => {
    localStorage.setItem(EXPANDED_KEY, JSON.stringify({ prod: ["network"], offline: ["workloads"] }));
    await booted();
    act(() => { store.openTab("/overview"); });
    expect(screen.getByRole("treeitem", { name: "Services" })).toBeDefined();
    expect(screen.queryByRole("treeitem", { name: "Pods" })).toBeNull();
    await userEvent.click(screen.getByRole("treeitem", { name: "Workloads" }));
    expect(JSON.parse(localStorage.getItem(EXPANDED_KEY)!)).toEqual({
      prod: ["network", "workloads"], offline: ["workloads"],
    });
  });

  it("builds a Default workspace from the contexts when nothing was saved", async () => {
    await booted();
    expect(store.getState().workspaces[0].name).toBe("Default");
    expect(store.getState().workspaces[0].clusters).toEqual(["prod"]);
  });

  it("restores a saved state and reconciles it against the contexts", async () => {
    const saved = defaultState([ctx("prod"), ctx("gone")]);
    saved.workspaces[0].tabs.push(makeTab("/k/pods"));
    loadTabsState.mockReturnValue(saved);
    await booted();
    expect(store.getState().workspaces[0].clusters).toEqual(["prod"]);
    expect(screen.getByRole("tab", { name: /Pods/ })).toBeDefined();
  });

  it("still boots when listing contexts fails", async () => {
    listContexts.mockResolvedValue({ error: "kubeconfig unreadable" });
    await booted();
    expect(store.getState().workspaces).toHaveLength(1);
    expect(store.getState().workspaces[0].clusters).toEqual([]);
  });

  it("keeps the saved workspaces untouched when the cluster list errors", async () => {
    const saved = {
      workspaces: [{ id: "w1", name: "Team", clusters: ["prod"], tabs: [makeTab("/")], activeId: "", closed: [] }],
      currentId: "w1",
    };
    saved.workspaces[0].activeId = saved.workspaces[0].tabs[0].id;
    loadTabsState.mockReturnValue(saved);
    listContexts.mockResolvedValue({ error: "kubeconfig unreadable" });
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    await screen.findByRole("tablist");
    // reconcile(saved, []) would have stripped "prod"; a transient failure must not.
    expect(store.currentWorkspace().clusters).toEqual(["prod"]);
  });

  it("shows a loading state rather than the wrong tabs before boot resolves", async () => {
    let resolve!: (v: unknown) => void;
    listContexts.mockReturnValue(new Promise((r) => (resolve = r)));
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    expect(screen.queryByRole("tablist")).toBeNull();
    // Awaited rather than read on the first paint, and that is the lock gate
    // above the boot check: it wraps this spinner as well as the band, so the
    // first thing on screen is its own launch check and the spinner follows
    // once the vault reports itself open. The window says which of the two it
    // is waiting on rather than showing one while doing the other.
    expect(await screen.findByText(/loading/i)).toBeDefined();
    // Still no tabs, which is the whole of what this test is for.
    expect(screen.queryByRole("tablist")).toBeNull();
    await act(async () => {
      resolve({ contexts: [] });
    });
  });

  it("still boots when reading the saved state throws", async () => {
    // `loadTabsState` guards its own storage, but the boot body is what has to
    // survive: an exception here rejected the IIFE, `setBooted(true)` never
    // ran, and the spinner stayed up forever with no Placeholder and no way
    // back to classic.
    loadTabsState.mockImplementation(() => {
      throw new DOMException("denied", "SecurityError");
    });
    await booted();
    expect(store.getState().workspaces[0].clusters).toEqual(["prod"]);
  });

  it("boots to a usable window when every saved workspace fails to parse and the cluster list also errors", async () => {
    // `parseStoredState` can legitimately return zero workspaces (every stored
    // one failed to parse). Before the fix, the `saved && outcome.error`
    // branch installed that raw — bypassing `reconcile`, the only thing that
    // restores a default workspace — and `currentWorkspace()` returning
    // `undefined` threw at render.
    loadTabsState.mockReturnValue({ workspaces: [], currentId: "gone" });
    listContexts.mockResolvedValue({ error: "kubeconfig unreadable" });
    await booted();
    expect(store.getState().workspaces.length).toBeGreaterThan(0);
    expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined();
  });

  it("treats an empty saved main state as missing when seeding a context window", async () => {
    window.history.replaceState({}, "", "/?context=stage");
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
    loadTabsState.mockImplementation((_a?: unknown, _b?: unknown, label?: string) => {
      if (label === "main") return { workspaces: [], currentId: "gone" };
      return null;
    });
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} windowLabel="ctx-stage" />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
    expect(store.activeCluster()).toBe("stage");
    window.history.replaceState({}, "", "/");
  });

  /**
   * `?context=` is a context KEY, not a `stableId`.
   *
   * A kubeconfig `a` declaring `b#c` and a kubeconfig `a#b` declaring `c`
   * produce the same stable id, so resolving the query by that could open this
   * window on the wrong cluster — and the second of the pair could not be
   * opened at all, since its window label collided too (#623). Both clusters
   * below share a stable id; only their keys tell them apart.
   */
  it("resolves ?context= by key, so two clusters sharing a stable id do not swap", async () => {
    const first = { ...ctx("dup", "left"), key: "a#b%23c" };
    const second = { ...ctx("dup", "right"), key: "a%23b#c" };
    window.history.replaceState({}, "", `/?context=${encodeURIComponent(second.key)}`);
    listContexts.mockResolvedValue({ contexts: [first, second] });
    loadTabsState.mockReturnValue(null);
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} windowLabel="ctx-right" />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
    expect(store.getState().workspaces.find((w) => w.id === store.getState().currentId)?.tabs.map((t) => t.sub))
      .toContain("right");
    // Matching the query by key is undone if the active cluster — a stable
    // id the pair shares — then resolves to the first of them: every
    // cluster-scoped screen in this window would read and act on `left`.
    expect(store.activeCluster()).toBe("dup");
    expect(contextFor(store.activeCluster())?.key).toBe(second.key);
    expect(contextFor(store.activeCluster())?.name).toBe("right");
    window.history.replaceState({}, "", "/");
  });

  it("applies a pending ?context= after a later successful listing", async () => {
    window.history.replaceState({}, "", "/?context=stage");
    listContexts.mockResolvedValue({ error: "kubeconfig unreadable" });
    const main = defaultState([ctx("prod"), ctx("stage")]);
    const stray = makeTab("/workloads", { clusterName: "prod" });
    main.workspaces[0].tabs.push(stray);
    main.workspaces[0].activeId = stray.id;
    loadTabsState.mockImplementation((_a?: unknown, _b?: unknown, label?: string) => {
      if (label === "main") return main;
      return null;
    });
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} windowLabel="ctx-stage" />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
    expect(store.activeCluster()).not.toBe("stage");
    expect(store.activeCluster()).toBeNull();
    expect(store.getState().workspaces[0].clusters).toEqual([]);
    expect(store.getState().workspaces[0].tabs.map((t) => t.route)).toEqual(["/"]);
    await act(async () => {
      setContexts([ctx("prod"), ctx("stage")]);
    });
    await waitFor(() => expect(store.activeCluster()).toBe("stage"));
    expect(store.getState().workspaces[0].tabs.map((t) => t.route)).toEqual(["/", "/overview"]);
    window.history.replaceState({}, "", "/");
  });

  it("does not activate another cluster when ?context= is absent from a successful listing", async () => {
    window.history.replaceState({}, "", "/?context=gone");
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
    loadTabsState.mockReturnValue(null);
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} windowLabel="ctx-gone" />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
    expect(store.activeCluster()).toBeNull();
    expect(store.getState().workspaces[0].clusters).toEqual([]);
    window.history.replaceState({}, "", "/");
  });

  it("does not promote another cluster when saved state loses its ?context= target", async () => {
    window.history.replaceState({}, "", "/?context=gone");
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
    const saved = defaultState([ctx("gone"), ctx("prod")]);
    saved.workspaces[0].activeCluster = "gone";
    loadTabsState.mockReturnValue(saved);
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} windowLabel="ctx-gone" />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
    expect(store.activeCluster()).toBeNull();
    expect(store.getState().workspaces[0].clusters).toEqual([]);
    window.history.replaceState({}, "", "/");
  });

  it("boots to a live window when the saved currentId names a workspace that did not parse and the cluster list also errors", async () => {
    // The sibling of the case above, and the one that branch is a condition
    // short of: `parseStoredState` drops a malformed workspace on its own and
    // never checks `currentId` against the survivors, so a document can
    // arrive with workspaces AND a `currentId` naming none of them.
    // `currentWorkspace()` falls back to `workspaces[0]`, so the strip drew
    // in full — while every action routed through `patchCurrent` looked up
    // the dangling id, found nothing, and returned. The rail could not switch
    // cluster, Cmd+T did nothing, and no `emit` meant nothing was persisted.
    const saved = {
      workspaces: [
        { id: "w1", name: "Team", clusters: ["prod", "stage"], tabs: [makeTab("/")], activeId: "", closed: [] },
      ],
      currentId: "w2-did-not-parse",
    };
    saved.workspaces[0].activeId = saved.workspaces[0].tabs[0].id;
    loadTabsState.mockReturnValue(saved);
    listContexts.mockResolvedValue({ error: "kubeconfig unreadable" });
    await booted();

    act(() => store.setActiveCluster("stage"));
    expect(store.activeCluster()).toBe("stage");
    act(() => store.openTab("/k/pods"));
    expect(screen.getByRole("tab", { name: /Pods/ })).toBeDefined();
    // The saved clusters are still trusted: this repair is not `reconcile`.
    expect(store.currentWorkspace().clusters).toEqual(["prod", "stage"]);
  });

  it("boots with a persisted detail tab whose route cannot be decoded", async () => {
    // `parseDetailRoute` runs DURING RENDER on every restored tab, through
    // both `describe` (the strip's title) and `screenFor` (the body). A
    // `URIError` there is not a bad tab: it is this window failing to mount
    // at all, off one corrupted string in storage. The same property
    // `Logs.test.tsx` pins for the five-segment logs parser next door.
    const saved = defaultState([ctx("prod")]);
    saved.workspaces[0].tabs.push(makeTab("/k/Pod/default/%zz"));
    loadTabsState.mockReturnValue(saved);
    await booted();
    expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined();
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/k/Pod/default/%zz")).toBe(true);
  });

  it("saves on every store change after boot, and flushes on unload", async () => {
    await booted();
    expect(installFlushOnUnload).toHaveBeenCalled();
    act(() => store.openTab("/k/pods"));
    expect(scheduleSave).toHaveBeenCalledWith(store.getState(), undefined, undefined, "main");
  });

  it("flushes the debounced save when it unmounts", async () => {
    // Unmounting mid-debounce — the gallery round trip, a design switch —
    // dropped up to 300ms of changes: the unload listener never fires, so
    // taking it off without writing threw the pending state away.
    const view = render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
    act(() => store.openTab("/k/pods"));
    expect(flushSave).not.toHaveBeenCalled();
    view.unmount();
    expect(flushSave).toHaveBeenCalled();
  });
});

describe("Window marks", () => {
  it("loads stored cluster marks at boot, so a colour set before this launch is not lost", async () => {
    localStorage.setItem(
      MARKS_KEY,
      JSON.stringify({ prod: { name: "prod", short: "PR", color: "var(--ok)", mark: "text", withText: true } }),
    );
    await booted();
    expect(getMark("prod", "prod").color).toBe("var(--ok)");
  });

  it("setting one cluster's mark does not erase another cluster's stored entry", async () => {
    // Before the fix, the module started at `marks = {}` (nothing had ever
    // loaded it), so the first `setMark` spread over an empty record and
    // persisted that — every other cluster's stored mark vanished from disk.
    localStorage.setItem(
      MARKS_KEY,
      JSON.stringify({ prod: { name: "prod", short: "PR", color: "var(--ok)", mark: "text", withText: true } }),
    );
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("dev")] });
    await booted();
    act(() => setMark("dev", { ...defaultMark("dev"), color: "var(--warn)" }));
    const stored = JSON.parse(localStorage.getItem("srelens.contextProfiles")!);
    expect(stored.prod.color).toBe("var(--ok)");
    expect(stored.dev.color).toBe("var(--warn)");
  });

  it("marks cross-cluster detail tabs with each cluster's colour and follows later mark changes", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
    loadTabsState.mockReturnValue(defaultState([ctx("prod"), ctx("stage")]));
    await booted();

    act(() => {
      setMark("prod", { ...defaultMark("prod"), color: "var(--mark-teal)" });
      setMark("stage", { ...defaultMark("stage"), color: "var(--mark-orange)" });
      store.openTab("/k/prod/Node/-/worker-1", { clusterName: "prod" });
      store.openTab("/k/stage/Node/-/worker-1", { clusterName: "stage" });
    });

    const marker = (name: string) =>
      screen.getByRole("tab", { name }).querySelector<HTMLElement>('[data-slot="tab-cluster-color"]');
    expect(marker("worker-1 · prod")?.style.background).toBe("var(--mark-teal)");
    expect(marker("worker-1 · stage")?.style.background).toBe("var(--mark-orange)");

    act(() => setMark("stage", { ...defaultMark("stage"), color: "var(--mark-purple)" }));
    expect(marker("worker-1 · stage")?.style.background).toBe("var(--mark-purple)");
    expect(marker("worker-1 · prod")?.style.background).toBe("var(--mark-teal)");
  });

  it("uses the active context's identity when two contexts have the same name", async () => {
    const first = ctx("first", "shared");
    const second = ctx("second", "shared");
    listContexts.mockResolvedValue({ contexts: [first, second] });
    const saved = defaultState([first, second]);
    saved.workspaces[0].activeCluster = second.stableId;
    loadTabsState.mockReturnValue(saved);
    await booted();

    act(() => {
      setMark(first.stableId, { ...defaultMark(first.name), color: "var(--mark-teal)" });
      setMark(second.stableId, { ...defaultMark(second.name), color: "var(--mark-orange)" });
      // The strip writes the cluster only where its tabs are on more than one.
      store.openTab("/k/first/Node/-/worker-1");
      store.openTab("/k/pods", { clusterName: second.name });
    });

    const tab = screen.getByRole("tab", { name: "Pods · shared (second)" });
    expect(tab.querySelector<HTMLElement>('[data-slot="tab-cluster-color"]')?.style.background).toBe("var(--mark-orange)");
    expect(tab.querySelector(".tab-sub")?.textContent).toBe("shared (second)");
  });

  it("resolves an extension operation's context key instead of borrowing the rail", async () => {
    const prod = ctx("prod");
    const stage = { ...ctx("stage"), key: "stage-key" };
    listContexts.mockResolvedValue({ contexts: [prod, stage] });
    loadTabsState.mockReturnValue(defaultState([prod, stage]));
    await booted();

    act(() => {
      setMark(prod.stableId, { ...defaultMark(prod.name), color: "var(--mark-teal)" });
      setMark(stage.stableId, { ...defaultMark(stage.name), color: "var(--mark-orange)" });
      store.openTab("/k/prod/Node/-/worker-1", { clusterName: prod.name });
      store.openTab(extensionOperationRoute(stage.key, "ext", 1, "scan"));
    });

    const tab = screen.getByRole("tab", { name: "Scan · stage" });
    expect(tab.querySelector<HTMLElement>('[data-slot="tab-cluster-color"]')?.style.background).toBe("var(--mark-orange)");
  });

  it("never colours a legacy extension route by a replaceable display name", async () => {
    const original = ctx("original-id", "cluster/a");
    listContexts.mockResolvedValue({ contexts: [original] });
    loadTabsState.mockReturnValue(defaultState([original]));
    await booted();

    act(() => {
      setMark(original.stableId, { ...defaultMark(original.name), color: "var(--mark-teal)" });
      store.openTab(extensionRoute("cluster/a", "ext", "overview"), { clusterName: original.name });
    });

    const legacyTab = () => screen.getByRole("tab", { name: "overview · cluster/a" });
    expect(legacyTab().querySelector('[data-slot="tab-cluster-color"]')).toBeNull();

    // ExtensionPage remembers the original key when this legacy route first
    // resolves. If a later listing renames that context and gives its old name
    // to another one, a stateless lookup by name would colour the tab as the
    // replacement even though the mounted page remains on the original.
    const renamed = { ...original, name: "first/cluster/a" };
    const replacement = ctx("replacement-id", "cluster/a");
    act(() => {
      setContexts([renamed, replacement]);
      setMark(replacement.stableId, { ...defaultMark(replacement.name), color: "var(--mark-orange)" });
    });
    expect(legacyTab().querySelector('[data-slot="tab-cluster-color"]')).toBeNull();
  });

  it("writes the context beside colliding custom names so same-title tabs remain distinguishable", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
    loadTabsState.mockReturnValue(defaultState([ctx("prod"), ctx("stage")]));
    await booted();

    act(() => {
      setMark("prod", { ...defaultMark("prod"), name: "Production", color: "var(--mark-teal)" });
      setMark("stage", { ...defaultMark("stage"), name: "Production", color: "var(--mark-orange)" });
      store.openTab("/k/prod/Node/-/worker-1", { clusterName: "prod" });
      store.openTab("/k/stage/Node/-/worker-1", { clusterName: "stage" });
    });

    const prod = screen.getByRole("tab", { name: "worker-1 · Production (prod)" });
    const stage = screen.getByRole("tab", { name: "worker-1 · Production (stage)" });
    expect(prod.querySelector(".tab-sub")?.textContent).toBe("Production (prod)");
    expect(stage.querySelector(".tab-sub")?.textContent).toBe("Production (stage)");
    expect(prod.querySelector<HTMLElement>('[data-slot="tab-cluster-color"]')?.style.background).toBe("var(--mark-teal)");
    expect(stage.querySelector<HTMLElement>('[data-slot="tab-cluster-color"]')?.style.background).toBe("var(--mark-orange)");
  });
});

describe("Window cluster list error", () => {
  it("surfaces a failed cluster list to the rail instead of just leaving it empty", async () => {
    listContexts.mockResolvedValue({ error: "kubeconfig unreadable" });
    await booted();
    expect(screen.getByRole("img", { name: "kubeconfig unreadable" })).toBeDefined();
  });

  it("hands the reason to the store, so the screens can say it too and not blame the reader", async () => {
    listContexts.mockResolvedValue({ error: "kubeconfig unreadable" });
    await booted();
    expect(getContextsStatus()).toBe("failed");
    expect(getContextsError()).toBe("kubeconfig unreadable");
  });

  it("treats a listing that rejects as a failed listing, not as a cluster-less kubeconfig", async () => {
    // The `outcome.error` path was the only one being reported. A rejection
    // left the store reading "listed, and there are none" — which is the
    // reader's-fault sentence again, for a failure they cannot act on.
    listContexts.mockRejectedValue(new Error("kubeconfig unreadable"));
    await booted();
    expect(getContextsStatus()).toBe("failed");
    expect(getContextsError()).toContain("kubeconfig unreadable");
    expect(screen.getByRole("img", { name: /kubeconfig unreadable/ })).toBeDefined();
  });

  it("keeps a listing that worked out of the failed state when the workspaces are what fail", async () => {
    loadTabsState.mockImplementation(() => {
      throw new Error("storage refuses reads");
    });
    await booted();
    expect(getContextsStatus()).toBe("loaded");
    expect(getContextsError()).toBe("");
  });
});

describe("Window strip", () => {
  it("renders every tab and shows only the active one's body", async () => {
    await booted();
    act(() => store.openTab("/k/pods", { clusterName: "prod" }));
    expect(screen.getAllByRole("tab")).toHaveLength(2);
    // Both bodies are mounted; only the active is visible.
    const headings = screen.getAllByRole("heading", { level: 1, hidden: true });
    expect(headings.map((h) => h.textContent)).toEqual(["Home", "Pods"]);
    expect(screen.getAllByRole("heading", { level: 1 })).toHaveLength(1);
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("Pods");
  });

  it("selecting a tab switches the body", async () => {
    await booted();
    act(() => store.openTab("/k/pods"));
    await userEvent.click(screen.getByRole("tab", { name: /Home/ }));
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("Home");
  });

  it("closing a tab goes through the store", async () => {
    await booted();
    act(() => store.openTab("/k/pods"));
    await userEvent.click(screen.getByRole("button", { name: /close pods/i }));
    expect(store.currentWorkspace().tabs).toHaveLength(1);
  });

  it("new tab opens the home route as a second tab", async () => {
    await booted();
    await userEvent.click(screen.getByRole("button", { name: /new tab/i }));
    expect(store.currentWorkspace().tabs.map((t) => t.route)).toEqual(["/", "/"]);
  });

  it("keeps new Home tabs app-scoped even when a cluster is active", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod", "prod-eu")] });
    await booted();
    await userEvent.click(screen.getByRole("button", { name: /new tab/i }));
    const opened = store.currentWorkspace().tabs.at(-1)!;
    expect(opened.sub).toBeUndefined();
  });

  it("hands the Placeholder the way back to classic, with the cluster", async () => {
    const onOpenInClassic = vi.fn();
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={onOpenInClassic} />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
    // A route no screen answers: only a tab persisted long ago still has it.
    act(() => store.openTab("/resources/web-1/forward"));
    await userEvent.click(screen.getByRole("button", { name: /open in classic/i }));
    expect(onOpenInClassic).toHaveBeenCalledWith("/resources/web-1/forward", "prod");
  });

  /**
   * #101. The strip is about the ACTIVE TAB's cluster: the one pinned in a
   * detail route, else the rail's for a cluster-scoped route, else none.
   * `loadTabsState` is this file's spy, so protection's read of main's save
   * gets the same document boot did.
   */
  it("says above the tab when the tab's own cluster is protected", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
    const saved = defaultState([ctx("prod"), ctx("stage")]);
    const production = defaultState([ctx("stage")]).workspaces[0];
    production.name = "Production";
    production.protected = true;
    saved.workspaces.push(production);
    loadTabsState.mockReturnValue(saved);
    await booted();
    const note = () => screen.queryByRole("note");
    const copy = "stage is protected (workspace Production). Changes ask you to type its name.";

    // A detail tab pinned to the protected cluster, with the rail on prod.
    act(() => { store.openTab("/k/stage/Node/-/worker-1", { clusterName: "stage" }); });
    expect(note()?.textContent).toBe(copy);
    // Between the tab strip and the tab bodies.
    const tablist = screen.getByRole("tablist", { name: "Open tabs" });
    const home = screen.getByRole("heading", { level: 1, name: "Home", hidden: true });
    expect(tablist.compareDocumentPosition(note()!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(note()!.compareDocumentPosition(home) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    // A cluster-scoped tab on the rail's cluster, which is not protected.
    act(() => { store.openTab("/overview", { clusterName: "prod" }); });
    expect(note()).toBeNull();

    // The reverse: the rail on the protected cluster, a detail tab pinned to the other.
    act(() => { store.setActiveCluster("stage", "stage"); });
    expect(note()?.textContent).toBe(copy);
    act(() => { store.openTab("/k/prod/Node/-/worker-2", { clusterName: "prod" }); });
    expect(note()).toBeNull();

    // An app route, with the rail still on the protected cluster.
    act(() => { store.activateTab(store.currentWorkspace().tabs.find((t) => t.route === "/")!.id); });
    expect(note()).toBeNull();
  });

  /**
   * #101. An app's page names its cluster in its route, independent of the
   * rail (`ExtensionPage`), by a context key that is not the name. The strip
   * follows the route, which `Window` can only do by handing the strip the
   * contexts to resolve the key against.
   */
  it("says it over an app tab for the cluster the tab names, not the rail's", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), { ...ctx("stage"), key: "stage-key" }] });
    const saved = defaultState([ctx("prod"), ctx("stage")]);
    const production = defaultState([ctx("stage")]).workspaces[0];
    production.name = "Production";
    production.protected = true;
    saved.workspaces.push(production);
    loadTabsState.mockReturnValue(saved);
    await booted();
    const note = () => screen.queryByRole("note");
    const copy = "stage is protected (workspace Production). Changes ask you to type its name.";

    // The protected cluster's page, with the rail on prod.
    act(() => { store.openTab(extensionClusterRoute("stage-key", "ext", "overview"), { clusterName: "stage" }); });
    expect(note()?.textContent).toBe(copy);

    // The reverse: the rail on the protected cluster, an app tab for the other.
    act(() => { store.setActiveCluster("stage", "stage"); });
    act(() => { store.openTab(extensionClusterRoute("prod", "ext", "overview"), { clusterName: "prod" }); });
    expect(note()).toBeNull();
  });
});

describe("Window — each tab's namespace selection", () => {
  it("gives every tab body its own selection, so narrowing one tab leaves another on the same cluster alone", async () => {
    await booted();
    act(() => store.openTab("/ns-probe-a"));
    act(() => store.openTab("/ns-probe-b"));
    // Tab b is in front; tab a stays mounted behind it.
    await userEvent.click(screen.getByRole("button", { name: "narrow /ns-probe-b" }));

    expect(screen.getByTestId("namespaces /ns-probe-b").textContent).toBe("payments");
    expect(screen.getByTestId("namespaces /ns-probe-a").textContent).toBe("");
    const tabFor = (route: string) => store.currentWorkspace().tabs.find((t) => t.route === route)!;
    expect(tabFor("/ns-probe-b").namespaces).toEqual({ prod: ["payments"] });
    expect(tabFor("/ns-probe-a").namespaces).toBeUndefined();
  });
});

describe("Window — the console dock's scope", () => {
  /** Reads `useConsole().scope` back for a test to see — `Window` writes it,
   *  nothing in `Window` itself reads it back, so a probe is the only way to
   *  observe the effect actually firing. */
  function ScopeProbe() {
    const { scope } = useConsole();
    return <span data-testid="scope-probe">{scope}</span>;
  }

  async function bootedWithScope() {
    render(
      <ConsoleProvider>
        <ScopeProbe />
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
  }

  it("scopes the dock to the active cluster on boot, then to a resource once one is open", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod", "prod-eu")] });
    await bootedWithScope();
    // The home route is `pinned` (`agentSuggestions.ts`'s own doc), so it
    // contributes no subject of its own — bare `prod-eu`, not `prod-eu / control room`.
    expect(screen.getByTestId("scope-probe").textContent).toBe("prod-eu");
    act(() => store.openTab("/k/Deployment/checkout/api", { clusterName: "prod-eu" }));
    await waitFor(() => expect(screen.getByTestId("scope-probe").textContent).toBe("prod-eu / api"));
  });

  it("re-scopes the dock when the active cluster changes, not only the route", async () => {
    listContexts.mockResolvedValue({
      contexts: [ctx("prod", "prod-eu"), ctx("stage", "stage-eu")],
    });
    await bootedWithScope();
    expect(screen.getByTestId("scope-probe").textContent).toBe("prod-eu");
    act(() => store.setActiveCluster("stage", "stage-eu"));
    // A cluster looked at for the first time opens on its overview (#908),
    // so the dock is about that cluster's overview, not only the cluster.
    await waitFor(() => expect(screen.getByTestId("scope-probe").textContent).toBe("stage-eu / cluster overview"));
  });
});

describe("Window accelerators", () => {
  it("binds ⌘T to an app-wide Home tab", async () => {
    await booted();
    fireEvent.keyDown(window, { key: "t", metaKey: true });
    const tabs = store.currentWorkspace().tabs;
    expect(tabs).toHaveLength(2);
    expect(tabs.at(-1)!.sub).toBeUndefined();
  });

  it("⌘W closes the active tab and ⌘⇧T reopens it", async () => {
    await booted();
    act(() => store.openTab("/k/pods"));
    fireEvent.keyDown(window, { key: "w", metaKey: true });
    expect(store.currentWorkspace().tabs).toHaveLength(1);
    expect(store.currentWorkspace().closed).toHaveLength(1);
    fireEvent.keyDown(window, { key: "T", metaKey: true, shiftKey: true });
    expect(store.currentWorkspace().tabs).toHaveLength(2);
  });

  it("⌥← goes back to the tab before and ⌥→ forward again", async () => {
    await booted();
    const home = store.currentWorkspace().activeId;
    act(() => store.openTab("/k/pods"));
    const pods = store.currentWorkspace().activeId;
    fireEvent.keyDown(window, { key: "ArrowLeft", altKey: true });
    expect(store.currentWorkspace().activeId).toBe(home);
    fireEvent.keyDown(window, { key: "ArrowRight", altKey: true });
    expect(store.currentWorkspace().activeId).toBe(pods);
  });

  it("does nothing on Ctrl+W while Apple, since that chord belongs to the terminal", async () => {
    await booted();
    act(() => store.openTab("/k/pods"));
    fireEvent.keyDown(window, { key: "w", ctrlKey: true });
    expect(store.currentWorkspace().tabs).toHaveLength(2);
  });

  /**
   * #374 item 4: on macOS the menu's own Close item owns ⌘W
   * (`install_macos_menu`, lib.rs), so the webview never sees the keydown; the
   * host says `close-active-tab` instead, as classic listens for.
   */
  it("closes the active tab when the macOS menu's Close says so, as ⌘W does", async () => {
    await booted();
    act(() => store.openTab("/k/pods"));
    closeFromMenu();
    expect(store.currentWorkspace().tabs.map((t) => t.route)).toEqual(["/"]);
    expect(store.currentWorkspace().closed).toHaveLength(1);
    expect(closeCurrentWindow).not.toHaveBeenCalled();
  });

  it("closes the window when the menu's Close lands on the last tab, as classic does", async () => {
    await booted();
    expect(store.currentWorkspace().tabs).toHaveLength(1);
    closeFromMenu();
    expect(closeCurrentWindow).toHaveBeenCalledTimes(1);
    expect(store.currentWorkspace().tabs).toHaveLength(1);
  });

  it("logs a refused window close rather than leaving it unhandled", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      closeCurrentWindow.mockRejectedValueOnce(new Error("window close not allowed"));
      await booted();
      closeFromMenu();
      await waitFor(() =>
        expect(logged).toHaveBeenCalledWith(
          "the window could not be closed:",
          expect.any(String),
          expect.objectContaining({ message: "window close not allowed" }),
        ),
      );
    } finally {
      logged.mockRestore();
    }
  });

  it("leaves the window open when ⌘W reaches the webview on the last tab", async () => {
    await booted();
    fireEvent.keyDown(window, { key: "w", metaKey: true });
    expect(closeCurrentWindow).not.toHaveBeenCalled();
  });

  it("stops hearing the menu's Close when the window goes", async () => {
    await booted();
    expect(bus.get("close-active-tab")?.size).toBe(1);
    cleanup();
    expect(bus.get("close-active-tab")?.size ?? 0).toBe(0);
  });

  it("does not hear the menu's Close while inactive, as ⌘W is not heard", async () => {
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} active={false} />
      </ConsoleProvider>,
    );
    await screen.findByRole("heading", { level: 1, name: "Home" });
    expect(bus.get("close-active-tab")?.size ?? 0).toBe(0);
  });

  it("does not listen for the menu's Close in a browser, which has no such menu", async () => {
    isTauri.mockReturnValue(false);
    await booted();
    expect(bus.get("close-active-tab")?.size ?? 0).toBe(0);
  });

  it("binds nothing while inactive, and takes the chrome down but not the bodies", async () => {
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} active={false} />
      </ConsoleProvider>,
    );
    await screen.findByRole("heading", { level: 1, name: "Home" });
    expect(screen.queryByRole("tablist")).toBeNull();
    fireEvent.keyDown(window, { key: "t", metaKey: true });
    expect(store.currentWorkspace().tabs).toHaveLength(1);
  });

  it("does not probe workspace clusters at boot", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("dev")] });
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    await screen.findByRole("tablist");
    expect(connectCluster).not.toHaveBeenCalled();
  });

  it("probes a configured cluster when Home adds it to the workspace", async () => {
    const saved = defaultState([ctx("prod")]);
    loadTabsState.mockReturnValue(saved);
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("dev")] });
    await booted();
    expect(connectCluster).not.toHaveBeenCalled();
    act(() => openCluster(ctx("dev")));
    await waitFor(() => expect(connectCluster).toHaveBeenCalledWith("dev"));
  });

  it("offers Close others on a tab's context menu", async () => {
    await booted();
    act(() => store.openTab("/k/pods", { clusterName: "prod" }));
    act(() => store.openTab("/events"));
    fireEvent.contextMenu(screen.getByRole("tab", { name: /Pods/ }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Close others" }));
    // The pinned home tab survives by design; /events is what "others" means.
    expect(store.currentWorkspace().tabs.map((t) => t.route)).toEqual(["/", "/k/pods"]);
  });

  it("marks every close item as destructive", async () => {
    await booted();
    act(() => store.openTab("/k/pods", { clusterName: "prod" }));
    fireEvent.contextMenu(screen.getByRole("tab", { name: /Pods/ }));
    for (const name of ["Close", "Close others", "Close to the right", "Close all"]) {
      const item = await screen.findByRole("menuitem", { name });
      expect(item.getAttribute("data-danger")).toBe("true");
    }
  });

  it("zooms via the shared helper under Tauri, and eats the keystroke", async () => {
    await booted();
    const notCancelled = fireEvent.keyDown(window, { key: "=", metaKey: true });
    expect(zoomSpy).toHaveBeenCalledWith("in");
    // `false` means preventDefault() was called on a cancelable event.
    expect(notCancelled).toBe(false);
  });

  it("leaves ⌘W alone in web mode too — the browser owns it, and closing the tab under it would look like data loss", async () => {
    // A browser delivers ⌘W without letting the page cancel it; if `closeTab`
    // still ran here, `installFlushOnUnload` would persist the close as the
    // page unloads and the tab would be missing on the next visit.
    isTauri.mockReturnValue(false);
    await booted();
    act(() => store.openTab("/k/pods"));
    const notCancelled = fireEvent.keyDown(window, { key: "w", metaKey: true });
    expect(store.currentWorkspace().tabs).toHaveLength(2);
    expect(notCancelled).toBe(true);
  });

  it("opens a terminal for the active cluster on ⌘J, and eats the keystroke", async () => {
    clusterTerminal.open.mockReset();
    await booted();
    const notCancelled = fireEvent.keyDown(window, { key: "j", metaKey: true });
    expect(clusterTerminal.open).toHaveBeenCalledTimes(1);
    expect(clusterTerminal.open.mock.calls[0][0]).toMatchObject({
      stableId: store.activeCluster(),
    });
    expect(notCancelled).toBe(false);
  });

  it("opens nothing on ⌘J where the status bar offers no terminal", async () => {
    clusterTerminal.open.mockReset();
    clusterTerminal.can = false;
    await booted();
    fireEvent.keyDown(window, { key: "j", metaKey: true });
    clusterTerminal.can = true;
    expect(clusterTerminal.open).not.toHaveBeenCalled();
  });

  it("leaves Ctrl+J to the browser in web mode, which has no local shell", async () => {
    clusterTerminal.open.mockReset();
    isTauri.mockReturnValue(false);
    isApplePlatform.mockReturnValue(false);
    await booted();
    const notCancelled = fireEvent.keyDown(window, { key: "j", ctrlKey: true });
    expect(clusterTerminal.open).not.toHaveBeenCalled();
    expect(notCancelled).toBe(true);
  });

  it("draws the question a held shell waits on, in the window's band (#101)", async () => {
    const hold = (pending: PendingClusterTerminal | null) =>
      act(() => {
        clusterTerminal.pending = pending;
        for (const listener of clusterTerminal.listeners) listener();
      });
    await booted();
    try {
      hold({ cluster: ctx("prod"), namespace: undefined, tab: store.currentWorkspace().activeId, inPanel: true });
      expect(await screen.findByRole("button", { name: "Open terminal" })).toBeDefined();
    } finally {
      hold(null);
    }
  });

  it("counts the launch and asks for the star count once, after boot", async () => {
    starOnGitHub.countLaunch.mockClear();
    starOnGitHub.useStarCountRefresh.mockClear();
    await booted();
    expect(starOnGitHub.countLaunch).toHaveBeenCalledTimes(1);
    // Kept current from boot on, and not before: settings are not readable yet.
    expect(starOnGitHub.useStarCountRefresh).toHaveBeenLastCalledWith(true);
    expect(starOnGitHub.useStarCountRefresh.mock.calls[0]).toEqual([false]);
  });

  it("leaves the browser's own zoom alone in web mode", async () => {
    // Core's uiScale doc: in a browser the native zoom already does this, so
    // the accelerator must neither dispatch nor preventDefault — a suppressed
    // keystroke that does nothing is worse than one left alone.
    isTauri.mockReturnValue(false);
    await booted();
    const notCancelled = fireEvent.keyDown(window, { key: "=", metaKey: true });
    expect(zoomSpy).not.toHaveBeenCalled();
    expect(notCancelled).toBe(true);
  });
});

describe("Window new workspace", () => {
  it("pins the drawer inside the row, not as a sibling of the status bar", async () => {
    await booted();
    await userEvent.click(screen.getByRole("button", { name: /Default/ }));
    await userEvent.click(await screen.findByRole("button", { name: "New workspace" }));
    const drawer = await screen.findByRole("complementary", { name: "Details" });
    // The row is the middle band that holds Rail/Nav/the tab column — an exact
    // class match, since that string is unique to it. `relative` joined it when
    // §25's cover was mounted here: the cover is `absolute inset-0` inside this
    // band rather than `fixed`, because the titlebar and the status bar are not
    // part of what a lock replaces.
    const row = document.querySelector('div[class="relative flex min-h-0 flex-1"]');
    expect(row).not.toBeNull();
    expect(drawer.parentElement).toBe(row);
  });

  it("creates a workspace from the switcher with the name typed and the clusters picked", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("dev")] });
    await booted();
    await userEvent.click(screen.getByRole("button", { name: /Default/ }));
    await userEvent.click(await screen.findByRole("button", { name: "New workspace" }));
    await userEvent.type(screen.getByRole("textbox", { name: "Workspace name" }), "Team");
    // Both clusters start picked; unticking "prod" leaves only "dev".
    await userEvent.click(screen.getByRole("checkbox", { name: "prod" }));
    await userEvent.click(screen.getByRole("button", { name: "Create" }));
    expect(createWorkspaceSpy).toHaveBeenCalledWith("Team", ["dev"]);
    expect(store.currentWorkspace().name).toBe("Team");
    expect(store.currentWorkspace().clusters).toEqual(["dev"]);
  });
});

describe("Window contexts", () => {
  it("fills the contexts store at boot, so a screen can resolve the active cluster", async () => {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("dev")] });
    await booted();
    expect(contextFor("prod")?.name).toBe("prod");
  });

  it("passes the configured kubeconfig files to listContexts", async () => {
    await booted();
    expect(listContexts).toHaveBeenCalledWith(["/home/u/.kube/config", "/home/u/.kube/other"]);
  });
});

/**
 * #374 item 3: an edit made outside srelens — `kubectl config use-context`, a
 * file dropped into the kubeconfig folder — reaches the window only as the
 * host watcher's `kubeconfig-changed` (`lib.rs`). Classic re-lists on it; this
 * window kept its boot listing until a reader pressed Refresh.
 */
describe("Window — an outside kubeconfig edit", () => {
  function kubeconfigChanged() {
    act(() => {
      for (const handler of bus.get("kubeconfig-changed") ?? []) handler(null);
    });
  }

  it("lists the contexts again, with the configured files, when the host says the kubeconfig changed", async () => {
    await booted();
    listContexts.mockClear().mockResolvedValue({ contexts: [ctx("prod"), ctx("dev")] });
    kubeconfigChanged();
    await waitFor(() => expect(contextFor("dev")?.name).toBe("dev"));
    expect(listContexts).toHaveBeenCalledWith(["/home/u/.kube/config", "/home/u/.kube/other"]);
  });

  it("keeps the clusters it has when that listing fails, and says why", async () => {
    await booted();
    listContexts.mockResolvedValue({ error: "kubeconfig unreadable" });
    kubeconfigChanged();
    await waitFor(() => expect(getContextsStatus()).toBe("failed"));
    expect(getContextsError()).toBe("kubeconfig unreadable");
    expect(contextFor("prod")?.name).toBe("prod");
  });

  it("keeps the newer listing when an older one answers after it", async () => {
    await booted();
    // Each listing answers only when told to, with the file as it stood when
    // that listing began.
    const file = { contexts: [ctx("prod"), ctx("dev")] };
    const answers: Array<() => void> = [];
    listContexts.mockImplementation(() => {
      const seen = file.contexts;
      return new Promise((resolve) => answers.push(() => resolve({ contexts: seen })));
    });
    kubeconfigChanged();
    await waitFor(() => expect(answers).toHaveLength(1));
    file.contexts = [ctx("prod"), ctx("dev"), ctx("stage")];
    kubeconfigChanged();
    await waitFor(() => expect(answers).toHaveLength(2));
    await act(async () => answers[1]());
    await act(async () => answers[0]());
    expect(contextFor("stage")?.name).toBe("stage");
  });

  it("lists again once boot is done when the kubeconfig changed while boot was listing", async () => {
    let answerBoot!: () => void;
    listContexts.mockImplementationOnce(
      () => new Promise((resolve) => (answerBoot = () => resolve({ contexts: [ctx("prod")] }))),
    );
    // The file after the edit.
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("dev")] });
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(listContexts).toHaveBeenCalledTimes(1));
    kubeconfigChanged();
    await act(async () => answerBoot());
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
    await waitFor(() => expect(contextFor("dev")?.name).toBe("dev"));
    // Boot's listing and one for the edit: none started under boot's feet.
    expect(listContexts).toHaveBeenCalledTimes(2);
  });

  it("stops listening when the window goes", async () => {
    await booted();
    expect(bus.get("kubeconfig-changed")?.size).toBe(1);
    cleanup();
    expect(bus.get("kubeconfig-changed")?.size ?? 0).toBe(0);
  });

  it("does not listen in a browser, where no host watches a kubeconfig", async () => {
    isTauri.mockReturnValue(false);
    await booted();
    expect(bus.get("kubeconfig-changed")?.size ?? 0).toBe(0);
  });
});

describe("Window — the shell's own widths", () => {
  it("lets the screen column shrink, so the tab strip scrolls instead of overflowing", async () => {
    // `TabStrip`'s tablist is `overflow-x-auto` and is meant to scroll under
    // the new-tab and overflow controls. It never got the chance: this column
    // had no `min-w-0`, so a wide screen widened it, the strip grew with it,
    // and the controls went off the right edge of the window. Photographed
    // with eight tabs open and a terminal on screen.
    //
    // jsdom lays nothing out, so this pins the mechanism. Sixth time this
    // exact property has bitten on this migration.
    await booted();
    const column = document.querySelector('[data-slot="screen-column"]');
    expect(column?.className ?? "").toContain("min-w-0");
  });
});

describe("Window — what boot has to ask for", () => {
  it("asks the backend what is still forwarding, whatever route it opens on", async () => {
    // The forwards store is module-level JavaScript and a browser reload
    // empties it while the server keeps forwarding. Rehydrating only when
    // `/forwards` mounts leaves the status bar reading `0 port-forwards`
    // — on every other route — while tunnels are live and the `/pf/<id>/`
    // proxies still answer. Boot is the only place that runs regardless.
    await booted();
    await waitFor(() => expect(rehydrateForwards).toHaveBeenCalled());
  });

  // #735: a helm operation outlives the window that started it, and the
  // desktop host broadcasts how it ended. Every window shows that, on any
  // route, so boot is where it is listened for — once, and let go on unmount.
  // The web host broadcasts no such notice.
  it("shows what the desktop host reports, and lets it go on unmount", async () => {
    const release = vi.fn();
    listenForHostNotices.mockReturnValue(release);
    await booted();
    await waitFor(() => expect(listenForHostNotices).toHaveBeenCalledTimes(1));
    cleanup();
    expect(release).toHaveBeenCalledTimes(1);

    listenForHostNotices.mockClear();
    isTauri.mockReturnValue(false);
    await booted();
    expect(listenForHostNotices).not.toHaveBeenCalled();
  });

  // The window draws them itself. One at a time, oldest first, each until the
  // reader dismisses it — a failed release is not something to let fade on a
  // timer.
  it("draws each notice the host reports, one at a time, until it is dismissed", async () => {
    let show: (notice: HostNotice) => void = () => {};
    listenForHostNotices.mockImplementation((given) => {
      if (given) show = given;
      return () => {};
    });
    await booted();
    act(() => {
      show({
        level: "error",
        title: "helm upgrade web failed",
        detail: "helm exited with code 1. On prod, after its window reloaded.",
      });
      show({ level: "info", title: "helm upgrade api finished", detail: "On prod, after its window closed." });
    });

    const failed = screen.getByRole("alert");
    expect(failed.textContent).toContain("helm upgrade web failed");
    expect(failed.textContent).toContain("helm exited with code 1");
    expect(screen.queryByText("helm upgrade api finished")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Dismiss notice" }));
    expect(screen.queryByText("helm upgrade web failed")).toBeNull();
    const finished = screen.getByText("helm upgrade api finished");
    expect(finished.closest('[data-slot="toast-frame"]')).not.toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Dismiss notice" }));
    expect(screen.queryByText("helm upgrade api finished")).toBeNull();
  });
});

/**
 * #374 item 2: `notify` is how screens and core modules report an outcome, and
 * its only renderer was classic's sonner `<Toaster>` — so under this design
 * every call drew nothing. The window draws them now, on the same surface as
 * the host's notices, in every window and not only the main one.
 */
describe("Window — notify toasts (#374)", () => {
  async function bootedAs(windowLabel: string) {
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} windowLabel={windowLabel} />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
  }

  it.each(["main", "context-2"])(
    "draws a notify.error in the %s window, and the keyboard can dismiss it",
    async (label) => {
      const user = userEvent.setup();
      await bootedAs(label);
      act(() => notify.error("Couldn't delete debug pod dbg-1", "pods is forbidden"));

      const toast = screen.getByRole("alert");
      expect(toast.textContent).toContain("Couldn't delete debug pod dbg-1");
      expect(toast.textContent).toContain("pods is forbidden");

      screen.getByRole("button", { name: "Dismiss notice" }).focus();
      await user.keyboard("{Enter}");
      expect(screen.queryByText("Couldn't delete debug pod dbg-1")).toBeNull();
    },
  );

  it("draws each toast once, instead of the sink it replaced, and hands that sink back", async () => {
    // What main.tsx installs before either design renders: classic's sonner
    // sink. Forwarding to it as well would be a second toast wherever a
    // Toaster exists, and leaving it replaced after unmount would point
    // `notify` at a tree that is gone.
    const replaced = {
      success: vi.fn(),
      error: vi.fn(),
      info: vi.fn(),
      updateAvailable: vi.fn(),
      clusterSignIn: vi.fn(),
    };
    const restore = setNotifier(replaced);
    try {
      await booted();
      act(() => notify.error("Failed to run nightly"));
      expect(screen.getAllByText("Failed to run nightly")).toHaveLength(1);
      expect(replaced.error).not.toHaveBeenCalled();

      cleanup();
      notify.error("After the window went");
      expect(replaced.error).toHaveBeenCalledWith("After the window went", undefined);
    } finally {
      restore();
    }
  });

  it("lets a success go on its own, and keeps a failure until it is dismissed", async () => {
    await booted();
    vi.useFakeTimers();
    try {
      act(() => notify.success("Copied kubectl command"));
      expect(screen.getByText("Copied kubectl command").closest('[data-slot="toast-frame"]')).not.toBeNull();
      act(() => vi.advanceTimersByTime(6_000));
      expect(screen.queryByText("Copied kubectl command")).toBeNull();

      act(() => notify.error("Drain failed"));
      act(() => vi.advanceTimersByTime(60_000));
      expect(screen.getByRole("alert").textContent).toContain("Drain failed");
    } finally {
      vi.useRealTimers();
    }
  });

  it("carries a sign-in prompt's action, and clears the prompt once it is taken", async () => {
    const user = userEvent.setup();
    await booted();
    const onSignIn = vi.fn();
    act(() => notify.clusterSignIn("Sign in to prod", "This cluster uses OIDC and needs you to sign in.", onSignIn));

    await user.click(screen.getByRole("button", { name: "Sign in" }));
    expect(onSignIn).toHaveBeenCalledTimes(1);
    expect(screen.queryByText("Sign in to prod")).toBeNull();
  });

  it("draws an error that came with no words, so it can be dismissed and the queue moves on", async () => {
    // An error stays until dismissed and the queue shows one notice at a time.
    // Drawn with nothing in it, it had no dismiss button, and every notice
    // behind it waited forever.
    const user = userEvent.setup();
    await booted();
    act(() => notify.error(""));
    act(() => notify.error("Drain failed"));

    expect(screen.getByRole("alert").textContent).toContain("Something went wrong");
    await user.click(screen.getByRole("button", { name: "Dismiss notice" }));
    expect(screen.getByRole("alert").textContent).toContain("Drain failed");
  });

  it("lets an info go on its own, like a success", async () => {
    await booted();
    vi.useFakeTimers();
    try {
      act(() => notify.info("Port forward stopped"));
      expect(screen.getByText("Port forward stopped").closest('[data-slot="toast-frame"]')).not.toBeNull();
      act(() => vi.advanceTimersByTime(6_000));
      expect(screen.queryByText("Port forward stopped")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("carries an update prompt's action, and clears the prompt once it is taken", async () => {
    const user = userEvent.setup();
    await booted();
    const onView = vi.fn();
    act(() => notify.updateAvailable("0.17.0", onView));

    expect(screen.getByText("Update available")).toBeDefined();
    expect(screen.getByText(/srelens 0\.17\.0 is ready to install/)).toBeDefined();
    await user.click(screen.getByRole("button", { name: "View update" }));
    expect(onView).toHaveBeenCalledTimes(1);
    expect(screen.queryByText("Update available")).toBeNull();
  });
});

/**
 * #374 item 6: classic checks for an update at launch and every six hours
 * (`App.tsx`) and offers it in a toast that opens Settings on Updates. This
 * window checked only when a reader opened Release notes and asked.
 */
describe("Window — the automatic update check", () => {
  const SIX_HOURS = 6 * 60 * 60 * 1000;
  const UPDATE = { version: "0.99.0", currentVersion: "0.98.0", notes: "", external: false, elevates: false };

  it("checks the saved channel at launch, and offers what it finds on Settings' Updates", async () => {
    saveUpdateChannel("dev");
    updateCheck.mockResolvedValue(UPDATE);
    const user = userEvent.setup();
    await booted();
    expect(await screen.findByText(/srelens 0\.99\.0 is ready to install/)).toBeDefined();
    expect(updateCheck).toHaveBeenCalledWith("dev");
    await user.click(screen.getByRole("button", { name: "View update" }));
    expect(store.activeRoute()).toBe("/settings");
    expect(await screen.findByRole("tab", { name: "Updates", selected: true })).toBeDefined();
  });

  it("checks again every six hours, and does not offer a version it already offered", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      updateCheck.mockResolvedValue(UPDATE);
      await booted();
      await screen.findByText("Update available");
      fireEvent.click(screen.getByRole("button", { name: "Dismiss notice" }));

      await act(async () => vi.advanceTimersByTime(SIX_HOURS - 60_000));
      expect(updateCheck).toHaveBeenCalledTimes(1);
      await act(async () => vi.advanceTimersByTime(60_000));
      expect(updateCheck).toHaveBeenCalledTimes(2);
      await act(async () => {
        await updateCheck.mock.results[1].value;
      });
      expect(screen.queryByText("Update available")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("stops checking when the window goes", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await booted();
      await waitFor(() => expect(updateCheck).toHaveBeenCalledTimes(1));
      cleanup();
      act(() => vi.advanceTimersByTime(SIX_HOURS));
      expect(updateCheck).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("offers nothing once the window has gone, when the check answers late", async () => {
    let answer!: (update: typeof UPDATE) => void;
    updateCheck.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    const replaced = {
      success: vi.fn(),
      info: vi.fn(),
      error: vi.fn(),
      updateAvailable: vi.fn(),
      clusterSignIn: vi.fn(),
    };
    const restore = setNotifier(replaced);
    try {
      await booted();
      await waitFor(() => expect(updateCheck).toHaveBeenCalledTimes(1));
      cleanup();
      await act(async () => answer(UPDATE));
      expect(replaced.updateAvailable).not.toHaveBeenCalled();
    } finally {
      restore();
    }
  });

  it("does not check in a browser, which has no updater", async () => {
    isTauri.mockReturnValue(false);
    await booted();
    expect(updateCheck).not.toHaveBeenCalled();
  });
});

/**
 * §25's cover, proved against the real chrome rather than against a tile.
 *
 * The tab strip and the cluster rail are what PR #365 deliberately made
 * reachable while a dialog is open, which is right for a dialog and exactly
 * wrong for a lock: a cover that left them live would be worse than no lock,
 * because the window would look sealed and every other tab would still be
 * running over a sealed vault. So these tests name both by the role and the
 * accessible name the shell actually gives them — `TabStrip`'s `tablist` and
 * `ClusterRail`'s `nav aria-label="Clusters"` — and the first test in the file
 * is its own positive control: the same two queries have to FIND them with the
 * vault open, or their absence below would prove nothing.
 */
describe("Window lock cover", () => {
  it("leaves the whole window alone while the vault is open", async () => {
    await booted();
    expect(screen.getByRole("tablist")).toBeTruthy();
    expect(screen.getByRole("navigation", { name: "Clusters" })).toBeTruthy();
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("Home");
    expect(screen.queryByText("Workspace locked")).toBeNull();
  });

  it("covers the tab strip and the cluster rail when the vault is sealed", async () => {
    vaultStatus.mockResolvedValue(VAULT_SEALED);
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    expect(await screen.findByText("Workspace locked")).toBeTruthy();
    expect(screen.queryByRole("tablist")).toBeNull();
    expect(screen.queryByRole("tab")).toBeNull();
    expect(screen.queryByRole("navigation", { name: "Clusters" })).toBeNull();
    // The screen under the strip is gone too — including from the hidden tab
    // surfaces, which stay mounted for every other reason.
    expect(screen.queryByRole("heading", { level: 1, hidden: true, name: "Home" })).toBeNull();
  });

  it("seals and covers on the lock chord", async () => {
    await booted();
    act(() => store.openTab("/k/pods", { clusterName: "prod" }));
    fireEvent.keyDown(window, { key: "L", metaKey: true, shiftKey: true });
    expect(vaultLock).toHaveBeenCalledTimes(1);
    expect(await screen.findByText("Workspace locked")).toBeTruthy();
    expect(screen.queryByRole("tablist")).toBeNull();
    expect(screen.queryByRole("navigation", { name: "Clusters" })).toBeNull();
    // The tabs themselves survive: this covers the window, it does not close
    // the session the reader comes back to.
    expect(store.currentWorkspace().tabs).toHaveLength(2);
  });

  it("covers nothing when the chord's lock is refused", async () => {
    vaultLock.mockRejectedValue(new Error("there is no vault to lock"));
    await booted();
    fireEvent.keyDown(window, { key: "L", metaKey: true, shiftKey: true });
    await waitFor(() => expect(vaultLock).toHaveBeenCalled());
    expect(screen.queryByText("Workspace locked")).toBeNull();
    expect(screen.getByRole("tablist")).toBeTruthy();
  });

  it("tells the reader when a lock is refused", async () => {
    vaultLock.mockRejectedValue(new Error("there is no vault to lock"));
    await booted();
    fireEvent.keyDown(window, { key: "L", metaKey: true, shiftKey: true });
    expect(await screen.findByText("The workspace could not be locked")).toBeTruthy();
  });

  it("seals and covers when the window has been idle, and keeps the tabs", async () => {
    await booted();
    act(() => store.openTab("/k/pods", { clusterName: "prod" }));
    const now = vi.spyOn(Date, "now").mockReturnValue(Date.now() + 16 * 60_000);
    try {
      fireEvent.wheel(window);
      expect(vaultLock).toHaveBeenCalledTimes(1);
      expect(await screen.findByText("Workspace locked")).toBeTruthy();
      expect(store.currentWorkspace().tabs).toHaveLength(2);
    } finally {
      now.mockRestore();
    }
  });

  it("leaves a helm upgrade running behind an idle lock", async () => {
    await booted();
    act(() => store.openTab("/helm", { clusterName: "prod" }));
    await act(async () => {
      await startHelmOperation({ kind: "upgrade", release: "web", namespace: "default", context: "prod", args: ["upgrade", "web"] });
    });
    const now = vi.spyOn(Date, "now").mockReturnValue(Date.now() + 16 * 60_000);
    try {
      fireEvent.wheel(window);
      expect(await screen.findByText("Workspace locked")).toBeTruthy();
      expect(getHelmOps()).toMatchObject([{ release: "web", state: "running" }]);
      expect(closeHelm).not.toHaveBeenCalled();
    } finally {
      now.mockRestore();
      __resetHelmOpsForTests();
    }
  });

  it.each(["the lock chord", "the idle lock"])("brings a half-made manifest back after %s", async (how) => {
    // jsdom has no layout, and the picker scrolls its list.
    window.HTMLElement.prototype.scrollIntoView ??= () => {};
    await booted();
    act(() => store.openTab("/new/prod", { clusterName: "prod" }));
    const template = () => screen.getByRole("combobox", { name: "Template" });
    await userEvent.click(template());
    await userEvent.click(await screen.findByRole("option", { name: "Service" }));
    await waitFor(() => expect(template().textContent).toContain("Service"));

    vaultStatus.mockResolvedValue(VAULT_SEALED);
    if (how === "the idle lock") {
      const now = vi.spyOn(Date, "now").mockReturnValue(Date.now() + 16 * 60_000);
      fireEvent.wheel(window);
      now.mockRestore();
    } else {
      fireEvent.keyDown(window, { key: "L", metaKey: true, shiftKey: true });
    }
    expect(await screen.findByText("Workspace locked")).toBeTruthy();
    expect(screen.queryByRole("combobox", { name: "Template", hidden: true })).toBeNull();

    await userEvent.type(screen.getByLabelText("Master passphrase"), "hunter2");
    vaultStatus.mockResolvedValue(VAULT_OPEN);
    await userEvent.click(screen.getByRole("button", { name: "Unlock workspace" }));
    await waitFor(() => expect(template().textContent).toContain("Service"));
  });

  it("leaves the lock chord to the browser in web mode, where there is no vault", async () => {
    isTauri.mockReturnValue(false);
    await booted();
    fireEvent.keyDown(window, { key: "L", metaKey: true, shiftKey: true });
    expect(vaultLock).not.toHaveBeenCalled();
    expect(screen.queryByText("Workspace locked")).toBeNull();
  });

  it("hands a screen the raise function, and it covers the window rather than the tab", async () => {
    await booted();
    act(() => store.openTab("/lock-probe", { clusterName: "prod" }));
    await userEvent.click(screen.getByRole("button", { name: "seal the workspace" }));
    expect(await screen.findByText("Workspace locked")).toBeTruthy();
    // The point of the whole seam: not this tab, the window.
    expect(screen.queryByRole("tablist")).toBeNull();
    expect(screen.queryByRole("navigation", { name: "Clusters" })).toBeNull();
    expect(screen.queryByRole("button", { name: "seal the workspace" })).toBeNull();
  });
});

/**
 * The half of decision 5 the cover alone does not deliver.
 *
 * `LockGate` unmounts the rail, the nav, the strip, every tab body, the drawer
 * and the console — but `Chrome` and `Status` are its SIBLINGS, outside the
 * band, and the window's keydown listener had no sealed guard at all. Behind a
 * raised cover, ⌘T twice took the tabs from 2 to 4 and ⌘W three times took
 * them to 1; the titlebar gear opened `/settings`; seven status-bar segments
 * opened tabs; and the workspace switcher's `onRemove` deleted a workspace
 * outright, with no dialog, whenever it held one tab.
 *
 * Decision 5's whole argument is that a cover leaving these live is worse than
 * no lock, because the window LOOKS sealed. Excluding the titlebar and the
 * status bar visually is defensible per §25; leaving them interactive is not.
 */
describe("Window — what the cover has to take with it", () => {
  /** Booted with the vault open, then sealed the way `Lock now` seals it. */
  async function sealed() {
    await booted();
    act(() => store.openTab("/k/pods", { clusterName: "prod" }));
    fireEvent.keyDown(window, { key: "L", metaKey: true, shiftKey: true });
    await screen.findByText("Workspace locked");
  }

  it("acts on no tab chord while the cover is up", async () => {
    await sealed();
    expect(store.currentWorkspace().tabs).toHaveLength(2);
    fireEvent.keyDown(window, { key: "t", metaKey: true });
    fireEvent.keyDown(window, { key: "t", metaKey: true });
    expect(store.currentWorkspace().tabs).toHaveLength(2);
    fireEvent.keyDown(window, { key: "w", metaKey: true });
    fireEvent.keyDown(window, { key: "w", metaKey: true });
    fireEvent.keyDown(window, { key: "w", metaKey: true });
    expect(store.currentWorkspace().tabs).toHaveLength(2);
    // Nor the ones that reorder or reopen what is behind it.
    const activeBefore = store.currentWorkspace().activeId;
    fireEvent.keyDown(window, { key: "]", metaKey: true, shiftKey: true });
    fireEvent.keyDown(window, { key: "1", metaKey: true });
    fireEvent.keyDown(window, { key: "ArrowLeft", altKey: true });
    expect(store.currentWorkspace().activeId).toBe(activeBefore);
  });

  it("closes no tab from the macOS menu's Close while the cover is up", async () => {
    await sealed();
    // Positive control: the menu's Close is heard here, or its doing nothing
    // below would prove nothing.
    expect(bus.get("close-active-tab")?.size).toBe(1);
    closeFromMenu();
    closeFromMenu();
    expect(store.currentWorkspace().tabs).toHaveLength(2);
  });

  it("closes no window from the macOS menu's Close on the last tab while the cover is up", async () => {
    await booted();
    fireEvent.keyDown(window, { key: "L", metaKey: true, shiftKey: true });
    await screen.findByText("Workspace locked");
    expect(store.currentWorkspace().tabs).toHaveLength(1);
    closeFromMenu();
    expect(closeCurrentWindow).not.toHaveBeenCalled();
  });

  /**
   * Zoom is the exception, and the reason is not convenience. Its whole effect
   * is on the surface the reader is looking at — the lock screen — and a
   * reader who cannot read the passphrase field cannot unlock. Taking away the
   * ability to make this screen legible would be a lock-out, not a lock.
   */
  it("still zooms while the cover is up, because that is what makes the cover readable", async () => {
    await sealed();
    fireEvent.keyDown(window, { key: "=", metaKey: true });
    expect(zoomSpy).toHaveBeenCalledWith("in");
  });

  it("offers no way into Settings from the titlebar while the cover is up", async () => {
    await sealed();
    const gear = within(screen.getByRole("banner", { name: "Window" })).getByRole("button", { name: "Settings" }) as HTMLButtonElement;
    expect(gear.disabled).toBe(true);
    await userEvent.click(gear);
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/settings")).toBe(false);
  });

  /**
   * The worst of them: `askRemove` deletes a workspace with no dialog when it
   * holds one tab or fewer, and a workspace is BORN with exactly one. Behind
   * the cover that was a destructive, undoable action with no credential.
   */
  it("puts the workspace switcher out of reach while the cover is up", async () => {
    await sealed();
    const before = store.getState().workspaces.length;
    expect(screen.queryByRole("button", { name: /Default/ })).toBeNull();
    // The name is still shown — it is not a secret, and blanking it would
    // imply the vault had sealed it — but there is nothing to press.
    expect(screen.getByText("Default")).toBeTruthy();
    expect(store.getState().workspaces).toHaveLength(before);
  });

  it("leaves the status bar as readouts while the cover is up", async () => {
    await sealed();
    const strip = screen.getByRole("group", { name: "Status" });
    expect(strip.querySelectorAll("button")).toHaveLength(0);
    // The readouts themselves stay: the cluster name and the counts come from
    // files and stores the vault never sealed.
    expect(strip.textContent ?? "").toContain("prod");
  });

  /**
   * The notice queue is drawn outside `LockGate`, so a notice stays in view
   * over the cover — the reader still learns an update exists. Its action is
   * another matter: "View update" opens Settings, and a tab opened behind the
   * cover is the same workspace change the chords above are refused.
   */
  describe("a notice's action", () => {
    const UPDATE = { version: "0.99.0", currentVersion: "0.98.0", notes: "", external: false, elevates: false };
    const viewUpdate = () => screen.getByRole("button", { name: "View update" }) as HTMLButtonElement;

    beforeEach(() => {
      updateCheck.mockResolvedValue(UPDATE);
    });

    it("stays in view but is held while the cover is up", async () => {
      await sealed();
      await screen.findByText("Update available");
      await userEvent.click(viewUpdate());
      expect(store.currentWorkspace().tabs.some((t) => t.route === "/settings")).toBe(false);
      expect(viewUpdate().disabled).toBe(true);
      expect(screen.getByText("Update available")).toBeTruthy();
    });

    it("is given back once the vault opens again, without a reload", async () => {
      await sealed();
      await screen.findByText("Update available");
      expect(viewUpdate().disabled).toBe(true);
      vaultStatus.mockResolvedValue(VAULT_OPEN);
      await userEvent.type(screen.getByLabelText("Master passphrase"), "aaaa1111aaaa");
      await userEvent.click(screen.getByRole("button", { name: "Unlock workspace" }));
      await screen.findByRole("tablist");
      expect(viewUpdate().disabled).toBe(false);
      await userEvent.click(viewUpdate());
      expect(store.activeRoute()).toBe("/settings");
    });

    it("leaves the notice dismissable while the cover is up", async () => {
      await sealed();
      await screen.findByText("Update available");
      await userEvent.click(screen.getByRole("button", { name: "Dismiss notice" }));
      expect(screen.queryByText("Update available")).toBeNull();
    });
  });

  /**
   * The titlebar's `Lock workspace` control, through the real window: it must
   * reach `lockNow` — the same function `⌘⇧L` fires — and not a second lock path
   * of its own.
   */
  it("locks from the titlebar through the same path as the chord", async () => {
    await booted();
    await userEvent.click(screen.getByRole("button", { name: "Lock workspace" }));
    expect(vaultLock).toHaveBeenCalledTimes(1);
    expect(await screen.findByText("Workspace locked")).toBeTruthy();
    expect(screen.queryByRole("tablist")).toBeNull();
    // And it is gone once the cover is up, like the rest of the bar.
    expect(screen.queryByRole("button", { name: "Lock workspace" })).toBeNull();
  });

  it("covers nothing from the titlebar when the lock is refused", async () => {
    vaultLock.mockRejectedValue(new Error("there is no vault to lock"));
    await booted();
    await userEvent.click(screen.getByRole("button", { name: "Lock workspace" }));
    await waitFor(() => expect(vaultLock).toHaveBeenCalled());
    expect(screen.queryByText("Workspace locked")).toBeNull();
    expect(screen.getByRole("tablist")).toBeTruthy();
  });

  it("gives every one of those back when the vault opens again", async () => {
    await sealed();
    vaultStatus.mockResolvedValue(VAULT_OPEN);
    // Only an unlock lowers the cover, so this goes through the form.
    await userEvent.type(screen.getByLabelText("Master passphrase"), "aaaa1111aaaa");
    await userEvent.click(screen.getByRole("button", { name: "Unlock workspace" }));
    await screen.findByRole("tablist");
    expect(
      (within(screen.getByRole("banner", { name: "Window" })).getByRole("button", { name: "Settings" }) as HTMLButtonElement).disabled,
    ).toBe(false);
    expect(screen.getByRole("button", { name: /Default/ })).toBeTruthy();
    expect(
      screen.getByRole("group", { name: "Status" }).querySelectorAll("button").length,
    ).toBeGreaterThan(0);
    fireEvent.keyDown(window, { key: "t", metaKey: true });
    expect(store.currentWorkspace().tabs).toHaveLength(3);
  });
});

/**
 * The same gap as the block above, at LAUNCH — the second fail-open of this
 * shape on this branch. The first was a refused launch read leaving the window
 * live; this one is the read that has not answered yet.
 *
 * `checking` starts true on every desktop launch and the band is already
 * covered, but the lock store's `sealed` stayed false until `vaultStatus()`
 * came back, and `Chrome` and `Status` disable their handlers from that store.
 * So for the whole of a slow or hung status check the workspace switcher, the
 * Settings gear, the status links and every tab chord were live over a window
 * that already showed a blocking cover — and the switcher's `onRemove` deletes
 * a workspace outright, with no dialog, whenever it holds one tab or fewer.
 */
describe("Window — the launch check, before the vault has answered", () => {
  /** Booted with a `vaultStatus()` that never answers: the cover is up and
   *  nothing about the vault has been established. */
  async function stillChecking() {
    vaultStatus.mockReturnValue(new Promise(() => {}));
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    expect(await screen.findByText("Checking whether the workspace is sealed")).toBeTruthy();
    // The band is covered for the whole of it, which is the half that already
    // worked and the reason the rest is a lie if it stays live.
    expect(screen.queryByRole("tablist")).toBeNull();
    // Boot has run, so the switcher has a workspace to have offered.
    await screen.findByText("Default");
  }

  it("puts the workspace switcher out of reach for the whole check", async () => {
    await stillChecking();
    const before = store.getState().workspaces.length;
    expect(screen.queryByRole("button", { name: /Default/ })).toBeNull();
    // The name is still shown — nothing sealed it — but there is nothing to
    // press, and so nothing that can remove a workspace.
    expect(screen.getByText("Default")).toBeTruthy();
    expect(store.getState().workspaces).toHaveLength(before);
  });

  it("offers no way into Settings for the whole check", async () => {
    await stillChecking();
    const gear = within(screen.getByRole("banner", { name: "Window" })).getByRole("button", { name: "Settings" }) as HTMLButtonElement;
    expect(gear.disabled).toBe(true);
    await userEvent.click(gear);
    expect(store.currentWorkspace().tabs.some((t) => t.route === "/settings")).toBe(false);
  });

  it("leaves the status bar as readouts for the whole check", async () => {
    await stillChecking();
    expect(screen.getByRole("group", { name: "Status" }).querySelectorAll("button")).toHaveLength(0);
  });

  it("acts on no tab chord for the whole check", async () => {
    await stillChecking();
    const before = store.currentWorkspace().tabs.length;
    fireEvent.keyDown(window, { key: "t", metaKey: true });
    fireEvent.keyDown(window, { key: "t", metaKey: true });
    fireEvent.keyDown(window, { key: "w", metaKey: true });
    expect(store.currentWorkspace().tabs).toHaveLength(before);
  });

  it("does not offer the lock control over a vault it has not read", async () => {
    await stillChecking();
    expect(screen.queryByRole("button", { name: "Lock workspace" })).toBeNull();
  });

  /**
   * The positive control for all five: with the vault open the same window is
   * live again, so their absences above are the cover's doing and not a chrome
   * that never worked.
   */
  it("gives every one of those back once the launch read says the vault is open", async () => {
    await booted();
    expect(
      (within(screen.getByRole("banner", { name: "Window" })).getByRole("button", { name: "Settings" }) as HTMLButtonElement).disabled,
    ).toBe(false);
    expect(screen.getByRole("button", { name: /Default/ })).toBeTruthy();
    expect(
      screen.getByRole("group", { name: "Status" }).querySelectorAll("button").length,
    ).toBeGreaterThan(0);
    const before = store.currentWorkspace().tabs.length;
    fireEvent.keyDown(window, { key: "t", metaKey: true });
    expect(store.currentWorkspace().tabs).toHaveLength(before + 1);
  });
});

// ---- An agent's confirmation, and the MCP server it comes over ---------

/**
 * #374 item 1, closed here because this branch made it reachable.
 *
 * The confirm gate blocks a mutating capability in Rust and waits sixty
 * seconds; classic's `McpConfirmDialog` was the only listener, and `main.tsx`
 * mounts that tree or this one. So in this design every agent mutation and
 * every Secret read hung and was denied with nothing on screen. `AgentConsent`
 * is the port, and where it is MOUNTED is the whole of the design decision —
 * these tests pin the mount point rather than the component, which has its own
 * suite.
 */
describe("Window, and an agent asking to change something", () => {
  const ask = (id: string, tool: string, args: Record<string, unknown> = {}) => {
    const handlers = bus.get("mcp://confirm-request");
    if (!handlers || handlers.size === 0) throw new Error("nothing subscribed to mcp://confirm-request");
    // Every subscriber, as `listen` does — a copy, since answering unsubscribes.
    act(() => {
      for (const handler of [...handlers]) handler({ id, tool, args });
    });
  };

  it("puts the question to the reader instead of letting the call time out", async () => {
    await booted();
    ask("r1", "k8s_drainNode", { name: "node-3" });
    expect(await screen.findByText(/k8s_drainNode/)).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: /approve/i }));
    await waitFor(() => expect(respondToConfirm).toHaveBeenCalledWith("r1", true));
  });

  /**
   * Above the tab strip, not inside a tab. Since PR #365 a dialog is mounted in
   * the tab it was opened from — right for a tab's own question, and wrong for
   * this one: the reader could switch tabs away from a call the backend is
   * blocking on, and the prompt would go with the tab. So the card must be
   * outside every `TabSurface`, which is also what makes the kit draw it as the
   * document-wide modal an app-wide question needs.
   */
  it("asks the window rather than whichever tab happens to be in front", async () => {
    await booted();
    ask("r2", "k8s_deleteResource");
    const card = await screen.findByRole("dialog");
    expect(card.closest('[data-slot="tab-surface"]')).toBeNull();
    expect(card.getAttribute("aria-modal")).toBe("true");
    // The strip is still MOUNTED — the cover a lock raises is what replaces the
    // band, and this is not one. It is out of the accessibility tree for as
    // long as the card is up, which is what a window-wide modal means and the
    // opposite of what a tab-scoped one does: `queryByRole` therefore cannot
    // see it, and the DOM is where the claim has to be read.
    expect(document.querySelector('[role="tablist"]')).toBeTruthy();
  });

  /**
   * And while the window is still BOOTING, which is the one state the mount
   * point had left uncovered.
   *
   * Boot is an `await listContexts(files)` — a kubeconfig with many contexts,
   * or a cluster list over a slow API server, and it is seconds. The request
   * is emitted exactly ONCE when the gate raises it (`mcp_confirm.rs:106`,
   * a `Mutex<HashMap<String, oneshot::Sender<bool>>>` with no replay), so a
   * listener that appears afterwards is handed nothing: the call waited out
   * its full sixty seconds and was denied with nothing ever on screen. This
   * branch is what made that reachable — auto-start now brings an enabled
   * server up, and a design switch or a reload leaves it serving while the
   * new window boots.
   *
   * So the surface is mounted ABOVE the boot gate, and the boot check chooses
   * only the body. Mounted once, not once per branch: two listeners on one
   * channel are two answers to one request.
   *
   * And the COVER is above the boot check with it, which is the half this
   * test pinned backwards for a round — see the refusals below. The `Loading`
   * spinner is inside the gate now, so finding it is itself the statement that
   * the launch read ran during boot and found the vault open: the reader is
   * asked because there is nothing covering the window, not because nothing had
   * looked.
   */
  it("puts it even while the window is still booting", async () => {
    let finishBoot: () => void = () => {};
    listContexts.mockReturnValue(
      new Promise((resolve) => {
        finishBoot = () => resolve({ contexts: [ctx("prod")] });
      }),
    );
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    // Still a spinner: no tab strip, no rail, nothing of the band yet — and
    // the launch read has answered `unlocked`, or the cover would be here
    // instead of the spinner.
    expect(await screen.findByText("Loading")).toBeTruthy();
    expect(screen.queryByRole("tablist")).toBeNull();
    ask("r4", "k8s_scale", { name: "api" });
    expect(await screen.findByText(/k8s_scale/)).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: /approve/i }));
    await waitFor(() => expect(respondToConfirm).toHaveBeenCalledWith("r4", true));
    // Answered ONCE. A second mount of the listener inside the booted branch
    // would answer this request twice over.
    expect(respondToConfirm.mock.calls.filter(([id]) => id === "r4")).toHaveLength(1);
    // Let boot land, so the test does not end over a promise nothing settles.
    await act(async () => {
      finishBoot();
    });
    expect(await screen.findByRole("tablist")).toBeTruthy();
  });

  /**
   * The same state over a SEALED vault, and this is the property the test above
   * was pinning upside down: for one round it approved a `k8s_scale` while the
   * window was booting with nothing having read the vault at all, and wrote that
   * down as intended.
   *
   * `LockGate` used to live inside the booted branch, so during boot nothing had
   * called `vaultStatus()`, nothing had raised the cover, and the lock store
   * answered "not covered" about a vault it had never looked at. The scenario is
   * ordinary: the webview reloads after `Lock now` — a design switch, a refresh
   * — while the MCP HTTP server, a backend process, keeps serving. An agent's
   * confirm-gated call arrives into a fresh module with no gate mounted, and the
   * prompt was put to whoever was at the keyboard with an Approve button on it,
   * over a vault the backend had sealed.
   *
   * The gate is above the boot check now, so its launch read starts during boot
   * and the cover is up for the whole of it. The listener is still subscribed —
   * that is what the refusal proves — and it answers exactly once.
   */
  it("refuses rather than approving while the window boots over a sealed vault", async () => {
    vaultStatus.mockResolvedValue(VAULT_SEALED);
    let finishBoot: () => void = () => {};
    listContexts.mockReturnValue(
      new Promise((resolve) => {
        finishBoot = () => resolve({ contexts: [ctx("prod")] });
      }),
    );
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    // Boot has not landed and the cover is already up, which is the whole fix.
    expect(await screen.findByRole("heading", { name: "Workspace locked" })).toBeTruthy();
    expect(screen.queryByRole("tablist")).toBeNull();
    ask("r5", "k8s_scale", { name: "api", replicas: 0 });
    await waitFor(() => expect(respondToConfirm).toHaveBeenCalledWith("r5", false));
    // Never approved, and never asked: by name, since the cover is a dialog of
    // its own.
    expect(respondToConfirm).not.toHaveBeenCalledWith("r5", true);
    expect(screen.queryByRole("dialog", { name: /agent wants to run/i })).toBeNull();
    expect(screen.queryByText(/k8s_scale/)).toBeNull();
    // Answered exactly once, as the approving case pins: the refusal must not
    // be two listeners agreeing either.
    expect(respondToConfirm.mock.calls.filter(([id]) => id === "r5")).toHaveLength(1);
    await act(async () => {
      finishBoot();
    });
  });

  /**
   * And the state in between, which is the one no mounted gate can rule out:
   * booting, with the launch read still in flight. "The vault has not answered"
   * is not "the vault is open" — the same fail-closed this branch already
   * applies to a read that REFUSED, one step earlier.
   */
  it("refuses while the window boots and the launch read has not answered", async () => {
    vaultStatus.mockReturnValue(new Promise(() => {}));
    let finishBoot: () => void = () => {};
    listContexts.mockReturnValue(
      new Promise((resolve) => {
        finishBoot = () => resolve({ contexts: [ctx("prod")] });
      }),
    );
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    expect(await screen.findByText("Checking whether the workspace is sealed")).toBeTruthy();
    ask("r6", "k8s_deleteResource");
    await waitFor(() => expect(respondToConfirm).toHaveBeenCalledWith("r6", false));
    expect(respondToConfirm).not.toHaveBeenCalledWith("r6", true);
    expect(screen.queryByText(/k8s_deleteResource/)).toBeNull();
    await act(async () => {
      finishBoot();
    });
  });

  it("refuses rather than prompting over a sealed window", async () => {
    vaultStatus.mockResolvedValue(VAULT_SEALED);
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    expect(await screen.findByRole("heading", { name: "Workspace locked" })).toBeTruthy();
    ask("r3", "k8s_deletePod");
    await waitFor(() => expect(respondToConfirm).toHaveBeenCalledWith("r3", false));
    // By name, not by role: the cover itself is a `role="dialog"`.
    expect(screen.queryByRole("dialog", { name: /agent wants to run/i })).toBeNull();
    expect(screen.queryByText(/k8s_deletePod/)).toBeNull();
  });

  it("does not mount AgentConsent in a context window", async () => {
    bus.clear();
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} windowLabel="ctx-sec" />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
    expect(bus.has("mcp://confirm-request")).toBe(false);
  });
});

/**
 * #374 item 2: `start()` persists `enabled: true` and the next launch ignored it, so
 * the endpoint stayed offline until Settings was opened by hand. Classic waits
 * for its `VaultGate` to report the vault usable and then starts the enabled
 * server (`App.tsx:763-775`); the MCP bearer is one of the two secrets the
 * vault seals, so starting before it is open would fail to persist a token and
 * silently never retry.
 */
describe("Window, and the MCP server the reader left enabled", () => {
  it("starts it once the vault is open, on the port that was persisted", async () => {
    loadMcpSettings.mockReturnValue({ enabled: true, port: 9111 });
    await booted();
    await waitFor(() => expect(startMcpHttp).toHaveBeenCalledWith(9111));
    expect(startMcpHttp).toHaveBeenCalledTimes(1);
  });

  it("leaves it alone when the reader did not leave it enabled", async () => {
    loadMcpSettings.mockReturnValue({ enabled: false, port: 8765 });
    await booted();
    // A beat for any effect that was going to fire.
    await act(async () => {});
    expect(startMcpHttp).not.toHaveBeenCalled();
  });

  /**
   * The ordering classic's `onReady` exists for. The bearer is sealed in the
   * vault (`VaultTokenStore`, `main.rs:184`), so a start over a locked vault
   * cannot mint or read one — and nothing would retry.
   */
  it("does not start it over a sealed vault", async () => {
    loadMcpSettings.mockReturnValue({ enabled: true, port: 9111 });
    vaultStatus.mockResolvedValue(VAULT_SEALED);
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    expect(await screen.findByRole("heading", { name: "Workspace locked" })).toBeTruthy();
    await act(async () => {});
    expect(startMcpHttp).not.toHaveBeenCalled();
  });

  it("does not start it while the launch check has not answered", async () => {
    loadMcpSettings.mockReturnValue({ enabled: true, port: 9111 });
    vaultStatus.mockReturnValue(new Promise(() => {}));
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    expect(await screen.findByText("Checking whether the workspace is sealed")).toBeTruthy();
    await act(async () => {});
    expect(startMcpHttp).not.toHaveBeenCalled();
  });

  it("starts it when the reader unlocks, not only when the launch read finds it open", async () => {
    loadMcpSettings.mockReturnValue({ enabled: true, port: 9111 });
    vaultStatus.mockResolvedValue(VAULT_SEALED);
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    const field = await screen.findByLabelText("Master passphrase");
    vaultStatus.mockResolvedValue(VAULT_OPEN);
    await userEvent.type(field, "correct horse battery");
    await userEvent.click(screen.getByRole("button", { name: "Unlock workspace" }));
    await waitFor(() => expect(startMcpHttp).toHaveBeenCalledWith(9111));
  });

  it("starts nothing in web mode, where there is no vault and no server", async () => {
    isTauri.mockReturnValue(false);
    loadMcpSettings.mockReturnValue({ enabled: true, port: 9111 });
    await booted();
    await act(async () => {});
    expect(startMcpHttp).not.toHaveBeenCalled();
  });

  /**
   * The `mayOpen` half of it. A launch read that REFUSED leaves the cover up and
   * the vault's state unread (it fails closed), and the reconcile read that
   * follows can then land an `unlocked` the cover is deliberately not allowed to
   * act on. Reporting readiness from it would start the server behind a window
   * that is still showing the lock screen — the one place this ordering can go
   * wrong that is not simply "too early".
   */
  it("does not report readiness from a read the cover was not allowed to open on", async () => {
    loadMcpSettings.mockReturnValue({ enabled: true, port: 9111 });
    vaultStatus
      .mockRejectedValueOnce(new Error("the vault state was never managed"))
      .mockResolvedValue(VAULT_OPEN);
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    // The cover is up and stays up: only a read that followed a real unlock
    // attempt may lower it.
    expect(await screen.findByTestId("lock-cover")).toBeTruthy();
    await act(async () => {});
    expect(vaultStatus.mock.calls.length).toBeGreaterThan(1);
    expect(startMcpHttp).not.toHaveBeenCalled();
  });

  /**
   * #374 item 2's other half, and the pane's whole view of this effect.
   *
   * The URL a start returns was thrown away here, and `McpServer` reads
   * `mcpHttpStatus()` in its own effect at mount. Restoring a saved Settings tab
   * with the server enabled runs both at once — and `mcp_http_start` binds the
   * listener before `McpHttpManager` records anything as running, so that read
   * can legitimately answer `null` while the bind is in flight. Nothing told the
   * pane afterwards: it sat permanently on `not running`, offering a Start button
   * that restarts a live server and drops every agent request in flight.
   *
   * A settlement, not a status: the pane takes its own live read again. See
   * `lib/mcpAutoStart.ts` for why the URL is deliberately not published.
   */
  it("tells the Settings pane the start has settled, so a status read taken too early is retaken", async () => {
    loadMcpSettings.mockReturnValue({ enabled: true, port: 9111 });
    await booted();
    await waitFor(() => expect(startMcpHttp).toHaveBeenCalledWith(9111));
    await waitFor(() => expect(mcpAutoStartPhase()).toBe("settled"));
    // And it stays settled. A store re-marked per render is a pane re-reading
    // the backend on every keystroke elsewhere in the window.
    await act(async () => {});
    expect(mcpAutoStartPhase()).toBe("settled");
  });

  /**
   * The settlement alone left half the race open: between this call and its
   * settling — up to two seconds, since `stop_running` (`mcp.rs`) waits that
   * long on a listener a reload left behind — the pane's own read answers
   * `null`, it offers Start, and a click queues a second start that tears down
   * the server this one is bringing up. So the store carries the STATE: this
   * marks `starting` before the call, and the pane disables Start on it.
   */
  it("marks the start as in flight before it calls, so the pane can refuse a second one", async () => {
    loadMcpSettings.mockReturnValue({ enabled: true, port: 9111 });
    let finish: (url: string) => void = () => {};
    startMcpHttp.mockReturnValue(
      new Promise<string>((resolve) => {
        finish = resolve;
      }),
    );
    await booted();
    await waitFor(() => expect(startMcpHttp).toHaveBeenCalledWith(9111));
    expect(mcpAutoStartPhase()).toBe("starting");
    await act(async () => {
      finish("http://127.0.0.1:9111/mcp");
    });
    await waitFor(() => expect(mcpAutoStartPhase()).toBe("settled"));
  });

  /**
   * A refused start settles too. The failure is swallowed here — the pane's own
   * Start button is where a reader finds out — but the status is worth
   * re-reading either way, and a signal that only fired on success would be one
   * the pane could not tell from a start that never happened.
   */
  it("says the start settled even when it was refused", async () => {
    loadMcpSettings.mockReturnValue({ enabled: true, port: 9111 });
    startMcpHttp.mockRejectedValue(new Error("address already in use"));
    await booted();
    await waitFor(() => expect(startMcpHttp).toHaveBeenCalled());
    await waitFor(() => expect(mcpAutoStartPhase()).toBe("settled"));
  });

  /**
   * And nothing settles where nothing was started: the positive control for
   * both above, and what keeps the pane from re-reading the backend because
   * some other window came up.
   */
  it("announces nothing when there was no start to make", async () => {
    loadMcpSettings.mockReturnValue({ enabled: false, port: 8765 });
    await booted();
    await act(async () => {});
    expect(mcpAutoStartPhase()).toBe("idle");
  });

  /**
   * A refused start is reported nowhere and retried nowhere, exactly as
   * classic's `.catch(() => {})` leaves it: the window must not come up on a
   * failed auto-start, and the pane's own Start button is where a reader finds
   * out and tries again. Without the catch this is an unhandled rejection.
   */
  it("comes up anyway when the start is refused", async () => {
    loadMcpSettings.mockReturnValue({ enabled: true, port: 9111 });
    startMcpHttp.mockRejectedValue(new Error("address already in use"));
    await booted();
    await waitFor(() => expect(startMcpHttp).toHaveBeenCalled());
    expect(screen.getByRole("tablist")).toBeTruthy();
  });
});

it("shows saved display names on tabs while retaining the real context for operations", async () => {
  localStorage.setItem("srelens.contextProfiles", JSON.stringify({ prod: { displayName: "Production Europe", shortName: "PE" } }));
  await booted();
  act(() => store.openTab("/k/pods", { clusterName: "prod" }));
  expect(screen.getByRole("tab", { name: "Pods · Production Europe, context prod" })).toBeDefined();
  expect(store.currentWorkspace().tabs.find(tab => tab.route === "/k/pods")?.sub).toBe("prod");
  act(() => { screen.getByRole("tab", { name: "Pods · Production Europe, context prod" }).focus(); });
  expect((await screen.findByRole("tooltip")).textContent).toContain("prod");
  expect(await screen.findByPlaceholderText("Ask about PE / pods, or type / to search")).toBeDefined();
  act(() => setMark("prod", { ...defaultMark("prod"), name: "Production East" }));
  expect(screen.getByRole("tab", { name: "Pods · Production East, context prod" })).toBeDefined();
});


it.each(["/forwards", "/terminals", "/helm"])("shows the active context for a status-opened %s tab", async route => {
  loadTabsState.mockReturnValue(defaultState([ctx("prod")]));
  await booted();
  act(() => store.openTab(route));
  const opened = store.getState().workspaces[0].tabs.find(t => t.route === route)!;
  expect(opened.sub).toBeUndefined();
  const tab = screen.getByRole("tab", { name: `${opened.title} · prod` });
  act(() => { tab.focus(); });
  expect((await screen.findByRole("tooltip")).textContent).toContain("prod");
});

it("does not label an app-level tab with the active cluster", async () => {
  loadTabsState.mockReturnValue(defaultState([ctx("prod")]));
  await booted();
  act(() => { store.openTab("/settings"); });
  act(() => { screen.getByRole("tab", { name: "Settings" }).focus(); });
  expect((await screen.findByRole("tooltip")).textContent).not.toContain("prod");
});

/**
 * #370: `srelens://` links under the new design.
 *
 * The backend queues every link and only nudges (`deep_link.rs`), so a window
 * that never drains leaves each one queued and opens nothing, which is what
 * this design did until now. Classic's consumer is the model: subscribe, then
 * drain; hold what is drained until the contexts are listed; judge each link by
 * core's `checkDeepLink`; then open it on the cluster the LINK names.
 */
describe("Window — srelens:// deep links", () => {
  function twoClusters() {
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
  }

  /** What `deep_link.rs` emits once it has queued a link. */
  function nudge() {
    act(() => {
      for (const handler of bus.get("deep-link-pending") ?? []) handler(null);
    });
  }

  function tabFor(route: string) {
    return store.currentWorkspace().tabs.find((t) => t.route === route);
  }

  it("listens for the nudge before it drains, drains on mount, and lets go on unmount", async () => {
    let land!: () => void;
    subscribeGates.set("deep-link-pending", new Promise<void>((resolve) => (land = resolve)));
    await booted();
    // Draining before the listener lands leaves a gap: a link queued in it is
    // nudged to nobody and waits for whichever link happens to come next.
    expect(takePendingDeepLinks).not.toHaveBeenCalled();
    await act(async () => land());
    await waitFor(() => expect(takePendingDeepLinks).toHaveBeenCalledTimes(1));
    nudge();
    await waitFor(() => expect(takePendingDeepLinks).toHaveBeenCalledTimes(2));
    cleanup();
    expect(bus.get("deep-link-pending")?.size ?? 0).toBe(0);
  });

  it("holds a link drained before the contexts are listed, and opens it once they are", async () => {
    let answer!: (outcome: unknown) => void;
    listContexts.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    deepLinks.queue = ["srelens://cluster/stage"];
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(takePendingDeepLinks).toHaveBeenCalledTimes(1));
    // Taken off the backend's queue already, so it lives only here now — and
    // judged against no contexts it would be refused as naming none.
    await act(async () => answer({ contexts: [ctx("prod"), ctx("stage")] }));
    await waitFor(() => expect(store.activeRoute()).toBe("/overview"));
    expect(store.activeCluster()).toBe("stage");
    expect(screen.queryByText("Couldn't open that link")).toBeNull();
  });

  it("opens a cluster link on that cluster's overview, whichever cluster the rail is on", async () => {
    twoClusters();
    await booted();
    expect(store.activeCluster()).toBe("prod");
    deepLinks.queue = ["srelens://cluster/stage"];
    nudge();
    await waitFor(() => expect(store.activeRoute()).toBe("/overview"));
    expect(store.activeCluster()).toBe("stage");
    expect(tabFor("/overview")?.sub).toBe("stage");
  });

  it("opens a resource link's detail on the link's own cluster, not the one the rail is on", async () => {
    twoClusters();
    await booted();
    expect(store.activeCluster()).toBe("prod");
    deepLinks.queue = ["srelens://resource/stage/payments/Pod/web-7d4b"];
    nudge();
    await waitFor(() => expect(store.activeRoute()).toBe("/k/stage/Pod/payments/web-7d4b"));
    expect(tabFor("/k/stage/Pod/payments/web-7d4b")?.sub).toBe("stage");
    // The detail reads the cluster in its route, so this is what the tab
    // actually shows: stage's pod, and never prod's pod of the same name.
    await waitFor(() =>
      expect(getObjectSpy).toHaveBeenCalledWith("stage", "Pod", "payments", "web-7d4b"),
    );
    expect(getObjectSpy).not.toHaveBeenCalledWith("prod", "Pod", "payments", "web-7d4b");
  });

  it("opens a cluster-scoped resource link with no namespace", async () => {
    twoClusters();
    await booted();
    deepLinks.queue = ["srelens://resource/stage/-/Node/worker-1"];
    nudge();
    await waitFor(() => expect(store.activeRoute()).toBe("/k/stage/Node/-/worker-1"));
    expect(store.activeCluster()).toBe("stage");
  });

  it("says why it refused each link, one notice at a time, and opens none of them", async () => {
    await booted();
    const before = store.currentWorkspace().tabs.map((t) => t.route);
    deepLinks.queue = [
      "srelens://evil/prod",
      "srelens://cluster/staging",
      "srelens://resource/prod/default/Event/web.17f",
      "srelens://resource/prod/-/Pod/web",
    ];
    nudge();
    const reasons = [
      "It isn't a link srelens understands.",
      'No kube context named "staging".',
      "srelens can't open a Event directly.",
      "Pod is namespaced, so the link needs a namespace.",
    ];
    for (const reason of reasons) {
      const notice = await screen.findByRole("alert");
      expect(notice.textContent).toContain("Couldn't open that link");
      expect(notice.textContent).toContain(reason);
      fireEvent.click(screen.getByRole("button", { name: "Dismiss notice" }));
    }
    expect(screen.queryByRole("alert")).toBeNull();
    expect(store.currentWorkspace().tabs.map((t) => t.route)).toEqual(before);
  });

  it("drains only in the main window, and only on the desktop", async () => {
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} windowLabel="context-2" />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
    cleanup();
    isTauri.mockReturnValue(false);
    await booted();
    expect(takePendingDeepLinks).not.toHaveBeenCalled();
    expect(bus.has("deep-link-pending")).toBe(false);
  });

  it("holds a link that arrives behind the lock, and opens it once the vault opens", async () => {
    twoClusters();
    await booted();
    fireEvent.keyDown(window, { key: "L", metaKey: true, shiftKey: true });
    await screen.findByText("Workspace locked");
    deepLinks.queue = ["srelens://cluster/stage"];
    nudge();
    await waitFor(() => expect(takePendingDeepLinks).toHaveBeenCalledTimes(2));
    // Let the drained link land and every effect it wakes run, so the checks
    // below see what the window did with it rather than a drain still in flight.
    await act(async () => {
      await takePendingDeepLinks.mock.results[1].value;
    });
    // Behind the cover nothing in the workspace moves: no tab, no focus, no
    // probe of the cluster the link names.
    expect(store.activeCluster()).toBe("prod");
    expect(tabFor("/overview")).toBeUndefined();
    vaultStatus.mockResolvedValue(VAULT_OPEN);
    await userEvent.type(screen.getByLabelText("Master passphrase"), "aaaa1111aaaa");
    await userEvent.click(screen.getByRole("button", { name: "Unlock workspace" }));
    await waitFor(() => expect(store.activeRoute()).toBe("/overview"));
    expect(store.activeCluster()).toBe("stage");
  });

  /** The notices the window is drawing, oldest first: only the first is shown. */
  function shownNotice(): string | null {
    return document.querySelector('[data-slot="toast-frame"]')?.textContent ?? null;
  }

  /** Drain a nudge's links and let every effect they wake run. */
  async function deliver(...links: string[]) {
    deepLinks.queue = links;
    const before = takePendingDeepLinks.mock.calls.length;
    nudge();
    await waitFor(() => expect(takePendingDeepLinks.mock.calls.length).toBe(before + 1));
    await act(async () => {
      await takePendingDeepLinks.mock.results[before].value;
    });
  }

  /**
   * #855: boot finishes on a FAILED listing too — wholly, or partly with some
   * contexts and a reason — and that listing has not said a context is
   * missing. A link naming one it did not return waits; one notice says what
   * the listing failed with; the reload that answers cleanly opens it.
   */
  it("holds links while the listing has failed, says why once, and opens them when the contexts reload", async () => {
    listContexts.mockResolvedValue({
      contexts: [ctx("prod")],
      error: "open /home/dana/.kube/stage: permission denied",
    });
    await booted();
    // prod was listed and opens now; stage's links wait.
    await deliver(
      "srelens://resource/stage/payments/Pod/web-7d4b",
      "srelens://cluster/prod",
      "srelens://cluster/stage",
    );
    expect(store.activeRoute()).toBe("/overview");
    expect(store.activeCluster()).toBe("prod");
    expect(tabFor("/k/stage/Pod/payments/web-7d4b")).toBeUndefined();
    const notice = shownNotice() ?? "";
    expect(notice).toContain("That link will be checked once the contexts load");
    expect(notice).toContain("The kube contexts could not be listed. open /home/dana/.kube/stage: permission denied");
    expect(notice).not.toContain("No kube context named");

    // Another link while the listing is still failing joins the wait, and the
    // reader is not told twice.
    await deliver("srelens://resource/stage/-/Node/worker-1");
    fireEvent.click(screen.getByRole("button", { name: "Dismiss notice" }));
    expect(shownNotice()).toBeNull();

    // A reload that answers cleanly — Connections' Refresh, Home's Retry —
    // judges the held links again, in the order they came.
    act(() => setContexts([ctx("prod"), ctx("stage")]));
    await waitFor(() => expect(store.activeRoute()).toBe("/k/stage/Node/-/worker-1"));
    expect(store.activeCluster()).toBe("stage");
    expect(tabFor("/k/stage/Pod/payments/web-7d4b")?.sub).toBe("stage");
    expect(shownNotice()).toBeNull();

    // A later failure is a new one, and is said again.
    act(() => setContexts([ctx("prod")], "open /home/dana/.kube/stage: permission denied"));
    await deliver("srelens://cluster/stage");
    expect(shownNotice() ?? "").toContain("That link will be checked once the contexts load");
  });

  it("opens a link held behind a failed listing once an outside edit fixes the kubeconfig", async () => {
    listContexts.mockResolvedValue({
      contexts: [ctx("prod")],
      error: "open /home/dana/.kube/stage: permission denied",
    });
    await booted();
    await deliver("srelens://cluster/stage");
    expect(store.activeCluster()).not.toBe("stage");

    // The reader fixes the file in a terminal; the host's watcher says so, and
    // nobody has to find a Refresh button for the link they already clicked.
    listContexts.mockResolvedValue({ contexts: [ctx("prod"), ctx("stage")] });
    act(() => {
      for (const handler of bus.get("kubeconfig-changed") ?? []) handler(null);
    });
    await waitFor(() => expect(store.activeCluster()).toBe("stage"));
    expect(store.activeRoute()).toBe("/overview");
  });

  it("still refuses at once, while the listing has failed, what no listing can change", async () => {
    listContexts.mockResolvedValue({
      contexts: [ctx("prod")],
      error: "open /home/dana/.kube/stage: permission denied",
    });
    await booted();
    await deliver(
      "srelens://evil/stage",
      "srelens://resource/stage/default/Event/web.17f",
      "srelens://resource/stage/-/Pod/web",
    );
    for (const reason of [
      "It isn't a link srelens understands.",
      "srelens can't open a Event directly.",
      "Pod is namespaced, so the link needs a namespace.",
    ]) {
      expect(shownNotice()).toBe(`Couldn't open that link${reason}`);
      fireEvent.click(screen.getByRole("button", { name: "Dismiss notice" }));
    }
    expect(shownNotice()).toBeNull();
  });
});

/**
 * #101: a context window copied main's workspaces when it opened, so it reads
 * main's save again each time it is focused. Main holds the workspaces itself.
 */
describe("Window — main's protection reaches a context window (#101)", () => {
  async function bootedAs(windowLabel: string) {
    render(
      <ConsoleProvider>
        <Window ported={[]} onOpenInClassic={() => {}} windowLabel={windowLabel} />
      </ConsoleProvider>,
    );
    await waitFor(() => expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeDefined());
  }

  it("re-reads main's saved workspaces when a context window is focused", async () => {
    await bootedAs("ctx-stage");
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(refreshSetting).toHaveBeenCalledWith("srelens.next.workspaces");
  });

  it("asks the backend nothing when the main window is focused", async () => {
    await bootedAs("main");
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(refreshSetting).not.toHaveBeenCalledWith("srelens.next.workspaces");
  });

  // #968: a switch flipped in another window reaches this one on focus.
  it("re-reads the AI Assistant setting when the window is focused", async () => {
    await bootedAs("ctx-stage");
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(refreshSetting).toHaveBeenCalledWith("srelens.assistant");
  });
});
