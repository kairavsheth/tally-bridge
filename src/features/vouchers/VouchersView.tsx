import { useEffect, useRef, useState } from "preact/hooks";
import { pushSummary, pushVouchers } from "../../lib/ipc";
import { requestIntercompanyCheck } from "../../lib/intercompanyMonitor";
import type { PushAccountStatus, PushSummary, VoucherResult } from "../../lib/types";
import { useDialogs } from "../../components/dialogs";
import { companyHue } from "../classify/transactionType";
import { companyName } from "../../lib/companies";

function formatAmount(paise: number): string {
  return (Math.abs(paise) / 100).toLocaleString("en-IN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
}

/** Paise -> a signed rupee string with a Dr/Cr suffix for closing balances. */
function formatBalance(paise: number | null): string {
  if (paise == null) return "—";
  const cls = paise < 0 ? "Dr" : "Cr";
  return `₹ ${formatAmount(paise)} ${cls}`;
}

function formatDate(iso: string | null): string {
  if (!iso) return "—";
  const d = new Date(iso + "T00:00:00");
  if (isNaN(d.getTime())) return iso;
  return d.toLocaleDateString("en-IN", { day: "numeric", month: "short", year: "numeric" });
}

/** Readiness badge for one account. */
function readiness(a: PushAccountStatus) {
  if (a.incomplete > 0 || a.potential > 0) {
    return <span class="push-badge blocked">{a.incomplete + a.potential} blocking</span>;
  }
  if (a.toReview > 0) {
    return (
      <span class="push-badge blocked" title="Complete but not yet reviewed on Classify Bank (Alt+B)">
        {a.toReview} to review
      </span>
    );
  }
  if (a.toPush > 0) return <span class="push-badge ready">{a.toPush} ready</span>;
  if (a.alreadyPushed > 0 && a.total === a.alreadyPushed) {
    return <span class="push-badge done">all pushed</span>;
  }
  return <span class="push-badge none">nothing to push</span>;
}

export function VouchersView() {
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

  // Initial load + focus the date picker (screen-mount focus convention).
  useEffect(() => {
    dateRef.current?.focus();
    load("");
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
        `This will create ${count} voucher(s) in Tally${scope} for every ready ` +
        `entry up to ${formatDate(cutoff)}, in date order.\n\n` +
        `This step CANNOT be undone — once created, vouchers live in Tally. ` +
        `Already-pushed entries are skipped automatically.`,
      confirmLabel: `Create ${count} voucher(s)`,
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
          <input
            ref={dateRef}
            type="date"
            value={cutoff}
            onInput={(e) => onCutoffChange((e.target as HTMLInputElement).value)}
          />
          {cutoff && (
            <button class="link-btn" onClick={() => onCutoffChange("")} title="Clear date">
              clear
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
            <div class={"push-card" + (summary.totalBlocked > 0 ? " warn" : "")}>
              <span class="push-card-n">{summary.totalBlocked}</span>
              <span class="push-card-l">
                blocking (unclassified / unresolved
                {summary.totalToReview > 0 && ` / ${summary.totalToReview} to review on Classify Bank`})
              </span>
            </div>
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
                <th>Closing (statements)</th>
                <th>Closing (Tally)</th>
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
                      <span
                        class="push-flag"
                        title={a.coverageGaps
                          .map((g) => `${formatDate(g.after)} → ${formatDate(g.before)}`)
                          .join(", ")}
                      >
                        {" "}
                        {a.coverageGaps.length} gap(s)
                      </span>
                    )}
                  </td>
                  <td class="num">{formatBalance(a.computedClosing)}</td>
                  <td class="num">{formatBalance(a.tallyClosingBalance)}</td>
                  <td>{readiness(a)}</td>
                  <td class="num">{a.toPush}</td>
                </tr>
              ))}
              {summary.accounts.length === 0 && (
                <tr>
                  <td colSpan={7} class="push-empty">
                    No imported statements yet.
                  </td>
                </tr>
              )}
            </tbody>
          </table>

          {cutoff && summary.companies.length > 1 && (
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
                    <td class="num">{c.incomplete + c.potential + c.toReview || ""}</td>
                    <td class="num">
                      <button
                        class="push-btn push-btn-sm"
                        disabled={!c.readyToPush || pushing}
                        title={
                          c.readyToPush
                            ? undefined
                            : c.incomplete + c.potential > 0
                              ? "Classify this company's blocking entries first"
                              : c.toReview > 0
                                ? `Review ${c.toReview} entr(y/ies) on Classify Bank (Alt+B) first`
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
            <button class="push-btn" disabled={!canPush} onClick={() => doPush()}>
              {pushing ? "Pushing…" : summary.companies.length > 1 ? "Create vouchers — all companies" : "Create vouchers in Tally"}
            </button>
            {!cutoff && (
              <span class="push-hint">Select a date to enable the push.</span>
            )}
            {cutoff && !summary.readyToPush && summary.totalBlocked > 0 && (
              <span class="push-hint">
                {summary.totalBlocked} entr(y/ies) must be classified
                {summary.totalToReview > 0 && ` (${summary.totalToReview} reviewed on Classify Bank)`} before pushing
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
