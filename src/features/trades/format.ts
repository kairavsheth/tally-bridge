import type { TradeGroupRow, TradeLine, TradeReviewItem, TradeStatus } from "../../lib/types";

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

export function chargesTotal(g: TradeGroupRow): number {
  return g.charges.reduce((s, c) => s + c.amount, 0);
}

/** A bonus-share receipt — the one corporate action the app renders (as a
 *  zero-cost stock receipt). Mirrors the backend `is_bonus_line`. */
export function isBonus(t: TradeLine): boolean {
  return (
    t.action === "corporateAction" &&
    (t.corporateAction ?? "").trim().toLowerCase() === "bonus"
  );
}

/** A de-merge line — renders as the demerger cost-split voucher (needs a parent
 *  stock item + cost %). Label varies ("DE-MERGE", "Demerger", …). */
export function isDemerger(t: TradeLine): boolean {
  if (t.action !== "corporateAction") return false;
  const norm = (t.corporateAction ?? "").replace(/[^a-z0-9]/gi, "").toLowerCase();
  return norm.startsWith("demerg");
}

/** A stock split / consolidation line — renders as a quantity reallocation
 *  (needs the old:new ratio). */
export function isSplit(t: TradeLine): boolean {
  if (t.action !== "corporateAction") return false;
  const norm = (t.corporateAction ?? "").replace(/[^a-z0-9]/gi, "").toLowerCase();
  return norm.startsWith("split") || norm.startsWith("consolidat") || norm.startsWith("subdiv");
}

/** A rights-issue line — renders as an inventory receipt at a user-entered
 *  subscription rate against a suspense ledger (needs the rate + suspense
 *  ledger). */
export function isRightIssue(t: TradeLine): boolean {
  if (t.action !== "corporateAction") return false;
  const norm = (t.corporateAction ?? "").replace(/[^a-z0-9]/gi, "").toLowerCase();
  return norm.startsWith("right");
}

/** An IPO allotment line (Corporate Actions → IPO allotments) — books like a
 *  rights issue at the allotment price against the paid-from ledger. */
export function isIpo(t: TradeLine): boolean {
  if (t.action !== "corporateAction") return false;
  return (t.corporateAction ?? "").replace(/[^a-z0-9]/gi, "").toLowerCase() === "ipo";
}

/** A merger / amalgamation line — renders as the holding replaced by the
 *  merged-into company's shares (old : new ratio, cost carried). */
export function isMerger(t: TradeLine): boolean {
  if (t.action !== "corporateAction") return false;
  const norm = (t.corporateAction ?? "").replace(/[^a-z0-9]/gi, "").toLowerCase();
  return norm.startsWith("merg") || norm.startsWith("amalgam");
}

/** A gift line (Corporate Actions → Off-market & gifts): received = a
 *  `corporateAction` line per donor lot, given = a `sell` line; both GIFT. */
export function isGift(t: TradeLine): boolean {
  return (t.corporateAction ?? "").replace(/[^a-z0-9]/gi, "").toLowerCase() === "gift";
}

/** A group created by the Corporate Actions screen (its inputs live there),
 *  incl. IPO allotments, off-market trades and gifts. */
export function isCorporateActionGroup(g: TradeGroupRow): boolean {
  return ["corporateAction", "ipo", "offMarket", "gift"].includes(g.sourceKind);
}

/** Whether the group carries a corporate action other than a bonus that came
 *  from an old transaction report (no input screen any more — never pushable);
 *  mirrors the backend's `ca_pending`. Corporate-action-module groups render. */
export function hasPendingCorporateAction(g: TradeGroupRow): boolean {
  return !isCorporateActionGroup(g) && g.trades.some((t) => t.action === "corporateAction" && !isBonus(t));
}

/** A group's status comes from the auto-classify + review system (backend
 *  `trades::classify::group_status`, delivered with `tradeReviewItems`). This
 *  falls back to the lifecycle facts when a group's review item isn't loaded. */
export function tradeStatus(g: TradeGroupRow, item?: TradeReviewItem): TradeStatus {
  if (item) return item.status;
  if (g.deleted) return "deleted";
  if (g.tallyVoucherId) return "pushed";
  return "unclassified";
}

export const STATUS_LABEL: Record<TradeStatus, string> = {
  unclassified: "new",
  toAssign: "to assign",
  toReview: "to review",
  reviewed: "reviewed",
  pushed: "pushed",
  deleted: "deleted",
};

export const STATUS_PILL: Record<TradeStatus, string> = {
  unclassified: "pill pill-new",
  toAssign: "pill pill-conflict",
  toReview: "pill pill-dup",
  reviewed: "pill pill-contra",
  pushed: "pill pill-new",
  deleted: "pill pill-dup",
};

export type { TradeStatus };
