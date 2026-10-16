//! Creating Tally stock items from the app (the stock-item pickers' "Create…"
//! option and the classifier's create pill). A new item takes the shape of the
//! user's existing investment items (`tally::xml::create_stock_item_envelope`)
//! plus its NSE / BSE tickers — the fields corporate actions correlate on.
//! The form is prefilled from the exchanges' security lists (by the trade
//! line's ISIN, else its symbol, else its name); the user confirms.

use serde::Serialize;
use tauri::State;

use crate::commands::corporate_actions::exchange_listings;
use crate::corporate_actions::{isin, listings::Listing};
use crate::db;
use crate::error::{Error, Result};
use crate::models::TallyMasterRef;
use crate::state::AppState;

/// The prefilled "create stock item" form.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StockItemDraft {
    pub name: String,
    pub group: String,
    /// The company's stock groups (the picker).
    pub groups: Vec<String>,
    pub nse: Option<String>,
    pub bse: Option<String>,
    pub isin: Option<String>,
    /// Where the prefill came from ("NSE's list by the trade's ISIN", …).
    pub source: Option<String>,
    /// An existing stock item that already looks like this security.
    pub existing: Option<String>,
    pub warnings: Vec<String>,
}

pub(crate) fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// An exchange's company name in the house style of the user's items:
/// "Reliance Industries Limited" → "Reliance Industries Ltd."; an all-caps
/// (BSE) name is title-cased, short words kept as acronyms.
pub fn house_name(listed: &str) -> String {
    let t = listed.split_whitespace().collect::<Vec<_>>().join(" ");
    let caps = t.chars().any(|c| c.is_ascii_alphabetic()) && !t.chars().any(|c| c.is_ascii_lowercase());
    let mut words: Vec<String> = t
        .split(' ')
        .map(|w| {
            if !caps {
                return w.to_string();
            }
            let bare: String = w.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
            let lower = bare.to_ascii_lowercase();
            if matches!(lower.as_str(), "ltd" | "limited" | "of" | "and" | "the" | "india" | "bank" | "co") || bare.len() > 3 {
                let mut c = w.to_ascii_lowercase();
                if let Some(f) = c.get_mut(0..1) {
                    f.make_ascii_uppercase();
                }
                if lower == "of" || lower == "and" {
                    c = lower;
                }
                c
            } else {
                w.to_string()
            }
        })
        .collect();
    if let Some(last) = words.last_mut() {
        let l = last.trim_end_matches('.').to_ascii_lowercase();
        if l == "limited" || l == "ltd" {
            *last = "Ltd.".into();
        }
    }
    words.join(" ")
}

pub(crate) fn clean_ticker(t: Option<String>) -> Result<Option<String>> {
    let t = t.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
    if let Some(v) = &t {
        if v.len() > 20 || !v.chars().all(|c| c.is_ascii_alphanumeric() || "-&_.".contains(c)) {
            return Err(Error::InvalidInput(format!("{v:?} doesn't look like an exchange ticker")));
        }
    }
    Ok(t)
}

/// The prefilled form for a new stock item in `company`, from whatever the
/// caller knows about the security (a trade line's ISIN / symbol / name, or
/// just the name typed into the picker).
#[tauri::command]
pub async fn stock_item_draft(
    state: State<'_, AppState>,
    company: String,
    isin_hint: Option<String>,
    symbol: Option<String>,
    security_name: Option<String>,
    typed: Option<String>,
) -> Result<StockItemDraft> {
    let today = chrono::Local::now().date_naive();
    let (index, mut warnings) = exchange_listings(state.inner(), today).await;
    let isin_hint = isin_hint.map(|i| i.trim().to_ascii_uppercase()).filter(|i| isin::is_valid(i));
    let symbol = symbol.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
    let typed = typed.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

    // Find the listing: ISIN, else symbol, else name.
    let mut nse: Option<Listing> = None;
    let mut bse: Option<Listing> = None;
    let mut source = None;
    if let Some(idx) = &index {
        if let Some(t) = isin_hint.as_deref().and_then(|i| idx.tickers_for_isin(i)) {
            nse = t.nse.as_deref().and_then(|s| idx.nse(s)).cloned();
            bse = t.bse.as_deref().and_then(|s| idx.bse(s)).cloned();
            source = Some(format!("NSE / BSE lists, by the trade's ISIN {}", t.isin));
        } else if let Some(sym) = symbol.as_deref() {
            nse = idx.nse(sym).cloned();
            bse = nse.as_ref().and_then(|l| idx.tickers_for_isin(&l.isin)).and_then(|t| t.bse).and_then(|s| idx.bse(&s)).cloned();
            if nse.is_none() {
                bse = idx.bse(sym).cloned();
            }
            if nse.is_some() || bse.is_some() {
                source = Some(format!("NSE / BSE lists, by the symbol {sym}"));
            }
        }
        if nse.is_none() && bse.is_none() {
            let by = typed.as_deref().or(security_name.as_deref()).unwrap_or("");
            if let Some(t) = idx.suggest_by_name(by, 1).into_iter().next() {
                nse = t.nse.as_deref().and_then(|s| idx.nse(s)).cloned();
                bse = t.bse.as_deref().and_then(|s| idx.bse(s)).cloned();
                source = Some(format!("NSE / BSE lists, by the name \"{by}\" — check it's the right company"));
            }
        }
    }
    let listed_name = nse.as_ref().or(bse.as_ref()).map(|l| l.name.clone());
    let name = typed
        .clone()
        .or_else(|| listed_name.as_deref().map(house_name))
        .or_else(|| security_name.as_deref().map(house_name))
        .or_else(|| symbol.clone())
        .unwrap_or_default();
    let isin_now = nse.as_ref().or(bse.as_ref()).map(|l| l.isin.clone()).or(isin_hint.clone());
    let etf = crate::trades::matching::is_etf(
        isin_now.as_deref(),
        symbol.as_deref().unwrap_or(""),
        listed_name.as_deref().or(security_name.as_deref()),
    );

    let (group, groups, group_warnings) = default_stock_group(state.inner(), &company, etf).await?;
    warnings.extend(group_warnings);

    // An existing item with the same name already?
    let existing = {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
        db::cache::read_stock_items(conn, &company)?
            .0
            .into_iter()
            .find(|i| norm(&i.name) == norm(&name))
            .map(|i| i.name)
    };

    Ok(StockItemDraft {
        name,
        group,
        groups,
        nse: nse.map(|l| l.symbol),
        bse: bse.map(|l| l.symbol),
        isin: isin_now,
        source,
        existing,
        warnings,
    })
}

/// The stock group a new investment item goes under in `company`: the first of
/// the user's Shares / ETF role groups (Settings → Tally groups) that exists
/// there, else one named so. Returns (group, the company's stock groups,
/// warnings). Reads the groups live from Tally (refreshing the cache).
pub(crate) async fn default_stock_group(
    state: &AppState,
    company: &str,
    etf: bool,
) -> Result<(String, Vec<String>, Vec<String>)> {
    let mut warnings = Vec::new();
    let groups: Vec<String> = match state.tally.fetch_stock_groups(company).await {
        Ok(g) => {
            super::tally::write_cached_groups(state, company, crate::group_roles::RoleKind::Stock, &g)?;
            g.into_iter().map(|g| g.name).collect()
        }
        Err(e) => {
            warnings.push(format!("couldn't read the stock groups from Tally ({e})"));
            Vec::new()
        }
    };
    let config = {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
        db::cache::load_group_roles(conn)?
    };
    let role = if etf { crate::group_roles::ETF } else { crate::group_roles::SHARES };
    let mut wanted: Vec<String> = config.groups(role).to_vec();
    if etf {
        wanted.push("ETF".into());
    }
    wanted.extend(config.groups(crate::group_roles::SHARES).iter().cloned());
    wanted.push("Shares".into());
    let group = wanted
        .iter()
        .find(|g| groups.is_empty() || groups.iter().any(|x| x.eq_ignore_ascii_case(g)))
        .map(|g| groups.iter().find(|x| x.eq_ignore_ascii_case(g)).cloned().unwrap_or_else(|| g.to_string()))
        .unwrap_or_else(|| groups.first().cloned().unwrap_or_else(|| "Shares".into()));
    let etf_groups: Vec<String> = config.groups(crate::group_roles::ETF).iter().cloned().chain(["ETF".to_string()]).collect();
    if etf && !groups.is_empty() && !groups.iter().any(|g| etf_groups.iter().any(|e| e.eq_ignore_ascii_case(g))) {
        warnings.push("this looks like an ETF but the company has no ETF stock group".to_string());
    }
    Ok((group, groups, warnings))
}

/// Create a stock item in Tally and confirm it exists (re-reading the stock
/// items, which also refreshes the picker cache). Returns the new item.
#[tauri::command]
pub async fn create_stock_item(
    state: State<'_, AppState>,
    company: String,
    name: String,
    group: String,
    nse: Option<String>,
    bse: Option<String>,
) -> Result<TallyMasterRef> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let group = group.trim().to_string();
    if name.is_empty() || group.is_empty() {
        return Err(Error::InvalidInput("a stock item needs a name and a stock group".into()));
    }
    let (nse, bse) = (clean_ticker(nse)?, clean_ticker(bse)?);
    if nse.is_none() && bse.is_none() {
        return Err(Error::InvalidInput(
            "enter the NSE and/or BSE ticker — corporate actions are matched on them".into(),
        ));
    }
    // Never create a second item of the same name.
    let before = state.tally.fetch_stock_items(&company).await?;
    if let Some(dup) = before.iter().find(|i| norm(&i.name) == norm(&name)) {
        return Err(Error::InvalidInput(format!("\"{}\" already exists in this company", dup.name)));
    }
    state
        .tally
        .create_stock_item(&company, &name, &group, nse.as_deref().unwrap_or(""), bse.as_deref().unwrap_or(""))
        .await?;
    let after = state.tally.fetch_stock_items(&company).await?;
    {
        let guard = state.db.lock().unwrap();
        if let Some(conn) = guard.as_ref() {
            db::cache::upsert_stock_items(conn, &company, &after)?;
        }
    }
    after.into_iter().find(|i| norm(&i.name) == norm(&name)).ok_or_else(|| {
        Error::Tally(format!(
            "Tally accepted the request but \"{name}\" isn't among the company's stock items — check the stock group \"{group}\" exists"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_names_take_the_house_style() {
        assert_eq!(house_name("Reliance Industries Limited"), "Reliance Industries Ltd.");
        assert_eq!(house_name("The Ramco Cements Limited"), "The Ramco Cements Ltd.");
        assert_eq!(house_name("Larsen & Toubro Limited"), "Larsen & Toubro Ltd.");
        assert_eq!(house_name("RELIANCE INDUSTRIES LTD."), "Reliance Industries Ltd.");
        assert_eq!(house_name("TCC CONCEPT LTD"), "TCC Concept Ltd.");
        assert_eq!(house_name("STATE BANK OF INDIA"), "State Bank of India");
        assert_eq!(house_name("Nippon India ETF Gold BeES"), "Nippon India ETF Gold BeES");
    }

    #[test]
    fn tickers_are_checked() {
        assert_eq!(clean_ticker(Some(" m&m ".into())).unwrap().as_deref(), Some("M&M"));
        assert!(clean_ticker(Some("not a ticker".into())).is_err());
        assert_eq!(clean_ticker(Some("".into())).unwrap(), None);
    }
}
