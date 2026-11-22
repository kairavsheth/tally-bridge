// Pure helpers for Bank › Passbook entry: parsing what the accountant types
// (dd/mm dates with the year inferred, Indian-grouped amounts, Dr/Cr
// balances), the live running-balance chain, and the draft shape kept in the
// encrypted settings table. No I/O.
import type { PassbookRow } from "../../lib/types";

/** One grid row as typed (strings, so a half-typed value is kept). */
export interface DraftRow {
  date: string; // as typed (dd/mm/yyyy once committed)
  particulars: string;
  reference: string;
  withdrawal: string;
  deposit: string;
  balance: string;
}

export interface PassbookDraft {
  company: string;
  ledgerGuid: string;
  label: string;
  opening: string;
  rows: DraftRow[];
}

export const COLUMNS = ["date", "particulars", "reference", "withdrawal", "deposit", "balance"] as const;
export type Column = (typeof COLUMNS)[number];

export const blankRow = (): DraftRow => ({
  date: "",
  particulars: "",
  reference: "",
  withdrawal: "",
  deposit: "",
  balance: "",
});

export const isBlankRow = (r: DraftRow) => COLUMNS.every((c) => !r[c].trim());

const pad = (n: number) => String(n).padStart(2, "0");
const valid = (y: number, m: number, d: number) => {
  const dt = new Date(y, m - 1, d);
  return dt.getFullYear() === y && dt.getMonth() === m - 1 && dt.getDate() === d;
};

/**
 * A typed date → ISO. Accepts d/m, d/m/yy, d/m/yyyy (`/ - .` separators) and
 * ISO. A missing year is inferred from the row above (passbooks run forward:
 * the first occurrence on/after it), else as the last occurrence on/before
 * `today`.
 */
export function parsePassbookDate(raw: string, prevIso: string | null, today: string): string | null {
  const s = raw.trim();
  if (!s) return null;
  const iso = /^(\d{4})-(\d{1,2})-(\d{1,2})$/.exec(s);
  if (iso) {
    const [y, m, d] = [+iso[1], +iso[2], +iso[3]];
    return valid(y, m, d) ? `${y}-${pad(m)}-${pad(d)}` : null;
  }
  const dm = /^(\d{1,2})[/.\-](\d{1,2})(?:[/.\-](\d{2}|\d{4}))?$/.exec(s);
  if (!dm) return null;
  const d = +dm[1];
  const m = +dm[2];
  if (dm[3] != null) {
    const y = dm[3].length === 2 ? 2000 + +dm[3] : +dm[3];
    return valid(y, m, d) ? `${y}-${pad(m)}-${pad(d)}` : null;
  }
  const md = `${pad(m)}-${pad(d)}`;
  if (prevIso) {
    const py = +prevIso.slice(0, 4);
    for (const y of [py, py + 1]) {
      const c = `${y}-${md}`;
      if (valid(y, m, d) && c >= prevIso) return c;
    }
    return null;
  }
  const ty = +today.slice(0, 4);
  for (let y = ty; y > ty - 8; y--) {
    const c = `${y}-${md}`;
    if (valid(y, m, d) && c <= today) return c;
  }
  return null;
}

export const isoToDmy = (iso: string) => `${iso.slice(8, 10)}/${iso.slice(5, 7)}/${iso.slice(0, 4)}`;

/** "1,23,456.78" / "₹ 500" / "500" → paise (> 0); blank → null; bad → NaN. */
export function parseAmount(raw: string): number | null {
  const t = raw.replace(/[,₹\s]/g, "");
  if (!t) return null;
  if (!/^\d+(\.\d{0,2})?$/.test(t)) return NaN;
  const [r, p = ""] = t.split(".");
  return Number(r) * 100 + Number((p + "00").slice(0, 2));
}

/**
 * A balance as printed: "12,500.00", "12500 Cr" → +; "-300", "300 Dr",
 * "300 OD" → − (overdrawn). Blank → null; bad → NaN.
 */
export function parseBalance(raw: string): number | null {
  let t = raw.trim().toLowerCase().replace(/[,₹\s]/g, "");
  if (!t) return null;
  let sign = 1;
  const suffix = /(dr|od|cr)\.?$/.exec(t);
  if (suffix) {
    if (suffix[1] !== "cr") sign = -1;
    t = t.slice(0, suffix.index);
  }
  if (t.startsWith("-")) {
    if (sign < 0) return NaN;
    sign = -1;
    t = t.slice(1);
  }
  const v = parseAmount(t);
  if (v === null) return suffix ? NaN : null;
  return v * sign;
}

/** Paise → "12,500.00" (unsigned). */
export const money = (paise: number) =>
  (Math.abs(paise) / 100).toLocaleString("en-IN", { minimumFractionDigits: 2, maximumFractionDigits: 2 });

/** Signed balance → "12,500.00 Cr" / "300.00 Dr". */
export const balanceText = (paise: number) => `${money(paise)} ${paise < 0 ? "Dr" : "Cr"}`;

export interface RowCheck {
  iso: string | null;
  amount: number | null; // signed: deposit +, withdrawal −
  typedBalance: number | null;
  /** The balance after this row from the chain (opening + Σ amounts). */
  running: number | null;
  /** Problems that block review; empty = row is complete. */
  errors: Partial<Record<Column, string>>;
  /** The typed balance disagrees with the chain. */
  mismatch: boolean;
}

export interface Chain {
  rows: RowCheck[];
  opening: number | null;
  closing: number | null;
  totalWithdrawals: number;
  totalDeposits: number;
  /** Rows that are filled in (trailing blank rows ignored). */
  count: number;
  errorCount: number;
  mismatchCount: number;
  /** Closing (chain) vs the last typed balance. */
  closingMatches: boolean | null;
}

/**
 * Validate every row and run the balance chain. The chain re-anchors on each
 * typed balance (as statement import does on the previous row's running
 * balance), so one mistyped balance flags one row, not every row after it.
 */
export function check(openingText: string, rows: DraftRow[], today: string): Chain {
  const opening = parseBalance(openingText);
  const filled = rows.length - [...rows].reverse().findIndex((r) => !isBlankRow(r));
  const count = rows.every(isBlankRow) ? 0 : filled;
  let prevIso: string | null = null;
  let chain = opening !== null && !Number.isNaN(opening) ? opening : null;
  let totalWithdrawals = 0;
  let totalDeposits = 0;
  let errorCount = 0;
  let mismatchCount = 0;
  let lastTyped: number | null = null;
  const out: RowCheck[] = rows.map((r, i) => {
    const errors: Partial<Record<Column, string>> = {};
    if (i >= count) return { iso: null, amount: null, typedBalance: null, running: null, errors, mismatch: false };
    const iso = parsePassbookDate(r.date, prevIso, today);
    if (!r.date.trim()) errors.date = "Date required";
    else if (!iso) errors.date = "Not a date (dd/mm/yyyy)";
    else if (iso > today) errors.date = "Date is in the future";
    else if (prevIso && iso < prevIso) errors.date = "Earlier than the row above";
    if (iso) prevIso = iso;
    if (!r.particulars.trim()) errors.particulars = "Particulars required";
    const w = parseAmount(r.withdrawal);
    const d = parseAmount(r.deposit);
    let amount: number | null = null;
    if (Number.isNaN(w)) errors.withdrawal = "Not an amount";
    if (Number.isNaN(d)) errors.deposit = "Not an amount";
    if (!errors.withdrawal && !errors.deposit) {
      const wv = w || null;
      const dv = d || null;
      if (wv && dv) errors.deposit = "Withdrawal or deposit, not both";
      else if (!wv && !dv) errors.withdrawal = "Withdrawal or deposit required";
      else amount = wv ? -wv : dv;
    }
    const typedBalance = parseBalance(r.balance);
    if (Number.isNaN(typedBalance)) errors.balance = "Not a balance (e.g. 1,250.00 Cr / Dr)";
    const tb = typedBalance !== null && !Number.isNaN(typedBalance) ? typedBalance : null;
    if (amount !== null) {
      if (amount < 0) totalWithdrawals -= amount;
      else totalDeposits += amount;
    }
    const running = chain !== null && amount !== null ? chain + amount : null;
    const mismatch = tb !== null && running !== null && tb !== running;
    if (mismatch) mismatchCount++;
    // Re-anchor on the typed balance; else carry the chain.
    chain = tb ?? running;
    if (tb !== null) lastTyped = tb;
    if (Object.keys(errors).length) errorCount++;
    return { iso, amount, typedBalance: tb, running, errors, mismatch };
  });
  const closing = count ? chain : opening !== null && !Number.isNaN(opening) ? opening : null;
  const lastRow = count ? out[count - 1] : null;
  return {
    rows: out,
    opening: opening !== null && !Number.isNaN(opening) ? opening : null,
    closing,
    totalWithdrawals,
    totalDeposits,
    count,
    errorCount,
    mismatchCount,
    closingMatches: lastRow && lastRow.typedBalance !== null && lastTyped !== null ? !lastRow.mismatch : null,
  };
}

/** The rows the backend receives (only the filled ones; assumes no errors). */
export function toPassbookRows(rows: DraftRow[], c: Chain): PassbookRow[] {
  return rows.slice(0, c.count).map((r, i) => {
    const rc = c.rows[i];
    const amount = rc.amount ?? 0;
    return {
      date: rc.iso ?? "",
      particulars: r.particulars.trim(),
      reference: r.reference.trim() || null,
      withdrawal: amount < 0 ? -amount : null,
      deposit: amount > 0 ? amount : null,
      balance: rc.typedBalance,
    };
  });
}

export const draftKey = (ledgerGuid: string) => `passbook.draft.${ledgerGuid}`;
export const LAST_DRAFT_KEY = "passbook.lastLedger";

export function parseDraft(json: string | null): PassbookDraft | null {
  if (!json) return null;
  try {
    const d = JSON.parse(json);
    if (!d || !Array.isArray(d.rows)) return null;
    return {
      company: String(d.company ?? ""),
      ledgerGuid: String(d.ledgerGuid ?? ""),
      label: String(d.label ?? ""),
      opening: String(d.opening ?? ""),
      rows: d.rows.map((r: Partial<DraftRow>) => ({ ...blankRow(), ...r })),
    };
  } catch {
    return null;
  }
}
