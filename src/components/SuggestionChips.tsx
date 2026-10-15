// Suggestion chips for the assignment learner: the classifier's ranked
// candidates as one-click choices. Domain-agnostic — the trade auto-classify
// screen uses it today, the Day Book classifier will reuse it.
import type { ScoredCandidate } from "../lib/types";

/** "3 past decisions + name 72%" — why a candidate is suggested. */
export function evidenceText(s: ScoredCandidate): string {
  const parts: string[] = [];
  if (s.neighbours > 0) {
    parts.push(`${s.neighbours} past decision${s.neighbours === 1 ? "" : "s"}${s.history < 0 ? " (net rejected)" : ""}`);
  }
  if (s.nameMatch > 0) parts.push(`name ${Math.round(Math.min(s.nameMatch, 1) * 100)}%`);
  return parts.length ? parts.join(" + ") : "weak evidence";
}

export function SuggestionChips({
  suggestions,
  currentId,
  onPick,
  disabled,
  extra,
  max = 5,
}: {
  suggestions: ScoredCandidate[];
  /** The slot's current value — its chip renders as selected. */
  currentId?: string | null;
  onPick: (s: { id: string; name: string }) => void;
  disabled?: boolean;
  /** Extra leading chip, e.g. "keep current" on a conflict. */
  extra?: { id: string; name: string; label: string } | null;
  max?: number;
}) {
  const shown = suggestions.slice(0, max);
  if (!shown.length && !extra) return null;
  // Relative strength for the score bar (the leader is full width).
  const top = Math.max(...shown.map((s) => s.score), 0.0001);
  return (
    <div class="chips" role="group" aria-label="Suggestions">
      {extra && (
        <button
          type="button"
          class="chip chip-keep"
          disabled={disabled}
          onClick={() => onPick({ id: extra.id, name: extra.name })}
          title="Keep the value already stored"
        >
          {extra.label}
        </button>
      )}
      {shown.map((s, i) => (
        <button
          type="button"
          key={s.id}
          class={`chip${s.id === currentId ? " chip-current" : ""}`}
          disabled={disabled}
          onClick={() => onPick({ id: s.id, name: s.name })}
          title={`${s.name}\n${evidenceText(s)} · score ${s.score.toFixed(2)}`}
        >
          {i < 9 && <span class="chip-key">{i + 1}</span>}
          <span class="chip-name">{s.name}</span>
          <span class="chip-bar" style={{ width: `${Math.max(8, (s.score / top) * 100)}%` }} />
        </button>
      ))}
    </div>
  );
}
