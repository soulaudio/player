//! The Metadata Manager's review-SESSION state: which library tracks have a
//! path-inferred or unresolved Tier-1 field, how confident each guess is, and
//! which guesses the user has accepted into a pending write batch.
//!
//! This is NOT a durable store (unlike [`crate::hidden::HiddenStore`] or
//! [`crate::playlists::PlaylistStore`]): the durable truth lives host-side, in
//! the reversible metadata overlay (`soul_player_backend::metadata::OverlayStore`,
//! persisted to `.soul/metadata/overrides.toml`) and the destructive embed
//! writer, both reached through [`soul_player_host::PlayerHandle::apply_metadata_edits`].
//! This module only *derives* a review session from the live [`TrackView`]
//! projection ([`MetadataManager::rebuild`]) and *collects* the user's
//! accepted guesses into a batch of [`TrackEdit`]s
//! ([`MetadataManager::pending_edits`]) for that host seam to apply. Nothing
//! here calls the host: wiring a view, a route, and the actual
//! `apply_metadata_edits` call is later work (the view in a following task,
//! the filename->tag pattern engine in the task after that).
#![forbid(unsafe_code)]
// A complete state slice staged ahead of its callers: no view/route reads
// `State::metadata_mgr` or calls these methods yet (the view lands in a
// following task, the pattern engine in the one after that). Mirrors
// `app/src/ui.rs`'s `#![allow(dead_code)]` ("a complete scale, not every rung
// has a caller yet").
#![allow(dead_code)]

use std::collections::HashSet;
use std::path::PathBuf;

use soul_player_host::{MetaDest, MetaField, TrackEdit, TrackView, WriteReport, field_bits};

/// The filename->tag pattern [`MetadataManager`] starts with, in the same
/// `{Token}` style the managed-library organizer's path templates use (see
/// `organize_job::template_for`), so a user already familiar with one reads
/// the other. Unused until the pattern engine lands; stored here only so the
/// field has a sensible seed value rather than an empty string.
const DEFAULT_PATTERN: &str = "{Artist}/{Album}/{Track} - {Title}";

/// How confident a path-inferred guess is, decoded from [`TrackView::confidence`]'s
/// 2-bit-per-field packing. Mirrors the host's packing 1:1 (`None` = 0 ... `High`
/// = 3); see [`field_bits`] for which 2-bit slot belongs to which field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Conf {
    #[default]
    None,
    Low,
    Med,
    High,
}

impl Conf {
    /// Decode a confidence value already shifted down to its low 2 bits (any
    /// higher bits are masked off, so a caller can pass the raw shifted field
    /// without pre-masking). `3` and above outside `0..=3` cannot occur given
    /// the mask, but this never panics regardless.
    fn from_bits(bits: u16) -> Conf {
        match bits & 0b11 {
            1 => Conf::Low,
            2 => Conf::Med,
            3 => Conf::High,
            _ => Conf::None,
        }
    }
}

/// The confidence floor the review grid is filtered to. `All` shows every
/// candidate; `High` only those with at least one High-confidence guess;
/// `MedPlus` those with at least one Medium-or-High guess. A candidate with no
/// field guesses at all (a blank artist/album with nothing inferred) passes only
/// `All`, since it carries no confident guess to clear either filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ConfFilter {
    #[default]
    All,
    High,
    MedPlus,
}

/// A UI-local mirror of the host's [`MetaField`] (the editable Tier-1 fields),
/// kept distinct from the host wire type so a review session's shape never
/// silently drifts with the host contract. One variant per [`field_bits`] bit,
/// in the same order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum UiField {
    Title,
    Artist,
    Album,
    AlbumArtist,
    Year,
    Track,
    Disc,
    Genre,
    Composer,
    Comment,
}

impl UiField {
    /// Every field, in [`field_bits`] order (also the `inferred`/`confidence`
    /// packing order).
    const ALL: [UiField; 7] = [
        UiField::Title,
        UiField::Artist,
        UiField::Album,
        UiField::AlbumArtist,
        UiField::Year,
        UiField::Track,
        UiField::Disc,
    ];

    /// The fields shown as their own grid columns (the ones users most often
    /// need): File is not a field, so the columns are these three plus the
    /// Confidence column.
    pub(crate) const PRIMARY: [UiField; 3] = [UiField::Title, UiField::Artist, UiField::Album];

    /// The rarer fields shown behind a candidate's per-row expander rather than
    /// as always-on columns (also the extra editable fields in All-tracks). Genre
    /// is editable here but not in [`ALL`](Self::ALL): it has no path-inference
    /// provenance, so it never appears as a review guess, only a manual edit.
    pub(crate) const EXTRA: [UiField; 7] = [
        UiField::AlbumArtist,
        UiField::Year,
        UiField::Track,
        UiField::Disc,
        UiField::Genre,
        UiField::Composer,
        UiField::Comment,
    ];

    /// This field's bit in [`TrackView::inferred`] / [`TrackView::confidence`].
    fn bit(self) -> u16 {
        match self {
            UiField::Title => field_bits::TITLE,
            UiField::Artist => field_bits::ARTIST,
            UiField::Album => field_bits::ALBUM,
            UiField::AlbumArtist => field_bits::ALBUM_ARTIST,
            UiField::Year => field_bits::YEAR,
            UiField::Track => field_bits::TRACK,
            UiField::Disc => field_bits::DISC,
            UiField::Genre => field_bits::GENRE,
            UiField::Composer => field_bits::COMPOSER,
            UiField::Comment => field_bits::COMMENT,
        }
    }

    /// The host's wire [`MetaField`] this mirrors, used when building a
    /// [`TrackEdit`] for the host write seam.
    fn to_meta_field(self) -> MetaField {
        match self {
            UiField::Title => MetaField::Title,
            UiField::Artist => MetaField::Artist,
            UiField::Album => MetaField::Album,
            UiField::AlbumArtist => MetaField::AlbumArtist,
            UiField::Year => MetaField::Year,
            UiField::Track => MetaField::Track,
            UiField::Disc => MetaField::Disc,
            UiField::Genre => MetaField::Genre,
            UiField::Composer => MetaField::Composer,
            UiField::Comment => MetaField::Comment,
        }
    }

    /// The inverse of [`to_meta_field`](Self::to_meta_field): the `UiField` that
    /// mirrors a host [`MetaField`], so an apply-time filter can read a track's
    /// current value (via [`value_of`](Self::value_of)) for a wire edit.
    pub(crate) fn from_meta_field(field: MetaField) -> Self {
        match field {
            MetaField::Title => UiField::Title,
            MetaField::Artist => UiField::Artist,
            MetaField::Album => UiField::Album,
            MetaField::AlbumArtist => UiField::AlbumArtist,
            MetaField::Year => UiField::Year,
            MetaField::Track => UiField::Track,
            MetaField::Disc => UiField::Disc,
            MetaField::Genre => UiField::Genre,
            MetaField::Composer => UiField::Composer,
            MetaField::Comment => UiField::Comment,
        }
    }

    /// This field's current value on `track`, as a plain string (the two
    /// numeric fields render as bare numbers, a `0`/unknown reads as absent).
    /// The year prefers `original_date` over `release_date`, the same
    /// precedence the rest of the UI uses.
    pub(crate) fn value_of(self, track: &TrackView) -> Option<String> {
        // Join a multi-value credit/genre list with the editor's separator, so the
        // chip field shows each value as its own chip. The lists are only filled
        // for >1 value; a single value falls back to the scalar field.
        let join_names = |names: Vec<&str>| (!names.is_empty()).then(|| names.join(MULTI_SEP));
        match self {
            UiField::Title => track.title.clone(),
            UiField::Artist => join_names(track.artists.iter().map(|c| c.name.as_ref()).collect())
                .or_else(|| track.artist.as_deref().map(str::to_string)),
            UiField::Album => track.album.as_deref().map(str::to_string),
            UiField::AlbumArtist => join_names(
                track
                    .album_artists
                    .iter()
                    .map(|c| c.name.as_ref())
                    .collect(),
            )
            .or_else(|| track.album_artist.as_deref().map(str::to_string)),
            UiField::Year => {
                let packed = if track.original_date != 0 {
                    track.original_date
                } else {
                    track.release_date
                };
                let year = packed >> 9;
                (year != 0).then(|| year.to_string())
            }
            UiField::Track => (track.track_no != 0).then(|| track.track_no.to_string()),
            UiField::Disc => (track.disc_no != 0).then(|| track.disc_no.to_string()),
            UiField::Genre => join_names(track.genres.iter().map(|g| g.as_ref()).collect())
                .or_else(|| track.genre.as_deref().map(str::to_string)),
            UiField::Composer => track.composer.clone(),
            UiField::Comment => track.comment.clone(),
        }
    }

    /// Whether this field holds an ordered LIST of values (multiple artists /
    /// genres) rather than a single scalar, so a committed value is split on the
    /// separator, de-duplicated, and re-joined. Album-artist is multi-value too
    /// (co-headlined albums); title/album/year/track/disc are scalars.
    pub(crate) fn is_multi_value(self) -> bool {
        matches!(
            self,
            UiField::Artist | UiField::AlbumArtist | UiField::Genre
        )
    }

    /// Whether this field is numeric (year / track / disc), so a committed value
    /// is validated as a number before it is stored.
    pub(crate) fn is_numeric(self) -> bool {
        matches!(self, UiField::Year | UiField::Track | UiField::Disc)
    }

    /// Whether "apply to the whole album" makes sense for this field. Title, track
    /// number and disc number are inherently PER-TRACK (every track has its own),
    /// so propagating one value across the album would be a mistake; the rest
    /// (album, album-artist, year, genre, artist, composer, comment) are plausibly
    /// album-wide, so the detail offers the apply-to-album shortcut for them.
    pub(crate) fn applies_to_album(self) -> bool {
        !matches!(self, UiField::Title | UiField::Track | UiField::Disc)
    }
}

/// Whether `raw` is an acceptable value for a numeric `field`: empty (clears the
/// override), or digits - a bare year (<= 4 digits) for Year, a number or `n/total`
/// for Track / Disc. A non-numeric field always validates.
pub(crate) fn is_valid_numeric(field: UiField, raw: &str) -> bool {
    let v = raw.trim();
    if v.is_empty() || !field.is_numeric() {
        return true;
    }
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    match field {
        UiField::Year => v.len() <= 4 && digits(v),
        // A plain number, or the `n/total` form (both parts digits).
        _ => v.split('/').map(str::trim).all(digits),
    }
}

/// The canonical multi-value separator for DISPLAY and re-join: a semicolon and a
/// space (the MusicBrainz / Picard convention). Chosen over "/" (which breaks
/// "AC/DC") and "," (which breaks "Earth, Wind & Fire"). On INPUT we split on a
/// bare ";", so whatever spacing the user types ("A;B", "A ; B") normalizes to
/// this.
pub(crate) const MULTI_SEP: &str = "; ";

/// Normalize a committed cell value. A [multi-value](UiField::is_multi_value)
/// field is split on ";", each value trimmed with inner whitespace collapsed,
/// blank entries dropped, exact duplicates removed (first-seen order kept), then
/// re-joined with [`MULTI_SEP`]. A scalar field is just trimmed + collapsed.
/// Values are never case-folded or reordered: artist casing and order carry
/// meaning ("Tyler, The Creator", primary artist first).
pub(crate) fn normalize_field_value(field: UiField, raw: &str) -> String {
    let collapse = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    if !field.is_multi_value() {
        return collapse(raw);
    }
    let mut out: Vec<String> = Vec::new();
    for part in raw.split(';') {
        let v = collapse(part);
        if v.is_empty() || out.contains(&v) {
            continue;
        }
        out.push(v);
    }
    out.join(MULTI_SEP)
}

/// One field's path-inferred guess for a [`Candidate`] track: the guessed
/// value, how confident the importer was, and whether the user has accepted
/// it into the pending write batch.
///
/// `current` is the pre-inference (tag) value, when it is still recoverable.
/// v1 leaves it `None` always: the importer's path-inference does not hand
/// back a displaced tag value alongside the inferred one (there usually isn't
/// one, an inferred field is inferred precisely because the tag was absent),
/// so the review surface shows only the guess for now.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FieldGuess {
    pub(crate) field: UiField,
    pub(crate) current: Option<String>,
    pub(crate) guessed: Option<String>,
    pub(crate) confidence: Conf,
    pub(crate) accepted: bool,
}

/// A library track flagged for metadata review: at least one Tier-1 field was
/// path-inferred, or its artist/album is blank with nothing even inferred for
/// it. Keyed by the track's stable `audio_key` (survives a rescan that
/// renumbers the volatile catalog id), so a review session stays pinned to the
/// same tracks across a background rescan.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Candidate {
    pub(crate) audio_key: u64,
    /// A human-readable identity for the review row, built from whichever
    /// Tier-1 fields the track actually has. **Not a filesystem path**:
    /// `TrackView` is explicitly documented as carrying none ("A library track
    /// as sent to the UI (no path, no cover bytes)"), by design (no path, no
    /// cover bytes sent to the UI). This is the best available display label
    /// in its absence.
    pub(crate) display_path: String,
    /// The track's file path for the destructive embed write path. Always
    /// empty (`PathBuf::new()`) for now: `TrackView` carries no path, and this
    /// slice only ever produces [`MetaDest::Overlay`] edits, which key purely
    /// on `audio_key` and explicitly tolerate an empty path (see
    /// [`TrackEdit::path`]'s own doc: "an overlay-only caller may leave it
    /// `PathBuf::new()`"). A future `Embed` destination needs the real path
    /// resolved host-side (e.g. `PlayerHandle::locator_of`) at write time, not
    /// stored here.
    pub(crate) path: PathBuf,
    pub(crate) fields: Vec<FieldGuess>,
}

/// A one-shot outcome of the last Apply, raised as a toast and cleared when the
/// toast is dismissed (or when the next Apply starts). Distinct from
/// [`last_report`](MetadataManager::last_report), which persists to drive the
/// in-view result panel: this is the transient "an apply just finished" signal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ApplyNotice {
    /// The batch ran: `applied` edits written, `failed` of them could not be.
    Applied { applied: usize, failed: usize },
    /// The batch failed outright (no report), carrying the error text.
    Failed(String),
}

/// The Metadata Manager's review session. Default-constructed (no
/// candidates) by [`State::new`](crate::State::new); rebuilt lazily when the
/// Manager's view opens (a later task), not necessarily at startup.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MetadataManager {
    /// Tracks flagged for review by the last [`rebuild`](Self::rebuild).
    pub(crate) candidates: Vec<Candidate>,
    /// The editable filename->tag pattern (a later task's pattern engine
    /// reads/writes this); just stored here for now.
    pub(crate) pattern: String,
    /// Where an applied batch would land; the reversible overlay by default.
    pub(crate) dest: MetaDest,
    /// The outcome of the last batch actually applied through the host; set by
    /// the Apply flow's `finish_apply`, drives the in-view result panel.
    pub(crate) last_report: Option<WriteReport>,
    /// Whether any toggle has moved a guess's `accepted` state away from what
    /// the last `rebuild` set it to (set by `toggle_field`/`accept_all`/
    /// `accept_none`; cleared only by a fresh `rebuild`). Lets a later view
    /// warn before discarding unsaved review decisions.
    pub(crate) dirty: bool,
    /// True while an Apply batch is in flight (a worker thread is writing, or
    /// the inline headless write is running). The view disables the Apply
    /// button and shows progress, and the flow refuses to start a second batch,
    /// so a double-press cannot fire twice.
    pub(crate) applying: bool,
    /// True while the "write to your files" confirm is open: Apply with an
    /// `Embed`/`Both` destination parks here (those destinations write the
    /// user's audio files) until the user confirms. `Overlay` is reversible and
    /// skips it.
    pub(crate) confirm_embed: bool,
    /// True while the "remove the whole overlay?" confirm is open.
    pub(crate) confirm_remove_overlay: bool,
    /// The transient outcome of the last Apply, surfaced as a toast (see
    /// [`ApplyNotice`]); `None` once dismissed or before the first Apply.
    pub(crate) apply_notice: Option<ApplyNotice>,
    /// Whether the "Fix Tags" modal workspace is open. The Manager is a modal
    /// task (opened from the Library banner), not a sidebar route, so its
    /// visibility is slice state the root `view()` reads to mount the overlay.
    /// The live search text is a `rune::TextEdit` on [`State`](crate::State)
    /// (not `Clone`/`PartialEq`, so it cannot live in this slice); the grid's
    /// filter logic takes it as a query parameter (see
    /// [`visible_indices`](Self::visible_indices)).
    pub(crate) open: bool,
    /// The confidence floor the grid is filtered to (see [`ConfFilter`]).
    pub(crate) conf_filter: ConfFilter,
    /// The `audio_key`s whose per-row expander (the rarer Album-artist / Year /
    /// Track / Disc field rows) is open. Keyed by the stable `audio_key` so an
    /// expansion survives a rebuild that reorders candidates.
    pub(crate) expanded: HashSet<u64>,
    /// Which tab the modal shows: the scanner-flagged review, or the whole
    /// library for free-form editing (see [`MetadataMode`]).
    pub(crate) mode: MetadataMode,
    /// (All tracks) the cell being edited inline right now, as `(audio_key,
    /// field)`; `None` when nothing is mid-edit. The in-progress text lives in
    /// `State::metadata_edit_buf` (the framework routes keystrokes to a
    /// `rune::TextEdit` on State, like the search box).
    pub(crate) editing: Option<(u64, UiField)>,
    /// (All tracks) committed free-form field values, keyed by `(audio_key,
    /// field)`. Folded into [`pending_edits`](Self::pending_edits) and written by
    /// the same Apply path as accepted guesses; a manual value wins over a guess.
    pub(crate) manual: std::collections::HashMap<(u64, UiField), String>,
    /// (All tracks) the `audio_key`s ticked for a bulk "Set field" action.
    pub(crate) selected: HashSet<u64>,
    /// Undo/redo stack of `manual` snapshots; `history_pos` indexes the live one.
    /// [`push_history`](Self::push_history) appends after a user edit (coalescing
    /// no-ops and bounding the depth); [`undo`](Self::undo) / [`redo`](Self::redo)
    /// restore a snapshot. Reset to a lone baseline by `show` / `clear_manual`.
    pub(crate) history: Vec<std::collections::HashMap<(u64, UiField), String>>,
    pub(crate) history_pos: usize,
}

/// The Manager's two tabs: [`Review`](MetadataMode::Review) is the scanner-flagged
/// accept/reject flow; [`AllTracks`](MetadataMode::AllTracks) is the whole-library
/// free-form tag editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum MetadataMode {
    #[default]
    Review,
    AllTracks,
}

impl Default for MetadataManager {
    fn default() -> Self {
        Self {
            candidates: Vec::new(),
            pattern: DEFAULT_PATTERN.to_string(),
            dest: MetaDest::Overlay,
            last_report: None,
            dirty: false,
            applying: false,
            confirm_embed: false,
            confirm_remove_overlay: false,
            apply_notice: None,
            open: false,
            conf_filter: ConfFilter::All,
            expanded: HashSet::new(),
            mode: MetadataMode::Review,
            editing: None,
            manual: std::collections::HashMap::new(),
            selected: HashSet::new(),
            history: vec![std::collections::HashMap::new()],
            history_pos: 0,
        }
    }
}

/// Whether `view` is flagged for metadata review: at least one Tier-1 field
/// was path-inferred ([`TrackView::inferred`] non-zero), or its artist/album
/// is blank (no tag, and nothing inferred for it either, so no field guess
/// would otherwise surface it). Factored out of [`MetadataManager::rebuild`]
/// so the Library view's "N tracks need metadata" banner
/// ([`crate::views::library::track_list`]) counts by the EXACT same rule the
/// Manager groups by, the two can never drift apart.
pub(crate) fn needs_metadata(view: &TrackView) -> bool {
    view.inferred != 0 || view.artist.is_none() || view.album.is_none()
}

/// Count of tracks in `library` flagged for review, by the exact [`needs_metadata`]
/// rule. Shared by the Tracks banner, the universal "needs review" toast, and the
/// Settings -> Music Data warning so all three surfaces report one number.
pub(crate) fn needs_metadata_count(library: &[TrackView]) -> usize {
    library.iter().filter(|t| needs_metadata(t)).count()
}

/// A human-readable identity for a review row, built from whichever Tier-1
/// fields `track` actually has: `"Artist - Album - Title"`, degrading
/// gracefully as fields are missing, down to a bare `"Untitled"` for a track
/// with nothing tagged or inferred at all.
fn display_label(track: &TrackView) -> String {
    let mut parts = Vec::new();
    if let Some(artist) = track.artist.as_deref() {
        parts.push(artist.to_string());
    }
    if let Some(album) = track.album.as_deref() {
        parts.push(album.to_string());
    }
    parts.push(
        track
            .title
            .clone()
            .unwrap_or_else(|| "Untitled".to_string()),
    );
    parts.join(" - ")
}

impl MetadataManager {
    /// Rebuild [`candidates`](Self::candidates) from the live library: a
    /// track is flagged when [`TrackView::inferred`] is non-zero (at least one
    /// Tier-1 field was path-inferred) OR its artist/album is blank (no tag,
    /// and nothing inferred for it either, so no field guess would otherwise
    /// surface it). A fully-tagged track is never a candidate, so review scales
    /// with the library's actual metadata gaps, not its size.
    ///
    /// Replaces the whole candidate list and clears `dirty`; call again after
    /// `library` changes (a rescan, or a previously applied batch) to pick up
    /// the fresh state. Leaves `pattern`/`dest`/`last_report` untouched.
    pub(crate) fn rebuild(&mut self, library: &[TrackView]) {
        self.candidates = library
            .iter()
            .filter(|t| needs_metadata(t))
            .map(Self::build_candidate)
            .collect();
        self.dirty = false;
    }

    /// Build one [`Candidate`] from `track`, one [`FieldGuess`] per bit set in
    /// `track.inferred`. A field's confidence decodes from
    /// `track.confidence`'s 2-bit slot at `2 * field.trailing_zeros()`
    /// ([`field_bits`]'s doc); a [`Conf::High`] guess starts pre-accepted, any
    /// lower confidence starts rejected, so a quick accept-all pass only
    /// double-checks the guesses the importer itself was unsure about.
    fn build_candidate(track: &TrackView) -> Candidate {
        let fields = UiField::ALL
            .into_iter()
            .filter(|f| track.inferred & f.bit() != 0)
            .map(|field| {
                let shift = 2 * field.bit().trailing_zeros();
                let confidence = Conf::from_bits(track.confidence >> shift);
                FieldGuess {
                    field,
                    current: None,
                    guessed: field.value_of(track),
                    confidence,
                    accepted: confidence == Conf::High,
                }
            })
            .collect();
        Candidate {
            audio_key: track.audio_key,
            display_path: display_label(track),
            path: PathBuf::new(),
            fields,
        }
    }

    /// Flip one candidate's one field's acceptance. Out-of-range indices are a
    /// no-op (defensive; a view only ever passes indices it just iterated).
    pub(crate) fn toggle_field(&mut self, cand_idx: usize, field_idx: usize) {
        if let Some(guess) = self
            .candidates
            .get_mut(cand_idx)
            .and_then(|c| c.fields.get_mut(field_idx))
        {
            guess.accepted = !guess.accepted;
            self.dirty = true;
            self.last_report = None;
        }
    }

    /// Accept every guess across every candidate.
    pub(crate) fn accept_all(&mut self) {
        for guess in self.candidates.iter_mut().flat_map(|c| c.fields.iter_mut()) {
            guess.accepted = true;
        }
        self.dirty = true;
        self.last_report = None;
    }

    /// Reject every guess across every candidate (back to the pre-review state).
    pub(crate) fn accept_none(&mut self) {
        for guess in self.candidates.iter_mut().flat_map(|c| c.fields.iter_mut()) {
            guess.accepted = false;
        }
        self.dirty = true;
        self.last_report = None;
    }

    /// Set every guess's acceptance to `accepted` across only the candidates at
    /// `cand_indices` (a review group, e.g. one folder/album's candidates). The
    /// view groups candidates for display and passes the indices of one group's
    /// candidates, so its "accept all / none" acts on that group alone rather than
    /// the whole session. Out-of-range indices are skipped (defensive; a view only
    /// ever passes indices it just iterated).
    pub(crate) fn set_group_accepted(&mut self, cand_indices: &[usize], accepted: bool) {
        for &ci in cand_indices {
            if let Some(cand) = self.candidates.get_mut(ci) {
                for guess in &mut cand.fields {
                    guess.accepted = accepted;
                }
            }
        }
        self.dirty = true;
        self.last_report = None;
    }

    /// Open the "Fix Tags" modal: reset the confidence filter + expansions to a
    /// clean slate, rebuild the candidate list from the live library, and mark
    /// it visible. Resetting each open keeps a stale filter from a prior session
    /// from silently hiding rows this time. (The search `TextEdit` lives on
    /// `State`; the `open_metadata_manager` reducer clears it alongside this.)
    pub(crate) fn show(&mut self, library: &[TrackView]) {
        self.conf_filter = ConfFilter::All;
        self.expanded.clear();
        self.rebuild(library);
        self.reset_history();
        self.open = true;
    }

    /// Close the modal. Leaves the review decisions intact (a reopen rebuilds),
    /// so closing is never destructive.
    pub(crate) fn hide(&mut self) {
        self.open = false;
    }

    /// Switch tabs (Needs review <-> All tracks). Non-destructive: the review
    /// decisions and any pending manual edits persist across a switch.
    pub(crate) fn set_mode(&mut self, mode: MetadataMode) {
        self.mode = mode;
    }

    /// (All tracks) the committed free-form value for a cell, if any.
    pub(crate) fn manual_value(&self, key: u64, field: UiField) -> Option<&str> {
        self.manual.get(&(key, field)).map(String::as_str)
    }

    /// (All tracks) record a free-form value for a cell; a blank value clears it
    /// (so editing back to empty leaves no pending change).
    pub(crate) fn set_manual(&mut self, key: u64, field: UiField, value: String) {
        // A fresh edit supersedes the last apply's result banner, so it never
        // lingers stale beside newly-pending changes.
        self.last_report = None;
        let v = normalize_field_value(field, &value);
        if v.is_empty() {
            self.manual.remove(&(key, field));
        } else {
            self.manual.insert((key, field), v);
        }
    }

    /// EXPLICITLY clear `field` to empty: a KEPT empty-string override, distinct from
    /// `set_manual("")` which REVERTS a pending edit (removes it). The write turns this
    /// into a blank overlay value / a removed embedded tag, so the user can wipe a tag
    /// they don't want rather than only revert their own edits.
    pub(crate) fn clear_field(&mut self, key: u64, field: UiField) {
        self.last_report = None;
        self.manual.insert((key, field), String::new());
    }

    /// Drop all pending manual edits (after a successful Apply has written them).
    /// Resets the undo history to the written baseline: an Apply is a commit
    /// point, not an undoable edit.
    pub(crate) fn clear_manual(&mut self) {
        self.manual.clear();
        self.editing = None;
        self.selected.clear();
        self.reset_history();
    }

    /// Drop only the manual edits a successful Apply just WROTE (the batch's
    /// `(key, field)` pairs), keeping any edit made AFTER the apply started (not in the
    /// batch) so an in-flight write never erases newer in-progress work. Resets the
    /// undo history to the surviving pending edits as the new written baseline.
    pub(crate) fn clear_applied(&mut self, applied: &[(u64, UiField)]) {
        for pair in applied {
            self.manual.remove(pair);
        }
        self.editing = None;
        self.selected.clear();
        self.reset_history();
    }

    /// Reset the undo history to a lone baseline = the current `manual` (on open
    /// and after an Apply writes the pending edits).
    fn reset_history(&mut self) {
        self.history = vec![self.manual.clone()];
        self.history_pos = 0;
    }

    /// Snapshot `manual` as a new history entry after a user edit: drop any redo
    /// tail, coalesce a no-op (identical to the live entry), and bound the depth.
    /// Call this at each user-action boundary (a committed cell, a bulk set, a
    /// revert), NOT inside `set_manual` (a bulk set is one undo step, not N).
    pub(crate) fn push_history(&mut self) {
        self.history.truncate(self.history_pos + 1);
        if self.history.last() == Some(&self.manual) {
            return;
        }
        self.history.push(self.manual.clone());
        const MAX: usize = 128;
        if self.history.len() > MAX {
            let drop = self.history.len() - MAX;
            self.history.drain(..drop);
        }
        self.history_pos = self.history.len() - 1;
    }

    /// Whether there is a prior snapshot to [`undo`](Self::undo) to.
    pub(crate) fn can_undo(&self) -> bool {
        self.history_pos > 0
    }
    /// Whether there is a later snapshot to [`redo`](Self::redo) to.
    pub(crate) fn can_redo(&self) -> bool {
        self.history_pos + 1 < self.history.len()
    }

    /// Step back to the previous `manual` snapshot (if any).
    pub(crate) fn undo(&mut self) {
        if self.can_undo() {
            self.history_pos -= 1;
            self.manual = self.history[self.history_pos].clone();
            self.editing = None;
        }
    }
    /// Step forward to the next `manual` snapshot (if any).
    pub(crate) fn redo(&mut self) {
        if self.can_redo() {
            self.history_pos += 1;
            self.manual = self.history[self.history_pos].clone();
            self.editing = None;
        }
    }

    /// Discard every pending manual edit - an undoable "revert changes" (unlike
    /// `clear_manual`, which is the post-Apply commit point and resets history).
    pub(crate) fn revert(&mut self) {
        if self.manual.is_empty() {
            return;
        }
        self.manual.clear();
        self.editing = None;
        self.selected.clear();
        self.push_history();
    }

    /// (All tracks) toggle whether a track is ticked for a bulk "Set field".
    pub(crate) fn toggle_selected(&mut self, key: u64) {
        if !self.selected.remove(&key) {
            self.selected.insert(key);
        }
    }

    /// (All tracks) whether a track is in the bulk selection.
    pub(crate) fn is_selected(&self, key: u64) -> bool {
        self.selected.contains(&key)
    }

    /// (All tracks) clear the bulk selection without touching any edits.
    pub(crate) fn clear_selected(&mut self) {
        self.selected.clear();
    }

    /// (All tracks) set one field to `value` on every selected track at once:
    /// each becomes a manual edit (a blank value clears that field's edit). The
    /// selection is left intact so several fields can be set in a row.
    pub(crate) fn set_selected_field(&mut self, field: UiField, value: &str) {
        // Take the set out so `set_manual` can borrow `self` mutably while we
        // iterate, then put it back (the selection survives a bulk set).
        let selected = std::mem::take(&mut self.selected);
        for &key in &selected {
            self.set_manual(key, field, value.to_string());
        }
        self.selected = selected;
    }

    /// Whether `cand` clears the active [`conf_filter`](Self::conf_filter): it
    /// has at least one guess at or above the filtered floor. A candidate with
    /// no guesses clears only `All`.
    fn passes_conf(&self, cand: &Candidate) -> bool {
        match self.conf_filter {
            ConfFilter::All => true,
            ConfFilter::High => cand.fields.iter().any(|f| f.confidence == Conf::High),
            ConfFilter::MedPlus => cand
                .fields
                .iter()
                .any(|f| matches!(f.confidence, Conf::Med | Conf::High)),
        }
    }

    /// Whether `cand` matches the lowercased search term `q` (`q` is assumed
    /// already trimmed + lowercased): its display label or any guessed/current
    /// field value contains it.
    fn matches_search(cand: &Candidate, q: &str) -> bool {
        if cand.display_path.to_lowercase().contains(q) {
            return true;
        }
        cand.fields.iter().any(|f| {
            f.guessed
                .as_deref()
                .is_some_and(|v| v.to_lowercase().contains(q))
                || f.current
                    .as_deref()
                    .is_some_and(|v| v.to_lowercase().contains(q))
        })
    }

    /// The indices (into [`candidates`](Self::candidates)) of the candidates the
    /// grid currently shows: those passing both the `query` search term and the
    /// confidence filter, in candidate order. The grid renders these, the group
    /// spans are computed over these, and the toolbar's bulk actions scope to
    /// these, so "Select all" never silently touches a filtered-out row. `query`
    /// is the raw search text (from the `State` `TextEdit`); it is trimmed +
    /// lowercased here, so an empty/whitespace query filters nothing.
    pub(crate) fn visible_indices(&self, query: &str) -> Vec<usize> {
        let q = query.trim().to_lowercase();
        self.candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| self.passes_conf(c) && (q.is_empty() || Self::matches_search(c, &q)))
            .map(|(i, _)| i)
            .collect()
    }

    /// Accept only the High-confidence guesses among the candidates at
    /// `cand_indices` (leaving Medium/Low guesses as they are). The toolbar's
    /// "Accept all High-confidence" over the filtered set: a one-press way to
    /// take every guess the importer was sure about without rubber-stamping the
    /// shakier ones.
    pub(crate) fn accept_high_confidence(&mut self, cand_indices: &[usize]) {
        for &ci in cand_indices {
            if let Some(cand) = self.candidates.get_mut(ci) {
                for guess in &mut cand.fields {
                    if guess.confidence == Conf::High {
                        guess.accepted = true;
                    }
                }
            }
        }
        self.dirty = true;
        self.last_report = None;
    }

    /// Set every guess on one candidate to `accepted` (the per-row checkbox). A
    /// no-op for an out-of-range index.
    pub(crate) fn set_candidate_accepted(&mut self, cand_idx: usize, accepted: bool) {
        if let Some(cand) = self.candidates.get_mut(cand_idx) {
            for guess in &mut cand.fields {
                guess.accepted = accepted;
            }
            self.dirty = true;
            self.last_report = None;
        }
    }

    /// Toggle the acceptance of the guess for `field` on candidate `cand_idx`
    /// (the grid cell click). No-op if the candidate has no guess for that field
    /// (an empty cell is not clickable) or the index is out of range.
    pub(crate) fn toggle_field_kind(&mut self, cand_idx: usize, field: UiField) {
        if let Some(guess) = self
            .candidates
            .get_mut(cand_idx)
            .and_then(|c| c.fields.iter_mut().find(|f| f.field == field))
        {
            guess.accepted = !guess.accepted;
            self.dirty = true;
            self.last_report = None;
        }
    }

    /// The guess for `field` on candidate `cand_idx`, if that field was
    /// inferred (so a grid cell can render `+value`/accepted state). `None` =
    /// no guess for that field = an empty, inert cell.
    pub(crate) fn guess_for(&self, cand_idx: usize, field: UiField) -> Option<&FieldGuess> {
        self.candidates
            .get(cand_idx)
            .and_then(|c| c.fields.iter().find(|f| f.field == field))
    }

    /// Toggle whether candidate `audio_key`'s per-row expander (its rarer
    /// fields) is open.
    pub(crate) fn toggle_expanded(&mut self, audio_key: u64) {
        if !self.expanded.remove(&audio_key) {
            self.expanded.insert(audio_key);
        }
    }

    /// Whether candidate `audio_key`'s per-row expander is open.
    pub(crate) fn is_expanded(&self, audio_key: u64) -> bool {
        self.expanded.contains(&audio_key)
    }

    /// Whether any guess on any candidate is accepted, i.e. whether
    /// [`pending_edits`](Self::pending_edits) would yield a non-empty batch. A
    /// cheap predicate the view calls every frame to enable/disable Apply,
    /// without allocating (and cloning) the whole edit batch each time.
    pub(crate) fn has_pending_edits(&self) -> bool {
        !self.manual.is_empty()
            || self
                .candidates
                .iter()
                .any(|c| c.fields.iter().any(|f| f.accepted))
    }

    /// How many files have at least one accepted guess, i.e. how many
    /// [`TrackEdit`]s [`pending_edits`](Self::pending_edits) would yield. Shown on
    /// the Apply button so the user sees how many files a write would touch.
    pub(crate) fn pending_count(&self) -> usize {
        let mut keys: HashSet<u64> = self
            .candidates
            .iter()
            .filter(|c| c.fields.iter().any(|f| f.accepted))
            .map(|c| c.audio_key)
            .collect();
        keys.extend(self.manual.keys().map(|(k, _)| *k));
        keys.len()
    }

    /// Collect the accepted guesses AND the free-form manual edits into one batch
    /// of host [`TrackEdit`]s, one per file with at least one edit. A field that
    /// has both an accepted guess and a manual value takes the manual value
    /// (explicit user intent wins). `path` is left empty: the overlay keys on
    /// `audio_key` and the embed writer resolves the file from it host-side.
    pub(crate) fn pending_edits(&self) -> Vec<TrackEdit> {
        use std::collections::HashMap;
        let mut by_key: HashMap<u64, HashMap<MetaField, Option<String>>> = HashMap::new();
        for c in &self.candidates {
            for f in c.fields.iter().filter(|f| f.accepted) {
                by_key
                    .entry(c.audio_key)
                    .or_default()
                    .insert(f.field.to_meta_field(), f.guessed.clone());
            }
        }
        for ((key, field), value) in &self.manual {
            by_key
                .entry(*key)
                .or_default()
                .insert(field.to_meta_field(), Some(value.clone()));
        }
        by_key
            .into_iter()
            // Skip tracks with no content key (audio_key == 0): the overlay keys on
            // audio_key and the read-side merge skips 0, so an edit to a key-0 track
            // could never show, and several key-0 tracks would otherwise share ONE
            // overlay slot (edits bleeding across them) and leave a dead 0.. entry in
            // the sidecar. They are uneditable; drop their edits.
            .filter(|(audio_key, fields)| *audio_key != 0 && !fields.is_empty())
            .map(|(audio_key, fields)| TrackEdit {
                audio_key,
                path: PathBuf::new(),
                fields: fields.into_iter().collect(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn mode_defaults_to_review_and_switches_stickily() {
        let mut mgr = MetadataManager::default();
        assert_eq!(mgr.mode, MetadataMode::Review);
        mgr.set_mode(MetadataMode::AllTracks);
        assert_eq!(mgr.mode, MetadataMode::AllTracks);
        mgr.set_mode(MetadataMode::Review);
        assert_eq!(mgr.mode, MetadataMode::Review);
    }

    #[test]
    fn manual_edits_feed_pending_and_a_blank_clears_them() {
        let mut mgr = MetadataManager::default();
        assert!(!mgr.has_pending_edits());
        mgr.set_manual(100, UiField::Album, "Manual Album".into());
        assert_eq!(mgr.manual_value(100, UiField::Album), Some("Manual Album"));
        assert!(mgr.has_pending_edits());
        assert_eq!(mgr.pending_count(), 1);
        let edits = mgr.pending_edits();
        let e = edits
            .iter()
            .find(|e| e.audio_key == 100)
            .expect("a manual edit yields a TrackEdit for its audio_key");
        assert!(
            e.fields
                .iter()
                .any(|(_, v)| v.as_deref() == Some("Manual Album")),
            "the manual value is in the batch"
        );
        // Editing back to blank removes the pending change.
        mgr.set_manual(100, UiField::Album, "   ".into());
        assert_eq!(mgr.manual_value(100, UiField::Album), None);
        assert!(!mgr.has_pending_edits());
        // clear_manual drops everything (as a successful Apply does).
        mgr.set_manual(7, UiField::Title, "X".into());
        mgr.clear_manual();
        assert!(!mgr.has_pending_edits());
    }

    #[test]
    fn bulk_set_field_writes_to_every_selected_track() {
        let mut mgr = MetadataManager::default();
        mgr.toggle_selected(10);
        mgr.toggle_selected(20);
        assert!(mgr.is_selected(10) && mgr.is_selected(20));
        mgr.set_selected_field(UiField::Album, "Bulk Album");
        assert_eq!(mgr.manual_value(10, UiField::Album), Some("Bulk Album"));
        assert_eq!(mgr.manual_value(20, UiField::Album), Some("Bulk Album"));
        assert_eq!(mgr.pending_count(), 2, "both selected tracks get an edit");
        // Toggling a track off removes just it from the selection.
        mgr.toggle_selected(10);
        assert!(!mgr.is_selected(10) && mgr.is_selected(20));
        // clear_manual drops both the edits and the selection.
        mgr.clear_manual();
        assert!(!mgr.is_selected(20));
        assert!(!mgr.has_pending_edits());
    }

    #[test]
    fn multi_value_normalize_splits_trims_dedups_and_keeps_order() {
        // Multiple artists: split on ";", and whatever spacing the user types
        // normalizes to the canonical "; ".
        assert_eq!(
            normalize_field_value(UiField::Artist, "Artist A; Artist B; Artist C"),
            "Artist A; Artist B; Artist C"
        );
        assert_eq!(
            normalize_field_value(UiField::Artist, "Artist A;Artist B"),
            "Artist A; Artist B"
        );
        assert_eq!(
            normalize_field_value(UiField::Artist, "Artist A ; Artist B"),
            "Artist A; Artist B"
        );
        // Blank entries dropped, inner whitespace collapsed, exact duplicates
        // removed, first-seen order kept.
        assert_eq!(
            normalize_field_value(UiField::Artist, "Artist A;  ; Artist  B ; Artist A"),
            "Artist A; Artist B"
        );
        // A trailing separator leaves no empty trailing value.
        assert_eq!(normalize_field_value(UiField::Artist, "Solo; "), "Solo");
        // Casing is NEVER folded ("beta" and "BETA" stay distinct) and order is
        // NEVER changed; only an EXACT duplicate is dropped.
        assert_eq!(
            normalize_field_value(UiField::Artist, "beta; Alpha; BETA; beta"),
            "beta; Alpha; BETA"
        );
        // Genre and album-artist are multi-value too.
        assert_eq!(
            normalize_field_value(UiField::Genre, "Rock; Jazz; Rock"),
            "Rock; Jazz"
        );
        assert_eq!(
            normalize_field_value(UiField::AlbumArtist, "Various; Various Artists"),
            "Various; Various Artists"
        );
        // Scalars are just trimmed + whitespace-collapsed, and keep a ";" verbatim
        // (a title/album is one value, not a list).
        assert_eq!(
            normalize_field_value(UiField::Title, "  A  Long   Title  "),
            "A Long Title"
        );
        assert_eq!(
            normalize_field_value(UiField::Album, "Disc 1; Disc 2"),
            "Disc 1; Disc 2"
        );
    }

    #[test]
    fn editing_a_multi_artist_cell_adds_then_removes_values() {
        let mut mgr = MetadataManager::default();
        // One artist to start.
        mgr.set_manual(1, UiField::Artist, "Artist A".into());
        assert_eq!(mgr.manual_value(1, UiField::Artist), Some("Artist A"));
        // Add a second (the user appends "; Artist B").
        mgr.set_manual(1, UiField::Artist, "Artist A; Artist B".into());
        assert_eq!(
            mgr.manual_value(1, UiField::Artist),
            Some("Artist A; Artist B")
        );
        // Remove the first (the user edits down to just the second).
        mgr.set_manual(1, UiField::Artist, "Artist B".into());
        assert_eq!(mgr.manual_value(1, UiField::Artist), Some("Artist B"));
        // Clearing to blank drops the edit entirely.
        mgr.set_manual(1, UiField::Artist, String::new());
        assert_eq!(mgr.manual_value(1, UiField::Artist), None);
    }

    #[test]
    fn bulk_set_multi_value_normalizes_each_selected_track() {
        let mut mgr = MetadataManager::default();
        mgr.toggle_selected(10);
        mgr.toggle_selected(20);
        // A messy bulk value is normalized the same as an inline edit.
        mgr.set_selected_field(UiField::Artist, "Artist A;Artist A; Artist B");
        assert_eq!(
            mgr.manual_value(10, UiField::Artist),
            Some("Artist A; Artist B")
        );
        assert_eq!(
            mgr.manual_value(20, UiField::Artist),
            Some("Artist A; Artist B")
        );
    }

    #[test]
    fn numeric_validation_accepts_numbers_and_rejects_junk() {
        // Year: up to 4 digits, or empty (which clears the override).
        assert!(is_valid_numeric(UiField::Year, "1999"));
        assert!(is_valid_numeric(UiField::Year, ""));
        assert!(!is_valid_numeric(UiField::Year, "199x"));
        assert!(
            !is_valid_numeric(UiField::Year, "19999"),
            "a year is <= 4 digits"
        );
        // Track / Disc: a number or the n/total form.
        assert!(is_valid_numeric(UiField::Track, "5"));
        assert!(is_valid_numeric(UiField::Track, "3/12"));
        assert!(!is_valid_numeric(UiField::Track, "A"));
        assert!(
            !is_valid_numeric(UiField::Disc, "1/"),
            "a blank part is invalid"
        );
        // Non-numeric fields always validate.
        assert!(is_valid_numeric(UiField::Title, "anything goes"));
    }

    #[test]
    fn undo_redo_steps_through_edit_history() {
        let mut mgr = MetadataManager::default();
        assert!(!mgr.can_undo() && !mgr.can_redo(), "nothing edited yet");
        mgr.set_manual(1, UiField::Title, "First".into());
        mgr.push_history();
        mgr.set_manual(1, UiField::Title, "Second".into());
        mgr.push_history();
        assert_eq!(mgr.manual_value(1, UiField::Title), Some("Second"));
        assert!(mgr.can_undo() && !mgr.can_redo());
        mgr.undo();
        assert_eq!(mgr.manual_value(1, UiField::Title), Some("First"));
        assert!(mgr.can_undo() && mgr.can_redo());
        mgr.undo();
        assert_eq!(
            mgr.manual_value(1, UiField::Title),
            None,
            "back to baseline"
        );
        assert!(!mgr.can_undo() && mgr.can_redo());
        mgr.redo();
        assert_eq!(mgr.manual_value(1, UiField::Title), Some("First"));
        // A fresh edit after an undo truncates the redo future.
        mgr.set_manual(1, UiField::Title, "Branch".into());
        mgr.push_history();
        assert!(!mgr.can_redo(), "a fresh edit drops the redo tail");
        assert_eq!(mgr.manual_value(1, UiField::Title), Some("Branch"));
    }

    #[test]
    fn revert_discards_pending_and_is_undoable() {
        let mut mgr = MetadataManager::default();
        mgr.set_manual(1, UiField::Album, "A".into());
        mgr.push_history();
        mgr.set_manual(2, UiField::Album, "B".into());
        mgr.push_history();
        assert_eq!(mgr.pending_count(), 2);
        mgr.revert();
        assert!(
            !mgr.has_pending_edits(),
            "revert discards every pending edit"
        );
        assert!(mgr.can_undo(), "revert is itself undoable");
        mgr.undo();
        assert_eq!(
            mgr.pending_count(),
            2,
            "undo brings the reverted edits back"
        );
    }

    #[test]
    fn clear_manual_resets_history_so_undo_cannot_cross_an_apply() {
        let mut mgr = MetadataManager::default();
        mgr.set_manual(1, UiField::Title, "X".into());
        mgr.push_history();
        assert!(mgr.can_undo());
        // A successful Apply clears + baselines: nothing to undo across it.
        mgr.clear_manual();
        assert!(!mgr.can_undo() && !mgr.can_redo());
        assert!(!mgr.has_pending_edits());
    }

    /// The standalone predicate the Library banner reuses: true for an
    /// inferred field or a blank artist/album, false for a fully-tagged track.
    /// Mirrors `rebuild_includes_only_inferred_or_unresolved_tracks` below
    /// one level down (the predicate itself, not `rebuild`'s use of it), so a
    /// future edit to one without the other fails loudly.
    #[test]
    fn needs_metadata_true_for_inferred_or_blank_false_for_fully_tagged() {
        let fully_tagged = TrackView {
            audio_key: 1,
            title: Some("Tagged".into()),
            artist: Some(Arc::from("An Artist")),
            album: Some(Arc::from("An Album")),
            inferred: 0,
            confidence: 0,
            ..Default::default()
        };
        assert!(!needs_metadata(&fully_tagged));

        let inferred_title = TrackView {
            inferred: field_bits::TITLE,
            ..fully_tagged.clone()
        };
        assert!(
            needs_metadata(&inferred_title),
            "an inferred field flags it"
        );

        let blank_artist = TrackView {
            artist: None,
            ..fully_tagged.clone()
        };
        assert!(needs_metadata(&blank_artist), "a blank artist flags it");

        let blank_album = TrackView {
            album: None,
            ..fully_tagged
        };
        assert!(needs_metadata(&blank_album), "a blank album flags it");
    }

    /// A fully-tagged track (nothing inferred, nothing blank) is never a
    /// candidate; a track with an inferred field, and one with a blank
    /// artist/album but nothing inferred, both are.
    #[test]
    fn rebuild_includes_only_inferred_or_unresolved_tracks() {
        let fully_tagged = TrackView {
            audio_key: 1,
            title: Some("Tagged".into()),
            artist: Some(Arc::from("An Artist")),
            album: Some(Arc::from("An Album")),
            inferred: 0,
            confidence: 0,
            ..Default::default()
        };
        let inferred_title = TrackView {
            audio_key: 2,
            title: Some("Guessed Title".into()),
            artist: Some(Arc::from("An Artist")),
            album: Some(Arc::from("An Album")),
            inferred: field_bits::TITLE,
            confidence: 3, // High, shift 0
            ..Default::default()
        };
        let blank_artist = TrackView {
            audio_key: 3,
            title: Some("Has Title".into()),
            artist: None,
            album: Some(Arc::from("An Album")),
            inferred: 0,
            confidence: 0,
            ..Default::default()
        };
        let library = [fully_tagged, inferred_title, blank_artist];

        let mut mgr = MetadataManager::default();
        mgr.rebuild(&library);

        let keys: Vec<u64> = mgr.candidates.iter().map(|c| c.audio_key).collect();
        assert_eq!(
            keys,
            vec![2, 3],
            "only the inferred and blank-artist tracks are flagged"
        );
    }

    /// A High-confidence inferred field starts pre-accepted; a Low-confidence
    /// one on the same track starts rejected.
    #[test]
    fn high_confidence_field_is_preaccepted_low_is_not() {
        let shift_title = 2 * field_bits::TITLE.trailing_zeros();
        let shift_artist = 2 * field_bits::ARTIST.trailing_zeros();
        let track = TrackView {
            audio_key: 42,
            title: Some("Guessed Title".into()),
            artist: Some(Arc::from("Guessed Artist")),
            album: Some(Arc::from("An Album")),
            inferred: field_bits::TITLE | field_bits::ARTIST,
            confidence: (3 << shift_title) | (1 << shift_artist), // High, Low
            ..Default::default()
        };

        let mut mgr = MetadataManager::default();
        mgr.rebuild(std::slice::from_ref(&track));

        let cand = &mgr.candidates[0];
        let title_guess = cand
            .fields
            .iter()
            .find(|f| f.field == UiField::Title)
            .unwrap();
        let artist_guess = cand
            .fields
            .iter()
            .find(|f| f.field == UiField::Artist)
            .unwrap();
        assert_eq!(title_guess.confidence, Conf::High);
        assert!(
            title_guess.accepted,
            "a High-confidence guess starts accepted"
        );
        assert_eq!(artist_guess.confidence, Conf::Low);
        assert!(
            !artist_guess.accepted,
            "a Low-confidence guess starts rejected"
        );
    }

    /// `toggle_field` flips exactly the targeted field's acceptance and
    /// nothing else, and marks the session dirty.
    #[test]
    fn toggle_field_flips_only_the_targeted_guess() {
        let track = TrackView {
            audio_key: 7,
            title: Some("Guessed Title".into()),
            artist: Some(Arc::from("Guessed Artist")),
            album: Some(Arc::from("An Album")),
            inferred: field_bits::TITLE | field_bits::ARTIST,
            confidence: 0, // both None/low-ish, both start rejected
            ..Default::default()
        };
        let mut mgr = MetadataManager::default();
        mgr.rebuild(std::slice::from_ref(&track));
        assert!(!mgr.dirty);
        assert!(!mgr.candidates[0].fields[0].accepted);
        assert!(!mgr.candidates[0].fields[1].accepted);

        mgr.toggle_field(0, 0);
        assert!(
            mgr.candidates[0].fields[0].accepted,
            "the targeted field flipped on"
        );
        assert!(
            !mgr.candidates[0].fields[1].accepted,
            "the other field is untouched"
        );
        assert!(mgr.dirty);

        mgr.toggle_field(0, 0);
        assert!(
            !mgr.candidates[0].fields[0].accepted,
            "a second toggle flips it back off"
        );
    }

    /// An out-of-range index is a no-op, not a panic.
    #[test]
    fn toggle_field_out_of_range_is_a_noop() {
        let mut mgr = MetadataManager::default();
        mgr.toggle_field(0, 0);
        assert!(
            !mgr.dirty,
            "nothing existed to toggle, so dirty stays false"
        );
    }

    /// `accept_all`/`accept_none` set every guess's acceptance across every
    /// candidate.
    #[test]
    fn accept_all_and_accept_none_cover_every_candidate() {
        let a = TrackView {
            audio_key: 1,
            title: Some("A".into()),
            artist: Some(Arc::from("Artist")),
            album: Some(Arc::from("Album")),
            inferred: field_bits::TITLE,
            confidence: 0,
            ..Default::default()
        };
        let b = TrackView {
            audio_key: 2,
            title: Some("B".into()),
            artist: Some(Arc::from("Artist")),
            album: Some(Arc::from("Album")),
            inferred: field_bits::ARTIST,
            confidence: 0,
            ..Default::default()
        };
        let mut mgr = MetadataManager::default();
        mgr.rebuild(&[a, b]);

        mgr.accept_all();
        assert!(
            mgr.candidates
                .iter()
                .all(|c| c.fields.iter().all(|f| f.accepted))
        );

        mgr.accept_none();
        assert!(
            mgr.candidates
                .iter()
                .all(|c| c.fields.iter().all(|f| !f.accepted))
        );
    }

    /// `set_group_accepted` flips acceptance only for the candidates whose indices
    /// it is given, leaving the rest of the session untouched, and marks it dirty.
    #[test]
    fn set_group_accepted_scopes_to_the_given_candidates() {
        let a = TrackView {
            audio_key: 1,
            title: Some("A".into()),
            artist: Some(Arc::from("Artist")),
            album: Some(Arc::from("Album")),
            inferred: field_bits::TITLE,
            confidence: 0,
            ..Default::default()
        };
        let b = TrackView {
            audio_key: 2,
            title: Some("B".into()),
            artist: Some(Arc::from("Artist")),
            album: Some(Arc::from("Album")),
            inferred: field_bits::ARTIST,
            confidence: 0,
            ..Default::default()
        };
        let c = TrackView {
            audio_key: 3,
            title: Some("C".into()),
            artist: Some(Arc::from("Artist")),
            album: Some(Arc::from("Album")),
            inferred: field_bits::ALBUM,
            confidence: 0,
            ..Default::default()
        };
        let mut mgr = MetadataManager::default();
        mgr.rebuild(&[a, b, c]);

        // Accept only the group {0, 2}; candidate 1 must stay rejected.
        mgr.set_group_accepted(&[0, 2], true);
        assert!(mgr.candidates[0].fields.iter().all(|f| f.accepted));
        assert!(mgr.candidates[2].fields.iter().all(|f| f.accepted));
        assert!(
            mgr.candidates[1].fields.iter().all(|f| !f.accepted),
            "a candidate outside the group is untouched"
        );
        assert!(mgr.dirty);

        // Clearing the same group rejects only those; an out-of-range index is a no-op.
        mgr.set_group_accepted(&[0, 2, 99], false);
        assert!(mgr.candidates[0].fields.iter().all(|f| !f.accepted));
        assert!(mgr.candidates[2].fields.iter().all(|f| !f.accepted));
    }

    /// `pending_edits` returns one `TrackEdit` per candidate with at least one
    /// accepted field, keyed by `audio_key`, carrying only the accepted
    /// field/value pairs mapped to the host's `MetaField`; a candidate with
    /// nothing accepted contributes no edit at all.
    #[test]
    fn pending_edits_returns_only_accepted_fields_keyed_by_audio_key() {
        let accepted_one = TrackView {
            audio_key: 100,
            title: Some("Guessed".into()),
            artist: Some(Arc::from("Artist")),
            album: Some(Arc::from("Album")),
            inferred: field_bits::TITLE | field_bits::ARTIST,
            confidence: 0,
            ..Default::default()
        };
        let accepted_none = TrackView {
            audio_key: 200,
            title: Some("Other".into()),
            artist: Some(Arc::from("Artist")),
            album: Some(Arc::from("Album")),
            inferred: field_bits::ALBUM,
            confidence: 0,
            ..Default::default()
        };
        let mut mgr = MetadataManager::default();
        mgr.rebuild(&[accepted_one, accepted_none]);

        // Accept only the TITLE guess on the first candidate; leave the ARTIST
        // guess (same candidate) and the whole second candidate rejected.
        mgr.toggle_field(0, 0);

        let edits = mgr.pending_edits();
        assert_eq!(
            edits.len(),
            1,
            "only the candidate with an accepted field produces an edit"
        );
        let edit = &edits[0];
        assert_eq!(edit.audio_key, 100);
        assert_eq!(
            edit.fields.len(),
            1,
            "the rejected ARTIST guess is excluded"
        );
        assert_eq!(edit.fields[0].0, MetaField::Title);
        assert_eq!(edit.fields[0].1.as_deref(), Some("Guessed"));
    }

    /// An edit on a track with NO content key (audio_key == 0) is DROPPED from the batch:
    /// the overlay keys on audio_key and the read-side merge skips 0, so a key-0 edit
    /// could never show and several key-0 tracks would otherwise share one overlay slot.
    /// A keyed track's edit still comes through.
    #[test]
    fn pending_edits_drops_edits_on_a_zero_audio_key() {
        let mut mgr = MetadataManager::default();
        mgr.set_manual(0, UiField::Title, "No key".into());
        mgr.set_manual(5, UiField::Title, "Keyed".into());
        let edits = mgr.pending_edits();
        assert_eq!(edits.len(), 1, "only the keyed track produces an edit");
        assert_eq!(edits[0].audio_key, 5);
    }

    /// `clear_field` records an EXPLICIT empty (a kept "" override) that `pending_edits`
    /// emits as `Some("")`, distinct from `set_manual("")` which REVERTS (removes the
    /// pending edit).
    #[test]
    fn clear_field_records_an_explicit_empty_distinct_from_revert() {
        let mut mgr = MetadataManager::default();
        mgr.set_manual(1, UiField::Title, "X".into());
        mgr.clear_field(1, UiField::Title);
        assert_eq!(
            mgr.manual_value(1, UiField::Title),
            Some(""),
            "clear keeps an explicit empty"
        );
        let edits = mgr.pending_edits();
        assert_eq!(edits.len(), 1);
        assert_eq!(
            edits[0].fields[0].1.as_deref(),
            Some(""),
            "the clear is emitted as an empty value"
        );
        // set_manual with empty REVERTS (removes the override), unlike clear.
        mgr.set_manual(1, UiField::Title, String::new());
        assert_eq!(
            mgr.manual_value(1, UiField::Title),
            None,
            "set_manual empty reverts"
        );
    }

    /// A helper library: three candidates, each with one inferred field at a
    /// distinct confidence (High / Med / Low) and a distinct guessed value, so a
    /// filter/search test can target them individually.
    fn graded_library() -> [TrackView; 3] {
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mk = |key: u64, title: &str, conf: u16| TrackView {
            audio_key: key,
            title: Some(title.into()),
            artist: Some(Arc::from("Artist")),
            album: Some(Arc::from("Album")),
            inferred: field_bits::TITLE,
            confidence: conf << shift,
            ..Default::default()
        };
        [
            mk(1, "Alpha", 3),   // High
            mk(2, "Bravo", 2),   // Med
            mk(3, "Charlie", 1), // Low
        ]
    }

    /// The confidence filter narrows `visible_indices`: `All` shows all, `High`
    /// only the High candidate, `MedPlus` the High + Med ones.
    #[test]
    fn visible_indices_honours_the_confidence_filter() {
        let mut mgr = MetadataManager::default();
        mgr.rebuild(&graded_library());

        mgr.conf_filter = ConfFilter::All;
        assert_eq!(mgr.visible_indices(""), vec![0, 1, 2]);

        mgr.conf_filter = ConfFilter::High;
        assert_eq!(
            mgr.visible_indices(""),
            vec![0],
            "only the High-confidence candidate clears the High filter"
        );

        mgr.conf_filter = ConfFilter::MedPlus;
        assert_eq!(
            mgr.visible_indices(""),
            vec![0, 1],
            "High and Med clear MedPlus; Low is hidden"
        );
    }

    /// Search matches case-insensitively against a guessed field value and
    /// stacks with the confidence filter.
    #[test]
    fn visible_indices_honours_search_and_stacks_with_filter() {
        let mut mgr = MetadataManager::default();
        mgr.rebuild(&graded_library());

        // "bravo" matches candidate 2's guessed title (case-insensitively).
        assert_eq!(mgr.visible_indices("Bravo"), vec![1]);

        // Search + a filter that excludes the matched row yields nothing.
        mgr.conf_filter = ConfFilter::High;
        assert!(
            mgr.visible_indices("bravo").is_empty(),
            "the Med candidate is filtered out even though it matches the search"
        );

        // Filtering never mutated acceptance.
        assert!(!mgr.dirty, "filtering is non-destructive");
    }

    /// `accept_high_confidence` accepts only the High guesses within the given
    /// scope, leaving Med/Low rejected.
    #[test]
    fn accept_high_confidence_accepts_only_high_guesses() {
        let mut mgr = MetadataManager::default();
        mgr.rebuild(&graded_library());
        // Clear the pre-accepted High guess so the effect is unambiguous.
        mgr.accept_none();

        mgr.accept_high_confidence(&[0, 1, 2]);
        assert!(mgr.candidates[0].fields[0].accepted, "High is accepted");
        assert!(!mgr.candidates[1].fields[0].accepted, "Med stays rejected");
        assert!(!mgr.candidates[2].fields[0].accepted, "Low stays rejected");
    }

    /// `toggle_field_kind` flips the guess addressed by its `UiField`, and
    /// `set_candidate_accepted` sets the whole row.
    #[test]
    fn toggle_field_kind_and_set_candidate_accepted() {
        let track = TrackView {
            audio_key: 9,
            title: Some("T".into()),
            artist: Some(Arc::from("A")),
            album: Some(Arc::from("Al")),
            inferred: field_bits::TITLE | field_bits::ARTIST,
            confidence: 0, // both start rejected
            ..Default::default()
        };
        let mut mgr = MetadataManager::default();
        mgr.rebuild(std::slice::from_ref(&track));

        mgr.toggle_field_kind(0, UiField::Artist);
        assert_eq!(
            mgr.guess_for(0, UiField::Artist).map(|g| g.accepted),
            Some(true)
        );
        assert_eq!(
            mgr.guess_for(0, UiField::Title).map(|g| g.accepted),
            Some(false),
            "only the addressed field flipped"
        );
        // An empty cell (no guess for that field) is inert.
        mgr.toggle_field_kind(0, UiField::Album);
        assert!(mgr.guess_for(0, UiField::Album).is_none());

        mgr.set_candidate_accepted(0, true);
        assert!(mgr.candidates[0].fields.iter().all(|f| f.accepted));
        mgr.set_candidate_accepted(0, false);
        assert!(mgr.candidates[0].fields.iter().all(|f| !f.accepted));
    }

    /// `toggle_expanded` is a keyed on/off, and `show`/`hide` drive the modal
    /// flag while resetting the filters on open.
    #[test]
    fn expand_toggle_and_modal_show_hide() {
        let mut mgr = MetadataManager::default();
        assert!(!mgr.is_expanded(5));
        mgr.toggle_expanded(5);
        assert!(mgr.is_expanded(5));
        mgr.toggle_expanded(5);
        assert!(!mgr.is_expanded(5));

        mgr.conf_filter = ConfFilter::High;
        mgr.expanded.insert(9);
        mgr.show(&graded_library());
        assert!(mgr.open, "show opens the modal");
        assert_eq!(mgr.conf_filter, ConfFilter::All, "show resets the filter");
        assert!(mgr.expanded.is_empty(), "show collapses stale expansions");
        assert_eq!(mgr.candidates.len(), 3, "show rebuilt the candidates");

        mgr.hide();
        assert!(!mgr.open, "hide closes the modal");
    }
}
