import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { Combobox } from "../../components/Combobox";
import { useDialogs } from "../../components/dialogs";
import {
  deleteTradeGroup,
  fetchCompanies,
  fetchGodowns,
  fetchLedgers,
  fetchStockItems,
  listTradeGroups,
  restoreTradeGroup,
  saveTradeReview,
} from "../../lib/ipc";
import type { TallyLedger, TradeGroupRow, TradeReviewPatch } from "../../lib/types";
import {
  actionLabel,
  chargesTotal,
  formatRate,
  formatRupees,
  hasSell,
  isBonusGroup,
  isDemergerGroup,
  isRightIssueGroup,
  isSplitGroup,
  neededInventoryLedgers,
  tradeStatus,
} from "./format";
import { TradeQueryBar } from "./TradeQueryBar";
import {
  applyTradeFilter,
  tradeFilterContext,
  tradeWantsDeleted,
  type QueryItem,
} from "./tradeFilter";
import {
  loadRecentTrades,
  loadStarredTrades,
  recordRecentTrade,
  removeSavedTrade,
  toggleStarTrade,
  type SavedQuery,
} from "./tradeSavedQueries";

/** Draft edits for one expanded group (ledger fields keyed by GUID; stock
 *  items and the godown by name — voucher XML references those by name). */
interface Draft {
  company: string;
  brokerLedgerGuid: string;
  sharesLedgerGuid: string;
  etfLedgerGuid: string;
  capitalLedgerGuid: string;
  parentStockItem: string;
  /** Cost % moving to the demerged company, as typed (e.g. "13.51"). */
  demergerCostPct: string;
  /** Split ratio old:new, as typed (e.g. "1:5"). */
  splitRatio: string;
  /** Rights-issue subscription rate in rupees, as typed (e.g. "150"). */
  rightIssueRate: string;
  suspenseLedgerGuid: string;
  /** Capital-gains income ledgers (sell groups). */
  stcgLedgerGuid: string;
  ltcgLedgerGuid: string;
  godown: string;
  narration: string;
  stockItems: Record<number, string>; // line id -> stock item
  chargeLedgers: Record<number, string>; // charge id -> ledger guid
  chargeDeductible: Record<number, boolean>; // charge id -> deductible
  chargeSplit: Record<number, string>; // charge id -> split method
  // charge id -> (line id -> its share in rupees, as typed) for a custom split.
  chargeCustom: Record<number, Record<number, string>>;
}

function draftFrom(g: TradeGroupRow): Draft {
  return {
    company: g.company ?? "",
    brokerLedgerGuid: g.brokerLedgerGuid ?? "",
    sharesLedgerGuid: g.sharesLedgerGuid ?? "",
    etfLedgerGuid: g.etfLedgerGuid ?? "",
    capitalLedgerGuid: g.capitalLedgerGuid ?? "",
    parentStockItem: g.parentStockItem ?? "",
    demergerCostPct: g.demergerCostBps != null ? String(g.demergerCostBps / 100) : "",
    splitRatio:
      g.splitRatioFrom != null && g.splitRatioTo != null
        ? `${g.splitRatioFrom}:${g.splitRatioTo}`
        : "",
    rightIssueRate: g.rightIssueRate != null ? String(g.rightIssueRate / 10000) : "",
    suspenseLedgerGuid: g.suspenseLedgerGuid ?? "",
    stcgLedgerGuid: g.stcgLedgerGuid ?? "",
    ltcgLedgerGuid: g.ltcgLedgerGuid ?? "",
    godown: g.godown ?? "",
    narration: g.narration ?? "",
    stockItems: Object.fromEntries(g.trades.map((t) => [t.id, t.stockItem])),
    chargeLedgers: Object.fromEntries(g.charges.map((c) => [c.id, c.ledgerGuid ?? ""])),
    chargeDeductible: Object.fromEntries(g.charges.map((c) => [c.id, c.deductible])),
    chargeSplit: Object.fromEntries(g.charges.map((c) => [c.id, c.splitMethod])),
    chargeCustom: Object.fromEntries(
      g.charges.map((c) => {
        const parsed: Record<string, number> = c.splitCustom ? safeParse(c.splitCustom) : {};
        return [
          c.id,
          Object.fromEntries(
            g.trades.map((t) => [t.id, parsed[t.id] != null ? String(parsed[t.id] / 100) : ""])
          ),
        ];
      })
    ),
  };
}

/** Parse a JSON object of `{lineId: paise}`, tolerating a bad value. */
function safeParse(s: string): Record<string, number> {
  try {
    const v = JSON.parse(s);
    return v && typeof v === "object" ? v : {};
  } catch {
    return {};
  }
}

/** Parse a split ratio typed as "old:new" (or "old/new") into positive
 *  integers, or null when it isn't a valid pair. */
function parseRatio(s: string): { from: number; to: number } | null {
  const m = s.trim().match(/^(\d+)\s*[:/]\s*(\d+)$/);
  if (!m) return null;
  const from = parseInt(m[1], 10);
  const to = parseInt(m[2], 10);
  return from > 0 && to > 0 ? { from, to } : null;
}

/** A `Combobox` paired with a visible ↻ button, mirroring the banking Import
 *  screen's ledger/company pickers — every Tally-fed dropdown here refreshes the
 *  same way (the ↻ and Ctrl+R both call `onRefresh`, which forces a live
 *  re-fetch, not the 24h cache). */
function RefreshableCombobox(props: Parameters<typeof Combobox>[0] & { onRefresh: () => void }) {
  return (
    <div class="row-inline">
      <Combobox {...props} />
      <button
        type="button"
        tabIndex={-1}
        class="ghost"
        title="Refresh from Tally (Ctrl+R)"
        disabled={props.disabled}
        onClick={props.onRefresh}
      >
        ↻
      </button>
    </div>
  );
}

/** Options for a name-keyed picker (stock items / godowns): the fetched
 *  Tally names, plus the current value when Tally doesn't know it yet. */
function nameOptions(names: string[], current: string) {
  const opts = names.map((n) => ({ value: n, label: n }));
  if (current && !names.includes(current)) {
    opts.unshift({ value: current, label: current, hint: "not in Tally" } as {
      value: string;
      label: string;
      hint?: string;
    });
  }
  return opts;
}

export function TradeReviewView() {
  const dialogs = useDialogs();
  const [groups, setGroups] = useState<TradeGroupRow[]>([]);
  // The committed filter chips (Day Book-style query bar).
  const [items, setItems] = useState<QueryItem[]>([]);
  const [expanded, setExpanded] = useState<number | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [companies, setCompanies] = useState<string[]>([]);
  const [ledgers, setLedgers] = useState<Record<string, TallyLedger[]>>({});
  const [stockItems, setStockItems] = useState<Record<string, string[]>>({});
  const [godowns, setGodowns] = useState<Record<string, string[]>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  // Saved/recent/starred queries (persisted in settings).
  const [recent, setRecent] = useState<SavedQuery[]>([]);
  const [starred, setStarred] = useState<SavedQuery[]>([]);
  const itemsRef = useRef(items);
  itemsRef.current = items;
  const recordTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Load all groups (deleted included) — the filter hides deleted ones unless a
  // `status:deleted` chip asks for them, mirroring the Day Book.
  const load = async () => {
    try {
      setGroups(await listTradeGroups(true));
    } catch (e) {
      setError(String(e));
    }
  };
  /** The company list — cached, refreshed from Tally on demand (↻ / Ctrl+R),
   *  same as the banking Import screen. */
  const loadCompanies = async (refresh = false) => {
    try {
      const r = await fetchCompanies(refresh);
      setCompanies(r.companies.map((c) => c.name));
    } catch (e) {
      if (refresh) setError(String(e));
    }
  };
  useEffect(() => {
    load();
    loadCompanies(false);
    loadRecentTrades().then(setRecent).catch(() => {});
    loadStarredTrades().then(setStarred).catch(() => {});
    return () => {
      if (recordTimer.current) clearTimeout(recordTimer.current);
    };
  }, []);

  // Record the committed query as "recent" a few seconds after the filter box
  // loses focus (matches the Day Book), so passing filters aren't all saved.
  const clearRecordTimer = () => {
    if (recordTimer.current) clearTimeout(recordTimer.current);
    recordTimer.current = null;
  };
  const onFilterBlur = () => {
    clearRecordTimer();
    recordTimer.current = setTimeout(() => {
      if (itemsRef.current.length) recordRecentTrade(itemsRef.current).then(setRecent).catch(() => {});
    }, 5000);
  };

  /** Ledgers, stock items and godowns for a company (the editor needs all
   *  three); each list is fetched at most once unless refreshed. Failures on
   *  the newer masters degrade to empty pickers rather than blocking. */
  const loadMasters = async (company: string, refresh = false) => {
    if (!company) return;
    if (refresh || !ledgers[company]) {
      try {
        const r = await fetchLedgers(company, false, refresh);
        setLedgers((l) => ({ ...l, [company]: r.ledgers }));
      } catch (e) {
        setError(String(e));
      }
    }
    if (refresh || !stockItems[company]) {
      try {
        const r = await fetchStockItems(company, refresh);
        setStockItems((s) => ({ ...s, [company]: r.items.map((i) => i.name) }));
      } catch {
        setStockItems((s) => ({ ...s, [company]: s[company] ?? [] }));
      }
    }
    if (refresh || !godowns[company]) {
      try {
        const r = await fetchGodowns(company, refresh);
        setGodowns((g) => ({ ...g, [company]: r.items.map((i) => i.name) }));
      } catch {
        setGodowns((g) => ({ ...g, [company]: g[company] ?? [] }));
      }
    }
  };

  const visible = useMemo(() => applyTradeFilter(groups, items), [groups, items]);
  // Autocomplete draws from every group (including deleted, so `deleted`
  // filters still complete company/investor/broker names).
  const filterCtx = useMemo(() => tradeFilterContext(groups), [groups]);
  const deletedShown = tradeWantsDeleted(items);

  const toggle = (g: TradeGroupRow) => {
    setNotice(null);
    if (expanded === g.id) {
      setExpanded(null);
      setDraft(null);
      return;
    }
    setExpanded(g.id);
    setDraft(draftFrom(g));
    if (g.company) loadMasters(g.company);
  };

  const save = async (g: TradeGroupRow) => {
    if (!draft) return;
    setBusy(true);
    setError(null);
    try {
      const ls = ledgers[draft.company];
      // Resolve a guid to its display name; when the guid is unchanged and
      // the ledger cache for the company isn't loaded, keep the stored name.
      const named = (guid: string, prevGuid: string | null, prevName: string | null) =>
        ls?.find((l) => l.guid === guid)?.name ?? (guid === prevGuid ? prevName : null);
      const patch: TradeReviewPatch = {
        groupId: g.id,
        company: draft.company || null,
        brokerLedgerGuid: draft.brokerLedgerGuid || null,
        brokerLedgerName: draft.brokerLedgerGuid
          ? named(draft.brokerLedgerGuid, g.brokerLedgerGuid, g.brokerLedgerName)
          : null,
        sharesLedgerGuid: draft.sharesLedgerGuid || null,
        sharesLedgerName: draft.sharesLedgerGuid
          ? named(draft.sharesLedgerGuid, g.sharesLedgerGuid, g.sharesLedgerName)
          : null,
        etfLedgerGuid: draft.etfLedgerGuid || null,
        etfLedgerName: draft.etfLedgerGuid
          ? named(draft.etfLedgerGuid, g.etfLedgerGuid, g.etfLedgerName)
          : null,
        capitalLedgerGuid: draft.capitalLedgerGuid || null,
        capitalLedgerName: draft.capitalLedgerGuid
          ? named(draft.capitalLedgerGuid, g.capitalLedgerGuid, g.capitalLedgerName)
          : null,
        parentStockItem: draft.parentStockItem.trim() || null,
        demergerCostBps: draft.demergerCostPct.trim()
          ? Math.round(parseFloat(draft.demergerCostPct) * 100)
          : null,
        splitRatioFrom: parseRatio(draft.splitRatio)?.from ?? null,
        splitRatioTo: parseRatio(draft.splitRatio)?.to ?? null,
        rightIssueRate: draft.rightIssueRate.trim()
          ? Math.round(parseFloat(draft.rightIssueRate) * 10000)
          : null,
        suspenseLedgerGuid: draft.suspenseLedgerGuid || null,
        suspenseLedgerName: draft.suspenseLedgerGuid
          ? named(draft.suspenseLedgerGuid, g.suspenseLedgerGuid, g.suspenseLedgerName)
          : null,
        stcgLedgerGuid: draft.stcgLedgerGuid || null,
        stcgLedgerName: draft.stcgLedgerGuid
          ? named(draft.stcgLedgerGuid, g.stcgLedgerGuid, g.stcgLedgerName)
          : null,
        ltcgLedgerGuid: draft.ltcgLedgerGuid || null,
        ltcgLedgerName: draft.ltcgLedgerGuid
          ? named(draft.ltcgLedgerGuid, g.ltcgLedgerGuid, g.ltcgLedgerName)
          : null,
        godown: draft.godown.trim() || null,
        narration: draft.narration.trim() || null,
        charges: g.charges.map((c) => {
          const guid = draft.chargeLedgers[c.id] ?? "";
          const method = draft.chargeSplit[c.id] ?? c.splitMethod;
          // Serialize a custom split to JSON of `{lineId: paise}`; only the
          // custom method carries one.
          let splitCustom: string | null = null;
          if (method === "custom") {
            const entries = g.trades
              .map((t) => [t.id, draft.chargeCustom[c.id]?.[t.id] ?? ""] as const)
              .filter(([, v]) => v.trim() !== "")
              .map(([id, v]) => [id, Math.round(parseFloat(v) * 100)] as const);
            splitCustom = JSON.stringify(Object.fromEntries(entries));
          }
          return {
            id: c.id,
            ledgerGuid: guid || null,
            ledgerName: guid ? named(guid, c.ledgerGuid, c.ledgerName) : null,
            deductible: draft.chargeDeductible[c.id] ?? c.deductible,
            splitMethod: method as "evenly" | "proportional" | "custom",
            splitCustom,
          };
        }),
        lines: g.trades.map((t) => ({
          id: t.id,
          stockItem: (draft.stockItems[t.id] ?? t.stockItem).trim() || t.symbol,
        })),
      };
      const updated = await saveTradeReview(patch);
      setGroups((gs) => gs.map((x) => (x.id === updated.id ? updated : x)));
      setDraft(draftFrom(updated));
      setNotice("Saved.");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (g: TradeGroupRow) => {
    const reason = await dialogs.prompt({
      title: "Delete trade group",
      message: `Delete the ${g.trades.length}-trade group of ${g.tradeDate} (${g.investor})?`,
      placeholder: "Why is it being deleted…",
      required: true,
      danger: true,
      confirmLabel: "Delete",
    });
    if (reason === null) return;
    try {
      await deleteTradeGroup(g.id, reason);
      setExpanded(null);
      setDraft(null);
      await load();
    } catch (e) {
      setError(String(e));
    }
  };

  const restore = async (g: TradeGroupRow) => {
    try {
      await restoreTradeGroup(g.id);
      await load();
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <section class="import-screen">
      <h2 class="screen-title">Review Trades</h2>

      <TradeQueryBar
        items={items}
        onItemsChange={setItems}
        ctx={filterCtx}
        recent={recent}
        starred={starred}
        onApplySaved={setItems}
        onToggleStar={(it) => toggleStarTrade(it).then(setStarred).catch(() => {})}
        onRemoveSaved={(it) =>
          removeSavedTrade(it)
            .then(({ recent: r, starred: s }) => {
              setRecent(r);
              setStarred(s);
            })
            .catch(() => {})
        }
        onInputFocus={clearRecordTimer}
        onInputBlur={onFilterBlur}
      />

      {error && <p class="error">{error}</p>}

      <div class="grid-wrap">
        <table class="txn-table grid">
          <thead>
            <tr>
              <th>Date</th>
              <th>Investor</th>
              <th>Company</th>
              <th>Broker</th>
              <th>Trades</th>
              <th class="num">Amount</th>
              <th class="num">Charges</th>
              <th>Status</th>
            </tr>
          </thead>
          <tbody>
            {visible.length === 0 && (
              <tr>
                <td colSpan={8} class="placeholder">
                  {groups.length === 0 ? "No trade groups imported yet." : "Nothing matches the filter."}
                </td>
              </tr>
            )}
            {visible.map((g) => (
              <GroupRow
                key={g.id}
                g={g}
                expanded={expanded === g.id}
                draft={expanded === g.id ? draft : null}
                companies={companies}
                ledgers={ledgers[draft?.company ?? ""] ?? []}
                stockItems={stockItems[draft?.company ?? ""] ?? []}
                godowns={godowns[draft?.company ?? ""] ?? []}
                busy={busy}
                notice={notice}
                onToggle={() => toggle(g)}
                onDraft={(patch) => setDraft((d) => (d ? { ...d, ...patch } : d))}
                onCompany={(company) => {
                  setDraft((d) =>
                    d
                      ? {
                          ...d,
                          company,
                          brokerLedgerGuid: "",
                          sharesLedgerGuid: "",
                          etfLedgerGuid: "",
                          capitalLedgerGuid: "",
                          suspenseLedgerGuid: "",
                          stcgLedgerGuid: "",
                          ltcgLedgerGuid: "",
                          parentStockItem: "",
                          godown: "",
                          chargeLedgers: {},
                        }
                      : d
                  );
                  loadMasters(company);
                }}
                onRefreshLedgers={() => draft?.company && loadMasters(draft.company, true)}
                onRefreshCompanies={() => loadCompanies(true)}
                onSave={() => save(g)}
                onDelete={() => remove(g)}
                onRestore={() => restore(g)}
              />
            ))}
          </tbody>
        </table>
      </div>
      <div class="import-footer">
        <span class="hints">click a row to review · company → ledgers → stock items → Save</span>
        <span class="footer-spacer" />
        <span class="muted">
          {items.length ? `${visible.length} of ${groups.length} ` : `${visible.length} `}
          group{visible.length !== 1 ? "s" : ""}
          {!deletedShown && groups.some((g) => g.deleted) && " · deleted hidden"}
        </span>
      </div>
    </section>
  );
}

function StatusPill({ g }: { g: TradeGroupRow }) {
  switch (tradeStatus(g)) {
    case "deleted":
      return (
        <span class="pill pill-dup" title={g.deletedComment ?? ""}>
          deleted
        </span>
      );
    case "pushed":
      return <span class="pill pill-new">Voucher #{g.tallyVoucherId}</span>;
    case "pending":
      return (
        <span class="pill pill-soft" title="Corporate-action voucher review is pending">
          CA — pending
        </span>
      );
    case "ready":
      return <span class="pill pill-new">ready</span>;
    default:
      return <span class="pill pill-conflict">needs ledgers</span>;
  }
}

function GroupRow({
  g,
  expanded,
  draft,
  companies,
  ledgers,
  stockItems,
  godowns,
  busy,
  notice,
  onToggle,
  onDraft,
  onCompany,
  onRefreshLedgers,
  onRefreshCompanies,
  onSave,
  onDelete,
  onRestore,
}: {
  g: TradeGroupRow;
  expanded: boolean;
  draft: Draft | null;
  companies: string[];
  ledgers: TallyLedger[];
  stockItems: string[];
  godowns: string[];
  busy: boolean;
  notice: string | null;
  onToggle: () => void;
  onDraft: (patch: Partial<Draft>) => void;
  onCompany: (company: string) => void;
  onRefreshLedgers: () => void;
  onRefreshCompanies: () => void;
  onSave: () => void;
  onDelete: () => void;
  onRestore: () => void;
}) {
  const gross = g.trades.reduce((s, t) => s + (t.action === "sell" ? -t.amount : t.amount), 0);
  const symbols = [...new Set(g.trades.map((t) => t.symbol))].join(", ");
  const readOnly = g.deleted || !!g.tallyVoucherId;
  const need = neededInventoryLedgers(g);
  const bonus = isBonusGroup(g);
  const demerger = isDemergerGroup(g);
  const split = isSplitGroup(g);
  const rightIssue = isRightIssueGroup(g);
  // A plain sell books a separate capital-gains voucher (capital + STCG + LTCG
  // ledgers), and its charges carry the deductible/split controls.
  const sell = hasSell(g) && !bonus && !demerger && !split && !rightIssue;
  // A required slot still empty (only worth flagging on an editable group).
  const pending = (empty: boolean, required = true) =>
    !readOnly && required && empty ? " pending" : "";

  const companyOptions = companies.map((c) => ({ value: c, label: c }));
  const ledgerOptions = ledgers.map((l) => ({ value: l.guid, label: l.name }));

  return (
    <>
      <tr
        class={`trade-row${g.deleted ? " row-skip" : ""}${expanded ? " row-active" : ""}`}
        onClick={onToggle}
      >
        <td>{g.tradeDate}</td>
        <td>{g.investor || <span class="muted">—</span>}</td>
        <td>{g.company ?? <span class="muted">unmatched</span>}</td>
        <td>{g.broker || <span class="muted">—</span>}</td>
        <td class="particulars" title={g.contractNo ? `Contract ${g.contractNo}` : g.fileName}>
          {g.trades.length} × {symbols}
        </td>
        <td class={gross < 0 ? "num amount-cr" : "num amount-dr"}>{formatRupees(Math.abs(gross))}</td>
        <td class="num">{formatRupees(chargesTotal(g))}</td>
        <td>
          <StatusPill g={g} />
        </td>
      </tr>
      {expanded && draft && (
        <tr class="trade-detail-row">
          <td colSpan={8}>
            <div class="trade-detail">
              <div class="import-inputs">
                <div class={`field${pending(!draft.company)}`}>
                  <label>Company</label>
                  <RefreshableCombobox
                    options={companyOptions}
                    value={draft.company}
                    onChange={onCompany}
                    onRefresh={onRefreshCompanies}
                    placeholder="Type to filter companies…"
                    disabled={readOnly}
                    emptyText="No companies — refresh"
                    autoFocus={!readOnly}
                  />
                </div>
                {!bonus && !demerger && !split && !rightIssue && (
                  <div class={`field${pending(!draft.brokerLedgerGuid)}`}>
                    <label>Broker / demat ledger (pay-in/out obligation)</label>
                    <RefreshableCombobox
                      options={ledgerOptions}
                      value={draft.brokerLedgerGuid}
                      onChange={(v) => onDraft({ brokerLedgerGuid: v })}
                      onRefresh={onRefreshLedgers}
                      placeholder={draft.company ? "Type to filter ledgers…" : "Pick a company first"}
                      disabled={readOnly || !draft.company}
                      emptyText="No ledgers cached — refresh"
                    />
                  </div>
                )}
                <div class={`field${pending(!draft.sharesLedgerGuid, need.shares)}`}>
                  <label>
                    Shares ledger (inventory)
                    {need.shares && <span class="req"> · required</span>}
                  </label>
                  <RefreshableCombobox
                    options={ledgerOptions}
                    value={draft.sharesLedgerGuid}
                    onChange={(v) => onDraft({ sharesLedgerGuid: v })}
                    onRefresh={onRefreshLedgers}
                    placeholder={draft.company ? "Type to filter ledgers…" : "Pick a company first"}
                    disabled={readOnly || !draft.company}
                    emptyText="No ledgers cached — refresh"
                  />
                </div>
                <div class={`field${pending(!draft.etfLedgerGuid, need.etf)}`}>
                  <label>
                    ETF ledger (inventory)
                    {need.etf && <span class="req"> · required</span>}
                  </label>
                  <RefreshableCombobox
                    options={ledgerOptions}
                    value={draft.etfLedgerGuid}
                    onChange={(v) => onDraft({ etfLedgerGuid: v })}
                    onRefresh={onRefreshLedgers}
                    placeholder={draft.company ? "Type to filter ledgers…" : "Pick a company first"}
                    disabled={readOnly || !draft.company}
                    emptyText="No ledgers cached — refresh"
                  />
                </div>
                {(bonus || sell) && (
                  <div class={`field${pending(!draft.capitalLedgerGuid)}`}>
                    <label>
                      Capital ledger ({bonus ? "bonus balancing entry" : "capital-gains adjustment"})
                      <span class="req"> · required</span>
                    </label>
                    <RefreshableCombobox
                      options={ledgerOptions}
                      value={draft.capitalLedgerGuid}
                      onChange={(v) => onDraft({ capitalLedgerGuid: v })}
                      onRefresh={onRefreshLedgers}
                      placeholder={draft.company ? "Type to filter ledgers…" : "Pick a company first"}
                      disabled={readOnly || !draft.company}
                      emptyText="No ledgers cached — refresh"
                    />
                  </div>
                )}
                {sell && (
                  <>
                    <div class={`field${pending(!draft.stcgLedgerGuid)}`}>
                      <label>
                        Short-term capital-gains ledger
                        <span class="req"> · required</span>
                      </label>
                      <RefreshableCombobox
                        options={ledgerOptions}
                        value={draft.stcgLedgerGuid}
                        onChange={(v) => onDraft({ stcgLedgerGuid: v })}
                        onRefresh={onRefreshLedgers}
                        placeholder={draft.company ? "Type to filter ledgers…" : "Pick a company first"}
                        disabled={readOnly || !draft.company}
                        emptyText="No ledgers cached — refresh"
                      />
                    </div>
                    <div class={`field${pending(!draft.ltcgLedgerGuid)}`}>
                      <label>
                        Long-term capital-gains ledger
                        <span class="req"> · required</span>
                      </label>
                      <RefreshableCombobox
                        options={ledgerOptions}
                        value={draft.ltcgLedgerGuid}
                        onChange={(v) => onDraft({ ltcgLedgerGuid: v })}
                        onRefresh={onRefreshLedgers}
                        placeholder={draft.company ? "Type to filter ledgers…" : "Pick a company first"}
                        disabled={readOnly || !draft.company}
                        emptyText="No ledgers cached — refresh"
                      />
                    </div>
                  </>
                )}
                {demerger && (
                  <>
                    <div class={`field${pending(!draft.parentStockItem)}`}>
                      <label>
                        Parent stock item (being demerged)
                        <span class="req"> · required</span>
                      </label>
                      <RefreshableCombobox
                        options={nameOptions(stockItems, draft.parentStockItem)}
                        value={draft.parentStockItem}
                        onChange={(v) => onDraft({ parentStockItem: v })}
                        onRefresh={onRefreshLedgers}
                        placeholder={draft.company ? "Parent stock item in Tally…" : "Pick a company first"}
                        disabled={readOnly || !draft.company}
                        emptyText="No stock items cached — refresh"
                      />
                    </div>
                    <div class={`field${pending(!draft.demergerCostPct.trim())}`}>
                      <label>
                        Cost % to demerged company
                        <span class="req"> · required</span>
                      </label>
                      <input
                        type="number"
                        step="0.01"
                        min="0"
                        max="100"
                        value={draft.demergerCostPct}
                        placeholder="e.g. 13.51"
                        disabled={readOnly}
                        onInput={(e) => onDraft({ demergerCostPct: (e.target as HTMLInputElement).value })}
                      />
                    </div>
                  </>
                )}
                {split && (
                  <div class={`field${pending(!parseRatio(draft.splitRatio))}`}>
                    <label>
                      Split ratio (old : new)
                      <span class="req"> · required</span>
                    </label>
                    <input
                      type="text"
                      value={draft.splitRatio}
                      placeholder="e.g. 1:5 (or 5:1 for a reverse split)"
                      disabled={readOnly}
                      onInput={(e) => onDraft({ splitRatio: (e.target as HTMLInputElement).value })}
                    />
                  </div>
                )}
                {rightIssue && (
                  <>
                    <div class={`field${pending(!draft.rightIssueRate.trim())}`}>
                      <label>
                        Subscription rate (₹ per share)
                        <span class="req"> · required</span>
                      </label>
                      <input
                        type="number"
                        step="0.0001"
                        min="0"
                        value={draft.rightIssueRate}
                        placeholder="the price paid, not the market rate"
                        disabled={readOnly}
                        onInput={(e) => onDraft({ rightIssueRate: (e.target as HTMLInputElement).value })}
                      />
                    </div>
                    <div class={`field${pending(!draft.suspenseLedgerGuid)}`}>
                      <label>
                        Suspense ledger (credited)
                        <span class="req"> · required</span>
                      </label>
                      <RefreshableCombobox
                        options={ledgerOptions}
                        value={draft.suspenseLedgerGuid}
                        onChange={(v) => onDraft({ suspenseLedgerGuid: v })}
                        onRefresh={onRefreshLedgers}
                        placeholder={draft.company ? "Type to filter ledgers…" : "Pick a company first"}
                        disabled={readOnly || !draft.company}
                        emptyText="No ledgers cached — refresh"
                      />
                    </div>
                  </>
                )}
                <div class={`field${pending(!draft.godown, bonus || rightIssue)}`}>
                  <label>
                    Godown (broker / demat)
                    {(bonus || rightIssue) && <span class="req"> · required</span>}
                  </label>
                  <RefreshableCombobox
                    options={nameOptions(godowns, draft.godown)}
                    value={draft.godown}
                    onChange={(v) => onDraft({ godown: v })}
                    onRefresh={onRefreshLedgers}
                    placeholder={draft.company ? "Type to filter godowns…" : "Pick a company first"}
                    disabled={readOnly || !draft.company}
                    emptyText="No godowns cached — refresh"
                  />
                </div>
                <div class="field">
                  <label>Narration</label>
                  <input
                    type="text"
                    value={draft.narration}
                    placeholder={
                      g.contractNo ? `Contract No.${g.contractNo} Booked` : "voucher narration…"
                    }
                    disabled={readOnly}
                    onInput={(e) => onDraft({ narration: (e.target as HTMLInputElement).value })}
                  />
                </div>
              </div>

              <table class="txn-table trade-subtable">
                <thead>
                  <tr>
                    <th>Trade</th>
                    <th class="num">Qty</th>
                    <th class="num">Rate (WAP)</th>
                    <th class="num">Amount</th>
                    <th>Stock item in Tally</th>
                  </tr>
                </thead>
                <tbody>
                  {g.trades.map((t) => (
                    <tr key={t.id}>
                      <td>
                        {actionLabel(t)} {t.symbol}
                        {t.isin && <span class="muted"> {t.isin}</span>}
                      </td>
                      <td class="num">{t.quantity}</td>
                      <td class="num">{formatRate(t.rate)}</td>
                      <td class="num">{formatRupees(t.amount)}</td>
                      <td>
                        <RefreshableCombobox
                          options={nameOptions(stockItems, draft.stockItems[t.id] ?? t.stockItem)}
                          value={draft.stockItems[t.id] ?? t.stockItem}
                          onChange={(v) =>
                            onDraft({
                              stockItems: { ...draft.stockItems, [t.id]: v },
                            })
                          }
                          onRefresh={onRefreshLedgers}
                          placeholder="Stock item in Tally…"
                          disabled={readOnly}
                          emptyText="No stock items cached — refresh"
                        />
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>

              {g.charges.length > 0 && (
                <table class="txn-table trade-subtable">
                  <thead>
                    <tr>
                      <th>Charge</th>
                      <th class="num">Amount</th>
                      <th title="Deductible from capital gains (all but STT by default)">Deduct.</th>
                      {g.trades.length > 1 && <th>Split across scrips</th>}
                      <th>Expense ledger</th>
                    </tr>
                  </thead>
                  <tbody>
                    {g.charges.map((c) => {
                      const method = draft.chargeSplit[c.id] ?? c.splitMethod;
                      const deductible = draft.chargeDeductible[c.id] ?? c.deductible;
                      const multi = g.trades.length > 1;
                      return (
                        <>
                          <tr key={c.id} class={pending(!(draft.chargeLedgers[c.id] ?? "")).trim()}>
                            <td title={c.kind}>{c.name}</td>
                            <td class="num">{formatRupees(c.amount)}</td>
                            <td>
                              <input
                                type="checkbox"
                                checked={deductible}
                                disabled={readOnly}
                                title="Deductible from capital gains"
                                onChange={(e) =>
                                  onDraft({
                                    chargeDeductible: {
                                      ...draft.chargeDeductible,
                                      [c.id]: (e.target as HTMLInputElement).checked,
                                    },
                                  })
                                }
                              />
                            </td>
                            {multi && (
                              <td>
                                <select
                                  value={method}
                                  disabled={readOnly}
                                  onChange={(e) =>
                                    onDraft({
                                      chargeSplit: {
                                        ...draft.chargeSplit,
                                        [c.id]: (e.target as HTMLSelectElement).value,
                                      },
                                    })
                                  }
                                >
                                  <option value="evenly">Evenly</option>
                                  <option value="proportional">By value</option>
                                  <option value="custom">Custom…</option>
                                </select>
                              </td>
                            )}
                            <td>
                              <RefreshableCombobox
                                options={ledgerOptions}
                                value={draft.chargeLedgers[c.id] ?? ""}
                                onChange={(v) =>
                                  onDraft({
                                    chargeLedgers: { ...draft.chargeLedgers, [c.id]: v },
                                  })
                                }
                                onRefresh={onRefreshLedgers}
                                placeholder={
                                  draft.company ? "Expense ledger for this charge…" : "Pick a company first"
                                }
                                disabled={readOnly || !draft.company}
                                emptyText="No ledgers cached — refresh"
                              />
                            </td>
                          </tr>
                          {multi && method === "custom" && (
                            <tr class="trade-custom-split">
                              <td colSpan={5}>
                                <div class="custom-split">
                                  <span class="muted">Amount per scrip (₹, must sum to the charge):</span>
                                  {g.trades.map((t) => (
                                    <label key={t.id} class="custom-split-item">
                                      <span>{t.symbol}</span>
                                      <input
                                        type="number"
                                        step="0.01"
                                        value={draft.chargeCustom[c.id]?.[t.id] ?? ""}
                                        disabled={readOnly}
                                        onInput={(e) =>
                                          onDraft({
                                            chargeCustom: {
                                              ...draft.chargeCustom,
                                              [c.id]: {
                                                ...(draft.chargeCustom[c.id] ?? {}),
                                                [t.id]: (e.target as HTMLInputElement).value,
                                              },
                                            },
                                          })
                                        }
                                      />
                                    </label>
                                  ))}
                                </div>
                              </td>
                            </tr>
                          )}
                        </>
                      );
                    })}
                  </tbody>
                </table>
              )}

              <div class="trade-detail-foot">
                <span class="muted">
                  {g.sourceKind === "contractNote" ? "Contract note" : "Report"} · {g.fileName}
                  {g.demat && ` · ${g.demat}`}
                  {g.netObligation !== null && ` · net ${formatRupees(g.netObligation)}`}
                  {g.deletedComment && ` · deleted: ${g.deletedComment}`}
                </span>
                <span class="footer-spacer" />
                {notice && <span class="success inline">{notice}</span>}
                {g.deleted ? (
                  <button onClick={onRestore}>Restore</button>
                ) : readOnly ? null : (
                  <>
                    <button class="ghost" onClick={onDelete}>
                      Delete…
                    </button>
                    <button class="primary" disabled={busy} onClick={onSave}>
                      {busy ? "Saving…" : "Save"}
                    </button>
                  </>
                )}
              </div>
            </div>
          </td>
        </tr>
      )}
    </>
  );
}
