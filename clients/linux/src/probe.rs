//! Network diagnostics: probes every (server, transport) of a profile and
//! explains the result (`nyqorix-client probe`).

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};
use nqx_transport::{Binding, ClientSettings, ConnectError, Identity, KeyPin};
use nyqorix_common::{Key32, Profile, Secret32, ServerEntry, TransportKind};
use nyqorix_netadapt::{
    diagnose, CandidateKey, Diagnosis, FailureKind, ProbeOutcome, ProbeReport, ProbeResult, Verdict,
};
use serde::Serialize;
use tokio::net::UdpSocket;

/// Resolves the server host. A DNS failure is reported separately because it
/// needs a different fix than a blocked port.
pub async fn resolve(host: &str, port: u16) -> Result<SocketAddr, FailureKind> {
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    match tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host, port)),
    )
    .await
    {
        Ok(Ok(mut addrs)) => addrs.next().ok_or(FailureKind::DnsFailure),
        _ => Err(FailureKind::DnsFailure),
    }
}

fn io_kind(e: &std::io::Error) -> FailureKind {
    use std::io::ErrorKind::*;
    match e.kind() {
        // EPERM: a local firewall rejected the packet — "blocked", like an ICMP reject.
        ConnectionRefused | PermissionDenied => FailureKind::Refused,
        NetworkUnreachable | HostUnreachable | AddrNotAvailable => FailureKind::NetworkUnreachable,
        TimedOut => FailureKind::Timeout,
        _ => FailureKind::NetworkUnreachable,
    }
}

/// Performs one real WireGuard handshake (Noise IK) with the server. A
/// response proves that UDP reaches the server in both directions and that
/// the server knows this device. WireGuard deliberately never answers unknown
/// peers, so "not registered" looks like a timeout.
pub async fn wireguard_handshake(
    server: SocketAddr,
    device_private: &Secret32,
    server_public: &Key32,
    psk: &Secret32,
    timeout: Duration,
) -> Result<Duration, FailureKind> {
    let local: SocketAddr = if server.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    }
    .parse()
    .unwrap();
    let sock = UdpSocket::bind(local).await.map_err(|e| io_kind(&e))?;
    sock.connect(server).await.map_err(|e| io_kind(&e))?;
    let mut tunn = Tunn::new(
        StaticSecret::from(*device_private.expose()),
        PublicKey::from(server_public.0),
        Some(*psk.expose()),
        None,
        rand::random::<u32>() >> 8,
        None,
    );
    // Up to three initiations: a single lost packet must not read as "blocked".
    let per_try = timeout / 3;
    let mut buf = vec![0u8; 2048];
    let mut rbuf = vec![0u8; 2048];
    let start = Instant::now();
    for _ in 0..3 {
        let init = match tunn.format_handshake_initiation(&mut buf, true) {
            TunnResult::WriteToNetwork(p) => p.to_vec(),
            _ => return Err(FailureKind::LocalError),
        };
        let sent_at = Instant::now();
        sock.send(&init).await.map_err(|e| io_kind(&e))?;
        let n = match tokio::time::timeout(per_try, sock.recv(&mut rbuf)).await {
            Err(_) => continue,
            Ok(Err(e)) => return Err(io_kind(&e)),
            Ok(Ok(n)) => n,
        };
        let rtt = sent_at.elapsed();
        let mut out = vec![0u8; 2048];
        return match tunn.decapsulate(None, &rbuf[..n], &mut out) {
            TunnResult::WriteToNetwork(_) | TunnResult::Done => Ok(rtt),
            // A cookie reply means the server is under load (WireGuard DoS mitigation).
            TunnResult::Err(boringtun::noise::errors::WireGuardError::UnderLoad) => {
                Err(FailureKind::RateLimited)
            }
            _ => Err(FailureKind::ProtocolError),
        };
    }
    let _ = start;
    Err(FailureKind::Timeout)
}

pub fn connect_error_kind(e: &ConnectError) -> FailureKind {
    FailureKind::from_identifier(e.kind())
}

/// Authenticated NQX probe session: handshake + `pings` PINGs.
/// Returns (median RTT ms, loss ratio).
pub async fn nqx_probe(
    binding: Binding,
    server: SocketAddr,
    pins: Vec<KeyPin>,
    identity: &Identity,
    pings: u32,
) -> Result<(f64, f64), FailureKind> {
    let mut cs = ClientSettings::new(server, pins);
    cs.probe_only = true;
    cs.connect_timeout = Duration::from_secs(5);
    let sess = nqx_transport::connect_any(binding, &cs, identity, None)
        .await
        .map_err(|e| connect_error_kind(&e))?;
    // The data plane must run so control-stream PONGs are processed.
    let (tun, _h) = nqx_transport::packet_io::mem::pair(1);
    let runner = sess.clone();
    let task = tokio::spawn(async move { runner.run(std::sync::Arc::new(tun)).await });
    tokio::task::yield_now().await;
    let mut rtts = Vec::new();
    for _ in 0..pings {
        if let Some(r) = sess.ping(Duration::from_millis(1500)).await {
            rtts.push(r.as_secs_f64() * 1000.0);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    sess.close().await;
    task.abort();
    if rtts.is_empty() {
        return Err(FailureKind::Timeout);
    }
    rtts.sort_by(|a, b| a.total_cmp(b));
    let median = rtts[rtts.len() / 2];
    let loss = 1.0 - rtts.len() as f64 / f64::from(pings);
    Ok((median, loss))
}

pub fn pins_of(server: &ServerEntry) -> Vec<KeyPin> {
    server
        .nqx
        .as_ref()
        .map(|a| a.pins.iter().filter_map(|p| KeyPin::from_hex(p)).collect())
        .unwrap_or_default()
}

/// Whether this machine has a network path towards the servers: a route to
/// at least one server address, or (for host names) a default route.
fn network_available(profile: &Profile) -> bool {
    let route_ok = |ip: &str| {
        std::process::Command::new("ip")
            .args(["route", "get", ip])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(true)
    };
    let mut any_literal = false;
    for s in &profile.servers {
        if s.host.parse::<std::net::IpAddr>().is_ok() {
            any_literal = true;
            if route_ok(&s.host) {
                return true;
            }
        }
    }
    if any_literal
        && profile
            .servers
            .iter()
            .all(|s| s.host.parse::<std::net::IpAddr>().is_ok())
    {
        return false;
    }
    ["-4", "-6"].iter().any(|fam| {
        std::process::Command::new("ip")
            .args([fam, "route", "show", "default"])
            .output()
            .map(|o| !o.stdout.is_empty())
            .unwrap_or(true)
    })
}

#[derive(Serialize)]
pub struct FullReport {
    pub report: ProbeReport,
    pub diagnosis: Diagnosis,
}

pub async fn run(profile: &Profile, experimental: bool, assume_network: bool) -> FullReport {
    let identity =
        Identity::from_seed(profile.nqx_key_seed.expose(), "nyqorix-device").expect("valid seed");
    let mut probes = Vec::new();
    let mut dns_failed = Vec::new();
    for server in &profile.servers {
        let allowed = profile.transports_for(server, experimental);
        let mut all = Vec::new();
        if server.wg.is_some() {
            all.push(TransportKind::Wireguard);
        }
        if let Some(a) = &server.nqx {
            if a.quic_port.is_some() {
                all.push(TransportKind::NqxQuic);
            }
            if a.tls_port.is_some() {
                all.push(TransportKind::NqxTls);
            }
        }
        for t in all {
            let key = CandidateKey::new(&server.id, t.as_str());
            if !allowed.contains(&t) {
                probes.push(ProbeResult {
                    key,
                    outcome: ProbeOutcome::NotAllowed,
                });
                continue;
            }
            let outcome = match probe_one(profile, server, t, &identity).await {
                Ok(rtt_ms) => ProbeOutcome::Ok { rtt_ms },
                Err(kind) => {
                    if kind == FailureKind::DnsFailure && !dns_failed.contains(&server.id) {
                        dns_failed.push(server.id.clone());
                    }
                    ProbeOutcome::Failed { kind }
                }
            };
            probes.push(ProbeResult { key, outcome });
        }
    }
    let report = ProbeReport {
        network_available: assume_network || network_available(profile),
        dns_failed_servers: dns_failed,
        probes,
    };
    let diagnosis = diagnose(&report);
    FullReport { report, diagnosis }
}

async fn probe_one(
    profile: &Profile,
    server: &ServerEntry,
    t: TransportKind,
    identity: &Identity,
) -> Result<f64, FailureKind> {
    match t {
        TransportKind::Wireguard => {
            let wg = server.wg.as_ref().ok_or(FailureKind::LocalError)?;
            let addr = resolve(&server.host, wg.port).await?;
            // The diagnostics-only key keeps the real peer's replay state and
            // endpoint untouched (docs/NETWORK_ADAPTATION.md §4.1).
            let key = profile
                .wg_probe_key
                .as_ref()
                .unwrap_or(&profile.wg_private_key);
            let rtt = wireguard_handshake(
                addr,
                key,
                &wg.public_key,
                &profile.wg_preshared_key,
                Duration::from_secs(6),
            )
            .await?;
            Ok(rtt.as_secs_f64() * 1000.0)
        }
        TransportKind::NqxQuic => {
            let port = server
                .nqx
                .as_ref()
                .and_then(|a| a.quic_port)
                .ok_or(FailureKind::LocalError)?;
            let addr = resolve(&server.host, port).await?;
            nqx_probe(Binding::Quic, addr, pins_of(server), identity, 5)
                .await
                .map(|(rtt, _)| rtt)
        }
        TransportKind::NqxTls => {
            let port = server
                .nqx
                .as_ref()
                .and_then(|a| a.tls_port)
                .ok_or(FailureKind::LocalError)?;
            let addr = resolve(&server.host, port).await?;
            nqx_probe(Binding::Tls, addr, pins_of(server), identity, 5)
                .await
                .map(|(rtt, _)| rtt)
        }
    }
}

/// Human-readable explanation of a verdict (Russian, matching the app).
pub fn explain(v: Verdict) -> &'static str {
    match v {
        Verdict::Ok => "Все разрешённые способы подключения работают.",
        Verdict::NoNetwork => "Нет подключения к интернету на этом устройстве. Проверьте Wi-Fi или мобильные данные.",
        Verdict::DnsFailure => "Не удаётся определить адрес сервера (ошибка DNS). Попробуйте другую сеть или укажите сервер по IP.",
        Verdict::PartiallyBlocked => "Часть способов подключения в этой сети недоступна. Можно использовать рекомендованный вариант.",
        Verdict::UdpBlocked => "Эта сеть, похоже, блокирует UDP. Работает только подключение через TCP (NQX/TLS).",
        Verdict::HandshakeInterrupted => "Соединения обрываются на этапе установления. Вероятно, сеть фильтрует такие подключения.",
        Verdict::ServerUnreachable => "Интернет работает, но сервер не отвечает ни по одному способу. Сервер выключен или недоступен из этой сети.",
        Verdict::PolicyRestricted => "Разрешённые администратором способы подключения в этой сети не работают. Обратитесь к администратору VPN.",
        Verdict::ServerBusy => "Сервер перегружен или перезапускается. Подключение будет повторено позже.",
        Verdict::ServerIdentityMismatch => "Сервер предъявил другой ключ, чем указан в профиле. Подключение остановлено: возможен перехват или устаревший профиль.",
        Verdict::AccessRevoked => "Доступ этого устройства отозван администратором.",
        Verdict::SubscriptionInactive => "Подписка не активна. Продлите подписку в Telegram-боте @Nyqorix_vpn или в личном кабинете и подключитесь снова — профиль менять не нужно.",
        Verdict::NotRegistered => "Сервер не знает это устройство. Возможно, профиль ещё не применён на сервере или удалён.",
        Verdict::Incompatible => "Версии приложения и сервера несовместимы. Обновите приложение или сервер.",
    }
}
