//! NQX server over QUIC (NQX_SPEC.md §7 "Server behaviour").

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use bytes::BytesMut;
use nqx_proto::consts::{MIN_TUNNEL_MTU, REVISION_MAX, REVISION_MIN};
use nqx_proto::datagram::dgram_type;
use nqx_proto::{
    ip, parse_datagram, Binding, Capabilities, ClientHello, CloseInfo, ControlMessage, Datagram,
    ErrorCode, Prefix, ServerHello,
};
use quinn::{Connection, Endpoint, SendDatagramError, VarInt};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::config::{QuicParams, Side};
use crate::control::{read_record, write_message, OwnedRecord, ReadError};
use crate::identity::{cert_pin, Identity, KeyPin};
use crate::packet_io::PacketIo;
use crate::tls;

/// What the server knows about an authorised device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceGrant {
    pub device_id: String,
    pub ipv4: Option<Ipv4Addr>,
    pub ipv6: Option<Ipv6Addr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthDecision {
    Allow(DeviceGrant),
    Unknown,
    Revoked,
    /// Known device whose access is paused (subscription not active). The
    /// keys stay valid: access returns when the device is resumed.
    Suspended,
}

/// Reason text sent with `SUBSCRIPTION_INACTIVE` (handshake refusal and
/// closing of live sessions).
pub const SUSPENDED_REASON: &str = "subscription is not active";

/// Source of truth for "is this device key allowed" (implemented by the node).
pub trait DeviceRegistry: Send + Sync + 'static {
    fn authorize(&self, pin: &KeyPin) -> AuthDecision;
}

#[derive(Debug, Clone)]
pub struct ServerSettings {
    /// UDP address for NQX over QUIC.
    pub listen: SocketAddr,
    /// TCP address for NQX over TLS (stream binding); `None` disables it.
    pub tcp_listen: Option<SocketAddr>,
    /// Largest tunnel MTU the server offers; the session MTU is the minimum of
    /// this, the client's request and what the QUIC path can carry.
    pub max_mtu: u16,
    pub ipv4_prefix_len: u8,
    pub ipv6_prefix_len: u8,
    /// Gateway addresses inside the tunnel (source of generated ICMP errors).
    pub gateway_v4: Option<Ipv4Addr>,
    pub gateway_v6: Option<Ipv6Addr>,
    pub dns: Vec<IpAddr>,
    /// Routes pushed to clients; empty = full tunnel.
    pub routes: Vec<Prefix>,
    pub egress_ips: Vec<IpAddr>,
    pub max_sessions: usize,
    pub handshake_timeout: Duration,
    pub hello_timeout: Duration,
    pub session_lifetime: Option<Duration>,
    /// Per-source handshake budget: burst and sustained rate per minute.
    pub handshake_burst: u32,
    pub handshakes_per_minute: u32,
    /// Above this many in-flight handshakes, unvalidated sources get a QUIC Retry.
    pub retry_threshold: usize,
    pub quic: QuicParams,
    pub software: String,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:8443".parse().unwrap(),
            tcp_listen: None,
            max_mtu: 1380,
            ipv4_prefix_len: 16,
            ipv6_prefix_len: 64,
            gateway_v4: None,
            gateway_v6: None,
            dns: Vec::new(),
            routes: Vec::new(),
            egress_ips: Vec::new(),
            max_sessions: 1024,
            handshake_timeout: Duration::from_secs(10),
            hello_timeout: Duration::from_secs(5),
            session_lifetime: Some(Duration::from_secs(24 * 3600)),
            handshake_burst: 60,
            handshakes_per_minute: 300,
            retry_threshold: 64,
            quic: QuicParams::default(),
            software: concat!("nyqorix-node/", env!("CARGO_PKG_VERSION")).into(),
        }
    }
}

/// Counters exported as metrics.
#[derive(Debug, Default)]
pub struct ServerMetrics {
    pub handshakes_ok: AtomicU64,
    pub handshakes_failed: AtomicU64,
    pub auth_unknown: AtomicU64,
    pub auth_revoked: AtomicU64,
    pub auth_suspended: AtomicU64,
    pub refused_rate_limit: AtomicU64,
    pub retries_sent: AtomicU64,
    pub sessions_replaced: AtomicU64,
    pub rx_packets: AtomicU64,
    pub rx_bytes: AtomicU64,
    pub tx_packets: AtomicU64,
    pub tx_bytes: AtomicU64,
    pub drop_spoofed: AtomicU64,
    pub drop_malformed: AtomicU64,
    pub drop_unknown_type: AtomicU64,
    pub drop_no_session: AtomicU64,
    pub drop_too_big: AtomicU64,
    pub drop_send_failed: AtomicU64,
    pub icmp_ptb_sent: AtomicU64,
}

#[derive(Debug, Default)]
pub struct SessionCounters {
    pub rx_packets: AtomicU64,
    pub rx_bytes: AtomicU64,
    pub tx_packets: AtomicU64,
    pub tx_bytes: AtomicU64,
    pub drops: AtomicU64,
    last_ptb_ms: AtomicU64,
    echo_window: AtomicU64,
}

/// Snapshot of one active session (for reports and the admin API).
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub session_id: [u8; 16],
    /// "nqx-quic" or "nqx-tls".
    pub transport: &'static str,
    pub device_id: String,
    pub ipv4: Option<Ipv4Addr>,
    pub ipv6: Option<Ipv6Addr>,
    pub remote: SocketAddr,
    pub mtu: u16,
    pub age: Duration,
    pub rtt: Duration,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
}

pub(crate) struct Session {
    pub(crate) id: [u8; 16],
    pub(crate) device_id: String,
    pub(crate) ipv4: Option<Ipv4Addr>,
    pub(crate) ipv6: Option<Ipv6Addr>,
    pub(crate) mtu: u16,
    pub(crate) link: Link,
    pub(crate) started: Instant,
    pub(crate) counters: SessionCounters,
}

/// The transport a session runs on.
pub(crate) enum Link {
    Quic(Connection),
    Stream(crate::stream::StreamLink),
}

pub(crate) enum SendFail {
    TooLarge,
    Closed,
    Congested,
}

impl Session {
    pub(crate) fn close(&self, code: ErrorCode, reason: &str) {
        match &self.link {
            Link::Quic(c) => c.close(
                VarInt::from_u32(u32::from(code.to_u16())),
                reason.as_bytes(),
            ),
            Link::Stream(l) => l.close(code, reason),
        }
    }

    fn remote(&self) -> SocketAddr {
        match &self.link {
            Link::Quic(c) => c.remote_address(),
            Link::Stream(l) => l.remote,
        }
    }

    fn rtt(&self) -> Duration {
        match &self.link {
            Link::Quic(c) => c.rtt(),
            Link::Stream(l) => l.rtt(),
        }
    }

    /// Largest IP packet the link can carry right now.
    fn path_limit(&self) -> usize {
        match &self.link {
            Link::Quic(c) => c
                .max_datagram_size()
                .unwrap_or(0)
                .saturating_sub(nqx_proto::DATAGRAM_OVERHEAD),
            Link::Stream(_) => usize::MAX,
        }
    }

    /// Sends a datagram (type byte + IP packet) to the client.
    fn send_datagram(&self, d: bytes::Bytes) -> Result<(), SendFail> {
        match &self.link {
            Link::Quic(c) => c.send_datagram(d).map_err(|e| match e {
                SendDatagramError::TooLarge => SendFail::TooLarge,
                SendDatagramError::ConnectionLost(_) => SendFail::Closed,
                _ => SendFail::Congested,
            }),
            Link::Stream(l) => l.send_datagram(d),
        }
    }
}

#[derive(Default)]
struct SessionTable {
    by_addr: HashMap<IpAddr, Arc<Session>>,
    by_device: HashMap<String, Arc<Session>>,
}

impl SessionTable {
    fn insert(&mut self, s: Arc<Session>) -> Option<Arc<Session>> {
        let old = self.by_device.insert(s.device_id.clone(), s.clone());
        if let Some(o) = &old {
            self.remove_addrs(o);
        }
        if let Some(a) = s.ipv4 {
            self.by_addr.insert(IpAddr::V4(a), s.clone());
        }
        if let Some(a) = s.ipv6 {
            self.by_addr.insert(IpAddr::V6(a), s.clone());
        }
        old
    }

    fn remove_addrs(&mut self, s: &Session) {
        for a in [s.ipv4.map(IpAddr::V4), s.ipv6.map(IpAddr::V6)]
            .into_iter()
            .flatten()
        {
            if self.by_addr.get(&a).is_some_and(|x| x.id == s.id) {
                self.by_addr.remove(&a);
            }
        }
    }

    /// Removes the session only if it is still the current one for its device.
    fn remove(&mut self, s: &Session) {
        if self
            .by_device
            .get(&s.device_id)
            .is_some_and(|x| x.id == s.id)
        {
            self.by_device.remove(&s.device_id);
        }
        self.remove_addrs(s);
    }
}

/// Token-bucket rate limiter keyed by source network (IPv4 /32, IPv6 /64).
pub(crate) struct HandshakeLimiter {
    buckets: HashMap<IpAddr, (f64, Instant)>,
    burst: f64,
    per_sec: f64,
    last_prune: Instant,
}

impl HandshakeLimiter {
    fn new(burst: u32, per_minute: u32) -> Self {
        Self {
            buckets: HashMap::new(),
            burst: f64::from(burst.max(1)),
            per_sec: f64::from(per_minute) / 60.0,
            last_prune: Instant::now(),
        }
    }

    fn key(ip: IpAddr) -> IpAddr {
        match ip {
            IpAddr::V6(a) => {
                // Treat IPv4-mapped addresses as IPv4.
                if let Some(v4) = a.to_ipv4_mapped() {
                    return IpAddr::V4(v4);
                }
                IpAddr::V6(Ipv6Addr::from(u128::from(a) & (u128::MAX << 64)))
            }
            v4 => v4,
        }
    }

    pub(crate) fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        if now.duration_since(self.last_prune) > Duration::from_secs(60) {
            let full_after = Duration::from_secs_f64(self.burst / self.per_sec.max(1e-9));
            self.buckets
                .retain(|_, (_, t)| now.duration_since(*t) < full_after);
            self.last_prune = now;
        }
        let e = self
            .buckets
            .entry(Self::key(ip))
            .or_insert((self.burst, now));
        let elapsed = now.duration_since(e.1).as_secs_f64();
        e.0 = (e.0 + elapsed * self.per_sec).min(self.burst);
        e.1 = now;
        if e.0 >= 1.0 {
            e.0 -= 1.0;
            true
        } else {
            false
        }
    }
}

pub(crate) struct Shared<T: PacketIo> {
    pub(crate) settings: ServerSettings,
    pub(crate) registry: Arc<dyn DeviceRegistry>,
    pub(crate) tun: Arc<T>,
    table: RwLock<SessionTable>,
    pub(crate) limiter: Mutex<HandshakeLimiter>,
    pub(crate) pending: AtomicUsize,
    pub(crate) metrics: ServerMetrics,
    pub(crate) epoch: Instant,
}

/// Outcome of trying to add a session to the table.
pub(crate) enum Registration {
    Added,
    /// Took over from an older session of the same device (already closed).
    Replaced,
    Full,
}

impl<T: PacketIo> Shared<T> {
    pub(crate) fn register(&self, session: &Arc<Session>) -> Registration {
        let replaced = {
            let mut table = self.table.write().unwrap();
            let is_takeover = table.by_device.contains_key(&session.device_id);
            if !is_takeover && table.by_device.len() >= self.settings.max_sessions {
                return Registration::Full;
            }
            table.insert(session.clone())
        };
        match replaced {
            Some(old) => {
                self.metrics
                    .sessions_replaced
                    .fetch_add(1, Ordering::Relaxed);
                info!(device = %session.device_id, "new session replaces previous one");
                old.close(
                    ErrorCode::SessionReplaced,
                    "a newer session of this device connected",
                );
                Registration::Replaced
            }
            None => Registration::Added,
        }
    }

    pub(crate) fn unregister(&self, session: &Session) {
        self.table.write().unwrap().remove(session);
    }

    /// Validates a packet from a client and writes it to the TUN device.
    pub(crate) async fn deliver_from_client(&self, s: &Session, pkt: &[u8]) {
        let m = &self.metrics;
        let info = match ip::parse(pkt) {
            Ok(i) => i,
            Err(_) => {
                m.drop_malformed.fetch_add(1, Ordering::Relaxed);
                return;
            }
        };
        // Anti-spoofing: the source must be the address assigned to this session.
        let src_ok = match info.src {
            IpAddr::V4(a) => s.ipv4 == Some(a),
            IpAddr::V6(a) => s.ipv6 == Some(a),
        };
        if !src_ok {
            m.drop_spoofed.fetch_add(1, Ordering::Relaxed);
            s.counters.drops.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if pkt.len() > usize::from(s.mtu) {
            m.drop_too_big.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.tun.send(pkt).await.is_err() {
            m.drop_send_failed.fetch_add(1, Ordering::Relaxed);
            return;
        }
        s.counters.rx_packets.fetch_add(1, Ordering::Relaxed);
        s.counters
            .rx_bytes
            .fetch_add(pkt.len() as u64, Ordering::Relaxed);
        m.rx_packets.fetch_add(1, Ordering::Relaxed);
        m.rx_bytes.fetch_add(pkt.len() as u64, Ordering::Relaxed);
    }
}

/// A running NQX server. Cheap to clone.
pub struct NqxServer<T: PacketIo> {
    endpoint: Endpoint,
    shared: Arc<Shared<T>>,
    shutdown: watch::Sender<bool>,
    tcp: Arc<Mutex<Option<(tokio::net::TcpListener, tokio_rustls::TlsAcceptor)>>>,
    tcp_addr: Option<SocketAddr>,
}

impl<T: PacketIo> Clone for NqxServer<T> {
    fn clone(&self) -> Self {
        Self {
            endpoint: self.endpoint.clone(),
            shared: self.shared.clone(),
            shutdown: self.shutdown.clone(),
            tcp: self.tcp.clone(),
            tcp_addr: self.tcp_addr,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("TLS configuration: {0}")]
    Tls(#[from] rustls::Error),
    #[error("QUIC configuration: {0}")]
    Quic(String),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
}

impl<T: PacketIo> NqxServer<T> {
    pub fn bind(
        settings: ServerSettings,
        identity: &Identity,
        registry: Arc<dyn DeviceRegistry>,
        tun: Arc<T>,
    ) -> Result<Self, ServerError> {
        let tls = tls::server_config(identity)?;
        let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)
            .map_err(|e| ServerError::Quic(e.to_string()))?;
        let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        cfg.transport_config(Arc::new(settings.quic.transport_config(Side::Server)));
        cfg.migration(true);
        cfg.max_incoming(4096);
        let socket = crate::net::bind_udp(settings.listen)?;
        let endpoint = Endpoint::new(
            quinn::EndpointConfig::default(),
            Some(cfg),
            socket,
            Arc::new(quinn::TokioRuntime),
        )?;
        let (tcp, tcp_addr) = match settings.tcp_listen {
            Some(addr) => {
                let std_listener = std::net::TcpListener::bind(addr)?;
                std_listener.set_nonblocking(true)?;
                let local = std_listener.local_addr()?;
                let listener = tokio::net::TcpListener::from_std(std_listener)?;
                (
                    Some((listener, crate::stream::acceptor(identity)?)),
                    Some(local),
                )
            }
            None => (None, None),
        };
        let limiter =
            HandshakeLimiter::new(settings.handshake_burst, settings.handshakes_per_minute);
        let shared = Arc::new(Shared {
            settings,
            registry,
            tun,
            table: RwLock::new(SessionTable::default()),
            limiter: Mutex::new(limiter),
            pending: AtomicUsize::new(0),
            metrics: ServerMetrics::default(),
            epoch: Instant::now(),
        });
        let (shutdown, _) = watch::channel(false);
        Ok(Self {
            endpoint,
            shared,
            shutdown,
            tcp: Arc::new(Mutex::new(tcp)),
            tcp_addr,
        })
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Address of the TLS/TCP listener, if enabled.
    pub fn local_tcp_addr(&self) -> Option<SocketAddr> {
        self.tcp_addr
    }

    pub fn metrics(&self) -> &ServerMetrics {
        &self.shared.metrics
    }

    pub fn session_count(&self) -> usize {
        self.shared.table.read().unwrap().by_device.len()
    }

    pub fn sessions(&self) -> Vec<SessionInfo> {
        let table = self.shared.table.read().unwrap();
        table
            .by_device
            .values()
            .map(|s| SessionInfo {
                session_id: s.id,
                transport: match s.link {
                    Link::Quic(_) => "nqx-quic",
                    Link::Stream(_) => "nqx-tls",
                },
                device_id: s.device_id.clone(),
                ipv4: s.ipv4,
                ipv6: s.ipv6,
                remote: s.remote(),
                mtu: s.mtu,
                age: s.started.elapsed(),
                rtt: s.rtt(),
                rx_bytes: s.counters.rx_bytes.load(Ordering::Relaxed),
                tx_bytes: s.counters.tx_bytes.load(Ordering::Relaxed),
                rx_packets: s.counters.rx_packets.load(Ordering::Relaxed),
                tx_packets: s.counters.tx_packets.load(Ordering::Relaxed),
            })
            .collect()
    }

    /// Closes all sessions of a device (e.g. after revocation).
    pub fn kick_device(&self, device_id: &str, code: ErrorCode, reason: &str) -> bool {
        let s = self
            .shared
            .table
            .read()
            .unwrap()
            .by_device
            .get(device_id)
            .cloned();
        if let Some(s) = s {
            s.close(code, reason);
            self.shared.table.write().unwrap().remove(&s);
            true
        } else {
            false
        }
    }

    /// Runs until [`NqxServer::shutdown`] is called.
    pub async fn run(&self) {
        let tun_task = tokio::spawn(tun_reader(self.shared.clone()));
        let tcp_task = self.tcp.lock().unwrap().take().map(|(listener, acceptor)| {
            tokio::spawn(crate::stream::accept_loop(
                self.shared.clone(),
                listener,
                acceptor,
                self.shutdown.subscribe(),
            ))
        });
        let mut stop = self.shutdown.subscribe();
        loop {
            tokio::select! {
                _ = stop.changed() => break,
                incoming = self.endpoint.accept() => {
                    let Some(incoming) = incoming else { break };
                    self.admit(incoming);
                }
            }
        }
        tun_task.abort();
        if let Some(t) = tcp_task {
            t.abort();
        }
    }

    fn admit(&self, incoming: quinn::Incoming) {
        let sh = &self.shared;
        let ip = incoming.remote_address().ip();
        let validated = incoming.remote_address_validated();
        let pending = sh.pending.load(Ordering::Relaxed);
        if !validated && pending >= sh.settings.retry_threshold {
            // Under load: stateless Retry proves the source address before we
            // spend any state or crypto on it; spoofed floods never complete it.
            if incoming.retry().is_ok() {
                sh.metrics.retries_sent.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        if !sh.limiter.lock().unwrap().allow(ip, Instant::now()) {
            if validated {
                sh.metrics
                    .refused_rate_limit
                    .fetch_add(1, Ordering::Relaxed);
                incoming.refuse();
            } else if incoming.retry().is_ok() {
                // Do not refuse unvalidated sources: an attacker spoofing a
                // victim's address must not be able to lock the victim out.
                sh.metrics.retries_sent.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        sh.pending.fetch_add(1, Ordering::Relaxed);
        let sh = sh.clone();
        tokio::spawn(async move {
            let res = handle_connection(sh.clone(), incoming).await;
            if let Err(e) = res {
                debug!(error = %e, "connection ended during setup");
            }
        });
    }

    /// Graceful shutdown: tells clients to come back later, then closes.
    pub async fn shutdown(&self, retry_after: Duration) {
        let _ = self.shutdown.send(true);
        let sessions: Vec<_> = self
            .shared
            .table
            .read()
            .unwrap()
            .by_device
            .values()
            .cloned()
            .collect();
        let reason = format!(
            "server restarting; retry after {} ms",
            retry_after.as_millis()
        );
        for s in sessions {
            s.close(ErrorCode::ServerShutdown, &reason);
        }
        self.endpoint.close(
            VarInt::from_u32(u32::from(ErrorCode::ServerShutdown.to_u16())),
            b"shutdown",
        );
        let _ = tokio::time::timeout(Duration::from_secs(3), self.endpoint.wait_idle()).await;
    }
}

#[derive(Debug, thiserror::Error)]
enum SetupError {
    #[error("handshake: {0}")]
    Handshake(String),
    #[error("timeout waiting for {0}")]
    Timeout(&'static str),
    #[error("rejected: {0}")]
    Rejected(ErrorCode),
    #[error("control stream: {0}")]
    Read(#[from] ReadError),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
}

fn close_code(code: ErrorCode) -> VarInt {
    VarInt::from_u32(u32::from(code.to_u16()))
}

struct PendingGuard<'a>(&'a AtomicUsize);
impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn handle_connection<T: PacketIo>(
    sh: Arc<Shared<T>>,
    incoming: quinn::Incoming,
) -> Result<(), SetupError> {
    let guard = PendingGuard(&sh.pending);
    let connecting = incoming
        .accept()
        .map_err(|e| SetupError::Handshake(e.to_string()))?;
    let conn = match tokio::time::timeout(sh.settings.handshake_timeout, connecting).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => {
            sh.metrics.handshakes_failed.fetch_add(1, Ordering::Relaxed);
            return Err(SetupError::Handshake(e.to_string()));
        }
        Err(_) => {
            sh.metrics.handshakes_failed.fetch_add(1, Ordering::Relaxed);
            return Err(SetupError::Timeout("TLS handshake"));
        }
    };
    let res = setup_session(&sh, &conn).await;
    drop(guard);
    match res {
        Ok((session, send, recv)) => {
            sh.metrics.handshakes_ok.fetch_add(1, Ordering::Relaxed);
            run_session(sh, session, send, recv).await;
            Ok(())
        }
        Err(e) => {
            sh.metrics.handshakes_failed.fetch_add(1, Ordering::Relaxed);
            if let SetupError::Rejected(code) = &e {
                debug!(%code, remote = %conn.remote_address(), "session rejected");
            } else {
                conn.close(close_code(ErrorCode::ProtocolViolation), b"setup failed");
            }
            Err(e)
        }
    }
}

/// Sends ERROR on the control stream and closes the connection with the same code.
async fn reject(
    conn: &Connection,
    send: Option<&mut quinn::SendStream>,
    code: ErrorCode,
    reason: &str,
    retry_after: Option<Duration>,
) -> SetupError {
    if let Some(send) = send {
        let msg = ControlMessage::Error(CloseInfo {
            code,
            reason: Some(reason.chars().take(200).collect()),
            retry_after_ms: retry_after.map(|d| d.as_millis().min(86_400_000) as u32),
        });
        let _ = write_message(send, &msg).await;
        let _ = send.finish();
        // Give the frame a moment to leave before CONNECTION_CLOSE discards it.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    conn.close(close_code(code), reason.as_bytes());
    SetupError::Rejected(code)
}

async fn setup_session<T: PacketIo>(
    sh: &Arc<Shared<T>>,
    conn: &Connection,
) -> Result<(Arc<Session>, quinn::SendStream, quinn::RecvStream), SetupError> {
    // 1. Authorise the TLS-authenticated device key.
    let pin = conn
        .peer_identity()
        .and_then(|any| {
            any.downcast::<Vec<rustls_pki_types::CertificateDer<'static>>>()
                .ok()
        })
        .and_then(|certs| certs.first().and_then(|c| cert_pin(c).ok()));
    let Some(pin) = pin else {
        return Err(reject(
            conn,
            None,
            ErrorCode::AuthFailed,
            "no client certificate",
            None,
        )
        .await);
    };
    let grant = match sh.registry.authorize(&pin) {
        AuthDecision::Allow(g) => g,
        AuthDecision::Unknown => {
            sh.metrics.auth_unknown.fetch_add(1, Ordering::Relaxed);
            info!(pin = %&pin.to_hex()[..16], remote = %conn.remote_address(), "unknown device key");
            return Err(reject(
                conn,
                None,
                ErrorCode::AuthFailed,
                "device is not registered on this server",
                None,
            )
            .await);
        }
        AuthDecision::Revoked => {
            sh.metrics.auth_revoked.fetch_add(1, Ordering::Relaxed);
            info!(pin = %&pin.to_hex()[..16], "revoked device attempted to connect");
            return Err(reject(
                conn,
                None,
                ErrorCode::DeviceRevoked,
                "access for this device was revoked",
                None,
            )
            .await);
        }
        AuthDecision::Suspended => {
            sh.metrics.auth_suspended.fetch_add(1, Ordering::Relaxed);
            info!(pin = %&pin.to_hex()[..16], "suspended device attempted to connect");
            return Err(reject(
                conn,
                None,
                ErrorCode::SubscriptionInactive,
                SUSPENDED_REASON,
                None,
            )
            .await);
        }
    };

    // 2. Control stream + CLIENT_HELLO.
    let (mut send, mut recv) =
        match tokio::time::timeout(sh.settings.hello_timeout, conn.accept_bi()).await {
            Err(_) => {
                return Err(reject(
                    conn,
                    None,
                    ErrorCode::HelloTimeout,
                    "control stream not opened in time",
                    None,
                )
                .await)
            }
            Ok(Err(e)) => return Err(SetupError::Handshake(e.to_string())),
            Ok(Ok(streams)) => streams,
        };
    let hello = match tokio::time::timeout(
        sh.settings.hello_timeout,
        read_record(&mut recv, Binding::Quic),
    )
    .await
    {
        Err(_) => {
            return Err(reject(
                conn,
                Some(&mut send),
                ErrorCode::HelloTimeout,
                "CLIENT_HELLO not received in time",
                None,
            )
            .await)
        }
        Ok(Err(ReadError::Decode(e))) => {
            return Err(reject(conn, Some(&mut send), e.error_code(), &e.to_string(), None).await)
        }
        Ok(Err(e)) => return Err(e.into()),
        Ok(Ok(OwnedRecord::Control(ControlMessage::ClientHello(h)))) => h,
        Ok(Ok(_)) => {
            return Err(reject(
                conn,
                Some(&mut send),
                ErrorCode::ProtocolViolation,
                "first message must be CLIENT_HELLO",
                None,
            )
            .await)
        }
    };

    // 3. Negotiate. Only capacity that survives a black-hole reset counts.
    let max_dgram = guaranteed_datagram(conn, sh.settings.quic.min_mtu);
    let params = match negotiate(&sh.settings, &hello, &grant, max_dgram) {
        Ok(p) => p,
        Err((code, why)) => return Err(reject(conn, Some(&mut send), code, &why, None).await),
    };
    let caps = params.caps;

    let session_id: [u8; 16] = rand::random();
    let server_hello = build_server_hello(&sh.settings, &params, session_id);

    let session = Arc::new(Session {
        id: session_id,
        device_id: grant.device_id.clone(),
        ipv4: params.ipv4,
        ipv6: params.ipv6,
        mtu: params.mtu,
        link: Link::Quic(conn.clone()),
        started: Instant::now(),
        counters: SessionCounters::default(),
    });

    if !caps.has(Capabilities::PROBE_ONLY) {
        // 4. Capacity check and registration (takeover of an older session).
        if let Registration::Full = sh.register(&session) {
            return Err(reject(
                conn,
                Some(&mut send),
                ErrorCode::ServerFull,
                "server is at capacity",
                Some(Duration::from_secs(30)),
            )
            .await);
        }
    }

    if let Err(e) = write_message(&mut send, &ControlMessage::ServerHello(server_hello)).await {
        sh.unregister(&session);
        return Err(e.into());
    }
    info!(
        device = %grant.device_id,
        remote = %conn.remote_address(),
        mtu = params.mtu,
        probe = caps.has(Capabilities::PROBE_ONLY),
        "session established"
    );
    Ok((session, send, recv))
}

pub(crate) fn build_server_hello(
    s: &ServerSettings,
    params: &Negotiated,
    session_id: [u8; 16],
) -> ServerHello {
    let caps = params.caps;
    ServerHello {
        revision: params.revision,
        session_id,
        capabilities: caps,
        mtu: params.mtu,
        keepalive_ms: s.quic.keepalive.as_millis() as u32,
        idle_timeout_ms: s.quic.idle_timeout.as_millis().clamp(1_000, 3_600_000) as u32,
        ipv4: params.ipv4.map(|a| (a, s.ipv4_prefix_len)),
        ipv6: params.ipv6.map(|a| (a, s.ipv6_prefix_len)),
        dns: if caps.has(Capabilities::PROBE_ONLY) {
            vec![]
        } else {
            s.dns.clone()
        },
        routes: s.routes.clone(),
        egress_ips: s.egress_ips.clone(),
        session_lifetime_s: s.session_lifetime.map(|d| d.as_secs() as u32),
        software: Some(s.software.clone()),
    }
}

#[derive(Debug)]
pub(crate) struct Negotiated {
    pub(crate) revision: u16,
    pub(crate) caps: Capabilities,
    pub(crate) mtu: u16,
    pub(crate) ipv4: Option<Ipv4Addr>,
    pub(crate) ipv6: Option<Ipv6Addr>,
}

pub(crate) fn negotiate(
    s: &ServerSettings,
    hello: &ClientHello,
    grant: &DeviceGrant,
    max_datagram: usize,
) -> Result<Negotiated, (ErrorCode, String)> {
    let revision = REVISION_MAX.min(hello.revision_max);
    if revision < REVISION_MIN.max(hello.revision_min) {
        return Err((
            ErrorCode::UnsupportedRevision,
            format!(
                "client supports revisions {}..={}, server supports {}..={}; update the {}",
                hello.revision_min,
                hello.revision_max,
                REVISION_MIN,
                REVISION_MAX,
                if hello.revision_min > REVISION_MAX {
                    "server"
                } else {
                    "client"
                }
            ),
        ));
    }
    let probe = hello.capabilities.has(Capabilities::PROBE_ONLY);
    let want4 = hello.capabilities.has(Capabilities::IPV4);
    let want6 = hello.capabilities.has(Capabilities::IPV6);
    let ipv4 = if want4 && !probe { grant.ipv4 } else { None };
    let ipv6 = if want6 && !probe { grant.ipv6 } else { None };
    if !probe && ipv4.is_none() && ipv6.is_none() {
        return Err((
            ErrorCode::AddressUnavailable,
            "no tunnel address of a supported family is assigned to this device".into(),
        ));
    }
    let mut caps = 0;
    if ipv4.is_some() {
        caps |= Capabilities::IPV4;
    }
    if ipv6.is_some() {
        caps |= Capabilities::IPV6;
    }
    if probe {
        caps |= Capabilities::PROBE_ONLY;
    }
    let path_limit = max_datagram
        .saturating_sub(nqx_proto::DATAGRAM_OVERHEAD)
        .min(u16::MAX as usize) as u16;
    let mtu = s
        .max_mtu
        .min(hello.requested_mtu.unwrap_or(MIN_TUNNEL_MTU))
        .min(path_limit);
    if mtu < MIN_TUNNEL_MTU && !probe {
        return Err((
            ErrorCode::MtuTooSmall,
            format!("network path carries at most {path_limit}-byte packets, tunnel needs {MIN_TUNNEL_MTU}"),
        ));
    }
    Ok(Negotiated {
        revision,
        caps: Capabilities(caps),
        mtu: mtu.max(MIN_TUNNEL_MTU),
        ipv4,
        ipv6,
    })
}

async fn run_session<T: PacketIo>(
    sh: Arc<Shared<T>>,
    session: Arc<Session>,
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
) {
    let probe = session.ipv4.is_none() && session.ipv6.is_none();
    let lifetime = if probe {
        Duration::from_secs(15)
    } else {
        sh.settings.session_lifetime.unwrap_or(Duration::MAX / 4)
    };
    let Link::Quic(conn) = &session.link else {
        unreachable!("QUIC session")
    };
    let conn = conn.clone();

    let control = async {
        let mut window_start = Instant::now();
        let mut count = 0u32;
        loop {
            match read_record(&mut recv, Binding::Quic).await {
                Ok(OwnedRecord::Control(ControlMessage::Ping(p))) => {
                    // At most 50 control messages per 10 s.
                    if window_start.elapsed() > Duration::from_secs(10) {
                        window_start = Instant::now();
                        count = 0;
                    }
                    count += 1;
                    if count > 50 {
                        return (ErrorCode::ProtocolViolation, "control message flood");
                    }
                    if write_message(&mut send, &ControlMessage::Pong(p))
                        .await
                        .is_err()
                    {
                        return (ErrorCode::NoError, "");
                    }
                }
                Ok(OwnedRecord::Control(ControlMessage::Close(c))) => {
                    debug!(device = %session.device_id, code = %c.code, "client closed session");
                    return (ErrorCode::NoError, "bye");
                }
                Ok(_) => return (ErrorCode::ProtocolViolation, "unexpected control message"),
                Err(ReadError::Decode(e)) => return (e.error_code(), "malformed control message"),
                Err(_) => return (ErrorCode::NoError, ""),
            }
        }
    };

    let data = datagram_loop(&sh, &session, &conn);

    let (code, reason) = tokio::select! {
        r = control => r,
        _ = data => (ErrorCode::NoError, ""),
        _ = tokio::time::sleep(lifetime) => if probe {
            (ErrorCode::ProbeComplete, "probe finished")
        } else {
            (ErrorCode::SessionExpired, "maximum session lifetime reached; reconnect")
        },
    };
    if conn.close_reason().is_none() {
        conn.close(close_code(code), reason.as_bytes());
    }
    sh.unregister(&session);
    info!(
        device = %session.device_id,
        rx = session.counters.rx_bytes.load(Ordering::Relaxed),
        tx = session.counters.tx_bytes.load(Ordering::Relaxed),
        reason = ?conn.close_reason().map(|r| r.to_string()),
        "session closed"
    );
}

/// Datagram capacity at the QUIC MTU floor (`min_mtu`): the size that stays
/// deliverable even after QUIC lowers its path MTU.
pub(crate) fn guaranteed_datagram(conn: &Connection, min_mtu: u16) -> usize {
    let current = conn.max_datagram_size().unwrap_or(0);
    let mtu = usize::from(conn.stats().path.current_mtu);
    current.saturating_sub(mtu.saturating_sub(usize::from(min_mtu)))
}

/// Echo replies allowed per session per second.
const ECHO_PER_SEC: u64 = 100;

impl SessionCounters {
    /// Simple per-second budget for echo replies.
    pub(crate) fn allow_echo(&self, now_ms: u64) -> bool {
        let window = now_ms / 1000;
        let packed = self.echo_window.load(Ordering::Relaxed);
        let (w, n) = (packed >> 32, packed & 0xffff_ffff);
        let next = if w == window {
            (window << 32) | (n + 1)
        } else {
            window << 32 | 1
        };
        self.echo_window.store(next, Ordering::Relaxed);
        (next & 0xffff_ffff) <= ECHO_PER_SEC
    }
}

/// Client → server datagrams (QUIC).
async fn datagram_loop<T: PacketIo>(sh: &Shared<T>, s: &Session, conn: &Connection) {
    let m = &sh.metrics;
    while let Ok(d) = conn.read_datagram().await {
        match parse_datagram(&d) {
            Ok(Datagram::IpPacket(p)) => sh.deliver_from_client(s, p).await,
            Ok(Datagram::EchoRequest(body)) => {
                if s.counters.allow_echo(sh.epoch.elapsed().as_millis() as u64) {
                    let _ = conn.send_datagram(nqx_proto::echo_reply(body).into());
                }
            }
            Ok(Datagram::EchoReply { .. }) => {
                m.drop_unknown_type.fetch_add(1, Ordering::Relaxed);
            }
            Ok(Datagram::Unknown(_)) => {
                m.drop_unknown_type.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {
                m.drop_malformed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// TUN → clients: one task reads the device and dispatches by destination.
async fn tun_reader<T: PacketIo>(sh: Arc<Shared<T>>) {
    let cap = 1 + usize::from(sh.settings.max_mtu).max(1500) + 64;
    loop {
        let mut buf = BytesMut::zeroed(cap);
        buf[0] = dgram_type::IP_PACKET;
        let n = match sh.tun.recv(&mut buf[1..]).await {
            Ok(n) => n,
            Err(e) => {
                warn!(error = %e, "TUN read failed");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        buf.truncate(1 + n);
        let Ok(info) = ip::parse(&buf[1..]) else {
            sh.metrics.drop_malformed.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let session = sh.table.read().unwrap().by_addr.get(&info.dst).cloned();
        let Some(s) = session else {
            sh.metrics.drop_no_session.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        // Effective limit: negotiated MTU, further bounded by what the path
        // can currently carry (QUIC PMTUD may lower it after black-holing).
        let limit = usize::from(s.mtu).min(s.path_limit());
        if n > limit {
            send_ptb(
                &sh,
                &s,
                &buf[1..],
                &info,
                limit.min(u16::MAX as usize) as u16,
            )
            .await;
            continue;
        }
        match s.send_datagram(buf.freeze()) {
            Ok(()) => {
                s.counters.tx_packets.fetch_add(1, Ordering::Relaxed);
                s.counters.tx_bytes.fetch_add(n as u64, Ordering::Relaxed);
                sh.metrics.tx_packets.fetch_add(1, Ordering::Relaxed);
                sh.metrics.tx_bytes.fetch_add(n as u64, Ordering::Relaxed);
            }
            Err(SendFail::TooLarge) => {
                // Path MTU shrank between the check and the send.
                sh.metrics.drop_too_big.fetch_add(1, Ordering::Relaxed);
            }
            Err(SendFail::Closed | SendFail::Congested) => {
                sh.metrics.drop_send_failed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Tells the original sender to use a smaller packet size (rate limited per session).
async fn send_ptb<T: PacketIo>(
    sh: &Shared<T>,
    s: &Session,
    pkt: &[u8],
    info: &ip::IpInfo,
    mtu: u16,
) {
    sh.metrics.drop_too_big.fetch_add(1, Ordering::Relaxed);
    let now_ms = sh.epoch.elapsed().as_millis() as u64;
    let last = s.counters.last_ptb_ms.load(Ordering::Relaxed);
    if now_ms.saturating_sub(last) < 100 {
        return;
    }
    s.counters.last_ptb_ms.store(now_ms, Ordering::Relaxed);
    let from = match info.src {
        IpAddr::V4(_) if mtu >= 576 => sh.settings.gateway_v4.map(IpAddr::V4),
        // IPv6 nodes never go below 1280 (RFC 8200); such a path is unusable.
        IpAddr::V6(_) if mtu >= MIN_TUNNEL_MTU => sh.settings.gateway_v6.map(IpAddr::V6),
        _ => None,
    };
    if let Some(from) = from {
        if let Some(icmp) = ip::packet_too_big(pkt, info, mtu, from) {
            if sh.tun.send(&icmp).await.is_ok() {
                sh.metrics.icmp_ptb_sent.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_enforces_burst_and_refills() {
        let mut l = HandshakeLimiter::new(3, 60);
        let ip: IpAddr = "198.51.100.7".parse().unwrap();
        let t0 = Instant::now();
        assert!(l.allow(ip, t0));
        assert!(l.allow(ip, t0));
        assert!(l.allow(ip, t0));
        assert!(!l.allow(ip, t0), "burst exhausted");
        assert!(
            l.allow(ip, t0 + Duration::from_millis(1100)),
            "1 token/s refill"
        );
        // Another address has its own bucket.
        assert!(l.allow("198.51.100.8".parse().unwrap(), t0));
    }

    #[test]
    fn limiter_groups_ipv6_by_64() {
        let mut l = HandshakeLimiter::new(1, 1);
        let t0 = Instant::now();
        assert!(l.allow("2001:db8:1:2::1".parse().unwrap(), t0));
        assert!(
            !l.allow("2001:db8:1:2::ffff".parse().unwrap(), t0),
            "same /64"
        );
        assert!(
            l.allow("2001:db8:1:3::1".parse().unwrap(), t0),
            "different /64"
        );
    }

    fn grant() -> DeviceGrant {
        DeviceGrant {
            device_id: "d1".into(),
            ipv4: Some(Ipv4Addr::new(10, 67, 0, 2)),
            ipv6: None,
        }
    }

    fn hello(min: u16, max: u16, caps: u32, mtu: Option<u16>) -> ClientHello {
        ClientHello {
            revision_min: min,
            revision_max: max,
            capabilities: Capabilities(caps),
            requested_mtu: mtu,
            software: None,
            platform: None,
        }
    }

    #[test]
    fn negotiation_rules() {
        let s = ServerSettings::default();
        let both = Capabilities::IPV4 | Capabilities::IPV6;
        // Normal case: v4 only because the grant has no v6.
        let n = negotiate(&s, &hello(1, 1, both, Some(1400)), &grant(), 1400).unwrap();
        assert_eq!(n.ipv4, Some(Ipv4Addr::new(10, 67, 0, 2)));
        assert_eq!(n.ipv6, None);
        assert_eq!(n.mtu, 1380, "server max wins");
        // Path limit wins when smaller.
        let n = negotiate(&s, &hello(1, 1, both, Some(1400)), &grant(), 1300).unwrap();
        assert_eq!(n.mtu, 1299);
        // Path too small.
        let e = negotiate(&s, &hello(1, 1, both, None), &grant(), 1200).unwrap_err();
        assert_eq!(e.0, ErrorCode::MtuTooSmall);
        // Future-only client.
        let e = negotiate(&s, &hello(5, 9, both, None), &grant(), 1400).unwrap_err();
        assert_eq!(e.0, ErrorCode::UnsupportedRevision);
        assert!(e.1.contains("update the server"));
        // Client asks only for IPv6 but none assigned.
        let e = negotiate(&s, &hello(1, 1, Capabilities::IPV6, None), &grant(), 1400).unwrap_err();
        assert_eq!(e.0, ErrorCode::AddressUnavailable);
        // Probe sessions get no addresses.
        let n = negotiate(
            &s,
            &hello(1, 2, Capabilities::PROBE_ONLY | both, None),
            &grant(),
            1400,
        )
        .unwrap();
        assert!(n.ipv4.is_none() && n.caps.has(Capabilities::PROBE_ONLY));
        assert_eq!(n.revision, 1);
    }
}
