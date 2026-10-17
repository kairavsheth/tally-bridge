// Classify Trades (Alt+C) — the auto-classification review screen.
//
// The assignment learner (backend `learn/`) fills each trade group's ledgers,
// godown and stock items when it is sure, and otherwise offers ranked
// suggestion chips. Three resizable columns: the groups to review (same query
// bar as Review Trades, plus `review:` terms), the selected group's data, and
// its original document (collapsible, can pop out into its own window).
//
// Review is per row: ✓ / Enter accepts the focused slot only (Shift+Enter or
// "Accept all" takes every remaining one), a chip click assigns that master,
// ↺ / U removes a reviewed mark (reversing what it taught). Every decision
// teaches the learner. Routine ledgers (Shares / ETF / STCG / LTCG / the
// ledger to capitalise deductible expenses) are set once per company in the
// collapsed "Routine ledgers" panel (or ★ on a row) and never queued again.
// Edit mode changes assignments only; Advanced edit — behind a critical
// warning and an audited reason — changes the parsed values and lines.
import type { ComponentChildren } from "preact";
import { useCallback, useEffect, useMemo, useRef, useState } from "preact/hooks";
import { Combobox, type ComboOption } from "../../components/Combobox";
import { CreateStockItemModal, type StockItemSeed } from "../../components/CreateStockItemModal";
import { useDialogs } from "../../components/dialogs";
import { Btn } from "../../components/Button";
import { Icon } from "../../components/Icon";
import { ReviewLayout } from "../../components/ReviewLayout";
import { SlotRow, slotAcceptable, slotPending } from "../../components/SlotReview";
import {
  classifyTradeGroups,
  deleteTradeGroup,
  fetchCompanies,
  fetchGodowns,
  fetchLedgers,
  fetchStockItems,
  listTradeGroups,
  recordTradeDecisions,
  restoreTradeGroup,
  saveTradeAdvancedEdit,
  setTradeChargeDeductible,
  setTradeDeductibleDefault,
  setTradeNarration,
  setTradeRoutineLedger,
  tradeDeductibleDefaults,
  tradeReviewItems,
  tradeRoutineLedgers,
  unreviewTradeSlots,
} from "../../lib/ipc";
import { filterByRoles } from "../../lib/groupRoles";
import type {
  AdvancedLine,
  DeductibleDefault,
  ReviewSlot,
  RoutineLedger,
  SlotDecision,
  TallyCompany,
  TallyLedger,
  TallyMasterRef,
  TradeGroupRow,
  TradeReviewItem,
} from "../../lib/types";
import {
  actionLabel,
  chargesTotal,
  formatRate,
  formatRupees,
  STATUS_LABEL,
  STATUS_PILL,
  tradeStatus,
} from "./format";
import { TradeQueryBar } from "./TradeQueryBar";
import { TradeSourcePanel } from "./TradeSourcePanel";
import { popOutSource } from "./SourceWindow";
import { applyTradeFilter, tradeFilterContext, type QueryItem } from "./tradeFilter";
import {
  loadRecentTrades,
  loadStarredTrades,
  recordRecentTrade,
  removeSavedTrade,
  toggleStarTrade,
  type SavedQuery,
} from "./tradeSavedQueries";
import { companyName } from "../../lib/companies";

type Mode = "view" | "edit" | "advanced";

/** Learner fields that can be set once per company (mirrors the backend's
 *  `ROUTINE_FIELDS`). */
const ROUTINE_FIELDS = new Set([
  "sharesLedger",
  "etfLedger",
  "stcgLedger",
  "ltcgLedger",
  "deductibleCapLedger",
  "dividendLedger",
]);

interface Masters {
  ledgers: TallyLedger[];
  stockItems: TallyMasterRef[];
  godowns: TallyMasterRef[];
  /** Group roles that filter each list (Settings → Tally groups). */
  ledgerRoles: string[];
  stockRoles: string[];
}

/** The query the screen opens with: just what still needs a human. */
const DEFAULT_ITEMS: QueryItem[] = [
  { field: "status", op: "eq", key: null, value: "toAssign", negate: false },
  { field: "status", op: "eq", key: null, value: "toReview", negate: false },
];

/** Charge expense-ledger slots review last, in their own collapsed list. */
const isExpense = (s: ReviewSlot) => s.field === "chargeLedger";

const CHARGE_KINDS = [
  "brokerage",
  "stt",
  "stampDuty",
  "gstIgst",
  "gstCgst",
  "gstSgst",
  "gstUtgst",
  "exchangeTxn",
  "sebi",
  "ipft",
  "clearing",
  "demat",
  "other",
];

// --- Advanced-edit draft (numbers kept as typed) ----------------------------

interface AdvLineDraft {
  id: number | null;
  isin: string;
  symbol: string;
  securityName: string;
  action: AdvancedLine["action"];
  corporateAction: string;
  quantity: string;
  rate: string; // rupees
  amount: string; // rupees
  exchange: string;
  /** The assigned stock item (GUID) — kept as-is; reassign via the slots. */
  stockItemGuid: string | null;
  stockItem: string;
}

interface AdvChargeDraft {
  id: number | null;
  kind: string;
  name: string;
  amount: string; // rupees, signed
}

interface AdvDraft {
  tradeDate: string;
  investor: string;
  demat: string;
  contractNo: string;
  netObligation: string; // rupees, signed
  lines: AdvLineDraft[];
  charges: AdvChargeDraft[];
}

function advFrom(g: TradeGroupRow): AdvDraft {
  return {
    tradeDate: g.tradeDate,
    investor: g.investor,
    demat: g.demat ?? "",
    contractNo: g.contractNo ?? "",
    netObligation: g.netObligation != null ? String(g.netObligation / 100) : "",
    lines: g.trades.map((t) => ({
      id: t.id,
      isin: t.isin ?? "",
      symbol: t.symbol,
      securityName: t.securityName ?? "",
      action: t.action as AdvancedLine["action"],
      corporateAction: t.corporateAction ?? "",
      quantity: String(t.quantity),
      rate: String(t.rate / 10000),
      amount: String(t.amount / 100),
      exchange: t.exchange ?? "",
      stockItemGuid: t.stockItemGuid,
      stockItem: t.stockItem,
    })),
    charges: g.charges.map((c) => ({
      id: c.id,
      kind: c.kind,
      name: c.name,
      amount: String(c.amount / 100),
    })),
  };
}

/** Parse a typed number; `null` when blank or invalid. */
function num(s: string): number | null {
  if (!s.trim()) return null;
  const n = Number(s.replace(/,/g, ""));
  return Number.isFinite(n) ? n : null;
}

/** `initialItems` overrides the opening query (Import Trades opens this
 *  screen filtered to the files it just imported). */
export function TradeClassifyView({ initialItems }: { initialItems?: QueryItem[] } = {}) {
  const dialogs = useDialogs();
  const [groups, setGroups] = useState<TradeGroupRow[]>([]);
  const [review, setReview] = useState<Record<number, TradeReviewItem>>({});
  const [learned, setLearned] = useState(0);
  const [items, setItems] = useState<QueryItem[]>(initialItems ?? DEFAULT_ITEMS);
  const [selected, setSelected] = useState<number | null>(null);
  const [mode, setMode] = useState<Mode>("view");
  const [draft, setDraft] = useState<Record<string, string>>({});
  const [adv, setAdv] = useState<AdvDraft | null>(null);
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [masters, setMasters] = useState<Record<string, Masters>>({});
  // The focused slot (Enter / ✓ / U / 1–9 act on it).
  const [focus, setFocus] = useState<string | null>(null);
  // The collapsed "Expense ledgers" list of the selected group.
  const [expensesOpen, setExpensesOpen] = useState(false);
  // Where real DOM focus should land after the next group change.
  const pendingDomFocus = useRef<"slot" | "list" | null>(null);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [recent, setRecent] = useState<SavedQuery[]>([]);
  const [starred, setStarred] = useState<SavedQuery[]>([]);
  const itemsRef = useRef(items);
  itemsRef.current = items;
  const recordTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const rootRef = useRef<HTMLElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  const applyReview = (list: TradeReviewItem[], learnedDecisions: number) => {
    setReview((r) => ({ ...r, ...Object.fromEntries(list.map((i) => [i.groupId, i])) }));
    setLearned(learnedDecisions);
  };

  /** Classify anything new, then load groups + verdicts. */
  const reload = async (classify: boolean) => {
    setLoading(true);
    try {
      if (classify) await classifyTradeGroups(null, false);
      const [gs, r] = await Promise.all([listTradeGroups(true), tradeReviewItems(null)]);
      setGroups(gs);
      setReview(Object.fromEntries(r.items.map((i) => [i.groupId, i])));
      setLearned(r.learnedDecisions);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  };

  /** Re-read one group after a decision (groups are few; the list is cheap). */
  const refreshOne = async (id: number) => {
    const [gs, r] = await Promise.all([listTradeGroups(true), tradeReviewItems([id])]);
    setGroups(gs);
    applyReview(r.items, r.learnedDecisions);
  };

  useEffect(() => {
    reload(true);
    fetchCompanies(false)
      .then((r) => setCompanies(r.companies))
      .catch(() => {});
    loadRecentTrades().then(setRecent).catch(() => {});
    loadStarredTrades().then(setStarred).catch(() => {});
    rootRef.current?.focus();
    return () => {
      if (recordTimer.current) clearTimeout(recordTimer.current);
    };
  }, []);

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

  const statusOf = useCallback((g: TradeGroupRow) => tradeStatus(g, review[g.id]), [review]);
  const visible = useMemo(() => applyTradeFilter(groups, items, statusOf), [groups, items, statusOf]);
  const filterCtx = useMemo(() => tradeFilterContext(groups), [groups]);

  const g = groups.find((x) => x.id === selected) ?? null;
  const item = selected != null ? review[selected] : undefined;
  const locked = !g || g.deleted || !!g.tallyVoucherId;
  // Routine slots aren't reviewed row by row (edit mode still shows them).
  const rowSlots = item ? (mode === "view" ? item.slots.filter((s) => s.state !== "routine") : item.slots) : [];
  // Expense ledgers move to the end, in their own collapsed list.
  const mainSlots = rowSlots.filter((s) => !isExpense(s));
  const expenseSlots = rowSlots.filter(isExpense);
  const ordered = [...mainSlots, ...expenseSlots];
  const showExpenses = expensesOpen || mode === "edit";
  // Rows reachable with ↑/↓ (collapsed expenses are skipped).
  const navSlots = showExpenses ? ordered : mainSlots;

  /** Move real DOM focus to a slot row (after it has rendered). The visual
   *  highlight follows real focus, so it never lingers once focus leaves. */
  const domFocusSlot = (slot: string) =>
    requestAnimationFrame(() =>
      requestAnimationFrame(() =>
        rootRef.current?.querySelector<HTMLElement>(`[data-slot="${CSS.escape(slot)}"]`)?.focus()
      )
    );
  const domFocusGroup = (id: number) =>
    requestAnimationFrame(() =>
      listRef.current?.querySelector<HTMLElement>(`[data-group="${id}"]`)?.focus()
    );

  /** Make a slot the row's tab stop (opening the expense list when it's an
   *  expense row); `dom` also moves keyboard focus there. */
  const focusSlot = (slot: string | null, dom = false) => {
    if (slot && expenseSlots.some((s) => s.slot === slot)) setExpensesOpen(true);
    setFocus(slot);
    if (slot && dom) domFocusSlot(slot);
  };

  // A new group starts with its expense list collapsed.
  useEffect(() => setExpensesOpen(false), [selected]);

  // Focus the first slot still wanting a decision when the group changes.
  useEffect(() => {
    if (!item) return setFocus(null);
    if (focus && ordered.some((s) => s.slot === focus)) return;
    const first = mainSlots.find(slotPending) ?? expenseSlots.find(slotPending);
    const target = (first ?? mainSlots[0] ?? expenseSlots[0])?.slot ?? null;
    const want = pendingDomFocus.current;
    pendingDomFocus.current = null;
    focusSlot(target, want === "slot");
    if (want === "list" && selected != null) domFocusGroup(selected);
  }, [selected, item]);

  // Keep a selection while browsing (never yank it away mid-edit).
  useEffect(() => {
    if (mode !== "view") return;
    if (selected == null || !visible.some((x) => x.id === selected)) {
      setSelected(visible[0]?.id ?? null);
    }
  }, [visible, mode]);

  useEffect(() => {
    listRef.current?.querySelector(`[data-group="${selected}"]`)?.scrollIntoView({ block: "nearest" });
  }, [selected]);

  /** Ledgers, stock items and godowns of a company (cached per company). */
  const loadMasters = async (company: string, refresh = false) => {
    if (!company || (!refresh && masters[company])) return;
    const [l, s, d] = await Promise.all([
      fetchLedgers(company, false, refresh).catch((e) => {
        setError(String(e));
        return null;
      }),
      fetchStockItems(company, refresh).catch(() => null),
      fetchGodowns(company, refresh).then((r) => r.items).catch(() => [] as TallyMasterRef[]),
    ]);
    setMasters((m) => ({
      ...m,
      [company]: {
        ledgers: l?.ledgers ?? [],
        stockItems: s?.items ?? [],
        godowns: d,
        ledgerRoles: l?.activeRoles ?? [],
        stockRoles: s?.activeRoles ?? [],
      },
    }));
  };

  useEffect(() => {
    if (g?.company) loadMasters(g.company);
  }, [g?.company]);

  const select = (id: number) => {
    if (mode !== "view") return;
    setSelected(id);
    setNotice(null);
    setError(null);
  };

  /** Move the group selection; `dom` says where keyboard focus follows. */
  const move = (delta: number, dom: "slot" | "list" | null = null) => {
    if (!visible.length) return;
    const i = visible.findIndex((x) => x.id === selected);
    const next = visible[Math.max(0, Math.min(visible.length - 1, (i < 0 ? 0 : i) + delta))];
    if (next.id === selected) {
      if (dom === "list") domFocusGroup(next.id);
      return;
    }
    pendingDomFocus.current = dom;
    select(next.id);
  };

  /** Next group (after the current one) still needing review. */
  const nextPending = (afterId: number): number | null => {
    const i = visible.findIndex((x) => x.id === afterId);
    const rest = [...visible.slice(i + 1), ...visible.slice(0, Math.max(0, i))];
    return rest.find((x) => ["toAssign", "toReview"].includes(review[x.id]?.status ?? ""))?.id ?? null;
  };

  /** Record decisions; resolves true when they were saved. */
  const decide = async (decisions: SlotDecision[], advance = false): Promise<boolean> => {
    if (!g || !decisions.length) return false;
    setBusy(true);
    setError(null);
    try {
      await recordTradeDecisions(g.id, decisions);
      const id = g.id;
      await refreshOne(id);
      setNotice(`Saved ${decisions.length} decision${decisions.length === 1 ? "" : "s"} — the classifier learns from them.`);
      if (advance) {
        const next = nextPending(id);
        if (next != null) setSelected(next);
      }
      return true;
    } catch (e) {
      setError(String(e));
      return false;
    } finally {
      setBusy(false);
    }
  };

  const pick = (slot: ReviewSlot, choice: { id: string; name: string }) =>
    decide([{ slot: slot.slot, labelId: choice.id, labelName: choice.name, viaChip: true }]);

  // --- Creating a stock item (picker "Create…" or the create pill) --------
  const [creating, setCreating] = useState<(StockItemSeed & { slot: ReviewSlot; inEdit: boolean }) | null>(null);

  /** The trade line a `stockItem:{lineId}` slot belongs to. */
  const lineOf = (s: ReviewSlot) => {
    const id = Number(s.slot.split(":")[1]);
    return g?.trades.find((t) => t.id === id) ?? null;
  };

  const openCreate = (s: ReviewSlot, typed: string, inEdit: boolean) => {
    const company = inEdit ? draftCompany() : g?.company ?? "";
    if (!company) {
      setError("Choose the company first — the stock item is created in its books.");
      return;
    }
    const t = lineOf(s);
    setCreating({
      slot: s,
      inEdit,
      company,
      isin: t?.isin ?? null,
      symbol: t?.symbol ?? null,
      securityName: t?.securityName ?? null,
      typed: typed || null,
    });
  };

  const onStockItemCreated = async (item: TallyMasterRef) => {
    const c = creating;
    setCreating(null);
    if (!c) return;
    await loadMasters(c.company, true);
    const id = item.guid;
    if (c.inEdit) {
      setDraft((d) => ({ ...d, [c.slot.slot]: id }));
    } else {
      const ok = await decide([{ slot: c.slot.slot, labelId: id, labelName: item.name, viaChip: false }]);
      if (ok) advanceFrom(c.slot.slot);
    }
    setNotice(`Created “${item.name}” in ${companyName(c.company)}.`);
  };

  /** "No close match": the classifier didn't settle on a stock item and its
   *  best suggestion is weak (or there is none). */
  const weakStockMatch = (s: ReviewSlot) =>
    s.master === "stockItem" &&
    !s.currentName &&
    s.state !== "auto" &&
    (s.suggestions[0]?.score ?? 0) < 0.6;

  /** The slot to focus after `slot` is decided: the next one still pending. */
  const nextSlotAfter = (slot: string): string | null => {
    // Main rows first, expenses last — wrapping within that order.
    const i = ordered.findIndex((s) => s.slot === slot);
    const rest = [...ordered.slice(i + 1), ...ordered.slice(0, Math.max(0, i))];
    const main = rest.find((s) => s.slot !== slot && !isExpense(s) && slotPending(s));
    return (main ?? rest.find((s) => s.slot !== slot && slotPending(s)))?.slot ?? null;
  };

  /** After deciding one slot: move to the next pending slot, or — when the
   *  group is done — to the next group needing review. */
  const advanceFrom = (slot: string) => {
    const next = nextSlotAfter(slot);
    if (next) {
      focusSlot(next, true);
    } else if (g) {
      const ng = nextPending(g.id);
      if (ng != null) {
        pendingDomFocus.current = "slot";
        setSelected(ng);
      }
    }
  };

  /** ✓ / Enter: accept one slot's value as it stands. */
  const acceptSlot = async (s: ReviewSlot) => {
    if (locked) return;
    if (s.state === "conflict") {
      setError(`"${s.label}" disagrees with the classifier — pick a chip (or "Keep …").`);
      return;
    }
    if (!slotAcceptable(s)) {
      setNotice(s.currentId ? "Already reviewed." : "Nothing to accept — choose a value (chips or Edit).");
      return;
    }
    if (await decide([{ slot: s.slot, labelId: s.currentId, labelName: s.currentName, viaChip: false }])) {
      advanceFrom(s.slot);
    }
  };

  /** Shift+Enter / "Accept all": every acceptable slot of the group. */
  const acceptAll = () => {
    if (!item || locked) return;
    const decisions = item.slots
      .filter(slotAcceptable)
      .map((s) => ({ slot: s.slot, labelId: s.currentId, labelName: s.currentName, viaChip: false }));
    const conflicts = item.slots.filter((s) => s.state === "conflict").length;
    if (!decisions.length) {
      setNotice(conflicts ? "Only disagreements are left — pick a chip for each." : "Nothing to accept.");
      return;
    }
    decide(decisions, conflicts === 0);
  };

  /** "✓ Accept expenses": every acceptable expense-ledger row at once. */
  const acceptExpenses = () => {
    const decisions = expenseSlots
      .filter(slotAcceptable)
      .map((s) => ({ slot: s.slot, labelId: s.currentId, labelName: s.currentName, viaChip: false }));
    if (decisions.length) decide(decisions);
  };

  /** ↺ / U: remove the reviewed mark (all reviewed slots when `slot` is null). */
  const unreview = async (slot: string | null) => {
    if (!g || locked) return;
    setBusy(true);
    setError(null);
    try {
      await unreviewTradeSlots(g.id, slot ? [slot] : []);
      await refreshOne(g.id);
      setNotice(slot ? "Reviewed mark removed — what it taught was reversed." : "All reviewed marks removed for this group.");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  /** ★: make a slot's value the company's routine ledger for that field. */
  const makeRoutine = async (s: ReviewSlot) => {
    if (!g?.company || !s.currentId) return;
    setBusy(true);
    setError(null);
    try {
      const n = await setTradeRoutineLedger(g.company, s.field, s.currentId, s.currentName);
      await reload(false);
      setNotice(`${s.currentName} is now the routine ${s.label.toLowerCase()} for ${companyName(g.company)} (${n} group${n === 1 ? "" : "s"} updated).`);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const rerun = async () => {
    if (!g) return;
    setBusy(true);
    setError(null);
    try {
      if (g.company) await loadMasters(g.company, true);
      const r = await classifyTradeGroups([g.id], true);
      await refreshOne(g.id);
      setNotice(
        `Re-classified: ${r.autoAssigned} auto-assigned, ${r.undecided} undecided, ${r.conflicts} disagreement${r.conflicts === 1 ? "" : "s"}.`
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  // --- Edit mode (assignments only) -------------------------------------

  /** The company (GUID) chosen in the edit form — what masters are keyed by. */
  const draftCompany = (): string => draft["company"] ?? "";

  const startEdit = () => {
    if (!item || locked) return;
    setDraft(Object.fromEntries(item.slots.map((s) => [s.slot, s.currentId ?? ""])));
    setMode("edit");
    setNotice(null);
    setError(null);
  };

  const onDraftCompany = (id: string) => {
    setDraft((d) => {
      const next: Record<string, string> = { ...d, company: id };
      // Ledgers and the godown belong to the old company's books.
      for (const s of item?.slots ?? []) {
        if (s.master === "ledger" || s.master === "godown") next[s.slot] = "";
      }
      return next;
    });
    if (id) loadMasters(id);
  };

  const optionsFor = (s: ReviewSlot, company: string): ComboOption[] => {
    const m = masters[company];
    let opts: ComboOption[] = [];
    if (s.master === "company") opts = companies.map((c) => ({ value: c.guid, label: c.name }));
    // Only the slot's group roles (Settings → Tally groups), e.g. broker
    // ledgers for the broker slot, Shares / ETF items for a stock item.
    else if (s.master === "ledger")
      opts = filterByRoles(m?.ledgers ?? [], s.roles ?? [], m?.ledgerRoles ?? []).map((l) => ({
        value: l.guid,
        label: l.name,
      }));
    else if (s.master === "stockItem")
      opts = filterByRoles(m?.stockItems ?? [], s.roles ?? [], m?.stockRoles ?? []).map((x) => ({
        value: x.guid,
        label: x.name,
      }));
    else opts = (m?.godowns ?? []).map((x) => ({ value: x.guid, label: x.name }));
    if (s.currentId && !opts.some((o) => o.value === s.currentId)) {
      opts.unshift({ value: s.currentId, label: s.currentName ?? s.currentId, hint: "not in Tally" });
    }
    return opts;
  };

  const saveEdit = () => {
    if (!item) return;
    const company = draftCompany();
    const decisions: SlotDecision[] = [];
    for (const s of item.slots) {
      const id = draft[s.slot] ?? "";
      const changed = id !== (s.currentId ?? "");
      if (changed) {
        const label = optionsFor(s, company).find((o) => o.value === id)?.label ?? null;
        decisions.push({ slot: s.slot, labelId: id || null, labelName: id ? label : null, viaChip: false });
      } else if (s.state !== "reviewed" && s.currentId) {
        // Saving the form confirms what was left untouched.
        decisions.push({ slot: s.slot, labelId: s.currentId, labelName: s.currentName, viaChip: false });
      }
    }
    setMode("view");
    decide(decisions);
  };

  // --- Advanced edit (values and lines) ---------------------------------

  const startAdvanced = async () => {
    if (!g) return;
    const ok = await dialogs.confirm({
      title: "Advanced edit — critical",
      message:
        "You are about to change the figures parsed from the broker's document: dates, " +
        "quantities, rates, amounts, charges and trade lines. These drive the voucher, the " +
        "stock FIFO batches and the capital-gains computation, and will no longer match the " +
        "source document. Only do this to correct an extraction error you have verified " +
        "against the original. The change is audited with your reason, and the group's " +
        "assignments will be re-classified.",
      confirmLabel: "I understand — edit values",
      danger: true,
    });
    if (!ok) return;
    setAdv(advFrom(g));
    setMode("advanced");
  };

  const saveAdvanced = async () => {
    if (!g || !adv) return;
    // Validate and convert before asking for the reason.
    const lines: AdvancedLine[] = [];
    for (const [i, l] of adv.lines.entries()) {
      const q = num(l.quantity);
      const r = num(l.rate);
      const a = num(l.amount);
      if (!l.symbol.trim() || q == null || r == null || a == null || q < 0 || r < 0 || a < 0) {
        setError(`Line ${i + 1}: symbol, quantity, rate and amount are required and must be non-negative.`);
        return;
      }
      lines.push({
        id: l.id,
        isin: l.isin.trim() || null,
        symbol: l.symbol.trim(),
        securityName: l.securityName.trim() || null,
        action: l.action,
        corporateAction: l.action === "corporateAction" ? l.corporateAction.trim() || null : null,
        quantity: Math.round(q),
        rate: Math.round(r * 10000),
        amount: Math.round(a * 100),
        exchange: l.exchange.trim() || null,
        stockItemGuid: l.stockItemGuid,
        stockItem: l.stockItem.trim(),
      });
    }
    if (!lines.length) {
      setError("A trade group needs at least one line.");
      return;
    }
    const charges = [];
    for (const [i, c] of adv.charges.entries()) {
      const a = num(c.amount);
      if (!c.name.trim() || a == null) {
        setError(`Charge ${i + 1}: a label and an amount are required.`);
        return;
      }
      charges.push({ id: c.id, kind: c.kind, name: c.name.trim(), amount: Math.round(a * 100) });
    }
    const net = num(adv.netObligation);
    if (!adv.investor.trim() || !/^\d{4}-\d{2}-\d{2}$/.test(adv.tradeDate)) {
      setError("Investor and a valid trade date are required.");
      return;
    }
    const reason = await dialogs.prompt({
      title: "Reason for the advanced edit",
      message: "Describe what was wrong in the extracted data (kept in the audit log).",
      placeholder: "e.g. docling dropped a digit from the SBIN quantity — verified against the PDF",
      required: true,
      multiline: true,
      danger: true,
      confirmLabel: "Save values",
    });
    if (reason === null) return;
    setBusy(true);
    setError(null);
    try {
      await saveTradeAdvancedEdit({
        groupId: g.id,
        comment: reason,
        tradeDate: adv.tradeDate,
        investor: adv.investor.trim(),
        demat: adv.demat.trim() || null,
        contractNo: adv.contractNo.trim() || null,
        netObligation: net == null ? null : Math.round(net * 100),
        lines,
        charges,
      });
      await refreshOne(g.id);
      setMode("view");
      setAdv(null);
      setNotice("Values saved and the group re-classified — review its assignments again.");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const cancelMode = async () => {
    if (mode === "advanced") {
      const ok = await dialogs.confirm({ title: "Discard value edits?", message: "Your changes to values and lines will be lost.", confirmLabel: "Discard", danger: true });
      if (!ok) return;
    }
    setMode("view");
    setAdv(null);
    setError(null);
    if (focus) domFocusSlot(focus);
    else rootRef.current?.focus();
  };

  /** Delete the group (soft delete, reason required — the app-wide rule). */
  const removeGroup = async () => {
    if (!g) return;
    const reason = await dialogs.prompt({
      title: "Delete trade group",
      message: `Delete the ${g.trades.length}-trade group of ${g.tradeDate} (${g.investor})?`,
      placeholder: "Why is it being deleted…",
      required: true,
      danger: true,
      confirmLabel: "Delete",
    });
    if (reason === null) return;
    setBusy(true);
    setError(null);
    try {
      const id = g.id;
      const next = nextPending(id);
      await deleteTradeGroup(id, reason);
      await reload(false);
      if (next != null) setSelected(next);
      setNotice("Trade group deleted (filter status:deleted to see or restore it).");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const restoreGroup = async () => {
    if (!g) return;
    setBusy(true);
    setError(null);
    try {
      await restoreTradeGroup(g.id);
      await classifyTradeGroups([g.id], false);
      await reload(false);
      setNotice("Trade group restored.");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  /** Save the narration; blank restores the auto-filled one. */
  const saveNarration = async (text: string | null) => {
    if (!g || locked) return;
    try {
      await setTradeNarration(g.id, text);
      await refreshOne(g.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const setDeductible = async (chargeId: number, deductible: boolean) => {
    if (!g || locked) return;
    try {
      await setTradeChargeDeductible(g.id, chargeId, deductible);
      await refreshOne(g.id);
    } catch (e) {
      setError(String(e));
    }
  };

  // --- Keyboard --------------------------------------------------------

  const onKeyDown = (e: KeyboardEvent) => {
    const t = e.target as HTMLElement;
    const typing = t.closest("input, textarea, select, .combobox, .query-bar, [contenteditable]");
    if (e.key === "Escape" && mode !== "view") {
      e.preventDefault();
      cancelMode();
      return;
    }
    if (typing || mode !== "view" || e.altKey || e.metaKey || busy) return;
    // Act on where real focus is: a list item, a slot row, or the screen.
    const inList = t.closest<HTMLElement>(".review-item");
    const rowEl = t.closest<HTMLElement>("[data-slot]");
    const focused = rowEl ? navSlots.find((x) => x.slot === rowEl.dataset.slot) : undefined;
    const moveSlot = (d: number) => {
      if (!navSlots.length) return;
      const cur = navSlots.findIndex((x) => x.slot === (focused?.slot ?? focus));
      // From outside the rows, the first press lands on the tab-stop row.
      const i = !focused && cur >= 0 ? cur : Math.max(0, Math.min(navSlots.length - 1, cur + d));
      focusSlot(navSlots[i].slot, true);
    };
    if (e.key === "PageDown" || e.key === "j" || (e.ctrlKey && e.key === "ArrowDown")) {
      e.preventDefault();
      move(1, inList ? "list" : "slot");
    } else if (e.key === "PageUp" || e.key === "k" || (e.ctrlKey && e.key === "ArrowUp")) {
      e.preventDefault();
      move(-1, inList ? "list" : "slot");
    } else if (e.ctrlKey) {
      return;
    } else if (inList && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
      e.preventDefault();
      move(e.key === "ArrowDown" ? 1 : -1, "list");
    } else if (inList && e.key === "Enter") {
      // Into the group: the first row wanting a decision.
      e.preventDefault();
      const first = mainSlots.find(slotPending) ?? expenseSlots.find(slotPending) ?? navSlots[0];
      if (first) focusSlot(first.slot, true);
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      moveSlot(1);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      moveSlot(-1);
    } else if (e.key === "Enter" && !t.closest("button")) {
      e.preventDefault();
      if (e.shiftKey) acceptAll();
      else if (focused) acceptSlot(focused);
    } else if (e.key === "e" || e.key === "E") {
      e.preventDefault();
      startEdit();
    } else if ((e.key === "u" || e.key === "U") && focused?.state === "reviewed") {
      e.preventDefault();
      unreview(focused.slot);
    } else if (/^[1-9]$/.test(e.key) && focused && !locked) {
      const choice = focused.suggestions[Number(e.key) - 1];
      if (choice) {
        e.preventDefault();
        pick(focused, choice).then((ok) => ok && advanceFrom(focused.slot));
      }
    }
  };

  // --- Render ----------------------------------------------------------

  const counts = useMemo(() => {
    const c = { toAssign: 0, toReview: 0, unclassified: 0 };
    for (const x of groups) {
      const st = tradeStatus(x, review[x.id]);
      if (st === "toAssign" || st === "toReview" || st === "unclassified") c[st]++;
    }
    return c;
  }, [groups, review]);

  /** A charge row's amount + deductible-from-capital-gains toggle. */
  const chargeExtra = (s: ReviewSlot) => {
    const id = Number(s.slot.split(":")[1]);
    const c = g?.charges.find((x) => x.id === id);
    if (!c) return undefined;
    return (
      <span class="charge-extra">
        <span class="hints">₹{formatRupees(c.amount)}</span>
        <label class="deductible-toggle" title="Deductible from capital gains (default set per charge kind below)">
          <input
            type="checkbox"
            checked={c.deductible}
            disabled={busy || locked}
            onChange={(e) => setDeductible(c.id, (e.target as HTMLInputElement).checked)}
          />{" "}
          deductible
        </label>
      </span>
    );
  };

  const renderSlot = (s: ReviewSlot) => (
    <SlotRow
      key={s.slot}
      slot={s}
      focused={mode === "view" && s.slot === focus}
      onFocus={() => setFocus(s.slot)}
      disabled={busy || locked}
      onPick={(c) => pick(s, c).then((ok) => ok && advanceFrom(s.slot))}
      onAccept={() => acceptSlot(s)}
      onUnreview={() => unreview(s.slot)}
      onMakeRoutine={g?.company && ROUTINE_FIELDS.has(s.field) ? () => makeRoutine(s) : undefined}
      extra={isExpense(s) ? chargeExtra(s) : undefined}
      createChip={
        mode === "view" && !locked && weakStockMatch(s)
          ? { label: "Create stock item", onClick: () => openCreate(s, "", false) }
          : null
      }
      editor={
        mode === "edit" ? (
          <Combobox
            options={optionsFor(s, s.master === "company" ? "" : draftCompany())}
            value={draft[s.slot] ?? ""}
            onChange={(v) => (s.slot === "company" ? onDraftCompany(v) : setDraft((d) => ({ ...d, [s.slot]: v })))}
            onRefresh={() => {
              const c = draftCompany();
              if (s.master === "company") fetchCompanies(true).then((r) => setCompanies(r.companies)).catch((e) => setError(String(e)));
              else if (c) loadMasters(c, true);
            }}
            placeholder={
              s.master !== "company" && !draftCompany() ? "Pick a company first" : `Type to filter…`
            }
            disabled={s.master !== "company" && !draftCompany()}
            emptyText="Nothing cached — Ctrl+R to refresh from Tally"
            autoFocus={s.slot === item?.slots[0]?.slot}
            createLabel={s.master === "stockItem" ? "Create stock item" : undefined}
            onCreate={s.master === "stockItem" ? (typed) => openCreate(s, typed, true) : undefined}
          />
        ) : undefined
      }
    />
  );

  const list = (
    <div ref={listRef}>
      {visible.length === 0 && (
        <p class="placeholder review-empty">
          {loading
            ? "Classifying…"
            : groups.length === 0
            ? "No trade groups imported yet."
            : "Nothing matches the filter — all caught up?"}
        </p>
      )}
      {visible.map((x) => {
        const it = review[x.id];
        const st = tradeStatus(x, it);
        const symbols = [...new Set(x.trades.map((t) => t.symbol))].join(", ");
        return (
          <div
            key={x.id}
            role="option"
            data-group={x.id}
            aria-selected={x.id === selected}
            tabIndex={x.id === selected ? 0 : -1}
            class={`review-item${x.id === selected ? " active" : ""}${x.deleted ? " row-skip" : ""}`}
            onClick={() => select(x.id)}
          >
            <div class="ri-top">
              <span>{x.tradeDate}</span>
              <ReviewTags status={st} item={it} />
            </div>
            <div class="ri-main">{x.investor || "—"}</div>
            <div class="ri-sub">
              {x.broker || "?"} · {x.trades.length} × {symbols}
            </div>
          </div>
        );
      })}
    </div>
  );

  const detail = !g || !item ? (
    <p class="placeholder">{loading ? "Loading…" : "Select a trade group to review."}</p>
  ) : (
    <div class="review-entry">
      <div class="review-entry-head">
        <div>
          <div class="ri-title">
            {g.investor} · {g.tradeDate}
          </div>
          <div class="hints">
            {g.broker || "unknown broker"}
            {g.demat && ` · demat ${g.demat}`}
            {g.contractNo && ` · contract ${g.contractNo}`} · {g.sourceKind === "contractNote" ? "contract note" : g.sourceKind === "corporateAction" ? "corporate action (edit on Corporate Actions)" : g.sourceKind === "ipo" ? "IPO / FPO / OFS allotment (Corporate Actions → IPO allotments)" : "report"} ·{" "}
            {g.fileName}
          </div>
        </div>
        <span class="footer-spacer" />
        <span class={STATUS_PILL[tradeStatus(g, item)]}>{STATUS_LABEL[tradeStatus(g, item)]}</span>
        {item.caPending && <span class="pill pill-soft">CA — pending</span>}
      </div>
      {item.caPending && (
        <p class="adv-note">
          Corporate actions other than bonus are parked for the corporate-action rework — this group can't be
          pushed yet.
        </p>
      )}
      <NarrationField
        key={g.id}
        value={g.narration ?? ""}
        disabled={locked || busy}
        onSave={saveNarration}
      />

      {mode === "advanced" && adv ? (
        <AdvancedEditor adv={adv} onChange={setAdv} />
      ) : (
        <>
          <h3 class="review-h">Assignments</h3>
          <div class="slot-list">{mainSlots.map(renderSlot)}</div>
          {expenseSlots.length > 0 && (
            <ExpenseSection
              slots={expenseSlots}
              open={showExpenses}
              onToggle={() => setExpensesOpen((o) => !o)}
              onAcceptAll={mode === "view" && !locked ? acceptExpenses : undefined}
              disabled={busy || locked}
            >
              {expenseSlots.map(renderSlot)}
            </ExpenseSection>
          )}
          {mode === "view" && g.company && (
            <RoutinePanel
              company={g.company}
              ledgers={masters[g.company]?.ledgers ?? []}
              activeRoles={masters[g.company]?.ledgerRoles ?? []}
              groupSlots={item.slots}
              disabled={busy || locked}
              onRefreshLedgers={() => g.company && loadMasters(g.company, true)}
              onChanged={async (msg) => {
                await reload(false);
                setNotice(msg);
              }}
              onError={setError}
            />
          )}
          {mode === "view" && (
            <DeductiblePanel
              disabled={busy}
              onChanged={async (msg) => {
                await reload(false);
                setNotice(msg);
              }}
              onError={setError}
            />
          )}

          <h3 class="review-h">Trades</h3>
          <table class="txn-table trade-subtable">
            <thead>
              <tr>
                <th>Trade</th>
                <th class="num">Qty</th>
                <th class="num">Rate</th>
                <th class="num">Amount</th>
                <th>Stock item</th>
              </tr>
            </thead>
            <tbody>
              {g.trades.map((t) => (
                <tr key={t.id}>
                  <td>
                    {actionLabel(t)} {t.symbol}
                    {t.isin && <span class="hints"> {t.isin}</span>}
                    {t.securityName && <div class="hints">{t.securityName}</div>}
                  </td>
                  <td class="num">{t.quantity}</td>
                  <td class="num">{formatRate(t.rate)}</td>
                  <td class="num">{formatRupees(t.amount)}</td>
                  <td>{t.stockItem}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {g.charges.length > 0 && (
            <table class="txn-table trade-subtable">
              <thead>
                <tr>
                  <th>Charge</th>
                  <th>Kind</th>
                  <th class="num">Amount</th>
                  <th>Ledger</th>
                </tr>
              </thead>
              <tbody>
                {g.charges.map((c) => (
                  <tr key={c.id}>
                    <td>{c.name}</td>
                    <td class="hints">{c.kind}</td>
                    <td class="num">{formatRupees(c.amount)}</td>
                    <td>{item.slots.find((s) => s.slot === `chargeLedger:${c.id}`)?.currentName ?? "—"}</td>
                  </tr>
                ))}
                <tr>
                  <td colSpan={2} class="hints">
                    total{g.netObligation != null && ` · net obligation ${formatRupees(g.netObligation)}`}
                  </td>
                  <td class="num">{formatRupees(chargesTotal(g))}</td>
                  <td />
                </tr>
              </tbody>
            </table>
          )}
        </>
      )}

      <div class="review-actions">
        {(error || notice) && (
          <div class="review-msg">
            {error ? <span class="error inline">{error}</span> : <span class="success inline">{notice}</span>}
          </div>
        )}
        <div class="review-btns">
          {g.deleted ? (
            <>
              <span class="hints review-state" title={g.deletedComment ?? ""}>
                Deleted{g.deletedComment ? `: ${g.deletedComment}` : ""}
              </span>
              <div class="btn-group end">
                <Btn icon="restore" disabled={busy} onClick={restoreGroup} title="Restore this trade group">
                  Restore
                </Btn>
              </div>
            </>
          ) : locked ? (
            <span class="hints review-state">
              Pushed (voucher {g.tallyVoucherId}) — read-only.
              {g.pushOverrideComment && (
                <span class="push-override-note" title="Pushed past a holdings-report mismatch">
                  {" "}Holdings override: {g.pushOverrideComment}
                </span>
              )}
            </span>
          ) : mode === "view" ? (
            <>
              <div class="btn-group">
                <Btn icon="trash" variant="danger" collapse disabled={busy} onClick={removeGroup} title="Delete this trade group (reason required)">
                  Delete
                </Btn>
                <Btn icon="refresh" collapse disabled={busy} onClick={rerun} title="Refresh masters from Tally and re-classify the undecided rows">
                  Re-classify
                </Btn>
                {item.slots.some((s) => s.state === "reviewed") && (
                  <Btn icon="undo" collapse disabled={busy} onClick={() => unreview(null)} title="Remove every reviewed mark on this group">
                    Un-review all
                  </Btn>
                )}
              </div>
              <div class="btn-group end">
                <Btn icon="pencil" kbd="E" disabled={busy} onClick={startEdit} title="Edit assignments (E)">
                  Edit
                </Btn>
                <Btn icon="checkAll" variant="primary" kbd="Shift+Enter" disabled={busy} onClick={acceptAll} title="Accept every remaining value (Shift+Enter)">
                  {busy ? "Saving…" : "Accept all"}
                </Btn>
              </div>
            </>
          ) : mode === "edit" ? (
            <>
              <div class="btn-group">
                <Btn icon="alert" variant="danger" collapse disabled={busy} onClick={startAdvanced} title="Edit the parsed values and lines (critical)">
                  Advanced edit
                </Btn>
              </div>
              <div class="btn-group end">
                <Btn icon="x" kbd="Esc" disabled={busy} onClick={cancelMode} title="Discard changes (Esc)">
                  Cancel
                </Btn>
                <Btn icon="save" variant="primary" disabled={busy} onClick={saveEdit} title="Save the assignments">
                  Save
                </Btn>
              </div>
            </>
          ) : (
            <div class="btn-group end">
              <Btn icon="x" kbd="Esc" disabled={busy} onClick={cancelMode} title="Discard value edits (Esc)">
                Cancel
              </Btn>
              <Btn icon="save" variant="danger-solid" disabled={busy} onClick={saveAdvanced} title="Save the edited values (asks for a reason)">
                {busy ? "Saving…" : "Save values"}
              </Btn>
            </div>
          )}
        </div>
      </div>
    </div>
  );

  return (
    <section class="import-screen classify-trades" ref={rootRef} tabIndex={-1} onKeyDown={onKeyDown}>
      <h2 class="screen-title">Classify Trades</h2>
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
      <ReviewLayout
        storageKey="classifyTrades.layout"
        list={list}
        detail={detail}
        source={
          g
            ? {
                title: g.fileName,
                content: () => <TradeSourcePanel groupId={g.id} />,
                onPopOut: () => popOutSource(g.id, g.fileName).catch((e) => setError(String(e))),
              }
            : null
        }
      />
      <CreateStockItemModal
        seed={creating}
        onCreated={(it) => onStockItemCreated(it).catch((e) => setError(String(e)))}
        onCancel={() => setCreating(null)}
      />
      <div class="import-footer">
        <span class="hints">↑/↓ row (in the list: group) · PgUp/PgDn group · Enter ✓ row · Shift+Enter all · 1–9 chip · U un-review · E edit · Esc cancel</span>
        <span class="footer-spacer" />
        <span class="muted-dark">
          {counts.toAssign} to assign · {counts.toReview} to review
          {counts.unclassified > 0 && ` · ${counts.unclassified} new`} · learned from {learned} decision
          {learned === 1 ? "" : "s"}
        </span>
      </div>
    </section>
  );
}

/** The list tag: "x to review · y to assign" while a group is open, else its
 *  status. "to assign" = the classifier wasn't definitive — pick a chip. */
function ReviewTags({ status, item }: { status: ReturnType<typeof tradeStatus>; item?: TradeReviewItem }) {
  if ((status === "toAssign" || status === "toReview") && item) {
    return (
      <span class="ri-tags">
        {item.toReview > 0 && <span class="badge badge-auto">{item.toReview} to review</span>}
        {item.toAssign > 0 && <span class="badge badge-pick">{item.toAssign} to assign</span>}
      </span>
    );
  }
  if (status === "reviewed") return <span class="badge badge-ok">✓ reviewed</span>;
  return <span class="badge">{STATUS_LABEL[status]}</span>;
}

/** Expense ledgers (one per charge): reviewed after the main assignments, in
 *  a collapsed list with its own "accept all". */
function ExpenseSection({
  slots,
  open,
  onToggle,
  onAcceptAll,
  disabled,
  children,
}: {
  slots: ReviewSlot[];
  open: boolean;
  onToggle: () => void;
  onAcceptAll?: () => void;
  disabled: boolean;
  children: ComponentChildren;
}) {
  const toReview = slots.filter((s) => slotPending(s) && s.currentName).length;
  const toAssign = slots.filter((s) => slotPending(s) && !s.currentName).length;
  const acceptable = slots.filter(slotAcceptable).length;
  return (
    <div class={`routine-panel expense-panel${open ? " open" : ""}`}>
      <div class="routine-head-row">
        <button type="button" class="routine-head" onClick={onToggle} aria-expanded={open}>
          <span class="caret">{open ? "▾" : "▸"}</span> Expense ledgers · {slots.length} charge
          {slots.length === 1 ? "" : "s"}
          <span class="hints">
            {" "}
            {toReview + toAssign === 0
              ? "· all done"
              : `· ${toReview} to review${toAssign ? ` · ${toAssign} to assign` : ""}`}
          </span>
        </button>
        {onAcceptAll && acceptable > 0 && (
          <Btn icon="checkAll" disabled={disabled} onClick={onAcceptAll} title="Accept every expense ledger shown">
            Accept {acceptable}
          </Btn>
        )}
      </div>
      {open && <div class="routine-body slot-list">{children}</div>}
    </div>
  );
}

/** The group's voucher narration — auto-filled with the contract number and a
 *  trade summary; edit inline (Enter / leaving the field saves), ↺ restores
 *  the auto text. */
function NarrationField({
  value,
  disabled,
  onSave,
}: {
  value: string;
  disabled: boolean;
  onSave: (text: string | null) => void;
}) {
  const [text, setText] = useState(value);
  useEffect(() => setText(value), [value]);
  const commit = () => {
    if (text.trim() !== value.trim()) onSave(text.trim() || null);
  };
  return (
    <div class="narration-field">
      <label class="slot-label" for="trade-narration">
        Narration
      </label>
      <input
        id="trade-narration"
        type="text"
        value={text}
        disabled={disabled}
        placeholder="auto-filled from the contract number and trades"
        onInput={(e) => setText((e.target as HTMLInputElement).value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            commit();
            (e.target as HTMLInputElement).blur();
          } else if (e.key === "Escape") {
            setText(value);
          }
        }}
      />
      <button
        type="button"
        class="icon-btn"
        disabled={disabled}
        onClick={() => onSave(null)}
        title="Restore the auto-filled narration"
        aria-label="Restore the auto-filled narration"
      >
        <Icon name="restore" />
      </button>
    </div>
  );
}

/** Deductible-from-capital-gains defaults per charge kind — global (a tax
 *  rule, not a company choice), collapsed by default. A change applies to
 *  every unpushed charge of that kind not set by hand. */
function DeductiblePanel({
  disabled,
  onChanged,
  onError,
}: {
  disabled: boolean;
  onChanged: (message: string) => Promise<void>;
  onError: (e: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [rows, setRows] = useState<DeductibleDefault[] | null>(null);
  const load = () => tradeDeductibleDefaults().then(setRows).catch((e) => onError(String(e)));
  useEffect(() => {
    if (open && !rows) load();
  }, [open]);

  const set = async (r: DeductibleDefault, deductible: boolean | null) => {
    try {
      const n = await setTradeDeductibleDefault(r.kind, deductible);
      await load();
      await onChanged(`${r.label}: ${n} unpushed charge${n === 1 ? "" : "s"} updated.`);
    } catch (e) {
      onError(String(e));
    }
  };

  return (
    <div class={`routine-panel${open ? " open" : ""}`}>
      <button type="button" class="routine-head" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        <span class="caret">{open ? "▾" : "▸"}</span> Deductible charges · all companies
      </button>
      {open && (
        <div class="routine-body">
          <p class="hints">
            Which charge kinds are deductible from capital gains by default. A charge you ticked by hand keeps your
            choice.
          </p>
          <div class="deductible-grid">
            {(rows ?? []).map((r) => (
              <div class="deductible-item" key={r.kind}>
                <label>
                  <input
                    type="checkbox"
                    checked={r.deductible}
                    disabled={disabled}
                    onChange={(e) => set(r, (e.target as HTMLInputElement).checked)}
                  />{" "}
                  {r.label}
                </label>
                {r.customised && (
                  <button type="button" class="ghost" disabled={disabled} onClick={() => set(r, null)} title="Back to the built-in rule">
                    reset
                  </button>
                )}
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}

/** Routine ledgers of the group's company — collapsed by default. Set once,
 *  they apply to every unpushed group of the company without review. */
function RoutinePanel({
  company,
  ledgers,
  activeRoles,
  groupSlots,
  disabled,
  onRefreshLedgers,
  onChanged,
  onError,
}: {
  company: string;
  ledgers: TallyLedger[];
  activeRoles: string[];
  groupSlots: ReviewSlot[];
  disabled: boolean;
  onRefreshLedgers: () => void;
  onChanged: (message: string) => Promise<void>;
  onError: (e: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [rows, setRows] = useState<RoutineLedger[] | null>(null);

  const load = () =>
    tradeRoutineLedgers(company)
      .then(setRows)
      .catch((e) => onError(String(e)));
  useEffect(() => {
    setRows(null);
    load();
  }, [company]);

  const set = async (r: RoutineLedger, id: string) => {
    const name = ledgers.find((l) => l.guid === id)?.name ?? null;
    try {
      const n = await setTradeRoutineLedger(company, r.field, id || null, id ? name : null);
      await load();
      await onChanged(
        id
          ? `Routine ${r.label.toLowerCase()} for ${companyName(company)}: ${name} (${n} group${n === 1 ? "" : "s"} updated).`
          : `Routine ${r.label.toLowerCase()} cleared — those slots are classified normally again.`
      );
    } catch (e) {
      onError(String(e));
    }
  };

  const setCount = rows?.filter((r) => r.ledgerId).length ?? 0;
  const here = groupSlots.filter((s) => s.state === "routine");
  const optionsOf = (r: RoutineLedger): ComboOption[] =>
    filterByRoles(ledgers, r.roles ?? [], activeRoles).map((l) => ({ value: l.guid, label: l.name }));

  return (
    <div class={`routine-panel${open ? " open" : ""}`}>
      <button type="button" class="routine-head" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        <span class="caret">{open ? "▾" : "▸"}</span> Routine ledgers · {companyName(company)}
        <span class="hints">
          {" "}
          {setCount} of {rows?.length ?? 5} set{here.length ? ` · ${here.length} applied to this group` : ""}
        </span>
      </button>
      {open && (
        <div class="routine-body">
          <p class="hints">
            Set once per company — every unpushed group uses these without review. A group whose slot you
            already reviewed keeps your choice.
          </p>
          {(rows ?? []).map((r) => {
            const options = optionsOf(r);
            return (
            <div class="slot-row" key={r.field}>
              <div class="slot-label">{r.label}</div>
              <div class="slot-value">
                <Combobox
                  options={
                    r.ledgerId && !options.some((o) => o.value === r.ledgerId)
                      ? [{ value: r.ledgerId, label: r.ledgerName ?? r.ledgerId, hint: "not in Tally" }, ...options]
                      : options
                  }
                  value={r.ledgerId ?? ""}
                  onChange={(v) => set(r, v)}
                  onRefresh={onRefreshLedgers}
                  placeholder="Not set — classified per group"
                  disabled={disabled}
                  emptyText="No ledgers cached — Ctrl+R to refresh"
                />
                {r.ledgerId && (
                  <button type="button" class="ghost" disabled={disabled} onClick={() => set(r, "")} title="Stop using a routine ledger">
                    Clear
                  </button>
                )}
              </div>
            </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

/** Values-and-lines editor (advanced mode). */
function AdvancedEditor({ adv, onChange }: { adv: AdvDraft; onChange: (a: AdvDraft) => void }) {
  const set = (patch: Partial<AdvDraft>) => onChange({ ...adv, ...patch });
  const setLine = (i: number, patch: Partial<AdvLineDraft>) =>
    set({ lines: adv.lines.map((l, j) => (j === i ? { ...l, ...patch } : l)) });
  const setCharge = (i: number, patch: Partial<AdvChargeDraft>) =>
    set({ charges: adv.charges.map((c, j) => (j === i ? { ...c, ...patch } : c)) });
  const val = (e: Event) => (e.target as HTMLInputElement).value;

  return (
    <div class="adv-editor">
      <p class="adv-warning">
        ⚠ Advanced edit — you are changing figures extracted from the source document. Compare each
        value with the document below before saving.
      </p>
      <div class="import-inputs">
        <div class="field">
          <label>Trade date</label>
          <input type="date" value={adv.tradeDate} onInput={(e) => set({ tradeDate: val(e) })} />
        </div>
        <div class="field">
          <label>Investor</label>
          <input type="text" value={adv.investor} onInput={(e) => set({ investor: val(e) })} />
        </div>
        <div class="field">
          <label>Demat / client id</label>
          <input type="text" value={adv.demat} onInput={(e) => set({ demat: val(e) })} />
        </div>
        <div class="field">
          <label>Contract no.</label>
          <input type="text" value={adv.contractNo} onInput={(e) => set({ contractNo: val(e) })} />
        </div>
        <div class="field">
          <label>Net obligation (₹, signed)</label>
          <input type="text" inputMode="decimal" value={adv.netObligation} onInput={(e) => set({ netObligation: val(e) })} />
        </div>
      </div>

      <h3 class="review-h">Trade lines</h3>
      <table class="txn-table trade-subtable adv-table">
        <thead>
          <tr>
            <th>Action</th>
            <th>Symbol</th>
            <th>ISIN</th>
            <th>Security name</th>
            <th class="num">Qty</th>
            <th class="num">Rate ₹</th>
            <th class="num">Amount ₹</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {adv.lines.map((l, i) => (
            <tr key={l.id ?? `new-${i}`}>
              <td>
                <select value={l.action} onChange={(e) => setLine(i, { action: val(e) as AdvLineDraft["action"] })}>
                  <option value="buy">buy</option>
                  <option value="sell">sell</option>
                  <option value="corporateAction">corp. action</option>
                </select>
                {l.action === "corporateAction" && (
                  <input
                    type="text"
                    placeholder="BONUS / SPLIT / …"
                    value={l.corporateAction}
                    onInput={(e) => setLine(i, { corporateAction: val(e) })}
                  />
                )}
              </td>
              <td>
                <input type="text" value={l.symbol} onInput={(e) => setLine(i, { symbol: val(e) })} />
              </td>
              <td>
                <input type="text" value={l.isin} onInput={(e) => setLine(i, { isin: val(e) })} />
              </td>
              <td>
                <input type="text" value={l.securityName} onInput={(e) => setLine(i, { securityName: val(e) })} />
              </td>
              <td class="num">
                <input type="text" inputMode="numeric" value={l.quantity} onInput={(e) => setLine(i, { quantity: val(e) })} />
              </td>
              <td class="num">
                <input type="text" inputMode="decimal" value={l.rate} onInput={(e) => setLine(i, { rate: val(e) })} />
              </td>
              <td class="num">
                <input type="text" inputMode="decimal" value={l.amount} onInput={(e) => setLine(i, { amount: val(e) })} />
              </td>
              <td>
                <button
                  class="ghost"
                  title="Remove line"
                  disabled={adv.lines.length <= 1}
                  onClick={() => set({ lines: adv.lines.filter((_, j) => j !== i) })}
                >
                  ✕
                </button>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      <button
        class="ghost"
        onClick={() =>
          set({
            lines: [
              ...adv.lines,
              {
                id: null,
                isin: "",
                symbol: "",
                securityName: "",
                action: "buy",
                corporateAction: "",
                quantity: "",
                rate: "",
                amount: "",
                exchange: "",
                stockItemGuid: null,
                stockItem: "",
              },
            ],
          })
        }
      >
        + Add line
      </button>

      <h3 class="review-h">Charges</h3>
      <table class="txn-table trade-subtable adv-table">
        <thead>
          <tr>
            <th>Kind</th>
            <th>Label</th>
            <th class="num">Amount ₹ (credit negative)</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {adv.charges.map((c, i) => (
            <tr key={c.id ?? `new-${i}`}>
              <td>
                <select value={c.kind} onChange={(e) => setCharge(i, { kind: val(e) })}>
                  {CHARGE_KINDS.map((k) => (
                    <option key={k} value={k}>
                      {k}
                    </option>
                  ))}
                </select>
              </td>
              <td>
                <input type="text" value={c.name} onInput={(e) => setCharge(i, { name: val(e) })} />
              </td>
              <td class="num">
                <input type="text" inputMode="decimal" value={c.amount} onInput={(e) => setCharge(i, { amount: val(e) })} />
              </td>
              <td>
                <button class="ghost" title="Remove charge" onClick={() => set({ charges: adv.charges.filter((_, j) => j !== i) })}>
                  ✕
                </button>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      <button
        class="ghost"
        onClick={() => set({ charges: [...adv.charges, { id: null, kind: "other", name: "", amount: "" }] })}
      >
        + Add charge
      </button>
    </div>
  );
}
