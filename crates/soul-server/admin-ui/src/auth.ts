// Login/logout and capability helpers for the admin UI, built on top of the
// token store in api.ts. Capabilities are exposed through a tiny
// subscribable store so useAuth() (useSyncExternalStore) and non-React
// callers (RequireAuth, future nav) stay in sync without prop drilling.
import { useSyncExternalStore } from "react";
import { ApiError, clearTokens, getAccessToken, setTokens } from "./api";
import type { Capability, TokenPair } from "./types";

interface AuthSnapshot {
  isAuthed: boolean;
  caps: Set<Capability>;
}

let caps: Set<Capability> = new Set();
let snapshot: AuthSnapshot = { isAuthed: false, caps };
const listeners = new Set<() => void>();

function publish(): void {
  snapshot = { isAuthed: getAccessToken() !== null, caps };
  for (const listener of listeners) {
    listener();
  }
}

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
  setTokens(pair);
  caps = parseScope(pair.scope);
  publish();
}

/** Clears the session and sends the browser back to the login route. */
export function logout(): void {
  clearTokens();
  caps = new Set();
  publish();
  window.location.assign("/admin/login");
}

/** True when the stored capabilities include `cap` or the wildcard `*`. */
export function can(cap: Capability): boolean {
  return caps.has("*") || caps.has(cap);
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function getSnapshot(): AuthSnapshot {
  return snapshot;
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
