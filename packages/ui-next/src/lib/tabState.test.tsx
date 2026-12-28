import type { ReactNode } from "react";
import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type { ClusterContext } from "@srelens/core";
import { defaultState } from "./tabs";
import { TabScope } from "./tabScope";
import { useLockState, useTabState } from "./tabState";
import { lockWorkspace, resetLock } from "../shell/LockGate";
import * as store from "./tabsStore";

const ROUTE = "/new/prod";
const ctx = (id: string): ClusterContext => ({
  name: id, stableId: id, key: id, cluster: id, server: "", isCurrent: false, sourceFile: "", authKind: "token",
});

function mount(tab: string | null, route = ROUTE, first = "first") {
  const wrapper = ({ children }: { children: ReactNode }) => <TabScope.Provider value={tab}>{children}</TabScope.Provider>;
  return renderHook(() => useTabState(route, "text", () => first), { wrapper });
}
const activeId = () => store.currentWorkspace().activeId;

beforeEach(() => {
  store.setState(defaultState([ctx("prod"), ctx("stage")]));
  store.openTab(ROUTE);
});

describe("useTabState", () => {
  it("gives a remounted screen what its tab held", () => {
    const { result, unmount } = mount(activeId());
    act(() => result.current[1]("typed"));
    act(() => result.current[1]((now) => `${now} twice`));
    expect(result.current[0]).toBe("typed twice");
    unmount();
    expect(mount(activeId()).result.current[0]).toBe("typed twice");
  });

  it("keeps the first value too, whatever a later mount would have started with", () => {
    mount(activeId()).unmount();
    expect(mount(activeId(), ROUTE, "second").result.current[0]).toBe("first");
  });

  it("takes a write that lands while the screen is unmounted", () => {
    const { result, unmount } = mount(activeId());
    act(() => result.current[1]("typed"));
    const set = result.current[1];
    unmount();
    set("applied");
    expect(mount(activeId()).result.current[0]).toBe("applied");
  });

  it("keeps two tabs on one route apart", () => {
    const first = activeId();
    store.duplicateTab(first);
    const second = store.currentWorkspace().tabs.find((t) => t.route === ROUTE && t.id !== first)!.id;
    const { result } = mount(first);
    act(() => result.current[1]("typed"));
    expect(mount(second).result.current[0]).toBe("first");
  });

  it("forgets a closed tab, and a late write does not bring it back", () => {
    const tab = activeId();
    const { result, unmount } = mount(tab);
    act(() => result.current[1]("typed"));
    const set = result.current[1];
    const open = store.getState();
    act(() => store.closeTab(tab));
    unmount();
    set("late");
    store.setState(open);
    expect(mount(tab).result.current[0]).toBe("first");
  });

  it("keeps a tab that is put away with its cluster or its workspace", () => {
    store.openTab("/k/pods", { clusterName: "prod" });
    const tab = activeId();
    const { result, unmount } = mount(tab, "/k/pods");
    act(() => result.current[1]("typed"));
    unmount();
    store.setActiveCluster("stage");
    expect(store.currentWorkspace().tabs.some((t) => t.id === tab)).toBe(false);
    store.createWorkspace("Other", []);
    expect(mount(tab, "/k/pods").result.current[0]).toBe("typed");
  });

  it("puts nothing in the tabs that are saved to disk", () => {
    const before = store.getState();
    const { result } = mount(activeId());
    act(() => result.current[1]("s3cret"));
    expect(store.getState()).toBe(before);
  });

  it("is plain state outside a tab", () => {
    const { result, unmount } = mount(null);
    act(() => result.current[1]("typed"));
    expect(result.current[0]).toBe("typed");
    unmount();
    expect(mount(null).result.current[0]).toBe("first");
  });
});

describe("useLockState", () => {
  function carry(name = "text", first = "first") {
    const wrapper = ({ children }: { children: ReactNode }) => (
      <TabScope.Provider value={tab}>{children}</TabScope.Provider>
    );
    return renderHook(() => useLockState(name, () => first), { wrapper });
  }
  let tab: string | null;
  beforeEach(() => {
    resetLock();
    tab = activeId();
  });
  afterEach(resetLock);

  /** The lock screen replaces the tabs; unlocking mounts them again. */
  function lock(view: { unmount(): void }) {
    lockWorkspace();
    view.unmount();
    resetLock();
  }

  it("gives back what a lock took off the screen", () => {
    const view = carry();
    act(() => view.result.current[1]("typed"));
    lock(view);
    expect(carry().result.current[0]).toBe("typed");
  });

  it("forgets when the screen goes for any other reason", () => {
    const view = carry();
    act(() => view.result.current[1]("typed"));
    view.unmount();
    expect(carry().result.current[0]).toBe("first");
  });

  it("gives it back once", () => {
    const view = carry();
    act(() => view.result.current[1]("typed"));
    lock(view);
    carry().unmount();
    expect(carry().result.current[0]).toBe("first");
  });

  it("does not bring back a tab that closed behind the lock", () => {
    const view = carry();
    act(() => view.result.current[1]("typed"));
    const open = store.getState();
    lock(view);
    store.closeTab(tab!);
    store.setState(open);
    expect(carry().result.current[0]).toBe("first");
  });

  it("is plain state outside a tab", () => {
    tab = null;
    const view = carry();
    act(() => view.result.current[1]("typed"));
    lock(view);
    expect(carry().result.current[0]).toBe("first");
  });
});
