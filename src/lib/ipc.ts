// Typed wrappers around Tauri's invoke(). All backend access goes through
// this module so commands stay discoverable and consistently typed.
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { rememberCompanies } from "./companies";
import type {
  StatementAccountGuess,
  BankBulkAction,
  BankBulkResult,
  SlotNeighbours,
  AuthStatus,
  BankEntryReview,
  BankEntryType,
  BankReviewPage,
  BankTypeOptions,
  SeedImportReport,
  SeedInfo,
  CreateIpoArgs,
  IpoAllotmentRow,
  IpoCreateResult,
  IpoDraft,
  ListedSecurity,
  GroupRolesView,
  StockItemDraft,
  TallyMasterRef,
  CaActionInputs,
  CaActionRow,
  CaFetchProgress,
  CaFetchResult,
  CaHoldingInputs,
  CaKind,
  CaOverview,
  CaStockMapping,
  BalanceReeval,
  SetupResult,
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
  DeductibleDefault,
  RoutineLedger,
  SlotDecision,
  TradeAdvancedEdit,
  TradeClassifyResult,
  TradeGroupRow,
  TradeReviewItem,
  TradeReviewItems,
  TradeSourceInfo,
  TradeImportPreview,
  TradeImportProgress,
  TradeImportSaveResult,
  IntercompanyBalanceReport,
  IntercompanyLink,
  IntercompanyLinkInput,
  IntercompanyScan,
  LedgerEntryRow,
  LedgerList,
  PushSummary,
  StatementSummary,
  TallyConnection,
  TradePushSummary,
  HoldingOverride,
  HoldingsUploadResult,
  InstrumentClass,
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

/** Companies (GUID + current name). Every `company` argument below is a GUID. */
export async function fetchCompanies(refresh = false): Promise<CompanyList> {
  const list = await invoke<CompanyList>("fetch_companies", { refresh });
  rememberCompanies(list.companies);
  return list;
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

/** Settings → Tally groups: the roles, their groups and every known group
 *  (`refresh` re-reads every company's groups from Tally first). */
export function getGroupRoles(refresh = false): Promise<GroupRolesView> {
  return invoke("get_group_roles", { refresh });
}

/** Save the role → Tally group names map (empty list = unset) and re-derive
 *  every cached master's roles. */
export function setGroupRoles(roles: Record<string, string[]>): Promise<GroupRolesView> {
  return invoke("set_group_roles", { roles });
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

/** Suggest the company · bank ledger a statement file belongs to. */
export function suggestStatementAccount(path: string): Promise<StatementAccountGuess> {
  return invoke("suggest_statement_account", { path });
}

export function confirmImport(args: ConfirmImportArgs): Promise<ImportSaveResult> {
  return invoke("confirm_import", { args });
}

/**
 * Re-evaluate the expected opening from Tally. `fromDate` = the statement's
 * first transaction date; `leadingDuplicateNet` = net of its leading rows that
 * are already imported (paise, statement sign).
 */
export function reevaluateBalance(
  company: string,
  bankLedgerGuid: string,
  fromDate: string | null,
  leadingDuplicateNet: number
): Promise<BalanceReeval> {
  return invoke("reevaluate_balance", { company, bankLedgerGuid, fromDate, leadingDuplicateNet });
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

// --- Trade import (broker contract notes) -----------------------------------

/** Event name of {@link TradeImportProgress} updates during {@link importTradeFiles}. */
export const TRADE_IMPORT_PROGRESS_EVENT = "trade-import-progress";

/**
 * Parse the selected contract notes, reconcile them (sending failures to the
 * Claude Code fallback) and flag duplicates. Nothing is persisted; the parsed
 * files stay server-side until {@link confirmTradeImport}.
 */
export function importTradeFiles(paths: string[]): Promise<TradeImportPreview> {
  return invoke("import_trade_files", { paths });
}

/** Subscribe to parse progress; resolves to the unsubscribe function. */
export function onTradeImportProgress(cb: (p: TradeImportProgress) => void): Promise<UnlistenFn> {
  return listen<TradeImportProgress>(TRADE_IMPORT_PROGRESS_EVENT, (e) => cb(e.payload));
}

/** Import previewed files by hash (+ an overwrite reason for a duplicate). */
export function confirmTradeImport(
  args: ConfirmTradeImportArgs
): Promise<TradeImportSaveResult> {
  return invoke("confirm_trade_import", { args });
}

/** Stored trade groups for the review screen, newest first. */
export function listTradeGroups(includeDeleted = false): Promise<TradeGroupRow[]> {
  return invoke("list_trade_groups", { includeDeleted });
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
export async function entryFilterContext(): Promise<EntryFilterContext> {
  const ctx = await invoke<EntryFilterContext>("entry_filter_context", {});
  rememberCompanies(ctx.companies);
  return ctx;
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

/** Void a whole imported statement; returns how many entries were voided. */
export function voidStatement(statementId: number, comment: string): Promise<number> {
  return invoke("void_statement", { statementId, comment });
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

// --- Intercompany account linking -------------------------------------------

export function listIntercompanyLinks(): Promise<IntercompanyLink[]> {
  return invoke("list_intercompany_links");
}

export function saveIntercompanyLink(input: IntercompanyLinkInput): Promise<IntercompanyLink> {
  return invoke("save_intercompany_link", { input });
}

/** Name an add-on card link's add-on (child) side and its parent card ledger
 *  (written to the child ledger's PARENTCARDLEDGER UDF); nulls clear it. */
export function setAddonParentCard(
  linkId: number,
  childCompany: string | null,
  parentCardGuid: string | null
): Promise<IntercompanyLink> {
  return invoke("set_addon_parent_card", { linkId, childCompany, parentCardGuid });
}

export function deleteIntercompanyLink(id: number): Promise<void> {
  return invoke("delete_intercompany_link", { id });
}

/** Scan every company combination for reciprocal UDFs not yet tracked locally. */
export function scanIntercompanyLinks(): Promise<IntercompanyScan> {
  return invoke("scan_intercompany_links");
}

/** Compare both sides of every link live in Tally; the report is stored. */
export function checkIntercompanyBalances(): Promise<IntercompanyBalanceReport> {
  return invoke("check_intercompany_balances");
}

/** The last stored balance report, if a check has ever run. */
export function lastIntercompanyBalanceCheck(): Promise<IntercompanyBalanceReport | null> {
  return invoke("last_intercompany_balance_check");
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
/** Push every ready entry up to `cutoff` — for one company (GUID), or all. */
export function pushVouchers(cutoff: string, company?: string): Promise<VoucherResult[]> {
  return invoke("push_vouchers", { cutoff, company: company ?? null });
}

// --- Push Trades to Tally --------------------------------------------------

/**
 * Per-company trade-push overview: projected stock holdings (Stock Summary
 * tab) and voucher previews (Voucher Preview tab). Batch holdings are fetched
 * live from Tally each call and never persisted.
 */
export function tradePushOverview(overrides: HoldingOverride[] = []): Promise<TradePushSummary> {
  return invoke("trade_push_overview", { overrides });
}

/**
 * Create the ready trade-group vouchers for one company in Tally,
 * chronologically. Resumable: each created voucher is acknowledged in the DB
 * immediately, so a re-run skips what was already pushed.
 */
export function pushTradeVouchers(
  company: string,
  overrides: HoldingOverride[] = [],
): Promise<TradeVoucherResult[]> {
  return invoke("push_trade_vouchers", { company, overrides });
}

/**
 * Upload holdings reports (several files at once; a file may cover several
 * investors — its sections are matched to godowns automatically). The as-of
 * date is read from the file, else assumed today. Per-file outcomes.
 */
export function uploadTradeHoldingsReports(paths: string[]): Promise<HoldingsUploadResult[]> {
  return invoke("upload_trade_holdings_reports", { paths });
}

/** Assign a report section to a company's godown, ignore it, or (neither)
 *  return it to the automatic match. */
export function assignTradeHoldingsSection(args: {
  id: number;
  section: number;
  company?: string | null;
  godownGuid?: string | null;
  ignored?: boolean;
}): Promise<void> {
  return invoke("assign_trade_holdings_section", {
    id: args.id,
    section: args.section,
    company: args.company ?? null,
    godownGuid: args.godownGuid ?? null,
    ignored: args.ignored ?? false,
  });
}

/** Change a holdings report's quantity column / as-of date, or map one row
 *  to a stock item (`stockItemGuid: null` clears the row's mapping). */
export function updateTradeHoldingsReport(args: {
  id: number;
  qtyColumn?: number;
  asOf?: string;
  mapRow?: number;
  stockItemGuid?: string | null;
}): Promise<void> {
  return invoke("update_trade_holdings_report", {
    id: args.id,
    qtyColumn: args.qtyColumn ?? null,
    asOf: args.asOf ?? null,
    mapRow: args.mapRow ?? null,
    stockItemGuid: args.stockItemGuid ?? null,
  });
}

/** Retire a holdings report. */
export function removeTradeHoldingsReport(id: number): Promise<void> {
  return invoke("remove_trade_holdings_report", { id });
}

/** Set (or clear with null) a stock item's instrument class — its
 *  capital-gains holding-period rule. */
export function setTradeInstrumentClass(stockItemGuid: string, cls: InstrumentClass | null): Promise<void> {
  return invoke("set_trade_instrument_class", { stockItemGuid, class: cls });
}

// --- Auto-classify (assignment learner) --------------------------------------

/**
 * Run the classifier over stored trade groups (all active, unpushed ones when
 * `groupIds` is omitted). Without `rerun` only never-classified groups are
 * processed; with it every non-reviewed slot is re-decided.
 */
export function classifyTradeGroups(
  groupIds: number[] | null,
  rerun = false
): Promise<TradeClassifyResult> {
  return invoke("classify_trade_groups", { groupIds, rerun });
}

/** Assignment slots + verdicts per group for the auto-classify screen. */
export function tradeReviewItems(groupIds: number[] | null = null): Promise<TradeReviewItems> {
  return invoke("trade_review_items", { groupIds });
}

/** Apply review decisions to a group and teach the learner from them. */
export function recordTradeDecisions(
  groupId: number,
  decisions: SlotDecision[]
): Promise<TradeReviewItem> {
  return invoke("record_trade_decisions", { groupId, decisions });
}

/** Advanced edit of a group's values and lines (after a critical warning). */
export function saveTradeAdvancedEdit(edit: TradeAdvancedEdit): Promise<TradeGroupRow> {
  return invoke("save_trade_advanced_edit", { edit });
}

/** Whether the original document behind a group was kept. */
export function tradeSourceInfo(groupId: number): Promise<TradeSourceInfo> {
  return invoke("trade_source_info", { groupId });
}

/** The original document's raw bytes. */
export function tradeSource(groupId: number): Promise<ArrayBuffer> {
  return invoke("trade_source", { groupId });
}

/** Attach the (byte-identical) original file to an older import. */
export function attachTradeSource(groupId: number, path: string): Promise<TradeSourceInfo> {
  return invoke("attach_trade_source", { groupId, path });
}

/** Remove the reviewed mark from slots (all reviewed when `slots` is empty);
 *  reverses what those decisions taught and re-classifies them. */
export function unreviewTradeSlots(groupId: number, slots: string[]): Promise<TradeReviewItem> {
  return invoke("unreview_trade_slots", { groupId, slots });
}

/** A company's default ledgers (Shares / ETF / STCG / LTCG / capitalisation / dividend). */
export function tradeRoutineLedgers(company: string): Promise<RoutineLedger[]> {
  return invoke("trade_routine_ledgers", { company });
}

/** Set or clear (`ledgerId` null) a default ledger; applies to the company's
 *  unpushed groups. Returns the number of groups re-evaluated. */
export function setTradeRoutineLedger(
  company: string,
  field: string,
  ledgerId: string | null,
  ledgerName: string | null
): Promise<number> {
  return invoke("set_trade_routine_ledger", { company, field, ledgerId, ledgerName });
}

/** Set a group's narration; null/blank restores the auto-filled one. */
export function setTradeNarration(groupId: number, narration: string | null): Promise<TradeGroupRow> {
  return invoke("set_trade_narration", { groupId, narration });
}

/** Set one charge's deductible-from-capital-gains flag explicitly. */
export function setTradeChargeDeductible(
  groupId: number,
  chargeId: number,
  deductible: boolean
): Promise<TradeGroupRow> {
  return invoke("set_trade_charge_deductible", { groupId, chargeId, deductible });
}

/** Per-kind deductible defaults (global). */
export function tradeDeductibleDefaults(): Promise<DeductibleDefault[]> {
  return invoke("trade_deductible_defaults", {});
}

/** Set (or reset with null) a kind's deductible default; returns charges changed. */
export function setTradeDeductibleDefault(kind: string, deductible: boolean | null): Promise<number> {
  return invoke("set_trade_deductible_default", { kind, deductible });
}

// --- Corporate actions (BharatStock API) -------------------------------------

export const CA_FETCH_PROGRESS_EVENT = "ca-fetch-progress";

/** Fetch the corporate actions of every security held since the last fetch. */
export function fetchCorporateActions(): Promise<CaFetchResult> {
  return invoke("fetch_corporate_actions");
}

export function onCaFetchProgress(cb: (p: CaFetchProgress) => void): Promise<UnlistenFn> {
  return listen<CaFetchProgress>(CA_FETCH_PROGRESS_EVENT, (e) => cb(e.payload));
}

export function caOverview(): Promise<CaOverview> {
  return invoke("ca_overview");
}

export function addCaApiKey(key: string): Promise<CaOverview> {
  return invoke("add_ca_api_key", { key });
}

export function removeCaApiKey(id: string): Promise<CaOverview> {
  return invoke("remove_ca_api_key", { id });
}

/** The date the very first fetch looks back to (ISO). */
export function setCaInitialFrom(date: string): Promise<CaOverview> {
  return invoke("set_ca_initial_from", { date });
}

export function caStockMappings(): Promise<CaStockMapping[]> {
  return invoke("ca_stock_mappings");
}

export function confirmCaStock(security: string, confirmed: boolean): Promise<void> {
  return invoke("confirm_ca_stock", { security, confirmed });
}

/** Refetch one security (or, with null, everything) from `from` on the next fetch. */
export function refetchCaStock(security: string | null, from: string): Promise<void> {
  return invoke("refetch_ca_stock", { security, from });
}

/** Set a stock item's NSE / BSE tickers (saved to Tally's custom fields). */
/** Write a stock item's tickers to Tally (company + stock item by GUID). */
export function setCaStockTickers(
  company: string,
  stockItemGuid: string,
  nse: string | null,
  bse: string | null
): Promise<CaStockMapping[]> {
  return invoke("set_ca_stock_tickers", { company, stockItemGuid, nse, bse });
}

export function listCorporateActions(): Promise<CaActionRow[]> {
  return invoke("list_corporate_actions");
}

export function setCaAction(id: number, kind: CaKind, inputs: CaActionInputs): Promise<CaActionRow> {
  return invoke("set_ca_action", { id, kind, inputs });
}

export function setCaHolding(
  holdingId: number,
  participated: boolean | null,
  inputs: CaHoldingInputs
): Promise<CaActionRow> {
  return invoke("set_ca_holding", { holdingId, participated, inputs });
}

export function ignoreCorporateAction(id: number, comment: string): Promise<CaActionRow> {
  return invoke("ignore_corporate_action", { id, comment });
}

export function unignoreCorporateAction(id: number): Promise<CaActionRow> {
  return invoke("unignore_corporate_action", { id });
}

/** Create (or re-create) the action's voucher groups. */
export function createCaVouchers(id: number): Promise<CaActionRow> {
  return invoke("create_ca_vouchers", { id });
}

// --- IPO allotments --------------------------------------------------------------

/** Securities in NSE's / BSE's lists matching a ticker, scrip code, ISIN or name. */
export function searchIpoSecurities(query: string, limit = 20): Promise<ListedSecurity[]> {
  return invoke("search_ipo_securities", { query, limit });
}

/** The IPO form's context for a chosen security and the companies allotted. */
export function ipoDraft(security: ListedSecurity, companies: string[]): Promise<IpoDraft> {
  return invoke("ipo_draft", { security, companies });
}

export function listIpoAllotments(): Promise<IpoAllotmentRow[]> {
  return invoke("list_ipo_allotments");
}

/** Book an IPO (creating the stock item in every company that lacks it). */
export function createIpo(args: CreateIpoArgs): Promise<IpoCreateResult> {
  return invoke("create_ipo", { args });
}

// --- Stock item creation -------------------------------------------------------

/** Prefill a new stock item from what is known about the security. */
export function stockItemDraft(args: {
  company: string;
  isinHint?: string | null;
  symbol?: string | null;
  securityName?: string | null;
  typed?: string | null;
}): Promise<StockItemDraft> {
  return invoke("stock_item_draft", {
    company: args.company,
    isinHint: args.isinHint ?? null,
    symbol: args.symbol ?? null,
    securityName: args.securityName ?? null,
    typed: args.typed ?? null,
  });
}

/** Create a stock item in Tally (the existing items' shape + NSE/BSE tickers). */
export function createStockItem(
  company: string,
  name: string,
  group: string,
  nse: string | null,
  bse: string | null
): Promise<TallyMasterRef> {
  return invoke("create_stock_item", { company, name, group, nse, bse });
}

// --- Classify Bank ------------------------------------------------------------

/** Run the bank classifier (all never-classified entries when `entryIds` is null). */
export function classifyBankEntries(entryIds: number[] | null, rerun: boolean): Promise<TradeClassifyResult> {
  return invoke("classify_bank_entries", { entryIds, rerun });
}

/** A page of the Classify Bank list: the Day Book query + a review-status filter. */
export function bankReviewList(query: EntryQuery, statuses: string[], exclude: string[]): Promise<BankReviewPage> {
  return invoke("bank_review_list", { query, statuses, exclude });
}

/** Every entry id the Classify Bank filter matches ("select all N"). */
export function bankReviewIds(query: EntryQuery, statuses: string[], exclude: string[]): Promise<number[]> {
  return invoke("bank_review_ids", { query, statuses, exclude });
}

/** Apply one bulk review action to many entries (unfit ones are skipped). */
export function bulkBankReview(entryIds: number[], action: BankBulkAction): Promise<BankBulkResult> {
  return invoke("bulk_bank_review", { entryIds, action });
}

/** The remembered decisions nearest to an entry, per slot. */
export function bankSimilarDecisions(entryId: number): Promise<SlotNeighbours[]> {
  return invoke("bank_similar_decisions", { entryId });
}

export function bankEntryReview(entryId: number): Promise<BankEntryReview> {
  return invoke("bank_entry_review", { entryId });
}

/** Accept / choose values (keeping the type); teaches the learner. */
export function recordBankDecisions(entryId: number, decisions: SlotDecision[]): Promise<BankEntryReview> {
  return invoke("record_bank_decisions", { entryId, decisions });
}

/** The slots a type change would need, pre-decided (nothing is written). */
export function bankTypeOptions(
  entryId: number,
  targetType: BankEntryType,
  targetCompany: string | null,
  oppositeId: number | null
): Promise<BankTypeOptions> {
  return invoke("bank_type_options", { entryId, targetType, targetCompany, oppositeId });
}

/** Change the entry's type with the values it needs (reviewed by this action). */
export function convertBankEntry(
  entryId: number,
  targetType: BankEntryType,
  decisions: SlotDecision[],
  viaChip: boolean
): Promise<BankEntryReview> {
  return invoke("convert_bank_entry", { entryId, targetType, decisions, viaChip });
}

export function unreviewBankSlots(entryId: number, slots: string[]): Promise<BankEntryReview> {
  return invoke("unreview_bank_slots", { entryId, slots });
}

/** Import a seed of historical decisions (docs/daybook-seed.md). */
export function importDaybookSeed(path: string): Promise<SeedImportReport> {
  return invoke("import_daybook_seed", { path });
}

export function daybookSeeds(): Promise<SeedInfo[]> {
  return invoke("daybook_seeds");
}

export function removeDaybookSeed(origin: string | null): Promise<number> {
  return invoke("remove_daybook_seed", { origin });
}
