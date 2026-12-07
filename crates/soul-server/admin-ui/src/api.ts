// Typed fetch client for the admin UI: an in-memory token store, a bearer
// wrapper that transparently refreshes once on a 401, and a typed command
// caller for POST /admin/api/command. Tokens are kept in memory only (never
// persisted to storage) so a page reload always lands unauthenticated; that
// is the accepted v1 behavior, not a bug.
import type { CommandOutput, TokenPair } from "./types";

/** Thrown by `apiCommand` when the server responds with a non-ok status. */
export class ApiError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.name = "ApiError";
    this.status = status;
  }
}

/**
 * Thrown by `authedFetch` when the access token is missing or rejected and
 * the refresh attempt also failed. Callers should treat this as "sign the
 * user out and send them to /admin/login".
 */
export class AuthRequiredError extends Error {
  constructor() {
    super("Authentication required.");
    this.name = "AuthRequiredError";
  }
}

let tokens: TokenPair | null = null;
let refreshInFlight: Promise<boolean> | null = null;
const tokenListeners = new Set<() => void>();

/**
 * Subscribes to changes in the token store, whether from an explicit
 * login/logout or a background refresh failure inside `authedFetch` /
 * `tryRefresh`. This is the single notification point `auth.ts` hangs its
 * reactive `useAuth()` store off of, so token loss anywhere (not just an
 * explicit logout) is reflected, not only the login/logout call sites.
 * Returns an unsubscribe function.
 */
export function subscribeTokens(listener: () => void): () => void {
  tokenListeners.add(listener);
  return () => tokenListeners.delete(listener);
}

function notifyTokensChanged(): void {
  for (const listener of tokenListeners) {
    listener();
  }
}

/** Stores the token pair returned by login or refresh. */
export function setTokens(pair: TokenPair): void {
  tokens = pair;
  notifyTokensChanged();
}

/** Drops the stored token pair. */
export function clearTokens(): void {
  tokens = null;
  notifyTokensChanged();
}

/** The current access token, or null when signed out. */
export function getAccessToken(): string | null {
  return tokens?.access_token ?? null;
}

/** The current refresh token, or null when signed out. */
export function getRefreshToken(): string | null {
  return tokens?.refresh_token ?? null;
}

function buildHeaders(init: RequestInit): Headers {
  const headers = new Headers(init.headers);
  const access = getAccessToken();
  if (access) {
    headers.set("Authorization", `Bearer ${access}`);
  }
  return headers;
}

/**
 * Attempts a refresh against POST /token. Concurrent callers share one
 * in-flight request so parallel 401s refresh exactly once.
 */
export async function tryRefresh(): Promise<boolean> {
  if (refreshInFlight) {
    return refreshInFlight;
  }

  const refreshToken = getRefreshToken();
  if (!refreshToken) {
    return false;
  }

  refreshInFlight = (async () => {
    try {
      const res = await fetch("/token", {
        method: "POST",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body: new URLSearchParams({
          grant_type: "refresh_token",
          refresh_token: refreshToken,
        }),
      });

      if (res.status !== 200) {
        clearTokens();
        return false;
      }

      const pair = (await res.json()) as TokenPair;
      setTokens(pair);
      return true;
    } catch {
      clearTokens();
      return false;
    }
  })();

  try {
    return await refreshInFlight;
  } finally {
    refreshInFlight = null;
  }
}

/**
 * Fetches `path` with the current bearer attached. On a 401, tries one
 * refresh and retries the request once with the new token; if the refresh
 * fails the stored tokens are cleared and an `AuthRequiredError` is thrown.
 */
export async function authedFetch(
  path: string,
  init: RequestInit = {},
): Promise<Response> {
  const attempt = () => fetch(path, { ...init, headers: buildHeaders(init) });

  const res = await attempt();
  if (res.status !== 401) {
    return res;
  }

  const refreshed = await tryRefresh();
  if (!refreshed) {
    clearTokens();
    throw new AuthRequiredError();
  }

  return attempt();
}

async function readErrorMessage(res: Response): Promise<string> {
  const text = await res.text().catch(() => "");
  if (!text) {
    return `Request failed with status ${res.status}.`;
  }
  try {
    const body = JSON.parse(text) as { error?: string };
    return body.error ?? `Request failed with status ${res.status}.`;
  } catch {
    return `Request failed with status ${res.status}.`;
  }
}

/**
 * Posts a command to POST /admin/api/command and returns the typed,
 * `output`-tagged response. Non-ok responses are parsed as `{error}` (an
 * empty body, as on a bare 401 from the Authed extractor, falls back to a
 * generic message) and raised as `ApiError`.
 */
export async function apiCommand<T extends CommandOutput>(
  body: Record<string, unknown>,
): Promise<T> {
  const res = await authedFetch("/admin/api/command", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });

  if (!res.ok) {
    throw new ApiError(res.status, await readErrorMessage(res));
  }

  return (await res.json()) as T;
}
