use super::*;

#[test]
fn same_root_matches_the_watcher_component_wise_and_case_folds_on_windows() {
    // Exact and component-boundary cases (so `rock` never matches `rockabilly`).
    assert!(same_root(
        Path::new("/music/rock"),
        Path::new("/music/rock")
    ));
    assert!(!same_root(
        Path::new("/music/rock"),
        Path::new("/music/rockabilly")
    ));
    assert!(!same_root(Path::new("/music"), Path::new("/music/rock")));

    #[cfg(windows)]
    {
        // Windows filesystem is case-insensitive, so these are the SAME root
        // (matching `path_under`), not two sources.
        assert!(same_root(Path::new(r"C:\Music"), Path::new(r"C:\music")));
        assert!(same_root(
            Path::new(r"C:\Music\Rock"),
            Path::new(r"c:\MUSIC\rock")
        ));
    }
    #[cfg(not(windows))]
    {
        // Case-sensitive off Windows.
        assert!(!same_root(Path::new("/Music"), Path::new("/music")));
    }
}

fn handle(id: &str, token: &str) -> SourceRef {
    SourceRef::Handle {
        scheme: "saf".into(),
        id: id.into(),
        token: token.into(),
        label: "Music".into(),
    }
}

#[test]
fn a_path_key_is_the_path_itself_so_existing_records_are_found_unchanged() {
    let p = PathBuf::from("/music/rock");
    assert_eq!(SourceRef::Path(p.clone()).key(), p);
}

#[test]
fn a_handle_key_ignores_the_token_and_the_label() {
    let a = handle("1", "old-token");
    let mut b = handle("1", "fresh-token");
    if let SourceRef::Handle { label, .. } = &mut b {
        *label = "Renamed".into();
    }
    assert_eq!(a.key(), b.key());
    assert!(a.same(&b));
    assert!(!a.same(&handle("2", "old-token")));
    assert!(!a.same(&SourceRef::Path(a.key())));
}

#[test]
fn dedup_keeps_the_first_of_each_source_in_order() {
    let (a, b) = (SourceRef::Path("/a".into()), handle("1", "t"));
    let set = dedup_configs([
        (&a, true),
        (&b, false),
        (&handle("1", "u"), true),
        (&a, false),
    ]);
    assert_eq!(set.len(), 2);
    assert_eq!((set[0].source.clone(), set[0].enabled), (a, true));
    assert_eq!((set[1].source.clone(), set[1].enabled), (b, false));
}

#[test]
fn the_path_resolver_is_the_identity_for_paths_and_refuses_handles() {
    let p = SourceRef::Path("/music".into());
    assert_eq!(
        PathResolver.resolve(&p).unwrap().root,
        PathBuf::from("/music")
    );
    assert!(PathResolver.resolve(&handle("1", "t")).is_err());
}

struct Fixed(Option<ResolvedRoot>);
impl SourceResolver for Fixed {
    fn resolve(&self, _s: &SourceRef) -> anyhow::Result<ResolvedRoot> {
        self.0.clone().ok_or_else(|| anyhow::anyhow!("revoked"))
    }
}

#[test]
fn a_refreshed_token_replaces_the_old_one_and_a_failed_resolve_drops_the_root() {
    let cfg = dedup_configs([(&handle("1", "stale"), true)]);
    let mut roots = HandleRoots::default();
    let ok = Fixed(Some(ResolvedRoot {
        root: "/r".into(),
        refreshed_token: Some("fresh".into()),
    }));
    let (cfg, refreshed) = roots.resolve(&ok, cfg);
    assert!(refreshed);
    assert_eq!(cfg[0].source, handle("1", "fresh"));
    assert_eq!(roots.root_of(&cfg[0].source), Some(PathBuf::from("/r")));
    let mut live = dedup_configs([(&handle("1", "stale"), true)]);
    apply_refreshed(&mut live, &cfg);
    assert_eq!(live, cfg);

    let (cfg, refreshed) = roots.resolve(&Fixed(None), cfg);
    assert!(!refreshed);
    assert_eq!(
        roots.root_of(&cfg[0].source),
        None,
        "an unresolved handle has no root"
    );
}

#[derive(Default)]
struct Recording(std::sync::Mutex<Vec<(&'static str, PathBuf)>>);
impl ScanStatePersister for Recording {
    fn persist_identity(&self, root: &Path, _i: &Identity) -> std::io::Result<()> {
        self.0.lock().unwrap().push(("identity", root.into()));
        Ok(())
    }
    fn persist_metadata(&self, root: &Path, _m: &Metadata) {
        self.0.lock().unwrap().push(("metadata", root.into()));
    }
    fn retire(&self, root: &Path) {
        self.0.lock().unwrap().push(("retire", root.into()));
    }
}

#[test]
fn the_keyed_persister_writes_handle_state_under_the_key_and_paths_unchanged() {
    let h = handle("1", "t");
    let cfg = dedup_configs([(&h, true)]);
    let mut roots = HandleRoots::default();
    let resolve_to = |roots: &mut HandleRoots, r: &str| {
        let fixed = Fixed(Some(ResolvedRoot {
            root: r.into(),
            refreshed_token: None,
        }));
        roots.resolve(&fixed, cfg.clone());
    };
    resolve_to(&mut roots, "/a");
    resolve_to(&mut roots, "/b");
    let rec = Arc::new(Recording::default());
    let p = roots.keyed(rec.clone(), &cfg);
    p.persist_identity(Path::new("/b"), &Identity::default())
        .unwrap();
    p.persist_metadata(Path::new("/desktop"), &Metadata::default());
    p.retire(Path::new("/a")); // the handle only moved: keep its record
    let gone = roots.keyed(rec.clone(), &[]);
    gone.retire(Path::new("/b")); // the handle was removed: retire its record
    assert_eq!(
        *rec.0.lock().unwrap(),
        vec![
            ("identity", h.key()),
            ("metadata", PathBuf::from("/desktop")),
            ("retire", h.key()),
        ]
    );
}
