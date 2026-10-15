// GitHub-issues-style filter bar for Classify Trades — the trade analogue of the
// Day Book's QueryBar. Committed filters render as chips; the trailing input
// takes bare words (a company/investor/broker name, or `ready`, `sell`,
// `bonus`, `pushed`, `this financial year`, …) or `field:value` tokens, with
// live completions and an inline date picker for `on …` / `between …`. Starred
// and recent queries surface when the box is empty.
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { DateFilterPanel } from "../classify/DateFilterPanel";
import {
  dateAnchorEnd,
  isClause,
  isDateModeInput,
  parseDateExpression,
  tradeChipLabel,
  tradeComputeSuggestions,
  tradeParseToken,
  type QueryItem,
  type Suggestion,
  type TradeFilterContext,
} from "./tradeFilter";
import {
  isStarred,
  savedSuggestions,
  tradeSavedLabel,
  type SavedQuery,
} from "./tradeSavedQueries";

export function TradeQueryBar({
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
}: {
  items: QueryItem[];
  onItemsChange: (items: QueryItem[]) => void;
  ctx: TradeFilterContext;
  recent: SavedQuery[];
  starred: SavedQuery[];
  onApplySaved: (items: QueryItem[]) => void;
  onToggleStar: (items: QueryItem[]) => void;
  onRemoveSaved: (items: QueryItem[]) => void;
  onInputFocus: () => void;
  onInputBlur: () => void;
}) {
  const [input, setInput] = useState("");
  const [active, setActive] = useState(0);
  const [open, setOpen] = useState(false);
  const [armed, setArmed] = useState<number | null>(null);
  const [wrapFocused, setWrapFocused] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const wrapRef = useRef<HTMLDivElement>(null);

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
    () => (input.trim() && !isDateModeInput(input) ? tradeComputeSuggestions(input.trim(), ctx) : []),
    [input, ctx]
  );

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
    onItemsChange([...items, tradeParseToken(tok)]);
    setInput("");
    setActive(-1);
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
    if (e.key !== "Backspace" && armed !== null) setArmed(null);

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
        if (input.trim() && !input.endsWith(":") && !input.endsWith(".")) {
          e.preventDefault();
          commitToken(input);
        }
        break;
      case "Backspace":
        if (!input && items.length) {
          e.preventDefault();
          if (armed === null) {
            setArmed(items.length - 1);
          } else {
            onItemsChange(items.filter((_, j) => j !== armed));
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
            {isClause(it) ? tradeChipLabel(it) : it.text}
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
              items.length ? "" : "Filter…  try  ready  ·  sell  ·  bonus  ·  a company  ·  on 2/5"
            }
            onInput={(e) => {
              const v = (e.target as HTMLInputElement).value;
              setInput(v);
              setActive(v.trim() ? 0 : -1);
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
                  <span class="row-label">{tradeSavedLabel(q.items)}</span>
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
    </div>
  );
}
