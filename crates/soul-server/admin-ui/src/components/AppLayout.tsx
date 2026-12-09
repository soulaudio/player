// The authenticated app shell: a persistent left nav, a header with the
// product name and sign-out, and the current page's content. Mounted under
// RequireAuth, so by the time this renders we always have a session; what
// varies is which capabilities that session carries.
import { useState } from "react";
import { Outlet } from "react-router-dom";
import { logout, useAuth } from "../auth";
import { hasAdminAccess } from "../nav";
import ChangePasswordDialog from "./ChangePasswordDialog";
import Nav from "./Nav";

/**
 * Shown when a signed-in caller holds no capability any nav section gates
 * on. Exported so main.tsx's index-route redirect can render the identical
 * panel for a no-access caller instead of bouncing to a route that would
 * just land back here (which would be a redirect loop).
 */
export function NoAdminAccess() {
  return (
    <div className="mx-auto max-w-md rounded-2xl border border-border bg-card p-8 text-center">
      <h1 className="text-lg font-semibold text-fg">
        You do not have admin access
      </h1>
      <p className="mt-2 text-sm text-text-secondary">
        Your account can sign in, but no one has granted it a management
        capability yet. Ask an administrator to add library or user
        management to your account.
      </p>
    </div>
  );
}

export default function AppLayout() {
  const { can } = useAuth();
  const canAccessAdmin = hasAdminAccess(can);
  const [showChangePassword, setShowChangePassword] = useState(false);

  return (
    <div className="flex min-h-full flex-col md:flex-row">
      <Nav can={can} />
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <header className="flex items-center justify-between gap-4 border-b border-border px-4 py-3 sm:px-6">
          <div>
            <p className="text-sm font-semibold tracking-tight text-fg">
              Soul Audio
            </p>
            <p className="font-mono text-[10px] uppercase tracking-[0.2em] text-text-secondary">
              Admin console
            </p>
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <button
              type="button"
              onClick={() => setShowChangePassword(true)}
              className="rounded-lg border border-border px-3 py-1.5 text-sm font-medium text-fg hover:bg-muted"
            >
              Change password
            </button>
            <button
              type="button"
              onClick={logout}
              className="rounded-lg border border-border px-3 py-1.5 text-sm font-medium text-fg hover:bg-muted"
            >
              Sign out
            </button>
          </div>
        </header>
        <main className="flex-1 overflow-y-auto p-4 sm:p-6">
          {canAccessAdmin ? <Outlet /> : <NoAdminAccess />}
        </main>
      </div>
      {showChangePassword && (
        <ChangePasswordDialog onClose={() => setShowChangePassword(false)} />
      )}
    </div>
  );
}
