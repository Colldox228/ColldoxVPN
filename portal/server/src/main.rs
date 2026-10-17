//! `nyqorix-portal` — the Nyqorix VPN portal service (Telegram bot, website,
//! personal cabinet, admin panel). docs/PORTAL_DESIGN.md §3, §11.
//!
//! ```text
//! nyqorix-portal --config /etc/nyqorix/portal.toml run           # the service (systemd)
//! nyqorix-portal --config /etc/nyqorix/portal.toml init [--owner ID]
//! nyqorix-portal --config /etc/nyqorix/portal.toml check-config
//! nyqorix-portal --config /etc/nyqorix/portal.toml add-owner <tg_id>
//! nyqorix-portal --config /etc/nyqorix/portal.toml login-link <tg_id> [--admin]
//! ```

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use nyqorix_portal::ops;
use nyqorix_portal_core::config::BotMode;
use nyqorix_portal_core::{PortalApp, PortalConfig};

#[derive(Parser)]
#[command(
    name = "nyqorix-portal",
    version,
    about = "Nyqorix VPN portal: Telegram bot, website, personal cabinet, admin panel"
)]
struct Cli {
    /// Configuration file.
    #[arg(long, global = true, default_value = "/etc/nyqorix/portal.toml")]
    config: PathBuf,
    /// Log as JSON lines (stderr).
    #[arg(long, global = true)]
    log_json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the service: HTTP server, Telegram bot, scheduler (until SIGTERM/SIGINT).
    Run,
    /// Create or migrate the database and register the owners (idempotent).
    Init {
        /// Also add this Telegram id to telegram.owners (repeatable).
        #[arg(long = "owner", value_name = "TG_ID")]
        owners: Vec<i64>,
    },
    /// Check the configuration and the secret files (no network access).
    CheckConfig,
    /// Add a Telegram id to telegram.owners (full admin rights); restart the service after it.
    AddOwner {
        #[arg(value_name = "TG_ID")]
        tg_id: i64,
    },
    /// Print a one-time sign-in link (valid 10 minutes) for a user.
    LoginLink {
        #[arg(value_name = "TG_ID")]
        tg_id: i64,
        /// Link to the admin panel (owners and admins only).
        #[arg(long)]
        admin: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Logs: stderr, no secrets (tokens and profiles are never logged); the
    // HTTP client crates stay quiet unless asked (RUST_LOG).
    nyqorix_common::logging::init(
        "info,hyper=warn,hyper_util=warn,rustls=warn,h2=warn",
        cli.log_json,
    );
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("Ошибка: tokio runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(dispatch(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Ошибка: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn dispatch(cli: Cli) -> Result<()> {
    let path = cli.config.as_path();
    match cli.cmd {
        Cmd::Run => run(path).await,
        Cmd::Init { owners } => {
            let r = ops::init(path, &owners).await?;
            for o in &r.owners_added {
                println!("владелец {o} добавлен в {}", path.display());
            }
            for o in &r.owners_registered {
                println!("владелец {o} зарегистрирован");
            }
            println!(
                "база данных готова: {} (схема v{})",
                r.database.display(),
                r.schema_version
            );
            if !r.owners_added.is_empty() {
                println!(
                    "перезапустите службу, если она работает: systemctl restart nyqorix-portal"
                );
            }
            Ok(())
        }
        Cmd::CheckConfig => {
            for line in ops::check_config(path)? {
                println!("{line}");
            }
            println!("конфигурация в порядке");
            Ok(())
        }
        Cmd::AddOwner { tg_id } => {
            if ops::add_owner_to_file(path, tg_id)? {
                println!("владелец {tg_id} добавлен в {}", path.display());
            } else {
                println!("{tg_id} уже владелец");
            }
            let config = PortalConfig::load(path)?;
            if config.database.exists() {
                let portal = ops::open_offline(&config)?;
                ops::ensure_owner_user(&portal, tg_id).await?;
            }
            println!("перезапустите службу: systemctl restart nyqorix-portal");
            Ok(())
        }
        Cmd::LoginLink { tg_id, admin } => {
            let config = PortalConfig::load(path)?;
            let portal = ops::open_offline(&config)?;
            let url = ops::login_link(&portal, tg_id, admin).await?;
            println!("{url}");
            eprintln!("Ссылка одноразовая и действует 10 минут. Не пересылайте её.");
            if !config.has_public_site() {
                let port = config.listen.port();
                eprintln!(
                    "Сайт доступен только на сервере: откройте туннель ssh -L {port}:127.0.0.1:{port} <пользователь>@<сервер> и откройте ссылку в браузере."
                );
            }
            Ok(())
        }
    }
}

async fn run(path: &Path) -> Result<()> {
    let config = PortalConfig::load(path)?;
    if ops::effective_uid() == Some(0) {
        tracing::warn!(
            "running as root: the service is meant to run as the nyqorix-portal user (systemd unit)"
        );
    }
    let listen = config.listen;
    let app = PortalApp::from_config(config).await?;
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("cannot listen on {listen} (port busy?)"))?;
    if !listen.ip().is_loopback() {
        tracing::warn!(%listen, "listening on a non-loopback address: put the site behind Caddy or a firewall");
    }
    let cfg = &app.config;
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        %listen,
        site = if cfg.has_public_site() { cfg.public_url.as_str() } else { "local only" },
        bot = %format!("@{}", app.bot_username),
        mode = match cfg.telegram.mode { BotMode::Polling => "polling", BotMode::Webhook => "webhook" },
        owners = cfg.telegram.owners.len(),
        cryptobot = app.cryptobot.is_some(),
        "portal running"
    );
    let running = nyqorix_portal::start(app, listener).await?;
    let stop = running.stop_handle();
    tokio::spawn(async move {
        match nyqorix_portal::stop_signal().await {
            Ok(()) => stop.stop(),
            Err(e) => tracing::error!(error = %e, "cannot install signal handlers"),
        }
    });
    let res = running.wait().await;
    tracing::info!("portal stopped");
    res
}
