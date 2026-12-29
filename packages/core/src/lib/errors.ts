/**
 * User-facing error formatting.
 *
 * Backend capability errors reach the UI as raw strings — e.g. the
 * `CapabilityError` Display prefix (`handler error: …`) wrapped around a
 * hand-written message like `list namespaces timed out`. Rendering those
 * verbatim looks broken and tells the user nothing actionable.
 *
 * `describeError` turns a raw error into a short title + an actionable detail,
 * classifying the common cluster-connectivity failure modes. Everything is
 * pure and string-based, so it works for both thrown `Error`s and the
 * `{ error: string }` shapes the lib layer returns.
 */

import { parseClusterLoginRequired } from "./clusterLogin";
import { isTauri } from "../transport/platform";

export interface FriendlyError {
  /** Short, human headline for the failure. */
  title: string;
  /** One or two sentences on what happened and what to check. */
  detail: string;
  /** The original message, cleaned of internal prefixes — kept for diagnostics. */
  raw: string;
}

/** The system a caller actually contacted when it received the error. */
export type ErrorDomain = "cluster" | "http" | "local";

export interface DescribeErrorOptions {
  /** Cluster calls remain the default so existing callers keep their guidance. */
  domain?: ErrorDomain;
}

/**
 * The two wrappers that get printed in front of a message on the way here,
 * neither of which is news to anyone:
 *
 * - `handler error:` is `CapabilityError`'s Display prefix.
 * - `Error:` is what `String()` puts in front of an `Error`'s message, and
 *   `{ error: String(e) }` is how every lib wrapper — `podCount`,
 *   `getManifest`, `clusters` — reports a rejection. The two stack, so what
 *   actually arrived at the cluster overview's Fleet rows was
 *   `Error: handler error: ApiError: …`; with the pattern anchored and applied
 *   once, that leading `Error: ` was enough to stop the handler prefix
 *   matching at all, and the whole string went to the reader verbatim.
 *
 * Both need their colon, so a message that merely opens with the word — an
 * apiserver's `ApiError: …`, a manifest's `Errors were found …` — is left
 * whole. Nothing further is stripped: the rest is what the cluster said.
 */
const NOISE_PREFIX = /^\s*(?:handler error|Error):\s*/i;

/** Normalize any thrown value to a clean message, stripping internal prefixes. */
export function cleanErrorMessage(input: unknown): string {
  let raw = input instanceof Error ? input.message : String(input ?? "");
  // Until it stops changing, rather than once: the wrappers nest, and a single
  // pass leaves whichever one was outermost standing in front of the message.
  for (let stripped = raw.replace(NOISE_PREFIX, ""); stripped !== raw; stripped = raw.replace(NOISE_PREFIX, "")) {
    raw = stripped;
  }
  return raw.trim();
}

/** What an apiserver Forbidden message refused: the verb, the resource, and where. */
export interface ForbiddenParts {
  verb: string;
  resource: string;
  /** "in <namespace>" or "at the cluster scope" — only ever what the message said. */
  where: string;
}

/**
 * Parse an apiserver Forbidden message into the verb, resource, and namespace
 * (or cluster scope) it refused. Returns null when the text doesn't match the
 * standard shape.
 */
export function parseForbidden(raw: string): ForbiddenParts | null {
  // Split from one pattern into two passes: the alternation of two lazy
  // dot-alls made a message that never completes either branch quadratic
  // (js/polynomial-redos, #49). API error text is not length-bounded.
  const m = /cannot (\w+) resource "([^"]+)"/.exec(raw);
  if (!m) return null;
  const [, verb, resource] = m;
  const rest = raw.slice(m.index + m[0].length);

  // Both markers are checked explicitly, and neither means null. The message
  // has to SAY where it applies: a truncated or aggregated-API error carries
  // the prefix without a scope, and defaulting such a message to "at the
  // cluster scope" would state something the apiserver never said, while
  // hiding the generic RBAC guidance describeError would otherwise give.
  // Namespace is tried first, matching the order of the alternation this
  // replaced, so a message carrying both reads as namespaced.
  const namespace = /in the namespace "([^"]+)"/.exec(rest)?.[1];
  if (namespace) return { verb, resource, where: `in ${namespace}` };
  if (rest.includes("at the cluster scope")) return { verb, resource, where: "at the cluster scope" };
  return null;
}

/**
 * The sentence for one verb refused on one or more resources in one place —
 * one sentence for several refusals, so a screen fanned out over five kinds
 * that one RoleBinding denies does not say it five times (#701).
 */
export function forbiddenSentence(verb: string, resources: string[], where: string): string {
  const list =
    resources.length < 2 ? (resources[0] ?? "") : `${resources.slice(0, -1).join(", ")} and ${resources.at(-1)}`;
  return `You don't have permission to ${verb} ${list} ${where}.`;
}

/**
 * Parse an apiserver Forbidden message into an actionable sentence naming the
 * verb, resource, and namespace (or cluster scope). Returns null when the text
 * doesn't match the standard shape.
 */
export function describeForbidden(raw: string): string | null {
  const parts = parseForbidden(raw);
  return parts ? forbiddenSentence(parts.verb, [parts.resource], parts.where) : null;
}

/**
 * The ServiceAccount's namespace named in a Forbidden error, if the denied user
 * is a service account (`system:serviceaccount:<namespace>:<name>`). This is the
 * namespace such a credential is typically scoped to — useful when the kubeconfig
 * context doesn't declare a namespace.
 */
export function serviceAccountNamespace(error: string): string | null {
  const m = error.match(/system:serviceaccount:([a-z0-9][a-z0-9-]*):/i);
  return m ? m[1] : null;
}

/** True when an error looks like an exec-auth credential plugin failing to run
 *  (a missing kubectl-oidc_login / aws / gke-gcloud-auth-plugin, etc.) — the
 *  case the Toolbox diagnoses and can often fix. */
export function isExecAuthError(input: unknown): boolean {
  const lower = cleanErrorMessage(input).toLowerCase();
  return /auth exec|exec plugin|getting credentials|executable .* not found|exec: .*not found|no such file or directory/.test(
    lower,
  );
}

/** Classify a raw error into a friendly, actionable message. */
export function describeError(
  input: unknown,
  { domain = "cluster" }: DescribeErrorOptions = {},
): FriendlyError {
  const raw = cleanErrorMessage(input);
  const lower = raw.toLowerCase();

  // The host's refusal of an app's read (#1024) names the CRD, and a CRD's
  // name is free text the substring tests below would misread:
  // `certificates.cert-manager.io` as TLS, `dnsendpoints.externaldns.k8s.io` as DNS.
  const crd = /No CustomResourceDefinition (\S+) serving (.+?) on this cluster/.exec(raw);
  if (crd) {
    return {
      title: "Not on this cluster",
      detail: `This cluster doesn't serve ${crd[1]} at ${crd[2]}, so the app has nothing to read here. Install the operator that provides it, or use a cluster that has it.`,
      raw,
    };
  }

  if (isExecAuthError(raw)) {
    // The right guidance differs by platform: desktop can install and run the
    // plugin locally; the web container can't run exec plugins at all, so an
    // OIDC cluster must be re-added with its issuer/client and signed in
    // through the browser instead.
    if (!isTauri()) {
      return {
        title: "This cluster needs OIDC sign-in",
        detail:
          "This context authenticates through an exec plugin (e.g. kubelogin), which can't run in the srelens container. If it's an OIDC cluster, add it under Settings → Contexts → Add cluster with its API server, issuer and client ID, then sign in through your browser. (Non-OIDC plugins like aws or gke-gcloud-auth-plugin need the image extended with the tool and cloud credentials.)",
        raw,
      };
    }
    // The backend names a plugin it could not find (`connect::build_client`).
    // The PATH it searched stays in `raw`, behind "Original error".
    const missing = /exec plugin '([^']+)' was not found on srelens's PATH/.exec(raw)?.[1];
    if (missing) {
      return {
        title: `${missing} not found`,
        detail: `This context authenticates through ${missing}, and srelens couldn't find it on the PATH it started with. If a terminal finds it, add that folder to PATH where apps read it (your shell profile on macOS and Linux, the environment variables on Windows) and restart srelens, or set the full path as the kubeconfig's exec command.`,
        raw,
      };
    }
    return {
      title: "Auth plugin couldn't run",
      detail:
        "This context authenticates through an exec credential plugin (e.g. kubectl-oidc_login, aws, or gke-gcloud-auth-plugin) that couldn't be found or run. Open the Toolbox to see exactly which tool is missing and install it.",
      raw,
    };
  }

  // A Service read through the API server's proxy. The API server answered, or
  // was still waiting on the Service, so its own health is not the question.
  if (/error trying to reach service|prometheus query timed out/.test(lower)) {
    return {
      title: "Service did not answer",
      detail:
        "The cluster's API server could not reach the service, or got no answer from it in time. Check that its pods are running and that no network policy keeps the API server out.",
      raw,
    };
  }

  if (/timed out|timeout|deadline exceeded/.test(lower)) {
    if (domain === "http") {
      return {
        title: "Request timed out",
        detail:
          "The request didn't finish in time. Check your network connection and try again.",
        raw,
      };
    }
    if (domain === "local") {
      return {
        title: "Operation timed out",
        detail:
          "The local operation didn't finish in time. Try again; if it keeps happening, check that the file or device is still available.",
        raw,
      };
    }
    // The remedy is platform-specific: the Settings slider only exists on the
    // desktop, so pointing a web user at it would be an impossible
    // instruction. The server honours SRELENS_TIMEOUT_SECS instead.
    const raiseIt = isTauri()
      ? "raise Request timeout in Settings → Kubernetes"
      : "ask whoever runs this srelens server to raise its SRELENS_TIMEOUT_SECS setting";
    return {
      title: "Request timed out",
      detail: `The Kubernetes API server didn't respond in time. Large clusters can need longer than the default — ${raiseIt}. If it still times out, check that the cluster is reachable: for a remote cluster confirm your VPN or network connection and that the current context points at the right server.`,
      raw,
    };
  }
  // `client error (connect)` is hyper's own Display for a connector that never
  // got a socket, and it is what the backend actually returns for a cluster
  // that is simply down — `ServiceError: client error (Connect)`, with the
  // refused/unreachable/handshake distinction already discarded by the time it
  // reaches us. It was falling through to "Something went wrong", which is how
  // the most ordinary failure there is came to be the least explained one.
  if (/connection refused|failed to connect|connect error|\(connect\)|no route to host|network is unreachable|unreachable/.test(lower)) {
    return {
      title: "Can't reach the cluster",
      detail:
        "The connection to the API server could not be made. Make sure the cluster is running and the server address in your kubeconfig context is correct.",
      raw,
    };
  }
  if (/no such host|failed to lookup|name or service not known|dns|could not resolve|cannot resolve/.test(lower)) {
    return {
      title: "Cluster address not found",
      detail:
        "The API server hostname couldn't be resolved. Check the server URL in your kubeconfig context and your DNS or network connection.",
      raw,
    };
  }
  if (/cluster_login_required|NEEDS_CLUSTER_LOGIN/.test(raw) || parseClusterLoginRequired(raw)) {
    return {
      title: "Cluster sign-in required",
      detail:
        "This cluster uses OIDC. Use the “Sign in” prompt (or Settings → Contexts) to sign in, then retry.",
      raw,
    };
  }
  // Kubeconfig and RBAC are only the remedy when a cluster said it: a GitHub
  // 403 read as an RBAC problem in Settings › Updates (#926).
  if (/unauthorized|\b401\b|invalid bearer|expired token/.test(lower)) {
    return {
      title: "Not authorized",
      detail:
        domain === "cluster"
          ? "The cluster rejected your credentials. Your token or client certificate may have expired — refresh your kubeconfig credentials and try again."
          : domain === "http"
            ? "The server rejected the request's credentials."
            : "The credentials this operation used were rejected.",
      raw,
    };
  }
  if (/forbidden|\b403\b/.test(lower)) {
    return {
      title: "Access denied",
      detail:
        domain === "cluster"
          ? describeForbidden(raw) ??
            "Your account doesn't have permission for this on the cluster. Check your RBAC roles, or switch to a context with the right access."
          : domain === "http"
            ? "The server refused this request. Try again later; if it keeps happening, check that your network allows it."
            : "The operation was refused. Check that you have permission to do this on this machine.",
      raw,
    };
  }
  if (/certificate|x509|\btls\b|self.signed|unknown authority/.test(lower)) {
    if (domain !== "cluster") {
      return {
        title: "Couldn't verify the connection",
        detail:
          domain === "http"
            ? "The server's TLS certificate couldn't be verified. It may be self-signed or expired, or this machine may not trust its issuer."
            : "A TLS certificate couldn't be verified. It may be self-signed or expired, or this machine may not trust its issuer.",
        raw,
      };
    }
    return {
      title: "Couldn't verify the cluster",
      detail:
        "The cluster's TLS certificate couldn't be verified. It may be self-signed or expired, or the certificate-authority data in your kubeconfig may be missing or wrong.",
      raw,
    };
  }

  return {
    title: "Something went wrong",
    detail: raw || "An unexpected error occurred.",
    raw,
  };
}
