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
