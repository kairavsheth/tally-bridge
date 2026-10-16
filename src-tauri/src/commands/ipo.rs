//! IPO allotments (Corporate Actions → IPO allotments). The security is picked
//! from NSE's / BSE's own lists (the same daily-downloaded index the
//! corporate-actions fetch uses: `EQUITY_L` / `SME_EQUITY_L` + BSE's
//! bhavcopy); each company's allotment (demat, date, quantity, price, paid-from
//! ledger) is entered by hand. Booking finds the stock item in every allotted
//! company — by its NSE / BSE ticker (Stock mapping), else by name — and
//! **creates it in Tally where it doesn't exist** (house-style name, the
//! Shares / ETF group, both tickers), then writes one trade group per
//! allotment (`db::ipo`), pushed from Push Trades to Tally like a rights issue.

use std::collections::HashMap;

use tauri::State;

use crate::commands::corporate_actions::exchange_listings;
use crate::commands::stock_items::{clean_ticker, default_stock_group, house_name, norm};
use crate::corporate_actions::listings::ListedSecurity;
use crate::db;
use crate::error::{Error, Result};
use crate::models::{CreateIpoArgs, IpoAllotmentRow, IpoCreateResult, IpoDraft, IpoStockPlan};
use crate::state::AppState;

fn with_db<T>(state: &AppState, f: impl FnOnce(&rusqlite::Connection) -> Result<T>) -> Result<T> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    f(conn)
}

/// The IPO security picker: securities in NSE's / BSE's lists matching what
/// was typed (ticker, scrip code, ISIN or name words), best first.
#[tauri::command]
pub async fn search_ipo_securities(
    state: State<'_, AppState>,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<ListedSecurity>> {
    let today = chrono::Local::now().date_naive();
    let (index, warnings) = exchange_listings(state.inner(), today).await;
    let index = index.ok_or_else(|| {
        Error::Tally(format!("couldn't download the NSE / BSE security lists: {}", warnings.join("; ")))
    })?;
    Ok(index.search(&query, limit.unwrap_or(20).clamp(1, 50)))
}

/// The form's context once a security is chosen: the new stock item's name,
/// which existing item each company would book to, paid-from ledger
/// suggestions and the allotments of this security already booked.
#[tauri::command]
pub async fn ipo_draft(state: State<'_, AppState>, security: ListedSecurity, companies: Vec<String>) -> Result<IpoDraft> {
    let name = house_name(&security.name);
    with_db(&state, |conn| {
        let mut plans = Vec::new();
        let mut ledger_suggestions = HashMap::new();
        for c in &companies {
            let found = db::ipo::find_stock_item(conn, c, &security, &name)?;
            let (existing, reason) = found.unzip();
            plans.push(IpoStockPlan { company: c.clone(), existing, reason });
            ledger_suggestions.insert(c.clone(), db::ipo::ledger_suggestions(conn, c)?);
        }
        Ok(IpoDraft {
            stock_item_name: name.clone(),
            plans,
            ledger_suggestions,
            existing: db::ipo::allotments(conn, Some(&security.isin))?,
        })
    })
}

/// Every booked (not deleted) IPO allotment, newest first.
#[tauri::command]
pub async fn list_ipo_allotments(state: State<'_, AppState>) -> Result<Vec<IpoAllotmentRow>> {
    with_db(&state, |conn| db::ipo::allotments(conn, None))
}

/// Book an IPO: validate everything, make sure every allotted company has the
/// stock item (creating it in Tally where missing), then write the groups.
#[tauri::command]
pub async fn create_ipo(state: State<'_, AppState>, args: CreateIpoArgs) -> Result<IpoCreateResult> {
    let today = chrono::Local::now().date_naive();
    let sec = ListedSecurity {
        nse: clean_ticker(args.security.nse.clone())?,
        bse: clean_ticker(args.security.bse.clone())?,
        isin: args.security.isin.trim().to_ascii_uppercase(),
        ..args.security.clone()
    };
    let new_name = args.stock_item_name.split_whitespace().collect::<Vec<_>>().join(" ");
    if new_name.is_empty() {
        return Err(Error::InvalidInput("enter the stock item's name".into()));
    }
    // Everything checkable is checked before Tally is touched.
    with_db(&state, |conn| db::ipo::validate(conn, &sec, &args.allotments, today))?;

    let companies: Vec<String> = args.allotments.iter().map(|a| a.company.clone()).collect();
    let mut item_of: HashMap<String, (String, String)> = HashMap::new();
    let mut created_items = Vec::new();
    for company in companies {
        if item_of.contains_key(&company) {
            continue;
        }
        let cached = with_db(&state, |conn| db::ipo::find_stock_item(conn, &company, &sec, &new_name))?;
        let found = match cached {
            Some((item, _)) => Some(item),
            None => {
                // Not in the cache — re-read the company's items before creating one.
                let live = state.tally.fetch_stock_items(&company).await?;
                with_db(&state, |conn| db::cache::upsert_stock_items(conn, &company, &live))?;
                with_db(&state, |conn| db::ipo::find_stock_item(conn, &company, &sec, &new_name))?.map(|(i, _)| i)
            }
        };
        let item = match found {
            Some(item) => item,
            None => {
                let etf = crate::trades::matching::is_etf(
                    Some(&sec.isin),
                    sec.nse.as_deref().or(sec.bse.as_deref()).unwrap_or(""),
                    Some(&sec.name),
                );
                let (group, _, _) = default_stock_group(state.inner(), &company, etf).await?;
                state
                    .tally
                    .create_stock_item(
                        &company,
                        &new_name,
                        &group,
                        sec.nse.as_deref().unwrap_or(""),
                        sec.bse.as_deref().unwrap_or(""),
                    )
                    .await?;
                let after = state.tally.fetch_stock_items(&company).await?;
                with_db(&state, |conn| db::cache::upsert_stock_items(conn, &company, &after))?;
                let item = after.into_iter().find(|i| norm(&i.name) == norm(&new_name)).ok_or_else(|| {
                    Error::Tally(format!(
                        "{}: Tally accepted the new stock item \"{new_name}\" but it isn't among the company's stock items — check the stock group \"{group}\" exists",
                        with_db(&state, |c| Ok(db::cache::company_label(c, &company))).unwrap_or_default()
                    ))
                })?;
                created_items.push(format!(
                    "{}: {}",
                    with_db(&state, |c| Ok(db::cache::company_label(c, &company)))?,
                    item.name
                ));
                item
            }
        };
        item_of.insert(company, (item.guid, item.name));
    }

    let items: Vec<(String, String)> = args.allotments.iter().map(|a| item_of[&a.company].clone()).collect();
    let groups = {
        let mut guard = state.db.lock().unwrap();
        let conn = guard.as_mut().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
        db::ipo::create(conn, &sec, &args.allotments, &items, today)?
    };
    Ok(IpoCreateResult { groups, created_items })
}
