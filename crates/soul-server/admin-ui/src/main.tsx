import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { createBrowserRouter, Navigate, RouterProvider } from "react-router-dom";
import "./theme.css";
import { useAuth } from "./auth";
import AppLayout, { NoAdminAccess } from "./components/AppLayout";
import RequireAuth from "./components/RequireAuth";
import { firstPermittedPath } from "./nav";
import Dashboard from "./pages/Dashboard";
import Login from "./pages/Login";
import Users from "./pages/Users";

/** Local stand-in for a section C4 will replace with a real page. */
function ComingSoon({ title }: { title: string }) {
  return (
    <div className="mx-auto max-w-md rounded-2xl border border-border bg-card p-8 text-center">
      <h1 className="text-lg font-semibold text-fg">{title}</h1>
      <p className="mt-2 text-sm text-text-secondary">
        This section is coming soon.
      </p>
    </div>
  );
}

/**
 * The index ("/") element. Dashboard requires library:manage, so a caller
 * without it (e.g. a users:manage-only admin) would hit AppLayout's 403
 * panel if "/" always rendered Dashboard; this redirects such a caller to
 * the first section their capabilities actually permit instead.
 *
 * No redirect loop: the only NAV_ENTRIES path gated on library:manage is
 * "/" itself, so `firstPermittedPath` can only return "/" when `can`
 * already satisfies the `library:manage` check above (which returns early).
 * A caller with no permitted section at all gets NoAdminAccess rendered
 * directly, never a <Navigate>, so there is nothing to loop.
 */
function IndexRedirect() {
  const { can } = useAuth();

  if (can("library:manage")) {
    return <Dashboard />;
  }

  const path = firstPermittedPath(can);
  return path ? <Navigate replace to={path} /> : <NoAdminAccess />;
}

const router = createBrowserRouter(
  [
    { path: "/login", element: <Login /> },
    {
      element: <RequireAuth />,
      children: [
        {
          path: "/",
          element: <AppLayout />,
          children: [
            { index: true, element: <IndexRedirect /> },
            { path: "users", element: <Users /> },
            { path: "library", element: <ComingSoon title="Library" /> },
          ],
        },
      ],
    },
  ],
  { basename: "/admin" },
);

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <RouterProvider router={router} />
  </StrictMode>,
);
