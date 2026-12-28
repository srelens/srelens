import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Alert, Button, ConsoleDock, Eyebrow, cx } from "@srelens/ui-kit";
import { useConsole } from "../console";
import {
  askAgent,
  clearAgentRun,
  dismissAgentError,
  chooseAgent,
  useRunSubject,
  selectRun,
  stopAgentRun,
  useActiveRunKey,
  useRun,
} from "../lib/agentRun";
import {
  commandsFor,
  matchCommands,
  type Command,
  type CommandDeps,
  type CommandGroup,
} from "../lib/agentCommands";
import { indexCluster, objectCommands, screenCommands, type ClusterIndex } from "../lib/paletteSearch";
import { AgentPicker } from "../screens/agent/AgentPicker";
import { LOADING, type Read } from "../lib/read";
import { contextLabelFor } from "../lib/agentSuggestions";
import { useContextLabel } from "../lib/contextLabel";
import { useAssistant, useAssistantAllowed } from "../lib/assistant";
import { openSettings } from "../lib/settingsRequest";
import { askContextFor, runKeyFor } from "../lib/askContext";
import { useNamespaces } from "../lib/workspace";
import { readImageFile } from "../lib/pastedImages";
import { invalidateAgentInventory, useAgentInventoryVersion } from "../lib/agentInventory";
import { describeError, isTauri, listAgents, parseExtensionRoute, selectsNothing, type AgentInfo } from "@srelens/core";
import { useActiveContext, useContexts } from "../lib/clusters";
import { detailRoute } from "../lib/detailRoute";
import { hint } from "../lib/shortcuts";
import { openTab, setActiveCluster, switchWorkspace, useTabs } from "../lib/tabsStore";
import { openOnNamedCluster } from "../lib/openCluster";
import { logsRoute } from "../screens/Logs";
import { Transcript } from "../screens/agent/Transcript";
import { useWorkspaceSealed } from "./LockGate";
import { appPageContext } from "./ProtectedStrip";
import {
  consoleHeightBounds,
  saveConsoleHeight,
  setConsoleHeight,
  setConsoleMaximized,
  useConsoleHeight,
  useConsoleMaximized,
} from "../lib/consoleLayout";
import { isContextPaused } from "../lib/pausedContext";
import { extensionLabel, useExtensions } from "../extensions/inventoryStore";
import { requestExtensionAction } from "../extensions/actionRequests";
import { extensionEnabledFor, type PaletteApp } from "@srelens/core";

/**
 * The palette's groups, in the order they are drawn: §F's four with Apps, between
 * what is found by name (#305). `Open` is first, so `/pods` and Enter opens Pods;
 * `Resources` is last, so objects arriving never move the row Enter runs.
 */
const GROUPS: readonly CommandGroup[] = ["Open", "Action", "Go", "Apps", "Cluster", "Workspace", "Resources"];

/** §F's empty-palette line, said of names as well as commands. */
const NO_COMMAND_MATCH = "Nothing matches. Press ⏎ to ask the agent instead.";
/** Where the AI Assistant is off (#968) there is no agent to fall back to. */
const NO_COMMAND_ONLY = "Nothing matches.";

/**
 * What a search could not read, one line per reason. A reason worded for each
 * kind ("no permission to list secrets") is shortened to its title when several
 * kinds share it.
 */
function unsearched(failed: ClusterIndex["failed"]): string[] {
  const byTitle = new Map<string, { labels: string[]; details: Set<string> }>();
  for (const { label, error } of failed) {
    const { title, detail } = describeError(error);
    const group = byTitle.get(title) ?? { labels: [], details: new Set() };
    group.labels.push(label);
    group.details.add(detail);
    byTitle.set(title, group);
  }
  return [...byTitle].map(([title, { labels, details }]) =>
    `${labels.join(", ")}. ${details.size === 1 ? [...details][0] : title}`);
}

/** Command palette mode: the matched commands under their
 *  headings — a group with nothing in it draws no heading at all, which is
 *  what lets `Action`/`Go` vanish on a route with no resource for free. */
function CommandRows({ commands, current, onRun }: {
  commands: readonly Command[];
  /** The one Enter runs. */
  current: Command | undefined;
  onRun: (c: Command) => void;
}) {
  const currentRow = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    // `?.` on the call: jsdom has no `scrollIntoView`. A body, not an
    // expression: Chromium returns a promise, which is not an effect cleanup.
    currentRow.current?.scrollIntoView?.({ block: "nearest" });
  }, [current?.id]);
  return (
    <div className="flex min-w-0 flex-col gap-2">
      {GROUPS.map((group) => {
        const rows = commands.filter((c) => c.group === group);
        if (rows.length === 0) return null;
        return (
          <div key={group} className="flex min-w-0 flex-col gap-1">
            <Eyebrow>{group}</Eyebrow>
            {rows.map((c) => (
              <button
                key={c.id}
                ref={c === current ? currentRow : undefined}
                type="button"
                aria-current={c === current || undefined}
                className={cx(
                  "flex min-w-0 items-center justify-between gap-2 rounded-tile px-2 py-1.5 text-left text-sm hover:bg-sunk",
                  c === current && "bg-accent-wash shadow-[inset_2px_0_0_var(--accent)]",
                )}
                onClick={() => onRun(c)}
              >
                <span className={cx("min-w-0 truncate", c.danger && "text-sev")}>{c.label}</span>
                <span className="min-w-0 shrink-0 truncate text-xs text-faint">{c.hint}</span>
              </button>
            ))}
          </div>
        );
      })}
    </div>
  );
}

/**
 * The console docked along the bottom of the window: §F's three transcript
 * modes over the one agent run every tab shares, joined to the kit's
 * `ConsoleDock` and the provider's `open`/`scope`/`registerSubmit`.
 *
 * **Three modes, picked by what there is to show, not by a mode flag this
 * component remembers.** The query starting with `/` is the command palette
 * (matched against `commandsFor`'s own list, or §F's empty-palette line,
 * verbatim, when nothing matches); a conversation with something in it is
 * `<Transcript compact />` over the shared store `lib/agentRun.ts` holds; and
 * anything else — an empty run, or the full view where the screen draws the
 * conversation itself — is NOTHING, so the dock is just its composer. The full `/agent` screen is a second
 * renderer over the SAME store — not built here, and not this component's to
 * mount (`Composer`, Task 5's own submit surface, belongs to that screen; this
 * dock keeps `ConsoleDock`'s own single-line prompt, wired straight to
 * `askAgent`, which is what the collapsed strip's `Ask about <context>` is).
 *
 * **The workspace cover is a render-time guard here, not only a mount-time
 * one.** In the shipped tree `LockGate` unmounts this component along with
 * the whole band when the vault seals, which already stops it — but this
 * component is also mounted on its own, with no `LockGate` above it, by
 * anything that renders `<Console>` in isolation (this file's own tests
 * included). `useWorkspaceSealed()` is what keeps "hidden while the vault is
 * locked" true in both trees rather than only the one with a gate over it —
 * see §1 of the mock and `AgentConsent`'s own refusal under the same cover.
 *
 * **`CommandDeps.context` is the real cluster name, never the dock's own
 * `scope` label.** `scope` (`prod-eu / checkout-api`) is what the accent pill
 * shows; every command that reaches core — `openAction`, `openResource`, a
 * `Cluster` switch — needs the bare kubeconfig context name instead, which is
 * `useActiveContext()`'s own answer and nothing this component derives from
 * the label.
 */
export function Console({ fullView, spareAbove }: { fullView?: boolean; spareAbove?: number }) {
  const sealed = useWorkspaceSealed();
  // From context, not props: this mounts in two places now — the window's
  // bottom edge on most screens, and the foot of `/agent`'s own main column so
  // that screen's rail can be a full-height sibling.
  const {
    open,
    setOpen,
    scope,
    registerSubmit,
    apple,
    onToggleTheme,
    // The draft lives in the provider, not here: this component has two mount
    // points — the window's bottom edge and `/agent`'s own main column — and
    // switching between them unmounts one and mounts the other, which silently
    // lost whatever was typed and any screenshot pasted with it.
    draft: value,
    setDraft: setValue,
    images,
    setImages,
    // With the draft, not here: a read still in flight outlives this
    // component when a tab switch remounts the dock elsewhere — and so does
    // the failure it may arrive with.
    reading,
    setReading,
    attachError,
    setAttachError,
    restoreAttachError,
    noCluster,
    setNoCluster,
  } = useConsole();
  // The reader's size for the conversation, and whether it fills the content
  // area (#944). Not in the full view, where the screen is the conversation.
  const bodyHeight = useConsoleHeight();
  const maximized = useConsoleMaximized() && !fullView;
  const [windowHeight, setWindowHeight] = useState(() => (typeof window === "undefined" ? 800 : window.innerHeight));
  useEffect(() => {
    const onResize = () => setWindowHeight(window.innerHeight);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);
  // A console folded away (Esc, the chevron, a picked command) is not one
  // filling the window: unfolded, it comes back at its size.
  useEffect(() => {
    if (!open) setConsoleMaximized(false);
  }, [open]);
  /**
   * Screenshots waiting to go with the next question, as data URIs so they can
   * be shown before they are sent.
   *
   * Pasting one was simply never possible in the new design — not a
   * regression, a gap: the deleted `Composer` had no image handling either.
   */
  /**
   * Which agent the next question goes to — read here because the picker lives
   * in the composer's footer now, beside `+`.
   *
   * It was in `/agent`'s rail, which put it on one screen only; the composer is
   * on every screen, and choosing the agent is part of asking.
   */
  const [agents, setAgents] = useState<Read<AgentInfo[]>>(LOADING);
  // Re-read whenever Settings changes what the inventory answers (#396). The
  // dock outlives every tab switch, so a read taken once at mount went stale
  // the moment a key was configured or cleared. Not reset to LOADING on a
  // re-read: the list already on screen stays until the new one lands, and the
  // effect's own `cancelled` drops a read a newer one has overtaken.
  const inventoryVersion = useAgentInventoryVersion();
  /** A Retry the reader pressed is reading. Said on screen, and no second
   *  Retry is offered meanwhile: the old failure and an active button over a
   *  slow read looked like nothing had happened, and invited overlapping
   *  reads (PR #792 review). */
  const [retrying, setRetrying] = useState(false);

  useEffect(() => {
    let cancelled = false;
    listAgents()
      .then((v) => {
        if (cancelled) return;
        setAgents({ kind: "ready", value: v });
        setRetrying(false);
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setAgents({ kind: "error", error: e });
        setRetrying(false);
      });
    return () => {
      cancelled = true;
    };
  }, [inventoryVersion]);

  // `available && !gated` filtered before the picker sees the list: an agent
  // that is installed but gated must not be offered, and filtering inside the
  // picker risks a call site that forgets.
  const offered = agents.kind === "ready" ? agents.value.filter((a) => a.available && !a.gated) : [];

  async function attach(files: File[]) {
    setAttachError(null);
    // Counted, because `FileReader` is asynchronous and Enter is not. Submit
    // before a read settles and the question went WITHOUT the image, cleared
    // the attachment row, and then this callback appended the image — silently
    // carrying it onto the next question instead. `onSubmit` refuses while
    // this is above zero.
    setReading((n) => n + 1);
    try {
      const uris = await Promise.all(files.map(readImageFile));
      setImages((held) => [...held, ...uris]);
    } catch (e) {
      // Said, not swallowed: a screenshot the reader believes is attached and
      // is not would be discovered only by the answer ignoring it.
      setAttachError(e);
    } finally {
      setReading((n) => n - 1);
    }
  }
  const contexts = useContexts();
  const activeCtx = useActiveContext();
  const { tabs, activeId, workspace, workspaces } = useTabs();
  const route = tabs.find((t) => t.id === activeId)?.route ?? "/";
  /**
   * Whether this dock IS the full view's own composer — a transcript directly
   * above it, and a screen that already says how to begin.
   *
   * Two sources, deliberately OR-ed. `fullView` is the structural fact, passed
   * by the one mount site that knows it (`screens/Agent.tsx`); `route` is the
   * same fact read back out of the tab store. They can disagree only if the
   * mount and the store disagree about which screen is showing — and in that
   * case suppressing is right on either's word, since what is being suppressed
   * is a "Start here" under a finished answer and a link to the screen the
   * reader is already on.
   *
   * Route alone was the guard, and "Start here" was reported back under a full
   * transcript anyway.
   */
  const isFullView = fullView === true || route === "/agent";
  const context = activeCtx?.name ?? "";
  // What a question asked from here is ABOUT. Derived from the active route,
  // which is where a resource's identity lives — a cluster name alone left the
  // agent with no target for "summarise this stream" and it went searching
  // four namespaces for one.
  // An app's page pins its cluster in its route, as a detail tab does (#834), so
  // a question asked from it goes there whatever the rail says, and the page's
  // narrowing is that cluster's too.
  const appContext = appPageContext(route, contexts);
  const appPage = parseExtensionRoute(route);
  const unresolvedLegacyAppPage =
    appContext === null && appPage !== null && appPage.contextKey === undefined && appPage.clusterId === undefined;
  // A missing keyed context keeps the established rail fallback. A legacy
  // name-only route cannot: ExtensionPage pins its first resolution locally,
  // so a later name lookup could silently send the question to a replacement.
  // Until that pin is shared, no target is safer than a different target.
  const askCtx = appContext === undefined || (appContext === null && !unresolvedLegacyAppPage) ? activeCtx : appContext;
  // The active tab's namespace narrowing for this cluster — the picker on the
  // list screens. Without it, a question asked from a list narrowed to one
  // namespace had the agent sweep every namespace in the cluster.
  const selected = useNamespaces(askCtx?.stableId);
  // A namespace collection that matches nothing names no namespace to ask about (#881).
  const about = useMemo(
    () => askContextFor(route, askCtx?.name ?? "", selectsNothing(selected) ? [] : selected),
    [route, askCtx?.name, selected],
  );
  /**
   * The dock shows the conversation about the thing the reader is LOOKING at,
   * and follows them as they navigate — it is not a window onto whichever run
   * was asked into last.
   *
   * That is the whole point of scoping runs by subject: the dock on a pod's
   * logs is the conversation about that pod, and walking to a StatefulSets
   * list puts the dock on that list's conversation instead. `/agent` is the
   * surface that stays put, on whatever the rail selected.
   *
   * A key with no run yet reads as the empty run, which is right — the reader
   * has navigated somewhere they have not asked about.
   */
  /**
   * `/agent` is not a subject — it is the FULL VIEW of whichever conversation
   * is selected — so there the dock shows the active run rather than one keyed
   * by its own route.
   *
   * Without this the two surfaces on that screen were on different
   * conversations: the transcript showed the subject the reader had asked
   * about, while the dock, keyed on `/agent`, showed an empty run and offered
   * "Start here" suggestions underneath a full answer. Reported from use.
   */
  const activeKey = useActiveRunKey();
  const runKey = useMemo(
    () => (route === "/agent" ? activeKey : runKeyFor(about, route)),
    [route, activeKey, about],
  );
  const { turns, gates, busy, error, agentKind } = useRun(runKey);
  // The agent the next question will ACTUALLY go to. `askAgent` falls back to
  // the first agent offered when the chosen one is not — after a re-read drops
  // it, say — and a picker still naming the dropped one (or nothing, "Agent")
  // hid that until the answer came from somewhere else. Shown here, not
  // chosen: the choice is recorded by `askAgent` when it really happens.
  const pickerKind = offered.some((a) => a.kind === agentKind) ? agentKind : (offered[0]?.kind ?? agentKind);
  /*
    What the conversation on screen is ABOUT — only in the full view, where the
    dock shows whichever run is selected rather than the one for its own route.

    Load-bearing for more than the submit path. A run started on cluster A
    survives a workspace switch to cluster B and can still be selected here, so
    the eyebrow, the placeholder and the no-cluster check all have to name the
    cluster the next question will ACTUALLY reach. They read the active cluster,
    which said B while the question went to A — a surface naming one cluster and
    acting on another is the #380 class of defect, seven findings deep.
  */
  const shown = useRunSubject(isFullView ? runKey : null);

  // The cluster the next question reaches, and the label that says so. A
  // selected conversation outranks the active workspace, because it is what
  // `askAgent` will be given.
  const askAbout = shown?.about ?? about;
  // Do not fill a deliberately unresolved legacy app page from the rail. The
  // page may still be showing the context it resolved when it mounted, while
  // the same display name now belongs to another context. Refusing the ask is
  // the only target we can prove correct until ExtensionPage shares its pin.
  const askCluster = askAbout.cluster || (unresolvedLegacyAppPage ? "" : context);
  const askPaused = contexts.some(c => c.name === askCluster && workspace.pausedClusters?.includes(c.stableId));
  const shownClusterLabel = useContextLabel(shown?.about.cluster ?? "", contexts.find(c => c.name === shown?.about.cluster)?.stableId);
  const askScope = shown ? contextLabelFor(shown.route, shownClusterLabel) : scope;

  // #968: where the AI Assistant may not act on the cluster the next question
  // would reach, the dock is the command palette and nothing else — no
  // transcript, no question sent, no AI wording. The draft is left alone, so a
  // question typed before the switch is still there if it comes back on.
  // Nor in a browser: the web server answers no `chat_*` command, so the dock
  // there is the palette too.
  const desktop = isTauri();
  const assistantOn = useAssistantAllowed(askCluster) && desktop;
  const assistantEverywhere = useAssistant().enabled;
  const offLabel = useContextLabel(askCluster, contexts.find((c) => c.name === askCluster)?.stableId);

  // Installed apps' commands (#544). Scoped as the sidebar's Apps entries are:
  // enabled and allowed on the cluster, found by the context key no two
  // contexts share (#695). Named by `extensionLabel`, the host's name.
  const plugins = useExtensions().data?.plugins;
  const appsOn = useMemo(() => (contextKey: string): readonly PaletteApp[] => {
    if (!plugins || !contexts.some((c) => c.key === contextKey)) return [];
    return plugins
      .filter((p) => p.enabled && !p.quarantined && extensionEnabledFor(p, contextKey))
      .map((p) => ({ id: p.manifest.id, name: extensionLabel(p), manifest: p.manifest }));
  }, [contexts, plugins]);

  const deps = useMemo<CommandDeps>(
    () => ({
      route,
      context,
      contextKey: activeCtx?.key,
      apps: appsOn,
      hostContext: (contextKey) => contexts.find((c) => c.key === contextKey)?.pinnedId,
      openAppAction: ({ route: target, request }) => {
        // Held first, then the tab opened: a tab that mounts takes the request
        // on mount, and one already showing hears it.
        requestExtensionAction(request);
        openTab(target, { clusterName: contexts.find((c) => c.pinnedId === request.context)?.name });
      },
      // Only the clusters THIS workspace holds. `setActiveCluster` refuses an
      // id outside `workspace.clusters` and returns the workspace untouched
      // (`tabsStore.ts:426`), but the command went on to `openTab` regardless —
      // so picking a kubeconfig context the workspace does not include
      // relabelled a tab with that cluster's name while the active cluster
      // never moved, and every action taken under that tab then ran against
      // the previous cluster. A tab that names one cluster and acts on another
      // is the #380 class of defect, seven findings deep.
      //
      // Filtered here rather than refused in the command: a command that
      // cannot do what its label says should not be offered at all, which is
      // the same rule §F's absent `Action` group already follows.
      clusters: contexts
        .filter((c) => workspace.clusters.includes(c.stableId))
        .map((c) => ({ id: c.stableId, name: c.name })),
      workspaces,
      openTab,
      // `setActiveCluster` itself, unwrapped: its own signature already takes
      // `(id, clusterName?)`, which is a superset of what `CommandDeps` asks
      // for — passing both, always, is `agentCommands.ts`'s own contract, not
      // something this wiring has to enforce a second time.
      setActiveCluster,
      switchWorkspace,
      onToggleTheme,
      openAction: (a) => {
        // Ruling C: navigate to the resource, where its own row menu and
        // detail actions already own the confirm for `restart`/`scale` — not
        // a second one raised over the dock. This lands the reader on the
        // resource's tab; it does not also reopen the SPECIFIC confirm the
        // command named, which would need a way to carry that intent across
        // a tab open that nothing here builds (see `openResource` below for
        // the same limit on `shell`/`forward`).
        openTab(detailRoute(a.kind, a.namespace || null, a.name, { cluster: a.context }), { clusterName: a.context });
      },
      openResource: (r) => {
        if (r.as === "logs") {
          // The one shape with a route of its own: `logsRoute` bakes
          // kind/namespace/name into the URL itself, so this is the one `Go`
          // command whose label ("Follow logs · <name>") is a promise the
          // navigation actually keeps.
          // The Logs screen follows the rail; see `openOnNamedCluster` (#834).
          openOnNamedCluster(r.context, logsRoute(r.kind, r.namespace, r.name));
          return;
        }
        // `shell` and `forward` have no such route — see `agentCommands.ts`'s
        // module doc for why, and why their labels no longer name the
        // resource. `r.kind`/`r.namespace`/`r.name` go unused here on
        // purpose: the day `NewSessionMenu` grows a `pod` field, or a target
        // rides along a route param into `/forwards`, this is where that
        // identity is already sitting, fully specified — do not delete the
        // unused fields as dead weight, and do not re-add the resource's name
        // to the command's label until the navigation can actually reach it.
        openTab(r.as === "shell" ? "/terminals" : "/forwards", { clusterName: r.context });
      },
    }),
    [route, context, contexts, workspace, workspaces, onToggleTheme, activeCtx?.key, appsOn],
  );

  const commands = useMemo(() => commandsFor(deps), [deps]);

  // Names on the cluster (#305), read when a search starts and dropped when it
  // ends, so the next search is of the cluster as it is then. Not for a bare
  // slash, which is the command list alone.
  // Read as it will be submitted: `ConsoleDock` trims before it calls `onSubmit`.
  const draft = value.trimStart();
  const commandMode = draft.startsWith("/");
  const query = commandMode ? draft.slice(1) : "";
  const searchable = context !== "" && !sealed && query.trim() !== "";
  const clusterPaused = isContextPaused(context);
  const clusterLabel = useContextLabel(context, activeCtx?.stableId);
  const chosen = useNamespaces(activeCtx?.stableId);
  const chosenNamespaces = selectsNothing(chosen) ? "" : chosen.join(",");
  const [searchAttempt, setSearchAttempt] = useState(0);
  const [indexed, setIndexed] = useState<(ClusterIndex & { context: string }) | null>(null);
  useEffect(() => {
    if (!searchable || clusterPaused) return;
    let current = true;
    void indexCluster(context, chosenNamespaces ? chosenNamespaces.split(",") : []).then((found) => {
      if (current) setIndexed({ ...found, context });
    });
    return () => {
      current = false;
      setIndexed(null);
    };
  }, [searchable, clusterPaused, context, chosenNamespaces, searchAttempt]);
  // Checked against the cluster in focus as well: the render that follows a
  // cluster switch comes before the effect above has dropped the old answer.
  const index = indexed?.context === context ? indexed : null;
  const searching = searchable && !clusterPaused && index === null;
  const objects = objectCommands({ context, openTab }, index?.objects ?? [], query);
  const found = [
    ...screenCommands({ context, openTab, crds: index?.crds ?? [], agent: assistantOn }, query),
    ...matchCommands(commands, query),
    ...objects.commands,
  ];
  // In the order they are drawn, which is the order the arrows walk.
  const matched = GROUPS.flatMap((group) => found.filter((c) => c.group === group));
  // The row Enter runs: the first, until the arrows choose another. Held by id
  // and with the query it was chosen under, so rows arriving do not move it and
  // another search starts from its own first row.
  const [picked, setPicked] = useState<{ id: string; query: string } | null>(null);
  const pickedAt = picked?.query === query ? matched.findIndex((c) => c.id === picked.id) : -1;
  const currentAt = Math.max(0, pickedAt);
  const current = matched[currentAt] as Command | undefined;
  const notes = !searchable ? [] : [
    clusterPaused && `${clusterLabel} is paused, so its objects are not searched.`,
    searching && `Searching ${clusterLabel}…`,
    objects.more > 0 && `${objects.more} more match. Type more of the name to narrow it.`,
    ...unsearched(index?.failed ?? []).map((why) => `Not searched on ${clusterLabel}: ${why}`),
  ].filter((note) => note !== false);

  /**
   * Whether a question can be sent at all, and the reason drawn where the
   * reader is if it cannot. Shared by both paths below, because a missing
   * cluster does not care who asked.
   */
  function sendable(): boolean {
    // Every MCP tool call takes an explicit context, so a question sent with no
    // cluster lets the agent pick one — and the run is keyed under an empty
    // cluster, so it vanishes from the dock the moment a context resolves.
    if (askCluster === "") {
      setNoCluster(true);
      return false;
    }
    setNoCluster(false);
    // A selected conversation can target a different cluster from the rail.
    // Check that actual target at submission time, before consuming the draft.
    if (isContextPaused(askCluster)) {
      setOpen(true);
      return false;
    }
    return true;
  }

  /**
   * A canned question from a screen's own Ask control, arriving through
   * `ask()`.
   *
   * It does NOT touch the composer. Routing these through `onSubmit` meant a
   * screen action snapshotted whatever the reader had attached and cleared
   * whatever they had typed: press Overview's Summarise with a screenshot
   * pasted and a half-written question, and the screenshot went with the canned
   * question while the half-written one was wiped. Worse, an image still being
   * read dropped the screen action entirely, because the composer's own
   * `reading` gate applied to a question that had nothing to do with it.
   */
  function askFromScreen(question: string) {
    // Nothing in a browser can answer it, so it opens `/agent`, which carries
    // the explanation of why the agent needs the desktop app.
    if (!desktop) {
      openTab("/agent", { clusterName: context || undefined });
      return;
    }
    if (!assistantOn || !sendable()) return;
    void send(question, "screen");
  }

  function onSubmit(raw: string) {
    if (raw.startsWith("/")) {
      if (current) {
        current.run();
        setValue("");
        return;
      }
      // What was typed may be the name of something not read yet.
      if (searching) return;
      // §F's own words for this: no command matched, so what was typed is
      // asked as a question instead of being discarded.
    }
    // No agent to ask: nothing is sent, and the draft stays where it is.
    if (!assistantOn) return;
    if (!sendable()) return;
    // An image still being read belongs to THIS question. Sending now would
    // send the question without it and attach it to the next one. Only the
    // composer waits: a screen's canned question owns none of this.
    if (reading > 0) return;
    /*
      In the full view the dock shows whichever conversation is SELECTED, and
      `/agent` is not that conversation's subject — it is not a subject at all.
      Submitting with this component's own route recomputed the destination as
      `<cluster>|/agent`, so a follow-up typed under a pod's transcript started
      a separate run and left that conversation's CLI resume behind.

      The conversation remembers what it is about (`RunState.subject`), so the
      follow-up goes back to it. A run restored from a file written before that
      was recorded has none, and falls back to this route — the old behaviour.
    */
    void send(raw, "composer");
  }

  /**
   * Sends a question, and puts the composition back if the store REFUSES it.
   *
   * `from` says whether this question owns the composition. The composer's own
   * submission does: it carries the draft's attachments and clears them. A
   * screen's Ask control does not, so a canned question neither takes the
   * reader's screenshot nor wipes their half-written question.
   *
   * Cleared first, restored on refusal — rather than cleared after `askAgent`
   * resolves. That promise settles when the ANSWER settles, which can be
   * minutes, and the reader goes on typing the next question meanwhile: a clear
   * at the end wiped a newer draft and its screenshots. The refusal, by
   * contrast, happens before `askAgent` awaits anything at all, so the restore
   * lands in the same microtask and is never seen.
   *
   * The restore is conditional every way: if the reader has typed, attached or
   * failed to attach something since, theirs stands. Nothing here overwrites
   * something newer.
   */
  async function send(raw: string, from: "composer" | "screen") {
    // WHO asked, not what state happens to hold. Inferring it from the draft
    // read the reader's half-written question as evidence that the canned one
    // owned it, and cleared it anyway.
    const consumes = from === "composer";
    const sent = consumes ? images : [];
    const sentError = consumes ? attachError : null;
    if (consumes) {
      setValue("");
      setImages([]);
      // WITH the draft. An attachment failure explains why this question has no
      // screenshot on it, so it belongs to the question being sent — left
      // behind, the chip sat over every later blank question and over the dock
      // in whichever tab it was next mounted in, with no way to dismiss it but
      // attempting another attachment.
      setAttachError(null);
    }
    setOpen(true);
    const accepted = await askAgent(raw, {
      // The KEY, not a route to re-derive one from. `runKey` is what this dock
      // is showing, and in the full view it cannot always be reconstructed: a
      // conversation opened beside a live one about the same subject is
      // aliased, and a dock expanded before its first question has no stored
      // subject at all. Both re-derivations reached a different run.
      ...(isFullView && runKey !== null ? { key: runKey } : {}),
      // The subject still supplies the preface, so a follow-up carries the
      // resource the conversation is about rather than the cluster alone.
      about: askAbout,
      route: shown?.route ?? route,
      images: sent.length > 0 ? sent : undefined,
    });
    if (accepted || !consumes) return;
    // Refused — `askAgent` turns a question away while ANOTHER run's turn is in
    // flight, and this dock is not busy, so the reader can submit and be
    // refused. Discarding the question then left them retyping something they
    // could see a moment earlier, while the alert said it had not been sent.
    //
    // Only if they have not moved on: an empty field takes the question back,
    // and an empty attachment row takes the screenshots back. Anything they
    // have typed or attached since is newer than this and stands.
    setValue((v) => (v === "" ? raw : v));
    setImages((held) => (held.length === 0 ? sent : held));
    restoreAttachError(sentError);
  }

  // A ref, not `[registerSubmit]` alone closing over a stale `onSubmit`: a
  // question asked from elsewhere (`ask()`) can arrive long after this
  // effect last ran, and it must reach the CURRENT `commands`/`route`, not
  // whichever ones were in scope when the dock first mounted. The same
  // pattern `Window.tsx`'s own `runRef` uses for its accelerator handler.
  // The SCREEN path, not the composer's. `ask()` delivers a canned question
  // from a screen's own control, which must not consume what the reader is
  // composing here.
  const askRef = useRef(askFromScreen);
  askRef.current = askFromScreen;
  useEffect(() => registerSubmit((q) => askRef.current(q)), [registerSubmit]);


  // After every hook above, never before: the guard decides what renders,
  // not which hooks run, so the hook order stays identical whether the
  // workspace is covered or not.
  if (sealed) return null;
  // Renders on `/agent` TOO. That screen has no bar of its own: this dock is
  // the one prompt in the app, on every screen including the agent's own.
  // It used to mount a bespoke `Composer` there, which is what put two input
  // boxes on that screen and made one of them look like a different product.

  const exchanges = turns.filter((t) => t.role === "user").length;

  let children: ReactNode;
  if (commandMode) {
    children = (
      <div className="flex min-w-0 flex-col gap-2">
        {matched.length > 0 ? (
          <CommandRows
            commands={matched}
            current={current}
            onRun={(c) => {
              c.run();
              setValue("");
            }}
          />
        ) : (
          !searching && (
            <p className="min-w-0 break-words text-sm text-muted">{assistantOn ? NO_COMMAND_MATCH : NO_COMMAND_ONLY}</p>
          )
        )}
        {notes.map((note) => (
          <p key={note} className="min-w-0 break-words text-xs text-muted">{note}</p>
        ))}
        {searchable && index !== null && index.failed.length > 0 && (
          <div>
            <Button type="button" variant="ghost" size="sm" onClick={() => setSearchAttempt((n) => n + 1)}>
              Search again
            </Button>
          </div>
        )}
      </div>
    );
  } else if (!desktop) {
    children = <p className="min-w-0 break-words text-sm text-muted">The AI Assistant needs the desktop app.</p>;
  } else if (!assistantOn) {
    // Said once, quietly, with the way to change it — so a dock that stopped
    // answering does not look broken.
    children = (
      <p className="min-w-0 break-words text-sm text-muted">
        {assistantEverywhere ? `AI Assistant is off for ${offLabel}` : "AI Assistant is off"}{" "}
        <Button type="button" variant="text" onClick={() => openSettings("agent")}>
          Open Settings
        </Button>
      </p>
    );
  } else if (isFullView || turns.length === 0) {
    /*
      Nothing. A dock with nothing in it is a composer, not a panel with a
      placeholder in it.

      This branch used to be "Start here" over three route-aware suggestions.
      They were reported three times running — under a finished answer in the
      full view, then as prompts nobody wanted at all — and asked to go:
      "remove question not needed, make the dock clean". A canned question is
      also the one thing on this surface srelens cannot say is about anything
      the reader is looking at.

      In the full view it is nothing even WITH turns: the screen above draws
      that conversation, and a compact copy of it in the dock is the same
      conversation twice.
    */
    children = undefined;
  } else {
    // `live={false}`: `ConsoleDock`'s own body already declares its own ARIA
    // log region, polite or off, around whichever children it is given
    // (`dockLive` below) — a second one nested inside it would announce
    // inconsistently and often twice (I7).
    children = <Transcript compact live={false} busy={busy} turns={turns} gates={gates} />;
  }

  // Run-level, above whichever of the three modes is showing. The store held
  // this in `error` and nothing drew it, so an `ask()` chip pressed mid-turn
  // was refused in silence — which is what the refusal was supposed to stop.
  if (assistantOn && error !== undefined) {
    children = (
      <div className="flex min-w-0 flex-col gap-2">
        <Alert tone="sev" title="That question was not sent" onDismiss={() => dismissAgentError(runKey)}>
          <p className="m-0">{error}</p>
        </Alert>
        {children}
      </div>
    );
  }

  // The ONE ARIA log region for the dock, on `ConsoleDock`'s own body — `true`
  // only for the thread, which is the console's ordinary content and the one
  // mode `ConsoleDock`'s own doc means by "announce what arrives in the
  // output" (`ConsoleDock.tsx:46-50`). `false` for the palette and the
  // suggestions list: both re-render their entire body on every keystroke
  // that changes the query, and a polite region would read the whole matched
  // list out again on every character (I7's scenario, `/re` re-announcing
  // three times).
  const dockLive = assistantOn && !commandMode && turns.length > 0;

  return (
    <ConsoleDock
      // In the full view the screen carries the transcript, the context and a
      // `New question` of its own; the dock's own header and body would each
      // be a second copy.
      composerOnly={isFullView}
      open={open}
      onOpenChange={setOpen}
      maximized={maximized && !isFullView}
      onMaximizedChange={isFullView ? undefined : setConsoleMaximized}
      // Not in the full view: it has no grip to undo a height dragged on the
      // dock, and its body is only a command list or an error, sized to fit.
      bodyHeight={isFullView ? undefined : bodyHeight ?? undefined}
      bodyBounds={consoleHeightBounds(windowHeight)}
      onBodyResize={isFullView ? undefined : setConsoleHeight}
      onBodyResizeCommit={saveConsoleHeight}
      // What the page above can give up (#948); the window's own bound alone
      // let a dragged console squeeze it until its rows overlapped.
      spareAbove={isFullView ? undefined : spareAbove}
      value={value}
      onValueChange={setValue}
      onSubmit={onSubmit}
      onKeyDown={(e) => {
        const step = e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0;
        if (!commandMode || step === 0 || matched.length === 0) return false;
        e.preventDefault();
        const next = matched[Math.min(matched.length - 1, Math.max(0, currentAt + step))];
        setPicked({ id: next.id, query });
        return true;
      }}
      busy={assistantOn && busy}
      mode={commandMode || !assistantOn ? "Command" : "Agent"}
      // Empty rather than absent is a bordered chip with nothing in it, and
      // the console is unscoped until `Window`'s own effect (`contextLabelFor`)
      // has scoped it to the active route and cluster.
      context={askScope || undefined}
      status={assistantOn && exchanges > 0 ? `${exchanges} exchange${exchanges === 1 ? "" : "s"}` : undefined}
      placeholder={!assistantOn ? "Type / to search or run a command" : `Ask about ${askScope || "this cluster"}, or type / to search`}
      shortcutHint={hint("console", apple)}
      onClear={assistantOn ? () => clearAgentRun(runKey) : undefined}
      // The dock and `/agent` are two views of ONE conversation, and until now
      // there was no way between them: a reader had to know the left nav has an
      // Agent entry under Investigate. Reported as "how to go to full mode".
      //
      // Selects this dock's own run first, so the screen opens on the
      // conversation the reader was just looking at rather than on whichever
      // was asked into last. That is the one thing that could be surprising
      // here, and it is the reason this is not simply `openTab("/agent")`.
      // Absent in the full view itself: a control that opens the screen the
      // reader is already looking at does nothing they can see.
      onExpand={
        isFullView || !assistantOn
          ? undefined
          : () => {
              selectRun(runKey);
              openTab("/agent", { clusterName: context || undefined });
            }
      }
      // The only Stop in the app: the agent screen's own composer is gone.
      promptLead={
        assistantOn && offered.length > 0 ? (
          <AgentPicker
            agents={offered}
            selectedKind={pickerKind}
            // The run this picker is SHOWING. The dock is keyed by its own
            // route, which off `/agent` need not be the active run — so
            // without this, picking the agent a restored conversation is not
            // on could return early as a no-op.
            onSelect={(kind) => chooseAgent(kind, runKey)}
            disabled={busy}
          />
        ) : undefined
      }
      onStop={assistantOn && busy ? () => stopAgentRun() : undefined}
      onPasteImages={assistantOn ? (files) => void attach(files) : undefined}
      onPickImages={assistantOn ? (files) => void attach(files) : undefined}
      promptContext={
        assistantOn &&
        // What the question is about, said where the question is typed. The
        // header already carries a context pill, but the header belongs to the
        // dock's transcript; this belongs to the composer.
        // ONLY what nothing else on screen says. The scope was a chip here as
        // well as the dock header's pill AND the prompt's own placeholder —
        // the same long context name three times in a column, reported as
        // "this still has duplicate in chat box and header, drop from one
        // place". It is dropped from here, where the placeholder directly
        // beneath it already reads `Ask about <scope>`.
        //
        // The namespaces stay: they are the one part of the scope no other line
        // states, and they are what the question will actually be narrowed to.
        //
        // ALL of them, from `askAbout` — the same effective context `submit`
        // sends. This drew a chip only for exactly ONE, so a list narrowed to
        // two or more looked cluster-wide while the preface restricted the
        // agent to that set; and it read the ROUTE's context, so in the full
        // view even a single saved namespace was hidden behind `/agent`'s own
        // subject-less context.
        (askAbout.namespaces?.length ?? 0) > 0 ? (
          <>
            {askAbout.namespaces?.map((ns) => (
              <span key={ns} className="chip">
                <span>{ns}</span>
              </span>
            ))}
          </>
        ) : undefined
      }
      attachments={
        assistantOn && <>
          {images.map((uri, i) => (
            <span key={i} className="chip">
              {/* The image itself, not a filename: a pasted screenshot has no
                  name, and a row of identical "image.png" chips says nothing
                  about which is which. */}
              <img src={uri} alt={`Attachment ${i + 1}`} className="h-4 w-4 rounded-sm object-cover" />
              <span>image {i + 1}</span>
              <button
                type="button"
                aria-label={`Remove attachment ${i + 1}`}
                className="text-faint hover:text-ink"
                onClick={() => setImages((held) => held.filter((_, j) => j !== i))}
              >
                ✕
              </button>
            </span>
          ))}
          {attachError !== null && (
            <span className="chip" style={{ color: "var(--sev)" }}>
              <span>That image could not be read</span>
            </span>
          )}
          {noCluster && (
            <span className="chip" style={{ color: "var(--sev)" }}>
              <span>No cluster is active — connect one before asking</span>
            </span>
          )}
          {/* A failed read said nothing: no picker, exactly as for nothing
              installed. Said here, with its cause, and retried through the
              same signal Settings uses, so there is one way a re-read starts. */}
          {agents.kind === "error" &&
            (retrying ? (
              <span className="chip">
                <span>Listing agents again…</span>
              </span>
            ) : (
              <span className="chip" style={{ color: "var(--sev)" }}>
                <span>Agents could not be listed: {describeError(agents.error, { domain: "local" }).detail}</span>
                <Button
                  type="button"
                  variant="text"
                  onClick={() => {
                    setRetrying(true);
                    invalidateAgentInventory();
                  }}
                >
                  Retry
                </Button>
              </span>
            ))}
          {askPaused && (
            <span className="chip">
              <span>Reconnect {askCluster} to send a question</span>
            </span>
          )}
          {reading > 0 && (
            <span className="chip">
              <span>Reading {reading === 1 ? "an image" : `${reading} images`}…</span>
            </span>
          )}
        </>
      }
      live={dockLive}
    >
      {children}
    </ConsoleDock>
  );
}
