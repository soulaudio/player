// The track detail page at /library/tracks/:id: a real route (shareable
// URL) showing the album cover plus the full metadata, the resolved file path,
// and size.
import { useEffect, useState } from "react";
import { Link, useNavigate, useParams } from "react-router-dom";
import { ApiError, getTrack, removeTrack } from "../api";
import { useAuth } from "../auth";
import AlbumCover from "../components/AlbumCover";
import ConfirmDialog from "../components/ConfirmDialog";
import Modal from "../components/Modal";
import { formatBytes, formatDuration } from "../format";
import { useT } from "../i18n";
import type { TrackDetail } from "../types";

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

function DetailRow({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex gap-3 py-2">
      <span className="w-28 shrink-0 text-xs font-medium uppercase tracking-[0.08em] text-text-secondary">
        {label}
      </span>
      <span className="min-w-0 break-words text-sm text-fg">{value}</span>
    </div>
  );
}

export default function LibraryTrack() {
  const { t } = useT();
  const { id } = useParams();
  const navigate = useNavigate();
  const { caps } = useAuth();
  const canManage = caps.has("library:manage") || caps.has("*");
  const trackId = Number(id);
  const [track, setTrack] = useState<TrackDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    getTrack(trackId)
      .then((tr) => live && setTrack(tr))
      .catch((e) => live && setError(describe(e, t("library.browseError"))));
    return () => {
      live = false;
    };
  }, [trackId, t]);

  async function handleDelete() {
    setDeleting(true);
    setDeleteError(null);
    try {
      await removeTrack(trackId);
      navigate("/library");
    } catch (e) {
      setDeleteError(describe(e, t("library.deleteError")));
      setDeleting(false);
    }
  }

  const dash = "-";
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
      {track && (
        <div className="flex flex-col gap-5">
          <div className="flex items-start gap-4">
            <AlbumCover
              sourceUid={track.source_uid}
              albumUid={track.album_uid}
              hasArt={track.source_uid != null && track.album_uid != null}
              className="w-28 shrink-0 ring-1 ring-border"
            />
            <div className="min-w-0">
              <h1 className="truncate text-xl font-semibold text-fg">
                {track.title ?? t("library.unknownTitle")}
              </h1>
              <p className="mt-1 truncate text-sm text-text-secondary">
                {track.artist ?? dash}
              </p>
            </div>
            {canManage && (
              <button
                type="button"
                onClick={() => {
                  setDeleteError(null);
                  setConfirming(true);
                }}
                className="ml-auto inline-flex shrink-0 items-center gap-1.5 self-start rounded border border-danger/40 px-3 py-1.5 text-sm font-medium text-danger hover:bg-danger/10"
              >
                <TrashIcon />
                {t("library.deleteTrack")}
              </button>
            )}
          </div>

          <div className="flex flex-col divide-y divide-border rounded border border-border bg-card px-4">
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
            <div className="flex flex-col gap-1 py-2">
              <span className="text-xs font-medium uppercase tracking-[0.08em] text-text-secondary">
                {t("library.detailPath")}
              </span>
              <span className="break-all font-mono text-xs text-text-secondary">
                {track.path ?? dash}
              </span>
            </div>
          </div>
        </div>
      )}

      {confirming && track && (
        <Modal
          title={t("library.deleteTrack")}
          onClose={() => {
            if (!deleting) {
              setConfirming(false);
            }
          }}
        >
          <ConfirmDialog
            danger
            message={t("library.deleteTrackConfirm", {
              title: track.title ?? t("library.unknownTitle"),
            })}
            confirmLabel={t("library.deleteTrack")}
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
