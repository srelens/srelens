import { describe, it, expect, vi } from "vitest";
import { rbacSubjects, subjectAccess, whoCan } from "./subjectAccess";

describe("subjectAccess", () => {
  it("asks for one subject by kind, name, namespace and groups", async () => {
    const access = { grants: [], permissions: [], unread: [] };
    const invoke = vi.fn().mockResolvedValue(access);
    const out = await subjectAccess("kind-dev", { kind: "ServiceAccount", name: "builder", namespace: "ci" }, [], invoke);
    // The spelling `SubjectAccessIn` reads; its Rust test holds the other end.
    expect(invoke).toHaveBeenCalledWith("k8s.subjectAccess", {
      context: "kind-dev",
      kind: "ServiceAccount",
      name: "builder",
      namespace: "ci",
      groups: [],
    });
    expect(out.access).toBe(access);
  });

  it("sends an empty namespace for a User, which has none", async () => {
    const invoke = vi.fn().mockResolvedValue({});
    await subjectAccess("c", { kind: "User", name: "ana", namespace: null }, ["ops"], invoke);
    expect(invoke).toHaveBeenCalledWith("k8s.subjectAccess", {
      context: "c",
      kind: "User",
      name: "ana",
      namespace: "",
      groups: ["ops"],
    });
  });

  it("returns the error when the call fails", async () => {
    const out = await subjectAccess("c", { kind: "User", name: "ana", namespace: null }, [], () => Promise.reject(new Error("boom")));
    expect(out.access).toBeUndefined();
    expect(out.error).toContain("boom");
  });
});

describe("whoCan", () => {
  it("asks about one verb on one resource, everywhere unless a namespace is given", async () => {
    const answer = { grants: [], unread: [] };
    const invoke = vi.fn().mockResolvedValue(answer);
    const pods = { verb: "create", group: "", resource: "pods/exec", namespace: "ci" };
    // The spelling `WhoCanIn` reads; its Rust test holds the other end.
    expect((await whoCan("c", pods, invoke)).answer).toBe(answer);
    expect(invoke).toHaveBeenCalledWith("k8s.whoCan", { context: "c", ...pods, clusterScoped: false });

    await whoCan("c", { verb: "get", group: "", resource: "nodes", clusterScoped: true }, invoke);
    expect(invoke).toHaveBeenLastCalledWith("k8s.whoCan", {
      context: "c", verb: "get", group: "", resource: "nodes", namespace: "", clusterScoped: true,
    });
  });

  it("returns the error when the call fails", async () => {
    const out = await whoCan("c", { verb: "get", group: "", resource: "pods" }, () => Promise.reject(new Error("boom")));
    expect(out.answer).toBeUndefined();
    expect(out.error).toContain("boom");
  });
});

describe("rbacSubjects", () => {
  it("lists who there is to ask about, and what could not be read", async () => {
    const answer = {
      subjects: [{ kind: "Group", name: "ops", namespace: null }],
      unread: [{ kind: "RoleBinding", reason: "forbidden" }],
    };
    const invoke = vi.fn().mockResolvedValue(answer);
    const out = await rbacSubjects("c", invoke);
    expect(invoke).toHaveBeenCalledWith("k8s.rbacSubjects", { context: "c" });
    expect(out).toEqual(answer);
  });

  it("returns the error when the call fails", async () => {
    const out = await rbacSubjects("c", () => Promise.reject(new Error("boom")));
    expect(out.error).toContain("boom");
  });
});
