// jsdom, not node: this module's graph reaches the Terminals screen through
// `screenFor`, and `@xterm/addon-fit` is a UMD bundle that reads `self` while
// it evaluates. A route table that can name every screen necessarily imports
// browser-only code, so the environment has to be one.
import { describe as suite, it, expect } from "vitest";
import {
  describe,
  isBuiltInKind,
  isClusterScopedRoute,
  keepsManagementWhenPaused,
  screenFor,
  type RoutedScreenProps,
  type ScreenComponent,
} from "./routes";
import { Agent } from "../screens/Agent";
import { AppLog } from "../screens/AppLog";
import { Connect } from "../screens/Connect";
import { Connections } from "../screens/Connections";
import { Events } from "../screens/Events";
import { ReleaseNotes } from "../screens/ReleaseNotes";
import { Overview } from "../screens/Overview";
import { Problems } from "../screens/Problems";
import { Forwards } from "../screens/Forwards";
import { Logs, logsRoute } from "../screens/Logs";
import { ResourceDetailScreen, Resources } from "../screens/Resources";
import { Settings } from "../screens/Settings";
import { accessRoute, parseAccessRoute } from "./accessRoute";
import { Access } from "../screens/Access";
import { Incidents } from "../screens/Incidents";
import { Topology } from "../screens/Topology";
import { Terminals } from "../screens/Terminals";
import { Helm } from "../screens/Helm";
import { Toolbox } from "../screens/Toolbox";
import { Workloads } from "../screens/Workloads";

suite("isBuiltInKind", () => {
  it("recognises a built-in list kind by its slug", () => {
    expect(isBuiltInKind("pods")).toBe(true);
    expect(isBuiltInKind("deployments")).toBe(true);
  });

  it("does not count overview, which is a kind in core but not a list", () => {
    // `K8S_KIND.overview` is "" — it has no Kubernetes kind behind it, and its
    // route is /overview, not /k/overview.
    expect(isBuiltInKind("overview")).toBe(false);
  });

  it("treats anything else as a custom resource slug", () => {
    expect(isBuiltInKind("certificates.cert-manager.io")).toBe(false);
  });
});

suite("describe", () => {
  it("names the home route and pins it", () => {
    const info = describe("/", "prod-eu");
    expect(info).toMatchObject({ route: "/", title: "Home", kind: "control", pinned: true });
  });

  it("uses the real cluster name as the sub for cluster-scoped routes", () => {
    // Not the mock's hard-coded "prod-eu".
    expect(describe("/k/pods", "staging-1").sub).toBe("staging-1");
    expect(describe("/logs", "staging-1").sub).toBe("staging-1");
  });

  it("gives app-scoped routes no sub at all", () => {
    for (const route of ["/", "/applog", "/notes", "/settings", "/connections", "/connect", "/toolbox"]) {
      expect(describe(route, "staging-1").sub, route).toBeUndefined();
    }
  });

  it("titles a built-in kind from core's labels", () => {
    expect(describe("/k/pods", "c").title).toBe("Pods");
    expect(describe("/k/pods", "c").kind).toBe("workloads");
  });

  it("titles a custom resource from its slug, as a resource", () => {
    const info = describe("/k/certificates.cert-manager.io", "c");
    expect(info.title).toBe("certificates.cert-manager.io");
    expect(info.kind).toBe("workloads");
  });

  it("names a resource detail after the resource", () => {
    expect(describe("/resources/web-1", "c")).toMatchObject({ title: "web-1", kind: "resource", sub: "c" });
  });

  it("names a /k/ resource detail after the resource, not its kind or slug", () => {
    // /k/Pod/default/web-1 shares a prefix with the /k/pods list route — the
    // detail branch must win, or this would title itself "Pod/default/web-1"
    // and carry kind "workloads" via the list-route fallback below.
    expect(describe("/k/Pod/default/web-1", "c")).toMatchObject({ title: "web-1", kind: "resource", sub: "c" });
  });

  it("names a cluster-scoped /k/ resource detail the same way", () => {
    expect(describe("/k/Node/-/worker-1", "c")).toMatchObject({ title: "worker-1", kind: "resource", sub: "c" });
  });

  it("labels a detail tab with the cluster in its route, not the one it is told (#834)", () => {
    // A detail tab is pinned to the cluster it was opened on. Every relabel —
    // a rail switch, a reused tab, boot's reconcile — comes through here, and
    // a pinned tab must keep naming its own cluster through all of them.
    expect(describe("/k/prod/Node/-/worker-1", "staging")).toMatchObject({
      title: "worker-1",
      kind: "resource",
      sub: "prod",
    });
    expect(describe("/k/prod/Pod/default/web-1")).toMatchObject({ sub: "prod" });
  });

  it("titles the /resources/<name>/logs|shell|forward shapes distinctly from the bare resource tab", () => {
    // Same prefix as the bare resource route, so without a distinct title and
    // kind for each suffix, opening a pod three ways (Open in new tab, Follow
    // logs, Open shell) produced three indistinguishable tabs in the strip.
    // NONE of the three is minted any more: Logs and Port forward got real
    // front doors, and `Open shell` now starts a session and opens
    // `/terminals` on it. All three survive here only so a tab a previous
    // session persisted can still name itself in the strip.
    expect(describe("/resources/web-1/logs", "c")).toMatchObject({ title: "web-1 · logs", kind: "logs", sub: "c" });
    expect(describe("/resources/web-1/shell", "c")).toMatchObject({
      title: "web-1 · shell",
      kind: "terminal",
      sub: "c",
    });
    expect(describe("/resources/web-1/forward", "c")).toMatchObject({
      title: "web-1 · forward",
      kind: "forwards",
      sub: "c",
    });
    // The bare route is unaffected — same title and kind as before.
    expect(describe("/resources/web-1", "c")).toMatchObject({ title: "web-1", kind: "resource", sub: "c" });
  });

  it("names a logs tab after its subject, not after the raw route", () => {
    // `/logs/<kind>/<namespace>/<name>` is four segments deep and matched by
    // none of the exact tables, so without this it fell to the last-resort
    // branch and titled itself "logs/Deployment/checkout/checkout-api" under
    // the control-room icon — the one screen on the strip whose tab could not
    // say which workload it was streaming.
    expect(describe(logsRoute("Deployment", "checkout", "checkout-api"), "c")).toMatchObject({
      title: "checkout-api · logs",
      kind: "logs",
      sub: "c",
    });
    // Percent-encoded on the way in, so the title is the decoded name.
    expect(describe(logsRoute("Pod", "kube-system", "weird/name"), "c").title).toBe("weird/name · logs");
    // The bare route keeps the plain title the sidebar's vocabulary gives it.
    expect(describe("/logs", "c")).toMatchObject({ title: "Logs", kind: "logs", sub: "c" });
  });

  it("names an edit tab after what it edits", () => {
    // The legacy one-segment shape, still named so a tab a previous session
    // persisted can name itself in the strip — the same reason
    // `/resources/<name>/logs|shell|forward` survives above. Nothing mints it.
    expect(describe("/edit/web-1", "c")).toMatchObject({ title: "Edit web-1", kind: "edit" });
  });

  it("names an edit tab by its namespace and name, so two namespaces' same-named resources are told apart", () => {
    // `openTab` dedupes by route, so the ROUTE is what stopped `default/api`
    // and `staging/api` collapsing onto one tab. The strip then has to say
    // which is which, and the namespace is the only thing that does — `sub`
    // cannot carry it, because `sub` is the CLUSTER on every other tab and a
    // namespace sitting there would read as one.
    expect(describe("/edit/Deployment/default/api", "c")).toMatchObject({
      title: "Edit default/api",
      kind: "edit",
      sub: "c",
    });
    expect(describe("/edit/Deployment/staging/api", "c").title).toBe("Edit staging/api");
    // The shape `editRoute` mints now, with the cluster in front; the title
    // does not repeat the cluster, which is the tab's own label.
    expect(describe("/edit/prod/Deployment/staging/api", "c")).toMatchObject({
      title: "Edit staging/api",
      kind: "edit",
      sub: "c",
    });
    expect(describe("/edit/prod/acme.io%2FDeployment/staging/api", "c").title).toBe("Edit staging/api");
    // The create half on a named cluster, beside the bare `/new` in the table.
    expect(describe("/new/prod", "c")).toMatchObject({ title: "New resource", kind: "edit", sub: "c" });
    // Cluster-scoped: there is no namespace to name.
    expect(describe("/edit/Node/-/worker-1", "c")).toMatchObject({ title: "Edit worker-1", kind: "edit" });
    // Percent-encoded on the way in, so the title is the decoded name.
    expect(describe("/edit/Widget/default/a%2Fb", "c").title).toBe("Edit default/a/b");
  });

  it("names a /resources tab whose name will not decode, instead of throwing", () => {
    // `decodeURIComponent` THROWS a `URIError` on a malformed escape — `%zz`,
    // a truncated multi-byte sequence — and `describe` runs DURING RENDER
    // (`shell/Placeholder` calls it) over routes restored from storage, which
    // `parseTab` accepts as any string. So one corrupted or legacy entry blanked
    // the whole window on every launch, not one tab. This is the fourth site of
    // the same bug: `parseLogsRoute` guarded it, `parseDetailRoute` was given the
    // guard in 77f315a, and these two were missed.
    //
    // The fallback is the RAW segment, not "" and not an invented word:
    // `describe`'s contract is to always name a tab, the raw string is what
    // storage actually holds and what the last-resort branch below already
    // titles from, and two undecodable tabs stay distinguishable in the strip.
    expect(describe("/resources/%zz", "c")).toMatchObject({ title: "%zz", kind: "resource", sub: "c" });
    // The three suffix shapes decorate the same undecodable name.
    expect(describe("/resources/%zz/logs", "c")).toMatchObject({ title: "%zz \u00b7 logs", kind: "logs" });
    expect(describe("/resources/%zz/shell", "c")).toMatchObject({ title: "%zz \u00b7 shell", kind: "terminal" });
    expect(describe("/resources/%zz/forward", "c")).toMatchObject({ title: "%zz \u00b7 forward", kind: "forwards" });
  });

  it("names an /edit tab whose subject will not decode, instead of throwing", () => {
    expect(describe("/edit/%zz", "c")).toMatchObject({ title: "Edit %zz", kind: "edit" });
  });

  it("never throws on any route, however malformed", () => {
    // The contract this pins is `describe`'s, not one branch's: it always names
    // a tab. Unlike the parsers around it, whose contract is `null`, it has no
    // way to say "I cannot" — a throw here is the window's boot.
    for (const route of [
      "/resources/%",
      "/resources/%zz",
      "/resources/%e0%a4%a",
      "/resources/%zz/logs",
      "/edit/%",
      "/edit/%zz",
      "/edit/Pod/default/%zz",
      "/edit/%zz/default/web-1",
      "/k/Pod/default/%zz",
      "/logs/Pod/checkout/%zz",
      "/%zz",
    ]) {
      expect(() => describe(route, "c"), route).not.toThrow();
      expect(describe(route, "c").title, route).not.toBe("");
    }
  });

  it("falls back to the path for a route it has never heard of", () => {
    expect(describe("/whatever", "c")).toMatchObject({ title: "whatever", kind: "control" });
  });

  it("still describes a cluster-scoped route when there is no cluster yet", () => {
    // First launch with no contexts: the tab must still have a title.
    expect(describe("/k/pods").title).toBe("Pods");
    expect(describe("/k/pods").sub).toBeUndefined();
  });

  it("titles /k/events as Events, not its raw slug", () => {
    // events is in K8S_KIND, so isBuiltInKind("events") is true, but the
    // /k/ branch's RESOURCE_LABELS lookup must still resolve it — this pins
    // that against a regression, not against screenFor's routing.
    expect(describe("/k/events", "c")).toMatchObject({ title: "Events", kind: "workloads" });
  });
});

suite("isClusterScopedRoute", () => {
  it("keeps run and stream management available while pausing cluster readers", () => {
    for (const route of ["/agent", "/forwards", "/terminals"]) expect(keepsManagementWhenPaused(route)).toBe(true);
    for (const route of ["/overview", "/helm", "/k/pods"]) expect(keepsManagementWhenPaused(route)).toBe(false);
  });
  it("distinguishes cluster-following routes from app screens", () => {
    for (const route of ["/overview", "/helm", "/forwards", "/terminals", "/k/pods", "/k/Pod/default/web", "/k/prod/Pod/default/web", "/edit/Pod/default/web"]) {
      expect(isClusterScopedRoute(route), route).toBe(true);
    }
    for (const route of ["/", "/settings", "/connections", "/notes"]) {
      expect(isClusterScopedRoute(route), route).toBe(false);
    }
  });
});

suite("screenFor", () => {
  it("resolves the screens that have been ported", () => {
    expect(screenFor("/applog")).toBe(AppLog);
    expect(screenFor("/notes")).toBe(ReleaseNotes);
  });

  it("resolves the tab strip's default cluster route to the Workloads union", () => {
    expect(screenFor("/resources")).toBe(Workloads);
  });

  it("resolves /agent to the full run view, the same store the console dock reads", () => {
    expect(screenFor("/agent")).toBe(Agent);
  });

  it("resolves /events to the Events screen", () => {
    expect(screenFor("/events")).toBe(Events);
  });

  it("resolves /overview to the cluster overview the sidebar already points at", () => {
    // `lib/tree.ts`'s CLUSTER_ROUTES has mapped `overview` to `/overview`
    // since the sidebar was built, so without an entry here the first node in
    // the tree — the one a reader clicks before anything else — lands on the
    // Placeholder while the screen sits there finished.
    expect(screenFor("/overview")).toBe(Overview);
  });

  it("resolves /problems to the cluster triage screen", () => {
    expect(describe("/problems", "prod")).toMatchObject({ title: "Problems", sub: "prod" });
    expect(screenFor("/problems")).toBe(Problems);
  });

  it("resolves both shapes of the logs route to the Logs screen", () => {
    // The bare route is the empty state that asks for a subject; the deep one
    // is a stream. One screen answers both, because `parseLogsRoute` is what
    // tells them apart and it lives inside it.
    expect(screenFor("/logs")).toBe(Logs);
    expect(screenFor(logsRoute("Deployment", "checkout", "checkout-api"))).toBe(Logs);
    expect(screenFor(logsRoute("Pod", "kube-system", "weird/name"))).toBe(Logs);
  });

  it("resolves /forwards to the port forwards screen", () => {
    // The route has parsed to `kind: "forwards"` since the tab strip was
    // built; without an entry here it rendered the Placeholder while the
    // screen sat there finished.
    expect(screenFor("/forwards")).toBe(Forwards);
  });

  it("resolves /terminals to the terminals screen", () => {
    // The row menu's `Open shell` starts a session and then opens this route.
    // Without an entry here it landed the reader on the Placeholder with a
    // live PTY running behind it and nothing on screen to attach to.
    expect(screenFor("/terminals")).toBe(Terminals);
  });

  it("resolves /helm to the helm screen", () => {
    // Cluster-scoped, and the only route that reaches the release table, the
    // diff pane and the four operations. Without an entry here `/helm` titled
    // itself correctly in the strip and then rendered the Placeholder — the
    // sidebar's Helm node led nowhere.
    expect(screenFor("/helm")).toBe(Helm);
  });

  it("resolves /toolbox to the toolbox screen", () => {
    // App-scoped, not cluster-scoped: the managed tools are the machine's,
    // not any one cluster's.
    expect(screenFor("/toolbox")).toBe(Toolbox);
  });

  it("leaves the retired /resources/<name>/forward shape on the Placeholder", () => {
    // NOTHING MINTS THIS ANY MORE. `ResourceMenu.tsx`'s `Port forward` used to,
    // and it carried neither a namespace nor a port — so it could not name a
    // tunnel, and routing it to Forwards would have opened the whole-cluster
    // list under a title claiming one resource. That entry opens §A.4's dialog
    // on the row instead, so the only way to arrive here now is a tab
    // persisted by an older session. It still parses (the strip has to be able
    // to title a restored tab) and it still renders the Placeholder rather
    // than the wrong screen.
    expect(screenFor("/resources/web-1/forward")).toBeNull();
  });

  it("leaves the row menu's older /resources/<name>/logs shape on the Placeholder", () => {
    // NOTHING MINTS THIS ANY MORE either — `Follow logs` opens `logsRoute`.
    // The shape carries neither a kind nor a namespace, so it cannot resolve a
    // subject and must NOT be routed to Logs, which would strand the reader on
    // an unresolvable stream instead of the Placeholder. A tab persisted by an
    // older session is the only way to arrive here; this pins the dead end as
    // a known one.
    expect(screenFor("/resources/web-1/logs")).toBeNull();
  });

  it("resolves /k/events to the Events screen rather than the generic resource list", () => {
    // events is in core's K8S_KIND, so isBuiltInKind("events") is true and,
    // absent a special case, the /k/ prefix loop would hand it to Resources —
    // whose descriptors.ts TYPED table has no "events" entry, so it would
    // fall to the generic three-column (Name/Namespace/Age) descriptor and
    // silently lose Type, Reason, Object, Message and Count.
    expect(screenFor("/k/events")).toBe(Events);
  });

  it("resolves the connections screen, which the cluster rail opens", () => {
    // The rail's `Connection details` has pointed at /connections since the
    // rail was built, and both panes behind it — the cluster table and the
    // Sources rail — were finished before this entry existed, so the menu item
    // opened a correctly titled tab onto the Placeholder.
    expect(screenFor("/connections")).toBe(Connections);
  });

  it("resolves the connect screen, the first-run door", () => {
    // Two controls on /connections open this route — `Add connection` and the
    // empty state's own — and both were built against a route with no entry
    // here, which is the seam the note in `Connections.tsx` left for it. It is
    // also the only screen a reader can be on with no cluster connected, so a
    // Placeholder here is a first run that never gets past the door.
    expect(screenFor("/connect")).toBe(Connect);
  });

  it("resolves /settings, which the titlebar's gear opens", () => {
    // `Chrome`'s gear has pointed at /settings since the chrome was built, and
    // all six panes behind it were finished before this entry existed — so the
    // button opened a correctly titled tab onto the Placeholder, with the
    // Appearance pane's design toggle, the Security pane's `Lock now` and the
    // MCP token all unreachable in the design that owns them.
    expect(screenFor("/settings")).toBe(Settings);
  });

  it("resolves the access explorer, and names its cluster (#157)", () => {
    expect(describe("/access", "prod")).toMatchObject({ title: "Access explorer", sub: "prod", kind: "access" });
    expect(screenFor("/access")).toBe(Access);
    const builder = accessRoute("ci", "builder");
    expect(describe(builder, "prod")).toMatchObject({ title: "builder · access", sub: "prod", kind: "access" });
    expect(screenFor(builder)).toBe(Access);
    // Half a subject, or one that will not decode, is no subject.
    for (const route of ["/access/ci", "/access/ci/", "/access/ci/%zz", "/access/a/b/c"]) {
      expect(parseAccessRoute(route)).toBeNull();
      expect(screenFor(route)).toBeNull();
    }
  });

  it("resolves the topology screen", () => {
    // Registered in the PR that built it. Until then the sidebar entry and
    // the tab title both existed and opened the Placeholder.
    expect(screenFor("/topology")).toBe(Topology);
  });

  it("resolves the incidents screen, which the sidebar opens", () => {
    expect(screenFor("/incidents")).toBe(Incidents);
  });

  it("resolves a built-in kind's list route", () => {
    expect(screenFor("/k/pods")).toBe(Resources);
    expect(screenFor("/k/deployments")).toBe(Resources);
  });

  it("resolves a custom resource's list route", () => {
    // One screen answers every `/k/` route, so a slug nobody enumerated —
    // a CRD this cluster happens to have — reaches the same one.
    expect(screenFor("/k/widgets.example.com")).toBe(Resources);
  });

  it("resolves a detail route to the detail screen, not the list screen they share a prefix with", () => {
    // /k/pods (a list) and /k/Pod/default/web-1 (a detail) share the "/k/"
    // prefix. Get this wrong and every detail route in the app renders the
    // list screen as if the resource's name were just another kind slug.
    expect(screenFor("/k/pods")).toBe(Resources);
    expect(screenFor("/k/Pod/default/web-1")).toBe(ResourceDetailScreen);
    // The cluster-scoped sentinel is a namespace segment like any other, so a
    // Node's route resolves the same way a Pod's does.
    expect(screenFor("/k/Node/-/worker-1")).toBe(ResourceDetailScreen);
    // And with the cluster a detail tab is pinned to (#834).
    expect(screenFor("/k/prod/Pod/default/web-1")).toBe(ResourceDetailScreen);
  });

  it("keeps a custom resource's detail route on the detail screen", () => {
    // A CRD's kind can be anything, including something that reads like a
    // slug — the segment COUNT is what tells a detail route from a list one.
    expect(screenFor("/k/Widget/default/left")).toBe(ResourceDetailScreen);
    expect(screenFor("/k/widgets.example.com")).toBe(Resources);
  });

  it("resolves a detail route whose name needed encoding", () => {
    // `detailRoute` percent-encodes every segment; a name with a slash in it
    // would otherwise split into six and match nothing at all.
    expect(screenFor("/k/Pod/default/web%2F1")).toBe(ResourceDetailScreen);
  });

  it("still refuses a route with no screen", () => {
    // `/k/` on its own names no kind, so it is not a route: a prefix that
    // matched itself would render the list screen with an empty slug.
    for (const route of ["/k/", "/logs/", "constructor"]) {
      expect(screenFor(route), route).toBeNull();
    }
  });

  it("does not hand out Object.prototype members as screens", () => {
    // A route is a string from a tab, which can come from a persisted session
    // or a resource name. `SCREENS["constructor"]` on a plain object literal is
    // a function, so `Body` would have rendered `Object` as a component.
    for (const route of ["constructor", "/constructor", "toString", "__proto__", "hasOwnProperty"]) {
      expect(screenFor(route), route).toBeNull();
    }
  });
});

suite("describe against inherited keys", () => {
  it("falls through to the default title rather than a prototype member", () => {
    // Same hole as `screenFor`: `APP_SCOPED["constructor"]` on a plain object
    // literal is truthy, and spreading a function produced a title-less tab.
    expect(describe("constructor", "c")).toMatchObject({ title: "constructor", kind: "control" });
    expect(describe("/constructor", "c")).toMatchObject({ title: "constructor", kind: "control" });
    expect(describe("toString", "c").title).toBe("toString");
  });
});

suite("ScreenComponent", () => {
  /**
   * Compile-time, and that is the whole point of it: these two assertions are
   * checked by `tsc --noEmit`, not by the runtime expectation under them.
   *
   * `Settings` needs `ported` and `onSwitchToClassic`, and ui-next CANNOT
   * import them — this package depends on `@srelens/core` and
   * `@srelens/ui-kit`, `apps/desktop` depends on this package, so
   * `apps/desktop/src/design` is a genuine cycle with no alias to shortcut it.
   * They arrive by root injection instead, down the path `Placeholder` already
   * uses: `main.tsx` → `NextApp` → `Window` → `Body` → the screen.
   *
   * Narrowing `ScreenComponent` back to `{ route: string }` therefore fails
   * the typecheck HERE, next to the reason, rather than at the one call site
   * that happens to need the props.
   */
  it("carries what the host injects, so a screen can ask for it", () => {
    const injected: ScreenComponent = (props: RoutedScreenProps) => {
      void props.route;
      void props.ported.join(", ");
      void props.onSwitchToClassic;
      return null;
    };
    expect(injected).toBeTypeOf("function");
  });

  it("still accepts a screen that wants nothing but its route", () => {
    // The other fourteen screens take `{ route }` alone and must keep doing
    // so: widening the table's type is not a demand on every entry in it.
    const plain: ScreenComponent = ({ route }: { route: string }) => {
      void route;
      return null;
    };
    expect(plain).toBeTypeOf("function");
  });
});

it("registers the app landing page", () => { expect(screenFor("/")?.name).toBe("Home"); });

it("describes resource identity for tab hints without guessing a namespace", async () => {
  const {tabDetail}=await import("./routes");
  expect(tabDetail("/edit/prod/ConfigMap/monitoring/config")).toBe("ConfigMap · monitoring");
  expect(tabDetail("/k/Node/-/node-1")).toBe("Node · Cluster-scoped");
  expect(tabDetail("/logs/Pod/default/app")).toBe("Pod · default");
  expect(tabDetail("/access/ci/builder")).toBe("ServiceAccount · ci");
  expect(tabDetail("/overview")).toBeUndefined();
});

it("distinguishes operation tabs by their report or image subject", () => {
  expect(describe("/extension-operation-contexts/config%23demo/org.srelens.trivy/3/findings/" + encodeURIComponent(JSON.stringify({reportId:"report-a"}))).title).toBe("Findings · report-a");
  expect(describe("/extension-operation-contexts/config%23demo/org.srelens.trivy/3/findings/" + encodeURIComponent(JSON.stringify({reportId:"report-b"}))).title).toBe("Findings · report-b");
});
