// A GitHub-issues-style filter bar: committed filters render as chips, the
// trailing input accepts typed tokens with completions drawn from the live
// data context. The vocabulary is accountant-facing — bare words like
// `credit`, `contra`, `this financial year`, or `deleted` resolve to the right
// clause — with explicit `field:value` tokens still available for power users.
// The "+ Add filter" button opens the visual builder.
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import type { EntryFilterContext } from "../../lib/types";
import { FilterBuilderModal } from "./FilterBuilderModal";
import { DateFilterPanel } from "./DateFilterPanel";
import {
  clauseChipLabel,
  computeSuggestions,
  dateAnchorEnd,
  isClause,
  isDateModeInput,
  parseDateExpression,
  parseToken,
  type QueryItem,
  type SmartTerm,
  type Suggestion,
} from "./filterQuery";
import {
  isStarred,
  savedLabel,
  savedSuggestions,
  type SavedQuery,
} from "./savedQueries";

export function QueryBar({
  items,
  onItemsChange,
  ctx,
  recent,
  starred,
  onApplySaved,
  onToggleStar,
  onRemoveSaved,
  onInputFocus,
  onInputBlur,
  extraTerms,
}: {
  items: QueryItem[];
  onItemsChange: (items: QueryItem[]) => void;
  ctx: EntryFilterContext | null;
  recent: SavedQuery[];
  starred: SavedQuery[];
  onApplySaved: (items: QueryItem[]) => void;
  onToggleStar: (items: QueryItem[]) => void;
  onRemoveSaved: (items: QueryItem[]) => void;
  onInputFocus: () => void;
  onInputBlur: () => void;
  /** Extra bare-word vocabulary (Classify Bank's review statuses). */
  extraTerms?: SmartTerm[];
}) {
  const [input, setInput] = useState("");
  const [active, setActive] = useState(0);
  const [open, setOpen] = useState(false);
  const [builderOpen, setBuilderOpen] = useState(false);
  // The chip "armed" for deletion: Backspace on an empty input highlights the
  // last chip first, and a second Backspace removes it (any typing cancels).
  const [armed, setArmed] = useState<number | null>(null);
  // Whether focus is anywhere inside the input wrap (keeps the date picker open
  // while the user moves between the text box and the native date inputs).
  const [wrapFocused, setWrapFocused] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const wrapRef = useRef<HTMLDivElement>(null);

  // Track focus-within the input wrap so the date picker stays open while the
  // user moves between the text box and the native date inputs/buttons.
  useEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const onIn = () => setWrapFocused(true);
    const onOut = (e: FocusEvent) => {
      if (!el.contains(e.relatedTarget as Node | null)) setWrapFocused(false);
    };
    el.addEventListener("focusin", onIn);
    el.addEventListener("focusout", onOut);
    return () => {
      el.removeEventListener("focusin", onIn);
      el.removeEventListener("focusout", onOut);
    };
  }, []);

  // Notify the parent when the filter input gains/loses focus (it schedules the
  // "record as recent" timer). Skip the initial mount.
  const firstFocusRun = useRef(true);
  useEffect(() => {
    if (firstFocusRun.current) {
      firstFocusRun.current = false;
      return;
    }
    if (wrapFocused) onInputFocus();
    else onInputBlur();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [wrapFocused]);

  const todayISO = new Date().toISOString().slice(0, 10);
  const anchorEnd = useMemo(() => dateAnchorEnd(items, todayISO), [items, todayISO]);
  const dateMode = isDateModeInput(input);

  const suggestions = useMemo(
    () => (ctx && input.trim() && !isDateModeInput(input) ? computeSuggestions(input.trim(), ctx, extraTerms) : []),
    [input, ctx]
  );

  // Saved/recent queries surface when the input is empty: starred + recent,
  // with those that extend the current chips ranked first.
  const savedRows = useMemo(
    () => savedSuggestions(items, recent, starred).slice(0, 8),
    [items, recent, starred]
  );
  const showSaved = !input.trim() && !dateMode && savedRows.length > 0;
  const navLen = showSaved ? savedRows.length : suggestions.length;
  const starredNow = isStarred(items, starred);

  const applySaved = (q: SavedQuery) => {
    onApplySaved(q.items);
    setInput("");
    setActive(0);
    setOpen(false);
    setArmed(null);
  };

  const commitDate = () => {
    const c = parseDateExpression(input, anchorEnd);
    if (!c) return false;
    onItemsChange([...items, c]);
    setInput("");
    setActive(-1);
    setArmed(null);
    return true;
  };

  const commitToken = (raw: string) => {
    const tok = raw.trim();
    if (!tok) return;
    onItemsChange([...items, parseToken(tok)]);
    setInput("");
    setActive(-1); // back to an empty box: don't pre-highlight a saved row
    setArmed(null);
  };

  const applySuggestion = (s: Suggestion) => {
    setArmed(null);
    if (s.commit) commitToken(s.apply);
    else {
      setInput(s.apply);
      setActive(0);
    }
    inputRef.current?.focus();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    // Any key other than Backspace cancels a pending chip deletion.
    if (e.key !== "Backspace" && armed !== null) setArmed(null);

    // Date mode (`on …` / `between …`): spaces are part of the expression, so
    // let everything type normally; Enter commits, Escape clears the field.
    if (dateMode) {
      if (e.key === "Enter") {
        e.preventDefault();
        commitDate();
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setInput("");
        return;
      }
      return;
    }

    switch (e.key) {
      case "ArrowDown":
        if (navLen) {
          e.preventDefault();
          setOpen(true);
          setActive((a) => (a < 0 ? 0 : (a + 1) % navLen));
        }
        break;
      case "ArrowUp":
        if (navLen) {
          e.preventDefault();
          setOpen(true);
          setActive((a) => (a <= 0 ? navLen - 1 : a - 1));
        }
        break;
      case "Enter":
      case "Tab":
        if (open && active >= 0 && active < navLen) {
          e.preventDefault();
          if (showSaved) applySaved(savedRows[active]);
          else applySuggestion(suggestions[active]);
        } else if (e.key === "Enter" && input.trim()) {
          e.preventDefault();
          commitToken(input);
        }
        break;
      case " ":
        // Space commits a finished token, but not mid field/key selection.
        if (input.trim() && !input.endsWith(":") && !input.endsWith(".")) {
          e.preventDefault();
          commitToken(input);
        }
        break;
      case "Backspace":
        // Only acts on chips when the input is empty (otherwise it edits text).
        if (!input && items.length) {
          e.preventDefault();
          if (armed === null) {
            setArmed(items.length - 1); // first press: highlight the last chip
          } else {
            onItemsChange(items.filter((_, j) => j !== armed)); // second: remove
            setArmed(null);
          }
        }
        break;
      case "Escape":
        setArmed(null);
        setOpen(false);
        break;
    }
  };

  return (
    <div class="query-bar">
      <span class="query-icon" aria-hidden="true">⌕</span>
      <div class="query-chips">
        {items.map((it, i) => (
          <span
            key={i}
            class={`query-chip${isClause(it) ? "" : " query-chip-text"}${i === armed ? " query-chip-armed" : ""}`}
          >
            {isClause(it) ? clauseChipLabel(it) : it.text}
            <button
              class="query-chip-x"
              tabIndex={-1}
              onClick={() => {
                setArmed(null);
                onItemsChange(items.filter((_, j) => j !== i));
              }}
              aria-label="remove filter"
            >
              ×
            </button>
          </span>
        ))}
        <div class="query-input-wrap" ref={wrapRef}>
          <input
            ref={inputRef}
            class="query-input"
            value={input}
            placeholder={
              items.length ? "" : "Filter…  try  credit  ·  contra  ·  on 2/5  ·  between 1/4 and 30/6"
            }
            onInput={(e) => {
              const v = (e.target as HTMLInputElement).value;
              setInput(v);
              setActive(v.trim() ? 0 : -1); // saved list starts un-highlighted
              setOpen(true);
              setArmed(null);
            }}
            onFocus={() => {
              setOpen(true);
              if (!input.trim()) setActive(-1);
            }}
            onBlur={() => {
              setArmed(null);
              setTimeout(() => setOpen(false), 120);
            }}
            onKeyDown={onKeyDown}
          />
          {dateMode && wrapFocused ? (
            <DateFilterPanel
              mode={dateMode.kind}
              anchorEnd={anchorEnd}
              text={dateMode.rest}
              onApply={(c) => {
                onItemsChange([...items, c]);
                setInput("");
                setActive(-1);
                setArmed(null);
                inputRef.current?.focus();
              }}
              onCancel={() => {
                setInput("");
                setActive(-1);
                inputRef.current?.focus();
              }}
            />
          ) : open && showSaved ? (
            <ul class="query-suggest query-saved">
              {savedRows.map((q, i) => (
                <li
                  key={i}
                  class={`query-saved-row${i === active ? " active" : ""}`}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    applySaved(q);
                  }}
                >
                  <span class="row-label">{savedLabel(q.items)}</span>
                  <button
                    class="row-source"
                    tabIndex={-1}
                    title={`${q.starred ? "Starred" : "From history"} — click to remove`}
                    onMouseDown={(e) => {
                      e.preventDefault();
                      e.stopPropagation();
                      onRemoveSaved(q.items);
                    }}
                  >
                    <span class="row-source-icon" aria-hidden="true">{q.starred ? "★" : "🕘"}</span>
                    <span class="row-source-x" aria-hidden="true">✕</span>
                  </button>
                </li>
              ))}
            </ul>
          ) : (
            open &&
            suggestions.length > 0 && (
              <ul class="query-suggest">
                {suggestions.map((s, i) => (
                  <li
                    key={s.apply}
                    class={i === active ? "active" : ""}
                    onMouseDown={(e) => {
                      e.preventDefault();
                      applySuggestion(s);
                    }}
                  >
                    {s.display}
                  </li>
                ))}
              </ul>
            )
          )}
        </div>
      </div>
      {items.length > 0 && (
        <button
          class={`query-star${starredNow ? " on" : ""}`}
          onClick={() => onToggleStar(items)}
          title={starredNow ? "Unstar this filter" : "Star this filter"}
        >
          {starredNow ? "★" : "☆"}
        </button>
      )}
      <button class="query-add" onClick={() => setBuilderOpen(true)} title="Add a filter (builder)">
        + Add filter
      </button>
      {items.length > 0 && (
        <button
          class="query-clear"
          onClick={() => {
            onItemsChange([]);
            setInput("");
          }}
          title="Clear all filters"
        >
          clear
        </button>
      )}
      <FilterBuilderModal
        open={builderOpen}
        ctx={ctx}
        onAdd={(c) => onItemsChange([...items, c])}
        onClose={() => setBuilderOpen(false)}
      />
    </div>
  );
}
