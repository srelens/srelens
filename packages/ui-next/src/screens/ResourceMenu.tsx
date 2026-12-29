import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  copyKubectlCommand,
  cordonNode,
  cronjobSetSuspend,
  cronjobTriggerNow,
  debugPod,
  defaultContainer,
  deleteResource,
  describeError,
  drainNode,
  evictPod,
  execCandidates,
  getObject,
  isTauri,
  notify,
  podContainerChoices,
  rolloutRestart,
  rolloutUndo,
  scaleResource,
  toKubectl,
  type ContainerChoice,
  type KubectlInput,
} from "@srelens/core";
import { Combobox, ConfirmDialog, Field, KubectlPreview, Select, TextInput, type ContextMenuItem } from "@srelens/ui-kit";
import { ClusterMovedAlert, useClusterGate } from "../lib/clusterMoved";
import { deleteTarget } from "../lib/crdGvk";
import { detailRoute, editRoute } from "../lib/detailRoute";
import { FailureLine } from "../lib/errorCopy";
import { Icons } from "../lib/icons";
import { ROW_ACTION_LABEL } from "../lib/kinds/rowActions";
import type { KindActions, ListRow } from "../lib/kinds/types";
import { onSessionSettled, startLocalSession, startPodSession } from "../lib/sessions";
import { openTab } from "../lib/tabsStore";
import { accessRoute } from "../lib/accessRoute";
import { openOnNamedCluster } from "../lib/openCluster";
import { isContextPaused, useDismissOnPause } from "../lib/pausedContext";
import { protectionFor } from "../lib/protection";
import { useProtectedConfirm } from "../lib/protectedConfirm";
import { NewForwardDialog } from "./forwards/NewForwardDialog";
import { logsRoute } from "./Logs";
import { RevisionPicker } from "./RevisionPicker";

export interface UseRowMenuArgs {
  /** The kubeconfig context name — what every core action call is scoped to. */
  context: string;
  /** The Kubernetes kind this list is showing, e.g. "Pod", "CronJob". */
  kind: string;
  actions: KindActions;
  /** The API group, for a custom kind only — see `KindDescriptor.group`. Edit
   *  carries it, so a CRD that reuses a built-in kind's name opens ITS object. */
  group?: string;
  /**
   * A write this menu made has changed the subject: whoever is showing it
   * should read it again.
   *
   * For the detail pane, whose object is read once and whose Suspend/Resume
   * and Cordon/Uncordon entries are labelled from it — after a cordon it went
   * on offering Cordon. A list does not pass this: it polls or watches, and
   * shows the change on its own.
   *
   * Not called for Delete. There is nothing left to read, and re-reading would
   * swap the pane the reader deleted from for a "not found".
   */
  onChanged?: () => void;
}

/** Small, and has a shell — the image classic and `k8s.createNodeDebugPod` start from. */
const DEBUG_IMAGE = "busybox";

/** What a picked entry is waiting to do, once the confirm is taken. */
type Ask =
  | { type: "delete"; row: ListRow }
  | { type: "scale"; row: ListRow }
  | { type: "restart"; row: ListRow }
  /** A Deployment, back to a revision chosen in the dialog (#389). */
  | { type: "rollback"; row: ListRow }
  | { type: "evict"; row: ListRow }
  /** `targets`: the running containers whose processes the new one could share. */
  | { type: "debug"; row: ListRow; targets: string[] }
  /** `suspend: true` sets the CronJob suspended; `false` resumes it. */
  | { type: "suspend"; row: ListRow; suspend: boolean }
  /** `unschedulable: true` cordons the node; `false` uncordons it (#820). */
  | { type: "cordon"; row: ListRow; unschedulable: boolean }
  | { type: "drain"; row: ListRow }
  /** Run now — asked only on a protected cluster; elsewhere it is one click (#101). */
  | { type: "trigger"; row: ListRow };

/**
 * An {@link Ask}, plus the cluster it was asked ON.
 *
 * **The context is captured when the entry is picked and never re-read.**
 * Since #357 a dialog covers only its own tab, so the cluster rail is live
 * behind this one and `setActiveCluster` switches the active cluster in place,
 * globally — no screen carries `key={name}`, so nothing here remounts and
 * `pending` survives the switch intact. Reading the `context` prop inside
 * `confirm` therefore meant a Delete opened on production's `checkout` ran
 * against whichever cluster the reader had moved to, while the dialog on
 * screen still named production's row. Two clicks, and staging's Deployment
 * is gone.
 *
 * The row, its namespace and the kubectl line beside it are all that cluster's;
 * this is the field that keeps them together. See `lib/clusterMoved`.
 */
type Pending = Ask & { context: string };

/**
 * The word on the confirm's own button, for the acknowledgement the cluster
 * gate asks for. Taken from the pick rather than restated, so "Yes, still
 * resume on prod-eu." can never read as "suspend".
 */
function verbOf(pending: Pending | null): string {
  if (!pending) return "act";
  if (pending.type === "suspend") return pending.suspend ? "suspend" : "resume";
  if (pending.type === "cordon") return pending.unschedulable ? "cordon" : "uncordon";
  if (pending.type === "rollback") return "roll back";
  if (pending.type === "trigger") return "run";
  if (pending.type === "debug") return "attach";
  return pending.type;
}

/** `CronJobSummary` carries `suspended`; a bare `ListRow` doesn't promise it. */
function isSuspended(row: ListRow): boolean {
  const value = (row as { suspended?: unknown }).suspended;
  return typeof value === "boolean" && value;
}

/** `NodeSummary` carries `unschedulable`; a bare `ListRow` doesn't promise it. */
function isCordoned(row: ListRow): boolean {
  const value = (row as { unschedulable?: unknown }).unschedulable;
  return typeof value === "boolean" && value;
}

/**
 * Whether a node action runs as its kubectl command in a local terminal,
 * where the reader watches it, rather than as a call that answers once with a
 * toast (#820).
 *
 * The desktop only, and for the reason `NewSessionMenu` gives: the local PTY
 * is the one command the web surface denies outright, because there the shell
 * would be srelens's own process on the server. The browser keeps the call —
 * the same `k8s.cordonNode`/`k8s.drainNode` Overview's node rows make.
 *
 * And not on Windows, which keeps the call too. The host runs the command
 * under `/bin/sh`, which a Windows desktop does not have, and `toKubectl`
 * writes it there in cmd/PowerShell quoting that `sh` would not read anyway. A
 * confirmed drain that cannot start is worse than one that reports in a toast.
 *
 * And not on a protected cluster (#101). The terminal is a shell on that
 * cluster that nothing after this confirm guards; the call is exactly the one
 * write the typed name agreed to.
 */
function runsInTerminal(context: string): boolean {
  if (protectionFor(context)) return false;
  return isTauri() && !(typeof navigator !== "undefined" && navigator.userAgent.includes("Windows"));
}

/** The kubectl verb a node action is. */
function nodeVerb(pending: Extract<Pending, { type: "cordon" | "drain" }>): "cordon" | "uncordon" | "drain" {
  if (pending.type === "drain") return "drain";
  return pending.unschedulable ? "cordon" : "uncordon";
}

/** The word on a node action's entry, its dialog and its terminal session. */
function nodeLabel(pending: Extract<Pending, { type: "cordon" | "drain" }>): string {
  return ROW_ACTION_LABEL[nodeVerb(pending)];
}

/**
 * The row `Port forward` was picked on, plus the cluster it was picked ON.
 *
 * Pinned for exactly the reason {@link Pending} spells out, and it is the same
 * hazard with a different ending: §A.4's dialog reads its context to list
 * namespaces, to write the equivalent command and to hand to
 * `startPortForward`. Handed the LIVE prop, a forward opened on production's
 * `checkout` and confirmed after a rail switch opened a tunnel to staging's
 * same-named workload — on the reader's own loopback, under a dialog still
 * naming production's row. Nothing is deleted; something is exposed.
 */
interface Forwarding {
  row: ListRow;
  context: string;
}

/** What `Open shell` is waiting on, once the pod turned out to run more than
 *  one container worth asking about, or to be on a protected cluster (#101).
 *  See {@link startShell}. */
interface ShellPick {
  row: ListRow;
  namespace: string;
  choices: ContainerChoice[];
  container: string;
  /**
   * The cluster the pod was picked on, captured BEFORE the read that opens
   * this — the exact case Helm's own fix (7e50ea0) singles out. `getObject` is
   * a round trip, and the rail can move while it is in flight, so a dialog
   * that pinned the context at mount would already be showing one cluster's
   * container names over another cluster's pod.
   */
  context: string;
}

/**
 * Nothing mints `/resources/<name>/logs|shell|forward` from this menu any
 * more — the last of the three, `shell`, is repointed by {@link startShell}
 * below. The shape survives only in `routes.ts`, so a tab a previous session
 * persisted can still name itself in the strip; a fresh pick never reaches it.
 * Logs mints {@link logsRoute}; Port forward opens §A.4's dialog on the row
 * itself, through the same `dialog` slot every write action here uses.
 */

/**
 * The row menu and the one dialog every write action in it shares.
 *
 * One hook rather than two exports: the items close over the row that was
 * picked, the dialog renders wherever the caller puts it (outside the table,
 * so it isn't clipped by a scrolling body), and a caller wiring only one of
 * the two would get a menu that opens nothing or a dialog nothing opens.
 *
 * Every destructive pick — Scale, Restart rollout, Evict, Delete — sets
 * `pending` rather than acting; only `onConfirm` calls core. That is what
 * makes "no write happens without a confirm" true by construction rather than
 * by every call site remembering to check. Suspend/Resume also goes through
 * `pending` (it is a real write with a kubectl equivalent) but is never
 * `danger`, and Run now skips `pending` — it is a call, not a mutation of
 * anything already running — except on a protected cluster, where it asks
 * for the cluster's name like every other write here (#101).
 */
export function useRowMenu({ context, kind, actions, group, onChanged }: UseRowMenuArgs): {
  items: (row: ListRow) => ContextMenuItem[];
  dialog: ReactNode;
} {
  // The latest `onChanged`, for the terminal sessions below to call long
  // after the render that started them.
  const changed = useRef(onChanged);
  changed.current = onChanged;
  /**
   * The terminal sessions this menu started node actions in, and is listening
   * to. A command in a shell reports no completion; the session's output going
   * quiet is when its effect can be read back, so `onChanged` is called on
   * each one (see `onSessionSettled`). Released when this menu unmounts — the
   * session itself is the store's and carries on.
   */
  const listening = useRef<(() => void)[]>([]);
  useEffect(
    () => () => {
      for (const release of listening.current) release();
      listening.current = [];
    },
    [],
  );
  const [pending, setPending] = useState<Pending | null>(null);
  /**
   * The row whose `Port forward` was picked, if any.
   *
   * A slot of its own rather than a `Pending` variant: every member of that
   * union is a question with a confirm behind it, and §A.4's dialog IS the
   * confirm — it has its own fields, its own equivalent command and its own
   * error line, none of which `PendingDialog` has a shape for.
   */
  const [forwarding, setForwarding] = useState<Forwarding | null>(null);
  /**
   * The pod `Open shell` was picked on, waiting on which container to attach
   * to — set only when {@link startShell} found more than one candidate worth
   * asking about, or the cluster is protected. A one-container pod starts
   * straight away, except on a protected cluster, where it asks for the typed
   * name here (#101). A slot of its own for the same reason `forwarding` has
   * one: this is a question with its own fields, not a `Pending` variant.
   */
  const [shellPick, setShellPick] = useState<ShellPick | null>(null);
  /**
   * On a protected cluster, its name before a shell opens there (#101) —
   * asked in the container picker, which then opens for a one-container pod
   * too. The hook rather than the whole gate: this picker states a moved rail
   * and asks no tick for it (see `shellMoved` below). Its state lives here, in
   * the hook, so `startShell` resets it for each new question.
   */
  const shellConfirm = useProtectedConfirm(shellPick?.context ?? null);
  const [shellError, setShellError] = useState("");
  const targetPaused = useDismissOnPause(pending?.context ?? forwarding?.context ?? shellPick?.context, () => {
    setPending(null);
    setForwarding(null);
    setShellPick(null);
  });
  const [shellBusy, setShellBusy] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [replicas, setReplicas] = useState("");
  /** The revision a rollback goes back to — `RevisionPicker` starts it on the
   *  one before current once the revisions are read; empty until then. */
  const [revision, setRevision] = useState("");
  /** The debug container's image, and the container it shares processes with ("" for none). */
  const [debugImage, setDebugImage] = useState(DEBUG_IMAGE);
  const [debugTarget, setDebugTarget] = useState("");

  /**
   * The divergence banner, its acknowledgement and the refusal behind it.
   *
   * `pending.context` is what this dialog runs against; `context` is what the
   * reader has in FOCUS, which is the only thing a rail switch may change.
   * The verb is the button's own word, so the tick reads as the thing that is
   * about to happen rather than as a generic assent.
   */
  const gate = useClusterGate({
    pinned: pending?.context ?? null,
    live: context,
    verb: verbOf(pending),
  });
  /**
   * The same, for §A.4's forward dialog — see {@link Forwarding}.
   *
   * A gate rather than the bare banner `shellPick` gets: opening a shell
   * writes nothing and lands in a terminal captioned with its own cluster,
   * while starting a forward exposes a port and then says it is up. The verb
   * is fixed, because this dialog's button does one thing.
   */
  const forwardGate = useClusterGate({
    pinned: forwarding?.context ?? null,
    live: context,
    verb: "forward",
  });
  /** The same, for the container picker — see {@link ShellPick.context}. */
  const shellMoved = shellPick !== null && shellPick.context !== context;

  /** `on` is for an entry that read the cluster first — see {@link startDebug}. */
  function open(next: Ask, on: string = context) {
    setError("");
    gate.reset();
    if (next.type === "scale") setReplicas("");
    if (next.type === "rollback") setRevision("");
    // The cluster the reader picked this ON, read once, here. Everything the
    // confirm does below belongs to it.
    setPending({ ...next, context: on });
  }

  function close() {
    setPending(null);
    setError("");
    gate.reset();
  }

  async function runNow(row: ListRow) {
    const out = await cronjobTriggerNow(context, row.namespace ?? "", row.name);
    if (out.error) {
      // The same shape core's own `reportActionError` gives classic's toasts:
      // a toast is read once, in passing, and a Rust struct in one is noise
      // nobody can act on before it fades.
      notify.error(`Failed to run ${row.name}`, describeError(out.error).detail);
      return;
    }
    notify.success(`Triggered ${row.name}`, out.jobName ? `Created job ${out.jobName}` : undefined);
  }

  /**
   * `Open shell` was picked. Starts a session in `sessions.ts` and opens
   * `/terminals` on it, rather than minting `/resources/<name>/shell` — a
   * route no screen renders, the exact dead end Follow logs and Port forward
   * shipped with first (#346, #349). The store is module-level, so unlike
   * `logsRoute` this needs no route of its own to carry the subject through:
   * starting the session here is enough for the terminals screen to find it.
   *
   * Which container to attach to is looked up fresh, off the live pod, rather
   * than guessed from the row: a list row carries no container names (only a
   * comma-joined image string and a ready count), and `kubectl exec` with no
   * `-c` lands on the manifest's FIRST container — often a sidecar with no
   * shell at all — not the one the reader meant. A pod with exactly one
   * candidate starts right away, unless its cluster is protected, which asks
   * for the typed name first (#101); a pod with more than one is asked, because
   * landing in the wrong container silently is worse than one extra click.
   */
  async function startShell(row: ListRow) {
    const namespace = row.namespace ?? "";
    // Pinned before the read, not after it: the rail can move while
    // `getObject` is in flight, and a shell opened on one cluster's container
    // list must not attach to another cluster's pod of the same name.
    const target = context;
    if (isContextPaused(target)) return;
    const result = await getObject(target, kind, namespace || null, row.name);
    if (isContextPaused(target)) return;
    if (result.error || !result.object) {
      notify.error(`Couldn't open a shell in ${row.name}`, describeError(result.error ?? "Pod not found").detail);
      return;
    }
    const choices = execCandidates(podContainerChoices(result.object));
    if (choices.length === 0) {
      notify.error(`Couldn't open a shell in ${row.name}`, "No running container to attach to.");
      return;
    }
    if (choices.length > 1 || protectionFor(target)) {
      shellConfirm.reset();
      setShellError("");
      setShellPick({
        row,
        namespace,
        choices,
        container: defaultContainer(result.object, choices) ?? choices[0].name,
        context: target,
      });
      return;
    }
    await launchShell(row, namespace, choices[0].name, target);
  }

  /**
   * `Debug container` was picked. The pod is read first, for the containers
   * that are running: one that has stopped has no processes to share, and
   * naming it would leave the new container unable to start. An earlier debug
   * container is left out: Kubernetes takes none as a target.
   */
  async function startDebug(row: ListRow) {
    // Pinned before the read, as in `startShell`.
    const target = context;
    if (isContextPaused(target)) return;
    const result = await getObject(target, kind, row.namespace || null, row.name);
    if (isContextPaused(target)) return;
    if (result.error || !result.object) {
      notify.error(`Couldn't debug ${row.name}`, describeError(result.error ?? "Pod not found").detail);
      return;
    }
    const running = podContainerChoices(result.object).filter((c) => c.kind !== "ephemeral" && c.running);
    setDebugImage(DEBUG_IMAGE);
    setDebugTarget(running.length ? defaultContainer(result.object, running) ?? "" : "");
    open({ type: "debug", row, targets: running.map((c) => c.name) }, target);
  }

  /** Starts the session and opens the screen that shows it. Two separate
   *  effects — a session that failed to open is still a `closed` row on
   *  `/terminals`, worth showing rather than hiding behind a tab that never
   *  opens. */
  async function launchShell(row: ListRow, namespace: string, container: string, target: string) {
    if (isContextPaused(target)) return;
    await startPodSession({ context: target, namespace, pod: row.name, container });
    openTab("/terminals", { clusterName: target });
  }

  async function confirmShell() {
    if (!shellPick) return;
    if (shellConfirm.refusal) {
      setShellError(shellConfirm.refusal);
      return;
    }
    setShellBusy(true);
    await launchShell(shellPick.row, shellPick.namespace, shellPick.container, shellPick.context);
    setShellBusy(false);
    setShellPick(null);
  }

  async function confirm() {
    if (!pending || isContextPaused(pending.context)) return;
    const { row, context: target } = pending;
    const ns = row.namespace ?? "";

    // Asked before anything else: it is the only question on screen whose
    // answer changes what every other name in the dialog refers to. The write
    // still goes to `target` either way — this re-arms the confirmation, it
    // does not retarget it.
    if (gate.refusal) {
      setError(gate.refusal);
      return;
    }

    if (pending.type === "scale") {
      const n = Number(replicas);
      if (replicas.trim() === "" || !Number.isInteger(n) || n < 0) {
        setError("Enter a non-negative replica count.");
        return;
      }
    }
    // Nothing chosen: the revisions are still being read, could not be, or
    // there is no earlier one. Each of those says so in the dialog already.
    if (pending.type === "rollback" && revision === "") {
      setError("Choose an earlier revision to roll back to.");
      return;
    }

    if (pending.type === "debug" && debugImage.trim() === "") {
      setError("Enter an image.");
      return;
    }

    setBusy(true);
    setError("");

    // A node action on the desktop: the confirm was the gate, and what it let
    // through is the command the dialog printed, run in a local terminal
    // scoped to `target` so the reader watches each eviction, each
    // disruption-budget retry and the refusal, if there is one, as it happens
    // (#820). `scoped` because that shell's kubeconfig holds the one cluster
    // and may not hold it under the app's name for it — see `KubectlInput`.
    //
    // Started, then shown, as `launchShell` does and for its reason: a shell
    // that could not be opened is a `closed` row on `/terminals` saying why,
    // which is worth landing on rather than hiding behind a dialog.
    if ((pending.type === "cordon" || pending.type === "drain") && runsInTerminal(target)) {
      const session = await startLocalSession({
        context: target,
        title: `${nodeLabel(pending)} ${row.name}`,
        command: toKubectl({ action: nodeVerb(pending), kind, name: row.name, context: target, scoped: true }),
      });
      listening.current.push(onSessionSettled(session, () => changed.current?.()));
      setBusy(false);
      close();
      openTab("/terminals", { clusterName: target });
      return;
    }

    const result = await (async () => {
      switch (pending.type) {
        // Every one of these takes `target` — the cluster the entry was picked
        // on — and never the live `context` prop. See {@link Pending}.
        case "delete": {
          const { crd, error } = await deleteTarget(target, kind, group);
          return error ? { error } : deleteResource(target, kind, row.namespace ?? null, row.name, undefined, crd);
        }
        case "scale":
          return scaleResource(target, kind, ns, row.name, Number(replicas));
        case "restart":
          return rolloutRestart(target, kind, ns, row.name);
        case "rollback":
          return rolloutUndo(target, ns, row.name, Number(revision));
        case "evict":
          return evictPod(target, ns, row.name);
        case "debug":
          return debugPod(target, ns, row.name, debugImage.trim(), debugTarget || null);
        case "suspend":
          return cronjobSetSuspend(target, ns, row.name, pending.suspend);
        case "cordon":
          return cordonNode(target, row.name, pending.unschedulable);
        case "drain":
          return drainNode(target, row.name);
        case "trigger":
          return cronjobTriggerNow(target, ns, row.name);
      }
    })();
    setBusy(false);

    // A rejected or error-returning call leaves the dialog up with the
    // message in it, rather than closing as if the write had happened.
    if (result.error) {
      setError(result.error);
      return;
    }
    if (pending.type === "debug") {
      const { container } = result as { container?: string };
      close();
      onChanged?.();
      // The session waits for the image to be pulled, and says so if it is not.
      if (container) await launchShell(row, ns, container, target);
      return;
    }
    // Said, for the two node actions only: nothing on the Nodes list moves
    // until its next poll, and a drain's whole result is these two numbers.
    if (pending.type === "drain") {
      const out = result as { evicted?: number; skipped?: number };
      notify.success(`Drained ${row.name}`, `${out.evicted ?? 0} evicted, ${out.skipped ?? 0} skipped`);
    } else if (pending.type === "cordon") {
      notify.success(`${pending.unschedulable ? "Cordoned" : "Uncordoned"} ${row.name}`);
    } else if (pending.type === "trigger") {
      // The same words the one-click path says (`runNow`): which Job it made.
      const out = result as { jobName?: string };
      notify.success(`Triggered ${row.name}`, out.jobName ? `Created job ${out.jobName}` : undefined);
    }
    close();
    if (pending.type !== "delete") onChanged?.();
  }

  function items(row: ListRow): ContextMenuItem[] {
    const ns = row.namespace ?? "";
    const kubectlBase: Omit<KubectlInput, "action"> = { kind, name: row.name, namespace: ns || null, context };

    const list: ContextMenuItem[] = [
      {
        label: ROW_ACTION_LABEL.openTab,
        onPick: () =>
          openTab(detailRoute(kind, row.namespace ?? null, row.name, { cluster: context, group }), {
            clusterName: context,
          }),
      },
    ];
    if (actions.logs) {
      list.push({
        label: ROW_ACTION_LABEL.logs,
        icon: Icons.logs,
        // The Logs screen follows the rail: from a detail tab pinned to
        // another cluster, that cluster comes into focus first (#834).
        onPick: () => openOnNamedCluster(context, logsRoute(kind, ns, row.name)),
      });
    }
    if (actions.shell) {
      list.push({ label: ROW_ACTION_LABEL.shell, icon: Icons.terminal, onPick: () => void startShell(row) });
    }
    if (actions.forward) {
      list.push({
        label: ROW_ACTION_LABEL.forward,
        icon: Icons.portforwards,
        // Opens §A.4's dialog on this row rather than minting
        // `/resources/<name>/forward`, which no screen is registered for and
        // which therefore rendered a Placeholder — the menu offering a way in
        // to a dead end. The same mistake Follow logs shipped with (#346).
        onPick: () => {
          forwardGate.reset();
          // The cluster the reader picked this ON, read once, here — the same
          // rule `open` follows for every confirm. See {@link Forwarding}.
          setForwarding({ row, context });
        },
      });
    }
    if (actions.access) {
      list.push({
        label: ROW_ACTION_LABEL.access,
        icon: Icons.access,
        // Like the logs: the explorer follows the rail.
        onPick: () => openOnNamedCluster(context, accessRoute(ns, row.name)),
      });
    }
    list.push({
      label: ROW_ACTION_LABEL.edit,
      icon: Icons.edit,
      // `editRoute`, not `/edit/<name>`: the route IS the resource's identity
      // under `openTab`'s dedupe, so a name alone collapsed `default/api` and
      // `staging/api` — and a Pod `api` and a Deployment `api` — onto one tab,
      // and the second pick focused the first resource. See {@link editRoute}.
      // The CLUSTER is in it too, because the editor pins the cluster it was
      // opened on, and a pinned editor for another cluster's same-named
      // resource must not be the tab this pick lands on.
      onPick: () =>
        openTab(editRoute(kind, row.namespace ?? null, row.name, { cluster: context, group }), {
          clusterName: context,
        }),
    });
    // After Edit, so the detail pane's four header buttons stay the four they were.
    if (actions.shell) {
      list.push({ label: ROW_ACTION_LABEL.debug, icon: Icons.debug, onPick: () => void startDebug(row) });
    }
    list.push({
      label: ROW_ACTION_LABEL.copy,
      icon: Icons.copy,
      confirmLabel: "Copied",
      // No `void`: the boolean is what tells the bar whether to say "Copied".
      onPick: () => copyKubectlCommand(toKubectl({ ...kubectlBase, action: "get", output: "yaml" })),
    });

    if (actions.suspend) {
      const suspended = isSuspended(row);
      list.push({
        label: suspended ? ROW_ACTION_LABEL.resume : ROW_ACTION_LABEL.suspend,
        icon: suspended ? Icons.play : Icons.pause,
        onPick: () => open({ type: "suspend", row, suspend: !suspended }),
      });
    }
    if (actions.trigger) {
      list.push({
        label: ROW_ACTION_LABEL.trigger,
        onPick: () => {
          if (protectionFor(context)) open({ type: "trigger", row });
          else void runNow(row);
        },
      });
    }
    if (actions.cordon) {
      // A cordoned node is offered the other direction rather than the same
      // action again, and under the same glyph: it is one switch, and the
      // label is what says which way it is being thrown. Not `danger` — it
      // moves no pod and the entry beside it undoes it.
      const cordoned = isCordoned(row);
      list.push({
        label: cordoned ? ROW_ACTION_LABEL.uncordon : ROW_ACTION_LABEL.cordon,
        icon: Icons.cordon,
        onPick: () => open({ type: "cordon", row, unschedulable: !cordoned }),
      });
    }

    // The destructive group. Every entry in it sets `danger` — shipping only
    // Delete as danger was a real bug caught on the tab menu (#335); the same
    // review finding applies here, in a second menu.
    const destructive: ContextMenuItem[] = [];
    if (actions.scale) {
      destructive.push({ label: ROW_ACTION_LABEL.scale, icon: Icons.scale, danger: true, onPick: () => open({ type: "scale", row }) });
    }
    if (actions.restart) {
      destructive.push({
        label: ROW_ACTION_LABEL.restart,
        icon: Icons.restart,
        danger: true,
        onPick: () => open({ type: "restart", row }),
      });
    }
    if (actions.rollback) {
      destructive.push({
        label: ROW_ACTION_LABEL.rollback,
        icon: Icons.rollback,
        danger: true,
        onPick: () => open({ type: "rollback", row }),
      });
    }
    if (actions.evict) {
      destructive.push({ label: ROW_ACTION_LABEL.evict, icon: Icons.evict, danger: true, onPick: () => open({ type: "evict", row }) });
    }
    if (actions.drain) {
      destructive.push({ label: ROW_ACTION_LABEL.drain, icon: Icons.drain, danger: true, onPick: () => open({ type: "drain", row }) });
    }
    destructive.push({ label: ROW_ACTION_LABEL.delete, icon: Icons.trash, danger: true, onPick: () => open({ type: "delete", row }) });
    if (destructive.length) list.push({ kind: "sep" }, ...destructive);

    return list;
  }

  const dialog = targetPaused ? null : pending ? (
    <PendingDialog
      pending={pending}
      kind={kind}
      group={group}
      // Captured, not current. The kubectl line under the message names the
      // cluster the write will actually reach, which is the same one the alert
      // above it names.
      context={pending.context}
      moved={gate.alert}
      busy={busy}
      error={error}
      inTerminal={runsInTerminal(pending.context)}
      replicas={replicas}
      onReplicasChange={setReplicas}
      revision={revision}
      onRevisionChange={setRevision}
      debugImage={debugImage}
      onDebugImageChange={setDebugImage}
      debugTarget={debugTarget}
      onDebugTargetChange={setDebugTarget}
      onConfirm={() => void confirm()}
      onCancel={close}
    />
  ) : forwarding ? (
    // The row's own kind and identity, prefilled. A list row knows no ports,
    // so the remote one is the reader's to name — and the dialog stays fully
    // editable either way: a prefill is a starting point.
    <NewForwardDialog
      // Captured, not current: the namespace list, the equivalent command and
      // the forward itself all belong to the cluster the row was picked on.
      context={forwarding.context}
      namespace={forwarding.row.namespace}
      target={{ kind, name: forwarding.row.name }}
      moved={forwardGate.alert}
      refusal={forwardGate.refusal}
      onClose={() => {
        setForwarding(null);
        forwardGate.reset();
      }}
    />
  ) : shellPick ? (
    <ConfirmDialog
      title="Open shell"
      confirmLabel="Open"
      busy={shellBusy}
      onConfirm={() => void confirmShell()}
      onCancel={() => setShellPick(null)}
      message={
        <>
          {/* Stated, and nothing more: opening a shell writes nothing, and the
              terminal it opens is labelled with the cluster it is on. What was
              silently wrong before is which cluster's pod it attached to, and
              pinning `shellPick.context` is what fixes that. */}
          {shellMoved && (
            <ClusterMovedAlert pinned={shellPick.context} live={context}>
              {` Cancel and open a shell again from ${context} to attach there.`}
            </ClusterMovedAlert>
          )}
          {shellConfirm.field}
          {shellPick.choices.length > 1 ? (
            <>
              <p style={{ marginTop: 0 }}>
                <code>{shellPick.row.name}</code> runs more than one container — which one?
              </p>
              <Select
                value={shellPick.container}
                onValueChange={(container) => setShellPick((prev) => (prev ? { ...prev, container } : prev))}
                options={shellPick.choices.map((c) => ({ value: c.name, label: c.name }))}
                aria-label="Container"
              />
            </>
          ) : (
            <p style={{ marginTop: 0 }}>
              Open a shell in <code>{shellPick.row.name}</code>?
            </p>
          )}
          {shellError && <FailureLine error={shellError} className="text-sev" />}
        </>
      }
    />
  ) : null;

  return { items, dialog };
}

// `suspend` and `cordon` aren't here: their titles depend on direction
// (Suspend vs. Resume, Cordon vs. Uncordon), decided per-instance in
// `PendingDialog` rather than by a fixed lookup.
const TITLES: Record<Exclude<Pending["type"], "suspend" | "cordon">, (kind: string) => string> = {
  delete: (kind) => `Delete ${kind}?`,
  scale: (kind) => `Scale ${kind}`,
  restart: (kind) => `Restart ${kind}`,
  rollback: (kind) => `Roll back ${kind}`,
  evict: () => "Evict pod?",
  debug: () => "Attach a debug container?",
  drain: () => "Drain node?",
  trigger: (kind) => `Run ${kind} now?`,
};

function messageFor(pending: Pending): ReactNode {
  const { row } = pending;
  const where = row.namespace ? (
    <>
      {" "}
      in <code>{row.namespace}</code>
    </>
  ) : null;
  switch (pending.type) {
    case "delete":
      return (
        <>
          Delete <code>{row.name}</code>
          {where}? This cannot be undone.
        </>
      );
    case "scale":
      return (
        <>
          Set the replica count for <code>{row.name}</code>
          {where}.
        </>
      );
    case "restart":
      return (
        <>
          Trigger a rolling restart of <code>{row.name}</code>
          {where}? This reschedules all of its pods.
        </>
      );
    case "rollback":
      return (
        <>
          Roll <code>{row.name}</code>
          {where} back to an earlier revision? Its pods are replaced with that revision&apos;s.
        </>
      );
    case "evict":
      return (
        <>
          Gracefully evict <code>{row.name}</code>
          {where} (respects disruption budgets)?
        </>
      );
    case "debug":
      return (
        <>
          Add a container with your own tools to <code>{row.name}</code>
          {where} and open a shell in it. The pod keeps running. The container cannot be removed: it
          stays until the pod is replaced.
        </>
      );
    case "suspend":
      return (
        <>
          {pending.suspend ? "Suspend" : "Resume"} <code>{row.name}</code>
          {where}?{" "}
          {pending.suspend
            ? "Scheduled runs will be paused; already-running jobs are unaffected."
            : "Scheduled runs will resume."}
        </>
      );
    // Overview's own words for the same three questions, so a node is asked
    // about the same way from either screen.
    case "cordon":
      return pending.unschedulable ? (
        <>
          Cordon <code>{row.name}</code>? No new pods will be scheduled to it; the pods already running
          there stay.
        </>
      ) : (
        <>
          Uncordon <code>{row.name}</code>? It becomes schedulable again.
        </>
      );
    case "drain":
      return (
        <>
          Drain <code>{row.name}</code>? This evicts every pod on the node and stops new ones being
          scheduled to it.
        </>
      );
    case "trigger":
      return (
        <>
          Run <code>{row.name}</code>
          {where} now? This creates a Job from its template, outside the schedule.
        </>
      );
  }
}

function kubectlFor(
  pending: Pending,
  kind: string,
  context: string,
  replicas: string,
  revision: string,
  debugImage: string,
  debugTarget: string,
): { command?: string; note?: string } {
  const { row } = pending;
  const namespace = row.namespace ?? null;
  switch (pending.type) {
    case "delete":
      return { command: toKubectl({ action: "delete", kind, name: row.name, namespace, context }) };
    case "restart":
      return { command: toKubectl({ action: "rollout-restart", kind, name: row.name, namespace, context }) };
    case "rollback":
      // No line until a revision is chosen: `--to-revision=` with nothing
      // after it is not a command anyone could check.
      if (revision === "") return {};
      return {
        command: toKubectl({ action: "rollout-undo", kind, name: row.name, namespace, context, revision: Number(revision) }),
      };
    case "evict":
      return {
        note: "No single-line kubectl equivalent — eviction uses the pod's /eviction subresource, which respects PodDisruptionBudgets (a plain delete does not).",
      };
    case "debug":
      if (debugImage.trim() === "") return {};
      return {
        command: toKubectl({
          action: "debug",
          kind,
          name: row.name,
          namespace,
          context,
          image: debugImage.trim(),
          target: debugTarget || undefined,
        }),
      };
    case "suspend":
      return {
        command: toKubectl({
          action: pending.suspend ? "cronjob-suspend" : "cronjob-resume",
          kind,
          name: row.name,
          namespace,
          context,
        }),
      };
    case "scale": {
      const n = Number(replicas);
      if (replicas.trim() === "" || !Number.isInteger(n) || n < 0) return {};
      return { command: toKubectl({ action: "scale", kind, name: row.name, namespace, context, replicas: n }) };
    }
    // With `--context`, unlike the line the confirm types into the terminal:
    // this one is for reading and for copying, and a copied command with no
    // context runs against whatever the reader's own shell points at.
    case "cordon":
    case "drain":
      return { command: toKubectl({ action: nodeVerb(pending), kind, name: row.name, namespace, context }) };
    case "trigger":
      return { command: toKubectl({ action: "cronjob-trigger", kind, name: row.name, namespace, context }) };
  }
}

function PendingDialog({
  pending,
  kind,
  group,
  context,
  moved,
  busy,
  error,
  inTerminal,
  replicas,
  onReplicasChange,
  revision,
  onRevisionChange,
  debugImage,
  onDebugImageChange,
  debugTarget,
  onDebugTargetChange,
  onConfirm,
  onCancel,
}: {
  pending: Pending;
  kind: string;
  /** A custom kind's API group — see `UseRowMenuArgs.group`. */
  group?: string;
  /** The cluster this runs against — `pending.context`, never the live prop. */
  context: string;
  /** The cluster-moved banner and its tick, or `null` when the rail has not moved. */
  moved: ReactNode;
  busy: boolean;
  error: string;
  /** Whether a node action will run in a local terminal — see `runsInTerminal`. */
  inTerminal: boolean;
  replicas: string;
  onReplicasChange: (value: string) => void;
  revision: string;
  onRevisionChange: (value: string) => void;
  debugImage: string;
  onDebugImageChange: (value: string) => void;
  debugTarget: string;
  onDebugTargetChange: (value: string) => void;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const title =
    pending.type === "suspend"
      ? pending.suspend
        ? "Suspend CronJob"
        : "Resume CronJob"
      : pending.type === "cordon"
        ? `${nodeLabel(pending)} node?`
        : TITLES[pending.type](kind);
  const confirmLabel =
    pending.type === "cordon" || pending.type === "drain"
      ? nodeLabel(pending)
      : pending.type === "delete"
      ? "Delete"
      : pending.type === "scale"
        ? "Scale"
        : pending.type === "restart"
          ? "Restart"
          : pending.type === "rollback"
            ? "Roll back"
            : pending.type === "evict"
              ? "Evict"
              : pending.type === "debug"
                ? "Attach and open shell"
                : pending.type === "trigger"
                  ? "Run now"
                  : pending.suspend
                  ? "Suspend"
                  : "Resume";
  // A custom kind qualified by its group: the only spelling kubectl cannot
  // resolve to a built-in of the same name.
  const { command, note } = kubectlFor(pending, group ? `${kind}.${group}` : kind, context, replicas, revision, debugImage, debugTarget);

  return (
    <ConfirmDialog
      title={title}
      // Suspend/resume is a write with no danger styling (R-4 of the CronJob
      // ruling), and so is cordon/uncordon: it moves no pod, and the entry
      // beside it undoes it. Every other entry that reaches this dialog is
      // destructive.
      // Nor is Run now (#101): it starts one Job and stops nothing. Nor a debug
      // container: it stops nothing either, and the message says it stays.
      danger={pending.type !== "suspend" && pending.type !== "cordon" && pending.type !== "trigger" && pending.type !== "debug"}
      busy={busy}
      confirmLabel={confirmLabel}
      onConfirm={onConfirm}
      onCancel={onCancel}
      message={
        <>
          {/* First, above the row's own name: it changes what that name refers
              to, and it is the only thing here the reader does not already
              know. */}
          {moved}
          <p style={{ marginTop: 0 }}>{messageFor(pending)}</p>
          {pending.type === "scale" && (
            <TextInput
              value={replicas}
              onValueChange={onReplicasChange}
              placeholder="replicas"
              aria-label="Replica count"
              invalid={Boolean(error)}
              autoFocus
            />
          )}
          {pending.type === "rollback" && (
            <RevisionPicker
              context={context}
              namespace={pending.row.namespace ?? ""}
              name={pending.row.name}
              value={revision}
              onChange={onRevisionChange}
            />
          )}
          {pending.type === "debug" && (
            <>
              <Field label="Image">
                <TextInput value={debugImage} onValueChange={onDebugImageChange} aria-label="Image" autoFocus />
              </Field>
              <Field label="See the processes of" className="mt-2">
                <Combobox
                  value={debugTarget}
                  onValueChange={onDebugTargetChange}
                  options={[{ value: "", label: "No container" }, ...pending.targets.map((name) => ({ value: name, label: name }))]}
                  ariaLabel="See the processes of"
                />
              </Field>
            </>
          )}
          <KubectlPreview command={command} note={note} onCopy={command ? () => copyKubectlCommand(command) : undefined} />
          {/* Said before the click rather than discovered after it: the
              confirm is about to move the reader to another tab, and a drain
              is worth knowing you will be able to watch. */}
          {inTerminal && (pending.type === "cordon" || pending.type === "drain") && (
            <p className="text-muted" style={{ marginBottom: 0 }}>
              Runs in a terminal scoped to <code>{context}</code>, so you can watch it.
            </p>
          )}
          {/* The dialog stays open on a refusal rather than closing as if the
              write had happened, so this line is the whole of what the reader
              is told about why. A validation message this component wrote
              itself ("Enter a non-negative replica count.") matches no
              classification and arrives exactly as written. */}
          {error && <FailureLine error={error} className="text-sev" />}
        </>
      }
    />
  );
}
