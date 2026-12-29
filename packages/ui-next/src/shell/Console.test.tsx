import { useEffect } from "react";
import * as layout from "../lib/consoleLayout";
import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import fluxManifest from "../../../../examples/extensions/flux.json";
import { takeExtensionAction } from "../extensions/actionRequests";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Console } from "./Console";
import { invalidateAgentInventory } from "../lib/agentInventory";
import { ConsoleProvider, useConsole } from "../console";
import { setAssistantEnabled, setClusterAssistant } from "../lib/assistant";
import { pinContextKey, resetContexts, setContexts } from "../lib/clusters";
import { defaultState } from "../lib/tabs";
import { logsRoute } from "../screens/Logs";
import * as tabsStore from "../lib/tabsStore";
import { setNamespaces } from "../lib/workspace";
import { lockWorkspace, resetLock, __setKnownVaultMode } from "./LockGate";
import { describeError, extensionClusterResourceRoute, extensionClusterRoute, extensionRoute, type ClusterContext } from "@srelens/core";

const {
  useAgentRun,
  useRun,
  askAgent,
  clearAgentRun,
  dismissAgentError,
  selectRun,
  stopAgentRun,
  useActiveRunKey,
  chooseAgent,
  useRunSubject,
} = vi.hoisted(() => ({
  // What the conversation in the full view is ABOUT — the dock asks the store
  // rather than deriving it from `/agent`, which is not a subject.
  useRunSubject: vi.fn<() => { about: unknown; route: string } | undefined>(() => undefined),
  chooseAgent: vi.fn(),
  selectRun: vi.fn(),
  stopAgentRun: vi.fn(),
  // Typed, or `vi.fn(() => null)` infers `() => null` and a test cannot hand
  // it a real key.
  useActiveRunKey: vi.fn<() => string | null>(() => null),
  useAgentRun: vi.fn(),
  // The dock reads its OWN route's run, not the active one — so this is the
  // hook under test here, and tests that care about which key it was handed
  // assert on its argument.
  useRun: vi.fn(),
  askAgent: vi.fn(),
  clearAgentRun: vi.fn(),
  dismissAgentError: vi.fn(),
}));
vi.mock("../lib/agentRun", () => ({
  useAgentRun,
  useRun,
  askAgent,
  clearAgentRun,
  dismissAgentError,
  selectRun,
  stopAgentRun,
  useActiveRunKey,
  chooseAgent,
  useRunSubject,
  // What `lib/assistant` asks when a switch flips (#968): no run is busy here.
  getRunSummaries: () => [],
  getRun: () => ({ busy: false }),
  getRunSubject: () => undefined,
}));

// The dock is desktop-only: nothing in a browser can answer a question, since
// `api_command.rs` has no `chat_*` arm. jsdom is not Tauri, so without this
// every test below would be asserting about a dock that correctly renders
// nothing. The web case has its own test.
const { isTauri, listAgents, isApplePlatform } = vi.hoisted(() => ({
  isTauri: vi.fn(() => true),
  listAgents: vi.fn(),
  // `apple` comes from the PROVIDER now, which derives it rather than taking a
  // prop — so the platform is mocked here instead of passed to `setup`.
  isApplePlatform: vi.fn(() => true),
}));
/**
 * `readImageFile` is mocked so a test can hold a read OPEN — the race between
 * an asynchronous `FileReader` and a synchronous Enter is the whole point of
 * one test below. The default resolves the same shape the real one does, which
 * is all the other image tests here ever asserted.
 */
const { readImageFile } = vi.hoisted(() => ({
  readImageFile: vi.fn<(f: File) => Promise<string>>(),
}));
vi.mock("../lib/pastedImages", async (orig) => ({
  ...(await orig<typeof import("../lib/pastedImages")>()),
  readImageFile,
}));

// What the palette searches by name (#305). Empty unless a test fills it.
const { listResource, listCrds } = vi.hoisted(() => ({ listResource: vi.fn(), listCrds: vi.fn() }));
vi.mock("@srelens/core", async (orig) => ({
  ...(await orig<typeof import("@srelens/core")>()),
  isTauri,
  listAgents,
  isApplePlatform,
  listResource,
  listCrds,
}));

// Installed apps, for the palette's app commands (#544). Empty unless a test fills it.
const installed = vi.hoisted(() => ({ plugins: [] as unknown[] }));
vi.mock("../extensions/inventoryStore", async (orig) => ({
  ...(await orig<typeof import("../extensions/inventoryStore")>()),
  useExtensions: () => ({ status: "ready", data: { schemaVersion: 1, nextRevision: 2, plugins: installed.plugins }, reload: () => {} }),
}));

/** The store's shape, defaulted to idle-and-empty — every test overrides only
 *  the fields it cares about, the same convention `Composer.test.tsx` uses
 *  for the same store. */
function runState(overrides: { turns?: unknown[]; gates?: unknown[]; busy?: boolean } = {}) {
  return { turns: [], gates: [], busy: false, generation: 0, agentKind: "claude", ...overrides };
}

/** Sets the console's scope, which `Window`'s own effect does in the shipped
 *  tree and nothing does here. */
function Scoped({ scope }: { scope: string }) {
  const { setScope } = useConsole();
  useEffect(() => setScope(scope), [scope, setScope]);
  return null;
}

/** Anything else on screen, putting a question to the console from outside it. */
function Elsewhere() {
  const { ask } = useConsole();
  return (
    <button type="button" onClick={() => ask("x")}>
      Ask from elsewhere
    </button>
  );
}

function setup({ onToggleTheme = () => {} }: { onToggleTheme?: () => void } = {}) {
  // The dock takes no props now: it reads `apple` and `onToggleTheme` from the
  // provider, so it can be mounted anywhere beneath it — the window's bottom
  // edge on most screens, and `/agent`'s own main column on that one.
  return render(
    <ConsoleProvider onToggleTheme={onToggleTheme}>
      <Elsewhere />
      <Console />
    </ConsoleProvider>,
  );
}

/** The same shape `Window.test.tsx`'s own `ctx` builds, for the tests below
 *  that need a real, resolvable cluster context rather than the empty
 *  default. */
const ctx = (stableId: string, name = stableId): ClusterContext => ({
  name,
  stableId,
  key: stableId,
  pinnedId: `srelens-context:/work/${stableId}`,
  cluster: name,
  server: "",
  isCurrent: false,
  sourceFile: "/home/dana/.kube/config",
  authKind: "client certificate",
});

/** The cluster every test starts with — see the `setContexts` note below. */
const HARNESS_CTX = ctx("prod-eu-id", "prod-eu");

beforeEach(() => {
  // A clean workspace for every test: the route-aware suggestions test opens
  // a `/logs` tab of its own, and nothing here may leak into a later test —
  // the store is module-level, not reset between tests on its own.
  // The active cluster comes from the tabs store, so the workspace has to hold
  // it for `useActiveContext` to resolve.
  tabsStore.setState(defaultState([HARNESS_CTX]));
  resetLock();
  listResource.mockReset().mockResolvedValue({ items: [] });
  listCrds.mockReset().mockResolvedValue({ crds: [] });
  isTauri.mockReturnValue(true);
  isApplePlatform.mockReturnValue(true);
  listAgents.mockResolvedValue([
    { kind: "claude", label: "Claude Code", available: true, gated: false, path: "/c", version: "1", installUrl: "" },
  ]);
  // Saying `isTauri` is true means a vault EXISTS, and a fresh lock store has
  // read no mode — which counts as covered, so `sealed` would hide the dock
  // for a reason that has nothing to do with the test. Same beforeEach line,
  // and same reason, as `AgentConsent.test.tsx`.
  __setKnownVaultMode("unlocked");
  // A cluster, because the console now refuses to send without one: every MCP
  // tool call takes an explicit context, and a question sent with none lets the
  // agent pick its own. A harness with no cluster was asserting about a send
  // that the shipped app would refuse. Tests that need the refusal clear this
  // themselves.
  resetContexts();
  setContexts([HARNESS_CTX]);
  useAgentRun.mockReset().mockReturnValue(runState());
  useRun.mockReset().mockReturnValue(runState());
  // Nothing selected by default. Left un-reset, a test that pins a selected
  // conversation's cluster leaks it into every later placeholder assertion.
  useRunSubject.mockReset().mockReturnValue(undefined);
  readImageFile.mockReset().mockResolvedValue("data:image/png;base64,AAA");
  // `true` = the store TOOK the question, which is what the composer clears its
  // draft on. A mock returning `undefined` reads as refused, and every
  // send-then-type test would see the two questions concatenated.
  askAgent.mockReset().mockResolvedValue(true);
  clearAgentRun.mockReset();
  selectRun.mockReset();
  stopAgentRun.mockReset();
  chooseAgent.mockReset();
  useActiveRunKey.mockReset().mockReturnValue(null);
  layout.__resetConsoleLayoutForTests();
});

describe("Console", () => {
  it("is resized from its top edge, the reader's height kept by the app (#944)", async () => {
    const user = userEvent.setup();
    useAgentRun.mockReturnValue(runState({ turns: [{ id: 1, role: "user", text: "how many pods fit?", calls: [], at: 1 }] }));
    useRun.mockReturnValue(runState({ turns: [{ id: 1, role: "user", text: "how many pods fit?", calls: [], at: 1 }] }));
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    const grip = screen.getByRole("separator", { name: "Resize console" });
    fireEvent.keyDown(grip, { key: "End" });
    // The window's height less the room the page always keeps.
    expect(layout.consoleHeight()).toBe(layout.consoleHeightBounds(window.innerHeight).max);
    expect(screen.getByRole("log").style.height).toBe(`${layout.consoleHeight()}px`);
  });

  it("fills the content area when maximized, and steps back when it is folded away (#944)", async () => {
    const user = userEvent.setup();
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    await user.click(screen.getByRole("button", { name: "Maximize console" }));
    expect(layout.consoleMaximized()).toBe(true);
    expect(screen.queryByRole("separator")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Minimize console" }));
    expect(layout.consoleMaximized()).toBe(false);
  });

  it("hands the room the page above can spare to the dock (#948)", async () => {
    const user = userEvent.setup();
    useAgentRun.mockReturnValue(runState({ turns: [{ id: 1, role: "user", text: "q", calls: [], at: 1 }] }));
    useRun.mockReturnValue(runState({ turns: [{ id: 1, role: "user", text: "q", calls: [], at: 1 }] }));
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Elsewhere />
        <Console spareAbove={40} />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(screen.getByRole("log").style.maxHeight).toContain("px)");
  });

  it("offers neither Maximize nor a grip in the full view, where the screen is the conversation", () => {
    render(<ConsoleProvider onToggleTheme={() => {}}><Console fullView /></ConsoleProvider>);
    expect(screen.queryByRole("button", { name: "Maximize console" })).toBeNull();
    expect(screen.queryByRole("separator")).toBeNull();
  });

  it("keeps a dragged height off the full view's command list, which it could not shrink", async () => {
    layout.setConsoleHeight(500);
    render(<ConsoleProvider onToggleTheme={() => {}}><Console fullView /></ConsoleProvider>);
    await userEvent.type(screen.getByRole("textbox", { name: "Console prompt" }), "/");
    expect(screen.getByRole("log").style.height).toBe("");
  });

  it("asks the agent with what was typed at the prompt, and clears it", async () => {
    const user = userEvent.setup();
    setup();
    const input = screen.getByRole("textbox", { name: "Console prompt" }) as HTMLInputElement;
    await user.type(input, "why{Enter}");
    // The cluster travels with the question: every MCP tool call takes an
    // explicit context, and an agent given none has to guess one.
    expect(askAgent).toHaveBeenCalledWith("why", expect.objectContaining({ about: expect.objectContaining({ cluster: expect.any(String) }) }));
    expect(input.value).toBe("");
  });

  /**
   * The dock shows the conversation about the thing the reader is LOOKING at,
   * and follows them as they navigate. `/agent` is the surface that stays put,
   * on whatever the rail selected — these are the two halves of "one
   * conversation per subject".
   */
  it("reads the run for its OWN route, not whichever was asked into last", async () => {
    const prod = ctx("prod-eu-id", "prod-eu");
    setContexts([prod]);
    tabsStore.setState(defaultState([prod]));
    tabsStore.openTab(logsRoute("Pod", "ns", "ai-editor"), { clusterName: "prod-eu" });
    setup();
    // The key it asked for names the pod, not the cluster alone.
    expect(useRun).toHaveBeenCalledWith(expect.stringContaining("Pod"));
    expect(useRun).toHaveBeenCalledWith(expect.stringContaining("ai-editor"));
    // And never the ambient "whatever is active" read.
    expect(useAgentRun).not.toHaveBeenCalled();
  });

  it("changes which conversation it shows when the reader navigates", async () => {
    const prod = ctx("prod-eu-id", "prod-eu");
    setContexts([prod]);
    tabsStore.setState(defaultState([prod]));
    tabsStore.openTab(logsRoute("Pod", "ns", "ai-editor"), { clusterName: "prod-eu" });
    const view = setup();
    const onPod = useRun.mock.calls.at(-1)?.[0];

    view.unmount();
    useRun.mockClear();
    tabsStore.openTab("/k/statefulsets", { clusterName: "prod-eu" });
    setup();
    const onList = useRun.mock.calls.at(-1)?.[0];

    expect(onList).not.toBe(onPod);
    expect(onList).toContain("statefulsets");
  });

  /**
   * "How to go to full mode, tab view" — there was no way from the dock to
   * `/agent` at all; a reader had to know the left nav has an Agent entry
   * under Investigate.
   */
  it("offers a way into the full view, and opens it on the dock's own conversation", async () => {
    const user = userEvent.setup();
    const prod = ctx("prod-eu-id", "prod-eu");
    setContexts([prod]);
    tabsStore.setState(defaultState([prod]));
    tabsStore.openTab(logsRoute("Pod", "ns", "ai-editor"), { clusterName: "prod-eu" });
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));

    await user.click(screen.getByRole("button", { name: /full view/i }));

    // The /agent tab is open...
    const routes = tabsStore.currentWorkspace().tabs.map((t) => t.route);
    expect(routes).toContain("/agent");
    // ...and it shows the subject the dock was on, not whichever conversation
    // happened to be active.
    expect(selectRun).toHaveBeenCalledWith(expect.stringContaining("ai-editor"));
  });

  it("clears its OWN conversation, not whichever is active", async () => {
    const user = userEvent.setup();
    const prod = ctx("prod-eu-id", "prod-eu");
    setContexts([prod]);
    tabsStore.setState(defaultState([prod]));
    tabsStore.openTab(logsRoute("Pod", "ns", "ai-editor"), { clusterName: "prod-eu" });
    useRun.mockReturnValue(runState({ turns: [{ id: 1, role: "user", text: "q", calls: [], at: 1 }] }));
    setup();
    // The Clear control exists only on an open dock.
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    await user.click(screen.getByRole("button", { name: /clear console/i }));
    // Keyed, not ambient: the dock and `/agent` can be showing different runs.
    expect(clearAgentRun).toHaveBeenCalledWith(expect.stringContaining("ai-editor"));
  });

  it("pins the cluster on screen to the question, by name", async () => {
    const user = userEvent.setup();
    const prod = ctx("prod-eu-id", "prod-eu");
    setContexts([prod]);
    tabsStore.setState(defaultState([prod]));
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "what is unhealthy{Enter}");
    // By name — an `expect.any(String)` here would pass on the empty context
    // this dock sends when no cluster is active, which is the bug.
    expect(askAgent).toHaveBeenCalledWith(
      "what is unhealthy",
      expect.objectContaining({ about: expect.objectContaining({ cluster: "prod-eu" }) }),
    );
  });

  /**
   * The end-to-end shape of the defect a screenshot caught. On a pod's logs
   * tab, "Summarise this stream" reached the agent with the cluster alone —
   * no namespace, no pod — so it had no target and went hunting through
   * `kube-system` and three unrelated namespaces for a stream to read.
   */
  it("carries the pod and namespace when the question is asked from a logs tab", async () => {
    const user = userEvent.setup();
    const prod = ctx("prod-eu-id", "prod-eu");
    setContexts([prod]);
    tabsStore.setState(defaultState([prod]));
    // The reader is on ai-editor's logs, exactly as in the report.
    tabsStore.openTab(logsRoute("Pod", "m01-cnips-01-services", "ai-editor"), { clusterName: "prod-eu" });
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "summarise this stream{Enter}");
    expect(askAgent).toHaveBeenCalledWith(
      "summarise this stream",
      expect.objectContaining({
        about: expect.objectContaining({
          cluster: "prod-eu",
          namespace: "m01-cnips-01-services",
          kind: "Pod",
          name: "ai-editor",
          surface: "logs",
        }),
      }),
    );
  });

  /**
   * An app's page pins its cluster in its route (#695), as a detail tab does
   * (#834), so the rail can be somewhere else. The dock's label names the tab's
   * cluster, so a question sent to the rail's names one and reaches the other.
   */
  const APP_ROUTES = [
    ["a list, where a peek opens", extensionClusterRoute("prod", "org.example.argocd", "applications")],
    ["a resource's tab", extensionClusterResourceRoute("prod", "org.example.argocd", "applications", "payments", "web")],
  ];
  const onAppWithTheRailElsewhere = (route: string) => {
    const contexts = [ctx("prod", "prod-eu"), ctx("stage", "stage-eu")];
    setContexts(contexts);
    tabsStore.setState(defaultState(contexts));
    tabsStore.setActiveCluster("stage", "stage-eu");
    tabsStore.openTab(route, { clusterName: "prod-eu" });
    expect(tabsStore.currentWorkspace().activeCluster).toBe("stage");
  };

  it.each(APP_ROUTES)("asks from %s about the app's cluster, not the rail's", async (_, route) => {
    const user = userEvent.setup();
    onAppWithTheRailElsewhere(route);
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(askAgent).toHaveBeenCalledWith("x", expect.objectContaining({ about: expect.objectContaining({ cluster: "prod-eu" }) }));
  });

  it.each(APP_ROUTES)("narrows a question from %s to the app's cluster, not the rail's", async (_, route) => {
    const user = userEvent.setup();
    onAppWithTheRailElsewhere(route);
    setNamespaces("prod", ["payments"]);
    setNamespaces("stage", ["somewhere-else"]);
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(askAgent).toHaveBeenCalledWith("x", expect.objectContaining({ about: expect.objectContaining({ namespaces: ["payments"] }) }));
  });

  it("does not retarget a legacy app page when another context reuses its old display name", async () => {
    const user = userEvent.setup();
    const original = ctx("original-id", "cluster/a");
    const stage = ctx("stage-id", "stage");
    const initial = [original, stage];
    setContexts(initial);
    tabsStore.setState(defaultState(initial));
    tabsStore.setActiveCluster(stage.stableId, stage.name);
    tabsStore.openTab(extensionRoute("cluster/a", "org.example.argocd", "applications"), {
      clusterName: original.name,
    });

    // ExtensionPage has pinned `original-id` locally. Its static route still
    // says `cluster/a`, so a fresh name lookup after this listing would point
    // the console at the replacement while the visible page stays original.
    const renamed = { ...original, name: "first/cluster/a" };
    const replacement = ctx("replacement-id", "cluster/a");
    setContexts([renamed, replacement, stage]);
    setNamespaces(replacement.stableId, ["replacement-only"]);

    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    const box = screen.getByRole("textbox", { name: "Console prompt" });
    await user.type(box, "what is on this page");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByText(/no cluster is active/i)).toBeTruthy();
    expect(askAgent).not.toHaveBeenCalled();
  });

  it("asks about the rail's cluster from an app page that cannot say which cluster it is on", async () => {
    const user = userEvent.setup();
    const stage = ctx("stage", "stage-eu");
    setContexts([stage]);
    tabsStore.setState(defaultState([stage]));
    tabsStore.openTab(extensionClusterRoute("gone", "org.example.argocd", "applications"), { clusterName: "gone" });
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(askAgent).toHaveBeenCalledWith("x", expect.objectContaining({ about: expect.objectContaining({ cluster: "stage-eu" }) }));
  });

  it("opens and forwards a question asked from anywhere else", async () => {
    const user = userEvent.setup();
    setup();
    // Closed to begin with: nothing to read, so no output region.
    expect(screen.queryByRole("log")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    // Opened: the prompt is on screen and focused-ready. Not the output
    // region — an empty conversation has no body now, so asserting one would
    // be asserting the placeholder that was just removed.
    expect(screen.getByRole("textbox", { name: "Console prompt" })).toBeDefined();
    expect(askAgent).toHaveBeenCalledWith("x", expect.objectContaining({ about: expect.objectContaining({ cluster: expect.any(String) }) }));
  });

  /**
   * "This still has duplicate in chat box and header, drop from one place."
   * The scope was a chip above the prompt, the dock header's pill, AND the
   * prompt's own placeholder — the same long context name three times in a
   * column.
   */
  it("names the scope once above the prompt, not twice", async () => {
    const user = userEvent.setup();
    const scope = "prod-eu / pods";
    useRun.mockReturnValue(runState());
    tabsStore.setState(defaultState([]));
    tabsStore.openTab("/k/pods");
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Scoped scope={scope} />
        <Elsewhere />
        <Console />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));

    // The placeholder is the copy that stays — it sits where the chip was, and
    // it is what the prompt is for. It is an attribute, so it is not one of
    // the text nodes counted below.
    expect(screen.getByRole("textbox", { name: "Console prompt" }).getAttribute("placeholder")).toBe(
      `Ask about ${scope}, or type / to search`,
    );
    // Once on the screen, in the dock's header. The chip that repeated it
    // between the header and the placeholder is gone.
    expect(screen.getAllByText(scope)).toHaveLength(1);
  });

  /**
   * Codex P1: the full-view composer submitted with `route === "/agent"`, so
   * `askAgent` recomputed the destination as `<cluster>|/agent` — every
   * follow-up typed under a pod's transcript started a separate run and left
   * that conversation's CLI resume behind.
   */
  it("continues the selected conversation from the full-view composer", async () => {
    const user = userEvent.setup();
    const subject = {
      about: { cluster: "prod-eu", namespace: "ns", kind: "Pod", name: "ai-editor" },
      route: "/k/pods/ns/ai-editor",
    };
    useRunSubject.mockReturnValue(subject);
    useActiveRunKey.mockReturnValue("prod-eu|Pod|ns|ai-editor");
    useRun.mockReturnValue(
      runState({ turns: [{ id: 1, role: "user", text: "why is it restarting", calls: [], at: 1 }] }),
    );
    tabsStore.setState(defaultState([HARNESS_CTX]));
    tabsStore.openTab("/agent");
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Elsewhere />
        <Console fullView />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    const box = screen.getByRole("textbox", { name: "Console prompt" });
    await user.type(box, "and now");
    fireEvent.keyDown(box, { key: "Enter" });

    await vi.waitFor(() => {
      // The KEY the dock is showing, named outright. Deriving it from the
      // subject reached a different run whenever the key was aliased — a
      // conversation opened beside a live one about the same subject — and the
      // subject still travels for the preface.
      expect(askAgent).toHaveBeenCalledWith(
        "and now",
        expect.objectContaining({
          key: "prod-eu|Pod|ns|ai-editor",
          about: subject.about,
          route: subject.route,
        }),
      );
    });
  });

  /**
   * Codex P1, round 3: a dock expanded in the full view before its first
   * question has NO stored subject, so the fallback produced
   * `<cluster>|/agent` and the question left the transcript on screen.
   */
  it("names the selected run even when it has no stored subject yet", async () => {
    const user = userEvent.setup();
    useRunSubject.mockReturnValue(undefined);
    useActiveRunKey.mockReturnValue("prod-eu|Pod|ns|ai-editor");
    tabsStore.setState(defaultState([HARNESS_CTX]));
    tabsStore.openTab("/agent");
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Elsewhere />
        <Console fullView />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    askAgent.mockClear();
    const box = screen.getByRole("textbox", { name: "Console prompt" });
    await user.type(box, "and now");
    fireEvent.keyDown(box, { key: "Enter" });
    await vi.waitFor(() => {
      expect(askAgent).toHaveBeenCalledWith(
        "and now",
        expect.objectContaining({ key: "prod-eu|Pod|ns|ai-editor" }),
      );
    });
  });

  it("names no run key outside the full view, where the surface IS the subject", async () => {
    const user = userEvent.setup();
    tabsStore.setState(defaultState([HARNESS_CTX]));
    tabsStore.openTab("/k/pods");
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    // `runKeyFor` is right for every screen's own composer — an explicit key
    // here would freeze the dock onto whichever run it was showing when the
    // reader navigated.
    expect(askAgent).toHaveBeenCalledWith("x", expect.not.objectContaining({ key: expect.anything() }));
  });

  it("falls back to its own route when the conversation recorded no subject", async () => {
    const user = userEvent.setup();
    // A run restored from a file written before the subject was recorded. The
    // old behaviour rather than a crash.
    useRunSubject.mockReturnValue(undefined);
    useActiveRunKey.mockReturnValue("prod-eu|/k/pods");
    tabsStore.setState(defaultState([HARNESS_CTX]));
    tabsStore.openTab("/agent");
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Elsewhere />
        <Console fullView />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    const box = screen.getByRole("textbox", { name: "Console prompt" });
    await user.type(box, "and now");
    fireEvent.keyDown(box, { key: "Enter" });
    await vi.waitFor(() => {
      expect(askAgent).toHaveBeenCalledWith("and now", expect.objectContaining({ route: "/agent" }));
    });
  });

  /**
   * Codex P1: every MCP tool call takes an explicit context. With no active
   * cluster the console sent `about.cluster === ""`, letting the agent pick a
   * context of its own — and keyed the run under an empty cluster, so it
   * vanished from the dock once a context resolved.
   */
  it("refuses a question when no cluster is active, and says so", async () => {
    const user = userEvent.setup();
    resetContexts();
    tabsStore.setState(defaultState([]));
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    const box = screen.getByRole("textbox", { name: "Console prompt" });
    await user.type(box, "what is unhealthy");
    fireEvent.keyDown(box, { key: "Enter" });

    expect(await screen.findByText(/no cluster is active/i)).toBeTruthy();
    expect(askAgent).not.toHaveBeenCalled();
  });

  it("refuses both screen asks and typed questions for a paused cluster", async () => {
    const user = userEvent.setup();
    setup();
    act(() => tabsStore.setClusterPaused(tabsStore.currentWorkspace().id, HARNESS_CTX.stableId, true));
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    const box = screen.getByRole("textbox", { name: "Console prompt" });
    await user.type(box, "why is it failing");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(askAgent).not.toHaveBeenCalled();
    expect((box as HTMLTextAreaElement).value).toBe("why is it failing");
    expect(screen.getByText(/Reconnect .* to send a question/)).toBeTruthy();
  });

  it("checks the selected conversation's cluster even when the rail is elsewhere", async () => {
    const stage = ctx("stage-id", "staging");
    setContexts([HARNESS_CTX, stage]);
    tabsStore.setState(defaultState([HARNESS_CTX, stage]));
    tabsStore.setActiveCluster(stage.stableId, stage.name);
    tabsStore.setClusterPaused(tabsStore.currentWorkspace().id, HARNESS_CTX.stableId, true);
    tabsStore.openTab("/agent");
    useRunSubject.mockReturnValue({ about: { cluster: HARNESS_CTX.name }, route: "/overview" });
    useActiveRunKey.mockReturnValue("prod-eu|overview");
    render(<ConsoleProvider onToggleTheme={() => {}}><Console fullView /></ConsoleProvider>);
    const box = screen.getByRole("textbox", { name: "Console prompt" });
    await userEvent.type(box, "inspect prod");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(askAgent).not.toHaveBeenCalled();
    expect(screen.getByText("Reconnect prod-eu to send a question")).toBeTruthy();
  });

  /**
   * Codex P1: this component renders `null` in a browser, but the guard sits
   * BELOW the effect that registers the submit handler — so a screen's own Ask
   * button still reached `askAgent`, whose `chat_start` came back unsupported,
   * with no dock on screen to show the failure.
   */
  it("sends a browser reader to the agent screen instead of a question that cannot be answered", async () => {
    const user = userEvent.setup();
    isTauri.mockReturnValue(false);
    tabsStore.setState(defaultState([HARNESS_CTX]));
    setup();
    // `ask()` from a screen-level control, which is the path that reached this.
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));

    expect(askAgent).not.toHaveBeenCalled();
    // `/agent` is where the explanation lives, and opening it is the one
    // useful thing available.
    expect(tabsStore.currentWorkspace().tabs.map((t) => t.route)).toContain("/agent");
  });

  /**
   * Codex P2, round 5: the dock has two mount points — the window's bottom
   * edge and `/agent`'s own main column — and switching between them unmounts
   * one and mounts the other. A draft held in component state was silently
   * lost, along with any pasted screenshot.
   */
  it("keeps a draft when the dock is remounted somewhere else", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(runState());
    tabsStore.setState(defaultState([HARNESS_CTX]));
    /*
      One provider, and the dock at two DIFFERENT positions in the tree — which
      is what a tab switch actually does: `Window`'s own instance unmounts as
      its condition flips, and `/agent`'s mounts inside the screen.

      The first version of this rendered `full ? <Console fullView/> :
      <Console/>` in one position, so React reconciled them as the same element
      and never unmounted anything — it passed with the whole fix reverted.
    */
    function Host({ full }: { full: boolean }) {
      return (
        <ConsoleProvider onToggleTheme={() => {}}>
          <Elsewhere />
          {!full && (
            <div data-mount="window">
              <Console />
            </div>
          )}
          {full && (
            <section data-mount="agent">
              <Console fullView />
            </section>
          )}
        </ConsoleProvider>
      );
    }
    const view = render(<Host full={false} />);
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "half a question");

    // The reader switches to the agent tab, where the dock mounts elsewhere.
    view.rerender(<Host full />);

    expect((screen.getByRole("textbox", { name: "Console prompt" }) as HTMLTextAreaElement).value).toBe(
      "half a question",
    );
  });

  /**
   * Codex P2, round 6: this dock's own run is idle while ANOTHER run's turn is
   * in flight, so the reader can submit and `askAgent` refuses. The clears ran
   * regardless, so the typed question and any screenshot went with it while the
   * alert said it had not been sent.
   */
  it("keeps the draft and the attachments when the store refuses the question", async () => {
    const user = userEvent.setup();
    const shot = () => new File([new Uint8Array([1, 2, 3])], "shot.png", { type: "image/png" });
    // The click that opens the dock asks "x" through `ask()`, and that one is
    // taken — otherwise it is restored into the field and this test types on
    // top of it. Only the submission below is refused.
    askAgent.mockResolvedValueOnce(true).mockResolvedValue(false);
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    const box = screen.getByRole("textbox", { name: "Console prompt" });
    fireEvent.paste(box, { clipboardData: { files: [shot()], types: ["Files"] } });
    await screen.findByAltText("Attachment 1");

    await user.type(box, "the refused question");
    fireEvent.keyDown(box, { key: "Enter" });
    await vi.waitFor(() => {
      expect(askAgent).toHaveBeenCalled();
    });
    // Flushed PAST the point a clear would have landed. `askAgent` having been
    // called is not enough: the clear happens after its promise resolves, so
    // the first draft of this test read the value a microtask too early and
    // passed with the fix reverted.
    await act(async () => {
      for (let i = 0; i < 10; i++) await Promise.resolve();
    });

    // Still there to send again once the other run finishes.
    expect((box as HTMLTextAreaElement).value).toBe("the refused question");
    expect(screen.getByAltText("Attachment 1")).toBeTruthy();
  });

  /**
   * Codex P1, round 6: a run started on cluster A survives a workspace switch
   * to cluster B, and `Recent runs` lists runs from every cluster — so
   * selecting it in the full view left the eyebrow, the placeholder and the
   * no-cluster check naming B while the question went to A. A surface naming
   * one cluster and acting on another is the #380 class of defect.
   */
  it("names the cluster the selected conversation will actually reach", async () => {
    const user = userEvent.setup();
    useRunSubject.mockReturnValue({
      about: { cluster: "prod-eu", namespace: "ns", kind: "Pod", name: "ai-editor" },
      route: "/k/pods/ns/ai-editor",
    });
    useActiveRunKey.mockReturnValue("prod-eu|Pod|ns|ai-editor");
    // The workspace has moved to a DIFFERENT cluster.
    resetContexts();
    setContexts([ctx("staging-id", "staging-eu")]);
    tabsStore.setState(defaultState([ctx("staging-id", "staging-eu")]));
    tabsStore.openTab("/agent");
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Scoped scope="staging-eu / agent" />
        <Elsewhere />
        <Console fullView />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));

    // The conversation's own cluster, not the workspace's.
    const placeholder =
      screen.getByRole("textbox", { name: "Console prompt" }).getAttribute("placeholder") ?? "";
    expect(placeholder).toContain("prod-eu");
    expect(placeholder).not.toContain("staging-eu");
  });

  /**
   * Codex P2, round 7: with the draft in the provider but the pending-read
   * count in component state, a tab switch mid-read reset the count to zero
   * while the read still in flight went on to append to the provider's
   * `images` — so the replacement composer allowed Enter, sent the question
   * without the screenshot, and the read attached it to the NEXT one.
   */
  it("still waits for a read that was started before the dock moved", async () => {
    const user = userEvent.setup();
    const shot = () => new File([new Uint8Array([1, 2, 3])], "shot.png", { type: "image/png" });
    let release: ((uri: string) => void) | undefined;
    readImageFile.mockImplementationOnce(() => new Promise<string>((res) => (release = res)));
    tabsStore.setState(defaultState([HARNESS_CTX]));

    function Host({ full }: { full: boolean }) {
      return (
        <ConsoleProvider onToggleTheme={() => {}}>
          <Elsewhere />
          {!full && (
            <div data-mount="window">
              <Console />
            </div>
          )}
          {full && (
            <section data-mount="agent">
              <Console fullView />
            </section>
          )}
        </ConsoleProvider>
      );
    }
    const view = render(<Host full={false} />);
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    askAgent.mockClear();
    fireEvent.paste(screen.getByRole("textbox", { name: "Console prompt" }), {
      clipboardData: { files: [shot()], types: ["Files"] },
    });
    await vi.waitFor(() => {
      expect(release).toBeDefined();
    });
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "what is wrong here");

    // The reader switches tabs while the read is still going.
    view.rerender(<Host full />);
    expect(await screen.findByText(/reading an image/i)).toBeTruthy();

    fireEvent.keyDown(screen.getByRole("textbox", { name: "Console prompt" }), { key: "Enter" });
    await act(async () => {
      for (let i = 0; i < 10; i++) await Promise.resolve();
    });
    // Still held: the read belongs to this question.
    expect(askAgent).not.toHaveBeenCalled();

    release?.("data:image/png;base64,AAA");
    await vi.waitFor(() => {
      expect(screen.queryByText(/reading an image/i)).toBeNull();
    });
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Console prompt" }), { key: "Enter" });
    await vi.waitFor(() => {
      expect(askAgent).toHaveBeenCalledWith(
        "what is wrong here",
        expect.objectContaining({ images: ["data:image/png;base64,AAA"] }),
      );
    });
  });

  /**
   * Codex P2, round 8: `askAgent`'s promise settles when the ANSWER settles,
   * which can be minutes — and the reader goes on typing the next question
   * meanwhile. Clearing at the end wiped that newer draft.
   */
  it("clears the prompt at once, not when the answer arrives", async () => {
    const user = userEvent.setup();
    let finish: ((ok: boolean) => void) | undefined;
    askAgent.mockImplementationOnce(async () => true);
    askAgent.mockImplementationOnce(() => new Promise<boolean>((res) => (finish = res)));
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    const box = screen.getByRole("textbox", { name: "Console prompt" });

    await user.type(box, "the first question");
    fireEvent.keyDown(box, { key: "Enter" });
    await vi.waitFor(() => {
      expect(finish).toBeDefined();
    });
    // Empty already, while the answer is still streaming.
    expect((box as HTMLTextAreaElement).value).toBe("");

    // The reader starts the next one while waiting.
    await user.type(box, "the next question");
    finish?.(true);
    await act(async () => {
      for (let i = 0; i < 10; i++) await Promise.resolve();
    });

    // Their newer draft survives the first answer settling.
    expect((box as HTMLTextAreaElement).value).toBe("the next question");
  });

  /**
   * Codex P2, round 8: the chip drew only for exactly ONE namespace and read
   * the ROUTE's context — so a list narrowed to several looked cluster-wide
   * while the preface restricted the agent to that set.
   */
  it("shows every namespace the next question will be narrowed to", async () => {
    const user = userEvent.setup();
    useRunSubject.mockReturnValue({
      about: { cluster: "prod-eu", namespaces: ["m01-prod-04-dataservices", "m01-prod-05-dataservices"] },
      route: "/k/statefulsets",
    });
    useActiveRunKey.mockReturnValue("prod-eu|/k/statefulsets");
    tabsStore.setState(defaultState([HARNESS_CTX]));
    tabsStore.openTab("/agent");
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Elsewhere />
        <Console fullView />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));

    // Both, and from the SELECTED run rather than from `/agent`'s own context.
    expect(screen.getByText("m01-prod-04-dataservices")).toBeTruthy();
    expect(screen.getByText("m01-prod-05-dataservices")).toBeTruthy();
  });

  /**
   * Codex P2, round 9: `reading` and `images` moved to the provider and
   * `attachError` did not — so a read FAILING after a tab switch set state on
   * the unmounted instance while the provider counter still decremented, and
   * the replacement composer showed neither an attachment nor a reason.
   */
  it("shows a read failure that arrives after the dock has moved", async () => {
    const user = userEvent.setup();
    const shot = () => new File([new Uint8Array([1, 2, 3])], "shot.png", { type: "image/png" });
    let fail: ((e: unknown) => void) | undefined;
    readImageFile.mockImplementationOnce(() => new Promise<string>((_, rej) => (fail = rej)));
    tabsStore.setState(defaultState([HARNESS_CTX]));

    function Host({ full }: { full: boolean }) {
      return (
        <ConsoleProvider onToggleTheme={() => {}}>
          <Elsewhere />
          {!full && (
            <div data-mount="window">
              <Console />
            </div>
          )}
          {full && (
            <section data-mount="agent">
              <Console fullView />
            </section>
          )}
        </ConsoleProvider>
      );
    }
    const view = render(<Host full={false} />);
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    fireEvent.paste(screen.getByRole("textbox", { name: "Console prompt" }), {
      clipboardData: { files: [shot()], types: ["Files"] },
    });
    await vi.waitFor(() => {
      expect(fail).toBeDefined();
    });

    // The reader switches tabs, then the read fails.
    view.rerender(<Host full />);
    fail?.(new Error("not an image"));

    // Said on the composer that is now on screen, not on the one that is gone.
    expect(await screen.findByText(/could not be read/i)).toBeTruthy();
  });

  /**
   * Codex P1 on #392, merged unfixed: a screen's Ask control reaches `ask()`,
   * which reached the COMPOSER's submit path — so a canned question carried
   * whatever the reader had attached and wiped what they had typed.
   */
  it("does not consume the composer when a screen asks its own question", async () => {
    const user = userEvent.setup();
    const shot = () => new File([new Uint8Array([1, 2, 3])], "shot.png", { type: "image/png" });
    setup();
    // Open the dock and get a draft and an attachment into it.
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    const box = screen.getByRole("textbox", { name: "Console prompt" });
    fireEvent.paste(box, { clipboardData: { files: [shot()], types: ["Files"] } });
    await screen.findByAltText("Attachment 1");
    await user.type(box, "half a question");
    askAgent.mockClear();

    // A screen's own Ask control fires its canned question.
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));

    await vi.waitFor(() => {
      expect(askAgent).toHaveBeenCalled();
    });
    // It went WITHOUT the reader's screenshot.
    expect(askAgent).toHaveBeenCalledWith("x", expect.objectContaining({ images: undefined }));
    // And their draft and attachment are untouched.
    expect((box as HTMLTextAreaElement).value).toBe("half a question");
    expect(screen.getByAltText("Attachment 1")).toBeTruthy();
  });

  it("does not drop a screen's question while the composer is reading an image", async () => {
    const user = userEvent.setup();
    const shot = () => new File([new Uint8Array([1, 2, 3])], "shot.png", { type: "image/png" });
    let release: ((uri: string) => void) | undefined;
    readImageFile.mockImplementationOnce(() => new Promise<string>((res) => (release = res)));
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    fireEvent.paste(screen.getByRole("textbox", { name: "Console prompt" }), {
      clipboardData: { files: [shot()], types: ["Files"] },
    });
    await vi.waitFor(() => {
      expect(release).toBeDefined();
    });
    askAgent.mockClear();

    // The composer's `reading` gate is about the composer's own question.
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    await vi.waitFor(() => {
      expect(askAgent).toHaveBeenCalledWith("x", expect.objectContaining({ images: undefined }));
    });
    release?.("data:image/png;base64,AAA");
  });

  /**
   * Codex P2 on #392, merged unfixed: the chip belonged to the composition, and
   * a successful submission cleared only the text and the images — so it sat
   * over every later blank question with no way to dismiss it.
   */
  it("clears an attachment failure with the question it belonged to", async () => {
    const user = userEvent.setup();
    const shot = () => new File([new Uint8Array([1, 2, 3])], "shot.png", { type: "image/png" });
    readImageFile.mockRejectedValueOnce(new Error("not an image"));
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    const box = screen.getByRole("textbox", { name: "Console prompt" });
    fireEvent.paste(box, { clipboardData: { files: [shot()], types: ["Files"] } });
    expect(await screen.findByText(/could not be read/i)).toBeTruthy();

    await user.type(box, "ask it anyway");
    fireEvent.keyDown(box, { key: "Enter" });

    await vi.waitFor(() => {
      expect(screen.queryByText(/could not be read/i)).toBeNull();
    });
  });

  it("keeps the attachment failure when the store refuses the question", async () => {
    const user = userEvent.setup();
    const shot = () => new File([new Uint8Array([1, 2, 3])], "shot.png", { type: "image/png" });
    readImageFile.mockRejectedValueOnce(new Error("not an image"));
    askAgent.mockResolvedValueOnce(true).mockResolvedValue(false);
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    const box = screen.getByRole("textbox", { name: "Console prompt" });
    fireEvent.paste(box, { clipboardData: { files: [shot()], types: ["Files"] } });
    await screen.findByText(/could not be read/i);

    await user.type(box, "ask it anyway");
    fireEvent.keyDown(box, { key: "Enter" });

    // Refused: the question comes back, and so does the reason it had no
    // screenshot on it.
    await vi.waitFor(() => {
      expect((box as HTMLTextAreaElement).value).toBe("ask it anyway");
    });
    expect(screen.getByText(/could not be read/i)).toBeTruthy();
  });

  it("prints the console accelerator for the platform", () => {
    setup();
    expect(screen.getByText("⌘K")).toBeDefined();
  });

  it("shows nothing at all when there is nothing to show yet", async () => {
    const user = userEvent.setup();
    // This was "Start here" over three route-aware suggestions. Removed with
    // the surface — "remove question not needed, make the dock clean" — so an
    // opened dock over an empty conversation is its composer and no more.
    tabsStore.openTab("/logs/Pod/checkout/api-0");
    setup();
    await user.click(screen.getByRole("textbox", { name: "Console prompt" }));
    expect(screen.queryByRole("log")).toBeNull();
    // Pinned on the copy too, not only on the region: the sets themselves are
    // gone from `agentSuggestions.ts`, and a query for the region alone would
    // pass if they came back inside some other container.
    expect(screen.queryByText("Summarise the last 500 lines")).toBeNull();
    expect(screen.queryByText(/start here/i)).toBeNull();
  });

  it("turns into the command palette when the query starts with a slash", async () => {
    const user = userEvent.setup();
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/");
    expect(await screen.findByText(/^Command$/)).toBeTruthy();
  });

  it("says so, verbatim, when no command matches", async () => {
    const user = userEvent.setup();
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/zzzz");
    expect(await screen.findByText("Nothing matches. Press ⏎ to ask the agent instead.")).toBeTruthy();
  });

  it("runs the matched command on Enter, rather than asking it as a question", async () => {
    const user = userEvent.setup();
    const onToggleTheme = vi.fn();
    setup({ onToggleTheme });
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/theme{Enter}");
    expect(onToggleTheme).toHaveBeenCalledTimes(1);
    expect(askAgent).not.toHaveBeenCalled();
  });

  // M14: `matched[0]` at the Enter handler had no fixture with more than one
  // match — mutating it to `matched[matched.length - 1]` passed every test in
  // this file, because "/theme" above matches exactly one command. Two
  // clusters whose names share a substring produce two "Switch to …" Cluster
  // commands in a KNOWN emission order (`clusterCommands` maps `deps.clusters`
  // in order), so the one Enter actually runs is observable in real store
  // state, not merely in which row happened to render on top.
  it("runs the FIRST matched command on Enter when the query matches several, not the last", async () => {
    const user = userEvent.setup();
    const contexts = [ctx("prod-eu-id", "prod-eu"), ctx("prod-us-id", "prod-us")];
    setContexts(contexts);
    tabsStore.setState(defaultState(contexts));
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/switch to prod{Enter}");
    // The first match is "Switch to prod-eu" (prod-eu-id is `clusters[0]`);
    // the LAST match is "Switch to prod-us". Only the first leaves the active
    // cluster at prod-eu-id — the mutation this test exists to catch would
    // leave it at prod-us-id instead.
    expect(tabsStore.currentWorkspace().activeCluster).toBe("prod-eu-id");
  });

  // P1a (#392 review): `setActiveCluster` refuses an id outside
  // `workspace.clusters` and returns the workspace untouched, but the command
  // went on to `openTab` regardless — relabelling a tab with a cluster that
  // never became active, and leaving every action under it running against
  // the previous cluster.
  it("offers no Cluster command for a context this workspace does not hold", async () => {
    const user = userEvent.setup();
    const inWorkspace = ctx("prod-eu-id", "prod-eu");
    const outside = ctx("prod-us-id", "prod-us");
    // The kubeconfig has both; the workspace holds only the first.
    setContexts([inWorkspace, outside]);
    tabsStore.setState(defaultState([inWorkspace]));
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/switch to prod");
    expect(await screen.findByText("Switch to prod-eu")).toBeTruthy();
    expect(screen.queryByText("Switch to prod-us")).toBeNull();
  });

  it("leaves the active cluster where it was when the only match is outside the workspace", async () => {
    const user = userEvent.setup();
    const inWorkspace = ctx("prod-eu-id", "prod-eu");
    const outside = ctx("staging-id", "staging");
    setContexts([inWorkspace, outside]);
    tabsStore.setState(defaultState([inWorkspace]));
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/switch to staging{Enter}");
    // No command matched, so §F's rule applies and the text is asked as a
    // question instead — what must NOT happen is a tab relabelled "staging"
    // over a workspace still pointed at prod-eu.
    expect(tabsStore.currentWorkspace().activeCluster).toBe("prod-eu-id");
    expect(tabsStore.currentWorkspace().tabs.some((t) => t.sub === "staging")).toBe(false);
  });

  it("clicking a command row runs it too, not only Enter", async () => {
    const user = userEvent.setup();
    const onToggleTheme = vi.fn();
    setup({ onToggleTheme });
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/theme");
    await user.click(await screen.findByText("Toggle theme"));
    expect(onToggleTheme).toHaveBeenCalledTimes(1);
  });

  /**
   * The web command dispatcher (`crates/server/src/api_command.rs`) has no
   * `chat_*` or `agent_list` arm, so a browser is offered the palette and no
   * question: a prompt that could only fail is worse than none (#392).
   */
  it("is the command palette, and offers no question, in the browser", async () => {
    isTauri.mockReturnValue(false);
    listAgents.mockRejectedValue(new Error("404 unknown command"));
    const user = userEvent.setup();
    setup();
    const input = screen.getByRole("textbox", { name: "Console prompt" });
    expect(input.getAttribute("placeholder")).toBe("Type / to search or run a command");
    await user.type(input, "why{Enter}");
    expect(askAgent).not.toHaveBeenCalled();
    expect(screen.getByText("The AI Assistant needs the desktop app.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open Settings" })).toBeNull();
    // Asked for again: the dock opened, and that is another element.
    const opened = screen.getByRole("textbox", { name: "Console prompt" });
    await user.clear(opened);
    await user.type(opened, "/pods{Enter}");
    expect(tabsStore.activeRoute()).toBe("/k/pods");
  });

  it("opens the agent screen for a screen's question in the browser, which is where the reason is", async () => {
    isTauri.mockReturnValue(false);
    const user = userEvent.setup();
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(tabsStore.activeRoute()).toBe("/agent");
    expect(askAgent).not.toHaveBeenCalled();
  });

  it("does not accept a question while the workspace is covered", () => {
    lockWorkspace();
    setup();
    expect(screen.queryByRole("textbox")).toBeNull();
  });
});

/**
 * I7: `ConsoleDock`'s own body already declares one `role="log"` live region
 * around whatever it is given as children (`ConsoleDock.tsx:187-193`).
 * `Transcript` used to declare a SECOND, nested one unconditionally — two
 * `role="log"` regions announce inconsistently and often twice, and the
 * kit's own doc on the `live` prop names exactly the palette/suggestions
 * scenario this fixes: a screen-reader user typing `/re` would have every
 * keystroke's re-rendered `CommandRows` read out inside a polite region,
 * three times over for one matched list.
 */
describe("Console — one live region, not two nested (I7)", () => {
  it("declares exactly one role=\"log\" element for the thread, not one nested inside the other", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(
      runState({ turns: [{ id: 1, role: "user", text: "hi", calls: [], at: 0 }] }),
    );
    setup();
    await user.click(screen.getByRole("textbox", { name: "Console prompt" }));
    expect(screen.getAllByRole("log")).toHaveLength(1);
  });

  it("keeps the dock's live region on for the ordinary transcript thread", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(
      runState({ turns: [{ id: 1, role: "user", text: "hi", calls: [], at: 0 }] }),
    );
    setup();
    await user.click(screen.getByRole("textbox", { name: "Console prompt" }));
    expect(screen.getByRole("log").getAttribute("aria-live")).toBe("polite");
  });

  it("turns the dock's live region off for the command palette, so a keystroke that changes the list is not read out", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(runState());
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    // The palette re-renders its whole body on every character; a polite
    // region would read the matched list out again each time (I7). The
    // suggestions list was the other case, and it no longer exists.
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/re");
    expect((await screen.findByRole("log")).getAttribute("aria-live")).toBe("off");
  });

  it("turns the dock's live region off for the command palette, so typing / does not re-announce the matched list", async () => {
    const user = userEvent.setup();
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/");
    expect(screen.getByRole("log").getAttribute("aria-live")).toBe("off");
  });
});


/**
 * I2's own point: `agentCommands.test.ts` proves `commandsFor` builds the
 * right commands against a MOCK `CommandDeps` — it never runs the real
 * closures `Console.tsx` assembles (`openAction`/`openResource` calling into
 * `detailRoute`/`logsRoute`/`openTab`). These tests run a command end to end
 * through the real dock, and check the real `tabsStore`'s resulting state —
 * not a spy on `openTab`, so a passing test means the actual navigation
 * happened, not merely that some function was invoked.
 */
describe("Console — debt 2's real navigation", () => {
  it("Follow logs opens the real logs route, carrying the resource's identity and the cluster", async () => {
    const user = userEvent.setup();
    const contexts = [ctx("prod", "prod-eu")];
    setContexts(contexts);
    // `defaultState`, not `setActiveCluster` on top of the empty default: the
    // latter refuses unless the id is already in the WORKSPACE's own
    // `clusters` list, which the plain `defaultState([])` from `beforeEach`
    // never populated.
    tabsStore.setState(defaultState(contexts));
    // No `clusterName` here on purpose: the tab starts with no `sub`, so a
    // `sub` of "prod-eu" after the command can only have come from the real
    // `openAction`/`openResource` closure actually calling `openTab` with it.
    tabsStore.openTab("/k/Pod/checkout/api-0");
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/follow logs{Enter}");
    expect(tabsStore.activeRoute()).toBe("/logs/Pod/checkout/api-0");
    const tab = tabsStore.currentWorkspace().tabs.find((t) => t.route === "/logs/Pod/checkout/api-0");
    expect(tab?.sub).toBe("prod-eu");
  });

  it("Follow logs from a detail tab pinned to another cluster brings that cluster into focus (#834)", async () => {
    // The dock speaks for the detail tab's own cluster, and the Logs screen
    // reads the rail's: with the rail on stage, prod's pod would otherwise be
    // followed on stage under a prod-labelled tab.
    const user = userEvent.setup();
    const contexts = [ctx("prod", "prod-eu"), ctx("stage", "stage-eu")];
    setContexts(contexts);
    tabsStore.setState(defaultState(contexts));
    tabsStore.setActiveCluster("stage", "stage-eu");
    tabsStore.openTab("/k/prod-eu/Pod/checkout/api-0", { clusterName: "prod-eu" });
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/follow logs{Enter}");
    expect(tabsStore.activeRoute()).toBe("/logs/Pod/checkout/api-0");
    expect(tabsStore.currentWorkspace().activeCluster).toBe("prod");
  });

  it("Open a shell reaches Terminals — generic navigation, per debt 2's resolution", async () => {
    const user = userEvent.setup();
    tabsStore.openTab("/k/Pod/checkout/api-0");
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/open a shell{Enter}");
    expect(tabsStore.activeRoute()).toBe("/terminals");
  });

  it("Port forward reaches Forwards — generic navigation, per debt 2's resolution", async () => {
    const user = userEvent.setup();
    tabsStore.openTab("/k/Pod/checkout/api-0");
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/port forward{Enter}");
    expect(tabsStore.activeRoute()).toBe("/forwards");
  });

  it("an Action command opens the detail route with the resource's identity and the cluster", async () => {
    const user = userEvent.setup();
    const contexts = [ctx("prod", "prod-eu")];
    setContexts(contexts);
    tabsStore.setState(defaultState(contexts));
    // Same "no `sub` yet" setup as the logs test above, and for the same
    // reason: a `sub` of "prod-eu" afterward can only be the real
    // `openAction` closure's own `openTab({ clusterName })`.
    tabsStore.openTab("/k/Deployment/checkout/api");
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/restart{Enter}");
    expect(tabsStore.activeRoute()).toBe("/k/prod-eu/Deployment/checkout/api");
    const tab = tabsStore.currentWorkspace().tabs.find((t) => t.route === "/k/prod-eu/Deployment/checkout/api");
    expect(tab?.sub).toBe("prod-eu");
  });
});

describe("Console — header details", () => {
  it("uses a fallback placeholder before the dock has a scope", () => {
    setup();
    const input = screen.getByRole("textbox", { name: "Console prompt" });
    expect(input.getAttribute("placeholder")).toBe("Ask about this cluster, or type / to search");
  });

  it("uses the scope in the placeholder once Window has scoped the dock", () => {
    render(
      <ConsoleProvider initialScope="prod-eu / checkout-api">
        <Console />
      </ConsoleProvider>,
    );
    const input = screen.getByRole("textbox", { name: "Console prompt" });
    expect(input.getAttribute("placeholder")).toBe("Ask about prod-eu / checkout-api, or type / to search");
  });

  it("shows the exchange count in the header, pluralised", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(
      runState({ turns: [{ id: 1, role: "user", text: "hi", calls: [], at: 0 }] }),
    );
    const { rerender } = setup();
    await user.click(screen.getByRole("textbox", { name: "Console prompt" }));
    expect(screen.getByText("1 exchange")).toBeDefined();

    useRun.mockReturnValue(
      runState({
        turns: [
          { id: 1, role: "user", text: "hi", calls: [], at: 0 },
          { id: 2, role: "agent", text: "hello", calls: [], at: 0 },
          { id: 3, role: "user", text: "again", calls: [], at: 0 },
        ],
      }),
    );
    rerender(
      <ConsoleProvider>
        <Elsewhere />
        <Console />
      </ConsoleProvider>,
    );
    expect(screen.getByText("2 exchanges")).toBeDefined();
  });

  it.each([false, true])("keeps Stop wired to the store while a turn is in flight (paused: %s)", async (paused) => {
    const user = userEvent.setup();
    useRun.mockReturnValue(
      runState({ busy: true, turns: [{ id: 1, role: "user", text: "q", calls: [], at: 1 }] }),
    );
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    if (paused) act(() => tabsStore.setClusterPaused(tabsStore.currentWorkspace().id, HARNESS_CTX.stableId, true));
    await user.click(screen.getByRole("button", { name: "Stop" }));
    expect(stopAgentRun).toHaveBeenCalledTimes(1);
  });

  /**
   * `/agent` is the FULL VIEW of whichever conversation is selected, not a
   * subject of its own. The dock there was keyed on `/agent`, so the two
   * surfaces on that screen sat on different runs: a full transcript above,
   * and "Start here" suggestions in the dock beneath it.
   */
  it("shows the active conversation on /agent, not one keyed by that route", () => {
    useActiveRunKey.mockReturnValue("prod-eu|Pod|ns|mongodb-0");
    tabsStore.setState(defaultState([]));
    tabsStore.openTab("/agent", {});
    setup();
    expect(useRun).toHaveBeenCalledWith("prod-eu|Pod|ns|mongodb-0");
    // Never the route-derived key, which is what made the dock a second,
    // empty conversation on that screen.
    expect(useRun).not.toHaveBeenCalledWith(expect.stringContaining("/agent"));
  });

  /**
   * Reported from use, with a full transcript on screen above the dock: the
   * suggestions came back on `/agent`. Neither existing test covers it — one
   * pins the KEY the dock is handed there, the other pins the empty-run case
   * off `/agent`. This is the pair: on `/agent`, an empty dock run must still
   * show no suggestions, because that screen has its own empty state saying
   * how to begin and the dock sits directly beneath a transcript.
   */
  it("offers no Start here suggestions on /agent even when its own run is empty", async () => {
    const user = userEvent.setup();
    // Nothing selected, so the dock's run is genuinely empty — the state that
    // used to reach the suggestions branch.
    useActiveRunKey.mockReturnValue(null);
    useRun.mockReturnValue(runState());
    tabsStore.setState(defaultState([]));
    tabsStore.openTab("/agent", {});
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(screen.queryByText(/start here/i)).toBeNull();
  });

  /**
   * The structural half. The route string was the only guard, and "Start here"
   * came back under a full transcript anyway — so the mount site that KNOWS it
   * is the full view says so, and that alone is enough.
   */
  it("offers no Start here suggestions when mounted as the full view's own composer", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(runState());
    // Deliberately NOT an /agent tab: this pins the prop, not the route.
    tabsStore.setState(defaultState([]));
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Elsewhere />
        <Console fullView />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(screen.queryByText(/start here/i)).toBeNull();
  });

  it("offers no Full view link when mounted as the full view's own composer", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(runState());
    tabsStore.setState(defaultState([]));
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Elsewhere />
        <Console fullView />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(screen.queryByRole("button", { name: /full view/i })).toBeNull();
  });

  /**
   * The dock in the full view is a COMPOSER. A compact transcript there is the
   * same conversation twice; an empty one is a blank strip between the header
   * and the prompt, which is what came back after the suggestions were
   * suppressed.
   */
  it("draws no second copy of the conversation in the full view", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(
      runState({ turns: [{ id: 1, role: "user", text: "why is it restarting", calls: [], at: 1 }] }),
    );
    tabsStore.setState(defaultState([]));
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Elsewhere />
        <Console fullView />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(screen.getByRole("textbox", { name: /prompt/i })).toBeDefined();
    // The screen above draws it. Pinned on the QUESTION rather than on the
    // absence of a region, so this cannot pass by the dock rendering nothing
    // at all.
    expect(screen.queryByText("why is it restarting")).toBeNull();
  });

  /**
   * The wiring itself. Both halves above pass with the flag never reaching the
   * dock — the dock's own tests cover what it does WITH the flag, and this is
   * the only thing that says `Console` hands it over.
   */
  it("gives the full view a composer with no header and no empty body", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(runState());
    tabsStore.setState(defaultState([]));
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Elsewhere />
        <Console fullView />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(screen.getByRole("textbox", { name: /prompt/i })).toBeDefined();
    // `New question` on the screen already clears the run; a second control
    // saying so in the dock header is the duplication that was reported.
    expect(screen.queryByRole("button", { name: /clear/i })).toBeNull();
    // And no "Nothing yet" over a 132px floor: the screen's own empty state
    // says how to begin.
    expect(screen.queryByText(/nothing yet/i)).toBeNull();
  });

  it("still opens the command palette in the full view", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(runState());
    tabsStore.setState(defaultState([]));
    render(
      <ConsoleProvider onToggleTheme={() => {}}>
        <Elsewhere />
        <Console fullView />
      </ConsoleProvider>,
    );
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    // A composer-only dock that dropped its body outright would make `/` type
    // into a void — the palette has nowhere else to appear.
    await user.type(screen.getByRole("textbox", { name: /prompt/i }), "/");
    expect(await screen.findByRole("log")).toBeDefined();
  });

  /**
   * `Full view` opens `/agent`. Offered while ALREADY on `/agent` it is a
   * control that does nothing a reader can see, on the one screen where the
   * dock is the full view's own composer.
   */
  it("offers no Full view link on /agent", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(runState());
    tabsStore.setState(defaultState([]));
    tabsStore.openTab("/agent", {});
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(screen.queryByRole("button", { name: /full view/i })).toBeNull();
  });

  it("offers no Start here suggestions once the conversation has questions in it", async () => {
    const user = userEvent.setup();
    useRun.mockReturnValue(
      runState({ turns: [{ id: 1, role: "user", text: "asked already", calls: [], at: 1 }] }),
    );
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(screen.queryByText(/start here/i)).toBeNull();
  });

  it("offers none while a question is being answered either", async () => {
    const user = userEvent.setup();
    // No turns yet AND busy: suggesting a second question that would only be
    // refused is worse than showing nothing.
    useRun.mockReturnValue(runState({ busy: true }));
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(screen.queryByText(/start here/i)).toBeNull();
    // And the bar says what is happening.
    expect(screen.getByText(/working/i)).toBeTruthy();
  });

  describe("pasting a screenshot", () => {
    const shot = () => new File([new Uint8Array([1, 2, 3])], "shot.png", { type: "image/png" });

    it("shows what is attached, and sends it with the question", async () => {
      const user = userEvent.setup();
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      const box = screen.getByRole("textbox", { name: "Console prompt" });

      fireEvent.paste(box, { clipboardData: { files: [shot()], types: ["Files"] } });
      // Shown BEFORE it is sent: a screenshot the reader believes is attached
      // and is not would only be discovered by the answer ignoring it.
      expect(await screen.findByAltText("Attachment 1")).toBeTruthy();

      await user.type(box, "what is wrong here");
      fireEvent.keyDown(box, { key: "Enter" });
      await vi.waitFor(() => {
        expect(askAgent).toHaveBeenCalledWith(
          "what is wrong here",
          expect.objectContaining({ images: [expect.stringContaining("data:image/png")] }),
        );
      });
    });

    it("lets the reader take one off again", async () => {
      const user = userEvent.setup();
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      fireEvent.paste(screen.getByRole("textbox", { name: "Console prompt" }), {
        clipboardData: { files: [shot()], types: ["Files"] },
      });
      await screen.findByAltText("Attachment 1");
      await user.click(screen.getByRole("button", { name: /remove attachment 1/i }));
      expect(screen.queryByAltText("Attachment 1")).toBeNull();
    });

    /**
     * Codex P2. `FileReader` is asynchronous and Enter is not: submitting
     * before a read settled sent the question WITHOUT the image, cleared the
     * attachment row, and then the read appended the image — silently carrying
     * it onto the NEXT question.
     */
    it("holds a question until the image it was pasted with has been read", async () => {
      const user = userEvent.setup();
      let release: ((uri: string) => void) | undefined;
      readImageFile.mockImplementationOnce(() => new Promise<string>((res) => (release = res)));
      setup();
      // Opens the dock — and asks "x" on the way, which is what `ask()` does.
      // Cleared, so the assertions below count only this test's own Enter.
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      askAgent.mockClear();
      const box = screen.getByRole("textbox", { name: "Console prompt" });

      fireEvent.paste(box, { clipboardData: { files: [shot()], types: ["Files"] } });
      await vi.waitFor(() => {
        expect(release).toBeDefined();
      });
      // Said on screen, so the reader knows why Enter did nothing.
      expect(await screen.findByText(/reading an image/i)).toBeTruthy();

      await user.type(box, "what is wrong here");
      fireEvent.keyDown(box, { key: "Enter" });
      // Refused, not sent-without-the-image.
      expect(askAgent).not.toHaveBeenCalled();

      release?.("data:image/png;base64,AAA");
      await vi.waitFor(() => {
        expect(screen.queryByText(/reading an image/i)).toBeNull();
      });
      fireEvent.keyDown(box, { key: "Enter" });
      await vi.waitFor(() => {
        expect(askAgent).toHaveBeenCalledWith(
          "what is wrong here",
          expect.objectContaining({ images: ["data:image/png;base64,AAA"] }),
        );
      });
    });

    it("holds nothing over to the next question", async () => {
      const user = userEvent.setup();
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      const box = screen.getByRole("textbox", { name: "Console prompt" });
      fireEvent.paste(box, { clipboardData: { files: [shot()], types: ["Files"] } });
      await screen.findByAltText("Attachment 1");

      await user.type(box, "first");
      fireEvent.keyDown(box, { key: "Enter" });
      await vi.waitFor(() => expect(askAgent).toHaveBeenCalled());
      askAgent.mockClear();

      await user.type(box, "second");
      fireEvent.keyDown(box, { key: "Enter" });
      await vi.waitFor(() => {
        // The screenshot went with the FIRST question; sending it again with
        // the second would attach something the reader did not mean.
        expect(askAgent).toHaveBeenCalledWith("second", expect.objectContaining({ images: undefined }));
      });
    });
  });

  describe("the agent picker", () => {
    it("sits in the composer's footer, on every screen", async () => {
      const user = userEvent.setup();
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      // Beside `+` in the footer, not on one screen's rail: choosing the agent
      // is part of asking, and the composer is everywhere.
      expect(await screen.findByRole("button", { name: /claude code/i })).toBeTruthy();
    });

    it("switches which agent the next question goes to", async () => {
      const user = userEvent.setup();
      listAgents.mockResolvedValue([
        { kind: "claude", label: "Claude Code", available: true, gated: false, path: "/c", version: "1", installUrl: "" },
        { kind: "codex", label: "Codex", available: true, gated: false, path: "/x", version: "1", installUrl: "" },
      ]);
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      await user.click(await screen.findByRole("button", { name: /claude code/i }));
      await user.click(await screen.findByRole("option", { name: /codex/i }));
      // With the run whose picker was used. The dock is keyed by its own route,
      // which need not be the ACTIVE run — so the store cannot work out which
      // conversation the reader was looking at, and is told.
      expect(chooseAgent).toHaveBeenCalledWith("codex", expect.any(String));
    });

    it("offers no picker when nothing can be offered, rather than an empty one", async () => {
      const user = userEvent.setup();
      listAgents.mockResolvedValue([]);
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      expect(screen.queryByRole("button", { name: /claude/i })).toBeNull();
    });

    it("does not offer a gated agent, even where one is installed", async () => {
      const user = userEvent.setup();
      listAgents.mockResolvedValue([
        { kind: "codex", label: "Codex", available: true, gated: true, path: "/x", version: "1", installUrl: "" },
      ]);
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      expect(screen.queryByRole("button", { name: /codex/i })).toBeNull();
    });
  });

  /**
   * #396. The picker read `listAgents` once, at mount, and the dock stays
   * mounted across every tab — so a key configured in Settings › Agent & MCP
   * never reached it. The native agent stayed missing from a dock that was
   * already open, and one whose key was cleared stayed offered.
   */
  describe("when the agent inventory changes after the dock mounted (#396)", () => {
    const CLAUDE = { kind: "claude", label: "Claude Code", available: true, gated: false, path: "/c", version: "1", installUrl: "" };
    const NATIVE_KEYED = { kind: "srelens", label: "srelens", available: true, gated: false, path: null, version: null, installUrl: "" };
    const NATIVE_UNKEYED = { ...NATIVE_KEYED, available: false };

    it("offers the native agent once its key is configured", async () => {
      const user = userEvent.setup();
      listAgents.mockResolvedValue([CLAUDE, NATIVE_UNKEYED]);
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      await user.click(await screen.findByRole("button", { name: /claude code/i }));
      expect(screen.queryByRole("option", { name: /srelens/i })).toBeNull();
      await user.keyboard("{Escape}");

      listAgents.mockResolvedValue([CLAUDE, NATIVE_KEYED]);
      act(() => invalidateAgentInventory());

      await user.click(await screen.findByRole("button", { name: /claude code/i }));
      expect(await screen.findByRole("option", { name: /srelens/i })).toBeTruthy();
    });

    it("stops offering the native agent once its key is cleared", async () => {
      const user = userEvent.setup();
      useRun.mockReturnValue({ ...runState(), agentKind: "srelens" });
      listAgents.mockResolvedValue([NATIVE_KEYED]);
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      expect(await screen.findByRole("button", { name: /srelens/i })).toBeTruthy();

      listAgents.mockResolvedValue([NATIVE_UNKEYED]);
      act(() => invalidateAgentInventory());

      await waitFor(() => expect(screen.queryByRole("button", { name: /srelens/i })).toBeNull());
    });

    it("keeps the list it has while the re-read is in flight, rather than flickering the picker away", async () => {
      const user = userEvent.setup();
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      expect(await screen.findByRole("button", { name: /claude code/i })).toBeTruthy();

      const readsBefore = listAgents.mock.calls.length;
      listAgents.mockReturnValue(new Promise(() => {}));
      act(() => invalidateAgentInventory());

      // The re-read must actually have started — otherwise a dock that ignored
      // the invalidation entirely would keep its picker and pass this test.
      await waitFor(() => expect(listAgents).toHaveBeenCalledTimes(readsBefore + 1));
      expect(screen.getByRole("button", { name: /claude code/i })).toBeTruthy();
    });

    it("points the picker at the agent the next question will go to, once the chosen one is no longer offered", async () => {
      // `askAgent` falls back to the first agent offered when the chosen one
      // is not, so a picker left on "Agent" with nothing selected hid where a
      // question would actually go (PR #792 review).
      const user = userEvent.setup();
      useRun.mockReturnValue({ ...runState(), agentKind: "srelens" });
      listAgents.mockResolvedValue([CLAUDE, NATIVE_KEYED]);
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      expect(await screen.findByRole("button", { name: /^srelens/i })).toBeTruthy();

      listAgents.mockResolvedValue([CLAUDE, NATIVE_UNKEYED]);
      act(() => invalidateAgentInventory());

      expect(await screen.findByRole("button", { name: /claude code/i })).toBeTruthy();
    });

    it("says the agent list could not be read, rather than looking like nothing is installed, and reads it again on Retry", async () => {
      const user = userEvent.setup();
      listAgents.mockRejectedValue(new Error("agent_list failed: PATH unreadable"));
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      expect(await screen.findByText(/agents could not be listed/i)).toBeTruthy();
      expect(screen.getByText(/PATH unreadable/)).toBeTruthy();

      listAgents.mockResolvedValue([CLAUDE]);
      await user.click(screen.getByRole("button", { name: "Retry" }));

      expect(await screen.findByRole("button", { name: /claude code/i })).toBeTruthy();
      expect(screen.queryByText(/agents could not be listed/i)).toBeNull();
    });

    it("describes a timed-out agent list as a local failure, not the cluster's (PR #792 review)", async () => {
      const user = userEvent.setup();
      listAgents.mockRejectedValue(new Error("agent_list timed out"));
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));

      expect(await screen.findByText(/local operation didn't finish in time/i)).toBeTruthy();
      expect(screen.queryByText(/Kubernetes API server/i)).toBeNull();
    });

    it("says a retry is under way, and offers no second Retry while it reads (PR #792 review)", async () => {
      const user = userEvent.setup();
      listAgents.mockRejectedValue(new Error("agent_list failed"));
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      await user.click(await screen.findByRole("button", { name: "Retry" }));

      listAgents.mockReturnValue(new Promise(() => {}));
      // The click above started the read with the rejecting mock; hold the
      // NEXT one open and retry again, as a reader would on a slow machine.
      expect(await screen.findByText(/agents could not be listed/i)).toBeTruthy();
      await user.click(screen.getByRole("button", { name: "Retry" }));

      expect(await screen.findByText(/listing agents again/i)).toBeTruthy();
      expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
    });

    it("drops the list when the re-read fails, rather than offering what it can no longer vouch for", async () => {
      const user = userEvent.setup();
      setup();
      await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
      expect(await screen.findByRole("button", { name: /claude code/i })).toBeTruthy();

      listAgents.mockRejectedValue(new Error("agent_list failed"));
      act(() => invalidateAgentInventory());

      await waitFor(() => expect(screen.queryByRole("button", { name: /claude code/i })).toBeNull());
    });
  });
});

describe("app commands in the palette (#544)", () => {
  const flux = { id: fluxManifest.id, name: fluxManifest.name };
  const plugin = { manifest: fluxManifest, enabled: true, revision: 1, grants: [], settings: {}, source: "local", installedAt: 0, history: [] };
  beforeEach(() => {
    setContexts([HARNESS_CTX]);
    installed.plugins = [plugin];
  });
  afterEach(() => {
    installed.plugins = [];
    takeExtensionAction(helmReleaseSelection);
  });
  // The resource tab asks the host by the cluster's pinned ID, so its review is asked for by that.
  const helmReleaseSelection = { id: flux.id, revision: 1, capability: "helmreleases", context: "srelens-context:/work/prod-eu-id", namespace: "team", name: "web" };

  it("lists an installed app's pages under Apps and opens one on the cluster in focus", async () => {
    const user = userEvent.setup();
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/flux: open");
    expect(await screen.findByText("Apps")).toBeTruthy();
    expect(screen.getByText("Flux: Open Helm releases")).toBeTruthy();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), " helm{Enter}");
    const route = extensionClusterRoute("prod-eu-id", flux.id, "helmreleases");
    expect(tabsStore.currentWorkspace().tabs.some((t) => t.route === route)).toBe(true);
    expect(askAgent).not.toHaveBeenCalled();
  });

  it("offers nothing from an app that is disabled", async () => {
    installed.plugins = [{ ...plugin, enabled: false }];
    const user = userEvent.setup();
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/flux");
    expect(await screen.findByText("Nothing matches. Press ⏎ to ask the agent instead.")).toBeTruthy();
  });

  it("on a Helm release, asks its tab for the host review rather than writing", async () => {
    const route = extensionClusterResourceRoute("prod-eu-id", flux.id, "helmreleases", "team", "web");
    tabsStore.openTab(route);
    const user = userEvent.setup();
    setup();
    await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/reconcile helm{Enter}");
    expect(takeExtensionAction(helmReleaseSelection)).toBe("helmreleases-reconcile");
    expect(askAgent).not.toHaveBeenCalled();
  });

  describe("on two contexts that share a stable ID (#695)", () => {
    // `/kube/a` declaring `b#c` and `/kube/a#b` declaring `c`; this window was opened for `c`.
    const first = { ...ctx("/kube/a#b#c", "b#c"), key: "/kube/a#b%23c", pinnedId: "srelens-context:/kube/a#b%23c" };
    const second = { ...ctx("/kube/a#b#c", "c"), key: "/kube/a%23b#c", pinnedId: "srelens-context:/kube/a%23b#c" };
    beforeEach(() => {
      setContexts([first, second]);
      tabsStore.setState(defaultState([first, second]));
      pinContextKey(second.key);
    });
    afterEach(() => pinContextKey(null));

    it("opens a page on the context this window is for, not the first of the two", async () => {
      const user = userEvent.setup();
      setup();
      await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/flux: open helm{Enter}");
      const tab = tabsStore.currentWorkspace().tabs.find((t) => t.route === "/extension-contexts/%2Fkube%2Fa%2523b%23c/org.srelens.flux/helmreleases/");
      expect(tab?.sub).toBe("c");
    });

    it("asks a resource tab's review by the pinned ID of the context its route names", async () => {
      tabsStore.openTab(extensionClusterResourceRoute(first.key, flux.id, "helmreleases", "team", "web"));
      const user = userEvent.setup();
      setup();
      await user.type(screen.getByRole("textbox", { name: "Console prompt" }), "/reconcile helm{Enter}");
      expect(takeExtensionAction({ ...helmReleaseSelection, context: "srelens-context:/kube/a%23b#c" })).toBeNull();
      expect(takeExtensionAction({ ...helmReleaseSelection, context: "srelens-context:/kube/a#b%23c" })).toBe("helmreleases-reconcile");
    });
  });
});

/**
 * #968: where the AI Assistant is off, the dock stays as the app's command
 * palette and nothing else — no question leaves it, and nothing on it says AI.
 */
describe("Console — where the AI Assistant is off", () => {
  const prompt = () => screen.getByRole("textbox", { name: "Console prompt" }) as HTMLTextAreaElement;

  it("runs a / command while the AI Assistant is off for the cluster", async () => {
    const user = userEvent.setup();
    const onToggleTheme = vi.fn();
    setClusterAssistant(HARNESS_CTX.stableId, false);
    setup({ onToggleTheme });
    await user.type(prompt(), "/theme{Enter}");
    expect(onToggleTheme).toHaveBeenCalledTimes(1);
    expect(askAgent).not.toHaveBeenCalled();
  });

  it("says only that nothing matched, with no offer to ask the agent", async () => {
    const user = userEvent.setup();
    setClusterAssistant(HARNESS_CTX.stableId, false);
    setup();
    await user.type(prompt(), "/zzzz");
    expect(await screen.findByText("Nothing matches.")).toBeTruthy();
    expect(screen.queryByText(/ask the agent/)).toBeNull();
  });

  it("sends nothing and keeps the draft and the image when the cluster is switched off mid-question", async () => {
    const user = userEvent.setup();
    const shot = () => new File([new Uint8Array([1, 2, 3])], "shot.png", { type: "image/png" });
    setup();
    // Open the dock (its attachments row is drawn only then); that question is not this test's.
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    askAgent.mockClear();
    fireEvent.paste(prompt(), { clipboardData: { files: [shot()], types: ["Files"] } });
    await screen.findByAltText("Attachment 1");
    await user.type(prompt(), "why is it slow");

    act(() => { setClusterAssistant(HARNESS_CTX.stableId, false); });
    fireEvent.keyDown(prompt(), { key: "Enter" });
    await act(async () => {
      for (let i = 0; i < 10; i++) await Promise.resolve();
    });
    expect(askAgent).not.toHaveBeenCalled();
    expect(prompt().value).toBe("why is it slow");

    // Switched back on, the question is exactly as it was left, image and all.
    act(() => { setClusterAssistant(HARNESS_CTX.stableId, true); });
    expect(prompt().value).toBe("why is it slow");
    expect(screen.getByAltText("Attachment 1")).toBeTruthy();
  });

  it("ignores a question from a screen, and says why with a way to Settings", async () => {
    const user = userEvent.setup();
    setClusterAssistant(HARNESS_CTX.stableId, false);
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(askAgent).not.toHaveBeenCalled();
    expect(screen.getByText("AI Assistant is off for prod-eu")).toBeTruthy();

    await user.click(screen.getByRole("button", { name: "Open Settings" }));
    expect(tabsStore.activeRoute()).toBe("/settings");
  });

  it("shows no Ask wording and no agent picker while the assistant is off", async () => {
    setClusterAssistant(HARNESS_CTX.stableId, false);
    setup();
    await act(async () => {});
    expect(prompt().getAttribute("placeholder")).toBe("Type / to search or run a command");
    expect(screen.queryByText(/Ask about/)).toBeNull();
    expect(screen.queryByRole("button", { name: /Choose agent/ })).toBeNull();
    expect(screen.queryByText(/^Agent$/)).toBeNull();
  });

  it("says the assistant is off, not off for a cluster, when it is off everywhere", async () => {
    const user = userEvent.setup();
    setAssistantEnabled(false);
    setup();
    await user.click(screen.getByRole("button", { name: "Ask from elsewhere" }));
    expect(screen.getByText("AI Assistant is off")).toBeTruthy();
    expect(askAgent).not.toHaveBeenCalled();
  });
});

describe("search by name in the palette (#305)", () => {
  const prompt = () => screen.getByRole("textbox", { name: "Console prompt" }) as HTMLTextAreaElement;
  const pods = (...names: string[]) => async (_c: string, kind: string) =>
    ({ items: kind === "Pod" ? names.map((name) => ({ name, namespace: "shop", age: "1d" })) : [] });

  it("opens a list by its name", async () => {
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/deployments{Enter}");
    expect(tabsStore.activeRoute()).toBe("/k/deployments");
  });

  it("finds an object by name and opens it on the cluster in focus", async () => {
    listResource.mockImplementation(pods("nginx-1"));
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/nginx");
    await user.click(await screen.findByRole("button", { name: /nginx-1/ }));
    expect(tabsStore.activeRoute()).toBe("/k/prod-eu/Pod/shop/nginx-1");
    expect(prompt().value).toBe("");
  });

  it("does not read the cluster for a bare slash or an ordinary question", async () => {
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/");
    await user.clear(prompt());
    await user.type(prompt(), "why");
    expect(listResource).not.toHaveBeenCalled();
  });

  it("reads the cluster once per search, not once per keystroke", async () => {
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/nginx");
    expect(listResource.mock.calls.filter(([, kind]) => kind === "Pod")).toHaveLength(1);
  });

  it("holds Enter while still searching, rather than asking the agent for a pod's name", async () => {
    listResource.mockReturnValue(new Promise(() => {}));
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/nginx{Enter}");
    expect(screen.getByText("Searching prod-eu…")).toBeTruthy();
    expect(askAgent).not.toHaveBeenCalled();
    expect(prompt().value).toBe("/nginx");
  });

  it("names the kinds it could not search and why, and tries again without losing the query", async () => {
    listResource.mockImplementation(async (_c: string, kind: string) =>
      (kind === "Secret" || kind === "Node" ? { error: "connection refused" } : { items: [] }));
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/web");
    const why = describeError("connection refused").detail;
    expect(await screen.findByText(`Not searched on prod-eu: Secrets, Nodes. ${why}`)).toBeTruthy();

    listResource.mockImplementation(async (_c: string, kind: string) =>
      ({ items: kind === "Node" ? [{ name: "web-node", namespace: "", age: "1d" }] : [] }));
    await user.click(screen.getByRole("button", { name: "Search again" }));
    expect(await screen.findByText("web-node")).toBeTruthy();
    expect(screen.queryByText(/Not searched/)).toBeNull();
    expect(prompt().value).toBe("/web");
  });

  it("opens Settings by name with no cluster in focus", async () => {
    setContexts([]);
    tabsStore.setState(defaultState([]));
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/settings{Enter}");
    expect(tabsStore.activeRoute()).toBe("/settings");
    expect(listResource).not.toHaveBeenCalled();
  });

  it("runs the command it lists when the slash has a space before it", async () => {
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "  /deployments");
    expect(screen.getByRole("button", { name: /^Deployments/ }).getAttribute("aria-current")).toBe("true");
    await user.keyboard("{Enter}");
    expect(tabsStore.activeRoute()).toBe("/k/deployments");
  });

  it("moves the arrows through the rows in the order they are drawn", async () => {
    installed.plugins = [{ manifest: fluxManifest, enabled: true, revision: 1, grants: [], settings: {}, source: "local", installedAt: 0, history: [] }];
    try {
      // An app's page and its action, which the command list builds the other way round.
      tabsStore.openTab(extensionClusterResourceRoute("prod-eu-id", fluxManifest.id, "helmreleases", "team", "web"));
      const user = userEvent.setup();
      setup();
      await user.type(prompt(), "/helm");
      const rows = () => screen.getAllByRole("button").filter((b) => b.className.includes("justify-between"));
      expect(screen.getByText("Apps")).toBeTruthy();
      expect(screen.getByText("Action")).toBeTruthy();
      const walked: number[] = [];
      for (let i = 0; i < rows().length; i++) {
        walked.push(rows().findIndex((b) => b.getAttribute("aria-current") === "true"));
        await user.keyboard("{ArrowDown}");
      }
      expect(walked).toEqual(rows().map((_, i) => i));
    } finally {
      installed.plugins = [];
    }
  });

  it("never offers one cluster's objects under another", async () => {
    const staging = ctx("staging-id", "staging");
    setContexts([HARNESS_CTX, staging]);
    tabsStore.setState(defaultState([HARNESS_CTX, staging]));
    listResource.mockImplementation(async (cluster: string, kind: string) =>
      cluster === "prod-eu" ? pods("nginx-prod")(cluster, kind) : new Promise(() => {}));
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/nginx");
    expect(await screen.findByText("nginx-prod")).toBeTruthy();
    act(() => tabsStore.setActiveCluster(staging.stableId, "staging"));
    expect(screen.queryByText("nginx-prod")).toBeNull();
    expect(screen.getByText("Searching staging…")).toBeTruthy();
  });

  it("does not read a paused cluster", async () => {
    act(() => tabsStore.setClusterPaused(tabsStore.currentWorkspace().id, HARNESS_CTX.stableId, true));
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/nginx");
    expect(listResource).not.toHaveBeenCalled();
    expect(screen.getByText("prod-eu is paused, so its objects are not searched.")).toBeTruthy();
  });

  it("marks the row Enter runs, and moves it with the arrows", async () => {
    listResource.mockImplementation(pods("nginx-1", "nginx-2"));
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/nginx");
    const row = (name: string) => screen.getByRole("button", { name: new RegExp(name) }).getAttribute("aria-current");
    await screen.findByText("nginx-1");
    expect([row("nginx-1"), row("nginx-2")]).toEqual(["true", null]);
    await user.keyboard("{ArrowDown}");
    expect([row("nginx-1"), row("nginx-2")]).toEqual([null, "true"]);
    // Stops at the end, rather than wrapping past what the reader can see.
    await user.keyboard("{ArrowDown}{Enter}");
    expect(tabsStore.activeRoute()).toBe("/k/prod-eu/Pod/shop/nginx-2");
  });

  it("scrolls the chosen row into view where the browser answers with a promise", async () => {
    // Current Chromium's does. Returned from the effect, it was called as the
    // effect's cleanup and took the window down.
    const scroll = vi.fn(() => Promise.resolve());
    Object.assign(Element.prototype, { scrollIntoView: scroll });
    try {
      listResource.mockImplementation(pods("nginx-1", "nginx-2"));
      const user = userEvent.setup();
      setup();
      await user.type(prompt(), "/nginx");
      await screen.findByText("nginx-1");
      await user.keyboard("{ArrowDown}");
      expect(scroll).toHaveBeenLastCalledWith({ block: "nearest" });
      expect(screen.getByRole("button", { name: /nginx-2/ }).getAttribute("aria-current")).toBe("true");
    } finally {
      delete (Element.prototype as { scrollIntoView?: unknown }).scrollIntoView;
    }
  });

  it("starts from the first row again when the search changes", async () => {
    listResource.mockImplementation(pods("nginx-1", "nginx-2"));
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/nginx");
    await screen.findByText("nginx-1");
    await user.keyboard("{ArrowDown}");
    await user.type(prompt(), "-");
    await user.keyboard("{Enter}");
    expect(tabsStore.activeRoute()).toBe("/k/prod-eu/Pod/shop/nginx-1");
  });

  it("says how many matches it is not showing", async () => {
    listResource.mockImplementation(pods(...Array.from({ length: 53 }, (_, i) => `web-${i}`)));
    const user = userEvent.setup();
    setup();
    await user.type(prompt(), "/web");
    expect(await screen.findByText("3 more match. Type more of the name to narrow it.")).toBeTruthy();
  });
});
