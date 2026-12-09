import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { ApiError } from "../api";
import type { Capability } from "../types";

const apiCommandMock = vi.fn();
const useAuthMock = vi.fn();

vi.mock("../api", async () => {
  const actual = await vi.importActual<typeof import("../api")>("../api");
  return {
    ...actual,
    apiCommand: (...args: unknown[]) => apiCommandMock(...args),
  };
});

vi.mock("../auth", () => ({
  useAuth: () => useAuthMock(),
}));

import Library from "./Library";

function mockCaps(caps: Capability[]) {
  const capSet = new Set(caps);
  useAuthMock.mockReturnValue({
    isAuthed: true,
    caps: capSet,
    can: (cap: Capability) => capSet.has("*") || capSet.has(cap),
    userId: null,
  });
}

/**
 * Wires `apiCommandMock` to a small in-memory root list so `roots_add` /
 * `roots_remove` mutate it and the response matches what the real server
 * returns: the updated roots list after the change.
 */
function setupRootsApi(initialRoots: string[]) {
  let roots = initialRoots;
  apiCommandMock.mockImplementation(async (body: Record<string, unknown>) => {
    switch (body.command) {
      case "roots_list":
        return { output: "roots", roots };
      case "roots_add":
        roots = [...roots, body.path as string];
        return { output: "roots", roots };
      case "roots_remove":
        roots = roots.filter((p) => p !== body.path);
        return { output: "roots", roots };
      case "rescan":
        return { output: "rescanned", index_version: 9 };
      default:
        throw new Error(`unexpected command: ${String(body.command)}`);
    }
  });
}

beforeEach(() => {
  apiCommandMock.mockReset();
  useAuthMock.mockReset();
});

/**
 * Render the Library page and, when the caller can manage (whose default tab is
 * Browse), switch to the Manage tab, where the roots / rescan / upload controls
 * these tests exercise now live. An upload-only caller has a single tab and no
 * tab bar, so there is nothing to click.
 */
function renderLibrary() {
  render(<Library />);
  const manageTab = screen.queryByRole("button", { name: "Manage" });
  if (manageTab) {
    fireEvent.click(manageTab);
  }
}

test("renders roots from roots_list when the caller has library:manage", async () => {
  mockCaps(["library:manage"]);
  setupRootsApi(["/mnt/music", "/mnt/flac"]);

  renderLibrary();

  await waitFor(() => expect(screen.getByText("/mnt/music")).toBeInTheDocument());
  expect(screen.getByText("/mnt/flac")).toBeInTheDocument();
  expect(apiCommandMock).toHaveBeenCalledWith({ command: "roots_list" });
});

test("adding a root calls roots_add with the path and updates the list from the response", async () => {
  mockCaps(["library:manage"]);
  setupRootsApi(["/mnt/music"]);

  renderLibrary();
  await waitFor(() => expect(screen.getByText("/mnt/music")).toBeInTheDocument());

  fireEvent.change(screen.getByLabelText(/add a root/i), {
    target: { value: "/mnt/new-root" },
  });
  fireEvent.click(screen.getByRole("button", { name: /^add root$/i }));

  await waitFor(() => expect(screen.getByText("/mnt/new-root")).toBeInTheDocument());
  expect(apiCommandMock).toHaveBeenCalledWith({
    command: "roots_add",
    path: "/mnt/new-root",
  });
  // The input clears after a successful add.
  expect(screen.getByLabelText(/add a root/i)).toHaveValue("");
});

test("a roots_add 4xx shows the server message inline and keeps the input filled in", async () => {
  mockCaps(["library:manage"]);
  apiCommandMock.mockImplementation(async (body: Record<string, unknown>) => {
    if (body.command === "roots_list") {
      return { output: "roots", roots: ["/mnt/music"] };
    }
    if (body.command === "roots_add") {
      throw new ApiError(400, "not a readable directory");
    }
    throw new Error(`unexpected command: ${String(body.command)}`);
  });

  renderLibrary();
  await waitFor(() => expect(screen.getByText("/mnt/music")).toBeInTheDocument());

  fireEvent.change(screen.getByLabelText(/add a root/i), {
    target: { value: "/not/a/dir" },
  });
  fireEvent.click(screen.getByRole("button", { name: /^add root$/i }));

  await waitFor(() =>
    expect(screen.getByRole("alert")).toHaveTextContent(/not a readable directory/i),
  );
  expect(screen.getByLabelText(/add a root/i)).toHaveValue("/not/a/dir");
  // The roots list itself is untouched by the rejected add.
  expect(screen.queryByText("/not/a/dir")).not.toBeInTheDocument();
});

test("Remove opens a confirm dialog and calls roots_remove with that path, then updates the list", async () => {
  mockCaps(["library:manage"]);
  setupRootsApi(["/mnt/music", "/mnt/flac"]);

  renderLibrary();
  await waitFor(() => expect(screen.getByText("/mnt/music")).toBeInTheDocument());

  const musicRow = screen.getByText("/mnt/music").closest("li")!;
  fireEvent.click(within(musicRow).getByRole("button", { name: /remove/i }));

  const dialog = screen.getByRole("dialog", { name: /remove root/i });
  expect(
    within(dialog).getByText(
      /remove root \/mnt\/music\? tracks under it leave the library on the next rescan\./i,
    ),
  ).toBeInTheDocument();

  fireEvent.click(within(dialog).getByRole("button", { name: /^remove$/i }));

  await waitFor(() => expect(screen.queryByText("/mnt/music")).not.toBeInTheDocument());
  expect(apiCommandMock).toHaveBeenCalledWith({
    command: "roots_remove",
    path: "/mnt/music",
  });
  expect(screen.getByText("/mnt/flac")).toBeInTheDocument();
});

test("Rescan calls rescan and surfaces the new index_version", async () => {
  mockCaps(["library:manage"]);
  setupRootsApi(["/mnt/music"]);

  renderLibrary();
  await waitFor(() => expect(screen.getByText("/mnt/music")).toBeInTheDocument());

  fireEvent.click(screen.getByRole("button", { name: /rescan library/i }));

  await waitFor(() => expect(screen.getByText(/index v9/i)).toBeInTheDocument());
  expect(apiCommandMock).toHaveBeenCalledWith({ command: "rescan" });
});

test("with only library:upload, the roots/rescan section does not render and roots_list is not called", () => {
  mockCaps(["library:upload"]);

  renderLibrary();

  expect(screen.queryByText(/^roots$/i)).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /rescan library/i })).not.toBeInTheDocument();
  expect(apiCommandMock).not.toHaveBeenCalled();
  // The upload section still renders, with no target-root select since
  // there is no roots list to offer (the server defaults to its first root).
  expect(screen.getByText(/^upload$/i)).toBeInTheDocument();
  expect(screen.queryByLabelText(/upload to/i)).not.toBeInTheDocument();
});

test("with only library:manage, the upload section does not render", async () => {
  mockCaps(["library:manage"]);
  setupRootsApi(["/mnt/music"]);

  renderLibrary();
  await waitFor(() => expect(screen.getByText("/mnt/music")).toBeInTheDocument());

  expect(screen.queryByText(/^upload$/i)).not.toBeInTheDocument();
  expect(screen.queryByLabelText(/choose audio files to upload/i)).not.toBeInTheDocument();
});

test("with both library:manage and library:upload, the dropzone's target-root select is populated from the fetched roots", async () => {
  mockCaps(["library:manage", "library:upload"]);
  setupRootsApi(["/mnt/music", "/mnt/flac"]);

  renderLibrary();

  await waitFor(() => expect(screen.getByLabelText(/upload to/i)).toBeInTheDocument());

  const select = screen.getByLabelText(/upload to/i);
  expect(select).toBeInTheDocument();
  expect(screen.getByRole("option", { name: "/mnt/music" })).toBeInTheDocument();
  expect(screen.getByRole("option", { name: "/mnt/flac" })).toBeInTheDocument();
});
