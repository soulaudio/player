// Login/logout and capability helpers for the admin UI, built on top of the
// token store in api.ts. Capabilities are exposed through a tiny
// subscribable store so useAuth() (useSyncExternalStore) and non-React
// callers (RequireAuth, the nav) stay in sync without prop drilling.
import { useSyncExternalStore } from "react";
import {
  ApiError,
  clearTokens,
  getAccessToken,
  setTokens,
  subscribeTokens,
} from "./api";
import { translate } from "./i18n";
import type { Capability, TokenPair } from "./types";

interface AuthSnapshot {
  isAuthed: boolean;
  caps: Set<Capability>;
}

let caps: Set<Capability> = new Set();
let currentName: string | null = null;
let snapshot: AuthSnapshot = { isAuthed: getAccessToken() !== null, caps };
const listeners = new Set<() => void>();

/**
 * Derives the current snapshot live from the token store rather than from a
 * value cached at login/logout time, so a background token loss (a failed
 * silent refresh inside api.ts's `authedFetch`/`tryRefresh`) is reflected
 * the next time anything reads the store, not only on an explicit login()
 * or logout() call. Referentially stable: a new object is only allocated
 * when `isAuthed` actually flips (or `caps` changes), so
 * useSyncExternalStore does not re-render on every call.
 */
function getSnapshot(): AuthSnapshot {
  const isAuthed = getAccessToken() !== null;
  if (isAuthed !== snapshot.isAuthed) {
    if (!isAuthed) {
      caps = new Set();
    }
    snapshot = { isAuthed, caps };
  } else if (snapshot.caps !== caps) {
    snapshot = { isAuthed, caps };
  }
  return snapshot;
}

function notify(): void {
  for (const listener of listeners) {
    listener();
  }
}

// The token store (api.ts) is the single source of truth for "are we
// signed in". Subscribing here means ANY token loss, not just an explicit
// login()/logout() call below, flips useAuth().isAuthed: a background
// refresh failure inside authedFetch calls api.ts's clearTokens(), which
// notifies this subscription the same way logout() does.
subscribeTokens(notify);

function parseScope(scope: string): Set<Capability> {
  return new Set(scope.split(" ").filter(Boolean) as Capability[]);
}

/**
 * Decodes a JWT's middle (payload) segment to a plain object. This does
 * NOT verify the signature; the server already verified it when it minted
 * the token, and every write this UI makes is re-checked by the server
 * anyway. It is used display-only, to read the `sub` claim (the signed-in
 * user's id) for the one client-side guard this app has: disabling
 * self-removal in the Users list. No JWT library is pulled in for this; a
 * JWT payload is just base64url(JSON), so a plain `atob` does the job.
 */
function decodeTokenPayload(token: string): Record<string, unknown> | null {
  const segment = token.split(".")[1];
  if (!segment) {
    return null;
  }
  try {
    const base64 = segment
      .replace(/-/g, "+")
      .replace(/_/g, "/")
      .replace(/=+$/, "");
    const padded = base64 + "=".repeat((4 - (base64.length % 4)) % 4);
    return JSON.parse(atob(padded)) as Record<string, unknown>;
  } catch {
    return null;
  }
}

/**
 * The signed-in user's id, read from the current access token's `sub`
 * claim. Null when signed out or the token cannot be parsed as a JWT.
 */
export function currentUserId(): number | null {
  const token = getAccessToken();
  if (!token) {
    return null;
  }
  const sub = decodeTokenPayload(token)?.sub;
  if (typeof sub !== "string") {
    return null;
  }
  const id = Number(sub);
  return Number.isFinite(id) ? id : null;
}

/** Posts credentials to POST /admin/api/login and stores the resulting pair. */
export async function login(username: string, password: string): Promise<void> {
  let res: Response;
  try {
    res = await fetch("/admin/api/login", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ username, password }),
    });
  } catch {
    throw new ApiError(0, translate("login.errorUnreachable"));
  }

  if (res.status === 401) {
    throw new ApiError(401, translate("login.errorBadCredentials"));
  }
  if (res.status === 429) {
    throw new ApiError(429, translate("login.errorThrottled"));
  }
  if (res.status !== 200) {
    throw new ApiError(res.status, translate("login.errorGeneric"));
  }

  const pair = (await res.json()) as TokenPair;
  caps = parseScope(pair.scope);
  currentName = username;
  setTokens(pair);
}

/**
 * The signed-in user's login name, captured at login. Null when signed out
 * (gated on the token store, so a background token loss clears it too). Used
 * display-only, for the account menu's avatar and identity line.
 */
export function currentUsername(): string | null {
  return getAccessToken() ? currentName : null;
}

/** Clears the session and sends the browser back to the login route. */
export function logout(): void {
  clearTokens();
  window.location.assign("/admin/login");
}

/**
 * True when the stored capabilities include `cap` or the wildcard `*`.
 * Checks the token store directly (not only the cached `caps` set) so a
 * background token loss revokes capabilities immediately, even before
 * anything has re-read the reactive snapshot above.
 */
export function can(cap: Capability): boolean {
  if (getAccessToken() === null) {
    return false;
  }
  return caps.has("*") || caps.has(cap);
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** React hook exposing the current auth state and the `can` predicate. */
export function useAuth(): {
  isAuthed: boolean;
  caps: Set<Capability>;
  can: typeof can;
  userId: number | null;
  username: string | null;
} {
  const state = useSyncExternalStore(subscribe, getSnapshot);
  // Read live rather than cached on the snapshot: it decodes straight off
  // the current token, same as `can` does, so a login/refresh/logout is
  // reflected on the very next render this hook participates in.
  return {
    isAuthed: state.isAuthed,
    caps: state.caps,
    can,
    userId: currentUserId(),
    username: currentUsername(),
  };
}
