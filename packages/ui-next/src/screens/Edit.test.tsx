import { createElement } from "react";
import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, waitFor, within, act } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Body } from "../shell/Body";

/**
 * The manifest, the apply, the diff and the delete are all supplied at core's
 * boundary — the only thing this screen reads or writes. Everything in the
 * kit stays real except that `CodeEditor` is wrapped to record what it was
 * handed: CodeMirror compiles its state into a generated stylesheet jsdom
 * cannot see, so what the editor was ASKED to show, and what it says back
 * through `onChange`, are the two observable things.
 */
const core = vi.hoisted(() => ({
  getManifest: vi.fn(),
  applyManifest: vi.fn(),
  diffManifest: vi.fn(),
  diffSecret: vi.fn(),
  validateManifest: vi.fn(),
  deleteResource: vi.fn(),
  getSecret: vi.fn(),
  listCrds: vi.fn(),
  openApiSchema: vi.fn(),
}));
vi.mock("@srelens/core", async (orig) => ({
  ...(await orig<typeof import("@srelens/core")>()),
  ...core,
}));
vi.mock("@srelens/core/react", async (orig) => ({
  ...(await orig<typeof import("@srelens/core/react")>()),
  useNamespaceOptions: () => ({ namespaces: ["default", "payments"], scope: "", error: "" }),
}));
// The rail's cluster, mutable so a test can move it out from under an open
// editor the way a reader would.
const { active } = vi.hoisted(() => ({ active: { name: "prod-eu", stableId: "prod-eu", key: "prod-eu" } }));
// The console the Review button hands the draft to.
// `useAsk` answers nothing where the AI Assistant may not act (#968), and says
// which cluster it was asked about.
const { ask, assistant } = vi.hoisted(() => ({ ask: vi.fn(), assistant: { off: false, askedFor: [] as unknown[] } }));
vi.mock("../console", () => ({
  useConsole: () => ({ ask }),
  useAsk: (cluster?: string | null) => {
    assistant.askedFor.push(cluster);
    return assistant.off ? undefined : ask;
  },
}));
vi.mock("../lib/clusters", async (orig) => ({
  ...(await orig<typeof import("../lib/clusters")>()),
  useActiveContext: () => ({ ...active }),
  getKubeconfigFiles: () => [],
}));

const { editors } = vi.hoisted(() => ({ editors: [] as Record<string, unknown>[] }));
vi.mock("@srelens/ui-kit", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@srelens/ui-kit")>();
  return {
    ...actual,
    CodeEditor: (props: Record<string, unknown>) => {
      editors.push({ ...props });
      return createElement(actual.CodeEditor, props as never);
    },
  };
});

import { EditResource, TEMPLATES } from "./Edit";
import type { ClusterContext } from "@srelens/core";
import { resetContexts, setContexts } from "../lib/clusters";
import { defaultState } from "../lib/tabs";
import { TabScope } from "../lib/tabScope";
import * as store from "../lib/tabsStore";

// The same jsdom gaps every screen with a Radix dialog or picker stubs.
if (!("ResizeObserver" in globalThis)) {
  (globalThis as unknown as { ResizeObserver: unknown }).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
}
const proto = window.HTMLElement.prototype as unknown as Record<string, unknown>;
proto.scrollIntoView ??= () => {};
proto.hasPointerCapture ??= () => false;
proto.setPointerCapture ??= () => {};
proto.releasePointerCapture ??= () => {};

const LIVE = `apiVersion: v1
kind: ConfigMap
metadata:
  name: web
  namespace: checkout
  resourceVersion: "100"
data:
  key: value
`;
const EDITED = LIVE.replace("key: value", "key: changed");
const ROUTE = "/edit/prod-eu/ConfigMap/checkout/web";

/** The editor's last mount, and a way to type into it. */
function latestEditor() {
  const props = editors.at(-1) as {
    value: string;
    onChange: (v: string) => void;
    ariaLabel: string;
    readOnly?: boolean;
    copy?: boolean;
    completions?: unknown;
    onCursorChange?: (pos: number) => void;
    onDiagnostics?: (diagnostics: unknown[]) => void;
    schemaValidate?: (yaml: string) => Promise<unknown[]>;
  };
  return props;
}

/** A schema bundle for the fixture's ConfigMap: enough to say what goes where. */
const SCHEMA = {
  key: "io.k8s.api.core.v1.ConfigMap",
  schemas: {
    "io.k8s.api.core.v1.ConfigMap": {
      type: "object",
      properties: {
        apiVersion: { type: "string", description: "APIVersion defines the versioned schema." },
        kind: { type: "string" },
        metadata: { allOf: [{ $ref: "#/components/schemas/ObjectMeta" }], description: "Standard object's metadata." },
        data: { type: "object", description: "Data contains the configuration data." },
        immutable: { type: "boolean", description: "Immutable, if set to true, ensures that data cannot be updated." },
      },
    },
    ObjectMeta: {
      type: "object",
      properties: {
        name: { type: "string", description: "Name must be unique within a namespace." },
        namespace: { type: "string", description: "Namespace defines the space within which each name must be unique." },
      },
    },
  },
};

/** Open one of the toolbar's pickers and choose a row. */
async function pick(label: string, option: string) {
  await userEvent.click(screen.getByRole("combobox", { name: label }));
  await userEvent.click(await screen.findByRole("option", { name: option }));
}

beforeEach(() => {
  editors.length = 0;
  assistant.off = false;
  assistant.askedFor.length = 0;
  active.name = "prod-eu";
  active.stableId = "prod-eu";
  core.getManifest.mockReset().mockResolvedValue({ yaml: LIVE });
  core.applyManifest.mockReset().mockResolvedValue({
    documents: [{ kind: "ConfigMap", name: "web", applied: true }],
    applied: true,
  });
  core.diffManifest.mockReset().mockResolvedValue({ documents: [] });
  core.diffSecret.mockReset().mockResolvedValue({ documents: [] });
  core.validateManifest.mockReset().mockResolvedValue({ valid: true, errors: [] });
  core.deleteResource.mockReset().mockResolvedValue({ ok: true });
  core.getSecret.mockReset().mockResolvedValue({ data: { password: "czNjcmV0" }, annotations: {}, yaml: SECRET });
  core.listCrds.mockReset().mockResolvedValue({ crds: [] });
  core.openApiSchema.mockReset().mockResolvedValue(SCHEMA);
  ask.mockReset();
});

const SECRET = `apiVersion: v1
kind: Secret
metadata:
  name: db
  namespace: checkout
type: Opaque
data:
  password: czNjcmV0
`;

describe("EditResource", () => {
  it.each([ROUTE, "/new/prod-eu"])("keeps the validator stable when lint results rerender the screen: %s", async route => {
    render(<EditResource route={route} />);
    await waitFor(() => expect(latestEditor()?.schemaValidate).toBeDefined());
    const validate = latestEditor().schemaValidate;

    act(() => latestEditor().onDiagnostics!([
      { from: 0, to: 1, line: 1, severity: "error", message: "invalid YAML" },
    ]));

    expect(screen.getByTestId("manifest-status").textContent).toContain("1 problem");
    expect(latestEditor().schemaValidate).toBe(validate);
  });

  it.each([ROUTE, "/new/prod-eu"])("keeps unsaved YAML across a router pause: %s", async route => {
    const props = { route, ported: [], onOpenInClassic: () => {}, onLocked: () => {} };
    const { rerender } = render(<Body {...props} />);
    await waitFor(() => expect(latestEditor()?.value).toBeTruthy());
    act(() => latestEditor().onChange(EDITED));
    rerender(<Body {...props} pausedContext={{ name: "prod-eu", stableId: "prod-eu", key: "prod-eu", cluster: "prod", server: "", isCurrent: false, sourceFile: "", authKind: "token" }} />);
    expect(screen.getByText("prod-eu is paused")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Apply" })).toBeNull();
    rerender(<Body {...props} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(EDITED));
  });

  it("opens on the live manifest, read from the cluster the tab is on", async () => {
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    // A built-in kind needs no CRD lookup, so none is passed.
    expect(core.getManifest).toHaveBeenCalledWith("prod-eu", "ConfigMap", "checkout", "web", undefined, undefined);
    expect(core.listCrds).not.toHaveBeenCalled();
    expect(latestEditor().ariaLabel).toBe("web manifest");
    // Nothing typed yet, so there is nothing to apply.
    expect(screen.getByRole("button", { name: "Apply" })).toHaveProperty("disabled", true);
  });

  it("says it is loading the manifest until the cluster answers", async () => {
    core.getManifest.mockReturnValue(new Promise(() => {}));
    render(<EditResource route={ROUTE} />);
    expect(await screen.findByRole("status", { name: "Loading the manifest" })).toBeTruthy();
  });

  it("offers a Copy control over the manifest", async () => {
    // Asserted at the CALL site, not only in the kit: the prop is this
    // screen's, and dropping it would leave every editor test green. (#656)
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    expect(latestEditor().copy).toBe(true);
    expect(screen.getByRole("button", { name: "Copy" })).toBeDefined();
  });

  it("applies an edited draft only after the reader confirms, and reloads on success", async () => {
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));

    act(() => latestEditor().onChange(EDITED));
    const apply = screen.getByRole("button", { name: "Apply" });
    expect(apply).toHaveProperty("disabled", false);
    await userEvent.click(apply);
    // Nothing has been written yet — the dialog names what will be.
    expect(core.applyManifest).not.toHaveBeenCalled();
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("ConfigMap");
    expect(dialog.textContent).toContain("prod-eu");

    core.getManifest.mockResolvedValue({ yaml: EDITED });
    await userEvent.click(within(dialog).getByRole("button", { name: "Apply" }));
    await waitFor(() => expect(core.applyManifest).toHaveBeenCalledWith("prod-eu", EDITED, false));
    // Applied, and the manifest re-read so the editor shows what is live now.
    expect((await screen.findByRole("status")).textContent).toContain("Applied ConfigMap web");
    await waitFor(() => expect(core.getManifest).toHaveBeenCalledTimes(2));
  });

  it("offers to force an apply another manager's field blocks", async () => {
    // Server-side apply refuses a field someone else owns rather than
    // overwriting it. The screen says whose, and the one way past it.
    core.applyManifest.mockResolvedValueOnce({
      documents: [
        {
          kind: "ConfigMap",
          name: "web",
          applied: false,
          conflict: { managers: ["helm"], fields: [".data.key"], message: "conflict" },
        },
      ],
      applied: false,
    });
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    act(() => latestEditor().onChange(EDITED));
    await userEvent.click(screen.getByRole("button", { name: "Apply" }));
    await userEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Apply" }));

    const banner = await screen.findByRole("alert");
    expect(banner.textContent).toContain("helm");
    expect(banner.textContent).toContain(".data.key");
    await userEvent.click(within(banner).getByRole("button", { name: "Force apply" }));
    await waitFor(() => expect(core.applyManifest).toHaveBeenLastCalledWith("prod-eu", EDITED, true));
  });

  describe("a field that was last set with kubectl", () => {
    const blockedBy = (...managers: string[]) => ({
      documents: [
        { kind: "ConfigMap", name: "web", applied: false, conflict: { managers, fields: [".data.key"], message: "conflict" } },
      ],
      applied: false,
    });
    const liveAt = (currentResourceVersion: string) => ({
      documents: [
        { kind: "ConfigMap", name: "web", namespace: "checkout", exists: true, changed: true, rows: [], currentResourceVersion },
      ],
    });
    const applyEdited = async () => {
      render(<EditResource route={ROUTE} />);
      await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
      act(() => latestEditor().onChange(EDITED));
      await userEvent.click(screen.getByRole("button", { name: "Apply" }));
      await userEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Apply" }));
    };

    it("is said to be taken over before it is", async () => {
      render(<EditResource route={ROUTE} />);
      await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
      act(() => latestEditor().onChange(EDITED));
      await userEvent.click(screen.getByRole("button", { name: "Apply" }));
      expect((await screen.findByRole("dialog")).textContent).toContain("Fields last set with kubectl are taken over");
    });

    it("is taken over by the one Apply, with no Force to press", async () => {
      core.applyManifest.mockResolvedValueOnce(blockedBy("kubectl-create", "kubectl.exe"));
      core.diffManifest.mockResolvedValue(liveAt("100"));
      await applyEdited();
      expect((await screen.findByRole("status")).textContent).toContain("Applied ConfigMap web");
      expect(core.applyManifest.mock.calls).toEqual([
        ["prod-eu", EDITED, false],
        ["prod-eu", EDITED, true],
      ]);
      expect(screen.queryByRole("button", { name: "Force apply" })).toBeNull();
    });

    it("still asks when another tool owns one of the fields too", async () => {
      core.applyManifest.mockResolvedValueOnce(blockedBy("kubectl-create", "helm"));
      core.diffManifest.mockResolvedValue(liveAt("100"));
      await applyEdited();
      expect(await screen.findByRole("button", { name: "Force apply" })).toBeTruthy();
      expect(core.applyManifest).toHaveBeenCalledTimes(1);
    });

    it("still asks when the object changed since the editor read it", async () => {
      // Someone else's kubectl, a minute ago: theirs, not the reader's to lose.
      core.applyManifest.mockResolvedValueOnce(blockedBy("kubectl-edit"));
      core.diffManifest.mockResolvedValue(liveAt("101"));
      await applyEdited();
      expect(await screen.findByRole("button", { name: "Force apply" })).toBeTruthy();
      expect(core.applyManifest).toHaveBeenCalledTimes(1);
    });

    it("still asks when whether it changed could not be read", async () => {
      core.applyManifest.mockResolvedValueOnce(blockedBy("kubectl-edit"));
      core.diffManifest.mockResolvedValue({ error: "connection refused" });
      await applyEdited();
      expect(await screen.findByRole("button", { name: "Force apply" })).toBeTruthy();
      expect(core.applyManifest).toHaveBeenCalledTimes(1);
    });
  });

  it("deletes only after a confirmation that names the resource and the cluster", async () => {
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("web");
    expect(dialog.textContent).toContain("prod-eu");
    expect(core.deleteResource).not.toHaveBeenCalled();

    await userEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() =>
      expect(core.deleteResource).toHaveBeenCalledWith("prod-eu", "ConfigMap", "checkout", "web", undefined, undefined),
    );
    // The tab says what happened rather than showing an editor over nothing.
    expect(await screen.findByText(/ConfigMap web was deleted/)).toBeDefined();
  });

  it("does not call an emptied manifest applied", async () => {
    // Blank YAML applies nothing; the API answers with no documents, which is
    // neither a conflict nor a failure and used to be toasted as a success.
    core.applyManifest.mockResolvedValueOnce({ documents: [], applied: false });
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    act(() => latestEditor().onChange("   \n"));
    // Whitespace alone is not a draft worth applying.
    expect(screen.getByRole("button", { name: "Apply" })).toHaveProperty("disabled", true);
    // A comment-only document reaches the server and comes back empty.
    act(() => latestEditor().onChange("# nothing here\n"));
    await userEvent.click(screen.getByRole("button", { name: "Apply" }));
    await userEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Apply" }));
    expect(await screen.findByText(/Nothing to apply/)).toBeDefined();
    expect(screen.queryByText(/^Applied /)).toBeNull();
    // The draft is kept, not cleared as an applied one would be.
    expect(core.getManifest).toHaveBeenCalledTimes(1);
  });

  it("opens a Secret with its values, editable, read through k8s.getSecret (#1085)", async () => {
    // What the host sends on the ungated read: every value blanked. The
    // editor must not show that, least of all with Apply live beside it.
    core.getManifest.mockResolvedValue({ yaml: 'kind: Secret\ndata:\n  password: ""\n' });
    render(<EditResource route="/edit/prod-eu/Secret/checkout/db" />);
    await waitFor(() => expect(latestEditor()?.value).toBe(SECRET));
    expect(core.getSecret).toHaveBeenCalledWith("prod-eu", "checkout", "db");
    expect(latestEditor().readOnly).not.toBe(true);
    expect(screen.queryByRole("button", { name: "Reveal values" })).toBeNull();
    expect(screen.queryByTestId("secret-redacted")).toBeNull();
  });

  it("diffs a Secret through the gated k8s.diffSecret while the panel is open, so a changed value shows (#1085)", async () => {
    // `k8s.diffManifest` blanks a Secret on both sides, so a changed value
    // came back as an unchanged blank line. It still runs in the background
    // for the "changed elsewhere" check; the audited read runs only while the
    // reader is looking at the diff.
    core.diffManifest.mockResolvedValue({
      documents: [{ kind: "Secret", name: "db", exists: true, changed: false, currentResourceVersion: "1", rows: [{ tag: "same", left: '  password: ""', right: '  password: ""' }] }],
    });
    core.diffSecret.mockResolvedValue({
      documents: [{ kind: "Secret", name: "db", exists: true, changed: true, currentResourceVersion: "1", rows: [{ tag: "replace", left: "  password: czNjcmV0", right: "  password: bmV3LXMzY3JldA==" }] }],
    });
    render(<EditResource route="/edit/prod-eu/Secret/checkout/db" />);
    await waitFor(() => expect(latestEditor()?.value).toBe(SECRET));
    act(() => latestEditor().onChange(SECRET.replace("czNjcmV0", "bmV3LXMzY3JldA==")));
    await waitFor(() => expect(core.diffManifest).toHaveBeenCalled(), { timeout: 3000 });
    expect(core.diffSecret).not.toHaveBeenCalled();

    await userEvent.click(screen.getByRole("button", { name: "Diff" }));
    const panel = await screen.findByRole("complementary", { name: "Diff" });
    await waitFor(() => expect(panel.textContent).toContain("bmV3LXMzY3JldA=="), { timeout: 3000 });
    expect(core.diffSecret).toHaveBeenCalledWith("prod-eu", "checkout", "db", expect.stringContaining("bmV3LXMzY3JldA=="));
  });

  it("says it is comparing while a Secret's gated diff is on its way, not the blanked 'unchanged' (#1085)", async () => {
    // The background diff blanks the values, so a changed value reads as an
    // unchanged line. Shown under the open panel until the gated diff came
    // back, it told the reader nothing would change.
    core.diffManifest.mockResolvedValue({
      documents: [{ kind: "Secret", name: "db", exists: true, changed: false, currentResourceVersion: "1", rows: [{ tag: "same", left: '  password: ""', right: '  password: ""' }] }],
    });
    core.diffSecret.mockImplementation(() => new Promise(() => {}));
    render(<EditResource route="/edit/prod-eu/Secret/checkout/db" />);
    await waitFor(() => expect(latestEditor()?.value).toBe(SECRET));
    act(() => latestEditor().onChange(SECRET.replace("czNjcmV0", "bmV3LXMzY3JldA==")));
    await waitFor(() => expect(core.diffManifest).toHaveBeenCalled(), { timeout: 3000 });
    await waitFor(() => expect(screen.queryByText("Not compared")).toBeNull());

    await userEvent.click(screen.getByRole("button", { name: "Diff" }));
    const panel = await screen.findByRole("complementary", { name: "Diff" });
    expect(panel.textContent).not.toContain('password: ""');
    expect(within(panel).getByText("Comparing with the cluster")).toBeDefined();
    await waitFor(() => expect(core.diffSecret).toHaveBeenCalled(), { timeout: 3000 });
    expect(panel.textContent).not.toContain('password: ""');
  });

  it("says a Secret could not be read, rather than opening a blanked manifest to edit", async () => {
    core.getManifest.mockResolvedValue({ yaml: 'kind: Secret\ndata:\n  password: ""\n' });
    core.getSecret.mockResolvedValue({ error: "secrets \"db\" is forbidden" });
    render(<EditResource route="/edit/prod-eu/Secret/checkout/db" />);
    await waitFor(() => expect(document.body.textContent).toContain("forbidden"));
    expect(latestEditor()?.value ?? "").not.toContain("password");
  });

  it("resolves a custom kind's group before reading its manifest", async () => {
    // `k8s.getManifest` knows the built-in kinds and has to be told about any
    // other; every custom resource opened to an error until the editor asked.
    core.listCrds.mockResolvedValue({
      crds: [{ name: "widgets.acme.io", group: "acme.io", version: "v1", kind: "Widget", plural: "widgets", namespaced: true }],
    });
    core.getManifest.mockResolvedValue({ yaml: "apiVersion: acme.io/v1\nkind: Widget\nmetadata:\n  name: w1\n" });
    render(<EditResource route="/edit/prod-eu/Widget/checkout/w1" />);
    await waitFor(() => expect(latestEditor()?.value).toContain("kind: Widget"));
    expect(core.getManifest).toHaveBeenCalledWith("prod-eu", "Widget", "checkout", "w1", undefined, {
      group: "acme.io",
      version: "v1",
      plural: "widgets",
    });
    // And Delete is told the same group, version and plural.
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    await userEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Delete" }));
    await waitFor(() =>
      expect(core.deleteResource).toHaveBeenCalledWith("prod-eu", "Widget", "checkout", "w1", undefined, {
        group: "acme.io",
        version: "v1",
        plural: "widgets",
      }),
    );
  });

  it("keeps the cluster it opened on when the rail moves, and asks before writing there", async () => {
    const { rerender } = render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    act(() => latestEditor().onChange(EDITED));

    // The rail moves on to another cluster. The tab is not re-pointed: the
    // draft stays, nothing is re-read, and the write is still aimed at the
    // cluster the tab opened on.
    active.name = "staging";
    active.stableId = "staging";
    rerender(<EditResource route={ROUTE} />);
    expect(latestEditor().value).toBe(EDITED);
    expect(core.getManifest).toHaveBeenCalledTimes(1);

    await userEvent.click(screen.getByRole("button", { name: "Apply" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("still runs against prod-eu, not staging");
    // Unacknowledged, the apply is refused and the dialog stays on the question.
    await userEvent.click(within(dialog).getByRole("button", { name: "Apply" }));
    expect(core.applyManifest).not.toHaveBeenCalled();
    expect(screen.getByRole("dialog").textContent).toContain("This runs on prod-eu, not staging");

    await userEvent.click(within(dialog).getByRole("checkbox"));
    await userEvent.click(within(dialog).getByRole("button", { name: "Apply" }));
    await waitFor(() => expect(core.applyManifest).toHaveBeenCalledWith("prod-eu", EDITED, false));
  });

  it("edits the cluster named in the route, not the one the rail is on", async () => {
    // Edit picked on staging while the rail — and perhaps another editor tab
    // for the same-named resource — is on prod-eu. The route carries the
    // cluster, so this is its own tab, pinned to staging from the first read.
    render(<EditResource route="/edit/staging/ConfigMap/checkout/web" />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    expect(core.getManifest).toHaveBeenCalledWith("staging", "ConfigMap", "checkout", "web", undefined, undefined);
    act(() => latestEditor().onChange(EDITED));
    await userEvent.click(screen.getByRole("button", { name: "Apply" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("still runs against staging, not prod-eu");
  });

  it("shows the diff in its own column, with long unchanged runs behind a counted gap", async () => {
    // A manifest diff is almost all unchanged lines — one
    // last-applied-configuration annotation is a thousand characters on one
    // line — so the panel used to bury the one changed line in the document
    // around it, wrapped, in a 360px rail.
    const same = (text: string) => ({ tag: "same", left: text, right: text });
    const rows = [
      ...Array.from({ length: 30 }, (_, i) => same(`  line ${i}`)),
      { tag: "replace", left: "  key: value", right: "  key: changed" },
      ...Array.from({ length: 30 }, (_, i) => same(`  tail ${i}`)),
    ];
    core.diffManifest.mockResolvedValue({
      documents: [{ kind: "ConfigMap", name: "web", exists: true, changed: true, currentResourceVersion: "100", rows }],
    });
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    act(() => latestEditor().onChange(EDITED));
    await userEvent.click(screen.getByRole("button", { name: "Diff" }));

    // Its own column, not a section of the analysis rail.
    const panel = await screen.findByRole("complementary", { name: "Diff" });
    expect(within(screen.getByRole("complementary", { name: "Analysis" })).queryByText(/unchanged/)).toBeNull();
    // The change and its context are shown; the rest is a counted gap.
    const gaps = await within(panel).findAllByRole(
      "button",
      { name: /unchanged lines/ },
      { timeout: 3000 },
    );
    expect(gaps).toHaveLength(2);
    expect(gaps[0].textContent).toContain("27");
    expect(panel.textContent).toContain("key: changed");
    expect(panel.textContent).not.toContain("line 0");
    // And what the whole document costs, counted.
    expect(panel.textContent).toContain("+1");

    // A gap opens where it stands.
    await userEvent.click(gaps[0]);
    expect(panel.textContent).toContain("line 0");
  });
  it("says when the comparison failed, rather than showing no changes", async () => {
    // A dry run that is forbidden, or times out, used to come back as an
    // empty diff — "No changes." one click before Apply, and no "changed
    // elsewhere" check either.
    core.diffManifest.mockResolvedValue({ error: 'configmaps "web" is forbidden: cannot dry-run' });
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    act(() => latestEditor().onChange(EDITED));
    await userEvent.click(screen.getByRole("button", { name: "Diff" }));
    expect(await screen.findByText("Could not compare with the cluster", {}, { timeout: 3000 })).toBeDefined();
    expect(screen.queryByText("No changes")).toBeNull();
    // And the header says so, whether or not the panel is open.
    expect(screen.getByText("Not compared")).toBeDefined();
  });

  it("lists the lint pass's findings beside the editor, and calls the draft valid when there are none", async () => {
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    const sidebar = screen.getByRole("complementary", { name: "Analysis" });
    // What the editor's linter found — syntax, then the server-side dry run
    // — arrives through one callback and is listed with its line.
    act(() =>
      latestEditor().onDiagnostics!([
        { from: 60, to: 70, line: 7, severity: "error", message: 'unknown field "immutble"' },
      ]),
    );
    expect(within(sidebar).getByText('unknown field "immutble"')).toBeDefined();
    expect(within(sidebar).getByText("L7")).toBeDefined();
    expect(screen.getByTestId("manifest-status").textContent).toContain("1 problem");

    act(() => latestEditor().onDiagnostics!([]));
    expect(screen.getByTestId("manifest-status").textContent).toContain("valid");
    expect(within(sidebar).getByText(/No problems/).textContent).toContain("dry run");
  });

  it("says what the schema allows where the cursor is, and completes from the same schema", async () => {
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    // Schema loading follows the manifest update in a separate effect.
    await waitFor(() => expect(core.openApiSchema).toHaveBeenCalledWith("prod-eu", "v1", "ConfigMap"));
    const sidebar = screen.getByRole("complementary", { name: "Analysis" });
    // Cursor at the top: the top-level keys, with type and description.
    expect(await within(sidebar).findByText("immutable")).toBeDefined();
    expect(within(sidebar).getByText("Data contains the configuration data")).toBeDefined();

    // Cursor inside metadata: its keys, and the path in the heading.
    act(() => latestEditor().onCursorChange!(LIVE.indexOf("  name: web") + 4));
    expect(await within(sidebar).findByText("namespace")).toBeDefined();
    expect(within(sidebar).getByText("metadata")).toBeDefined();
    expect(within(sidebar).queryByText("immutable")).toBeNull();

    // The editor's completion popup is fed from the same schema.
    expect(typeof latestEditor().completions).toBe("function");
  });

  it("tells a schema the cluster would not hand over apart from one it does not have", async () => {
    // Secret is a built-in kind; the cluster certainly has a schema for it.
    // Saying "this cluster publishes no schema for Secret" when the lookup
    // itself failed is a confident wrong answer, and it hid a backend bug
    // that made every lookup fail.
    core.openApiSchema.mockResolvedValue({ error: "the openapi document could not be read" });
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    const sidebar = screen.getByRole("complementary", { name: "Analysis" });
    expect(await within(sidebar).findByText(/Could not read ConfigMap's schema/)).toBeDefined();
    // The reason travels with it, through the same friendly-error copy every
    // other failure on this screen uses.
    expect(within(sidebar).getByText(/openapi document could not be read/)).toBeDefined();
    expect(within(sidebar).queryByText(/publishes no schema/)).toBeNull();

    // And it can be asked again: the failure may have been the cluster.
    core.openApiSchema.mockResolvedValue({ key: "cm", schemas: { cm: { type: "object", properties: { data: { type: "object", description: "Data." } } } } });
    await userEvent.click(within(sidebar).getByRole("button", { name: "Try again" }));
    expect(await within(sidebar).findByText("data")).toBeDefined();
  });

  it("says a kind the cluster serves no schema for is exactly that", async () => {
    // The other fact: the document came back and declares nothing of this
    // kind — a CRD that ships no schema of its own.
    core.openApiSchema.mockResolvedValue({ key: null, schemas: {} });
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    const sidebar = screen.getByRole("complementary", { name: "Analysis" });
    expect(await within(sidebar).findByText(/publishes no schema for ConfigMap/)).toBeDefined();
    expect(within(sidebar).queryByRole("button", { name: "Try again" })).toBeNull();
  });
  it("runs a dry run on demand, shows the verdict, and retires it when the draft changes", async () => {
    core.validateManifest.mockResolvedValue({
      valid: false,
      errors: [{ docIndex: 0, message: "metadata.name: Invalid value: too long" }],
    });
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    await userEvent.click(screen.getByRole("button", { name: "Dry run" }));
    const verdict = await screen.findByTestId("dry-run-verdict");
    expect(verdict.textContent).toContain("Dry run failed");
    expect(verdict.textContent).toContain("Invalid value: too long");
    expect(core.validateManifest).toHaveBeenCalledWith("prod-eu", LIVE);

    // The verdict was about that text; typing makes it stale, so it goes.
    act(() => latestEditor().onChange(EDITED));
    expect(screen.queryByTestId("dry-run-verdict")).toBeNull();

    core.validateManifest.mockResolvedValue({ valid: true, errors: [] });
    await userEvent.click(screen.getByRole("button", { name: "Dry run" }));
    expect((await screen.findByTestId("dry-run-verdict")).textContent).toContain("Dry run passed");
  });

  it("offers no Review where the AI Assistant may not act on the pinned cluster (#968)", async () => {
    assistant.off = true;
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    expect(screen.queryByRole("button", { name: "Review" })).toBeNull();
    // Asked about the cluster the editor is pinned to, not the rail's.
    expect(assistant.askedFor).toContain("prod-eu");
  });

  it("hands the draft to the assistant for review, naming the cluster it is bound for", async () => {
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    act(() => latestEditor().onChange(EDITED));
    await userEvent.click(screen.getByRole("button", { name: "Review" }));
    expect(ask).toHaveBeenCalledTimes(1);
    const question = ask.mock.calls[0][0] as string;
    expect(question).toContain("ConfigMap web");
    expect(question).toContain("prod-eu");
    expect(question).toContain("key: changed");
  });

  it("reverts the draft to the live manifest", async () => {
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    act(() => latestEditor().onChange(EDITED));
    expect(latestEditor().value).toBe(EDITED);
    await userEvent.click(screen.getByRole("button", { name: "Revert" }));
    await waitFor(() => expect(latestEditor().value).toBe(LIVE));
    expect(core.getManifest).toHaveBeenCalledTimes(2);
  });

  it("takes a conflict down once the draft that caused it changes", async () => {
    core.applyManifest.mockResolvedValueOnce({
      documents: [
        {
          kind: "ConfigMap",
          name: "web",
          applied: false,
          conflict: { managers: ["helm"], fields: [".data.key"], message: "conflict" },
        },
      ],
      applied: false,
    });
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    act(() => latestEditor().onChange(EDITED));
    await userEvent.click(screen.getByRole("button", { name: "Apply" }));
    await userEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Apply" }));
    await screen.findByRole("alert");

    // Force applies what is in the editor, so a banner left over an edited
    // draft would force text no plain apply had described. Typing takes it
    // down, Force with it.
    act(() => latestEditor().onChange(EDITED.replace("changed", "changed-again")));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("button", { name: "Force apply" })).toBeNull();
    // Back to the conflicted text, and the banner is back: it is that text's.
    act(() => latestEditor().onChange(EDITED));
    expect(screen.getByRole("alert").textContent).toContain("helm");
  });

  it("opens a custom kind that shares a built-in's name under its own group, not as the built-in", async () => {
    core.listCrds.mockResolvedValue({
      crds: [
        { name: "deployments.acme.io", group: "acme.io", version: "v1", kind: "Deployment", plural: "deployments", namespaced: true },
      ],
    });
    core.getManifest.mockResolvedValue({ yaml: "apiVersion: acme.io/v1\nkind: Deployment\nmetadata:\n  name: api\n" });
    render(<EditResource route="/edit/prod-eu/acme.io%2FDeployment/checkout/api" />);
    await waitFor(() => expect(latestEditor()?.value).toContain("acme.io/v1"));
    expect(core.getManifest).toHaveBeenCalledWith("prod-eu", "Deployment", "checkout", "api", undefined, {
      group: "acme.io",
      version: "v1",
      plural: "deployments",
    });
    // And Delete reaches this group's object, not the built-in Deployment of
    // the same name.
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    await userEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Delete" }));
    await waitFor(() =>
      expect(core.deleteResource).toHaveBeenCalledWith("prod-eu", "Deployment", "checkout", "api", undefined, {
        group: "acme.io",
        version: "v1",
        plural: "deployments",
      }),
    );
  });

  it("says when the manifest could not be read, instead of an empty editor", async () => {
    core.getManifest.mockResolvedValue({ error: 'configmaps "web" is forbidden' });
    render(<EditResource route={ROUTE} />);
    expect(await screen.findByText(/Could not load ConfigMap web/)).toBeDefined();
    expect(editors).toHaveLength(0);
  });

  it("refuses a route that does not name a resource", () => {
    render(<EditResource route="/edit/web" />);
    expect(screen.getByText(/does not name a resource/)).toBeDefined();
  });
});

describe("EditResource on /new", () => {
  it("creates on the cluster named in the route, and asks first when the rail is elsewhere", async () => {
    // New pressed on staging's list opens /new/staging; the rail is on
    // prod-eu. The draft is staging's, and the gate says so before Create.
    render(<EditResource route="/new/staging" />);
    await waitFor(() => expect(latestEditor()?.value).toBe(TEMPLATES.Deployment("default")));
    await userEvent.click(screen.getByRole("button", { name: "Create" }));
    expect(core.applyManifest).not.toHaveBeenCalled();
    expect(screen.getByText(/still runs against staging, not prod-eu/)).toBeDefined();
    await userEvent.click(screen.getByRole("checkbox"));
    await userEvent.click(screen.getByRole("button", { name: "Create" }));
    await waitFor(() =>
      expect(core.applyManifest).toHaveBeenCalledWith("staging", TEMPLATES.Deployment("default"), false),
    );
  });

  it("starts from a template in the picked namespace, and creates with one click", async () => {
    render(<EditResource route="/new" />);
    await waitFor(() => expect(latestEditor()?.value).toBe(TEMPLATES.Deployment("default")));
    expect(screen.getByRole("heading", { name: "New resource" })).toBeDefined();

    await userEvent.click(screen.getByRole("button", { name: "Create" }));
    await waitFor(() =>
      expect(core.applyManifest).toHaveBeenCalledWith("prod-eu", TEMPLATES.Deployment("default"), false),
    );
    expect((await screen.findByRole("status")).textContent).toContain("Created ConfigMap web");
  });

  it("offers a Copy control over the draft", async () => {
    render(<EditResource route="/new" />);
    await waitFor(() => expect(latestEditor()?.value).toBe(TEMPLATES.Deployment("default")));
    expect(latestEditor().copy).toBe(true);
    expect(screen.getByRole("button", { name: "Copy" })).toBeDefined();
  });

  it("swaps the draft when a different template is picked", async () => {
    render(<EditResource route="/new" />);
    await waitFor(() => expect(latestEditor()?.value).toBe(TEMPLATES.Deployment("default")));
    // The design's picker, not a native select: open the trigger, choose a row.
    await pick("Template", "ConfigMap");
    await waitFor(() => expect(latestEditor()?.value).toBe(TEMPLATES.ConfigMap("default")));
    // And the namespace follows the picker while the draft is still the
    // template's.
    await pick("Namespace", "payments");
    await waitFor(() => expect(latestEditor()?.value).toBe(TEMPLATES.ConfigMap("payments")));
  });
});

/**
 * On a protected cluster (#101) every write from the editor asks for the
 * cluster's name. Apply and Delete already confirm through the gate; Force
 * apply and Create had no confirm, and get one that carries it.
 */
describe("EditResource on a protected cluster (#101)", () => {
  const PROD_EU: ClusterContext = { name: "prod-eu", stableId: "prod-eu", key: "prod-eu", cluster: "prod", server: "", isCurrent: true, sourceFile: "", authKind: "token" };
  const typedIn = (dialog: HTMLElement) => within(dialog).getByRole("textbox", { name: "Type prod-eu to confirm" }) as HTMLInputElement;

  beforeEach(() => {
    setContexts([PROD_EU]);
    store.setState(defaultState([PROD_EU]));
    store.setWorkspaceProtected(store.getState().currentId, true);
  });
  afterEach(() => {
    resetContexts();
    store.setState(defaultState([]));
  });

  it("applies nothing from the Apply confirm until the name is typed", async () => {
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    act(() => latestEditor().onChange(EDITED));
    await userEvent.click(screen.getByRole("button", { name: "Apply" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText("prod-eu is protected (workspace Default).")).toBeTruthy();

    await userEvent.click(within(dialog).getByRole("button", { name: "Apply" }));
    expect(core.applyManifest).not.toHaveBeenCalled();
    expect(within(screen.getByRole("dialog")).getByText("Type prod-eu to confirm.")).toBeTruthy();

    await userEvent.type(typedIn(dialog), "prod-eu");
    await userEvent.click(within(dialog).getByRole("button", { name: "Apply" }));
    await waitFor(() => expect(core.applyManifest).toHaveBeenCalledWith("prod-eu", EDITED, false));
  });

  it("deletes nothing from the Delete confirm until the name is typed", async () => {
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog");

    await userEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    expect(core.deleteResource).not.toHaveBeenCalled();
    expect(within(dialog).getByText("Type prod-eu to confirm.")).toBeTruthy();

    await userEvent.type(typedIn(dialog), "prod-eu");
    await userEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(core.deleteResource).toHaveBeenCalledWith("prod-eu", "ConfigMap", "checkout", "web", undefined, undefined));
  });

  it("puts Force apply behind its own confirm, asking for the name afresh", async () => {
    core.applyManifest.mockResolvedValueOnce({
      documents: [
        { kind: "ConfigMap", name: "web", applied: false, conflict: { managers: ["helm"], fields: [".data.key"], message: "conflict" } },
      ],
      applied: false,
    });
    render(<EditResource route={ROUTE} />);
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    act(() => latestEditor().onChange(EDITED));
    await userEvent.click(screen.getByRole("button", { name: "Apply" }));
    const apply = await screen.findByRole("dialog");
    await userEvent.type(typedIn(apply), "prod-eu");
    await userEvent.click(within(apply).getByRole("button", { name: "Apply" }));

    const banner = await screen.findByRole("alert");
    await userEvent.click(within(banner).getByRole("button", { name: "Force apply" }));
    const force = await screen.findByRole("dialog");
    expect(within(force).getByText("Force apply?")).toBeTruthy();
    // The name was typed for the plain apply; forcing is its own question.
    expect(typedIn(force).value).toBe("");

    await userEvent.click(within(force).getByRole("button", { name: "Force apply" }));
    expect(core.applyManifest).toHaveBeenCalledTimes(1);
    expect(within(force).getByText("Type prod-eu to confirm.")).toBeTruthy();

    await userEvent.type(typedIn(force), "prod-eu");
    await userEvent.click(within(force).getByRole("button", { name: "Force apply" }));
    await waitFor(() => expect(core.applyManifest).toHaveBeenLastCalledWith("prod-eu", EDITED, true));
  });

  it("puts Create behind a confirm, and draws no field on the page itself", async () => {
    render(<EditResource route="/new/prod-eu" />);
    await waitFor(() => expect(latestEditor()?.value).toBe(TEMPLATES.Deployment("default")));
    // The question is Create's confirm's, not the page's.
    expect(screen.queryByRole("textbox", { name: "Type prod-eu to confirm" })).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: "Create" }));
    const dialog = await screen.findByRole("dialog");
    expect(core.applyManifest).not.toHaveBeenCalled();

    await userEvent.click(within(dialog).getByRole("button", { name: "Create" }));
    expect(core.applyManifest).not.toHaveBeenCalled();
    expect(within(dialog).getByText("Type prod-eu to confirm.")).toBeTruthy();

    await userEvent.type(typedIn(dialog), "prod-eu");
    await userEvent.click(within(dialog).getByRole("button", { name: "Create" }));
    await waitFor(() =>
      expect(core.applyManifest).toHaveBeenCalledWith("prod-eu", TEMPLATES.Deployment("default"), false),
    );
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });
});

/**
 * The lock screen replaces the tabs, so locking unmounts the editor and
 * unlocking mounts it again (#367).
 */
describe("a manifest behind the lock screen", () => {
  const LIVE_101 = LIVE.replace('"100"', '"101"');

  function open(route: string) {
    store.setState(defaultState([]));
    store.openTab(route);
    const { tabs, activeId } = store.currentWorkspace();
    const tab = tabs.find((t) => t.id === activeId)!;
    return () => {
      editors.length = 0;
      return render(
        <TabScope.Provider value={tab.id}>
          <EditResource route={tab.route} />
        </TabScope.Provider>,
      );
    };
  }

  /** The editor with an unsaved change in it. */
  async function edited() {
    const mount = open(ROUTE);
    const view = mount();
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
    act(() => latestEditor().onChange(EDITED));
    return { mount, view };
  }
  const applyButton = () => screen.getByRole("button", { name: "Apply" });

  it("comes back as it was typed", async () => {
    const { mount, view } = await edited();
    view.unmount();
    mount();
    await waitFor(() => expect(applyButton()).toHaveProperty("disabled", false));
    expect(latestEditor().value).toBe(EDITED);
  });

  it("still says the object changed while it was locked", async () => {
    const { mount, view } = await edited();
    view.unmount();
    core.getManifest.mockResolvedValue({ yaml: LIVE_101 });
    core.diffManifest.mockResolvedValue({
      documents: [{ kind: "ConfigMap", name: "web", currentResourceVersion: "101", current: "", proposed: "" }],
    });
    mount();
    expect(await screen.findByText("Changed elsewhere", {}, { timeout: 3000 })).toBeTruthy();
  });

  it("starts from the live manifest again after Revert", async () => {
    const { mount, view } = await edited();
    await userEvent.click(screen.getByRole("button", { name: "Revert" }));
    view.unmount();
    mount();
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE));
  });

  it("does not bring back a draft whose apply finished behind the lock", async () => {
    const { mount, view } = await edited();
    let answer!: (out: unknown) => void;
    core.applyManifest.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    await userEvent.click(applyButton());
    await userEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Apply" }));
    view.unmount();
    await act(async () => answer({ documents: [{ kind: "ConfigMap", name: "web" }] }));
    core.getManifest.mockResolvedValue({ yaml: LIVE_101 });
    mount();
    await waitFor(() => expect(latestEditor()?.value).toBe(LIVE_101));
  });

  /** Apply or Delete confirmed and still running, then a lock and an unlock. */
  async function slow(button: "Apply" | "Delete", call: typeof core.applyManifest) {
    const { mount, view } = await edited();
    let answer!: (out: unknown) => void;
    call.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    await userEvent.click(screen.getByRole("button", { name: button }));
    await userEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: button }));
    await waitFor(() => expect(call).toHaveBeenCalled());
    view.unmount();
    mount();
    await waitFor(() => expect(applyButton()).toHaveProperty("disabled", false));
    return answer;
  }
  const NEWER = EDITED.replace("key: changed", "key: changed again");

  it.each([
    ["Apply", core.applyManifest, { documents: [{ kind: "ConfigMap", name: "web" }] }],
    ["Delete", core.deleteResource, { ok: true }],
  ] as const)("keeps text typed after the unlock when an earlier %s finishes", async (button, call, out) => {
    const answer = await slow(button, call);
    act(() => latestEditor().onChange(NEWER));
    await act(async () => answer(out));
    expect(latestEditor().value).toBe(NEWER);
  });

  it("reads the manifest again when an apply finishes after the unlock", async () => {
    const answer = await slow("Apply", core.applyManifest);
    core.getManifest.mockResolvedValue({ yaml: LIVE_101 });
    await act(async () => answer({ documents: [{ kind: "ConfigMap", name: "web" }] }));
    await waitFor(() => expect(latestEditor().value).toBe(LIVE_101));
  });

  it("shows the draft and a retry when the manifest cannot be read after unlocking", async () => {
    const { mount, view } = await edited();
    view.unmount();
    core.getManifest.mockResolvedValueOnce({ error: "connection refused" });
    mount();
    expect(await screen.findByText(/Could not load ConfigMap web/)).toBeTruthy();
    expect(latestEditor()?.value).toBe(EDITED);
    expect(applyButton()).toHaveProperty("disabled", true);
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(applyButton()).toHaveProperty("disabled", false));
    expect(latestEditor().value).toBe(EDITED);
  });

  it("drops the draft of a resource deleted from the editor", async () => {
    const { mount, view } = await edited();
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    await userEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Delete" }));
    await screen.findByText("ConfigMap web was deleted");
    view.unmount();
    core.getManifest.mockResolvedValue({ error: "not found" });
    mount();
    expect(await screen.findByText(/Could not load ConfigMap web/)).toBeTruthy();
    expect(editors).toHaveLength(0);
  });

  it("brings a new resource back with its template and namespace", async () => {
    const mount = open("/new/prod-eu");
    const view = mount();
    await pick("Template", "Service");
    await pick("Namespace", "payments");
    act(() => latestEditor().onChange("kind: Service # mine"));
    view.unmount();
    mount();
    expect(latestEditor().value).toBe("kind: Service # mine");
    expect(screen.getByRole("combobox", { name: "Template" }).textContent).toContain("Service");
    expect(screen.getByRole("combobox", { name: "Namespace" }).textContent).toContain("payments");
  });

  it("keeps the cluster a bare /new was opened on", async () => {
    const mount = open("/new");
    const view = mount();
    act(() => latestEditor().onChange("kind: Service # mine"));
    view.unmount();
    const before = { ...active };
    Object.assign(active, { name: "prod-us", stableId: "prod-us", key: "prod-us" });
    try {
      mount();
      await userEvent.click(screen.getByRole("button", { name: "Dry run" }));
      expect(core.validateManifest).toHaveBeenLastCalledWith("prod-eu", "kind: Service # mine");
    } finally {
      Object.assign(active, before);
    }
  });
});
