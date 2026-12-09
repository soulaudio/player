// A generic yes/no confirmation, meant to be rendered as a Modal's
// children (it carries no dialog chrome of its own). Used today for
// "remove this user"; the pending/error state is owned by the caller so
// the same action (e.g. a last-admin guard rejection) can surface the
// server's own message instead of a client-invented one.
import type { ReactNode } from "react";
import { useT } from "../i18n";

interface ConfirmDialogProps {
  message: ReactNode;
  confirmLabel?: string;
  cancelLabel?: string;
  danger?: boolean;
  pending?: boolean;
  error?: string | null;
  onConfirm: () => void;
  onCancel: () => void;
}

export default function ConfirmDialog({
  message,
  confirmLabel,
  cancelLabel,
  danger = false,
  pending = false,
  error = null,
  onConfirm,
  onCancel,
}: ConfirmDialogProps) {
  const { t } = useT();
  return (
    <div className="flex flex-col gap-4">
      <p className="text-sm text-fg">{message}</p>

      {error && (
        <p role="alert" className="text-sm text-danger">
          {error}
        </p>
      )}

      <div className="flex justify-end gap-2">
        <button
          type="button"
          onClick={onCancel}
          disabled={pending}
          className="rounded-lg border border-border px-4 py-2 text-sm font-medium text-fg hover:bg-muted disabled:cursor-not-allowed disabled:opacity-60"
        >
          {cancelLabel ?? t("common.cancel")}
        </button>
        <button
          type="button"
          onClick={onConfirm}
          disabled={pending}
          className={`rounded-lg px-4 py-2 text-sm font-semibold transition-opacity disabled:cursor-not-allowed disabled:opacity-60 ${
            danger ? "bg-danger text-bg" : "bg-accent text-accent-foreground"
          }`}
        >
          {pending ? t("common.working") : (confirmLabel ?? t("common.confirm"))}
        </button>
      </div>
    </div>
  );
}
