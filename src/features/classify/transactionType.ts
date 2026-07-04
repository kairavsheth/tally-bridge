// Shared helpers for the Day Book's four transaction kinds.
import type { IntercompanyLink, LedgerEntryRow, TallyLedger } from "../../lib/types";

export const TYPE_LABELS: Record<string, string> = {
  normal: "Normal",
  contra: "Contra",
  fundTransfer: "Transfer",
  crossPosting: "Cross-posting",
};

export const TYPE_ORDER = ["normal", "contra", "fundTransfer", "crossPosting"] as const;
export type TxnType = (typeof TYPE_ORDER)[number];

export function typeLabel(t: string): string {
  return TYPE_LABELS[t] ?? t;
}

export function typeBadgeClass(t: string): string {
  switch (t) {
    case "contra":
      return "badge-contra";
    case "fundTransfer":
      return "badge-fund";
    case "crossPosting":
      return "badge-xpost";
    default:
      return "badge-normal";
  }
}

/** Row background tint by transaction type. */
export function typeRowClass(t: string): string {
  switch (t) {
    case "contra":
      return "row-type-contra";
    case "fundTransfer":
      return "row-type-fund";
    case "crossPosting":
      return "row-type-xpost";
    default:
      return "row-type-normal";
  }
}

/** A stable bright hue (0–359) for a company, for colour-coded chips. */
export function companyHue(name: string): number {
  let h = 0;
  for (let i = 0; i < name.length; i++) h = (h * 31 + name.charCodeAt(i)) >>> 0;
  return h % 360;
}

/** Pushed to Tally → the row is read-only. */
export function isPosted(e: LedgerEntryRow): boolean {
  return !!e.tallyVoucherId;
}

/** External ledgers = not bank/bank-OD, not Cash-in-Hand, and not Family Loans
 *  / Add-on Cards. A bank↔cash movement is a contra, so cash is offered through
 *  the cash-contra confirmation, never as a freely-chosen external head. */
export function externalLedgers(ledgers: TallyLedger[]): TallyLedger[] {
  return ledgers.filter((l) => !l.isBank && !l.isCash && l.linkGroup === null);
}

/** The company's Cash-in-Hand ledgers — the candidate counterparts for a cash
 *  contra (a bank↔cash withdrawal/deposit). */
export function cashLedgers(ledgers: TallyLedger[]): TallyLedger[] {
  return ledgers.filter((l) => l.isCash);
}

/** A potential cash withdrawal/deposit awaiting confirmation against a Cash
 *  ledger (detected at import; no opposite statement entry exists). */
export function isCashContraPotential(e: LedgerEntryRow): boolean {
  return e.contraStatus === "potential" && e.transferDetection?.kind === "cashContra";
}

/** A confirmed cash contra: contra-typed, the cash side is an editable Cash
 *  ledger (never locked), no partner. */
export function isCashContra(e: LedgerEntryRow): boolean {
  return e.contraStatus === "cash";
}

/** The transaction kind a detection record represents, normalised so a
 *  `cashContra` detection counts as a `contra` for "type changed?" comparisons
 *  (a cash contra *is* a contra). */
export function detectedType(kind: string): string {
  return kind === "cashContra" ? "contra" : kind;
}

/** A friendly one-word label for an original detection ("was contra/transfer/
 *  cash"). */
export function detectionLabel(kind: string): string {
  if (kind === "fundTransfer") return "transfer";
  if (kind === "cashContra") return "cash";
  return "contra";
}

/** A potential contra/transfer is disabled until its opposite is linked or it
 *  is converted to a normal transaction. */
export function isPotential(e: LedgerEntryRow): boolean {
  return e.contraStatus === "potential" || e.fundTransferStatus === "potential";
}

/** Can the entry's open (counterpart) side be freely set to an external ledger? */
export function isOpenEditable(e: LedgerEntryRow): boolean {
  if (e.deleted) return false;
  if (isPosted(e)) return false; // pushed to Tally → read-only
  if (e.debitLocked && e.creditLocked) return false; // merged contra: both locked
  if (isPotential(e)) return false; // awaiting link
  if (e.fundTransferStatus === "linked") return false; // pair-governed
  if (e.crossPostStatus === "posted" && !e.isMirror) return false; // source pair-governed
  return true;
}

/** Whether the entry currently carries a non-normal type. */
export function isTyped(e: LedgerEntryRow): boolean {
  return e.entryType !== "normal";
}

/** The intercompany links that touch a company, as pickable options. */
export function linksForCompany(links: IntercompanyLink[], company: string): IntercompanyLink[] {
  return links.filter((l) => l.companyA === company || l.companyB === company);
}

/** The company on the other side of a link, relative to `company`. */
export function otherCompany(link: IntercompanyLink, company: string): string {
  return link.companyA === company ? link.companyB : link.companyA;
}

/** A short label for a link from `company`'s perspective ("Loan to B ↔ Loan from A"). */
export function linkLabel(link: IntercompanyLink, company: string): string {
  const own = link.companyA === company ? link.ledgerAName : link.ledgerBName;
  const oth = link.companyA === company ? link.ledgerBName : link.ledgerAName;
  return `${own} ↔ ${oth}`;
}

/** This company's half (guid + name) of a link — the ledger booked on this side. */
export function linkOwnLedger(
  link: IntercompanyLink,
  company: string
): { guid: string; name: string } {
  return link.companyA === company
    ? { guid: link.ledgerAGuid, name: link.ledgerAName }
    : { guid: link.ledgerBGuid, name: link.ledgerBName };
}

/**
 * How a Debit/Credit cell should render & edit:
 *  - `pair`     — the linked family-loan/add-on pair ledger; an inline dropdown
 *                 of the company's linked ledgers, editable on **either** side
 *                 (it updates both entries). On a transfer it's the open side; on
 *                 a cross-posting it's the source's open side **and** the mirror's
 *                 locked side — both editable.
 *  - `external` — a freely-chosen external head (normal entry's open side, or a
 *                 cross-posting mirror's open side); inline picker with Clear.
 *  - `cash`     — a confirmed cash contra's open side; inline dropdown of the
 *                 company's Cash-in-Hand ledgers, never locked (with Clear).
 *  - `locked`   — the locked bank side; read-only text.
 *  - `text`     — read-only (deleted/posted/potential/merged/unset).
 */
export type LedgerCellRole = "pair" | "external" | "cash" | "locked" | "text";

/** True if `guid` is the company's half of some intercompany link (a linked
 *  family-loan / add-on ledger). */
function isLinkLedger(links: IntercompanyLink[], company: string, guid: string | null): boolean {
  if (!guid) return false;
  return linksForCompany(links, company).some((l) => linkOwnLedger(l, company).guid === guid);
}

export function ledgerCellRole(
  e: LedgerEntryRow,
  side: "debit" | "credit",
  links: IntercompanyLink[]
): LedgerCellRole {
  const locked = side === "debit" ? e.debitLocked : e.creditLocked;
  const guid = side === "debit" ? e.debitLedgerGuid : e.creditLedgerGuid;
  if (e.deleted || isPosted(e) || isPotential(e)) return "text";
  if (e.debitLocked && e.creditLocked) return "text"; // merged contra: both locked

  // Confirmed cash contra: the bank side is locked; the cash side is an editable
  // Cash-ledger dropdown (it never locks, unlike a bank↔bank contra).
  if (isCashContra(e)) return locked ? "locked" : "cash";

  const mirror = e.isMirror;
  const xfer = e.fundTransferStatus === "linked";
  const xpost = e.crossPostStatus === "posted";

  // Transfer / cross-posting source: the bank is locked, and the open side is
  // the linked pair — a pair dropdown even when no pair ledger is set yet (e.g.
  // a transfer auto-linked at import).
  if (xfer || (xpost && !mirror)) return locked ? "locked" : "pair";

  // Cross-posting mirror: both sides are unlocked, so the pair side is the one
  // holding a linked family-loan/add-on ledger; the other is the external head.
  if (xpost && mirror) return isLinkLedger(links, e.company, guid) ? "pair" : "external";

  if (locked) return "locked"; // a normal entry's bank side
  return isOpenEditable(e) ? "external" : "text";
}
