import { render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { ApiError, AuthRequiredError } from "../api";

const apiCommandMock = vi.fn();

vi.mock("../api", async () => {
  const actual = await vi.importActual<typeof import("../api")>("../api");
  return {
    ...actual,
    apiCommand: (...args: unknown[]) => apiCommandMock(...args),
  };
});

import Users from "./Users";

beforeEach(() => {
  apiCommandMock.mockReset();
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

test("the Add user button is present but disabled", async () => {
  apiCommandMock.mockResolvedValueOnce({ output: "users", users: [] });

  render(<Users />);

  await waitFor(() => expect(screen.getByText(/no users yet/i)).toBeInTheDocument());
  expect(screen.getByRole("button", { name: /add user/i })).toBeDisabled();
});
