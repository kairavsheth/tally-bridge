// Query language for the Classify Trades filter bar — the trade-group analogue of
// the Day Book's `filterQuery`. It reuses the Day Book's generic clause type and
// pure date/period helpers (so a `date`/`period` chip behaves identically) but
// defines its own accountant-facing vocabulary: bare words like `ready`, `sell`,
// `bonus`, `pushed`, a company/investor/broker name, or `this financial year`
// resolve to a structured clause; `field:value` tokens work for power users.
// Unlike the Day Book (SQL-backed), trade groups are all loaded client-side, so
// the filter is applied here by `applyTradeFilter`.
import type { TradeGroupRow } from "../../lib/types";
import { companyName } from "../../lib/companies";
import {
  humanDate,
  isClause,
  periodRange,
  type Clause,
  type QueryItem,
  type Suggestion,
} from "../bank/filterQuery";
import {
  hasPendingCorporateAction,
  isBonus,
  isDemerger,
  isMerger,
  isRightIssue,
  isGift,
  isIpo,
  isSplit,
} from "./format";

export type { QueryItem, Suggestion } from "../bank/filterQuery";
export { isClause, dateAnchorEnd, isDateModeInput, parseDateExpression } from "../bank/filterQuery";

/** Distinct values for autocomplete, drawn from the loaded groups. */
export interface TradeFilterContext {
  /** Company GUIDs (the filter value; shown by name). */
  companies: string[];
  investors: string[];
  brokers: string[];
}

/** A group's status (from the auto-classify + review system), for `status:`. */
export type StatusResolver = (g: TradeGroupRow) => string | undefined;

// `import` (an import/file id) isn't offered in suggestions — Import Trades
// sets it to open this screen on the files it just imported.
const KNOWN_FIELDS = ["company", "investor", "broker", "status", "kind", "source", "date", "period", "import"];
// Fields whose value is matched as a case-insensitive substring (names), vs the
// enum fields matched exactly.
const CONTAINS_FIELDS = new Set(["company", "investor", "broker"]);

interface SmartTerm {
  label: string;
  field: string;
  value: string;
  keywords: string[];
}

const SMART_TERMS: SmartTerm[] = [
  // Status (auto-classify + review system).
  { label: "to assign", field: "status", value: "toAssign", keywords: ["to assign", "assign", "choose", "missing", "unassigned", "suggestions", "needs attention"] },
  { label: "to review", field: "status", value: "toReview", keywords: ["to review", "review", "verify", "auto", "unverified", "needs attention"] },
  { label: "reviewed", field: "status", value: "reviewed", keywords: ["reviewed", "ready", "done", "confirmed"] },
  { label: "not yet classified", field: "status", value: "unclassified", keywords: ["new", "unclassified", "not classified"] },
  { label: "pushed to Tally", field: "status", value: "pushed", keywords: ["pushed", "voucher", "tally", "posted"] },
  { label: "deleted", field: "status", value: "deleted", keywords: ["deleted", "removed", "trash"] },
  // Trade kind.
  { label: "buy", field: "kind", value: "buy", keywords: ["buy", "purchase", "bought"] },
  { label: "sell", field: "kind", value: "sell", keywords: ["sell", "sale", "sold"] },
  { label: "bonus", field: "kind", value: "bonus", keywords: ["bonus"] },
  { label: "demerger", field: "kind", value: "demerger", keywords: ["demerger", "demerge", "de-merge"] },
  { label: "split / consolidation", field: "kind", value: "split", keywords: ["split", "consolidation", "subdivision"] },
  { label: "rights issue", field: "kind", value: "rightIssue", keywords: ["rights", "right issue", "rights issue"] },
  { label: "IPO / FPO / OFS allotment", field: "kind", value: "ipo", keywords: ["ipo", "fpo", "ofs", "offer for sale", "allotment", "ipo allotment"] },
  { label: "merger", field: "kind", value: "merger", keywords: ["merger", "amalgamation", "merged"] },
  { label: "buyback", field: "kind", value: "buyback", keywords: ["buyback", "buy back", "tender"] },
  { label: "gift received", field: "kind", value: "giftIn", keywords: ["gift received", "gift in", "gifted to me", "gift"] },
  { label: "gift given", field: "kind", value: "giftOut", keywords: ["gift given", "gift out", "gifted", "gift"] },
  { label: "corporate action", field: "kind", value: "corporateAction", keywords: ["corporate action", "corporate", "ca"] },
  { label: "corporate action — voucher pending", field: "kind", value: "caPending", keywords: ["ca pending", "corporate action pending", "blocked"] },
  // Source.
  { label: "contract note", field: "source", value: "contractNote", keywords: ["contract note", "contract", "contractnote", "note"] },
  { label: "report", field: "source", value: "report", keywords: ["report", "transaction report"] },
  { label: "IPO / FPO / OFS allotments", field: "source", value: "ipo", keywords: ["ipo allotments", "ipo", "fpo", "ofs"] },
  { label: "corporate actions screen", field: "source", value: "corporateAction", keywords: ["corporate actions screen", "fetched", "api"] },
  { label: "off-market trades", field: "source", value: "offMarket", keywords: ["off-market", "off market", "offmarket"] },
  { label: "gifts", field: "source", value: "gift", keywords: ["gifts", "gift"] },
  // Periods (Indian financial year = 1 Apr – 31 Mar).
  { label: "this financial year", field: "period", value: "thisFY", keywords: ["this financial year", "this fy", "current fy", "cfy", "this year"] },
  { label: "previous financial year", field: "period", value: "prevFY", keywords: ["previous financial year", "prev fy", "last fy", "last financial year", "lfy", "last year"] },
  { label: "this month", field: "period", value: "thisMonth", keywords: ["this month", "current month"] },
  { label: "last month", field: "period", value: "lastMonth", keywords: ["last month", "previous month"] },
  { label: "today", field: "period", value: "today", keywords: ["today"] },
];

const ENUM_FIELDS = new Set(["status", "kind", "source", "period"]);

function smartTerm(field: string, value: string): SmartTerm | undefined {
  return SMART_TERMS.find((t) => t.field === field && t.value === value);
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

function clause(field: string, value: string, op = defaultOp(field), negate = false): Clause {
  return { field, op, key: null, value, negate };
}

/** Parse one token into a clause, or free text if it isn't a known field. */
export function tradeParseToken(raw: string): QueryItem {
  let t = raw;
  let negate = false;
  if (t.startsWith("-") && t.length > 1 && t.includes(":")) {
    negate = true;
    t = t.slice(1);
  }
  const ci = t.indexOf(":");
  if (ci < 0) return { text: raw };
  const field = t.slice(0, ci);
  let value = t.slice(ci + 1);
  if (!KNOWN_FIELDS.includes(field)) return { text: raw };
  let op = defaultOp(field);
  if (field === "date" && value.includes("..")) op = "between";
  return { field, op, key: null, value: stripQuotes(value), negate };
}

function serializeClause(c: Clause): string {
  if (c.field === "date" && c.op === "between") return `${c.negate ? "-" : ""}date:${c.value}`;
  return `${c.negate ? "-" : ""}${c.field}:${quoteIfNeeded(c.value)}`;
}

/** A short, human label for a clause chip. */
export function tradeChipLabel(c: Clause): string {
  const not = c.negate ? "not " : "";
  const term = smartTerm(c.field, c.value);
  if (term) return `${not}${term.label}`;
  if (c.field === "import") return `${not}imported file #${c.value}`;
  if (c.field === "date") {
    if (c.op === "between") {
      const [a, b] = c.value.split("..");
      return `${not}${humanDate(a)} → ${humanDate(b)}`;
    }
    return `${not}on ${humanDate(c.value)}`;
  }
  if (c.field === "company") return `${not}company: ${companyName(c.value)}`;
  return `${not}${c.field}: ${c.value}`;
}

/** Suggestions for the token currently being typed, from the data context. */
export function tradeComputeSuggestions(input: string, ctx: TradeFilterContext): Suggestion[] {
  const ci = input.indexOf(":");

  // Field stage (no colon yet).
  if (ci < 0) {
    const negated = input.startsWith("-");
    const lead = input.replace(/^-/, "").toLowerCase().trim();
    const neg = negated ? "-" : "";
    const out: Suggestion[] = [];

    // Date keywords open the date picker (don't commit).
    if (!negated) {
      for (const [kw, label] of [
        ["on", "on — a specific date"],
        ["between", "between — a date range"],
      ]) {
        if (!lead || kw.startsWith(lead)) out.push({ display: label, apply: `${kw} `, commit: false });
      }
    }

    if (lead) {
      // Accountant vocabulary: bare words resolve to a ready-made clause.
      for (const term of SMART_TERMS) {
        if ([term.label, ...term.keywords].some((h) => h.toLowerCase().includes(lead))) {
          out.push({ display: term.label, apply: neg + serializeClause(clause(term.field, term.value)), commit: true });
        }
      }
      // Live values: company / investor / broker names typed directly.
      for (const [field, values] of [
        ["company", ctx.companies],
        ["investor", ctx.investors],
        ["broker", ctx.brokers],
      ] as const) {
        for (const v of values) {
          // A company is matched by name but filtered by its GUID.
          const label = field === "company" ? companyName(v) : v;
          if (label.toLowerCase().includes(lead)) {
            out.push({ display: `${field}: ${label}`, apply: `${neg}${field}:${quoteIfNeeded(v)}`, commit: true });
          }
        }
      }
    }

    // Explicit fields (power users).
    for (const f of KNOWN_FIELDS) {
      if (f === "import") continue;
      if (!lead || f.startsWith(lead)) out.push({ display: `${f}:`, apply: `${neg}${f}:`, commit: false });
    }
    return out.slice(0, 40);
  }

  // Value stage.
  const head = input.slice(0, ci);
  const negPrefix = head.startsWith("-") ? "-" : "";
  const field = head.replace(/^-/, "");
  const partial = input.slice(ci + 1).toLowerCase();

  if (ENUM_FIELDS.has(field)) {
    return SMART_TERMS.filter((t) => t.field === field)
      .filter((t) => t.label.toLowerCase().includes(partial) || t.value.toLowerCase().includes(partial))
      .map((t) => ({ display: t.label, apply: `${negPrefix}${field}:${t.value}`, commit: true }));
  }

  let values: string[] = [];
  if (field === "company") values = ctx.companies;
  else if (field === "investor") values = ctx.investors;
  else if (field === "broker") values = ctx.brokers;

  const label = (v: string) => (field === "company" ? companyName(v) : v);
  return values
    .filter((v) => label(v).toLowerCase().includes(partial))
    .slice(0, 30)
    .map((v) => ({ display: label(v), apply: `${negPrefix}${field}:${quoteIfNeeded(v)}`, commit: true }));
}

/** Distinct company/investor/broker values for autocomplete. */
export function tradeFilterContext(groups: TradeGroupRow[]): TradeFilterContext {
  const uniq = (xs: string[]) => [...new Set(xs.filter(Boolean))].sort((a, b) => a.localeCompare(b));
  return {
    companies: uniq(groups.map((g) => g.company ?? "")),
    investors: uniq(groups.map((g) => g.investor)),
    brokers: uniq(groups.map((g) => g.broker)),
  };
}

// --- Applying the filter (client-side) -------------------------------------

/** Whether a group has any trade line of the given kind. */
function groupHasKind(g: TradeGroupRow, kind: string): boolean {
  switch (kind) {
    case "buy":
      return g.trades.some((t) => t.action === "buy");
    case "sell":
      return g.trades.some((t) => t.action === "sell" && !isGift(t));
    case "giftIn":
      return g.trades.some((t) => t.action === "corporateAction" && isGift(t));
    case "giftOut":
      return g.trades.some((t) => t.action === "sell" && isGift(t));
    case "bonus":
      return g.trades.some(isBonus);
    case "demerger":
      return g.trades.some(isDemerger);
    case "split":
      return g.trades.some(isSplit);
    case "rightIssue":
      return g.trades.some(isRightIssue);
    case "ipo":
      return g.trades.some(isIpo);
    case "merger":
      return g.trades.some(isMerger);
    case "buyback":
      return g.trades.some((t) => (t.corporateAction ?? "").toUpperCase() === "BUYBACK");
    case "corporateAction":
      return g.trades.some((t) => t.action === "corporateAction");
    case "caPending":
      return hasPendingCorporateAction(g);
    default:
      return false;
  }
}

function inRange(date: string, start: string, end: string): boolean {
  return date >= start && date <= end;
}

/** Match a single clause against a group (ignores `negate` — the caller
 *  applies the AND-NOT). */
function matchClause(g: TradeGroupRow, c: Clause, statusOf: StatusResolver): boolean {
  switch (c.field) {
    // The GUID (suggestions, saved queries), or a typed part of the name.
    case "company":
      return (
        (g.company ?? "") === c.value ||
        companyName(g.company).toLowerCase().includes(c.value.toLowerCase())
      );
    case "investor":
      return g.investor.toLowerCase().includes(c.value.toLowerCase());
    case "broker":
      return g.broker.toLowerCase().includes(c.value.toLowerCase());
    case "status":
      return statusOf(g) === c.value;
    case "kind":
      return groupHasKind(g, c.value);
    case "source":
      return g.sourceKind === c.value;
    case "import":
      return String(g.importId) === c.value;
    case "date":
      if (c.op === "between") {
        const [a, b] = c.value.split("..");
        return inRange(g.tradeDate, a, b);
      }
      return g.tradeDate === c.value;
    case "period": {
      const r = periodRange(c.value);
      return r ? inRange(g.tradeDate, r.start, r.end) : true;
    }
    default:
      return true;
  }
}

function haystack(g: TradeGroupRow): string {
  return [
    g.investor,
    companyName(g.company),
    g.broker,
    g.contractNo ?? "",
    g.fileName,
    ...g.trades.map((t) => `${t.symbol} ${t.stockItem} ${t.isin ?? ""}`),
  ]
    .join(" ")
    .toLowerCase();
}

/** Whether the committed filters ask to see soft-deleted groups. */
export function tradeWantsDeleted(items: QueryItem[]): boolean {
  return items.some((i) => isClause(i) && !i.negate && i.field === "status" && i.value === "deleted");
}

/**
 * Filter groups by the committed query. Clauses of the same field OR together,
 * different fields AND; a `-field:value` clause becomes AND-NOT; free text is
 * AND-matched as a substring over the group's identity/columns. Soft-deleted
 * groups are hidden unless a `status:deleted` clause asks for them (mirroring
 * the Day Book).
 */
export function applyTradeFilter(
  groups: TradeGroupRow[],
  items: QueryItem[],
  statusOf: StatusResolver
): TradeGroupRow[] {
  const clauses = items.filter(isClause);
  const texts = items
    .filter((i): i is { text: string } => !isClause(i))
    .map((i) => i.text.trim().toLowerCase())
    .filter(Boolean);
  const wantDeleted = tradeWantsDeleted(items);

  // Positive clauses grouped by field (OR within a field); negatives separate.
  const byField = new Map<string, Clause[]>();
  const negatives: Clause[] = [];
  for (const c of clauses) {
    if (c.negate) negatives.push(c);
    else {
      const list = byField.get(c.field);
      if (list) list.push(c);
      else byField.set(c.field, [c]);
    }
  }

  return groups.filter((g) => {
    if (g.deleted && !wantDeleted) return false;
    for (const cs of byField.values()) {
      if (!cs.some((c) => matchClause(g, c, statusOf))) return false;
    }
    for (const c of negatives) {
      if (matchClause(g, c, statusOf)) return false;
    }
    if (texts.length) {
      const hay = haystack(g);
      if (!texts.every((t) => hay.includes(t))) return false;
    }
    return true;
  });
}
