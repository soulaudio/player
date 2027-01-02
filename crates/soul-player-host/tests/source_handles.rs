//! Library sources as resolvable handles: a handle's durable identity follows
//! the handle, not the root path it resolves to, so a root that moves between
//! launches (iOS container and bookmark paths do) keeps its `source_uid`, its
//! track uids and its playlists. Folder sources keep today's path-keyed records.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use soul_player_host::{
    Identity, Metadata, PlayerHandle, PlaylistEntry, ResolvedRoot, ScanCache, ScanStatePersister,
    SourceRef, SourceResolver, TrackLocator, TrackRef, TrackSnapshot,
};

/// A durable in-memory persister: what one launch writes, the next one loads.
#[derive(Default)]
struct MemPersister(Mutex<HashMap<PathBuf, (Identity, Metadata)>>);

impl ScanStatePersister for MemPersister {
    fn persist_identity(&self, root: &Path, identity: &Identity) -> std::io::Result<()> {
        let mut g = self.0.lock().unwrap();
        g.entry(root.to_path_buf()).or_default().0 = identity.clone();
        Ok(())
    }
    fn persist_metadata(&self, root: &Path, metadata: &Metadata) {
        let mut g = self.0.lock().unwrap();
        g.entry(root.to_path_buf()).or_default().1 = metadata.clone();
    }
    fn load_prior(&self, root: &Path) -> Option<ScanCache> {
        let g = self.0.lock().unwrap();
        let (i, m) = g.get(root)?;
        Some(ScanCache::from_parts(i.clone(), m.clone()))
    }
    fn recorded_source_uid(&self, root: &Path) -> Option<u64> {
        let g = self.0.lock().unwrap();
        g.get(root).map(|(i, _)| i.source_uid())
    }
}

impl MemPersister {
    fn keys(&self) -> Vec<PathBuf> {
        self.0.lock().unwrap().keys().cloned().collect()
    }
}

/// Resolves every handle to one fixed root, or fails when `root` is `None`.
struct FakeResolver(Option<PathBuf>);

impl SourceResolver for FakeResolver {
    fn resolve(&self, _source: &SourceRef) -> anyhow::Result<ResolvedRoot> {
        let root = self
            .0
            .clone()
            .ok_or_else(|| anyhow::anyhow!("permission revoked"))?;
        Ok(ResolvedRoot {
            root,
            refreshed_token: None,
        })
    }
}

fn wav(frames: u32) -> Vec<u8> {
    let (rate, channels, block_align) = (48_000u32, 2u16, 4u16);
    let data_len = frames * u32::from(block_align);
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&channels.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * u32::from(block_align)).to_le_bytes());
    v.extend_from_slice(&block_align.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    // A distinct ramp per length, so each file has its own audio key.
    v.extend((0..data_len).map(|i| (i.wrapping_mul(frames) >> 3) as u8));
    v
}

/// A temp folder holding the same three tracks every time.
fn library() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for (name, frames) in [("a.wav", 48_000), ("b.wav", 60_000), ("c.wav", 72_000)] {
        std::fs::write(d.path().join(name), wav(frames)).unwrap();
    }
    d
}

fn handle() -> SourceRef {
    SourceRef::Handle {
        scheme: "bookmark".into(),
        id: "music-1".into(),
        token: "opaque".into(),
        label: "Music".into(),
    }
}

/// One launch: a fresh host over `persister`, the handle resolving to `root`.
fn launch(persister: &Arc<MemPersister>, root: &Path) -> PlayerHandle {
    let h = PlayerHandle::offline()
        .with_persister(Arc::clone(persister) as Arc<dyn ScanStatePersister>)
        .with_resolver(Arc::new(FakeResolver(Some(root.to_path_buf()))));
    h.set_source_refs(&[(handle(), true)]).unwrap();
    h
}

fn refs(h: &PlayerHandle) -> Vec<TrackRef> {
    let mut r: Vec<TrackRef> = h
        .views()
        .iter()
        .map(|v| h.persistent_ref(v.id).expect("a durable ref"))
        .collect();
    r.sort_by_key(|t| (t.source_uid, t.uid));
    r
}

#[test]
fn a_handle_resolving_to_a_new_root_keeps_its_source_uid_and_track_uids() {
    let (a, b) = (library(), library());
    let persister = Arc::new(MemPersister::default());

    let first = refs(&launch(&persister, a.path()));
    assert_eq!(first.len(), 3);
    let second = refs(&launch(&persister, b.path()));

    assert_eq!(second, first, "same source_uid and the same track uids");
    assert_eq!(
        persister.keys(),
        vec![handle().key()],
        "scan state is recorded under the handle key, never a resolved root"
    );
}

#[test]
fn a_playlist_saved_under_one_root_resolves_after_the_root_moves() {
    let (a, b) = (library(), library());
    let persister = Arc::new(MemPersister::default());

    let h = launch(&persister, a.path());
    let entries: Vec<PlaylistEntry> = h
        .views()
        .iter()
        .map(|v| PlaylistEntry {
            locator: TrackLocator::Local {
                path: a.path().join("gone.wav").display().to_string(),
            },
            snapshot: TrackSnapshot {
                title: String::new(),
                artist: String::new(),
                album: String::new(),
                duration_secs: 0,
                track_no: None,
                disc_no: None,
            },
            mbid: None,
            track_ref: h.persistent_ref(v.id),
            audio_key: None,
        })
        .collect();
    drop(h);

    let h = launch(&persister, b.path());
    let resolved = h.resolve_playlist(&entries);
    assert_eq!(resolved.resolved.len(), 3);
    assert!(
        resolved.resolved.iter().all(Option::is_some),
        "every entry resolves by its track ref after the root moved"
    );
}

#[test]
fn an_unresolvable_handle_lists_as_unavailable_and_other_sources_still_scan() {
    let folder = library();
    let h = PlayerHandle::offline().with_resolver(Arc::new(FakeResolver(None)));
    let up = h
        .set_source_refs(&[
            (handle(), true),
            (SourceRef::Path(folder.path().to_path_buf()), true),
        ])
        .unwrap();

    assert_eq!(up.views.len(), 3, "the folder source scanned");
    let status = up
        .sources
        .iter()
        .find(|s| s.path == handle().key())
        .unwrap();
    assert!(!status.available);
    assert_eq!(status.track_count, 0);
}

#[test]
fn a_folder_source_keeps_its_path_keyed_record_and_source_uid() {
    let folder = library();
    let root = folder.path().to_path_buf();
    let persister = Arc::new(MemPersister::default());
    let run = || {
        let h = PlayerHandle::offline()
            .with_persister(Arc::clone(&persister) as Arc<dyn ScanStatePersister>);
        h.set_sources(&[(root.clone(), true)]).unwrap();
        refs(&h)
    };

    let first = run();
    assert_eq!(
        persister.keys(),
        vec![root.clone()],
        "keyed by the root path, as before"
    );
    let recorded = persister.recorded_source_uid(&root).unwrap();
    let second = run();
    assert_eq!(second, first);
    assert!(second.iter().all(|r| r.source_uid == recorded));
}

#[test]
fn path_ops_address_a_handle_by_its_listed_key() {
    let (a, b) = (library(), library());
    let h = PlayerHandle::offline().with_resolver(Arc::new(FakeResolver(Some(a.path().into()))));
    h.add_source_ref(&handle()).unwrap();
    h.add_folder(b.path()).unwrap();
    assert_eq!(h.views().len(), 6);

    let up = h.set_folder_enabled(&handle().key(), false).unwrap();
    assert_eq!(up.views.len(), 3, "the disabled handle's tracks left");
    let up = h.remove_folder(&handle().key()).unwrap();
    assert_eq!(h.source_refs().len(), 1, "the folder source stays");
    assert_eq!(up.views.len(), 3);
}
