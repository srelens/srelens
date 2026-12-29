import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

/**
 * **The store is stubbed, and so are the three calls that read or change helm's
 * own repository list.** `helmArgv` stays real, because the
 * argv it builds is what the cluster will actually be told to do, and a test
 * that stubbed it would assert the dialog calls a stub. `helmStatus` stays real
 * for the same reason the rest of this migration keeps it real: the word in
 * rollback's hint is core's, not this file's.
 */
const store = vi.hoisted(() => ({ startHelmOperation: vi.fn() }));
vi.mock("../../lib/helmOps", async (orig) => ({
  ...(await orig<typeof import("../../lib/helmOps")>()),
  startHelmOperation: store.startHelmOperation,
}));

const helm = vi.hoisted(() => ({ helmSearchRepo: vi.fn(), helmRepoAdd: vi.fn(), helmRepoUpdate: vi.fn(), isTauri: vi.fn(() => false) }));
vi.mock("@srelens/core", async (orig) => ({ ...(await orig<typeof import("@srelens/core")>()), ...helm }));

import type { ClusterContext, HelmRevision } from "@srelens/core";
import { TabScope } from "../../lib/tabScope";
import * as tabs from "../../lib/tabsStore";
import { lockWorkspace, resetLock } from "../../shell/LockGate";
import { HelmOpDialog, helmArgv, helmCommand, releaseNameError } from "./HelmOpDialog";
import { resetContexts, setContexts } from "../../lib/clusters";
import { defaultState } from "../../lib/tabs";
import { getState, setState, setWorkspaceProtected } from "../../lib/tabsStore";

// jsdom has neither, and the chart picker's popover wants both.
HTMLElement.prototype.scrollIntoView ??= () => {};
if (!("ResizeObserver" in globalThis)) {
  (globalThis as unknown as { ResizeObserver: unknown }).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
}

const CONTEXT = "prod-eu";
const NAMESPACE = "checkout";
const RELEASE = "checkout-api";
const CHART = "bitnami/nginx";

/**
 * A release that has been upgraded twice and whose latest revision failed —
 * the shape a reader is actually in when they reach for rollback.
 */
const HISTORY: HelmRevision[] = [
  { revision: 1, status: "superseded", updated: "2026-08-01", chartVersion: "18.0.0", description: "Install complete" },
  { revision: 2, status: "superseded", updated: "2026-08-10", chartVersion: "18.1.0", description: "Upgrade complete" },
  { revision: 3, status: "deployed", updated: "2026-08-20", chartVersion: "18.2.0", description: "Upgrade complete" },
  { revision: 4, status: "failed", updated: "2026-08-24", chartVersion: "18.3.0", description: "Upgrade failed" },
];

beforeEach(() => {
  vi.clearAllMocks();
  store.startHelmOperation.mockResolvedValue(1);
  helm.helmSearchRepo.mockResolvedValue({ entries: [] });
  helm.helmRepoAdd.mockResolvedValue({ output: "" });
  helm.helmRepoUpdate.mockResolvedValue({ output: "" });
});

/** The command the dialog is showing, exactly as the reader reads it. */
function shown(): string {
  const node = document.querySelector(".copy-command-text");
  return node?.textContent ?? "";
}

function open(props: Partial<Parameters<typeof HelmOpDialog>[0]> = {}) {
  const onClose = vi.fn();
  render(
    <HelmOpDialog
      kind="install"
      context={CONTEXT}
      namespace={NAMESPACE}
      release={RELEASE}
      chart={CHART}
      onClose={onClose}
      {...props}
    />,
  );
  return onClose;
}

function button(name: string): HTMLButtonElement {
  return screen.getByRole("button", { name }) as HTMLButtonElement;
}

function field(label: string): HTMLElement {
  return screen.getByLabelText(label) as HTMLElement;
}

function hintedField(label: string): HTMLElement {
  return screen.getByLabelText(label) as HTMLElement;
}

describe("HelmOpDialog — §A.5's frame", () => {
  it("installs in a 620px dialog titled for the operation, with §A.5's fields", async () => {
    open();
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(`Install ${RELEASE}`)).toBeTruthy();
    expect((dialog as HTMLElement).style.maxWidth).toBe("620px");
    expect(field("Chart")).toBeTruthy();
    const chartVersion = field("Chart version");
    const chartVersionHint = screen.getByText("Leave empty to use the latest chart version.");
    expect(chartVersion.getAttribute("aria-describedby")).toBe(chartVersionHint.id);
    expect(screen.getByRole("tablist", { name: "Panel" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "Values" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "Rendered diff" })).toBeTruthy();
    expect(screen.getByRole("switch", { name: "atomic" })).toBeTruthy();
    expect(screen.getByRole("switch", { name: "wait" })).toBeTruthy();
    expect(screen.getByText("Equivalent command")).toBeTruthy();
    expect(button("Cancel")).toBeTruthy();
    expect(button("Install")).toBeTruthy();
  });

  it("titles and names each of the other three the way §A.5 writes them", async () => {
    open({ kind: "upgrade" });
    expect(await screen.findByText(`Upgrade ${RELEASE}`)).toBeTruthy();
    expect(button("Upgrade")).toBeTruthy();
  });

  it("names rollback's button for the revision it will land on", async () => {
    open({ kind: "rollback", history: HISTORY, revision: 4 });
    expect(await screen.findByText(`Roll back ${RELEASE}`)).toBeTruthy();
    expect(button("Roll back to 3")).toBeTruthy();
    // §A.5 gives rollback no chart fields and no panel.
    expect(screen.queryByLabelText("Chart")).toBeNull();
    expect(screen.queryByRole("tablist", { name: "Panel" })).toBeNull();
  });

  it("draws uninstall's own button as the destructive one", async () => {
    open({ kind: "uninstall" });
    expect(await screen.findByText(`Uninstall ${RELEASE}`)).toBeTruthy();
    expect(button("Uninstall").dataset.variant).toBe("danger");
  });

  it("closes on Cancel without starting anything", async () => {
    const onClose = open();
    await userEvent.click(button("Cancel"));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(store.startHelmOperation).not.toHaveBeenCalled();
  });
});

describe("HelmOpDialog — the equivalent command", () => {
  it("reads the argv helm will be given, for each of the four", () => {
    // `--create-namespace` on install, the way classic's dialog has always
    // sent it: a first install into a namespace that does not exist yet is the
    // ordinary case, and helm's own default is to fail it.
    expect(helmCommand({ kind: "install", release: RELEASE, namespace: NAMESPACE, chart: CHART, chartVersion: "", revision: null, atomic: false, wait: false, reuseValues: false })).toBe(
      `helm install ${RELEASE} ${CHART} --namespace ${NAMESPACE} --create-namespace`,
    );
    expect(helmCommand({ kind: "upgrade", release: RELEASE, namespace: NAMESPACE, chart: CHART, chartVersion: "18.3.0", revision: null, atomic: true, wait: true, reuseValues: false })).toBe(
      `helm upgrade ${RELEASE} ${CHART} --namespace ${NAMESPACE} --version 18.3.0 --atomic --wait`,
    );
    // `--reuse-values` is upgrade's alone, and it rides WITH a values body
    // rather than instead of one: helm merges `--values` over what it reused,
    // so an override the reader types lands on top of the release's values.
    expect(helmCommand({ kind: "upgrade", release: RELEASE, namespace: NAMESPACE, chart: CHART, chartVersion: "", revision: null, atomic: false, wait: false, reuseValues: true })).toBe(
      `helm upgrade ${RELEASE} ${CHART} --namespace ${NAMESPACE} --reuse-values`,
    );
    expect(helmCommand({ kind: "rollback", release: RELEASE, namespace: NAMESPACE, chart: "", chartVersion: "", revision: 3, atomic: false, wait: false, reuseValues: false })).toBe(
      `helm rollback ${RELEASE} 3 --namespace ${NAMESPACE}`,
    );
    expect(helmCommand({ kind: "uninstall", release: RELEASE, namespace: NAMESPACE, chart: "", chartVersion: "", revision: null, atomic: false, wait: false, reuseValues: false })).toBe(
      `helm uninstall ${RELEASE} --namespace ${NAMESPACE}`,
    );
  });

  it("follows the fields as they change", async () => {
    open({ kind: "upgrade" });
    await screen.findByRole("dialog");
    expect(shown()).toBe(`helm upgrade ${RELEASE} ${CHART} --namespace ${NAMESPACE}`);
    await userEvent.type(field("Chart version"), "18.3.0");
    expect(shown()).toContain("--version 18.3.0");
    await userEvent.click(screen.getByRole("switch", { name: "atomic" }));
    expect(shown()).toBe(
      `helm upgrade ${RELEASE} ${CHART} --namespace ${NAMESPACE} --version 18.3.0 --atomic`,
    );
    await userEvent.clear(field("Chart version"));
    expect(shown()).toBe(`helm upgrade ${RELEASE} ${CHART} --namespace ${NAMESPACE} --atomic`);
  });

  it("quotes a value a shell would otherwise split, and still submits it as one argument", async () => {
    const onClose = open({ chart: "./charts/my chart" });
    await screen.findByRole("dialog");
    expect(shown()).toBe(
      `helm install ${RELEASE} './charts/my chart' --namespace ${NAMESPACE} --create-namespace`,
    );
    await userEvent.click(button("Install"));
    await waitFor(() => expect(store.startHelmOperation).toHaveBeenCalled());
    expect(store.startHelmOperation.mock.calls[0][0].args).toEqual([
      "install",
      RELEASE,
      "./charts/my chart",
      "--namespace",
      NAMESPACE,
      "--create-namespace",
    ]);
    expect(onClose).toHaveBeenCalled();
  });

  it("escapes an apostrophe rather than closing the quote it opened", async () => {
    // The wrapping half of `quoted` is not the whole of it. Left unescaped,
    // the displayed line reads `'./charts/dev's chart'`, which a shell splices
    // into `./charts/devs chart` — no error, and a DIFFERENT path than the one
    // srelens ran. That silent divergence is exactly what showing the command
    // is for.
    open({ chart: "./charts/dev's chart" });
    await screen.findByRole("dialog");
    expect(shown()).toBe(
      `helm install ${RELEASE} './charts/dev'\\''s chart' --namespace ${NAMESPACE} --create-namespace`,
    );
    await userEvent.click(button("Install"));
    await waitFor(() => expect(store.startHelmOperation).toHaveBeenCalled());
    // The argv is unquoted either way: quoting is a fact about shells, and
    // nothing between here and helm is one.
    expect(store.startHelmOperation.mock.calls[0][0].args[2]).toBe("./charts/dev's chart");
  });

  it("submits exactly the argv it displayed", async () => {
    open({ kind: "upgrade" });
    await screen.findByRole("dialog");
    await userEvent.type(field("Chart version"), "18.3.0");
    await userEvent.click(screen.getByRole("switch", { name: "wait" }));
    const displayed = shown();
    await userEvent.click(button("Upgrade"));
    await waitFor(() => expect(store.startHelmOperation).toHaveBeenCalled());
    const { args } = store.startHelmOperation.mock.calls[0][0];
    expect(["helm", ...args].join(" ")).toBe(displayed);
  });
});

describe("HelmOpDialog — the values note", () => {
  /**
   * **The defect this block exists for.** The backend appends `--values
   * <path>` itself once a values body is sent — `helmArgv`'s own note says so
   * — so the printed line is not what actually runs whenever the Values panel
   * carries a body. A reader who copies the printed line and runs it gets an
   * upgrade with no values at all, which is destructive on its own: helm's
   * default for `helm upgrade <rel> <chart>` with no values flag discards the
   * release's values and applies the chart's defaults.
   */
  it("says the values are sent separately when the panel carries a body", async () => {
    open({ kind: "upgrade", values: "replicaCount: 12" });
    await screen.findByRole("dialog");
    expect(screen.getByText(/temporary file/i)).toBeTruthy();
    expect(screen.getByText(/--values/)).toBeTruthy();
  });

  it("says nothing about values when the panel is empty", async () => {
    open({ kind: "upgrade" });
    await screen.findByRole("dialog");
    expect(screen.queryByText(/temporary file/i)).toBeNull();
  });

  it("says nothing about values when the panel is only whitespace", async () => {
    open({ kind: "upgrade", values: "   \n  " });
    await screen.findByRole("dialog");
    expect(screen.queryByText(/temporary file/i)).toBeNull();
  });

  it("says it on install too, which sends a body the same way", async () => {
    open({ kind: "install", values: "replicaCount: 12" });
    await screen.findByRole("dialog");
    expect(screen.getByText(/temporary file/i)).toBeTruthy();
  });

  it("never says it on rollback, which has no values panel to send", async () => {
    open({ kind: "rollback", history: HISTORY, revision: 4 });
    await screen.findByRole("dialog");
    expect(screen.queryByText(/temporary file/i)).toBeNull();
  });

  it("never says it on uninstall, even carrying a values prop it will not send", async () => {
    open({ kind: "uninstall", values: "replicaCount: 12" });
    await screen.findByRole("dialog");
    expect(screen.queryByText(/temporary file/i)).toBeNull();
  });
});

describe("HelmOpDialog — install names its own release", () => {
  /**
   * **A deliberate departure from §A.5**, which lists Chart and Chart version
   * and nothing else — because the mock only ever depicts ONE install, of a
   * fixture called `new-release`. Shipped as drawn, srelens could install
   * exactly one chart per cluster: the second `helm install new-release` is
   * refused, "cannot re-use a name that is still in use". The name and the
   * namespace are the reader's to choose.
   */
  it("asks for the release name and the namespace, which §A.5 draws neither of", async () => {
    open({ kind: "install", release: "", namespace: "default" });
    await screen.findByRole("dialog");
    expect((field("Release name") as HTMLInputElement).value).toBe("");
    expect((field("Namespace") as HTMLInputElement).value).toBe("default");
    // Nothing to install under no name.
    expect(button("Install").disabled).toBe(true);
    expect(screen.getByText("Name the release to see it.")).toBeTruthy();

    await userEvent.type(field("Release name"), "checkout-api");
    await userEvent.clear(field("Namespace"));
    await userEvent.type(field("Namespace"), "checkout");
    // The title follows the name, because the reader chose it.
    expect(screen.getByText("Install checkout-api")).toBeTruthy();
    expect(shown()).toBe(
      `helm install checkout-api ${CHART} --namespace checkout --create-namespace`,
    );
    expect(button("Install").disabled).toBe(false);
  });

  it("installs into the namespace the reader named, and creates it", async () => {
    open({ kind: "install", release: "", namespace: "default" });
    await screen.findByRole("dialog");
    await userEvent.type(field("Release name"), "checkout-api");
    await userEvent.clear(field("Namespace"));
    // An empty namespace is not a command: helm would silently use whatever
    // the kubeconfig's current namespace is, which is not what the field says.
    expect(button("Install").disabled).toBe(true);
    await userEvent.type(field("Namespace"), "brand-new");
    await userEvent.click(button("Install"));
    await waitFor(() => expect(store.startHelmOperation).toHaveBeenCalled());
    const call = store.startHelmOperation.mock.calls[0][0];
    expect(call.args).toEqual([
      "install",
      "checkout-api",
      CHART,
      "--namespace",
      "brand-new",
      "--create-namespace",
    ]);
    // The store follows the fields, not the props the dialog opened on.
    expect(call.release).toBe("checkout-api");
    expect(call.namespace).toBe("brand-new");
  });

  /**
   * helm's own rule, and it refuses the name rather than the install: DNS-1123
   * and at most 53 characters. A name helm will reject is worth catching here,
   * where the reader is looking at the field, rather than as a failed
   * operation in the strip a minute later.
   */
  it("judges a release name the way helm judges it", () => {
    // helm's rule, clause by clause, on the exported function rather than
    // through 170 keystrokes: DNS-1123, lower case, at most 53 characters.
    expect(releaseNameError("checkout-api")).toBeNull();
    expect(releaseNameError("checkout.api-2")).toBeNull();
    expect(releaseNameError("a".repeat(53))).toBeNull();
    expect(releaseNameError("")).toBe("A release needs a name.");
    expect(releaseNameError("a".repeat(54))).toContain("53 characters");
    for (const bad of ["Checkout", "-checkout", "checkout-", "check_out", "check out", ".checkout"]) {
      expect(releaseNameError(bad)).toBeTruthy();
    }
  });

  it("will not submit a name helm would refuse", async () => {
    open({ kind: "install", release: "", namespace: "default" });
    await screen.findByRole("dialog");
    await userEvent.type(hintedField("Release name"), "Checkout");
    expect(button("Install").disabled).toBe(true);
    // The reason is under the field, not only in a disabled button.
    expect(screen.getByText(/Lower-case letters/)).toBeTruthy();

    await userEvent.clear(hintedField("Release name"));
    await userEvent.type(hintedField("Release name"), "checkout");
    expect(button("Install").disabled).toBe(false);
  });

  it("gives the other three no name field, because their release already exists", async () => {
    open({ kind: "upgrade" });
    await screen.findByRole("dialog");
    expect(screen.queryByLabelText(/^Release name/)).toBeNull();
    expect(screen.queryByLabelText(/^Namespace/)).toBeNull();
    // And no `--create-namespace`: the namespace is where the release already
    // lives, so there is nothing to create.
    expect(shown()).not.toContain("--create-namespace");
  });
});

describe("HelmOpDialog — the release's current values", () => {
  /**
   * **The defect this block exists for.** `helm upgrade <rel> <chart>` with no
   * `-f` and no `--reuse-values` does not keep the release's values: it applies
   * the chart's defaults over them. A dialog that opens on an empty editor and
   * sends no body is therefore an upgrade that silently discards every value
   * the release was installed with — 200 lines of them, with nothing on screen
   * saying so.
   */
  it("opens the editor on the values it was handed, and sends them back", async () => {
    open({ kind: "upgrade", values: "replicaCount: 12\nimage:\n  tag: 4f2a1c" });
    await screen.findByRole("dialog");
    await waitFor(() =>
      expect(document.querySelector(".cm-content")?.textContent).toContain("replicaCount: 12"),
    );
    await userEvent.click(button("Upgrade"));
    await waitFor(() => expect(store.startHelmOperation).toHaveBeenCalled());
    const call = store.startHelmOperation.mock.calls[0][0];
    expect(call.values).toContain("replicaCount: 12");
    // Seeded values are the body; there is nothing for helm to reuse.
    expect(call.args).not.toContain("--reuse-values");
  });

  /**
   * The degrade, and it is a LOUD one. A refused `helm get values` is exactly
   * the case that must not fall through to "no values", because "no values" IS
   * the defect. `--reuse-values` is the flag helm has for precisely this: keep
   * what is on the release and merge anything given here over it.
   */
  it("keeps the release's values with --reuse-values when they could not be read", async () => {
    open({ kind: "upgrade", valuesUnavailable: "The cluster rejected your credentials." });
    await screen.findByRole("dialog");
    expect(screen.getByText(/could not read/i)).toBeTruthy();
    // The reason travels: the reader is told WHY, in the caller's words.
    expect(screen.getByText(/rejected your credentials/i)).toBeTruthy();
    expect(shown()).toBe(
      `helm upgrade ${RELEASE} ${CHART} --namespace ${NAMESPACE} --reuse-values`,
    );
    await userEvent.click(button("Upgrade"));
    await waitFor(() => expect(store.startHelmOperation).toHaveBeenCalled());
    const call = store.startHelmOperation.mock.calls[0][0];
    expect(call.args).toContain("--reuse-values");
    expect(call.values).toBeUndefined();
  });

  it("never offers to reuse values on an install, which has none to reuse", async () => {
    open({ kind: "install", valuesUnavailable: "boom" });
    await screen.findByRole("dialog");
    expect(shown()).toBe(
      `helm install ${RELEASE} ${CHART} --namespace ${NAMESPACE} --create-namespace`,
    );
    expect(screen.queryByText(/could not read/i)).toBeNull();
  });
});

describe("HelmOpDialog — uninstall's gate", () => {
  it("stays shut until the release name is typed exactly", async () => {
    open({ kind: "uninstall" });
    await screen.findByRole("dialog");
    const input = field(`Type ${RELEASE} to confirm`);
    expect(button("Uninstall").disabled).toBe(true);

    // A prefix is not the name.
    await userEvent.type(input, "checkout-ap");
    expect(button("Uninstall").disabled).toBe(true);

    // Nor is the name with something after it.
    await userEvent.clear(input);
    await userEvent.type(input, `${RELEASE}-web`);
    expect(button("Uninstall").disabled).toBe(true);

    // Nor is the name with a stray space, which is what a paste leaves.
    await userEvent.clear(input);
    await userEvent.type(input, `${RELEASE} `);
    expect(button("Uninstall").disabled).toBe(true);

    // Nor the same letters in another case.
    await userEvent.clear(input);
    await userEvent.type(input, RELEASE.toUpperCase());
    expect(button("Uninstall").disabled).toBe(true);

    await userEvent.clear(input);
    await userEvent.type(input, RELEASE);
    expect(button("Uninstall").disabled).toBe(false);
  });

  it("stays shut when there is no release name to type", async () => {
    // Task 8 can mount this before a selection resolves, or on a release whose
    // name failed to load. Without the guard `complete` is true, the field
    // reads `Type  to confirm`, and `typed === release` is `"" === ""` — so the
    // danger button opens the moment the dialog does, with nothing typed, and
    // one click submits `helm uninstall "" --namespace <ns>`.
    open({ kind: "uninstall", release: "" });
    await screen.findByRole("dialog");
    expect(button("Uninstall").disabled).toBe(true);
  });

  it("says what an uninstall removes without inventing a count of it", async () => {
    open({ kind: "uninstall" });
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("every object in the release");

    /**
     * **The exact sentence, on purpose.** A change-detector test over copy is
     * normally a smell — it fails on edits that broke nothing and teaches
     * people to update expectations without reading them. Here that is the
     * mechanism, not the cost.
     *
     * srelens has not counted this release's objects and must not say how many
     * there are, and this is the one screen in the app where being confidently
     * wrong cannot be undone. Every property-shaped pin tried here leaked: a
     * spelled-out-number alternation forbade ordinary prose ("in one pass"),
     * and dropping it let "a dozen objects", "twelve things" and "several
     * resources go" through — a fabricated quantity CAN avoid naming a
     * Kubernetes kind, by counting a generic noun instead. So the pin is the
     * whole sentence: any edit to this alert fails this test, whoever makes it
     * comes back here, re-reads why the count is absent, and updates the
     * expectation deliberately.
     *
     * A narrow, well-justified exception for one irreversible screen. It is
     * not a pattern to spread to other copy.
     */
    const body = alert.querySelector('[data-slot="alert-body"]');
    expect(body?.textContent?.replace(/\s+/g, " ").trim()).toBe(
      "Everything helm created for it goes, and nothing here can undo it. " +
        "Persistent volume claims are kept unless the chart marks them for deletion.",
    );

    // The secondary net, kept for what it says rather than for what it adds:
    // no digit anywhere in the alert, and no Kubernetes kind named as being in
    // this particular release.
    expect(alert.textContent).not.toMatch(/\d/);
    expect(alert.textContent).not.toMatch(
      /\b(pods?|services?|ingress(es)?|configmaps?|secrets?|deployments?|statefulsets?|jobs?)\b/i,
    );
  });
});

describe("HelmOpDialog — rollback's gate", () => {
  it("asks once, without typing, and names the last revision that reached deployed", async () => {
    open({ kind: "rollback", history: HISTORY, revision: 4 });
    await screen.findByRole("dialog");
    // No typed confirmation anywhere: rollback is recoverable, and the reader
    // is here because something is already broken.
    expect(screen.queryByLabelText(`Type ${RELEASE} to confirm`)).toBeNull();

    const hint = screen.getByText(/newest one helm does not report failed/i);
    expect(hint.textContent).toContain("Revision 3");
    // The word is core's `helmStatus`, not a table in the dialog.
    expect(hint.textContent).toContain("deployed");

    const confirm = screen.getByRole("checkbox");
    expect(button("Roll back to 3").disabled).toBe(true);
    await userEvent.click(confirm);
    expect(button("Roll back to 3").disabled).toBe(false);
  });

  it("will not default to a revision whose status this build cannot read", async () => {
    // core's `neutral` is its UNKNOWN bucket as well as its `superseded` one —
    // "it might be a failure this table has no name for". A status word helm
    // adds tomorrow must not become the default target of a rollback, and
    // neither must a revision left behind by `uninstall --keep-history`.
    open({
      kind: "rollback",
      revision: 6,
      history: [
        ...HISTORY,
        { revision: 5, status: "uninstalled", updated: "2026-08-25", chartVersion: "18.3.0", description: "Uninstalled" },
        { revision: 6, status: "quiesced", updated: "2026-08-26", chartVersion: "18.4.0", description: "Something new" },
      ],
    });
    await screen.findByRole("dialog");
    // Revision 3 — the newest one that is actually deployed — not 5 and not 6.
    expect(button("Roll back to 3")).toBeTruthy();
    expect((hintedField("Target revision") as HTMLInputElement).value).toBe("3");
  });

  it("keeps a superseded revision, which is what a good one becomes", async () => {
    // The other half of the same rule: `superseded` shares core's `neutral`
    // bucket with the unknowns, and it is the ordinary state of every revision
    // that WAS deployed and then replaced — the usual thing to roll back to.
    open({
      kind: "rollback",
      revision: 3,
      history: HISTORY.filter((r) => r.revision !== 4),
    });
    await screen.findByRole("dialog");
    expect(button("Roll back to 2")).toBeTruthy();
  });

  it("says which of the three reasons it has no revision to offer", async () => {
    // No history at all.
    const first = render(
      <HelmOpDialog kind="rollback" context={CONTEXT} namespace={NAMESPACE} release={RELEASE} onClose={vi.fn()} />,
    );
    expect(screen.getByText(/no history for this release/i)).toBeTruthy();
    first.unmount();

    // A history with nothing in it but the revision running now: true, and a
    // different fact from having no history.
    const second = render(
      <HelmOpDialog
        kind="rollback"
        context={CONTEXT}
        namespace={NAMESPACE}
        release={RELEASE}
        revision={1}
        history={[HISTORY[0]].map((r) => ({ ...r, revision: 1, status: "deployed" }))}
        onClose={vi.fn()}
      />,
    );
    expect(screen.getByText(/only the revision running now/i)).toBeTruthy();
    expect(screen.queryByText(/no history for this release/i)).toBeNull();
    second.unmount();

    // A history of earlier revisions, none of them safe to offer. This is the
    // case the old single sentence lied about, and the one where the reader
    // most needs to be told the truth: the release HAS history, and none of it
    // is a way out.
    open({
      kind: "rollback",
      revision: 3,
      history: [
        { revision: 1, status: "failed", updated: "2026-08-01", chartVersion: "18.0.0", description: "Install failed" },
        { revision: 2, status: "quiesced", updated: "2026-08-10", chartVersion: "18.1.0", description: "Something new" },
        { revision: 3, status: "failed", updated: "2026-08-20", chartVersion: "18.2.0", description: "Upgrade failed" },
      ],
    });
    await screen.findByRole("dialog");
    expect(screen.getByText(/no earlier revision is safe to offer/i)).toBeTruthy();
    expect(screen.queryByText(/no history for this release/i)).toBeNull();
    // The rest of the degrade path stays as it was: nothing filled in, no
    // command printed, and the button dead.
    expect((hintedField("Target revision") as HTMLInputElement).value).toBe("");
    expect(screen.getByText("Name a revision to see it.")).toBeTruthy();
    expect(button("Roll back").disabled).toBe(true);
  });

  /**
   * The consent is stored as the REVISION it was given against — the shape
   * `lib/clusterMoved` settled on for the same defect one prop over. A tick
   * that outlived the number it was about is a rollback to a revision nobody
   * agreed to, and a rollback replaces what is running.
   */
  it("asks again when the target moves under a ticked box", async () => {
    open({ kind: "rollback", history: HISTORY, revision: 4 });
    await screen.findByRole("dialog");
    const box = () => screen.getByRole("checkbox") as HTMLInputElement;

    await userEvent.click(box());
    expect(box().checked).toBe(true);
    expect(button("Roll back to 3").disabled).toBe(false);

    const target = hintedField("Target revision");
    await userEvent.clear(target);
    await userEvent.type(target, "1");

    // The box was ticked for revision 3, and the button now offers 1.
    expect(box().checked).toBe(false);
    expect(button("Roll back to 1").disabled).toBe(true);
    // And the label asks about the revision in the field, not the one it was
    // first drawn for.
    expect(box().closest("label")?.textContent).toContain("revision 1");

    await userEvent.click(box());
    expect(button("Roll back to 1").disabled).toBe(false);
  });

  it("rolls back to the revision the box was ticked for, and no other", async () => {
    open({ kind: "rollback", history: HISTORY, revision: 4 });
    await screen.findByRole("dialog");
    await userEvent.click(screen.getByRole("checkbox"));

    const target = hintedField("Target revision");
    await userEvent.clear(target);
    await userEvent.type(target, "1");
    // Pressed while the consent is stale: `Roll back to 1` is dead, so nothing
    // reaches the store.
    await userEvent.click(button("Roll back to 1"));
    expect(store.startHelmOperation).not.toHaveBeenCalled();

    await userEvent.click(screen.getByRole("checkbox"));
    await userEvent.click(button("Roll back to 1"));
    expect(store.startHelmOperation).toHaveBeenCalledTimes(1);
    expect(store.startHelmOperation.mock.calls[0][0].args).toContain("1");
  });

  it("consents to nothing while the field names no revision", async () => {
    open({ kind: "rollback", history: HISTORY, revision: 4 });
    await screen.findByRole("dialog");
    await userEvent.click(screen.getByRole("checkbox"));
    await userEvent.clear(hintedField("Target revision"));

    // There is no revision to agree to, so the box does not claim one.
    const box = screen.getByRole("checkbox") as HTMLInputElement;
    expect(box.checked).toBe(false);
    expect(box.disabled).toBe(true);
    expect(button("Roll back").disabled).toBe(true);
  });

  it("takes another revision when the reader names one", async () => {
    open({ kind: "rollback", history: HISTORY, revision: 4 });
    await screen.findByRole("dialog");
    const target = hintedField("Target revision");
    await userEvent.clear(target);
    await userEvent.type(target, "2");
    expect(shown()).toBe(`helm rollback ${RELEASE} 2 --namespace ${NAMESPACE}`);
    expect(button("Roll back to 2")).toBeTruthy();
    await userEvent.clear(target);
    expect(button("Roll back").disabled).toBe(true);
  });
});

describe("HelmOpDialog — submitting", () => {
  it("hands the store the operation and closes without waiting for it", async () => {
    // A promise that never settles: the dialog must close anyway. Waiting for
    // the operation is the whole thing the store exists to avoid.
    store.startHelmOperation.mockReturnValue(new Promise<number>(() => {}));
    const onClose = open({ kind: "upgrade", values: "replicaCount: 2", extraKubeconfigs: ["/tmp/extra"] });
    await screen.findByRole("dialog");
    await userEvent.click(button("Upgrade"));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(store.startHelmOperation).toHaveBeenCalledTimes(1);
    expect(store.startHelmOperation.mock.calls[0][0]).toMatchObject({
      kind: "upgrade",
      release: RELEASE,
      namespace: NAMESPACE,
      context: CONTEXT,
      values: "replicaCount: 2",
      extraKubeconfigs: ["/tmp/extra"],
      args: helmArgv({
        kind: "upgrade",
        release: RELEASE,
        namespace: NAMESPACE,
        chart: CHART,
        chartVersion: "",
        revision: null,
        atomic: false,
        wait: false,
        reuseValues: false,
      }),
    });
  });

  it("sends no values body for the two operations that take none", async () => {
    open({ kind: "uninstall", values: "replicaCount: 2" });
    await screen.findByRole("dialog");
    await userEvent.type(field(`Type ${RELEASE} to confirm`), RELEASE);
    await userEvent.click(button("Uninstall"));
    await waitFor(() => expect(store.startHelmOperation).toHaveBeenCalled());
    expect(store.startHelmOperation.mock.calls[0][0].values).toBeUndefined();
  });

  it("shows the caller's rendered diff on the panel that asks for one", async () => {
    open({
      kind: "upgrade",
      diff: [
        { tag: "same", left: "replicas: 1", right: "replicas: 1" },
        { tag: "replace", left: "image: nginx:1.25", right: "image: nginx:1.27" },
      ],
    });
    await screen.findByRole("dialog");
    await userEvent.click(screen.getByRole("tab", { name: "Rendered diff" }));
    expect(screen.getByText(/image: nginx:1\.27/)).toBeTruthy();
  });
});

/**
 * **The cluster this operation targets is the one it was opened against.**
 *
 * The rail is reachable behind a dialog since #357, so the cluster in focus
 * can change while this is open. `context` is what the operation runs against
 * and it must not move; `activeContext` is what the reader has in focus now,
 * and the only thing it may change is what the dialog SAYS.
 *
 * A silent retarget is the failure worth all of this: `helm uninstall` on the
 * cluster the reader wandered to, behind a gate they typed out for a different
 * cluster's release, is not recoverable.
 */
describe("HelmOpDialog — the cluster it was opened against", () => {
  const ELSEWHERE = "stage-eu";

  /** What the store was told to run the operation against. */
  const target = () => store.startHelmOperation.mock.calls[0]?.[0]?.context;

  /** The divergence alert, by its title, or null when it is not there. */
  const moved = () => screen.queryByText(`This still runs against ${CONTEXT}, not ${ELSEWHERE}`);

  it("submits the context it was opened against, not the one in focus", async () => {
    open({ kind: "uninstall", activeContext: ELSEWHERE });
    await screen.findByRole("dialog");
    await userEvent.type(field(`Type ${RELEASE} to confirm`), RELEASE);
    await userEvent.click(button("Uninstall"));

    expect(store.startHelmOperation).toHaveBeenCalledTimes(1);
    expect(target()).toBe(CONTEXT);
  });

  it("keeps naming the cluster it was opened against in the command block", async () => {
    open({ kind: "upgrade", activeContext: ELSEWHERE });
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(`srelens runs this against ${CONTEXT}.`)).toBeTruthy();
    expect(within(dialog).queryByText(new RegExp(ELSEWHERE + "\\."))).toBeNull();
  });

  it("says the rail has moved, and what that does not change", async () => {
    open({ kind: "uninstall", activeContext: ELSEWHERE });
    await screen.findByRole("dialog");
    // Toned `warn`, so the kit gives it `role="status"` — a polite live region,
    // which is what announces a fact that appears while the dialog is already
    // open. Uninstall's own `sev` alert stays the assertive one.
    const alert = moved()?.closest('[data-tone="warn"]');
    expect(alert).toBeTruthy();
    expect(alert?.getAttribute("role")).toBe("status");
    expect(alert?.textContent?.replace(/\s+/g, " ")).toContain(
      `a release of the same name on ${ELSEWHERE} is a different release`,
    );

    // And it is first, above even "This removes every object in the release":
    // it changes what every name under it refers to.
    const alerts = Array.from(document.querySelectorAll("[data-tone]"));
    expect(alerts[0]).toBe(alert);
  });

  it("says nothing when the rail has not moved, or when there is nothing in focus", async () => {
    const { unmount } = render(
      <HelmOpDialog
        kind="uninstall"
        context={CONTEXT}
        activeContext={CONTEXT}
        namespace={NAMESPACE}
        release={RELEASE}
        onClose={vi.fn()}
      />,
    );
    await screen.findByRole("dialog");
    // Uninstall's own alert, and only it.
    expect(document.querySelectorAll("[data-tone]")).toHaveLength(1);
    expect(screen.queryByText(new RegExp("This still runs against"))).toBeNull();
    unmount();

    open({ kind: "uninstall" });
    await screen.findByRole("dialog");
    expect(document.querySelectorAll("[data-tone]")).toHaveLength(1);
    expect(screen.queryByText(new RegExp("This still runs against"))).toBeNull();
  });

  /**
   * The gate is unchanged by any of this: it is the release the dialog was
   * opened for, typed exactly. A switch neither passes it nor re-arms it — the
   * operation has not changed, so neither has what was confirmed about it.
   */
  it("leaves the typed gate exactly as it was", async () => {
    open({ kind: "uninstall", activeContext: ELSEWHERE });
    await screen.findByRole("dialog");
    expect(button("Uninstall").disabled).toBe(true);
    await userEvent.type(field(`Type ${RELEASE} to confirm`), RELEASE.toUpperCase());
    expect(button("Uninstall").disabled).toBe(true);
    await userEvent.clear(field(`Type ${RELEASE} to confirm`));
    await userEvent.type(field(`Type ${RELEASE} to confirm`), RELEASE);
    expect(button("Uninstall").disabled).toBe(false);
  });
});

/**
 * On a protected cluster (#101) every operation waits for the cluster's name,
 * typed — on top of whatever gate the operation already has. Uninstall keeps
 * its release name: both must match.
 */
describe("HelmOpDialog — on a protected cluster (#101)", () => {
  const PROD: ClusterContext = { name: CONTEXT, stableId: "prod", key: "prod", cluster: "prod", server: "", isCurrent: true, sourceFile: "", authKind: "token" };
  const clusterField = () => field(`Type ${CONTEXT} to confirm`);

  beforeEach(() => {
    setContexts([PROD]);
    setState(defaultState([PROD]));
    setWorkspaceProtected(getState().currentId, true);
  });
  afterEach(() => {
    resetContexts();
    setState(defaultState([]));
  });

  it.each([
    ["install", "Install"],
    ["upgrade", "Upgrade"],
  ] as const)("holds %s until the cluster's name is typed", async (kind, label) => {
    // The rail has moved to a cluster nobody protects; the operation still
    // runs on `context`, so that is the name asked for.
    open({ kind, activeContext: "stage-eu" });
    await screen.findByRole("dialog");
    expect(screen.getByText(`${CONTEXT} is protected (workspace Default).`)).toBeTruthy();
    expect(button(label).disabled).toBe(true);

    await userEvent.type(clusterField(), "prod-e");
    expect(button(label).disabled).toBe(true);
    await userEvent.type(clusterField(), "u");
    expect(button(label).disabled).toBe(false);

    await userEvent.click(button(label));
    expect(store.startHelmOperation).toHaveBeenCalledWith(expect.objectContaining({ kind, context: CONTEXT }));
  });

  it("holds a rollback until both its tick and the cluster's name are given", async () => {
    open({ kind: "rollback", history: HISTORY, revision: 4 });
    await screen.findByRole("dialog");
    await userEvent.click(screen.getByRole("checkbox"));
    expect(button("Roll back to 3").disabled).toBe(true);

    await userEvent.type(clusterField(), CONTEXT);
    expect(button("Roll back to 3").disabled).toBe(false);
  });

  it("holds an uninstall until both the release's name and the cluster's are typed", async () => {
    open({ kind: "uninstall" });
    await screen.findByRole("dialog");

    await userEvent.type(clusterField(), CONTEXT);
    expect(button("Uninstall").disabled).toBe(true);

    await userEvent.type(field(`Type ${RELEASE} to confirm`), RELEASE);
    expect(button("Uninstall").disabled).toBe(false);

    await userEvent.click(button("Uninstall"));
    expect(store.startHelmOperation).toHaveBeenCalledWith(expect.objectContaining({ kind: "uninstall", context: CONTEXT }));
  });

  // The release's name first: the cluster's is then the only gate left, so a
  // dialog that stopped asking for it would open here.
  it("does not let the release's name alone release an uninstall", async () => {
    open({ kind: "uninstall" });
    await screen.findByRole("dialog");

    await userEvent.type(field(`Type ${RELEASE} to confirm`), RELEASE);
    expect(button("Uninstall").disabled).toBe(true);

    await userEvent.type(clusterField(), CONTEXT);
    expect(button("Uninstall").disabled).toBe(false);
  });
});

/** The lock screen replaces the tabs, so a lock unmounts the dialog (#367). */
describe("HelmOpDialog behind the lock screen", () => {
  let tab: string;
  beforeEach(() => {
    resetLock();
    tabs.setState(defaultState([]));
    tabs.openTab("/helm");
    tab = tabs.currentWorkspace().activeId;
  });
  afterEach(resetLock);

  const mount = (props: Partial<Parameters<typeof HelmOpDialog>[0]>) =>
    render(
      <TabScope.Provider value={tab}>
        <HelmOpDialog
          kind="install" context={CONTEXT} namespace={NAMESPACE} release="" onClose={() => {}} {...props}
        />
      </TabScope.Provider>,
    );
  function lock(view: { unmount(): void }) {
    lockWorkspace();
    view.unmount();
    resetLock();
  }
  const value = (label: string | RegExp) => (screen.getByLabelText(label) as HTMLInputElement).value;

  it("keeps an install as it was filled in, values included", async () => {
    const view = mount({ values: "replicas: 7" });
    await userEvent.type(field("Release name"), "shop");
    await userEvent.type(field("Namespace"), "-two");
    await userEvent.type(field("Chart"), "bitnami/nginx");
    await userEvent.type(hintedField("Chart version"), "18.3.0");
    await userEvent.click(screen.getByRole("switch", { name: /atomic/ }));
    lock(view);
    // The editor's text is the dialog's own by now, not what it opened on.
    mount({ values: "replicas: 1" });
    expect(value("Release name")).toBe("shop");
    expect(value("Namespace")).toBe(`${NAMESPACE}-two`);
    expect(value("Chart")).toBe("bitnami/nginx");
    expect(value(/^Chart version/)).toBe("18.3.0");
    expect(screen.getByRole("switch", { name: /atomic/ }).getAttribute("aria-checked")).toBe("true");
    expect(document.querySelector(".cm-content")?.textContent).toContain("replicas: 7");
  });

  it("starts afresh after a cancel", async () => {
    const view = mount({});
    await userEvent.type(field("Release name"), "shop");
    view.unmount();
    mount({});
    expect(value("Release name")).toBe("");
  });

  it("asks an uninstall's question again", async () => {
    const view = mount({ kind: "uninstall", release: RELEASE });
    await userEvent.type(field(`Type ${RELEASE} to confirm`), RELEASE);
    expect(button("Uninstall").disabled).toBe(false);
    lock(view);
    mount({ kind: "uninstall", release: RELEASE });
    expect(button("Uninstall").disabled).toBe(true);
  });

  it("asks a rollback's question again, for the revision that was typed", async () => {
    const view = mount({ kind: "rollback", release: RELEASE });
    await userEvent.type(hintedField("Target revision"), "3");
    await userEvent.click(screen.getByRole("checkbox"));
    expect(button("Roll back to 3").disabled).toBe(false);
    lock(view);
    mount({ kind: "rollback", release: RELEASE });
    expect(button("Roll back to 3").disabled).toBe(true);
  });
});

describe("HelmOpDialog on a release that has moved on", () => {
  const moved = /is at revision 6 now/i;

  it("says so on an upgrade, whose values are the older revision's", () => {
    open({ kind: "upgrade", revision: 5, latestRevision: 6 });
    expect(screen.getByText(moved)).toBeTruthy();
  });

  it("says nothing while the revision is the one it opened on, or is not known", () => {
    open({ kind: "upgrade", revision: 6, latestRevision: 6 });
    open({ kind: "upgrade", revision: 5 });
    expect(screen.queryByText(moved)).toBeNull();
  });
});

describe("HelmOpDialog — finding a chart (#305)", () => {
  const chart = (name: string, version: string) => ({ name, version, appVersion: "1", description: "" });
  /** What helm holds: every chart once for no name, every version for a name. */
  const CHARTS = [chart("bitnami/nginx", "18.3.0"), chart("jetstack/cert-manager", "1.18.0"), chart("other/nginx", "2.0.0")];
  const VERSIONS: Record<string, unknown[]> = {
    "": CHARTS,
    nginx: [chart("bitnami/nginx", "18.3.0"), chart("bitnami/nginx", "18.2.0"), chart("other/nginx", "2.0.0")],
    "cert-manager": [chart("jetstack/cert-manager", "1.18.0"), chart("jetstack/cert-manager", "1.17.0")],
  };
  const NO_REPOS = "Error: helm exited with code 1: Error: no repositories configured";

  // The desktop, unless a test says otherwise.
  beforeEach(() => void helm.isTauri.mockReturnValue(true));
  afterEach(() => void helm.isTauri.mockReturnValue(false));

  const answer = () => helm.helmSearchRepo.mockImplementation(async (_: string, name: string) => ({ entries: VERSIONS[name] ?? [] }));
  const value = (label: string) => (field(label) as HTMLInputElement).value;
  const choose = async (list: string, option: string) => {
    await userEvent.click(await screen.findByRole("combobox", { name: list }));
    await userEvent.click(await screen.findByRole("option", { name: option }));
  };

  it("finds a chart by part of its name, and puts its full reference in the command", async () => {
    answer();
    open({ chart: "" });
    await userEvent.click(await screen.findByRole("combobox", { name: "Find a chart" }));
    await userEvent.keyboard("cert");
    expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual(["jetstack/cert-manager"]);
    await userEvent.click(screen.getByRole("option", { name: "jetstack/cert-manager" }));

    expect(value("Chart")).toBe("jetstack/cert-manager");
    expect(shown()).toContain(`helm install ${RELEASE} jetstack/cert-manager`);
    expect(helm.helmSearchRepo).toHaveBeenCalledWith(CONTEXT, "");
  });

  it("offers the versions of the chart that was picked, and only that chart's", async () => {
    answer();
    open({ chart: "" });
    await choose("Find a chart", "bitnami/nginx");
    await userEvent.click(await screen.findByRole("combobox", { name: "Choose a version" }));
    expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual(["18.3.0", "18.2.0"]);
    await userEvent.click(screen.getByRole("option", { name: "18.2.0" }));
    expect(shown()).toContain("--version 18.2.0");

    // A version belongs to its chart: another chart does not have it, not even
    // one of the same name from another repository.
    await choose("Find a chart", "bitnami/nginx");
    expect(value("Chart version")).toBe("18.2.0");
    await choose("Find a chart", "other/nginx");
    expect(value("Chart version")).toBe("");
  });

  it("offers the full reference for the bare name an upgrade opens on, and keeps the version", async () => {
    answer();
    open({ kind: "upgrade", chart: "nginx", chartVersion: "18.2.0" });
    expect(await screen.findByRole("button", { name: "Use other/nginx" })).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Use bitnami/nginx" }));
    expect(value("Chart")).toBe("bitnami/nginx");
    expect(value("Chart version")).toBe("18.2.0");
    expect(screen.queryByRole("button", { name: "Use other/nginx" })).toBeNull();
  });

  it("leaves a reference no repository holds as it was typed", async () => {
    answer();
    open({ chart: "" });
    await screen.findByRole("combobox", { name: "Find a chart" });
    await userEvent.type(field("Chart"), "oci://ghcr.io/acme/app");
    expect(shown()).toContain("oci://ghcr.io/acme/app");
    expect(screen.queryByRole("combobox", { name: "Choose a version" })).toBeNull();
    // Only the list of charts was asked for: there is no such chart to look up.
    expect(helm.helmSearchRepo).toHaveBeenCalledTimes(1);
  });

  it("does not show one chart's versions once another has been picked", async () => {
    let late: (v: unknown) => void = () => {};
    helm.helmSearchRepo.mockImplementation((_: string, name: string) =>
      name === "nginx" ? new Promise((done) => (late = done)) : Promise.resolve({ entries: VERSIONS[name] }),
    );
    open({ chart: "" });
    await choose("Find a chart", "bitnami/nginx");
    await choose("Find a chart", "jetstack/cert-manager");
    await screen.findByRole("combobox", { name: "Choose a version" });
    late({ entries: VERSIONS.nginx });
    await userEvent.click(screen.getByRole("combobox", { name: "Choose a version" }));
    expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual(["1.18.0", "1.17.0"]);
  });

  it("says when helm has no repositories, and finds charts once one is added", async () => {
    helm.helmSearchRepo.mockResolvedValue({ error: NO_REPOS });
    open({ chart: "" });
    expect(await screen.findByText(/helm has no chart repositories yet/)).toBeTruthy();
    expect(screen.queryByRole("combobox", { name: "Find a chart" })).toBeNull();

    await userEvent.click(button("Add repository"));
    expect(button("Add").disabled).toBe(true);
    await userEvent.type(field("Repository name"), "jetstack");
    await userEvent.type(field("Repository URL"), "https://charts.jetstack.io");
    answer();
    await userEvent.click(button("Add"));

    expect(helm.helmRepoAdd).toHaveBeenCalledWith(CONTEXT, { name: "jetstack", url: "https://charts.jetstack.io" });
    expect(await screen.findByRole("combobox", { name: "Find a chart" })).toBeTruthy();
    expect(screen.queryByLabelText("Repository URL")).toBeNull();
  });

  it("keeps what was typed when helm refuses a repository, and says why", async () => {
    answer();
    helm.helmRepoAdd.mockResolvedValue({ error: "looks like that is not a valid chart repository" });
    open();
    await screen.findByRole("combobox", { name: "Find a chart" });
    await userEvent.click(button("Add repository"));
    await userEvent.type(field("Repository name"), "acme");
    await userEvent.type(field("Repository URL"), "https://example.test");
    await userEvent.click(button("Add"));
    expect(await screen.findByText(/not a valid chart repository/)).toBeTruthy();
    expect(value("Repository URL")).toBe("https://example.test");
  });

  it("fetches the repositories' newest charts on request", async () => {
    answer();
    open();
    await screen.findByRole("combobox", { name: "Find a chart" });
    helm.helmSearchRepo.mockClear();
    await userEvent.click(button("Update repositories"));
    expect(helm.helmRepoUpdate).toHaveBeenCalledWith(CONTEXT);
    await waitFor(() => expect(helm.helmSearchRepo).toHaveBeenCalledWith(CONTEXT, ""));
  });

  it("says why charts cannot be found when helm is missing, and still takes a typed one", async () => {
    helm.helmSearchRepo.mockResolvedValue({ error: "helm not found on PATH" });
    open({ chart: "" });
    expect(await screen.findByText(/helm not found on PATH/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Add repository" })).toBeNull();
    await userEvent.type(field("Chart"), "./chart");
    expect(shown()).toContain("./chart");

    answer();
    await userEvent.click(button("Retry"));
    expect(await screen.findByRole("combobox", { name: "Find a chart" })).toBeTruthy();
    expect(screen.queryByText(/helm not found on PATH/)).toBeNull();
  });

  it("says why a chart's versions cannot be listed, rather than offering none", async () => {
    helm.helmSearchRepo.mockImplementation(async (_: string, name: string) =>
      name === "" ? { entries: CHARTS } : { error: "the index of bitnami is corrupt" },
    );
    open({ chart: "bitnami/nginx" });
    expect(await screen.findByText(/could not list versions.*index of bitnami is corrupt/)).toBeTruthy();
    answer();
    await userEvent.click(button("Retry"));
    expect(await screen.findByRole("combobox", { name: "Choose a version" })).toBeTruthy();
  });

  /** A server runs each user's helm with no repositories, and refuses to add any. */
  it("offers no repository chart in the browser, where installing one would fail", async () => {
    helm.isTauri.mockReturnValue(false);
    open({ chart: "" });
    expect(screen.getByText(/In the browser, enter an oci:\/\/ reference/)).toBeTruthy();
    expect(helm.helmSearchRepo).not.toHaveBeenCalled();
    expect(screen.queryByRole("button", { name: /repositor/ })).toBeNull();
  });

  it("asks nothing about charts to roll back or uninstall", () => {
    open({ kind: "uninstall" });
    expect(helm.helmSearchRepo).not.toHaveBeenCalled();
  });
});
