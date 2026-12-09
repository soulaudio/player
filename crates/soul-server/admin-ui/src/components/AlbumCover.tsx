// An album cover tile. The cover endpoint is bearer-authed, so an `<img src>`
// cannot carry the token; this fetches the JPEG blob, turns it into an object
// URL, and revokes it on unmount. Falls back to a themed placeholder when the
// album has no art or sits on an ephemeral source.
//
// Mounted inside a virtualized grid, a tile unmounts the moment it scrolls out
// of view, so the fetch is aborted on cleanup: a fast scroll through a large
// library then cancels the covers it flew past instead of leaving them queued
// ahead of the ones the user actually landed on (and it frees the server's
// bounded decode permit for those visible covers).
import { useEffect, useState } from "react";
import { fetchCover } from "../api";

function PlaceholderIcon() {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.25}
      strokeLinecap="round"
      strokeLinejoin="round"
      className="h-1/3 w-1/3 text-text-secondary/50"
      aria-hidden="true"
    >
      <circle cx="12" cy="12" r="8.5" />
      <circle cx="12" cy="12" r="2" />
    </svg>
  );
}

export default function AlbumCover({
  sourceUid,
  albumUid,
  hasArt,
  size = 256,
  className,
}: {
  sourceUid: string | null;
  albumUid: number | null;
  hasArt: boolean;
  size?: number;
  className?: string;
}) {
  const [url, setUrl] = useState<string | null>(null);

  useEffect(() => {
    setUrl(null);
    if (!hasArt || sourceUid == null || albumUid == null) {
      return;
    }
    let live = true;
    let objectUrl: string | null = null;
    const controller = new AbortController();
    fetchCover(sourceUid, albumUid, size, controller.signal)
      .then((blob) => {
        if (!live || !blob) {
          return;
        }
        objectUrl = URL.createObjectURL(blob);
        setUrl(objectUrl);
      })
      .catch(() => {
        // A network/auth failure (or this tile scrolling out mid-fetch, which
        // aborts the request) just leaves the placeholder.
      });
    return () => {
      live = false;
      controller.abort();
      if (objectUrl) {
        URL.revokeObjectURL(objectUrl);
      }
    };
  }, [sourceUid, albumUid, hasArt, size]);

  return (
    <div
      className={`flex aspect-square items-center justify-center overflow-hidden rounded bg-muted ${
        className ?? ""
      }`}
    >
      {url ? (
        <img src={url} alt="" className="h-full w-full object-cover" />
      ) : (
        <PlaceholderIcon />
      )}
    </div>
  );
}
