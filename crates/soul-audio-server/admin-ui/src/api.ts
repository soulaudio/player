// Typed fetch client for the admin UI: an in-memory token store, a bearer
// wrapper that transparently refreshes once on a 401, and a typed command
// caller for POST /admin/api/command. Tokens are kept in memory only (never
// persisted to storage) so a page reload always lands unauthenticated; that
// is the accepted v1 behavior, not a bug.
import type {
  AlbumDetail,
  AlbumSummary,
  CommandOutput,
  FolderEntry,
  LibraryStats,
  SearchResults,
  TokenPair,
  TrackDetail,
} from "./types";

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

/**
 * GETs `path` with the bearer attached and parses the JSON body. Throws
 * `ApiError` on a non-ok response and `AuthRequiredError` if auth fails.
 */
export async function apiGet<T>(path: string): Promise<T> {
  const res = await authedFetch(path);
  if (!res.ok) {
    throw new ApiError(res.status, await readErrorMessage(res));
  }
  return (await res.json()) as T;
}

/** Grouped track/album/artist library search. */
export function searchLibrary(
  query: string,
  limit?: number,
): Promise<SearchResults> {
  const params = new URLSearchParams({ q: query });
  if (limit != null) {
    params.set("limit", String(limit));
  }
  return apiGet<SearchResults>(`/admin/api/library/search?${params.toString()}`);
}

/** Paged album summaries. */
export function listAlbums(
  limit?: number,
  offset?: number,
): Promise<AlbumSummary[]> {
  const params = new URLSearchParams();
  if (limit != null) {
    params.set("limit", String(limit));
  }
  if (offset != null) {
    params.set("offset", String(offset));
  }
  const query = params.toString();
  return apiGet<AlbumSummary[]>(
    `/admin/api/library/albums${query ? `?${query}` : ""}`,
  );
}

/** One album's detail and its tracks in disc/track order. */
export function getAlbum(albumKey: number): Promise<AlbumDetail> {
  return apiGet<AlbumDetail>(`/admin/api/library/albums/${albumKey}`);
}

/** One track's full detail, including its file path and size. */
export function getTrack(id: number): Promise<TrackDetail> {
  return apiGet<TrackDetail>(`/admin/api/library/tracks/${id}`);
}

/** One directory level; the managed roots when `path` is omitted. */
export function listFolders(path?: string): Promise<FolderEntry[]> {
  const query = path ? `?path=${encodeURIComponent(path)}` : "";
  return apiGet<FolderEntry[]>(`/admin/api/library/folders${query}`);
}

/** Aggregate library-content counts for the dashboard. */
export function getLibraryStats(): Promise<LibraryStats> {
  return apiGet<LibraryStats>("/admin/api/library/stats");
}

/**
 * Fetch an album's cover thumbnail as a JPEG blob (via the bearer-authed
 * endpoint, so an `<img src>` cannot be used directly), or null when there is
 * no cover. The caller turns the blob into an object URL and revokes it.
 */
export async function fetchCover(
  sourceUid: string,
  albumUid: number,
  size = 256,
  signal?: AbortSignal,
): Promise<Blob | null> {
  const res = await authedFetch(
    `/admin/api/library/cover/${sourceUid}/${albumUid}?size=${size}`,
    { signal },
  );
  if (!res.ok) {
    return null;
  }
  return res.blob();
}

/**
 * Changes the signed-in user's own password via POST /admin/api/change-password.
 * The server verifies the current password before applying the change, so this
 * works for any authenticated user regardless of capability. Throws `ApiError`
 * on a non-ok response (e.g. 403 when the current password is wrong).
 */
export async function changePassword(
  oldPassword: string,
  newPassword: string,
): Promise<void> {
  const res = await authedFetch("/admin/api/change-password", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      old_password: oldPassword,
      new_password: newPassword,
    }),
  });
  if (!res.ok) {
    throw new ApiError(res.status, await readErrorMessage(res));
  }
}

/** The `removed` output returned by the DELETE library endpoints. */
export interface RemovedResult {
  /** How many files were deleted. */
  removed: number;
  /** The index version after the rescan the delete triggered, or null offline. */
  index_version: number | null;
}

/**
 * Delete an album and everything it owns on disk (all its tracks, plus sidecar
 * art/lyrics/cue in any folder the album fully vacates), via
 * `DELETE /admin/api/library/albums/:albumKey`. Requires `library:manage`. The
 * server prunes emptied directories and rescans. Throws `ApiError` (404 when the
 * album key is unknown).
 */
export async function removeAlbum(albumKey: number): Promise<RemovedResult> {
  const res = await authedFetch(`/admin/api/library/albums/${albumKey}`, {
    method: "DELETE",
  });
  if (!res.ok) {
    throw new ApiError(res.status, await readErrorMessage(res));
  }
  return (await res.json()) as RemovedResult;
}

/**
 * Delete a single track's file via `DELETE /admin/api/library/tracks/:id`.
 * Requires `library:manage`. Unlike an album delete this never touches sibling
 * companion files. Throws `ApiError` (404 when `id` is unknown).
 */
export async function removeTrack(id: number): Promise<RemovedResult> {
  const res = await authedFetch(`/admin/api/library/tracks/${id}`, {
    method: "DELETE",
  });
  if (!res.ok) {
    throw new ApiError(res.status, await readErrorMessage(res));
  }
  return (await res.json()) as RemovedResult;
}

/**
 * Rebuild the library index from its configured roots (POST the `rescan`
 * command) and return the new index version. Called once after an upload batch
 * drains, so a whole dropped album is indexed in a single pass.
 */
export async function rescanLibrary(): Promise<number> {
  const out = await apiCommand<Extract<CommandOutput, { output: "rescanned" }>>({
    command: "rescan",
  });
  return out.index_version;
}

/** The `uploaded` command output, returned by POST /admin/api/upload. */
export interface UploadResult {
  path: string;
  index_version: number | null;
}

/** Parses an upload error body as `{error}`, tolerating an empty body (as on a bare 401). */
function parseUploadErrorMessage(status: number, text: string): string {
  if (!text) {
    return `Request failed with status ${status}.`;
  }
  try {
    const body = JSON.parse(text) as { error?: string };
    return body.error ?? `Request failed with status ${status}.`;
  } catch {
    return `Request failed with status ${status}.`;
  }
}

interface RawUploadResponse {
  status: number;
  text: string;
}

/**
 * Posts one multipart upload attempt and resolves with the raw status and
 * body text; `uploadFile` below interprets the result (including the
 * 401-refresh-and-retry dance) so this stays a single, easily mocked XHR
 * round trip. Uses XMLHttpRequest rather than fetch because fetch exposes
 * no cross-browser way to observe upload progress. The File is handed to
 * FormData as-is, so the browser streams it from disk; nothing here reads
 * the file into JS memory.
 */
function postUpload(
  file: File,
  root: string | undefined,
  subpath: string | undefined,
  rescan: boolean,
  onProgress: (fraction: number) => void,
): Promise<RawUploadResponse> {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("POST", "/admin/api/upload");
    const access = getAccessToken();
    if (access) {
      xhr.setRequestHeader("Authorization", `Bearer ${access}`);
    }
    xhr.upload.onprogress = (event) => {
      if (event.total > 0) {
        onProgress(event.loaded / event.total);
      }
    };
    xhr.onload = () => resolve({ status: xhr.status, text: xhr.responseText });
    xhr.onerror = () => reject(new Error("A network error interrupted the upload."));
    xhr.onabort = () => reject(new Error("The upload was aborted."));

    const form = new FormData();
    if (root) {
      form.append("root", root);
    }
    if (subpath) {
      form.append("subpath", subpath);
    }
    // Default is to rescan; only send the field when deferring (batch uploads).
    if (!rescan) {
      form.append("rescan", "false");
    }
    form.append("file", file);
    xhr.send(form);
  });
}

/**
 * Uploads `file` as multipart/form-data to POST /admin/api/upload, with
 * `onProgress` driven by the upload's progress events. `root` names a
 * managed root to store it under; omit it to let the server default to its
 * first configured root.
 *
 * On a 401 this reuses the SAME single-flight refresh `authedFetch` relies
 * on (`tryRefresh`, the shared in-flight promise above) rather than opening
 * a second refresh path, which would double-rotate the refresh token and
 * invalidate it. After a successful refresh the upload is retried exactly
 * once with the new access token; a failed refresh clears the stored
 * tokens and rejects with `AuthRequiredError`, the same contract
 * `authedFetch` gives every other caller.
 */
export async function uploadFile(
  file: File,
  root: string | undefined,
  onProgress: (fraction: number) => void,
  subpath?: string,
  rescan = true,
): Promise<UploadResult> {
  const first = await postUpload(file, root, subpath, rescan, onProgress);
  if (first.status >= 200 && first.status < 300) {
    return JSON.parse(first.text) as UploadResult;
  }

  if (first.status === 401) {
    const refreshed = await tryRefresh();
    if (!refreshed) {
      clearTokens();
      throw new AuthRequiredError();
    }

    const retry = await postUpload(file, root, subpath, rescan, onProgress);
    if (retry.status >= 200 && retry.status < 300) {
      return JSON.parse(retry.text) as UploadResult;
    }
    throw new ApiError(retry.status, parseUploadErrorMessage(retry.status, retry.text));
  }

  throw new ApiError(first.status, parseUploadErrorMessage(first.status, first.text));
}
