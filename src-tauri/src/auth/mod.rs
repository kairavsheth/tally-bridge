//! Authentication and database-key management.
//!
//! The SQLCipher master key never touches disk in the clear. It is wrapped
//! (XChaCha20-Poly1305) under one or more *key-encryption keys*, each
//! derived (HKDF-SHA256) from a secret released by an enrolled
//! authenticator. The wrapped copies live in `vault.json` in the app data
//! dir; unlocking means asking an authenticator for its secret, deriving
//! the KEK, and unwrapping the master key in memory.
//!
//! Authenticator backends (each implements `SecretSource`):
//! - `webauthn` — Windows passkey dialog (`webauthn.dll`): Windows Hello,
//!   password-manager passkey providers, phones, and security keys, all
//!   via hmac-secret/PRF. Preferred on Windows 11.
//! - `fido2` — FIDO2 over CTAP2/USB-HID with the `hmac-secret` extension.
//!   Used for the primary passkey and the backup USB security key on
//!   platforms without a passkey broker.
//! - `recoveryCode` — printable 160-bit code generated at setup, shown
//!   once, accepted as a last-resort unlock.
//! - `devSecret` — INSECURE device-local secret file for development
//!   without hardware. Only enrolled when `TALLY_BRIDGE_INSECURE_DEV_AUTH=1`;
//!   still honored at unlock if a vault contains one (legacy v1 vaults),
//!   with a warning on every use.

mod crypto;
mod fido2;
mod recovery;
mod source;
mod vault;
#[cfg(windows)]
mod windows_dpapi;
#[cfg(windows)]
mod windows_passkey;

use std::path::Path;

use rand::rngs::OsRng;
use rand::RngCore;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use source::SecretSource;
pub use source::{DEV_SECRET_FILE, KIND_DEV_SECRET, KIND_FIDO2, KIND_RECOVERY, KIND_WEBAUTHN};
#[cfg(windows)]
pub use windows_dpapi::KIND as KIND_DPAPI;
/// DPAPI wrapping of arbitrary bytes (the sync daemon's TLS key).
#[cfg(windows)]
pub use windows_dpapi::{protect_bytes as dpapi_protect_bytes, unprotect_bytes as dpapi_unprotect_bytes};
pub use vault::{EnrolledKey, KeyRole};

pub const VAULT_FILE: &str = "vault.json";
pub const DEV_AUTH_ENV: &str = "TALLY_BRIDGE_INSECURE_DEV_AUTH";

/// Development escape hatch: allow setting up a vault without FIDO2
/// hardware. Never enabled implicitly.
pub fn dev_mode() -> bool {
    std::env::var(DEV_AUTH_ENV).is_ok_and(|v| v == "1")
}

/// True if a vault exists in the data dir (i.e. setup has happened).
pub fn is_initialized(dir: &Path) -> bool {
    dir.join(VAULT_FILE).exists()
}

/// Enrolled keys for display; empty before setup.
pub fn list_keys(dir: &Path) -> Result<Vec<EnrolledKey>> {
    let path = dir.join(VAULT_FILE);
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(vault::Vault::load(&path)?.keys)
}

/// Product names of the connected FIDO2 authenticators.
pub fn connected_fido_devices() -> Vec<String> {
    fido2::connected_devices()
}

/// True when the OS brokers passkeys itself (Windows passkey dialog:
/// Windows Hello, password managers, security keys). When true, setup and
/// unlock go through the system dialog instead of raw USB CTAP2.
pub fn platform_passkeys_available() -> bool {
    #[cfg(windows)]
    {
        windows_passkey::available()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub struct SetupOutcome {
    pub master: Zeroizing<[u8; 32]>,
    /// Returned exactly once for the user to write down.
    pub recovery_code: String,
}

/// First-run setup: generate a master key, enroll a passkey (the OS
/// passkey dialog where available, otherwise the connected FIDO2 key over
/// USB) plus a generated recovery code, and persist the wrapped copies.
/// Returns the master key so the caller can create the database, and the
/// recovery code for one-time display. `parent` is the native window
/// handle the OS passkey dialog attaches to.
pub fn initialize(
    dir: &Path,
    label: &str,
    pin: Option<&str>,
    parent: Option<isize>,
) -> Result<SetupOutcome> {
    if dev_mode() {
        let dev = source::DevSecretSource::ensure(dir)?;
        return initialize_with_primary(dir, &dev);
    }
    // On Windows, use DPAPI (tied to the Windows user account) as the primary.
    // The Windows passkey path is available as a backup via enroll_backup.
    #[cfg(windows)]
    {
        let _ = (label, pin, parent);
        let dpapi = windows_dpapi::DpapiSource::enroll()?;
        return initialize_with_primary(dir, &dpapi);
    }
    #[cfg(not(windows))]
    {
        let _ = parent;
        let passkey = fido2::Fido2Source::enroll(vault::DEFAULT_RP_ID, label, pin, &[])?;
        initialize_with_primary(dir, &passkey)
    }
}

fn initialize_with_primary(dir: &Path, primary: &dyn SecretSource) -> Result<SetupOutcome> {
    if is_initialized(dir) {
        return Err(Error::Auth("already initialized".into()));
    }
    let mut master = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *master);

    let recovery_code = recovery::generate_code();
    let recovery_src = recovery::RecoveryCodeSource::new(&recovery_code)?;

    let v = vault::Vault {
        version: vault::CURRENT_VERSION,
        rp_id: vault::DEFAULT_RP_ID.to_string(),
        keys: vec![
            enroll_key(primary, &master, KeyRole::Primary)?,
            enroll_key(&recovery_src, &master, KeyRole::Recovery)?,
        ],
    };
    v.save(&dir.join(VAULT_FILE))?;
    Ok(SetupOutcome { master, recovery_code })
}

/// Test helper: set up a vault protected by the dev secret (no hardware).
#[cfg(test)]
pub fn test_initialize_dev(dir: &Path) -> SetupOutcome {
    let dev = source::DevSecretSource::ensure(dir).unwrap();
    initialize_with_primary(dir, &dev).unwrap()
}

#[derive(Debug, Default)]
pub struct UnlockOptions {
    /// Security key PIN, required for keys enrolled with one.
    pub pin: Option<String>,
    /// When set, unlock via the recovery code instead of a security key.
    pub recovery_code: Option<String>,
}

/// Unlock: release a secret from an enrolled authenticator and return the
/// unwrapped master key.
pub fn unlock(
    dir: &Path,
    opts: &UnlockOptions,
    parent: Option<isize>,
) -> Result<Zeroizing<[u8; 32]>> {
    let v = vault::Vault::load(&dir.join(VAULT_FILE))?;

    if let Some(code) = opts.recovery_code.as_deref() {
        return unlock_with_recovery(&v, code);
    }

    let mut last_err = Error::Auth("no usable enrolled key found".into());

    // devSecret keys (dev mode / legacy v1 vaults) need no user interaction.
    for key in v.keys.iter().filter(|k| k.kind == KIND_DEV_SECRET) {
        match source::DevSecretSource::open(dir).and_then(|src| try_unwrap(&src, key)) {
            Ok(master) => return Ok(master),
            Err(e) => last_err = e,
        }
    }

    // DPAPI keys: decrypt the device secret stored in the vault's credentialId.
    #[cfg(windows)]
    for key in v.keys.iter().filter(|k| k.kind == windows_dpapi::KIND) {
        if let Some(blob_b64) = &key.credential_id {
            match vault::unb64(blob_b64)
                .map(windows_dpapi::DpapiSource::from_blob)
                .and_then(|src| try_unwrap(&src, key))
            {
                Ok(master) => return Ok(master),
                Err(e) => last_err = e,
            }
        }
    }

    // Windows passkeys: one system dialog covering every enrolled
    // credential (each with its own salt); whichever passkey the user
    // authenticates with releases its secret.
    #[cfg(windows)]
    {
        let webauthn_keys: Vec<&EnrolledKey> = v
            .keys
            .iter()
            .filter(|k| k.kind == KIND_WEBAUTHN && k.credential_id.is_some())
            .collect();
        if !webauthn_keys.is_empty() {
            let mut creds = Vec::with_capacity(webauthn_keys.len());
            for key in &webauthn_keys {
                let id = vault::unb64(key.credential_id.as_deref().unwrap())?;
                let salt: [u8; 32] = vault::unb64(&key.salt)?
                    .try_into()
                    .map_err(|_| Error::Auth("corrupt vault: bad salt length".into()))?;
                creds.push((id, salt));
            }
            match windows_passkey::assert_any(&v.rp_id, &creds, parent) {
                Ok((used, secret)) => {
                    let used_b64 = vault::b64(&used);
                    let key = webauthn_keys
                        .iter()
                        .find(|k| k.credential_id.as_deref() == Some(used_b64.as_str()));
                    match key {
                        Some(key) => match unwrap_with_secret(&secret, key) {
                            Ok(master) => return Ok(master),
                            Err(e) => last_err = e,
                        },
                        None => {
                            last_err = Error::Auth(
                                "the passkey that answered is not enrolled in this vault".into(),
                            )
                        }
                    }
                }
                Err(e) => last_err = e,
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = parent;
        if v.keys.iter().any(|k| k.kind == KIND_WEBAUTHN) {
            last_err = Error::Auth(
                "this vault is protected by Windows passkeys — unlock on Windows or use the recovery code".into(),
            );
        }
    }

    // FIDO2 keys, primary first so the common case needs one touch.
    let mut fido_keys: Vec<&EnrolledKey> = v
        .keys
        .iter()
        .filter(|k| k.kind == KIND_FIDO2 && k.credential_id.is_some())
        .collect();
    fido_keys.sort_by_key(|k| k.role != KeyRole::Primary);

    let mut pin_needed = false;
    if !fido_keys.is_empty() {
        if fido2::connected_devices().is_empty() {
            return Err(Error::Auth(
                "no security key found — insert your passkey or backup USB key".into(),
            ));
        }
        for key in fido_keys {
            if key.requires_pin && opts.pin.is_none() {
                pin_needed = true;
                continue;
            }
            let credential_id = vault::unb64(key.credential_id.as_deref().unwrap())?;
            let attempt = fido2::Fido2Source::open(
                &v.rp_id,
                &key.label,
                credential_id,
                key.requires_pin,
                opts.pin.as_deref(),
            )
            .and_then(|src| try_unwrap(&src, key));
            match attempt {
                Ok(master) => return Ok(master),
                Err(e) => last_err = e,
            }
        }
    }

    if pin_needed {
        return Err(Error::Auth("this security key has a PIN — enter it to unlock".into()));
    }
    Err(last_err)
}

/// Enroll a backup authenticator (OS passkey dialog where available,
/// otherwise the connected FIDO2 key over USB). Requires the unwrapped
/// master key (i.e. an unlocked session) to wrap a new copy.
pub fn enroll_backup(
    dir: &Path,
    master: &[u8; 32],
    label: &str,
    pin: Option<&str>,
    parent: Option<isize>,
) -> Result<()> {
    let path = dir.join(VAULT_FILE);
    let mut v = vault::Vault::load(&path)?;
    let exclude: Vec<Vec<u8>> = v
        .keys
        .iter()
        .filter_map(|k| k.credential_id.as_deref())
        .map(vault::unb64)
        .collect::<Result<_>>()?;
    #[cfg(windows)]
    if windows_passkey::available() {
        let src = windows_passkey::WindowsPasskeySource::enroll(&v.rp_id, label, &exclude, parent)?;
        v.keys.push(enroll_key(&src, master, KeyRole::Backup)?);
        return v.save(&path);
    }
    #[cfg(not(windows))]
    let _ = parent;
    let src = fido2::Fido2Source::enroll(&v.rp_id, label, pin, &exclude)?;
    v.keys.push(enroll_key(&src, master, KeyRole::Backup)?);
    v.save(&path)
}

#[cfg(test)]
fn enroll_backup_with_source(dir: &Path, master: &[u8; 32], src: &dyn SecretSource) -> Result<()> {
    let path = dir.join(VAULT_FILE);
    let mut v = vault::Vault::load(&path)?;
    v.keys.push(enroll_key(src, master, KeyRole::Backup)?);
    v.save(&path)
}

/// Remove an enrolled key. The recovery code and the last remaining
/// authenticator key cannot be removed — there must always be a device
/// path and the recovery fallback into the vault.
pub fn remove_key(dir: &Path, id: &str) -> Result<()> {
    let path = dir.join(VAULT_FILE);
    let mut v = vault::Vault::load(&path)?;
    let target = v
        .keys
        .iter()
        .find(|k| k.id == id)
        .ok_or_else(|| Error::Auth("no enrolled key with that id".into()))?;
    if target.kind == KIND_RECOVERY {
        return Err(Error::Auth("the recovery code cannot be removed".into()));
    }
    let remaining = v.keys.iter().filter(|k| k.id != id && k.kind != KIND_RECOVERY).count();
    if remaining == 0 {
        return Err(Error::Auth(
            "cannot remove the last security key — enroll another one first".into(),
        ));
    }
    v.keys.retain(|k| k.id != id);
    v.save(&path)
}

/// Check a recovery code against a vault given as JSON text (e.g. the vault
/// inside a backup file) and return the unwrapped master key. Nothing is
/// written: this is how a restore proves the code before touching any file.
pub fn master_from_vault_json(vault_json: &str, recovery_code: &str) -> Result<Zeroizing<[u8; 32]>> {
    let v = vault::Vault::from_json(vault_json)?;
    unlock_with_recovery(&v, recovery_code)
}

fn unlock_with_recovery(v: &vault::Vault, code: &str) -> Result<Zeroizing<[u8; 32]>> {
    let src = recovery::RecoveryCodeSource::new(code)?;
    let mut last_err = Error::Auth("no recovery code is enrolled in this vault".into());
    for key in v.keys.iter().filter(|k| k.kind == KIND_RECOVERY) {
        match try_unwrap(&src, key) {
            Ok(master) => return Ok(master),
            Err(_) => last_err = Error::Auth("wrong recovery code".into()),
        }
    }
    Err(last_err)
}

/// Write `vault_json` as this data dir's vault (validated first; atomic).
pub fn install_vault_json(dir: &Path, vault_json: &str) -> Result<()> {
    vault::Vault::from_json(vault_json)?.save(&dir.join(VAULT_FILE))
}

/// The vault file as text, for a backup.
pub fn vault_json(dir: &Path) -> Result<String> {
    Ok(std::fs::read_to_string(dir.join(VAULT_FILE))?)
}

/// After a recovery-code unlock or a restore, make sure *this* machine can
/// unlock the vault again without the recovery code.
///
/// The Windows primary (DPAPI) — and the dev secret — are bound to one
/// machine / Windows account: a vault restored onto a new PC, or opened
/// from a new Windows profile, carries device keys that can never release
/// their secret here. Those dead keys are replaced by a fresh one for this
/// device. Portable authenticators (FIDO2 keys, passkeys) are left alone.
/// Returns true when the vault changed.
pub fn rebind_local_device(dir: &Path, master: &[u8; 32]) -> Result<bool> {
    let path = dir.join(VAULT_FILE);
    let mut v = vault::Vault::load(&path)?;
    let mut changed = false;

    if dev_mode() || v.keys.iter().any(|k| k.kind == KIND_DEV_SECRET) {
        let works = v.keys.iter().filter(|k| k.kind == KIND_DEV_SECRET).any(|k| {
            source::DevSecretSource::open(dir).and_then(|src| try_unwrap(&src, k)).is_ok()
        });
        if !works && dev_mode() {
            let role = local_role(&v, KIND_DEV_SECRET);
            v.keys.retain(|k| k.kind != KIND_DEV_SECRET);
            let dev = source::DevSecretSource::ensure(dir)?;
            v.keys.push(enroll_key(&dev, master, role)?);
            changed = true;
        }
    }

    #[cfg(windows)]
    {
        let dpapi: Vec<&EnrolledKey> = v.keys.iter().filter(|k| k.kind == windows_dpapi::KIND).collect();
        let works = dpapi.iter().any(|k| {
            k.credential_id
                .as_deref()
                .map(|b| {
                    vault::unb64(b)
                        .map(windows_dpapi::DpapiSource::from_blob)
                        .and_then(|src| try_unwrap(&src, k))
                        .is_ok()
                })
                .unwrap_or(false)
        });
        // Only Windows vaults made by `initialize` carry a DPAPI primary; a
        // vault protected by passkeys alone stays that way.
        if !dpapi.is_empty() && !works {
            let role = local_role(&v, windows_dpapi::KIND);
            v.keys.retain(|k| k.kind != windows_dpapi::KIND);
            let src = windows_dpapi::DpapiSource::enroll()?;
            v.keys.push(enroll_key(&src, master, role)?);
            changed = true;
        }
    }

    if changed {
        v.save(&path)?;
    }
    Ok(changed)
}

/// The role a replaced device key had (primary unless it was a backup).
fn local_role(v: &vault::Vault, kind: &str) -> KeyRole {
    if v.keys.iter().any(|k| k.kind == kind && k.role == KeyRole::Primary) {
        KeyRole::Primary
    } else if v.keys.iter().any(|k| k.kind == kind) {
        KeyRole::Backup
    } else {
        KeyRole::Primary
    }
}

fn enroll_key(
    src: &dyn SecretSource,
    master: &[u8; 32],
    role: KeyRole,
) -> Result<vault::EnrolledKey> {
    let mut salt = [0u8; 32];
    OsRng.fill_bytes(&mut salt);
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut nonce);
    let mut id = [0u8; 8];
    OsRng.fill_bytes(&mut id);

    let secret = src.hmac_secret(&salt)?;
    let kek = crypto::derive_kek(&secret, &salt);
    let wrapped = crypto::wrap_key(&kek, &nonce, master)?;

    Ok(vault::EnrolledKey {
        id: id.iter().map(|b| format!("{b:02x}")).collect(),
        label: src.label().to_string(),
        kind: src.kind().to_string(),
        role,
        credential_id: src.credential_id().map(|c| vault::b64(&c)),
        requires_pin: src.requires_pin(),
        created_at: Some(chrono::Utc::now().to_rfc3339()),
        salt: vault::b64(&salt),
        nonce: vault::b64(&nonce),
        wrapped_key: vault::b64(&wrapped),
    })
}

fn try_unwrap(src: &dyn SecretSource, key: &vault::EnrolledKey) -> Result<Zeroizing<[u8; 32]>> {
    let salt: [u8; 32] = vault::unb64(&key.salt)?
        .try_into()
        .map_err(|_| Error::Auth("corrupt vault: bad salt length".into()))?;
    let secret = src.hmac_secret(&salt)?;
    unwrap_with_secret(&secret, key)
}

/// Unwrap a key's wrapped master copy from an already-released
/// authenticator secret (the Windows unlock path gets the secret out of
/// band, from one dialog spanning several credentials).
fn unwrap_with_secret(
    secret: &[u8; 32],
    key: &vault::EnrolledKey,
) -> Result<Zeroizing<[u8; 32]>> {
    let salt: [u8; 32] = vault::unb64(&key.salt)?
        .try_into()
        .map_err(|_| Error::Auth("corrupt vault: bad salt length".into()))?;
    let nonce: [u8; 24] = vault::unb64(&key.nonce)?
        .try_into()
        .map_err(|_| Error::Auth("corrupt vault: bad nonce length".into()))?;
    let wrapped = vault::unb64(&key.wrapped_key)?;

    let kek = crypto::derive_kek(secret, &salt);
    Ok(Zeroizing::new(crypto::unwrap_key(&kek, &nonce, &wrapped)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hardware-free stand-ins for the FIDO2 sources.
    struct MockSource {
        seed: u8,
        credential_id: Option<Vec<u8>>,
        requires_pin: bool,
    }

    impl MockSource {
        fn new(seed: u8) -> Self {
            Self { seed, credential_id: Some(vec![seed; 16]), requires_pin: false }
        }
    }

    impl SecretSource for MockSource {
        fn label(&self) -> &str {
            "mock key"
        }
        fn kind(&self) -> &'static str {
            KIND_FIDO2
        }
        fn credential_id(&self) -> Option<Vec<u8>> {
            self.credential_id.clone()
        }
        fn requires_pin(&self) -> bool {
            self.requires_pin
        }
        fn hmac_secret(&self, salt: &[u8; 32]) -> Result<[u8; 32]> {
            let mut out = [self.seed; 32];
            for (o, s) in out.iter_mut().zip(salt) {
                *o ^= s;
            }
            Ok(out)
        }
    }

    fn init_with_dev_secret(dir: &Path) -> SetupOutcome {
        let dev = source::DevSecretSource::ensure(dir).unwrap();
        initialize_with_primary(dir, &dev).unwrap()
    }

    /// Exercises the real `initialize()` path (DPAPI on Windows, FIDO2 on others).
    /// On Windows this calls the real DPAPI without any dialog — it just works.
    #[cfg(windows)]
    #[test]
    fn windows_dpapi_initialize_then_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = initialize(dir.path(), "test key", None, None).unwrap();
        assert!(is_initialized(dir.path()));
        let master2 = unlock(dir.path(), &UnlockOptions::default(), None).unwrap();
        assert_eq!(*outcome.master, *master2);
    }

    #[test]
    fn initialize_then_unlock_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = init_with_dev_secret(dir.path());
        assert!(is_initialized(dir.path()));
        let again = unlock(dir.path(), &UnlockOptions::default(), None).unwrap();
        assert_eq!(*outcome.master, *again);
    }

    #[test]
    fn initialize_twice_fails() {
        let dir = tempfile::tempdir().unwrap();
        init_with_dev_secret(dir.path());
        let dev = source::DevSecretSource::ensure(dir.path()).unwrap();
        assert!(initialize_with_primary(dir.path(), &dev).is_err());
    }

    #[test]
    fn recovery_code_unlocks_even_with_messy_formatting() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = init_with_dev_secret(dir.path());
        // Break the primary so only the recovery path can succeed.
        std::fs::write(dir.path().join(source::DEV_SECRET_FILE), [7u8; 32]).unwrap();

        let messy = outcome.recovery_code.to_lowercase().replace('-', " ");
        let opts = UnlockOptions { pin: None, recovery_code: Some(messy) };
        let master = unlock(dir.path(), &opts, None).unwrap();
        assert_eq!(*outcome.master, *master);
    }

    #[test]
    fn wrong_recovery_code_fails() {
        let dir = tempfile::tempdir().unwrap();
        init_with_dev_secret(dir.path());
        let opts = UnlockOptions {
            pin: None,
            recovery_code: Some("ABCD-EFGH-IJKL-MNOP-QRST-UVWX-YZ23-4567".into()),
        };
        assert!(unlock(dir.path(), &opts, None).is_err());
    }

    #[test]
    fn unlock_fails_with_wrong_device_secret() {
        let dir = tempfile::tempdir().unwrap();
        init_with_dev_secret(dir.path());
        std::fs::write(dir.path().join(source::DEV_SECRET_FILE), [7u8; 32]).unwrap();
        assert!(unlock(dir.path(), &UnlockOptions::default(), None).is_err());
    }

    #[test]
    fn unlock_without_setup_fails() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_initialized(dir.path()));
        assert!(unlock(dir.path(), &UnlockOptions::default(), None).is_err());
    }

    #[test]
    fn backup_key_unlocks_after_enrollment() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = init_with_dev_secret(dir.path());
        enroll_backup_with_source(dir.path(), &outcome.master, &MockSource::new(42)).unwrap();

        let keys = list_keys(dir.path()).unwrap();
        let backup = keys.iter().find(|k| k.role == KeyRole::Backup).unwrap();
        assert_eq!(backup.kind, KIND_FIDO2);
        assert!(backup.credential_id.is_some());

        // The wrapped copy under the backup source must release the same master.
        let master = try_unwrap(&MockSource::new(42), backup).unwrap();
        assert_eq!(*outcome.master, *master);
    }

    #[test]
    fn remove_key_policies() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = init_with_dev_secret(dir.path());
        let keys = list_keys(dir.path()).unwrap();
        let primary_id = keys.iter().find(|k| k.role == KeyRole::Primary).unwrap().id.clone();
        let recovery_id = keys.iter().find(|k| k.role == KeyRole::Recovery).unwrap().id.clone();

        assert!(remove_key(dir.path(), &recovery_id).is_err(), "recovery code is permanent");
        assert!(remove_key(dir.path(), &primary_id).is_err(), "last device key must stay");
        assert!(remove_key(dir.path(), "nonexistent").is_err());

        enroll_backup_with_source(dir.path(), &outcome.master, &MockSource::new(42)).unwrap();
        remove_key(dir.path(), &primary_id).unwrap();

        let keys = list_keys(dir.path()).unwrap();
        assert_eq!(keys.len(), 2);
        assert!(keys.iter().all(|k| k.id != primary_id));
    }

    #[test]
    fn legacy_v1_vault_still_unlocks() {
        let dir = tempfile::tempdir().unwrap();

        // Recreate exactly what the v1 code persisted: a devSecret entry.
        let dev = source::DevSecretSource::ensure(dir.path()).unwrap();
        let master = [5u8; 32];
        let mut salt = [0u8; 32];
        OsRng.fill_bytes(&mut salt);
        let nonce = [3u8; 24];
        let secret = dev.hmac_secret(&salt).unwrap();
        let kek = crypto::derive_kek(&secret, &salt);
        let wrapped = crypto::wrap_key(&kek, &nonce, &master).unwrap();
        let v1 = serde_json::json!({
            "version": 1,
            "keys": [{
                "label": "This device (placeholder)",
                "kind": "devSecret",
                "salt": vault::b64(&salt),
                "nonce": vault::b64(&nonce),
                "wrappedKey": vault::b64(&wrapped),
            }],
        });
        std::fs::write(dir.path().join(VAULT_FILE), v1.to_string()).unwrap();

        let unlocked = unlock(dir.path(), &UnlockOptions::default(), None).unwrap();
        assert_eq!(master, *unlocked);
    }
}
