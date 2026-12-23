//! Voucher generation: a classified `ledger_entries` row -> Tally voucher XML.
//!
//! Voucher type comes from the **account groups of both ledgers** (the
//! Cash/Bank/OD/Loan/External matrix in `tally::xml::voucher_type`): money
//! (Cash/Bank, not OD) on both sides is a **Contra**, money debit only a
//! **Receipt**, money credit only a **Payment**, and neither (e.g. an OD or a
//! cross-posting mirror against an external head) a **Journal**.
//!
//! The double entry is already encoded in the row (which ledger is debit vs
//! credit), so we pass the stored ledgers straight through; `tally::xml`
//! applies Tally's debit-negative / credit-positive sign convention.

pub mod trade;

use crate::error::{Error, Result};
use crate::models::{LedgerEntryRow, SplitLine};
use crate::tally::xml;

/// A rendered voucher ready to post: the stable remote id (idempotency key)
/// and the `<TALLYMESSAGE>` body (which already names the voucher type).
#[derive(Debug, Clone)]
pub struct RenderedVoucher {
    pub remote_id: String,
    pub message: String,
}

/// Stable per-entry Tally REMOTEID. A re-push with the same id ALTERs the
/// existing voucher instead of creating a duplicate.
pub fn remote_id(entry_id: i64) -> String {
    format!("TALLYBRIDGE-{entry_id}")
}

/// The narration a voucher carries: the user's narration, else the preserved
/// original statement narration (counterparty, UTR / cheque no.) — the
/// editable narration defaults to blank at import, and a voucher must never
/// reach Tally without its audit trail.
pub fn push_narration(entry: &LedgerEntryRow) -> &str {
    let own = entry.narration.trim();
    if !own.is_empty() {
        return own;
    }
    entry.statement_narration.as_deref().map(str::trim).unwrap_or("")
}

/// Render the `<TALLYMESSAGE>` block for one classified entry. `debit_money`
/// / `credit_money` say whether each side is a *money* ledger (cash, or a bank
/// that is not an OD — `group_roles::is_money`, from the ledger cache); they
/// decide the voucher type via the Cash/Bank/OD/Loan/External matrix.
pub fn render_tally_message(
    entry: &LedgerEntryRow,
    debit_money: bool,
    credit_money: bool,
) -> Result<RenderedVoucher> {
    let debit = entry.debit_ledger_name.as_deref().filter(|s| !s.is_empty());
    let credit = entry.credit_ledger_name.as_deref().filter(|s| !s.is_empty());
    let (Some(debit), Some(credit)) = (debit, credit) else {
        return Err(Error::InvalidInput(format!(
            "entry {} is not fully classified (both ledger sides required)",
            entry.id
        )));
    };

    let vtype = xml::voucher_type(debit_money, credit_money);
    let remote_id = remote_id(entry.id);
    let message = xml::voucher_message(
        &remote_id,
        vtype,
        entry.entry_date,
        push_narration(entry),
        debit,
        credit,
        entry.amount,
    );
    Ok(RenderedVoucher { remote_id, message })
}

/// Render a **split** entry: the bank line for the full amount against one
/// line per split line (ledger names as given — the caller resolves them
/// live), in one voucher. The counterpart lines are never money (external
/// heads or a cross-posted line's loan ledger), so the type follows the bank
/// side alone: a deposit is a Receipt, a withdrawal a Payment (an OD bank: a
/// Journal).
pub fn render_split_message(entry: &LedgerEntryRow, bank_money: bool, lines: &[SplitLine]) -> Result<RenderedVoucher> {
    let bank_debit = entry.debit_locked;
    let bank = if bank_debit { &entry.debit_ledger_name } else { &entry.credit_ledger_name };
    let bank = bank.as_deref().filter(|s| !s.is_empty()).ok_or_else(|| {
        Error::InvalidInput(format!("entry {} has no bank ledger", entry.id))
    })?;
    if lines.len() < 2 {
        return Err(Error::InvalidInput(format!("entry {} has no split lines", entry.id)));
    }
    let total: i64 = lines.iter().map(|l| l.amount).sum();
    if total != entry.amount {
        return Err(Error::InvalidInput(format!(
            "entry {}: the split lines don't add up to the entry's amount",
            entry.id
        )));
    }
    let mut vl = vec![xml::VoucherLine { ledger: bank, debit: bank_debit, amount_paise: entry.amount }];
    for l in lines {
        // A negative line is a deduction: it sits on the bank's own side.
        vl.push(xml::VoucherLine { ledger: &l.ledger_name, debit: bank_debit == (l.amount < 0), amount_paise: l.amount.abs() });
    }
    let (dm, cm) = if bank_debit { (bank_money, false) } else { (false, bank_money) };
    let vtype = xml::voucher_type(dm, cm);
    let remote_id = remote_id(entry.id);
    let message = xml::voucher_message_lines(&remote_id, vtype, entry.entry_date, push_narration(entry), &vl);
    Ok(RenderedVoucher { remote_id, message })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_entry() -> LedgerEntryRow {
        LedgerEntryRow {
            card_holder: None,
            counterparty: None,
            id: 7,
            statement_id: 1,
            entry_date: chrono::NaiveDate::from_ymd_opt(2025, 5, 2).unwrap(),
            debit_ledger_guid: Some("d".into()),
            credit_ledger_guid: Some("c".into()),
            debit_ledger_name: Some("HDFC Bank A/c".into()),
            credit_ledger_name: Some("Suspense".into()),
            debit_locked: false,
            credit_locked: false,
            amount: 50000,
            narration: "test".into(),
            running_balance: None,
            status: "valid".into(),
            deleted: false,
            deleted_comment: None,
            overridden: false,
            override_comment: None,
            contra_status: "none".into(),
            contra_partner: None,
            fund_transfer_status: "none".into(),
            fund_transfer_partner: None,
            cross_post_status: "none".into(),
            cross_post_partner: None,
            is_mirror: false,
            tally_voucher_id: None,
            entry_type: "normal".into(),
            transfer_detection: None,
            expense: None,
            statement_narration: None,
            company: "Acme".into(),
            statement_overridden: false,
            split_count: 0,
        }
    }

    /// Money-ness of a ledger in `group` under the built-in (unset) roles.
    fn money(group: Option<&str>) -> bool {
        use crate::group_roles as gr;
        let roles = gr::roles_of(&gr::GroupRoles::default(), &gr::GroupTree::default(), gr::RoleKind::Ledger, group);
        let f = gr::ledger_flags(&roles);
        gr::is_money(f.is_bank, f.is_od, f.is_cash)
    }

    fn voucher_type_of(e: &LedgerEntryRow, dp: Option<&str>, cp: Option<&str>) -> String {
        let msg = render_tally_message(e, money(dp), money(cp)).unwrap().message;
        let open = "<VOUCHERTYPENAME>";
        let start = msg.find(open).unwrap() + open.len();
        let end = msg[start..].find("</VOUCHERTYPENAME>").unwrap();
        msg[start..start + end].to_string()
    }

    #[test]
    fn blank_narration_falls_back_to_statement_narration() {
        let mut e = base_entry();
        e.narration = "  ".into();
        e.statement_narration = Some("NEFT-UTR123-ACME CORP".into());
        let msg = render_tally_message(&e, true, false).unwrap().message;
        assert!(msg.contains("<NARRATION>NEFT-UTR123-ACME CORP</NARRATION>"));
        // The user's own narration wins when set.
        e.narration = "Invoice 42".into();
        let msg = render_tally_message(&e, true, false).unwrap().message;
        assert!(msg.contains("<NARRATION>Invoice 42</NARRATION>"));
    }

    #[test]
    fn voucher_type_follows_both_ledgers_groups() {
        let e = base_entry();
        assert_eq!(render_tally_message(&e, true, false).unwrap().remote_id, "TALLYBRIDGE-7");
        for (debit, credit, want) in [
            ("Bank Accounts", "Indirect Incomes", "Receipt"), // deposit
            ("Indirect Expenses", "Bank Accounts", "Payment"), // withdrawal
            ("Bank Accounts", "Cash-in-Hand", "Contra"),
            // An OD account is not "money": OD vs an external head is a Journal.
            ("Bank OD A/c", "Indirect Expenses", "Journal"),
            // A cross-posting mirror: loan against an external head.
            ("Family Loans", "Indirect Expenses", "Journal"),
        ] {
            assert_eq!(voucher_type_of(&e, Some(debit), Some(credit)), want, "{debit} / {credit}");
        }
    }

    fn line(n: i64, name: &str, amount: i64) -> SplitLine {
        SplitLine {
            id: n,
            line_no: n,
            ledger_guid: format!("g{n}"),
            ledger_name: name.into(),
            amount,
            note: String::new(),
            link_id: None,
            cross_post_company: None,
            head_guid: None,
            head_name: None,
            mirror_entry_id: None,
        }
    }

    #[test]
    fn a_split_deposit_is_one_receipt_with_a_line_per_ledger() {
        let mut e = base_entry();
        e.debit_locked = true; // bank debited: a deposit
        e.credit_ledger_guid = None;
        e.credit_ledger_name = None;
        let lines = [line(1, "Rent Income", 30000), line(2, "Tenant Deposit", 20000)];
        let msg = render_split_message(&e, true, &lines).unwrap().message;
        assert!(msg.contains("<VOUCHERTYPENAME>Receipt</VOUCHERTYPENAME>"));
        assert!(msg.contains(r#"REMOTEID="TALLYBRIDGE-7""#));
        assert_eq!(msg.matches("<ALLLEDGERENTRIES.LIST>").count(), 3);
        // The bank debit first for the whole amount, then each credit line.
        let bank = msg.find("HDFC Bank A/c").unwrap();
        let rent = msg.find("Rent Income").unwrap();
        let dep = msg.find("Tenant Deposit").unwrap();
        assert!(bank < rent && rent < dep);
        assert!(msg.contains("<AMOUNT>-500.00</AMOUNT>"));
        assert!(msg.contains("<AMOUNT>300.00</AMOUNT>"));
        assert!(msg.contains("<AMOUNT>200.00</AMOUNT>"));

        // A withdrawal is a Payment: lines debited (negative), bank credited.
        let mut w = base_entry();
        w.debit_locked = false;
        w.credit_locked = true;
        w.credit_ledger_name = Some("HDFC Bank A/c".into());
        w.debit_ledger_name = None;
        let msg = render_split_message(&w, true, &lines).unwrap().message;
        assert!(msg.contains("<VOUCHERTYPENAME>Payment</VOUCHERTYPENAME>"));
        assert!(msg.contains("<AMOUNT>-300.00</AMOUNT>") && msg.contains("<AMOUNT>500.00</AMOUNT>"));
        // An OD bank is not money: a Journal.
        assert!(render_split_message(&w, false, &lines).unwrap().message.contains("<VOUCHERTYPENAME>Journal</VOUCHERTYPENAME>"));
        // Lines that don't add up never render.
        assert!(render_split_message(&e, true, &[line(1, "Rent Income", 30000), line(2, "Deposit", 1)]).is_err());
    }

    #[test]
    fn a_negative_split_line_is_a_deduction_on_the_banks_side() {
        // A redemption of 500.25 net of 0.25 stamp duty: 500.25 = 450 + 50.50 − 0.25.
        let mut e = base_entry();
        e.debit_locked = true;
        e.credit_ledger_guid = None;
        e.credit_ledger_name = None;
        e.amount = 50025;
        let lines = [line(1, "MF Units", 45000), line(2, "STCG", 5050), line(3, "Stamp Duty", -25)];
        let msg = render_split_message(&e, true, &lines).unwrap().message;
        assert!(msg.contains("<VOUCHERTYPENAME>Receipt</VOUCHERTYPENAME>"));
        // Debits first: the bank and the deduction; then the credits.
        let (bank, duty, units) = (msg.find("HDFC Bank A/c").unwrap(), msg.find("Stamp Duty").unwrap(), msg.find("MF Units").unwrap());
        assert!(bank < duty && duty < units);
        assert!(msg.contains("<AMOUNT>-0.25</AMOUNT>"));
        assert!(msg.contains("<AMOUNT>-500.25</AMOUNT>"));
        assert!(msg.contains("<AMOUNT>450.00</AMOUNT>") && msg.contains("<AMOUNT>50.50</AMOUNT>"));
    }

    #[test]
    fn unclassified_entry_errors() {
        let mut e = base_entry();
        e.credit_ledger_name = None;
        assert!(render_tally_message(&e, true, false).is_err());
    }
}
