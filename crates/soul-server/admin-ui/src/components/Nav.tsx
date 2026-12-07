// The persistent left nav for the authenticated shell. Items are
// capability-gated: a user only sees the sections their token's scope can
// actually use (the server still enforces this per command; this is UX
// only). The active item's tick mark echoes the level-meter motif on the
// login page, a small nod to the signal-path idea the rest of the product
// is built around.
import type { ReactNode } from "react";
import { NavLink } from "react-router-dom";
import type { Capability } from "../types";

interface NavEntry {
  to: string;
  label: string;
  end?: boolean;
  caps: Capability[];
  icon: ReactNode;
}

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

const NAV_ENTRIES: NavEntry[] = [
  {
    to: "/",
    label: "Dashboard",
    end: true,
    caps: ["library:manage"],
    icon: <DashboardIcon />,
  },
  {
    to: "/users",
    label: "Users",
    caps: ["users:manage"],
    icon: <UsersIcon />,
  },
  {
    to: "/library",
    label: "Library",
    caps: ["library:manage", "library:upload"],
    icon: <LibraryIcon />,
  },
];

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
          key={item.to}
          to={item.to}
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
              {item.icon}
              {item.label}
            </>
          )}
        </NavLink>
      ))}
    </nav>
  );
}
