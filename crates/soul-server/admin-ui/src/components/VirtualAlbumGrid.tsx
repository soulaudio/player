// A windowed album cover grid. Only the rows currently in its scroll viewport
// (plus a small overscan) are mounted, so a library with thousands of albums
// renders a constant handful of cards, and since AlbumCover fetches one cover
// per mounted card, the cover-fetch load is bounded to what is on screen. The
// column count tracks the container width. Cards link to the album detail page.
import {
  type ReactNode,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { Link } from "react-router-dom";
import { useT } from "../i18n";
import type { AlbumSummary } from "../types";
import AlbumCover from "./AlbumCover";

const MIN_COL = 150; // smallest cover width before another column is added, px
const GAP = 16; // grid gap, px
const LABEL_H = 46; // the title + artist block under each cover, px
const OVERSCAN = 2; // extra rows rendered above and below the viewport

export default function VirtualAlbumGrid({
  albums,
}: {
  albums: AlbumSummary[];
}) {
  const { t } = useT();
  const scrollRef = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  const [height, setHeight] = useState(0);
  const [scrollTop, setScrollTop] = useState(0);

  // Measure the scroll container (width -> columns, height -> visible rows).
  // useLayoutEffect so the first paint already has the real column count.
  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el) {
      return;
    }
    const measure = () => {
      setWidth(el.clientWidth);
      setHeight(el.clientHeight);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const cols = Math.max(1, Math.floor((width + GAP) / (MIN_COL + GAP)));
  const colWidth = width > 0 ? (width - (cols - 1) * GAP) / cols : 0;
  const rowHeight = colWidth + LABEL_H + GAP;
  const rows = Math.ceil(albums.length / cols);
  const totalHeight = rows * rowHeight;

  const firstRow = Math.max(0, Math.floor(scrollTop / rowHeight) - OVERSCAN);
  const lastRow = Math.min(
    rows,
    Math.ceil((scrollTop + height) / rowHeight) + OVERSCAN,
  );

  const cards: ReactNode[] = [];
  if (width > 0) {
    for (let row = firstRow; row < lastRow; row += 1) {
      for (let col = 0; col < cols; col += 1) {
        const index = row * cols + col;
        if (index >= albums.length) {
          break;
        }
        const album = albums[index];
        cards.push(
          <Link
            key={album.album_key}
            to={`/library/albums/${album.album_key}`}
            className="group absolute flex flex-col gap-2"
            style={{
              top: row * rowHeight,
              left: col * (colWidth + GAP),
              width: colWidth,
            }}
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
          </Link>,
        );
      }
    }
  }

  return (
    <div
      ref={scrollRef}
      onScroll={(event) => setScrollTop(event.currentTarget.scrollTop)}
      className="min-h-0 flex-1 overflow-y-auto"
    >
      <div style={{ position: "relative", height: totalHeight }}>{cards}</div>
    </div>
  );
}
