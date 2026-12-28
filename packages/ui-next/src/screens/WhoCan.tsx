import { useMemo, useState, type ReactNode } from "react";
import {
  listApiKinds,
  listNamespaces,
  plural,
  whoCan,
  type AccessAction,
  type ApiKind,
  type SubjectRef,
  type WhoCan as WhoCanAnswer,
} from "@srelens/core";
import {
  Combobox,
  EmptyState,
  FilterBar,
  LoadingState,
  Table,
  filterTableData,
  type Column,
} from "@srelens/ui-kit";
import { FailureAlert, FailureState } from "../lib/errorCopy";
import { useResource } from "../lib/useResource";
import { ObjectLink, scopeText, subjectLabel, unreadKinds } from "./accessParts";

/** The API's verbs, then the three that let someone gain access they lack. */
const VERBS = [
  "get", "list", "watch", "create", "update", "patch", "delete", "deletecollection",
  "bind", "escalate", "impersonate",
].map((value) => ({ value }));

/**
 * Subresources worth auditing, by API group and parent. Discovery as
 * `listApiKinds` reads it names only what can be listed.
 *
 * ponytail: a fixed list. Read the cluster's own subresources if one that
 * matters is missing, such as a custom resource's.
 */
const SUBRESOURCES: Record<string, string[]> = {
  "/pods": ["attach", "ephemeralcontainers", "eviction", "exec", "log", "portforward", "proxy"],
  "/services": ["proxy"],
  "/nodes": ["proxy"],
  "/serviceaccounts": ["token"],
  "apps/deployments": ["scale"],
  "apps/statefulsets": ["scale"],
};

type Resource = Pick<AccessAction, "group" | "resource"> & { clusterScoped: boolean };

/** As kubectl spells it: `pods/exec`, `deployments.apps/scale`. */
function resourceName({ group, resource }: Resource): string {
  const [plural, ...sub] = resource.split("/");
  return [group ? `${plural}.${group}` : plural, ...sub].join("/");
}

function resourcesOf(kinds: ApiKind[]): Map<string, Resource> {
  const served = kinds.flatMap((k): Resource[] =>
    [k.plural, ...(SUBRESOURCES[`${k.group}/${k.plural}`] ?? []).map((sub) => `${k.plural}/${sub}`)]
      .map((resource) => ({ group: k.group, resource, clusterScoped: !k.namespaced })));
  // Not objects, so not discovered: what `impersonate` is granted on.
  const identities = ["users", "groups"].map((resource) => ({ group: "", resource, clusterScoped: true }));
  return new Map(
    [...served, ...identities]
      .map((r): [string, Resource] => [resourceName(r), r])
      .sort(([a], [b]) => a.localeCompare(b)),
  );
}

/** Who RBAC allows one verb on one resource (#157). `children` leads the controls. */
export function WhoCan({ cluster, children }: { cluster: string; children: ReactNode }) {
  const [verb, setVerb] = useState("");
  const [chosen, setChosen] = useState("");
  const [namespace, setNamespace] = useState("");
  const kinds = useResource(() => listApiKinds(cluster), [cluster]);
  const namespaces = useResource(async () => {
    const out = await listNamespaces(cluster);
    if (!out.namespaces) throw new Error(out.error);
    return out.namespaces;
  }, [cluster]);
  const resources = useMemo(() => resourcesOf(kinds.data ?? []), [kinds.data]);
  const resource = resources.get(chosen);
  // A RoleBinding may refer to a ClusterRole, so `bind` can be allowed in one namespace.
  const inNamespace = !resource?.clusterScoped || (verb === "bind" && chosen === "clusterroles.rbac.authorization.k8s.io");
  const narrows = !!namespaces.data?.length && inNamespace;
  const action: AccessAction | null =
    verb && resource
      ? { verb, group: resource.group, resource: resource.resource, namespace: narrows ? namespace : "" }
      : null;

  return (
    <>
      <div className="rule-b flex shrink-0 flex-wrap items-center gap-2 px-3 py-2">
        {children}
        <Combobox
          ariaLabel="Verb"
          value={verb}
          onValueChange={setVerb}
          options={VERBS}
          placeholder="Choose a verb"
          searchPlaceholder="Search verbs"
        />
        {kinds.data && (
          <Combobox
            ariaLabel="Resource"
            value={chosen}
            onValueChange={setChosen}
            options={[...resources.keys()].map((value) => ({ value }))}
            placeholder="Choose a resource"
            searchPlaceholder="Search resources"
          />
        )}
        {narrows && (
          <Combobox
            ariaLabel="Namespace"
            value={namespace}
            onValueChange={setNamespace}
            options={[{ value: "", label: "Any namespace" }, ...namespaces.data!.map((value) => ({ value }))]}
            searchPlaceholder="Search namespaces"
          />
        )}
      </div>
      <p className="rule-b shrink-0 px-3 py-2 text-[0.8125rem] text-muted">
        Who RBAC allows. A cloud IAM, a webhook or another authorizer can allow more. The cluster does not know who is in a group.
      </p>
      {inNamespace && namespaces.status === "error" && (
        <FailureAlert
          title="Could not list namespaces, so this covers every one"
          error={namespaces.error}
          onRetry={namespaces.reload}
          className="mx-3 my-2"
        />
      )}
      {kinds.status === "loading" ? (
        <LoadingState label="Listing resources" className="flex-1" />
      ) : kinds.status === "error" ? (
        <FailureState title="Resources could not be listed" error={kinds.error} onRetry={kinds.reload} className="my-auto" />
      ) : action ? (
        // Keyed by the question, so an answer never stands under another one.
        <ActionAnswer key={JSON.stringify(action)} cluster={cluster} action={action} />
      ) : (
        <EmptyState
          title="Choose a verb and a resource"
          hint="Everyone allowed to do it appears here, with the binding that allows it."
          className="flex-1"
        />
      )}
    </>
  );
}

function ActionAnswer({ cluster, action }: { cluster: string; action: AccessAction }) {
  const answer = useResource(async () => {
    const out = await whoCan(cluster, action);
    if (!out.answer) throw new Error(out.error);
    return out.answer;
  }, []);
  if (answer.status === "error") {
    return <FailureState title="Who can do this could not be read" error={answer.error} onRetry={answer.reload} className="my-auto" />;
  }
  if (!answer.data) return <LoadingState label="Reading roles and bindings" className="flex-1" />;
  return <Allowed cluster={cluster} answer={answer.data} onRetry={answer.reload} />;
}

/** One subject, through one binding: a subject two bindings name has two rows. */
interface Row {
  subject: SubjectRef;
  grant: WhoCanAnswer["grants"][number];
}

function Allowed({ cluster, answer, onRetry }: { cluster: string; answer: WhoCanAnswer; onRetry: () => void }) {
  const { grants, unread } = answer;
  const [filter, setFilter] = useState("");
  const rows = useMemo(
    () => grants
      .flatMap((grant) => grant.matched.map((subject): Row => ({ subject, grant })))
      // Every cluster has a screenful of its own controllers, which would
      // otherwise stand before the accounts someone added.
      .sort((a, b) => Number(isBuiltIn(a)) - Number(isBuiltIn(b))),
    [grants],
  );
  const subjects = useMemo(() => new Set(rows.map((r) => subjectKey(r.subject))).size, [rows]);
  const columns = useMemo(() => rowColumns(cluster), [cluster]);
  const shown = useMemo(() => filterTableData(rows, columns, filter, null, false), [rows, columns, filter]);
  const nobody = unread.length > 0 ? "No one found in what could be read" : "RBAC allows this to no one";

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
        label="Filter subjects"
        placeholder="Filter by subject, namespace, binding or role"
      >
        {unread.length === 0 && <span className="text-xs text-muted">{plural(subjects, "subject")}</span>}
      </FilterBar>
      <div className="scroll min-h-0 flex-1">
        <Table
          columns={columns}
          data={shown}
          getRowKey={(r) => JSON.stringify([subjectKey(r.subject), r.grant.kind, r.grant.namespace, r.grant.name])}
          rowGroup={(r) => (isBuiltIn(r)
            ? { key: "built-in", label: "Kubernetes' own components" }
            : { key: "added", label: "Subjects" })}
          emptyText={rows.length > 0 ? "No matching subjects" : nobody}
        />
      </div>
    </>
  );
}

/**
 * One of Kubernetes' own components, holding the role Kubernetes made for it.
 *
 * Narrow on purpose: these rows come last, so a wrong yes hides a finding and
 * a wrong no only lists a component early. Someone added to such a binding, a
 * binding remade with another role, and every group (`system:unauthenticated`
 * is anyone at all) stay with the rest.
 */
const isBuiltIn = ({ subject, grant }: Row) =>
  grant.kind === "ClusterRoleBinding"
  && grant.roleKind === "ClusterRole"
  && grant.roleName === grant.name
  && (subject.kind === "ServiceAccount"
    ? subject.namespace === "kube-system" && grant.name === `system:controller:${subject.name}`
    : subject.kind === "User" && COMPONENT_BINDINGS.get(grant.name) === subject.name);

/** The user each of Kubernetes' own bindings names, by binding. */
const COMPONENT_BINDINGS = new Map([
  ["system:kube-controller-manager", "system:kube-controller-manager"],
  ["system:kube-scheduler", "system:kube-scheduler"],
  ["system:volume-scheduler", "system:kube-scheduler"],
  ["system:node-proxier", "system:kube-proxy"],
]);

const subjectKey = (s: SubjectRef) => JSON.stringify([s.kind, s.namespace, s.name]);

const objectsText = ({ grant }: Row) =>
  grant.resourceNames.length > 0 ? `only ${grant.resourceNames.join(", ")}` : "all";

// Two lines in every row and never three: `Table` virtualizes on one row height.
function rowColumns(cluster: string): Column<Row>[] {
  return [
    {
      key: "subject",
      header: "Subject",
      render: ({ subject }) => (
        <span className="block min-w-36">
          <span className="block font-medium">{subjectLabel(subject)}</span>
          <span className="block text-xs text-muted">{subject.kind}</span>
        </span>
      ),
      getValue: ({ subject }) => `${subjectLabel(subject)} ${subject.kind}`,
    },
    {
      key: "scope",
      header: "Scope",
      render: ({ grant }) => <span className="path">{scopeText(grant.namespace)}</span>,
      getValue: ({ grant }) => scopeText(grant.namespace),
    },
    {
      key: "objects",
      header: "Objects",
      render: (r) => <span className="block max-w-72 truncate" title={objectsText(r)}>{objectsText(r)}</span>,
      getValue: objectsText,
    },
    {
      key: "binding",
      header: "Allowed by",
      render: ({ grant }) => (
        <span className="block min-w-36">
          <ObjectLink kind={grant.kind} namespace={grant.namespace} name={grant.name} cluster={cluster} />
          <span className="block text-xs text-muted">{grant.kind}</span>
        </span>
      ),
      getValue: ({ grant }) => `${grant.name} ${grant.kind}`,
    },
    {
      key: "role",
      header: "Role",
      render: ({ grant }) => (
        <span className="block min-w-36">
          <ObjectLink
            kind={grant.roleKind}
            namespace={grant.roleKind === "Role" ? grant.namespace : null}
            name={grant.roleName}
            cluster={cluster}
          />
          <span className="block text-xs text-muted">{grant.roleKind}</span>
        </span>
      ),
      getValue: ({ grant }) => `${grant.roleName} ${grant.roleKind}`,
    },
  ];
}
