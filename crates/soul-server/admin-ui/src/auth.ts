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
import type { Capability, TokenPair } from "./types";

interface AuthSnapshot {
  isAuthed: boolean;
  caps: Set<Capability>;
}

let caps: Set<Capability> = new Set();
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
    throw new ApiError(0, "Could not reach the server. Check your connection.");
  }

  if (res.status === 401) {
    throw new ApiError(401, "Incorrect username or password.");
  }
  if (res.status === 429) {
    throw new ApiError(429, "Too many attempts, try again shortly.");
  }
  if (res.status !== 200) {
    throw new ApiError(res.status, "Could not sign in. Try again.");
  }

  const pair = (await res.json()) as TokenPair;
  caps = parseScope(pair.scope);
  setTokens(pair);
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
} {
  const state = useSyncExternalStore(subscribe, getSnapshot);
  return { isAuthed: state.isAuthed, caps: state.caps, can };
}
