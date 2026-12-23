import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { WhoCan } from "@srelens/core";

const core = vi.hoisted(() => ({
  rbacSubjects: vi.fn(), whoCan: vi.fn(), listApiKinds: vi.fn(), listNamespaces: vi.fn(),
}));
vi.mock("@srelens/core", async (orig) => ({
  ...(await orig<typeof import("@srelens/core")>()),
  ...core,
}));
vi.mock("../lib/clusters", async (orig) => ({
  ...(await orig<typeof import("../lib/clusters")>()),
  useActiveContext: () => ({ name: "prod", stableId: "prod", key: "prod" }),
}));
const tabs = vi.hoisted(() => ({ openTab: vi.fn() }));
vi.mock("../lib/tabsStore", async (orig) => ({
  ...(await orig<typeof import("../lib/tabsStore")>()),
  openTab: tabs.openTab,
  useTabs: () => ({ workspace: { pausedClusters: [] } }),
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

const kind = (group: string, name: string, plural: string, namespaced = true) =>
  ({ group, version: "v1", kind: name, plural, namespaced });
const KINDS = [
  kind("apps", "Deployment", "deployments"),
  kind("", "Node", "nodes", false),
  kind("", "Pod", "pods"),
  kind("rbac.authorization.k8s.io", "ClusterRole", "clusterroles", false),
];

function answer(over: Partial<WhoCan> = {}): WhoCan {
  return {
    grants: [
      {
        kind: "ClusterRoleBinding", name: "admins", namespace: null,
        roleKind: "ClusterRole", roleName: "cluster-admin", roleState: "found", resourceNames: [],
        matched: [{ kind: "Group", name: "ops", namespace: null }],
      },
      {
        kind: "RoleBinding", name: "deploy", namespace: "ci",
        roleKind: "Role", roleName: "deployer", roleState: "found", resourceNames: ["web"],
        matched: [
          { kind: "ServiceAccount", name: "builder", namespace: "ci" },
          { kind: "Group", name: "ops", namespace: null },
        ],
      },
    ],
    unread: [],
    ...over,
  };
}

beforeEach(() => {
  tabs.openTab.mockReset();
  core.rbacSubjects.mockReset().mockResolvedValue({ subjects: [], unread: [] });
  core.listApiKinds.mockReset().mockResolvedValue(KINDS);
  core.listNamespaces.mockReset().mockResolvedValue({ namespaces: ["ci", "prod"] });
  core.whoCan.mockReset().mockResolvedValue({ answer: answer() });
});

const user = userEvent.setup();

async function choose(picker: string, option: RegExp) {
  await user.click(await screen.findByRole("combobox", { name: picker }));
  await user.click(await screen.findByRole("option", { name: option }));
}

async function open() {
  render(<Access route="/access" />);
  await user.click(await screen.findByRole("radio", { name: "Who can do this?" }));
}

async function ask(verb: RegExp, resource: RegExp) {
  await open();
  await choose("Verb", verb);
  await choose("Resource", resource);
}

describe("WhoCan", () => {
  it("asks nothing until it has a verb and a resource", async () => {
    await open();
    expect(await screen.findByText("Choose a verb and a resource")).toBeDefined();
    await choose("Verb", /^delete$/);
    expect(core.whoCan).not.toHaveBeenCalled();
    await choose("Resource", /^pods$/);
    await waitFor(() => expect(core.whoCan).toHaveBeenCalledExactlyOnceWith("prod", {
      verb: "delete", group: "", resource: "pods", namespace: "",
    }));
  });

  it("names a resource with its API group, and offers the subresources worth auditing", async () => {
    await ask(/^create$/, /^pods\/exec$/);
    await waitFor(() => expect(core.whoCan).toHaveBeenLastCalledWith("prod", {
      verb: "create", group: "", resource: "pods/exec", namespace: "",
    }));
    await choose("Resource", /^deployments\.apps$/);
    await waitFor(() => expect(core.whoCan).toHaveBeenLastCalledWith("prod",
      expect.objectContaining({ group: "apps", resource: "deployments" })));
    // This cluster serves no StatefulSets, so it offers no scale of one.
    await user.click(screen.getByRole("combobox", { name: "Resource" }));
    expect(await screen.findByRole("option", { name: "deployments.apps/scale" })).toBeDefined();
    expect(screen.queryByRole("option", { name: "statefulsets.apps/scale" })).toBeNull();
  });

  it("asks about one namespace, and about none for a resource that has none", async () => {
    await ask(/^get$/, /^pods$/);
    await choose("Namespace", /^prod$/);
    await waitFor(() => expect(core.whoCan).toHaveBeenLastCalledWith("prod",
      expect.objectContaining({ resource: "pods", namespace: "prod" })));
    await choose("Resource", /^nodes$/);
    await waitFor(() => expect(core.whoCan).toHaveBeenLastCalledWith("prod",
      expect.objectContaining({ resource: "nodes", namespace: "" })));
    expect(screen.queryByRole("combobox", { name: "Namespace" })).toBeNull();
  });

  it("offers a namespace for binding a ClusterRole, which can be allowed in one", async () => {
    await ask(/^bind$/, /^clusterroles\.rbac/);
    await choose("Namespace", /^ci$/);
    await waitFor(() => expect(core.whoCan).toHaveBeenLastCalledWith("prod",
      expect.objectContaining({ verb: "bind", resource: "clusterroles", namespace: "ci" })));
    await choose("Verb", /^get$/);
    await waitFor(() => expect(core.whoCan).toHaveBeenLastCalledWith("prod",
      expect.objectContaining({ verb: "get", namespace: "" })));
  });

  it("gives each subject a row per binding, counted once, with links to the binding and role", async () => {
    await ask(/^delete$/, /^pods$/);
    const sa = (await screen.findByText("ci/builder")).closest("tr") as HTMLElement;
    expect(within(sa).getByText("ServiceAccount")).toBeDefined();
    expect(within(sa).getByText("ci")).toBeDefined();
    expect(within(sa).getByText("only web")).toBeDefined();
    expect(screen.getAllByText("ops")).toHaveLength(2);
    expect(screen.getByText("2 subjects")).toBeDefined();
    await user.click(within(sa).getByRole("button", { name: "Open RoleBinding deploy" }));
    expect(tabs.openTab.mock.calls[0][0]).toContain("deploy");
    await user.click(within(sa).getByRole("button", { name: "Open Role deployer" }));
    expect(tabs.openTab.mock.calls[1][0]).toContain("deployer");
  });

  it("puts Kubernetes' own components after everyone else", async () => {
    const wide = { kind: "ClusterRoleBinding" as const, namespace: null, roleKind: "ClusterRole", roleState: "found" as const, resourceNames: [] };
    core.whoCan.mockResolvedValue({
      answer: answer({
        grants: [
          {
            ...wide, name: "system:controller:job-controller", roleName: "system:controller:job-controller",
            matched: [
              { kind: "ServiceAccount", name: "job-controller", namespace: "kube-system" },
              // Added by hand to a built-in binding: exactly who an audit is for.
              { kind: "User", name: "mallory", namespace: null },
            ],
          },
          // Everyone at all, however Kubernetes spells it.
          {
            ...wide, name: "system:open", roleName: "system:open",
            matched: [
              { kind: "User", name: "system:anonymous", namespace: null },
              { kind: "Group", name: "system:unauthenticated", namespace: null },
            ],
          },
          // Kubernetes' own binding, remade to grant another role.
          {
            ...wide, name: "system:controller:node-controller", roleName: "cluster-admin",
            matched: [{ kind: "ServiceAccount", name: "node-controller", namespace: "kube-system" }],
          },
          { ...wide, name: "system:kube-scheduler", roleName: "system:kube-scheduler", matched: [{ kind: "User", name: "system:kube-scheduler", namespace: null }] },
          // Dressed as Kubernetes' own: a role nobody ships, and a binding of the wrong kind.
          { ...wide, name: "system:custom-admin", roleName: "system:custom-admin", matched: [{ kind: "User", name: "system:kube-proxy", namespace: null }] },
          {
            ...wide, kind: "RoleBinding", namespace: "ci", name: "system:controller:cronjob-controller", roleName: "system:controller:cronjob-controller",
            matched: [{ kind: "ServiceAccount", name: "cronjob-controller", namespace: "kube-system" }],
          },
          { ...wide, name: "system:volume-scheduler", roleName: "system:volume-scheduler", matched: [{ kind: "User", name: "system:kube-scheduler", namespace: null }] },
          // Not Kubernetes' own, for all that it lives beside them.
          { ...wide, name: "backup", roleName: "backup", matched: [{ kind: "ServiceAccount", name: "backup", namespace: "kube-system" }] },
        ],
      }),
    });
    await ask(/^delete$/, /^pods$/);
    await screen.findByText("Kubernetes' own components");
    const text = document.querySelector("tbody")!.textContent!;
    const order = [
      "mallory", "system:anonymous", "system:unauthenticated", "kube-system/node-controller",
      "system:kube-proxy", "kube-system/cronjob-controller", "kube-system/backup",
      "Kubernetes' own components", "kube-system/job-controller", "system:kube-scheduler", "system:volume-scheduler",
    ];
    expect([...order].sort((a, b) => text.indexOf(a) - text.indexOf(b))).toEqual(order);
  });

  it("says that no one is allowed only when everything was read", async () => {
    core.whoCan.mockResolvedValue({ answer: answer({ grants: [] }) });
    await ask(/^delete$/, /^pods$/);
    expect(await screen.findByText("RBAC allows this to no one")).toBeDefined();
    core.whoCan.mockResolvedValue({
      answer: answer({ grants: [], unread: [{ kind: "ClusterRole", reason: "forbidden", namespaces: [] }] }),
    });
    await choose("Verb", /^get$/);
    expect(await screen.findByText("Could not list ClusterRoles, so this answer is incomplete")).toBeDefined();
    expect(screen.getByText("No one found in what could be read")).toBeDefined();
    // How many there are is not known, and 0 would say it is.
    expect(screen.queryByText("0 subjects")).toBeNull();
  });

  it("shows a failed answer, and asks again on request", async () => {
    core.whoCan.mockResolvedValueOnce({ error: "boom" });
    await ask(/^delete$/, /^pods$/);
    expect(await screen.findByText("Who can do this could not be read")).toBeDefined();
    await user.click(screen.getByRole("button", { name: /retry|try again/i }));
    expect(await screen.findByText("ci/builder")).toBeDefined();
  });

  it("says when the resources could not be listed", async () => {
    core.listApiKinds.mockRejectedValue(new Error("discovery timed out"));
    await open();
    expect(await screen.findByText("Resources could not be listed")).toBeDefined();
  });

  it("still answers for every namespace when namespaces cannot be listed", async () => {
    core.listNamespaces.mockResolvedValue({ error: "forbidden" });
    await ask(/^delete$/, /^pods$/);
    expect(await screen.findByText("ci/builder")).toBeDefined();
    expect(screen.queryByRole("combobox", { name: "Namespace" })).toBeNull();
    // Said, and not for good: the read may only have timed out.
    expect(screen.getByText("Could not list namespaces, so this covers every one")).toBeDefined();
    core.listNamespaces.mockResolvedValue({ namespaces: ["ci"] });
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("combobox", { name: "Namespace" })).toBeDefined();
    expect(screen.queryByText(/Could not list namespaces/)).toBeNull();
  });
});
