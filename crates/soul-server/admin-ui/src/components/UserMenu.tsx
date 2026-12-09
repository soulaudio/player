// The top-right account control: an avatar button that opens a dropdown with
// the signed-in identity, an appearance (theme) switch, a language switch, and
// the account actions (change password, sign out). Closes on an outside click
// or Escape.
import { useEffect, useRef, useState } from "react";
import { logout, useAuth } from "../auth";
import { LOCALES, LOCALE_LABELS, useT } from "../i18n";
import {
  getThemePref,
  setThemePref,
  type ThemePref,
} from "../theme";
import ChangePasswordDialog from "./ChangePasswordDialog";

const THEME_OPTIONS: { value: ThemePref; labelKey: string }[] = [
  { value: "system", labelKey: "account.themeSystem" },
  { value: "light", labelKey: "account.themeLight" },
  { value: "dark", labelKey: "account.themeDark" },
];

function initials(name: string | null): string {
  const trimmed = (name ?? "").trim();
  if (!trimmed) {
    return "?";
  }
  return trimmed.slice(0, 2).toUpperCase();
}

function roleLabel(caps: Set<string>, t: (key: string) => string): string {
  if (caps.has("*")) {
    return t("account.administrator");
  }
  const shown = [...caps];
  return shown.length > 0 ? shown.join(" · ") : t("account.noAccess");
}

export default function UserMenu() {
  const { t, locale, setLocale } = useT();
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
    "flex w-full items-center rounded-lg px-3 py-2 text-left text-sm text-fg hover:bg-fg/10";

  return (
    <div ref={containerRef} className="relative shrink-0">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={t("account.menu")}
        className="flex h-9 w-9 items-center justify-center rounded-full bg-primary text-sm font-semibold text-bg outline-none ring-offset-2 ring-offset-bg focus-visible:ring-2 focus-visible:ring-accent"
      >
        {initials(username)}
      </button>

      {open && (
        <div
          role="menu"
          className="absolute right-0 top-full z-50 mt-2 w-64 rounded-lg border border-border bg-card p-1.5 shadow-lg"
        >
          <div className="flex items-center gap-3 px-3 py-2">
            <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-primary text-sm font-semibold text-bg">
              {initials(username)}
            </span>
            <div className="min-w-0">
              <p className="truncate text-sm font-semibold text-fg">
                {username ?? t("account.signedIn")}
              </p>
              <p className="truncate text-xs text-text-secondary">
                {roleLabel(caps, t)}
              </p>
            </div>
          </div>

          <div className="my-1 border-t border-border" />

          <div className="px-3 py-2">
            <p className="mb-1.5 text-xs font-medium text-text-secondary">
              {t("account.appearance")}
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
                      ? "bg-primary text-bg"
                      : "text-text-secondary hover:bg-fg/10"
                  }`}
                >
                  {t(option.labelKey)}
                </button>
              ))}
            </div>
          </div>

          <div className="px-3 py-2">
            <p className="mb-1.5 text-xs font-medium text-text-secondary">
              {t("account.language")}
            </p>
            <div className="flex flex-wrap gap-1">
              {LOCALES.map((option) => (
                <button
                  key={option}
                  type="button"
                  onClick={() => setLocale(option)}
                  aria-pressed={locale === option}
                  className={`rounded-md px-2 py-1 text-xs font-medium ${
                    locale === option
                      ? "bg-primary text-bg"
                      : "text-text-secondary hover:bg-fg/10"
                  }`}
                >
                  {LOCALE_LABELS[option]}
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
            {t("account.changePassword")}
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={logout}
            className={itemClass}
          >
            {t("account.signOut")}
          </button>
        </div>
      )}

      {showChangePassword && (
        <ChangePasswordDialog onClose={() => setShowChangePassword(false)} />
      )}
    </div>
  );
}
