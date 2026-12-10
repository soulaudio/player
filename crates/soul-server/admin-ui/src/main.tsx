import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { createBrowserRouter, Navigate, RouterProvider } from "react-router-dom";
import "./theme.css";
import { useAuth } from "./auth";
import { initI18n } from "./i18n";
import { initTheme } from "./theme";
import AppLayout, { NoAdminAccess } from "./components/AppLayout";
import RequireAuth from "./components/RequireAuth";
import { firstPermittedPath } from "./nav";
import Dashboard from "./pages/Dashboard";
import Library from "./pages/Library";
import LibraryAlbum from "./pages/LibraryAlbum";
import LibraryTrack from "./pages/LibraryTrack";
import Login from "./pages/Login";
import Users from "./pages/Users";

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
            { path: "library", element: <Library /> },
            { path: "library/albums/:key", element: <LibraryAlbum /> },
            { path: "library/tracks/:id", element: <LibraryTrack /> },
          ],
        },
      ],
    },
  ],
  { basename: "/admin" },
);

initI18n();
initTheme();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <RouterProvider router={router} />
  </StrictMode>,
);
