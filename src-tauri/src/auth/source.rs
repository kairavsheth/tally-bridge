//! Authenticator secret sources.
//!
//! A `SecretSource` mimics the FIDO2 `hmac-secret` extension contract:
//! given a 32-byte salt, return a stable 32-byte secret that only this
//! authenticator can produce. The vault never stores the secret — only
//! key material wrapped under a KEK derived from it.
//!
//! Implementations:
//! - `fido2::Fido2Source` — real FIDO2 authenticators (passkey / backup
//!   USB key) over CTAP2.
//! - `recovery::RecoveryCodeSource` — printable offline fallback.
//! - `DevSecretSource` (below) — INSECURE device-local secret file for
//!   development without hardware; only enrolled when
//!   `TALLY_BRIDGE_INSECURE_DEV_AUTH=1` (still honored at unlock for
//!   vaults that contain one, e.g. legacy v1 vaults).

use std::io::Write;
use std::path::{Path, PathBuf};

use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::Sha256;

use crate::error::{Error, Result};

pub const KIND_DEV_SECRET: &str = "devSecret";
pub const KIND_FIDO2: &str = "fido2";
pub const KIND_RECOVERY: &str = "recoveryCode";
/// Platform-brokered WebAuthn passkey (Windows Hello, password-manager
/// passkey providers, security keys via the OS dialog).
pub const KIND_WEBAUTHN: &str = "webauthn";
pub const DEV_SECRET_FILE: &str = "device.secret";

pub trait SecretSource {
    fn label(&self) -> &str;
    fn kind(&self) -> &'static str;
    /// FIDO2 credential id to store alongside the wrapped key, if any.
    fn credential_id(&self) -> Option<Vec<u8>> {
        None
    }
    /// True if releasing the secret requires the authenticator PIN.
    fn requires_pin(&self) -> bool {
        false
    }
    /// FIDO2 hmac-secret semantics: HMAC of the salt under a secret that
    /// never leaves the authenticator.
    fn hmac_secret(&self, salt: &[u8; 32]) -> Result<[u8; 32]>;
}

/// INSECURE development authenticator: a random secret kept in a file in
/// the app data dir. It exercises the full wrap/unwrap flow without
/// hardware but provides no user-presence/verification guarantees —
/// hence the warning on every use.
pub struct DevSecretSource {
    path: PathBuf,
}

impl DevSecretSource {
    /// Open the device secret, creating it on first use.
    pub fn ensure(dir: &Path) -> Result<Self> {
        let path = dir.join(DEV_SECRET_FILE);
        if !path.exists() {
            let mut secret = [0u8; 32];
            OsRng.fill_bytes(&mut secret);
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            opts.open(&path)?.write_all(&secret)?;
        }
        Self::open_at(path)
    }

    /// Open an existing device secret; fails if it was never created.
    pub fn open(dir: &Path) -> Result<Self> {
        let path = dir.join(DEV_SECRET_FILE);
        if !path.exists() {
            return Err(Error::Auth("device secret not found".into()));
        }
        Self::open_at(path)
    }

    fn open_at(path: PathBuf) -> Result<Self> {
        eprintln!(
            "WARN: using the INSECURE device-local dev secret as an authenticator (no user presence or verification)"
        );
        Ok(Self { path })
    }
}

impl SecretSource for DevSecretSource {
    fn label(&self) -> &str {
        "This device (insecure dev secret)"
    }

    fn kind(&self) -> &'static str {
        KIND_DEV_SECRET
    }

    fn hmac_secret(&self, salt: &[u8; 32]) -> Result<[u8; 32]> {
        let secret = std::fs::read(&self.path)?;
        if secret.len() != 32 {
            return Err(Error::Auth("corrupt device secret".into()));
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(&secret)
            .map_err(|_| Error::Auth("bad device secret".into()))?;
        mac.update(salt);
        let out = mac.finalize().into_bytes();
        Ok(out.into())
    }
}
