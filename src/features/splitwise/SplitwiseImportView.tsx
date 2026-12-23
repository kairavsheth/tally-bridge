import { open } from "@tauri-apps/plugin-dialog";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { Combobox } from "../../components/Combobox";
import { DateInput } from "../../components/DateInput";
import { HelpToggle } from "../../components/Menu";
import { PageHeader } from "../../components/PageHeader";
import { Segmented } from "../../components/Segmented";
import { formatDate, formatRange, rupee } from "../../lib/format";
import {
  analyseSplitwise,
  fetchCompanies,
  fetchLedgers,
  getSetting,
  guessSplitwiseMember,
  previewSplitwise,
  readSplitwise,
  setSetting,
} from "../../lib/ipc";
import type {
  ImportPreview,
  SplitwiseAnalysis,
  SplitwiseFileInfo,
  SplitwiseRowView,
  SplitwiseShareOverride,
  TallyCompany,
  TallyLedger,
} from "../../lib/types";
import { ImportView } from "../import/ImportView";
import { parseAmount } from "../passbook/passbook";

/** Remembered per company: its Splitwise ledger, which member you are, and the start date. */
interface Prefs {
  ledgerGuid?: string;
  member?: string;
  startFrom?: string;
}
const prefsKey = (company: string) => `splitwise.prefs.${company}`;
const LAST_COMPANY_KEY = "splitwise.lastCompany";

type Tab = "book" | "needs" | "out" | "all";

const KIND_LABEL: Record<SplitwiseRowView["kind"], string> = {
  expense: "Your share",
  settlement: "Settle-up",
  notInvolved: "No share",
  needsShare: "Type your share",
  otherCurrency: "Other currency",
  beforeStart: "Before start",
};
const KIND_PILL: Record<SplitwiseRowView["kind"], string> = {
  expense: "pill sw-pill-book",
  settlement: "pill sw-pill-bank",
  notInvolved: "pill pill-new",
  needsShare: "pill pill-dup",
  otherCurrency: "pill pill-new",
  beforeStart: "pill pill-new",
};
/** Rows whose share can be typed (an expense, not a settle-up / other currency / before start). */
const editable = (r: SplitwiseRowView) => r.kind === "expense" || r.kind === "needsShare" || r.kind === "notInvolved";

/** "₹1,550.00 owed to you" / "₹250.00 you owe" / "settled". */
const balanceWords = (paise: number) =>
  paise > 0 ? `${rupee(paise)} owed to you` : paise < 0 ? `${rupee(paise)} you owe` : "settled up";
/** In Tally's terms: owed to you = a debit balance on the Splitwise ledger. */
const drCr = (paise: number) => (paise === 0 ? "nil" : `${rupee(paise)} ${paise > 0 ? "Dr" : "Cr"}`);

/**
 * Bank › Splitwise import (Alt+W). One **Splitwise** ledger in Tally holds
 * everything shared: your bank entries for money you paid or received are
 * booked to it on the Daybook, and this screen books **your share** of each
 * Splitwise expense against it (Dr the expense head, Cr Splitwise) — so the
 * ledger always equals your Splitwise balance. Review turns the shares into a
 * statement of the Splitwise ledger (`preview_splitwise`) shown in the
 * statement import's own preview (duplicates of an earlier export skipped),
 * saved through `confirm_import`; the Daybook then opens on the new entries
 * to pick each expense head. Booking rules: `ingest::splitwise`.
 */
export function SplitwiseImportView({ onSaved }: { onSaved?: (fileHash: string) => void } = {}) {
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [company, setCompany] = useState("");
  const [ledgers, setLedgers] = useState<TallyLedger[]>([]);
  const [ledgerGuid, setLedgerGuid] = useState("");
  const [path, setPath] = useState("");
  const [info, setInfo] = useState<SplitwiseFileInfo | null>(null);
  const [member, setMember] = useState("");
  const [startFrom, setStartFrom] = useState("");
  const [typed, setTyped] = useState<Record<number, string>>({});
  const [analysis, setAnalysis] = useState<SplitwiseAnalysis | null>(null);
  const [tab, setTab] = useState<Tab>("book");
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const prefsLoaded = useRef<string | null>(null);
  const fileBtn = useRef<HTMLButtonElement>(null);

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
      // Every ledger: the Splitwise ledger is whatever the user created for it.
      const r = await fetchLedgers(company, false, refresh);
      setLedgers(r.ledgers.filter((l) => !l.isBank && !l.isCash));
      setNote(r.warning ?? (r.stale ? "Ledgers cached (stale)" : null));
    } catch (e) {
      setError(String(e));
    }
  };
  useEffect(() => {
    fileBtn.current?.focus();
    loadCompanies(false);
    getSetting(LAST_COMPANY_KEY)
      .then((c) => c && setCompany((cur) => cur || c))
      .catch(() => {});
  }, []);
  useEffect(() => {
    loadLedgers(false);
  }, [company]);

  // --- per-company preferences ---------------------------------------------
  useEffect(() => {
    if (!company) return;
    prefsLoaded.current = null;
    (async () => {
      let p: Prefs = {};
      try {
        p = JSON.parse((await getSetting(prefsKey(company))) || "{}");
      } catch {
        /* none yet */
      }
      setLedgerGuid(p.ledgerGuid ?? "");
      setStartFrom(p.startFrom ?? "");
      prefsLoaded.current = company;
    })();
  }, [company]);
  // No saved ledger: preselect one whose name says Splitwise.
  useEffect(() => {
    if (ledgerGuid || !ledgers.length) return;
    const sw = ledgers.filter((l) => /splitwise/i.test(l.name));
    if (sw.length === 1) setLedgerGuid(sw[0].guid);
  }, [ledgers, ledgerGuid]);
  useEffect(() => {
    if (prefsLoaded.current !== company || !company) return;
    const p: Prefs = { ledgerGuid: ledgerGuid || undefined, member: member || undefined, startFrom: startFrom || undefined };
    setSetting(prefsKey(company), JSON.stringify(p)).catch(() => {});
    setSetting(LAST_COMPANY_KEY, company).catch(() => {});
  }, [company, ledgerGuid, member, startFrom]);

  // --- file ---------------------------------------------------------------
  const pickFile = async () => {
    const picked = await open({
      multiple: false,
      title: "Select a Splitwise export",
      filters: [
        { name: "Splitwise export (CSV)", extensions: ["csv"] },
        { name: "All files", extensions: ["*"] },
      ],
    });
    if (typeof picked !== "string") return;
    setError(null);
    try {
      const i = await readSplitwise(picked);
      setPath(picked);
      setInfo(i);
      setTyped({});
      // Which member is you: the one remembered for this company, else the one
      // named like the company (a person is their company).
      let saved: string | undefined;
      try {
        saved = company ? (JSON.parse((await getSetting(prefsKey(company))) || "{}") as Prefs).member : undefined;
      } catch {
        saved = undefined;
      }
      const name = companies.find((c) => c.guid === company)?.name ?? "";
      const guess = saved && i.members.includes(saved) ? saved : name ? await guessSplitwiseMember(i.members, name) : null;
      setMember(guess ?? (i.members.includes(member) ? member : ""));
    } catch (e) {
      setPath("");
      setInfo(null);
      setAnalysis(null);
      setError(String(e));
    }
  };

  // --- analysis (re-run on every choice) ------------------------------------
  const overrides: SplitwiseShareOverride[] = useMemo(
    () =>
      Object.entries(typed).flatMap(([line, v]) => {
        const p = parseAmount(v);
        return p === null || Number.isNaN(p) ? [] : [{ line: Number(line), share: p }];
      }),
    [typed]
  );
  useEffect(() => {
    if (!path || !member) return setAnalysis(null);
    let live = true;
    const t = setTimeout(async () => {
      try {
        const a = await analyseSplitwise(path, member, startFrom || null, overrides);
        if (live) {
          setAnalysis(a);
          setError(null);
        }
      } catch (e) {
        if (live) setError(String(e));
      }
    }, 150);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [path, member, startFrom, overrides]);

  const rows = analysis?.rows ?? [];
  const counts = useMemo(
    () => ({
      book: rows.filter((r) => r.included).length,
      needs: rows.filter((r) => r.kind === "needsShare").length,
      out: rows.filter((r) => !r.included && r.kind !== "needsShare").length,
      all: rows.length,
    }),
    [rows]
  );
  // Open on the rows that need a share while any do.
  const askedNeeds = useRef(false);
  useEffect(() => {
    if (!askedNeeds.current && counts.needs > 0) {
      askedNeeds.current = true;
      setTab("needs");
    }
  }, [counts.needs]);
  const shown = rows.filter((r) =>
    tab === "book" ? r.included : tab === "needs" ? r.kind === "needsShare" : tab === "out" ? !r.included && r.kind !== "needsShare" : true
  );

  const ledger = ledgers.find((l) => l.guid === ledgerGuid) ?? null;
  // Tally keeps an asset (owed to you) as a negative balance; flip to "owed to you = +".
  const tallyNow = ledger?.closingBalance != null ? -ledger.closingBalance : null;

  // --- review / save --------------------------------------------------------
  const badTyped = Object.values(typed).some((v) => {
    const p = parseAmount(v);
    return p !== null && Number.isNaN(p);
  });
  const canReview = !!company && !!ledgerGuid && !!analysis && counts.book > 0 && analysis.needsShare === 0 && !badTyped;
  const review = async () => {
    if (!canReview || busy) return;
    setBusy(true);
    setError(null);
    try {
      setPreview(await previewSplitwise(path, company, ledgerGuid, member, startFrom || null, overrides));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  if (preview) {
    return (
      <section class="import-screen">
        <PageHeader title="Splitwise import" subtitle={`Review — ${preview.fileName} · ${preview.bankLedgerName}`} />
        <ImportView embedded preset={{ preview, onBack: () => setPreview(null) }} onSaved={(h) => onSaved?.(h)} />
      </section>
    );
  }

  return (
    <section class="import-screen splitwise-screen">
      <PageHeader
        title="Splitwise import"
        subtitle="Books your share of each Splitwise expense against your Splitwise ledger — your bank entries for what you paid or received go to the same ledger, so it always equals your Splitwise balance."
      />
      <div class="sw-howto">
        <span>
          <b>How it cancels out:</b> you pay ₹3,000 for dinner (bank → Splitwise ledger), your share is ₹1,000 (this
          import: expense head ← Splitwise ledger) — the ₹2,000 left on the ledger is what your friends owe you.
        </span>
        <HelpToggle label="How the Splitwise import works">
          <ol class="sw-steps">
            <li>
              <b>Once:</b> create a ledger named e.g. <i>Splitwise</i> in Tally (under Sundry Debtors or Loans &amp;
              Advances) and pick it here.
            </li>
            <li>
              <b>Bank side (Daybook):</b> book every bank entry that is Splitwise money to the Splitwise ledger — a bill
              you paid for the group, money you sent a friend to settle up, money a friend sent you.
            </li>
            <li>
              <b>Shares (this screen):</b> export the group or friend from Splitwise (<i>Export as spreadsheet</i>), pick
              the file and which member you are. Each expense becomes one entry of <i>your share</i>; settle-ups are
              left out (the bank has them).
            </li>
            <li>
              <b>Review → Daybook:</b> the shares go through the statement import's review (rows already imported from
              an earlier export are skipped as duplicates), then the Daybook opens on them to choose each expense head —
              the Splitwise category is its hint.
            </li>
            <li>
              <b>Check:</b> once both sides are pushed, the Splitwise ledger in Tally reads the same as your Splitwise
              balance below.
            </li>
          </ol>
        </HelpToggle>
      </div>

      <div class="import-inputs">
        <div class="field">
          <label>Splitwise export</label>
          <div class="sw-file">
            <button type="button" ref={fileBtn} onClick={pickFile}>
              {info ? "Change file…" : "Choose CSV…"}
            </button>
            {info && (
              <span class="cache-note">
                {info.fileName} · {info.rowCount} rows · {formatRange(info.dateFrom, info.dateTo)}
              </span>
            )}
          </div>
        </div>
        <div class="field">
          <label for="sw-company">Company</label>
          <Combobox
            id="sw-company"
            options={companies.map((c) => ({ value: c.guid, label: c.name }))}
            value={company}
            onChange={(c) => c !== company && setCompany(c)}
            onRefresh={() => loadCompanies(true)}
            placeholder="Type to filter companies…"
            emptyText="No companies — refresh"
          />
        </div>
        <div class="field">
          <label for="sw-ledger">Splitwise ledger</label>
          <Combobox
            id="sw-ledger"
            options={ledgers.map((l) => ({ value: l.guid, label: l.name, hint: l.parent ?? undefined }))}
            value={ledgerGuid}
            onChange={setLedgerGuid}
            onRefresh={() => loadLedgers(true)}
            disabled={!company}
            placeholder="e.g. Splitwise"
            emptyText="No ledgers cached — refresh"
          />
        </div>
        <div class="field">
          <label for="sw-member">You are</label>
          <select
            id="sw-member"
            value={member}
            disabled={!info}
            onChange={(e) => setMember((e.target as HTMLSelectElement).value)}
          >
            <option value="">— choose your column —</option>
            {info?.members.map((m) => (
              <option key={m} value={m}>
                {m}
              </option>
            ))}
          </select>
        </div>
        <div class="field sw-start">
          <label>Start from (optional)</label>
          <DateInput value={startFrom} onChange={setStartFrom} title="Rows before this date are left out — their net is your opening balance" />
        </div>
      </div>

      {note && <p class="cache-note">{note}</p>}
      {error && <p class="error">{error}</p>}
      {!info && !error && <p class="placeholder">Choose a Splitwise export (CSV) to start.</p>}
      {info && !member && <p class="placeholder">Choose which member column is you.</p>}

      {analysis && (
        <>
          <div class="sw-summary">
            <div class="sw-card sw-card-main">
              <span class="sw-k">This import books</span>
              <span class="sw-v">{rupee(analysis.sharesTotal)}</span>
              <span class="sw-s">
                your share of {counts.book} expense{counts.book === 1 ? "" : "s"} · Dr expense heads, Cr Splitwise
              </span>
            </div>
            <div class="sw-card">
              <span class="sw-k">From your bank</span>
              <span class="sw-v">{rupee(analysis.paidTotal)}</span>
              <span class="sw-s">
                you paid on these expenses
                {analysis.settlementsNet !== 0 &&
                  ` · settle-ups ${analysis.settlementsNet > 0 ? "paid" : "received"} ${rupee(analysis.settlementsNet)}`}{" "}
                — book those bank entries to Splitwise
              </span>
            </div>
            {startFrom && (
              <div class="sw-card">
                <span class="sw-k">Opening on {formatDate(startFrom)}</span>
                <span class="sw-v">{drCr(analysis.openingBeforeStart)}</span>
                <span class="sw-s">your balance before the start date — the Splitwise ledger's opening</span>
              </div>
            )}
            <div class="sw-card">
              <span class="sw-k">Splitwise balance ({analysis.member})</span>
              <span class="sw-v">{balanceWords(analysis.totalBalance)}</span>
              <span class="sw-s">
                Tally's Splitwise ledger should read <b>{drCr(analysis.totalBalance)}</b> once everything is pushed
                {tallyNow !== null && <> · now {drCr(tallyNow)}</>}
              </span>
            </div>
          </div>

          <Segmented<Tab>
            label="Rows"
            value={tab}
            onChange={setTab}
            options={[
              { id: "book", label: `To import (${counts.book})` },
              { id: "needs", label: `Type your share (${counts.needs})` },
              { id: "out", label: `Left out (${counts.out})` },
              { id: "all", label: `All (${counts.all})` },
            ]}
          />

          <div class="grid-wrap">
            <table class="txn-table sw-grid">
              <thead>
                <tr>
                  <th>Date</th>
                  <th>Description</th>
                  <th>Category</th>
                  <th class="num">Cost</th>
                  <th class="num">You paid</th>
                  <th class="num">Your balance</th>
                  <th class="num">Your share</th>
                  <th>Status</th>
                </tr>
              </thead>
              <tbody>
                {shown.length === 0 && (
                  <tr>
                    <td colSpan={8} class="placeholder">
                      Nothing here.
                    </td>
                  </tr>
                )}
                {shown.map((r) => {
                  const t = typed[r.line];
                  const bad = t !== undefined && Number.isNaN(parseAmount(t) as number);
                  return (
                    <tr key={r.line} class={r.included || r.kind === "needsShare" ? "" : "row-skip"}>
                      <td class="nowrap">{formatDate(r.date)}</td>
                      <td>{r.description}</td>
                      <td class="cell-muted">{r.category}</td>
                      <td class="num">
                        {r.currency !== analysis.currency ? `${r.currency} ${(r.cost / 100).toFixed(2)}` : rupee(r.cost)}
                      </td>
                      <td class="num">{r.paid === null ? "—" : r.paid ? rupee(r.paid) : ""}</td>
                      <td class={`num ${r.net > 0 ? "sw-pos" : r.net < 0 ? "sw-neg" : ""}`}>
                        {r.net === 0 ? "" : `${r.net > 0 ? "+" : "−"}${rupee(r.net)}`}
                      </td>
                      <td class="num">
                        {editable(r) ? (
                          <input
                            type="text"
                            class={`sw-share num${bad || r.kind === "needsShare" ? " needs-input" : ""}${r.overridden ? " sw-typed" : ""}`}
                            value={t ?? (r.share !== null ? (r.share / 100).toFixed(2) : "")}
                            placeholder={r.kind === "needsShare" ? "share?" : ""}
                            title="Your share of this expense — 0 leaves it out"
                            onInput={(e) => setTyped((m) => ({ ...m, [r.line]: (e.target as HTMLInputElement).value }))}
                            onKeyDown={(e) => {
                              if (e.key === "Escape" && t !== undefined) {
                                e.preventDefault();
                                setTyped((m) => {
                                  const n = { ...m };
                                  delete n[r.line];
                                  return n;
                                });
                              }
                            }}
                          />
                        ) : (
                          ""
                        )}
                      </td>
                      <td>
                        <span class={KIND_PILL[r.kind]}>{KIND_LABEL[r.kind]}</span>
                        <div class="sw-note">{r.note}</div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>

          <div class="import-footer">
            <span class="hints">Type a share to correct it · Esc in a share restores the worked-out one · 0 leaves a row out</span>
            <span class="footer-spacer" />
            <div class="footer-warnings">
              {analysis.needsShare > 0 && (
                <span class="warn-text">
                  {analysis.needsShare === 1 ? "1 row needs" : `${analysis.needsShare} rows need`} your share
                </span>
              )}
              {!ledgerGuid && <span class="warn-text">Choose the Splitwise ledger</span>}
            </div>
            <button type="button" class="primary" disabled={!canReview || busy} onClick={review}>
              {busy ? "Checking…" : "Review →"}
            </button>
          </div>
        </>
      )}
    </section>
  );
}
