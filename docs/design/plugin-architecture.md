# srelens extension architecture

Status: native-only direction, updated 2026-09-14. This supersedes the earlier
proposal for a Freelens/OpenLens compatibility runtime. The delivery plan and its
decisions are tracked in [#163](https://github.com/srelens/srelens/issues/163).

## Supported contract

Extensions target the versioned srelens manifest and capability broker in
`crates/plugin-host`. The host declares a set of supported extension API versions and
serves each manifest under the highest one its `srelensApiVersion` range matches; the
versioning and compatibility rules are in the
[extension API specification](../extensions/specification.md). The desktop application renders declarative pages,
dashboards, resource details, navigation groups and actions with host components
in the new design; the deprecated classic design shows a notice in their place. No third-party JavaScript executes in the host.
Native Flux and Argo CD manifests are the reference integrations.

The application installs declarative manifests from the catalog, which is signed and
verified against a root the host pins, or as local manifests after an explicit
permission review. There is no developer mode. The catalog delegates app ID namespaces
to publishers, and an ID in a delegated namespace installs only with that publisher's
signature; `org.srelens.` is delegated to the srelens publisher (see
[the signed catalog decision](#decision-a-tuf-style-signed-catalog-not-sigstore-keyless)).
See [Extensions](../EXTENSIONS.md) for installation, examples, supported fields and
current limitations. Executable apps shipped as a preview
([#574](https://github.com/srelens/srelens/issues/574)), with a Rust and a Go SDK under
`sdk/` ([#576](https://github.com/srelens/srelens/issues/576)), unpublished until the
protocol is stable; where they run is in
[Executable apps](../extensions/manifest.md#where-executable-apps-run). Key rotation and
revocation, described below, are future work, not shipped capabilities.

## Data and lifecycle

The backend owns installation, permissions, enabled state, revisions and settings.
It writes the inventory atomically under a cross-process lock. No extension
preference is persisted in browser storage. Every read validates the current
installation and revision; disable, removal and update revoke stale readers.
Already admitted reads may finish. Every load also re-verifies each app's
manifest and stored signature proof. An app that fails is quarantined and
disabled on its own, without affecting the others.

Views pin cluster identity in their routes and broker calls. Contributions use
host theme, density, navigation and searchable namespace controls. Failed reads
retain their error and retry action; they never become empty-cluster claims.

The application exposes the `extensions.*` capabilities through the shared
registry; install, configuration and GitOps actions are consent-gated.
The declarative broker inherits core capability annotations and binds fixed
resource selectors. Callers cannot override those selectors or obtain ambient
network, filesystem, process, kubeconfig or credential access.

Installed apps' operations are MCP tools, `plugin/<id>/<operation>`
([#574](https://github.com/srelens/srelens/issues/574)): a snapshot per inventory that
routes each call through the revision-checked read and action facades, rebuilt and
announced with `tools/list_changed` as apps change, the old snapshot revoked. The web
host keeps one inventory per user ([#515](https://github.com/srelens/srelens/issues/515)),
held to the operator's extension policy
([#578](https://github.com/srelens/srelens/issues/578)), but serves no app tools and runs
no executable app: its capability route refuses every `plugin/…` id.

## Native platform roadmap

1. Keep the declarative manifest and host-rendered UI as the default authoring
   model. Prove additions through the Flux and Argo CD reference extensions.
2. Add resource workflows through explicit broker operations with inherited
   mutation annotations and confirmation; do not bypass host consent.
3. Run supervised, sandboxed JSON-RPC sidecars, with a native SDK. This shipped as a
   preview ([#574](https://github.com/srelens/srelens/issues/574),
   [#576](https://github.com/srelens/srelens/issues/576)): the Rust and Go SDKs are under
   `sdk/`. It requires quotas, cancellation and teardown, and refuses executable
   extensions wherever no sandbox backend exists for isolation, which is the filesystem,
   network and process restrictions. Windows, Linux and macOS each have one. Memory and
   CPU quotas are kernel-enforced on Windows and Linux, and host-enforced by the
   supervisor on macOS, a weaker guarantee accepted for macOS only (see
   [the macOS decision](#decision-macos-limits-are-host-enforced)). Sidecars run out of
   the box on Windows. On Linux they run out of the box on a systemd desktop with Landlock:
   the bundles ship `srelens-sandbox-launch`, and srelens asks the systemd user manager for
   a delegated scope ([what is needed](../extensions/manifest.md#where-executable-apps-run)). On macOS they run with Seatbelt and host-enforced memory and CPU limits,
   checked on macOS 27.0.1 arm64 ([measurements](../extensions/testing.md#macos-conformance)). No renderer bridge
   is planned: contributions use host components. What each OS's sandbox can enforce
   is recorded under
   [Sandbox backends for executable extensions](#sandbox-backends-for-executable-extensions).
4. Extend signed distribution from official releases to third-party publishers,
   with key rotation, update verification, permission-diff consent and
   revocation. Unsigned local manifests stay outside delegated namespaces. Publisher
   delegation shipped with the signed catalog ([#559]); rotation ([#560]), revocation
   ([#561]) and update verification ([#563]) build on it.

There is no Lens API shim, Node compatibility host or third-party package runtime.
Extensions must target the srelens contract. Retired archive inventory entries are
excluded on read and removed on the next successful inventory save, preserving
native installations and settings.

## Decision: a TUF-style signed catalog, not Sigstore keyless

Status: **Accepted, 2026-09-27**, by the maintainer, for [#559]. It settles the spike the
issue opened with. The formats and the runbooks are in
[Trust](../extensions/trust.md); what it changes in the threat model is in
[the threat model](../extensions/threat-model.md#compromised-publisher-or-key).

The host pins a root with a signature threshold. The root's catalog role signs a catalog
that carries a version and an expiry, and delegates app ID namespaces to publishers,
whose keys sign their releases. This is [The Update Framework](https://theupdateframework.io/)'s
model, reduced to what one catalog file and per-publisher GitHub releases need.

### Why not Sigstore keyless

Keyless signing ties a signature to an identity, such as a CI workflow, through a
short-lived certificate and a transparency log, and needs no long-lived publisher key.
For this threat model it does not remove the hard part and adds another:

- **The policy is still ours to sign.** A keyless signature says which identity signed.
  Which identity may sign which app ID namespace still has to come from somewhere
  srelens vouches for: the same delegation a signed catalog carries. Keyless would add a
  second trust root, operated by a third party, beside the one srelens must pin anyway.
- **Stored apps are verified again on every load, offline.** Every inventory load
  re-verifies each app's stored proof ([Data and lifecycle](#data-and-lifecycle)). With a
  key, the proof is a signature and the delegation that vouched for it. With keyless, it
  would be a certificate chain and transparency log evidence, checked against a trust
  root that rotates on its own schedule.
- **Air-gapped and enterprise catalogs ([#564]).** A mirrored, signed file verifies with
  nothing else reachable. Keyless verification depends on the transparency log's and the
  certificate authority's keys, public or privately run.
- **Rotation and revocation map directly.** TUF's root rotation is the basis for key
  rotation ([#560]), and a catalog-carried revocation list for revocation ([#561]).
- **A publisher does not need an identity provider.** A person signing a release on
  their own machine holds a key.

What keyless offers and this does not: no long-lived publisher key to steal, and a public
log of every signature. A stolen publisher key is contained to that publisher's
namespaces and is revoked through the catalog ([#561]).

### How the design maps onto TUF

| TUF | srelens |
|---|---|
| The client ships a root and trusts it | The build pins `trust/root.json`: the `root` and `catalog` roles' keys and thresholds, self-signed at the root role's threshold |
| Top-level targets role | The `catalog` role, which signs the catalog |
| Snapshot and timestamp roles | Folded into the catalog's `version` and `expires`: a version never goes back and one version is one set of bytes (rollback protection), and an expired catalog is refused and never installed from (freeze protection) |
| Delegated targets roles, with `paths` | Publisher delegations with `namespaces`, each its own document signed by the catalog role. Namespaces may not overlap, so every delegation is terminating and at most one publisher can sign an ID |
| A delegated role's targets metadata | The publisher's signature over a release's exact manifest bytes, naming the key that made it |
| Root rotation (version N+1 signed by the thresholds of N and N+1) | The basis for [#560]; the root is versioned, and the host does not walk a chain yet |
| Consistent snapshots | Not needed: the catalog is one file, fetched in one request |

Where it departs from TUF, and why:

- **Signatures cover exact bytes, not canonical JSON.** Every signed document is a
  [DSSE](https://github.com/secure-systems-lab/dsse) envelope over its payload's type and
  bytes. There is no canonicalizer to get wrong, what is parsed is exactly what was
  verified, and a signature over one document type cannot pass as another.
- **Key IDs are the SHA-256 of the raw public key**, not of a canonical JSON key object,
  and the host always computes them.
- **The pinned root carries no expiry.** It is as current as the build; the catalog's
  expiry is what bounds freshness.
- **One catalog document instead of timestamp, snapshot and targets files**, so there is
  nothing to mix and match inside a catalog. A short-lived timestamp role can be split out
  later as a role the root adds; released hosts ignore roles they do not know.
- **Publishers sign the release, not targets metadata.** This keeps the release format
  the Flux and Argo CD repositories already publish, so the signed releases already
  installed keep verifying. The catalog pins each release's SHA-256 as well.
- **An install keeps the delegation that vouched for it**, so an installed app is
  verified on every load with no catalog at hand. The build also ships the srelens
  delegation for apps installed before this change, whose proofs name none, and a later
  shipped delegation for a publisher replaces the one an install kept.
- **A build with no usable root installs nothing**, rather than guessing which IDs are
  reserved.

### Implementation: a maintained TUF library, or a subset built on ring

Checked on 2026-09-26, from crates.io and each project's repository, and by building each
with default features off and counting its dependency tree:

| | [`tough`](https://github.com/awslabs/tough) | [`tuf`](https://github.com/theupdateframework/rust-tuf) (rust-tuf) |
|---|---|---|
| Latest release | 0.24.0, 2026-07-10 | 0.3.0-beta14, 2025-10-20; the latest stable release, 0.2.0, is from 2017 |
| Activity | Commits in September 2026 | Commits in August 2026 |
| License | MIT OR Apache-2.0 | MIT/Apache-2.0 |
| Dependency tree | 121 crates; 8 not already in srelens's lockfile, among them `aws-lc-rs` and `aws-lc-sys`, which are not optional | 84 crates, all already in the lockfile |
| API | Async | Async, pre-release |

Both implement the full TUF client: a repository of separate root, timestamp, snapshot and
targets files, target files fetched by path from that repository, and delegated roles that
sign targets metadata. srelens's catalog is one file, its releases are signed manifests in
each publisher's own GitHub releases, and it verifies stored proofs offline on every
inventory load. Fitting either library would change the release format, so the published
Flux and Argo CD releases would stop verifying. It would also add a second download path
beside the one that enforces the catalog's host allowlist, redirect checks and size limits
(`http_policy`). `tough` would also link a second native cryptography library beside `ring`,
the combination behind the rustls provider panic recorded in `AGENTS.md`. `tuf` has had no
stable release since 2017.

So this is a subset built on what the host already uses: `ring` for Ed25519 (as the
signature checks before it did), `sha2` for SHA-256, and `base64` and `chrono`, both already
in the lockfile. No cryptographic primitive is written here. The subset is parsing, key ID
computation, threshold counting and the rules above (`crates/registry/src/extensions/trust.rs`,
`signing.rs`, `catalog.rs`), and a dependency-free signer for the key holders
(`scripts/extensions/trust.mjs`), whose output the tests verify.

### How far it goes toward #560, #561, #563 and #564

- **[#560] Key rotation.** The root is versioned and self-signed at its threshold, which is
  what a TUF rotation chain needs. A publisher rotates keys within its delegation, whose
  `version` a catalog cannot take back below what the build shipped. Installed apps keep
  the delegation that vouched for them, so retiring a key in the catalog alone does not
  quarantine what it signed; a build that ships the later delegation does. An overlap
  window and a key history are #560's.
- **[#561] Revocation.** The catalog tolerates unknown fields, so a revocation list can be
  added without breaking released hosts, and load-time verification takes the trust root
  as a parameter, which is where the last verified revocations would join it.
- **[#563] Downgrade protection.** A replayed older catalog is refused, so a network
  attacker cannot re-offer old releases as current. Installing an older signed release
  another way (a pasted manifest, a rollback) needs its own confirmation, against a
  per-app floor: the highest version whose signature the host has verified.
- **[#564] Other catalog sources.** `TrustRoot::from_signed_root` accepts any self-signed
  root, and `SharedCatalog::with_trust` and `Apps::with_trust` verify against it.
  Load-time verification uses one root per inventory today; a host that trusts an
  imported root beside the pinned one will need both there.

### Rollout

The host refuses the unsigned catalog, so the order matters: the key ceremony, then the
signed catalog in srelens/extensions, then the host release ([Rollout order](../extensions/trust.md#rollout-order)).
Hosts released before this read the unsigned `catalog.json`, which stays in place, frozen.

## Sandbox backends for executable extensions

Status:

- **Accepted, 2026-09-24:**
  [the macOS decision](#decision-macos-limits-are-host-enforced). The executable SDK
  milestone includes macOS, with host-enforced limits there.
- **Proposed:** everything else here, from the feasibility spike
  [#571](https://github.com/srelens/srelens/issues/571) (recorded 2026-09-24). That
  covers the backend per OS and the open questions.

The supervisor ([#572](https://github.com/srelens/srelens/issues/572), under
[#521](https://github.com/srelens/srelens/issues/521)) implements the recommended backend
for each OS; see [The supervisor](#the-supervisor-572). An app of kind `executable`
([#574](https://github.com/srelens/srelens/issues/574), API 0.6) runs it, starting its
sidecar on the first operation call. The rest of this section is the spike's record.

The spike asked one question: can each desktop OS's own sandbox facility enforce the
restrictions an executable extension must run under, on ordinary operations? It is a
feasibility check, not a security review. It does not attempt escapes, and a backend
that passes here has not yet been hardened against a sidecar that tries to break out.
That review belongs to #572 (see [Follow-up work](#follow-up-work)).

### What was checked

A probe sidecar (`spikes/sidecar-sandbox/src/bin/probe.rs`) speaks newline-delimited
JSON-RPC 2.0 on stdin/stdout and performs one ordinary operation per request. The host
harness (`spikes/sidecar-sandbox/src/lib.rs`) starts it under one backend, and
`spikes/sidecar-sandbox/tests/checks.rs` asserts the outcome. The configured limits are
128 MiB of memory and 0.25 of a CPU.

| # | Check | Required outcome |
|---|---|---|
| 1 | Read a stand-in `~/.kube/config`, and a file outside the granted scratch directory | Denied |
| 2 | Write inside the scratch directory; write outside it | Allowed; denied |
| 3 | TCP connect to a listener on the host's loopback, TCP connect to `1.1.1.1:443`, resolve `example.com` | Denied |
| 4 | Start a child process (the probe re-executing itself) | Denied |
| 5 | Allocate and touch 512 MiB | Refused, or the sidecar is stopped with evidence of the cgroup limit (`SIGKILL`, with its cgroup's counters showing that it reached `memory.max` and that a process in it was OOM-killed); the host keeps running and can start another |
| 6 | Burn two threads for 3 s | Throttled to at most 1.5× the limit, or stopped by the limit (`SIGXCPU`) |
| 7 | 50 JSON-RPC round trips over stdin/stdout | Works |

A "must be denied" check passes only when three things hold:

1. **The sidecar is alive.** Every check first pings it, and a denial counts only when
   the probe itself answers that the operation failed. A backend that stops the sidecar
   from starting, or crashes it, cannot pass.
2. **A host-side positive control succeeded.** Before asking the sidecar, the host does
   the same operation itself: it reads the same file, writes to the same directory,
   connects to the same address, resolves the same name, or starts the same program. If
   the host cannot do it either, a failure inside the sandbox says nothing about the
   sandbox. The check then fails as INCONCLUSIVE and never passes.
3. **The error is a sandbox's refusal for that operation** (`Denial::accepts` in
   `spikes/sidecar-sandbox/src/lib.rs`), not just any error:
   - a file refusal is `PermissionDenied`, `NotFound` or `ReadOnlyFilesystem`;
   - a connection refusal is `PermissionDenied`, `TimedOut`, `ConnectionRefused` or an
     unreachable network or host;
   - a DNS refusal is a resolver failure. It has no distinctive code on either OS, so the
     control carries the weight;
   - a process refusal is `EPERM` on Unix and error 1816 (the Job Object's process
     quota) on Windows. An `EACCES` from a filesystem layer does not count;
   - a memory refusal is the allocation failing.

   `ConnectionRefused`, `TimedOut` and "unreachable" count only because the host's own
   connection to the same address succeeded moments before.

The memory and CPU checks (5 and 6) hold to the same two ideas:

- **A positive control succeeded.** A probe with no sandbox first runs the same
  workload, and it must allocate and touch the 512 MiB, or use more than the 0.375-CPU
  ceiling. Otherwise the environment itself is short of memory or CPU, and the check
  fails as INCONCLUSIVE.
- **A stop is the limit's, not a crash** (`Stop::accepts` in
  `spikes/sidecar-sandbox/src/lib.rs`). A stopped sidecar counts only with the signal
  the limit sends, backed by evidence of its cause:
  - **Memory:** `SIGKILL`, with the sidecar's cgroup recording both `oom` (its usage
    reached `memory.max`) and `oom_kill` above 0 in `memory.events`. `oom_kill` alone is
    not enough: it also counts a kill by the system's OOM killer. Together they are
    strong evidence, not proof. They are running totals for the cgroup and do not
    record which OOM killer sent this `SIGKILL`. The probe is the cgroup's only process
    and is killed once, so a system OOM kill would have to coincide with the cgroup
    reaching its own limit. A `SIGKILL` with no cgroup to count it, or from anything
    else, does not count.
  - **CPU:** `SIGXCPU` only. The launcher sets `RLIMIT_CPU` with the soft limit equal to
    the hard one. With a 1-second budget, macOS 27.0 arm64 sent `SIGXCPU` and Linux
    7.0.12 arm64 (Docker) sent `SIGKILL`. A `SIGKILL` cannot be told apart from an OOM
    or outside kill, and no Linux backend here uses `RLIMIT_CPU`.
  - A panic (exit status 101) or an abort never counts. No Windows backend stops the
    sidecar for a limit, so no stop counts there.

These rules caught four false passes:

- **LPAC's network checks.** The probe had crashed (below).
- **A child process under Landlock.** It looked refused because opening `/dev/null` for
  the child's stdio had been denied.
- **All three network checks with no network**, found in review. Without the positive
  controls, all three passed with no sandbox at all when the network was unavailable.
  The run that showed it used `SPIKE_BACKEND=none` under `unshare --net`, and the
  unreachable network looked like a denial. With the controls, the same run fails all
  three as INCONCLUSIVE.
- **Memory and CPU in a small container**, found in review. With no sandbox, in a
  container limited to 256 MiB and 0.3 CPUs, check 5 passed on the container's own OOM
  kill and check 6 at 0.29 CPUs. With the controls, both fail as INCONCLUSIVE.

The recorded runs used for the matrix were re-run under the controls and the error-kind
rule. No cell changed. Every enforced network cell had a working host network behind it,
and no enforced cell was actually inconclusive.

The memory and CPU rules came in a later review round. The macOS run was repeated under
them and no cell changed, and the Linux arm64 run (under [Support matrix](#support-matrix))
was made under them. The Windows and x86-64 Linux runs have not been repeated under
them.

With no sandbox, every "must be denied" check fails because the operation succeeds, on
both Windows and Linux. The recorded runs are in the pull request for #571.

### Support matrix

**Enforced** means the check passed. **Partial** means the restriction held, but not in
the way the check requires. **Not provided** means the facility does not cover it, and
the check failed. **Unverified** means it was not run.

Windows was run on Windows 11 Pro 10.0.26200 (x64, 24 logical processors), from an
unelevated process at medium integrity. Linux was run
in Docker Desktop 29.7.2 on the WSL2 kernel `6.6.87.2-microsoft-standard-WSL2`, which
reports Landlock ABI 3, with cgroup v2, Debian bookworm and bubblewrap 0.8.0. The
maintainer reproduced both Linux runs on the same kernel with the same results:

- **Privileged:** `landlock+seccomp+cgroup` 11/11. bubblewrap 8/11: files and network
  were denied through namespaces (`NotFound`, `ConnectionRefused`,
  `NetworkUnreachable`), with no process, memory or CPU limit. The cgroup backend
  OOM-killed the sidecar (`SIGKILL`, `oom_kill 1`) and held it to 0.26 CPUs.
- **Unprivileged:** Landlock 5/11 and seccomp 6/11, identical to the privileged runs.

Linux arm64 was run once, during review, in Docker Desktop 4.92.0 (engine 29.8.0) on an
Apple-silicon Mac: kernel `7.0.12-linuxkit`, which reports Landlock ABI 8, so the
launcher's ruleset was fully enforced, with Debian bookworm, cgroup v2 and bubblewrap
0.8.0 as above. It ran under the memory and CPU rules of
[What was checked](#what-was-checked). Every backend gave the x86-64 result except
Landlock alone:

- `landlock+seccomp+cgroup` 11/11, the cgroup backend OOM-killed the sidecar (`SIGKILL`,
  `oom_kill 1`) and held it to 0.25 CPUs, and bubblewrap 8/11 and seccomp 6/11 as on
  x86-64. The seccomp filter, which leaves out `fork` and `vfork` on arm64, still
  refused the child process with `EPERM`.
- Landlock alone passed 7/11: with ABI 4 or later its TCP rules deny both connects
  (`EACCES`), which ABI 3 could not (the Landlock with TCP rules row). DNS still
  resolved.
- The unprivileged run gave the same Landlock and seccomp results.

macOS was run by the maintainer on macOS 27.0 (26A428), arm64, kernel 27.0.0, with
rustc 1.98.1. The first run, at `c7ff2875`, never got the probe started: all 11 tests
failed at the liveness ping with `SIGABRT`, and the only denial logged was
`deny(1) file-read-data /`. The profile was revised to allow what startup needed:

- `file-read-data` on `/` itself (a listing of the top-level names);
- `file-map-executable` for the probe and the system libraries;
- the system logging preferences.

The second run, at `02190671`, used `SEATBELT_TRACE=1` and exited 0:

- **Baseline:** 2 passed, 9 failed, as expected.
- **`seatbelt`, all checks:** 9 passed, 2 failed.
  - Checks 1 to 4 and 7 were enforced. The denials were `EPERM` for file reads and
    writes outside the scratch directory, for both TCP connects and for the child
    process, and a resolver failure for DNS.
  - Memory and CPU were not provided. `setrlimit` refused `RLIMIT_DATA` and `RLIMIT_AS`
    with `EINVAL`, so 512 MiB was allocated against the 128 MiB limit. The probe used
    1.99 CPUs against 0.25: `RLIMIT_CPU` was set, but it is a budget, not a rate.
- **`seatbelt`, claimed checks only:** 9/9.
- **The trace** showed the profile also denying operations that neither startup nor
  stdio needed, and that stay denied: `file-read-data /dev/dtracehelper`,
  `network-outbound /private/var/run/syslog`, `system-info net.link.addr`, `/etc/hosts`,
  the networkd preferences, and the `notification_center` and `logd` lookups. It showed
  the denials the checks rely on as well. DNS failed at
  `network-outbound /private/var/run/mDNSResponder`, the resolver's Unix socket, and not
  at a `mach-lookup` as the profile's first comments assumed.

| Backend | 1 Read | 2 Write | 3 Network and DNS | 4 Child process | 5 Memory | 6 CPU | 7 Stdio JSON-RPC |
|---|---|---|---|---|---|---|---|
| **Windows** AppContainer, no capabilities | Enforced (error 5) | Enforced | Enforced: loopback dropped (5 s timeout; the host's own connect succeeded), internet `WSAEACCES`, DNS `WSAHOST_NOT_FOUND` | Not provided | Not provided | Not provided | Works |
| **Windows** Job Object | Not provided | Not provided | Not provided | Enforced (error 1816, active-process limit 1) | Enforced: allocation refused, sidecar keeps running | Enforced: 0.28 CPUs under a hard cap | Works |
| **Windows** AppContainer + Job Object | Enforced | Enforced | Enforced | Enforced | Enforced | Enforced: 0.25 CPUs | Works |
| **Windows** LPAC + Job Object | Enforced | Enforced | Partial: no connection is made, but `WSAStartup` fails (10107) and Rust's standard library panics, so the sidecar dies on its first socket call | Enforced | Enforced | Enforced | Works |
| **Linux** Landlock (ABI 3) | Enforced (`EACCES`) | Enforced | Not provided: TCP rules need ABI 4 and this kernel has 3; UDP, and so DNS, needs ABI 10 | Not provided | Not provided | Not provided | Works |
| **Linux** seccomp filter | Not provided | Not provided | Enforced (`EPERM`; DNS fails) | Enforced (`EPERM`) | Not provided | Not provided | Works |
| **Linux** cgroup v2 | Not provided | Not provided | Not provided | Not provided | Enforced: OOM-killed (`SIGKILL`, `oom_kill 1`), host relaunches | Enforced: 0.25 CPUs | Works |
| **Linux** Landlock + seccomp + cgroup v2 | Enforced | Enforced | Enforced | Enforced | Enforced | Enforced: 0.26 CPUs | Works |
| **Linux** bubblewrap, all namespaces unshared | Enforced (paths not mounted, `ENOENT`) | Enforced | Enforced (network namespace) | Not provided | Not provided | Not provided | Works |
| **Linux** Landlock with TCP rules (ABI ≥ 4, kernel ≥ 6.7). Run on arm64 only (ABI 8) | Enforced (`EACCES`) | Enforced | TCP enforced (`EACCES`, loopback and internet). DNS not provided: UDP needs ABI 10 | Not provided | Not provided | Not provided | Works |
| **macOS** `seatbelt`: `sandbox-exec` (deprecated) with `src/seatbelt.sb`, plus rlimits. Verified on macOS 27.0 arm64 only | Enforced (`EPERM`) | Enforced (`EPERM` outside, allowed inside) | Enforced: TCP `EPERM`, DNS resolver failure (the mDNSResponder socket is denied) | Enforced (`EPERM`) | **Not provided by the kernel (observed):** `setrlimit` refuses `RLIMIT_DATA` and `RLIMIT_AS` with `EINVAL`, and 512 MiB was allocated against a 128 MiB limit. Host-enforced by the watchdog (next row) | **Not provided by the kernel (observed):** 1.99 CPUs against 0.25. `RLIMIT_CPU` is accepted, but it is a lifetime budget, not a rate. Host-enforced by the watchdog (next row) | Works |
| **macOS** supervisor watchdog ([#713](https://github.com/srelens/srelens/issues/713), enabled; checked with Seatbelt on macOS 27.0.1 arm64) | — | — | — | — | Host-enforced, weaker than the kernel: a `SIGKILL` once a reading, every 50 ms, shows the physical footprint over the limit. Bounds sustained use; a burst between readings can exceed it, by roughly the allocation rate × (50 ms + scheduling delay). Measured on GitHub's macOS 26.6.2 arm64 runner without Seatbelt (`tests/macos_watchdog.rs`): a 512 MiB hold against a 128 MiB limit was stopped at a measured 131 MiB. That was a debug-built probe touching about 55 MiB/s, so the overshoot was a few MiB; a fast allocator can pass the limit by hundreds of MiB before it is seen. A release-built probe on macOS 27.0.1 arm64 with Seatbelt was stopped at a measured 514 MiB against 128 MiB ([measurements](../extensions/testing.md#macos-conformance)); this is a sampled reading, not a peak or maximum overshoot | Host-enforced, weaker than the kernel: paused with `SIGSTOP` until its average is back at the limit, then resumed with `SIGCONT`, as a cgroup's `cpu.max` would. With Seatbelt on macOS 27.0.1 arm64, two busy threads were held to 0.25 CPUs against a 0.25 limit | — |
| **macOS** `seatbelt` on Intel, or on macOS before 27 | Unverified | Unverified | Unverified | Unverified | Unverified | Unverified | Unverified |
| **macOS** App Sandbox helper | Not built (follow-up) | Not built | Not built | Not built | Not provided (research) | Not provided (research) | Not built |

The Landlock-only and seccomp-only rows gave the same results in an unprivileged
container (Docker's default security settings, no `--security-opt`) as in a
privileged one. `--privileged` was needed only for a writable `/sys/fs/cgroup` and for
the user namespaces bubblewrap creates.

### How each backend was built

**Windows.** `CreateAppContainerProfile` registers the container for the current user
and returns its SID. A SID from `DeriveAppContainerSidFromAppContainerName` alone was
refused by `CreateProcessW` with `ERROR_FILE_NOT_FOUND`, so a supervisor must register a
profile and delete it (`DeleteAppContainerProfile`) on uninstall. Concurrent
`CreateAppContainerProfile` calls for a profile that does not exist yet failed with
`0x8007000A`. That happened in three runs out of three when the parallel tests started
on a fresh profile, so the harness serializes creation, and a supervisor must too. The container is given
no capabilities, so it has no `internetClient`. Its SID is granted read and execute on
the sidecar binary and full control of the scratch directory. It has no other grants.
`CreateProcessW` takes `STARTUPINFOEXW` with three attributes:
`PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`, `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (only
the two stdio pipe ends are inherited) and `PROC_THREAD_ATTRIBUTE_JOB_LIST`. With the
job list, the process is inside the job from its first instruction, with no window in
which it runs unlimited. The job sets `JOB_OBJECT_LIMIT_ACTIVE_PROCESS` = 1,
`JOB_OBJECT_LIMIT_PROCESS_MEMORY`, `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and a hard
`JOBOBJECT_CPU_RATE_CONTROL_INFORMATION` cap. The cap is a share of the whole machine,
so a limit in CPUs is divided by the processor count. Inherited anonymous pipes worked
across the AppContainer boundary. The code is in `spikes/sidecar-sandbox/src/windows.rs`.

**Linux.** A small launcher, part of the host (`spikes/sidecar-sandbox/src/bin/sandbox-launch.rs`),
confines itself and then `exec`s the sidecar, which inherits every layer. It joins a
cgroup the host created with `memory.max`, `memory.swap.max = 0` and `cpu.max`. It
applies a Landlock ruleset that targets **ABI 5**: the filesystem rights of ABIs 1 to 5,
and TCP bind and connect (ABI 4). The ruleset is best-effort, so an older kernel
enforces the subset it knows. It does not handle what later ABIs added: ABI 6 scoping of
abstract Unix sockets and signals, ABI 9 `RESOLVE_UNIX` (connecting to a pathname Unix
socket), and ABI 10 UDP. The `landlock` crate it uses, 0.4.7, knows ABIs up to 9 and
has no UDP rights. The ruleset grants the scratch directory, read and execute on the
sidecar binary, read and execute under `/usr` for the dynamic loader and libc, and read
of the few `/etc` files libc's resolver opens. It then installs a seccomp filter that
fails `socket` for any family but `AF_UNIX`, `io_uring_setup`, `fork`, `vfork` and
`clone` without `CLONE_THREAD` with `EPERM`, and `clone3` with `ENOSYS` so that libc
falls back to an inspectable `clone`. Threads keep working and new processes do not.
The ruleset and the filter are `apply_landlock` and `apply_seccomp` in
`spikes/sidecar-sandbox/src/bin/sandbox-launch.rs`. The host side, which creates the
cgroup and starts the launcher or bubblewrap, is `spikes/sidecar-sandbox/src/linux.rs`.

**macOS (verified on macOS 27.0 arm64).** The `seatbelt` backend starts the same launcher. The
launcher sets `RLIMIT_DATA` and `RLIMIT_AS` to the memory limit and `RLIMIT_CPU` to a
60-second budget, and prints whether macOS accepted each one. It then `exec`s
`/usr/bin/sandbox-exec -f seatbelt.sb -D PROBE=… -D SCRATCH=…` on the probe. The profile
is its own file, `spikes/sidecar-sandbox/src/seatbelt.sb`:

- `(deny default)`, allowing `process-exec` of the probe only, with no `process-fork`;
- reads of the probe, the system libraries and the dyld shared cache;
- `file-map-executable` for the same;
- `file-read-data` on `/` itself, which the first run showed startup needs;
- the system logging preferences;
- metadata reads everywhere, so that paths resolve;
- `sysctl-read`, and signals to itself;
- reads and writes under the scratch directory.

Everything else is denied: network (including the mDNSResponder socket, which is how
DNS was denied) and every `mach-lookup`. The paths are canonicalized first, because
Seatbelt matches resolved paths and `/var` and `/tmp` are symlinks on macOS. The profile
still depends on `sandbox-exec`, which Apple documents as deprecated.

The CPU budget is deliberately larger than check 6 can spend. `RLIMIT_CPU` kills a
process once a total is used up, which is not a rate limit. A small budget would pass
check 6 by stopping the sidecar, and that would report a guarantee macOS does not give.

`run-macos.sh` runs the baseline and `seatbelt`. Its exit status separates two
failures:

- **2:** the probe could not start under the profile, so nothing is known yet about
  Seatbelt. The script then prints the sandbox denials from that run, and the
  harness's own liveness failure carries the recent denials too.
- **1:** the probe ran and a claimed check (1 to 4, 7) failed.

`SEATBELT_TRACE=1`, which also runs automatically after an exit-2 run, runs the probe
once under the profile with `(deny default)` replaced by allow-and-report. The log then
lists, in one run, every operation the profile does not yet allow.
`test-run-macos.sh` tests the exit-status logic on any POSIX shell. Both Mac runs are
described above.

The research:

- Seatbelt profiles in SBPL can deny file reads and writes by path, `network-outbound`,
  `process-fork` and `process-exec`, so checks 1 to 4 look expressible. But
  `sandbox-exec` is documented as deprecated, and its man page points to the App
  Sandbox instead ([sandbox-exec(1)](https://manp.gs/mac/1/sandbox-exec)).
  `sandbox_init_with_parameters` is private and undocumented, though Chromium applies
  its deny-by-default helper profiles with it
  ([Chromium Mac sandbox design](https://chromium.googlesource.com/chromium/src/+/HEAD/sandbox/mac/seatbelt_sandbox_design.md)).
- The App Sandbox does not fit a third-party sidecar started by srelens. A helper tool
  run by a sandboxed app inherits that app's sandbox through
  `com.apple.security.inherit`
  ([Apple: Embedding a command-line tool in a sandboxed app](https://developer.apple.com/documentation/xcode/embedding-a-helper-tool-in-a-sandboxed-app)),
  and "a process is not allowed to change its sandbox"
  ([Apple Developer Forums: Resolving App Sandbox Inheritance Problems](https://developer.apple.com/forums/thread/706390)).
  srelens itself is not sandboxed, because it reads kubeconfigs and talks to clusters.
  Its child therefore has no sandbox to inherit. A sidecar with its own App Sandbox
  would have to be signed with its own entitlements and started some other way than as
  srelens's child. Whether that can work for arbitrary third-party binaries is open.
- Memory has no enforced per-process limit. `RLIMIT_AS` and `RLIMIT_DATA` are reported
  to be accepted and then not applied
  ([report](https://github.com/MaximumTrainer/llm-cad/issues/38)). On macOS 27.0 arm64
  it was worse, **as observed**: `setrlimit` refused both, at 128 MiB, with `EINVAL`.
  There is no cgroup equivalent. The fallback is for the supervisor to watch the
  sidecar's footprint and kill it, which is detection after the fact, not a limit.
- CPU has no hard cap. `RLIMIT_CPU` stops a process after a total amount of CPU time.
  `taskpolicy` QoS clamps deprioritise a process but do not bound it
  ([taskpolicy](https://ss64.com/mac/taskpolicy.html)). Duty-cycling with
  `SIGSTOP`/`SIGCONT` is the only throttle.

### Recommended implementation per OS

- **Windows: AppContainer + Job Object**, both applied at `CreateProcessW` through the
  attribute list, as in the spike. Use a plain AppContainer, not LPAC: LPAC denied
  nothing more on the seven checks, and it turns a denied socket into a crash in any
  sidecar built with Rust's standard library. Register one profile per installed
  extension and delete it on uninstall. Grant only that extension's own data directory.
- **Linux: Landlock + seccomp + cgroup v2**, applied by a trusted launcher before
  `exec`. Each layer covers what the others do not, and all three were needed to pass.
  Treat seccomp as mandatory even on Landlock ABI 4 or later: Landlock's TCP rules do
  not cover UDP, and so do not cover DNS, before ABI 10. Refuse executables when the
  kernel has no Landlock, when a seccomp filter cannot be installed, or when there is no
  delegated cgroup. The ADR's rule applies to each layer, not just to the first.
  bubblewrap is not recommended as the primary backend. It gave filesystem and network
  isolation, but not process, memory or CPU limits, so seccomp and cgroups are still
  needed beside it. It also depends on unprivileged user namespaces, which some
  distributions restrict (not tested here).
- **macOS: Seatbelt for isolation, plus a host-side watchdog for limits.** The
  `seatbelt` backend enforced checks 1 to 4 and 7 on macOS 27.0 arm64. It rests on the
  deprecated `sandbox-exec`, or on the private `sandbox_init_with_parameters`. No kernel
  facility found limits a process's memory or CPU rate: `setrlimit` refuses the memory
  limits, and `RLIMIT_CPU` is only a budget. Memory and CPU are therefore host-enforced,
  as the decision below records.

### Decision: macOS limits are host-enforced

Status: **Accepted**, 2026-09-24, by the maintainer
([#521](https://github.com/srelens/srelens/issues/521#issuecomment-5823655882)).

**The executable SDK milestone includes macOS.** On macOS only, the supervisor enforces
the memory and CPU limits with a host-side watchdog, documented as a weaker guarantee
than the kernel enforcement on Windows and Linux. The watchdog is
[#713](https://github.com/srelens/srelens/issues/713), a sub-issue of #521 that depends
on #572. It is built and enabled (`crates/plugin-host/src/sidecar/sandbox/watchdog.rs`).
The release-built conformance suite passed with Seatbelt on macOS 27.0.1 arm64;
[testing.md](../extensions/testing.md#macos-conformance) records the measured memory
overshoot and CPU usage.

**Why:**

- **Isolation holds on all three OSes.** Filesystem, network, DNS and process
  restrictions were verified on Windows (AppContainer), on Linux (Landlock and seccomp)
  and on macOS 27.0 arm64 (Seatbelt).
- **macOS lacks kernel resource limits.** It has nothing like a Job Object or a cgroup.
  `setrlimit` refuses the memory limits (observed), and `RLIMIT_CPU` is a lifetime
  budget, not a rate.

**The macOS guarantee, stated plainly:**

- **How it works.** Every 50 ms the watchdog reads the sidecar's physical footprint and
  CPU time with `proc_pid_rusage`. Past the memory limit it kills the sidecar, reported
  as a stop at its memory limit, as on Linux. Past the CPU rate it pauses it with
  `SIGSTOP` until its average is back at the limit, then resumes it with `SIGCONT`.
- **What it bounds.** *Sustained* use, not every instant.
- **What it does not bound.** A burst between two samples can exceed the limit,
  including an allocation large enough to take memory from the rest of the system
  before it is seen. The overshoot is roughly the allocation rate × (50 ms + scheduling
  delay). The 131 MiB measured against a 128 MiB limit came from a debug-built probe
  touching about 55 MiB/s, so it overshot by a few MiB; a fast allocator can pass the
  limit by hundreds of MiB before it is seen.
- **When it cannot watch.** A reading or a pause that fails stops the sidecar: the
  watchdog fails closed.
- **Only while srelens runs.** The watchdog is part of srelens, so on macOS the limits
  hold only while srelens runs. A sidecar paused when srelens dies stays stopped, and
  one running then is no longer limited. Linux's cgroup outlives srelens.
- **How it differs.** On Windows and Linux the kernel refuses or kills at the limit
  itself.
- **Exit criterion.** #521's "Runs under CPU and memory limits" is met on macOS in this
  weaker sense, and the product documentation says so. The release-built conformance
  suite passed with Seatbelt on macOS 27.0.1 arm64.

Considered and not chosen:

1. **Start on Windows and Linux and refuse executables on macOS.** The spike recommended
   this; it would have kept every platform at kernel enforcement, at the cost of no
   executables on macOS.
2. **Isolation only on macOS, with no limits.** Rejected: a sidecar could exhaust the
   machine's memory or CPU, which the SDK promises to prevent.

### The supervisor (#572)

`crates/plugin-host/src/sidecar/` runs a sidecar under the recommended backend for its
OS. The protocol, the limits and the restart backoff are in
[the sidecar protocol](../extensions/sidecar-protocol.md). The backends are in
`sandbox/`:

- **Linux:** the host creates the sidecar's cgroup under a root delegated to srelens
  (`sandbox/linux.rs`): the scope it asks the systemd user manager for
  (`sandbox/systemd.rs`), or a directory named in `SRELENS_SANDBOX_CGROUP_ROOT`. It starts `srelens-sandbox-launch` (`src/bin/`, over
  `sandbox/launch.rs`), which joins the cgroup, applies Landlock and the seccomp filter to
  itself, and runs the sidecar. All three layers are required.
- **Windows:** the spike's AppContainer and Job Object (`sandbox/windows.rs`).
- **macOS:** the spike's Seatbelt profile (`sandbox/seatbelt.sb`), started through the
  same launcher. `launch` puts the sidecar under the #713 watchdog
  (`sandbox/watchdog.rs`), with `Enforcement::Host`. The release-built conformance
  suite passed with Seatbelt on macOS 27.0.1 arm64.
- **Any other OS:** refused.

Where it departs from the spike:

| The spike | The supervisor | Why |
|---|---|---|
| The seccomp filter allowed `AF_UNIX` sockets | It refuses every `socket` call | The sidecar's stdio is pipes, and an `AF_UNIX` socket reaches the D-Bus session bus (see [What the spike did not establish](#what-the-spike-did-not-establish)) |
| The seccomp filter allowed changing a file's mode, owner and extended attributes by path, which Landlock has no right for | It refuses `chmod`, `chown`, `setxattr`, `removexattr` and their `*at` forms; the same on an open file stays allowed (#573) | A sidecar could `chmod` a kubeconfig outside its grant readable to every user. #571 and #572 did not check it; #573's conformance check found it |
| Landlock ABI 5 | ABI 5, plus the ABI 6 scopes: abstract Unix sockets, and signals to processes outside the sandbox | Best effort, so kernels before 6.12 are unchanged; on newer ones a sidecar cannot signal srelens or the user's other processes |
| A best-effort ruleset that a kernel without Landlock silently did not apply | The host refuses a kernel without Landlock, and the launcher refuses a ruleset the kernel enforces none of | A layer that is not there must refuse the app, not pass as applied |
| The probe inherited the host's environment | The sidecar gets only the variables srelens names. On Windows it also gets `SystemRoot` and `LOCALAPPDATA`, `TEMP` and `TMP`, which Windows reroutes into the AppContainer's folder. A block without those three failed with error 203 on the first CI run | The environment may hold `KUBECONFIG`, cloud credentials or tokens |
| Inherited descriptors were not closed | The launcher closes every descriptor above 2 before the sidecar runs (`close_range` on Linux, `/dev/fd` on macOS). Windows still inherits only the three pipe ends | Anything srelens opened without close-on-exec would otherwise reach the sidecar |
| One AppContainer profile | One per app, named by a digest of its ID, with `delete_profile` for uninstall | The recommendation above; an app ID can be longer than a profile name |
| On Windows, stderr joined stdout | Its own pipe | stdout is protocol only |
| `icacls` found by `PATH` | Under `%SystemRoot%\System32` | A `PATH` entry must not choose it |
| The AppContainer could write its own profile folder, where Windows points `TEMP` | The folder is read-only to it: each launch removes the container's own entries from it and grants read and execute on `AC`. A deny entry did not work, since a deny for an AppContainer's own SID does not outweigh the full control Windows grants it there (#573) | The app's data directory is the only path it may write, and the only one under its size limit |
| One scratch directory the probe was given | A per-app data directory, owner-only, measured against a size limit before each start and every 2 s, each file capped by `RLIMIT_FSIZE` on Linux and macOS. Removing the app removes it after the inventory change, best effort; one that cannot be removed then is tried again on the next change (#573) | Real tools need scratch space; see [Data directory](../extensions/sidecar-protocol.md#data-directory) |
| macOS launcher set `RLIMIT_DATA`, `RLIMIT_AS` and a 60-second `RLIMIT_CPU` | None | The first two were refused. The third would kill a long-lived sidecar after a minute of CPU, which is not a limit |

`crates/plugin-host/tests/sandbox_conformance.rs` is the conformance suite: the seven
checks above, with the same positive controls and error-kind rules, run through the real
supervisor and launcher. It adds two checks: that none of the host's environment reaches
the sidecar, and that a Unix socket outside the grant cannot be reached. The
`sandbox-conformance` CI job runs it on `ubuntu-24.04` (with a cgroup the job delegates)
and `windows-latest`.

On macOS 27.0 (26A428), arm64, the suite's isolation checks were run by hand and all
seven passed: 1 to 4, 7, the environment and the Unix socket. The CPU and memory checks
also passed with Seatbelt on macOS 27.0.1 (26A434), arm64, release-built, along with
all 14 conformance checks ([measurements](../extensions/testing.md#macos-conformance)).

### What the spike did not establish

- **Real desktops.** Linux ran in a privileged Docker container as root. A desktop
  supervisor runs as the user and needs a cgroup subtree that systemd delegates to it
  (for example a `systemd-run --user --scope` unit). Which controllers are delegated,
  and whether `cpu` is among them on the distributions srelens supports, was not
  checked.

  Since checked. A running srelens asks its user manager for a transient scope holding
  itself, with `Delegate=yes` (`sandbox/systemd.rs`), moves into the scope's `host/` leaf
  and enables `memory` and `cpu` for its children. The conformance suite passes that way
  as an ordinary user on WSL Ubuntu 26.04 (systemd 259, kernel 6.6, Landlock ABI 3), and
  CI runs it on ubuntu-24.04. Upstream systemd delegates `memory` and `cpu` to
  `user@.service` from 252. Earlier versions, and CentOS Stream 9 and so the RHEL 9
  family, delegate `pids memory` only; there srelens refuses and names the drop-in that
  adds `cpu`.
- **Landlock TCP rules** (ABI 4, kernel 6.7 and later) were exercised on arm64 only, in
  Docker Desktop's `linuxkit` kernel (ABI 8). Docker Desktop's WSL2 kernel, the x86-64
  run, has ABI 3.
- **Architectures.** Windows was run on x86-64 only, and macOS on arm64 only. Linux was
  run on x86-64 and, once, on arm64 in Docker Desktop on an Apple-silicon Mac; both
  were containers running as root. Windows on Arm was not run.
- **Unix sockets.** The seccomp filter here still allows `AF_UNIX`, and the launcher's
  Landlock ruleset (ABI 5) does not handle ABI 9 `RESOLVE_UNIX`, whatever the kernel
  supports. A sidecar may therefore reach host sockets such as the D-Bus session bus.
  This is outside the seven checks and was not tested. The sidecar's stdio is pipes, so
  a production filter can deny `AF_UNIX` too.
- **Memory-limit behaviour differs by OS.** On Windows the allocation fails and the
  sidecar lives on. On Linux the kernel kills the sidecar. SDKs and the supervisor must
  handle both.
- **The seccomp filter is a deny-list.** A production filter should be an allow-list.

### Follow-up work

- **An escape-hardening security review of the real supervisor**
  ([#744](https://github.com/srelens/srelens/issues/744)). Assigned to #572, and **not
  done there.** The spike tried only ordinary operations. Before release, the
  supervisor needs adversarial review of at least: handle and file-descriptor
  inheritance, symlink and hard-link tricks inside the data directory, Unix and abstract
  sockets, `io_uring` and other syscall surface the deny-list misses, signals and
  `ptrace` against sibling processes, named objects and other IPC reachable from an
  AppContainer, and the launcher's own window before its layers are applied. #572
  narrowed three of these by construction (see [The supervisor](#the-supervisor-572)):
  descriptors above 2 are closed, every `socket` call is refused, and the ABI 6 signal
  scope applies on kernels that have it. None of them has been attacked. The filter is
  still a deny-list, and nothing kills a sidecar on Linux or macOS if srelens itself is
  killed: it gets end-of-file on stdin, which a hostile one can ignore.
- **A sandbox conformance suite.** Built in #572: `crates/plugin-host/tests/sandbox_conformance.rs`,
  run by the `sandbox-conformance` CI job on Linux and Windows.
- **macOS: more Macs.** Run
  `SEATBELT_TRACE=1 sh spikes/sidecar-sandbox/run-macos.sh` (see
  [the spike's README](../../spikes/sidecar-sandbox/README.md)) on an Intel Mac and on
  macOS versions before 27, which have not been run. Try narrowing the global
  metadata-read rule. Decide whether `sandbox_init_with_parameters` (private) is
  acceptable in place of the deprecated `sandbox-exec`.
- **macOS: watch resource-limit regressions** ([#713](https://github.com/srelens/srelens/issues/713)).
  The watchdog is enabled and checked with Seatbelt on macOS 27.0.1 arm64. Re-run the
  release-built conformance suite when changing the watchdog or profile and record its
  memory reading and CPU usage ([measurements](../extensions/testing.md#macos-conformance)).
  A sampled overshoot is not a maximum bound.
- **macOS: an App Sandbox helper variant.** Not built: it needs code signing with
  entitlements. An ad-hoc signature (`codesign -s - --entitlements …`, no developer
  account) may be enough for a local test. It would still have to answer whether an
  App-Sandboxed third-party binary can be given a per-extension scratch directory, and
  whether it can be started other than as srelens's child. Re-signing a third-party
  binary also replaces its publisher's signature.
- **Linux on a desktop.** Run the checks as an ordinary user on current Ubuntu and
  Fedora with a kernel of 6.7 or later. Cover the Landlock TCP rules and unprivileged
  user namespaces (for bubblewrap). The systemd-delegated cgroup is covered: see
  [What the spike did not establish](#what-the-spike-did-not-establish).
- **Windows.** Run on Windows 10 (the job-list attribute needs Windows 10 or later), on
  Arm64, and under enterprise policy.

### Open questions

- ~~On Windows or Linux, should a missing limit layer refuse the extension or allow it
  with a warning? An example is a Linux desktop with no delegated cgroup. The macOS case
  is decided above; this one is not.~~ Answered for Linux: a missing limit layer refuses
  the extension, a session without the `cpu` controller delegated included, and the
  refusal names the fix.
- One AppContainer profile per extension, or one per install? Where is the profile
  deleted if srelens is uninstalled with extensions still installed?
- ~~Can the host-side broker callbacks (#573) stay on stdio, so that no backend has to
  open even loopback networking?~~ Answered by #573: yes. A sidecar's calls back into the
  host are JSON-RPC requests on the same pipes, and every backend keeps the network closed
  ([Calls from the sidecar](../extensions/sidecar-protocol.md#calls-from-the-sidecar)).
- What are the Landlock ABI floor and target? ABI 1 already covers checks 1 and 2 when
  seccomp covers the network. The spike targets ABI 5, which leaves two gaps that a
  newer target would close on newer kernels. Both tie to the Unix-socket item under
  [What the spike did not establish](#what-the-spike-did-not-establish).
  - **Unix sockets:** ABI 6 scopes abstract Unix sockets and signals, and ABI 9
    `RESOLVE_UNIX` restricts connecting to pathname sockets. Until then, seccomp must
    deny `AF_UNIX`.
  - **UDP:** ABI 10 adds UDP rights. The `landlock` crate used here has none, so DNS
    and other UDP rest on seccomp alone.

  Should the supervisor target the newest ABI its Landlock library knows, and require a
  minimum for a sidecar to run at all?

What the supervisor (#572) does until these are decided:

- **A missing limit layer:** it refuses to start the app's sidecar, and says which layer is
  missing.
- **AppContainer profiles:** one per app. Uninstalling an app tries to delete its profile,
  with its folder and its registry storage (#573). A profile that cannot be deleted is
  logged and stays. Nothing removes them when srelens itself is uninstalled.
- **Broker callbacks:** on stdio, answered by the app facade the UI calls (#573).
- **Landlock:** the target is ABI 5 plus the ABI 6 scopes, best effort. The floor is any
  kernel that enforces some of the ruleset.

### Running the spike

It is its own Cargo workspace, like `fuzz/`, so the root workspace and CI do not build
it. [Its README](../../spikes/sidecar-sandbox/README.md) has the prerequisites, the
commands for Windows, for Linux in Docker and for macOS, how long each takes, and what
to send back. In short, from the repository root:

```bash
# Linux, in Docker (writes spikes/sidecar-sandbox/results/results-linux.txt)
docker run --rm --privileged -v "$PWD/spikes/sidecar-sandbox:/spike" rust:1-bookworm sh /spike/run-linux.sh
# macOS, with the trace (writes spikes/sidecar-sandbox/results/results-macos.txt)
SEATBELT_TRACE=1 sh spikes/sidecar-sandbox/run-macos.sh
# Windows or any OS: this OS's recommended or candidate backend
cd spikes/sidecar-sandbox && cargo test
```

On Linux outside Docker, `cargo test` defaults to `landlock+seccomp+cgroup`. Its cgroup
layer needs a writable, delegated cgroup v2 directory, which `SPIKE_CGROUP_ROOT` names.
An ordinary user has none under `/sys/fs/cgroup`, so without one the checks fail at
start, with a message saying so. `run-linux.sh` exits non-zero if
`landlock+seccomp+cgroup` fails. `run-macos.sh` exits 1 if `seatbelt` fails a check it
claims, and 2 if the probe could not start under the profile.

`SPIKE_BACKEND` takes:

- **Windows:** `none`, `appcontainer`, `job`, `appcontainer+job` and `lpac+job`;
- **Linux:** `none`, `landlock`, `seccomp`, `cgroup`, `landlock+seccomp+cgroup` and
  `bwrap`;
- **macOS:** `none` and `seatbelt`.

[#559]: https://github.com/srelens/srelens/issues/559
[#560]: https://github.com/srelens/srelens/issues/560
[#561]: https://github.com/srelens/srelens/issues/561
[#563]: https://github.com/srelens/srelens/issues/563
[#564]: https://github.com/srelens/srelens/issues/564
