import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { K8sObject, PodMetric, PodSummary } from "@srelens/core";

// `SecretDetailsBody` reads the real (base64) values via core's gated
// `getSecret` (`getObject` redacts Secret data) — mocked here so a test
// controls what "the cluster said" without one. A Secret has no
// `relatedPodSelector` match, so `podsForSelector`/`podMetrics` are mocked
// only so the composition test can render `GenericBody` without a live
// cluster call escaping the mock boundary. `importOriginal` keeps every
// formatter (`decodeBase64`, `dockerRegistries`, `formatBytes`, ...) intact.
const { getSecret, podsForSelector, podMetrics, updateConfigData, saveOrDownload, buildPkcs12 } = vi.hoisted(() => ({
  buildPkcs12: vi.fn(async (..._args: unknown[]): Promise<Uint8Array> => new Uint8Array([0x30, 0x82])),
  updateConfigData: vi.fn(async (..._args: unknown[]): Promise<{ ok?: boolean; error?: string }> => ({ ok: true })),
  saveOrDownload: vi.fn(async (_filename: string, _content: string | Uint8Array): Promise<void> => {}),
  getSecret: vi.fn(async (): Promise<{ data?: Record<string, string>; annotations?: Record<string, string>; yaml?: string; error?: string }> => ({ data: undefined })),
  podsForSelector: vi.fn(async (): Promise<{ pods?: PodSummary[]; error?: string }> => ({ pods: [] })),
  podMetrics: vi.fn(async (): Promise<{ metrics?: PodMetric[]; error?: string }> => ({ metrics: [] })),
}));

vi.mock("@srelens/core", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@srelens/core")>()),
  getSecret,
  podsForSelector,
  podMetrics,
  updateConfigData,
  buildPkcs12,
}));

vi.mock("../../lib/saveOrDownload", () => ({ saveOrDownload }));

// "prod" is the one protected cluster in these tests (#101).
vi.mock("../../lib/protection", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../lib/protection")>()),
  useProtection: (name: string | null | undefined) => (name === "prod" ? { name: "prod", workspace: "Default" } : null),
}));

import { GenericBody } from "./GenericBody";
import { detailFacts } from "./detailData";
import { defaultState } from "../../lib/tabs";
import { TabScope } from "../../lib/tabScope";
import * as store from "../../lib/tabsStore";
import { lockWorkspace, resetLock } from "../../shell/LockGate";
import { SecretAnnotationsSection, SecretDetailsBody, SecretDownloadMenu } from "./SecretBody";

// Obviously-fake fixture text — never anything that reads as a real
// credential, per the task's secrecy ruling.
const FIXTURE_VALUE = "fixture-only-not-a-real-secret";
const FIXTURE_B64 = btoa(FIXTURE_VALUE);

function secret(
  data: Record<string, string> = {},
  overrides: Partial<K8sObject> = {},
  metadata: NonNullable<K8sObject["metadata"]> = { name: "s-1", namespace: "default" },
): K8sObject {
  return { kind: "Secret", apiVersion: "v1", metadata, data, ...overrides } as K8sObject;
}

/** Scans the whole rendered document for a substring — text content, `title`,
 *  `aria-label`, `data-*`, everything, including markup a screen reader or a
 *  DOM inspector would see even while visually hidden. A boolean assertion
 *  rather than an element query, so a failure here never prints the secret
 *  text into the test output. */
function documentContains(value: string): boolean {
  return document.body.innerHTML.includes(value);
}

/** The one key's Reveal button, once the read has landed and it is live. */
async function revealable(): Promise<HTMLButtonElement> {
  let button: HTMLButtonElement | undefined;
  await waitFor(() => {
    button = screen.getByRole("button", { name: "Reveal" }) as HTMLButtonElement;
    expect(button.disabled).toBe(false);
  });
  return button!;
}

describe("SecretDetailsBody", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    getSecret.mockResolvedValue({ data: undefined });
    podsForSelector.mockResolvedValue({ pods: [] });
    podMetrics.mockResolvedValue({ metrics: [] });
  });

  describe("revealing the values (#1085)", () => {
    it("keeps a read value masked until Reveal, then shows it decoded, and hides it again on Hide", async () => {
      getSecret.mockResolvedValue({ data: { token: FIXTURE_B64 } });
      render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);

      await waitFor(() => expect(getSecret).toHaveBeenCalledWith("ctx", "default", "s-1"));
      const reveal = await revealable();
      // Read, but masked: OUT OF THE DOCUMENT, not merely out of sight — not
      // as text, not as a title/aria-label/data-* attribute.
      expect(documentContains(FIXTURE_VALUE)).toBe(false);
      expect(documentContains(FIXTURE_B64)).toBe(false);
      expect(screen.getByText("••••••••")).toBeDefined();

      await userEvent.click(reveal);
      expect(screen.getByText(FIXTURE_VALUE)).toBeDefined();

      await userEvent.click(screen.getByRole("button", { name: "Hide" }));
      expect(documentContains(FIXTURE_VALUE)).toBe(false);
    });

    it("never exposes the value through the toggle button's own accessible name", async () => {
      getSecret.mockResolvedValue({ data: { token: FIXTURE_B64 } });
      render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);
      await userEvent.click(await revealable());
      const toggle = screen.getByRole("button", { name: "Hide" });
      expect(toggle.getAttribute("title")).toBeNull();
      expect(toggle.getAttribute("aria-label")).toBeNull();
    });

    it("offers to copy a value only while it is revealed", async () => {
      getSecret.mockResolvedValue({ data: { token: FIXTURE_B64 } });
      render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);
      const reveal = await revealable();
      expect(screen.queryByRole("button", { name: "Copy token" })).toBeNull();

      await userEvent.click(reveal);
      const copy = screen.getByRole("button", { name: "Copy token" });
      // Named for the key, never for what it copies.
      expect(copy.outerHTML).not.toContain(FIXTURE_VALUE);

      await userEvent.click(screen.getByRole("button", { name: "Hide" }));
      expect(screen.queryByRole("button", { name: "Copy token" })).toBeNull();
    });

    it("falls back to the redacted (blank) keys while the fetch is still in flight", () => {
      getSecret.mockImplementation(() => new Promise(() => {}));
      render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);
      expect(screen.getByText("token")).toBeDefined();
      expect(screen.getByText("••••••••")).toBeDefined();
    });
  });

  describe("a general (Opaque) secret", () => {
    it("shows the Secret summary: type, key count, and immutable", async () => {
      render(<SecretDetailsBody object={secret({ token: "" }, { type: "Opaque", immutable: true })} context="ctx" />);
      await waitFor(() => expect(getSecret).toHaveBeenCalled());
      expect(screen.getByText("Secret summary")).toBeDefined();
      expect(screen.getByText("Opaque")).toBeDefined();
      expect(screen.getByText("1 key")).toBeDefined();
      expect(screen.getByText("Yes")).toBeDefined();
    });

    it("defaults type to Opaque and immutable to No when absent", async () => {
      render(<SecretDetailsBody object={secret({})} context="ctx" />);
      await waitFor(() => expect(getSecret).toHaveBeenCalled());
      expect(screen.getByText("Opaque")).toBeDefined();
      expect(screen.getByText("No")).toBeDefined();
    });

    it("shows an empty state for a secret with no data", async () => {
      render(<SecretDetailsBody object={secret({})} context="ctx" />);
      await waitFor(() => expect(getSecret).toHaveBeenCalled());
      expect(screen.getByText("Data (0 keys)")).toBeDefined();
      expect(screen.getByText("No data")).toBeDefined();
    });

    it("does not render TLS material or Docker registries sections", async () => {
      render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);
      await waitFor(() => expect(getSecret).toHaveBeenCalled());
      expect(screen.queryByText("TLS material")).toBeNull();
      expect(screen.queryByText("Docker registries")).toBeNull();
    });
  });

  describe("a kubernetes.io/tls secret", () => {
    const CERT =
      "-----BEGIN CERTIFICATE-----\nFAKE-NOT-A-REAL-CERTIFICATE\n-----END CERTIFICATE-----\n";
    const KEY = "-----BEGIN PRIVATE KEY-----\nFAKE-NOT-A-REAL-KEY\n-----END PRIVATE KEY-----\n";

    // A real, parseable self-signed certificate generated only for tests — the
    // same fixture core's k8sSecret.test.ts and classic's
    // ResourceOverview.test.tsx use, so every test suite that parses a
    // certificate agrees on what a real parse should produce. It resembles no
    // real certificate: CN=example.test, SANs example.test / www.example.test,
    // valid 2026-07-06 to 2036-07-03.
    const PARSEABLE_CERT = `-----BEGIN CERTIFICATE-----
MIIDOjCCAiKgAwIBAgIUJ5Pvy55tHmHDJGwzXMVWvbuxrNgwDQYJKoZIhvcNAQEL
BQAwFzEVMBMGA1UEAwwMZXhhbXBsZS50ZXN0MB4XDTI2MDcwNjExMjk1NVoXDTM2
MDcwMzExMjk1NVowFzEVMBMGA1UEAwwMZXhhbXBsZS50ZXN0MIIBIjANBgkqhkiG
9w0BAQEFAAOCAQ8AMIIBCgKCAQEAsxW6hu41Upb+m5zGfnZgkiOLniXXNhOc8oMh
hVBp5W/F9iynzPFB4F3CN+eehJuiXXXuEQgPQQj9R+Wq+bPT+RO8wzpBjCPXhz5L
vgGs44uqpPCboQuiWDXrfCYkTOlrwKHebCqTQ3aPRMaPi4bHsDwMviTp4a0DFU1V
HFsdWps4R+7LmLIpaStTM5umMjH/EO2FgjlBhXQEFOS4RvvXjhWA5dfb0Kp5ER4R
f1FvKBE3ZO5flnevQeLgr2vYObajX99455Q4/U012Idmeuex/d5eNUWEMzZkg9kQ
uSM/0ZpnHDTU8QvPLxtC/cJU5zGJ334fziLefAIil4v4ToW0PwIDAQABo34wfDAd
BgNVHQ4EFgQUlZtEgu9u/vSMZmJcMkdTqhVVbCIwHwYDVR0jBBgwFoAUlZtEgu9u
/vSMZmJcMkdTqhVVbCIwDwYDVR0TAQH/BAUwAwEB/zApBgNVHREEIjAgggxleGFt
cGxlLnRlc3SCEHd3dy5leGFtcGxlLnRlc3QwDQYJKoZIhvcNAQELBQADggEBAGk/
zzphT6tn4+qQx9//fycdK1m685ymSDVjOvWydPih8G289BdCPfbW8eUk9rjjBUeg
GY99BLpHoqosd3UXHNP2sYGggGY8n4AwRlQVf/jj0OzuVS6iKAC3VWXPmti9CRPg
GVGZGEY1b5Iv0U+ZK0cbRzsSR7AA7NUXhSQH462CBZIkRRMsEqXRWhnPnJwza/2I
buDGbLmV2hQQ7IybmoAi/QPUC9ZWk0LNWjFbZCkI/zn0wd1YXajmbLpRWGlN4u/7
/cCHDz43rY6WxrMF5pbByig/ZNhmEY+nkHXp+fhDWY8euAUqOZxmD+4R3/iOCgab
lUc3RsBva1V3RlPz+Jo=
-----END CERTIFICATE-----`;

    it("shows the certificate count, private key format, and encoded sizes", async () => {
      render(
        <SecretDetailsBody
          object={secret({ "tls.crt": btoa(CERT), "tls.key": btoa(KEY) }, { type: "kubernetes.io/tls" })}
          context="ctx"
        />,
      );
      await waitFor(() => expect(getSecret).toHaveBeenCalled());
      expect(screen.getByText("TLS material")).toBeDefined();
      expect(screen.getByText("kubernetes.io/tls")).toBeDefined();
      expect(screen.getByText("1 certificate")).toBeDefined();
      expect(screen.getByText("PKCS#8")).toBeDefined();
    });

    it("reports a missing certificate rather than a count of zero", async () => {
      render(
        <SecretDetailsBody object={secret({ "tls.key": btoa(KEY) }, { type: "kubernetes.io/tls" })} context="ctx" />,
      );
      await waitFor(() => expect(getSecret).toHaveBeenCalled());
      expect(screen.getByText("Missing tls.crt")).toBeDefined();
    });

    it("reports a missing private key", async () => {
      render(
        <SecretDetailsBody object={secret({ "tls.crt": btoa(CERT) }, { type: "kubernetes.io/tls" })} context="ctx" />,
      );
      await waitFor(() => expect(getSecret).toHaveBeenCalled());
      expect(screen.getByText("Missing")).toBeDefined();
    });

    it("still shows the Data section, with tls.crt and tls.key masked behind Reveal like any other key", async () => {
      render(
        <SecretDetailsBody
          object={secret({ "tls.crt": btoa(CERT), "tls.key": btoa(KEY) }, { type: "kubernetes.io/tls" })}
          context="ctx"
        />,
      );
      await waitFor(() => expect(getSecret).toHaveBeenCalled());
      expect(screen.getByText("tls.crt")).toBeDefined();
      expect(screen.getByText("tls.key")).toBeDefined();
      await waitFor(() => {
        const toggles = screen.getAllByRole("button", { name: "Reveal" }) as HTMLButtonElement[];
        expect(toggles).toHaveLength(2);
        for (const t of toggles) expect(t.disabled).toBe(false);
      });
      expect(screen.queryByRole("button", { name: "Hide" })).toBeNull();
      expect(documentContains("FAKE-NOT-A-REAL-KEY")).toBe(false);
    });

    describe("certificate facts (parsed via core's certificateRows)", () => {
      it("shows status, subject, issuer, serial, public key algorithm, validity, and SANs from the leaf certificate", async () => {
        render(
          <SecretDetailsBody
            object={secret(
              { "tls.crt": btoa(PARSEABLE_CERT), "tls.key": btoa(KEY) },
              { type: "kubernetes.io/tls" },
            )}
            context="ctx"
          />,
        );
        await waitFor(() => expect(getSecret).toHaveBeenCalled());
        // Subject, Issuer (equal, self-signed) and the per-certificate
        // table's Subject column all show "CN=example.test".
        await waitFor(() => expect(screen.getAllByText("CN=example.test")).toHaveLength(3));
        expect(screen.getByText("2793efcb9e6d1e61c3246c335cc556bdbbb1acd8")).toBeDefined();
        expect(screen.getByText("RSASSA-PKCS1-v1_5 2048-bit")).toBeDefined();
        expect(screen.getByText("example.test")).toBeDefined();
        expect(screen.getByText("www.example.test")).toBeDefined();
        // Both a "Certificate status" KV row and the per-certificate table's
        // own Status column show "Valid" for this fixture's validity window.
        expect(screen.getAllByText("Valid").length).toBeGreaterThanOrEqual(2);
      });

      it("renders the per-certificate table with role, subject, status, and size", async () => {
        render(
          <SecretDetailsBody
            object={secret(
              { "tls.crt": btoa(PARSEABLE_CERT), "tls.key": btoa(KEY) },
              { type: "kubernetes.io/tls" },
            )}
            context="ctx"
          />,
        );
        await waitFor(() => expect(getSecret).toHaveBeenCalled());
        await waitFor(() => expect(screen.getByText("Leaf")).toBeDefined());
        const table = screen.getByRole("table");
        expect(table).toBeDefined();
      });

      it("falls back to an Invalid status and no serial/issuer/SANs when the certificate fails to parse", async () => {
        render(
          <SecretDetailsBody
            object={secret({ "tls.crt": btoa(CERT), "tls.key": btoa(KEY) }, { type: "kubernetes.io/tls" })}
            context="ctx"
          />,
        );
        await waitFor(() => expect(getSecret).toHaveBeenCalled());
        // The "Certificate status" KV row and the per-certificate table's
        // Status column both show "Invalid".
        await waitFor(() => expect(screen.getAllByText("Invalid")).toHaveLength(2));
        // The "Subject" KV row and the table's Subject column both show it.
        expect(screen.getAllByText("Unable to parse certificate")).toHaveLength(2);
      });
    });
  });

  describe("a kubernetes.io/dockerconfigjson secret", () => {
    const DOCKER_CONFIG = JSON.stringify({
      auths: { "registry.example.test": { username: "robot", password: "fixture-only-not-real" } },
    });

    it("summarises registries without putting the password in the summary", async () => {
      render(
        <SecretDetailsBody
          object={secret(
            { ".dockerconfigjson": btoa(DOCKER_CONFIG) },
            { type: "kubernetes.io/dockerconfigjson" },
          )}
          context="ctx"
        />,
      );
      await waitFor(() => expect(getSecret).toHaveBeenCalled());
      expect(screen.getByText("Docker registries")).toBeDefined();
      expect(screen.getByText("registry.example.test")).toBeDefined();
      expect(screen.getByText("robot")).toBeDefined();
      expect(screen.getByText("Stored")).toBeDefined();
      // The table states a CATEGORY of credential. The password itself is in
      // the Data section below, with the rest of the config, and only there.
      expect(screen.getByRole("table").innerHTML).not.toContain("fixture-only-not-real");
    });

    it("shows an empty state when no valid registry credentials are found", async () => {
      render(
        <SecretDetailsBody
          object={secret({ ".dockerconfigjson": btoa("not json") }, { type: "kubernetes.io/dockerconfigjson" })}
          context="ctx"
        />,
      );
      await waitFor(() => expect(getSecret).toHaveBeenCalled());
      expect(screen.getByText("No valid registry credentials found")).toBeDefined();
    });
  });

  it("is a run of flat blocks, not a stack of cards", async () => {
    const { container } = render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);
    await waitFor(() => expect(getSecret).toHaveBeenCalled());
    const blocks = [...container.children];
    expect(blocks).toHaveLength(2);
    for (const block of blocks) expect(block.matches("section.section")).toBe(true);
    expect(container.querySelector(".card")).toBeNull();
  });

  describe("composition with GenericBody", () => {
    it("leaves the lead facts to the screen, and renders no Pods section", async () => {
      const s = secret({ token: "" }, {}, { name: "s-1", namespace: "default", creationTimestamp: "2026-08-20T00:00:00Z" });
      render(
        <GenericBody kind="Secret" object={s} context="ctx">
          <SecretDetailsBody object={s} context="ctx" />
        </GenericBody>,
      );
      await waitFor(() => expect(getSecret).toHaveBeenCalled());
      // The lead facts are the SCREEN's to draw, off the one derivation both
      // screens read; neither wrapper nor body states them again.
      expect(detailFacts({ kind: "Secret", object: s }).map((f) => f.label)).toContain("Created");
      expect(screen.queryByText("Created")).toBeNull();
      expect(screen.queryAllByRole("heading", { name: "Pods" })).toHaveLength(0);
      expect(podsForSelector).not.toHaveBeenCalled();
    });
  });
});

// `k8s.getSecret` is its own SENSITIVE_READ capability with its own timeout, so
// a consent refusal, a 403 scoped to `secrets`, and a timeout are all ordinary
// paths. The fixture below is the only one that can express what happens on
// them: `getObject` SUCCEEDED — so `object.data` carries the real KEY NAMES
// with every value blanked to `""` by `redact_secret_data` — while `getSecret`
// FAILED. Put real values in `object.data` (as the suites above do, for
// brevity) and the defect is unreachable, because the fallback then happens to
// hold the truth.
describe("when the values could not be read (getSecret refused, getObject's blanks are all there is)", () => {
  const REFUSED = "consent denied for k8s.getSecret";

  beforeEach(() => {
    vi.clearAllMocks();
    getSecret.mockResolvedValue({ error: REFUSED });
    podsForSelector.mockResolvedValue({ pods: [] });
    podMetrics.mockResolvedValue({ metrics: [] });
  });

  /** A Secret as `getObject` returns one: keys intact, every value blanked. */
  const blanked = (keys: string[], overrides: Partial<K8sObject> = {}) =>
    secret(Object.fromEntries(keys.map((k) => [k, ""])), overrides);

  it("says the values could not be read rather than leaving the reader to read the blanks as facts", async () => {
    render(<SecretDetailsBody object={blanked(["token"])} context="ctx" />);
    await waitFor(() => expect(screen.getByText("This Secret's values could not be read")).toBeDefined());
  });

  it("offers the refusal the cluster actually gave, folded away", async () => {
    render(<SecretDetailsBody object={blanked(["token"])} context="ctx" />);
    await waitFor(() => expect(screen.getByText("This Secret's values could not be read")).toBeDefined());
    expect(document.body.textContent).toContain(REFUSED);
  });

  it("withholds Reveal rather than offering a toggle onto an empty pre", async () => {
    render(<SecretDetailsBody object={blanked(["token"])} context="ctx" />);
    await waitFor(() => expect(screen.getByText("This Secret's values could not be read")).toBeDefined());
    const toggle = screen.getByRole("button", { name: "Reveal" });
    // Enabled, this button decodes `""` and shows an empty `<pre>`: a key the
    // reader may not read looks identical to a key whose value is empty.
    expect((toggle as HTMLButtonElement).disabled).toBe(true);
    await userEvent.click(toggle);
    expect(screen.getByText("••••••••")).toBeDefined();
  });

  it("still names every key it does know — the key names survived the redaction", async () => {
    render(<SecretDetailsBody object={blanked(["token", "ca.crt"])} context="ctx" />);
    await waitFor(() => expect(screen.getByText("This Secret's values could not be read")).toBeDefined());
    expect(screen.getByText("Data (2 keys)")).toBeDefined();
    expect(screen.getByText("token")).toBeDefined();
    expect(screen.getByText("ca.crt")).toBeDefined();
  });

  it("does not state a TLS Secret that has tls.crt and tls.key as Missing", async () => {
    render(
      <SecretDetailsBody
        object={blanked(["tls.crt", "tls.key"], { type: "kubernetes.io/tls" })}
        context="ctx"
      />,
    );
    await waitFor(() => expect(screen.getByText("This Secret's values could not be read")).toBeDefined());
    expect(screen.getByText("TLS material")).toBeDefined();
    // The Secret HAS both. Neither row may claim otherwise; the whole point is
    // that the pane does not know, and rows it cannot answer are omitted.
    expect(screen.queryByText("Missing tls.crt")).toBeNull();
    expect(screen.queryByText("Missing")).toBeNull();
    expect(screen.queryByText("Certificates")).toBeNull();
    expect(screen.queryByText("Private key")).toBeNull();
  });

  it("does not state a Docker Secret as 0 registries with no valid credentials", async () => {
    render(
      <SecretDetailsBody
        object={blanked([".dockerconfigjson"], { type: "kubernetes.io/dockerconfigjson" })}
        context="ctx"
      />,
    );
    await waitFor(() => expect(screen.getByText("This Secret's values could not be read")).toBeDefined());
    expect(screen.getByText("Docker registries")).toBeDefined();
    expect(screen.queryByText("0 registries")).toBeNull();
    expect(screen.queryByText("No valid registry credentials found")).toBeNull();
    expect(screen.queryByText("Registries")).toBeNull();
  });

  // The peek renders this body while the fetch is still in flight, so the gate
  // has to cover `loading` by exactly the same argument: the pane does not
  // know yet either.
  it("withholds the same assertions while the fetch is still in flight", () => {
    getSecret.mockImplementation(() => new Promise(() => {}));
    render(
      <SecretDetailsBody
        object={blanked(["tls.crt", "tls.key"], { type: "kubernetes.io/tls" })}
        context="ctx"
      />,
    );
    expect(screen.queryByText("Missing tls.crt")).toBeNull();
    expect(screen.queryByText("Missing")).toBeNull();
    // Both keys — tls.crt and tls.key.
    const toggles = screen.getAllByRole("button", { name: "Reveal" }) as HTMLButtonElement[];
    expect(toggles).toHaveLength(2);
    for (const t of toggles) expect(t.disabled).toBe(true);
    // ...and does not say the read FAILED, because it has not.
    expect(screen.queryByText("This Secret's values could not be read")).toBeNull();
  });

  it("also reads a rejected promise as a failure, not as an empty Secret", async () => {
    getSecret.mockRejectedValue(new Error(REFUSED));
    render(<SecretDetailsBody object={blanked(["token"])} context="ctx" />);
    await waitFor(() => expect(screen.getByText("This Secret's values could not be read")).toBeDefined());
  });

  it("reads the values again on Retry, and shows them once they land", async () => {
    render(<SecretDetailsBody object={blanked(["token"])} context="ctx" />);
    const retry = await screen.findByRole("button", { name: "Retry" });

    getSecret.mockResolvedValue({ data: { token: FIXTURE_B64 } });
    await userEvent.click(retry);
    await userEvent.click(await revealable());
    expect(screen.getByText(FIXTURE_VALUE)).toBeDefined();
    expect(getSecret).toHaveBeenCalledTimes(2);
    expect(screen.queryByText("This Secret's values could not be read")).toBeNull();
  });

  it("says it is reading on one line, not a page's worth of waiting", () => {
    getSecret.mockImplementation(() => new Promise(() => {}));
    render(
      <SecretDetailsBody
        object={blanked(["tls.crt", "tls.key"], { type: "kubernetes.io/tls" })}
        context="ctx"
      />,
    );
    expect(screen.getByRole("status").getAttribute("aria-label")).toBe("Reading this Secret's certificate and private key");
    expect(document.body.innerHTML).not.toContain("py-16");
  });
});

describe("a Secret's annotations (#1085)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("makes one k8s.getSecret read for the body and the annotations drawn beside it", async () => {
    getSecret.mockResolvedValue({ data: { token: FIXTURE_B64 }, annotations: { note: "annotation-fixture" } });
    render(
      <>
        <SecretDetailsBody object={secret({ token: "" })} context="ctx" />
        <SecretAnnotationsSection context="ctx" namespace="default" name="s-1" blanked={{ note: "" }} />
      </>,
    );
    await revealable();
    await waitFor(() => expect(document.body.textContent).toContain("annotation-fixture"));
    expect(getSecret).toHaveBeenCalledTimes(1);
  });

  it("recovers the annotations too when the body's Retry succeeds, on one more read", async () => {
    getSecret.mockResolvedValue({ error: "consent denied for k8s.getSecret" });
    render(
      <>
        <SecretDetailsBody object={secret({ token: "" })} context="ctx" />
        <SecretAnnotationsSection context="ctx" namespace="default" name="s-1" blanked={{ note: "" }} />
      </>,
    );
    const retry = await screen.findByRole("button", { name: "Retry" });
    expect(screen.queryByText("annotation-fixture")).toBeNull();

    getSecret.mockResolvedValue({ data: { token: FIXTURE_B64 }, annotations: { note: "annotation-fixture" } });
    await userEvent.click(retry);
    await revealable();
    await waitFor(() => expect(document.body.textContent).toContain("annotation-fixture"));
    expect(getSecret).toHaveBeenCalledTimes(2);
  });

  it("draws nothing for a Secret with no annotations", () => {
    getSecret.mockResolvedValue({ data: {}, annotations: {} });
    const { container } = render(
      <SecretAnnotationsSection context="ctx" namespace="default" name="s-1" blanked={{}} />,
    );
    expect(container.innerHTML).toBe("");
  });
});

describe("a shown value", () => {
  it("sits in the content's own ink, at the size of a value (#1001)", async () => {
    getSecret.mockResolvedValue({ data: { token: FIXTURE_B64 } });
    render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);
    await userEvent.click(await revealable());
    const value = screen.getByText(FIXTURE_VALUE);
    expect(value.tagName).toBe("PRE");
    expect(value.className).toContain("text-ink");
    expect(value.className).toContain("text-[0.75rem]");
    expect(value.className).not.toContain("text-muted");
  });
});

describe("editing a revealed value in place (#1128)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    getSecret.mockResolvedValue({ data: { token: FIXTURE_B64 } });
    updateConfigData.mockResolvedValue({ ok: true });
  });

  async function openEditor(): Promise<HTMLTextAreaElement> {
    await userEvent.click(await revealable());
    await userEvent.click(screen.getByRole("button", { name: "Edit token" }));
    return screen.getByRole("textbox", { name: "Value for token" }) as HTMLTextAreaElement;
  }

  it("offers Edit only while a value is revealed", async () => {
    render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);
    const reveal = await revealable();
    expect(screen.queryByRole("button", { name: "Edit token" })).toBeNull();
    await userEvent.click(reveal);
    expect(screen.getByRole("button", { name: "Edit token" })).toBeDefined();
  });

  it("saves the edited plaintext for that key alone, then reads the values again", async () => {
    render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);
    const box = await openEditor();
    expect(box.value).toBe(FIXTURE_VALUE);
    await userEvent.clear(box);
    await userEvent.type(box, "edited-fixture");
    const reads = getSecret.mock.calls.length;
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(updateConfigData).toHaveBeenCalledWith("ctx", "Secret", "default", "s-1", { token: "edited-fixture" });
    await waitFor(() => expect(getSecret.mock.calls.length).toBeGreaterThan(reads));
    await waitFor(() => expect(screen.queryByRole("textbox", { name: "Value for token" })).toBeNull());
  });

  it("keeps the editor open with the cluster's reason when the save is refused", async () => {
    updateConfigData.mockResolvedValue({ error: 'secrets "s-1" is forbidden' });
    render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);
    await userEvent.type(await openEditor(), "x");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.getByText(/forbidden/)).toBeDefined());
    expect(screen.getByRole("textbox", { name: "Value for token" })).toBeDefined();
  });

  it("discards the edit on Cancel without writing", async () => {
    render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);
    await userEvent.type(await openEditor(), "x");
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(updateConfigData).not.toHaveBeenCalled();
    expect(screen.getByText(FIXTURE_VALUE)).toBeDefined();
  });

  it("keeps a leading byte-order mark, so an unchanged save writes the same bytes back", async () => {
    getSecret.mockResolvedValue({ data: { token: btoa("\xEF\xBB\xBFfixture") } });
    render(<SecretDetailsBody object={secret({ token: "" })} context="ctx" />);
    await openEditor();
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(updateConfigData).toHaveBeenCalledWith("ctx", "Secret", "default", "s-1", { token: "\uFEFFfixture" });
  });

  it("asks for the cluster name before saving on a protected cluster", async () => {
    render(<SecretDetailsBody object={secret({ token: "" })} context="prod" />);
    await userEvent.type(await openEditor(), "x");
    const save = screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    await userEvent.type(screen.getByRole("textbox", { name: "Type prod to confirm" }), "prod");
    expect(save.disabled).toBe(false);
    await userEvent.click(save);
    expect(updateConfigData).toHaveBeenCalledWith("prod", "Secret", "default", "s-1", { token: FIXTURE_VALUE + "x" });
  });

  it("does not offer Edit for a value that is not plain text, which a text save would corrupt", async () => {
    getSecret.mockResolvedValue({ data: { blob: btoa("\xff\xfe\x00\x81") } });
    render(<SecretDetailsBody object={secret({ blob: "" })} context="ctx" />);
    await userEvent.click(await revealable());
    expect(screen.queryByRole("button", { name: "Edit blob" })).toBeNull();
  });

  it("does not offer Edit for a value with carriage returns, which a textarea would rewrite", async () => {
    getSecret.mockResolvedValue({ data: { blob: btoa("line-1\r\nline-2") } });
    render(<SecretDetailsBody object={secret({ blob: "" })} context="ctx" />);
    await userEvent.click(await revealable());
    expect(screen.queryByRole("button", { name: "Edit blob" })).toBeNull();
  });

  it("does not offer Edit on an immutable Secret", async () => {
    render(<SecretDetailsBody object={secret({ token: "" }, { immutable: true })} context="ctx" />);
    await userEvent.click(await revealable());
    expect(screen.queryByRole("button", { name: "Edit token" })).toBeNull();
  });
});

describe("downloading a TLS Secret's certificate (#1128)", () => {
  const DER = "fixture-der-bytes-not-a-certificate";
  const CRT = `-----BEGIN CERTIFICATE-----\n${btoa(DER)}\n-----END CERTIFICATE-----\n`;
  const KEY = "-----BEGIN PRIVATE KEY-----\nFAKE-NOT-A-REAL-KEY\n-----END PRIVATE KEY-----\n";
  const tls = () => secret({ "tls.crt": "", "tls.key": "" }, { type: "kubernetes.io/tls" });

  beforeEach(() => {
    vi.clearAllMocks();
    getSecret.mockResolvedValue({ data: { "tls.crt": btoa(CRT), "tls.key": btoa(KEY) } });
  });

  /** Open the header's Download menu, then pick one of its formats. */
  async function download(name: string): Promise<void> {
    const trigger = await screen.findByRole("button", { name: "Download" });
    await waitFor(() => expect(trigger.hasAttribute("disabled")).toBe(false));
    await userEvent.click(trigger);
    await userEvent.click(await screen.findByRole("button", { name }));
  }

  it("saves the certificate chain as .crt", async () => {
    render(<SecretDownloadMenu object={tls()} context="ctx" />);
    await download("Download certificate (.crt)");
    expect(saveOrDownload).toHaveBeenCalledWith("s-1.crt", CRT);
  });

  it("saves the private key as .key", async () => {
    render(<SecretDownloadMenu object={tls()} context="ctx" />);
    await download("Download private key (.key)");
    expect(saveOrDownload).toHaveBeenCalledWith("s-1.key", KEY);
  });

  it("saves certificate and key together as one .pem bundle", async () => {
    render(<SecretDownloadMenu object={tls()} context="ctx" />);
    await download("Download bundle (.pem)");
    expect(saveOrDownload).toHaveBeenCalledWith("s-1.pem", CRT + KEY);
  });

  it("saves the leaf certificate as binary DER", async () => {
    render(<SecretDownloadMenu object={tls()} context="ctx" />);
    await download("Download certificate (.der)");
    const [filename, bytes] = saveOrDownload.mock.calls[0]!;
    expect(filename).toBe("s-1.der");
    expect(bytes).toBeInstanceOf(Uint8Array);
    expect(new TextDecoder().decode(bytes as Uint8Array)).toBe(DER);
  });

  it("asks for a passphrase, then saves the chain and key as one .pfx", async () => {
    render(<SecretDownloadMenu object={tls()} context="ctx" />);
    await download("Download certificate and key (.pfx)");
    const save = screen.getByRole("button", { name: "Save .pfx" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    const field = screen.getByLabelText("Passphrase for the .pfx") as HTMLInputElement;
    // Typed, not shown.
    expect(field.type).toBe("password");
    await userEvent.type(field, "fixture-pass");
    await userEvent.click(save);
    expect(buildPkcs12).toHaveBeenCalledWith(CRT, KEY, "fixture-pass");
    await waitFor(() => expect(saveOrDownload).toHaveBeenCalledWith("s-1.pfx", new Uint8Array([0x30, 0x82])));
    await waitFor(() => expect(screen.queryByLabelText("Passphrase for the .pfx")).toBeNull());
  });

  it("says why when the .pfx cannot be built, and saves nothing", async () => {
    buildPkcs12.mockRejectedValueOnce(new Error("The private key is encrypted, so it cannot be packed into a .pfx"));
    render(<SecretDownloadMenu object={tls()} context="ctx" />);
    await download("Download certificate and key (.pfx)");
    await userEvent.type(screen.getByLabelText("Passphrase for the .pfx"), "fixture-pass");
    await userEvent.click(screen.getByRole("button", { name: "Save .pfx" }));
    await waitFor(() => expect(screen.getByText(/private key is encrypted/)).toBeDefined());
    expect(saveOrDownload).not.toHaveBeenCalled();
  });

  it("says why when a download could not be saved", async () => {
    saveOrDownload.mockRejectedValueOnce(new Error("disk full"));
    render(<SecretDownloadMenu object={tls()} context="ctx" />);
    await download("Download certificate (.crt)");
    await waitFor(() => expect(screen.getByText(/disk full/)).toBeDefined());
  });

  it("lets no superseded read, landing late, take the place of a newer one", async () => {
    const pem = (body: string) => `-----BEGIN CERTIFICATE-----\n${btoa(body)}\n-----END CERTIFICATE-----\n`;
    const answer = (body: string) => ({ data: { "tls.crt": btoa(pem(body)) } });
    getSecret.mockResolvedValue(answer("first"));
    const view = (overview: boolean) => (
      <>
        <SecretDownloadMenu object={tls()} context="ctx" />
        {overview && <SecretDetailsBody object={tls()} context="ctx" />}
      </>
    );
    const { rerender } = render(view(false));
    const trigger = await screen.findByRole("button", { name: "Download" });
    await waitFor(() => expect(trigger.hasAttribute("disabled")).toBe(false));
    // Overview opens and its read hangs; it is closed and opened again, and
    // the second read answers first, with the rotated certificate.
    let late!: (r: ReturnType<typeof answer>) => void;
    getSecret.mockImplementationOnce(() => new Promise((resolve) => (late = resolve)));
    rerender(view(true));
    await waitFor(() => expect(getSecret).toHaveBeenCalledTimes(2));
    rerender(view(false));
    getSecret.mockResolvedValueOnce(answer("rotated"));
    rerender(view(true));
    await waitFor(() => expect(getSecret).toHaveBeenCalledTimes(3));
    late(answer("stale"));
    await new Promise((r) => setTimeout(r, 0));
    await download("Download certificate (.crt)");
    expect(saveOrDownload).toHaveBeenCalledWith("s-1.crt", pem("rotated"));
  });

  it("keeps the menu shut while the values are not on hand", () => {
    getSecret.mockImplementation(() => new Promise(() => {}));
    render(<SecretDownloadMenu object={tls()} context="ctx" />);
    expect(screen.getByRole("button", { name: "Download" }).hasAttribute("disabled")).toBe(true);
  });

  it("draws no Download for a Secret that is not TLS", () => {
    const { container } = render(<SecretDownloadMenu object={secret({ token: "" })} context="ctx" />);
    expect(container.innerHTML).toBe("");
  });

  it("moves the formats off the Overview body and into the header menu", async () => {
    render(<SecretDetailsBody object={tls()} context="ctx" />);
    await screen.findByText("PKCS#8");
    expect(screen.queryByRole("button", { name: /^Download/ })).toBeNull();
  });
});

/** The lock screen replaces the tabs, so a lock unmounts the pane (#367). */
describe("an edited value behind the lock screen", () => {
  let tab: string;
  beforeEach(() => {
    vi.clearAllMocks();
    resetLock();
    getSecret.mockResolvedValue({ data: { token: FIXTURE_B64 } });
    updateConfigData.mockResolvedValue({ ok: true });
    store.setState(defaultState([]));
    store.openTab("/k/secrets");
    tab = store.currentWorkspace().activeId;
  });
  afterEach(resetLock);

  const mount = (name = "s-1", context = "ctx") =>
    render(
      <TabScope.Provider value={tab}>
        <SecretDetailsBody object={secret({ token: "" }, {}, { name, namespace: "default" })} context={context} />
      </TabScope.Provider>,
    );
  const box = () => screen.queryByRole("textbox", { name: "Value for token" }) as HTMLTextAreaElement | null;
  async function edited(context = "ctx") {
    const view = mount("s-1", context);
    await userEvent.click(await revealable());
    await userEvent.click(screen.getByRole("button", { name: "Edit token" }));
    await userEvent.type(box()!, "-edited");
    return view;
  }
  function lock(view: { unmount(): void }) {
    lockWorkspace();
    view.unmount();
    resetLock();
  }

  it("is still being edited after the unlock", async () => {
    lock(await edited());
    mount();
    await waitFor(() => expect(box()?.value).toBe(`${FIXTURE_VALUE}-edited`));
    expect(screen.queryByText(/changed in the cluster/i)).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(updateConfigData).toHaveBeenCalledWith("ctx", "Secret", "default", "s-1", { token: `${FIXTURE_VALUE}-edited` });
  });

  it("says so when the value changed in the cluster meanwhile", async () => {
    lock(await edited());
    getSecret.mockResolvedValue({ data: { token: btoa("fixture-rotated") } });
    mount();
    expect(await screen.findByText(/changed in the cluster/i)).toBeTruthy();
    expect(box()?.value).toBe(`${FIXTURE_VALUE}-edited`);
    expect(documentContains("fixture-rotated")).toBe(false);
  });

  /** Save pressed, and the cluster yet to answer. */
  async function saving() {
    const view = await edited();
    let answer!: (out: { ok: boolean; error?: string }) => void;
    updateConfigData.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    const land = async () => {
      getSecret.mockResolvedValue({ data: { token: btoa(`${FIXTURE_VALUE}-edited`) } });
      await act(async () => answer({ ok: true }));
    };
    const refuse = () => act(async () => answer({ ok: false, error: "secrets is forbidden" }));
    return { view, land, refuse };
  }

  it("does not come back once its save finished behind the lock", async () => {
    const { view, land } = await saving();
    lock(view);
    await land();
    mount();
    await revealable();
    expect(box()).toBeNull();
    expect(documentContains(FIXTURE_VALUE)).toBe(false);
  });

  it("closes when its save finishes after the unlock", async () => {
    const { view, land } = await saving();
    lock(view);
    mount();
    await waitFor(() => expect(box()).not.toBeNull());
    await land();
    await waitFor(() => expect(box()).toBeNull());
  });

  it("keeps what was typed after the unlock when the earlier save finishes", async () => {
    const { view, land } = await saving();
    lock(view);
    mount();
    await waitFor(() => expect(box()).not.toBeNull());
    await userEvent.type(box()!, "-more");
    await land();
    expect(await screen.findByText(/changed in the cluster/i)).toBeTruthy();
    expect(box()?.value).toBe(`${FIXTURE_VALUE}-edited-more`);
  });

  it("says why a save failed behind the lock", async () => {
    const { view, refuse } = await saving();
    lock(view);
    await refuse();
    mount();
    expect(await screen.findByText("Could not save token")).toBeTruthy();
    expect(box()?.value).toBe(`${FIXTURE_VALUE}-edited`);
  });

  it("says why a save failed after the unlock, over what was typed since", async () => {
    const { view, refuse } = await saving();
    lock(view);
    mount();
    await waitFor(() => expect(box()).not.toBeNull());
    await userEvent.type(box()!, "-more");
    await refuse();
    expect(await screen.findByText("Could not save token")).toBeTruthy();
    expect(box()?.value).toBe(`${FIXTURE_VALUE}-edited-more`);
  });

  it.each(["behind the second lock", "after the second unlock"])("says why a save failed %s, over what was typed between", async (when) => {
    const { view, refuse } = await saving();
    lock(view);
    const again = mount();
    await waitFor(() => expect(box()).not.toBeNull());
    await userEvent.type(box()!, "-more");
    lock(again);
    if (when === "behind the second lock") await refuse();
    mount();
    await waitFor(() => expect(box()).not.toBeNull());
    if (when === "after the second unlock") await refuse();
    expect(await screen.findByText("Could not save token")).toBeTruthy();
    expect(box()?.value).toBe(`${FIXTURE_VALUE}-edited-more`);
  });

  it("still says why a save failed when the lock came after the answer", async () => {
    const { view, refuse } = await saving();
    await refuse();
    expect(await screen.findByText("Could not save token")).toBeTruthy();
    lock(view);
    mount();
    expect(await screen.findByText("Could not save token")).toBeTruthy();
  });

  it("does not blame an edit started later for the earlier save", async () => {
    const { view, refuse } = await saving();
    lock(view);
    mount();
    await waitFor(() => expect(box()).not.toBeNull());
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await userEvent.click(screen.getByRole("button", { name: "Edit token" }));
    await refuse();
    expect(box()).not.toBeNull();
    expect(screen.queryByText("Could not save token")).toBeNull();
  });

  it("stays open when typing happens to reach the cluster's value", async () => {
    lock(await edited());
    getSecret.mockResolvedValue({ data: { token: btoa(`${FIXTURE_VALUE}-edite`) } });
    mount();
    expect(await screen.findByText(/changed in the cluster/i)).toBeTruthy();
    await userEvent.type(box()!, "{Backspace}");
    expect(box()?.value).toBe(`${FIXTURE_VALUE}-edite`);
    // Saving would replace it with itself.
    expect(screen.queryByText(/changed in the cluster/i)).toBeNull();
    await userEvent.type(box()!, "!");
    expect(box()?.value).toBe(`${FIXTURE_VALUE}-edite!`);
  });

  it("does not turn up on another Secret with the same key", async () => {
    lock(await edited());
    mount("s-2");
    await revealable();
    expect(box()).toBeNull();
    expect(documentContains(FIXTURE_VALUE)).toBe(false);
  });

  it("masks a value that was only revealed", async () => {
    const view = mount();
    await userEvent.click(await revealable());
    lock(view);
    mount();
    await revealable();
    expect(documentContains(FIXTURE_VALUE)).toBe(false);
  });

  it("is dropped when the pane is closed instead", async () => {
    (await edited()).unmount();
    mount();
    await revealable();
    expect(box()).toBeNull();
  });

  it("asks for a protected cluster's name again", async () => {
    const view = await edited("prod");
    await userEvent.type(screen.getByRole("textbox", { name: "Type prod to confirm" }), "prod");
    lock(view);
    mount("s-1", "prod");
    await waitFor(() => expect(box()?.value).toBe(`${FIXTURE_VALUE}-edited`));
    expect(screen.getByRole("button", { name: "Save" })).toHaveProperty("disabled", true);
  });
});
