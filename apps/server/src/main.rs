//! AgentBridge daemon and CLI.
//!
//! ```text
//! agentbridge-server serve      [--data-dir DIR] [--bind ADDR] [--web-dir DIR] [--workspace DIR]... [--public-url URL] [--relay-url URL]
//! agentbridge-server pair-code  [--data-dir DIR] [--ttl SECS] [--public-url URL]
//! agentbridge-server doctor     [--data-dir DIR]
//! agentbridge-server version
//! ```

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use qrcode::render::unicode::Dense1x2;
use qrcode::QrCode;

use agentbridge_api::{serve_with_shutdown, AppState};
use agentbridge_core::{Config, Core};
use agentbridge_device::DeviceService;
use agentbridge_protocol::{PROTOCOL_VERSION, SERVER_NAME};
use agentbridge_storage::Store;

#[derive(Parser, Debug)]
#[command(
    name = "agentbridge-server",
    version,
    about = "AgentBridge — self-hosted AI agent access & remote control daemon"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Start the HTTP/WebSocket daemon.
    Serve {
        /// Data directory (SQLite DB, master key, config.json). Default: ~/.agentbridge
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Listen address, e.g. 127.0.0.1:8642
        #[arg(long)]
        bind: Option<String>,
        /// Directory of the compiled web client (index.html + assets)
        #[arg(long)]
        web_dir: Option<PathBuf>,
        /// Allowed workspace root (repeatable). Overrides config.
        #[arg(long = "workspace")]
        workspaces: Vec<PathBuf>,
        /// Public base URL used for pairing links and QR codes
        #[arg(long)]
        public_url: Option<String>,
        /// Relay URL advertised to clients
        #[arg(long)]
        relay_url: Option<String>,
        /// Disable in-memory rate limiting (not recommended)
        #[arg(long)]
        no_rate_limit: bool,
    },
    /// Generate a one-time pairing code (valid while the server is running).
    PairCode {
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Override code lifetime in seconds
        #[arg(long)]
        ttl: Option<i64>,
        /// Public base URL used in the pairing link
        #[arg(long)]
        public_url: Option<String>,
    },
    /// Check the installation: data dir, database, workspace roots, agent CLIs.
    Doctor {
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Print version information.
    Version,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,agentbridge=debug")),
        )
        .with_target(false)
        .compact()
        .init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Serve {
            data_dir,
            bind,
            web_dir,
            workspaces,
            public_url,
            relay_url,
            no_rate_limit,
        } => {
            serve(
                data_dir,
                bind,
                web_dir,
                workspaces,
                public_url,
                relay_url,
                no_rate_limit,
            )
            .await
        }
        Commands::PairCode {
            data_dir,
            ttl,
            public_url,
        } => pair_code(data_dir, ttl, public_url).await,
        Commands::Doctor { data_dir } => doctor(data_dir).await,
        Commands::Version => {
            println!(
                "{SERVER_NAME} {} (protocol v{PROTOCOL_VERSION})",
                env!("CARGO_PKG_VERSION")
            );
            Ok(())
        }
    }
}

fn load_config(data_dir: Option<PathBuf>) -> Config {
    match data_dir {
        Some(dir) => Config::load_from(dir),
        None => Config::load(),
    }
}

async fn serve(
    data_dir: Option<PathBuf>,
    bind: Option<String>,
    web_dir: Option<PathBuf>,
    workspaces: Vec<PathBuf>,
    public_url: Option<String>,
    relay_url: Option<String>,
    no_rate_limit: bool,
) -> Result<()> {
    let mut config = load_config(data_dir);
    if let Some(b) = bind {
        config.bind = b;
    }
    if let Some(w) = web_dir {
        config.web_dir = Some(w);
    }
    if !workspaces.is_empty() {
        config.workspace_roots = workspaces.iter().map(|p| expand(p.as_path())).collect();
    }
    if let Some(u) = public_url {
        config.public_url = Some(u);
    }
    if let Some(u) = relay_url {
        config.relay_url = Some(u);
    }
    if no_rate_limit {
        config.rate_limit = false;
    }

    let core = Core::init(config.clone())
        .await
        .context("failed to initialize AgentBridge core")?;

    let listener = tokio::net::TcpListener::bind(&config.bind)
        .await
        .with_context(|| format!("failed to bind {}", config.bind))?;
    let local_addr = listener.local_addr()?;

    // If bound to an ephemeral port and no public URL is configured, advertise the real address.
    if config.public_url.is_none() && config.bind.ends_with(":0") {
        config.public_url = Some(format!("http://{local_addr}"));
    }

    println!(
        "{SERVER_NAME} {} (protocol v{PROTOCOL_VERSION})",
        env!("CARGO_PKG_VERSION")
    );
    println!("  data dir       : {}", config.data_dir.display());
    println!("  listening on   : http://{local_addr}");
    println!("  public url     : {}", config.resolved_public_url());
    println!("  workspace roots: {}", core.workspace.roots().join(", "));
    match &config.web_dir {
        Some(dir) if dir.join("index.html").is_file() => println!("  web client     : {}", dir.display()),
        Some(dir) => println!(
            "  web client     : {} (index.html missing — run scripts/build-web.sh)",
            dir.display()
        ),
        None => println!("  web client     : not configured (API only)"),
    }
    if let Some(relay) = &config.relay_url {
        println!("  relay url      : {relay}");
    }

    // First run: no paired devices yet → create a pairing code right away.
    if core.devices.count_active().await.unwrap_or(0) == 0 {
        let pairing = core
            .create_pairing()
            .await
            .context("failed to create initial pairing code")?;
        println!("\nNo devices are paired yet. Scan the QR code with your phone or open the link:\n");
        print_pairing(&pairing.code, &pairing.url, &pairing.expires_at);
        println!(
            "\nThis code is single-use and expires at {} (local time of the server clock).\n",
            pairing.expires_at
        );
    }

    let state = AppState::new(core);
    serve_with_shutdown(state, listener, shutdown_signal())
        .await
        .context("server error")?;
    tracing::info!("server stopped");
    Ok(())
}

fn expand(p: &Path) -> PathBuf {
    agentbridge_core::expand_home(&p.to_string_lossy())
}

async fn pair_code(data_dir: Option<PathBuf>, ttl: Option<i64>, public_url: Option<String>) -> Result<()> {
    let mut config = load_config(data_dir);
    if let Some(u) = public_url {
        config.public_url = Some(u);
    }
    if let Some(t) = ttl {
        config.pairing_ttl_secs = t.clamp(60, 86_400);
    }
    if !config.data_dir.exists() {
        anyhow::bail!(
            "data directory {} does not exist — start the server once (`agentbridge-server serve`) first",
            config.data_dir.display()
        );
    }
    let store = Store::open(&config.db_path())
        .await
        .context("failed to open database")?;
    let devices = DeviceService::new(std::sync::Arc::new(store));
    let created = devices
        .create_pairing_code(config.pairing_ttl_secs)
        .await
        .context("failed to create pairing code")?;
    let url = format!("{}/?pair={}", config.resolved_public_url(), created.code);
    println!("Pairing code (single-use, expires {}):\n", created.expires_at);
    print_pairing(&created.code, &url, &created.expires_at);
    Ok(())
}

fn print_pairing(code: &str, url: &str, expires_at: &str) {
    println!("  code : {code}");
    println!("  url  : {url}");
    println!("  expires: {expires_at}");
    match QrCode::new(url.as_bytes()) {
        Ok(qr) => {
            let art = qr
                .render::<Dense1x2>()
                .dark_color(Dense1x2::Light)
                .light_color(Dense1x2::Dark)
                .quiet_zone(true)
                .module_dimensions(1, 1)
                .build();
            println!("\n{art}");
        }
        Err(e) => eprintln!("(could not render QR code: {e})"),
    }
}

async fn doctor(data_dir: Option<PathBuf>) -> Result<()> {
    let config = load_config(data_dir);
    println!("{SERVER_NAME} doctor");
    println!(
        "  version        : {} (protocol v{PROTOCOL_VERSION})",
        env!("CARGO_PKG_VERSION")
    );
    println!("  data dir       : {}", config.data_dir.display());

    let mut ok = true;

    // Data dir
    match tokio::fs::create_dir_all(&config.data_dir).await {
        Ok(_) => println!("  [ok] data dir is writable"),
        Err(e) => {
            ok = false;
            println!("  [!!] data dir not writable: {e}");
        }
    }

    // Master key
    if config.master_key_path().exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(config.master_key_path()) {
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o077 != 0 {
                    println!("  [!!] master.key permissions are {mode:o} (expected 600)");
                } else {
                    println!("  [ok] master.key present (mode 600)");
                }
            }
        }
        #[cfg(not(unix))]
        println!("  [ok] master.key present");
    } else {
        println!("  [--] master.key not created yet (will be generated on first `serve`)");
    }

    // Database
    match Store::open(&config.db_path()).await {
        Ok(store) => {
            let sessions = store.list_sessions().await.map(|v| v.len()).unwrap_or(0);
            let devices = store.count_devices().await.unwrap_or(0);
            let providers = store.list_providers().await.map(|v| v.len()).unwrap_or(0);
            println!(
                "  [ok] database open: {devices} device(s), {sessions} session(s), {providers} provider(s)"
            );
        }
        Err(e) => {
            ok = false;
            println!("  [!!] cannot open database: {e}");
        }
    }

    // Workspace roots
    for root in &config.workspace_roots {
        let expanded = expand(root);
        if expanded.is_dir() {
            println!("  [ok] workspace root {}", expanded.display());
        } else {
            ok = false;
            println!("  [!!] workspace root missing: {}", expanded.display());
        }
    }

    // Agents
    match Core::init(config.clone()).await {
        Ok(core) => {
            println!("  agents:");
            for probe in core.adapters.probe_all().await {
                let mark = if probe.available { "ok" } else { "--" };
                println!(
                    "    [{mark}] {:<28} kind={:<16} version={}",
                    probe.name,
                    probe.kind,
                    probe.version.as_deref().unwrap_or("unknown")
                );
                if let Some(note) = &probe.note {
                    println!("         note: {note}");
                }
            }
        }
        Err(e) => {
            ok = false;
            println!("  [!!] core initialization failed: {e}");
        }
    }

    if let Some(web) = &config.web_dir {
        if web.join("index.html").is_file() {
            println!("  [ok] web client present: {}", web.display());
        } else {
            println!("  [--] web client not built at {}", web.display());
        }
    }

    // Relay hint
    println!("  note: for remote access expose the server behind HTTPS/WSS (reverse proxy) or an agentbridge-relay instance.");

    tokio::time::sleep(Duration::from_millis(10)).await;
    if ok {
        println!("\nAll required checks passed.");
        Ok(())
    } else {
        anyhow::bail!("doctor found problems (see [!!] lines above)");
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received");
}

#[allow(dead_code)]
fn _assert_addr(_: SocketAddr) {}
