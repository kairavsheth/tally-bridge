//! **Reports** commands (read-only): Trial Balance / Group Summary data and a
//! ledger's vouchers, each Tally's figures plus the entries not pushed yet.
//! Nothing here writes to Tally or changes an entry. The figures themselves
//! are put together by the pure [`crate::reports`] module.

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, Duration, NaiveDate};
use tauri::State;

use crate::db;
use crate::error::{Error, Result};
use crate::models::{LedgerVoucherReport, ReportArgs, TallyLedger, TallyVoucher, TrialBalanceReport, UnpushedSpan};
use crate::reports::{self, Posting, TallyLedgerFigures};
use crate::tally::xml::GroupNature;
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
    /// Tally's IsRevenue per group (only groups it sent one for).
    natures: HashMap<String, bool>,
    vouchers: Vec<TallyVoucher>,
    year_start: NaiveDate,
    books_from: Option<NaiveDate>,
}

/// Every ledger with its balance at the close of `d` (Tally's sign) in
/// `closing_balance`. Before the books begin an as-of read has nothing to go
/// on, so the ledger masters' opening balances stand in.
async fn ledgers_at(state: &AppState, company: &str, d: NaiveDate, books_from: Option<NaiveDate>) -> Result<Vec<TallyLedger>> {
    if books_from.is_some_and(|b| d < b) {
        let mut ledgers = state.tally.fetch_ledgers(company).await?;
        if ledgers.is_empty() {
            return Err(Error::Tally("Tally sent no ledgers for the company".into()));
        }
        for l in &mut ledgers {
            l.closing_balance = Some(l.opening_balance.unwrap_or(0));
        }
        Ok(ledgers)
    } else {
        state.tally.ledgers_as_of(company, d).await
    }
}

fn balances(ls: &[TallyLedger]) -> HashMap<&str, i64> {
    ls.iter().map(|l| (l.guid.as_str(), l.closing_balance.unwrap_or(0))).collect()
}

async fn read_tally(state: &AppState, company: &str, from: NaiveDate, to: NaiveDate) -> Result<TallySide> {
    let live = state.tally.resolve_company(company).await?;
    let books = live.books_from;
    let year_start = reports::year_start(from, books);
    let day = Duration::days(1);
    let before = ledgers_at(state, company, from - day, books).await?;
    let at_end = ledgers_at(state, company, to, books).await?;
    let at_year_start =
        if year_start < from { Some(ledgers_at(state, company, year_start - day, books).await?) } else { None };
    // A refused group list costs only the income / expense judgement: fall
    // back to the cached tree and the primary-group name rule (warned below,
    // as Tally then names no nature).
    let groups = match state.tally.fetch_group_natures(company).await {
        Ok(g) => g,
        Err(e) => {
            eprintln!("reports: group natures unavailable, using the cached group tree: {e}");
            with_db(state, |conn| db::reports::cached_groups(conn, company))?
                .into_iter()
                .map(|(name, parent)| GroupNature { name, parent: reports::clean_parent(&parent), revenue: None })
                .collect()
        }
    };
    let vouchers = state.tally.fetch_vouchers(company, year_start, to).await?;
    let end = balances(&at_end);
    let ys = at_year_start.as_deref().map(balances);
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
            balance_year_start: ys.as_ref().map(|m| -m.get(l.guid.as_str()).copied().unwrap_or(0)),
        })
        .collect();
    let parents = groups.iter().map(|g| (g.name.clone(), g.parent.clone())).collect();
    let natures = groups.iter().filter_map(|g| g.revenue.map(|r| (g.name.clone(), r))).collect();
    Ok(TallySide { figures, parents, natures, vouchers, year_start, books_from: books })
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
    Ok(TallySide {
        figures,
        parents,
        natures: HashMap::new(),
        vouchers: Vec::new(),
        year_start: reports::year_start(from, None),
        books_from: None,
    })
}

const PUSHED_MEANWHILE: &str =
    "A push to Tally finished while the report was being read, so an entry may be counted twice or not at all. Refresh (Ctrl+R).";

/// Did an entry that was unpushed when the postings were read get pushed
/// before Tally answered (it may now be in both)?
fn pushed_meanwhile(state: &AppState, company: &str, to: NaiveDate, postings: &[Posting]) -> Result<bool> {
    let now = with_db(state, |conn| db::reports::unpushed_ids(conn, company, to))?;
    Ok(postings.iter().any(|p| !now.contains(&p.entry_id)))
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
    let mut warnings = Vec::new();
    let mut attempt = 0;
    let (postings, trade_groups, company_name, side, tally_ok) = loop {
        let (postings, trade_groups, company_name) = with_db(&state, |conn| {
            Ok((
                db::reports::unpushed_postings(conn, &company, to)?,
                db::reports::unpushed_trade_groups(conn, &company, from, to)?,
                db::reports::company_name(conn, &company),
            ))
        })?;
        match read_tally(&state, &company, from, to).await {
            Ok(s) => {
                if pushed_meanwhile(&state, &company, to, &postings)? {
                    attempt += 1;
                    if attempt < 2 {
                        continue; // read both again
                    }
                    warnings.push(PUSHED_MEANWHILE.to_string());
                }
                break (postings, trade_groups, company_name, s, true);
            }
            Err(e) => {
                warnings.push(tally_down(&e));
                let side = with_db(&state, |conn| cached_side(conn, &company, from))?;
                break (postings, trade_groups, company_name, side, false);
            }
        }
    };
    let inputs = reports::Inputs {
        tally: &side.figures,
        parents: &side.parents,
        natures: &side.natures,
        vouchers: &side.vouchers,
        postings: &postings,
        from,
        to,
        year_start: side.year_start,
    };
    let reports::Built { rows: ledgers, unknown, early_mismatched } = reports::build_ledgers(&inputs);
    let mismatched = if tally_ok { reports::mismatched(&ledgers) } else { Vec::new() };
    if !mismatched.is_empty() {
        warnings.push(format!(
            "Tally's own closing balance doesn't equal opening + debit − credit for {} ledger(s): {}. Some of its vouchers in the period weren't read, so these ledgers' figures (and the income / expense heads on the other side) may be wrong.",
            mismatched.len(),
            mismatched.join(", ")
        ));
    }
    if tally_ok && !early_mismatched.is_empty() {
        warnings.push(format!(
            "Tally's balances from {} to {} don't agree with the vouchers it sent for {} ledger(s): {}. Vouchers before the period weren't all read, so income and expense openings may be short.",
            side.year_start.format("%d %b %Y"),
            (from - Duration::days(1)).format("%d %b %Y"),
            early_mismatched.len(),
            early_mismatched.join(", ")
        ));
    }
    if tally_ok {
        let (n, named) = reports::unbalanced(&side.vouchers, side.year_start, to);
        if n > 0 {
            warnings.push(format!(
                "{n} of Tally's {} as read (a line whose ledger or amount couldn't be read, e.g. a foreign-currency amount): {}{}. Their ledgers' figures may be wrong.",
                if n == 1 { "vouchers doesn't balance" } else { "vouchers don't balance" },
                named.join(", "),
                if n > named.len() { format!(" and {} more", n - named.len()) } else { String::new() }
            ));
        }
        if side.natures.is_empty() {
            warnings.push(
                "Tally didn't say which groups hold income and expense heads, so they are judged by their primary group's name (a group you created yourself may be treated as a balance-sheet group).".into(),
            );
        }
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
    let mut postings = with_db(&state, |conn| db::reports::unpushed_postings(conn, &company, to))?;
    let mut warnings = Vec::new();
    let mut tally_ok = false;
    let mut tally_lines = Vec::new();
    if ledger_guid != reports::UNCLASSIFIED && ledger_guid != reports::EARLIER_PL {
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
                tally_lines = t;
                if pushed_meanwhile(&state, &company, to, &postings)? {
                    // Pushed before Tally was read: it is in Tally's lines now.
                    postings = with_db(&state, |conn| db::reports::unpushed_postings(conn, &company, to))?;
                    warnings.push(PUSHED_MEANWHILE.to_string());
                }
            }
            Ok(None) => {
                tally_ok = true;
                warnings.push("Tally has no ledger with this GUID (only entries not pushed yet name it).".into());
            }
            Err(e) => warnings.push(tally_down(&e)),
        }
    }
    let mut lines = reports::unpushed_lines(&postings, &ledger_guid, from, to);
    lines.extend(tally_lines);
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
