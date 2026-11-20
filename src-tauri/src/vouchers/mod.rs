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
use crate::models::LedgerEntryRow;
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
    fn deposit_into_bank_is_receipt() {
        let e = base_entry(); // debit = bank, credit = external head
        let v = render_tally_message(&e, true, false).unwrap();
        assert_eq!(v.remote_id, "TALLYBRIDGE-7");
        assert_eq!(
            voucher_type_of(&e, Some("Bank Accounts"), Some("Indirect Incomes")),
            "Receipt"
        );
    }

    #[test]
    fn withdrawal_from_bank_is_payment() {
        let e = base_entry(); // debit = external head, credit = bank
        assert_eq!(
            voucher_type_of(&e, Some("Indirect Expenses"), Some("Bank Accounts")),
            "Payment"
        );
    }

    #[test]
    fn bank_to_cash_is_contra() {
        let e = base_entry();
        assert_eq!(voucher_type_of(&e, Some("Bank Accounts"), Some("Cash-in-Hand")), "Contra");
    }

    #[test]
    fn od_against_external_is_journal() {
        let e = base_entry();
        // An OD account is not "money": OD vs an external head is a Journal.
        assert_eq!(voucher_type_of(&e, Some("Bank OD A/c"), Some("Indirect Expenses")), "Journal");
    }

    #[test]
    fn mirror_loan_to_external_is_journal() {
        let e = base_entry();
        assert_eq!(voucher_type_of(&e, Some("Family Loans"), Some("Indirect Expenses")), "Journal");
    }

    #[test]
    fn unclassified_entry_errors() {
        let mut e = base_entry();
        e.credit_ledger_name = None;
        assert!(render_tally_message(&e, true, false).is_err());
    }
}
