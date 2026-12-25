//! Keeps docs/mobile-protocol fixtures honest: every file parses and carries
//! the keys PROTOCOL.md requires. Protocol types arrive in a later phase.

use serde_json::Value;
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../docs/mobile-protocol")
}

fn load(rel: &str) -> Value {
    let p = dir().join(rel);
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn has(v: &Value, keys: &[&str], what: &str) {
    for k in keys {
        assert!(v.get(*k).is_some(), "{what}: missing key `{k}`");
    }
}

#[test]
fn route_fixtures_have_required_keys() {
    has(&load("fixtures/pair.request.json"), &["protocol", "token", "deviceName", "appVersion", "certDerBase64"], "pair.request");
    has(&load("fixtures/pair.response.json"), &["protocol", "deviceId", "desktopName", "company", "minAppVersion", "serverTime"], "pair.response");
    has(&load("fixtures/hello.request.json"), &["protocol", "appVersion", "rulesVersion"], "hello.request");
    has(&load("fixtures/hello.response.json"), &["protocol", "minAppVersion", "deviceId", "desktopState", "deviceStatus", "company", "seq", "serverTime"], "hello.response");
    let locked = load("fixtures/hello.response.locked.json");
    has(&locked, &["protocol", "minAppVersion", "deviceId", "desktopState", "deviceStatus", "serverTime"], "hello.response.locked");
    assert_eq!(locked["desktopState"], "locked");
    assert!(locked.get("seq").is_none() && locked.get("company").is_none());
    let sp = load("fixtures/txns.response.spooled.json");
    assert_eq!(sp["status"], "spooled");
    assert!(sp["spooledCount"].as_u64().is_some());
    has(&load("fixtures/changes.response.json"), &["changes", "nextSince", "hasMore", "serverTime"], "changes.response");
    has(&load("fixtures/reference.response.json"), &["accounts", "categories", "companies", "examples", "nextSince", "hasMore", "serverTime"], "reference.response");
}

#[test]
fn txns_fixtures_are_consistent() {
    let req = load("fixtures/txns.request.json");
    let txns = req["txns"].as_array().expect("txns array");
    assert_eq!(txns.len(), 7);
    for t in txns {
        has(t, &["uuid", "rev", "facts", "input"], "txn");
        has(&t["facts"], &["source", "accountKind", "amountPaise", "direction", "txnDate", "txnAt", "merchantKey"], "facts");
        has(&t["input"], &["reviewState", "tags", "deleted"], "input");
        assert!(matches!(t["facts"]["direction"].as_str(), Some("cr" | "dr")));
        assert!(t["facts"]["amountPaise"].as_i64().unwrap() > 0);
        assert!(t["facts"].get("proposedLedgerGuid").is_none(), "proposals live in top-level accounts");
        if let Some(src) = t["facts"].get("directionSource") {
            assert!(matches!(src.as_str(), Some("table" | "keyword" | "fallback")));
        }
        assert!(matches!(t["facts"]["source"].as_str(), Some("sms" | "manual" | "mail")));
        if let Some(m) = t["facts"].get("mail") {
            has(m, &["sender", "subject", "receivedAt"], "facts.mail");
            if let Some(b) = m.get("body").and_then(Value::as_str) {
                assert!(b.chars().count() <= 4096, "facts.mail.body is capped at 4,096 characters");
            }
        }
    }
    assert!(
        txns.iter().any(|t| t["facts"]["source"] == "mail" && t["facts"]["sms"].is_null()),
        "one fixture txn must be a mail-only row"
    );
    assert!(
        txns.iter().any(|t| t["facts"]["source"] == "sms" && t["facts"]["sms"].is_object() && t["facts"]["mail"].is_object()),
        "one fixture txn must be an SMS row folded with its mail"
    );
    assert!(
        txns.iter().any(|t| t["facts"]["directionSource"] == "fallback"),
        "one fixture txn must exercise directionSource fallback"
    );
    let accounts = req["accounts"].as_array().expect("accounts array");
    assert!(!accounts.is_empty());
    for a in accounts {
        has(a, &["accountKey", "institution", "accountKind", "accountTail", "proposedLedgerGuid"], "account proposal");
        assert_eq!(
            a["accountKey"].as_str().unwrap(),
            format!("{}:{}", a["accountKind"].as_str().unwrap(), a["accountTail"].as_str().unwrap())
        );
    }
    let resp = load("fixtures/txns.response.json");
    let acks = resp["acks"].as_array().expect("acks");
    assert_eq!(acks.len(), txns.len());
    for (a, t) in acks.iter().zip(txns) {
        has(a, &["uuid", "rev", "status", "reason", "message", "categoryId"], "ack");
        assert_eq!(a["uuid"], t["uuid"]);
        assert!(matches!(a["status"].as_str(), Some("accepted" | "stale" | "locked" | "rejected")));
    }
    has(&resp, &["accountAcks", "seq", "serverTime"], "txns.response");
    for f in ["fixtures/hello.response.json", "fixtures/hello.response.locked.json"] {
        let h = load(f);
        let sources: Vec<&str> = h["txnSources"].as_array().expect("txnSources").iter().filter_map(Value::as_str).collect();
        assert_eq!(sources, ["sms", "manual", "mail"], "{f}");
    }
    let aacks = resp["accountAcks"].as_array().expect("accountAcks");
    assert_eq!(aacks.len(), accounts.len());
    for (a, p) in aacks.iter().zip(accounts) {
        has(a, &["accountKey", "status", "ledgerGuid", "reason"], "accountAck");
        assert_eq!(a["accountKey"], p["accountKey"]);
        let st = a["status"].as_str().unwrap();
        assert!(matches!(st, "bound" | "pendingReview" | "alreadyBound" | "rejected"));
        assert_eq!(a["ledgerGuid"].is_null(), !matches!(st, "bound" | "alreadyBound"), "ledgerGuid set iff bound/alreadyBound");
    }
}

#[test]
fn error_fixtures_have_envelope() {
    for f in ["error.locked.json", "error.protocolMismatch.json", "error.spoolFull.json"] {
        let v = load(&format!("fixtures/{f}"));
        has(&v["error"], &["code", "message"], f);
    }
    has(&load("fixtures/error.protocolMismatch.json")["error"], &["minAppVersion"], "protocolMismatch");
}

#[test]
fn direction_table_parses() {
    let v = load("direction_table.json");
    let types = v["types"].as_object().expect("types");
    for t in ["credit", "net_banking", "upi", "credit_card", "debit_card", "debit_atm", "debit_prepaid", "cheque", "bill_pay", "ecs", "balance", "default"] {
        assert!(types.contains_key(t), "missing type {t}");
    }
    for (_, d) in types {
        assert!(matches!(d.as_str(), Some("cr" | "dr" | "notTransaction")));
    }
    has(&v, &["incomeFlagRule", "engineFields", "inference", "directionSource"], "direction_table");
    assert_eq!(types["credit_atm"], "dr");
    assert!(v.get("nullType").is_none(), "null type goes through inference, not a table default");
    let words = |side: &str| -> Vec<String> {
        v["inference"][side].as_array().expect(side).iter().map(|w| w.as_str().unwrap().to_string()).collect()
    };
    let (cr, dr) = (words("cr"), words("dr"));
    assert!(!cr.is_empty() && !dr.is_empty());
    assert!(cr.iter().all(|w| !dr.contains(w)), "keyword lists overlap");
    // Replay the cases through the documented algorithm.
    let has_word = |body: &str, list: &[String]| {
        let lower = body.to_lowercase();
        lower.split(|c: char| !c.is_alphabetic()).any(|t| list.iter().any(|w| w == t))
    };
    for c in v["cases"].as_array().expect("cases") {
        let tt = c["transactionType"].as_str();
        let income = c["income"].as_bool() == Some(true);
        let listed = tt.and_then(|t| types.get(t)).and_then(|d| d.as_str());
        let (dir, src) = match listed {
            Some("notTransaction") => ("notTransaction", "table"),
            Some(_) if income => ("cr", "table"),
            Some(d) => (d, "table"),
            None if income => ("cr", "table"),
            None => {
                let body = c["body"].as_str().unwrap_or("");
                match (has_word(body, &cr), has_word(body, &dr)) {
                    (true, false) => ("cr", "keyword"),
                    (false, true) => ("dr", "keyword"),
                    _ => ("dr", "fallback"),
                }
            }
        };
        assert_eq!(c["expected"], dir, "case {c}");
        assert_eq!(c["directionSource"], src, "case {c}");
    }
}

#[test]
fn merchant_key_cases_parse() {
    let v = load("merchant_key_cases.json");
    let cases = v.as_array().expect("array");
    assert!(cases.len() >= 25);
    for c in cases {
        has(c, &["input", "expected", "note"], "case");
        assert!(c["expected"].as_str().is_some_and(|s| !s.is_empty()));
    }
}
