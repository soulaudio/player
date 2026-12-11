// The top-right account control: an avatar button that opens a dropdown with
// the signed-in identity, an appearance (theme) switch with icons, a flag-led
// language dropdown, and the account actions (change password, sign out).
// Closes on an outside click or Escape.
import { useEffect, useRef, useState } from "react";
import { logout, useAuth } from "../auth";
import { LOCALES, LOCALE_LABELS, useT } from "../i18n";
import {
  getThemePref,
  setThemePref,
  type ThemePref,
} from "../theme";
import ChangePasswordDialog from "./ChangePasswordDialog";
import Flag from "./Flag";

const ICON_PROPS = {
  viewBox: "0 0 24 24",
  fill: "none",
  stroke: "currentColor",
  strokeWidth: 1.5,
  strokeLinecap: "round" as const,
  strokeLinejoin: "round" as const,
  "aria-hidden": true,
};

function ThemeIcon({ kind, className }: { kind: ThemePref; className: string }) {
  if (kind === "light") {
    return (
      <svg {...ICON_PROPS} className={className}>
        <circle cx="12" cy="12" r="4" />
        <path d="M12 2v2M12 20v2M2 12h2M20 12h2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M19.1 4.9l-1.4 1.4M6.3 17.7l-1.4 1.4" />
      </svg>
    );
  }
  if (kind === "dark") {
    return (
      <svg {...ICON_PROPS} className={className}>
        <path d="M21 12.8A8 8 0 1 1 11.2 3a6 6 0 0 0 9.8 9.8Z" />
      </svg>
    );
  }
  return (
    <svg {...ICON_PROPS} className={className}>
      <rect x="3" y="4" width="18" height="12" rx="1.5" />
      <path d="M8 20h8M12 16v4" />
    </svg>
  );
}

function ChevronIcon({ className }: { className: string }) {
  return (
    <svg {...ICON_PROPS} className={className}>
      <path d="M6 9l6 6 6-6" />
    </svg>
  );
}

function CheckIcon({ className }: { className: string }) {
  return (
    <svg {...ICON_PROPS} className={className}>
      <path d="M5 12.5l4.5 4.5L19 6.5" />
    </svg>
  );
}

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
  const [langOpen, setLangOpen] = useState(false);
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
        setLangOpen(false);
      }
    }
    function onKeyDown(event: KeyboardEvent) {
      if (event.key === "Escape") {
        setOpen(false);
        setLangOpen(false);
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
    "flex w-full items-center rounded px-3 py-2 text-left text-sm text-fg hover:bg-fg/10";

  return (
    <div ref={containerRef} className="relative shrink-0">
      <button
        type="button"
        onClick={() => {
          setOpen((v) => !v);
          setLangOpen(false);
        }}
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
          className="absolute right-0 top-full z-50 mt-2 w-64 rounded border border-border bg-card p-1.5 shadow-lg"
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
            <div className="flex gap-1 rounded border border-border p-0.5">
              {THEME_OPTIONS.map((option) => (
                <button
                  key={option.value}
                  type="button"
                  onClick={() => chooseTheme(option.value)}
                  aria-pressed={theme === option.value}
                  className={`flex flex-1 flex-col items-center gap-1 rounded-[3px] px-2 py-1.5 text-[11px] font-medium ${
                    theme === option.value
                      ? "bg-primary text-bg"
                      : "text-text-secondary hover:bg-fg/10"
                  }`}
                >
                  <ThemeIcon kind={option.value} className="h-4 w-4" />
                  {t(option.labelKey)}
                </button>
              ))}
            </div>
          </div>

          <div className="px-3 py-2">
            <p className="mb-1.5 text-xs font-medium text-text-secondary">
              {t("account.language")}
            </p>
            <div className="relative">
              <button
                type="button"
                onClick={() => setLangOpen((v) => !v)}
                aria-haspopup="listbox"
                aria-expanded={langOpen}
                aria-label={t("account.language")}
                className="flex w-full items-center gap-2 rounded border border-border px-2.5 py-1.5 text-sm text-fg hover:bg-fg/10"
              >
                <Flag locale={locale} className="h-3.5 w-5 shrink-0" />
                <span className="flex-1 text-left">{LOCALE_LABELS[locale]}</span>
                <ChevronIcon
                  className={`h-4 w-4 shrink-0 text-text-secondary transition-transform ${
                    langOpen ? "rotate-180" : ""
                  }`}
                />
              </button>
              {langOpen && (
                <div
                  role="listbox"
                  className="absolute left-0 right-0 top-full z-10 mt-1 rounded border border-border bg-card p-1 shadow-lg"
                >
                  {LOCALES.map((option) => (
                    <button
                      key={option}
                      type="button"
                      role="option"
                      aria-selected={locale === option}
                      onClick={() => {
                        setLocale(option);
                        setLangOpen(false);
                      }}
                      className={`flex w-full items-center gap-2 rounded-[3px] px-2.5 py-1.5 text-sm hover:bg-fg/10 ${
                        locale === option
                          ? "font-medium text-fg"
                          : "text-text-secondary"
                      }`}
                    >
                      <Flag locale={option} className="h-3.5 w-5 shrink-0" />
                      <span className="flex-1 text-left">
                        {LOCALE_LABELS[option]}
                      </span>
                      {locale === option && (
                        <CheckIcon className="h-4 w-4 shrink-0 text-primary" />
                      )}
                    </button>
                  ))}
                </div>
              )}
            </div>
          </div>

          <div className="my-1 border-t border-border" />

          <button
            type="button"
            role="menuitem"
            onClick={() => {
              setOpen(false);
              setLangOpen(false);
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
