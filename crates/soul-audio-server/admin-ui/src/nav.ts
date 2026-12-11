// The single source of truth for the admin shell's nav sections: which
// sections exist, which capability gates each one, and (as an icon key
// rather than JSX, so this stays a plain module with no React/JSX
// dependency) which glyph it uses. AppLayout derives whether the
// signed-in caller has ANY admin access from this list, Nav filters it
// per-caller to build the sidebar, and main.tsx's index route uses it to
// decide where "/" should land for a caller who lacks library:manage.
import type { Capability } from "./types";

export type NavIconKey = "dashboard" | "users" | "library";

export interface NavEntry {
  path: string;
  /** i18n key for the section label; resolved through `t()` at render. */
  labelKey: string;
  /** Matches react-router's NavLink `end` prop: true for exact-only match. */
  end?: boolean;
  icon: NavIconKey;
  caps: Capability[];
}

export const NAV_ENTRIES: NavEntry[] = [
  {
    path: "/",
    labelKey: "nav.dashboard",
    end: true,
    icon: "dashboard",
    caps: ["library:manage"],
  },
  {
    path: "/users",
    labelKey: "nav.users",
    icon: "users",
    caps: ["users:manage"],
  },
  {
    path: "/library",
    labelKey: "nav.library",
    icon: "library",
    caps: ["library:manage", "library:upload"],
  },
];

/** True when the caller holds at least one capability gating any section. */
export function hasAdminAccess(can: (cap: Capability) => boolean): boolean {
  return NAV_ENTRIES.some((entry) => entry.caps.some(can));
}

/**
 * The path of the first nav entry the caller can reach, in `NAV_ENTRIES`
 * order, or null when none are permitted. Used both to filter the sidebar
 * and to pick a landing route for "/" when the caller lacks library:manage.
 */
export function firstPermittedPath(
  can: (cap: Capability) => boolean,
): string | null {
  const entry = NAV_ENTRIES.find((candidate) => candidate.caps.some(can));
  return entry ? entry.path : null;
}
