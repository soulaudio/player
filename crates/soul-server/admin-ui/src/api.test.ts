import { beforeEach, expect, test, vi } from "vitest";
import {
  ApiError,
  AuthRequiredError,
  apiCommand,
  authedFetch,
  clearTokens,
  getAccessToken,
  setTokens,
} from "./api";
import type { TokenPair } from "./types";

function pair(access: string, refresh: string): TokenPair {
  return {
    access_token: access,
    token_type: "Bearer",
    expires_in: 3600,
    refresh_token: refresh,
    scope: "*",
  };
}

function jsonResponse(status: number, body?: unknown): Response {
  if (body === undefined) {
    return new Response(null, { status });
  }
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

beforeEach(() => {
  clearTokens();
  vi.restoreAllMocks();
});

test("authedFetch attaches the bearer token", async () => {
  setTokens(pair("access-1", "refresh-1"));
  const fetchMock = vi.fn(async (_url: string, _init?: RequestInit) =>
    jsonResponse(200, { ok: true }),
  );
  vi.stubGlobal("fetch", fetchMock);

  await authedFetch("/admin/api/command", { method: "POST" });

  const [, init] = fetchMock.mock.calls[0];
  const headers = new Headers(init?.headers);
  expect(headers.get("Authorization")).toBe("Bearer access-1");
});

test("a 401 followed by a successful refresh retries once and succeeds", async () => {
  setTokens(pair("stale", "refresh-1"));
  let commandCalls = 0;
  const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
    if (url === "/token") {
      return jsonResponse(200, pair("fresh", "refresh-2"));
    }
    commandCalls += 1;
    const headers = new Headers(init?.headers);
    if (commandCalls === 1) {
      expect(headers.get("Authorization")).toBe("Bearer stale");
      return jsonResponse(401);
    }
    expect(headers.get("Authorization")).toBe("Bearer fresh");
    return jsonResponse(200, { done: true });
  });
  vi.stubGlobal("fetch", fetchMock);

  const res = await authedFetch("/admin/api/command");

  expect(res.status).toBe(200);
  expect(commandCalls).toBe(2);
  expect(getAccessToken()).toBe("fresh");
});

test("a 401 with a failing refresh clears tokens and throws AuthRequiredError", async () => {
  setTokens(pair("stale", "refresh-1"));
  const fetchMock = vi.fn(async (url: string) => {
    if (url === "/token") {
      return jsonResponse(400, { error: "invalid_grant" });
    }
    return jsonResponse(401);
  });
  vi.stubGlobal("fetch", fetchMock);

  await expect(authedFetch("/admin/api/command")).rejects.toBeInstanceOf(
    AuthRequiredError,
  );
  expect(getAccessToken()).toBeNull();
});

test("concurrent 401s trigger exactly one refresh", async () => {
  setTokens(pair("stale", "refresh-1"));
  let tokenCalls = 0;
  const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
    if (url === "/token") {
      tokenCalls += 1;
      return jsonResponse(200, pair("fresh", "refresh-2"));
    }
    const headers = new Headers(init?.headers);
    if (headers.get("Authorization") === "Bearer stale") {
      return jsonResponse(401);
    }
    return jsonResponse(200, { done: true });
  });
  vi.stubGlobal("fetch", fetchMock);

  const [a, b] = await Promise.all([
    authedFetch("/admin/api/a"),
    authedFetch("/admin/api/b"),
  ]);

  expect(a.status).toBe(200);
  expect(b.status).toBe(200);
  expect(tokenCalls).toBe(1);
});

test("apiCommand throws a typed ApiError with the parsed message", async () => {
  setTokens(pair("access-1", "refresh-1"));
  const fetchMock = vi.fn(async () =>
    jsonResponse(403, { error: "forbidden" }),
  );
  vi.stubGlobal("fetch", fetchMock);

  const promise = apiCommand({ command: "rescan" });

  await expect(promise).rejects.toBeInstanceOf(ApiError);
  await promise.catch((err: ApiError) => {
    expect(err.status).toBe(403);
    expect(err.message).toBe("forbidden");
  });
});
