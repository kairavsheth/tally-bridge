import { useRef } from "preact/hooks";

export interface SegmentOption<T extends string> {
  id: T;
  label: string;
  /** Shown after the label, muted (e.g. a count). */
  badge?: string | number;
  title?: string;
}

/**
 * A two-to-four-way switch (tabs). ←/→ (and Home/End) move between options
 * and select them, like native tabs; one tab stop for the whole control.
 */
export function Segmented<T extends string>({
  options,
  value,
  onChange,
  label,
}: {
  options: SegmentOption<T>[];
  value: T;
  onChange: (v: T) => void;
  label: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const onKeyDown = (e: KeyboardEvent) => {
    const i = options.findIndex((o) => o.id === value);
    let next = -1;
    if (e.key === "ArrowRight") next = (i + 1) % options.length;
    else if (e.key === "ArrowLeft") next = (i - 1 + options.length) % options.length;
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = options.length - 1;
    if (next < 0) return;
    e.preventDefault();
    onChange(options[next].id);
    requestAnimationFrame(() =>
      ref.current?.querySelector<HTMLButtonElement>(`[data-seg="${options[next].id}"]`)?.focus()
    );
  };
  return (
    <div class="segmented" role="tablist" aria-label={label} ref={ref} onKeyDown={onKeyDown}>
      {options.map((o) => (
        <button
          key={o.id}
          type="button"
          role="tab"
          data-seg={o.id}
          aria-selected={o.id === value}
          tabIndex={o.id === value ? 0 : -1}
          class={o.id === value ? "segmented-item active" : "segmented-item"}
          title={o.title}
          onClick={() => onChange(o.id)}
        >
          {o.label}
          {o.badge !== undefined && <span class="segmented-badge">{o.badge}</span>}
        </button>
      ))}
    </div>
  );
}
