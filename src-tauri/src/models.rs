//! Domain types crossing the IPC boundary.
//!
//! Keep in sync with `src/lib/types.ts`. All structs serialize camelCase.
//! Money is integer paise everywhere (never floats); for ledger entries the
//! amount is positive and direction is carried by which side holds the bank
//! ledger. **Ledgers are referenced by Tally GUID**; names are cached for
//! display and may go stale.

use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};

// --- Tally masters (cached) ------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TallyCompany {
    /// Canonical reference — every stored `company` is this GUID.
    pub guid: String,
    /// Current name (display; resolved live before any write).
    pub name: String,
}

/// Is Tally up, and are all of Tally Bridge's companies open in it?
/// (`tally_status`; drives the "open these companies in Tally" alert.)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TallyStatus {
    /// `ready` (Tally answers), `launched` (we started it and it came up) or
    /// `unreachable` (see `message`).
    pub state: String,
    /// Why Tally can't be used and what to do — set when `unreachable`.
    pub message: Option<String>,
    /// The configured endpoint, for messages.
    pub endpoint: String,
    /// Companies currently open (loaded) in Tally — empty when unreachable.
    pub open_companies: Vec<TallyCompany>,
    /// Tally Bridge companies that are **not** open in Tally (only meaningful
    /// when Tally answered).
    pub missing: Vec<TallyCompany>,
}

/// The company picker (initial setup, Settings → Companies): what Tally has
/// open right now and which companies already belong to Tally Bridge.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CompanyChoices {
    pub open: Vec<TallyCompany>,
    pub bridge: Vec<TallyCompany>,
    /// Set when Tally couldn't be reached (then `open` is empty).
    pub warning: Option<String>,
}

/// The configurable Tally connection (host + port). Blank values fall back to
/// `localhost:9000` when the endpoint is built.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TallyConnection {
    pub host: String,
    pub port: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TallyLedger {
    /// Canonical reference — every entry points at a ledger by this.
    pub guid: String,
    pub name: String,
    pub parent: Option<String>,
    /// Plays the Bank or Bank-OD role (see `group_roles`).
    pub is_bank: bool,
    /// Plays the Bank-OD role (overdraft / cash credit): its statements print
    /// balances negated, and it is not "money" for the voucher type.
    #[serde(default)]
    pub is_od: bool,
    /// In a Cash-in-Hand group. Cash ledgers are not external counterparts —
    /// a bank↔cash movement (ATM/withdrawal/deposit) is a contra, so they are
    /// excluded from the external-ledger picker and offered via cash-contra
    /// confirmation instead.
    #[serde(default)]
    pub is_cash: bool,
    /// Account/card number from `<BANKDETAILS>`, possibly masked.
    pub bank_account_no: Option<String>,
    pub opening_balance: Option<i64>,
    pub closing_balance: Option<i64>,
    /// In a "Family Loans" or "Add-on Cards" group — eligible for
    /// intercompany linking via the LINKEDCOMPANY/LINKEDLEDGER UDFs.
    pub link_group: Option<LinkGroupKind>,
    /// `<LINKEDCOMPANY>`/`<LINKEDLEDGER>` UDF values currently set on this
    /// ledger in Tally, if any: the linked company's and ledger's GUIDs (as
    /// written by the app). Used to discover pre-existing links.
    pub linked_company_guid: Option<String>,
    pub linked_ledger_guid: Option<String>,
    /// The PARENTCARDLEDGER UDF of an add-on card ledger (the add-on holder's
    /// side): the GUID of the parent card's ledger, in the linked company.
    #[serde(default)]
    pub parent_card_ledger_guid: Option<String>,
    /// Every role (`group_roles::ROLES` key) this ledger plays, from its
    /// group and the user's group-role settings — what pickers filter by.
    #[serde(default)]
    pub roles: Vec<String>,
}

/// What kind of intercompany pair a linkable ledger is on: a Family-Loan or
/// Add-on-Card ledger (from its group's role), or an ordinary income /
/// expense head linked to its counterpart in another company (e.g. pocket
/// money: the parent's expense ↔ the child's income). An `IncomeExpense`
/// head isn't linkable by its group — it becomes one by being on a link
/// (`db::cache::mark_linked_heads`), and from then on it is a pair ledger,
/// no longer an external head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkGroupKind {
    FamilyLoan,
    AddonCard,
    IncomeExpense,
}

impl LinkGroupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LinkGroupKind::FamilyLoan => "familyLoan",
            LinkGroupKind::AddonCard => "addonCard",
            LinkGroupKind::IncomeExpense => "incomeExpense",
        }
    }
}

impl std::str::FromStr for LinkGroupKind {
    type Err = ();

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "familyLoan" => Ok(LinkGroupKind::FamilyLoan),
            "addonCard" => Ok(LinkGroupKind::AddonCard),
            "incomeExpense" => Ok(LinkGroupKind::IncomeExpense),
            _ => Err(()),
        }
    }
}

/// A cached list returned to the UI, with provenance so the UI can show a
/// "stale cache" warning and a refresh affordance.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyList {
    pub companies: Vec<TallyCompany>,
    pub stale: bool,
    pub from_cache: bool,
    pub fetched_at: Option<NaiveDateTime>,
    pub warning: Option<String>,
}

/// A named Tally master with no fields of its own beyond identity — stock
/// items and godowns. Voucher XML references these by **name**; the GUID is
/// kept only as cache metadata.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TallyMasterRef {
    pub name: String,
    /// Canonical reference (empty only for a group Tally sent without one).
    pub guid: String,
    /// The group it sits under (stock items; empty for godowns).
    #[serde(default)]
    pub parent: Option<String>,
    /// Stock roles it plays (`shares` / `etf`), from its stock group.
    #[serde(default)]
    pub roles: Vec<String>,
}

/// A cached stock-item/godown list with provenance (mirrors [`LedgerList`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TallyMasterList {
    pub items: Vec<TallyMasterRef>,
    /// Roles that filter (configured, or guessed) — a picker drawing on a
    /// role not listed here offers every item.
    #[serde(default)]
    pub active_roles: Vec<String>,
    pub stale: bool,
    pub from_cache: bool,
    pub fetched_at: Option<NaiveDateTime>,
    pub warning: Option<String>,
}

/// One batch-wise closing-stock line from Tally (trade push: FIFO source and
/// the Stock Summary baseline). Never persisted — fetched live each time.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StockBatchBalance {
    pub stock_item: String,
    pub godown: Option<String>,
    pub batch: String,
    /// Acquisition date (Tally `MFDON`), the FIFO ordering key.
    pub acquired: Option<NaiveDate>,
    /// Closing balance in whole units (may be negative for a short position).
    pub qty: i64,
    /// Closing rate in 1e-4 rupees (0 when Tally doesn't return one).
    pub rate: i64,
    /// Acquisition cost of the batch in paise, positive (Tally's `OPENINGVALUE`,
    /// stored negative for an asset, taken absolute). The demerger renderer
    /// splits this across the retained and demerged holdings; 0 for a zero-cost
    /// (bonus/gift) lot.
    pub value: i64,
}

/// One row of the trade push's **Stock Summary** tab: a stock item's holding
/// in a godown — Tally's current quantity, the FIFO replay's projection at the
/// holdings report's date, and the report's quantity it must match.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldingRow {
    pub stock_item: String,
    pub stock_item_guid: Option<String>,
    pub godown: String,
    pub godown_guid: Option<String>,
    /// Quantity in Tally now (live batch snapshot).
    pub tally_qty: i64,
    /// Net movement of the still-pending groups up to `as_of`.
    pub pending_qty: i64,
    /// Replayed holding at the close of `as_of` (every voucher, pushed and
    /// pending, over the snapshot) — what Tally will hold once pushed.
    pub projected: i64,
    /// The holdings report's quantity (None = no report for the godown, or
    /// the stock isn't in it).
    pub report_qty: Option<i64>,
    /// The report's date (None = no report for the godown).
    pub as_of: Option<NaiveDate>,
    /// matched | mismatch | noReport
    pub status: String,
    /// The override comment the user gave for this row (echoed back).
    pub override_comment: Option<String>,
    /// The instrument class deciding the holding period (`trades::holding_period`).
    pub instrument_class: String,
    pub class_overridden: bool,
}

/// A user's override of a holdings mismatch for one (godown, stock item):
/// the groups touching it may push; the comment is stored on each of them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldingOverride {
    /// Company GUID.
    pub company: String,
    pub godown: String,
    pub stock_item: String,
    pub comment: String,
}

/// One row of an uploaded holdings report, with the stock item it maps to.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldingsReportRow {
    pub index: usize,
    pub isin: Option<String>,
    pub symbol: Option<String>,
    pub name: Option<String>,
    pub qty: i64,
    pub stock_item_guid: Option<String>,
    pub stock_item: Option<String>,
    /// isin | ticker | name | user — how the row was mapped (None = unmapped).
    pub mapped_by: Option<String>,
}

/// A holdings-report **section** assigned to one of a company's godowns (the
/// report the push checks that godown against).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldingsReportInfo {
    /// The report file's id.
    pub id: i64,
    pub section: usize,
    /// The investor / account name the section prints.
    pub label: Option<String>,
    pub company: String,
    pub godown_guid: String,
    pub godown: String,
    pub file_name: String,
    pub as_of: NaiveDate,
    /// file | assumed | user
    pub as_of_source: String,
    pub uploaded_at: String,
    /// user | clientCode | investor | holdings
    pub assigned_by: String,
    pub headers: Vec<String>,
    /// Quantity-like columns the user can switch to.
    pub qty_columns: Vec<usize>,
    pub qty_column: usize,
    pub rows: Vec<HoldingsReportRow>,
}

/// A godown a report section can be assigned to.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldingsTarget {
    pub company: String,
    pub godown_guid: String,
    pub godown: String,
}

/// One section of an uploaded holdings report and where it goes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldingsReportSection {
    pub index: usize,
    pub label: Option<String>,
    pub client_code: Option<String>,
    pub rows: usize,
    /// assigned | unassigned | ignored | superseded
    pub status: String,
    pub target: Option<HoldingsTarget>,
    /// user | clientCode | investor | holdings (when assigned)
    pub assigned_by: Option<String>,
    /// Why it is unassigned / superseded.
    pub note: Option<String>,
    /// Ranked suggestions, with the share of rows each godown's projection
    /// agrees with (0–1).
    pub candidates: Vec<(HoldingsTarget, f64)>,
}

/// The outcome of uploading one holdings-report file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldingsUploadResult {
    pub file_name: String,
    pub report_id: Option<i64>,
    /// Sections (investors / accounts) found in it.
    pub sections: usize,
    pub error: Option<String>,
}

/// An uploaded holdings report file (one may cover several investors).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldingsReportFile {
    pub id: i64,
    pub file_name: String,
    pub as_of: NaiveDate,
    /// file | assumed | user
    pub as_of_source: String,
    pub uploaded_at: String,
    pub headers: Vec<String>,
    pub qty_columns: Vec<usize>,
    pub qty_column: usize,
    pub sections: Vec<HoldingsReportSection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerList {
    pub ledgers: Vec<TallyLedger>,
    /// Roles that filter (configured, or guessed) — a picker drawing on a
    /// role not listed here offers every ledger.
    #[serde(default)]
    pub active_roles: Vec<String>,
    pub stale: bool,
    pub from_cache: bool,
    pub fetched_at: Option<NaiveDateTime>,
    pub warning: Option<String>,
}

// --- Statement parsing -----------------------------------------------------

/// Key figures from a statement's summary block. Money is signed integer
/// paise (an overdrawn account is negative); counts are plain integers. Any
/// field may be absent if the statement omits it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementBalances {
    pub opening: Option<i64>,
    pub closing: Option<i64>,
    pub total_debits: Option<i64>,
    pub total_credits: Option<i64>,
    pub debit_count: Option<i64>,
    pub credit_count: Option<i64>,
}

/// One normalized transaction from the parser (pre-enrichment).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedTransaction {
    pub txn_date: NaiveDate,
    pub particulars: String,
    /// Integer paise; positive = credit (Cr), negative = debit (Dr).
    pub amount: i64,
    /// Unique transaction number from the statement, if the file carries a
    /// usable one (cheque/UTR/ref). Trivial placeholders are dropped.
    pub reference: Option<String>,
    /// Running (closing) balance on this row, if the statement has it.
    pub running_balance: Option<i64>,
    /// The original row fields, kept as import metadata.
    pub raw: Vec<String>,
    /// Who used the card (a card statement's primary / add-on holder name).
    #[serde(default)]
    pub card_holder: Option<String>,
    /// The add-on card number printed beside the holder, if any.
    #[serde(default)]
    pub card_holder_card: Option<String>,
}

/// The parser's raw output for a statement file (before DB/Tally context is
/// applied to build an [`ImportPreview`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedStatement {
    pub entity: Option<String>,
    /// The statement period declared in its metadata ("Statement Period :
    /// 01/04/2026 to 30/04/2026"), if any.
    pub period_from: Option<NaiveDate>,
    pub period_to: Option<NaiveDate>,
    pub delimiter: String,
    pub headers: Vec<String>,
    pub transactions: Vec<ParsedTransaction>,
    pub balances: StatementBalances,
    pub skipped_leading: usize,
    pub skipped_trailing: usize,
    pub warnings: Vec<String>,
}

/// One passbook line typed on Bank › Passbook entry (paise; exactly one of
/// `withdrawal` / `deposit`). `balance` is the printed balance in the app's
/// sign convention: positive in credit, negative when overdrawn.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PassbookRow {
    pub date: NaiveDate,
    pub particulars: String,
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub withdrawal: Option<i64>,
    #[serde(default)]
    pub deposit: Option<i64>,
    #[serde(default)]
    pub balance: Option<i64>,
}

/// The balance a passbook entry should open at (`passbook_opening`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PassbookOpening {
    /// Statement sign (positive = credit balance); `None` when unknown.
    pub expected_opening: Option<i64>,
    pub warning: Option<String>,
}

// --- Splitwise import ------------------------------------------------------

/// A Splitwise "Export as spreadsheet" CSV, read (`read_splitwise`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitwiseFileInfo {
    pub file_name: String,
    /// The member columns after Date · Description · Category · Cost · Currency.
    pub members: Vec<String>,
    pub row_count: usize,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub currencies: Vec<String>,
}

/// The share the user typed for one row, overriding the inferred one (paise;
/// 0 = leave the row out).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitwiseShareOverride {
    pub line: usize,
    pub share: i64,
}

/// One Splitwise row as seen from the chosen member ("you").
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitwiseRowView {
    /// 1-based row in the file, header = 1 (the key for typed shares).
    pub line: usize,
    pub date: NaiveDate,
    pub description: String,
    pub category: String,
    /// The whole bill (paise).
    pub cost: i64,
    pub currency: String,
    /// Your net on the row as Splitwise prints it: paid − share.
    pub net: i64,
    /// What you paid, when it can be told from the nets.
    pub paid: Option<i64>,
    /// Your share (inferred or typed); `None` = it can't be told.
    pub share: Option<i64>,
    /// expense · settlement · notInvolved · needsShare · otherCurrency · beforeStart
    pub kind: String,
    /// Booked by this import (an expense share ≠ 0, in the file's currency).
    pub included: bool,
    /// The share was typed by the user.
    pub overridden: bool,
    /// How the share was worked out / why the row is left out.
    pub note: String,
}

/// Every row of the file from one member's side plus the totals that explain
/// the booking (`analyse_splitwise`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitwiseAnalysis {
    pub member: String,
    pub currency: String,
    pub rows: Vec<SplitwiseRowView>,
    /// Shares booked by this import (Σ included shares).
    pub shares_total: i64,
    /// What you paid on the expenses (where known) — the bank side.
    pub paid_total: i64,
    /// Net of the settle-up rows from the start date on (they come from the bank).
    pub settlements_net: i64,
    /// Your Splitwise balance before the start date (Σ nets) — the Splitwise
    /// ledger's opening for this file.
    pub opening_before_start: i64,
    /// Your balance as the file's "Total balance" row prints it, else Σ nets.
    pub total_balance: i64,
    pub needs_share: usize,
}

// --- Import preview (enriched) ---------------------------------------------

/// Outcome of confirming the statement's account against the chosen ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityMatch {
    /// Account number extracted from the statement file.
    pub extracted: Option<String>,
    /// Account number on the selected ledger (from `<BANKDETAILS>`).
    pub ledger_account: Option<String>,
    /// matched | mismatch | unknown (could not confirm either way).
    pub status: String,
    pub message: String,
}

/// Outcome of reconciling the statement's balances against expectations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BalanceCheck {
    /// ok | warning | severe
    pub severity: String,
    pub message: String,
    /// Opening we expected (Tally book balance, or carried from prior
    /// un-imported transactions) vs. what the statement declares.
    pub expected_opening: Option<i64>,
    pub statement_opening: Option<i64>,
    /// Closing the transactions sum to vs. what the statement declares.
    pub computed_closing: Option<i64>,
    pub statement_closing: Option<i64>,
    /// Whether the per-row running balances are internally consistent.
    pub running_consistent: bool,
}

/// Result of re-evaluating balances against Tally (after the user fixed a
/// historic entry there): the refreshed book balance and the recomputed
/// `expected_opening` the preview's reconciliation should anchor on.
/// Where a statement's expected opening is anchored: Tally's balance as of
/// the day before `from_date` (the first kept row's date) + our pending
/// entries before it + `leading_duplicate_net` (skipped, already-imported rows
/// dated on that day ahead of the first kept row; statement sign, paise).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpeningAnchorPoint {
    pub from_date: Option<NaiveDate>,
    pub leading_duplicate_net: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BalanceReeval {
    /// Recomputed expected opening (= -book_balance + net_pending), in the
    /// statement's sign convention. `None` if Tally has no balance for it.
    pub expected_opening: Option<i64>,
    /// The refreshed Tally book (closing) balance for the account.
    pub tally_closing_balance: Option<i64>,
    /// Net of our active, not-yet-pushed entries for the account.
    pub net_pending: i64,
    /// Set when Tally was unreachable and the cached balance was used instead.
    pub warning: Option<String>,
}

/// A human-meaningful, statement-independent reference to a transaction. The
/// `id` is carried only for navigation/backtracking; everything the user sees
/// is built from the transaction's own fields (account, amount, direction,
/// date), so the statement a transaction came from holds no significance.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryRef {
    pub id: i64,
    /// The bank ledger (account) this transaction belongs to.
    pub ledger_name: String,
    /// Masked last-4 of that account, for display (e.g. "8164").
    pub account_tail: Option<String>,
    pub company: String,
    pub entry_date: NaiveDate,
    /// Positive paise.
    pub amount: i64,
    /// "cr" (deposit) | "dr" (withdrawal).
    pub direction: String,
}

/// A detected contra or fund-transfer candidate on a preview row: which of our
/// accounts the narration references, and the opposite-side entry if one is
/// already imported.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferCandidate {
    /// "contra" (same company) | "fundTransfer" (cross company).
    pub kind: String,
    /// The account the narration references (where the money went to / from).
    pub counterpart_guid: String,
    pub counterpart_ledger: String,
    pub counterpart_company: String,
    /// The opposite-side entry, if already imported (auto-merge/link on save).
    pub partner: Option<EntryRef>,
    pub hint: String,
}

/// A parsed transaction enriched with idempotency and transfer flags for
/// review before saving.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRow {
    pub txn_date: NaiveDate,
    pub particulars: String,
    pub amount: i64,
    pub reference: Option<String>,
    pub running_balance: Option<i64>,
    pub raw: Vec<String>,
    #[serde(default)]
    pub card_holder: Option<String>,
    #[serde(default)]
    pub card_holder_card: Option<String>,
    pub dedupe_key: String,
    pub occurrence_index: i64,
    /// Existing active entry this overlaps (already imported, perhaps via a
    /// different statement). Such rows are skipped unless overridden.
    pub duplicate_of: Option<EntryRef>,
    /// Duplicated within this very file.
    pub within_file_duplicate: bool,
    /// Contra / fund-transfer detection, if the narration references one of our
    /// accounts. At most one kind per row (contra takes precedence).
    pub transfer: Option<TransferCandidate>,
    /// Default decision: skip duplicates, keep the rest.
    pub skip: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    pub file_name: String,
    pub file_hash: String,
    pub company: String,
    pub bank_ledger_guid: String,
    pub bank_ledger_name: String,
    pub entity: Option<String>,
    /// The statement period declared in the file, if found (editable on the
    /// preview; saved as the statement's coverage).
    pub period_from: Option<NaiveDate>,
    pub period_to: Option<NaiveDate>,
    pub delimiter: String,
    pub headers: Vec<String>,
    pub balances: StatementBalances,
    pub entity_match: EntityMatch,
    pub balance_check: BalanceCheck,
    /// Where `balance_check.expected_opening` was anchored (the default
    /// skips' first kept row); the UI re-anchors when the user's skips move it.
    pub opening_anchor: OpeningAnchorPoint,
    pub rows: Vec<PreviewRow>,
    pub skipped_leading: usize,
    pub skipped_trailing: usize,
    pub warnings: Vec<String>,
    /// This exact file was already imported (hash match).
    pub already_imported: bool,
}

// --- Confirm / persist -----------------------------------------------------

/// Per-row decision sent back from the preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmRow {
    pub txn_date: NaiveDate,
    pub particulars: String,
    pub amount: i64,
    pub reference: Option<String>,
    pub running_balance: Option<i64>,
    pub raw: Vec<String>,
    #[serde(default)]
    pub card_holder: Option<String>,
    #[serde(default)]
    pub card_holder_card: Option<String>,
    pub dedupe_key: String,
    pub occurrence_index: i64,
    /// User chose to skip (treated as a soft-deleted entry).
    pub skip: bool,
    /// Required when skipping or when overriding a duplicate.
    pub comment: Option<String>,
    /// Import anyway despite a duplicate/contra flag.
    pub override_duplicate: bool,
    /// The detected transfer, echoed back so the backend can auto-merge/link
    /// or leave a signature. `None` for a normal transaction.
    #[serde(default)]
    pub transfer: Option<ConfirmTransfer>,
}

/// The transfer decision carried back from the preview for one row.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmTransfer {
    /// "contra" | "fundTransfer".
    pub kind: String,
    pub counterpart_guid: String,
    pub counterpart_ledger: String,
    pub counterpart_company: String,
    /// Opposite-side entry found at preview time, if any.
    #[serde(default)]
    pub partner_id: Option<i64>,
    /// The user cleared the tag in the import grid: save as a normal entry (no
    /// merge, no signature), but keep the detection in metadata for the record.
    #[serde(default)]
    pub cleared: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmImportArgs {
    pub company: String,
    pub bank_ledger_guid: String,
    pub bank_ledger_name: String,
    pub file_name: String,
    pub file_hash: String,
    pub entity: Option<String>,
    pub entity_verified: bool,
    pub balances: StatementBalances,
    /// Import allowed despite a severe balance/entity warning.
    pub override_balance: bool,
    pub override_comment: Option<String>,
    /// The parsed statement's column headers, persisted on the statement so the
    /// original row can be shown (header -> value) on expand and offered as
    /// @mention fields. Defaulted for older callers.
    #[serde(default)]
    pub headers: Vec<String>,
    /// The statement period (as parsed, or corrected on the preview). The saved
    /// coverage is this range widened to the kept rows' dates; `None` = the
    /// kept rows' dates alone.
    #[serde(default)]
    pub period_from: Option<NaiveDate>,
    #[serde(default)]
    pub period_to: Option<NaiveDate>,
    /// The ledger the import screen suggested for this file (if any); the
    /// chosen one is taught to the statement-account learner either way.
    #[serde(default)]
    pub suggested_ledger_guid: Option<String>,
    /// Saved from Import statement's queue of mailed statements: the queued
    /// file (`sources_docs.id`) leaves the queue once every account is in.
    #[serde(default)]
    pub sources_doc_id: Option<String>,
    pub rows: Vec<ConfirmRow>,
}

/// Which company · bank ledger a statement file belongs to, read from the
/// file (`ingest::account`) before anything else is chosen.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementAccountGuess {
    /// The account / card number found in the file.
    pub entity: Option<String>,
    /// Ranked, best first.
    pub suggestions: Vec<AccountSuggestion>,
    /// The best is sure enough to preselect.
    pub sure: bool,
    /// A mailed statement: the company of the mailbox it came to (a hint,
    /// preselected only when the file itself says nothing sure).
    #[serde(default)]
    pub member_company: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSuggestion {
    pub company: String,
    pub company_name: String,
    pub ledger_guid: String,
    pub ledger_name: String,
    pub score: f32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSaveResult {
    pub statement_id: i64,
    /// Active entries written.
    pub saved: usize,
    /// Skipped duplicates recorded as soft-deleted entries.
    pub skipped: usize,
    /// Entries flagged as potential contras for review.
    pub contra_flagged: usize,
    /// Entries flagged as potential cross-company fund transfers for review.
    pub fund_transfer_flagged: usize,
    /// Entries auto-merged (contra) or auto-linked (fund transfer) on save
    /// because the opposite side was already present.
    pub merged: usize,
}

// --- Ledger entry grid -----------------------------------------------------

/// One row of the editable ledger-entries grid.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerEntryRow {
    pub id: i64,
    pub statement_id: i64,
    pub entry_date: NaiveDate,
    pub debit_ledger_guid: Option<String>,
    pub credit_ledger_guid: Option<String>,
    pub debit_ledger_name: Option<String>,
    pub credit_ledger_name: Option<String>,
    pub debit_locked: bool,
    pub credit_locked: bool,
    /// Positive paise; direction is carried by which side is the bank ledger.
    pub amount: i64,
    pub narration: String,
    pub running_balance: Option<i64>,
    /// incomplete | valid
    pub status: String,
    pub deleted: bool,
    pub deleted_comment: Option<String>,
    pub overridden: bool,
    pub override_comment: Option<String>,
    /// none | potential | merged | superseded
    pub contra_status: String,
    /// The contra counterpart (merged survivor's other side, or a potential
    /// match), as a human reference.
    pub contra_partner: Option<EntryRef>,
    /// none | potential | linked
    pub fund_transfer_status: String,
    /// The linked fund-transfer counterpart in the other company.
    pub fund_transfer_partner: Option<EntryRef>,
    /// none | posted
    pub cross_post_status: String,
    /// The cross-posting counterpart (the generated mirror, or the source
    /// entry it was generated from), in the cross-posted company.
    pub cross_post_partner: Option<EntryRef>,
    /// This entry is a generated mirror (the cross-posted company's side),
    /// not imported from a statement.
    pub is_mirror: bool,
    /// Set once the entry has been pushed to Tally as a voucher; the row becomes
    /// read-only. Push is not wired yet — this only drives the read-only state.
    pub tally_voucher_id: Option<String>,
    /// Derived effective transaction kind: normal | contra | fundTransfer |
    /// crossPosting (priority: crossPosting → contra → fundTransfer → normal).
    pub entry_type: String,
    /// The original contra/fund-transfer detection, preserved in metadata even
    /// if the user cleared the tag — always shown in the Day Book.
    pub transfer_detection: Option<TransferDetection>,
    /// Enrichment applied from a matched expense report, if any (from metadata).
    pub expense: Option<ExpenseEnrichment>,
    /// The original statement narration (parser particulars), preserved on
    /// import. The editable `narration` now defaults to blank, so this is shown
    /// as ghost text / reference and never overwritten. `None` for entries
    /// imported before this was preserved.
    pub statement_narration: Option<String>,
    /// The company this entry's statement belongs to (entries span companies in
    /// the Day Book, so it is carried per-row).
    pub company: String,
    /// The entry's statement was imported with a balance override (a severe
    /// reconciliation mismatch forced through). The reason lives on the
    /// statement; the full text is fetched with `entry_detail`.
    pub statement_overridden: bool,
    /// Who used the card (a card statement's primary / add-on holder name;
    /// `metadata.cardHolder`).
    #[serde(default)]
    pub card_holder: Option<String>,
    /// The payee / payer read from the statement narration
    /// (`daybook::narration::parse`), for the Daybook grid's first column.
    #[serde(default)]
    pub counterparty: Option<String>,
    /// How many split lines the entry is booked across (0 = not split; see
    /// [`SplitLine`]). A split entry's open side is NULL — the lines carry
    /// the counterparts.
    #[serde(default)]
    pub split_count: i64,
}

/// One line of a split entry: a counterpart ledger and its share of the
/// entry's amount. A cross-posted line books to our half of an intercompany
/// link (`ledger_*`) and its generated mirror books the same amount against
/// `head_*` in the other company.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SplitLine {
    pub id: i64,
    pub line_no: i64,
    pub ledger_guid: String,
    pub ledger_name: String,
    /// Positive paise.
    pub amount: i64,
    pub note: String,
    /// The intercompany link a cross-posted line goes through.
    pub link_id: Option<i64>,
    /// The cross-posted company (GUID), its external head and the mirror.
    pub cross_post_company: Option<String>,
    pub head_guid: Option<String>,
    pub head_name: Option<String>,
    pub mirror_entry_id: Option<i64>,
}

/// A split line as the editor sends it: an own-company external ledger, or a
/// cross-posting (`cross_post`) — then the ledger is derived from the link.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitLineInput {
    #[serde(default)]
    pub ledger_guid: Option<String>,
    pub amount: i64,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub cross_post: Option<SplitCrossPost>,
}

/// A split line's cross-posting: which link (named by our half's ledger GUID,
/// as the cross-posting slots do) and the head in the other company.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitCrossPost {
    pub pair_guid: String,
    pub head_guid: String,
}

/// One imported statement, for the Bank › Statements list (coverage,
/// what's left to do, and the place to void a wrong import).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementSummary {
    pub id: i64,
    pub file_name: String,
    /// The file hash as stored (a voided statement's is renamed); the
    /// Daybook's `statement.fileHash` filter takes it as is.
    pub file_hash: String,
    /// Company GUID.
    pub company: String,
    pub bank_ledger_guid: String,
    pub bank_ledger_name: Option<String>,
    pub from_date: Option<NaiveDate>,
    pub to_date: Option<NaiveDate>,
    pub imported_at: String,
    /// Active (not deleted) entries.
    pub entries: i64,
    /// Active entries already pushed to Tally.
    pub pushed: i64,
    /// Soft-deleted entries (skipped duplicates included).
    pub deleted: i64,
    pub overridden: bool,
    pub voided: bool,
    pub voided_comment: Option<String>,
}

/// The full original statement / expense detail behind a single entry, fetched
/// on demand when a row is expanded (kept off the grid payload to stay lean).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryDetail {
    pub id: i64,
    /// Preserved original statement narration (parser particulars).
    pub statement_narration: Option<String>,
    /// The original statement row as header -> value pairs.
    pub statement_columns: Vec<MetaField>,
    /// The original expense row as header -> value pairs (empty if not enriched).
    pub expense_columns: Vec<MetaField>,
    pub running_balance: Option<i64>,
    pub reference: Option<String>,
    pub txn_ref: Option<String>,
    pub occurrence_index: i64,
    pub dedupe_key: String,
    pub override_comment: Option<String>,
    pub deleted_comment: Option<String>,
    /// The statement was imported past a severe balance mismatch.
    pub statement_overridden: bool,
    /// The reason for that statement-level balance override.
    pub statement_override_comment: Option<String>,
    /// What the phone sent (present when the entry is enriched from mobile).
    pub mobile: Option<MobileDetail>,
    /// The account the entry belongs to (its bank ledger + masked tail,
    /// company, date, amount, direction).
    pub account: Option<EntryRef>,
    /// The statement file it was imported from (None for a generated mirror).
    pub statement: Option<EntryStatementInfo>,
    /// A card fee line: the purchase it was billed for (`db::card_fees`).
    pub card_fee_of: Option<CardFeeOf>,
    /// A card purchase: its markup and GST lines.
    pub card_fees: Vec<CardFee>,
}

/// A fee line's purchase (`ingest::card_fees`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardFeeOf {
    /// "markup" | "gst" | "refund" | "refundMarkup" | "refundGst"
    pub role: String,
    /// The markup rate that fitted, in basis points (also on the GST line).
    pub rate_bps: u32,
    pub purchase: EntryRef,
}

/// One fee line of a purchase.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardFee {
    /// "markup" | "gst" | "refund" | "refundMarkup" | "refundGst"
    pub role: String,
    pub rate_bps: u32,
    pub entry: EntryRef,
}

/// Which statement file an entry came from, for the source column.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryStatementInfo {
    pub file_name: String,
    pub from_date: Option<String>,
    pub to_date: Option<String>,
}

/// One piece of an @mention narration template: literal `text`, or a `field`
/// reference resolved per row from its statement / expense columns. Exactly one
/// of the two is set.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NarrationSegment {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub field: Option<String>,
}

/// The classification an expense report contributed to an entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpenseEnrichment {
    pub category: Option<String>,
    pub tags: Option<String>,
    pub comment: Option<String>,
    /// `mobile` when the phone wrote it (`metadata.expense.source`).
    pub source: Option<String>,
    /// The phone's given name for the payee (`metadata.mobile.givenName`).
    pub given_name: Option<String>,
    /// Who it was with (`metadata.mobile.people`), for the Daybook row:
    /// the names, or "Just me". Absent when the phone didn't say.
    #[serde(default)]
    pub people: Option<String>,
    /// The family place it was for (`metadata.mobile.place.name`). Absent when
    /// the phone didn't say.
    #[serde(default)]
    pub place: Option<String>,
}

/// What the phone sent about an entry (`metadata.mobile`) plus the SMS it was
/// parsed from, when the device syncs message bodies (`mobile_txns.sms`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileDetail {
    pub given_name: Option<String>,
    /// Company GUID the spend was made on behalf of.
    pub on_behalf_of: Option<String>,
    /// Money received: `income` or `settlement` (`metadata.mobile.receiptType`).
    pub receipt_type: Option<String>,
    /// With a settlement: `refund`, `split`, ... (free text).
    pub settlement_reason: Option<String>,
    pub sms: Option<MobileSms>,
    /// The bank alert mail the phone read it from (`facts.mail`), if any.
    pub mail: Option<MobileMail>,
    /// Who it was with or for (`metadata.mobile.people`).
    #[serde(default)]
    pub people: Option<crate::sync::protocol::People>,
    /// The family place it was for (`metadata.mobile.place`).
    #[serde(default)]
    pub place: Option<crate::sync::protocol::Place>,
    /// The two sides' shares (`metadata.mobile.parts`), empty when not shared.
    #[serde(default)]
    pub parts: Vec<crate::sync::protocol::Part>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileMail {
    pub sender: String,
    pub subject: String,
    pub received_at: i64,
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileSms {
    pub sender: String,
    pub body: String,
    pub received_at: i64,
}

// --- Day Book query (flat, GitHub-style filtering) -------------------------

/// One filter clause. Same `field` (+ `key`) clauses OR together; different
/// fields AND together; a negated clause becomes AND-NOT.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterClause {
    /// date | amount | company | ledger | type | status | statement | expense
    pub field: String,
    /// eq | ne | lt | le | gt | ge | contains
    pub op: String,
    /// Sub-key for the dynamic `statement`/`expense` fields (e.g. "category").
    #[serde(default)]
    pub key: Option<String>,
    pub value: String,
    #[serde(default)]
    pub negate: bool,
}

/// A flat query over ledger entries across all statements/companies.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryQuery {
    #[serde(default)]
    pub clauses: Vec<FilterClause>,
    /// Free text matched against narration (contains, AND'd in).
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub include_deleted: bool,
    /// Page size; `None` = no limit (all matching rows).
    #[serde(default)]
    pub limit: Option<i64>,
    /// Rows to skip before the page (for infinite-scroll paging).
    #[serde(default)]
    pub offset: Option<i64>,
}

/// One page of query results plus the total match count (for "X of Y").
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryPage {
    pub rows: Vec<LedgerEntryRow>,
    /// Total rows matching the filter, ignoring limit/offset.
    pub total: i64,
    pub offset: i64,
    pub limit: Option<i64>,
}

/// A ledger surfaced for query autocomplete.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerLite {
    pub name: String,
    pub guid: String,
    pub company: String,
}

/// Distinct expense values present in the data, for value completion.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpenseValues {
    pub category: Vec<String>,
    pub tags: Vec<String>,
    pub source: Vec<String>,
}

/// The live data context that powers the query bar's suggestions.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryFilterContext {
    pub fields: Vec<String>,
    /// Companies with statements (GUID + last known name).
    pub companies: Vec<TallyCompany>,
    pub ledgers: Vec<LedgerLite>,
    pub types: Vec<String>,
    pub statuses: Vec<String>,
    pub statement_keys: Vec<String>,
    pub expense_keys: Vec<String>,
    pub expense_values: ExpenseValues,
    /// Distinct primary/add-on card-holder names (for the `addon:` filter).
    pub addon_values: Vec<String>,
}

// --- Expense report import -------------------------------------------------

/// Column-role assignments for an expense report, by header index. Returned
/// auto-detected and sent back (possibly edited) by the user to remap.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpenseColumnMapping {
    pub date: Option<usize>,
    pub account: Option<usize>,
    pub amount: Option<usize>,
    pub debit: Option<usize>,
    pub credit: Option<usize>,
    /// Separate Dr/Cr indicator column applying to `amount`.
    pub drcr: Option<usize>,
    pub particulars: Option<usize>,
    pub category: Option<usize>,
    pub tags: Option<usize>,
    pub comment: Option<usize>,
}

/// A generic key/value cell carried as metadata (a column with no target).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaField {
    pub key: String,
    pub value: String,
}

/// One distinct home-account from the file, bound to a Tally ledger. The user
/// can change `ledger_guid`; `auto` flags a name-based suggestion.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpenseAccount {
    pub name: String,
    pub ledger_guid: Option<String>,
    pub ledger_name: Option<String>,
    /// The binding was auto-suggested (not user-confirmed).
    pub auto: bool,
    /// The user chose **not** to link this account (e.g. a card already
    /// captured in a bank ledger). Its rows are skipped, not flagged unbound.
    #[serde(default)]
    pub ignored: bool,
    pub row_count: usize,
    pub matched_count: usize,
    /// An add-on card account: matched in its parent card's ledger (named
    /// "Ledger · Company"), validated by the statement's card-holder column.
    #[serde(default)]
    pub matched_in: Option<String>,
}

/// One expense row, shaped to targets, with its match against a stored entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpenseRow {
    pub index: usize,
    pub txn_date: Option<NaiveDate>,
    pub account: String,
    pub account_ledger_guid: Option<String>,
    /// Signed paise (negative = expense), best effort.
    pub amount: Option<i64>,
    pub particulars: Option<String>,
    pub category: Option<String>,
    pub tags: Option<String>,
    pub comment: Option<String>,
    pub metadata: Vec<MetaField>,
    pub raw: Vec<String>,
    /// matched | unmatched | unbound (account not bound to a ledger) | invalid
    /// (missing date/amount).
    pub match_status: String,
    pub matched_entry_id: Option<i64>,
    /// Which fields agreed (date/account/amount/particulars).
    pub matched_on: Vec<String>,
    /// The matched entry's current narration, for display.
    pub matched_narration: Option<String>,
    /// The matched entry's card holder (card statements), for display.
    #[serde(default)]
    pub matched_card_holder: Option<String>,
}

/// User-supplied overrides for a re-run of the expense preview.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpenseImportOverrides {
    /// Forced column mapping (replaces auto-detection when present).
    pub mapping: Option<ExpenseColumnMapping>,
    /// Account → ledger bindings chosen by the user.
    pub account_bindings: Vec<ExpenseAccount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpenseImportPreview {
    pub file_name: String,
    pub file_hash: String,
    pub company: String,
    pub headers: Vec<String>,
    pub mapping: ExpenseColumnMapping,
    /// Header names of the columns shown as generic metadata.
    pub metadata_columns: Vec<String>,
    pub accounts: Vec<ExpenseAccount>,
    pub rows: Vec<ExpenseRow>,
    pub matched_count: usize,
    pub unmatched_count: usize,
    /// Rows whose account is not yet bound to a ledger.
    pub unbound_count: usize,
    /// Rows whose account the user chose not to link (skipped).
    pub ignored_count: usize,
    pub warnings: Vec<String>,
    /// This exact file was already applied (hash match).
    pub already_imported: bool,
}

/// A matched row's confirmed enrichment for its statement entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmExpenseRow {
    pub matched_entry_id: i64,
    pub category: Option<String>,
    pub tags: Option<String>,
    pub comment: Option<String>,
    /// The full original expense row as header -> value pairs, preserved under
    /// `metadata.expense.columns` for reference and @mention fields.
    #[serde(default)]
    pub columns: Vec<MetaField>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmExpenseArgs {
    pub company: String,
    pub file_name: String,
    pub file_hash: String,
    pub rows: Vec<ConfirmExpenseRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpenseApplyResult {
    /// Entries linked to their expense row and enriched (`metadata.expense`).
    pub enriched: usize,
}

/// Contra / fund-transfer detection persisted in an entry's metadata. Survives
/// tag-clearing so the original signal is always visible for the record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDetection {
    /// "contra" | "fundTransfer".
    pub kind: String,
    pub counterpart_guid: String,
    pub counterpart_ledger: Option<String>,
    pub counterpart_company: Option<String>,
    /// The user cleared the tag: treated as a normal transaction, but recorded.
    pub cleared_by_user: bool,
}

// --- Trade import (broker contract notes) -----------------------------------

/// One security movement parsed from a contract note or report. Quantities
/// are whole units; `rate` is the per-unit price (usually the WAP) in
/// 1/10,000 rupee to keep 4-decimal contract precision; `amount` is paise.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeLine {
    /// DB id once stored; 0 in previews.
    #[serde(default)]
    pub id: i64,
    pub isin: Option<String>,
    pub symbol: String,
    pub security_name: Option<String>,
    /// buy | sell | corporateAction
    pub action: String,
    /// The corporate-action kind as printed (BONUS / DE-MERGE / SPLIT / …).
    pub corporate_action: Option<String>,
    pub quantity: i64,
    /// Per-unit price in 1e-4 rupees (4 decimal places).
    pub rate: i64,
    /// Trade value in paise, always positive (direction is `action`).
    pub amount: i64,
    pub exchange: Option<String>,
    pub order_no: Option<String>,
    pub trade_ref: Option<String>,
    /// Tally stock item this trade books to, by GUID (unset until assigned).
    #[serde(default)]
    pub stock_item_guid: Option<String>,
    /// The stock item's name — display label only, refreshed from the cache;
    /// writes re-fetch the current name by GUID.
    pub stock_item: String,
    /// Idempotency key: broker|demat|share|date|investor (normalized).
    #[serde(default)]
    pub dedupe_key: String,
}

/// One levy on a trade group, booked to its own expense ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeCharge {
    /// DB id once stored; 0 in previews.
    #[serde(default)]
    pub id: i64,
    /// Normalized kind: brokerage | stt | stampDuty | gstIgst | gstCgst |
    /// gstSgst | gstUtgst | exchangeTxn | sebi | clearing | demat | other.
    pub kind: String,
    /// The charge label as printed on the document.
    pub name: String,
    /// Paise; positive = a cost debited to the expense ledger, negative = a
    /// credit (e.g. a rounding/rebate line printed as "CR") crediting it
    /// instead — a levy is not always a debit.
    pub amount: i64,
    /// Expense ledger this charge books to (suggested, user-editable).
    pub ledger_guid: Option<String>,
    pub ledger_name: Option<String>,
    /// Whether this charge is deductible from capital gains. Everything but STT
    /// defaults to `true`. On a buy a deductible charge folds into the stock
    /// item's cost of acquisition; on a sell it reduces the capital gain.
    #[serde(default = "default_true")]
    pub deductible: bool,
    /// How this charge is split across the group's scrips (trade lines):
    /// `evenly` | `proportional` (by trade value) | `custom`. Brokerage
    /// defaults to `evenly`, everything else to `proportional`.
    #[serde(default = "default_split_method")]
    pub split_method: String,
    /// For `custom`, a JSON object mapping a trade_line id (as a string) to that
    /// scrip's share of the charge in paise; null otherwise.
    #[serde(default)]
    pub split_custom: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_split_method() -> String {
    "proportional".to_string()
}

/// One contract note (trade group) in an import preview — a read-only
/// summary; nothing is editable before import.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeImportGroup {
    pub investor: String,
    /// Demat/client identifier (BOID or UCC), if the document carries one.
    pub demat: Option<String>,
    pub trade_date: NaiveDate,
    pub contract_no: Option<String>,
    pub trades: Vec<TradeLine>,
    pub charge_count: usize,
    /// Σ charges, paise (positive = cost).
    pub charges_total: i64,
    /// Net receivable/(payable) as printed, signed paise.
    pub net_obligation: Option<i64>,
    pub buy_value: i64,
    pub sell_value: i64,
}

/// An existing, still-active trade group that a group being imported
/// duplicates.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictGroup {
    pub group_id: i64,
    pub file_name: String,
    pub imported_at: NaiveDateTime,
    pub contract_no: Option<String>,
    pub trade_date: NaiveDate,
    pub investor: String,
    /// Pushed to Tally — can't be overwritten.
    pub pushed: bool,
    pub trades: Vec<TradeLine>,
}

/// Why a file duplicates earlier imports (deleted groups never count). The
/// file can't be imported until it is removed from the selection or
/// overwritten (with a reason; the earlier groups are soft-deleted).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeDuplicate {
    /// The identical file (SHA-256) was imported before.
    pub same_file: bool,
    /// Contract-note numbers (same broker) already imported.
    pub contract_nos: Vec<String>,
    /// Trades whose identity (broker|demat|share|date|investor) was already
    /// imported.
    pub common_trades: usize,
    pub existing_groups: Vec<ConflictGroup>,
    /// Some earlier group is already pushed to Tally — overwrite is refused.
    pub pushed: bool,
    /// Duplicates another file of this same selection (only removable).
    pub in_batch: Option<String>,
}

/// One selected file in a trade-import preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeImportFile {
    pub file_name: String,
    pub file_hash: String,
    /// pdf | xml | xlsx | xls | csv | md
    pub format: String,
    /// Broker slug ("" when not identified).
    pub broker: String,
    pub groups: Vec<TradeImportGroup>,
    /// Set when the file can't be imported (unreadable, not a contract note,
    /// or still unreconciled after the Claude Code fallback).
    pub error: Option<String>,
    /// Reconciliation issues still open (non-empty ⇒ `error` is set).
    pub issues: Vec<String>,
    /// The deterministic parse failed reconciliation and Claude Code's
    /// corrected extraction is what is shown (it reconciled).
    pub ai_corrected: bool,
    /// The issues that sent the file to Claude Code.
    pub ai_issues: Vec<String>,
    /// Claude Code's note on what it corrected.
    pub ai_notes: Option<String>,
    /// The fallback was needed but failed / is disabled.
    pub ai_error: Option<String>,
    pub duplicate: Option<TradeDuplicate>,
    /// The mailed contract note (Sources' id) this file came from.
    #[serde(default)]
    pub sources_doc_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeImportPreview {
    pub files: Vec<TradeImportFile>,
}

/// Progress of a running trade-file parse (event `trade-import-progress`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeImportProgress {
    /// 1-based index of the file being worked on.
    pub current: usize,
    pub total: usize,
    pub file_name: String,
    /// reading | converting | parsing | aiFix | checking
    pub stage: String,
}

/// A previewed file to save. The parsed data itself stays server-side (from
/// the preview) — the frontend only names the file and, for a duplicate, the
/// overwrite reason.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmTradeFile {
    pub file_hash: String,
    /// Required to import a duplicate: the earlier active groups it
    /// duplicates are soft-deleted with this reason.
    #[serde(default)]
    pub overwrite_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmTradeImportArgs {
    pub files: Vec<ConfirmTradeFile>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeImportSaveResult {
    pub saved_files: usize,
    pub saved_groups: usize,
    pub saved_trades: usize,
    /// Earlier groups soft-deleted because a duplicate was overwritten.
    pub superseded_groups: usize,
    /// The new `trade_imports` ids (Classify Trades opens filtered to them).
    pub import_ids: Vec<i64>,
}

/// A stored trade group for the review screen (lines + charges included; the
/// volume is small enough to keep the payload flat).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeGroupRow {
    pub id: i64,
    /// The `trade_imports` row (file) this group came from.
    pub import_id: i64,
    pub broker: String,
    pub investor: String,
    pub demat: Option<String>,
    pub trade_date: NaiveDate,
    pub contract_no: Option<String>,
    pub source_kind: String,
    pub company: Option<String>,
    pub broker_ledger_guid: Option<String>,
    pub broker_ledger_name: Option<String>,
    pub shares_ledger_guid: Option<String>,
    pub shares_ledger_name: Option<String>,
    /// Ledger ETF/mutual-fund inventory books under (suggested "ETF"); shares
    /// use `shares_ledger`, ETFs this — routed per trade by ISIN.
    pub etf_ledger_guid: Option<String>,
    pub etf_ledger_name: Option<String>,
    /// The investor's capital ledger ("Cap - <investor>") carrying a bonus
    /// voucher's balancing 1-paise entry (required only for bonus groups).
    pub capital_ledger_guid: Option<String>,
    pub capital_ledger_name: Option<String>,
    /// Demerger inputs (DE-MERGE groups only): the parent stock item whose Tally
    /// lots are consumed and split, and the cost percentage (basis points) that
    /// moves to the demerged company.
    #[serde(default)]
    pub parent_stock_item_guid: Option<String>,
    pub parent_stock_item: Option<String>,
    pub demerger_cost_bps: Option<i64>,
    /// Split inputs (SPLIT groups only): the old : new quantity ratio (e.g.
    /// from=1, to=5 for a 1-to-5 split). Total value is preserved.
    pub split_ratio_from: Option<i64>,
    pub split_ratio_to: Option<i64>,
    /// Rights-issue inputs (RIGHT ISSUE groups only): the subscription rate the
    /// investor paid (1e-4 rupees — the report prints the *market* rate, not the
    /// cost, so this is entered on review), and the suspense ledger credited for
    /// the inventory receipt.
    pub right_issue_rate: Option<i64>,
    pub suspense_ledger_guid: Option<String>,
    pub suspense_ledger_name: Option<String>,
    /// Capital-gains income ledgers (sell groups): short-term and long-term.
    /// Auto-suggested by name, editable on review, required only when selling.
    pub stcg_ledger_guid: Option<String>,
    pub stcg_ledger_name: Option<String>,
    pub ltcg_ledger_guid: Option<String>,
    pub ltcg_ledger_name: Option<String>,
    /// Buyback groups: the dividend income ledger credited with the proceeds
    /// (the buyback is taxed as a deemed dividend; the cost is a capital loss).
    #[serde(default)]
    pub dividend_ledger_guid: Option<String>,
    #[serde(default)]
    pub dividend_ledger_name: Option<String>,
    #[serde(default)]
    pub godown_guid: Option<String>,
    /// Display label of `godown_guid`.
    pub godown: Option<String>,
    pub net_obligation: Option<i64>,
    pub narration: Option<String>,
    pub tally_voucher_id: Option<String>,
    /// Why the group was pushed past a holdings-report mismatch (set by the
    /// push; displayed wherever the group is).
    #[serde(default)]
    pub push_override_comment: Option<String>,
    pub deleted: bool,
    pub deleted_comment: Option<String>,
    pub file_name: String,
    pub imported_at: NaiveDateTime,
    pub trades: Vec<TradeLine>,
    pub charges: Vec<TradeCharge>,
}

// --- Auto-classification (assignment learner) --------------------------------

/// The classifier's stored verdict for one assignment slot of an entity
/// (`learn_assignments`). Domain-agnostic: a trade group today, a ledger entry
/// later.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotAssignment {
    pub entity_id: i64,
    pub slot: String,
    pub field: String,
    /// The classifier's pick (Tally GUID), when it made one.
    pub label_id: Option<String>,
    pub label_name: Option<String>,
    /// auto | suggested | conflict | reviewed
    pub state: String,
    pub confidence: f32,
    pub suggestions: Vec<crate::learn::Scored>,
    pub reason: Option<String>,
    pub updated_at: Option<String>,
}

/// One assignable slot of a trade group as the review screen shows it: the
/// current stored value (name resolved from Tally's cache by GUID, so a
/// renamed ledger shows its new name), plus the classifier's verdict.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewSlot {
    pub slot: String,
    pub field: String,
    /// company | ledger | stockItem | godown
    pub master: String,
    pub label: String,
    pub required: bool,
    pub current_id: Option<String>,
    pub current_name: Option<String>,
    /// The verdict (None until classified).
    pub state: Option<String>,
    pub assigned_id: Option<String>,
    pub assigned_name: Option<String>,
    pub confidence: f32,
    pub suggestions: Vec<crate::learn::Scored>,
    pub reason: Option<String>,
    /// The group roles the slot's options are drawn from (empty = all).
    #[serde(default)]
    pub roles: Vec<String>,
    /// Not shown as its own row (a bank entry's type while it agrees with the
    /// entry — confirmed together with the entry's last row).
    #[serde(default)]
    pub hidden: bool,
}

/// A trade group's status in the auto-classify + review system — the single
/// status of a trade group (it replaced the old ready / needs-ledgers one).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeReviewItem {
    pub group_id: i64,
    /// unclassified | toAssign | toReview | reviewed | pushed | deleted
    /// (see `trades::classify::group_status`).
    pub status: String,
    /// Slots holding a value that awaits review (auto / disagreement /
    /// unverified).
    pub to_review: usize,
    /// Slots with no value: the classifier wasn't definitive — choose from
    /// the suggestions.
    pub to_assign: usize,
    /// A corporate action other than a bonus — parked until the corporate-
    /// action rework (see docs/corporate-actions.md); it can't be pushed.
    pub ca_pending: bool,
    pub slots: Vec<ReviewSlot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeReviewItems {
    pub items: Vec<TradeReviewItem>,
    /// Decisions the learner has absorbed so far (sum of uses).
    pub learned_decisions: i64,
}

/// A bank entry's status in the Classify Bank review — `daybook::classify::
/// entry_status`. Only `reviewed` entries push to Tally.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BankReviewItem {
    pub entry_id: i64,
    /// unclassified | potential | toAssign | toReview | reviewed | pushed | deleted
    pub status: String,
    /// The entry's current type (normal | contra | cashContra | fundTransfer |
    /// crossPosting).
    pub entry_type: String,
    pub to_review: usize,
    pub to_assign: usize,
    pub slots: Vec<ReviewSlot>,
}

/// The options a slot can take on the Classify Bank screen (ledgers of the
/// right company / kind, linked pairs, companies, opposite entries,
/// narration templates rendered for the entry).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotOptions {
    pub slot: String,
    pub options: Vec<crate::learn::Candidate>,
}

/// One page of the Classify Bank list: the entries (Day Book rows) with their
/// review items, filtered by review status as well as the Day Book query.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BankReviewPage {
    pub rows: Vec<LedgerEntryRow>,
    pub items: Vec<BankReviewItem>,
    /// Entries matching the query + status filter (ignoring offset/limit).
    pub total: i64,
    pub offset: i64,
    /// Per-status counts over the query (before the status filter).
    pub counts: Vec<StatusCount>,
    /// Decisions the learner has absorbed so far (bank domain).
    pub learned_decisions: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusCount {
    pub status: String,
    pub count: i64,
}

/// Everything the Classify Bank entry panel shows for one entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BankEntryReview {
    pub entry: LedgerEntryRow,
    pub item: BankReviewItem,
    pub options: Vec<SlotOptions>,
    /// The linked fund-transfer partner / cross-posting mirror.
    pub partner: Option<LedgerEntryRow>,
    /// The types this entry may be changed to (its own included).
    pub feasible_types: Vec<String>,
    /// The entry's split lines (empty unless it is split).
    #[serde(default)]
    pub split_lines: Vec<SplitLine>,
    /// This purchase's card fee lines (`db::card_fees`): they follow its
    /// ledger, so the screen re-reads them after a decision here.
    #[serde(default)]
    pub fee_entry_ids: Vec<i64>,
    /// The phone said two sides share this payment: the split to start the
    /// editor with (empty when there is nothing to propose).
    #[serde(default)]
    pub split_proposal: Vec<SplitProposalLine>,
}

/// One line of a proposed split. A blank ledger is one the classifier isn't
/// sure of: the user picks it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitProposalLine {
    pub amount: i64,
    /// The phone's category for this part, shown beside the line.
    pub category: Option<String>,
    /// The company that bears it, when it isn't the entry's (a cross-posting).
    pub company: Option<String>,
    /// Own-company ledger (not cross-posted).
    pub ledger_guid: Option<String>,
    /// Cross-posted: our half of the link, and the head there.
    pub pair_guid: Option<String>,
    pub head_guid: Option<String>,
}

/// The slots a type change would need, pre-decided by the classifier.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BankTypeOptions {
    pub entry_id: i64,
    pub target_type: String,
    pub slots: Vec<ReviewSlot>,
    pub options: Vec<SlotOptions>,
}

/// Result of importing a bank-classifier seed file (docs/daybook-seed.md).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedImportReport {
    /// `seed:<file hash>` — re-importing the same file replaces it.
    pub origin: String,
    pub records: usize,
    pub imported: usize,
    pub examples: usize,
    pub skipped: usize,
    /// Why records were skipped (`ref: reason`, the first 50).
    pub reasons: Vec<String>,
}

/// One remembered decision near an entry — Classify Bank's "similar past
/// decisions" (the kNN neighbours that vote, nearest first).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimilarDecision {
    pub label_id: String,
    /// Display: a ledger / company / type name, a narration template as text.
    pub label_name: String,
    pub similarity: f32,
    /// Accumulated reward (a human decision +1, a seed record +0.5, …).
    pub weight: f32,
    /// It votes for one of this entry's options (same GUID, or the same name
    /// in another company).
    pub votes: bool,
    /// "user" | "seed".
    pub origin: String,
    pub uses: i64,
    pub updated_at: String,
    /// The entry that last taught it (user decisions only).
    pub source: Option<SimilarSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimilarSource {
    pub entry_id: i64,
    pub company: String,
    pub entry_date: NaiveDate,
    pub amount: i64,
    /// "cr" | "dr".
    pub direction: String,
    /// The original statement narration.
    pub particulars: Option<String>,
    /// The decision was taught by this very entry.
    pub this_entry: bool,
}

/// The neighbours of one of an entry's slots.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotNeighbours {
    pub slot: String,
    pub field: String,
    pub label: String,
    pub neighbours: Vec<SimilarDecision>,
}

/// A bulk review action on Classify Bank; every applied value records as a
/// decision (the learner learns from it).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BankBulkAction {
    /// Accept every acceptable row (what Shift+Enter accepts on one entry).
    AcceptAll,
    /// The counterpart of normal entries / the cash ledger of cash contras.
    #[serde(rename_all = "camelCase")]
    SetLedger { ledger_id: String },
    /// An @mention narration template, rendered per entry. An entry where a
    /// merged field is empty is skipped (naming the field), unless
    /// `blank_missing` renders the empty field as nothing.
    #[serde(rename_all = "camelCase")]
    SetNarration {
        segments: Vec<NarrationSegment>,
        #[serde(default)]
        blank_missing: bool,
    },
    /// Back to a normal entry (unmerge / unlink / drop the mirror).
    ConvertRegular,
    /// Cross-post to `company`: our half of the link (`pair`, our ledger
    /// GUID) and the external head in that company.
    #[serde(rename_all = "camelCase")]
    CrossPost { company: String, pair: String, head: String },
    /// Soft-delete with a reason.
    Delete { reason: String },
    /// Restore soft-deleted entries.
    Restore,
    /// Take back every reviewed row of each entry (rewards reversed exactly,
    /// like the per-row ↺), then re-classify it.
    Unreview,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BankBulkResult {
    /// Entries something was applied to.
    pub applied: usize,
    /// Decisions recorded across them.
    pub decisions: usize,
    pub skipped: Vec<BankBulkSkip>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BankBulkSkip {
    pub entry_id: i64,
    pub reason: String,
}

/// What a bulk *Set narration* would do, before it is applied
/// (`bank_narration_preview`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BankNarrationPreview {
    /// Entries looked at.
    pub total: usize,
    /// Entries that would get a narration.
    pub ready: usize,
    /// Entries skipped because they are pushed or deleted.
    pub read_only: usize,
    /// Per empty field: how many entries lack it (as the template spells
    /// it). With `blankMissing` these entries are still counted as ready.
    pub missing: Vec<NarrationFieldGap>,
    /// The first few rendered narrations.
    pub samples: Vec<NarrationSample>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NarrationFieldGap {
    pub field: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NarrationSample {
    pub entry_id: i64,
    /// The statement narration the entry came with.
    pub particulars: String,
    /// The narration it would get; `None` when it would be skipped.
    pub text: Option<String>,
    /// The fields empty for this entry.
    pub missing: Vec<String>,
}

/// A stored seed (Settings → Bank classifier).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedInfo {
    pub origin: String,
    pub examples: i64,
    pub uses: i64,
    pub updated_at: String,
}

/// A human decision on one slot. `label_id` = the chosen master's Tally GUID
/// (for name-keyed masters without a GUID, the name); `None` clears the slot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotDecision {
    pub slot: String,
    pub label_id: Option<String>,
    pub label_name: Option<String>,
    /// Picked from the suggestion chips (vs. typed in edit mode / accepted).
    #[serde(default)]
    pub via_chip: bool,
}

/// A company's standard ledger for a routine field (Shares / ETF / STCG /
/// LTCG / capitalise-deductible-expenses), applied without review.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineLedger {
    pub field: String,
    pub label: String,
    /// Tally GUID of the standard ledger (None = not set).
    pub ledger_id: Option<String>,
    pub ledger_name: Option<String>,
    /// The group roles its picker is drawn from (empty = all ledgers).
    #[serde(default)]
    pub roles: Vec<String>,
}

/// The deductible-from-capital-gains default for a charge kind (global — a
/// tax rule, not a company choice). Applied to every unpushed charge of that
/// kind unless the user set that charge's flag explicitly.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeductibleDefault {
    pub kind: String,
    pub label: String,
    pub deductible: bool,
    /// Differs from the built-in rule (everything but STT deductible).
    pub customised: bool,
}

/// What `classify_trade_groups` did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeClassifyResult {
    pub groups: usize,
    pub auto_assigned: usize,
    pub undecided: usize,
    pub conflicts: usize,
}

/// The original document behind a trade group, if kept.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeSourceInfo {
    pub import_id: i64,
    pub file_name: String,
    /// Lowercase extension (pdf | xml | xlsx | xls | csv).
    pub file_ext: String,
    pub available: bool,
    pub size: i64,
}

/// "Advanced edit" of a group's values and lines (after a critical warning).
/// Lines/charges absent from the lists are deleted; `id: None` adds one.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeAdvancedEdit {
    pub group_id: i64,
    /// Why the parsed data is being changed (required; audited).
    pub comment: String,
    pub trade_date: NaiveDate,
    pub investor: String,
    pub demat: Option<String>,
    pub contract_no: Option<String>,
    pub net_obligation: Option<i64>,
    pub lines: Vec<AdvancedLine>,
    pub charges: Vec<AdvancedCharge>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdvancedLine {
    pub id: Option<i64>,
    pub isin: Option<String>,
    pub symbol: String,
    pub security_name: Option<String>,
    /// buy | sell | corporateAction
    pub action: String,
    pub corporate_action: Option<String>,
    pub quantity: i64,
    /// 1e-4 rupees.
    pub rate: i64,
    /// Paise, non-negative.
    pub amount: i64,
    pub exchange: Option<String>,
    /// The assigned stock item (GUID), carried through unchanged.
    #[serde(default)]
    pub stock_item_guid: Option<String>,
    pub stock_item: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdvancedCharge {
    pub id: Option<i64>,
    pub kind: String,
    pub name: String,
    /// Signed paise (positive = cost).
    pub amount: i64,
}

// --- Auth ------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatus {
    pub initialized: bool,
    pub unlocked: bool,
    /// The insecure dev authenticator is enabled (TALLY_BRIDGE_INSECURE_DEV_AUTH=1).
    pub dev_mode: bool,
    /// The OS brokers passkeys itself (Windows passkey dialog: Windows
    /// Hello, password managers, security keys) — no USB key required.
    pub platform_passkeys: bool,
    /// Product names of the connected FIDO2 security keys (raw USB path).
    pub fido_devices: Vec<String>,
    pub keys: Vec<EnrolledKeyInfo>,
}

/// Public view of an enrolled vault key (no key material).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrolledKeyInfo {
    pub id: String,
    pub label: String,
    /// `fido2`, `recoveryCode`, or `devSecret`.
    pub kind: String,
    /// `primary`, `backup`, or `recovery`.
    pub role: String,
    /// FIDO2: the key has a client PIN, required on every unlock.
    pub requires_pin: bool,
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupArgs {
    /// Display label for the primary passkey.
    pub label: Option<String>,
    /// Security key PIN, required if the key has one set.
    pub pin: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlockArgs {
    pub pin: Option<String>,
    /// When set, unlock with the recovery code instead of a security key.
    pub recovery_code: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollBackupArgs {
    pub label: Option<String>,
    pub pin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupResult {
    pub status: AuthStatus,
    /// Shown exactly once; never persisted in the clear.
    pub recovery_code: String,
}

/// `export_backup`: where the backup went and how big it is.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupResult {
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreBackupArgs {
    /// The `.tbbackup` file.
    pub path: String,
    /// The recovery code of the install the backup came from.
    pub recovery_code: String,
    /// Required when this install already has data: it is moved aside.
    #[serde(default)]
    pub replace_existing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreResult {
    /// Unlocked, on the restored data.
    pub status: AuthStatus,
    /// When the backup was made (RFC 3339).
    pub backup_created_at: String,
    /// Folder holding this install's previous (encrypted) data, if any.
    pub previous_data: Option<String>,
    /// This computer's device key was re-created, so it unlocks without the
    /// recovery code from now on.
    pub device_key_rebound: bool,
    /// Phones must be paired again (no sync identity on this computer).
    pub phones_need_pairing: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteAllDataArgs {
    /// Must be exactly `DELETE ALL DATA`.
    pub confirmation: String,
}

// --- Intercompany account linking -------------------------------------

/// A two-way mapping between one company's Family Loans / Add-on Cards
/// ledger (or an income / expense head) and its counterpart in another
/// company. Saving pushes
/// LINKEDCOMPANY/LINKEDLEDGER onto both ledgers in Tally; this row is the
/// local cache/source of truth for the Settings UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntercompanyLink {
    pub id: i64,
    pub company_a: String,
    pub ledger_a_guid: String,
    pub ledger_a_name: String,
    pub group_kind_a: LinkGroupKind,
    pub company_b: String,
    pub ledger_b_guid: String,
    pub ledger_b_name: String,
    pub group_kind_b: LinkGroupKind,
    /// Whether the last push of both ledgers' UDFs to Tally succeeded.
    pub synced_to_tally: bool,
    /// An add-on card link: the add-on holder's company (the child side) …
    #[serde(default)]
    pub child_company: Option<String>,
    /// … and the parent card's ledger, in the other company (written to the
    /// child ledger's PARENTCARDLEDGER UDF).
    #[serde(default)]
    pub parent_card_guid: Option<String>,
    #[serde(default)]
    pub parent_card_name: Option<String>,
    /// Set only on the response to a save/delete when the Tally push
    /// partially failed but the local mapping was kept anyway (offline-
    /// friendly, like the rest of the ledger cache).
    #[serde(default)]
    pub sync_warning: Option<String>,
}

/// How a link's two closing balances compare (see `intercompany`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BalanceStatus {
    /// Tally's balances are equal and opposite (`projected_difference` still
    /// shows whether pending entries would disturb that).
    Matched,
    /// Tally's balances differ, but pushing the app's pending entries for
    /// these ledgers would make them tally (e.g. one side of a fund transfer
    /// pushed, the other not yet).
    PendingPush,
    /// The balances don't tally, even counting pending entries.
    Mismatch,
    /// A side's balance is unknown (ledger gone from Tally / never fetched).
    Unknown,
}

/// One link's balance check. Amounts in paise, Tally's sign (negative =
/// debit); `pending_*` is the net of the app's active, unpushed entries on
/// that ledger, same sign. The sides tally when `balance_a + balance_b = 0`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntercompanyBalance {
    pub link_id: i64,
    pub company_a: String,
    pub ledger_a_name: String,
    pub company_b: String,
    pub ledger_b_name: String,
    pub balance_a: Option<i64>,
    pub balance_b: Option<i64>,
    pub pending_a: i64,
    pub pending_b: i64,
    pub difference: Option<i64>,
    pub projected_difference: Option<i64>,
    pub status: BalanceStatus,
}

/// The result of checking every link's balances; the last one is kept in
/// `settings` (`intercompany.lastBalanceCheck`) so an alert survives restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntercompanyBalanceReport {
    pub checked_at: NaiveDateTime,
    pub balances: Vec<IntercompanyBalance>,
    /// Links whose balances don't tally (status `mismatch`).
    pub mismatches: usize,
    /// Companies whose balances came from the cache (Tally unreachable).
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Result of scanning every company combination for links Tally records.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntercompanyScan {
    pub discovered: Vec<IntercompanyLink>,
    pub companies_scanned: usize,
    pub warnings: Vec<String>,
}

/// Input for creating a link: both ledgers, picked from each company's
/// cached ledger list (already filtered to `link_group.is_some()`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntercompanyLinkInput {
    pub company_a: String,
    pub ledger_a_guid: String,
    pub ledger_a_name: String,
    pub company_b: String,
    pub ledger_b_guid: String,
    pub ledger_b_name: String,
}

// --- Statement list / vouchers --------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoucherResult {
    pub entry_id: i64,
    pub ok: bool,
    pub tally_response: Option<String>,
    pub error: Option<String>,
}

// --- Push to Tally: home/summary status ------------------------------------

/// A break in a bank account's imported statement coverage: no statement
/// covers the span strictly between two adjacent imported statements.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DateGap {
    /// End of the earlier statement (coverage stops here).
    pub after: NaiveDate,
    /// Start of the next statement (coverage resumes here).
    pub before: NaiveDate,
    /// Closing balance of the statement that ends on `after`, when printed
    /// (paise, statement sign) — a hint for confirming the gap was empty.
    #[serde(default)]
    pub closing_before: Option<i64>,
    /// Opening balance of the statement that starts on `before`, when printed.
    #[serde(default)]
    pub opening_after: Option<i64>,
}

/// A gap the user confirmed had no transactions: it counts as covered.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedGap {
    pub id: i64,
    pub after: NaiveDate,
    pub before: NaiveDate,
    pub comment: String,
    pub confirmed_at: String,
}

/// Per bank-account readiness for the push-to-Tally summary, evaluated up to
/// the selected cutoff date (or over everything when no cutoff is chosen).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushAccountStatus {
    pub company: String,
    pub ledger_guid: String,
    pub ledger_name: String,
    /// Masked last-4 of the account number, for display.
    pub account_tail: Option<String>,
    /// Earliest / latest statement coverage dates across imported statements.
    pub statement_from: Option<NaiveDate>,
    pub statement_to: Option<NaiveDate>,
    /// Interior gaps between adjacent imported statements (confirmed-empty
    /// spans excluded).
    pub coverage_gaps: Vec<DateGap>,
    /// Gaps the user confirmed had no transactions (can be undone).
    #[serde(default)]
    pub confirmed_gaps: Vec<ConfirmedGap>,
    /// The latest imported statement reaches at least the cutoff date.
    pub covered_to_cutoff: bool,
    /// Closing balance printed on the latest imported statement (its last
    /// row's running balance), whatever the cutoff.
    pub computed_closing: Option<i64>,
    /// The Tally book (closing) balance now, negated into the statement's sign
    /// convention (positive = funds available).
    pub tally_closing_balance: Option<i64>,
    /// Net of the account's active, not-yet-pushed entries (deposit positive),
    /// whatever the cutoff — what a full push adds to Tally's balance.
    #[serde(default)]
    pub pending_net: i64,
    /// What Tally will hold once every pending entry is pushed
    /// (`tally_closing_balance + pending_net`): the figure that should equal
    /// `computed_closing`. A gap here is a real difference.
    #[serde(default)]
    pub tally_after_push: Option<i64>,
    /// When the Tally balance was last read from Tally (cache time).
    #[serde(default)]
    pub tally_balance_at: Option<NaiveDateTime>,
    /// Active, in-scope entries up to the cutoff.
    pub total: i64,
    /// Entries ready to push (valid, both sides set, not a potential transfer).
    pub ready: i64,
    /// Entries whose open (counterpart) side is still unset.
    pub incomplete: i64,
    /// Entries still tagged as a potential contra/fund transfer.
    pub potential: i64,
    /// Entries already pushed to Tally (have a voucher id).
    pub already_pushed: i64,
    /// Ready and not yet pushed — the count this run would create.
    pub to_push: i64,
    /// Complete entries still awaiting review on Classify Bank (not pushable
    /// until every row is reviewed); not counted in `ready` / `to_push`.
    #[serde(default)]
    pub to_review: i64,
}

/// The whole-book push-to-Tally status: per-account readiness plus aggregates
/// and the single gate the UI uses to enable the Push button.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushSummary {
    /// The cutoff the summary was computed for (None = whole book).
    pub cutoff: Option<NaiveDate>,
    pub accounts: Vec<PushAccountStatus>,
    /// Ready, unpushed, in-scope entries across all accounts.
    pub total_to_push: i64,
    /// Entries blocking the push (incomplete + potential).
    pub total_blocked: i64,
    pub total_incomplete: i64,
    pub total_potential: i64,
    /// Complete entries (incl. cross-posting mirrors) awaiting review on
    /// Classify Bank — part of `total_blocked`.
    #[serde(default)]
    pub total_to_review: i64,
    /// Ready, unpushed cross-posting mirror entries (loan -> external head)
    /// in scope. They push as Journal vouchers and are included in
    /// `total_to_push`; surfaced separately for the summary.
    pub cross_posting_journals: i64,
    /// Readiness per company (each company's books push on their own).
    pub companies: Vec<PushCompanyStatus>,
    /// All in-scope entries are valid and there is at least one to push.
    pub ready_to_push: bool,
    pub warnings: Vec<String>,
    /// The month-close check for the cutoff: accounts whose statements don't
    /// yet cover it (empty without a cutoff). A push over one of them asks
    /// first (`push_vouchers`' `accept_uncovered`).
    #[serde(default)]
    pub uncovered: Vec<UncoveredAccount>,
}

/// An account whose statements don't cover the push date: they stop before
/// it, or an unconfirmed gap falls in its month.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UncoveredAccount {
    pub company: String,
    pub ledger_guid: String,
    pub ledger_name: String,
    pub account_tail: Option<String>,
    /// The last date its statements cover (None = nothing imported).
    pub covered_to: Option<NaiveDate>,
    /// The first unconfirmed gap within the cutoff's month, if any.
    pub gap: Option<DateGap>,
}

/// One company's push readiness up to the cutoff — mirrors included (a
/// cross-posting mirror belongs to the cross-posted company).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushCompanyStatus {
    /// Company GUID.
    pub company: String,
    pub to_push: i64,
    pub incomplete: i64,
    pub potential: i64,
    /// Entries awaiting review on Classify Bank.
    #[serde(default)]
    pub to_review: i64,
    /// Nothing blocks this company and it has at least one entry to push.
    pub ready_to_push: bool,
}

// --- Push Trades to Tally --------------------------------------------------

/// One batch a sell line draws from (FIFO), or the single batch a buy creates.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchAlloc {
    pub batch: String,
    pub mfdon: Option<NaiveDate>,
    pub godown: String,
    pub qty: i64,
}

/// The inventory movement on a Shares ledger line of a trade voucher.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryPreview {
    pub stock_item: String,
    pub qty: i64,
    /// Per-unit rate in 1e-4 rupees.
    pub rate: i64,
    pub batches: Vec<BatchAlloc>,
}

/// One ledger line of a rendered trade voucher, for the Voucher Preview tab.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoucherLine {
    pub ledger: String,
    /// Signed paise: negative = debit (Dr), positive = credit (Cr).
    pub amount: i64,
    pub is_party: bool,
    pub inventory: Option<InventoryPreview>,
}

/// A trade group rendered for preview (or flagged blocked with the reason).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeVoucherPreview {
    pub group_id: i64,
    pub date: NaiveDate,
    pub investor: String,
    pub contract_no: Option<String>,
    pub narration: String,
    pub blocked: bool,
    pub block_reason: Option<String>,
    pub lines: Vec<VoucherLine>,
    /// True for the separate capital-gains voucher a sell group produces
    /// alongside its trade voucher (shown as its own card on the push screen).
    #[serde(default)]
    pub capital_gains: bool,
    /// An already-pushed voucher whose replayed allocation changed: the push
    /// re-books (ALTERs) it.
    #[serde(default)]
    pub rebook: bool,
    /// The holdings it moves all match the report (or are overridden).
    #[serde(default)]
    pub verified: bool,
    /// Why not verified (the mismatching holdings).
    #[serde(default)]
    pub verify_reason: Option<String>,
    /// Overrides applied to it in this push ("SBIN in NJ: reason").
    #[serde(default)]
    pub overrides: Vec<String>,
    /// The override comment stored when it was pushed earlier.
    #[serde(default)]
    pub push_override_comment: Option<String>,
    /// Included in the next push.
    #[serde(default)]
    pub will_push: bool,
}

/// One company's trade-push readiness: its projected holdings (Stock Summary
/// tab), its voucher previews (Voucher Preview tab), and the push gate.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeCompanyPush {
    pub company: String,
    /// The replay start: Tally's batch snapshot is taken as of this date and
    /// every group dated on/after it (pushed ones too) is replayed FIFO.
    pub replay_from: NaiveDate,
    pub holdings: Vec<HoldingRow>,
    /// Godowns the replayed groups book into (the ones needing a report).
    pub godowns: Vec<TallyMasterRef>,
    pub reports: Vec<HoldingsReportInfo>,
    pub vouchers: Vec<TradeVoucherPreview>,
    /// Pending groups the next push creates.
    pub ready_groups: i64,
    /// Pushed groups the next push re-books.
    pub rebook_groups: i64,
    /// Pending groups that can't render (missing inputs, short stock …).
    pub blocked_groups: i64,
    /// Renderable pending groups held back by an unmatched holding.
    pub unverified_groups: i64,
    pub blockers: Vec<String>,
    /// Replay consistency notes (Tally stock movements Tally Bridge didn't make).
    pub warnings: Vec<String>,
    /// Tally holdings could not be fetched (offline): nothing can push.
    pub holdings_unavailable: bool,
    pub ready_to_push: bool,
}

/// The whole Push-Trades-to-Tally overview: one entry per company with pending
/// (active, unpushed) trade groups.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradePushSummary {
    pub companies: Vec<TradeCompanyPush>,
    pub warnings: Vec<String>,
    /// Every uploaded holdings report, with each section's godown.
    #[serde(default)]
    pub reports: Vec<HoldingsReportFile>,
    /// The godowns a section can be assigned to (those of the companies
    /// with pending groups).
    #[serde(default)]
    pub targets: Vec<HoldingsTarget>,
}

/// Per-group outcome of a trade-voucher push run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeVoucherResult {
    pub group_id: i64,
    /// A re-booking (ALTER) of an already-pushed group.
    #[serde(default)]
    pub rebook: bool,
    pub ok: bool,
    pub tally_response: Option<String>,
    pub error: Option<String>,
}

// --- Corporate actions (BharatStock API) -------------------------------------

pub use crate::corporate_actions::{CaActionInputs, CaHoldingInputs};

/// Progress of a corporate-actions fetch (`ca-fetch-progress` events).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaFetchProgress {
    /// tally | api | holdings
    pub stage: String,
    pub current: usize,
    pub total: usize,
    pub label: String,
}

/// Outcome of a corporate-actions fetch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaFetchResult {
    /// Companies whose holdings were read from Tally.
    pub companies: usize,
    /// Distinct securities (ISINs) held since the last fetch.
    pub securities: usize,
    /// Securities whose corporate actions were fetched this run.
    pub fetched: usize,
    pub new_actions: usize,
    pub updated_actions: usize,
    /// Held stock items that couldn't be correlated (no/invalid ISIN, weak
    /// name match awaiting confirmation, …) — see the Stock mapping list.
    pub mapping_issues: usize,
    pub requests: i64,
    /// Requests still available today across every key.
    pub remaining_requests: i64,
    /// Every held security was fetched (the "since" window advances only then).
    pub complete: bool,
    /// Why the run stopped early (quota, network) — shown on the screen.
    pub error: Option<String>,
    pub warnings: Vec<String>,
}

/// One configured API key, masked, with today's usage.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaApiKeyStatus {
    pub id: String,
    pub masked: String,
    pub used_today: i64,
    pub limit: i64,
    pub exhausted: bool,
}

/// The corporate-actions module's settings + state for its screens.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaOverview {
    pub keys: Vec<CaApiKeyStatus>,
    pub remaining_requests: i64,
    /// First-fetch start (setting `corporateActions.initialFrom`).
    pub initial_from: NaiveDate,
    /// The last complete fetch — the next one looks at holdings since then.
    pub last_run: Option<NaiveDate>,
    pub mapping_issues: usize,
    /// Actions needing the user (inputs, a yes/no, or a kind).
    pub needs_input: usize,
    /// Actions ready for their vouchers to be created.
    pub ready: usize,
}

/// How one held stock item correlates to the API (by its NSE / BSE ticker).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaStockMapping {
    /// Company GUID.
    pub company: String,
    /// The stock item's GUID (what ticker edits address) and name (label).
    pub stock_item_guid: String,
    pub stock_item: String,
    /// The Tally ticker fields (or what was just filled into them).
    pub nse: Option<String>,
    pub bse: Option<String>,
    /// "NSE:RELIANCE" (else "BSE:…").
    pub security: Option<String>,
    /// ok | filled | missing | unlisted | duplicate | notFound | mismatch | needsConfirmation | error
    pub status: String,
    pub detail: Option<String>,
    pub api_symbol: Option<String>,
    pub api_exchange: Option<String>,
    pub api_company_name: Option<String>,
    /// The listing's current ISIN (informational).
    pub isin: Option<String>,
    pub name_score: Option<f32>,
    pub confirmed: bool,
    /// Ticker suggestions for a missing / unlisted ticker.
    pub suggestions: Vec<crate::corporate_actions::listings::TickerSuggestion>,
    pub last_ex_date: Option<NaiveDate>,
    pub refetch_from: Option<NaiveDate>,
}

/// A ledger suggested for a holding's input, with why.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaSuggestion {
    pub id: String,
    pub name: String,
    pub reason: String,
}

/// One entitled holding of an action.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaHoldingRow {
    pub id: i64,
    /// Company GUID.
    pub company: String,
    pub stock_item_guid: String,
    pub stock_item: String,
    pub godown_guid: String,
    pub godown: String,
    pub eligible_qty: i64,
    pub warning: Option<String>,
    /// Rights / buyback: subscribed / tendered (None = not answered).
    pub participated: Option<bool>,
    pub inputs: CaHoldingInputs,
    /// The quantity the voucher will carry (from the inputs/ratio).
    pub qty: Option<i64>,
    /// What's still needed (empty = ready, or declined).
    pub missing: Vec<String>,
    pub group_id: Option<i64>,
    pub group_deleted: bool,
    pub pushed: bool,
    pub ledger_suggestions: Vec<CaSuggestion>,
    pub stock_item_suggestions: Vec<String>,
}

/// One corporate action with its holdings, for the Corporate Actions screen.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaActionRow {
    pub id: i64,
    /// "NSE:RELIANCE" (else "BSE:…") — the security's key.
    pub security: String,
    /// Its current ISIN when known (informational).
    pub isin: Option<String>,
    pub symbol: Option<String>,
    pub company_name: Option<String>,
    pub action_type: String,
    pub kind: String,
    pub subject: String,
    pub ex_date: Option<NaiveDate>,
    pub record_date: Option<NaiveDate>,
    pub ratio_from: Option<f64>,
    pub ratio_to: Option<f64>,
    pub face_value: Option<f64>,
    pub inputs: CaActionInputs,
    /// Suggested from the subject / API record — prefill, never applied silently.
    pub suggested: CaActionInputs,
    pub ignored: bool,
    pub ignore_comment: Option<String>,
    /// ignored | notHeld | declined | needsInput | ready | created | pushed
    pub status: String,
    pub holdings: Vec<CaHoldingRow>,
    pub fetched_at: NaiveDateTime,
    /// Tally stock items (of the holding companies) that may be the new
    /// company's shares — demerger / merger.
    pub stock_item_suggestions: Vec<String>,
}

// --- Group roles (Settings → Tally groups) ----------------------------------

/// One role on the settings screen: its configured groups, and what the
/// built-in guess would pick while it is unset.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRoleRow {
    pub key: String,
    /// ledger | stock
    pub kind: String,
    pub label: String,
    pub hint: String,
    /// Configured group names (empty = unset).
    pub groups: Vec<String>,
    /// Has a built-in guess used while unset.
    pub has_fallback: bool,
    /// The cached groups that guess picks (shown as "currently guessed").
    pub guessed: Vec<String>,
}

/// A Tally group known from the cache (any company), with its parent.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TallyGroupInfo {
    pub name: String,
    pub parent: Option<String>,
    /// Companies it exists in.
    pub companies: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRolesView {
    pub roles: Vec<GroupRoleRow>,
    pub ledger_groups: Vec<TallyGroupInfo>,
    pub stock_groups: Vec<TallyGroupInfo>,
    /// Problems refreshing groups from Tally (per company), if any.
    pub warnings: Vec<String>,
}

// --- IPO allotments (Corporate Actions → IPO allotments) ---------------------

/// One allotment of an IPO: a company · demat (godown) and what it got.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpoAllotmentInput {
    /// Company GUID.
    pub company: String,
    pub godown_guid: String,
    pub allotment_date: NaiveDate,
    /// Shares allotted (whole units).
    pub qty: i64,
    /// Allotment price, 1e-4 rupees.
    pub rate: i64,
    /// The ledger the application money was paid from (credited).
    pub ledger_guid: String,
}

/// Book an IPO (or an FPO / OFS — booked the same way): the security (from
/// NSE's / BSE's lists) and every company's allotment. Each company books to
/// the stock item of the user's per-company choice (`stock_choices`): an
/// existing item, or a new one created there as `stock_item_name`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateIpoArgs {
    pub security: crate::corporate_actions::listings::ListedSecurity,
    pub stock_item_name: String,
    pub allotments: Vec<IpoAllotmentInput>,
    /// Every allotted company's stock-item decision (required per company).
    #[serde(default)]
    pub stock_choices: Vec<IpoStockChoice>,
}

/// One company's stock item for an offer: an existing item (pre-IPO
/// off-market holding, earlier investment …) or `None` = create a new one
/// named `CreateIpoArgs.stock_item_name`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpoStockChoice {
    /// Company GUID.
    pub company: String,
    pub stock_item_guid: Option<String>,
}

/// Which stock item an IPO books to in one company: an existing one, or the
/// one that will be created.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpoStockPlan {
    /// Company GUID.
    pub company: String,
    pub existing: Option<TallyMasterRef>,
    /// Why the existing item was chosen ("NSE ticker", "same name").
    pub reason: Option<String>,
}

/// The IPO form's context for a chosen security.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpoDraft {
    /// The name a new stock item gets (house style of the listed name).
    pub stock_item_name: String,
    pub plans: Vec<IpoStockPlan>,
    /// Paid-from ledger suggestions per company GUID.
    pub ledger_suggestions: std::collections::HashMap<String, Vec<CaSuggestion>>,
    /// Allotments of this ISIN already booked (not deleted).
    pub existing: Vec<IpoAllotmentRow>,
}

/// A booked IPO allotment (its trade group).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpoAllotmentRow {
    pub group_id: i64,
    pub company: String,
    pub allotment_date: NaiveDate,
    pub symbol: String,
    pub isin: Option<String>,
    pub security_name: Option<String>,
    pub stock_item_guid: Option<String>,
    pub stock_item: String,
    pub godown_guid: Option<String>,
    pub godown: Option<String>,
    pub qty: i64,
    /// 1e-4 rupees.
    pub rate: i64,
    /// Paise.
    pub amount: i64,
    pub ledger_guid: Option<String>,
    pub ledger_name: Option<String>,
    pub tally_voucher_id: Option<String>,
}

/// What booking an IPO did.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpoCreateResult {
    pub groups: usize,
    /// "Company: stock item" for every stock item created in Tally.
    pub created_items: Vec<String>,
}

// --- Off-market trades & gifts (Corporate Actions → Off-market & gifts) ------

/// One share bought or sold off-market.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OffMarketLineInput {
    pub stock_item_guid: String,
    /// `buy` / `sell`.
    pub action: String,
    pub qty: i64,
    /// 1e-4 rupees.
    pub rate: i64,
}

/// A charge an off-market trade carried (stamp duty, DP charges …).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OffMarketChargeInput {
    /// One of `trades::classify::CHARGE_KINDS`.
    pub kind: String,
    pub name: String,
    /// Paise, positive = a cost.
    pub amount: i64,
    pub ledger_guid: String,
}

/// Book an off-market trade: an ordinary trade group without a contract note.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateOffMarketArgs {
    /// Company GUID.
    pub company: String,
    pub godown_guid: String,
    pub trade_date: NaiveDate,
    /// Who the shares were bought from / sold to.
    pub counterparty: String,
    /// Transfer reference (DIS / instruction slip no.), kept as the contract no.
    pub reference: Option<String>,
    /// The ledger it was paid from / received in (the voucher's party side).
    pub party_ledger_guid: String,
    pub narration: Option<String>,
    pub lines: Vec<OffMarketLineInput>,
    #[serde(default)]
    pub charges: Vec<OffMarketChargeInput>,
}

/// One donor lot of a gift received.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GiftLotInput {
    /// The donor's acquisition date (leads the batch name — the holding
    /// period carries over).
    pub acquired: NaiveDate,
    /// What the donor's batch was ("Pur", "Bonus" …).
    pub label: String,
    pub qty: i64,
    /// The donor's cost of the lot, paise (0 for bonus shares).
    pub cost: i64,
}

/// Book a gift of shares given (`direction = "out"`: `qty` drawn FIFO at cost)
/// or received (`"in"`: the donor's `lots`), against `ledger_guid`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateGiftArgs {
    pub direction: String,
    /// Company GUID.
    pub company: String,
    pub godown_guid: String,
    pub gift_date: NaiveDate,
    pub stock_item_guid: String,
    /// The donor (gift received) / the donee (gift given).
    pub counterparty: String,
    pub reference: Option<String>,
    pub ledger_guid: String,
    pub narration: Option<String>,
    #[serde(default)]
    pub qty: i64,
    #[serde(default)]
    pub lots: Vec<GiftLotInput>,
}

/// A booked off-market trade or gift (its trade group).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OffMarketRow {
    pub group_id: i64,
    /// `offMarket` / `giftIn` / `giftOut`.
    pub kind: String,
    pub company: String,
    pub date: NaiveDate,
    pub counterparty: Option<String>,
    pub reference: Option<String>,
    pub godown: Option<String>,
    /// "Buy 10 Reliance Industries Ltd.", "Received 75 …".
    pub summary: String,
    pub qty: i64,
    /// Paise: the traded value / the donor's cost; `None` for a gift given
    /// (its cost comes from the FIFO replay at push).
    pub amount: Option<i64>,
    /// Σ charges, paise.
    pub charges: i64,
    /// The party ledger (trade) / gift ledger.
    pub ledger_guid: Option<String>,
    pub ledger_name: Option<String>,
    pub tally_voucher_id: Option<String>,
}

/// Ledger suggestions for the Off-market & gifts form, per company.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OffMarketSuggestions {
    pub party: Vec<CaSuggestion>,
    pub gift_in: Vec<CaSuggestion>,
    pub gift_out: Vec<CaSuggestion>,
    /// Charge kind → expense ledgers.
    pub charges: std::collections::HashMap<String, Vec<CaSuggestion>>,
}

// --- Mobile sync (Devices screen) ---------------------------------------------------------------

/// A paired phone with its transaction counts by match status.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileDevice {
    pub id: String,
    pub name: String,
    /// Company GUID chosen at pairing.
    pub company: String,
    /// Epoch milliseconds.
    pub paired_at: i64,
    pub last_sync_at: Option<i64>,
    pub last_addr: Option<String>,
    pub app_version: Option<String>,
    pub rules_version: Option<String>,
    pub revoked: bool,
    pub revoked_at: Option<i64>,
    pub pending_count: i64,
    pub unbound_count: i64,
    pub unmatched_count: i64,
    /// Tied matches awaiting a decision (resolved in a later phase).
    pub ambiguous_count: i64,
}

/// A started pairing: what the QR dialog shows.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePairStart {
    /// Identifies the token for `mobile_pair_status` (its stored hash).
    pub pairing_id: String,
    /// PROTOCOL.md section 2.1 JSON string.
    pub qr_payload: String,
    pub qr_svg: String,
    /// Epoch milliseconds.
    pub expires_at: i64,
    pub port: u16,
    pub cert_fingerprint: String,
    pub addresses: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum MobilePairStatus {
    Pending,
    Paired { device: Box<MobileDevice> },
    Expired,
}

/// The sync daemon as the Devices screen shows it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileSyncStatus {
    /// A sync identity exists (a device was set up on this machine).
    pub set_up: bool,
    pub listening: bool,
    pub port: Option<u16>,
    pub addresses: Vec<String>,
    pub cert_fingerprint: Option<String>,
    pub desktop_name: Option<String>,
    /// The database is unlocked (while locked, pushes go to the spool).
    pub unlocked: bool,
}

/// An account the phone reported that has no ledger yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileUnboundAccount {
    pub company: String,
    pub institution: String,
    /// `AccountKind` string: bank, creditCard, debitCard, prepaid, wallet, upi, unknown.
    pub kind: String,
    pub tail: String,
    pub proposed_ledger_guid: Option<String>,
    pub proposed_ledger_name: Option<String>,
    /// Transactions waiting for the binding.
    pub txn_count: i64,
}

/// One phone transaction for Bank › Phone transactions (every state, newest
/// first): what the phone sent, where it stands and what it is linked to.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileTxnRow {
    pub uuid: String,
    pub device_name: String,
    pub company: String,
    pub entry_date: String,
    /// Epoch milliseconds of the SMS / transaction.
    pub txn_at: i64,
    /// Absolute paise.
    pub amount: i64,
    pub deposit: bool,
    pub counterparty: Option<String>,
    pub given_name: Option<String>,
    pub notes: Option<String>,
    pub reference: Option<String>,
    pub currency: String,
    pub institution: Option<String>,
    pub account_tail: Option<String>,
    pub ledger_name: Option<String>,
    /// unbound | pending | ambiguous | matched | unmatched | duplicate | ignored
    pub status: String,
    pub reason: Option<String>,
    pub matched_entry: Option<EntryRef>,
    pub matched_on: Option<String>,
    pub dismissed_comment: Option<String>,
    /// The SMS text, when the phone sent it.
    pub sms: Option<String>,
    pub sms_sender: Option<String>,
    /// `facts.source`: sms | manual | mail.
    pub source: String,
    /// The bank alert mail, when the phone read the payment from one.
    pub mail: Option<MobileMail>,
}

/// A phone transaction the desktop user has to resolve: a tied match or an
/// unmatched / foreign-currency row.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileMatchItem {
    pub uuid: String,
    pub device_name: String,
    pub company: String,
    pub entry_date: String,
    /// Absolute paise.
    pub amount: i64,
    pub deposit: bool,
    pub counterparty: Option<String>,
    pub reference: Option<String>,
    pub currency: String,
    pub account_tail: Option<String>,
    pub ledger_name: Option<String>,
    /// `ambiguous` | `unmatched`.
    pub status: String,
    /// `tie` | `noCandidate` | `foreignCurrency`.
    pub reason: Option<String>,
    /// The tied entries (ambiguous rows only).
    pub candidates: Vec<EntryRef>,
}

// --- Reports (read-only Trial Balance / Group Summary / Ledger Vouchers) ---

/// One voucher as Tally holds it, for the reports. `lines` keep Tally's sign
/// (negative = debit).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TallyVoucher {
    pub guid: String,
    pub date: chrono::NaiveDate,
    pub voucher_type: String,
    pub number: String,
    pub narration: String,
    pub lines: Vec<TallyVoucherLine>,
    /// Lines whose amount couldn't be read (e.g. a foreign-currency form).
    #[serde(default)]
    pub unread_lines: u32,
}

/// One ledger line of a [`TallyVoucher`] (paise, Tally's sign).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TallyVoucherLine {
    pub ledger: String,
    pub amount: i64,
}

/// The period a report covers (both ends inclusive) for one company.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportArgs {
    pub company: String,
    pub from: chrono::NaiveDate,
    pub to: chrono::NaiveDate,
}

/// Unpushed movement of one ledger. Every amount is paise, debit-positive.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReportSums {
    /// Net (debit − credit) of what is dated before the period.
    pub before: i64,
    pub dr: i64,
    pub cr: i64,
    /// Entries in the period.
    pub count: i64,
}

/// One ledger's figures. `tally_*` are Tally's own (debit-positive paise);
/// `unpushed` counts every unpushed entry, `reviewed` only the fully reviewed
/// ones (what the next push would send). The frontend combines them by basis.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReportLedger {
    pub guid: String,
    pub name: String,
    /// The group it sits under ("" = a primary ledger).
    pub parent: String,
    /// The ledger exists in Tally (false: known only from unpushed entries).
    pub in_tally: bool,
    /// An income / expense head (its balance starts at zero each year).
    pub revenue: bool,
    pub tally_opening: i64,
    pub tally_dr: i64,
    pub tally_cr: i64,
    /// Tally's own balance at the period's end (balance-sheet ledgers), for
    /// the self-check: it must equal opening + debit − credit.
    pub tally_closing_check: Option<i64>,
    pub unpushed: ReportSums,
    pub reviewed: ReportSums,
}

/// A group of the company's tree ("" parent = a primary group).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReportGroup {
    pub name: String,
    pub parent: String,
}

/// The data behind the Trial Balance, Group Summary and Ledger Vouchers of one
/// company and period.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrialBalanceReport {
    pub company: String,
    pub company_name: String,
    pub from: Option<chrono::NaiveDate>,
    pub to: Option<chrono::NaiveDate>,
    /// Where income / expense heads start from (1 April, or the books-
    /// beginning date when later).
    pub year_start: Option<chrono::NaiveDate>,
    /// Tally answered; when false every `tally_*` figure is 0.
    pub tally_ok: bool,
    /// When Tally was read (local time, "25 Dec 2026, 09:12").
    pub tally_read_at: String,
    pub warnings: Vec<String>,
    pub groups: Vec<ReportGroup>,
    pub ledgers: Vec<ReportLedger>,
    /// Unpushed entries in the period, how many aren't fully reviewed, and how
    /// many have no counterpart ledger yet.
    pub unpushed_count: i64,
    pub unreviewed_count: i64,
    pub unclassified_count: i64,
    /// Unpushed trade groups in the period (not counted in this version).
    pub unpushed_trade_groups: i64,
    /// Ledgers whose Tally closing doesn't equal opening + debit − credit.
    pub mismatched: Vec<String>,
}

/// One line of a Ledger Vouchers report.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReportVoucherLine {
    pub date: Option<chrono::NaiveDate>,
    /// `tally` or `unpushed`.
    pub source: String,
    pub entry_id: Option<i64>,
    pub voucher_type: String,
    pub voucher_no: String,
    /// The other ledger(s) of the voucher.
    pub particulars: String,
    pub narration: String,
    pub dr: i64,
    pub cr: i64,
    /// Unpushed lines: fully reviewed (would go in the next push).
    pub reviewed: bool,
    /// Unpushed lines: "Done", "Check" or "Needs ledger".
    pub status: String,
}

/// The lines of one ledger in a period (the opening comes from the Trial
/// Balance row).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerVoucherReport {
    pub tally_ok: bool,
    pub warnings: Vec<String>,
    pub lines: Vec<ReportVoucherLine>,
}

/// First and last date of a company's unpushed entries (None when none).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnpushedSpan {
    pub from: Option<chrono::NaiveDate>,
    pub to: Option<chrono::NaiveDate>,
    pub count: i64,
}
