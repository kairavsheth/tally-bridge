//! Which Tally groups play which **role** — the user-configured replacement
//! for the hard-coded group-name guesses ("contains bank", "Cash-in-Hand",
//! "Family Loans", …).
//!
//! A role (Bank accounts, Overdrafts, Shares, ETFs, …) is a set of Tally
//! **group names** — account groups for ledger roles, stock groups for stock
//! roles — kept in the `masters.groupRoles` setting as `{role: [group, …]}`.
//! A master belongs to a role when its parent group **or any ancestor** is in
//! the set, so picking a group also takes all of its subgroups. Group names
//! (not GUIDs) are the key: every company is its own Tally company with its own
//! GUIDs, while the group names are shared, so one setting covers them all.
//!
//! An **unset** role (absent or empty list) falls back to the role's built-in
//! guess when it has one (the banking roles — so nothing changes until the
//! user configures them), and otherwise filters nothing: a picker drawing on
//! an unset role offers every master, as before.
//!
//! Pure: the command/DB layers supply the config and the cached group tree.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::models::LinkGroupKind;

/// Settings key holding the configuration: JSON `{role: [group name, …]}`.
pub const SETTING_KEY: &str = "masters.groupRoles";

/// What kind of master a role classifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RoleKind {
    /// Account groups → ledgers.
    Ledger,
    /// Stock groups → stock items.
    Stock,
}

impl RoleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RoleKind::Ledger => "ledger",
            RoleKind::Stock => "stock",
        }
    }
}

/// One role and how it is guessed when the user hasn't configured it.
pub struct RoleDef {
    pub key: &'static str,
    pub kind: RoleKind,
    pub label: &'static str,
    pub hint: &'static str,
    /// Built-in guess on a group name, used while the role is unset.
    pub fallback: Option<fn(&str) -> bool>,
}

pub const BANK: &str = "bank";
pub const BANK_OD: &str = "bankOd";
pub const CASH: &str = "cash";
pub const FAMILY_LOAN: &str = "familyLoan";
pub const ADDON_CARD: &str = "addonCard";
pub const BROKER: &str = "broker";
pub const INVESTMENT: &str = "investment";
pub const CAPITAL: &str = "capital";
pub const CAPITAL_GAINS: &str = "capitalGains";
pub const DIVIDEND: &str = "dividend";
pub const TRADE_EXPENSE: &str = "tradeExpense";
pub const SHARES: &str = "shares";
pub const ETF: &str = "etf";

pub const ROLES: &[RoleDef] = &[
    RoleDef {
        key: BANK,
        kind: RoleKind::Ledger,
        label: "Bank accounts",
        hint: "Statements import into these; money for voucher types (Contra / Receipt / Payment).",
        fallback: Some(guess_bank),
    },
    RoleDef {
        key: BANK_OD,
        kind: RoleKind::Ledger,
        label: "Bank overdraft / cash credit",
        hint: "Bank accounts carrying a credit balance — their statements print the opening balance negated.",
        fallback: Some(guess_od),
    },
    RoleDef {
        key: CASH,
        kind: RoleKind::Ledger,
        label: "Cash in hand",
        hint: "Cash ledgers: the counterpart of a cash withdrawal / deposit (cash contra).",
        fallback: Some(guess_cash),
    },
    RoleDef {
        key: FAMILY_LOAN,
        kind: RoleKind::Ledger,
        label: "Family loans",
        hint: "Intercompany-linkable loan ledgers (fund transfers / cross-postings).",
        fallback: Some(guess_family_loans),
    },
    RoleDef {
        key: ADDON_CARD,
        kind: RoleKind::Ledger,
        label: "Add-on cards",
        hint: "Supplementary-card ledgers — intercompany-linkable, and a home account for expense reports.",
        fallback: Some(guess_addon_cards),
    },
    RoleDef {
        key: BROKER,
        kind: RoleKind::Ledger,
        label: "Broker / demat ledgers",
        hint: "The party ledger of a contract note.",
        fallback: None,
    },
    RoleDef {
        key: INVESTMENT,
        kind: RoleKind::Ledger,
        label: "Investment ledgers (Shares / ETF)",
        hint: "Inventory ledgers trades book stock under.",
        fallback: None,
    },
    RoleDef {
        key: CAPITAL,
        kind: RoleKind::Ledger,
        label: "Capital accounts",
        hint: "The investor's capital ledger (bonus balancing entry).",
        fallback: None,
    },
    RoleDef {
        key: CAPITAL_GAINS,
        kind: RoleKind::Ledger,
        label: "Capital-gains income (STCG / LTCG)",
        hint: "Short- and long-term capital-gains ledgers.",
        fallback: None,
    },
    RoleDef {
        key: DIVIDEND,
        kind: RoleKind::Ledger,
        label: "Dividend income",
        hint: "Dividend income ledgers (buyback proceeds).",
        fallback: None,
    },
    RoleDef {
        key: TRADE_EXPENSE,
        kind: RoleKind::Ledger,
        label: "Trade charges (expenses)",
        hint: "Expense ledgers for brokerage, STT, stamp duty, GST, exchange charges …",
        fallback: None,
    },
    RoleDef {
        key: SHARES,
        kind: RoleKind::Stock,
        label: "Shares",
        hint: "Stock groups holding equity shares.",
        fallback: None,
    },
    RoleDef {
        key: ETF,
        kind: RoleKind::Stock,
        label: "ETFs / mutual-fund units",
        hint: "Stock groups holding ETFs and mutual-fund units.",
        fallback: None,
    },
];

pub fn role_def(key: &str) -> Option<&'static RoleDef> {
    ROLES.iter().find(|r| r.key == key)
}

// --- built-in guesses (the old hard-coded rules) ----------------------------

fn compact(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
}

/// "Bank Accounts", "Bank OD A/c", "Bank OCC A/c".
pub fn guess_bank(group: &str) -> bool {
    group.to_lowercase().contains("bank")
}

pub fn guess_od(group: &str) -> bool {
    let p = group.to_lowercase();
    p.contains("overdraft")
        || p.contains("cash credit")
        || p.contains("occ")
        || p.contains("od a/c")
        || p.contains("od account")
        || p.contains("bank od")
        || p.contains("o/d")
}

pub fn guess_cash(group: &str) -> bool {
    let n = compact(group);
    n == "cashinhand" || n == "cash"
}

pub fn guess_family_loans(group: &str) -> bool {
    compact(group) == "familyloans"
}

pub fn guess_addon_cards(group: &str) -> bool {
    let n = compact(group);
    n == "addoncards" || n == "addoncard"
}

// --- configuration ----------------------------------------------------------

/// The saved role → group-names map. Unknown roles are kept (forward
/// compatible) but ignored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GroupRoles(pub BTreeMap<String, Vec<String>>);

impl GroupRoles {
    pub fn from_json(s: Option<&str>) -> Self {
        s.and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.0).unwrap_or_else(|_| "{}".into())
    }

    /// The configured groups of a role (empty = unset).
    pub fn groups(&self, role: &str) -> &[String] {
        self.0.get(role).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn is_configured(&self, role: &str) -> bool {
        !self.groups(role).is_empty()
    }

    /// Whether the role filters anything: configured, or guessed by a
    /// built-in fallback. An inactive role offers every master.
    pub fn is_active(&self, role: &str) -> bool {
        self.is_configured(role) || role_def(role).is_some_and(|d| d.fallback.is_some())
    }

    /// The active roles, as sent to the UI next to a master list.
    pub fn active_roles(&self, kind: RoleKind) -> Vec<String> {
        ROLES
            .iter()
            .filter(|r| r.kind == kind && self.is_active(r.key))
            .map(|r| r.key.to_string())
            .collect()
    }
}

// --- group hierarchy --------------------------------------------------------

/// A company's group tree of one kind: group → parent group (by compacted
/// name). Lets a role picked at a group also take its subgroups.
#[derive(Debug, Clone, Default)]
pub struct GroupTree {
    parent: HashMap<String, String>,
    display: HashMap<String, String>,
}

impl GroupTree {
    pub fn new<'a>(groups: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Self {
        let mut t = GroupTree::default();
        for (name, parent) in groups {
            let key = compact(name);
            t.display.insert(key.clone(), name.to_string());
            if let Some(p) = parent.map(str::trim).filter(|p| !p.is_empty()) {
                t.parent.insert(key, p.to_string());
            }
        }
        t
    }

    /// `group` itself, then each ancestor upward (cycle-guarded).
    pub fn lineage(&self, group: &str) -> Vec<String> {
        let mut out = vec![group.trim().to_string()];
        let mut seen: HashSet<String> = HashSet::from([compact(group)]);
        let mut cur = compact(group);
        while let Some(p) = self.parent.get(&cur) {
            let key = compact(p);
            if !seen.insert(key.clone()) {
                break;
            }
            out.push(p.clone());
            cur = key;
        }
        out
    }
}

/// The roles (of `kind`) a master whose parent group is `parent` plays.
pub fn roles_of(config: &GroupRoles, tree: &GroupTree, kind: RoleKind, parent: Option<&str>) -> Vec<&'static str> {
    let Some(parent) = parent.map(str::trim).filter(|p| !p.is_empty()) else {
        return Vec::new();
    };
    let lineage = tree.lineage(parent);
    let keys: Vec<String> = lineage.iter().map(|g| compact(g)).collect();
    ROLES
        .iter()
        .filter(|r| r.kind == kind)
        .filter(|r| {
            let groups = config.groups(r.key);
            if !groups.is_empty() {
                groups.iter().any(|g| keys.contains(&compact(g)))
            } else if let Some(guess) = r.fallback {
                lineage.iter().any(|g| guess(g))
            } else {
                false
            }
        })
        .map(|r| r.key)
        .collect()
}

/// The ledger flags the rest of the app reads, derived from its roles.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LedgerFlags {
    /// Bank or bank-OD.
    pub is_bank: bool,
    pub is_od: bool,
    pub is_cash: bool,
    pub link_group: Option<LinkGroupKind>,
}

pub fn ledger_flags(roles: &[&str]) -> LedgerFlags {
    let has = |r: &str| roles.contains(&r);
    LedgerFlags {
        is_bank: has(BANK) || has(BANK_OD),
        is_od: has(BANK_OD),
        is_cash: has(CASH),
        link_group: if has(FAMILY_LOAN) {
            Some(LinkGroupKind::FamilyLoan)
        } else if has(ADDON_CARD) {
            Some(LinkGroupKind::AddonCard)
        } else {
            None
        },
    }
}

/// A "money" ledger for voucher-type purposes: cash, or a bank that is not an
/// overdraft (an OD carries a liability balance and is treated like an
/// external head — a Receipt/Payment/Journal, never a Contra).
pub fn is_money(is_bank: bool, is_od: bool, is_cash: bool) -> bool {
    is_cash || (is_bank && !is_od)
}

/// Group names the built-in guess of `role` picks among `groups` — offered
/// as a starting point on the settings screen.
pub fn guessed_groups(role: &str, groups: &[String]) -> Vec<String> {
    match role_def(role).and_then(|d| d.fallback) {
        Some(guess) => groups.iter().filter(|g| guess(g)).cloned().collect(),
        None => Vec::new(),
    }
}

/// Filter `items` to those playing any of `roles` that is active. When no
/// role is active — or the filter would leave nothing (the configured groups
/// don't exist in this company) — everything is offered.
pub fn filter_by_roles<'a, T>(
    items: &'a [T],
    roles: &[&str],
    config: &GroupRoles,
    roles_of_item: impl Fn(&T) -> &[String],
) -> Vec<&'a T> {
    let active: Vec<&str> = roles.iter().copied().filter(|r| config.is_active(r)).collect();
    if active.is_empty() {
        return items.iter().collect();
    }
    let hit: Vec<&T> = items
        .iter()
        .filter(|i| roles_of_item(i).iter().any(|r| active.contains(&r.as_str())))
        .collect();
    if hit.is_empty() {
        items.iter().collect()
    } else {
        hit
    }
}

/// Serialize roles for the cache's `roles` column.
pub fn join_roles(roles: &[&str]) -> String {
    roles.join(",")
}

pub fn split_roles(s: &str) -> Vec<String> {
    s.split(',').map(str::trim).filter(|r| !r.is_empty()).map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(pairs: &[(&str, &[&str])]) -> GroupRoles {
        GroupRoles(pairs.iter().map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect())).collect())
    }

    #[test]
    fn unset_banking_roles_use_the_built_in_guess() {
        let c = GroupRoles::default();
        let t = GroupTree::default();
        assert_eq!(roles_of(&c, &t, RoleKind::Ledger, Some("Bank Accounts")), vec![BANK]);
        assert_eq!(roles_of(&c, &t, RoleKind::Ledger, Some("Bank OD A/c")), vec![BANK, BANK_OD]);
        assert_eq!(roles_of(&c, &t, RoleKind::Ledger, Some("Cash-in-Hand")), vec![CASH]);
        assert_eq!(roles_of(&c, &t, RoleKind::Ledger, Some("Family Loans")), vec![FAMILY_LOAN]);
        assert_eq!(roles_of(&c, &t, RoleKind::Ledger, Some("Add-on Cards")), vec![ADDON_CARD]);
        assert!(roles_of(&c, &t, RoleKind::Ledger, Some("Sundry Debtors")).is_empty());
        assert!(roles_of(&c, &t, RoleKind::Stock, Some("Shares")).is_empty());
    }

    #[test]
    fn configured_role_replaces_the_guess_and_takes_subgroups() {
        let c = cfg(&[(BANK, &["Savings Accounts"]), (SHARES, &["Equity"])]);
        let t = GroupTree::new([
            ("HDFC Savings", Some("Savings Accounts")),
            ("Savings Accounts", Some("Current Assets")),
            ("Listed", Some("Equity")),
            ("Equity", Some("Primary")),
        ]);
        assert_eq!(roles_of(&c, &t, RoleKind::Ledger, Some("HDFC Savings")), vec![BANK]);
        // The guess no longer applies to Bank once it is configured.
        assert!(roles_of(&c, &t, RoleKind::Ledger, Some("Bank Accounts")).is_empty());
        assert_eq!(roles_of(&c, &t, RoleKind::Stock, Some("Listed")), vec![SHARES]);
        assert!(roles_of(&c, &t, RoleKind::Stock, Some("Gold")).is_empty());
    }

    #[test]
    fn lineage_survives_cycles() {
        let t = GroupTree::new([("A", Some("B")), ("B", Some("A"))]);
        assert_eq!(t.lineage("A"), vec!["A".to_string(), "B".to_string()]);
    }

    #[test]
    fn flags_and_money() {
        let f = ledger_flags(&[BANK, BANK_OD]);
        assert!(f.is_bank && f.is_od && !is_money(f.is_bank, f.is_od, f.is_cash));
        let f = ledger_flags(&[CASH]);
        assert!(is_money(f.is_bank, f.is_od, f.is_cash));
        assert_eq!(ledger_flags(&[ADDON_CARD]).link_group, Some(LinkGroupKind::AddonCard));
    }

    #[test]
    fn filter_falls_back_to_everything() {
        let items = vec![vec!["broker".to_string()], vec![]];
        let c = GroupRoles::default();
        // Unset, no guess → all.
        assert_eq!(filter_by_roles(&items, &[BROKER], &c, |i| i).len(), 2);
        let c = cfg(&[(BROKER, &["Brokers"])]);
        assert_eq!(filter_by_roles(&items, &[BROKER], &c, |i| i).len(), 1);
        // Configured but nothing in this company plays it → all.
        assert_eq!(filter_by_roles(&items, &[DIVIDEND], &cfg(&[(DIVIDEND, &["X"])]), |i| i).len(), 2);
    }
}
