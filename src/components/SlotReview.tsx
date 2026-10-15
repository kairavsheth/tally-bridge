// One assignment slot on an auto-classify review screen: its label, current
// value, the classifier's verdict as a badge, a ✓ to accept just this row, an
// ↺ to remove a "reviewed" mark, and — when the classifier couldn't decide
// (or disagrees with the stored value) — suggestion chips for a one-click
// assignment. In edit mode the caller supplies the editor. Domain-agnostic:
// works on any `ReviewSlot` (trade groups today, Day Book entries later).
import type { ComponentChildren } from "preact";
import type { ReviewSlot } from "../lib/types";
import { Icon } from "./Icon";
import { SuggestionChips } from "./SuggestionChips";

export function StateBadge({ slot }: { slot: ReviewSlot }) {
  const empty = !slot.currentName;
  switch (slot.state) {
    case "auto":
      return (
        <span class="badge badge-auto" title={slot.reason ?? ""}>
          auto · {Math.round(slot.confidence * 100)}%
        </span>
      );
    case "conflict":
      return (
        <span class="badge badge-conflict" title={slot.reason ?? ""}>
          disagrees
        </span>
      );
    case "suggested":
      return (
        <span class="badge badge-pick" title={slot.reason ?? ""}>
          {empty ? "choose" : "unverified"}
        </span>
      );
    case "reviewed":
      return <span class="badge badge-ok">✓ reviewed</span>;
    case "routine":
      return <span class="badge badge-routine">routine</span>;
    default:
      return empty && slot.required ? <span class="badge badge-pick">missing</span> : null;
  }
}

/** Whether a slot still wants a human decision. */
export function slotPending(s: ReviewSlot): boolean {
  if (s.state === "routine" || s.state === "reviewed") return false;
  return (
    s.state === "auto" ||
    s.state === "suggested" ||
    s.state === "conflict" ||
    (s.required && !s.currentName)
  );
}

/** Whether ✓ can accept the slot as it stands (a value, and no open
 *  disagreement — that needs an explicit chip). */
export function slotAcceptable(s: ReviewSlot): boolean {
  return slotPending(s) && !!s.currentId && s.state !== "conflict";
}

export function SlotRow({
  slot,
  editor,
  onPick,
  onAccept,
  onUnreview,
  onMakeRoutine,
  focused,
  onFocus,
  extra,
  createChip,
  disabled,
}: {
  slot: ReviewSlot;
  /** Edit mode: the input to render instead of the value + chips. */
  editor?: ComponentChildren;
  onPick: (choice: { id: string; name: string }) => void;
  onAccept?: () => void;
  onUnreview?: () => void;
  /** Offered on routine-eligible fields: make this value the company standard. */
  onMakeRoutine?: () => void;
  /** The roving tab stop of its list: the row DOM focus returns to. The
   *  highlight itself follows real focus (CSS :focus-within), so it vanishes
   *  when focus leaves the list. */
  focused?: boolean;
  /** Focus entered this row (keyboard, click, or a control inside it). */
  onFocus?: () => void;
  /** Extra controls in the value cell (e.g. a charge's deductible toggle). */
  extra?: ComponentChildren;
  /** A "create a new master" pill shown with the suggestion chips (e.g. when
   *  no stock item matches closely). */
  createChip?: { label: string; onClick: () => void } | null;
  disabled?: boolean;
}) {
  const showChips =
    !editor && (slot.state === "suggested" || slot.state === "conflict" || (!slot.currentName && slot.state !== "reviewed"));
  const missing = slot.required && !slot.currentName;
  return (
    <div
      class={`slot-row${missing ? " slot-missing" : ""}`}
      data-slot={slot.slot}
      tabIndex={focused ? 0 : -1}
      onFocusCapture={onFocus}
    >
      <div class="slot-label">
        {slot.label}
        {slot.required && <span class="req" title="required for the voucher"> *</span>}
      </div>
      <div class="slot-value">
        {editor ?? (
          <>
            <span class={slot.currentName ? "slot-current" : "slot-current muted-dark"}>
              {slot.currentName ?? "— not set"}
            </span>
            <StateBadge slot={slot} />
            {slot.state === "conflict" && slot.assignedName && (
              <span class="slot-note">classifier suggests {slot.assignedName}</span>
            )}
          </>
        )}
        {extra}
      </div>
      <div class="slot-actions">
        {!editor && onAccept && slotAcceptable(slot) && (
          <button
            type="button"
            class="icon-btn tick"
            disabled={disabled}
            onClick={onAccept}
            title="Accept this value (Enter)"
            aria-label={`Accept ${slot.label}`}
          >
            <Icon name="check" />
          </button>
        )}
        {!editor && onUnreview && slot.state === "reviewed" && (
          <button
            type="button"
            class="icon-btn"
            disabled={disabled}
            onClick={onUnreview}
            title="Remove the reviewed mark (U) — also reverses what it taught the classifier"
            aria-label={`Undo review of ${slot.label}`}
          >
            <Icon name="undo" />
          </button>
        )}
        {!editor && onMakeRoutine && slot.currentId && (
          <button
            type="button"
            class="icon-btn"
            disabled={disabled}
            onClick={onMakeRoutine}
            title="Use this ledger for every group of this company (routine — no more review)"
            aria-label={`Make ${slot.currentName} the routine ${slot.label}`}
          >
            <Icon name="star" />
          </button>
        )}
      </div>
      {showChips && (
        <div class="slot-chips">
          <SuggestionChips
            suggestions={slot.suggestions}
            currentId={slot.currentId}
            disabled={disabled}
            onPick={onPick}
            extra={
              slot.state === "conflict" && slot.currentId && slot.currentName
                ? { id: slot.currentId, name: slot.currentName, label: `Keep ${slot.currentName}` }
                : null
            }
          />
          {createChip && (
            <button type="button" class="chip chip-create" disabled={disabled} onClick={createChip.onClick}>
              ＋ {createChip.label}
            </button>
          )}
          {!slot.suggestions.length && slot.reason && <span class="slot-note">{slot.reason}</span>}
        </div>
      )}
    </div>
  );
}
