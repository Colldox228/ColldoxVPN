//! Nyqorix VPN Linux client.
//!
//! ```text
//! nyqorix-client connect --profile phone.nyqorix [--server fra-1] [--transport nqx-quic] [--full-tunnel]
//! nyqorix-client probe   --profile phone.nyqorix [--json]
//! nyqorix-client wg-config --profile phone.nyqorix --server fra-1 > wg0.conf
//! nyqorix-client show    --profile phone.nyqorix
//! ```

mod probe;
mod routes;
mod tunnel;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use nyqorix_common::{Profile, TransportKind};

#[derive(Parser)]
#[command(
    name = "nyqorix-client",
    version,
    about = "Nyqorix VPN Linux client (NQX tunnel, diagnostics)"
)]
struct Cli {
    /// Log as JSON lines.
    #[arg(long, global = true)]
    log_json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Establish an NQX tunnel (experimental transport) and keep it up.
    Connect {
        #[arg(long)]
        profile: PathBuf,
        /// Server id or name (default: chosen automatically).
        #[arg(long)]
        server: Option<String>,
        /// Force a transport: nqx-quic | nqx-tls (default: automatic).
        #[arg(long)]
        transport: Option<TransportKind>,
        #[arg(long, default_value = "nyqorix0")]
        tun: String,
        /// Route this prefix through the tunnel (repeatable).
        #[arg(long = "route")]
        routes: Vec<ipnet::IpNet>,
        /// Route all traffic through the tunnel (IPv6 is blocked if the tunnel has none).
        #[arg(long)]
        full_tunnel: bool,
        /// Requested tunnel MTU (the server may lower it).
        #[arg(long, default_value_t = 1380)]
        mtu: u16,
        /// QUIC congestion controller: bbr | cubic | newreno (bbr: measured
        /// to tolerate random loss far better, see benchmarks/).
        #[arg(long, default_value = "bbr")]
        congestion: nqx_transport::Congestion,
        #[arg(long, default_value_t = 5)]
        stats_interval: u64,
        /// Append one JSON object per stats interval to this file.
        #[arg(long)]
        stats_json: Option<PathBuf>,
        /// Exit instead of reconnecting when the session ends.
        #[arg(long)]
        no_reconnect: bool,
    },
    /// Diagnose which servers and transports work from this network.
    Probe {
        #[arg(long)]
        profile: PathBuf,
        /// Include experimental transports allowed by the profile.
        #[arg(long, default_value_t = true)]
        experimental: bool,
        #[arg(long)]
        json: bool,
    },
    /// Print a wg-quick configuration for a server (WireGuard, stable transport).
    WgConfig {
        #[arg(long)]
        profile: PathBuf,
        #[arg(long)]
        server: String,
    },
    /// Show the profile without secrets.
    Show {
        #[arg(long)]
        profile: PathBuf,
    },
}

fn load_profile(path: &PathBuf) -> Result<Profile> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(Profile::parse_any(&text)?)
}

fn wg_config(p: &Profile, server_id: &str) -> Result<String> {
    let s = p.server(server_id).context("server not found in profile")?;
    let wg = s.wg.as_ref().context("server has no WireGuard endpoint")?;
    let mut addrs = Vec::new();
    if let Some(a) = wg.ipv4 {
        addrs.push(a.to_string());
    }
    if let Some(a) = wg.ipv6 {
        addrs.push(a.to_string());
    }
    let dns: Vec<String> = p.dns.iter().map(|d| d.to_string()).collect();
    let host = if s.host.contains(':') {
        format!("[{}]", s.host)
    } else {
        s.host.clone()
    };
    Ok(format!(
        "# {} — {} ({})\n[Interface]\nPrivateKey = {}\nAddress = {}\nDNS = {}\nMTU = {}\n\n[Peer]\nPublicKey = {}\nPresharedKey = {}\nAllowedIPs = 0.0.0.0/0, ::/0\nEndpoint = {}:{}\nPersistentKeepalive = 25\n",
        p.provider,
        p.device_name,
        s.name,
        p.wg_private_key.to_base64(),
        addrs.join(", "),
        dns.join(", "),
        wg.mtu,
        wg.public_key,
        p.wg_preshared_key.to_base64(),
        host,
        wg.port
    ))
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    nyqorix_common::logging::init("info", cli.log_json);
    match cli.cmd {
        Cmd::Connect {
            profile,
            server,
            transport,
            tun,
            routes,
            full_tunnel,
            mtu,
            congestion,
            stats_interval,
            stats_json,
            no_reconnect,
        } => {
            let profile = load_profile(&profile)?;
            let code = tunnel::run(tunnel::ConnectOpts {
                profile,
                server,
                transport,
                tun_name: tun,
                routes,
                full_tunnel,
                mtu,
                congestion,
                stats_interval: Duration::from_secs(stats_interval.max(1)),
                stats_json,
                no_reconnect,
            })
            .await;
            std::process::exit(code);
        }
        Cmd::Probe {
            profile,
            experimental,
            json,
        } => {
            let profile = load_profile(&profile)?;
            let r = probe::run(&profile, experimental, false).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!("Диагностика сети для профиля «{}»\n", profile.device_name);
                for pr in &r.report.probes {
                    let name = profile
                        .server(&pr.key.server_id)
                        .map(|s| s.name.as_str())
                        .unwrap_or("?");
                    let status = match &pr.outcome {
                        nyqorix_netadapt::ProbeOutcome::Ok { rtt_ms } => {
                            format!("работает, {rtt_ms:.1} мс")
                        }
                        nyqorix_netadapt::ProbeOutcome::Failed { kind } => {
                            format!("не работает: {kind:?}")
                        }
                        nyqorix_netadapt::ProbeOutcome::NotAllowed => {
                            "запрещён политикой профиля".into()
                        }
                    };
                    println!("  {:<14} {:<10} {}", name, pr.key.transport, status);
                }
                println!(
                    "\nИтог: {:?}\n{}",
                    r.diagnosis.verdict,
                    probe::explain(r.diagnosis.verdict)
                );
                if let Some(rec) = &r.diagnosis.recommendation {
                    println!(
                        "Рекомендуется: сервер {} через {}",
                        rec.server_id, rec.transport
                    );
                }
            }
        }
        Cmd::WgConfig { profile, server } => {
            let profile = load_profile(&profile)?;
            print!("{}", wg_config(&profile, &server)?);
        }
        Cmd::Show { profile } => {
            let p = load_profile(&profile)?;
            println!(
                "Provider: {}\nDevice:   {} ({})\nIssued:   {}\nDNS:      {:?}",
                p.provider, p.device_name, p.device_id, p.issued_at, p.dns
            );
            println!(
                "Policy:   allowed={:?} experimental={}",
                p.policy.allowed_transports, p.policy.allow_experimental
            );
            for s in &p.servers {
                println!(
                    "Server {} [{}] host={} transports={:?}",
                    s.name,
                    s.id,
                    s.host,
                    p.transports_for(s, true)
                );
            }
            println!("(private keys are not shown)");
        }
    }
    Ok(())
}
