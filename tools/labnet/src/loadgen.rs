//! Multi-client load generator: N real NQX sessions (one per device profile),
//! each sending ICMP echo requests through the tunnel to a host behind the
//! server's NAT, measuring per-session RTT and loss. No TUN devices needed.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nqx_transport::packet_io::mem;
use nqx_transport::{Binding, ClientSettings, Identity, KeyPin};
use nyqorix_common::Profile;
use serde::Serialize;

fn icmp_echo(src: Ipv4Addr, dst: Ipv4Addr, id: u16, seq: u16, size: usize) -> Vec<u8> {
    let payload = size.max(8);
    let total = 20 + 8 + payload;
    let mut p = vec![0x45, 0, 0, 0, 0, 0, 0x40, 0, 64, 1, 0, 0];
    p[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    p.extend_from_slice(&src.octets());
    p.extend_from_slice(&dst.octets());
    let cs = nqx_proto::ip::checksum(&[&p[..20]]);
    p[10..12].copy_from_slice(&cs.to_be_bytes());
    let start = p.len();
    p.extend_from_slice(&[8, 0, 0, 0]);
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&seq.to_be_bytes());
    p.resize(total, 0x5a);
    let cs = nqx_proto::ip::checksum(&[&p[start..]]);
    p[start + 2..start + 4].copy_from_slice(&cs.to_be_bytes());
    p
}

#[derive(Serialize, Default, Clone)]
pub struct SessionResult {
    pub device: String,
    pub connected: bool,
    pub connect_ms: Option<f64>,
    pub error: Option<String>,
    pub sent: u64,
    pub received: u64,
    pub rtt_ms: Vec<f64>,
}

#[derive(Serialize)]
pub struct Report {
    pub sessions_requested: usize,
    pub sessions_connected: usize,
    pub duration_s: f64,
    pub pps_per_session: f64,
    pub packet_size: usize,
    pub sent: u64,
    pub received: u64,
    pub loss_pct: f64,
    pub rtt_p50_ms: Option<f64>,
    pub rtt_p95_ms: Option<f64>,
    pub rtt_p99_ms: Option<f64>,
    pub connect_p50_ms: Option<f64>,
    pub connect_p95_ms: Option<f64>,
    pub errors: Vec<String>,
}

fn pct(v: &mut [f64], p: f64) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    Some(v[((p / 100.0) * (v.len() - 1) as f64).round() as usize])
}

#[allow(clippy::too_many_arguments)]
pub async fn run(
    profiles: Vec<PathBuf>,
    server: Option<SocketAddr>,
    binding: Binding,
    target: Ipv4Addr,
    duration: Duration,
    pps: f64,
    size: usize,
    stagger: Duration,
) -> anyhow::Result<Report> {
    let mut tasks = Vec::new();
    for (idx, path) in profiles.iter().enumerate() {
        let text = std::fs::read_to_string(path)?;
        let p = Profile::parse_any(&text)?;
        let s = &p.servers[0];
        let nqx = s
            .nqx
            .clone()
            .ok_or_else(|| anyhow::anyhow!("profile without NQX"))?;
        let port = match binding {
            Binding::Quic => nqx.quic_port,
            Binding::Tls => nqx.tls_port,
        }
        .ok_or_else(|| anyhow::anyhow!("no port for binding"))?;
        let addr = server.unwrap_or(SocketAddr::new(s.host.parse::<IpAddr>()?, port));
        let pins: Vec<KeyPin> = nqx
            .pins
            .iter()
            .filter_map(|h| KeyPin::from_hex(h))
            .collect();
        let seed = *p.nqx_key_seed.expose();
        let name = p.device_name.clone();
        tokio::time::sleep(stagger).await;
        tasks.push(tokio::spawn(async move {
            let mut r = SessionResult {
                device: name,
                ..Default::default()
            };
            let id = Identity::from_seed(&seed, "nyqorix-device").expect("seed");
            let mut cs = ClientSettings::new(addr, pins);
            cs.want_ipv6 = false;
            cs.connect_timeout = Duration::from_secs(10);
            let t0 = Instant::now();
            // Like the apps: a freshly issued profile may not be on the node yet.
            let mut attempt = 0;
            let sess = loop {
                match nqx_transport::connect_any(binding, &cs, &id, None).await {
                    Ok(s) => break s,
                    Err(e) if e.kind() == "AUTH_FAILED" && attempt < 4 => {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(1500)).await;
                    }
                    Err(e) => {
                        r.error = Some(e.to_string());
                        return r;
                    }
                }
            };
            r.connected = true;
            r.connect_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
            let me = sess
                .server_hello()
                .ipv4
                .map(|(a, _)| a)
                .expect("ipv4 assigned");
            let (tun, mut h) = mem::pair(4096);
            let runner = sess.clone();
            tokio::spawn(async move { runner.run(Arc::new(tun)).await });
            let sent_at: Arc<Mutex<HashMap<u16, Instant>>> = Arc::default();
            let rtts: Arc<Mutex<Vec<f64>>> = Arc::default();
            let recv = {
                let sent_at = sent_at.clone();
                let rtts = rtts.clone();
                tokio::spawn(async move {
                    while let Some(pkt) = h.delivered.recv().await {
                        // IPv4 + ICMP echo reply (type 0).
                        if pkt.len() >= 28 && pkt[9] == 1 && pkt[20] == 0 {
                            let seq = u16::from_be_bytes([pkt[26], pkt[27]]);
                            if let Some(t) = sent_at.lock().unwrap().remove(&seq) {
                                rtts.lock()
                                    .unwrap()
                                    .push(t.elapsed().as_secs_f64() * 1000.0);
                            }
                        }
                    }
                })
            };
            let interval = Duration::from_secs_f64(1.0 / pps.max(0.1));
            let end = Instant::now() + duration;
            let mut seq: u16 = 0;
            let mut tick = tokio::time::interval(interval);
            while Instant::now() < end {
                tick.tick().await;
                seq = seq.wrapping_add(1);
                sent_at.lock().unwrap().insert(seq, Instant::now());
                if h.inject
                    .send(icmp_echo(me, target, idx as u16, seq, size))
                    .await
                    .is_err()
                {
                    break;
                }
                r.sent += 1;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            recv.abort();
            r.rtt_ms = rtts.lock().unwrap().clone();
            r.received = r.rtt_ms.len() as u64;
            sess.close().await;
            r
        }));
    }
    let mut results = Vec::new();
    for t in tasks {
        results.push(t.await?);
    }
    let sent: u64 = results.iter().map(|r| r.sent).sum();
    let received: u64 = results.iter().map(|r| r.received).sum();
    let mut all: Vec<f64> = results
        .iter()
        .flat_map(|r| r.rtt_ms.iter().copied())
        .collect();
    let mut conn: Vec<f64> = results.iter().filter_map(|r| r.connect_ms).collect();
    Ok(Report {
        sessions_requested: results.len(),
        sessions_connected: results.iter().filter(|r| r.connected).count(),
        duration_s: duration.as_secs_f64(),
        pps_per_session: pps,
        packet_size: size,
        sent,
        received,
        loss_pct: if sent > 0 {
            100.0 * (sent - received) as f64 / sent as f64
        } else {
            0.0
        },
        rtt_p50_ms: pct(&mut all, 50.0),
        rtt_p95_ms: pct(&mut all, 95.0),
        rtt_p99_ms: pct(&mut all, 99.0),
        connect_p50_ms: pct(&mut conn, 50.0),
        connect_p95_ms: pct(&mut conn, 95.0),
        errors: results.iter().filter_map(|r| r.error.clone()).collect(),
    })
}
