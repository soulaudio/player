# Architecture

**Rule of thumb: the UI is just visualization. All logic lives outside it.**

## Layers

Two heads sit on the same headless stack: the desktop UI, and the server.

```mermaid
graph TD
    app["app (Rune)<br/>native GPU UI, binds the host directly<br/>no webview, no IPC"]
    server["crates/soul-audio-server<br/>remote source server:<br/>index, auth, Range streaming"]
    host["crates/soul-player-host<br/>the waist: picks the audio sink,<br/>owns the live Library, fans backend events out"]
    backend["crates/soul-player-backend<br/>headless desktop logic (std):<br/>folder scan, actor lifecycle, cover resolution, Command/Event"]
    core["soul-audio-core (git dep)<br/>reusable engine: decode, playback control,<br/>queue, tag/metadata parsing. no_std-capable"]

    app --> host
    server --> backend
    host --> backend
    backend --> core
```

An arrow is a dependency: each layer may depend only on the ones below it. The
dependency direction is the architecture: `app` → `soul-player-host` →
`soul-player-backend` → `soul-audio-core`, and `soul-audio-server` →
`soul-player-backend` → `soul-audio-core`. The UI reaches the backend **only**
through `PlayerHandle`, calling Rust methods directly, never by embedding logic
in the view.

`soul-audio-server` skips the host: the host's job is owning an audio *sink*, and a
server has no speakers. It takes the same backend scan/catalog logic, wraps it in
its own hexagon (domain + ports, with HTTP as one inbound adapter), and serves the
untouched file bytes. See [SERVER.md](SERVER.md).

## Why

- **The service is headless.** It owns every decision (what to scan, what to
  play, which cover to show) and never touches a GUI toolkit. That keeps the
  logic testable without a window and portable off the desktop.
- **The core is reusable.** `soul-audio-core` is `no_std`-capable so the same
  decode/playback/tag code can run on firmware, not just the desktop app. Logic
  that could run there belongs in core, not in a platform crate.
- **The UI is a shell.** `app` exists to render and to drive `PlayerHandle`.
  If it starts making playback/library decisions, the boundary has leaked.

## Enforcement

| Boundary | How it's enforced | Where |
| --- | --- | --- |
| Service pulls in no GUI/windowing crate (`tauri`/`wry`/`tao`/`rune`/`wgpu`/`winit`/…) | `cargo deny check bans` (CI) + a `cargo test` architecture test | root `deny.toml` `[bans]`; `crates/soul-player-backend/tests/architecture.rs` |
| Service stays memory-safe | `unsafe_code = "forbid"` | root `Cargo.toml` `[workspace.lints.rust]` |
| The GUI stack lives only in the UI head | separate `deny.app.toml` (GUI crates allowed there only) | `deny.app.toml`, used by `app`'s `cargo deny` run |
| UI → host → service → core direction | Cargo path/dep graph (a reverse edge won't compile) | `Cargo.toml` manifests |
| Editing a playlist does not mutate the active queue (the queue is a decoupled snapshot) | `cargo test` architecture tests | `app` `views/playlist_detail.rs` (`editing_a_playing_playlist_does_not_mutate_the_queue`, `removing_...`) |

Keep the `FORBIDDEN` list in the architecture test in sync with `deny.toml`'s
`[bans].deny`.

## Identity and persistence invariants (`.soulidx` v9)

Every piece of user data (a playlist entry, a custom cover, a measured loudness)
has to survive a file being renamed, moved, retagged, or a whole library being
re-scanned, without ever attaching itself to the wrong song. The `.soulidx` v9
format makes that possible by splitting a track's identity into two layers, and
the host upholds a strict ordering around them. These are invariants: a change
that breaks one re-introduces the uid-reuse / lost-data bugs this format exists
to prevent.

- **Two id layers: stable `uid`s, volatile `TrackId`s.** Each watched root is a
  *source* with its own random `source_uid` and a space of per-track `uid`s. A
  `TrackRef { source_uid, uid }` is the **durable** key: minted once, never
  reused within a source (purging a ghost does not free its uid; the counter
  only climbs), and what all user data keys on. A `TrackId` (the plain `u32` the
  UI and the player actor hold) is **per-bake and volatile**: inserting one album
  renumbers every later `TrackId`. So a `TrackId` is never persisted and never
  compared across a swap; it is resolved to/from a `TrackRef` through the live
  catalog.

- **Persist identity *before* publishing the bake.** A rescan bakes a new
  `.soulidx` carrying freshly minted uids. The host writes each rescanned root's
  `Identity` **durably** (atomic temp-file write + fsync + rename, through the
  injected `ScanStatePersister`) and only once that returns `Ok` does it publish
  that root's bake. If the identity write fails, the root is **not** published
  with unpersisted uids: the previously published bytes are held (a root with no
  prior published bytes shows empty) and a `LibraryStateNotSaved` event is
  emitted. The reason is crash-safety: a bake made visible with uids that were
  never on disk would, after a crash, let the next scan hand those same uids to
  *different* files.

- **Truncate the move journal only after the identity is on disk.** The
  organizer records `(old, new)` path pairs in a per-root move journal so the
  next scan keeps a moved file's uid instead of ghosting it and minting a new
  one. The journal is consumed by the scan and then truncated **only after**
  `persist_identity` succeeded for that root. A crash between persist and
  truncate leaves stale journal lines; the next scan reports them as
  `journal_ignored` and moves on, uids unchanged, so the window is safe in both
  directions.

- **`TrackId`s are remapped through uids on every swap.** When a rescan swaps in
  a renumbered library, the host builds an `IdRemap` (old `TrackId` → old
  `TrackRef` → new `TrackId`) and rewrites every id the system still holds: the
  player's queue / current / preload slots (via `Command::RemapIds`), and the
  UI's selection, now-playing and history routes (via `WatchUpdate::remap`). An
  id that no longer resolves is dropped from the upcoming queue rather than
  silently pointing at a different song. This is why the queue "follows the
  song, not the id" across a library change.

- **All user data keys on the stable id, and re-attaches by content on a reset.**
  Playlist entries carry a `TrackRef` (plus a locator / audio key / MBID for
  fallback healing); custom album covers key on `(source_uid, album_uid)`;
  loudness keys on the retag-stable content `audio_key`. If a root's durable
  identity is lost and core mints a *new* `source_uid` (an identity reset), the
  host detects the changed uid against its `roots.toml` record, emits
  `LibraryIdentityRebuilt`, and re-attaches playlists/covers by path / audio key
  / MBID. Old uids are never read as new ones.

- **Ghosts are purged only on explicit user action, with one exception.** A file
  that vanishes becomes a *ghost* (a tombstone keyed by its uid, with its last
  known path) rather than being deleted from the index. Ghosts are listed in the
  Missing-files card and are removed **only** when the user relinks (uid kept) or
  forgets them. The **sole** automatic purge is the organizer's own cross-root
  move: when the organizer moves a file from root A to root B it knows the exact
  `(src, dst)` pair, so after the rescan it re-keys that file's user data to the
  new `TrackRef` and purges *exactly* that one known-move ghost in A (nothing
  else). A **raw-filesystem** cross-root move (one the organizer did not perform)
  carries no such hint: the rescan simply sees the file missing in A and added in
  B, so it surfaces as a ghost in A for the user to relink or forget, and a new
  track in B. There is no hint-driven cross-root re-key for raw moves; watcher
  rename hints only scope a rescan and suppress a redundant missing/moved toast,
  they never re-key.

- **The server keeps its own durable identity.** `soul-audio-server` does not use the
  host (it has no audio sink). It runs the same backend scan/bake over its own
  `ScanStatePersister` rooted at its `state_dir`, so a restart keeps each root's
  `source_uid` and uid space (no "new library per restart"), truncates its
  journals after persisting, and bumps the served index `version` on each
  rescan. Side files are addressed by `(source_uid, album_uid, n)` and served
  with an `X-Soul-Index-Version` header; a client that baked against a different
  index version gets `409 Conflict` (with the current version) and refetches
  `/v0/index` before retrying, so a shifted side-file index never serves the
  wrong bytes. See [SERVER.md](SERVER.md).

Where this lives on disk: the identity and the disposable scan metadata live in
the **app's config dir** (`<config>/soul-audio-player/scan/`), never inside the music
library. A scan of a read-only library creates and modifies nothing under the
library root (no `.soulidx/` lock or journal appears there): scan state is the
app's, the user's files are the user's.

## Library sources: folders and platform handles

A configured source is a `SourceRef` (`crates/soul-player-host/src/source_ref.rs`):
a folder path (desktop) or an opaque platform handle (an Android SAF tree URI or
MediaStore entry, an iOS bookmark) with a stable `id`, a replaceable `token` and
a display `label`.

- **Handles resolve to a path at scan time.** The `SourceResolver` port (injected
  with `PlayerHandle::with_resolver`, default `PathResolver`: paths only) turns a
  handle into a local root on the scan thread, so core's path-based scanner is
  unchanged. A handle that does not resolve lists as an unavailable source; the
  other sources still scan. A refreshed token (a stale iOS bookmark) replaces the
  old one in the configured set (`PlayerHandle::source_refs`).
- **Identity follows the handle, not the root.** Scan state is written under
  `SourceRef::key()`: the path itself for a folder (so every existing record is
  found unchanged), `soul-source:<scheme>:<id>` for a handle. A handle whose root
  moves between launches keeps its `source_uid`; core's move reconciliation keeps
  its track uids, and playlists resolve by `TrackRef`.
- **Handles are not watched.** The live watcher covers folder sources only; the
  mobile heads call `PlayerHandle::rescan_handles()` on app foreground.
- **Path-free bytes.** `TrackSource::open_reader` opens a track's bytes without a
  path (the default opens `path_of`); `open_decoder` decodes them when a source
  has no path.

## Migration roadmap (logic → core)

The goal is for all **reusable** logic to live in `soul-audio-core` (where it can
be `no_std` for firmware), leaving `soul-player-backend` as the thin std/desktop
adapter and `app` as pure visualization.

- **Already in core:** tag/metadata parsing (`soul-audio-tags`), decode,
  playback control, the queue.
- **Candidates to push toward core** (make the reusable parts `no_std`, keep the
  filesystem/platform parts in the service): cover-art *selection* logic (the
  embedded-vs-external decision, distinct from the `std::fs` lookup), and any
  library/track-model types that firmware would share.
- **Inherently platform (stays in the service/host):** recursive filesystem
  folder scanning and external-cover sidecar lookup (both are `std::fs`), and the
  `cpal`/actor sink lifecycle + event fan-out (in `soul-player-host`).

## Scans gallery

Every album's side images (cover, front, back, obi, and the booklet pages) are
browsable as a role-ordered thumbnail grid below the tracklist, with a
fullscreen keyboard-driven viewer. The feature keeps the UI as pure
visualization: enumeration, ordering and the viewer index math are a pure module
(`app/src/scans.rs`), the byte reads are the host's, and decode-to-texture is a
dedicated cache (`app/src/scan_art.rs`). The view (`app/src/views/scans.rs`) only
renders a prepared model.

- **Data path (side row → bytes → decode → texture → grid / viewer).** The side
  *table* (roles, dimensions, names, counts) is read from the already-fetched,
  baked index via `Catalog::side_file*`, resolved under the library lock into a
  `Vec<SideView>` by `PlayerHandle::album_side_views` (the app never holds a
  catalog or its lock). `scans::build_scan_model` filters to `SideKind::Image`,
  ranks by role (Front first, then medium/tray/obi/spine, booklets, back/box,
  the rest), then disc, then natural filename (`booklet (2)` before
  `booklet (10)`), and flags `multi_disc`. `State::scan_model` memoises the model
  on `(library_fingerprint, album)`. The *bytes* differ only by source: a local
  source reads the guarded path off the UI thread via
  `PlayerHandle::side_bytes` (a 64 MiB cap); a remote source fetches `/v0/side`
  for the full image and `/v0/thumb` for grid thumbnails. `ScanArtCache::request`
  turns those bytes into a Rune GPU texture and the grid / viewer draw it; a side
  that is still decoding, or whose format has no decoder, draws a placeholder.

- **Decoders.** Built-in formats (JPEG, PNG, WebP, GIF, BMP, TIFF) go through the
  `image` 0.25 crate on Rune's own worker pool via `ImageCache::load_mime`. JPEG
  XL is decoded by the pure-Rust `jxl` crate (jxl-rs `0.8`, BSD-3-Clause) to
  straight-alpha sRGB RGBA8 and handed over as `ImageCache::rgba`; the decoder
  gates on the header's declared dimensions first, so a decompression-bomb is an
  `Err`, never an OOM. Grid thumbs decode single-threaded on the media pool
  (whose width provides grid throughput); the latency-critical, usually-alone
  viewer page drives a rayon `JxlParallelRunner` on its own dedicated pool,
  capped to the same headroom the media pool reserves for audio/UI, for a ~3x
  single-image win without the two levers composing into oversubscription. AVIF
  and HEIC (and any unknown format) are classified `Decode::Broken` and never
  fetched, the grid draws the `IMAGE_OFF` placeholder for them.

- **Cache.** `ScanArtCache` is in-memory, two-tier (a large bound of small grid
  *thumbs* and a few full-size *viewer* pages) and bounded (a FIFO
  `BoundedCache`). Each texture is keyed by `ScanKey { source, album, index,
  tier, stamp }`, where `stamp` is the index's `content_key` when the core
  computed one (xxh3-64) and otherwise a cheap mix of `(size, mtime)`, so a file
  edited in place invalidates its texture. An in-flight set de-duplicates
  concurrent requests. The cache holds no bytes, only decoded `Image` handles.

- **Local vs remote.** The *structure* is identical (the same baked
  `side_file*` surface for both). Only the byte fetch differs: local reads the
  file and `ScanArtCache` downscales JXL in-process (there is no local
  thumbnailer); remote uses the server's `/v0/thumb` to bound bandwidth and
  `/v0/side` for the full page, with a one-shot index-refetch-and-retry on a
  409/404 (an index skew between the listing and the fetch).

- **Viewer keys.** Left / Right page to the previous / next scan, Home / End jump
  to the first / last, and Escape closes. Paging clamps at the ends (a `wrap`
  toggle is reserved, defaulted off); a move prefetches the new page's in-range
  neighbours. The viewer fits the image to the viewport (letterboxing any aspect)
  and captions it `N / total`.

- **Verification.** The headless `--scene album-scans{,-viewer,-viewer-next}`
  snapshots (`scripts/e2e-snaps.sh`) each wire the cache and block on
  `rune::Image::wait()` so `--snap` captures real decoded textures, not
  placeholders. The `#[ignore]` `real_library_scans_v1` app test scans a real
  multi-disc album (Genshin Symphony (Live): 72 scans, 68 JXL + 4 JPEG) into a
  throwaway config dir and asserts the grid count, Front-first order, that every
  scan decodes or placeholders without panicking, and that the read-only library
  is byte-for-byte unchanged (no `.soulidx` / lock / cache appears under it).
