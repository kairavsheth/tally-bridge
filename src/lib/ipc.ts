// Typed wrappers around Tauri's invoke(). All backend access goes through
// this module so commands stay discoverable and consistently typed.
import { invoke } from "@tauri-apps/api/core";
import type {
  AuthStatus,
  BalanceReeval,
  SetupResult,
  ClassificationRule,
  CompanyList,
  ConfirmExpenseArgs,
  ConfirmImportArgs,
  ContraSuggestion,
  EntryDetail,
  EntryFilterContext,
  EntryPage,
  EntryQuery,
  EntryRef,
  NarrationSegment,
  ExpenseApplyResult,
  ExpenseImportOverrides,
  ExpenseImportPreview,
  ImportPreview,
  ImportSaveResult,
  ConfirmTradeImportArgs,
  TallyMasterList,
  TradeGroupRow,
  TradeImportPreview,
  TradeImportSaveResult,
  TradeReviewPatch,
  IntercompanyLink,
  IntercompanyLinkInput,
  LedgerEntryRow,
  LedgerList,
  PushSummary,
  StatementSummary,
  TallyConnection,
  TradePushSummary,
  TradeVoucherResult,
  VoucherResult,
} from "./types";

// --- Auth / database lock --------------------------------------------------

export function authStatus(): Promise<AuthStatus> {
  return invoke("auth_status");
}

/** Connected FIDO2 security keys, for live "insert your key" hints. */
export function listFidoDevices(): Promise<string[]> {
  return invoke("list_fido_devices");
}

/** First-run setup: enroll the primary passkey and create the database. */
export function setupDatabase(args: {
  label?: string;
  pin?: string;
}): Promise<SetupResult> {
  return invoke("setup_database", { args });
}

export function unlockDatabase(args?: {
  pin?: string;
  recoveryCode?: string;
}): Promise<AuthStatus> {
  return invoke("unlock_database", { args });
}

export function lockDatabase(): Promise<AuthStatus> {
  return invoke("lock_database");
}

/** Enroll the connected security key as a backup (requires unlocked). */
export function enrollBackupKey(args: {
  label?: string;
  pin?: string;
}): Promise<AuthStatus> {
  return invoke("enroll_backup_key", { args });
}

export function removeEnrolledKey(id: string): Promise<AuthStatus> {
  return invoke("remove_enrolled_key", { id });
}

// --- Tally masters (cached; GUID-keyed) ------------------------------------

export function fetchCompanies(refresh = false): Promise<CompanyList> {
  return invoke("fetch_companies", { refresh });
}

export function fetchLedgers(
  company: string,
  bankOnly = true,
  refresh = false
): Promise<LedgerList> {
  return invoke("fetch_ledgers", { company, bankOnly, refresh });
}

/** Stock items of a company (trade import: per-trade stock item picker). */
export function fetchStockItems(company: string, refresh = false): Promise<TallyMasterList> {
  return invoke("fetch_stock_items", { company, refresh });
}

/** Godowns of a company — the brokers/demat accounts holdings sit in. */
export function fetchGodowns(company: string, refresh = false): Promise<TallyMasterList> {
  return invoke("fetch_godowns", { company, refresh });
}

export function tallyPing(): Promise<boolean> {
  return invoke("tally_ping");
}

/** The saved Tally connection (host + port), defaults applied when unset. */
export function getTallyConnection(): Promise<TallyConnection> {
  return invoke("get_tally_connection", {});
}

/** Persist the Tally connection and apply it to the live client immediately. */
export function setTallyConnection(host: string, port: string): Promise<void> {
  return invoke("set_tally_connection", { host, port });
}

// --- Import ---------------------------------------------------------------

export function importStatement(
  path: string,
  company: string,
  bankLedgerGuid: string
): Promise<ImportPreview> {
  return invoke("import_statement", { path, company, bankLedgerGuid });
}

export function confirmImport(args: ConfirmImportArgs): Promise<ImportSaveResult> {
  return invoke("confirm_import", { args });
}

export function reevaluateBalance(company: string, bankLedgerGuid: string): Promise<BalanceReeval> {
  return invoke("reevaluate_balance", { company, bankLedgerGuid });
}

export function listStatements(): Promise<StatementSummary[]> {
  return invoke("list_statements");
}

// --- Expense report import -------------------------------------------------

/**
 * Parse an expense report, map its columns + home accounts, and match its
 * rows against imported statement entries. `overrides` re-runs the preview
 * with a user-edited column mapping and/or account bindings. Nothing is
 * persisted until {@link confirmExpenseImport}.
 */
export function importExpenseReport(
  path: string,
  company: string,
  overrides?: ExpenseImportOverrides
): Promise<ExpenseImportPreview> {
  return invoke("import_expense_report", { path, company, overrides: overrides ?? null });
}

export function confirmExpenseImport(args: ConfirmExpenseArgs): Promise<ExpenseApplyResult> {
  return invoke("confirm_expense_import", { args });
}

// --- Trade import (broker contract notes / transaction reports) -------------

/**
 * Parse the selected broker files into trade groups, flag idempotency
 * conflicts against earlier imports and suggest company/ledger matches.
 * `brokers` (parallel to `paths`) overrides the detected broker per file —
 * re-run the preview with it when a report doesn't name its broker, since the
 * broker is part of every trade's identity key. Nothing is persisted until
 * {@link confirmTradeImport}.
 */
export function importTradeFiles(
  paths: string[],
  brokers?: string[]
): Promise<TradeImportPreview> {
  return invoke("import_trade_files", { paths, brokers: brokers ?? null });
}

export function confirmTradeImport(
  args: ConfirmTradeImportArgs
): Promise<TradeImportSaveResult> {
  return invoke("confirm_trade_import", { args });
}

/** Stored trade groups for the review screen, newest first. */
export function listTradeGroups(includeDeleted = false): Promise<TradeGroupRow[]> {
  return invoke("list_trade_groups", { includeDeleted });
}

/** Apply review edits (company/ledgers/stock items/narration) to one group. */
export function saveTradeReview(patch: TradeReviewPatch): Promise<TradeGroupRow> {
  return invoke("save_trade_review", { patch });
}

export function deleteTradeGroup(groupId: number, comment: string): Promise<void> {
  return invoke("delete_trade_group", { groupId, comment });
}

export function restoreTradeGroup(groupId: number): Promise<void> {
  return invoke("restore_trade_group", { groupId });
}

// --- Ledger entries (grid) -------------------------------------------------

export function listEntries(
  statementId: number,
  includeDeleted = false
): Promise<LedgerEntryRow[]> {
  return invoke("list_entries", { statementId, includeDeleted });
}

export function getEntry(entryId: number): Promise<LedgerEntryRow | null> {
  return invoke("get_entry", { entryId });
}

/** Day Book: query a page of entries across all statements with a flat filter. */
export function queryEntries(query: EntryQuery): Promise<EntryPage> {
  return invoke("query_entries", { query });
}

/** All entry ids matching a query (for "select all matching" bulk actions). */
export function queryEntryIds(query: EntryQuery): Promise<number[]> {
  return invoke("query_entry_ids", { query });
}

/** Field names available for @mention narration templates. */
export function narrationFieldOptions(): Promise<string[]> {
  return invoke("narration_field_options", {});
}

/** The full original statement/expense detail behind one entry (expanded row). */
export function entryDetail(entryId: number): Promise<EntryDetail | null> {
  return invoke("entry_detail", { entryId });
}

/** Live data context (companies, ledgers, keys, values) for the query bar. */
export function entryFilterContext(): Promise<EntryFilterContext> {
  return invoke("entry_filter_context", {});
}

/** Read a UI setting (saved/recent Day Book queries live here). */
export function getSetting(key: string): Promise<string | null> {
  return invoke("get_setting", { key });
}

/** Write a UI setting. */
export function setSetting(key: string, value: string): Promise<void> {
  return invoke("set_setting", { key, value });
}

export function setEntryCounterpart(
  entryId: number,
  ledgerGuid: string,
  ledgerName: string
): Promise<void> {
  return invoke("set_entry_counterpart", { entryId, ledgerGuid, ledgerName });
}

export function setEntryNarration(entryId: number, narration: string): Promise<void> {
  return invoke("set_entry_narration", { entryId, narration });
}

/** Clear an entry's open (counterpart) ledger back to blank/incomplete. */
export function clearEntryCounterpart(entryId: number): Promise<void> {
  return invoke("clear_entry_counterpart", { entryId });
}

export function deleteEntry(entryId: number, comment: string): Promise<void> {
  return invoke("delete_entry", { entryId, comment });
}

export function suggestContraPartner(entryId: number): Promise<ContraSuggestion | null> {
  return invoke("suggest_contra_partner", { entryId });
}

export function mergeContra(
  survivorId: number,
  otherId: number,
  comment: string
): Promise<void> {
  return invoke("merge_contra", { survivorId, otherId, comment });
}

export function unmergeContra(survivorId: number): Promise<void> {
  return invoke("unmerge_contra", { survivorId });
}

/** Confirm a fund transfer between two entries (both remain, cross-linked). */
export function linkFundTransfer(entryId: number, partnerId: number): Promise<void> {
  return invoke("link_fund_transfer", { entryId, partnerId });
}

export function unlinkFundTransfer(entryId: number): Promise<void> {
  return invoke("unlink_fund_transfer", { entryId });
}

/**
 * Clear a contra/fund-transfer/cross-posting tag — the entry becomes a normal
 * transaction (a mirror is dropped, a merge/link undone). This is the "convert
 * to regular" action; auto-detection stays in metadata.
 */
export function clearTransferTag(entryId: number): Promise<void> {
  return invoke("clear_transfer_tag", { entryId });
}

/**
 * Confirm a pending cash withdrawal/deposit: shift it from potential contra to a
 * cash contra. The company's sole Cash-in-Hand ledger is auto-filled (left blank
 * when there are several); the cash side then stays an editable inline dropdown.
 */
export function confirmCashContra(entryId: number): Promise<void> {
  return invoke("confirm_cash_contra", { entryId });
}

/**
 * Manually convert a normal entry to a cash contra (an undetected cash
 * withdrawal/deposit). No potential stage — the cash ledger is then chosen
 * inline (auto-filled when the company has a single one).
 */
export function convertToCashContra(entryId: number): Promise<void> {
  return invoke("convert_to_cash_contra", { entryId });
}

// --- Transaction-type conversion (Day Book) --------------------------------

/**
 * Candidate opposite entries for a manual contra/transfer conversion: same
 * date + amount + opposite direction. `kind` "contra" ⇒ same company,
 * "fundTransfer" ⇒ a different company.
 */
export function transferCandidates(entryId: number, kind: string): Promise<EntryRef[]> {
  return invoke("transfer_candidates", { entryId, kind });
}

/** Convert a normal entry to a contra against the chosen same-company opposite. */
export function convertToContra(
  entryId: number,
  partnerId: number,
  comment: string
): Promise<void> {
  return invoke("convert_to_contra", { entryId, partnerId, comment });
}

/** Convert a normal entry to a fund transfer (opposite + linked pair). */
export function convertToTransfer(
  entryId: number,
  partnerId: number,
  linkId: number
): Promise<void> {
  return invoke("convert_to_transfer", { entryId, partnerId, linkId });
}

/** Convert a normal entry to a cross-posting (linked pair + external head). */
export function convertToCrossPosting(
  entryId: number,
  linkId: number,
  externalLedgerGuid: string,
  externalLedgerName: string
): Promise<void> {
  return invoke("convert_to_cross_posting", {
    entryId,
    linkId,
    externalLedgerGuid,
    externalLedgerName,
  });
}

/** Re-resolve a transfer/cross-posting's linked pair (propagates to partner). */
export function setTransferPair(entryId: number, linkId: number): Promise<void> {
  return invoke("set_transfer_pair", { entryId, linkId });
}

// --- Bulk actions (Day Book multi-select) ----------------------------------

export function bulkDeleteEntries(entryIds: number[], comment: string): Promise<number> {
  return invoke("bulk_delete_entries", { entryIds, comment });
}

export function restoreEntry(entryId: number): Promise<void> {
  return invoke("restore_entry", { entryId });
}

export function bulkRestore(entryIds: number[]): Promise<number> {
  return invoke("bulk_restore", { entryIds });
}

export function bulkSetCounterpart(
  entryIds: number[],
  ledgerGuid: string,
  ledgerName: string
): Promise<number> {
  return invoke("bulk_set_counterpart", { entryIds, ledgerGuid, ledgerName });
}

export function bulkSetNarration(entryIds: number[], narration: string): Promise<number> {
  return invoke("bulk_set_narration", { entryIds, narration });
}

/** Bulk: apply an @mention narration template (per-row field substitution). */
export function bulkApplyNarrationTemplate(
  entryIds: number[],
  segments: NarrationSegment[]
): Promise<number> {
  return invoke("bulk_apply_narration_template", { entryIds, segments });
}

export function bulkConvertRegular(entryIds: number[]): Promise<number> {
  return invoke("bulk_convert_regular", { entryIds });
}

export function bulkCrossPost(
  entryIds: number[],
  linkId: number,
  externalLedgerGuid: string,
  externalLedgerName: string
): Promise<number> {
  return invoke("bulk_cross_post", { entryIds, linkId, externalLedgerGuid, externalLedgerName });
}

// --- Rules -----------------------------------------------------------------

export function listRules(): Promise<ClassificationRule[]> {
  return invoke("list_rules");
}

export function saveRule(
  rule: Omit<ClassificationRule, "id"> & { id?: number }
): Promise<ClassificationRule> {
  return invoke("save_rule", { rule });
}

export function deleteRule(id: number): Promise<void> {
  return invoke("delete_rule", { id });
}

// --- Intercompany account linking -------------------------------------------

export function listIntercompanyLinks(): Promise<IntercompanyLink[]> {
  return invoke("list_intercompany_links");
}

export function saveIntercompanyLink(input: IntercompanyLinkInput): Promise<IntercompanyLink> {
  return invoke("save_intercompany_link", { input });
}

export function deleteIntercompanyLink(id: number): Promise<void> {
  return invoke("delete_intercompany_link", { id });
}

/** Scan two companies' ledgers for reciprocal UDFs not yet tracked locally. */
export function discoverIntercompanyLinks(
  companyA: string,
  companyB: string
): Promise<IntercompanyLink[]> {
  return invoke("discover_intercompany_links", { companyA, companyB });
}

// --- Push to Tally ---------------------------------------------------------

/** Whole-book push readiness up to an optional cutoff date (home/summary). */
export function pushSummary(cutoff?: string | null): Promise<PushSummary> {
  return invoke("push_summary", { cutoff: cutoff ?? null });
}

/**
 * Create vouchers in Tally for every ready entry on/before `cutoff`,
 * chronologically. Resumable: each created voucher is acknowledged in the DB
 * immediately, so a re-run skips what was already pushed.
 */
export function pushVouchers(cutoff: string): Promise<VoucherResult[]> {
  return invoke("push_vouchers", { cutoff });
}

// --- Push Trades to Tally --------------------------------------------------

/**
 * Per-company trade-push overview: projected stock holdings (Stock Summary
 * tab) and voucher previews (Voucher Preview tab). Batch holdings are fetched
 * live from Tally each call and never persisted.
 */
export function tradePushOverview(): Promise<TradePushSummary> {
  return invoke("trade_push_overview", {});
}

/**
 * Create the ready trade-group vouchers for one company in Tally,
 * chronologically. Resumable: each created voucher is acknowledged in the DB
 * immediately, so a re-run skips what was already pushed.
 */
export function pushTradeVouchers(company: string): Promise<TradeVoucherResult[]> {
  return invoke("push_trade_vouchers", { company });
}
