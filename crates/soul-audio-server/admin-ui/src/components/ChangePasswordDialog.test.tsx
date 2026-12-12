import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import ChangePasswordDialog from "./ChangePasswordDialog";
import { ApiError } from "../api";

vi.mock("../api", async () => {
  const actual = await vi.importActual<typeof import("../api")>("../api");
  return { ...actual, changePassword: vi.fn() };
});
import { changePassword } from "../api";
const changePasswordMock = vi.mocked(changePassword);

beforeEach(() => changePasswordMock.mockReset());

function fill(current: string, next: string, confirm: string) {
  fireEvent.change(screen.getByLabelText(/current password/i), {
    target: { value: current },
  });
  fireEvent.change(screen.getByLabelText(/^new password/i), {
    target: { value: next },
  });
  fireEvent.change(screen.getByLabelText(/confirm new password/i), {
    target: { value: confirm },
  });
}

test("submits the current and new password, then shows success", async () => {
  changePasswordMock.mockResolvedValueOnce(undefined);
  render(<ChangePasswordDialog onClose={vi.fn()} />);
  fill("old", "new-secret", "new-secret");
  fireEvent.click(screen.getByRole("button", { name: /^change password$/i }));
  await waitFor(() =>
    expect(changePasswordMock).toHaveBeenCalledWith("old", "new-secret"),
  );
  await waitFor(() =>
    expect(screen.getByText(/password has been changed/i)).toBeInTheDocument(),
  );
});

test("rejects mismatched new passwords without calling the server", () => {
  render(<ChangePasswordDialog onClose={vi.fn()} />);
  fill("old", "a", "b");
  fireEvent.click(screen.getByRole("button", { name: /^change password$/i }));
  expect(screen.getByRole("alert")).toHaveTextContent(/do not match/i);
  expect(changePasswordMock).not.toHaveBeenCalled();
});

test("surfaces the server message when the current password is wrong", async () => {
  changePasswordMock.mockRejectedValueOnce(
    new ApiError(403, "current password is incorrect"),
  );
  render(<ChangePasswordDialog onClose={vi.fn()} />);
  fill("wrong", "new-secret", "new-secret");
  fireEvent.click(screen.getByRole("button", { name: /^change password$/i }));
  await waitFor(() =>
    expect(screen.getByRole("alert")).toHaveTextContent(
      /current password is incorrect/i,
    ),
  );
});

// Regression: the dialog's password fields used to render with wrapping labels,
// no name, and autoFocus, which tripped password managers into re-selecting the
// value so the next keystroke overwrote it. They now match UserForm's known-good
// pattern (explicit label + stable name + autocomplete, no autoFocus).
test("password fields have explicit labels, stable names, and autocomplete", () => {
  render(<ChangePasswordDialog onClose={vi.fn()} />);
  const current = screen.getByLabelText(/current password/i);
  const next = screen.getByLabelText(/^new password/i);
  const confirm = screen.getByLabelText(/confirm new password/i);
  expect(current).toHaveAttribute("name", "current-password");
  expect(current).toHaveAttribute("autocomplete", "current-password");
  expect(next).toHaveAttribute("name", "new-password");
  expect(next).toHaveAttribute("autocomplete", "new-password");
  expect(confirm).toHaveAttribute("name", "confirm-new-password");
  expect(confirm).toHaveAttribute("autocomplete", "new-password");
});
