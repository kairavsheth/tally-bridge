import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { open } from "@tauri-apps/plugin-dialog";
import { Combobox } from "../../components/Combobox";
import {
  confirmExpenseImport,
  fetchCompanies,
  fetchLedgers,
  importExpenseReport,
} from "../../lib/ipc";
import type {
  ConfirmExpenseRow,
  ExpenseAccount,
  ExpenseApplyResult,
  ExpenseColumnMapping,
  ExpenseImportPreview,
  ExpenseRow,
  TallyCompany,
  TallyLedger,
} from "../../lib/types";


function formatAmount(paise: number | null): string {
  if (paise === null) return "—";
  const v = (Math.abs(paise) / 100).toLocaleString("en-IN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
  return `${v} ${paise < 0 ? "Dr" : "Cr"}`;
}

// Column roles, organised for the per-column "maps to" picker. The user looks
// at each column of their file (with sample data) and says what it is, rather
// than hunting a header for each abstract target.
type Role = keyof ExpenseColumnMapping;

const ROLE_LABEL: Record<Role, string> = {
  date: "Date",
  account: "Home account",
  amount: "Amount",
  drcr: "Dr/Cr indicator",
  debit: "Expense amount",
  credit: "Income amount",
  particulars: "Particulars",
  category: "Category",
  tags: "Tags",
  comment: "Comment",
};
const ALL_ROLES = Object.keys(ROLE_LABEL) as Role[];

function missingRequired(m: ExpenseColumnMapping | null): string[] {
  if (!m) return [];
  const out: string[] = [];
  if (m.date === null) out.push("Date");
  if (m.account === null) out.push("Home account");
  if (m.amount === null && !(m.debit !== null && m.credit !== null)) out.push("Amount");
  return out;
}

interface RowEdit {
  counterpartGuid?: string | null;
  counterpartName?: string | null;
  useComment?: boolean; // overwrite narration with the comment
}

export function ExpenseImportView() {
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [company, setCompany] = useState("");
  const [companyNote, setCompanyNote] = useState<string | null>(null);

  // All ledgers for the company (bank subset is used for account bindings;
  // every ledger is selectable as a counterpart).
  const [ledgers, setLedgers] = useState<TallyLedger[]>([]);

  const [filePath, setFilePath] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [preview, setPreview] = useState<ExpenseImportPreview | null>(null);
  const [saved, setSaved] = useState<ExpenseApplyResult | null>(null);

  // User's current overrides — source of truth once seeded from the first parse.
  const [mapping, setMapping] = useState<ExpenseColumnMapping | null>(null);
  const [bindings, setBindings] = useState<ExpenseAccount[]>([]);
  const [edits, setEdits] = useState<Record<number, RowEdit>>({});

  // The two setup panels collapse to a one-line summary once they're sorted.
  const [showCols, setShowCols] = useState(true);
  const [showAccts, setShowAccts] = useState(true);

  const loadCompanies = async (refresh: boolean) => {
    try {
      const r = await fetchCompanies(refresh);
      setCompanies(r.companies);
      if (company && !r.companies.some((c) => c.guid === company)) setCompany("");
      setCompanyNote(r.warning ?? (r.stale ? "cached (stale)" : null));
    } catch (e) {
      setError(String(e));
    }
  };

  const loadLedgers = async () => {
    if (!company) {
      setLedgers([]);
      return;
    }
    try {
      const r = await fetchLedgers(company, false);
      setLedgers(r.ledgers);
    } catch (e) {
      setError(String(e));
    }
  };

  useEffect(() => {
    loadCompanies(false);
  }, []);
  useEffect(() => {
    loadLedgers();
  }, [company]);

  const pickFile = async () => {
    const selected = await open({
      multiple: false,
      title: "Select expense report",
      filters: [
        { name: "Expense exports", extensions: ["csv", "txt", "tsv"] },
        { name: "All files", extensions: ["*"] },
      ],
    });
    if (typeof selected === "string") setFilePath(selected);
  };

  // Re-run the preview. On the first parse (no overrides) we seed the user's
  // mapping + bindings from the auto-detected result and reset row edits.
  const runPreview = async (
    overrides?: { mapping: ExpenseColumnMapping | null; accountBindings: ExpenseAccount[] }
  ) => {
    if (!filePath || !company) return;
    setBusy(true);
    setError(null);
    setSaved(null);
    try {
      const p = await importExpenseReport(filePath, company, overrides);
      setPreview(p);
      if (!overrides) {
        setMapping(p.mapping);
        setBindings(p.accounts);
        setEdits({});
      }
    } catch (e) {
      setError(String(e));
      setPreview(null);
    } finally {
      setBusy(false);
    }
  };

  // Fresh parse whenever company+file change.
  const lastKey = useRef("");
  useEffect(() => {
    if (!company || !filePath) return;
    const key = `${company} ${filePath}`;
    if (key === lastKey.current) return;
    lastKey.current = key;
    runPreview();
  }, [company, filePath]);

  const reRun = (nextMapping: ExpenseColumnMapping, nextBindings: ExpenseAccount[]) => {
    setMapping(nextMapping);
    setBindings(nextBindings);
    runPreview({ mapping: nextMapping, accountBindings: nextBindings });
  };

  // Which role (if any) a file column currently fills.
  const roleOf = (col: number): Role | "" => {
    if (!mapping) return "";
    return ALL_ROLES.find((r) => mapping[r] === col) ?? "";
  };

  // Assign a role to a column: a column holds one role, and a role lives on one
  // column — so clear the column's old role and steal the role from any other.
  const setColumnRole = (col: number, role: Role | "") => {
    if (!mapping) return;
    const next = { ...mapping };
    for (const r of ALL_ROLES) if (next[r] === col) next[r] = null;
    if (role) next[role] = col;
    reRun(next, bindings);
  };

  // A few distinct sample values for a file column, so the user recognises it.
  const samplesFor = (col: number): string => {
    if (!preview) return "";
    const seen: string[] = [];
    for (const r of preview.rows) {
      const v = r.raw[col]?.trim();
      if (v && !seen.includes(v)) {
        seen.push(v);
        if (seen.length >= 3) break;
      }
    }
    return seen.join("  ·  ");
  };

  const bindAccount = (name: string, ledger: TallyLedger | null) => {
    const next = bindings.map((b) =>
      b.name === name
        ? {
            ...b,
            ledgerGuid: ledger?.guid ?? null,
            ledgerName: ledger?.name ?? null,
            auto: false,
            ignored: false,
          }
        : b
    );
    reRun(mapping!, next);
  };

  // Mark an account as "don't link" (skip its rows) or revert to needing one.
  const setIgnored = (name: string, ignored: boolean) => {
    const next = bindings.map((b) =>
      b.name === name
        ? { ...b, ignored, ledgerGuid: null, ledgerName: null, auto: false }
        : b
    );
    reRun(mapping!, next);
  };

  const setEdit = (i: number, patch: RowEdit) =>
    setEdits((e) => ({ ...e, [i]: { ...e[i], ...patch } }));

  // Candidate ledgers for binding a home account: bank / bank-OD groups plus
  // add-on cards (an add-on card is its own account in an expense tracker).
  const bankLedgers = useMemo(
    () => ledgers.filter((l) => l.isBank || l.linkGroup === "addonCard"),
    [ledgers]
  );

  const counterpartFor = (r: ExpenseRow): { guid: string | null; name: string | null } => {
    const e = edits[r.index];
    if (e && e.counterpartGuid !== undefined)
      return { guid: e.counterpartGuid, name: e.counterpartName ?? null };
    return { guid: r.suggestedLedgerGuid, name: r.suggestedLedgerName };
  };

  const useCommentFor = (r: ExpenseRow): boolean => {
    const e = edits[r.index];
    if (e && e.useComment !== undefined) return e.useComment;
    return !!r.comment;
  };

  const doApply = async () => {
    if (!preview) return;
    const rows: ConfirmExpenseRow[] = preview.rows
      .filter((r) => r.matchStatus === "matched" && r.matchedEntryId !== null)
      .map((r) => {
        const cp = counterpartFor(r);
        // Preserve the full original expense row (header -> value) for reference
        // and @mention fields.
        const columns = preview.headers.map((h, i) => ({ key: h, value: r.raw[i] ?? "" }));
        return {
          matchedEntryId: r.matchedEntryId!,
          narration: useCommentFor(r) ? r.comment : null,
          counterpartLedgerGuid: cp.guid,
          counterpartLedgerName: cp.name,
          category: r.category,
          tags: r.tags,
          comment: r.comment,
          columns,
        };
      });
    if (rows.length === 0) return;
    setBusy(true);
    setError(null);
    try {
      const result = await confirmExpenseImport({
        company: preview.company,
        fileName: preview.fileName,
        fileHash: preview.fileHash,
        rows,
      });
      setSaved(result);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const fileName = filePath ? filePath.split(/[\\/]/).pop() : null;
  const companyOptions = companies.map((c) => ({ value: c.guid, label: c.name }));
  const ledgerOptions = ledgers.map((l) => ({ value: l.guid, label: l.name, hint: l.parent ?? undefined }));
  const bankOptions = bankLedgers.map((l) => ({
    value: l.guid,
    label: l.name,
    hint: l.bankAccountNo ?? l.parent ?? undefined,
  }));

  const missing = missingRequired(mapping);
  const linkedCount = bindings.filter((b) => b.ledgerGuid).length;
  const ignoredAcctCount = bindings.filter((b) => b.ignored).length;
  const resolvedCount = linkedCount + ignoredAcctCount;
  const metaCols = preview?.metadataColumns ?? [];

  return (
    <section class="import-screen">
      <h2 class="screen-title">Import Expense Report</h2>

      <div class="import-inputs">
        <div class="field">
          <label for="exp-company">Company</label>
          <div class="row-inline">
            <Combobox
              id="exp-company"
              options={companyOptions}
              value={company}
              onChange={setCompany}
              onRefresh={() => loadCompanies(true)}
              placeholder="Type to filter companies…"
              emptyText="No companies — refresh"
              autoFocus
            />
            <button type="button" tabIndex={-1} class="ghost" title="Refresh from Tally" onClick={() => loadCompanies(true)}>
              ↻
            </button>
          </div>
          {companyNote && <span class="cache-note">{companyNote}</span>}
        </div>

        <div class="field">
          <label>Expense report file</label>
          <button type="button" class="file-btn" onClick={pickFile}>
            {fileName ?? "Choose file…"}
          </button>
        </div>
      </div>

      {error && <p class="error">{error}</p>}
      {busy && <p class="placeholder">Reading expense report…</p>}

      {preview && mapping && (
        <>
          {preview.warnings.length > 0 && (
            <ul class="warn-list">
              {preview.warnings.map((w, i) => (
                <li key={i} class="warn-text">{w}</li>
              ))}
            </ul>
          )}

          {/* Step 1 — tell us what each column of the file is. */}
          <section class="setup-panel">
            <header class="setup-head" onClick={() => setShowCols((v) => !v)}>
              <span class="setup-step">1</span>
              <h3>Map columns</h3>
              <span class="setup-spacer" />
              {missing.length === 0 ? (
                <span class="setup-ok">✓ required columns mapped</span>
              ) : (
                <span class="setup-need">needs: {missing.join(", ")}</span>
              )}
              <span class="setup-caret">{showCols ? "▾" : "▸"}</span>
            </header>
            {showCols && (
              <div class="setup-body map-cols">
                <table class="map-table">
                  <thead>
                    <tr>
                      <th>Column in file</th>
                      <th>Sample values</th>
                      <th>Maps to</th>
                    </tr>
                  </thead>
                  <tbody>
                    {preview.headers.map((h, i) => {
                      const role = roleOf(i);
                      const samples = samplesFor(i);
                      return (
                        <tr key={i} class={role ? "mapped" : ""}>
                          <td class="col-name">{h}</td>
                          <td class="col-sample" title={samples}>
                            {samples || <span class="muted">—</span>}
                          </td>
                          <td>
                            <select
                              class={role ? "role-select" : "role-select is-none"}
                              value={role}
                              onChange={(e) =>
                                setColumnRole(i, (e.target as HTMLSelectElement).value as Role | "")
                              }
                            >
                              <option value="">— Ignore —</option>
                              <optgroup label="Required">
                                <option value="date">{ROLE_LABEL.date} ★</option>
                                <option value="account">{ROLE_LABEL.account} ★</option>
                              </optgroup>
                              <optgroup label="Amount">
                                <option value="amount">{ROLE_LABEL.amount} ★</option>
                                <option value="drcr">{ROLE_LABEL.drcr}</option>
                                <option value="debit">{ROLE_LABEL.debit}</option>
                                <option value="credit">{ROLE_LABEL.credit}</option>
                              </optgroup>
                              <optgroup label="Details">
                                <option value="particulars">{ROLE_LABEL.particulars}</option>
                                <option value="category">{ROLE_LABEL.category}</option>
                                <option value="tags">{ROLE_LABEL.tags}</option>
                                <option value="comment">{ROLE_LABEL.comment}</option>
                              </optgroup>
                            </select>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            )}
          </section>

          {/* Step 2 — link each home account to a Tally bank / add-on card ledger. */}
          <section class={showAccts ? "setup-panel setup-panel--pop" : "setup-panel"}>
            <header class="setup-head" onClick={() => setShowAccts((v) => !v)}>
              <span class="setup-step">2</span>
              <h3>Link home accounts</h3>
              <span class="setup-spacer" />
              <span class={resolvedCount === bindings.length ? "setup-ok" : "setup-need"}>
                {linkedCount} linked
                {ignoredAcctCount > 0 ? ` · ${ignoredAcctCount} skipped` : ""}
                {resolvedCount < bindings.length ? ` · ${bindings.length - resolvedCount} to do` : ""}
              </span>
              <span class="setup-caret">{showAccts ? "▾" : "▸"}</span>
            </header>
            {showAccts && (
              <div class="setup-body">
                <table class="map-table acct-table">
                  <thead>
                    <tr>
                      <th>Account in file</th>
                      <th class="num">Rows</th>
                      <th>Tally ledger</th>
                      <th class="num">Matched</th>
                      <th>Status</th>
                    </tr>
                  </thead>
                  <tbody>
                    {bindings.map((b) => (
                      <tr key={b.name} class={b.ledgerGuid || b.ignored ? "" : "needs"}>
                        <td class="col-name">{b.name}</td>
                        <td class="num">{b.rowCount}</td>
                        <td class="acct-pick">
                          {b.ignored ? (
                            <span class="acct-skipped">not linked — rows skipped</span>
                          ) : (
                            <Combobox
                              options={bankOptions}
                              value={b.ledgerGuid ?? ""}
                              onChange={(guid) =>
                                bindAccount(b.name, bankLedgers.find((l) => l.guid === guid) ?? null)
                              }
                              placeholder="Pick a bank / add-on card ledger…"
                              emptyText="No eligible ledgers cached"
                            />
                          )}
                        </td>
                        <td class="num">{b.ignored ? "—" : b.matchedCount}</td>
                        <td class="acct-status">
                          {b.ignored ? (
                            <>
                              <span class="pill pill-new">skipped</span>
                              <button class="link-btn" onClick={() => setIgnored(b.name, false)}>
                                link instead
                              </button>
                            </>
                          ) : b.ledgerGuid ? (
                            <>
                              {b.auto ? (
                                <span class="pill pill-soft" title="Auto-suggested — confirm it's right">
                                  auto · confirm
                                </span>
                              ) : (
                                <span class="pill pill-contra">linked</span>
                              )}
                            </>
                          ) : (
                            <>
                              <span class="pill pill-dup">unlinked</span>
                              <button
                                class="link-btn"
                                title="This account isn't a separate Tally ledger (e.g. a card already in a bank account) — skip its rows"
                                onClick={() => setIgnored(b.name, true)}
                              >
                                don't link
                              </button>
                            </>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>

          {/* Match summary. */}
          <div class="balance-band">
            <span class="bal-chip ok">Matched: <strong>{preview.matchedCount}</strong></span>
            <span class="bal-chip warn">Unmatched: <strong>{preview.unmatchedCount}</strong></span>
            {preview.unboundCount > 0 && (
              <span class="bal-chip bad">Unbound: <strong>{preview.unboundCount}</strong></span>
            )}
            {preview.ignoredCount > 0 && (
              <span class="bal-chip muted">Skipped: <strong>{preview.ignoredCount}</strong></span>
            )}
            <span class="bal-chip muted">{preview.rows.length} rows</span>
            {preview.alreadyImported && <span class="bal-chip bad">already applied</span>}
          </div>

          {/* Rows. */}
          <div class="grid-wrap">
            <table class="txn-table grid">
              <thead>
                <tr>
                  <th>Date</th>
                  <th>Account</th>
                  <th class="num">Amount</th>
                  <th>Particulars</th>
                  <th>Category</th>
                  <th>Tags</th>
                  <th>Comment</th>
                  {metaCols.map((c) => (
                    <th key={c}>{c}</th>
                  ))}
                  <th>Match</th>
                  <th>Counterpart (category)</th>
                  <th title="Overwrite the entry's narration with this comment">Use comment</th>
                </tr>
              </thead>
              <tbody>
                {preview.rows.map((r) => {
                  const matched = r.matchStatus === "matched";
                  const cp = counterpartFor(r);
                  return (
                    <tr key={r.index} class={matched ? "" : "row-skip"}>
                      <td>{r.txnDate ?? "—"}</td>
                      <td>{r.account}</td>
                      <td class={r.amount !== null && r.amount < 0 ? "num amount-dr" : "num amount-cr"}>
                        {formatAmount(r.amount)}
                      </td>
                      <td class="particulars">{r.particulars ?? ""}</td>
                      <td>{r.category ?? ""}</td>
                      <td>{r.tags ?? ""}</td>
                      <td class="particulars">{r.comment ?? ""}</td>
                      {metaCols.map((c) => (
                        <td key={c}>{r.metadata.find((m) => m.key === c)?.value ?? ""}</td>
                      ))}
                      <td>
                        <MatchPill r={r} />
                      </td>
                      <td>
                        {matched ? (
                          <Combobox
                            options={ledgerOptions}
                            value={cp.guid ?? ""}
                            onChange={(guid) => {
                              const l = ledgers.find((x) => x.guid === guid) ?? null;
                              setEdit(r.index, {
                                counterpartGuid: l?.guid ?? null,
                                counterpartName: l?.name ?? null,
                              });
                            }}
                            placeholder="Classify counterpart…"
                            emptyText="No ledgers cached"
                          />
                        ) : null}
                      </td>
                      <td class="center">
                        {matched && r.comment ? (
                          <input
                            type="checkbox"
                            checked={useCommentFor(r)}
                            onChange={(e) =>
                              setEdit(r.index, { useComment: (e.target as HTMLInputElement).checked })
                            }
                          />
                        ) : null}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>

          <div class="import-footer">
            <span class="hints">
              Only matched rows are applied. Unmatched rows (e.g. cash expenses) are shown for review but not stored.
            </span>
            <span class="footer-spacer" />
            {saved ? (
              <span class="success inline">
                Enriched {saved.enriched} entr{saved.enriched === 1 ? "y" : "ies"}, classified {saved.classified}.
              </span>
            ) : (
              <button
                class="primary"
                disabled={busy || preview.matchedCount === 0 || preview.alreadyImported}
                onClick={doApply}
              >
                {busy ? "Applying…" : `Apply ${preview.matchedCount} matched`}
              </button>
            )}
          </div>
        </>
      )}
    </section>
  );
}

function MatchPill({ r }: { r: ExpenseRow }) {
  switch (r.matchStatus) {
    case "matched":
      return (
        <span class="status-cell">
          <span class="pill pill-contra" title={`matched on ${r.matchedOn.join(", ")}`}>
            ✓ #{r.matchedEntryId}
          </span>
          {r.matchedOn.includes("particulars") && <span class="pill pill-new">name</span>}
        </span>
      );
    case "unbound":
      return <span class="pill pill-dup" title="Link this account to a ledger above">unbound</span>;
    case "ignored":
      return <span class="pill pill-new" title="Account set to “don't link” — skipped">skipped</span>;
    case "invalid":
      return <span class="pill pill-dup" title="Missing date or amount">invalid</span>;
    default:
      return <span class="pill pill-soft" title="No statement entry matched">unmatched</span>;
  }
}
