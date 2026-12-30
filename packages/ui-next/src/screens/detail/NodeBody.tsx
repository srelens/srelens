import {
  asArray,
  asRecord,
  formatStorageSize,
  formatTaint,
  orderTaints,
  parseTaints,
  str,
  taintTimeAddedText,
  type K8sObject,
} from "@srelens/core";
import { EmptyState, StatusPill } from "@srelens/ui-kit";
import type { DetailFact, FactsFor } from "./facts";
import { identityFacts } from "./GenericBody";
import { Section } from "./Section";
import { NodePodsSection } from "./sections";

/**
 * A Node's lead facts: the identity every kind leads with, then whether pods
 * can go there, what it can hold, how to reach it and what it runs.
 *
 * Facts and not sections, because every section opens folded: a node used to
 * open on its age alone. Node conditions (Ready, MemoryPressure, ...) come from
 * `GenericBody`'s Conditions block, not from here.
 */
export const nodeFacts: FactsFor = (input) => {
  const spec = asRecord(input.object.spec);
  const status = asRecord(input.object.status);
  const info = asRecord(status.nodeInfo);
  const capacity = asRecord(status.capacity);
  const allocatable = asRecord(status.allocatable);
  const cordoned = spec.unschedulable === true;

  const addresses = asArray(status.addresses).map(asRecord);
  const addressesOf = (type: string) =>
    addresses
      .filter((a) => str(a.type) === type)
      .map((a) => str(a.address))
      .filter(Boolean)
      .join(", ");
  const externalIps = addressesOf("ExternalIP");
  const hostnames = addressesOf("Hostname");

  const room = (key: string, format: (quantity: string) => string = (quantity) => quantity) => {
    const [free, all] = [str(allocatable[key]), str(capacity[key])];
    return free || all ? `${format(free) || "—"} of ${format(all) || "—"} allocatable` : "—";
  };

  const facts: DetailFact[] = [
    ...identityFacts(input),
    {
      label: "Scheduling",
      value: (
        <StatusPill
          status={cordoned ? "Disabled (cordoned)" : "Enabled"}
          kind={cordoned ? "warning" : "success"}
        />
      ),
    },
    { label: "CPU", value: room("cpu") },
    { label: "Memory", value: room("memory", formatStorageSize) },
    { label: "Pods", value: room("pods") },
    { label: "Internal IP", value: addressesOf("InternalIP") || "—", mono: true },
  ];
  if (externalIps) facts.push({ label: "External IP", value: externalIps, mono: true });
  if (hostnames) facts.push({ label: "Hostname", value: hostnames, mono: true });
  facts.push(
    { label: "Kubelet", value: str(info.kubeletVersion) || "—" },
    { label: "OS image", value: str(info.osImage) || "—" },
    { label: "Kernel", value: str(info.kernelVersion) || "—" },
    { label: "Container runtime", value: str(info.containerRuntimeVersion) || "—" },
    { label: "Architecture", value: str(info.architecture) || "—" },
  );
  return facts;
};

/**
 * A Node's taints, in full — the drill-down the list's count sends a reader to.
 *
 * Unlike the list, this reads the live object and keeps EVERY taint, including
 * the one Kubernetes adds when a node is cordoned. The list leaves that one out
 * because the SchedulingDisabled badge beside its count already says it; here
 * there is no such badge, and `kubectl describe node` shows it too, so leaving
 * it out would be the pane quietly disagreeing with kubectl.
 *
 * The section stays on a node with none and says so: an absent block cannot be
 * told apart from a block that failed to render, and "no taints" is a fact an
 * operator asking why a pod will not schedule specifically wants confirmed.
 *
 * `timeAdded` is set by Kubernetes only for `NoExecute` taints; the rest say
 * so in words, which `taintTimeAddedText` explains is not merely a wording
 * choice. (#426)
 *
 * Rows and not `KV`s: a taint is data, and the key column clipped a long one at
 * a third of the pane. (#1001)
 */
function TaintsSection({ object }: { object: K8sObject }) {
  const taints = orderTaints(parseTaints(object.spec));
  return (
    <Section title="Taints">
      {taints.length === 0 ? (
        <EmptyState compact title="No taints" />
      ) : (
        <ul className="flex flex-col gap-1 text-[0.75rem]">
          {taints.map((taint) => (
            <li key={`${taint.key}:${taint.effect}`} className="flex flex-wrap items-baseline gap-x-3">
              <span className="font-mono [overflow-wrap:anywhere]">{formatTaint(taint)}</span>
              <span className="text-muted">{taintTimeAddedText(taint)}</span>
            </li>
          ))}
        </ul>
      )}
    </Section>
  );
}

/**
 * A Node's Overview pane under its lead facts ({@link nodeFacts}): its Taints,
 * then the pods scheduled on it, which only a cluster can answer. `relatedPodSelector` has no case for "Node", so `GenericBody`
 * fetches no related pods for one; its unheaded identity block and its
 * Conditions, Labels and Annotations blocks still wrap this body, which is
 * why none of them is repeated here.
 *
 * Every block is returned as a sibling, never wrapped: `.section + .section`
 * is what draws the hairline between two blocks, so an element around any of
 * them would take the rule out on both sides of it.
 */
export function NodeDetailsBody({ object, context }: { object: K8sObject; context?: string }) {
  return (
    <>
      <TaintsSection object={object} />
      {context && <NodePodsSection context={context} node={str(object.metadata?.name)} />}
    </>
  );
}
