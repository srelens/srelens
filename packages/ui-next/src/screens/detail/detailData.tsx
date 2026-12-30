import { createElement, useEffect, useRef, useState, type ReactNode } from "react";
import {
  eventVerdict,
  getManifest,
  getSecret,
  listEvents,
  redactSecretManifest,
  resourceStatusLine,
  str,
  type DynamicGvk,
  type EventSummary,
  type K8sObject,
  type ResourceStatusLine,
} from "@srelens/core";
import {
  Alert,
  CodeEditor,
  LoadingState,
  StatusPill,
  Table,
  type Column,
  type TabItem,
} from "@srelens/ui-kit";
import { FailureAlert, FailureState } from "../../lib/errorCopy";
import { descriptorFor } from "../../lib/kinds/descriptors";
import { SLUG_BY_K8S_KIND, isCustomKind, resolveCrdGvk } from "../../lib/crdGvk";
import { useObject } from "../../lib/useObject";
import { ConfigDetailsBody } from "./ConfigBody";
import { CronJobDetailsBody } from "./CronJobBody";
import { CustomResourceBody, customResourceFacts } from "./CustomResourceBody";
import { GatewayApiBody } from "./GatewayApiBody";
import { gatewayStatusLine, isGatewayApi } from "../../lib/gatewayApi";
import { GenericBody, identityFacts } from "./GenericBody";
import { IngressDetailsBody } from "./IngressBody";
import { JobDetailsBody } from "./JobBody";
import { MetricsBody } from "./MetricsBody";
import { NodeDetailsBody, nodeFacts } from "./NodeBody";
import { PodContainersBody, PodContainersTable, PodDetailsBody, podFacts } from "./PodBody";
import { AnnotationsSection, LabelsSection } from "./sections";
import { useLockStateOwner } from "../../lib/tabState";
import { SecretAnnotationsSection, SecretDetailsBody, useSecretReadAgain } from "./SecretBody";
import { ServiceDetailsBody } from "./ServiceBody";
import { useDeployRevisions, WorkloadDetailsBody, workloadFacts, type RevisionsState } from "./WorkloadBody";
import type { DetailFact, FactsFor } from "./facts";

/**
 * ONE SUBJECT, READ ONCE — everything about a resource detail except what it
 * looks like.
 *
 * srelens draws a resource in two places: a peek beside the list
 * (`ResourceDetailView`) and a page filling a tab (`ResourceTabView`). They are
 * two screens with two designs, and neither imports the other. What they must
 * never do is DISAGREE — about what the object says, about which panes a kind
 * offers, about how many times the cluster is asked. That is what lives here:
 *
 * - one read of the object (`useObject`),
 * - one lazy-load rule per pane, and one target gate over every load,
 * - one table of per-kind bodies, and one derivation of a kind's facts,
 * - one read of core's verdict on the subject.
 *
 * And what is NOT here, deliberately: every header, tab strip, footer, grid
 * and rule. A fact leaves this module as DATA ({@link DetailFact}) precisely
 * so each screen can lay it out its own way. The previous answer was
 * `FactGrid`, a kit component that took the peek's rendered rows and restyled
 * them into the tab's three columns — one screen's markup reshaped into
 * another's, which needed a new exception for every child that was not a fact
 * row and made a layout change in one screen a layout change in both. (#331)
 */

/** k8sKind → the list screen's slug, so this layer can ask the very
 *  `KindDescriptor` the list already resolves what extra panes a kind offers.
 *  Built from core's own table rather than hand-duplicated, so a kind added
 *  there is never silently unresolvable here. */

/** How a subject is named in a loading or error line, in either screen. */
export function describeTarget(kind: string, namespace: string | null, name: string): string {
  return `${kind} ${namespace ? `${namespace}/` : ""}${name}`;
}


/**
 * `kind` is the route's, not `object.kind`. A body dispatched on one kind and
 * reading another off the payload is two sources of truth for the fact its own
 * dispatch turned on — live today only because the API server happens to
 * return `kind` on a single-object GET. A body that does not need a prop simply
 * omits it from its own props. (#331)
 *
 * `revisions` is handed to every body and read by exactly one — the workload
 * body's Deploy Revisions table. It is here rather than fetched inside that
 * body because the fact list needs the same list (a Deployment's `Revision`
 * reads "119 (6m ago)") and the fact list is now data drawn by two different
 * screens: two fetches would be one list too many, and two lists arriving at
 * different moments is a pane showing a revision its own table has not heard
 * of.
 */
type PaneBody = (props: {
  kind: string;
  object: K8sObject;
  context: string;
  revisions: RevisionsState;
}) => ReactNode;

/**
 * The Overview pane's per-kind TITLED blocks, keyed on `k8sKind`.
 *
 * A kind absent from the table renders no nested body of its own —
 * `GenericBody` still gives it a complete, correct pane (classic's
 * `GenericDetail`) — and a kind in `SELF_DESCRIBING_KINDS` renders its own
 * entry with no wrapper at all. A table for later work to extend, not a switch
 * to grow.
 *
 * The lead FACT LIST is not here; it is {@link DETAIL_FACTS}, because a fact
 * list is data both screens lay out differently and a block is markup both
 * screens draw the same.
 */
export const DETAILS_BODY: Record<string, PaneBody> = {
  Pod: PodDetailsBody,
  Deployment: WorkloadDetailsBody,
  StatefulSet: WorkloadDetailsBody,
  DaemonSet: WorkloadDetailsBody,
  ReplicaSet: WorkloadDetailsBody,
  Service: ServiceDetailsBody,
  Ingress: IngressDetailsBody,
  Node: NodeDetailsBody,
  Job: JobDetailsBody,
  CronJob: CronJobDetailsBody,
  ConfigMap: ConfigDetailsBody,
  Secret: SecretDetailsBody,
};

/**
 * A kind's lead fact list — the unheaded block at the top of its detail.
 *
 * Keyed on `k8sKind` like {@link DETAILS_BODY}, and falling back to
 * `identityFacts` (Created, Controlled by) for every kind without
 * one of its own, which is what `GenericBody` used to render as a section.
 * DaemonSet is deliberately absent: its numbers are per-node rather than
 * replicas, so it leads with the identity facts and states its own counts in
 * a titled Scheduling block — exactly what it did before.
 *
 * THE POINT OF THIS TABLE: it is the one derivation of a subject's facts, and
 * both screens read it. They can differ in how a fact reads and cannot differ
 * in what it says — the property `FactGrid` was protecting by restyling one
 * screen's DOM into the other's, kept without restyling anything.
 */
const DETAIL_FACTS: Record<string, FactsFor> = {
  Pod: podFacts,
  Deployment: workloadFacts,
  StatefulSet: workloadFacts,
  ReplicaSet: workloadFacts,
  Node: nodeFacts,
};

/** The facts a subject shows, whichever screen is showing them. */
export function detailFacts(input: { kind: string; object: K8sObject; revisions?: RevisionsState }): DetailFact[] {
  const build = DETAIL_FACTS[input.kind] ?? identityFacts;
  return build({ kind: input.kind, object: input.object, revisions: input.revisions?.data });
}

/** Same seam, for the Containers pane a kind's descriptor opts into via
 *  `panes.containers` — a tab of its own in the peek. */
const CONTAINERS_BODY: Record<string, PaneBody> = {
  Pod: PodContainersBody,
};

/** Same seam, for the Metrics pane a kind's descriptor opts into via
 *  `panes.metrics`. */
const METRICS_BODY: Record<string, PaneBody> = {
  Pod: MetricsBody,
  Node: MetricsBody,
  Deployment: MetricsBody,
  StatefulSet: MetricsBody,
  DaemonSet: MetricsBody,
  Job: MetricsBody,
};

/**
 * The full tab's INLINE containers table — the same kinds as
 * {@link CONTAINERS_BODY}, in the summary form the design draws on Overview.
 *
 * A kind opts into containers ONCE, through its descriptor's
 * `panes.containers`; these two tables only say what a container looks like on
 * each surface. A kind that sets the flag and has no entry here shows no
 * table rather than a broken one, which is the same answer the peek gives for
 * a missing `CONTAINERS_BODY`.
 */
const CONTAINERS_TABLE: Record<
  string,
  (props: { object: K8sObject; context: string }) => ReactNode
> = {
  Pod: PodContainersTable,
};

type LoadStatus = "loading" | "ready" | "error";

export interface LoadState<T> {
  status: LoadStatus;
  data?: T;
  error?: string;
  /** Load it again, from `loading`. */
  reload?: () => void;
}

/**
 * A pane's own data, loaded only once that pane has actually been opened for
 * the CURRENT `target`. Used by both screens — the peek's YAML and Events
 * panes, and the full tab's pod-usage tiles — under one rule rather than two
 * written to look alike. `enabled` is the caller's "the reader has looked at
 * this, for this subject" signal, not "the object is ready". A peek fills on
 * nearly every row click; fetching the manifest and the events eagerly on
 * every one of those, when a reader usually looks at neither, is two wasted
 * calls per row. The caller keeps `enabled` true across a pane switch so
 * switching back to an already-opened pane never refetches, the same
 * generation-counter guard `useObject` uses against a stale result landing
 * after the target changed — but `enabled` can also go back to false on a
 * new target (a pane the reader isn't currently on), in which case the
 * settled data for the old target is dropped rather than left rendering
 * under the new one.
 *
 * The returned value is GATED on the target the held data was fetched for
 * matching the `target` passed in THIS render — not merely reset by the
 * effect below, which only runs after commit and paint. The pane-state hook's
 * own subject-change reset (`openedPanes`) is safe because it happens
 * synchronously during render; this hook's settled data lives in its own
 * `useState`, and when the pane stays mounted across a subject change
 * (exactly what persisting `activeTab` buys), a real browser paints one
 * committed frame pairing the NEW subject's heading with the OLD subject's
 * data before that effect ever gets to run. The gate makes that
 * structurally unrenderable rather than merely fast: it is a plain
 * comparison computed fresh every render, so it holds even on the very
 * first commit after `target` changes, with no dependency on effect
 * ordering that a future refactor could quietly undo.
 */
export function useLoad<T>(
  enabled: boolean,
  target: readonly [string, string, string | null, string],
  load: () => Promise<{ data?: T; error?: string }>,
): LoadState<T> {
  const targetKey = target.join(" ");
  const [state, setState] = useState<LoadState<T> & { targetKey: string }>({
    status: "loading",
    targetKey,
  });
  const gen = useRef(0);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    // Reset on every identity change, not only an enabling one: `target`
    // can change while `enabled` stays whatever it already was (or flips
    // to false, on a subject change for a pane that isn't the one on
    // screen), and either way the settled data for the OLD identity must
    // not go on being held once something newer is being asked for.
    const mine = ++gen.current;
    setState({ status: "loading", targetKey });
    if (!enabled) return;
    load().then(
      (result) => {
        if (gen.current !== mine) return;
        if (result.error) {
          setState({ status: "error", error: result.error, targetKey });
          return;
        }
        setState({ status: "ready", data: result.data, targetKey });
      },
      (e: unknown) => {
        if (gen.current !== mine) return;
        setState({ status: "error", error: e instanceof Error ? e.message : String(e), targetKey });
      },
    );
    return () => {
      if (gen.current === mine) gen.current++;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [enabled, attempt, ...target]);

  // The gate itself: if the data currently held was fetched for a different
  // target than the one being rendered right now, it is not this render's
  // to show — substitute "loading" rather than let it leak through for even
  // one committed frame.
  return state.targetKey === targetKey
    ? { ...state, reload: () => setAttempt((n) => n + 1) }
    : { status: "loading" };
}

/** The pane ids both screens use. A pane is the same pane in both, which is
 *  what lets one memory, one gate and one lazy-load rule serve them. */
export const PANE_DETAILS = "details";
export const PANE_CONTAINERS = "containers";
export const PANE_METRICS = "metrics";
export const PANE_YAML = "yaml";
export const PANE_EVENTS = "events";

/**
 * One order for every detail, on both surfaces and for every kind (#1001):
 * Overview, the kind's own panes, Events, YAML last. What a screen chooses is
 * only which of the kind's panes it has room for.
 */
export function detailTabs(kindTabs: TabItem[]): TabItem[] {
  return [
    { id: PANE_DETAILS, label: "Overview" },
    ...kindTabs,
    { id: PANE_EVENTS, label: "Events" },
    { id: PANE_YAML, label: "YAML" },
  ];
}

/** One subject, as data and blocks — no chrome, no layout. */
export interface DetailSubject {
  object?: K8sObject;
  status: ReturnType<typeof useObject>["status"];
  error?: string;
  /** Read the subject again without blanking the pane — see `useObject`. */
  refresh: () => void;
  /** Read the subject again from `loading`: what Retry does. */
  reload: () => void;
  /** A custom resource (#919): no built-in table applies to it, whatever its
   *  kind is called. */
  custom: boolean;
  /** The kind's own row actions and extra panes, or `undefined` for a CRD. */
  descriptor: ReturnType<typeof descriptorFor>;
  /** Core's one verdict on this subject — the peek's status line and the
   *  metric strip's Ready tile are two renderings of it, never two readings. */
  statusLine: ResourceStatusLine | null;
  /** Whether this kind's descriptor offers containers, and metrics. What each
   *  screen DOES with that differs: the peek gives containers a tab, the tab
   *  folds the table into Overview. */
  hasContainers: boolean;
  hasMetrics: boolean;
  /** The lead fact list, as data. Each screen lays it out itself. */
  facts: DetailFact[];
  /** The kind's titled blocks — a flat run of sibling sections, drawn the
   *  same in both screens, which is why they are shared as markup. Nothing
   *  may be wrapped around any one of them: `.section + .section` is what
   *  draws the hairline between two blocks. */
  body: ReactNode;
  /** The peek's Containers pane, for a kind whose descriptor offers one. */
  containersPane: ReactNode;
  /** The full tab's inline containers table, for the same kinds. */
  containersTable: ReactNode;
  metricsPane: ReactNode;
  /** Labels and Annotations close every kind's detail, so each screen places
   *  them — the peek stacks them under the rest, the tab reads them side by
   *  side. A body that drew them itself could only produce one of those.
   *  `kind` stays required on `AnnotationsSection` for the reason its own
   *  comment gives: a Secret's annotation can be the secret. */
  labels: ReactNode;
  annotations: ReactNode;
  /** This kind's manifest goes through `redactSecretManifest`. */
  isSecret: boolean;
}

/**
 * Read one subject and derive everything about it that is not a look.
 *
 * Called first by each screen; what it hands back is the same in both. The
 * screen then decides which panes it offers ({@link useDetailPaneState}) and
 * how any of it is laid out.
 */
export function useDetailSubject({
  context,
  kind,
  namespace,
  name,
  group,
}: {
  context: string;
  kind: string;
  namespace: string | null;
  name: string;
  /** The API group, for a custom kind only — see `isCustomKind`. */
  group?: string;
}): DetailSubject {
  const { object, crd, status, error, refresh, reload } = useObject(context, kind, namespace, name, group);
  useLockStateOwner(JSON.stringify([context, kind, group, namespace, name]));

  // A custom resource reads none of the built-in tables below — not even one
  // keyed on its name, since `Deployment` in `acme.io` is not a Deployment.
  const custom = isCustomKind(kind, group);
  const slug = custom ? undefined : SLUG_BY_K8S_KIND[kind];
  const descriptor = slug ? descriptorFor(slug) : undefined;
  // Never a branch on the kind's name: it is the kind's descriptor that says
  // the kind HAS containers, and each screen decides where they go.
  const hasContainers = descriptor?.panes?.containers ?? false;
  const hasMetrics = descriptor?.panes?.metrics ?? false;

  // Fetched here rather than inside the workload body, because the fact list
  // needs it too and the fact list is data now — see `useDeployRevisions`'
  // own comment. Runs for every kind and fetches for one.
  const revisions = useDeployRevisions(
    context,
    str(object?.metadata?.namespace),
    str(object?.metadata?.name),
    !custom && kind === "Deployment",
  );

  const DetailsBody = custom ? undefined : DETAILS_BODY[kind];
  const ContainersBody = custom ? undefined : CONTAINERS_BODY[kind];
  const MetricsBody = custom ? undefined : METRICS_BODY[kind];
  const ContainersTable = custom ? undefined : CONTAINERS_TABLE[kind];
  const meta = object?.metadata ?? {};

  const bodyProps = object ? { kind, object, context, revisions } : undefined;
  // The one group of custom resources the app reads for itself (#1089). By the
  // CRD's group, never the kind's name: `Gateway` in `acme.io` is not one.
  const gatewayApi = custom && isGatewayApi(group ?? crd?.group);

  return {
    object,
    status,
    error,
    refresh,
    reload,
    custom,
    descriptor,
    statusLine: !object
      ? null
      : gatewayApi
        ? gatewayStatusLine(kind, object)
        : custom
          ? null
          : resourceStatusLine(kind, object),
    hasContainers,
    hasMetrics,
    facts: !object
      ? []
      : custom
        ? customResourceFacts(object, crd?.printerColumns)
        : detailFacts({ kind, object, revisions }),
    body:
      bodyProps &&
      (custom ? (
        <>
          {gatewayApi && <GatewayApiBody object={bodyProps.object} context={context} />}
          <CustomResourceBody object={bodyProps.object} name={name} />
        </>
      ) : (
        <GenericBody kind={kind} object={bodyProps.object} context={context}>
          {DetailsBody && createElement(DetailsBody, bodyProps)}
        </GenericBody>
      )),
    containersPane: bodyProps && ContainersBody ? createElement(ContainersBody, bodyProps) : null,
    containersTable:
      hasContainers && object && ContainersTable
        ? // The context travels with the object: the table's Ports cells open
          // a forward, and a forward is made in ONE cluster.
          createElement(ContainersTable, { object, context })
        : null,
    metricsPane: bodyProps && MetricsBody ? createElement(MetricsBody, bodyProps) : null,
    labels: <LabelsSection labels={meta.labels ?? {}} />,
    // A Secret's annotation values are blanked on `getObject`; its own block
    // reads them through `k8s.getSecret`, as its body reads the data.
    annotations:
      !custom && kind === "Secret" ? (
        <SecretAnnotationsSection
          context={context}
          namespace={namespace ?? ""}
          name={name}
          blanked={meta.annotations ?? {}}
        />
      ) : (
        <AnnotationsSection kind={kind} annotations={meta.annotations ?? {}} />
      ),
    isSecret: !custom && kind === "Secret",
  };
}

/** Which pane is showing, and the data of the two that fetch their own. */
export interface DetailPaneState {
  active: string;
  selectTab: (id: string) => void;
  /** Ready to seat in whatever chrome the screen draws. */
  yamlPane: ReactNode;
  eventsPane: ReactNode;
}

/**
 * The pane a reader is on, and the two panes that fetch for themselves.
 *
 * `tabs` is the SCREEN's — the peek gives Containers a tab and the full tab
 * does not — and all this layer does with it is refuse to stay on a pane the
 * screen does not offer. The lazy-load rule, the target
 * gate and the Secret redaction are the same in both.
 */
export function useDetailPaneState({
  context,
  kind,
  namespace,
  name,
  tabs,
  group,
}: {
  context: string;
  kind: string;
  namespace: string | null;
  name: string;
  tabs: TabItem[];
  /** The API group, for a custom kind only — see `isCustomKind`. */
  group?: string;
}): DetailPaneState {
  const [activeTab, setActiveTab] = useState<string>(PANE_DETAILS);
  // The group is part of the subject: two CRDs sharing a kind are two
  // subjects, and switching between them must reset and refetch like any
  // other subject change.
  const qualifiedKind = group ? `${group}/${kind}` : kind;

  // Which panes have been opened at least once for the CURRENT subject — the
  // lazy-load gate for YAML and Events (see `useLoad`'s doc comment). Reset
  // whenever the subject changes, via React's documented "adjust state
  // during render" recipe: the comparison and the reset below happen before
  // this render's hooks (`useLoad`) run, so a subject switch can never fire
  // a stale fetch gated on the *previous* subject's opened panes, and a new
  // pod's YAML tab can never show the last pod's cached manifest.
  //
  // `activeTab` is deliberately NOT reset here. Which pane is selected is
  // navigation intent, not data that goes stale — the peek fills on nearly
  // every row click on an already-mounted screen, and someone comparing YAML
  // (or scanning Events) across several rows should not be thrown back to
  // Overview, and charged a click to return, on every single one. It falls
  // back to the first pane only through the guard below (`tabs.some(...)`),
  // for the one case that genuinely needs it: the new subject's kind doesn't
  // have the pane that was selected (e.g. a Pod's Containers tab, followed by
  // a ConfigMap).
  const targetKey = `${context}|${qualifiedKind}|${namespace ?? ""}|${name}`;
  const [trackedTargetKey, setTrackedTargetKey] = useState(targetKey);
  const [openedPanes, setOpenedPanes] = useState<ReadonlySet<string>>(() => new Set());
  if (targetKey !== trackedTargetKey) {
    setTrackedTargetKey(targetKey);
    // Seeded with the pane on screen right now, not emptied outright: if the
    // reader is looking at YAML or Events when the subject changes under
    // them, that pane owes them the NEW subject's data, not a permanent
    // "loading" until they re-click a tab that already looks selected. A
    // pane they are not currently on stays lazy for the new subject too.
    setOpenedPanes(new Set([activeTab]));
  }

  function selectTab(id: string) {
    setActiveTab(id);
    setOpenedPanes((prev) => (prev.has(id) ? prev : new Set(prev).add(id)));
  }

  // Gated on `openedPanes` alone, NOT also on `status === "ready"`: a
  // subject change cycles `status` through "loading" and back to "ready"
  // even when the pane was already open (the seeded-reset case above), and
  // ANDing that transient cycle into `enabled` toggled it true → false →
  // true, firing this effect twice for what is conceptually one refetch. The
  // object's own readiness doesn't gate this fetch — `getManifest` and
  // `listEvents` don't depend on `useObject` having succeeded, and while the
  // object is loading or has errored the pane isn't visible anyway (each
  // screen's own early return draws that state in the pane's place).
  const target = [context, qualifiedKind, namespace, name] as const;
  // `getManifest` needs a CRD's group/version/plural to resolve a
  // custom-resource manifest — see `resolveCrdGvk`'s own doc comment for why
  // this is looked up here rather than threaded in from a descriptor.
  const custom = isCustomKind(kind, group);
  // A Secret's manifest is the one `k8s.getSecret`, the audited read, answers
  // with: the server's key order, nothing blanked (#1085). `k8s.getManifest`
  // is an ungated read whose Secret the host blanks for every caller (#661,
  // `crates/kube/src/manifest.rs`), so it is only the fallback here, for when
  // that read refuses: redacted again on arrival rather than trusted, shown
  // under this pane's own refusal and Retry.
  const isSecret = !custom && kind === "Secret";
  const yamlState = useLoad<ManifestShown>(openedPanes.has(PANE_YAML), target, async () => {
    if (isSecret) {
      const secret = await getSecret(context, namespace ?? "", name);
      if (secret.yaml !== undefined) return { data: { yaml: secret.yaml } };
      const fallback = await getManifest(context, kind, namespace, name);
      if (fallback.error !== undefined || fallback.yaml === undefined) return { error: fallback.error };
      // Fails closed: on any shape it does not understand the redactor
      // returns an error and no YAML at all.
      const redacted = redactSecretManifest(fallback.yaml);
      return redacted.yaml === undefined
        ? { error: redacted.error }
        : { data: { yaml: redacted.yaml, refusal: secret.error ?? "" } };
    }
    let crd: DynamicGvk | undefined;
    if (custom) {
      const resolved = await resolveCrdGvk(context, kind, group);
      if (resolved.error) return { error: resolved.error };
      crd = resolved.crd;
    }
    const result = await getManifest(context, kind, namespace, name, undefined, crd);
    return result.yaml === undefined ? { error: result.error } : { data: { yaml: result.yaml } };
  });
  // A Secret read again after an inline save (#1128) must not leave this pane
  // on the manifest from before it. Called for every kind; only a Secret
  // ever moves it.
  const readAgainCount = useSecretReadAgain(context, namespace ?? "", name);
  const seenReadAgain = useRef(readAgainCount);
  const reloadYaml = yamlState.reload;
  useEffect(() => {
    if (seenReadAgain.current === readAgainCount) return;
    seenReadAgain.current = readAgainCount;
    reloadYaml?.();
  }, [readAgainCount, reloadYaml]);
  const eventsState = useLoad<{ events: EventSummary[]; truncated?: boolean }>(
    openedPanes.has(PANE_EVENTS),
    target,
    () =>
      listEvents(context, namespace, { kind, name }).then((r) => ({
        data: r.events !== undefined ? { events: r.events, truncated: r.truncated } : undefined,
        error: r.error,
      })),
  );

  // Falls back to the first pane rather than pointing at one that isn't
  // offered — relevant when a kind's panes shrink under a mounted screen, and
  // when the reader promotes a peek that was showing Containers into a tab
  // that has no such pane.
  const active = tabs.some((t) => t.id === activeTab) ? activeTab : PANE_DETAILS;

  return {
    active,
    selectTab,
    yamlPane: <YamlPane state={yamlState} kind={kind} namespace={namespace} name={name} />,
    eventsPane: <EventsPane state={eventsState} kind={kind} namespace={namespace} name={name} />,
  };
}

/** The manifest the YAML pane shows. */
interface ManifestShown {
  yaml: string;
  /** Set when this is a Secret's REDACTED manifest: why `k8s.getSecret`
   *  refused, raw. */
  refusal?: string;
}

/**
 * The manifest, and the notice that says what of a Secret's is not in it.
 *
 * Shared by both screens because it is CONTENT: an editor, a loading line and
 * an error line, drawn the same however wide the surface is. Neither screen
 * restyles it.
 */
function YamlPane({
  state,
  kind,
  namespace,
  name,
}: {
  state: LoadState<ManifestShown>;
  kind: string;
  namespace: string | null;
  name: string;
}) {
  if (state.status === "loading") {
    return <LoadingState label={`Loading ${describeTarget(kind, namespace, name)}'s manifest`} />;
  }
  if (state.status === "error" || state.data === undefined) {
    return (
      <FailureState
        title={`Could not load ${describeTarget(kind, namespace, name)}'s manifest`}
        error={state.error}
        onRetry={state.reload}
      />
    );
  }
  // The height, which the pane got wrong until #331's second round. Three
  // things have to hold together and only the last of them is obvious:
  //
  // - `fill` on the editor. Without it the kit's `CodeEditor` grows with its
  //   content up to `maxHeight`, which defaults to 520px — a little under 28
  //   lines of 12px type at a 1.55 line height, which is exactly where the
  //   manifest was being cut, with the rest of the pane left blank beneath
  //   it. Its own wrapper's `h-full` did not save it: `height` and
  //   `max-height` are different properties, and the cap wins the used height.
  // - a column that owns the pane's height (`h-full`), so the notice and the
  //   editor divide it rather than stack inside an auto-height box.
  // - `min-h-0` on the editor's seat. `fill` resolves to `height: 100%`,
  //   which is nothing at all against a parent whose own height is auto, and
  //   a flex child's default `min-height: auto` refuses to shrink below its
  //   content — the pair of them is what makes the editor scroll internally
  //   instead of pushing the notice off the top.
  //
  // Same slot either way, so the redacted case is one more row in the column
  // rather than a second layout to keep in step.
  return (
    <div data-slot="yaml-editor" className="flex h-full flex-col gap-2">
      {/* Told, not silently shown less: a manifest quietly missing its values
          reads as the manifest the cluster has, and someone comparing it
          against `kubectl get -o yaml` would have no idea why the two
          disagree. Tone "info" is a `status` region rather than an `alert`, so
          it never competes with this pane's own error state for a screen
          reader's attention. */}
      {/* This pane's OWN read refused, so its own refusal and its own retry:
          the Overview makes a separate read, which may have gone through, and
          retrying there would not reload this manifest. */}
      {state.data.refusal !== undefined && (
        <FailureAlert
          title="This Secret's values could not be read, so they are redacted here"
          error={state.data.refusal}
          onRetry={state.reload}
        />
      )}
      <div className="min-h-0 flex-1">
        <CodeEditor value={state.data.yaml} readOnly language="yaml" fill copy ariaLabel={`${name} manifest`} />
      </div>
    </div>
  );
}

const EVENT_COLUMNS: Column<EventSummary>[] = [
  {
    key: "type",
    header: "Type",
    // Both halves of core's one rule for an event, not a literal comparison
    // against "Warning" written here — see `eventVerdict`. A `Badge` used to
    // sit here and could carry only `health` (a single tone on the whole
    // label); it has no dot and no notion of "colour the word but not always",
    // so it could not express the design's `bad` half at all. `StatusPill` is
    // the design's own `Status` component: the dot is always toned by `kind`,
    // and `tinted` colours and bolds the WORD only when `bad` is true — a
    // Warning reads bold and danger-red, a Normal (or any type this cluster
    // invented) reads a plain word beside a neutral dot.
    render: (e) => {
      const { health, bad } = eventVerdict(e.type);
      return <StatusPill status={e.type} kind={health} tinted={bad} />;
    },
  },
  { key: "reason", header: "Reason" },
  { key: "object", header: "Object" },
  { key: "message", header: "Message" },
  { key: "age", header: "Age" },
];

/**
 * A subject's events as the table every detail draws, with a remark above it
 * when the list is only part of the story. An app's resource hands in the
 * events its read carried; {@link EventsPane} loads a built-in one's.
 */
export function EventsTable({ events, notice }: { events: EventSummary[]; notice?: ReactNode }) {
  // `Table` renders `emptyText` itself for a genuinely empty list — an early
  // `return null` here would leave a healthy, event-free object looking like
  // a broken pane instead of a labelled one.
  return (
    <div className="flex h-full min-h-0 flex-col gap-2">
      {notice}
      <div className="min-h-0 flex-1">
        <Table
          columns={EVENT_COLUMNS}
          data={events}
          getRowKey={(e) => e.name}
          emptyText="No events"
        />
      </div>
    </div>
  );
}

/** The subject's events. Shared for the same reason as {@link YamlPane}: a
 *  table of what happened is content, not a layout either screen owns. */
function EventsPane({
  state,
  kind,
  namespace,
  name,
}: {
  state: LoadState<{ events: EventSummary[]; truncated?: boolean }>;
  kind: string;
  namespace: string | null;
  name: string;
}) {
  if (state.status === "loading") {
    return <LoadingState label={`Loading events for ${describeTarget(kind, namespace, name)}`} />;
  }
  if (state.status === "error" || state.data === undefined) {
    return (
      <FailureState
        title={`Could not load events for ${describeTarget(kind, namespace, name)}`}
        error={state.error}
        onRetry={state.reload}
      />
    );
  }
  return (
    <EventsTable
      events={state.data.events}
      notice={
        state.data.truncated && (
          <Alert tone="info" title={`Showing the first ${state.data.events.length.toLocaleString()} events`}>
            More remain on the cluster. This list stops at the shared list row cap.
          </Alert>
        )
      }
    />
  );
}
