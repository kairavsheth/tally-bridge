import type { TradeGroupPreview, TradeGroupRow, TradeLine } from "../../lib/types";

/** Paise → "1,23,456.78". */
export function formatRupees(paise: number): string {
  return (paise / 100).toLocaleString("en-IN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
}

/** 1e-4-rupee rate → "795.00" / "72.9437" (4 dp only when the WAP has them). */
export function formatRate(rate: number): string {
  const dp = rate % 100 === 0 ? 2 : 4;
  return (rate / 10000).toLocaleString("en-IN", {
    minimumFractionDigits: dp,
    maximumFractionDigits: dp,
  });
}

/** Action for the grid: buy / sell / the printed corporate-action kind. */
export function actionLabel(t: TradeLine): string {
  if (t.action === "corporateAction") return t.corporateAction ?? "corporate action";
  return t.action;
}

export function chargesTotal(g: TradeGroupPreview | TradeGroupRow): number {
  return g.charges.reduce((s, c) => s + c.amount, 0);
}

/** Whether a trade is an ETF / mutual-fund unit (books under the ETF ledger)
 *  rather than an equity share (Shares ledger). Mirrors the backend: the
 *  ISIN's 3rd char is decisive (E = equity, F = mutual-fund unit / ETF),
 *  falling back to the name naming an ETF/BeES. */
export function isEtf(t: TradeLine): boolean {
  const isin = t.isin?.trim();
  if (isin && isin.length === 12) {
    const c = isin[2].toUpperCase();
    if (c === "F") return true;
    if (c === "E") return false;
  }
  const hay = `${t.symbol} ${t.securityName ?? ""}`.toLowerCase();
  return hay.includes("etf") || hay.includes("bees");
}

/** Which inventory ledgers a group needs: shares if any equity trade, etf if
 *  any ETF trade. */
export function neededInventoryLedgers(g: TradeGroupPreview | TradeGroupRow): {
  shares: boolean;
  etf: boolean;
} {
  return {
    shares: g.trades.some((t) => !isEtf(t)),
    etf: g.trades.some((t) => isEtf(t)),
  };
}

/** A bonus-share receipt — the one corporate action the app renders (as a
 *  zero-cost stock receipt). Mirrors the backend `is_bonus_line`. */
export function isBonus(t: TradeLine): boolean {
  return (
    t.action === "corporateAction" &&
    (t.corporateAction ?? "").trim().toLowerCase() === "bonus"
  );
}

/** A group that is entirely bonus receipts — it renders (needs a capital
 *  ledger), unlike other corporate-action groups which are pending review. */
export function isBonusGroup(g: TradeGroupPreview | TradeGroupRow): boolean {
  return g.trades.length > 0 && g.trades.every(isBonus);
}

/** A de-merge line — renders as the demerger cost-split voucher (needs a parent
 *  stock item + cost %). Label varies ("DE-MERGE", "Demerger", …). */
export function isDemerger(t: TradeLine): boolean {
  if (t.action !== "corporateAction") return false;
  const norm = (t.corporateAction ?? "").replace(/[^a-z0-9]/gi, "").toLowerCase();
  return norm.startsWith("demerg");
}

/** A group entirely of de-merge lines. */
export function isDemergerGroup(g: TradeGroupPreview | TradeGroupRow): boolean {
  return g.trades.length > 0 && g.trades.every(isDemerger);
}

/** A stock split / consolidation line — renders as a quantity reallocation
 *  (needs the old:new ratio). */
export function isSplit(t: TradeLine): boolean {
  if (t.action !== "corporateAction") return false;
  const norm = (t.corporateAction ?? "").replace(/[^a-z0-9]/gi, "").toLowerCase();
  return norm.startsWith("split") || norm.startsWith("consolidat") || norm.startsWith("subdiv");
}

/** A group entirely of split lines. */
export function isSplitGroup(g: TradeGroupPreview | TradeGroupRow): boolean {
  return g.trades.length > 0 && g.trades.every(isSplit);
}

/** A rights-issue line — renders as an inventory receipt at a user-entered
 *  subscription rate against a suspense ledger (needs the rate + suspense
 *  ledger). */
export function isRightIssue(t: TradeLine): boolean {
  if (t.action !== "corporateAction") return false;
  const norm = (t.corporateAction ?? "").replace(/[^a-z0-9]/gi, "").toLowerCase();
  return norm.startsWith("right");
}

/** A group entirely of rights-issue lines. */
export function isRightIssueGroup(g: TradeGroupPreview | TradeGroupRow): boolean {
  return g.trades.length > 0 && g.trades.every(isRightIssue);
}

/** Whether the group has a plain sell line — which produces a separate
 *  capital-gains voucher and so needs the STCG/LTCG/capital ledgers. */
export function hasSell(g: TradeGroupPreview | TradeGroupRow): boolean {
  return g.trades.some((t) => t.action === "sell");
}

/** Whether the group carries a corporate action still pending its voucher
 *  review (any corporate action the app can't yet render: not bonus, not
 *  de-merge, not split, not rights issue). */
export function hasPendingCorporateAction(g: TradeGroupPreview | TradeGroupRow): boolean {
  return g.trades.some(
    (t) =>
      t.action === "corporateAction" &&
      !isBonus(t) &&
      !isDemerger(t) &&
      !isSplit(t) &&
      !isRightIssue(t)
  );
}

/** Everything a group needs before it can become a voucher. Every group needs a
 *  **godown** (it identifies the demat + broker holding the stock) and its
 *  inventory ledger(s). A **bonus** group is a zero-cost receipt (+ capital
 *  ledger); a **demerger** needs its parent stock + cost %; a **split** its
 *  ratio; a **rights issue** its rate + suspense ledger. */
export function isReady(g: TradeGroupRow): boolean {
  const need = neededInventoryLedgers(g);
  const invOk = (!need.shares || !!g.sharesLedgerGuid) && (!need.etf || !!g.etfLedgerGuid);
  const godownOk = !!g.godown;
  if (isBonusGroup(g)) {
    return !!g.company && invOk && godownOk && !!g.capitalLedgerGuid;
  }
  if (isDemergerGroup(g)) {
    return (
      !!g.company &&
      !!g.sharesLedgerGuid &&
      (!need.etf || !!g.etfLedgerGuid) &&
      godownOk &&
      !!g.parentStockItem &&
      g.demergerCostBps != null
    );
  }
  if (isSplitGroup(g)) {
    return !!g.company && invOk && godownOk && g.splitRatioFrom != null && g.splitRatioTo != null;
  }
  if (isRightIssueGroup(g)) {
    return (
      !!g.company && invOk && godownOk && !!g.suspenseLedgerGuid && g.rightIssueRate != null
    );
  }
  // A plain sell books a separate capital-gains voucher, needing the investor's
  // capital ledger plus the short- and long-term capital-gains income ledgers.
  const cgOk =
    !hasSell(g) ||
    (!!g.capitalLedgerGuid && !!g.stcgLedgerGuid && !!g.ltcgLedgerGuid);
  return (
    !!g.company &&
    !!g.brokerLedgerGuid &&
    invOk &&
    cgOk &&
    g.charges.every((c) => !!c.ledgerGuid)
  );
}

/** The lifecycle status of a group — the single source of truth behind the
 *  Review status pill and the `status:` filter. */
export type TradeStatus = "deleted" | "pushed" | "pending" | "ready" | "needsLedgers";

export function tradeStatus(g: TradeGroupRow): TradeStatus {
  if (g.deleted) return "deleted";
  if (g.tallyVoucherId) return "pushed";
  if (hasPendingCorporateAction(g)) return "pending";
  return isReady(g) ? "ready" : "needsLedgers";
}
