//! Drift guards for the self-hosting story: the README, the Docker artifacts and
//! the baked default config must stay consistent with the code, so install
//! instructions cannot quietly rot. All of this runs in the ordinary `cargo
//! test` gate. Everything is resolved from `CARGO_MANIFEST_DIR`, so it is the
//! real shipped files that are checked, not copies.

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
/// the real `config::load` path) and carry the values the README documents. If a
/// `Config` field is renamed or the documented defaults change, this fails.
#[test]
fn docker_config_loads_and_matches_the_documented_defaults() {
    let path = crate_dir().join("packaging/docker-config.toml");
    let cfg = soul_server::config::load(&path).expect("baked docker config must load");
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
/// documented in the README, and the README must not advertise one the server
/// does not read. Keeps the env-var contract and its docs in lockstep.
#[test]
fn documented_env_vars_match_the_ones_the_server_reads() {
    let read_by_code = env_vars_read(&read("src/bin/soul-server.rs"));
    let in_readme = soul_tokens(&read("README.md"));

    assert!(
        !read_by_code.is_empty(),
        "expected the server to read at least one SOUL_* env var"
    );
    assert_eq!(
        read_by_code, in_readme,
        "SOUL_* env vars read by the server and documented in the README have drifted \
         (left = read by code, right = in README)"
    );
}

/// The Dockerfile, Compose file, baked config and README must agree on the port,
/// the published image name and the volume mount points. A change in one place
/// that is not mirrored in the others fails here.
#[test]
fn packaging_files_agree_on_port_image_and_volumes() {
    let dockerfile = read("Dockerfile");
    let compose = read("docker-compose.yml");
    let config = read("packaging/docker-config.toml");
    let readme = read("README.md");
    const IMAGE: &str = "ghcr.io/soulaudio/soul-server";

    assert!(config.contains("0.0.0.0:8080"), "config bind port drifted");
    assert!(dockerfile.contains("EXPOSE 8080"), "Dockerfile EXPOSE drifted");
    assert!(
        dockerfile.contains("127.0.0.1:8080/v0/ping"),
        "Dockerfile healthcheck port/path drifted"
    );
    assert!(compose.contains("8080:8080"), "compose port mapping drifted");

    for file in [&compose, &readme] {
        assert!(file.contains(IMAGE), "image name {IMAGE} missing");
    }
    for mount in ["/data", "/music"] {
        assert!(dockerfile.contains(mount), "Dockerfile missing {mount}");
        assert!(compose.contains(mount), "compose missing {mount}");
        assert!(readme.contains(mount), "README missing {mount}");
    }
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
