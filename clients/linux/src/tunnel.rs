//! `nyqorix-client connect`: NQX tunnel with automatic reconnection driven by
//! the Network Adaptation supervisor.

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nqx_proto::RetryClass;
use nqx_transport::{AnySession, Binding, ClientSettings, Congestion, Identity, SessionEnd};
use nyqorix_common::tun::TunConfig;
use nyqorix_common::{Profile, TransportKind};
use nyqorix_netadapt::{
    Action, BackoffPolicy, CandidateKey, Event, FailureKind, Preferences, StopReason, Supervisor,
};
use serde::Serialize;
use tracing::{info, warn};

use crate::probe::{connect_error_kind, pins_of, resolve};
use crate::routes::{route_to, RouteGuard};

pub struct ConnectOpts {
    pub profile: Profile,
    pub server: Option<String>,
    pub transport: Option<TransportKind>,
    pub tun_name: String,
    pub routes: Vec<ipnet::IpNet>,
    pub full_tunnel: bool,
    pub mtu: u16,
    pub congestion: Congestion,
    pub stats_interval: Duration,
    pub stats_json: Option<PathBuf>,
    pub no_reconnect: bool,
}

#[derive(Serialize)]
struct StatsLine<'a> {
    ts: f64,
    server: &'a str,
    transport: &'a str,
    rtt_ms: Option<f64>,
    quic_rtt_ms: f64,
    tx_bytes: u64,
    rx_bytes: u64,
    tx_packets: u64,
    rx_packets: u64,
    lost_packets: u64,
    sent_packets: u64,
    congestion_events: u64,
    cwnd: u64,
    path_mtu: u16,
    drops: u64,
    migrations: u64,
}

fn now_ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

fn binding_of(t: &str) -> Option<(Binding, TransportKind)> {
    match t {
        "nqx-quic" => Some((Binding::Quic, TransportKind::NqxQuic)),
        "nqx-tls" => Some((Binding::Tls, TransportKind::NqxTls)),
        _ => None,
    }
}

/// Exit codes: 0 = stopped by user, 2 = permanent failure, 3 = gave up.
pub async fn run(opts: ConnectOpts) -> i32 {
    let p = &opts.profile;
    let identity = match Identity::from_seed(p.nqx_key_seed.expose(), "nyqorix-device") {
        Ok(i) => i,
        Err(e) => {
            eprintln!("Invalid NQX key in profile: {e}");
            return 2;
        }
    };
    if !p.policy.allow_experimental {
        eprintln!("This profile does not allow the experimental NQX transport (policy.allow_experimental = false).");
        return 2;
    }
    let mut candidates = Vec::new();
    for s in &p.servers {
        if opts
            .server
            .as_ref()
            .is_some_and(|w| &s.id != w && !s.name.eq_ignore_ascii_case(w))
        {
            continue;
        }
        for t in p.transports_for(s, true) {
            if t.is_experimental() {
                candidates.push(CandidateKey::new(&s.id, t.as_str()));
            }
        }
    }
    if candidates.is_empty() {
        eprintln!(
            "No NQX endpoints usable with this profile (check --server and the profile policy)."
        );
        return 2;
    }
    let policy = if opts.no_reconnect {
        BackoffPolicy {
            max_attempts: 0,
            ..Default::default()
        }
    } else {
        BackoffPolicy::default()
    };
    let mut sup = Supervisor::new(
        candidates,
        policy,
        Preferences::default(),
        opts.transport.map(|t| t.as_str().to_string()),
    );
    let clock = Instant::now();
    let mut stats_file = opts.stats_json.as_ref().and_then(|path| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| warn!(error = %e, "stats file"))
            .ok()
    });

    let mut tun: Option<Arc<tun_rs::AsyncDevice>> = None;
    let mut routes = RouteGuard::default();
    let mut action = sup.handle(Event::Start, 0, rand::random());
    let mut stop_signal = Box::pin(shutdown_signal());

    loop {
        match action {
            Action::Stop { reason } => {
                routes.cleanup();
                return match reason {
                    StopReason::UserRequested => 0,
                    StopReason::Permanent { kind }
                    | StopReason::NoCandidates { last: Some(kind) } => {
                        eprintln!("Stopped: {kind:?} — retrying automatically cannot fix this.");
                        let (title, hint) = crate::messages::failure(kind);
                        eprintln!("{title}. {hint}");
                        2
                    }
                    StopReason::GaveUp { last } | StopReason::NoCandidates { last } => {
                        eprintln!("Gave up after repeated failures (last: {last:?}). Run `nyqorix-client probe` for a diagnosis.");
                        3
                    }
                };
            }
            Action::Stay | Action::WaitForNetwork => {
                // The CLI has no OS network events; poll once in a while.
                tokio::select! {
                    _ = &mut stop_signal => { action = sup.handle(Event::Stop, now_ms(clock), 0.0); continue; }
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
                action = sup.handle(
                    Event::NetworkChanged { available: true },
                    now_ms(clock),
                    rand::random(),
                );
            }
            Action::Wait { ms } => {
                info!(ms, "waiting before next attempt");
                tokio::select! {
                    _ = &mut stop_signal => { action = sup.handle(Event::Stop, now_ms(clock), 0.0); continue; }
                    _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
                }
                action = sup.handle(Event::Tick, now_ms(clock), rand::random());
            }
            Action::Connect { key } => {
                let Some((binding, kind)) = binding_of(&key.transport) else {
                    action = sup.handle(
                        Event::ConnectFailed {
                            key,
                            kind: FailureKind::PolicyDenied,
                            retry_after_ms: None,
                        },
                        now_ms(clock),
                        rand::random(),
                    );
                    continue;
                };
                let server = p.server(&key.server_id).expect("candidate from profile");
                let nqx = server.nqx.as_ref().expect("NQX endpoint");
                let port = match kind {
                    TransportKind::NqxQuic => nqx.quic_port,
                    _ => nqx.tls_port,
                }
                .expect("port present");
                let addr = match resolve(&server.host, port).await {
                    Ok(a) => a,
                    Err(k) => {
                        action = sup.handle(
                            Event::ConnectFailed {
                                key,
                                kind: k,
                                retry_after_ms: None,
                            },
                            now_ms(clock),
                            rand::random(),
                        );
                        continue;
                    }
                };
                let mut cs = ClientSettings::new(addr, pins_of(server));
                cs.want_ipv6 = nyqorix_common::ipv6_supported();
                cs.requested_mtu = opts.mtu;
                cs.quic.congestion = opts.congestion;
                info!(server = %server.name, transport = %key.transport, %addr, "connecting");
                let started = Instant::now();
                let sess = tokio::select! {
                    _ = &mut stop_signal => { action = sup.handle(Event::Stop, now_ms(clock), 0.0); continue; }
                    r = nqx_transport::connect_any(binding, &cs, &identity, None) => r,
                };
                let sess = match sess {
                    Ok(s) => s,
                    Err(e) => {
                        warn!(error = %e, "connection failed");
                        let mut retry_after_ms = match &e {
                            nqx_transport::ConnectError::Rejected { retry_after, .. } => {
                                retry_after.map(|d| d.as_millis() as u64)
                            }
                            _ => None,
                        };
                        let unix_now = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        let kind = nyqorix_netadapt::classify_auth_failure(
                            connect_error_kind(&e),
                            p.issued_at,
                            unix_now,
                        );
                        if kind == FailureKind::Provisioning {
                            info!("profile was issued moments ago; waiting for the server to apply it");
                            retry_after_ms = Some(3_000);
                        }
                        action = sup.handle(
                            Event::ConnectFailed {
                                key,
                                kind,
                                retry_after_ms,
                            },
                            now_ms(clock),
                            rand::random(),
                        );
                        continue;
                    }
                };
                let connect_ms = started.elapsed().as_secs_f64() * 1000.0;
                let hello = sess.server_hello().clone();
                println!(
                    "Connected to {} via {} in {:.0} ms: ipv4={:?} ipv6={:?} mtu={} dns={:?}",
                    server.name,
                    key.transport,
                    connect_ms,
                    hello.ipv4,
                    hello.ipv6,
                    hello.mtu,
                    hello.dns
                );
                if tun.is_none() {
                    let cfg = TunConfig {
                        name: opts.tun_name.clone(),
                        mtu: hello.mtu,
                        ipv4: hello.ipv4,
                        ipv6: hello.ipv6,
                    };
                    match nyqorix_common::tun::create(&cfg) {
                        Ok(dev) => tun = Some(Arc::new(dev)),
                        Err(e) => {
                            eprintln!("Cannot create TUN device '{}': {e} (root or CAP_NET_ADMIN required)", opts.tun_name);
                            sess.close().await;
                            return 2;
                        }
                    }
                    for r in &opts.routes {
                        let fam = if r.addr().is_ipv4() { "-4" } else { "-6" };
                        if let Err(e) =
                            routes.add(fam, &[r.to_string(), "dev".into(), opts.tun_name.clone()])
                        {
                            warn!(error = %e, "route");
                        }
                    }
                    if opts.full_tunnel {
                        if let Err(e) = routes.full_tunnel(
                            &opts.tun_name,
                            addr.ip(),
                            hello.ipv4.is_some(),
                            hello.ipv6.is_some(),
                        ) {
                            warn!(error = %e, "full tunnel routes");
                        }
                    }
                }
                action = sup.handle(
                    Event::Connected {
                        key: key.clone(),
                        rtt_ms: Some(connect_ms),
                    },
                    now_ms(clock),
                    rand::random(),
                );
                let tun_dev = tun.clone().expect("tun created");
                let runner = sess.clone();
                let mut run = tokio::spawn(async move { runner.run(tun_dev).await });
                let mut ticker = tokio::time::interval(opts.stats_interval);
                ticker.tick().await;
                let mut local_src = route_to(addr.ip()).and_then(|r| r.2);
                let session_start = Instant::now();
                let end = loop {
                    tokio::select! {
                        _ = &mut stop_signal => {
                            sess.close().await;
                            let _ = run.await;
                            action = sup.handle(Event::Stop, now_ms(clock), 0.0);
                            break None;
                        }
                        r = &mut run => break Some(r.unwrap_or_else(|e| SessionEnd::Other(e.to_string()))),
                        _ = ticker.tick() => {
                            let rtt = sess.ping(Duration::from_secs(2)).await;
                            // Data-plane loss: 5 echo datagrams (not retransmitted).
                            let mut lost = 0u32;
                            for _ in 0..5 {
                                if sess.echo(64, Duration::from_millis(500)).await.is_none() {
                                    lost += 1;
                                }
                            }
                            let loss = f64::from(lost) / 5.0;
                            let st = sess.stats();
                            let line = StatsLine {
                                ts: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64(),
                                server: &key.server_id,
                                transport: &key.transport,
                                rtt_ms: rtt.map(|d| d.as_secs_f64() * 1000.0),
                                quic_rtt_ms: st.rtt.as_secs_f64() * 1000.0,
                                tx_bytes: st.tx_bytes, rx_bytes: st.rx_bytes,
                                tx_packets: st.tx_packets, rx_packets: st.rx_packets,
                                lost_packets: st.lost_packets, sent_packets: st.sent_packets,
                                congestion_events: st.congestion_events, cwnd: st.cwnd,
                                path_mtu: st.path_mtu, drops: st.drops, migrations: st.migrations,
                            };
                            if let Some(f) = stats_file.as_mut() {
                                let _ = writeln!(f, "{}", serde_json::to_string(&line).unwrap_or_default());
                            }
                            info!(rtt_ms = ?line.rtt_ms, tx = st.tx_bytes, rx = st.rx_bytes, lost = st.lost_packets, "stats");
                            let a = sup.handle(Event::Measurement { key: key.clone(), rtt_ms: line.rtt_ms, loss: Some(loss) }, now_ms(clock), rand::random());
                            if let Action::Connect { .. } = a {
                                info!("switching to a better candidate");
                                sess.close().await;
                                let _ = run.await;
                                action = a;
                                break None;
                            }
                            // Local address changed (network switch): move the QUIC path.
                            let src = route_to(addr.ip()).and_then(|r| r.2);
                            if src != local_src {
                                info!(old = ?local_src, new = ?src, "local address changed");
                                local_src = src;
                                if let AnySession::Quic(_) = &sess {
                                    let bind: SocketAddr = if addr.is_ipv4() { "0.0.0.0:0".parse().unwrap() } else { "[::]:0".parse().unwrap() };
                                    match nqx_transport::net::bind_udp(bind) {
                                        Ok(sock) => { let _ = sess.rebind(sock); }
                                        Err(e) => warn!(error = %e, "rebind"),
                                    }
                                }
                            }
                        }
                    }
                };
                if let Some(end) = end {
                    let connected = session_start.elapsed().as_secs_f64();
                    warn!(?end, "session ended");
                    let kind = match &end {
                        SessionEnd::Local => None,
                        SessionEnd::Closed { code, .. } => {
                            Some(FailureKind::from_identifier(code.name()))
                        }
                        SessionEnd::IdleTimeout => Some(FailureKind::IdleTimeout),
                        SessionEnd::Reset => Some(FailureKind::Reset),
                        SessionEnd::TunError(_) => Some(FailureKind::LocalError),
                        SessionEnd::Other(_) => Some(FailureKind::Interrupted),
                    };
                    if end.retry_class() == RetryClass::Permanent {
                        match &end {
                            SessionEnd::Closed { code, reason } => {
                                eprintln!("Session closed by server: {code}: {reason}")
                            }
                            other => eprintln!("Session closed: {other:?}"),
                        }
                    }
                    action = sup.handle(
                        Event::SessionEnded {
                            key,
                            kind,
                            connected_secs: connected,
                        },
                        now_ms(clock),
                        rand::random(),
                    );
                }
            }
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
