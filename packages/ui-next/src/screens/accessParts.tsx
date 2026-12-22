import type { SubjectRef, UnreadKind } from "@srelens/core";
import { Button } from "@srelens/ui-kit";
import { detailRoute } from "../lib/detailRoute";
import { openTab } from "../lib/tabsStore";

/** A ServiceAccount is only itself with its namespace; the others have none. */
export const subjectLabel = (s: SubjectRef) => (s.namespace ? `${s.namespace}/${s.name}` : s.name);

/** "ClusterRoleBindings, Roles", for a sentence about lists that were refused. */
export const unreadKinds = (unread: UnreadKind[]) => unread.map((u) => `${u.kind}s`).join(", ");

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
