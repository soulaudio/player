# Rust

## Toolchains (ADR 0023)

1. Root, host and the small workspaces: `rust-toolchain.toml`, an exact stable (`X.Y.Z`),
   matched to the toolchain `soul-audio-core` is validated against. Bump it in lockstep with
   core, deliberately.
2. `app/`: `app/rust-toolchain.toml`, a dated nightly (`nightly-YYYY-MM-DD`). Rune needs
   unstable compiler features. Bump deliberately; nightly can break.
3. rustup picks the pin from the directory. Workflows never install or select another
   toolchain (`dtolnay/rust-toolchain`, `rustup default`, `cargo +x`); the only exception is
   `RUSTUP_TOOLCHAIN: stable` for prebuilt tools in `ci-security.yml`.
4. `xtask` calls the rustup shim per workspace so each one gets its own pin.

## Rules the codebase keeps

1. **No `unsafe`.** The workspace lints set `unsafe_code = "forbid"`.
2. **Clippy is clean.** `cargo clippy --all-targets -- -D warnings`. `clippy::all` is deny;
   a curated set (`cognitive_complexity`, `redundant_clone`, `needless_collect`, ...) is warn
   and promoted by `-D warnings`. See `[workspace.lints]` in `Cargo.toml`.
3. `cognitive-complexity-threshold` in `clippy.toml` is a ratchet: new functions above it fail.
4. **`cargo fmt` is law.** No hand formatting. The pre-commit hook formats staged files.
5. The catalog is read only through `soul-audio-library`; `clippy.toml` bans the raw readers
   (ADR 0016). Keep the `app/` and host copies of `clippy.toml` in sync.
6. No GUI or windowing crate below the UI head: `deny.toml` `[bans]` and the backend
   `architecture` test (keep the `FORBIDDEN` list in sync with `deny.toml`). The GUI stack is
   allowed only in `app/` (`deny.app.toml`).
7. No unused dependencies (`cargo-machete`). Licenses, bans and sources: `cargo-deny`.
8. Code duplication is ratcheted by jscpd (`.jscpd.json`). Share a helper instead of copying.
9. Files max 400 lines; `docs/guardrails/size-baseline.json` lists older files that may only
   shrink. Remove a baseline entry when the file fits.

## Dependencies

1. A new crate needs a reason: check it in `deny.toml` (license, source) and keep the
   lockfile change small. `Cargo.lock` is committed for every workspace.
2. `soul-audio-core` is a git dependency fetched with the git CLI (`.cargo/config.toml`).
3. `embedded-io` is pinned to 0.6 to match core; bump both together.
4. Dependabot opens dependency PRs; review the lockfile diff like code.

## Node (admin UI, website)

1. `.node-version` pins Node exactly; `package.json` `engines` and `.npmrc`
   `engine-strict=true` refuse other versions.
2. Install with `npm ci --ignore-scripts` unless a build step really needs scripts.
