// Daybook (Alt+D) — the bank-entry auto-classification review screen
// (design: docs/daybook-classifier.md). It replaced the Day Book grid: every
// imported entry is reviewed, edited, converted, deleted / restored (one by
// one or in bulk) and its statement voided here.
//
// The assignment learner (backend `learn/`, adapter `daybook::classify`)
// proposes, per imported statement entry, the ledgers its type needs (the
// counterpart of a normal entry, the cash ledger, the linked loan / add-on
// pair, the cross-posted company and its ledger) and the narration — learned
// as templates. Every value it fills stays *to review*: an entry pushes to
// Tally only once every row is accepted (Push to Tally holds the rest back).
//
// The type is a row only when the classifier thinks it should change: "Keep
// Normal" / "Change to Cross-posting" chips; changing opens the new type's
// rows (pre-decided) and one Convert applies it. Otherwise the type is
// confirmed together with the entry's last row. Same keys as Classify Trades.
//
// Two views: the **grid** (default) — one compact row per entry with the
// cleaned payee, an inline ledger picker (prefilled with the suggestion) and
// narration, ✓ to accept; the easy 90 % never leave it. Enter opens the entry
// in a drawer (over the grid, or pinned beside it) with every row, the type
// change and the statement / similar decisions. The **detail** view is the
// three-column list · entry · source layout.
//
// Bulk: tick entries in the list (Space on a list item, or "select all N
// matching") → Accept all / Set ledger… / Set narration… over all of them;
// every applied value is a decision the classifier learns from. The source
// column shows the "similar past decisions" (the kNN neighbours) behind the
// open entry's suggestions.
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { Btn } from "../../components/Button";
import { Combobox, type ComboOption } from "../../components/Combobox";
import { useDialogs } from "../../components/dialogs";
import { Modal } from "../../components/Modal";
import { MenuButton } from "../../components/Menu";
import { formatDate, formatDateTime, rupee, signedRupee } from "../../lib/format";
import { ReviewLayout } from "../../components/ReviewLayout";
import { SlotRow, slotAcceptable, slotPending } from "../../components/SlotReview";
import { SuggestionChips } from "../../components/SuggestionChips";
import { companyName } from "../../lib/companies";
import {
  bankEntryReview,
  bankReviewIds,
  bankReviewList,
  bankSimilarDecisions,
  bulkBankReview,
  bankNarrationPreview,
  clearBankEntrySplit,
  bankTypeOptions,
  classifyBankEntries,
  convertBankEntry,
  deleteEntry,
  entryDetail,
  entryFilterContext,
  fetchLedgers,
  linkBankEntries,
  listIntercompanyLinks,
  narrationFieldOptions,
  recordBankDecisions,
  restoreEntry,
  setBankEntrySplit,
  undoBankAction,
  bankUndoLabel,
  unreviewBankSlots,
} from "../../lib/ipc";
import type {
  BankBulkAction,
  BankBulkResult,
  BankEntryReview,
  BankEntryType,
  BankReviewItem,
  BankReviewStatus,
  BankTypeOptions,
  EntryDetail,
  EntryRef,
  EntryFilterContext,
  IntercompanyLink,
  LedgerEntryRow,
  MobilePart,
  MobilePeople,
  NarrationSegment,
  BankNarrationPreview,
  ReviewSlot,
  SlotDecision,
  SlotNeighbours,
  SplitLineInput,
  StatusCount,
} from "../../lib/types";
import { MentionInput } from "./MentionInput";
import {
  loadTemplates,
  normalizeSegments,
  removeTemplate,
  saveTemplate,
  templateKey,
  templateLabel,
  type SavedTemplate,
} from "./narrationTemplates";
import { QueryBar } from "./QueryBar";
import {
  implicitDateDefault,
  implicitDateDefaultLabel,
  isClause,
  itemsToQuery,
  REVIEW_TERMS,
  type QueryItem,
} from "./filterQuery";
import { PAGE_SIZE } from "./pagination";
import { savedQueryStore, type SavedQuery } from "./savedQueries";
import { SplitEditor } from "./SplitEditor";
import { companyHue, typeRowClass } from "./transactionType";

type Mode = "view" | "edit";

/** The grid's resizable columns (the narration takes what is left). */
const RESIZABLE = ["date", "acct", "payee", "co", "amt", "ledger", "status"] as const;
type ColKey = (typeof RESIZABLE)[number];
const COL_MIN = 48;
const NARR_MIN = 160;
const COL_PREF = "classifyBank.columns";
/** Rough default widths (px) of the columns not resized, for the minimum. */
const COL_GUESS: Record<ColKey, number> = { date: 94, acct: 150, payee: 160, co: 96, amt: 112, ledger: 180, status: 100 };

/** The Daybook grid's column widths, dragged by the user and remembered (a
 *  double-click on a column's edge puts it back to its default). */
function useColumnWidths() {
  const [widths, setWidths] = useState<Partial<Record<ColKey, number>>>(() => {
    try {
      const w = JSON.parse(readPref(COL_PREF, "{}"));
      return w && typeof w === "object" ? w : {};
    } catch {
      return {};
    }
  });
  const save = (w: Partial<Record<ColKey, number>>) => {
    setWidths(w);
    writePref(COL_PREF, JSON.stringify(w));
  };
  const startResize = (key: ColKey) => (ev: PointerEvent) => {
    if (ev.button !== 0) return;
    ev.preventDefault();
    ev.stopPropagation();
    const handle = ev.currentTarget as HTMLElement;
    const th = handle.closest("th");
    if (!th) return;
    const startX = ev.clientX;
    const startW = th.getBoundingClientRect().width;
    let latest = widths;
    handle.setPointerCapture(ev.pointerId);
    document.body.classList.add("col-resizing");
    const onMove = (m: PointerEvent) => {
      latest = { ...latest, [key]: Math.max(COL_MIN, Math.round(startW + m.clientX - startX)) };
      setWidths(latest);
    };
    const onUp = () => {
      handle.removeEventListener("pointermove", onMove);
      handle.removeEventListener("pointerup", onUp);
      handle.removeEventListener("pointercancel", onUp);
      document.body.classList.remove("col-resizing");
      save(latest);
    };
    handle.addEventListener("pointermove", onMove);
    handle.addEventListener("pointerup", onUp);
    handle.addEventListener("pointercancel", onUp);
  };
  const reset = (key: ColKey) => {
    const { [key]: _gone, ...rest } = widths;
    save(rest);
  };
  /** The <col> style; the table is never narrower than the set columns plus
   *  room for the narration (the grid scrolls sideways instead). */
  const colStyle = (key: ColKey) => (widths[key] ? { width: `${widths[key]}px` } : undefined);
  const custom = Object.keys(widths).length > 0;
  const total = RESIZABLE.reduce((a, k) => a + (widths[k] ?? COL_GUESS[k]), 0) + NARR_MIN + 100; // + check + actions
  const tableStyle = custom ? { minWidth: `${total}px` } : undefined;
  const handle = (key: ColKey) => (
    <span
      class="dg-col-resize"
      role="separator"
      aria-orientation="vertical"
      title="Drag to resize · double-click to reset"
      onPointerDown={startResize(key)}
      onDblClick={() => reset(key)}
      onClick={(e) => e.stopPropagation()}
    />
  );
  return { colStyle, tableStyle, handle };
}
type View = "grid" | "detail";

/** Per-viewer conveniences (browser storage; may be unavailable). */
function readPref(key: string, fallback: string): string {
  try {
    return localStorage.getItem(key) ?? fallback;
  } catch {
    return fallback;
  }
}
function writePref(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* ignore */
  }
}

const saved = savedQueryStore("classifyBank");

const RECEIPT_LABELS: Record<string, string> = { income: "Income", settlement: "Settlement" };

/** A rate in basis points as a percent: 175 → "1.75%". */
const pct = (bps: number): string => `${(bps / 100).toFixed(2).replace(/\.?0+$/, "")}%`;

/** A card fee / refund line's role in words (`db::card_fees`, `db::card_refunds`). */
const feeRole = (role: string, rateBps: number): string =>
  role === "markup"
    ? `Card fee (${pct(rateBps)})`
    : role === "gst"
      ? "GST on the card fee"
      : role === "refund"
        ? "Refund"
        : role === "refundMarkup"
          ? "Card fee refund"
          : "GST refund on the card fee";

/** "Received as: Settlement (refund)" from the phone's receipt type, or null. */
const receivedAs = (m: { receiptType: string | null; settlementReason: string | null }): string | null => {
  if (!m.receiptType) return null;
  const type = RECEIPT_LABELS[m.receiptType] ?? m.receiptType;
  const reason = m.receiptType === "settlement" && m.settlementReason ? ` (${m.settlementReason})` : "";
  return `Received as: ${type}${reason}`;
};

/** Enriched by the phone (`metadata.expense.source = mobile`). */
/** The source column's line for `input.people`: who, whose company, why. */
const peopleLine = (p: MobilePeople | null | undefined, companyName: (guid: string) => string): string | null => {
  if (!p) return null;
  if (p.with.length === 0) return "Just me";
  const who = p.with.map((x) => (x.company ? `${x.name} (${companyName(x.company)})` : x.name)).join(", ");
  const why = p.for === "ride" ? " · a ride" : p.for === "split" ? " · to split" : "";
  return `With ${who}${why}`;
};

/** "Shared: ₹600.00 Groceries (Company B) + ₹400.00 Snacks". */
const partsLine = (parts: MobilePart[] | undefined, companyName: (guid: string) => string): string | null =>
  parts?.length
    ? `Shared: ${parts
        .map((p) => [rupee(p.amountPaise), p.category, p.onBehalfOf && `(${companyName(p.onBehalfOf)})`].filter(Boolean).join(" "))
        .join(" + ")}`
    : null;

const isFromPhone = (e: { expense: { source?: string | null; givenName?: string | null } | null }) =>
  e.expense?.source === "mobile" || !!e.expense?.givenName;

const TYPE_LABEL: Record<BankEntryType, string> = {
  normal: "Normal",
  contra: "Contra",
  cashContra: "Cash contra",
  fundTransfer: "Fund transfer",
  crossPosting: "Cross-posting",
  split: "Split",
};


/** The four words a user sees (plus pushed / deleted / new). */
const STATUS_LABEL: Record<BankReviewStatus, string> = {
  unclassified: "New",
  potential: "Waiting",
  toAssign: "Needs ledger",
  toReview: "Check",
  reviewed: "Done",
  pushed: "Pushed",
  deleted: "Deleted",
};

const STATUS_TITLE: Record<BankReviewStatus, string> = {
  unclassified: "Not classified yet",
  potential: "A transfer waiting for its other side (another account's statement)",
  toAssign: "Something has no value yet — choose it",
  toReview: "Filled in by the classifier — check and accept",
  reviewed: "Accepted — ready to push",
  pushed: "In Tally (read-only)",
  deleted: "Deleted",
};

/** The one status word of an entry ("Needs ledger" only when the ledger is
 *  what's missing; "Check type" when the classifier proposes a type change). */
function statusWord(it: BankReviewItem | undefined): string {
  if (!it) return "…";
  if (it.status === "toAssign") {
    const missing = it.slots.filter((s) => !s.hidden && s.required && !s.currentId && s.state !== "reviewed");
    return missing.some((s) => s.field === "counterLedger" || s.field === "cashLedger") || !missing.length ? "Needs ledger" : "Needs input";
  }
  if (it.status === "toReview" && it.slots.some((s) => s.field === "type" && s.state === "conflict")) return "Check type";
  return STATUS_LABEL[it.status];
}

const STATUS_CLASS: Record<BankReviewStatus, string> = {
  unclassified: "st st-new",
  potential: "st st-wait",
  toAssign: "st st-need",
  toReview: "st st-check",
  reviewed: "st st-done",
  pushed: "st st-pushed",
  deleted: "st st-deleted",
};

/** Most-urgent first: a folded transfer shows the side that needs more. */
const URGENCY: BankReviewStatus[] = ["toAssign", "potential", "toReview", "unclassified", "reviewed", "pushed", "deleted"];
const moreUrgent = (a: BankReviewItem | undefined, b: BankReviewItem | undefined) =>
  !b ? a : !a ? b : URGENCY.indexOf(b.status) < URGENCY.indexOf(a.status) ? b : a;

/** Status tabs over the grid / list (counts are before the status filter). */
const TABS: { id: string; label: string; statuses: string[] }[] = [
  { id: "needs", label: "Needs you", statuses: ["toAssign", "toReview", "potential", "unclassified"] },
  { id: "toAssign", label: "Needs ledger", statuses: ["toAssign"] },
  { id: "toReview", label: "Check", statuses: ["toReview"] },
  { id: "potential", label: "Waiting", statuses: ["potential"] },
  { id: "reviewed", label: "Done", statuses: ["reviewed"] },
  { id: "pushed", label: "Pushed", statuses: ["pushed"] },
  { id: "all", label: "All", statuses: [] },
];

/** The slot a grid row edits inline: a normal entry's counterpart, a cash
 *  contra's cash ledger. */
const LEDGER_FIELDS = ["counterLedger", "cashLedger"];

/** The decisions "accept" takes for an entry (what Shift+Enter takes). */
function acceptDecisions(it: BankReviewItem): SlotDecision[] {
  return it.slots
    .filter((s) => !s.hidden)
    .filter((s) => (s.field === "type" ? s.state !== "conflict" && slotPending(s) : slotAcceptable(s)))
    .map((s) => ({ slot: s.slot, labelId: s.currentId, labelName: s.currentName, viaChip: false }));
}

/** Needs the drawer: a disagreement, a proposed type change, or a transfer
 *  waiting for its other side. */
function needsOpen(it: BankReviewItem | undefined): boolean {
  if (!it) return true;
  if (it.status === "potential" || it.slots.some((s) => !s.hidden && s.state === "conflict")) return true;
  // Something other than the inline ledger has no value (a pair, a company…).
  return it.slots.some((s) => !s.hidden && s.required && !s.currentId && s.state !== "reviewed" && !LEDGER_FIELDS.includes(s.field) && s.field !== "narration");
}

/** ✓ can take the row as it stands: nothing required is left empty. */
function rowAcceptable(it: BankReviewItem): boolean {
  const empty = it.slots.some((s) => !s.hidden && s.required && !s.currentId && s.state !== "reviewed" && s.field !== "narration");
  return !empty && acceptDecisions(it).length > 0;
}

/** The query the screen opens with: just what still needs a human. */
const review = (value: string) => ({ field: "review", op: "eq", key: null, value, negate: false });
const DEFAULT_ITEMS: QueryItem[] = [review("toAssign"), review("toReview"), review("potential"), review("unclassified")];

/** Deposit (bank debited) = Cr on the statement. */
const isDeposit = (e: LedgerEntryRow) => e.debitLocked && !e.creditLocked;
const bankName = (e: LedgerEntryRow) => (e.debitLocked ? e.debitLedgerName : e.creditLedgerName) ?? "—";

/** An `EntryRef`'s account as a short label: "ICICI ····8164". */
const refAccount = (r: EntryRef) => `${r.ledgerName || "—"}${r.accountTail ? ` ····${r.accountTail}` : ""}`;

/** Where the money went for a transfer: from → to (account + company). */
interface TransferRoute {
  from: string;
  to: string;
  fromCompany: string;
  toCompany: string;
}

/**
 * The route of a contra / cash contra / fund transfer as this row knows it
 * (money flows from the credited account to the debited one). `partner` is the
 * other side's row when it is loaded (a fund transfer's own statement entry).
 * `null` for an ordinary entry.
 */
function transferRoute(r: LedgerEntryRow, partner?: LedgerEntryRow | null): TransferRoute | null {
  const dep = isDeposit(r);
  const flow = (other: string, otherCo: string): TransferRoute =>
    dep
      ? { from: other, to: bankName(r), fromCompany: otherCo, toCompany: r.company }
      : { from: bankName(r), to: other, fromCompany: r.company, toCompany: otherCo };
  if (r.contraStatus === "merged") {
    return { from: r.creditLedgerName ?? "—", to: r.debitLedgerName ?? "—", fromCompany: r.company, toCompany: r.company };
  }
  if (r.contraStatus === "cash") {
    return flow((dep ? r.creditLedgerName : r.debitLedgerName) ?? "Cash", r.company);
  }
  if (r.fundTransferStatus === "linked") {
    if (partner) return flow(bankName(partner), partner.company);
    if (r.fundTransferPartner) return flow(refAccount(r.fundTransferPartner), r.fundTransferPartner.company);
  }
  if (r.contraStatus === "potential" || r.fundTransferStatus === "potential") {
    if (partner) return flow(bankName(partner), partner.company);
    const t = r.transferDetection;
    if (t && !t.clearedByUser && t.counterpartLedger) return flow(t.counterpartLedger, t.counterpartCompany ?? r.company);
  }
  return null;
}

/** The entry a potential transfer's "opposite" row proposes first, if any. */
function topOpposite(it: BankReviewItem | undefined): number | null {
  if (it?.status !== "potential") return null;
  const id = Number(it.slots.find((s) => s.field === "opposite")?.suggestions[0]?.id);
  return Number.isFinite(id) && id > 0 ? id : null;
}

/**
 * The two-sided transfers in the list, folded to one row each: a linked fund
 * transfer whose other side is loaded too, and a potential contra / fund
 * transfer whose opposite is loaded and proposes it back. The withdrawal side
 * leads (money "from → to"); the other one is `hidden` under it.
 */
function pairTransfers(rows: LedgerEntryRow[], items: Record<number, BankReviewItem>) {
  const byId = new Map(rows.map((r) => [r.id, r]));
  const partnerOf = new Map<number, number>();
  const leadOf = new Map<number, number>();
  for (const r of rows) {
    if (partnerOf.has(r.id) || leadOf.has(r.id)) continue;
    let pid: number | null = null;
    if (r.fundTransferStatus === "linked" && r.fundTransferPartner) {
      pid = r.fundTransferPartner.id;
    } else {
      const o = topOpposite(items[r.id]);
      if (o != null && topOpposite(items[o]) === r.id) pid = o;
    }
    const p = pid != null ? byId.get(pid) : undefined;
    if (!p || p.id === r.id || p.deleted !== r.deleted || partnerOf.has(p.id) || leadOf.has(p.id)) continue;
    const [lead, other] = isDeposit(r) && !isDeposit(p) ? [p, r] : [r, p];
    partnerOf.set(lead.id, other.id);
    leadOf.set(other.id, lead.id);
  }
  return { partnerOf, leadOf };
}

/** Split the review-status chips off the Day Book query. */
function splitReview(items: QueryItem[]) {
  const rest = items.filter((i) => !(isClause(i) && i.field === "review"));
  const rc = items.filter(isClause).filter((c) => c.field === "review");
  return {
    rest,
    statuses: rc.filter((c) => !c.negate).map((c) => c.value),
    exclude: rc.filter((c) => c.negate).map((c) => c.value),
  };
}

/** The classifier's derived narration fields, beside the statement / expense
 *  columns (`daybook::classify::derived_fields`). */
const DERIVED_FIELDS = ["Counterparty", "Payee", "Month", "FY", "Channel", "Category", "Tags", "Comment"];

/** "@Counterparty is empty (3); pushed or deleted — read-only (1)" */
function skipReasons(r: BankBulkResult): string {
  const by = new Map<string, number>();
  for (const s of r.skipped) by.set(s.reason, (by.get(s.reason) ?? 0) + 1);
  return [...by].map(([reason, n]) => `${reason} (${n})`).join("; ");
}

/** "Applied to 12 entries (24 decisions) · 3 skipped: …" */
function bulkSummary(r: BankBulkResult): string {
  const skipped = skipReasons(r);
  return (
    `Applied to ${r.applied} entr${r.applied === 1 ? "y" : "ies"} (${r.decisions} decision${r.decisions === 1 ? "" : "s"} — the classifier learns from them)` +
    (r.skipped.length ? ` · ${r.skipped.length} skipped: ${skipped}` : "")
  );
}

function unreviewSummary(r: BankBulkResult): string {
  const skipped = skipReasons(r);
  return (
    `Un-reviewed ${r.applied} entr${r.applied === 1 ? "y" : "ies"} (${r.decisions} row${r.decisions === 1 ? "" : "s"} back to review — what they taught is taken back)` +
    (r.skipped.length ? ` · ${r.skipped.length} skipped: ${skipped}` : "")
  );
}

/** The draft of a type change: the target type, the pre-decided rows, and
 *  the user's picks. */
interface TypeChange {
  target: BankEntryType;
  /** The change was the classifier's proposal (a chip), not the user's own. */
  proposed: boolean;
  opts: BankTypeOptions;
  picks: Record<string, string>;
  chips: Record<string, boolean>;
}

/** `initialItems` overrides the opening query (Import statement opens this
 *  filtered to the just-saved statement). */
export function ClassifyBankView({ initialItems }: { initialItems?: QueryItem[] } = {}) {
  const dialogs = useDialogs();
  const [items, setItems] = useState<QueryItem[]>(initialItems ?? DEFAULT_ITEMS);
  const [rows, setRows] = useState<LedgerEntryRow[]>([]);
  const [reviewMap, setReviewMap] = useState<Record<number, BankReviewItem>>({});
  const [total, setTotal] = useState(0);
  const [counts, setCounts] = useState<StatusCount[]>([]);
  const [learned, setLearned] = useState(0);
  const [selected, setSelected] = useState<number | null>(null);
  const [detail, setDetail] = useState<BankEntryReview | null>(null);
  const [mode, setMode] = useState<Mode>("view");
  const [draft, setDraft] = useState<Record<string, string>>({});
  const [change, setChange] = useState<TypeChange | null>(null);
  const [focus, setFocus] = useState<string | null>(null);
  const [ctx, setCtx] = useState<EntryFilterContext | null>(null);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  /** What Ctrl+Z would undo now (re-read after every action's notice). */
  const [undoLabel, setUndoLabel] = useState<string | null>(null);
  useEffect(() => {
    bankUndoLabel().then(setUndoLabel).catch(() => setUndoLabel(null));
  }, [notice, error]);
  /** A notice that must stay until dismissed (a bulk action that skipped
   *  entries — fading it hid why nothing changed on them). */
  const stickyNotice = useRef<string | null>(null);
  // A notice (not an error) clears itself, so the grid's toast never lingers.
  useEffect(() => {
    if (!notice || notice === stickyNotice.current) return;
    const t = setTimeout(() => setNotice(null), 4000);
    return () => clearTimeout(t);
  }, [notice]);
  const [recent, setRecent] = useState<SavedQuery[]>([]);
  const [starred, setStarred] = useState<SavedQuery[]>([]);
  // Bulk selection: ticked entries, or every entry the filter matches.
  const [checked, setChecked] = useState<Set<number>>(new Set());
  const [matchAll, setMatchAll] = useState(false);
  const [bulkModal, setBulkModal] = useState<"ledger" | "narration" | "crossPost" | "link" | null>(null);
  /** Bumped after every decision, so the source column re-reads its
   *  "similar past decisions". */
  const [learnVersion, setLearnVersion] = useState(0);
  const itemsRef = useRef(items);
  itemsRef.current = items;
  const recordTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const rootRef = useRef<HTMLElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const pendingDomFocus = useRef<"slot" | "list" | null>(null);
  const loadSeq = useRef(0);
  // Grid (default) or the three-column detail view; the grid's drawer.
  const [view, setViewState] = useState<View>(() => (readPref("classifyBank.view", "grid") === "detail" ? "detail" : "grid"));
  const setView = (v: View) => {
    setViewState(v);
    writePref("classifyBank.view", v);
  };
  const [drawer, setDrawer] = useState(false);
  const [pinned, setPinnedState] = useState(() => readPref("classifyBank.drawerPinned", "0") === "1");
  const setPinned = (p: boolean) => {
    setPinnedState(p);
    writePref("classifyBank.drawerPinned", p ? "1" : "0");
  };
  const [sourceOpen, setSourceOpen] = useState(false);
  const cols = useColumnWidths();
  const scrollRef = useRef<HTMLDivElement>(null);
  /** Ledger options per company for the grid's inline pickers. */
  const [ledgerOpts, setLedgerOpts] = useState<Record<string, { ext: ComboOption[]; cash: ComboOption[] }>>({});
  const ledgerAsked = useRef(new Set<string>());
  const [rowBusy, setRowBusy] = useState<number | null>(null);
  /** Two-sided transfers fold to one row (the lead); expanded ones show both. */
  const pairs = useMemo(() => pairTransfers(rows, reviewMap), [rows, reviewMap]);
  const [expanded, setExpanded] = useState<Set<number>>(new Set());
  const toggleExpanded = (lead: number) => {
    // Folding away the open side: the lead row takes the selection.
    if (expanded.has(lead) && selected != null && pairs.partnerOf.get(lead) === selected) setSelected(lead);
    setExpanded((x) => {
      const n = new Set(x);
      if (n.has(lead)) n.delete(lead);
      else n.add(lead);
      return n;
    });
  };
  /** The rows as listed: a folded pair's other side only when expanded. */
  const visible = useMemo(
    () => rows.filter((r) => {
      const lead = pairs.leadOf.get(r.id);
      return lead == null || expanded.has(lead);
    }),
    [rows, pairs, expanded]
  );
  const partnerRow = (r: LedgerEntryRow) => {
    const id = pairs.partnerOf.get(r.id) ?? pairs.leadOf.get(r.id);
    return id != null ? rows.find((x) => x.id === id) ?? null : null;
  };

  /** Load (or append) a page; never-classified entries are classified first. */
  /** The list's query (the Day Book part) and its review-status filter. */
  const currentQuery = (page?: { limit: number; offset: number }) => {
    const { rest, statuses, exclude } = splitReview(itemsRef.current);
    // The date window counts the review chips as filters (this financial
    // year rather than last month), so older entries still to review show.
    const def = implicitDateDefault(itemsRef.current);
    const query = itemsToQuery(def ? [...rest, def] : rest, page);
    if (statuses.includes("deleted")) query.includeDeleted = true;
    return { query, statuses, exclude };
  };

  const load = async (offset = 0, classified = false): Promise<LedgerEntryRow[] | null> => {
    const seq = ++loadSeq.current;
    setLoading(true);
    try {
      const { query, statuses, exclude } = currentQuery({ limit: PAGE_SIZE, offset });
      const page = await bankReviewList(query, statuses, exclude);
      const fresh = page.items.filter((i) => i.status === "unclassified").map((i) => i.entryId);
      if (fresh.length && !classified) {
        await classifyBankEntries(fresh, false);
        return load(offset, true);
      }
      if (seq !== loadSeq.current) return null;
      setRows((r) => (offset ? [...r, ...page.rows] : page.rows));
      setReviewMap((m) => ({ ...(offset ? m : {}), ...Object.fromEntries(page.items.map((i) => [i.entryId, i])) }));
      setTotal(page.total);
      setCounts(page.counts);
      setLearned(page.learnedDecisions);
      return page.rows;
    } catch (e) {
      setError(String(e));
      return null;
    } finally {
      if (seq === loadSeq.current) setLoading(false);
    }
  };

  useEffect(() => {
    setChecked(new Set());
    setMatchAll(false);
    load(0);
  }, [items]);

  useEffect(() => {
    entryFilterContext()
      .then((c) => setCtx({ ...c, fields: [...c.fields, "review"] }))
      .catch(() => {});
    saved.loadRecent().then(setRecent).catch(() => {});
    saved.loadStarred().then(setStarred).catch(() => {});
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
      if (itemsRef.current.length) saved.recordRecent(itemsRef.current).then(setRecent).catch(() => {});
    }, 5000);
  };

  // Keep a selection while browsing.
  useEffect(() => {
    if (mode !== "view" || change) return;
    if (selected == null || !rows.some((r) => r.id === selected)) setSelected(visible[0]?.id ?? null);
    // A folded side was opened (e.g. from its partner): show the pair.
    const lead = selected != null ? pairs.leadOf.get(selected) : undefined;
    if (lead != null && !expanded.has(lead)) toggleExpanded(lead);
  }, [rows, selected]);

  // On opening, the keyboard starts on the first row (not on the page itself).
  useEffect(() => {
    const at = document.activeElement;
    if (selected != null && (at === rootRef.current || at === document.body)) domFocusEntry(selected);
  }, [selected]);

  // Load the selected entry's review.
  useEffect(() => {
    setChange(null);
    setMode("view");
    if (selected == null) return setDetail(null);
    let live = true;
    bankEntryReview(selected)
      .then((d) => live && setDetail(d))
      .catch((e) => live && setError(String(e)));
    listRef.current?.querySelector(`[data-entry="${selected}"]`)?.scrollIntoView({ block: "nearest" });
    return () => {
      live = false;
    };
  }, [selected]);

  const e = detail?.entry ?? null;
  const item = detail?.item ?? null;
  const locked = !e || e.deleted || !!e.tallyVoucherId;
  const shown = (item?.slots ?? []).filter((s) => !s.hidden);
  const typeSlot = shown.find((s) => s.field === "type") ?? null;
  const rowSlots = shown.filter((s) => s.field !== "type");
  const navSlots = typeSlot ? [typeSlot, ...rowSlots] : rowSlots;
  const optionsOf = (slot: string) => detail?.options.find((o) => o.slot === slot)?.options ?? [];

  /** Apply a fresh review of the open entry (and its list item). */
  const applyDetail = (d: BankEntryReview) => {
    setDetail(d);
    setLearnVersion((v) => v + 1);
    setReviewMap((m) => ({ ...m, [d.entry.id]: d.item }));
    setRows((rs) => rs.map((r) => (r.id === d.entry.id ? d.entry : r)));
  };

  const domFocusSlot = (slot: string) =>
    requestAnimationFrame(() =>
      requestAnimationFrame(() =>
        rootRef.current?.querySelector<HTMLElement>(`[data-slot="${CSS.escape(slot)}"]`)?.focus()
      )
    );
  const domFocusEntry = (id: number) =>
    requestAnimationFrame(() => listRef.current?.querySelector<HTMLElement>(`[data-entry="${id}"]`)?.focus());
  const focusSlot = (slot: string | null, dom = false) => {
    setFocus(slot);
    if (slot && dom) domFocusSlot(slot);
  };

  // Focus the first row wanting a decision when the entry changes.
  useEffect(() => {
    if (!item) return setFocus(null);
    if (focus && navSlots.some((s) => s.slot === focus)) return;
    const first = navSlots.find(slotPending) ?? navSlots[0];
    const want = pendingDomFocus.current;
    pendingDomFocus.current = null;
    focusSlot(first?.slot ?? null, want === "slot");
    if (want === "list" && selected != null) domFocusEntry(selected);
  }, [detail]);

  const select = (id: number) => {
    if (mode !== "view" || change) return;
    setSelected(id);
    setNotice(null);
    setError(null);
  };

  const move = (delta: number, dom: "slot" | "list" | null = null) => {
    if (!visible.length) return;
    const i = visible.findIndex((r) => r.id === selected);
    const next = visible[Math.max(0, Math.min(visible.length - 1, (i < 0 ? 0 : i) + delta))];
    if (next.id === selected) {
      if (dom === "list") domFocusEntry(next.id);
      return;
    }
    pendingDomFocus.current = dom;
    select(next.id);
  };

  const nextPending = (afterId: number): number | null => {
    const i = visible.findIndex((r) => r.id === afterId);
    const rest = [...visible.slice(i + 1), ...visible.slice(0, Math.max(0, i))];
    const busy = (id: number) => ["toAssign", "toReview", "potential"].includes(reviewMap[id]?.status ?? "");
    // A folded pair counts as pending when either side is.
    const pending = (r: LedgerEntryRow) => {
      const p = pairs.partnerOf.get(r.id);
      return busy(r.id) || (p != null && p !== afterId && !expanded.has(r.id) && busy(p));
    };
    return rest.find(pending)?.id ?? null;
  };

  /** Run a backend action on the open entry; the fresh review is applied. */
  const act = async (
    fn: () => Promise<BankEntryReview>,
    msg: string,
    advance = false,
    decisions: SlotDecision[] = []
  ): Promise<boolean> => {
    if (!e) return false;
    setBusy(true);
    setError(null);
    try {
      const before = e;
      const d = await fn();
      applyDetail(d);
      await syncLinked(before, d, decisions);
      setNotice(msg);
      if (advance && d.item.status === "reviewed") {
        const n = nextPending(d.entry.id);
        if (n != null) {
          pendingDomFocus.current = "slot";
          setSelected(n);
        }
      }
      return true;
    } catch (err) {
      setError(String(err));
      return false;
    } finally {
      setBusy(false);
    }
  };

  const decide = (decisions: SlotDecision[], advance = true) =>
    act(
      () => recordBankDecisions(e!.id, decisions),
      `Saved ${decisions.length} decision${decisions.length === 1 ? "" : "s"} — the classifier learns from them.`,
      advance,
      decisions
    );

  const nextSlotAfter = (slot: string): string | null => {
    const i = navSlots.findIndex((s) => s.slot === slot);
    const rest = [...navSlots.slice(i + 1), ...navSlots.slice(0, Math.max(0, i))];
    return rest.find((s) => s.slot !== slot && slotPending(s))?.slot ?? null;
  };
  const advanceFrom = (slot: string) => {
    const n = nextSlotAfter(slot);
    if (n) focusSlot(n, true);
  };

  const pick = (s: ReviewSlot, c: { id: string; name: string }) =>
    decide([{ slot: s.slot, labelId: c.id, labelName: c.name, viaChip: true }]).then((ok) => ok && advanceFrom(s.slot));

  const acceptSlot = async (s: ReviewSlot) => {
    if (locked) return;
    if (s.field === "type") {
      if (s.state === "conflict") {
        setError("The classifier suggests a different type — choose Keep or Change.");
        return;
      }
      await decide([{ slot: "type", labelId: s.currentId, labelName: s.currentName, viaChip: false }]);
      return;
    }
    if (s.state === "conflict") {
      setError(`"${s.label}" disagrees with the classifier — pick a chip (or "Keep …").`);
      return;
    }
    if (!slotAcceptable(s)) {
      setNotice(s.currentId ? "Already reviewed." : "Nothing to accept — choose a value (chips or Edit).");
      return;
    }
    if (await decide([{ slot: s.slot, labelId: s.currentId, labelName: s.currentName, viaChip: false }])) advanceFrom(s.slot);
  };

  const acceptAll = () => {
    if (!item || locked) return;
    const decisions = navSlots
      .filter((s) => (s.field === "type" ? s.state !== "conflict" && slotPending(s) : slotAcceptable(s)))
      .map((s) => ({ slot: s.slot, labelId: s.currentId, labelName: s.currentName, viaChip: false }));
    if (!decisions.length) {
      const left = navSlots.filter((s) => s.state === "conflict").length;
      setNotice(left ? "Only disagreements are left — pick a chip for each." : "Nothing to accept.");
      return;
    }
    decide(decisions);
  };

  const unreview = (slot: string | null) =>
    !locked &&
    act(
      () => unreviewBankSlots(e!.id, slot ? [slot] : []),
      slot ? "Reviewed mark removed — what it taught was reversed." : "All reviewed marks removed for this entry."
    );

  // --- Split across ledgers ----------------------------------------------

  const [splitOpen, setSplitOpen] = useState(false);
  useEffect(() => setSplitOpen(false), [selected]);
  const splittable = !!item && (item.entryType === "split" || (item.entryType === "normal" && item.status !== "potential"));
  const saveSplit = async (lines: SplitLineInput[]) => {
    const d = await setBankEntrySplit(e!.id, lines);
    applyDetail(d);
    setSplitOpen(false);
    setNotice(`Split into ${lines.length} lines — reviewed.`);
    return true;
  };
  const removeSplit = async () => {
    const d = await clearBankEntrySplit(e!.id);
    applyDetail(d);
    setSplitOpen(false);
    setNotice("Split removed — book the entry to one ledger again.");
    return true;
  };

  const rerun = () =>
    act(async () => {
      await classifyBankEntries([e!.id], true);
      return bankEntryReview(e!.id);
    }, "Re-classified the rows not yet reviewed.");

  // --- Type change ------------------------------------------------------

  const startChange = async (target: BankEntryType, proposed: boolean) => {
    if (!e || locked) return;
    if (target === "split") {
      // Proposed from the phone's parts: completed in the split editor.
      setSplitOpen(true);
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const opts = await bankTypeOptions(e.id, target, null, null);
      const picks = Object.fromEntries(opts.slots.map((s) => [s.slot, s.assignedId ?? ""]));
      setChange({ target, proposed, opts, picks, chips: {} });
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  /** A pick in the change panel; the company / opposite re-decide the rest. */
  const setChangePick = async (slot: string, value: string, chip: boolean) => {
    if (!change || !e) return;
    const picks = { ...change.picks, [slot]: value };
    const chips = { ...change.chips, [slot]: chip };
    if (slot === "crossPostCompany" || slot === "opposite") {
      try {
        const opts = await bankTypeOptions(
          e.id,
          change.target,
          picks["crossPostCompany"] || null,
          picks["opposite"] ? Number(picks["opposite"]) : null
        );
        for (const s of opts.slots) {
          if (s.slot !== slot && !(chips[s.slot] || s.slot === "crossPostCompany" || s.slot === "opposite")) {
            picks[s.slot] = s.assignedId ?? "";
          }
        }
        setChange({ ...change, opts, picks, chips });
        return;
      } catch (err) {
        setError(String(err));
      }
    }
    setChange({ ...change, picks, chips });
  };

  const applyChange = async () => {
    if (!change || !e) return;
    const missing = change.opts.slots.find(
      (s) => s.required && !["counterLedger", "cashLedger"].includes(s.field) && !change.picks[s.slot]
    );
    if (missing) {
      setError(`Choose: ${missing.label}`);
      return;
    }
    const decisions: SlotDecision[] = change.opts.slots
      .filter((s) => change.picks[s.slot])
      .map((s) => ({ slot: s.slot, labelId: change.picks[s.slot], labelName: null, viaChip: !!change.chips[s.slot] }));
    const ok = await act(
      () => convertBankEntry(e.id, change.target, decisions, change.proposed),
      `Changed to ${TYPE_LABEL[change.target]} — the classifier learns from it.`,
      false,
      decisions
    );
    if (ok) setChange(null);
  };

  // --- Edit mode --------------------------------------------------------

  /** Editable in place: ledgers / pairs (not the type, company or opposite —
   *  those change through a type change). */
  const editable = (s: ReviewSlot) =>
    ["counterLedger", "cashLedger", "transferPair", "crossPostPair", "crossPostHead", "narration"].includes(s.field);

  const startEdit = () => {
    if (!item || locked) return;
    clearChecked();
    setDraft(
      Object.fromEntries(
        rowSlots.map((s) => [s.slot, s.field === "narration" ? (s.currentId === "stmt" ? "" : s.currentName ?? "") : s.currentId ?? ""])
      )
    );
    setMode("edit");
    setNotice(null);
    setError(null);
  };

  const saveEdit = () => {
    const decisions: SlotDecision[] = [];
    for (const s of rowSlots.filter(editable)) {
      const raw = draft[s.slot] ?? "";
      const id = s.field === "narration" ? (raw.trim() ? `n:${raw.trim()}` : "stmt") : raw;
      if (id !== (s.currentId ?? "")) {
        decisions.push({ slot: s.slot, labelId: id || null, labelName: s.field === "narration" ? raw.trim() : null, viaChip: false });
      } else if (s.state !== "reviewed" && s.currentId) {
        decisions.push({ slot: s.slot, labelId: s.currentId, labelName: s.currentName, viaChip: false });
      }
    }
    setMode("view");
    if (decisions.length) decide(decisions, false);
  };

  const cancel = () => {
    setMode("view");
    setChange(null);
    setError(null);
    if (focus) domFocusSlot(focus);
    else rootRef.current?.focus();
  };

  /** Re-read the ledgers from Tally (the entry's company and, for a
   *  cross-posting, the mirror's) and refresh the options. */
  const refreshMasters = async () => {
    if (!e) return;
    const companies = new Set([e.company]);
    if (detail?.partner) companies.add(detail.partner.company);
    try {
      for (const c of companies) await fetchLedgers(c, false, true);
      const d = await bankEntryReview(e.id);
      setDetail(d);
      setNotice("Ledgers refreshed from Tally.");
    } catch (err) {
      setError(String(err));
    }
  };

  // --- Delete / restore ---------------------------------------------------

  const remove = async () => {
    if (!e) return;
    const reason = await dialogs.prompt({
      title: "Delete entry",
      message: `Delete the ${signedRupee(e.amount, isDeposit(e))} entry of ${formatDate(e.entryDate)}?`,
      placeholder: "Why is it being deleted…",
      required: true,
      danger: true,
      confirmLabel: "Delete",
    });
    if (reason === null) return;
    setBusy(true);
    try {
      const next = nextPending(e.id);
      await deleteEntry(e.id, reason);
      await load(0);
      if (next != null) setSelected(next);
      setNotice("Entry deleted (Ctrl+Z to undo).");
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const restore = () =>
    act(async () => {
      await restoreEntry(e!.id);
      await classifyBankEntries([e!.id], false);
      return bankEntryReview(e!.id);
    }, "Entry restored.");

  // --- Undo (Ctrl+Z) ----------------------------------------------------

  /** Revert the latest Daybook action (a decision, a type change, a delete,
   *  a whole bulk action …) — the backend replays it backwards, what it
   *  taught the classifier included. */
  const undo = async () => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const r = await undoBankAction();
      if (!r) {
        setNotice("Nothing to undo.");
        return;
      }
      const fresh = await load(0);
      const back = r.entryIds.find((id) => fresh?.some((x) => x.id === id));
      const open = back ?? selected;
      if (back != null && back !== selected) setSelected(back);
      else if (open != null && fresh?.some((x) => x.id === open)) {
        const d = await bankEntryReview(open).catch(() => null);
        if (d) setDetail(d);
      }
      setChange(null);
      setMode("view");
      setLearnVersion((v) => v + 1);
      setNotice(`Undone: ${r.label}.${r.remaining ? " Ctrl+Z again to undo the one before." : ""}`);
      if (back != null) domFocusEntry(back);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  // --- Bulk ---------------------------------------------------------------

  const toggleChecked = (id: number) => {
    // A selection and an open edit never compete: ticking leaves edit mode.
    if (mode === "edit") setMode("view");
    setMatchAll(false);
    setChecked((c) => {
      const n = new Set(c);
      if (n.has(id)) n.delete(id);
      else n.add(id);
      return n;
    });
  };
  const clearChecked = () => {
    setChecked(new Set());
    setMatchAll(false);
  };
  const allLoadedChecked = rows.length > 0 && rows.every((r) => checked.has(r.id));
  const bulkCount = matchAll ? total : checked.size;
  /** The companies a ledger can be picked from (the ticked rows', or every
   *  loaded row's when the whole filter is selected). */
  const bulkCompanies = useMemo(() => {
    const src = matchAll ? rows : rows.filter((r) => checked.has(r.id));
    return Array.from(new Set(src.map((r) => r.company)));
  }, [rows, checked, matchAll]);

  /** The entries a bulk action applies to: the ticked ones, or every entry
   *  the filter matches. */
  const bulkIds = async (): Promise<number[]> => {
    if (!matchAll) return [...checked];
    const { query, statuses, exclude } = currentQuery();
    return bankReviewIds(query, statuses, exclude);
  };

  const runBulk = async (action: BankBulkAction, what: string, danger = false): Promise<boolean> => {
    setError(null);
    let ids: number[];
    try {
      ids = await bulkIds();
    } catch (err) {
      setError(String(err));
      return false;
    }
    if (!ids.length) return false;
    const ok = await dialogs.confirm({
      title: what,
      message:
        action.kind === "unreview"
          ? `Un-review ${ids.length} entr${ids.length === 1 ? "y" : "ies"}? Every reviewed row goes back to review and what those reviews taught the classifier is taken back exactly (Ctrl+Z undoes the whole action). Pushed or deleted entries are skipped.`
          : `${what} on ${ids.length} entr${ids.length === 1 ? "y" : "ies"}? Each value applied is a decision the classifier learns from (Ctrl+Z undoes the whole action). Entries it doesn't fit are skipped.`,
      confirmLabel: "Apply",
      danger,
    });
    if (!ok) return false;
    setBusy(true);
    try {
      const r = await bulkBankReview(ids, action);
      setBulkModal(null);
      const fresh = await load(0);
      // Only "Accept all" ends the selection; after any other action the same
      // entries stay ticked for the next one (minus any that left the list).
      if (action.kind === "acceptAll") clearChecked();
      else if (fresh && !matchAll && fresh.length < PAGE_SIZE) {
        const still = new Set(fresh.map((x) => x.id));
        setChecked((c) => new Set([...c].filter((id) => still.has(id))));
      }
      if (selected != null) {
        const d = await bankEntryReview(selected);
        setDetail(d);
      }
      setLearnVersion((v) => v + 1);
      const summary = action.kind === "unreview" ? unreviewSummary(r) : bulkSummary(r);
      if (r.applied === 0 && r.skipped.length) {
        // Nothing changed: that is a failure, not a success to fade away.
        setError(summary);
      } else {
        stickyNotice.current = r.skipped.length ? summary : null;
        setNotice(summary);
      }
      return true;
    } catch (err) {
      setError(String(err));
      return false;
    } finally {
      setBusy(false);
    }
  };

  const bulkDelete = async () => {
    const reason = await dialogs.prompt({
      title: "Delete entries",
      message: "Why are these entries being deleted? (They can be restored — filter review:deleted.)",
      placeholder: "Reason…",
      required: true,
      danger: true,
      confirmLabel: "Continue",
    });
    if (reason === null) return;
    runBulk({ kind: "delete", reason }, "Delete", true);
  };

  /** The two ticked entries, for "Link as transfer" (only with exactly two). */
  const linkPair = useMemo(() => {
    if (matchAll || checked.size !== 2) return null;
    const two = rows.filter((r) => checked.has(r.id));
    if (two.length !== 2) return null;
    // Withdrawal first, so the route reads "from → to".
    return two[0].creditLocked ? ([two[0], two[1]] as const) : ([two[1], two[0]] as const);
  }, [rows, checked, matchAll]);

  const runLink = async (pairGuid: string | null) => {
    if (!linkPair) return;
    const [a, b] = linkPair;
    setError(null);
    setBusy(true);
    try {
      await linkBankEntries(a.id, b.id, pairGuid);
      setBulkModal(null);
      clearChecked();
      await load(0);
      if (selected != null) setDetail(await bankEntryReview(selected));
      setLearnVersion((v) => v + 1);
      setNotice(a.company === b.company ? "Linked as a contra." : "Linked as a fund transfer.");
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  // --- Grid -------------------------------------------------------------

  // Ledger options for the inline pickers, per company of the loaded rows.
  useEffect(() => {
    for (const c of new Set(rows.map((r) => r.company))) {
      if (ledgerAsked.current.has(c)) continue;
      ledgerAsked.current.add(c);
      fetchLedgers(c, false, false)
        .then((r) => {
          const ext = r.ledgers.filter((l) => !l.isBank && !l.isCash && l.linkGroup == null);
          const cash = r.ledgers.filter((l) => l.isCash);
          const opt = (l: { guid: string; name: string; parent: string | null }) => ({ value: l.guid, label: l.name, hint: l.parent });
          setLedgerOpts((m) => ({ ...m, [c]: { ext: ext.map(opt), cash: cash.map(opt) } }));
        })
        .catch(() => ledgerAsked.current.delete(c));
    }
  }, [rows]);

  /** Apply a fresh review to a row (and the open entry when it's the one). */
  const applyRow = (d: BankEntryReview) => {
    setReviewMap((m) => ({ ...m, [d.entry.id]: d.item }));
    setRows((rs) => rs.map((r) => (r.id === d.entry.id ? d.entry : r)));
    if (d.entry.id === selected) setDetail(d);
    setLearnVersion((v) => v + 1);
  };

  /**
   * A decision on one side of a transfer changes the other too (a link, a
   * merge that supersedes it, a shared narration / pair): re-read the loaded
   * rows it touched. A side a contra merge superseded drops out of the list
   * (unless deleted entries are listed); if it was open, its survivor opens.
   */
  const syncLinked = async (before: LedgerEntryRow | null | undefined, d: BankEntryReview, decisions: SlotDecision[] = []) => {
    const ids = new Set<number>();
    const add = (r: LedgerEntryRow | null | undefined) => {
      if (!r) return;
      for (const x of [r.contraPartner?.id, r.fundTransferPartner?.id]) if (x != null) ids.add(x);
    };
    add(before);
    add(d.entry);
    if (d.partner) ids.add(d.partner.id);
    // A purchase's card fee lines follow its ledger: re-read them too.
    for (const x of d.feeEntryIds ?? []) ids.add(x);
    for (const x of decisions) if (x.slot === "opposite" && Number(x.labelId) > 0) ids.add(Number(x.labelId));
    const pid = pairs.partnerOf.get(d.entry.id) ?? pairs.leadOf.get(d.entry.id);
    if (pid != null) ids.add(pid);
    ids.delete(d.entry.id);
    const loaded = [...ids].filter((id) => rows.some((r) => r.id === id));
    const superseded = d.entry.deleted && d.entry.contraStatus === "superseded";
    if (!loaded.length && !superseded) return;
    const got = (await Promise.all(loaded.map((id) => bankEntryReview(id).catch(() => null)))).filter(
      (x): x is BankEntryReview => !!x
    );
    const showDeleted = splitReview(itemsRef.current).statuses.includes("deleted");
    const fresh = new Map(got.map((g) => [g.entry.id, g]));
    const drop = (r: LedgerEntryRow) => !showDeleted && r.deleted && r.contraStatus === "superseded";
    setRows((rs) =>
      rs.flatMap((r) => {
        const n = fresh.get(r.id)?.entry ?? (r.id === d.entry.id ? d.entry : r);
        return drop(n) ? [] : [n];
      })
    );
    setReviewMap((m) => ({ ...m, ...Object.fromEntries(got.map((g) => [g.entry.id, g.item])) }));
    if (superseded && !showDeleted && d.entry.id === selected) {
      const survivor = d.entry.contraPartner?.id ?? got[0]?.entry.id;
      if (survivor != null) setSelected(survivor);
    }
  };

  /** Decisions on one grid row (not necessarily the open one). */
  const rowDecide = async (id: number, decisions: SlotDecision[], msg: string): Promise<BankEntryReview | null> => {
    if (!decisions.length) return null;
    setRowBusy(id);
    setError(null);
    try {
      const before = rows.find((r) => r.id === id);
      const d = await recordBankDecisions(id, decisions);
      applyRow(d);
      await syncLinked(before, d, decisions);
      setNotice(msg);
      return d;
    } catch (err) {
      setError(String(err));
      return null;
    } finally {
      setRowBusy(null);
    }
  };

  /** ✓ on a row: accept what it shows, then move to the next row needing work.
   *  A row with a disagreement or a waiting transfer opens instead. */
  const rowAccept = async (r: LedgerEntryRow, fresh?: BankReviewItem) => {
    const it = fresh ?? reviewMap[r.id];
    if (!it || r.deleted || r.tallyVoucherId) return;
    if (needsOpen(it)) return openDrawer(r.id);
    const decisions = acceptDecisions(it);
    if (!rowAcceptable(it)) {
      setNotice(it.status === "toAssign" ? "Choose a ledger first (L), or open the entry (Enter)." : "Nothing to accept.");
      return;
    }
    const d = await rowDecide(r.id, decisions, "Accepted.");
    // A folded transfer: its other side is accepted with it (when it can be).
    const pid = pairs.partnerOf.get(r.id);
    if (d && pid != null && !expanded.has(r.id)) {
      const pd = await bankEntryReview(pid).catch(() => null);
      if (pd && ["toReview", "toAssign"].includes(pd.item.status) && !needsOpen(pd.item) && rowAcceptable(pd.item)) {
        await rowDecide(pid, acceptDecisions(pd.item), "Accepted both sides.");
      } else if (pd && pd.item.status !== "reviewed" && pd.item.status !== "pushed") {
        setNotice("Accepted — the other side still needs a look (⇄ to show it).");
      }
    }
    if (d && d.item.status === "reviewed") {
      const n = nextPending(r.id);
      if (n != null) {
        pendingDomFocus.current = "list";
        setSelected(n);
        domFocusEntry(n);
      }
    } else if (d) {
      domFocusEntry(r.id);
    }
  };

  /** "Link" on a folded potential pair: pick the other side as the opposite. */
  const rowLink = async (lead: LedgerEntryRow, other: LedgerEntryRow) => {
    const slot = reviewMap[lead.id]?.slots.find((x) => x.field === "opposite");
    if (!slot) return openDrawer(lead.id);
    const c = slot.suggestions.find((x) => Number(x.id) === other.id);
    await rowDecide(lead.id, [{ slot: slot.slot, labelId: String(other.id), labelName: c?.name ?? null, viaChip: true }], "Linked the two sides.");
    domFocusEntry(lead.id);
  };

  /** The inline ledger picked: a decision on that slot (reviewed + learned). */
  const rowLedger = async (r: LedgerEntryRow, slot: ReviewSlot, value: string, label: string) => {
    if (!value || value === slot.currentId) return;
    const viaChip = slot.suggestions.some((c) => c.id === value);
    await rowDecide(r.id, [{ slot: slot.slot, labelId: value, labelName: label, viaChip }], `Ledger set to ${label} — the classifier learns from it.`);
    domFocusEntry(r.id);
  };

  /** The inline narration committed (blank = keep the statement narration). */
  const rowNarration = async (r: LedgerEntryRow, slot: ReviewSlot, text: string): Promise<BankEntryReview | null> => {
    const t = text.trim();
    const id = t ? `n:${t}` : "stmt";
    if (id === slot.currentId) return null;
    return rowDecide(r.id, [{ slot: slot.slot, labelId: id, labelName: t, viaChip: false }], "Narration saved.");
  };

  /** Ctrl+A on a grid row: save a narration being typed, then accept the row. */
  const rowSaveAccept = async (r: LedgerEntryRow, narrInput?: HTMLInputElement) => {
    if (rowBusy === r.id) return;
    const it = reviewMap[r.id];
    const slot = it?.slots.find((x) => !x.hidden && x.field === "narration");
    let fresh: BankEntryReview | null = null;
    if (narrInput && slot) {
      narrInput.dataset.committed = "1"; // its blur must not save it again
      fresh = await rowNarration(r, slot, narrInput.value);
    }
    await rowAccept(fresh?.entry ?? r, fresh?.item);
  };

  const openDrawer = (id: number) => {
    if (selected !== id) {
      pendingDomFocus.current = "slot";
      select(id);
    } else {
      const first = navSlots.find(slotPending) ?? navSlots[0];
      if (first) focusSlot(first.slot, true);
    }
    setDrawer(true);
  };
  const closeDrawer = () => {
    if (mode !== "view" || change) cancel();
    setDrawer(false);
    if (selected != null) domFocusEntry(selected);
  };

  /** Switch the status tab: replaces the review chips, keeps the rest. */
  const setTab = (statuses: string[]) => {
    const { rest } = splitReview(items);
    setItems([...rest, ...statuses.map(review)]);
  };

  // --- Keyboard -----------------------------------------------------------

  const onKeyDown = (ev: KeyboardEvent) => {
    const t = ev.target as HTMLElement;
    const typing = t.closest("input, textarea, select, .combobox, .query-bar, [contenteditable]");
    if (ev.key === "Escape" && (mode !== "view" || change)) {
      ev.preventDefault();
      cancel();
      return;
    }
    if (ev.key === "Escape" && view === "grid" && drawer && !typing) {
      ev.preventDefault();
      closeDrawer();
      return;
    }
    // Ctrl+Z: undo the latest Daybook action — except while typing, where it
    // stays the field's own text undo.
    if (
      (ev.ctrlKey || ev.metaKey) &&
      !ev.altKey &&
      !ev.shiftKey &&
      (ev.key === "z" || ev.key === "Z") &&
      !typing &&
      !t.closest(".modal-overlay") &&
      mode === "view" &&
      !change
    ) {
      ev.preventDefault();
      undo();
      return;
    }
    // Ctrl+A in the grid: save and accept the active row, even from its ledger picker.
    if (
      view === "grid" &&
      ev.ctrlKey &&
      !ev.altKey &&
      !ev.shiftKey &&
      (ev.key === "a" || ev.key === "A") &&
      !t.closest(".query-bar, .dg-drawer, .modal-overlay, textarea") &&
      mode === "view" &&
      !change &&
      !busy
    ) {
      const rowId = Number(t.closest<HTMLElement>(".dg-row")?.dataset.entry ?? selected);
      const r = rows.find((x) => x.id === rowId);
      if (r) {
        ev.preventDefault();
        rowSaveAccept(r);
      }
      return;
    }
    if (change && ev.key === "Enter" && !typing && !t.closest("button")) {
      ev.preventDefault();
      applyChange();
      return;
    }
    if (typing || mode !== "view" || change || ev.altKey || ev.metaKey || busy) return;
    const inList = t.closest<HTMLElement>(".review-item, .dg-row");
    const inGrid = !!t.closest(".dg-row");
    const rowEl = t.closest<HTMLElement>("[data-slot]");
    const focused = rowEl ? navSlots.find((x) => x.slot === rowEl.dataset.slot) : undefined;
    const moveSlot = (d: number) => {
      if (!navSlots.length) return;
      const cur = navSlots.findIndex((x) => x.slot === (focused?.slot ?? focus));
      const i = !focused && cur >= 0 ? cur : Math.max(0, Math.min(navSlots.length - 1, cur + d));
      focusSlot(navSlots[i].slot, true);
    };
    if (ev.key === "PageDown" || ev.key === "j" || (ev.ctrlKey && ev.key === "ArrowDown")) {
      ev.preventDefault();
      move(1, inList ? "list" : "slot");
    } else if (ev.key === "PageUp" || ev.key === "k" || (ev.ctrlKey && ev.key === "ArrowUp")) {
      ev.preventDefault();
      move(-1, inList ? "list" : "slot");
    } else if (ev.ctrlKey) {
      return;
    } else if (inList && (ev.key === "ArrowDown" || ev.key === "ArrowUp")) {
      ev.preventDefault();
      move(ev.key === "ArrowDown" ? 1 : -1, "list");
    } else if (inList && ev.key === " ") {
      ev.preventDefault();
      if (selected != null) toggleChecked(selected);
    } else if (inGrid && ev.key === "Enter") {
      ev.preventDefault();
      if (selected != null) openDrawer(selected);
    } else if (inGrid && (ev.key === "a" || ev.key === "A")) {
      ev.preventDefault();
      const r = rows.find((x) => x.id === selected);
      if (r) rowAccept(r);
    } else if (inGrid && /^[lLnN]$/.test(ev.key)) {
      ev.preventDefault();
      const cell = ev.key.toLowerCase() === "l" ? ".dg-ledger input" : ".dg-narr input";
      listRef.current?.querySelector<HTMLInputElement>(`[data-entry="${selected}"] ${cell}`)?.focus();
    } else if (inList && ev.key === "Enter") {
      ev.preventDefault();
      const first = navSlots.find(slotPending) ?? navSlots[0];
      if (first) focusSlot(first.slot, true);
    } else if (ev.key === "ArrowDown") {
      ev.preventDefault();
      moveSlot(1);
    } else if (ev.key === "ArrowUp") {
      ev.preventDefault();
      moveSlot(-1);
    } else if (ev.key === "Enter" && !t.closest("button")) {
      ev.preventDefault();
      if (ev.shiftKey) acceptAll();
      else if (focused) acceptSlot(focused);
    } else if (ev.key === "e" || ev.key === "E") {
      ev.preventDefault();
      startEdit();
    } else if ((ev.key === "u" || ev.key === "U") && focused?.state === "reviewed") {
      ev.preventDefault();
      unreview(focused.slot);
    } else if (/^[1-9]$/.test(ev.key) && focused && !locked) {
      const n = Number(ev.key) - 1;
      if (focused.field === "type") {
        // 1 = keep, 2 = the proposed type.
        if (n === 0) acceptTypeKeep(focused);
        else if (n === 1 && focused.assignedId) startChange(focused.assignedId as BankEntryType, true);
        ev.preventDefault();
        return;
      }
      const choice = focused.suggestions[n];
      if (choice) {
        ev.preventDefault();
        pick(focused, choice);
      }
    }
  };

  const acceptTypeKeep = (s: ReviewSlot) =>
    decide([{ slot: "type", labelId: s.currentId, labelName: s.currentName, viaChip: s.state === "conflict" }]);

  // --- Render ---------------------------------------------------------------

  const count = (s: BankReviewStatus) => counts.find((c) => c.status === s)?.count ?? 0;
  const dateHint = implicitDateDefaultLabel(items);

  // Infinite scroll: the grid's scroller, or the list column (`.review-list`).
  useEffect(() => {
    const el = view === "grid" ? scrollRef.current : listRef.current?.parentElement;
    if (!el) return;
    const onScroll = () => {
      if (!loading && rows.length < total && el.scrollTop + el.clientHeight > el.scrollHeight - 400) load(rows.length);
    };
    el.addEventListener("scroll", onScroll);
    return () => el.removeEventListener("scroll", onScroll);
  }, [loading, rows.length, total, view]);

  const bulkBar =
    rows.length > 0 ? (
      <BulkBar
        count={bulkCount}
        total={total}
        loaded={rows.length}
        allLoaded={allLoadedChecked}
        matchAll={matchAll}
        busy={busy}
        onToggleLoaded={() => (allLoadedChecked || matchAll ? clearChecked() : setChecked(new Set(rows.map((r) => r.id))))}
        onMatchAll={() => setMatchAll(true)}
        onClear={clearChecked}
        onAccept={() => runBulk({ kind: "acceptAll" }, "Accept all")}
        onLedger={() => setBulkModal("ledger")}
        onNarration={() => setBulkModal("narration")}
        onCrossPost={() => setBulkModal("crossPost")}
        onRegular={() => runBulk({ kind: "convertRegular" }, "Convert to regular")}
        onDelete={bulkDelete}
        onRestore={() => runBulk({ kind: "restore" }, "Restore")}
        onUnreview={() => runBulk({ kind: "unreview" }, "Un-review")}
        onLink={linkPair ? () => setBulkModal("link") : null}
      />
    ) : null;

  const list = (
    <div ref={view === "detail" ? listRef : undefined} class="bank-review-list">
      {bulkBar}
      {rows.length === 0 && (
        <p class="placeholder review-empty">{loading ? "Classifying…" : "Nothing matches the filter — all caught up?"}</p>
      )}
      {visible.map((r) => {
        const it = reviewMap[r.id];
        const cr = isDeposit(r);
        const pairId = pairs.partnerOf.get(r.id);
        const route = transferRoute(r, partnerRow(r));
        return (
          <div
            key={r.id}
            role="option"
            data-entry={r.id}
            aria-selected={r.id === selected}
            tabIndex={r.id === selected ? 0 : -1}
            class={`review-item ${typeRowClass(r.entryType)}${r.id === selected ? " active" : ""}${r.deleted ? " row-skip" : ""}${
              pairs.leadOf.has(r.id) ? " ri-sub-side" : ""
            }`}
            onClick={() => select(r.id)}
          >
            <div class="ri-top">
              <span>
                <input
                  type="checkbox"
                  class="ri-check"
                  tabIndex={-1}
                  checked={matchAll || checked.has(r.id)}
                  title="Select for a bulk action (Space)"
                  onClick={(ev) => {
                    ev.stopPropagation();
                    toggleChecked(r.id);
                  }}
                />
                {formatDate(r.entryDate)} · <span class={cr ? "amt-cr" : "amt-dr"}>{signedRupee(r.amount, cr)}</span>
              </span>
              <ReviewTags item={it} />
            </div>
            <div class="ri-main" title={r.statementNarration ?? undefined}>
              {r.counterparty || r.narration || r.statementNarration || "—"}
            </div>
            <div class="ri-sub">
              <span class="company-chip" style={`--hue:${companyHue(r.company)}`}>
                {companyName(r.company)}
              </span>{" "}
              {route ? `${route.from} → ${route.to}` : bankName(r)} · {TYPE_LABEL[(it?.entryType ?? r.entryType) as BankEntryType] ?? r.entryType}
              {pairId != null && (
                <button
                  class="dg-pair-toggle"
                  aria-expanded={expanded.has(r.id)}
                  title="One transfer, two statement entries — show both"
                  onClick={(ev) => {
                    ev.stopPropagation();
                    toggleExpanded(r.id);
                  }}
                >
                  ⇄ 2 entries {expanded.has(r.id) ? "▾" : "▸"}
                </button>
              )}
              {isFromPhone(r) && (
                <span class="pill pill-soft" title="Enriched from the phone">
                  {" "}📱 {r.expense?.givenName ?? ""}
                </span>
              )}
              {r.expense?.people && (
                <span class="pill pill-soft" title="Who it was with, from the phone">
                  👥 {r.expense.people}
                </span>
              )}
              {r.expense?.place && (
                <span class="pill pill-soft" title="The family place it was for, from the phone">
                  📍 {r.expense.place}
                </span>
              )}
            </div>
          </div>
        );
      })}
      {rows.length < total && <p class="hints review-more">{loading ? "Loading…" : `${total - rows.length} more — scroll`}</p>}
    </div>
  );

  const renderSlot = (s: ReviewSlot) => {
    const opts: ComboOption[] = optionsOf(s.slot).map((o) => ({ value: o.id, label: o.name }));
    if (s.currentId && s.field !== "narration" && !opts.some((o) => o.value === s.currentId)) {
      opts.unshift({ value: s.currentId, label: s.currentName ?? s.currentId, hint: "not in Tally" });
    }
    const editor =
      mode === "edit" && editable(s) ? (
        s.field === "narration" ? (
          <input
            type="text"
            class="slot-text"
            value={draft[s.slot] ?? ""}
            placeholder={`blank = keep the statement narration: ${e?.statementNarration ?? ""}`}
            onInput={(ev) => setDraft((d) => ({ ...d, [s.slot]: (ev.target as HTMLInputElement).value }))}
          />
        ) : (
          <Combobox
            options={opts}
            value={draft[s.slot] ?? ""}
            onChange={(v) => setDraft((d) => ({ ...d, [s.slot]: v }))}
            placeholder="Type to filter…"
            onRefresh={refreshMasters}
            emptyText="Nothing cached — refresh from Tally (Ctrl+R)"
          />
        )
      ) : undefined;
    return (
      <SlotRow
        key={s.slot}
        slot={s}
        focused={mode === "view" && s.slot === focus}
        onFocus={() => setFocus(s.slot)}
        disabled={busy || locked}
        onPick={(c) => pick(s, c)}
        onAccept={s.field === "opposite" ? undefined : () => acceptSlot(s)}
        onUnreview={() => unreview(s.slot)}
        editor={editor}
      />
    );
  };

  const detailView = !e || !item ? (
    <p class="placeholder">{loading ? "Loading…" : "Select an entry to review."}</p>
  ) : (
    <div class="review-entry">
      {splitOpen && (
        <SplitEditor
          entry={e}
          lines={detail?.splitLines ?? []}
          proposal={detail?.splitProposal}
          onSave={saveSplit}
          onRemove={item.entryType === "split" ? removeSplit : undefined}
          onCancel={() => setSplitOpen(false)}
        />
      )}
      <div class="review-entry-head">
        <div>
          <div class="ri-title">
            {e.counterparty && <span class="ri-payee">{e.counterparty} · </span>}
            {formatDate(e.entryDate)} ·{" "}
            <span class={isDeposit(e) ? "amt-cr" : "amt-dr"}>
              {signedRupee(e.amount, isDeposit(e))} {isDeposit(e) ? "received" : "paid"}
            </span>
          </div>
          <div class="ri-account">
            <span class="ri-account-label">{transferRoute(e, detail?.partner) ? "Transfer" : "Account"}</span>
            <AccountLine e={e} partner={detail?.partner ?? null} />
          </div>
          <div class="hints">
            {e.statementNarration ?? ""}
            {isFromPhone(e) && " · 📱 phone"}
            {e.expense?.givenName && ` · ${e.expense.givenName}`}
            {e.expense?.people && ` · with ${e.expense.people}`}
            {e.expense?.place && ` · for ${e.expense.place}`}
            {e.expense?.category && ` · expense: ${e.expense.category}`}
            {e.expense?.tags && ` #${e.expense.tags}`}
          </div>
        </div>
        <span class="footer-spacer" />
        <span class="pill pill-soft">{TYPE_LABEL[item.entryType]}</span>
        <span class={STATUS_CLASS[item.status]} title={STATUS_TITLE[item.status]}>
          {statusWord(item)}
        </span>
      </div>

      {detail?.partner && <PartnerLine partner={detail.partner} kind={item.entryType} />}

      {typeSlot && !change && (
        <TypeRow
          slot={typeSlot}
          focused={mode === "view" && focus === typeSlot.slot}
          onFocus={() => setFocus(typeSlot.slot)}
          feasible={detail?.feasibleTypes ?? []}
          disabled={busy || locked}
          onKeep={() => acceptTypeKeep(typeSlot)}
          onChange={(t, proposed) => startChange(t, proposed)}
        />
      )}

      {change ? (
        <TypeChangePanel
          change={change}
          disabled={busy}
          onPick={setChangePick}
          onApply={applyChange}
          onCancel={cancel}
        />
      ) : (
        <>
          <h3 class="review-h">Classification</h3>
          <div class="slot-list">{rowSlots.map(renderSlot)}</div>
          {!!detail?.splitLines.length && (
            <table class="split-lines">
              <tbody>
                {detail.splitLines.map((l) => (
                  <tr key={l.id}>
                    <td>
                      {l.linkId != null ? (
                        <>
                          {l.headName ?? "—"} <span class="hints">in {companyName(l.crossPostCompany)} · via {l.ledgerName}</span>
                        </>
                      ) : (
                        l.ledgerName
                      )}
                      {l.note && <span class="hints"> · {l.note}</span>}
                    </td>
                    <td class="num">{l.amount < 0 ? "−" : ""}{rupee(l.amount)}</td>
                  </tr>
                ))}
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
          {e.deleted ? (
            <>
              <span class="hints review-state">Deleted{e.deletedComment ? `: ${e.deletedComment}` : ""}</span>
              <div class="btn-group end">
                <Btn icon="restore" disabled={busy} onClick={restore} title="Restore this entry">
                  Restore
                </Btn>
              </div>
            </>
          ) : e.tallyVoucherId ? (
            <span class="hints review-state">Pushed (voucher {e.tallyVoucherId}) — read-only.</span>
          ) : change ? null : mode === "view" ? (
            <>
              <div class="btn-group">
                <MenuButton
                  label="⋯ More"
                  up
                  align="left"
                  disabled={busy}
                  title="More actions on this entry"
                  items={[
                    { label: "Re-classify", onSelect: rerun, title: "Re-classify the rows not yet reviewed" },
                    ...(splittable
                      ? [
                          {
                            label: item.entryType === "split" ? "Edit split…" : "Split across ledgers…",
                            onSelect: () => setSplitOpen(true),
                            title: "Book parts of this amount to different ledgers (a part can be cross-posted)",
                          },
                        ]
                      : []),
                    {
                      label: "Un-review all",
                      onSelect: () => unreview(null),
                      disabled: !item.slots.some((s) => s.state === "reviewed"),
                      title: "Remove every reviewed mark on this entry",
                    },
                    { label: "Delete entry…", onSelect: remove, danger: true, separator: true, title: "Delete this entry (reason required)" },
                  ]}
                />
                <ChangeTypeMenu
                  current={item.entryType}
                  feasible={detail?.feasibleTypes ?? []}
                  disabled={busy}
                  onChoose={(t) => startChange(t, false)}
                />
              </div>
              <div class="btn-group end">
                <Btn icon="pencil" kbd="E" disabled={busy} onClick={startEdit} title="Edit values (E)">
                  Edit
                </Btn>
                <Btn icon="checkAll" variant="primary" kbd="Shift+Enter" disabled={busy} onClick={acceptAll} title="Accept every remaining value (Shift+Enter)">
                  {busy ? "Saving…" : "Accept all"}
                </Btn>
              </div>
            </>
          ) : (
            <div class="btn-group end">
              <Btn icon="x" kbd="Esc" disabled={busy} onClick={cancel} title="Discard changes (Esc)">
                Cancel
              </Btn>
              <Btn icon="save" variant="primary" disabled={busy} onClick={saveEdit} title="Save the values">
                Save
              </Btn>
            </div>
          )}
        </div>
      </div>
    </div>
  );

  const { statuses: curStatuses } = splitReview(items);
  const curKey = [...curStatuses].sort().join(",");
  const activeTab = TABS.find((t) => [...t.statuses].sort().join(",") === curKey)?.id ?? null;
  const tabCount = (t: (typeof TABS)[number]) =>
    t.statuses.length ? t.statuses.reduce((n, st) => n + count(st as BankReviewStatus), 0) : counts.reduce((n, c) => n + c.count, 0);

  const tabs = (
    <div class="tabs daybook-tabs" role="tablist">
      {TABS.map((t) => (
        <button
          key={t.id}
          role="tab"
          aria-selected={activeTab === t.id}
          class={activeTab === t.id ? "tab active" : "tab"}
          onClick={() => setTab(t.statuses)}
        >
          {t.label} <span class="tab-count">{tabCount(t)}</span>
        </button>
      ))}
      <span class="footer-spacer" />
      <span class="hints" title={`The classifier has learned from ${learned} decision${learned === 1 ? "" : "s"}`}>
        {rows.length < total ? `${rows.length} of ${total}` : total} shown{dateHint && ` · ${dateHint}`}
      </span>
      <div class="segmented view-toggle" role="group" aria-label="View">
        <button class={view === "grid" ? "segmented-item active" : "segmented-item"} onClick={() => setView("grid")} title="One row per entry — accept the easy ones in place">
          Grid
        </button>
        <button class={view === "detail" ? "segmented-item active" : "segmented-item"} onClick={() => setView("detail")} title="List · entry · statement in three columns">
          Detail
        </button>
      </div>
    </div>
  );

  const ledgerCell = (r: LedgerEntryRow, it: BankReviewItem | undefined) => {
    const slot = it?.slots.find((x) => !x.hidden && LEDGER_FIELDS.includes(x.field));
    const ro = r.deleted || !!r.tallyVoucherId;
    if (!slot || !it) {
      const other = (r.debitLocked ? r.creditLedgerName : r.debitLedgerName) ?? null;
      const t = TYPE_LABEL[(it?.entryType ?? r.entryType) as BankEntryType] ?? r.entryType;
      return (
        <span class="dg-ro" title={other ?? undefined}>
          {it?.status === "potential"
            ? "Waiting for the other side"
            : other && r.contraStatus !== "merged"
              ? `${t} · ${other}`
              : t}
        </span>
      );
    }
    const base = slot.field === "cashLedger" ? ledgerOpts[r.company]?.cash : ledgerOpts[r.company]?.ext;
    const sugg = new Map(slot.suggestions.map((c) => [c.id, c]));
    const opts: ComboOption[] = [
      ...slot.suggestions.map((c) => ({ value: c.id, label: c.name, hint: `${Math.round(c.score * 100)}%` })),
      ...(base ?? []).filter((o) => !sugg.has(o.value)),
    ];
    if (slot.currentId && !opts.some((o) => o.value === slot.currentId)) {
      opts.unshift({ value: slot.currentId, label: slot.currentName ?? slot.currentId, hint: null });
    }
    const auto = slot.state === "auto" && slot.currentId;
    return (
      <div class="dg-ledger">
        <Combobox
          options={opts}
          value={slot.currentId ?? ""}
          disabled={ro || rowBusy === r.id}
          placeholder={slot.suggestions.length ? `Suggested: ${slot.suggestions[0].name}` : "Choose ledger…"}
          emptyText="No ledgers cached — refresh"
          onRefresh={() => {
            ledgerAsked.current.delete(r.company);
            fetchLedgers(r.company, false, true).then(() => setRows((x) => [...x]));
          }}
          onChange={(v) => rowLedger(r, slot, v, opts.find((o) => o.value === v)?.label ?? v)}
        />
        {auto && (
          <span
            class="dg-conf"
            title={`Filled in by the classifier · ${Math.round(slot.confidence * 100)}% sure${slot.reason ? `\n${slot.reason}` : ""}`}
            aria-label={`Auto, ${Math.round(slot.confidence * 100)}% confidence`}
          >
            ✦
          </span>
        )}
        {slot.state === "conflict" && (
          <span class="dg-conf warn" title={`Disagrees with the classifier${slot.reason ? `\n${slot.reason}` : ""}`} aria-label="Disagrees with the classifier">
            !
          </span>
        )}
      </div>
    );
  };

  const narrCell = (r: LedgerEntryRow, it: BankReviewItem | undefined) => {
    const slot = it?.slots.find((x) => !x.hidden && x.field === "narration");
    const ro = !slot || r.deleted || !!r.tallyVoucherId;
    const text = slot ? (slot.currentId === "stmt" || !slot.currentId ? "" : slot.currentName ?? "") : r.narration;
    return (
      <div class="dg-narr">
        <input
          key={`${r.id}:${slot?.currentId ?? ""}`}
          type="text"
          class="slot-text"
          defaultValue={text}
          disabled={ro || rowBusy === r.id}
          placeholder={r.statementNarration ? "(statement narration)" : "Narration…"}
          title={r.statementNarration ? `Blank keeps the statement narration: ${r.statementNarration}` : undefined}
          onKeyDown={(ev) => {
            if (ev.ctrlKey && (ev.key === "a" || ev.key === "A")) {
              ev.preventDefault();
              ev.stopPropagation();
              rowSaveAccept(r, ev.target as HTMLInputElement);
            } else if (ev.key === "Enter") {
              ev.preventDefault();
              (ev.target as HTMLInputElement).blur();
            } else if (ev.key === "Escape") {
              (ev.target as HTMLInputElement).value = text;
              (ev.target as HTMLInputElement).blur();
            }
          }}
          onBlur={(ev) => {
            const el = ev.target as HTMLInputElement;
            if (el.dataset.committed) delete el.dataset.committed;
            else if (slot) rowNarration(r, slot, el.value);
          }}
        />
      </div>
    );
  };

  /** The account column: the entry's bank account, or a transfer's route. */
  const accountCell = (r: LedgerEntryRow, partner: LedgerEntryRow | null) => {
    const route = transferRoute(r, partner);
    if (!route) {
      return (
        <div class="dg-acct" title={bankName(r)}>
          {bankName(r)}
        </div>
      );
    }
    const text = `${route.from} → ${route.to}`;
    return (
      <div class="dg-acct dg-route" title={text}>
        <span>{route.from}</span>
        <span class="dg-arrow">→</span>
        <span>{route.to}</span>
      </div>
    );
  };
  const companyCell = (r: LedgerEntryRow, partner: LedgerEntryRow | null) => {
    const route = transferRoute(r, partner);
    const chip = (c: string) => (
      <span class="company-chip" style={`--hue:${companyHue(c)}`} title={companyName(c)}>
        {companyName(c)}
      </span>
    );
    if (!route || route.fromCompany === route.toCompany) return chip(r.company);
    return (
      <div class="dg-co-route" title={`${companyName(route.fromCompany)} → ${companyName(route.toCompany)}`}>
        {chip(route.fromCompany)}
        {chip(route.toCompany)}
      </div>
    );
  };

  const grid = (
    <div class="dg-grid">
      {bulkBar}
      <div class="dg-scroll" ref={scrollRef}>
      <table class="dg-table" style={cols.tableStyle}>
        <colgroup>
          <col class="c-check" />
          <col class="c-date" style={cols.colStyle("date")} />
          <col class="c-acct" style={cols.colStyle("acct")} />
          <col class="c-payee" style={cols.colStyle("payee")} />
          <col class="c-co" style={cols.colStyle("co")} />
          <col class="c-amt" style={cols.colStyle("amt")} />
          <col class="c-ledger" style={cols.colStyle("ledger")} />
          <col class="c-narr" />
          <col class="c-status" style={cols.colStyle("status")} />
          <col class="c-act" />
        </colgroup>
        <thead>
          <tr>
            <th />
            <th>Date{cols.handle("date")}</th>
            <th>Account{cols.handle("acct")}</th>
            <th>Payee{cols.handle("payee")}</th>
            <th>Co.{cols.handle("co")}</th>
            <th class="num">Amount{cols.handle("amt")}</th>
            <th>Ledger{cols.handle("ledger")}</th>
            <th>Narration</th>
            <th>Status{cols.handle("status")}</th>
            <th />
          </tr>
        </thead>
        <tbody ref={view === "grid" ? (listRef as unknown as { current: HTMLTableSectionElement | null }) : undefined}>
          {visible.map((r) => {
            const it = reviewMap[r.id];
            const cr = isDeposit(r);
            const st = it?.status ?? "unclassified";
            const ro = r.deleted || !!r.tallyVoucherId;
            // A folded two-sided transfer: this row leads, `pair` is the other side.
            const pairId = pairs.partnerOf.get(r.id);
            const pair = pairId != null ? rows.find((x) => x.id === pairId) ?? null : null;
            const isSub = pairs.leadOf.has(r.id);
            const folded = !!pair && !expanded.has(r.id);
            const potentialPair = !!pair && it?.status === "potential";
            const routeTo = pair ?? (isSub ? partnerRow(r) : null);
            // Folded: the status (and ✓) are the side that still needs more.
            const shownIt = folded && pair ? moreUrgent(it, reviewMap[pair.id]) : it;
            const actRow = folded && pair && shownIt !== it ? pair : r;
            return (
              <tr
                key={r.id}
                data-entry={r.id}
                tabIndex={r.id === selected ? 0 : -1}
                aria-selected={r.id === selected}
                class={`dg-row dg-st-${st} ${typeRowClass(r.entryType)}${r.id === selected ? " active" : ""}${r.deleted ? " row-skip" : ""}${
                  matchAll || checked.has(r.id) ? " checked" : ""
                }${pair ? " dg-pair" : ""}${isSub ? " dg-sub" : ""}`}
                onClick={() => select(r.id)}
              >
                <td>
                  <input
                    type="checkbox"
                    tabIndex={-1}
                    checked={matchAll || checked.has(r.id)}
                    title="Select for a bulk action (Space)"
                    onClick={(ev) => {
                      ev.stopPropagation();
                      toggleChecked(r.id);
                      if (folded && pair) toggleChecked(pair.id);
                    }}
                  />
                </td>
                <td class="dg-date">{formatDate(r.entryDate)}</td>
                <td class="dg-account">
                  {accountCell(r, routeTo)}
                  {pair && (
                    <button
                      class="dg-pair-toggle"
                      title={
                        expanded.has(r.id)
                          ? "Fold the two sides back into one row"
                          : `One transfer, two statement entries (${companyName(r.company)} and ${companyName(pair.company)}) — show both`
                      }
                      aria-expanded={expanded.has(r.id)}
                      onClick={(ev) => {
                        ev.stopPropagation();
                        toggleExpanded(r.id);
                      }}
                    >
                      ⇄ 2 entries {expanded.has(r.id) ? "▾" : "▸"}
                    </button>
                  )}
                  {isSub && <div class="hints dg-sub-note">other side of the transfer above</div>}
                </td>
                <td class="dg-payee" title={r.statementNarration ?? undefined}>
                  <div class="dg-payee-name">
                    {r.counterparty || r.expense?.givenName || r.narration || "—"}
                    {isFromPhone(r) && (
                      <span class="dg-phone" title="Details from the phone">
                        📱{r.expense?.givenName && r.expense.givenName !== r.counterparty ? ` ${r.expense.givenName}` : ""}
                      </span>
                    )}
                  </div>
                  <div class="dg-raw">
                    {r.expense?.people && <span class="dg-people" title="Who it was with, from the phone">👥 {r.expense.people} · </span>}
                    {r.expense?.place && <span class="dg-people" title="The family place it was for, from the phone">📍 {r.expense.place} · </span>}
                    {r.statementNarration ?? ""}
                  </div>
                </td>
                <td>{folded ? companyCell(r, pair) : companyCell(r, routeTo)}</td>
                {folded || r.contraStatus === "merged" || r.contraStatus === "cash" ? (
                  <td class="num amt-tr" title="Moved between your own accounts">⇄ {rupee(r.amount)}</td>
                ) : (
                  <td class={`num ${cr ? "amt-cr" : "amt-dr"}`}>{signedRupee(r.amount, cr)}</td>
                )}
                <td>
                  {potentialPair && folded && pair ? (
                    <button
                      class="dg-link"
                      disabled={ro || rowBusy === r.id}
                      onClick={(ev) => {
                        ev.stopPropagation();
                        rowLink(r, pair);
                      }}
                      title={`Both sides are imported — link them as one ${
                        pair.company === r.company ? "contra" : "fund transfer"
                      }`}
                    >
                      Link as {pair.company === r.company ? "contra" : "fund transfer"}
                    </button>
                  ) : (
                    ledgerCell(r, it)
                  )}
                </td>
                <td>{narrCell(r, it)}</td>
                <td>
                  <span class={STATUS_CLASS[shownIt?.status ?? st]} title={STATUS_TITLE[shownIt?.status ?? st]}>
                    {statusWord(shownIt)}
                  </span>
                </td>
                <td class="dg-act">
                  {!ro && shownIt && !potentialPair && (shownIt.status === "toReview" || shownIt.status === "toAssign" || shownIt.status === "potential") && (
                    needsOpen(shownIt) ? (
                      <button class="link-btn" onClick={(ev) => { ev.stopPropagation(); openDrawer(actRow.id); }} title="Needs a decision — open (Enter)">
                        Open
                      </button>
                    ) : (
                      <button
                        class="dg-accept"
                        disabled={rowBusy === actRow.id || !rowAcceptable(shownIt)}
                        onClick={(ev) => {
                          ev.stopPropagation();
                          rowAccept(actRow);
                        }}
                        title={rowAcceptable(shownIt) ? "Accept (A)" : "Choose the ledger first (L)"}
                      >
                        ✓
                      </button>
                    )
                  )}
                  <button
                    class="icon-btn dg-open"
                    title="Open the entry (Enter)"
                    onClick={(ev) => {
                      ev.stopPropagation();
                      openDrawer(r.id);
                    }}
                  >
                    ⋯
                  </button>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
      {rows.length === 0 && (
        <p class="placeholder review-empty">{loading ? "Classifying…" : "Nothing matches the filter — all caught up?"}</p>
      )}
      {rows.length < total && <p class="hints review-more">{loading ? "Loading…" : `${total - rows.length} more — scroll`}</p>}
      </div>
    </div>
  );

  const drawerPane = drawer && e ? (
    <aside class={pinned ? "dg-drawer pinned" : "dg-drawer"} aria-label="Entry">
      <div class="dg-drawer-head">
        <button class="icon-btn" title="Previous entry (PgUp)" disabled={busy || mode !== "view" || !!change} onClick={() => move(-1, "slot")}>
          ↑
        </button>
        <button class="icon-btn" title="Next entry (PgDn)" disabled={busy || mode !== "view" || !!change} onClick={() => move(1, "slot")}>
          ↓
        </button>
        <span class="footer-spacer" />
        <label class="inline-check" title="Keep the drawer beside the grid instead of over it">
          <input type="checkbox" checked={pinned} onChange={() => setPinned(!pinned)} /> Pinned beside
        </label>
        <button class="icon-btn" title="Close (Esc)" onClick={closeDrawer}>
          ✕
        </button>
      </div>
      <div class="dg-drawer-body">
        {detailView}
        <details class="dg-source" open={sourceOpen} onToggle={(ev) => setSourceOpen((ev.target as HTMLDetailsElement).open)}>
          <summary>Statement row &amp; similar past decisions</summary>
          {sourceOpen && (
            <BankSourcePanel
              entryId={e.id}
              partnerId={detail?.partner?.id ?? null}
              version={learnVersion}
              onOpen={(id) => rows.some((r) => r.id === id) && select(id)}
            />
          )}
        </details>
      </div>
    </aside>
  ) : null;

  return (
    <section class="import-screen classify-trades classify-bank" ref={rootRef} tabIndex={-1} onKeyDown={onKeyDown}>
      <h2 class="screen-title">Daybook</h2>
      <QueryBar
        items={items}
        onItemsChange={setItems}
        ctx={ctx}
        recent={recent}
        starred={starred}
        onApplySaved={setItems}
        onToggleStar={(it) => saved.toggleStar(it).then(setStarred).catch(() => {})}
        onRemoveSaved={(it) =>
          saved
            .removeSaved(it)
            .then(({ recent: r, starred: s }) => {
              setRecent(r);
              setStarred(s);
            })
            .catch(() => {})
        }
        onInputFocus={clearRecordTimer}
        onInputBlur={onFilterBlur}
        extraTerms={REVIEW_TERMS}
      />
      {tabs}
      {view === "grid" ? (
        <div class={`dg-wrap${drawerPane ? (pinned ? " with-pinned" : " with-drawer") : ""}`}>
          {(error || notice) && !drawer && (
            // Floats over the grid (never pushes the table down); a notice fades on its own.
            <div
              class={`dg-toast${error ? " err" : notice === stickyNotice.current ? " warn" : ""}`}
              role={error ? "alert" : "status"}
            >
              <span>{error ?? notice}</span>
              {!error && undoLabel && (
                <button class="dg-undo" title={`Undo: ${undoLabel} (Ctrl+Z)`} onClick={undo} disabled={busy}>
                  ↶ Undo
                </button>
              )}
              <button
                class="icon-btn"
                title="Dismiss"
                onClick={() => {
                  setError(null);
                  setNotice(null);
                }}
              >
                ✕
              </button>
            </div>
          )}
          {grid}
          {drawerPane}
        </div>
      ) : (
        <ReviewLayout
          storageKey="classifyBank.layout"
          list={list}
          detail={detailView}
          source={
            e
              ? {
                  title: "Statement row",
                  content: () => (
                    <BankSourcePanel
                      entryId={e.id}
                      partnerId={detail?.partner?.id ?? null}
                      version={learnVersion}
                      onOpen={(id) => rows.some((r) => r.id === id) && select(id)}
                    />
                  ),
                }
              : null
          }
        />
      )}
      {bulkModal === "ledger" && (
        <BulkLedgerModal
          count={bulkCount}
          companies={bulkCompanies}
          busy={busy}
          onApply={(ledgerId, name) => runBulk({ kind: "setLedger", ledgerId }, `Set ledger ${name}`)}
          onClose={() => setBulkModal(null)}
        />
      )}
      {bulkModal === "link" && linkPair && (
        <LinkTransferModal
          a={linkPair[0]}
          b={linkPair[1]}
          busy={busy}
          error={error}
          onApply={runLink}
          onClose={() => setBulkModal(null)}
        />
      )}
      {bulkModal === "crossPost" && (
        <BulkCrossPostModal
          count={bulkCount}
          companies={bulkCompanies}
          busy={busy}
          onApply={(company, pair, head) => runBulk({ kind: "crossPost", company, pair, head }, `Cross-post to ${companyName(company)}`)}
          onClose={() => setBulkModal(null)}
        />
      )}
      {bulkModal === "narration" && (
        <BulkNarrationModal
          count={bulkCount}
          busy={busy}
          loadIds={bulkIds}
          onApply={(segments, blankMissing) => runBulk({ kind: "setNarration", segments, blankMissing }, "Set narration")}
          onClose={() => setBulkModal(null)}
        />
      )}
    </section>
  );
}

/** One status word per entry (Needs ledger / Check / Waiting / Done …). */
function ReviewTags({ item }: { item?: BankReviewItem }) {
  if (!item) return null;
  return (
    <span class={STATUS_CLASS[item.status]} title={STATUS_TITLE[item.status]}>
      {statusWord(item)}
    </span>
  );
}

/** The type row: shown when the classifier proposes a change (Keep / Change
 *  chips), or when the type is the only thing left to confirm. */
function TypeRow({
  slot,
  focused,
  onFocus,
  feasible,
  disabled,
  onKeep,
  onChange,
}: {
  slot: ReviewSlot;
  focused: boolean;
  onFocus: () => void;
  feasible: BankEntryType[];
  disabled: boolean;
  onKeep: () => void;
  onChange: (t: BankEntryType, proposed: boolean) => void;
}) {
  const current = (slot.currentId ?? "normal") as BankEntryType;
  const proposed = slot.state === "conflict" ? (slot.assignedId as BankEntryType | null) : null;
  // "Cross-posting → Company B": the backend names where a change goes.
  const proposedLabel = proposed ? slot.assignedName ?? TYPE_LABEL[proposed] : "";
  return (
    <div class="slot-row type-row" data-slot={slot.slot} tabIndex={focused ? 0 : -1} onFocusCapture={onFocus}>
      <div class="slot-label">Transaction type</div>
      <div class="slot-value">
        <span class="slot-current">{TYPE_LABEL[current]}</span>
        {proposed ? (
          <span class="badge badge-conflict" title={slot.reason ?? ""}>
            classifier suggests {proposedLabel} · {Math.round(slot.confidence * 100)}%
          </span>
        ) : (
          <span class="badge badge-auto">confirm</span>
        )}
      </div>
      <div class="slot-actions" />
      <div class="slot-chips">
        <div class="chips" role="group" aria-label="Type">
          <button type="button" class="chip chip-keep" disabled={disabled} onClick={onKeep} title="Keep the current type (1)">
            <span class="chip-key">1</span>
            <span class="chip-name">Keep {TYPE_LABEL[current]}</span>
          </button>
          {proposed && (
            <button
              type="button"
              class="chip"
              disabled={disabled}
              onClick={() => onChange(proposed, true)}
              title={`${slot.reason ?? ""} (2)`}
            >
              <span class="chip-key">2</span>
              <span class="chip-name">Change to {proposedLabel}</span>
            </button>
          )}
          {feasible
            .filter((t) => t !== current && t !== proposed)
            .map((t) => (
              <button type="button" key={t} class="chip chip-soft" disabled={disabled} onClick={() => onChange(t, false)}>
                <span class="chip-name">{TYPE_LABEL[t]}…</span>
              </button>
            ))}
        </div>
      </div>
    </div>
  );
}

/** "Change type…": the user's own type change (the feasible types only). */
function ChangeTypeMenu({
  current,
  feasible,
  disabled,
  onChoose,
}: {
  current: BankEntryType;
  feasible: BankEntryType[];
  disabled: boolean;
  onChoose: (t: BankEntryType) => void;
}) {
  const others = feasible.filter((t) => t !== current);
  if (!others.length) return null;
  return (
    <MenuButton
      label="Change type ▾"
      up
      align="left"
      disabled={disabled}
      title="Change the transaction type"
      items={others.map((t) => ({ label: TYPE_LABEL[t], onSelect: () => onChoose(t) }))}
    />
  );
}

/** The rows a type change needs, pre-decided; one Convert applies it. */
function TypeChangePanel({
  change,
  disabled,
  onPick,
  onApply,
  onCancel,
}: {
  change: TypeChange;
  disabled: boolean;
  onPick: (slot: string, value: string, chip: boolean) => void;
  onApply: () => void;
  onCancel: () => void;
}) {
  const optsOf = (slot: string) => change.opts.options.find((o) => o.slot === slot)?.options ?? [];
  return (
    <div class="type-change">
      <h3 class="review-h">Change to {TYPE_LABEL[change.target]}</h3>
      {change.opts.slots.length === 0 && <p class="hints">Nothing else is needed for this type.</p>}
      <div class="slot-list">
        {change.opts.slots.map((s) => {
          const opts = optsOf(s.slot).map((o) => ({ value: o.id, label: o.name }));
          return (
            <div class="slot-row" key={s.slot}>
              <div class="slot-label">
                {s.label}
                {s.required && <span class="req"> *</span>}
              </div>
              <div class="slot-value">
                <Combobox
                  options={opts}
                  value={change.picks[s.slot] ?? ""}
                  onChange={(v) => onPick(s.slot, v, false)}
                  placeholder={opts.length ? "Type to filter…" : "nothing to choose"}
                  disabled={disabled || !opts.length}
                  emptyText="No options"
                />
                {s.assignedId && change.picks[s.slot] === s.assignedId && (
                  <span class="badge badge-auto" title={s.reason ?? ""}>
                    suggested · {Math.round(s.confidence * 100)}%
                  </span>
                )}
              </div>
              <div class="slot-actions" />
              <div class="slot-chips">
                <SuggestionChips
                  suggestions={s.suggestions}
                  currentId={change.picks[s.slot]}
                  disabled={disabled}
                  onPick={(c) => onPick(s.slot, c.id, true)}
                />
                {!s.suggestions.length && s.reason && <span class="slot-note">{s.reason}</span>}
              </div>
            </div>
          );
        })}
      </div>
      <div class="btn-group end">
        <Btn icon="x" kbd="Esc" disabled={disabled} onClick={onCancel} title="Keep the current type (Esc)">
          Cancel
        </Btn>
        <Btn icon="check" variant="primary" kbd="Enter" disabled={disabled} onClick={onApply} title="Apply the type change">
          Convert
        </Btn>
      </div>
    </div>
  );
}

/** The other side of a transfer / the cross-posting's mirror / the merged
 *  contra's other account. */
/** The entry's account (company + bank ledger), or a transfer's from → to. */
function AccountLine({ e, partner }: { e: LedgerEntryRow; partner: LedgerEntryRow | null }) {
  const chip = (c: string) => (
    <span class="company-chip" style={`--hue:${companyHue(c)}`}>
      {companyName(c)}
    </span>
  );
  const route = transferRoute(e, partner);
  if (!route) {
    return (
      <span>
        {chip(e.company)} <strong>{bankName(e)}</strong>
      </span>
    );
  }
  return (
    <span>
      {chip(route.fromCompany)} <strong>{route.from}</strong> → {route.toCompany !== route.fromCompany && <>{chip(route.toCompany)} </>}
      <strong>{route.to}</strong>
    </span>
  );
}

function PartnerLine({ partner, kind }: { partner: LedgerEntryRow; kind: BankEntryType }) {
  const what =
    kind === "crossPosting" ? "Booked in" : kind === "fundTransfer" ? "Other side" : kind === "contra" ? "Merged with" : "Linked";
  // A statement-side partner names its account; a mirror (cross-posting) its ledgers.
  const ledgers = partner.isMirror
    ? [partner.debitLedgerName, partner.creditLedgerName].filter(Boolean).join(" ↔ ")
    : bankName(partner);
  return (
    <p class="hints partner-line">
      {what}:{" "}
      <span class="company-chip" style={`--hue:${companyHue(partner.company)}`}>
        {companyName(partner.company)}
      </span>{" "}
      {ledgers || "—"} · {formatDate(partner.entryDate)}
    </p>
  );
}

/** The bulk bar over the list: select loaded / all matching, and the actions. */
function BulkBar(p: {
  count: number;
  total: number;
  loaded: number;
  allLoaded: boolean;
  matchAll: boolean;
  busy: boolean;
  onToggleLoaded: () => void;
  onMatchAll: () => void;
  onClear: () => void;
  onAccept: () => void;
  onLedger: () => void;
  onNarration: () => void;
  onCrossPost: () => void;
  onRegular: () => void;
  onDelete: () => void;
  onRestore: () => void;
  /** Take back the reviews of the ticked entries (an older selection; Ctrl+Z
   *  covers only the latest action). */
  onUnreview: () => void;
  /** Set with exactly two entries ticked: link them as one transfer. */
  onLink: (() => void) | null;
}) {
  return (
    <div class={`bank-bulk${p.count ? " on" : ""}`}>
      <label class="bank-bulk-all" title={p.allLoaded || p.matchAll ? "Clear the selection" : "Select every loaded entry"}>
        <input type="checkbox" checked={p.allLoaded || p.matchAll} onChange={p.onToggleLoaded} />
        {p.count ? <span class="bulk-count">{p.count} selected</span> : <span class="hints">Select…</span>}
      </label>
      {p.count > 0 && (
        <>
          {!p.matchAll && p.allLoaded && p.total > p.loaded && (
            <button type="button" class="link-btn" onClick={p.onMatchAll}>
              Select all {p.total} matching
            </button>
          )}
          <span class="footer-spacer" />
          {p.onLink && (
            <button
              type="button"
              class="ghost"
              disabled={p.busy}
              onClick={p.onLink}
              title="Link these two entries as one contra / fund transfer (they must be exact opposites)"
            >
              ⇄ Link as transfer…
            </button>
          )}
          <button type="button" class="ghost" disabled={p.busy} onClick={p.onAccept} title="Accept every acceptable row of each selected entry">
            ✓ Accept all
          </button>
          <button type="button" class="ghost" disabled={p.busy} onClick={p.onLedger} title="Set the counterpart / cash ledger">
            Set ledger…
          </button>
          <button type="button" class="ghost" disabled={p.busy} onClick={p.onNarration} title="Set an @mention narration template">
            Set narration…
          </button>
          <MenuButton
            label="More ▾"
            disabled={p.busy}
            title="More bulk actions"
            className="ghost"
            items={[
              { label: "Cross-post…", onSelect: p.onCrossPost },
              { label: "Convert to regular", onSelect: p.onRegular },
              { label: "↺ Un-review", onSelect: p.onUnreview },
              { label: "Restore", onSelect: p.onRestore },
              { label: "Delete…", onSelect: p.onDelete, danger: true, separator: true },
            ]}
          />
          <button type="button" class="template-x" onClick={p.onClear} title="Clear the selection">
            ✕
          </button>
        </>
      )}
    </div>
  );
}

/** How far apart the two sides of a hand-linked transfer may be dated (a card
 *  payment shows up a day or two late) — mirrors `store::MANUAL_LINK_MAX_DAYS`. */
const MANUAL_LINK_MAX_DAYS = 2;

/** The bank account an imported entry belongs to (its locked side). */
function bankOf(r: LedgerEntryRow): { guid: string | null; name: string | null } {
  return r.debitLocked
    ? { guid: r.debitLedgerGuid, name: r.debitLedgerName }
    : { guid: r.creditLedgerGuid, name: r.creditLedgerName };
}

/** Why two entries are not perfect opposites, or null when they are. The
 *  backend checks the same (and more — pushed, already linked, split). */
export function linkProblem(a: LedgerEntryRow, b: LedgerEntryRow): string | null {
  if (a.amount !== b.amount) return `the amounts differ (${rupee(a.amount)} vs ${rupee(b.amount)})`;
  const days = Math.abs(Date.parse(a.entryDate) - Date.parse(b.entryDate)) / 86_400_000;
  if (days > MANUAL_LINK_MAX_DAYS)
    return `the dates are ${Math.round(days)} days apart (${formatDate(a.entryDate)} vs ${formatDate(b.entryDate)}) — at most ${MANUAL_LINK_MAX_DAYS} allowed`;
  if (a.debitLocked === b.debitLocked) return "both are " + (a.debitLocked ? "deposits" : "withdrawals") + " — one must be a withdrawal and the other a deposit";
  const ba = bankOf(a).guid;
  if (ba && ba === bankOf(b).guid) return "both are in the same account";
  return null;
}

/** "Link as transfer": two ticked entries the importer missed become one
 *  contra (same company) or fund transfer (across companies, through a
 *  linked pair). Only a perfect opposite links. */
function LinkTransferModal(p: {
  a: LedgerEntryRow;
  b: LedgerEntryRow;
  busy: boolean;
  error: string | null;
  onApply: (pairGuid: string | null) => void;
  onClose: () => void;
}) {
  const contra = p.a.company === p.b.company;
  const problem = linkProblem(p.a, p.b);
  const [links, setLinks] = useState<IntercompanyLink[] | null>(contra ? [] : null);
  const [pair, setPair] = useState("");
  useEffect(() => {
    if (contra) return;
    listIntercompanyLinks()
      .then((ls) => setLinks(ls))
      .catch(() => setLinks([]));
  }, [contra]);
  // Our half (the withdrawal side's company) of each link joining the two.
  const pairs = (links ?? [])
    .filter((l) => (l.companyA === p.a.company && l.companyB === p.b.company) || (l.companyB === p.a.company && l.companyA === p.b.company))
    .map((l) =>
      l.companyA === p.a.company
        ? { own: l.ledgerAGuid, label: `${l.ledgerAName} ⇄ ${l.ledgerBName}` }
        : { own: l.ledgerBGuid, label: `${l.ledgerBName} ⇄ ${l.ledgerAName}` }
    );
  useEffect(() => {
    if (pairs.length === 1) setPair(pairs[0].own);
  }, [pairs.length]);
  const noLink = !contra && links !== null && pairs.length === 0;
  const ready = !problem && !p.busy && (contra || (pair !== "" && !noLink));
  const side = (r: LedgerEntryRow) => (
    <tr>
      <td>{formatDate(r.entryDate)}</td>
      <td>{bankOf(r).name ?? "—"}</td>
      <td>{companyName(r.company)}</td>
      <td class={r.debitLocked ? "num amt-cr" : "num amt-dr"}>{signedRupee(r.amount, r.debitLocked)}</td>
      <td class="small">{r.narration || (r.statementNarration ?? "")}</td>
    </tr>
  );
  return (
    <Modal
      open
      title={contra ? "Link as contra" : "Link as fund transfer"}
      onCancel={p.onClose}
      footer={
        <>
          <button class="ghost" onClick={p.onClose} disabled={p.busy}>
            Cancel
          </button>
          <button class="primary" disabled={!ready} onClick={() => p.onApply(contra ? null : pair)}>
            {p.busy ? "Linking…" : "Link"}
          </button>
        </>
      }
    >
      <p class="placeholder small">
        {contra
          ? `Both accounts are in one company: the two entries merge into one contra voucher, dated ${formatDate(p.a.entryDate)} (the withdrawal).`
          : "The accounts are in different companies: both entries stay, cross-linked, each booked to its half of the linked pair."}{" "}
        Either entry may have been imported as a normal transaction or left waiting for its other side.
      </p>
      <table class="txn-table link-pair">
        <tbody>
          {side(p.a)}
          {side(p.b)}
        </tbody>
      </table>
      {problem && <p class="error">Can't link: {problem}.</p>}
      {!problem && noLink && (
        <p class="error">
          {companyName(p.a.company)} and {companyName(p.b.company)} have no intercompany link. Add one in Settings › Intercompany accounts.
        </p>
      )}
      {!problem && !contra && pairs.length > 1 && (
        <label class="bulk-field">
          Linked pair
          <select value={pair} onChange={(ev) => setPair((ev.target as HTMLSelectElement).value)}>
            <option value="">Choose…</option>
            {pairs.map((x) => (
              <option key={x.own} value={x.own}>
                {x.label}
              </option>
            ))}
          </select>
        </label>
      )}
      {p.error && <p class="error">{p.error}</p>}
    </Modal>
  );
}

/** Bulk "Cross-post": booked under another company through a linked pair,
 *  with the external head there. The selection's company decides the links;
 *  entries of another company (or not normal) are skipped. */
function BulkCrossPostModal(p: {
  count: number;
  companies: string[];
  busy: boolean;
  onApply: (company: string, pair: string, head: string) => void;
  onClose: () => void;
}) {
  const [source, setSource] = useState(p.companies[0] ?? "");
  const [links, setLinks] = useState<IntercompanyLink[]>([]);
  const [target, setTarget] = useState("");
  const [pair, setPair] = useState("");
  const [heads, setHeads] = useState<ComboOption[]>([]);
  const [head, setHead] = useState("");
  useEffect(() => {
    listIntercompanyLinks().then(setLinks).catch(() => {});
  }, []);
  // Our half of each link touching the source company, with the other side.
  const mine = links
    .filter((l) => l.companyA === source || l.companyB === source)
    .map((l) =>
      l.companyA === source
        ? { own: l.ledgerAGuid, ownName: l.ledgerAName, other: l.companyB, otherName: l.ledgerBName }
        : { own: l.ledgerBGuid, ownName: l.ledgerBName, other: l.companyA, otherName: l.ledgerAName }
    );
  const targets = Array.from(new Set(mine.map((m) => m.other)));
  const pairs = mine.filter((m) => m.other === target);
  useEffect(() => {
    setPair(pairs.length === 1 ? pairs[0].own : "");
    setHead("");
    if (!target) return setHeads([]);
    let live = true;
    fetchLedgers(target, false, false)
      .then((r) => {
        if (!live) return;
        setHeads(r.ledgers.filter((l) => !l.isBank && !l.isCash && l.linkGroup == null).map((l) => ({ value: l.guid, label: l.name })));
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [target, source, links.length]);
  return (
    <Modal
      open
      title={`Cross-post · ${p.count} selected`}
      onCancel={p.onClose}
      footer={
        <>
          <button class="ghost" onClick={p.onClose} disabled={p.busy}>
            Cancel
          </button>
          <button class="primary" disabled={p.busy || !target || !pair || !head} onClick={() => p.onApply(target, pair, head)}>
            {p.busy ? "Applying…" : "Apply"}
          </button>
        </>
      }
    >
      <p class="placeholder small">
        Book the selected normal entries under another company: a mirror entry there, through a linked family-loan / add-on pair, to
        the head you choose. Entries of another company or type are skipped.
      </p>
      {p.companies.length > 1 && (
        <label class="bulk-field">
          Entries of
          <select value={source} onChange={(ev) => setSource((ev.target as HTMLSelectElement).value)}>
            {p.companies.map((c) => (
              <option key={c} value={c}>
                {companyName(c)}
              </option>
            ))}
          </select>
        </label>
      )}
      <label class="bulk-field">
        Cross-post to
        <select value={target} onChange={(ev) => setTarget((ev.target as HTMLSelectElement).value)}>
          <option value="">{targets.length ? "— company —" : "no linked companies"}</option>
          {targets.map((c) => (
            <option key={c} value={c}>
              {companyName(c)}
            </option>
          ))}
        </select>
      </label>
      {target && (
        <label class="bulk-field">
          Linked pair
          <select value={pair} onChange={(ev) => setPair((ev.target as HTMLSelectElement).value)}>
            <option value="">— pair —</option>
            {pairs.map((m) => (
              <option key={m.own} value={m.own}>
                {m.ownName} ↔ {m.otherName}
              </option>
            ))}
          </select>
        </label>
      )}
      {target && (
        <label class="bulk-field">
          Head in {companyName(target)}
          <Combobox options={heads} value={head} onChange={setHead} placeholder="External ledger…" emptyText="No ledgers cached" />
        </label>
      )}
    </Modal>
  );
}

/** Bulk "Set ledger": a normal entry's counterpart, a cash contra's cash
 *  ledger; entries of other companies (or other types) are skipped. */
function BulkLedgerModal(p: {
  count: number;
  companies: string[];
  busy: boolean;
  onApply: (ledgerId: string, name: string) => void;
  onClose: () => void;
}) {
  const [company, setCompany] = useState(p.companies[0] ?? "");
  const [options, setOptions] = useState<ComboOption[]>([]);
  const [ledger, setLedger] = useState("");
  useEffect(() => {
    setLedger("");
    if (!company) return setOptions([]);
    let live = true;
    fetchLedgers(company, false, false)
      .then((r) => {
        if (!live) return;
        const ext = r.ledgers.filter((l) => !l.isBank && !l.isCash && l.linkGroup == null);
        const cash = r.ledgers.filter((l) => l.isCash);
        setOptions([
          ...ext.map((l) => ({ value: l.guid, label: l.name })),
          ...cash.map((l) => ({ value: l.guid, label: l.name, hint: "cash" })),
        ]);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [company]);
  const name = options.find((o) => o.value === ledger)?.label ?? "";
  return (
    <Modal
      open
      title={`Set ledger · ${p.count} selected`}
      onCancel={p.onClose}
      footer={
        <>
          <button class="ghost" onClick={p.onClose} disabled={p.busy}>
            Cancel
          </button>
          <button class="primary" disabled={p.busy || !ledger} onClick={() => p.onApply(ledger, name)}>
            {p.busy ? "Applying…" : "Apply"}
          </button>
        </>
      }
    >
      <p class="placeholder small">
        Sets the counterpart of normal entries (an external ledger) or the cash ledger of cash contras. Entries of another company or
        type are skipped.
      </p>
      {p.companies.length > 1 && (
        <label class="bulk-field">
          Company
          <select value={company} onChange={(ev) => setCompany((ev.target as HTMLSelectElement).value)}>
            {p.companies.map((c) => (
              <option key={c} value={c}>
                {companyName(c)}
              </option>
            ))}
          </select>
        </label>
      )}
      <Combobox options={options} value={ledger} onChange={setLedger} placeholder="Ledger…" emptyText="No ledgers cached for this company" />
    </Modal>
  );
}

/** Bulk "Set narration": an @mention template, rendered per entry (entries
 *  missing a merged field are skipped); it is learned as a template. */
function BulkNarrationModal(p: {
  count: number;
  busy: boolean;
  /** The entries it will apply to (for the live preview). */
  loadIds: () => Promise<number[]>;
  onApply: (segments: NarrationSegment[], blankMissing: boolean) => void;
  onClose: () => void;
}) {
  const [segments, setSegments] = useState<NarrationSegment[]>([]);
  const [fields, setFields] = useState<string[]>(DERIVED_FIELDS);
  const [templates, setTemplates] = useState<SavedTemplate[]>([]);
  const [blankMissing, setBlankMissing] = useState(false);
  const [ids, setIds] = useState<number[] | null>(null);
  const [preview, setPreview] = useState<BankNarrationPreview | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);
  useEffect(() => {
    narrationFieldOptions()
      .then((f) => setFields([...DERIVED_FIELDS, ...f.filter((x) => !DERIVED_FIELDS.some((d) => d.toLowerCase() === x.toLowerCase()))]))
      .catch(() => {});
    loadTemplates().then(setTemplates).catch(() => {});
    p.loadIds()
      .then(setIds)
      .catch((e) => setPreviewError(String(e)));
  }, []);
  const segs = normalizeSegments(segments);
  const segsKey = templateKey(segs);
  const hasField = segs.some((s) => s.field != null);
  // What each entry would get, re-read as the template changes (debounced).
  useEffect(() => {
    if (!ids || !segs.length) {
      setPreview(null);
      return;
    }
    let live = true;
    const t = setTimeout(() => {
      bankNarrationPreview(ids, segs, blankMissing)
        .then((r) => {
          if (!live) return;
          setPreview(r);
          setPreviewError(null);
        })
        .catch((e) => live && setPreviewError(String(e)));
    }, 250);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [ids, segsKey, blankMissing]);
  const nothingToSet = preview != null && preview.ready === 0;
  return (
    <Modal
      open
      title={`Set narration · ${p.count} selected`}
      onCancel={p.onClose}
      footer={
        <>
          <button class="ghost" onClick={p.onClose} disabled={p.busy}>
            Cancel
          </button>
          <button
            class="primary"
            disabled={p.busy || segs.length === 0 || nothingToSet}
            title={nothingToSet ? "No selected entry would get a narration — see above" : undefined}
            onClick={() => p.onApply(segs, blankMissing)}
          >
            {p.busy ? "Applying…" : preview && preview.ready > 0 && preview.ready < preview.total ? `Apply to ${preview.ready}` : "Apply"}
          </button>
        </>
      }
    >
      <p class="placeholder small">
        Type the narration; @ merges a column or a derived field (@Counterparty, @Month…), filled in per entry.
      </p>
      <MentionInput fields={fields} value={segments} onChange={setSegments} placeholder="Narration — type, @ to merge a field…" />
      {hasField && (
        <label class="narr-blank">
          <input type="checkbox" checked={blankMissing} onChange={(e) => setBlankMissing((e.target as HTMLInputElement).checked)} />{" "}
          Leave an empty field blank instead of skipping the entry
        </label>
      )}
      {previewError && <p class="error small">{previewError}</p>}
      {preview && <NarrationPreviewBox preview={preview} blankMissing={blankMissing} />}
      <div class="template-row">
        <button class="ghost" disabled={segs.length === 0} title="Save this template" onClick={() => saveTemplate(segments).then(setTemplates).catch(() => {})}>
          ☆ Save
        </button>
        {templates.map((t, i) => (
          <span class="template-pill" key={i}>
            <button class="link-btn" onClick={() => setSegments(t.segments)}>
              {templateLabel(t.segments)}
            </button>
            <button class="template-x" title="Remove" onClick={() => removeTemplate(t.segments).then(setTemplates).catch(() => {})}>
              ✕
            </button>
          </span>
        ))}
      </div>
    </Modal>
  );
}

/** "Sets 8 of 12 · @Remarks is empty on 4 (skipped)" + a few rendered samples. */
function NarrationPreviewBox({ preview, blankMissing }: { preview: BankNarrationPreview; blankMissing: boolean }) {
  const { total, ready, readOnly, missing, samples } = preview;
  const entries = (n: number) => `${n} entr${n === 1 ? "y" : "ies"}`;
  const warn = ready < total;
  return (
    <div class={`narr-preview${ready === 0 ? " none" : warn ? " warn" : ""}`}>
      <div class="narr-preview-head">
        {ready === total ? `Sets the narration on all ${entries(total)}.` : `Sets the narration on ${ready} of ${entries(total)}.`}
        {missing.map((g) => (
          <div key={g.field}>
            @{g.field} is empty on {entries(g.count)}
            {blankMissing ? " — left blank there." : " — skipped (tick the box above to leave it blank)."}
          </div>
        ))}
        {readOnly > 0 && <div>{entries(readOnly)} pushed or deleted — skipped.</div>}
      </div>
      <ul class="narr-samples">
        {samples.map((s) => (
          <li key={s.entryId}>
            <span class="narr-src" title={s.particulars}>
              {s.particulars || "—"}
            </span>
            <span class="narr-arrow">→</span>
            {s.text != null ? (
              <span class="narr-text">{s.text}</span>
            ) : (
              <span class="narr-skip">skipped — {s.missing.map((m) => `@${m}`).join(", ") || "narration"} empty</span>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}

/** The source column: the original statement row and expense row, and the
 *  similar past decisions behind the suggestions. */
function BankSourcePanel({
  entryId,
  partnerId,
  version,
  onOpen,
}: {
  entryId: number;
  partnerId: number | null;
  version: number;
  onOpen: (id: number) => void;
}) {
  const [d, setD] = useState<EntryDetail | null>(null);
  const [pd, setPd] = useState<EntryDetail | null>(null);
  useEffect(() => {
    setPd(null);
    if (partnerId == null) return;
    let live = true;
    entryDetail(partnerId)
      .then((x) => live && setPd(x))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [partnerId]);
  const [similar, setSimilar] = useState<SlotNeighbours[] | null>(null);
  useEffect(() => {
    let live = true;
    entryDetail(entryId)
      .then((x) => live && setD(x))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [entryId]);
  useEffect(() => {
    let live = true;
    bankSimilarDecisions(entryId)
      .then((x) => live && setSimilar(x))
      .catch(() => live && setSimilar([]));
    return () => {
      live = false;
    };
  }, [entryId, version]);
  const grid = (title: string, cols: { key: string; value: string }[]) =>
    cols.length > 0 && (
      <div class="detail-block">
        <h4 class="detail-h">{title}</h4>
        <dl class="detail-cols">
          {cols.map((c, i) => (
            <div class="detail-col" key={i}>
              <dt>{c.key}</dt>
              <dd>{c.value || "—"}</dd>
            </div>
          ))}
        </dl>
      </div>
    );
  const accountBlock = (x: EntryDetail, title: string) =>
    (x.account || x.statement) && (
      <div class="detail-block source-account">
        <h4 class="detail-h">{title}</h4>
        {x.account && (
          <p>
            <span class="company-chip" style={`--hue:${companyHue(x.account.company)}`}>
              {companyName(x.account.company)}
            </span>{" "}
            <strong>{refAccount(x.account)}</strong> ·{" "}
            <span class={x.account.direction === "cr" ? "amt-cr" : "amt-dr"}>
              {signedRupee(x.account.amount, x.account.direction === "cr")}
            </span>{" "}
            · {formatDate(x.account.entryDate)}
          </p>
        )}
        {x.statement ? (
          <p class="hints">
            Statement {x.statement.fileName || "—"}
            {x.statement.fromDate && x.statement.toDate
              ? ` · ${formatDate(x.statement.fromDate)} – ${formatDate(x.statement.toDate)}`
              : ""}
          </p>
        ) : (
          <p class="hints">Generated entry (no statement of its own)</p>
        )}
      </div>
    );
  const body = useMemo(
    () =>
      d && (
        <>
          {accountBlock(d, "Account")}
          {d.statementNarration && (
            <div class="detail-block">
              <h4 class="detail-h">Original statement narration</h4>
              <p class="detail-original">{d.statementNarration}</p>
            </div>
          )}
          {grid("Statement row", d.statementColumns)}
          {grid("Expense row", d.expenseColumns)}
          {d.mobile && (
            <div class="detail-block">
              <h4 class="detail-h">From the phone</h4>
              <p class="hints">
                {[
                  d.mobile.givenName && `Payee: ${d.mobile.givenName}`,
                  d.mobile.onBehalfOf && `On behalf of ${companyName(d.mobile.onBehalfOf)}`,
                  receivedAs(d.mobile),
                  peopleLine(d.mobile.people, companyName),
                  d.mobile.place && `For ${d.mobile.place.name}${d.mobile.place.noSplits ? " (no splits here)" : ""}`,
                  partsLine(d.mobile.parts, companyName),
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </p>
              {d.mobile.sms && (
                <>
                  <p class="detail-original">{d.mobile.sms.body}</p>
                  <p class="hints">
                    SMS from {d.mobile.sms.sender} · {formatDateTime(d.mobile.sms.receivedAt)}
                  </p>
                </>
              )}
              {d.mobile.mail && (
                <>
                  <p class="detail-original">{d.mobile.mail.body ?? d.mobile.mail.subject}</p>
                  <p class="hints">
                    Mail from {d.mobile.mail.sender} · {formatDateTime(d.mobile.mail.receivedAt)}
                    {d.mobile.mail.body ? ` · ${d.mobile.mail.subject}` : ""}
                  </p>
                </>
              )}
            </div>
          )}
          {(d.cardFeeOf || (d.cardFees && d.cardFees.length > 0)) && (
            <div class="detail-block">
              <h4 class="detail-h">Card fees and refunds</h4>
              {d.cardFeeOf && (
                <p class="hints">
                  {feeRole(d.cardFeeOf.role, d.cardFeeOf.rateBps)} on the
                  purchase of {rupee(d.cardFeeOf.purchase.amount)} on {formatDate(d.cardFeeOf.purchase.entryDate)}{" "}
                  <button type="button" class="link-btn" onClick={() => onOpen(d.cardFeeOf!.purchase.id)} title="Open it (if it is in the list)">
                    open
                  </button>
                </p>
              )}
              {d.cardFees?.map((f) => (
                <p class="hints" key={f.entry.id}>
                  {feeRole(f.role, f.rateBps)}: {rupee(f.entry.amount)} on{" "}
                  {formatDate(f.entry.entryDate)}{" "}
                  <button type="button" class="link-btn" onClick={() => onOpen(f.entry.id)} title="Open it (if it is in the list)">
                    open
                  </button>
                </p>
              ))}
            </div>
          )}
          {d.reference && <p class="hints">Reference: {d.reference}</p>}
          {(d.overrideComment || d.deletedComment || d.statementOverridden) && (
            <div class="detail-block">
              <h4 class="detail-h">Notes</h4>
              {d.overrideComment && <p class="hints">Imported with an override: {d.overrideComment}</p>}
              {d.statementOverridden && (
                <p class="hints">Statement imported past a balance mismatch{d.statementOverrideComment ? `: ${d.statementOverrideComment}` : ""}</p>
              )}
              {d.deletedComment && <p class="hints">Deleted: {d.deletedComment}</p>}
            </div>
          )}
          {pd && (
            <div class="detail-block">
              <h4 class="detail-h">
                Linked entry{" "}
                <button type="button" class="link-btn" onClick={() => onOpen(pd.id)} title="Open it (if it is in the list)">
                  open
                </button>
              </h4>
              {accountBlock(pd, "Its account")}
              {pd.statementNarration && <p class="detail-original">{pd.statementNarration}</p>}
              {grid("Its statement row", pd.statementColumns)}
              {grid("Its expense row", pd.expenseColumns)}
            </div>
          )}
        </>
      ),
    [d, pd]
  );
  return (
    <div class="bank-source">
      {d ? body : <p class="placeholder">Loading…</p>}
      <SimilarDecisions groups={similar} onOpen={onOpen} />
    </div>
  );
}

/** The kNN neighbours that vote on each row, nearest first. */
function SimilarDecisions({ groups, onOpen }: { groups: SlotNeighbours[] | null; onOpen: (id: number) => void }) {
  if (!groups) return null;
  const shown = groups.filter((g) => g.neighbours.length);
  return (
    <div class="detail-block similar">
      <h4 class="detail-h">Similar past decisions</h4>
      {shown.length === 0 && (
        <p class="hints">None yet — the classifier learns from every row you accept (and from a seed, Settings → Bank classifier).</p>
      )}
      {shown.map((g) => (
        <div class="similar-group" key={g.slot}>
          <div class="similar-slot">{g.label}</div>
          <ul class="similar-list">
            {g.neighbours.map((n, i) => (
              <li
                key={i}
                class={n.votes ? "" : "similar-off"}
                title={
                  (n.votes ? "" : "Not an option for this entry, so it doesn't vote. ") +
                  `Weight ${n.weight.toFixed(1)} · used ${n.uses}× · last ${n.updatedAt}`
                }
              >
                <div class="similar-top">
                  <span class="similar-label">{n.labelName}</span>
                  <span class="similar-meta">
                    <span class={n.origin === "seed" ? "badge" : "badge badge-ok"}>{n.origin === "seed" ? "seed" : "you"}</span>
                    <span class="similar-sim">{Math.round(n.similarity * 100)}%</span>
                    {n.weight < 0 && <span class="badge badge-conflict">rejected</span>}
                  </span>
                </div>
                {n.source &&
                  (n.source.thisEntry ? (
                    <div class="similar-src">this entry</div>
                  ) : (
                    <button type="button" class="similar-src link-btn" onClick={() => onOpen(n.source!.entryId)} title="Open this entry (if it is in the list)">
                      {formatDate(n.source.entryDate)} · {signedRupee(n.source.amount, n.source.direction === "cr")} ·{" "}
                      {companyName(n.source.company)} · {n.source.particulars ?? ""}
                    </button>
                  ))}
              </li>
            ))}
          </ul>
        </div>
      ))}
    </div>
  );
}
