//! Splitwise import (Bank › Splitwise import): a Splitwise "Export as
//! spreadsheet" CSV, read from one member's side ("you"), becomes a statement
//! of **your shares** against a single *Splitwise* ledger in Tally.
//!
//! The booking that makes it cancel out:
//!
//! * The money you actually pay or receive (the bill you paid at the
//!   restaurant, a friend settling up with you) is already in your **bank
//!   statement**; on the Daybook you book those entries to the Splitwise
//!   ledger.
//! * This import books **only your share** of each expense: Dr the expense
//!   head (chosen on the Daybook, like any bank entry), Cr Splitwise.
//! * So the Splitwise ledger = what you paid − your shares ± settlements =
//!   exactly your Splitwise balance ("you are owed ₹X" = X Dr).
//!
//! Settle-ups are therefore never imported (the bank has them), nor rows you
//! have no share in.
//!
//! The CSV layout (no official spec; matches the exports seen in the wild):
//!
//! ```text
//! Date,Description,Category,Cost,Currency,Asha Rao,Ravi Iyer,Neel Shah
//!
//! 2026-12-01,Dinner,Dining out,3000.00,INR,2000.00,-1000.00,-1000.00
//! 2026-12-10,Ravi Iyer paid Asha Rao,Payment,1000.00,INR,-1000.00,1000.00,0.00
//!
//! 2026-12-23,Total balance, , ,INR,1000.00,0.00,-1000.00
//! ```
//!
//! Each member cell is that member's **net** for the row — paid − share — so
//! a row sums to zero. Paid and share are not printed separately; with a
//! single payer (the one positive member) the payer paid the whole cost and
//! everyone's share follows (`infer`). Anything else is left for the user to
//! type (`needsShare`).
//!
//! Pure: parsing, the per-member analysis and the statement it becomes.

use std::collections::HashMap;

use chrono::NaiveDate;
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::models::{
    ParsedStatement, ParsedTransaction, SplitwiseAnalysis, SplitwiseRowView, SplitwiseShareOverride,
    StatementBalances,
};

/// `statements.file_hash` prefix of a Splitwise import (a statement file's is
/// bare hex). Lets the save skip the file-account learner and add the
/// Splitwise category as the entry's expense category.
pub const HASH_PREFIX: &str = "splitwise:";

/// The statement's columns — the Daybook's source column and `@mention`
/// fields read them like any statement's.
pub const HEADERS: [&str; 8] =
    ["Date", "Description", "Category", "Cost", "Currency", "You paid", "Your share", "Your balance"];

/// Index of `Category` in [`HEADERS`].
pub const CATEGORY_COLUMN: usize = 2;

const FIXED: [&str; 5] = ["date", "description", "category", "cost", "currency"];

/// A parsed Splitwise export.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitwiseFile {
    pub members: Vec<String>,
    pub rows: Vec<SplitwiseRow>,
    /// The "Total balance" row's per-member balances, if printed.
    pub totals: Option<Vec<i64>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SplitwiseRow {
    /// 1-based row in the file (header = 1, blank lines not counted).
    pub line: usize,
    pub date: NaiveDate,
    pub description: String,
    pub category: String,
    pub cost: i64,
    pub currency: String,
    /// Per member, paid − share (paise).
    pub nets: Vec<i64>,
}

/// Read the export. Refuses anything that doesn't start with Splitwise's
/// fixed columns, and any row whose nets don't sum to zero (± a paisa per
/// member — Splitwise rounds each share).
pub fn parse(text: &str) -> Result<SplitwiseFile> {
    let text = text.trim_start_matches('\u{feff}');
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut header: Option<Vec<String>> = None;
    let mut rows = Vec::new();
    let mut totals = None;
    for (i, rec) in reader.records().enumerate() {
        let rec = rec.map_err(|e| Error::InvalidInput(format!("not a readable CSV: {e}")))?;
        // Row number in the file, header = 1 (blank lines aren't records).
        let line = i + 1;
        let cells: Vec<String> = rec.iter().map(|c| c.trim().to_string()).collect();
        if cells.iter().all(|c| c.is_empty()) {
            continue;
        }
        let Some(head) = &header else {
            let fixed_ok = cells.len() > FIXED.len()
                && cells.iter().zip(FIXED).all(|(c, f)| c.eq_ignore_ascii_case(f));
            if !fixed_ok {
                return Err(Error::InvalidInput(
                    "not a Splitwise export: the first row must be Date, Description, Category, Cost, Currency, then one column per member".into(),
                ));
            }
            header = Some(cells);
            continue;
        };
        let members = head.len() - FIXED.len();
        let nets: Vec<i64> = (0..members)
            .map(|m| {
                let cell = cells.get(FIXED.len() + m).map(String::as_str).unwrap_or("");
                money(cell).ok_or_else(|| {
                    Error::InvalidInput(format!("line {line}: \"{cell}\" is not an amount for {}", head[FIXED.len() + m]))
                })
            })
            .collect::<Result<_>>()?;
        if cells[1].eq_ignore_ascii_case("total balance") {
            totals = Some(nets);
            continue;
        }
        let date = date(&cells[0])
            .ok_or_else(|| Error::InvalidInput(format!("line {line}: \"{}\" is not a date", cells[0])))?;
        let cost = money(&cells[3])
            .ok_or_else(|| Error::InvalidInput(format!("line {line}: \"{}\" is not a cost", cells[3])))?;
        let sum: i64 = nets.iter().sum();
        if sum.abs() > members as i64 {
            return Err(Error::InvalidInput(format!(
                "line {line}: the member balances don't add up to zero (off by {}) — is this a Splitwise export?",
                decimal(sum)
            )));
        }
        rows.push(SplitwiseRow {
            line,
            date,
            description: cells[1].clone(),
            category: cells[2].clone(),
            cost,
            currency: cells[4].to_uppercase(),
            nets,
        });
    }
    let Some(head) = header else {
        return Err(Error::InvalidInput("the file is empty".into()));
    };
    Ok(SplitwiseFile { members: head[FIXED.len()..].to_vec(), rows, totals })
}

/// Is the row a settle-up (money moving between members, no expense)?
/// Splitwise files them under the **Payment** category; the description is
/// its own "A paid B" / "Settle all balances" (editable, so only a fallback).
pub fn is_settlement(row: &SplitwiseRow, members: &[String]) -> bool {
    if row.category.eq_ignore_ascii_case("payment") {
        return true;
    }
    let d = row.description.to_lowercase();
    if d.starts_with("settle all balances") || d.starts_with("settle up") {
        return true;
    }
    members.iter().any(|a| {
        members.iter().any(|b| a != b && d == format!("{} paid {}", a.to_lowercase(), b.to_lowercase()))
    })
}

/// What a member paid and their share, from the row's nets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inference {
    /// One member paid the whole bill: (paid, share).
    Known { paid: i64, share: i64 },
    /// Several members paid; this one paid nothing (not positive), so the
    /// share is −net — assumed, since a partial payer can still owe.
    AssumedNothingPaid { share: i64 },
    /// Every net is zero: whoever paid kept the whole cost; not this member's
    /// unless they say so.
    AllSettled,
    /// Several payers including this member: paid and share can't be told.
    Unknown,
}

pub fn infer(cost: i64, nets: &[i64], me: usize) -> Inference {
    // A refund (negative cost) is the mirror of an expense: whoever got the
    // money back is the "payer". Infer it as the expense and flip the result.
    if cost < 0 {
        let flipped: Vec<i64> = nets.iter().map(|n| -n).collect();
        return match infer(-cost, &flipped, me) {
            Inference::Known { paid, share } => Inference::Known { paid: -paid, share: -share },
            Inference::AssumedNothingPaid { share } => Inference::AssumedNothingPaid { share: -share },
            other => other,
        };
    }
    let mine = nets[me];
    let payers: Vec<usize> = (0..nets.len()).filter(|&i| nets[i] > 0).collect();
    match payers.as_slice() {
        // Nobody positive and this member negative can't balance (refused
        // by `parse`), so there is nothing to go on.
        [] if mine == 0 => Inference::AllSettled,
        [] => Inference::Unknown,
        [p] => {
            let paid = if *p == me { cost } else { 0 };
            let share = paid - mine;
            if share < 0 || share > cost {
                Inference::Unknown
            } else {
                Inference::Known { paid, share }
            }
        }
        _ if mine <= 0 => Inference::AssumedNothingPaid { share: -mine },
        _ => Inference::Unknown,
    }
}

/// The file from member `me`'s side: per row whether it is booked and with
/// what share, plus the totals that explain the booking.
///
/// `start` drops earlier rows (they are in your opening balance instead);
/// `overrides` are shares the user typed (by file line). Only rows in the
/// file's main currency (the totals row's, else the most common) can be
/// booked — Tally Bridge books rupees.
pub fn analyse(
    file: &SplitwiseFile,
    me: usize,
    start: Option<NaiveDate>,
    overrides: &[SplitwiseShareOverride],
) -> Result<SplitwiseAnalysis> {
    let member = file
        .members
        .get(me)
        .cloned()
        .ok_or_else(|| Error::InvalidInput("choose which member you are".into()))?;
    let currency = main_currency(file);
    let typed: HashMap<usize, i64> = overrides.iter().map(|o| (o.line, o.share)).collect();
    let mut out = SplitwiseAnalysis {
        member,
        currency: currency.clone(),
        rows: Vec::with_capacity(file.rows.len()),
        shares_total: 0,
        paid_total: 0,
        settlements_net: 0,
        opening_before_start: 0,
        total_balance: 0,
        needs_share: 0,
    };
    let mut nets_total = 0;
    for r in &file.rows {
        let net = r.nets[me];
        let same_currency = r.currency == currency;
        if same_currency {
            nets_total += net;
        }
        let settlement = is_settlement(r, &file.members);
        let inferred = if settlement { None } else { Some(infer(r.cost, &r.nets, me)) };
        let paid = match inferred {
            Some(Inference::Known { paid, .. }) => Some(paid),
            Some(Inference::AssumedNothingPaid { .. }) => Some(0),
            _ => None,
        };
        let mut view = SplitwiseRowView {
            line: r.line,
            date: r.date,
            description: r.description.clone(),
            category: r.category.clone(),
            cost: r.cost,
            currency: r.currency.clone(),
            net,
            paid,
            share: None,
            kind: String::new(),
            included: false,
            overridden: false,
            note: String::new(),
        };
        if start.is_some_and(|s| r.date < s) {
            if same_currency {
                out.opening_before_start += net;
            }
            view.kind = "beforeStart".into();
            view.note = "Before the start date — part of your opening balance".into();
        } else if !same_currency {
            view.kind = "otherCurrency".into();
            view.note = format!("In {} — only {currency} rows can be booked", r.currency);
        } else if settlement {
            out.settlements_net += net;
            view.kind = "settlement".into();
            view.note = if net == 0 {
                "Settle-up between other members".into()
            } else {
                "Settle-up — the money is in your bank statement; book that entry to the Splitwise ledger".into()
            };
        } else {
            let (share, kind, note) = match (typed.get(&r.line), inferred.unwrap()) {
                (Some(&s), _) => (Some(s), "expense", "Share typed by you".to_string()),
                (None, Inference::Known { paid, share: 0 }) => (
                    Some(0),
                    "notInvolved",
                    if paid != 0 { "Paid or refunded for others — no share of yours".into() } else { "Not your expense".into() },
                ),
                (None, Inference::Known { paid, share }) => (
                    Some(share),
                    "expense",
                    if r.cost < 0 {
                        if paid < 0 {
                            format!(
                                "Refund of {} came to you; your share of it is {}",
                                decimal(-paid),
                                decimal(-share)
                            )
                        } else {
                            format!("Refund to someone else; your share of it is {}", decimal(-share))
                        }
                    } else if paid > 0 {
                        format!(
                            "You paid {}; the others owe you {}, so your share is {}",
                            decimal(paid),
                            decimal(net),
                            decimal(share)
                        )
                    } else {
                        "Someone else paid; your share is what you owe".into()
                    },
                ),
                (None, Inference::AssumedNothingPaid { share: 0 }) => {
                    (Some(0), "notInvolved", "Not your expense".into())
                }
                (None, Inference::AssumedNothingPaid { share }) => (
                    Some(share),
                    "expense",
                    "Several people paid — assumed you paid nothing; type your share if you paid part".into(),
                ),
                (None, Inference::AllSettled) => {
                    (Some(0), "notInvolved", "Every balance is zero — type a share if it was yours".into())
                }
                (None, Inference::Unknown) => {
                    (None, "needsShare", "Several people paid, you among them — type your share".into())
                }
            };
            view.overridden = typed.contains_key(&r.line);
            view.share = share;
            view.kind = if view.overridden && share == Some(0) { "notInvolved".into() } else { kind.into() };
            view.note = note;
            if view.kind == "needsShare" {
                out.needs_share += 1;
            }
            // What you paid is bank money for the Splitwise ledger whether or
            // not you had a share in it.
            out.paid_total += paid.unwrap_or(0);
            if let Some(s) = share.filter(|s| *s != 0) {
                view.included = true;
                out.shares_total += s;
            }
        }
        out.rows.push(view);
    }
    let me_total = file.totals.as_ref().and_then(|t| t.get(me).copied());
    out.total_balance = me_total.unwrap_or(nets_total);
    Ok(out)
}

/// The statement the included rows become: one withdrawal of your share
/// from the Splitwise ledger per expense (a negative share — a refund split
/// with you — is a deposit). No balances: the Splitwise ledger also carries
/// your bank entries, so the statement import's continuity check doesn't
/// apply (the screen shows the Splitwise balance check instead).
pub fn build(a: &SplitwiseAnalysis) -> Result<ParsedStatement> {
    let rows: Vec<&SplitwiseRowView> = a.rows.iter().filter(|r| r.included).collect();
    if rows.is_empty() {
        return Err(Error::InvalidInput("no expense of yours to import from this file".into()));
    }
    let transactions = rows
        .iter()
        .map(|r| {
            let share = r.share.unwrap_or(0);
            ParsedTransaction {
                txn_date: r.date,
                particulars: r.description.clone(),
                amount: -share,
                reference: None,
                running_balance: None,
                raw: vec![
                    r.date.format("%d/%m/%Y").to_string(),
                    r.description.clone(),
                    r.category.clone(),
                    decimal(r.cost),
                    r.currency.clone(),
                    r.paid.map(decimal).unwrap_or_default(),
                    decimal(share),
                    decimal(r.net),
                ],
                card_holder: None,
                card_holder_card: None,
            }
        })
        .collect();
    // The period the file covers from the start date on (settle-ups and rows
    // without a share of yours too), so the statement's coverage is the export's.
    let span = a.rows.iter().filter(|r| r.kind != "beforeStart").map(|r| r.date);
    Ok(ParsedStatement {
        entity: None,
        period_from: span.clone().min(),
        period_to: span.max(),
        delimiter: "splitwise".into(),
        headers: HEADERS.iter().map(|h| h.to_string()).collect(),
        transactions,
        balances: StatementBalances {
            opening: None,
            closing: None,
            total_debits: None,
            total_credits: None,
            debit_count: None,
            credit_count: None,
        },
        skipped_leading: 0,
        skipped_trailing: 0,
        warnings: Vec::new(),
    })
}

/// The statement's hash: SHA-256 of the Splitwise ledger, the member and the
/// booked rows, so re-importing the same choices is recognised while a newer
/// export (more rows) is a new statement whose old rows show as duplicates.
pub fn file_hash(ledger_guid: &str, statement: &ParsedStatement, member: &str) -> String {
    let mut h = Sha256::new();
    h.update(ledger_guid.as_bytes());
    h.update([0]);
    h.update(member.as_bytes());
    for t in &statement.transactions {
        h.update(format!("\n{}\t{}\t{}", t.txn_date, t.particulars, t.amount).as_bytes());
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("{HASH_PREFIX}{hex}")
}

/// "Splitwise (Goa trip) 01/12/2026 – 23/12/2026" from the file name.
pub fn file_name(source: &str, from: Option<NaiveDate>, to: Option<NaiveDate>) -> String {
    let stem = std::path::Path::new(source)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let label = if stem.is_empty() { "Splitwise".to_string() } else { format!("Splitwise ({stem})") };
    match (from, to) {
        (Some(f), Some(t)) if f != t => format!("{label} {} – {}", f.format("%d/%m/%Y"), t.format("%d/%m/%Y")),
        (Some(f), _) => format!("{label} {}", f.format("%d/%m/%Y")),
        _ => label,
    }
}

/// Which member is the user: the one whose name shares the most words with
/// the company's name (a person is their company), else none.
pub fn guess_member(members: &[String], company_name: &str) -> Option<usize> {
    let words = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() > 1)
            .map(str::to_lowercase)
            .collect()
    };
    let company = words(company_name);
    let scored: Vec<(usize, usize)> = members
        .iter()
        .enumerate()
        .map(|(i, m)| (i, words(m).iter().filter(|w| company.contains(w)).count()))
        .collect();
    let best = scored.iter().map(|s| s.1).max().unwrap_or(0);
    let top: Vec<usize> = scored.iter().filter(|s| s.1 == best).map(|s| s.0).collect();
    (best > 0 && top.len() == 1).then(|| top[0])
}

fn main_currency(file: &SplitwiseFile) -> String {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for r in &file.rows {
        *counts.entry(r.currency.as_str()).or_default() += 1;
    }
    let mut v: Vec<(&str, usize)> = counts.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    v.first().map(|c| c.0.to_string()).unwrap_or_else(|| "INR".into())
}

/// "1,234.50" / "-50" / "(50.00)" → paise.
fn money(s: &str) -> Option<i64> {
    let t: String = s.chars().filter(|c| !matches!(c, ',' | ' ' | '₹')).collect();
    if t.is_empty() {
        return Some(0);
    }
    let (neg, t) = match t.strip_prefix('-') {
        Some(rest) => (true, rest.to_string()),
        None => match t.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
            Some(rest) => (true, rest.to_string()),
            None => (false, t),
        },
    };
    let (whole, frac) = t.split_once('.').unwrap_or((&t, ""));
    if whole.is_empty() && frac.is_empty() {
        return None;
    }
    if !whole.chars().all(|c| c.is_ascii_digit()) || !frac.chars().all(|c| c.is_ascii_digit()) || frac.len() > 2 {
        return None;
    }
    let w: i64 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
    let f: i64 = format!("{frac:0<2}").parse().ok()?;
    let v = w.checked_mul(100)?.checked_add(f)?;
    Some(if neg { -v } else { v })
}

fn date(s: &str) -> Option<NaiveDate> {
    let s = s.split(['T', ' ']).next().unwrap_or(s);
    ["%Y-%m-%d", "%d/%m/%Y", "%d-%m-%Y"].iter().find_map(|f| NaiveDate::parse_from_str(s, f).ok())
}

fn decimal(paise: i64) -> String {
    let sign = if paise < 0 { "-" } else { "" };
    let p = paise.abs();
    format!("{sign}{}.{:02}", p / 100, p % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\u{feff}Date,Description,Category,Cost,Currency,Asha Rao,Ravi Iyer,Neel Shah

2026-12-01,Dinner,Dining out,3000.00,INR,2000.00,-1000.00,-1000.00
2026-12-02,Cab to airport,Taxi,900.00,INR,-450.00,450.00,0.00
2026-12-03,\"Groceries, milk\",Groceries,1000.00,INR,0.00,500.00,-500.00
2026-12-05,Hotel,Hotel,9000.00,INR,1000.00,2000.00,-3000.00
2026-12-06,Museum,Entertainment,30.00,USD,-10.00,20.00,-10.00
2026-12-10,Ravi Iyer paid Asha Rao,Payment,1000.00,INR,-1000.00,1000.00,0.00
2026-12-11,Snacks,Food and drink,200.00,INR,0.00,0.00,0.00

2026-12-23,Total balance, , ,INR,1550.00,2970.00,-4520.00
";

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn reads_members_rows_and_totals() {
        let f = parse(SAMPLE).unwrap();
        assert_eq!(f.members, vec!["Asha Rao", "Ravi Iyer", "Neel Shah"]);
        assert_eq!(f.rows.len(), 7);
        assert_eq!(f.rows[0].cost, 300_000);
        assert_eq!(f.rows[0].nets, vec![200_000, -100_000, -100_000]);
        assert_eq!(f.rows[2].description, "Groceries, milk");
        assert_eq!((f.rows[0].line, f.rows[3].line), (2, 5));
        assert_eq!(f.totals, Some(vec![155_000, 297_000, -452_000]));
    }

    #[test]
    fn refuses_other_files_and_unbalanced_rows() {
        assert!(parse("Date,Narration,Amount\n2026-01-01,x,5\n").is_err());
        assert!(parse("Date,Description,Category,Cost,Currency,A,B\n2026-01-01,x,General,10,INR,10.00,-4.00\n").is_err());
        // A paisa of rounding per member is Splitwise's own.
        assert!(parse("Date,Description,Category,Cost,Currency,A,B,C\n2026-01-01,x,General,10,INR,6.67,-3.33,-3.33\n").is_ok());
    }

    #[test]
    fn single_payer_gives_everyone_their_share() {
        assert_eq!(infer(300_000, &[200_000, -100_000, -100_000], 0), Inference::Known { paid: 300_000, share: 100_000 });
        assert_eq!(infer(300_000, &[200_000, -100_000, -100_000], 1), Inference::Known { paid: 0, share: 100_000 });
        // Paid only for the others.
        assert_eq!(infer(1_000, &[1_000, -1_000], 0), Inference::Known { paid: 1_000, share: 0 });
        assert_eq!(infer(1_000, &[0, 0], 0), Inference::AllSettled);
        // Two payers: a non-payer's share is assumed, a payer's unknown.
        assert_eq!(infer(900_000, &[100_000, 200_000, -300_000], 2), Inference::AssumedNothingPaid { share: 300_000 });
        assert_eq!(infer(900_000, &[100_000, 200_000, -300_000], 0), Inference::Unknown);
    }

    #[test]
    fn analyses_from_one_members_side() {
        let f = parse(SAMPLE).unwrap();
        let a = analyse(&f, 0, None, &[]).unwrap();
        let kinds: Vec<&str> = a.rows.iter().map(|r| r.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["expense", "expense", "notInvolved", "needsShare", "otherCurrency", "settlement", "notInvolved"]
        );
        assert_eq!(a.rows[0].share, Some(100_000));
        assert_eq!(a.rows[0].paid, Some(300_000));
        assert_eq!(a.rows[1].share, Some(45_000));
        assert_eq!(a.shares_total, 145_000);
        assert_eq!(a.paid_total, 300_000);
        assert_eq!(a.settlements_net, -100_000);
        assert_eq!(a.needs_share, 1);
        assert_eq!(a.total_balance, 155_000);
        assert_eq!(a.currency, "INR");

        // Typing the hotel share books it; a typed 0 leaves a row out.
        let typed = [
            SplitwiseShareOverride { line: 5, share: 200_000 },
            SplitwiseShareOverride { line: 3, share: 0 },
        ];
        let a = analyse(&f, 0, None, &typed).unwrap();
        assert!(a.rows[3].included && a.rows[3].overridden);
        assert_eq!(a.rows[1].kind, "notInvolved");
        assert_eq!(a.shares_total, 300_000);
        assert_eq!(a.needs_share, 0);
    }

    #[test]
    fn the_ledger_cancels_out_to_the_splitwise_balance() {
        // Bank side booked to Splitwise: what you paid + settlements;
        // this import: −shares. Together = your Splitwise balance.
        let f = parse(SAMPLE).unwrap();
        let typed = [SplitwiseShareOverride { line: 5, share: 200_000 }]; // paid 3,000, share 2,000
        let a = analyse(&f, 0, None, &typed).unwrap();
        let hotel_paid = 300_000;
        let ledger = a.paid_total + hotel_paid + a.settlements_net - a.shares_total;
        // Every INR row, the USD museum excluded (−10 USD stays only in Splitwise).
        assert_eq!(ledger, 200_000 - 45_000 + 100_000 - 100_000);
        assert_eq!(ledger, 155_000);
        let inr_nets: i64 = f.rows.iter().filter(|r| r.currency == "INR").map(|r| r.nets[0]).sum();
        assert_eq!(ledger, inr_nets);
    }

    #[test]
    fn start_date_moves_earlier_rows_into_the_opening() {
        let f = parse(SAMPLE).unwrap();
        let a = analyse(&f, 0, Some(d("2026-12-03")), &[]).unwrap();
        assert_eq!(a.rows[0].kind, "beforeStart");
        assert_eq!(a.opening_before_start, 200_000 - 45_000);
        assert_eq!(a.shares_total, 0);
    }

    #[test]
    fn builds_withdrawals_of_your_shares() {
        let f = parse(SAMPLE).unwrap();
        let a = analyse(&f, 1, None, &[]).unwrap();
        let s = build(&a).unwrap();
        // Ravi: dinner 1,000 owed; cab paid 900 share 450; groceries paid
        // 1,000 share 500; the hotel (two payers, Ravi one) waits for a share.
        let amounts: Vec<i64> = s.transactions.iter().map(|t| t.amount).collect();
        assert_eq!(amounts, vec![-100_000, -45_000, -50_000]);
        assert_eq!(s.transactions[1].raw, vec!["02/12/2026", "Cab to airport", "Taxi", "900.00", "INR", "900.00", "450.00", "450.00"]);
        assert_eq!(s.headers[CATEGORY_COLUMN], "Category");
        assert!(s.balances.opening.is_none());
        // The period is the file's, not just the booked rows'.
        assert_eq!((s.period_from, s.period_to), (Some(d("2026-12-01")), Some(d("2026-12-11"))));
        let check = crate::ingest::balance::check(&s.balances, &s.transactions, &[false; 3], Some(12_345));
        assert_ne!(check.severity, "severe", "{}", check.message);
        let h = file_hash("L1", &s, "Ravi Iyer");
        assert!(h.starts_with(HASH_PREFIX));
        assert_ne!(h, file_hash("L1", &s, "Asha Rao"));
    }

    #[test]
    fn guesses_the_member_from_the_company_name() {
        let m: Vec<String> = ["Asha Rao", "Ravi Iyer", "Neel Shah"].iter().map(|s| s.to_string()).collect();
        assert_eq!(guess_member(&m, "Ravi Iyer (FY 26-27)"), Some(1));
        assert_eq!(guess_member(&m, "Acme Traders"), None);
    }

    #[test]
    fn names_the_statement_after_the_file() {
        assert_eq!(
            file_name("C:/x/goa-trip_2026-12-23_export.csv", Some(d("2026-12-01")), Some(d("2026-12-23"))),
            "Splitwise (goa-trip_2026-12-23_export) 01/12/2026 – 23/12/2026"
        );
    }

    #[test]
    fn parses_money() {
        assert_eq!(money("1,234.5"), Some(123_450));
        assert_eq!(money("-0.07"), Some(-7));
        assert_eq!(money("(50)"), Some(-5_000));
        assert_eq!(money(""), Some(0));
        assert_eq!(money("abc"), None);
        assert_eq!(money("1.234"), None);
    }

    #[test]
    fn a_refund_is_the_mirror_of_an_expense() {
        // Asha got a 600 refund back, split three ways: everyone's share is −200.
        let nets = [-40_000, 20_000, 20_000];
        assert_eq!(infer(-60_000, &nets, 0), Inference::Known { paid: -60_000, share: -20_000 });
        assert_eq!(infer(-60_000, &nets, 1), Inference::Known { paid: 0, share: -20_000 });
        let text = "Date,Description,Category,Cost,Currency,Asha Rao,Ravi Iyer,Neel Shah\r\n\r\n\
2026-12-01,Dinner,Dining out,3000.00,INR,2000.00,-1000.00,-1000.00\r\n\
2026-12-04,Dinner refund,Dining out,-600.00,INR,-400.00,200.00,200.00\r\n";
        let f = parse(text).unwrap();
        let a = analyse(&f, 1, None, &[]).unwrap();
        assert_eq!(a.shares_total, 100_000 - 20_000);
        let st = build(&a).unwrap();
        // The refund share is a deposit back onto the Splitwise ledger.
        assert_eq!(st.transactions.iter().map(|t| t.amount).collect::<Vec<_>>(), vec![-100_000, 20_000]);
        // Asha: paid 3,000 and got 600 back; shares 1,000 − 200.
        let a = analyse(&f, 0, None, &[]).unwrap();
        assert_eq!(a.paid_total, 300_000 - 60_000);
        assert_eq!(a.shares_total, 80_000);
        assert_eq!(a.paid_total - a.shares_total, a.total_balance);
    }

    #[test]
    fn reads_crlf_files_without_a_bom_or_totals_row() {
        let text = "Date,Description,Category,Cost,Currency,\"Rao, Asha\",Ravi Iyer\r\n\r\n\
2026-12-01,\"Cafe \"\"Blue\"\", Goa\",Dining out,1000.00,INR,500.00,-500.00\r\n";
        let f = parse(text).unwrap();
        assert_eq!(f.members, vec!["Rao, Asha", "Ravi Iyer"]);
        assert_eq!(f.rows[0].description, "Cafe \"Blue\", Goa");
        let a = analyse(&f, 1, None, &[]).unwrap();
        assert_eq!(a.shares_total, 50_000);
        // No totals row: the balance is the sum of the nets.
        assert_eq!(a.total_balance, -50_000);
    }

    #[test]
    fn a_settle_up_between_others_is_not_yours() {
        let f = parse(SAMPLE).unwrap();
        let a = analyse(&f, 2, None, &[]).unwrap(); // Neel: not in "Ravi paid Asha"
        let pay = a.rows.iter().find(|r| r.description.contains("paid")).unwrap();
        assert_eq!(pay.kind, "settlement");
        assert_eq!(a.settlements_net, 0);
    }

    #[test]
    fn a_newer_export_repeats_the_old_rows_with_the_same_identity() {
        let f = parse(SAMPLE).unwrap();
        let typed = [SplitwiseShareOverride { line: 5, share: 200_000 }];
        let old = build(&analyse(&f, 1, None, &typed).unwrap()).unwrap();
        let newer_text = SAMPLE.replace(
            "\n\n2026-12-23,Total balance",
            "\n2026-12-20,Lunch,Dining out,600.00,INR,-200.00,400.00,-200.00\n\n2026-12-24,Total balance",
        );
        let f2 = parse(&newer_text).unwrap();
        let newer = build(&analyse(&f2, 1, None, &typed).unwrap()).unwrap();
        let ko = crate::ingest::dedupe::compute("sw", &old.transactions);
        let kn = crate::ingest::dedupe::compute("sw", &newer.transactions);
        let old_keys: Vec<_> = ko.iter().map(|k| k.dedupe_key.clone()).collect();
        let fresh: Vec<_> = kn.iter().filter(|k| !old_keys.contains(&k.dedupe_key)).collect();
        assert_eq!(kn.len(), ko.len() + 1);
        assert_eq!(fresh.len(), 1, "only the new lunch row is new");
        assert_eq!(newer.transactions.last().unwrap().amount, -20_000);
    }

}
