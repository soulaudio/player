// The library:upload section: a drag-and-drop (and click-to-pick) zone for
// audio files AND the companions a track needs (cover art, .lrc lyrics, .cue
// sheets), with a per-file progress row driven by api.ts's uploadFile. A whole
// folder can be dropped (or picked): directories are walked recursively and each
// file keeps its path relative to the drop as the upload subpath, so the album
// layout is recreated under the target root. Uploads defer the server's
// per-file rescan (rescan=false) and the zone issues ONE rescan when the batch
// drains, so dropping a 100-track album scans the library once, not a hundred
// times.
//
// When the caller also holds library:manage, Library passes down the roots list
// it already fetched so a target root can be chosen; otherwise the select is
// omitted and the server defaults to its first configured root. The server
// remains the authority on path/extension/size validation; this component only
// adds a soft, non-blocking note for files over 2 GiB (the server rejects those
// with a 413 regardless) and skips obviously-unsupported files client-side so a
// dropped folder's stray files do not each become an error row.
import {
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
  type ChangeEvent,
  type DragEvent,
} from "react";
import { ApiError, AuthRequiredError, rescanLibrary, uploadFile } from "../api";
import { formatBytes } from "../format";
import { translate, useT } from "../i18n";

const TWO_GIB = 2 * 1024 * 1024 * 1024;
const MAX_CONCURRENT_UPLOADS = 2;

/// Extensions the server accepts for upload (audio plus companion art/lyrics/
/// cue). Kept in sync with `is_uploadable_ext` in
/// `crates/soul-audio-server/src/command/library.rs`; used only to skip clearly
/// unsupported files when a folder is dropped, so the server stays the real
/// authority.
const UPLOADABLE_EXTS = new Set([
  "flac",
  "mp3",
  "wav",
  "ogg",
  "opus",
  "m4a",
  "aac",
  "aiff",
  "aif",
  "wv",
  "ape",
  "alac",
  "dsf",
  "dff",
  "jpg",
  "jpeg",
  "png",
  "webp",
  "gif",
  "bmp",
  "jxl",
  "tiff",
  "tif",
  "pdf",
  "lrc",
  "cue",
]);

function isUploadable(name: string): boolean {
  const dot = name.lastIndexOf(".");
  return dot > 0 && UPLOADABLE_EXTS.has(name.slice(dot + 1).toLowerCase());
}

/** A file queued for upload, with the folder-relative subpath to recreate. */
interface PendingFile {
  file: File;
  subpath?: string;
}

type UploadStatus = "queued" | "uploading" | "done" | "error";

interface UploadItem {
  id: string;
  file: File;
  status: UploadStatus;
  progress: number;
  oversized: boolean;
  /**
   * The target root in effect when this file was dropped/picked, captured
   * at enqueue time so later changes to the target-root select (while this
   * item is still queued behind MAX_CONCURRENT_UPLOADS) cannot redirect it.
   */
  root?: string;
  /** The folder-relative subfolder to place this file under (folder uploads). */
  subpath?: string;
  path?: string;
  indexVersion?: number | null;
  error?: string;
}

/** The post-batch rescan state, shown as one line under the upload rows. */
type RescanState =
  | { kind: "idle" }
  | { kind: "running" }
  | { kind: "done"; version: number }
  | { kind: "error"; message: string };

function describeUploadError(err: unknown): string {
  if (err instanceof ApiError) {
    return err.message;
  }
  if (err instanceof AuthRequiredError) {
    return translate("library.uploadErrorAuth");
  }
  if (err instanceof Error && err.message) {
    return err.message;
  }
  return translate("library.uploadErrorGeneric");
}

let uploadSequence = 0;

function nextId(): string {
  uploadSequence += 1;
  return `upload-${uploadSequence}`;
}

/** The parent directory of a `/`-rooted or relative path, as an upload subpath. */
function subpathOf(relative: string): string | undefined {
  const trimmed = relative.replace(/^\/+/, "");
  const slash = trimmed.lastIndexOf("/");
  return slash > 0 ? trimmed.slice(0, slash) : undefined;
}

/** Resolve a `FileSystemFileEntry` to its `File`. */
function entryToFile(entry: FileSystemFileEntry): Promise<File> {
  return new Promise((resolve, reject) => entry.file(resolve, reject));
}

/** Drain a directory reader fully (`readEntries` returns one batch per call). */
function readAllEntries(
  reader: FileSystemDirectoryReader,
): Promise<FileSystemEntry[]> {
  return new Promise((resolve, reject) => {
    const all: FileSystemEntry[] = [];
    const next = () =>
      reader.readEntries((batch) => {
        if (batch.length === 0) {
          resolve(all);
          return;
        }
        all.push(...batch);
        next();
      }, reject);
    next();
  });
}

/** Recursively collect the uploadable files under a dropped entry. */
async function walkEntry(entry: FileSystemEntry): Promise<PendingFile[]> {
  if (entry.isFile) {
    const file = await entryToFile(entry as FileSystemFileEntry);
    if (!isUploadable(file.name)) {
      return [];
    }
    return [{ file, subpath: subpathOf(entry.fullPath) }];
  }
  if (entry.isDirectory) {
    const children = await readAllEntries(
      (entry as FileSystemDirectoryEntry).createReader(),
    );
    const nested = await Promise.all(children.map(walkEntry));
    return nested.flat();
  }
  return [];
}

/**
 * Collect the uploadable files from a drop. Prefers the `webkitGetAsEntry`
 * tree (so dropped folders are walked and their layout preserved as subpaths),
 * and falls back to the flat `files` list on browsers without entry support.
 */
async function pendingFromDrop(dt: DataTransfer): Promise<PendingFile[]> {
  const items = dt.items;
  const entries =
    items && items.length > 0
      ? Array.from(items, (item) =>
          item.webkitGetAsEntry ? item.webkitGetAsEntry() : null,
        ).filter((entry): entry is FileSystemEntry => entry != null)
      : [];
  if (entries.length > 0) {
    const collected = await Promise.all(entries.map(walkEntry));
    return collected.flat();
  }
  return Array.from(dt.files ?? [])
    .filter((file) => isUploadable(file.name))
    .map((file) => ({ file }));
}

function UploadIcon({ active }: { active: boolean }) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.5}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={`h-8 w-8 shrink-0 transition-colors ${active ? "text-accent" : "text-text-secondary"}`}
      aria-hidden="true"
    >
      <path d="M12 16V5m0 0-4 4m4-4 4 4" />
      <path d="M5.5 16.5A3.5 3.5 0 0 1 6 9.56a5 5 0 0 1 9.78-1.49A4.5 4.5 0 0 1 18.5 16.5" />
    </svg>
  );
}

/** One queued/uploading/finished file, with its progress bar or terminal state. */
function UploadRow({ item }: { item: UploadItem }) {
  const { t } = useT();
  const pct = Math.round(item.progress * 100);
  const showBar = item.status === "queued" || item.status === "uploading";
  const label = item.subpath ? `${item.subpath}/${item.file.name}` : item.file.name;

  return (
    <li className="flex flex-col gap-2 px-5 py-3">
      <div className="flex items-center justify-between gap-3">
        <span className="min-w-0 flex-1 truncate text-sm text-fg" title={label}>
          {label}
        </span>
        <span className="shrink-0 text-xs text-text-secondary">
          {formatBytes(item.file.size)}
        </span>
      </div>

      {item.oversized && item.status !== "error" && (
        <p className="text-xs text-warning">
          {t("library.uploadOversized")}
        </p>
      )}

      {showBar && (
        <div
          role="progressbar"
          aria-valuenow={pct}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-label={t("library.uploadingAria", { name: label })}
          className="h-1.5 w-full overflow-hidden rounded-full bg-muted"
        >
          <div
            className={`h-full rounded-full bg-accent transition-[width] duration-300 ${
              item.status === "uploading" ? "animate-pulse" : ""
            }`}
            style={{ width: `${Math.max(pct, item.status === "uploading" ? 4 : 0)}%` }}
          />
        </div>
      )}

      {item.status === "done" && (
        <p className="text-sm text-online">
          {t("library.uploadedTo")}{" "}
          <span className="font-mono">{item.path?.replace(/\\/g, "/")}</span>
        </p>
      )}

      {item.status === "error" && (
        <p role="alert" className="text-sm text-danger">
          {item.error}
        </p>
      )}
    </li>
  );
}

interface UploadDropzoneProps {
  /**
   * The managed roots list, when the caller also holds library:manage
   * (Library lifts this from its RootsSection). Null or an empty list
   * omits the target-root select entirely and leaves the server to
   * default to its first configured root.
   */
  roots?: string[] | null;
}

export default function UploadDropzone({ roots }: UploadDropzoneProps) {
  const { t } = useT();
  const [items, setItems] = useState<UploadItem[]>([]);
  const [dragging, setDragging] = useState(false);
  const [targetRoot, setTargetRoot] = useState("");
  const [rescan, setRescan] = useState<RescanState>({ kind: "idle" });
  const inputId = useId();
  const folderInputRef = useRef<HTMLInputElement>(null);
  const dragCounterRef = useRef(0);
  const pendingRef = useRef<UploadItem[]>([]);
  const activeCountRef = useRef(0);
  // Whether any file in the current batch uploaded successfully, so the
  // post-batch rescan only runs when there is something new to index.
  const batchSucceededRef = useRef(false);

  const showRootSelect = !!roots && roots.length > 0;

  // The folder picker needs the non-standard `webkitdirectory` attribute, which
  // React does not type; set it on the DOM node directly so a click opens a
  // directory chooser rather than a file chooser.
  useEffect(() => {
    if (folderInputRef.current) {
      folderInputRef.current.setAttribute("webkitdirectory", "");
      folderInputRef.current.setAttribute("directory", "");
    }
  }, []);

  useEffect(() => {
    if (roots && roots.length > 0 && !roots.includes(targetRoot)) {
      setTargetRoot(roots[0]);
    }
  }, [roots, targetRoot]);

  const updateItem = useCallback((id: string, patch: Partial<UploadItem>) => {
    setItems((prev) => prev.map((item) => (item.id === id ? { ...item, ...patch } : item)));
  }, []);

  const runUpload = useCallback(
    async (item: UploadItem) => {
      updateItem(item.id, { status: "uploading", progress: 0 });
      try {
        // rescan=false: a batch defers indexing and the zone rescans once when
        // the whole queue drains (see drainQueue).
        const result = await uploadFile(
          item.file,
          item.root,
          (fraction) => updateItem(item.id, { progress: fraction }),
          item.subpath,
          false,
        );
        batchSucceededRef.current = true;
        updateItem(item.id, {
          status: "done",
          progress: 1,
          path: result.path,
          indexVersion: result.index_version,
        });
      } catch (err) {
        updateItem(item.id, { status: "error", error: describeUploadError(err) });
      }
    },
    [updateItem],
  );

  // After the whole batch drains, rebuild the index ONCE (the uploads deferred
  // it). Only runs when at least one file landed, and resets the flag so the
  // next batch starts clean.
  const finishBatch = useCallback(() => {
    if (!batchSucceededRef.current) {
      return;
    }
    batchSucceededRef.current = false;
    setRescan({ kind: "running" });
    rescanLibrary()
      .then((version) => setRescan({ kind: "done", version }))
      .catch((err) => setRescan({ kind: "error", message: describeUploadError(err) }));
  }, []);

  // A small worker-pool scheduler: at most MAX_CONCURRENT_UPLOADS files are
  // in flight at once, so dropping a whole album does not open a dozen
  // concurrent XHRs. Finishing a slot drains the next queued item, and the
  // slot that empties the queue triggers the single post-batch rescan.
  const drainQueue = useCallback(() => {
    while (activeCountRef.current < MAX_CONCURRENT_UPLOADS && pendingRef.current.length > 0) {
      const item = pendingRef.current.shift();
      if (!item) {
        break;
      }
      activeCountRef.current += 1;
      void runUpload(item).finally(() => {
        activeCountRef.current -= 1;
        drainQueue();
        if (activeCountRef.current === 0 && pendingRef.current.length === 0) {
          finishBatch();
        }
      });
    }
  }, [runUpload, finishBatch]);

  const enqueue = useCallback(
    (files: PendingFile[]) => {
      if (files.length === 0) {
        return;
      }
      const root = showRootSelect ? targetRoot || undefined : undefined;
      const newItems: UploadItem[] = files.map(({ file, subpath }) => ({
        id: nextId(),
        file,
        status: "queued",
        progress: 0,
        oversized: file.size > TWO_GIB,
        root,
        subpath,
      }));
      setItems((prev) => [...prev, ...newItems]);
      setRescan({ kind: "idle" });
      pendingRef.current.push(...newItems);
      drainQueue();
    },
    [drainQueue, showRootSelect, targetRoot],
  );

  function handleDragEnter(event: DragEvent<HTMLLabelElement>) {
    event.preventDefault();
    dragCounterRef.current += 1;
    setDragging(true);
  }

  function handleDragOver(event: DragEvent<HTMLLabelElement>) {
    // Required so the browser treats this element as a valid drop target.
    event.preventDefault();
  }

  function handleDragLeave(event: DragEvent<HTMLLabelElement>) {
    event.preventDefault();
    dragCounterRef.current = Math.max(0, dragCounterRef.current - 1);
    if (dragCounterRef.current === 0) {
      setDragging(false);
    }
  }

  function handleDrop(event: DragEvent<HTMLLabelElement>) {
    event.preventDefault();
    dragCounterRef.current = 0;
    setDragging(false);
    const dt = event.dataTransfer;
    if (!dt) {
      return;
    }
    // Resolve the (possibly nested) drop asynchronously, then enqueue.
    void pendingFromDrop(dt).then((files) => enqueue(files));
  }

  function handleInputChange(event: ChangeEvent<HTMLInputElement>) {
    const files = Array.from(event.target.files ?? []);
    event.target.value = "";
    enqueue(files.filter((file) => isUploadable(file.name)).map((file) => ({ file })));
  }

  function handleFolderInputChange(event: ChangeEvent<HTMLInputElement>) {
    const files = Array.from(event.target.files ?? []);
    event.target.value = "";
    enqueue(
      files
        .filter((file) => isUploadable(file.name))
        .map((file) => ({ file, subpath: subpathOf(file.webkitRelativePath) })),
    );
  }

  return (
    <section className="flex flex-col gap-3">
      <h2 className="text-sm font-semibold uppercase tracking-[0.12em] text-text-secondary">
        {t("library.uploadHeading")}
      </h2>

      <div className="overflow-hidden rounded border border-border bg-card">
        {showRootSelect && (
          <div className="flex flex-col gap-1.5 border-b border-border px-5 py-4">
            <label htmlFor="upload-target-root" className="text-sm font-medium text-fg">
              {t("library.uploadTo")}
            </label>
            <select
              id="upload-target-root"
              value={targetRoot}
              onChange={(event) => setTargetRoot(event.target.value)}
              className="rounded border border-border bg-bg px-3 py-2 text-sm text-fg outline-none focus:border-accent focus:ring-2 focus:ring-accent/40"
            >
              {roots?.map((path) => (
                <option key={path} value={path}>
                  {path}
                </option>
              ))}
            </select>
          </div>
        )}

        <label
          htmlFor={inputId}
          data-testid="upload-dropzone"
          onDragEnter={handleDragEnter}
          onDragOver={handleDragOver}
          onDragLeave={handleDragLeave}
          onDrop={handleDrop}
          className={`flex cursor-pointer flex-col items-center gap-2 border-2 border-dashed px-6 py-10 text-center transition-colors duration-150 ${
            dragging ? "border-accent bg-accent/10" : "border-border hover:bg-muted/60"
          }`}
        >
          <input
            id={inputId}
            type="file"
            accept="audio/*,image/*,.jxl,.tiff,.tif,.pdf,.lrc,.cue"
            multiple
            aria-label={t("library.dropzoneLabel")}
            onChange={handleInputChange}
            className="sr-only"
          />
          <input
            ref={folderInputRef}
            type="file"
            multiple
            aria-label={t("library.dropzoneFolderLabel")}
            onChange={handleFolderInputChange}
            className="sr-only"
          />
          <UploadIcon active={dragging} />
          <p className="text-sm text-fg">
            {dragging ? (
              t("library.dropToUpload")
            ) : (
              <>
                {t("library.dropHere")}{" "}
                <span className="font-medium text-accent">
                  {t("library.browse")}
                </span>{" "}
                {t("library.or")}{" "}
                <button
                  type="button"
                  onClick={(event) => {
                    // The label would route a click to the file input; stop it
                    // and open the folder chooser instead.
                    event.preventDefault();
                    folderInputRef.current?.click();
                  }}
                  className="font-medium text-accent underline-offset-2 hover:underline"
                >
                  {t("library.browseFolder")}
                </button>
              </>
            )}
          </p>
          <p className="text-xs text-text-secondary">{t("library.sizeHint")}</p>
        </label>

        {items.length > 0 && (
          <ul className="divide-y divide-border border-t border-border">
            {items.map((item) => (
              <UploadRow key={item.id} item={item} />
            ))}
          </ul>
        )}

        {rescan.kind !== "idle" && (
          <div className="border-t border-border px-5 py-3 text-sm">
            {rescan.kind === "running" && (
              <p className="text-text-secondary">{t("library.uploadRescanning")}</p>
            )}
            {rescan.kind === "done" && (
              <p className="text-online">
                {t("library.uploadRescanned", { version: rescan.version })}
              </p>
            )}
            {rescan.kind === "error" && (
              <p role="alert" className="text-danger">
                {t("library.uploadRescanFailed")}
              </p>
            )}
          </div>
        )}
      </div>
    </section>
  );
}
