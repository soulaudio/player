//! Drift guards for the self-hosting story: the install guide (docs/SERVER.md,
//! the canonical reference), the crate README, the Docker artifacts and the
//! baked default config must stay consistent with the code, so install
//! instructions cannot quietly rot. All of this runs in the ordinary `cargo
//! test` gate. Paths are resolved from `CARGO_MANIFEST_DIR`, so it is the real
//! shipped files that are checked (`../../` reaches repo-root files).

use std::collections::BTreeSet;
use std::path::PathBuf;

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    let path = crate_dir().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// The container's baked default config must still parse into `Config` (through
/// the real `config::load` path) and carry the values the guide documents. If a
/// `Config` field is renamed or the documented defaults change, this fails.
#[test]
fn docker_config_loads_and_matches_the_documented_defaults() {
    let path = crate_dir().join("packaging/docker-config.toml");
    let cfg = soul_audio_server::config::load(&path).expect("baked docker config must load");
    assert_eq!(cfg.bind, "0.0.0.0:8080", "documented default bind drifted");
    assert_eq!(
        cfg.db,
        PathBuf::from("/data/users.json"),
        "documented default db path drifted"
    );
    assert_eq!(
        cfg.roots,
        vec![PathBuf::from("/music")],
        "documented default root drifted"
    );
}

/// Every `SOUL_*` environment variable the server actually reads must be
/// documented in the install guide, and the guide must not advertise one the
/// server does not read. Keeps the env-var contract and its docs in lockstep.
#[test]
fn documented_env_vars_match_the_ones_the_server_reads() {
    let read_by_code = env_vars_read(&read("src/bin/soul-audio-server.rs"));
    let documented = soul_tokens(&read("../../docs/SERVER.md"));

    assert!(
        !read_by_code.is_empty(),
        "expected the server to read at least one SOUL_* env var"
    );
    assert_eq!(
        read_by_code, documented,
        "SOUL_* env vars read by the server and documented in docs/SERVER.md have drifted \
         (left = read by code, right = in the guide)"
    );
}

/// The admin CLI the guide tells operators to run must actually exist, and the
/// guide must use the real `admin <command>` form (this would have caught the
/// stale `user add` the guide carried before the Docker release work).
#[test]
fn documented_admin_commands_exist() {
    for sub in ["user-add", "user-list"] {
        assert_cmd::Command::cargo_bin("soul-audio-server")
            .expect("soul-audio-server bin builds")
            .args(["admin", sub, "--help"])
            .assert()
            .success();
    }
    let guide = read("../../docs/SERVER.md");
    assert!(
        guide.contains("admin user-add"),
        "docs/SERVER.md must document the real `admin user-add` command"
    );
}

/// The Dockerfile, Compose file, baked config and install guide must agree on
/// the port, the published image name and the volume mount points. A change in
/// one place that is not mirrored in the others fails here.
#[test]
fn packaging_files_agree_on_port_image_and_volumes() {
    let dockerfile = read("Dockerfile");
    let compose = read("docker-compose.yml");
    let config = read("packaging/docker-config.toml");
    let guide = read("../../docs/SERVER.md");
    const IMAGE: &str = "ghcr.io/soulaudio/soul-audio-server";

    assert!(config.contains("0.0.0.0:8080"), "config bind port drifted");
    assert!(
        dockerfile.contains("EXPOSE 8080"),
        "Dockerfile EXPOSE drifted"
    );
    assert!(
        dockerfile.contains("127.0.0.1:8080/healthz"),
        "Dockerfile healthcheck port/path drifted"
    );
    assert!(
        compose.contains("8080:8080"),
        "compose port mapping drifted"
    );

    for (label, text) in [("compose", &compose), ("guide", &guide)] {
        assert!(
            text.contains(IMAGE),
            "image name {IMAGE} missing from {label}"
        );
    }
    for mount in ["/data", "/music"] {
        assert!(dockerfile.contains(mount), "Dockerfile missing {mount}");
        assert!(compose.contains(mount), "compose missing {mount}");
        assert!(guide.contains(mount), "docs/SERVER.md missing {mount}");
    }
}

/// The tarball/crate README stays a thin quick-start that points at the single
/// canonical guide, so the two never grow into two full guides that disagree.
#[test]
fn crate_readme_points_to_the_canonical_guide() {
    let readme = read("README.md");
    assert!(
        readme.contains("docs/SERVER.md"),
        "crate README should link docs/SERVER.md as the full guide"
    );
}

/// The health and metrics endpoints the guide documents must be real routes,
/// and the Dockerfile healthcheck must hit the documented liveness path.
#[test]
fn health_and_metrics_endpoints_match_the_routes_and_docs() {
    let routes = read("src/proto/native.rs");
    let guide = read("../../docs/SERVER.md");
    for ep in ["/healthz", "/readyz", "/metrics"] {
        assert!(
            routes.contains(&format!("\"{ep}\"")),
            "native.rs has no route for {ep}"
        );
        assert!(guide.contains(ep), "docs/SERVER.md does not document {ep}");
    }
    assert!(
        read("Dockerfile").contains("/healthz"),
        "the Dockerfile healthcheck no longer hits /healthz"
    );
}

/// The guide must document the Proxmox deployment paths (VM + LXC) and point at
/// the Terraform module, so the self-host story and the shipped module cannot
/// drift apart. Image name and volume mounts are covered by
/// `packaging_files_agree_on_port_image_and_volumes`.
#[test]
fn server_md_documents_proxmox_deployment() {
    let guide = read("../../docs/SERVER.md");
    assert!(
        guide.contains("## Proxmox"),
        "docs/SERVER.md must document a Proxmox deployment"
    );
    assert!(
        guide.contains("LXC"),
        "the Proxmox docs must cover the LXC option"
    );
    assert!(
        guide.contains("crates/soul-audio-server/deploy/proxmox"),
        "the Proxmox docs must point at the Terraform module"
    );
}

/// The `SOUL_*` names inside `env::var("...")` calls in `src`.
fn env_vars_read(src: &str) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let needle = "env::var(\"";
    let mut rest = src;
    while let Some(i) = rest.find(needle) {
        rest = &rest[i + needle.len()..];
        if let Some(end) = rest.find('"') {
            let name = &rest[..end];
            if name.starts_with("SOUL_") {
                set.insert(name.to_string());
            }
            rest = &rest[end + 1..];
        } else {
            break;
        }
    }
    set
}

/// Every maximal `SOUL_[A-Z0-9_]*` token in `s` (as it would read in docs).
fn soul_tokens(s: &str) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for (start, _) in s.match_indices("SOUL_") {
        let tail = &s[start..];
        let end = tail
            .char_indices()
            .find(|&(_, c)| !(c == '_' || c.is_ascii_uppercase() || c.is_ascii_digit()))
            .map_or(tail.len(), |(idx, _)| idx);
        set.insert(tail[..end].to_string());
    }
    set
}
