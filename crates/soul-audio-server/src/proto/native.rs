//! Native `/v0` HTTP protocol: the server's first-class inbound adapter.
//!
//! An [`axum`] [`Router`] that wraps [`Services`] with wire framing only,
//! ping, bearer auth, index sync (with `ETag`/`If-None-Match`), Range-capable
//! track streaming, and a cover-art stub. No business logic lives here; every
//! handler just translates an HTTP request into a `Services` call and a
//! [`DomainError`] (or success) into a response.

use std::io::{Read, Seek, SeekFrom};
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Form, Multipart, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, async_trait};
use serde::{Deserialize, Serialize};
use tower_http::trace::TraceLayer;

use crate::auth::oauth::{CodeStore, is_loopback_redirect};
use crate::auth::signer::Signer;
use crate::auth::throttle::LoginThrottle;
use crate::capability::Capability;
use crate::command::{Actor, AdminCommand, CommandError, Ctx, authorize};
use crate::domain::ports::{IndexPort, MediaStore};
use crate::domain::service::Services;
use crate::domain::{DomainError, UserId};
use crate::index::{SideServe, ThumbSlot, ThumbSource};
use crate::media::FsMedia;
use crate::store::FileUsers;

/// The response header carrying the index version a side-file/thumbnail response
/// was resolved against. A client that baked its catalog at a different version
/// (its `album_uid` → index `n` mapping may have shifted) gets a `409 Conflict`
/// so it refetches `/v0/index` and retries, never the wrong image (decision D7).
const INDEX_VERSION_HEADER: &str = "x-soul-index-version";

/// The concrete `Services` instantiation the native protocol serves,
/// the real core/filesystem/flat-file adapters, not the domain layer's test
/// fakes.
pub type AppServices = Services<crate::swappable::SwappableIndex, FsMedia, FileUsers>;

/// Router/extractor state: the shared `Services`, plus the pieces needed to
/// mint and verify OIDC-standard tokens, the signing key, this server's
/// `issuer` (its own base URL, used both to self-describe in discovery and
/// to stamp/validate the `iss` claim), and the access-token lifetime later
/// token-issuing handlers mint against.
#[derive(Clone)]
pub struct AppState {
    /// The shared domain services the handlers call into.
    pub services: Arc<AppServices>,
    /// The EdDSA token signer/verifier.
    pub signer: Arc<Signer>,
    /// This server's issuer URL, stamped and validated in the `iss` claim.
    pub issuer: String,
    /// The lifetime (seconds) of the access tokens this server mints.
    pub access_ttl: u64,
    /// In-memory, single-use authorization-code store for the PKCE
    /// `/authorize` → `/token` handoff. Constructed fresh here rather than
    /// threaded through as a constructor parameter: codes are short-lived
    /// (60s) and process-local by design, so every `AppState` simply gets
    /// its own empty store, and no existing caller of `new` has to change.
    pub code_store: Arc<CodeStore>,
    /// Per-IP failed-login throttle (brute-force mitigation). Process-local, like
    /// `code_store`, and created fresh here so no caller of `new` changes.
    pub throttle: Arc<LoginThrottle>,
    /// The authoritative, durable library-roots store: the source of truth
    /// `rescan` reads its roots from (Phase B3).
    ///
    /// A running server OWNS this store's file (`roots.json`): a CLI
    /// `admin roots-add`/`roots-remove` edit against the same file while a
    /// server is running is not picked up until the server restarts, and may
    /// itself be silently overwritten by a later HTTP roots mutation on the
    /// live server (last write wins). Administer a running server through the
    /// HTTP admin API, not the CLI; use the CLI only while the server is down,
    /// or restart it afterward.
    pub roots: Arc<crate::roots::RootsStore>,
    /// Process-lifetime uptime and `/v0` request/byte counters, read by the
    /// `status` admin command. Created fresh here, like `code_store`/
    /// `throttle`, so no caller of `new` changes.
    pub metrics: Arc<crate::metrics::Metrics>,
    /// Bearer token guarding the Prometheus `/metrics` endpoint. `None` (the
    /// default from `new`) disables the endpoint entirely; the binary sets it
    /// from config / `SOUL_METRICS_TOKEN` after construction.
    pub metrics_token: Option<Arc<str>>,
    /// Whether the initial library scan has finished. `/readyz` reports `503`
    /// until it flips true. Defaults to `true` from `new` (an already-scanned
    /// index); the binary, which binds before its background scan completes,
    /// shares a `false` flag it sets when that scan finishes.
    pub scan_ready: Arc<std::sync::atomic::AtomicBool>,
}

impl AppState {
    /// Build the router state from the shared services, signer, issuer URL,
    /// access-token lifetime, and the managed roots store (a fresh in-memory
    /// [`CodeStore`] + [`LoginThrottle`] + [`crate::metrics::Metrics`] are
    /// created here).
    pub fn new(
        services: Arc<AppServices>,
        signer: Arc<Signer>,
        issuer: String,
        access_ttl: u64,
        roots: Arc<crate::roots::RootsStore>,
    ) -> Self {
        Self {
            services,
            signer,
            issuer,
            access_ttl,
            code_store: Arc::new(CodeStore::new()),
            throttle: Arc::new(LoginThrottle::new()),
            roots,
            metrics: Arc::new(crate::metrics::Metrics::new()),
            metrics_token: None,
            scan_ready: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }
    }
}

impl std::ops::Deref for AppState {
    type Target = AppServices;

    fn deref(&self) -> &Self::Target {
        &self.services
    }
}

/// Build the `/v0` router, plus the unauthenticated OIDC discovery and JWKS
/// endpoints, over `state`.
pub fn router(state: AppState) -> Router {
    // Per-request metrics (in-flight gauge + status-class counters), wrapping
    // every route. Access logging (`TraceLayer`) sits outside it.
    let metrics_layer = from_fn_with_state(state.clone(), metrics_middleware);
    Router::new()
        .route("/", get(root_redirect))
        .route("/v0/ping", get(ping))
        // Orchestrator-standard health probes, unauthenticated and unversioned.
        // `/v0/ping` stays for the desktop client (it carries the index version).
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        // Opt-in Prometheus metrics, guarded by `metrics_token` (404 when unset).
        .route("/metrics", get(metrics_endpoint))
        .route("/v0/index", get(index))
        .route("/v0/track/:id", get(track))
        .route("/v0/track/:id/lyrics", get(track_lyrics))
        .route("/v0/side/:source_uid/:album_uid/:n", get(side))
        .route("/v0/thumb/:source_uid/:album_uid/:slot", get(thumb))
        .route("/v0/art/:album_id", get(art))
        .route(
            "/.well-known/openid-configuration",
            get(openid_configuration),
        )
        .route("/jwks", get(jwks))
        .route("/authorize", get(authorize_get).post(authorize_post))
        .route("/token", post(token))
        .route("/revoke", post(revoke))
        .route("/admin/api/login", post(login))
        .route("/admin/api/change-password", post(change_password))
        .route("/admin/api/command", post(admin_command))
        .route(
            "/admin/api/upload",
            post(upload).layer(DefaultBodyLimit::max(
                crate::command::MAX_UPLOAD_BYTES.saturating_add(1 << 20) as usize,
            )),
        )
        .route("/admin/api/library/stats", get(library_stats))
        .route("/admin/api/library/search", get(library_search))
        .route("/admin/api/library/albums", get(library_albums))
        .route(
            "/admin/api/library/albums/:id",
            get(library_album).delete(library_album_delete),
        )
        .route(
            "/admin/api/library/tracks/:id",
            get(library_track).delete(library_track_delete),
        )
        .route("/admin/api/library/folders", get(library_folders))
        .route(
            "/admin/api/library/cover/:source_uid/:album_uid",
            get(library_cover),
        )
        .fallback(crate::admin_ui::fallback)
        .layer(metrics_layer)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Constant-time byte-slice equality for the metrics bearer check: content
/// comparison does not short-circuit on the first differing byte, so it does not
/// leak how much of the token a guess got right. A length mismatch returns early
/// (acceptable for a fixed operator-set token).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Count every finished response by status class and keep an in-flight gauge
/// (balanced on panic via the guard's `Drop`). Feeds the `/metrics` endpoint.
async fn metrics_middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let _in_flight = state.metrics.enter();
    let response = next.run(req).await;
    state.metrics.record_response(response.status().as_u16());
    response
}

/// `GET /healthz`: liveness. Unauthenticated; `200` whenever the server is up.
async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({ "status": "ok" })))
}

/// `GET /readyz`: readiness. Unauthenticated. `200` once the initial library
/// scan has finished; `503` with `status: "scanning"` while it is still running
/// in the background, so an orchestrator holds traffic until the catalog is
/// populated (liveness, `/healthz`, is already `200` the moment the server binds).
async fn readyz(State(state): State<AppState>) -> impl IntoResponse {
    if state.scan_ready.load(std::sync::atomic::Ordering::Acquire) {
        (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "ready" })),
        )
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "status": "scanning" })),
        )
    }
}

/// `GET /metrics`: Prometheus text exposition. Disabled (`404`) unless a
/// `metrics_token` is configured; when it is, a scraper must present it as
/// `Authorization: Bearer <token>` (constant-time compared). Kept off by default
/// so metrics are never exposed to the open internet unasked.
async fn metrics_endpoint(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(token) = state.metrics_token.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if !ct_eq(presented.as_bytes(), token.as_bytes()) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response();
    }
    let body = state
        .metrics
        .render_prometheus(crate::version(), state.services.index.version().0);
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

/// Bind `bind` and serve the router until a shutdown signal arrives.
pub async fn serve(bind: &str, state: AppState) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(bind).await?;
    // `into_make_service_with_connect_info` surfaces each connection's peer
    // address to handlers (as `ConnectInfo<SocketAddr>`), which the login
    // throttle keys on.
    axum::serve(
        listener,
        router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    Ok(())
}

/// Resolves when the process is asked to stop: `SIGTERM` (how `docker stop`,
/// systemd and Kubernetes ask) or `Ctrl-C`. Lets `axum` drain in-flight requests
/// instead of being hard-killed, so streams and writes finish cleanly.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
    tracing::info!("shutdown signal received, draining in-flight requests");
}

/// Map a [`DomainError`] to its HTTP status. `v0` doesn't leak `Other`'s
/// internals to clients, it's an opaque 500.
fn error_status(error: &DomainError) -> StatusCode {
    match error {
        DomainError::Unauthorized => StatusCode::UNAUTHORIZED,
        DomainError::NotFound => StatusCode::NOT_FOUND,
        DomainError::Other(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

// ---------------------------------------------------------------------------
// Bearer-token auth extractor
// ---------------------------------------------------------------------------

/// A request authenticated via `Authorization: Bearer <token>`, resolved to
/// the user id and the capabilities carried in the token's scope. Any handler
/// taking this rejects a missing or invalid token with `401` before running.
struct Authed {
    user: UserId,
    caps: Vec<Capability>,
}

#[async_trait]
impl axum::extract::FromRequestParts<AppState> for Authed {
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token = bearer_token(&parts.headers).ok_or(StatusCode::UNAUTHORIZED)?;
        let claims = state
            .signer
            .verify(token, now_unix())
            .ok_or(StatusCode::UNAUTHORIZED)?;
        let user: UserId = claims.sub.parse().map_err(|_| StatusCode::UNAUTHORIZED)?;
        Ok(Authed {
            user,
            caps: Capability::parse_scopes(&claims.scope),
        })
    }
}

/// `Authed` plus the `stream` capability. Rejects an authenticated token that
/// lacks `stream` with `403`. Used by the `/v0` media endpoints.
struct StreamAuthed(#[allow(dead_code)] UserId);

#[async_trait]
impl axum::extract::FromRequestParts<AppState> for StreamAuthed {
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let authed = Authed::from_request_parts(parts, state).await?;
        if !Capability::grants(&authed.caps, Capability::Stream) {
            return Err(StatusCode::FORBIDDEN);
        }
        state.metrics.record_request();
        Ok(StreamAuthed(authed.user))
    }
}

/// Pull the token out of an `Authorization: Bearer <token>` header, if
/// present and well-formed.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

// ---------------------------------------------------------------------------
// GET /v0/ping: no auth
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct PingResponse {
    server: &'static str,
    index_version: u64,
}

async fn ping(State(services): State<AppState>) -> impl IntoResponse {
    Json(PingResponse {
        server: crate::version(),
        index_version: services.index.version().0,
    })
}

// ---------------------------------------------------------------------------
// GET /v0/index: auth required
// ---------------------------------------------------------------------------

async fn index(
    State(services): State<AppState>,
    _auth: StreamAuthed,
    headers: HeaderMap,
) -> Response {
    let (bytes, version) = match services.index() {
        Ok(ok) => ok,
        Err(error) => return error_status(&error).into_response(),
    };
    let etag = format!("\"{}\"", version.0);

    let not_modified = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == etag);
    if not_modified {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, etag)
            .body(Body::empty())
            .expect("static headers + empty body always build");
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::ETAG, etag)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(bytes))
        .expect("static headers + known body always build")
}

// ---------------------------------------------------------------------------
// GET /v0/track/{id}: auth required, Range-capable
// ---------------------------------------------------------------------------

/// A parsed single `Range` header value (multi-range requests are not
/// supported: they fail to parse and fall back to a full `200`, same as no
/// `Range` at all).
enum RangeSpec {
    /// `bytes=START-END`: `END` optional (an open range to end-of-file).
    FromStart { start: u64, end: Option<u64> },
    /// `bytes=-N`: the last `N` bytes of the resource.
    Suffix(u64),
}

/// Parse a single-range `Range: bytes=…` header value: `bytes=START-END`
/// (`END` optional), or the suffix form `bytes=-N` (the last `N` bytes). Any
/// other shape (multi-range, garbage) returns `None` and the caller serves the
/// whole resource.
fn parse_range(value: &str) -> Option<RangeSpec> {
    let spec = value.strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    if start.is_empty() {
        // Suffix range `bytes=-N`: `end` holds `N`, and an empty `N` is invalid.
        return Some(RangeSpec::Suffix(end.parse().ok()?));
    }
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() {
        None
    } else {
        Some(end.parse().ok()?)
    };
    Some(RangeSpec::FromStart { start, end })
}

/// Serve `reader` (a seekable byte source of total length `len`) as an HTTP
/// response, honouring a single `Range` header (`206` + `Content-Range`, or
/// `416` when unsatisfiable) and streaming the body in bounded chunks so a
/// large file is never held in memory at once. Shared by the track, side-file
/// and thumbnail endpoints. `Content-Type` is set from `content_type`; callers
/// add any further headers (`ETag`, `X-Soul-Index-Version`) to the result.
async fn ranged_body(
    reader: Box<dyn crate::domain::ports::ReadSeek>,
    len: u64,
    headers: &HeaderMap,
    content_type: &str,
) -> Response {
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_range);

    // Resolve the window to serve: a 206 slice for a Range request, else the
    // whole resource as a 200.
    let (status, start, body_len, content_range) = match range {
        Some(spec) => {
            let (start, end) = match spec {
                RangeSpec::FromStart { start, end } => {
                    let last_byte = len.saturating_sub(1);
                    (start, end.unwrap_or(last_byte).min(last_byte))
                }
                // The last N bytes; N clamped to the whole resource.
                RangeSpec::Suffix(n) => {
                    if n == 0 {
                        return range_not_satisfiable(len);
                    }
                    (len.saturating_sub(n), len.saturating_sub(1))
                }
            };
            if len == 0 || start > end {
                return range_not_satisfiable(len);
            }
            let slice_len = end - start + 1;
            (
                StatusCode::PARTIAL_CONTENT,
                start,
                slice_len,
                Some(format!("bytes {start}-{end}/{len}")),
            )
        }
        None => (StatusCode::OK, 0, len, None),
    };

    // Seek to the window start on the blocking pool: a seek failure then becomes
    // a clean error BEFORE any status/headers are committed, and the blocking
    // file I/O never runs on an async worker. The body is streamed in bounded
    // chunks (see `stream_track_body`), so the server never holds a whole
    // (potentially multi-hundred-MB hi-res) file in memory at once.
    let positioned = tokio::task::spawn_blocking(move || {
        let mut reader = reader;
        reader.seek(SeekFrom::Start(start)).map(|_| reader)
    })
    .await;
    let reader = match positioned {
        Ok(Ok(reader)) => reader,
        // A join or seek failure: opaque 500, no internal detail leaked.
        _ => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, body_len);
    if let Some(content_range) = content_range {
        builder = builder.header(header::CONTENT_RANGE, content_range);
    }
    builder
        .body(stream_track_body(reader, body_len))
        .expect("static headers + a streamed body always build")
}

/// A `416 Range Not Satisfiable` carrying `Content-Range: bytes */<len>`, as
/// RFC 7233 §4.4 requires so the client learns the current length.
fn range_not_satisfiable(len: u64) -> Response {
    Response::builder()
        .status(StatusCode::RANGE_NOT_SATISFIABLE)
        .header(header::CONTENT_RANGE, format!("bytes */{len}"))
        .body(Body::empty())
        .expect("static headers + empty body always build")
}

async fn track(
    State(state): State<AppState>,
    Path(id): Path<u32>,
    _auth: StreamAuthed,
    headers: HeaderMap,
) -> Response {
    let (reader, len) = match state.open_track(id) {
        Ok(ok) => ok,
        Err(error) => return error_status(&error).into_response(),
    };
    let resp = ranged_body(reader, len, &headers, "application/octet-stream").await;
    if let Some(body_len) = response_body_len(&resp) {
        state.metrics.record_bytes(body_len);
    }
    resp
}

// ---------------------------------------------------------------------------
// GET /v0/track/{id}/lyrics: auth required
// ---------------------------------------------------------------------------

/// The parsed lyrics for track `id` as JSON (a [`LyricsDto`]), or `404` when the
/// track has no lyrics (no paired `.lrc`/`.txt` side file and no embedded tag)
/// or the id is unknown. Lets a remote source show synced lyrics for a track it
/// streams, the lyric analogue of what `/v0/side` does for scan images.
///
/// [`LyricsDto`]: soul_player_backend::lyrics_dto::LyricsDto
async fn track_lyrics(
    State(state): State<AppState>,
    Path(id): Path<u32>,
    _auth: StreamAuthed,
) -> Response {
    match state.lyrics_for(id) {
        Some(dto) => Json(dto).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The body length actually committed to `resp`'s `Content-Length` header (set
/// by [`ranged_body`] for a served track/side body), or `None` for a response
/// with no body (an error status, a `304`, or a `416`). Read back off the
/// response rather than threading the length out of `ranged_body` itself, so
/// callers that must NOT count bytes (`thumb`, whose decoded size varies) are
/// simply the ones that never call this.
fn response_body_len(resp: &Response) -> Option<u64> {
    resp.headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
}

/// Chunk size for a streamed track body. Bounds the server's per-request read
/// buffer to this, instead of materializing the whole file.
const STREAM_CHUNK: usize = 64 * 1024;

/// Stream `len` bytes from `reader` (already positioned at the window start) as
/// an HTTP body, reading in [`STREAM_CHUNK`]-sized blocks on the blocking pool.
/// A large (hi-res) track is never held in memory all at once; at most one
/// chunk is buffered at a time. A mid-stream read error ends the body early
/// (the status line is already sent, so it cannot become a 500); a short read
/// before `len` (a truncated file) likewise just ends the body.
fn stream_track_body(reader: Box<dyn crate::domain::ports::ReadSeek>, len: u64) -> Body {
    let stream = futures_util::stream::unfold((reader, len), |(reader, remaining)| async move {
        if remaining == 0 {
            return None;
        }
        let (reader, result) = tokio::task::spawn_blocking(move || {
            let mut reader = reader;
            let want = remaining.min(STREAM_CHUNK as u64) as usize;
            let mut buf = vec![0u8; want];
            let read = reader.read(&mut buf);
            (reader, read.map(|n| (buf, n)))
        })
        .await
        .expect("blocking track-read task panicked");
        match result {
            Ok((_, 0)) => None, // EOF before `len` (e.g. a truncated file)
            Ok((mut buf, n)) => {
                buf.truncate(n);
                Some((Ok(buf), (reader, remaining - n as u64)))
            }
            Err(error) => Some((Err(error), (reader, 0))),
        }
    });
    Body::from_stream(stream)
}

// ---------------------------------------------------------------------------
// Index-version skew helpers (shared by /v0/side and /v0/thumb): a client bakes
// its catalog at some index version and addresses side files/thumbnails by the
// per-album index `n`, which shifts when the library is rebaked. Every response
// carries `X-Soul-Index-Version`; a client may echo the version it baked
// against, and a mismatch is a clean 409 (refetch /v0/index + retry), never the
// wrong image.
// ---------------------------------------------------------------------------

/// The version a client baked its catalog against, from its request's
/// `X-Soul-Index-Version` header (absent / unparsable → `None`, so an old
/// client that sends nothing is served normally).
fn client_index_version(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(HeaderName::from_static(INDEX_VERSION_HEADER))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
}

/// Stamp `X-Soul-Index-Version: version` onto `resp` (overwriting any prior
/// value), so every side/thumb response tells the client the version it was
/// resolved against.
fn with_index_version(mut resp: Response, version: u64) -> Response {
    resp.headers_mut().insert(
        HeaderName::from_static(INDEX_VERSION_HEADER),
        HeaderValue::from(version),
    );
    resp
}

/// A `409 Conflict` carrying the current `X-Soul-Index-Version`: the client
/// baked against a different version, so its `n` may address a different side
/// file. It must refetch `/v0/index` and retry.
fn version_conflict(version: u64) -> Response {
    with_index_version(
        (
            StatusCode::CONFLICT,
            "index version changed; refetch /v0/index and retry",
        )
            .into_response(),
        version,
    )
}

/// A bare `status` response carrying the current index version.
fn status_with_version(status: StatusCode, version: u64) -> Response {
    with_index_version(status.into_response(), version)
}

/// Parse a `source_uid` path segment (16-hex, optional `0x`), `None` for junk.
fn parse_source_uid(s: &str) -> Option<u64> {
    u64::from_str_radix(s.strip_prefix("0x").unwrap_or(s), 16).ok()
}

// ---------------------------------------------------------------------------
// GET /v0/side/{source_uid}/{album_uid}/{n}: auth required, Range-capable
// ---------------------------------------------------------------------------

/// Serve side file `n` of album `(source_uid, album_uid)`: its original bytes,
/// `Content-Type` from the file kind, `ETag` (content key or `<size>-<mtime>`)
/// with `If-None-Match` → `304`, and `Range` support. Unknown/escaping → `404`;
/// a client that baked against a different index version → `409` (decision D7).
async fn side(
    State(state): State<AppState>,
    Path((source_uid, album_uid, n)): Path<(String, u32, u32)>,
    _auth: StreamAuthed,
    headers: HeaderMap,
) -> Response {
    let version = state.services.index.version().0;
    if client_index_version(&headers).is_some_and(|client| client != version) {
        return version_conflict(version);
    }
    let Some(source_uid) = parse_source_uid(&source_uid) else {
        return status_with_version(StatusCode::NOT_FOUND, version);
    };

    match state.services.index.side_file(source_uid, album_uid, n) {
        SideServe::NotFound => status_with_version(StatusCode::NOT_FOUND, version),
        SideServe::PathEscape => {
            tracing::warn!(
                source_uid,
                album_uid,
                n,
                "side-file path escaped its source root"
            );
            status_with_version(StatusCode::NOT_FOUND, version)
        }
        SideServe::Found {
            path,
            content_type,
            etag,
        } => {
            // If-None-Match: the client already holds this exact file.
            if headers
                .get(header::IF_NONE_MATCH)
                .and_then(|v| v.to_str().ok())
                == Some(etag.as_str())
            {
                return with_index_version(not_modified(&etag), version);
            }
            let (reader, len) = match (
                state.services.media.open(&path),
                state.services.media.len(&path),
            ) {
                (Ok(reader), Ok(len)) => (reader, len),
                // The indexed file is gone / unreadable since the scan → 404.
                _ => return status_with_version(StatusCode::NOT_FOUND, version),
            };
            let mut resp = ranged_body(reader, len, &headers, content_type).await;
            if let Some(body_len) = response_body_len(&resp) {
                state.metrics.record_bytes(body_len);
            }
            if let Ok(value) = HeaderValue::from_str(&etag) {
                resp.headers_mut().insert(header::ETAG, value);
            }
            with_index_version(resp, version)
        }
    }
}

/// A `304 Not Modified` carrying `ETag: etag`.
fn not_modified(etag: &str) -> Response {
    let mut builder = Response::builder().status(StatusCode::NOT_MODIFIED);
    if let Ok(value) = HeaderValue::from_str(etag) {
        builder = builder.header(header::ETAG, value);
    }
    builder
        .body(Body::empty())
        .expect("a 304 with an ETag always builds")
}

// ---------------------------------------------------------------------------
// GET /v0/thumb/{source_uid}/{album_uid}/{n|cover}?size=S: auth required
// ---------------------------------------------------------------------------

/// The thumbnail size requested (`?size=S`), snapped to a fixed ladder.
#[derive(Deserialize)]
struct ThumbParams {
    size: Option<u32>,
}

/// Snap a requested thumbnail size to the nearest of the fixed ladder
/// `{128, 256, 512, 1024}` (default `256`), so the disk cache has a bounded key
/// space and a client cannot force an arbitrary-sized decode.
fn snap_thumb_size(requested: Option<u32>) -> u32 {
    const LADDER: [u32; 4] = [128, 256, 512, 1024];
    match requested {
        None => 256,
        Some(s) => *LADDER
            .iter()
            .min_by_key(|&&v| v.abs_diff(s))
            .expect("the ladder is non-empty"),
    }
}

/// Serve a JPEG thumbnail of a side-file image or the album's chosen cover.
/// `size` snaps to `{128,256,512,1024}`. Images decode under tight `image`
/// limits on a bounded pool (max 2 concurrent decodes); JXL/AVIF/HEIC → `415`.
/// The result is disk-cached under `<state_dir>/thumbs`. Same `409`/version
/// contract as `/v0/side`.
async fn thumb(
    State(state): State<AppState>,
    Path((source_uid, album_uid, slot)): Path<(String, u32, String)>,
    _auth: StreamAuthed,
    headers: HeaderMap,
    Query(params): Query<ThumbParams>,
) -> Response {
    serve_thumb(state, source_uid, album_uid, slot, headers, params).await
}

/// `GET /admin/api/library/cover/:source_uid/:album_uid`: the album's cover
/// thumbnail for the admin browser, gated on `library:manage` (the admin UI's
/// own capability) rather than `stream`, so a manager who cannot stream still
/// sees cover art. Reuses the same pipeline as `/v0/thumb`'s cover slot.
async fn library_cover(
    State(state): State<AppState>,
    auth: Authed,
    Path((source_uid, album_uid)): Path<(String, u32)>,
    headers: HeaderMap,
    Query(params): Query<ThumbParams>,
) -> Response {
    if let Some(reject) = require_library_manage(&auth) {
        return reject;
    }
    serve_thumb(
        state,
        source_uid,
        album_uid,
        "cover".to_string(),
        headers,
        params,
    )
    .await
}

/// The shared thumbnail body behind [`thumb`] (`/v0/thumb`, `stream`-gated) and
/// [`library_cover`] (admin cover, `library:manage`-gated), run after each
/// handler's own auth check: resolve the source, honor If-None-Match and the
/// disk cache, then decode/resize/encode a bounded JPEG.
async fn serve_thumb(
    state: AppState,
    source_uid: String,
    album_uid: u32,
    slot: String,
    headers: HeaderMap,
    params: ThumbParams,
) -> Response {
    let version = state.services.index.version().0;
    if client_index_version(&headers).is_some_and(|client| client != version) {
        return version_conflict(version);
    }
    let Some(source_uid) = parse_source_uid(&source_uid) else {
        return status_with_version(StatusCode::NOT_FOUND, version);
    };
    let slot_enum = match slot.as_str() {
        "cover" => ThumbSlot::Cover,
        other => match other.parse::<u32>() {
            Ok(n) => ThumbSlot::Side(n),
            Err(_) => return status_with_version(StatusCode::NOT_FOUND, version),
        },
    };
    let size = snap_thumb_size(params.size);

    // Resolve WHAT to thumbnail without reading any image bytes on this async
    // worker: a side-file path, or the cover's (unread) candidate list.
    let (input, etag) = match state.services.index.thumb(source_uid, album_uid, slot_enum) {
        ThumbSource::NotFound => return status_with_version(StatusCode::NOT_FOUND, version),
        ThumbSource::Unsupported => {
            return status_with_version(StatusCode::UNSUPPORTED_MEDIA_TYPE, version);
        }
        ThumbSource::Image { path, etag } => (ThumbInput::Side(path), etag),
        ThumbSource::Cover { candidates, etag } => (ThumbInput::Cover(candidates), etag),
    };

    // If-None-Match: the client already holds this exact (slot, size, etag) thumb.
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        == Some(etag.as_str())
    {
        let mut resp = with_index_version(not_modified(&etag), version);
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(THUMB_CACHE_CONTROL),
        );
        return resp;
    }

    let cache_file = state
        .services
        .index
        .thumb_cache_dir()
        .map(|dir| thumb_cache_path(&dir, source_uid, album_uid, &slot, size, &etag));

    // Disk-cache hit: serve the cached JPEG (read off the async worker) without decoding.
    if let Some(file) = &cache_file
        && let Some(bytes) = read_file_off_thread(file.clone()).await
    {
        return with_index_version(jpeg_response(bytes, &etag, &headers).await, version);
    }

    // For a side-file image, stat-before-read: reject an over-size image with 415
    // (a gone one with 404) BEFORE spending a decode permit or reading a byte, so
    // a hi-res booklet image cannot be amplified into N×filesize resident RAM.
    if let ThumbInput::Side(path) = &input {
        match state.services.media.len(path) {
            Err(_) => return status_with_version(StatusCode::NOT_FOUND, version),
            Ok(len) if len > THUMB_MAX_INPUT_BYTES => {
                return status_with_version(StatusCode::UNSUPPORTED_MEDIA_TYPE, version);
            }
            Ok(_) => {}
        }
    }

    // Bounded read + decode + resize + encode on the blocking pool, gated to at
    // most 2 at once. The read is routed through the MediaStore port.
    let jpeg = match render_thumbnail(state.services.clone(), input, size).await {
        Ok(jpeg) => jpeg,
        // The source vanished since the stat → 404.
        Err(ThumbError::Gone) => return status_with_version(StatusCode::NOT_FOUND, version),
        // Undecodable / over-limit / unencodable image → 415.
        Err(ThumbError::Unprocessable) => {
            return status_with_version(StatusCode::UNSUPPORTED_MEDIA_TYPE, version);
        }
    };

    if let Some(file) = cache_file {
        // Writing the JPEG and (especially) pruning the cache walks the whole
        // cache tree, so run it on the blocking pool rather than the async
        // worker. Await it (the worker is free while the blocking thread runs)
        // so the cache is populated before we respond: a fire-and-forget task
        // would race the response, leaving a just-served thumbnail uncached
        // until the write happened to land.
        let jpeg_for_cache = jpeg.clone();
        let _ =
            tokio::task::spawn_blocking(move || write_thumb_cache(&file, &jpeg_for_cache)).await;
    }
    with_index_version(jpeg_response(jpeg, &etag, &headers).await, version)
}

/// What a thumbnail is rendered from, resolved WITHOUT reading image bytes on the
/// async worker: a side-file image path, or the cover's candidate list (loaded
/// bounded, on the blocking pool).
enum ThumbInput {
    /// A side-file image at this absolute path.
    Side(std::path::PathBuf),
    /// The album's cover candidates (best first).
    Cover(Vec<soul_player_backend::CoverChoice>),
}

/// Read `path` into memory on the blocking pool (never on an async worker),
/// `None` on any error. For the disk thumbnail cache, whose entries are our own
/// bounded JPEG output.
async fn read_file_off_thread(path: std::path::PathBuf) -> Option<Vec<u8>> {
    tokio::task::spawn_blocking(move || std::fs::read(&path).ok())
        .await
        .ok()
        .flatten()
}

/// Build a JPEG thumbnail response (`image/jpeg`, `ETag`, `Range`-capable) from
/// in-memory `jpeg` bytes.
async fn jpeg_response(jpeg: Vec<u8>, etag: &str, headers: &HeaderMap) -> Response {
    let len = jpeg.len() as u64;
    let reader: Box<dyn crate::domain::ports::ReadSeek> = Box::new(std::io::Cursor::new(jpeg));
    let mut resp = ranged_body(reader, len, headers, "image/jpeg").await;
    if let Ok(value) = HeaderValue::from_str(etag) {
        resp.headers_mut().insert(header::ETAG, value);
    }
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(THUMB_CACHE_CONTROL),
    );
    resp
}

/// Browser cache policy for thumbnails. A cover is content-addressed by its
/// `ETag`, so it is safe to cache; `must-revalidate` is also what lets a browser
/// store a response to an `Authorization`-bearing request at all (RFC 7234), and
/// `private` keeps it out of shared caches. The short `max-age` lets a scrolling
/// grid re-show already-seen covers from the browser cache without re-fetching,
/// while still re-validating often enough that art changed by a rescan heals.
const THUMB_CACHE_CONTROL: &str = "private, max-age=300, must-revalidate";

/// The biggest the thumbnail disk cache may grow before an LRU prune.
const THUMB_CACHE_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// The largest side-file/cover image the thumbnailer will decode (input bytes).
const THUMB_MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
/// The largest decoded image the thumbnailer will accept (pixels); bounds the
/// decode allocation (~ `pixels × 4` bytes).
const THUMB_MAX_PIXELS: u64 = 100_000_000;

/// At most this many image decodes run at once: decoding is CPU- and
/// memory-heavy, so a burst of thumbnail requests can't exhaust the box.
static THUMB_DECODE: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(2));

/// At most this many Argon2id credential verifications run at once. Argon2id is
/// deliberately memory-hard (~19 MiB each), so without a bound a burst of
/// unauthenticated `POST /admin/api/login` or `/authorize` requests would spawn
/// one blocking verify per request (capped only by tokio's 512-thread blocking
/// pool) and spike resident memory into the gigabytes, an OOM on the modest
/// hardware a self-hosted server runs on. The login throttle's `try_begin` caps
/// the attempt COUNT per IP; this caps the concurrent memory/CPU of the verifies
/// that do run.
static CREDENTIAL_VERIFY: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(4));

/// A failure to turn a thumbnail source into a JPEG.
#[derive(Debug, PartialEq, Eq)]
enum ThumbError {
    /// The source could not be read (vanished / unreadable) → `404`.
    Gone,
    /// The source read but could not be decoded/encoded, or exceeds the limits → `415`.
    Unprocessable,
}

/// Load the source bytes (BOUNDED, routed through the storage port / importer),
/// then decode, resize to fit `size`×`size`, and re-encode as JPEG. The whole
/// chain runs on the blocking pool under the [`THUMB_DECODE`] semaphore (max 2
/// concurrent), so N simultaneous requests can never hold more than
/// `2 × THUMB_MAX_INPUT_BYTES` of image data resident.
async fn render_thumbnail(
    services: Arc<AppServices>,
    input: ThumbInput,
    size: u32,
) -> Result<Vec<u8>, ThumbError> {
    let _permit = THUMB_DECODE
        .acquire()
        .await
        .expect("the thumbnail semaphore is never closed");
    let joined = tokio::task::spawn_blocking(move || {
        let bytes = match input {
            // Route the side-file read through the MediaStore port, bounded to
            // THUMB_MAX_INPUT_BYTES (guards a TOCTOU grow after the handler's stat).
            ThumbInput::Side(path) => {
                read_bounded_via_port(&services.media, &path, THUMB_MAX_INPUT_BYTES)?
            }
            // The cover's first readable candidate within the size bound.
            ThumbInput::Cover(candidates) => {
                crate::index::load_cover_bounded(&candidates, THUMB_MAX_INPUT_BYTES)
                    .ok_or(ThumbError::Gone)?
            }
        };
        encode_thumbnail(&bytes, size).map_err(|_| ThumbError::Unprocessable)
    })
    .await;
    match joined {
        Ok(result) => result,
        Err(_) => Err(ThumbError::Unprocessable),
    }
}

/// Read at most `max_bytes` of `path` through the [`MediaStore`] port. A reader
/// that yields more than the cap (the file grew past it since the handler's
/// `stat`) is [`ThumbError::Unprocessable`]; an open/read failure is
/// [`ThumbError::Gone`]. Never buffers more than the cap.
fn read_bounded_via_port(
    media: &FsMedia,
    path: &std::path::Path,
    max_bytes: u64,
) -> Result<Vec<u8>, ThumbError> {
    let mut reader = media.open(path).map_err(|_| ThumbError::Gone)?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut chunk).map_err(|_| ThumbError::Gone)?;
        if n == 0 {
            break;
        }
        if buf.len() as u64 + n as u64 > max_bytes {
            return Err(ThumbError::Unprocessable);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

/// Decode `bytes` under `image` limits, resize preserving aspect to fit
/// `size`×`size`, and JPEG-encode (dropping any alpha). Rejects an over-size
/// input, an over-pixel decode (a decompression bomb), and any decode/encode
/// error. The blocking core of [`render_thumbnail`]; exposed for unit tests.
fn encode_thumbnail(bytes: &[u8], size: u32) -> Result<Vec<u8>, ()> {
    if bytes.len() as u64 > THUMB_MAX_INPUT_BYTES {
        return Err(());
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| ())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(30_000);
    limits.max_image_height = Some(30_000);
    limits.max_alloc = Some(THUMB_MAX_PIXELS * 4);
    reader.limits(limits);
    let img = reader.decode().map_err(|_| ())?;
    if u64::from(img.width()) * u64::from(img.height()) > THUMB_MAX_PIXELS {
        return Err(());
    }
    // `thumbnail` preserves aspect and fits within size×size; JPEG has no alpha,
    // so flatten to RGB before encoding.
    let thumb = image::DynamicImage::ImageRgb8(img.thumbnail(size, size).to_rgb8());
    let mut out = Vec::new();
    thumb
        .write_to(
            &mut std::io::Cursor::new(&mut out),
            image::ImageFormat::Jpeg,
        )
        .map_err(|_| ())?;
    Ok(out)
}

/// The disk-cache path for a thumbnail:
/// `<cache>/<source_uid:016x>/<album_uid>-<slot>-<size>-<etag>.jpg`. The `etag`
/// is sanitised to filesystem-safe characters.
fn thumb_cache_path(
    cache_dir: &std::path::Path,
    source_uid: u64,
    album_uid: u32,
    slot: &str,
    size: u32,
    etag: &str,
) -> std::path::PathBuf {
    let safe_slot = sanitize_cache_component(slot);
    let safe_etag = sanitize_cache_component(etag);
    cache_dir
        .join(format!("{source_uid:016x}"))
        .join(format!("{album_uid}-{safe_slot}-{size}-{safe_etag}.jpg"))
}

/// Keep only `[A-Za-z0-9._-]` of a cache-path component (the `etag` carries
/// quotes; a `slot` is already `cover` or a number), so it is a legal file name.
fn sanitize_cache_component(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Write `jpeg` to the cache `file` (creating its parent), best-effort, then
/// LRU-prune the cache if it grew past [`THUMB_CACHE_MAX_BYTES`].
fn write_thumb_cache(file: &std::path::Path, jpeg: &[u8]) {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // A temp sibling + rename, so a concurrent reader never sees a torn JPEG.
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    if std::fs::write(&tmp, jpeg).is_ok() && std::fs::rename(&tmp, file).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    // The cache root is two levels up (`<cache>/<source_uid>/<file>`).
    if let Some(cache_root) = file.parent().and_then(std::path::Path::parent) {
        prune_thumb_cache(cache_root, THUMB_CACHE_MAX_BYTES);
    }
}

/// LRU-prune the thumbnail cache rooted at `dir`: if the total size of the files
/// in its per-source subdirectories exceeds `max_bytes`, delete the oldest (by
/// modification time) until it is back under. The cache holds only our own
/// `.jpg` output (and transient `.tmp` writes), so every file is a prunable
/// cache entry. Best-effort (a prune failure is never fatal).
fn prune_thumb_cache(dir: &std::path::Path, max_bytes: u64) {
    let mut files: Vec<(std::time::SystemTime, u64, std::path::PathBuf)> = Vec::new();
    let mut total = 0u64;
    // Cache is one level of per-source subdirectories under `dir`.
    let Ok(sources) = std::fs::read_dir(dir) else {
        return;
    };
    for source in sources.flatten() {
        let Ok(entries) = std::fs::read_dir(source.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            total += meta.len();
            files.push((mtime, meta.len(), entry.path()));
        }
    }
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|(mtime, _, _)| *mtime);
    for (_, len, path) in files {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

// ---------------------------------------------------------------------------
// GET /v0/art/{album_id}: retired → 410 Gone
// ---------------------------------------------------------------------------

/// The old per-`album_id` cover-art stub is retired in favour of
/// `/v0/thumb/{source_uid}/{album_uid}/{n|cover}` (addressed by the stable album
/// uid, not a volatile `album_id`). It answers `410 Gone` for one release so a
/// stale client sees a clean, permanent signal rather than a silent `404`.
async fn art(Path(_album_id): Path<u32>) -> StatusCode {
    StatusCode::GONE
}

// ---------------------------------------------------------------------------
// GET /.well-known/openid-configuration: no auth (it's the discovery doc)
// ---------------------------------------------------------------------------

/// OIDC discovery document. Advertises this server's token/authorization
/// endpoints and the subset of the spec it actually implements: an
/// authorization-code flow with PKCS (`S256` only, no client secret, this
/// is a public-client, native-app deployment) and refresh tokens, signed
/// with the single `EdDSA` key `/jwks` publishes.
async fn openid_configuration(State(state): State<AppState>) -> Json<serde_json::Value> {
    let issuer = &state.issuer;
    Json(serde_json::json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "revocation_endpoint": format!("{issuer}/revoke"),
        "jwks_uri": format!("{issuer}/jwks"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": ["stream", "library:upload", "library:manage", "users:manage"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["EdDSA"],
    }))
}

// ---------------------------------------------------------------------------
// GET /jwks: no auth (it's how clients verify tokens)
// ---------------------------------------------------------------------------

async fn jwks(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(state.signer.jwks())
}

// ---------------------------------------------------------------------------
// GET+POST /authorize, POST /token, POST /revoke, the OAuth2/PKCE
// Authorization Server surface. No auth required (this *is* how you get
// one); the security boundary is the validation inside each handler, not
// the `Authed` extractor.
// ---------------------------------------------------------------------------

/// Current time as unix seconds, the real authorization server's clock, so
/// expiry checks are always against actual wall-clock time (not a
/// test-injected value, unlike the pure [`CodeStore`]/`RefreshStore` logic
/// those handlers call into).
fn now_unix() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_secs()
}

/// Lifetime (seconds) of a freshly issued authorization code. Deliberately
/// short: the code only has to survive the single redirect from this
/// server's login form back to the client's loopback listener.
const AUTH_CODE_TTL_SECS: u64 = 60;

/// The one OAuth client this server recognizes (the desktop app). Both
/// `/authorize` and `/token` bind to it, so a code can only be redeemed by the
/// same client it was issued to.
const EXPECTED_CLIENT_ID: &str = "soul-player";

/// `Some(s)` form of `opt` with empty strings treated as absent, a client
/// that sends `redirect_uri=` is, for validation purposes, the same as one
/// that omits `redirect_uri` entirely.
fn non_empty(opt: &Option<String>) -> Option<&str> {
    opt.as_deref().filter(|s| !s.is_empty())
}

/// Percent-encodes `s` for safe inclusion as a query-string value appended
/// to a redirect URI (RFC 3986 unreserved set passes through unescaped;
/// everything else becomes `%XX`). Written by hand instead of pulling in a
/// URL-encoding crate, `code` and `state` are the only values this server
/// ever appends this way.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Escapes `s` for safe embedding as HTML text/attribute content, the
/// minimal set RFC-wise unsafe characters, since the login form is a plain
/// `format!` string rather than a template engine that would do this for
/// us automatically.
fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Query/form parameters shared by `GET /authorize` (query string) and
/// `POST /authorize` (form body, plus `username`/`password`). One struct
/// serves both: `Query` and `Form` both deserialize missing `Option` fields
/// as `None`, so the GET path simply never populates `username`/`password`.
#[derive(Deserialize)]
struct AuthorizeParams {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    state: Option<String>,
    scope: Option<String>,
    username: Option<String>,
    password: Option<String>,
}

/// An `/authorize` request whose OAuth parameters have all passed
/// validation, safe to render into a login form or exchange for a code.
struct ValidAuthorize {
    redirect_uri: String,
    code_challenge: String,
    state: String,
    scope: Option<String>,
}

/// Validates `/authorize` parameters in the exact order the spec requires.
/// On ANY failure, returns the error message for a direct `400` (plain
/// text) rather than ever bouncing back to the caller-supplied
/// `redirect_uri`, an unvalidated redirect target is an open-redirect
/// primitive, so `redirect_uri` itself is validated (step 3) before
/// anything is rendered, and no failure path here ever produces a `3xx`
/// response. (Returns the message, not a built [`Response`]: a `Response`
/// `Err` variant is 100+ bytes, which clippy's `result_large_err` flags,
/// the caller turns this into a `400` via [`bad_request`].)
fn validate_authorize(params: &AuthorizeParams) -> Result<ValidAuthorize, &'static str> {
    if params.response_type.as_deref() != Some("code") {
        return Err("unsupported response_type: expected \"code\"");
    }
    if params.client_id.as_deref() != Some(EXPECTED_CLIENT_ID) {
        return Err("unknown client_id");
    }
    let redirect_uri = match non_empty(&params.redirect_uri) {
        Some(uri) if is_loopback_redirect(uri) => uri.to_string(),
        _ => return Err("redirect_uri must be a loopback http:// URI (127.0.0.1 or [::1])"),
    };
    let code_challenge = match non_empty(&params.code_challenge) {
        Some(challenge) => challenge.to_string(),
        None => return Err("missing code_challenge"),
    };
    if params.code_challenge_method.as_deref() != Some("S256") {
        return Err("code_challenge_method must be \"S256\"");
    }
    let state = match non_empty(&params.state) {
        Some(state) => state.to_string(),
        None => return Err("missing state"),
    };

    Ok(ValidAuthorize {
        redirect_uri,
        code_challenge,
        state,
        scope: params.scope.clone(),
    })
}

/// A direct, plain-text `400`, never a redirect.
fn bad_request(message: &str) -> Response {
    (StatusCode::BAD_REQUEST, message.to_string()).into_response()
}

/// Renders the minimal login form: a username/password pair that POSTs back
/// to `/authorize`, with every oauth parameter echoed as a hidden,
/// HTML-escaped field so the POST handler can re-validate them (never
/// trusting the redirect target just because it was already validated once
/// on the GET).
fn render_login_form(valid: &ValidAuthorize, error: Option<&str>) -> Response {
    let error_html = match error {
        Some(message) => format!(r#"<p class="error">{}</p>"#, html_escape(message)),
        None => String::new(),
    };
    let scope_field = match &valid.scope {
        Some(scope) => format!(
            r#"<input type="hidden" name="scope" value="{}">"#,
            html_escape(scope)
        ),
        None => String::new(),
    };

    Html(format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Sign in</title>
<style>
:root {{
  color-scheme: light dark;
  --bg:#fbfaf8; --card:#f7f6f2; --fg:#2c2621; --accent:#c07859; --accent-fg:#1b140f;
  --border:#e5e1dc; --muted:#6b6157; --danger:#b23a32;
}}
@media (prefers-color-scheme: dark) {{
  :root {{
    --bg:#110f1a; --card:#1b1825; --fg:#e9e9ed; --accent:#dd9a3c; --accent-fg:#1b140f;
    --border:#2a2735; --muted:#9a94ab; --danger:#e2726a;
  }}
}}
* {{ box-sizing:border-box; }}
body {{ font-family:system-ui,-apple-system,"Segoe UI",Roboto,sans-serif; margin:0; min-height:100vh; display:flex; align-items:center; justify-content:center; background:var(--bg); color:var(--fg); }}
.card {{ width:min(380px,92vw); padding:28px 30px 26px; border-radius:16px; background:var(--card); border:1px solid var(--border); box-shadow:0 10px 34px rgba(0,0,0,.14); }}
.brand {{ display:flex; align-items:center; gap:10px; margin:0 0 4px; }}
.brand svg {{ color:var(--accent); flex:0 0 auto; }}
.brand .name {{ font-weight:700; font-size:.98rem; line-height:1.1; }}
.brand .tag {{ font-size:.66rem; letter-spacing:.14em; text-transform:uppercase; color:var(--muted); }}
hr {{ border:0; border-top:1px solid var(--border); margin:16px 0 4px; }}
h1 {{ font-size:1.16rem; margin:12px 0 2px; }}
.sub {{ margin:0 0 6px; color:var(--muted); font-size:.82rem; }}
label {{ display:block; font-size:.78rem; color:var(--muted); margin:14px 0 5px; }}
input {{ display:block; width:100%; padding:10px 12px; border-radius:9px; border:1px solid var(--border); background:transparent; color:inherit; font-size:.95rem; }}
input:focus {{ outline:2px solid var(--accent); outline-offset:1px; border-color:transparent; }}
button {{ margin-top:22px; width:100%; padding:11px; border:0; border-radius:9px; background:var(--accent); color:var(--accent-fg); font-size:.95rem; font-weight:600; cursor:pointer; }}
button:hover {{ filter:brightness(1.05); }}
.error {{ color:var(--danger); font-size:.85rem; margin:10px 0 0; }}
</style>
</head>
<body>
<form class="card" method="post" action="/authorize">
<div class="brand">
<svg width="22" height="22" viewBox="0 0 22 22" aria-hidden="true"><rect x="2" y="9" width="3" height="11" rx="1.5" fill="currentColor"/><rect x="7" y="5" width="3" height="15" rx="1.5" fill="currentColor"/><rect x="12" y="2" width="3" height="18" rx="1.5" fill="currentColor"/><rect x="17" y="11" width="3" height="9" rx="1.5" fill="currentColor"/></svg>
<div><div class="name">Soul Audio Server</div></div>
</div>
<hr>
<h1>Sign in</h1>
{error_html}
<input type="hidden" name="response_type" value="code">
<input type="hidden" name="client_id" value="soul-player">
<input type="hidden" name="redirect_uri" value="{redirect_uri}">
<input type="hidden" name="code_challenge" value="{code_challenge}">
<input type="hidden" name="code_challenge_method" value="S256">
<input type="hidden" name="state" value="{state}">
{scope_field}
<label for="u">Username</label>
<input id="u" type="text" name="username" autocomplete="username" autofocus required>
<label for="p">Password</label>
<input id="p" type="password" name="password" autocomplete="current-password" required>
<button type="submit">Sign in</button>
</form>
</body>
</html>
"#,
        error_html = error_html,
        redirect_uri = html_escape(&valid.redirect_uri),
        code_challenge = html_escape(&valid.code_challenge),
        state = html_escape(&valid.state),
        scope_field = scope_field,
    ))
    .into_response()
}

/// `GET /`: the bare root is not an app surface, so send a human who lands here
/// to the admin console. A temporary (307) redirect, not permanent, so the root
/// is free to become its own page later without browsers having cached a 308.
async fn root_redirect() -> Redirect {
    Redirect::temporary("/admin")
}

async fn authorize_get(Query(params): Query<AuthorizeParams>) -> Response {
    match validate_authorize(&params) {
        Ok(valid) => render_login_form(&valid, None),
        Err(message) => bad_request(message),
    }
}

async fn authorize_post(
    State(state): State<AppState>,
    connect: Option<ConnectInfo<SocketAddr>>,
    Form(params): Form<AuthorizeParams>,
) -> Response {
    let valid = match validate_authorize(&params) {
        Ok(valid) => valid,
        Err(message) => return bad_request(message),
    };

    let now = now_unix();
    let peer_ip = connect.map(|ConnectInfo(addr)| addr.ip());

    // Throttle brute-force: once an IP has too many recent failures, reject
    // further attempts up front WITHOUT spending an Argon2 verify, so a guessing
    // campaign can't keep the server checking. Keyed per IP (not per user) so one
    // source can't lock out a victim.
    if let Some(ip) = peer_ip
        && !state.throttle.try_begin(ip, now)
    {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed login attempts. Try again later.",
        )
            .into_response();
    }

    let username = params.username.as_deref().unwrap_or_default().to_string();
    let password = params.password.as_deref().unwrap_or_default().to_string();

    // Argon2id verification is CPU-heavy (tens of ms, ~19 MB) and the store
    // takes a lock across a file read: running it inline would block a Tokio
    // worker (a burst of login attempts could starve every other request).
    // Hand it to the blocking pool so the async workers stay free, bounded by
    // CREDENTIAL_VERIFY so a burst can't spike memory. `try_begin` already
    // reserved the throttle slot.
    let _permit = CREDENTIAL_VERIFY
        .acquire()
        .await
        .expect("the credential-verify semaphore is never closed");
    let verify_state = state.clone();
    let verified =
        tokio::task::spawn_blocking(move || verify_state.verify_credentials(&username, &password))
            .await
            .ok()
            .flatten();

    match verified {
        Some(user) => {
            // A correct login clears this IP's failure history, so an earlier
            // run of typos doesn't count against the next real attempt.
            if let Some(ip) = peer_ip {
                state.throttle.clear(ip);
            }
            let code = state.code_store.issue(
                user,
                valid.code_challenge.clone(),
                valid.redirect_uri.clone(),
                now,
                AUTH_CODE_TTL_SECS,
            );
            let location = format!(
                "{}?code={}&state={}",
                valid.redirect_uri,
                percent_encode(&code),
                percent_encode(&valid.state),
            );
            // `location` embeds the client-supplied redirect_uri, so it is NOT
            // guaranteed header-safe (e.g. a loopback URI whose path carries
            // CRLF passes the open-redirect check but is an illegal header
            // value). Build fallibly and reject a bad target rather than
            // panicking the request task.
            match Response::builder()
                .status(StatusCode::FOUND)
                .header(header::LOCATION, location)
                .body(Body::empty())
            {
                Ok(response) => response,
                Err(_) => bad_request("invalid redirect_uri"),
            }
        }
        None => {
            // `try_begin` already recorded this attempt against the window.
            render_login_form(&valid, Some("Incorrect username or password."))
        }
    }
}

#[derive(Deserialize)]
struct TokenParams {
    grant_type: Option<String>,
    code: Option<String>,
    code_verifier: Option<String>,
    redirect_uri: Option<String>,
    client_id: Option<String>,
    refresh_token: Option<String>,
}

#[derive(Serialize)]
struct TokenSuccess {
    access_token: String,
    token_type: &'static str,
    expires_in: u64,
    refresh_token: String,
    scope: String,
}

#[derive(Serialize)]
struct OauthErrorBody {
    error: &'static str,
}

/// A standard OAuth error-response body (RFC 6749 §5.2), e.g.
/// `{"error":"invalid_grant"}`.
fn oauth_error(status: StatusCode, error: &'static str) -> Response {
    (status, Json(OauthErrorBody { error })).into_response()
}

/// Mints a fresh access token for `user` and assembles the success JSON
/// body paired with `refresh_token` (either a brand-new one from the
/// `authorization_code` grant, or a just-rotated one from `refresh_token`).
fn mint_token_pair(state: &AppState, user: UserId, refresh_token: String, now: u64) -> Response {
    let scope = Capability::scopes_to_string(&state.caps_of(user));
    match state.signer.mint(user, &scope, state.access_ttl, now) {
        Ok(access_token) => Json(TokenSuccess {
            access_token,
            token_type: "Bearer",
            expires_in: state.access_ttl,
            refresh_token,
            scope,
        })
        .into_response(),
        Err(_) => oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    }
}

async fn token(State(state): State<AppState>, Form(params): Form<TokenParams>) -> Response {
    let now = now_unix();

    match params.grant_type.as_deref() {
        Some("authorization_code") => {
            let (Some(code), Some(verifier), Some(redirect_uri), Some(client_id)) = (
                non_empty(&params.code),
                non_empty(&params.code_verifier),
                non_empty(&params.redirect_uri),
                non_empty(&params.client_id),
            ) else {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
            };
            // Bind the grant to the client the code was issued to (`/authorize`
            // requires the same id). A code must not be redeemable by a
            // different client.
            if client_id != EXPECTED_CLIENT_ID {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_client");
            }

            let Some(user) = state.code_store.consume(code, verifier, redirect_uri, now) else {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant");
            };

            let refresh_token = match state.issue_refresh(user, now) {
                Ok(token) => token,
                Err(_) => return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
            };

            mint_token_pair(&state, user, refresh_token, now)
        }
        Some("refresh_token") => {
            let Some(refresh_token) = non_empty(&params.refresh_token) else {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
            };

            let Some((user, new_refresh)) = state.rotate_refresh(refresh_token, now) else {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant");
            };

            mint_token_pair(&state, user, new_refresh, now)
        }
        _ => oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type"),
    }
}

#[derive(Deserialize)]
struct RevokeParams {
    token: Option<String>,
    /// RFC 7009 token-type hint. Accepted but unused: `revoke_refresh` just
    /// tries the refresh-token store directly, and this server has no other
    /// token kind worth hinting at.
    #[allow(dead_code)]
    token_type_hint: Option<String>,
}

/// Always `200`, regardless of whether `token` matched anything, RFC 7009
/// §2.2 requires the revocation endpoint not to leak whether a presented
/// token was valid.
async fn revoke(State(state): State<AppState>, Form(params): Form<RevokeParams>) -> StatusCode {
    if let Some(token) = non_empty(&params.token) {
        let _ = state.revoke_refresh(token);
    }
    StatusCode::OK
}

// ---------------------------------------------------------------------------
// POST /admin/api/login: no Authed extractor (it's how the web UI gets a
// token), rate-limited by the same per-IP throttle as /authorize.
// ---------------------------------------------------------------------------

/// The JSON body of `POST /admin/api/login`.
#[derive(serde::Deserialize)]
struct LoginParams {
    /// The login name.
    username: String,
    /// The password.
    password: String,
}

/// `POST /admin/api/login`: first-party, same-origin credential login for the
/// web admin UI. Verifies the username/password and mints the same token pair
/// as `/token`, so the SPA holds a normal bearer token whose scope is the
/// user's capabilities. The desktop client keeps using the OAuth loopback
/// flow; this endpoint is the web UI's equivalent and is rate-limited by the
/// same per-IP throttle as `/authorize`.
async fn login(
    State(state): State<AppState>,
    connect: Option<ConnectInfo<SocketAddr>>,
    Json(params): Json<LoginParams>,
) -> Response {
    let now = now_unix();
    let peer_ip = connect.map(|ConnectInfo(addr)| addr.ip());

    if let Some(ip) = peer_ip
        && !state.throttle.try_begin(ip, now)
    {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": "throttled" })),
        )
            .into_response();
    }

    // Bound concurrent Argon2 work; `try_begin` above already reserved the
    // throttle slot, so a failed verify needs no further `record_failure`.
    let _permit = CREDENTIAL_VERIFY
        .acquire()
        .await
        .expect("the credential-verify semaphore is never closed");
    let verify_state = state.clone();
    let username = params.username.clone();
    let password = params.password.clone();
    let verified =
        tokio::task::spawn_blocking(move || verify_state.verify_credentials(&username, &password))
            .await
            .ok()
            .flatten();

    let Some(user) = verified else {
        return command_error_response(&CommandError::Unauthorized);
    };

    if let Some(ip) = peer_ip {
        state.throttle.clear(ip);
    }

    let refresh_token = match state.issue_refresh(user, now) {
        Ok(token) => token,
        Err(_) => {
            return command_error_response(&CommandError::Other(anyhow::anyhow!(
                "refresh issue failed"
            )));
        }
    };
    mint_token_pair(&state, user, refresh_token, now)
}

/// The JSON body of `POST /admin/api/change-password`.
#[derive(serde::Deserialize)]
struct ChangePasswordParams {
    /// The caller's current password, verified before the change.
    old_password: String,
    /// The replacement password.
    new_password: String,
}

/// `POST /admin/api/change-password`: a logged-in user changes their OWN
/// password. Any authenticated token is accepted (no capability required); the
/// current password is verified first, so a stolen access token alone cannot
/// change the password. Distinct from the `users:manage` admin reset
/// (`user_passwd`), which deliberately does not require the old password.
async fn change_password(
    State(state): State<AppState>,
    auth: Authed,
    Json(params): Json<ChangePasswordParams>,
) -> Response {
    if let Err(e) = crate::command::validate_password(&params.new_password) {
        return command_error_response(&e);
    }

    let user = auth.user;
    let Some(name) = state.name_of(user) else {
        return command_error_response(&CommandError::NotFound);
    };

    // Verify the current password (blocking argon2) off the async worker,
    // mirroring the login handler and bounded by the same semaphore so this
    // authenticated path can't be used to spike Argon2 memory either.
    let _permit = CREDENTIAL_VERIFY
        .acquire()
        .await
        .expect("the credential-verify semaphore is never closed");
    let verify_state = state.clone();
    let old = params.old_password.clone();
    let verified =
        tokio::task::spawn_blocking(move || verify_state.verify_credentials(&name, &old))
            .await
            .ok()
            .flatten();
    if verified != Some(user) {
        return command_error_response(&CommandError::Forbidden(
            "current password is incorrect".to_string(),
        ));
    }

    // Hash and store the new password (blocking argon2) off the worker.
    let set_state = state.clone();
    let new = params.new_password.clone();
    let result = tokio::task::spawn_blocking(move || set_state.set_password(user, &new)).await;
    match result {
        Ok(Ok(true)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "output": "done" })),
        )
            .into_response(),
        Ok(Ok(false)) => command_error_response(&CommandError::NotFound),
        _ => command_error_response(&CommandError::Other(anyhow::anyhow!(
            "failed to set password"
        ))),
    }
}

// ---------------------------------------------------------------------------
// POST /admin/api/command: auth required, capability-gated per command
// ---------------------------------------------------------------------------

/// Map a [`CommandError`] to an HTTP response: the documented status plus a
/// `{"error": "..."}` JSON body. `Other` is an opaque `500` (no internals
/// leaked), matching the `/v0` posture.
fn command_error_response(error: &CommandError) -> Response {
    let (status, message) = match error {
        CommandError::BadRequest(m) => (StatusCode::BAD_REQUEST, m.clone()),
        CommandError::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized".to_string()),
        CommandError::Forbidden(message) => (StatusCode::FORBIDDEN, message.clone()),
        CommandError::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
        CommandError::Conflict(m) => (StatusCode::CONFLICT, m.clone()),
        CommandError::Other(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "server error".to_string(),
        ),
    };
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

/// `POST /admin/api/command`: execute one `AdminCommand` carried as a JSON
/// body, gated on the caller token's capabilities. The single HTTP door into
/// the command layer; the CLI is the other.
///
/// `cmd.run` is synchronous and, for `Rescan`, runs a seconds-to-minutes
/// library scan (user-add/passwd's argon2 hashing is similarly blocking but
/// cheap), so it is offloaded to the blocking pool rather than run directly
/// on this async handler's tokio worker. `authorize` stays on the worker,
/// it is cheap and needs `auth.caps` before it moves into the closure.
async fn admin_command(
    State(state): State<AppState>,
    auth: Authed,
    Json(cmd): Json<AdminCommand>,
) -> Response {
    if let Err(error) = authorize(&cmd, &auth.caps) {
        return command_error_response(&error);
    }
    let services = state.services.clone();
    let roots = state.roots.clone();
    let metrics = state.metrics.clone();
    let actor = Actor::User {
        id: auth.user,
        caps: auth.caps,
    };
    let result = tokio::task::spawn_blocking(move || {
        let ctx = Ctx {
            users: &services.users,
            actor,
            rescan: Some(&services.index),
            roots: Some(roots.as_ref()),
            metrics: Some(&metrics),
        };
        cmd.run(&ctx)
    })
    .await;
    match result {
        Ok(Ok(output)) => (StatusCode::OK, Json(output)).into_response(),
        Ok(Err(error)) => command_error_response(&error),
        Err(_join) => command_error_response(&CommandError::Other(anyhow::anyhow!(
            "admin command task failed"
        ))),
    }
}

// ---------------------------------------------------------------------------
// POST /admin/api/upload: auth required, `library:upload` capability-gated
// ---------------------------------------------------------------------------

/// Cap on the `root` multipart text field. This field is a single filesystem
/// path, never user-paste scale; a few KiB is generous headroom. Enforced by
/// reading it via `chunk()` in a bounded loop (see [`read_bounded_root_field`])
/// rather than `field.text()`, which buffers the whole field unconditionally.
/// The route's `DefaultBodyLimit` is sized for the `file` field's own stream
/// cap, so this field needs its own small bound rather than riding on that.
const MAX_ROOT_FIELD_BYTES: usize = 4096;

/// `POST /admin/api/upload` (multipart/form-data): ingest an uploaded audio
/// file into a managed root. Requires the `library:upload` capability. The
/// file field's name is reduced to a bare filename before use, checked for
/// unsafe characters, then checked against the audio-extension allowlist
/// BEFORE any bytes are spooled (so a non-audio upload fails fast rather than
/// streaming up to the size cap to disk first); the bytes are then streamed
/// to a temp file under a size cap; then the `Upload` command places and
/// indexes it (re-checking the extension and filename, defense in depth). The
/// temp file is removed on any failure. The route carries its own
/// `DefaultBodyLimit` (see [`router`]) sized to the `file` field's stream cap
/// plus slack, so this handler's own `MAX_UPLOAD_BYTES`/[`MAX_ROOT_FIELD_BYTES`]
/// checks are the real gates, not axum's much smaller implicit default. Any
/// field other than `root`/`file` is rejected outright (never read into
/// memory), and the `root` field itself is read bounded, so neither can become
/// an OOM vector now that the route accepts a multi-gigabyte body.
async fn upload(State(state): State<AppState>, auth: Authed, mut multipart: Multipart) -> Response {
    if !Capability::grants(&auth.caps, Capability::LibraryUpload) {
        return command_error_response(&CommandError::Forbidden(format!(
            "requires capability {}",
            Capability::LibraryUpload.scope()
        )));
    }

    // Find the file field and an optional `root` text field.
    let mut root: Option<std::path::PathBuf> = None;
    let mut subpath: Option<std::path::PathBuf> = None;
    let mut rescan = true;
    let mut spooled: Option<(std::path::PathBuf, tempfile::TempDir)> = None;
    loop {
        let mut field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(_) => {
                return command_error_response(&CommandError::BadRequest(
                    "malformed multipart".into(),
                ));
            }
        };
        match field.name() {
            Some("root") => {
                let text = match read_bounded_root_field(&mut field).await {
                    Ok(text) => text,
                    Err(resp) => return resp,
                };
                if !text.is_empty() {
                    root = Some(std::path::PathBuf::from(text));
                }
            }
            Some("subpath") => {
                let text = match read_bounded_root_field(&mut field).await {
                    Ok(text) => text,
                    Err(resp) => return resp,
                };
                if !text.is_empty() {
                    subpath = Some(std::path::PathBuf::from(text));
                }
            }
            Some("rescan") => {
                let text = match read_bounded_root_field(&mut field).await {
                    Ok(text) => text,
                    Err(resp) => return resp,
                };
                // Default on; only an explicit "false" defers the rescan (used by
                // the admin UI for every file in a batch, which then rescans once).
                rescan = text != "false";
            }
            Some("file") => {
                // Reduce the client filename to a single safe component: this
                // is the real traversal guard, the name comes from the client.
                let name = field
                    .file_name()
                    .map(|n| {
                        std::path::Path::new(n)
                            .file_name()
                            .and_then(|c| c.to_str())
                            .unwrap_or("")
                            .to_string()
                    })
                    .filter(|n| !n.is_empty() && n != "." && n != "..");
                let Some(name) = name else {
                    return command_error_response(&CommandError::BadRequest(
                        "missing or invalid file name".into(),
                    ));
                };
                // Reject an NTFS alternate-data-stream colon or a control
                // character BEFORE this name is ever used to create a temp
                // file: not a traversal (the name is already a single
                // component), but a surprising on-disk entry otherwise.
                if crate::command::has_unsafe_filename_chars(&name) {
                    return command_error_response(&CommandError::BadRequest(
                        "invalid file name".into(),
                    ));
                }
                // Reject an unsupported extension BEFORE spooling the body:
                // without this, a rejected upload would stream up to
                // MAX_UPLOAD_BYTES to disk before the `Upload` command's own
                // (still-kept, defense in depth) extension check ever ran. Same
                // allowlist both places: audio plus companion art/lyrics/cue, so
                // a whole album folder (tracks + scans + .lrc) uploads intact.
                if !crate::command::is_uploadable_ext(std::path::Path::new(&name)) {
                    return command_error_response(&CommandError::BadRequest(
                        "unsupported file type".into(),
                    ));
                }
                // Stream to a temp dir file named `name`, capped at MAX_UPLOAD_BYTES.
                match spool_capped(field, &name).await {
                    Ok(pair) => spooled = Some(pair),
                    Err(resp) => return resp,
                }
            }
            _ => {
                // Do NOT `field.bytes().await` this: that buffers the whole
                // field unconditionally, and with the route's big body limit
                // now in place, an unknown field is otherwise an OOM vector.
                // The `file` and `root` fields are the only expected ones.
                return command_error_response(&CommandError::BadRequest(
                    "unexpected field".into(),
                ));
            }
        }
    }

    let Some((source, _tmp)) = spooled else {
        return command_error_response(&CommandError::BadRequest("no file field".into()));
    };

    // Run the Upload command off the async worker (the move + rescan block),
    // as the authenticated user (matching `admin_command`), not an
    // over-privileged implicit operator.
    let services = state.services.clone();
    let roots = state.roots.clone();
    let metrics = state.metrics.clone();
    let cmd = AdminCommand::Upload {
        source,
        root,
        subpath,
        rescan,
    };
    let actor = Actor::User {
        id: auth.user,
        caps: auth.caps,
    };
    let result = tokio::task::spawn_blocking(move || {
        let ctx = Ctx {
            users: &services.users,
            actor,
            rescan: Some(&services.index),
            roots: Some(roots.as_ref()),
            metrics: Some(&metrics),
        };
        cmd.run(&ctx)
    })
    .await;
    // `_tmp` (the TempDir) is dropped here, cleaning the spooled file up after
    // the move (and on every earlier return above).
    match result {
        Ok(Ok(output)) => (StatusCode::OK, Json(output)).into_response(),
        Ok(Err(e)) => command_error_response(&e),
        Err(_) => {
            command_error_response(&CommandError::Other(anyhow::anyhow!("upload task failed")))
        }
    }
}

/// Stream `field` to a fresh temp dir as `name`, aborting with `413` if it
/// exceeds [`crate::command::MAX_UPLOAD_BYTES`]. Returns the spooled path and
/// its owning `TempDir` (kept alive until the caller finishes moving the file
/// out; dropping it removes the spooled file, so every error path here and in
/// the caller cleans up).
async fn spool_capped(
    mut field: axum::extract::multipart::Field<'_>,
    name: &str,
) -> Result<(std::path::PathBuf, tempfile::TempDir), Response> {
    use tokio::io::AsyncWriteExt;
    let dir =
        tempfile::tempdir().map_err(|e| command_error_response(&CommandError::Other(e.into())))?;
    let path = dir.path().join(name);
    let mut file = tokio::fs::File::create(&path)
        .await
        .map_err(|e| command_error_response(&CommandError::Other(e.into())))?;
    let mut total: u64 = 0;
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                total += chunk.len() as u64;
                if total > crate::command::MAX_UPLOAD_BYTES {
                    return Err((
                        StatusCode::PAYLOAD_TOO_LARGE,
                        axum::Json(serde_json::json!({"error": "file too large"})),
                    )
                        .into_response());
                }
                if file.write_all(&chunk).await.is_err() {
                    return Err(command_error_response(&CommandError::Other(
                        anyhow::anyhow!("write failed"),
                    )));
                }
            }
            Ok(None) => break,
            Err(_) => {
                return Err(command_error_response(&CommandError::BadRequest(
                    "upload stream error".into(),
                )));
            }
        }
    }
    if file.flush().await.is_err() {
        return Err(command_error_response(&CommandError::Other(
            anyhow::anyhow!("flush failed"),
        )));
    }
    Ok((path, dir))
}

/// Read the `root` multipart field's whole value into a `String`, bounded at
/// [`MAX_ROOT_FIELD_BYTES`]: unlike `field.text()`/`field.bytes()` (which
/// buffer the entire field unconditionally, however large), this reads via
/// `chunk()` in a loop and bails with a `400` the moment the accumulated size
/// would exceed the cap. Non-UTF-8 bytes are replaced (lossy), this field is
/// a filesystem path, never meaningfully binary.
async fn read_bounded_root_field(
    field: &mut axum::extract::multipart::Field<'_>,
) -> Result<String, Response> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                if buf.len() + chunk.len() > MAX_ROOT_FIELD_BYTES {
                    return Err(command_error_response(&CommandError::BadRequest(
                        "root field too large".into(),
                    )));
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => {
                return Err(command_error_response(&CommandError::BadRequest(
                    "upload stream error".into(),
                )));
            }
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

// ---------------------------------------------------------------------------
// GET /admin/api/library/*: read-only catalog browser, gated on library:manage
// ---------------------------------------------------------------------------

/// Reject a caller lacking `library:manage` with a `403`, mirroring the upload
/// handler's gate. Returns the rejection to short-circuit with, or `None` when
/// the caller is permitted.
fn require_library_manage(auth: &Authed) -> Option<Response> {
    if Capability::grants(&auth.caps, Capability::LibraryManage) {
        None
    } else {
        Some(command_error_response(&CommandError::Forbidden(format!(
            "requires capability {}",
            Capability::LibraryManage.scope()
        ))))
    }
}

#[derive(Deserialize)]
struct LibrarySearchParams {
    q: Option<String>,
    limit: Option<usize>,
}

/// `GET /admin/api/library/search?q=&limit=`: grouped track/album/artist search.
/// The catalog read runs on the blocking pool (it materializes track views).
async fn library_search(
    State(state): State<AppState>,
    auth: Authed,
    Query(params): Query<LibrarySearchParams>,
) -> Response {
    if let Some(reject) = require_library_manage(&auth) {
        return reject;
    }
    let snapshot = state.index.snapshot();
    let query = params.q.unwrap_or_default();
    let limit = crate::query::clamp_limit(params.limit);
    match tokio::task::spawn_blocking(move || {
        crate::query::LibraryQuery::new(&snapshot).search(&query, limit)
    })
    .await
    {
        Ok(results) => Json(results).into_response(),
        Err(_) => {
            command_error_response(&CommandError::Other(anyhow::anyhow!("search task failed")))
        }
    }
}

#[derive(Deserialize)]
struct LibraryPageParams {
    limit: Option<usize>,
    offset: Option<usize>,
}

/// `GET /admin/api/library/albums?limit=&offset=`: paged album summaries.
/// `GET /admin/api/library/stats`: aggregate library-content counts (tracks,
/// albums, artists, genres, total duration) plus the current index version, for
/// the dashboard's "usage" panel. `library:manage`-gated like the rest of the
/// browser's read endpoints.
async fn library_stats(State(state): State<AppState>, auth: Authed) -> Response {
    if let Some(reject) = require_library_manage(&auth) {
        return reject;
    }
    let version = state.services.index.version().0;
    let snapshot = state.index.snapshot();
    match tokio::task::spawn_blocking(move || {
        crate::query::LibraryQuery::new(&snapshot).stats(version)
    })
    .await
    {
        Ok(stats) => Json(stats).into_response(),
        Err(_) => {
            command_error_response(&CommandError::Other(anyhow::anyhow!("stats task failed")))
        }
    }
}

async fn library_albums(
    State(state): State<AppState>,
    auth: Authed,
    Query(params): Query<LibraryPageParams>,
) -> Response {
    if let Some(reject) = require_library_manage(&auth) {
        return reject;
    }
    let snapshot = state.index.snapshot();
    let limit = crate::query::clamp_album_limit(params.limit);
    let offset = params.offset.unwrap_or(0);
    match tokio::task::spawn_blocking(move || {
        crate::query::LibraryQuery::new(&snapshot).albums(limit, offset)
    })
    .await
    {
        Ok(albums) => Json(albums).into_response(),
        Err(_) => {
            command_error_response(&CommandError::Other(anyhow::anyhow!("albums task failed")))
        }
    }
}

/// `GET /admin/api/library/albums/:id`: one album's detail + tracks, or `404`.
async fn library_album(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<u32>,
) -> Response {
    if let Some(reject) = require_library_manage(&auth) {
        return reject;
    }
    let snapshot = state.index.snapshot();
    match tokio::task::spawn_blocking(move || crate::query::LibraryQuery::new(&snapshot).album(id))
        .await
    {
        Ok(Some(album)) => Json(album).into_response(),
        Ok(None) => command_error_response(&CommandError::NotFound),
        Err(_) => {
            command_error_response(&CommandError::Other(anyhow::anyhow!("album task failed")))
        }
    }
}

/// `GET /admin/api/library/tracks/:id`: one track's full detail, or `404`.
async fn library_track(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<u32>,
) -> Response {
    if let Some(reject) = require_library_manage(&auth) {
        return reject;
    }
    let snapshot = state.index.snapshot();
    match tokio::task::spawn_blocking(move || crate::query::LibraryQuery::new(&snapshot).track(id))
        .await
    {
        Ok(Some(track)) => Json(track).into_response(),
        Ok(None) => command_error_response(&CommandError::NotFound),
        Err(_) => {
            command_error_response(&CommandError::Other(anyhow::anyhow!("track task failed")))
        }
    }
}

/// `DELETE /admin/api/library/albums/:id`: delete every file of the album with
/// catalog key `id` (its member tracks, plus owned sidecar art/lyrics/cue in any
/// directory the album fully vacates), prune the emptied directories, then
/// rescan. `library:manage`-gated. `404` when no indexed track carries that
/// album key. The id is mapped to concrete paths HERE, through the live index,
/// and handed to the `LibraryRemove` command, which re-validates every path is
/// inside a managed root (defense in depth) before deleting.
async fn library_album_delete(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<u32>,
) -> Response {
    if let Some(reject) = require_library_manage(&auth) {
        return reject;
    }
    let snapshot = state.index.snapshot();
    let services = state.services.clone();
    let roots = state.roots.clone();
    let metrics = state.metrics.clone();
    let actor = Actor::User {
        id: auth.user,
        caps: auth.caps,
    };
    // Resolve + delete off the async worker: resolving reads the catalog and the
    // album directories (for sidecar cleanup), and the delete itself ends in a
    // seconds-to-minutes rescan, so neither belongs on a tokio worker.
    let result = tokio::task::spawn_blocking(move || {
        let paths = resolve_album_files(&snapshot, id);
        if paths.is_empty() {
            return Err(CommandError::NotFound);
        }
        let ctx = Ctx {
            users: &services.users,
            actor,
            rescan: Some(&services.index),
            roots: Some(roots.as_ref()),
            metrics: Some(&metrics),
        };
        AdminCommand::LibraryRemove { paths }.run(&ctx)
    })
    .await;
    match result {
        Ok(Ok(output)) => (StatusCode::OK, Json(output)).into_response(),
        Ok(Err(error)) => command_error_response(&error),
        Err(_) => command_error_response(&CommandError::Other(anyhow::anyhow!(
            "album delete task failed"
        ))),
    }
}

/// `DELETE /admin/api/library/tracks/:id`: delete the single file backing track
/// `id`, prune its directory if that empties it, then rescan. `library:manage`-
/// gated. `404` when `id` is unknown (or has no local path). Unlike an album
/// delete this never touches sibling companion files: removing one track must
/// not take the album's shared cover.
async fn library_track_delete(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<u32>,
) -> Response {
    if let Some(reject) = require_library_manage(&auth) {
        return reject;
    }
    let snapshot = state.index.snapshot();
    let services = state.services.clone();
    let roots = state.roots.clone();
    let metrics = state.metrics.clone();
    let actor = Actor::User {
        id: auth.user,
        caps: auth.caps,
    };
    let result = tokio::task::spawn_blocking(move || {
        use crate::domain::ports::IndexPort;
        let Some(path) = snapshot.locate(id) else {
            return Err(CommandError::NotFound);
        };
        let ctx = Ctx {
            users: &services.users,
            actor,
            rescan: Some(&services.index),
            roots: Some(roots.as_ref()),
            metrics: Some(&metrics),
        };
        AdminCommand::LibraryRemove { paths: vec![path] }.run(&ctx)
    })
    .await;
    match result {
        Ok(Ok(output)) => (StatusCode::OK, Json(output)).into_response(),
        Ok(Err(error)) => command_error_response(&error),
        Err(_) => command_error_response(&CommandError::Other(anyhow::anyhow!(
            "track delete task failed"
        ))),
    }
}

/// Resolve every file to delete for an album: each member track's current path
/// (via [`IndexPort::locate`](crate::domain::ports::IndexPort::locate)), plus
/// owned companion files (art/lyrics/cue) in any directory the album fully
/// vacates. A directory is "owned" only when every indexed audio file in it
/// belongs to this album, so a shared folder never loses a companion that a
/// staying track still needs. Returns empty when the key matches no track, which
/// the caller maps to `404`.
fn resolve_album_files(index: &crate::index::CoreIndex, album_key: u32) -> Vec<std::path::PathBuf> {
    use crate::domain::ports::IndexPort;
    let mut audio: Vec<std::path::PathBuf> = index
        .track_views()
        .iter()
        .filter(|t| t.album_key == album_key)
        .filter_map(|t| index.locate(t.id))
        .collect();
    audio.sort();
    audio.dedup();
    if audio.is_empty() {
        return Vec::new();
    }
    let audio_set: std::collections::HashSet<std::path::PathBuf> = audio.iter().cloned().collect();
    let all_audio = index.path_ids();
    let mut dirs: Vec<std::path::PathBuf> = audio
        .iter()
        .filter_map(|p| p.parent().map(std::path::Path::to_path_buf))
        .collect();
    dirs.sort();
    dirs.dedup();
    let mut paths = audio.clone();
    for dir in dirs {
        let dir_owned = all_audio
            .keys()
            .filter(|p| p.parent() == Some(dir.as_path()))
            .all(|p| audio_set.contains(p));
        if !dir_owned {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file()
                    && crate::command::is_uploadable_ext(&p)
                    && !crate::command::is_audio_ext(&p)
                {
                    paths.push(p);
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

#[derive(Deserialize)]
struct LibraryFoldersParams {
    path: Option<String>,
}

/// `GET /admin/api/library/folders?path=`: one directory level inside a managed
/// root (the roots themselves when `path` is absent). `400` when `path` escapes.
async fn library_folders(
    State(state): State<AppState>,
    auth: Authed,
    Query(params): Query<LibraryFoldersParams>,
) -> Response {
    if let Some(reject) = require_library_manage(&auth) {
        return reject;
    }
    let snapshot = state.index.snapshot();
    let roots = crate::roots::RootsPort::list(state.roots.as_ref());
    let path = params.path.map(std::path::PathBuf::from);
    match tokio::task::spawn_blocking(move || {
        crate::query::list_folder(&roots, path.as_deref(), &snapshot)
    })
    .await
    {
        Ok(Ok(entries)) => Json(entries).into_response(),
        Ok(Err(crate::query::FolderError::Outside)) => command_error_response(
            &CommandError::BadRequest("path is not within a managed root".into()),
        ),
        Ok(Err(crate::query::FolderError::Io(_))) => command_error_response(&CommandError::Other(
            anyhow::anyhow!("could not read folder"),
        )),
        Err(_) => {
            command_error_response(&CommandError::Other(anyhow::anyhow!("folders task failed")))
        }
    }
}

#[cfg(test)]
mod thumbnail_tests {
    use super::*;

    /// A valid 1×1 PNG (decodes; thumbnails to a tiny JPEG).
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    /// Standard IEEE CRC-32 (PNG chunk CRC).
    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// A structurally valid PNG header declaring 40000×40000 (1.6 Gpx): a
    /// decompression bomb a few dozen bytes on the wire that would allocate
    /// gigabytes if decoded. The decoder must reject it under `image::Limits`.
    fn bomb_png() -> Vec<u8> {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&40_000u32.to_be_bytes());
        ihdr.extend_from_slice(&40_000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB
        let mut p = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        p.extend_from_slice(&13u32.to_be_bytes());
        p.extend_from_slice(&ihdr);
        p.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        p.extend_from_slice(&0u32.to_be_bytes());
        p.extend_from_slice(b"IEND");
        p.extend_from_slice(&crc32(b"IEND").to_be_bytes());
        p
    }

    #[test]
    fn encode_thumbnail_turns_a_valid_image_into_a_jpeg() {
        let jpeg = encode_thumbnail(PNG_1X1, 256).expect("a valid PNG thumbnails");
        assert_eq!(
            &jpeg[..2],
            &[0xFF, 0xD8],
            "a JPEG starts with the SOI marker"
        );
    }

    #[test]
    fn encode_thumbnail_rejects_oversize_input() {
        // One byte over the input cap: rejected before any decode.
        let oversize = vec![0u8; (THUMB_MAX_INPUT_BYTES + 1) as usize];
        assert!(encode_thumbnail(&oversize, 256).is_err());
    }

    #[test]
    fn encode_thumbnail_rejects_a_decompression_bomb() {
        // A tiny input declaring a 1.6 Gpx image is rejected by the decode limits,
        // never allocated.
        assert!(encode_thumbnail(&bomb_png(), 256).is_err());
    }

    #[test]
    fn read_bounded_via_port_caps_the_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.bin");
        std::fs::write(&path, vec![0u8; 1000]).unwrap();

        // A limit below the file size: rejected as Unprocessable, never buffered whole.
        assert_eq!(
            read_bounded_via_port(&FsMedia, &path, 100),
            Err(ThumbError::Unprocessable),
        );
        // A limit at/above the file size: the whole file comes back.
        assert_eq!(
            read_bounded_via_port(&FsMedia, &path, 2000).map(|b| b.len()),
            Ok(1000),
        );
        // A missing file is Gone (a 404), not Unprocessable.
        assert_eq!(
            read_bounded_via_port(&FsMedia, &dir.path().join("nope.bin"), 2000),
            Err(ThumbError::Gone),
        );
    }

    #[test]
    fn snap_thumb_size_snaps_to_the_ladder() {
        assert_eq!(snap_thumb_size(None), 256);
        assert_eq!(snap_thumb_size(Some(200)), 256);
        assert_eq!(snap_thumb_size(Some(100)), 128);
        assert_eq!(snap_thumb_size(Some(5000)), 1024);
        assert_eq!(snap_thumb_size(Some(512)), 512);
    }

    #[test]
    fn parse_range_handles_open_and_suffix_forms() {
        assert!(matches!(
            parse_range("bytes=10-99"),
            Some(RangeSpec::FromStart {
                start: 10,
                end: Some(99)
            })
        ));
        assert!(matches!(
            parse_range("bytes=10-"),
            Some(RangeSpec::FromStart {
                start: 10,
                end: None
            })
        ));
        assert!(matches!(
            parse_range("bytes=-128"),
            Some(RangeSpec::Suffix(128))
        ));
        assert!(parse_range("bytes=-").is_none());
        assert!(parse_range("garbage").is_none());
    }
}
