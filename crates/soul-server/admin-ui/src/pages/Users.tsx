// The Users page: a roster of every account that can sign in to this
// server and the capabilities each one carries. Read-only for this slice;
// Task 2 wires the "Add user" button plus per-row edit/reset/remove
// controls onto the same table. Reads the existing `user_list` command
// (requires users:manage, which is why the nav only shows this page to a
// token that holds it); the server still enforces that independently of
// the UI gate.
import { useCallback, useEffect, useState } from "react";
import { ApiError, AuthRequiredError, apiCommand } from "../api";
import type { Capability, CommandOutput } from "../types";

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

export default function Users() {
  const [users, setUsers] = useState<UserRow[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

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
          disabled
          title="Adding users is coming soon."
          className="shrink-0 rounded-lg bg-accent px-4 py-2 text-sm font-semibold text-accent-foreground disabled:cursor-not-allowed disabled:opacity-60"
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
                </tr>
              </thead>
              <tbody>
                {users.map((user) => (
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
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ))}
    </div>
  );
}
