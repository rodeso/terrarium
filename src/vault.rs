//! Encryption of user data at rest. The server uses it for each account's
//! data; the browser uses the same sealing for its message keys and history
//! (see `e2ee.rs`).
//!
//! Each account has a random 256-bit data key. Notes, calendar events, chat
//! history and calculations are sealed with it (XChaCha20-Poly1305). The
//! data key itself is only stored wrapped (encrypted) by other keys:
//!
//! - the unlock key the browser derives from the password during OPAQUE
//!   login (the server never sees the password);
//! - the recovery key shown once at setup;
//! - one key per remembered device, kept in that browser's cookie.
//!
//! So the database alone can't be read; it takes one of those to unwrap the
//! data key, which then lives in memory only for the session.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand_core::{OsRng, RngCore};
use std::fmt;
use std::sync::Arc;

const NONCE_LEN: usize = 24;
pub const KEY_LEN: usize = 32;

/// A 256-bit secret key, wiped from memory when dropped.
#[derive(Clone)]
pub struct Key(Arc<KeyBytes>);

struct KeyBytes([u8; KEY_LEN]);

impl Drop for KeyBytes {
    fn drop(&mut self) {
        // Volatile writes so the compiler can't skip wiping a dead value.
        for b in self.0.iter_mut() {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

impl Key {
    pub fn random() -> Self {
        let mut bytes = [0u8; KEY_LEN];
        OsRng.fill_bytes(&mut bytes);
        Self(Arc::new(KeyBytes(bytes)))
    }

    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        let array: [u8; KEY_LEN] = bytes.try_into().ok()?;
        Some(Self(Arc::new(KeyBytes(array))))
    }

    pub fn bytes(&self) -> &[u8; KEY_LEN] {
        &self.0.0
    }

    /// Encrypts `plaintext`. `context` (the purpose and owner) is bound to
    /// the result, so a sealed value can't be moved to another place or
    /// another user's rows. Output: nonce ‖ ciphertext ‖ tag.
    pub fn seal(&self, context: &str, plaintext: &[u8]) -> Vec<u8> {
        let mut nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce);
        let cipher = XChaCha20Poly1305::new(self.bytes().into());
        let sealed = cipher
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: plaintext, aad: context.as_bytes() })
            .expect("encrypting in memory can't fail");
        let mut out = Vec::with_capacity(NONCE_LEN + sealed.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        out
    }

    /// Decrypts what [`Key::seal`] produced with the same context. Fails if
    /// the key or context is wrong or the data was altered.
    pub fn open(&self, context: &str, sealed: &[u8]) -> Result<Vec<u8>, VaultError> {
        if sealed.len() < NONCE_LEN {
            return Err(VaultError);
        }
        let (nonce, body) = sealed.split_at(NONCE_LEN);
        XChaCha20Poly1305::new(self.bytes().into())
            .decrypt(XNonce::from_slice(nonce), Payload { msg: body, aad: context.as_bytes() })
            .map_err(|_| VaultError)
    }

    pub fn seal_json<T: serde::Serialize>(&self, context: &str, value: &T) -> Vec<u8> {
        self.seal(context, &serde_json::to_vec(value).expect("plain data always serializes"))
    }

    pub fn open_json<T: serde::de::DeserializeOwned>(&self, context: &str, sealed: &[u8]) -> Result<T, VaultError> {
        serde_json::from_slice(&self.open(context, sealed)?).map_err(|_| VaultError)
    }

    /// Encrypts another key with this one.
    pub fn wrap(&self, context: &str, key: &Key) -> Vec<u8> {
        self.seal(context, key.bytes())
    }

    pub fn unwrap_key(&self, context: &str, wrapped: &[u8]) -> Result<Key, VaultError> {
        let bytes = self.open(context, wrapped)?;
        Key::from_slice(&bytes).ok_or(VaultError)
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(…)")
    }
}

/// Wrong key, wrong context, or damaged data. Deliberately says no more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VaultError;

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("data could not be decrypted")
    }
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

/// URL- and cookie-safe base64 without padding.
pub fn b64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..=chunk.len() {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

pub fn unb64(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        } as u32)
    };
    let bytes = text.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= value(c)? << (18 - 6 * i);
        }
        for i in 0..chunk.len() - 1 {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

// ----------------------------------------------------------------------
// Recovery keys
// ----------------------------------------------------------------------

/// Crockford base32: no I, L, O or U, so it reads back without confusion.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Shows a recovery key as 13 groups of 4 characters, e.g. "7K2D-…".
pub fn recovery_text(key: &Key) -> String {
    let mut chars = Vec::with_capacity(52);
    let (mut acc, mut bits) = (0u32, 0);
    for &b in key.bytes() {
        acc = acc << 8 | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            chars.push(CROCKFORD[(acc >> bits & 31) as usize]);
        }
    }
    if bits > 0 {
        chars.push(CROCKFORD[(acc << (5 - bits) & 31) as usize]);
    }
    chars.chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-")
}

/// Reads a recovery key back, ignoring dashes, spaces and case, and
/// accepting the usual look-alikes (O for 0, I and L for 1).
pub fn parse_recovery(text: &str) -> Option<Key> {
    let mut bytes = Vec::with_capacity(KEY_LEN);
    let (mut acc, mut bits) = (0u32, 0);
    for c in text.chars().filter(|c| !c.is_whitespace() && *c != '-') {
        let c = match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        let v = CROCKFORD.iter().position(|&x| x as char == c)? as u32;
        acc = acc << 5 | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push((acc >> bits) as u8);
        }
        acc &= (1 << bits) - 1;
    }
    Key::from_slice(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_round_trips_and_binds_context() {
        let key = Key::random();
        let sealed = key.seal("notes|1", b"hello");
        assert_eq!(key.open("notes|1", &sealed).unwrap(), b"hello");
        assert!(key.open("notes|2", &sealed).is_err(), "another user's context must not open it");
        assert!(Key::random().open("notes|1", &sealed).is_err());
        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(key.open("notes|1", &tampered).is_err());
    }

    #[test]
    fn wrapped_keys_unwrap() {
        let (outer, inner) = (Key::random(), Key::random());
        let wrapped = outer.wrap("dk", &inner);
        assert_eq!(outer.unwrap_key("dk", &wrapped).unwrap().bytes(), inner.bytes());
    }

    #[test]
    fn recovery_keys_read_back_loosely() {
        let key = Key::random();
        let text = recovery_text(&key);
        assert_eq!(text.len(), 13 * 4 + 12);
        assert_eq!(parse_recovery(&text).unwrap().bytes(), key.bytes());
        let sloppy = text.to_lowercase().replace('-', " ").replace('0', "o").replace('1', "l");
        assert_eq!(parse_recovery(&sloppy).unwrap().bytes(), key.bytes());
        assert!(parse_recovery("not a key").is_none());
        assert!(parse_recovery(&text[..20]).is_none());
    }

    #[test]
    fn base64_round_trips() {
        for len in 0..40 {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(unb64(&b64(&bytes)).unwrap(), bytes);
        }
        assert!(unb64("a").is_none());
        assert!(unb64("a+b/").is_none());
    }
}
