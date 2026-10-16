import { useEffect, useRef, useState } from "preact/hooks";
import { tradePushOverview, pushTradeVouchers } from "../../lib/ipc";
import type {
  TradeCompanyPush,
  TradePushSummary,
  TradeVoucherPreview,
  TradeVoucherResult,
  VoucherLine,
} from "../../lib/types";
import { useDialogs } from "../../components/dialogs";
import { companyHue } from "../classify/transactionType";
import { companyName } from "../../lib/companies";

type Tab = "summary" | "preview";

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

function formatDate(iso: string | null): string {
  if (!iso) return "—";
  const d = new Date(iso + "T00:00:00");
  if (isNaN(d.getTime())) return iso;
  return d.toLocaleDateString("en-IN", { day: "numeric", month: "short", year: "numeric" });
}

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
  return (
    <div class={"push-voucher" + (v.blocked ? " blocked" : "")}>
      <div class="push-voucher-head">
        <strong>{v.investor}</strong> · {formatDate(v.date)}
        {v.contractNo && <span class="acct-tail"> · {v.contractNo}</span>}
        {v.capitalGains && <span class="pill pill-soft"> capital gains</span>}
      </div>
      {v.blocked ? (
        <div class="push-blocked">⚠ {v.blockReason ?? "blocked"}</div>
      ) : (
        <>
          <div class="push-narr">{v.narration}</div>
          {v.lines.map((l, i) => (
            <VLine key={i} line={l} />
          ))}
        </>
      )}
    </div>
  );
}

function StockSummaryTable({ c }: { c: TradeCompanyPush }) {
  if (c.holdings.length === 0) {
    return <p class="push-empty">No holdings to project for this company.</p>;
  }
  return (
    <table class="push-table">
      <thead>
        <tr>
          <th>Stock item</th>
          <th>Godown</th>
          <th class="num">Tally qty</th>
          <th class="num">+ Buys</th>
          <th class="num">− Sells</th>
          <th class="num">Projected</th>
        </tr>
      </thead>
      <tbody>
        {c.holdings.map((h, i) => (
          <tr key={i}>
            <td>{h.stockItem}</td>
            <td>{h.godown}</td>
            <td class="num">{qty(h.tallyQty)}</td>
            <td class="num">{h.netBuy ? qty(h.netBuy) : "—"}</td>
            <td class="num">{h.netSell ? qty(h.netSell) : "—"}</td>
            <td class="num">
              <strong>{qty(h.projected)}</strong>
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

export function TradeVouchersView() {
  const dialogs = useDialogs();
  const firstTab = useRef<HTMLButtonElement>(null);

  const [tab, setTab] = useState<Tab>("summary");
  const [overview, setOverview] = useState<TradePushSummary | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pushingCompany, setPushingCompany] = useState<string | null>(null);
  const [results, setResults] = useState<Record<string, TradeVoucherResult[]>>({});

  const load = async () => {
    setLoading(true);
    setError(null);
    try {
      setOverview(await tradePushOverview());
    } catch (e) {
      setError(String(e));
      setOverview(null);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    firstTab.current?.focus();
    load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const doPush = async (c: TradeCompanyPush) => {
    const ok = await dialogs.confirm({
      title: `Create vouchers for ${companyName(c.company)}`,
      message:
        `This will create ${c.readyGroups} trade voucher(s) in Tally for ${companyName(c.company)}, ` +
        `in date order.\n\n` +
        `This step CANNOT be undone — once created, vouchers live in Tally. ` +
        `Already-pushed groups are skipped automatically.` +
        (c.blockedGroups > 0
          ? `\n\n${c.blockedGroups} blocked group(s) will be skipped.`
          : ""),
      confirmLabel: `Create ${c.readyGroups} voucher(s)`,
      cancelLabel: "Cancel",
      danger: true,
    });
    if (!ok) return;

    setPushingCompany(c.company);
    setError(null);
    try {
      const res = await pushTradeVouchers(c.company);
      setResults((r) => ({ ...r, [c.company]: res }));
      await load(); // pushed groups drop out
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
        <h2>Push Trades to Tally</h2>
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
      </header>

      {error && <p class="push-error">{error}</p>}
      {overview?.warnings.map((w, i) => (
        <p class="push-error" key={i}>
          ⚠ {w}
        </p>
      ))}

      {loading && !overview && <p class="placeholder">Loading…</p>}

      {overview && companies.length === 0 && (
        <p class="push-empty">No trade groups pending a push. Import and review contract notes first.</p>
      )}

      {companies.map((c) => {
        const res = results[c.company];
        const created = res?.filter((r) => r.ok).length ?? 0;
        const failed = res?.filter((r) => !r.ok) ?? [];
        return (
          <div class="push-company" key={c.company}>
            <div class="push-company-head">
              <CompanyChip company={c.company} />
              <span class="push-badge ready">{c.readyGroups} ready</span>
              {c.blockedGroups > 0 && (
                <span class="push-badge blocked">{c.blockedGroups} blocked</span>
              )}
              {c.holdingsUnavailable && (
                <span class="push-badge none" title="Tally holdings could not be fetched">
                  holdings offline
                </span>
              )}
              <span class="push-company-spacer" />
              <button
                class="push-btn"
                disabled={!c.readyToPush || pushingCompany !== null}
                onClick={() => doPush(c)}
              >
                {pushingCompany === c.company
                  ? "Pushing…"
                  : `Confirm & push ${c.readyGroups} voucher(s)`}
              </button>
            </div>

            {c.blockers.length > 0 && (
              <ul class="push-warnings">
                {c.blockers.map((b, i) => (
                  <li key={i}>⚠ {b}</li>
                ))}
              </ul>
            )}

            {tab === "summary" ? (
              <StockSummaryTable c={c} />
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
                  Push complete — {created} created
                  {failed.length > 0 ? `, ${failed.length} failed` : ""}.
                </h3>
                {failed.length > 0 && (
                  <ul class="push-fail-list">
                    {failed.map((f) => (
                      <li key={f.groupId}>
                        Group #{f.groupId}: {f.error ?? "failed"}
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
