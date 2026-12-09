// Guards that every locale stays a faithful mirror of the English source of
// truth: the same key set (no missing keys, no stray ones) and the same
// {placeholder} tokens in each message (so a translation can never silently
// drop a {name}/{version}/{path} interpolation the UI depends on).
import { describe, expect, it } from "vitest";
import cs from "./locales/cs";
import de from "./locales/de";
import en from "./locales/en";
import es from "./locales/es";
import zh from "./locales/zh";
import type { Catalog } from "./index";

const OTHER_LOCALES: Record<string, Catalog> = { de, es, zh, cs };

function placeholders(message: string): string[] {
  const matches = message.match(/\{(\w+)\}/g) ?? [];
  return [...matches].sort();
}

const enKeys = Object.keys(en).sort();

describe.each(Object.entries(OTHER_LOCALES))("%s catalog", (_name, catalog) => {
  it("has exactly the same keys as the English source", () => {
    expect(Object.keys(catalog).sort()).toEqual(enKeys);
  });

  it("keeps the same {placeholder} tokens in every message", () => {
    for (const key of enKeys) {
      expect({ key, tokens: placeholders(catalog[key] ?? "") }).toEqual({
        key,
        tokens: placeholders(en[key]),
      });
    }
  });
});
