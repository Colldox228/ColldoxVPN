//! NQX client over QUIC (NQX_SPEC.md §7.2 "Client behaviour").

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::BytesMut;
use nqx_proto::consts::{MIN_TUNNEL_MTU, REVISION_MAX, REVISION_MIN};
use nqx_proto::datagram::dgram_type;
use nqx_proto::{
    ip, parse_datagram, Binding, Capabilities, ClientHello, CloseInfo, ControlMessage, Datagram,
    ErrorCode, Ping, Platform, RetryClass, ServerHello,
};
use quinn::{Connection, ConnectionError, Endpoint, TransportErrorCode, VarInt};
use tokio::sync::oneshot;
use tracing::{debug, info};

use crate::config::{QuicParams, Side};
use crate::control::{read_record, write_message, OwnedRecord, ReadError};
use crate::identity::{Identity, KeyPin};
use crate::packet_io::PacketIo;
use crate::{net, tls};

#[derive(Debug, Clone)]
pub struct ClientSettings {
    pub server: SocketAddr,
    pub server_pins: Vec<KeyPin>,
    pub requested_mtu: u16,
    pub want_ipv4: bool,
    pub want_ipv6: bool,
    /// Authenticate and measure only; no tunnel addresses are assigned.
    pub probe_only: bool,
    pub software: String,
    pub platform: Platform,
    pub quic: QuicParams,
    pub connect_timeout: Duration,
    /// Called with every socket the client opens, before it is used.
    pub socket_hook: Option<SocketHook>,
}

/// Lets the platform adjust a socket before use. Android excludes it from
/// the VPN (`VpnService.protect`) so tunnel traffic does not loop into the
/// tunnel. Returning `false` aborts the connection attempt.
#[derive(Clone)]
pub struct SocketHook(pub Arc<dyn Fn(i32) -> bool + Send + Sync>);

impl std::fmt::Debug for SocketHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SocketHook")
    }
}

impl SocketHook {
    /// Applies the hook to a socket.
    #[cfg(unix)]
    pub fn apply<S: std::os::fd::AsRawFd>(&self, s: &S) -> std::io::Result<()> {
        if (self.0)(s.as_raw_fd()) {
            Ok(())
        } else {
            Err(std::io::Error::other("socket hook rejected the socket"))
        }
    }

    #[cfg(not(unix))]
    pub fn apply<S>(&self, _s: &S) -> std::io::Result<()> {
        Ok(())
    }
}

impl ClientSettings {
    pub fn new(server: SocketAddr, server_pins: Vec<KeyPin>) -> Self {
        Self {
            server,
            server_pins,
            requested_mtu: 1380,
            want_ipv4: true,
            want_ipv6: true,
            probe_only: false,
            software: concat!("nyqorix-client/", env!("CARGO_PKG_VERSION")).into(),
            platform: Platform::LINUX,
            quic: QuicParams::default(),
            connect_timeout: Duration::from_secs(8),
            socket_hook: None,
        }
    }
}

/// Why a connection attempt failed — precise enough to explain to a user and
/// to drive the reconnect policy (see `nyqorix-netadapt`).
#[derive(Debug, Clone, thiserror::Error)]
pub enum ConnectError {
    #[error(
        "no answer from the server within {0:?} (server down, or UDP to this port is blocked)"
    )]
    Timeout(Duration),
    #[error("server identity does not match the profile (possible interception, or the profile is outdated)")]
    PinMismatch,
    #[error("server does not support protocol nqx/1 (incompatible versions)")]
    Incompatible,
    #[error("server refused the connection: {code}: {reason}")]
    Rejected {
        code: ErrorCode,
        reason: String,
        retry_after: Option<Duration>,
    },
    #[error("server is busy and refused the connection")]
    Refused,
    #[error("network error: {0}")]
    Network(String),
    #[error("handshake was interrupted: {0}")]
    Interrupted(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error(
        "the network path does not carry {0}-byte tunnel packets over UDP (try another transport)"
    )]
    PathMtu(u16),
    #[error("local configuration error: {0}")]
    Config(String),
}

impl ConnectError {
    /// Whether retrying automatically can help.
    pub fn retry_class(&self) -> RetryClass {
        match self {
            ConnectError::PinMismatch | ConnectError::Incompatible | ConnectError::Config(_) => {
                RetryClass::Permanent
            }
            ConnectError::Rejected { code, .. } => code.retry_class(),
            _ => RetryClass::Transient,
        }
    }

    /// Stable short identifier (used by UIs and the network adaptation module).
    pub fn kind(&self) -> &'static str {
        match self {
            ConnectError::Timeout(_) => "timeout",
            ConnectError::PinMismatch => "pin_mismatch",
            ConnectError::Incompatible => "incompatible",
            ConnectError::Rejected { code, .. } => code.name(),
            ConnectError::Refused => "refused",
            ConnectError::Network(_) => "network",
            ConnectError::Interrupted(_) => "interrupted",
            ConnectError::Protocol(_) => "protocol",
            ConnectError::PathMtu(_) => "path_mtu",
            ConnectError::Config(_) => "config",
        }
    }
}

/// TLS alert codes appear as QUIC CRYPTO_ERROR 0x100 + alert.
const ALERT_NO_APPLICATION_PROTOCOL: u8 = 120;

fn classify(e: &ConnectionError, pin_mismatch: bool, timeout: Duration) -> ConnectError {
    if pin_mismatch {
        return ConnectError::PinMismatch;
    }
    match e {
        ConnectionError::ApplicationClosed(ac) => ConnectError::Rejected {
            code: ErrorCode::from_u16(
                u16::try_from(ac.error_code.into_inner()).unwrap_or(u16::MAX),
            ),
            reason: String::from_utf8_lossy(&ac.reason)
                .chars()
                .filter(|c| !c.is_control())
                .take(256)
                .collect(),
            retry_after: None,
        },
        ConnectionError::ConnectionClosed(cc) => {
            if cc.error_code == TransportErrorCode::crypto(ALERT_NO_APPLICATION_PROTOCOL) {
                ConnectError::Incompatible
            } else if cc.error_code == TransportErrorCode::CONNECTION_REFUSED {
                ConnectError::Refused
            } else {
                ConnectError::Protocol(format!("server closed: {cc}"))
            }
        }
        ConnectionError::VersionMismatch => ConnectError::Incompatible,
        ConnectionError::TimedOut => ConnectError::Timeout(timeout),
        ConnectionError::Reset => {
            ConnectError::Interrupted("stateless reset (server lost the connection state)".into())
        }
        ConnectionError::TransportError(te) => ConnectError::Protocol(te.to_string()),
        ConnectionError::LocallyClosed => ConnectError::Interrupted("closed locally".into()),
        ConnectionError::CidsExhausted => ConnectError::Protocol("connection IDs exhausted".into()),
    }
}

/// How an established session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEnd {
    /// Server closed with an NQX code (revoked, replaced, shutdown, …).
    Closed {
        code: ErrorCode,
        reason: String,
    },
    /// No packets for longer than the idle timeout: the path is dead.
    IdleTimeout,
    /// Server no longer knows the connection (e.g. it restarted).
    Reset,
    /// We closed it.
    Local,
    /// Local TUN device failed.
    TunError(String),
    Other(String),
}

impl SessionEnd {
    pub fn retry_class(&self) -> RetryClass {
        match self {
            SessionEnd::Closed { code, .. } => code.retry_class(),
            SessionEnd::Local => RetryClass::None,
            SessionEnd::TunError(_) => RetryClass::Permanent,
            _ => RetryClass::Transient,
        }
    }
}

#[derive(Debug, Default)]
pub struct ClientCounters {
    pub tx_packets: AtomicU64,
    pub tx_bytes: AtomicU64,
    pub rx_packets: AtomicU64,
    pub rx_bytes: AtomicU64,
    pub drops: AtomicU64,
    pub migrations: AtomicU64,
}

#[derive(Debug, Clone, Default)]
pub struct ClientStats {
    pub rtt: Duration,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub tx_packets: u64,
    pub rx_packets: u64,
    pub drops: u64,
    pub udp_tx_datagrams: u64,
    pub udp_rx_datagrams: u64,
    pub lost_packets: u64,
    pub sent_packets: u64,
    pub congestion_events: u64,
    pub cwnd: u64,
    pub path_mtu: u16,
    pub migrations: u64,
    pub age: Duration,
}

pub struct ClientSession {
    endpoint: Endpoint,
    conn: Connection,
    hello: ServerHello,
    control_tx: tokio::sync::Mutex<quinn::SendStream>,
    control_rx: Mutex<Option<quinn::RecvStream>>,
    pings: Mutex<HashMap<u64, oneshot::Sender<()>>>,
    next_ping: AtomicU64,
    echoes: Mutex<HashMap<u32, oneshot::Sender<()>>>,
    next_echo: std::sync::atomic::AtomicU32,
    counters: ClientCounters,
    started: Instant,
    server_close: Mutex<Option<CloseInfo>>,
    closing: AtomicBool,
}

/// Sends full-size ECHO datagrams until one comes back: proves the path
/// carries tunnel-MTU packets before the tunnel is reported as up.
async fn validate_path_mtu(conn: &Connection, mtu: u16) -> bool {
    let size = 1 + usize::from(mtu);
    for attempt in 0..3u32 {
        let id = 0xffff_0000 | attempt;
        if conn
            .send_datagram(nqx_proto::echo_request(id, 0, size).into())
            .is_err()
        {
            return false;
        }
        let wait = async {
            loop {
                match conn.read_datagram().await {
                    Ok(d) => {
                        if let Ok(Datagram::EchoReply { id: rid, len, .. }) = parse_datagram(&d) {
                            if rid == id && len == size {
                                return true;
                            }
                        }
                    }
                    Err(_) => return false,
                }
            }
        };
        if let Ok(ok) = tokio::time::timeout(Duration::from_millis(800), wait).await {
            return ok;
        }
    }
    false
}

/// Connects, authenticates and completes the NQX handshake.
///
/// `socket` lets the caller supply a pre-configured socket (Android passes a
/// socket that was excluded from the VPN with `VpnService.protect`).
pub async fn connect(
    settings: &ClientSettings,
    identity: &Identity,
    socket: Option<std::net::UdpSocket>,
) -> Result<Arc<ClientSession>, ConnectError> {
    let (tls, mismatch) = tls::client_config(identity, settings.server_pins.clone())
        .map_err(|e| ConnectError::Config(e.to_string()))?;
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .map_err(|e| ConnectError::Config(e.to_string()))?;
    let mut cc = quinn::ClientConfig::new(Arc::new(crypto));
    cc.transport_config(Arc::new(settings.quic.transport_config(Side::Client)));

    let socket = match socket {
        Some(s) => s,
        None => net::bind_udp(net::any_local_for(settings.server))
            .map_err(|e| ConnectError::Network(e.to_string()))?,
    };
    if let Some(hook) = &settings.socket_hook {
        hook.apply(&socket)
            .map_err(|e| ConnectError::Network(e.to_string()))?;
    }
    let endpoint = Endpoint::new(
        quinn::EndpointConfig::default(),
        None,
        socket,
        Arc::new(quinn::TokioRuntime),
    )
    .map_err(|e| ConnectError::Network(e.to_string()))?;
    // The server name is not sent (SNI disabled) and not checked (pinning).
    let connecting = endpoint
        .connect_with(cc, settings.server, "nyqorix")
        .map_err(|e| ConnectError::Config(e.to_string()))?;

    let deadline = settings.connect_timeout;
    let conn = match tokio::time::timeout(deadline, connecting).await {
        Err(_) => {
            endpoint.close(VarInt::from_u32(0), b"");
            return Err(if mismatch.load(Ordering::Relaxed) {
                ConnectError::PinMismatch
            } else {
                ConnectError::Timeout(deadline)
            });
        }
        Ok(Err(e)) => return Err(classify(&e, mismatch.load(Ordering::Relaxed), deadline)),
        Ok(Ok(c)) => c,
    };

    let lost = |conn: &Connection| -> ConnectError {
        match conn.close_reason() {
            Some(e) => classify(&e, false, deadline),
            None => ConnectError::Interrupted("control stream closed".into()),
        }
    };

    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|e| classify(&e, false, deadline))?;
    let mut caps = 0;
    if settings.want_ipv4 {
        caps |= Capabilities::IPV4;
    }
    if settings.want_ipv6 {
        caps |= Capabilities::IPV6;
    }
    if settings.probe_only {
        caps |= Capabilities::PROBE_ONLY;
    }
    let hello = ControlMessage::ClientHello(ClientHello {
        revision_min: REVISION_MIN,
        revision_max: REVISION_MAX,
        capabilities: Capabilities(caps),
        requested_mtu: Some(settings.requested_mtu.max(MIN_TUNNEL_MTU)),
        software: Some(settings.software.chars().take(64).collect()),
        platform: Some(settings.platform),
    });
    write_message(&mut send, &hello)
        .await
        .map_err(|_| lost(&conn))?;

    let reply = match tokio::time::timeout(deadline, read_record(&mut recv, Binding::Quic)).await {
        Err(_) => return Err(ConnectError::Timeout(deadline)),
        Ok(Err(ReadError::Decode(e))) => {
            conn.close(
                VarInt::from_u32(u32::from(e.error_code().to_u16())),
                b"bad SERVER_HELLO",
            );
            return Err(ConnectError::Protocol(e.to_string()));
        }
        Ok(Err(_)) => {
            // The server may have closed the connection with a code instead of
            // sending ERROR; wait briefly for the close frame to be processed.
            let _ = tokio::time::timeout(Duration::from_millis(500), conn.closed()).await;
            return Err(lost(&conn));
        }
        Ok(Ok(r)) => r,
    };
    let server_hello = match reply {
        OwnedRecord::Control(ControlMessage::ServerHello(h)) => h,
        OwnedRecord::Control(ControlMessage::Error(info))
        | OwnedRecord::Control(ControlMessage::Close(info)) => {
            return Err(ConnectError::Rejected {
                code: info.code,
                reason: info.reason.unwrap_or_default(),
                retry_after: info
                    .retry_after_ms
                    .map(|ms| Duration::from_millis(u64::from(ms))),
            });
        }
        other => {
            conn.close(
                VarInt::from_u32(u32::from(ErrorCode::ProtocolViolation.to_u16())),
                b"unexpected message",
            );
            return Err(ConnectError::Protocol(format!(
                "unexpected reply {other:?}"
            )));
        }
    };
    validate_server_hello(&server_hello, settings).map_err(|why| {
        conn.close(
            VarInt::from_u32(u32::from(ErrorCode::ProtocolViolation.to_u16())),
            why.as_bytes(),
        );
        ConnectError::Protocol(why)
    })?;
    if !settings.probe_only && !validate_path_mtu(&conn, server_hello.mtu).await {
        conn.close(
            VarInt::from_u32(u32::from(ErrorCode::MtuTooSmall.to_u16())),
            b"path MTU",
        );
        return Err(ConnectError::PathMtu(server_hello.mtu));
    }
    info!(
        server = %settings.server,
        mtu = server_hello.mtu,
        ipv4 = ?server_hello.ipv4,
        ipv6 = ?server_hello.ipv6,
        "NQX session established"
    );
    Ok(Arc::new(ClientSession {
        endpoint,
        conn,
        hello: server_hello,
        control_tx: tokio::sync::Mutex::new(send),
        control_rx: Mutex::new(Some(recv)),
        pings: Mutex::new(HashMap::new()),
        echoes: Mutex::new(HashMap::new()),
        next_echo: std::sync::atomic::AtomicU32::new(1),
        next_ping: AtomicU64::new(1),
        counters: ClientCounters::default(),
        started: Instant::now(),
        server_close: Mutex::new(None),
        closing: AtomicBool::new(false),
    }))
}

pub(crate) fn validate_server_hello(h: &ServerHello, s: &ClientSettings) -> Result<(), String> {
    if !(REVISION_MIN..=REVISION_MAX).contains(&h.revision) {
        return Err(format!(
            "server selected revision {} which was not offered",
            h.revision
        ));
    }
    if s.probe_only {
        return Ok(());
    }
    if h.ipv4.is_none() && h.ipv6.is_none() {
        return Err("server assigned no tunnel address".into());
    }
    if h.ipv4.is_some() && !s.want_ipv4 || h.ipv6.is_some() && !s.want_ipv6 {
        return Err("server assigned an address family that was not requested".into());
    }
    if h.mtu < MIN_TUNNEL_MTU {
        return Err("tunnel MTU below 1280".into());
    }
    Ok(())
}

impl ClientSession {
    pub fn server_hello(&self) -> &ServerHello {
        &self.hello
    }

    pub fn remote_address(&self) -> SocketAddr {
        self.conn.remote_address()
    }

    /// Runs the data plane until the session ends. Must be called once.
    pub async fn run<T: PacketIo>(self: &Arc<Self>, tun: Arc<T>) -> SessionEnd {
        let recv = self.control_rx.lock().unwrap().take();
        let Some(mut recv) = recv else {
            return SessionEnd::Other("run() called twice".into());
        };
        let me = self.clone();
        let control = async move {
            loop {
                match read_record(&mut recv, Binding::Quic).await {
                    Ok(OwnedRecord::Control(ControlMessage::Pong(p))) => {
                        if let Some(tx) = me.pings.lock().unwrap().remove(&p.id) {
                            let _ = tx.send(());
                        }
                    }
                    Ok(OwnedRecord::Control(
                        ControlMessage::Error(info) | ControlMessage::Close(info),
                    )) => {
                        *me.server_close.lock().unwrap() = Some(info);
                        return;
                    }
                    Ok(_) => {
                        me.conn.close(
                            VarInt::from_u32(u32::from(ErrorCode::ProtocolViolation.to_u16())),
                            b"unexpected message",
                        );
                        return;
                    }
                    Err(_) => return,
                }
            }
        };
        let tun_err = Arc::new(Mutex::new(None::<String>));
        let up = self.clone().pump_up(tun.clone(), tun_err.clone());
        let down = self.clone().pump_down(tun, tun_err.clone());
        tokio::select! {
            _ = control => {},
            _ = up => {},
            _ = down => {},
            _ = self.conn.closed() => {},
        }
        if let Some(e) = tun_err.lock().unwrap().take() {
            self.conn.close(
                VarInt::from_u32(u32::from(ErrorCode::ClientShutdown.to_u16())),
                b"tun error",
            );
            return SessionEnd::TunError(e);
        }
        // Give a CONNECTION_CLOSE that races with stream EOF time to land.
        let _ = tokio::time::timeout(Duration::from_millis(200), self.conn.closed()).await;
        self.end_reason()
    }

    fn end_reason(&self) -> SessionEnd {
        if self.closing.load(Ordering::Relaxed) {
            return SessionEnd::Local;
        }
        if let Some(info) = self.server_close.lock().unwrap().clone() {
            return SessionEnd::Closed {
                code: info.code,
                reason: info.reason.unwrap_or_default(),
            };
        }
        match self.conn.close_reason() {
            Some(ConnectionError::ApplicationClosed(ac)) => SessionEnd::Closed {
                code: ErrorCode::from_u16(
                    u16::try_from(ac.error_code.into_inner()).unwrap_or(u16::MAX),
                ),
                reason: String::from_utf8_lossy(&ac.reason)
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect(),
            },
            Some(ConnectionError::TimedOut) => SessionEnd::IdleTimeout,
            Some(ConnectionError::Reset) => SessionEnd::Reset,
            Some(ConnectionError::LocallyClosed) => SessionEnd::Local,
            Some(other) => SessionEnd::Other(other.to_string()),
            None => SessionEnd::Other("control stream ended".into()),
        }
    }

    /// TUN → server.
    async fn pump_up<T: PacketIo>(self: Arc<Self>, tun: Arc<T>, err: Arc<Mutex<Option<String>>>) {
        let cap = 1 + usize::from(self.hello.mtu) + 64;
        loop {
            let mut buf = BytesMut::zeroed(cap);
            buf[0] = dgram_type::IP_PACKET;
            let n = match tun.recv(&mut buf[1..]).await {
                Ok(n) => n,
                Err(e) => {
                    *err.lock().unwrap() = Some(e.to_string());
                    return;
                }
            };
            buf.truncate(1 + n);
            let limit = usize::from(self.hello.mtu)
                .min(self.conn.max_datagram_size().unwrap_or(0).saturating_sub(1));
            if n > limit {
                self.counters.drops.fetch_add(1, Ordering::Relaxed);
                if let Ok(info) = ip::parse(&buf[1..]) {
                    // Tell the local stack to use smaller packets.
                    if let Some(icmp) = ip::packet_too_big(&buf[1..], &info, limit as u16, info.dst)
                    {
                        let _ = tun.send(&icmp).await;
                    }
                }
                continue;
            }
            match self.conn.send_datagram(buf.freeze()) {
                Ok(()) => {
                    self.counters.tx_packets.fetch_add(1, Ordering::Relaxed);
                    self.counters
                        .tx_bytes
                        .fetch_add(n as u64, Ordering::Relaxed);
                }
                Err(quinn::SendDatagramError::ConnectionLost(_)) => return,
                Err(_) => {
                    self.counters.drops.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    /// Server → TUN.
    async fn pump_down<T: PacketIo>(self: Arc<Self>, tun: Arc<T>, err: Arc<Mutex<Option<String>>>) {
        let v4 = self.hello.ipv4.map(|(a, _)| IpAddr::V4(a));
        let v6 = self.hello.ipv6.map(|(a, _)| IpAddr::V6(a));
        while let Ok(d) = self.conn.read_datagram().await {
            let pkt = match parse_datagram(&d) {
                Ok(Datagram::IpPacket(pkt)) => pkt,
                Ok(Datagram::EchoReply { id, .. }) => {
                    if let Some(tx) = self.echoes.lock().unwrap().remove(&id) {
                        let _ = tx.send(());
                    }
                    continue;
                }
                _ => {
                    self.counters.drops.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            };
            match ip::parse(pkt) {
                Ok(info) if Some(info.dst) == v4 || Some(info.dst) == v6 => {}
                _ => {
                    self.counters.drops.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            }
            if let Err(e) = tun.send(pkt).await {
                *err.lock().unwrap() = Some(e.to_string());
                return;
            }
            self.counters.rx_packets.fetch_add(1, Ordering::Relaxed);
            self.counters
                .rx_bytes
                .fetch_add(pkt.len() as u64, Ordering::Relaxed);
        }
    }

    /// Sends one ECHO datagram of `size` bytes and waits for the reply. Unlike
    /// PING (reliable stream), a lost echo is not retransmitted, so repeated
    /// echoes measure real data-plane loss. Requires [`Self::run`] to be active.
    pub async fn echo(&self, size: usize, timeout: Duration) -> Option<Duration> {
        let id = self.next_echo.fetch_add(1, Ordering::Relaxed) & 0x7fff_ffff;
        let (tx, rx) = oneshot::channel();
        self.echoes.lock().unwrap().insert(id, tx);
        let start = Instant::now();
        let ts = self.started.elapsed().as_micros() as u64;
        let sent = self
            .conn
            .send_datagram(nqx_proto::echo_request(id, ts, size).into())
            .is_ok();
        let res = if sent {
            tokio::time::timeout(timeout, rx)
                .await
                .ok()
                .and_then(Result::ok)
        } else {
            None
        };
        self.echoes.lock().unwrap().remove(&id);
        res.map(|_| start.elapsed())
    }

    /// Measures round-trip time with an NQX PING over the control stream.
    pub async fn ping(&self, timeout: Duration) -> Option<Duration> {
        let id = self.next_ping.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pings.lock().unwrap().insert(id, tx);
        let start = Instant::now();
        let msg = ControlMessage::Ping(Ping {
            id,
            timestamp_us: self.started.elapsed().as_micros() as u64,
        });
        let sent = {
            let mut s = self.control_tx.lock().await;
            write_message(&mut *s, &msg).await.is_ok()
        };
        let res = if sent {
            tokio::time::timeout(timeout, rx)
                .await
                .ok()
                .and_then(Result::ok)
        } else {
            None
        };
        self.pings.lock().unwrap().remove(&id);
        res.map(|_| start.elapsed())
    }

    /// Moves the connection to a new local socket (network change). QUIC path
    /// validation keeps the session — no new handshake, same tunnel address.
    pub fn rebind(&self, socket: std::net::UdpSocket) -> std::io::Result<()> {
        self.endpoint.rebind(socket)?;
        self.counters.migrations.fetch_add(1, Ordering::Relaxed);
        debug!("rebound to a new local socket");
        Ok(())
    }

    pub fn stats(&self) -> ClientStats {
        let s = self.conn.stats();
        let c = &self.counters;
        ClientStats {
            rtt: s.path.rtt,
            tx_bytes: c.tx_bytes.load(Ordering::Relaxed),
            rx_bytes: c.rx_bytes.load(Ordering::Relaxed),
            tx_packets: c.tx_packets.load(Ordering::Relaxed),
            rx_packets: c.rx_packets.load(Ordering::Relaxed),
            drops: c.drops.load(Ordering::Relaxed),
            udp_tx_datagrams: s.udp_tx.datagrams,
            udp_rx_datagrams: s.udp_rx.datagrams,
            lost_packets: s.path.lost_packets,
            sent_packets: s.path.sent_packets,
            congestion_events: s.path.congestion_events,
            cwnd: s.path.cwnd,
            path_mtu: s.path.current_mtu,
            migrations: c.migrations.load(Ordering::Relaxed),
            age: self.started.elapsed(),
        }
    }

    /// Graceful close: CLOSE message, then QUIC CONNECTION_CLOSE.
    pub async fn close(&self) {
        self.closing.store(true, Ordering::Relaxed);
        let msg = ControlMessage::Close(CloseInfo {
            code: ErrorCode::ClientShutdown,
            reason: None,
            retry_after_ms: None,
        });
        if let Ok(mut s) =
            tokio::time::timeout(Duration::from_millis(200), self.control_tx.lock()).await
        {
            let _ = tokio::time::timeout(Duration::from_millis(200), write_message(&mut *s, &msg))
                .await;
        }
        self.conn.close(
            VarInt::from_u32(u32::from(ErrorCode::ClientShutdown.to_u16())),
            b"bye",
        );
        let _ = tokio::time::timeout(Duration::from_millis(500), self.endpoint.wait_idle()).await;
    }
}
