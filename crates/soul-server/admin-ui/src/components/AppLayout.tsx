// The authenticated app shell: a persistent left nav, a header with the
// product name and sign-out, and the current page's content. Mounted under
// RequireAuth, so by the time this renders we always have a session; what
// varies is which capabilities that session carries.
import { useState } from "react";
import { Outlet } from "react-router-dom";
import { useAuth } from "../auth";
import { hasAdminAccess } from "../nav";
import Logo from "./Logo";
import MobileNav from "./MobileNav";
import Nav from "./Nav";
import UserMenu from "./UserMenu";

/**
 * Shown when a signed-in caller holds no capability any nav section gates
 * on. Exported so main.tsx's index-route redirect can render the identical
 * panel for a no-access caller instead of bouncing to a route that would
 * just land back here (which would be a redirect loop).
 */
export function NoAdminAccess() {
  return (
    <div className="mx-auto max-w-md rounded-lg border border-border bg-card p-8 text-center">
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
  const [sidebarOpen, setSidebarOpen] = useState(true);

  return (
    <div className="flex h-full flex-col">
      <header className="flex items-center justify-between gap-3 border-b border-border px-4 py-3 sm:px-6">
        <div className="flex items-center gap-2.5">
          {canAccessAdmin && (
            <button
              type="button"
              onClick={() => setSidebarOpen((open) => !open)}
              aria-label="Toggle sidebar"
              aria-expanded={sidebarOpen}
              className="hidden rounded-md p-1.5 text-text-secondary hover:bg-fg/10 hover:text-fg md:inline-flex"
            >
              <svg
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth={1.5}
                strokeLinecap="round"
                className="h-5 w-5"
                aria-hidden="true"
              >
                <path d="M4 6h16M4 12h16M4 18h16" />
              </svg>
            </button>
          )}
          <Logo className="h-7 w-7 text-primary" />
          <p className="text-base font-semibold tracking-tight text-fg">
            Soul Server
          </p>
        </div>
        <UserMenu />
      </header>

      <div className="flex min-h-0 flex-1">
        {canAccessAdmin && sidebarOpen && <Nav can={can} />}
        <main className="min-w-0 flex-1 overflow-y-auto p-4 sm:p-6">
          {canAccessAdmin ? <Outlet /> : <NoAdminAccess />}
        </main>
      </div>

      {canAccessAdmin && <MobileNav can={can} />}
    </div>
  );
}
