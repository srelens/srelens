export interface AccessRouteParts {
  kind: "ServiceAccount";
  namespace: string;
  name: string;
}

/**
 * The access explorer opened on one ServiceAccount (#157). Only that kind has a
 * page to open it from: Users and Groups are not objects in Kubernetes.
 */
export function accessRoute(namespace: string, name: string): string {
  return `/access/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}`;
}

/** The inverse, or `null` for a route that names no whole subject, such as `/access`. */
export function parseAccessRoute(route: string): AccessRouteParts | null {
  const [empty, prefix, namespace, name, ...rest] = route.split("/");
  if (empty !== "" || prefix !== "access" || !namespace || !name || rest.length > 0) return null;
  try {
    return { kind: "ServiceAccount", namespace: decodeURIComponent(namespace), name: decodeURIComponent(name) };
  } catch {
    // Routes are restored from storage and parsed during render, so a
    // malformed escape has to be an answer rather than a throw.
    return null;
  }
}
