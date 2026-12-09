// The one themed dialog primitive for the admin console: a dimmed overlay
// and a centered card on --card. Pure chrome; callers decide what goes
// inside (a form, a confirmation, ...). Closes on Escape or a click on the
// overlay itself (not a click that bubbles up from inside the card), and
// focuses the first focusable control on mount.
import { useEffect, useId, useRef, type ReactNode } from "react";
import { useT } from "../i18n";

interface ModalProps {
  title: string;
  onClose: () => void;
  children: ReactNode;
}

const FOCUSABLE_SELECTOR = "input, select, textarea, button";

export default function Modal({ title, onClose, children }: ModalProps) {
  const { t } = useT();
  // Focus is scoped to the content area, not the whole card: the card also
  // contains the header's Close (X) button, which comes first in DOM order
  // and would otherwise win the "first focusable control" query.
  const contentRef = useRef<HTMLDivElement>(null);
  const titleId = useId();

  useEffect(() => {
    const first = contentRef.current?.querySelector<HTMLElement>(FOCUSABLE_SELECTOR);
    first?.focus();
  }, []);

  useEffect(() => {
    function handleKeyDown(event: KeyboardEvent) {
      if (event.key === "Escape") {
        onClose();
      }
    }
    document.addEventListener("keydown", handleKeyDown);
    return () => document.removeEventListener("keydown", handleKeyDown);
  }, [onClose]);

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
      onClick={(event) => {
        if (event.target === event.currentTarget) {
          onClose();
        }
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="max-h-[85vh] w-full max-w-md overflow-y-auto rounded-lg border border-border bg-card p-6 shadow-xl"
      >
        <div className="flex items-start justify-between gap-4">
          <h2 id={titleId} className="text-lg font-semibold text-fg">
            {title}
          </h2>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("common.close")}
            className="shrink-0 rounded-md p-1 text-text-secondary hover:bg-muted hover:text-fg"
          >
            <svg
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth={1.5}
              strokeLinecap="round"
              className="h-5 w-5"
              aria-hidden="true"
            >
              <path d="M6 6l12 12M18 6L6 18" />
            </svg>
          </button>
        </div>
        <div ref={contentRef} className="mt-4">
          {children}
        </div>
      </div>
    </div>
  );
}
