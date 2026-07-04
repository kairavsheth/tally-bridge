// The slim multi-select bar: a count, a single "Apply actions…" button that
// opens the combined BulkActionsModal (where related actions are applied
// together), and a clear button.
import { useState } from "preact/hooks";
import type { BulkAvailability, IntercompanyLink, LedgerEntryRow, TallyLedger } from "../../lib/types";
import { BulkActionsModal } from "./BulkActionsModal";

export function BulkActionBar({
  count,
  matchAll,
  selectedEntries,
  availability,
  resolveIds,
  ledgersByCompany,
  ensureLedgers,
  links,
  onDone,
  onError,
  onClear,
}: {
  count: number;
  matchAll: boolean;
  selectedEntries: LedgerEntryRow[];
  availability: BulkAvailability;
  resolveIds: () => Promise<number[]>;
  ledgersByCompany: Record<string, TallyLedger[]>;
  ensureLedgers: (company: string) => void;
  links: IntercompanyLink[];
  onDone: (msg: string) => void;
  onError: (e: string) => void;
  onClear: () => void;
}) {
  const [open, setOpen] = useState(false);
  return (
    <div class="bulk-bar">
      <span class="bulk-count">
        {count} selected{matchAll ? " (all matching)" : ""}
      </span>
      <div class="bulk-actions">
        <button class="primary" disabled={count === 0} onClick={() => setOpen(true)}>
          Apply actions…
        </button>
      </div>
      <button class="ghost bulk-clear" onClick={onClear} title="Clear selection (Esc)">
        ✕
      </button>

      {open && (
        <BulkActionsModal
          count={count}
          matchAll={matchAll}
          selectedEntries={selectedEntries}
          availability={availability}
          resolveIds={resolveIds}
          ledgersByCompany={ledgersByCompany}
          ensureLedgers={ensureLedgers}
          links={links}
          onDone={(msg) => {
            setOpen(false);
            onDone(msg);
          }}
          onClose={() => setOpen(false)}
          onError={onError}
        />
      )}
    </div>
  );
}
