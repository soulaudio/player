// A role-preset-first capability editor. Nothing role-shaped is ever sent
// over the wire (the server only knows `Capability[]`); "Admin" / "Uploader"
// / "Member" are a client-side shortcut that expands to a capability set on
// selection. "Custom" reveals the five raw capabilities as checkboxes,
// following the same "plain language first, literal wire token underneath"
// idiom the Users table's capability badges already use.
import { useState } from "react";
import { useT } from "../i18n";
import type { Capability } from "../types";

type Role = "admin" | "uploader" | "member" | "custom";

const ROLE_CAPS: Record<Exclude<Role, "custom">, Capability[]> = {
  admin: ["*"],
  uploader: ["stream", "library:upload"],
  member: ["stream"],
};

const ROLE_LABEL_KEYS: Record<Role, string> = {
  admin: "caps.roleAdmin",
  uploader: "caps.roleUploader",
  member: "caps.roleMember",
  custom: "caps.roleCustom",
};

const ROLE_ORDER: Role[] = ["admin", "uploader", "member", "custom"];

/** Every capability a user account can hold, in the order the picker shows them. */
export const ALL_CAPABILITIES: Capability[] = [
  "stream",
  "library:upload",
  "library:manage",
  "users:manage",
  "*",
];

// `labelKey` resolves through `t()`; `hint` is the literal wire token the
// server actually understands, shown in mono and never translated.
const CAPABILITY_COPY: Record<Capability, { labelKey: string; hint: string }> = {
  stream: { labelKey: "caps.stream", hint: "stream" },
  "library:upload": { labelKey: "caps.upload", hint: "library:upload" },
  "library:manage": { labelKey: "caps.manage", hint: "library:manage" },
  "users:manage": { labelKey: "caps.users", hint: "users:manage" },
  "*": { labelKey: "caps.all", hint: "*" },
};

function sameCapSet(a: Capability[], b: Capability[]): boolean {
  if (a.length !== b.length) {
    return false;
  }
  const bSet = new Set(b);
  return a.every((cap) => bSet.has(cap));
}

function deriveRole(caps: Capability[]): Role {
  for (const role of Object.keys(ROLE_CAPS) as Exclude<Role, "custom">[]) {
    if (sameCapSet(ROLE_CAPS[role], caps)) {
      return role;
    }
  }
  return "custom";
}

/** Re-sorts a capability set into the picker's canonical display order. */
function canonicalOrder(caps: Capability[]): Capability[] {
  return ALL_CAPABILITIES.filter((cap) => caps.includes(cap));
}

interface CapabilityPickerProps {
  value: Capability[];
  onChange: (caps: Capability[]) => void;
}

/**
 * Role preset segmented control plus a custom multi-select, controlled by
 * `value`/`onChange`. The role itself is tracked as separate local state
 * (not re-derived from `value` on every render) so that editing a single
 * checkbox always flips the control to "Custom", even on the rare case
 * where the resulting set happens to match another preset exactly.
 */
export default function CapabilityPicker({ value, onChange }: CapabilityPickerProps) {
  const { t } = useT();
  const [role, setRole] = useState<Role>(() => deriveRole(value));
  const hasWildcard = value.includes("*");

  function selectRole(next: Role) {
    setRole(next);
    if (next !== "custom") {
      onChange(ROLE_CAPS[next]);
    }
  }

  function toggleCapability(cap: Capability) {
    const next = value.includes(cap)
      ? value.filter((c) => c !== cap)
      : [...value, cap];
    setRole("custom");
    onChange(canonicalOrder(next));
  }

  return (
    <div className="flex flex-col gap-3">
      <div
        role="radiogroup"
        aria-label={t("caps.role")}
        className="flex flex-wrap gap-2"
      >
        {ROLE_ORDER.map((candidate) => {
          const selected = role === candidate;
          return (
            <button
              key={candidate}
              type="button"
              role="radio"
              aria-checked={selected}
              onClick={() => selectRole(candidate)}
              className={`rounded-lg border px-3 py-1.5 text-sm font-medium transition-colors ${
                selected
                  ? "border-accent bg-accent text-accent-foreground"
                  : "border-border text-text-secondary hover:bg-muted hover:text-fg"
              }`}
            >
              {t(ROLE_LABEL_KEYS[candidate])}
            </button>
          );
        })}
      </div>

      {role === "custom" && (
        <>
          <div className="overflow-hidden rounded-lg border border-border">
            {ALL_CAPABILITIES.map((cap, index) => {
              const checked = value.includes(cap);
              const supersededByWildcard = cap !== "*" && hasWildcard;
              const copy = CAPABILITY_COPY[cap];
              return (
                <label
                  key={cap}
                  className={`flex items-center gap-3 px-3 py-2.5 ${
                    index > 0 ? "border-t border-border" : ""
                  } ${supersededByWildcard ? "opacity-50" : ""}`}
                >
                  <input
                    type="checkbox"
                    checked={checked}
                    disabled={supersededByWildcard}
                    onChange={() => toggleCapability(cap)}
                    style={{ accentColor: "var(--accent)" }}
                    className="h-4 w-4 shrink-0"
                  />
                  <span className="flex flex-col">
                    <span className="text-sm text-fg">{t(copy.labelKey)}</span>
                    <span className="font-mono text-[11px] text-text-secondary">
                      {copy.hint}
                    </span>
                  </span>
                </label>
              );
            })}
          </div>
          {hasWildcard && (
            <p className="text-xs text-text-secondary">
              {t("caps.allSupersedes")}
            </p>
          )}
        </>
      )}
    </div>
  );
}
