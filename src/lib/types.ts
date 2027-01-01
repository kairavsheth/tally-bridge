// Domain types shared across the frontend.
// These mirror the serde structs in src-tauri/src/models.rs (keep in sync).
// Money is integer paise. Ledgers are referenced by Tally GUID.

// --- Tally masters (cached) ------------------------------------------------

/**
 * A Tally company. **Every `company` value the app stores or sends is the
 * company GUID**; the name is display only (resolved live by GUID before any
 * write to Tally). Show a stored company with `companyName()` (lib/companies).
 */
export interface TallyCompany {
  guid: string;
  name: string;
}

/** The configurable Tally connection (host + port). Blank values fall back to
 *  `localhost:9000` when the endpoint is built. */
export interface TallyConnection {
  host: string;
  port: string;
}

/** Eligible parent group for intercompany linking. */
/** A pair ledger: Family Loans / Add-on Cards by group, or an income /
 *  expense head that is on a link (e.g. pocket money). */
export type LinkGroupKind = "familyLoan" | "addonCard" | "incomeExpense";

export interface TallyLedger {
  guid: string;
  name: string;
  parent: string | null;
  /** Plays the Bank or Bank-OD role (Settings → Tally groups). */
  isBank: boolean;
  /** Plays the Bank-OD (overdraft / cash credit) role. */
  isOd: boolean;
  /** In a Cash-in-Hand group. Cash ledgers are not external counterparts — a
   *  bank↔cash movement is a contra, confirmed via the cash-contra flow. */
  isCash: boolean;
  bankAccountNo: string | null;
  openingBalance: number | null;
  closingBalance: number | null;
  /** In a "Family Loans" or "Add-on Cards" group, or an income / expense
   *  head on a link; null otherwise. */
  linkGroup: LinkGroupKind | null;
  /** LINKEDCOMPANY/LINKEDLEDGER UDF values read from Tally, if any: the
   *  linked company's and ledger's GUIDs. */
  linkedCompanyGuid: string | null;
  linkedLedgerGuid: string | null;
  /** Group roles it plays (`GroupRoleKey`s) — what pickers filter by. */
  roles: string[];
}

export interface CompanyList {
  companies: TallyCompany[];
  stale: boolean;
  fromCache: boolean;
  fetchedAt: string | null;
  warning: string | null;
}

export interface TallyStatus {
  state: "ready" | "launched" | "unreachable";
  message: string | null;
  endpoint: string;
  openCompanies: TallyCompany[];
  /** Bridge companies not open in Tally. */
  missing: TallyCompany[];
}

export interface CompanyChoices {
  /** Companies open in Tally right now. */
  open: TallyCompany[];
  /** The current Bridge set. */
  bridge: TallyCompany[];
  warning: string | null;
}

export interface LedgerList {
  ledgers: TallyLedger[];
  /** Roles that filter (configured or guessed); see `lib/groupRoles.ts`. */
  activeRoles: string[];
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

/**
 * Where a statement's expected opening is anchored: Tally's balance as of the
 * day before `fromDate` (the first kept row's date) + pending entries before
 * it + `leadingDuplicateNet` (skipped rows on that day ahead of the first kept
 * row; paise, statement sign).
 */
export interface OpeningAnchorPoint {
  fromDate: string | null;
  leadingDuplicateNet: number;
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
  /** Who used the card (card statements' primary / add-on holder name). */
  cardHolder?: string | null;
  /** The add-on card number printed beside the holder, if any. */
  cardHolderCard?: string | null;
  dedupeKey: string;
  occurrenceIndex: number;
  duplicateOf: EntryRef | null;
  withinFileDuplicate: boolean;
  /** Contra / fund-transfer detection, at most one kind per row. */
  transfer: TransferCandidate | null;
  skip: boolean;
}

/** One typed passbook line (paise; exactly one of withdrawal / deposit).
 *  `balance`: positive in credit, negative when overdrawn. */
export interface PassbookRow {
  date: string;
  particulars: string;
  reference: string | null;
  withdrawal: number | null;
  deposit: number | null;
  balance: number | null;
}

export interface PassbookOpening {
  expectedOpening: number | null;
  warning: string | null;
}

// --- Splitwise import (Bank › Splitwise import) ---------------------------

export interface SplitwiseFileInfo {
  fileName: string;
  members: string[];
  rowCount: number;
  dateFrom: string | null;
  dateTo: string | null;
  currencies: string[];
}

/** A share typed for one row (paise; 0 = leave the row out). */
export interface SplitwiseShareOverride {
  line: number;
  share: number;
}

export type SplitwiseRowKind =
  | "expense"
  | "settlement"
  | "notInvolved"
  | "needsShare"
  | "otherCurrency"
  | "beforeStart";

export interface SplitwiseRowView {
  line: number;
  date: string;
  description: string;
  category: string;
  cost: number;
  currency: string;
  /** Your net as Splitwise prints it: paid − share. */
  net: number;
  paid: number | null;
  share: number | null;
  kind: SplitwiseRowKind;
  included: boolean;
  overridden: boolean;
  note: string;
}

export interface SplitwiseAnalysis {
  member: string;
  currency: string;
  rows: SplitwiseRowView[];
  sharesTotal: number;
  paidTotal: number;
  settlementsNet: number;
  openingBeforeStart: number;
  totalBalance: number;
  needsShare: number;
}

export interface ImportPreview {
  fileName: string;
  fileHash: string;
  company: string;
  bankLedgerGuid: string;
  bankLedgerName: string;
  entity: string | null;
  /** Statement period declared in the file, if found (editable on the preview). */
  periodFrom: string | null;
  periodTo: string | null;
  delimiter: string;
  headers: string[];
  balances: StatementBalances;
  entityMatch: EntityMatch;
  balanceCheck: BalanceCheck;
  /** Where `balanceCheck.expectedOpening` was anchored (the default skips' first kept row). */
  openingAnchor: OpeningAnchorPoint;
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
  /** Who used the card (card statements' primary / add-on holder name). */
  cardHolder?: string | null;
  /** The add-on card number printed beside the holder, if any. */
  cardHolderCard?: string | null;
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
  /** Statement period (saved as coverage, widened to the kept rows). */
  periodFrom: string | null;
  periodTo: string | null;
  /** The ledger the screen suggested for the file (taught either way). */
  suggestedLedgerGuid?: string | null;
  /** Saved from the queue of mailed statements (`SourcesQueueItem.id`). */
  sourcesDocId?: string | null;
  rows: ConfirmRow[];
}

/** Which company · bank ledger a statement file belongs to, read from it. */
export interface StatementAccountGuess {
  entity: string | null;
  /** Ranked, best first. */
  suggestions: AccountSuggestion[];
  /** The best is sure enough to preselect. */
  sure: boolean;
  /** A mailed statement: the company of the mailbox it came to (a hint). */
  memberCompany?: string | null;
}

export interface AccountSuggestion {
  company: string;
  companyName: string;
  ledgerGuid: string;
  ledgerName: string;
  score: number;
  reason: string;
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
  /** Effective kind: normal | contra | fundTransfer | crossPosting | split. */
  entryType: string;
  /** Original detection, preserved even if the tag was cleared. */
  transferDetection: TransferDetection | null;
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
  /** Who used the card (card statements' primary / add-on holder). */
  cardHolder?: string | null;
  /** Cleaned payee parsed from the statement narration ("Swiggy"). */
  counterparty?: string | null;
  /** How many split lines the entry is booked across (0 = not split). */
  splitCount?: number;
}

/** One line of a split entry (a counterpart ledger and its share). A
 *  cross-posted line books to our half of an intercompany link; its mirror
 *  books the amount against `head*` in `crossPostCompany`. */
export interface SplitLine {
  id: number;
  lineNo: number;
  ledgerGuid: string;
  ledgerName: string;
  /** Positive paise. */
  amount: number;
  note: string;
  linkId: number | null;
  crossPostCompany: string | null;
  headGuid: string | null;
  headName: string | null;
  mirrorEntryId: number | null;
}

/** A split line as the editor saves it: an own-company ledger, or a
 *  cross-posting (the link by our half's ledger GUID + the head there). */
export interface SplitLineInput {
  ledgerGuid: string | null;
  amount: number;
  note: string;
  crossPost: { pairGuid: string; headGuid: string } | null;
}

/** One line of a proposed split; a null ledger is for the user to pick. */
export interface SplitProposalLine {
  amount: number;
  category: string | null;
  /** The company that bears it, when it isn't the entry's (cross-posted). */
  company: string | null;
  ledgerGuid: string | null;
  pairGuid: string | null;
  headGuid: string | null;
}

/** One imported statement (Bank › Statements). */
export interface StatementSummary {
  id: number;
  fileName: string;
  fileHash: string;
  company: string;
  bankLedgerGuid: string;
  bankLedgerName: string | null;
  fromDate: string | null;
  toDate: string | null;
  importedAt: string;
  entries: number;
  pushed: number;
  deleted: number;
  overridden: boolean;
  voided: boolean;
  voidedComment: string | null;
}

export interface ExpenseEnrichment {
  category: string | null;
  tags: string | null;
  comment: string | null;
  /** "mobile" when the phone wrote it. */
  source?: string | null;
  /** The phone's given name for the payee. */
  givenName?: string | null;
  /** Who it was with, from the phone: the names, or "Just me". */
  people?: string | null;
  /** The family place it was for, from the phone ("Nani's house"). */
  place?: string | null;
}

/** What the phone sent about an entry, plus the SMS when the device syncs bodies. */
export interface MobileDetail {
  givenName: string | null;
  /** Company GUID the spend was made on behalf of. */
  onBehalfOf: string | null;
  /** Money received: `income` or `settlement` (offsets spending). */
  receiptType: string | null;
  /** With a settlement: `refund`, `split`, `reimbursement`, `cashback`, `other` (free text). */
  settlementReason: string | null;
  sms: { sender: string; body: string; receivedAt: number } | null;
  /** The bank alert mail the phone read the payment from, if any. */
  mail: MobileMail | null;
  /** Who it was with or for (`input.people`, confirmed on the phone). */
  people?: MobilePeople | null;
  /** The family place it was for (`input.place`, confirmed on the phone). */
  place?: MobilePlace | null;
  /** The two sides' shares (`input.parts`), empty when not shared. */
  parts?: MobilePart[];
}

/** One side's share of a payment. `onBehalfOf` null = the payer. */
export interface MobilePart {
  amountPaise: number;
  category: string | null;
  onBehalfOf: string | null;
}

/** A family place from the shared list. Only a name: never an address. */
export interface MobilePlace {
  id: string;
  revision: number;
  name: string;
  noSplits: boolean;
}

/** `with` empty = "Just me". `company` = a family member's company GUID. */
export interface MobilePeople {
  with: { name: string; company: string | null }[];
  /** ride | split | other */
  for?: string | null;
}

export interface MobileMail {
  sender: string;
  subject: string;
  receivedAt: number;
  body: string | null;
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
  /** What the phone sent (present when the entry is enriched from mobile). */
  mobile?: MobileDetail | null;
  /** The account the entry belongs to (bank ledger + masked tail, company). */
  account?: EntryRef | null;
  /** The statement file it was imported from (null for a generated mirror). */
  statement?: EntryStatementInfo | null;
  /** A card fee line: the purchase it was billed for. */
  cardFeeOf?: CardFeeOf | null;
  /** A card purchase: its markup and GST lines. */
  cardFees?: CardFee[];
}

/** A card fee line's purchase (`ingest::card_fees`). */
export interface CardFeeOf {
  role: "markup" | "gst" | "refund" | "refundMarkup" | "refundGst";
  /** The markup rate that fitted, in basis points. */
  rateBps: number;
  purchase: EntryRef;
}

/** One fee line of a card purchase. */
export interface CardFee {
  role: "markup" | "gst" | "refund" | "refundMarkup" | "refundGst";
  rateBps: number;
  entry: EntryRef;
}

export interface EntryStatementInfo {
  fileName: string;
  fromDate: string | null;
  toDate: string | null;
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
  /** Companies with statements: GUID (the filter value) + name (label). */
  companies: TallyCompany[];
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
  /** An add-on card account matched in its parent card's ledger ("Ledger · Company"). */
  matchedIn?: string | null;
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
  /** The matched entry's card holder (card statements). */
  matchedCardHolder?: string | null;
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
  /** Entries linked to their expense row and enriched. */
  enriched: number;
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
  /** Tally stock item this trade books to, by GUID (null = unassigned). */
  stockItemGuid: string | null;
  /** Its name — a display label (defaults to the symbol while unassigned). */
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
 * A Tally master with no fields beyond identity — stock items and godowns.
 * Referenced by **GUID** everywhere; the name is display only.
 */
export interface TallyMasterRef {
  name: string;
  guid: string;
  /** The (stock) group it sits under; null for godowns. */
  parent?: string | null;
  /** Stock roles it plays (`shares` / `etf`). */
  roles?: string[];
}

/** A cached stock-item/godown list with provenance (mirrors LedgerList). */
export interface TallyMasterList {
  items: TallyMasterRef[];
  /** Roles that filter (configured or guessed); see `lib/groupRoles.ts`. */
  activeRoles: string[];
  stale: boolean;
  fromCache: boolean;
  fetchedAt: string | null;
  warning: string | null;
}

/** One contract note (trade group) in an import preview — read-only. */
export interface TradeImportGroup {
  investor: string;
  demat: string | null;
  tradeDate: string;
  contractNo: string | null;
  trades: TradeLine[];
  chargeCount: number;
  /** Σ charges, paise (positive = cost). */
  chargesTotal: number;
  /** Net receivable/(payable) as printed, signed paise. */
  netObligation: number | null;
  buyValue: number;
  sellValue: number;
}

/** An existing, still-active trade group that an imported file duplicates. */
export interface ConflictGroup {
  groupId: number;
  fileName: string;
  importedAt: string;
  contractNo: string | null;
  tradeDate: string;
  investor: string;
  /** Pushed to Tally — can't be overwritten. */
  pushed: boolean;
  trades: TradeLine[];
}

/**
 * Why a file duplicates earlier imports (deleted groups never count). It
 * blocks the import until the file is removed or overwritten with a reason.
 */
export interface TradeDuplicate {
  sameFile: boolean;
  contractNos: string[];
  commonTrades: number;
  existingGroups: ConflictGroup[];
  /** An earlier group is pushed to Tally — overwrite is refused. */
  pushed: boolean;
  /** Duplicates another file of this selection (only removable). */
  inBatch: string | null;
}

/** One selected file in a trade-import preview. */
export interface TradeImportFile {
  fileName: string;
  fileHash: string;
  format: string;
  broker: string;
  groups: TradeImportGroup[];
  /** Set when the file can't be imported (it must be removed). */
  error: string | null;
  /** Reconciliation issues still open. */
  issues: string[];
  /** Figures corrected by the Claude Code fallback (and reconciled). */
  aiCorrected: boolean;
  /** The issues that sent the file to Claude Code. */
  aiIssues: string[];
  aiNotes: string | null;
  /** The fallback was needed but failed / is disabled. */
  aiError: string | null;
  /** The mailed contract note this file came from (`SourcesContractItem.id`). */
  sourcesDocId?: string | null;
  duplicate: TradeDuplicate | null;
}

export interface TradeImportPreview {
  files: TradeImportFile[];
}

/** Event `trade-import-progress` while files are parsed. */
export interface TradeImportProgress {
  current: number;
  total: number;
  fileName: string;
  stage: "reading" | "converting" | "parsing" | "aiFix" | "checking";
}

export interface ConfirmTradeFile {
  fileHash: string;
  /** Required to import a duplicate (the earlier groups are soft-deleted). */
  overwriteReason: string | null;
}

export interface ConfirmTradeImportArgs {
  files: ConfirmTradeFile[];
}

export interface TradeImportSaveResult {
  savedFiles: number;
  savedGroups: number;
  savedTrades: number;
  supersededGroups: number;
  /** New import ids — Classify Trades opens filtered to them. */
  importIds: number[];
}

/** A stored trade group for the review screen. */
export interface TradeGroupRow {
  id: number;
  /** The import (file) this group came from. */
  importId: number;
  broker: string;
  investor: string;
  demat: string | null;
  tradeDate: string;
  contractNo: string | null;
  sourceKind: string;
  /** Company GUID (show with `companyName()`). */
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
  parentStockItemGuid: string | null;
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
  /** Buyback groups: the dividend income ledger credited with the proceeds. */
  dividendLedgerGuid: string | null;
  dividendLedgerName: string | null;
  godownGuid: string | null;
  /** Display label of `godownGuid`. */
  godown: string | null;
  netObligation: number | null;
  narration: string | null;
  tallyVoucherId: string | null;
  /** Why the group was pushed past a holdings-report mismatch. */
  pushOverrideComment?: string | null;
  deleted: boolean;
  deletedComment: string | null;
  fileName: string;
  importedAt: string;
  trades: TradeLine[];
  charges: TradeCharge[];
}

// --- Auth / vouchers ----------------------------------------------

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

export interface BackupResult {
  path: string;
  sizeBytes: number;
}

export interface RestoreResult {
  /** Unlocked, on the restored data. */
  status: AuthStatus;
  backupCreatedAt: string;
  /** Folder holding this install's previous (encrypted) data, if any. */
  previousData: string | null;
  /** This computer's device key was re-created (no recovery code needed next time). */
  deviceKeyRebound: boolean;
  /** Phones must be paired again on this computer. */
  phonesNeedPairing: boolean;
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
  /** Closing balance of the statement ending on `after`, when printed (paise). */
  closingBefore: number | null;
  /** Opening balance of the statement starting on `before`, when printed (paise). */
  openingAfter: number | null;
}

/** A gap the user confirmed had no transactions (counts as covered). */
export interface ConfirmedGap {
  id: number;
  after: string;
  before: string;
  comment: string;
  confirmedAt: string;
}

export interface PushAccountStatus {
  company: string;
  ledgerGuid: string;
  ledgerName: string;
  accountTail: string | null;
  statementFrom: string | null;
  statementTo: string | null;
  coverageGaps: DateGap[];
  /** Gaps confirmed to have had no transactions (can be undone). */
  confirmedGaps: ConfirmedGap[];
  coveredToCutoff: boolean;
  /** Closing printed on the latest imported statement (paise, statement sign). */
  computedClosing: number | null;
  /** Tally book balance now, negated into the statement's sign convention (paise). */
  tallyClosingBalance: number | null;
  /** Net of the account's unpushed entries (deposit positive), whatever the cutoff. */
  pendingNet: number;
  /** Tally's balance once every pending entry is pushed; should equal computedClosing. */
  tallyAfterPush: number | null;
  /** When the Tally balance was last read from Tally. */
  tallyBalanceAt: string | null;
  total: number;
  ready: number;
  incomplete: number;
  potential: number;
  alreadyPushed: number;
  toPush: number;
  /** Complete entries still to review on Classify Bank (held back). */
  toReview: number;
}

export interface PushSummary {
  cutoff: string | null;
  accounts: PushAccountStatus[];
  totalToPush: number;
  totalBlocked: number;
  totalIncomplete: number;
  totalPotential: number;
  /** Complete entries (mirrors included) still to review on Classify Bank. */
  totalToReview: number;
  /** Ready cross-posting mirror entries that push as Journal vouchers. */
  crossPostingJournals: number;
  /** Readiness per company — each company's books push on their own. */
  companies: PushCompanyStatus[];
  readyToPush: boolean;
  warnings: string[];
  /** Month-close check for the cutoff: accounts whose statements don't cover it. */
  uncovered: UncoveredAccount[];
}

/** An account whose statements don't cover the push date. */
export interface UncoveredAccount {
  company: string;
  ledgerGuid: string;
  ledgerName: string;
  accountTail: string | null;
  /** The last date its statements cover (null = nothing imported). */
  coveredTo: string | null;
  /** The first unconfirmed gap within the cutoff's month. */
  gap: DateGap | null;
}

/** One company's push readiness up to the cutoff (mirrors included). */
export interface PushCompanyStatus {
  /** Company GUID. */
  company: string;
  toPush: number;
  incomplete: number;
  potential: number;
  /** Entries still to review on Classify Bank. */
  toReview: number;
  readyToPush: boolean;
}

// --- Push Trades to Tally --------------------------------------------------

/** Instrument class deciding the capital-gains holding period. */
export type InstrumentClass = "equity" | "equityFund" | "nonEquityFund" | "specifiedFund";

export interface HoldingRow {
  stockItem: string;
  stockItemGuid: string | null;
  godown: string;
  godownGuid: string | null;
  /** Quantity in Tally now. */
  tallyQty: number;
  /** Net movement of the pending groups up to `asOf`. */
  pendingQty: number;
  /** FIFO-replayed holding at the close of `asOf` (pushed + pending). */
  projected: number;
  reportQty: number | null;
  asOf: string | null; // ISO date
  status: "matched" | "mismatch" | "noReport";
  overrideComment: string | null;
  instrumentClass: InstrumentClass;
  classOverridden: boolean;
}

/** An override of a holdings mismatch (comment required). */
export interface HoldingOverride {
  company: string;
  godown: string;
  stockItem: string;
  comment: string;
}

export interface HoldingsReportRow {
  index: number;
  isin: string | null;
  symbol: string | null;
  name: string | null;
  qty: number;
  stockItemGuid: string | null;
  stockItem: string | null;
  mappedBy: "isin" | "ticker" | "name" | "user" | null;
}

/** How a report section got its godown. */
export type SectionAssignedBy = "user" | "clientCode" | "investor" | "holdings";

/** A holdings-report section assigned to one of a company's godowns. */
export interface HoldingsReportInfo {
  /** The report file's id. */
  id: number;
  section: number;
  /** The investor / account name the section prints. */
  label: string | null;
  company: string;
  godownGuid: string;
  godown: string;
  fileName: string;
  asOf: string; // ISO date
  asOfSource: "file" | "assumed" | "user";
  uploadedAt: string;
  assignedBy: SectionAssignedBy;
  headers: string[];
  qtyColumns: number[];
  qtyColumn: number;
  rows: HoldingsReportRow[];
}

/** A godown a report section can be assigned to. */
export interface HoldingsTarget {
  company: string;
  godownGuid: string;
  godown: string;
}

export interface HoldingsReportSection {
  index: number;
  label: string | null;
  clientCode: string | null;
  rows: number;
  status: "assigned" | "unassigned" | "ignored" | "superseded";
  target: HoldingsTarget | null;
  assignedBy: SectionAssignedBy | null;
  note: string | null;
  /** Ranked suggestions with the share (0–1) of rows the godown agrees with. */
  candidates: [HoldingsTarget, number][];
}

/** An uploaded holdings report file (may cover several investors). */
export interface HoldingsReportFile {
  id: number;
  fileName: string;
  asOf: string; // ISO date
  asOfSource: "file" | "assumed" | "user";
  uploadedAt: string;
  headers: string[];
  qtyColumns: number[];
  qtyColumn: number;
  sections: HoldingsReportSection[];
}

export interface HoldingsUploadResult {
  fileName: string;
  reportId: number | null;
  sections: number;
  error: string | null;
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
  /** An already-pushed voucher whose FIFO allocation changed: re-booked. */
  rebook: boolean;
  /** Every holding it moves matches the report (or is overridden). */
  verified: boolean;
  verifyReason: string | null;
  /** Overrides applied in this push. */
  overrides: string[];
  /** The override comment stored when it was pushed earlier. */
  pushOverrideComment: string | null;
  /** Included in the next push. */
  willPush: boolean;
}

export interface TradeCompanyPush {
  company: string;
  /** Replay start: Tally's snapshot date; every group on/after it is replayed. */
  replayFrom: string;
  holdings: HoldingRow[];
  /** Godowns the replayed groups book into (each needs a holdings report). */
  godowns: TallyMasterRef[];
  reports: HoldingsReportInfo[];
  vouchers: TradeVoucherPreview[];
  readyGroups: number;
  rebookGroups: number;
  blockedGroups: number;
  unverifiedGroups: number;
  blockers: string[];
  warnings: string[];
  holdingsUnavailable: boolean;
  readyToPush: boolean;
}

export interface TradePushSummary {
  companies: TradeCompanyPush[];
  warnings: string[];
  /** Every uploaded holdings report with each section's godown. */
  reports: HoldingsReportFile[];
  /** Godowns a section can be assigned to. */
  targets: HoldingsTarget[];
}

export interface TradeVoucherResult {
  groupId: number;
  /** A re-booking (ALTER) of an already-pushed group. */
  rebook: boolean;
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
  /** Add-on card link: the add-on holder's company (child side) … */
  childCompany?: string | null;
  /** … and the parent card's ledger, in the other company. */
  parentCardGuid?: string | null;
  parentCardName?: string | null;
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

/** How a link's two closing balances compare (mirror of `BalanceStatus`). */
export type BalanceStatus = "matched" | "pendingPush" | "mismatch" | "unknown";

/** One link's balance check. Paise, Tally's sign (negative = debit); the
 *  sides tally when `balanceA + balanceB === 0`. `pending*` = the net of the
 *  app's active, unpushed entries on that ledger (same sign). */
export interface IntercompanyBalance {
  linkId: number;
  companyA: string;
  ledgerAName: string;
  companyB: string;
  ledgerBName: string;
  balanceA: number | null;
  balanceB: number | null;
  pendingA: number;
  pendingB: number;
  difference: number | null;
  projectedDifference: number | null;
  status: BalanceStatus;
}

export interface IntercompanyBalanceReport {
  checkedAt: string;
  balances: IntercompanyBalance[];
  /** Links whose balances don't tally. */
  mismatches: number;
  warnings: string[];
}

/** Result of scanning every company combination for links Tally records. */
export interface IntercompanyScan {
  discovered: IntercompanyLink[];
  companiesScanned: number;
  warnings: string[];
}

// --- Auto-classification (assignment learner) --------------------------------

/** A ranked candidate master with the evidence behind it. */
export interface ScoredCandidate {
  /** Tally GUID (name for a master Tally gave no GUID). */
  id: string;
  name: string;
  score: number;
  /** kNN vote from past decisions (negative after corrections). */
  history: number;
  /** Name-match component, 0..1 (+ exact bonus). */
  nameMatch: number;
  neighbours: number;
  /** Facet votes: a single strong input's own past mappings (category,
   *  payee, merchant, on-behalf-of company …); may be negative. */
  facet?: number;
  /** The strongest supporting facet, e.g. "category “Food” → this in 3 of 3
   *  past decisions". */
  facetBasis?: string;
}

export type SlotState = "auto" | "suggested" | "conflict" | "reviewed" | "routine";
export type SlotMaster =
  | "company"
  | "ledger"
  | "stockItem"
  | "godown"
  // Classify Bank: a transaction type, an intercompany link (our half's
  // ledger GUID), an opposite entry (id), a narration value.
  | "type"
  | "link"
  | "entry"
  | "narration";

/** One assignable slot of a trade group on the auto-classify screen. */
export interface ReviewSlot {
  slot: string;
  field: string;
  master: SlotMaster;
  label: string;
  required: boolean;
  /** Current stored value (name resolved from Tally's cache by GUID). */
  currentId: string | null;
  currentName: string | null;
  /** The classifier's verdict (null until classified). */
  state: SlotState | null;
  assignedId: string | null;
  assignedName: string | null;
  confidence: number;
  suggestions: ScoredCandidate[];
  reason: string | null;
  /** Group roles the slot's options are drawn from (empty = all). */
  roles: string[];
  /** Not shown as its own row (a bank entry's type while it agrees with the
   *  entry — confirmed with the entry's last row). */
  hidden?: boolean;
}

/** A trade group's status — from the auto-classify + review system. */
export type TradeStatus = "unclassified" | "toAssign" | "toReview" | "reviewed" | "pushed" | "deleted";

export interface TradeReviewItem {
  groupId: number;
  status: TradeStatus;
  /** Slots holding a value that awaits review. */
  toReview: number;
  /** Slots with no value — the classifier wasn't definitive; choose. */
  toAssign: number;
  /** A corporate action other than a bonus — parked (docs/corporate-actions.md). */
  caPending: boolean;
  slots: ReviewSlot[];
}

export interface TradeReviewItems {
  items: TradeReviewItem[];
  learnedDecisions: number;
}

/** A human decision on one slot; `labelId` null clears it. */
export interface SlotDecision {
  slot: string;
  labelId: string | null;
  labelName: string | null;
  viaChip: boolean;
}

/** A charge kind's deductible-from-capital-gains default (global). */
export interface DeductibleDefault {
  kind: string;
  label: string;
  deductible: boolean;
  /** Differs from the built-in rule (everything but STT deductible). */
  customised: boolean;
}

/** A company's default ledger for a field, applied without review. */
export interface RoutineLedger {
  field: string;
  label: string;
  ledgerId: string | null;
  ledgerName: string | null;
  /** Group roles its picker is drawn from (empty = all ledgers). */
  roles: string[];
}

export interface TradeClassifyResult {
  groups: number;
  autoAssigned: number;
  undecided: number;
  conflicts: number;
}

export interface TradeSourceInfo {
  importId: number;
  fileName: string;
  fileExt: string;
  available: boolean;
  size: number;
}

export interface AdvancedLine {
  id: number | null;
  isin: string | null;
  symbol: string;
  securityName: string | null;
  action: "buy" | "sell" | "corporateAction";
  corporateAction: string | null;
  quantity: number;
  /** 1e-4 rupees. */
  rate: number;
  /** Paise. */
  amount: number;
  exchange: string | null;
  /** The assigned stock item (GUID), carried through unchanged. */
  stockItemGuid: string | null;
  stockItem: string;
}

export interface AdvancedCharge {
  id: number | null;
  kind: string;
  name: string;
  amount: number;
}

/** "Advanced edit" of values and lines; absent lines/charges are deleted. */
export interface TradeAdvancedEdit {
  groupId: number;
  comment: string;
  tradeDate: string;
  investor: string;
  demat: string | null;
  contractNo: string | null;
  netObligation: number | null;
  lines: AdvancedLine[];
  charges: AdvancedCharge[];
}

// --- Corporate actions (BharatStock API) -------------------------------------

export type CaKind = "bonus" | "split" | "rights" | "buyback" | "demerger" | "merger" | "other";

export type CaStatus = "ignored" | "notHeld" | "declined" | "needsInput" | "ready" | "created" | "pushed";

/** Action-level inputs, shared by every holding. Ratios read "ratioNew for
 *  every ratioOld held" (split/merger: the holding becomes old × new / old). */
export interface CaActionInputs {
  ratioNew: number | null;
  ratioOld: number | null;
  /** Demerger: cost moving to the demerged company, basis points. */
  costBps: number | null;
  /** Demerger / merger: the new company's Tally stock item — a *name*
   *  default (one action spans companies), matched per company when the
   *  vouchers are created; a holding can pin its own item by GUID. */
  newStockItem: string | null;
  /** Rights subscription / buyback price, 1e-4 rupees. */
  rate: number | null;
}

/** Per-holding inputs. */
export interface CaHoldingInputs {
  qty: number | null;
  rate: number | null;
  /** Bonus: capital ledger · rights: paid from · buyback: received in. */
  ledgerGuid: string | null;
  ledgerName: string | null;
  /** Demerger / merger: this company's new stock item (GUID; name = label). */
  newStockItemGuid?: string | null;
  newStockItem: string | null;
}

export interface CaSuggestion {
  id: string;
  name: string;
  reason: string;
}

export interface CaHoldingRow {
  id: number;
  /** Company GUID. */
  company: string;
  stockItemGuid: string;
  stockItem: string;
  godownGuid: string;
  godown: string;
  eligibleQty: number;
  warning: string | null;
  participated: boolean | null;
  inputs: CaHoldingInputs;
  qty: number | null;
  missing: string[];
  groupId: number | null;
  groupDeleted: boolean;
  pushed: boolean;
  ledgerSuggestions: CaSuggestion[];
  stockItemSuggestions: string[];
}

export interface CaActionRow {
  id: number;
  /** "NSE:RELIANCE" (else "BSE:…") — the security's key. */
  security: string;
  /** Current ISIN when known (informational). */
  isin: string | null;
  symbol: string | null;
  companyName: string | null;
  actionType: string;
  kind: CaKind;
  subject: string;
  exDate: string | null;
  recordDate: string | null;
  ratioFrom: number | null;
  ratioTo: number | null;
  faceValue: number | null;
  inputs: CaActionInputs;
  suggested: CaActionInputs;
  ignored: boolean;
  ignoreComment: string | null;
  status: CaStatus;
  holdings: CaHoldingRow[];
  fetchedAt: string;
  stockItemSuggestions: string[];
}

export interface CaFetchProgress {
  stage: "tally" | "api" | "holdings";
  current: number;
  total: number;
  label: string;
}

export interface CaFetchResult {
  companies: number;
  securities: number;
  fetched: number;
  newActions: number;
  updatedActions: number;
  mappingIssues: number;
  requests: number;
  remainingRequests: number;
  complete: boolean;
  error: string | null;
  warnings: string[];
}

export interface CaApiKeyStatus {
  id: string;
  masked: string;
  usedToday: number;
  limit: number;
  exhausted: boolean;
}

export interface CaOverview {
  keys: CaApiKeyStatus[];
  remainingRequests: number;
  initialFrom: string;
  lastRun: string | null;
  mappingIssues: number;
  needsInput: number;
  ready: number;
}

export type CaMappingStatus =
  | "ok"
  | "filled"
  | "missing"
  | "unlisted"
  | "duplicate"
  | "notFound"
  | "mismatch"
  | "needsConfirmation"
  | "error";

/** NSE / BSE tickers suggested for a stock item. */
export interface TickerSuggestion {
  nse: string | null;
  bse: string | null;
  name: string;
  isin: string;
  reason: string;
}

export interface CaStockMapping {
  /** Company GUID. */
  company: string;
  stockItemGuid: string;
  stockItem: string;
  /** The Tally ticker fields (or what was just filled into them). */
  nse: string | null;
  bse: string | null;
  security: string | null;
  status: CaMappingStatus;
  detail: string | null;
  apiSymbol: string | null;
  apiExchange: string | null;
  apiCompanyName: string | null;
  isin: string | null;
  nameScore: number | null;
  confirmed: boolean;
  suggestions: TickerSuggestion[];
  lastExDate: string | null;
  refetchFrom: string | null;
}

// --- Stock item creation -------------------------------------------------------

/** The prefilled "create stock item" form. */
export interface StockItemDraft {
  name: string;
  group: string;
  groups: string[];
  nse: string | null;
  bse: string | null;
  isin: string | null;
  source: string | null;
  existing: string | null;
  warnings: string[];
}

// --- Group roles (Settings → Tally groups) ----------------------------------

/** One role: the Tally groups (and their subgroups) that play it. Mirrors
 *  `GroupRoleRow`. An unset role uses its built-in guess (`hasFallback`) or
 *  filters nothing. */
export interface GroupRoleRow {
  key: string;
  kind: "ledger" | "stock";
  label: string;
  hint: string;
  groups: string[];
  hasFallback: boolean;
  /** What the built-in guess picks among the known groups. */
  guessed: string[];
}

export interface TallyGroupInfo {
  name: string;
  parent: string | null;
  companies: string[];
}

export interface GroupRolesView {
  roles: GroupRoleRow[];
  ledgerGroups: TallyGroupInfo[];
  stockGroups: TallyGroupInfo[];
  warnings: string[];
}

// --- IPO allotments (Corporate Actions → IPO allotments) ---------------------

/** A security in NSE's / BSE's lists (NSE + BSE of one ISIN merged). */
export interface ListedSecurity {
  isin: string;
  name: string;
  nse: string | null;
  bse: string | null;
  bseCode: string | null;
  sme: boolean;
}

/** One company · demat allotment of an IPO. */
export interface IpoAllotmentInput {
  /** Company GUID. */
  company: string;
  godownGuid: string;
  /** ISO date. */
  allotmentDate: string;
  qty: number;
  /** Allotment price, 1e-4 rupees. */
  rate: number;
  /** The ledger the application money was paid from. */
  ledgerGuid: string;
}

export interface CreateIpoArgs {
  security: ListedSecurity;
  /** Name for the stock item where a company doesn't have one yet (IPO only). */
  stockItemName: string;
  allotments: IpoAllotmentInput[];
  /** Every allotted company's stock item: an existing GUID, or null = create
   *  a new one named `stockItemName`. Required per company. */
  stockChoices: { company: string; stockItemGuid: string | null }[];
}

/** The stock item a company already has for the security in Tally (by
 *  ticker, else name) — pre-selected on the form; null ⇒ "create new". */
export interface IpoStockPlan {
  company: string;
  existing: TallyMasterRef | null;
  reason: string | null;
}

export interface IpoDraft {
  stockItemName: string;
  plans: IpoStockPlan[];
  /** Paid-from ledger suggestions per company GUID. */
  ledgerSuggestions: Record<string, CaSuggestion[]>;
  /** Allotments of this ISIN already booked. */
  existing: IpoAllotmentRow[];
}

export interface IpoAllotmentRow {
  groupId: number;
  company: string;
  allotmentDate: string;
  symbol: string;
  isin: string | null;
  securityName: string | null;
  stockItemGuid: string | null;
  stockItem: string;
  godownGuid: string | null;
  godown: string | null;
  qty: number;
  /** 1e-4 rupees. */
  rate: number;
  /** Paise. */
  amount: number;
  ledgerGuid: string | null;
  ledgerName: string | null;
  tallyVoucherId: string | null;
}

export interface IpoCreateResult {
  groups: number;
  /** "Company: stock item" for every stock item created in Tally. */
  createdItems: string[];
}

// --- Classify Bank (bank-entry auto-classifier) -----------------------------

/** A bank entry's transaction type. */
export type BankEntryType = "normal" | "contra" | "cashContra" | "fundTransfer" | "crossPosting" | "split";

export type BankReviewStatus =
  | "unclassified"
  | "potential"
  | "toAssign"
  | "toReview"
  | "reviewed"
  | "pushed"
  | "deleted";

/** A bank entry's status on Classify Bank — only `reviewed` entries push. */
export interface BankReviewItem {
  entryId: number;
  status: BankReviewStatus;
  entryType: BankEntryType;
  toReview: number;
  toAssign: number;
  slots: ReviewSlot[];
}

/** A slot's possible values (ids as the slot stores them). */
export interface SlotOptions {
  slot: string;
  options: { id: string; name: string }[];
}

export interface StatusCount {
  status: BankReviewStatus;
  count: number;
}

export interface BankReviewPage {
  rows: LedgerEntryRow[];
  items: BankReviewItem[];
  total: number;
  offset: number;
  counts: StatusCount[];
  learnedDecisions: number;
}

export interface BankEntryReview {
  entry: LedgerEntryRow;
  item: BankReviewItem;
  options: SlotOptions[];
  /** The linked transfer partner / cross-posting mirror / merged contra side. */
  partner: LedgerEntryRow | null;
  feasibleTypes: BankEntryType[];
  /** The entry's split lines (empty unless it is split). */
  splitLines: SplitLine[];
  /** This purchase's card fee lines (they follow its ledger). */
  feeEntryIds?: number[];
  /** The phone said two sides share it: what the split editor starts with. */
  splitProposal?: SplitProposalLine[];
}

/** What a type change would need, pre-decided by the classifier. */
export interface BankTypeOptions {
  entryId: number;
  targetType: BankEntryType;
  slots: ReviewSlot[];
  options: SlotOptions[];
}

export interface SeedImportReport {
  origin: string;
  records: number;
  imported: number;
  examples: number;
  skipped: number;
  reasons: string[];
}

/** One remembered decision near an entry (Classify Bank's "similar past
 *  decisions" — the kNN neighbours behind its suggestions). */
export interface SimilarDecision {
  labelId: string;
  labelName: string;
  similarity: number;
  weight: number;
  /** It votes for one of this entry's options. */
  votes: boolean;
  origin: "user" | "seed";
  uses: number;
  updatedAt: string;
  source: SimilarSource | null;
}

export interface SimilarSource {
  entryId: number;
  company: string;
  entryDate: string;
  amount: number;
  direction: "cr" | "dr";
  particulars: string | null;
  thisEntry: boolean;
}

export interface SlotNeighbours {
  slot: string;
  field: string;
  label: string;
  neighbours: SimilarDecision[];
}

/** A bulk review action on Classify Bank (each applied value is a decision). */
export type BankBulkAction =
  | { kind: "acceptAll" }
  | { kind: "setLedger"; ledgerId: string }
  /** An empty merged field skips the entry unless `blankMissing`. */
  | { kind: "setNarration"; segments: NarrationSegment[]; blankMissing?: boolean }
  | { kind: "convertRegular" }
  | { kind: "crossPost"; company: string; pair: string; head: string }
  | { kind: "delete"; reason: string }
  | { kind: "restore" }
  /** Take back every reviewed row (rewards reversed exactly, like ↺). */
  | { kind: "unreview" };

/** What Ctrl+Z on the Daybook reverted (`undo_bank_action`). */
export interface UndoResult {
  label: string;
  entryIds: number[];
  remaining: number;
}

export interface BankBulkResult {
  applied: number;
  decisions: number;
  skipped: { entryId: number; reason: string }[];
}

/** What a bulk Set narration would do (`bank_narration_preview`). */
export interface BankNarrationPreview {
  total: number;
  ready: number;
  readOnly: number;
  /** Per empty field (as the template spells it): how many entries lack it. */
  missing: { field: string; count: number }[];
  samples: { entryId: number; particulars: string; text: string | null; missing: string[] }[];
}

export interface SeedInfo {
  origin: string;
  examples: number;
  uses: number;
  updatedAt: string;
}

// --- Off-market trades & gifts (Corporate Actions → Off-market & gifts) ------

export interface OffMarketLineInput {
  stockItemGuid: string;
  action: "buy" | "sell";
  qty: number;
  /** 1e-4 rupees. */
  rate: number;
}

export interface OffMarketChargeInput {
  /** A charge kind (brokerage / stampDuty / demat / …). */
  kind: string;
  name: string;
  /** Paise, positive = a cost. */
  amount: number;
  ledgerGuid: string;
}

export interface CreateOffMarketArgs {
  company: string;
  godownGuid: string;
  tradeDate: string;
  counterparty: string;
  reference: string | null;
  partyLedgerGuid: string;
  narration: string | null;
  lines: OffMarketLineInput[];
  charges: OffMarketChargeInput[];
}

export interface GiftLotInput {
  /** The donor's acquisition date (ISO). */
  acquired: string;
  /** "Pur" / "Bonus" … */
  label: string;
  qty: number;
  /** Paise (0 for bonus shares). */
  cost: number;
}

export interface CreateGiftArgs {
  direction: "in" | "out";
  company: string;
  godownGuid: string;
  giftDate: string;
  stockItemGuid: string;
  counterparty: string;
  reference: string | null;
  ledgerGuid: string;
  narration: string | null;
  /** Gift given: shares drawn FIFO. */
  qty: number;
  /** Gift received: the donor's lots. */
  lots: GiftLotInput[];
}

export interface OffMarketRow {
  groupId: number;
  kind: "offMarket" | "giftIn" | "giftOut";
  company: string;
  date: string;
  counterparty: string | null;
  reference: string | null;
  godown: string | null;
  summary: string;
  qty: number;
  /** Paise; null for a gift given (its cost comes from the FIFO replay). */
  amount: number | null;
  charges: number;
  ledgerGuid: string | null;
  ledgerName: string | null;
  tallyVoucherId: string | null;
}

export interface OffMarketSuggestions {
  party: CaSuggestion[];
  giftIn: CaSuggestion[];
  giftOut: CaSuggestion[];
  /** Charge kind → expense ledgers. */
  charges: Record<string, CaSuggestion[]>;
}

// --- Mobile sync (Devices screen) -------------------------------------------

/** A paired phone with its transaction counts by match status. */
export interface MobileDevice {
  id: string;
  name: string;
  /** Company GUID chosen at pairing. */
  company: string;
  /** Epoch milliseconds. */
  pairedAt: number;
  lastSyncAt: number | null;
  lastAddr: string | null;
  appVersion: string | null;
  rulesVersion: string | null;
  revoked: boolean;
  revokedAt: number | null;
  pendingCount: number;
  unboundCount: number;
  unmatchedCount: number;
  /** Tied matches awaiting a decision (resolved in a later phase). */
  ambiguousCount: number;
}

export interface MobilePairStart {
  /** Identifies the token for `mobilePairStatus`. */
  pairingId: string;
  /** The JSON string the QR encodes (PROTOCOL.md §2.1). */
  qrPayload: string;
  /** The QR rendered as a standalone SVG. */
  qrSvg: string;
  /** Epoch milliseconds. */
  expiresAt: number;
  port: number;
  certFingerprint: string;
  addresses: string[];
}

export type MobilePairStatus =
  | { status: "pending" }
  | { status: "paired"; device: MobileDevice }
  | { status: "expired" };

export interface MobileSyncStatus {
  /** A sync identity exists on this machine. */
  setUp: boolean;
  listening: boolean;
  port: number | null;
  addresses: string[];
  certFingerprint: string | null;
  desktopName: string | null;
  /** The database is unlocked (while locked, pushes go to the spool). */
  unlocked: boolean;
}

/** An account the phone reported that has no ledger yet. */
export interface MobileUnboundAccount {
  company: string;
  institution: string;
  /** bank | creditCard | debitCard | prepaid | wallet | upi | unknown */
  kind: string;
  tail: string;
  proposedLedgerGuid: string | null;
  proposedLedgerName: string | null;
  /** Transactions waiting for the binding. */
  txnCount: number;
}

/** A phone transaction the desktop user has to resolve (tied or unmatched). */
/** One phone transaction (Bank › Phone transactions), any state. */
export interface MobileTxnRow {
  uuid: string;
  deviceName: string;
  company: string;
  entryDate: string;
  /** Epoch ms. */
  txnAt: number;
  amount: number;
  deposit: boolean;
  counterparty: string | null;
  givenName: string | null;
  notes: string | null;
  reference: string | null;
  currency: string;
  institution: string | null;
  accountTail: string | null;
  ledgerName: string | null;
  /** unbound | pending | ambiguous | matched | unmatched | duplicate | ignored */
  status: string;
  reason: string | null;
  matchedEntry: EntryRef | null;
  matchedOn: string | null;
  dismissedComment: string | null;
  sms: string | null;
  smsSender: string | null;
  /** sms | manual | mail */
  source: string;
  mail: MobileMail | null;
}

export interface MobileMatchItem {
  uuid: string;
  deviceName: string;
  company: string;
  /** YYYY-MM-DD */
  entryDate: string;
  /** Absolute paise. */
  amount: number;
  deposit: boolean;
  counterparty: string | null;
  reference: string | null;
  currency: string;
  accountTail: string | null;
  ledgerName: string | null;
  /** ambiguous | unmatched */
  status: string;
  /** tie | noCandidate | foreignCurrency */
  reason: string | null;
  /** The tied entries (ambiguous rows only). */
  candidates: EntryRef[];
}

/** An external tool of the contract-note import (`trades::tool_check`). */
export type TradeTool = "converter" | "aiFix";

/** Settings' resolved command line + `--version` test of a tool. */
export interface TradeToolCheck {
  commandLine: string;
  /** Where the command resolves on PATH (null = not found there). */
  resolvedPath: string | null;
  found: boolean;
  version: string | null;
  error: string | null;
  /** A test run happened (vs only the command line described). */
  tested: boolean;
}

// --- Reports (read-only; mirrors models.rs Report*) -------------------------

/** Unpushed movement of one ledger, paise, debit-positive. */
export interface ReportSums {
  before: number;
  dr: number;
  cr: number;
  count: number;
}

export interface ReportLedger {
  guid: string;
  name: string;
  parent: string;
  inTally: boolean;
  revenue: boolean;
  tallyOpening: number;
  tallyDr: number;
  tallyCr: number;
  tallyClosingCheck: number | null;
  unpushed: ReportSums;
  reviewed: ReportSums;
}

export interface ReportGroup {
  name: string;
  parent: string;
}

export interface TrialBalanceReport {
  company: string;
  companyName: string;
  from: string | null;
  to: string | null;
  yearStart: string | null;
  tallyOk: boolean;
  tallyReadAt: string;
  warnings: string[];
  groups: ReportGroup[];
  ledgers: ReportLedger[];
  unpushedCount: number;
  unreviewedCount: number;
  unclassifiedCount: number;
  unpushedTradeGroups: number;
  mismatched: string[];
}

export interface ReportVoucherLine {
  date: string | null;
  source: "tally" | "unpushed";
  entryId: number | null;
  voucherType: string;
  voucherNo: string;
  particulars: string;
  narration: string;
  dr: number;
  cr: number;
  reviewed: boolean;
  status: string;
}

export interface LedgerVoucherReport {
  tallyOk: boolean;
  warnings: string[];
  lines: ReportVoucherLine[];
}

export interface UnpushedSpan {
  from: string | null;
  to: string | null;
  count: number;
}

/** Test build only: the companies it may write to in Tally (GUIDs). */
export interface TestWriteCompanies {
  isTestBuild: boolean;
  companies: string[];
}

/** Settings › Usage statistics. */
export interface TelemetryStatus {
  /** The user's switch (default on). */
  enabled: boolean;
  /** A PostHog key exists; without one nothing is ever sent. */
  keyConfigured: boolean;
  /** real | test */
  build: string;
}

/** Settings › Mailed statements (`commands::sources`). */
export interface SourcesDocCounts {
  /** Statements collected and not yet imported or dismissed (locked ones excluded). */
  statementsNew: number;
  contractNotesNew: number;
  /** Files still locked at Sources: they come again once a password opens them. */
  locked: number;
  /** Files Sources didn't serve yet (tried again on later rounds). */
  unfetched: number;
  total: number;
}

export interface SourcesStatus {
  paired: boolean;
  url: string | null;
  label: string | null;
  /** Unix seconds. */
  pairedAt: number | null;
  lastSyncAt: number | null;
  lastError: string | null;
  counts: SourcesDocCounts;
}

export interface SourcesSync {
  received: number;
  status: SourcesStatus;
}

/** One account of a mailed statement on Import statement's queue. */
export interface SourcesQueuePart {
  part: number;
  /** The account / card number as printed (may be masked). */
  entity: string | null;
  rows: number;
  periodFrom: string | null;
  periodTo: string | null;
  /** Already saved (from the queue or a file picked by hand). */
  imported: boolean;
}

/** A mailed statement waiting on Import statement (`sources_statement_queue`). */
export interface SourcesQueueItem {
  id: string;
  /** ready · locked (no password opens it yet) · unreadable */
  status: "ready" | "locked" | "unreadable";
  fileName: string;
  from: string;
  subject: string;
  mailedAt: string;
  memberName: string | null;
  /** What doesn't add up, in Sources' words. */
  problems: string[];
  /** Empty when Sources has no reading (locked, or unreadable without one). */
  parts: SourcesQueuePart[];
  readingError: string | null;
}

/** A mailed contract note waiting on Import trades (`sources_contract_queue`). */
export interface SourcesContractItem {
  id: string;
  /** ready · locked (no password opens it yet) · unreadable */
  status: "ready" | "locked" | "unreadable";
  fileName: string;
  from: string;
  subject: string;
  mailedAt: string;
  memberName: string | null;
  problems: string[];
  /** Downloaded: it can be previewed. */
  hasFile: boolean;
  /** Why the download failed (tried again later). */
  fileError: string | null;
}
