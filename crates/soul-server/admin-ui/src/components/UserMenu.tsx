// The top-right account control: an avatar button that opens a dropdown with
// the signed-in identity, an appearance (theme) switch, and the account
// actions (change password, sign out). Closes on an outside click or Escape.
import { useEffect, useRef, useState } from "react";
import { logout, useAuth } from "../auth";
import {
  getThemePref,
  setThemePref,
  type ThemePref,
} from "../theme";
import ChangePasswordDialog from "./ChangePasswordDialog";

const THEME_OPTIONS: { value: ThemePref; label: string }[] = [
  { value: "system", label: "System" },
  { value: "light", label: "Light" },
  { value: "dark", label: "Dark" },
];

function initials(name: string | null): string {
  const trimmed = (name ?? "").trim();
  if (!trimmed) {
    return "?";
  }
  return trimmed.slice(0, 2).toUpperCase();
}

function roleLabel(caps: Set<string>): string {
  if (caps.has("*")) {
    return "Administrator";
  }
  const shown = [...caps];
  return shown.length > 0 ? shown.join(" · ") : "No access";
}

export default function UserMenu() {
  const { username, caps } = useAuth();
  const [open, setOpen] = useState(false);
  const [showChangePassword, setShowChangePassword] = useState(false);
  const [theme, setTheme] = useState<ThemePref>(() => getThemePref());
  const containerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) {
      return;
    }
    function onPointerDown(event: MouseEvent) {
      if (!containerRef.current?.contains(event.target as Node)) {
        setOpen(false);
      }
    }
    function onKeyDown(event: KeyboardEvent) {
      if (event.key === "Escape") {
        setOpen(false);
      }
    }
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [open]);

  function chooseTheme(value: ThemePref) {
    setTheme(value);
    setThemePref(value);
  }

  const itemClass =
    "flex w-full items-center rounded-lg px-3 py-2 text-left text-sm text-fg hover:bg-muted";

  return (
    <div ref={containerRef} className="relative shrink-0">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label="Account menu"
        className="flex h-9 w-9 items-center justify-center rounded-full bg-accent text-sm font-semibold text-accent-foreground outline-none ring-offset-2 ring-offset-bg focus-visible:ring-2 focus-visible:ring-accent"
      >
        {initials(username)}
      </button>

      {open && (
        <div
          role="menu"
          className="absolute right-0 top-full z-50 mt-2 w-64 rounded-xl border border-border bg-card p-1.5 shadow-xl"
        >
          <div className="flex items-center gap-3 px-3 py-2">
            <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-accent text-sm font-semibold text-accent-foreground">
              {initials(username)}
            </span>
            <div className="min-w-0">
              <p className="truncate text-sm font-semibold text-fg">
                {username ?? "Signed in"}
              </p>
              <p className="truncate text-xs text-text-secondary">
                {roleLabel(caps)}
              </p>
            </div>
          </div>

          <div className="my-1 border-t border-border" />

          <div className="px-3 py-2">
            <p className="mb-1.5 text-xs font-medium text-text-secondary">
              Appearance
            </p>
            <div className="flex gap-1 rounded-lg border border-border p-0.5">
              {THEME_OPTIONS.map((option) => (
                <button
                  key={option.value}
                  type="button"
                  onClick={() => chooseTheme(option.value)}
                  aria-pressed={theme === option.value}
                  className={`flex-1 rounded-md px-2 py-1 text-xs font-medium ${
                    theme === option.value
                      ? "bg-accent text-accent-foreground"
                      : "text-text-secondary hover:bg-muted"
                  }`}
                >
                  {option.label}
                </button>
              ))}
            </div>
          </div>

          <div className="my-1 border-t border-border" />

          <button
            type="button"
            role="menuitem"
            onClick={() => {
              setOpen(false);
              setShowChangePassword(true);
            }}
            className={itemClass}
          >
            Change password
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={logout}
            className={itemClass}
          >
            Sign out
          </button>
        </div>
      )}

      {showChangePassword && (
        <ChangePasswordDialog onClose={() => setShowChangePassword(false)} />
      )}
    </div>
  );
}
