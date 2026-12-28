import { useEffect, useState } from "react";
import { describeError, helmRepoAdd, helmRepoUpdate, helmSearchRepo, isTauri, type HelmChartRef } from "@srelens/core";
import { Alert, Button, Combobox, Field, TextInput } from "@srelens/ui-kit";

export interface ChartFieldsProps {
  /** The cluster the dialog was opened against, not the one in focus. */
  context: string;
  chart: string;
  onChartChange: (chart: string) => void;
  version: string;
  onVersionChange: (version: string) => void;
}

/** `nginx` of `bitnami/nginx`: the only part of a reference a release keeps. */
const shortName = (ref: string) => ref.slice(ref.lastIndexOf("/") + 1);

/**
 * Which chart, and which version of it (#305).
 *
 * Both stay plain text, because helm also takes an `oci://` reference or a
 * path, and neither is in any repository. What the repositories do hold is
 * offered beside each field and only ever fills it in.
 */
export function ChartFields({ context, chart, onChartChange, version, onVersionChange }: ChartFieldsProps) {
  // A server gives each user's helm a home of its own with no repositories in
  // it, and refuses to add any: a chart found there could not be installed.
  const hasRepos = isTauri();

  /** Every chart in helm's repositories, or null while there is no such list. */
  const [charts, setCharts] = useState<HelmChartRef[] | null>(null);
  const [listError, setListError] = useState("");
  /** Bumped to read the list again, after a repository is added or refreshed. */
  const [reads, setReads] = useState(0);
  const [versions, setVersions] = useState<string[]>([]);
  const [versionsError, setVersionsError] = useState("");

  const [adding, setAdding] = useState(false);
  const [repo, setRepo] = useState({ name: "", url: "" });
  const [busy, setBusy] = useState(false);
  const [repoError, setRepoError] = useState("");

  useEffect(() => {
    if (!hasRepos) return;
    let stale = false;
    void helmSearchRepo(context, "").then((res) => {
      if (stale) return;
      setCharts(res.error ? null : res.entries ?? []);
      setListError(res.error ?? "");
    });
    return () => {
      stale = true;
    };
  }, [context, hasRepos, reads]);

  const typed = chart.trim();
  /** The chart in the field, when it is one a repository holds. */
  const known = charts?.some((c) => c.name === typed) ? typed : "";

  useEffect(() => {
    setVersions([]);
    setVersionsError("");
    if (!known) return;
    let stale = false;
    void helmSearchRepo(context, shortName(known)).then((res) => {
      if (stale) return;
      setVersions((res.entries ?? []).filter((c) => c.name === known).map((c) => c.version));
      setVersionsError(res.error ?? "");
    });
    return () => {
      stale = true;
    };
  }, [context, known, reads]);

  // A bare name is not something helm can fetch, and it is what an upgrade
  // opens on: a release records its chart's name and not where it came from.
  const meant = typed && !typed.includes("/") ? (charts ?? []).filter((c) => shortName(c.name) === typed) : [];

  function pick(ref: string) {
    // A version belongs to its chart. The same name from a repository is the
    // chart already in the field, so there the version stays.
    if (shortName(ref) !== shortName(typed)) onVersionChange("");
    onChartChange(ref);
  }

  async function change(run: () => Promise<{ error?: string }>) {
    setBusy(true);
    setRepoError("");
    const { error } = await run();
    setBusy(false);
    if (error) {
      setRepoError(describeError(error).detail);
      return;
    }
    setAdding(false);
    setRepo({ name: "", url: "" });
    setReads((n) => n + 1);
  }

  // Not a failure: a helm nobody has given a repository to answers this way.
  const noRepos = /no repositories configured/i.test(listError);
  const failed = listError ? !noRepos && { what: "charts", error: listError } : versionsError && { what: "versions", error: versionsError };

  return (
    <div className="min-w-0">
      <div className="grid min-w-0 grid-cols-2 gap-x-3">
        <Field
          label="Chart"
          hint={!hasRepos && "In the browser, enter an oci:// reference. Charts from a repository need the desktop app."}
          className="min-w-0"
          action={
            charts && (
              <Combobox
                ariaLabel="Find a chart"
                placeholder="Find a chart"
                searchPlaceholder="Search charts…"
                // Always the invitation: the field below says what is chosen.
                value=""
                onValueChange={pick}
                options={charts.map((c) => ({ value: c.name, label: c.name }))}
              />
            )
          }
        >
          <TextInput value={chart} onValueChange={onChartChange} placeholder="bitnami/nginx" />
        </Field>
        <Field
          label="Chart version"
          hint="Leave empty to use the latest chart version."
          className="min-w-0"
          action={
            versions.length > 0 && (
              <Combobox
                ariaLabel="Choose a version"
                placeholder="Choose a version"
                searchPlaceholder="Search versions…"
                value=""
                onValueChange={onVersionChange}
                options={versions.map((v) => ({ value: v, label: v }))}
              />
            )
          }
        >
          <TextInput value={version} onValueChange={onVersionChange} placeholder="18.3.0" />
        </Field>
      </div>

      {meant.length > 0 && (
        <div className="mt-1 flex min-w-0 flex-wrap items-center gap-2 text-[0.75rem] text-muted">
          helm needs the repository as well as the name.
          {meant.map((c) => (
            <Button key={c.name} variant="secondary" size="sm" onClick={() => pick(c.name)}>
              Use {c.name}
            </Button>
          ))}
        </div>
      )}

      {failed && (
        <div className="mt-1 flex min-w-0 items-center gap-2 text-[0.75rem] text-muted">
          <span className="min-w-0 break-words">
            {`srelens could not list ${failed.what} to choose from: ${describeError(failed.error).detail}`}
          </span>
          <Button variant="ghost" size="sm" onClick={() => setReads((n) => n + 1)}>
            Retry
          </Button>
        </div>
      )}

      {(charts || noRepos) && (
        <div className="mt-1 flex min-w-0 flex-wrap items-center gap-2 text-[0.75rem] text-muted">
          {noRepos && "helm has no chart repositories yet. Add one to choose from its charts."}
          {!adding && (
            <Button variant="ghost" size="sm" disabled={busy} onClick={() => setAdding(true)}>
              Add repository
            </Button>
          )}
          {charts && (
            <Button variant="ghost" size="sm" disabled={busy} onClick={() => void change(() => helmRepoUpdate(context))}>
              Update repositories
            </Button>
          )}
        </div>
      )}

      {adding && (
        <div className="mt-2 flex min-w-0 items-end gap-2">
          <Field label="Repository name" className="min-w-0">
            <TextInput value={repo.name} onValueChange={(name) => setRepo({ ...repo, name })} placeholder="bitnami" autoFocus />
          </Field>
          <Field label="Repository URL" className="min-w-0 flex-1">
            <TextInput
              value={repo.url}
              onValueChange={(url) => setRepo({ ...repo, url })}
              placeholder="https://charts.bitnami.com/bitnami"
            />
          </Field>
          <Button
            variant="secondary"
            size="sm"
            className="mb-1.5"
            disabled={busy || !repo.name.trim() || !repo.url.trim()}
            onClick={() => void change(() => helmRepoAdd(context, { name: repo.name.trim(), url: repo.url.trim() }))}
          >
            Add
          </Button>
          <Button variant="ghost" size="sm" className="mb-1.5" disabled={busy} onClick={() => setAdding(false)}>
            Not now
          </Button>
        </div>
      )}

      {repoError && (
        <div className="mt-2">
          <Alert tone="sev" title="helm could not change its repositories">
            {repoError}
          </Alert>
        </div>
      )}
    </div>
  );
}
