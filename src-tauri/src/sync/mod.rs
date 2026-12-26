//! Mobile sync (LAN protocol with the txnTracker Android app).
//!
//! The daemon: an HTTPS listener (`server`, `tls`) running whenever the app is
//! open, locked or unlocked; `routes` implements `docs/mobile-protocol/
//! PROTOCOL.md`; while locked, pushes are sealed into `spool` and replayed on
//! unlock; `identity` is the `sync_identity.json` the daemon can read without
//! the database key; `mdns` advertises the service. Business logic stays in
//! `db::mobile` and `mobile`; this module is plumbing.
//!
//! Wiring: `lib.rs`'s `.setup` calls [`start_if_enabled`]; the future "Pair new
//! device" command calls [`ensure_identity`] (needs the database unlocked);
//! unlock paths install their connection with [`install_connection`] (rewrites
//! the allowlist, drains the spool); pair/revoke callers call
//! [`SyncHandle::refresh_devices`].

pub mod identity;
pub mod mdns;
pub mod protocol;
pub mod routes;
pub mod server;
pub mod spool;
pub mod tls;

use std::net::TcpListener as StdListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tokio::sync::watch;

use crate::error::{Error, Result};
use identity::Identity;
use routes::Ctx;

/// How many consecutive ports after the preferred one are tried.
pub(crate) const PORT_FALLBACKS: u16 = 10;

type SharedDb = Arc<Mutex<Option<Connection>>>;

struct Running {
    ctx: Arc<Ctx>,
    port: u16,
    cert_sha256: String,
    spool_public: [u8; 32],
    shutdown: watch::Sender<bool>,
    _mdns: Option<mdns::Advertiser>,
}

/// What the pairing UI needs to know about the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityInfo {
    pub desktop_name: String,
    pub port: u16,
    pub cert_sha256: String,
}

/// Owned by `AppState`; dropping it (app exit) stops the listener.
#[derive(Default)]
pub struct SyncHandle {
    inner: Mutex<Option<Running>>,
}

/// Bind `port`, falling back to the next ten (port 0 = any, used by tests).
pub fn bind_with_fallback(host: &str, port: u16) -> Result<StdListener> {
    let last = if port == 0 { 0 } else { port.saturating_add(PORT_FALLBACKS) };
    let mut err = None;
    for p in port..=last {
        match StdListener::bind((host, p)) {
            Ok(l) => return Ok(l),
            Err(e) => err = Some(e),
        }
    }
    Err(Error::Io(err.unwrap_or_else(|| std::io::Error::other("no port"))))
}

/// How long a restart keeps trying the configured port before falling back: the
/// old listener's task releases its socket only once it has seen the shutdown.
const REBIND_GRACE: Duration = Duration::from_secs(2);

/// Bind exactly `port`, retrying until `grace` has passed (the previous
/// listener may still hold it), then fall back like [`bind_with_fallback`].
pub fn bind_preferred(host: &str, port: u16, grace: Duration) -> Result<StdListener> {
    if port != 0 && !grace.is_zero() {
        let deadline = Instant::now() + grace;
        loop {
            match StdListener::bind((host, port)) {
                Ok(l) => return Ok(l),
                Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => break,
            }
        }
    }
    bind_with_fallback(host, port)
}

impl SyncHandle {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_running(&self) -> bool {
        self.lock().is_some()
    }

    pub fn port(&self) -> Option<u16> {
        self.lock().as_ref().map(|r| r.port)
    }

    /// Stop the listener and the mDNS advertisement.
    pub fn stop(&self) {
        if let Some(r) = self.lock().take() {
            let _ = r.shutdown.send(true);
        }
    }

    /// Start the listener for `identity` (no-op if already running with the
    /// same certificate and spool key). Binds synchronously so the port is
    /// known on return; the accept loop runs on Tauri's async runtime. The
    /// chosen port is written back to the identity file when it differs.
    pub fn start(&self, dir: &Path, db: SharedDb, identity: &Identity) -> Result<u16> {
        {
            let g = self.lock();
            if let Some(r) = g.as_ref() {
                if r.cert_sha256 == identity.cert_sha256() && r.spool_public == identity.spool_public {
                    return Ok(r.port);
                }
            }
        }
        // A restart: the old listener may not have released the port yet, so the
        // configured port is retried for a moment before drifting to the next
        // one (which would then be persisted).
        let restarting = self.is_running();
        self.stop();
        let grace = if restarting { REBIND_GRACE } else { Duration::ZERO };
        let std_listener = bind_preferred("0.0.0.0", identity.port, grace)?;
        std_listener.set_nonblocking(true)?;
        let port = std_listener.local_addr()?.port();
        if port != identity.port {
            if let Err(e) = identity::update_file(dir, None, Some(port)) {
                eprintln!("sync: could not store the chosen port: {e}");
            }
        }
        let tls = tls::server_config(&identity.cert_der, &identity.key_der)?;
        let ctx = Arc::new(Ctx::new(
            db,
            dir.to_path_buf(),
            identity.desktop_name.clone(),
            identity.spool_public,
            spool::DEFAULT_CAP,
            identity.devices.clone(),
        ));
        let (tx, rx) = watch::channel(false);
        let serve_ctx = ctx.clone();
        tauri::async_runtime::spawn(async move {
            match tokio::net::TcpListener::from_std(std_listener) {
                Ok(l) => server::serve(l, tls, serve_ctx, rx).await,
                Err(e) => eprintln!("sync: listener failed: {e}"),
            }
        });
        let cert_sha256 = identity.cert_sha256();
        let advert = match mdns::advertise(&identity.desktop_name, port, &cert_sha256) {
            Ok(a) => Some(a),
            Err(e) => {
                eprintln!("sync: mDNS advertisement failed (pairing by QR still works): {e}");
                None
            }
        };
        *self.lock() = Some(Running {
            ctx,
            port,
            cert_sha256,
            spool_public: identity.spool_public,
            shutdown: tx,
            _mdns: advert,
        });
        Ok(port)
    }

    /// Rewrite the allowlist (identity file + running daemon) from the
    /// `devices` table. Call after pairing/revoking a device.
    pub fn refresh_devices(&self, dir: &Path, conn: &Connection) -> Result<()> {
        if let Some(r) = self.lock().as_ref() {
            return r.ctx.refresh_devices(conn);
        }
        identity::update_file(dir, Some(identity::devices_from_db(conn)?), None)
    }
}

/// App launch: start the daemon if `sync_identity.json` exists. Never fails
/// the launch; problems are logged.
pub fn start_if_enabled(handle: &SyncHandle, dir: &Path, db: &SharedDb) {
    match identity::load(dir) {
        Ok(Some(id)) => {
            if let Err(e) = handle.start(dir, db.clone(), &id) {
                eprintln!("sync: could not start the listener: {e}");
            }
        }
        Ok(None) => {}
        Err(e) => eprintln!("sync: unreadable {}: {e}", identity::IDENTITY_FILE),
    }
}

/// Create the sync identity on first use (certificate, spool key pair — the
/// private key goes into the encrypted DB), refresh the allowlist from the DB
/// and make sure the listener is running. Needs the database unlocked; must be
/// called without holding the `db` mutex.
pub fn ensure_identity(handle: &SyncHandle, dir: &Path, db: &SharedDb) -> Result<IdentityInfo> {
    let mut id = {
        let g = db.lock().unwrap_or_else(|e| e.into_inner());
        let conn = g.as_ref().ok_or_else(|| Error::Auth("unlock the database first".into()))?;
        let existing = identity::load(dir)?;
        let secret = spool::load_secret(conn)?;
        let mut id = match (existing, secret) {
            (Some(id), Some(s)) if spool::public_of(&s) == id.spool_public => id,
            (Some(mut id), _) => {
                // The DB's spool key is missing or belongs to another install:
                // new pushes need a key pair the DB holds.
                let (sk, pk) = spool::generate_keypair();
                spool::store_secret(conn, &sk)?;
                id.spool_public = pk;
                id
            }
            (None, s) => {
                let pk = match s {
                    Some(s) => spool::public_of(&s),
                    None => {
                        let (sk, pk) = spool::generate_keypair();
                        spool::store_secret(conn, &sk)?;
                        pk
                    }
                };
                identity::generate(&identity::desktop_name(), identity::default_port(), pk)?
            }
        };
        id.devices = identity::devices_from_db(conn)?;
        identity::save(dir, &id)?;
        id
    };
    let port = handle.start(dir, db.clone(), &id)?;
    id.port = port;
    Ok(IdentityInfo { desktop_name: id.desktop_name.clone(), port, cert_sha256: id.cert_sha256() })
}

/// What happens to a freshly opened connection before it becomes `state.db`:
/// the allowlist is rewritten from the DB and any spooled pushes are replayed.
/// Runs under the `db` mutex (see [`install_connection`]).
fn after_unlock(handle: &SyncHandle, dir: &Path, conn: &Connection) {
    if !identity::exists(dir) {
        return;
    }
    if let Err(e) = handle.refresh_devices(dir, conn) {
        eprintln!("sync: could not refresh the device allowlist: {e}");
    }
    let spool_path: PathBuf = dir.join(spool::SPOOL_FILE);
    if !spool_path.exists() {
        return;
    }
    match spool::load_secret(conn) {
        Ok(Some(secret)) => match spool::drain_spool(conn, &spool_path, &secret) {
            Ok(rep) => eprintln!("sync: spool replayed: {rep:?}"),
            // The file is kept; the next unlock retries.
            Err(e) => eprintln!("sync: spool replay failed (will retry on next unlock): {e}"),
        },
        Ok(None) => eprintln!("sync: spool present but the database has no spool key; leaving it untouched"),
        Err(e) => eprintln!("sync: could not read the spool key: {e}"),
    }
}

/// Publish an opened connection as the unlocked database. The spool drain runs
/// while the `db` mutex is held, and locked-mode appends happen under that same
/// mutex, so no pushed record can land after the drain and be stranded.
pub fn install_connection(db: &SharedDb, handle: &SyncHandle, dir: &Path, conn: Connection) {
    let mut g = db.lock().unwrap_or_else(|e| e.into_inner());
    after_unlock(handle, dir, &conn);
    crate::telemetry::configure(&conn);
    crate::telemetry::capture(crate::telemetry::unlocked());
    *g = Some(conn);
}

#[cfg(test)]
mod tests;
