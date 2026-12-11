import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { firstPermittedPath } from "../nav";
import type { Capability } from "../types";

const useAuthMock = vi.fn();
const logoutMock = vi.fn();

vi.mock("../auth", () => ({
  useAuth: () => useAuthMock(),
  logout: () => logoutMock(),
}));

import AppLayout from "./AppLayout";

function renderWithCaps(caps: Capability[]) {
  const capSet = new Set(caps);
  const can = (cap: Capability) => capSet.has("*") || capSet.has(cap);
  useAuthMock.mockReturnValue({ isAuthed: true, caps: capSet, can });

  return render(
    <MemoryRouter initialEntries={["/"]}>
      <Routes>
        <Route element={<AppLayout />}>
          <Route index element={<div>Dashboard stub</div>} />
          <Route path="users" element={<div>Users stub</div>} />
          <Route path="library" element={<div>Library stub</div>} />
        </Route>
      </Routes>
    </MemoryRouter>,
  );
}

beforeEach(() => {
  useAuthMock.mockReset();
  logoutMock.mockReset();
});

test("a wildcard capability shows all three nav sections", () => {
  renderWithCaps(["*"]);

  // Each section renders in both the desktop sidebar and the mobile bar.
  expect(
    screen.getAllByRole("link", { name: /dashboard/i }).length,
  ).toBeGreaterThan(0);
  expect(
    screen.getAllByRole("link", { name: /users/i }).length,
  ).toBeGreaterThan(0);
  expect(
    screen.getAllByRole("link", { name: /library/i }).length,
  ).toBeGreaterThan(0);
});

test("library:manage shows Dashboard and Library but not Users", () => {
  renderWithCaps(["library:manage"]);

  expect(
    screen.getAllByRole("link", { name: /dashboard/i }).length,
  ).toBeGreaterThan(0);
  expect(
    screen.getAllByRole("link", { name: /library/i }).length,
  ).toBeGreaterThan(0);
  expect(screen.queryAllByRole("link", { name: /users/i })).toHaveLength(0);
});

test("a stream-only token shows the no-admin-access panel instead of the outlet", () => {
  renderWithCaps(["stream"]);

  expect(
    screen.getByText(/you do not have admin access/i),
  ).toBeInTheDocument();
  expect(screen.queryByText(/dashboard stub/i)).not.toBeInTheDocument();
  expect(screen.queryAllByRole("link", { name: /dashboard/i })).toHaveLength(0);
});

test("the account menu's sign-out calls logout", () => {
  renderWithCaps(["*"]);

  fireEvent.click(screen.getByRole("button", { name: /account menu/i }));
  fireEvent.click(screen.getByRole("menuitem", { name: /sign out/i }));

  expect(logoutMock).toHaveBeenCalledTimes(1);
});

test("firstPermittedPath sends a users:manage-only caller to /users", () => {
  const can = (cap: Capability) => cap === "users:manage";

  expect(firstPermittedPath(can)).toBe("/users");
});

test("firstPermittedPath sends a library:manage caller to the Dashboard path", () => {
  const can = (cap: Capability) => cap === "library:manage";

  expect(firstPermittedPath(can)).toBe("/");
});

test("firstPermittedPath returns null when no section is permitted", () => {
  const can = (cap: Capability) => cap === "stream";

  expect(firstPermittedPath(can)).toBeNull();
});
