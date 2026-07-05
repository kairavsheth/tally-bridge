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
