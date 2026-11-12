//! End-to-end tests of the daemon: a real TLS listener on 127.0.0.1:0, a
//! temp unlocked DB and a reqwest client presenting a self-signed client
//! certificate while pinning the desktop certificate.

use std::sync::{Arc, Mutex};

use reqwest::StatusCode;
use rusqlite::{params, Connection};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use serde_json::{json, Value};
use tokio::sync::watch;

use super::identity::{self, AllowedDevice};
use super::protocol::*;
use super::routes::Ctx;
use super::{install_connection, server, spool, tls, SyncHandle};
use crate::db::mobile;
use crate::mobile::tests::txn;

const CO: &str = "co-1";

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// The phone side of the pin: accept exactly one desktop certificate.
#[derive(Debug)]
struct Pin {
    sha: String,
    algs: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if tls::sha256_hex(end_entity) == self.sha {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("desktop certificate pin mismatch".into()))
        }
    }

    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.algs)
    }

    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

struct Phone {
    client: reqwest::Client,
    cert_der: Vec<u8>,
    base: String,
}

struct Harness {
    db: Arc<Mutex<Option<Connection>>>,
    dir: tempfile::TempDir,
    ctx: Arc<Ctx>,
    pin: String,
    base: String,
    _stop: watch::Sender<bool>,
}

fn phone(base: &str, pin: &str, with_cert: bool) -> Phone {
    let (cert_der, key_der) = tls::generate_self_signed().unwrap();
    let p = tls::provider();
    let b = ClientConfig::builder_with_provider(p.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pin { sha: pin.into(), algs: p.signature_verification_algorithms }));
    let cfg = if with_cert {
        b.with_client_auth_cert(
            vec![CertificateDer::from(cert_der.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der)),
        )
        .unwrap()
    } else {
        b.with_no_client_auth()
    };
    let client = reqwest::Client::builder().use_preconfigured_tls(cfg).build().unwrap();
    Phone { client, cert_der, base: base.into() }
}

impl Phone {
    async fn send(&self, req: reqwest::RequestBuilder) -> (StatusCode, Value, reqwest::header::HeaderMap) {
        let r = req.send().await.expect("request");
        let (s, h) = (r.status(), r.headers().clone());
        let text = r.text().await.unwrap();
        (s, serde_json::from_str(&text).unwrap_or(Value::Null), h)
    }

    async fn post(&self, path: &str, body: &Value) -> (StatusCode, Value, reqwest::header::HeaderMap) {
        self.send(self.client.post(format!("{}{path}", self.base)).header("content-type", "application/json").body(body.to_string())).await
    }

    async fn post_raw(&self, path: &str, body: Vec<u8>) -> (StatusCode, Value, reqwest::header::HeaderMap) {
        self.send(self.client.post(format!("{}{path}", self.base)).body(body)).await
    }

    async fn get(&self, path: &str) -> (StatusCode, Value, reqwest::header::HeaderMap) {
        self.send(self.client.get(format!("{}{path}", self.base))).await
    }

    async fn pair(&self, token: &str) -> (StatusCode, Value, reqwest::header::HeaderMap) {
        use base64::Engine;
        self.post(
            "/v1/pair",
            &json!({"protocol":1,"token":token,"deviceName":"Test Pixel","appVersion":"0.1.0",
                    "certDerBase64": base64::engine::general_purpose::STANDARD.encode(&self.cert_der)}),
        )
        .await
    }

    async fn hello(&self) -> (StatusCode, Value, reqwest::header::HeaderMap) {
        self.post("/v1/hello", &json!({"protocol":1,"appVersion":"0.1.0","rulesVersion":"2026-11-01"})).await
    }
}

fn txns_body(uuids: &[&str]) -> Value {
    let txns: Vec<Txn> = uuids
        .iter()
        .map(|u| {
            let mut t = txn(1);
            t.uuid = (*u).into();
            t
        })
        .collect();
    serde_json::to_value(TxnsRequest { txns, accounts: None }).unwrap()
}

const U1: &str = "00000000-0000-4000-8000-000000000001";
const U2: &str = "00000000-0000-4000-8000-000000000002";
const U3: &str = "00000000-0000-4000-8000-000000000003";

async fn harness(spool_cap: u64) -> Harness {
    let conn = crate::db::open_in_memory().unwrap();
    conn.execute("INSERT INTO tally_companies (guid, name) VALUES (?1, 'Family')", [CO]).unwrap();
    conn.execute(
        "INSERT INTO tally_ledgers (guid, company, name, bank_account_no) VALUES (?1, ?2, 'HDFC CC 4321', 'XXXX4321')",
        params!["co-1-0000003b", CO],
    )
    .unwrap();
    let (sk, pk) = spool::generate_keypair();
    spool::store_secret(&conn, &sk).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let id = identity::generate("TEST-PC", 0, pk).unwrap();
    identity::save(dir.path(), &id).unwrap();

    let db = Arc::new(Mutex::new(Some(conn)));
    let ctx = Arc::new(Ctx::new(db.clone(), dir.path().to_path_buf(), "TEST-PC".into(), pk, spool_cap, vec![]));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = watch::channel(false);
    let cfg = tls::server_config(&id.cert_der, &id.key_der).unwrap();
    tokio::spawn(server::serve(listener, cfg, ctx.clone(), rx));
    Harness { db, dir, ctx, pin: id.cert_sha256(), base: format!("https://127.0.0.1:{}", addr.port()), _stop: tx }
}

impl Harness {
    fn token(&self) -> String {
        let g = self.db.lock().unwrap();
        mobile::create_pairing_token(g.as_ref().unwrap(), CO, "Kishan", Some("Pixel"), 300, now()).unwrap().0
    }

    fn phone(&self) -> Phone {
        phone(&self.base, &self.pin, true)
    }

    fn lock(&self) -> Connection {
        self.db.lock().unwrap().take().expect("was unlocked")
    }

    fn unlock(&self, conn: Connection) {
        install_connection(&self.db, &SyncHandle::default(), self.dir.path(), conn);
    }

    fn spool_path(&self) -> std::path::PathBuf {
        self.dir.path().join(spool::SPOOL_FILE)
    }
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or("")
}

#[tokio::test(flavor = "multi_thread")]
async fn full_lifecycle() {
    let h = harness(spool::DEFAULT_CAP).await;
    let ph = h.phone();

    // --- pairing ---------------------------------------------------------------
    // A bad token, then a body whose cert is not the TLS cert, both refused.
    let (s, v, _) = ph.pair("00000000000000000000000000000000").await;
    assert_eq!((s, code(&v)), (StatusCode::FORBIDDEN, "tokenInvalid"));
    let token = h.token();
    let other = tls::generate_self_signed().unwrap().0;
    {
        use base64::Engine;
        let (s, v, _) = ph
            .post(
                "/v1/pair",
                &json!({"protocol":1,"token":token,"deviceName":"X","appVersion":"0.1.0",
                        "certDerBase64": base64::engine::general_purpose::STANDARD.encode(&other)}),
            )
            .await;
        assert_eq!((s, code(&v)), (StatusCode::BAD_REQUEST, "badRequest"));
    }
    // The mismatch did not burn the token.
    let (s, v, _) = ph.pair(&token).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let pair: PairResponse = serde_json::from_value(v).unwrap();
    assert_eq!(pair.company, CompanyRef { guid: CO.into(), name: "Family".into() });
    assert_eq!(pair.person, "Kishan");
    assert_eq!(pair.desktop_name, "TEST-PC");
    let device_id = pair.device_id;
    let (s, v, _) = ph.pair(&token).await;
    assert_eq!((s, code(&v)), (StatusCode::CONFLICT, "tokenUsed"));

    // The allowlist file followed the pairing.
    let on_disk = identity::load(h.dir.path()).unwrap().unwrap();
    assert_eq!(
        on_disk.devices,
        vec![AllowedDevice { device_id: device_id.clone(), cert_sha256: tls::sha256_hex(&ph.cert_der), revoked: false }]
    );

    // --- hello -------------------------------------------------------------------
    let (s, v, _) = ph.hello().await;
    assert_eq!(s, StatusCode::OK);
    let hello: HelloResponse = serde_json::from_value(v).unwrap();
    assert_eq!(hello.desktop_state, DesktopState::Unlocked);
    assert_eq!(hello.device_id, device_id);
    assert_eq!(hello.seq, Some(0));
    assert_eq!(hello.company.unwrap().name, "Family");
    let (s, v, _) = ph.post("/v1/hello", &json!({"protocol":2,"appVersion":"0.1.0","rulesVersion":"x"})).await;
    assert_eq!((s, code(&v)), (StatusCode::UPGRADE_REQUIRED, "protocolMismatch"));
    assert_eq!(v["error"]["minAppVersion"], "0.1.0");
    assert_eq!(v["error"]["desktopProtocol"], 1);

    // --- push twice ---------------------------------------------------------------
    let body = txns_body(&[U1, U2]);
    let (s, v, _) = ph.post("/v1/txns", &body).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let r: TxnsResponse = serde_json::from_value(v).unwrap();
    assert_eq!(r.acks.len(), 2);
    assert!(r.acks.iter().all(|a| a.status == AckStatus::Accepted), "{:?}", r.acks);
    assert_eq!(r.account_acks, Some(vec![]));
    let (s, v, _) = ph.post("/v1/txns", &body).await;
    assert_eq!(s, StatusCode::OK);
    let r2: TxnsResponse = serde_json::from_value(v).unwrap();
    assert!(r2.acks.iter().all(|a| a.status == AckStatus::Stale), "{:?}", r2.acks);

    // Validation: empty page and >200 are 400.
    let (s, v, _) = ph.post("/v1/txns", &json!({"txns": []})).await;
    assert_eq!((s, code(&v)), (StatusCode::BAD_REQUEST, "badRequest"));
    let many: Vec<String> = (0..201).map(|i| format!("00000000-0000-4000-8000-{i:012}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let (s, _, _) = ph.post("/v1/txns", &txns_body(&many)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // --- changes + reference -------------------------------------------------------
    let (s, v, _) = ph.get("/v1/changes?since=0").await;
    assert_eq!(s, StatusCode::OK);
    let ch: ChangesResponse = serde_json::from_value(v).unwrap();
    assert_eq!(ch.changes.len(), 2);
    assert!(ch.changes.iter().all(|c| c.received_rev == 1));
    assert!(!ch.has_more);
    let (s, _, _) = ph.get("/v1/changes?since=abc").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v, _) = ph.get("/v1/reference?since=0").await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["companies"].is_array());

    // --- locked ----------------------------------------------------------------------
    let conn = h.lock();
    let (s, v, _) = ph.hello().await;
    assert_eq!(s, StatusCode::OK);
    let hello: HelloResponse = serde_json::from_value(v).unwrap();
    assert_eq!(hello.desktop_state, DesktopState::Locked);
    assert!(hello.company.is_none() && hello.person.is_none() && hello.seq.is_none());
    assert_eq!(hello.device_id, device_id);

    // Shape / cap validation still applies while locked.
    let (s, _, _) = ph.post_raw("/v1/txns", b"not json".to_vec()).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = ph.post("/v1/txns", &txns_body(&many)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(!h.spool_path().exists());

    let (s, v, _) = ph.post("/v1/txns", &txns_body(&[U3])).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let sp: SpooledResponse = serde_json::from_value(v).unwrap();
    assert_eq!((sp.status.as_str(), sp.spooled_count), ("spooled", 1));
    // Re-pushing a spooled page is fine (idempotent on replay).
    let (s, _, _) = ph.post("/v1/txns", &txns_body(&[U3])).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let raw = std::fs::read(h.spool_path()).unwrap();
    assert!(!raw.windows(U3.len()).any(|w| w == U3.as_bytes()), "spool must be sealed");

    for (path, locked_pair) in [("/v1/changes?since=0", false), ("/v1/reference?since=0", false)] {
        let (s, v, hd) = ph.get(path).await;
        assert_eq!((s, code(&v)), (StatusCode::SERVICE_UNAVAILABLE, "locked"), "{path} {locked_pair}");
        assert_eq!(hd.get("retry-after").unwrap(), "30");
    }
    let (s, v, _) = ph.pair("whatever").await;
    assert_eq!((s, code(&v)), (StatusCode::SERVICE_UNAVAILABLE, "locked"));

    // --- unlock + drain -----------------------------------------------------------------
    h.unlock(conn);
    assert!(!h.spool_path().exists(), "spool deleted after replay");
    let (s, v, _) = ph.get("/v1/changes?since=0").await;
    assert_eq!(s, StatusCode::OK);
    let ch: ChangesResponse = serde_json::from_value(v).unwrap();
    assert_eq!(ch.changes.len(), 3, "{:?}", ch.changes);
    assert!(ch.changes.iter().any(|c| c.uuid == U3 && c.received_rev == 1));

    // --- unknown cert ------------------------------------------------------------------------
    let stranger = phone(&h.base, &h.pin, true);
    let nocert = phone(&h.base, &h.pin, false);
    for p in [&stranger, &nocert] {
        let (s, v, _) = p.hello().await;
        assert_eq!((s, code(&v)), (StatusCode::UNAUTHORIZED, "unknownDevice"));
        let (s, v, _) = p.get("/v1/changes?since=0").await;
        assert_eq!((s, code(&v)), (StatusCode::UNAUTHORIZED, "unknownDevice"));
    }

    // --- revoke (unlocked) ----------------------------------------------------------------------
    {
        let g = h.db.lock().unwrap();
        let conn = g.as_ref().unwrap();
        mobile::revoke_device(conn, &device_id, now()).unwrap();
        h.ctx.refresh_devices(conn).unwrap();
    }
    let (s, v, _) = ph.hello().await;
    assert_eq!((s, code(&v)), (StatusCode::FORBIDDEN, "revoked"));
    assert!(identity::load(h.dir.path()).unwrap().unwrap().devices[0].revoked);

    // --- revoke while locked --------------------------------------------------------------------
    let conn = h.lock();
    let (s, v, _) = ph.hello().await;
    assert_eq!((s, code(&v)), (StatusCode::FORBIDDEN, "revoked"));
    let (s, v, _) = ph.post("/v1/txns", &txns_body(&[U1])).await;
    assert_eq!((s, code(&v)), (StatusCode::FORBIDDEN, "revoked"));
    assert!(!h.spool_path().exists(), "a revoked device's push is never spooled");
    for p in [&stranger, &nocert] {
        let (s, v, _) = p.hello().await;
        assert_eq!((s, code(&v)), (StatusCode::UNAUTHORIZED, "unknownDevice"));
    }
    h.unlock(conn);
}

#[tokio::test(flavor = "multi_thread")]
async fn spool_full_returns_507_and_stores_nothing() {
    // Room for roughly one small record.
    let h = harness(1500).await;
    let ph = h.phone();
    let (s, _, _) = ph.pair(&h.token()).await;
    assert_eq!(s, StatusCode::OK);
    let _conn = h.lock();

    let (s, _, _) = ph.post("/v1/txns", &txns_body(&[U1])).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let size = std::fs::metadata(h.spool_path()).unwrap().len();
    assert!(size > 0 && size <= 1500);
    let mut full = false;
    for _ in 0..4 {
        let (s, v, _) = ph.post("/v1/txns", &txns_body(&[U2])).await;
        if s == StatusCode::INSUFFICIENT_STORAGE {
            assert_eq!(code(&v), "spoolFull");
            full = true;
            break;
        }
    }
    assert!(full, "cap never reached");
    let after = std::fs::metadata(h.spool_path()).unwrap().len();
    assert!(after <= 1500);
    let (s, _, _) = ph.post("/v1/txns", &txns_body(&[U2])).await;
    assert_eq!(s, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(std::fs::metadata(h.spool_path()).unwrap().len(), after);
}

#[tokio::test(flavor = "multi_thread")]
async fn pair_attempts_are_rate_limited() {
    let h = harness(spool::DEFAULT_CAP).await;
    let ph = h.phone();
    for _ in 0..5 {
        let (s, _, _) = ph.pair("11111111111111111111111111111111").await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }
    let (s, v, _) = ph.pair(&h.token()).await;
    assert_eq!((s, code(&v)), (StatusCode::TOO_MANY_REQUESTS, "rateLimited"));
    assert!(v["error"]["retryAfterSeconds"].as_i64().unwrap() > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_desktop_pin_is_refused_by_the_phone_side() {
    let h = harness(spool::DEFAULT_CAP).await;
    let p = phone(&h.base, &"0".repeat(64), true);
    assert!(p.client.post(format!("{}/v1/hello", p.base)).body("{}").send().await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_body_is_rejected() {
    let h = harness(spool::DEFAULT_CAP).await;
    let ph = h.phone();
    let (s, _, _) = ph.pair(&h.token()).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = ph.post_raw("/v1/txns", vec![b' '; super::routes::MAX_BODY + 1024]).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
}

#[test]
fn drain_skips_unknown_devices_and_sets_aside_unreadable_records() {
    let conn = crate::db::open_in_memory().unwrap();
    conn.execute("INSERT INTO tally_companies (guid, name) VALUES (?1, 'Family')", [CO]).unwrap();
    let (sk, pk) = spool::generate_keypair();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(spool::SPOOL_FILE);
    let sp = spool::Spool::new(path.clone(), spool::DEFAULT_CAP);
    let body = serde_json::to_vec(&txns_body(&[U1])).unwrap();
    sp.append(&spool::seal_record(&pk, "no-such-device", &body).unwrap()).unwrap();
    let rep = spool::drain_spool(&conn, &path, &sk).unwrap();
    assert_eq!((rep.applied, rep.skipped, rep.unreadable), (0, 1, 0));
    assert!(!path.exists());

    // Records sealed to a different key are unreadable: kept aside, not deleted.
    let (_, other_pk) = spool::generate_keypair();
    sp.append(&spool::seal_record(&other_pk, "d", &body).unwrap()).unwrap();
    let rep = spool::drain_spool(&conn, &path, &sk).unwrap();
    assert_eq!(rep.unreadable, 1);
    assert!(!path.exists());
    let kept = std::fs::read_dir(dir.path()).unwrap().filter_map(|e| e.ok()).any(|e| {
        e.file_name().to_string_lossy().starts_with("sync_spool.unreadable-")
    });
    assert!(kept);
}

#[test]
fn restart_rebinds_the_configured_port_instead_of_drifting() {
    use std::time::Duration;
    let held = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = held.local_addr().unwrap().port();
    // The old listener releases the port shortly after the new one starts binding.
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
    });
    let l = super::bind_preferred("127.0.0.1", port, Duration::from_secs(2)).unwrap();
    assert_eq!(l.local_addr().unwrap().port(), port, "must not drift to port+1");
    releaser.join().unwrap();
    // Without a grace period the old behaviour (fallback to the next port) remains.
    let busy = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let bp = busy.local_addr().unwrap().port();
    if let Ok(l) = super::bind_preferred("127.0.0.1", bp, Duration::ZERO) {
        assert_ne!(l.local_addr().unwrap().port(), bp);
    }
}
