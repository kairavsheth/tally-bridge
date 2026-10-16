// A human-meaningful, statement-independent reference to a transaction:
// account (+ masked tail) · amount + direction · date. The underlying id is
// used only to open the full entry — the statement it came from is irrelevant.
import type { EntryRef } from "../lib/types";
import { companyName } from "../lib/companies";

const MONTHS = [
  "Jan", "Feb", "Mar", "Apr", "May", "Jun",
  "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

function fmtAmount(paise: number): string {
  return (
    "₹" +
    (Math.abs(paise) / 100).toLocaleString("en-IN", {
      minimumFractionDigits: 2,
      maximumFractionDigits: 2,
    })
  );
}

function fmtDate(iso: string): string {
  const [y, m, d] = iso.split("-").map(Number);
  if (!y || !m || !d) return iso;
  return `${d} ${MONTHS[m - 1]} ${y}`;
}

/** Plain-text form, e.g. "ICICI ····8164 · ₹5,000.00 Dr · 12 Apr 2026". */
export function txnRefText(r: EntryRef): string {
  const tail = r.accountTail ? ` ····${r.accountTail}` : "";
  const dir = r.direction === "cr" ? "Cr" : "Dr";
  return `${r.ledgerName}${tail} · ${fmtAmount(r.amount)} ${dir} · ${fmtDate(r.entryDate)}`;
}

export function TxnRef({ r, onOpen }: { r: EntryRef; onOpen?: (id: number) => void }) {
  const text = txnRefText(r);
  if (onOpen) {
    return (
      <button
        class="txn-ref link-btn"
        tabIndex={-1}
        title={`${companyName(r.company)} — open transaction`}
        onClick={() => onOpen(r.id)}
      >
        {text}
      </button>
    );
  }
  return (
    <span class="txn-ref" title={companyName(r.company)}>
      {text}
    </span>
  );
}
