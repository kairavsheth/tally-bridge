import { useEffect, useRef, useState } from "preact/hooks";
import { DateInput } from "../../components/DateInput";
import { endOfLastMonthIso, formatDate, rupee, todayIso } from "../../lib/format";
import { pushSummary, pushVouchers } from "../../lib/ipc";
import type { QueryItem as BankQueryItem } from "../bank/filterQuery";
import { requestIntercompanyCheck } from "../../lib/intercompanyMonitor";
import type { PushAccountStatus, PushSummary, VoucherResult } from "../../lib/types";
import { useDialogs } from "../../components/dialogs";
import { companyHue } from "../bank/transactionType";
import { companyName } from "../../lib/companies";

const review = (value: string): BankQueryItem => ({ field: "review", op: "eq", key: null, value, negate: false });
const clause = (field: string, value: string): BankQueryItem => ({ field, op: "eq", key: null, value, negate: false });

/** The statements' closing vs Tally's book balance as one verdict. Both are
 *  in the statement's sign convention (the backend negates Tally's), so
 *  equal means they agree — no Dr/Cr to compare by eye. */
function BalanceVerdict({ a }: { a: PushAccountStatus }) {
  if (a.computedClosing == null || a.tallyClosingBalance == null) {
    return <span class="hints" title="One of the two balances isn't known (no statement, or Tally unreachable)">—</span>;
  }
  const diff = a.computedClosing - a.tallyClosingBalance;
  const title = `Statements: ${rupee(a.computedClosing)} · Tally: ${rupee(a.tallyClosingBalance)} (Tally's balance is today's; the statements' is as of the date above)`;
  if (Math.abs(diff) < 1) {
    return (
      <span class="verdict ok" title={title}>
        ✓ matches · {rupee(a.computedClosing)}
      </span>
    );
  }
  return (
    <span class="verdict bad" title={title}>
      ✗ differs by {rupee(diff)}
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
    const ok = await dialogs.confirm({
      title: "Create vouchers in Tally",
      message:
        `This will create ${count} voucher${count === 1 ? "" : "s"} in Tally${scope} for every ready ` +
        `entry up to ${formatDate(cutoff)}, in date order.\n\n` +
        `This step CANNOT be undone — once created, vouchers live in Tally. ` +
        `Already-pushed entries are skipped automatically.`,
      confirmLabel: `Create ${count} voucher${count === 1 ? "" : "s"}`,
      cancelLabel: "Cancel",
      danger: true,
    });
    if (!ok) return;

    setPushing(true);
    setResults(null);
    setError(null);
    try {
      const res = await pushVouchers(cutoff, company);
      setResults(res);
      await load(cutoff); // pushed entries drop out of the summary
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

          {summary.warnings.length > 0 && (
            <ul class="push-warnings">
              {summary.warnings.map((w, i) => (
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
                <th>Balance vs Tally</th>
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
                    <BalanceVerdict a={a} />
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
