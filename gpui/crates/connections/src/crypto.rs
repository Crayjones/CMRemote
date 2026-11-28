//! Port of `app/ConnectionCrypto.cpp`: mRemoteNG's native value codec.
//!
//! A value is `base64(salt16 ‖ nonce16 ‖ ciphertext ‖ tag16)`: AES-256-GCM with a
//! 16-byte nonce and the salt as associated data, keyed by PBKDF2-HMAC-SHA1 over
//! the master's Latin-1 bytes. An empty value is an empty secret.

use aes_gcm::aead::consts::U16;
use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::aes::Aes256;
use aes_gcm::AesGcm;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use zeroize::Zeroizing;

pub const MIN_ITERATIONS: u32 = 1000;
pub const MAX_ITERATIONS: u32 = 1_000_000;
pub const NEW_ITERATIONS: u32 = 10_000;
pub const MAX_PAYLOAD: usize = 16 * 1024 * 1024;

/// Plaintext secrets are wiped when dropped (Qt: `Secret`).
pub type Secret = Zeroizing<Vec<u8>>;

const SALT: usize = 16;
const NONCE: usize = 16;
const TAG: usize = 16;
const OVERHEAD: usize = SALT + NONCE + TAG;

type Cipher = AesGcm<Aes256, U16>;

pub fn valid_iterations(iterations: u32) -> bool {
    (MIN_ITERATIONS..=MAX_ITERATIONS).contains(&iterations)
}

/// `encodeMaster`: UTF-8 for U+0000–U+00FF to Latin-1, 1–4096 characters.
pub fn encode_master(utf8: &[u8]) -> Option<Secret> {
    if utf8.is_empty() || utf8.len() > 8192 {
        return None;
    }
    let mut result = Zeroizing::new(Vec::with_capacity(utf8.len()));
    let mut i = 0;
    while i < utf8.len() {
        let ch = utf8[i];
        if ch > 0x7f {
            if (ch != 0xc2 && ch != 0xc3) || i + 1 == utf8.len() {
                return None;
            }
            let next = utf8[i + 1];
            if !(0x80..=0xbf).contains(&next) {
                return None;
            }
            result.push(((ch & 3) << 6) | (next & 0x3f));
            i += 2;
        } else {
            result.push(ch);
            i += 1;
        }
        if result.len() > 4096 {
            return None;
        }
    }
    Some(result)
}

/// `validNewMaster`: an encodable master other than the default, without NUL,
/// and not only whitespace.
pub fn valid_new_master(utf8: &[u8]) -> bool {
    let Some(encoded) = encode_master(utf8) else { return false };
    if utf8 == b"mR3m" || encoded.contains(&0) {
        return false;
    }
    // QChar(latin1).isSpace(): ASCII whitespace, U+0085 and U+00A0.
    encoded.iter().any(|&c| !matches!(c, 0x09..=0x0d | 0x20 | 0x85 | 0xa0))
}

/// `validUtf8`: strict UTF-8 (no overlongs, surrogates or code points past U+10FFFF).
pub fn valid_utf8(value: &[u8]) -> bool {
    std::str::from_utf8(value).is_ok()
}

/// `envelope()`: the decoded bytes of a canonical value within `limit`.
fn envelope(value: &str, limit: usize) -> Option<Vec<u8>> {
    if limit > MAX_PAYLOAD {
        return None;
    }
    if value.is_empty() {
        return Some(Vec::new());
    }
    let max_encoded = (limit + OVERHEAD).div_ceil(3) * 4;
    // Convert.FromBase64String accepts ASCII whitespace. Bound it before copying.
    if value.len() > max_encoded + 4096 {
        return None;
    }
    let mut compact = String::with_capacity(value.len().min(max_encoded));
    for ch in value.chars() {
        if matches!(ch, ' ' | '\t' | '\r' | '\n') {
            continue;
        }
        if compact.len() == max_encoded {
            return None;
        }
        compact.push(ch);
    }
    if compact.is_empty() {
        return None;
    }
    let decoded = STANDARD.decode(compact.as_bytes()).ok()?;
    if decoded.len() < OVERHEAD || decoded.len() > limit + OVERHEAD || STANDARD.encode(&decoded) != compact {
        return None;
    }
    Some(decoded)
}

pub fn valid_envelope(value: &str, limit: usize) -> bool {
    envelope(value, limit).is_some()
}

/// The raw envelope bytes of a valid value (ConnectionMetadata hashes them).
pub fn envelope_bytes(value: &str, limit: usize) -> Option<Vec<u8>> {
    envelope(value, limit)
}

fn derive_key(master: &[u8], salt: &[u8], iterations: u32) -> Option<Secret> {
    if !valid_iterations(iterations) || salt.len() != SALT {
        return None;
    }
    let pass = encode_master(master)?;
    let mut key = Zeroizing::new(vec![0u8; 32]);
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(&pass, salt, iterations, &mut key);
    Some(key)
}

fn encrypt_with_entropy(master: &[u8], iterations: u32, plain: &[u8], salt: &[u8; SALT], nonce: &[u8; NONCE], limit: usize) -> Option<String> {
    if limit > MAX_PAYLOAD || plain.len() > limit {
        return None;
    }
    let key = derive_key(master, salt, iterations)?;
    if plain.is_empty() {
        return Some(String::new());
    }
    let cipher = Cipher::new_from_slice(&key).ok()?;
    let mut raw = Zeroizing::new(Vec::with_capacity(OVERHEAD + plain.len()));
    raw.extend_from_slice(salt);
    raw.extend_from_slice(nonce);
    raw.extend_from_slice(plain);
    let tag = cipher.encrypt_inout_detached(nonce.into(), salt, (&mut raw[SALT + NONCE..]).into()).ok()?;
    raw.extend_from_slice(&tag);
    Some(STANDARD.encode(&*raw))
}

/// `encrypt`: a fresh random salt and nonce per value.
pub fn encrypt(master: &[u8], iterations: u32, plain: &[u8], limit: usize) -> Option<String> {
    if limit > MAX_PAYLOAD || plain.len() > limit || !valid_iterations(iterations) || encode_master(master).is_none() {
        return None;
    }
    if plain.is_empty() {
        return Some(String::new());
    }
    let mut salt = [0u8; SALT];
    let mut nonce = [0u8; NONCE];
    getrandom::fill(&mut salt).ok()?;
    getrandom::fill(&mut nonce).ok()?;
    encrypt_with_entropy(master, iterations, plain, &salt, &nonce, limit)
}

/// `decrypt`: `None` for a malformed value or a wrong master.
pub fn decrypt(master: &[u8], iterations: u32, value: &str, limit: usize) -> Option<Secret> {
    if !valid_iterations(iterations) || encode_master(master).is_none() {
        return None;
    }
    let raw = envelope(value, limit)?;
    if raw.is_empty() {
        return Some(Zeroizing::new(Vec::new()));
    }
    let (salt, rest) = raw.split_at(SALT);
    let (nonce, rest) = rest.split_at(NONCE);
    let (body, tag) = rest.split_at(rest.len() - TAG);
    let key = derive_key(master, salt, iterations)?;
    let cipher = Cipher::new_from_slice(&key).ok()?;
    let mut plain = Zeroizing::new(body.to_vec());
    let nonce: [u8; NONCE] = nonce.try_into().ok()?;
    let tag: [u8; TAG] = tag.try_into().ok()?;
    cipher.decrypt_inout_detached((&nonce).into(), salt, plain.as_mut_slice().into(), (&tag).into()).ok()?;
    Some(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parity fixture's `Protected` value, written by the Qt app with the default master.
    const PROTECTED: &str = "MqDgHtQYWriT4/35wdbVFpYupt9HZECBDDl9G4T6XDkyKQVHNk+SVGGpRS9//KrjCsZL411N7y4wwjB8no93e3Tp";

    #[test]
    fn decrypts_values_written_by_qt() {
        assert_eq!(decrypt(b"mR3m", 10_000, PROTECTED, 4096).unwrap().as_slice(), b"ThisIsNotProtected");
        assert!(decrypt(b"wrong", 10_000, PROTECTED, 4096).is_none());
        assert!(decrypt(b"mR3m", 10_001, PROTECTED, 4096).is_none());
    }

    #[test]
    fn round_trips_and_rejects_noncanonical_envelopes() {
        let value = encrypt(b"m\xc3\xa4ster", 1000, b"secret", 4096).unwrap();
        assert_eq!(decrypt(b"m\xc3\xa4ster", 1000, &value, 4096).unwrap().as_slice(), b"secret");
        assert_eq!(decrypt(b"mR3m", 1000, "", 4096).unwrap().len(), 0);
        let spaced = format!(" {}\n{} ", &value[..8], &value[8..]);
        assert!(valid_envelope(&spaced, 4096));
        assert!(!valid_envelope(&value[..value.len() - 1], 4096));
        assert!(!valid_envelope(&value, 1));
        assert!(!valid_envelope("   ", 4096));
        // Same plaintext, fresh salt and nonce.
        assert_ne!(value, encrypt(b"m\xc3\xa4ster", 1000, b"secret", 4096).unwrap());
    }

    #[test]
    fn master_encoding_matches_qt() {
        assert_eq!(encode_master(b"\xc3\xbf").unwrap().as_slice(), &[0xff]);
        assert!(encode_master("€".as_bytes()).is_none());
        assert!(encode_master(b"").is_none());
        assert!(encode_master(&[b'a'; 4097]).is_none());
        assert!(!valid_new_master(b"mR3m"));
        assert!(!valid_new_master(b" \t"));
        assert!(valid_new_master(b"new master"));
        assert!(!valid_utf8(b"\xed\xa0\x80"));
        assert!(!valid_utf8(b"\xc0\xaf"));
    }
}
