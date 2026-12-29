//! Configuration model: defaults ← `<data_dir>/config.json` ← environment variables.
//!
//! | Field | JSON key | Environment variable | Default |
//! |---|---|---|---|
//! | data dir | — | `AGENTBRIDGE_DATA_DIR` | `~/.agentbridge` |
//! | bind addr | `bind` | `AGENTBRIDGE_BIND` | `127.0.0.1:8642` |
//! | public URL | `public_url` | `AGENTBRIDGE_PUBLIC_URL` | derived from bind |
//! | workspace roots | `workspace_roots` | `AGENTBRIDGE_WORKSPACE_ROOTS` (`:`-separated) | home dir |
//! | web dist dir | `web_dir` | `AGENTBRIDGE_WEB_DIR` | none |
//! | pairing TTL (s) | `pairing_ttl_secs` | `AGENTBRIDGE_PAIRING_TTL` | 600 |
//! | rate limiting | `rate_limit` | `AGENTBRIDGE_RATE_LIMIT` (`0`/`false`) | on |
//! | trust proxy headers | `trust_proxy` | `AGENTBRIDGE_TRUST_PROXY` (`1`/`true`) | off |
//! | agent binaries | `codex_bin`, `claude_bin`, `opencode_bin`, `gemini_bin`, `qwen_bin` | `AGENTBRIDGE_CODEX_BIN`, … | `codex`, `claude`, `opencode`, `gemini`, `qwen` |
//! | custom agents | `custom_agents` | `AGENTBRIDGE_CUSTOM_AGENTS` (JSON array) | none |
//! | max file size | `max_file_bytes` | — | 512 KiB |

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomAgentConfig {
    pub name: String,
    pub template: String,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub bind: String,
    pub public_url: Option<String>,
    pub relay_url: Option<String>,
    pub workspace_roots: Vec<PathBuf>,
    pub web_dir: Option<PathBuf>,
    pub pairing_ttl_secs: i64,
    pub rate_limit: bool,
    /// Honor `X-Forwarded-For` / `X-Real-IP` for unauthenticated rate-limit
    /// keys. Off by default: clients can spoof these headers unless a trusted
    /// reverse proxy overwrites them.
    pub trust_proxy: bool,
    pub codex_bin: String,
    pub claude_bin: String,
    pub opencode_bin: String,
    pub gemini_bin: String,
    pub qwen_bin: String,
    pub custom_agents: Vec<CustomAgentConfig>,
    pub max_file_bytes: usize,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FileConfig {
    bind: Option<String>,
    public_url: Option<String>,
    relay_url: Option<String>,
    workspace_roots: Option<Vec<String>>,
    web_dir: Option<String>,
    pairing_ttl_secs: Option<i64>,
    rate_limit: Option<bool>,
    trust_proxy: Option<bool>,
    codex_bin: Option<String>,
    claude_bin: Option<String>,
    opencode_bin: Option<String>,
    gemini_bin: Option<String>,
    qwen_bin: Option<String>,
    custom_agents: Option<Vec<CustomAgentConfig>>,
    max_file_bytes: Option<usize>,
}

pub const DEFAULT_BIND: &str = "127.0.0.1:8642";
pub const DEFAULT_PAIRING_TTL_SECS: i64 = 600;
pub const DEFAULT_MAX_FILE_BYTES: usize = 512 * 1024;

impl Config {
    pub fn default_data_dir() -> PathBuf {
        if let Some(dir) = std::env::var_os("AGENTBRIDGE_DATA_DIR").filter(|v| !v.is_empty()) {
            return PathBuf::from(dir);
        }
        home_dir().join(".agentbridge")
    }

    /// Load configuration for the default data dir (env or `~/.agentbridge`).
    pub fn load() -> Self {
        Self::load_from(Self::default_data_dir())
    }

    /// Load configuration rooted at `data_dir`.
    pub fn load_from(data_dir: PathBuf) -> Self {
        let home = home_dir();
        let mut cfg = Config {
            data_dir: data_dir.clone(),
            bind: DEFAULT_BIND.to_string(),
            public_url: None,
            relay_url: None,
            workspace_roots: vec![home.clone()],
            web_dir: None,
            pairing_ttl_secs: DEFAULT_PAIRING_TTL_SECS,
            rate_limit: true,
            trust_proxy: false,
            codex_bin: "codex".into(),
            claude_bin: "claude".into(),
            opencode_bin: "opencode".into(),
            gemini_bin: "gemini".into(),
            qwen_bin: "qwen".into(),
            custom_agents: Vec::new(),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        };

        // 1) config.json (optional, all keys optional)
        let path = data_dir.join("config.json");
        if let Ok(text) = std::fs::read_to_string(&path) {
            match serde_json::from_str::<FileConfig>(&text) {
                Ok(f) => {
                    if let Some(v) = f.bind {
                        cfg.bind = v;
                    }
                    if let Some(v) = f.public_url {
                        cfg.public_url = non_empty(v);
                    }
                    if let Some(v) = f.relay_url {
                        cfg.relay_url = non_empty(v);
                    }
                    if let Some(v) = f.workspace_roots {
                        let roots: Vec<PathBuf> = v
                            .into_iter()
                            .filter(|s| !s.trim().is_empty())
                            .map(|s| expand_home(&s))
                            .collect();
                        if !roots.is_empty() {
                            cfg.workspace_roots = roots;
                        }
                    }
                    if let Some(v) = f.web_dir {
                        cfg.web_dir = non_empty(v).map(|s| expand_home(&s));
                    }
                    if let Some(v) = f.pairing_ttl_secs {
                        cfg.pairing_ttl_secs = v.clamp(60, 86_400);
                    }
                    if let Some(v) = f.rate_limit {
                        cfg.rate_limit = v;
                    }
                    if let Some(v) = f.trust_proxy {
                        cfg.trust_proxy = v;
                    }
                    if let Some(v) = f.codex_bin {
                        cfg.codex_bin = v;
                    }
                    if let Some(v) = f.claude_bin {
                        cfg.claude_bin = v;
                    }
                    if let Some(v) = f.opencode_bin {
                        cfg.opencode_bin = v;
                    }
                    if let Some(v) = f.gemini_bin {
                        cfg.gemini_bin = v;
                    }
                    if let Some(v) = f.qwen_bin {
                        cfg.qwen_bin = v;
                    }
                    if let Some(v) = f.custom_agents {
                        cfg.custom_agents = v;
                    }
                    if let Some(v) = f.max_file_bytes {
                        cfg.max_file_bytes = v.clamp(1024, 8 * 1024 * 1024);
                    }
                }
                Err(e) => {
                    tracing::warn!(target: "agentbridge::config", "ignoring invalid {}: {e}", path.display());
                }
            }
        }

        // 2) environment overrides
        if let Some(v) = env_non_empty("AGENTBRIDGE_BIND") {
            cfg.bind = v;
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_PUBLIC_URL") {
            cfg.public_url = Some(v);
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_RELAY_URL") {
            cfg.relay_url = Some(v);
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_WORKSPACE_ROOTS") {
            let roots: Vec<PathBuf> = std::env::split_paths(&v)
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| expand_home(&p.to_string_lossy()))
                .collect();
            if !roots.is_empty() {
                cfg.workspace_roots = roots;
            }
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_WEB_DIR") {
            cfg.web_dir = Some(expand_home(&v));
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_PAIRING_TTL") {
            if let Ok(n) = v.parse::<i64>() {
                cfg.pairing_ttl_secs = n.clamp(60, 86_400);
            }
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_RATE_LIMIT") {
            cfg.rate_limit = !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no");
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_TRUST_PROXY") {
            cfg.trust_proxy = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_CODEX_BIN") {
            cfg.codex_bin = v;
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_CLAUDE_BIN") {
            cfg.claude_bin = v;
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_OPENCODE_BIN") {
            cfg.opencode_bin = v;
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_GEMINI_BIN") {
            cfg.gemini_bin = v;
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_QWEN_BIN") {
            cfg.qwen_bin = v;
        }
        if let Some(v) = env_non_empty("AGENTBRIDGE_CUSTOM_AGENTS") {
            match serde_json::from_str::<Vec<CustomAgentConfig>>(&v) {
                Ok(list) => cfg.custom_agents = list,
                Err(e) => {
                    tracing::warn!(target: "agentbridge::config", "ignoring invalid AGENTBRIDGE_CUSTOM_AGENTS: {e}")
                }
            }
        }
        cfg
    }

    /// Minimal config for programmatic use (tests, embedded): bind to loopback with an
    /// ephemeral port, workspace root = `data_dir`, no custom agents.
    pub fn for_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        Config {
            data_dir,
            bind: "127.0.0.1:0".into(),
            public_url: None,
            relay_url: None,
            workspace_roots: Vec::new(),
            web_dir: None,
            pairing_ttl_secs: DEFAULT_PAIRING_TTL_SECS,
            rate_limit: false,
            trust_proxy: false,
            codex_bin: "codex".into(),
            claude_bin: "claude".into(),
            opencode_bin: "opencode".into(),
            gemini_bin: "gemini".into(),
            qwen_bin: "qwen".into(),
            custom_agents: Vec::new(),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }

    pub fn with_workspace_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.workspace_roots = roots;
        self
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("agentbridge.db")
    }

    pub fn master_key_path(&self) -> PathBuf {
        self.data_dir.join("master.key")
    }

    /// Advertised base URL used to build pairing links / QR codes.
    pub fn resolved_public_url(&self) -> String {
        match &self.public_url {
            Some(u) => u.trim_end_matches('/').to_string(),
            None => format!("http://{}", self.bind),
        }
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn non_empty(v: String) -> Option<String> {
    let t = v.trim().to_string();
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn expand_home(input: &str) -> PathBuf {
    if input == "~" {
        return home_dir();
    }
    if let Some(rest) = input.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    Path::new(input).to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_file_overrides() {
        let dir = std::env::temp_dir().join(format!("ab-config-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"bind":"0.0.0.0:9000","pairing_ttl_secs":300,"workspace_roots":["/tmp"],"custom_agents":[{"name":"echo","template":"echo {prompt}"}]}"#,
        )
        .unwrap();
        let cfg = Config::load_from(dir.clone());
        assert_eq!(cfg.bind, "0.0.0.0:9000");
        assert_eq!(cfg.pairing_ttl_secs, 300);
        assert_eq!(cfg.workspace_roots, vec![PathBuf::from("/tmp")]);
        assert_eq!(cfg.custom_agents.len(), 1);
        assert_eq!(cfg.custom_agents[0].name, "echo");
        assert_eq!(cfg.resolved_public_url(), "http://0.0.0.0:9000");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn public_url_wins() {
        let mut cfg = Config::for_data_dir("/tmp/ab");
        cfg.public_url = Some("https://bridge.example.com/".into());
        assert_eq!(cfg.resolved_public_url(), "https://bridge.example.com");
    }
}
