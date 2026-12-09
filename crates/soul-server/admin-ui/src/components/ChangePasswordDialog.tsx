// A dialog for the signed-in user to change their own password. Reachable by
// any authenticated user (even one with no admin capability), since the server
// verifies the current password rather than gating on a capability.
import { useState, type FormEvent } from "react";
import { ApiError, changePassword } from "../api";
import { useT } from "../i18n";
import Modal from "./Modal";

interface ChangePasswordDialogProps {
  onClose: () => void;
}

const LABEL = "mb-1 block text-xs font-medium text-text-secondary";
const INPUT =
  "w-full rounded-lg border border-border bg-transparent px-3 py-2 text-sm text-fg outline-none focus:border-accent";

export default function ChangePasswordDialog({
  onClose,
}: ChangePasswordDialogProps) {
  const { t } = useT();
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [confirm, setConfirm] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const [done, setDone] = useState(false);

  async function handleSubmit(event: FormEvent) {
    event.preventDefault();
    setError(null);
    if (!next) {
      setError(t("changePassword.errorEmpty"));
      return;
    }
    if (next !== confirm) {
      setError(t("changePassword.errorMismatch"));
      return;
    }
    setPending(true);
    try {
      await changePassword(current, next);
      setDone(true);
    } catch (err) {
      setError(
        err instanceof ApiError
          ? err.message
          : t("changePassword.errorGeneric"),
      );
    } finally {
      setPending(false);
    }
  }

  return (
    <Modal title={t("changePassword.title")} onClose={onClose}>
      {done ? (
        <div>
          <p className="text-sm text-text-secondary">
            {t("changePassword.done")}
          </p>
          <div className="mt-6 flex justify-end">
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg bg-accent px-3 py-1.5 text-sm font-semibold text-accent-foreground"
            >
              {t("common.done")}
            </button>
          </div>
        </div>
      ) : (
        <form onSubmit={handleSubmit} className="flex flex-col gap-4">
          {error && (
            <p role="alert" className="text-sm text-danger">
              {error}
            </p>
          )}
          <label className="block">
            <span className={LABEL}>{t("changePassword.current")}</span>
            <input
              type="password"
              autoComplete="current-password"
              value={current}
              onChange={(e) => setCurrent(e.target.value)}
              required
              autoFocus
              className={INPUT}
            />
          </label>
          <label className="block">
            <span className={LABEL}>{t("changePassword.new")}</span>
            <input
              type="password"
              autoComplete="new-password"
              value={next}
              onChange={(e) => setNext(e.target.value)}
              required
              className={INPUT}
            />
          </label>
          <label className="block">
            <span className={LABEL}>{t("changePassword.confirm")}</span>
            <input
              type="password"
              autoComplete="new-password"
              value={confirm}
              onChange={(e) => setConfirm(e.target.value)}
              required
              className={INPUT}
            />
          </label>
          <div className="mt-2 flex justify-end gap-2">
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg border border-border px-3 py-1.5 text-sm font-medium text-fg hover:bg-muted"
            >
              {t("common.cancel")}
            </button>
            <button
              type="submit"
              disabled={pending}
              className="rounded-lg bg-accent px-3 py-1.5 text-sm font-semibold text-accent-foreground disabled:opacity-60"
            >
              {pending
                ? t("changePassword.submitting")
                : t("changePassword.submit")}
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
