# Migration

Upgrading, downgrading, and moving an app between API versions.

## Moving an app to a new API version

The rules are in [specification.md](specification.md#versioning). In practice:

- A manifest keeps working on every host whose supported set still matches its range.
  A `^0.3` app keeps installing on a host that also supports 0.4.
- To use a field or contribution introduced in a newer API version, require that
  version (for example `^0.5`) and publish a new app version. Hosts that do not support
  it report the version the app needs.
- When a host retires the API version an installed app requires, the app is
  quarantined, not removed. Update it to a release that requires a supported version.

## Upgrading from 0.15.0

srelens 0.15.0 supports extension API 0.1 only. This release supports API 0.3 to 0.6 and
does not support 0.1 or 0.2, so an installed app that requires API 0.1 is on a retired
line. After the upgrade it is quarantined, not removed: it is disabled, and **Settings →
Apps** shows the reason, that the app requires API `^0.1` and the host supports 0.3 to
0.6. That includes Flux and Argo CD.

Reinstall Flux and Argo CD from **Settings → Apps → Catalog**, which offers releases
written for a supported API line. The reinstall goes through permission review again and
lifts the quarantine. It keeps what an update keeps ([below](#updating-an-installed-app)):
the app's cluster selection and its **Allow plain HTTP to this computer** choice, and a
saved setting only if the new release still declares it. The current Flux and Argo CD
releases declare none, so any settings saved under 0.15.0 are dropped. **Settings → Apps →
Updates** offers new releases ([distribution.md](distribution.md#updates-and-older-versions)),
but installs none by itself, so the reinstall is by hand.

API 0.1 and 0.2 are retired without the window that applies from API 1.0
([specification.md](specification.md#versioning)).

## Updating an installed app

Install the new release from the catalog, or paste the new manifest, to replace the
installed version. The replacement goes through permission review again and assigns a
new revision; open views refresh against it. It keeps the app's cluster selection and its
**Allow plain HTTP to this computer** choice, and keeps a saved setting only if the new
release still declares it and the value still passes its declaration. The application never
silently replaces a manifest or expands its grants.

For example, the updated Flux release requests an additional event-read grant for its
dashboard, which the review shows.

## Rolling back

Each update keeps the version it replaced, up to the last three per app, with the
grants, source and install time it had. The oldest are dropped sooner when keeping them
would take the inventory past its 1 MiB limit, so an app with very large manifests keeps
fewer. **Settings → Apps → Details → Previous
versions** restores one:

- A version whose permissions differ from what is granted now goes through permission
  review again. One with the same permissions asks for confirmation.
- The restored version is checked as installing it now would be: against its publisher
  signature, if it had one, and against this host's rules.
- One older than the installed version, or than the highest version of the app whose
  signature this host has verified, says so and needs a separate confirmation
  ([#563](https://github.com/srelens/srelens/issues/563)).
- Settings are kept as an update keeps them: only those the restored version declares.
  The versions after the restored one are discarded, so going forward again means
  installing the newer release.
- The app gets a new revision, so open views refresh against the restored version.

## Logs, exec and port-forwards (#567)

They are API 0.5. An app that binds `k8s.streamLogs`, `k8s.exec` or `k8s.portForward`,
or grants one of them namespaces, requires `^0.5`; the same manifest under `^0.4` is
told "requires API 0.5.0". Nothing else about a 0.4 app changes: it keeps its range,
its schema file (`extension-manifest.v0.4.json`) and its signature. A host from before
0.5 lists a `^0.5` release as incompatible rather than offering it.

An unsigned app that adds a `k8s.exec` binding needs **Allow unsigned apps to modify
clusters and run code**, as one that declares actions does; installed without it, it is
disabled with that reason.

## Executable apps (#574)

They are API 0.6, a preview ([where they run](manifest.md#where-executable-apps-run)). An
app of kind `executable` requires `^0.6`; under `^0.5` it is told
"the executable kind in `kind` requires API 0.6.0". A host from before 0.6 lists a
`^0.6` release as incompatible rather than offering it. Nothing about a declarative
app changes, on any line.

An installed executable app is stored with the package it came from. A host from
before 0.6 cannot read an inventory that holds one, since installed apps are read
strictly: remove it before going back. Its sidecar's data directory,
under `*.extensions.data/`, is removed with it.

## Metric, log and trace providers (#569)

They are API 0.7. An app that declares `metricProviders`, `logProviders` or
`traceProviders` requires `^0.7`; the same manifest under `^0.6` is told "requires API
0.7.0". Nothing else about a 0.6 app changes: it keeps its range, its schema file
(`extension-manifest.v0.6.json`) and its signature. A host from before 0.7 lists a
`^0.7` release as incompatible rather than offering it.

## Plain HTTP to this computer (#568)

An installed app records **Allow plain HTTP to this computer** as `allowLoopbackHttp`,
written only while it is on, and kept across the app's updates and rollbacks. An
inventory written without it reads as off. A host from before #568 cannot read an
inventory in which an app has it on, since installed apps are read strictly: turn it off
before going back to an older srelens.

## Packages (#562)

An app installed from a `.srelens-extension` package records the package as `package`,
and a signed one keeps its digest list in `signatureProof` as `digests`. Both are written
only for such an app, so an inventory with none reads as before. A host from before #562
cannot read an inventory that holds one, since installed apps are read strictly: remove
the packaged apps, or reinstall them from single-file manifests, before going back to an
older srelens. Their unpacked files sit beside the inventory in
`settings.extensions.packages/`, which an older host ignores and which can be deleted.

Flux and Argo CD no longer have logos bundled into srelens: an app's logo comes from its
package, so they show their initials until their releases ship as packages.

## Reserved IDs

Since #528, IDs under `org.srelens.` install only with the srelens signature:

- Pasting an example manifest unchanged is refused. Give a local copy its own ID, such
  as `org.example.argocd`.
- Unsigned `org.srelens.` apps installed before the rule are quarantined when the
  inventory loads (#602): disabled, and refused if you try to enable them. **Settings →
  Apps** shows the reason. Reinstall the app from the Catalog to get the signed release,
  which lifts the quarantine and keeps what an update keeps
  ([above](#updating-an-installed-app)), or remove it. An unsigned
  kept version under such an ID cannot be restored either. There is no transition
  period.

## Developer mode

Developer mode was removed in #511. An inventory saved with developer mode off keeps
its apps disabled; the field is dropped on the next save.

## Downgrading

Inventory changes are one-way. A host older than #511 cannot read an inventory written
by #511 or later, because `developerMode` was removed and `signatureProof` added, and
older hosts reject both. Since #534 every installed app also records `source`,
`installedAt` and `history`, so an inventory saved before #534 is not readable either;
move it aside and reinstall the apps. Since [#563](https://github.com/srelens/srelens/issues/563)
the inventory also records the highest verified version of each signed app as
`highestVersions`, once there is one, and an older host cannot read an inventory that has
it. After such a downgrade, Settings → Apps reports the inventory as
unreadable. Upgrade again, or move `settings.extensions.json` aside to start with no
apps.

## The retired compatibility prototype

Freelens/OpenLens archive installations from the earlier prototype are excluded when
the inventory is read; native apps, permissions, revisions and settings stay intact. The
next successful inventory change removes the retired entries from the saved file.
Archive installation is no longer available: install Flux or Argo CD from **Settings →
Apps → Catalog** instead.
