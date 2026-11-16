//! Windows Data Protection API (DPAPI) secret source.
//!
//! Generates a random 32-byte device secret at enrollment, encrypts it with
//! `CryptProtectData` (user-scoped: decryptable only by the same Windows user
//! account), and stores the ciphertext blob inline in the vault as
//! `credentialId`. At unlock `CryptUnprotectData` reproduces the device
//! secret; `hmac_secret` then computes HMAC-SHA256(device_secret, salt).
//!
//! Security model: the vault key is tied to the Windows user account, the
//! same trust anchor as Windows Hello. Anyone who can log in as this user on
//! this machine can decrypt. No extra hardware required; works with Windows
//! PIN, biometrics, or password login.

#![cfg(windows)]

use std::ptr::null_mut;

use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::Sha256;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};

use super::source::SecretSource;
use crate::error::{Error, Result};

pub const KIND: &str = "windowsDpapi";

pub struct DpapiSource {
    /// DPAPI-encrypted device secret stored as `credentialId` in the vault.
    encrypted_blob: Vec<u8>,
}

impl DpapiSource {
    /// Generate a new 32-byte device secret and DPAPI-encrypt it.
    pub fn enroll() -> Result<Self> {
        let mut secret = [0u8; 32];
        OsRng.fill_bytes(&mut secret);
        let encrypted_blob = dpapi_protect(&secret)?;
        secret.iter_mut().for_each(|b| *b = 0);
        Ok(Self { encrypted_blob })
    }

    /// Reconstruct from the blob stored as `credentialId` in the vault.
    pub fn from_blob(blob: Vec<u8>) -> Self {
        Self { encrypted_blob: blob }
    }
}

impl SecretSource for DpapiSource {
    fn label(&self) -> &str {
        "This device (Windows account)"
    }

    fn kind(&self) -> &'static str {
        KIND
    }

    fn credential_id(&self) -> Option<Vec<u8>> {
        Some(self.encrypted_blob.clone())
    }

    fn hmac_secret(&self, salt: &[u8; 32]) -> Result<[u8; 32]> {
        let secret = dpapi_unprotect(&self.encrypted_blob)?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&secret)
            .map_err(|_| Error::Auth("DPAPI: unexpected device secret size".into()))?;
        mac.update(salt);
        Ok(mac.finalize().into_bytes().into())
    }
}

fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut input = CRYPT_INTEGER_BLOB {
        cbData: plaintext.len() as u32,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    // Safety: pointers are valid; Windows allocates output.pbData and we free it with LocalFree.
    unsafe {
        CryptProtectData(
            &mut input,
            windows::core::PCWSTR::null(),
            None,  // no extra entropy
            None,  // pvReserved must be NULL
            None,  // no UI prompt
            0,     // flags: 0 = current user scope
            &mut output,
        )
        .map_err(|e| Error::Auth(format!("Windows DPAPI encrypt failed: {e}")))?;
    }
    let blob = unsafe {
        let s = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
        s
    };
    Ok(blob)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::source::SecretSource;

    #[test]
    fn dpapi_enroll_and_hmac_secret_roundtrip() {
        let src = DpapiSource::enroll().expect("DPAPI enroll failed");
        let blob = src.credential_id().unwrap();
        assert!(!blob.is_empty());

        let salt = [0xABu8; 32];
        let secret1 = src.hmac_secret(&salt).expect("hmac_secret failed");

        // Reconstructing from the stored blob must give the same secret.
        let src2 = DpapiSource::from_blob(blob);
        let secret2 = src2.hmac_secret(&salt).expect("hmac_secret from blob failed");
        assert_eq!(secret1, secret2, "DPAPI roundtrip: same blob must yield same secret");

        // Different salts must yield different secrets.
        let salt2 = [0x11u8; 32];
        let secret3 = src.hmac_secret(&salt2).expect("hmac_secret salt2 failed");
        assert_ne!(secret1, secret3, "different salts must produce different secrets");
    }
}

/// DPAPI-protect arbitrary bytes (user scope). Also used by `sync::identity`
/// to wrap the desktop's TLS private key.
pub fn protect_bytes(plaintext: &[u8]) -> Result<Vec<u8>> {
    dpapi_protect(plaintext)
}

/// Inverse of [`protect_bytes`].
pub fn unprotect_bytes(ciphertext: &[u8]) -> Result<Vec<u8>> {
    dpapi_unprotect_vec(ciphertext)
}

fn dpapi_unprotect(ciphertext: &[u8]) -> Result<[u8; 32]> {
    let v = dpapi_unprotect_vec(ciphertext)?;
    if v.len() != 32 {
        return Err(Error::Auth(format!("DPAPI: decrypted {} bytes, expected 32", v.len())));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&v);
    Ok(out)
}

fn dpapi_unprotect_vec(ciphertext: &[u8]) -> Result<Vec<u8>> {
    let mut input = CRYPT_INTEGER_BLOB {
        cbData: ciphertext.len() as u32,
        pbData: ciphertext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    unsafe {
        CryptUnprotectData(
            &mut input,
            None,  // don't retrieve the description string
            None,  // no extra entropy
            None,  // pvReserved must be NULL
            None,  // no UI prompt
            0,
            &mut output,
        )
        .map_err(|_| Error::Auth(
            "Windows DPAPI decryption failed — are you logged in as the same Windows user account?".into(),
        ))?;
    }
    let out = unsafe {
        let v = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
        v
    };
    Ok(out)
}
