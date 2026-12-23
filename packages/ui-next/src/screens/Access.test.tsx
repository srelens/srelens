import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { SubjectAccess } from "@srelens/core";

const core = vi.hoisted(() => ({ rbacSubjects: vi.fn(), subjectAccess: vi.fn() }));
vi.mock("@srelens/core", async (orig) => ({
  ...(await orig<typeof import("@srelens/core")>()),
  rbacSubjects: core.rbacSubjects,
  subjectAccess: core.subjectAccess,
}));

const cluster = vi.hoisted(() => ({ name: "prod" }));
vi.mock("../lib/clusters", async (orig) => ({
  ...(await orig<typeof import("../lib/clusters")>()),
  useActiveContext: () => ({ name: cluster.name, stableId: cluster.name, key: cluster.name }),
}));

const tabs = vi.hoisted(() => ({ openTab: vi.fn(), paused: [] as string[] }));
vi.mock("../lib/tabsStore", async (orig) => ({
  ...(await orig<typeof import("../lib/tabsStore")>()),
  openTab: tabs.openTab,
  useTabs: () => ({ workspace: { pausedClusters: tabs.paused } }),
}));

import { Access } from "./Access";

// The pickers are Radix poppers; these are the stubs jsdom lacks for them.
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

const SUBJECTS = [
  { kind: "ServiceAccount", name: "builder", namespace: "ci" },
  { kind: "ServiceAccount", name: "builder", namespace: "prod" },
  { kind: "User", name: "ana", namespace: null },
  { kind: "Group", name: "ops", namespace: null },
];

function access(over: Partial<SubjectAccess> = {}): SubjectAccess {
  return {
    grants: [
      {
        kind: "ClusterRoleBinding", name: "discovery", namespace: null,
        roleKind: "ClusterRole", roleName: "system:discovery", roleState: "found",
        matched: [{ kind: "Group", name: "system:authenticated", namespace: null }],
      },
      {
        kind: "RoleBinding", name: "deploy", namespace: "ci",
        roleKind: "Role", roleName: "deployer", roleState: "found",
        matched: [{ kind: "ServiceAccount", name: "builder", namespace: "ci" }],
      },
      {
        kind: "RoleBinding", name: "old", namespace: "ci",
        roleKind: "Role", roleName: "gone", roleState: "missing",
        matched: [{ kind: "ServiceAccount", name: "builder", namespace: "ci" }],
      },
    ],
    permissions: [
      { namespace: null, group: "", resource: "", resourceNames: [], url: "/healthz", verbs: [{ verb: "get", grants: [0] }] },
      {
        namespace: "ci", group: "apps", resource: "deployments", resourceNames: [], url: null,
        verbs: [{ verb: "deletecollection", grants: [1] }, { verb: "get", grants: [1] }],
      },
      { namespace: "ci", group: "", resource: "secrets", resourceNames: ["tls"], url: null, verbs: [{ verb: "*", grants: [1] }] },
    ],
    unread: [],
    ...over,
  };
}

beforeEach(() => {
  cluster.name = "prod";
  tabs.paused = [];
  tabs.openTab.mockReset();
  core.rbacSubjects.mockReset().mockResolvedValue({ subjects: SUBJECTS, unread: [] });
  core.subjectAccess.mockReset().mockResolvedValue({ access: access() });
});

const user = userEvent.setup();

async function pick(name: RegExp) {
  await user.click(await screen.findByRole("combobox", { name: "Subject" }));
  await user.click(await screen.findByRole("option", { name }));
}

async function row(text: RegExp) {
  const cell = await screen.findByText(text);
  return within(cell.closest("tr") as HTMLElement);
}

describe("Access", () => {
  it("asks for nothing until a subject is chosen", async () => {
    render(<Access route="/access" />);
    expect(await screen.findByText("Choose a ServiceAccount")).toBeDefined();
    expect(core.subjectAccess).not.toHaveBeenCalled();
  });

  it("says the subjects are on their way, rather than asking for one of none", () => {
    core.rbacSubjects.mockReturnValue(new Promise(() => {}));
    render(<Access route="/access" />);
    expect(screen.getByRole("status", { name: "Listing subjects" })).toBeDefined();
    expect(screen.queryByText("Choose a ServiceAccount")).toBeNull();
    expect(screen.queryByRole("combobox", { name: "Subject" })).toBeNull();
  });

  it("tells two ServiceAccounts with one name apart by namespace", async () => {
    render(<Access route="/access" />);
    await pick(/^prod\/builder/);
    await waitFor(() => expect(core.subjectAccess).toHaveBeenCalledWith("prod", SUBJECTS[1], []));
  });

  it("shows each resource with its scope, verbs and the binding that grants it", async () => {
    render(<Access route="/access" />);
    await pick(/^ci\/builder/);
    const deployments = await row(/^deployments$/);
    expect(deployments.getByText("apps")).toBeDefined();
    expect(deployments.getByText("ci")).toBeDefined();
    expect(deployments.getByTitle("get: granted by deploy")).toBeDefined();
    expect(deployments.queryByTitle(/^delete:/)).toBeNull();
    // A verb with no column of its own is still named.
    expect(deployments.getByText("deletecollection")).toBeDefined();
    await user.click(deployments.getByRole("button", { name: "Open RoleBinding deploy" }));
    expect(tabs.openTab).toHaveBeenCalledWith("/k/prod/RoleBinding/ci/deploy", { clusterName: "prod" });
  });

  it("marks every verb for a wildcard, and says when only named objects are covered", async () => {
    render(<Access route="/access" />);
    await pick(/^ci\/builder/);
    const secrets = await row(/^secrets$/);
    expect(secrets.getByTitle("get: granted by deploy")).toBeDefined();
    expect(secrets.getByTitle("delete: granted by deploy")).toBeDefined();
    expect(secrets.getByText("every verb")).toBeDefined();
    // By name too: a server-side apply creates the object it names.
    expect(secrets.getByTitle("create: granted by deploy")).toBeDefined();
    // On the API group's own line: the table sizes its scroll area from a few
    // rows, so a taller row makes the scrollbar jump.
    expect(secrets.getByTitle(/ · only tls/).textContent).toMatch(/ · only tls/);
  });

  it("names the whole cluster as a scope, and lists a URL as one", async () => {
    render(<Access route="/access" />);
    await pick(/^ci\/builder/);
    const url = await row(/^\/healthz$/);
    expect(url.getByText("Whole cluster")).toBeDefined();
    expect(url.getByText("URL")).toBeDefined();
  });

  it("lists the bindings with their roles, how each applies, and a role that is gone", async () => {
    render(<Access route="/access" />);
    await pick(/^ci\/builder/);
    await user.click(await screen.findByRole("tab", { name: "Bindings (3)" }));
    const discovery = await row(/^discovery$/);
    expect(discovery.getByText("through group system:authenticated")).toBeDefined();
    await user.click(discovery.getByRole("button", { name: "Open ClusterRole system:discovery" }));
    expect(tabs.openTab).toHaveBeenCalledWith("/k/prod/ClusterRole/-/system%3Adiscovery", { clusterName: "prod" });
    const old = await row(/^old$/);
    expect(old.getByText("Role not found")).toBeDefined();
    // There is nothing to open.
    expect(old.queryByRole("button", { name: /Open Role gone/ })).toBeNull();
    expect(old.getByText("named directly")).toBeDefined();
  });

  // Every ServiceAccount holds the same dozen discovery URLs, and in the
  // API's own order they fill the first screen of every answer.
  it("puts what this subject is granted above what every account is", async () => {
    render(<Access route="/access" />);
    await pick(/^ci\/builder/);
    await screen.findByText(/^deployments$/);
    const text = document.querySelector("tbody")!.textContent!;
    const order = ["Granted to this subject", "deployments", "secrets", "Granted through a built-in group", "/healthz"];
    const at = order.map((word) => text.indexOf(word));
    expect(at).not.toContain(-1);
    expect(at).toEqual([...at].sort((a, b) => a - b));
  });

  it("counts a Group's own binding as naming it, not as coming through a group", async () => {
    const grant = { ...access().grants[0], matched: [{ kind: "Group" as const, name: "ops", namespace: null }] };
    core.subjectAccess.mockResolvedValue({
      access: access({ grants: [grant], permissions: [access().permissions[0]] }),
    });
    render(<Access route="/access" />);
    await user.click(await screen.findByRole("radio", { name: "Groups" }));
    await pick(/^ops/);
    expect(await screen.findByText("Granted to this subject")).toBeDefined();
    expect(screen.queryByText("Granted through a built-in group")).toBeNull();
    await user.click(screen.getByRole("tab", { name: "Bindings (1)" }));
    expect(screen.getByText("named directly")).toBeDefined();
  });

  // Cluster-admin through a group the reader added is the finding, not a default.
  it("counts a group the reader added as the subject's own", async () => {
    const grant = { ...access().grants[0], name: "ops-admin", matched: [{ kind: "Group" as const, name: "ops", namespace: null }] };
    const all = { namespace: null, group: "*", resource: "*", resourceNames: [], url: null, verbs: [{ verb: "*", grants: [0] }] };
    core.subjectAccess.mockResolvedValue({ access: access({ grants: [grant], permissions: [all] }) });
    render(<Access route="/access" />);
    await user.click(await screen.findByRole("radio", { name: "Users" }));
    await pick(/^ana/);
    await user.click(screen.getByRole("combobox", { name: "Groups this user is in" }));
    await user.click(await screen.findByRole("option", { name: /^ops/ }));
    expect(await screen.findByText("Granted to this subject")).toBeDefined();
    expect(screen.queryByText("Granted through a built-in group")).toBeNull();
    const everything = await row(/^every resource$/);
    expect(everything.getByText("every API group")).toBeDefined();
  });

  it("filters the permissions by verb as well as by resource", async () => {
    render(<Access route="/access" />);
    await pick(/^ci\/builder/);
    await screen.findByText(/^deployments$/);
    await user.type(screen.getByRole("searchbox", { name: "Filter permissions" }), "delete");
    expect(screen.queryByText("/healthz")).toBeNull();
    expect(screen.getByText(/^deployments$/)).toBeDefined();
  });

  it("lets the reader add a user's groups, which the cluster does not know", async () => {
    render(<Access route="/access" />);
    await user.click(await screen.findByRole("radio", { name: "Users" }));
    await pick(/^ana/);
    await waitFor(() => expect(core.subjectAccess).toHaveBeenLastCalledWith("prod", SUBJECTS[2], []));
    await user.click(screen.getByRole("combobox", { name: "Groups this user is in" }));
    await user.click(await screen.findByRole("option", { name: /^ops/ }));
    await waitFor(() => expect(core.subjectAccess).toHaveBeenLastCalledWith("prod", SUBJECTS[2], ["ops"]));
  });

  it("drops the added groups when another user is chosen", async () => {
    const bob = { kind: "User", name: "bob", namespace: null };
    core.rbacSubjects.mockResolvedValue({ subjects: [...SUBJECTS, bob], unread: [] });
    render(<Access route="/access" />);
    await user.click(await screen.findByRole("radio", { name: "Users" }));
    await pick(/^ana/);
    await user.click(await screen.findByRole("combobox", { name: "Groups this user is in" }));
    await user.click(await screen.findByRole("option", { name: /^ops/ }));
    await waitFor(() => expect(core.subjectAccess).toHaveBeenLastCalledWith("prod", SUBJECTS[2], ["ops"]));
    await user.keyboard("{Escape}");
    // Choosing Ana again changes nothing, so her groups stay.
    const asked = core.subjectAccess.mock.calls.length;
    await pick(/^ana/);
    expect(core.subjectAccess).toHaveBeenCalledTimes(asked);
    expect(screen.getByRole("combobox", { name: "Groups this user is in" }).textContent).toContain("ops");
    await pick(/^bob/);
    // Ana's groups are not Bob's: kept, they would show Bob access he does not have.
    await waitFor(() => expect(core.subjectAccess).toHaveBeenLastCalledWith("prod", bob, []));
    expect(core.subjectAccess).not.toHaveBeenCalledWith("prod", bob, ["ops"]);
  });

  it("drops the chosen subject when the kind changes", async () => {
    render(<Access route="/access" />);
    await pick(/^ci\/builder/);
    await screen.findByText(/^deployments$/);
    await user.click(screen.getByRole("radio", { name: "Groups" }));
    expect(screen.getByText("Choose a Group")).toBeDefined();
    expect(screen.queryByText(/^deployments$/)).toBeNull();
  });

  it("starts over on another cluster, so one cluster's answer never stands under another's name", async () => {
    const { rerender } = render(<Access route="/access" />);
    await pick(/^ci\/builder/);
    await screen.findByText(/^deployments$/);
    cluster.name = "staging";
    rerender(<Access route="/access" />);
    expect(await screen.findByText("Choose a ServiceAccount")).toBeDefined();
    expect(core.rbacSubjects).toHaveBeenLastCalledWith("staging");
  });

  it("says the answer is incomplete when a list was refused, not that nothing is granted", async () => {
    core.subjectAccess.mockResolvedValue({
      access: access({
        grants: [], permissions: [],
        unread: [{ kind: "ClusterRoleBinding", reason: "clusterrolebindings is forbidden", namespaces: [] }],
      }),
    });
    render(<Access route="/access" />);
    await pick(/^ci\/builder/);
    expect(await screen.findByText("Could not list ClusterRoleBindings, so this answer is incomplete")).toBeDefined();
    expect(screen.getByText("Nothing found in what could be read")).toBeDefined();
    expect(screen.queryByText("RBAC grants this subject nothing")).toBeNull();
    const calls = core.subjectAccess.mock.calls.length;
    await user.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(core.subjectAccess.mock.calls.length).toBeGreaterThan(calls));
  });

  it("says RBAC grants nothing when every list was read and nothing matched", async () => {
    core.subjectAccess.mockResolvedValue({ access: access({ grants: [], permissions: [] }) });
    render(<Access route="/access" />);
    await pick(/^ci\/builder/);
    expect(await screen.findByText("RBAC grants this subject nothing")).toBeDefined();
  });

  it("shows a failed call as a failure with a retry", async () => {
    core.subjectAccess.mockResolvedValue({ error: "connection refused" });
    render(<Access route="/access" />);
    await pick(/^ci\/builder/);
    expect(await screen.findByText("Access could not be read")).toBeDefined();
    expect(screen.getByRole("button", { name: /Retry|Try again/ })).toBeDefined();
  });

  it("says when the subjects could not all be listed", async () => {
    core.rbacSubjects.mockResolvedValue({
      subjects: SUBJECTS,
      unread: [{ kind: "ServiceAccount", reason: "serviceaccounts is forbidden", namespaces: [] }],
    });
    render(<Access route="/access" />);
    expect(await screen.findByText("Could not list ServiceAccounts, so some subjects are missing")).toBeDefined();
    // A count would claim to know how many there are.
    expect(screen.getByRole("combobox", { name: "Subject" }).textContent).not.toMatch(/\d/);
  });

  it("tells a kind that could not be listed from one no binding names", async () => {
    core.rbacSubjects.mockResolvedValue({ subjects: [], unread: [{ kind: "RoleBinding", reason: "forbidden", namespaces: [] }] });
    const { unmount } = render(<Access route="/access" />);
    expect(await screen.findByText("No ServiceAccounts could be listed")).toBeDefined();
    // One can still be typed in, so the picker stays.
    expect(screen.getByRole("combobox", { name: "Subject" }).textContent).toContain("Choose a ServiceAccount");
    unmount();

    core.rbacSubjects.mockResolvedValue({
      subjects: [SUBJECTS[0]],
      // Users are read from bindings alone, so this refusal hides none.
      unread: [{ kind: "ServiceAccount", reason: "forbidden", namespaces: [] }],
    });
    render(<Access route="/access" />);
    await user.click(await screen.findByRole("radio", { name: "Users" }));
    expect(screen.getByText("No binding names a User")).toBeDefined();
  });

  it("shows a failed subject list as a failure, not as an empty picker", async () => {
    core.rbacSubjects.mockResolvedValue({ error: "connection refused" });
    render(<Access route="/access" />);
    expect(await screen.findByText("Subjects could not be listed")).toBeDefined();
  });

  it("asks about a user that no binding names", async () => {
    render(<Access route="/access" />);
    await user.click(await screen.findByRole("radio", { name: "Users" }));
    await user.click(screen.getByRole("combobox", { name: "Subject" }));
    await user.keyboard("maria@example.com");
    await user.click(await screen.findByRole("option", { name: "Use maria@example.com" }));
    const maria = { kind: "User", name: "maria@example.com", namespace: null };
    await waitFor(() => expect(core.subjectAccess).toHaveBeenLastCalledWith("prod", maria, []));
    expect(screen.getByRole("combobox", { name: "Subject" }).textContent).toContain("maria@example.com");
  });

  it("takes a ServiceAccount that is not listed as namespace/name, and nothing else", async () => {
    core.rbacSubjects.mockResolvedValue({ subjects: [], unread: [{ kind: "ServiceAccount", reason: "forbidden", namespaces: [] }] });
    render(<Access route="/access" />);
    await user.click(await screen.findByRole("combobox", { name: "Subject" }));
    expect(screen.getByPlaceholderText("Search, or type namespace/name")).toBeDefined();
    await user.keyboard("web");
    expect(screen.queryByRole("option")).toBeNull();
    await user.keyboard("/runner");
    await user.click(await screen.findByRole("option", { name: "Use web/runner" }));
    const runner = { kind: "ServiceAccount", name: "runner", namespace: "web" };
    await waitFor(() => expect(core.subjectAccess).toHaveBeenLastCalledWith("prod", runner, []));
  });

  // The tab's title and what the assistant is told both come from the route, so
  // nothing here may move the page to another account.
  it("stays on the ServiceAccount its route names, and offers the explorer for any other", async () => {
    render(<Access route="/access/ci/builder" />);
    await waitFor(() => expect(core.subjectAccess).toHaveBeenCalledExactlyOnceWith("prod", SUBJECTS[0], []));
    expect(await screen.findByText("deployments")).toBeDefined();
    expect(screen.getByText("ServiceAccount ci/builder")).toBeDefined();
    expect(screen.queryByRole("combobox")).toBeNull();
    expect(screen.queryByRole("radio")).toBeNull();
    expect(core.rbacSubjects).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Look up another account" }));
    expect(tabs.openTab).toHaveBeenCalledExactlyOnceWith("/access", { clusterName: "prod" });
  });

  it("names the namespaces that could not be read, when the others were", async () => {
    core.subjectAccess.mockResolvedValue({
      access: access({
        unread: [
          { kind: "RoleBinding", reason: "forbidden", namespaces: ["prod"] },
          { kind: "Role", reason: "forbidden", namespaces: ["a", "b", "c", "d", "e"] },
          { kind: "ClusterRole", reason: "forbidden", namespaces: [] },
        ],
      }),
    });
    render(<Access route="/access/ci/builder" />);
    expect(await screen.findByText(
      "Could not list RoleBindings in prod; Roles in a, b, c and 2 more namespaces; ClusterRoles, so this answer is incomplete",
    )).toBeDefined();
  });

  it("names the namespaces once for kinds refused in the same ones", async () => {
    core.rbacSubjects.mockResolvedValue({
      subjects: SUBJECTS,
      unread: [
        { kind: "ServiceAccount", reason: "forbidden", namespaces: ["prod", "web"] },
        { kind: "RoleBinding", reason: "forbidden", namespaces: ["prod", "web"] },
      ],
    });
    render(<Access route="/access" />);
    const warning = "Could not list ServiceAccounts and RoleBindings in prod, web, so some subjects are missing";
    expect(await screen.findByText(warning)).toBeDefined();
    // Which subjects could be offered stops mattering once one is chosen.
    await pick(/^ci\/builder/);
    expect(screen.queryByText(warning)).toBeNull();
  });

  it("says this is RBAC only", async () => {
    render(<Access route="/access" />);
    expect(await screen.findByText(/What RBAC grants\./)).toBeDefined();
  });

  it("reads nothing while the cluster is paused", () => {
    tabs.paused = ["prod"];
    render(<Access route="/access" />);
    expect(screen.getByText("prod is paused")).toBeDefined();
    expect(core.rbacSubjects).not.toHaveBeenCalled();
  });
});
