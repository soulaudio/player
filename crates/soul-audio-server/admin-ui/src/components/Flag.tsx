// Small inline flag marks for the language switcher. Drawn as SVG rather than
// emoji because Windows browsers do not ship emoji flag glyphs (they fall back
// to two-letter codes); these render identically everywhere. Simplified but
// recognizable, on a 20x14 rounded rect.
import { useId } from "react";
import type { Locale } from "../i18n";

function paint(locale: Locale) {
  switch (locale) {
    case "de":
      return (
        <>
          <rect width="20" height="14" fill="#000000" />
          <rect y="4.67" width="20" height="4.66" fill="#DD0000" />
          <rect y="9.33" width="20" height="4.67" fill="#FFCE00" />
        </>
      );
    case "es":
      return (
        <>
          <rect width="20" height="14" fill="#AA151B" />
          <rect y="3.5" width="20" height="7" fill="#F1BF00" />
        </>
      );
    case "zh":
      return (
        <>
          <rect width="20" height="14" fill="#DE2910" />
          <path d="M5 1.5 L6.76 6.93 L2.15 3.57 L7.85 3.57 L3.24 6.93 Z" fill="#FFDE00" />
        </>
      );
    case "cs":
      return (
        <>
          <rect width="20" height="7" fill="#FFFFFF" />
          <rect y="7" width="20" height="7" fill="#D7141A" />
          <path d="M0 0 L10 7 L0 14 Z" fill="#11457E" />
        </>
      );
    default:
      // English: a simplified Union Jack.
      return (
        <>
          <rect width="20" height="14" fill="#012169" />
          <path d="M0 0 L20 14 M20 0 L0 14" stroke="#FFFFFF" strokeWidth="3" />
          <path d="M0 0 L20 14 M20 0 L0 14" stroke="#C8102E" strokeWidth="1.2" />
          <path d="M10 0 V14 M0 7 H20" stroke="#FFFFFF" strokeWidth="4" />
          <path d="M10 0 V14 M0 7 H20" stroke="#C8102E" strokeWidth="2.4" />
        </>
      );
  }
}

export default function Flag({
  locale,
  className,
}: {
  locale: Locale;
  className?: string;
}) {
  const clip = useId();
  return (
    <svg
      viewBox="0 0 20 14"
      className={className}
      role="img"
      aria-hidden="true"
      preserveAspectRatio="xMidYMid slice"
    >
      <defs>
        <clipPath id={clip}>
          <rect width="20" height="14" rx="2" />
        </clipPath>
      </defs>
      <g clipPath={`url(#${clip})`}>{paint(locale)}</g>
    </svg>
  );
}
