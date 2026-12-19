//! Bank-agnostic statement parsing.
//!
//! Takes any text-based statement export — unknown bank, unknown (possibly
//! multi-character) delimiter, metadata above, footers below — and isolates
//! the transaction table as structured data. No bank-specific templates:
//! everything is signal-based (column-count consistency, date-like and
//! amount-like values, banking header keywords).
//!
//! Pipeline:
//! 1. `layout` — pick how the file is structured: a delimiter (`,`, `~|~`,
//!    `^|^`, `|||`, ...) or, for column-aligned exports, fixed-width columns.
//! 2. `table` — find the largest contiguous region that looks like
//!    transactions; strip headers/footers/repeated headers.
//! 3. `entity` — pull the account/card/demat number from the metadata.
//! 4. `columns` — map bank-specific column names onto date, particulars
//!    and amount (debit/credit pair, or amount + Cr/Dr).
//! 5. `balances` — pull opening/closing/total figures from the summary.
//!
//! Output: normalized transactions (date, particulars, signed paise) plus
//! the statement's key balances.

pub mod amount;
pub mod balances;
pub mod columns;
pub mod delimiter;
pub mod entity;
pub mod fixed_width;
pub mod period;
pub mod table;

use crate::error::{Error, Result};
use crate::models::{ParsedStatement, ParsedTransaction};

/// How a statement file is structured.
enum Layout {
    /// A (possibly multi-character) delimiter.
    Delimited(String),
    /// Column-aligned: half-open char ranges per column.
    FixedWidth(Vec<(usize, usize)>),
}

impl Layout {
    fn rows(&self, lines: &[&str]) -> Vec<Vec<String>> {
        match self {
            Layout::Delimited(d) => lines
                .iter()
                .map(|l| {
                    delimiter::split_line(l, d)
                        .into_iter()
                        .map(|f| f.trim().to_string())
                        .collect()
                })
                .collect(),
            Layout::FixedWidth(cols) => fixed_width::grid(lines, cols),
        }
    }
}

/// Count transaction-shaped rows in a grid's best region — used to compare
/// candidate layouts.
fn region_strength(rows: &[Vec<String>]) -> usize {
    table::find_transaction_region(rows)
        .map(|r| rows[r.start..r.end].iter().filter(|x| table::transaction_like(x)).count())
        .unwrap_or(0)
}

/// The transaction table of a tabular export, isolated from the surrounding
/// metadata/footers but **not** yet column-mapped. Both the bank-statement
/// parser ([`parse`]) and the expense-report parser build on this so layout
/// and region detection stay a single source of truth.
#[derive(Debug, Clone)]
pub struct ExtractedTable {
    /// Header row, padded to `width` with `Column N` placeholders for blanks.
    pub headers: Vec<String>,
    /// Transaction-shaped rows of the dominant width (page furniture dropped).
    pub body: Vec<Vec<String>>,
    pub width: usize,
    /// `,`, `~|~`, ... or `fixed-width`.
    pub delimiter: String,
    /// The delimiter when the file is delimited (for the balances scanner).
    pub delim_for_balances: Option<String>,
    /// Raw metadata lines above the table, each wrapped as a one-cell row so a
    /// fixed-width slice can't cut an account number across columns.
    pub meta_lines: Vec<Vec<String>>,
    pub skipped_leading: usize,
    pub skipped_trailing: usize,
    pub warnings: Vec<String>,
}

/// Isolate the transaction table from a pre-split set of lines: pick the
/// layout, find the transaction region, recover the header row, and keep only
/// the transaction-shaped body rows.
pub fn extract_table(lines: &[&str]) -> Result<ExtractedTable> {
    if lines.is_empty() {
        return Err(Error::InvalidInput("file is empty".into()));
    }
    let mut warnings: Vec<String> = Vec::new();

    let layout = choose_layout(lines).ok_or_else(|| {
        Error::InvalidInput(
            "could not detect a delimiter or fixed-width columns; the file does not look like a tabular export"
                .into(),
        )
    })?;
    let delim_for_balances = match &layout {
        Layout::Delimited(d) => Some(d.clone()),
        Layout::FixedWidth(_) => None,
    };

    let rows = layout.rows(lines);
    let region = table::find_transaction_region(&rows).ok_or_else(|| {
        Error::InvalidInput("could not locate a transaction table in the file".into())
    })?;

    let mut headers: Vec<String> = match region.header {
        Some(i) => rows[i].clone(),
        None => {
            warnings.push("no header row detected; columns identified from data alone".into());
            Vec::new()
        }
    };
    headers.resize(region.width, String::new());
    for (i, name) in headers.iter_mut().enumerate() {
        if name.trim().is_empty() {
            *name = format!("Column {}", i + 1);
        }
    }

    let meta_end = region.header.unwrap_or(region.start);
    let meta_lines: Vec<Vec<String>> =
        lines[..meta_end].iter().map(|l| vec![l.to_string()]).collect();

    // Keep only transaction-shaped rows inside the region; this drops repeated
    // page headers and stray separator lines.
    let body: Vec<Vec<String>> = rows[region.start..region.end]
        .iter()
        .filter(|r| r.len() == region.width && table::transaction_like(r))
        .cloned()
        .collect();

    let delimiter = delim_for_balances.clone().unwrap_or_else(|| "fixed-width".into());

    Ok(ExtractedTable {
        headers,
        body,
        width: region.width,
        delimiter,
        delim_for_balances,
        meta_lines,
        skipped_leading: region.start,
        skipped_trailing: rows.len() - region.end,
        warnings,
    })
}

/// Choose the layout that yields the most transactions. A delimiter wins
/// ties (it is the common case); fixed-width has to genuinely parse more.
fn choose_layout(lines: &[&str]) -> Option<Layout> {
    let delim = delimiter::detect(lines).map(Layout::Delimited);
    let fixed = fixed_width::detect(lines).map(Layout::FixedWidth);
    match (delim, fixed) {
        (Some(d), Some(f)) => {
            if region_strength(&f.rows(lines)) > region_strength(&d.rows(lines)) {
                Some(f)
            } else {
                Some(d)
            }
        }
        (d, f) => d.or(f),
    }
}

/// A statement file as text for [`parse`]: a workbook (.xls / .xlsx / .xlsm /
/// .ods — or bytes that look like one) becomes one tab-separated line per row
/// of its largest sheet; anything else is read as (lossy UTF-8) text.
pub fn read_text(path: &std::path::Path, bytes: &[u8]) -> Result<String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let ole = bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]);
    let zip = bytes.starts_with(b"PK\x03\x04");
    if !(matches!(ext.as_str(), "xls" | "xlsx" | "xlsm" | "xlsb" | "ods") || ole || zip) {
        return Ok(String::from_utf8_lossy(bytes).into_owned());
    }
    // `read_sheets` picks the reader by extension; force the workbook reader.
    let as_book = if matches!(ext.as_str(), "csv" | "txt" | "tsv") { path.with_extension("xls") } else { path.to_path_buf() };
    let sheets = crate::trades::sheet::read_sheets(&as_book, bytes)?;
    let sheet = sheets
        .into_iter()
        .max_by_key(|s| s.rows.iter().map(|r| r.iter().filter(|c| !c.trim().is_empty()).count()).sum::<usize>())
        .ok_or_else(|| Error::InvalidInput("the workbook has no sheets".into()))?;
    let clean = |c: &str| c.replace(['\t', '\r', '\n'], " ").trim().to_string();
    Ok(sheet
        .rows
        .iter()
        .map(|r| r.iter().map(|c| clean(c)).collect::<Vec<_>>().join("\t"))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Parse a statement export into a normalized, structured result.
pub fn parse(content: &str) -> Result<ParsedStatement> {
    let lines: Vec<&str> = content.lines().collect();
    let table = extract_table(&lines)?;
    let ExtractedTable {
        headers, body, delimiter, delim_for_balances, meta_lines, skipped_leading,
        skipped_trailing, mut warnings, ..
    } = table;

    // Extract the entity from the raw metadata lines (see `extract_table`).
    let entity = entity::extract(&meta_lines);
    let period = period::extract(&meta_lines);
    if entity.is_none() {
        warnings.push(
            "could not find an account/card/folio number in the statement metadata".into(),
        );
    }

    let (mut cm, mut col_warnings) = columns::map_columns(&headers, &body)?;
    warnings.append(&mut col_warnings);
    let balances = balances::extract(&lines, delim_for_balances.as_deref());
    if cm.drcr_unmarked {
        resolve_unmarked_side(&mut cm, &headers, &body, &balances, &mut warnings);
    }

    let mut transactions = Vec::with_capacity(body.len());
    let mut bad_rows = 0usize;
    let mut sign_warned = false;
    for row in &body {
        let Some(txn_date) = table::parse_date(&row[cm.date]) else {
            bad_rows += 1;
            continue;
        };
        let Some(amount) = row_amount(row, &cm, &mut sign_warned, &mut warnings) else {
            bad_rows += 1;
            continue;
        };
        let reference = cm
            .reference
            .and_then(|i| row.get(i))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let running_balance = cm
            .balance
            .and_then(|i| row.get(i))
            .and_then(|s| amount::parse(s).map(|(p, _)| p));
        let (card_holder, card_holder_card) =
            cm.card_holder.and_then(|i| row.get(i)).map(|c| columns::split_card_holder(c)).unwrap_or_default();
        transactions.push(ParsedTransaction {
            txn_date,
            particulars: row[cm.particulars].clone(),
            amount,
            reference,
            running_balance,
            raw: row.clone(),
            card_holder,
            card_holder_card,
        });
    }
    if bad_rows > 0 {
        warnings.push(format!(
            "{bad_rows} row(s) inside the table could not be parsed and were skipped"
        ));
    }
    if transactions.is_empty() {
        return Err(Error::InvalidInput(
            "a table was found but no transaction rows could be parsed".into(),
        ));
    }

    transactions.sort_by_key(|txn| txn.txn_date);

    Ok(ParsedStatement {
        entity,
        period_from: period.map(|p| p.0),
        period_to: period.map(|p| p.1),
        delimiter,
        headers,
        transactions,
        balances,
        skipped_leading,
        skipped_trailing,
        warnings,
    })
}

/// The indicator column is blank on every row (a card statement with only
/// purchases, say — such statements mark only credits): decide which side
/// the blanks mean from the declared summary totals. The unsigned amounts'
/// sum is compared with the declared debits and credits; the nearer one wins
/// (a card's finance charges sit outside "Purchases / Debits", so the match
/// needn't be exact). With no declared totals the amounts stay as printed.
fn resolve_unmarked_side(
    cm: &mut columns::ColumnMap,
    headers: &[String],
    body: &[Vec<String>],
    balances: &crate::models::StatementBalances,
    warnings: &mut Vec<String>,
) {
    let Some(a) = cm.amount else { return };
    let t = cm.drcr.expect("drcr_unmarked implies an indicator column");
    let sum: i64 = body.iter().filter_map(|r| amount::parse(&r[a])).map(|(p, _)| p.abs()).sum();
    let side = match (balances.total_debits, balances.total_credits) {
        (Some(d), Some(c)) if (d - sum).abs() < (c - sum).abs() => Some(amount::CrDr::Dr),
        (Some(d), Some(c)) if (c - sum).abs() < (d - sum).abs() => Some(amount::CrDr::Cr),
        (Some(d), None) if d > 0 => Some(amount::CrDr::Dr),
        (None, Some(c)) if c > 0 => Some(amount::CrDr::Cr),
        _ => None,
    };
    if let Some(b) = side {
        cm.drcr_blank = Some(b);
        warnings.push(format!(
            "every '{}' value is blank; treated as {} (matches the declared {})",
            headers[t],
            if b == amount::CrDr::Cr { "Cr" } else { "Dr" },
            if b == amount::CrDr::Cr { "credits" } else { "debits" },
        ));
    }
}

/// Resolve the signed amount (paise; credit positive, debit negative) for
/// one row, from either a debit/credit column pair or a single amount
/// column with a Cr/Dr indicator.
fn row_amount(
    row: &[String],
    cm: &columns::ColumnMap,
    sign_warned: &mut bool,
    warnings: &mut Vec<String>,
) -> Option<i64> {
    if let (Some(d), Some(c)) = (cm.debit, cm.credit) {
        let dp = amount::parse(&row[d]).map(|(p, _)| p.abs()).unwrap_or(0);
        let cp = amount::parse(&row[c]).map(|(p, _)| p.abs()).unwrap_or(0);
        return match (dp, cp) {
            (0, 0) => None,
            (d, 0) => Some(-d),
            (0, c) => Some(c),
            // Both populated (rare): net them, but flag it.
            (d, c) => {
                if !*sign_warned {
                    warnings.push(
                        "some rows had both debit and credit populated; amounts were netted"
                            .into(),
                    );
                    *sign_warned = true;
                }
                Some(c - d)
            }
        };
    }

    let a = cm.amount?;
    let (value, marker) = amount::parse(&row[a])?;
    if let Some(m) = marker {
        return Some(match m {
            amount::CrDr::Cr => value.abs(),
            amount::CrDr::Dr => -value.abs(),
        });
    }
    if let Some(t) = cm.drcr {
        let ind = columns::indicator_value(&row[t])
            .or(if row[t].trim().is_empty() { cm.drcr_blank } else { None });
        if let Some(m) = ind {
            return Some(match m {
                amount::CrDr::Cr => value.abs(),
                amount::CrDr::Dr => -value.abs(),
            });
        }
    }
    if !*sign_warned {
        warnings.push("no Cr/Dr indicator found; amount signs taken as-is from the file".into());
        *sign_warned = true;
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    const BANK_CSV: &str = "\
HDFC BANK LTD.
Statement of account
Account No : 50100123456789
Statement Period : 01/01/2026 to 31/01/2026

Date,Narration,Chq/Ref No,Withdrawal Amt,Deposit Amt,Closing Balance
01/01/26,ATM WITHDRAWAL MUMBAI,REF001,500.00,,9500.00
02/01/26,SALARY JAN ACME CORP,NEFT123,,50000.00,59500.00
03/01/26,UPI/AMAZON/PAYMENT,UPI456,1234.56,,58265.44

Closing Balance,,,,,58265.44
STATEMENT DISCLAIMER: This is a system generated report
";

    #[test]
    fn parses_comma_csv_with_metadata_and_footer() {
        let p = parse(BANK_CSV).unwrap();
        assert_eq!(p.delimiter, ",");
        assert_eq!(p.entity.as_deref(), Some("50100123456789"));
        assert_eq!(p.transactions.len(), 3);
        assert_eq!(p.transactions[0].txn_date, date(2026, 1, 1));
        assert_eq!(p.transactions[0].amount, -50_000); // 500.00 Dr
        assert_eq!(p.transactions[1].amount, 5_000_000); // 50,000.00 Cr
        assert_eq!(p.transactions[2].amount, -123_456);
        assert_eq!(p.transactions[1].particulars, "SALARY JAN ACME CORP");
        assert!(p.skipped_leading >= 5);
        assert!(p.skipped_trailing >= 2);
    }

    const TILDE_PIPE: &str = "\
AXIS SECURITIES - TRANSACTION REPORT
Client ID~|~XD4459921
Generated~|~05-02-2026 11:00
TXN DATE~|~PARTICULARS~|~DR/CR~|~AMOUNT(INR)
01-01-2026~|~UPI/AMAZON PAY~|~DR~|~500.00
02-01-2026~|~NEFT ACME SUPPLIES~|~CR~|~1,500.50
03-01-2026~|~CARD ANNUAL FEE~|~DR~|~118.00
TOTAL~|~~|~~|~2,118.50
";

    #[test]
    fn parses_multichar_delimiter_with_drcr_column() {
        let p = parse(TILDE_PIPE).unwrap();
        assert_eq!(p.delimiter, "~|~");
        assert_eq!(p.entity.as_deref(), Some("XD4459921"));
        assert_eq!(p.transactions.len(), 3); // TOTAL footer dropped
        assert_eq!(p.transactions[0].amount, -50_000);
        assert_eq!(p.transactions[1].amount, 150_050);
        assert_eq!(p.transactions[2].amount, -11_800);
    }

    const TRIPLE_PIPE: &str = "\
ICICI BANK CREDIT CARD STATEMENT
Card No: 4111XXXXXXXX1111

DATE|||PARTICULARS|||DEBIT|||CREDIT
01-01-2026|||POS AMAZON RETAIL|||999.00|||
02-01-2026|||REFUND AMAZON|||{}|||999.00

DATE|||PARTICULARS|||DEBIT|||CREDIT
03-01-2026|||UPI SWIGGY|||250.50|||
Total||||||1249.50|||
";

    #[test]
    fn bridges_page_breaks_and_drops_repeated_headers() {
        let src = TRIPLE_PIPE.replace("{}", "");
        let p = parse(&src).unwrap();
        assert_eq!(p.delimiter, "|||");
        assert_eq!(p.entity.as_deref(), Some("4111XXXXXXXX1111"));
        assert_eq!(p.transactions.len(), 3);
        assert_eq!(p.transactions[0].amount, -99_900);
        assert_eq!(p.transactions[1].amount, 99_900);
        assert_eq!(p.transactions[2].amount, -25_050);
    }

    // Credit-card statement shape: a single "Debit /Credit" indicator
    // column where blank means Dr and only credits are marked, a "Transaction
    // type" column that is NOT a Cr/Dr indicator, dates with times, and a
    // same-width rewards table after the transactions.
    const CC_TILDE_PIPE: &str = "\
Name~|~SAMPLE CUSTOMER
Payment Due Date~|~05/06/2026
Total Amount Due~|~1,10,900.00

Account Summary
Opening Bal~|~-~|~Payment / Credit~|~+~|~Purchases / Debits~|~+~|~Finance Charges~|~=~|~Total Dues
48,043.87~|~-~|~80,958.13~|~+~|~1,43,814.58~|~+~|~0.00~|~=~|~1,10,900.00

Card No: 4375 46XX XXXX 8164

Domestic / International Transactions
Transaction type~|~Primary / Addon Customer Name~|~DATE~|~Description~|~AMT~|~Debit /Credit~|~REWARDS
Domestic~|~MR SAMPLE ~|~16/04/2026 13:49:56~|~COFFEE SHOP BANGALORE ~|~866.00~|~~|~+ 25
Domestic~|~MR SAMPLE ~|~24/04/2026 00:00:00~|~INSURANCE REFUND ~|~32,884.00~|~Cr~|~
International~|~MR SAMPLE ~|~06/05/2026 09:05:44~|~CREDIT CARD PAYMENT Net Banking (Ref# 0000506015097831)~|~6,335.72~|~Cr~|~
Domestic~|~MR SAMPLE ~|~08/05/2026 22:04:11~|~RESTO MUMBAI ~|~1,223.00~|~~|~+ 40

Reward Points Summary
Opening Balance~|~Earned~|~Disbursed~|~Adjusted/Lapsed~|~Closing Balance~|~Expiring in 30 days~|~Expiring in 60 days
24,637~|~4,765~|~3,298~|~1,095~|~25,009~|~0~|~0
";

    #[test]
    fn parses_cc_statement_with_combined_drcr_indicator() {
        let p = parse(CC_TILDE_PIPE).unwrap();
        assert_eq!(p.delimiter, "~|~");
        assert_eq!(p.entity.as_deref(), Some("4375 46XX XXXX 8164"));
        assert_eq!(p.transactions.len(), 4);
        assert_eq!(p.transactions[0].txn_date, date(2026, 4, 16));
        assert_eq!(p.transactions[0].amount, -86_600); // blank indicator = Dr
        assert_eq!(p.transactions[1].amount, 3_288_400); // explicit Cr
        assert_eq!(p.transactions[2].amount, 633_572);
        assert_eq!(p.transactions[3].amount, -122_300);
        assert_eq!(p.transactions[0].particulars, "COFFEE SHOP BANGALORE");
        assert!(p.warnings.iter().any(|w| w.contains("blank") && w.contains("Dr")));
    }

    // The same card layout in a month with no payment or refund: the
    // "Debit /Credit" column is blank on every row, so nothing says which
    // side the blanks mean — the summary does (Payment / Credit 0.00,
    // Purchases / Debits > 0). Finance charges are rows of the table but a
    // separate summary term, so the declared debits include them.
    const CC_TILDE_PIPE_DEBITS_ONLY: &str = "\
Name~|~SAMPLE CUSTOMER

Account Summary
Opening Bal~|~-~|~Payment / Credit~|~+~|~Purchases / Debits~|~+~|~Finance Charges~|~=~|~Total Dues
305.17~|~-~|~0.00~|~+~|~1,461.92~|~+~|~54.59~|~=~|~1,822.00

Card No: 4375 46XX XXXX 8164

Domestic / International Transactions
Transaction type~|~Primary / Addon Customer Name~|~DATE~|~Description~|~AMT~|~Debit /Credit~|~REWARDS
Domestic~|~MR SAMPLE ~|~19/06/2026 10:00:00~|~UPI-BIG BASKET ~|~842.92~|~~|~+ 20
Domestic~|~MR SAMPLE ~|~08/07/2026 21:00:00~|~Swiggy Food ~|~501.00~|~~|~+ 12
Domestic~|~MR SAMPLE ~|~09/07/2026 00:00:00~|~LATE FEE ~|~100.00~|~~|~
Domestic~|~MR SAMPLE ~|~09/07/2026 00:00:00~|~IGST RATE 18.0 ~|~18.00~|~~|~
Domestic~|~MR SAMPLE ~|~16/07/2026 00:00:00~|~FINANCE CHARGES ~|~8.65~|~~|~
Domestic~|~MR SAMPLE ~|~16/07/2026 00:00:00~|~FINANCE CHARGES ~|~45.94~|~~|~
";

    #[test]
    fn cc_statement_with_no_credits_reads_blank_indicator_as_dr() {
        let p = parse(CC_TILDE_PIPE_DEBITS_ONLY).unwrap();
        assert_eq!(p.transactions.len(), 6);
        assert!(p.transactions.iter().all(|t| t.amount < 0), "{:?}", p.transactions);
        assert_eq!(p.transactions[0].amount, -84_292);
        assert_eq!(p.balances.total_debits, Some(151_651)); // purchases + finance charges
        assert_eq!(p.balances.total_credits, Some(0));
        let sum: i64 = p.transactions.iter().map(|t| t.amount).sum();
        assert_eq!(sum, -151_651);
        assert!(p.warnings.iter().any(|w| w.contains("every") && w.contains("Dr")));
    }

    // Column-aligned (fixed-width), multipage: a dash ruler defines the
    // columns, narration wraps onto a continuation line, separate
    // Withdrawal/Deposit columns; the header block, column headers and rulers
    // repeat on every page, a "**Continue**" marker sits between pages, and
    // only the last page carries the STATEMENT SUMMARY block. Built with exact
    // spacing so the ruler and data line up.
    const MULTIPAGE: &str = "\
HDFC BANK Ltd.                Page No.: 1
Account No     : xxxxxxxx3582   Imperia
Statement From : 01/05/2026  To: 02/05/2026
--------  ----------------------  ------------  ------------  --------------
Date      Narration               Withdrawal    Deposit       Closing Balance
--------  ----------------------  ------------  ------------  --------------

01/05/26  NET BANKING SI PPFCO    1,500.00                    -1,462.16
          NTRIBUTION
                              **Continue**


HDFC BANK Ltd.                Page No.: 2
Account No     : xxxxxxxx3582   Imperia
Statement From : 01/05/2026  To: 02/05/2026
--------  ----------------------  ------------  ------------  --------------
Date      Narration               Withdrawal    Deposit       Closing Balance
--------  ----------------------  ------------  ------------  --------------

02/05/26  SWEEP-IN CREDIT                       1,463.00      -749,998.16

         STATEMENT SUMMARY  :-
           Opening Balance         Closing Bal
                 37.84             251.84
";

    #[test]
    fn parses_a_multipage_fixed_width_statement() {
        let p = parse(MULTIPAGE).unwrap();
        assert_eq!(p.delimiter, "fixed-width");
        assert_eq!(p.entity.as_deref(), Some("xxxxxxxx3582"));
        // One transaction from each page — proves multipage stitching.
        assert_eq!(p.transactions.len(), 2);
        assert_eq!(p.transactions[0].amount, -150_000); // page 1 withdrawal
        assert_eq!(p.transactions[1].amount, 146_300); // page 2 deposit
        // The wrapped narration is folded back together, and the
        // "**Continue**" marker is not folded into it.
        assert_eq!(p.transactions[0].particulars, "NET BANKING SI PPFCONTRIBUTION");
        assert_eq!(p.balances.opening, Some(3784));
        assert_eq!(p.balances.closing, Some(25184));
    }

    #[test]
    fn rejects_non_tabular_text() {
        assert!(parse("Dear customer,\nyour statement is attached.\nRegards\n").is_err());
    }

    /// A credit-card statement exported as a workbook (the shape of a real
    /// one, with made-up values): merged-cell blanks, a "date / time" column,
    /// a REWARDS column beside AMT, a "Debit / Credit" column marking only
    /// "Cr", the holder column naming add-on cards, a summary written as a
    /// sum, and a reward-points block below.
    #[test]
    fn card_statement_workbook_layout() {
        let row = |cells: &[(usize, &str)]| {
            let mut r = vec![String::new(); 24];
            for (i, v) in cells {
                r[*i] = v.to_string();
            }
            r.join("\t")
        };
        let txn = |holder: &str, date: &str, desc: &str, pts: &str, amt: &str, cr: bool| {
            row(&[(0, "Domestic"), (4, holder), (9, date), (12, desc), (18, pts), (20, amt), (23, if cr { "Cr" } else { "" })])
        };
        let lines = vec![
            row(&[(0, "Name"), (4, "TEST PRIMARY HOLDER")]),
            row(&[(0, "Address"), (13, "Credit Card No.: 999999XXXXXX4321")]),
            row(&[(0, "Statement Date"), (4, "18 Sep, 2026")]),
            String::new(),
            row(&[(0, "Opening Bal"), (4, "-"), (5, "Payment / Credit"), (9, "+"), (10, "Purchase / Debits"), (14, "+"), (15, "Finance Charges"), (19, "="), (20, "Total Dues")]),
            row(&[(0, "1,000.00"), (5, "600.00"), (10, "350.50"), (15, "0.00"), (20, "751.00")]),
            String::new(),
            row(&[(0, "Transaction type"), (4, "Primary / Addon Customer Name"), (9, "Date & Time"), (12, "Description"), (18, "REWARDS"), (20, "AMT"), (23, "Debit / Credit")]),
            txn("TEST PRIMARY HOLDER", "20/08/2026 / 10:15", "GROCERY STORE MUMBAI", "+ 12", "200.50", false),
            txn("TEST ADDON HOLDER [Card No : 4567XXXXXX5678 ]", "21/08/2026 / 18:30", "FUEL STATION PUNE", "+ 3", "150.00", false),
            txn("TEST PRIMARY HOLDER", "05/09/2026 / 09:00", "CREDIT CARD PAYMENT (Ref# 123456)", "", "600.00", true),
            String::new(),
            row(&[(0, "Reward Points Summary")]),
            row(&[(0, "Opening Balance"), (4, "Earned"), (7, "Redeemed")]),
            row(&[(0, "12,345"), (4, "15"), (7, "0")]),
        ];
        let p = parse(&lines.join("\n")).unwrap();
        assert_eq!(p.transactions.len(), 3);
        let amounts: Vec<i64> = p.transactions.iter().map(|t| t.amount).collect();
        assert_eq!(amounts, vec![-20050, -15000, 60000]);
        assert_eq!(p.transactions[1].txn_date, NaiveDate::from_ymd_opt(2026, 8, 21).unwrap());
        assert_eq!(p.transactions[0].card_holder.as_deref(), Some("TEST PRIMARY HOLDER"));
        assert_eq!(p.transactions[0].card_holder_card, None);
        assert_eq!(p.transactions[1].card_holder.as_deref(), Some("TEST ADDON HOLDER"));
        assert_eq!(p.transactions[1].card_holder_card.as_deref(), Some("4567XXXXXX5678"));
        assert_eq!(p.entity.as_deref().map(|e| &e[e.len() - 4..]), Some("4321"));
        // The summary is a sum: operators are not labels; the points block
        // is not the account's opening balance.
        assert_eq!(p.balances.opening, Some(100_000));
        assert_eq!(p.balances.total_credits, Some(60_000));
        assert_eq!(p.balances.total_debits, Some(35_050));
        assert_eq!(p.balances.closing, Some(75_100));
    }

}

