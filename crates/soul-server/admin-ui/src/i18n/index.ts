// Lean, dependency-free localization for the admin UI. A flat key -> string
// catalog per locale, a `translate()` with {param} interpolation, and a
// subscribable store so `useT()` re-renders the tree when the language changes.
// The supported languages mirror the desktop player's set 1:1 (en/de/es/zh/cs).
import { useSyncExternalStore } from "react";
import cs from "./locales/cs";
import de from "./locales/de";
import en from "./locales/en";
import es from "./locales/es";
import zh from "./locales/zh";

export type Locale = "en" | "de" | "es" | "zh" | "cs";

/** The supported locales, in menu order. Matches the desktop player 1:1. */
export const LOCALES: Locale[] = ["en", "de", "es", "zh", "cs"];

/** Human-readable, endonymic names for the language switcher. */
export const LOCALE_LABELS: Record<Locale, string> = {
  en: "English",
  de: "Deutsch",
  es: "Español",
  zh: "中文",
  cs: "Čeština",
};

/** A locale's full key -> string catalog. `en` is the source of truth. */
export type Catalog = Record<string, string>;

const CATALOGS: Record<Locale, Catalog> = { en, de, es, zh, cs };

const STORAGE_KEY = "soul-admin-locale";

function isLocale(value: string): value is Locale {
  return (LOCALES as string[]).includes(value);
}

function detect(): Locale {
  const saved = localStorage.getItem(STORAGE_KEY);
  if (saved && isLocale(saved)) {
    return saved;
  }
  const lang = (navigator.language || "en").slice(0, 2).toLowerCase();
  return isLocale(lang) ? lang : "en";
}

let current: Locale = detect();
const listeners = new Set<() => void>();

function notify(): void {
  for (const listener of listeners) {
    listener();
  }
}

/** The active locale. */
export function getLocale(): Locale {
  return current;
}

/** Switch and persist the active locale, re-rendering every `useT()` consumer. */
export function setLocale(locale: Locale): void {
  current = locale;
  localStorage.setItem(STORAGE_KEY, locale);
  document.documentElement.lang = locale;
  notify();
}

/**
 * Translate `key` in the active locale, falling back to English and then to the
 * key itself. `{name}` placeholders are filled from `params`.
 */
export function translate(
  key: string,
  params?: Record<string, string | number>,
): string {
  const message = CATALOGS[current][key] ?? CATALOGS.en[key] ?? key;
  if (!params) {
    return message;
  }
  return message.replace(/\{(\w+)\}/g, (_match, name: string) =>
    name in params ? String(params[name]) : `{${name}}`,
  );
}

function subscribe(onChange: () => void): () => void {
  listeners.add(onChange);
  return () => listeners.delete(onChange);
}

/** Apply the detected locale's `lang` attribute. Call once at startup. */
export function initI18n(): void {
  document.documentElement.lang = current;
}

/**
 * Hook exposing the translator plus the active locale and a setter. Re-renders
 * on a language change so the whole tree updates in place.
 */
export function useT(): {
  t: (key: string, params?: Record<string, string | number>) => string;
  locale: Locale;
  setLocale: (locale: Locale) => void;
} {
  const locale = useSyncExternalStore(subscribe, getLocale);
  return { t: translate, locale, setLocale };
}
