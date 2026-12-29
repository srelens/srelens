import { describe, it, expect, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import type { K8sObject } from "@srelens/core";

const { podsOnNode } = vi.hoisted(() => ({ podsOnNode: vi.fn() }));

vi.mock("@srelens/core", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@srelens/core")>()),
  podsOnNode,
}));

import { GenericBody } from "./GenericBody";
import { detailFacts } from "./detailData";
import { NodeDetailsBody } from "./NodeBody";

function node(
  spec: Record<string, unknown>,
  status: Record<string, unknown> = {},
  metadata: NonNullable<K8sObject["metadata"]> = { name: "node-a" },
): K8sObject {
  return { kind: "Node", apiVersion: "v1", metadata, spec, status } as K8sObject;
}

describe("NodeDetailsBody", () => {
  /**
   * What a node is and what it can hold used to sit in two sections, both
   * folded, so a node opened on nothing but its age. They are lead facts now,
   * which no fold hides, and the body must not say them a second time.
   */
  describe("lead facts", () => {
    const facts = (object: K8sObject) =>
      Object.fromEntries(detailFacts({ kind: "Node", object }).map((f) => [f.label, f.value]));

    it("states what the node runs", () => {
      expect(
        facts(
          node(
            {},
            {
              nodeInfo: {
                kubeletVersion: "v1.29.2",
                osImage: "Ubuntu 22.04.3 LTS",
                kernelVersion: "5.15.0-1053-aws",
                containerRuntimeVersion: "containerd://1.7.11",
                architecture: "amd64",
              },
            },
          ),
        ),
      ).toMatchObject({
        Kubelet: "v1.29.2",
        "OS image": "Ubuntu 22.04.3 LTS",
        Kernel: "5.15.0-1053-aws",
        "Container runtime": "containerd://1.7.11",
        Architecture: "amd64",
      });
    });

    it("says whether pods can be scheduled on it", () => {
      render(<>{facts(node({})).Scheduling}</>);
      expect(screen.getByText("Enabled")).toBeDefined();
      render(<>{facts(node({ unschedulable: true })).Scheduling}</>);
      expect(screen.getByText("Disabled (cordoned)")).toBeDefined();
    });

    it("states its addresses, both of a dual-stack node's", () => {
      expect(
        facts(
          node(
            {},
            {
              addresses: [
                { type: "InternalIP", address: "10.0.0.1" },
                { type: "InternalIP", address: "fd00::1" },
                { type: "ExternalIP", address: "35.200.1.2" },
                { type: "Hostname", address: "worker-1.local" },
              ],
            },
          ),
        ),
      ).toMatchObject({ "Internal IP": "10.0.0.1, fd00::1", "External IP": "35.200.1.2", Hostname: "worker-1.local" });
    });

    it("states what pods may use of what the node has, memory in units a reader knows", () => {
      expect(
        facts(
          node(
            {},
            {
              capacity: { cpu: "8", memory: "32345036Ki", pods: "110" },
              allocatable: { cpu: "7800m", memory: "32242636Ki", pods: "100" },
            },
          ),
        ),
      ).toMatchObject({
        CPU: "7800m of 8 allocatable",
        Memory: "30.7Gi of 30.8Gi allocatable",
        Pods: "100 of 110 allocatable",
      });
    });

    it("draws a dash for what the node has not reported, and leaves out an address it need not have", () => {
      const bare = facts(node({}));
      expect(bare).toMatchObject({ Kubelet: "—", "Internal IP": "—", CPU: "—", Memory: "—", Pods: "—" });
      expect(bare).not.toHaveProperty("External IP");
      expect(bare).not.toHaveProperty("Hostname");
    });
  });

  it("reads its pods after its own blocks, once there is a cluster to ask (#1001)", async () => {
    podsOnNode.mockResolvedValue({ pods: [] });
    const { container } = render(<NodeDetailsBody object={node({})} context="ctx" />);
    await screen.findByRole("heading", { name: "Pods (0)" });
    expect(podsOnNode).toHaveBeenCalledWith("ctx", "node-a");
    expect([...container.children].map((block) => block.querySelector("h3")?.textContent)).toEqual([
      "Taints",
      "Pods (0)",
    ]);
  });

  it("is a run of flat blocks, not a stack of cards", () => {
    const { container } = render(<NodeDetailsBody object={node({})} />);
    const blocks = [...container.children];
    expect(blocks).toHaveLength(1);
    for (const block of blocks) expect(block.matches("section.section")).toBe(true);
    expect(container.querySelector(".card")).toBeNull();
  });

  describe("composition with GenericBody", () => {
    it("leaves the lead facts to the screen, and adds no related-pods section", async () => {
      const n = node(
        {},
        { capacity: { cpu: "8" }, allocatable: { cpu: "7800m" } },
        { name: "node-a", creationTimestamp: "2026-08-20T00:00:00Z", labels: { "kubernetes.io/hostname": "node-a" } },
      );
      render(
        <GenericBody kind="Node" object={n} context="ctx">
          <NodeDetailsBody object={n} />
        </GenericBody>,
      );
      // The age is a fact the SCREEN draws, off the one derivation both
      // screens read; this body must not state it a second time.
      expect(detailFacts({ kind: "Node", object: n }).map((f) => f.label)).toContain("Created");
      expect(screen.queryByText("Created")).toBeNull();
      expect(screen.queryByText("Kubelet")).toBeNull();
      expect(screen.queryByText("CPU")).toBeNull();
      expect(screen.getByRole("heading", { name: "Taints" })).toBeDefined();
      // Node has no `relatedPodSelector` case, so GenericBody fetches nothing.
      expect(screen.queryByRole("heading", { name: "Pods" })).toBeNull();
    });
  });
});

/**
 * #426 — the drill-down the Nodes list's taint count sends a reader to. Unlike
 * the list, this keeps every taint, cordon one included: there is no
 * SchedulingDisabled badge here to say it, and `kubectl describe node` shows
 * it, so dropping it would be the pane disagreeing with kubectl.
 */
describe("NodeDetailsBody — Taints", () => {
  it("says so plainly on a node with none, rather than leaving the block out", () => {
    render(<NodeDetailsBody object={node({})} />);
    expect(screen.getByText("Taints")).toBeTruthy();
    expect(screen.getByText("No taints")).toBeTruthy();
  });

  it("keeps a taint out of the key column, where a long one was clipped (#1001)", () => {
    const { container } = render(
      <NodeDetailsBody object={node({ taints: [{ key: "node-role.kubernetes.io/control-plane", effect: "NoSchedule" }] })} />,
    );
    const block = screen.getByRole("heading", { name: "Taints" }).closest("section")!;
    expect(block.querySelector(".kv-k")).toBeNull();
    expect(container.querySelectorAll("li")).toHaveLength(1);
  });

  it("lists one taint as key=value:effect", () => {
    render(
      <NodeDetailsBody
        object={node({ taints: [{ key: "node-role.kubernetes.io/control-plane", effect: "NoSchedule" }] })}
      />,
    );
    expect(screen.getByText("node-role.kubernetes.io/control-plane=:NoSchedule")).toBeTruthy();
  });

  it("lists N taints worst-effect first", () => {
    render(
      <NodeDetailsBody
        object={node({
          taints: [
            { key: "spot", value: "true", effect: "PreferNoSchedule" },
            { key: "node.kubernetes.io/memory-pressure", effect: "NoSchedule" },
            { key: "team", value: "payments", effect: "NoExecute" },
          ],
        })}
      />,
    );
    const rows = screen.getAllByText(/:(No|Prefer)/).map((el) => el.textContent);
    expect(rows).toEqual([
      "team=payments:NoExecute",
      "node.kubernetes.io/memory-pressure=:NoSchedule",
      "spot=true:PreferNoSchedule",
    ]);
  });

  it("shows timeAdded for the NoExecute taint that has one, and an em dash for the rest", () => {
    render(
      <NodeDetailsBody
        object={node({
          taints: [
            { key: "team", value: "payments", effect: "NoExecute", timeAdded: "2026-09-02T08:15:00Z" },
            { key: "dedicated", effect: "NoSchedule" },
          ],
        })}
      />,
    );
    expect(screen.getByText("added 2026-09-02T08:15:00Z")).toBeTruthy();
    // Not an em dash: classic's KV drops a row whose value is "—", so the
    // taint would have vanished from that design's page altogether.
    expect(screen.getByText("time not recorded")).toBeTruthy();
  });

  it("keeps the cordon taint the list leaves to its SchedulingDisabled badge", () => {
    render(
      <NodeDetailsBody
        object={node({
          unschedulable: true,
          taints: [
            { key: "node.kubernetes.io/unschedulable", effect: "NoSchedule" },
            { key: "dedicated", effect: "NoSchedule" },
          ],
        })}
      />,
    );
    expect(screen.getByText("node.kubernetes.io/unschedulable=:NoSchedule")).toBeTruthy();
  });
});
