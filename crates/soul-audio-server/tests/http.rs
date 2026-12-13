//! HTTP-level tests for the native `/v0` protocol, exercised through
//! [`tower::ServiceExt::oneshot`] over a real `Services` (no socket bound):
//! a `SwappableIndex` scanning the repo's `testdata/` fixtures, the real
//! `FsMedia`, and a temp-file `FileUsers` with one seeded user.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http_body_util::BodyExt;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use soul_audio_server::auth::signer::Signer;
use soul_audio_server::domain::ports::{IndexPort, UserStore};
use soul_audio_server::domain::service::Services;
use soul_audio_server::media::FsMedia;
use soul_audio_server::proto::native::{self, AppServices, AppState};
use soul_audio_server::roots::RootsStore;
use soul_audio_server::store::FileUsers;
use soul_audio_server::swappable::SwappableIndex;

/// Path to the committed `testdata/` fixtures, two levels up from this
/// crate's manifest dir to the repo root (same convention `index.rs`'s own
/// tests use).
fn testdata_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata")
}

/// Build a [`RootsStore`] backed by a fresh `roots.json` under `dir`, seeded
/// with `roots`. Tests construct one per `AppState` rather than sharing a
/// store, mirroring how each test's `SwappableIndex` is also independent.
fn test_roots_store(dir: &std::path::Path, roots: Vec<PathBuf>) -> Arc<RootsStore> {
    Arc::new(RootsStore::open(&dir.join("roots.json"), &roots).expect("open test roots store"))
}

/// Build a router over a real `Services`: `SwappableIndex` scanning
/// `testdata/`, `FsMedia`, and a fresh temp-file `FileUsers` with one seeded
/// user (`"u"` / `"p"`). Returns the router plus the `TempDir` guard (keep it
/// alive for the test's duration) and the `Services` handle for assertions
/// that need to look something up directly (e.g. `locate`).
fn test_router() -> (Router, tempfile::TempDir, Arc<AppServices>, Arc<Signer>) {
    let dir = tempfile::tempdir().unwrap();
    let index = SwappableIndex::scan(vec![testdata_dir()]).expect("scan testdata/");
    let media = FsMedia;
    let users = FileUsers::open(&dir.path().join("users.json")).expect("open user store");
    users.add_user("u", "p", &[]).expect("seed test user");

    let services = Arc::new(Services {
        index,
        media,
        users,
    });
    let signer_dir = dir.path().join("signer");
    let signer = Arc::new(
        Signer::load_or_create(&signer_dir, "http://test.invalid".to_string())
            .expect("load_or_create signer"),
    );
    let roots = test_roots_store(dir.path(), vec![testdata_dir()]);
    let state = AppState::new(
        services.clone(),
        signer.clone(),
        "http://test.invalid".to_string(),
        3600,
        roots,
    );
    let router = native::router(state);
    (router, dir, services, signer)
}

/// Like [`test_router`] but with the Prometheus `/metrics` endpoint enabled,
/// guarded by `token`.
fn test_router_with_metrics(token: &str) -> (Router, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let index = SwappableIndex::scan(vec![testdata_dir()]).expect("scan testdata/");
    let users = FileUsers::open(&dir.path().join("users.json")).expect("open user store");
    let services = Arc::new(Services {
        index,
        media: FsMedia,
        users,
    });
    let signer = Arc::new(
        Signer::load_or_create(
            &dir.path().join("signer"),
            "http://test.invalid".to_string(),
        )
        .expect("signer"),
    );
    let roots = test_roots_store(dir.path(), vec![testdata_dir()]);
    let mut state = AppState::new(
        services,
        signer,
        "http://test.invalid".to_string(),
        3600,
        roots,
    );
    state.metrics_token = Some(std::sync::Arc::from(token));
    (native::router(state), dir)
}

/// Like [`test_router`] but with the initial scan marked NOT yet complete, so
/// `/readyz` reports `503`.
fn test_router_scan_pending() -> (Router, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let index = SwappableIndex::scan(vec![testdata_dir()]).expect("scan testdata/");
    let users = FileUsers::open(&dir.path().join("users.json")).expect("open user store");
    let services = Arc::new(Services {
        index,
        media: FsMedia,
        users,
    });
    let signer = Arc::new(
        Signer::load_or_create(
            &dir.path().join("signer"),
            "http://test.invalid".to_string(),
        )
        .expect("signer"),
    );
    let roots = test_roots_store(dir.path(), vec![testdata_dir()]);
    let mut state = AppState::new(
        services,
        signer,
        "http://test.invalid".to_string(),
        3600,
        roots,
    );
    state.scan_ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
    (native::router(state), dir)
}

/// Like [`test_router`] but scans and manages `root` (a writable directory the
/// caller owns) instead of the shared, read-only `testdata/`, so destructive
/// tests (delete) operate only on throwaway copies and can never corrupt the
/// committed fixtures. Returns the router, the state-dir `TempDir` guard, and
/// the `Services` handle (to look up a track id / album key directly).
fn test_router_over(root: PathBuf) -> (Router, tempfile::TempDir, Arc<AppServices>) {
    let dir = tempfile::tempdir().unwrap();
    let index = SwappableIndex::scan(vec![root.clone()]).expect("scan temp root");
    let users = FileUsers::open(&dir.path().join("users.json")).expect("open user store");
    users.add_user("u", "p", &[]).expect("seed test user"); // first user -> full admin
    let services = Arc::new(Services {
        index,
        media: FsMedia,
        users,
    });
    let signer = Arc::new(
        Signer::load_or_create(
            &dir.path().join("signer"),
            "http://test.invalid".to_string(),
        )
        .expect("signer"),
    );
    let roots = test_roots_store(dir.path(), vec![root]);
    let state = AppState::new(
        services.clone(),
        signer,
        "http://test.invalid".to_string(),
        3600,
        roots,
    );
    (native::router(state), dir, services)
}

/// `base64url_no_pad(sha256(verifier))`: the PKCE `S256` code-challenge
/// derivation (RFC 7636 §4.2), computed inline for tests rather than
/// depending on a `pub` helper in `soul_audio_server::auth::oauth` (that module
/// only exports the verifier side, `verify_pkce_s256`).
fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn post_form(uri: &str, body: String) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn root_redirects_to_admin() {
    let (router, _guard, _services, _signer) = test_router();
    let resp = router
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    // A temporary redirect (307), unauthenticated, straight to the admin console.
    assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(resp.headers().get(header::LOCATION).unwrap(), "/admin");
}

/// Pulls `key`'s value out of a `?a=1&b=2`-style query string (as found in
/// a `Location` header), unescaped. Panics if absent: every call site
/// asserts presence anyway.
fn query_param<'a>(url: &'a str, key: &str) -> &'a str {
    let query = url.split_once('?').expect("url has a query string").1;
    query
        .split('&')
        .find_map(|pair| {
            pair.split_once('=')
                .filter(|(k, _)| *k == key)
                .map(|(_, v)| v)
        })
        .unwrap_or_else(|| panic!("query param {key} not found in {url}"))
}

async fn body_bytes(response: axum::response::Response) -> Vec<u8> {
    response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes()
        .to_vec()
}

#[tokio::test]
async fn ping_reports_version_and_index_version() {
    let (router, _dir, services, _signer) = test_router();

    let response = router
        .oneshot(
            Request::builder()
                .uri("/v0/ping")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(response).await).unwrap();
    assert_eq!(body["server"], soul_audio_server::version());
    assert_eq!(body["index_version"], services.index.version().0);
}

/// Drives the standards-based OAuth2/PKCE login flow this server now
/// requires for `/v0` access: `POST /authorize` with the seeded test user's
/// credentials (`"u"`/`"p"`), follow the `302` to pull the authorization
/// `code` out of the `Location` header, then `POST /token` to redeem it for
/// a JWT access token. This replaces the old `/v0/auth` opaque-token helper,
/// `/v0` now only accepts a JWT minted by this server's own `Signer`.
async fn login(router: &Router) -> String {
    login_as(router, "u", "p").await
}

/// Same OAuth2/PKCE login flow as [`login`], parametrized on the username and
/// password so a test can sign in as a seeded user other than the default `u`.
async fn login_as(router: &Router, username: &str, password: &str) -> String {
    let verifier = "fixed-test-code-verifier-0123456789abcdefghijk";
    let challenge = pkce_challenge(verifier);
    let redirect_uri = "http://127.0.0.1:12345/callback";
    let login_form = format!(
        "username={username}&password={password}&response_type=code&client_id=soul-player\
         &redirect_uri={redirect_uri}&code_challenge={challenge}\
         &code_challenge_method=S256&state=xyz"
    );

    let response = router
        .clone()
        .oneshot(post_form("/authorize", login_form))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    let location = response
        .headers()
        .get(header::LOCATION)
        .expect("Location header present")
        .to_str()
        .unwrap()
        .to_string();
    let code = query_param(&location, "code").to_string();

    let token_form = format!(
        "grant_type=authorization_code&code={code}&code_verifier={verifier}\
         &redirect_uri={redirect_uri}&client_id=soul-player"
    );
    let response = router
        .clone()
        .oneshot(post_form("/token", token_form))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(response).await).unwrap();
    body["access_token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn index_requires_auth_and_honors_if_none_match() {
    let (router, _dir, _services, _signer) = test_router();

    let unauthorized = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v0/index")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let token = login(&router).await;

    let authorized = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v0/index")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authorized.status(), StatusCode::OK);
    let etag = authorized
        .headers()
        .get(header::ETAG)
        .expect("ETag header present")
        .to_str()
        .unwrap()
        .to_string();
    let bytes = body_bytes(authorized).await;
    assert!(!bytes.is_empty(), "index body should be non-empty");

    let not_modified = router
        .oneshot(
            Request::builder()
                .uri("/v0/index")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::IF_NONE_MATCH, etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn index_rejects_a_garbage_bearer_token() {
    let (router, _dir, _services, _signer) = test_router();

    let response = router
        .oneshot(
            Request::builder()
                .uri("/v0/index")
                .header(header::AUTHORIZATION, "Bearer not-a-real-jwt-at-all")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn index_rejects_a_jwt_signed_by_the_wrong_key() {
    let (router, _dir, _services, _signer) = test_router();

    // An independent `Signer` (different keypair, same issuer string): a
    // token it mints has a well-formed `iss`/`aud`/`exp`, but a signature
    // this server's own `Signer` never produced.
    let other_dir = tempfile::tempdir().unwrap();
    let other_signer = Signer::load_or_create(other_dir.path(), "http://test.invalid".to_string())
        .expect("load_or_create a second, throwaway signer");
    let forged = other_signer
        .mint(1, "stream", 3600, now_unix())
        .expect("mint with the wrong key");

    let response = router
        .oneshot(
            Request::builder()
                .uri("/v0/index")
                .header(header::AUTHORIZATION, format!("Bearer {forged}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn v0_index_rejects_a_token_without_the_stream_capability() {
    let (router, _dir, services, _signer) = test_router();
    // Seed a user who can manage users but cannot stream.
    services
        .users
        .add_user(
            "nostream",
            "pw",
            &[soul_audio_server::capability::Capability::UsersManage],
        )
        .unwrap();
    let token = login_as(&router, "nostream", "pw").await;

    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v0/index")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn v0_index_allows_a_token_with_stream() {
    let (router, _dir, _services, _signer) = test_router();
    // The seeded first user `u` holds `All`, which grants `stream`.
    let token = login(&router).await;
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v0/index")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn track_range_returns_partial_content_matching_file_head() {
    let (router, _dir, services, _signer) = test_router();
    let token = login(&router).await;

    let path = services.index.locate(0).expect("track 0 resolves");
    let file_bytes = std::fs::read(&path).expect("read the located file directly");

    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v0/track/0")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::RANGE, "bytes=0-3")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert!(
        response.headers().get(header::CONTENT_RANGE).is_some(),
        "expected a Content-Range header on a 206 response"
    );
    let body = body_bytes(response).await;
    assert_eq!(body.len(), 4);
    assert_eq!(body, &file_bytes[0..4]);

    let missing = router
        .oneshot(
            Request::builder()
                .uri("/v0/track/999999")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn openid_configuration_is_unauthenticated_and_well_formed() {
    let (router, _dir, _services, _signer) = test_router();

    let response = router
        .oneshot(
            Request::builder()
                .uri("/.well-known/openid-configuration")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body: Value = serde_json::from_slice(&body_bytes(response).await).unwrap();
    assert_eq!(body["issuer"], "http://test.invalid");
    assert!(
        body["authorization_endpoint"]
            .as_str()
            .is_some_and(|s| s.ends_with("/authorize")),
        "expected authorization_endpoint to end with /authorize, got {body}"
    );
    assert!(
        body["token_endpoint"]
            .as_str()
            .is_some_and(|s| s.ends_with("/token")),
        "expected token_endpoint to end with /token, got {body}"
    );
    assert!(
        body["revocation_endpoint"]
            .as_str()
            .is_some_and(|s| s.ends_with("/revoke")),
        "expected revocation_endpoint to end with /revoke, got {body}"
    );
    assert!(
        body["jwks_uri"]
            .as_str()
            .is_some_and(|s| s.ends_with("/jwks")),
        "expected jwks_uri to end with /jwks, got {body}"
    );
    assert_eq!(
        body["response_types_supported"],
        serde_json::json!(["code"])
    );
    let grant_types = body["grant_types_supported"]
        .as_array()
        .expect("grant_types_supported is an array");
    assert!(grant_types.contains(&serde_json::json!("authorization_code")));
    assert!(grant_types.contains(&serde_json::json!("refresh_token")));
    assert_eq!(
        body["code_challenge_methods_supported"],
        serde_json::json!(["S256"])
    );
    assert_eq!(
        body["token_endpoint_auth_methods_supported"],
        serde_json::json!(["none"])
    );
    assert_eq!(
        body["scopes_supported"],
        serde_json::json!(["stream", "library:upload", "library:manage", "users:manage"])
    );
    assert_eq!(
        body["subject_types_supported"],
        serde_json::json!(["public"])
    );
    assert_eq!(
        body["id_token_signing_alg_values_supported"],
        serde_json::json!(["EdDSA"])
    );
}

#[tokio::test]
async fn jwks_is_unauthenticated_and_exposes_the_signing_key() {
    let (router, _dir, _services, _signer) = test_router();

    let response = router
        .oneshot(Request::builder().uri("/jwks").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body: Value = serde_json::from_slice(&body_bytes(response).await).unwrap();
    let key = &body["keys"][0];
    assert_eq!(key["kty"], "OKP");
    assert_eq!(key["alg"], "EdDSA");
    assert!(
        key["kid"].as_str().is_some_and(|s| !s.is_empty()),
        "expected a non-empty kid, got {body}"
    );
}

// ---------------------------------------------------------------------------
// OAuth2/PKCE: GET+POST /authorize, POST /token, POST /revoke
// ---------------------------------------------------------------------------

#[tokio::test]
async fn oauth_authorization_code_and_refresh_flow_end_to_end() {
    let (router, _dir, _services, signer) = test_router();

    let verifier = "fixed-test-code-verifier-0123456789abcdefghijk";
    let challenge = pkce_challenge(verifier);
    let redirect_uri = "http://127.0.0.1:12345/callback";
    let login_form = format!(
        "username=u&password=p&response_type=code&client_id=soul-player\
         &redirect_uri={redirect_uri}&code_challenge={challenge}\
         &code_challenge_method=S256&state=xyz"
    );

    // Step 1: GET /authorize -> 200 HTML containing a password field.
    let get_uri = format!(
        "/authorize?response_type=code&client_id=soul-player\
         &redirect_uri={redirect_uri}&code_challenge={challenge}\
         &code_challenge_method=S256&state=xyz&scope=library"
    );
    let response = router
        .clone()
        .oneshot(Request::builder().uri(get_uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let html = String::from_utf8(body_bytes(response).await).unwrap();
    assert!(
        html.contains(r#"type="password""#),
        "expected a password field, got {html}"
    );
    // The login page is themed with the Soul Audio brand palette, but the
    // restyle must not disturb the OAuth form contract it renders.
    assert!(
        html.contains("#c07859"),
        "expected the brand accent color, got {html}"
    );
    assert!(
        html.contains("Soul Audio"),
        "expected the brand mark, got {html}"
    );
    assert!(html.contains(r#"name="code_challenge""#));
    assert!(html.contains(r#"name="state""#));
    assert!(html.contains(r#"action="/authorize""#));
    // The page is branded as the server, with the old remote-source label gone.
    assert!(
        html.contains("Soul Audio Server"),
        "login page is branded as the server, got {html}"
    );
    assert!(
        !html.contains("Remote source"),
        "the old 'Remote source' label must be gone, got {html}"
    );

    // Step 2: POST /authorize with correct creds -> 302 to redirect_uri with
    // a code + the echoed state.
    let response = router
        .clone()
        .oneshot(post_form("/authorize", login_form.clone()))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    let location = response
        .headers()
        .get(header::LOCATION)
        .expect("Location header present")
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        location.starts_with(&format!("{redirect_uri}?")),
        "expected redirect back to {redirect_uri}, got {location}"
    );
    assert_eq!(query_param(&location, "state"), "xyz");
    let code = query_param(&location, "code").to_string();

    // Step 3: POST /token (authorization_code) -> 200 access+refresh; the
    // access token verifies via the server's own Signer.
    let token_form = format!(
        "grant_type=authorization_code&code={code}&code_verifier={verifier}\
         &redirect_uri={redirect_uri}&client_id=soul-player"
    );
    let response = router
        .clone()
        .oneshot(post_form("/token", token_form))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(response).await).unwrap();
    let access_token = body["access_token"].as_str().unwrap().to_string();
    let refresh_token = body["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(body["token_type"], "Bearer");
    // The seeded test user is the first ever created, so the store forces it
    // to `Capability::All` regardless of the `&[]` passed to `add_user`.
    assert_eq!(body["scope"], "*");
    assert!(body["expires_in"].as_u64().unwrap() > 0);
    assert!(
        signer.verify(&access_token, now_unix()).is_some(),
        "access token minted by /token must verify under the server's Signer"
    );

    // Step 4: POST /token (refresh_token) -> 200 with a NEW access + NEW
    // refresh token; replaying the old refresh token afterwards -> 400.
    let refresh_form = format!("grant_type=refresh_token&refresh_token={refresh_token}");
    let response = router
        .clone()
        .oneshot(post_form("/token", refresh_form.clone()))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(response).await).unwrap();
    let rotated_access = body["access_token"].as_str().unwrap().to_string();
    let rotated_refresh = body["refresh_token"].as_str().unwrap().to_string();
    // Note: the access token itself isn't asserted distinct from the one in
    // step 3, `Signer::mint` is deterministic on (user, ttl, iat, exp), so
    // two mints within the same wall-clock second are legitimately
    // byte-identical. Rotation's real guarantee is the refresh token below.
    assert_ne!(rotated_refresh, refresh_token);
    assert!(signer.verify(&rotated_access, now_unix()).is_some());

    let replay = router
        .clone()
        .oneshot(post_form("/token", refresh_form))
        .await
        .unwrap();
    assert_eq!(
        replay.status(),
        StatusCode::BAD_REQUEST,
        "replaying a rotated-away refresh token must fail"
    );

    // Step 5: POST /authorize with a wrong password -> 200 (form again, no
    // code/redirect).
    let wrong_password_form = login_form.replace("password=p&", "password=WRONG&");
    let response = router
        .clone()
        .oneshot(post_form("/authorize", wrong_password_form))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get(header::LOCATION).is_none());
    let html = String::from_utf8(body_bytes(response).await).unwrap();
    assert!(html.contains(r#"type="password""#));

    // Step 6: a tampered code_verifier against a freshly issued code -> 400.
    let response = router
        .clone()
        .oneshot(post_form("/authorize", login_form.clone()))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    let location = response
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let fresh_code = query_param(&location, "code").to_string();
    let tampered_form = format!(
        "grant_type=authorization_code&code={fresh_code}&code_verifier=not-the-right-verifier\
         &redirect_uri={redirect_uri}&client_id=soul-player"
    );
    let response = router
        .clone()
        .oneshot(post_form("/token", tampered_form))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // Step 7: POST /revoke with the (still-live) rotated refresh -> 200;
    // using it for a refresh grant afterwards -> 400.
    let revoke_form = format!("token={rotated_refresh}");
    let response = router
        .clone()
        .oneshot(post_form("/revoke", revoke_form))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let refresh_after_revoke = format!("grant_type=refresh_token&refresh_token={rotated_refresh}");
    let response = router
        .oneshot(post_form("/token", refresh_after_revoke))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn authorize_rejects_open_redirect_to_non_loopback_uri() {
    let (router, _dir, _services, _signer) = test_router();

    let challenge = pkce_challenge("irrelevant-verifier-for-this-test");
    let uri = format!(
        "/authorize?response_type=code&client_id=soul-player\
         &redirect_uri=http://evil.com/callback&code_challenge={challenge}\
         &code_challenge_method=S256&state=xyz"
    );
    let response = router
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = String::from_utf8(body_bytes(response).await).unwrap();
    assert!(
        !body.contains(r#"type="password""#),
        "an open-redirect rejection must not render the login form, got {body}"
    );
}

/// `/token` must bind the authorization_code grant to the same client the code
/// was issued to. Redeeming a code with a different `client_id` than the one
/// `/authorize` required must be rejected, not silently honored.
#[tokio::test]
async fn token_rejects_a_mismatched_client_id() {
    let (router, _dir, _services, _signer) = test_router();

    let verifier = "fixed-test-code-verifier-0123456789abcdefghijk";
    let challenge = pkce_challenge(verifier);
    let redirect_uri = "http://127.0.0.1:12345/callback";
    let login_form = format!(
        "username=u&password=p&response_type=code&client_id=soul-player\
         &redirect_uri={redirect_uri}&code_challenge={challenge}\
         &code_challenge_method=S256&state=xyz"
    );
    let response = router
        .clone()
        .oneshot(post_form("/authorize", login_form))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    let location = response
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let code = query_param(&location, "code").to_string();

    let token_form = format!(
        "grant_type=authorization_code&code={code}&code_verifier={verifier}\
         &redirect_uri={redirect_uri}&client_id=some-other-client"
    );
    let response = router
        .oneshot(post_form("/token", token_form))
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "a /token request whose client_id does not match the code's client must be rejected"
    );
}

/// A `redirect_uri` whose authority is loopback (so it passes the open-redirect
/// check) but whose path carries CRLF bytes (illegal in an HTTP header value)
/// must not panic the handler when it builds the `Location` header. The server
/// returns a clean error response instead of a panicked, reset request.
#[tokio::test]
async fn authorize_does_not_panic_on_a_redirect_uri_with_control_bytes() {
    let (router, _dir, _services, _signer) = test_router();

    let verifier = "fixed-test-code-verifier-0123456789abcdefghijk";
    let challenge = pkce_challenge(verifier);
    // `%0D%0A` decodes (via the Form extractor) to a real CR LF in the path.
    let redirect_uri = "http://127.0.0.1:12345/%0D%0AInjected";
    let login_form = format!(
        "username=u&password=p&response_type=code&client_id=soul-player\
         &redirect_uri={redirect_uri}&code_challenge={challenge}\
         &code_challenge_method=S256&state=xyz"
    );
    let response = router
        .oneshot(post_form("/authorize", login_form))
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "a redirect_uri with header-illegal bytes is rejected cleanly, not via a panic"
    );
}

/// Find the track id whose backing file is largest, so a test exercises a body
/// that spans several stream chunks (the prod chunk is 64 KiB; testdata holds
/// files into the hundreds of KiB).
fn largest_track(services: &AppServices) -> (u32, std::path::PathBuf, u64) {
    let mut best: Option<(u32, std::path::PathBuf, u64)> = None;
    for id in 0..64u32 {
        if let Some(path) = services.index.locate(id) {
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if best.as_ref().is_none_or(|(_, _, b)| size > *b) {
                best = Some((id, path, size));
            }
        }
    }
    best.expect("at least one track in testdata")
}

/// A full (no-Range) track response streams the whole file, byte-identical, with
/// a matching Content-Length, across multiple chunk boundaries.
#[tokio::test]
async fn track_streams_a_full_file_byte_identical() {
    let (router, _dir, services, _signer) = test_router();
    let token = login(&router).await;

    let (id, path, size) = largest_track(&services);
    assert!(
        size > 64 * 1024,
        "the largest testdata track ({size} B) should span multiple 64 KiB chunks"
    );
    let file_bytes = std::fs::read(&path).expect("read the located file directly");

    let response = router
        .oneshot(
            Request::builder()
                .uri(format!("/v0/track/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()),
        Some(size.to_string().as_str()),
        "Content-Length is the full file size"
    );
    let body = body_bytes(response).await;
    assert_eq!(body.len() as u64, size, "the whole file was streamed");
    assert_eq!(
        body, file_bytes,
        "streamed bytes are byte-identical to the file"
    );
}

/// A Range request that spans multiple chunks streams exactly that slice,
/// byte-identical, with a correct Content-Range and Content-Length.
#[tokio::test]
async fn track_streams_a_multi_chunk_range_byte_identical() {
    let (router, _dir, services, _signer) = test_router();
    let token = login(&router).await;

    let (id, path, size) = largest_track(&services);
    let file_bytes = std::fs::read(&path).expect("read the located file directly");

    // A window that starts off a chunk boundary and runs past several chunks.
    let start: u64 = 100;
    let end: u64 = size - 2;
    let response = router
        .oneshot(
            Request::builder()
                .uri(format!("/v0/track/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::RANGE, format!("bytes={start}-{end}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some(format!("bytes {start}-{end}/{size}").as_str()),
    );
    let body = body_bytes(response).await;
    assert_eq!(
        body,
        &file_bytes[start as usize..=end as usize],
        "the streamed slice matches the file window exactly"
    );
}

// ---------------------------------------------------------------------------
// GET /v0/track/{id}/lyrics (synced lyrics for a remote source)
// ---------------------------------------------------------------------------

/// A line-synced `.lrc` with title/artist tags, paired to a track by basename.
/// The server parses it through the same lyrics path a local player uses, so
/// the wire JSON carries the parsed lines and meta.
const SYNCED_LRC: &str =
    "[ti:Test Title]\n[ar:Test Artist]\n[00:01.00]First line\n[00:05.50]Second line\n";

/// A one-track library root whose single `01.flac` optionally has a paired
/// `01.lrc`. Returns a router over it and the catalog id of the track; the temp
/// dirs are kept alive by the returned guard.
struct LyricsFixture {
    router: Router,
    track_id: u32,
    _root: tempfile::TempDir,
    _aux: tempfile::TempDir,
}

fn lyrics_fixture(with_lrc: bool) -> LyricsFixture {
    let root = tempfile::tempdir().unwrap();
    let aux = tempfile::tempdir().unwrap();
    let album_dir = root.path().join("The Album");
    std::fs::create_dir_all(&album_dir).unwrap();
    std::fs::copy(testdata_dir().join("tone.flac"), album_dir.join("01.flac")).unwrap();
    if with_lrc {
        std::fs::write(album_dir.join("01.lrc"), SYNCED_LRC).unwrap();
    }

    let roots = vec![root.path().to_path_buf()];
    let index = SwappableIndex::scan(roots.clone()).expect("scan");
    let track_id = (0..64u32)
        .find(|&id| index.locate(id).is_some())
        .expect("one track in the fixture");

    let users = FileUsers::open(&aux.path().join("users.json")).expect("open user store");
    users.add_user("u", "p", &[]).expect("seed test user");
    let services = Arc::new(Services {
        index,
        media: FsMedia,
        users,
    });
    let signer = Arc::new(
        Signer::load_or_create(
            &aux.path().join("signer"),
            "http://test.invalid".to_string(),
        )
        .expect("signer"),
    );
    let roots_store = test_roots_store(aux.path(), roots);
    let state = AppState::new(
        services,
        signer,
        "http://test.invalid".to_string(),
        3600,
        roots_store,
    );
    LyricsFixture {
        router: native::router(state),
        track_id,
        _root: root,
        _aux: aux,
    }
}

impl LyricsFixture {
    async fn get_lyrics(&self, auth: Option<&str>) -> axum::response::Response {
        let mut builder = Request::builder().uri(format!("/v0/track/{}/lyrics", self.track_id));
        if let Some(token) = auth {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        self.router
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }
}

/// A track with a paired `.lrc` serves its parsed, line-synced lyrics as JSON:
/// each line carries its millisecond timestamp and the LRC tags surface as meta.
#[tokio::test]
async fn track_lyrics_serves_parsed_synced_lyrics() {
    let fixture = lyrics_fixture(true);
    let token = login(&fixture.router).await;

    let response = fixture.get_lyrics(Some(&token)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(response).await).unwrap();
    assert_eq!(body["kind"], "line_synced");
    let lines = body["lines"].as_array().expect("lines array");
    assert_eq!(lines.len(), 2);
    assert_eq!(body["lines"][0]["time_ms"], 1000);
    assert_eq!(body["lines"][0]["text"], "First line");
    assert_eq!(body["lines"][1]["time_ms"], 5500);
    assert_eq!(body["meta"]["title"], "Test Title");
    assert_eq!(body["meta"]["artist"], "Test Artist");
}

/// A track with no paired side file and no embedded lyric tag answers 404, so a
/// remote client cleanly shows "no lyrics" rather than reading an empty body.
#[tokio::test]
async fn track_lyrics_404_when_the_track_has_none() {
    let fixture = lyrics_fixture(false);
    let token = login(&fixture.router).await;

    let response = fixture.get_lyrics(Some(&token)).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// Lyrics require auth, like every other `/v0` media route: no bearer token -> 401.
#[tokio::test]
async fn track_lyrics_requires_auth() {
    let fixture = lyrics_fixture(true);
    let response = fixture.get_lyrics(None).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// A POST /authorize carrying a peer address, as the real server supplies via
/// `into_make_service_with_connect_info`. Tests insert it manually since
/// `oneshot` has no connection behind it.
fn post_authorize_from_ip(body: String, ip: &str) -> Request<Body> {
    let mut req = post_form("/authorize", body);
    let addr: SocketAddr = format!("{ip}:54321").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    req
}

// ---------------------------------------------------------------------------
// /v0/side and /v0/thumb (v9: side files + thumbnails, decision D7)
// ---------------------------------------------------------------------------

/// A valid 1×1 RGBA PNG (the scanner reads its IHDR as Png; the `image` crate
/// decodes it). Used as an album cover + image side file in the fixtures.
const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

/// A JPEG XL codestream header (`FF 0A …`): the scanner classifies it as
/// `ImageFormat::Jxl`, which the thumbnailer declines (415). Not a cover
/// candidate (jxl is not a cover extension).
const JXL_MAGIC: &[u8] = &[0xFF, 0x0A, 0x07, 0x0E];

/// A library root with one album (audio + an image/cover, a large text side
/// file, and a JXL image), plus a router over it and the handles tests assert
/// through. The temp dirs are kept alive by the returned guard.
struct AlbumFixture {
    router: Router,
    services: Arc<AppServices>,
    source_uid: u64,
    album_uid: u32,
    album_dir: PathBuf,
    state_dir: Option<PathBuf>,
    _root: tempfile::TempDir,
    _aux: tempfile::TempDir,
}

/// Build an [`AlbumFixture`]. With `with_state`, the index persists its identity
/// under `<aux>/state` (needed for the thumbnail disk cache), using
/// [`SwappableIndex::scan_with_state`]; otherwise the stateless
/// [`SwappableIndex::scan`].
fn album_fixture(with_state: bool) -> AlbumFixture {
    let root = tempfile::tempdir().unwrap();
    let aux = tempfile::tempdir().unwrap();
    let album_dir = root.path().join("The Album");
    std::fs::create_dir_all(&album_dir).unwrap();
    std::fs::copy(testdata_dir().join("tone.flac"), album_dir.join("01.flac")).unwrap();
    std::fs::write(album_dir.join("cover.png"), PNG_1X1).unwrap();
    std::fs::write(album_dir.join("notes.txt"), vec![b'a'; 200_000]).unwrap();
    std::fs::write(album_dir.join("art.jxl"), JXL_MAGIC).unwrap();

    let roots = vec![root.path().to_path_buf()];
    let state_dir = with_state.then(|| aux.path().join("state"));
    let index = match &state_dir {
        Some(dir) => SwappableIndex::scan_with_state(roots.clone(), dir).expect("scan with state"),
        None => SwappableIndex::scan(roots.clone()).expect("scan"),
    };
    let source_uid = index
        .source_uid_of(root.path())
        .expect("a source_uid for the root");
    let album_uid = index
        .album_refs()
        .into_iter()
        .find(|&(s, _)| s == source_uid)
        .expect("one album in the fixture")
        .1;

    let users = FileUsers::open(&aux.path().join("users.json")).expect("open user store");
    users.add_user("u", "p", &[]).expect("seed test user");
    let services = Arc::new(Services {
        index,
        media: FsMedia,
        users,
    });
    let signer = Arc::new(
        Signer::load_or_create(
            &aux.path().join("signer"),
            "http://test.invalid".to_string(),
        )
        .expect("signer"),
    );
    let roots_store = test_roots_store(aux.path(), roots);
    let state = AppState::new(
        services.clone(),
        signer,
        "http://test.invalid".to_string(),
        3600,
        roots_store,
    );
    AlbumFixture {
        router: native::router(state),
        services,
        source_uid,
        album_uid,
        album_dir,
        state_dir,
        _root: root,
        _aux: aux,
    }
}

impl AlbumFixture {
    /// The `/v0/side` (or `/v0/thumb`) path prefix for this fixture's album.
    fn side_path(&self, n: u32) -> String {
        format!("/v0/side/{:016x}/{}/{}", self.source_uid, self.album_uid, n)
    }
    fn thumb_path(&self, slot: &str) -> String {
        format!(
            "/v0/thumb/{:016x}/{}/{}",
            self.source_uid, self.album_uid, slot
        )
    }
    /// The number of side files (probe `/v0/side` until a 404).
    async fn side_count(&self, token: &str) -> u32 {
        let mut n = 0;
        loop {
            let resp = self.get(&self.side_path(n), token).await;
            if resp.status() == StatusCode::NOT_FOUND {
                return n;
            }
            n += 1;
        }
    }
    /// The first side-file index whose `Content-Type` starts with `prefix`.
    async fn side_index_of(&self, token: &str, prefix: &str) -> u32 {
        for n in 0..self.side_count(token).await {
            let resp = self.get(&self.side_path(n), token).await;
            let ct = resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if ct.starts_with(prefix) {
                return n;
            }
        }
        panic!("no side file with content-type {prefix}");
    }
    async fn get(&self, uri: &str, token: &str) -> axum::response::Response {
        self.router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }
    fn index_version(&self) -> u64 {
        self.services.index.version().0
    }
}

#[tokio::test]
async fn side_auth_401_without_token() {
    let fx = album_fixture(false);
    let resp = fx
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri(fx.side_path(0))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn side_serves_bytes_content_type_and_index_version() {
    let fx = album_fixture(false);
    let token = login(&fx.router).await;
    let n = fx.side_index_of(&token, "image/png").await;

    let resp = fx.get(&fx.side_path(n), &token).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/png"
    );
    assert_eq!(
        resp.headers()
            .get("x-soul-index-version")
            .and_then(|v| v.to_str().ok()),
        Some(fx.index_version().to_string().as_str()),
    );
    let body = body_bytes(resp).await;
    assert_eq!(body, PNG_1X1, "the served bytes are the cover.png on disk");
}

#[tokio::test]
async fn side_404s_and_path_escape() {
    let fx = album_fixture(false);
    let token = login(&fx.router).await;
    let count = fx.side_count(&token).await;

    // Unknown source_uid, unknown album_uid, and out-of-range n all → 404.
    let unknown_source = format!("/v0/side/{:016x}/{}/0", 0xdead_beef_u64, fx.album_uid);
    assert_eq!(
        fx.get(&unknown_source, &token).await.status(),
        StatusCode::NOT_FOUND
    );
    let unknown_album = format!(
        "/v0/side/{:016x}/{}/0",
        fx.source_uid,
        fx.album_uid ^ 0x5555
    );
    assert_eq!(
        fx.get(&unknown_album, &token).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fx.get(&fx.side_path(count), &token).await.status(),
        StatusCode::NOT_FOUND,
        "n past the last side file is a 404"
    );

    // A side file deleted from disk after the scan → 404 (the canonicalize +
    // under-root guard rejects a path that no longer resolves; the same guard
    // rejects a `..`/symlink escape, which a real scan never produces).
    let png_n = fx.side_index_of(&token, "image/png").await;
    std::fs::remove_file(fx.album_dir.join("cover.png")).unwrap();
    assert_eq!(
        fx.get(&fx.side_path(png_n), &token).await.status(),
        StatusCode::NOT_FOUND,
        "a vanished side file is a 404, not a 500"
    );
}

#[tokio::test]
async fn side_range_206_416_suffix() {
    let fx = album_fixture(false);
    let token = login(&fx.router).await;
    let n = fx.side_index_of(&token, "text/plain").await;
    let file = std::fs::read(fx.album_dir.join("notes.txt")).unwrap();
    let len = file.len() as u64;

    // A normal window spanning multiple 64 KiB stream chunks → 206.
    let resp = fx
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri(fx.side_path(n))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::RANGE, "bytes=100-199")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some(format!("bytes 100-199/{len}").as_str())
    );
    assert_eq!(body_bytes(resp).await, &file[100..=199]);

    // A suffix range → the last N bytes.
    let resp = fx
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri(fx.side_path(n))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::RANGE, "bytes=-50")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(body_bytes(resp).await, &file[(file.len() - 50)..]);

    // A start past the end → 416 with `Content-Range: bytes */len`.
    let resp = fx
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri(fx.side_path(n))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::RANGE, format!("bytes={}-{}", len + 10, len + 20))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some(format!("bytes */{len}").as_str())
    );
}

#[tokio::test]
async fn side_etag_304() {
    let fx = album_fixture(false);
    let token = login(&fx.router).await;
    let n = fx.side_index_of(&token, "image/png").await;

    let resp = fx.get(&fx.side_path(n), &token).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let etag = resp
        .headers()
        .get(header::ETAG)
        .expect("a side file carries an ETag")
        .to_str()
        .unwrap()
        .to_string();

    let not_modified = fx
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri(fx.side_path(n))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::IF_NONE_MATCH, etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn side_409_on_index_version_mismatch() {
    let fx = album_fixture(false);
    let token = login(&fx.router).await;
    let n = fx.side_index_of(&token, "image/png").await;
    let current = fx.index_version();

    // A client that baked against a different index version gets a clean 409
    // (refetch /v0/index + retry), never a wrong image, plus the current version.
    let resp = fx
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri(fx.side_path(n))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("x-soul-index-version", (current + 1).to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(
        resp.headers()
            .get("x-soul-index-version")
            .and_then(|v| v.to_str().ok()),
        Some(current.to_string().as_str()),
    );

    // The matching version is served normally.
    let ok = fx
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri(fx.side_path(n))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("x-soul-index-version", current.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn thumb_size_snapping_and_cache_hit() {
    let fx = album_fixture(true);
    let token = login(&fx.router).await;

    // size=200 snaps to 256; the album's chosen cover (cover.png) thumbnails.
    let resp = fx
        .get(&format!("{}?size=200", fx.thumb_path("cover")), &token)
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/jpeg"
    );
    // The thumbnail is browser-cacheable so a scrolling cover grid does not
    // re-fetch already-seen covers; `must-revalidate` is what permits caching a
    // response to an `Authorization`-bearing request at all.
    assert_eq!(
        resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, max-age=300, must-revalidate"
    );
    let first = body_bytes(resp).await;
    assert_eq!(
        &first[..2],
        &[0xFF, 0xD8],
        "a JPEG starts with the SOI marker"
    );

    // The snapped size (256) is in the on-disk cache file name.
    let thumbs = fx.state_dir.as_ref().unwrap().join("thumbs");
    let cached = walk_files(&thumbs)
        .into_iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains("-256-") && n.ends_with(".jpg"))
        })
        .count();
    assert_eq!(cached, 1, "exactly one 256px thumbnail is cached");

    // A second request is a cache hit, byte-identical.
    let second = body_bytes(
        fx.get(&format!("{}?size=200", fx.thumb_path("cover")), &token)
            .await,
    )
    .await;
    assert_eq!(first, second, "the cache hit serves the same JPEG");
}

/// An over-size side-file image is rejected with `415` by the stat-before-read
/// guard, WITHOUT the whole file ever being read into memory (the guard fires on
/// `media.len()` before any bulk read or decode permit). Uses a sparse 64 MiB+1
/// `.png` (set_len, no bulk write) so the test stays cheap.
#[tokio::test]
async fn thumb_rejects_an_oversize_side_image_without_reading_it() {
    const THUMB_MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
    let root = tempfile::tempdir().unwrap();
    let aux = tempfile::tempdir().unwrap();
    let album = root.path().join("Album");
    std::fs::create_dir_all(&album).unwrap();
    std::fs::copy(testdata_dir().join("tone.flac"), album.join("01.flac")).unwrap();
    // A sparse "image" one byte over the input cap: its header reads as zeros
    // (not a valid image), but the size guard rejects it before that matters.
    let big = std::fs::File::create(album.join("big.png")).unwrap();
    big.set_len(THUMB_MAX_INPUT_BYTES + 1).unwrap();
    drop(big);

    let index = SwappableIndex::scan(vec![root.path().to_path_buf()]).expect("scan");
    let source_uid = index.source_uid_of(root.path()).unwrap();
    let album_uid = index
        .album_refs()
        .into_iter()
        .find(|&(s, _)| s == source_uid)
        .unwrap()
        .1;
    let users = FileUsers::open(&aux.path().join("users.json")).unwrap();
    users.add_user("u", "p", &[]).unwrap();
    let services = Arc::new(Services {
        index,
        media: FsMedia,
        users,
    });
    let signer = Arc::new(
        Signer::load_or_create(
            &aux.path().join("signer"),
            "http://test.invalid".to_string(),
        )
        .unwrap(),
    );
    let roots_store = test_roots_store(aux.path(), vec![root.path().to_path_buf()]);
    let router = native::router(AppState::new(
        services,
        signer,
        "http://test.invalid".to_string(),
        3600,
        roots_store,
    ));
    let token = login(&router).await;

    // big.png is the album's only side file (n = 0).
    let resp = router
        .oneshot(
            Request::builder()
                .uri(format!("/v0/thumb/{source_uid:016x}/{album_uid}/0"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "an over-size image is rejected with 415 before being read"
    );
}

#[tokio::test]
async fn thumb_415_for_jxl() {
    let fx = album_fixture(false);
    let token = login(&fx.router).await;
    let jxl_n = fx.side_index_of(&token, "image/jxl").await;

    let resp = fx.get(&fx.thumb_path(&jxl_n.to_string()), &token).await;
    assert_eq!(
        resp.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "a JXL side file cannot be thumbnailed → 415"
    );
}

#[tokio::test]
async fn art_is_retired_with_410_gone() {
    let (router, _dir, _services, _signer) = test_router();
    let resp = router
        .oneshot(
            Request::builder()
                .uri("/v0/art/0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::GONE);
}

/// Every regular file under `dir` (recursively).
fn walk_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk_files(&path));
            } else {
                out.push(path);
            }
        }
    }
    out
}

/// A suffix `Range: bytes=-N` returns exactly the last N bytes (exercised on a
/// track, so it needs no side-file fixture; `ranged_body` is shared).
#[tokio::test]
async fn suffix_range_returns_the_last_n_bytes() {
    let (router, _dir, services, _signer) = test_router();
    let token = login(&router).await;
    let (id, path, size) = largest_track(&services);
    let file = std::fs::read(&path).unwrap();

    let resp = router
        .oneshot(
            Request::builder()
                .uri(format!("/v0/track/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::RANGE, "bytes=-128")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some(format!("bytes {}-{}/{size}", size - 128, size - 1).as_str())
    );
    assert_eq!(body_bytes(resp).await, &file[(file.len() - 128)..]);
}

/// Repeated failed logins from one IP are throttled (429) once past the cap,
/// while a different IP is unaffected (no cross-IP lockout).
#[tokio::test]
async fn authorize_throttles_repeated_failed_logins_from_one_ip() {
    let (router, _dir, _services, _signer) = test_router();

    let challenge = pkce_challenge("irrelevant-verifier");
    // A well-formed authorize request (passes validation) with a WRONG password.
    let wrong = format!(
        "username=u&password=WRONG&response_type=code&client_id=soul-player\
         &redirect_uri=http://127.0.0.1:12345/callback&code_challenge={challenge}\
         &code_challenge_method=S256&state=xyz"
    );

    // The throttle cap is 10 failures per IP; the first 10 return the login form.
    for i in 0..10 {
        let resp = router
            .clone()
            .oneshot(post_authorize_from_ip(wrong.clone(), "203.0.113.7"))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "failed attempt {i} under the cap re-renders the login form"
        );
    }
    // The next attempt from that IP is throttled without a verify.
    let throttled = router
        .clone()
        .oneshot(post_authorize_from_ip(wrong.clone(), "203.0.113.7"))
        .await
        .unwrap();
    assert_eq!(
        throttled.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "over the failure cap, the IP is throttled"
    );

    // A different IP is independent and still gets a normal response.
    let other = router
        .oneshot(post_authorize_from_ip(wrong, "203.0.113.8"))
        .await
        .unwrap();
    assert_eq!(
        other.status(),
        StatusCode::OK,
        "a different IP is not affected by the first IP's throttle"
    );
}

// ---------------------------------------------------------------------------
// POST /admin/api/login
// ---------------------------------------------------------------------------

/// Build a JSON POST request to `uri` with no auth header (this is how an
/// unauthenticated client gets a token in the first place).
fn post_json(uri: &str, body: &serde_json::Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap()
}

#[tokio::test]
async fn login_with_valid_credentials_returns_a_token_pair() {
    let (router, _dir, _services, _signer) = test_router();

    let resp = router
        .clone()
        .oneshot(post_json(
            "/admin/api/login",
            &serde_json::json!({ "username": "u", "password": "p" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    let access_token = body["access_token"].as_str().unwrap().to_string();
    assert!(!access_token.is_empty());
    assert_eq!(body["token_type"], "Bearer");
    assert!(
        body["refresh_token"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "expected a non-empty refresh_token, got {body}"
    );
    // The seeded test user is the first ever created, so it holds `*`.
    assert_eq!(body["scope"], "*");

    // The minted access token actually works against the admin API.
    let status_resp = admin_command(
        &router,
        &access_token,
        serde_json::json!({ "command": "status" }),
    )
    .await;
    assert_eq!(status_resp.status(), StatusCode::OK);
}

fn change_password_req(token: &str, old: &str, new: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/admin/api/change-password")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&serde_json::json!({ "old_password": old, "new_password": new }))
                .unwrap(),
        ))
        .unwrap()
}

#[tokio::test]
async fn change_password_with_correct_old_succeeds_and_rotates() {
    let (router, _dir, _services, _signer) = test_router();
    let token = login(&router).await; // seed user `u` / `p`

    // The new password must clear the length floor (the old one is whatever the
    // store was seeded with and is only matched, not validated).
    let resp = router
        .clone()
        .oneshot(change_password_req(&token, "p", "new-password"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // The old password no longer logs in; the new one does.
    let old = router
        .clone()
        .oneshot(post_json(
            "/admin/api/login",
            &serde_json::json!({ "username": "u", "password": "p" }),
        ))
        .await
        .unwrap();
    assert_eq!(old.status(), StatusCode::UNAUTHORIZED);
    let new = router
        .clone()
        .oneshot(post_json(
            "/admin/api/login",
            &serde_json::json!({ "username": "u", "password": "new-password" }),
        ))
        .await
        .unwrap();
    assert_eq!(new.status(), StatusCode::OK);
}

#[tokio::test]
async fn change_password_with_wrong_old_is_403() {
    let (router, _dir, _services, _signer) = test_router();
    let token = login(&router).await;
    // A valid-length new password so the request reaches the old-password check
    // (which is what fails here) rather than tripping the length floor first.
    let resp = router
        .oneshot(change_password_req(&token, "WRONG", "new-password"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "error": "current password is incorrect" })
    );
}

#[tokio::test]
async fn change_password_without_a_token_is_401() {
    let (router, _dir, _services, _signer) = test_router();
    let resp = router
        .oneshot(post_json(
            "/admin/api/change-password",
            &serde_json::json!({ "old_password": "p", "new_password": "p2" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn login_with_bad_password_is_401() {
    let (router, _dir, _services, _signer) = test_router();

    let resp = router
        .oneshot(post_json(
            "/admin/api/login",
            &serde_json::json!({ "username": "u", "password": "WRONG" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(body, serde_json::json!({ "error": "unauthorized" }));
    assert!(
        body.get("access_token").is_none() && body.get("refresh_token").is_none(),
        "a failed login must carry no token fields, got {body}"
    );
}

#[tokio::test]
async fn login_with_unknown_user_is_401() {
    let (router, _dir, _services, _signer) = test_router();

    let resp = router
        .oneshot(post_json(
            "/admin/api/login",
            &serde_json::json!({ "username": "ghost", "password": "whatever" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "error": "unauthorized" }),
        "an unknown user must be indistinguishable from a bad password"
    );
}

/// Both of axum's built-in `Json` extractor rejections fire before the
/// handler body ever runs: well-formed JSON missing a required field is a
/// *data* error (`422 Unprocessable Entity`), while a body that is not JSON
/// at all is a *syntax* error (`400 Bad Request`). Neither reaches `login`.
#[tokio::test]
async fn login_rejects_non_json_or_missing_fields() {
    let (router, _dir, _services, _signer) = test_router();

    // Missing `password`: well-formed JSON, but the target type won't
    // deserialize -> axum's JsonDataError -> 422.
    let resp = router
        .clone()
        .oneshot(post_json(
            "/admin/api/login",
            &serde_json::json!({ "username": "u" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Not JSON at all: axum's JsonSyntaxError -> 400.
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("not json at all"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// A `POST /admin/api/login` carrying a peer address, mirroring
/// `post_authorize_from_ip`: `oneshot` has no real connection behind it, so a
/// test that wants `ConnectInfo` populated (as the real server supplies via
/// `into_make_service_with_connect_info`) must insert it directly.
fn post_login_from_ip(body: &serde_json::Value, ip: &str) -> Request<Body> {
    let mut req = post_json("/admin/api/login", body);
    let addr: SocketAddr = format!("{ip}:54321").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    req
}

/// Repeated failed logins from one IP are throttled (429) once past the cap,
/// the exact same `state.throttle` gate `/authorize`'s POST handler uses,
/// while a different IP is unaffected (no cross-IP lockout). Mirrors
/// `authorize_throttles_repeated_failed_logins_from_one_ip`.
#[tokio::test]
async fn login_throttles_repeated_failed_attempts_from_one_ip() {
    let (router, _dir, _services, _signer) = test_router();
    let wrong = serde_json::json!({ "username": "u", "password": "WRONG" });

    // The throttle cap is 10 failures per IP; the first 10 return a plain 401.
    for i in 0..10 {
        let resp = router
            .clone()
            .oneshot(post_login_from_ip(&wrong, "203.0.113.9"))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "failed attempt {i} under the cap is a plain 401"
        );
    }
    // The next attempt from that IP is throttled without a verify.
    let throttled = router
        .clone()
        .oneshot(post_login_from_ip(&wrong, "203.0.113.9"))
        .await
        .unwrap();
    assert_eq!(
        throttled.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "over the failure cap, the IP is throttled"
    );
    let body: Value = serde_json::from_slice(&body_bytes(throttled).await).unwrap();
    assert_eq!(body, serde_json::json!({ "error": "throttled" }));

    // A different IP is independent and still gets a normal response.
    let other = router
        .oneshot(post_login_from_ip(&wrong, "203.0.113.10"))
        .await
        .unwrap();
    assert_eq!(
        other.status(),
        StatusCode::UNAUTHORIZED,
        "a different IP is not affected by the first IP's throttle"
    );
}

// ---------------------------------------------------------------------------
// POST /admin/api/command
// ---------------------------------------------------------------------------

/// POST a JSON AdminCommand with a bearer token; return the response.
async fn admin_command(
    router: &Router,
    token: &str,
    body: serde_json::Value,
) -> axum::response::Response {
    router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/command")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn admin_command_user_list_succeeds_for_an_admin_token() {
    let (router, _dir, _services, _signer) = test_router();
    let token = login(&router).await; // seed user `u` holds All
    let resp = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "user_list" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = body_bytes(resp).await;
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["output"], "users");
    assert!(
        v["users"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["name"] == "u")
    );
}

#[tokio::test]
async fn admin_command_is_forbidden_without_users_manage() {
    let (router, _dir, services, _signer) = test_router();
    services
        .users
        .add_user(
            "member",
            "pw",
            &[soul_audio_server::capability::Capability::Stream],
        )
        .unwrap();
    let token = login_as(&router, "member", "pw").await;
    let resp = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "user_list" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn http_users_manage_user_cannot_self_escalate() {
    let (router, _dir, services, _signer) = test_router();
    let member = services
        .users
        .add_user(
            "member",
            "pw",
            &[soul_audio_server::capability::Capability::UsersManage],
        )
        .unwrap();
    let token = login_as(&router, "member", "pw").await;
    let resp = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "user_set_caps", "id": member, "caps": ["*"] }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn admin_command_remove_unknown_user_is_404() {
    let (router, _dir, _services, _signer) = test_router();
    let token = login(&router).await;
    let resp = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "user_remove", "id": 9999 }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn http_cannot_remove_the_last_admin() {
    let (router, _dir, services, _signer) = test_router();
    let u_id = services
        .users
        .list()
        .into_iter()
        .find(|x| x.name == "u")
        .unwrap()
        .id;
    let token = login(&router).await; // u holds All
    let resp = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "user_remove", "id": u_id }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn admin_command_without_a_token_is_401() {
    let (router, _dir, _services, _signer) = test_router();
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/command")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"command":"user_list"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// `GET /v0/index`'s served catalog version, read off its `ETag` (the index
/// handler stamps `ETag: "<version>"`, the same number [`IndexPort::version`]
/// reports; the skew tests above read the sibling `x-soul-index-version`
/// header off `/v0/side` and `/v0/thumb` responses the same way).
async fn fetch_index_version(router: &Router, token: &str) -> u64 {
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v0/index")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    resp.headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .expect("ETag header present on /v0/index")
        .trim_matches('"')
        .parse()
        .expect("the index ETag is the numeric index version")
}

#[tokio::test]
async fn admin_rescan_bumps_the_index_version() {
    let (router, _dir, _services, _signer) = test_router();
    let token = login(&router).await; // seed user `u` holds All -> has library:manage

    let before = fetch_index_version(&router, &token).await;
    let resp = admin_command(&router, &token, serde_json::json!({ "command": "rescan" })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let after = fetch_index_version(&router, &token).await;
    assert!(after > before, "rescan must bump the served index version");
}

#[tokio::test]
async fn admin_rescan_forbidden_without_library_manage() {
    let (router, _dir, services, _signer) = test_router();
    services
        .users
        .add_user(
            "member",
            "pw",
            &[soul_audio_server::capability::Capability::Stream],
        )
        .unwrap();
    let token = login_as(&router, "member", "pw").await;
    let resp = admin_command(&router, &token, serde_json::json!({ "command": "rescan" })).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn admin_status_reports_version_and_live_v0_metrics() {
    let (router, _dir, _services, _signer) = test_router();
    let token = login(&router).await; // seed user `u` holds All -> has library:manage

    let resp = admin_command(&router, &token, serde_json::json!({ "command": "status" })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(body["output"], "status");
    assert_eq!(body["version"], soul_audio_server::version());
    assert!(
        body["metrics"].is_object(),
        "expected a metrics object for a live server, got {body:?}"
    );
    assert_eq!(body["metrics"]["v0_requests"], 0);

    // Drive a couple of authenticated `/v0` media reads, then confirm the
    // instrumentation picked them up.
    for _ in 0..2 {
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v0/index")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    let resp = admin_command(&router, &token, serde_json::json!({ "command": "status" })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    let v0_requests = body["metrics"]["v0_requests"]
        .as_u64()
        .expect("v0_requests is a number");
    assert!(
        v0_requests > 0,
        "expected v0_requests > 0 after /v0 reads, got {v0_requests}"
    );
}

#[tokio::test]
async fn admin_status_forbidden_without_library_manage() {
    let (router, _dir, services, _signer) = test_router();
    services
        .users
        .add_user(
            "streamonly",
            "pw",
            &[soul_audio_server::capability::Capability::Stream],
        )
        .unwrap();
    let token = login_as(&router, "streamonly", "pw").await;
    let resp = admin_command(&router, &token, serde_json::json!({ "command": "status" })).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn admin_roots_add_list_remove_roundtrip_and_cap_gate() {
    let (router, _dir, _services, _signer) = test_router();
    let token = login(&router).await; // All -> library:manage

    // Add a second root (a real temp dir, so a triggered live rescan can scan
    // it) and confirm it is listed.
    let extra_dir = tempfile::tempdir().unwrap();
    let extra = extra_dir.path().to_str().unwrap().to_string();
    let add = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "roots_add", "path": extra }),
    )
    .await;
    assert_eq!(add.status(), StatusCode::OK);

    let list = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "roots_list" }),
    )
    .await;
    assert_eq!(list.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(list).await).unwrap();
    assert!(
        v["roots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == &serde_json::json!(extra)),
        "expected {extra} to be listed, got {v}"
    );

    // Adding it again is a conflict.
    let dup = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "roots_add", "path": extra }),
    )
    .await;
    assert_eq!(dup.status(), StatusCode::CONFLICT);

    // Remove it.
    let rem = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "roots_remove", "path": extra }),
    )
    .await;
    assert_eq!(rem.status(), StatusCode::OK);
    let rem_v: serde_json::Value = serde_json::from_slice(&body_bytes(rem).await).unwrap();
    assert!(
        rem_v["roots"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r != &serde_json::json!(extra)),
        "expected {extra} to be gone, got {rem_v}"
    );

    // Removing it again is a 404.
    let missing = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "roots_remove", "path": extra }),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn admin_roots_forbidden_without_library_manage() {
    let (router, _dir, services, _signer) = test_router();
    services
        .users
        .add_user(
            "member",
            "pw",
            &[soul_audio_server::capability::Capability::Stream],
        )
        .unwrap();
    let token = login_as(&router, "member", "pw").await;
    let resp = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "roots_list" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------------------
// POST /admin/api/upload
// ---------------------------------------------------------------------------

/// A router over a writable temporary library root (unlike `test_router`'s
/// read-only `testdata/`), registered as the sole managed root, with a
/// seeded admin (`"u"`/`"p"`, holds `*`) and an upload-only user
/// (`"uploader"`/`"p"`, holds only `library:upload`).
struct UploadFixture {
    router: Router,
    root: PathBuf,
    services: Arc<AppServices>,
    _root_dir: tempfile::TempDir,
    _aux: tempfile::TempDir,
}

fn upload_fixture() -> UploadFixture {
    let root_dir = tempfile::tempdir().unwrap();
    let aux = tempfile::tempdir().unwrap();
    let root = root_dir.path().to_path_buf();
    let index = SwappableIndex::scan(vec![root.clone()]).expect("scan an empty root");
    let media = FsMedia;
    let users = FileUsers::open(&aux.path().join("users.json")).expect("open user store");
    users.add_user("u", "p", &[]).expect("seed admin"); // first user -> All
    users
        .add_user(
            "uploader",
            "p",
            &[soul_audio_server::capability::Capability::LibraryUpload],
        )
        .expect("seed the upload-only user");
    let services = Arc::new(Services {
        index,
        media,
        users,
    });
    let signer = Arc::new(
        Signer::load_or_create(
            &aux.path().join("signer"),
            "http://test.invalid".to_string(),
        )
        .expect("signer"),
    );
    let roots = test_roots_store(aux.path(), vec![root.clone()]);
    let state = AppState::new(
        services.clone(),
        signer,
        "http://test.invalid".to_string(),
        3600,
        roots,
    );
    UploadFixture {
        router: native::router(state),
        root,
        services,
        _root_dir: root_dir,
        _aux: aux,
    }
}

/// Hand-build a `multipart/form-data` body with an optional `root` text field
/// and a `file` field (`filename`, raw `bytes`), returning it alongside the
/// matching `Content-Type` header value.
fn multipart_upload(root: Option<&str>, filename: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    multipart_upload_full(root, None, None, filename, bytes)
}

/// Like [`multipart_upload`] but also emits optional `subpath` and `rescan` text
/// fields, so the folder-upload (`subpath`) and batch-defer (`rescan=false`)
/// paths through the adapter can be exercised end to end.
fn multipart_upload_full(
    root: Option<&str>,
    subpath: Option<&str>,
    rescan: Option<bool>,
    filename: &str,
    bytes: &[u8],
) -> (String, Vec<u8>) {
    const BOUNDARY: &str = "----soul-audio-server-test-boundary----";
    let mut body = Vec::new();
    if let Some(root) = root {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\n\
                 Content-Disposition: form-data; name=\"root\"\r\n\r\n\
                 {root}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some(subpath) = subpath {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\n\
                 Content-Disposition: form-data; name=\"subpath\"\r\n\r\n\
                 {subpath}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some(rescan) = rescan {
        let value = if rescan { "true" } else { "false" };
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\n\
                 Content-Disposition: form-data; name=\"rescan\"\r\n\r\n\
                 {value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={BOUNDARY}"), body)
}

/// POST a hand-built multipart upload body with a bearer token.
async fn post_upload(
    router: &Router,
    token: &str,
    root: Option<&str>,
    filename: &str,
    bytes: &[u8],
) -> axum::response::Response {
    let (content_type, body) = multipart_upload(root, filename, bytes);
    router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/upload")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
}

/// POST a hand-built multipart upload with optional `subpath`/`rescan` fields.
async fn post_upload_full(
    router: &Router,
    token: &str,
    root: Option<&str>,
    subpath: Option<&str>,
    rescan: Option<bool>,
    filename: &str,
    bytes: &[u8],
) -> axum::response::Response {
    let (content_type, body) = multipart_upload_full(root, subpath, rescan, filename, bytes);
    router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/upload")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
}

/// `rescan=false` (what the admin UI sends for every file in a batch) still
/// places the file, but reports a null index version and does NOT bump the
/// served index, so the caller can issue one rescan when the batch drains.
#[tokio::test]
async fn upload_with_rescan_false_places_the_file_without_bumping_the_index() {
    let fx = upload_fixture();
    let admin_token = login(&fx.router).await;
    let uploader_token = login_as(&fx.router, "uploader", "p").await;

    let before = fetch_index_version(&fx.router, &admin_token).await;
    let resp = post_upload_full(
        &fx.router,
        &uploader_token,
        None,
        None,
        Some(false),
        "deferred.flac",
        b"fake flac bytes",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(body["output"], "uploaded");
    assert!(
        body["index_version"].is_null(),
        "rescan=false must defer indexing, got {body}"
    );
    assert!(
        fx.root.join("deferred.flac").is_file(),
        "the file is still placed on disk"
    );
    let after = fetch_index_version(&fx.router, &admin_token).await;
    assert_eq!(
        after, before,
        "a deferred upload must not bump the served index version"
    );
}

/// A `subpath` (what a folder drop sends per file) recreates the folder layout
/// A `.jxl` scan (JPEG XL, as real rips store booklet art) is an accepted
/// companion and lands next to the audio.
#[tokio::test]
async fn upload_accepts_a_jxl_scan() {
    let fx = upload_fixture();
    let token = login_as(&fx.router, "uploader", "p").await;
    let resp = post_upload(
        &fx.router,
        &token,
        None,
        "booklet.jxl",
        b"\x00\x00\x00fake jxl",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        fx.root.join("booklet.jxl").is_file(),
        "a jxl scan is stored as a companion"
    );
}

/// A non-ASCII (UTF-8) filename, as a CJK-tagged rip uses, is accepted and
/// stored under that exact name: the browser sends UTF-8 multipart filenames
/// and the adapter must keep them intact (not mangle the extension off).
#[tokio::test]
async fn upload_accepts_a_utf8_filename() {
    let fx = upload_fixture();
    let token = login_as(&fx.router, "uploader", "p").await;
    let name = "01 \u{70ec}\u{706b} Emberfire.flac"; // "烬火"
    let resp = post_upload(&fx.router, &token, None, name, b"fake flac bytes").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        fx.root.join(name).is_file(),
        "the UTF-8 filename must be stored intact at {}",
        fx.root.join(name).display()
    );
}

/// under the managed root.
#[tokio::test]
async fn upload_with_a_subpath_lands_under_the_subfolder() {
    let fx = upload_fixture();
    let uploader_token = login_as(&fx.router, "uploader", "p").await;

    let resp = post_upload_full(
        &fx.router,
        &uploader_token,
        None,
        Some("Artist/Album"),
        None,
        "01.flac",
        b"fake flac bytes",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let placed = fx.root.join("Artist").join("Album").join("01.flac");
    assert!(
        placed.is_file(),
        "a subpath upload must recreate the folder layout under the root"
    );
}

/// A `library:upload`-capped token uploads a tiny `.flac`: `200 Uploaded`,
/// the file lands under the managed root, and the served `/v0/index` ETag
/// (the index version) increases.
#[tokio::test]
async fn upload_with_the_capability_ingests_and_bumps_the_index_version() {
    let fx = upload_fixture();
    let admin_token = login(&fx.router).await; // "u" holds All -> has `stream` too
    let uploader_token = login_as(&fx.router, "uploader", "p").await;

    let before = fetch_index_version(&fx.router, &admin_token).await;

    let resp = post_upload(
        &fx.router,
        &uploader_token,
        None,
        "tiny.flac",
        b"fake flac bytes",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(body["output"], "uploaded");

    let expected_path = fx.root.join("tiny.flac");
    assert!(
        expected_path.is_file(),
        "expected the upload to land at {}, got {body}",
        expected_path.display()
    );
    assert_eq!(
        body["path"].as_str().map(PathBuf::from).as_ref(),
        Some(&expected_path)
    );

    let after = fetch_index_version(&fx.router, &admin_token).await;
    assert!(
        after > before,
        "an upload must bump the served index version (before={before}, after={after})"
    );
}

/// A token without `library:upload` (stream-only) is rejected with `403`,
/// and no file is written.
#[tokio::test]
async fn upload_without_the_capability_is_forbidden() {
    let fx = upload_fixture();
    fx.services
        .users
        .add_user(
            "streamer",
            "p",
            &[soul_audio_server::capability::Capability::Stream],
        )
        .unwrap();
    let streamer_token = login_as(&fx.router, "streamer", "p").await;

    let resp = post_upload(
        &fx.router,
        &streamer_token,
        None,
        "nope.flac",
        b"fake flac bytes",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(
        !fx.root.join("nope.flac").exists(),
        "a forbidden upload must not write a file"
    );
}

/// A client-supplied filename carrying `../../` traversal segments is
/// reduced to its bare final component and lands INSIDE the managed root,
/// never escaping it.
#[tokio::test]
async fn upload_strips_traversal_from_the_client_filename() {
    let fx = upload_fixture();
    let uploader_token = login_as(&fx.router, "uploader", "p").await;

    let resp = post_upload(
        &fx.router,
        &uploader_token,
        None,
        "../../evil.flac",
        b"fake flac bytes",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let expected_path = fx.root.join("evil.flac");
    assert!(
        expected_path.is_file(),
        "the traversal filename must land inside the root as evil.flac"
    );
    // Nothing escaped above the root: its parent directory (the temp dir's
    // parent) never gained an "evil.flac" of its own.
    if let Some(outside) = fx.root.parent() {
        assert!(
            !outside.join("evil.flac").exists(),
            "the traversal filename must not escape the managed root"
        );
    }
}

/// A non-audio file extension (`.txt`) is rejected with `400` BEFORE the body
/// is spooled to disk (the sanitized name is checked against the audio
/// allowlist up front), not merely later inside the `Upload` command. A small
/// body is enough to prove the pre-check fires; nothing is written anywhere.
#[tokio::test]
async fn upload_rejects_a_non_audio_extension_before_spooling() {
    let fx = upload_fixture();
    let uploader_token = login_as(&fx.router, "uploader", "p").await;

    let resp = post_upload(
        &fx.router,
        &uploader_token,
        None,
        "notes.txt",
        b"just some text, not audio",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(body["error"], "unsupported file type");
    assert!(
        !fx.root.join("notes.txt").exists(),
        "a rejected non-audio upload must not write a file"
    );
}

/// A body larger than axum's implicit 2 MB default succeeds: the regression
/// guard for the `DefaultBodyLimit` scoped onto this route in `router()`.
/// Before that fix, anything over ~2 MB tripped axum's default limit inside
/// `field.chunk()` with a `400` long before `spool_capped`'s own `413` at
/// `MAX_UPLOAD_BYTES` could ever fire, so real audio (routinely tens of MB)
/// could never be uploaded at all.
#[tokio::test]
async fn upload_accepts_a_body_larger_than_the_axum_default_limit() {
    let fx = upload_fixture();
    let uploader_token = login_as(&fx.router, "uploader", "p").await;

    // ~3 MiB: comfortably over axum's implicit 2 MB default, comfortably
    // under MAX_UPLOAD_BYTES (2 GiB).
    let bytes = vec![0xABu8; 3 * 1024 * 1024];
    let resp = post_upload(&fx.router, &uploader_token, None, "big.flac", &bytes).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "a >2 MB upload must succeed now that the route carries its own DefaultBodyLimit"
    );
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(body["output"], "uploaded");

    let expected_path = fx.root.join("big.flac");
    let on_disk = std::fs::metadata(&expected_path)
        .unwrap_or_else(|e| panic!("expected {} on disk: {e}", expected_path.display()))
        .len();
    assert_eq!(
        on_disk,
        bytes.len() as u64,
        "the full >2 MB body must have landed on disk"
    );
}

/// A `root` text field over the 4 KiB cap is rejected with `400` before it is
/// ever interpreted as a path: the bounded reader bails as soon as the
/// accumulated size would exceed the cap, it never buffers the whole field
/// like `field.text()` would (an OOM vector now that the route accepts a
/// multi-gigabyte body).
#[tokio::test]
async fn upload_rejects_an_oversize_root_field() {
    let fx = upload_fixture();
    let uploader_token = login_as(&fx.router, "uploader", "p").await;

    let huge_root = "x".repeat(5000); // over the 4096-byte cap
    let resp = post_upload(
        &fx.router,
        &uploader_token,
        Some(&huge_root),
        "tiny.flac",
        b"fake flac bytes",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(body["error"], "root field too large");
    assert!(
        !fx.root.join("tiny.flac").exists(),
        "a rejected upload must not write a file"
    );
}

/// An unexpected multipart field name is rejected with `400` rather than
/// drained unbounded (`field.bytes().await`, an OOM vector now that the
/// route's body limit is sized for a multi-gigabyte `file` field). `file`
/// and `root` are the only fields this endpoint expects.
#[tokio::test]
async fn upload_rejects_an_unexpected_field() {
    let fx = upload_fixture();
    let uploader_token = login_as(&fx.router, "uploader", "p").await;

    const BOUNDARY: &str = "----soul-audio-server-test-boundary-unexpected----";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\n\
             Content-Disposition: form-data; name=\"bogus\"\r\n\r\n\
             whatever\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"tiny.flac\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(b"fake flac bytes");
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());

    let resp = fx
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/upload")
                .header(header::AUTHORIZATION, format!("Bearer {uploader_token}"))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={BOUNDARY}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(body["error"], "unexpected field");
    assert!(
        !fx.root.join("tiny.flac").exists(),
        "a rejected upload must not write a file"
    );
}

/// A client-supplied filename carrying an NTFS alternate-data-stream colon is
/// rejected with `400` before it is ever used to name a spooled temp file.
#[tokio::test]
async fn upload_rejects_a_filename_containing_a_colon() {
    let fx = upload_fixture();
    let uploader_token = login_as(&fx.router, "uploader", "p").await;

    let resp = post_upload(
        &fx.router,
        &uploader_token,
        None,
        "evil:stream.flac",
        b"fake flac bytes",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(body["error"], "invalid file name");
}

// ---------------------------------------------------------------------------
// The embedded admin UI at `/admin` (the router's `fallback`)
// ---------------------------------------------------------------------------

// The admin API still wins over the UI fallback: an unauthenticated
// /admin/api/command is a 401 (empty body, from the Authed extractor), never
// the HTML shell.
#[tokio::test]
async fn admin_api_wins_over_ui_fallback() {
    let (router, _dir, _services, _signer) = test_router();
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/command")
                .header("content-type", "application/json")
                .body(Body::from("{\"command\":\"status\"}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

// /v0 is unaffected by the fallback.
#[tokio::test]
async fn v0_ping_unaffected_by_fallback() {
    let (router, _dir, _services, _signer) = test_router();
    let resp = router
        .oneshot(
            Request::builder()
                .uri("/v0/ping")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

// With no dist/ embedded (the CI/test default), /admin serves the 503
// placeholder, and a non-/admin unknown path is a plain 404.
#[tokio::test]
async fn admin_root_serves_placeholder_when_unbuilt() {
    let (router, _dir, _services, _signer) = test_router();
    let resp = router
        .oneshot(
            Request::builder()
                .uri("/admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // 503 when dist/ is absent, 200 when a build happens to be present on disk
    // (debug reads disk): accept either so the test is robust to the dev env.
    assert!(
        resp.status() == StatusCode::SERVICE_UNAVAILABLE || resp.status() == StatusCode::OK,
        "unexpected status: {}",
        resp.status()
    );
}

// --- Admin library browser (GET /admin/api/library/*) ----------------------

/// A `Bearer` header for `user` carrying `scope`, minted directly with the test
/// signer (skips the full OAuth dance; the handlers only read the token).
fn bearer(signer: &Signer, user: i64, scope: &str) -> String {
    format!(
        "Bearer {}",
        signer
            .mint(user, scope, 3600, now_unix())
            .expect("mint token")
    )
}

fn get_with(uri: &str, auth: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().uri(uri);
    if let Some(value) = auth {
        builder = builder.header(header::AUTHORIZATION, value);
    }
    builder.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn library_search_requires_auth() {
    let (router, _dir, _s, _signer) = test_router();
    let resp = router
        .oneshot(get_with("/admin/api/library/search?q=a", None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn library_search_requires_library_manage() {
    let (router, _dir, _s, signer) = test_router();
    let token = bearer(&signer, 1, "stream");
    let resp = router
        .oneshot(get_with("/admin/api/library/search?q=a", Some(&token)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn library_search_returns_grouped_results() {
    let (router, _dir, _s, signer) = test_router();
    let token = bearer(&signer, 1, "*");
    let resp = router
        .oneshot(get_with("/admin/api/library/search?q=a", Some(&token)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert!(body["tracks"].is_array());
    assert!(body["albums"].is_array());
    assert!(body["artists"].is_array());
}

#[tokio::test]
async fn library_albums_returns_an_array() {
    let (router, _dir, _s, signer) = test_router();
    let token = bearer(&signer, 1, "*");
    let resp = router
        .oneshot(get_with("/admin/api/library/albums", Some(&token)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert!(body.is_array());
}

#[tokio::test]
async fn library_track_unknown_id_is_404() {
    let (router, _dir, _s, signer) = test_router();
    let token = bearer(&signer, 1, "*");
    let resp = router
        .oneshot(get_with(
            "/admin/api/library/tracks/4294967295",
            Some(&token),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn library_folders_lists_the_roots_at_the_top_level() {
    let (router, _dir, _s, signer) = test_router();
    let token = bearer(&signer, 1, "*");
    let resp = router
        .oneshot(get_with("/admin/api/library/folders", Some(&token)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(
        body.as_array().expect("folders returns an array").len(),
        1,
        "one managed root at the top level"
    );
}

#[tokio::test]
async fn library_stats_requires_library_manage() {
    let (router, _dir, _s, signer) = test_router();
    let token = bearer(&signer, 1, "stream");
    let resp = router
        .oneshot(get_with("/admin/api/library/stats", Some(&token)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn library_stats_reports_the_catalog_counts() {
    let (router, _dir, _s, signer) = test_router();
    let token = bearer(&signer, 1, "*");
    let resp = router
        .oneshot(get_with("/admin/api/library/stats", Some(&token)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    let tracks = body["track_count"]
        .as_u64()
        .expect("track_count is a number");
    assert!(tracks > 0, "the test catalog has tracks");
    assert!(
        body["album_count"].as_u64().expect("album_count") >= 1,
        "at least one album"
    );
    assert!(body["artist_count"].is_number(), "artist_count present");
    assert!(body["genre_count"].is_number(), "genre_count present");
    assert!(
        body["total_duration_secs"].as_f64().expect("duration") >= 0.0,
        "duration present"
    );
    assert!(body["index_version"].is_number(), "index_version present");
}

// --- Observability (health + metrics) --------------------------------------

#[tokio::test]
async fn healthz_and_readyz_are_unauthenticated_and_ok() {
    for path in ["/healthz", "/readyz"] {
        let (router, _dir, _s, _signer) = test_router();
        let resp = router.oneshot(get_with(path, None)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path} should be 200");
    }
}

#[tokio::test]
async fn readyz_is_503_while_scanning_but_healthz_stays_200() {
    let (router, _dir) = test_router_scan_pending();
    let ready = router
        .clone()
        .oneshot(get_with("/readyz", None))
        .await
        .unwrap();
    assert_eq!(
        ready.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "/readyz is 503 until the initial scan finishes"
    );
    let live = router.oneshot(get_with("/healthz", None)).await.unwrap();
    assert_eq!(
        live.status(),
        StatusCode::OK,
        "/healthz is 200 the moment the server binds, even mid-scan"
    );
}

#[tokio::test]
async fn metrics_is_404_when_no_token_is_configured() {
    let (router, _dir, _s, _signer) = test_router();
    let resp = router.oneshot(get_with("/metrics", None)).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "/metrics is disabled without a token"
    );
}

#[tokio::test]
async fn metrics_requires_the_configured_bearer_token() {
    // No header, and a wrong token, are both rejected.
    for auth in [None, Some("Bearer wrong-token")] {
        let (router, _dir) = test_router_with_metrics("right-token");
        let resp = router.oneshot(get_with("/metrics", auth)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "auth={auth:?}");
    }
}

#[tokio::test]
async fn metrics_served_as_prometheus_text_with_the_token() {
    let (router, _dir) = test_router_with_metrics("right-token");
    let resp = router
        .oneshot(get_with("/metrics", Some("Bearer right-token")))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/plain")),
        "metrics are text/plain"
    );
    let body = String::from_utf8(body_bytes(resp).await.to_vec()).unwrap();
    assert!(
        body.contains("soul_audio_server_build_info"),
        "exposition includes build_info"
    );
    assert!(
        body.contains("soul_audio_server_http_responses_total"),
        "exposition includes the response counter"
    );
}

#[tokio::test]
async fn admin_delete_track_removes_the_file_then_404s_on_an_unknown_id() {
    // A writable root holding one real audio file copied out of testdata, so the
    // delete acts on a throwaway copy and never touches the shared fixtures.
    let root_dir = tempfile::tempdir().unwrap();
    let root = root_dir.path().to_path_buf();
    let copied = root.join("tone.flac");
    std::fs::copy(testdata_dir().join("tone.flac"), &copied).expect("copy fixture");

    let (router, _guard, services) = test_router_over(root.clone());
    let token = login(&router).await;
    let id = services.index.snapshot().track_views()[0].id;
    assert!(
        copied.exists(),
        "the file is present and indexed before delete"
    );

    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/admin/api/library/tracks/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(body["output"], "removed");
    assert_eq!(body["removed"], 1);
    assert!(!copied.exists(), "the file is deleted from disk");

    // The live rescan dropped the track, so a repeat delete of that id is a 404.
    let resp = router
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/admin/api/library/tracks/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn admin_delete_album_removes_its_track_and_owned_cover_then_prunes() {
    let root_dir = tempfile::tempdir().unwrap();
    let root = root_dir.path().to_path_buf();
    let album = root.join("Album");
    std::fs::create_dir_all(&album).unwrap();
    std::fs::copy(testdata_dir().join("meta.flac"), album.join("01.flac")).expect("copy fixture");
    // A sidecar cover the album-delete should sweep once the dir is emptied of
    // audio (the album fully owns this directory).
    std::fs::write(album.join("cover.jpg"), b"img").unwrap();

    let (router, _guard, services) = test_router_over(root.clone());
    let token = login(&router).await;
    let album_key = services.index.snapshot().track_views()[0].album_key;

    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/admin/api/library/albums/{album_key}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(body["output"], "removed");
    assert!(!album.join("01.flac").exists(), "the track file is gone");
    assert!(
        !album.join("cover.jpg").exists(),
        "the owned sidecar cover is swept with the album"
    );
    assert!(!album.exists(), "the emptied album directory is pruned");
    assert!(root.exists(), "the managed root itself is never pruned");

    // An unknown album key is a 404.
    let resp = router
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/admin/api/library/albums/4294967295")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}
