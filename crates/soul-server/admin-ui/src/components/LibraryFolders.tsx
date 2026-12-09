// The Library "Folders" tab: a lazy tree of the managed roots' real filesystem
// (one /admin/api/library/folders level per expand), with drag-and-drop upload
// onto any folder node. Dropping audio files onto a folder uploads them there
// via the existing upload endpoint, passing the folder's path (relative to its
// managed root) as `subpath`. Read + the one existing write path; no deletes.
import {
  useCallback,
  useEffect,
  useState,
  type DragEvent as ReactDragEvent,
} from "react";
import { ApiError, AuthRequiredError, listFolders, uploadFile } from "../api";
import { useT } from "../i18n";
import type { FolderEntry } from "../types";

function describe(err: unknown, fallback: string): string {
  return err instanceof ApiError ? err.message : fallback;
}

function Chevron({ open }: { open: boolean }) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.5}
      strokeLinecap="round"
      className={`h-3.5 w-3.5 shrink-0 text-text-secondary transition-transform ${
        open ? "rotate-90" : ""
      }`}
      aria-hidden="true"
    >
      <path d="M9 6l6 6-6 6" />
    </svg>
  );
}

function FolderIcon() {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.5}
      strokeLinecap="round"
      strokeLinejoin="round"
      className="h-4 w-4 shrink-0 text-text-secondary"
      aria-hidden="true"
    >
      <path d="M3.5 7A1.5 1.5 0 0 1 5 5.5h3.4a1.5 1.5 0 0 1 1 .4l1.1 1.1a1.5 1.5 0 0 0 1.1.5H19A1.5 1.5 0 0 1 20.5 9v8A1.5 1.5 0 0 1 19 18.5H5A1.5 1.5 0 0 1 3.5 17Z" />
    </svg>
  );
}

function FileIcon({ audio }: { audio: boolean }) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.5}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={`h-4 w-4 shrink-0 ${audio ? "text-accent" : "text-text-secondary"}`}
      aria-hidden="true"
    >
      {audio ? (
        <>
          <path d="M9 18V6l10-2v12" />
          <circle cx="7" cy="18" r="2" />
          <circle cx="17" cy="16" r="2" />
        </>
      ) : (
        <path d="M7 3h7l5 5v13H7zM14 3v5h5" />
      )}
    </svg>
  );
}

function FolderNode({
  entry,
  root,
  subpath,
  depth,
}: {
  entry: FolderEntry;
  root: string;
  subpath: string;
  depth: number;
}) {
  const { t } = useT();
  const [expanded, setExpanded] = useState(false);
  const [children, setChildren] = useState<FolderEntry[] | null>(null);
  const [loading, setLoading] = useState(false);
  const [dragOver, setDragOver] = useState(false);
  const [uploading, setUploading] = useState(0);
  const [error, setError] = useState<string | null>(null);

  const isDir = entry.kind === "dir";
  const indent = depth * 16 + 8;

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      setChildren(await listFolders(entry.path));
    } catch (err) {
      if (!(err instanceof AuthRequiredError)) {
        setError(describe(err, t("library.browseError")));
      }
    } finally {
      setLoading(false);
    }
  }, [entry.path, t]);

  function toggle() {
    if (!isDir) {
      return;
    }
    const next = !expanded;
    setExpanded(next);
    if (next && children == null) {
      void load();
    }
  }

  async function handleDrop(event: ReactDragEvent) {
    event.preventDefault();
    event.stopPropagation();
    setDragOver(false);
    if (!isDir) {
      return;
    }
    const files = Array.from(event.dataTransfer?.files ?? []);
    if (files.length === 0) {
      return;
    }
    setUploading(files.length);
    setError(null);
    for (const file of files) {
      try {
        await uploadFile(file, root, () => {}, subpath || undefined);
      } catch (err) {
        setError(describe(err, t("library.uploadFailed")));
      }
      setUploading((n) => n - 1);
    }
    setExpanded(true);
    void load();
  }

  return (
    <div>
      <div
        onDragOver={
          isDir
            ? (event) => {
                event.preventDefault();
                setDragOver(true);
              }
            : undefined
        }
        onDragLeave={isDir ? () => setDragOver(false) : undefined}
        onDrop={isDir ? handleDrop : undefined}
        style={{ paddingLeft: `${indent}px` }}
        className={`flex items-center gap-1.5 rounded py-1 pr-2 ${
          dragOver ? "bg-accent/15 ring-1 ring-accent" : "hover:bg-fg/5"
        }`}
      >
        <button
          type="button"
          onClick={toggle}
          className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
        >
          {isDir ? <Chevron open={expanded} /> : <span className="w-3.5 shrink-0" />}
          {isDir ? <FolderIcon /> : <FileIcon audio={entry.is_audio} />}
          <span
            className={`truncate text-sm ${
              isDir || entry.is_audio ? "text-fg" : "text-text-secondary"
            }`}
          >
            {entry.name}
          </span>
        </button>
        {uploading > 0 && (
          <span className="shrink-0 text-[11px] text-accent">
            {t("library.uploadingN", { count: uploading })}
          </span>
        )}
      </div>

      {error && (
        <p
          className="py-1 pr-2 text-xs text-danger"
          style={{ paddingLeft: `${indent + 20}px` }}
        >
          {error}
        </p>
      )}

      {expanded && (
        <div>
          {loading && (
            <p
              className="py-1 text-xs text-text-secondary"
              style={{ paddingLeft: `${indent + 20}px` }}
            >
              {t("library.foldersLoading")}
            </p>
          )}
          {children?.map((child) => (
            <FolderNode
              key={child.path}
              entry={child}
              root={root}
              subpath={subpath ? `${subpath}/${child.name}` : child.name}
              depth={depth + 1}
            />
          ))}
          {children && children.length === 0 && (
            <p
              className="py-1 text-xs text-text-secondary"
              style={{ paddingLeft: `${indent + 20}px` }}
            >
              {t("library.folderEmpty")}
            </p>
          )}
        </div>
      )}
    </div>
  );
}

export default function LibraryFolders() {
  const { t } = useT();
  const [roots, setRoots] = useState<FolderEntry[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    listFolders()
      .then((entries) => live && setRoots(entries))
      .catch((err) => {
        if (live && !(err instanceof AuthRequiredError)) {
          setError(describe(err, t("library.browseError")));
        }
      })
      .finally(() => live && setLoading(false));
    return () => {
      live = false;
    };
  }, [t]);

  return (
    <div className="flex h-full flex-col gap-3">
      <p className="shrink-0 text-sm text-text-secondary">
        {t("library.dropHint")}
      </p>
      {error && (
        <div
          role="alert"
          className="rounded border border-danger/40 bg-danger/10 px-4 py-3 text-sm text-danger"
        >
          {error}
        </div>
      )}
      {loading && (
        <p className="text-sm text-text-secondary">{t("library.foldersLoading")}</p>
      )}
      {roots && (
        <div className="min-h-0 flex-1 overflow-y-auto rounded border border-border bg-card p-1">
          {roots.map((root) => (
            <FolderNode
              key={root.path}
              entry={root}
              root={root.path}
              subpath=""
              depth={0}
            />
          ))}
        </div>
      )}
    </div>
  );
}
