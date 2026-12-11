// The Library page: manage the server's library roots, trigger a rescan,
// and upload audio files. Roots/rescan require library:manage; upload
// requires library:upload. The two sections are independent, so a caller
// with only one capability sees just that section. Every roots/rescan
// mutation here is an existing admin command
// (roots_list/roots_add/roots_remove/rescan) called through `apiCommand`;
// the server is the authority on whether a path is a readable directory,
// so a rejection's message is shown verbatim rather than reimplemented
// client-side. RootsSection reports its roots up to this component (via
// onRootsChange) so UploadDropzone can offer them as the target-root
// select when the caller also holds library:manage; a caller without it
// never sees RootsSection mount, so the select is simply omitted and the
// server defaults to its first configured root.
import { useCallback, useEffect, useState, type FormEvent } from "react";
import { ApiError, AuthRequiredError, apiCommand } from "../api";
import { useAuth } from "../auth";
import { useT } from "../i18n";
import type { CommandOutput } from "../types";
import ConfirmDialog from "../components/ConfirmDialog";
import LibraryBrowse from "../components/LibraryBrowse";
import LibraryFolders from "../components/LibraryFolders";
import Modal from "../components/Modal";
import UploadDropzone from "../components/UploadDropzone";

type RootsOutput = Extract<CommandOutput, { output: "roots" }>;
type RescannedOutput = Extract<CommandOutput, { output: "rescanned" }>;

function describeError(err: unknown, fallback: string): string {
  return err instanceof ApiError ? err.message : fallback;
}

const INPUT_CLASS =
  "flex-1 rounded border border-border bg-bg px-3 py-2 text-sm text-fg outline-none placeholder:text-text-secondary focus:border-accent focus:ring-2 focus:ring-accent/40";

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
      <path d="M3.5 7A1.5 1.5 0 0 1 5 5.5h3.379a1.5 1.5 0 0 1 1.06.44l1.122 1.12a1.5 1.5 0 0 0 1.06.44H19A1.5 1.5 0 0 1 20.5 9v8A1.5 1.5 0 0 1 19 18.5H5A1.5 1.5 0 0 1 3.5 17V7Z" />
    </svg>
  );
}

/** One root in the list: its path plus the control to remove it. */
function RootRow({ path, onRemove }: { path: string; onRemove: () => void }) {
  const { t } = useT();
  return (
    <li className="flex items-center justify-between gap-3 px-5 py-3">
      <span className="flex min-w-0 items-center gap-2">
        <FolderIcon />
        <span className="truncate font-mono text-sm text-fg" title={path}>
          {path}
        </span>
      </span>
      <button
        type="button"
        onClick={onRemove}
        className="shrink-0 rounded border border-border px-2.5 py-1 text-xs font-medium text-fg hover:bg-muted"
      >
        {t("common.remove")}
      </button>
    </li>
  );
}

/**
 * The "add a root" form. Owns its own input/pending/error state so a
 * rejected path (not a readable directory, say) leaves the input filled in
 * for a quick retry instead of clearing it.
 */
function AddRootForm({ onAdd }: { onAdd: (path: string) => Promise<void> }) {
  const { t } = useT();
  const [path, setPath] = useState("");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const trimmed = path.trim();
    if (!trimmed) {
      return;
    }
    setError(null);
    setPending(true);
    try {
      await onAdd(trimmed);
      setPath("");
    } catch (err) {
      setError(describeError(err, t("library.errorAddRoot")));
    } finally {
      setPending(false);
    }
  }

  return (
    <form
      onSubmit={handleSubmit}
      className="flex flex-col gap-2 border-t border-border px-5 py-4"
    >
      <label htmlFor="add-root-path" className="text-sm font-medium text-fg">
        {t("library.addRootLabel")}
      </label>
      <div className="flex flex-col gap-2 sm:flex-row">
        <input
          id="add-root-path"
          type="text"
          required
          autoComplete="off"
          value={path}
          onChange={(event) => setPath(event.target.value)}
          placeholder={t("library.addRootPlaceholder")}
          className={INPUT_CLASS}
        />
        <button
          type="submit"
          disabled={pending || path.trim() === ""}
          className="shrink-0 rounded bg-accent px-4 py-2 text-sm font-semibold text-accent-foreground transition-opacity disabled:cursor-not-allowed disabled:opacity-60"
        >
          {pending ? t("library.adding") : t("library.addRoot")}
        </button>
      </div>
      {error && (
        <p role="alert" className="text-sm text-danger">
          {error}
        </p>
      )}
    </form>
  );
}

/**
 * The library:manage section: the roots list (with add/remove) and the
 * rescan control. Not mounted at all when the caller lacks library:manage,
 * so it never fires roots_list for a caller who would just get a 403.
 * Reports every roots list it holds up to the Library page via
 * `onRootsChange`, so UploadDropzone's target-root select (shown only
 * alongside this section) can stay in sync without a second fetch.
 */
function RootsSection({ onRootsChange }: { onRootsChange: (roots: string[]) => void }) {
  const { t } = useT();
  const [roots, setRoots] = useState<string[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [removingRoot, setRemovingRoot] = useState<string | null>(null);
  const [removePending, setRemovePending] = useState(false);
  const [removeError, setRemoveError] = useState<string | null>(null);

  const [rescanning, setRescanning] = useState(false);
  const [rescanNote, setRescanNote] = useState<string | null>(null);

  const applyRoots = useCallback(
    (next: string[]) => {
      setRoots(next);
      onRootsChange(next);
    },
    [onRootsChange],
  );

  const fetchRoots = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const result = await apiCommand<RootsOutput>({ command: "roots_list" });
      applyRoots(result.roots);
    } catch (err) {
      if (err instanceof AuthRequiredError) {
        // The auth store already flipped isAuthed to false on this same
        // throw; RequireAuth redirects to /login on its next render.
        return;
      }
      setError(describeError(err, t("library.errorLoad")));
    } finally {
      setLoading(false);
    }
  }, [applyRoots, t]);

  useEffect(() => {
    fetchRoots();
  }, [fetchRoots]);

  async function handleAddRoot(path: string) {
    const result = await apiCommand<RootsOutput>({ command: "roots_add", path });
    applyRoots(result.roots);
  }

  function closeRemoveDialog() {
    setRemovingRoot(null);
    setRemoveError(null);
  }

  async function handleConfirmRemove() {
    if (removingRoot === null) {
      return;
    }
    setRemovePending(true);
    setRemoveError(null);
    try {
      const result = await apiCommand<RootsOutput>({
        command: "roots_remove",
        path: removingRoot,
      });
      applyRoots(result.roots);
      setRemovingRoot(null);
    } catch (err) {
      setRemoveError(describeError(err, t("library.errorRemoveRoot")));
    } finally {
      setRemovePending(false);
    }
  }

  async function handleRescan() {
    setRescanning(true);
    setRescanNote(null);
    setError(null);
    try {
      const result = await apiCommand<RescannedOutput>({ command: "rescan" });
      setRescanNote(t("library.rescanned", { version: result.index_version }));
    } catch (err) {
      if (err instanceof AuthRequiredError) {
        return;
      }
      setError(describeError(err, t("library.errorRescan")));
    } finally {
      setRescanning(false);
    }
  }

  return (
    <section className="flex flex-col gap-3">
      <h2 className="text-sm font-semibold uppercase tracking-[0.12em] text-text-secondary">
        {t("library.rootsHeading")}
      </h2>

      {loading && (
        <p className="text-sm text-text-secondary">{t("library.loading")}</p>
      )}

      {error && (
        <div
          role="alert"
          className="rounded border border-danger/40 bg-danger/10 px-4 py-3 text-sm text-danger"
        >
          {error}
        </div>
      )}

      {!loading && roots && (
        <div className="overflow-hidden rounded border border-border bg-card">
          {roots.length === 0 ? (
            <p className="px-5 py-6 text-center text-sm text-text-secondary">
              {t("library.noRoots")}
            </p>
          ) : (
            <ul className="divide-y divide-border">
              {roots.map((path) => (
                <RootRow
                  key={path}
                  path={path}
                  onRemove={() => setRemovingRoot(path)}
                />
              ))}
            </ul>
          )}
          <AddRootForm onAdd={handleAddRoot} />
        </div>
      )}

      {!loading && roots && (
        <div className="flex flex-wrap items-center gap-3 pt-1">
          <button
            type="button"
            onClick={handleRescan}
            disabled={rescanning}
            className="shrink-0 rounded bg-accent px-4 py-2 text-sm font-semibold text-accent-foreground transition-opacity disabled:cursor-not-allowed disabled:opacity-60"
          >
            {rescanning ? t("library.rescanning") : t("library.rescan")}
          </button>
          <p className="text-sm text-text-secondary">
            {t("library.rescanHint")}
          </p>
          {rescanNote && <p className="w-full text-sm text-online">{rescanNote}</p>}
        </div>
      )}

      {removingRoot !== null && (
        <Modal title={t("library.removeRootTitle")} onClose={closeRemoveDialog}>
          <ConfirmDialog
            message={t("library.removeRootConfirm", { path: removingRoot })}
            confirmLabel={t("common.remove")}
            danger
            pending={removePending}
            error={removeError}
            onConfirm={handleConfirmRemove}
            onCancel={closeRemoveDialog}
          />
        </Modal>
      )}
    </section>
  );
}

type LibraryTab = "browse" | "folders" | "manage";

export default function Library() {
  const { t } = useT();
  const { can } = useAuth();
  const canManage = can("library:manage");
  // Owned here (not inside RootsSection) so UploadDropzone's target-root
  // select can see the same roots list without a second roots_list fetch.
  // Stays null when RootsSection never mounts (no library:manage), which
  // is exactly when the select should be omitted.
  const [rootsForUpload, setRootsForUpload] = useState<string[] | null>(null);
  const [tab, setTab] = useState<LibraryTab>(canManage ? "browse" : "manage");

  // Browse and Folders read the library:manage-gated query endpoints, so they
  // are offered only to a manager; everyone who reaches this page gets Manage.
  const tabs: { id: LibraryTab; label: string }[] = [];
  if (canManage) {
    tabs.push({ id: "browse", label: t("library.browseTab") });
    tabs.push({ id: "folders", label: t("library.foldersTab") });
  }
  tabs.push({ id: "manage", label: t("library.manageTab") });

  return (
    <div className="flex h-full flex-col gap-4">
      <div className="shrink-0">
        <h1 className="text-xl font-semibold text-fg">{t("library.title")}</h1>
        <p className="mt-1 text-sm text-text-secondary">
          {t("library.subtitle")}
        </p>
      </div>

      {tabs.length > 1 && (
        <div className="flex shrink-0 gap-1 border-b border-border">
          {tabs.map((entry) => (
            <button
              key={entry.id}
              type="button"
              onClick={() => setTab(entry.id)}
              className={`-mb-px border-b-2 px-3 py-2 text-sm font-medium transition-colors ${
                tab === entry.id
                  ? "border-primary text-fg"
                  : "border-transparent text-text-secondary hover:text-fg"
              }`}
            >
              {entry.label}
            </button>
          ))}
        </div>
      )}

      <div className="min-h-0 flex-1">
        {tab === "browse" && canManage && <LibraryBrowse />}
        {tab === "folders" && canManage && <LibraryFolders />}
        {tab === "manage" && (
          <div className="flex h-full flex-col gap-6 overflow-y-auto">
            {canManage && <RootsSection onRootsChange={setRootsForUpload} />}
            {can("library:upload") && <UploadDropzone roots={rootsForUpload} />}
          </div>
        )}
      </div>
    </div>
  );
}
