// The album detail page at /library/albums/:key: a real route (so the
// URL is shareable), with the album cover, metadata, and its track list in
// disc/track order. Each track links to its own detail page. Holders of
// library:manage also get a Delete action that removes the whole album (its
// tracks and owned sidecar files) from disk, after a confirmation.
import { useEffect, useState } from "react";
import { Link, useNavigate, useParams } from "react-router-dom";
import { ApiError, getAlbum, removeAlbum } from "../api";
import { useAuth } from "../auth";
import AlbumCover from "../components/AlbumCover";
import ConfirmDialog from "../components/ConfirmDialog";
import Modal from "../components/Modal";
import { formatDuration } from "../format";
import { useT } from "../i18n";
import type { AlbumDetail } from "../types";

function describe(err: unknown, fallback: string): string {
  return err instanceof ApiError ? err.message : fallback;
}

function TrashIcon() {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.5}
      strokeLinecap="round"
      strokeLinejoin="round"
      className="h-4 w-4"
      aria-hidden="true"
    >
      <path d="M4 7h16M10 11v6M14 11v6M5 7l1 13a1 1 0 0 0 1 1h10a1 1 0 0 0 1-1l1-13M9 7V4a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v3" />
    </svg>
  );
}

function BackLink() {
  const { t } = useT();
  return (
    <Link
      to="/library"
      className="inline-flex items-center gap-1 self-start text-sm text-text-secondary hover:text-fg"
    >
      <svg
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth={1.5}
        strokeLinecap="round"
        strokeLinejoin="round"
        className="h-4 w-4"
        aria-hidden="true"
      >
        <path d="M15 18l-6-6 6-6" />
      </svg>
      {t("library.backToLibrary")}
    </Link>
  );
}

export default function LibraryAlbum() {
  const { t } = useT();
  const { key } = useParams();
  const navigate = useNavigate();
  const { caps } = useAuth();
  const canManage = caps.has("library:manage") || caps.has("*");
  const albumKey = Number(key);
  const [album, setAlbum] = useState<AlbumDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    getAlbum(albumKey)
      .then((a) => live && setAlbum(a))
      .catch((e) => live && setError(describe(e, t("library.browseError"))));
    return () => {
      live = false;
    };
  }, [albumKey, t]);

  async function handleDelete() {
    setDeleting(true);
    setDeleteError(null);
    try {
      await removeAlbum(albumKey);
      navigate("/library"); // the browse list refetches on mount
    } catch (e) {
      setDeleteError(describe(e, t("library.deleteError")));
      setDeleting(false);
    }
  }

  return (
    <div className="flex flex-col gap-6">
      <BackLink />
      {error && (
        <div
          role="alert"
          className="rounded border border-danger/40 bg-danger/10 px-4 py-3 text-sm text-danger"
        >
          {error}
        </div>
      )}
      {album && (
        <>
          <div className="flex flex-col gap-4 sm:flex-row sm:items-end">
            <AlbumCover
              sourceUid={album.source_uid}
              albumUid={album.album_uid}
              hasArt={album.has_art}
              size={512}
              className="w-40 shrink-0 ring-1 ring-border sm:w-48"
            />
            <div className="min-w-0">
              <h1 className="truncate text-2xl font-semibold text-fg">
                {album.title ?? t("library.unknownAlbum")}
              </h1>
              <p className="mt-1 text-sm text-text-secondary">
                {album.album_artist ?? t("library.unknownArtist")}
                {album.year != null ? ` · ${album.year}` : ""}
                {` · ${t("library.nTracks", { count: album.track_count })}`}
              </p>
            </div>
            {canManage && (
              <button
                type="button"
                onClick={() => {
                  setDeleteError(null);
                  setConfirming(true);
                }}
                className="inline-flex items-center gap-1.5 self-start rounded border border-danger/40 px-3 py-1.5 text-sm font-medium text-danger hover:bg-danger/10 sm:ml-auto"
              >
                <TrashIcon />
                {t("library.deleteAlbum")}
              </button>
            )}
          </div>

          <ul className="divide-y divide-border overflow-hidden rounded border border-border bg-card">
            {album.tracks.map((track) => (
              <li key={track.id}>
                <Link
                  to={`/library/tracks/${track.id}`}
                  className="flex items-center gap-3 px-4 py-2.5 text-sm hover:bg-fg/10"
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
                </Link>
              </li>
            ))}
          </ul>
        </>
      )}

      {confirming && album && (
        <Modal
          title={t("library.deleteAlbum")}
          onClose={() => {
            if (!deleting) {
              setConfirming(false);
            }
          }}
        >
          <ConfirmDialog
            danger
            message={t("library.deleteAlbumConfirm", {
              title: album.title ?? t("library.unknownAlbum"),
              count: album.track_count,
            })}
            confirmLabel={t("library.deleteAlbum")}
            pending={deleting}
            error={deleteError}
            onConfirm={handleDelete}
            onCancel={() => setConfirming(false)}
          />
        </Modal>
      )}
    </div>
  );
}
