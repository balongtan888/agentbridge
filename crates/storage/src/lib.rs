//! SQLite persistence layer for AgentBridge (SQLx, runtime-checked queries).
//!
//! Tables: devices, pairing_codes, projects, sessions, events, providers,
//! usage, audit_log, settings. See `SCHEMA` below.

use std::path::Path;
use std::str::FromStr;

use agentbridge_protocol::*;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid data: {0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, StorageError>;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS devices (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    last_seen_at TEXT,
    revoked_at TEXT
);

CREATE TABLE IF NOT EXISTS pairing_codes (
    code_hash TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    used_at TEXT,
    used_by TEXT
);

CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    path TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    agent TEXT NOT NULL,
    agent_name TEXT NOT NULL,
    cwd TEXT NOT NULL,
    project_id TEXT,
    model TEXT,
    status TEXT NOT NULL,
    external_id TEXT,
    last_seq INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS events (
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    ts TEXT NOT NULL,
    payload TEXT NOT NULL,
    PRIMARY KEY (session_id, seq)
);

CREATE TABLE IF NOT EXISTS providers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    base_url TEXT NOT NULL,
    api_key_enc TEXT,
    api_key_hint TEXT,
    models TEXT NOT NULL DEFAULT '[]',
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS usage (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,
    agent TEXT NOT NULL,
    model TEXT,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cost_usd REAL NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,
    actor TEXT,
    action TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_events_session ON events (session_id, seq);
CREATE INDEX IF NOT EXISTS idx_usage_agent ON usage (agent, model);
CREATE INDEX IF NOT EXISTS idx_events_ts ON events (ts);
CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions (updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_audit_log_ts ON audit_log (ts DESC);
CREATE INDEX IF NOT EXISTS idx_pairing_codes_expiry ON pairing_codes (expires_at);
"#;

/// UTC timestamp in a fixed lexicographically-sortable RFC 3339 form.
fn nonneg_u64(v: f64) -> u64 {
    if !v.is_finite() || v <= 0.0 {
        0
    } else if v >= u64::MAX as f64 {
        u64::MAX
    } else {
        v as u64
    }
}

fn sqlite_seq(value: u64, field: &str) -> Result<i64> {
    i64::try_from(value).map_err(|_| {
        StorageError::Invalid(format!(
            "{field} {value} exceeds SQLite INTEGER max ({})",
            i64::MAX
        ))
    })
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn iso_in(seconds: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(seconds))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn parse_iso_ms(s: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.timestamp_millis())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Row types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DeviceRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub token_hash: String,
    pub created_at: String,
    pub last_seen_at: Option<String>,
    pub revoked_at: Option<String>,
}

impl DeviceRow {
    pub fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }
    pub fn to_view(&self, current_id: Option<&str>) -> DeviceView {
        DeviceView {
            id: self.id.clone(),
            name: self.name.clone(),
            kind: self.kind.clone(),
            created_at: self.created_at.clone(),
            last_seen_at: self.last_seen_at.clone(),
            revoked: self.revoked_at.is_some(),
            is_current: current_id == Some(self.id.as_str()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub agent: String,
    pub agent_name: String,
    pub cwd: String,
    pub project_id: Option<String>,
    pub model: Option<String>,
    pub status: SessionStatus,
    pub external_id: Option<String>,
    pub last_seq: u64,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl SessionRow {
    pub fn to_view(&self, live: bool) -> SessionView {
        SessionView {
            id: self.id.clone(),
            title: self.title.clone(),
            agent: self.agent.clone(),
            agent_name: self.agent_name.clone(),
            cwd: self.cwd.clone(),
            project_id: self.project_id.clone(),
            model: self.model.clone(),
            status: self.status,
            external_id: self.external_id.clone(),
            last_seq: self.last_seq,
            live,
            error: self.error.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderRow {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key_enc: Option<String>,
    pub api_key_hint: Option<String>,
    pub models: Vec<String>,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl ProviderRow {
    pub fn to_view(&self) -> ProviderView {
        ProviderView {
            id: self.id.clone(),
            name: self.name.clone(),
            kind: self.kind,
            base_url: self.base_url.clone(),
            has_api_key: self.api_key_enc.is_some(),
            api_key_hint: self.api_key_hint.clone(),
            models: self.models.clone(),
            enabled: self.enabled,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    pub async fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| StorageError::Invalid(format!("create data dir: {e}")))?;
        }
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_secs(5))
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal);
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(opts)
            .await?;
        let store = Self { pool };
        store.migrate().await?;
        Ok(store)
    }

    pub async fn open_in_memory() -> Result<Self> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")
            .map_err(|e| StorageError::Invalid(e.to_string()))?
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_secs(5))
            .journal_mode(SqliteJournalMode::Memory)
            .synchronous(SqliteSynchronous::Normal);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await?;
        let store = Self { pool };
        store.migrate().await?;
        Ok(store)
    }

    pub async fn migrate(&self) -> Result<()> {
        sqlx::raw_sql(SCHEMA).execute(&self.pool).await?;
        Ok(())
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    // ----- devices -----

    pub async fn insert_device(&self, d: &DeviceRow) -> Result<()> {
        sqlx::query(
            "INSERT INTO devices (id, name, kind, token_hash, created_at, last_seen_at, revoked_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&d.id)
        .bind(&d.name)
        .bind(&d.kind)
        .bind(&d.token_hash)
        .bind(&d.created_at)
        .bind(&d.last_seen_at)
        .bind(&d.revoked_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    fn device_from_row(row: &sqlx::sqlite::SqliteRow) -> DeviceRow {
        DeviceRow {
            id: row.get("id"),
            name: row.get("name"),
            kind: row.get("kind"),
            token_hash: row.get("token_hash"),
            created_at: row.get("created_at"),
            last_seen_at: row.get("last_seen_at"),
            revoked_at: row.get("revoked_at"),
        }
    }

    pub async fn device_by_token_hash(&self, token_hash: &str) -> Result<Option<DeviceRow>> {
        let row = sqlx::query("SELECT * FROM devices WHERE token_hash = ?")
            .bind(token_hash)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(Self::device_from_row))
    }

    pub async fn device_by_id(&self, id: &str) -> Result<Option<DeviceRow>> {
        let row = sqlx::query("SELECT * FROM devices WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(Self::device_from_row))
    }

    pub async fn list_devices(&self) -> Result<Vec<DeviceRow>> {
        let rows = sqlx::query("SELECT * FROM devices ORDER BY created_at ASC")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(Self::device_from_row).collect())
    }

    pub async fn count_devices(&self) -> Result<i64> {
        let row = sqlx::query("SELECT COUNT(*) AS n FROM devices WHERE revoked_at IS NULL")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.get::<i64, _>("n"))
    }

    pub async fn revoke_device(&self, id: &str, now: &str) -> Result<bool> {
        let res = sqlx::query("UPDATE devices SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL")
            .bind(now)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn touch_device(&self, id: &str, now: &str) -> Result<()> {
        sqlx::query("UPDATE devices SET last_seen_at = ? WHERE id = ?")
            .bind(now)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Atomically consume a valid pairing code and insert the paired device.
    /// If the device insert fails (constraint/IO), the transaction rolls back
    /// so the single-use code is not burned without producing a device.
    pub async fn complete_pairing(&self, code_hash: &str, now: &str, d: &DeviceRow) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let consumed = sqlx::query(
            "UPDATE pairing_codes SET used_at = ?, used_by = ?
             WHERE code_hash = ? AND used_at IS NULL AND expires_at > ?",
        )
        .bind(now)
        .bind(&d.id)
        .bind(code_hash)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        if consumed.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        let inserted = sqlx::query(
            "INSERT INTO devices (id, name, kind, token_hash, created_at, last_seen_at, revoked_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&d.id)
        .bind(&d.name)
        .bind(&d.kind)
        .bind(&d.token_hash)
        .bind(&d.created_at)
        .bind(&d.last_seen_at)
        .bind(&d.revoked_at)
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            let _ = tx.rollback().await;
            return Err(e.into());
        }
        tx.commit().await?;
        Ok(true)
    }

    // ----- pairing codes -----

    pub async fn insert_pairing_code(
        &self,
        code_hash: &str,
        created_at: &str,
        expires_at: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO pairing_codes (code_hash, created_at, expires_at) VALUES (?, ?, ?)")
            .bind(code_hash)
            .bind(created_at)
            .bind(expires_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Atomically mark a valid, unused, unexpired pairing code as used.
    pub async fn consume_pairing_code(&self, code_hash: &str, now: &str, used_by: &str) -> Result<bool> {
        let res = sqlx::query(
            "UPDATE pairing_codes SET used_at = ?, used_by = ?
             WHERE code_hash = ? AND used_at IS NULL AND expires_at > ?",
        )
        .bind(now)
        .bind(used_by)
        .bind(code_hash)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    // ----- projects -----

    pub async fn insert_project(&self, p: &Project) -> Result<()> {
        sqlx::query("INSERT INTO projects (id, name, path, created_at) VALUES (?, ?, ?, ?)")
            .bind(&p.id)
            .bind(&p.name)
            .bind(&p.path)
            .bind(&p.created_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_projects(&self) -> Result<Vec<Project>> {
        let rows = sqlx::query("SELECT * FROM projects ORDER BY created_at ASC")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .iter()
            .map(|r| Project {
                id: r.get("id"),
                name: r.get("name"),
                path: r.get("path"),
                created_at: r.get("created_at"),
            })
            .collect())
    }

    pub async fn get_project(&self, id: &str) -> Result<Option<Project>> {
        let row = sqlx::query("SELECT * FROM projects WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|r| Project {
            id: r.get("id"),
            name: r.get("name"),
            path: r.get("path"),
            created_at: r.get("created_at"),
        }))
    }

    pub async fn delete_project(&self, id: &str) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        // Sessions referencing the deleted project become unassigned rather
        // than keeping a dangling project_id.
        sqlx::query("UPDATE sessions SET project_id = NULL WHERE project_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let res = sqlx::query("DELETE FROM projects WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(res.rows_affected() > 0)
    }

    // ----- sessions -----

    fn session_from_row(row: &sqlx::sqlite::SqliteRow) -> SessionRow {
        let status: String = row.get("status");
        SessionRow {
            id: row.get("id"),
            title: row.get("title"),
            agent: row.get("agent"),
            agent_name: row.get("agent_name"),
            cwd: row.get("cwd"),
            project_id: row.get("project_id"),
            model: row.get("model"),
            status: SessionStatus::parse(&status),
            external_id: row.get("external_id"),
            last_seq: row.get::<i64, _>("last_seq").max(0) as u64,
            error: row.get("error"),
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
        }
    }

    pub async fn insert_session(&self, s: &SessionRow) -> Result<()> {
        let last_seq = sqlite_seq(s.last_seq, "session.last_seq")?;
        sqlx::query(
            "INSERT INTO sessions (id, title, agent, agent_name, cwd, project_id, model, status,
                                   external_id, last_seq, error, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&s.id)
        .bind(&s.title)
        .bind(&s.agent)
        .bind(&s.agent_name)
        .bind(&s.cwd)
        .bind(&s.project_id)
        .bind(&s.model)
        .bind(s.status.as_str())
        .bind(&s.external_id)
        .bind(last_seq)
        .bind(&s.error)
        .bind(&s.created_at)
        .bind(&s.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Persist all mutable fields of a session row.
    ///
    /// `last_seq` is monotonic: event appends update it in the same
    /// transaction, and a concurrently saved stale SessionRow must not roll
    /// the sequence counter backwards.
    pub async fn save_session(&self, s: &SessionRow) -> Result<()> {
        let last_seq = sqlite_seq(s.last_seq, "session.last_seq")?;
        sqlx::query(
            "UPDATE sessions SET title = ?, model = ?, status = ?, external_id = ?,
                                 last_seq = MAX(last_seq, ?),
                                 error = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(&s.title)
        .bind(&s.model)
        .bind(s.status.as_str())
        .bind(&s.external_id)
        .bind(last_seq)
        .bind(&s.error)
        .bind(&s.updated_at)
        .bind(&s.id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_session(&self, id: &str) -> Result<Option<SessionRow>> {
        let row = sqlx::query("SELECT * FROM sessions WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(Self::session_from_row))
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionRow>> {
        let rows = sqlx::query("SELECT * FROM sessions ORDER BY updated_at DESC")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(Self::session_from_row).collect())
    }

    /// List sessions with optional case-insensitive text search (title/agent/agent_name/cwd),
    /// optional status filter, and an optional result limit (clamped to 1..=1000).
    pub async fn list_sessions_filtered(
        &self,
        query: Option<&str>,
        status: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<SessionRow>> {
        let query = query.map(str::trim).filter(|s| !s.is_empty());
        let status = status.map(str::trim).filter(|s| !s.is_empty());
        let limit: i64 = limit
            .map(|l| i64::from(l.clamp(1, 1000)))
            .unwrap_or(-1);
        let rows = sqlx::query(
            "SELECT * FROM sessions WHERE \
             (?1 IS NULL OR instr(lower(title), lower(?1)) > 0 \
                OR instr(lower(agent), lower(?1)) > 0 \
                OR instr(lower(agent_name), lower(?1)) > 0 \
                OR instr(lower(cwd), lower(?1)) > 0) \
             AND (?2 IS NULL OR status = ?2) \
             ORDER BY updated_at DESC LIMIT ?3",
        )
        .bind(query)
        .bind(status)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(Self::session_from_row).collect())
    }

    pub async fn delete_session(&self, id: &str) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM events WHERE session_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let res = sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(res.rows_affected() > 0)
    }

    // ----- events -----

    pub async fn append_event(&self, env: &EventEnvelope) -> Result<()> {
        let seq = sqlite_seq(env.seq, "event.seq")?;
        let payload = serde_json::to_string(&env.event)?;
        let mut tx = self.pool.begin().await?;
        // events has no FK constraint on legacy databases. The existence check
        // is folded into the INSERT (the transaction's first statement stays a
        // write, avoiding a WAL read-snapshot upgrade race) so unknown sessions
        // can never leave orphan events behind.
        let inserted = sqlx::query(
            "INSERT INTO events (session_id, seq, ts, payload)
             SELECT ?, ?, ?, ? WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ?)",
        )
        .bind(&env.session_id)
        .bind(seq)
        .bind(&env.ts)
        .bind(&payload)
        .bind(&env.session_id)
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 0 {
            tx.rollback().await?;
            return Err(StorageError::NotFound(format!("session {}", env.session_id)));
        }
        sqlx::query("UPDATE sessions SET last_seq = MAX(last_seq, ?) WHERE id = ?")
            .bind(seq)
            .bind(&env.session_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn list_events(
        &self,
        session_id: &str,
        since_seq: u64,
        limit: u32,
    ) -> Result<Vec<EventEnvelope>> {
        // `seq` is stored as a signed SQLite INTEGER. Saturating values above
        // i64::MAX avoids wrapping to a negative number (which would match
        // every event instead of none).
        let since = i64::try_from(since_seq).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT session_id, seq, ts, payload FROM events
             WHERE session_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
        )
        .bind(session_id)
        .bind(since)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let payload: String = r.get("payload");
            let event: SessionEvent = serde_json::from_str(&payload)?;
            out.push(EventEnvelope {
                session_id: r.get("session_id"),
                seq: r.get::<i64, _>("seq") as u64,
                ts: r.get("ts"),
                event,
            });
        }
        Ok(out)
    }

    // ----- providers -----

    fn provider_from_row(row: &sqlx::sqlite::SqliteRow) -> ProviderRow {
        let kind: String = row.get("kind");
        let models_json: String = row.get("models");
        ProviderRow {
            id: row.get("id"),
            name: row.get("name"),
            kind: ProviderKind::parse(&kind),
            base_url: row.get("base_url"),
            api_key_enc: row.get("api_key_enc"),
            api_key_hint: row.get("api_key_hint"),
            models: serde_json::from_str(&models_json).unwrap_or_default(),
            enabled: row.get::<i64, _>("enabled") != 0,
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
        }
    }

    pub async fn insert_provider(&self, p: &ProviderRow) -> Result<()> {
        sqlx::query(
            "INSERT INTO providers (id, name, kind, base_url, api_key_enc, api_key_hint, models, enabled, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&p.id)
        .bind(&p.name)
        .bind(kind_to_str(p.kind))
        .bind(&p.base_url)
        .bind(&p.api_key_enc)
        .bind(&p.api_key_hint)
        .bind(serde_json::to_string(&p.models)?)
        .bind(if p.enabled { 1i64 } else { 0i64 })
        .bind(&p.created_at)
        .bind(&p.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn save_provider(&self, p: &ProviderRow) -> Result<()> {
        sqlx::query(
            "UPDATE providers SET name = ?, kind = ?, base_url = ?, api_key_enc = ?, api_key_hint = ?,
                                  models = ?, enabled = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(&p.name)
        .bind(kind_to_str(p.kind))
        .bind(&p.base_url)
        .bind(&p.api_key_enc)
        .bind(&p.api_key_hint)
        .bind(serde_json::to_string(&p.models)?)
        .bind(if p.enabled { 1i64 } else { 0i64 })
        .bind(&p.updated_at)
        .bind(&p.id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_provider(&self, id: &str) -> Result<Option<ProviderRow>> {
        let row = sqlx::query("SELECT * FROM providers WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(Self::provider_from_row))
    }

    pub async fn list_providers(&self) -> Result<Vec<ProviderRow>> {
        let rows = sqlx::query("SELECT * FROM providers ORDER BY created_at ASC")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(Self::provider_from_row).collect())
    }

    pub async fn delete_provider(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM providers WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    // ----- usage -----

    pub async fn add_usage(
        &self,
        ts: &str,
        agent: &str,
        model: Option<&str>,
        input_tokens: u64,
        output_tokens: u64,
        cost_usd: f64,
    ) -> Result<()> {
        // SQLite integers are signed 64-bit; casting u64 directly wrapped
        // large token counts negative (and the summary later clamped them to
        // zero). Clamp to i64::MAX and reject non-finite/negative costs.
        let input_tokens = i64::try_from(input_tokens).unwrap_or(i64::MAX);
        let output_tokens = i64::try_from(output_tokens).unwrap_or(i64::MAX);
        let cost_usd = if cost_usd.is_finite() && cost_usd > 0.0 {
            cost_usd
        } else {
            0.0
        };
        sqlx::query(
            "INSERT INTO usage (ts, agent, model, input_tokens, output_tokens, cost_usd) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(ts)
        .bind(agent)
        .bind(model)
        .bind(input_tokens)
        .bind(output_tokens)
        .bind(cost_usd)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn usage_summary(&self) -> Result<UsageSummary> {
        // Use TOTAL() (float sum) instead of SUM() for token columns: SQLite
        // raises "integer overflow" as soon as two large u64 rows push the
        // signed 64-bit SUM past i64::MAX. The widened value is converted back
        // with saturation below.
        let rows = sqlx::query(
            "SELECT agent, model, COUNT(*) AS requests,
                    COALESCE(TOTAL(input_tokens), 0.0) AS input_tokens,
                    COALESCE(TOTAL(output_tokens), 0.0) AS output_tokens,
                    COALESCE(SUM(cost_usd), 0.0) AS cost_usd
             FROM usage GROUP BY agent, model ORDER BY requests DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut summary = UsageSummary::default();
        for r in rows {
            let input_tokens = nonneg_u64(r.get::<f64, _>("input_tokens"));
            let output_tokens = nonneg_u64(r.get::<f64, _>("output_tokens"));
            let requests = r.get::<i64, _>("requests").max(0) as u64;
            let raw_cost = r.get::<f64, _>("cost_usd");
            let cost_usd = if raw_cost.is_finite() && raw_cost > 0.0 {
                raw_cost
            } else {
                0.0
            };
            summary.rows.push(UsageRowView {
                agent: r.get("agent"),
                model: r.get("model"),
                requests,
                input_tokens,
                output_tokens,
                cost_usd,
            });
            summary.total_requests = summary.total_requests.saturating_add(requests);
            summary.input_tokens = summary.input_tokens.saturating_add(input_tokens);
            summary.output_tokens = summary.output_tokens.saturating_add(output_tokens);
            if cost_usd.is_finite() {
                summary.cost_usd += cost_usd;
                if !summary.cost_usd.is_finite() {
                    summary.cost_usd = f64::MAX;
                }
            }
        }
        summary.total_tokens = summary.input_tokens.saturating_add(summary.output_tokens);
        Ok(summary)
    }

    // ----- audit -----

    pub async fn add_audit(&self, actor: Option<&str>, action: &str, detail: &str) -> Result<()> {
        sqlx::query("INSERT INTO audit_log (ts, actor, action, detail) VALUES (?, ?, ?, ?)")
            .bind(now_iso())
            .bind(actor)
            .bind(action)
            .bind(detail)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_audit(&self, limit: u32) -> Result<Vec<AuditEntry>> {
        let rows =
            sqlx::query("SELECT id, ts, actor, action, detail FROM audit_log ORDER BY id DESC LIMIT ?")
                .bind(limit as i64)
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .iter()
            .map(|r| AuditEntry {
                id: r.get("id"),
                ts: r.get("ts"),
                actor: r.get("actor"),
                action: r.get("action"),
                detail: r.get("detail"),
            })
            .collect())
    }

    // ----- settings -----

    pub async fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT value FROM settings WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|r| r.get("value")))
    }

    pub async fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        sqlx::query("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(key)
            .bind(value)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

fn kind_to_str(k: ProviderKind) -> &'static str {
    match k {
        ProviderKind::OpenAi => "open_ai",
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Gemini => "gemini",
        ProviderKind::DeepSeek => "deep_seek",
        ProviderKind::Qwen => "qwen",
        ProviderKind::OpenAiCompatible => "open_ai_compatible",
        ProviderKind::Custom => "custom",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn device_and_pairing_flow() {
        let store = Store::open_in_memory().await.unwrap();
        assert_eq!(store.count_devices().await.unwrap(), 0);
        store
            .insert_pairing_code("h1", &now_iso(), &iso_in(60))
            .await
            .unwrap();
        assert!(store
            .consume_pairing_code("h1", &now_iso(), "dev1")
            .await
            .unwrap());
        // Second consumption fails (single use).
        assert!(!store
            .consume_pairing_code("h1", &now_iso(), "dev1")
            .await
            .unwrap());
        // Expired code fails.
        store
            .insert_pairing_code("h2", &now_iso(), &iso_in(-10))
            .await
            .unwrap();
        assert!(!store
            .consume_pairing_code("h2", &now_iso(), "dev1")
            .await
            .unwrap());

        let d = DeviceRow {
            id: "dev1".into(),
            name: "phone".into(),
            kind: "web".into(),
            token_hash: "th".into(),
            created_at: now_iso(),
            last_seen_at: None,
            revoked_at: None,
        };
        store.insert_device(&d).await.unwrap();
        assert_eq!(store.count_devices().await.unwrap(), 1);
        assert!(store.device_by_token_hash("th").await.unwrap().is_some());
        assert!(store.revoke_device("dev1", &now_iso()).await.unwrap());
        assert!(store.device_by_id("dev1").await.unwrap().unwrap().is_revoked());
        assert_eq!(store.count_devices().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn complete_pairing_rolls_back_code_when_device_insert_fails() {
        let store = Store::open_in_memory().await.unwrap();
        store
            .insert_pairing_code("h-atomic", &now_iso(), &iso_in(60))
            .await
            .unwrap();
        let existing = DeviceRow {
            id: "dup".into(),
            name: "existing".into(),
            kind: "web".into(),
            token_hash: "th-existing".into(),
            created_at: now_iso(),
            last_seen_at: None,
            revoked_at: None,
        };
        store.insert_device(&existing).await.unwrap();

        let now = now_iso();
        let conflicting = DeviceRow {
            id: "dup".into(),
            name: "new".into(),
            kind: "web".into(),
            token_hash: "th-new".into(),
            created_at: now.clone(),
            last_seen_at: Some(now.clone()),
            revoked_at: None,
        };
        assert!(store
            .complete_pairing("h-atomic", &now, &conflicting)
            .await
            .is_err());

        // The failed insert rolled back the code consumption, so a valid
        // device can still redeem the same single-use code.
        let fresh = DeviceRow {
            id: "fresh".into(),
            name: "phone".into(),
            kind: "mobile".into(),
            token_hash: "th-fresh".into(),
            created_at: now.clone(),
            last_seen_at: Some(now.clone()),
            revoked_at: None,
        };
        assert!(store.complete_pairing("h-atomic", &now, &fresh).await.unwrap());
        assert!(store.device_by_id("fresh").await.unwrap().is_some());
        let another = DeviceRow {
            id: "another".into(),
            token_hash: "th-another".into(),
            ..fresh.clone()
        };
        assert!(!store.complete_pairing("h-atomic", &now, &another).await.unwrap());
    }

    #[tokio::test]
    async fn session_events_roundtrip() {
        let store = Store::open_in_memory().await.unwrap();
        let s = SessionRow {
            id: "s1".into(),
            title: "demo".into(),
            agent: "codex".into(),
            agent_name: "Codex".into(),
            cwd: "/tmp".into(),
            project_id: None,
            model: None,
            status: SessionStatus::Idle,
            external_id: None,
            last_seq: 0,
            error: None,
            created_at: now_iso(),
            updated_at: now_iso(),
        };
        store.insert_session(&s).await.unwrap();
        for (i, ev) in [
            SessionEvent::UserMessage { text: "hi".into() },
            SessionEvent::AgentMessageDelta { text: "hel".into() },
            SessionEvent::AgentMessage { text: "hello".into() },
        ]
        .into_iter()
        .enumerate()
        {
            let env = EventEnvelope {
                session_id: "s1".into(),
                seq: i as u64 + 1,
                ts: now_iso(),
                event: ev,
            };
            store.append_event(&env).await.unwrap();
        }
        let got = store.list_events("s1", 1, 100).await.unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].seq, 2);
        assert!(store.list_events("s1", u64::MAX, 100).await.unwrap().is_empty());
        assert_eq!(store.get_session("s1").await.unwrap().unwrap().last_seq, 3);
        // A stale writer saving last_seq=0 must not regress the event cursor.
        let mut stale = s.clone();
        stale.title = "renamed".into();
        stale.updated_at = now_iso();
        store.save_session(&stale).await.unwrap();
        let after_save = store.get_session("s1").await.unwrap().unwrap();
        assert_eq!(after_save.last_seq, 3);
        assert_eq!(after_save.title, "renamed");
        assert_eq!(store.list_sessions().await.unwrap().len(), 1);
        assert!(store.delete_session("s1").await.unwrap());
        assert!(store.list_events("s1", 0, 100).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn seq_values_beyond_sqlite_integer_range_are_rejected_before_writing() {
        let store = Store::open_in_memory().await.unwrap();
        let base = SessionRow {
            id: "s-big".into(),
            title: "big".into(),
            agent: "codex".into(),
            agent_name: "Codex".into(),
            cwd: "/tmp".into(),
            project_id: None,
            model: None,
            status: SessionStatus::Idle,
            external_id: None,
            last_seq: 0,
            error: None,
            created_at: now_iso(),
            updated_at: now_iso(),
        };
        let mut huge = base.clone();
        huge.id = "s-huge".into();
        huge.last_seq = i64::MAX as u64 + 1;
        let err = store.insert_session(&huge).await.unwrap_err();
        assert!(matches!(err, StorageError::Invalid(ref m) if m.contains("last_seq")), "{err:?}");
        assert!(store.get_session("s-huge").await.unwrap().is_none());

        store.insert_session(&base).await.unwrap();
        let env = EventEnvelope {
            session_id: "s-big".into(),
            seq: i64::MAX as u64 + 1,
            ts: now_iso(),
            event: SessionEvent::UserMessage { text: "overflow".into() },
        };
        let err = store.append_event(&env).await.unwrap_err();
        assert!(matches!(err, StorageError::Invalid(ref m) if m.contains("event.seq")), "{err:?}");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 0, "out-of-range seq must not persist an event");
        assert_eq!(store.get_session("s-big").await.unwrap().unwrap().last_seq, 0);

        let mut stale = base.clone();
        stale.title = "rolled-back".into();
        stale.last_seq = i64::MAX as u64 + 1;
        assert!(store.save_session(&stale).await.is_err());
        let after = store.get_session("s-big").await.unwrap().unwrap();
        assert_eq!(after.title, "big");
        assert_eq!(after.last_seq, 0);

        // Max representable seq still works.
        let ok_env = EventEnvelope {
            session_id: "s-big".into(),
            seq: i64::MAX as u64,
            ts: now_iso(),
            event: SessionEvent::UserMessage { text: "ok".into() },
        };
        store.append_event(&ok_env).await.unwrap();
        assert_eq!(store.get_session("s-big").await.unwrap().unwrap().last_seq, i64::MAX as u64);
    }

    #[tokio::test]
    async fn usage_storage_clamps_overflow_and_sanitizes_cost() {
        let store = Store::open_in_memory().await.unwrap();
        store
            .add_usage("2027-01-01T00:00:00Z", "codex", Some("gpt-5"), u64::MAX, u64::MAX, -1.5)
            .await
            .unwrap();
        store
            .add_usage("2027-01-01T00:00:01Z", "codex", Some("gpt-5"), 7, 3, f64::NAN)
            .await
            .unwrap();
        let summary = store.usage_summary().await.unwrap();
        let row = summary
            .rows
            .iter()
            .find(|r| r.agent == "codex")
            .expect("usage row");
        assert_eq!(row.requests, 2);
        assert!(row.input_tokens >= i64::MAX as u64, "input={}", row.input_tokens);
        assert!(row.output_tokens >= i64::MAX as u64, "output={}", row.output_tokens);
        assert_eq!(row.cost_usd, 0.0);
        assert!(summary.total_tokens >= summary.input_tokens);
        assert!(summary.total_tokens >= summary.output_tokens);
    }

    #[tokio::test]
    async fn append_event_rejects_unknown_session_without_orphan_event() {
        let store = Store::open_in_memory().await.unwrap();
        let env = EventEnvelope {
            session_id: "missing".into(),
            seq: 1,
            ts: now_iso(),
            event: SessionEvent::UserMessage { text: "hi".into() },
        };
        let err = store.append_event(&env).await.unwrap_err();
        assert!(matches!(err, StorageError::NotFound(_)), "{err}");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 0, "no orphan event may be persisted");
    }

    #[tokio::test]
    async fn deleting_project_unassigns_sessions_and_pragmas_are_set() {
        let store = Store::open_in_memory().await.unwrap();
        let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(store.pool())
            .await
            .unwrap();
        let sync: i64 = sqlx::query_scalar("PRAGMA synchronous")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(fk, 1);
        assert_eq!(sync, 1, "synchronous=NORMAL");
        let project = Project {
            id: "proj1".into(),
            name: "demo".into(),
            path: "/tmp/demo".into(),
            created_at: now_iso(),
        };
        store.insert_project(&project).await.unwrap();
        let s = SessionRow {
            id: "s-proj".into(),
            title: "t".into(),
            agent: "codex".into(),
            agent_name: "Codex".into(),
            cwd: "/tmp".into(),
            project_id: Some("proj1".into()),
            model: None,
            status: SessionStatus::Idle,
            external_id: None,
            last_seq: 0,
            error: None,
            created_at: now_iso(),
            updated_at: now_iso(),
        };
        store.insert_session(&s).await.unwrap();
        assert!(store.delete_project("proj1").await.unwrap());
        let loaded = store.get_session("s-proj").await.unwrap().unwrap();
        assert_eq!(loaded.project_id, None);
    }

    #[tokio::test]
    async fn providers_usage_audit_settings() {
        let store = Store::open_in_memory().await.unwrap();
        let p = ProviderRow {
            id: "p1".into(),
            name: "OpenAI".into(),
            kind: ProviderKind::OpenAi,
            base_url: "https://api.openai.com/v1".into(),
            api_key_enc: Some("enc".into()),
            api_key_hint: Some("sk-…abcd".into()),
            models: vec!["gpt-5".into()],
            enabled: true,
            created_at: now_iso(),
            updated_at: now_iso(),
        };
        store.insert_provider(&p).await.unwrap();
        assert_eq!(
            store.list_providers().await.unwrap()[0].models,
            vec!["gpt-5".to_string()]
        );
        store
            .add_usage(&now_iso(), "codex", Some("gpt-5"), 100, 50, 0.25)
            .await
            .unwrap();
        store
            .add_usage(&now_iso(), "codex", Some("gpt-5"), 10, 5, 0.05)
            .await
            .unwrap();
        let sum = store.usage_summary().await.unwrap();
        assert_eq!(sum.total_requests, 2);
        assert_eq!(sum.total_tokens, 165);
        assert!((sum.cost_usd - 0.30).abs() < 1e-9);
        store
            .add_audit(Some("dev1"), "test.action", "detail")
            .await
            .unwrap();
        assert_eq!(store.list_audit(10).await.unwrap()[0].action, "test.action");
        store.set_setting("k", "v").await.unwrap();
        assert_eq!(store.get_setting("k").await.unwrap().as_deref(), Some("v"));
    }

    #[tokio::test]
    async fn session_search_status_filter_and_limit() {
        let store = Store::open_in_memory().await.unwrap();
        let mut s1 = SessionRow {
            id: "s-search-1".into(),
            title: "Build Rust Report".into(),
            agent: "codex".into(),
            agent_name: "Codex".into(),
            cwd: "/work/Alpha".into(),
            project_id: None,
            model: None,
            status: SessionStatus::Idle,
            external_id: None,
            last_seq: 0,
            error: None,
            created_at: "2027-01-02T00:00:00Z".into(),
            updated_at: "2027-01-02T00:00:03Z".into(),
        };
        store.insert_session(&s1).await.unwrap();
        let mut s2 = s1.clone();
        s2.id = "s-search-2".into();
        s2.title = "Deploy beta".into();
        s2.agent = "claude".into();
        s2.agent_name = "Claude Code".into();
        s2.cwd = "/srv/Beta".into();
        s2.status = SessionStatus::Running;
        s2.updated_at = "2027-01-02T00:00:01Z".into();
        store.insert_session(&s2).await.unwrap();
        s1.id = "s-search-3".into();
        s1.title = "Literal %_ marker".into();
        s1.cwd = "/tmp".into();
        s1.updated_at = "2027-01-02T00:00:02Z".into();
        store.insert_session(&s1).await.unwrap();

        let by_cwd = store
            .list_sessions_filtered(Some("ALPHA"), None, None)
            .await
            .unwrap();
        assert_eq!(by_cwd.len(), 1);
        assert_eq!(by_cwd[0].id, "s-search-1");

        let by_agent = store
            .list_sessions_filtered(Some("claude code"), None, None)
            .await
            .unwrap();
        assert_eq!(by_agent.len(), 1);
        assert_eq!(by_agent[0].id, "s-search-2");

        let running = store
            .list_sessions_filtered(None, Some("running"), None)
            .await
            .unwrap();
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].id, "s-search-2");

        let literal = store
            .list_sessions_filtered(Some("%_"), None, None)
            .await
            .unwrap();
        assert_eq!(literal.len(), 1);
        assert_eq!(literal[0].id, "s-search-3");

        let limited = store
            .list_sessions_filtered(None, None, Some(2))
            .await
            .unwrap();
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].id, "s-search-1");
        assert_eq!(limited[1].id, "s-search-3");

        let all = store
            .list_sessions_filtered(Some("   "), Some(" "), None)
            .await
            .unwrap();
        assert_eq!(all.len(), 3);
    }
}
