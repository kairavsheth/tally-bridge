//! Usage statistics to PostHog — **off unless a key is set**.
//!
//! Tally Bridge is public and others run it, so nothing is queued or sent until
//! a PostHog project key exists: the setting `telemetry.posthogKey` (written by
//! the Sources link, plan step 2) or the build-time env `TALLY_BRIDGE_POSTHOG_KEY`.
//! No key lives in the repository. On top of that the user can switch it off
//! (Settings › Usage statistics, setting `telemetry.enabled`).
//!
//! **What may leave the PC** is enforced by the types: a property value is a
//! count, seconds, a yes/no or a `&'static str` from a fixed list
//! ([`Value`]) — never text read from the books, a statement, a phone or an
//! error message. The only computed string is a panic's source location
//! (`file:line`), never its message. Every event carries `app = bridge`,
//! `app_version`, `build` (`real` | `test` — the side-by-side test build's app
//! id) and a random install id as the distinct id; person profiles are off.
//!
//! Events (agreed with Kharcha so both apps report alike — `bridge_…`,
//! past tense): see the constructors below.

use std::sync::{Mutex, OnceLock};

use serde_json::{json, Map, Value as Json};

pub const ENABLED_KEY: &str = "telemetry.enabled";
pub const POSTHOG_KEY: &str = "telemetry.posthogKey";
pub const INSTALL_ID_KEY: &str = "telemetry.installId";
/// PostHog US cloud (the project the other apps report to).
pub const DEFAULT_HOST: &str = "https://us.i.posthog.com";
/// Events kept while waiting for a flush; older ones are dropped beyond this.
pub const QUEUE_CAP: usize = 500;
/// The side-by-side test build's app id (`src-tauri/tauri.test.conf.json`).
pub const TEST_IDENTIFIER: &str = "com.tallybridge.test";

/// A property value. Deliberately no free-text variant.
#[allow(dead_code)] // seconds / flags arrive with the step-2 events
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Count(i64),
    Seconds(f64),
    Flag(bool),
    /// A value from a fixed list (an entry kind, an error kind, a source …).
    Kind(&'static str),
    /// A panic's `file:line` (internal: only [`exception`] builds it).
    Location(String),
}

impl Value {
    fn to_json(&self) -> Json {
        match self {
            Value::Count(n) => json!(n),
            Value::Seconds(s) => json!(s),
            Value::Flag(b) => json!(b),
            Value::Kind(k) => json!(k),
            Value::Location(l) => json!(l),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub name: &'static str,
    pub props: Vec<(&'static str, Value)>,
}

/// The fixed error kinds (shared with Kharcha).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Network,
    Locked,
    Refused,
    Protocol,
    Timeout,
    Other,
}

impl ErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::Network => "network",
            ErrorKind::Locked => "locked",
            ErrorKind::Refused => "refused",
            ErrorKind::Protocol => "protocol",
            ErrorKind::Timeout => "timeout",
            ErrorKind::Other => "other",
        }
    }

    /// From an app error's variant — the message is never sent.
    pub fn of(e: &crate::Error) -> ErrorKind {
        use crate::Error as E;
        match e {
            E::Http(h) if h.is_timeout() => ErrorKind::Timeout,
            E::Http(_) => ErrorKind::Network,
            E::Tally(_) | E::MarketData(_) => ErrorKind::Refused,
            E::Auth(_) => ErrorKind::Locked,
            _ => ErrorKind::Other,
        }
    }
}

// --- Event constructors (the whole vocabulary) ----------------------------------

/// One `POST /v1/txns` page, per transaction source in it.
pub fn rows_collected(source: &'static str, accepted: i64, stale: i64, locked: i64, rejected: i64) -> Event {
    Event {
        name: "bridge_rows_collected",
        props: vec![
            ("source", Value::Kind(source)),
            ("accepted", Value::Count(accepted)),
            ("stale", Value::Count(stale)),
            ("locked", Value::Count(locked)),
            ("rejected", Value::Count(rejected)),
        ],
    }
}

pub fn sync_failed(kind: ErrorKind) -> Event {
    Event { name: "bridge_sync_failed", props: vec![("error_kind", Value::Kind(kind.as_str()))] }
}

/// `kind`: file | passbook | splitwise.
pub fn statement_imported(kind: &'static str, rows: i64, skipped: i64) -> Event {
    Event {
        name: "bridge_statement_imported",
        props: vec![("kind", Value::Kind(kind)), ("rows", Value::Count(rows)), ("skipped", Value::Count(skipped))],
    }
}

/// `entry_kind`: normal | contra | cashContra | fundTransfer | crossPosting | split;
/// `outcome`: accepted (kept what was proposed) | changed.
pub fn entry_reviewed(entry_kind: &'static str, outcome: &'static str) -> Event {
    Event {
        name: "bridge_entry_reviewed",
        props: vec![("entry_kind", Value::Kind(entry_kind)), ("outcome", Value::Kind(outcome))],
    }
}

pub fn action_undone() -> Event {
    Event { name: "bridge_action_undone", props: vec![] }
}

/// `kind`: bank | trade.
pub fn push_done(kind: &'static str, vouchers: i64, failed: i64) -> Event {
    Event {
        name: "bridge_push_done",
        props: vec![("kind", Value::Kind(kind)), ("vouchers", Value::Count(vouchers)), ("failed", Value::Count(failed))],
    }
}

pub fn push_failed(kind: &'static str, error: ErrorKind) -> Event {
    Event {
        name: "bridge_push_failed",
        props: vec![("kind", Value::Kind(kind)), ("error_kind", Value::Kind(error.as_str()))],
    }
}

pub fn unlocked() -> Event {
    Event { name: "bridge_unlocked", props: vec![] }
}

/// PostHog's own exception event: the type and the source location only.
pub fn exception(location: Option<(&str, u32)>) -> Event {
    let mut props = vec![("$exception_type", Value::Kind("panic"))];
    if let Some((file, line)) = location {
        props.push(("$exception_location", Value::Location(format!("{}:{line}", clean_path(file)))));
    }
    Event { name: "$exception", props }
}

/// A source path without anything machine-specific (the build folder, the
/// user's cargo registry): `src/…` for ours, `crate/…` for a dependency.
fn clean_path(file: &str) -> String {
    let f = file.replace('\\', "/");
    if let Some(i) = f.rfind("/src/") {
        let before = &f[..i];
        let krate = before.rsplit('/').next().unwrap_or("");
        let rest = &f[i + 1..];
        return if krate == "src-tauri" || krate.is_empty() { rest.to_string() } else { format!("{krate}/{rest}") };
    }
    f.rsplit('/').next().unwrap_or("").to_string()
}

// --- Configuration and queue --------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct Config {
    key: String,
    host: String,
    install_id: String,
}

#[derive(Debug, Default)]
struct Inner {
    config: Option<Config>,
    enabled: bool,
    build: &'static str,
    version: String,
    queue: Vec<Json>,
}

pub struct Telemetry {
    inner: Mutex<Inner>,
}

static GLOBAL: OnceLock<Telemetry> = OnceLock::new();

/// The shared state, also after a panic poisoned its lock: usage statistics
/// must never turn a finished import or push into a failure.
fn inner() -> std::sync::MutexGuard<'static, Inner> {
    global().inner.lock().unwrap_or_else(|e| e.into_inner())
}

fn global() -> &'static Telemetry {
    GLOBAL.get_or_init(|| Telemetry { inner: Mutex::new(Inner { build: "real", ..Default::default() }) })
}

/// Set once at start-up from the Tauri config.
pub fn init(identifier: &str, version: &str) {
    let mut g = inner();
    g.build = if identifier == TEST_IDENTIFIER { "test" } else { "real" };
    g.version = version.to_string();
}

/// The build-time key, if this build was made with one.
fn build_key() -> Option<&'static str> {
    option_env!("TALLY_BRIDGE_POSTHOG_KEY").filter(|k| !k.trim().is_empty())
}

fn build_host() -> &'static str {
    option_env!("TALLY_BRIDGE_POSTHOG_HOST").filter(|h| !h.trim().is_empty()).unwrap_or(DEFAULT_HOST)
}

/// The settings as stored (absent = the defaults: enabled, no key).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub enabled: Option<bool>,
    pub key: Option<String>,
    pub install_id: Option<String>,
}

pub fn read_settings(conn: &rusqlite::Connection) -> crate::Result<Settings> {
    use crate::db::store::get_setting;
    let s = |k| -> crate::Result<Option<String>> {
        Ok(get_setting(conn, k)?.map(|v| serde_json::from_str::<String>(&v).unwrap_or(v)).filter(|v| !v.trim().is_empty()))
    };
    Ok(Settings {
        enabled: s(ENABLED_KEY)?.map(|v| v != "false" && v != "off"),
        key: s(POSTHOG_KEY)?,
        install_id: s(INSTALL_ID_KEY)?,
    })
}

/// Load the settings after unlock (and after a change); creates the install id
/// the first time a key is present. Never fails the caller's work.
pub fn configure(conn: &rusqlite::Connection) {
    if let Err(e) = try_configure(conn) {
        eprintln!("telemetry: settings not read: {e}");
    }
}

fn try_configure(conn: &rusqlite::Connection) -> crate::Result<()> {
    let s = read_settings(conn)?;
    let key = s.key.clone().or_else(|| build_key().map(str::to_string));
    let enabled = s.enabled.unwrap_or(true);
    let config = match key {
        Some(key) if enabled => {
            let install_id = match s.install_id {
                Some(id) => id,
                None => {
                    let id = new_install_id();
                    crate::db::store::set_setting(conn, INSTALL_ID_KEY, &serde_json::to_string(&id).unwrap())?;
                    id
                }
            };
            Some(Config { key, host: build_host().to_string(), install_id })
        }
        _ => None,
    };
    let mut g = inner();
    g.enabled = enabled;
    if config.is_none() {
        g.queue.clear();
    }
    g.config = config;
    Ok(())
}

fn new_install_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Whether a key is configured (settings or build) — for Settings' status.
pub fn key_configured(s: &Settings) -> bool {
    s.key.is_some() || build_key().is_some()
}

pub fn build_kind() -> &'static str {
    inner().build
}

/// Record an event. A no-op without a key or when switched off.
pub fn capture(event: Event) {
    let mut g = inner();
    let Some(cfg) = g.config.clone() else { return };
    let body = to_posthog(&event, &cfg.install_id, g.build, &g.version, chrono::Utc::now());
    g.queue.push(body);
    if g.queue.len() > QUEUE_CAP {
        let extra = g.queue.len() - QUEUE_CAP;
        g.queue.drain(..extra);
    }
}

fn to_posthog(e: &Event, distinct_id: &str, build: &str, version: &str, at: chrono::DateTime<chrono::Utc>) -> Json {
    let mut props = Map::new();
    for (k, v) in &e.props {
        props.insert((*k).to_string(), v.to_json());
    }
    props.insert("app".into(), json!("bridge"));
    props.insert("app_version".into(), json!(version));
    props.insert("build".into(), json!(build));
    props.insert("$process_person_profile".into(), json!(false));
    // No IP-based location lookup (the project must also discard client IPs).
    props.insert("$geoip_disable".into(), json!(true));
    props.insert("$lib".into(), json!("tally-bridge"));
    json!({
        "event": e.name,
        "distinct_id": distinct_id,
        "timestamp": at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "properties": props,
    })
}

/// Take what is queued, with where to send it.
fn take_batch() -> Option<(Config, Vec<Json>)> {
    let mut g = inner();
    let cfg = g.config.clone()?;
    if g.queue.is_empty() {
        return None;
    }
    Some((cfg, std::mem::take(&mut g.queue)))
}

/// Put a batch back after a failed send (newest kept within the cap).
fn requeue(mut batch: Vec<Json>) {
    let mut g = inner();
    if g.config.is_none() {
        return;
    }
    batch.append(&mut g.queue);
    let extra = batch.len().saturating_sub(QUEUE_CAP);
    batch.drain(..extra);
    g.queue = batch;
}

#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Done,
    Retry,
    Dropped,
}

/// What to do with a batch after PostHog answered `status`: a refusal of
/// the batch itself (a bad or revoked key, a malformed body — any 4xx but
/// 429) is dropped rather than re-posted every 30 s forever.
fn send_outcome(status: u16) -> Sent {
    match status {
        200..=299 => Sent::Done,
        429 => Sent::Retry,
        400..=499 => Sent::Dropped,
        _ => Sent::Retry,
    }
}

/// Send everything queued (PostHog `/batch/`). Failures keep the events for
/// the next try; nothing is ever shown to the user.
pub async fn flush(client: &reqwest::Client) {
    let Some((cfg, batch)) = take_batch() else { return };
    let url = format!("{}/batch/", cfg.host.trim_end_matches('/'));
    let body = json!({ "api_key": cfg.key, "batch": batch });
    let outcome = client
        .post(url)
        .timeout(std::time::Duration::from_secs(15))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map(|r| send_outcome(r.status().as_u16()))
        .unwrap_or(Sent::Retry);
    if outcome == Sent::Retry {
        let Json::Array(batch) = body["batch"].clone() else { return };
        requeue(batch);
    }
}

/// Background sender: flushes every 30 s for the life of the app.
pub fn start_sender() {
    tauri::async_runtime::spawn(async {
        let client = reqwest::Client::new();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            flush(&client).await;
        }
    });
}

/// Report panics as `$exception` (type + location only), then run the
/// previous hook as before.
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info.location().map(|l| (l.file(), l.line()));
        // Never block or panic inside the hook.
        if let Some(t) = GLOBAL.get() {
            if t.inner.try_lock().is_ok() {
                capture(exception(loc));
            }
        }
        prev(info);
    }));
}

// --- Sync helpers ---------------------------------------------------------------

/// `bridge_rows_collected` events for one accepted page: per source, the ack
/// counts. Sources and statuses are read from the typed request / response.
pub fn rows_collected_for_page(
    txns: &[crate::sync::protocol::Txn],
    acks: &[crate::sync::protocol::Ack],
) -> Vec<Event> {
    use crate::sync::protocol::{AckStatus, TxnSource};
    fn source_str(s: TxnSource) -> &'static str {
        // Through serde so a new source needs no change here.
        match serde_json::to_value(s).ok().as_ref().and_then(Json::as_str) {
            Some("sms") => "sms",
            Some("manual") => "manual",
            Some("mail") => "mail",
            _ => "other",
        }
    }
    let src_of: std::collections::HashMap<&str, &'static str> =
        txns.iter().map(|t| (t.uuid.as_str(), source_str(t.facts.source))).collect();
    let mut counts: Vec<(&'static str, [i64; 4])> = Vec::new();
    for a in acks {
        let src = src_of.get(a.uuid.as_str()).copied().unwrap_or("other");
        let i = match counts.iter().position(|(s, _)| *s == src) {
            Some(i) => i,
            None => {
                counts.push((src, [0; 4]));
                counts.len() - 1
            }
        };
        let slot = match a.status {
            AckStatus::Accepted => 0,
            AckStatus::Stale => 1,
            AckStatus::Locked => 2,
            AckStatus::Rejected => 3,
        };
        counts[i].1[slot] += 1;
    }
    counts.into_iter().map(|(s, c)| rows_collected(s, c[0], c[1], c[2], c[3])).collect()
}

#[cfg(test)]
pub(crate) fn reset_for_test(config: Option<(&str, &str)>) {
    let mut g = inner();
    g.queue.clear();
    g.config = config.map(|(k, id)| Config { key: k.into(), host: DEFAULT_HOST.into(), install_id: id.into() });
}

#[cfg(test)]
pub(crate) fn queued_for_test() -> Vec<Json> {
    inner().queue.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests share the global; run the stateful ones under one lock.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn nothing_is_queued_without_a_key() {
        let _s = SERIAL.lock().unwrap();
        reset_for_test(None);
        capture(unlocked());
        assert!(queued_for_test().is_empty());
    }

    #[test]
    fn events_carry_the_common_properties_and_only_their_own() {
        let _s = SERIAL.lock().unwrap();
        reset_for_test(Some(("phc_test", "abc123")));
        capture(push_done("bank", 3, 1));
        let q = queued_for_test();
        reset_for_test(None);
        assert_eq!(q.len(), 1);
        let e = &q[0];
        assert_eq!(e["event"], "bridge_push_done");
        assert_eq!(e["distinct_id"], "abc123");
        let p = e["properties"].as_object().unwrap();
        let mut keys: Vec<&str> = p.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(
            keys,
            ["$geoip_disable", "$lib", "$process_person_profile", "app", "app_version", "build", "failed", "kind", "vouchers"]
        );
        assert_eq!(p["$geoip_disable"], true);
        assert_eq!(p["app"], "bridge");
        assert_eq!(p["vouchers"], 3);
    }

    #[test]
    fn a_refused_batch_is_dropped_not_retried_forever() {
        assert_eq!(send_outcome(200), Sent::Done);
        assert_eq!(send_outcome(401), Sent::Dropped);
        assert_eq!(send_outcome(400), Sent::Dropped);
        assert_eq!(send_outcome(429), Sent::Retry);
        assert_eq!(send_outcome(503), Sent::Retry);
    }

    #[test]
    fn queue_is_capped_and_cleared_when_switched_off() {
        let _s = SERIAL.lock().unwrap();
        reset_for_test(Some(("k", "id")));
        for _ in 0..QUEUE_CAP + 20 {
            capture(action_undone());
        }
        assert_eq!(queued_for_test().len(), QUEUE_CAP);
        requeue(vec![json!({"event": "old"})]);
        let q = queued_for_test();
        assert_eq!(q.len(), QUEUE_CAP);
        assert_ne!(q[0]["event"], "old", "the oldest events are the ones dropped");
        reset_for_test(None);
        requeue(vec![json!({"event": "x"})]);
        assert!(queued_for_test().is_empty(), "nothing is kept once switched off");
    }

    #[test]
    fn configure_reads_settings_and_the_switch() {
        let _s = SERIAL.lock().unwrap();
        let conn = crate::db::open_in_memory().unwrap();
        reset_for_test(None);
        configure(&conn);
        capture(unlocked());
        assert!(queued_for_test().is_empty() || build_key().is_some(), "no key in settings: off");
        crate::db::store::set_setting(&conn, POSTHOG_KEY, "\"phc_from_sources\"").unwrap();
        configure(&conn);
        capture(unlocked());
        let q = queued_for_test();
        assert_eq!(q.len(), 1);
        let id = read_settings(&conn).unwrap().install_id.expect("install id created");
        assert_eq!(id.len(), 32);
        assert_eq!(q[0]["distinct_id"], id.as_str());
        // The off switch drops what is queued and stops capturing.
        crate::db::store::set_setting(&conn, ENABLED_KEY, "false").unwrap();
        configure(&conn);
        assert!(queued_for_test().is_empty());
        capture(unlocked());
        assert!(queued_for_test().is_empty());
        reset_for_test(None);
    }

    #[test]
    fn exception_sends_a_cleaned_location_only() {
        let e = exception(Some(("C:\\Users\\someone\\code\\tally-bridge\\src-tauri\\src\\db\\store.rs", 42)));
        assert_eq!(e.props[1].1, Value::Location("src/db/store.rs:42".into()));
        let e = exception(Some(("/home/u/.cargo/registry/src/index/serde_json-1.0/src/de.rs", 7)));
        assert_eq!(e.props[1].1, Value::Location("serde_json-1.0/src/de.rs:7".into()));
        assert_eq!(exception(None).props.len(), 1);
    }

    #[test]
    fn rows_collected_groups_acks_by_source() {
        use crate::sync::protocol::{Ack, AckStatus};
        let mut sms = crate::mobile::tests::txn(1);
        sms.uuid = "u1".into();
        let mut manual = crate::mobile::tests::txn(1);
        manual.uuid = "u2".into();
        manual.facts.source = crate::sync::protocol::TxnSource::Manual;
        let ack = |u: &str, s| Ack {
            uuid: u.into(),
            rev: 1,
            status: s,
            reason: None,
            message: None,
            category_id: None,
        };
        let ev = rows_collected_for_page(
            &[sms, manual],
            &[ack("u1", AckStatus::Accepted), ack("u1", AckStatus::Stale), ack("u2", AckStatus::Rejected)],
        );
        assert_eq!(ev, vec![rows_collected("sms", 1, 1, 0, 0), rows_collected("manual", 0, 0, 0, 1)]);
    }

    #[test]
    fn error_kinds_come_from_the_fixed_list() {
        for k in [ErrorKind::Network, ErrorKind::Locked, ErrorKind::Refused, ErrorKind::Protocol, ErrorKind::Timeout, ErrorKind::Other] {
            assert!(["network", "locked", "refused", "protocol", "timeout", "other"].contains(&k.as_str()));
        }
    }
}
