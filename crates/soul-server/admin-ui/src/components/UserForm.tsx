// Add-mode and edit-caps-mode share one form: a name field (editable when
// adding, read-only when editing an existing account), a password field
// (add-mode only), and a CapabilityPicker. Submitting calls the right
// command for the mode. A 4xx from the server (last-admin, grant-subset,
// self/target-subset, ...) is shown verbatim rather than reinterpreted;
// this form never reimplements those guards itself.
import { useState, type FormEvent } from "react";
import { ApiError, apiCommand } from "../api";
import { useT } from "../i18n";
import type { Capability } from "../types";
import CapabilityPicker from "./CapabilityPicker";

interface EditableUser {
  id: number;
  name: string;
  caps: Capability[];
}

interface UserFormProps {
  mode: "add" | "edit";
  /** Required (and read) only in edit mode. */
  user?: EditableUser;
  onSuccess: () => void;
  onCancel: () => void;
}

const DEFAULT_ADD_CAPS: Capability[] = ["stream"];

const INPUT_CLASS =
  "rounded-lg border border-border bg-bg px-3 py-2 text-sm text-fg outline-none placeholder:text-text-secondary focus:border-accent focus:ring-2 focus:ring-accent/40";

export default function UserForm({ mode, user, onSuccess, onCancel }: UserFormProps) {
  const { t } = useT();
  const [name, setName] = useState(user?.name ?? "");
  const [password, setPassword] = useState("");
  const [caps, setCaps] = useState<Capability[]>(user?.caps ?? DEFAULT_ADD_CAPS);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setError(null);
    setPending(true);
    try {
      if (mode === "add") {
        await apiCommand({ command: "user_add", name, password, caps });
      } else if (user) {
        await apiCommand({ command: "user_set_caps", id: user.id, caps });
      }
      onSuccess();
    } catch (err) {
      setError(
        err instanceof ApiError ? err.message : t("userForm.errorGeneric"),
      );
    } finally {
      setPending(false);
    }
  }

  return (
    <form onSubmit={handleSubmit} className="flex flex-col gap-4">
      <div className="flex flex-col gap-1.5">
        <label htmlFor="user-form-name" className="text-sm font-medium text-fg">
          {t("userForm.name")}
        </label>
        {mode === "add" ? (
          <input
            id="user-form-name"
            type="text"
            required
            autoComplete="off"
            value={name}
            onChange={(event) => setName(event.target.value)}
            placeholder={t("userForm.namePlaceholder")}
            className={INPUT_CLASS}
          />
        ) : (
          <p
            id="user-form-name"
            className="rounded-lg border border-border bg-muted px-3 py-2 text-sm text-fg"
          >
            {user?.name}
          </p>
        )}
      </div>

      {mode === "add" && (
        <div className="flex flex-col gap-1.5">
          <label htmlFor="user-form-password" className="text-sm font-medium text-fg">
            {t("userForm.password")}
          </label>
          <input
            id="user-form-password"
            type="password"
            required
            autoComplete="new-password"
            value={password}
            onChange={(event) => setPassword(event.target.value)}
            placeholder="............"
            className={INPUT_CLASS}
          />
        </div>
      )}

      <div className="flex flex-col gap-1.5">
        <span className="text-sm font-medium text-fg">
          {t("userForm.capabilities")}
        </span>
        <CapabilityPicker value={caps} onChange={setCaps} />
      </div>

      {error && (
        <p role="alert" className="text-sm text-danger">
          {error}
        </p>
      )}

      <div className="mt-2 flex justify-end gap-2">
        <button
          type="button"
          onClick={onCancel}
          disabled={pending}
          className="rounded-lg border border-border px-4 py-2 text-sm font-medium text-fg hover:bg-muted disabled:cursor-not-allowed disabled:opacity-60"
        >
          {t("common.cancel")}
        </button>
        <button
          type="submit"
          disabled={pending}
          className="rounded-lg bg-accent px-4 py-2 text-sm font-semibold text-accent-foreground transition-opacity disabled:cursor-not-allowed disabled:opacity-60"
        >
          {pending
            ? t("userForm.submitting")
            : mode === "add"
              ? t("userForm.addSubmit")
              : t("userForm.editSubmit")}
        </button>
      </div>
    </form>
  );
}
