//! Integration smoke tests for the `soul-audio-server` CLI binary.

use assert_cmd::Command;

use soul_audio_server::domain::ports::UserStore;
use soul_audio_server::store::FileUsers;

/// Write a minimal config pointing `db` at `db_path`, return its path.
fn write_config(dir: &std::path::Path, db_path: &std::path::Path) -> std::path::PathBuf {
    let config_path = dir.join("soul-audio-server.toml");
    std::fs::write(
        &config_path,
        format!(
            "bind = \"127.0.0.1:0\"\nroots = []\ndb = \"{}\"\n",
            db_path.display().to_string().replace('\\', "\\\\")
        ),
    )
    .unwrap();
    config_path
}

fn run(config: &std::path::Path, args: &[&str]) -> assert_cmd::assert::Assert {
    let mut full = vec!["--config", config.to_str().unwrap()];
    full.extend_from_slice(args);
    Command::cargo_bin("soul-audio-server")
        .unwrap()
        .args(full)
        .assert()
}

/// Like [`run`], but pipes `stdin` to the child (the password prompt reads
/// one line from piped, non-TTY stdin instead of a hidden terminal prompt).
fn run_stdin(config: &std::path::Path, args: &[&str], stdin: &str) -> assert_cmd::assert::Assert {
    let mut full = vec!["--config", config.to_str().unwrap()];
    full.extend_from_slice(args);
    Command::cargo_bin("soul-audio-server")
        .unwrap()
        .args(full)
        .write_stdin(stdin)
        .assert()
}

#[test]
fn admin_user_add_creates_a_verifiable_admin() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("u.json");
    let config = write_config(dir.path(), &db);

    run_stdin(&config, &["admin", "user-add", "bob"], "password\n").success();

    let store = FileUsers::open(&db).unwrap();
    let id = store.verify("bob", "password").expect("bob should verify");
    // First user is forced to the admin capability.
    let caps = store.list().into_iter().find(|u| u.id == id).unwrap().caps;
    assert_eq!(caps, vec![soul_audio_server::capability::Capability::All]);
}

#[test]
fn admin_user_list_shows_added_users() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("u.json");
    let config = write_config(dir.path(), &db);

    run_stdin(&config, &["admin", "user-add", "bob"], "password\n").success();
    run_stdin(
        &config,
        &["admin", "user-add", "carol", "--cap", "stream"],
        "password\n",
    )
    .success();

    let out = run(&config, &["admin", "user-list"]).success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).to_string();
    assert!(
        stdout.contains("bob"),
        "list output should mention bob: {stdout}"
    );
    assert!(
        stdout.contains("carol"),
        "list output should mention carol: {stdout}"
    );
}

#[test]
fn admin_user_set_caps_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("u.json");
    let config = write_config(dir.path(), &db);

    run_stdin(&config, &["admin", "user-add", "admin"], "password\n").success();
    run_stdin(
        &config,
        &["admin", "user-add", "dave", "--cap", "stream"],
        "password\n",
    )
    .success();

    let dave_id = {
        let store = FileUsers::open(&db).unwrap();
        store
            .list()
            .into_iter()
            .find(|u| u.name == "dave")
            .unwrap()
            .id
    };

    run(
        &config,
        &[
            "admin",
            "user-set-caps",
            &dave_id.to_string(),
            "--cap",
            "library:upload",
        ],
    )
    .success();

    {
        let store = FileUsers::open(&db).unwrap();
        let caps = store
            .list()
            .into_iter()
            .find(|u| u.id == dave_id)
            .unwrap()
            .caps;
        assert_eq!(
            caps,
            vec![soul_audio_server::capability::Capability::LibraryUpload],
            "user-set-caps should replace dave's caps, not append to them"
        );
    }

    run(&config, &["admin", "user-remove", &dave_id.to_string()]).success();

    let store = FileUsers::open(&db).unwrap();
    assert!(
        store.list().into_iter().all(|u| u.name != "dave"),
        "dave should be gone"
    );
}

#[test]
fn admin_user_remove_unknown_fails() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("u.json");
    let config = write_config(dir.path(), &db);
    // No users yet; removing id 1 must fail (non-zero exit).
    run(&config, &["admin", "user-remove", "1"]).failure();
}

#[test]
fn admin_user_add_with_empty_stdin_password_fails() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("u.json");
    let config = write_config(dir.path(), &db);
    // No trailing newline: the piped stdin reader hits EOF immediately and
    // the password resolves to an empty string, which must be rejected.
    run_stdin(&config, &["admin", "user-add", "bob"], "").failure();
}
