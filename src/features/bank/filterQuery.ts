// Query language for the Day Book filter bar. The vocabulary is built around
// what an accountant actually asks for — "this financial year", "credit",
// "contra", "deleted" — rather than the underlying schema. A bare word like
// `contra` or `cr` resolves to the right structured clause; power users can
// still type explicit `field:value` tokens. The backend only ever sees the
// structured EntryQuery; the string form is purely for the UI.
import type { EntryFilterContext, EntryQuery, FilterClause } from "../../lib/types";
import { companyName } from "../../lib/companies";

export type Clause = FilterClause;
export type QueryItem = Clause | { text: string };

export const KNOWN_FIELDS = [
  "date",
  "period",
  "amount",
  "direction",
  "company",
  "ledger",
  "type",
  "status",
  "statement",
  "expense",
  "addon",
  "category",
  // Classify Bank only: the review status (applied by the screen, not the
  // Day Book query backend).
  "review",
];
const KEYED_FIELDS = new Set(["statement", "expense"]);
const CONTAINS_FIELDS = new Set(["ledger", "statement", "expense", "category"]);
const COMPARATOR_FIELDS = new Set(["date", "amount"]);

// Longest-first so ">=" wins over ">".
const OP_SYMBOLS: [string, string][] = [
  [">=", "ge"],
  ["<=", "le"],
  ["!=", "ne"],
  [">", "gt"],
  ["<", "lt"],
  ["=", "eq"],
];
const OP_TO_SYMBOL: Record<string, string> = { ge: ">=", le: "<=", ne: "!=", gt: ">", lt: "<", eq: "" };

// --- Accountant vocabulary -------------------------------------------------
// Each term is a friendly concept that maps to one structured clause. Used both
// to suggest from bare words and to label the resulting chips.

export interface SmartTerm {
  /** Canonical label shown in the chip and the dropdown. */
  label: string;
  field: string;
  /** Sub-key of a keyed field (`expense.source`). */
  key?: string;
  value: string;
  /** Extra words (besides the label) that should surface this term. */
  keywords: string[];
}

export const SMART_TERMS: SmartTerm[] = [
  // Direction (relative to the bank account).
  { label: "credit (money in)", field: "direction", value: "cr", keywords: ["cr", "credit", "deposit", "inflow", "received", "money in", "incoming"] },
  { label: "debit (money out)", field: "direction", value: "dr", keywords: ["dr", "debit", "withdrawal", "outflow", "paid", "spent", "money out", "outgoing"] },
  // Transaction kind.
  { label: "contra (same-company transfer)", field: "type", value: "contra", keywords: ["contra", "transfer", "self transfer"] },
  { label: "fund transfer (intercompany)", field: "type", value: "fundTransfer", keywords: ["fund transfer", "fundtransfer", "intercompany", "inter company"] },
  { label: "split across ledgers", field: "type", value: "split", keywords: ["split", "split entry", "multiple ledgers"] },
  { label: "normal entry", field: "type", value: "normal", keywords: ["normal", "regular"] },
  // Status / lifecycle.
  { label: "unclassified (incomplete)", field: "status", value: "incomplete", keywords: ["incomplete", "unclassified", "pending", "open", "todo", "unbooked"] },
  { label: "classified (valid)", field: "status", value: "valid", keywords: ["valid", "classified", "complete", "done", "booked"] },
  { label: "overridden", field: "status", value: "overridden", keywords: ["overridden", "override"] },
  { label: "pushed to Tally (voucher)", field: "status", value: "voucher", keywords: ["voucher", "pushed", "tally"] },
  // Entries the phone enriched (metadata.expense.source = mobile).
  { label: "mobile (from the phone)", field: "expense", key: "source", value: "mobile", keywords: ["mobile", "phone", "app"] },
  { label: "deleted", field: "status", value: "deleted", keywords: ["deleted", "removed", "trash", "skipped"] },
  // Periods (Indian financial year = 1 Apr – 31 Mar).
  { label: "this financial year", field: "period", value: "thisFY", keywords: ["this financial year", "this fy", "current fy", "cfy", "this year"] },
  { label: "previous financial year", field: "period", value: "prevFY", keywords: ["previous financial year", "prev fy", "last fy", "last financial year", "lfy", "last year"] },
  { label: "this month", field: "period", value: "thisMonth", keywords: ["this month", "current month"] },
  { label: "last month", field: "period", value: "lastMonth", keywords: ["last month", "previous month"] },
  { label: "today", field: "period", value: "today", keywords: ["today"] },
];

/** Classify Bank's review-status vocabulary (offered only on that screen). */
export const REVIEW_TERMS: SmartTerm[] = [
  { label: "to assign", field: "review", value: "toAssign", keywords: ["to assign", "assign", "choose", "missing"] },
  { label: "to review", field: "review", value: "toReview", keywords: ["to review", "review", "check", "auto"] },
  { label: "reviewed", field: "review", value: "reviewed", keywords: ["reviewed", "accepted", "ready"] },
  { label: "waiting for the opposite entry", field: "review", value: "potential", keywords: ["potential", "opposite", "waiting"] },
  { label: "not classified yet", field: "review", value: "unclassified", keywords: ["unclassified", "new"] },
  { label: "pushed (review)", field: "review", value: "pushed", keywords: ["pushed"] },
];

function smartTerm(field: string, value: string, key: string | null = null): SmartTerm | undefined {
  return [...SMART_TERMS, ...REVIEW_TERMS].find((t) => t.field === field && t.value === value && (t.key ?? null) === key);
}

// --- Flexible date parsing -------------------------------------------------
// Accountants type dates loosely: "2/5", "02/05/2025", "2-5-25". We accept
// d/m, d/m/yy, d/m/yyyy with either separator, infer a missing year, and
// serialize to ISO (YYYY-MM-DD) before anything reaches the backend.

const pad2 = (n: number) => String(n).padStart(2, "0");
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

function isValidYMD(y: number, m: number, d: number): boolean {
  if (m < 1 || m > 12 || d < 1 || d > 31) return false;
  const dt = new Date(y, m - 1, d);
  return dt.getFullYear() === y && dt.getMonth() === m - 1 && dt.getDate() === d;
}

/** Pretty ISO → "2 May 2025". Falls back to the raw string if not ISO. */
export function humanDate(iso: string): string {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(iso);
  if (!m) return iso;
  return `${Number(m[3])} ${MONTHS[Number(m[2]) - 1]} ${m[1]}`;
}

/**
 * The latest year for which (year, month, day) is a valid date not after
 * `anchorEnd` — i.e. the "last occurrence" of that day/month up to the anchor.
 */
function inferYear(month: number, day: number, anchorEnd: string): number | null {
  const am = /^(\d{4})-(\d{2})-(\d{2})$/.exec(anchorEnd);
  const a = am
    ? { y: +am[1], m: +am[2], d: +am[3] }
    : (() => {
        const t = new Date();
        return { y: t.getFullYear(), m: t.getMonth() + 1, d: t.getDate() };
      })();
  // Start at the anchor's year; step back one if that date hasn't occurred yet.
  let y = a.y;
  if (month > a.m || (month === a.m && day > a.d)) y -= 1;
  // Walk back to the nearest year where the date actually exists (e.g. 29 Feb).
  for (let i = 0; i < 8; i++, y--) {
    if (isValidYMD(y, month, day)) return y;
  }
  return null;
}

/**
 * Parse one loosely-typed date to ISO, inferring a missing year as the last
 * occurrence on/before `anchorEnd`. Returns null if it isn't a date.
 */
export function parseFlexibleDate(raw: string, anchorEnd: string): string | null {
  const s = raw.trim();
  if (!s) return null;
  // Already ISO (e.g. straight from a date picker).
  const iso = /^(\d{4})-(\d{1,2})-(\d{1,2})$/.exec(s);
  if (iso) {
    const [y, m, d] = [+iso[1], +iso[2], +iso[3]];
    return isValidYMD(y, m, d) ? `${y}-${pad2(m)}-${pad2(d)}` : null;
  }
  // d/m, d/m/yy, d/m/yyyy with '/' or '-' separators.
  const m = /^(\d{1,2})[/-](\d{1,2})(?:[/-](\d{2}|\d{4}))?$/.exec(s);
  if (!m) return null;
  const day = +m[1];
  const month = +m[2];
  let year: number | null;
  if (m[3] != null) {
    year = m[3].length === 2 ? 2000 + +m[3] : +m[3];
  } else {
    year = inferYear(month, day, anchorEnd);
  }
  if (year == null || !isValidYMD(year, month, day)) return null;
  return `${year}-${pad2(month)}-${pad2(day)}`;
}

/** Frontend mirror of the backend `period_range` (Indian FY = 1 Apr–31 Mar). */
export function periodRange(value: string, today = new Date()): { start: string; end: string } | null {
  const Y = today.getFullYear();
  const M = today.getMonth() + 1;
  const D = today.getDate();
  const ymd = (y: number, mo: number, d: number) => `${y}-${pad2(mo)}-${pad2(d)}`;
  const lastDay = (y: number, mo: number) => new Date(y, mo, 0).getDate();
  const fy = (sy: number) => ({ start: ymd(sy, 4, 1), end: ymd(sy + 1, 3, 31) });
  const curFyStart = M >= 4 ? Y : Y - 1;
  switch (value) {
    case "thisFY":
    case "thisFinancialYear":
      return fy(curFyStart);
    case "prevFY":
    case "previousFinancialYear":
    case "lastFY":
      return fy(curFyStart - 1);
    case "today":
      return { start: ymd(Y, M, D), end: ymd(Y, M, D) };
    case "thisMonth":
      return { start: ymd(Y, M, 1), end: ymd(Y, M, lastDay(Y, M)) };
    case "lastMonth": {
      const ly = M === 1 ? Y - 1 : Y;
      const lm = M === 1 ? 12 : M - 1;
      return { start: ymd(ly, lm, 1), end: ymd(ly, lm, lastDay(ly, lm)) };
    }
    default:
      return null;
  }
}

/**
 * The date a bare `dd/mm` should anchor its year to: the end of the newest
 * date/period filter already in the query, else today. So `on 2/5` with a
 * `prevFY` filter present resolves into the previous financial year.
 */
export function dateAnchorEnd(items: QueryItem[], todayISO: string): string {
  let end: string | null = null;
  const bump = (v: string) => {
    if (!end || v > end) end = v;
  };
  for (const it of items) {
    if (!isClause(it) || it.negate) continue;
    if (it.field === "period") {
      const r = periodRange(it.value);
      if (r) bump(r.end);
    } else if (it.field === "date") {
      if (it.op === "between") {
        const b = it.value.split("..")[1];
        if (b) bump(b);
      } else if (it.op === "le" || it.op === "lt" || it.op === "eq") {
        bump(it.value);
      }
    }
  }
  return end ?? todayISO;
}

const BETWEEN_SPLIT = /\s+and\s+|\s+to\s+|\s*\.\.\s*|\s*,\s*/i;

/** Detect a `on …` / `between …` date expression being typed. */
export function isDateModeInput(input: string): { kind: "on" | "between"; rest: string } | null {
  const m = /^(on|between)\b[:\s]?\s*(.*)$/i.exec(input);
  if (!m) return null;
  return { kind: m[1].toLowerCase() as "on" | "between", rest: m[2] };
}

function addYears(iso: string, n: number): string {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(iso);
  if (!m) return iso;
  return `${+m[1] + n}-${m[2]}-${m[3]}`;
}

/**
 * Parse a typed `on …` / `between …` expression into a date clause, or null if
 * it isn't complete/valid yet. `between` endpoints are anchored to `anchorEnd`
 * and the end is rolled forward a year if it lands before the start (so
 * `between 1/4 and 31/3` spans a financial year).
 */
export function parseDateExpression(input: string, anchorEnd: string): Clause | null {
  const dm = isDateModeInput(input);
  if (!dm) return null;
  if (dm.kind === "on") {
    const iso = parseFlexibleDate(dm.rest, anchorEnd);
    return iso ? { field: "date", op: "eq", key: null, value: iso, negate: false } : null;
  }
  const parts = dm.rest.split(BETWEEN_SPLIT).map((s) => s.trim()).filter(Boolean);
  if (parts.length < 2) return null;
  const a = parseFlexibleDate(parts[0], anchorEnd);
  let b = parseFlexibleDate(parts[1], anchorEnd);
  if (!a || !b) return null;
  if (b < a) b = addYears(b, 1);
  return { field: "date", op: "between", key: null, value: `${a}..${b}`, negate: false };
}

/** Split a typed `between` body into its two raw date parts (for the picker). */
export function splitBetween(rest: string): [string, string] {
  const parts = rest.split(BETWEEN_SPLIT).map((s) => s.trim());
  return [parts[0] ?? "", parts[1] ?? ""];
}

export function isClause(i: QueryItem): i is Clause {
  return (i as Clause).field !== undefined;
}

function defaultOp(field: string): string {
  return CONTAINS_FIELDS.has(field) ? "contains" : "eq";
}

function stripQuotes(v: string): string {
  return v.length >= 2 && v.startsWith('"') && v.endsWith('"') ? v.slice(1, -1) : v;
}

function quoteIfNeeded(v: string): string {
  return /\s/.test(v) ? `"${v}"` : v;
}

/** Split on whitespace, keeping `"quoted segments"` together. */
export function tokenize(s: string): string[] {
  const out: string[] = [];
  let cur = "";
  let inq = false;
  for (const ch of s) {
    if (ch === '"') {
      inq = !inq;
      cur += ch;
    } else if (/\s/.test(ch) && !inq) {
      if (cur) out.push(cur);
      cur = "";
    } else {
      cur += ch;
    }
  }
  if (cur) out.push(cur);
  return out;
}

function clause(field: string, value: string, op = defaultOp(field), negate = false): Clause {
  return { field, op, key: null, value, negate };
}

/** Parse one token into a clause, or free text if it isn't a known field. */
export function parseToken(raw: string): QueryItem {
  let t = raw;
  let negate = false;
  if (t.startsWith("-") && t.length > 1 && t.includes(":")) {
    negate = true;
    t = t.slice(1);
  }
  const ci = t.indexOf(":");
  if (ci < 0) return { text: raw };

  const head = t.slice(0, ci);
  let value = t.slice(ci + 1);
  let field = head;
  let key: string | null = null;
  const di = head.indexOf(".");
  if (di >= 0) {
    field = head.slice(0, di);
    key = head.slice(di + 1) || null;
  }
  if (!KNOWN_FIELDS.includes(field)) return { text: raw };

  let op = defaultOp(field);
  if (field === "date" && value.includes("..")) {
    op = "between";
  } else if (COMPARATOR_FIELDS.has(field)) {
    for (const [sym, o] of OP_SYMBOLS) {
      if (value.startsWith(sym)) {
        op = o;
        value = value.slice(sym.length);
        break;
      }
    }
  }
  return { field, op, key, value: stripQuotes(value), negate };
}

/** Render a clause back to its typed form (used when editing a chip). */
export function serializeClause(c: Clause): string {
  const head = c.key ? `${c.field}.${c.key}` : c.field;
  if (c.field === "date" && c.op === "between") return `${c.negate ? "-" : ""}${head}:${c.value}`;
  const op = COMPARATOR_FIELDS.has(c.field) ? OP_TO_SYMBOL[c.op] ?? "" : "";
  return `${c.negate ? "-" : ""}${head}:${op}${quoteIfNeeded(c.value)}`;
}

/** A short, human label for a clause chip. */
/** `statement.fileHash:<hash>` — "this one statement" (the import hand-off). */
export function statementClause(fileHash: string): Clause {
  return { field: "statement", op: "contains", key: "fileHash", value: fileHash, negate: false };
}

function isStatementFileClause(c: Clause): boolean {
  return c.field === "statement" && c.key === "fileHash" && !c.negate && c.value.length >= 16;
}

export function clauseChipLabel(c: Clause): string {
  const not = c.negate ? "not " : "";
  if (c.field === "statement" && c.key === "fileHash")
    return c.value.startsWith("passbook:")
      ? `${not}passbook entry ${c.value.slice(9, 17)}…`
      : `${not}imported statement ${c.value.slice(0, 8)}…`;
  // Friendly concepts (direction/period/type/status) read as their label.
  const term = smartTerm(c.field, c.value, c.key);
  if (term) return `${not}${term.label}`;
  if (c.field === "date") {
    if (c.op === "between") {
      const [a, b] = c.value.split("..");
      return `${not}${humanDate(a)} → ${humanDate(b)}`;
    }
    const verb: Record<string, string> =
      { eq: "on", ge: "from", gt: "after", le: "until", lt: "before", ne: "not on" };
    return `${not}${verb[c.op] ?? c.op} ${humanDate(c.value)}`;
  }
  if (c.field === "addon") return `${not}add-on: ${c.value}`;
  if (c.field === "company") return `${not}company: ${companyName(c.value)}`;
  const head = c.key ? `${c.field}.${c.key}` : c.field;
  const sym = COMPARATOR_FIELDS.has(c.field) && c.op !== "eq" ? `${OP_TO_SYMBOL[c.op] ?? c.op} ` : "";
  return `${not}${head}: ${sym}${c.value}`;
}

/** Whether the committed filters ask to see soft-deleted rows. */
export function wantsDeleted(items: QueryItem[]): boolean {
  return items.some((i) => isClause(i) && !i.negate && i.field === "status" && i.value === "deleted");
}

/**
 * The implicit date window applied when the user hasn't given a date/period:
 * an empty query defaults to **last month**; any other filter (with no date)
 * defaults to **this financial year**. Returns null once an explicit
 * date/period filter is present. The chip is implicit (not shown in the bar).
 */
export function implicitDateDefault(items: QueryItem[]): Clause | null {
  const clauses = items.filter(isClause);
  const hasText = items.some((i) => !isClause(i));
  const hasDateOrPeriod = clauses.some((c) => c.field === "date" || c.field === "period");
  if (hasDateOrPeriod) return null;
  // One statement is already a bounded set (its own period) — a date window
  // would hide an import of an older period.
  if (clauses.some(isStatementFileClause)) return null;
  const empty = clauses.length === 0 && !hasText;
  return clause("period", empty ? "lastMonth" : "thisFY");
}

/** Human label for the implicit default ("last month" / "this financial year"). */
export function implicitDateDefaultLabel(items: QueryItem[]): string | null {
  const def = implicitDateDefault(items);
  return def ? clauseChipLabel(def) : null;
}

/** Build the structured query the backend consumes from committed items. */
export function itemsToQuery(
  items: QueryItem[],
  page?: { limit: number; offset: number }
): EntryQuery {
  const clauses = items.filter(isClause);
  const text = items
    .filter((i): i is { text: string } => !isClause(i))
    .map((i) => i.text)
    .join(" ")
    .trim();
  const def = implicitDateDefault(items);
  return {
    clauses: def ? [...clauses, def] : clauses,
    text: text || null,
    // Deleted rows are hidden unless a `deleted` filter explicitly asks for them.
    includeDeleted: wantsDeleted(items),
    limit: page?.limit ?? null,
    offset: page?.offset ?? null,
  };
}

export interface Suggestion {
  /** What to show in the dropdown. */
  display: string;
  /** The new input string after the suggestion is applied. */
  apply: string;
  /** Whether applying commits the token (a value) vs continues typing (a field). */
  commit: boolean;
}

/** Suggestions for the token currently being typed, from the data context. */
export function computeSuggestions(
  input: string,
  ctx: EntryFilterContext,
  extraTerms: SmartTerm[] = []
): Suggestion[] {
  const terms = [...SMART_TERMS, ...extraTerms];
  const ci = input.indexOf(":");

  // Field stage (no colon yet) — or a `statement.`/`expense.` key prompt.
  if (ci < 0) {
    const dot = input.indexOf(".");
    if (dot >= 0) {
      const field = input.slice(0, dot);
      const partial = input.slice(dot + 1).toLowerCase();
      const keys = field === "statement" ? ctx.statementKeys : field === "expense" ? ctx.expenseKeys : [];
      return keys
        .filter((k) => k.toLowerCase().startsWith(partial))
        .map((k) => ({ display: `${field}.${k}:`, apply: `${field}.${k}:`, commit: false }));
    }

    const negated = input.startsWith("-");
    const lead = input.replace(/^-/, "").toLowerCase().trim();
    const neg = negated ? "-" : "";
    const out: Suggestion[] = [];

    // 0) Date keywords: selecting one opens the date picker (doesn't commit).
    if (!negated) {
      for (const [kw, label] of [["on", "on — a specific date"], ["between", "between — a date range"]]) {
        if (!lead || kw.startsWith(lead)) out.push({ display: label, apply: `${kw} `, commit: false });
      }
    }

    // 1) Accountant vocabulary: bare words resolve to a ready-made clause.
    if (lead) {
      for (const term of terms) {
        const hay = [term.label, ...term.keywords];
        if (hay.some((h) => h.toLowerCase().includes(lead))) {
          out.push({ display: term.label, apply: neg + serializeClause({ ...clause(term.field, term.value), key: term.key ?? null }), commit: true });
        }
      }
      // 2) Live values: company / ledger names typed directly.
      // Companies are filtered by GUID (rename-proof); the name is the label.
      for (const c of ctx.companies) {
        if (c.name.toLowerCase().includes(lead)) {
          out.push({ display: `company: ${c.name}`, apply: `${neg}company:${quoteIfNeeded(c.guid)}`, commit: true });
        }
      }
      const seenLedger = new Set<string>();
      for (const l of ctx.ledgers) {
        if (l.name.toLowerCase().includes(lead) && !seenLedger.has(l.name)) {
          seenLedger.add(l.name);
          out.push({ display: `ledger: ${l.name}`, apply: `${neg}ledger:${quoteIfNeeded(l.name)}`, commit: true });
        }
      }
      // 2b) Expense category values, as bare words (e.g. "travel" → category: Travel).
      for (const cat of ctx.expenseValues.category) {
        if (cat.toLowerCase().includes(lead)) {
          out.push({ display: `category: ${cat}`, apply: `${neg}category:${quoteIfNeeded(cat)}`, commit: true });
        }
      }
    }

    // 3) Explicit fields (power users) — when the lead looks like a field name.
    for (const f of ctx.fields) {
      if (!lead || f.startsWith(lead)) {
        out.push({ display: `${f}:`, apply: neg + (KEYED_FIELDS.has(f) ? `${f}.` : `${f}:`), commit: false });
      }
    }

    return out.slice(0, 40);
  }

  // Value stage.
  const head = input.slice(0, ci);
  const negPrefix = head.startsWith("-") ? "-" : "";
  const cleanHead = head.replace(/^-/, "");
  const partial = input.slice(ci + 1).toLowerCase();
  let field = cleanHead;
  let key: string | null = null;
  const dot = cleanHead.indexOf(".");
  if (dot >= 0) {
    field = cleanHead.slice(0, dot);
    key = cleanHead.slice(dot + 1);
  }

  // Enum-ish fields whose values come from the vocabulary read as labels.
  if (field === "direction" || field === "period" || field === "type" || field === "status" || field === "review") {
    return terms.filter((t) => t.field === field)
      .filter((t) => t.label.toLowerCase().includes(partial) || t.value.toLowerCase().includes(partial))
      .map((t) => ({ display: t.label, apply: `${negPrefix}${field}:${t.value}`, commit: true }));
  }

  if (field === "company") {
    return ctx.companies
      .filter((c) => c.name.toLowerCase().includes(partial))
      .slice(0, 30)
      .map((c) => ({ display: c.name, apply: `${negPrefix}${cleanHead}:${quoteIfNeeded(c.guid)}`, commit: true }));
  }
  let values: string[] = [];
  if (field === "ledger") values = ctx.ledgers.map((l) => l.name);
  else if (field === "addon") values = ctx.addonValues;
  else if (field === "category") values = ctx.expenseValues.category;
  else if (field === "expense" && key)
    values = (ctx.expenseValues as unknown as Record<string, string[]>)[key] ?? [];

  return values
    .filter((v) => v.toLowerCase().includes(partial))
    .slice(0, 30)
    .map((v) => ({ display: v, apply: `${negPrefix}${cleanHead}:${quoteIfNeeded(v)}`, commit: true }));
}
