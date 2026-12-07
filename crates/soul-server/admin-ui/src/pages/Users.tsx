// The Users page: a roster of every account that can sign in to this
// server, the capabilities each one carries, and the controls to add,
// re-capability, re-password, and remove accounts. Every mutation is an
// existing admin command called through `apiCommand`; the server enforces
// `users:manage` plus its own authorization/integrity guards (last-admin,
// grant-subset, self/target-subset). This page surfaces whatever message a
// guard rejection returns rather than reimplementing it, and disables
// exactly one destructive action client-side: removing your own account.
import { useCallback, useEffect, useState, type FormEvent } from "react";
import { ApiError, AuthRequiredError, apiCommand } from "../api";
import { useAuth } from "../auth";
import type { Capability, CommandOutput } from "../types";
import ConfirmDialog from "../components/ConfirmDialog";
import Modal from "../components/Modal";
import UserForm from "../components/UserForm";

type UsersOutput = Extract<CommandOutput, { output: "users" }>;
type UserRow = UsersOutput["users"][number];

function describeError(err: unknown, fallback: string): string {
  return err instanceof ApiError ? err.message : fallback;
}

/**
 * A single capability as a small pill. The wildcard gets its own solid
 * accent treatment and a plain-language label ("Admin"); every other
 * capability keeps its literal wire token in mono, the same "show the real
 * value" idiom the Dashboard uses for the version string and byte counts.
 */
function CapabilityBadge({ cap }: { cap: Capability }) {
  if (cap === "*") {
    return (
      <span className="rounded-full bg-accent px-2 py-0.5 text-[11px] font-semibold text-accent-foreground">
        Admin
      </span>
    );
  }
  return (
    <span className="rounded-full border border-border bg-muted px-2 py-0.5 font-mono text-[11px] text-text-secondary">
      {cap}
    </span>
  );
}

const ROW_BUTTON_CLASS =
  "rounded-lg border border-border px-2.5 py-1 text-xs font-medium text-fg hover:bg-muted disabled:cursor-not-allowed disabled:opacity-50 disabled:hover:bg-transparent";

/** A small dialog with a single new-password field, calling `user_passwd`. */
function ResetPasswordForm({
  user,
  onDone,
  onCancel,
}: {
  user: UserRow;
  onDone: () => void;
  onCancel: () => void;
}) {
  const [newPassword, setNewPassword] = useState("");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState(false);

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setError(null);
    setPending(true);
    try {
      await apiCommand({
        command: "user_passwd",
        id: user.id,
        new_password: newPassword,
      });
      setDone(true);
    } catch (err) {
      setError(describeError(err, "Could not reset the password. Try again."));
    } finally {
      setPending(false);
    }
  }

  if (done) {
    return (
      <div className="flex flex-col gap-4">
        <p className="text-sm text-online">
          Password for {user.name} has been reset.
        </p>
        <div className="flex justify-end">
          <button
            type="button"
            onClick={onDone}
            className="rounded-lg bg-accent px-4 py-2 text-sm font-semibold text-accent-foreground"
          >
            Done
          </button>
        </div>
      </div>
    );
  }

  return (
    <form onSubmit={handleSubmit} className="flex flex-col gap-4">
      <div className="flex flex-col gap-1.5">
        <label htmlFor="reset-password-field" className="text-sm font-medium text-fg">
          New password for {user.name}
        </label>
        <input
          id="reset-password-field"
          type="password"
          required
          autoComplete="new-password"
          value={newPassword}
          onChange={(event) => setNewPassword(event.target.value)}
          placeholder="............"
          className="rounded-lg border border-border bg-bg px-3 py-2 text-sm text-fg outline-none placeholder:text-text-secondary focus:border-accent focus:ring-2 focus:ring-accent/40"
        />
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
          Cancel
        </button>
        <button
          type="submit"
          disabled={pending}
          className="rounded-lg bg-accent px-4 py-2 text-sm font-semibold text-accent-foreground transition-opacity disabled:cursor-not-allowed disabled:opacity-60"
        >
          {pending ? "Saving..." : "Reset password"}
        </button>
      </div>
    </form>
  );
}

export default function Users() {
  const { userId } = useAuth();
  const [users, setUsers] = useState<UserRow[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [addOpen, setAddOpen] = useState(false);
  const [editingUser, setEditingUser] = useState<UserRow | null>(null);
  const [resetUser, setResetUser] = useState<UserRow | null>(null);
  const [removingUser, setRemovingUser] = useState<UserRow | null>(null);
  const [removePending, setRemovePending] = useState(false);
  const [removeError, setRemoveError] = useState<string | null>(null);

  const fetchUsers = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const result = await apiCommand<UsersOutput>({ command: "user_list" });
      setUsers(result.users);
    } catch (err) {
      if (err instanceof AuthRequiredError) {
        // The auth store already flipped isAuthed to false on this same
        // throw; RequireAuth redirects to /login on its next render.
        return;
      }
      setError(describeError(err, "Could not load users. Try again."));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    fetchUsers();
  }, [fetchUsers]);

  function closeRemoveDialog() {
    setRemovingUser(null);
    setRemoveError(null);
  }

  async function handleConfirmRemove() {
    if (!removingUser) {
      return;
    }
    setRemovePending(true);
    setRemoveError(null);
    try {
      await apiCommand({ command: "user_remove", id: removingUser.id });
      setRemovingUser(null);
      await fetchUsers();
    } catch (err) {
      setRemoveError(describeError(err, "Could not remove the user. Try again."));
    } finally {
      setRemovePending(false);
    }
  }

  return (
    <div className="flex flex-col gap-6">
      <div className="flex flex-wrap items-center justify-between gap-4">
        <div>
          <h1 className="text-xl font-semibold text-fg">Users</h1>
          <p className="mt-1 text-sm text-text-secondary">
            Accounts that can sign in to this server and the capabilities
            each one carries.
          </p>
        </div>
        <button
          type="button"
          onClick={() => setAddOpen(true)}
          className="shrink-0 rounded-lg bg-accent px-4 py-2 text-sm font-semibold text-accent-foreground"
        >
          Add user
        </button>
      </div>

      {loading && (
        <p className="text-sm text-text-secondary">Loading users...</p>
      )}

      {error && (
        <div
          role="alert"
          className="rounded-xl border border-danger/40 bg-danger/10 px-4 py-3 text-sm text-danger"
        >
          {error}
        </div>
      )}

      {!loading &&
        users &&
        (users.length === 0 ? (
          <div className="rounded-2xl border border-border bg-card p-8 text-center">
            <p className="text-sm text-text-secondary">No users yet.</p>
          </div>
        ) : (
          <div className="overflow-x-auto rounded-2xl border border-border bg-card">
            <table className="w-full text-left text-sm">
              <thead>
                <tr className="border-b border-border text-xs uppercase tracking-[0.12em] text-text-secondary">
                  <th scope="col" className="px-5 py-3 font-medium">
                    Name
                  </th>
                  <th scope="col" className="px-5 py-3 font-medium">
                    ID
                  </th>
                  <th scope="col" className="px-5 py-3 font-medium">
                    Capabilities
                  </th>
                  <th scope="col" className="px-5 py-3 font-medium">
                    Actions
                  </th>
                </tr>
              </thead>
              <tbody>
                {users.map((user) => {
                  const isSelf = userId !== null && userId === user.id;
                  return (
                    <tr
                      key={user.id}
                      className="border-b border-border last:border-0 hover:bg-muted/50"
                    >
                      <td className="px-5 py-3 font-medium text-fg">
                        {user.name}
                      </td>
                      <td className="px-5 py-3 font-mono text-xs text-text-secondary">
                        #{user.id}
                      </td>
                      <td className="px-5 py-3">
                        <div className="flex flex-wrap gap-1.5">
                          {user.caps.map((cap) => (
                            <CapabilityBadge key={cap} cap={cap} />
                          ))}
                        </div>
                      </td>
                      <td className="px-5 py-3">
                        <div className="flex flex-wrap gap-1.5">
                          <button
                            type="button"
                            onClick={() => setEditingUser(user)}
                            disabled={isSelf}
                            title={
                              isSelf
                                ? "You cannot change your own capabilities."
                                : undefined
                            }
                            className={ROW_BUTTON_CLASS}
                          >
                            Edit caps
                          </button>
                          <button
                            type="button"
                            onClick={() => setResetUser(user)}
                            className={ROW_BUTTON_CLASS}
                          >
                            Reset password
                          </button>
                          <button
                            type="button"
                            onClick={() => setRemovingUser(user)}
                            disabled={isSelf}
                            title={
                              isSelf ? "You cannot remove your own account." : undefined
                            }
                            className={`${ROW_BUTTON_CLASS} border-danger/40 text-danger hover:bg-danger/10 disabled:hover:bg-transparent`}
                          >
                            Remove
                          </button>
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        ))}

      {addOpen && (
        <Modal title="Add user" onClose={() => setAddOpen(false)}>
          <UserForm
            mode="add"
            onCancel={() => setAddOpen(false)}
            onSuccess={() => {
              setAddOpen(false);
              fetchUsers();
            }}
          />
        </Modal>
      )}

      {editingUser && (
        <Modal
          title={`Edit capabilities for ${editingUser.name}`}
          onClose={() => setEditingUser(null)}
        >
          <UserForm
            mode="edit"
            user={editingUser}
            onCancel={() => setEditingUser(null)}
            onSuccess={() => {
              setEditingUser(null);
              fetchUsers();
            }}
          />
        </Modal>
      )}

      {resetUser && (
        <Modal title={`Reset password for ${resetUser.name}`} onClose={() => setResetUser(null)}>
          <ResetPasswordForm
            user={resetUser}
            onCancel={() => setResetUser(null)}
            onDone={() => {
              setResetUser(null);
              fetchUsers();
            }}
          />
        </Modal>
      )}

      {removingUser && (
        <Modal title="Remove user" onClose={closeRemoveDialog}>
          <ConfirmDialog
            message={`Remove ${removingUser.name}? This cannot be undone.`}
            confirmLabel="Remove"
            danger
            pending={removePending}
            error={removeError}
            onConfirm={handleConfirmRemove}
            onCancel={closeRemoveDialog}
          />
        </Modal>
      )}
    </div>
  );
}
