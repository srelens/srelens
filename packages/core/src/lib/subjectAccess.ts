import { invokeCapability, type Invoker } from "../transport/transport";

export type SubjectKind = "ServiceAccount" | "User" | "Group";

/** Who a binding grants to. Mirrors `crates/kube/src/subject_access.rs`, as everything here does. */
export interface SubjectRef {
  kind: SubjectKind;
  name: string;
  /** Set for a ServiceAccount only. */
  namespace: string | null;
}

/** One binding that applies to the subject. */
export interface AccessGrant {
  kind: "RoleBinding" | "ClusterRoleBinding";
  name: string;
  /** Where the binding grants. Null means the whole cluster. */
  namespace: string | null;
  roleKind: string;
  roleName: string;
  /** `missing`: the cluster has no such role. `unread`: roles could not be listed. */
  roleState: "found" | "missing" | "unread";
  /** The binding's subjects that matched: the subject itself, or a group it is in. */
  matched: SubjectRef[];
}

/** The verbs allowed on one resource, or one non-resource URL, in one scope. */
export interface AccessPermission {
  /** Null means the whole cluster. */
  namespace: string | null;
  /** Empty for the core group, `*` for every group. */
  group: string;
  /** `pods`, `pods/log`, or `*`. Empty for a non-resource URL. */
  resource: string;
  /** When not empty, only the objects with these names. */
  resourceNames: string[];
  url: string | null;
  /** `grants` holds indexes into {@link SubjectAccess.grants}. */
  verbs: { verb: string; grants: number[] }[];
}

/** A kind the answer needed and could not list, so the answer is incomplete. */
export interface UnreadKind {
  kind: string;
  reason: string;
}

export interface SubjectAccess {
  grants: AccessGrant[];
  permissions: AccessPermission[];
  unread: UnreadKind[];
}

/**
 * What RBAC grants one subject across the cluster, via `k8s.subjectAccess`.
 *
 * `groups` are a User's own, which the cluster does not know. The groups
 * Kubernetes adds itself (`system:authenticated` and the rest) are always
 * included.
 */
export async function subjectAccess(
  context: string,
  subject: SubjectRef,
  groups: string[] = [],
  invoke: Invoker = invokeCapability,
): Promise<{ access?: SubjectAccess; error?: string }> {
  try {
    const access = await invoke<SubjectAccess>("k8s.subjectAccess", {
      context,
      kind: subject.kind,
      name: subject.name,
      namespace: subject.namespace ?? "",
      groups,
    });
    return { access };
  } catch (e) {
    return { error: String(e) };
  }
}

/** Every ServiceAccount, and every User and Group a binding names, via `k8s.rbacSubjects`. */
export async function rbacSubjects(
  context: string,
  invoke: Invoker = invokeCapability,
): Promise<{ subjects?: SubjectRef[]; unread?: UnreadKind[]; error?: string }> {
  try {
    const out = await invoke<{ subjects: SubjectRef[]; unread: UnreadKind[] }>("k8s.rbacSubjects", { context });
    return { subjects: out.subjects, unread: out.unread };
  } catch (e) {
    return { error: String(e) };
  }
}
