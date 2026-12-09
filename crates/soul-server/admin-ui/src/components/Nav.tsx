// The persistent left nav for the authenticated shell. Items are
// capability-gated: a user only sees the sections their token's scope can
// actually use (the server still enforces this per command; this is UX
// only). The active item's tick mark echoes the level-meter motif on the
// login page, a small nod to the signal-path idea the rest of the product
// is built around. The section list itself (paths, labels, capability
// gates) lives in ../nav so AppLayout and main.tsx share the same source.
import type { ReactNode } from "react";
import { NavLink } from "react-router-dom";
import { useT } from "../i18n";
import { NAV_ENTRIES, type NavIconKey } from "../nav";
import type { Capability } from "../types";

const ICON_PROPS = {
  viewBox: "0 0 24 24",
  fill: "none",
  stroke: "currentColor",
  strokeWidth: 1.5,
  strokeLinecap: "round" as const,
  strokeLinejoin: "round" as const,
};

function DashboardIcon() {
  return (
    <svg {...ICON_PROPS} className="h-[18px] w-[18px]" aria-hidden="true">
      <path d="M6 16v-4M12 16V7M18 16v-7" />
    </svg>
  );
}

function UsersIcon() {
  return (
    <svg {...ICON_PROPS} className="h-[18px] w-[18px]" aria-hidden="true">
      <circle cx="9" cy="8" r="3" />
      <path d="M3.5 19a5.5 5.5 0 0 1 11 0" />
      <circle cx="17" cy="9" r="2.5" />
      <path d="M15.5 19a4.5 4.5 0 0 1 5.3-4.4" />
    </svg>
  );
}

function LibraryIcon() {
  return (
    <svg {...ICON_PROPS} className="h-[18px] w-[18px]" aria-hidden="true">
      <circle cx="12" cy="12" r="8" />
      <circle cx="12" cy="12" r="2" />
    </svg>
  );
}

export const ICONS: Record<NavIconKey, ReactNode> = {
  dashboard: <DashboardIcon />,
  users: <UsersIcon />,
  library: <LibraryIcon />,
};

interface NavProps {
  can: (cap: Capability) => boolean;
}

/** The capability-gated section list for the authenticated shell. */
export default function Nav({ can }: NavProps) {
  const { t } = useT();
  const items = NAV_ENTRIES.filter((entry) => entry.caps.some(can));

  if (items.length === 0) {
    return null;
  }

  return (
    <nav
      aria-label={t("nav.sections")}
      className="hidden w-56 shrink-0 flex-col gap-0.5 p-4 md:flex"
    >
      {items.map((item) => (
        <NavLink
          key={item.path}
          to={item.path}
          end={item.end}
          className={({ isActive }) =>
            `relative flex shrink-0 items-center gap-2.5 rounded-md px-3 py-2 text-[15px] font-medium transition-colors ${
              isActive
                ? "text-primary"
                : "text-text-secondary hover:bg-fg/10 hover:text-fg"
            }`
          }
        >
          {({ isActive }) => (
            <>
              <span
                aria-hidden="true"
                className={`absolute left-0 top-1/2 h-4 w-[3px] -translate-y-1/2 rounded-full bg-primary transition-opacity ${
                  isActive ? "opacity-100" : "opacity-0"
                }`}
              />
              {ICONS[item.icon]}
              {t(item.labelKey)}
            </>
          )}
        </NavLink>
      ))}
    </nav>
  );
}
