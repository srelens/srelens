# Developer guide

This guide covers everything you need to build, test, and extend srelens.

## Prerequisites

- **Rust** (stable) — install via [rustup](https://rustup.rs). The toolchain is pinned by `rust-toolchain.toml` (stable + `llvm-tools-preview` for coverage).
- **Node.js 26** is the development default; **Node.js 24 LTS** is also supported. Run `nvm install && nvm use` from the repository root. `.nvmrc` selects the default major for developers and CI/release workflows; `package.json` declares supported majors and `engineStrict` in `pnpm-workspace.yaml` rejects unsupported versions during installation. CI builds, typechecks, and tests both supported majors.
- **pnpm 11+**. Its exact version is pinned by `packageManager` in `package.json`, and pnpm switches to it on its own — don't install a different one alongside it.
- **Tauri v2 system dependencies** — see the [official prerequisites](https://v2.tauri.app/start/prerequisites/) (on macOS: Xcode command-line tools; on Linux: webkit2gtk and friends).
- A kubeconfig with at least one reachable cluster ([kind](https://kind.sigs.k8s.io) or k3d works well for development).
- **Docker** — only if you want to build or run the [web app](#web-mode) locally.

## Getting started

```sh
pnpm install       # installs all workspace JS dependencies
pnpm dev           # runs `tauri dev`: Vite dev server + Rust backend with hot reload
```

The first `pnpm dev` compiles the full Rust dependency tree and takes a few minutes; subsequent runs are incremental.

> **Note:** Cargo build caches embed absolute paths. If you move or rename the repository directory, run `cargo clean` before building again.

### Everyday commands

| Command | What it does |
| --- | --- |
| `pnpm dev` | Launch the desktop app in dev mode |
| `pnpm test` | All JS/TS tests via Vitest, with coverage |
| `pnpm --filter @srelens/desktop test:watch` | Vitest in watch mode |
| `cargo test` | All Rust tests across the workspace |
| `cargo llvm-cov --workspace --summary-only` | Rust tests with a coverage report |
| `pnpm build` | Production frontend build (`vite build`) |
| `pnpm tauri build` | Packaged, installable desktop binaries |
| `pnpm tauri icon apps/desktop/src-tauri/icons/icon.svg` | Regenerate the full app icon set from the source SVG |
| `UPDATE_CATALOG=1 cargo test -p srelens-registry` | Regenerate the committed capability catalog after adding a capability |
| `UPDATE_CATALOG=1 cargo test -p srelens-plugin-host --test schema` | Regenerate the committed extension manifest schema after changing a manifest field |
| `UPDATE_CATALOG=1 cargo test -p srelens-sidecar-protocol --test schema` | Regenerate the committed sidecar protocol schema after changing a protocol type; then run `go generate ./...` in `sdk/go`, whose generated types CI holds to the schema |
| `cargo test -p srelens-sidecar -p srelens-sidecar-hello-world` | The Rust sidecar SDK and its example, which runs the real binary under the supervisor |
| `cargo tree -p srelens-sidecar -e no-dev` | What a sidecar author builds: no `schemars`, because the protocol crate's JSON-Schema generation is its `schema` feature, off by default. In this workspace, without `-e no-dev`, the tree lists it through the dev-dependencies the tests use; a sidecar outside it never does. `sdk/rust/tests/dependencies.rs` holds this, and CI builds the SDK this way |
| `cd sdk/go && go test ./...` | The Go sidecar SDK (CI adds `-race`, which needs cgo and a C compiler) |
| `cd sdk/go && go generate ./...` | Regenerate `protocol/protocol_gen.go` after the protocol schema changes |
| `go build -C sdk/examples/hello-world/go -o "$PWD/target/hello-world-go" .`, then `SRELENS_HELLO_WORLD_GO="$PWD/target/hello-world-go" cargo test -p srelens-sidecar-hello-world --test supervised -- --ignored` | The Go example under the supervisor; add `--test sandboxed` and the sandbox variables in the next row to run both examples in the sandbox too (on Windows, the binary ends `.exe` and the path must be a Windows one, such as `$(pwd -W)` in Git Bash) |
| `go build -C sdk/examples/pod-connect/go -o "$PWD/target/pod-connect" .`, then `SRELENS_LIVE_CONTEXT=kind-x SRELENS_LIVE_SIDECAR="$PWD/target/pod-connect" SRELENS_LIVE_CALLS='[{"operation":"fetch","input":{"cluster":"kind-x","namespace":"team","object":"web","pod":"<a pod of web>"},"expect":"HTTP/1."}]' cargo test -p srelens-registry --lib live_pod_connect -- --ignored --nocapture` | An executable app's pod tunnels against a live cluster: installs the manifest (`SRELENS_LIVE_MANIFEST`, default the Go pod-connect example's) with that binary in a temporary inventory, runs each call through `extensions.callOperation` under the supervisor without the sandbox, and prints the `k8s.connectPod` audit records; a call may say `expectError` instead of `expect`. Only the kubeconfig is read (on Windows, the binary ends `.exe` and the path must be a Windows one) |
| `cargo build -p srelens-plugin-host --bin srelens-sandbox-launch`, then `SRELENS_SANDBOX_LAUNCHER="$PWD/target/debug/srelens-sandbox-launch" SRELENS_HELLO_WORLD_GO="$PWD/target/hello-world-go" cargo test -p srelens-sidecar-hello-world --test sandboxed --test supervised -- --ignored --test-threads=1` | The example inside the OS sandbox, run from the workspace root (Linux needs the launcher built first and passed as an absolute path; it asks the systemd user manager for a delegated scope, and without a user session needs `SRELENS_SANDBOX_CGROUP_ROOT`; on Windows neither variable is needed) |
| `PROPTEST_RNG_SEED=7 PROPTEST_CASES=10000 cargo test -p srelens-registry --lib fuzzing` | Run the extension parser property tests past their fixed cases |
| `cargo +nightly fuzz run manifest` | Fuzz an extension parser (Linux or macOS, nightly); setup in [docs/extensions/testing.md](extensions/testing.md#fuzzing) |
| `osv-scanner scan source --config=osv-scanner.toml --recursive .` | Run a local Cargo, pnpm and Go dependency audit with the repository's reviewed, expiry-bound dispositions |

Live-cluster suites are `#[ignore]`d and need an explicit run — see [Testing standards](#testing-standards).

## Architecture

srelens builds **two hosts on one shared core**. The desktop app (Tauri) and the
headless web server (axum) both assemble the *same* capability registry and drive
the *same* streaming cores; they differ only in how they reach the user — Tauri
commands and events versus HTTP and WebSocket frames.

```mermaid
flowchart TD
    subgraph FE["Frontend · React 19 + TypeScript · apps/desktop/src"]
        COMP["components/<br/><small>feature views: browser, logs, terminal…</small>"]
        LIBD["lib/<br/><small>data layer: watches, actions, helm, exec</small>"]
        UIK["ui/ + components/ui<br/><small>design-system primitives</small>"]
        SHIM["transport/<br/><b>the only host-aware module</b><br/><small>isTauri picks tauriTransport or webTransport</small>"]
    end

    subgraph HOSTS["Hosts · one core, two front doors"]
        DESK["<b>Desktop host</b><br/>apps/desktop/src-tauri<br/><small>bridge.rs · stream commands<br/>TauriSink → Tauri events</small>"]
        WEBH["<b>Web host</b><br/>crates/server<br/><small>axum · SQLite · session + OIDC auth<br/>per-user envs · WS hub · /pf proxy</small>"]
    end

    AGENT(["AI agent<br/><small>MCP client</small>"])

    subgraph CORE["Shared Rust core · crates/"]
        REG["<b>registry</b><br/><small>assembles every capability<br/>Tauri-free — the single source of truth</small>"]
        MCPC["<b>mcp</b><br/><small>tools · prompts · k8s:// resources<br/>subscriptions · policy · audit</small>"]
        CAP["<b>capability</b><br/><small>Capability + Registry types:<br/>id, schemas, annotations, handler</small>"]
        KUBE["<b>kube</b><br/><small>kubeconfig · clusters · watches<br/>actions · helm · metrics · CRDs</small>"]
        STR["<b>streams</b><br/><small>exec · logs · forward<br/>terminal · helm · watch → EventSink</small>"]
    end

    K8S[("Kubernetes<br/>API servers")]

    COMP --> LIBD
    COMP -.->|"composes"| UIK
    LIBD --> SHIM
    SHIM -->|"Tauri commands + events"| DESK
    SHIM -->|"HTTP /api + WebSocket"| WEBH
    AGENT -->|"stdio or loopback HTTP"| MCPC

    DESK --> REG
    WEBH --> REG
    DESK --> STR
    WEBH --> STR
    MCPC --> REG
    REG --> CAP
    REG --> KUBE
    REG -.->|"kind_resolver"| MCPC
    STR --> KUBE
    KUBE --> K8S

    classDef anchor stroke-width:3px
    class REG anchor
```

The two hosts differ only in how they reach the user. Everything below `crates/registry` is shared, and `crates/registry` is deliberately Tauri-free so the headless server binary builds the identical capability set.

### The crates

| Crate | Role |
| --- | --- |
| `crates/capability` | The `Capability` type itself: id, JSON schemas, safety annotations, async handler, and the `Registry` that holds them — plus the local audit trail, which lives here because the registry is where the desktop bridge and the MCP server meet. No Kubernetes knowledge. |
| `crates/kube` | Everything Kubernetes: kubeconfig discovery and merging, client cache, auth/OIDC resolution, watches, per-resource modules, actions, Helm, metrics, CRDs, toolbox. |
| `crates/streams` | Host-agnostic streaming cores (exec, logs, forward, terminal, helm, watch). Each manager drives a `crates/kube` stream — or, for `terminal` and `helm`, a local PTY/CLI subprocess — and emits into an `EventSink` the host implements: Tauri events on desktop, WebSocket frames on the web. |
| `crates/registry` | **Where capabilities are registered.** Tauri-free on purpose, so the headless server binary builds the identical registry without linking Tauri. Also owns the catalog projection and the MCP `KindResolver`. |
| `crates/mcp` | The MCP server: tools generated from the registry, plus prompts, `k8s://` resources, watch-backed subscriptions, consent policy, and token auth. Transports: stdio and loopback HTTP. The audit log it records to belongs to `crates/capability`, so a call made in the desktop UI lands in the same trail. |
| `crates/server` | The web host: axum router, SQLite (sqlx) store, session + OIDC auth, per-user isolated environments, encrypted kubeconfigs and cluster tokens, WebSocket hub, port-forward proxy. Ships as the `srelens-server` binary. |
| `apps/desktop/src-tauri` | The Tauri shell: window, command bridge, stream commands, updater, settings, MCP wiring. Its `capabilities.rs` is a thin re-export of `crates/registry`. |
| `apps/gpui` | srelens 1.5 (#1172): the desktop app being rebuilt on GPUI Kit, as its own binary (`srelens-gpui`) beside the Tauri app until it replaces it. No WebView and no IPC: it calls the desktop host's registry in process, and reads the Tauri app's settings file. Needs Rust 1.101 or newer. |

### The capability registry (core pattern)

Every backend operation is a `Capability` (`crates/capability`): an id (e.g. `k8s.listPods`), JSON input/output schemas, safety annotations (`read_only`, `destructive`, `requires_confirm`, `sensitive`), and an async handler.

**`crates/registry/src/lib.rs` is the single place capabilities are registered.** It is deliberately Tauri-free: `build_registry()` / `build_registry_with_paths()` produce the same registry for the desktop app and for the headless `srelens-server` binary. `apps/desktop/src-tauri/src/capabilities.rs` only re-exports it.

One registration produces three surfaces:

1. **Tauri** — the UI calls `invoke_capability(id, payload)` through the transport shim.
2. **Web** — the same id is reachable over `/api` in `crates/server`.
3. **MCP** — `crates/mcp` turns each capability into an MCP tool with the same schema.

Four invariants are enforced by tests rather than by review, so "everything is exposed, and nothing mutates without consent" is a build failure when broken:

| Test | Guarantee |
| --- | --- |
| `every_capability_is_mcp_exposed` (`crates/registry`) | The registry and the MCP tool list match exactly, except for UI-only capabilities (`Capability::ui_only`), which must not be tools. `app_logs_and_metrics_never_leave_through_mcp_or_the_audit_trail` pins that set to `extensions.inspect`, `extensions.logs` and `extensions.callOperation`, the native app surfaces ([#575](https://github.com/srelens/srelens/issues/575)). |
| `assert_mutating_capabilities_are_gated` (`crates/mcp/src/completeness.rs`) | Every capability that is not `read_only` is `requires_confirm`. Note the predicate is *mutating*, not *destructive* — a non-destructive capability can still need consent. |
| `every_listed_tool_has_an_object_input_schema` (`crates/registry`) | Every tool `tools/list` serves has an `inputSchema` the MCP TypeScript SDK accepts: `type: "object"` at the root and an object for every property. `every_installed_apps_operation_is_mcp_exposed` holds installed apps' tools to the same check. Cursor drops the whole list when one fails ([#920](https://github.com/srelens/srelens/issues/920)), so `tools/list` adds the root type a tagged enum's `oneOf` lacks and writes a `serde_json::Value` field's `true` as `{}`. |
| `capability_catalog_json_is_in_sync` (`crates/registry`) | The committed `packages/core/src/lib/capability-catalog.json` equals the live registry, so the frontend palette audit can cross-check without linking Rust. Regenerate with `UPDATE_CATALOG=1 cargo test -p srelens-registry`. |
| `committed_manifest_schema_matches_the_contract` (`crates/plugin-host/tests/schema.rs`) | The committed `schemas/extension-manifest.v0.8.json` (the newest supported API line) equals `Manifest::schema()`, and Vitest validates every example manifest against it. An older line's file stays as it was when the next line was cut, and `a_field_missing_from_an_older_lines_schema_is_gated_in_api_fields` fails when the contract has a field that file lacks and `API_FIELDS` does not list. Regenerate with `UPDATE_CATALOG=1 cargo test -p srelens-plugin-host --test schema`. |
| `committed_protocol_schema_matches_the_types` (`sdk/protocol/tests/schema.rs`) | The committed `schemas/sidecar-protocol.v0.2.json` (the newest sidecar API line) equals `srelens_sidecar_protocol::schema()`, generated from the types srelens builds its sidecar messages from. The fixtures in `sdk/protocol/tests/messages/` validate against it, `everything_srelens_writes_is_a_host_message_in_the_protocol_schema` holds what the host writes to it, and the broker's conformance test holds its `host/*` shapes to it. Regenerate with `UPDATE_CATALOG=1 cargo test -p srelens-sidecar-protocol --test schema`. |
| `a_sidecar_built_with_default_features_does_not_build_schemars` (`sdk/rust/tests/dependencies.rs`) | `cargo tree -e no-dev` for `srelens-sidecar`, `srelens-sidecar-protocol` and the Rust hello-world lists no `schemars`: the protocol's JSON Schema is its `schema` feature, off by default, so a sidecar author does not build it. The tests that need the schema (the SDK's, the protocol crate's, `srelens-plugin-host`'s) turn the feature on as a dev-dependency, so their commands need no `--features`. |
| `extension_inventory_schema_json_is_in_sync` (`crates/registry`) | The committed `packages/core/src/lib/extension-inventory.schema.json` equals the Rust inventory and manifest types, and `extensionTypes.test.ts` holds the `@srelens/core` extension types to its field names and optionality. Regenerate with `UPDATE_CATALOG=1 cargo test -p srelens-registry`. |
| `full_capability_suite` (`apps/desktop/src-tauri/tests/e2e.rs`) | Every registered capability is actually exercised against a live kind cluster, or explicitly excluded with a reason. Runs in the `backend` CI job. |

### Long-lived streams

Watches, pod exec, log tails, terminals, helm operations, and port-forwards don't fit request/response. Their logic lives in `crates/streams`, one manager per stream kind, each emitting into an `EventSink`:

- **Desktop** implements `EventSink` over Tauri events (`apps/desktop/src-tauri/src/sink.rs`); the streams are started by dedicated Tauri commands (`start_resource_watch`, `start_pod_exec`, `start_log_stream`, `start_port_forward`, plus matching stop/input commands). Watches, pod exec sessions, app streams, log streams, port-forwards and local terminals belong to the window whose call opened them, and end when it closes or reloads (`apps/desktop/src-tauri/src/window_streams.rs`, [#700](https://github.com/srelens/srelens/issues/700), [#735](https://github.com/srelens/srelens/issues/735)). A helm operation is let go of instead of killed: it runs to the end and the host reports the outcome to every window (`apps/desktop/src-tauri/src/helm.rs`). A node shell's privileged debug pod is the host's to delete ([#734](https://github.com/srelens/srelens/issues/734), `apps/desktop/src-tauri/src/node_shells.rs`): the capability bridge records each one a window creates, by uid, and the host deletes it — pinned to that uid — when its shell ends however it ends, when its window closes or reloads, or when srelens quits. The web page still deletes its own.
- **Web** implements it over WebSocket frames (`crates/server/src/ws/`, `crates/server/src/streams.rs`), started through `/api/command/*`.

The frontend side is identical in both cases and lives in `@srelens/core` (`packages/core/src/lib/`: `watch.ts`, `exec.ts`, `logsStream.ts`, `forward.ts`).

Streams an app's views open go through one generic contract instead of a manager per kind: `crates/streams/src/app.rs` (frames, view ownership, per-app limits, metrics), with the extension broker deciding what an app may open. A new app stream source is a new `source` kind, not a new command: an app's logs, exec and port-forwards (#567) are the `logs`, `exec` and `portForward` sources, held to the binding's pod scope in `crates/registry/src/extensions/pods.rs`, rather than more uses of the core log, exec and forward managers. A log provider (#569) is the `logProvider` source, which polls its backend through `network.http` while its view is open. See [docs/extensions/streams.md](extensions/streams.md).

### The transport shim

`packages/core/src/transport/` is the only frontend code that knows which host it is running in. `transport.ts` picks `tauriTransport` or `webTransport` at load time based on `isTauri()`, and re-exports one interface (`invokeCapability`, `invokeCommand`, `on`, `subscribe`, …). Everything else — stores, components, tests — depends only on that interface. This is what makes the UI testable in jsdom *and* what makes web mode possible at all, so keep `@tauri-apps/api` imports confined to `packages/core/src/transport/`.

### Persisting application settings

Use `settingsStorage` from `@srelens/core` for every persistent preference,
including the selected design. Application bootstrap awaits
`initializeSettingsStorage()` before choosing the design or mounting React.
The adapter reads a synchronous in-memory mirror and writes to the desktop
settings file or the signed-in web user's SQLite settings. Web bootstrap loads
`GET /api/settings`; writes use the existing per-key settings endpoints.

Do not add direct browser-storage writes for preferences. Legacy browser values
are imported from an explicit allowlist, and removed only after backend writes
succeed. Backend settings take precedence over stale local copies. A backend
initialization failure leaves the app readable but does not redirect writes to
local storage. Before reloading after a preference change, await
`flushSettingsWrites({ throwOnError: true })` and keep the current screen if it
fails. Temporary navigation handoffs and unsaved editor drafts are not settings.

### Running the MCP server

```sh
cargo run -p srelens-desktop --no-default-features -- --mcp-stdio
cargo run -p srelens-desktop --no-default-features -- --mcp-http 127.0.0.1:8765
```

The HTTP transport binds to loopback (headless `--mcp-http` refuses any other address unless started with `--mcp-expose-http`; `check_bind_addr` in `crates/mcp/src/http.rs`), requires a bearer token (`crates/mcp/src/auth.rs`, supplied via `SRELENS_MCP_TOKEN` — never a flag, since argv is readable via `ps`), and checks the `Host` header on every route to block DNS rebinding. Gated tools go through an injected `ConfirmPolicy` (`crates/mcp/src/policy.rs`), which receives a `ConsentKind` derived from the capability's annotations: a gated capability that is `read_only` is a `SensitiveRead`, anything else gated is `Destructive`. The desktop app prompts in-app for both; headless runs need `"_confirm": true` on the call plus the matching flag (`--mcp-allow-destructive` or `--mcp-allow-sensitive-reads`) — `_confirm` alone never authorizes anything, and neither flag implies the other.

Beyond tools, the server implements:

- **Prompts** (`crates/mcp/src/prompts.rs`) — canned diagnostic flows, with bodies in `crates/mcp/src/prompts/*.md` as `discover`/`targeted` pairs (pod-crashloop, pod-pending, node-pressure, service-no-endpoints), plus user-authored prompts from a host-supplied directory. A test asserts every tool a prompt names really exists and is on the read-only allowlist.
- **Resources** (`crates/mcp/src/resources.rs`) — `k8s://` URIs resolved through a `KindResolver`. Secrets are deliberately *not* addressable as resources; they stay behind the gated `k8s.getSecret` tool, which is what keeps "the consent gate never fires on a resource read" true.
- **Subscriptions** (`crates/mcp/src/subscriptions.rs`) — watch-backed `resources/subscribe` on both transports: stdio pushes on its stdout, HTTP on the `GET /mcp` SSE stream (`crates/mcp/src/http.rs`, #193), with every watch scoped to the stream that requested it.

Every component fails closed: an `McpServer` whose host wires nothing denies every gated call, resolves no kinds, and refuses every subscription.

See [MCP.md](MCP.md) for the full security model.

## Web mode

srelens also runs as a multi-user web server in a container — same registry, same
streams, different host. `crates/server` owns it, and it ships as its own binary.

```sh
# run the server against the built frontend
pnpm build
SRELENS_DEV_LOGIN=you@example.com \
SRELENS_MASTER_KEY=$(openssl rand -hex 32) \
cargo run -p srelens-server --bin srelens-server -- serve 127.0.0.1:8080 --data ./srelens-data

# or build and run the shipped image
docker compose up --build
```

The `srelens-server` binary embeds the frontend with `rust-embed`, so `pnpm build`
must run before it is compiled for release. The library embeds none: each binary
hands `ServerConfig` the copy it carries, and the desktop app's `serve` mode hands
it the one Tauri embedded, so the desktop does not ship the frontend twice.

Things worth knowing before you touch this crate:

- **The server refuses to start without `SRELENS_MASTER_KEY`**, and without either OIDC config or `SRELENS_DEV_LOGIN`. Both are deliberate fail-closed checks, not conveniences.
- **Every user gets an isolated environment** — their own sealed kubeconfigs, their own materialized files under `$SRELENS_DATA/runtime` (tmpfs in production), their own helm home. Anything you add that touches per-user state goes through `users::UserEnvs`, never a process-wide path.
- **Some capabilities are refused on the web surface**: host shell, toolbox installs, and helm `repo`/`plugin` operations, because on a shared container they would run as the shared UID or leak across users. Denials are enforced at *both* layers, never in the UI alone — `WEB_DENIED_CAPABILITIES` in `crates/server/src/api.rs` for the capability surface, and `WEB_DENIED_COMMANDS` / `HELM_DENIED_SUBCOMMANDS` in `crates/server/src/api_command.rs` for the streaming surface.
- **Web mode is single-instance.** SQLite, in-memory OIDC login state, live WebSockets, and port-forwards are all per-process; a second replica breaks logins and streams and risks database corruption.
- OIDC HTTP clients disable redirect following on purpose — the issuer URL can come from a user's kubeconfig, and a redirect-following client turns discovery into an SSRF primitive.

See [docs/WEB.md](WEB.md) for deployment, environment variables, cluster OIDC sign-in, and the full security model.

## Testing standards

Development is **test-driven — this is mandatory, not aspirational**:

1. Write a failing test that motivates the change (red).
2. Make it pass with the simplest implementation (green).
3. Refactor with the tests as a safety net.

**Coverage floors, enforced in CI:**

- TypeScript: **85% lines, 80% branches, 76% functions** (Vitest `thresholds` in the root `vitest.config.ts`).
  Measured across `apps/desktop` and `packages/core` together: the floors were set when all
  frontend code lived in one package, and each alone now sits below one of them. Run with
  `pnpm test` — `pnpm -r test` skips the workspace root and so enforces nothing.
  `src/main.tsx`, the test setup, and `PodTerminal.tsx` (xterm DOM integration, verified live) are excluded.
- Rust: **55% lines, ratcheting toward 85** — the Tauri runtime shell is excluded from measurement via `--ignore-filename-regex`, and much of `crates/kube` needs a live cluster to exercise; the floor rises as cluster-bound integration tests land.

Never lower either floor.

Test placement conventions:

- Rust: unit tests in `#[cfg(test)]` modules next to the code.
- TypeScript: `Foo.test.tsx` / `foo.test.ts` beside `Foo.tsx` / `foo.ts`. Component tests use Testing Library against the transport shim (mocked), not Tauri.

### Node.js and browser storage in tests

Node.js 25 and later expose their own Web Storage globals. They are not the
per-window storage the frontend uses: without a storage file, Node 26's
`localStorage` getter can throw. Every Vitest project uses `TEST_EXEC_ARGV`
from `vitest.shared.ts` to disable Node Web Storage **in test workers only**,
before jsdom initializes. Browser tests then use jsdom's isolated storage;
Node-only tests have no browser storage. Do not supply a shared
`--localstorage-file` to make tests pass. Application settings still persist
through the backend `settingsStorage` adapter.

### Live-cluster tests

Suites that need a real cluster are `#[ignore]`d so a plain `cargo test` stays fast and offline. Run them explicitly against a kind cluster:

```sh
kind create cluster --name srelens-e2e
export SRELENS_E2E_CONTEXT=kind-srelens-e2e
cargo test -p srelens-desktop --test e2e -- --ignored --nocapture --test-threads=1
cargo test -p srelens-kube --test helm_lifecycle -- --ignored --nocapture --test-threads=1
```

The e2e suite prints `covered N/M capabilities` and fails if any registered capability is neither exercised nor explicitly excluded with a reason — so a new capability cannot land with no end-to-end case.

For the extension and GitOps capabilities it applies minimal Flux and Argo CD CRDs from `apps/desktop/src-tauri/tests/fixtures/gitops-crds.yaml` and deletes them in teardown. Use a throwaway cluster: the suite refuses one that already has real Flux or Argo CD CRDs, rather than replace them.

### Accessibility check

Automated tests catch labels and roles; they cannot tell you whether the app is
usable without a mouse. Run this by hand before a release, and after any change
to navigation, dialogs, or the tab bar.

**Keyboard, no mouse.** Unplug it or sit on your hands.

1. From a fresh launch, `Tab` through the window. Every stop must be visible —
   there is a focus ring on everything focusable, so a stop you cannot see is a
   bug, not a subtlety.
2. Reach a cluster from the hotbar and a resource list from the sidebar using
   only `Tab`, arrow keys, and `Enter`. Collapsible rows announce themselves via
   `aria-expanded` and toggle on `Enter`/`Space`.
3. `Cmd/Ctrl-K` opens the palette; typing filters; `↑`/`↓` and `Enter` run a
   command; `Esc` closes it and returns focus to where you were.
4. `?` opens the shortcut sheet; `Esc` closes it. In a search field, `?` types a
   question mark instead — check that too.
5. Open a resource detail drawer. Focus moves into the panel, and `Esc` closes
   it and hands focus back to the row you opened it from. The drawer is
   deliberately not modal — it sits beside the list rather than over it — so
   `Tab` is free to leave it; that is correct, not a bug.

**Screen reader.** VoiceOver on macOS (`Cmd-F5`), NVDA on Windows, Orca on
Linux. With the rotor / element list:

1. Landmarks list both navigation regions by name: **Clusters** (hotbar) and
   **Cluster resources** (sidebar).
2. Every button announces a name, not "button" alone — icon-only controls carry
   an `aria-label` and their icon is `aria-hidden`.
3. Resource tables announce as tables with column headers, and row navigation
   reads the header with each cell.
4. Opening a dialog announces its title; closing returns you to the trigger.

Anything that fails belongs in an issue with the step number, the assistive
technology, and its version.

## Adding a new capability (walkthrough)

1. **Write the handler test-first** in the right `crates/kube` module (or a new one): a `pub fn <name>_capability(cache: …) -> Capability` returning schemas derived with `schemars` and an async handler.
2. **Register it** in `crates/registry/src/lib.rs` — the Tauri, web, and MCP surfaces all appear automatically.
3. **Annotate safety** — mark it `read_only`, or `requires_confirm` (plus `destructive`/`sensitive` where they apply) so MCP hints and UI confirmations are driven from one place. A mutating capability that is not confirm-gated fails the build. (Web denial is *not* annotation-driven — see step 7.)
4. **Regenerate the catalog** — `UPDATE_CATALOG=1 cargo test -p srelens-registry`, and commit the updated `packages/core/src/lib/capability-catalog.json`.
5. **Add an e2e case** in `apps/desktop/src-tauri/tests/e2e.rs`, or exclude it there with an explicit reason.
6. **Consume it in the UI** — call it through the data layer in `@srelens/core`, never directly from a component.
7. **Consider web mode** — if the capability cannot be safe on a shared multi-user container, add it to `WEB_DENIED_CAPABILITIES` in `crates/server/src/api.rs`.
8. Run `cargo test && pnpm test` and check coverage before opening a PR.

## Continuous integration

`.github/workflows/ci.yml` runs these jobs on every push and PR to `dev`, `main` or `feat/ui-next`:

- **frontend** (and **frontend (Node 24)**) — typecheck, `pnpm build`, Vitest with the coverage threshold, and the release and performance-baseline script tests.
- **backend** — one `cargo llvm-cov` run over the workspace unit suites and, on a kind cluster with helm, the `#[ignore]`d live-cluster suites: the full capability e2e suite (which enforces capability coverage) and the helm lifecycle suite. It then enforces the ratcheting coverage floor. Without the live-cluster half a new capability could land with no end-to-end case.
- **sandbox conformance** — on `ubuntu-24.04` and `windows-latest`: the sidecar sandbox conformance suite (#572) through the production backend, with a cgroup the job delegates on Linux. It is the only job that compiles the Windows backend, so the other sidecar suites run on Windows there too. On Linux it also builds the Rust SDK crates and the example with the protocol crate's `schema` feature off, the way a sidecar author does, and denies warnings in the protocol lib with it off, which catches an item only the schema reads. The feature is on only for builds that include test targets (`cargo test`, `clippy --all-targets`, `llvm-cov`), which take it from the tests' dev-dependencies; a plain `cargo build` has it off, but nothing else builds the SDK crates that way or denies warnings. The tree check, `sdk/rust/tests/dependencies.rs`, runs in `backend` and in this job's Windows step. See [extensions/sidecar-protocol.md](extensions/sidecar-protocol.md#sandbox).
- **smoke (webdriver)** — pull requests only: the built app, driven through tauri-driver against a kind cluster.
- **install script** — shellcheck and the install script's tests, again as root in a container.
- **docker image** — builds the whole container image.
- **extension budgets (release)** — the extension platform's performance budgets (#581) without coverage — the host suite as a release build, the client suite in Vitest — uploaded as the `extension-budgets` artifact so they can be tracked across runs. The same tests run inside `frontend` and `backend`; there, as debug builds under coverage, they hold only counts and generous time ceilings. See [extensions/testing.md](extensions/testing.md#performance-budgets).

All must be green.

`.github/workflows/extension-catalog.yml` runs the `#[ignore]`d live extension catalog check daily, and on pull requests that change anything its verdict depends on: the extension module (`crates/registry/src/extensions.rs` and `extensions/`), `crates/plugin-host`, the reader capabilities app bindings are checked against (`crates/kube/src/crds.rs` and `events.rs`, with `gitops.rs` beside them), their registration in `crates/registry/src/lib.rs`, and `crates/capability`, which derives their schemas: every release in the public catalog must download, match its checksum and publisher signature, and validate on this host. A re-uploaded release asset or a bad signature breaks installs without any commit here, so a schedule is what catches it.

A separate Fuzz workflow (`.github/workflows/fuzz.yml`) runs the extension parsers' cargo-fuzz targets on nightly: for a minute each on a pull request that touches those parsers, their fixtures or `Cargo.lock`, and for fifteen minutes each night. It is not a required check. See [docs/extensions/testing.md](extensions/testing.md#fuzzing).

The macOS watchdog workflow (`.github/workflows/macos-watchdog.yml`) holds a real process to the extension sidecar memory and CPU limits on a macOS runner. It runs on every push to `dev`, `main` or `feat/ui-next`, and on pull requests that change `crates/plugin-host`, the workspace crates it ships with (`crates/capability`, `sdk/protocol`), `Cargo.toml`, `Cargo.lock` or `rust-toolchain.toml`. It is not a required check.

The separate Dependency audit workflow (`.github/workflows/dependency-audit.yml`)
uses OSV-Scanner over every Cargo/pnpm lockfile and Go manifest. On a pull
request it compares primary OSV ID occurrence counts in the target branch and
the proposed merge. If a count increases, OSV Reporter annotates the
source/package diff and fails for a called or unanalyzed group. Cargo and pnpm
findings have no default call analysis and therefore fail; a Go finding proven
uncalled is annotated but does not fail. Moving a lockfile or swapping packages
without increasing an ID's total occurrence count does not fail. The job has
read-only repository access, keeps scan results outside both checkouts, builds
OSV Reporter from the exact scanner release commit, and does not publish SARIF.
Both modes scan tracked files even when `.gitignore` lists them and reject
symbolic-link dependency inputs, so repository metadata cannot silently remove
inputs from the audit. Every tracked lockfile or Go manifest is passed to the
scanner explicitly, which makes an extraction failure fatal instead of silently
omitting that input. Because OSV v2.7 audits Go modules rather than Go workspace
overlays, the audit rejects tracked `go.work` and `go.work.sum` files. Before
coverage, the backend CI job runs Cargo's built-in `metadata --locked` for the
root workspace and the independent sidecar sandbox workspace; a repository
alias cannot shadow that command, so a tracked Cargo manifest change cannot
pass CI by leaving its `Cargo.lock` stale.
Weekly and manual full inventories publish all current findings to the
repository's Code scanning dashboard. Those inventories are informational
because newly disclosed advisories can make an unchanged lockfile vulnerable;
scanner failures still fail the run. CI intentionally uses an empty
configuration for raw results.
`osv-scanner.toml` remains the reasoned, expiry-bound ledger for local triage and
the OSSF Scorecard scan.

Like every repository-local `pull_request` workflow, a proposed change can also
change this workflow's own merge-ref definition. Maintainers must review changes
to `.github/workflows/dependency-audit.yml`. To make the result merge-blocking,
configure `newly introduced vulnerabilities` as a required status check. Where
available, separately protect this workflow through a trusted required-workflow
or review ruleset.

A separate Release workflow (`.github/workflows/release.yml`) publishes on pushes to `main` — Conventional-Commit-driven stable releases. Rolling `dev` pre-releases are **not** cut on every push: they come from a daily 18:00 UTC cron, or on demand via *Run workflow*. AUR publishing is split into `.github/workflows/aur-publish.yml` so it can also be run by hand.

### Release signing key (maintainers)

Release assets are GPG-signed by the `sign-artifacts` job, which activates
automatically once `GPG_PRIVATE_KEY` is present and stays dormant otherwise. The
key must be generated on a maintainer's own machine: a release-signing private
key should never be pasted into a chat, an issue, a CI log, or any tool that
retains input.

**0. Check that gpg can prompt for a passphrase.** GnuPG delegates the prompt to
a `pinentry` program, and a missing or misconfigured one fails the key
generation with `agent_genkey failed: No pinentry` before anything is created.

```bash
grep pinentry ~/.gnupg/gpg-agent.conf 2>/dev/null   # what the agent expects
ls -l "$(grep -oE '/\S*pinentry\S*' ~/.gnupg/gpg-agent.conf 2>/dev/null)"
```

If the configured program is missing, install it (`brew install pinentry-mac`
on macOS; your distribution's `pinentry-gtk2`/`pinentry-curses` on Linux) or
point `pinentry-program` at one you do have, then restart the agent so it picks
up the change:

```bash
gpgconf --kill gpg-agent
```

**1. Generate a dedicated key.** Not a personal key — this one only ever signs
srelens releases, so it can be revoked without collateral damage.

```bash
gpg --quick-generate-key "srelens release signing <releases@srelens.com>" ed25519 sign 3y
```

Note the key id it prints (the long hex string); `$KEYID` below refers to it.

**2. Make a revocation certificate and back both up offline.** Do this *before*
the key signs anything. Without the revocation certificate a lost or compromised
key cannot be retired, only abandoned.

> **Write these OUTSIDE the repository.** Both files are key material and a
> `git add -A` will happily commit them. The revocation certificate is the
> dangerous one: it carries no passphrase, so anyone who obtains it can revoke
> the key permanently and irreversibly. The paths below are absolute for that
> reason — do not run these with the repo as your working directory.

```bash
mkdir -p ~/srelens-keys && chmod 700 ~/srelens-keys
gpg --output ~/srelens-keys/revoke.asc --gen-revoke "$KEYID"
gpg --export-secret-keys --armor "$KEYID" > ~/srelens-keys/signing-key.asc
```

Move both to offline media (not this repo, not a cloud drive that syncs to a
workstation), then remove `~/srelens-keys`. If either file ever reaches a
remote, treat the key as spent and generate a new one: purging the commit does
not help, because the revocation certificate stays valid forever.

**3. Add the CI secrets.** The workflow base64-decodes the private key, so it
must be encoded — a raw armored block loses its newlines through the secret
store.

Pipe it straight into `gh`: the key then never lands on disk or in the
clipboard, so there is nothing to commit by accident.

```bash
# Linux
gpg --export-secret-keys "$KEYID" | base64 -w0 \
  | gh secret set GPG_PRIVATE_KEY --repo srelens/srelens

# macOS — BSD base64 spells the wrap option -b; current macOS also accepts -w0,
# but -b 0 works on both old and new.
gpg --export-secret-keys "$KEYID" | base64 -b 0 \
  | gh secret set GPG_PRIVATE_KEY --repo srelens/srelens

gh secret set GPG_PASSPHRASE --repo srelens/srelens   # prompts; stays out of shell history
```

Confirm with `gh secret list --repo srelens/srelens`. Setting them through the
web UI works too, but then the encoded key exists in a file or on the clipboard
for as long as it takes to paste it.

**4. Publish the public half.** `KEYS` is **cumulative** — export the new key
*alongside* every key already in it, never over the top. Someone verifying an
older release still needs the key that signed it, and needs to be able to see
that key's revocation status; overwriting the file strands those releases with
signatures nobody can check.

Build the new file in a scratch keyring holding the archive plus the new key.
`gpg --export` can only emit keys it actually holds, and it does **not** fail
when asked for one it lacks — it exports what it can and exits 0 — so listing
the retired fingerprints on an export from your own keyring silently drops
every key you no longer have, which is exactly the case after a rotation.

```bash
RING=$(mktemp -d) && chmod 700 "$RING"
gpg --homedir "$RING" --import KEYS            # the keys already published
gpg --export "$KEYID" | gpg --homedir "$RING" --import   # plus the new one
gpg --homedir "$RING" --export --armor > KEYS
rm -rf "$RING"

gpg --send-keys --keyserver hkps://keys.openpgp.org "$KEYID"
```

Confirm nothing was lost before committing — the count must have gone up by
one, and the retired fingerprints must still be listed:

```bash
gpg --with-colons --import-options show-only --import KEYS \
  | awk -F: '/^fpr/{print $10}'
```

For the very first key there is nothing to preserve, so `gpg --export --armor
"$KEYID" > KEYS` is enough.

Commit `KEYS`, then update the fingerprint table in
[docs/INSTALL.md](INSTALL.md#verifying-a-download). On a **rotation**, add a
new row rather than editing the old one, and move the `**current**` marker —
the previous row must keep its fingerprint and gain the release range it
covers, or every release it signed becomes unverifiable even though its key is
still in `KEYS`:

```bash
gpg --fingerprint "$KEYID"
```

This step is not cosmetic, and it is enforced. A `Good signature` only proves
the asset matches whichever key the verifier happens to hold; anyone can upload
a key to a keyserver under any name or address. The published fingerprint is
the only thing that ties a signature back to this project.

It is also the **authoritative record of which key is current**: `sign-artifacts`
refuses to sign a stable release unless the key in `GPG_PRIVATE_KEY` matches the
fingerprint in the row marked `**current**` and that key appears in `KEYS`,
unrevoked. A rotation that updates the secret but not the table — or the
reverse — fails the release rather than publishing signatures the instructions
tell users to reject.

**Rotate in two releases, for `srectl update`.** The TUI's self-update
trusts the keys `KEYS` held when that binary was built, compiled in, and
nothing else (#448). A binary already installed never learns a key added
later. So a new key has to ship before it signs:

1. Add the new key to `KEYS` as in step 4, but leave `GPG_PRIVATE_KEY` and the
   `**current**` row on the old key. Cut a stable release. Every binary from
   then on trusts both keys.
2. In a later release, switch `GPG_PRIVATE_KEY` to the new key and move the
   `**current**` marker to its row.

A binary older than step 1 cannot verify anything the new key signs, so its
users must install by hand once. Two more things follow from compiling the keys
in. Extending a key's expiry also reaches only binaries built after `KEYS`
carries the extension, so extend at least one release before the old expiry.
And revoking a key in `KEYS` protects only binaries built after the
revocation. That is why a lost key also needs the new key in place quickly.

**5. Verify the next release.** After the following release completes, download
one asset and its `.asc` and confirm `gpg --verify` succeeds following only the
public instructions — the signing job failing loudly is not proof the signature
is *usable*.

## Conventions

- **Branching** — `dev` is the default branch; open PRs against it. `main` carries stable releases.
- **Commits** — imperative subject line, body explaining *why* when non-obvious. Stable releases are Conventional-Commit-driven, so use `feat(scope):` / `fix(scope):` prefixes.
- **Formatting** — `cargo fmt` for Rust; the existing Prettier-ish style for TS (match surrounding code).
- **UI** — the new design composes `@srelens/ui-kit` in `packages/ui-next`; shared tokens and component rules live in `packages/ui-kit/src/styles`. Read the [design contract and visibility audit](../design.md) for theme, contrast, typography, density and verification rules. The classic design uses `src/components/ui` (shadcn/radix), `src/ui` and `src/ui/styles.css`. Use the owning design’s tokens rather than ad-hoc colours.
- **No direct Tauri imports** outside `src/transport/`.
- **No host-specific logic in `crates/`** — if a change only makes sense for the desktop or only for the web, it belongs in `apps/desktop/src-tauri` or `crates/server`, not in the shared core.

### macOS executable-app bundles

Release builds prepare `srelens-sandbox-launch` for the same architecture as
Srelens, then load the release-only Tauri binary overlay. The preparation script
signs the helper without the desktop's restricted App ID
entitlements; Tauri copies it unchanged into `Contents/MacOS` beside the host
and notarizes the complete app.
For a local bundle, run from the repository root:

```bash
sh packaging/macos/prepare-launcher.sh aarch64-apple-darwin
pnpm tauri build --target aarch64-apple-darwin --config src-tauri/macos-launcher.conf.json
```

Use `x86_64-apple-darwin` for Intel. Ordinary Cargo/dev builds do not load the
overlay, so they do not require a prebuilt release launcher. The release
workflow checks that the bundled launcher is executable and verifies its
signature on signed builds and executes its error path before the updater
manifest can publish.
