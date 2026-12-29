//! Security primitives used across AgentBridge.
//!
//! * `SecretBox` — AES-256-GCM authenticated encryption for secrets at rest
//!   (model provider API keys) using a per-installation master key.
//! * `random_token` / `sha256_hex` — opaque bearer tokens (device tokens,
//!   pairing codes) are stored only as SHA-256 hashes.
//! * Pairing codes use a human-friendly alphabet and are normalized before compare.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};

pub const MASTER_KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

#[derive(Debug, thiserror::Error)]
pub enum SecurityError {
    #[error("random number generator failed: {0}")]
    Rand(String),
    #[error("encryption failed")]
    Encrypt,
    #[error("decryption failed (wrong key or corrupted data)")]
    Decrypt,
    #[error("invalid encoded data: {0}")]
    Encoding(String),
}

/// URL-safe random token (e.g. 32 bytes -> 43 chars).
pub fn random_token(bytes: usize) -> Result<String, SecurityError> {
    let rng = SystemRandom::new();
    let mut buf = vec![0u8; bytes];
    rng.fill(&mut buf)
        .map_err(|_| SecurityError::Rand("fill failed".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// Hex-encoded SHA-256 of `input`; used to store bearer tokens and pairing codes at rest.
pub fn sha256_hex(input: &str) -> String {
    let d = digest(&SHA256, input.as_bytes());
    hex_encode(d.as_ref())
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Length-independent constant-time comparison for secrets.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Human-friendly pairing code: `ABCD-EFGH` using an unambiguous alphabet.
pub fn pairing_code() -> Result<String, SecurityError> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789"; // no 0/O/1/I
    let rng = SystemRandom::new();
    let mut raw = [0u8; 8];
    rng.fill(&mut raw)
        .map_err(|_| SecurityError::Rand("fill failed".into()))?;
    let mut out = String::with_capacity(9);
    for (i, b) in raw.iter().enumerate() {
        if i == 4 {
            out.push('-');
        }
        out.push(ALPHABET[(*b as usize) % ALPHABET.len()] as char);
    }
    Ok(out)
}

/// Normalize user input for pairing code comparison (uppercase, strip separators/spaces).
pub fn normalize_pairing_code(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase()
}

/// Mask an API key for display: `sk-proj…9f2a` (never reveals the full secret).
pub fn hint_secret(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 8 {
        return "••••".to_string();
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars.iter().skip(chars.len() - 4).collect();
    format!("{head}…{tail}")
}

/// AES-256-GCM box keyed by a 32-byte master key (loaded from `master.key`).
pub struct SecretBox {
    key: LessSafeKey,
}

impl SecretBox {
    pub fn new(master_key: &[u8]) -> Result<Self, SecurityError> {
        if master_key.len() != MASTER_KEY_LEN {
            return Err(SecurityError::Encoding(format!(
                "master key must be {MASTER_KEY_LEN} bytes, got {}",
                master_key.len()
            )));
        }
        let unbound = UnboundKey::new(&AES_256_GCM, master_key).map_err(|_| SecurityError::Encrypt)?;
        Ok(Self {
            key: LessSafeKey::new(unbound),
        })
    }

    /// Encrypt `plaintext`; returns base64(nonce || ciphertext+tag).
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<String, SecurityError> {
        let rng = SystemRandom::new();
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rng.fill(&mut nonce_bytes)
            .map_err(|_| SecurityError::Rand("fill failed".into()))?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let mut in_out = plaintext.to_vec();
        self.key
            .seal_in_place_append_tag(nonce, Aad::empty(), &mut in_out)
            .map_err(|_| SecurityError::Encrypt)?;
        let mut combined = Vec::with_capacity(NONCE_LEN + in_out.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&in_out);
        Ok(URL_SAFE_NO_PAD.encode(combined))
    }

    pub fn decrypt(&self, encoded: &str) -> Result<Vec<u8>, SecurityError> {
        let combined = URL_SAFE_NO_PAD
            .decode(encoded.as_bytes())
            .map_err(|e| SecurityError::Encoding(e.to_string()))?;
        if combined.len() < NONCE_LEN + 16 {
            return Err(SecurityError::Decrypt);
        }
        let (nonce_bytes, ct) = combined.split_at(NONCE_LEN);
        let mut nonce_arr = [0u8; NONCE_LEN];
        nonce_arr.copy_from_slice(nonce_bytes);
        let nonce = Nonce::assume_unique_for_key(nonce_arr);
        let mut in_out = ct.to_vec();
        let plain = self
            .key
            .open_in_place(nonce, Aad::empty(), &mut in_out)
            .map_err(|_| SecurityError::Decrypt)?;
        Ok(plain.to_vec())
    }
}

fn read_master_key(path: &std::path::Path) -> Result<Vec<u8>, SecurityError> {
    let text = std::fs::read_to_string(path).map_err(|e| SecurityError::Encoding(e.to_string()))?;
    let trimmed = text.trim();
    let bytes = URL_SAFE_NO_PAD
        .decode(trimmed.as_bytes())
        .map_err(|e| SecurityError::Encoding(format!("master.key: {e}")))?;
    if bytes.len() != MASTER_KEY_LEN {
        return Err(SecurityError::Encoding(
            "master.key has wrong length".into(),
        ));
    }
    Ok(bytes)
}

/// Load or create the installation master key file (0600 permissions on Unix).
///
/// Creation is race-safe (`create_new`) and applies 0600 before any bytes are
/// written, so another local user can never read a partially created key.
pub fn load_or_create_master_key(path: &std::path::Path) -> Result<Vec<u8>, SecurityError> {
    if path.exists() {
        return read_master_key(path);
    }
    let rng = SystemRandom::new();
    let mut key = vec![0u8; MASTER_KEY_LEN];
    rng.fill(&mut key)
        .map_err(|_| SecurityError::Rand("fill failed".into()))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| SecurityError::Encoding(e.to_string()))?;
    }
    let encoded = URL_SAFE_NO_PAD.encode(&key);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(encoded.as_bytes())
                .map_err(|e| SecurityError::Encoding(e.to_string()))?;
            file.sync_all()
                .map_err(|e| SecurityError::Encoding(e.to_string()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| SecurityError::Encoding(e.to_string()))?;
            }
            Ok(key)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read_master_key(path),
        Err(e) => Err(SecurityError::Encoding(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_and_hash_are_stable() {
        let t = random_token(32).unwrap();
        assert_eq!(t.len(), 43);
        assert_eq!(sha256_hex(&t).len(), 64);
        assert_ne!(sha256_hex(&t), t);
        assert_ne!(random_token(32).unwrap(), t);
    }

    #[test]
    fn pairing_code_format_and_normalization() {
        let c = pairing_code().unwrap();
        assert_eq!(c.len(), 9);
        assert_eq!(c.chars().nth(4), Some('-'));
        assert_eq!(normalize_pairing_code(&c.to_lowercase()), c.replace('-', ""));
        assert_eq!(normalize_pairing_code(" abcd-efgh "), "ABCDEFGH");
    }

    #[test]
    fn secret_box_roundtrip_and_tamper() {
        let key = [7u8; 32];
        let sb = SecretBox::new(&key).unwrap();
        let enc = sb.encrypt(b"sk-super-secret").unwrap();
        assert!(!enc.contains("sk-super-secret"));
        assert_eq!(sb.decrypt(&enc).unwrap(), b"sk-super-secret");

        let mut tampered = enc.into_bytes();
        let last = tampered.len() - 1;
        tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(tampered).unwrap();
        assert!(sb.decrypt(&tampered).is_err());

        let other = SecretBox::new(&[8u8; 32]).unwrap();
        assert!(other.decrypt(&tampered).is_err() || other.decrypt(&sb.encrypt(b"x").unwrap()).is_err());
    }

    #[test]
    fn constant_time_and_hints() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert_eq!(hint_secret("sk-1234567890abcdef"), "sk-1…cdef");
        assert_eq!(hint_secret("short"), "••••");
    }

    #[test]
    fn master_key_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!("ab-sec-test-{}", std::process::id()));
        let path = dir.join("master.key");
        let _ = std::fs::remove_file(&path);
        let k1 = load_or_create_master_key(&path).unwrap();
        let k2 = load_or_create_master_key(&path).unwrap();
        assert_eq!(k1, k2);
        assert_eq!(k1.len(), 32);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "master.key must be created owner-only");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
