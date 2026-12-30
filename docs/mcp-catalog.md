<!-- GENERATED FILE — do not edit by hand.
     Regenerate with: UPDATE_CATALOG=1 cargo test -p srelens-registry -->

# srelens MCP catalog

Everything this server exposes over MCP, generated from the live registry so it cannot drift. Written for someone wiring an agent to srelens; the narrative reference is [MCP.md](MCP.md).

## Tools

146 tools, grouped by area and then by how a call is gated. Argument schemas are not reproduced here — call `tools/list` for those, which cannot go stale.

**Impact** is how much a successful call disturbs — `low`, `medium` or `high` — and is a different question from the section heading, which is how the call is gated. A capability that accepts several named operations carries the highest level any of them reaches; the per-operation level travels with the resource.

### Kubernetes — read-only (71)

| Tool | Impact | Summary |
| --- | --- | --- |
| `k8s.bindingsForServiceAccount` | low | list the RoleBindings and ClusterRoleBindings that reference a ServiceAccount |
| `k8s.canI` | low | check whether the current user can perform actions (SelfSubjectAccessReview, batched) |
| `k8s.clusterFacts` | low | report a cluster's provider, region and metrics-server availability |
| `k8s.clusterInfo` | low | connect to a kube context and report server version and reachability |
| `k8s.costOverview` | low | compute capacity, what pods request, idle compute and an estimated cost for a cluster, plus real per-namespace spend when Kubecost or OpenCost is installed |
| `k8s.countResources` | low | how many objects of each kind there are, counted without listing them: one metadata-only request per kind (and per namespace) asking for a single object, plus the API server's remainingItemCount. Omit `namespaces` to count all namespaces; cluster-scoped kinds ignore it. For a custom resource pass `group`, `version`, `plural` and `namespaced` as well as `kind`. A kind that could not be counted (refused, timed out, or the server did not say) has `count: null` and an `error`, never 0. |
| `k8s.diffManifest` | low | diff a manifest against the cluster via server dry-run apply (per document) |
| `k8s.getCustomResource` | low | Inspect one custom resource and its events |
| `k8s.getManifest` | low | fetch a resource's manifest as YAML (any supported kind) |
| `k8s.getObject` | low | fetch one resource as a structured JSON object (any supported kind). Pass `fields` (kubectl-style JSONPath such as .status.allocatable) to get only those paths, keyed by path, with null where the object has none. To read a field across many objects, use k8s.listResource with `fields` instead of calling this once per object. |
| `k8s.gpuInventory` | low | cluster-wide physical and virtual GPU inventory, VRAM allocations, and GPU pods |
| `k8s.listCRDs` | low | list installed CustomResourceDefinitions (group, kind, plural, scope) |
| `k8s.listChanges` | low | holistic deployment and change incident triage: evaluates recent rollouts (Deployments, DaemonSets, StatefulSets, CronJobs, Jobs), GitOps release info, pod crash loops, compute/storage blockers, ConfigMap/Secret changes, and error log snippets |
| `k8s.listClusterRoleBindings` | low | list ClusterRoleBindings of a connected kube context (cluster-scoped) |
| `k8s.listClusterRoles` | low | list ClusterRoles of a connected kube context (cluster-scoped) |
| `k8s.listConfigMaps` | low | list ConfigMaps in a namespace of a connected kube context |
| `k8s.listContexts` | low | list the kube contexts available in the kubeconfig |
| `k8s.listCronJobs` | low | list CronJobs in a namespace of a connected kube context |
| `k8s.listCustomResource` | low | list instances of a custom resource by group/version/plural |
| `k8s.listDaemonSets` | low | list DaemonSets in a namespace of a connected kube context |
| `k8s.listDeployments` | low | list deployments in a namespace of a connected kube context |
| `k8s.listEndpointSlices` | low | list EndpointSlices in a namespace of a connected kube context |
| `k8s.listEndpoints` | low | list Endpoints in a namespace of a connected kube context |
| `k8s.listEvents` | low | list events in a connected kube context |
| `k8s.listIngresses` | low | list Ingresses in a namespace of a connected kube context |
| `k8s.listJobs` | low | list Jobs in a namespace of a connected kube context |
| `k8s.listLimitRanges` | low | list LimitRanges in a namespace of a connected kube context |
| `k8s.listNamespaces` | low | list namespaces in a connected kube context |
| `k8s.listNetworkPolicies` | low | list NetworkPolicies in a namespace of a connected kube context |
| `k8s.listNodes` | low | list the nodes of a connected kube context |
| `k8s.listPersistentVolumeClaims` | low | list PersistentVolumeClaims in a namespace of a connected kube context |
| `k8s.listPersistentVolumes` | low | list PersistentVolumes of a connected kube context (cluster-scoped) |
| `k8s.listPods` | low | list pods in a namespace of a connected kube context |
| `k8s.listReplicaSets` | low | list the ReplicaSets owned by a Deployment (its rollout revisions) |
| `k8s.listResource` | low | list resources of a kind (name + namespace), optionally filtered by `labelSelector`/`fieldSelector` or client-side `fieldFilter` (e.g. {"status.nodeName": "node-1"}). For a custom resource, pass its `group`, `version` and `plural` as well as `kind` (e.g. traefik.io / v1alpha1 / ingressroutes for IngressRoute), as getObject takes them. Pass `fields` (kubectl-style JSONPath such as .status.allocatable or .spec.taints) to get those paths for every item in one call, keyed by path in each row's `fields`, with null where an item has none. Prefer this over one getObject call per item when a summary tool lacks a field you need. |
| `k8s.listResourceQuotas` | low | list ResourceQuotas in a namespace of a connected kube context |
| `k8s.listRoleBindings` | low | list RoleBindings in a namespace of a connected kube context |
| `k8s.listRoles` | low | list Roles in a namespace of a connected kube context |
| `k8s.listSecrets` | low | list Secrets in a namespace (name, type, and key count only — no values) |
| `k8s.listServiceAccounts` | low | list ServiceAccounts in a namespace of a connected kube context |
| `k8s.listServices` | low | list services in a namespace of a connected kube context |
| `k8s.listStatefulSets` | low | list StatefulSets in a namespace of a connected kube context |
| `k8s.listStorageClasses` | low | list StorageClasses of a connected kube context (cluster-scoped) |
| `k8s.listWorkloadImages` | low | List regular and init-container images from a fixed workload kind |
| `k8s.nodeCapacityOverview` | low | cluster-wide node capacity overview: reports allocatable, requested, and remaining CPU (millicores) and Memory (MiB), usage percentages, and pod / VM counts (including individual VM resource allocations) for nodes. Fast single-call alternative to listing all pods per node for capacity planning and VM/workload migration. Pass optional `node` to filter to a specific node. |
| `k8s.nodeInspect` | low | comprehensive inspection of a node allocatable, requests, GPU, taints, conditions, and pods |
| `k8s.nodeMetrics` | low | node CPU/memory usage (requires metrics-server) |
| `k8s.openApiSchema` | low | fetch the OpenAPI schema for a resource kind (for field autocomplete) |
| `k8s.podCount` | low | running vs total pod counts for a cluster, counted without listing pod bodies |
| `k8s.podLogs` | low | fetch logs for a pod in a connected kube context: the last 200 lines by default (tail_lines to change), or set all_lines to get everything the runtime still retains (can be large). For a log bigger than one answer, use page mode — any of max_bytes, cursor, grep, wait_seconds, since_time, selector or workload: each answer fits under 50,000 bytes and carries next_cursor to read on, search or follow; a selector or workload reads up to 20 pods merged in time order |
| `k8s.podMetrics` | low | pod CPU/memory usage (requires metrics-server) |
| `k8s.podOverview` | low | pod totals, per-node counts and the pods that are not running, without listing pod bodies |
| `k8s.podsForPvc` | low | list pods in a namespace that mount a given PersistentVolumeClaim |
| `k8s.podsForSelector` | low | list pods matching a label selector (a workload's managed pods) |
| `k8s.podsForServiceAccount` | low | list pods in a namespace running as a given ServiceAccount |
| `k8s.podsOnNode` | low | list pods scheduled on a node across all namespaces |
| `k8s.prometheusDiscover` | low | find a Prometheus-compatible query API running in the cluster |
| `k8s.prometheusQuery` | low | run a PromQL instant query against an in-cluster Prometheus |
| `k8s.prometheusQueryRange` | low | run a PromQL query over a range of time against an in-cluster Prometheus |
| `k8s.queryPodEndpoint` | low | Query an HTTP endpoint (such as /metrics, /healthz, or custom app endpoints) inside any running pod via an on-demand API port-forward tunnel. Automatically resolves pod by selector or name, auto-detects metric/service ports, and supports line filtering. |
| `k8s.rbacSubjects` | low | list every ServiceAccount, and every User and Group that an RBAC binding names |
| `k8s.resourceTree` | low | fetch relationship lineage tree (ancestors via ownerReferences and dependents) for any resource |
| `k8s.serviceHealthProbe` | low | evaluates service port mapping, targetPort alignment with containerPorts, and EndpointSlice readiness |
| `k8s.subjectAccess` | low | show what RBAC grants a ServiceAccount, User or Group across the cluster, and which bindings grant it |
| `k8s.synthesizeClusterKubeconfig` | low | synthesize a one-context kubeconfig from Add-cluster form fields |
| `k8s.testClusterConnection` | low | probe a kubeconfig context's server reachability (no exec plugins run) |
| `k8s.topologyGraph` | low | graph the ingresses, services, workloads and dependencies of one or more namespaces |
| `k8s.validateManifest` | low | validate a resource manifest against the API server (dry-run, strict) |
| `k8s.whoCan` | low | list the ServiceAccounts, Users and Groups that RBAC allows a verb on a resource, and which bindings allow it |
| `k8s.whyNotReady` | low | assembles structured root-cause evidence for unready or crashing pods (container states, exit codes, failing probes, warning events, and capped log tail) |
| `k8s.whyPending` | low | diagnoses why a pod is stuck pending by evaluating scheduler node rejection counts, pod resource requests, unbound PVCs, and scheduling events |

### Kubernetes — sensitive read (7)

| Tool | Impact | Summary |
| --- | --- | --- |
| `k8s.diffSecret` | medium | diff one Secret's draft against the cluster via server dry-run apply, values included (sensitive) |
| `k8s.getSecret` | medium | read a Secret's values, annotations and manifest (sensitive; data is base64-encoded) |
| `k8s.nodeJournalLogs` | medium | retrieve journalctl logs for a service on a node via SSH |
| `k8s.nodeRuntimeDiagnostics` | medium | run non-invasive host diagnostics (containers, dmesg, disk, memory, process) on a node via SSH |
| `k8s.nodeServiceStatus` | medium | check the status of a systemd service (e.g. rke2-server, kubelet) on a node via SSH |
| `k8s.podConnections` | medium | read the established TCP connections of pods, from their own /proc/net/tcp |
| `k8s.topologyProbe` | medium | the topology graph, plus each pod's open connections read over pods/exec (one exec per pod) |

### Kubernetes — needs confirmation (15)

| Tool | Impact | Summary |
| --- | --- | --- |
| `k8s.annotate` | medium | Write one fixed annotation on the reviewed resource, as an app's action declares it; requires confirmation |
| `k8s.applyManifest` | medium | server-side apply resource manifests (YAML, multi-doc); creates or updates |
| `k8s.cordonNode` | medium | cordon or uncordon a node (set spec.unschedulable) |
| `k8s.cronjobSetSuspend` | medium | suspend or resume a CronJob (set spec.suspend) |
| `k8s.cronjobTriggerNow` | medium | run a CronJob immediately by creating a Job from its jobTemplate |
| `k8s.mergePatch` | high | Send the fixed merge patch an app's action declares, past the host deny-list, to the reviewed resource; requires confirmation |
| `k8s.requestCordonNode` | medium | Request cordon or uncordon of the reviewed Node without eviction; requires confirmation |
| `k8s.requestRolloutRestart` | high | Request a rolling restart of the reviewed built-in workload; requires confirmation |
| `k8s.rolloutRestart` | medium | trigger a rolling restart of a workload |
| `k8s.rolloutUndo` | medium | roll a Deployment back to an earlier revision (kubectl rollout undo --to-revision) |
| `k8s.runKubeBench` | high | run the CIS Kubernetes Benchmark (kube-bench) on a node as a one-off Job, wait for it, and return the failed and manual-review checks with their remediation |
| `k8s.scale` | medium | set the replica count of a workload (Deployment/StatefulSet/ReplicaSet) |
| `k8s.setFields` | medium | Set fixed spec fields on the reviewed resource, as an app's action declares them; requires confirmation |
| `k8s.setStatusCondition` | medium | Write one status condition on the reviewed resource through the status subresource, as an app's action declares it; requires confirmation |
| `k8s.updateConfigData` | medium | update ConfigMap or Secret values in place (merge patch) |

### Kubernetes — destructive (8)

| Tool | Impact | Summary |
| --- | --- | --- |
| `k8s.createNodeDebugPod` | high | create a privileged debug pod on a node that nsenters into the host namespaces; delete it when the shell closes (destructive) |
| `k8s.debugPod` | high | attach an ephemeral debug container to a running pod and return its name; exec into that container for a debugger shell (destructive) |
| `k8s.deleteContext` | high | delete a context and its associated cluster and user from its kubeconfig source |
| `k8s.deletePod` | high | delete a pod in a connected kube context (destructive) |
| `k8s.deleteResource` | high | delete any supported resource by kind/namespace/name (destructive); a custom resource also takes its group, version and plural |
| `k8s.drainNode` | high | cordon a node and evict its evictable pods (destructive) |
| `k8s.evictPod` | high | evict a pod via the eviction API (respects PodDisruptionBudgets) |
| `k8s.nodeServiceRestart` | high | restart a system service (e.g. rke2-server, kubelet) on a node via SSH (confirm-gated) |

### Helm — read-only (5)

| Tool | Impact | Summary |
| --- | --- | --- |
| `k8s.getHelmRelease` | low | fetch a Helm release's values, manifest, and revision history |
| `k8s.helmSearchRepo` | low | search configured Helm repos for a chart by name, resolving its full ref and available versions |
| `k8s.helmTemplate` | low | render a chart's manifests locally (helm template) for preview |
| `k8s.helmVersion` | low | report the installed Helm client version (detects whether helm is available) |
| `k8s.listHelmReleases` | low | list installed Helm releases (latest revision of each) |

### Helm — needs confirmation (5)

| Tool | Impact | Summary |
| --- | --- | --- |
| `k8s.helmInstall` | medium | install a Helm chart as a new release |
| `k8s.helmRepoAdd` | medium | add a chart repository to the local Helm config |
| `k8s.helmRepoUpdate` | medium | refresh the local cache of chart repositories |
| `k8s.helmRollback` | medium | roll a Helm release back to a previous revision |
| `k8s.helmUpgrade` | medium | upgrade an existing Helm release (new chart version and/or values) |

### Helm — destructive (1)

| Tool | Impact | Summary |
| --- | --- | --- |
| `k8s.helmUninstall` | high | uninstall a Helm release |

### Toolbox — read-only (3)

| Tool | Impact | Summary |
| --- | --- | --- |
| `toolbox.diagnoseContext` | low | diagnose a kube context's exec-auth tool requirements: which external tools it needs and whether each is installed, off the app PATH, or missing |
| `toolbox.searchPlugins` | low | search the krew index for kubectl plugins (name, description, installed) |
| `toolbox.status` | low | inventory the managed CLI toolchain (kubectl, krew, helm): whether each is installed, its path and version, and whether srelens manages it |

### Toolbox — needs confirmation (6)

| Tool | Impact | Summary |
| --- | --- | --- |
| `toolbox.installHelm` | medium | download the latest helm release into ~/.srelens/bin, verified against its published checksum |
| `toolbox.installKrew` | medium | download the latest krew, verify it, and bootstrap it into ~/.krew (the engine for kubectl plugin installs) |
| `toolbox.installKubectl` | medium | download the latest stable kubectl into ~/.srelens/bin, verified against the dl.k8s.io checksum |
| `toolbox.installPlugin` | medium | install a kubectl plugin from the krew index |
| `toolbox.removePlugin` | medium | remove an installed krew plugin |
| `toolbox.upgradePlugin` | medium | upgrade an installed krew plugin |

### Server — read-only (20)

| Tool | Impact | Summary |
| --- | --- | --- |
| `extensions.bindingAvailability` | low | Check which declared app bindings this cluster serves |
| `extensions.catalog` | low | Browse the native extension catalog with a durable cache; never connects clusters |
| `extensions.catalogManifest` | low | Download and checksum-verify a catalog manifest for permission review; does not install it |
| `extensions.list` | low | List installed declarative extensions |
| `extensions.packageManifest` | low | Verify an app package file (.srelens-extension) and return its manifest for permission review; does not install it |
| `extensions.pods` | low | List the pods, and for a port-forward through a Service the Services, that one of an app's pod bindings may reach |
| `extensions.queryProvider` | low | Run one of an enabled app's metric, log or trace provider queries for a workload or pod, through its network.http binding, and answer the data the host draws |
| `extensions.read` | low | Read a declared custom-resource contribution, or send a declared network.http request, from an enabled extension |
| `extensions.resolveCards` | low | Resolve the cluster dashboard cards an enabled extension declares, each to a figure or the reason it has none |
| `extensions.resolveColumns` | low | Resolve native extension table columns and badges in one batch |
| `extensions.resolveLinks` | low | Resolve an app's resource relationship links for a resource Inspector |
| `extensions.resolvePanels` | low | Resolve declarative app panels for a resource Inspector |
| `extensions.resolveReverseLinks` | low | Resolve the resources whose app resource links name a resource, for its Inspector |
| `extensions.resource` | low | Inspect the selected resource of an enabled app |
| `extensions.streams` | low | Report the open app streams in this process and the traffic each app has sent |
| `extensions.validate` | low | Check a declarative extension manifest exactly as installing it would and return every problem; does not install it |
| `github.rolloutCause` | low | why an Argo sync rolled out: the github.com commits between the previous and the synced revision that touched the app's path, and the pull requests they came from |
| `ping` | low | health check; echoes the input back as { pong: <input> } |
| `settings.get` | low | read durable desktop settings; omit key to return the complete map |
| `skills.get` | low | retrieve an SRE playbook or diagnostic skill by name (e.g. crashloop-triage, pending-pod, oomkilled, node-pressure, service-no-endpoints, rollout-stuck, cluster-summary, argo-triage) |

### Server — needs confirmation (5)

| Tool | Impact | Summary |
| --- | --- | --- |
| `extension.secretStore` | medium | Set or clear a secret an app keeps in srelens's encrypted secrets vault; write-only, never returns a value; requires approval |
| `extensions.action` | high | Run a declared action on an app resource; requires explicit confirmation |
| `extensions.configure` | medium | Install, enable, remove or configure local extensions; requires approval |
| `extensions.runJob` | medium | Run a scoped container Job for an installed app and collect its bounded result |
| `settings.set` | medium | atomically write or remove durable desktop settings |

## App tools

Every installed app that is on adds its operations as tools named `plugin/<app id>/<operation>`: each reader binding, each declared action and, for an executable app, each ordinary operation its sidecar answers. Streaming operations use owned native streams and are not ordinary request tools. A pod binding (logs, exec, a port-forward) is a session an app's view opens, not a tool. Which tools there are depends on what is installed, so `tools/list` is the list: a server with app tools advertises `tools.listChanged`, and sends `notifications/tools/list_changed` whenever an app is installed, updated, rolled back, enabled, disabled, blocked or removed. A change another srelens process made is noticed the next time the tools are listed or called, or by a session that can be pushed to within a few seconds.

A tool's schema and its gate are the host's, never the app's. A reader takes `context` and, when it takes one, `namespace`; an action takes `context`, `namespace`, `name`, `uid` and `resourceVersion`; a sidecar operation takes the typed inputs it declares, each held to its type and length before the sidecar sees it. Readers and actions run through the same broker paths as `extensions.read` and `extensions.action`, and a gated tool asks the same consent as any other gated tool. When an app changes, the tools it had are withdrawn: a caller still holding them is refused.

| An app's | Host capability behind it | Gated as | Impact |
| --- | --- | --- | --- |
| reader | `k8s.listCustomResource` | read-only | low |
| reader | `k8s.listEvents` | read-only | low |
| reader | `k8s.listDeployments` | read-only | low |
| reader | `k8s.listStatefulSets` | read-only | low |
| reader | `k8s.listDaemonSets` | read-only | low |
| reader | `k8s.listWorkloadImages` | read-only | low |
| reader | `k8s.listNodes` | read-only | low |
| reader | `network.http` | read-only | low |
| declared action | `k8s.annotate` | needs confirmation | medium |
| declared action | `k8s.setFields` | needs confirmation | medium |
| declared action | `k8s.setStatusCondition` | needs confirmation | medium |
| declared action | `k8s.mergePatch` | needs confirmation | high |
| declared action | `k8s.requestRolloutRestart` | needs confirmation | high |
| declared action | `k8s.requestCordonNode` | needs confirmation | medium |
| sidecar operation, of an app that declares no action | its app's readers, through the broker | read-only | low |
| sidecar operation, of an app that declares no action and binds `k8s.connectPod` | its app's readers, through the broker, and tunnels to the pods it is scoped to | needs confirmation | high |
| sidecar operation, of an app that declares actions | its app's readers and declared actions, through the broker | needs confirmation | at least medium, and at least its highest action's |

An executable app's sidecar reaches the host only through the broker ([#573](https://github.com/srelens/srelens/issues/573)): what its app's readers read, and its app's declared actions. So an operation of an app that declares none is not gated, and it changes nothing outside its sandbox unless the app binds `k8s.connectPod`: a sidecar that connects to a pod can send it anything, so the app's operations are not read-only, are high impact, and an agent's call to one is confirmed per call; where nobody can be asked, headless, it is refused unless the process was started with `--mcp-allow-destructive` and the call says `_confirm`. The app's own pages run them without a prompt, on the grant given at install, and what the sidecar sends is never confirmed byte by byte. One of an app that declares actions, and binds it too, is never below high. One of an app that declares actions is gated as the strongest of them, and each write the sidecar then asks for is put to a person again, naming the app; where nobody can be asked, headless, it is refused. Either way an operation's arguments are the app's own vocabulary, so the audit log redacts them whole.

## Prompts

4 built-in prompts:

| Prompt | Description | Arguments |
| --- | --- | --- |
| `node-pressure` | Triage a node reporting resource pressure | context (required), node |
| `pod-crashloop` | Work out why a pod keeps restarting | context (required), namespace, pod |
| `pod-pending` | Work out why a pod will not schedule | context (required), namespace, pod |
| `service-no-endpoints` | Work out why a service has no endpoints | context (required), namespace, service |

## Resources

`resources/list` returns only these 2 fixed resources:

| URI | Description |
| --- | --- |
| `k8s://contexts` | Contexts srelens can connect to, and which is current. |
| `k8s://catalog` | Every tool, prompt and resource template this server exposes. |

Object addressing is discovered through `resources/templates/list`, which returns these 4 URI templates:

| URI template | Description |
| --- | --- |
| `k8s://{context}/{namespace}/{kind}/{name}` | A resource's manifest as YAML. Use `-` as the namespace for cluster-scoped kinds. Secrets are not addressable — read them with the k8s.getSecret tool. |
| `k8s://{context}/{namespace}/{kind}/{name}/events` | Events whose involved object is this resource. |
| `k8s://{context}/{namespace}/Pod/{name}/logs` | Recent log output for a pod's default container. Omitting the container is only valid for a single-container pod. |
| `k8s://{context}/{namespace}/Pod/{name}/logs/{container}` | Recent log output for one named container. Required for a multi-container (e.g. sidecar) pod, where Kubernetes rejects a log request with no container named. |

## Client configuration

### Claude Desktop

Add to `claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "srelens": {
      "command": "srelens",
      "args": ["--mcp-stdio"]
    }
  }
}
```

### Claude Code

```bash
claude mcp add srelens -- srelens --mcp-stdio
```

### Generic stdio client

Spawn the binary and speak newline-delimited JSON-RPC on stdin/stdout:

```json
{
  "command": "srelens",
  "args": ["--mcp-stdio"]
}
```

### Headless consent

Both transports refuse gated tools by default. To pre-authorise them for an unattended session, add `--mcp-allow-destructive` (mutations) or `--mcp-allow-sensitive-reads` (secret reads).

### HTTP transport

`--mcp-http <addr>` starts a **separate, headless** MCP server process — it does not attach to an already-running GUI, and will fail to bind if the GUI's own Settings → MCP toggle already holds the port. (To share the GUI's process and its in-app confirm dialog instead, use Settings → MCP → Run the MCP server in the running desktop app.) Either way, point an HTTP-capable client at the address with the bearer token as `Authorization: Bearer <token>` — read from `SRELENS_MCP_TOKEN` for the headless process, or from Settings → MCP for the in-app one; never from argv:

```json
{
  "mcpServers": {
    "srelens": {
      "url": "http://127.0.0.1:8765/mcp",
      "headers": { "Authorization": "Bearer <token>" }
    }
  }
}
```

