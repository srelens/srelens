import { describe, expect, it, vi } from "vitest";
import { listChanges } from "./changes";

describe("listChanges", () => {
  it("asks for the failing and scaled workloads too, which the capability leaves out by default", async () => {
    const report = { deployments: [], omitted: [], argo: { state: "none" } };
    const invoke = vi.fn().mockResolvedValue(report);

    expect(await listChanges("prod", { since: "6h", namespace: "payments" }, invoke)).toBe(report);
    expect(invoke).toHaveBeenCalledWith("k8s.listChanges", {
      context: "prod",
      namespace: "payments",
      since: "6h",
      includeFailing: true,
      includeScaled: true,
    });
  });
});
