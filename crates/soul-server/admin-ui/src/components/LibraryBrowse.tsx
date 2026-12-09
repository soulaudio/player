// The Library "Browse" tab: a debounced search over the catalog and an
// all-albums cover grid when the query is empty. Albums and tracks link to real
// routed detail pages (/library/albums/:key and /tracks/:id), so the URL
// changes and is shareable. Read-only; all data from /admin/api/library/*.
import { useCallback, useEffect, useRef, useState } from "react";
import { Link } from "react-router-dom";
import { ApiError, AuthRequiredError, listAlbums, searchLibrary } from "../api";
import { formatDuration } from "../format";
import { useT } from "../i18n";
import type { AlbumSummary, SearchResults, TrackSummary } from "../types";
import AlbumCover from "./AlbumCover";

function describe(err: unknown, fallback: string): string {
  return err instanceof ApiError ? err.message : fallback;
}

function SearchIcon() {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.5}
      strokeLinecap="round"
      className="h-4 w-4 shrink-0 text-text-secondary"
      aria-hidden="true"
    >
      <circle cx="11" cy="11" r="7" />
      <path d="M21 21l-4.3-4.3" />
    </svg>
  );
}

/** A cover tile linking to the album's detail page (the Rune-style grid cell). */
function AlbumCard({ album }: { album: AlbumSummary }) {
  const { t } = useT();
  return (
    <Link
      to={`/library/albums/${album.album_key}`}
      className="group flex flex-col gap-2"
    >
      <AlbumCover
        sourceUid={album.source_uid}
        albumUid={album.album_uid}
        hasArt={album.has_art}
        className="ring-1 ring-border transition group-hover:ring-primary/50"
      />
      <div className="min-w-0 px-0.5">
        <p className="truncate text-sm font-medium text-fg group-hover:text-primary">
          {album.title ?? t("library.unknownAlbum")}
        </p>
        <p className="truncate text-xs text-text-secondary">
          {album.album_artist ?? t("library.unknownArtist")}
          {album.year != null ? ` · ${album.year}` : ""}
        </p>
      </div>
    </Link>
  );
}

/** A track row linking to the track's detail page. */
function TrackRow({ track }: { track: TrackSummary }) {
  const { t } = useT();
  return (
    <Link
      to={`/library/tracks/${track.id}`}
      className="flex w-full items-center gap-3 px-3 py-2 hover:bg-fg/10"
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
    </Link>
  );
}

const GRID =
  "grid grid-cols-2 gap-x-4 gap-y-5 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6";

export default function LibraryBrowse() {
  const { t } = useT();
  const [query, setQuery] = useState("");
  const [albums, setAlbums] = useState<AlbumSummary[] | null>(null);
  const [results, setResults] = useState<SearchResults | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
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
        <div className={GRID}>
          {albums.map((album) => (
            <AlbumCard key={album.album_key} album={album} />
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
              <div className={GRID}>
                {results.albums.map((album) => (
                  <AlbumCard key={album.album_key} album={album} />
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
                  <TrackRow key={track.id} track={track} />
                ))}
              </div>
            </section>
          )}
        </div>
      )}
    </div>
  );
}
