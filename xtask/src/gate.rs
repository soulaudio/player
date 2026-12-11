//! Change-scoped quality gate for player.
//!
//! -ng is six independent cargo workspaces (each with its own Cargo.lock). We
//! route the changed files to the affected workspaces and run fmt/clippy/test
//! only there. A repo-infra change (root Cargo.toml, .github, xtask, lefthook,
//! .cargo) forces every workspace. Docs-only changes run nothing but fmt.
//!
//! Scoping is per WORKSPACE, not per crate: these workspaces are small (root is
//! two crates, the rest one each), so the workspace is the natural grain.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

/// A cargo workspace root, `dir` relative to the repo root. The root workspace
/// is `dir = "."`; its members (soul-player-backend, soul-audio-server) therefore map
/// to "root" by falling through the non-root matcher.
pub struct Ws {
    pub name: &'static str,
    pub dir: &'static str,
}

pub const WORKSPACES: &[Ws] = &[
    Ws {
        name: "root",
        dir: ".",
    },
    Ws {
        name: "app",
        dir: "app",
    },
    Ws {
        name: "host",
        dir: "crates/soul-player-host",
    },
    Ws {
        name: "alloc-probe",
        dir: "crates/alloc-probe",
    },
    Ws {
        name: "window-icon",
        dir: "crates/soul-window-icon",
    },
    Ws {
        name: "dsdgen",
        dir: "scripts/demo-library/dsdgen",
    },
];

pub fn ws_by_name(name: &str) -> &'static Ws {
    WORKSPACES
        .iter()
        .find(|w| w.name == name)
        .expect("known workspace name")
}

pub enum Affected {
    /// Every workspace must run (repo-infra change); the string is the reason.
    All(String),
    /// Only these workspaces changed. Empty = docs/non-build only.
    Some(BTreeSet<&'static str>),
}

fn is_docs(f: &str) -> bool {
    f.ends_with(".md") || f.starts_with("docs/") || f == "LICENSE"
}

/// Repo-wide files whose change can affect every workspace's build.
fn is_repo_infra(f: &str) -> bool {
    matches!(
        f,
        "Cargo.toml"
            | "Cargo.lock"
            | "rust-toolchain.toml"
            | "deny.toml"
            | "deny.app.toml"
            | "lefthook.yml"
            | "clippy.toml"
    ) || f.starts_with(".github/")
        || f.starts_with("xtask/")
        || f.starts_with(".cargo/")
}

/// The most specific non-root workspace owning `f`, if any.
fn non_root_ws(f: &str) -> Option<&'static Ws> {
    WORKSPACES
        .iter()
        .filter(|w| w.dir != ".")
        .filter(|w| f == w.dir || f.starts_with(&format!("{}/", w.dir)))
        .max_by_key(|w| w.dir.len())
}

pub fn affected(files: &[String]) -> Affected {
    let mut set = BTreeSet::new();
    for f in files {
        if is_docs(f) {
            continue;
        }
        if is_repo_infra(f) {
            return Affected::All(format!("repo-infra change ({f})"));
        }
        match non_root_ws(f) {
            Some(w) => {
                set.insert(w.name);
            }
            None => {
                set.insert("root");
            }
        }
    }
    Affected::Some(set)
}

pub(crate) fn repo_root() -> PathBuf {
    // xtask is a root-workspace member; CARGO_MANIFEST_DIR is <root>/xtask.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask has a parent dir")
        .to_path_buf()
}

/// The rustup proxy ("shim"): the one cargo that honours each workspace's
/// rust-toolchain.toml. When cargo runs this xtask it prepends the active
/// toolchain's bin to PATH and exports CARGO/RUSTC/RUSTUP_TOOLCHAIN, so a bare
/// `cargo` would be the concrete root toolchain (1.93.1) and ignore `app/`'s
/// nightly pin. We invoke the shim with those vars cleared instead.
pub(crate) fn cargo_shim() -> PathBuf {
    let base = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".cargo")))
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cargo")))
        .unwrap_or_default();
    let exe = if cfg!(windows) { "cargo.exe" } else { "cargo" };
    let shim = base.join("bin").join(exe);
    if shim.is_file() {
        shim
    } else {
        PathBuf::from("cargo")
    }
}

/// Run `cargo <args>` inside workspace `ws` on that workspace's own toolchain
/// (`app/` is nightly; the rest inherit the root's stable pin by ancestry).
fn cargo_in(ws: &Ws, args: &[&str]) -> Result<(), String> {
    let dir = repo_root().join(ws.dir);
    println!("+ ({}) cargo {}", ws.name, args.join(" "));
    let status = Command::new(cargo_shim())
        .current_dir(&dir)
        .env_remove("RUSTUP_TOOLCHAIN")
        .env_remove("RUSTC")
        .env_remove("RUSTDOC")
        .env_remove("CARGO")
        .args(args)
        .status()
        .map_err(|e| format!("spawning cargo in {}: {e}", ws.name))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "`cargo {}` failed in {} ({status})",
            args.join(" "),
            ws.name
        ))
    }
}

fn fmt_check_all() -> Result<(), String> {
    for ws in WORKSPACES {
        cargo_in(ws, &["fmt", "--all", "--", "--check"])?;
    }
    Ok(())
}

fn clippy(ws: &Ws) -> Result<(), String> {
    cargo_in(ws, &["clippy", "--all-targets", "--", "-D", "warnings"])
}

/// Unused-dependency scan. `cargo machete` walks subdirectories, so one run at
/// the repo root covers all six workspaces. Sub-second, so it runs every time.
fn machete_all() -> Result<(), String> {
    // Invoke the `cargo-machete` binary DIRECTLY (not `cargo machete`): the cargo
    // that runs the xtask mangles external-subcommand args, passing "machete"
    // through as a path. Install with `cargo install cargo-machete --locked`.
    println!("+ cargo-machete");
    let status = Command::new("cargo-machete")
        .current_dir(repo_root())
        .status()
        .map_err(|e| {
            format!("spawning cargo-machete: {e} (cargo install cargo-machete --locked)")
        })?;
    if status.success() {
        Ok(())
    } else {
        Err("cargo machete found unused dependencies".into())
    }
}

fn git(args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(repo_root())
        .args(args)
        .output()
        .map_err(|e| format!("spawning git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// app/rune clippy compiles the whole nightly GPU stack. Measured warm-
/// incremental cost is ~13s (well under the ~20s cutoff), so the local pre-push
/// gate runs it when `app/` changes; flip to `false` if that regresses.
const LOCAL_APP_CLIPPY: bool = true;

fn clippy_locally(ws: &Ws) -> bool {
    ws.name != "app" || LOCAL_APP_CLIPPY
}

fn test(ws: &Ws) -> Result<(), String> {
    cargo_in(ws, &["test"])
}

/// The backend architecture suite (the FORBIDDEN-crate / layering invariants) is
/// a property of the composition, so it is never scoped out: it runs on every
/// `verify` regardless of which workspace changed. It is cheap (root workspace,
/// stable toolchain). The heavier UI architecture tests live in the app head and
/// run when `app` is in scope or in CI.
fn arch_tests() -> Result<(), String> {
    cargo_in(
        ws_by_name("root"),
        &[
            "test",
            "-p",
            "soul-player-backend",
            "--test",
            "architecture",
        ],
    )
}

/// Offline supply-chain gate for pre-push: bans + licenses + sources only, so a
/// push never hits the network. Advisories stay in CI (security.yml). Mirrors
/// the CI invocation (cargo-deny 0.19: `--config` is a `check` subcommand flag).
fn deny_offline() -> Result<(), String> {
    // Invoke `cargo-deny` DIRECTLY (same reason as machete): the "deny"
    // subcommand name is dropped; cargo-deny takes `--manifest-path ... check`.
    for (manifest, config) in [
        ("Cargo.toml", None),
        ("app/Cargo.toml", Some("deny.app.toml")),
    ] {
        let mut args = vec!["--manifest-path", manifest, "check"];
        if let Some(cfg) = config {
            args.push("--config");
            args.push(cfg);
        }
        args.extend(["bans", "licenses", "sources"]);
        println!("+ cargo-deny {}", args.join(" "));
        let status = Command::new("cargo-deny")
            .current_dir(repo_root())
            .args(&args)
            .status()
            .map_err(|e| format!("spawning cargo-deny: {e}"))?;
        if !status.success() {
            return Err(format!("cargo deny failed for {manifest}"));
        }
    }
    Ok(())
}

fn ref_exists(r: &str) -> bool {
    git(&["rev-parse", "--verify", "--quiet", r])
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

/// Base ref to diff against: `--base <ref>`, else `origin/main` (-ng branches
/// from main). None means no base is available.
fn base_ref(args: &[String]) -> Option<String> {
    if let Some(i) = args.iter().position(|a| a == "--base") {
        return args.get(i + 1).cloned();
    }
    ["origin/main"]
        .into_iter()
        .find(|r| ref_exists(r))
        .map(str::to_string)
}

/// Files this branch changes vs `base` (merge-base..HEAD) plus uncommitted edits.
fn changed_files(base: &str) -> Result<Vec<String>, String> {
    let mb = git(&["merge-base", base, "HEAD"]).unwrap_or_else(|_| base.to_string());
    let mb = mb.trim();
    let committed = git(&["diff", "--name-only", &format!("{mb}..HEAD")])?;
    let uncommitted = git(&["diff", "--name-only", "HEAD"])?;
    let mut v: BTreeSet<String> = BTreeSet::new();
    for line in committed.lines().chain(uncommitted.lines()) {
        if !line.is_empty() {
            v.insert(line.to_string());
        }
    }
    Ok(v.into_iter().collect())
}

/// Pre-commit: fmt-check + machete across all workspaces (both fast), then
/// clippy the workspaces with STAGED changes.
pub fn precommit() -> Result<(), String> {
    fmt_check_all()?;
    machete_all()?;
    let staged = git(&["diff", "--cached", "--name-only"])?;
    let files: Vec<String> = staged
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    match affected(&files) {
        Affected::All(reason) => {
            println!("precommit: {reason} -> clippy all workspaces");
            for ws in WORKSPACES {
                if clippy_locally(ws) {
                    clippy(ws)?;
                }
            }
            Ok(())
        }
        Affected::Some(set) if set.is_empty() => Ok(()),
        Affected::Some(set) => {
            println!("precommit: clippy scoped to {set:?}");
            for name in &set {
                let ws = ws_by_name(name);
                if clippy_locally(ws) {
                    clippy(ws)?;
                }
            }
            Ok(())
        }
    }
}

/// Pre-push: fmt + offline deny (both cheap/global), then clippy+tests for the
/// changed workspaces, plus the always-on architecture test. A repo-infra change
/// runs the full local gate. CI is the authoritative backstop.
pub fn verify(args: &[String]) -> Result<(), String> {
    fmt_check_all()?;
    machete_all()?;
    deny_offline()?;
    let Some(base) = base_ref(args) else {
        println!("verify: no origin/main to diff against -> full gate");
        return ci();
    };
    let files = changed_files(&base)?;
    match affected(&files) {
        Affected::All(reason) => {
            println!("verify: {reason} -> full gate");
            ci()
        }
        Affected::Some(set) if set.is_empty() => {
            println!("verify: only docs/non-build files changed -> fmt+deny only");
            Ok(())
        }
        Affected::Some(set) => {
            println!("verify: scoped to {set:?} (full gate runs in CI)");
            for name in &set {
                let ws = ws_by_name(name);
                if clippy_locally(ws) {
                    clippy(ws)?;
                }
                if ws.name != "app" {
                    // app/rune headless tests need a GPU / software Vulkan and
                    // crash on headless Windows; they run in CI, not here.
                    test(ws)?;
                }
            }
            arch_tests()?;
            println!("verify: scoped OK");
            Ok(())
        }
    }
}

/// Full local gate (pre-push fallback for repo-infra changes). CI keeps its own
/// job matrix; this is the local mirror.
pub fn ci() -> Result<(), String> {
    fmt_check_all()?;
    machete_all()?;
    deny_offline()?;
    for ws in WORKSPACES {
        if clippy_locally(ws) {
            clippy(ws)?;
        }
    }
    for name in ["root", "host", "alloc-probe", "window-icon", "dsdgen"] {
        test(ws_by_name(name))?;
    }
    println!("ci: OK");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Affected, affected};

    fn names(files: &[&str]) -> Result<Vec<&'static str>, String> {
        let f: Vec<String> = files.iter().map(|s| (*s).to_string()).collect();
        match affected(&f) {
            Affected::Some(s) => Ok(s.into_iter().collect()),
            Affected::All(r) => Err(r),
        }
    }

    #[test]
    fn root_members_scope_to_root() {
        assert_eq!(
            names(&["crates/soul-player-backend/src/lib.rs"]).unwrap(),
            vec!["root"]
        );
        assert_eq!(
            names(&["crates/soul-audio-server/src/main.rs"]).unwrap(),
            vec!["root"]
        );
    }

    #[test]
    fn app_files_scope_to_app() {
        assert_eq!(names(&["app/src/main.rs"]).unwrap(), vec!["app"]);
        assert_eq!(names(&["app/Cargo.toml"]).unwrap(), vec!["app"]);
    }

    #[test]
    fn host_files_scope_to_host() {
        assert_eq!(
            names(&["crates/soul-player-host/src/lib.rs"]).unwrap(),
            vec!["host"]
        );
    }

    #[test]
    fn auxiliary_workspaces_scope_to_themselves() {
        assert_eq!(
            names(&["crates/alloc-probe/src/main.rs"]).unwrap(),
            vec!["alloc-probe"]
        );
        assert_eq!(
            names(&["crates/soul-window-icon/src/lib.rs"]).unwrap(),
            vec!["window-icon"]
        );
        assert_eq!(
            names(&["scripts/demo-library/dsdgen/src/main.rs"]).unwrap(),
            vec!["dsdgen"]
        );
    }

    #[test]
    fn repo_infra_forces_all() {
        for f in [
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            "lefthook.yml",
            ".github/workflows/ci-main.yml",
            "xtask/src/gate.rs",
            ".cargo/config.toml",
            "deny.toml",
            "clippy.toml",
        ] {
            assert!(names(&[f]).is_err(), "{f} should force all workspaces");
        }
    }

    #[test]
    fn docs_only_runs_nothing() {
        assert_eq!(
            names(&["README.md", "docs/superpowers/plans/x.md"]).unwrap(),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn docs_alongside_code_keep_the_code() {
        assert_eq!(
            names(&["README.md", "app/src/main.rs"]).unwrap(),
            vec!["app"]
        );
    }

    #[test]
    fn multiple_workspaces_dedupe_and_sort() {
        assert_eq!(
            names(&[
                "app/src/main.rs",
                "crates/soul-player-host/src/lib.rs",
                "crates/soul-player-backend/src/lib.rs",
            ])
            .unwrap(),
            vec!["app", "host", "root"]
        );
    }
}
