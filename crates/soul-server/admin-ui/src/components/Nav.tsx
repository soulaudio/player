// The persistent left nav for the authenticated shell. Items are
// capability-gated: a user only sees the sections their token's scope can
// actually use (the server still enforces this per command; this is UX
// only). The active item's tick mark echoes the level-meter motif on the
// login page, a small nod to the signal-path idea the rest of the product
// is built around. The section list itself (paths, labels, capability
// gates) lives in ../nav so AppLayout and main.tsx share the same source.
import type { ReactNode } from "react";
import { NavLink } from "react-router-dom";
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

const ICONS: Record<NavIconKey, ReactNode> = {
  dashboard: <DashboardIcon />,
  users: <UsersIcon />,
  library: <LibraryIcon />,
};

interface NavProps {
  can: (cap: Capability) => boolean;
}

/** The capability-gated section list for the authenticated shell. */
export default function Nav({ can }: NavProps) {
  const items = NAV_ENTRIES.filter((entry) => entry.caps.some(can));

  if (items.length === 0) {
    return null;
  }

  return (
    <nav
      aria-label="Admin sections"
      className="flex gap-1 overflow-x-auto border-b border-border p-2 md:w-56 md:shrink-0 md:flex-col md:gap-0.5 md:overflow-visible md:border-b-0 md:border-r md:p-4"
    >
      {items.map((item) => (
        <NavLink
          key={item.path}
          to={item.path}
          end={item.end}
          className={({ isActive }) =>
            `relative flex shrink-0 items-center gap-2.5 rounded-lg px-3 py-2 text-sm font-medium transition-colors ${
              isActive
                ? "bg-muted text-fg"
                : "text-text-secondary hover:bg-muted hover:text-fg"
            }`
          }
        >
          {({ isActive }) => (
            <>
              <span
                aria-hidden="true"
                className={`absolute left-0 top-1/2 h-4 w-[3px] -translate-y-1/2 rounded-full bg-accent transition-opacity ${
                  isActive ? "opacity-100" : "opacity-0"
                }`}
              />
              {ICONS[item.icon]}
              {item.label}
            </>
          )}
        </NavLink>
      ))}
    </nav>
  );
}
