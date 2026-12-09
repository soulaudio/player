// Appearance preference for the admin UI. The brand palette in theme.css
// already defines light and dark via `prefers-color-scheme` plus explicit
// `:root[data-theme="light"|"dark"]` overrides, so switching themes is just a
// matter of setting (or clearing) `data-theme` on the document root. The chosen
// preference persists in localStorage; "system" clears it and follows the OS.
export type ThemePref = "system" | "light" | "dark";

const STORAGE_KEY = "soul-admin-theme";

/** The saved appearance preference, defaulting to following the OS. */
export function getThemePref(): ThemePref {
  const stored = localStorage.getItem(STORAGE_KEY);
  return stored === "light" || stored === "dark" ? stored : "system";
}

/** Applies a preference to the document root (without persisting it). */
export function applyTheme(pref: ThemePref): void {
  const root = document.documentElement;
  if (pref === "system") {
    root.removeAttribute("data-theme");
  } else {
    root.setAttribute("data-theme", pref);
  }
}

/** Persists and applies a preference. */
export function setThemePref(pref: ThemePref): void {
  if (pref === "system") {
    localStorage.removeItem(STORAGE_KEY);
  } else {
    localStorage.setItem(STORAGE_KEY, pref);
  }
  applyTheme(pref);
}

/** Applies the saved preference. Call once at startup. */
export function initTheme(): void {
  applyTheme(getThemePref());
}
