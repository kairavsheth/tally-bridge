import { useEffect, useRef, useState } from "preact/hooks";

/**
 * Where the floating list is pinned. We position it with `fixed` off the
 * input's viewport rect so it (a) escapes any `overflow:auto/hidden` ancestor
 * instead of being clipped or expanding it into a scroll region, and (b) is
 * free to grow wider than the input. `up` anchors the bottom edge (flip when
 * there isn't room below).
 */
interface ListPos {
  left: number;
  width: number;
  top?: number;
  bottom?: number;
  maxHeight: number;
}

export interface ComboOption {
  value: string;
  label: string;
  hint?: string | null;
}

/**
 * Keyboard-first typeahead select, in the spirit of Tally's list pickers.
 *
 * Focus opens the list expanded with NO row highlighted; the current value's
 * text (if any) is selected so the first keystroke replaces it. The first
 * Down-arrow, or typing that narrows results, highlights the first row;
 * Up/Down move the highlight. The highlight is not a selection — only Enter
 * or Tab commits it. Esc / clicking away closes without committing. Ctrl+R
 * asks the caller to refresh.
 */
export function Combobox(props: {
  id?: string;
  options: ComboOption[];
  value: string;
  onChange: (value: string) => void;
  onRefresh?: () => void;
  placeholder?: string;
  disabled?: boolean;
  emptyText?: string;
  autoFocus?: boolean;
  /** Offer a "create new" row at the end of the list (e.g. "Create stock
   *  item…"); picking it calls `onCreate` with the text typed so far. */
  createLabel?: string;
  onCreate?: (typed: string) => void;
}) {
  const { options, value, onChange } = props;
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  // `dirty` = the user has typed; until then the list shows everything.
  const [dirty, setDirty] = useState(false);
  // -1 means nothing highlighted yet.
  const [hi, setHi] = useState(-1);
  // Floating-list placement (null until measured / closed).
  const [pos, setPos] = useState<ListPos | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLUListElement>(null);

  const selected = options.find((o) => o.value === value) ?? null;
  const q = dirty ? query.trim().toLowerCase() : "";
  const filtered = q
    ? options.filter((o) => `${o.label} ${o.hint ?? ""}`.toLowerCase().includes(q))
    : options;

  // Focus on mount when requested (entering the screen via Alt+I); onFocus
  // then expands the list.
  useEffect(() => {
    if (props.autoFocus) inputRef.current?.focus();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Keep the highlighted row in view.
  useEffect(() => {
    if (!open || hi < 0) return;
    listRef.current?.querySelector(".hi")?.scrollIntoView({ block: "nearest" });
  }, [hi, open]);

  // Pin the floating list to the input's current viewport position. Recomputed
  // on open and whenever anything scrolls/resizes, so a `fixed` list stays glued
  // to the (possibly scrolling) input instead of drifting.
  const measure = () => {
    const el = inputRef.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    const gap = 2;
    const belowSpace = window.innerHeight - r.bottom - 8;
    const aboveSpace = r.top - 8;
    const up = belowSpace < 200 && aboveSpace > belowSpace;
    setPos({
      left: r.left,
      width: r.width,
      ...(up
        ? { bottom: window.innerHeight - r.top + gap, maxHeight: Math.min(260, aboveSpace) }
        : { top: r.bottom + gap, maxHeight: Math.min(260, belowSpace) }),
    });
  };

  useEffect(() => {
    if (!open) return;
    const reposition = () => measure();
    // Capture phase so scrolling inside any ancestor container is caught.
    window.addEventListener("scroll", reposition, true);
    window.addEventListener("resize", reposition);
    return () => {
      window.removeEventListener("scroll", reposition, true);
      window.removeEventListener("resize", reposition);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const openList = () => {
    setOpen(true);
    setDirty(false);
    setQuery(selected?.label ?? "");
    setHi(-1); // nothing highlighted until an arrow or typing
    measure(); // input is already mounted/focused, so its rect is available
  };

  const close = () => {
    setOpen(false);
    setDirty(false);
    setQuery("");
    setHi(-1);
    setPos(null);
  };

  const canCreate = !!props.onCreate;
  /** The highlight index of the create row (just past the options). */
  const createIdx = canCreate ? filtered.length : -1;
  const lastIdx = filtered.length - (canCreate ? 0 : 1);

  const create = () => {
    const typed = dirty ? query.trim() : "";
    close();
    inputRef.current?.blur();
    props.onCreate?.(typed);
  };

  const choose = (o: ComboOption) => {
    onChange(o.value);
    close();
    inputRef.current?.blur();
  };

  const onKey = (e: KeyboardEvent) => {
    // Ctrl+R refreshes the list (and never reloads the app).
    if (e.ctrlKey && (e.key === "r" || e.key === "R")) {
      e.preventDefault();
      props.onRefresh?.();
      return;
    }
    // Tab commits the highlighted row (if any) and lets focus move on.
    if (e.key === "Tab") {
      if (open && hi >= 0 && filtered[hi]) onChange(filtered[hi].value);
      close();
      return; // no preventDefault — Tab moves focus
    }
    if (!open) {
      if (e.key === "ArrowDown" || e.key === "Enter") {
        openList();
        e.preventDefault();
      }
      return;
    }
    switch (e.key) {
      case "ArrowDown":
        e.preventDefault();
        setHi((h) => (h < 0 ? 0 : Math.min(lastIdx, h + 1)));
        break;
      case "ArrowUp":
        e.preventDefault();
        setHi((h) => (h < 0 ? 0 : Math.max(0, h - 1)));
        break;
      case "Enter":
        e.preventDefault();
        if (hi >= 0 && filtered[hi]) choose(filtered[hi]);
        else if (hi === createIdx) create();
        break;
      case "Escape":
        e.preventDefault();
        e.stopPropagation();
        close();
        break;
    }
  };

  return (
    <div class="combobox">
      <input
        id={props.id}
        ref={inputRef}
        class="combobox-input"
        type="text"
        autocomplete="off"
        spellcheck={false}
        disabled={props.disabled}
        placeholder={props.placeholder}
        value={open ? query : selected?.label ?? ""}
        onFocus={(e) => {
          (e.target as HTMLInputElement).select();
          openList();
        }}
        onBlur={close}
        onInput={(e) => {
          setQuery((e.target as HTMLInputElement).value);
          setDirty(true);
          setOpen(true);
          setHi(0); // narrowing highlights the first result
        }}
        onKeyDown={onKey}
      />
      <span class="combobox-caret" aria-hidden="true">▾</span>
      {open && pos && (
        <ul
          class="combobox-list"
          role="listbox"
          ref={listRef}
          style={{
            left: `${pos.left}px`,
            minWidth: `${pos.width}px`,
            maxWidth: `calc(100vw - ${pos.left}px - 8px)`,
            maxHeight: `${pos.maxHeight}px`,
            ...(pos.top != null ? { top: `${pos.top}px` } : { bottom: `${pos.bottom}px` }),
          }}
        >
          {filtered.length === 0 && !canCreate && (
            <li class="combobox-empty">{props.emptyText ?? "No matches"}</li>
          )}
          {/* With a create row, still say why the list itself is empty. */}
          {canCreate && props.options.length === 0 && props.emptyText && (
            <li class="combobox-empty">{props.emptyText}</li>
          )}
          {filtered.map((o, i) => (
            <li
              key={o.value}
              role="option"
              aria-selected={o.value === value}
              class={`combobox-option${i === hi ? " hi" : ""}${o.value === value ? " current" : ""}`}
              onMouseDown={(e) => {
                e.preventDefault();
                choose(o);
              }}
              onMouseEnter={() => setHi(i)}
            >
              <span class="combobox-label">{o.label}</span>
              {o.hint && <span class="combobox-hint">{o.hint}</span>}
            </li>
          ))}
          {canCreate && (
            <li
              role="option"
              aria-selected={false}
              class={`combobox-option combobox-create${hi === createIdx ? " hi" : ""}`}
              onMouseDown={(e) => {
                e.preventDefault();
                create();
              }}
              onMouseEnter={() => setHi(createIdx)}
            >
              <span class="combobox-label">
                ＋ {props.createLabel ?? "Create"}
                {dirty && query.trim() ? ` “${query.trim()}”` : ""}…
              </span>
            </li>
          )}
        </ul>
      )}
    </div>
  );
}
