import { useEffect, useState, useSyncExternalStore } from "react";
import {
  absoluteTimestamp,
  buildPkcs12,
  certificateHealth,
  certificateRows,
  decodeBase64,
  decodedByteLength,
  dockerRegistries,
  formatBytes,
  getSecret,
  plural,
  str,
  updateConfigData,
  type CertificateRow,
  type DockerRegistryRow,
  type K8sObject,
} from "@srelens/core";
import { Button, CopyButton, EmptyState, KV, LoadingState, StatusPill, Popover, Table, TextArea, TextInput, type Column } from "@srelens/ui-kit";
import { FailureAlert } from "../../lib/errorCopy";
import { Icons } from "../../lib/icons";
import { useProtectedConfirm } from "../../lib/protectedConfirm";
import { useLockState } from "../../lib/tabState";
import { saveOrDownload } from "../../lib/saveOrDownload";
import { Section } from "./Section";
import { AnnotationLines, StringList } from "./sections";

/**
 * What this pane knows about a Secret's VALUES — which is a different question
 * from what it knows about the Secret.
 *
 * `k8s.getObject` answers the second: it succeeds, and `redact_secret_data`
 * blanks every value to `""` on the way out while keeping the KEYS. So the key
 * names, the count and the type are facts even when the values are not. The
 * values come from `k8s.getSecret`, a distinct `SENSITIVE_READ` capability with
 * its own consent gate and its own timeout, and it can refuse on its own: a
 * denied consent, a 403 scoped to `secrets`, a timeout.
 *
 * When it does, `data` here is `getObject`'s blanked map — and every fact
 * derived from it is a LIE told confidently. `decodeBase64("")` is `""`, so a
 * key the reader may not read renders identically to a key whose value is
 * empty; `certificateCount("")` is 0, so a TLS Secret that has both halves
 * reads "Missing tls.crt" and "Missing"; `dockerRegistries` finds nothing, so a
 * working pull secret reads "0 registries" and "No valid registry credentials
 * found". That is why this is a STATE and not a bare map: every surface below
 * takes it and WITHHOLDS the assertions it cannot make, rather than deriving
 * them from blanks.
 *
 * `loading` is gated with `error` for the same reason and not as a courtesy:
 * the peek renders this body the moment a row is clicked, with the fetch still
 * in flight, so "not yet" and "not allowed" are the same claim about what the
 * pane knows.
 */
export interface SecretDataState {
  status: "loading" | "ready" | "error";
  /** What to render keys from — the fetched values once `ready`, `getObject`'s
   *  blanked (but correctly KEYED) map otherwise. */
  data: Record<string, string>;
  /** The annotations as the cluster has them once `ready`; `getObject`'s
   *  blanked (but correctly KEYED) map otherwise. */
  annotations: Record<string, string>;
  /** The refusal, raw, exactly as the backend gave it — worded by `describeError`
   *  at the surface, per this package's error rule. */
  error?: string;
  /** Ask for the values again, from `loading`. */
  retry?: () => void;
}

/** Are this Secret's values on hand? The one question every surface below asks. */
function hasValues(state: SecretDataState): boolean {
  return state.status === "ready";
}

/** Why not, in a few words the reader can act on. Kept apart from the
 *  `FailureAlert` above the blocks, which carries the cluster's own sentence:
 *  this is the label beside a withheld control, and it has room for nothing
 *  more. */
function withheldReason(state: SecretDataState): string {
  return state.status === "loading" ? "Reading values…" : "Values not available";
}

/**
 * A private key's format, read straight off its PEM header — classic's
 * `privateKeyType`. Unlike `publicKeyAlgorithm` (see `TlsSection` below),
 * this needs no certificate-parsing dependency: it is a plain regex over the
 * PEM text, so it is ported here directly rather than left for the R-7
 * dependency decision.
 */
function privateKeyType(pem: string): string {
  if (/BEGIN RSA PRIVATE KEY/.test(pem)) return "RSA (PKCS#1)";
  if (/BEGIN EC PRIVATE KEY/.test(pem)) return "EC (SEC1)";
  if (/BEGIN ENCRYPTED PRIVATE KEY/.test(pem)) return "Encrypted PKCS#8";
  if (/BEGIN PRIVATE KEY/.test(pem)) return "PKCS#8";
  return pem ? "Unrecognized format" : "Missing";
}

function certificateCount(pem: string): number {
  return pem.match(/-----BEGIN CERTIFICATE-----/g)?.length ?? 0;
}


const CERTIFICATE_COLUMNS: Column<CertificateRow>[] = [
  { key: "role", header: "Certificate", render: (row) => row.role },
  { key: "subject", header: "Subject", render: (row) => <span className="font-mono">{row.subject}</span> },
  {
    key: "status",
    header: "Status",
    render: (row) => <StatusPill status={row.status} kind={certificateHealth(row.status)} />,
  },
  { key: "size", header: "Size", render: (row) => row.size },
];

/**
 * One Secret entry — key and value, the value masked until the reader presses
 * its Reveal, then shown decoded, with Hide to mask it again (#1085). Masked by
 * default so opening a Secret on a shared screen does not put every value on
 * it; the annotations, the YAML pane and the editor are not masked.
 *
 * A masked value is OUT OF THE DOCUMENT, not merely out of sight: the
 * placeholder "••••••••" is the only value in the tree, and no `title`,
 * `aria-label` or `data-*` carries the value. Copy is offered only over a
 * value that is on screen.
 *
 * The toggle is DISABLED, with the reason beside it, when the values are not on
 * hand ({@link SecretDataState}). Left enabled it decodes `""` and reveals an
 * empty `<pre>` — so a key the reader is not allowed to read looks exactly like
 * a key whose value is empty, which is the pane inventing a fact. Disabled
 * rather than removed: the affordance is what says the value EXISTS and is
 * merely out of reach, and the label beside it says why.
 */
function SecretEntry({
  id,
  name,
  value,
  state,
  save,
  cluster,
}: {
  /** The Secret and the key, as one string: what a kept draft belongs to. */
  id: string;
  name: string;
  value: string;
  state: SecretDataState;
  save?: SaveValue;
  /** The cluster a save writes to; a protected one asks for its name first (#101). */
  cluster: string;
}) {
  // The draft while editing; `null` when not. Edited in place, over the
  // revealed value, and only there: Hide drops the draft with the value, and so
  // does closing the pane. A lock does not. `from` is the value it was started
  // over, because the values are read again after the unlock.
  const [draft, setDraft] = useLockState<Draft | null>(`secret ${id}`, () => null);
  const [revealed, setRevealed] = useState(draft !== null);
  const [busy, setBusy] = useState(false);
  // The save a lock interrupted. Its refusal went to the component the lock
  // took away, so it is asked for again here. Another save or a closed editor
  // replaces the draft it belongs to, and then it is old news.
  const [interrupted] = useState(draft?.answer);
  useEffect(() => {
    void interrupted?.then((error) => {
      if (error) setDraft((now) => (now?.answer === interrupted ? refused(now, error) : now));
    });
  }, [interrupted, setDraft]);
  const available = hasValues(state);
  // A save still running when the workspace locked cannot close the editor
  // that comes back. The values read after it can: the cluster holds this text.
  if (available && !busy && draft?.saving && draft.text === decodeText(value)) {
    setDraft(null);
    setRevealed(false);
  }
  const shown = available && revealed;
  const editing = shown && draft !== null;
  // A value that is not text cannot go back through `stringData` unchanged.
  const editable = shown && !!save && isPlainText(value);
  const typed = useProtectedConfirm(editing ? cluster : null);

  function stopEditing() {
    setDraft(null);
    typed.reset();
  }

  async function commit() {
    if (draft === null || !save || !typed.ready) return;
    setBusy(true);
    const answer = save(name, draft.text);
    setDraft({ ...draft, answer, saving: true, error: undefined });
    const error = await answer;
    setBusy(false);
    if (error) setDraft(refused(draft, error));
    else stopEditing();
  }

  return (
    <div className="flex flex-col gap-1">
      <div className="flex items-center justify-between gap-2">
        <span className="font-mono text-[0.75rem] font-medium">{name}</span>
        <div className="flex items-center gap-2">
          {!available && <span className="text-[0.75rem] text-muted">{withheldReason(state)}</span>}
          {shown && !editing && <CopyButton iconOnly label={`Copy ${name}`} text={() => decodeBase64(value)} />}
          {editable && !editing && (
            <Button type="button" variant="ghost" size="xs" aria-label={`Edit ${name}`} onClick={() => setDraft({ text: decodeText(value), from: value })}>
              Edit
            </Button>
          )}
          <Button
            type="button"
            variant="ghost"
            size="xs"
            disabled={!available || busy}
            onClick={() => {
              setRevealed((r) => !r);
              stopEditing();
            }}
          >
            {shown ? "Hide" : "Reveal"}
          </Button>
        </div>
      </div>
      {editing ? (
        <div className="flex flex-col gap-2">
          <TextArea
            aria-label={`Value for ${name}`}
            value={draft.text}
            onValueChange={(text) => setDraft({ ...draft, text, saving: false })}
            rows={Math.min(12, Math.max(2, draft.text.split("\n").length))}
            disabled={busy}
          />
          {value !== draft.from && draft.text !== decodeText(value) && !busy && (
            <p className="text-[0.75rem] text-warn">
              This value changed in the cluster since you started editing. Saving replaces it.
            </p>
          )}
          {typed.field}
          {draft.error && <FailureAlert title={`Could not save ${name}`} error={draft.error} />}
          <div className="flex items-center gap-2">
            <Button type="button" variant="primary" size="xs" disabled={busy || !typed.ready} onClick={() => void commit()}>
              {busy ? "Saving…" : "Save"}
            </Button>
            <Button type="button" variant="ghost" size="xs" disabled={busy} onClick={stopEditing}>
              Cancel
            </Button>
          </div>
        </div>
      ) : (
        <pre className="whitespace-pre-wrap break-all font-mono text-[0.75rem] text-ink">
          {shown ? decodeBase64(value) : "••••••••"}
        </pre>
      )}
    </div>
  );
}

/** One value being edited. */
interface Draft {
  text: string;
  from: string;
  /** The last save's answer, while it is still to come. Typing keeps it. */
  answer?: ReturnType<SaveValue>;
  /** Exactly this text is what is being saved. Typing ends that. */
  saving?: boolean;
  /** The last refusal. */
  error?: string;
}

const refused = (draft: Draft, error: string): Draft => ({ ...draft, answer: undefined, saving: false, error });

/** Write one key's new plaintext; resolves to the refusal, or nothing on success. */
type SaveValue = (key: string, plaintext: string) => Promise<string | undefined>;

/**
 * Does this base64 value decode to text? `k8s.updateConfigData` writes through
 * `stringData`, so a value that is not valid UTF-8 (a keystore, a DER blob)
 * would come back altered. Those stay read-only here; the Edit screen's YAML
 * is the way to change them.
 */
function isPlainText(base64: string): boolean {
  try {
    // A textarea turns every CR and CRLF into LF, so a value holding one
    // cannot round-trip through the editor: it stays read-only.
    return !decodeText(base64, true).includes("\r");
  } catch {
    return false;
  }
}

/** A base64 value as text, byte-order mark kept: `decodeBase64` drops it, and
 *  a draft seeded without it would save different bytes than it was given. */
function decodeText(base64: string, fatal = false): string {
  const bytes = Uint8Array.from(atob(base64), (c) => c.charCodeAt(0));
  return new TextDecoder("utf-8", { fatal, ignoreBOM: true }).decode(bytes);
}

/**
 * A Secret's `data` keys, each shown with its own Hide — classic's
 * `SecretData`, shared by all three Secret bodies below (TLS and Docker
 * secrets show it after their own summary section; a general Secret shows it
 * as its only section besides "Secret summary").
 *
 * The key names and the count are `getObject`'s, and they survive a `getSecret`
 * refusal intact — so this section is drawn in full either way, and only the
 * per-key value is withheld.
 */
function SecretDataSection({
  id,
  state,
  save,
  cluster,
}: {
  /** Which Secret this is. */
  id: string;
  state: SecretDataState;
  save?: SaveValue;
  cluster: string;
}) {
  const keys = Object.keys(state.data);
  return (
    // Remembered as `Data`, not as `Data (3 keys)`: the heading counts what
    // is in the object, and a memory keyed on it would be lost the first
    // time someone added a key.
    <Section id="Data" title={`Data (${plural(keys.length, "key")})`} defaultOpen>
      {keys.length === 0 ? (
        <EmptyState title="No data" />
      ) : (
        <div className="flex flex-col gap-4">
          {keys.map((key) => (
            <SecretEntry
              key={`${id} ${key}`}
              id={`${id} ${key}`}
              name={key}
              value={str(state.data[key])}
              state={state}
              save={save}
              cluster={cluster}
            />
          ))}
        </div>
      )}
    </Section>
  );
}

/**
 * TLS material — classic's `TlsSecretBody`, including every fact that comes
 * from actually parsing the certificate: Certificate status, Subject,
 * Issuer, Serial number, Public key, Valid from/until, DNS/IP names, and the
 * per-certificate table. Those all need `X509Certificate` from
 * `@peculiar/x509`; the R-7 ruling that kept that dependency (and this
 * parsing) out of `@srelens/core` has been overruled, and `certificateRows`
 * now lives in `k8sSecret.ts` — see its doc comment for how the bundling
 * property R-7 protected survives the reversal (the parser is still loaded
 * via a dynamic `import()`, not a static one, so it stays out of the main
 * bundle for every consumer, ui-next included).
 *
 * None of these facts come from the private key. The raw `tls.crt`/`tls.key`
 * bytes are shown beneath, in `SecretDataSection`, like any other key.
 */
function TlsSection({ state }: { state: SecretDataState }) {
  const { data } = state;
  // Every fact below this line comes from the VALUES, so none of it may be
  // stated when the values are not on hand — see {@link SecretDataState}. The
  // parse still runs over the blanks (`count` is 0, so it short-circuits to an
  // empty list); it is the RENDER that withholds, in one place rather than
  // eleven.
  const known = hasValues(state);
  const certificate = decodeBase64(str(data["tls.crt"]));
  const privateKey = decodeBase64(str(data["tls.key"]));
  const count = certificateCount(certificate);
  const [certificates, setCertificates] = useState<CertificateRow[] | null>(null);
  useEffect(() => {
    let active = true;
    if (count === 0) {
      setCertificates([]);
    } else {
      certificateRows(certificate)
        .then((rows) => {
          if (active) setCertificates(rows);
        })
        .catch(() => {
          if (active) setCertificates([]);
        });
    }
    return () => {
      active = false;
    };
  }, [certificate, count]);
  const leaf = certificates?.[0];
  return (
    <Section title="TLS material">
      {/* The Secret's own `type`, off the object rather than off its values —
          a fact whether or not `getSecret` answered, so it stays. */}
      <KV k="Type" v="kubernetes.io/tls" />
      {known ? (
        <>
          <KV k="Certificates" v={count > 0 ? plural(count, "certificate") : "Missing tls.crt"} />
          <KV k="Private key" v={privateKeyType(privateKey)} />
          {leaf && (
            <KV k="Certificate status" v={<StatusPill status={leaf.status} kind={certificateHealth(leaf.status)} />} />
          )}
          {leaf?.subject && <KV k="Subject" v={leaf.subject} />}
          {leaf?.issuer && <KV k="Issuer" v={leaf.issuer} />}
          {leaf?.serial && <KV k="Serial number" v={leaf.serial} mono />}
          {leaf?.keyAlgorithm && <KV k="Public key" v={leaf.keyAlgorithm} />}
          {leaf?.validFrom && <KV k="Valid from" v={absoluteTimestamp(leaf.validFrom)} />}
          {leaf?.validUntil && <KV k="Valid until" v={absoluteTimestamp(leaf.validUntil)} />}
          {leaf && leaf.sans.length > 0 && <KV k="DNS / IP names" v={<StringList items={leaf.sans} />} />}
          {data["tls.crt"] && <KV k="Certificate data" v={formatBytes(decodedByteLength(data["tls.crt"]))} />}
          {data["tls.key"] && <KV k="Private key data" v={formatBytes(decodedByteLength(data["tls.key"]))} />}
          {certificates === null && count > 0 && <LoadingState compact label="Reading certificates" />}
          {certificates && certificates.length > 0 && (
            <Table columns={CERTIFICATE_COLUMNS} data={certificates} getRowKey={(row) => row.key} />
          )}
        </>
      ) : state.status === "loading" ? (
        <LoadingState compact label="Reading this Secret's certificate and private key" />
      ) : (
        <p className="text-[0.8125rem] text-muted">
          The certificate and private key could not be read, so nothing about them is shown here.
        </p>
      )}
    </Section>
  );
}

/**
 * A TLS Secret's Download menu, in the screen's header beside Edit and Delete
 * (#1128): the chain and the key as PEM, both in one bundle, the leaf
 * certificate as binary DER, and chain plus key as a passphrase-sealed PKCS#12
 * (.pfx). Draws nothing for any other Secret.
 *
 * It reads the values itself, through the same `useSecretData` the Overview
 * body uses; the two mount together, so the audit trail still records one
 * `k8s.getSecret`. The trigger stays disabled until the values are on hand,
 * as every fact in {@link TlsSection} is withheld until then.
 */
export function SecretDownloadMenu({ object, context }: { object: K8sObject; context: string }) {
  if (str(object.type) !== "kubernetes.io/tls") return null;
  return <TlsDownloadMenu object={object} context={context} />;
}

function TlsDownloadMenu({ object, context }: { object: K8sObject; context: string }) {
  const meta = object.metadata ?? {};
  const name = str(meta.name);
  const state = useSecretData(context, str(meta.namespace), name, (object.data ?? {}) as Record<string, string>);
  const certificate = decodeBase64(str(state.data["tls.crt"]));
  const privateKey = decodeBase64(str(state.data["tls.key"]));
  const ready = hasValues(state) && !!(certificate || privateKey);
  const DownloadIcon = Icons.download;
  return (
    <Popover
      label="Download"
      align="end"
      disabled={!ready}
      className="min-w-[15rem] p-[2px]"
      trigger={
        <span className="btn" data-variant="secondary" data-size="sm" aria-disabled={!ready || undefined}>
          <DownloadIcon size={12} aria-hidden="true" />
          Download
        </span>
      }
    >
      {(close) => <TlsDownloads name={name} certificate={certificate} privateKey={privateKey} onSaved={close} />}
    </Popover>
  );
}

/** The menu's rows, and the .pfx passphrase they open in place. */
function TlsDownloads({
  name,
  certificate,
  privateKey,
  onSaved,
}: {
  name: string;
  certificate: string;
  privateKey: string;
  onSaved: () => void;
}) {
  const leaf = certificate && leafDer(certificate);
  const files: [label: string, text: string, filename: string, content: string | Uint8Array][] = [];
  if (certificate) files.push(["Download certificate (.crt)", "Certificate", `${name}.crt`, certificate]);
  if (privateKey) files.push(["Download private key (.key)", "Private key", `${name}.key`, privateKey]);
  if (certificate && privateKey)
    files.push(["Download bundle (.pem)", "Certificate and key", `${name}.pem`, pemJoin(certificate, privateKey)]);
  if (leaf) files.push(["Download certificate (.der)", "Certificate, binary", `${name}.der`, leaf]);
  // The .pfx asks for its passphrase first: `null` while not asking.
  const [passphrase, setPassphrase] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // Why the last download did not land: a .pfx that could not be built, or a
  // file the host could not write.
  const [error, setError] = useState("");

  async function save(filename: string, content: () => Promise<string | Uint8Array>) {
    setBusy(true);
    setError("");
    try {
      await saveOrDownload(filename, await content());
      onSaved();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  const row = "ns-row flex items-center justify-between gap-4 rounded-[5px] disabled:cursor-not-allowed disabled:opacity-50";
  const ext = (filename: string) => (
    <span className="font-mono text-[0.75rem] text-muted">{filename.slice(filename.lastIndexOf("."))}</span>
  );
  return (
    <div className="flex flex-col">
      {files.map(([label, text, filename, content]) => (
        <button key={filename} type="button" className={row} aria-label={label} disabled={busy} onClick={() => void save(filename, async () => content)}>
          {text}
          {ext(filename)}
        </button>
      ))}
      {certificate && privateKey && (
        <button
          type="button"
          className={row}
          aria-label="Download certificate and key (.pfx)"
          aria-expanded={passphrase !== null}
          disabled={busy}
          onClick={() => setPassphrase((p) => (p === null ? "" : null))}
        >
          PKCS#12, with a passphrase
          {ext(`${name}.pfx`)}
        </button>
      )}
      {passphrase !== null && (
        <div className="flex items-center gap-2 px-2 py-1.5">
          <TextInput
            type="password"
            aria-label="Passphrase for the .pfx"
            placeholder="Passphrase"
            autoComplete="new-password"
            autoFocus
            value={passphrase}
            onValueChange={setPassphrase}
            onEnter={() => {
              if (passphrase) void save(`${name}.pfx`, () => buildPkcs12(certificate, privateKey, passphrase));
            }}
            onEscape={() => setPassphrase(null)}
            disabled={busy}
          />
          <Button
            type="button"
            variant="primary"
            size="xs"
            className="shrink-0"
            disabled={busy || !passphrase}
            onClick={() => void save(`${name}.pfx`, () => buildPkcs12(certificate, privateKey, passphrase))}
          >
            {busy ? "Saving…" : "Save .pfx"}
          </Button>
        </div>
      )}
      {error && (
        <div className="px-2 py-1.5">
          <FailureAlert title="Could not save the file" error={error} />
        </div>
      )}
    </div>
  );
}

/** Two PEM texts as one file, with the line break PEM needs between them. */
function pemJoin(a: string, b: string): string {
  return a.endsWith("\n") ? a + b : `${a}\n${b}`;
}

/** The first certificate of a PEM chain, as DER bytes; null if there is none to decode. */
function leafDer(pem: string): Uint8Array | null {
  const body = /-----BEGIN CERTIFICATE-----([\s\S]*?)-----END CERTIFICATE-----/.exec(pem)?.[1];
  if (!body) return null;
  try {
    return Uint8Array.from(atob(body.replace(/\s+/g, "")), (c) => c.charCodeAt(0));
  } catch {
    return null;
  }
}

const DOCKER_COLUMNS: Column<DockerRegistryRow>[] = [
  { key: "registry", header: "Registry", render: (row) => <span className="font-mono">{row.registry}</span> },
  { key: "username", header: "Username", render: (row) => row.username },
  { key: "credential", header: "Credential", render: (row) => row.credential },
];

/**
 * Docker registry credentials — classic's `DockerSecretBody`. `credential`
 * (from core's `dockerRegistries`) is a category ("Stored", "Identity
 * token", "Missing"), never the password/token itself.
 */
function DockerSection({ state, type }: { state: SecretDataState; type: string }) {
  const { data } = state;
  // As in `TlsSection`: the registry list is parsed OUT OF the values, so with
  // the values withheld "0 registries" and "No valid registry credentials
  // found" are two sentences about the read, dressed as two facts about the
  // Secret.
  const known = hasValues(state);
  const configKey = type === "kubernetes.io/dockercfg" ? ".dockercfg" : ".dockerconfigjson";
  const registries = dockerRegistries(data, type);
  return (
    <Section title="Docker registries">
      <KV k="Type" v={type} />
      {known ? (
        <>
          <KV k="Registries" v={plural(registries.length, "registry", "registries")} />
          {data[configKey] && <KV k="Config size" v={formatBytes(decodedByteLength(data[configKey]))} />}
          {registries.length > 0 ? (
            <Table columns={DOCKER_COLUMNS} data={registries} getRowKey={(row) => row.registry} />
          ) : (
            <EmptyState title="No valid registry credentials found" />
          )}
        </>
      ) : state.status === "loading" ? (
        <LoadingState compact label="Reading this Secret's registry credentials" />
      ) : (
        <p className="text-[0.8125rem] text-muted">
          The registry credentials could not be read, so no registries are listed here.
        </p>
      )}
    </Section>
  );
}

/**
 * A generic (Opaque or otherwise unrecognized-type) Secret's summary —
 * classic's `GeneralSecretBody`'s "Secret summary" section: its type, how
 * many keys it holds, and whether it is immutable.
 */
function GeneralSection({ object, keyCount }: { object: K8sObject; keyCount: number }) {
  const immutable = object.immutable === true;
  return (
    <Section title="Secret summary">
      <KV k="Type" v={str(object.type) || "Opaque"} />
      <KV k="Keys" v={plural(keyCount, "key")} />
      <KV k="Immutable" v={immutable ? "Yes" : "No"} />
    </Section>
  );
}

/**
 * Fetch a Secret's real (base64) values via the gated `getSecret` —
 * `getObject` redacts Secret data (the keys are present, the values blank),
 * so this is how the detail view reaches the actual values. The fetched values
 * stay masked until the reader presses a key's Reveal in `SecretEntry` (#1085).
 *
 * Returns a {@link SecretDataState} rather than a bare map, and reads `r.error`
 * as well as `r.data`. It used to do neither: `.then((r) => { if (r.data)
 * setData(r.data) })` discarded the failure entirely, so a refusal left the
 * blanked fallback in place with nothing to say it was a fallback — and every
 * surface downstream went on to state those blanks as facts about the Secret.
 * A rejection is read too, not only a returned `error`: `getSecret` catches
 * today, and a hook that only handles one of the two is one refactor away from
 * the same silence.
 *
 * `!context` (a static preview, no cluster to ask) settles as `ready` on the
 * redacted map deliberately: nothing was refused there, and the object handed
 * in is all there is. The one thing that must never be `ready` is a read that
 * was attempted and did not answer.
 */
/**
 * One `k8s.getSecret` read for the surfaces that ask in the same breath. The
 * body and the annotations block mount together and each need the read;
 * without this the audit trail would record two for one opened Secret. Shared
 * only within one tick: a Retry, a later visit, or a read that never settled
 * always reads again.
 */
const sameTick = new Map<string, ReturnType<typeof getSecret>>();
function readSecret(context: string, namespace: string, name: string): ReturnType<typeof getSecret> {
  const key = JSON.stringify([context, namespace, name]);
  let read = sameTick.get(key);
  if (!read) {
    read = getSecret(context, namespace, name);
    sameTick.set(key, read);
    queueMicrotask(() => sameTick.delete(key));
  }
  return read;
}

/**
 * How many times each Secret has been asked for again. Shared, because the
 * body and the annotations block each hold their own copy of the read: a Retry
 * pressed in one must read again for both, or the values come back and the
 * annotations stay "not available" with no control of their own. Both then ask
 * in the same tick, so it is still one read.
 */
const attempts = new Map<string, number>();
const attemptListeners = new Set<() => void>();
function subscribeAttempts(listener: () => void): () => void {
  attemptListeners.add(listener);
  return () => attemptListeners.delete(listener);
}
function readAgain(key: string): void {
  attempts.set(key, (attempts.get(key) ?? 0) + 1);
  for (const listener of attemptListeners) listener();
}

/**
 * How many times this Secret has been asked for again — after an inline save,
 * or a Retry. The YAML pane reads the same Secret on its own and reloads when
 * this moves, or it would go on showing the value as it was before the save.
 */
export function useSecretReadAgain(context: string, namespace: string, name: string): number {
  const key = JSON.stringify([context, namespace, name]);
  return useSyncExternalStore(subscribeAttempts, () => attempts.get(key) ?? 0);
}

type SecretRead = Awaited<ReturnType<typeof getSecret>>;
/**
 * The newest answer for each Secret that some surface has on screen, so a
 * surface that stays mounted adopts a read another one made later: the
 * header's Download menu outlives the Overview, which reads again each time
 * it is opened, and a certificate rotated in between must not be the old one
 * in the file. Held only while a surface for that Secret is mounted, so no
 * value outlives the screen that showed it.
 */
let readSeq = 0;
const newest = new Map<string, { read: SecretRead; seq: number }>();
const holders = new Map<string, number>();
/** Numbered when the read is ASKED, so one that answers late never counts as newer than a read asked after it. */
function publishRead(key: string, read: SecretRead, seq: number): void {
  if (!holders.has(key) || (newest.get(key)?.seq ?? 0) > seq) return;
  newest.set(key, { read, seq });
  for (const listener of attemptListeners) listener();
}

function useSecretData(
  context: string,
  namespace: string,
  name: string,
  redacted: Record<string, string>,
  blankedAnnotations: Record<string, string> = {},
): SecretDataState {
  const [own, setOwn] = useState<{ read: SecretRead; seq: number } | null>(null);
  const key = JSON.stringify([context, namespace, name]);
  const attempt = useSyncExternalStore(subscribeAttempts, () => attempts.get(key) ?? 0);
  const shared = useSyncExternalStore(subscribeAttempts, () => newest.get(key));
  useEffect(() => {
    holders.set(key, (holders.get(key) ?? 0) + 1);
    return () => {
      const left = (holders.get(key) ?? 1) - 1;
      if (left > 0) holders.set(key, left);
      else {
        holders.delete(key);
        newest.delete(key);
      }
    };
  }, [key]);
  useEffect(() => {
    setOwn(null);
    if (!context) return;
    let active = true;
    const seq = ++readSeq;
    // A read whose surface has gone, or been asked again, is dropped: it
    // neither shows nor publishes.
    const settle = (read: SecretRead) => {
      if (!active) return;
      publishRead(key, read, seq);
      setOwn({ read, seq });
    };
    readSecret(context, namespace, name).then(settle, (e: unknown) =>
      settle({ error: e instanceof Error ? e.message : String(e) }),
    );
    return () => {
      active = false;
    };
  }, [context, namespace, name, key, attempt]);
  // This surface's own read until it has one; after that, whichever read of
  // this Secret is newest, its own or one another surface made since.
  const fetched = own === null ? null : shared && shared.seq > own.seq ? shared.read : own.read;

  const blanked = { data: redacted, annotations: blankedAnnotations };
  if (!context) return { status: "ready", ...blanked };
  if (fetched === null) return { status: "loading", ...blanked };
  if (fetched.error !== undefined) {
    return { status: "error", ...blanked, error: fetched.error, retry: () => readAgain(key) };
  }
  return {
    status: "ready",
    data: fetched.data ?? redacted,
    annotations: fetched.annotations ?? blankedAnnotations,
  };
}

/**
 * A Secret's annotations, as the cluster has them, open like any other kind's
 * (#1085). `k8s.getObject` blanks every annotation value on a Secret, so the
 * object the screen holds has the KEYS only; the values are `k8s.getSecret`'s,
 * the same read the body makes.
 *
 * Until that read answers, and when it refuses, the block says so and prints
 * no pairs: `key=` with nothing after it would state that the annotation is
 * empty.
 */
export function SecretAnnotationsSection({
  context,
  namespace,
  name,
  blanked,
}: {
  context: string;
  namespace: string;
  name: string;
  /** `getObject`'s annotations: real keys, blanked values. */
  blanked: Record<string, string>;
}) {
  const state = useSecretData(context, namespace, name, {}, blanked);
  if (Object.keys(blanked).length === 0) return null;
  return (
    <Section title="Annotations">
      {hasValues(state) ? (
        <AnnotationLines annotations={state.annotations} />
      ) : (
        <p className="text-[0.75rem] text-muted">{withheldReason(state)}</p>
      )}
    </Section>
  );
}

/**
 * A Secret's Overview pane — classic's `SecretBody`: dispatches on `type` to
 * TLS material, Docker registries, or a general summary, then always shows
 * the Data section beneath. A revealed value can be edited in place and saved
 * (#1128), classic `ConfigDataEditor`'s write; every other Overview pane here
 * stays read-only.
 */
export function SecretDetailsBody({ object, context }: { object: K8sObject; context: string }) {
  const meta = object.metadata ?? {};
  const type = str(object.type) || "Opaque";
  const redacted = (object.data ?? {}) as Record<string, string>;
  const namespace = str(meta.namespace);
  const name = str(meta.name);
  const state = useSecretData(context, namespace, name, redacted);
  const id = JSON.stringify([context, namespace, name]);
  // In-place edit of one revealed value (#1128). Not on a static preview (no
  // cluster to write to) nor an immutable Secret (the apiserver refuses).
  // A saved value is read again for every surface, the TLS facts included.
  const save: SaveValue | undefined =
    context && object.immutable !== true
      ? async (key, plaintext) => {
          const out = await updateConfigData(context, "Secret", namespace, name, { [key]: plaintext });
          if (out.error) return out.error;
          readAgain(id);
          return undefined;
        }
      : undefined;
  // An ALERT and not an error state: the object loaded, so the type, the key
  // names and the count below are real and must stay on screen. What failed is
  // one sub-read, and replacing the pane with a card would throw away the facts
  // the reader does have — the same call `FailureAlert`'s own doc comment makes.
  const refusal =
    state.status === "error" ? (
      <FailureAlert title="This Secret's values could not be read" error={state.error} onRetry={state.retry} />
    ) : null;

  if (type === "kubernetes.io/tls") {
    return (
      <>
        {refusal}
        <TlsSection state={state} />
        <SecretDataSection id={id} state={state} save={save} cluster={context} />
      </>
    );
  }
  if (type === "kubernetes.io/dockerconfigjson" || type === "kubernetes.io/dockercfg") {
    return (
      <>
        {refusal}
        <DockerSection state={state} type={type} />
        <SecretDataSection id={id} state={state} save={save} cluster={context} />
      </>
    );
  }
  return (
    <>
      {refusal}
      {/* `getObject` blanks the VALUES and keeps the KEYS, so the count is a
          fact on every path — including a refused one. */}
      <GeneralSection object={object} keyCount={Object.keys(state.data).length} />
      <SecretDataSection id={id} state={state} save={save} cluster={context} />
    </>
  );
}
