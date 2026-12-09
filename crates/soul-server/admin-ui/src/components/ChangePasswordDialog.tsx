// A dialog for the signed-in user to change their own password. Reachable by
// any authenticated user (even one with no admin capability), since the server
// verifies the current password rather than gating on a capability.
import { useState, type FormEvent } from "react";
import { ApiError, changePassword } from "../api";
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
      setError("Enter a new password.");
      return;
    }
    if (next !== confirm) {
      setError("The new passwords do not match.");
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
          : "Could not change the password. Please try again.",
      );
    } finally {
      setPending(false);
    }
  }

  return (
    <Modal title="Change password" onClose={onClose}>
      {done ? (
        <div>
          <p className="text-sm text-text-secondary">
            Your password has been changed.
          </p>
          <div className="mt-6 flex justify-end">
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg bg-accent px-3 py-1.5 text-sm font-semibold text-accent-foreground"
            >
              Done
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
            <span className={LABEL}>Current password</span>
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
            <span className={LABEL}>New password</span>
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
            <span className={LABEL}>Confirm new password</span>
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
              Cancel
            </button>
            <button
              type="submit"
              disabled={pending}
              className="rounded-lg bg-accent px-3 py-1.5 text-sm font-semibold text-accent-foreground disabled:opacity-60"
            >
              {pending ? "Saving..." : "Change password"}
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
