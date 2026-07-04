//! Windows passkeys via the native WebAuthn API (`webauthn.dll`).
//!
//! Goes through the standard Windows passkey dialog, which brokers every
//! authenticator the OS knows about: Windows Hello (face/fingerprint/PIN),
//! third-party passkey providers (1Password, Bitwarden, …), phones via
//! hybrid transport, and USB security keys (no admin rights needed, unlike
//! raw HID). The hmac-secret/PRF extension supplies the same
//! salt-in/secret-out contract as the CTAP2 backend, so it slots into the
//! vault as another `SecretSource`.
//!
//! Mechanism (mirrors Chromium/Edge, the reference implementation):
//! - At creation, enable hmac-secret via the CTAP `hmac-secret`
//!   WEBAUTHN_EXTENSION (value BOOL TRUE) — not `bEnablePrf`, which does
//!   not by itself prepare the credential for the salt-values assertion
//!   path and leaves the assertion failing generically.
//! - At assertion, supply per-credential 32-byte salts via
//!   `pHmacSecretSaltValues` and set
//!   `WEBAUTHN_AUTHENTICATOR_HMAC_SECRET_VALUES_FLAG`; without the flag the
//!   salts are ignored. We pass our raw vault salt (the flag selects the
//!   raw-salt mode, no WebAuthn PRF prefix-hash). This salt-handling mode
//!   must never change: a different mode derives a different secret and
//!   would brick existing vaults.
//!
//! Requires WebAuthn API version 6+ (Windows 11) for hmac-secret salts at
//! assertion time; `available()` gates on that.

#![cfg(windows)]

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Networking::WindowsWebServices::*;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use super::source::{SecretSource, KIND_WEBAUTHN};
use crate::error::{Error, Result};

const APP_NAME: &str = "Tally Bridge";
const ORIGIN: &str = "https://tally-bridge.local";
const TIMEOUT_MS: u32 = 120_000;

/// True when the OS can broker passkeys with assertion-time hmac-secret
/// salts (WebAuthn API v6+, Windows 11).
pub fn available() -> bool {
    unsafe { WebAuthNGetApiVersionNumber() >= WEBAUTHN_API_VERSION_6 }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn hwnd_or_foreground(parent: Option<isize>) -> HWND {
    match parent {
        Some(h) if h != 0 => HWND(h as *mut core::ffi::c_void),
        _ => unsafe { GetForegroundWindow() },
    }
}

/// `{"type":…,"challenge":…}` payload; Windows hashes it into the
/// signature. The challenge is fresh randomness — we never verify
/// signatures (possession is proven by releasing the right secret), but a
/// stale challenge would be sloppy.
fn client_data(ty: &str) -> Vec<u8> {
    let mut challenge = [0u8; 32];
    OsRng.fill_bytes(&mut challenge);
    format!(
        r#"{{"type":"{ty}","challenge":"{}","origin":"{ORIGIN}","crossOrigin":false}}"#,
        URL_SAFE_NO_PAD.encode(challenge)
    )
    .into_bytes()
}

pub struct WindowsPasskeySource {
    parent: Option<isize>,
    rp_id: String,
    label: String,
    credential_id: Vec<u8>,
}

impl WindowsPasskeySource {
    /// Create a passkey through the Windows dialog. The user picks where
    /// it lives (Windows Hello, a password manager, a security key, …).
    pub fn enroll(
        rp_id: &str,
        label: &str,
        exclude: &[Vec<u8>],
        parent: Option<isize>,
    ) -> Result<Self> {
        if !available() {
            return Err(Error::Auth(
                "this Windows version cannot release passkey secrets (WebAuthn API v6+ / Windows 11 required) — use a USB security key instead".into(),
            ));
        }

        let rp_id_w = wide(rp_id);
        let app_name_w = wide(APP_NAME);
        let label_w = wide(label);
        // Random user id: passkey providers replace credentials that share
        // (rpId, user.id), and the backup must not overwrite the primary.
        let mut user_id = [0u8; 16];
        OsRng.fill_bytes(&mut user_id);

        let rp = WEBAUTHN_RP_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_RP_ENTITY_INFORMATION_CURRENT_VERSION,
            pwszId: PCWSTR(rp_id_w.as_ptr()),
            pwszName: PCWSTR(app_name_w.as_ptr()),
            pwszIcon: PCWSTR::null(),
        };
        let user = WEBAUTHN_USER_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_USER_ENTITY_INFORMATION_CURRENT_VERSION,
            cbId: user_id.len() as u32,
            pbId: user_id.as_mut_ptr(),
            pwszName: PCWSTR(label_w.as_ptr()),
            pwszIcon: PCWSTR::null(),
            pwszDisplayName: PCWSTR(label_w.as_ptr()),
        };
        // ES256 + RS256: Windows Hello historically only does RS256.
        let mut cose_params = [
            WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
                dwVersion: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
                pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
                lAlg: WEBAUTHN_COSE_ALGORITHM_ECDSA_P256_WITH_SHA256,
            },
            WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
                dwVersion: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
                pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
                lAlg: WEBAUTHN_COSE_ALGORITHM_RSASSA_PKCS1_V1_5_WITH_SHA256,
            },
        ];
        let cose = WEBAUTHN_COSE_CREDENTIAL_PARAMETERS {
            cCredentialParameters: cose_params.len() as u32,
            pCredentialParameters: cose_params.as_mut_ptr(),
        };

        let mut cd_bytes = client_data("webauthn.create");
        let cd = WEBAUTHN_CLIENT_DATA {
            dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cbClientDataJSON: cd_bytes.len() as u32,
            pbClientDataJSON: cd_bytes.as_mut_ptr(),
            pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        };

        // Enable hmac-secret on the credential via the CTAP extension
        // (value BOOL TRUE). This is the mechanism Chromium/Edge use, and
        // it is what makes the per-credential salt assertion below work on
        // every authenticator — security keys, Windows Hello, and
        // password-manager passkey providers. (bEnablePrf is a newer,
        // separate convenience that does NOT by itself prepare the
        // credential for the salt-values + flag assertion path, so the
        // assertion failed generically when we tried it.)
        let mut hmac_secret_true: BOOL = BOOL(1);
        let mut extension = WEBAUTHN_EXTENSION {
            pwszExtensionIdentifier: WEBAUTHN_EXTENSIONS_IDENTIFIER_HMAC_SECRET,
            cbExtension: std::mem::size_of::<BOOL>() as u32,
            pvExtension: &mut hmac_secret_true as *mut BOOL as *mut core::ffi::c_void,
        };

        // Keep the exclude buffers alive until after the call.
        let mut exclude_ids: Vec<Vec<u8>> = exclude.to_vec();
        let mut exclude_creds: Vec<WEBAUTHN_CREDENTIAL_EX> = exclude_ids
            .iter_mut()
            .map(|id| WEBAUTHN_CREDENTIAL_EX {
                dwVersion: WEBAUTHN_CREDENTIAL_EX_CURRENT_VERSION,
                cbId: id.len() as u32,
                pbId: id.as_mut_ptr(),
                pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
                dwTransports: 0,
            })
            .collect();
        let mut exclude_ptrs: Vec<*mut WEBAUTHN_CREDENTIAL_EX> =
            exclude_creds.iter_mut().map(|c| c as *mut _).collect();
        let mut exclude_list = WEBAUTHN_CREDENTIAL_LIST {
            cCredentials: exclude_ptrs.len() as u32,
            ppCredentials: exclude_ptrs.as_mut_ptr(),
        };

        let mut options = WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS::default();
        options.dwVersion = WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_CURRENT_VERSION;
        options.dwTimeoutMilliseconds = TIMEOUT_MS;
        options.Extensions =
            WEBAUTHN_EXTENSIONS { cExtensions: 1, pExtensions: &mut extension };
        options.dwAuthenticatorAttachment = WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY;
        options.bRequireResidentKey = BOOL(0);
        // Discoverable where the provider allows it, but plain security
        // keys without credential storage still work.
        options.bPreferResidentKey = BOOL(1);
        options.dwUserVerificationRequirement = WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED;
        options.dwAttestationConveyancePreference = WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_NONE;
        if !exclude_ptrs.is_empty() {
            options.pExcludeCredentialList = &mut exclude_list;
        }

        let attestation_ptr = unsafe {
            WebAuthNAuthenticatorMakeCredential(
                hwnd_or_foreground(parent),
                &rp,
                &user,
                &cose,
                &cd,
                Some(&options),
            )
        }
        .map_err(webauthn_err)?;

        let credential_id = unsafe {
            let att = &*attestation_ptr;
            let id = std::slice::from_raw_parts(att.pbCredentialId, att.cbCredentialId as usize)
                .to_vec();
            WebAuthNFreeCredentialAttestation(Some(attestation_ptr));
            id
        };

        Ok(Self {
            parent,
            rp_id: rp_id.to_string(),
            label: label.to_string(),
            credential_id,
        })
    }

}

impl SecretSource for WindowsPasskeySource {
    fn label(&self) -> &str {
        &self.label
    }

    fn kind(&self) -> &'static str {
        KIND_WEBAUTHN
    }

    fn credential_id(&self) -> Option<Vec<u8>> {
        Some(self.credential_id.clone())
    }

    fn hmac_secret(&self, salt: &[u8; 32]) -> Result<[u8; 32]> {
        let creds = [(self.credential_id.clone(), *salt)];
        let (_, secret) = assert_any(&self.rp_id, &creds, self.parent)?;
        Ok(secret)
    }
}

/// One Windows dialog over many enrolled credentials, each with its own
/// salt: the user authenticates with whichever passkey they have, and we
/// learn which credential answered plus its hmac-secret output. This is
/// how unlock avoids prompting once per enrolled key.
pub fn assert_any(
    rp_id: &str,
    creds: &[(Vec<u8>, [u8; 32])],
    parent: Option<isize>,
) -> Result<(Vec<u8>, [u8; 32])> {
    if !available() {
        return Err(Error::Auth(
            "this Windows version cannot release passkey secrets (WebAuthn API v6+ / Windows 11 required)".into(),
        ));
    }
    if creds.is_empty() {
        return Err(Error::Auth("no Windows passkeys enrolled".into()));
    }

    let rp_id_w = wide(rp_id);
    let mut cd_bytes = client_data("webauthn.get");
    let cd = WEBAUTHN_CLIENT_DATA {
        dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
        cbClientDataJSON: cd_bytes.len() as u32,
        pbClientDataJSON: cd_bytes.as_mut_ptr(),
        pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
    };

    // Allow list + per-credential salts; all buffers outlive the call.
    let mut cred_ids: Vec<Vec<u8>> = creds.iter().map(|(id, _)| id.clone()).collect();
    let mut salts: Vec<[u8; 32]> = creds.iter().map(|(_, s)| *s).collect();

    let mut allow_creds: Vec<WEBAUTHN_CREDENTIAL_EX> = cred_ids
        .iter_mut()
        .map(|id| WEBAUTHN_CREDENTIAL_EX {
            dwVersion: WEBAUTHN_CREDENTIAL_EX_CURRENT_VERSION,
            cbId: id.len() as u32,
            pbId: id.as_mut_ptr(),
            pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
            dwTransports: 0,
        })
        .collect();
    let mut allow_ptrs: Vec<*mut WEBAUTHN_CREDENTIAL_EX> =
        allow_creds.iter_mut().map(|c| c as *mut _).collect();
    let mut allow_list = WEBAUTHN_CREDENTIAL_LIST {
        cCredentials: allow_ptrs.len() as u32,
        ppCredentials: allow_ptrs.as_mut_ptr(),
    };

    let mut salt_structs: Vec<WEBAUTHN_HMAC_SECRET_SALT> = salts
        .iter_mut()
        .map(|s| WEBAUTHN_HMAC_SECRET_SALT {
            cbFirst: s.len() as u32,
            pbFirst: s.as_mut_ptr(),
            cbSecond: 0,
            pbSecond: std::ptr::null_mut(),
        })
        .collect();
    let mut cred_salts: Vec<WEBAUTHN_CRED_WITH_HMAC_SECRET_SALT> = cred_ids
        .iter_mut()
        .zip(salt_structs.iter_mut())
        .map(|(id, salt)| WEBAUTHN_CRED_WITH_HMAC_SECRET_SALT {
            cbCredID: id.len() as u32,
            pbCredID: id.as_mut_ptr(),
            pHmacSecretSalt: salt,
        })
        .collect();
    let mut salt_values = WEBAUTHN_HMAC_SECRET_SALT_VALUES {
        pGlobalHmacSalt: std::ptr::null_mut(),
        cCredWithHmacSecretSaltList: cred_salts.len() as u32,
        pCredWithHmacSecretSaltList: cred_salts.as_mut_ptr(),
    };

    let mut options = WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS::default();
    options.dwVersion = WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_CURRENT_VERSION;
    options.dwTimeoutMilliseconds = TIMEOUT_MS;
    options.dwAuthenticatorAttachment = WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY;
    options.dwUserVerificationRequirement = WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED;
    options.pAllowCredentialList = &mut allow_list;
    options.pHmacSecretSaltValues = &mut salt_values;
    // Mandatory when supplying salts via pHmacSecretSaltValues: it tells
    // webauthn.dll the buffers are real hmac-secret salts to evaluate.
    // Without it the salt values are ignored and the assertion fails with a
    // generic "something went wrong", so the credential never releases a
    // secret. We feed our own 32-byte vault salt directly (no WebAuthn PRF
    // prefix-hash) — deterministic either way. This mode must stay fixed:
    // changing it would derive different secrets and break existing vaults.
    options.dwFlags = WEBAUTHN_AUTHENTICATOR_HMAC_SECRET_VALUES_FLAG;

    let assertion_ptr = unsafe {
        WebAuthNAuthenticatorGetAssertion(
            hwnd_or_foreground(parent),
            PCWSTR(rp_id_w.as_ptr()),
            &cd,
            Some(&options),
        )
    }
    .map_err(webauthn_err)?;

    unsafe {
        let assertion = &*assertion_ptr;
        let used = std::slice::from_raw_parts(
            assertion.Credential.pbId,
            assertion.Credential.cbId as usize,
        )
        .to_vec();
        let secret = if assertion.pHmacSecret.is_null() {
            None
        } else {
            let hmac = &*assertion.pHmacSecret;
            if hmac.cbFirst == 32 {
                let mut out = [0u8; 32];
                out.copy_from_slice(std::slice::from_raw_parts(hmac.pbFirst, 32));
                Some(out)
            } else {
                None
            }
        };
        WebAuthNFreeAssertion(assertion_ptr);
        match secret {
            Some(secret) => Ok((used, secret)),
            None => Err(Error::Auth(
                "this passkey can't release an encryption secret (its provider doesn't support the WebAuthn PRF/hmac-secret extension). Choose a different passkey provider or a USB security key.".into(),
            )),
        }
    }
}

fn webauthn_err(e: windows::core::Error) -> Error {
    let name = unsafe {
        WebAuthNGetErrorName(e.code())
            .to_string()
            .unwrap_or_default()
    };
    let friendly = match name.as_str() {
        "NotAllowedError" => "the passkey request was cancelled or timed out",
        "InvalidStateError" => "this authenticator is already enrolled",
        "ConstraintError" => "the authenticator could not satisfy the request (user verification required)",
        "NotSupportedError" => "no available authenticator supports this request",
        _ => return Error::Auth(format!("Windows passkey error: {name} ({e})")),
    };
    Error::Auth(friendly.to_string())
}
