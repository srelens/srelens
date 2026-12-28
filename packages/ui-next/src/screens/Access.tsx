import { useMemo, useState, type ReactNode } from "react";
import {
  plural,
  rbacSubjects,
  subjectAccess,
  type AccessGrant,
  type AccessPermission,
  type SubjectAccess,
  type SubjectKind,
  type SubjectRef,
  type UnreadKind,
} from "@srelens/core";
import {
  Button,
  Combobox,
  EmptyState,
  FilterBar,
  LoadingState,
  MultiSelect,
  Screen,
  StatusPill,
  Table,
  Tabs,
  filterTableData,
  type Column,
} from "@srelens/ui-kit";
import { parseAccessRoute } from "../lib/accessRoute";
import { useActiveContext } from "../lib/clusters";
import { ContextLabel } from "../lib/contextLabel";
import { FailureAlert, FailureState } from "../lib/errorCopy";
import { describe } from "../lib/routes";
import { openTab, useTabs } from "../lib/tabsStore";
import { useResource } from "../lib/useResource";
import { ObjectLink, scopeText, subjectLabel, unreadKinds } from "./accessParts";
import { NoClusterScreen, PausedClusterScreen } from "./resourceShell";
import { WhoCan } from "./WhoCan";

const KINDS: { id: SubjectKind; label: string }[] = [
  { id: "ServiceAccount", label: "ServiceAccounts" },
  { id: "User", label: "Users" },
  { id: "Group", label: "Groups" },
];

/** What each kind's answer leaves out, beyond the line every kind shares. */
const CAVEAT: Record<SubjectKind, string> = {
  ServiceAccount: "",
  User: " The cluster does not know which groups a user is in, so add them here.",
  Group: " A member also holds what their own name and their other groups are granted.",
};

/** What was typed, as a subject of this kind, or null when it cannot be one. */
function typedSubject(kind: SubjectKind, typed: string): SubjectRef | null {
  if (kind !== "ServiceAccount") return { kind, name: typed, namespace: null };
  const [namespace, name, ...rest] = typed.split("/");
  return namespace && name && rest.length === 0 ? { kind, name, namespace } : null;
}

/** The verbs with a column of their own; any other is named in Other. */
const VERBS = ["get", "list", "watch", "create", "update", "patch", "delete"];

/**
 * `/access` — what RBAC grants one ServiceAccount, User or Group, and which
 * binding grants it; or, the other way round, who may do one thing (#157).
 * `/access/<namespace>/<name>` is that ServiceAccount's answer and no other.
 *
 * Read once per question rather than watched: it is four cluster-wide lists,
 * and an audit is a question asked and answered.
 */
export function Access({ route }: { route: string }) {
  const context = useActiveContext();
  const { workspace } = useTabs();
  const title = describe(route, context?.name).title;
  if (!context) return <NoClusterScreen title={title} noun="RBAC subjects" />;
  if (workspace.pausedClusters?.includes(context.stableId)) {
    return <PausedClusterScreen title={title} noun="RBAC subjects" context={context} />;
  }
  const named = parseAccessRoute(route);
  return (
    <Screen title={title} eyebrow={<ContextLabel context={context} />} fill>
      {/* Keyed by cluster: a subject chosen on one means nothing on the next. */}
      {named
        ? <NamedAccount key={context.stableId} cluster={context.name} subject={named} />
        : <AccessExplorer key={context.stableId} cluster={context.name} />}
    </Screen>
  );
}

/**
 * The account a route names. It has no pickers: the tab's title and what the
 * assistant is told come from the route, and would go on naming this account.
 */
function NamedAccount({ cluster, subject }: { cluster: string; subject: SubjectRef }) {
  return (
    <>
      <div className="rule-b flex shrink-0 flex-wrap items-center justify-between gap-2 px-3 py-2">
        <span className="min-w-0 truncate text-[0.8125rem]">{`${subject.kind} ${subjectLabel(subject)}`}</span>
        <Button variant="outline" onClick={() => openTab("/access", { clusterName: cluster })}>Look up another account</Button>
      </div>
      <Scope kind={subject.kind} />
      <SubjectAnswer cluster={cluster} subject={subject} groups={[]} />
    </>
  );
}

/** What the answer covers. */
function Scope({ kind }: { kind: SubjectKind }) {
  return (
    <p className="rule-b shrink-0 px-3 py-2 text-[0.8125rem] text-muted">
      What RBAC grants. A cloud IAM, a webhook or another authorizer can allow more.{CAVEAT[kind]}
    </p>
  );
}

const QUESTIONS = [
  { id: "subject", label: "What can they do?" },
  { id: "action", label: "Who can do this?" },
];

function AccessExplorer({ cluster }: { cluster: string }) {
  const [question, setQuestion] = useState("subject");
  const questions = (
    <Tabs tabs={QUESTIONS} active={question} onChange={setQuestion} label="Question" variant="segmented" mode="radio" />
  );
  return question === "action"
    ? <WhoCan cluster={cluster}>{questions}</WhoCan>
    : <SubjectExplorer cluster={cluster}>{questions}</SubjectExplorer>;
}

/** `children` is the choice of question, which leads this one's controls. */
function SubjectExplorer({ cluster, children }: { cluster: string; children: ReactNode }) {
  const [kind, setKind] = useState<SubjectKind>("ServiceAccount");
  const [subject, setSubject] = useState<SubjectRef | null>(null);
  const [groups, setGroups] = useState<string[]>([]);

  const known = useResource(async () => {
    const out = await rbacSubjects(cluster);
    if (!out.subjects) throw new Error(out.error);
    return { subjects: out.subjects, unread: out.unread ?? [] };
  }, [cluster]);
  const subjects = useMemo(() => known.data?.subjects ?? [], [known.data]);
  const ofKind = useMemo(() => subjects.filter((s) => s.kind === kind), [subjects, kind]);
  const groupOptions = useMemo(
    () => subjects.filter((s) => s.kind === "Group").map((s) => ({ value: s.name })),
    [subjects],
  );
  const options = useMemo(() => {
    const listed = ofKind.map((s) => ({ value: subjectLabel(s) }));
    // One that was typed in may be in no list.
    const own = subject && subjectLabel(subject);
    return own && !listed.some((o) => o.value === own) ? [{ value: own }, ...listed] : listed;
  }, [ofKind, subject]);
  const noun = KINDS.find((k) => k.id === kind)!.label;
  // Users and Groups are read from bindings alone, so a refused ServiceAccount
  // list hides none of them.
  const refused = known.data?.unread.some((u) => u.kind !== "ServiceAccount" || kind === "ServiceAccount");

  return (
    <>
      <div className="rule-b flex shrink-0 flex-wrap items-center gap-2 px-3 py-2">
        {children}
        <Tabs
          tabs={KINDS}
          active={kind}
          onChange={(id) => {
            setKind(id as SubjectKind);
            setSubject(null);
            setGroups([]);
          }}
          label="Subject kind"
          variant="segmented"
          mode="radio"
        />
        {(known.data || subject) && (
          <Combobox
            ariaLabel="Subject"
            value={subject ? subjectLabel(subject) : ""}
            onValueChange={(label) => {
              if (subject && label === subjectLabel(subject)) return;
              setSubject(ofKind.find((s) => subjectLabel(s) === label) ?? typedSubject(kind, label));
              // The groups were said of the subject before, not of this one.
              setGroups([]);
            }}
            options={options}
            // Most users reach a cluster only through their groups, so no
            // binding names them; a ServiceAccount may be in a refused list.
            custom={(typed) => (typedSubject(kind, typed) ? `Use ${typed}` : null)}
            // A refused list leaves the count unknown, so none is given.
            placeholder={refused || ofKind.length === 0 ? `Choose a ${kind}` : `Choose from ${plural(ofKind.length, kind)}`}
            searchPlaceholder={kind === "ServiceAccount" ? "Search, or type namespace/name" : "Search, or type any name"}
          />
        )}
        {kind === "User" && subject && (
          <MultiSelect
            ariaLabel="Groups this user is in"
            options={groupOptions}
            selection={groups}
            onChange={setGroups}
            placeholder="Add groups"
            searchPlaceholder="Search groups"
            selectAll={false}
          />
        )}
      </div>
      <Scope kind={kind} />
      {!subject && known.data && known.data.unread.length > 0 && (
        <FailureAlert
          title={`Could not list ${unreadKinds(known.data.unread)}, so some subjects are missing`}
          error={known.data.unread[0].reason}
          onRetry={known.reload}
          retryLabel="Retry subjects"
          className="mx-3 my-2"
        />
      )}
      {subject ? (
        // Keyed by the question, so an answer never stands under another one.
        <SubjectAnswer
          key={JSON.stringify([subject, groups])}
          cluster={cluster}
          subject={subject}
          groups={groups}
        />
      ) : known.status === "loading" ? (
        <LoadingState label="Listing subjects" className="flex-1" />
      ) : known.status === "error" ? (
        <FailureState title="Subjects could not be listed" error={known.error} onRetry={known.reload} className="my-auto" />
      ) : ofKind.length === 0 ? (
        <EmptyState
          title={
            refused ? `No ${noun} could be listed`
              : kind === "ServiceAccount" ? "This cluster has no ServiceAccounts"
              : `No binding names a ${kind}`
          }
          hint={refused
            ? "This context is not allowed to read them, or the read failed."
            : kind === "ServiceAccount" ? undefined : `Kubernetes keeps no list of ${noun}, so only those in a binding are offered. Type any other name above.`}
          className="flex-1"
        />
      ) : (
        <EmptyState
          title={`Choose a ${kind}`}
          hint="Its permissions appear here, with the binding that grants each one."
          className="flex-1"
        />
      )}
    </>
  );
}

function SubjectAnswer({ cluster, subject, groups }: { cluster: string; subject: SubjectRef; groups: string[] }) {
  const answer = useResource(async () => {
    const out = await subjectAccess(cluster, subject, groups);
    if (!out.access) throw new Error(out.error);
    return out.access;
  }, []);
  if (answer.status === "error") {
    return <FailureState title="Access could not be read" error={answer.error} onRetry={answer.reload} className="my-auto" />;
  }
  if (!answer.data) return <LoadingState label="Reading roles and bindings" className="flex-1" />;
  return <Answer cluster={cluster} subject={subject} groups={groups} access={answer.data} onRetry={answer.reload} />;
}

function Answer({
  cluster,
  subject,
  groups,
  access,
  onRetry,
}: {
  cluster: string;
  subject: SubjectRef;
  groups: string[];
  access: SubjectAccess;
  onRetry: () => void;
}) {
  const { grants, unread } = access;
  // Whether a row is this subject's own, by name or through a group the reader
  // added, or only what a built-in group brings every account.
  const own = (p: AccessPermission) =>
    grantsOf(p).some((i) =>
      grants[i].matched.some((s) => !throughGroup(s, subject.kind) || groups.includes(s.name)));
  // Its own first, URLs last: every account holds the same dozen discovery
  // URLs, and they would otherwise fill the first screen of every answer.
  const permissions = useMemo(() => {
    const rank = (p: AccessPermission) => (own(p) ? 0 : 2) + (p.url !== null ? 1 : 0);
    return [...access.permissions].sort((a, b) => rank(a) - rank(b));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [access, subject.kind, groups]);
  const [view, setView] = useState("permissions");
  const [filter, setFilter] = useState("");
  const permissionCols = useMemo(() => permissionColumns(grants, cluster), [grants, cluster]);
  const bindingCols = useMemo(() => bindingColumns(cluster, subject.kind), [cluster, subject.kind]);
  const shownPermissions = useMemo(
    () => filterTableData(permissions, permissionCols, filter, null, false),
    [permissions, permissionCols, filter],
  );
  const shownGrants = useMemo(
    () => filterTableData(grants, bindingCols, filter, null, false),
    [grants, bindingCols, filter],
  );
  const nothing = unread.length > 0 ? "Nothing found in what could be read" : "RBAC grants this subject nothing";

  return (
    <>
      {unread.length > 0 && (
        <FailureAlert
          title={`Could not list ${unreadKinds(unread)}, so this answer is incomplete`}
          error={unread[0].reason}
          onRetry={onRetry}
          className="mx-3 my-2"
        />
      )}
      <FilterBar
        value={filter}
        onValueChange={setFilter}
        label={`Filter ${view}`}
        placeholder="Filter by resource, verb, namespace or binding"
      >
        <Tabs
          tabs={[
            { id: "permissions", label: `Permissions (${permissions.length})` },
            { id: "bindings", label: `Bindings (${grants.length})` },
          ]}
          active={view}
          onChange={setView}
          label="Answer view"
          variant="segmented"
        />
      </FilterBar>
      <div className="scroll min-h-0 flex-1">
        {view === "permissions" ? (
          <Table
            columns={permissionCols}
            data={shownPermissions}
            getRowKey={permissionKey}
            rowGroup={(p) => (own(p)
              ? { key: "own", label: "Granted to this subject" }
              : { key: "built-in", label: "Granted through a built-in group" })}
            emptyText={permissions.length > 0 ? "No matching permissions" : nothing}
          />
        ) : (
          <Table
            columns={bindingCols}
            data={shownGrants}
            getRowKey={(g) => `${g.kind}/${g.namespace ?? ""}/${g.name}`}
            emptyText={grants.length > 0 ? "No matching bindings" : nothing}
          />
        )}
      </div>
    </>
  );
}

const permissionKey = (p: AccessPermission) =>
  JSON.stringify([p.namespace, p.group, p.resource, p.url, p.resourceNames]);

function groupText(p: AccessPermission): string {
  if (p.url !== null) return "URL";
  if (p.group === "*") return "every API group";
  return p.group || "core";
}

/** The API group, and the only objects covered when a rule names them. */
const coveredText = (p: AccessPermission) =>
  p.resourceNames.length > 0 ? `${groupText(p)} · only ${p.resourceNames.join(", ")}` : groupText(p);

/** The bindings that allow `verb` on this row, itself or through `*`. */
function allowedBy(p: AccessPermission, verb: string): number[] {
  const found = p.verbs.filter((v) => v.verb === verb || v.verb === "*").flatMap((v) => v.grants);
  return [...new Set(found)];
}

const grantsOf = (p: AccessPermission) => [...new Set(p.verbs.flatMap((v) => v.grants))].sort((a, b) => a - b);

const otherVerbs = (p: AccessPermission) =>
  p.verbs.filter((v) => !VERBS.includes(v.verb)).map((v) => (v.verb === "*" ? "every verb" : v.verb)).join(", ");

/** How many bindings a permission row links before it counts the rest. */
const LINKED_GRANTS = 2;

function permissionColumns(grants: AccessGrant[], cluster: string): Column<AccessPermission>[] {
  const names = (indexes: number[]) => indexes.map((i) => grants[i].name).join(", ");
  return [
    {
      key: "resource",
      header: "Resource",
      render: (p) => (
        <span className="block min-w-36">
          <span className="block font-medium">{p.url ?? (p.resource === "*" ? "every resource" : p.resource)}</span>
          {/* One line, however many names: `Table` virtualizes on one row height. */}
          <span className="block max-w-72 truncate text-xs text-muted" title={coveredText(p)}>{coveredText(p)}</span>
        </span>
      ),
      getValue: (p) => [p.url ?? p.resource, groupText(p), ...p.resourceNames].join(" "),
    },
    {
      key: "scope",
      header: "Scope",
      render: (p) => <span className="path">{scopeText(p.namespace)}</span>,
      getValue: (p) => scopeText(p.namespace),
    },
    ...VERBS.map((verb): Column<AccessPermission> => ({
      key: verb,
      header: verb,
      render: (p) => {
        const by = allowedBy(p, verb);
        if (by.length === 0) return <span className="text-faint" aria-label="no">·</span>;
        const said = `${verb}: granted by ${names(by)}`;
        return <span role="img" aria-label={said} title={said}>✓</span>;
      },
      getValue: (p) => (allowedBy(p, verb).length > 0 ? verb : ""),
    })),
    {
      key: "other",
      header: "Other verbs",
      render: (p) => otherVerbs(p) || <span className="text-faint">—</span>,
      getValue: otherVerbs,
    },
    {
      key: "grants",
      header: "Granted by",
      sortable: false,
      render: (p) => {
        const all = grantsOf(p);
        return (
          <span className="flex items-center gap-2">
            {all.slice(0, LINKED_GRANTS).map((i) => (
              <ObjectLink key={i} kind={grants[i].kind} namespace={grants[i].namespace} name={grants[i].name} cluster={cluster} />
            ))}
            {all.length > LINKED_GRANTS && (
              <span className="text-xs text-muted" title={names(all)}>+{all.length - LINKED_GRANTS} more</span>
            )}
          </span>
        );
      },
      getValue: (p) => names(grantsOf(p)),
    },
  ];
}

/** Whether a match came through a group the subject is in, rather than by its own name. */
const throughGroup = (matched: SubjectRef, asked: SubjectKind) => matched.kind === "Group" && asked !== "Group";

function bindingColumns(cluster: string, asked: SubjectKind): Column<AccessGrant>[] {
  const matchedText = (g: AccessGrant) =>
    g.matched.map((s) => (throughGroup(s, asked) ? `through group ${s.name}` : "named directly")).join(", ");
  return [
    {
      key: "name",
      header: "Binding",
      render: (g) => (
        <span className="block min-w-36">
          <ObjectLink kind={g.kind} namespace={g.namespace} name={g.name} cluster={cluster} />
          <span className="block text-xs text-muted">{g.kind}</span>
        </span>
      ),
      getValue: (g) => `${g.name} ${g.kind}`,
    },
    {
      key: "scope",
      header: "Scope",
      render: (g) => <span className="path">{scopeText(g.namespace)}</span>,
      getValue: (g) => scopeText(g.namespace),
    },
    {
      key: "role",
      header: "Role",
      render: (g) => (
        <span className="block min-w-36">
          {g.roleState === "missing" ? (
            <>
              <span className="block">{g.roleName}</span>
              <StatusPill status="Role not found" kind="warning" />
            </>
          ) : (
            <>
              <ObjectLink
                kind={g.roleKind}
                namespace={g.roleKind === "Role" ? g.namespace : null}
                name={g.roleName}
                cluster={cluster}
              />
              <span className="block text-xs text-muted">
                {g.roleKind}{g.roleState === "unread" ? " · rules could not be read" : ""}
              </span>
            </>
          )}
        </span>
      ),
      getValue: (g) => `${g.roleName} ${g.roleKind}`,
    },
    {
      key: "matched",
      header: "Applies",
      render: matchedText,
      getValue: matchedText,
    },
  ];
}
