import { useEffect, useRef, useState } from "preact/hooks";
import { DateInput } from "../../components/DateInput";
import { endOfLastMonthIso, formatDate, formatDateTime, formatRange, rupee, signedRupee, todayIso } from "../../lib/format";
import { pushSummary, pushVouchers, refreshPushBalances } from "../../lib/ipc";
import type { QueryItem as BankQueryItem } from "../bank/filterQuery";
import { requestIntercompanyCheck } from "../../lib/intercompanyMonitor";
import type { PushAccountStatus, PushSummary, UncoveredAccount, VoucherResult } from "../../lib/types";
import { useDialogs } from "../../components/dialogs";
import { companyHue } from "../bank/transactionType";
import { companyName } from "../../lib/companies";

const review = (value: string): BankQueryItem => ({ field: "review", op: "eq", key: null, value, negate: false });
const clause = (field: string, value: string): BankQueryItem => ({ field, op: "eq", key: null, value, negate: false });

/** A balance (may be negative, e.g. an overdraft) / a net movement. */
const bal = (p: number) => (p < 0 ? "−" : "") + rupee(p);
const net = (p: number) => signedRupee(p, p >= 0);

/** The statement's closing vs what Tally will hold once this account's
 *  pending entries are pushed. Before a push Tally's own balance always
 *  differs by exactly those entries, which is normal, so that is never shown
 *  as a problem; only a gap that remains after the push is. All figures are
 *  in the statement's sign convention (the backend negates Tally's). */
function BalanceVerdict({ a, checking }: { a: PushAccountStatus; checking: boolean }) {
  if (a.computedClosing == null || a.tallyAfterPush == null || a.tallyClosingBalance == null) {
    const why =
      a.computedClosing == null
        ? "The statement has no running balance to compare"
        : "Tally's balance for this account isn't known (Tally unreachable?)";
    return <span class="hints" title={why}>—</span>;
  }
  const read = a.tallyBalanceAt ? ` (read from Tally ${formatDateTime(a.tallyBalanceAt + "Z")})` : "";
  const lines =
    `Statement closing: ${bal(a.computedClosing)}\n` +
    `Tally now: ${bal(a.tallyClosingBalance)}${read}\n` +
    `Waiting to push: ${net(a.pendingNet)}\n` +
    `Tally after the push: ${bal(a.tallyAfterPush)}`;
  const diff = a.computedClosing - a.tallyAfterPush;
  if (Math.abs(diff) < 1) {
    const pending = Math.abs(a.pendingNet) >= 1;
    return (
      <span class="verdict ok" title={lines}>
        {pending ? "✓ Will match after push" : "✓ Matches Tally"}
        <span class="verdict-sub">
          {pending
            ? `${net(a.pendingNet)} to push → ${bal(a.computedClosing)}`
            : bal(a.computedClosing)}
        </span>
      </span>
    );
  }
  return (
    <span
      class="verdict bad"
      title={
        lines +
        `\n\nAfter pushing everything, Tally would still be ${rupee(diff)} away from the statement. ` +
        "Usual causes: an entry deleted or skipped that really happened, a voucher entered directly in Tally " +
        "for this account, or a statement that is missing." +
        (checking ? " (Still re-reading Tally's balance…)" : "")
      }
    >
      ⚠ Off by {rupee(diff)} after push
      <span class="verdict-sub">
        Statement {bal(a.computedClosing)} · Tally after push {bal(a.tallyAfterPush)}
      </span>
    </span>
  );
}

/** The latest date every account still being worked on is covered to, else
 *  the end of last month (never in the future). */
function defaultCutoff(s: PushSummary): string {
  const ends = s.accounts
    .filter((a) => a.total - a.alreadyPushed > 0 && a.statementTo)
    .map((a) => a.statementTo!)
    .sort();
  const d = ends[0] ?? endOfLastMonthIso();
  const today = todayIso();
  return d > today ? today : d;
}

/** One account the month-close check names: where its statements stop. */
function uncoveredLine(u: UncoveredAccount, withCompany: boolean): string {
  const name = `${u.ledgerName}${u.accountTail ? ` ····${u.accountTail}` : ""}${withCompany ? ` (${companyName(u.company)})` : ""}`;
  if (u.gap) return `${name}: no statement for ${formatRange(u.gap.after, u.gap.before)}`;
  if (!u.coveredTo) return `${name}: no statement imported`;
  return `${name}: statements end ${formatDate(u.coveredTo)}`;
}

/** Readiness badge for one account; a blocker opens the Daybook on it. */
function readiness(a: PushAccountStatus, open: (items: BankQueryItem[]) => void) {
  const scope = [clause("company", a.company), clause("ledger", a.ledgerName)];
  if (a.incomplete > 0 || a.potential > 0) {
    return (
      <button
        class="push-badge blocked link"
        title="Open these entries in the Daybook"
        onClick={() => open([...scope, review("toAssign"), review("toReview"), review("potential")])}
      >
        {a.incomplete + a.potential} need a ledger or the other side →
      </button>
    );
  }
  if (a.toReview > 0) {
    return (
      <button class="push-badge blocked link" title="Open these entries in the Daybook" onClick={() => open([...scope, review("toReview")])}>
        {a.toReview} to check →
      </button>
    );
  }
  if (a.toPush > 0) return <span class="push-badge ready">{a.toPush} ready</span>;
  if (a.alreadyPushed > 0 && a.total === a.alreadyPushed) {
    return <span class="push-badge done">all pushed</span>;
  }
  return <span class="push-badge none">nothing to push</span>;
}

export function VouchersView({
  onOpenDaybook,
  onOpenStatements,
}: {
  onOpenDaybook: (items: BankQueryItem[]) => void;
  onOpenStatements: () => void;
}) {
  const dialogs = useDialogs();
  const dateRef = useRef<HTMLInputElement>(null);

  const [cutoff, setCutoff] = useState<string>("");
  const [summary, setSummary] = useState<PushSummary | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pushing, setPushing] = useState(false);
  const [results, setResults] = useState<VoucherResult[] | null>(null);
  // Re-reading the balances from Tally (the cache can be a day old, and a push
  // leaves it holding the pre-push balances).
  const [checking, setChecking] = useState(false);
  const [balanceWarnings, setBalanceWarnings] = useState<string[]>([]);

  const refreshBalances = async (date: string) => {
    setChecking(true);
    try {
      setBalanceWarnings(await refreshPushBalances());
      setSummary(await pushSummary(date || null));
    } catch (e) {
      setBalanceWarnings([`Couldn't read balances from Tally (${String(e)}); showing the last balances read`]);
    } finally {
      setChecking(false);
    }
  };

  const load = async (date: string) => {
    setLoading(true);
    setError(null);
    try {
      setSummary(await pushSummary(date || null));
    } catch (e) {
      setError(String(e));
      setSummary(null);
    } finally {
      setLoading(false);
    }
  };

  // Initial load with a default date (the latest date every open account is
  // covered to), then focus the date (screen-mount focus convention).
  useEffect(() => {
    dateRef.current?.focus();
    (async () => {
      setLoading(true);
      try {
        const first = await pushSummary(null);
        const d = defaultCutoff(first);
        setCutoff(d);
        setSummary(await pushSummary(d));
        setLoading(false);
        await refreshBalances(d);
      } catch (e) {
        setError(String(e));
      } finally {
        setLoading(false);
      }
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const onCutoffChange = (v: string) => {
    setCutoff(v);
    setResults(null);
    load(v);
  };

  const canPush = !!cutoff && !!summary?.readyToPush && !pushing;

  /** Push one company's ready entries, or every company's when `company` is omitted. */
  const doPush = async (company?: string) => {
    if (!cutoff || !summary) return;
    const count = company
      ? summary.companies.find((c) => c.company === company)?.toPush ?? 0
      : summary.totalToPush;
    const scope = company ? ` for ${companyName(company)}` : "";
    // Month-close check: name every account whose statements don't cover the
    // date, and push only if the user says so.
    const uncovered = summary.uncovered.filter((u) => !company || u.company === company);
    const notClosed = uncovered.length
      ? `The books up to ${formatDate(cutoff)} aren't complete. ` +
        `${uncovered.length === 1 ? "This account's statements don't" : "These accounts' statements don't"} cover it:\n` +
        uncovered.map((u) => `• ${uncoveredLine(u, !company)}`).join("\n") +
        `\n\nTheir missing entries will be pushed later, when the statement is imported.\n\n`
      : "";
    const ok = await dialogs.confirm({
      title: uncovered.length ? "Push before the month is closed?" : "Create vouchers in Tally",
      message:
        notClosed +
        `This will create ${count} voucher${count === 1 ? "" : "s"} in Tally${scope} for every ready ` +
        `entry up to ${formatDate(cutoff)}, in date order.\n\n` +
        `This step CANNOT be undone — once created, vouchers live in Tally. ` +
        `Already-pushed entries are skipped automatically.`,
      confirmLabel: uncovered.length
        ? `Push anyway (${count})`
        : `Create ${count} voucher${count === 1 ? "" : "s"}`,
      cancelLabel: "Cancel",
      danger: true,
    });
    if (!ok) return;

    setPushing(true);
    setResults(null);
    setError(null);
    try {
      const res = await pushVouchers(cutoff, company, uncovered.map((u) => u.ledgerGuid));
      setResults(res);
      await load(cutoff); // pushed entries drop out of the summary
      await refreshBalances(cutoff); // Tally's balances now include the push
    } catch (e) {
      setError(String(e));
    } finally {
      setPushing(false);
      // Pushed transfers move intercompany balances — re-check they tally.
      requestIntercompanyCheck();
    }
  };

  const created = results?.filter((r) => r.ok).length ?? 0;
  const failed = results?.filter((r) => !r.ok) ?? [];

  return (
    <section class="push-view">
      <header class="push-head">
        <h2>Push to Tally</h2>
        <label class="push-cutoff">
          Push transactions up to:{" "}
          <DateInput inputRef={dateRef} value={cutoff} onChange={onCutoffChange} max={todayIso()} />
          {summary && cutoff !== defaultCutoff(summary) && (
            <button class="link-btn" onClick={() => onCutoffChange(defaultCutoff(summary))} title="The latest date every account is covered to">
              reset
            </button>
          )}
        </label>
      </header>

      {error && <p class="push-error">{error}</p>}

      {summary && (
        <>
          <div class="push-cards">
            <div class="push-card">
              <span class="push-card-n">{summary.totalToPush}</span>
              <span class="push-card-l">ready to push</span>
            </div>
            <button
              class={"push-card link" + (summary.totalBlocked > 0 ? " warn" : "")}
              disabled={summary.totalBlocked === 0}
              title="Open the blocking entries in the Daybook"
              onClick={() => onOpenDaybook([review("toAssign"), review("toReview"), review("potential")])}
            >
              <span class="push-card-n">{summary.totalBlocked}</span>
              <span class="push-card-l">
                holding the push back
                {summary.totalToReview > 0 && ` (${summary.totalToReview} to check)`}
                {summary.totalBlocked > 0 && " →"}
              </span>
            </button>
            <div class="push-card">
              <span class="push-card-n">{summary.crossPostingJournals}</span>
              <span class="push-card-l">cross-posting journals</span>
            </div>
            <div class={"push-card" + (summary.warnings.length > 0 ? " warn" : "")}>
              <span class="push-card-n">{summary.warnings.length}</span>
              <span class="push-card-l">data warnings</span>
            </div>
          </div>

          {summary.warnings.length + balanceWarnings.length > 0 && (
            <ul class="push-warnings">
              {[...summary.warnings, ...balanceWarnings].map((w, i) => (
                <li key={i}>⚠ {w}</li>
              ))}
            </ul>
          )}

          <table class="push-table">
            <thead>
              <tr>
                <th>Company</th>
                <th>Account</th>
                <th>Coverage</th>
                <th title="The statement's closing balance against what Tally will hold once this account's waiting entries are pushed">
                  Balance after push{checking && <span class="hints"> · checking Tally…</span>}
                </th>
                <th>Status</th>
                <th class="num">To push</th>
              </tr>
            </thead>
            <tbody>
              {summary.accounts.map((a) => (
                <tr key={a.ledgerGuid} class={a.coveredToCutoff ? "" : "push-row-short"}>
                  <td>
                    <span class="company-chip" style={`--hue:${companyHue(a.company)}`}>
                      {companyName(a.company)}
                    </span>
                  </td>
                  <td>
                    {a.ledgerName}
                    {a.accountTail && <span class="acct-tail"> ····{a.accountTail}</span>}
                  </td>
                  <td>
                    {formatDate(a.statementFrom)} → {formatDate(a.statementTo)}
                    {!a.coveredToCutoff && cutoff && (
                      <span class="push-flag" title="Statements do not reach the selected date">
                        {" "}
                        not covered
                      </span>
                    )}
                    {a.coverageGaps.length > 0 && (
                      <button
                        class="push-flag link-btn"
                        title={`Missing: ${a.coverageGaps.map((g) => `${formatDate(g.after)} → ${formatDate(g.before)}`).join(", ")} — open Statements`}
                        onClick={onOpenStatements}
                      >
                        {" "}
                        {a.coverageGaps.length === 1 ? "1 gap" : `${a.coverageGaps.length} gaps`} →
                      </button>
                    )}
                  </td>
                  <td>
                    <BalanceVerdict a={a} checking={checking} />
                  </td>
                  <td>{readiness(a, onOpenDaybook)}</td>
                  <td class="num">{a.toPush}</td>
                </tr>
              ))}
              {summary.accounts.length === 0 && (
                <tr>
                  <td colSpan={6} class="push-empty">
                    No imported statements yet.
                  </td>
                </tr>
              )}
            </tbody>
          </table>

          {summary.companies.length > 1 && (
            <table class="push-table push-companies">
              <thead>
                <tr>
                  <th>Company</th>
                  <th class="num">To push</th>
                  <th class="num">Blocking</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {summary.companies.map((c) => (
                  <tr key={c.company}>
                    <td>
                      <span class="company-chip" style={`--hue:${companyHue(c.company)}`}>
                        {companyName(c.company)}
                      </span>
                    </td>
                    <td class="num">{c.toPush}</td>
                    <td class="num">
                      {c.incomplete + c.potential + c.toReview > 0 ? (
                        <button
                          class="link-btn"
                          title="Open this company's blocking entries in the Daybook"
                          onClick={() => onOpenDaybook([clause("company", c.company), review("toAssign"), review("toReview"), review("potential")])}
                        >
                          {c.incomplete + c.potential + c.toReview} →
                        </button>
                      ) : (
                        ""
                      )}
                    </td>
                    <td class="num">
                      <button
                        class="primary"
                        disabled={!cutoff || !c.readyToPush || pushing}
                        title={
                          c.readyToPush
                            ? undefined
                            : c.incomplete + c.potential > 0
                              ? "Classify this company's blocking entries first"
                              : c.toReview > 0
                                ? `Check ${c.toReview} entr${c.toReview === 1 ? "y" : "ies"} on the Daybook first`
                                : "Nothing to push"
                        }
                        onClick={() => doPush(c.company)}
                      >
                        Push {c.toPush}
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}

          <div class="push-actions">
            <button class="primary push-main" disabled={!canPush} onClick={() => doPush()}>
              {pushing ? "Pushing…" : summary.companies.length > 1 ? "Create vouchers — all companies" : "Create vouchers in Tally"}
            </button>
            {!cutoff && (
              <span class="push-hint">Select a date to enable the push.</span>
            )}
            {cutoff && !summary.readyToPush && summary.totalBlocked > 0 && (
              <span class="push-hint">
                {summary.totalBlocked} entr{summary.totalBlocked === 1 ? "y" : "ies"} must be finished on the Daybook
                {summary.totalToReview > 0 && ` (${summary.totalToReview} to check)`} before pushing
                {summary.companies.length > 1 ? " everything — ready companies can push on their own above." : "."}
              </span>
            )}
            {cutoff && !summary.readyToPush && summary.totalBlocked === 0 && (
              <span class="push-hint">Nothing to push for this period.</span>
            )}
            {cutoff && summary.uncovered.length > 0 && (
              <span class="push-hint">
                Not closed: {summary.uncovered.length === 1 ? "1 account's statements don't" : `${summary.uncovered.length} accounts' statements don't`}{" "}
                cover {formatDate(cutoff)} — you'll be asked before pushing.
              </span>
            )}
          </div>
        </>
      )}

      {loading && !summary && <p class="placeholder">Loading…</p>}

      {results && (
        <div class="push-results">
          <h3>
            Push complete — {created} created
            {failed.length > 0 ? `, ${failed.length} failed` : ""}.
          </h3>
          {failed.length > 0 && (
            <ul class="push-fail-list">
              {failed.map((f) => (
                <li key={f.entryId}>
                  Entry #{f.entryId}: {f.error ?? "failed"}
                </li>
              ))}
            </ul>
          )}
          {failed.length === 0 && <p>All vouchers created successfully.</p>}
        </div>
      )}
    </section>
  );
}
