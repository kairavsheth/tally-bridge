//! Sources' reading of a mailed statement (money-agent `docs/formats/bridge.md`,
//! `reading`) turned into the `ParsedStatement` a statement file parses to, so
//! the Import statement screen previews, checks and saves it exactly like a
//! file picked by hand. A combined statement (several accounts in one mail)
//! is one statement per account: the reading itself is part 0, each of its
//! `parts` the next.
//!
//! Balances are as printed (an OD statement prints them negated, like a
//! file), so the preview treats these as a file: OD negation and the account
//! number match apply.
//!
//! Pure.

use chrono::NaiveDate;
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::models::{ParsedStatement, ParsedTransaction, StatementBalances};

/// `ParsedStatement.delimiter` of a statement read by Sources.
pub const DELIMITER: &str = "sources";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireRow {
    pub date: String,
    #[serde(default)]
    pub particulars: String,
    pub paise: i64,
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub balance_paise: Option<i64>,
    #[serde(default)]
    pub card_holder: Option<String>,
    #[serde(default)]
    pub card_holder_card: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireReading {
    #[serde(default)]
    pub entity: Option<String>,
    #[serde(default)]
    pub period_from: Option<String>,
    #[serde(default)]
    pub period_to: Option<String>,
    #[serde(default)]
    pub rows: Vec<WireRow>,
    #[serde(default)]
    pub opening_paise: Option<i64>,
    #[serde(default)]
    pub closing_paise: Option<i64>,
    #[serde(default)]
    pub total_debits_paise: Option<i64>,
    #[serde(default)]
    pub total_credits_paise: Option<i64>,
    #[serde(default)]
    pub debit_count: Option<i64>,
    #[serde(default)]
    pub credit_count: Option<i64>,
    #[serde(default)]
    pub read_by: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub parts: Vec<WireReading>,
}

/// The column headers of a statement read by Sources: its rows carry fields,
/// not the printed cells, so the saved statement shows these.
const HEADERS: [&str; 6] = ["Date", "Particulars", "Reference", "Withdrawal", "Deposit", "Balance"];
const HOLDER_HEADERS: [&str; 2] = ["Card holder", "Add-on card"];

/// Every account of the reading, in order (part 0 = the reading itself).
pub fn accounts(reading: &WireReading) -> Vec<&WireReading> {
    std::iter::once(reading).chain(reading.parts.iter()).collect()
}

/// The stored reading (JSON) → its accounts' readings.
pub fn parse(json: &str) -> Result<WireReading> {
    serde_json::from_str(json).map_err(|e| Error::InvalidInput(format!("Sources' reading can't be read: {e}")))
}

/// The `statements.file_hash` of one account of a mailed file: the mailed
/// file's SHA-256 for the first (so the same mail can't be saved twice),
/// `{sha}#part{n}` for the others of a combined statement.
pub fn file_hash(mailed_sha256: &str, doc_id: &str, part: usize) -> String {
    let base = if mailed_sha256.trim().is_empty() { format!("sources:{doc_id}") } else { mailed_sha256.trim().to_lowercase() };
    if part == 0 {
        base
    } else {
        format!("{base}#part{part}")
    }
}

/// The saved statement's name: the mailed file's, with the account for a
/// combined statement ("stmt.pdf · ····2210").
pub fn file_name(mailed: &str, reading: &WireReading, parts: usize) -> String {
    let mailed = if mailed.trim().is_empty() { "Mailed statement" } else { mailed.trim() };
    match reading.entity.as_deref().map(tail).filter(|t| !t.is_empty() && parts > 1) {
        Some(t) => format!("{mailed} · ····{t}"),
        None => mailed.to_string(),
    }
}

/// The last four digits of an account / card number as printed.
pub fn tail(entity: &str) -> String {
    let digits: Vec<char> = entity.chars().filter(|c| c.is_ascii_digit()).collect();
    digits[digits.len().saturating_sub(4)..].iter().collect()
}

/// One account's reading → the statement the preview checks.
pub fn to_statement(r: &WireReading) -> Result<ParsedStatement> {
    if r.rows.is_empty() {
        return Err(Error::InvalidInput("Sources read no transactions in this statement".into()));
    }
    let holders = r.rows.iter().any(|x| x.card_holder.as_deref().is_some_and(|h| !h.trim().is_empty()));
    let mut transactions = Vec::with_capacity(r.rows.len());
    for (i, row) in r.rows.iter().enumerate() {
        let date = day(&row.date).ok_or_else(|| Error::InvalidInput(format!("row {}: the date {:?} can't be read", i + 1, row.date)))?;
        let particulars = row.particulars.trim().to_string();
        let reference = nonempty(row.reference.as_deref());
        let card_holder = nonempty(row.card_holder.as_deref());
        let card_holder_card = nonempty(row.card_holder_card.as_deref());
        let mut raw = vec![
            date.format("%d/%m/%Y").to_string(),
            particulars.clone(),
            reference.clone().unwrap_or_default(),
            if row.paise < 0 { decimal(-row.paise) } else { String::new() },
            if row.paise > 0 { decimal(row.paise) } else { String::new() },
            row.balance_paise.map(signed).unwrap_or_default(),
        ];
        if holders {
            raw.push(card_holder.clone().unwrap_or_default());
            raw.push(card_holder_card.clone().unwrap_or_default());
        }
        transactions.push(ParsedTransaction {
            txn_date: date,
            particulars,
            amount: row.paise,
            reference,
            running_balance: row.balance_paise,
            raw,
            card_holder,
            card_holder_card,
        });
    }
    let mut headers: Vec<String> = HEADERS.iter().map(|h| h.to_string()).collect();
    if holders {
        headers.extend(HOLDER_HEADERS.iter().map(|h| h.to_string()));
    }
    let mut warnings = r.warnings.clone();
    if let Some(by) = r.read_by.as_deref().filter(|b| !b.is_empty()) {
        warnings.insert(0, format!("Read from the mailed statement by Sources ({by})."));
    }
    Ok(ParsedStatement {
        entity: nonempty(r.entity.as_deref()),
        period_from: r.period_from.as_deref().and_then(day),
        period_to: r.period_to.as_deref().and_then(day),
        delimiter: DELIMITER.into(),
        headers,
        transactions,
        balances: StatementBalances {
            opening: r.opening_paise,
            closing: r.closing_paise,
            total_debits: r.total_debits_paise,
            total_credits: r.total_credits_paise,
            debit_count: r.debit_count,
            credit_count: r.credit_count,
        },
        skipped_leading: 0,
        skipped_trailing: 0,
        warnings,
    })
}

fn day(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()
}

fn nonempty(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

fn decimal(paise: i64) -> String {
    format!("{}.{:02}", paise / 100, paise % 100)
}

fn signed(paise: i64) -> String {
    if paise < 0 {
        format!("-{}", decimal(-paise))
    } else {
        decimal(paise)
    }
}

/// The company the mailbox's owner keeps (`memberName`, a hint only): the one
/// Bridge company whose name has the same words, ignoring words with digits
/// (FY suffixes) — so "Kishan Desai" picks "Kishan Desai (2026-27)" over
/// "Kishan Desai HUF", and a name no company is close to picks nothing.
pub fn member_company(member_name: &str, companies: &[(String, String)]) -> Option<String> {
    let words = |s: &str| -> std::collections::BTreeSet<String> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() >= 2 && !w.chars().any(|c| c.is_ascii_digit()))
            .map(str::to_lowercase)
            .collect()
    };
    let member = words(member_name);
    if member.is_empty() {
        return None;
    }
    let mut scored: Vec<(f32, &String)> = companies
        .iter()
        .map(|(guid, name)| {
            let w = words(name);
            let shared = member.intersection(&w).count() as f32;
            let union = member.union(&w).count().max(1) as f32;
            (shared / union, guid)
        })
        .filter(|(s, _)| *s >= 0.5)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    match scored.as_slice() {
        [(_, g)] => Some((*g).clone()),
        [(a, g), (b, _), ..] if a - b >= 0.15 => Some((*g).clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = r#"{"entity": "XXXXXXXX2210", "periodFrom": "2026-11-01", "periodTo": "2026-11-30",
      "headers": ["Date", "Narration"], "readBy": "docling",
      "rows": [
        {"date": "2026-11-01", "particulars": "NEFT-ACME PAYROLL-NOV", "paise": 8500000, "reference": "N305260001", "balancePaise": 13500000},
        {"date": "2026-11-03", "particulars": " UPI-KISHAN DESAI ", "paise": -45000, "balancePaise": 13455000}
      ],
      "openingPaise": 5000000, "closingPaise": 13455000, "totalDebitsPaise": 45000, "totalCreditsPaise": 8500000,
      "debitCount": 1, "creditCount": 1, "warnings": ["page 3 read twice"]}"#;

    #[test]
    fn a_reading_becomes_the_statement_a_file_would() {
        let r = parse(ONE).unwrap();
        let s = to_statement(&r).unwrap();
        assert_eq!(s.entity.as_deref(), Some("XXXXXXXX2210"));
        assert_eq!(s.period_from, NaiveDate::from_ymd_opt(2026, 11, 1));
        assert_eq!(s.transactions.len(), 2);
        let t = &s.transactions[1];
        assert_eq!(t.amount, -45000);
        assert_eq!(t.particulars, "UPI-KISHAN DESAI");
        assert_eq!(t.reference, None);
        assert_eq!(t.raw, vec!["03/11/2026", "UPI-KISHAN DESAI", "", "450.00", "", "134550.00"]);
        assert_eq!(s.headers.len(), t.raw.len());
        assert_eq!(s.balances.opening, Some(5000000));
        assert_eq!(s.balances.debit_count, Some(1));
        assert_eq!(s.warnings[0], "Read from the mailed statement by Sources (docling).");
        assert_eq!(s.warnings[1], "page 3 read twice");
    }

    #[test]
    fn a_combined_statement_is_one_per_account() {
        let json = r#"{"entity": "1111", "rows": [{"date": "2026-11-02", "particulars": "A", "paise": 100}],
          "parts": [{"entity": "XX2222", "rows": [{"date": "2026-11-04", "particulars": "B", "paise": -200, "balancePaise": -5000}]}]}"#;
        let r = parse(json).unwrap();
        let all = accounts(&r);
        assert_eq!(all.len(), 2);
        let second = to_statement(all[1]).unwrap();
        assert_eq!(second.entity.as_deref(), Some("XX2222"));
        assert_eq!(second.transactions[0].raw[5], "-50.00");
        assert_eq!(file_hash("ABC", "7", 0), "abc");
        assert_eq!(file_hash("ABC", "7", 1), "abc#part1");
        assert_eq!(file_hash("", "7", 0), "sources:7");
        assert_eq!(file_name("stmt.pdf", all[1], 2), "stmt.pdf · ····2222");
        assert_eq!(file_name("stmt.pdf", all[0], 1), "stmt.pdf");
    }

    #[test]
    fn card_holders_get_their_own_columns() {
        let json = r#"{"rows": [
          {"date": "2026-11-02", "particulars": "SHOP", "paise": -100, "cardHolder": "RITA DESAI", "cardHolderCard": "4567XXXXXX5678"},
          {"date": "2026-11-03", "particulars": "SHOP 2", "paise": -200}]}"#;
        let s = to_statement(&parse(json).unwrap()).unwrap();
        assert_eq!(s.headers.len(), 8);
        assert_eq!(s.transactions[0].card_holder.as_deref(), Some("RITA DESAI"));
        assert_eq!(s.transactions[1].raw.len(), 8);
    }

    #[test]
    fn bad_dates_and_empty_readings_are_refused() {
        assert!(to_statement(&parse(r#"{"rows": []}"#).unwrap()).is_err());
        assert!(to_statement(&parse(r#"{"rows": [{"date": "1 Nov", "paise": 1}]}"#).unwrap()).is_err());
    }

    #[test]
    fn the_mailbox_owner_hints_their_company() {
        let cos: Vec<(String, String)> = [("a", "Kishan Desai (2026-27)"), ("b", "Kishan Desai HUF"), ("c", "Rita Desai"), ("d", "Navin Desai")]
            .iter()
            .map(|(g, n)| (g.to_string(), n.to_string()))
            .collect();
        assert_eq!(member_company("Kishan Desai", &cos).as_deref(), Some("a"));
        assert_eq!(member_company("Kishan Desai HUF", &cos).as_deref(), Some("b"));
        assert_eq!(member_company("Rita", &cos).as_deref(), Some("c"));
        assert_eq!(member_company("Desai", &cos), None);
        assert_eq!(member_company("Anjali", &cos), None);
        assert_eq!(member_company("", &cos), None);
    }
}
