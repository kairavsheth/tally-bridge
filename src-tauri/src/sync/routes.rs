//! Request handling for the `/v1/` routes (PROTOCOL.md section 3).
//!
//! Thin by design: parse, authenticate by client-certificate pin, take the
//! database mutex only for the db call (inside `spawn_blocking`, never across
//! an await), delegate to `db::mobile`, serialise. Error precedence follows
//! section 4: protocolMismatch, authentication, locked, validation, spoolFull.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use rusqlite::Connection;
use serde::Serialize;

use super::identity::{self, AllowedDevice};
use super::protocol::*;
use super::spool::{self, Spool, SpoolError};
use super::tls::sha256_hex;
use crate::db::mobile::{self, Device, PairError, TokenError};

/// Lowest accepted app version.
pub const MIN_APP_VERSION: &str = "0.1.0";
/// Request body cap (a 200-txn page with SMS bodies is well under 1 MiB).
pub const MAX_BODY: usize = 4 * 1024 * 1024;
pub const MAX_TXNS_PER_PAGE: usize = 200;
const PAIR_FAILURES_PER_MIN: usize = 5;

pub type Resp = Response<Full<Bytes>>;

/// Per-process state shared by every connection.
pub struct Ctx {
    pub db: Arc<Mutex<Option<Connection>>>,
    pub dir: std::path::PathBuf,
    pub desktop_name: String,
    pub spool_public: [u8; 32],
    pub spool_cap: u64,
    /// Mirror of the identity file's allowlist; authoritative only while locked.
    pub devices: RwLock<Vec<AllowedDevice>>,
    pair_failures: Mutex<HashMap<IpAddr, Vec<Instant>>>,
}

impl Ctx {
    pub fn new(
        db: Arc<Mutex<Option<Connection>>>,
        dir: std::path::PathBuf,
        desktop_name: String,
        spool_public: [u8; 32],
        spool_cap: u64,
        devices: Vec<AllowedDevice>,
    ) -> Self {
        Self {
            db,
            dir,
            desktop_name,
            spool_public,
            spool_cap,
            devices: RwLock::new(devices),
            pair_failures: Mutex::new(HashMap::new()),
        }
    }

    /// Re-derive the allowlist from the `devices` table into memory and the
    /// identity file. Call after pairing or revoking.
    pub fn refresh_devices(&self, conn: &Connection) -> crate::error::Result<()> {
        let devs = identity::devices_from_db(conn)?;
        *self.devices.write().unwrap_or_else(|e| e.into_inner()) = devs.clone();
        identity::update_file(&self.dir, Some(devs), None)
    }

    fn pair_blocked(&self, ip: IpAddr) -> Option<u64> {
        let mut m = self.pair_failures.lock().unwrap_or_else(|e| e.into_inner());
        let v = m.entry(ip).or_default();
        v.retain(|t| t.elapsed() < Duration::from_secs(60));
        if v.len() >= PAIR_FAILURES_PER_MIN {
            let oldest = v[0].elapsed().as_secs();
            return Some(60u64.saturating_sub(oldest).max(1));
        }
        None
    }

    fn pair_failed(&self, ip: IpAddr) {
        let mut m = self.pair_failures.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(ip).or_default().push(Instant::now());
    }
}

/// Who is on the other end of the TLS connection.
#[derive(Clone)]
pub struct Peer {
    pub ip: IpAddr,
    pub cert_der: Option<Vec<u8>>,
}

// --- responses ---------------------------------------------------------------------

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn json<T: Serialize>(status: StatusCode, v: &T) -> Resp {
    let body = serde_json::to_vec(v).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body)))
        .expect("static response parts are valid")
}

fn error_with(status: StatusCode, code: ErrorCode, message: &str, f: impl FnOnce(&mut ErrorBody)) -> Resp {
    let mut body = ErrorBody {
        code,
        message: message.to_string(),
        min_app_version: None,
        desktop_protocol: None,
        field: None,
        retry_after_seconds: None,
    };
    f(&mut body);
    let mut r = json(status, &ErrorEnvelope { error: body });
    if code == ErrorCode::Locked {
        r.headers_mut().insert("retry-after", "30".parse().expect("static header value"));
    }
    r
}

fn error(status: StatusCode, code: ErrorCode, message: &str) -> Resp {
    error_with(status, code, message, |_| {})
}

fn bad_request(message: &str, field: Option<&str>) -> Resp {
    error_with(StatusCode::BAD_REQUEST, ErrorCode::BadRequest, message, |b| {
        b.field = field.map(str::to_string)
    })
}

/// A 400 that can be carried until authentication has run (precedence).
#[derive(Clone)]
struct Bad {
    message: String,
    field: Option<String>,
}

impl Bad {
    fn new(message: impl Into<String>, field: Option<&str>) -> Self {
        Self { message: message.into(), field: field.map(str::to_string) }
    }

    fn resp(&self) -> Resp {
        bad_request(&self.message, self.field.as_deref())
    }
}

fn locked() -> Resp {
    error(StatusCode::SERVICE_UNAVAILABLE, ErrorCode::Locked, "Tally Bridge is locked. Unlock it on the desktop and retry.")
}

fn unknown_device() -> Resp {
    error(StatusCode::UNAUTHORIZED, ErrorCode::UnknownDevice, "This device is not paired with this desktop. Pair it again.")
}

fn revoked() -> Resp {
    error(StatusCode::FORBIDDEN, ErrorCode::Revoked, "This device was revoked on the desktop.")
}

fn internal(e: impl std::fmt::Display) -> Resp {
    eprintln!("sync: internal error: {e}");
    error(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal, "Unexpected desktop error. Retry later.")
}

fn mismatch(msg: &str) -> Resp {
    error_with(StatusCode::UPGRADE_REQUIRED, ErrorCode::ProtocolMismatch, msg, |b| {
        b.min_app_version = Some(MIN_APP_VERSION.to_string());
        b.desktop_protocol = Some(PROTOCOL_VERSION);
    })
}

// --- helpers -----------------------------------------------------------------------

/// `a < b` over dotted numeric versions ("0.1.0"; a pre-release suffix is ignored).
fn version_lt(a: &str, b: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.split(['-', '+']).next().unwrap_or("").split('.').map(|p| p.parse().unwrap_or(0)).collect()
    }
    let (pa, pb) = (parts(a), parts(b));
    for i in 0..pa.len().max(pb.len()) {
        let (x, y) = (pa.get(i).copied().unwrap_or(0), pb.get(i).copied().unwrap_or(0));
        if x != y {
            return x < y;
        }
    }
    false
}

/// The protocolMismatch check, run first on routes whose body carries
/// `protocol` / `appVersion` (works on loosely-parsed JSON so a mismatching
/// phone gets 426 even when its other fields are not ours).
fn precheck_version(body: &[u8]) -> Option<Resp> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    if let Some(p) = v.get("protocol").and_then(|p| p.as_i64()) {
        if p != PROTOCOL_VERSION {
            return Some(mismatch(&format!(
                "Protocol {p} is not supported; this desktop speaks protocol {PROTOCOL_VERSION}."
            )));
        }
    }
    if let Some(a) = v.get("appVersion").and_then(|a| a.as_str()) {
        if version_lt(a, MIN_APP_VERSION) {
            return Some(mismatch(&format!("App version {a} is too old; the minimum is {MIN_APP_VERSION}.")));
        }
    }
    None
}

async fn read_body(body: Incoming) -> std::result::Result<Bytes, Resp> {
    match tokio::time::timeout(Duration::from_secs(30), Limited::new(body, MAX_BODY).collect()).await {
        Ok(Ok(c)) => Ok(c.to_bytes()),
        Ok(Err(e)) if e.downcast_ref::<http_body_util::LengthLimitError>().is_some() => Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            ErrorCode::BadRequest,
            "Request body is too large.",
        )),
        _ => Err(bad_request("Could not read the request body.", None)),
    }
}

fn parse_since(query: Option<&str>) -> std::result::Result<i64, Bad> {
    for kv in query.unwrap_or("").split('&') {
        if let Some(v) = kv.strip_prefix("since=") {
            return match v.parse::<i64>() {
                Ok(n) if n >= 0 => Ok(n),
                _ => Err(Bad::new("`since` must be a non-negative integer.", Some("since"))),
            };
        }
    }
    Ok(0)
}

fn company_ref(conn: &Connection, guid: &str) -> CompanyRef {
    let name = mobile::company_name(conn, guid).ok().flatten().unwrap_or_else(|| guid.to_string());
    CompanyRef { guid: guid.to_string(), name }
}

/// Authenticate by client-certificate pin and run `unlocked` (database
/// available, device read from it) or `locked` (identity-file allowlist) while
/// holding the database mutex — so the state seen is the state acted on.
async fn authed<U, L>(ctx: &Arc<Ctx>, peer: &Peer, unlocked: U, locked_fn: L) -> Resp
where
    U: FnOnce(&Connection, &Device) -> Resp + Send + 'static,
    L: FnOnce(&AllowedDevice) -> Resp + Send + 'static,
{
    let Some(der) = &peer.cert_der else { return unknown_device() };
    let pin = sha256_hex(der);
    let ctx = ctx.clone();
    tokio::task::spawn_blocking(move || {
        let g = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref() {
            Some(conn) => match mobile::device_by_cert(conn, &pin) {
                Ok(Some(d)) if d.revoked_at.is_some() => revoked(),
                Ok(Some(d)) => unlocked(conn, &d),
                Ok(None) => unknown_device(),
                Err(e) => internal(e),
            },
            None => {
                let found = ctx
                    .devices
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .find(|d| d.cert_sha256 == pin)
                    .cloned();
                match found {
                    None => unknown_device(),
                    Some(d) if d.revoked => revoked(),
                    Some(d) => locked_fn(&d),
                }
            }
        }
    })
    .await
    .unwrap_or_else(internal)
}

// --- routing -----------------------------------------------------------------------

pub async fn handle(ctx: Arc<Ctx>, peer: Peer, req: Request<Incoming>) -> std::result::Result<Resp, Infallible> {
    Ok(route(ctx, peer, req).await)
}

async fn route(ctx: Arc<Ctx>, peer: Peer, req: Request<Incoming>) -> Resp {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path().to_string();
    let query = parts.uri.query().map(str::to_string);
    let allowed = match path.as_str() {
        "/v1/pair" | "/v1/hello" | "/v1/txns" => Method::POST,
        "/v1/changes" | "/v1/reference" => Method::GET,
        _ => return error(StatusCode::NOT_FOUND, ErrorCode::BadRequest, "Unknown route."),
    };
    if parts.method != allowed {
        return error(StatusCode::METHOD_NOT_ALLOWED, ErrorCode::BadRequest, "Method not allowed for this route.");
    }
    if allowed == Method::GET {
        return match path.as_str() {
            "/v1/changes" => changes(&ctx, &peer, query.as_deref()).await,
            _ => reference(&ctx, &peer, query.as_deref()).await,
        };
    }
    let body = match read_body(body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    match path.as_str() {
        "/v1/pair" => pair(&ctx, &peer, body).await,
        "/v1/hello" => hello(&ctx, &peer, body).await,
        _ => txns(&ctx, &peer, body).await,
    }
}

// --- POST /v1/pair -----------------------------------------------------------------

async fn pair(ctx: &Arc<Ctx>, peer: &Peer, body: Bytes) -> Resp {
    if let Some(r) = precheck_version(&body) {
        return r;
    }
    if let Some(secs) = ctx.pair_blocked(peer.ip) {
        return error_with(StatusCode::TOO_MANY_REQUESTS, ErrorCode::RateLimited, "Too many failed pairing attempts.", |b| {
            b.retry_after_seconds = Some(secs as i64)
        });
    }
    let ctx2 = ctx.clone();
    let ctx = ctx.clone();
    let ip = peer.ip;
    let peer = peer.clone();
    let out = tokio::task::spawn_blocking(move || {
        let g = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
        let Some(conn) = g.as_ref() else { return (locked(), false) };
        let req: PairRequest = match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => return (bad_request(&format!("Malformed pair request: {e}"), None), true),
        };
        let name_len = req.device_name.trim().chars().count();
        if !(1..=80).contains(&name_len) {
            return (bad_request("deviceName must be 1 to 80 characters.", Some("deviceName")), true);
        }
        let Ok(der) = B64.decode(req.cert_der_base64.trim()) else {
            return (bad_request("certDerBase64 is not valid base64.", Some("certDerBase64")), true);
        };
        let Some(presented) = &peer.cert_der else {
            return (bad_request("Present your client certificate in the TLS handshake.", Some("certDerBase64")), true);
        };
        let pin = sha256_hex(&der);
        if pin != sha256_hex(presented) {
            return (
                bad_request("certDerBase64 does not match the TLS client certificate.", Some("certDerBase64")),
                true,
            );
        }
        let now = now_ms();
        match mobile::pair_device(conn, &req.token, req.device_name.trim(), &req.app_version, req.protocol, &pin, now) {
            Ok(dev) => {
                if let Err(e) = ctx.refresh_devices(conn) {
                    eprintln!("sync: could not rewrite the device allowlist: {e}");
                }
                let resp = PairResponse {
                    protocol: PROTOCOL_VERSION,
                    device_id: dev.id.clone(),
                    desktop_name: ctx.desktop_name.clone(),
                    company: company_ref(conn, &dev.company),
                    min_app_version: MIN_APP_VERSION.to_string(),
                    server_time: now,
                };
                (json(StatusCode::OK, &resp), false)
            }
            Err(PairError::Token(TokenError::Invalid)) => {
                (error(StatusCode::FORBIDDEN, ErrorCode::TokenInvalid, "Pairing token is not valid."), true)
            }
            Err(PairError::Token(TokenError::Expired)) => {
                (error(StatusCode::GONE, ErrorCode::TokenExpired, "Pairing token has expired."), true)
            }
            Err(PairError::Token(TokenError::Used)) => {
                (error(StatusCode::CONFLICT, ErrorCode::TokenUsed, "Pairing token was already used."), true)
            }
            Err(PairError::CertInUse) => (
                bad_request("This certificate is already paired; generate a new one.", Some("certDerBase64")),
                true,
            ),
            Err(PairError::Token(TokenError::Db(e))) | Err(PairError::Db(e)) => (internal(e), false),
        }
    })
    .await;
    match out {
        Ok((resp, failed)) => {
            if failed {
                ctx2.pair_failed(ip);
            }
            resp
        }
        Err(e) => internal(e),
    }
}

// --- POST /v1/hello ----------------------------------------------------------------

async fn hello(ctx: &Arc<Ctx>, peer: &Peer, body: Bytes) -> Resp {
    if let Some(r) = precheck_version(&body) {
        return r;
    }
    let parsed: std::result::Result<HelloRequest, Bad> =
        serde_json::from_slice(&body).map_err(|e| Bad::new(format!("Malformed hello request: {e}"), None));
    let (desktop_name, addr) = (ctx.desktop_name.clone(), peer.ip.to_string());
    let name2 = desktop_name.clone();
    let parse_err = parsed.as_ref().err().cloned();
    authed(
        ctx,
        peer,
        move |conn, dev| {
            let req = match parsed {
                Ok(r) => r,
                Err(b) => return b.resp(),
            };
            let now = now_ms();
            let run = || -> crate::error::Result<HelloResponse> {
                mobile::touch_device(conn, &dev.id, &addr, &req.app_version, &req.rules_version, now)?;
                mobile::update_device_hello(conn, &dev.id, req.device_name.as_deref(), req.sms_body_sync)?;
                Ok(HelloResponse {
                    protocol: PROTOCOL_VERSION,
                    min_app_version: MIN_APP_VERSION.to_string(),
                    device_id: dev.id.clone(),
                    desktop_state: DesktopState::Unlocked,
                    device_status: DeviceStatus::Active,
                    desktop_name: desktop_name.clone(),
                    company: Some(company_ref(conn, &dev.company)),
                    seq: Some(mobile::current_seq(conn)?),
                    server_time: now,
                    txn_sources: accepted_txn_sources(),
                    input_fields: accepted_input_fields(),
                })
            };
            match run() {
                Ok(r) => json(StatusCode::OK, &r),
                Err(e) => internal(e),
            }
        },
        move |dev| {
            if let Some(b) = parse_err {
                return b.resp();
            }
            json(
                StatusCode::OK,
                &HelloResponse {
                    protocol: PROTOCOL_VERSION,
                    min_app_version: MIN_APP_VERSION.to_string(),
                    device_id: dev.device_id.clone(),
                    desktop_state: DesktopState::Locked,
                    device_status: DeviceStatus::Active,
                    desktop_name: name2,
                    company: None,
                    seq: None,
                    server_time: now_ms(),
                    txn_sources: accepted_txn_sources(),
                    input_fields: accepted_input_fields(),
                },
            )
        },
    )
    .await
}

// --- POST /v1/txns -----------------------------------------------------------------

fn validate_txns(body: &[u8]) -> std::result::Result<TxnsRequest, Bad> {
    let req: TxnsRequest =
        serde_json::from_slice(body).map_err(|e| Bad::new(format!("Malformed txns request: {e}"), None))?;
    if req.txns.is_empty() || req.txns.len() > MAX_TXNS_PER_PAGE {
        return Err(Bad::new("txns must hold 1 to 200 elements.", Some("txns")));
    }
    Ok(req)
}

async fn txns(ctx: &Arc<Ctx>, peer: &Peer, body: Bytes) -> Resp {
    let parsed = validate_txns(&body);
    let parsed2 = parsed.as_ref().map(|r| r.txns.len()).map_err(|b| b.clone());
    let ctx2 = ctx.clone();
    authed(
        ctx,
        peer,
        move |conn, dev| {
            let req = match parsed {
                Ok(r) => r,
                Err(b) => {
                    crate::telemetry::capture(crate::telemetry::sync_failed(crate::telemetry::ErrorKind::Protocol));
                    return b.resp();
                }
            };
            match mobile::apply_txn_page(conn, dev, &req.txns, req.accounts.as_deref().unwrap_or(&[]), now_ms()) {
                // Matching of the touched rows ran inside `apply_txn_page`.
                Ok(page) => {
                    for e in crate::telemetry::rows_collected_for_page(&req.txns, &page.acks) {
                        crate::telemetry::capture(e);
                    }
                    json(
                    StatusCode::OK,
                    &TxnsResponse {
                        acks: page.acks,
                        account_acks: Some(page.account_acks),
                        seq: page.seq,
                        server_time: now_ms(),
                    },
                )
                }
                Err(e) => {
                    crate::telemetry::capture(crate::telemetry::sync_failed(crate::telemetry::ErrorKind::of(&e)));
                    internal(e)
                }
            }
        },
        move |dev| {
            let n = match parsed2 {
                Ok(n) => n,
                Err(b) => return b.resp(),
            };
            // Appended while the database mutex is held (see `authed`), so an
            // unlock-time drain can never miss a record.
            let record = match spool::seal_record(&ctx2.spool_public, &dev.device_id, &body) {
                Ok(r) => r,
                Err(e) => return internal(e),
            };
            let sp = Spool::new(ctx2.dir.join(spool::SPOOL_FILE), ctx2.spool_cap);
            match sp.append(&record) {
                Ok(()) => json(
                    StatusCode::ACCEPTED,
                    &SpooledResponse { status: "spooled".into(), spooled_count: n as i64 },
                ),
                Err(SpoolError::Full) => error(
                    StatusCode::INSUFFICIENT_STORAGE,
                    ErrorCode::SpoolFull,
                    "Spool is full while the desktop is locked. Retry later.",
                ),
                Err(SpoolError::Io(e)) => internal(e),
            }
        },
    )
    .await
}

// --- GET /v1/changes, /v1/reference ------------------------------------------------

async fn changes(ctx: &Arc<Ctx>, peer: &Peer, query: Option<&str>) -> Resp {
    let since = parse_since(query);
    authed(
        ctx,
        peer,
        move |conn, dev| {
            let since = match since {
                Ok(s) => s,
                Err(b) => return b.resp(),
            };
            match mobile::changes_since(conn, dev, since, mobile::CHANGES_PAGE) {
                Ok(r) => json(StatusCode::OK, &r),
                Err(e) => internal(e),
            }
        },
        |_| locked(),
    )
    .await
}

async fn reference(ctx: &Arc<Ctx>, peer: &Peer, query: Option<&str>) -> Resp {
    let since = parse_since(query);
    authed(
        ctx,
        peer,
        move |conn, dev| {
            let since = match since {
                Ok(s) => s,
                Err(b) => return b.resp(),
            };
            match mobile::reference_since(conn, dev, since, mobile::REFERENCE_PAGE) {
                Ok(r) => json(StatusCode::OK, &r),
                Err(e) => internal(e),
            }
        },
        |_| locked(),
    )
    .await
}
