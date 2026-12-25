// Reports › Trial Balance: Tally's Trial Balance / Group Summary / Ledger
// Vouchers for one company and period, with the entries Tally Bridge hasn't
// pushed yet added in (or shown alone). Read-only — nothing here writes to
// Tally or changes an entry; an unpushed line opens in the Daybook.
//
// Keys (when focus isn't in a field): ↑/↓ row · Enter open · Esc / Backspace
// back · B basis · V reviewed only · Ctrl+R re-read from Tally.
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { save } from "@tauri-apps/plugin-dialog";
import { PageHeader } from "../../components/PageHeader";
import { Segmented } from "../../components/Segmented";
import { DateInput } from "../../components/DateInput";
import { Combobox } from "../../components/Combobox";
import { formatDate, rupee, todayIso } from "../../lib/format";
import { fetchCompanies, reportLedgerVouchers, reportTrialBalance, reportUnpushedSpan, saveReportCsv } from "../../lib/ipc";
import type { LedgerVoucherReport, ReportLedger, TallyCompany, TrialBalanceReport } from "../../lib/types";
import type { QueryItem } from "../bank/filterQuery";
import {
  amount,
  balance,
  buildTree,
  csv,
  figures,
  ledgerRows,
  pathTo,
  plain,
  presetRange,
  rowsOf,
  total,
  voucherLines,
  type Basis,
  type EntrySet,
  type Figures,
  type PeriodId,
  type Row,
} from "./reportMath";

const BASES: { id: Basis; label: string; title: string }[] = [
  { id: "projected", label: "Tally + not pushed", title: "What Tally will show once everything here is pushed" },
  { id: "tally", label: "Tally only", title: "Tally's own figures" },
  { id: "unpushed", label: "Not pushed only", title: "Only the entries Tally Bridge hasn't pushed yet" },
];

const PERIODS: { id: PeriodId; label: string }[] = [
  { id: "thisMonth", label: "This month" },
  { id: "lastMonth", label: "Last month" },
  { id: "thisFY", label: "This FY" },
  { id: "lastFY", label: "Last FY" },
  { id: "unpushed", label: "Unpushed period" },
  { id: "custom", label: "Custom" },
];

type View = "groups" | "ledgers";

const COMPANY_KEY = "reports.company";

export function ReportsView({ onOpenDaybook }: { onOpenDaybook: (items: QueryItem[]) => void }) {
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [company, setCompany] = useState(() => localStorage.getItem(COMPANY_KEY) ?? "");
  const [period, setPeriod] = useState<PeriodId>("thisMonth");
  const [[from, to], setRange] = useState<[string, string]>(() => presetRange("thisMonth", todayIso()));
  const [basis, setBasis] = useState<Basis>("projected");
  const [entries, setEntries] = useState<EntrySet>("all");
  const [showPart, setShowPart] = useState(true);
  const [view, setView] = useState<View>("groups");
  const [report, setReport] = useState<TrialBalanceReport | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  /** The group open in the Group Summary ("" = the top). */
  const [group, setGroup] = useState("");
  /** The ledger open in Ledger Vouchers. */
  const [ledger, setLedger] = useState<ReportLedger | null>(null);
  const [lv, setLv] = useState<LedgerVoucherReport | null>(null);
  const [lvLoading, setLvLoading] = useState(false);
  const [active, setActive] = useState(0);
  const tableRef = useRef<HTMLTableElement>(null);
  const reqId = useRef(0);

  const loadCompanies = async (refresh = false) => {
    try {
      const list = await fetchCompanies(refresh);
      setCompanies(list.companies);
      if (!list.companies.some((c) => c.guid === company)) setCompany(list.companies[0]?.guid ?? "");
    } catch (e) {
      setError(String(e));
    }
  };
  useEffect(() => {
    loadCompanies();
  }, []);
  useEffect(() => {
    if (company) localStorage.setItem(COMPANY_KEY, company);
  }, [company]);

  const choosePeriod = async (p: PeriodId) => {
    setPeriod(p);
    setNote(null);
    if (p === "custom") return;
    if (p === "unpushed") {
      if (!company) return;
      try {
        const s = await reportUnpushedSpan(company);
        if (!s.from || !s.to) {
          setNote("This company has no entries waiting to be pushed — showing this month.");
          setRange(presetRange("thisMonth", todayIso()));
        } else setRange([s.from, s.to]);
      } catch (e) {
        setError(String(e));
      }
      return;
    }
    setRange(presetRange(p, todayIso()));
  };
  // The unpushed span is per company.
  useEffect(() => {
    if (period === "unpushed") choosePeriod("unpushed");
  }, [company]);

  const load = async () => {
    if (!company || !from || !to) return;
    if (from > to) return setError("The period's start is after its end.");
    const id = ++reqId.current;
    setLoading(true);
    setError(null);
    try {
      const r = await reportTrialBalance(company, from, to);
      if (id !== reqId.current) return;
      setReport(r);
    } catch (e) {
      if (id === reqId.current) {
        setError(String(e));
        setReport(null);
      }
    } finally {
      if (id === reqId.current) setLoading(false);
    }
  };
  useEffect(() => {
    load();
    setLedger(null);
    setLv(null);
  }, [company, from, to]);

  const loadLedger = async (l: ReportLedger) => {
    setLedger(l);
    setLv(null);
    setActive(0);
    setLvLoading(true);
    try {
      setLv(await reportLedgerVouchers(company, l.guid, from, to));
    } catch (e) {
      setError(String(e));
    } finally {
      setLvLoading(false);
    }
  };

  const tree = useMemo(
    () => (report ? buildTree(report.groups, report.ledgers, basis, entries) : null),
    [report, basis, entries]
  );
  const rows: Row[] = useMemo(() => {
    if (!report || !tree) return [];
    return view === "ledgers" ? ledgerRows(report.ledgers, basis, entries) : rowsOf(tree, group, basis, entries);
  }, [tree, report, view, group, basis, entries]);
  const totals = total(rows);
  // The whole company's totals (every ledger), for the balance warning shown
  // on every view.
  const whole = useMemo(
    () => (report ? total(ledgerRows(report.ledgers, basis, entries, true)) : null),
    [report, basis, entries]
  );
  const lines = useMemo(() => (lv ? voucherLines(lv.lines, basis, entries) : []), [lv, basis, entries]);
  const ledgerFig: Figures | null = ledger ? figures(ledger, basis, entries) : null;

  // A drill (or going back) lands on the new table's first row, focused, so
  // the keys keep working without a click.
  const [drilled, setDrilled] = useState(0);
  useEffect(() => {
    setActive(0);
    if (!drilled) return;
    requestAnimationFrame(() => tableRef.current?.querySelector<HTMLTableRowElement>('tr[data-i="0"]')?.focus());
  }, [group, view, ledger?.guid, drilled, lv]);
  // The table had focus and its focused row went away (e.g. a basis change
  // dropped it): focus goes back to the row at the same place, not the body.
  const tableFocused = useRef(false);
  useEffect(() => {
    const n = ledger ? lines.length : rows.length;
    if (active >= n && n > 0) setActive(n - 1);
    if (n === 0 || !tableFocused.current) return;
    requestAnimationFrame(() => {
      const el = document.activeElement;
      if (el && el !== document.body) return;
      tableRef.current?.querySelector<HTMLTableRowElement>(`tr[data-i="${Math.min(active, n - 1)}"]`)?.focus();
    });
  }, [rows, lines]);
  // Opened with a company already chosen: the first report lands focused on
  // its first row (the company picker isn't focused), so the keys work at once.
  const focusOnLoad = useRef(!!company);
  useEffect(() => {
    if (!report || !focusOnLoad.current) return;
    focusOnLoad.current = false;
    const free = document.activeElement === document.body || document.activeElement === null;
    if (free) requestAnimationFrame(() => tableRef.current?.querySelector<HTMLTableRowElement>('tr[data-i="0"]')?.focus());
  }, [report]);
  // Keep the active row in view and focused while the table has focus.
  useEffect(() => {
    const tr = tableRef.current?.querySelector<HTMLTableRowElement>(`tr[data-i="${active}"]`);
    if (tr && tableRef.current?.contains(document.activeElement)) tr.focus();
  }, [active]);

  const openRow = (r: Row) => {
    setDrilled((n) => n + 1);
    if (r.kind === "group") setGroup(r.id);
    else {
      const l = report?.ledgers.find((x) => x.guid === r.id);
      if (l) loadLedger(l);
    }
  };
  const back = () => {
    setDrilled((n) => n + 1);
    if (ledger) {
      setLedger(null);
      setLv(null);
    } else if (view === "groups" && group && tree) {
      const up = tree.parentOf.get(group) ?? "";
      setGroup(tree.parentOf.has(up) ? up : "");
    }
  };
  const openUnpushed = (dateIso: string, paise: number) =>
    onOpenDaybook([
      { field: "date", op: "eq", key: null, value: dateIso, negate: false },
      { field: "amount", op: "eq", key: null, value: (paise / 100).toFixed(2), negate: false },
      { field: "company", op: "eq", key: null, value: company, negate: false },
    ]);

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.ctrlKey && (e.key === "r" || e.key === "R")) {
      e.preventDefault();
      if (ledger) loadLedger(ledger);
      else load();
      return;
    }
    const t = e.target as HTMLElement;
    if (t.closest("input, textarea, select, [role=listbox]")) return;
    if (document.querySelector(".modal-overlay")) return;
    if (e.altKey || e.ctrlKey || e.metaKey) return;
    const n = ledger ? lines.length : rows.length;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      if (!tableRef.current?.contains(t)) return;
      e.preventDefault();
      setActive((a) => Math.max(0, Math.min(n - 1, a + (e.key === "ArrowDown" ? 1 : -1))));
    } else if (e.key === "Enter" && tableRef.current?.contains(t)) {
      e.preventDefault();
      if (ledger) {
        const l = lines[active];
        if (l?.source === "unpushed" && l.date) openUnpushed(l.date, l.dr || l.cr);
      } else if (rows[active]) openRow(rows[active]);
    } else if (e.key === "Escape" || e.key === "Backspace") {
      if (ledger || group) {
        e.preventDefault();
        back();
      }
    } else if (e.key === "b" || e.key === "B") {
      e.preventDefault();
      const i = BASES.findIndex((b) => b.id === basis);
      setBasis(BASES[(i + 1) % BASES.length].id);
    } else if (e.key === "v" || e.key === "V") {
      e.preventDefault();
      setEntries((x) => (x === "all" ? "reviewed" : "all"));
    }
  };

  // Keys work wherever focus is on this screen (not only inside it).
  const keyRef = useRef(onKeyDown);
  keyRef.current = onKeyDown;
  useEffect(() => {
    const h = (e: KeyboardEvent) => keyRef.current(e);
    window.addEventListener("keydown", h);
    return () => window.removeEventListener("keydown", h);
  }, []);

  const exportCsv = async () => {
    if (!report) return;
    const name = report.companyName.replace(/[^\w -]+/g, "").trim() || "report";
    const what = ledger ? ledger.name.replace(/[^\w -]+/g, "").trim() : view === "ledgers" ? "Trial Balance" : group || "Trial Balance";
    const path = await save({
      title: "Save the report as CSV",
      defaultPath: `${name} - ${what} ${from} to ${to}.csv`,
      filters: [{ name: "CSV", extensions: ["csv"] }],
    });
    if (!path) return;
    const head = [
      [report.companyName],
      [`${ledger ? "Ledger" : view === "ledgers" ? "Trial Balance" : group || "Trial Balance"}`, `${from} to ${to}`, basisLabel(basis, entries)],
    ];
    let body: (string | number)[][];
    if (ledger && ledgerFig) {
      let run = ledgerFig.opening;
      body = [
        ["Date", "Source", "Voucher type", "No.", "Particulars", "Narration", "Debit", "Credit", "Balance (Dr +)", "Status"],
        ["", "", "", "", "Opening balance", "", "", "", plain(ledgerFig.opening), ""],
        ...lines.map((l) => {
          run += l.dr - l.cr;
          return [l.date ?? "", l.source === "tally" ? "Tally" : "Not pushed", l.voucherType, l.voucherNo, l.particulars, l.narration, plain(l.dr), plain(l.cr), plain(run), l.status];
        }),
        ["", "", "", "", "Closing balance", "", plain(lines.reduce((a, l) => a + l.dr, 0)), plain(lines.reduce((a, l) => a + l.cr, 0)), plain(run), ""],
      ];
    } else {
      body = [
        ["Particulars", "Kind", "Opening (Dr +)", "Debit", "Credit", "Net (Dr − Cr)", "Closing (Dr +)", "Not pushed debit", "Not pushed credit"],
        ...rows.map((r) => [r.name, r.kind === "group" ? "Group" : "Ledger", plain(r.f.opening), plain(r.f.dr), plain(r.f.cr), plain(r.f.dr - r.f.cr), plain(r.f.closing), plain(r.f.npDr), plain(r.f.npCr)]),
        ["Grand total", "", plain(totals.opening), plain(totals.dr), plain(totals.cr), plain(totals.dr - totals.cr), plain(totals.closing), plain(totals.npDr), plain(totals.npCr)],
      ];
    }
    try {
      await saveReportCsv(path, csv([...head, [], ...body]));
      setNote(`Saved ${path}`);
    } catch (e) {
      setError(String(e));
    }
  };

  const crumbs = tree && view === "groups" ? pathTo(tree, group) : [];

  return (
    <section class="reports-screen">
      <PageHeader
        title="Trial Balance"
        subtitle="Tally's figures with the entries not pushed yet added in — to check them before you push. Read-only."
      >
        <button type="button" onClick={() => (ledger ? loadLedger(ledger) : load())} disabled={loading || !company} title="Re-read from Tally (Ctrl+R)">
          ↻ Refresh
        </button>
        <button type="button" onClick={exportCsv} disabled={!report}>
          Export CSV
        </button>
      </PageHeader>

      <div class="reports-controls">
        <div class="field">
          <label for="rp-company">Company</label>
          <Combobox
            id="rp-company"
            autoFocus={!company}
            options={companies.map((c) => ({ value: c.guid, label: c.name }))}
            value={company}
            onChange={setCompany}
            onRefresh={() => loadCompanies(true)}
            placeholder="Type to filter companies…"
            emptyText="No companies — refresh"
          />
        </div>
        <div class="field">
          <label for="rp-period">Period</label>
          <select id="rp-period" value={period} onChange={(e) => choosePeriod((e.target as HTMLSelectElement).value as PeriodId)}>
            {PERIODS.map((p) => (
              <option key={p.id} value={p.id}>
                {p.label}
              </option>
            ))}
          </select>
        </div>
        <div class="field">
          <label>From</label>
          <DateInput
            value={from}
            onChange={(v) => {
              setPeriod("custom");
              if (v) setRange([v, to]);
            }}
          />
        </div>
        <div class="field">
          <label>To</label>
          <DateInput
            value={to}
            onChange={(v) => {
              setPeriod("custom");
              if (v) setRange([from, v]);
            }}
          />
        </div>
      </div>
      <div class="reports-controls">
        <div class="field">
          <label>
            Basis <kbd>B</kbd>
          </label>
          <Segmented label="Basis" options={BASES} value={basis} onChange={setBasis} />
        </div>
        <div class="field">
          <label>
            Entries not pushed <kbd>V</kbd>
          </label>
          <Segmented
            label="Entries not pushed"
            value={entries}
            onChange={setEntries}
            options={[
              { id: "all", label: "All", title: "Every entry not pushed yet, reviewed or not" },
              { id: "reviewed", label: "Reviewed only", title: "Only fully reviewed entries — what the next push would send" },
            ]}
          />
        </div>
        <div class="field">
          <label>Show</label>
          <Segmented
            label="Show"
            value={view}
            onChange={(v) => {
              setView(v);
              setLedger(null);
              setLv(null);
            }}
            options={[
              { id: "groups", label: "By group" },
              { id: "ledgers", label: "All ledgers" },
            ]}
          />
        </div>
        <label class="reports-check">
          <input type="checkbox" checked={showPart} onChange={(e) => setShowPart((e.target as HTMLInputElement).checked)} /> Show the
          not-pushed part
        </label>
      </div>

      {report && <Strip report={report} basis={basis} entries={entries} />}
      {note && <p class="cache-note">{note}</p>}
      {error && <p class="error">{error}</p>}
      {report?.warnings.map((w) => (
        <p class="warning" key={w}>
          {w}
        </p>
      ))}
      {whole && (whole.dr !== whole.cr || whole.opening !== 0) && (
        <p class="warning small">
          {whole.dr !== whole.cr
            ? `For the whole company, debits and credits differ by ${rupee(whole.dr - whole.cr)} — some vouchers or entries may not have been read.`
            : `For the whole company, the openings don't net to zero (${balance(whole.opening, rupee)}) — Tally's opening difference, or ledgers Tally didn't list.`}
        </p>
      )}
      {lv?.warnings.map((w) => (
        <p class="warning" key={`lv-${w}`}>
          {w}
        </p>
      ))}
      {loading && !report && <p class="placeholder">Reading Tally…</p>}
      {!company && <p class="placeholder">Choose a company.</p>}

      {report && (
        <nav class="reports-crumbs" aria-label="Where you are">
          <button type="button" class="link-btn" onClick={() => { setGroup(""); setLedger(null); setLv(null); }}>
            {report.companyName}
          </button>
          {crumbs.map((g) => (
            <span key={g}>
              {" › "}
              <button type="button" class="link-btn" onClick={() => { setGroup(g); setLedger(null); setLv(null); }}>
                {g}
              </button>
            </span>
          ))}
          {ledger && <span> › {ledger.name}</span>}
          <span class="reports-period">
            {" "}
            · {formatDate(from)} to {formatDate(to)}
            {loading && " · reading…"}
          </span>
        </nav>
      )}

      {report && !ledger && (
        <div class="grid-wrap">
          <table class="txn-table grid reports-table" ref={tableRef} onFocusIn={() => (tableFocused.current = true)} onFocusOut={(e) => (tableFocused.current = !(e as FocusEvent).relatedTarget)}>
            <thead>
              <tr>
                <th class="rp-name">Particulars</th>
                <th class="num">Opening</th>
                <th class="num">Debit</th>
                <th class="num">Credit</th>
                <th class="num">Net</th>
                <th class="num">Closing</th>
              </tr>
            </thead>
            <tbody>
              {rows.length === 0 && (
                <tr>
                  <td colSpan={6} class="placeholder">
                    Nothing in this period.
                  </td>
                </tr>
              )}
              {rows.map((r, i) => (
                <tr
                  key={r.kind + r.id}
                  data-i={i}
                  tabIndex={i === active ? 0 : -1}
                  class={`${r.kind === "group" ? "rp-group" : "rp-ledger"}${i === active ? " active" : ""}`}
                  onClick={() => setActive(i)}
                  onDblClick={() => openRow(r)}
                  onFocus={() => setActive(i)}
                >
                  <td class="rp-name">
                    <button type="button" class="link-btn" tabIndex={-1} onClick={() => openRow(r)}>
                      {r.name}
                    </button>
                    {r.notInTally && <span class="rp-tag" title="Only entries not pushed yet use this ledger">{r.id === "__unclassified__" ? "needs a ledger" : r.id === "__earlier_pl__" ? "earlier years" : "not in Tally"}</span>}
                  </td>
                  <td class="num">{balance(r.f.opening, rupee)}</td>
                  <Money v={r.f.dr} part={showPart && basis === "projected" ? r.f.npDr : 0} />
                  <Money v={r.f.cr} part={showPart && basis === "projected" ? r.f.npCr : 0} />
                  <td class="num">{balance(r.f.dr - r.f.cr, rupee)}</td>
                  <td class="num rp-closing">{balance(r.f.closing, rupee)}</td>
                </tr>
              ))}
            </tbody>
            <tfoot>
              <tr class="rp-total">
                <td>{group && view === "groups" ? `Total of ${group}` : "Grand total"}</td>
                <td class="num">{balance(totals.opening, rupee)}</td>
                <Money v={totals.dr} part={showPart && basis === "projected" ? totals.npDr : 0} />
                <Money v={totals.cr} part={showPart && basis === "projected" ? totals.npCr : 0} />
                <td class="num">{balance(totals.dr - totals.cr, rupee)}</td>
                <td class="num rp-closing">{balance(totals.closing, rupee)}</td>
              </tr>
            </tfoot>
          </table>
        </div>
      )}

      {report && ledger && ledgerFig && (
        <div class="grid-wrap">
          {lvLoading && <p class="placeholder">Reading the ledger's vouchers…</p>}
          <LedgerTable
            lines={lines}
            fig={ledgerFig}
            active={active}
            setActive={setActive}
            tableRef={tableRef}
            tableFocused={tableFocused}
            onOpen={(d, p) => openUnpushed(d, p)}
          />
        </div>
      )}
    </section>
  );
}

function basisLabel(b: Basis, e: EntrySet): string {
  const base = BASES.find((x) => x.id === b)!.label;
  return b === "tally" ? base : `${base} (${e === "all" ? "all entries" : "reviewed only"})`;
}

/** What the numbers include, in one line. */
function Strip({ report, basis, entries }: { report: TrialBalanceReport; basis: Basis; entries: EntrySet }) {
  const parts: string[] = [];
  if (basis !== "unpushed") parts.push(report.tallyOk ? `Tally as read at ${report.tallyReadAt}` : "Tally not read");
  if (basis !== "tally") {
    parts.push(
      `${report.unpushedCount} entr${report.unpushedCount === 1 ? "y" : "ies"} not pushed in the period` +
        (report.unreviewedCount ? ` (${report.unreviewedCount} not fully reviewed${entries === "reviewed" ? ", left out" : ""})` : "")
    );
    if (report.unclassifiedCount) parts.push(`${report.unclassifiedCount} without a ledger yet (shown as “Not classified”)`);
  }
  if (report.unpushedTradeGroups) parts.push(`${report.unpushedTradeGroups} trade voucher(s) not pushed are not counted yet`);
  return <p class="reports-strip">{parts.join(" · ")}</p>;
}

function Money({ v, part }: { v: number; part: number }) {
  return (
    <td class="num">
      {amount(v, rupee)}
      {part !== 0 && <div class="rp-part">incl. {rupee(part)} not pushed</div>}
    </td>
  );
}

function LedgerTable({
  lines,
  fig,
  active,
  setActive,
  tableRef,
  tableFocused,
  onOpen,
}: {
  lines: ReturnType<typeof voucherLines>;
  fig: Figures;
  active: number;
  setActive: (i: number) => void;
  tableRef: { current: HTMLTableElement | null };
  tableFocused: { current: boolean };
  onOpen: (dateIso: string, paise: number) => void;
}) {
  let run = fig.opening;
  const dr = lines.reduce((a, l) => a + l.dr, 0);
  const cr = lines.reduce((a, l) => a + l.cr, 0);
  return (
    <table class="txn-table grid reports-table" ref={tableRef} onFocusIn={() => (tableFocused.current = true)} onFocusOut={(e) => (tableFocused.current = !(e as FocusEvent).relatedTarget)}>
      <thead>
        <tr>
          <th>Date</th>
          <th class="rp-name">Particulars</th>
          <th>Type</th>
          <th>No.</th>
          <th class="num">Debit</th>
          <th class="num">Credit</th>
          <th class="num">Balance</th>
        </tr>
      </thead>
      <tbody>
        <tr class="rp-opening">
          <td />
          <td class="rp-name">Opening balance</td>
          <td />
          <td />
          <td />
          <td />
          <td class="num">{balance(fig.opening, rupee)}</td>
        </tr>
        {lines.length === 0 && (
          <tr>
            <td colSpan={7} class="placeholder">
              No vouchers or entries in this period.
            </td>
          </tr>
        )}
        {lines.map((l, i) => {
          run += l.dr - l.cr;
          const unpushed = l.source === "unpushed";
          return (
            <tr
              key={`${l.source}-${l.entryId ?? ""}-${i}`}
              data-i={i}
              tabIndex={i === active ? 0 : -1}
              class={`${unpushed ? "rp-unpushed" : ""}${i === active ? " active" : ""}`}
              onClick={() => setActive(i)}
              onFocus={() => setActive(i)}
              onDblClick={() => unpushed && l.date && onOpen(l.date, l.dr || l.cr)}
            >
              <td>{formatDate(l.date)}</td>
              <td class="rp-name">
                {l.particulars}
                {unpushed && (
                  <span class={`rp-tag st-${l.status.replace(/\s+/g, "-").toLowerCase()}`} title="Not pushed yet — Enter opens it in the Daybook">
                    not pushed · {l.status}
                  </span>
                )}
                {l.narration && <div class="rp-narration">{l.narration}</div>}
              </td>
              <td>{l.voucherType}</td>
              <td>{l.voucherNo}</td>
              <td class="num">{amount(l.dr, rupee)}</td>
              <td class="num">{amount(l.cr, rupee)}</td>
              <td class="num">{balance(run, rupee)}</td>
            </tr>
          );
        })}
      </tbody>
      <tfoot>
        <tr class="rp-total">
          <td />
          <td>Closing balance</td>
          <td />
          <td />
          <td class="num">{amount(dr, rupee)}</td>
          <td class="num">{amount(cr, rupee)}</td>
          <td class="num rp-closing">{balance(run, rupee)}</td>
        </tr>
      </tfoot>
    </table>
  );
}
