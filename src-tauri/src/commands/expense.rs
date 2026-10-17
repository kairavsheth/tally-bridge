//! Expense-report import commands.
//!
//! `import_expense_report` parses the file, maps its columns to our targets
//! (auto, or from a user override), binds each home account to a Tally ledger
//! (auto-suggested, or from a user override), and matches every row against
//! already-imported statement entries — returning a preview. Nothing is
//! persisted until `confirm_expense_import`, which links and enriches the
//! matched statement entries (the expense facts under `metadata.expense`; no
//! narration or ledger here — that is Classify Bank's job). Unmatched rows
//! are reported but never persisted.
//!
//! An account bound to an **add-on card** ledger whose parent card is known
//! (Settings → Intercompany Accounts, the PARENTCARDLEDGER UDF) matches in
//! the parent card's ledger — the add-on holder's spends are billed on the
//! primary holder's statement, imported in the primary's company — checked
//! against each entry's card-holder column (`expense::matching::HolderCheck`).

use std::collections::HashMap;

use sha2::{Digest, Sha256};
use tauri::State;

use crate::error::{Error, Result};
use crate::expense::{self, columns::ExpenseColumns, matching};
use crate::models::{
    ConfirmExpenseArgs, ExpenseAccount, ExpenseApplyResult, ExpenseImportOverrides,
    ExpenseImportPreview, ExpenseRow, MetaField,
};
use crate::state::AppState;
use crate::{csv_import, db};

#[tauri::command]
pub async fn import_expense_report(
    state: State<'_, AppState>,
    path: String,
    company: String,
    overrides: Option<ExpenseImportOverrides>,
) -> Result<ExpenseImportPreview> {
    if company.trim().is_empty() {
        return Err(Error::InvalidInput("select a company before importing".into()));
    }
    let bytes = std::fs::read(&path)?;
    let text = crate::csv_import::read_text(std::path::Path::new(&path), &bytes)?;
    let file_hash = hex_sha256(&bytes);
    let file_name = std::path::Path::new(&path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());

    let lines: Vec<&str> = text.lines().collect();
    let tbl = csv_import::extract_table(&lines)?;
    let mut warnings = tbl.warnings.clone();

    let overrides = overrides.unwrap_or_default();
    let mut cols = match &overrides.mapping {
        Some(m) => ExpenseColumns::from_mapping(m),
        None => expense::columns::auto_map(&tbl.headers, &tbl.body),
    };
    // Infer the blank-indicator meaning from the data (a user override sets the
    // column but not this; auto-detection already did, but re-running is cheap).
    cols.infer_blank(&tbl.body);
    if !cols.is_complete() {
        warnings.push(
            "could not place date, account and amount columns — map them to enable matching".into(),
        );
    }

    let parsed = expense::build_rows(&tbl.headers, &tbl.body, &cols);
    let distinct = expense::distinct_accounts(&parsed);

    // Everything below needs the DB (ledger cache + existing entries).
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;
    // Candidate ledgers for binding a home account: bank / bank-OD groups, plus
    // **add-on cards** — an add-on card is its own account in an expense tracker
    // but sits in the Add-on Cards group in Tally, not a Bank group. (This wider
    // set is specific to the expense module; statement import is unaffected.)
    let (all_ledgers, _) = db::cache::read_ledgers(conn, &company, false)?;
    let ledgers: Vec<crate::models::TallyLedger> = all_ledgers
        .into_iter()
        .filter(|l| l.is_bank || l.link_group == Some(crate::models::LinkGroupKind::AddonCard))
        .collect();

    // Bind each distinct home account to a ledger: a user override wins,
    // otherwise auto-suggest by name (flagged `auto`), else leave unbound.
    let mut accounts: Vec<ExpenseAccount> = distinct
        .iter()
        .map(|name| {
            let row_count = parsed.iter().filter(|r| &r.account == name).count();
            if let Some(b) = overrides.account_bindings.iter().find(|b| &b.name == name) {
                // A skipped account carries no ledger regardless of what was sent.
                let ignored = b.ignored;
                ExpenseAccount {
                    name: name.clone(),
                    ledger_guid: if ignored { None } else { b.ledger_guid.clone() },
                    ledger_name: if ignored { None } else { b.ledger_name.clone() },
                    auto: false,
                    ignored,
                    row_count,
                    matched_count: 0,
                    matched_in: None,
                }
            } else if let Some(l) = expense::suggest_ledger(name, &ledgers) {
                ExpenseAccount {
                    name: name.clone(),
                    ledger_guid: Some(l.guid.clone()),
                    ledger_name: Some(l.name.clone()),
                    auto: true,
                    ignored: false,
                    row_count,
                    matched_count: 0,
                    matched_in: None,
                }
            } else {
                ExpenseAccount {
                    name: name.clone(),
                    ledger_guid: None,
                    ledger_name: None,
                    auto: false,
                    ignored: false,
                    row_count,
                    matched_count: 0,
                    matched_in: None,
                }
            }
        })
        .collect();
    let bind: HashMap<String, Option<String>> =
        accounts.iter().map(|a| (a.name.clone(), a.ledger_guid.clone())).collect();
    // Add-on card accounts match in their parent card's ledger.
    let report_company = db::cache::read_companies(conn)?
        .0
        .into_iter()
        .find(|c| c.guid == company)
        .map(|c| c.name)
        .unwrap_or_default();
    let mut route: HashMap<String, (String, matching::HolderCheck)> = HashMap::new();
    for a in accounts.iter_mut() {
        let Some(guid) = a.ledger_guid.clone() else { continue };
        let Some(l) = ledgers.iter().find(|l| l.guid == guid) else { continue };
        if l.link_group != Some(crate::models::LinkGroupKind::AddonCard) {
            continue;
        }
        let Some((parent, parent_company)) = db::intercompany::parent_card_of(conn, &guid)? else { continue };
        let parent_name = db::cache::ledger_name(conn, &parent)?.unwrap_or_else(|| parent.clone());
        let co_name = db::cache::read_companies(conn)?
            .0
            .into_iter()
            .find(|c| c.guid == parent_company)
            .map(|c| c.name)
            .unwrap_or_default();
        a.matched_in = Some(format!("{parent_name} · {co_name}"));
        let check = matching::HolderCheck {
            names: vec![report_company.clone(), l.name.clone()],
            card: l.bank_account_no.clone().filter(|n| n.chars().filter(|c| c.is_ascii_digit()).count() >= 4),
        };
        route.insert(a.name.clone(), (parent, check));
    }
    let ignored_names: std::collections::HashSet<String> =
        accounts.iter().filter(|a| a.ignored).map(|a| a.name.clone()).collect();

    // Build match inputs; only rows that are valid (date + amount) and bound to
    // a ledger can match, so invalid/unbound rows never consume a candidate.
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
    // The report's sign is only meaningful when it spells the direction out (a
    // debit/credit split, a Dr/Cr indicator, a Cr marker); an unsigned amount
    // column is read as an outflow by convention, which says nothing.
    let directed = (cols.debit.is_some() && cols.credit.is_some())
        || cols.drcr.is_some()
        || parsed.iter().any(|r| r.amount.is_some_and(|a| a > 0));
    let inputs: Vec<matching::RowInput> = parsed
        .iter()
        .map(|r| {
            let valid = r.txn_date.is_some() && r.amount.is_some();
            let routed = route.get(r.account.as_str());
            let guid = match routed {
                Some((parent, _)) => Some(parent.clone()),
                None => bind.get(r.account.as_str()).cloned().flatten(),
            };
            matching::RowInput {
                holder: routed.map(|(_, c)| c.clone()),
                ledger_guid: if valid { guid } else { None },
                date: r.txn_date.unwrap_or(epoch),
                amount_abs: r.amount.map(i64::abs).unwrap_or(0),
                deposit: if directed { r.amount.map(|a| a > 0) } else { None },
                particulars: r.particulars.clone(),
            }
        })
        .collect();

    let bound_guids: Vec<String> = accounts
        .iter()
        .filter_map(|a| a.ledger_guid.clone())
        .chain(route.values().map(|(p, _)| p.clone()))
        .collect();
    let candidates = db::store::active_entries_for_match(conn, &bound_guids)?;
    let matches = matching::match_rows(&inputs, &candidates);

    let mut matched_count = 0usize;
    let mut unmatched_count = 0usize;
    let mut unbound_count = 0usize;
    let mut ignored_count = 0usize;
    let mut rows = Vec::with_capacity(parsed.len());
    for (i, (p, m)) in parsed.iter().zip(matches.iter()).enumerate() {
        let account_ledger_guid = bind.get(p.account.as_str()).cloned().flatten();
        let valid = p.txn_date.is_some() && p.amount.is_some();

        let status = if !valid {
            "invalid"
        } else if ignored_names.contains(&p.account) {
            ignored_count += 1;
            "ignored"
        } else if account_ledger_guid.is_none() {
            unbound_count += 1;
            "unbound"
        } else if m.entry_id.is_some() {
            matched_count += 1;
            if let Some(a) = accounts.iter_mut().find(|a| a.name == p.account) {
                a.matched_count += 1;
            }
            "matched"
        } else {
            unmatched_count += 1;
            "unmatched"
        };

        rows.push(ExpenseRow {
            index: i,
            txn_date: p.txn_date,
            account: p.account.clone(),
            account_ledger_guid,
            amount: p.amount,
            particulars: p.particulars.clone(),
            category: p.category.clone(),
            tags: p.tags.clone(),
            comment: p.comment.clone(),
            metadata: p.metadata.iter().map(|(k, v)| MetaField { key: k.clone(), value: v.clone() }).collect(),
            raw: p.raw.clone(),
            match_status: status.into(),
            matched_entry_id: m.entry_id,
            matched_on: m.matched_on.clone(),
            matched_narration: m.narration.clone(),
            matched_card_holder: m.card_holder.clone(),
        });
    }

    let already_imported = db::store::expense_import_exists(conn, &file_hash)?;
    let metadata_columns: Vec<String> =
        cols.metadata(tbl.width).into_iter().map(|i| tbl.headers[i].clone()).collect();

    Ok(ExpenseImportPreview {
        file_name,
        file_hash,
        company,
        headers: tbl.headers,
        mapping: cols.to_mapping(),
        metadata_columns,
        accounts,
        rows,
        matched_count,
        unmatched_count,
        unbound_count,
        ignored_count,
        warnings,
        already_imported,
    })
}

/// Apply a reviewed expense report: enrich the matched statement entries.
#[tauri::command]
pub async fn confirm_expense_import(
    state: State<'_, AppState>,
    args: ConfirmExpenseArgs,
) -> Result<ExpenseApplyResult> {
    if args.company.trim().is_empty() {
        return Err(Error::InvalidInput("company is required".into()));
    }
    if args.rows.is_empty() {
        return Err(Error::InvalidInput("no matched rows to apply".into()));
    }
    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked; unlock before saving".into()))?;
    db::store::apply_expense_enrichment(conn, &args)
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}
