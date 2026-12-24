import { CollectionScopeNotice, NamespaceScopePicker } from "./collections/NamespaceScope";
import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import {
  ageFromTimestamp,
  getHelmRelease,
  helmStatus,
  listHelmReleasesIn,
  parseNamespaceSelection,
  plural,
  rowInSelection,
  serializeNamespaceSelection,
  type ClusterContext,
  type HelmReleaseSummary,
  type HelmRevision,
  selectsNothing,
} from "@srelens/core";
import { useNamespaceOptions } from "@srelens/core/react";
import {
  Alert,
  Button,
  FilterBar,
  LoadingState,
  RawError,
  Screen,
  StatusPill,
  Table,
  filterTableData,
  tableFilterError,
  type Column,
} from "@srelens/ui-kit";
import { useAsk } from "../console";
import { getKubeconfigFiles, useActiveContext } from "../lib/clusters";
import { FailureState, NamespaceFailuresAlert, friendly } from "../lib/errorCopy";
import {
  dismissHelmOp,
  getHelmOps,
  subscribeHelmOps,
  type HelmOpKind,
  type HelmOpRow,
} from "../lib/helmOps";
import { Icons } from "../lib/icons";
import { describe } from "../lib/routes";
import { useNamespaces, useFallbackNamespace, useSetNamespaces } from "../lib/workspace";
import { useLockState } from "../lib/tabState";
import { HelmOpDialog } from "./helm/HelmOpDialog";
import { ReleasePane, type PaneRelease } from "./helm/ReleasePane";
import {
  NamespaceErrorAlert,
  NoClusterScreen,
  StaleSelectionAlert,
  emptyTableCopy,
  useResourceTabView,
} from "./resourceShell";

/**
 * §16's header ask: the visible word, and the question actually sent.
 *
 * The question names the release the reader is looking at — §16 writes it for
 * its own fixture (`What did checkout release 119 change?`) and the shape is
 * what generalises. With nothing selected there is no release to name, so the
 * question is about the cluster instead rather than about a release the reader
 * has not chosen.
 */
const EXPLAIN_LABEL = "Explain";

/** One row of §16's release table, every cell already resolved to what it draws. */
interface ReleaseRow {
  /** Helm scopes a release name to a namespace, so both are the identity. */
  key: string;
  name: string;
  namespace: string;
  /** `ingress-nginx-4.12.0` — §16's Chart cell, which is the two fields joined. */
  chart: string;
  /** The chart's own name, for the dialog's Chart field. */
  chartName: string;
  chartVersion: string;
  revision: number;
  /** Helm's own status word, untouched. Toned by core, never by this file. */
  status: string;
  /** `9d ago`, or `—` when the backend gave no timestamp. */
  updated: string;
  /** The raw stamp, so the column sorts as time rather than as text. */
  updatedAt: string;
}

/** What the dialog is about, decided when it is opened and not before. */
interface Pending {
  kind: HelmOpKind;
  /**
   * The cluster the operation will run against, captured when the dialog was
   * asked for and never re-read.
   *
   * **Not the cluster in focus.** Since #357 a dialog covers only its own tab,
   * so the cluster rail stays live behind it and the focus can move while the
   * dialog is open — or, for upgrade and rollback, during the `getHelmRelease`
   * round trip that has to answer before the dialog can open at all. Reading
   * the focus at render time meant an operation opened on one cluster's
   * release ran against whichever cluster the reader had wandered to, with the
   * dialog quietly renaming its own target to match. `helm uninstall checkout`
   * is not recoverable, and a staging cluster with a release of the same name
   * is the ordinary shape rather than the exotic one.
   *
   * The release, namespace, values and history beside it are all that
   * cluster's; this is the field that keeps them together.
   */
  context: string;
  release: string;
  namespace: string;
  chart: string;
  chartVersion: string;
  /** The revision running now, for rollback's own arithmetic. */
  revision?: number;
  /**
   * The values the release is running, fetched before an upgrade dialog is
   * opened — see {@link HelmReleases}.
   */
  values?: string;
  /** Why those values could not be read, when they could not be. */
  valuesUnavailable?: string;
  /**
   * The release's revisions, fetched before a rollback dialog is opened.
   *
   * Only rollback carries one: it is the only mode with a target to default,
   * and the fetch is what stops §16's `Roll back to 118` opening on a blank
   * field. See {@link HelmReleases}.
   */
  history?: readonly HelmRevision[];
}

/**
 * **Every operation this cluster has failed, whatever the table is listing.**
 *
 * The status strip counts `failed` rows for the active cluster and offers to
 * open `/helm` for them, on the rule that a segment counts what the screen it
 * opens can show. Until this existed the screen could not: the pane is the
 * only view of an operation, and it is gated first on a selection and then on
 * an exact context/namespace/release match. An `Install chart` with a typo in
 * the chart name is refused by helm before any release exists, so
 * `listHelmReleases` never returns one, no row can be clicked, and the reason
 * — the only place it exists — had nowhere to be read. The strip went on
 * saying `1 helm operation failed` for the life of the window and its segment
 * led to a screen that could not hold it.
 *
 * **Scoped exactly the way that segment is: `failed`, on this context, all of
 * them.** Not the selection, not the namespace picker, not the text filter,
 * and — deliberately — not `currentOp`'s retirement rule
 * (`helm/ReleasePane`). Every one of
 * those would reopen the same gap through a different door, and the last would
 * reopen it invisibly: the pane retires a failure a later attempt superseded
 * because it answers "what is worth looking at now", while the strip and this
 * answer "what has happened that you have not acknowledged". A row leaves both
 * at the same moment and only one way — the reader dismisses it.
 *
 * **Nothing here removes a row on its own initiative, and `running` is not
 * offered at all.** A failure that vanished by itself is how a reader comes to
 * assume a half-finished mutation was fine (#349's port-forward), and
 * `dismissHelmOp` declines a `running` row by design because there is no
 * cancel to offer — see `lib/helmOps`'s header for what stopping the watch
 * would actually do to helm.
 *
 * The tone is `sev`, the same one the strip gives the news and the same one
 * the pane's own banner uses. It is not a status word and wants none from
 * core: `helmStatus` tones the word Helm writes in a release Secret, and this
 * is srelens's own record of what this window ran.
 */
function FailedOps({
  ops,
  onDismiss,
}: {
  ops: readonly HelmOpRow[];
  onDismiss: (id: number) => void;
}) {
  const headId = useId();
  if (ops.length === 0) return null;
  return (
    <section
      aria-labelledby={headId}
      data-slot="helm-failures"
      // `shrink-0` so a tall table cannot squeeze this to nothing, and the cap
      // below is what keeps that honest: five failures scroll inside the box
      // rather than pushing the releases off the screen. `min-w-0` and
      // `break-words` for the same reason every box on this screen has them —
      // a helm error is an unbounded string, and a flex child's
      // `min-width: auto` floor turns one into a sideways scroll of the whole
      // window.
      className="flex min-w-0 shrink-0 flex-col gap-1.5 border-b border-rule bg-[var(--ground-sunk)] px-3 py-2"
    >
      <div id={headId} className="min-w-0 truncate text-[0.75rem] font-medium text-muted">
        {/* The strip's own words, so the reader arriving from its segment can
            see that this is what they were sent for. */}
        {`${plural(ops.length, "helm operation")} failed`}
      </div>
      <div className="scroll flex max-h-40 min-w-0 flex-col gap-1.5">
        {ops.map((o) => (
          <Alert
            key={o.id}
            tone="sev"
            className="min-w-0"
            // Named per operation, the way the row actions are: four alerts
            // all offering "Dismiss" name nothing, and this is the control
            // that makes the strip's count go down.
            title={`${o.kind} of ${o.release} in ${o.namespace} failed`}
            dismissLabel={`Dismiss the failed ${o.kind} of ${o.release}`}
            onDismiss={() => onDismiss(o.id)}
          >
            <span className="block min-w-0 break-words">
              {/* `o.error` verbatim. `helmOps` described it already, and a
                  described sentence run through `describeError` again is
                  classified on its own wording. */}
              {o.error ?? "helm gave no reason."}
            </span>
            {/* The lines helm printed before it gave up — usually the only
                description of what it was doing, and for a release the table
                cannot list there is no other surface carrying them. Folded
                away behind a word, where every other screen puts machine
                output; `RawError` renders nothing when there is none. */}
            <RawError
              text={o.output.join("\n")}
              label={`${plural(o.output.length, "line")} from helm`}
              className="mt-1"
            />
          </Alert>
        ))}
      </div>
    </section>
  );
}

/** Where the release listing stands. */
type ListLoad =
  | { status: "loading" }
  | {
      status: "ready";
      releases: HelmReleaseSummary[];
      at: number;
      /** Selected namespaces whose listing was refused; the others are `releases` (#688). */
      failures: Array<{ namespace: string; error: string }>;
    }
  | { status: "error"; error: string };

/**
 * `/helm` — the design's Helm screen (§16).
 *
 * Split in two the way `Events.tsx` is: with no cluster in focus there is no
 * context name to list against, and a hook cannot be skipped, so the guard is
 * a `return` before any hook runs.
 */
export function Helm({ route }: { route: string }) {
  const context = useActiveContext();
  const title = describe(route, context?.name).title;

  if (!context) {
    return <NoClusterScreen title={title} noun="Helm releases" />;
  }

  return <HelmReleases route={route} title={title} context={context} />;
}

/**
 * §16's two panes: the release table, and the fixed 420px pane beside it.
 *
 * **The table is `listHelmReleases` and nothing else.** The pane makes the two
 * `getHelmRelease` calls its diff needs; this screen makes exactly one of its
 * own, and only when an upgrade or a rollback dialog is opened — see
 * {@link operate}. Not per selection, and never for the table: the two
 * mutations that need the release itself are the two that ask for it, and
 * nothing else on this screen wants either answer.
 *
 * **No status word or tone is invented here.** `helmStatus` is the only thing
 * that turns Helm's word into a tone, on the rows and in the pane's badge
 * alike. Task 2 exists so this screen is not the fourth to keep its own table.
 *
 * **The pane is dropped in beside the table with no wrapper.** `ReleasePane`
 * owns its own 420px frame — `aside.side-rail`, head, body and footer — so a
 * `SideRail` around it would be a second rail around the first.
 */
function HelmReleases({
  route,
  title,
  context,
}: {
  route: string;
  title: string;
  context: ClusterContext;
}) {
  // Core takes a context *name*; the workspace holds a `stableId`. The two are
  // never interchangeable — see `lib/clusters`.
  const name = context.name;
  const files = getKubeconfigFiles();
  const ask = useAsk(name);

  const ops = useSyncExternalStore(subscribeHelmOps, getHelmOps, getHelmOps);

  const [list, setList] = useState<ListLoad>({ status: "loading" });
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  // Kept through a lock with the fields of the dialog it opens.
  const [pending, setPending] = useLockState<Pending | null>("helm.pending", () => null);
  const { filter, regex, setFilter, setRegex } = useResourceTabView<ReleaseRow>(route, []);

  /**
   * **The namespace selection is the cluster's, not this screen's.**
   *
   * §16 draws no namespace control, which is why neither the spec nor the plan
   * asked for one — the mock is a single tidy screenful. The reporter's own
   * cluster has 383 releases across dozens of namespaces, which is the shape
   * this screen actually meets, and listing all of them under a Namespace
   * column with no way to filter is both a regression against classic and the
   * one ported screen without the control.
   *
   * Read from and written to the shared workspace store — the same record
   * `Workloads`, `Resources` and `Events` read — so a namespace chosen on one
   * screen carries to this one and back. A Helm-local filter would be a fifth
   * place to choose a namespace and the only one nothing else can see.
   */
  const selection = useNamespaces(context.stableId);
  const setNamespaces = useSetNamespaces();
  const namespaceOptions = useNamespaceOptions(name, files);
  const { namespaces, scope, error: namespaceError } = namespaceOptions;

  /**
   * What the BACKEND is asked for: every namespace for an empty selection,
   * otherwise one `helm list --namespace` per selected namespace, merged.
   *
   * `helm list --namespace` takes exactly one, and an unscoped listing reads
   * release Secrets across the cluster — which a credential scoped to a few
   * namespaces is refused (#688). Held as the serialized string so `reload`
   * below changes identity when, and only when, the selection does.
   */
  const listKey = serializeNamespaceSelection(selection);

  // A namespace-restricted credential has one namespace and no way to ask for
  // another — the same rule every other screen follows, written to the shared
  // store so they all agree about it.
  useFallbackNamespace(context.stableId, scope);

  /**
   * Which listing is the current one.
   *
   * The same idiom as {@link openSeq} below, for the same reason: a reader who
   * narrows to a namespace and widens again while the cluster is slow must not
   * have the fresh, whole-cluster answer painted over by the late answer for a
   * namespace they have left. The table would end up showing that namespace's
   * rows under a head counting them as the cluster's.
   */
  const listSeq = useRef(0);

  /**
   * List the releases in scope.
   *
   * Stable except for what it asks for — this screen re-renders on every line
   * a running `helm upgrade` prints, and a handler rebuilt each time would
   * re-fire the effects that depend on it. `listKey` is in the deps
   * BECAUSE changing it must re-list: that is what makes the picker fetch
   * again rather than merely re-render the rows it already has.
   */
  const reload = useCallback(async () => {
    const seq = ++listSeq.current;
    const asked = parseNamespaceSelection(listKey);
    // A namespace collection that matches nothing here (#881): no releases,
    // and helm is not asked about a namespace that cannot exist.
    if (selectsNothing(asked)) {
      setList({ status: "ready", releases: [], at: Date.now(), failures: [] });
      return;
    }
    const out = await listHelmReleasesIn(name, asked);
    if (seq !== listSeq.current) return;
    if (out.error !== undefined || !out.releases) {
      setList({ status: "error", error: out.error ?? "helm returned no releases" });
      return;
    }
    setList({ status: "ready", releases: out.releases, at: Date.now(), failures: out.failures });
  }, [name, listKey]);

  /**
   * The mount's listing — and every re-listing a change of scope asks for,
   * because `reload`'s identity carries the namespace it fetches.
   *
   * The selection is dropped with it: a release the reader had selected may be
   * in a namespace they have just looked away from, and a pane diffing a row
   * the table no longer has is a pane about nothing.
   */
  useEffect(() => {
    setList({ status: "loading" });
    setSelectedKey(null);
    void reload();
  }, [reload]);

  /**
   * **Re-list once an operation settles**, so the pane stops diffing the pair
   * from before it.
   *
   * A successful `helm upgrade` moves the release to a new revision, and the
   * pane's diff is `revision - 1 → revision` off the row in this list: without
   * this, an upgrade that landed leaves the reader looking at the diff of the
   * revision BEFORE the one they just created, under a status word that is
   * also stale.
   *
   * Every settled operation, not only the successful ones — a failed
   * `helm upgrade` still writes a revision, with `failed` on it, and that is
   * exactly the row a reader needs to see change.
   *
   * Keyed on ids already acted on rather than on the settled ids themselves:
   * dismissing a finished row changes the set of settled operations without
   * anything having happened in the cluster, and a listing per dismissal is a
   * round trip nobody asked for.
   */
  const relisted = useRef<{ context: string; ids: Set<number> } | null>(null);
  // **Keyed on the cluster, and NOT on the namespace.** An operation that
  // settled while the reader was looking at one namespace is still news when
  // they narrow to another — re-seeding this on a namespace change would mark
  // it seen without ever having listed for it. Nothing below fires twice for
  // it either: every settled id is added to `ids` as it is handled, so the
  // effect's re-run under a new `reload` finds nothing left to act on and the
  // scope change's own listing above is the only one.
  //
  // Seeded during render, and re-seeded whenever the cluster changes. The ops
  // store is module-level and outlives this screen, so a mount that started
  // with settled operations in it would fire the effect below for news it never
  // showed — a second `listHelmReleases` racing the mount effect's, two
  // unordered writes of the same data. Everything already settled counts as
  // seen; only what settles from here on is news.
  if (relisted.current?.context !== name) {
    relisted.current = {
      context: name,
      // Settled only. An operation still RUNNING at mount is news that has not
      // happened yet: it will settle under this screen and must re-list then.
      ids: new Set(
        getHelmOps()
          .filter((o) => o.state !== "running")
          .map((o) => o.id),
      ),
    };
  }
  useEffect(() => {
    const seen = relisted.current;
    if (!seen || seen.context !== name) return;
    // Scoped to THIS cluster. An upgrade finishing on another context changes
    // nothing in the list on screen, and re-listing for it is a round trip
    // spent on somebody else's news.
    const settled = ops.filter(
      (o) => o.context === name && o.state !== "running" && !seen.ids.has(o.id),
    );
    if (settled.length === 0) return;
    for (const o of settled) seen.ids.add(o.id);
    void reload();
  }, [ops, name, reload]);

  /**
   * The failures this cluster is carrying, newest first — see {@link FailedOps}.
   *
   * Derived here in the component body, and never inside the snapshot getter:
   * a `.filter()` in there hands `useSyncExternalStore` a fresh array on every
   * read, which it compares by identity, and this screen re-renders for every
   * line a running upgrade prints.
   *
   * Newest first because a failure that has just happened is the news, and the
   * store appends — its own order buries a fresh one under every older one
   * inside a box that scrolls. Ties go to the higher id: two operations
   * started inside the same millisecond are ordered by the sequence that
   * registered them rather than by whatever the array happens to hold.
   */
  const failedOps = useMemo(
    () =>
      ops
        .filter((o) => o.context === name && o.state === "failed")
        .sort((a, b) => b.startedAt - a.startedAt || b.id - a.id),
    [ops, name],
  );

  const releases = list.status === "ready" ? list.releases : [];
  const at = list.status === "ready" ? list.at : 0;

  const rows = useMemo<ReleaseRow[]>(
    () =>
      releases
        // A no-op for the single-namespace case — the backend already scoped
        // that one — and the whole of the narrowing for the multi-select case,
        // where helm's own `--namespace` cannot express what was asked for.
        .filter((r) => rowInSelection(r.namespace, selection))
        .map((r) => {
          const age = ageFromTimestamp(r.updated, at);
          return {
            key: `${r.namespace}/${r.name}`,
            name: r.name,
            namespace: r.namespace,
            // §16's cell, and what classic's Helm list has always shown.
            chart: `${r.chart}-${r.chartVersion}`,
            chartName: r.chart,
            chartVersion: r.chartVersion,
            revision: r.revision,
            status: r.status,
            // `— ago` is not a sentence: a release with no timestamp has an
            // unknown age, not an age of nothing.
            updated: age === "—" ? age : `${age} ago`,
            updatedAt: r.updated,
          };
        }),
    [releases, at, selection],
  );

  /**
   * The release the pane is about — looked up in the CURRENT list rather than
   * held in state.
   *
   * This is what makes the revision refresh above reach the pane: the
   * selection is a key, and the numbers behind it are whatever the last
   * listing said. A `PaneRelease` copied into state at click time would still
   * carry the revision the release had when it was clicked.
   */
  const selected = useMemo<PaneRelease | null>(() => {
    const row = rows.find((r) => r.key === selectedKey);
    if (!row) return null;
    return {
      name: row.name,
      namespace: row.namespace,
      revision: row.revision,
      status: row.status,
    };
  }, [rows, selectedKey]);

  const question = selected
    ? `What did ${selected.name} release ${selected.revision} change?`
    : `Which Helm releases on ${name} need attention?`;

  /**
   * Which dialog request is the current one.
   *
   * Both upgrade and rollback wait on a round trip before their dialog can
   * open, and a reader who clicks on two rows in quick succession must get the
   * second one — not whichever release answered first.
   */
  const openSeq = useRef(0);

  /** Open the dialog on a row, and follow that row in the pane. */
  function operate(kind: HelmOpKind, row: ReleaseRow) {
    setSelectedKey(row.key);
    const base: Pending = {
      kind,
      // The cluster this row is a row OF, read once, here. Everything below —
      // including the read that has to come back before an upgrade or a
      // rollback dialog can open — belongs to it.
      context: name,
      release: row.name,
      namespace: row.namespace,
      // The chart and version the release is ON. §16's own upgrade path is the
      // pane's `Values editor`, which re-renders the SAME chart with new
      // values, so the current pair is the right place for both fields to
      // start; a reader moving version changes one number.
      chart: row.chartName,
      chartVersion: row.chartVersion,
      revision: row.revision,
    };
    if (kind === "install" || kind === "uninstall") {
      setPending(base);
      return;
    }
    /**
     * **Upgrade and rollback read the release first, and open on the answer.**
     *
     * Upgrade wants its values; rollback wants its revisions. One
     * `getHelmRelease` carries both, and both are things the dialog fixes on
     * mount — so the answer has to arrive before it opens, not after.
     *
     * **Why upgrade cannot skip this.** `helm upgrade <rel> <chart>` with
     * neither `--values` nor `--reuse-values` does not keep the release's
     * values: helm applies the CHART's defaults over them. A dialog that
     * opened on an empty editor was therefore one click from discarding every
     * value the release was installed with, with nothing on screen saying so.
     * The editor opens on what the release is actually running, so the reader
     * changes a chart version while LOOKING at the values that will be
     * reapplied.
     *
     * **A refused read is not an empty one.** `values: ""` would be the defect
     * again, wearing the degrade's clothes, so the two are kept apart: no
     * release back means the values are unknown, and the dialog is told why —
     * it says so and adds `--reuse-values`, which is helm's own answer to
     * "keep what is there". `describeError` runs here rather than in the
     * dialog, so what crosses the boundary is a sentence rather than a Rust
     * string.
     *
     * **Why rollback cannot skip it either.** It is what stops a control
     * lying about its own label. §16's pane footer reads
     * `Roll back to 118`; with no history the dialog's `lastGoodRevision` has
     * nothing to work from, so it opened on a blank field over "srelens has no
     * history for this release" — the reader clicked a button naming a number
     * and was asked to type that number back in.
     *
     * The two numbers are still NOT reconciled. Nothing here overrides the
     * dialog's target: helm's own record is handed over and `lastGoodRevision`
     * decides. It lands on `revision - 1` whenever helm's record supports it —
     * which is the ordinary case, and is why the button now honours its label —
     * and on an older one when that revision is itself failed or unfinished,
     * with the hint saying which and why. That divergence is the point: the
     * footer says what the reader is LOOKING at, the dialog says what is safe
     * to return to.
     *
     * Opened after the answer rather than before it: the dialog fixes its
     * target field on mount, so a history that arrived later would be a default
     * the reader never sees. A refused fetch opens on no history, which is the
     * degrade the dialog was built with.
     */
    const seq = ++openSeq.current;
    void (async () => {
      const out = await getHelmRelease(name, row.namespace, row.name);
      if (seq !== openSeq.current) return;
      if (kind === "rollback") {
        setPending({ ...base, history: out.release?.history ?? [] });
        return;
      }
      setPending(
        out.release
          ? // An empty body here is a real answer: a release installed with no
            // values of its own has none to keep, and the editor says so by
            // being empty.
            { ...base, values: out.release.valuesYaml ?? "" }
          : {
              ...base,
              valuesUnavailable: friendly(out.error ?? "helm returned no release").detail,
            },
      );
    })();
  }

  /**
   * §16's pane footer: roll back to the diff's left-hand revision.
   *
   * The number the pane hands over is `revision - 1` — the revision the diff
   * on screen is comparing against, which is what makes the button read
   * `Roll back to 118`. **It is still not forced into the dialog**, and the
   * unused parameter is the point: {@link operate} hands helm's own record
   * over and `lastGoodRevision` decides. It agrees with the button whenever
   * helm's record supports it, so the button honours its label; it offers an
   * older revision when the one the pane names is itself failed, which is the
   * divergence worth keeping. The footer says what the reader is LOOKING at;
   * the dialog says what is safe to return to. Making either say the other's
   * number would mean one of the two lying.
   */
  function rollbackFromPane() {
    const row = rows.find((r) => r.key === selectedKey);
    if (row) operate("rollback", row);
  }

  function valuesEditor() {
    const row = rows.find((r) => r.key === selectedKey);
    if (row) operate("upgrade", row);
  }

  const columns: Column<ReleaseRow>[] = [
    {
      key: "name",
      header: "Release",
      /**
       * Capped for the same reason the Chart cell is, and with the same
       * mechanism — see that cell's note. The cap is what stops a table of
       * `cnips-abena-…`-length release names growing wider than the space
       * beside the 420px pane and pushing the action column off the end of it.
       */
      render: (row) => (
        <span data-slot="release-name" className="block max-w-[220px] truncate font-medium">
          {row.name}
        </span>
      ),
    },
    {
      key: "namespace",
      header: "Namespace",
      // `m01-cnips-01-dataservices` is a real namespace on the cluster this
      // was reported from, and it is already truncating — capped so it does so
      // by design rather than by whatever width was left over.
      render: (row) => (
        <span data-slot="release-namespace" className="path block max-w-[180px] truncate">
          {row.namespace}
        </span>
      ),
    },
    {
      key: "chart",
      header: "Chart",
      /**
       * §16 truncates this at 200px, and the cap is what keeps the 420px pane
       * on the window.
       *
       * A cell's intrinsic width is its content's, and `truncate` alone does
       * not change that — `white-space: nowrap` makes the min-content width the
       * whole string. `max-w-[200px]` is what caps the contribution, and
       * `block` is what makes `overflow: hidden` apply at all: `truncate` on an
       * inline box does nothing. A chart named
       * `kube-prometheus-stack-67.2.0` is already past 200px, and jsdom sees
       * none of this — hence the class assertion in the suite.
       */
      render: (row) => (
        <span data-slot="chart-name" className="path block max-w-[200px] truncate">
          {row.chart}
        </span>
      ),
    },
    {
      key: "revision",
      header: "Rev",
      align: "end",
      render: (row) => <span className="tabular-nums">{row.revision}</span>,
    },
    {
      key: "status",
      header: "Status",
      /**
       * Core's verdict, word and tone. `tinted` is the design's asymmetric
       * colouring rule — §16 draws `deployed` plain and everything worse
       * coloured and bold — and `StatusPill` owns which kinds that covers, so
       * this file decides nothing about it.
       */
      render: (row) => {
        const v = helmStatus(row.status);
        return <StatusPill status={v.word} kind={v.health} tinted />;
      },
      // Sorted and searched on the word the reader can see.
      getValue: (row) => helmStatus(row.status).word,
    },
    {
      key: "updated",
      header: "Updated",
      align: "end",
      // The stamp, not the compact age: `2h` sorts below `51m` as text.
      getSortValue: (row) => row.updatedAt,
      render: (row) => <span className="tabular-nums text-muted">{row.updated}</span>,
    },
    {
      // §16's unnamed trailing column: the three operations, in its order.
      key: "actions",
      header: "",
      sortable: false,
      filterable: false,
      align: "end",
      minWidth: 210,
      /**
       * **The action group is the one thing here that may not be clipped.**
       *
       * On a real cluster every row ended in a cut-off `U` where the pane
       * begins: `Uninstall` — the only irreversible control on this screen —
       * reduced to a sliver, and readable as part of `Roll back`'s group. Flex
       * items shrink by default, so `shrink-0` is what refuses the loss inside
       * the cell; the capped Release, Namespace and Chart cells above are what
       * absorb it instead, because a truncated name is recoverable by widening
       * a column and a clipped button is not. jsdom sees none of this, hence
       * the class assertion in the suite.
       */
      render: (row) => (
        <div
          data-slot="release-actions"
          className="flex shrink-0 items-center justify-end gap-1 whitespace-nowrap"
        >
          {/* Named per row. Six rows all offering "Upgrade" name nothing at
              all; the accessible name carries the release, which the row
              already shows, so nothing is hidden in it. */}
          <Button
            size="xs"
            variant="secondary"
            aria-label={`Upgrade ${row.name}`}
            onClick={() => operate("upgrade", row)}
          >
            Upgrade
          </Button>
          <Button
            size="xs"
            variant="secondary"
            aria-label={`Roll back ${row.name}`}
            onClick={() => operate("rollback", row)}
          >
            Roll back
          </Button>
          <Button
            size="xs"
            variant="danger"
            aria-label={`Uninstall ${row.name}`}
            onClick={() => operate("uninstall", row)}
          >
            Uninstall
          </Button>
        </div>
      ),
    },
  ];

  /**
   * What the table actually draws: the namespace scope, then the text filter.
   *
   * Not memoized, because `columns` is rebuilt every render anyway and a
   * `useMemo` keyed on it would recompute every time regardless — an honest
   * call is cheaper than a cache that never hits.
   */
  const visible = filterTableData(rows, columns, filter, null, regex);
  const invalidFilter = tableFilterError(filter, regex) !== null;

  /**
   * §16's pane head, made to describe what the reader is looking at.
   *
   * `383 in this cluster` over a table showing six releases in one namespace
   * is a string asserting more than the view holds — the class of defect this
   * migration keeps finding — so the count is what is drawn and the words say
   * what it was drawn from.
   */
  const scopeWord =
    selection.length === 0
      ? "this cluster"
      : selection.length === 1
        ? selection[0]
        : plural(selection.length, "namespace");

  const Sparkle = Icons.ask;

  return (
    <Screen
      title={title}
      // §16's sub. The releases are this cluster's; the word says which list
      // the title is about.
      eyebrow={`${name} / releases`}
      fill
      actions={
        <>
          {/* A `Button`, not `AskChip`. `.row-ask` is `opacity: 0` until a
              `.tbl tbody tr` is hovered and a header has no row to hover —
              `Events.tsx` and `Overview.tsx` both say so, and Logs shipped an
              invisible one until #352. The visible word is §16's; the question
              that will actually be sent is the accessible name, which is the
              same split the chip itself makes. */}
          {ask && (
            <Button
              type="button"
              size="sm"
              aria-label={`${EXPLAIN_LABEL}: ${question}`}
              title={`${EXPLAIN_LABEL}: ${question}`}
              onClick={() => ask(question)}
            >
              <Sparkle size={12} aria-hidden="true" />
              {EXPLAIN_LABEL}
            </Button>
          )}
          <Button
            variant="primary"
            size="sm"
            onClick={() =>
              setPending({
                kind: "install",
                // The cluster in focus when the reader asked for the dialog.
                // See `Pending.context`: an install started here creates a
                // release on THIS cluster, whatever the rail does next.
                context: name,
                // **Empty, and the dialog asks.** This opened on
                // `new-release` — §A.5's own fixture — over a dialog with no
                // field to change it with, so every install srelens could
                // make was called `new-release` and the second one helm
                // refused outright. The name is the reader's; install mode
                // has a field for it, and its own gate refuses a name helm
                // would not take. Nothing else is weakened by the blank:
                // uninstall's typed gate reads this prop and guards
                // `release !== ""`, and this is not uninstall.
                release: "",
                // Where the field starts. The context's own default
                // namespace, which is where `helm install` with no
                // `--namespace` would have gone anyway.
                namespace: context.namespace || "default",
                chart: "",
                chartVersion: "",
              })
            }
          >
            Install chart
          </Button>
        </>
      }
    >
      {/* Beside the panes rather than inside either, so it opens the same from
          a row, from the pane's footer and from the header. */}
      {pending && (
        <HelmOpDialog
          kind={pending.kind}
          // Captured, not current — see `Pending.context`. `name` goes in
          // beside it as what the reader has in FOCUS, which is the only thing
          // a cluster switch is allowed to change about an open dialog: the
          // dialog says the two have parted, and keeps running against the
          // first.
          context={pending.context}
          activeContext={name}
          namespace={pending.namespace}
          release={pending.release}
          chart={pending.chart}
          chartVersion={pending.chartVersion}
          values={pending.values}
          valuesUnavailable={pending.valuesUnavailable}
          history={pending.history}
          revision={pending.revision}
          // Only while the list is the dialog's own cluster's: another one can
          // hold a release of the same name.
          latestRevision={
            pending.context === name
              ? releases.find((r) => r.name === pending.release && r.namespace === pending.namespace)?.revision
              : undefined
          }
          extraKubeconfigs={files}
          onClose={() => setPending(null)}
        />
      )}

      {/* Above both panes rather than inside the table's, the way
          `Resources.tsx` composes its own: the bar filters the list, and the
          rail beside it is about whatever the list is showing. */}
      <FilterBar
        value={filter}
        onValueChange={setFilter}
        regex={regex}
        onRegexChange={setRegex}
        invalid={invalidFilter}
        label="Filter releases"
        placeholder="Filter releases…"
      >
        <NamespaceScopePicker context={context} options={namespaceOptions} />
      </FilterBar>

      {/* Non-fatal: the picker keeps whatever namespaces it had, and the
          releases below it are unaffected — this only says the list behind the
          control may be short. */}
      <NamespaceErrorAlert error={namespaceError} />

      <CollectionScopeNotice context={context} />
      <StaleSelectionAlert
        selection={selection}
        namespaces={namespaces}
        onReset={() => setNamespaces(context.stableId, [])}
      />

      {/* Above both panes, because it is about neither: a failure listed here
          may have no release in the table and no revision to diff. The store's
          own `dismissHelmOp` is handed over directly — it is module-level and
          stable, and it is the only thing that takes a row off the strip. */}
      <FailedOps ops={failedOps} onDismiss={dismissHelmOp} />

      <div className="flex min-h-0 flex-1">
        {/* `min-w-0`, and it is load-bearing. A flex item's implicit
            `min-width: auto` refuses to shrink below its content, so without
            it a table with a long chart name pushes the 420px pane off the
            window and the whole screen scrolls sideways. Seven defects on this
            migration, none of them visible in jsdom. */}
        <div data-slot="release-main" className="flex min-h-0 min-w-0 flex-1 flex-col">
          <div className="pane-head">
            <span className="min-w-0 truncate">
              {list.status === "ready"
                ? `Releases · ${visible.length} in ${scopeWord}`
                : "Releases"}
            </span>
          </div>
          {list.status === "ready" && (
            // Pinned above the scrolling table, not inside it: the releases
            // below are live, and these namespaces are simply not among them.
            <NamespaceFailuresAlert what="releases" failures={list.failures} className="mx-3 mt-3 mb-3" />
          )}
          <div className="scroll min-h-0 min-w-0 flex-1">
            {list.status === "loading" ? (
              <LoadingState label="Listing Helm releases" />
            ) : list.status === "error" ? (
              <FailureState
                title={`Could not list Helm releases on ${name}`}
                error={list.error}
                onRetry={() => void reload()}
              />
            ) : (
              <Table
                columns={columns}
                data={visible}
                getRowKey={(row) => row.key}
                selectedKey={selectedKey ?? undefined}
                // §16's own pane is hard-wired to one release and says a row
                // click does nothing. This one follows the selection, which is
                // the only way the diff and the operation output can be about
                // the release the reader is asking about.
                onRowClick={(row) => setSelectedKey(row.key)}
                onRowActivate={(row) => setSelectedKey(row.key)}
                // Nothing here is ever "no releases, and no reason": a scope
                // with none is ordinary and says which scope, a filter that
                // matches none says how many it is hiding. The screen now HAS
                // filters to blame, which is why this is no longer one fixed
                // sentence.
                {...emptyTableCopy(
                  rows.length,
                  "Helm releases",
                  name,
                  selection.length === 0 ? "" : " in the namespaces you are looking at",
                )}
              />
            )}
          </div>
        </div>

        {/* No wrapper: `ReleasePane` is its own `aside.side-rail` at 420px.
            `ops` is the store's snapshot passed straight through — filtering or
            mapping it here would hand `useSyncExternalStore` a fresh array per
            render, which is "Maximum update depth exceeded" rather than a waste.
            No `invoke` either: core's own default is a module constant, and an
            inline one would be a new identity every render on a screen that
            re-renders for every line a running upgrade prints — re-firing both
            of the pane's `getHelmRelease` round trips each time. */}
        <ReleasePane
          context={name}
          release={selected}
          ops={ops}
          onRollback={rollbackFromPane}
          onValuesEditor={valuesEditor}
        />
      </div>
    </Screen>
  );
}
