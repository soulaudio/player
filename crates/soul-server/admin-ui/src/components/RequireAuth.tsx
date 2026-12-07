import { Navigate, Outlet } from "react-router-dom";
import { useAuth } from "../auth";

/**
 * Route guard for everything that needs a signed-in session. Tokens are
 * in-memory only (see api.ts), so a full page reload always lands here
 * unauthenticated and bounces to /login; that is the accepted v1 behavior.
 */
export default function RequireAuth() {
  const { isAuthed } = useAuth();

  if (!isAuthed) {
    return <Navigate to="/login" replace />;
  }

  return <Outlet />;
}
