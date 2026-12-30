//! Tally Bridge — application entry point and module map.
//!
//! Layering (top depends on bottom, never the reverse):
//!
//!   commands/    Tauri IPC surface; thin: validate args, call modules below
//!   ------------------------------------------------------------------
//!   csv_import/  bank statement parsing
//!   trades/      broker contract-note / trade-report parsing + matching
//!   corporate_actions/  market-data corporate actions (BharatStock API) → trade groups
//!   learn/       human-in-the-loop kNN assignment learner (pure, reusable)
//!   vouchers/    voucher XML generation from classified transactions
//!   tally/       HTTP client + XML envelopes for Tally's local XML API
//!   auth/        passkey login and DB key derivation
//!   intercompany  linked-account discovery + balance agreement (pure)
//!   group_roles  which Tally groups play which role (bank, OD, cash, shares, ETF …)
//!   ------------------------------------------------------------------
//!   db/          encrypted SQLite (SQLCipher) connection + migrations
//!   models       serde domain types shared with the frontend
//!   error        single error type for all commands

mod auth;
mod backup;
mod build_channel;
mod commands;
mod corporate_actions;
mod csv_import;
mod daybook;
mod db;
mod error;
mod expense;
mod group_roles;
mod ingest;
mod intercompany;
mod learn;
mod models;
mod reports;
mod sources;
mod mobile;
mod state;
mod sync;
mod tally;
mod telemetry;
#[cfg(test)]
mod test_support;
mod trades;
mod vouchers;

pub use error::{Error, Result};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        // In-app updates (Settings › Updates; see `src/lib/updater.ts`).
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .manage(state::AppState::new())
        .setup(|app| {
            use tauri::Manager;
            // Test build or real app (own sync port, Tally write guard).
            build_channel::init(&app.config().identifier);
            // The test build writes nothing to Tally until its test companies
            // are read at unlock (fails closed).
            app.state::<state::AppState>()
                .tally
                .set_write_guard(commands::tally::startup_write_guard(build_channel::is_test()));
            // Usage statistics: a no-op until a PostHog key is configured.
            telemetry::init(&app.config().identifier, &app.package_info().version.to_string());
            telemetry::install_panic_hook();
            telemetry::start_sender();
            // Mobile sync listener: only when a sync identity already exists.
            if let Ok(dir) = app.path().app_data_dir() {
                let state = app.state::<state::AppState>();
                sync::start_if_enabled(&state.sync, &dir, &state.db);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::auth::auth_status,
            commands::telemetry::telemetry_status,
            commands::telemetry::set_telemetry_enabled,
            commands::sources::sources_status,
            commands::sources::sources_pair,
            commands::sources::sources_unpair,
            commands::sources::sources_sync,
            commands::import::sources_statement_queue,
            commands::import::suggest_sources_account,
            commands::import::preview_sources_statement,
            commands::import::sources_dismiss,
            commands::trades::sources_contract_queue,
            commands::auth::list_fido_devices,
            commands::auth::setup_database,
            commands::auth::unlock_database,
            commands::auth::lock_database,
            commands::auth::enroll_backup_key,
            commands::auth::remove_enrolled_key,
            commands::auth::export_backup,
            commands::auth::restore_backup,
            commands::auth::delete_all_data,
            commands::import::import_statement,
            commands::import::suggest_statement_account,
            commands::import::reevaluate_balance,
            commands::import::confirm_import,
            commands::passbook::passbook_opening,
            commands::passbook::preview_passbook,
            commands::splitwise::read_splitwise,
            commands::splitwise::guess_splitwise_member,
            commands::splitwise::analyse_splitwise,
            commands::splitwise::preview_splitwise,
            commands::expense::import_expense_report,
            commands::expense::confirm_expense_import,
            commands::transactions::get_entry,
            commands::transactions::entry_filter_context,
            commands::transactions::delete_entry,
            commands::transactions::void_statement,
            commands::transactions::list_statements,
            commands::transactions::confirm_statement_gap,
            commands::transactions::unconfirm_statement_gap,
            commands::transactions::restore_entry,
            commands::transactions::entry_detail,
            commands::transactions::narration_field_options,
            commands::transactions::get_setting,
            commands::transactions::set_setting,
            commands::mobile::mobile_devices,
            commands::mobile::mobile_pair_start,
            commands::mobile::mobile_pair_status,
            commands::mobile::mobile_revoke_device,
            commands::mobile::mobile_sync_status,
            commands::mobile::mobile_unbound_accounts,
            commands::mobile::mobile_bind_account,
            commands::mobile::mobile_match_work_list,
            commands::mobile::mobile_txn_list,
            commands::mobile::mobile_txn_candidates,
            commands::mobile::mobile_link_manual,
            commands::mobile::mobile_dismiss_txn,
            commands::intercompany::list_intercompany_links,
            commands::intercompany::save_intercompany_link,
            commands::intercompany::set_addon_parent_card,
            commands::intercompany::delete_intercompany_link,
            commands::intercompany::scan_intercompany_links,
            commands::intercompany::check_intercompany_balances,
            commands::intercompany::last_intercompany_balance_check,
            commands::trades::import_trade_files,
            commands::trades::check_trade_tool,
            commands::trades::confirm_trade_import,
            commands::trades::list_trade_groups,
            commands::trades::delete_trade_group,
            commands::trades::restore_trade_group,
            commands::bank_classify::classify_bank_entries,
            commands::bank_classify::bank_review_list,
            commands::bank_classify::bank_review_ids,
            commands::bank_classify::bulk_bank_review,
            commands::bank_classify::bank_narration_preview,
            commands::bank_classify::bank_similar_decisions,
            commands::bank_classify::bank_entry_review,
            commands::bank_classify::record_bank_decisions,
            commands::bank_classify::bank_type_options,
            commands::bank_classify::convert_bank_entry,
            commands::bank_classify::link_bank_entries,
            commands::bank_classify::set_bank_entry_split,
            commands::bank_classify::clear_bank_entry_split,
            commands::bank_classify::unreview_bank_slots,
            commands::bank_classify::undo_bank_action,
            commands::bank_classify::bank_undo_label,
            commands::bank_classify::import_daybook_seed,
            commands::bank_classify::daybook_seeds,
            commands::bank_classify::remove_daybook_seed,
            commands::trade_classify::classify_trade_groups,
            commands::trade_classify::trade_review_items,
            commands::trade_classify::record_trade_decisions,
            commands::trade_classify::unreview_trade_slots,
            commands::trade_classify::trade_routine_ledgers,
            commands::trade_classify::set_trade_routine_ledger,
            commands::trade_classify::set_trade_narration,
            commands::trade_classify::set_trade_charge_deductible,
            commands::trade_classify::trade_deductible_defaults,
            commands::trade_classify::set_trade_deductible_default,
            commands::trade_classify::save_trade_advanced_edit,
            commands::trade_classify::trade_source_info,
            commands::trade_classify::trade_source,
            commands::trade_classify::attach_trade_source,
            commands::tally::tally_ping,
            commands::tally::get_tally_connection,
            commands::tally::set_tally_connection,
            commands::tally::test_write_companies,
            commands::tally::set_test_write_companies,
            commands::tally::fetch_companies,
            commands::tally::tally_status,
            commands::tally::company_choices,
            commands::tally::set_bridge_companies,
            commands::tally::fetch_ledgers,
            commands::tally::fetch_stock_items,
            commands::tally::fetch_godowns,
            commands::group_roles::get_group_roles,
            commands::group_roles::set_group_roles,
            commands::reports::report_trial_balance,
            commands::reports::report_ledger_vouchers,
            commands::reports::report_unpushed_span,
            commands::reports::save_report_csv,
            commands::vouchers::push_summary,
            commands::vouchers::refresh_push_balances,
            commands::vouchers::push_vouchers,
            commands::trade_vouchers::trade_push_overview,
            commands::trade_vouchers::push_trade_vouchers,
            commands::trade_vouchers::upload_trade_holdings_reports,
            commands::trade_vouchers::assign_trade_holdings_section,
            commands::trade_vouchers::update_trade_holdings_report,
            commands::trade_vouchers::remove_trade_holdings_report,
            commands::trade_vouchers::set_trade_instrument_class,
            commands::corporate_actions::fetch_corporate_actions,
            commands::corporate_actions::ca_overview,
            commands::corporate_actions::add_ca_api_key,
            commands::corporate_actions::remove_ca_api_key,
            commands::corporate_actions::set_ca_initial_from,
            commands::corporate_actions::ca_stock_mappings,
            commands::corporate_actions::set_ca_stock_tickers,
            commands::stock_items::stock_item_draft,
            commands::stock_items::create_stock_item,
            commands::corporate_actions::confirm_ca_stock,
            commands::corporate_actions::refetch_ca_stock,
            commands::corporate_actions::list_corporate_actions,
            commands::corporate_actions::set_ca_action,
            commands::corporate_actions::set_ca_holding,
            commands::corporate_actions::ignore_corporate_action,
            commands::corporate_actions::unignore_corporate_action,
            commands::corporate_actions::create_ca_vouchers,
            commands::ipo::search_ipo_securities,
            commands::ipo::ipo_draft,
            commands::ipo::list_ipo_allotments,
            commands::ipo::create_ipo,
            commands::offmarket::list_offmarket_entries,
            commands::offmarket::offmarket_suggestions,
            commands::offmarket::create_offmarket_trade,
            commands::offmarket::create_gift,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
