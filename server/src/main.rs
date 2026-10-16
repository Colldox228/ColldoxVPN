//! Nyqorix VPN node (VPN server engine).
//!
//! ```text
//! nyqorix-node run       --config /etc/nyqorix/node.toml
//! nyqorix-node init-keys --config …   # create keys if missing (never overwrites)
//! nyqorix-node identity  --config … [--json]
//! nyqorix-node firewall  --config … [--apply|--check]   # print/validate/apply nft rules
//! nyqorix-node teardown  --config …   # remove interfaces and the nft table
//! ```

mod config;
mod keys;
mod nft;
mod registry;
mod services;
mod sync;
mod wg;

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use clap::{Parser, Subcommand};
use nqx_transport::{Identity, NqxServer, QuicParams, ServerSettings};
use nyqorix_common::api::{NodeHealth, NodeReport, ServerInfo, SessionReport};
use nyqorix_common::tun::TunConfig;
use tracing::{error, info, warn};

use crate::config::Config;
use crate::registry::Registry;

#[derive(Parser)]
#[command(name = "nyqorix-node", version, about = "Nyqorix VPN server engine")]
struct Cli {
    #[arg(long, global = true, default_value = "/etc/nyqorix/node.toml")]
    config: PathBuf,
    #[arg(long, global = true)]
    log_json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    Run,
    InitKeys,
    Identity {
        #[arg(long)]
        json: bool,
    },
    Firewall {
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        check: bool,
    },
    Teardown,
    CheckConfig,
}

struct Node {
    cfg: Config,
    registry: Arc<Registry>,
    nqx: Option<NqxServer<tun_rs::AsyncDevice>>,
    wg: Option<wg::Wg>,
    info: ServerInfo,
    started: Instant,
    last_sync_ok: Mutex<Option<Instant>>,
    sync_failures: AtomicU64,
    warnings: Mutex<Vec<String>>,
    wg_peers_applied: AtomicU64,
}

fn server_info(cfg: &Config, keys: &keys::NodeKeys, nqx_pin: Option<String>) -> ServerInfo {
    ServerInfo {
        wg_port: cfg.wireguard.enabled.then_some(cfg.wireguard.listen_port),
        wg_public_key: cfg.wireguard.enabled.then(|| keys.wg_public()),
        wg_alt_ports: cfg.wireguard.alt_ports.clone(),
        wg_ipv4: cfg.wireguard.enabled.then_some(cfg.wireguard.ipv4),
        wg_ipv6: cfg.wireguard.ipv6.filter(|_| cfg.wireguard.enabled),
        wg_mtu: cfg.wireguard.enabled.then_some(cfg.wireguard.mtu),
        nqx_quic_port: cfg.nqx.enabled.then_some(cfg.nqx.listen.port()),
        nqx_tls_port: cfg
            .nqx
            .tcp_listen
            .filter(|_| cfg.nqx.enabled)
            .map(|a| a.port()),
        nqx_pins: nqx_pin.into_iter().collect(),
        public_ips: cfg.network.public_ips.clone(),
        node_version: env!("CARGO_PKG_VERSION").into(),
        nqx_revision_min: nqx_proto::consts::REVISION_MIN,
        nqx_revision_max: nqx_proto::consts::REVISION_MAX,
    }
}

impl Node {
    /// Applies the registry's current state to WireGuard and NQX: peers of
    /// devices without access (revoked or suspended) are removed, and their
    /// live NQX sessions closed with `DEVICE_REVOKED` / `SUBSCRIPTION_INACTIVE`.
    fn apply_state(&self, lost_access: &[registry::LostAccess]) {
        if let Some(wg) = &self.wg {
            let peers = self
                .registry
                .wg_peers(self.cfg.wireguard.ipv4, self.cfg.wireguard.ipv6);
            match wg.apply(&peers) {
                Ok((set, removed)) => {
                    self.wg_peers_applied
                        .store(peers.len() as u64, Ordering::Relaxed);
                    if set + removed > 0 {
                        info!(set, removed, total = peers.len(), "WireGuard peers updated");
                    }
                }
                Err(e) => error!(error = %e, "applying WireGuard peers failed"),
            }
        }
        if let Some(nqx) = &self.nqx {
            registry::close_sessions(nqx, lost_access);
        }
    }

    fn report(&self) -> NodeReport {
        let mut sessions = Vec::new();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let Some(wg) = &self.wg {
            if let Ok(peers) = wg.dump() {
                let state = self.registry.state();
                for p in peers {
                    // A WireGuard peer is "connected" if it completed a handshake recently.
                    if p.latest_handshake == 0 || now.saturating_sub(p.latest_handshake) > 180 {
                        continue;
                    }
                    if let Some(d) = state
                        .devices
                        .iter()
                        .find(|d| d.wg_public_key.to_base64() == p.public_key)
                    {
                        sessions.push(SessionReport {
                            device_id: d.id.clone(),
                            transport: "wireguard".into(),
                            rx_bytes: p.rx,
                            tx_bytes: p.tx,
                            age_s: now.saturating_sub(p.latest_handshake),
                            rtt_ms: None,
                        });
                    }
                }
            }
        }
        if let Some(nqx) = &self.nqx {
            for s in nqx.sessions() {
                sessions.push(SessionReport {
                    device_id: s.device_id,
                    transport: s.transport.into(),
                    rx_bytes: s.rx_bytes,
                    tx_bytes: s.tx_bytes,
                    age_s: s.age.as_secs(),
                    rtt_ms: Some(s.rtt.as_millis().min(u128::from(u32::MAX)) as u32),
                });
            }
        }
        let mut warnings = self.warnings.lock().unwrap().clone();
        if self.sync_failures.load(Ordering::Relaxed) > 0 {
            warnings.push(format!(
                "control plane unreachable ({} consecutive failures)",
                self.sync_failures.load(Ordering::Relaxed)
            ));
        }
        NodeReport {
            server_id: self.cfg.server_id.clone(),
            applied_revision: self.registry.revision(),
            uptime_s: self.started.elapsed().as_secs(),
            info: self.info.clone(),
            sessions,
            health: NodeHealth {
                wireguard: self.wg.as_ref().map(|w| {
                    if w.exists() {
                        "ok".into()
                    } else {
                        "interface missing".into()
                    }
                }),
                nqx: self.nqx.as_ref().map(|_| "ok".into()),
                firewall: Some(if self.cfg.firewall.manage {
                    "managed".into()
                } else {
                    "unmanaged".into()
                }),
                warnings,
            },
        }
    }
}

async fn sync_loop(node: Arc<Node>) {
    let client = match sync::ControlClient::new(&node.cfg.control.url, &node.cfg.control.token_file)
    {
        Ok(c) => c,
        Err(e) => {
            error!(error = %e, "control plane client not configured; serving cached state only");
            node.warnings
                .lock()
                .unwrap()
                .push(format!("control plane: {e}"));
            return;
        }
    };
    let interval = Duration::from_secs(node.cfg.control.poll_interval_s.max(1));
    loop {
        match client.get_state(node.registry.revision()).await {
            Ok(Some(state)) => {
                if state.server_id != node.cfg.server_id {
                    error!(expected = %node.cfg.server_id, got = %state.server_id, "state is for another server; ignoring");
                } else if let Some(changes) = node.registry.replace(state.clone()) {
                    info!(
                        revision = state.revision,
                        devices = changes.total,
                        active = changes.active,
                        "applying new state"
                    );
                    node.apply_state(&changes.lost_access);
                    if let Err(e) = sync::save_cache(&node.cfg.state_dir, &state) {
                        warn!(error = %e, "could not cache state");
                    }
                }
                node.sync_failures.store(0, Ordering::Relaxed);
                *node.last_sync_ok.lock().unwrap() = Some(Instant::now());
            }
            Ok(None) => {
                node.sync_failures.store(0, Ordering::Relaxed);
                *node.last_sync_ok.lock().unwrap() = Some(Instant::now());
            }
            Err(e) => {
                let n = node.sync_failures.fetch_add(1, Ordering::Relaxed) + 1;
                // Log the first failure and then every 60th to avoid log floods.
                if n == 1 || n % 60 == 0 {
                    warn!(error = %e, failures = n, "control plane sync failed; serving cached state");
                }
            }
        }
        if node.sync_failures.load(Ordering::Relaxed) == 0 {
            if let Err(e) = client.report(&node.report()).await {
                warn!(error = %e, "report failed");
            }
        }
        // ±20 % jitter so many nodes do not poll in lockstep.
        let jitter = 0.8 + rand::random::<f64>() * 0.4;
        tokio::time::sleep(interval.mul_f64(jitter)).await;
    }
}

async fn metrics_handler(State(node): State<Arc<Node>>) -> impl IntoResponse {
    let mut m = String::new();
    let mut put = |name: &str, help: &str, kind: &str, v: u64| {
        m.push_str(&format!(
            "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {v}\n"
        ));
    };
    put("nyqorix_up", "Node is running", "gauge", 1);
    put(
        "nyqorix_uptime_seconds",
        "Seconds since start",
        "counter",
        node.started.elapsed().as_secs(),
    );
    put(
        "nyqorix_state_revision",
        "Applied desired-state revision",
        "gauge",
        node.registry.revision(),
    );
    put(
        "nyqorix_control_sync_failures",
        "Consecutive control plane sync failures",
        "gauge",
        node.sync_failures.load(Ordering::Relaxed),
    );
    let age = node
        .last_sync_ok
        .lock()
        .unwrap()
        .map(|t| t.elapsed().as_secs())
        .unwrap_or(u64::MAX);
    put(
        "nyqorix_control_last_sync_age_seconds",
        "Seconds since last successful sync",
        "gauge",
        age.min(1 << 40),
    );
    put(
        "nyqorix_wg_peers",
        "Configured WireGuard peers",
        "gauge",
        node.wg_peers_applied.load(Ordering::Relaxed),
    );
    if let Some(nqx) = &node.nqx {
        let x = nqx.metrics();
        let l = |a: &AtomicU64| a.load(Ordering::Relaxed);
        put(
            "nyqorix_nqx_sessions",
            "Active NQX sessions",
            "gauge",
            nqx.session_count() as u64,
        );
        put(
            "nyqorix_nqx_handshakes_ok_total",
            "Successful NQX handshakes",
            "counter",
            l(&x.handshakes_ok),
        );
        put(
            "nyqorix_nqx_handshakes_failed_total",
            "Failed NQX handshakes",
            "counter",
            l(&x.handshakes_failed),
        );
        put(
            "nyqorix_nqx_auth_unknown_total",
            "Handshakes with unknown device keys",
            "counter",
            l(&x.auth_unknown),
        );
        put(
            "nyqorix_nqx_auth_revoked_total",
            "Handshakes from revoked devices",
            "counter",
            l(&x.auth_revoked),
        );
        put(
            "nyqorix_nqx_auth_suspended_total",
            "Handshakes from suspended devices (subscription not active)",
            "counter",
            l(&x.auth_suspended),
        );
        put(
            "nyqorix_nqx_refused_rate_limit_total",
            "Connections refused by rate limiting",
            "counter",
            l(&x.refused_rate_limit),
        );
        put(
            "nyqorix_nqx_retries_total",
            "QUIC Retry packets sent",
            "counter",
            l(&x.retries_sent),
        );
        put(
            "nyqorix_nqx_rx_bytes_total",
            "Bytes from clients",
            "counter",
            l(&x.rx_bytes),
        );
        put(
            "nyqorix_nqx_tx_bytes_total",
            "Bytes to clients",
            "counter",
            l(&x.tx_bytes),
        );
        put(
            "nyqorix_nqx_drop_spoofed_total",
            "Dropped packets with forged source",
            "counter",
            l(&x.drop_spoofed),
        );
        put(
            "nyqorix_nqx_drop_malformed_total",
            "Dropped malformed packets",
            "counter",
            l(&x.drop_malformed),
        );
        put(
            "nyqorix_nqx_drop_no_session_total",
            "Packets for addresses without a session",
            "counter",
            l(&x.drop_no_session),
        );
        put(
            "nyqorix_nqx_drop_too_big_total",
            "Packets above the session MTU",
            "counter",
            l(&x.drop_too_big),
        );
        put(
            "nyqorix_nqx_icmp_ptb_total",
            "ICMP packet-too-big messages generated",
            "counter",
            l(&x.icmp_ptb_sent),
        );
    }
    ([("content-type", "text/plain; version=0.0.4")], m)
}

async fn health_handler(State(node): State<Arc<Node>>) -> impl IntoResponse {
    Json(node.report().health)
}

async fn run(mut cfg: Config) -> Result<()> {
    let mut warnings = Vec::new();
    if !nyqorix_common::ipv6_supported()
        && (cfg.wireguard.ipv6.is_some() || cfg.nqx.ipv6.is_some() || cfg.network.ipv6_egress)
    {
        let w = "kernel has IPv6 disabled: tunnels run IPv4-only (clients' IPv6 cannot leak because they get no IPv6 route)";
        warn!("{w}");
        warnings.push(w.to_string());
        cfg.wireguard.ipv6 = None;
        cfg.nqx.ipv6 = None;
        cfg.network.ipv6_egress = false;
    }
    if !nyqorix_common::ipv6_supported() {
        // `[::]:port` (dual stack) cannot be bound without IPv6: listen on
        // all IPv4 addresses instead of failing to start.
        cfg.nqx.listen = config::ipv4_fallback(cfg.nqx.listen)?;
        cfg.nqx.tcp_listen = cfg.nqx.tcp_listen.map(config::ipv4_fallback).transpose()?;
    }
    let keys = keys::load(&cfg.key_dir, false)
        .context("loading node keys (run `nyqorix-node init-keys` first)")?;
    let identity = Identity::from_seed(keys.nqx_seed.expose(), "nyqorix-node")?;
    let egress = if cfg.network.egress_interface.is_empty() {
        nft::detect_egress()
            .context("cannot detect egress interface; set network.egress_interface")?
    } else {
        cfg.network.egress_interface.clone()
    };
    let fwd = nft::ensure_forwarding(cfg.network.ipv6_egress);
    for w in &fwd {
        warn!("{w}");
    }
    warnings.extend(fwd);

    let registry = Arc::new(Registry::new(cfg.nqx.ipv4, cfg.nqx.ipv6));
    // Restore the last known state before anything accepts connections.
    if let Some(cached) = sync::load_cache(&cfg.state_dir) {
        if cached.server_id == cfg.server_id {
            info!(
                revision = cached.revision,
                devices = cached.devices.len(),
                "restored cached state"
            );
            registry.replace(cached);
        }
    }

    let wg = if cfg.wireguard.enabled {
        let w = wg::Wg {
            iface: cfg.wireguard.interface.clone(),
        };
        w.ensure(&cfg, &keys.wg_private_path)
            .context("configuring WireGuard")?;
        Some(w)
    } else {
        None
    };

    let nqx = if cfg.nqx.enabled {
        let tun = nyqorix_common::tun::create(&TunConfig {
            name: cfg.nqx.interface.clone(),
            mtu: cfg.nqx.max_mtu,
            ipv4: Some((cfg.nqx_gateway_v4(), cfg.nqx.ipv4.prefix_len())),
            ipv6: cfg
                .nqx_gateway_v6()
                .zip(cfg.nqx.ipv6.map(|n| n.prefix_len())),
        })
        .context("creating NQX TUN interface")?;
        let settings = ServerSettings {
            listen: cfg.nqx.listen,
            tcp_listen: cfg.nqx.tcp_listen,
            max_mtu: cfg.nqx.max_mtu,
            ipv4_prefix_len: cfg.nqx.ipv4.prefix_len(),
            ipv6_prefix_len: cfg.nqx.ipv6.map(|n| n.prefix_len()).unwrap_or(64),
            gateway_v4: Some(cfg.nqx_gateway_v4()),
            gateway_v6: cfg.nqx_gateway_v6(),
            dns: cfg.network.dns.clone(),
            egress_ips: cfg.network.public_ips.clone(),
            max_sessions: cfg.nqx.max_sessions,
            handshake_burst: cfg.nqx.handshake_burst,
            handshakes_per_minute: cfg.nqx.handshakes_per_minute,
            quic: QuicParams {
                congestion: cfg.nqx.congestion.parse().map_err(anyhow::Error::msg)?,
                keepalive: Duration::from_secs(cfg.nqx.keepalive_s),
                idle_timeout: Duration::from_secs(cfg.nqx.idle_timeout_s),
                ..Default::default()
            },
            software: format!("nyqorix-node/{}", env!("CARGO_PKG_VERSION")),
            ..Default::default()
        };
        Some(
            NqxServer::bind(settings, &identity, registry.clone(), Arc::new(tun))
                .context("starting NQX server")?,
        )
    } else {
        None
    };

    if cfg.firewall.manage {
        nft::apply(&cfg, &egress).context("applying firewall rules")?;
        info!(table = nft::TABLE, %egress, "firewall rules applied");
    } else {
        warnings.push(
            "firewall.manage = false: NAT/forwarding rules must be configured manually".into(),
        );
    }

    let info = server_info(&cfg, &keys, nqx.as_ref().map(|_| identity.pin().to_hex()));
    let node = Arc::new(Node {
        cfg: cfg.clone(),
        registry,
        nqx,
        wg,
        info,
        started: Instant::now(),
        last_sync_ok: Mutex::new(None),
        sync_failures: AtomicU64::new(0),
        warnings: Mutex::new(warnings),
        wg_peers_applied: AtomicU64::new(0),
    });
    node.apply_state(&[]);

    if let Some(nqx) = node.nqx.clone() {
        tokio::spawn(async move { nqx.run().await });
    }
    let mut gateways: Vec<IpAddr> = Vec::new();
    if cfg.wireguard.enabled {
        gateways.push(cfg.wg_gateway_v4().into());
        gateways.extend(cfg.wg_gateway_v6().map(IpAddr::from));
    }
    if cfg.nqx.enabled {
        gateways.push(cfg.nqx_gateway_v4().into());
        gateways.extend(cfg.nqx_gateway_v6().map(IpAddr::from));
    }
    for gw in gateways {
        if cfg.services.echo_port != 0 {
            tokio::spawn(services::echo(gw, cfg.services.echo_port));
        }
        if cfg.services.speedtest_port != 0 {
            tokio::spawn(services::speedtest(
                gw,
                cfg.services.speedtest_port,
                cfg.services.speedtest_max_bytes,
            ));
        }
    }
    tokio::spawn(sync_loop(node.clone()));

    let app = Router::new()
        .route("/metrics", get(metrics_handler))
        .route("/health", get(health_handler))
        .with_state(node.clone());
    let listener = tokio::net::TcpListener::bind(cfg.metrics.listen)
        .await
        .context("binding metrics listener")?;
    if !cfg.metrics.listen.ip().is_loopback() {
        warn!(addr = %cfg.metrics.listen, "metrics endpoint is not bound to localhost");
    }
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    info!(server = %cfg.server_id, product = %cfg.product_name, "node running");
    notify_systemd_ready();

    shutdown_signal().await;
    info!("shutting down");
    if let Some(nqx) = &node.nqx {
        // Clients are told to come back; WireGuard keeps running in the kernel.
        nqx.shutdown(Duration::from_secs(5)).await;
    }
    Ok(())
}

/// sd_notify READY=1 without a libsystemd dependency.
fn notify_systemd_ready() {
    if let Some(path) = std::env::var_os("NOTIFY_SOCKET") {
        let path = path.to_string_lossy().to_string();
        if let Ok(sock) = std::os::unix::net::UnixDatagram::unbound() {
            let _ = sock.send_to(b"READY=1", path.trim_start_matches('@'));
        }
    }
}

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("signal handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {},
        _ = term.recv() => {},
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    nyqorix_common::logging::init("info", cli.log_json);
    let cfg = Config::load(&cli.config)?;
    match cli.cmd {
        Cmd::CheckConfig => {
            println!("configuration OK: {}", cli.config.display());
        }
        Cmd::InitKeys => {
            let k = keys::load(&cfg.key_dir, true)?;
            let id = Identity::from_seed(k.nqx_seed.expose(), "nyqorix-node")?;
            println!("keys ready in {}", cfg.key_dir.display());
            println!("wireguard public key: {}", k.wg_public());
            println!("nqx key pin:          {}", id.pin());
        }
        Cmd::Identity { json } => {
            let k = keys::load(&cfg.key_dir, false)?;
            let id = Identity::from_seed(k.nqx_seed.expose(), "nyqorix-node")?;
            let info = server_info(&cfg, &k, Some(id.pin().to_hex()));
            if json {
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                println!("server_id:      {}", cfg.server_id);
                println!(
                    "wireguard:      port {:?}, public key {:?}",
                    info.wg_port,
                    info.wg_public_key.map(|k| k.to_base64())
                );
                println!(
                    "nqx:            quic {:?}, tls {:?}, pin {}",
                    info.nqx_quic_port,
                    info.nqx_tls_port,
                    id.pin()
                );
            }
        }
        Cmd::Firewall { apply, check } => {
            let egress = if cfg.network.egress_interface.is_empty() {
                nft::detect_egress().context("cannot detect egress interface")?
            } else {
                cfg.network.egress_interface.clone()
            };
            print!("{}", nft::ruleset(&cfg, &egress));
            if check {
                nft::check(&cfg, &egress)?;
                eprintln!("rules are valid");
            }
            if apply {
                nft::apply(&cfg, &egress)?;
                eprintln!("rules applied (table inet {})", nft::TABLE);
            }
        }
        Cmd::Teardown => {
            let _ = nft::remove();
            for i in [&cfg.nqx.interface, &cfg.wireguard.interface] {
                let _ = wg::run("ip", &["link", "del", "dev", i]);
            }
            println!("removed nft table and interfaces");
        }
        Cmd::Run => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            rt.block_on(run(cfg))?;
        }
    }
    Ok(())
}
