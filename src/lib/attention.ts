// "What needs attention": the counts behind the Home inbox and the section
// badges. Composed on the frontend from commands that already exist (bank
// review counts, the push summary, phone work lists, trade review items, the
// corporate-actions overview); each source fails on its own, so one
// unavailable source (Tally down, no phones paired) never blanks the rest.
// One shared store, refreshed on demand (every screen switch) and every
// two minutes while the app is unlocked.
import { useEffect, useState } from "preact/hooks";
import {
  bankReviewList,
  caOverview,
  mobileDevices,
  mobileMatchWorkList,
  mobileUnboundAccounts,
  pushSummary,
  tradeReviewItems,
} from "./ipc";
import type { CaOverview, MobileDevice, PushSummary, StatusCount } from "./types";

export interface Attention {
  /** Bank review status counts (this financial year — the Daybook's review window). */
  bank: StatusCount[] | null;
  push: PushSummary | null;
  devices: MobileDevice[] | null;
  /** Phone accounts waiting for a ledger binding. */
  unbound: number | null;
  /** Tied + unmatched phone transactions (the "Needs you" work list). */
  phoneWork: { tied: number; unmatched: number; foreign: number } | null;
  trades: { toAssign: number; toReview: number; caPending: number } | null;
  ca: CaOverview | null;
  loadedAt: number | null;
  loading: boolean;
}

const EMPTY: Attention = {
  bank: null,
  push: null,
  devices: null,
  unbound: null,
  phoneWork: null,
  trades: null,
  ca: null,
  loadedAt: null,
  loading: false,
};

let state: Attention = EMPTY;
const listeners = new Set<(a: Attention) => void>();
let inflight: Promise<void> | null = null;

function set(patch: Partial<Attention>) {
  state = { ...state, ...patch };
  for (const l of listeners) l(state);
}

const soft = <T>(p: Promise<T>): Promise<T | null> => p.catch(() => null);

/** Re-read every source (a call while one is running joins it). */
export function refreshAttention(): Promise<void> {
  if (inflight) return inflight;
  set({ loading: true });
  inflight = (async () => {
    const [bank, push, devices, unbound, work, trades, ca] = await Promise.all([
      soft(
        // The same window the Daybook opens a review filter on (this
        // financial year), so a Home count and the list it opens agree.
        bankReviewList(
          { clauses: [{ field: "period", op: "eq", key: null, value: "thisFY", negate: false }], text: null, includeDeleted: false, limit: 1, offset: 0 },
          [],
          []
        ).then(
          (p) => p.counts
        )
      ),
      soft(pushSummary(null)),
      soft(mobileDevices()),
      soft(mobileUnboundAccounts()),
      soft(mobileMatchWorkList()),
      soft(tradeReviewItems(null)),
      soft(caOverview()),
    ]);
    set({
      bank,
      push,
      devices,
      unbound: unbound ? unbound.length : null,
      phoneWork: work
        ? {
            tied: work.filter((w) => w.status === "ambiguous").length,
            unmatched: work.filter((w) => w.status === "unmatched" && w.reason !== "foreignCurrency").length,
            foreign: work.filter((w) => w.reason === "foreignCurrency").length,
          }
        : null,
      trades: trades
        ? {
            toAssign: trades.items.filter((i) => i.status === "toAssign").length,
            toReview: trades.items.filter((i) => i.status === "toReview").length,
            caPending: trades.items.filter((i) => i.caPending && i.status !== "deleted" && i.status !== "pushed").length,
          }
        : null,
      ca,
      loadedAt: Date.now(),
      loading: false,
    });
  })().finally(() => {
    inflight = null;
  });
  return inflight;
}

/** Start the periodic refresh; returns the stop function. */
export function startAttentionMonitor(): () => void {
  refreshAttention();
  const t = setInterval(refreshAttention, 120_000);
  return () => {
    clearInterval(t);
    state = EMPTY;
  };
}

export function useAttention(): Attention {
  const [a, setA] = useState(state);
  useEffect(() => {
    listeners.add(setA);
    setA(state);
    return () => {
      listeners.delete(setA);
    };
  }, []);
  return a;
}

export const bankCount = (a: Attention, status: string) => a.bank?.find((c) => c.status === status)?.count ?? 0;

/** The badge numbers per section (0 = no badge). */
export function sectionBadges(a: Attention): { bank: number; trades: number } {
  const bank =
    bankCount(a, "toAssign") +
    bankCount(a, "toReview") +
    bankCount(a, "potential") +
    bankCount(a, "unclassified") +
    (a.unbound ?? 0) +
    (a.phoneWork ? a.phoneWork.tied + a.phoneWork.unmatched + a.phoneWork.foreign : 0);
  const trades = (a.trades ? a.trades.toAssign + a.trades.toReview : 0) + (a.ca?.needsInput ?? 0);
  return { bank, trades };
}
