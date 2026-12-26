import { ExtensionLogo } from "./ExtensionLogo";
import { plainText } from "./displayText";
import { extensionLabel } from "./inventoryStore";
import { useEffect, useRef, useState } from "react";
import { isTauri, listExtensionCatalog, reviewCatalogExtension, openExternal, type ErrorDomain, type ExtensionCatalogEntry, type ExtensionCatalogSnapshot, type ExtensionReview, type InstalledExtension } from "@srelens/core";
import { Button, EmptyState, FilterBar, LoadingState, Toolbar, useListFilter } from "@srelens/ui-kit";
import { FailureAlert } from "../lib/errorCopy";

export function ExtensionCatalog({ installed, onReview, onReviewStart, onLoaded, updatesOnly = false, autoLoad = false }: {
  autoLoad?: boolean;
  /** Lists only the installed apps the host marked with an update (#563). */
  updatesOnly?: boolean;
  /** Called with a catalog just loaded, before it is shown: the host marks apps from it when they are next listed. */
  onLoaded?: () => Promise<void>;
  installed: InstalledExtension[];
  /**
   * Called as a review starts; what it returns says, once the release has downloaded,
   * whether this is still the review most recently started from anywhere. A stale one is
   * not passed to `onReview`.
   */
  onReviewStart?: () => () => boolean;
  /** The host-verified review, and the release it is of, which a package install names again. */
  onReview: (review: ExtensionReview, release: { id: string; sha256: string }) => void;
}) {
  const [data, setData] = useState<ExtensionCatalogSnapshot>();
  const filter = useListFilter();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<{ title: string; reason: string; domain: ErrorDomain } | null>(null);
  const generation = useRef(0);
  useEffect(() => () => { generation.current++; }, []);
  async function run(title: string, domain: ErrorDomain, action: () => Promise<void>) {
    setBusy(true); setError(null);
    try { await action(); }
    catch (e) { setError({ title, reason: e instanceof Error ? e.message : String(e), domain }); }
    finally { setBusy(false); }
  }
  function load(refresh: boolean) {
    const request = ++generation.current;
    void run("Could not load the catalog", "http", async () => {
      const result = await listExtensionCatalog(refresh);
      await onLoaded?.();
      if (request === generation.current) setData(result);
    });
  }
  useEffect(() => { if (autoLoad) load(false); }, [autoLoad]);
  const updateOf = (entry: ExtensionCatalogEntry) => {
    const update = installed.find(p => p.manifest.id === entry.id)?.update;
    return update?.sha256 === entry.release.sha256 ? update : undefined;
  };
  const offered = data?.catalog.extensions.filter(e => !updatesOnly || updateOf(e));
  const entries = offered?.filter(e => [e.name, e.id, e.description].some(filter.matches));
  const unlisted = installed.filter(p => !data?.catalog.extensions.some(e => e.id === p.manifest.id));
  return <section className="extension-catalog" aria-label={updatesOnly ? "App updates" : "App catalog"}>
    <Toolbar wrap>
      <strong className="toolbar-title mr-auto">{updatesOnly ? "Available updates" : "Available apps"}</strong>
      <Button variant="secondary" disabled={busy} onClick={() => load(Boolean(data))}>{updatesOnly ? "Check for updates" : data ? "Refresh catalog" : "Browse catalog"}</Button>
    </Toolbar>
    {data && <FilterBar {...filter} label="Filter apps" placeholder="Filter apps…" />}
    {!data && <p className="extension-message">Discover native apps from the srelens catalog. Each app is maintained in its own repository.</p>}
    {/* `busy` also covers opening a repository and reviewing a release, so the kit's own word. */}
    {busy && <LoadingState compact />}
    {error && <FailureAlert tone="sev" title={error.title} error={error.reason} domain={error.domain} />}
    {data && <>
      <p className="extension-message extension-catalog-meta">{data.stale ? "Cached catalog" : "Catalog checked"} · {new Date(data.fetchedAt * 1000).toLocaleString()} · Host API {data.hostApiVersions.join(", ")}</p>
      {/* The web server shares one catalog between its users and fetches it itself (#515), so a
          Refresh here shows its copy rather than fetching one: say so, or the time above reads as wrong. */}
      {!isTauri() && <p className="extension-message">This server keeps one catalog for everyone who signs in, and fetches it again once a day.</p>}
      {data.error && <FailureAlert title="Could not refresh the catalog, so this is the cached one" error={data.error} domain="http" />}
      <p className="extension-message">An app whose ID is in a publisher's namespace installs only with that publisher's signature, verified before installation review. Review permissions before installing.</p>
      {updatesOnly && unlisted.length > 0 && <p className="extension-message">Not in the catalog, so not checked: {unlisted.map(p => plainText(extensionLabel(p))).join(", ")}.</p>}
      {entries?.length === 0 && (updatesOnly && offered?.length === 0
        // A catalog that could not be refreshed may be missing one, so this is only its answer.
        ? <EmptyState title={data.stale ? "No updates in the cached catalog" : "No updates"} hint="Only versions this srelens can install are offered." />
        : <EmptyState title="No matching apps" />)}
      {entries?.map(entry => {
        const current = installed.find(p => p.manifest.id === entry.id);
        const incompatible = data.incompatible.includes(entry.id);
        return <article className="extension-installed extension-catalog-entry" aria-label={entry.name} key={entry.id}>
          {/* A list row, not a strip of controls over content: no Toolbar. */}
          <div className="flex flex-wrap items-center gap-3 px-3 py-2.5">
            <ExtensionLogo name={entry.name} size={28} />
            <div className="extension-catalog-description">
              <strong>{entry.name}</strong>
              <p>{entry.description}</p>
              <p className="extension-catalog-meta">{entry.id} · Requires API {entry.release.srelensApiVersion}{incompatible ? " · Incompatible with this app" : ""}{current ? ` · Installed ${current.manifest.version}` : ""}</p>
            </div>
            <span className="extension-catalog-meta">{entry.release.version}{entry.release.prerelease ? " · Preview" : ""} · {entry.license}</span>
            <Button variant="secondary" disabled={busy} onClick={() => void run(`Could not open ${entry.name}'s repository`, "local", () => openExternal(entry.repository))}>Repository</Button>
            <Button disabled={busy || incompatible} onClick={() => {
              const request = ++generation.current;
              const current = onReviewStart?.() ?? (() => true);
              void run(`Could not review ${entry.name}`, "http", async () => {
                const result = await reviewCatalogExtension(entry.id, entry.release.sha256);
                if (request === generation.current && current()) onReview(result, { id: entry.id, sha256: entry.release.sha256 });
              });
            }}>{updateOf(entry) ? "Review update" : current ? "Review replacement" : "Review installation"}</Button>
          </div>
        </article>;
      })}
    </>}
  </section>;
}
