//! The embedded admin single-page app, served at `/admin`.
//!
//! The React build in `admin-ui/dist/` is embedded with `rust-embed`. In a
//! release build the files are baked into the binary; in a debug build they are
//! read from disk at runtime (so a rebuilt `dist/` is picked up without
//! recompiling), with the folder path pinned to the crate directory via
//! `$CARGO_MANIFEST_DIR`. `allow_missing` lets the crate compile when `dist/`
//! has not been built yet (a fresh checkout, or a Rust-only contributor who
//! never runs the Node build); such a server simply serves the placeholder.

use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::Response;
use rust_embed::RustEmbed;

/// The embedded `admin-ui/dist/` tree. `allow_missing` keeps compilation green
/// when the directory is absent.
#[derive(RustEmbed)]
#[folder = "$CARGO_MANIFEST_DIR/admin-ui/dist/"]
#[allow_missing = true]
struct Dist;

/// A source of built UI assets, keyed by path relative to `dist/`
/// (e.g. `index.html`, `assets/app.abc123.js`). Abstracted so the serving
/// logic is unit-testable with an injected map, independent of a real build.
pub trait AssetSource {
    /// Return the bytes for `path`, or `None` if absent.
    fn get(&self, path: &str) -> Option<Vec<u8>>;
}

/// The production asset source: the embedded (release) or on-disk (debug) tree.
pub struct EmbeddedAssets;

impl AssetSource for EmbeddedAssets {
    fn get(&self, path: &str) -> Option<Vec<u8>> {
        Dist::get(path).map(|f| f.data.into_owned())
    }
}

/// Does this request path point at a concrete file (has an extension in its
/// last segment)? Such a path, when absent, is a real 404; an extension-less
/// path is treated as a client-side route and gets `index.html`.
fn looks_like_file(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|seg| seg.contains('.'))
}

/// Guess a content type from a file extension. Covers what a Vite build emits.
fn content_type_for(path: &str) -> &'static str {
    match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript",
        Some("css") => "text/css",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("map") => "application/json",
        _ => "application/octet-stream",
    }
}

/// A Vite build names content-addressed assets `name.[hash].ext`, which are
/// safe to cache forever. `index.html` and extension-less routes are never
/// cached (they must reflect a new deploy immediately).
fn is_immutable_asset(path: &str) -> bool {
    path.starts_with("assets/")
}

fn response(status: StatusCode, content_type: &str, cache: &str, body: Vec<u8>) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, cache)
        .body(Body::from(body))
        .expect("static response builds")
}

/// Serve a request for the admin UI. `path` is the full request path.
///
/// - Non-`/admin` paths: `404` (the router's fallback also catches genuinely
///   unknown API paths; those should not get HTML).
/// - `/admin` or `/admin/`: `index.html` (`no-cache`), or `503` if unbuilt.
/// - `/admin/assets/...`: the asset with an `immutable` cache, or `404`.
/// - any other `/admin/...` with a file-like last segment: the asset, else `404`.
/// - any other extension-less `/admin/...`: `index.html` (SPA deep link).
pub fn serve(path: &str, assets: &impl AssetSource) -> Response {
    let Some(rest) = path
        .strip_prefix("/admin")
        .filter(|r| r.is_empty() || r.starts_with('/'))
    else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::empty())
            .expect("empty response builds");
    };
    let rel = rest.trim_start_matches('/');

    if !rel.is_empty() {
        if let Some(bytes) = assets.get(rel) {
            let cache = if is_immutable_asset(rel) {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };
            return response(StatusCode::OK, content_type_for(rel), cache, bytes);
        }
        if looks_like_file(rel) {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Body::empty())
                .expect("empty response builds");
        }
    }

    // index.html: the app shell for `/admin` and every client-side route.
    match assets.get("index.html") {
        Some(html) => response(StatusCode::OK, "text/html; charset=utf-8", "no-cache", html),
        None => response(
            StatusCode::SERVICE_UNAVAILABLE,
            "text/html; charset=utf-8",
            "no-cache",
            b"<!doctype html><title>Soul Audio Server</title><p>Admin UI not built. Run <code>cargo xtask build-admin-ui</code>.".to_vec(),
        ),
    }
}

/// The axum fallback handler: serves the admin UI for `/admin*`, else `404`.
pub async fn fallback(uri: axum::http::Uri) -> Response {
    serve(uri.path(), &EmbeddedAssets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::http::{StatusCode, header};
    use std::collections::HashMap;

    struct FakeAssets(HashMap<String, Vec<u8>>);
    impl AssetSource for FakeAssets {
        fn get(&self, path: &str) -> Option<Vec<u8>> {
            self.0.get(path).cloned()
        }
    }

    fn fixture() -> FakeAssets {
        let mut m = HashMap::new();
        m.insert(
            "index.html".to_string(),
            b"<!doctype html><title>x</title>".to_vec(),
        );
        m.insert(
            "assets/app.abc123.js".to_string(),
            b"console.log(1)".to_vec(),
        );
        FakeAssets(m)
    }

    async fn body_string(resp: Response) -> (StatusCode, String, Option<String>) {
        let status = resp.status();
        let cache = resp
            .headers()
            .get(header::CACHE_CONTROL)
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).to_string(), cache)
    }

    #[tokio::test]
    async fn root_serves_index_no_cache() {
        let (status, body, cache) = body_string(serve("/admin", &fixture())).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("<!doctype html>"));
        assert_eq!(cache.as_deref(), Some("no-cache"));
    }

    #[tokio::test]
    async fn hashed_asset_is_immutable_with_mime() {
        let resp = serve("/admin/assets/app.abc123.js", &fixture());
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/javascript",
        );
        assert_eq!(
            resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable",
        );
    }

    #[tokio::test]
    async fn unknown_deep_link_falls_back_to_index() {
        // A client-side route with no file extension: serve index.html so the
        // SPA router can handle it (status 200, not 404).
        let (status, body, cache) = body_string(serve("/admin/users", &fixture())).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("<!doctype html>"));
        assert_eq!(cache.as_deref(), Some("no-cache"));
    }

    #[tokio::test]
    async fn missing_asset_with_extension_is_404() {
        // A request that looks like a static file but is absent is a real 404,
        // not an index.html fallback (avoids masking broken asset URLs).
        let resp = serve("/admin/assets/missing.deadbeef.js", &fixture());
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn index_missing_is_503_placeholder() {
        let empty = FakeAssets(HashMap::new());
        let resp = serve("/admin", &empty);
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn non_admin_path_is_404() {
        let resp = serve("/nope", &fixture());
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn admin_prefix_boundary_is_404() {
        // "/administrators" shares the "/admin" prefix but is not an "/admin"
        // path; strip_prefix alone would leave "istrators" and fall through to
        // the SPA shell. Only an exact "/admin" or an "/admin/..." path matches.
        let resp = serve("/administrators", &fixture());
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}
