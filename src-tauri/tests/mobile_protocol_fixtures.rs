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
    has(&load("fixtures/pair.response.json"), &["protocol", "deviceId", "desktopName", "company", "person", "minAppVersion", "serverTime"], "pair.response");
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
    assert_eq!(txns.len(), 3);
    for t in txns {
        has(t, &["uuid", "rev", "facts", "input"], "txn");
        has(&t["facts"], &["source", "accountKind", "amountPaise", "direction", "txnDate", "txnAt", "merchantKey"], "facts");
        has(&t["input"], &["reviewState", "tags", "deleted"], "input");
        assert!(matches!(t["facts"]["direction"].as_str(), Some("cr" | "dr")));
        assert!(t["facts"]["amountPaise"].as_i64().unwrap() > 0);
    }
    let resp = load("fixtures/txns.response.json");
    let acks = resp["acks"].as_array().expect("acks");
    assert_eq!(acks.len(), txns.len());
    for (a, t) in acks.iter().zip(txns) {
        has(a, &["uuid", "rev", "status", "reason", "message", "categoryId"], "ack");
        assert_eq!(a["uuid"], t["uuid"]);
        assert!(matches!(a["status"].as_str(), Some("accepted" | "stale" | "locked" | "rejected")));
    }
    has(&resp, &["seq", "serverTime"], "txns.response");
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
    has(&v, &["incomeFlagRule", "engineFields"], "direction_table");
}

#[test]
fn merchant_key_cases_parse() {
    let v = load("merchant_key_cases.json");
    let cases = v.as_array().expect("array");
    assert!(cases.len() >= 25);
    for c in cases {
        has(c, &["input", "expected", "note"], "case");
        assert!(c["expected"].as_str().map_or(false, |s| !s.is_empty()));
    }
}
