// The Library "Browse" tab: a debounced search over the catalog, an all-albums
// grid when the query is empty, and click-through inspect modals for an album
// (cover-free: metadata + its track list) or a single track (full metadata,
// resolved path, and file size). All data comes from the read-only
// /admin/api/library/* endpoints; nothing here mutates the library.
import { useCallback, useEffect, useRef, useState } from "react";
import {
  ApiError,
  AuthRequiredError,
  getAlbum,
  getTrack,
  listAlbums,
  searchLibrary,
} from "../api";
import { formatBytes, formatDuration } from "../format";
import { useT } from "../i18n";
import type {
  AlbumDetail,
  AlbumSummary,
  SearchResults,
  TrackDetail,
  TrackSummary,
} from "../types";
import Modal from "./Modal";

type Selection =
  | { kind: "album"; key: number }
  | { kind: "track"; id: number }
  | null;

function SearchIcon() {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.5}
      strokeLinecap="round"
      className="h-4 w-4 text-text-secondary"
      aria-hidden="true"
    >
      <circle cx="11" cy="11" r="7" />
      <path d="M21 21l-4.3-4.3" />
    </svg>
  );
}

/** An album card: title, album-artist, year, and track count. */
function AlbumCard({
  album,
  onOpen,
}: {
  album: AlbumSummary;
  onOpen: () => void;
}) {
  const { t } = useT();
  return (
    <button
      type="button"
      onClick={onOpen}
      className="flex flex-col gap-0.5 rounded border border-border bg-card p-3 text-left hover:bg-fg/5"
    >
      <span className="truncate text-sm font-medium text-fg">
        {album.title ?? t("library.unknownAlbum")}
      </span>
      <span className="truncate text-xs text-text-secondary">
        {album.album_artist ?? t("library.unknownArtist")}
        {album.year != null ? ` · ${album.year}` : ""}
      </span>
      <span className="mt-1 text-[11px] text-text-secondary">
        {t("library.nTracks", { count: album.track_count })}
      </span>
    </button>
  );
}

/** A track row: title, artist, and duration. */
function TrackRow({
  track,
  onOpen,
}: {
  track: TrackSummary;
  onOpen: () => void;
}) {
  const { t } = useT();
  return (
    <button
      type="button"
      onClick={onOpen}
      className="flex w-full items-center gap-3 rounded px-3 py-2 text-left hover:bg-fg/10"
    >
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm text-fg">
          {track.title ?? t("library.unknownTitle")}
        </span>
        <span className="block truncate text-xs text-text-secondary">
          {track.artist ?? t("library.unknownArtist")}
        </span>
      </span>
      {track.format && (
        <span className="shrink-0 rounded-sm bg-muted px-1.5 py-0.5 font-mono text-[10px] text-text-secondary">
          {track.format}
        </span>
      )}
      <span className="shrink-0 font-mono text-xs tabular-nums text-text-secondary">
        {formatDuration(track.duration_secs)}
      </span>
    </button>
  );
}

function DetailRow({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex gap-3 py-1.5">
      <span className="w-28 shrink-0 text-xs font-medium uppercase tracking-[0.08em] text-text-secondary">
        {label}
      </span>
      <span className="min-w-0 break-words text-sm text-fg">{value}</span>
    </div>
  );
}

/** Album inspect modal: metadata plus the track list in disc/track order. */
function AlbumModal({ albumKey, onClose }: { albumKey: number; onClose: () => void }) {
  const { t } = useT();
  const [album, setAlbum] = useState<AlbumDetail | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    getAlbum(albumKey)
      .then((a) => live && setAlbum(a))
      .catch((e) => live && setError(describe(e, t("library.browseError"))));
    return () => {
      live = false;
    };
  }, [albumKey, t]);

  return (
    <Modal
      title={album?.title ?? t("library.unknownAlbum")}
      onClose={onClose}
    >
      {error && <p className="text-sm text-danger">{error}</p>}
      {album && (
        <div className="flex flex-col gap-3">
          <p className="text-sm text-text-secondary">
            {album.album_artist ?? t("library.unknownArtist")}
            {album.year != null ? ` · ${album.year}` : ""}
            {` · ${t("library.nTracks", { count: album.track_count })}`}
          </p>
          <ul className="divide-y divide-border rounded border border-border">
            {album.tracks.map((track) => (
              <li
                key={track.id}
                className="flex items-center gap-3 px-3 py-2 text-sm"
              >
                <span className="w-8 shrink-0 text-right font-mono text-xs text-text-secondary">
                  {track.track_no || "-"}
                </span>
                <span className="min-w-0 flex-1 truncate text-fg">
                  {track.title ?? t("library.unknownTitle")}
                </span>
                <span className="shrink-0 font-mono text-xs tabular-nums text-text-secondary">
                  {formatDuration(track.duration_secs)}
                </span>
              </li>
            ))}
          </ul>
        </div>
      )}
    </Modal>
  );
}

/** Track inspect modal: the full metadata, resolved path, and file size. */
function TrackModal({ id, onClose }: { id: number; onClose: () => void }) {
  const { t } = useT();
  const [track, setTrack] = useState<TrackDetail | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    getTrack(id)
      .then((tr) => live && setTrack(tr))
      .catch((e) => live && setError(describe(e, t("library.browseError"))));
    return () => {
      live = false;
    };
  }, [id, t]);

  const dash = "-";
  return (
    <Modal title={track?.title ?? t("library.unknownTitle")} onClose={onClose}>
      {error && <p className="text-sm text-danger">{error}</p>}
      {track && (
        <div className="flex flex-col divide-y divide-border">
          <DetailRow label={t("library.detailArtist")} value={track.artist ?? dash} />
          <DetailRow label={t("library.detailAlbum")} value={track.album ?? dash} />
          <DetailRow
            label={t("library.detailAlbumArtist")}
            value={track.album_artist ?? dash}
          />
          <DetailRow label={t("library.detailGenre")} value={track.genre ?? dash} />
          <DetailRow
            label={t("library.detailYear")}
            value={track.year != null ? String(track.year) : dash}
          />
          <DetailRow
            label={t("library.detailTrackNo")}
            value={track.track_no ? String(track.track_no) : dash}
          />
          <DetailRow
            label={t("library.detailDisc")}
            value={`${track.disc_no || 1} / ${track.disc_count || 1}`}
          />
          <DetailRow
            label={t("library.detailDuration")}
            value={formatDuration(track.duration_secs)}
          />
          <DetailRow label={t("library.detailFormat")} value={track.format ?? dash} />
          <DetailRow
            label={t("library.detailSize")}
            value={track.file_size != null ? formatBytes(track.file_size) : dash}
          />
          <div className="flex flex-col gap-1 py-1.5">
            <span className="text-xs font-medium uppercase tracking-[0.08em] text-text-secondary">
              {t("library.detailPath")}
            </span>
            <span className="break-all font-mono text-xs text-text-secondary">
              {track.path ?? dash}
            </span>
          </div>
        </div>
      )}
    </Modal>
  );
}

function describe(err: unknown, fallback: string): string {
  return err instanceof ApiError ? err.message : fallback;
}

export default function LibraryBrowse() {
  const { t } = useT();
  const [query, setQuery] = useState("");
  const [albums, setAlbums] = useState<AlbumSummary[] | null>(null);
  const [results, setResults] = useState<SearchResults | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selection, setSelection] = useState<Selection>(null);
  const debounce = useRef<number | null>(null);

  const loadAlbums = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      setAlbums(await listAlbums(200, 0));
    } catch (err) {
      if (err instanceof AuthRequiredError) {
        return;
      }
      setError(describe(err, t("library.browseError")));
    } finally {
      setLoading(false);
    }
  }, [t]);

  useEffect(() => {
    loadAlbums();
  }, [loadAlbums]);

  useEffect(() => {
    const term = query.trim();
    if (debounce.current != null) {
      window.clearTimeout(debounce.current);
    }
    if (term === "") {
      setResults(null);
      return;
    }
    debounce.current = window.setTimeout(() => {
      searchLibrary(term, 50)
        .then(setResults)
        .catch((err) => {
          if (!(err instanceof AuthRequiredError)) {
            setError(describe(err, t("library.browseError")));
          }
        });
    }, 250);
    return () => {
      if (debounce.current != null) {
        window.clearTimeout(debounce.current);
      }
    };
  }, [query, t]);

  const searching = query.trim() !== "";

  return (
    <div className="flex flex-col gap-4">
      <label className="flex items-center gap-2 rounded border border-border bg-bg px-3 py-2">
        <SearchIcon />
        <input
          type="search"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder={t("library.searchPlaceholder")}
          className="min-w-0 flex-1 bg-transparent text-sm text-fg outline-none placeholder:text-text-secondary"
        />
      </label>

      {error && (
        <div
          role="alert"
          className="rounded border border-danger/40 bg-danger/10 px-4 py-3 text-sm text-danger"
        >
          {error}
        </div>
      )}

      {loading && !searching && (
        <p className="text-sm text-text-secondary">{t("library.browseLoading")}</p>
      )}

      {!searching && albums && (
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
          {albums.map((album) => (
            <AlbumCard
              key={album.album_key}
              album={album}
              onOpen={() => setSelection({ kind: "album", key: album.album_key })}
            />
          ))}
        </div>
      )}

      {searching && results && (
        <div className="flex flex-col gap-5">
          {results.albums.length === 0 &&
            results.tracks.length === 0 &&
            results.artists.length === 0 && (
              <p className="text-sm text-text-secondary">
                {t("library.noResults")}
              </p>
            )}

          {results.artists.length > 0 && (
            <section className="flex flex-col gap-2">
              <h3 className="text-xs font-semibold uppercase tracking-[0.12em] text-text-secondary">
                {t("library.sectionArtists")}
              </h3>
              <div className="flex flex-wrap gap-2">
                {results.artists.map((artist) => (
                  <span
                    key={artist.name}
                    className="rounded-sm border border-border bg-muted px-2.5 py-1 text-xs text-fg"
                  >
                    {artist.name}
                  </span>
                ))}
              </div>
            </section>
          )}

          {results.albums.length > 0 && (
            <section className="flex flex-col gap-2">
              <h3 className="text-xs font-semibold uppercase tracking-[0.12em] text-text-secondary">
                {t("library.sectionAlbums")}
              </h3>
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
                {results.albums.map((album) => (
                  <AlbumCard
                    key={album.album_key}
                    album={album}
                    onOpen={() =>
                      setSelection({ kind: "album", key: album.album_key })
                    }
                  />
                ))}
              </div>
            </section>
          )}

          {results.tracks.length > 0 && (
            <section className="flex flex-col gap-2">
              <h3 className="text-xs font-semibold uppercase tracking-[0.12em] text-text-secondary">
                {t("library.sectionTracks")}
              </h3>
              <div className="overflow-hidden rounded border border-border bg-card">
                {results.tracks.map((track) => (
                  <TrackRow
                    key={track.id}
                    track={track}
                    onOpen={() => setSelection({ kind: "track", id: track.id })}
                  />
                ))}
              </div>
            </section>
          )}
        </div>
      )}

      {selection?.kind === "album" && (
        <AlbumModal albumKey={selection.key} onClose={() => setSelection(null)} />
      )}
      {selection?.kind === "track" && (
        <TrackModal id={selection.id} onClose={() => setSelection(null)} />
      )}
    </div>
  );
}
