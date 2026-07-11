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
    pub name: String,
    pub guid: Option<String>,
}

/// The configurable Tally connection (host + port). Blank values fall back to
/// `localhost:9000` when the endpoint is built.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TallyConnection {
    pub host: String,
    pub port: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TallyLedger {
    /// Canonical reference — every entry points at a ledger by this.
    pub guid: String,
    pub name: String,
    pub parent: Option<String>,
    /// In a Bank or Bank-OD account group.
    pub is_bank: bool,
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
    /// Raw `<LINKEDCOMPANY>`/`<LINKEDLEDGER>` UDF values currently set on
    /// this ledger in Tally, if any. Used to discover pre-existing links.
    pub linked_company: Option<String>,
    pub linked_ledger: Option<String>,
}

/// Which eligible parent group a linkable ledger belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkGroupKind {
    FamilyLoan,
    AddonCard,
}

impl LinkGroupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LinkGroupKind::FamilyLoan => "familyLoan",
            LinkGroupKind::AddonCard => "addonCard",
        }
    }
}

impl std::str::FromStr for LinkGroupKind {
    type Err = ();

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "familyLoan" => Ok(LinkGroupKind::FamilyLoan),
            "addonCard" => Ok(LinkGroupKind::AddonCard),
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
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TallyMasterRef {
    pub name: String,
    pub guid: Option<String>,
}

/// A cached stock-item/godown list with provenance (mirrors [`LedgerList`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TallyMasterList {
    pub items: Vec<TallyMasterRef>,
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

/// One row of the trade push's **Stock Summary** tab: the projected holding of
/// a stock item in a godown after this app's pending trades are pushed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldingRow {
    pub stock_item: String,
    pub godown: String,
    /// Closing qty per Tally's batch report.
    pub tally_qty: i64,
    /// Sum of pending buy quantities for this item/godown.
    pub net_buy: i64,
    /// Sum of pending sell quantities.
    pub net_sell: i64,
    /// `tally_qty + net_buy − net_sell` — compared against the broker holding.
    pub projected: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerList {
    pub ledgers: Vec<TallyLedger>,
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
}

/// The parser's raw output for a statement file (before DB/Tally context is
/// applied to build an [`ImportPreview`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedStatement {
    pub entity: Option<String>,
    pub delimiter: String,
    pub headers: Vec<String>,
    pub transactions: Vec<ParsedTransaction>,
    pub balances: StatementBalances,
    pub skipped_leading: usize,
    pub skipped_trailing: usize,
    pub warnings: Vec<String>,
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
    pub delimiter: String,
    pub headers: Vec<String>,
    pub balances: StatementBalances,
    pub entity_match: EntityMatch,
    pub balance_check: BalanceCheck,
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
    pub rows: Vec<ConfirmRow>,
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
    /// Suggested counterpart ledgers (from rules/history), from metadata.
    pub suggestions: Vec<String>,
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

/// One page of query results plus the total match count (for "X of Y") and a
/// server-computed summary of which bulk actions apply to the **whole** matching
/// set (so "select all matching" can filter actions precisely without loading
/// every row).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryPage {
    pub rows: Vec<LedgerEntryRow>,
    /// Total rows matching the filter, ignoring limit/offset.
    pub total: i64,
    pub offset: i64,
    pub limit: Option<i64>,
    pub availability: BulkAvailability,
}

/// Aggregate over the full filtered set, telling the UI which bulk actions are
/// valid for **every** matching row (used for "select all matching").
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkAvailability {
    /// Distinct companies in the match (single-company actions need == 1).
    pub company_count: i64,
    /// The sole company, when `company_count == 1`.
    pub single_company: Option<String>,
    /// Every matching row's open (counterpart) side is freely editable.
    pub all_open_editable: bool,
    /// Every matching row is a plain normal, non-mirror, active, unposted entry
    /// (eligible for bulk cross-posting).
    pub all_normal_non_mirror: bool,
    /// Every matching row currently carries a non-normal type (eligible for bulk
    /// convert-to-regular).
    pub all_typed: bool,
    pub any_deleted: bool,
    pub any_active: bool,
    pub any_posted: bool,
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
    pub companies: Vec<String>,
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
    /// Counterpart ledger suggested from the category (via rules), if any.
    pub suggested_ledger_guid: Option<String>,
    pub suggested_ledger_name: Option<String>,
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
    /// Replacement narration (comment), when the user keeps it.
    pub narration: Option<String>,
    /// Counterpart ledger to classify the open side with, when chosen.
    pub counterpart_ledger_guid: Option<String>,
    pub counterpart_ledger_name: Option<String>,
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
    /// Entries that received metadata/narration enrichment.
    pub enriched: usize,
    /// Entries whose open side was classified from a chosen counterpart.
    pub classified: usize,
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

// --- Trade import (broker contract notes / transaction reports) -------------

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
    /// Tally stock item this trade books to (defaults to the symbol; editable
    /// on the review screen).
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

/// A group of trades that share one set of charges (one voucher). A contract
/// note is one group (net charges over all its trades); a report row with its
/// own charge columns is its own group.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeGroupPreview {
    /// Normalized broker slug (zerodha | nj | groww | …, or "" when the file
    /// doesn't name one — editable per file before confirming).
    pub broker: String,
    pub investor: String,
    /// Demat/client identifier (BOID or UCC), if the document carries one.
    pub demat: Option<String>,
    pub trade_date: NaiveDate,
    pub contract_no: Option<String>,
    /// contractNote | report
    pub source_kind: String,
    pub trades: Vec<TradeLine>,
    pub charges: Vec<TradeCharge>,
    /// Net receivable/(payable) as printed, signed paise, when declared.
    pub net_obligation: Option<i64>,
    /// Matched Tally company (auto-suggested from the investor; editable).
    pub company: Option<String>,
    /// Party ledger carrying the pay-in/pay-out obligation for this
    /// demat/broker (suggested by name; editable).
    pub broker_ledger_guid: Option<String>,
    pub broker_ledger_name: Option<String>,
    /// Ledger inventory changes book under (suggested "Shares"; editable).
    pub shares_ledger_guid: Option<String>,
    pub shares_ledger_name: Option<String>,
    /// Ledger ETF/mutual-fund inventory books under (suggested "ETF"); shares
    /// use `shares_ledger`, ETFs this — routed per trade by ISIN.
    pub etf_ledger_guid: Option<String>,
    pub etf_ledger_name: Option<String>,
    /// The investor's capital ledger ("Cap - <investor>"), which carries the
    /// self-cancelling 1-paise balancing entry on a zero-cost bonus voucher.
    /// Suggested from the investor name; required only for bonus groups.
    pub capital_ledger_guid: Option<String>,
    pub capital_ledger_name: Option<String>,
    /// Capital-gains income ledgers (auto-suggested by name; required only when
    /// the group sells): short-term and long-term.
    pub stcg_ledger_guid: Option<String>,
    pub stcg_ledger_name: Option<String>,
    pub ltcg_ledger_guid: Option<String>,
    pub ltcg_ledger_name: Option<String>,
    /// Tally godown the holdings sit in — godowns represent the broker/demat
    /// (suggested by broker name; editable).
    pub godown: Option<String>,
    /// Overlap with already-imported trade groups, if any (user must choose
    /// which import to keep).
    pub conflict: Option<TradeConflict>,
}

/// An existing trade group that shares at least one trade identity with a
/// group being imported.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictGroup {
    pub group_id: i64,
    pub file_name: String,
    pub imported_at: NaiveDateTime,
    pub contract_no: Option<String>,
    pub trade_date: NaiveDate,
    /// All active trades of the existing group; the UI splits them into
    /// common vs other by `dedupe_key`.
    pub trades: Vec<TradeLine>,
}

/// Conflict between a new group and previously imported groups: the same
/// trade identity (broker+demat+share+date+investor) already exists. The user
/// chooses which side survives; the other is deleted/skipped whole (charges
/// are aggregated, so groups cannot be split).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeConflict {
    /// Dedupe keys present both in the new group and in an existing group.
    pub common_keys: Vec<String>,
    pub existing_groups: Vec<ConflictGroup>,
}

/// One parsed file in a trade-import preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeFilePreview {
    pub file_name: String,
    pub file_hash: String,
    /// Broker slug detected from the document ("" when unknown).
    pub broker: String,
    pub groups: Vec<TradeGroupPreview>,
    /// Dividend records are never imported; count skipped for the summary.
    pub skipped_dividends: usize,
    pub warnings: Vec<String>,
    /// This exact file was already imported (hash match).
    pub already_imported: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeImportPreview {
    pub files: Vec<TradeFilePreview>,
}

/// A group sent back for saving, with the user's matching choices and (when
/// conflicted) the resolution.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmTradeGroup {
    pub broker: String,
    pub investor: String,
    pub demat: Option<String>,
    pub trade_date: NaiveDate,
    pub contract_no: Option<String>,
    pub source_kind: String,
    pub trades: Vec<TradeLine>,
    pub charges: Vec<TradeCharge>,
    pub net_obligation: Option<i64>,
    pub company: Option<String>,
    pub broker_ledger_guid: Option<String>,
    pub broker_ledger_name: Option<String>,
    pub shares_ledger_guid: Option<String>,
    pub shares_ledger_name: Option<String>,
    /// Ledger ETF/mutual-fund inventory books under (suggested "ETF"); shares
    /// use `shares_ledger`, ETFs this — routed per trade by ISIN.
    pub etf_ledger_guid: Option<String>,
    pub etf_ledger_name: Option<String>,
    /// The investor's capital ledger ("Cap - <investor>") for a bonus voucher's
    /// balancing 1-paise entry.
    #[serde(default)]
    pub capital_ledger_guid: Option<String>,
    #[serde(default)]
    pub capital_ledger_name: Option<String>,
    /// Capital-gains income ledgers (short-term / long-term).
    #[serde(default)]
    pub stcg_ledger_guid: Option<String>,
    #[serde(default)]
    pub stcg_ledger_name: Option<String>,
    #[serde(default)]
    pub ltcg_ledger_guid: Option<String>,
    #[serde(default)]
    pub ltcg_ledger_name: Option<String>,
    #[serde(default)]
    pub godown: Option<String>,
    /// keepNew (supersede the old groups) | keepOld (skip this group).
    /// Required when the group conflicts; re-verified server-side.
    #[serde(default)]
    pub resolution: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmTradeFile {
    pub file_name: String,
    pub file_hash: String,
    pub broker: String,
    pub groups: Vec<ConfirmTradeGroup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmTradeImportArgs {
    pub files: Vec<ConfirmTradeFile>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeImportSaveResult {
    pub saved_groups: usize,
    pub saved_trades: usize,
    /// Groups skipped because the user kept the earlier import.
    pub skipped_groups: usize,
    /// Earlier groups soft-deleted because the user kept this import.
    pub superseded_groups: usize,
}

/// A stored trade group for the review screen (lines + charges included; the
/// volume is small enough to keep the payload flat).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeGroupRow {
    pub id: i64,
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
    pub godown: Option<String>,
    pub net_obligation: Option<i64>,
    pub narration: Option<String>,
    pub tally_voucher_id: Option<String>,
    pub deleted: bool,
    pub deleted_comment: Option<String>,
    pub file_name: String,
    pub imported_at: NaiveDateTime,
    pub trades: Vec<TradeLine>,
    pub charges: Vec<TradeCharge>,
}

/// Review-screen edits for one group, applied atomically.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeReviewPatch {
    pub group_id: i64,
    pub company: Option<String>,
    pub broker_ledger_guid: Option<String>,
    pub broker_ledger_name: Option<String>,
    pub shares_ledger_guid: Option<String>,
    pub shares_ledger_name: Option<String>,
    /// Ledger ETF/mutual-fund inventory books under (suggested "ETF"); shares
    /// use `shares_ledger`, ETFs this — routed per trade by ISIN.
    pub etf_ledger_guid: Option<String>,
    pub etf_ledger_name: Option<String>,
    /// The investor's capital ledger ("Cap - <investor>") for a bonus voucher.
    #[serde(default)]
    pub capital_ledger_guid: Option<String>,
    #[serde(default)]
    pub capital_ledger_name: Option<String>,
    /// Demerger inputs (DE-MERGE groups): parent stock item + cost % (bps) to
    /// the demerged company.
    #[serde(default)]
    pub parent_stock_item: Option<String>,
    #[serde(default)]
    pub demerger_cost_bps: Option<i64>,
    /// Split ratio (old : new quantity) for a SPLIT group.
    #[serde(default)]
    pub split_ratio_from: Option<i64>,
    #[serde(default)]
    pub split_ratio_to: Option<i64>,
    /// Rights-issue subscription rate (1e-4 rupees) + suspense ledger credited,
    /// for a RIGHT ISSUE group.
    #[serde(default)]
    pub right_issue_rate: Option<i64>,
    #[serde(default)]
    pub suspense_ledger_guid: Option<String>,
    #[serde(default)]
    pub suspense_ledger_name: Option<String>,
    /// Capital-gains income ledgers (short-term / long-term) for a sell group.
    #[serde(default)]
    pub stcg_ledger_guid: Option<String>,
    #[serde(default)]
    pub stcg_ledger_name: Option<String>,
    #[serde(default)]
    pub ltcg_ledger_guid: Option<String>,
    #[serde(default)]
    pub ltcg_ledger_name: Option<String>,
    #[serde(default)]
    pub godown: Option<String>,
    pub narration: Option<String>,
    /// Per-charge expense ledger + deductibility + split-method assignments.
    #[serde(default)]
    pub charges: Vec<ChargeLedgerPatch>,
    /// Per-line stock item names.
    #[serde(default)]
    pub lines: Vec<LineStockPatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChargeLedgerPatch {
    pub id: i64,
    pub ledger_guid: Option<String>,
    pub ledger_name: Option<String>,
    /// Deductible-from-capital-gains toggle for this charge.
    #[serde(default = "default_true")]
    pub deductible: bool,
    /// Split method across scrips: evenly | proportional | custom.
    #[serde(default = "default_split_method")]
    pub split_method: String,
    /// JSON map of trade_line id (string) -> paise, for the custom split.
    #[serde(default)]
    pub split_custom: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineStockPatch {
    pub id: i64,
    pub stock_item: String,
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

// --- Classification rules --------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassificationRule {
    pub id: i64,
    pub pattern: String,
    pub match_kind: MatchKind,
    /// Counterpart ledger to apply, by GUID (name cached for display).
    pub ledger_guid: Option<String>,
    pub ledger_name: String,
    pub voucher_type: Option<String>,
    pub enabled: bool,
    pub auto_apply: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MatchKind {
    Contains,
    Exact,
    Regex,
}

/// Same as [`ClassificationRule`] but with an optional id, for create/update.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassificationRuleInput {
    pub id: Option<i64>,
    pub pattern: String,
    pub match_kind: MatchKind,
    pub ledger_guid: Option<String>,
    pub ledger_name: String,
    pub voucher_type: Option<String>,
    pub enabled: bool,
    pub auto_apply: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SuggestionSource {
    Rule,
    History,
    Manual,
}

// --- Intercompany account linking -------------------------------------

/// A two-way mapping between one company's Family Loans / Add-on Cards
/// ledger and its counterpart in another company. Saving pushes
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
    /// Set only on the response to a save/delete when the Tally push
    /// partially failed but the local mapping was kept anyway (offline-
    /// friendly, like the rest of the ledger cache).
    #[serde(default)]
    pub sync_warning: Option<String>,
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

/// A suggested transfer counterpart for an entry: the matching entry in
/// another of our accounts (same date and amount, opposite direction).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContraSuggestion {
    /// "contra" (same company) | "fundTransfer" (cross company).
    pub kind: String,
    pub partner: EntryRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementSummary {
    pub id: i64,
    pub file_name: String,
    pub company: String,
    pub bank_ledger_name: Option<String>,
    pub imported_at: NaiveDateTime,
    pub entry_count: i64,
    pub from_date: Option<NaiveDate>,
    pub to_date: Option<NaiveDate>,
}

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
}

/// Per bank-account readiness for the push-to-Tally summary, evaluated up to
/// the selected cutoff date (or over everything when no cutoff is chosen).
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    /// Interior gaps between adjacent imported statements.
    pub coverage_gaps: Vec<DateGap>,
    /// The latest imported statement reaches at least the cutoff date.
    pub covered_to_cutoff: bool,
    /// Closing balance per the imported statements as of the cutoff: the
    /// running balance of the last active entry on/before the cutoff. The user
    /// matches this against the actual statement they open alongside.
    pub computed_closing: Option<i64>,
    /// The Tally book (closing) balance, negated into the statement's sign
    /// convention (positive = funds available), for reference.
    pub tally_closing_balance: Option<i64>,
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
    /// Ready, unpushed cross-posting mirror entries (loan -> external head)
    /// in scope. They push as Journal vouchers and are included in
    /// `total_to_push`; surfaced separately for the summary.
    pub cross_posting_journals: i64,
    /// All in-scope entries are valid and there is at least one to push.
    pub ready_to_push: bool,
    pub warnings: Vec<String>,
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
}

/// One company's trade-push readiness: its projected holdings (Stock Summary
/// tab), its voucher previews (Voucher Preview tab), and the push gate.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeCompanyPush {
    pub company: String,
    pub holdings: Vec<HoldingRow>,
    pub vouchers: Vec<TradeVoucherPreview>,
    pub ready_groups: i64,
    pub blocked_groups: i64,
    pub blockers: Vec<String>,
    /// Tally holdings could not be fetched (offline); FIFO/projection is
    /// computed from an empty baseline, so sells will look short.
    pub holdings_unavailable: bool,
    /// At least one ready group and nothing that must block the whole company.
    pub ready_to_push: bool,
}

/// The whole Push-Trades-to-Tally overview: one entry per company with pending
/// (active, unpushed) trade groups.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradePushSummary {
    pub companies: Vec<TradeCompanyPush>,
    pub warnings: Vec<String>,
}

/// Per-group outcome of a trade-voucher push run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeVoucherResult {
    pub group_id: i64,
    pub ok: bool,
    pub tally_response: Option<String>,
    pub error: Option<String>,
}
