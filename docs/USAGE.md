# srelens User Guide

How to use srelens day to day — connecting to clusters, investigating
resources, and taking action. For installation see the
[installation guide](INSTALL.md); for building from source see the
[developer guide](DEVELOPMENT.md).

srelens organises work around three loops — **discover** what is running,
**understand** why it is behaving the way it is, and **operate** on it safely.
Every action below uses your local kubeconfig credentials and talks directly to
the Kubernetes API; nothing is routed through a hosted service. Destructive
actions are identified and ask for confirmation before they run.

## Contents

- [First launch and connecting to clusters](#first-launch-and-connecting-to-clusters)
- [Context identity and kubeconfig sources](#context-identity-and-kubeconfig-sources)
- [Browsing resources](#browsing-resources)
- [Inspecting a resource](#inspecting-a-resource)
- [Editing and applying YAML](#editing-and-applying-yaml)
- [Taking action on resources](#taking-action-on-resources)
- [Logs](#logs)
- [Terminals and shells](#terminals-and-shells)
- [Port forwarding](#port-forwarding)
- [Helm](#helm)
- [Toolbox: CLI toolchain and auth plugins](#toolbox-cli-toolchain-and-auth-plugins)
- [Metrics](#metrics)
- [Command palette](#command-palette)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [Application logs](#application-logs)
- [MCP server for AI agents](#mcp-server-for-ai-agents)
- [AI assistant](#ai-assistant)
- [Moving to another machine](#moving-to-another-machine)
- [Settings reference](#settings-reference)
- [Updating](#updating)

## First launch and connecting to clusters

On first launch srelens reads your default kubeconfig (and any files listed in
`KUBECONFIG`) and shows a searchable list of every context it finds. Click a
context to open that cluster.

Once a cluster is open, switch between clusters from the **cluster hotbar** — the
vertical strip of avatars on the far left. Remote clusters appear at the top; a
divider separates locally-detected development clusters (kind, k3d, minikube,
docker-desktop, and similar), which srelens classifies automatically. The bottom
of the hotbar has quick access to the light/dark toggle, the **toolbox**, and
**settings**.

Each avatar shows the context's initials (or a logo you choose) tinted with its
colour, so clusters stay visually distinct — see
[context identity](#context-identity-and-kubeconfig-sources) to customise them.

### Contexts that share a name

Kubeconfig files downloaded per cluster often reuse a generic context name such
as `default` or `kubernetes-admin@kubernetes`. Standard kubeconfig merging keeps
only the first of each name and silently drops the rest. srelens instead shows
**every** context: a name that is unique is shown as-is, and a name that appears
in more than one file is prefixed with its source file, for example
`kube_prod/default` and `kube_stage/default`. Each entry connects to the cluster
in its own file, so all of your clusters are reachable even when their context
names collide.

## Context identity and kubeconfig sources

Open **Settings → Contexts** to manage where contexts come from and how they
look.

**Kubeconfig sources.** Your default kubeconfig / `KUBECONFIG` is loaded first;
additional files merge in order. Use **Add files** to pick more kubeconfig files,
or **Paste** to paste raw YAML (with an optional name) — pasted configs are saved
into srelens's own `kubeconfigs` folder in the application directory. Each added
file appears as a chip you can remove.

srelens watches all of these and refreshes automatically — both when a file
changes on disk and when one is **created or deleted**. That includes its own
`kubeconfigs` folder, so a config you drop in there by hand is picked up without
restarting, and one you delete disappears the same way. Only the app's folder is
scanned like this; files you add from elsewhere are tracked individually.

**Context identity.** Select a context to give it a recognisable identity without
touching your kubeconfig:

- **Display name** — shown in tabs, navigation, and the switcher.
- **Short label** — a 2–3 character tag.
- **Logo** — Initials, Cluster, Cloud, Shield, Database, Globe, or Custom (a URL
  or an uploaded image up to 512 KB).
- **Colour** — eight presets or a custom colour, to tell environments apart at a
  glance.

Drag the grip handle (or use the move buttons) to reorder contexts. Right-click a
context for **Reset identity** or **Remove context**. Removing a context edits the
kubeconfig on disk and is confirmation-gated.

In the new design the same order can be changed from the cluster rail itself: drag
a cluster's mark up or down, press Ctrl/Cmd+Shift+Up or Down on a focused mark, or
use **Move up** / **Move down** in its right-click menu.

## Browsing resources

The left sidebar groups every resource kind srelens can browse:

- **Cluster** — Overview, Nodes, Namespaces, Events
- **Workloads** — Pods, Deployments, StatefulSets, DaemonSets, ReplicaSets, Jobs,
  CronJobs
- **Config** — ConfigMaps, Secrets, Resource Quotas, Limit Ranges, autoscalers,
  Pod Disruption Budgets, Priority/Runtime Classes, Leases, webhook configs
- **Network** — Services, Endpoint Slices, Endpoints, Ingresses, Ingress Classes,
  Network Policies, Port Forwards
- **Storage** — Persistent Volume Claims, Persistent Volumes, Storage Classes
- **Access Control** — Service Accounts, Cluster Roles, Roles, and their bindings
- **Helm** — Helm Releases
- **Custom Resources** — your CRDs, discovered on open and grouped by API group

Lists that support it stream **live** and show a green **live** badge (or
**reconnecting…** during a blip); others refresh every few seconds. Pods also poll
CPU and memory when a metrics server is available.

**Search, columns, and namespaces.** Filter the current list with the search box,
choose which columns are visible with the column picker (remembered per kind), and
scope to one or more namespaces with the namespace selector (empty means all
namespaces). If your credentials can't list all namespaces, srelens scopes to the
namespaces you can see and tells you so. In the new design, with all namespaces
shown, clicking a value in a list's Namespace column scopes the list to that
namespace, the same as picking it in the selector.

The selection belongs to the tab. In the new design a tab opened from another, such
as Deployments from the sidebar while you are on Pods, starts with that tab's
selection and is independent from then on.

**Namespace collections.** In the new design the namespace selector also offers
*collections*: saved groups of namespaces, on a **Collections** tab beside the
**Namespaces** tab, most recently used first. Each tab counts what is chosen on
it. A collection is any mix of:

- **members**: namespaces that are always included;
- **patterns**: names with `*` for any run of characters (`prod-*`, `*-canary`,
  `team-*-staging`), case-sensitive;
- **a label selector**, as `kubectl get -l` takes it (`env=prod`,
  `team in (shop,data)`).

A namespace is in the collection if it is a member, or if it matches the patterns
and the selector (both, when both are set). Choosing one or more collections
scopes the list to whatever they match on the cluster you are looking at — their
union — so one collection works on every cluster; picking namespaces by hand
replaces it again. If a collection matches nothing there, the list is empty and
says so, rather than falling back to all namespaces.

Pick namespaces and choose **Save as collection…** in the selector to save them
as one, or manage them all in **Settings → Collections**, where the editor checks
each pattern and selector as you type and previews what the collection matches on
the cluster in focus, marking each member found or not found. Tick a namespace in
the preview to keep it as a member. Members can be
pasted as a list separated by commas or new lines. Collections are kept with your
settings, so they are the same in every window and survive a restart.

A collection can also **filter resources**. Switch on *Filter resources* in its
editor, choose the kinds it applies to from the ones the cluster serves, and give
a regular expression for resource names (`^payment-` for names that start so,
`canary` for names that contain it). With the collection chosen in the namespace
selector, the lists of those kinds show only the resources, inside its
namespaces, whose name matches; a line above the list says so. Other kinds' lists
are only scoped to the namespaces. With several collections chosen, a list is
narrowed only when each of them filters its kind, and shows a name any of their
expressions matches.

**Bulk actions.** Select rows with their checkboxes to reveal a bar with **Delete**,
**Evict** (Pods), and **Rollout restart** (Deployments, StatefulSets, DaemonSets).
Each is confirmation-gated and reports partial failures.

Click any row to open its detail drawer.

### What is failing, and what changed

**Incidents** in the sidebar lists the workloads that are failing, one row each, with
the cause, the last line of the failing container's log, and what changed before it: a
rollout, a scale, an Argo CD sync, or an edited ConfigMap or Secret. Workloads that
changed and are fine come after them. Choose the last 1, 6 or 24 hours. The page is read
when you open it and when you press **Refresh**; it does not update by itself.

## Inspecting a resource

The detail drawer has three tabs:

- **Overview** — a property grid plus kind-specific sections. A Pod shows its
  controller, node, IPs, QoS, restart counts, a conditions timeline, scheduling,
  volumes, and a card per container with **Logs** and **Exec** buttons and
  per-port **Forward** buttons. Workloads link to their revisions and pods.
  Owner references, nodes, PVCs, and secrets render as links you can follow.
- **YAML** — the live manifest with schema-aware editing (see
  [editing and applying YAML](#editing-and-applying-yaml)).
- **Events** — events scoped to this object, with warnings highlighted.

**Metrics.** For Pods, Nodes, and workload controllers a metrics panel shows live
CPU and memory sparklines with a 5m/10m/30m/1h range picker, when a metrics server
is installed.

**Secrets.** On a Secret's Overview each value is masked until you press its
**Reveal**, which shows it decoded; **Hide** masks it again. Its annotations, its YAML tab and the
editor show the Secret as the cluster has it, with nothing redacted. Secrets and
ConfigMaps can be edited inline — only the keys you changed are sent, and the edit
respects your RBAC permissions.

## Editing and applying YAML

The YAML editor (in the drawer, a full **Edit** tab, or the **New resource**
editor) provides CodeMirror editing with live schema validation and schema-driven
completion.

- The apply button reads **Apply** when editing an existing object and **Create**
  for a new one. It is disabled while the document is unchanged, empty, or denied
  by RBAC.
- Applying an edit asks for confirmation and uses server-side apply.
- Toggle **Changes** to run a dry-run diff and see a side-by-side comparison per
  document before you apply. A **Changed elsewhere** indicator warns you if the
  live object drifted while you were editing.
- If server-side apply reports a field-manager conflict, srelens shows a banner
  with a **Force apply** option.

To create something new, use the **New** button in a resource list or the
**New resource** editor and pick a **Template** — Blank, Deployment, Service,
ConfigMap, Secret, Ingress, or Namespace — as a starting point.

## Taking action on resources

Action buttons live in the detail drawer header and are preflighted against your
RBAC: an action you can't perform is disabled with the reason. Destructive actions
confirm before running.

In the new design, hovering a resource's name at the top of its detail view shows a
copy button beside it, which copies the bare name.

**Pods** — Logs, Shell, Debug (attach an ephemeral debug container), Edit, Forward,
Evict, Delete. Evict and Delete confirm; Debug asks for an image (default
`busybox`) and an optional container whose process namespace to share, then opens a
shell into the new debug container.

In the new design, the node name in the Pods list's Node column, and on a pod's
detail view, opens that node in its own tab.

**Deployments, StatefulSets, DaemonSets, ReplicaSets, Jobs** — Logs, Edit, Scale
(validated replica count), Restart (rollout restart, applied immediately), Delete.

**CronJobs** — Run now (create a one-off Job), Suspend/Resume, Edit, Delete.

**Services** — Forward.

**Nodes** — Cordon/Uncordon, Drain (cordons and evicts pods, leaving DaemonSet and
static pods), and Node shell (a privileged host-namespaced debug pod you get a
shell into; it is deleted when you close the terminal). Drain and Node shell
confirm.

In the new design, Cordon/Uncordon and Drain are on a node's row menu in
**Cluster → Nodes** and on the node's detail view, and all three confirm. On the
desktop the confirmed action runs as the `kubectl` command the dialog showed, in a
local terminal scoped to that cluster, so you can watch a drain evict each pod and
wait on disruption budgets; it needs `kubectl` on your `PATH`. In the browser,
which has no local terminal, and on the Windows desktop, it runs through the API
and reports the result when it finishes.

## Logs

Open logs from a Pod (the **Logs** action, or a container's **Logs** button) or
from a workload (its **Logs** action, which fans out to every matching pod). Logs
open as a session in the **dock** at the bottom of the window. The toolbar gives
you:

- **Pod** and **Container** selectors (for workload logs) — pick one or view all,
  multiplexed together.
- **Tail lines** — 100 / 200 / 500 / 1000 / 5000 (default 200).
- **Since** — All time / Last 5m / 15m / 1h / 6h.
- **prev** — show logs from the *previous, crashed* container instance for
  post-crash triage. (Live tail is disabled while this is on, because the API
  can't follow a terminated container.)
- **ts** — prefix each line with a timestamp.
- **Search** — filter the buffer, with a match count.
- **Live tail** (play/pause) — stream new lines as they arrive; the status shows
  connecting / reconnecting / a green **live** dot. A streamed line longer than
  64 KiB shows its first 64 KiB followed by **[line cut: too long]**. The rest is
  dropped up to its newline, so a container that writes a huge line, or none at
  all, cannot fill srelens's memory. **Download all containers** fetches the
  logs again, so it has the whole line. Output that is not valid UTF-8 shows as
  `�` instead of stopping the stream.
- **Wrap** — wrap long lines.
- **Download** — save the current buffer to a `.log` file.
- **Download all containers** — save a full dump of every container of every
  in-scope pod, each section headed `==> pod/container <==`.

When several pods or containers share the view, each source is tinted with its own
colour, and klog-style `E`/`W`/`I` levels are coloured too. Large logs are
virtualised so scrollback stays responsive.

Post-crash triage is possible entirely from this view: turn on **prev** and **ts**
to read the crashed instance's timestamped logs.

## Terminals and shells

srelens opens interactive sessions in the dock:

- **Pod shell** — an interactive exec session into a container (xterm.js). Open it
  from a Pod's **Shell** action or a container card's **Exec** button. For
  multi-container pods you choose which container.
- **Ephemeral debug container** — the Pod **Debug** action attaches a debug
  container (default image `busybox`, optionally sharing another container's
  process namespace) and opens a shell into it — useful for debugging distroless
  or minimal images.
- **Local terminal** — your own shell on your machine, bound to one cluster. Open
  it with **Terminal** in the status bar (or **Cmd/Ctrl-J**) for the cluster you
  are looking at, or from **Terminals → New session → Local shell**. See
  [A terminal bound to one cluster](#a-terminal-bound-to-one-cluster) and
  [The terminal panel](#the-terminal-panel).
- **Node shell** — a privileged debug pod pinned to a node that enters the host
  namespaces (via `nsenter`), for node-level troubleshooting. Open it from a
  Node's **Node shell** action; the pod is deleted automatically when you close the
  terminal.

Dock sessions stay alive when you switch tabs, so scrollback and live streams are
preserved. Resize the dock by dragging its top edge; close individual sessions or
the whole dock.

### The terminal panel

In the new design, **Terminal** in the status bar (or **Cmd/Ctrl-J**) opens the
shell in a panel at the bottom of the page you are on — under the Pods list, if
that is where you are — so the list stays in view while you type.

- The panel takes half the page. Drag its top edge (or focus the edge and use the
  arrow keys) to resize it; the size is kept.
- **Maximize** fills the page with the terminal; **Restore** brings the page back.
- **Minimize** folds the panel down to its header, giving the page (and an agent
  answer in the console below) the room back; the shell keeps running.
  **Terminal** or **Cmd/Ctrl-J** brings it back up.
- **Open in tab** moves the shell to the Terminals tab, scrollback and all.
- **Close** hides the panel and leaves the shell running. **Terminal** or
  **Cmd/Ctrl-J** on the same tab shows it again; the shell is also listed in
  Terminals. **Detach** ends it.
- Each tab has its own panel, kept while you are on other tabs.

The agent console along the bottom of the window (framed in the accent colour,
so it is easy to tell apart) has the same controls in its header: **Minimize**
folds it down to its prompt (typing in the prompt opens it again), **Maximize**
fills the content area with the conversation, **Open in full view** opens the
Agent tab, and **Clear** clears the conversation. Drag its top edge to make the
conversation taller or shorter; the size is kept.

Terminals are drawn in the app's own monospace font and size, in the panel and
in the Terminals tab alike.

### A terminal bound to one cluster

A local terminal is opened for one cluster and stays on it, so a command typed
there does not land on another cluster by accident:

- `kubectl` and `helm` read a private kubeconfig that holds only that cluster's
  context. `kubectl config get-contexts` lists one context, and there is nothing
  for `kubectl config use-context` to switch to.
- `kubectl` and `helm` in that terminal refuse to be pointed elsewhere:
  `--kubeconfig`, `--context`, `--cluster`, `--server`/`-s` (and helm's
  `--kube-context`, `--kube-apiserver`), and `kubectl config use-context`,
  `set-cluster`, `set-credentials` and `set` are answered with a line naming the
  cluster the terminal is bound to. Changing namespace with
  `kubectl config set-context --current --namespace=…` still works.
- In bash and zsh, `KUBECONFIG` is read-only, so `export KUBECONFIG=…` and
  `unset KUBECONFIG` fail instead of quietly leaving the cluster.
- The terminal opens with a line saying which cluster it is bound to, and in bash
  and zsh the prompt starts with `[cluster/namespace]`.
- On a cluster that a protected workspace holds, the terminal is also read-only
  (on macOS and Linux; on Windows, see below). `kubectl` and `helm` run only the
  subcommands that read, such as `get`, `describe`, `logs`, `rollout status` and
  `helm list`. Anything else is refused with a line saying the cluster is
  protected. The opening line says the terminal is read-only, and in bash and
  zsh the prompt tag reads `[cluster/namespace read-only]`. A terminal keeps the
  mode it opened in.
- Opened from a tab that is looking at exactly one namespace, the terminal starts
  in that namespace.

To work on another cluster, open a terminal from that cluster.

**What this is not.** The shell is your own process on your own machine; this is
a guard against accidents, not a sandbox. It does not cover:

- tools other than `kubectl` and `helm` that are given another kubeconfig through
  their own flags;
- shells other than bash and zsh (fish, for example), which get the private
  kubeconfig and the `kubectl`/`helm` guards but not the read-only `KUBECONFIG`
  or the prompt tag;
- in a read-only terminal, a shell other than bash, zsh and fish whose own
  config puts another `kubectl` or `helm` ahead of srelens's guards on `PATH`.
  bash and zsh put the guards back first at every prompt, and fish after
  reading its config; in any other shell the read-only guard holds only while
  the shell's own config leaves srelens's directory first on `PATH`;
- in a read-only terminal, programs other than `kubectl` and `helm` (k9s, the
  `argocd` and `flux` CLIs, scripts that use `$KUBECONFIG`), and `kubectl` or
  `helm` run by their full path: these can still change a protected cluster;
- prompt themes that redraw the whole prompt and drop the tag;
- deliberately calling the real binary by its full path, or starting a new shell
  with a clean environment;
- the Windows desktop, where the terminal gets the private kubeconfig only. A
  protected cluster's terminal can't be made read-only there, so it opens only
  after you type the cluster's name.

## Port forwarding

Start a forward from a Pod's or Service's **Forward** action. Enter the remote
(container or service) port and, optionally, a fixed local port — leave it on
**auto** to let the OS choose. A Service is resolved to a backing pod for you.

Active forwards appear in the status-bar indicator (with **Copy** and **Stop** per
forward) and in the **Port Forwards** view, which lists forwards across every open
cluster. Each inbound connection is handled independently.

## Helm

Open **Helm Releases** from the sidebar. srelens reads installed releases directly
from their Kubernetes secrets, so listing and inspecting releases needs no Helm
binary. Write operations and chart queries shell out to your installed `helm`; if
it isn't on your PATH, srelens tells you and points you at the
[toolbox](#toolbox-cli-toolchain-and-auth-plugins) to install it.

- **List** — Name, Namespace, Chart, App version, Revision, Status, and Updated
  time, with namespace scoping, search, and a column picker.
- **Install** a chart, **Add repo**, or **Update repos** from the toolbar. In the new
  design, adding and updating repositories are in the install and upgrade dialogs,
  next to **Find a chart**, which searches every chart in the repositories `helm`
  knows. You can still type an `oci://` reference or a path. In the browser there
  are no repositories, so only an `oci://` reference works.
- Open a release to see its **Values**, rendered **Manifest**, **History**, and
  **Notes**, and to **Upgrade**, **Rollback** (to a chosen revision), or
  **Uninstall** it. Install and upgrade let you edit values as YAML and
  **Preview** the rendered diff before applying. Uninstall is confirmation-gated.

## Toolbox: CLI toolchain and auth plugins

Open the **toolbox** from the hotbar (wrench icon). It manages the command-line
tools srelens and your terminals rely on, installing them into `~/.srelens/bin`
without touching your system installs.

- **Tools** — install or inspect **kubectl**, **krew**, and **helm**. Cards show
  whether a tool is managed by srelens or found on your system, its version, and
  its path. Installs are checksum-verified.
- **Plugins** — search the krew index and install or remove kubectl plugins.
  Installing a plugin is confirmation-gated, since plugins run with your kubectl.
- **Context health** — check a context's authentication requirements. srelens
  detects the external tools a context's exec-auth needs (kubectl plugins such as
  `kubectl-oidc_login`, and cloud CLIs such as `aws`, `gcloud`,
  `gke-gcloud-auth-plugin`, `az`) and reports each as Found, Not on app PATH, or
  Missing — with an install button for the ones it can install for you.

## Metrics

When the cluster has a metrics server installed, srelens shows CPU and memory
usage in three places: live sparklines in a Pod, Node, or workload detail; a
cluster-wide CPU/memory summary in the status bar; and readiness and count tiles
on the cluster **Overview**. Without a metrics server these degrade quietly.

## Command palette

Press **Cmd/Ctrl-K** to open the command palette. It offers your **recent** picks,
**Go to** any resource view or CRD, and fuzzy search across resources by name
(pods, deployments, services, config, and more, indexed when you open the
palette). Selecting a view opens its tab; selecting a resource opens its detail.

In the new design, **Cmd/Ctrl-K** puts the cursor in the bar along the bottom of
the window. Start with **/** to search: `/deployments` opens a list or a screen,
`/checkout-api` finds an object by name, and `/po checkout` or `/svc checkout`
narrows it to one kind. The arrow keys choose a row and **Enter** opens it. Without
the **/** it is a question for the agent, which needs the desktop app.

## Keyboard shortcuts

Press **?** anywhere outside a text field for the full list, grouped by where
each key applies. The ones worth knowing before you look:

| Key | Does |
| --- | --- |
| **Cmd/Ctrl-K** | Command palette |
| **Cmd/Ctrl-J** | Open a local terminal bound to the current cluster (desktop app) |
| **?** | This list |
| **Cmd-W** (macOS only) | Close the tab — or the window, on the last one. It comes from the macOS app menu, so there is no Windows/Linux equivalent yet. |
| **Cmd/Ctrl +** / **-** / **0** | Interface larger / smaller / reset |
| **Cmd/Ctrl-F** | Search the terminal's scrollback, or find in the YAML editor |
| **Esc** | Close the open dialog or menu, clear a search field, or close the detail panel beside a list (one thing per press, innermost first) |

## Deep links

srelens registers the `srelens://` URL scheme, so a link in a browser, chat
message, runbook, or alert can open the exact thing it refers to. Clicking one
reuses the running app — a second copy is never started — and brings its window
to the front.

| Link | Opens |
| --- | --- |
| `srelens://cluster/<context>` | That context's cluster overview |
| `srelens://resource/<context>/<namespace>/<kind>/<name>` | That resource's detail view |

`<kind>` is the Kubernetes kind (`Pod`, `Deployment`, `Service`, …). Use `-` in
place of the namespace for a **cluster-scoped** resource such as a Node; a
namespaced kind must name its namespace, since searching every namespace could
otherwise open the wrong object when the name is not unique:

```
srelens://resource/prod-eu/kube-system/Pod/coredns-7db6d8ff4d-abcde
srelens://resource/prod-eu/-/Node/worker-1
```

Percent-encode any segment containing a `/` or `:` — OpenShift context names
usually need this:

```
srelens://cluster/default%2Fapi-example-com%3A6443%2Fdev
```

A link is reported and otherwise ignored when it names a context you don't
have, a kind with no detail view (Events, for instance, are list-only), or a
namespaced kind without a namespace.

## Window and session state

The window's size, position, and maximized state are remembered across
restarts, as are your open tabs and the active one — see
[Reopen tabs on launch](#settings-reference) to turn the tab part off.

Each tab also keeps its own **sort, search text, and column filter** — across
resource lists, custom resources, and Helm releases — so switching between tabs
no longer resets them and a search typed in one list never carries into another.
These are restored along with the tabs themselves. Column show/hide choices
remain shared by every tab of the same kind.

In the new design **each cluster keeps its own tabs**. Switching cluster in the
sidebar puts the tabs of the cluster you leave away and brings back the ones
the cluster you switch to last had, with the tab that was active there active
again; a cluster you look at for the first time opens on its overview. Each
cluster's tabs are remembered across disconnects and restarts.

- App-wide tabs (Home, Settings, Connections) stay on screen whichever cluster
  is in focus.
- An **Edit** or **New resource** tab also stays: it names its own cluster and
  goes on showing it, so unsaved changes are not lost to a switch.
- **Reopen closed tab** brings back tabs closed on the cluster in focus, or
  app-wide ones. Home's *Pick up where you left off* lists closed tabs from
  every cluster and reopens each on its own.
- Removing a cluster from a workspace, or from the kubeconfig, forgets its
  tabs.

## Application logs

srelens keeps its own rotating log file so you can diagnose problems after they
happen — a failed connection, an RBAC denial, an unexpected error. Open
**Settings → Application logs** to read it:

- Filter by **level** (ERROR / WARN / INFO / DEBUG / TRACE) or search the text.
- **Refresh** to re-read the file.
- Click the path to **copy** it, or **Reveal** to open the file in your OS file
  manager.

Lines are coloured by level. This is srelens's own log, separate from the
Kubernetes pod [logs](#logs) above.

## MCP server for AI agents

srelens is MCP-native: every action it can take is also available to MCP-capable
AI clients, using your locally authenticated cluster contexts. Open
**Settings → MCP** to:

- **Run the MCP server over loopback HTTP** — tick the box and choose a port
  (default 8765). srelens shows the URL to connect to. The server is loopback-only
  and shares the app's authenticated clients.
- **Install the srelens CLI** — symlinks the running app so clients can launch
  `srelens --mcp-stdio`.
- **Connect a client** — pick your client (Claude Code, Claude Desktop, Cursor,
  Codex, and others) and transport to get a ready-to-paste configuration snippet.
- **View the bearer token and audit log** — rotate or revoke the HTTP token,
  and review recent activity, from the same panel. The trail holds every
  capability call an agent made **and** every mutating or sensitive one you
  made in srelens itself — a Sync or Reconcile you clicked is in there beside
  an agent's, marked `ui` rather than `mcp`. It is a file on this machine and
  is never sent anywhere.

Both transports support **resource subscriptions** (`resources/subscribe` on
`k8s://` object URIs, including `/events`): the server pushes a
`notifications/resources/updated` when the watched object or its matching Event
collection changes, and the client re-reads. An `/events` subscription watches
Events filtered by the involved object's name and kind, in its namespace (or
across namespaces for a cluster-scoped object). A change to the parent object
alone does not trigger an event-list notification. Initial lists and relists
also notify, so changes between reading and subscribing are not missed. The
32-subscription limit and existing resource restrictions still apply; pod log
resources remain readable but cannot be subscribed to. Over stdio,
notifications arrive on the server's stdout. Over HTTP, the client first opens
the push channel — `GET /mcp` with `Accept: text/event-stream`, the same bearer
token, and the `Mcp-Session-Id` returned by its successful `initialize` request
— and notifications arrive as SSE events on that stream; subscribing
without the stream connected is refused, since the notifications would have
nowhere to go. Subscriptions live exactly as long as the stream that carries
them: if the stream drops — client disconnect, a reconnect replacing it, or
**rotating the bearer token**, which restarts the HTTP server so the old token
stops being accepted immediately — every watch it carried is released, and the
client is expected to reconnect (with the new token, after a rotation) and
subscribe again. That is deliberate: rotation is meant to cut off existing
clients, and a subscription that silently survived it would be a leak.
HTTP clients include that server-minted session ID on every request after
`initialize`; a missing ID is rejected, and an expired or ended ID returns 404
so the client can initialize again. A client can end its session explicitly
with `DELETE /mcp` carrying the same bearer token and session ID.

You can also start a server directly:

```sh
srelens --mcp-stdio
srelens --mcp-http 127.0.0.1:8765
```

Reads (listing pods, fetching manifests, tailing logs, and so on) run
immediately, with no prompt. Anything that changes cluster state, or reads back
secret material, is gated — but *how* depends on where the server is running:

- **In the app**, via the Settings → MCP toggle above: the call pauses and a
  confirm dialog asks you to approve it, exactly as clicking the same action in
  the UI would.
- **Headless**, via either command above: there is no window, so there is no
  dialog. A gated call is refused outright — unless you started the process
  with `--mcp-allow-destructive` or `--mcp-allow-sensitive-reads` *and* the
  call carries `"_confirm": true`, in which case it proceeds with no approval
  step at all. That combination is for deliberate unattended automation, not a
  way to reach a human.

Wiring an agent to srelens — transports, the security model, the full tool
catalog and worked examples — is documented in [MCP.md](MCP.md).

## AI assistant

Beyond the standalone MCP server above, srelens also has an in-app assistant:
a chat drawer, opened from a resource's **Ask assistant** action, that drives
srelens's own capabilities through your own installed coding-agent CLI —
Claude Code, Codex, Cursor or GitHub Copilot (the `copilot` CLI, signed in
to a GitHub account that has Copilot). It needs two things to
be usable: that CLI installed and on your PATH, and the MCP server running
(**Settings → MCP**, [above](#mcp-server-for-ai-agents)) — until both are
true the drawer shows what's missing and disables sending.

Functionally the assistant is just another MCP client, so the same rules from
the section above apply: reads run immediately, and anything that changes
cluster state or reads back secret material raises the same confirm dialog,
shown inline in the drawer's own transcript as well as the usual modal. The
agent process itself never receives your kube credentials — only a scoped
bearer token good for this loopback MCP server and nothing else.

## Moving to another machine

**Settings → Backup** exports your whole setup as one file and imports it on
another computer.

**Export** asks for a passphrase and writes
`srelens-setup-<date>.srelens`. The file is always encrypted
(XChaCha20-Poly1305, with the passphrase stretched by argon2id) because it
carries the credentials your clusters connect with — there is no unencrypted
form, and **a lost passphrase means a lost file**. Its readable header holds
only the key-derivation parameters: the list of what is inside is encrypted
too, so a bundle sitting in a downloads folder does not enumerate your
clusters.

It contains:

- every kubeconfig srelens reads, **by content** — not the paths, which mean
  nothing on the next machine;
- your preferences: theme, layout, default namespace, and each cluster's
  display name, colour and position;
- your assistant skills and any MCP prompts you wrote;
- the names of the apps you have installed, so you know what to reinstall;
- the assistant's API keys and the MCP token, **only** if you tick that box.

It deliberately does not contain the vault master password, its keychain entry,
biometric enrolment, the MCP audit log, window state, or cluster OIDC tokens —
the new machine signs in again for those.

**Import** asks you to pick the file, then for its passphrase, and then shows
what it found, group by group, before writing anything. Importing only adds:

- a cluster whose kubeconfig you already have is reported as already present,
  never duplicated — so importing the same file twice changes nothing the
  second time;
- a skill or prompt whose name is taken here is left as you have it, and the
  report says which;
- an API key this machine already has is kept, and the bundle's copy ignored;
- apps are listed but never installed — they are code with capability grants,
  so you install them again from **Settings → Apps** and review the permissions
  on this machine.

Nothing is ever deleted. Reload srelens after an import to pick up the imported
preferences.

A wrong passphrase, a damaged file, or one that is not a bundle at all is
refused before anything is written, and each is reported as itself rather than
as the others.

## Settings reference

**Settings** (gear icon in the hotbar) has these sections:

1. **Appearance** — display mode (Dark / Light / System) and theme palette.
2. **Layout** — left navigation and right details panel widths, with a reset.
3. **Kubernetes** — default namespace for new tabs and the per-request timeout
   (raise it for large or slow clusters).
4. **Contexts** — kubeconfig sources and per-context identity
   ([above](#context-identity-and-kubeconfig-sources)).
5. **MCP** — the MCP server, CLI, and client configuration
   ([above](#mcp-server-for-ai-agents)).
6. **Backup** — export and import this whole setup
   ([above](#moving-to-another-machine)).
7. **Application logs** — srelens's own log file
   ([above](#application-logs)).
8. **Updates** — version, release channel, and the in-app updater
   ([below](#updating)).

In the new design, **Settings → Security** also has **Lock when idle**: Never, or
after 5, 15, 30 or 60 minutes without a key, click or scroll in any srelens window
(15 unless you change it). The lock asks for your passphrase again. Port-forwards,
shells and Helm operations keep running behind it, and manifests, Helm values and Secret
values you are editing are still there when you unlock. They are kept in memory only, so
quitting srelens or closing the tab loses them. Other text you have not applied, such as a
pasted kubeconfig, is dropped.

Desktop preferences are stored in a schema-versioned `settings.json` under the
OS application-config directory (`app.srelens.desktop`). That location is tied
to the application identifier rather than the executable name, so preferences
survive dev/installed builds and binary renames. The first launch after an
upgrade imports the previous WebView `localStorage` values automatically.

Web mode is different. Most preferences — theme, layout, namespace selections,
request timeout, interface scale — stay in the browser's own `localStorage`, so
they belong to that **browser profile rather than to your account**: they do not
follow you to another browser or machine, and anyone sharing the profile shares
them. Saved port-forwards are the exception, stored per user in the server
database through the settings API.

## Updating

Open **Settings → Updates** to check for and install new versions. Choose the
**Stable** channel for released versions or **Dev** for rolling pre-releases, then
**Check for updates**; when one is available you can download, install, and
restart in place.

If srelens was installed through a system package manager (for example the Arch
AUR package), the in-app updater steps aside and points you at your package
manager instead. AppImage and Windows builds always self-update.

## Questions and feedback

Have a question, hit a rough edge, or want to suggest a feature?

- Join the community on Reddit at [r/srelens](https://www.reddit.com/r/srelens/).
- File bugs and feature requests on
  [GitHub Issues](https://github.com/srelens/srelens/issues).

The top bar has a **Star** button that opens the srelens repository on GitHub; a
star helps other people find the project. After you have used the app for a few
days it asks once, in a small callout, whether you would like to star it, and
never asks again whichever way you answer. It does not ask at all if you have
already used one of the app's Star buttons. To show the star count, srelens asks
the public GitHub API, unauthenticated: when it starts, about every half hour
while it is open, when you come back to its window after a quarter of an hour
away, and just after you have used a Star button — never more than once a
minute, and not at all for up to an hour once GitHub says the hourly allowance
for your address is spent. If a request fails the
button keeps the last count it had, or shows no number if it never had one. The
button is not shown while the workspace is locked. **Settings → Session & layout → srelens on GitHub** hides
the button, which also stops those requests.
