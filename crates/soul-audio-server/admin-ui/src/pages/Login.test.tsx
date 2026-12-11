import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { ApiError } from "../api";

const navigateMock = vi.fn();

vi.mock("react-router-dom", async () => {
  const actual =
    await vi.importActual<typeof import("react-router-dom")>(
      "react-router-dom",
    );
  return { ...actual, useNavigate: () => navigateMock };
});

vi.mock("../auth", () => ({
  login: vi.fn(),
}));

import { login } from "../auth";
import Login from "./Login";

beforeEach(() => {
  navigateMock.mockClear();
  vi.mocked(login).mockReset();
});

function fillAndSubmit(username: string, password: string) {
  fireEvent.change(screen.getByLabelText(/username/i), {
    target: { value: username },
  });
  fireEvent.change(screen.getByLabelText(/password/i), {
    target: { value: password },
  });
  fireEvent.click(screen.getByRole("button", { name: /sign in/i }));
}

test("renders the login form", () => {
  render(<Login />);

  expect(screen.getByLabelText(/username/i)).toBeInTheDocument();
  expect(screen.getByLabelText(/password/i)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: /sign in/i })).toBeInTheDocument();
});

test("a failed login shows the error message", async () => {
  vi.mocked(login).mockRejectedValueOnce(
    new ApiError(401, "Incorrect username or password."),
  );
  render(<Login />);

  fillAndSubmit("admin", "wrong-password");

  await waitFor(() =>
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Incorrect username or password.",
    ),
  );
  expect(navigateMock).not.toHaveBeenCalled();
});

test("a successful login navigates to the authenticated landing", async () => {
  vi.mocked(login).mockResolvedValueOnce(undefined);
  render(<Login />);

  fillAndSubmit("admin", "correct-password");

  await waitFor(() =>
    expect(navigateMock).toHaveBeenCalledWith("/", { replace: true }),
  );
  expect(login).toHaveBeenCalledWith("admin", "correct-password");
});
