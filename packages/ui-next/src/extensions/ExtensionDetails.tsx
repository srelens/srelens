import { useState } from "react";
import {
  NETWORK_HTTP,
  clearExtensionSecret,
  isTauri,
  networkHosts,
  permissionName,
  type ExtensionChange,
  type ExtensionPreviousVersion,
  type InstalledExtension,
} from "@srelens/core";
import { Button, CodeEditor, EmptyState, Tabs, Toolbar } from "@srelens/ui-kit";
import { saveOrDownload } from "../lib/saveOrDownload";
import { ExtensionClusters } from "./ExtensionClusters";
import { ExtensionNetwork } from "./ExtensionNetwork";
import { ExtensionBindings } from "./ExtensionBindings";
import { DowngradeWarning } from "./DowngradeWarning";
import { describeGrant, installedOn, origin } from "./detailsText";
import { networkReach, networkRequests, reachText } from "./networkText";
import { ExtensionInspector } from "./ExtensionInspector";
import { ExtensionLogs } from "./ExtensionLogs";
import { escapeFormatCharacters } from "./displayText";
import { extensionLabel } from "./inventoryStore";

/**
 * What a reset keeps: the saved values of required settings, which have no
 * default to fall back to (the host refuses a save without them). A secret is
 * never sent; the host keeps its reference.
 */
function requiredSettings(plugin: InstalledExtension): Record<string, unknown> {
  const kept: Record<string, unknown> = {};
  for (const setting of plugin.manifest.settings ?? []) {
    if (setting.required && setting.type !== "secret-reference" && setting.id in plugin.settings)
      kept[setting.id] = plugin.settings[setting.id];
  }
  return kept;
}

type DetailsTab = "overview" | "inspector" | "logs";

/**
 * One installed app's Details: the Overview (its manifest, grants, source, settings and
 * kept versions), the Inspector (what it is running and how, #575) and its Logs.
 */
export function ExtensionDetails({
  plugin,
  busy,
  change,
  onError,
}: {
  plugin: InstalledExtension;
  busy: boolean;
  change(action: ExtensionChange): Promise<boolean>;
  /** What failed, as a headline, and the reason under it. */
  onError(title: string, reason: string): void;
}) {
  // The Overview first, as Details opened before the Inspector and Logs (#575) existed.
  const [tab, setTab] = useState<DetailsTab>("overview");
  const [resetting, setResetting] = useState(false);
  const [rollback, setRollback] = useState<ExtensionPreviousVersion | null>(null);
  /** Whether the reader accepted going back to an older version (#563), for the rollback reviewed now. */
  const [downgradeAccepted, setDowngradeAccepted] = useState(false);
  const reviewRollback = (version: ExtensionPreviousVersion | null) => {
    setRollback(version);
    setDowngradeAccepted(false);
  };
  const { manifest } = plugin;

  // The web host keeps no app secrets yet (#522): an app there has none for a reset to
  // delete, and no vault to name.
  const keepsSecrets =
    isTauri() && (manifest.settings ?? []).some((setting) => setting.type === "secret-reference");
  /**
   * A reset deletes the app's secrets as well (#543): a token left in the
   * keychain after "reset to defaults" is a default nobody chose. The secrets
   * go first, so a reset whose settings save fails has still not left one.
   */
  async function reset() {
    if (keepsSecrets) {
      try {
        await clearExtensionSecret(manifest.id);
      } catch (e) {
        onError("Could not reset the settings", e instanceof Error ? e.message : String(e));
        return;
      }
    }
    if (await change({ action: "settings", id: manifest.id, settings: requiredSettings(plugin) })) setResetting(false);
  }

  async function exportSettings() {
    try {
      // A browser download on the web, which has no `save_text_file` command.
      await saveOrDownload(`${manifest.id}-settings.json`, `${JSON.stringify(plugin.settings, null, 2)}\n`);
    } catch (e) {
      onError("Could not export the settings", e instanceof Error ? e.message : String(e));
    }
  }

  // Rolling back grants the older manifest's permissions again, so it is reviewed like an
  // install whenever those differ from what is granted now.
  const requested = (rollback?.manifest.permissions ?? []).map((permission) => permissionName(permission) ?? "");
  const added = requested.filter((permission) => !plugin.grants.includes(permission));
  const dropped = plugin.grants.filter((grant) => !requested.includes(grant));
  // Another host under the same `network.http` grant is new access too (#568).
  // Compared with each setting-backed host's declaration, so a default that points
  // elsewhere under the same `${settings.<id>}` entry is a change too.
  const reaches = rollback ? networkHosts(rollback.manifest) : [];
  const changesHosts = rollback !== null && networkReach(rollback.manifest) !== networkReach(manifest);
  // And another request under the same grant and hosts: a different path, or a secret
  // sent in another header. The host diffs these for an update; a rollback's review
  // shows what the restored version would send.
  const changesRequests = rollback !== null && networkRequests(rollback.manifest) !== networkRequests(manifest);
  const changesGrants = added.length > 0 || dropped.length > 0 || changesHosts || changesRequests;

  return (
    <section className="extension-details" aria-label={`${extensionLabel(plugin)} details`}>
      <Tabs
        variant="underline"
        label="App details"
        tabs={[
          { id: "overview", label: "Overview" },
          { id: "inspector", label: "Inspector" },
          { id: "logs", label: "Logs" },
        ]}
        active={tab}
        onChange={(next) => setTab(next as DetailsTab)}
      />
      {tab === "overview" && (
        <>
          <p className="extension-message">
            {origin(plugin)} · version {manifest.version}, revision {plugin.revision} · installed{" "}
            {installedOn(plugin.installedAt)}
          </p>

          <ExtensionClusters key={JSON.stringify(plugin.contexts ?? null)} plugin={plugin} busy={busy} change={change} />
          <ExtensionNetwork plugin={plugin} busy={busy} change={change} />

          <h3>Granted capabilities</h3>
          <ul className="extension-grants" aria-label="Granted capabilities">
            {plugin.grants.map((grant) => (
              <li key={grant}>
                <code>{grant}</code> <span>{describeGrant(grant)}</span>
              </li>
            ))}
          </ul>

          <h3>Manifest</h3>
          {/* A stored manifest can carry a format character this host now refuses (an app
              installed before the rule is quarantined, not rewritten), so they are written as
              JSON escapes rather than drawn. The install review shows manifests the same way. */}
          <CodeEditor
            value={escapeFormatCharacters(JSON.stringify(manifest, null, 2))}
            readOnly
            language="none"
            copy
            ariaLabel={`${extensionLabel(plugin)} manifest`}
            minHeight={160}
            maxHeight={360}
          />

          <h3>Settings</h3>
          <p className="extension-message">
            Settings are exported as saved. A secret is never saved in settings, so an export never holds one.
          </p>
          <Toolbar wrap>
            <Button variant="secondary" disabled={busy} onClick={() => void exportSettings()}>
              Export settings
            </Button>
            <Button variant="secondary" disabled={busy} onClick={() => setResetting(true)}>
              Reset settings
            </Button>
          </Toolbar>
          {resetting && (
            <div
              className="extension-install"
              role="alertdialog"
              aria-label="Reset settings"
              onKeyDown={(e) => {
                if (e.key === "Escape" && !busy) setResetting(false);
              }}
            >
              <p>
                Reset {extensionLabel(plugin)} to its default settings? Its saved settings are removed, except the
                required ones, which have no default
                {keepsSecrets ? ", and its secrets are deleted from srelens's secrets vault." : "."}
              </p>
              <Button variant="secondary" autoFocus disabled={busy} onClick={() => setResetting(false)}>
                Cancel
              </Button>
              <Button
                variant="danger"
                disabled={busy}
                onClick={() => void reset()}
              >
                Reset to defaults
              </Button>
            </div>
          )}

          <h3>Previous versions</h3>
          {plugin.history.length === 0 ? (
            <EmptyState compact title="No earlier version is kept" hint="Each update keeps up to three." />
          ) : (
            <ul className="extension-versions" aria-label="Previous versions">
              {plugin.history.map((version) => (
                <li key={version.revision}>
                  <span>
                    {version.manifest.version} · {origin(version)} · installed {installedOn(version.installedAt)}
                  </span>
                  <Button variant="secondary" size="xs" disabled={busy} onClick={() => reviewRollback(version)}>
                    Roll back to {version.manifest.version}
                  </Button>
                </li>
              ))}
            </ul>
          )}
          {rollback && (
            <section className="extension-install extension-permission-review" aria-label="Review rollback">
              <p>
                Roll {extensionLabel(plugin)} back to {rollback.manifest.version}?{" "}
                {changesGrants ? (
                  <>
                    It requests: {requested.join(", ") || "no permissions"}.
                    {dropped.length > 0 && ` It no longer uses: ${dropped.join(", ")}.`}
                    {changesHosts &&
                      ` It reaches: ${reaches.map((host) => reachText(rollback!.manifest, host)).join(", ") || "no hosts"}.`}
                    {changesRequests && " Its network requests differ from this version's; they are listed below."}
                  </>
                ) : (
                  "It uses the permissions granted now."
                )}{" "}
                Settings are kept, and the versions after it are discarded.
              </p>
              {changesRequests && <ExtensionBindings manifest={rollback.manifest} permissions={[NETWORK_HTTP]} />}
              {rollback.downgradeFrom !== undefined && (
                <DowngradeWarning version={rollback.manifest.version} from={rollback.downgradeFrom}
                  accepted={downgradeAccepted} disabled={busy} onAccept={setDowngradeAccepted} />
              )}
              <Button
                disabled={busy || (rollback.downgradeFrom !== undefined && !downgradeAccepted)}
                onClick={() =>
                  void change({
                    action: "rollback",
                    id: manifest.id,
                    revision: rollback.revision,
                    grants: requested,
                    ...(rollback.downgradeFrom === undefined ? {} : { downgradeFrom: rollback.downgradeFrom }),
                  }).then((done) => {
                    if (done) reviewRollback(null);
                  })
                }
              >
                {changesGrants ? "Roll back and grant permissions" : "Roll back"}
              </Button>
              <Button variant="secondary" onClick={() => reviewRollback(null)}>
                Cancel
              </Button>
            </section>
          )}
        </>
      )}
      {tab === "inspector" && (
        <ExtensionInspector plugin={plugin} busy={busy} change={change} onViewLogs={() => setTab("logs")} />
      )}
      {tab === "logs" && <ExtensionLogs plugin={plugin} />}
    </section>
  );
}
