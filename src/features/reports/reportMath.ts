// Pure helpers behind the Reports screen: figures per basis, the group tree
// and its totals, periods, and the CSV export. No I/O here.
import type { ReportGroup, ReportLedger, ReportSums, ReportVoucherLine } from "../../lib/types";

/** Projected = Tally + not pushed; Tally only; Not pushed only. */
export type Basis = "projected" | "tally" | "unpushed";
/** Every unpushed entry, or only the fully reviewed ones (the next push). */
export type EntrySet = "all" | "reviewed";

/** One row's figures, paise, debit-positive. `npDr` / `npCr` = the not-pushed part. */
export interface Figures {
  opening: number;
  dr: number;
  cr: number;
  closing: number;
  npDr: number;
  npCr: number;
  npCount: number;
}

export const ZERO: Figures = { opening: 0, dr: 0, cr: 0, closing: 0, npDr: 0, npCr: 0, npCount: 0 };

export function add(a: Figures, b: Figures): Figures {
  return {
    opening: a.opening + b.opening,
    dr: a.dr + b.dr,
    cr: a.cr + b.cr,
    closing: a.closing + b.closing,
    npDr: a.npDr + b.npDr,
    npCr: a.npCr + b.npCr,
    npCount: a.npCount + b.npCount,
  };
}

export function sums(l: ReportLedger, entries: EntrySet): ReportSums {
  return entries === "reviewed" ? l.reviewed : l.unpushed;
}

/** A ledger's figures on a basis. */
export function figures(l: ReportLedger, basis: Basis, entries: EntrySet): Figures {
  const u = sums(l, entries);
  const withTally = basis !== "unpushed";
  const withUnpushed = basis !== "tally";
  const opening = (withTally ? l.tallyOpening : 0) + (withUnpushed ? u.before : 0);
  const npDr = withUnpushed ? u.dr : 0;
  const npCr = withUnpushed ? u.cr : 0;
  const dr = (withTally ? l.tallyDr : 0) + npDr;
  const cr = (withTally ? l.tallyCr : 0) + npCr;
  return { opening, dr, cr, closing: opening + dr - cr, npDr, npCr, npCount: withUnpushed ? u.count : 0 };
}

export function isZero(f: Figures): boolean {
  return f.opening === 0 && f.dr === 0 && f.cr === 0;
}

/** A row of a Group Summary: a group (drills to its contents) or a ledger. */
export interface Row {
  kind: "group" | "ledger";
  /** Group name, or ledger GUID. */
  id: string;
  name: string;
  f: Figures;
  /** Ledger only: not in Tally (known from unpushed entries alone). */
  notInTally?: boolean;
}

/** The group tree with every group's totals. */
export interface Tree {
  /** Group → its sub-groups and ledgers. */
  childGroups: Map<string, string[]>;
  childLedgers: Map<string, ReportLedger[]>;
  totals: Map<string, Figures>;
  /** Top level: primary groups + ledgers with no (known) group. */
  topGroups: string[];
  topLedgers: ReportLedger[];
  /** Parent of each group ("" = primary). */
  parentOf: Map<string, string>;
}

export function buildTree(groups: ReportGroup[], ledgers: ReportLedger[], basis: Basis, entries: EntrySet): Tree {
  const parentOf = new Map<string, string>();
  for (const g of groups) parentOf.set(g.name, g.parent);
  const childGroups = new Map<string, string[]>();
  const childLedgers = new Map<string, ReportLedger[]>();
  const topGroups: string[] = [];
  const topLedgers: ReportLedger[] = [];
  for (const g of groups) {
    if (g.parent && parentOf.has(g.parent) && g.parent !== g.name) {
      (childGroups.get(g.parent) ?? childGroups.set(g.parent, []).get(g.parent)!).push(g.name);
    } else topGroups.push(g.name);
  }
  const totals = new Map<string, Figures>();
  for (const l of ledgers) {
    const f = figures(l, basis, entries);
    if (l.parent && parentOf.has(l.parent)) {
      (childLedgers.get(l.parent) ?? childLedgers.set(l.parent, []).get(l.parent)!).push(l);
      // Add to the group and every ancestor (a loop stops the walk).
      let g: string | undefined = l.parent;
      const seen = new Set<string>();
      while (g && !seen.has(g)) {
        seen.add(g);
        totals.set(g, add(totals.get(g) ?? ZERO, f));
        g = parentOf.get(g);
      }
    } else topLedgers.push(l);
  }
  const byName = (a: string, b: string) => a.localeCompare(b);
  topGroups.sort(byName);
  for (const v of childGroups.values()) v.sort(byName);
  for (const v of childLedgers.values()) v.sort((a, b) => a.name.localeCompare(b.name));
  topLedgers.sort((a, b) => a.name.localeCompare(b.name));
  return { childGroups, childLedgers, totals, topGroups, topLedgers, parentOf };
}

/** The rows of one level (`group` = "" for the top), zero rows hidden. */
export function rowsOf(t: Tree, group: string, basis: Basis, entries: EntrySet, showZero = false): Row[] {
  const gs = group ? t.childGroups.get(group) ?? [] : t.topGroups;
  const ls = group ? t.childLedgers.get(group) ?? [] : t.topLedgers;
  const rows: Row[] = [];
  for (const g of gs) {
    const f = t.totals.get(g) ?? ZERO;
    if (showZero || !isZero(f)) rows.push({ kind: "group", id: g, name: g, f });
  }
  for (const l of ls) {
    const f = figures(l, basis, entries);
    if (showZero || !isZero(f)) rows.push({ kind: "ledger", id: l.guid, name: l.name, f, notInTally: !l.inTally });
  }
  return rows;
}

export function total(rows: Row[]): Figures {
  return rows.reduce((a, r) => add(a, r.f), ZERO);
}

/** Every ledger, flat (the Trial Balance's "ledger-wise" view). */
export function ledgerRows(ledgers: ReportLedger[], basis: Basis, entries: EntrySet, showZero = false): Row[] {
  return ledgers
    .map((l) => ({ kind: "ledger" as const, id: l.guid, name: l.name, f: figures(l, basis, entries), notInTally: !l.inTally }))
    .filter((r) => showZero || !isZero(r.f))
    .sort((a, b) => a.name.localeCompare(b.name));
}

/** The group path from the top to `group` (for the breadcrumb). */
export function pathTo(t: Tree, group: string): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  let g: string | undefined = group;
  while (g && !seen.has(g)) {
    seen.add(g);
    out.unshift(g);
    g = t.parentOf.get(g) || undefined;
    if (g && !t.parentOf.has(g)) break;
  }
  return out;
}

// --- Ledger vouchers ---------------------------------------------------------

export function voucherLines(lines: ReportVoucherLine[], basis: Basis, entries: EntrySet): ReportVoucherLine[] {
  return lines.filter((l) => {
    if (l.source === "tally") return basis !== "unpushed";
    if (basis === "tally") return false;
    return entries === "all" || l.reviewed;
  });
}

// --- Periods -----------------------------------------------------------------

export type PeriodId = "thisFY" | "lastFY" | "thisMonth" | "lastMonth" | "unpushed" | "custom";

const pad = (n: number) => String(n).padStart(2, "0");
const iso = (y: number, m: number, d: number) => `${y}-${pad(m)}-${pad(d)}`;
const lastDay = (y: number, m: number) => new Date(y, m, 0).getDate();

/** A preset's dates for `today` (YYYY-MM-DD). Indian FY = 1 Apr – 31 Mar. */
export function presetRange(p: Exclude<PeriodId, "unpushed" | "custom">, today: string): [string, string] {
  const [y, m] = today.split("-").map(Number);
  const fy = m >= 4 ? y : y - 1;
  switch (p) {
    case "thisFY":
      return [iso(fy, 4, 1), iso(fy + 1, 3, 31)];
    case "lastFY":
      return [iso(fy - 1, 4, 1), iso(fy, 3, 31)];
    case "thisMonth":
      return [iso(y, m, 1), iso(y, m, lastDay(y, m))];
    case "lastMonth": {
      const ly = m === 1 ? y - 1 : y;
      const lm = m === 1 ? 12 : m - 1;
      return [iso(ly, lm, 1), iso(ly, lm, lastDay(ly, lm))];
    }
  }
}

// --- Money -------------------------------------------------------------------

/** "₹1,234.00 Dr" / "₹1,234.00 Cr" / "" for zero. */
export function balance(paise: number, rupee: (p: number) => string): string {
  if (paise === 0) return "";
  return `${rupee(paise)} ${paise > 0 ? "Dr" : "Cr"}`;
}

export function amount(paise: number, rupee: (p: number) => string): string {
  return paise === 0 ? "" : rupee(paise);
}

// --- CSV ---------------------------------------------------------------------

function cell(v: string | number): string {
  const s = String(v);
  return /[",\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}

export function csv(rows: (string | number)[][]): string {
  return rows.map((r) => r.map(cell).join(",")).join("\r\n") + "\r\n";
}

/** Paise → "1234.56" (signed), for CSV. */
export function plain(paise: number): string {
  return (paise / 100).toFixed(2);
}
