// Bank › Statements: every imported statement in one place — its account,
// period, rows and push state — with the coverage gaps per account, a way into
// its entries (the Daybook filtered to it) and voiding a wrong import (moved
// here from the Daybook's entry panel: it is a statement action, not an entry
// one). A gap known to be empty (a dormant account, a month the bank didn't
// issue a statement for) can be confirmed as "no transactions" so it stops
// being reported; the confirmation can be undone.
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { PageHeader } from "../../components/PageHeader";
import { useDialogs } from "../../components/dialogs";
import { MenuButton } from "../../components/Menu";
import { companyName } from "../../lib/companies";
import { formatDate, formatDateTime, formatRange, rupee } from "../../lib/format";
import { confirmStatementGap, listStatements, pushSummary, unconfirmStatementGap, voidStatement } from "../../lib/ipc";
import type { ConfirmedGap, DateGap, PushAccountStatus, StatementSummary } from "../../lib/types";
import { companyHue } from "../bank/transactionType";

export function StatementsView({
  onOpenEntries,
  onImport,
}: {
  onOpenEntries: (fileHash: string) => void;
  onImport: () => void;
}) {
  const dialogs = useDialogs();
  const [rows, setRows] = useState<StatementSummary[] | null>(null);
  const [coverage, setCoverage] = useState<PushAccountStatus[]>([]);
  const [company, setCompany] = useState("");
  const [showVoided, setShowVoided] = useState(false);
  const [active, setActive] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const tableRef = useRef<HTMLTableSectionElement>(null);

  const load = async () => {
    try {
      setRows(await listStatements());
      setError(null);
    } catch (e) {
      setError(String(e));
      setRows([]);
    }
    pushSummary(null)
      .then((s) => setCoverage(s.accounts))
      .catch(() => {});
  };
  useEffect(() => {
    load();
  }, []);

  const companies = useMemo(() => Array.from(new Set((rows ?? []).map((r) => r.company))), [rows]);
  const shown = (rows ?? []).filter((r) => (!company || r.company === company) && (showVoided || !r.voided));
  const voidedCount = (rows ?? []).filter((r) => r.voided).length;

  // Accounts in the list, with their coverage gaps (from the push summary).
  const accounts = useMemo(() => {
    const m = new Map<string, { name: string; company: string; from: string | null; to: string | null; count: number }>();
    for (const r of shown) {
      if (r.voided) continue;
      const a = m.get(r.bankLedgerGuid) ?? { name: r.bankLedgerName ?? "?", company: r.company, from: null, to: null, count: 0 };
      if (r.fromDate && (!a.from || r.fromDate < a.from)) a.from = r.fromDate;
      if (r.toDate && (!a.to || r.toDate > a.to)) a.to = r.toDate;
      a.count++;
      m.set(r.bankLedgerGuid, a);
    }
    return [...m.entries()].map(([guid, a]) => {
      const c = coverage.find((x) => x.ledgerGuid === guid);
      return { guid, ...a, gaps: c?.coverageGaps ?? [], confirmed: c?.confirmedGaps ?? [] };
    });
  }, [shown, coverage]);

  const focusRow = (i: number) =>
    requestAnimationFrame(() => tableRef.current?.querySelector<HTMLElement>(`[data-row="${i}"]`)?.focus());
  useEffect(() => {
    if (rows) focusRow(0);
  }, [rows === null]);

  const voidOne = async (s: StatementSummary) => {
    const reason = await dialogs.prompt({
      title: "Void statement",
      message: `${s.fileName} (${s.bankLedgerName ?? "?"}, ${formatRange(s.fromDate, s.toDate)}): every entry is deleted with the reason (transfer links undone) and the file can be imported again.`,
      placeholder: "Why is the statement being voided… (wrong account, wrong file)",
      required: true,
      danger: true,
      confirmLabel: "Continue",
    });
    if (reason === null) return;
    const ok = await dialogs.confirm({
      title: "Void statement",
      message: `This deletes all ${s.entries} entries of the statement. Continue?`,
      confirmLabel: "Void statement",
      danger: true,
    });
    if (!ok) return;
    setBusy(true);
    try {
      const n = await voidStatement(s.id, reason);
      setNotice(`Voided ${s.fileName}: ${n} entr${n === 1 ? "y" : "ies"} deleted. The file can be imported again.`);
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const confirmGap = async (account: { guid: string; name: string }, g: DateGap) => {
    const days = gapDays(g);
    const balances =
      g.closingBefore !== null && g.openingAfter !== null
        ? g.closingBefore === g.openingAfter
          ? `\n\nThe statement before closes at ${rupee(g.closingBefore)} and the next opens at the same balance.`
          : `\n\n⚠ The statement before closes at ${rupee(g.closingBefore)} but the next opens at ${rupee(g.openingAfter)} — that difference suggests there were transactions.`
        : "";
    const note = await dialogs.prompt({
      title: "No transactions in this gap",
      message: `${account.name}: confirm there were no transactions from ${formatDate(addDays(g.after, 1))} to ${formatDate(addDays(g.before, -1))} (${days} day${days === 1 ? "" : "s"}). The gap then stops being reported; you can undo this later.${balances}`,
      placeholder: "Note (optional) — e.g. account dormant, no statement issued",
      required: false,
      confirmLabel: "Confirm no transactions",
    });
    if (note === null) return;
    setBusy(true);
    try {
      await confirmStatementGap(account.guid, g.after, g.before, note);
      setNotice(`${account.name}: ${formatDate(addDays(g.after, 1))} → ${formatDate(addDays(g.before, -1))} confirmed as having no transactions.`);
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const undoGap = async (account: { name: string }, g: ConfirmedGap) => {
    setBusy(true);
    try {
      await unconfirmStatementGap(g.id);
      setNotice(`${account.name}: ${formatDate(addDays(g.after, 1))} → ${formatDate(addDays(g.before, -1))} is a gap again.`);
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const onKey = (e: KeyboardEvent) => {
    const t = e.target as HTMLElement;
    const row = t.closest<HTMLElement>("[data-row]");
    if (!row) return;
    const i = Number(row.dataset.row);
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const n = Math.max(0, Math.min(shown.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)));
      setActive(n);
      focusRow(n);
    } else if (e.key === "Enter" && t === row) {
      e.preventDefault();
      const s = shown[i];
      if (s && !s.voided) onOpenEntries(s.fileHash);
    }
  };

  return (
    <div class="page">
      <PageHeader title="Statements" subtitle="Every imported statement, its period and push state. Open one to review its entries.">
        <button class="primary" onClick={onImport}>
          Import statement…
        </button>
      </PageHeader>

      {error && <p class="error">{error}</p>}
      {notice && <p class="success">{notice}</p>}

      {accounts.length > 0 && (
        <div class="coverage-strip">
          {accounts.map((a) => (
            <div key={a.guid} class={a.gaps.length ? "coverage-card gap" : "coverage-card"}>
              <div class="coverage-name">
                <span class="company-chip" style={`--hue:${companyHue(a.company)}`}>
                  {companyName(a.company)}
                </span>{" "}
                {a.name}
              </div>
              <div class="hints">
                Covered {formatRange(a.from, a.to)} · {a.count} statement{a.count === 1 ? "" : "s"}
              </div>
              {a.gaps.map((g) => (
                <div key={g.after} class="coverage-gap">
                  ⚠ Gap: nothing between {formatDate(g.after)} and {formatDate(g.before)}{" "}
                  <button
                    class="link-btn"
                    disabled={busy}
                    title="Confirm the account had no transactions in this period, so it stops being reported as a gap"
                    onClick={() => confirmGap(a, g)}
                  >
                    No transactions…
                  </button>
                </div>
              ))}
              {a.confirmed.map((g) => (
                <div key={`c-${g.id}`} class="coverage-gap confirmed" title={`Confirmed ${formatDateTime(g.confirmedAt)}${g.comment ? ` — ${g.comment}` : ""}`}>
                  ✓ No transactions {formatRange(addDays(g.after, 1), addDays(g.before, -1))}
                  {g.comment && <span class="hints"> · {g.comment}</span>}{" "}
                  <button class="link-btn" disabled={busy} title="Report this period as a gap again" onClick={() => undoGap(a, g)}>
                    Undo
                  </button>
                </div>
              ))}
            </div>
          ))}
        </div>
      )}

      <div class="toolbar-row">
        {companies.length > 1 && (
          <select value={company} onChange={(e) => setCompany((e.target as HTMLSelectElement).value)} title="Show one company">
            <option value="">All companies</option>
            {companies.map((c) => (
              <option key={c} value={c}>
                {companyName(c)}
              </option>
            ))}
          </select>
        )}
        {voidedCount > 0 && (
          <label class="inline-check">
            <input type="checkbox" checked={showVoided} onChange={() => setShowVoided((v) => !v)} /> Show {voidedCount} voided
          </label>
        )}
      </div>

      {rows === null ? (
        <p class="placeholder">Loading…</p>
      ) : shown.length === 0 ? (
        <p class="placeholder">No statements imported yet.</p>
      ) : (
        <table class="txn-table statements-table" onKeyDown={onKey}>
          <thead>
            <tr>
              <th>Account</th>
              <th>Period</th>
              <th class="num">Entries</th>
              <th class="num">Pushed</th>
              <th>Imported</th>
              <th>File</th>
              <th></th>
            </tr>
          </thead>
          <tbody ref={tableRef}>
            {shown.map((s, i) => (
              <tr
                key={s.id}
                data-row={i}
                tabIndex={i === active ? 0 : -1}
                class={s.voided ? "muted row-skip" : undefined}
                onFocus={() => setActive(i)}
                onDblClick={() => !s.voided && onOpenEntries(s.fileHash)}
              >
                <td>
                  <span class="company-chip" style={`--hue:${companyHue(s.company)}`}>
                    {companyName(s.company)}
                  </span>{" "}
                  {s.bankLedgerName ?? "?"}
                </td>
                <td>{formatRange(s.fromDate, s.toDate)}</td>
                <td class="num">
                  {s.entries}
                  {s.deleted > 0 && <span class="hints"> · {s.deleted} deleted</span>}
                </td>
                <td class="num">{s.pushed ? `${s.pushed} of ${s.entries}` : "—"}</td>
                <td>{formatDateTime(s.importedAt)}</td>
                <td class="statement-file" title={s.fileName}>
                  {s.fileName}
                  {s.overridden && (
                    <span class="pill pill-dup" title="Imported with a balance override">
                      override
                    </span>
                  )}
                  {s.voided && (
                    <span class="pill pill-dup" title={s.voidedComment ?? ""}>
                      voided
                    </span>
                  )}
                </td>
                <td class="row-actions">
                  {!s.voided && (
                    <>
                      <button class="link-btn" onClick={() => onOpenEntries(s.fileHash)}>
                        Open entries →
                      </button>
                      <MenuButton
                        label="⋯"
                        className="icon-btn"
                        title="More actions"
                        disabled={busy}
                        items={[
                          {
                            label: "Void statement…",
                            danger: true,
                            disabled: s.pushed > 0,
                            title: s.pushed > 0 ? "Some of its entries are pushed to Tally — can't void" : "Delete every entry (wrong account / wrong file)",
                            onSelect: () => voidOne(s),
                          },
                        ]}
                      />
                    </>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}

/** ISO date `iso` moved by `n` days (UTC arithmetic, no time zone drift). */
function addDays(iso: string, n: number): string {
  const d = new Date(`${iso}T00:00:00Z`);
  d.setUTCDate(d.getUTCDate() + n);
  return d.toISOString().slice(0, 10);
}

/** Days strictly between the gap's ends — the days no statement covers. */
function gapDays(g: { after: string; before: string }): number {
  return Math.round((Date.parse(`${g.before}T00:00:00Z`) - Date.parse(`${g.after}T00:00:00Z`)) / 86_400_000) - 1;
}
