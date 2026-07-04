// Inline date picker for the `on …` / `between …` query-bar modes. It stays in
// sync with whatever the user types (flexible `d/m` formats are pre-parsed into
// the native pickers) and emits the same ISO-valued `date` clause the typed
// path produces, so both routes are interchangeable.
import { useEffect, useState } from "preact/hooks";
import { humanDate, parseFlexibleDate, splitBetween, type Clause } from "./filterQuery";

export function DateFilterPanel({
  mode,
  anchorEnd,
  text,
  onApply,
  onCancel,
}: {
  mode: "on" | "between";
  anchorEnd: string;
  /** Raw date text typed after the keyword (kept in sync with the pickers). */
  text: string;
  onApply: (c: Clause) => void;
  onCancel: () => void;
}) {
  const seed = (): { a: string; b: string } => {
    if (mode === "on") return { a: parseFlexibleDate(text, anchorEnd) ?? "", b: "" };
    const [ra, rb] = splitBetween(text);
    return {
      a: ra ? parseFlexibleDate(ra, anchorEnd) ?? "" : "",
      b: rb ? parseFlexibleDate(rb, anchorEnd) ?? "" : "",
    };
  };

  const [a, setA] = useState("");
  const [b, setB] = useState("");
  // Re-seed from the typed text (so typing `2/5` fills the picker live).
  useEffect(() => {
    const s = seed();
    setA(s.a);
    setB(s.b);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [text, mode, anchorEnd]);

  const valid = mode === "on" ? !!a : !!a && !!b && a <= b;
  const noStealFocus = (e: Event) => e.preventDefault();

  const apply = () => {
    if (mode === "on" && a) {
      onApply({ field: "date", op: "eq", key: null, value: a, negate: false });
    } else if (mode === "between" && a && b && a <= b) {
      onApply({ field: "date", op: "between", key: null, value: `${a}..${b}`, negate: false });
    }
  };

  const preview = valid
    ? mode === "on"
      ? `on ${humanDate(a)}`
      : `${humanDate(a)} → ${humanDate(b)}`
    : mode === "on"
      ? "Pick or type a date"
      : "Pick or type a date range";

  return (
    <div class="date-panel">
      {mode === "on" ? (
        <label class="dp-row">
          <span>Date</span>
          <input type="date" value={a} onInput={(e) => setA((e.target as HTMLInputElement).value)} />
        </label>
      ) : (
        <>
          <label class="dp-row">
            <span>From</span>
            <input type="date" value={a} max={b || undefined} onInput={(e) => setA((e.target as HTMLInputElement).value)} />
          </label>
          <label class="dp-row">
            <span>To</span>
            <input type="date" value={b} min={a || undefined} onInput={(e) => setB((e.target as HTMLInputElement).value)} />
          </label>
        </>
      )}

      <div class="dp-foot">
        <span class="dp-preview">{preview}</span>
        <span class="dp-actions">
          <button class="ghost" onMouseDown={noStealFocus} onClick={onCancel}>
            Cancel
          </button>
          <button class="primary" disabled={!valid} onMouseDown={noStealFocus} onClick={apply}>
            Apply
          </button>
        </span>
      </div>

      <p class="dp-hint">Type loosely too — e.g. 2/5, 02-05-2025. No year → up to {humanDate(anchorEnd)}.</p>
    </div>
  );
}
