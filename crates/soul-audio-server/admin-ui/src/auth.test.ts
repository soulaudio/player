import { act, renderHook } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { clearTokens, setTokens } from "./api";
import { can, currentUserId, login, useAuth } from "./auth";

/**
 * A JWT-shaped (but unsigned) access token carrying `sub`. `currentUserId`
 * never checks the signature client-side (the server already did, and
 * every write is re-checked server-side too), so a garbage signature
 * segment is fine for exercising the payload decode.
 */
function fakeAccessToken(sub: string): string {
  const header = btoa(JSON.stringify({ alg: "EdDSA", typ: "JWT" }));
  const payload = btoa(JSON.stringify({ sub }));
  return `${header}.${payload}.not-a-real-signature`;
}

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

test("currentUserId decodes the sub claim off the access token", () => {
  setTokens({
    access_token: fakeAccessToken("7"),
    token_type: "Bearer",
    expires_in: 3600,
    refresh_token: "refresh-1",
    scope: "users:manage",
  });

  expect(currentUserId()).toBe(7);
});

test("currentUserId is null when signed out", () => {
  expect(currentUserId()).toBeNull();
});

test("currentUserId is null for a token that is not JWT-shaped, rather than throwing", () => {
  setTokens({
    access_token: "not-a-jwt",
    token_type: "Bearer",
    expires_in: 3600,
    refresh_token: "refresh-1",
    scope: "users:manage",
  });

  expect(currentUserId()).toBeNull();
});

test("useAuth().userId reflects the decoded sub claim", () => {
  setTokens({
    access_token: fakeAccessToken("3"),
    token_type: "Bearer",
    expires_in: 3600,
    refresh_token: "refresh-1",
    scope: "users:manage",
  });

  const { result } = renderHook(() => useAuth());

  expect(result.current.userId).toBe(3);
});
