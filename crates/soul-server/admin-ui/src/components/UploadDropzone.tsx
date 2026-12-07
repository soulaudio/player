// The library:upload section: a drag-and-drop (and click-to-pick) zone for
// audio files, with a per-file progress row driven by api.ts's uploadFile.
// When the caller also holds library:manage, Library passes down the roots
// list it already fetched so a target root can be chosen; otherwise the
// select is omitted and the server defaults to its first configured root.
// The server remains the authority on path/extension/size validation; this
// component only adds a soft, non-blocking note for files over 2 GiB, since
// the server rejects those with a 413 regardless.
import {
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
  type ChangeEvent,
  type DragEvent,
} from "react";
import { ApiError, AuthRequiredError, uploadFile } from "../api";

const TWO_GIB = 2 * 1024 * 1024 * 1024;
const MAX_CONCURRENT_UPLOADS = 2;

type UploadStatus = "queued" | "uploading" | "done" | "error";

interface UploadItem {
  id: string;
  file: File;
  status: UploadStatus;
  progress: number;
  oversized: boolean;
  path?: string;
  indexVersion?: number | null;
  error?: string;
}

function describeUploadError(err: unknown): string {
  if (err instanceof ApiError) {
    return err.message;
  }
  if (err instanceof AuthRequiredError) {
    return "Your session expired. Sign in again to keep uploading.";
  }
  if (err instanceof Error && err.message) {
    return err.message;
  }
  return "Could not upload this file. Try again.";
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes;
  let unitIndex = -1;
  do {
    value /= 1024;
    unitIndex += 1;
  } while (value >= 1024 && unitIndex < units.length - 1);
  return `${value.toFixed(value >= 10 ? 0 : 1)} ${units[unitIndex]}`;
}

let uploadSequence = 0;

function nextId(): string {
  uploadSequence += 1;
  return `upload-${uploadSequence}`;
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
  const pct = Math.round(item.progress * 100);
  const showBar = item.status === "queued" || item.status === "uploading";

  return (
    <li className="flex flex-col gap-2 px-5 py-3">
      <div className="flex items-center justify-between gap-3">
        <span className="min-w-0 flex-1 truncate text-sm text-fg" title={item.file.name}>
          {item.file.name}
        </span>
        <span className="shrink-0 text-xs text-text-secondary">
          {formatBytes(item.file.size)}
        </span>
      </div>

      {item.oversized && item.status !== "error" && (
        <p className="text-xs text-warning">
          Over 2 GiB; the server will reject this file.
        </p>
      )}

      {showBar && (
        <div
          role="progressbar"
          aria-valuenow={pct}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-label={`Uploading ${item.file.name}`}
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
          Uploaded to <span className="font-mono">{item.path}</span>
          {item.indexVersion != null && ` (index v${item.indexVersion})`}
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
  const [items, setItems] = useState<UploadItem[]>([]);
  const [dragging, setDragging] = useState(false);
  const [targetRoot, setTargetRoot] = useState("");
  const inputId = useId();
  const dragCounterRef = useRef(0);
  const pendingRef = useRef<UploadItem[]>([]);
  const activeCountRef = useRef(0);

  const showRootSelect = !!roots && roots.length > 0;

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
      const root = showRootSelect ? targetRoot || undefined : undefined;
      try {
        const result = await uploadFile(item.file, root, (fraction) => {
          updateItem(item.id, { progress: fraction });
        });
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
    [showRootSelect, targetRoot, updateItem],
  );

  // A small worker-pool scheduler: at most MAX_CONCURRENT_UPLOADS files are
  // in flight at once, so dropping a whole album does not open a dozen
  // concurrent XHRs. Finishing a slot drains the next queued item.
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
      });
    }
  }, [runUpload]);

  const enqueue = useCallback(
    (files: File[]) => {
      const newItems: UploadItem[] = files.map((file) => ({
        id: nextId(),
        file,
        status: "queued",
        progress: 0,
        oversized: file.size > TWO_GIB,
      }));
      setItems((prev) => [...prev, ...newItems]);
      pendingRef.current.push(...newItems);
      drainQueue();
    },
    [drainQueue],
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
    const files = Array.from(event.dataTransfer?.files ?? []);
    if (files.length > 0) {
      enqueue(files);
    }
  }

  function handleInputChange(event: ChangeEvent<HTMLInputElement>) {
    const files = Array.from(event.target.files ?? []);
    event.target.value = "";
    if (files.length > 0) {
      enqueue(files);
    }
  }

  return (
    <section className="flex flex-col gap-3">
      <h2 className="text-sm font-semibold uppercase tracking-[0.12em] text-text-secondary">
        Upload
      </h2>

      <div className="overflow-hidden rounded-2xl border border-border bg-card">
        {showRootSelect && (
          <div className="flex flex-col gap-1.5 border-b border-border px-5 py-4">
            <label htmlFor="upload-target-root" className="text-sm font-medium text-fg">
              Upload to
            </label>
            <select
              id="upload-target-root"
              value={targetRoot}
              onChange={(event) => setTargetRoot(event.target.value)}
              className="rounded-lg border border-border bg-bg px-3 py-2 text-sm text-fg outline-none focus:border-accent focus:ring-2 focus:ring-accent/40"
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
            accept="audio/*"
            multiple
            aria-label="Choose audio files to upload"
            onChange={handleInputChange}
            className="sr-only"
          />
          <UploadIcon active={dragging} />
          <p className="text-sm text-fg">
            {dragging ? (
              "Drop to upload"
            ) : (
              <>
                Drag audio files here, or <span className="font-medium text-accent">browse</span>
              </>
            )}
          </p>
          <p className="text-xs text-text-secondary">Up to 2 GiB per file.</p>
        </label>

        {items.length > 0 && (
          <ul className="divide-y divide-border border-t border-border">
            {items.map((item) => (
              <UploadRow key={item.id} item={item} />
            ))}
          </ul>
        )}
      </div>
    </section>
  );
}
