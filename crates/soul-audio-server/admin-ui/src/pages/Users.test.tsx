import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { ApiError, AuthRequiredError } from "../api";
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

import Users from "./Users";

interface Row {
  id: number;
  name: string;
  caps: Capability[];
}

/**
 * Wires `apiCommandMock` to a small in-memory roster so `user_remove` /
 * `user_add` / `user_set_caps` mutate it and the next `user_list` (the
 * refetch every mutation triggers) reflects the change, the same way the
 * real server would.
 */
function setupApi(initialUsers: Row[]) {
  let users = initialUsers;
  apiCommandMock.mockImplementation(async (body: Record<string, unknown>) => {
    switch (body.command) {
      case "user_list":
        return { output: "users", users };
      case "user_remove":
        users = users.filter((u) => u.id !== body.id);
        return { output: "done" };
      case "user_passwd":
        return { output: "done" };
      case "user_set_caps":
        users = users.map((u) =>
          u.id === body.id ? { ...u, caps: body.caps as Capability[] } : u,
        );
        return { output: "done" };
      case "user_add": {
        const id = users.reduce((max, u) => Math.max(max, u.id), 0) + 1;
        const created = { id, name: body.name as string, caps: body.caps as Capability[] };
        users = [...users, created];
        return { output: "user_created", ...created };
      }
      default:
        throw new Error(`unexpected command: ${String(body.command)}`);
    }
  });
}

beforeEach(() => {
  apiCommandMock.mockReset();
  useAuthMock.mockReset();
  useAuthMock.mockReturnValue({
    isAuthed: true,
    caps: new Set(["*"]),
    can: () => true,
    userId: null,
  });
});

test("renders rows with names, ids, and capability badges", async () => {
  apiCommandMock.mockResolvedValueOnce({
    output: "users",
    users: [
      { id: 1, name: "root", caps: ["*"] },
      { id: 2, name: "uploader", caps: ["stream", "library:upload"] },
    ],
  });

  render(<Users />);

  await waitFor(() => expect(screen.getByText("root")).toBeInTheDocument());
  expect(apiCommandMock).toHaveBeenCalledWith({ command: "user_list" });

  expect(screen.getByText("uploader")).toBeInTheDocument();
  expect(screen.getByText("#1")).toBeInTheDocument();
  expect(screen.getByText("#2")).toBeInTheDocument();
  expect(screen.getByText("stream")).toBeInTheDocument();
  expect(screen.getByText("library:upload")).toBeInTheDocument();
});

test("renders the wildcard capability as an Admin badge, not the raw token", async () => {
  apiCommandMock.mockResolvedValueOnce({
    output: "users",
    users: [{ id: 1, name: "root", caps: ["*"] }],
  });

  render(<Users />);

  await waitFor(() => expect(screen.getByText("Admin")).toBeInTheDocument());
  expect(screen.queryByText("*")).not.toBeInTheDocument();
});

test("shows a loading state before the users resolve", () => {
  apiCommandMock.mockReturnValueOnce(new Promise(() => {}));

  render(<Users />);

  expect(screen.getByText(/loading users/i)).toBeInTheDocument();
});

test("a 403 from user_list renders an error message, not a crash", async () => {
  apiCommandMock.mockRejectedValueOnce(new ApiError(403, "forbidden"));

  render(<Users />);

  await waitFor(() =>
    expect(screen.getByRole("alert")).toHaveTextContent(/forbidden/i),
  );
});

test("an AuthRequiredError is swallowed quietly instead of rendering an error", async () => {
  apiCommandMock.mockRejectedValueOnce(new AuthRequiredError());

  render(<Users />);

  await waitFor(() =>
    expect(screen.queryByText(/loading users/i)).not.toBeInTheDocument(),
  );
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

test("the Add user button is enabled and opens the add-user dialog", async () => {
  setupApi([{ id: 1, name: "root", caps: ["*"] }]);

  render(<Users />);
  await waitFor(() => expect(screen.getByText("root")).toBeInTheDocument());

  const addButton = screen.getByRole("button", { name: /^add user$/i });
  expect(addButton).not.toBeDisabled();
  fireEvent.click(addButton);

  const dialog = screen.getByRole("dialog", { name: /^add user$/i });
  expect(within(dialog).getByLabelText(/^name$/i)).toBeInTheDocument();
  expect(within(dialog).getByLabelText(/^password$/i)).toBeInTheDocument();
});

test("adding a user calls user_add and refetches the list", async () => {
  setupApi([{ id: 1, name: "root", caps: ["*"] }]);

  render(<Users />);
  await waitFor(() => expect(screen.getByText("root")).toBeInTheDocument());

  fireEvent.click(screen.getByRole("button", { name: /^add user$/i }));
  const dialog = screen.getByRole("dialog", { name: /^add user$/i });
  fireEvent.change(within(dialog).getByLabelText(/^name$/i), {
    target: { value: "newperson" },
  });
  fireEvent.change(within(dialog).getByLabelText(/^password$/i), {
    target: { value: "a-strong-password" },
  });
  fireEvent.click(within(dialog).getByRole("button", { name: /^add user$/i }));

  await waitFor(() => expect(screen.getByText("newperson")).toBeInTheDocument());
  expect(apiCommandMock).toHaveBeenCalledWith({
    command: "user_add",
    name: "newperson",
    password: "a-strong-password",
    caps: ["stream"],
  });
});

test("Edit caps opens a dialog with the name read-only and the picker prefilled", async () => {
  setupApi([{ id: 2, name: "uploader", caps: ["stream", "library:upload"] }]);

  render(<Users />);
  await waitFor(() => expect(screen.getByText("uploader")).toBeInTheDocument());

  fireEvent.click(screen.getByRole("button", { name: /edit caps/i }));

  const dialog = screen.getByRole("dialog", {
    name: /edit capabilities for uploader/i,
  });
  // The name field is not editable in this mode.
  expect(within(dialog).queryByRole("textbox")).not.toBeInTheDocument();
  // The user's existing caps (stream + library:upload) match the Uploader preset exactly.
  expect(within(dialog).getByRole("radio", { name: /^uploader$/i })).toHaveAttribute(
    "aria-checked",
    "true",
  );
});

test("Reset password opens a dialog, submits, and shows a confirmation", async () => {
  setupApi([{ id: 3, name: "jdoe", caps: ["stream"] }]);

  render(<Users />);
  await waitFor(() => expect(screen.getByText("jdoe")).toBeInTheDocument());

  fireEvent.click(screen.getByRole("button", { name: /reset password/i }));
  const dialog = screen.getByRole("dialog", { name: /reset password for jdoe/i });
  fireEvent.change(within(dialog).getByLabelText(/new password for jdoe/i), {
    target: { value: "new-secret-1" },
  });
  fireEvent.click(within(dialog).getByRole("button", { name: /^reset password$/i }));

  await waitFor(() =>
    expect(within(dialog).getByText(/password for jdoe has been reset/i)).toBeInTheDocument(),
  );
  expect(apiCommandMock).toHaveBeenCalledWith({
    command: "user_passwd",
    id: 3,
    new_password: "new-secret-1",
  });
});

test("Remove opens a confirm dialog and calls user_remove with that id, then refetches", async () => {
  setupApi([{ id: 4, name: "temp", caps: ["stream"] }]);

  render(<Users />);
  await waitFor(() => expect(screen.getByText("temp")).toBeInTheDocument());

  fireEvent.click(screen.getByRole("button", { name: /remove/i }));
  const dialog = screen.getByRole("dialog", { name: /remove user/i });
  expect(
    within(dialog).getByText(/remove temp\? this cannot be undone\./i),
  ).toBeInTheDocument();

  fireEvent.click(within(dialog).getByRole("button", { name: /^remove$/i }));

  await waitFor(() => expect(screen.getByText(/no users yet/i)).toBeInTheDocument());
  expect(apiCommandMock).toHaveBeenCalledWith({ command: "user_remove", id: 4 });
});

test("the current user's own row has a disabled Remove button, other rows stay enabled", async () => {
  useAuthMock.mockReturnValue({
    isAuthed: true,
    caps: new Set(["*"]),
    can: () => true,
    userId: 5,
  });
  setupApi([
    { id: 5, name: "me", caps: ["*"] },
    { id: 6, name: "other", caps: ["stream"] },
  ]);

  render(<Users />);
  await waitFor(() => expect(screen.getByText("me")).toBeInTheDocument());

  const rows = screen.getAllByRole("row");
  const meRow = rows.find((row) => row.textContent?.includes("#5"));
  const otherRow = rows.find((row) => row.textContent?.includes("#6"));
  expect(meRow).toBeDefined();
  expect(otherRow).toBeDefined();

  expect(within(meRow!).getByRole("button", { name: /remove/i })).toBeDisabled();
  expect(within(otherRow!).getByRole("button", { name: /remove/i })).toBeEnabled();
});

test("the current user's own row has a disabled Edit caps button, other rows stay enabled", async () => {
  useAuthMock.mockReturnValue({
    isAuthed: true,
    caps: new Set(["*"]),
    can: () => true,
    userId: 5,
  });
  setupApi([
    { id: 5, name: "me", caps: ["*"] },
    { id: 6, name: "other", caps: ["stream"] },
  ]);

  render(<Users />);
  await waitFor(() => expect(screen.getByText("me")).toBeInTheDocument());

  const rows = screen.getAllByRole("row");
  const meRow = rows.find((row) => row.textContent?.includes("#5"));
  const otherRow = rows.find((row) => row.textContent?.includes("#6"));
  expect(meRow).toBeDefined();
  expect(otherRow).toBeDefined();

  expect(within(meRow!).getByRole("button", { name: /edit caps/i })).toBeDisabled();
  expect(within(otherRow!).getByRole("button", { name: /edit caps/i })).toBeEnabled();
});

test("a user_remove 4xx (e.g. last-admin) shows the server's message and keeps the dialog open", async () => {
  apiCommandMock.mockImplementation(async (body: Record<string, unknown>) => {
    if (body.command === "user_list") {
      return {
        output: "users",
        users: [{ id: 7, name: "onlyadmin", caps: ["*"] }],
      };
    }
    if (body.command === "user_remove") {
      throw new ApiError(409, "Cannot remove the last administrator.");
    }
    throw new Error(`unexpected command: ${String(body.command)}`);
  });

  render(<Users />);
  await waitFor(() => expect(screen.getByText("onlyadmin")).toBeInTheDocument());

  fireEvent.click(screen.getByRole("button", { name: /remove/i }));
  const dialog = screen.getByRole("dialog", { name: /remove user/i });
  fireEvent.click(within(dialog).getByRole("button", { name: /^remove$/i }));

  await waitFor(() =>
    expect(within(dialog).getByRole("alert")).toHaveTextContent(
      /cannot remove the last administrator/i,
    ),
  );
  expect(screen.getByRole("dialog", { name: /remove user/i })).toBeInTheDocument();
  expect(screen.getByText("onlyadmin")).toBeInTheDocument();
});
