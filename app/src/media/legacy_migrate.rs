//! One-time migration (Task 12): re-link a residual pre-uid `album-<slug(title)>.<ext>`
//! custom cover (the old `covers::CoverStore`'s title-keyed scheme) to the album's current
//! `albumuid-`/`albumid-` stem, so core's `CustomStore` (which recognizes ONLY the uid/path
//! stems, never the retired title stem) picks up a user's hand-set cover once `covers.rs` is
//! deleted. Mirrors `covers::CoverStore::adopt_identity_covers`'s title-keyed arm, but as a
//! single best-effort pass over `custom_dir` rather than a stateful store.
#![forbid(unsafe_code)]

use std::path::Path;

use soul_player_host::media::{AlbumKey, MediaEntity};

use crate::media::store_wrapper::{custom_stem, slug};

/// Re-link any residual `album-<slug(title)>.<ext>` cover (the pre-uid title scheme core no
/// longer recognizes) to its album's `albumuid-`/`albumid-` stem, so core's `CustomStore` scan
/// picks it up. One-time, best-effort: never overwrites an existing destination, idempotent
/// (a second run finds no `album-` files left). Mirrors the old `CoverStore::adopt_identity_covers`.
pub(crate) fn migrate_legacy_title_covers(
    custom_dir: &Path,
    albums: impl Iterator<Item = (String, MediaEntity)>,
) {
    let Ok(read) = std::fs::read_dir(custom_dir) else {
        return;
    };
    // Map legacy stem -> on-disk path for any `album-<slug>.<ext>` present.
    let mut legacy: std::collections::HashMap<String, std::path::PathBuf> =
        std::collections::HashMap::new();
    for entry in read.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        if let Some(stem) = p.file_stem().and_then(|s| s.to_str())
            && stem.starts_with("album-")
            && !stem.starts_with("albumuid-")
            && !stem.starts_with("albumid-")
        {
            legacy.insert(stem.to_string(), p);
        }
    }
    if legacy.is_empty() {
        return;
    }
    for (title, entity) in albums {
        // Skip an unlocated title-only identity (a key shared by every same-title album): a
        // legacy cover must never be relinked onto a shared stem. Mirrors the old
        // CoverStore::adopt_identity_covers `located` guard - load-bearing now that this
        // migration is the sole legacy-cover path after Task 13.
        if let MediaEntity::Album(AlbumKey::Path(key)) = &entity
            && soul_player_host::is_unlocated_album_identity_key(key)
        {
            continue;
        }
        let legacy_stem = format!("album-{}", slug(&title));
        let Some(src) = legacy.get(&legacy_stem) else {
            continue;
        };
        let ext = src
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("jpg")
            .to_ascii_lowercase();
        let dst = custom_dir.join(format!("{}.{ext}", custom_stem(&entity)));
        if dst.exists() {
            continue; // never overwrite
        }
        let _ = std::fs::rename(src, &dst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_legacy_title_cover_is_relinked_to_the_uid_stem() {
        let dir = tempfile::tempdir().unwrap();
        // A residual legacy file: album-<slug("Old Title")>.jpg
        std::fs::write(dir.path().join("album-old-title.jpg"), b"legacy cover").unwrap();
        let entity = MediaEntity::Album(AlbumKey::Uid {
            source_uid: 1,
            album_uid: 9,
        });
        migrate_legacy_title_covers(dir.path(), [("Old Title".to_string(), entity)].into_iter());
        // The file now exists under the uid stem and the legacy stem is gone.
        let uid_stem = "albumuid-0000000000000001-00000009";
        assert!(
            dir.path().join(format!("{uid_stem}.jpg")).exists(),
            "relinked to uid stem"
        );
        assert!(
            !dir.path().join("album-old-title.jpg").exists(),
            "legacy file consumed"
        );
    }

    /// A second run (e.g. a later library load calling this again by mistake) is a no-op: no
    /// `album-` files remain after the first run, so the second run finds nothing to migrate,
    /// never panics, and the already-relinked destination is untouched.
    #[test]
    fn a_second_run_after_migration_is_a_no_op() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("album-old-title.jpg"), b"legacy cover").unwrap();
        let entity = MediaEntity::Album(AlbumKey::Uid {
            source_uid: 1,
            album_uid: 9,
        });
        let albums = || [("Old Title".to_string(), entity.clone())].into_iter();

        migrate_legacy_title_covers(dir.path(), albums());
        let uid_stem = "albumuid-0000000000000001-00000009";
        let dst = dir.path().join(format!("{uid_stem}.jpg"));
        assert!(dst.exists(), "relinked on the first run");
        let bytes_after_first = std::fs::read(&dst).unwrap();

        // Second run: no `album-` file is left, so this must be a no-op (no panic, destination
        // unchanged, no legacy file reappears).
        migrate_legacy_title_covers(dir.path(), albums());
        assert!(
            dst.exists(),
            "destination still present after the no-op run"
        );
        assert_eq!(
            std::fs::read(&dst).unwrap(),
            bytes_after_first,
            "destination bytes unchanged by the no-op second run"
        );
        assert!(
            !dir.path().join("album-old-title.jpg").exists(),
            "no legacy file reappears"
        );
    }

    /// If the album's `albumuid-`/`albumid-` destination already has a cover (the user's
    /// current custom cover, written through the new scheme), the legacy title-keyed file must
    /// NOT be renamed over it: the existing custom cover wins, unchanged, and the legacy file is
    /// left in place (per the brief's `if dst.exists() { continue }`).
    #[test]
    fn an_existing_uid_destination_is_never_overwritten_and_the_legacy_file_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let entity = MediaEntity::Album(AlbumKey::Uid {
            source_uid: 1,
            album_uid: 9,
        });
        let uid_stem = "albumuid-0000000000000001-00000009";
        let dst = dir.path().join(format!("{uid_stem}.jpg"));
        std::fs::write(&dst, b"existing cover").unwrap();
        let legacy = dir.path().join("album-old-title.jpg");
        std::fs::write(&legacy, b"legacy cover").unwrap();

        migrate_legacy_title_covers(dir.path(), [("Old Title".to_string(), entity)].into_iter());

        assert_eq!(
            std::fs::read(&dst).unwrap(),
            b"existing cover",
            "the existing custom cover is never overwritten"
        );
        assert!(
            legacy.exists(),
            "the legacy file is left in place, not consumed, when the destination already exists"
        );
        assert_eq!(
            std::fs::read(&legacy).unwrap(),
            b"legacy cover",
            "the legacy file's own bytes are untouched"
        );
    }

    /// An unlocated, title-only identity ([`soul_player_host::unlocated_album_identity_key`])
    /// is shared by EVERY same-title album (no server, no folder to tell them apart), so a
    /// legacy cover must never be relinked onto its shared stem - mirrors the old
    /// `CoverStore::adopt_identity_covers`'s `located` guard. The legacy file stays exactly
    /// where it was, and no `albumid-*` destination is ever created.
    #[test]
    fn an_unlocated_title_identity_is_not_relinked() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("album-old-title.jpg");
        std::fs::write(&legacy, b"legacy cover").unwrap();
        let unlocated_key = soul_player_host::unlocated_album_identity_key("Old Title");
        assert!(
            soul_player_host::is_unlocated_album_identity_key(&unlocated_key),
            "the fixture key is actually unlocated"
        );
        let entity = MediaEntity::Album(AlbumKey::Path(unlocated_key));

        migrate_legacy_title_covers(dir.path(), [("Old Title".to_string(), entity)].into_iter());

        assert!(
            legacy.exists(),
            "an unlocated identity's legacy cover is never relinked"
        );
        let any_albumid_dst = std::fs::read_dir(dir.path()).unwrap().flatten().any(|e| {
            e.path()
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with("albumid-"))
        });
        assert!(
            !any_albumid_dst,
            "no albumid- destination is created for an unlocated identity"
        );
    }
}
