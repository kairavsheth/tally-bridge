// Home: "What needs attention". A short inbox of counts, each one click into
// the filtered view that empties it. The counts come from `lib/attention`
// (shared with the section badges); nothing here changes data.
import { useEffect, useRef } from "preact/hooks";
import { companyName } from "../../lib/companies";
import { bankCount, refreshAttention, useAttention } from "../../lib/attention";
import { formatDate, formatRange, endOfLastMonthIso } from "../../lib/format";
import { useTallyMonitor, requestTallyCheck } from "../../lib/tallyStatusMonitor";
import type { QueryItem as BankQueryItem } from "../bank/filterQuery";
import type { QueryItem as TradeQueryItem } from "../trades/tradeFilter";

export interface HomeNav {
  daybook: (items: BankQueryItem[]) => void;
  statements: () => void;
  phone: (tab?: string) => void;
  push: () => void;
  trades: (items: TradeQueryItem[]) => void;
  corporateActions: () => void;
  importStatement: () => void;
  importTrades: () => void;
}

const review = (value: string): BankQueryItem => ({ field: "review", op: "eq", key: null, value, negate: false });
const tradeStatus = (value: string): TradeQueryItem => ({ field: "status", op: "eq", key: null, value, negate: false });
const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** A phone that hasn't synced for this long gets a warning line. */
const STALE_SYNC_MS = 3 * 86_400_000;

interface Line {
  key: string;
  text: string;
  tone?: "warn" | "ok" | "info";
  action: string;
  onClick: () => void;
}

export function HomeView({ nav }: { nav: HomeNav }) {
  const a = useAttention();
  const tm = useTallyMonitor();
  const first = useRef<HTMLDivElement>(null);

  useEffect(() => {
    refreshAttention();
  }, []);
  useEffect(() => {
    first.current?.querySelector<HTMLElement>("button")?.focus();
  }, [a.loadedAt]);

  // --- Bank -------------------------------------------------------------
  const bank: Line[] = [];
  const toAssign = bankCount(a, "toAssign");
  const toReview = bankCount(a, "toReview");
  const waiting = bankCount(a, "potential");
  const fresh = bankCount(a, "unclassified");
  if (toAssign) bank.push({ key: "assign", text: `${plural(toAssign, "entry", "entries")} need a ledger`, tone: "warn", action: "Choose ledgers", onClick: () => nav.daybook([review("toAssign")]) });
  if (toReview) bank.push({ key: "review", text: `${plural(toReview, "entry", "entries")} to check`, action: "Check", onClick: () => nav.daybook([review("toReview")]) });
  if (waiting) bank.push({ key: "waiting", text: `${plural(waiting, "transfer")} waiting for the other side`, action: "Open", onClick: () => nav.daybook([review("potential")]) });
  if (fresh) bank.push({ key: "fresh", text: `${plural(fresh, "new entry", "new entries")} not classified yet`, action: "Open", onClick: () => nav.daybook([review("unclassified")]) });

  // --- Statements -------------------------------------------------------
  const statements: Line[] = [];
  const monthEnd = endOfLastMonthIso();
  for (const acc of a.push?.accounts ?? []) {
    const name = `${acc.ledgerName}${acc.accountTail ? ` ····${acc.accountTail}` : ""}`;
    for (const g of acc.coverageGaps) {
      statements.push({
        key: `gap-${acc.ledgerGuid}-${g.after}`,
        text: `${name} has a gap: ${formatRange(g.after, g.before)}`,
        tone: "warn",
        action: "Statements",
        onClick: nav.statements,
      });
    }
    if (acc.statementTo && acc.statementTo < monthEnd) {
      statements.push({
        key: `old-${acc.ledgerGuid}`,
        text: `${name} (${companyName(acc.company)}) not imported since ${formatDate(acc.statementTo)}`,
        action: "Import",
        onClick: nav.importStatement,
      });
    }
  }

  // --- Phones -----------------------------------------------------------
  const phones: Line[] = [];
  if (a.unbound) phones.push({ key: "bind", text: `${plural(a.unbound, "account")} to bind to a ledger`, tone: "warn", action: "Bind", onClick: () => nav.phone("needs") });
  if (a.phoneWork?.tied) phones.push({ key: "tied", text: `${plural(a.phoneWork.tied, "tied match", "tied matches")} to decide`, tone: "warn", action: "Decide", onClick: () => nav.phone("needs") });
  if (a.phoneWork?.unmatched) phones.push({ key: "unmatched", text: `${plural(a.phoneWork.unmatched, "phone transaction")} with no statement row`, action: "Link or dismiss", onClick: () => nav.phone("needs") });
  if (a.phoneWork?.foreign) phones.push({ key: "fx", text: `${plural(a.phoneWork.foreign, "foreign-currency transaction")} to link by hand`, action: "Link", onClick: () => nav.phone("needs") });
  for (const d of (a.devices ?? []).filter((d) => !d.revoked)) {
    if (!d.lastSyncAt || Date.now() - d.lastSyncAt > STALE_SYNC_MS) {
      phones.push({
        key: `stale-${d.id}`,
        text: `${d.name} (${companyName(d.company)}) hasn't synced ${d.lastSyncAt ? `since ${formatDate(new Date(d.lastSyncAt).toISOString())}` : "yet"}`,
        action: "Phones",
        onClick: () => nav.phone(),
      });
    }
  }

  // --- Trades -----------------------------------------------------------
  const trades: Line[] = [];
  if (a.trades?.toAssign) trades.push({ key: "t-assign", text: `${plural(a.trades.toAssign, "trade group")} need input`, tone: "warn", action: "Review", onClick: () => nav.trades([tradeStatus("toAssign")]) });
  if (a.trades?.toReview) trades.push({ key: "t-review", text: `${plural(a.trades.toReview, "trade group")} to check`, action: "Review", onClick: () => nav.trades([tradeStatus("toReview")]) });
  if (a.ca?.needsInput) trades.push({ key: "ca", text: `${plural(a.ca.needsInput, "corporate action")} need input`, tone: "warn", action: "Open", onClick: nav.corporateActions });
  if (a.ca?.ready) trades.push({ key: "ca-ready", text: `${plural(a.ca.ready, "corporate action")} ready to create vouchers`, action: "Open", onClick: nav.corporateActions });
  if (a.ca?.mappingIssues) trades.push({ key: "ca-map", text: `${plural(a.ca.mappingIssues, "stock item")} without exchange tickers`, action: "Map", onClick: nav.corporateActions });

  // --- Push -------------------------------------------------------------
  const push: Line[] = [];
  for (const c of a.push?.companies ?? []) {
    const blocked = c.incomplete + c.potential + c.toReview;
    if (!c.toPush && !blocked) continue;
    push.push(
      blocked
        ? {
            key: `p-${c.company}`,
            text: `${companyName(c.company)}: ${plural(blocked, "entry", "entries")} holding the push back${c.toPush ? ` (${c.toPush} ready)` : ""}`,
            tone: "warn",
            action: "Fix",
            onClick: () => nav.daybook([{ field: "company", op: "eq", key: null, value: c.company, negate: false }, review("toAssign"), review("toReview"), review("potential")]),
          }
        : {
            key: `p-${c.company}`,
            text: `${companyName(c.company)}: ${plural(c.toPush, "voucher")} ready to push`,
            tone: "ok",
            action: "Push",
            onClick: nav.push,
          }
    );
  }

  // --- Tally ------------------------------------------------------------
  const tally: Line[] = [];
  const ts = tm.status;
  if (ts?.state === "unreachable") {
    tally.push({ key: "down", text: `Tally isn't reachable${ts.message ? `: ${ts.message}` : ""}`, tone: "warn", action: tm.checking ? "Checking…" : "Retry", onClick: () => requestTallyCheck(true) });
  } else if (ts && ts.missing.length) {
    tally.push({ key: "missing", text: `Not open in Tally: ${ts.missing.map((c) => c.name).join(", ")}`, tone: "warn", action: "Re-check", onClick: () => requestTallyCheck(true) });
  }

  const groups: { title: string; lines: Line[]; empty: string }[] = [
    { title: "Bank entries · this financial year", lines: bank, empty: "Nothing to review." },
    { title: "Statements", lines: statements, empty: "Every account is covered to the end of last month." },
    { title: "Phones", lines: phones, empty: "Nothing waiting from the phones." },
    { title: "Trades", lines: trades, empty: "Nothing to review." },
    { title: "Push to Tally", lines: push, empty: "Nothing waiting to push." },
  ];
  if (tally.length) groups.unshift({ title: "Tally", lines: tally, empty: "" });
  const total = groups.reduce((n, g) => n + g.lines.length, 0);

  return (
    <section class="home-screen">
      <div class="home-head">
        <h2 class="screen-title">What needs attention</h2>
        <span class="footer-spacer" />
        <span class="hints">
          {ts?.state === "unreachable" ? "Tally offline" : ts ? `Tally connected · ${plural(ts.openCompanies.length, "company", "companies")} open` : ""}
        </span>
        <button class="ghost" disabled={a.loading} onClick={() => refreshAttention()} title="Re-read the counts">
          {a.loading ? "Refreshing…" : "↻ Refresh"}
        </button>
      </div>
      {!a.loadedAt && <p class="placeholder">Reading the books…</p>}
      {a.loadedAt && total === 0 && (
        <div class="home-clear">
          <strong>All caught up.</strong> Import the next statement or contract notes to start a new round.
          <div class="btn-row">
            <button class="primary" onClick={nav.importStatement}>Import statement</button>
            <button class="ghost" onClick={nav.importTrades}>Import trades</button>
          </div>
        </div>
      )}
      <div class="home-grid" ref={first}>
        {a.loadedAt &&
          groups
            .filter((g) => g.lines.length || total > 0)
            .map((g) => (
              <div class="home-card" key={g.title}>
                <h3>{g.title}</h3>
                {g.lines.length === 0 ? (
                  <p class="hints home-empty">✓ {g.empty}</p>
                ) : (
                  <ul>
                    {g.lines.map((l) => (
                      <li key={l.key} class={l.tone ? `home-line ${l.tone}` : "home-line"}>
                        <span>{l.text}</span>
                        <button class="link-btn" onClick={l.onClick}>
                          {l.action} →
                        </button>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            ))}
      </div>
    </section>
  );
}
