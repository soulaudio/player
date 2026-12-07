# soul-server admin, Phase D: themed desktop login page (implementation plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax. One task.

**Goal:** Restyle the server-rendered `/authorize` login page (`render_login_form`) with the Soul Audio brand palette so the desktop client's sign-in screen matches the web admin UI, without changing any OAuth behavior.

**Architecture:** `render_login_form` stays a server-side `format!` HTML string with inline `<style>` (no template-engine dependency, matching the current design) and every echoed value HTML-escaped. Only the presentation changes: the brand palette is inlined as CSS custom properties (light + a `prefers-color-scheme: dark` block), a brand mark is added, and the generic purple accent is replaced by the brand accent. The form's action, method, field names, hidden OAuth parameters, and the `{error}`/`{scope}` conditionals are preserved exactly, because this page is the desktop app's OAuth redirect target and the PKCE flow depends on them.

**Tech Stack:** Rust (`axum` 0.7), one function in `crates/soul-server/src/proto/native.rs`.

## Global Constraints

- Edition 2024; `#![deny(missing_docs)]`. No em-dashes anywhere (the `prose` CI job + hooks). Conventional Commits, no attribution. `CARGO_TARGET_DIR=E:/soul-target`; host clippy `E:/soul-target-host`.
- **Do NOT change the form's functional contract**: the `<form method="post" action="/authorize">`, the hidden inputs (`response_type=code`, `client_id=soul-player`, `redirect_uri`, `code_challenge`, `code_challenge_method=S256`, `state`, and the optional `scope`), the `username`/`password` fields and their `name`/`autocomplete`/`autofocus`/`required` attributes, and the `{error_html}`/`{scope_field}` insertion points must all remain. Keep every `html_escape(...)` call on echoed values (XSS). No new dependency (stay a `format!` string). Do NOT touch `verify`/`Signer::verify`.
- Verify the HOST workspace clippy before push (adding no public-signature change, but confirm). Stage only `native.rs` (+ `tests/http.rs` if a test is added there).
- Brand palette (inlined hex; the server page cannot load the SPA `theme.css`):
  - Light: `bg #fbfaf8 · card #f7f6f2 · fg #2c2621 · accent #c07859 · accent-foreground #1b140f · border #e5e1dc · muted(text-secondary) #6b6157 · danger #b23a32`
  - Dark: `bg #110f1a · card #1b1825 · fg #e9e9ed · accent #dd9a3c · accent-foreground #1b140f · border #2a2735 · muted #9a94ab · danger #e2726a`

---

### Task 1: Restyle `render_login_form`

**Files:**
- Modify: `crates/soul-server/src/proto/native.rs` (`render_login_form`, currently at ~line 1159)
- Test: `crates/soul-server/tests/http.rs` (one themed-markup assertion; the existing `/authorize` tests must still pass unchanged)

**Interfaces:**
- Consumes: the `ValidAuthorize { redirect_uri, code_challenge, state, scope: Option<String> }` input and the `error: Option<&str>` arg (unchanged signature).
- Produces: the same `Html(...)` response, restyled. No caller changes.

- [ ] **Step 1: Replace the `<style>` + add a brand mark (keep the body/form markup and all placeholders)**

Rewrite the `Html(format!( ... ))` body. The CSS uses brand tokens as custom properties (remember: inside `format!`, every literal `{` and `}` in the CSS MUST be doubled to `{{` / `}}`; the named args stay `{error_html}`, `{redirect_uri}`, `{code_challenge}`, `{state}`, `{scope_field}`). Target markup:

```html
<!doctype html>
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
<div><div class="name">Soul Audio</div><div class="tag">Remote source</div></div>
</div>
<hr>
<h1>Sign in to soul-player</h1>
<p class="sub">Connecting a remote source</p>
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
```

Keep the `error_html`/`scope_field` computations above the `format!` exactly as they are (they already HTML-escape). Keep the `format!` named-argument bindings (`error_html = error_html, redirect_uri = html_escape(&valid.redirect_uri), ...`).

- [ ] **Step 2: Verify the existing `/authorize` behavior is unchanged**

The existing tests that render the login form (a `GET /authorize` with valid params returns 200 HTML containing the hidden fields; a bad-credential `POST /authorize` re-renders with the error) MUST still pass. Run them:
```
CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server
```
If a test asserts a specific old color or the old markup structure (unlikely, but check), update ONLY the presentation assertion, never the functional one.

- [ ] **Step 3: Add one themed-markup assertion**

In `tests/http.rs`, extend an existing `/authorize` render test (or add a small one) to assert the themed output: the response body contains the brand accent hex (`#c07859`) and the brand mark text (`Soul Audio`), AND still contains the critical hidden fields (`name="code_challenge"`, `name="state"`, `action="/authorize"`). This locks in both the restyle and the preserved OAuth contract.

- [ ] **Step 4: Verify (incl host) + commit**
```
CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server
CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings
CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings
cargo fmt -p soul-server
```
```bash
git add crates/soul-server/src/proto/native.rs crates/soul-server/tests/http.rs
git commit -m "feat(server): theme the desktop login page with the brand palette"
```

## Self-Review

- **Spec coverage:** realizes section 7 (restyle `render_login_form` with the shared tokens, server-rendered, no template dependency). The web SPA login was built in C2; this themes the desktop OAuth login so both screens look like one product.
- **No placeholders:** the complete restyled markup is given; the brace-doubling and preserved placeholders/escapes are called out explicitly.
- **Risk notes for the reviewer:** (1) the ONLY real risk is breaking the OAuth form contract (a dropped/renamed hidden field, action, or an un-escaped echoed value) while restyling, the Step 3 assertion and the preserved existing tests guard this; (2) `format!` brace-doubling in the enlarged CSS is the easy mistake (a single `{` not doubled fails to compile or mis-parses), a clean `cargo build` plus the render test catch it; (3) the brand `--accent-fg` (#1b140f) on both accents is the same contrast decision the SPA made.
