//! Off-market trades and gifts (Corporate Actions → Off-market & gifts),
//! entered by hand — no contract note exists for either.
//!
//! - An **off-market trade** is an ordinary trade group (`source_kind =
//!   'offMarket'`, broker [`OFFMARKET_BROKER`]): plain buy / sell lines and
//!   whatever charges it carried (stamp duty, DP charges …), the party side
//!   the ledger it was paid from / received in. It books exactly like a
//!   contract note — FIFO, charges folded into cost, a capital-gains voucher
//!   on a sell.
//! - A **gift** (`source_kind = 'gift'`, broker [`GIFT_BROKER`]) is booked
//!   against the gift ledger the user picks (`suspense_ledger_*`): a gift
//!   **given** is one `sell` line labelled `GIFT` (FIFO draws the shares out
//!   at cost — no sale, no capital gain); a gift **received** is one
//!   `corporateAction` line labelled `GIFT` per donor lot — its `trade_ref`
//!   the donor's batch (`"{YYYYMMDD} {Pur|Bonus|…}"`), its `amount` the lot's
//!   cost — received into `"{donor batch} {YYYYMMDD} Gift"`
//!   (`trades::gift_batch_name`), so the donor's acquisition date (and so the
//!   holding period) carries over.
//!
//! The ledgers are the user's choice on the form; the default Shares / ETF
//! (+ STCG / LTCG and the capitalise-deductible ledger on an off-market sell)
//! come from Settings → Trade defaults. Who the shares came from / went
//! to is kept in `trade_groups.counterparty`. The learner skips these groups
//! (`trades::classify::is_corporate_action_source`).

use std::collections::HashMap;

use chrono::NaiveDate;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::db::cache;
use crate::error::{Error, Result};
use crate::models::{
    CaSuggestion, CreateGiftArgs, CreateOffMarketArgs, OffMarketRow, OffMarketSuggestions,
};

pub const OFFMARKET_BROKER: &str = "offmarket";
pub const GIFT_BROKER: &str = "gift";

/// What a trade line needs to know about the stock item it books to.
#[derive(Debug, Clone)]
struct Security {
    item: String,
    symbol: String,
    isin: Option<String>,
    etf: bool,
}

/// The stock item (of `company`) a line books to, with its ticker / ISIN from
/// Stock mapping when known (the symbol else the item's name).
fn security(conn: &Connection, company: &str, guid: &str) -> Result<Security> {
    let label = cache::company_label(conn, company);
    let item = cache::read_stock_items(conn, company)?
        .0
        .into_iter()
        .find(|i| i.guid == guid)
        .ok_or_else(|| Error::InvalidInput(format!("{label}: choose the stock item (refresh the list if it's new)")))?;
    let mapped: Option<(Option<String>, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT m.nse, m.bse, s.isin FROM ca_stock_items m LEFT JOIN ca_stocks s ON s.security = m.security
             WHERE m.company = ?1 AND m.stock_item_guid = ?2",
            params![company, guid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (nse, bse, isin) = mapped.unwrap_or_default();
    let blank = |s: Option<String>| s.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
    let isin = blank(isin);
    let symbol = blank(nse).or(blank(bse)).unwrap_or_else(|| item.name.clone());
    let etf = item.roles.iter().any(|r| r == crate::group_roles::ETF)
        || crate::trades::matching::is_etf(isin.as_deref(), &symbol, Some(&item.name));
    Ok(Security { item: item.name, symbol, isin, etf })
}

fn godown_name(conn: &Connection, company: &str, guid: &str) -> Result<Option<String>> {
    Ok(cache::read_godowns(conn, company)?.0.into_iter().find(|g| g.guid == guid).map(|g| g.name))
}

fn ledger(conn: &Connection, guid: &str, what: &str) -> Result<String> {
    let g = guid.trim();
    if g.is_empty() {
        return Err(Error::InvalidInput(format!("choose {what}")));
    }
    cache::ledger_name(conn, g)?
        .ok_or_else(|| Error::InvalidInput(format!("{what}: the ledger isn't in Tally any more — refresh and choose again")))
}

fn trimmed(s: &Option<String>) -> Option<String> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// The company, demat, date and counterparty every entry needs. Returns the
/// godown's name.
fn validate_common(
    conn: &Connection,
    company: &str,
    godown_guid: &str,
    date: NaiveDate,
    today: NaiveDate,
    counterparty: &str,
) -> Result<String> {
    if company.trim().is_empty() {
        return Err(Error::InvalidInput("choose the company".into()));
    }
    let label = cache::company_label(conn, company);
    if godown_guid.trim().is_empty() {
        return Err(Error::InvalidInput(format!("{label}: choose the demat (godown)")));
    }
    let godown = godown_name(conn, company, godown_guid)?
        .ok_or_else(|| Error::InvalidInput(format!("{label}: the demat isn't a godown of this company — refresh the list")))?;
    if date > today {
        return Err(Error::InvalidInput(format!("{label}: the date is in the future")));
    }
    if counterparty.trim().is_empty() {
        return Err(Error::InvalidInput(format!("{label}: enter who the shares were transferred with")));
    }
    Ok(godown)
}

/// The default ledgers (Settings → Trade defaults) a company's entry
/// needs: Shares / ETF for its stock, plus STCG / LTCG on a sale and the
/// ledger to capitalise deductible expenses when a sale carries any.
fn routine_ledgers(
    conn: &Connection,
    company: &str,
    etf: (bool, bool),
    sells: bool,
    deductible: bool,
) -> Result<HashMap<&'static str, (String, String)>> {
    let routines = super::corporate_actions::routine(conn)?;
    let set = routines.get(company);
    let mut need: Vec<(&'static str, &str)> = Vec::new();
    if etf.0 {
        need.push(("sharesLedger", "Shares"));
    }
    if etf.1 {
        need.push(("etfLedger", "ETF"));
    }
    if sells {
        need.extend([("stcgLedger", "STCG"), ("ltcgLedger", "LTCG")]);
        if deductible {
            need.push(("deductibleCapLedger", "capitalise-deductible-expenses"));
        }
    }
    let mut out = HashMap::new();
    for (field, label) in need {
        match set.and_then(|m| m.get(field)) {
            Some(r) => {
                out.insert(field, (r.id.clone(), r.name.clone()));
            }
            None => {
                return Err(Error::InvalidInput(format!(
                    "{}: set the company's default {label} ledger first (Settings → Trade defaults)",
                    cache::company_label(conn, company)
                )))
            }
        }
    }
    Ok(out)
}

/// One `trade_imports` row per entry (`offmarket:{n}` / `gift:{n}`).
fn import_row(tx: &Transaction, kind: &str, broker: &str, name: &str) -> Result<i64> {
    let runs: i64 =
        tx.query_row("SELECT COUNT(*) FROM trade_imports WHERE file_hash LIKE ?1", [format!("{kind}:%")], |r| r.get(0))?;
    tx.execute(
        "INSERT INTO trade_imports (file_name, file_hash, broker, group_count) VALUES (?1, ?2, ?3, 1)",
        params![name, format!("{kind}:{}", runs + 1), broker],
    )?;
    Ok(tx.last_insert_rowid())
}

/// Book an off-market trade: one trade group, its lines and charges. Returns
/// the group id.
pub fn create_trade(conn: &mut Connection, a: &CreateOffMarketArgs, today: NaiveDate) -> Result<i64> {
    let godown = validate_common(conn, &a.company, &a.godown_guid, a.trade_date, today, &a.counterparty)?;
    let label = cache::company_label(conn, &a.company);
    let party = ledger(conn, &a.party_ledger_guid, "the ledger it was paid from / received in")?;
    if a.lines.is_empty() {
        return Err(Error::InvalidInput(format!("{label}: enter at least one share bought or sold")));
    }
    let mut lines = Vec::new();
    for l in &a.lines {
        if !matches!(l.action.as_str(), "buy" | "sell") {
            return Err(Error::InvalidInput(format!("{:?} isn't buy or sell", l.action)));
        }
        let sec = security(conn, &a.company, &l.stock_item_guid)?;
        if l.qty <= 0 || l.rate <= 0 {
            return Err(Error::InvalidInput(format!("{}: enter the quantity and the rate", sec.item)));
        }
        lines.push((l, sec));
    }
    let mut charges = Vec::new();
    for c in &a.charges {
        let name = c.name.trim();
        if name.is_empty() || c.amount == 0 {
            return Err(Error::InvalidInput("every charge needs a description and an amount".into()));
        }
        if !crate::trades::classify::CHARGE_KINDS.iter().any(|(k, _)| *k == c.kind) {
            return Err(Error::InvalidInput(format!("unknown charge kind {:?}", c.kind)));
        }
        let l = ledger(conn, &c.ledger_guid, &format!("the expense ledger of the {name} charge"))?;
        charges.push((c, name.to_string(), l, super::trades::deductible_default(conn, &c.kind)?));
    }
    let sells = lines.iter().any(|(l, _)| l.action == "sell");
    let routine = routine_ledgers(
        conn,
        &a.company,
        (lines.iter().any(|(_, s)| !s.etf), lines.iter().any(|(_, s)| s.etf)),
        sells,
        charges.iter().any(|c| c.3),
    )?;
    let rl = |f: &str| routine.get(f).cloned().unzip();

    let amount = |qty: i64, rate: i64| (qty * rate + 50) / 100;
    let traded: i64 =
        lines.iter().map(|(l, _)| if l.action == "sell" { 1 } else { -1 } * amount(l.qty, l.rate)).sum();
    let net = traded - charges.iter().map(|c| c.0.amount).sum::<i64>();
    let counterparty = a.counterparty.trim();
    let reference = trimmed(&a.reference);
    let narration = trimmed(&a.narration).unwrap_or_else(|| {
        let mut parts: Vec<String> = Vec::new();
        for (l, s) in &lines {
            let verb = if l.action == "buy" { "Buy" } else { "Sell" };
            parts.push(format!("{verb} {} {}", l.qty, s.symbol));
        }
        let with = match (lines.iter().any(|(l, _)| l.action == "buy"), sells) {
            (true, false) => format!("bought from {counterparty}"),
            (false, true) => format!("sold to {counterparty}"),
            _ => format!("with {counterparty}"),
        };
        let r = reference.as_deref().map(|r| format!(" ({r})")).unwrap_or_default();
        format!("Off-market trade {with}: {}{r}", parts.join(", "))
    });

    let (shares_g, shares_n) = rl("sharesLedger");
    let (etf_g, etf_n) = rl("etfLedger");
    let (stcg_g, stcg_n) = rl("stcgLedger");
    let (ltcg_g, ltcg_n) = rl("ltcgLedger");
    let (cap_g, cap_n) = rl("deductibleCapLedger");
    let tx = conn.transaction()?;
    let import_id = import_row(&tx, "offmarket", OFFMARKET_BROKER, &format!("Off-market trade · {counterparty}"))?;
    tx.execute(
        "INSERT INTO trade_groups
            (import_id, broker, investor, demat, trade_date, contract_no, source_kind, company,
             broker_ledger_guid, broker_ledger_name, shares_ledger_guid, shares_ledger_name,
             etf_ledger_guid, etf_ledger_name, stcg_ledger_guid, stcg_ledger_name,
             ltcg_ledger_guid, ltcg_ledger_name, capital_ledger_guid, capital_ledger_name,
             godown_guid, godown, narration, net_obligation, counterparty)
         VALUES (?1,?2,?3,?4,?5,?6,'offMarket',?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24)",
        params![
            import_id,
            OFFMARKET_BROKER,
            label,
            godown,
            a.trade_date,
            reference,
            a.company,
            a.party_ledger_guid.trim(),
            party,
            shares_g,
            shares_n,
            etf_g,
            etf_n,
            stcg_g,
            stcg_n,
            ltcg_g,
            ltcg_n,
            cap_g,
            cap_n,
            a.godown_guid,
            godown,
            narration,
            net,
            counterparty,
        ],
    )?;
    let group_id = tx.last_insert_rowid();
    for (l, s) in &lines {
        let key = crate::trades::dedupe_key(
            OFFMARKET_BROKER,
            Some(&a.godown_guid),
            &a.company,
            s.isin.as_deref(),
            &s.symbol,
            a.trade_date,
        );
        tx.execute(
            "INSERT INTO trade_lines
                (group_id, isin, symbol, security_name, action, corporate_action,
                 quantity, rate, amount, exchange, order_no, trade_ref, stock_item, dedupe_key,
                 stock_item_guid)
             VALUES (?1,?2,?3,?4,?5,NULL,?6,?7,?8,NULL,NULL,NULL,?9,?10,?11)",
            params![
                group_id,
                s.isin,
                s.symbol,
                s.item,
                l.action,
                l.qty,
                l.rate,
                amount(l.qty, l.rate),
                s.item,
                key,
                l.stock_item_guid,
            ],
        )?;
    }
    for (c, name, ledger_name, deductible) in &charges {
        tx.execute(
            "INSERT INTO trade_charges
                (group_id, kind, name, amount, ledger_guid, ledger_name, deductible, split_method, split_custom)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,NULL)",
            params![
                group_id,
                c.kind,
                name,
                c.amount,
                c.ledger_guid.trim(),
                ledger_name,
                *deductible as i64,
                crate::trades::charge_split_default(&c.kind),
            ],
        )?;
    }
    tx.commit()?;
    Ok(group_id)
}

/// Book a gift given (`direction = "out"`, a quantity drawn FIFO) or received
/// (`"in"`, the donor's lots). Returns the group id.
pub fn create_gift(conn: &mut Connection, a: &CreateGiftArgs, today: NaiveDate) -> Result<i64> {
    let inbound = match a.direction.as_str() {
        "in" => true,
        "out" => false,
        d => return Err(Error::InvalidInput(format!("{d:?} isn't a gift direction (in / out)"))),
    };
    let godown = validate_common(conn, &a.company, &a.godown_guid, a.gift_date, today, &a.counterparty)?;
    let label = cache::company_label(conn, &a.company);
    let gift_ledger = ledger(
        conn,
        &a.ledger_guid,
        if inbound { "the ledger the gift received is credited to" } else { "the ledger the gift given is debited to" },
    )?;
    let sec = security(conn, &a.company, &a.stock_item_guid)?;

    // (qty, cost paise, donor batch) per line.
    let mut lots: Vec<(i64, i64, Option<String>)> = Vec::new();
    if inbound {
        if a.lots.is_empty() {
            return Err(Error::InvalidInput(format!("{label}: enter the donor's lots (acquired on, quantity, cost)")));
        }
        for l in &a.lots {
            let kind = l.label.trim();
            let kind = if kind.is_empty() { "Pur" } else { kind };
            if l.qty <= 0 || l.cost < 0 {
                return Err(Error::InvalidInput(format!("{}: every lot needs a quantity and a cost (0 for bonus shares)", sec.item)));
            }
            if l.acquired > a.gift_date {
                return Err(Error::InvalidInput(format!("{}: a lot is acquired after the gift date", sec.item)));
            }
            lots.push((l.qty, l.cost, Some(format!("{} {kind}", l.acquired.format("%Y%m%d")))));
        }
    } else {
        if a.qty <= 0 {
            return Err(Error::InvalidInput(format!("{}: enter the shares gifted", sec.item)));
        }
        lots.push((a.qty, 0, None));
    }
    let routine = routine_ledgers(conn, &a.company, (!sec.etf, sec.etf), false, false)?;
    let (shares_g, shares_n) = routine.get("sharesLedger").cloned().unzip();
    let (etf_g, etf_n) = routine.get("etfLedger").cloned().unzip();

    let qty: i64 = lots.iter().map(|l| l.0).sum();
    let counterparty = a.counterparty.trim();
    let reference = trimmed(&a.reference);
    let narration = trimmed(&a.narration).unwrap_or_else(|| {
        let r = reference.as_deref().map(|r| format!(" ({r})")).unwrap_or_default();
        if inbound {
            format!("{qty} shares of {} received as gift from {counterparty}{r}", sec.symbol)
        } else {
            format!("{qty} shares of {} gifted to {counterparty}{r}", sec.symbol)
        }
    });
    let action = if inbound { "corporateAction" } else { "sell" };

    let tx = conn.transaction()?;
    let import_id = import_row(
        &tx,
        GIFT_BROKER,
        GIFT_BROKER,
        &format!("Gift {} · {counterparty}", if inbound { "received from" } else { "given to" }),
    )?;
    tx.execute(
        "INSERT INTO trade_groups
            (import_id, broker, investor, demat, trade_date, contract_no, source_kind, company,
             shares_ledger_guid, shares_ledger_name, etf_ledger_guid, etf_ledger_name,
             suspense_ledger_guid, suspense_ledger_name, godown_guid, godown, narration, counterparty)
         VALUES (?1,?2,?3,?4,?5,?6,'gift',?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
        params![
            import_id,
            GIFT_BROKER,
            label,
            godown,
            a.gift_date,
            reference,
            a.company,
            shares_g,
            shares_n,
            etf_g,
            etf_n,
            a.ledger_guid.trim(),
            gift_ledger,
            a.godown_guid,
            godown,
            narration,
            counterparty,
        ],
    )?;
    let group_id = tx.last_insert_rowid();
    let key =
        crate::trades::dedupe_key(GIFT_BROKER, Some(&a.godown_guid), &a.company, sec.isin.as_deref(), &sec.symbol, a.gift_date);
    for (qty, cost, donor_batch) in &lots {
        tx.execute(
            "INSERT INTO trade_lines
                (group_id, isin, symbol, security_name, action, corporate_action,
                 quantity, rate, amount, exchange, order_no, trade_ref, stock_item, dedupe_key,
                 stock_item_guid)
             VALUES (?1,?2,?3,?4,?5,'GIFT',?6,?7,?8,NULL,NULL,?9,?10,?11,?12)",
            params![
                group_id,
                sec.isin,
                sec.symbol,
                sec.item,
                action,
                qty,
                cost * 100 / qty, // 1e-4 rupees per share
                cost,
                donor_batch,
                sec.item,
                key,
                a.stock_item_guid,
            ],
        )?;
    }
    tx.commit()?;
    Ok(group_id)
}

/// Booked (not deleted) off-market trades and gifts, newest first.
pub fn entries(conn: &Connection) -> Result<Vec<OffMarketRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, counterparty FROM trade_groups
         WHERE source_kind IN ('offMarket', 'gift') AND deleted = 0
         ORDER BY trade_date DESC, id DESC",
    )?;
    let ids: Vec<(i64, Option<String>)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, counterparty) in ids {
        let Some(g) = super::trades::group_row(conn, id)? else { continue };
        let kind = match crate::trades::classify::group_kind(&g) {
            k @ ("giftIn" | "giftOut") => k,
            _ => "offMarket",
        };
        let mut parts: Vec<(String, String, i64)> = Vec::new();
        for t in &g.trades {
            let verb = match (kind, t.action.as_str()) {
                ("giftIn", _) => "Received",
                ("giftOut", _) => "Gave",
                (_, "buy") => "Buy",
                _ => "Sell",
            };
            match parts.iter_mut().find(|(v, s, _)| v == verb && *s == t.stock_item) {
                Some(p) => p.2 += t.quantity,
                None => parts.push((verb.to_string(), t.stock_item.clone(), t.quantity)),
            }
        }
        let summary = parts.iter().map(|(v, s, q)| format!("{v} {q} {s}")).collect::<Vec<_>>().join(", ");
        let (ledger_guid, ledger_name) = if kind == "offMarket" {
            (g.broker_ledger_guid.clone(), g.broker_ledger_name.clone())
        } else {
            (g.suspense_ledger_guid.clone(), g.suspense_ledger_name.clone())
        };
        out.push(OffMarketRow {
            group_id: g.id,
            kind: kind.into(),
            company: g.company.clone().unwrap_or_default(),
            date: g.trade_date,
            counterparty,
            reference: g.contract_no.clone(),
            godown: g.godown.clone(),
            summary,
            qty: g.trades.iter().map(|t| t.quantity).sum(),
            // Trades: the traded value; a gift received: the donor's cost; a
            // gift given: its cost is only known from the FIFO replay.
            amount: (kind != "giftOut").then(|| g.trades.iter().map(|t| t.amount).sum()),
            charges: g.charges.iter().map(|c| c.amount).sum(),
            ledger_guid,
            ledger_name,
            tally_voucher_id: g.tally_voucher_id.clone(),
        });
    }
    Ok(out)
}

fn suggest(conn: &Connection, sql: &str, company: &str, reason: &str) -> Result<Vec<CaSuggestion>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([company], |r| Ok(CaSuggestion { id: r.get(0)?, name: r.get(1)?, reason: reason.into() }))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The form's ledger suggestions for a company: the ledgers its earlier
/// off-market trades / gifts used (most used first), and per charge kind the
/// expense ledger its trades' charges of that kind book to.
pub fn suggestions(conn: &Connection, company: &str) -> Result<OffMarketSuggestions> {
    let party = suggest(
        conn,
        "SELECT broker_ledger_guid, broker_ledger_name, COUNT(*) n FROM trade_groups
         WHERE company = ?1 AND source_kind = 'offMarket' AND deleted = 0
           AND broker_ledger_guid IS NOT NULL AND broker_ledger_name IS NOT NULL
         GROUP BY 1, 2 ORDER BY n DESC LIMIT 3",
        company,
        "used on earlier off-market trades",
    )?;
    let gift = |action: &str, reason: &str| {
        suggest(
            conn,
            &format!(
                "SELECT g.suspense_ledger_guid, g.suspense_ledger_name, COUNT(DISTINCT g.id) n
                 FROM trade_groups g JOIN trade_lines l ON l.group_id = g.id
                 WHERE g.company = ?1 AND g.source_kind = 'gift' AND g.deleted = 0 AND l.action = '{action}'
                   AND g.suspense_ledger_guid IS NOT NULL AND g.suspense_ledger_name IS NOT NULL
                 GROUP BY 1, 2 ORDER BY n DESC LIMIT 3"
            ),
            company,
            reason,
        )
    };
    let gift_in = gift("corporateAction", "used on earlier gifts received")?;
    let gift_out = gift("sell", "used on earlier gifts given")?;

    let mut stmt = conn.prepare(
        "SELECT c.kind, c.ledger_guid, c.ledger_name, COUNT(*) n FROM trade_charges c
         JOIN trade_groups g ON g.id = c.group_id
         WHERE g.company = ?1 AND g.deleted = 0 AND c.ledger_guid IS NOT NULL AND c.ledger_name IS NOT NULL
         GROUP BY 1, 2, 3 ORDER BY n DESC",
    )?;
    let rows = stmt.query_map([company], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    let mut charges: HashMap<String, Vec<CaSuggestion>> = HashMap::new();
    for row in rows {
        let (kind, id, name) = row?;
        let v = charges.entry(kind).or_default();
        if v.len() < 3 {
            v.push(CaSuggestion { id, name, reason: "used for this charge on earlier trades".into() });
        }
    }
    Ok(OffMarketSuggestions { party, gift_in, gift_out, charges })
}

#[cfg(test)]
// Paise literals are written rupees_paise (e.g. 12_000_00 = ₹12,000.00).
#[allow(clippy::inconsistent_digit_grouping)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;
    use crate::db::store::set_setting;
    use crate::models::{GiftLotInput, OffMarketChargeInput, OffMarketLineInput};

    fn seed(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO tally_godowns (guid, company, name, fetched_at) VALUES ('gd-nj', 'A', 'NJ India Invest Pvt Ltd', datetime('now'));
             INSERT INTO tally_ledgers (guid, company, name, parent, is_bank, is_od, is_cash, fetched_at) VALUES
                ('l-hdfc', 'A', 'HDFC Bank', 'Bank Accounts', 1, 0, 0, datetime('now')),
                ('l-stamp', 'A', 'Exps - Stamp Duty', 'Indirect Expenses', 0, 0, 0, datetime('now')),
                ('l-gin', 'A', 'Inc - Gifts Received', 'Indirect Incomes', 0, 0, 0, datetime('now')),
                ('l-gout', 'A', 'Gift (Shares) Given to Family', 'Indirect Expenses', 0, 0, 0, datetime('now'));
             INSERT INTO tally_stock_items (guid, company, name, parent, fetched_at)
                VALUES ('si-rel', 'A', 'Reliance Industries Ltd.', 'Shares', datetime('now'));
             INSERT INTO ca_stock_items (company, stock_item_guid, stock_item, nse, bse, security, status)
                VALUES ('A', 'si-rel', 'Reliance Industries Ltd.', 'RELIANCE', NULL, 'NSE:RELIANCE', 'ok');
             INSERT INTO ca_stocks (security, exchange, symbol, isin) VALUES ('NSE:RELIANCE', 'NSE', 'RELIANCE', 'INE002A01018');",
        )
        .unwrap();
        set_setting(
            conn,
            crate::trades::classify::ROUTINE_SETTING_KEY,
            r#"{"A":{"sharesLedger":{"id":"g-sh","name":"Shares"},"stcgLedger":{"id":"g-st","name":"STCG"},
                "ltcgLedger":{"id":"g-lt","name":"LTCG"},"deductibleCapLedger":{"id":"g-cap","name":"Capitalised Exps"}}}"#,
        )
        .unwrap();
    }

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    fn trade(action: &str) -> CreateOffMarketArgs {
        CreateOffMarketArgs {
            company: "A".into(),
            godown_guid: "gd-nj".into(),
            trade_date: d("2026-10-10"),
            counterparty: "Vijay Desai".into(),
            reference: Some("DIS 2380580".into()),
            party_ledger_guid: "l-hdfc".into(),
            narration: None,
            lines: vec![OffMarketLineInput { stock_item_guid: "si-rel".into(), action: action.into(), qty: 10, rate: 1_200_0000 }],
            charges: vec![OffMarketChargeInput {
                kind: "stampDuty".into(),
                name: "Stamp duty".into(),
                amount: 1_800,
                ledger_guid: "l-stamp".into(),
            }],
        }
    }

    #[test]
    fn an_off_market_trade_books_like_a_contract_note() {
        let mut conn = open_in_memory().unwrap();
        seed(&conn);
        let today = d("2026-10-17");
        let id = create_trade(&mut conn, &trade("sell"), today).unwrap();
        let g = crate::db::trades::group_row(&conn, id).unwrap().unwrap();
        assert_eq!((g.source_kind.as_str(), g.broker.as_str()), ("offMarket", OFFMARKET_BROKER));
        assert_eq!(g.broker_ledger_name.as_deref(), Some("HDFC Bank"));
        assert_eq!(g.stcg_ledger_name.as_deref(), Some("STCG"));
        assert_eq!(g.capital_ledger_name.as_deref(), Some("Capitalised Exps"));
        assert_eq!(g.contract_no.as_deref(), Some("DIS 2380580"));
        let t = &g.trades[0];
        assert_eq!((t.action.as_str(), t.symbol.as_str(), t.isin.as_deref()), ("sell", "RELIANCE", Some("INE002A01018")));
        assert_eq!((t.quantity, t.amount), (10, 12_000_00));
        assert_eq!(g.charges[0].ledger_name.as_deref(), Some("Exps - Stamp Duty"));
        assert!(g.charges[0].deductible);
        assert_eq!(g.net_obligation, Some(12_000_00 - 1_800));
        assert!(g.narration.as_deref().unwrap().starts_with("Off-market trade sold to Vijay Desai: Sell 10 RELIANCE"));
        assert!(crate::trades::classify::is_corporate_action_source(&g));

        let rows = entries(&conn).unwrap();
        assert_eq!(rows[0].kind, "offMarket");
        assert_eq!(rows[0].counterparty.as_deref(), Some("Vijay Desai"));
        assert_eq!(suggestions(&conn, "A").unwrap().party[0].name, "HDFC Bank");

        // Checks: a future date, no lines, a missing default ledger.
        let mut bad = trade("buy");
        bad.trade_date = d("2026-11-01");
        assert!(create_trade(&mut conn, &bad, today).unwrap_err().to_string().contains("future"));
        let mut bad = trade("buy");
        bad.lines.clear();
        assert!(create_trade(&mut conn, &bad, today).is_err());
        set_setting(&conn, crate::trades::classify::ROUTINE_SETTING_KEY, r#"{"A":{"sharesLedger":{"id":"g-sh","name":"Shares"}}}"#)
            .unwrap();
        assert!(create_trade(&mut conn, &trade("sell"), today).unwrap_err().to_string().contains("STCG"));
        assert!(create_trade(&mut conn, &trade("buy"), today).is_ok());
    }

    #[test]
    fn gifts_keep_the_donors_lots_and_book_to_the_chosen_ledger() {
        let mut conn = open_in_memory().unwrap();
        seed(&conn);
        let today = d("2026-10-17");
        let gift_in = CreateGiftArgs {
            direction: "in".into(),
            company: "A".into(),
            godown_guid: "gd-nj".into(),
            gift_date: d("2025-10-21"),
            stock_item_guid: "si-rel".into(),
            counterparty: "RJS".into(),
            reference: None,
            ledger_guid: "l-gin".into(),
            narration: None,
            qty: 0,
            lots: vec![
                GiftLotInput { acquired: d("2024-09-04"), label: "Pur".into(), qty: 10, cost: 11_981_70 },
                GiftLotInput { acquired: d("2024-11-01"), label: "Bonus".into(), qty: 65, cost: 0 },
            ],
        };
        let id = create_gift(&mut conn, &gift_in, today).unwrap();
        let g = crate::db::trades::group_row(&conn, id).unwrap().unwrap();
        assert_eq!(crate::trades::classify::group_kind(&g), "giftIn");
        assert_eq!(g.suspense_ledger_name.as_deref(), Some("Inc - Gifts Received"));
        assert_eq!(g.trades[0].trade_ref.as_deref(), Some("20240904 Pur"));
        assert_eq!((g.trades[0].rate, g.trades[0].amount), (1_198_1700, 11_981_70));
        assert_eq!(g.trades[1].trade_ref.as_deref(), Some("20241101 Bonus"));
        assert_eq!(g.narration.as_deref(), Some("75 shares of RELIANCE received as gift from RJS"));

        let gift_out = CreateGiftArgs {
            direction: "out".into(),
            ledger_guid: "l-gout".into(),
            counterparty: "Vijay Desai".into(),
            reference: Some("DIS No. 2380580".into()),
            qty: 75,
            lots: vec![],
            ..gift_in.clone()
        };
        let id = create_gift(&mut conn, &gift_out, today).unwrap();
        let g = crate::db::trades::group_row(&conn, id).unwrap().unwrap();
        assert_eq!(crate::trades::classify::group_kind(&g), "giftOut");
        assert!(crate::trades::is_gift_out_line(&g.trades[0].action, g.trades[0].corporate_action.as_deref()));
        assert_eq!(g.narration.as_deref(), Some("75 shares of RELIANCE gifted to Vijay Desai (DIS No. 2380580)"));

        let rows = entries(&conn).unwrap();
        assert_eq!(rows.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["giftOut", "giftIn"]);
        assert_eq!(rows[1].amount, Some(11_981_70));
        assert_eq!(rows[0].amount, None);
        let s = suggestions(&conn, "A").unwrap();
        assert_eq!((s.gift_in[0].name.as_str(), s.gift_out[0].name.as_str()), ("Inc - Gifts Received", "Gift (Shares) Given to Family"));

        // A lot acquired after the gift, or no lots at all, is refused.
        let mut bad = gift_in.clone();
        bad.lots[0].acquired = d("2025-12-01");
        assert!(create_gift(&mut conn, &bad, today).unwrap_err().to_string().contains("after the gift"));
        bad.lots.clear();
        assert!(create_gift(&mut conn, &bad, today).is_err());
    }
}
