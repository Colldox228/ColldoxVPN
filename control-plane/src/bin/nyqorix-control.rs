//! Nyqorix VPN control plane server.
//!
//! ```text
//! nyqorix-control init --config /etc/nyqorix/control.toml   # create DB and API tokens
//! nyqorix-control run  --config /etc/nyqorix/control.toml
//! ```

use std::net::SocketAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use nyqorix_control::config::Config;
use nyqorix_control::http::{admin_router, node_router, App};
use nyqorix_control::service::{new_token, Service};
use nyqorix_control::store::SqliteStore;
use tracing::{info, warn};

#[derive(Parser)]
#[command(name = "nyqorix-control", version, about = "Nyqorix VPN control plane")]
struct Cli {
    #[arg(long, global = true, default_value = "/etc/nyqorix/control.toml")]
    config: PathBuf,
    #[arg(long, global = true)]
    log_json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create the database and the token files (admin; portal if
    /// `portal_token_file` is set) if missing (idempotent).
    Init,
    Run,
}

fn read_token(path: &Path, label: &str) -> Result<String> {
    let meta = std::fs::metadata(path).with_context(|| {
        format!(
            "{label} token {} not found (run `nyqorix-control init`)",
            path.display()
        )
    })?;
    if meta.permissions().mode() & 0o077 != 0 {
        bail!(
            "{} is accessible by other users; run: chmod 600 {}",
            path.display(),
            path.display()
        );
    }
    let t = std::fs::read_to_string(path)?.trim().to_string();
    if t.len() < 32 {
        bail!("{label} token in {} is too short", path.display());
    }
    Ok(t)
}

/// Creates a token file (256-bit random token, mode 0600) unless it exists.
fn ensure_token_file(path: &Path, label: &str) -> Result<()> {
    if path.exists() {
        println!("{label} token already exists: {}", path.display());
        return Ok(());
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    use std::io::Write;
    writeln!(f, "{}", new_token())?;
    println!("{label} token created: {}", path.display());
    Ok(())
}

async fn shutdown() {
    let mut term =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
    tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    nyqorix_common::logging::init("info", cli.log_json);
    let cfg = Config::load(&cli.config)?;
    match cli.cmd {
        Cmd::Init => {
            SqliteStore::open(&cfg.database)?;
            std::fs::set_permissions(&cfg.database, std::fs::Permissions::from_mode(0o600))?;
            ensure_token_file(&cfg.admin_token_file, "admin")?;
            if let Some(p) = &cfg.portal_token_file {
                ensure_token_file(p, "portal")?;
            }
            println!("database ready: {}", cfg.database.display());
        }
        Cmd::Run => {
            let token = read_token(&cfg.admin_token_file, "admin")?;
            let portal_token = match &cfg.portal_token_file {
                Some(p) => Some(read_token(p, "portal")?),
                None => None,
            };
            if portal_token.as_deref() == Some(token.as_str()) {
                bail!("the portal token must differ from the admin token");
            }
            let store = SqliteStore::open(&cfg.database)?;
            for (name, addr) in [("admin", cfg.admin_listen), ("node", cfg.node_listen)] {
                if !addr.ip().is_loopback() {
                    warn!(%addr, "{name} API is not bound to localhost — make sure a firewall restricts it");
                }
            }
            let mut app = App::new(
                Service {
                    store: Box::new(store),
                    cfg: cfg.clone(),
                },
                &token,
            );
            if let Some(t) = &portal_token {
                app = app.with_portal_token(t);
                info!("portal token enabled (audited as \"portal\")");
            }
            let app = Arc::new(app);
            let admin = tokio::net::TcpListener::bind(cfg.admin_listen)
                .await
                .context("binding admin API")?;
            let node = tokio::net::TcpListener::bind(cfg.node_listen)
                .await
                .context("binding node API")?;
            info!(admin = %cfg.admin_listen, node = %cfg.node_listen, "control plane running");
            let a = axum::serve(
                admin,
                admin_router(app.clone()).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown());
            let n = axum::serve(
                node,
                node_router(app.clone()).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown());
            let (ra, rn) = tokio::join!(a, n);
            ra?;
            rn?;
            info!("control plane stopped");
        }
    }
    Ok(())
}
