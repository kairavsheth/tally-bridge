//! Add-on card routing, shared by the expense import and mobile sync (pure).
//!
//! An add-on holder's spends are billed on the **parent card's** statement
//! (imported in the primary holder's company). A transaction bound to an
//! add-on card ledger whose parent card is known therefore matches in the
//! parent card's ledger, and each candidate entry's card holder must agree
//! ([`HolderCheck`]). The DB lookup of the parent
//! (`db::intercompany::parent_card_of`) stays with the callers.

use crate::expense::matching::HolderCheck;
use crate::models::{LinkGroupKind, TallyLedger};

/// Where an add-on card's transactions match, and who must have made them.
#[derive(Debug, Clone)]
pub struct AddonRoute {
    pub parent_ledger_guid: String,
    pub parent_company_guid: String,
    pub check: HolderCheck,
}

/// The add-on card's holder check: every name the holder goes by (the
/// caller's `holder_names`: the report's company, the device's company ...) plus the add-on ledger's own name, and the add-on card number
/// when the ledger records at least four digits of one.
pub fn holder_check(ledger: &TallyLedger, holder_names: &[String]) -> HolderCheck {
    let mut names: Vec<String> = holder_names.iter().filter(|n| !n.trim().is_empty()).cloned().collect();
    names.push(ledger.name.clone());
    HolderCheck {
        names,
        card: ledger
            .bank_account_no
            .clone()
            .filter(|n| n.chars().filter(|c| c.is_ascii_digit()).count() >= 4),
    }
}

/// Route a bound ledger: `Some` only for an add-on card ledger with a known
/// parent `(parent ledger GUID, parent company GUID)`.
pub fn addon_route(
    ledger: &TallyLedger,
    parent: Option<(String, String)>,
    holder_names: &[String],
) -> Option<AddonRoute> {
    if ledger.link_group != Some(LinkGroupKind::AddonCard) {
        return None;
    }
    let (parent_ledger_guid, parent_company_guid) = parent?;
    Some(AddonRoute { parent_ledger_guid, parent_company_guid, check: holder_check(ledger, holder_names) })
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn ledger(name: &str, acct: Option<&str>, link: Option<LinkGroupKind>) -> TallyLedger {
        serde_json::from_value(serde_json::json!({
            "guid": "g-addon", "name": name, "parent": null, "isBank": false,
            "bankAccountNo": acct, "openingBalance": null, "closingBalance": null,
            "linkGroup": link.map(|l| l.as_str()),
        }))
        .unwrap()
    }

    #[test]
    fn routes_only_addon_with_parent() {
        let addon = ledger("Asha Addon 5678", Some("4567XXXXXX5678"), Some(LinkGroupKind::AddonCard));
        let parent = Some(("g-parent".to_string(), "c-parent".to_string()));
        let r = addon_route(&addon, parent.clone(), &["Asha Rao".into()]).unwrap();
        assert_eq!(r.parent_ledger_guid, "g-parent");
        assert_eq!(r.parent_company_guid, "c-parent");
        assert_eq!(r.check.names, vec!["Asha Rao".to_string(), "Asha Addon 5678".to_string()]);
        assert_eq!(r.check.card.as_deref(), Some("4567XXXXXX5678"));
        assert!(addon_route(&addon, None, &[]).is_none());
        let loan = ledger("Loan", None, Some(LinkGroupKind::FamilyLoan));
        assert!(addon_route(&loan, parent.clone(), &[]).is_none());
        let plain = ledger("HDFC", None, None);
        assert!(addon_route(&plain, parent, &[]).is_none());
    }

    #[test]
    fn card_needs_four_digits_and_blank_names_dropped() {
        let addon = ledger("Addon", Some("XX12"), Some(LinkGroupKind::AddonCard));
        let c = holder_check(&addon, &["  ".into(), "Bo".into()]);
        assert_eq!(c.card, None);
        assert_eq!(c.names, vec!["Bo".to_string(), "Addon".to_string()]);
    }

    /// A device has no separate person: the holder is judged by its company's
    /// name plus the add-on ledger's name.
    #[test]
    fn holder_matches_company_name() {
        let addon = ledger("HDFC Addon", None, Some(LinkGroupKind::AddonCard));
        let c = holder_check(&addon, &["Asha Rao (FY 26-27)".into()]);
        assert_eq!(c.verdict(Some("ASHA RAO"), None), Some(true));
        assert_eq!(c.verdict(Some("ASHA K RAO"), None), Some(true));
        assert_eq!(c.verdict(Some("VIKRAM RAO"), None), Some(false));
        assert_eq!(c.verdict(None, None), None);
    }
}
