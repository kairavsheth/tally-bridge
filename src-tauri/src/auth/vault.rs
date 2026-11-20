//! Vault file: the master key wrapped under each enrolled authenticator.
//! Everything in here is safe to store in the clear — without an
//! authenticator secret the wrapped keys are useless.
//!
//! Format history:
//! - v1: `{ version, keys: [{ label, kind, salt, nonce, wrappedKey }] }`
//! - v2: adds `rpId` at the top level and `id` / `role` / `credentialId` /
//!   `requiresPin` / `createdAt` per key. v1 vaults load transparently
//!   (the new fields default) and are upgraded on the next save.

use std::path::Path;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

pub const CURRENT_VERSION: u32 = 2;

/// FIDO2 relying-party id under which all credentials are created. Stored
/// in the vault so it can change for new vaults without breaking old ones.
pub const DEFAULT_RP_ID: &str = "tally-bridge.local";

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Vault {
    pub version: u32,
    #[serde(default = "default_rp_id")]
    pub rp_id: String,
    pub keys: Vec<EnrolledKey>,
}

fn default_rp_id() -> String {
    DEFAULT_RP_ID.to_string()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeyRole {
    #[default]
    Primary,
    Backup,
    Recovery,
}

impl KeyRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            KeyRole::Primary => "primary",
            KeyRole::Backup => "backup",
            KeyRole::Recovery => "recovery",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrolledKey {
    /// Stable handle for management commands; generated at enrollment.
    #[serde(default)]
    pub id: String,
    pub label: String,
    /// Authenticator backend: `fido2`, `recoveryCode`, or `devSecret`.
    pub kind: String,
    #[serde(default)]
    pub role: KeyRole,
    /// FIDO2 credential id (base64); present for `fido2` keys.
    #[serde(default)]
    pub credential_id: Option<String>,
    /// FIDO2: the credential was created with the client PIN, so every
    /// assertion needs it too — the authenticator keeps separate
    /// CredRandoms for verified/unverified requests and would otherwise
    /// release a different secret.
    #[serde(default)]
    pub requires_pin: bool,
    #[serde(default)]
    pub created_at: Option<String>,
    pub salt: String,
    pub nonce: String,
    pub wrapped_key: String,
}

impl Vault {
    pub fn load(path: &Path) -> Result<Self> {
        Self::from_json(&std::fs::read_to_string(path)?)
    }

    /// Parse a vault from its JSON text (the file, or a backup's copy).
    pub fn from_json(raw: &str) -> Result<Self> {
        let mut v: Vault =
            serde_json::from_str(raw).map_err(|e| Error::Auth(format!("corrupt vault: {e}")))?;
        if v.version > CURRENT_VERSION {
            return Err(Error::Auth(format!(
                "vault version {} was written by a newer app version",
                v.version
            )));
        }
        // v1 keys predate ids: synthesize stable ones so management
        // commands can address them.
        for (i, k) in v.keys.iter_mut().enumerate() {
            if k.id.is_empty() {
                k.id = format!("legacy-{i}");
            }
        }
        v.version = CURRENT_VERSION;
        Ok(v)
    }

    /// Atomic save: write a temp file in the same directory, then rename,
    /// so a crash can never leave a truncated vault (= locked-out user).
    pub fn save(&self, path: &Path) -> Result<()> {
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| Error::Auth(format!("could not serialize vault: {e}")))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, raw)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

pub fn b64(data: &[u8]) -> String {
    B64.encode(data)
}

pub fn unb64(data: &str) -> Result<Vec<u8>> {
    B64.decode(data).map_err(|e| Error::Auth(format!("corrupt vault: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_vault_loads_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.json");
        std::fs::write(
            &path,
            r#"{"version":1,"keys":[{"label":"This device (placeholder)","kind":"devSecret","salt":"AA==","nonce":"AA==","wrappedKey":"AA=="}]}"#,
        )
        .unwrap();
        let v = Vault::load(&path).unwrap();
        assert_eq!(v.version, CURRENT_VERSION);
        assert_eq!(v.rp_id, DEFAULT_RP_ID);
        assert_eq!(v.keys[0].id, "legacy-0");
        assert_eq!(v.keys[0].role, KeyRole::Primary);
        assert!(v.keys[0].credential_id.is_none());
        assert!(!v.keys[0].requires_pin);
    }

    #[test]
    fn newer_vault_version_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.json");
        std::fs::write(&path, r#"{"version":99,"keys":[]}"#).unwrap();
        assert!(Vault::load(&path).is_err());
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.json");
        let v = Vault {
            version: CURRENT_VERSION,
            rp_id: DEFAULT_RP_ID.to_string(),
            keys: vec![EnrolledKey {
                id: "abc".into(),
                label: "Primary passkey".into(),
                kind: "fido2".into(),
                role: KeyRole::Primary,
                credential_id: Some(b64(b"cred")),
                requires_pin: true,
                created_at: Some("2026-01-01T00:00:00Z".into()),
                salt: b64(&[1; 32]),
                nonce: b64(&[2; 24]),
                wrapped_key: b64(&[3; 48]),
            }],
        };
        v.save(&path).unwrap();
        let loaded = Vault::load(&path).unwrap();
        assert_eq!(loaded.keys.len(), 1);
        assert_eq!(loaded.keys[0].id, "abc");
        assert_eq!(loaded.keys[0].role, KeyRole::Primary);
        assert_eq!(unb64(loaded.keys[0].credential_id.as_ref().unwrap()).unwrap(), b"cred");
        assert!(loaded.keys[0].requires_pin);
        assert!(!path.with_extension("json.tmp").exists(), "temp file must be renamed away");
    }
}
