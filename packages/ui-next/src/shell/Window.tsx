import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  checkForUpdateAndNotify,
  cleanErrorMessage,
  closeCurrentWindow,
  describeError,
  isApplePlatform,
  isTauri,
  listContexts,
  loadKubeconfigFiles,
  listenForHostNotices,
  loadMcpSettings,
  loadUpdateChannel,
  notify,
  on,
  rehydrateForwards,
  setNotifier,
  startMcpHttp,
  vaultLock,
  type ClusterContext,
  type ContextProfiles,
  type HostNotice,
  flushSettingsWrites,
  onWindowCloseRequested,
} from "@srelens/core";
import {
  Button,
  Checkbox,
  Drawer,
  LoadingState,
  SurfaceToast,
  TabStrip,
  TextInput,
  type ContextMenuItem,
  type StripTab,
} from "@srelens/ui-kit";
import { contextLabelFor } from "../lib/agentSuggestions";
import {
  getContexts,
  getKubeconfigFiles,
  pinContextKey,
  resolveContext,
  setContexts,
  setKubeconfigFiles,
  useContexts,
  useContextsError,
  useContextsStatus,
} from "../lib/clusters";
import { loadColumnPrefs } from "../lib/columnPrefs";
import { loadRecentLogSubjects } from "../lib/logRecents";
import { getMark, loadMarks, useMark } from "../lib/marks";
import { useContextLabel } from "../lib/contextLabel";
import { mcpAutoStartSettled, mcpAutoStartStarting } from "../lib/mcpAutoStart";
import { openCluster } from "../lib/openCluster";
import { openSettings } from "../lib/settingsRequest";
import { loadPeekWidth } from "../lib/peekWidth";
import { loadSectionFolds } from "../lib/sectionFolds";
import { loadExpanded } from "../lib/workspace";
import { TabScope } from "../lib/tabScope";
import { getInfo, probeCluster } from "../lib/probe";
import { followMainProtection } from "../lib/protection";
import { followAssistantSetting, useAssistant } from "../lib/assistant";
import { defaultState, makeTab, reconcile, type TabsState } from "../lib/tabs";
import { parseEditRoute, parseNewRoute } from "../lib/detailRoute";
import { isClusterScopedRoute, keepsManagementWhenPaused, tabDetail } from "../lib/routes";
import { flushSave, installFlushOnUnload, loadTabsState, scheduleSave } from "../lib/tabsPersist";
import {
  activateTab,
  goBack,
  goForward,
  closeAll,
  closeOthers,
  closeTab,
  closeToRight,
  createWorkspace,
  currentWorkspace,
  cycleTab,
  duplicateTab,
  getState,
  newTab,
  openTab,
  moveTab,
  reopenClosed,
  selectIndex,
  setState,
  subscribe,
  switchWorkspace,
  togglePin,
  useActiveCluster,
  useTabs,
} from "../lib/tabsStore";

/** `null` or a document with no workspaces is the same for seeding: unusable. */
function usableTabsState(saved: TabsState | null | undefined): TabsState | null {
  return saved && saved.workspaces.length > 0 ? saved : null;
}

/** Strip cloned main-window tabs down to a fresh home tab per workspace. */
function resetWorkspacesToHome(state: TabsState): void {
  for (const w of state.workspaces) {
    const home = makeTab("/");
    w.tabs = [home];
    w.activeId = home.id;
    w.closed = [];
    // The main window's other clusters' tabs are not this window's either.
    delete w.shelved;
  }
}
import { useConsole } from "../console";
import { canOpenClusterTerminal, openClusterTerminal } from "../lib/clusterTerminal";
import { applySkillDefaults } from "../lib/skillDefaults";
import { countLaunch, useStarCountRefresh } from "../lib/starOnGitHub";
import { hint, matchWindowKey, type WindowAction } from "../lib/shortcuts";
import { AgentConsent } from "./AgentConsent";
import { Body } from "./Body";
import { Chrome, zoom } from "./Chrome";
import { ClusterTerminalConfirm } from "./ClusterTerminalConfirm";
import { Console } from "./Console";
import { useIdleLock } from "./useIdleLock";
import { isWorkspaceSealed, LockGate, lockWorkspace, useWorkspaceSealed } from "./LockGate";
import { Nav } from "./Nav";
import { clusterContextForRoute, ProtectedStrip, protectedStripCluster } from "./ProtectedStrip";
import { Rail } from "./Rail";
import { Status } from "./Status";
import { TabSurface } from "./TabSurface";
import { PageWithTerminal } from "./TerminalPanel";
import { consoleSpareAbove, setConsoleMaximized, useConsoleMaximized } from "../lib/consoleLayout";
import { useDeepLinks } from "./useDeepLinks";

/** One toast in the window's queue: a host notice, or a `notify` call. */
type Notice = Omit<HostNotice, "level"> & {
  /** `ok` is `notify.success`; a host notice is only ever `info` or `error`. */
  level: HostNotice["level"] | "ok";
  /** A sign-in prompt's or an update's one button. */
  action?: { label: string; run: () => void };
  /** Goes on its own after {@link TRANSIENT_NOTICE_MS}. */
  transient?: boolean;
};

/** How long a confirmation stays up: sonner's default, which classic used. */
const TRANSIENT_NOTICE_MS = 4_000;

/** How often the automatic update check runs after the one at launch: classic's. */
const UPDATE_CHECK_EVERY_MS = 6 * 60 * 60 * 1000;

export interface WindowProps {
  /** Display names of the screens that exist in the new design. */
  ported: string[];
  onOpenInClassic: (route: string, context?: string) => void;
  onOpenGallery?: () => void;
  onToggleTheme?: () => void;
  controls?: "macos" | "none";
  /**
   * A URL for srelens's brand mark, forwarded to the lock surface. The host's,
   * for the reason `ported` is — see `NextApp`.
   */
  brandMarkSrc?: string;
  /**
   * False while the gallery is up: the chrome comes down and the accelerators
   * stop listening, but the tab bodies stay mounted so the session survives.
   */
  active?: boolean;
  /**
   * The window's Tauri label, used to isolate its saved workspaces.
   */
  windowLabel?: string;
}

/**
 * The new design's window: the chrome composed around the tab strip over the
 * tab bodies.
 *
 * Boot reads the saved tabs and the cluster list together, then either
 * reconciles the one against the other or builds a Default workspace from the
 * clusters. Nothing renders until that resolves: a flash of last session's
 * tabs being replaced by this session's would read as the app losing work.
 *
 * The accelerator table is bound here, once, rather than in every component
 * that wants one — a chord bound twice is a chord that fires twice. It listens
 * only while `active`, which is what keeps ⌘T out of the gallery's own inputs.
 */
export function Window({
  ported,
  onOpenInClassic,
  onOpenGallery,
  onToggleTheme = () => {},
  controls = "none",
  brandMarkSrc,
  active = true,
  windowLabel = "main",
}: WindowProps) {
  const [booted, setBooted] = useState(false);
  /**
   * The vault is usable, as `LockGate` reports it — classic's `vaultReady`, by
   * the same name and for the same one consumer. Flipped once per window; see
   * `LockGateProps.onReady`.
   */
  const [vaultReady, setVaultReady] = useState(false);
  // Kept from boot because half the chrome wants it: the rail resolves ids to
  // names, the sidebar looks up CRDs by name, and the new-tab action turns the
  // active cluster's id into the name a tab carries. Held in the shared store
  // rather than local state, so a screen that receives only `{ route }` can
  // resolve a workspace's cluster ids the same way `Window` does.
  const contexts = useContexts();
  // Kept rather than dropped once read: a failed list still preserves the
  // saved cluster ids (see below), and the rail has to say why it cannot draw
  // them rather than leaving the user to guess.
  //
  // In the store rather than in local state, and for the same reason the list
  // itself moved there: the rail is not the only surface that has to explain
  // this. Every screen's no-cluster guard was blaming the reader for it —
  // "pick a cluster in the rail", for clusters the rail could not draw either
  // — and a screen receives only `{ route }`, so a copy held here can never
  // reach one. See `NoClusterScreen`.
  const contextsError = useContextsError();
  const contextsStatus = useContextsStatus();
  // Deep-link `?context=` for a context window that booted before the listing
  // answered. Cleared once a later successful `setContexts` can open it — or
  // once a successful listing proves the context is genuinely absent.
  const pendingCtxQuery = useRef<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState("");
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const apple = useMemo(() => isApplePlatform(), []);
  // Desktop only: `zoom` asks the webview to scale itself, which only exists
  // under Tauri. In a browser the native zoom already does this (see core's
  // uiScale doc), so a zoom chord here has to fall through to it untouched.
  const desktop = useMemo(() => isTauri(), []);
  
  const { setOpen, setScope } = useConsole();
  const { tabs, activeId, workspace } = useTabs();
  // Subscribe once for the whole strip; individual tabs read their context's
  // mark below, and any mark edit must rebuild both the labels and collisions.
  useMark("", "");
  const activeIdCluster = useActiveCluster();
  const activeCtx = resolveContext(contexts, activeIdCluster) ?? null;
  const stripMarks = new Map<string, ReturnType<typeof getMark>>();
  const contextNameCounts = new Map<string, number>();
  const markNameCounts = new Map<string, number>();
  for (const context of contexts) {
    const mark = getMark(context.stableId, context.name);
    stripMarks.set(context.key, mark);
    contextNameCounts.set(context.name, (contextNameCounts.get(context.name) ?? 0) + 1);
    markNameCounts.set(mark.name, (markNameCounts.get(mark.name) ?? 0) + 1);
  }
  // The console dock's own scope label — `Window`'s job because it is the one
  // place that already knows both the active tab's route and the active
  // cluster's name; `Console` itself only reads `scope` back off the provider.
  const activeTabRoute = tabs.find((t) => t.id === activeId)?.route ?? "/";
  // Where there is no agent to ask, `/agent` is only a notice, so the dock
  // stays here and `/` still works.
  const assistantEverywhere = useAssistant().enabled;
  const agentHoldsDock = activeTabRoute === "/agent" && desktop && assistantEverywhere;
  const activeTab = tabs.find((t) => t.id === activeId);
  const consoleMaximized = useConsoleMaximized();
  // The content area's height, so the console under it is held to what it
  // can actually spare (#948). Measured, because what it holds — tab strip,
  // page header, a terminal panel — is not something the window knows.
  const bandRef = useRef<HTMLDivElement>(null);
  const [bandHeight, setBandHeight] = useState(0);
  useLayoutEffect(() => {
    const band = bandRef.current;
    if (!band || typeof ResizeObserver === "undefined") return undefined;
    const measure = () => setBandHeight(band.clientHeight);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(band);
    return () => observer.disconnect();
  }, [booted, active]);
  // A tab picked while the console fills the content area is a page the
  // reader wants to see: the console steps back to its size (#944).
  useEffect(() => {
    setConsoleMaximized(false);
  }, [activeId]);
  const routeCluster = parseEditRoute(activeTabRoute)?.cluster ?? parseNewRoute(activeTabRoute)?.cluster ?? activeTab?.sub;
  const probeContext = isClusterScopedRoute(activeTabRoute)
    ? (routeCluster ? contexts.find(c => c.name === routeCluster) : activeCtx)
    : undefined;
  const probePaused = !!probeContext && !!workspace.pausedClusters?.includes(probeContext.stableId);
  useEffect(() => {
    if (!booted || !active || !probeContext || probePaused || getInfo(probeContext.stableId)) return;
    void probeCluster(probeContext, undefined, undefined, { workspaceId: workspace.id });
  }, [booted, active, probeContext, probePaused, workspace.id]);
  const scopeName = routeCluster ?? activeCtx?.name ?? "";
  const scopeLabel = useContextLabel(scopeName, contexts.find(c => c.name === scopeName)?.stableId);
  useEffect(() => {
    setScope(contextLabelFor(activeTabRoute, scopeLabel));
  }, [activeTabRoute, scopeLabel, setScope]);

  // The star button's two start-up acts (#850), done here rather than by the
  // button: once per window, after boot — settings are readable by then — and
  // never from a test or a gallery that merely draws the bar. The count is
  // then kept current for as long as the window is open (#866); its failure
  // is silent by design.
  useEffect(() => {
    if (!booted) return;
    countLaunch();
    // The skills the reader keeps on (#851), once settings are readable.
    applySkillDefaults();
  }, [booted]);
  useStarCountRefresh(booted);

  // What the desktop host reports after the page that would have heard it is
  // gone: a helm operation outlives the window that started it, and how it
  // ended reaches every window (#735). The web host sends none. A refused
  // `srelens://` link joins the same queue (#370), and so do links held behind
  // a failed context listing (#855): one surface, oldest first.
  const [notices, setNotices] = useState<Notice[]>([]);
  useEffect(
    () =>
      isTauri()
        ? listenForHostNotices((notice) => setNotices((shown) => [...shown, notice]))
        : undefined,
    [],
  );
  // Every `notify` call joins it too (#374): its only other renderer is
  // classic's sonner Toaster, which this design never mounts. Installed in
  // place of that sink, not beside it, so a toast is drawn once; and handed
  // back on unmount. Declared before boot so boot's own reports are caught.
  useEffect(() => {
    const push = (notice: Notice) => setNotices((shown) => [...shown, notice]);
    return setNotifier({
      success: (title, detail) => push({ level: "ok", title, detail, transient: true }),
      info: (title, detail) => push({ level: "info", title, detail, transient: true }),
      // An error stays until dismissed, and a notice with no words draws
      // nothing, so no dismiss button either: one empty error would hold every
      // later notice back. Core's own title for an unclassified failure.
      error: (title, detail) =>
        push({ level: "error", title: !title && !detail ? "Something went wrong" : title, detail }),
      updateAvailable: (version, onView) =>
        push({
          level: "info",
          title: "Update available",
          detail: `srelens ${version} is ready to install.`,
          action: { label: "View update", run: onView },
        }),
      clusterSignIn: (title, detail, onSignIn) =>
        push({ level: "info", title, detail, action: { label: "Sign in", run: onSignIn } }),
    });
  }, []);
  // #374 item 6: classic checks for an update at launch and every six hours
  // (`App.tsx`), on the channel the reader chose, and offers it in a toast that
  // opens Settings on Updates. Core's helper swallows a failed check, because a
  // background poll must not nag, and a version already offered is not offered
  // again.
  const offeredVersion = useRef<string | null>(null);
  useEffect(() => {
    if (!isTauri()) return;
    // A check still out when the window goes would answer into whatever sink
    // `setNotifier` handed back, so its answer is dropped.
    let live = true;
    const check = () =>
      void checkForUpdateAndNotify(
        loadUpdateChannel(),
        (update) => {
          if (!live) return;
          offeredVersion.current = update.version;
          notify.updateAvailable(update.version, () => openSettings("updates"));
        },
        { alreadyNotified: (version) => offeredVersion.current === version },
      );
    check();
    const timer = setInterval(check, UPDATE_CHECK_EVERY_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, []);
  const notice = notices[0];
  const dismissNotice = () => setNotices((shown) => shown.slice(1));
  // The queue is drawn outside `LockGate`, so a notice stays in view over the
  // cover, but its action ("View update", "Sign in") opens a tab: held while
  // the cover is up, like every other act on the workspace (see `run`).
  // Subscribed, not read at render, so it comes back on unlock.
  const sealed = useWorkspaceSealed();
  // A confirmation goes on its own, the way classic's did; a failure or a
  // prompt waits for the reader.
  useEffect(() => {
    if (!notice?.transient) return;
    const timer = setTimeout(
      () => setNotices((shown) => (shown[0] === notice ? shown.slice(1) : shown)),
      TRANSIENT_NOTICE_MS,
    );
    return () => clearTimeout(timer);
  }, [notice]);
  useDeepLinks({
    windowLabel,
    ready: booted,
    onNotice: (notice) => setNotices((shown) => [...shown, { level: "error", ...notice }]),
  });

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      // Whatever happens in here, boot has to finish: an exception escaping
      // this IIFE left `booted` false forever, so the window was a spinner —
      // no tabs, no Placeholder, and no way back to classic. A user whose
      // storage refuses reads gets a fresh workspace, not a dead window.
      // The contexts are read first so that `found` is already filled if the
      // saved state is what fails: the fallback is then a Default workspace
      // over the user's real clusters rather than an empty rail.
      // Loaded before anything else in boot: it try/catches internally and
      // cannot throw, so there is no reason to make the tabs/contexts work
      // wait on it. Without this call the module never reads what is on disk
      // — every mark starts at the default, and the first `setMark` then
      // spreads over that empty record and persists it, erasing every other
      // cluster's stored appearance.
      loadMarks();
      // Same reason as `loadMarks` above: without this, the first column
      // toggle spreads over an empty record and erases every other kind's.
      loadColumnPrefs();
      // And the detail peek's width, for the same reason both of those are
      // here: unread, the pane opens at its default however wide the reader
      // last dragged it.
      loadPeekWidth();
      // And which blocks of a resource detail the reader has opened. Unread,
      // every detail opens fully collapsed however many blocks they last
      // unfolded — and the first unfold then spreads over an empty record and
      // erases every other kind's, exactly as `loadMarks` above describes.
      loadSectionFolds();
      // Restore each cluster's sidebar groups before rendering navigation, so
      // the first toggle preserves other clusters. (Namespace selections live
      // on the tabs and come back with them.)
      loadExpanded();
      // And the subjects a bare `/logs` offers as a way in. Unread, that
      // screen has nothing to offer on the first visit of every launch — and
      // the first subject followed then spreads over an empty list and erases
      // every earlier one, exactly as `loadMarks` above describes.
      loadRecentLogSubjects();
      // And what the backend is still forwarding. The forwards store is
      // module-level JavaScript: a browser reload empties it while the server
      // keeps the tunnels up, so without this the status bar reads
      // `0 port-forwards` on every route but `/forwards` — which is the one
      // route that rehydrates itself, and the one a reader is least likely to
      // reload onto. It never rejects, so it needs no guard of its own.
      void rehydrateForwards();
      // Classic threads these through every call for a reason: a context that
      // came from an additional kubeconfig file cannot have a client built for
      // it until the backend has been told the file's path, and the list races
      // the first use otherwise.
      const files = isTauri() ? loadKubeconfigFiles() : [];
      setKubeconfigFiles(files);
      let found: ClusterContext[] = [];
      // Held next to `found` and installed with it: the list and the reason it
      // is short are one fact, and the store takes them together so no render
      // can catch one without the other.
      let failure = "";
      // Which half of this `try` a throw came out of. The two are not
      // interchangeable: `listContexts` rejecting means there are no contexts
      // and this is why, while anything thrown after it means the workspaces
      // could not be restored and the contexts are fine.
      let listed = false;
      try {
        const outcome = await listContexts(files);
        if (cancelled) return;
        found = outcome.contexts ?? [];
        failure = outcome.error ?? "";
        listed = true;
        const ctxQuery = typeof window !== "undefined" ? new URLSearchParams(window.location.search).get("context") : null;
        // The key outlives its resolution into a stable id below: workspaces
        // hold the id, two contexts can share one, and every later lookup by
        // id in this window must land on the context the query named rather
        // than the first of the pair (see `pinContextKey`).
        if (ctxQuery && windowLabel !== "main") pinContextKey(ctxQuery);
        // Empty workspaces from a parse that kept the document shell are the
        // same as no save: seeding against them cannot pick a target workspace.
        let saved = usableTabsState(loadTabsState(undefined, undefined, windowLabel));

        if (!saved && ctxQuery && windowLabel !== "main") {
          // Both designs put a context KEY in `?context=` — not a display
          // name, and not a `stableId`: a path `a` with context `b#c` and a
          // path `a#b` with context `c` share a stable ID, so resolving by one
          // could pick the wrong cluster for this window (#623). Workspaces
          // still key clusters on stable ids, so resolve the query to a
          // context first — looking up `clusters.includes(ctxQuery)` with
          // anything but a stable id misses the right workspace and then seeds
          // the wrong one.
          const targetContext = found.find(
            (context) => context.key === ctxQuery,
          );
          if (targetContext) {
            let mainSaved = usableTabsState(loadTabsState(undefined, undefined, "main"));
            if (!mainSaved) {
              mainSaved = defaultState(found);
            }
            saved = JSON.parse(JSON.stringify(mainSaved));
            if (saved) {
              const seeded = saved;
              resetWorkspacesToHome(seeded);
              const contextId = targetContext.stableId;
              let targetWorkspace = seeded.workspaces.find((w) => w.clusters.includes(contextId));
              if (!targetWorkspace && seeded.currentId) {
                targetWorkspace = seeded.workspaces.find((w) => w.id === seeded.currentId);
                if (targetWorkspace && !targetWorkspace.clusters.includes(contextId)) {
                  targetWorkspace.clusters.push(contextId);
                }
              }
              const contextName = targetContext.name;
              if (targetWorkspace) {
                targetWorkspace.activeCluster = contextId;
                const ot = makeTab("/overview", { clusterName: contextName });
                targetWorkspace.tabs.push(ot);
                targetWorkspace.activeId = ot.id;
                seeded.currentId = targetWorkspace.id;
              }
            }
          } else if (failure !== "") {
            // Listing failed — keep the query for a later Connections reload
            // rather than activating whatever Default would pick first. Reset
            // tabs and clear inherited focus: deferred `openCluster` only adds
            // overview, and leaving main's activeCluster intact would focus a
            // different readable cluster from a partial listing.
            pendingCtxQuery.current = ctxQuery;
            const mainSaved = usableTabsState(loadTabsState(undefined, undefined, "main"));
            saved = mainSaved
              ? (JSON.parse(JSON.stringify(mainSaved)) as typeof mainSaved)
              : defaultState(found);
            if (saved) {
              resetWorkspacesToHome(saved);
              for (const w of saved.workspaces) {
                delete w.activeCluster;
                w.clusters = [];
                w.pausedClusters = [];
              }
            }
          } else {
            // Listing answered: the requested context is not there. An empty
            // workspace says that; cloning Default would silently open another
            // cluster under this deep link.
            saved = defaultState([]);
          }
        } else if (
          ctxQuery &&
          windowLabel !== "main" &&
          !found.some((context) => context.key === ctxQuery)
        ) {
          if (failure !== "") {
            // Own saved state already existed; still retain the query across a
            // failed listing so a retry can focus the requested cluster.
            pendingCtxQuery.current = ctxQuery;
          } else {
            // Listing answered and the target is gone. Reconciling the saved
            // state would promote another remaining cluster to activeCluster.
            saved = defaultState([]);
          }
        }

        if (saved && failure !== "") {
          // The list failed, not the clusters: reconciling against nothing would
          // strip every workspace's cluster ids and the next change would persist
          // that. Trust the disk until the backend answers — unless there is
          // nothing to trust: `parseStoredState` can legitimately return zero
          // workspaces (every stored one failed to parse), and installing that
          // raw skips `reconcile`, the only thing that restores a default
          // workspace. `currentWorkspace()` on an empty list is `undefined`,
          // and `useTabs` dereferencing it is a render-time crash — the one
          // thing "boot must always reach `setBooted(true)`" exists to prevent.
          setState(saved.workspaces.length > 0 ? saved : defaultState(found));
        } else {
          setState(saved ? reconcile(saved, found) : defaultState(found));
        }
      } catch (error) {
        if (cancelled) return;
        if (!listed) failure = cleanErrorMessage(error);
        console.error(listed ? "could not restore the workspaces" : "could not list the contexts", error);
        const ctxQuery =
          typeof window !== "undefined" ? new URLSearchParams(window.location.search).get("context") : null;
        if (!listed && ctxQuery && windowLabel !== "main") {
          pendingCtxQuery.current = ctxQuery;
        }
        setState(defaultState(found));
      }
      setContexts(found, failure);
      setBooted(true);
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  // Persist only once booted, or the empty pre-boot state would be written
  // over the real one on the way in.
  useEffect(() => {
    if (!booted) return;
    const off = subscribe(() => scheduleSave(getState(), undefined, undefined, windowLabel));
    const offUnload = installFlushOnUnload();
    return () => {
      off();
      offUnload();
      // Unmounting is the other way this window ends, and `beforeunload` does
      // not fire for it: a design switch, or the gallery going up, would
      // otherwise throw away up to a debounce interval of changes.
      flushSave();
    };
  }, [booted]);

  // #101: a context window copied main's workspaces when it opened. It reads
  // main's save again whenever it is focused, so protection turned on in main
  // since then applies here before the reader acts.
  useEffect(() => followMainProtection(windowLabel), [windowLabel]);
  useEffect(() => followAssistantSetting(), []);

  useEffect(() => {
    return onWindowCloseRequested(async () => {
      flushSave();
      // throwOnError: a silent resolve after a failed write would destroy the
      // webview and lose the latest workspace snapshot with it.
      await flushSettingsWrites({ throwOnError: true });
    });
  }, []);

  // Boot only runs once; a context window that missed its `?context=` match
  // because `listContexts` failed still has the query in `pendingCtxQuery`.
  // Connections' reload writes through `setContexts`, which wakes this effect.
  useEffect(() => {
    const query = pendingCtxQuery.current;
    if (!booted || !query) return;
    const target = contexts.find(
      (context) => context.key === query,
    );
    if (target) {
      pendingCtxQuery.current = null;
      openCluster(target);
      return;
    }
    // A successful listing without the requested context is an answer, not a
    // reason to wait forever for a Connections retry.
    if (contextsStatus === "loaded") {
      pendingCtxQuery.current = null;
    }
  }, [booted, contexts, contextsStatus]);

  // #374 item 3: an edit made outside srelens (`kubectl config use-context`, a
  // file dropped into the kubeconfig folder) reaches this window only as the
  // host watcher's `kubeconfig-changed` (`watch_kubeconfig_files`, lib.rs).
  // Classic re-lists on it. Written the way every Refresh here writes, so a
  // failed listing keeps the clusters on screen and says why, and whatever
  // waits on the store — a held deep link, a `?context=` — is judged again.
  //
  // Counted, not listed on the spot, so an older listing can never land last.
  // An edit while boot is still listing waits for boot to install its list,
  // and each edit drops the reply of the listing before it.
  const [kubeconfigEdits, setKubeconfigEdits] = useState(0);
  useEffect(() => {
    if (!isTauri()) return;
    return on("kubeconfig-changed", () => setKubeconfigEdits((n) => n + 1));
  }, []);
  useEffect(() => {
    if (!booted || kubeconfigEdits === 0) return;
    let current = true;
    void listContexts(getKubeconfigFiles()).then((outcome) => {
      if (current) setContexts(outcome.contexts ?? getContexts(), outcome.error ?? "");
    });
    return () => {
      current = false;
    };
  }, [booted, kubeconfigEdits]);


  /**
   * Which accelerators survive a raised cover, and why one of them does.
   *
   * The cover unmounts the band, so the surfaces these act ON are gone — but
   * the actions themselves are not: the tab store is a module-level store, and
   * behind a raised cover ⌘T twice took the tabs from 2 to 4 and ⌘W three times
   * took them to 1, with no credential typed. Every action that touches the
   * workspace therefore stops at the gate.
   *
   * Zoom is the exception, and not for convenience. Its whole effect is on the
   * surface the reader is looking at — this cover — and a reader who cannot
   * read the passphrase field cannot unlock. Taking the ability to make the
   * lock screen legible away from them would be a lock-out rather than a lock.
   * It also persists nothing about the workspace: `setUiScale` stores an
   * interface scale, which is the same preference the (still enabled) titlebar
   * buttons write.
   *
   * `lock` stops here too, which is the same outcome `lockNow`'s own guard
   * already produced — a second ⌘⇧L over a raised cover would otherwise call
   * `vault_lock` with no key to discard and log a refusal the reader caused by
   * pressing a key that had already worked.
   */
  function actsOnTheWorkspace(action: WindowAction): boolean {
    return (
      action.type !== "zoom-in" && action.type !== "zoom-out" && action.type !== "zoom-reset"
    );
  }

  function openTerminal(cluster: ClusterContext | undefined): void {
    if (canOpenClusterTerminal(cluster)) void openClusterTerminal(cluster);
  }

  // Read at call time rather than closed over: an effect installed once must
  // act on whatever the strip shows now, not whatever it showed at mount.
  function run(action: WindowAction) {
    // `isWorkspaceSealed()` rather than a subscribed boolean: this is called
    // from a listener installed once, and the answer has to be the one that is
    // true at the keystroke.
    if (isWorkspaceSealed() && actsOnTheWorkspace(action)) return;
    const w = currentWorkspace();
    switch (action.type) {
      case "close-tab":
        return closeTab(w.activeId);
      case "new-tab":
        return newTab("/", activeCtx?.name);
      case "reopen-tab":
        return reopenClosed();
      case "prev-tab":
        return cycleTab(-1);
      case "next-tab":
        return cycleTab(1);
      case "back":
        return goBack();
      case "forward":
        return goForward();
      case "select-tab":
        return selectIndex(action.index);
      case "console":
        return setOpen(true);
      case "terminal":
        // The status bar's Terminal button, from the keyboard: the same
        // conditions, so the chord does nothing where the button is absent.
        return openTerminal(activeCtx ?? undefined);
      case "lock":
        return lockNow();
      case "zoom-in":
        return zoom("in");
      case "zoom-out":
        return zoom("out");
      case "zoom-reset":
        return zoom("reset");
    }
  }

  /**
   * §23's and §25's `⌘⇧L`: seal the vault, then cover the window.
   *
   * In that order, which is the order the Security pane's `Lock now` already
   * uses: the cover goes up only once `vault_lock` has actually discarded the
   * key, because a cover over a vault that is still open says something untrue
   * in one direction and a sealed vault under a live window says it in the
   * other.
   *
   * A refusal is a notice that stays until dismissed: a reader who asked for a
   * lock and walked away believing they had one is the failure to prevent.
   */
  function seal(): Promise<void> {
    return vaultLock().then(() => lockWorkspace());
  }

  function reportUnlocked(error: unknown): void {
    notify.error("The workspace could not be locked", describeError(error).detail);
  }

  function lockNow(): void {
    // Already covered: the chord can be pressed again on the lock screen
    // itself, and `vault_lock` with no key to discard rejects — an error the
    // reader would have caused by pressing a key that had already worked.
    if (isWorkspaceSealed()) return;
    seal().catch(reportUnlocked);
  }

  useIdleLock(seal, reportUnlocked);

  // Read at call time rather than closed over: an effect installed once must
  // act on whatever the strip shows now, not whatever it showed at mount.
  const runRef = useRef(run);
  useEffect(() => {
    runRef.current = run;
  });

  useEffect(() => {
    if (!active) return;
    function onKey(e: KeyboardEvent) {
      const action = matchWindowKey(e, apple);
      if (!action) return;
      // In web mode these chords are the browser's own — neither dispatched
      // nor preventDefault-ed, so they fall through exactly as they would with
      // no listener here at all. Zoom is the browser's native zoom (core's
      // uiScale doc); ⌘W/⌘T/⌘1-9 are tab chords a page cannot cancel, so
      // acting on them here would desync this workspace's tabs from the one
      // the browser just closed/opened/switched to. `reopen-tab`,
      // `prev-tab`/`next-tab` and `console` collide with nothing the browser
      // owns, so they still fire.
      const browserOwned =
        action.type === "zoom-in" ||
        action.type === "zoom-out" ||
        action.type === "zoom-reset" ||
        action.type === "close-tab" ||
        action.type === "new-tab" ||
        action.type === "select-tab";
      if (browserOwned && !desktop) return;
      // Not browser-owned — nothing in a browser answers ⌘⇧L — but every vault
      // command is a Tauri command, so in web mode there is no vault to seal
      // and the chord could only log a refusal. It falls through untouched.
      if (action.type === "lock" && !desktop) return;
      // The local shell is the desktop's too, and Ctrl+J is the browser's
      // downloads list: left alone rather than swallowed for nothing.
      if (action.type === "terminal" && !desktop) return;
      e.preventDefault();
      runRef.current(action);
    }
    window.addEventListener("keydown", onKey);
    // #374 item 4: on macOS the menu's own Close item takes ⌘W before the
    // webview sees a keydown (`install_macos_menu`, lib.rs) and says
    // `close-active-tab` instead, which classic listens for. Here it is the
    // chord's own action, so the sealed rule in `run` covers it too. Classic's
    // fallback comes with it: Close on the last tab closes the window, as
    // macOS does when nothing is left in one. Not under the cover, where the
    // chord does nothing either. A refused close goes to the console.
    const offMenuClose = desktop
      ? on("close-active-tab", () => {
          if (isWorkspaceSealed() || currentWorkspace().tabs.length !== 1) return runRef.current({ type: "close-tab" });
          closeCurrentWindow().catch((error) => {
            console.error("the window could not be closed:", describeError(error).title, error);
          });
        })
      : undefined;
    return () => {
      window.removeEventListener("keydown", onKey);
      offMenuClose?.();
    };
  }, [active, apple, desktop]);

  /**
   * #374 item 2: bring the MCP server back up when the reader left it enabled.
   *
   * `McpServer`'s Start persists `enabled: true`, and until now nothing in this
   * tree read it back — so the endpoint stayed offline until Settings was opened
   * by hand, and the pane had to say so. Classic has done this since the vault
   * shipped (`App.tsx:763-775`) and the ORDERING is the whole of it: the bearer
   * token is sealed in the vault (`VaultTokenStore`, `main.rs:184`), so a start
   * over a locked vault cannot read or mint one and nothing retries. Hence the
   * gate's `onReady` rather than an effect on mount.
   *
   * The refusal is swallowed, as classic swallows it: the pane's own Start
   * button is where a reader finds out and tries again. What must not happen is an unhandled rejection
   * out of an effect on the way in.
   *
   * **No `isTauri()` check of its own**, unlike every other desktop-only path in
   * this file. There is no vault in a browser, so `LockGate` takes no read there
   * and reports readiness never — this effect cannot run in web mode, and a
   * guard here would be a second answer to a question already settled one
   * component away. The mutation pass says so plainly: removing it fails
   * nothing, and the web-mode test that passes either way is passing on the
   * gate's behaviour, which is where it belongs.
   *
   * **The start's state is published, because `McpServer` raced this and lost —
   * twice.** A saved Settings tab is restored at the same moment this fires,
   * and that pane reads `mcpHttpStatus()` in an effect of its own — while
   * `mcp_http_start` binds the listener before `McpHttpManager` records anything
   * as running, so the read can legitimately answer `null` with the bind still
   * in flight. Nothing told the pane afterwards, so it sat permanently on
   * `not running` offering a Start button that restarts a live server and drops
   * every agent request in flight. Announcing the settlement fixed the
   * "permanently" and left the window: for as long as this call is in flight —
   * up to two seconds, since `stop_running` (`mcp.rs`) waits that long on a
   * listener a reload left behind — the pane still offered Start, and a click
   * queued a second start that tore down the one this had just brought up. So
   * `starting` is marked BEFORE the call and `settled` after it, for both
   * outcomes, and the pane disables Start on the first and re-reads on the
   * second; see `lib/mcpAutoStart.ts` for why what crosses is that state and
   * not the URL this start returns.
   */
  useEffect(() => {
    if (!vaultReady || windowLabel !== "main") return;
    const mcp = loadMcpSettings();
    if (!mcp.enabled) return;
    void (async () => {
      // Before the call, not inside it: no render may see `startMcpHttp` in
      // flight while the store still says nothing is.
      mcpAutoStartStarting();
      try {
        await startMcpHttp(mcp.port);
      } catch {
        // Swallowed, as classic swallows it — see above. The settlement is
        // outside this catch on purpose: a refused start has still settled, and
        // a pane that only heard about successes could not tell one from a
        // start that never happened — and would keep Start disabled forever.
      }
      mcpAutoStartSettled();
    })();
  }, [vaultReady, windowLabel]);

  function menuFor(tab: StripTab): ContextMenuItem[] {
    return [
      { label: "Duplicate", onPick: () => duplicateTab(tab.id) },
      { label: tab.pinned ? "Unpin" : "Pin", onPick: () => togglePin(tab.id) },
      { kind: "sep" },
      { label: "Close", hint: hint("close-tab", apple), danger: true, onPick: () => closeTab(tab.id) },
      { label: "Close others", danger: true, onPick: () => closeOthers(tab.id) },
      { label: "Close to the right", danger: true, onPick: () => closeToRight(tab.id) },
      { label: "Close all", danger: true, onPick: () => closeAll() },
      { kind: "sep" },
      { label: "Reopen closed", hint: hint("reopen-tab", apple), onPick: () => reopenClosed() },
    ];
  }

  function openNewWorkspace() {
    setName("");
    setPicked(new Set(contexts.map((c) => c.stableId)));
    setCreating(true);
  }

  function create() {
    const ids = contexts.filter((c) => picked.has(c.stableId)).map((c) => c.stableId);
    // An unnamed workspace still gets one — the strip and the switcher have to
    // call it something, and an empty chip reads as a bug.
    const id = createWorkspace(name.trim() || "New workspace", ids);
    switchWorkspace(id);
    setCreating(false);
  }

  /**
   * What the cover covers, once boot has read the contexts and restored the
   * workspaces — or the spinner that stands in for it until then.
   *
   * A value rather than an early `return`, and this is the whole reason: the
   * boot check gets to choose what is INSIDE the band and nothing else, so
   * every surface around it stays mounted throughout. It used to be
   * `if (!booted) return <LoadingState .../>` above the one return, which took
   * `AgentConsent` down with the band for the whole of `listContexts()` — and
   * the confirm gate emits its request exactly once (`mcp_confirm.rs`), so a
   * call raised during boot waited out its sixty seconds and was denied with
   * nothing on screen. (A subscriber is now handed what is already waiting —
   * see `AgentConsent` — but a listener that is not mounted is still not a
   * subscriber, and one mount for the life of the window is still the shape.)
   *
   * **And `LockGate` is one of those surfaces**, which it was not for a round.
   * The gate sat inside the booted branch, so for the whole of boot nothing had
   * called `vaultStatus()`, nothing had raised the cover, and the lock store
   * answered "not covered" about a vault it had never read — while
   * `AgentConsent`, mounted outside the boot check for the reason above, was
   * live and could put an Approve button in front of whoever was at the
   * keyboard. That is reachable, not theoretical: the MCP HTTP server is a
   * backend process and survives a webview reload, so a reload after `Lock now`
   * lands exactly there. The gate is above the boot check now, its launch read
   * starts DURING boot rather than after it, and the store's own third state
   * (`isCovered`) covers the instant before that read has begun.
   */
  const band = booted ? (
    <>
      {active && (
        <Rail contexts={contexts} error={contextsError || undefined} onConnect={() => openTab("/connect")} />
      )}
      {active && activeTabRoute !== "/" && <Nav contexts={contexts} />}
      {/* `min-w-0` as well as `min-h-0`. This column holds the tab strip
          and the screen, and a flex item's implicit `min-width: auto`
          refuses to shrink below its content — so a wide screen widens the
          column, and `TabStrip`'s `overflow-x-auto` never engages because
          the box it would scroll inside has grown to fit. The strip then
          pushes its own new-tab and overflow controls off the window, which
          is where the user meets it. */}
      <div data-slot="screen-column" className="flex min-h-0 min-w-0 flex-1 flex-col">
        {active && (
          <TabStrip
            tabs={tabs.map(tab => {
              const context = clusterContextForRoute(tab.route, activeCtx, contexts);
              const fallbackContext = protectedStripCluster(tab.route, activeCtx?.name ?? null, contexts) ?? tab.sub;
              if (!context) return { ...tab, context: fallbackContext, detail: tabDetail(tab.route) };
              const mark = stripMarks.get(context.key) ?? getMark(context.stableId, context.name);
              // A context name is normally enough. When kubeconfig identities
              // collide, only the route key is unique (#623).
              const identity = (contextNameCounts.get(context.name) ?? 0) > 1 ? context.key : context.name;
              // Custom display names are presentation, not identity. If two
              // contexts choose the same one, write the identity beside it so
              // colour is never the only way to tell same-title tabs apart.
              const collides = (markNameCounts.get(mark.name) ?? 0) > 1;
              const label = collides ? `${mark.name} (${identity})` : mark.name;
              return { ...tab,
                sub: label,
                clusterColor: mark.color,
                context: collides ? label : identity,
                detail: tabDetail(tab.route),
              };
            })}
            activeId={activeId}
            onSelect={activateTab}
            onClose={closeTab}
            onMove={moveTab}
            menuFor={menuFor}
            onNew={() => run({ type: "new-tab" })}
            newHint={hint("new-tab", apple)}
            label="Open tabs"
          />
        )}
        {/* #101: between the strip and the tab, about the active tab's own cluster. */}
        {active && <ProtectedStrip contextName={protectedStripCluster(activeTabRoute, activeCtx?.name ?? null, contexts)} />}
        {/* Hidden, not unmounted, while the agent console fills the content
            area (#944): every tab keeps its page, scroll and watches for when
            the console is restored. */}
        <div ref={bandRef} className="relative min-h-0 flex-1" hidden={consoleMaximized && !agentHoldsDock}>

          {tabs.map((tab) => {
            // An editor's target is pinned in its route. Its tab label follows
            // the rail, so it cannot decide whether the editor's readers are
            // paused.
            const pinnedContext = parseEditRoute(tab.route)?.cluster ?? parseNewRoute(tab.route)?.cluster;
            // Status-bar actions open cluster-following routes without a
            // `clusterName`. They follow the active cluster and need its pause
            // gate; app-level tabs never receive one just because it is active.
            const context = pinnedContext
              ? contexts.find((c) => c.name === pinnedContext)
              : tab.sub === undefined
              ? (isClusterScopedRoute(tab.route) ? activeCtx : undefined)
              : contexts.find((c) => c.name === tab.sub);
            // Keep Stop/Detach accessible even on explicitly labelled tabs.
            // Their submission and creation controls check the actual target.
            const pausedContext = !keepsManagementWhenPaused(tab.route) && context && workspace.pausedClusters?.includes(context.stableId) ? context : undefined;
            return (
            <TabSurface key={tab.id} visible={tab.id === activeId}>
              <TabScope.Provider value={tab.id}>
              <PageWithTerminal tabId={tab.id}>
              {/* A placeholder tab without a cluster of its own still leaves
                  via the cluster this window is looking at — that is the
                  context classic reopens onto. */}
              <Body
                route={tab.route}
                clusterName={tab.sub ?? activeCtx?.name}
                pausedContext={pausedContext}
                ported={ported}
                onOpenInClassic={onOpenInClassic}
                onOpenGallery={onOpenGallery}
                // The raise itself, not a wrapper around it. `Settings`'s
                // `Lock now` calls this once `vaultLock()` has resolved,
                // and what it has to raise is the cover over the WINDOW —
                // the `LockGate` above this strip — rather than anything
                // drawn inside this tab. Zero-argument, synchronous,
                // non-throwing and idempotent: the whole of the contract.
                onLocked={lockWorkspace}
              />
              </PageWithTerminal>
              </TabScope.Provider>
            </TabSurface>
            );
          })}
        </div>
        {/* Not on `/agent`: that screen mounts the dock at the foot of its own
            main column, so its rail is a full-height sibling and uses the
            bottom of the window instead of stopping short of it.
            
            One dock component and one INSTANCE — which takes both halves. This
            condition is one; the other is that `/agent` mounts its own only
            while its tab is the one showing, because `TabSurface` keeps hidden
            tabs mounted and a hidden `/agent` otherwise kept a second console
            alive behind this one. */}
        {active && !agentHoldsDock && (
          <Console spareAbove={bandHeight > 0 ? consoleSpareAbove(bandHeight) : undefined} />
        )}
      </div>
      <Drawer open={creating} title="New workspace" onClose={() => setCreating(false)}>
        <div className="flex flex-col gap-3 px-3 py-3">
          <TextInput value={name} onValueChange={setName} placeholder="Workspace name" aria-label="Workspace name" />
          {contexts.map((c) => (
            <Checkbox
              key={c.stableId}
              checked={picked.has(c.stableId)}
              onChange={(checked) =>
                setPicked((prev) => {
                  const next = new Set(prev);
                  if (checked) next.add(c.stableId);
                  else next.delete(c.stableId);
                  return next;
                })
              }
              label={c.name}
            />
          ))}
          <div className="flex justify-end">
            <Button variant="primary" size="sm" onClick={() => create()}>
              Create
            </Button>
          </div>
        </div>
      </Drawer>
      {/* A protected cluster's local shell, asked for from the status bar or
          ⌘J on Windows, waits here for its typed name (#101). In the band, so
          a raised cover takes the question down with everything else. */}
      <ClusterTerminalConfirm />
    </>
  ) : (
    // `flex-1`, because this is now a flex item of the band's own row rather
    // than the whole body: without it the spinner sits in a column the width of
    // its own label instead of where the window the reader is waiting for will
    // be.
    <LoadingState label="Loading" className="flex-1" />
  );

  return (
    <>
      <div className="flex h-full min-h-0 flex-col">
        {booted && active && (
          <Chrome
            controls={controls}
            clusterName={activeCtx?.name}
            onToggleTheme={onToggleTheme}
            onNewWorkspace={openNewWorkspace}
            // The same function `⌘⇧L` fires, handed over rather than
            // reimplemented — see `lockNow` for the ordering it owns and
            // `ChromeProps.onLock` for why a second copy would be a second
            // door.
            onLock={lockNow}
          />
        )}
        {/* `relative`, because §25's cover is `absolute inset-0` inside this
            band rather than `fixed`: the titlebar above it and the status bar
            below it are not part of what a lock replaces. */}
        <div className="relative flex min-h-0 flex-1">
          {/* The lock surface goes HERE and not one level in — above the tab
              strip, and above the cluster rail with it. Since PR #365 a dialog
              is mounted in the tab it was opened from, so the rail, the strip
              and every other tab stay reachable behind it. That is right for a
              dialog and exactly wrong for a lock: a cover inside the screen
              column would leave the rail live and every other tab running over
              a sealed vault, which is worse than not locking at all, because
              the window would look sealed. `Window.test.tsx` pins the rail and
              the strip by name for that reason.

              And it is outside the BOOT check as well as inside the band —
              wrapping the spinner exactly as it wraps the band — so the launch
              read is in flight while the contexts are being listed rather than
              after, and so there is no state of this window in which nothing
              has asked the vault anything. See `band` above for what was
              reachable when there was.

              Unconditional rather than `active &&`: whether the component
              gallery is up is a developer surface's business, not the
              vault's. */}
          <LockGate brandMarkSrc={brandMarkSrc} onReady={() => setVaultReady(true)}>
            {band}
          </LockGate>
        </div>
        {booted && active && <Status contexts={contexts} />}
      </div>
      {/*
        An agent's confirmation, at the level `Chrome` and `Status` sit at —
        OUTSIDE the band, and so outside every `TabSurface`'s portal scope.
        That mount point is the design decision, not a detail: since PR #365 a
        dialog is mounted in the tab it was opened from, and this question is
        not a tab's. A reader could switch away from the tab that happened to be
        in front when the call arrived, and the prompt would go with it while the
        backend blocked on an answer for sixty seconds. With no scope around it
        the kit's `ConfirmDialog` is the document-wide modal it was before #365,
        which is what an app-wide question needs.

        Outside `LockGate` rather than among its children, outside the band's
        own boot check rather than inside it, and unconditional rather than
        `active &&` — three different reasons, and every one of them is a state
        in which this must still be listening. It must stay subscribed while the
        cover is up: it REFUSES the call in that state, and a listener unmounted
        with the band could not; see `AgentConsent` for why refusing is the
        answer. It must stay subscribed while the window is still BOOTING: the
        request is emitted once, and although a subscriber is now handed what
        is already waiting when it subscribes (`mcp_confirm_pending`, read by
        `AgentConsent` once its listeners have LANDED — each registration is
        awaited, not merely started), that replay is for the window before
        the tree existed — not a licence to unmount and remount the listener,
        which is two subscriptions and two prompts for one `oneshot::Sender`. And whether the component gallery is up is a
        developer surface's business: a call the backend is blocking on is not.

        Staying subscribed through boot is not a licence to ASK during it. This
        listens in every one of those states and refuses in most of them: the
        gate now wraps the boot spinner as well as the band, so a request that
        arrives while the contexts are still being listed meets a cover, and the
        lock store treats a vault nothing has read yet as covered too
        (`isCovered`). Subscribed always; asking only where the window is
        genuinely open.

        ONE mount, here, and ONLY in the main window. Context windows must not
        mount AgentConsent: mcp_confirm.rs broadcasts every request
        application-wide, and mounting in secondary windows produces duplicate
        prompts and automatic denials while those windows are covered/booting.
      */}
      {windowLabel === "main" && <AgentConsent />}
      {/* What the host reports after the page that would have heard it is
        gone (#735), why a deep link was refused (#370), and every `notify`
        call (#374): the oldest first, each until it is dismissed or, for a
        confirmation, until it times out. */}
      <SurfaceToast
        anchor="window"
        title={notice?.title}
        hint={
          notice?.action ? (
            <>
              {notice.detail}
              <Button
                type="button"
                size="sm"
                className="mt-1.5 block"
                disabled={sealed}
                title={sealed ? "Unlock the workspace first" : undefined}
                onClick={() => {
                  dismissNotice();
                  notice.action?.run();
                }}
              >
                {notice.action.label}
              </Button>
            </>
          ) : (
            notice?.detail
          )
        }
        tone={notice?.level === "error" ? "sev" : notice?.level === "ok" ? "ok" : "info"}
        onClose={dismissNotice}
        dismissLabel="Dismiss notice"
      />
    </>
  );
}
