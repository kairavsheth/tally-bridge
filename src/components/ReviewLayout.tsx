// Three-column layout for review screens: the list of entries to review, the
// selected entry's data (and its edit mode), and the source document — each
// separated by a draggable splitter. The source column collapses to a slim
// bar and can be popped out into its own window. Column widths and the
// collapsed state are remembered per screen (`storageKey`, browser storage —
// a per-viewer convenience only). Reusable: trade auto-classify today, the Day
// Book review queue later.
import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import { Icon } from "./Icon";

interface Widths {
  list: number;
  source: number;
  sourceOpen: boolean;
}

const DEFAULTS: Widths = { list: 300, source: 520, sourceOpen: false };
const MIN_LIST = 200;
const MIN_SOURCE = 280;
const MIN_DETAIL = 360;

function loadWidths(key: string): Widths {
  try {
    const raw = localStorage.getItem(key);
    if (raw) return { ...DEFAULTS, ...JSON.parse(raw) };
  } catch {
    /* storage unavailable — use defaults */
  }
  return DEFAULTS;
}

function saveWidths(key: string, w: Widths) {
  try {
    localStorage.setItem(key, JSON.stringify(w));
  } catch {
    /* ignore */
  }
}

export function ReviewLayout({
  list,
  detail,
  source,
  storageKey,
}: {
  list: ComponentChildren;
  detail: ComponentChildren;
  /** The source-document column (omit to hide it). */
  source?: {
    title: ComponentChildren;
    /** Rendered only while expanded, so heavy documents load lazily. */
    content: () => ComponentChildren;
    /** Open the document in its own window. */
    onPopOut?: () => void;
  } | null;
  storageKey: string;
}) {
  const [w, setW] = useState<Widths>(() => loadWidths(storageKey));
  const rootRef = useRef<HTMLDivElement>(null);
  const drag = useRef<{ which: "list" | "source"; startX: number; start: number } | null>(null);

  useEffect(() => saveWidths(storageKey, w), [w]);

  // On a narrow window (an ordinary laptop) the open source column would
  // squeeze the entry — it slides over the entry instead of taking a column.
  const [width, setWidth] = useState(0);
  useEffect(() => {
    const el = rootRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => setWidth(el.clientWidth));
    ro.observe(el);
    setWidth(el.clientWidth);
    return () => ro.disconnect();
  }, []);

  const onPointerDown = (which: "list" | "source") => (e: PointerEvent) => {
    e.preventDefault();
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    drag.current = { which, startX: e.clientX, start: which === "list" ? w.list : w.source };
  };
  const onPointerMove = (e: PointerEvent) => {
    const d = drag.current;
    if (!d) return;
    const total = rootRef.current?.clientWidth ?? 1200;
    const dx = e.clientX - d.startX;
    setW((cur) => {
      if (d.which === "list") {
        const other = cur.sourceOpen ? cur.source : 0;
        const max = total - other - MIN_DETAIL;
        return { ...cur, list: Math.max(MIN_LIST, Math.min(max, d.start + dx)) };
      }
      const max = total - cur.list - MIN_DETAIL;
      return { ...cur, source: Math.max(MIN_SOURCE, Math.min(max, d.start - dx)) };
    });
  };
  const onPointerUp = () => {
    drag.current = null;
  };
  const toggleSource = () => setW((cur) => ({ ...cur, sourceOpen: !cur.sourceOpen }));

  const open = !!source && w.sourceOpen;
  const overlay = open && width > 0 && width < w.list + w.source + MIN_DETAIL + 12 + 160;
  const cols = source
    ? `${w.list}px 6px minmax(${MIN_DETAIL}px, 1fr) 6px ${open && !overlay ? `${w.source}px` : "34px"}`
    : `${w.list}px 6px minmax(${MIN_DETAIL}px, 1fr)`;

  return (
    <div
      class="review-layout"
      ref={rootRef}
      style={{ gridTemplateColumns: cols }}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
    >
      <div class="review-list" role="listbox" aria-label="Entries to review">
        {list}
      </div>
      <div class="review-splitter" onPointerDown={onPointerDown("list")} title="Drag to resize" />
      <div class="review-detail">{detail}</div>
      {source && (
        <>
          <div
            class={`review-splitter${open ? "" : " disabled"}`}
            onPointerDown={open ? onPointerDown("source") : undefined}
            title={open ? "Drag to resize" : ""}
          />
          {open && overlay && (
            <button type="button" class="review-source-bar" onClick={toggleSource} title="Hide the source document">
              <Icon name="chevronsRight" />
              <span>Source document</span>
            </button>
          )}
          {open ? (
            <div class={overlay ? "review-source open overlay" : "review-source open"} style={overlay ? { width: `${Math.min(w.source, width - 80)}px` } : undefined}>
              <div class="review-source-head">
                <button type="button" class="icon-btn" onClick={toggleSource} title="Collapse the document" aria-label="Collapse the document">
                  <Icon name="chevronsRight" />
                </button>
                <span class="review-source-title">{source.title}</span>
                {source.onPopOut && (
                  <button type="button" class="btn btn-secondary" onClick={source.onPopOut} title="Open in a new window">
                    <Icon name="external" />
                    <span class="btn-label">Pop out</span>
                  </button>
                )}
              </div>
              <div class="review-source-body">{source.content()}</div>
            </div>
          ) : (
            <button type="button" class="review-source-bar" onClick={toggleSource} title="Show the source document">
              <Icon name="chevronsLeft" />
              <span>Source document</span>
            </button>
          )}
        </>
      )}
    </div>
  );
}
