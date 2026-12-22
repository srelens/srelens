/** The Updates tab and the downgrade warning (#563). */
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
vi.mock("@srelens/core", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@srelens/core")>()),
  isTauri: () => true,
  listExtensionCatalog: vi.fn(),
  reviewCatalogExtension: vi.fn(),
  listExtensions: vi.fn(),
  configureExtensions: vi.fn(),
  validateExtension: vi.fn(),
  listContexts: vi.fn(),
  onExtensionInventoryChanged: vi.fn(),
}));
import {
  configureExtensions,
  listContexts,
  listExtensionCatalog,
  listExtensions,
  onExtensionInventoryChanged,
  reviewCatalogExtension,
  validateExtension,
} from "@srelens/core";
import { ExtensionManager } from "./Extensions";

const app = (id: string, name: string, version: string, extra: object = {}) => ({
  manifest: {
    id, name, version, permissions: ["k8s.listCustomResource"], capabilities: [],
    contributions: { pages: [], detailTabs: [], detailLinks: [] },
  },
  enabled: true, revision: 7, grants: ["k8s.listCustomResource"], settings: {},
  source: "catalog", installedAt: 1, history: [], ...extra,
});
const entry = (id: string, name: string, version: string) => ({
  id, name, description: `${name} resources`, repository: "https://github.com/example/app", license: "MIT",
  release: { version, sha256: `sha-${id}`, srelensApiVersion: "^0.4", prerelease: false },
});
const catalog = (extensions: object[], extra: object = {}) =>
  ({ catalog: { extensions }, fetchedAt: 1, stale: false, error: null, hostApiVersions: ["0.4.0"], incompatible: [], ...extra }) as any;
const inventory = (...plugins: object[]) => ({ schemaVersion: 1, nextRevision: 9, plugins }) as any;
const access = { previousRevision: 7, added: [], removed: [], unchanged: ["Grant k8s.listCustomResource"] };

const outdated = app("org.test.flux", "Flux", "0.9.0", { update: { version: "0.10.0", sha256: "sha-org.test.flux", prerelease: false } });
const current = app("org.test.argo", "Argo", "1.0.0");

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(listExtensions).mockResolvedValue(inventory(outdated, current));
  vi.mocked(listExtensionCatalog).mockResolvedValue(
    catalog([entry("org.test.flux", "Flux", "0.10.0"), entry("org.test.argo", "Argo", "1.0.0"), entry("org.test.other", "Other", "1.0.0")]),
  );
  vi.mocked(configureExtensions).mockResolvedValue({} as any);
  vi.mocked(validateExtension).mockResolvedValue({ errors: [], permissionDiff: access });
  vi.mocked(listContexts).mockResolvedValue({ contexts: [] });
  vi.mocked(onExtensionInventoryChanged).mockResolvedValue(() => {});
});

const openUpdates = async () => fireEvent.click(await screen.findByRole("tab", { name: /^Updates/ }));

it("counts the updates on the tab and marks the app, before the catalog is opened", async () => {
  render(<ExtensionManager />);
  expect(await screen.findByRole("tab", { name: "Updates (1)" })).toBeTruthy();
  expect(screen.getAllByText("0.10.0 available")).toHaveLength(1);
  expect(listExtensionCatalog).not.toHaveBeenCalled();
});

it("lists only the apps with an update, and updates one through the permission review", async () => {
  const source = JSON.stringify({ ...outdated.manifest, version: "0.10.0" });
  vi.mocked(reviewCatalogExtension).mockResolvedValue({ manifest: source });
  render(<ExtensionManager />);
  await openUpdates();
  const row = await screen.findByRole("article", { name: "Flux" });
  expect(row.textContent).toContain("0.9.0");
  expect(row.textContent).toContain("0.10.0");
  expect(screen.queryByRole("article", { name: "Argo" })).toBeNull();
  expect(screen.queryByRole("article", { name: "Other" })).toBeNull();
  fireEvent.click(within(row).getByRole("button", { name: "Review update" }));
  const update = await screen.findByRole("button", { name: "Update and grant permissions" });
  expect(reviewCatalogExtension).toHaveBeenCalledWith("org.test.flux", "sha-org.test.flux");
  // Nothing installs by itself.
  expect(configureExtensions).not.toHaveBeenCalled();
  fireEvent.click(update);
  await waitFor(() => expect(configureExtensions).toHaveBeenCalledWith({
    action: "install", manifest: source, grants: ["k8s.listCustomResource"], reviewedRevision: 7,
  }));
});

it("reads the apps again once the catalog has loaded, which is what marks them", async () => {
  vi.mocked(listExtensions).mockResolvedValueOnce(inventory({ ...outdated, update: undefined }, current));
  render(<ExtensionManager />);
  await openUpdates();
  expect(await screen.findByRole("article", { name: "Flux" })).toBeTruthy();
  expect(screen.getByRole("tab", { name: "Updates (1)" })).toBeTruthy();
});

it("says there are no updates only of the apps the catalog lists", async () => {
  vi.mocked(listExtensions).mockResolvedValue(inventory(current, app("org.test.mine", "Mine", "0.1.0")));
  render(<ExtensionManager />);
  await openUpdates();
  expect(await screen.findByText("No updates")).toBeTruthy();
  // One this host is too old for is not listed, so it must not read as none published.
  expect(screen.getByText("Only versions this srelens can install are offered.")).toBeTruthy();
  expect(screen.getByText("Not in the catalog, so not checked: Mine.")).toBeTruthy();
});

it("does not call a catalog it could not refresh up to date", async () => {
  vi.mocked(listExtensions).mockResolvedValue(inventory(current));
  vi.mocked(listExtensionCatalog).mockResolvedValue(catalog([entry("org.test.argo", "Argo", "1.0.0")], { stale: true, error: "offline" }));
  render(<ExtensionManager />);
  await openUpdates();
  expect(await screen.findByText("No updates in the cached catalog")).toBeTruthy();
  expect(screen.getByText(/offline/)).toBeTruthy();
  expect(screen.queryByText("No updates")).toBeNull();
});

it("reports a catalog that did not load as a failure, not as no updates", async () => {
  vi.mocked(listExtensions).mockResolvedValue(inventory(current));
  vi.mocked(listExtensionCatalog).mockRejectedValue(new Error("offline"));
  render(<ExtensionManager />);
  await openUpdates();
  expect(await screen.findByText("offline")).toBeTruthy();
  expect(screen.queryByText(/No updates/)).toBeNull();
});

it("installs an older version only once the reader has accepted the risk it names", async () => {
  vi.mocked(listExtensions).mockResolvedValue(inventory(outdated));
  vi.mocked(validateExtension).mockResolvedValue({ errors: [], permissionDiff: access, downgradeFrom: "0.9.0" });
  const source = JSON.stringify({ ...outdated.manifest, version: "0.8.0" });
  render(<ExtensionManager />);
  fireEvent.change(await screen.findByLabelText("Local app manifest (JSON)"), { target: { value: source } });
  fireEvent.click(screen.getByRole("button", { name: "Review manifest" }));
  const review = await screen.findByLabelText("Review app permissions");
  const accept = await within(review).findByRole("checkbox", { name: "Go back to 0.8.0 anyway" });
  expect(review.textContent).toContain("0.8.0 is older than 0.9.0");
  expect(review.textContent).toMatch(/security/);
  const install = within(review).getByRole("button", { name: "Downgrade and grant permissions" }) as HTMLButtonElement;
  expect(install.disabled).toBe(true);
  fireEvent.click(accept);
  expect(install.disabled).toBe(false);
  fireEvent.click(install);
  await waitFor(() => expect(configureExtensions).toHaveBeenCalledWith({
    action: "install", manifest: source, grants: ["k8s.listCustomResource"], reviewedRevision: 7, downgradeFrom: "0.9.0",
  }));
});

it("asks for the risk again on every review", async () => {
  vi.mocked(listExtensions).mockResolvedValue(inventory(outdated));
  vi.mocked(validateExtension).mockResolvedValue({ errors: [], permissionDiff: access, downgradeFrom: "0.9.0" });
  render(<ExtensionManager />);
  fireEvent.change(await screen.findByLabelText("Local app manifest (JSON)"), {
    target: { value: JSON.stringify({ ...outdated.manifest, version: "0.8.0" }) },
  });
  fireEvent.click(screen.getByRole("button", { name: "Review manifest" }));
  fireEvent.click(await screen.findByRole("checkbox", { name: "Go back to 0.8.0 anyway" }));
  fireEvent.click(screen.getByRole("button", { name: "Review manifest" }));
  const install = await screen.findByRole("button", { name: "Downgrade and grant permissions" });
  expect((install as HTMLButtonElement).disabled).toBe(true);
});

it("rolls back to an older version only once the reader has accepted the risk", async () => {
  const kept = (version: string, revision: number, extra: object = {}) =>
    ({ manifest: { ...outdated.manifest, version }, grants: outdated.grants, revision, source: "catalog", installedAt: 1, ...extra });
  vi.mocked(listExtensions).mockResolvedValue(inventory({
    ...outdated, history: [kept("0.9.5", 6), kept("0.8.0", 5, { downgradeFrom: "0.9.0" })],
  }));
  render(<ExtensionManager />);
  fireEvent.click(await screen.findByRole("button", { name: "Details for Flux" }));
  fireEvent.click(screen.getByRole("button", { name: "Roll back to 0.8.0" }));
  const review = screen.getByRole("region", { name: "Review rollback" });
  expect(review.textContent).toContain("0.8.0 is older than 0.9.0");
  const confirm = within(review).getByRole("button", { name: "Roll back" }) as HTMLButtonElement;
  expect(confirm.disabled).toBe(true);
  fireEvent.click(within(review).getByRole("checkbox", { name: "Go back to 0.8.0 anyway" }));
  // Choosing another version drops the acceptance; a newer one needs none.
  fireEvent.click(screen.getByRole("button", { name: "Roll back to 0.9.5" }));
  expect(within(review).queryByRole("checkbox")).toBeNull();
  expect(confirm.disabled).toBe(false);
  fireEvent.click(screen.getByRole("button", { name: "Roll back to 0.8.0" }));
  expect(confirm.disabled).toBe(true);
  fireEvent.click(within(review).getByRole("checkbox", { name: "Go back to 0.8.0 anyway" }));
  fireEvent.click(confirm);
  await waitFor(() => expect(configureExtensions).toHaveBeenCalledWith({
    action: "rollback", id: "org.test.flux", revision: 5, grants: outdated.grants, downgradeFrom: "0.9.0",
  }));
});
