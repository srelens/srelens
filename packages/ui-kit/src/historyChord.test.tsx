import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { DrillCard } from "./DrillCard";
import { ResizeHandle } from "./ResizeHandle";
import { ResourceTree } from "./ResourceTree";
import { Table } from "./Table";
import { Tabs } from "./Tabs";

/**
 * Alt+Left and Alt+Right are Back and Forward for the whole window. A control
 * that also answers its plain arrows changed under the reader on the way out:
 * leaving Settings with Density focused picked another density, and saved it.
 *
 * A control says it took a key by stopping the browser's own use of it, which
 * is what `fireEvent` reports as `false`.
 */
describe("Alt with an arrow is the window's, not the focused control's", () => {
  const pair = [
    { id: "a", label: "A" },
    { id: "b", label: "B" },
  ];
  it.each([
    ["Tabs", () => {
      render(<Tabs label="Density" tabs={pair} active="a" onChange={vi.fn()} />);
      return screen.getByRole("tab", { name: "A" });
    }],
    ["DrillCard", () => {
      render(<DrillCard steps={pair.map((s) => ({ ...s, content: s.label }))} active="a" onActiveChange={vi.fn()} />);
      return screen.getAllByRole("tab")[0];
    }],
    ["ResizeHandle", () => {
      render(<ResizeHandle label="Resize" width={190} minWidth={180} maxWidth={200} onResize={vi.fn()} />);
      return screen.getByRole("separator");
    }],
    ["ResourceTree", () => {
      render(<ResourceTree label="Resources" nodes={[{ id: "g", label: "Group", defaultExpanded: false, children: pair }]} onActivate={vi.fn()} />);
      return screen.getByRole("treeitem", { name: "Group" });
    }],
    ["a Table column's handle", () => {
      render(<Table columns={[{ key: "name", header: "Name" }]} data={[{ name: "web" }]} getRowKey={(r) => r.name} />);
      return screen.getByRole("separator", { name: "Resize Name column" });
    }],
  ])("%s", (_name, draw) => {
    const control = draw();
    control.focus();
    expect(fireEvent.keyDown(control, { key: "ArrowRight", altKey: true })).toBe(true);
    expect(fireEvent.keyDown(control, { key: "ArrowRight" })).toBe(false);
  });
});
