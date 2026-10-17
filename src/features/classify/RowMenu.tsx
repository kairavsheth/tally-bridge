// The per-row "⋮" actions menu. Type conversions live here (with friction —
// each opens a confirmation modal), plus delete and restore. Editing of
// narration / counterpart ledger is inline in the row, not here.
import { useEffect, useRef, useState } from "preact/hooks";
import type { LedgerEntryRow } from "../../lib/types";
import type { ConversionMode } from "./ConversionModal";
import { isCashContraPotential, isPotential, typeLabel } from "./transactionType";

export function RowMenu({
  entry,
  disabled,
  onConvert,
  onDelete,
  onRestore,
  onVoidStatement,
}: {
  entry: LedgerEntryRow;
  disabled?: boolean;
  onConvert: (mode: ConversionMode) => void;
  onDelete: () => void;
  onRestore: () => void;
  onVoidStatement: () => void;
}) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDoc = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    document.addEventListener("mousedown", onDoc);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDoc);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  const pick = (fn: () => void) => {
    setOpen(false);
    fn();
  };

  // Build the item list from the entry's current state.
  const items: { label: string; run: () => void; danger?: boolean }[] = [];
  if (entry.deleted) {
    items.push({ label: "Restore", run: onRestore });
  } else if (isCashContraPotential(entry)) {
    // A cash withdrawal/deposit is confirmed inline via the counterpart cell's
    // "Confirm cash" button (no opposite entry to pick), so the menu only
    // offers reverting it to a normal transaction.
    items.push({ label: "Convert to regular", run: () => onConvert("regular") });
    items.push({ label: "Delete…", run: onDelete, danger: true });
  } else if (isPotential(entry)) {
    const kind = entry.contraStatus === "potential" ? "contra" : "fundTransfer";
    items.push({ label: `Confirm ${typeLabel(kind)}…`, run: () => onConvert(kind as ConversionMode) });
    items.push({ label: "Convert to regular", run: () => onConvert("regular") });
    items.push({ label: "Delete…", run: onDelete, danger: true });
  } else if (entry.entryType === "normal") {
    items.push({ label: "Convert to Contra…", run: () => onConvert("contra") });
    items.push({ label: "Convert to Transfer…", run: () => onConvert("fundTransfer") });
    items.push({ label: "Convert to Cross-posting…", run: () => onConvert("crossPosting") });
    items.push({ label: "Delete…", run: onDelete, danger: true });
  } else if (entry.entryType === "contra") {
    items.push({ label: "Convert to regular", run: () => onConvert("regular") });
    items.push({ label: "Delete…", run: onDelete, danger: true });
  } else {
    // fundTransfer / crossPosting — the linked pair is edited inline in the row.
    items.push({ label: "Convert to regular", run: () => onConvert("regular") });
    items.push({ label: "Delete…", run: onDelete, danger: true });
  }
  // Undo a whole import (e.g. saved against the wrong account). A generated
  // cross-posting mirror has no statement of its own.
  if (!entry.isMirror) {
    items.push({ label: "Void whole statement…", run: onVoidStatement, danger: true });
  }

  return (
    <div class="row-menu" ref={ref}>
      <button
        class="row-menu-btn"
        disabled={disabled}
        title={disabled ? "Pushed to Tally — read-only" : "More actions"}
        aria-label="More actions"
        onClick={(e) => {
          e.stopPropagation();
          setOpen((o) => !o);
        }}
      >
        ⋮
      </button>
      {open && (
        <ul class="row-menu-list" onClick={(e) => e.stopPropagation()}>
          {items.map((it, i) => (
            <li key={i}>
              <button class={it.danger ? "danger" : ""} onClick={() => pick(it.run)}>
                {it.label}
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
