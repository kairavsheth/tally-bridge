import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { Combobox } from "../../components/Combobox";
import { PageHeader } from "../../components/PageHeader";
import { useDialogs } from "../../components/dialogs";
import { todayIso } from "../../lib/format";
import { fetchCompanies, fetchLedgers, getSetting, passbookOpening, previewPassbook, setSetting } from "../../lib/ipc";
import type { ImportPreview, TallyCompany, TallyLedger } from "../../lib/types";
import { ImportView } from "../import/ImportView";
import {
  COLUMNS,
  LAST_DRAFT_KEY,
  balanceText,
  blankRow,
  check,
  draftKey,
  isBlankRow,
  isoToDmy,
  money,
  parseAmount,
  parseBalance,
  parseDraft,
  parsePassbookDate,
  toPassbookRows,
  type Column,
  type DraftRow,
} from "./passbook";

const HEAD: Record<Column, string> = {
  date: "Date",
  particulars: "Particulars",
  reference: "Chq / Ref",
  withdrawal: "Withdrawal",
  deposit: "Deposit",
  balance: "Balance",
};
const NUM: Column[] = ["withdrawal", "deposit", "balance"];
const START_ROWS = 5;
const cellId = (r: number, c: number) => `pb-${r}-${c}`;
const focusCell = (r: number, c: number) => {
  const el = document.getElementById(cellId(r, c)) as HTMLInputElement | null;
  el?.focus();
  el?.select();
};

/**
 * Bank › Passbook entry (Alt+K): for accounts with only a physical passbook.
 * The accountant copies it row by row into a statement-shaped grid; Review
 * turns the rows into a statement (`preview_passbook`) and shows the statement
 * import's own preview — duplicates, transfers, balance checks, overrides —
 * and saves through `confirm_import`, so Daybook, classification and Push to
 * Tally treat it like any imported statement. The draft survives switching
 * screens (encrypted settings, `passbook.draft.<ledger GUID>`).
 * Design: docs/manual-passbook-entry.md.
 */
export function PassbookEntryView({ onSaved }: { onSaved?: (fileHash: string) => void } = {}) {
  const dialogs = useDialogs();
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [company, setCompany] = useState("");
  const [ledgers, setLedgers] = useState<TallyLedger[]>([]);
  const [ledgerGuid, setLedgerGuid] = useState("");
  const [note, setNote] = useState<string | null>(null);
  const [label, setLabel] = useState("");
  const [opening, setOpening] = useState("");
  const [expected, setExpected] = useState<{ value: number | null; warning: string | null } | null>(null);
  const [rows, setRows] = useState<DraftRow[]>(() => Array.from({ length: START_ROWS }, blankRow));
  const [active, setActive] = useState<{ r: number; c: number }>({ r: 0, c: 0 });
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  // Draft loading in progress — don't save a half-restored state over it.
  const restoring = useRef(true);

  const today = todayIso();
  const chain = useMemo(() => check(opening, rows, today), [opening, rows, today]);
  const firstIso = chain.rows[0]?.iso ?? null;

  // --- masters ----------------------------------------------------------
  const loadCompanies = async (refresh: boolean) => {
    try {
      const r = await fetchCompanies(refresh);
      setCompanies(r.companies);
    } catch (e) {
      setError(String(e));
    }
  };
  const loadLedgers = async (refresh: boolean) => {
    if (!company) return setLedgers([]);
    try {
      const r = await fetchLedgers(company, true, refresh);
      setLedgers(r.ledgers);
      setNote(r.warning ?? (r.stale ? "Ledgers cached (stale)" : null));
    } catch (e) {
      setError(String(e));
    }
  };
  useEffect(() => {
    loadCompanies(false);
  }, []);
  useEffect(() => {
    loadLedgers(false);
  }, [company]);

  // --- draft persistence -------------------------------------------------
  const applyDraft = (json: string | null, guid: string) => {
    const d = parseDraft(json);
    setLabel(d?.label ?? "");
    setOpening(d?.opening ?? "");
    const r = d?.rows.length ? d.rows : [];
    setRows([...r, ...Array.from({ length: Math.max(1, START_ROWS - r.length) }, blankRow)]);
    setLedgerGuid(guid);
  };
  useEffect(() => {
    (async () => {
      try {
        const last = await getSetting(LAST_DRAFT_KEY);
        if (last) {
          const json = await getSetting(draftKey(last));
          const d = parseDraft(json);
          if (d && d.rows.some((r) => !isBlankRow(r))) {
            setCompany(d.company);
            applyDraft(json, last);
            setNote("Draft restored — carry on where you left off.");
          }
        }
      } catch {
        /* no draft */
      } finally {
        restoring.current = false;
      }
    })();
  }, []);
  const chooseLedger = async (guid: string) => {
    if (guid === ledgerGuid) return;
    restoring.current = true;
    setExpected(null);
    try {
      applyDraft(guid ? await getSetting(draftKey(guid)) : null, guid);
    } catch {
      applyDraft(null, guid);
    } finally {
      restoring.current = false;
    }
  };
  const chooseCompany = (c: string) => {
    if (c === company) return;
    setCompany(c);
    chooseLedger("");
  };
  useEffect(() => {
    if (restoring.current || !ledgerGuid) return;
    const t = setTimeout(() => {
      const filled = rows.filter((r) => !isBlankRow(r));
      setSetting(draftKey(ledgerGuid), JSON.stringify({ company, ledgerGuid, label, opening, rows: filled })).catch(
        () => {}
      );
      setSetting(LAST_DRAFT_KEY, ledgerGuid).catch(() => {});
    }, 500);
    return () => clearTimeout(t);
  }, [company, ledgerGuid, label, opening, rows]);

  // --- expected opening (Tally balance before the first date + unpushed) ---
  useEffect(() => {
    if (!company || !ledgerGuid) return;
    let live = true;
    const t = setTimeout(async () => {
      try {
        const r = await passbookOpening(company, ledgerGuid, firstIso);
        if (!live) return;
        setExpected({ value: r.expectedOpening, warning: r.warning });
        setOpening((o) => (o.trim() || r.expectedOpening === null ? o : balanceText(r.expectedOpening)));
      } catch (e) {
        if (live) setExpected({ value: null, warning: String(e) });
      }
    }, 400);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [company, ledgerGuid, firstIso]);

  // --- grid editing ------------------------------------------------------
  const setCell = (r: number, col: Column, value: string) =>
    setRows((rs) => rs.map((x, i) => (i === r ? { ...x, [col]: value } : x)));

  /** Tidy a committed cell: dates → dd/mm/yyyy, amounts → 1,250.00. */
  const normalize = (r: number, col: Column) => {
    const v = rows[r][col];
    if (!v.trim()) return;
    if (col === "date") {
      const prev = r > 0 ? chain.rows[r - 1]?.iso ?? null : null;
      const iso = parsePassbookDate(v, prev, today);
      if (iso) setCell(r, col, isoToDmy(iso));
    } else if (col === "withdrawal" || col === "deposit") {
      const p = parseAmount(v);
      if (p !== null && !Number.isNaN(p)) setCell(r, col, p ? money(p) : "");
    } else if (col === "balance") {
      const p = parseBalance(v);
      if (p !== null && !Number.isNaN(p)) setCell(r, col, balanceText(p));
    }
  };

  const ensureRow = (r: number) => {
    if (r >= rows.length) setRows((rs) => [...rs, ...Array.from({ length: r - rs.length + 1 }, blankRow)]);
  };
  const move = (r: number, c: number) => {
    // Focus at once when the cell exists, so fast typing never lands in the
    // cell being left; a new row is focused once it renders.
    if (r < rows.length) return focusCell(r, c);
    ensureRow(r);
    setTimeout(() => focusCell(r, c), 0);
  };
  const insertRow = (at: number) => {
    setRows((rs) => [...rs.slice(0, at), blankRow(), ...rs.slice(at)]);
    setTimeout(() => focusCell(at, 0), 0);
  };
  const deleteRow = (at: number) => {
    setRows((rs) => {
      const next = rs.filter((_, i) => i !== at);
      return next.length ? next : [blankRow()];
    });
    setTimeout(() => focusCell(Math.max(0, Math.min(at, rows.length - 2)), active.c), 0);
  };

  const onCellKey = (e: KeyboardEvent, r: number, c: number) => {
    const col = COLUMNS[c];
    const last = COLUMNS.length - 1;
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      review();
      return;
    }
    if (e.key === "Enter") {
      e.preventDefault();
      normalize(r, col);
      if (e.shiftKey) {
        if (c > 0) move(r, c - 1);
        else if (r > 0) move(r - 1, last);
      } else if (c < last) {
        // Skip the blank side of the amount pair.
        const next = col === "withdrawal" && rows[r].withdrawal.trim() ? c + 2 : c + 1;
        move(r, next);
      } else move(r + 1, 0);
      return;
    }
    if (e.key === "ArrowDown") {
      e.preventDefault();
      normalize(r, col);
      move(r + 1, c);
    } else if (e.key === "ArrowUp" && r > 0) {
      e.preventDefault();
      normalize(r, col);
      move(r - 1, c);
    } else if ((e.key === "d" || e.key === "D") && e.ctrlKey && r > 0) {
      // Ctrl+D: copy the cell above (the date, by default).
      e.preventDefault();
      setCell(r, col, rows[r - 1][col]);
    } else if (e.key === "Insert" && e.ctrlKey) {
      e.preventDefault();
      insertRow(r);
    } else if (e.key === "Delete" && e.ctrlKey) {
      e.preventDefault();
      deleteRow(r);
    }
  };

  // --- review / save ------------------------------------------------------
  const canReview = !!company && !!ledgerGuid && chain.count > 0 && chain.errorCount === 0 && chain.opening !== null;
  const review = async () => {
    if (!canReview || busy) return;
    setBusy(true);
    setError(null);
    try {
      const p = await previewPassbook(
        company,
        ledgerGuid,
        label.trim() || null,
        chain.opening,
        toPassbookRows(rows, chain)
      );
      setPreview(p);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };
  const afterSave = async (fileHash: string) => {
    try {
      await setSetting(draftKey(ledgerGuid), "");
      await setSetting(LAST_DRAFT_KEY, "");
    } catch {
      /* the draft is cosmetic */
    }
    onSaved?.(fileHash);
  };
  const clearDraft = async () => {
    const ok = await dialogs.confirm({
      title: "Clear this passbook draft?",
      message: "Every row typed for this account is removed. Nothing saved is affected.",
      confirmLabel: "Clear rows",
      danger: true,
    });
    if (!ok) return;
    setRows(Array.from({ length: START_ROWS }, blankRow));
    setLabel("");
    setOpening(expected?.value != null ? balanceText(expected.value) : "");
    setTimeout(() => focusCell(0, 0), 0);
  };

  if (preview) {
    return (
      <section class="import-screen">
        <PageHeader title="Passbook entry" subtitle={`Review — ${preview.fileName} · ${preview.bankLedgerName}`} />
        <ImportView embedded preset={{ preview, onBack: () => setPreview(null) }} onSaved={afterSave} />
      </section>
    );
  }

  const openingDiff =
    expected?.value != null && chain.opening !== null && chain.opening !== expected.value
      ? chain.opening - expected.value
      : null;
  const ready = !!company && !!ledgerGuid;

  return (
    <section class="import-screen passbook-screen">
      <PageHeader
        title="Passbook entry"
        subtitle="For accounts with only a physical passbook — copy it row by row; it is checked and saved like an imported statement."
      />
      <div class="import-inputs">
        <div class="field">
          <label for="pb-company">Company</label>
          <Combobox
            id="pb-company"
            autoFocus
            options={companies.map((c) => ({ value: c.guid, label: c.name }))}
            value={company}
            onChange={chooseCompany}
            onRefresh={() => loadCompanies(true)}
            placeholder="Type to filter companies…"
            emptyText="No companies — refresh"
          />
        </div>
        <div class="field">
          <label for="pb-ledger">Bank / Bank-OD ledger</label>
          <Combobox
            id="pb-ledger"
            options={ledgers.map((l) => ({ value: l.guid, label: l.name, hint: l.bankAccountNo }))}
            value={ledgerGuid}
            onChange={chooseLedger}
            onRefresh={() => loadLedgers(true)}
            disabled={!company}
            placeholder="Type to filter ledgers…"
            emptyText="No bank ledgers cached — refresh"
          />
        </div>
        <div class="field">
          <label for="pb-label">Passbook pages (optional)</label>
          <input
            id="pb-label"
            type="text"
            value={label}
            disabled={!ready}
            placeholder="e.g. Passbook pp. 12–14"
            onInput={(e) => setLabel((e.target as HTMLInputElement).value)}
          />
        </div>
        <div class="field">
          <label for="pb-opening">Opening balance</label>
          <input
            id="pb-opening"
            type="text"
            class={`num${chain.opening === null && opening.trim() ? " needs-input" : ""}`}
            value={opening}
            disabled={!ready}
            placeholder="e.g. 12,500.00 Cr"
            onInput={(e) => setOpening((e.target as HTMLInputElement).value)}
            onBlur={() => {
              const p = parseBalance(opening);
              if (p !== null && !Number.isNaN(p)) setOpening(balanceText(p));
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                focusCell(0, 0);
              }
            }}
          />
          {expected && (
            <span class={`cache-note${openingDiff !== null ? " warn-text" : ""}`}>
              {expected.value === null
                ? expected.warning ?? "No balance known for this account"
                : openingDiff === null
                ? "Matches the balance the app expects (Tally + unpushed entries)"
                : `Expected ${balanceText(expected.value)} — differs by ${money(openingDiff)}; the review will ask for a reason`}
              {expected.value !== null && openingDiff !== null && (
                <>
                  {" "}
                  <button type="button" class="link-btn" onClick={() => setOpening(balanceText(expected.value!))}>
                    use expected
                  </button>
                </>
              )}
            </span>
          )}
        </div>
      </div>

      {note && <p class="cache-note">{note}</p>}
      {error && <p class="error">{error}</p>}
      {!ready && <p class="placeholder">Choose the company and the passbook's bank ledger to start entering rows.</p>}

      {ready && (
        <>
          <div class="grid-wrap">
            <table class="txn-table grid passbook-grid">
              <thead>
                <tr>
                  <th class="pb-n">#</th>
                  {COLUMNS.map((c) => (
                    <th key={c} class={NUM.includes(c) ? "num" : undefined}>
                      {HEAD[c]}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {rows.map((row, r) => {
                  const rc = chain.rows[r];
                  const inUse = r < chain.count;
                  return (
                    <tr key={r} class={`${rc?.mismatch ? "row-mismatch" : ""}${active.r === r ? " row-active" : ""}`}>
                      <td class="pb-n cell-muted">{r + 1}</td>
                      {COLUMNS.map((col, c) => {
                        const err = inUse ? rc?.errors[col] : undefined;
                        const ghost =
                          col === "balance" && rc?.running != null && !row.balance.trim() ? balanceText(rc.running) : "";
                        const title =
                          err ??
                          (col === "balance" && rc?.mismatch && rc.running !== null
                            ? `Doesn't tally — the entries give ${balanceText(rc.running)}`
                            : undefined);
                        return (
                          <td key={col} class={NUM.includes(col) ? "num" : undefined}>
                            <input
                              id={cellId(r, c)}
                              type="text"
                              class={`pb-cell${NUM.includes(col) ? " num" : ""}${err || (col === "balance" && rc?.mismatch) ? " needs-input" : ""}`}
                              value={row[col]}
                              placeholder={ghost || (col === "date" && r === 0 ? "dd/mm/yyyy" : "")}
                              title={title}
                              aria-invalid={!!err}
                              onFocus={(e) => {
                                setActive({ r, c });
                                (e.target as HTMLInputElement).select();
                              }}
                              onBlur={() => normalize(r, col)}
                              onInput={(e) => setCell(r, col, (e.target as HTMLInputElement).value)}
                              onKeyDown={(e) => onCellKey(e, r, c)}
                            />
                          </td>
                        );
                      })}
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>

          <div class="import-footer">
            <span class="hints">
              Enter next cell · Shift+Enter back · ↑/↓ rows · Ctrl+D copy from above · Ctrl+Ins insert · Ctrl+Del
              delete row · Ctrl+Enter review
            </span>
            <span class="footer-spacer" />
            <span class="pb-totals">
              {chain.count} row{chain.count === 1 ? "" : "s"} · withdrawals {money(chain.totalWithdrawals)} · deposits{" "}
              {money(chain.totalDeposits)} · closing {chain.closing !== null ? balanceText(chain.closing) : "—"}
            </span>
            <div class="footer-warnings">
              {chain.errorCount > 0 && (
                <span class="warn-text">
                  {chain.errorCount} row{chain.errorCount === 1 ? "" : "s"} incomplete
                </span>
              )}
              {chain.mismatchCount > 0 && (
                <span class="warn-text">
                  {chain.mismatchCount} balance{chain.mismatchCount === 1 ? "" : "s"} don't tally — the review asks for a
                  reason
                </span>
              )}
              {chain.opening === null && <span class="warn-text">Enter the opening balance</span>}
            </div>
            <button type="button" disabled={chain.count === 0} onClick={clearDraft}>
              Clear…
            </button>
            <button type="button" class="primary" disabled={!canReview || busy} onClick={review}>
              {busy ? "Checking…" : "Review →"}
            </button>
          </div>
        </>
      )}
    </section>
  );
}
