//! `sync_identity.json`, beside `vault.json`: everything the daemon needs
//! while the database is locked.
//!
//! * the desktop's self-signed TLS certificate + private key (the key is
//!   DPAPI-wrapped on Windows; elsewhere it is stored in the clear with file
//!   mode 0600 — an accepted cost: the key only pins this desktop to phones on
//!   the LAN, it protects no stored data, and the machine's own file
//!   permissions are the only barrier available without an OS keyring
//!   dependency);
//! * the device allowlist `[{deviceId, certSha256, revoked}]` (the `devices`
//!   table in the encrypted database stays the source of truth; callers of
//!   `pair_device` / `revoke_device` and `unlock_database` rewrite this);
//! * the chosen listening port;
//! * the spool X25519 **public** key (the private key is only in the DB).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::tls;
use crate::db::mobile;
use crate::error::{Error, Result};

pub const IDENTITY_FILE: &str = "sync_identity.json";
pub const DEFAULT_PORT: u16 = 47563;

/// The test build's port (and its fallbacks) — clear of [`DEFAULT_PORT`]'s
/// fallback range, so a test build started first never takes the real app's
/// port and paired phones keep syncing to the real app.
pub const TEST_PORT: u16 = 47583;

/// The port a new identity starts on: [`TEST_PORT`] in the test build.
pub fn default_port() -> u16 {
    if crate::build_channel::is_test() { TEST_PORT } else { DEFAULT_PORT }
}

/// The name shown in the QR code / mDNS: the machine name, with " (test)" in
/// the test build so the two apps never advertise the same instance.
pub fn desktop_name() -> String {
    with_test_suffix(machine_name(), crate::build_channel::is_test())
}

fn with_test_suffix(name: String, test: bool) -> String {
    if test { format!("{name} (test)") } else { name }
}

/// Serialises read-modify-write of the file inside this process.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllowedDevice {
    pub device_id: String,
    pub cert_sha256: String,
    pub revoked: bool,
}

#[derive(Clone)]
pub struct Identity {
    pub desktop_name: String,
    pub port: u16,
    pub cert_der: Vec<u8>,
    pub key_der: Zeroizing<Vec<u8>>,
    pub spool_public: [u8; 32],
    pub devices: Vec<AllowedDevice>,
}

impl Identity {
    pub fn cert_sha256(&self) -> String {
        tls::sha256_hex(&self.cert_der)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileRepr {
    version: u32,
    desktop_name: String,
    port: u16,
    cert_der_base64: String,
    /// `plain` or `dpapi`.
    key_protection: String,
    key_base64: String,
    spool_public_base64: String,
    #[serde(default)]
    devices: Vec<AllowedDevice>,
}

pub fn path(dir: &Path) -> PathBuf {
    dir.join(IDENTITY_FILE)
}

pub fn exists(dir: &Path) -> bool {
    path(dir).exists()
}

fn protect_key(key: &[u8]) -> Result<(&'static str, Vec<u8>)> {
    #[cfg(windows)]
    {
        Ok(("dpapi", crate::auth::dpapi_protect_bytes(key)?))
    }
    #[cfg(not(windows))]
    {
        Ok(("plain", key.to_vec()))
    }
}

fn unprotect_key(kind: &str, blob: Vec<u8>) -> Result<Vec<u8>> {
    match kind {
        "plain" => Ok(blob),
        #[cfg(windows)]
        "dpapi" => crate::auth::dpapi_unprotect_bytes(&blob),
        other => Err(Error::Auth(format!("sync identity: unsupported key protection `{other}`"))),
    }
}

/// Generate a fresh identity (new certificate, no devices).
pub fn generate(desktop_name: &str, port: u16, spool_public: [u8; 32]) -> Result<Identity> {
    let (cert_der, key_der) = tls::generate_self_signed()?;
    Ok(Identity {
        desktop_name: desktop_name.to_string(),
        port,
        cert_der,
        key_der: Zeroizing::new(key_der),
        spool_public,
        devices: vec![],
    })
}

pub fn load(dir: &Path) -> Result<Option<Identity>> {
    let p = path(dir);
    if !p.exists() {
        return Ok(None);
    }
    let raw = std::fs::read(&p)?;
    let f: FileRepr = serde_json::from_slice(&raw)
        .map_err(|e| Error::InvalidInput(format!("{}: {e}", IDENTITY_FILE)))?;
    let dec = |s: &str| B64.decode(s).map_err(|e| Error::InvalidInput(format!("{IDENTITY_FILE}: {e}")));
    let spool_public = <[u8; 32]>::try_from(dec(&f.spool_public_base64)?.as_slice())
        .map_err(|_| Error::InvalidInput(format!("{IDENTITY_FILE}: bad spool key")))?;
    Ok(Some(Identity {
        desktop_name: f.desktop_name,
        port: f.port,
        cert_der: dec(&f.cert_der_base64)?,
        key_der: Zeroizing::new(unprotect_key(&f.key_protection, dec(&f.key_base64)?)?),
        spool_public,
        devices: f.devices,
    }))
}

/// Atomically (write + rename) persist the identity; mode 0600 on Unix.
pub fn save(dir: &Path, id: &Identity) -> Result<()> {
    let _g = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    save_locked(dir, id)
}

fn save_locked(dir: &Path, id: &Identity) -> Result<()> {
    let (kind, key) = protect_key(&id.key_der)?;
    let repr = FileRepr {
        version: 1,
        desktop_name: id.desktop_name.clone(),
        port: id.port,
        cert_der_base64: B64.encode(&id.cert_der),
        key_protection: kind.to_string(),
        key_base64: B64.encode(key),
        spool_public_base64: B64.encode(id.spool_public),
        devices: id.devices.clone(),
    };
    let json = serde_json::to_vec_pretty(&repr).map_err(|e| Error::InvalidInput(e.to_string()))?;
    let tmp = dir.join(format!("{IDENTITY_FILE}.tmp"));
    {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path(dir))?;
    Ok(())
}

/// The allowlist as derived from the `devices` table.
pub fn devices_from_db(conn: &Connection) -> Result<Vec<AllowedDevice>> {
    Ok(mobile::list_devices(conn)?
        .into_iter()
        .map(|d| AllowedDevice {
            device_id: d.id,
            cert_sha256: d.cert_sha256,
            revoked: d.revoked_at.is_some(),
        })
        .collect())
}

/// Rewrite only the allowlist (and optionally the port) of an existing file.
/// A missing file is not an error (the daemon was never enabled).
pub fn update_file(
    dir: &Path,
    devices: Option<Vec<AllowedDevice>>,
    port: Option<u16>,
) -> Result<()> {
    let _g = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut id) = load(dir)? else { return Ok(()) };
    if let Some(d) = devices {
        id.devices = d;
    }
    if let Some(p) = port {
        id.port = p;
    }
    save_locked(dir, &id)
}

/// Best-effort machine name for the QR code / mDNS instance.
pub fn machine_name() -> String {
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "Tally Bridge".to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_build_port_range_and_name_stay_clear_of_the_real_app() {
        let real_last = DEFAULT_PORT + crate::sync::PORT_FALLBACKS;
        assert!(TEST_PORT > real_last, "the test port must be past the real app's fallbacks");
        assert_eq!(with_test_suffix("PC".into(), true), "PC (test)");
        assert_eq!(with_test_suffix("PC".into(), false), "PC");
        // Not initialised (unit tests) = the real app.
        assert_eq!(default_port(), DEFAULT_PORT);
    }

    use super::*;

    fn dev(n: u8, revoked: bool) -> AllowedDevice {
        AllowedDevice { device_id: format!("dev-{n}"), cert_sha256: format!("{n:064x}"), revoked }
    }

    #[test]
    fn missing_file_is_none_and_update_is_a_noop() {
        let d = tempfile::tempdir().unwrap();
        assert!(load(d.path()).unwrap().is_none());
        update_file(d.path(), Some(vec![dev(1, false)]), Some(1234)).unwrap();
        assert!(!exists(d.path()));
    }

    #[test]
    fn write_read_roundtrip_and_updates() {
        let d = tempfile::tempdir().unwrap();
        let mut id = generate("TEST-PC", 47563, [9u8; 32]).unwrap();
        id.devices = vec![dev(1, false)];
        save(d.path(), &id).unwrap();

        let back = load(d.path()).unwrap().unwrap();
        assert_eq!(back.desktop_name, "TEST-PC");
        assert_eq!(back.port, 47563);
        assert_eq!(back.cert_der, id.cert_der);
        assert_eq!(*back.key_der, *id.key_der);
        assert_eq!(back.spool_public, [9u8; 32]);
        assert_eq!(back.devices, vec![dev(1, false)]);
        assert_eq!(back.cert_sha256(), id.cert_sha256());
        assert_eq!(back.cert_sha256().len(), 64);

        // The spool private key is never in this file.
        let raw = std::fs::read_to_string(path(d.path())).unwrap();
        assert!(raw.contains("spoolPublicBase64") && !raw.to_lowercase().contains("spoolkey"));

        update_file(d.path(), Some(vec![dev(1, true), dev(2, false)]), Some(47570)).unwrap();
        let back = load(d.path()).unwrap().unwrap();
        assert_eq!(back.port, 47570);
        assert_eq!(back.devices, vec![dev(1, true), dev(2, false)]);
        assert_eq!(back.cert_der, id.cert_der, "certificate survives an allowlist rewrite");
    }

    #[cfg(unix)]
    #[test]
    fn file_mode_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let id = generate("PC", 1, [0u8; 32]).unwrap();
        save(d.path(), &id).unwrap();
        let mode = std::fs::metadata(path(d.path())).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        update_file(d.path(), Some(vec![]), None).unwrap();
        let mode = std::fs::metadata(path(d.path())).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn devices_come_from_the_database() {
        let conn = crate::db::open_in_memory().unwrap();
        conn.execute("INSERT INTO tally_companies (guid, name) VALUES ('co-1', 'Family')", []).unwrap();
        let now = 1_794_470_400_000;
        let (t, _) = mobile::create_pairing_token(&conn, "co-1", None, 300, now).unwrap();
        let d = mobile::pair_device(&conn, &t, "Phone", "0.1.0", 1, &format!("{:064x}", 5), now).unwrap();
        let list = devices_from_db(&conn).unwrap();
        assert_eq!(list, vec![AllowedDevice { device_id: d.id.clone(), cert_sha256: format!("{:064x}", 5), revoked: false }]);
        mobile::revoke_device(&conn, &d.id, now).unwrap();
        assert!(devices_from_db(&conn).unwrap()[0].revoked);
    }
}
