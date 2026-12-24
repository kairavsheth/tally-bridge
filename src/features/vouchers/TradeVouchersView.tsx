import { formatDate } from "../../lib/format";
import { useEffect, useRef, useState } from "preact/hooks";
import { open } from "@tauri-apps/plugin-dialog";
import {
  tradePushOverview,
  pushTradeVouchers,
  uploadTradeHoldingsReports,
  assignTradeHoldingsSection,
  updateTradeHoldingsReport,
  removeTradeHoldingsReport,
  setTradeInstrumentClass,
  fetchStockItems,
} from "../../lib/ipc";
import type {
  HoldingOverride,
  HoldingRow,
  HoldingsReportFile,
  HoldingsReportInfo,
  HoldingsReportSection,
  HoldingsTarget,
  SectionAssignedBy,
  InstrumentClass,
  TallyMasterRef,
  TradeCompanyPush,
  TradePushSummary,
  TradeVoucherPreview,
  TradeVoucherResult,
  VoucherLine,
} from "../../lib/types";
import { useDialogs } from "../../components/dialogs";
import { Combobox } from "../../components/Combobox";
import { masterEmptyText } from "../../lib/masterLists";
import { companyHue } from "../bank/transactionType";
import { companyName } from "../../lib/companies";

type Tab = "summary" | "preview";

const REPORT_EXTENSIONS = ["xlsx", "xls", "csv", "tsv", "txt"];

const CLASS_LABELS: Record<InstrumentClass, string> = {
  equity: "Equity share (12 m)",
  equityFund: "Equity fund / ETF (12 m)",
  nonEquityFund: "Other fund — gold, intl (36 m → 12 m from 23-Jul-24)",
  specifiedFund: "Debt fund, Sec 50AA (always short-term from Apr-23)",
};

function rupees(paise: number): string {
  return (Math.abs(paise) / 100).toLocaleString("en-IN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
}

/** Signed paise → "₹ X Dr/Cr" (negative = debit). */
function drcr(paise: number): string {
  return `₹ ${rupees(paise)} ${paise < 0 ? "Dr" : "Cr"}`;
}

/** 1e-4-rupee rate → a plain decimal string. */
function rate(r: number): string {
  const whole = Math.trunc(r / 10000);
  const frac = Math.abs(r % 10000);
  return frac % 100 === 0
    ? `${whole}.${String(frac / 100).padStart(2, "0")}`
    : `${whole}.${String(frac).padStart(4, "0")}`;
}

function qty(n: number): string {
  return n.toLocaleString("en-IN");
}


const sameKey = (o: HoldingOverride, company: string, godown: string, item: string) =>
  o.company === company && o.godown === godown && o.stockItem.toLowerCase() === item.toLowerCase();

/** A company (GUID) as a colour-coded chip showing its name. */
function CompanyChip({ company }: { company: string }) {
  return (
    <span class="company-chip" style={`--hue:${companyHue(company)}`}>
      {companyName(company)}
    </span>
  );
}

/** One ledger line of a voucher preview (with its inventory + batches). */
function VLine({ line }: { line: VoucherLine }) {
  return (
    <div class="push-vline">
      <span class="push-vline-led">
        {line.ledger}
        {line.isParty && <span class="push-flag"> party</span>}
      </span>
      <span class={"push-vline-amt " + (line.amount < 0 ? "dr" : "cr")}>{drcr(line.amount)}</span>
      {line.inventory && (
        <div class="push-inv">
          {line.inventory.stockItem} · {qty(line.inventory.qty)} @ {rate(line.inventory.rate)}
          <ul class="push-batches">
            {line.inventory.batches.map((b, i) => (
              <li key={i}>
                {b.batch} · {b.godown} · {qty(b.qty)}
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}

function VoucherPreviewCard({ v }: { v: TradeVoucherPreview }) {
  const held = !v.blocked && !v.willPush;
  return (
    <div class={"push-voucher" + (v.blocked ? " blocked" : held ? " held" : v.rebook ? " rebook" : "")}>
      <div class="push-voucher-head">
        <strong>{v.investor}</strong> · {formatDate(v.date)}
        {v.contractNo && <span class="acct-tail"> · {v.contractNo}</span>}
        {v.capitalGains && <span class="pill pill-soft"> capital gains</span>}
        {v.rebook && (
          <span class="push-badge rebook" title="Already pushed — its FIFO allocation changed, so it is ALTERed in Tally">
            re-book
          </span>
        )}
        {!v.blocked && v.willPush && !v.rebook && <span class="push-badge ready">will push</span>}
        {held && <span class="push-badge none">held back</span>}
      </div>
      {v.blocked ? (
        <div class="push-blocked">⚠ {v.blockReason ?? "blocked"}</div>
      ) : (
        <>
          {held && v.verifyReason && <div class="push-held">Holdings not matched: {v.verifyReason}</div>}
          {v.overrides.length > 0 && (
            <ul class="push-overrides">
              {v.overrides.map((o, i) => (
                <li key={i}>Override — {o}</li>
              ))}
            </ul>
          )}
          {v.pushOverrideComment && (
            <div class="push-overrides">Pushed earlier with override: {v.pushOverrideComment}</div>
          )}
          <div class="push-narr">{v.narration}</div>
          {v.lines.map((l, i) => (
            <VLine key={i} line={l} />
          ))}
        </>
      )}
    </div>
  );
}

function StatusPill({ h }: { h: HoldingRow }) {
  if (h.overrideComment) {
    return (
      <span class="push-badge override" title={h.overrideComment}>
        overridden
      </span>
    );
  }
  if (h.status === "matched") return <span class="push-badge ready">matched</span>;
  if (h.status === "mismatch") return <span class="push-badge blocked">mismatch</span>;
  return <span class="push-badge none">no report</span>;
}

function StockSummaryTable(props: {
  c: TradeCompanyPush;
  onOverride: (h: HoldingRow) => void;
  onClearOverride: (h: HoldingRow) => void;
  onClass: (h: HoldingRow, cls: InstrumentClass | null) => void;
}) {
  const { c } = props;
  if (c.holdings.length === 0) {
    return <p class="push-empty">No holdings to project for this company.</p>;
  }
  return (
    <table class="push-table">
      <thead>
        <tr>
          <th>Stock item</th>
          <th>Godown</th>
          <th class="num">Tally now</th>
          <th class="num">Pending ±</th>
          <th class="num">Projected</th>
          <th class="num">Report</th>
          <th>Status</th>
          <th>Holding-period class</th>
          <th />
        </tr>
      </thead>
      <tbody>
        {c.holdings.map((h) => (
          <tr key={`${h.godown}|${h.stockItem}`} class={h.status === "mismatch" && !h.overrideComment ? "push-row-short" : ""}>
            <td>{h.stockItem}</td>
            <td>{h.godown}</td>
            <td class="num">{qty(h.tallyQty)}</td>
            <td class="num">{h.pendingQty ? (h.pendingQty > 0 ? "+" : "") + qty(h.pendingQty) : "—"}</td>
            <td class="num">
              <strong>{qty(h.projected)}</strong>
            </td>
            <td class="num" title={h.asOf ? `as of ${formatDate(h.asOf)}` : undefined}>
              {h.reportQty === null ? "—" : qty(h.reportQty)}
            </td>
            <td>
              <StatusPill h={h} />
              {h.overrideComment && <div class="push-override-note">{h.overrideComment}</div>}
            </td>
            <td>
              <select
                class="push-class"
                disabled={!h.stockItemGuid}
                value={h.classOverridden ? h.instrumentClass : ""}
                onChange={(e) => {
                  const v = (e.target as HTMLSelectElement).value;
                  props.onClass(h, v ? (v as InstrumentClass) : null);
                }}
              >
                <option value="">Auto — {CLASS_LABELS[h.instrumentClass]}</option>
                {(Object.keys(CLASS_LABELS) as InstrumentClass[]).map((k) => (
                  <option key={k} value={k}>
                    {CLASS_LABELS[k]}
                  </option>
                ))}
              </select>
            </td>
            <td>
              {h.overrideComment ? (
                <button class="push-link" onClick={() => props.onClearOverride(h)}>
                  ✕ Remove override
                </button>
              ) : h.status !== "matched" ? (
                <button class="push-link danger" onClick={() => props.onOverride(h)}>
                  Override…
                </button>
              ) : null}
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

const ASSIGNED_BY: Record<SectionAssignedBy, string> = {
  user: "chosen by you",
  clientCode: "matched by client code",
  investor: "matched by investor name",
  holdings: "matched by its holdings",
};

const targetKey = (t: HoldingsTarget) => `${t.company}|${t.godownGuid}`;

/** Every uploaded holdings report file and where each of its sections (one
 *  per investor / account) goes: upload, as-of date, quantity column, and
 *  per-section godown (auto-matched, chosen, or ignored). */
function HoldingsReportsPanel(props: {
  reports: HoldingsReportFile[];
  targets: HoldingsTarget[];
  onChanged: () => void;
  onError: (e: string) => void;
}) {
  const dialogs = useDialogs();
  const [busy, setBusy] = useState(false);

  const run = async (f: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await f();
      props.onChanged();
    } catch (e) {
      props.onError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const upload = async () => {
    const selected = await open({
      multiple: true,
      title: "Holdings reports",
      filters: [
        { name: "Holdings reports", extensions: REPORT_EXTENSIONS },
        { name: "All files", extensions: ["*"] },
      ],
    });
    if (!selected) return;
    const paths = Array.isArray(selected) ? selected : [selected];
    await run(async () => {
      const res = await uploadTradeHoldingsReports(paths);
      const failed = res.filter((r) => r.error);
      if (failed.length > 0) {
        props.onError(failed.map((f) => `${f.fileName}: ${f.error}`).join("\n"));
      }
    });
  };

  const remove = async (r: HoldingsReportFile) => {
    const ok = await dialogs.confirm({
      title: "Remove holdings report",
      message: `Remove ${r.fileName}? The godowns it covers will no longer be verified by it.`,
      confirmLabel: "Remove",
      danger: true,
    });
    if (ok) await run(() => removeTradeHoldingsReport(r.id));
  };

  const assign = (r: HoldingsReportFile, sec: HoldingsReportSection, value: string) => {
    if (value === "") return run(() => assignTradeHoldingsSection({ id: r.id, section: sec.index }));
    if (value === "ignore") return run(() => assignTradeHoldingsSection({ id: r.id, section: sec.index, ignored: true }));
    const t = props.targets.find((x) => targetKey(x) === value);
    if (!t) return;
    return run(() =>
      assignTradeHoldingsSection({ id: r.id, section: sec.index, company: t.company, godownGuid: t.godownGuid }),
    );
  };

  const targetLabel = (t: HoldingsTarget) => `${companyName(t.company)} · ${t.godown}`;

  return (
    <div class="push-reports">
      <div class="push-reports-head">
        <h3>Holdings reports</h3>
        <span class="push-hint">
          One file can cover several investors (a combined report) or one; each investor section is matched to its
          godown by client code, investor name, or its holdings.
        </span>
        <span class="push-company-spacer" />
        <button class="push-link" disabled={busy} onClick={upload}>
          ＋ Upload holdings reports…
        </button>
      </div>
      {props.reports.length === 0 && <p class="push-hint">No holdings report uploaded yet — nothing can be verified.</p>}
      {props.reports.map((r) => (
        <div class="push-report" key={r.id}>
          <strong>{r.fileName}</strong>
          <label class="push-report-field">
            as of{" "}
            <input
              type="date"
              value={r.asOf}
              disabled={busy}
              onChange={(e) => {
                const v = (e.target as HTMLInputElement).value;
                if (v) run(() => updateTradeHoldingsReport({ id: r.id, asOf: v }));
              }}
            />
          </label>
          {r.asOfSource === "assumed" && (
            <span class="push-badge blocked" title="The file prints no date — check the as-of date">
              date assumed — check it
            </span>
          )}
          {r.qtyColumns.length > 1 && (
            <label class="push-report-field">
              quantity column{" "}
              <select
                value={String(r.qtyColumn)}
                disabled={busy}
                onChange={(e) =>
                  run(() => updateTradeHoldingsReport({ id: r.id, qtyColumn: Number((e.target as HTMLSelectElement).value) }))
                }
              >
                {r.qtyColumns.map((i) => (
                  <option key={i} value={String(i)}>
                    {r.headers[i] || `Column ${i + 1}`}
                  </option>
                ))}
              </select>
            </label>
          )}
          <span class="push-company-spacer" />
          <button class="push-link danger" disabled={busy} onClick={() => remove(r)}>
            Remove
          </button>
          <table class="push-table push-report-rows">
            <thead>
              <tr>
                <th>Investor / account</th>
                <th class="num">Rows</th>
                <th>Godown</th>
                <th>Status</th>
              </tr>
            </thead>
            <tbody>
              {r.sections.map((sec) => {
                const user = sec.assignedBy === "user";
                const value = sec.status === "ignored" ? "ignore" : user && sec.target ? targetKey(sec.target) : "";
                const auto = !user && sec.target && sec.status !== "ignored" ? targetLabel(sec.target) : null;
                const pct = (t: HoldingsTarget) => sec.candidates.find(([c]) => targetKey(c) === targetKey(t))?.[1];
                return (
                  <tr key={sec.index}>
                    <td>
                      {sec.label ?? <em>not named in the file</em>}
                      {sec.clientCode && <span class="acct-tail"> · {sec.clientCode}</span>}
                    </td>
                    <td class="num">{sec.rows}</td>
                    <td>
                      <select class="push-class" value={value} disabled={busy} onChange={(e) => assign(r, sec, (e.target as HTMLSelectElement).value)}>
                        <option value="">{auto ? `Auto — ${auto}` : "Auto — not matched"}</option>
                        {props.targets.map((t) => {
                          const share = pct(t);
                          return (
                            <option key={targetKey(t)} value={targetKey(t)}>
                              {targetLabel(t)}
                              {share !== undefined ? ` (${Math.round(share * 100)}% of rows agree)` : ""}
                            </option>
                          );
                        })}
                        <option value="ignore">Ignore this section</option>
                      </select>
                    </td>
                    <td>
                      {sec.status === "assigned" && (
                        <span class="push-badge ready" title={sec.assignedBy ? ASSIGNED_BY[sec.assignedBy] : undefined}>
                          {sec.assignedBy ? ASSIGNED_BY[sec.assignedBy] : "assigned"}
                        </span>
                      )}
                      {sec.status === "unassigned" && <span class="push-badge blocked">unassigned</span>}
                      {sec.status === "ignored" && <span class="push-badge none">ignored</span>}
                      {sec.status === "superseded" && <span class="push-badge none">superseded</span>}
                      {sec.note && <div class="push-override-note">{sec.note}</div>}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      ))}
    </div>
  );
}

/** Which report section checks one of a company's godowns, and mapping of its
 *  rows no stock item was found for. */
function GodownCoverage(props: {
  godown: TallyMasterRef;
  report: HoldingsReportInfo | undefined;
  stockItems: TallyMasterRef[] | null;
  /** Why the stock-item list came back empty, if it did. */
  stockItemsWarning: string | null;
  loadStockItems: () => void;
  onChanged: () => void;
  onError: (e: string) => void;
}) {
  const { report, godown } = props;
  const [showRows, setShowRows] = useState(false);

  const update = async (args: Parameters<typeof updateTradeHoldingsReport>[0]) => {
    try {
      await updateTradeHoldingsReport(args);
      props.onChanged();
    } catch (e) {
      props.onError(String(e));
    }
  };

  if (!report) {
    return (
      <div class="push-report missing">
        <strong>{godown.name}</strong>
        <span class="push-hint">
          No holdings report covers this godown — upload one above, or choose this godown for a report section.
        </span>
      </div>
    );
  }
  const unmapped = report.rows.filter((r) => !r.stockItemGuid && r.qty !== 0);
  const options = (props.stockItems ?? []).map((m) => ({ value: m.guid, label: m.name }));
  return (
    <div class="push-report">
      <strong>{godown.name}</strong>
      <span class="push-hint">
        {report.fileName}
        {report.label ? ` · ${report.label}` : ""} · as of {formatDate(report.asOf)} · {report.rows.length} row(s) ·{" "}
        {ASSIGNED_BY[report.assignedBy]}
      </span>
      {unmapped.length > 0 && (
        <button
          class="push-link danger"
          onClick={() => {
            setShowRows(!showRows);
            if (!props.stockItems) props.loadStockItems();
          }}
        >
          {unmapped.length} unmapped row(s) {showRows ? "▴" : "▾"}
        </button>
      )}
      {showRows && (
        <table class="push-table push-report-rows">
          <thead>
            <tr>
              <th>ISIN</th>
              <th>Symbol / name</th>
              <th class="num">Qty</th>
              <th>Stock item</th>
            </tr>
          </thead>
          <tbody>
            {report.rows
              .filter((r) => r.qty !== 0 && (!r.stockItemGuid || r.mappedBy === "user"))
              .map((r) => (
                <tr key={r.index}>
                  <td>{r.isin ?? "—"}</td>
                  <td>{[r.symbol, r.name].filter(Boolean).join(" · ") || "—"}</td>
                  <td class="num">{qty(r.qty)}</td>
                  <td>
                    <Combobox
                      options={options}
                      value={r.stockItemGuid ?? ""}
                      placeholder={props.stockItems ? "Map to stock item…" : "Loading…"}
                      emptyText={
                        props.stockItems
                          ? masterEmptyText(options.length, props.stockItemsWarning, "No stock items cached")
                          : "Loading…"
                      }
                      onChange={(guid) => update({ id: report.id, mapRow: r.index, stockItemGuid: guid || null })}
                    />
                  </td>
                </tr>
              ))}
          </tbody>
        </table>
      )}
    </div>
  );
}

export function TradeVouchersView() {
  const dialogs = useDialogs();
  const firstTab = useRef<HTMLButtonElement>(null);

  const [tab, setTab] = useState<Tab>("summary");
  const [overview, setOverview] = useState<TradePushSummary | null>(null);
  const [overrides, setOverrides] = useState<HoldingOverride[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pushingCompany, setPushingCompany] = useState<string | null>(null);
  const [results, setResults] = useState<Record<string, TradeVoucherResult[]>>({});
  const [stockItems, setStockItems] = useState<Record<string, TallyMasterRef[]>>({});
  const [stockItemWarnings, setStockItemWarnings] = useState<Record<string, string | null>>({});

  const load = async (ov: HoldingOverride[] = overrides) => {
    setLoading(true);
    setError(null);
    try {
      setOverview(await tradePushOverview(ov));
    } catch (e) {
      setError(String(e));
      setOverview(null);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    firstTab.current?.focus();
    load([]);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const loadStockItems = async (company: string) => {
    try {
      const list = await fetchStockItems(company);
      setStockItems((s) => ({ ...s, [company]: list.items }));
      setStockItemWarnings((s) => ({ ...s, [company]: list.items.length ? null : list.warning }));
    } catch (e) {
      setError(String(e));
    }
  };

  const addOverride = async (c: TradeCompanyPush, h: HoldingRow) => {
    const what =
      h.status === "noReport"
        ? `${h.godown} has no holdings report`
        : `projected ${qty(h.projected)}, report ${qty(h.reportQty ?? 0)} (as of ${formatDate(h.asOf)})`;
    const comment = await dialogs.prompt({
      title: `Override holdings check — ${h.stockItem}`,
      message:
        `${h.stockItem} in ${h.godown}: ${what}.\n\n` +
        `Why is it safe to push anyway? The reason is stored on every voucher pushed under this override.`,
      placeholder: "Reason (required)",
      required: true,
      multiline: true,
      confirmLabel: "Continue",
    });
    if (!comment || !comment.trim()) return;
    const ok = await dialogs.confirm({
      title: "Push without a matching holding?",
      message:
        `Vouchers moving ${h.stockItem} in ${h.godown} will be pushed even though the holdings don't match the report. ` +
        `An unmatched holding usually means a missing or wrong trade — the FIFO allocation and capital gains may be wrong.`,
      confirmLabel: "Override",
      danger: true,
    });
    if (!ok) return;
    const next = [
      ...overrides.filter((o) => !sameKey(o, c.company, h.godown, h.stockItem)),
      { company: c.company, godown: h.godown, stockItem: h.stockItem, comment: comment.trim() },
    ];
    setOverrides(next);
    await load(next);
  };

  const clearOverride = async (c: TradeCompanyPush, h: HoldingRow) => {
    const next = overrides.filter((o) => !sameKey(o, c.company, h.godown, h.stockItem));
    setOverrides(next);
    await load(next);
  };

  const setClass = async (h: HoldingRow, cls: InstrumentClass | null) => {
    if (!h.stockItemGuid) return;
    try {
      await setTradeInstrumentClass(h.stockItemGuid, cls);
      await load();
    } catch (e) {
      setError(String(e));
    }
  };

  const doPush = async (c: TradeCompanyPush) => {
    const companyOverrides = overrides.filter((o) => o.company === c.company);
    const ok = await dialogs.confirm({
      title: `Push to Tally — ${companyName(c.company)}`,
      message:
        `Create ${c.readyGroups} new trade voucher group(s)` +
        (c.rebookGroups > 0
          ? ` and RE-BOOK ${c.rebookGroups} already-pushed group(s) — their FIFO batch allocation changed, ` +
            `so the vouchers already in Tally will be ALTERED`
          : "") +
        `, in date order.\n\n` +
        `This CANNOT be undone from here. The push stops at the first failure; a re-run resumes.` +
        (companyOverrides.length > 0
          ? `\n\n${companyOverrides.length} holdings override(s) apply; their reasons are stored on the vouchers.`
          : "") +
        (c.unverifiedGroups + c.blockedGroups > 0
          ? `\n\n${c.unverifiedGroups + c.blockedGroups} group(s) are held back.`
          : ""),
      confirmLabel: c.rebookGroups > 0 ? `Push ${c.readyGroups} + re-book ${c.rebookGroups}` : `Push ${c.readyGroups}`,
      cancelLabel: "Cancel",
      danger: true,
    });
    if (!ok) return;

    setPushingCompany(c.company);
    setError(null);
    try {
      const res = await pushTradeVouchers(c.company, companyOverrides);
      setResults((r) => ({ ...r, [c.company]: res }));
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setPushingCompany(null);
    }
  };

  const companies = overview?.companies ?? [];

  return (
    <section class="push-view">
      <header class="push-head">
        <h2>Push trades to Tally</h2>
        <div class="push-tabs" role="tablist">
          <button
            ref={firstTab}
            role="tab"
            class={"push-tab" + (tab === "summary" ? " active" : "")}
            aria-selected={tab === "summary"}
            onClick={() => setTab("summary")}
          >
            Stock Summary
          </button>
          <button
            role="tab"
            class={"push-tab" + (tab === "preview" ? " active" : "")}
            aria-selected={tab === "preview"}
            onClick={() => setTab("preview")}
          >
            Voucher Preview
          </button>
        </div>
        {loading && overview && <span class="push-hint">Refreshing…</span>}
      </header>

      {error && <p class="push-error">{error}</p>}
      {overview?.warnings.map((w, i) => (
        <p class="push-error" key={i}>
          ⚠ {w}
        </p>
      ))}

      {loading && !overview && <p class="placeholder">Loading…</p>}

      {overview && companies.length > 0 && <PushSteps companies={companies} />}

      {overview && companies.length > 0 && (
        <HoldingsReportsPanel
          reports={overview.reports}
          targets={overview.targets}
          onChanged={() => load()}
          onError={setError}
        />
      )}

      {overview && companies.length === 0 && (
        <p class="push-empty">No trade groups pending a push. Import and review contract notes first.</p>
      )}

      {companies.map((c) => {
        const res = results[c.company];
        const created = res?.filter((r) => r.ok && !r.rebook).length ?? 0;
        const rebooked = res?.filter((r) => r.ok && r.rebook).length ?? 0;
        const failed = res?.filter((r) => !r.ok) ?? [];
        return (
          <div class="push-company" key={c.company}>
            <div class="push-company-head">
              <CompanyChip company={c.company} />
              <span class="push-badge ready">{c.readyGroups} ready</span>
              {c.rebookGroups > 0 && <span class="push-badge rebook">{c.rebookGroups} re-book</span>}
              {c.unverifiedGroups > 0 && (
                <span class="push-badge none" title="Renderable, but a holding they move isn't matched">
                  {c.unverifiedGroups} unverified
                </span>
              )}
              {c.blockedGroups > 0 && <span class="push-badge blocked">{c.blockedGroups} blocked</span>}
              {c.holdingsUnavailable && (
                <span class="push-badge none" title="Tally could not be read">
                  Tally offline
                </span>
              )}
              <span class="push-company-spacer" />
              <button
                class="primary"
                disabled={!c.readyToPush || pushingCompany !== null || loading}
                onClick={() => doPush(c)}
              >
                {pushingCompany === c.company
                  ? "Pushing…"
                  : c.rebookGroups > 0
                    ? `Confirm & push ${c.readyGroups} + re-book ${c.rebookGroups}`
                    : `Confirm & push ${c.readyGroups}`}
              </button>
            </div>

            {!c.holdingsUnavailable && (
              <p class="push-hint">
                FIFO replayed from {formatDate(c.replayFrom)}: Tally's batches as of that day, then every voucher on
                or after it — already-pushed ones too — in date order.
              </p>
            )}

            {(c.warnings.length > 0 || c.blockers.length > 0) && (
              <ul class="push-warnings">
                {c.warnings.map((b, i) => (
                  <li key={"w" + i}>⚠ {b}</li>
                ))}
                {c.blockers.map((b, i) => (
                  <li key={"b" + i}>⚠ {b}</li>
                ))}
              </ul>
            )}

            {c.godowns.length > 0 && (
              <div class="push-reports">
                <h3>Godowns checked</h3>
                {c.godowns.map((g) => (
                  <GodownCoverage
                    key={g.guid}
                    godown={g}
                    report={c.reports.find((r) => r.godownGuid === g.guid)}
                    stockItems={stockItems[c.company] ?? null}
                    stockItemsWarning={stockItemWarnings[c.company] ?? null}
                    loadStockItems={() => loadStockItems(c.company)}
                    onChanged={() => load()}
                    onError={setError}
                  />
                ))}
              </div>
            )}

            {tab === "summary" ? (
              <StockSummaryTable
                c={c}
                onOverride={(h) => addOverride(c, h)}
                onClearOverride={(h) => clearOverride(c, h)}
                onClass={setClass}
              />
            ) : (
              <div class="push-vouchers">
                {c.vouchers.map((v) => (
                  <VoucherPreviewCard key={`${v.groupId}-${v.capitalGains ? "cg" : "t"}`} v={v} />
                ))}
              </div>
            )}

            {res && (
              <div class="push-results">
                <h3>
                  Push {failed.length > 0 ? "stopped" : "complete"} — {created} created, {rebooked} re-booked
                  {failed.length > 0 ? `, ${failed.length} failed` : ""}.
                </h3>
                {failed.length > 0 && (
                  <ul class="push-fail-list">
                    {failed.map((f) => (
                      <li key={f.groupId}>
                        Group #{f.groupId}
                        {f.rebook ? " (re-book)" : ""}: {f.error ?? "failed"} — later vouchers were not pushed.
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            )}
          </div>
        );
      })}
    </section>
  );
}

/** The order of the work at a glance: reports → mismatches → push. */
function PushSteps({ companies }: { companies: TradeCompanyPush[] }) {
  const missing = companies.reduce((n, c) => n + c.godowns.filter((g) => !c.reports.some((r) => r.godownGuid === g.guid)).length, 0);
  const unverified = companies.reduce((n, c) => n + c.unverifiedGroups, 0);
  const ready = companies.reduce((n, c) => n + c.readyGroups + c.rebookGroups, 0);
  const steps = [
    {
      done: missing === 0,
      text: missing === 0 ? "Holdings reports uploaded" : `Upload holdings reports — ${missing} demat${missing === 1 ? "" : "s"} without one`,
    },
    {
      done: missing === 0 && unverified === 0,
      text: unverified === 0 ? "Holdings match the reports" : `Resolve mismatches — ${unverified} group${unverified === 1 ? "" : "s"} held back (Stock Summary)`,
    },
    { done: false, text: ready ? `Push — ${ready} group${ready === 1 ? "" : "s"} ready` : "Push — nothing ready yet" },
  ];
  const current = steps.findIndex((s) => !s.done);
  return (
    <ol class="push-steps">
      {steps.map((s, i) => (
        <li key={i} class={s.done ? "done" : i === current ? "current" : ""}>
          <span class="push-step-n">{s.done ? "✓" : i + 1}</span> {s.text}
        </li>
      ))}
    </ol>
  );
}
