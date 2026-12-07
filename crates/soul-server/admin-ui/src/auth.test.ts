import { act, renderHook } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { clearTokens } from "./api";
import { can, login, useAuth } from "./auth";

function tokenResponse(scope: string): Response {
  return new Response(
    JSON.stringify({
      access_token: "access-1",
      token_type: "Bearer",
      expires_in: 3600,
      refresh_token: "refresh-1",
      scope,
    }),
    { status: 200, headers: { "Content-Type": "application/json" } },
  );
}

beforeEach(() => {
  clearTokens();
  vi.restoreAllMocks();
});

test("a background clearTokens() (simulated failed refresh) flips isAuthed to false", async () => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => tokenResponse("library:manage")),
  );
  await login("admin", "secret");

  const { result } = renderHook(() => useAuth());
  expect(result.current.isAuthed).toBe(true);

  // api.ts calls clearTokens() directly when a background refresh fails
  // (authedFetch/tryRefresh); simulate that here without going through
  // the explicit logout() path.
  act(() => {
    clearTokens();
  });

  expect(result.current.isAuthed).toBe(false);
});

test("can() is revoked immediately on a background clearTokens(), even without a re-render", async () => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => tokenResponse("library:manage")),
  );
  await login("admin", "secret");
  expect(can("library:manage")).toBe(true);

  clearTokens();

  expect(can("library:manage")).toBe(false);
});
