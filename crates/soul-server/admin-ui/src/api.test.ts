import { beforeEach, expect, test, vi } from "vitest";
import {
  ApiError,
  AuthRequiredError,
  apiCommand,
  authedFetch,
  clearTokens,
  getAccessToken,
  setTokens,
  uploadFile,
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

/**
 * A minimal fake XMLHttpRequest: enough surface for uploadFile's
 * `open`/`setRequestHeader`/`upload.onprogress`/`onload`/`send` usage,
 * with the request method/url/headers/body captured for assertions and
 * `status`/`responseText` left for the test to set before firing `onload`.
 */
class FakeXHR {
  static instances: FakeXHR[] = [];

  method = "";
  url = "";
  status = 0;
  responseText = "";
  requestHeaders: Record<string, string> = {};
  sentBody: FormData | null = null;
  upload: { onprogress: ((event: { loaded: number; total: number }) => void) | null } = {
    onprogress: null,
  };
  onload: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onabort: (() => void) | null = null;

  constructor() {
    FakeXHR.instances.push(this);
  }

  open(method: string, url: string): void {
    this.method = method;
    this.url = url;
  }

  setRequestHeader(name: string, value: string): void {
    this.requestHeaders[name] = value;
  }

  send(body: FormData): void {
    this.sentBody = body;
  }
}

function stubXHR(): typeof FakeXHR {
  FakeXHR.instances = [];
  vi.stubGlobal("XMLHttpRequest", FakeXHR);
  return FakeXHR;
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

test("uploadFile posts a FormData with root then file, attaches the bearer, reports progress, and resolves on 200", async () => {
  setTokens(pair("access-1", "refresh-1"));
  stubXHR();

  const file = new File(["data"], "track.flac", { type: "audio/flac" });
  const progressUpdates: number[] = [];
  const promise = uploadFile(file, "/mnt/music", (fraction) => progressUpdates.push(fraction));

  expect(FakeXHR.instances).toHaveLength(1);
  const xhr = FakeXHR.instances[0];
  expect(xhr.method).toBe("POST");
  expect(xhr.url).toBe("/admin/api/upload");
  expect(xhr.requestHeaders.Authorization).toBe("Bearer access-1");
  expect(xhr.sentBody).toBeInstanceOf(FormData);
  expect(xhr.sentBody?.get("root")).toBe("/mnt/music");
  expect((xhr.sentBody?.get("file") as File).name).toBe("track.flac");
  // root must precede file, matching the plan's FormData field order.
  expect(Array.from(xhr.sentBody!.keys())).toEqual(["root", "file"]);

  xhr.upload.onprogress?.({ loaded: 50, total: 100 });
  expect(progressUpdates).toEqual([0.5]);

  xhr.status = 200;
  xhr.responseText = JSON.stringify({ path: "/mnt/music/track.flac", index_version: 7 });
  xhr.onload?.();

  await expect(promise).resolves.toEqual({ path: "/mnt/music/track.flac", index_version: 7 });
});

test("uploadFile omits the root field when none is given", async () => {
  setTokens(pair("access-1", "refresh-1"));
  stubXHR();

  const file = new File(["data"], "track.flac");
  const promise = uploadFile(file, undefined, () => {});
  const xhr = FakeXHR.instances[0];
  expect(xhr.sentBody?.has("root")).toBe(false);

  xhr.status = 200;
  xhr.responseText = JSON.stringify({ path: "/mnt/music/track.flac", index_version: null });
  xhr.onload?.();

  await expect(promise).resolves.toEqual({ path: "/mnt/music/track.flac", index_version: null });
});

test("uploadFile rejects an ApiError carrying the server's message on a 413", async () => {
  setTokens(pair("access-1", "refresh-1"));
  stubXHR();

  const file = new File(["data"], "huge.wav");
  const promise = uploadFile(file, undefined, () => {});
  const xhr = FakeXHR.instances[0];
  xhr.status = 413;
  xhr.responseText = JSON.stringify({ error: "file too large" });
  xhr.onload?.();

  await expect(promise).rejects.toBeInstanceOf(ApiError);
  await promise.catch((err: ApiError) => {
    expect(err.status).toBe(413);
    expect(err.message).toBe("file too large");
  });
});

test("uploadFile tolerates an empty error body on a bare 401 before refreshing", async () => {
  setTokens(pair("stale", "refresh-1"));
  stubXHR();
  const fetchMock = vi.fn(async (url: string) => {
    expect(url).toBe("/token");
    return jsonResponse(400, { error: "invalid_grant" });
  });
  vi.stubGlobal("fetch", fetchMock);

  const file = new File(["data"], "track.flac");
  const promise = uploadFile(file, undefined, () => {});
  const xhr = FakeXHR.instances[0];
  xhr.status = 401;
  xhr.responseText = "";
  xhr.onload?.();

  await expect(promise).rejects.toBeInstanceOf(AuthRequiredError);
  expect(getAccessToken()).toBeNull();
  expect(FakeXHR.instances).toHaveLength(1);
});

test("a 401 reuses authedFetch's single-flight refresh and retries the upload once with the new token", async () => {
  setTokens(pair("stale", "refresh-1"));
  stubXHR();
  const fetchMock = vi.fn(async (url: string) => {
    expect(url).toBe("/token");
    return jsonResponse(200, pair("fresh", "refresh-2"));
  });
  vi.stubGlobal("fetch", fetchMock);

  const file = new File(["data"], "track.flac");
  const promise = uploadFile(file, undefined, () => {});

  const first = FakeXHR.instances[0];
  expect(first.requestHeaders.Authorization).toBe("Bearer stale");
  first.status = 401;
  first.responseText = "";
  first.onload?.();

  await vi.waitFor(() => expect(FakeXHR.instances).toHaveLength(2));
  const second = FakeXHR.instances[1];
  expect(second.requestHeaders.Authorization).toBe("Bearer fresh");
  second.status = 200;
  second.responseText = JSON.stringify({ path: "/mnt/music/track.flac", index_version: 3 });
  second.onload?.();

  await expect(promise).resolves.toEqual({ path: "/mnt/music/track.flac", index_version: 3 });
  expect(fetchMock).toHaveBeenCalledTimes(1);
  expect(getAccessToken()).toBe("fresh");
});

test("concurrent uploads that both 401 trigger exactly one refresh", async () => {
  setTokens(pair("stale", "refresh-1"));
  stubXHR();
  let tokenCalls = 0;
  const fetchMock = vi.fn(async (url: string) => {
    expect(url).toBe("/token");
    tokenCalls += 1;
    return jsonResponse(200, pair("fresh", "refresh-2"));
  });
  vi.stubGlobal("fetch", fetchMock);

  const fileA = new File(["a"], "a.flac");
  const fileB = new File(["b"], "b.flac");
  const promiseA = uploadFile(fileA, undefined, () => {});
  const promiseB = uploadFile(fileB, undefined, () => {});

  expect(FakeXHR.instances).toHaveLength(2);
  for (const xhr of FakeXHR.instances) {
    xhr.status = 401;
    xhr.responseText = "";
    xhr.onload?.();
  }

  await vi.waitFor(() => expect(FakeXHR.instances).toHaveLength(4));
  for (const xhr of FakeXHR.instances.slice(2)) {
    xhr.status = 200;
    xhr.responseText = JSON.stringify({ path: "/mnt/music/x.flac", index_version: 1 });
    xhr.onload?.();
  }

  await Promise.all([promiseA, promiseB]);
  expect(tokenCalls).toBe(1);
});
