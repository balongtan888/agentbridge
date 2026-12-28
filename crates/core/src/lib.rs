//! AgentBridge core runtime.
//!
//! `Core` wires together everything that is independent of HTTP:
//! configuration, the SQLite store, the encryption box, device/pairing service,
//! the adapter registry (Codex, Claude Code, ACP agents, custom CLIs), the
//! session manager and the model gateway, plus the workspace path guard.

pub mod config;
pub mod workspace;

use std::path::PathBuf;
use std::sync::Arc;

use agentbridge_agent_adapter::AdapterRegistry;
use agentbridge_device::{DeviceError, DeviceService};
use agentbridge_model_gateway::{GatewayError, ModelGateway};
use agentbridge_protocol::*;
use agentbridge_security::{load_or_create_master_key, SecretBox, SecurityError};
use agentbridge_session::{SessionError, SessionManager};
use agentbridge_storage::{now_iso, StorageError, Store};

pub use config::{expand_home, Config, CustomAgentConfig};
pub use workspace::WorkspaceGuard;

use agentbridge_adapter_acp::AcpAdapter;
use agentbridge_adapter_claude::ClaudeAdapter;
use agentbridge_adapter_codex::CodexAdapter;
use agentbridge_adapter_custom::CustomAdapter;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("security error: {0}")]
    Security(#[from] SecurityError),
    #[error("device error: {0}")]
    Device(#[from] DeviceError),
    #[error("session error: {0}")]
    Session(#[from] SessionError),
    #[error("gateway error: {0}")]
    Gateway(#[from] GatewayError),
    #[error("workspace error: {0}")]
    Workspace(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

pub struct Core {
    pub config: Config,
    pub store: Arc<Store>,
    pub secret_box: Arc<SecretBox>,
    pub devices: DeviceService,
    pub adapters: Arc<AdapterRegistry>,
    pub sessions: SessionManager,
    pub gateway: ModelGateway,
    pub workspace: WorkspaceGuard,
}

impl Core {
    /// Initialize the runtime: create data dir, load/create the master key, open
    /// and migrate the database, register adapters, recover stale sessions.
    pub async fn init(config: Config) -> Result<Arc<Core>, CoreError> {
        tokio::fs::create_dir_all(&config.data_dir).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&config.data_dir, std::fs::Permissions::from_mode(0o700));
        }

        let master = load_or_create_master_key(&config.master_key_path())?;
        let secret_box = Arc::new(SecretBox::new(&master)?);
        let store = Arc::new(Store::open(&config.db_path()).await?);
        let devices = DeviceService::new(store.clone());
        let adapters = Arc::new(build_registry(&config));
        let sessions = SessionManager::new(store.clone(), adapters.clone());
        let recovered = sessions.recover_stale().await?;
        if recovered > 0 {
            tracing::info!(target: "agentbridge::core", "marked {recovered} session(s) from a previous run as stopped");
        }
        let gateway = ModelGateway::new(store.clone(), secret_box.clone());
        let workspace = WorkspaceGuard::new(config.workspace_roots.clone())?;

        Ok(Arc::new(Core {
            config,
            store,
            secret_box,
            devices,
            adapters,
            sessions,
            gateway,
            workspace,
        }))
    }

    pub async fn server_info(&self, paired: bool) -> ServerInfo {
        let has_devices = self.devices.count_active().await.unwrap_or(0) > 0;
        ServerInfo {
            name: SERVER_NAME.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_VERSION,
            paired,
            has_devices,
            server_time: now_iso(),
            relay_url: self.config.relay_url.clone(),
        }
    }

    /// Base URL the phone uses; pairing link format: `{base}/?pair=CODE`.
    pub fn pair_url(&self, code: &str) -> String {
        format!("{}/?pair={}", self.config.resolved_public_url(), code)
    }

    pub async fn create_pairing(&self) -> Result<PairingCodeView, CoreError> {
        let created = self
            .devices
            .create_pairing_code(self.config.pairing_ttl_secs)
            .await?;
        let url = self.pair_url(&created.code);
        Ok(PairingCodeView {
            code: created.code,
            expires_at: created.expires_at,
            url: url.clone(),
            qr_svg: render_qr_svg(&url),
        })
    }

    pub async fn list_projects(&self) -> Result<Vec<Project>, CoreError> {
        Ok(self.store.list_projects().await?)
    }

    pub async fn create_project(&self, req: CreateProjectRequest) -> Result<Project, CoreError> {
        let resolved = self.workspace.resolve(&req.path, None)?;
        let meta = tokio::fs::metadata(&resolved)
            .await
            .map_err(|e| CoreError::InvalidInput(format!("{}: {e}", req.path)))?;
        if !meta.is_dir() {
            return Err(CoreError::InvalidInput(format!(
                "{} is not a directory",
                req.path
            )));
        }
        let path = resolved.to_string_lossy().to_string();
        let name = if req.name.trim().is_empty() {
            resolved
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| path.clone())
        } else {
            req.name.trim().to_string()
        };
        let project = Project {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            path,
            created_at: now_iso(),
        };
        self.store.insert_project(&project).await?;
        Ok(project)
    }

    pub async fn delete_project(&self, id: &str) -> Result<bool, CoreError> {
        Ok(self.store.delete_project(id).await?)
    }

    /// Create a session after resolving and validating its working directory.
    pub async fn create_session(&self, req: CreateSessionRequest) -> Result<SessionView, CoreError> {
        let (cwd, project_id) = if let Some(pid) = req.project_id.as_deref().filter(|s| !s.is_empty()) {
            let project = self
                .store
                .get_project(pid)
                .await?
                .ok_or_else(|| CoreError::NotFound(format!("project {pid}")))?;
            let resolved = self.workspace.resolve(&project.path, None)?;
            (resolved, Some(pid.to_string()))
        } else if let Some(c) = req.cwd.as_deref().filter(|s| !s.trim().is_empty()) {
            (self.workspace.resolve(c, None)?, None)
        } else {
            return Err(CoreError::InvalidInput(
                "either cwd or project_id is required".into(),
            ));
        };
        if !cwd.is_dir() {
            return Err(CoreError::InvalidInput(format!(
                "{} is not a directory",
                cwd.display()
            )));
        }
        let request = CreateSessionRequest {
            agent: req.agent,
            cwd: Some(cwd.to_string_lossy().to_string()),
            project_id,
            model: req.model,
            title: req.title,
        };
        Ok(self.sessions.create_session(request).await?)
    }

    /// Best-effort audit log write.
    pub async fn audit(&self, actor: Option<&str>, action: &str, detail: &str) {
        if let Err(e) = self.store.add_audit(actor, action, detail).await {
            tracing::warn!(target: "agentbridge::core", "failed to write audit entry: {e}");
        }
    }
}

/// Build the adapter registry: built-in adapters only; custom CLI agents come
/// from `config.json` / `AGENTBRIDGE_CUSTOM_AGENTS`.
pub fn build_registry(config: &Config) -> AdapterRegistry {
    let registry = AdapterRegistry::new();
    registry.register(Arc::new(CodexAdapter::new(config.codex_bin.clone())));
    registry.register(Arc::new(ClaudeAdapter::new(config.claude_bin.clone())));
    registry.register(Arc::new(
        AcpAdapter::new("acp:opencode", "OpenCode (ACP)", config.opencode_bin.clone()).with_args(&["acp"]),
    ));
    registry.register(Arc::new(
        AcpAdapter::new("acp:gemini", "Gemini CLI (ACP)", config.gemini_bin.clone())
            .with_args(&["--experimental-acp"]),
    ));
    registry.register(Arc::new(
        AcpAdapter::new("acp:qwen", "Qwen Code (ACP)", config.qwen_bin.clone())
            .with_args(&["--experimental-acp"]),
    ));
    for custom in &config.custom_agents {
        let name = custom.name.trim();
        let template = custom.template.trim();
        if name.is_empty() || template.is_empty() {
            tracing::warn!(target: "agentbridge::core", "skipping custom agent with empty name or template");
            continue;
        }
        registry.register(Arc::new(CustomAdapter::new(
            name.to_string(),
            template.to_string(),
        )));
    }
    registry
}

/// Render a QR code as an inline SVG string (white background, black modules).
pub fn render_qr_svg(text: &str) -> Option<String> {
    use qrcode::render::svg;
    use qrcode::{EcLevel, QrCode};
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M).ok()?;
    let image = code
        .render::<svg::Color>()
        .min_dimensions(200, 200)
        .quiet_zone(true)
        .dark_color(svg::Color("#0f172a"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Some(image)
}

/// Directory for runtime files: `data_dir`.
pub fn default_data_dir() -> PathBuf {
    Config::default_data_dir()
}
