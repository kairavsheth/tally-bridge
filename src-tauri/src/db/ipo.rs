//! IPO allotments (Corporate Actions → IPO allotments): the user picks the
//! security from NSE's / BSE's lists and enters each company's allotment
//! (demat, date, quantity, price, the ledger it was paid from). Each allotment
//! becomes one trade group (`source_kind = 'ipo'`, broker [`IPO_BROKER`]) with a
//! single `corporateAction` line labelled `IPO`, booked exactly like a rights
//! issue: the price in `right_issue_rate`, the paid-from ledger in
//! `suspense_ledger_*` (see `vouchers::trade::build_right_issue`).

use std::collections::HashSet;

use chrono::NaiveDate;
use rusqlite::{params, Connection, OptionalExtension};

use crate::corporate_actions::listings::ListedSecurity;
use crate::db::cache;
use crate::error::{Error, Result};
use crate::models::{CaSuggestion, IpoAllotmentInput, IpoAllotmentRow, TallyMasterRef};

pub const IPO_BROKER: &str = "ipo";


/// The ticker an IPO's lines carry (NSE's, else BSE's).
pub fn symbol_of(sec: &ListedSecurity) -> Result<String> {
    sec.nse
        .clone()
        .or_else(|| sec.bse.clone())
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::InvalidInput("choose the security from the NSE / BSE list".into()))
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// The stock item an IPO of `sec` books to in `company`, if one exists: the
/// item whose NSE / BSE ticker field is the security's (Stock mapping), else
/// the item named `name`. With the reason.
pub fn find_stock_item(
    conn: &Connection,
    company: &str,
    sec: &ListedSecurity,
    name: &str,
) -> Result<Option<(TallyMasterRef, String)>> {
    let items = cache::read_stock_items(conn, company)?.0;
    for (col, ticker) in [("nse", sec.nse.as_deref()), ("bse", sec.bse.as_deref())] {
        let Some(t) = ticker.map(str::trim).filter(|t| !t.is_empty()) else { continue };
        // `col` is one of two constants, never caller input.
        let guid: Option<String> = conn
            .query_row(
                &format!(
                    "SELECT stock_item_guid FROM ca_stock_items WHERE company = ?1 AND upper(trim({col})) = upper(?2)"
                ),
                params![company, t],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(item) = guid.and_then(|g| items.iter().find(|i| i.guid == g)) {
            return Ok(Some((item.clone(), format!("its {} ticker is {t}", col.to_ascii_uppercase()))));
        }
    }
    let n = norm(name);
    Ok(items
        .into_iter()
        .find(|i| !n.is_empty() && norm(&i.name) == n)
        .map(|i| (i, "same name".to_string())))
}

/// Where a company's allotment books: an existing stock item, or one to create.
#[derive(Debug, Clone)]
pub enum StockTarget {
    Existing(TallyMasterRef),
    Create,
}

/// Settle a company's stock item from the user's choice (`Some(guid)` = that
/// existing item, `None` = create a new one named `new_name`) — a new listing
/// or a first FPO / OFS investment creates one, a pre-IPO off-market holding
/// uses the existing one. Refuses a GUID the company doesn't have and a
/// new name an existing item already carries.
pub fn resolve_stock_item(
    conn: &Connection,
    company: &str,
    sec: &ListedSecurity,
    choice: Option<&str>,
    new_name: &str,
) -> Result<StockTarget> {
    let label = cache::company_label(conn, company);
    let items = cache::read_stock_items(conn, company)?.0;
    match choice.map(str::trim).filter(|g| !g.is_empty()) {
        Some(guid) => items.into_iter().find(|i| i.guid == guid).map(StockTarget::Existing).ok_or_else(|| {
            Error::InvalidInput(format!("{label}: the chosen stock item isn't in Tally any more — refresh and choose again"))
        }),
        None => {
            let n = norm(new_name);
            if n.is_empty() {
                return Err(Error::InvalidInput(format!(
                    "{label}: enter the name of the new {} stock item",
                    symbol_of(sec).unwrap_or_default()
                )));
            }
            if let Some(i) = items.iter().find(|i| norm(&i.name) == n) {
                return Err(Error::InvalidInput(format!(
                    "{label}: a stock item named \"{}\" already exists — choose it instead of creating one",
                    i.name
                )));
            }
            Ok(StockTarget::Create)
        }
    }
}

/// Paid-from ledger suggestions for a company: the ledgers its earlier IPOs
/// were paid from (most used first), then those its rights issues were.
pub fn ledger_suggestions(conn: &Connection, company: &str) -> Result<Vec<CaSuggestion>> {
    let mut stmt = conn.prepare(
        "SELECT suspense_ledger_guid, suspense_ledger_name, COUNT(*) n FROM trade_groups
         WHERE company = ?1 AND source_kind = 'ipo' AND deleted = 0
           AND suspense_ledger_guid IS NOT NULL AND suspense_ledger_name IS NOT NULL
         GROUP BY 1, 2 ORDER BY n DESC LIMIT 3",
    )?;
    let mut out: Vec<CaSuggestion> = stmt
        .query_map([company], |r| {
            Ok(CaSuggestion { id: r.get(0)?, name: r.get(1)?, reason: "used on earlier IPOs".into() })
        })?
        .collect::<std::result::Result<_, _>>()?;
    for (id, name) in super::corporate_actions::previous_ledgers(conn, company, "rights")? {
        if !out.iter().any(|s| s.id == id) {
            out.push(CaSuggestion { id, name, reason: "used on earlier rights issues".into() });
        }
    }
    out.truncate(5);
    Ok(out)
}

/// Booked (not deleted) IPO allotments, newest first; of one ISIN when given.
pub fn allotments(conn: &Connection, isin: Option<&str>) -> Result<Vec<IpoAllotmentRow>> {
    let mut stmt = conn.prepare(
        "SELECT g.id, g.company, g.trade_date, l.symbol, l.isin, l.security_name, l.stock_item_guid,
                l.stock_item, g.godown_guid, g.godown, l.quantity, COALESCE(g.right_issue_rate, l.rate),
                l.amount, g.suspense_ledger_guid, g.suspense_ledger_name, g.tally_voucher_id
         FROM trade_groups g JOIN trade_lines l ON l.group_id = g.id
         WHERE g.source_kind = 'ipo' AND g.deleted = 0
           AND (?1 IS NULL OR upper(l.isin) = upper(?1))
         ORDER BY g.trade_date DESC, g.id DESC",
    )?;
    let rows = stmt.query_map([isin], |r| {
        Ok(IpoAllotmentRow {
            group_id: r.get(0)?,
            company: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            allotment_date: r.get(2)?,
            symbol: r.get(3)?,
            isin: r.get(4)?,
            security_name: r.get(5)?,
            stock_item_guid: r.get(6)?,
            stock_item: r.get(7)?,
            godown_guid: r.get(8)?,
            godown: r.get(9)?,
            qty: r.get(10)?,
            rate: r.get(11)?,
            amount: r.get(12)?,
            ledger_guid: r.get(13)?,
            ledger_name: r.get(14)?,
            tally_voucher_id: r.get(15)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Rupees with 2 decimals from a 1e-4-rupee rate.
fn rupees(rate: i64) -> String {
    let p = (rate + 50) / 100;
    format!("{}.{:02}", p / 100, p % 100)
}

/// Check an IPO's allotments before anything is written (or created in
/// Tally): every field present and sane, each company · demat once, nothing
/// already booked for it on that date (an FPO / OFS of the same security —
/// or a second OFS round — books here too, on another date), and the
/// company's routine Shares / ETF ledger set.
pub fn validate(conn: &Connection, sec: &ListedSecurity, rows: &[IpoAllotmentInput], today: NaiveDate) -> Result<()> {
    symbol_of(sec)?;
    if !crate::corporate_actions::isin::is_valid(&sec.isin) {
        return Err(Error::InvalidInput(format!("{:?} isn't a valid ISIN", sec.isin)));
    }
    if rows.is_empty() {
        return Err(Error::InvalidInput("enter at least one company's allotment".into()));
    }
    let mut seen = HashSet::new();
    for a in rows {
        let label = cache::company_label(conn, &a.company);
        if a.company.trim().is_empty() {
            return Err(Error::InvalidInput("choose the company of every allotment".into()));
        }
        if a.godown_guid.trim().is_empty() {
            return Err(Error::InvalidInput(format!("{label}: choose the demat (godown) the shares were allotted in")));
        }
        let godown = godown_name(conn, &a.company, &a.godown_guid)?
            .ok_or_else(|| Error::InvalidInput(format!("{label}: the demat isn't a godown of this company — refresh the list")))?;
        if !seen.insert((a.company.clone(), a.godown_guid.clone())) {
            return Err(Error::InvalidInput(format!("{label} · {godown} is entered twice")));
        }
        if a.qty <= 0 {
            return Err(Error::InvalidInput(format!("{label} · {godown}: enter the shares allotted")));
        }
        if a.rate <= 0 {
            return Err(Error::InvalidInput(format!("{label} · {godown}: enter the allotment price")));
        }
        if a.allotment_date > today {
            return Err(Error::InvalidInput(format!("{label} · {godown}: the allotment date is in the future")));
        }
        if a.ledger_guid.trim().is_empty() || cache::ledger_name(conn, &a.ledger_guid)?.is_none() {
            return Err(Error::InvalidInput(format!("{label} · {godown}: choose the ledger the IPO was paid from")));
        }
        let missing = super::corporate_actions::routine_missing(conn, "ipo", Some(&sec.isin), &a.company)?;
        if let Some(m) = missing.first() {
            return Err(Error::InvalidInput(format!("{label}: set {m} first")));
        }
        let dup: Option<i64> = conn
            .query_row(
                "SELECT g.id FROM trade_groups g JOIN trade_lines l ON l.group_id = g.id
                 WHERE g.source_kind = 'ipo' AND g.deleted = 0 AND g.company = ?1 AND g.godown_guid = ?2
                   AND upper(l.isin) = upper(?3) AND g.trade_date = ?4 LIMIT 1",
                params![a.company, a.godown_guid, sec.isin, a.allotment_date],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = dup {
            return Err(Error::InvalidInput(format!(
                "{label} · {godown}: an allotment of this security on that date is already booked (trade group #{id}) — delete that one first to re-enter it"
            )));
        }
    }
    Ok(())
}

fn godown_name(conn: &Connection, company: &str, guid: &str) -> Result<Option<String>> {
    Ok(cache::read_godowns(conn, company)?.0.into_iter().find(|g| g.guid == guid).map(|g| g.name))
}

/// Book an IPO: one trade group per allotment, under one `trade_imports` row.
/// `items[i]` is the stock item (GUID, name) allotment `i` books to. Returns
/// the number of groups created.
pub fn create(
    conn: &mut Connection,
    sec: &ListedSecurity,
    rows: &[IpoAllotmentInput],
    items: &[(String, String)],
    today: NaiveDate,
) -> Result<usize> {
    validate(conn, sec, rows, today)?;
    if items.len() != rows.len() {
        return Err(Error::InvalidInput("every allotment needs its stock item".into()));
    }
    let symbol = symbol_of(sec)?;
    let routines = super::corporate_actions::routine(conn)?;
    let etf = crate::trades::matching::is_etf(Some(&sec.isin), &symbol, Some(&sec.name));
    let isin = sec.isin.trim().to_ascii_uppercase();

    let tx = conn.transaction()?;
    let runs: i64 = tx.query_row(
        "SELECT COUNT(*) FROM trade_imports WHERE file_hash LIKE ?1",
        [format!("ipo:{isin}:%")],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO trade_imports (file_name, file_hash, broker, group_count) VALUES (?1, ?2, ?3, ?4)",
        params![
            format!("IPO allotment · {symbol} · {}", sec.name),
            format!("ipo:{isin}:{}", runs + 1),
            IPO_BROKER,
            rows.len() as i64
        ],
    )?;
    let import_id = tx.last_insert_rowid();

    for (a, (item_guid, item)) in rows.iter().zip(items) {
        let r = routines.get(&a.company);
        let rl = |field: &str| r.and_then(|m| m.get(field)).map(|x| (x.id.clone(), x.name.clone()));
        let (shares_g, shares_n) = if etf { (None, None) } else { rl("sharesLedger").unzip() };
        let (etf_g, etf_n) = if etf { rl("etfLedger").unzip() } else { (None, None) };
        let godown = godown_name(&tx, &a.company, &a.godown_guid)?.unwrap_or_default();
        let ledger = cache::ledger_name(&tx, &a.ledger_guid)?.unwrap_or_default();
        let investor = cache::company_label(&tx, &a.company);
        let amount = (a.qty * a.rate + 50) / 100;
        let narration = format!(
            "IPO allotment — {symbol} ({}): {} shares @ ₹{} (allotted {})",
            sec.name,
            a.qty,
            rupees(a.rate),
            a.allotment_date.format("%d-%m-%Y")
        );
        tx.execute(
            "INSERT INTO trade_groups
                (import_id, broker, investor, demat, trade_date, contract_no, source_kind, company,
                 shares_ledger_guid, shares_ledger_name, etf_ledger_guid, etf_ledger_name,
                 right_issue_rate, suspense_ledger_guid, suspense_ledger_name,
                 godown_guid, godown, narration)
             VALUES (?1,?2,?3,?4,?5,NULL,'ipo',?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![
                import_id,
                IPO_BROKER,
                investor,
                godown,
                a.allotment_date,
                a.company,
                shares_g,
                shares_n,
                etf_g,
                etf_n,
                a.rate,
                a.ledger_guid,
                ledger,
                a.godown_guid,
                godown,
                narration,
            ],
        )?;
        let group_id = tx.last_insert_rowid();
        let key = crate::trades::dedupe_key(IPO_BROKER, Some(&a.godown_guid), &a.company, Some(&isin), &symbol, a.allotment_date);
        tx.execute(
            "INSERT INTO trade_lines
                (group_id, isin, symbol, security_name, action, corporate_action,
                 quantity, rate, amount, exchange, order_no, trade_ref, stock_item, dedupe_key,
                 stock_item_guid)
             VALUES (?1,?2,?3,?4,'corporateAction','IPO',?5,?6,?7,?8,NULL,NULL,?9,?10,?11)",
            params![
                group_id,
                isin,
                symbol,
                sec.name,
                a.qty,
                a.rate,
                amount,
                if sec.nse.is_some() { "NSE" } else { "BSE" },
                item,
                key,
                item_guid,
            ],
        )?;
    }
    tx.commit()?;
    Ok(rows.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;
    use crate::db::store::set_setting;

    fn sec() -> ListedSecurity {
        ListedSecurity {
            isin: "INE002A01018".into(),
            name: "Reliance Industries Limited".into(),
            nse: Some("RELIANCE".into()),
            bse: Some("RELIANCE".into()),
            bse_code: Some("500325".into()),
            sme: false,
        }
    }

    fn seed(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO tally_godowns (guid, company, name, fetched_at) VALUES ('gd-z', 'A', 'Zerodha', datetime('now'));
             INSERT INTO tally_ledgers (guid, company, name, parent, is_bank, is_od, is_cash, fetched_at)
                VALUES ('l-hdfc', 'A', 'HDFC Bank', 'Bank Accounts', 1, 0, 0, datetime('now'));
             INSERT INTO tally_stock_items (guid, company, name, parent, fetched_at)
                VALUES ('si-rel', 'A', 'Reliance Inds', 'Shares', datetime('now'));
             INSERT INTO ca_stock_items (company, stock_item_guid, stock_item, nse, bse, status)
                VALUES ('A', 'si-rel', 'Reliance Inds', 'RELIANCE', NULL, 'ok');",
        )
        .unwrap();
    }

    fn row(qty: i64) -> IpoAllotmentInput {
        IpoAllotmentInput {
            company: "A".into(),
            godown_guid: "gd-z".into(),
            allotment_date: "2026-10-10".parse().unwrap(),
            qty,
            rate: 720_000,
            ledger_guid: "l-hdfc".into(),
        }
    }

    #[test]
    fn finds_the_stock_item_by_ticker_then_name() {
        let conn = open_in_memory().unwrap();
        seed(&conn);
        let (item, why) = find_stock_item(&conn, "A", &sec(), "Something Else").unwrap().unwrap();
        assert_eq!((item.guid.as_str(), why.as_str()), ("si-rel", "its NSE ticker is RELIANCE"));
        let mut other = sec();
        other.nse = Some("NEWCO".into());
        other.bse = None;
        assert!(find_stock_item(&conn, "A", &other, "New Co Ltd.").unwrap().is_none());
        assert_eq!(find_stock_item(&conn, "A", &other, "reliance  inds").unwrap().unwrap().1, "same name");
    }

    #[test]
    fn books_an_allotment_like_a_rights_issue_and_refuses_a_second() {
        let mut conn = open_in_memory().unwrap();
        seed(&conn);
        let today: NaiveDate = "2026-10-17".parse().unwrap();
        let items = vec![("si-rel".to_string(), "Reliance Inds".to_string())];
        // No routine Shares ledger yet.
        let err = create(&mut conn, &sec(), &[row(50)], &items, today).unwrap_err().to_string();
        assert!(err.contains("routine Shares"), "{err}");
        set_setting(&conn, crate::trades::classify::ROUTINE_SETTING_KEY, r#"{"A":{"sharesLedger":{"id":"g-sh","name":"Shares"}}}"#)
            .unwrap();
        assert!(create(&mut conn, &sec(), &[row(0)], &items, today).is_err());
        assert_eq!(create(&mut conn, &sec(), &[row(50)], &items, today).unwrap(), 1);

        let booked = allotments(&conn, Some("ine002a01018")).unwrap();
        assert_eq!(booked.len(), 1);
        let g = crate::db::trades::group_row(&conn, booked[0].group_id).unwrap().unwrap();
        assert_eq!(g.source_kind, "ipo");
        assert_eq!(g.right_issue_rate, Some(720_000));
        assert_eq!(g.suspense_ledger_name.as_deref(), Some("HDFC Bank"));
        assert_eq!(g.shares_ledger_name.as_deref(), Some("Shares"));
        assert_eq!(g.godown.as_deref(), Some("Zerodha"));
        assert_eq!((g.trades[0].quantity, g.trades[0].amount), (50, 360_000));
        assert!(crate::trades::is_ipo_line(&g.trades[0].action, g.trades[0].corporate_action.as_deref()));
        assert!(g.narration.unwrap().contains("50 shares @ ₹72.00"));
        assert_eq!(booked[0].ledger_name.as_deref(), Some("HDFC Bank"));

        // The same company · demat again is refused until the first is deleted.
        let err = create(&mut conn, &sec(), &[row(10)], &items, today).unwrap_err().to_string();
        assert!(err.contains("already booked"), "{err}");
        crate::db::trades::delete_group(&conn, booked[0].group_id, "wrong qty").unwrap();
        assert_eq!(create(&mut conn, &sec(), &[row(10)], &items, today).unwrap(), 1);

        // A future date is refused.
        let mut fut = row(5);
        fut.allotment_date = "2026-11-01".parse().unwrap();
        assert!(validate(&conn, &sec(), &[fut], today).unwrap_err().to_string().contains("future"));
        assert_eq!(rupees(720_000), "72.00");
        assert_eq!(rupees(1_234_567), "123.46");
    }

    #[test]
    fn the_stock_item_is_the_users_choice_existing_or_new() {
        let conn = open_in_memory().unwrap();
        seed(&conn);
        let r = |choice: Option<&str>, name: &str| resolve_stock_item(&conn, "A", &sec(), choice, name);
        assert!(matches!(r(Some("si-rel"), "").unwrap(), StockTarget::Existing(i) if i.guid == "si-rel"));
        assert!(r(Some("si-gone"), "").unwrap_err().to_string().contains("isn't in Tally"));
        // A first FPO investment creates a new item; an existing name is refused.
        assert!(matches!(r(None, "Reliance Industries Ltd.").unwrap(), StockTarget::Create));
        assert!(r(None, "reliance  INDS").unwrap_err().to_string().contains("already exists"));
        assert!(r(None, " ").is_err());
    }

    #[test]
    fn a_later_offer_of_the_same_security_books_on_another_date() {
        // An FPO / OFS of a security already allotted (or a second OFS round)
        // books here too: the same company · demat may recur on another date.
        let mut conn = open_in_memory().unwrap();
        seed(&conn);
        set_setting(&conn, crate::trades::classify::ROUTINE_SETTING_KEY, r#"{"A":{"sharesLedger":{"id":"g-sh","name":"Shares"}}}"#)
            .unwrap();
        let today: NaiveDate = "2026-10-17".parse().unwrap();
        let items = vec![("si-rel".to_string(), "Reliance Inds".to_string())];
        assert_eq!(create(&mut conn, &sec(), &[row(5)], &items, today).unwrap(), 1);
        let mut later = row(5);
        later.allotment_date = "2026-10-15".parse().unwrap();
        assert_eq!(create(&mut conn, &sec(), &[later], &items, today).unwrap(), 1);
        assert_eq!(allotments(&conn, None).unwrap().len(), 2);
    }

}
