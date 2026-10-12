//! Lab tools for reproducible Nyqorix VPN testing (not installed on servers).

mod bridge;
mod loadgen;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "nyqorix-labnet",
    about = "Network impairment bridge and NQX load generator"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Bridge two interfaces at L2 with loss, delay, jitter, rate limit, duplication and replay.
    Bridge {
        #[arg(long)]
        a: String,
        #[arg(long)]
        b: String,
        #[arg(long, default_value_t = 0.0)]
        loss: f64,
        #[arg(long, default_value_t = 1.0)]
        loss_burst: f64,
        #[arg(long, default_value_t = 0.0)]
        delay_ms: f64,
        #[arg(long, default_value_t = 0.0)]
        jitter_ms: f64,
        #[arg(long, default_value_t = 0.0)]
        rate_mbit: f64,
        #[arg(long, default_value_t = 1024)]
        queue_kb: usize,
        #[arg(long, default_value_t = 0.0)]
        duplicate: f64,
        #[arg(long, default_value_t = 0.0)]
        replay_pct: f64,
        #[arg(long, default_value_t = 500.0)]
        replay_ms: f64,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Unix socket for runtime changes: "loss 5", "delay 20", "stats", …
        #[arg(long)]
        control: Option<String>,
    },
    /// Open one NQX session per profile and measure ICMP RTT/loss through each.
    Loadgen {
        #[arg(long, num_args = 1.., required = true)]
        profiles: Vec<PathBuf>,
        /// Override the server address (default: first server in each profile).
        #[arg(long)]
        server: Option<SocketAddr>,
        #[arg(long, default_value = "quic")]
        binding: String,
        #[arg(long)]
        target: Ipv4Addr,
        #[arg(long, default_value_t = 30)]
        duration: u64,
        #[arg(long, default_value_t = 10.0)]
        pps: f64,
        #[arg(long, default_value_t = 64)]
        size: usize,
        #[arg(long, default_value_t = 20)]
        stagger_ms: u64,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Cli::parse().cmd {
        Cmd::Bridge {
            a,
            b,
            loss,
            loss_burst,
            delay_ms,
            jitter_ms,
            rate_mbit,
            queue_kb,
            duplicate,
            replay_pct,
            replay_ms,
            seed,
            control,
        } => {
            let params = bridge::Params {
                loss_pct: loss,
                loss_burst,
                delay_ms,
                jitter_ms,
                rate_mbit,
                queue_kb,
                duplicate_pct: duplicate,
                replay_ms,
                replay_pct,
            };
            tokio::task::spawn_blocking(move || {
                bridge::run(&a, &b, params, seed, control.as_deref())
            })
            .await??;
        }
        Cmd::Loadgen {
            profiles,
            server,
            binding,
            target,
            duration,
            pps,
            size,
            stagger_ms,
        } => {
            let binding = match binding.as_str() {
                "quic" => nqx_transport::Binding::Quic,
                "tls" => nqx_transport::Binding::Tls,
                other => anyhow::bail!("unknown binding {other}"),
            };
            let r = loadgen::run(
                profiles,
                server,
                binding,
                target,
                Duration::from_secs(duration),
                pps,
                size,
                Duration::from_millis(stagger_ms),
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
    }
    Ok(())
}
