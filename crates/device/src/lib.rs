//! Device Manager: pairing codes, device registration, bearer-token
//! authentication, revocation and listing.
//!
//! Security model (Phase 1):
//! * Every device gets a random 256-bit bearer token. Only its SHA-256 hash is
//!   stored in SQLite; the plaintext token is returned exactly once at pairing.
//! * Pairing requires a single-use, time-limited code generated on the host
//!   (`agentbridge pair-code` or `POST /api/v1/devices/pairing-code`).
//! * Revoking a device invalidates its token immediately (checked on every request).

use std::sync::Arc;

use agentbridge_security::{normalize_pairing_code, pairing_code, random_token, sha256_hex};
use agentbridge_storage::{iso_in, now_iso, DeviceRow, StorageError, Store};

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("invalid or expired pairing code")]
    InvalidPairingCode,
    #[error("device token is invalid or has been revoked")]
    Unauthorized,
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("security error: {0}")]
    Security(#[from] agentbridge_security::SecurityError),
}

pub struct CreatedPairing {
    pub code: String,
    pub expires_at: String,
}

pub struct PairedDevice {
    pub token: String,
    pub device: DeviceRow,
}

pub struct DeviceService {
    store: Arc<Store>,
}

impl DeviceService {
    pub fn new(store: Arc<Store>) -> Self {
        Self { store }
    }

    /// Create a single-use pairing code valid for `ttl_secs` seconds.
    pub async fn create_pairing_code(&self, ttl_secs: i64) -> Result<CreatedPairing, DeviceError> {
        let code = pairing_code()?;
        let created = now_iso();
        let expires_at = iso_in(ttl_secs);
        let hash = sha256_hex(&normalize_pairing_code(&code));
        self.store
            .insert_pairing_code(&hash, &created, &expires_at)
            .await?;
        Ok(CreatedPairing { code, expires_at })
    }

    /// Exchange a pairing code for a device token.
    pub async fn complete_pairing(
        &self,
        code_input: &str,
        device_name: &str,
        device_kind: &str,
    ) -> Result<PairedDevice, DeviceError> {
        let normalized = normalize_pairing_code(code_input);
        if normalized.len() < 6 {
            return Err(DeviceError::InvalidPairingCode);
        }
        let hash = sha256_hex(&normalized);
        let device_id = uuid::Uuid::new_v4().to_string();
        let ok = self
            .store
            .consume_pairing_code(&hash, &now_iso(), &device_id)
            .await?;
        if !ok {
            return Err(DeviceError::InvalidPairingCode);
        }

        let token = random_token(32)?;
        let name = sanitize(device_name, 48, "Unnamed device");
        let kind = sanitize_kind(device_kind);
        let device = DeviceRow {
            id: device_id.clone(),
            name,
            kind,
            token_hash: sha256_hex(&token),
            created_at: now_iso(),
            last_seen_at: Some(now_iso()),
            revoked_at: None,
        };
        self.store.insert_device(&device).await?;
        Ok(PairedDevice { token, device })
    }

    /// Resolve a bearer token to an active device. Fails for unknown or revoked tokens.
    pub async fn authenticate(&self, token: &str) -> Result<DeviceRow, DeviceError> {
        if token.len() < 16 {
            return Err(DeviceError::Unauthorized);
        }
        let hash = sha256_hex(token);
        match self.store.device_by_token_hash(&hash).await? {
            Some(d) if !d.is_revoked() => Ok(d),
            _ => Err(DeviceError::Unauthorized),
        }
    }

    pub async fn list(&self) -> Result<Vec<DeviceRow>, DeviceError> {
        Ok(self.store.list_devices().await?)
    }

    pub async fn get(&self, id: &str) -> Result<Option<DeviceRow>, DeviceError> {
        Ok(self.store.device_by_id(id).await?)
    }

    pub async fn revoke(&self, id: &str) -> Result<bool, DeviceError> {
        Ok(self.store.revoke_device(id, &now_iso()).await?)
    }

    pub async fn count_active(&self) -> Result<i64, DeviceError> {
        Ok(self.store.count_devices().await?)
    }

    pub async fn touch(&self, id: &str) -> Result<(), DeviceError> {
        self.store.touch_device(id, &now_iso()).await?;
        Ok(())
    }
}

fn sanitize(input: &str, max_len: usize, fallback: &str) -> String {
    let trimmed: String = input
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_len)
        .collect();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed
    }
}

fn sanitize_kind(kind: &str) -> String {
    match kind.trim().to_ascii_lowercase().as_str() {
        "web" => "web".into(),
        "mobile" | "ios" | "android" => "mobile".into(),
        "desktop" | "windows" | "macos" | "linux" => "desktop".into(),
        "cli" => "cli".into(),
        _ => "other".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pairing_and_auth_flow() {
        let store = Arc::new(Store::open_in_memory().await.unwrap());
        let svc = DeviceService::new(store.clone());

        let created = svc.create_pairing_code(300).await.unwrap();
        // Wrong code fails.
        assert!(matches!(
            svc.complete_pairing("AAAA-BBBB", "phone", "web").await,
            Err(DeviceError::InvalidPairingCode)
        ));
        // Correct code works (case/format insensitive).
        let paired = svc
            .complete_pairing(&created.code.to_lowercase(), "My Phone", "mobile")
            .await
            .unwrap();
        assert_eq!(paired.device.kind, "mobile");
        assert!(paired.token.len() >= 32);
        // Token is not stored in plaintext.
        let stored = store.device_by_id(&paired.device.id).await.unwrap().unwrap();
        assert_ne!(stored.token_hash, paired.token);

        // Reusing the same code fails (single-use).
        assert!(svc
            .complete_pairing(&created.code, "second", "web")
            .await
            .is_err());

        // Auth works, then revoke stops it.
        let d = svc.authenticate(&paired.token).await.unwrap();
        assert_eq!(d.id, paired.device.id);
        assert!(svc.revoke(&paired.device.id).await.unwrap());
        assert!(matches!(
            svc.authenticate(&paired.token).await,
            Err(DeviceError::Unauthorized)
        ));
        assert_eq!(svc.count_active().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn expired_code_is_rejected() {
        let store = Arc::new(Store::open_in_memory().await.unwrap());
        let svc = DeviceService::new(store);
        let created = svc.create_pairing_code(-5).await.unwrap();
        assert!(svc.complete_pairing(&created.code, "x", "web").await.is_err());
    }
}
