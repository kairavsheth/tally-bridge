// Domain types shared across the frontend.
// These mirror the serde structs in src-tauri/src/models.rs (keep in sync).
// Money is integer paise. Ledgers are referenced by Tally GUID.

// --- Tally masters (cached) ------------------------------------------------

export interface TallyCompany {
  name: string;
  guid: string | null;
}

/** The configurable Tally connection (host + port). Blank values fall back to
 *  `localhost:9000` when the endpoint is built. */
export interface TallyConnection {
  host: string;
  port: string;
}

/** Eligible parent group for intercompany linking. */
export type LinkGroupKind = "familyLoan" | "addonCard";

export interface TallyLedger {
  guid: string;
  name: string;
  parent: string | null;
  isBank: boolean;
  /** In a Cash-in-Hand group. Cash ledgers are not external counterparts — a
   *  bank↔cash movement is a contra, confirmed via the cash-contra flow. */
  isCash: boolean;
  bankAccountNo: string | null;
  openingBalance: number | null;
  closingBalance: number | null;
  /** In a "Family Loans" or "Add-on Cards" group; null if not linkable. */
  linkGroup: LinkGroupKind | null;
  /** Existing LINKEDCOMPANY/LINKEDLEDGER UDF values read from Tally, if any. */
  linkedCompany: string | null;
  linkedLedger: string | null;
}

export interface CompanyList {
  companies: TallyCompany[];
  stale: boolean;
  fromCache: boolean;
  fetchedAt: string | null;
  warning: string | null;
}

export interface LedgerList {
  ledgers: TallyLedger[];
  stale: boolean;
  fromCache: boolean;
  fetchedAt: string | null;
  warning: string | null;
}

// --- Statement parsing -----------------------------------------------------

export interface StatementBalances {
  opening: number | null;
  closing: number | null;
  totalDebits: number | null;
  totalCredits: number | null;
  debitCount: number | null;
  creditCount: number | null;
}

export interface EntityMatch {
  extracted: string | null;
  ledgerAccount: string | null;
  /** matched | mismatch | unknown */
  status: string;
  message: string;
}

export interface BalanceCheck {
  /** ok | warning | severe */
  severity: string;
  message: string;
  expectedOpening: number | null;
  statementOpening: number | null;
  computedClosing: number | null;
  statementClosing: number | null;
  runningConsistent: boolean;
}

/** Result of re-evaluating balances against Tally after a historic fix there. */
export interface BalanceReeval {
  expectedOpening: number | null;
  tallyClosingBalance: number | null;
  netPending: number;
  warning: string | null;
}

/**
 * A human-meaningful, statement-independent reference to a transaction. `id`
 * is for navigation/backtracking only; the user sees the account, amount,
 * direction and date.
 */
export interface EntryRef {
  id: number;
  ledgerName: string;
  accountTail: string | null;
  company: string;
  entryDate: string;
  amount: number;
  /** "cr" (deposit) | "dr" (withdrawal) */
  direction: string;
}

/** A detected contra / fund-transfer candidate on a preview row. */
export interface TransferCandidate {
  /** "contra" (same company) | "fundTransfer" (cross company) */
  kind: string;
  counterpartGuid: string;
  counterpartLedger: string;
  counterpartCompany: string;
  /** Opposite-side entry, if already imported (auto-merge/link on save). */
  partner: EntryRef | null;
  hint: string;
}

/** The transfer decision carried back to the backend for one row. */
export interface ConfirmTransfer {
  kind: string;
  counterpartGuid: string;
  counterpartLedger: string;
  counterpartCompany: string;
  partnerId: number | null;
  /** User cleared the tag: save as a normal entry, keep detection on record. */
  cleared: boolean;
}

/** Contra/fund-transfer detection persisted in metadata (survives clearing). */
export interface TransferDetection {
  kind: string;
  counterpartGuid: string;
  counterpartLedger: string | null;
  counterpartCompany: string | null;
  clearedByUser: boolean;
}

export interface PreviewRow {
  txnDate: string;
  particulars: string;
  amount: number;
  reference: string | null;
  runningBalance: number | null;
  raw: string[];
  dedupeKey: string;
  occurrenceIndex: number;
  duplicateOf: EntryRef | null;
  withinFileDuplicate: boolean;
  /** Contra / fund-transfer detection, at most one kind per row. */
  transfer: TransferCandidate | null;
  skip: boolean;
}

export interface ImportPreview {
  fileName: string;
  fileHash: string;
  company: string;
  bankLedgerGuid: string;
  bankLedgerName: string;
  entity: string | null;
  delimiter: string;
  headers: string[];
  balances: StatementBalances;
  entityMatch: EntityMatch;
  balanceCheck: BalanceCheck;
  rows: PreviewRow[];
  skippedLeading: number;
  skippedTrailing: number;
  warnings: string[];
  alreadyImported: boolean;
}

// --- Confirm / persist -----------------------------------------------------

export interface ConfirmRow {
  txnDate: string;
  particulars: string;
  amount: number;
  reference: string | null;
  runningBalance: number | null;
  raw: string[];
  dedupeKey: string;
  occurrenceIndex: number;
  skip: boolean;
  comment: string | null;
  overrideDuplicate: boolean;
  transfer: ConfirmTransfer | null;
}

export interface ConfirmImportArgs {
  company: string;
  bankLedgerGuid: string;
  bankLedgerName: string;
  fileName: string;
  fileHash: string;
  entity: string | null;
  entityVerified: boolean;
  balances: StatementBalances;
  overrideBalance: boolean;
  overrideComment: string | null;
  /** Parsed statement column headers, persisted for the expanded row / @mentions. */
  headers: string[];
  rows: ConfirmRow[];
}

export interface ImportSaveResult {
  statementId: number;
  saved: number;
  skipped: number;
  contraFlagged: number;
  fundTransferFlagged: number;
  /** Auto-merged (contra) or auto-linked (fund transfer) on save. */
  merged: number;
}

// --- Ledger entry grid -----------------------------------------------------

export interface LedgerEntryRow {
  id: number;
  statementId: number;
  entryDate: string;
  debitLedgerGuid: string | null;
  creditLedgerGuid: string | null;
  debitLedgerName: string | null;
  creditLedgerName: string | null;
  debitLocked: boolean;
  creditLocked: boolean;
  amount: number;
  narration: string;
  runningBalance: number | null;
  /** incomplete | valid */
  status: string;
  deleted: boolean;
  deletedComment: string | null;
  overridden: boolean;
  overrideComment: string | null;
  /** none | potential | merged | superseded | cash (confirmed cash contra:
   *  unlocked cash side, no partner) */
  contraStatus: string;
  contraPartner: EntryRef | null;
  /** none | potential | linked */
  fundTransferStatus: string;
  fundTransferPartner: EntryRef | null;
  /** none | posted */
  crossPostStatus: string;
  /** The cross-posting counterpart (generated mirror, or its source). */
  crossPostPartner: EntryRef | null;
  /** This entry is a generated mirror (no statement of its own). */
  isMirror: boolean;
  /** Set once pushed to Tally as a voucher; the row becomes read-only. */
  tallyVoucherId: string | null;
  /** Effective kind: normal | contra | fundTransfer | crossPosting. */
  entryType: string;
  /** Original detection, preserved even if the tag was cleared. */
  transferDetection: TransferDetection | null;
  suggestions: string[];
  /** Enrichment from a matched expense report, if any. */
  expense: ExpenseEnrichment | null;
  /**
   * Preserved original statement narration. The editable `narration` defaults
   * to blank now, so this is shown as ghost text / reference (never overwritten).
   */
  statementNarration: string | null;
  /** The company this entry's statement belongs to. */
  company: string;
  /** The entry's statement was imported with a balance override (reason in detail). */
  statementOverridden: boolean;
}

export interface ExpenseEnrichment {
  category: string | null;
  tags: string | null;
  comment: string | null;
}

/**
 * The full original statement / expense detail behind one entry, fetched on
 * demand when a row is expanded (kept off the grid payload to stay lean).
 * (`MetaField` is defined below with the expense-import types.)
 */
export interface EntryDetail {
  id: number;
  statementNarration: string | null;
  /** Original statement row as header -> value pairs. */
  statementColumns: MetaField[];
  /** Original expense row as header -> value pairs (empty if not enriched). */
  expenseColumns: MetaField[];
  runningBalance: number | null;
  reference: string | null;
  txnRef: string | null;
  occurrenceIndex: number;
  dedupeKey: string;
  overrideComment: string | null;
  deletedComment: string | null;
  /** The statement was imported past a severe balance mismatch. */
  statementOverridden: boolean;
  /** The reason for that statement-level balance override. */
  statementOverrideComment: string | null;
}

/**
 * One piece of an @mention narration template: literal `text`, or a `field`
 * reference resolved per row from its statement / expense columns. Exactly one
 * of the two is set.
 */
export interface NarrationSegment {
  text?: string | null;
  field?: string | null;
}

// --- Day Book query (flat, GitHub-style filtering) ---

/**
 * One filter clause. Same `field` (+ `key`) clauses OR together; different
 * fields AND together; a negated clause becomes AND-NOT.
 */
export interface FilterClause {
  field: string;
  op: string; // eq | ne | lt | le | gt | ge | contains
  key: string | null; // sub-key for the dynamic statement/expense fields
  value: string;
  negate: boolean;
}

export interface EntryQuery {
  clauses: FilterClause[];
  text: string | null;
  includeDeleted: boolean;
  /** Page size; omit/null for all rows. */
  limit?: number | null;
  /** Rows to skip before this page. */
  offset?: number | null;
}

/**
 * Aggregate over the whole filtered set: which bulk actions apply to *every*
 * matching row. Lets "select all matching" filter actions without loading rows.
 */
export interface BulkAvailability {
  companyCount: number;
  singleCompany: string | null;
  allOpenEditable: boolean;
  allNormalNonMirror: boolean;
  allTyped: boolean;
  anyDeleted: boolean;
  anyActive: boolean;
  anyPosted: boolean;
}

/** One page of query results plus the total match count (for "X of Y"). */
export interface EntryPage {
  rows: LedgerEntryRow[];
  total: number;
  offset: number;
  limit: number | null;
  availability: BulkAvailability;
}

export interface LedgerLite {
  name: string;
  guid: string;
  company: string;
}

export interface ExpenseValues {
  category: string[];
  tags: string[];
  source: string[];
}

/** Live data context powering the query bar's suggestions. */
export interface EntryFilterContext {
  fields: string[];
  companies: string[];
  ledgers: LedgerLite[];
  types: string[];
  statuses: string[];
  statementKeys: string[];
  expenseKeys: string[];
  expenseValues: ExpenseValues;
  /** Distinct primary/add-on card-holder names (for the `addon:` filter). */
  addonValues: string[];
}

export interface ContraSuggestion {
  /** "contra" | "fundTransfer" */
  kind: string;
  partner: EntryRef;
}

export interface StatementSummary {
  id: number;
  fileName: string;
  company: string;
  bankLedgerName: string | null;
  importedAt: string;
  entryCount: number;
  fromDate: string | null;
  toDate: string | null;
}

// --- Expense report import -------------------------------------------------

/** Column-role assignments by header index (auto-detected, user-editable). */
export interface ExpenseColumnMapping {
  date: number | null;
  account: number | null;
  amount: number | null;
  debit: number | null;
  credit: number | null;
  drcr: number | null;
  particulars: number | null;
  category: number | null;
  tags: number | null;
  comment: number | null;
}

export interface MetaField {
  key: string;
  value: string;
}

/** A distinct home-account from the file, bound to a Tally ledger. */
export interface ExpenseAccount {
  name: string;
  ledgerGuid: string | null;
  ledgerName: string | null;
  /** Binding was auto-suggested (not user-confirmed). */
  auto: boolean;
  /** User chose not to link this account; its rows are skipped. */
  ignored: boolean;
  rowCount: number;
  matchedCount: number;
}

export interface ExpenseRow {
  index: number;
  txnDate: string | null;
  account: string;
  accountLedgerGuid: string | null;
  /** Signed paise (negative = expense), best effort. */
  amount: number | null;
  particulars: string | null;
  category: string | null;
  tags: string | null;
  comment: string | null;
  metadata: MetaField[];
  raw: string[];
  /** matched | unmatched | unbound | invalid */
  matchStatus: string;
  matchedEntryId: number | null;
  matchedOn: string[];
  matchedNarration: string | null;
  suggestedLedgerGuid: string | null;
  suggestedLedgerName: string | null;
}

export interface ExpenseImportOverrides {
  mapping: ExpenseColumnMapping | null;
  accountBindings: ExpenseAccount[];
}

export interface ExpenseImportPreview {
  fileName: string;
  fileHash: string;
  company: string;
  headers: string[];
  mapping: ExpenseColumnMapping;
  metadataColumns: string[];
  accounts: ExpenseAccount[];
  rows: ExpenseRow[];
  matchedCount: number;
  unmatchedCount: number;
  unboundCount: number;
  ignoredCount: number;
  warnings: string[];
  alreadyImported: boolean;
}

export interface ConfirmExpenseRow {
  matchedEntryId: number;
  narration: string | null;
  counterpartLedgerGuid: string | null;
  counterpartLedgerName: string | null;
  category: string | null;
  tags: string | null;
  comment: string | null;
  /** Full original expense row (header -> value), preserved for reference / @mentions. */
  columns: MetaField[];
}

export interface ConfirmExpenseArgs {
  company: string;
  fileName: string;
  fileHash: string;
  rows: ConfirmExpenseRow[];
}

export interface ExpenseApplyResult {
  enriched: number;
  classified: number;
}

// --- Trade import (broker contract notes / transaction reports) -------------

/**
 * One security movement. `rate` is the per-unit price (usually the WAP) in
 * 1e-4 rupees; `amount` is paise; `quantity` whole units. Direction is
 * carried by `action`.
 */
export interface TradeLine {
  /** DB id once stored; 0 in previews. */
  id: number;
  isin: string | null;
  symbol: string;
  securityName: string | null;
  action: "buy" | "sell" | "corporateAction";
  /** The corporate-action kind as printed (BONUS / DE-MERGE / SPLIT / …). */
  corporateAction: string | null;
  quantity: number;
  rate: number;
  amount: number;
  exchange: string | null;
  orderNo: string | null;
  tradeRef: string | null;
  /** Tally stock item this trade books to (defaults to the symbol). */
  stockItem: string;
  /** Idempotency key: broker|demat|share|date|investor. */
  dedupeKey: string;
}

/** One levy on a trade group, booked to its own expense ledger. */
export interface TradeCharge {
  id: number;
  kind: string;
  name: string;
  /** Paise, positive (a cost to the client). */
  amount: number;
  ledgerGuid: string | null;
  ledgerName: string | null;
  /** Deductible from capital gains (everything but STT by default). On a buy a
   *  deductible charge folds into the stock's cost of acquisition; on a sell it
   *  reduces the capital gain. */
  deductible: boolean;
  /** How the charge is split across the group's scrips: evenly | proportional
   *  (by trade value) | custom. */
  splitMethod: "evenly" | "proportional" | "custom";
  /** For custom, JSON mapping a trade-line id (string) → its share in paise. */
  splitCustom: string | null;
}

/**
 * A named Tally master with no fields beyond identity — stock items and
 * godowns. Voucher XML references these by name.
 */
export interface TallyMasterRef {
  name: string;
  guid: string | null;
}

/** A cached stock-item/godown list with provenance (mirrors LedgerList). */
export interface TallyMasterList {
  items: TallyMasterRef[];
  stale: boolean;
  fromCache: boolean;
  fetchedAt: string | null;
  warning: string | null;
}

/**
 * A group of trades sharing one set of charges (one voucher): a whole
 * contract note, or a single report row carrying its own charge columns.
 */
export interface TradeGroupPreview {
  broker: string;
  investor: string;
  demat: string | null;
  tradeDate: string;
  contractNo: string | null;
  sourceKind: "contractNote" | "report";
  trades: TradeLine[];
  charges: TradeCharge[];
  netObligation: number | null;
  company: string | null;
  brokerLedgerGuid: string | null;
  brokerLedgerName: string | null;
  sharesLedgerGuid: string | null;
  sharesLedgerName: string | null;
  etfLedgerGuid: string | null;
  etfLedgerName: string | null;
  /** The investor's capital ledger ("Cap - <investor>") carrying a bonus
   *  voucher's balancing 1-paise entry (required only for bonus groups). */
  capitalLedgerGuid: string | null;
  capitalLedgerName: string | null;
  /** Capital-gains income ledgers (auto-suggested; required only when selling). */
  stcgLedgerGuid: string | null;
  stcgLedgerName: string | null;
  ltcgLedgerGuid: string | null;
  ltcgLedgerName: string | null;
  /** Tally godown the holdings sit in (godowns represent the broker/demat). */
  godown: string | null;
  conflict: TradeConflict | null;
}

export interface ConflictGroup {
  groupId: number;
  fileName: string;
  importedAt: string;
  contractNo: string | null;
  tradeDate: string;
  trades: TradeLine[];
}

/**
 * The same trade identity already exists in earlier imports. The user keeps
 * one side whole — the other is deleted (old) or skipped (new).
 */
export interface TradeConflict {
  /** Dedupe keys present both in the new group and in an existing group. */
  commonKeys: string[];
  existingGroups: ConflictGroup[];
}

export interface TradeFilePreview {
  fileName: string;
  fileHash: string;
  /** Broker slug detected from the document ("" when it names none). */
  broker: string;
  groups: TradeGroupPreview[];
  /** Dividend records are never imported; counted for the summary. */
  skippedDividends: number;
  warnings: string[];
  alreadyImported: boolean;
}

export interface TradeImportPreview {
  files: TradeFilePreview[];
}

export interface ConfirmTradeGroup {
  broker: string;
  investor: string;
  demat: string | null;
  tradeDate: string;
  contractNo: string | null;
  sourceKind: string;
  trades: TradeLine[];
  charges: TradeCharge[];
  netObligation: number | null;
  company: string | null;
  brokerLedgerGuid: string | null;
  brokerLedgerName: string | null;
  sharesLedgerGuid: string | null;
  sharesLedgerName: string | null;
  etfLedgerGuid: string | null;
  etfLedgerName: string | null;
  capitalLedgerGuid: string | null;
  capitalLedgerName: string | null;
  stcgLedgerGuid: string | null;
  stcgLedgerName: string | null;
  ltcgLedgerGuid: string | null;
  ltcgLedgerName: string | null;
  godown: string | null;
  /** keepNew | keepOld — required when the group conflicts. */
  resolution: string | null;
}

export interface ConfirmTradeFile {
  fileName: string;
  fileHash: string;
  broker: string;
  groups: ConfirmTradeGroup[];
}

export interface ConfirmTradeImportArgs {
  files: ConfirmTradeFile[];
}

export interface TradeImportSaveResult {
  savedGroups: number;
  savedTrades: number;
  skippedGroups: number;
  supersededGroups: number;
}

/** A stored trade group for the review screen. */
export interface TradeGroupRow {
  id: number;
  broker: string;
  investor: string;
  demat: string | null;
  tradeDate: string;
  contractNo: string | null;
  sourceKind: string;
  company: string | null;
  brokerLedgerGuid: string | null;
  brokerLedgerName: string | null;
  sharesLedgerGuid: string | null;
  sharesLedgerName: string | null;
  etfLedgerGuid: string | null;
  etfLedgerName: string | null;
  capitalLedgerGuid: string | null;
  capitalLedgerName: string | null;
  /** Demerger inputs (DE-MERGE groups): the parent stock item whose Tally lots
   *  are consumed and split, and the cost % (basis points) to the demerged co. */
  parentStockItem: string | null;
  demergerCostBps: number | null;
  /** Split inputs (SPLIT groups): the old : new quantity ratio. */
  splitRatioFrom: number | null;
  splitRatioTo: number | null;
  /** Rights-issue inputs (RIGHT ISSUE groups): the subscription rate (1e-4
   *  rupees — the report prints the market rate, not the cost) and the suspense
   *  ledger credited for the inventory receipt. */
  rightIssueRate: number | null;
  suspenseLedgerGuid: string | null;
  suspenseLedgerName: string | null;
  /** Capital-gains income ledgers (sell groups): short-term and long-term. */
  stcgLedgerGuid: string | null;
  stcgLedgerName: string | null;
  ltcgLedgerGuid: string | null;
  ltcgLedgerName: string | null;
  godown: string | null;
  netObligation: number | null;
  narration: string | null;
  tallyVoucherId: string | null;
  deleted: boolean;
  deletedComment: string | null;
  fileName: string;
  importedAt: string;
  trades: TradeLine[];
  charges: TradeCharge[];
}

/** Review-screen edits for one group, applied atomically. */
export interface TradeReviewPatch {
  groupId: number;
  company: string | null;
  brokerLedgerGuid: string | null;
  brokerLedgerName: string | null;
  sharesLedgerGuid: string | null;
  sharesLedgerName: string | null;
  etfLedgerGuid: string | null;
  etfLedgerName: string | null;
  capitalLedgerGuid: string | null;
  capitalLedgerName: string | null;
  parentStockItem: string | null;
  demergerCostBps: number | null;
  splitRatioFrom: number | null;
  splitRatioTo: number | null;
  rightIssueRate: number | null;
  suspenseLedgerGuid: string | null;
  suspenseLedgerName: string | null;
  stcgLedgerGuid: string | null;
  stcgLedgerName: string | null;
  ltcgLedgerGuid: string | null;
  ltcgLedgerName: string | null;
  godown: string | null;
  narration: string | null;
  charges: ChargeLedgerPatch[];
  lines: LineStockPatch[];
}

export interface ChargeLedgerPatch {
  id: number;
  ledgerGuid: string | null;
  ledgerName: string | null;
  deductible: boolean;
  splitMethod: "evenly" | "proportional" | "custom";
  splitCustom: string | null;
}

export interface LineStockPatch {
  id: number;
  stockItem: string;
}

// --- Auth / rules / vouchers ----------------------------------------------

export interface AuthStatus {
  initialized: boolean;
  unlocked: boolean;
  /** Insecure dev authenticator enabled (TALLY_BRIDGE_INSECURE_DEV_AUTH=1). */
  devMode: boolean;
  /**
   * The OS brokers passkeys itself (Windows passkey dialog: Windows Hello,
   * password managers, security keys) — no USB key required.
   */
  platformPasskeys: boolean;
  /** Product names of connected FIDO2 security keys (raw USB path). */
  fidoDevices: string[];
  keys: EnrolledKeyInfo[];
}

/** Public view of an enrolled vault key (no key material). */
export interface EnrolledKeyInfo {
  id: string;
  label: string;
  kind: "fido2" | "webauthn" | "recoveryCode" | "devSecret";
  role: "primary" | "backup" | "recovery";
  /** FIDO2: the key has a client PIN, required on every unlock. */
  requiresPin: boolean;
  createdAt: string | null;
}

export interface SetupResult {
  status: AuthStatus;
  /** Shown exactly once; write it down. */
  recoveryCode: string;
}

export interface ClassificationRule {
  id: number;
  pattern: string;
  matchKind: "contains" | "exact" | "regex";
  ledgerGuid: string | null;
  ledgerName: string;
  voucherType: string | null;
  enabled: boolean;
  autoApply: boolean;
}

export interface VoucherResult {
  entryId: number;
  ok: boolean;
  tallyResponse: string | null;
  error: string | null;
}

// --- Push to Tally: home/summary status ------------------------------------

export interface DateGap {
  after: string; // ISO date — coverage stops here
  before: string; // ISO date — coverage resumes here
}

export interface PushAccountStatus {
  company: string;
  ledgerGuid: string;
  ledgerName: string;
  accountTail: string | null;
  statementFrom: string | null;
  statementTo: string | null;
  coverageGaps: DateGap[];
  coveredToCutoff: boolean;
  /** Closing per imported statements as of the cutoff (paise, statement sign). */
  computedClosing: number | null;
  /** Tally book balance, negated into the statement's sign convention (paise). */
  tallyClosingBalance: number | null;
  total: number;
  ready: number;
  incomplete: number;
  potential: number;
  alreadyPushed: number;
  toPush: number;
}

export interface PushSummary {
  cutoff: string | null;
  accounts: PushAccountStatus[];
  totalToPush: number;
  totalBlocked: number;
  totalIncomplete: number;
  totalPotential: number;
  /** Ready cross-posting mirror entries that push as Journal vouchers. */
  crossPostingJournals: number;
  readyToPush: boolean;
  warnings: string[];
}

// --- Push Trades to Tally --------------------------------------------------

export interface HoldingRow {
  stockItem: string;
  godown: string;
  tallyQty: number;
  netBuy: number;
  netSell: number;
  projected: number;
}

export interface BatchAlloc {
  batch: string;
  mfdon: string | null; // ISO date
  godown: string;
  qty: number;
}

export interface InventoryPreview {
  stockItem: string;
  qty: number;
  rate: number; // 1e-4 rupees
  batches: BatchAlloc[];
}

export interface VoucherLine {
  ledger: string;
  /** Signed paise: negative = debit (Dr), positive = credit (Cr). */
  amount: number;
  isParty: boolean;
  inventory: InventoryPreview | null;
}

export interface TradeVoucherPreview {
  groupId: number;
  date: string; // ISO date
  investor: string;
  contractNo: string | null;
  narration: string;
  blocked: boolean;
  blockReason: string | null;
  lines: VoucherLine[];
  /** True for the separate capital-gains voucher a sell group produces. */
  capitalGains: boolean;
}

export interface TradeCompanyPush {
  company: string;
  holdings: HoldingRow[];
  vouchers: TradeVoucherPreview[];
  readyGroups: number;
  blockedGroups: number;
  blockers: string[];
  holdingsUnavailable: boolean;
  readyToPush: boolean;
}

export interface TradePushSummary {
  companies: TradeCompanyPush[];
  warnings: string[];
}

export interface TradeVoucherResult {
  groupId: number;
  ok: boolean;
  tallyResponse: string | null;
  error: string | null;
}

// --- Intercompany account linking ------------------------------------------

export interface IntercompanyLink {
  id: number;
  companyA: string;
  ledgerAGuid: string;
  ledgerAName: string;
  groupKindA: LinkGroupKind;
  companyB: string;
  ledgerBGuid: string;
  ledgerBName: string;
  groupKindB: LinkGroupKind;
  syncedToTally: boolean;
  /** Set only on a save/delete response when the Tally push partially failed. */
  syncWarning: string | null;
}

export interface IntercompanyLinkInput {
  companyA: string;
  ledgerAGuid: string;
  ledgerAName: string;
  companyB: string;
  ledgerBGuid: string;
  ledgerBName: string;
}
