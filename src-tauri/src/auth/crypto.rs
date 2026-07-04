//! Pure key-derivation and key-wrapping primitives.

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use sha2::Sha256;

use crate::error::{Error, Result};

const KEK_INFO: &[u8] = b"tally-bridge kek v1";

/// Derive the key-encryption key from an authenticator secret.
pub fn derive_kek(secret: &[u8; 32], salt: &[u8; 32]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(Some(salt), secret);
    let mut kek = [0u8; 32];
    hk.expand(KEK_INFO, &mut kek).expect("32 bytes is a valid HKDF output length");
    kek
}

/// Encrypt the master key under a KEK (authenticated).
pub fn wrap_key(kek: &[u8; 32], nonce: &[u8; 24], master: &[u8; 32]) -> Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new(kek.into());
    cipher
        .encrypt(XNonce::from_slice(nonce), master.as_slice())
        .map_err(|_| Error::Auth("key wrapping failed".into()))
}

/// Decrypt the master key; fails if the KEK (i.e. the authenticator
/// secret) is wrong or the vault is corrupt.
pub fn unwrap_key(kek: &[u8; 32], nonce: &[u8; 24], wrapped: &[u8]) -> Result<[u8; 32]> {
    let cipher = XChaCha20Poly1305::new(kek.into());
    let plain = cipher
        .decrypt(XNonce::from_slice(nonce), wrapped)
        .map_err(|_| Error::Auth("could not unwrap the database key (wrong authenticator secret or corrupt vault)".into()))?;
    plain
        .try_into()
        .map_err(|_| Error::Auth("corrupt vault: unexpected key length".into()))
}
