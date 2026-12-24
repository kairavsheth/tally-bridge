import { HelpToggle } from "../../components/Menu";
import { useEffect, useRef, useState } from "preact/hooks";
import { Combobox, type ComboOption } from "../../components/Combobox";
import { loadMasterList, masterEmptyText } from "../../lib/masterLists";
import { useDialogs } from "../../components/dialogs";
import {
  createIpo,
  deleteTradeGroup,
  fetchCompanies,
  fetchGodowns,
  fetchLedgers,
  fetchStockItems,
  ipoDraft,
  listIpoAllotments,
  searchIpoSecurities,
} from "../../lib/ipc";
import type { IpoAllotmentRow, IpoDraft, ListedSecurity, TallyCompany } from "../../lib/types";
import { companyName } from "../../lib/companies";
import { filterByRoles, ROLE } from "../../lib/groupRoles";
import { formatRate, formatRupees } from "../trades/format";
import { fmtDate, parseCount, parseRupees, rateInput } from "./caFormat";

/** One allotment row being entered (inputs kept as typed). */
interface Draft {
  key: number;
  company: string;
  godownGuid: string;
  date: string;
  qty: string;
  price: string;
  ledgerGuid: string;
}

const today = () => new Date().toISOString().slice(0, 10);

let nextKey = 1;
const blankRow = (from?: Draft): Draft => ({
  key: nextKey++,
  company: "",
  godownGuid: "",
  date: from?.date ?? today(),
  qty: "",
  price: from?.price ?? "",
  ledgerGuid: "",
});

/** The stock-item choice meaning "create a new stock item". */
const NEW_ITEM = "__new__";

const secLabel = (s: ListedSecurity) =>
  [s.nse && `NSE:${s.nse}`, s.bse && `BSE:${s.bse}${s.bseCode ? ` (${s.bseCode})` : ""}`].filter(Boolean).join(" · ");

/**
 * Corporate Actions → IPO allotments (an FPO / OFS books the same way). Pick
 * the security from NSE's / BSE's own lists, then enter each company's
 * allotment (demat, date, shares, price, the ledger it was paid from). Each
 * company books to a stock item chosen once per company: an existing one
 * (pre-selected when Tally already has the share — by ticker, else name; a
 * pre-IPO off-market holding), or a new one created in Tally (pre-selected
 * when it has none — a new listing, a first FPO / OFS investment). One voucher
 * per allotment — Shares/ETF Dr into a "{date} IPO" batch,
 * the paid-from ledger Cr, like a rights issue — pushed from Push Trades to
 * Tally.
 */
export function IpoTab({ onBooked }: { onBooked: (msg: string) => void }) {
  const dialogs = useDialogs();
  const [security, setSecurity] = useState<ListedSecurity | null>(null);
  const [draft, setDraft] = useState<IpoDraft | null>(null);
  const [itemName, setItemName] = useState("");
  const [rows, setRows] = useState<Draft[]>([blankRow()]);
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [godowns, setGodowns] = useState<Record<string, ComboOption[]>>({});
  // Why a company's godown list came back empty (shown in the picker).
  const [godownWarnings, setGodownWarnings] = useState<Record<string, string | null>>({});
  const [ledgers, setLedgers] = useState<Record<string, ComboOption[]>>({});
  const [stockItems, setStockItems] = useState<Record<string, ComboOption[]>>({});
  /** Per company: the stock item the user picked (GUID or NEW_ITEM); absent =
   *  the pre-selection from the draft. */
  const [choices, setChoices] = useState<Record<string, string>>({});
  const [booked, setBooked] = useState<IpoAllotmentRow[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const reloadBooked = () => listIpoAllotments().then(setBooked).catch((e) => setError(String(e)));
  useEffect(() => {
    reloadBooked();
    fetchCompanies()
      .then((l) => setCompanies(l.companies))
      .catch((e) => setError(String(e)));
  }, []);

  const loadMasters = (company: string, refresh = false) => {
    if (!company || (!refresh && godowns[company])) return;
    loadMasterList(fetchGodowns(company, refresh)).then((l) => {
      setGodowns((m) => ({ ...m, [company]: l.items.map((g) => ({ value: g.guid, label: g.name })) }));
      setGodownWarnings((m) => ({ ...m, [company]: l.items.length ? null : l.warning }));
    });
    fetchLedgers(company, false, refresh)
      .then((l) =>
        setLedgers((m) => ({ ...m, [company]: l.ledgers.map((x) => ({ value: x.guid, label: x.name, hint: x.parent })) }))
      )
      .catch(() => {});
    fetchStockItems(company, refresh)
      .then((l) =>
        setStockItems((m) => ({
          ...m,
          [company]: filterByRoles(l.items, [ROLE.shares, ROLE.etf], l.activeRoles).map((x) => ({
            value: x.guid,
            label: x.name,
            hint: x.parent,
          })),
        }))
      )
      .catch(() => {});
  };

  // The stock-item plan + suggestions follow the security and the companies.
  const companyKey = [...new Set(rows.map((r) => r.company).filter(Boolean))].sort().join(",");
  useEffect(() => {
    if (!security) {
      setDraft(null);
      return;
    }
    ipoDraft(security, companyKey ? companyKey.split(",") : [])
      .then((d) => {
        setDraft(d);
        setItemName((n) => n || d.stockItemName);
      })
      .catch((e) => setError(String(e)));
  }, [security?.isin, companyKey]);

  const update = (key: number, patch: Partial<Draft>) =>
    setRows((rs) => rs.map((r) => (r.key === key ? { ...r, ...patch } : r)));

  const chooseSecurity = (s: ListedSecurity | null) => {
    setSecurity(s);
    setItemName(""); // re-derived from the new security's draft
    setChoices({}); // re-preselected from the new security's draft
    setError(null);
  };

  const plan = (company: string) => draft?.plans.find((p) => p.company === company);
  /** A company's stock-item choice: the user's, else the item Tally already
   *  has for the share, else "create new" ("" until the draft has loaded). */
  const choiceOf = (company: string) => {
    if (choices[company]) return choices[company];
    const p = plan(company);
    return p ? (p.existing?.guid ?? NEW_ITEM) : "";
  };
  const allotted = [...new Set(rows.map((r) => r.company).filter(Boolean))];
  const toCreate = allotted.filter((c) => choiceOf(c) === NEW_ITEM);
  const itemOptions = (company: string): ComboOption[] => {
    const list = stockItems[company] ?? [];
    const found = plan(company)?.existing;
    const extra = found && !list.some((o) => o.value === found.guid) ? [{ value: found.guid, label: found.name }] : [];
    return [
      { value: NEW_ITEM, label: `＋ Create new stock item “${itemName.trim() || draft?.stockItemName || ""}”` },
      ...extra,
      ...list,
    ];
  };

  const parsed = rows.map((r) => ({ r, qty: parseCount(r.qty), rate: parseRupees(r.price) }));
  const total = parsed.reduce((s, p) => s + (p.qty && p.rate ? Math.round((p.qty * p.rate) / 100) : 0), 0);
  const complete =
    !!security &&
    (toCreate.length === 0 || itemName.trim() !== "") &&
    allotted.every((c) => choiceOf(c) !== "") &&
    parsed.length > 0 &&
    parsed.every((p) => p.r.company && p.r.godownGuid && p.r.date && p.qty && p.rate && p.r.ledgerGuid);

  const book = async () => {
    if (!security || !complete) return;
    const created = toCreate.length
      ? `\n\nThe stock item “${itemName.trim()}” will be created in Tally in: ${toCreate.map(companyName).join(", ")}.`
      : "";
    const ok = await dialogs.confirm({
      title: `Book the ${security.nse ?? security.bse} IPO`,
      message: `${rows.length} allotment${rows.length === 1 ? "" : "s"}, ₹${formatRupees(total)} in all.${created}`,
      confirmLabel: "Book IPO",
    });
    if (!ok) return;
    setBusy(true);
    setError(null);
    try {
      const res = await createIpo({
        security,
        stockItemName: itemName.trim(),
        stockChoices: allotted.map((c) => ({
          company: c,
          stockItemGuid: choiceOf(c) === NEW_ITEM ? null : choiceOf(c),
        })),
        allotments: parsed.map((p) => ({
          company: p.r.company,
          godownGuid: p.r.godownGuid,
          allotmentDate: p.r.date,
          qty: p.qty!,
          rate: p.rate!,
          ledgerGuid: p.r.ledgerGuid,
        })),
      });
      const items = res.createdItems.length ? ` Stock item created — ${res.createdItems.join("; ")}.` : "";
      onBooked(`IPO booked: ${res.groups} voucher${res.groups === 1 ? "" : "s"} to push.${items}`);
      setSecurity(null);
      setItemName("");
      setChoices({});
      setRows([blankRow()]);
      reloadBooked();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (b: IpoAllotmentRow) => {
    const comment = await dialogs.prompt({
      title: "Delete this IPO allotment",
      message: `${b.symbol} · ${companyName(b.company)} · ${b.godown ?? ""} — ${b.qty} @ ₹${formatRate(b.rate)}. Why?`,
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

  const companyOptions: ComboOption[] = companies.map((c) => ({ value: c.guid, label: c.name }));

  return (
    <div class="ca-ipo">
      <p class="placeholder small">
        Pick the share, then enter each company's allotment (FPOs and OFSs too).{" "}
        <HelpToggle>
          The share comes from NSE's and BSE's lists (a newly listed company appears once it's in NSE's list or has
          traded on BSE). Each company books to one stock item: the one Tally already has for the share (by ticker,
          else name) is pre-selected — e.g. a pre-IPO off-market holding — else a new one is created in Tally with its
          NSE / BSE tickers; either can be changed. Each allotment books Shares / ETF Dr into a dated IPO batch
          against the ledger it was paid from, and is pushed from Trades › Push to Tally.
        </HelpToggle>
      </p>
      {error && <p class="error">{error}</p>}

      <div class="ca-inputs">
        <div class="ca-field ipo-security">
          <span>Security</span>
          <SecuritySearch value={security} onChange={chooseSecurity} />
        </div>
        {security && toCreate.length > 0 && (
          <label class="ca-field">
            <span>New stock item name</span>
            <input
              class="ca-input ipo-item-name"
              type="text"
              value={itemName}
              onInput={(e) => setItemName((e.target as HTMLInputElement).value)}
            />
          </label>
        )}
      </div>
      {security && (
        <p class="muted small">
          {security.name} · {secLabel(security)} · ISIN {security.isin}
          {security.sme && " · NSE Emerge (SME)"}
        </p>
      )}
      {draft && draft.existing.length > 0 && (
        <p class="warn-text small">
          Already booked for this ISIN:{" "}
          {draft.existing
            .map((b) => `${fmtDate(b.allotmentDate)} · ${companyName(b.company)} · ${b.godown ?? ""} (${b.qty})`)
            .join("; ")}
        </p>
      )}

      {security && (
        <>
          <table class="txn-table grid ca-holdings">
            <thead>
              <tr>
                <th>Company</th>
                <th>Demat (godown)</th>
                <th>Allotment date</th>
                <th class="num">Shares</th>
                <th class="num">Price (₹)</th>
                <th>Paid from (ledger)</th>
                <th>Stock item</th>
                <th class="num">Amount</th>
                <th></th>
              </tr>
            </thead>
            <tbody>
              {parsed.map(({ r, qty, rate }) => {
                const p = r.company ? plan(r.company) : undefined;
                const sugg = (draft?.ledgerSuggestions[r.company] ?? []).filter((s) => s.id !== r.ledgerGuid);
                return (
                  <tr key={r.key}>
                    <td>
                      <Combobox
                        options={companyOptions}
                        value={r.company}
                        placeholder="Company"
                        onChange={(v) => {
                          update(r.key, { company: v, godownGuid: "", ledgerGuid: "" });
                          loadMasters(v);
                        }}
                      />
                    </td>
                    <td>
                      <Combobox
                        options={godowns[r.company] ?? []}
                        value={r.godownGuid}
                        disabled={!r.company}
                        placeholder="Demat"
                        emptyText={masterEmptyText(
                          godowns[r.company]?.length ?? 0,
                          godownWarnings[r.company],
                          "No godowns cached — refresh (Ctrl+R)"
                        )}
                        onRefresh={() => loadMasters(r.company, true)}
                        onChange={(v) => update(r.key, { godownGuid: v })}
                      />
                    </td>
                    <td>
                      <input
                        class="ca-input"
                        type="date"
                        max={today()}
                        value={r.date}
                        onInput={(e) => update(r.key, { date: (e.target as HTMLInputElement).value })}
                      />
                    </td>
                    <td class="num">
                      <input
                        class={`ca-input ca-num-input${r.qty && !qty ? " invalid" : ""}`}
                        type="text"
                        inputMode="numeric"
                        value={r.qty}
                        placeholder="0"
                        onInput={(e) => update(r.key, { qty: (e.target as HTMLInputElement).value })}
                      />
                    </td>
                    <td class="num">
                      <input
                        class={`ca-input ca-num-input${r.price && !rate ? " invalid" : ""}`}
                        type="text"
                        inputMode="decimal"
                        value={r.price}
                        placeholder="₹"
                        onInput={(e) => update(r.key, { price: (e.target as HTMLInputElement).value })}
                        onBlur={() => rate && update(r.key, { price: rateInput(rate) })}
                      />
                    </td>
                    <td>
                      <Combobox
                        options={ledgers[r.company] ?? []}
                        value={r.ledgerGuid}
                        disabled={!r.company}
                        placeholder="Ledger"
                        onRefresh={() => loadMasters(r.company, true)}
                        onChange={(v) => update(r.key, { ledgerGuid: v })}
                      />
                      {sugg.length > 0 && (
                        <span class="chips">
                          {sugg.slice(0, 3).map((s) => (
                            <button
                              key={s.id}
                              type="button"
                              class="chip"
                              title={s.reason}
                              onClick={() => update(r.key, { ledgerGuid: s.id })}
                            >
                              {s.name}
                            </button>
                          ))}
                        </span>
                      )}
                    </td>
                    <td class="small">
                      {!p ? (
                        <span class="muted">—</span>
                      ) : (
                        <Combobox
                          options={itemOptions(r.company)}
                          value={choiceOf(r.company)}
                          placeholder="Stock item"
                          onRefresh={() => loadMasters(r.company, true)}
                          onChange={(v) => setChoices((m) => ({ ...m, [r.company]: v }))}
                        />
                      )}
                      {p?.existing && choiceOf(r.company) === p.existing.guid && (
                        <div class="muted small">already in Tally — {p.reason}</div>
                      )}
                      {p && choiceOf(r.company) === NEW_ITEM && (
                        <div class="muted small">created in Tally on booking</div>
                      )}
                    </td>
                    <td class="num">{qty && rate ? `₹${formatRupees(Math.round((qty * rate) / 100))}` : "—"}</td>
                    <td>
                      {rows.length > 1 && (
                        <button
                          type="button"
                          class="link-btn"
                          title="Remove this allotment"
                          onClick={() => setRows((rs) => rs.filter((x) => x.key !== r.key))}
                        >
                          ✕
                        </button>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
          <div class="btn-row">
            <button type="button" onClick={() => setRows((rs) => [...rs, blankRow(rs[rs.length - 1])])}>
              ＋ Add allotment
            </button>
            <span class="footer-spacer" />
            <span class="muted">Total ₹{formatRupees(total)}</span>
            <button class="primary" type="button" disabled={!complete || busy} onClick={book}>
              {busy ? "Booking…" : "Book IPO"}
            </button>
          </div>
        </>
      )}

      <h3 class="ipo-booked-title">Booked IPO allotments</h3>
      {booked === null ? (
        <p class="placeholder small">Loading…</p>
      ) : booked.length === 0 ? (
        <p class="placeholder small">None yet.</p>
      ) : (
        <table class="txn-table grid">
          <thead>
            <tr>
              <th>Allotted</th>
              <th>Security</th>
              <th>Company</th>
              <th>Demat</th>
              <th>Stock item</th>
              <th class="num">Shares</th>
              <th class="num">Price</th>
              <th class="num">Amount</th>
              <th>Paid from</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {booked.map((b) => (
              <tr key={b.groupId}>
                <td>{fmtDate(b.allotmentDate)}</td>
                <td>
                  {b.symbol}
                  <div class="muted small">{b.securityName}</div>
                </td>
                <td>{companyName(b.company)}</td>
                <td>{b.godown}</td>
                <td>{b.stockItem}</td>
                <td class="num">{b.qty}</td>
                <td class="num">₹{formatRate(b.rate)}</td>
                <td class="num">₹{formatRupees(b.amount)}</td>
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

/**
 * Typeahead over NSE's / BSE's security lists, searched on the backend
 * (thousands of listings stay out of the webview). Same keys as `Combobox`:
 * ↓/↑ highlight, Enter/Tab commit, Esc close. Autofocuses (the tab's first
 * control).
 */
function SecuritySearch({
  value,
  onChange,
}: {
  value: ListedSecurity | null;
  onChange: (s: ListedSecurity | null) => void;
}) {
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<ListedSecurity[]>([]);
  const [open, setOpen] = useState(false);
  const [hi, setHi] = useState(-1);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const seq = useRef(0);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  useEffect(() => {
    const q = query.trim();
    if (!open || !q) {
      setResults([]);
      return;
    }
    const n = ++seq.current;
    const t = setTimeout(() => {
      setLoading(true);
      searchIpoSecurities(q)
        .then((r) => {
          if (n !== seq.current) return; // a newer query is in flight
          setResults(r);
          setHi(r.length ? 0 : -1);
          setError(null);
        })
        .catch((e) => n === seq.current && setError(String(e)))
        .finally(() => n === seq.current && setLoading(false));
    }, 200);
    return () => clearTimeout(t);
  }, [query, open]);

  const choose = (s: ListedSecurity) => {
    onChange(s);
    setOpen(false);
    setQuery("");
    inputRef.current?.blur();
  };

  const onKey = (e: KeyboardEvent) => {
    if (e.key === "Tab") {
      if (open && hi >= 0 && results[hi]) onChange(results[hi]);
      setOpen(false);
      return;
    }
    if (!open) return;
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setHi((h) => Math.min(results.length - 1, h + 1));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setHi((h) => Math.max(0, h - 1));
    } else if (e.key === "Enter") {
      e.preventDefault();
      if (hi >= 0 && results[hi]) choose(results[hi]);
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      setOpen(false);
    }
  };

  const shown = value ? `${value.nse ?? value.bse} — ${value.name}` : "";
  return (
    <div class="combobox ipo-search">
      <input
        ref={inputRef}
        class="combobox-input"
        type="text"
        autocomplete="off"
        spellcheck={false}
        placeholder="Type a ticker, BSE code, ISIN or company name"
        value={open ? query : shown}
        onFocus={(e) => {
          setOpen(true);
          setQuery("");
          (e.target as HTMLInputElement).select();
        }}
        onBlur={() => setOpen(false)}
        onInput={(e) => setQuery((e.target as HTMLInputElement).value)}
        onKeyDown={onKey}
      />
      {open && query.trim() && (
        <ul class="combobox-list ipo-search-list" role="listbox">
          {loading && results.length === 0 && <li class="combobox-empty">Searching…</li>}
          {error && <li class="combobox-empty">{error}</li>}
          {!loading && !error && results.length === 0 && <li class="combobox-empty">No listed security matches</li>}
          {results.map((s, i) => (
            <li
              key={s.isin}
              role="option"
              aria-selected={value?.isin === s.isin}
              class={`combobox-option${i === hi ? " hi" : ""}`}
              onMouseDown={(e) => {
                e.preventDefault();
                choose(s);
              }}
              onMouseEnter={() => setHi(i)}
            >
              <span class="combobox-label">
                <strong>{s.nse ?? s.bse}</strong> {s.name}
              </span>
              <span class="combobox-hint">
                {secLabel(s)} · {s.isin}
                {s.sme ? " · SME" : ""}
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
