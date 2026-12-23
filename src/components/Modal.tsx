import { useEffect, useRef } from "preact/hooks";
import type { ComponentChildren } from "preact";

/**
 * Bare in-app modal: centered card over a dim backdrop. Esc or a backdrop
 * click invokes `onCancel`. Presentational only — callers supply the body and
 * footer. For confirm/prompt flows use the `useDialogs()` service instead.
 */
export function Modal(props: {
  open: boolean;
  title: string;
  onCancel: () => void;
  children: ComponentChildren;
  footer: ComponentChildren;
  /** A wider card (forms with a table, e.g. the split editor). */
  wide?: boolean;
}) {
  const cardRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!props.open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        props.onCancel();
      }
    };
    document.addEventListener("keydown", onKey, true);
    return () => document.removeEventListener("keydown", onKey, true);
  }, [props.open]);

  if (!props.open) return null;
  return (
    <div class="modal-overlay" onMouseDown={props.onCancel}>
      <div
        class={`modal-card${props.wide ? " modal-wide" : ""}`}
        role="dialog"
        aria-modal="true"
        aria-label={props.title}
        ref={cardRef}
        onMouseDown={(e) => e.stopPropagation()}
      >
        <header class="modal-head">{props.title}</header>
        <div class="modal-body">{props.children}</div>
        <footer class="modal-foot">{props.footer}</footer>
      </div>
    </div>
  );
}
