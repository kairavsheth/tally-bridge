import type { CaActionInputs, CaKind, CaMappingStatus, CaStatus } from "../../lib/types";

export const KINDS: CaKind[] = ["bonus", "split", "rights", "buyback", "demerger", "merger", "other"];

export const KIND_LABEL: Record<CaKind, string> = {
  bonus: "Bonus",
  split: "Split / consolidation",
  rights: "Rights issue",
  buyback: "Buyback",
  demerger: "Demerger",
  merger: "Merger",
  other: "Other — choose a kind",
};

export const STATUS_LABEL: Record<CaStatus, string> = {
  needsInput: "needs input",
  ready: "ready",
  created: "vouchers created",
  pushed: "pushed",
  declined: "not taken up",
  notHeld: "not held",
  ignored: "ignored",
};

export const STATUS_PILL: Record<CaStatus, string> = {
  needsInput: "pill pill-conflict",
  ready: "pill pill-dup",
  created: "pill pill-contra",
  pushed: "pill pill-new",
  declined: "pill pill-soft",
  notHeld: "pill pill-soft",
  ignored: "pill pill-soft",
};

export const MAPPING_LABEL: Record<CaMappingStatus, string> = {
  ok: "ok",
  filled: "filled from trades",
  missing: "no ticker",
  unlisted: "ticker not listed",
  duplicate: "duplicate ticker",
  notFound: "not in the API",
  mismatch: "API mismatch",
  needsConfirmation: "confirm match",
  error: "error",
};

/** Rights / buyback ask each holder a yes/no. */
export const isOptionalKind = (k: CaKind) => k === "rights" || k === "buyback";

/** Holders' ledger input, by kind. */
export const LEDGER_LABEL: Partial<Record<CaKind, string>> = {
  bonus: "Capital ledger",
  rights: "Paid from (ledger)",
  buyback: "Received in (ledger)",
};

/** "1,250.50" / "1250.5" → 1e-4 rupees; blank → null. */
export function parseRupees(v: string): number | null {
  const t = v.replace(/[,₹\s]/g, "");
  if (!t) return null;
  const n = Number(t);
  return Number.isFinite(n) && n > 0 ? Math.round(n * 10000) : null;
}

/** 1e-4 rupees → "1250.50" for an input field. */
export function rateInput(rate: number | null): string {
  if (rate == null) return "";
  const dp = rate % 100 === 0 ? 2 : 4;
  return (rate / 10000).toFixed(dp);
}

/** A whole, positive number from an input; blank → null. */
export function parseCount(v: string): number | null {
  const t = v.replace(/[,\s]/g, "");
  if (!t) return null;
  const n = Number(t);
  return Number.isInteger(n) && n >= 0 ? n : null;
}

/** "13.51" (%) → 1351 basis points. */
export function parsePercentBps(v: string): number | null {
  const t = v.replace(/[%\s]/g, "");
  if (!t) return null;
  const n = Number(t);
  return Number.isFinite(n) && n >= 0 && n <= 100 ? Math.round(n * 100) : null;
}

export const bpsInput = (bps: number | null) => (bps == null ? "" : (bps / 100).toString());

/** How a kind reads its ratio: [before-new, between, after-old] phrasing. */
export function ratioPhrase(kind: CaKind): { lead: string; mid: string; tail: string } | null {
  switch (kind) {
    case "bonus":
      return { lead: "", mid: "bonus share(s) for every", tail: "held" };
    case "rights":
      return { lead: "", mid: "rights share(s) for every", tail: "held (entitlement)" };
    case "demerger":
      return { lead: "", mid: "share(s) of the demerged company for every", tail: "held" };
    case "split":
      return { lead: "every", mid: "share(s) become", tail: "" };
    case "merger":
      return { lead: "every", mid: "share(s) become", tail: "of the merged-into company" };
    default:
      return null;
  }
}

/** The holding's entitlement under the ratio (floor), for hints. */
export function entitlement(eligible: number, a: CaActionInputs): number | null {
  if (!a.ratioNew || !a.ratioOld) return null;
  return Math.floor((eligible * a.ratioNew) / a.ratioOld);
}

export function fmtDate(iso: string | null): string {
  if (!iso) return "—";
  const [y, m, d] = iso.split("-");
  return `${d}-${m}-${y}`;
}
