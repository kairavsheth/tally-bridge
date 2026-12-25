//! **Reports** commands (read-only): Trial Balance / Group Summary data and a
//! ledger's vouchers, each Tally's figures plus the entries not pushed yet.
//! Nothing here writes to Tally or changes an entry. The figures themselves
//! are put together by the pure [`crate::reports`] module.

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, Duration, NaiveDate};
use tauri::State;

use crate::db;
use crate::error::{Error, Result};
use crate::models::{LedgerVoucherReport, ReportArgs, TallyVoucher, TrialBalanceReport, UnpushedSpan};
use crate::reports::{self, Posting, TallyLedgerFigures};
use crate::state::AppState;

fn with_db<T>(state: &AppState, f: impl FnOnce(&rusqlite::Connection) -> Result<T>) -> Result<T> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    f(conn)
}

fn check_period(from: NaiveDate, to: NaiveDate) -> Result<()> {
    if from > to {
        return Err(Error::InvalidInput("The period's start is after its end.".into()));
    }
    Ok(())
}

/// What Tally said for a company and period.
struct TallySide {
    figures: Vec<TallyLedgerFigures>,
    parents: HashMap<String, String>,
    vouchers: Vec<TallyVoucher>,
    year_start: NaiveDate,
    books_from: Option<NaiveDate>,
}

async fn read_tally(state: &AppState, company: &str, from: NaiveDate, to: NaiveDate) -> Result<TallySide> {
    let live = state.tally.resolve_company(company).await?;
    let year_start = reports::year_start(from, live.books_from);
    let before = state.tally.ledgers_as_of(company, from - Duration::days(1)).await?;
    let at_end = state.tally.ledgers_as_of(company, to).await?;
    let groups = state.tally.fetch_account_groups(company).await?;
    let vouchers = state.tally.fetch_vouchers(company, year_start, to).await?;
    let end: HashMap<&str, i64> =
        at_end.iter().map(|l| (l.guid.as_str(), l.closing_balance.unwrap_or(0))).collect();
    // Tally's sign is debit-negative; the report's is debit-positive.
    let figures = before
        .iter()
        .filter(|l| !l.guid.is_empty())
        .map(|l| TallyLedgerFigures {
            guid: l.guid.clone(),
            name: l.name.clone(),
            parent: reports::clean_parent(l.parent.as_deref().unwrap_or("")),
            balance_before: -l.closing_balance.unwrap_or(0),
            balance_at_end: -end.get(l.guid.as_str()).copied().unwrap_or(0),
        })
        .collect();
    let parents = groups.iter().map(|g| (g.name.clone(), reports::clean_parent(g.parent.as_deref().unwrap_or("")))).collect();
    Ok(TallySide { figures, parents, vouchers, year_start, books_from: live.books_from })
}

/// When the cached masters stand in for Tally (Tally down): no figures, but
/// the ledgers' groups so the unpushed side still groups.
fn cached_side(conn: &rusqlite::Connection, company: &str, from: NaiveDate) -> Result<TallySide> {
    let parents = db::reports::cached_groups(conn, company)?
        .into_iter()
        .map(|(n, p)| (n, reports::clean_parent(&p)))
        .collect();
    let figures = db::reports::cached_ledgers(conn, company)?
        .into_iter()
        .map(|(guid, name, parent)| TallyLedgerFigures {
            guid,
            name,
            parent: reports::clean_parent(&parent),
            ..Default::default()
        })
        .collect();
    Ok(TallySide { figures, parents, vouchers: Vec::new(), year_start: reports::year_start(from, None), books_from: None })
}

fn tally_down(e: &Error) -> String {
    format!("Tally couldn't be read, so only the entries not pushed yet are shown ({e}).")
}

/// The Trial Balance (and with it every Group Summary) of one company for
/// `from ..= to`: per ledger Tally's opening / debit / credit, the unpushed
/// sums (all, and reviewed only) and the group tree.
#[tauri::command]
pub async fn report_trial_balance(state: State<'_, AppState>, args: ReportArgs) -> Result<TrialBalanceReport> {
    let ReportArgs { company, from, to } = args;
    check_period(from, to)?;
    let (postings, trade_groups, company_name) = with_db(&state, |conn| {
        Ok((
            db::reports::unpushed_postings(conn, &company, to)?,
            db::reports::unpushed_trade_groups(conn, &company, from, to)?,
            db::reports::company_name(conn, &company),
        ))
    })?;
    let mut warnings = Vec::new();
    let (side, tally_ok) = match read_tally(&state, &company, from, to).await {
        Ok(s) => (s, true),
        Err(e) => {
            warnings.push(tally_down(&e));
            (with_db(&state, |conn| cached_side(conn, &company, from))?, false)
        }
    };
    let inputs = reports::Inputs {
        tally: &side.figures,
        parents: &side.parents,
        vouchers: &side.vouchers,
        postings: &postings,
        from,
        to,
        year_start: side.year_start,
    };
    let (ledgers, unknown) = reports::build_ledgers(&inputs);
    let mismatched = if tally_ok { reports::mismatched(&ledgers) } else { Vec::new() };
    if !mismatched.is_empty() {
        warnings.push(format!(
            "Tally's own closing balance doesn't equal opening + debit − credit for {} ledger(s): {}. Some of its vouchers may not have been read (for example invoice-mode sales).",
            mismatched.len(),
            mismatched.join(", ")
        ));
    }
    if !unknown.is_empty() {
        warnings.push(format!("Tally's vouchers name ledgers its ledger list doesn't have: {}.", unknown.join(", ")));
    }
    let march = NaiveDate::from_ymd_opt(if from.month() >= 4 { from.year() + 1 } else { from.year() }, 3, 31).unwrap();
    if to > march {
        warnings.push(
            "The period crosses 31 March: income and expense heads are shown as one running total, not reset for the new year."
                .into(),
        );
    }
    if let Some(b) = side.books_from {
        if from < b {
            warnings.push(format!("The company's books begin on {}; there is nothing in Tally before that.", b.format("%d %b %Y")));
        }
    }
    let in_period: Vec<&Posting> = postings.iter().filter(|p| p.date >= from && p.date <= to).collect();
    let ids: HashSet<i64> = in_period.iter().map(|p| p.entry_id).collect();
    let unreviewed: HashSet<i64> = in_period.iter().filter(|p| !p.reviewed).map(|p| p.entry_id).collect();
    let unclassified: HashSet<i64> =
        in_period.iter().filter(|p| p.ledger_guid == reports::UNCLASSIFIED).map(|p| p.entry_id).collect();
    Ok(TrialBalanceReport {
        company,
        company_name,
        from: Some(from),
        to: Some(to),
        year_start: Some(side.year_start),
        tally_ok,
        tally_read_at: if tally_ok { chrono::Local::now().format("%-d %b %Y, %H:%M").to_string() } else { String::new() },
        warnings,
        groups: reports::groups_from(&side.parents),
        ledgers,
        unpushed_count: ids.len() as i64,
        unreviewed_count: unreviewed.len() as i64,
        unclassified_count: unclassified.len() as i64,
        unpushed_trade_groups: trade_groups,
        mismatched,
    })
}

/// One ledger's lines for `from ..= to`: Tally's vouchers on it and the
/// unpushed entries that book to it.
#[tauri::command]
pub async fn report_ledger_vouchers(
    state: State<'_, AppState>,
    company: String,
    ledger_guid: String,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<LedgerVoucherReport> {
    check_period(from, to)?;
    let postings = with_db(&state, |conn| db::reports::unpushed_postings(conn, &company, to))?;
    let mut lines = reports::unpushed_lines(&postings, &ledger_guid, from, to);
    let mut warnings = Vec::new();
    let mut tally_ok = false;
    if ledger_guid != reports::UNCLASSIFIED {
        let read = async {
            let ledgers = state.tally.ledgers_as_of(&company, to).await?;
            let Some(name) = ledgers.iter().find(|l| l.guid == ledger_guid).map(|l| l.name.clone()) else {
                return Ok::<_, Error>(None);
            };
            let vouchers = state.tally.fetch_vouchers(&company, from, to).await?;
            Ok(Some(reports::tally_lines(&vouchers, &name, from, to)))
        };
        match read.await {
            Ok(Some(t)) => {
                tally_ok = true;
                lines.extend(t);
            }
            Ok(None) => {
                tally_ok = true;
                warnings.push("Tally has no ledger with this GUID (only entries not pushed yet name it).".into());
            }
            Err(e) => warnings.push(tally_down(&e)),
        }
    }
    lines.sort_by_key(|l| (l.date, l.source != "tally"));
    Ok(LedgerVoucherReport { tally_ok, warnings, lines })
}

/// First and last date of a company's unpushed entries (the *Unpushed
/// period* choice).
#[tauri::command]
pub fn report_unpushed_span(state: State<'_, AppState>, company: String) -> Result<UnpushedSpan> {
    with_db(&state, |conn| db::reports::unpushed_span(conn, &company))
}

/// Save an exported report. Only `.csv` files are written.
#[tauri::command]
pub fn save_report_csv(path: String, contents: String) -> Result<()> {
    if !path.to_ascii_lowercase().ends_with(".csv") {
        return Err(Error::InvalidInput("Reports are saved as .csv files only.".into()));
    }
    std::fs::write(&path, contents.as_bytes()).map_err(|e| Error::InvalidInput(format!("Couldn't save {path}: {e}")))
}
