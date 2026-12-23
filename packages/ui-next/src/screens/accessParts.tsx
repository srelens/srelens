import { plural, type SubjectRef, type UnreadKind } from "@srelens/core";
import { Button } from "@srelens/ui-kit";
import { detailRoute } from "../lib/detailRoute";
import { openTab } from "../lib/tabsStore";

/** A ServiceAccount is only itself with its namespace; the others have none. */
export const subjectLabel = (s: SubjectRef) => (s.namespace ? `${s.namespace}/${s.name}` : s.name);

/** How many namespaces a refused list names before it counts the rest. */
const NAMED = 3;

/** "ClusterRoleBindings, Roles", for a sentence about lists that were refused; "Roles in prod" when others were read. */
export function unreadKinds(unread: UnreadKind[]): string {
  const said = unread.map(({ kind, namespaces }) => {
    if (namespaces.length === 0) return `${kind}s`;
    const more = namespaces.length - NAMED;
    const named = namespaces.slice(0, NAMED).join(", ");
    return `${kind}s in ${named}${more > 0 ? ` and ${plural(more, "more namespace")}` : ""}`;
  });
  return said.join(unread.some((u) => u.namespaces.length > 0) ? "; " : ", ");
}

export const scopeText = (namespace: string | null) => namespace ?? "Whole cluster";

export function ObjectLink({ kind, namespace, name, cluster }: { kind: string; namespace: string | null; name: string; cluster: string }) {
  const label = `Open ${kind} ${name}`;
  return (
    <Button
      type="button"
      variant="link"
      className="max-w-full truncate text-left"
      title={label}
      aria-label={label}
      onClick={() => openTab(detailRoute(kind, namespace, name, { cluster }), { clusterName: cluster })}
    >
      {name}
    </Button>
  );
}
