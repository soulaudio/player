import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { Capability } from "../types";

const useAuthMock = vi.fn();
const logoutMock = vi.fn();

vi.mock("../auth", () => ({
  useAuth: () => useAuthMock(),
  logout: () => logoutMock(),
}));

import UserMenu from "./UserMenu";

function renderMenu(username: string | null, caps: Capability[]) {
  const capSet = new Set(caps);
  useAuthMock.mockReturnValue({
    isAuthed: true,
    caps: capSet,
    can: (c: Capability) => capSet.has("*") || capSet.has(c),
    userId: 1,
    username,
  });
  return render(<UserMenu />);
}

function openMenu() {
  fireEvent.click(screen.getByRole("button", { name: /account menu/i }));
}

beforeEach(() => {
  useAuthMock.mockReset();
  logoutMock.mockReset();
  localStorage.clear();
  document.documentElement.removeAttribute("data-theme");
});

test("the avatar shows initials and the menu starts closed", () => {
  renderMenu("admin", ["*"]);
  expect(
    screen.getByRole("button", { name: /account menu/i }),
  ).toHaveTextContent("AD");
  expect(screen.queryByRole("menu")).not.toBeInTheDocument();
});

test("opening reveals the identity, appearance control, and actions", () => {
  renderMenu("admin", ["*"]);
  openMenu();
  expect(screen.getByRole("menu")).toBeInTheDocument();
  expect(screen.getByText("admin")).toBeInTheDocument();
  expect(screen.getByText(/administrator/i)).toBeInTheDocument();
  expect(
    screen.getByRole("menuitem", { name: /change password/i }),
  ).toBeInTheDocument();
  expect(
    screen.getByRole("menuitem", { name: /sign out/i }),
  ).toBeInTheDocument();
});

test("choosing Dark applies and persists the dark theme", () => {
  renderMenu("admin", ["*"]);
  openMenu();
  fireEvent.click(screen.getByRole("button", { name: /^dark$/i }));
  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
  expect(localStorage.getItem("soul-admin-theme")).toBe("dark");
});

test("sign out calls logout", () => {
  renderMenu("admin", ["*"]);
  openMenu();
  fireEvent.click(screen.getByRole("menuitem", { name: /sign out/i }));
  expect(logoutMock).toHaveBeenCalledTimes(1);
});

test("change password opens the dialog", () => {
  renderMenu("admin", ["*"]);
  openMenu();
  fireEvent.click(screen.getByRole("menuitem", { name: /change password/i }));
  expect(screen.getByRole("dialog")).toBeInTheDocument();
});

test("a non-admin user sees their capabilities rather than Administrator", () => {
  renderMenu("listener", ["stream"]);
  openMenu();
  expect(screen.getByText("listener")).toBeInTheDocument();
  expect(screen.getByText("stream")).toBeInTheDocument();
  expect(screen.queryByText(/administrator/i)).not.toBeInTheDocument();
});
