//! Starting knowledge for the bank classifier, extracted from historical Tally
//! vouchers by a Claude Code CLI agent (format + rules: `docs/daybook-seed.md`).
//! Pure: parse the file, check it, and turn each record into the same
//! examples a human review would teach — built through the **same** feature
//! adapter (`classify::query`), so the seed carries raw inputs and weights can
//! be retuned. The DB layer validates GUIDs against the masters cache and
//! stores the examples under `origin = seed:<file hash>`.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::Deserialize;

use super::classify::{self, Context, Under};
use super::narration;
use crate::learn::{Candidate, SparseVec};

pub const FORMAT: &str = "tally-bridge.daybook-seed";
pub const VERSION: u32 = 1;

/// Reward of one seed example — half a human decision, so real reviews
/// quickly dominate.
pub const SEED_REWARD: f32 = 0.5;

/// The file. Its `companies` / `ledgers` lists (and any other extra field)
/// only label what it refers to for a human reader; every GUID is checked
/// against the app's own masters cache instead.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedFile {
    pub format: String,
    pub version: u32,
    #[serde(default)]
    pub records: Vec<SeedRecord>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedRecord {
    #[serde(rename = "ref")]
    pub reference_id: String,
    pub company: String,
    pub account: String,
    pub date: NaiveDate,
    pub direction: String,
    pub amount: i64,
    #[serde(default)]
    pub particulars: String,
    #[serde(default)]
    pub narration: String,
    /// Who used the card (card statements' primary / add-on holder column).
    #[serde(default)]
    pub card_holder: Option<String>,
    pub decision: SeedDecision,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedDecision {
    #[serde(rename = "type")]
    pub kind: String,
    pub counter_ledger: Option<String>,
    pub cash_ledger: Option<String>,
    pub transfer_pair: Option<String>,
    pub cross_post_company: Option<String>,
    pub cross_post_pair: Option<String>,
    pub cross_post_head: Option<String>,
}

/// One example to store: `(field, company of the label, features, label)`.
#[derive(Debug, Clone)]
pub struct SeedExample {
    pub field: &'static str,
    pub company: Option<String>,
    pub features: SparseVec,
    pub label: Candidate,
}

/// Parse and check the file's envelope.
pub fn parse(text: &str) -> Result<SeedFile, String> {
    let f: SeedFile = serde_json::from_str(text).map_err(|e| format!("not a seed file: {e}"))?;
    if f.format != FORMAT {
        return Err(format!("not a {FORMAT} file (format {:?})", f.format));
    }
    if f.version != VERSION {
        return Err(format!("unsupported seed version {} (expected {VERSION})", f.version));
    }
    Ok(f)
}

/// Masters a record may refer to: `guid → (company, name)` for ledgers, and
/// company names. The caller builds it from the app's own cache (never from
/// the file — the file's lists only label what it refers to).
/// `guid → (company, name, account kind)`.
pub type KnownLedgers = BTreeMap<String, (String, String, String)>;

pub struct Known<'a> {
    pub ledgers: &'a KnownLedgers,
    pub companies: &'a BTreeMap<String, String>,
}

/// The examples one record teaches, or why it is skipped.
pub fn examples(r: &SeedRecord, known: &Known) -> Result<Vec<SeedExample>, String> {
    let ledger = |guid: &Option<String>, company: &str, what: &str| -> Result<Candidate, String> {
        let g = guid.as_deref().filter(|g| !g.is_empty()).ok_or_else(|| format!("{what} missing"))?;
        match known.ledgers.get(g) {
            Some((c, name, _)) if c == company => Ok(Candidate { id: g.to_string(), name: name.clone() }),
            Some(_) => Err(format!("{what} {g} belongs to another company")),
            None => Err(format!("{what} {g} is not a known ledger (refresh masters from Tally)")),
        }
    };
    if !known.companies.contains_key(&r.company) {
        return Err(format!("company {} is not known", r.company));
    }
    let account_kind = match known.ledgers.get(&r.account) {
        Some((c, _, kind)) if *c == r.company => kind.clone(),
        _ => return Err(format!("account {} is not a known ledger of the company", r.account)),
    };
    if !matches!(r.direction.as_str(), "cr" | "dr") || r.amount <= 0 {
        return Err("direction must be cr/dr and the amount positive paise".into());
    }
    if !classify::TYPES.iter().any(|(t, _)| *t == r.decision.kind) {
        return Err(format!("unknown type {:?}", r.decision.kind));
    }
    let ctx = Context {
        company: r.company.clone(),
        account: r.account.clone(),
        account_kind,
        direction: r.direction.clone(),
        amount: r.amount,
        date: r.date,
        parsed: narration::parse(&r.particulars),
        card_holder: r.card_holder.clone(),
        ..Default::default()
    };
    let kind = r.decision.kind.as_str();
    let d = &r.decision;
    let co = r.company.as_str();
    let ex = |field: &'static str, company: Option<&str>, target: Option<&str>, label: Candidate| SeedExample {
        field,
        company: company.map(String::from),
        features: classify::query(field, &ctx, &Under { kind: if field == "type" { "" } else { kind }, target_company: target })
            .features,
        label,
    };
    let mut out = vec![ex("type", None, None, Candidate { id: kind.into(), name: classify::type_label(kind).into() })];
    match kind {
        "normal" => out.push(ex("counterLedger", Some(co), None, ledger(&d.counter_ledger, co, "counterLedger")?)),
        "cashContra" => out.push(ex("cashLedger", Some(co), None, ledger(&d.cash_ledger, co, "cashLedger")?)),
        "fundTransfer" => out.push(ex("transferPair", Some(co), None, ledger(&d.transfer_pair, co, "transferPair")?)),
        "crossPosting" => {
            let target = d
                .cross_post_company
                .clone()
                .filter(|c| known.companies.contains_key(c))
                .ok_or("crossPostCompany missing or unknown")?;
            let name = known.companies[&target].clone();
            out.push(ex("crossPostCompany", None, None, Candidate { id: target.clone(), name }));
            out.push(ex("crossPostPair", Some(co), Some(&target), ledger(&d.cross_post_pair, co, "crossPostPair")?));
            out.push(ex("crossPostHead", Some(&target), Some(&target), ledger(&d.cross_post_head, &target, "crossPostHead")?));
        }
        _ => {}
    }
    // The narration the user wrote in Tally, generalised into a template.
    let mut fields: narration::Fields = classify::derived_fields(&ctx).into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    fields.insert("narration".into(), r.particulars.clone());
    let t = narration::derive(&r.narration, &fields);
    out.push(ex(
        "narration",
        None,
        None,
        Candidate { id: narration::template_id(&t), name: serde_json::to_string(&t).unwrap_or_default() },
    ));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> (KnownLedgers, BTreeMap<String, String>) {
        let mut l = BTreeMap::new();
        for (g, c, n, k) in [
            ("bank-a", "A", "A Bank", "bank"),
            ("rent-a", "A", "Rent", "external"),
            ("fam-a", "A", "Loan to B", "familyLoan"),
            ("exp-b", "B", "Office Expenses", "external"),
        ] {
            l.insert(g.to_string(), (c.to_string(), n.to_string(), k.to_string()));
        }
        let c = [("A", "Company A"), ("B", "Company B")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        (l, c)
    }

    fn rec(decision: serde_json::Value) -> SeedRecord {
        serde_json::from_value(serde_json::json!({
            "ref": "tally:v1:bank-a", "company": "A", "account": "bank-a", "date": "2025-05-03",
            "direction": "dr", "amount": 1250000, "particulars": "NEFT MEHTA PROPERTIES N123456789",
            "narration": "Rent May 2025 - Mehta Properties", "decision": decision
        }))
        .unwrap()
    }

    #[test]
    fn records_become_examples_and_bad_guids_are_refused() {
        let (l, c) = known();
        let k = Known { ledgers: &l, companies: &c };
        let ex = examples(&rec(serde_json::json!({"type": "normal", "counterLedger": "rent-a"})), &k).unwrap();
        let fields: Vec<&str> = ex.iter().map(|e| e.field).collect();
        assert_eq!(fields, vec!["type", "counterLedger", "narration"]);
        // The card holder, when given, is a feature like on a live entry.
        let mut held = rec(serde_json::json!({"type": "normal", "counterLedger": "rent-a"}));
        held.card_holder = Some("Anjali Navin Desai".into());
        assert_ne!(examples(&held, &k).unwrap()[0].features, ex[0].features);
        assert_eq!(ex[1].label.name, "Rent");
        assert!(ex[2].label.name.contains("counterparty"), "{}", ex[2].label.name);

        let xp = examples(
            &rec(serde_json::json!({"type": "crossPosting", "crossPostCompany": "B", "crossPostPair": "fam-a", "crossPostHead": "exp-b"})),
            &k,
        )
        .unwrap();
        assert_eq!(xp.iter().filter(|e| e.field.starts_with("crossPost")).count(), 3);

        // A head from the wrong company, an unknown ledger: skipped with a reason.
        assert!(examples(&rec(serde_json::json!({"type": "normal", "counterLedger": "exp-b"})), &k).is_err());
        assert!(examples(&rec(serde_json::json!({"type": "normal", "counterLedger": "nope"})), &k).is_err());
        assert!(parse(r#"{"format":"other","version":1}"#).is_err());
    }
}
