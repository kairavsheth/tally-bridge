//! Column mapping: bank-specific header names -> date / particulars /
//! amount columns. Name-based matching first (synonym lists), data-based
//! inference as fallback so headerless or oddly-named exports still work.

use crate::error::{Error, Result};

use super::amount::CrDr;
use super::table;

#[derive(Debug, Clone)]
pub struct ColumnMap {
    pub date: usize,
    pub particulars: usize,
    /// Separate debit/credit columns (mutually exclusive per row)...
    pub debit: Option<usize>,
    pub credit: Option<usize>,
    /// ...or a single amount column,
    pub amount: Option<usize>,
    /// optionally with a Dr/Cr indicator column.
    pub drcr: Option<usize>,
    /// What a blank indicator cell means, when the column only ever spells
    /// out one side (e.g. credit-card statements marking just "Cr").
    pub drcr_blank: Option<CrDr>,
    /// The indicator column's header names both sides ("Debit / Credit",
    /// "Dr/Cr") but every cell is blank — a card statement with no credit in
    /// it. Which side the blanks mean is then decided from the declared
    /// summary totals (`super::resolve_unmarked_side`).
    pub drcr_unmarked: bool,
    /// Unique transaction reference (cheque/UTR/ref no), if present.
    pub reference: Option<usize>,
    /// Running (closing) balance column, if present.
    pub balance: Option<usize>,
    /// Who used the card (card statements' "Primary / Addon Customer Name"),
    /// if present — see [`split_card_holder`].
    pub card_holder: Option<usize>,
}

/// A card-holder cell → (name, the add-on card number it names). Card
/// statements print an add-on holder as "ABC KUMAR [Card No : 4567XXXXXX5678 ]"
/// and the primary holder by name alone.
pub fn split_card_holder(cell: &str) -> (Option<String>, Option<String>) {
    let cell = cell.trim();
    let (name, rest) = match cell.find(['[', '(']) {
        Some(i) => (&cell[..i], Some(&cell[i + 1..])),
        None => (cell, None),
    };
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let card = rest.and_then(|r| {
        let inner = r.split([']', ')']).next().unwrap_or(r);
        let value = inner.rsplit(':').next().unwrap_or(inner);
        let v: String = value.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '*').collect();
        (v.chars().filter(|c| c.is_ascii_digit()).count() >= 4).then_some(v)
    });
    ((!name.is_empty()).then_some(name), card)
}

/// Lowercase, strip punctuation, collapse separators: "AMOUNT(INR)" ->
/// "amount inr", "DR/CR" -> "dr cr".
pub fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (matches!(ch, '/' | '-' | '_' | '.') || ch.is_whitespace())
            && !out.ends_with(' ')
        {
            out.push(' ');
        }
    }
    out.trim().to_string()
}

fn find_contains(h: &[String], synonyms: &[&str]) -> Option<usize> {
    for syn in synonyms {
        if let Some(i) = h.iter().position(|x| x.contains(syn)) {
            return Some(i);
        }
    }
    None
}

fn find_equals(h: &[String], synonyms: &[&str]) -> Option<usize> {
    for syn in synonyms {
        if let Some(i) = h.iter().position(|x| x == syn) {
            return Some(i);
        }
    }
    None
}

pub fn map_columns(headers: &[String], body: &[Vec<String>]) -> Result<(ColumnMap, Vec<String>)> {
    let mut warnings: Vec<String> = Vec::new();
    let width = headers.len();
    let h: Vec<String> = headers.iter().map(|s| normalize(s)).collect();

    let date = match find_contains(
        &h,
        &["txn date", "tran date", "transaction date", "post date", "value date", "date"],
    ) {
        Some(i) => i,
        None => {
            warnings.push("no date header found; using the column with the most date-like values".into());
            column_where_most(body, width, table::date_like).ok_or_else(|| {
                Error::InvalidInput("could not identify a date column".into())
            })?
        }
    };

    // Optional reference (cheque/UTR/ref no) and running-balance columns,
    // identified by name. Mapping them keeps their (often all-digit) values
    // from being mistaken for amount columns below.
    let reference = find_contains(
        &h,
        &["chq ref", "cheque ref", "ref no", "reference", "utr", "rrn", "instrument", "transaction id", "txn id", "chq", "cheque"],
    );
    let balance = find_contains(&h, &["closing balance", "running balance", "balance"]);
    let card_holder = find_contains(
        &h,
        &["addon customer name", "add on customer name", "card holder", "cardholder", "card member", "name on card", "customer name"],
    );

    let named_drcr = find_contains(&h, &["dr cr", "cr dr"]);
    let mut drcr = named_drcr.or_else(|| find_equals(&h, &["type", "txn type", "transaction type"]));
    // Whether `drcr` is a column whose header names both sides (as opposed
    // to a "type" column that only might hold Cr/Dr values).
    let mut drcr_named_both = named_drcr.is_some();

    let mut debit = find_contains(&h, &["withdrawal", "debit"]).or_else(|| find_equals(&h, &["dr"]));
    let mut credit = find_contains(&h, &["deposit", "credit"]).or_else(|| find_equals(&h, &["cr"]));
    if debit.is_some() && debit == credit {
        // One header naming both sides ("Debit / Credit") is a Cr/Dr
        // indicator column, not a pair of amount columns.
        drcr = debit;
        drcr_named_both = true;
        debit = None;
        credit = None;
    } else if debit.is_some() != credit.is_some() {
        warnings.push("found only one of debit/credit by name; falling back to data-based detection".into());
        debit = None;
        credit = None;
    }

    // An indicator column must actually hold Cr/Dr-style values; "type"
    // headers often mean something else entirely (Domestic/International,
    // POS/UPI, ...), and trusting those would mis-sign every amount.
    let mut drcr_blank = None;
    let mut drcr_unmarked = false;
    if let Some(t) = drcr {
        match indicator_signals(body, t) {
            // Every cell blank under a header naming both sides: still the
            // indicator column, its blanks resolved later from the summary.
            None if drcr_named_both && body.iter().all(|r| r[t].trim().is_empty()) => {
                drcr_unmarked = true;
            }
            None => drcr = None,
            Some((has_cr, has_dr, has_blank)) => {
                if has_blank {
                    drcr_blank = match (has_cr, has_dr) {
                        (true, false) => Some(CrDr::Dr),
                        (false, true) => Some(CrDr::Cr),
                        _ => None,
                    };
                    match drcr_blank {
                        Some(b) => warnings.push(format!(
                            "blank '{}' values treated as {}",
                            headers[t],
                            if b == CrDr::Cr { "Cr" } else { "Dr" },
                        )),
                        None => warnings.push(format!(
                            "some '{}' values are blank; those amount signs are taken as-is",
                            headers[t],
                        )),
                    }
                }
            }
        }
    }
    let mut amount = if debit.is_some() { None } else { find_contains(&h, &["amount", "amt"]) };

    if debit.is_none() && amount.is_none() {
        let mut cands: Vec<usize> = (0..width)
            .filter(|&i| {
                i != date
                    && Some(i) != drcr
                    && Some(i) != reference
                    && Some(i) != balance
                    && mostly_amounts(body, i)
            })
            .collect();
        // With 3+ all-amount columns the last is almost always the running
        // balance; drop from the right until two remain.
        while cands.len() > 2 {
            let dropped = cands.pop().unwrap();
            warnings.push(format!(
                "ignoring column '{}' (assumed running balance / extra amount column)",
                headers[dropped]
            ));
        }
        match cands.len() {
            2 => {
                warnings.push("amount columns guessed by position: debit first, credit second".into());
                debit = Some(cands[0]);
                credit = Some(cands[1]);
            }
            1 => {
                warnings.push("amount column identified from data".into());
                amount = Some(cands[0]);
            }
            _ => return Err(Error::InvalidInput("could not identify amount column(s)".into())),
        }
    }

    let particulars = match find_contains(
        &h,
        &["narration", "particular", "description", "detail", "remark"],
    ) {
        Some(i) => i,
        None => {
            warnings.push("no narration header found; using the longest text column".into());
            let taken = [Some(date), debit, credit, amount, drcr, reference, balance, card_holder];
            (0..width)
                .filter(|i| !taken.contains(&Some(*i)))
                .max_by_key(|&i| body.iter().map(|r| r[i].len()).sum::<usize>())
                .ok_or_else(|| {
                    Error::InvalidInput("could not identify a particulars/narration column".into())
                })?
        }
    };

    Ok((
        ColumnMap { date, particulars, debit, credit, amount, drcr, drcr_blank, drcr_unmarked, reference, balance, card_holder },
        warnings,
    ))
}

/// Read a cell as a Cr/Dr indicator ("Cr", "DEBIT", "withdrawal", ...).
pub fn indicator_value(s: &str) -> Option<CrDr> {
    match normalize(s).as_str() {
        "cr" | "c" | "credit" | "dep" | "deposit" => Some(CrDr::Cr),
        "dr" | "d" | "debit" | "w" | "wd" | "withdrawal" => Some(CrDr::Dr),
        _ => None,
    }
}

/// Check column `i` really is a Cr/Dr indicator: every non-empty value is
/// an indicator word (and there is at least one). Returns which sides
/// appear and whether any cells are blank.
pub fn indicator_signals(body: &[Vec<String>], i: usize) -> Option<(bool, bool, bool)> {
    let mut has_cr = false;
    let mut has_dr = false;
    let mut has_blank = false;
    for r in body {
        let v = r[i].trim();
        if v.is_empty() {
            has_blank = true;
            continue;
        }
        match indicator_value(v)? {
            CrDr::Cr => has_cr = true,
            CrDr::Dr => has_dr = true,
        }
    }
    (has_cr || has_dr).then_some((has_cr, has_dr, has_blank))
}

/// Column where the predicate holds for a majority of rows.
fn column_where_most(
    body: &[Vec<String>],
    width: usize,
    pred: impl Fn(&str) -> bool,
) -> Option<usize> {
    (0..width)
        .map(|i| (i, body.iter().filter(|r| i < r.len() && pred(&r[i])).count()))
        .filter(|&(_, n)| n * 2 > body.len())
        .max_by_key(|&(_, n)| n)
        .map(|(i, _)| i)
}

/// Nearly all non-empty values in the column parse as amounts.
fn mostly_amounts(body: &[Vec<String>], i: usize) -> bool {
    let mut non_empty = 0usize;
    let mut amounts = 0usize;
    for r in body {
        let v = r[i].trim();
        if !v.is_empty() {
            non_empty += 1;
            if table::amount_like(v) {
                amounts += 1;
            }
        }
    }
    non_empty > 0 && amounts * 10 >= non_empty * 9
}
