use std::path::PathBuf;

use super::super::{Config, use_test_config_dir};
use super::*;

/// A config as the current desktop release writes it: two folders, one disabled.
const DESKTOP_CONFIG: &str = include_str!("../../testdata/config/desktop-current.toml");

#[test]
fn a_desktop_config_loads_the_same_sources_and_saves_byte_identically() {
    let cfg: Config = toml::from_str(DESKTOP_CONFIG).unwrap();
    assert_eq!(cfg.sources, ["/music/a", "/music/b"]);
    assert_eq!(cfg.sources_disabled, ["/music/b"]);
    assert!(cfg.source_handles.is_empty());
    assert_eq!(
        toml::to_string_pretty(&cfg).unwrap(),
        DESKTOP_CONFIG,
        "desktop never writes `source_handles`"
    );
}

#[test]
fn source_handles_round_trip_and_leave_the_folder_list_alone() {
    let _config_guard = use_test_config_dir();
    save_sources_enabled(&[(PathBuf::from("/a"), true)]);
    let handle = SourceRef::Handle {
        scheme: "saf".into(),
        id: "tree-1".into(),
        token: "content://com.android.externalstorage.documents/tree/primary%3AMusic".into(),
        label: "Music".into(),
    };
    save_source_handles(&[
        (SourceRef::Path("/a".into()), true),
        (handle.clone(), false),
    ]);

    assert_eq!(load_source_handles(), vec![(handle, false)]);
    assert_eq!(
        load_sources_with_enabled(),
        vec![(PathBuf::from("/a"), true)]
    );
    save_source_handles(&[]);
    assert!(load_source_handles().is_empty());
}
