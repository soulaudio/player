// The bottom tab bar for narrow viewports: the same capability-gated sections
// as the desktop sidebar, laid out as evenly-spaced tabs pinned to the bottom.
// Hidden at md and up (the sidebar takes over there).
import { NavLink } from "react-router-dom";
import { NAV_ENTRIES } from "../nav";
import type { Capability } from "../types";
import { ICONS } from "./Nav";

interface MobileNavProps {
  can: (cap: Capability) => boolean;
}

export default function MobileNav({ can }: MobileNavProps) {
  const items = NAV_ENTRIES.filter((entry) => entry.caps.some(can));

  if (items.length === 0) {
    return null;
  }

  return (
    <nav
      aria-label="Admin sections"
      className="flex shrink-0 border-t border-border bg-card md:hidden"
    >
      {items.map((item) => (
        <NavLink
          key={item.path}
          to={item.path}
          end={item.end}
          className={({ isActive }) =>
            `flex flex-1 flex-col items-center gap-1 py-2.5 text-[11px] font-medium ${
              isActive ? "text-primary" : "text-text-secondary"
            }`
          }
        >
          {ICONS[item.icon]}
          {item.label}
        </NavLink>
      ))}
    </nav>
  );
}
