import { useEffect } from "preact/hooks";
import type { ComponentChildren } from "preact";

/** Right-hand slide-in shelf. Esc or clicking the backdrop closes it. */
export function Drawer(props: {
  open: boolean;
  title: string;
  onClose: () => void;
  children: ComponentChildren;
}) {
  useEffect(() => {
    if (!props.open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        props.onClose();
      }
    };
    document.addEventListener("keydown", onKey, true);
    return () => document.removeEventListener("keydown", onKey, true);
  }, [props.open]);

  if (!props.open) return null;
  return (
    <div class="drawer-overlay" onMouseDown={props.onClose}>
      <aside
        class="drawer"
        role="dialog"
        aria-label={props.title}
        onMouseDown={(e) => e.stopPropagation()}
      >
        <header class="drawer-head">
          <span>{props.title}</span>
          <button class="ghost" onClick={props.onClose} title="Close (Esc)">
            ✕
          </button>
        </header>
        <div class="drawer-body">{props.children}</div>
      </aside>
    </div>
  );
}
