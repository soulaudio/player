import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { createBrowserRouter, RouterProvider } from "react-router-dom";
import "./theme.css";
import App from "./App";
import RequireAuth from "./components/RequireAuth";
import Login from "./pages/Login";

const router = createBrowserRouter(
  [
    { path: "/login", element: <Login /> },
    {
      element: <RequireAuth />,
      children: [{ path: "/", element: <App /> }],
    },
  ],
  { basename: "/admin" },
);

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <RouterProvider router={router} />
  </StrictMode>,
);
