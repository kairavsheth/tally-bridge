// A small action menu: a button that opens a popover list of actions.
// Replaces `<select>`s used as action menus. Keyboard: Enter / Space / ↓ on
// the button opens it, ↑/↓ move, Enter runs, Esc / Tab / a click away close.
import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";

export interface MenuItem {
  label: ComponentChildren;
  onSelect: () => void;
  /** Red text — an action that deletes or can't easily be undone. */
  danger?: boolean;
  disabled?: boolean;
  title?: string;
  /** Draw a divider above this item. */
  separator?: boolean;
}

export function MenuButton({
  label,
  items,
  disabled,
  title,
  align = "right",
  up = false,
  className = "btn btn-secondary",
}: {
  label: ComponentChildren;
  items: MenuItem[];
  disabled?: boolean;
  title?: string;
  /** Which edge of the button the popover lines up with. */
  align?: "left" | "right";
  /** Open above the button (for action bars at the bottom of a pane). */
  up?: boolean;
  className?: string;
}) {
  const [open, setOpen] = useState(false);
  const [hi, setHi] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const btn = useRef<HTMLButtonElement>(null);
  const enabled = items.map((it, i) => (it.disabled ? -1 : i)).filter((i) => i >= 0);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (!root.current?.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onDown, true);
    return () => document.removeEventListener("mousedown", onDown, true);
  }, [open]);

  useEffect(() => {
    if (open) root.current?.querySelector<HTMLElement>(`[data-mi="${hi}"]`)?.focus();
  }, [open, hi]);

  const close = (refocus = true) => {
    setOpen(false);
    if (refocus) btn.current?.focus();
  };
  const run = (i: number) => {
    const it = items[i];
    if (!it || it.disabled) return;
    close();
    it.onSelect();
  };
  const step = (d: number) => {
    if (!enabled.length) return;
    const at = enabled.indexOf(hi);
    setHi(enabled[(at + d + enabled.length) % enabled.length]);
  };

  const onKey = (e: KeyboardEvent) => {
    if (!open) {
      if (e.key === "ArrowDown" || e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        e.stopPropagation();
        setHi(enabled[0] ?? 0);
        setOpen(true);
      }
      return;
    }
    e.stopPropagation();
    if (e.key === "Escape") {
      e.preventDefault();
      close();
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      step(1);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      step(-1);
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      run(hi);
    } else if (e.key === "Tab") {
      close(false);
    }
  };

  return (
    <div class="menu-wrap" ref={root} onKeyDown={onKey}>
      <button
        ref={btn}
        type="button"
        class={className}
        disabled={disabled}
        title={title}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => {
          setHi(enabled[0] ?? 0);
          setOpen((o) => !o);
        }}
      >
        {label}
      </button>
      {open && (
        <div class={`menu-pop ${align}${up ? " up" : ""}`} role="menu">
          {items.map((it, i) => (
            <button
              key={i}
              type="button"
              role="menuitem"
              data-mi={i}
              tabIndex={-1}
              class={`menu-item${it.danger ? " danger" : ""}${it.separator ? " sep" : ""}`}
              disabled={it.disabled}
              title={it.title}
              onMouseEnter={() => setHi(i)}
              onClick={() => run(i)}
            >
              {it.label}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

/** A "?" toggle that reveals longer help text under a one-line summary. */
export function HelpToggle({ children, label = "More about this" }: { children: ComponentChildren; label?: string }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        type="button"
        class="help-toggle"
        aria-expanded={open}
        title={open ? "Hide the details" : label}
        onClick={() => setOpen((o) => !o)}
      >
        ?
      </button>
      {open && <div class="help-body">{children}</div>}
    </>
  );
}
