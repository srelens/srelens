# Extensions

srelens **apps** (extensions) add pages, dashboards, resource details and actions for
Kubernetes projects such as Flux and Argo CD, without changing srelens itself. An app
is a versioned JSON manifest. srelens renders everything it contributes with its own
components and brokers every cluster call it makes.

Tracking: [#163](https://github.com/srelens/srelens/issues/163). Architecture decisions:
[plugin ADR](../design/plugin-architecture.md).

## What an app can do

- Add navigation pages that list custom resources, optionally grouped, with columns,
  status and dashboards.
- Add detail tabs and menu entries to resource views.
- Get host-rendered resource inspection and, for supported Flux and Argo CD kinds,
  confirmed GitOps actions.
- Follow the logs of, run a fixed command in, or forward a port to the pods of a
  workload it reads, or of a namespace a person granted
  ([Logs, exec and port-forwards](manifest.md#logs-exec-and-port-forwards)).
- Chart Prometheus metrics and list Tempo traces on workload and pod overviews, and
  offer Loki as a source of the log view, from query templates the host binds and
  sends ([Metric, log and trace providers](manifest.md#metric-log-and-trace-providers)).
- As an executable app (a preview, API 0.6), run a program it ships as a sandboxed sidecar
  that answers the operations it declares
  ([Executable apps](manifest.md#executable-apps)).
- Offer its readers, actions and operations to AI agents as MCP tools, under the same
  consent as the rest of srelens ([MCP.md](../MCP.md#installed-apps-tools)).

Executable apps are a preview, and so is API 0.6, which adds them, until the API is frozen
as 1.0 ([specification.md](specification.md#versioning)). Where they run:

- **Windows:** out of the box.
- **Linux:** out of the box on a systemd desktop with Landlock. On systemd before 252 and
  the RHEL 9 family, delegate the `cpu` controller first
  ([what is needed](manifest.md#where-executable-apps-run)).
- **macOS:** Seatbelt isolation with host-enforced memory and CPU limits. The
  watchdog bounds sustained use; a burst between readings can exceed a limit
  ([sandbox guarantees](sidecar-protocol.md#sandbox)).
- **The web host:** it refuses to install an executable app: its extension policy does not
  allow one ([WEB.md](../WEB.md#extension-policy)), and it keeps no files for an app's
  package ([capabilities.md](capabilities.md#web-host)).

## What an app cannot do

- Run code on this computer outside the OS sandbox. A declarative app runs no code: no
  JavaScript, subprocess, iframe, npm install or lifecycle script is executed. An
  executable app's program runs only as a sidecar in the sandbox, with no kubeconfig,
  no network and no files but its own directory, and nowhere without one. An exec
  binding runs one command the manifest fixes, inside a pod, never a shell, and only
  after a person confirms that exact command.
- Read kubeconfig, tokens or files. Every read goes through the host, under the
  selected cluster's RBAC.
- Open a network connection. An app granted `network.http` asks the host to send a
  fixed request to one of the hosts a person approved
  ([Network requests](manifest.md#network-requests)). An executable app granted
  `k8s.connectPod` asks the host to connect its program to one port of the pods in its
  scope ([Pod connections](manifest.md#pod-connections)). It reaches nothing else.
- Write to the cluster, except through the host's own confirmed actions.

Freelens and OpenLens packages are not supported.

## Pages in this directory

| Page | Covers |
|---|---|
| [specification.md](specification.md) | The normative contract: versioning, compatibility, deprecation, identifiers, API changelog |
| [architecture.md](architecture.md) | Broker, app lifecycle, inventory, quarantine, where it is heading |
| [manifest.md](manifest.md) | Manifest fields, limits and validation rules |
| [examples.md](examples.md) | The example apps: which operators they cover, and what they leave out |
| [permissions.md](permissions.md) | Permissions, grants, what an app may read, RBAC and consent |
| [ui-contributions.md](ui-contributions.md) | Pages, dashboards, detail tabs, requirement checks, resource inspection |
| [capabilities.md](capabilities.md) | The `extensions.*` capabilities, MCP, host GitOps actions |
| [streams.md](streams.md) | The generic stream contract: frames, view ownership, limits, metrics |
| [inspector.md](inspector.md) | The Extension Inspector and per-app logs: levels, redaction, local-only metrics |
| [security.md](security.md) | Trust boundary and what is not yet protected |
| [threat-model.md](threat-model.md) | Assets, adversaries, mitigations with their code, residual risk and open work |
| [distribution.md](distribution.md) | Catalog, signed releases, local installation |
| [packages.md](packages.md) | The `.srelens-extension` package: layout, digest list, signature, limits, logos |
| [testing.md](testing.md) | Developer harness and the test suites |
| [migration.md](migration.md) | Upgrading, downgrading and moving between API versions |

## Try an app

The quickest path is **Settings → Apps → Catalog** → Flux or Argo CD →
**Review installation**, on the desktop or the web host. On the web the apps you
install are yours alone ([#515](https://github.com/srelens/srelens/issues/515)).

To exercise the local installer instead:

1. Copy `examples/extensions/argocd.json` or `flux.json` and change its `id` to one
   outside any publisher's namespace, for example `org.example.argocd`. IDs under
   `org.srelens.` install only as releases signed by srelens.
2. Open **Settings → Apps → Install a local manifest**, paste it, review the
   manifest, then install and grant `k8s.listCustomResource`. Flux also requests
   `k8s.listEvents` for its dashboard.
3. Open pages beneath **Apps → app name** in the connected cluster's sidebar. Each
   page is pinned to that cluster. Settings has no cluster selector or page launcher;
   it manages app-wide installation only. Apps are in the new design only: the
   deprecated classic design shows a notice in their place.
4. Open a Namespace's resource overview. Its **Apps** section contains the declared
   detail view and an **App links** menu, scoped to that namespace.
5. Disable or remove the app to remove its contributions, or install the same ID
   again to update it. Open views refresh against the new revision. Settings the new version still declares and accepts are
   preserved across updates and restarts, and deleted on removal.

Installation and inventory discovery do not contact clusters. Page reads happen when
a page opens, and namespace detail contributions read only the selected resource's
cluster and namespace.
