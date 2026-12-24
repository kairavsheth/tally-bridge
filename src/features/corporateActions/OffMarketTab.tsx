import { HelpToggle } from "../../components/Menu";
import { useEffect, useRef, useState } from "preact/hooks";
import { Combobox, type ComboOption } from "../../components/Combobox";
import { loadMasterList, masterEmptyText } from "../../lib/masterLists";
import { useDialogs } from "../../components/dialogs";
import {
  createGift,
  createOffMarketTrade,
  deleteTradeGroup,
  fetchCompanies,
  fetchGodowns,
  fetchLedgers,
  fetchStockItems,
  listOffMarketEntries,
  offMarketSuggestions,
} from "../../lib/ipc";
import type { CaSuggestion, OffMarketRow, OffMarketSuggestions, TallyCompany } from "../../lib/types";
import { companyName } from "../../lib/companies";
import { filterByRoles, ROLE } from "../../lib/groupRoles";
import { formatRupees } from "../trades/format";
import { fmtDate, parseCount, parseRupees, rateInput } from "./caFormat";

type Mode = "trade" | "giftOut" | "giftIn";

const MODES: { id: Mode; label: string }[] = [
  { id: "trade", label: "Off-market trade" },
  { id: "giftOut", label: "Gift given" },
  { id: "giftIn", label: "Gift received" },
];

/** Charge kinds an off-market transfer usually carries first. */
const CHARGE_KINDS: { kind: string; label: string }[] = [
  { kind: "stampDuty", label: "Stamp duty" },
  { kind: "demat", label: "Demat / DP charges" },
  { kind: "brokerage", label: "Brokerage" },
  { kind: "stt", label: "STT" },
  { kind: "gstIgst", label: "IGST" },
  { kind: "gstCgst", label: "CGST" },
  { kind: "gstSgst", label: "SGST" },
  { kind: "other", label: "Other" },
];

const today = () => new Date().toISOString().slice(0, 10);

let nextKey = 1;
interface LineDraft {
  key: number;
  stockItemGuid: string;
  action: "buy" | "sell";
  qty: string;
  price: string;
}
interface ChargeDraft {
  key: number;
  kind: string;
  name: string;
  amount: string;
  ledgerGuid: string;
}
interface LotDraft {
  key: number;
  acquired: string;
  label: string;
  qty: string;
  cost: string;
}
const blankLine = (from?: LineDraft): LineDraft => ({
  key: nextKey++,
  stockItemGuid: "",
  action: from?.action ?? "buy",
  qty: "",
  price: "",
});
const blankCharge = (): ChargeDraft => ({ key: nextKey++, kind: "stampDuty", name: "Stamp duty", amount: "", ledgerGuid: "" });
const blankLot = (): LotDraft => ({ key: nextKey++, acquired: "", label: "Pur", qty: "", cost: "" });

/** "1,250.50" → paise; blank → null; `zero` lets 0 through (a bonus lot's cost). */
function parsePaise(v: string, zero = false): number | null {
  const t = v.replace(/[,₹\s]/g, "");
  if (zero && t !== "" && Number(t) === 0) return 0;
  const r = parseRupees(v);
  return r == null ? null : Math.round(r / 100);
}

const KIND_LABEL: Record<OffMarketRow["kind"], string> = {
  offMarket: "Off-market trade",
  giftIn: "Gift received",
  giftOut: "Gift given",
};

/**
 * Corporate Actions → Off-market & gifts. Neither has a contract note, so
 * both are entered by hand and booked as trade groups pushed from Push Trades
 * to Tally:
 * - an **off-market trade** books exactly like a contract note — its buys /
 *   sells against the ledger it was paid from / received in, its charges (if
 *   any) to their expense ledgers, FIFO, and a capital-gains voucher on a sale;
 * - a **gift given** draws the shares out FIFO at cost against the gift
 *   ledger the user picks (no sale, no capital gain);
 * - a **gift received** takes in the donor's lots at the donor's cost into
 *   "{donor batch} {date} Gift" batches (the donor's acquisition date leads,
 *   so the holding period carries over), against the gift ledger.
 */
export function OffMarketTab({ onBooked }: { onBooked: (msg: string) => void }) {
  const dialogs = useDialogs();
  const [mode, setMode] = useState<Mode>("trade");
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [company, setCompany] = useState("");
  const [godownGuid, setGodownGuid] = useState("");
  const [date, setDate] = useState(today());
  const [counterparty, setCounterparty] = useState("");
  const [reference, setReference] = useState("");
  const [ledgerGuid, setLedgerGuid] = useState("");
  const [narration, setNarration] = useState("");
  const [lines, setLines] = useState<LineDraft[]>([blankLine()]);
  const [charges, setCharges] = useState<ChargeDraft[]>([]);
  const [stockItemGuid, setStockItemGuid] = useState("");
  const [giftQty, setGiftQty] = useState("");
  const [lots, setLots] = useState<LotDraft[]>([blankLot()]);
  const [godowns, setGodowns] = useState<ComboOption[]>([]);
  const [ledgers, setLedgers] = useState<ComboOption[]>([]);
  const [stockItems, setStockItems] = useState<ComboOption[]>([]);
  // Why the godown / stock-item list came back empty (shown in the picker).
  const [godownWarning, setGodownWarning] = useState<string | null>(null);
  const [itemWarning, setItemWarning] = useState<string | null>(null);
  const godownEmpty = masterEmptyText(godowns.length, godownWarning, "No godowns cached — refresh (Ctrl+R)");
  const itemEmpty = masterEmptyText(stockItems.length, itemWarning, "No stock items cached — refresh (Ctrl+R)");
  const [sugg, setSugg] = useState<OffMarketSuggestions | null>(null);
  const [booked, setBooked] = useState<OffMarketRow[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const firstRef = useRef<HTMLButtonElement>(null);

  const reloadBooked = () => listOffMarketEntries().then(setBooked).catch((e) => setError(String(e)));
  useEffect(() => {
    firstRef.current?.focus();
    reloadBooked();
    fetchCompanies()
      .then((l) => setCompanies(l.companies))
      .catch((e) => setError(String(e)));
  }, []);

  const loadMasters = (c: string, refresh = false) => {
    if (!c) return;
    loadMasterList(fetchGodowns(c, refresh)).then((l) => {
      setGodowns(l.items.map((g) => ({ value: g.guid, label: g.name })));
      setGodownWarning(l.items.length ? null : l.warning);
    });
    fetchLedgers(c, false, refresh)
      .then((l) => setLedgers(l.ledgers.map((x) => ({ value: x.guid, label: x.name, hint: x.parent }))))
      .catch(() => {});
    loadMasterList(fetchStockItems(c, refresh)).then((l) => {
      setStockItems(
        filterByRoles(l.items, [ROLE.shares, ROLE.etf], l.activeRoles).map((x) => ({
          value: x.guid,
          label: x.name,
          hint: x.parent,
        }))
      );
      setItemWarning(l.items.length ? null : l.warning);
    });
    if (!refresh) offMarketSuggestions(c).then(setSugg).catch(() => setSugg(null));
  };

  const chooseCompany = (c: string) => {
    setCompany(c);
    setGodownGuid("");
    setLedgerGuid("");
    setStockItemGuid("");
    setLines((ls) => ls.map((l) => ({ ...l, stockItemGuid: "" })));
    setCharges((cs) => cs.map((x) => ({ ...x, ledgerGuid: "" })));
    loadMasters(c);
  };

  const chooseMode = (m: Mode) => {
    setMode(m);
    setLedgerGuid(""); // a trade's party ledger isn't a gift ledger
    setError(null);
  };

  const parsedLines = lines.map((l) => ({ l, qty: parseCount(l.qty), rate: parseRupees(l.price) }));
  const parsedCharges = charges.map((c) => ({ c, amount: parsePaise(c.amount) }));
  const parsedLots = lots.map((l) => ({ l, qty: parseCount(l.qty), cost: parsePaise(l.cost, true) }));
  const lineValue = (qty: number | null, rate: number | null) => (qty && rate ? Math.round((qty * rate) / 100) : 0);
  const traded = parsedLines.reduce((s, p) => s + (p.l.action === "sell" ? 1 : -1) * lineValue(p.qty, p.rate), 0);
  const chargeTotal = parsedCharges.reduce((s, p) => s + (p.amount ?? 0), 0);
  const lotQty = parsedLots.reduce((s, p) => s + (p.qty ?? 0), 0);
  const lotCost = parsedLots.reduce((s, p) => s + (p.cost ?? 0), 0);

  const common = !!company && !!godownGuid && !!date && counterparty.trim() !== "" && !!ledgerGuid;
  const complete =
    common &&
    (mode === "trade"
      ? parsedLines.length > 0 &&
        parsedLines.every((p) => p.l.stockItemGuid && p.qty && p.rate) &&
        parsedCharges.every((p) => p.c.name.trim() && p.amount && p.c.ledgerGuid)
      : mode === "giftOut"
        ? !!stockItemGuid && !!parseCount(giftQty)
        : !!stockItemGuid &&
          parsedLots.length > 0 &&
          parsedLots.every((p) => p.l.acquired && p.l.acquired <= date && p.qty && p.cost != null));

  const reset = () => {
    setCounterparty("");
    setReference("");
    setNarration("");
    setLines([blankLine()]);
    setCharges([]);
    setStockItemGuid("");
    setGiftQty("");
    setLots([blankLot()]);
  };

  const itemLabel = (guid: string) => stockItems.find((o) => o.value === guid)?.label ?? "";

  const book = async () => {
    if (!complete) return;
    const what =
      mode === "trade"
        ? `${lines.length} share${lines.length === 1 ? "" : "s"} ${traded >= 0 ? "sold" : "bought"} — net ₹${formatRupees(Math.abs(traded))}${chargeTotal ? `, charges ₹${formatRupees(chargeTotal)}` : ""}`
        : mode === "giftOut"
          ? `${giftQty} ${itemLabel(stockItemGuid)} gifted to ${counterparty.trim()} — drawn FIFO at cost`
          : `${lotQty} ${itemLabel(stockItemGuid)} received from ${counterparty.trim()} at the donor's cost ₹${formatRupees(lotCost)}`;
    const ok = await dialogs.confirm({
      title: `Book this ${KIND_LABEL[mode === "trade" ? "offMarket" : mode].toLowerCase()}`,
      message: `${companyName(company)}: ${what}. It is pushed from Trades › Push to Tally.`,
      confirmLabel: "Book",
    });
    if (!ok) return;
    setBusy(true);
    setError(null);
    try {
      const base = {
        company,
        godownGuid,
        counterparty: counterparty.trim(),
        reference: reference.trim() || null,
        narration: narration.trim() || null,
      };
      if (mode === "trade") {
        await createOffMarketTrade({
          ...base,
          tradeDate: date,
          partyLedgerGuid: ledgerGuid,
          lines: parsedLines.map((p) => ({ stockItemGuid: p.l.stockItemGuid, action: p.l.action, qty: p.qty!, rate: p.rate! })),
          charges: parsedCharges.map((p) => ({ kind: p.c.kind, name: p.c.name.trim(), amount: p.amount!, ledgerGuid: p.c.ledgerGuid })),
        });
      } else {
        await createGift({
          ...base,
          direction: mode === "giftIn" ? "in" : "out",
          giftDate: date,
          stockItemGuid,
          ledgerGuid,
          qty: mode === "giftOut" ? parseCount(giftQty)! : 0,
          lots:
            mode === "giftIn"
              ? parsedLots.map((p) => ({ acquired: p.l.acquired, label: p.l.label.trim() || "Pur", qty: p.qty!, cost: p.cost! }))
              : [],
        });
      }
      onBooked(`${KIND_LABEL[mode === "trade" ? "offMarket" : mode]} booked — a voucher to push.`);
      reset();
      reloadBooked();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (b: OffMarketRow) => {
    const comment = await dialogs.prompt({
      title: `Delete this ${KIND_LABEL[b.kind].toLowerCase()}`,
      message: `${fmtDate(b.date)} · ${companyName(b.company)} · ${b.summary}. Why?`,
      placeholder: "e.g. wrong quantity",
      required: true,
    });
    if (!comment?.trim()) return;
    try {
      await deleteTradeGroup(b.groupId, comment.trim());
      reloadBooked();
    } catch (e) {
      setError(String(e));
    }
  };

  const chips = (list: CaSuggestion[] | undefined, current: string, pick: (id: string) => void) => {
    const shown = (list ?? []).filter((s) => s.id !== current).slice(0, 3);
    return shown.length > 0 ? (
      <span class="chips">
        {shown.map((s) => (
          <button key={s.id} type="button" class="chip" title={s.reason} onClick={() => pick(s.id)}>
            {s.name}
          </button>
        ))}
      </span>
    ) : null;
  };

  const companyOptions: ComboOption[] = companies.map((c) => ({ value: c.guid, label: c.name }));
  const ledgerLabel =
    mode === "trade" ? "Paid from / received in (ledger)" : mode === "giftOut" ? "Gift given — debit ledger" : "Gift received — credit ledger";
  const ledgerSugg = mode === "trade" ? sugg?.party : mode === "giftOut" ? sugg?.giftOut : sugg?.giftIn;
  const counterLabel = mode === "trade" ? "Bought from / sold to" : mode === "giftOut" ? "Gifted to" : "Received from (donor)";

  return (
    <div class="ca-ipo ca-offmarket">
      <p class="placeholder small">
        Shares that moved without a contract note: off-market trades and gifts.{" "}
        <HelpToggle>
        An <strong>off-market trade</strong> books like any other trade —
        Shares / ETF against the ledger it was paid from or received in, with its charges (if any), FIFO, and capital
        gains on a sale. A <strong>gift given</strong> takes the shares out FIFO at their cost against the gift ledger
        you choose; a <strong>gift received</strong> takes in the donor's lots at the donor's cost, each in a
        “donor batch · date Gift” batch so the donor's acquisition date (and holding period) carries over. Pushed from
        Trades › Push to Tally.
        </HelpToggle>
      </p>
      {error && <p class="error">{error}</p>}

      <div class="chips ca-filters" role="radiogroup">
        {MODES.map((m, i) => (
          <button
            key={m.id}
            ref={i === 0 ? firstRef : undefined}
            type="button"
            role="radio"
            aria-checked={mode === m.id}
            class={mode === m.id ? "chip chip-current" : "chip"}
            onClick={() => chooseMode(m.id)}
          >
            {m.label}
          </button>
        ))}
      </div>

      <div class="ca-inputs">
        <div class="ca-field">
          <span>Company</span>
          <Combobox options={companyOptions} value={company} placeholder="Company" onChange={chooseCompany} />
        </div>
        <div class="ca-field">
          <span>Demat (godown)</span>
          <Combobox
            options={godowns}
            value={godownGuid}
            disabled={!company}
            emptyText={godownEmpty}
            placeholder="Demat"
            onRefresh={() => loadMasters(company, true)}
            onChange={setGodownGuid}
          />
        </div>
        <label class="ca-field">
          <span>{mode === "trade" ? "Trade date" : "Gift date"}</span>
          <input class="ca-input" type="date" max={today()} value={date} onInput={(e) => setDate((e.target as HTMLInputElement).value)} />
        </label>
        <label class="ca-field">
          <span>{counterLabel}</span>
          <input
            class="ca-input"
            type="text"
            value={counterparty}
            placeholder="Name"
            onInput={(e) => setCounterparty((e.target as HTMLInputElement).value)}
          />
        </label>
        <label class="ca-field">
          <span>Reference (DIS / slip no.)</span>
          <input
            class="ca-input"
            type="text"
            value={reference}
            placeholder="optional"
            onInput={(e) => setReference((e.target as HTMLInputElement).value)}
          />
        </label>
      </div>
      <div class="ca-inputs">
        <div class="ca-field">
          <span>{ledgerLabel}</span>
          <Combobox
            options={ledgers}
            value={ledgerGuid}
            disabled={!company}
            placeholder="Ledger"
            onRefresh={() => loadMasters(company, true)}
            onChange={setLedgerGuid}
          />
          {chips(ledgerSugg, ledgerGuid, setLedgerGuid)}
        </div>
        {mode !== "trade" && (
          <div class="ca-field">
            <span>Stock item</span>
            <Combobox
              options={stockItems}
              value={stockItemGuid}
              disabled={!company}
              emptyText={itemEmpty}
              placeholder="Stock item"
              onRefresh={() => loadMasters(company, true)}
              onChange={setStockItemGuid}
            />
          </div>
        )}
        {mode === "giftOut" && (
          <label class="ca-field">
            <span>Shares gifted</span>
            <input
              class={`ca-input ca-num-input${giftQty && !parseCount(giftQty) ? " invalid" : ""}`}
              type="text"
              inputMode="numeric"
              value={giftQty}
              placeholder="0"
              onInput={(e) => setGiftQty((e.target as HTMLInputElement).value)}
            />
          </label>
        )}
        <label class="ca-field ca-offmarket-narration">
          <span>Narration</span>
          <input
            class="ca-input"
            type="text"
            value={narration}
            placeholder="blank = written for you (shares, counterparty, reference)"
            onInput={(e) => setNarration((e.target as HTMLInputElement).value)}
          />
        </label>
      </div>

      {mode === "trade" && (
        <>
          <table class="txn-table grid ca-holdings">
            <thead>
              <tr>
                <th>Stock item</th>
                <th>Buy / sell</th>
                <th class="num">Shares</th>
                <th class="num">Rate (₹)</th>
                <th class="num">Amount</th>
                <th></th>
              </tr>
            </thead>
            <tbody>
              {parsedLines.map(({ l, qty, rate }) => (
                <tr key={l.key}>
                  <td>
                    <Combobox
                      options={stockItems}
                      value={l.stockItemGuid}
                      disabled={!company}
                      emptyText={itemEmpty}
                      placeholder="Stock item"
                      onRefresh={() => loadMasters(company, true)}
                      onChange={(v) => setLines((ls) => ls.map((x) => (x.key === l.key ? { ...x, stockItemGuid: v } : x)))}
                    />
                  </td>
                  <td>
                    <select
                      class="ca-input"
                      value={l.action}
                      onChange={(e) =>
                        setLines((ls) =>
                          ls.map((x) => (x.key === l.key ? { ...x, action: (e.target as HTMLSelectElement).value as "buy" | "sell" } : x))
                        )
                      }
                    >
                      <option value="buy">Buy</option>
                      <option value="sell">Sell</option>
                    </select>
                  </td>
                  <td class="num">
                    <input
                      class={`ca-input ca-num-input${l.qty && !qty ? " invalid" : ""}`}
                      type="text"
                      inputMode="numeric"
                      value={l.qty}
                      placeholder="0"
                      onInput={(e) => setLines((ls) => ls.map((x) => (x.key === l.key ? { ...x, qty: (e.target as HTMLInputElement).value } : x)))}
                    />
                  </td>
                  <td class="num">
                    <input
                      class={`ca-input ca-num-input${l.price && !rate ? " invalid" : ""}`}
                      type="text"
                      inputMode="decimal"
                      value={l.price}
                      placeholder="₹"
                      onInput={(e) => setLines((ls) => ls.map((x) => (x.key === l.key ? { ...x, price: (e.target as HTMLInputElement).value } : x)))}
                      onBlur={() => rate && setLines((ls) => ls.map((x) => (x.key === l.key ? { ...x, price: rateInput(rate) } : x)))}
                    />
                  </td>
                  <td class="num">{qty && rate ? `₹${formatRupees(lineValue(qty, rate))}` : "—"}</td>
                  <td>
                    {lines.length > 1 && (
                      <button type="button" class="link-btn" title="Remove" onClick={() => setLines((ls) => ls.filter((x) => x.key !== l.key))}>
                        ✕
                      </button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          <div class="btn-row">
            <button type="button" onClick={() => setLines((ls) => [...ls, blankLine(ls[ls.length - 1])])}>
              ＋ Add share
            </button>
            <button type="button" onClick={() => setCharges((cs) => [...cs, blankCharge()])}>
              ＋ Add charge
            </button>
          </div>
          {charges.length > 0 && (
            <table class="txn-table grid ca-holdings">
              <thead>
                <tr>
                  <th>Charge</th>
                  <th>Description</th>
                  <th class="num">Amount (₹)</th>
                  <th>Expense ledger</th>
                  <th></th>
                </tr>
              </thead>
              <tbody>
                {parsedCharges.map(({ c, amount }) => {
                  const set = (patch: Partial<ChargeDraft>) =>
                    setCharges((cs) => cs.map((x) => (x.key === c.key ? { ...x, ...patch } : x)));
                  return (
                    <tr key={c.key}>
                      <td>
                        <select
                          class="ca-input"
                          value={c.kind}
                          onChange={(e) => {
                            const kind = (e.target as HTMLSelectElement).value;
                            const was = CHARGE_KINDS.find((k) => k.kind === c.kind)?.label;
                            // Keep a typed description; follow the kind otherwise.
                            set({ kind, ...(c.name === was ? { name: CHARGE_KINDS.find((k) => k.kind === kind)?.label ?? "" } : {}) });
                          }}
                        >
                          {CHARGE_KINDS.map((k) => (
                            <option key={k.kind} value={k.kind}>
                              {k.label}
                            </option>
                          ))}
                        </select>
                      </td>
                      <td>
                        <input class="ca-input" type="text" value={c.name} onInput={(e) => set({ name: (e.target as HTMLInputElement).value })} />
                      </td>
                      <td class="num">
                        <input
                          class={`ca-input ca-num-input${c.amount && !amount ? " invalid" : ""}`}
                          type="text"
                          inputMode="decimal"
                          value={c.amount}
                          placeholder="₹"
                          onInput={(e) => set({ amount: (e.target as HTMLInputElement).value })}
                        />
                      </td>
                      <td>
                        <Combobox
                          options={ledgers}
                          value={c.ledgerGuid}
                          disabled={!company}
                          placeholder="Ledger"
                          onRefresh={() => loadMasters(company, true)}
                          onChange={(v) => set({ ledgerGuid: v })}
                        />
                        {chips(sugg?.charges[c.kind], c.ledgerGuid, (id) => set({ ledgerGuid: id }))}
                      </td>
                      <td>
                        <button type="button" class="link-btn" title="Remove" onClick={() => setCharges((cs) => cs.filter((x) => x.key !== c.key))}>
                          ✕
                        </button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </>
      )}

      {mode === "giftIn" && (
        <>
          <p class="muted small">
            The donor's lots as they stand in the donor's books (batch-wise stock summary): when each was acquired, what
            it was (Pur / Bonus …), the shares and their cost (0 for bonus shares).
          </p>
          <table class="txn-table grid ca-holdings">
            <thead>
              <tr>
                <th>Acquired on</th>
                <th>Donor's batch</th>
                <th class="num">Shares</th>
                <th class="num">Cost (₹, whole lot)</th>
                <th>Batch here</th>
                <th></th>
              </tr>
            </thead>
            <tbody>
              {parsedLots.map(({ l, qty, cost }) => {
                const set = (patch: Partial<LotDraft>) => setLots((ls) => ls.map((x) => (x.key === l.key ? { ...x, ...patch } : x)));
                const ymd = (iso: string) => iso.replaceAll("-", "");
                return (
                  <tr key={l.key}>
                    <td>
                      <input
                        class={`ca-input${l.acquired && l.acquired > date ? " invalid" : ""}`}
                        type="date"
                        max={date}
                        value={l.acquired}
                        onInput={(e) => set({ acquired: (e.target as HTMLInputElement).value })}
                      />
                    </td>
                    <td>
                      <input
                        class="ca-input"
                        type="text"
                        list="offmarket-lot-kinds"
                        value={l.label}
                        onInput={(e) => set({ label: (e.target as HTMLInputElement).value })}
                      />
                    </td>
                    <td class="num">
                      <input
                        class={`ca-input ca-num-input${l.qty && !qty ? " invalid" : ""}`}
                        type="text"
                        inputMode="numeric"
                        value={l.qty}
                        placeholder="0"
                        onInput={(e) => set({ qty: (e.target as HTMLInputElement).value })}
                      />
                    </td>
                    <td class="num">
                      <input
                        class={`ca-input ca-num-input${l.cost && cost == null ? " invalid" : ""}`}
                        type="text"
                        inputMode="decimal"
                        value={l.cost}
                        placeholder="₹"
                        onInput={(e) => set({ cost: (e.target as HTMLInputElement).value })}
                      />
                    </td>
                    <td class="muted small">
                      {l.acquired && date ? `${ymd(l.acquired)} ${l.label.trim() || "Pur"} ${ymd(date)} Gift` : "—"}
                    </td>
                    <td>
                      {lots.length > 1 && (
                        <button type="button" class="link-btn" title="Remove" onClick={() => setLots((ls) => ls.filter((x) => x.key !== l.key))}>
                          ✕
                        </button>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
          <datalist id="offmarket-lot-kinds">
            {["Pur", "Bonus", "IPO", "Right Issue", "Gift"].map((k) => (
              <option key={k} value={k} />
            ))}
          </datalist>
          <div class="btn-row">
            <button type="button" onClick={() => setLots((ls) => [...ls, blankLot()])}>
              ＋ Add lot
            </button>
            <span class="footer-spacer" />
            <span class="muted">
              {lotQty} shares · cost ₹{formatRupees(lotCost)}
            </span>
          </div>
        </>
      )}

      <div class="btn-row">
        <span class="footer-spacer" />
        {mode === "trade" && (
          <span class="muted">
            {traded - chargeTotal >= 0 ? "Receivable" : "Payable"} ₹{formatRupees(Math.abs(traded - chargeTotal))}
          </span>
        )}
        <button class="primary" type="button" disabled={!complete || busy} onClick={book}>
          {busy ? "Booking…" : `Book ${KIND_LABEL[mode === "trade" ? "offMarket" : mode].toLowerCase()}`}
        </button>
      </div>

      <h3 class="ipo-booked-title">Booked off-market trades & gifts</h3>
      {booked === null ? (
        <p class="placeholder small">Loading…</p>
      ) : booked.length === 0 ? (
        <p class="placeholder small">None yet.</p>
      ) : (
        <table class="txn-table grid">
          <thead>
            <tr>
              <th>Date</th>
              <th>Kind</th>
              <th>Company</th>
              <th>Demat</th>
              <th>Shares</th>
              <th>With</th>
              <th class="num">Value</th>
              <th>Ledger</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {booked.map((b) => (
              <tr key={b.groupId}>
                <td>{fmtDate(b.date)}</td>
                <td>{KIND_LABEL[b.kind]}</td>
                <td>{companyName(b.company)}</td>
                <td>{b.godown}</td>
                <td>{b.summary}</td>
                <td>
                  {b.counterparty}
                  {b.reference && <div class="muted small">{b.reference}</div>}
                </td>
                <td class="num">
                  {b.amount == null ? <span class="muted">at FIFO cost</span> : `₹${formatRupees(b.amount)}`}
                  {b.charges !== 0 && <div class="muted small">charges ₹{formatRupees(b.charges)}</div>}
                </td>
                <td>{b.ledgerName}</td>
                <td>
                  {b.tallyVoucherId ? (
                    <span class="pill pill-new">pushed</span>
                  ) : (
                    <button type="button" class="link-btn" onClick={() => remove(b)}>
                      delete…
                    </button>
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
