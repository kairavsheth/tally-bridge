//! FIDO2 authenticators over USB HID (CTAP2).
//!
//! Both the primary passkey and the backup key are CTAP2 authenticators
//! used through the `hmac-secret` extension: enrollment creates a
//! non-discoverable credential with hmac-secret enabled, and releasing
//! the secret requests an assertion carrying the vault salt — the
//! authenticator answers `HMAC-SHA-256(CredRandom, salt)`. CredRandom
//! never leaves the authenticator, so physical possession (plus the PIN
//! where one is set) is required on every unlock.
//!
//! PIN policy: if the authenticator has a client PIN set, CTAP makes it
//! mandatory at credential creation, and we record `requires_pin` so
//! assertions use it too — authenticators keep separate CredRandoms for
//! verified and unverified requests, and mixing modes would release a
//! different secret that cannot unwrap the master key.

use ctap_hid_fido2::fidokey::get_info::{InfoOption, InfoParam};
use ctap_hid_fido2::fidokey::{
    AssertionExtension as Gext, CredentialExtension as Mext, GetAssertionArgsBuilder,
    MakeCredentialArgsBuilder,
};
use ctap_hid_fido2::{get_fidokey_devices, FidoKeyHid, FidoKeyHidFactory, LibCfg};
use rand::rngs::OsRng;
use rand::RngCore;

use super::source::{SecretSource, KIND_FIDO2};
use crate::error::{Error, Result};

/// Product names of the connected FIDO2 HID authenticators.
pub fn connected_devices() -> Vec<String> {
    get_fidokey_devices()
        .into_iter()
        .map(|d| {
            let product = d.product_string.trim().to_string();
            if product.is_empty() {
                format!("USB device {:04x}:{:04x}", d.vid, d.pid)
            } else {
                product
            }
        })
        .collect()
}

fn lib_cfg() -> LibCfg {
    let mut cfg = LibCfg::init();
    // The UI shows its own "touch your key" prompt; keep stdout clean.
    cfg.enable_keep_alive_msg = false;
    cfg
}

/// Open the one connected authenticator. Exactly one must be present so
/// the user cannot enroll or unlock with the wrong key by accident.
fn open_sole_device() -> Result<FidoKeyHid> {
    match get_fidokey_devices().len() {
        0 => Err(Error::Auth(
            "no security key found — insert your passkey or backup USB key".into(),
        )),
        1 => FidoKeyHidFactory::create(&lib_cfg())
            .map_err(|e| Error::Auth(format!("could not open the security key: {e}"))),
        _ => Err(Error::Auth(
            "multiple security keys connected — keep only the one you want to use".into(),
        )),
    }
}

pub struct Fido2Source {
    device: FidoKeyHid,
    rp_id: String,
    label: String,
    credential_id: Vec<u8>,
    /// Kept only for the duration of the ceremony, never persisted.
    pin: Option<String>,
    requires_pin: bool,
}

impl Fido2Source {
    /// Create a new hmac-secret credential on the connected authenticator.
    /// `exclude` (already-enrolled credential ids) makes the authenticator
    /// refuse enrollment if it already holds one of them, so the same key
    /// cannot be enrolled twice.
    pub fn enroll(rp_id: &str, label: &str, pin: Option<&str>, exclude: &[Vec<u8>]) -> Result<Self> {
        let device = open_sole_device()?;

        if !device.enable_info_param(&InfoParam::ExtensionsHmacSecret).map_err(ctap_err)? {
            return Err(Error::Auth(
                "this security key does not support the hmac-secret extension and cannot protect the database".into(),
            ));
        }
        let pin_set =
            matches!(device.enable_info_option(&InfoOption::ClientPin).map_err(ctap_err)?, Some(true));
        if pin_set && pin.is_none() {
            return Err(Error::Auth("this security key has a PIN — enter it to continue".into()));
        }

        let mut challenge = [0u8; 32];
        OsRng.fill_bytes(&mut challenge);
        let extensions = [Mext::HmacSecret(Some(true))];
        let mut builder = MakeCredentialArgsBuilder::new(rp_id, &challenge).extensions(&extensions);
        builder = if pin_set { builder.pin(pin.unwrap()) } else { builder.without_pin_and_uv() };
        for credential_id in exclude {
            builder = builder.exclude_authenticator(credential_id);
        }
        let attestation = device.make_credential_with_args(&builder.build()).map_err(ctap_err)?;

        let hmac_enabled =
            attestation.extensions.iter().any(|e| matches!(e, Mext::HmacSecret(Some(true))));
        if !hmac_enabled {
            return Err(Error::Auth(
                "the security key did not enable hmac-secret for the new credential".into(),
            ));
        }

        Ok(Self {
            device,
            rp_id: rp_id.to_string(),
            label: label.to_string(),
            credential_id: attestation.credential_descriptor.id,
            pin: if pin_set { pin.map(str::to_string) } else { None },
            requires_pin: pin_set,
        })
    }

    /// Open the connected authenticator to release the secret for an
    /// already-enrolled credential.
    pub fn open(
        rp_id: &str,
        label: &str,
        credential_id: Vec<u8>,
        requires_pin: bool,
        pin: Option<&str>,
    ) -> Result<Self> {
        if requires_pin && pin.is_none() {
            return Err(Error::Auth("this security key has a PIN — enter it to unlock".into()));
        }
        let device = open_sole_device()?;
        Ok(Self {
            device,
            rp_id: rp_id.to_string(),
            label: label.to_string(),
            credential_id,
            pin: if requires_pin { pin.map(str::to_string) } else { None },
            requires_pin,
        })
    }
}

impl SecretSource for Fido2Source {
    fn label(&self) -> &str {
        &self.label
    }

    fn kind(&self) -> &'static str {
        KIND_FIDO2
    }

    fn credential_id(&self) -> Option<Vec<u8>> {
        Some(self.credential_id.clone())
    }

    fn requires_pin(&self) -> bool {
        self.requires_pin
    }

    fn hmac_secret(&self, salt: &[u8; 32]) -> Result<[u8; 32]> {
        let mut challenge = [0u8; 32];
        OsRng.fill_bytes(&mut challenge);
        let extensions = [Gext::HmacSecret(Some(*salt))];
        let mut builder = GetAssertionArgsBuilder::new(&self.rp_id, &challenge)
            .credential_id(&self.credential_id)
            .extensions(&extensions);
        builder = match self.pin.as_deref() {
            Some(pin) => builder.pin(pin),
            None => builder.without_pin_and_uv(),
        };
        let assertions = self.device.get_assertion_with_args(&builder.build()).map_err(ctap_err)?;

        for assertion in &assertions {
            for ext in &assertion.extensions {
                if let Gext::HmacSecret(Some(secret)) = ext {
                    return Ok(*secret);
                }
            }
        }
        Err(Error::Auth("the security key did not return an hmac-secret".into()))
    }
}

/// Map raw CTAP errors (the crate stringifies the status code and name)
/// to messages the user can act on.
fn ctap_err(e: impl std::fmt::Display) -> Error {
    let msg = e.to_string();
    let friendly = if msg.contains("CTAP2_ERR_PIN_INVALID") {
        "wrong security key PIN"
    } else if msg.contains("CTAP2_ERR_PIN_AUTH_BLOCKED") {
        "too many wrong PIN attempts — unplug the key, reinsert it, and try again"
    } else if msg.contains("CTAP2_ERR_PIN_BLOCKED") {
        "the security key PIN is blocked; the key must be reset before it can be used"
    } else if msg.contains("CTAP2_ERR_PIN_REQUIRED") || msg.contains("CTAP2_ERR_PUAT_REQUIRED") {
        "this security key has a PIN — enter it to continue"
    } else if msg.contains("CTAP2_ERR_NO_CREDENTIALS") {
        "this security key is not enrolled for this database"
    } else if msg.contains("CTAP2_ERR_CREDENTIAL_EXCLUDED") {
        "this security key is already enrolled"
    } else if msg.contains("CTAP2_ERR_OPERATION_DENIED")
        || msg.contains("CTAP2_ERR_USER_ACTION_TIMEOUT")
        || msg.contains("CTAP2_ERR_ACTION_TIMEOUT")
        || msg.contains("CTAP2_ERR_KEEPALIVE_CANCEL")
    {
        "the request was not confirmed on the security key"
    } else {
        return Error::Auth(format!("security key error: {msg}"));
    };
    Error::Auth(friendly.to_string())
}
