// Typed wrappers around Tauri's invoke(). All backend access goes through
// this module so commands stay discoverable and consistently typed.
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { rememberCompanies } from "./companies";
import type {
  TestWriteCompanies,
  TelemetryStatus,
  SourcesStatus,
  SourcesSync,
  SourcesQueueItem,
  SourcesContractItem,
  TradeTool,
  TradeToolCheck,
  StatementAccountGuess,
  BankBulkAction,
  BankBulkResult,
  BankNarrationPreview,
  NarrationSegment,
  UndoResult,
  SlotNeighbours,
  AuthStatus,
  BackupResult,
  RestoreResult,
  BankEntryReview,
  SplitLineInput,
  BankEntryType,
  BankReviewPage,
  BankTypeOptions,
  SeedImportReport,
  SeedInfo,
  CreateIpoArgs,
  CreateGiftArgs,
  CreateOffMarketArgs,
  OffMarketRow,
  OffMarketSuggestions,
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
  OpeningAnchorPoint,
  SetupResult,
  CompanyChoices,
  CompanyList,
  TallyStatus,
  TallyCompany,
  ConfirmExpenseArgs,
  ConfirmImportArgs,
  EntryDetail,
  EntryFilterContext,
  EntryQuery,
  ExpenseApplyResult,
  ExpenseImportOverrides,
  ExpenseImportPreview,
  ImportPreview,
  PassbookOpening,
  PassbookRow,
  SplitwiseAnalysis,
  SplitwiseFileInfo,
  SplitwiseShareOverride,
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
  StatementSummary,
  MobileTxnRow,
  LedgerList,
  PushSummary,
  TallyConnection,
  TradePushSummary,
  HoldingOverride,
  HoldingsUploadResult,
  InstrumentClass,
  TradeVoucherResult,
  VoucherResult,
  EntryRef,
  MobileDevice,
  MobileMatchItem,
  MobilePairStart,
  MobilePairStatus,
  MobileSyncStatus,
  MobileUnboundAccount,
  TrialBalanceReport,
  LedgerVoucherReport,
  UnpushedSpan,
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

// --- Data: backup / restore / delete all ------------------------------------

/** Write a backup (encrypted database + key vault) to `path`. Needs unlocked. */
export function exportBackup(path: string): Promise<BackupResult> {
  return invoke("export_backup", { path });
}

/**
 * Recover data from a backup file with its recovery code. Works before setup
 * and while locked; `replaceExisting` is required when this computer already
 * has data (it is moved aside, not deleted).
 */
export function restoreBackup(args: {
  path: string;
  recoveryCode: string;
  replaceExisting: boolean;
}): Promise<RestoreResult> {
  return invoke("restore_backup", { args });
}

/** Permanently delete all data on this computer. `confirmation` must be "DELETE ALL DATA". */
export function deleteAllData(confirmation: string): Promise<AuthStatus> {
  return invoke("delete_all_data", { args: { confirmation } });
}

// --- Tally masters (cached; GUID-keyed) ------------------------------------

/** Companies (GUID + current name). Every `company` argument below is a GUID. */
export async function fetchCompanies(refresh = false): Promise<CompanyList> {
  const list = await invoke<CompanyList>("fetch_companies", { refresh });
  rememberCompanies(list.companies);
  return list;
}

/** Check Tally is running (`launch` starts it if not; may take ~60s). */
export async function tallyStatus(launch: boolean): Promise<TallyStatus> {
  const st = await invoke<TallyStatus>("tally_status", { launch });
  rememberCompanies([...st.openCompanies, ...st.missing]);
  return st;
}

/** Companies open in Tally now + the current Bridge set (may launch Tally). */
export async function companyChoices(): Promise<CompanyChoices> {
  const c = await invoke<CompanyChoices>("company_choices", {});
  rememberCompanies([...c.open, ...c.bridge]);
  return c;
}

/** REPLACE the whole Bridge company set. */
export async function setBridgeCompanies(companies: TallyCompany[]): Promise<CompanyList> {
  const list = await invoke<CompanyList>("set_bridge_companies", { companies });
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

/** Import statement's queue of mailed statements (from Sources). */
export function sourcesStatementQueue(): Promise<SourcesQueueItem[]> {
  return invoke("sources_statement_queue");
}

/** Suggest the company · bank ledger of one account of a mailed statement. */
export function suggestSourcesAccount(id: string, part: number): Promise<StatementAccountGuess> {
  return invoke("suggest_sources_account", { id, part });
}

/** The reconciled preview of one account of a mailed statement. */
export function previewSourcesStatement(
  id: string,
  part: number,
  company: string,
  bankLedgerGuid: string
): Promise<ImportPreview> {
  return invoke("preview_sources_statement", { id, part, company, bankLedgerGuid });
}

/** Take a mailed file off its queue (a reason is required). */
export function sourcesDismiss(id: string, comment: string): Promise<void> {
  return invoke("sources_dismiss", { id, comment });
}

export function confirmImport(args: ConfirmImportArgs): Promise<ImportSaveResult> {
  return invoke("confirm_import", { args });
}

/** Bank › Passbook entry: the balance a passbook starting on `firstDate` should open at. */
export function passbookOpening(
  company: string,
  bankLedgerGuid: string,
  firstDate: string | null
): Promise<PassbookOpening> {
  return invoke("passbook_opening", { company, bankLedgerGuid, firstDate });
}

/** Bank › Passbook entry: preview typed rows exactly like a statement file
 *  (save with `confirmImport`). */
export function previewPassbook(
  company: string,
  bankLedgerGuid: string,
  label: string | null,
  opening: number | null,
  rows: PassbookRow[]
): Promise<ImportPreview> {
  return invoke("preview_passbook", { company, bankLedgerGuid, label, opening, rows });
}

/** Bank › Splitwise import: read an export's members and span. */
export function readSplitwise(path: string): Promise<SplitwiseFileInfo> {
  return invoke("read_splitwise", { path });
}

/** The member whose name matches the company's, if exactly one does. */
export function guessSplitwiseMember(members: string[], companyName: string): Promise<string | null> {
  return invoke("guess_splitwise_member", { members, companyName });
}

/** Every row of the export from `member`'s side (share, booked or why not). */
export function analyseSplitwise(
  path: string,
  member: string,
  startDate: string | null,
  overrides: SplitwiseShareOverride[]
): Promise<SplitwiseAnalysis> {
  return invoke("analyse_splitwise", { path, member, startDate, overrides });
}

/** Preview your shares as a statement of the Splitwise ledger (save with `confirmImport`). */
export function previewSplitwise(
  path: string,
  company: string,
  ledgerGuid: string,
  member: string,
  startDate: string | null,
  overrides: SplitwiseShareOverride[]
): Promise<ImportPreview> {
  return invoke("preview_splitwise", { path, company, ledgerGuid, member, startDate, overrides });
}

/**
 * Re-evaluate the expected opening from Tally, anchored at `anchor` (the first
 * kept row's date + the skipped rows on that day ahead of it). `refreshLedgers`
 * (default true) also re-reads the account's current balance.
 */
export function reevaluateBalance(
  company: string,
  bankLedgerGuid: string,
  anchor: OpeningAnchorPoint,
  refreshLedgers = true
): Promise<BalanceReeval> {
  return invoke("reevaluate_balance", {
    company,
    bankLedgerGuid,
    fromDate: anchor.fromDate,
    leadingDuplicateNet: anchor.leadingDuplicateNet,
    refreshLedgers,
  });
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
export function importTradeFiles(paths: string[], sourcesIds: string[] = []): Promise<TradeImportPreview> {
  return invoke("import_trade_files", { paths, sourcesIds });
}

/** Import trades' queue of mailed contract notes; one leaves it once imported. */
export function sourcesContractQueue(): Promise<SourcesContractItem[]> {
  return invoke("sources_contract_queue");
}

/** The resolved command line of a contract-note tool as typed (unsaved);
 *  with `run`, also test it with `--version`. */
export function checkTradeTool(tool: TradeTool, command: string, args: string | null, run: boolean): Promise<TradeToolCheck> {
  return invoke("check_trade_tool", { tool, command, args, run });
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

export function getEntry(entryId: number): Promise<LedgerEntryRow | null> {
  return invoke("get_entry", { entryId });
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
export function telemetryStatus(): Promise<TelemetryStatus> {
  return invoke("telemetry_status");
}

export function setTelemetryEnabled(enabled: boolean): Promise<TelemetryStatus> {
  return invoke("set_telemetry_enabled", { enabled });
}

export function sourcesStatus(): Promise<SourcesStatus> {
  return invoke("sources_status");
}

/** Pairs with the text `moneyctl pair-bridge` printed. */
export function sourcesPair(text: string, label: string): Promise<SourcesStatus> {
  return invoke("sources_pair", { text, label });
}

/** `forgetAnyway`: forget the link here even when Sources can't be reached. */
export function sourcesUnpair(forgetAnyway: boolean): Promise<SourcesStatus> {
  return invoke("sources_unpair", { forgetAnyway });
}

/** Collects the files new or changed since the last time. */
export function sourcesSync(): Promise<SourcesSync> {
  return invoke("sources_sync");
}

export function getSetting(key: string): Promise<string | null> {
  return invoke("get_setting", { key });
}

/** Write a UI setting. */
export function setSetting(key: string, value: string): Promise<void> {
  return invoke("set_setting", { key, value });
}

export function deleteEntry(entryId: number, comment: string): Promise<void> {
  return invoke("delete_entry", { entryId, comment });
}

/** Void a whole imported statement; returns how many entries were voided. */
/** Every imported statement, newest period first (Bank › Statements). */
export function listStatements(): Promise<StatementSummary[]> {
  return invoke("list_statements");
}

export function voidStatement(statementId: number, comment: string): Promise<number> {
  return invoke("void_statement", { statementId, comment });
}

/** Confirm a gap between an account's statements had no transactions. */
export function confirmStatementGap(bankLedgerGuid: string, after: string, before: string, comment: string): Promise<number> {
  return invoke("confirm_statement_gap", { bankLedgerGuid, after, before, comment });
}

/** Undo a gap confirmation: the span is a gap again. */
export function unconfirmStatementGap(id: number): Promise<void> {
  return invoke("unconfirm_statement_gap", { id });
}

// --- Transaction-type conversion (Day Book) --------------------------------

// --- Bulk actions (Day Book multi-select) ----------------------------------

export function restoreEntry(entryId: number): Promise<void> {
  return invoke("restore_entry", { entryId });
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

/** Re-read the bank balances from Tally for the push screen's balance check;
 *  returns a warning per company Tally couldn't answer for. */
export function refreshPushBalances(): Promise<string[]> {
  return invoke("refresh_push_balances");
}

/**
 * Create vouchers in Tally for every ready entry on/before `cutoff`,
 * chronologically. Resumable: each created voucher is acknowledged in the DB
 * immediately, so a re-run skips what was already pushed.
 */
/** Push every ready entry up to `cutoff` — for one company (GUID), or all. */
/** `acceptUncovered`: ledger GUIDs whose statements don't cover the cutoff
 *  that the user agreed to push anyway (the month-close check). */
export function pushVouchers(cutoff: string, company?: string, acceptUncovered: string[] = []): Promise<VoucherResult[]> {
  return invoke("push_vouchers", { cutoff, company: company ?? null, acceptUncovered });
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

/** Booked off-market trades and gifts (Corporate Actions → Off-market & gifts), newest first. */
export function listOffMarketEntries(): Promise<OffMarketRow[]> {
  return invoke("list_offmarket_entries");
}

/** Ledger suggestions for the off-market / gift form of a company (GUID). */
export function offMarketSuggestions(company: string): Promise<OffMarketSuggestions> {
  return invoke("offmarket_suggestions", { company });
}

/** Book an off-market trade (a trade group pushed like a contract note); returns its group id. */
export function createOffMarketTrade(args: CreateOffMarketArgs): Promise<number> {
  return invoke("create_offmarket_trade", { args });
}

/** Book a gift of shares given or received; returns its group id. */
export function createGift(args: CreateGiftArgs): Promise<number> {
  return invoke("create_gift", { args });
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
/** What a bulk Set narration with `segments` would write on each entry. */
export function bankNarrationPreview(
  entryIds: number[],
  segments: NarrationSegment[],
  blankMissing: boolean
): Promise<BankNarrationPreview> {
  return invoke("bank_narration_preview", { entryIds, segments, blankMissing });
}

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

/** Link two existing entries the importer didn't pair as one transfer: a
 *  contra in one company, a fund transfer across companies (`pairGuid` = our
 *  half of the intercompany link, needed only when several join them). They
 *  must be perfect opposites; either may be normal or waiting. */
export function linkBankEntries(entryId: number, otherId: number, pairGuid: string | null): Promise<BankEntryReview> {
  return invoke("link_bank_entries", { entryId, otherId, pairGuid });
}

/** Split an entry across several ledgers (replaces any earlier split; saving
 *  reviews the lines). */
export function setBankEntrySplit(entryId: number, lines: SplitLineInput[]): Promise<BankEntryReview> {
  return invoke("set_bank_entry_split", { entryId, lines });
}

/** Undo a split: a normal entry to classify again. */
export function clearBankEntrySplit(entryId: number): Promise<BankEntryReview> {
  return invoke("clear_bank_entry_split", { entryId });
}

/** Ctrl+Z on the Daybook: revert the latest action (null = nothing to undo). */
export function undoBankAction(): Promise<UndoResult | null> {
  return invoke("undo_bank_action");
}

/** What Ctrl+Z would undo on the Daybook now, if anything. */
export function bankUndoLabel(): Promise<string | null> {
  return invoke("bank_undo_label");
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

// --- Mobile sync (Devices) ---------------------------------------------------

export function mobileDevices(): Promise<MobileDevice[]> {
  return invoke("mobile_devices");
}

/** Start pairing a phone: creates a 5-minute token and its QR. `company` is a GUID. */
export function mobilePairStart(company: string, label: string | null): Promise<MobilePairStart> {
  return invoke("mobile_pair_start", { company, label });
}

export function mobilePairStatus(pairingId: string): Promise<MobilePairStatus> {
  return invoke("mobile_pair_status", { pairingId });
}

export function mobileRevokeDevice(id: string, comment: string): Promise<void> {
  return invoke("mobile_revoke_device", { id, comment });
}

export function mobileSyncStatus(): Promise<MobileSyncStatus> {
  return invoke("mobile_sync_status");
}

export function mobileUnboundAccounts(): Promise<MobileUnboundAccount[]> {
  return invoke("mobile_unbound_accounts");
}

/** Bind a work-list account (company GUID · institution · kind · tail) to a ledger GUID. */
export function mobileBindAccount(
  company: string,
  institution: string,
  kind: string,
  tail: string,
  ledgerGuid: string
): Promise<void> {
  return invoke("mobile_bind_account", { company, institution, kind, tail, ledgerGuid });
}

/** Tied matches and unmatched / foreign-currency phone transactions. */
export function mobileMatchWorkList(): Promise<MobileMatchItem[]> {
  return invoke("mobile_match_work_list");
}

/** Every phone transaction, newest first (at most 2,000). */
export function mobileTxnList(): Promise<MobileTxnRow[]> {
  return invoke("mobile_txn_list");
}

/** Free statement entries a transaction can be linked to by hand (its account, ±7 days). */
export function mobileTxnCandidates(uuid: string): Promise<EntryRef[]> {
  return invoke("mobile_txn_candidates", { uuid });
}

export function mobileLinkManual(uuid: string, entryId: number): Promise<void> {
  return invoke("mobile_link_manual", { uuid, entryId });
}

/** Dismiss from the work list (status ignored, reason dismissed); a comment is required. */
export function mobileDismissTxn(uuid: string, comment: string): Promise<void> {
  return invoke("mobile_dismiss_txn", { uuid, comment });
}

// --- Reports (read-only) -----------------------------------------------------

/** Trial Balance data of one company and period (Tally + unpushed entries). */
export function reportTrialBalance(company: string, from: string, to: string): Promise<TrialBalanceReport> {
  return invoke("report_trial_balance", { args: { company, from, to } });
}

/** One ledger's lines in a period: Tally's vouchers and the unpushed entries. */
export function reportLedgerVouchers(company: string, ledgerGuid: string, from: string, to: string): Promise<LedgerVoucherReport> {
  return invoke("report_ledger_vouchers", { company, ledgerGuid, from, to });
}

/** First and last date of a company's unpushed entries. */
export function reportUnpushedSpan(company: string): Promise<UnpushedSpan> {
  return invoke("report_unpushed_span", { company });
}

/** Write an exported report (.csv only). */
export function saveReportCsv(path: string, contents: string): Promise<void> {
  return invoke("save_report_csv", { path, contents });
}

/** Test build only: the companies it may write to in Tally. */
export function testWriteCompanies(): Promise<TestWriteCompanies> {
  return invoke("test_write_companies");
}

export function setTestWriteCompanies(companies: string[]): Promise<TestWriteCompanies> {
  return invoke("set_test_write_companies", { companies });
}
