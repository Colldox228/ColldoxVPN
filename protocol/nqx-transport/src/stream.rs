//! NQX stream binding: TLS 1.3 over TCP (NQX_SPEC.md §4.3).
//!
//! For networks where UDP is unavailable. Control messages and IP packets
//! (DATAGRAM records) share one TLS stream. TCP retransmits lost packets, so
//! tunnelled TCP may suffer from "TCP over TCP" effects on lossy paths; this
//! binding is a fallback, not the preferred transport.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use nqx_proto::consts::{MIN_TUNNEL_MTU, REVISION_MAX, REVISION_MIN};
use nqx_proto::datagram::dgram_type;
use nqx_proto::message::msg_type;
use nqx_proto::{
    ip, parse_datagram, Binding, Capabilities, ClientHello, CloseInfo, ControlMessage, Datagram,
    ErrorCode, Ping,
};
use rustls_pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tracing::{debug, info};

use crate::client::{ClientSettings, ClientStats, ConnectError, SessionEnd};
use crate::control::{read_record, write_message, OwnedRecord, ReadError};
use crate::identity::{cert_pin, Identity};
use crate::packet_io::PacketIo;
use crate::server::{
    negotiate, AuthDecision, Link, Registration, SendFail, Session, SessionCounters, Shared,
};
use crate::tls;

const OUT_QUEUE: usize = 1024;
const WRITE_BATCH: usize = 64 * 1024;

pub(crate) enum Out {
    /// A datagram (type byte + body); the writer adds the record header.
    Datagram(Bytes),
    /// A fully encoded control message.
    Control(Vec<u8>),
}

/// Writes queued records, batching everything already queued into one TLS
/// write (fewer syscalls and TLS records under load).
async fn writer<W: AsyncWrite + Unpin>(mut w: W, mut rx: mpsc::Receiver<Out>) {
    let mut buf = Vec::with_capacity(WRITE_BATCH + 16 * 1024);
    while let Some(first) = rx.recv().await {
        let mut next = Some(first);
        while let Some(o) = next.take() {
            match o {
                Out::Datagram(d) => {
                    buf.extend_from_slice(&[msg_type::DATAGRAM, 0]);
                    buf.extend_from_slice(&(d.len() as u16).to_be_bytes());
                    buf.extend_from_slice(&d);
                }
                Out::Control(v) => buf.extend_from_slice(&v),
            }
            if buf.len() < WRITE_BATCH {
                next = rx.try_recv().ok();
            }
        }
        if w.write_all(&buf).await.is_err() || w.flush().await.is_err() {
            return;
        }
        buf.clear();
    }
    let _ = w.shutdown().await;
}

/// Server-side handle of a stream session.
pub(crate) struct StreamLink {
    pub(crate) remote: SocketAddr,
    out: mpsc::Sender<Out>,
    close_tx: watch::Sender<Option<ErrorCode>>,
    rtt_us: AtomicU64,
}

impl StreamLink {
    pub(crate) fn close(&self, code: ErrorCode, reason: &str) {
        let msg = ControlMessage::Close(CloseInfo {
            code,
            reason: Some(reason.chars().take(200).collect()),
            retry_after_ms: None,
        });
        if let Ok(b) = msg.encode() {
            let _ = self.out.try_send(Out::Control(b));
        }
        let _ = self.close_tx.send(Some(code));
    }

    pub(crate) fn rtt(&self) -> Duration {
        Duration::from_micros(self.rtt_us.load(Ordering::Relaxed))
    }

    pub(crate) fn send_datagram(&self, d: Bytes) -> Result<(), SendFail> {
        self.out.try_send(Out::Datagram(d)).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => SendFail::Congested,
            mpsc::error::TrySendError::Closed(_) => SendFail::Closed,
        })
    }
}

// ---------------------------------------------------------------- server ---

pub(crate) async fn accept_loop<T: PacketIo>(
    sh: Arc<Shared<T>>,
    listener: TcpListener,
    acceptor: TlsAcceptor,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            r = listener.accept() => {
                let Ok((tcp, remote)) = r else { continue };
                // TCP's handshake already proved the source address.
                if !sh.limiter.lock().unwrap().allow(remote.ip(), Instant::now()) {
                    sh.metrics.refused_rate_limit.fetch_add(1, Ordering::Relaxed);
                    drop(tcp);
                    continue;
                }
                let sh = sh.clone();
                let acceptor = acceptor.clone();
                sh.pending.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    if let Err(e) = handle_tcp(sh, tcp, remote, acceptor).await {
                        debug!(%remote, error = %e, "stream session setup failed");
                    }
                });
            }
        }
    }
}

async fn send_error<W: AsyncWrite + Unpin>(
    w: &mut W,
    code: ErrorCode,
    reason: &str,
    retry_after: Option<Duration>,
) {
    let msg = ControlMessage::Error(CloseInfo {
        code,
        reason: Some(reason.chars().take(200).collect()),
        retry_after_ms: retry_after.map(|d| d.as_millis().min(86_400_000) as u32),
    });
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        let _ = write_message(w, &msg).await;
        let _ = w.flush().await;
        let _ = w.shutdown().await;
    })
    .await;
}

async fn handle_tcp<T: PacketIo>(
    sh: Arc<Shared<T>>,
    tcp: TcpStream,
    remote: SocketAddr,
    acceptor: TlsAcceptor,
) -> Result<(), String> {
    struct Pending<'a>(&'a std::sync::atomic::AtomicUsize, bool);
    impl Drop for Pending<'_> {
        fn drop(&mut self) {
            if !self.1 {
                self.0.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
    let mut pending = Pending(&sh.pending, false);
    let _ = tcp.set_nodelay(true);
    let mut tls =
        match tokio::time::timeout(sh.settings.handshake_timeout, acceptor.accept(tcp)).await {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                sh.metrics.handshakes_failed.fetch_add(1, Ordering::Relaxed);
                return Err(format!("TLS: {e}"));
            }
            Err(_) => {
                sh.metrics.handshakes_failed.fetch_add(1, Ordering::Relaxed);
                return Err("TLS handshake timeout".into());
            }
        };
    let pin = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .and_then(|c| cert_pin(c).ok());
    let grant = match pin.map(|p| sh.registry.authorize(&p)) {
        Some(AuthDecision::Allow(g)) => g,
        Some(AuthDecision::Revoked) => {
            sh.metrics.auth_revoked.fetch_add(1, Ordering::Relaxed);
            sh.metrics.handshakes_failed.fetch_add(1, Ordering::Relaxed);
            send_error(
                &mut tls,
                ErrorCode::DeviceRevoked,
                "access for this device was revoked",
                None,
            )
            .await;
            return Err("revoked".into());
        }
        Some(AuthDecision::Suspended) => {
            sh.metrics.auth_suspended.fetch_add(1, Ordering::Relaxed);
            sh.metrics.handshakes_failed.fetch_add(1, Ordering::Relaxed);
            send_error(
                &mut tls,
                ErrorCode::SubscriptionInactive,
                crate::server::SUSPENDED_REASON,
                None,
            )
            .await;
            return Err("suspended".into());
        }
        _ => {
            sh.metrics.auth_unknown.fetch_add(1, Ordering::Relaxed);
            sh.metrics.handshakes_failed.fetch_add(1, Ordering::Relaxed);
            send_error(
                &mut tls,
                ErrorCode::AuthFailed,
                "device is not registered on this server",
                None,
            )
            .await;
            return Err("unknown device".into());
        }
    };
    let hello = match tokio::time::timeout(
        sh.settings.hello_timeout,
        read_record(&mut tls, Binding::Stream),
    )
    .await
    {
        Ok(Ok(OwnedRecord::Control(ControlMessage::ClientHello(h)))) => h,
        Ok(Err(ReadError::Decode(e))) => {
            send_error(&mut tls, e.error_code(), &e.to_string(), None).await;
            return Err(e.to_string());
        }
        Ok(Ok(_)) => {
            send_error(
                &mut tls,
                ErrorCode::ProtocolViolation,
                "first message must be CLIENT_HELLO",
                None,
            )
            .await;
            return Err("bad first message".into());
        }
        Ok(Err(e)) => return Err(e.to_string()),
        Err(_) => {
            send_error(
                &mut tls,
                ErrorCode::HelloTimeout,
                "CLIENT_HELLO not received in time",
                None,
            )
            .await;
            return Err("hello timeout".into());
        }
    };
    let params = match negotiate(&sh.settings, &hello, &grant, usize::from(u16::MAX)) {
        Ok(p) => p,
        Err((code, why)) => {
            send_error(&mut tls, code, &why, None).await;
            return Err(why);
        }
    };
    let probe = params.caps.has(Capabilities::PROBE_ONLY);
    let session_id: [u8; 16] = rand::random();
    let server_hello = crate::server::build_server_hello(&sh.settings, &params, session_id);

    let (out_tx, out_rx) = mpsc::channel(OUT_QUEUE);
    let (close_tx, mut close_rx) = watch::channel(None);
    let session = Arc::new(Session {
        id: session_id,
        device_id: grant.device_id.clone(),
        ipv4: params.ipv4,
        ipv6: params.ipv6,
        mtu: params.mtu,
        link: Link::Stream(StreamLink {
            remote,
            out: out_tx.clone(),
            close_tx,
            rtt_us: AtomicU64::new(0),
        }),
        started: Instant::now(),
        counters: SessionCounters::default(),
    });
    if !probe {
        if let Registration::Full = sh.register(&session) {
            send_error(
                &mut tls,
                ErrorCode::ServerFull,
                "server is at capacity",
                Some(Duration::from_secs(30)),
            )
            .await;
            return Err("full".into());
        }
    }
    write_message(&mut tls, &ControlMessage::ServerHello(server_hello))
        .await
        .map_err(|e| e.to_string())?;
    sh.pending.fetch_sub(1, Ordering::Relaxed);
    pending.1 = true;
    sh.metrics.handshakes_ok.fetch_add(1, Ordering::Relaxed);
    info!(device = %grant.device_id, %remote, mtu = params.mtu, probe, "stream session established");

    let (mut rd, wr) = tokio::io::split(tls);
    let writer_task = tokio::spawn(writer(wr, out_rx));
    let idle = sh.settings.quic.idle_timeout;
    let lifetime = if probe {
        Duration::from_secs(15)
    } else {
        sh.settings.session_lifetime.unwrap_or(Duration::MAX / 4)
    };
    let deadline = tokio::time::sleep(lifetime);
    tokio::pin!(deadline);
    let mut window = (Instant::now(), 0u32);
    let end_code = loop {
        let rec = tokio::select! {
            _ = &mut deadline => break if probe { ErrorCode::ProbeComplete } else { ErrorCode::SessionExpired },
            _ = close_rx.changed() => break ErrorCode::NoError, // closed by server (revoke, replace, shutdown)
            r = tokio::time::timeout(idle, read_record(&mut rd, Binding::Stream)) => r,
        };
        match rec {
            Err(_) => break ErrorCode::IdleTimeout,
            Ok(Err(ReadError::Decode(e))) => break e.error_code(),
            Ok(Err(_)) => break ErrorCode::NoError,
            Ok(Ok(OwnedRecord::Datagram(d))) => match parse_datagram(&d) {
                Ok(Datagram::IpPacket(p)) if !probe => sh.deliver_from_client(&session, p).await,
                Ok(Datagram::EchoRequest(body)) => {
                    if session
                        .counters
                        .allow_echo(sh.epoch.elapsed().as_millis() as u64)
                    {
                        let _ = out_tx.try_send(Out::Datagram(nqx_proto::echo_reply(body).into()));
                    }
                }
                Ok(Datagram::Unknown(_)) => {
                    sh.metrics.drop_unknown_type.fetch_add(1, Ordering::Relaxed);
                }
                _ => {
                    sh.metrics.drop_malformed.fetch_add(1, Ordering::Relaxed);
                }
            },
            Ok(Ok(OwnedRecord::Control(ControlMessage::Ping(p)))) => {
                if window.0.elapsed() > Duration::from_secs(10) {
                    window = (Instant::now(), 0);
                }
                window.1 += 1;
                if window.1 > 50 {
                    break ErrorCode::ProtocolViolation;
                }
                if let Ok(b) = ControlMessage::Pong(p).encode() {
                    let _ = out_tx.try_send(Out::Control(b));
                }
            }
            Ok(Ok(OwnedRecord::Control(ControlMessage::Close(_)))) => break ErrorCode::NoError,
            Ok(Ok(_)) => break ErrorCode::ProtocolViolation,
        }
    };
    if end_code != ErrorCode::NoError {
        session.close(end_code, "session ended");
    }
    drop(out_tx);
    sh.unregister(&session);
    // Let the writer flush the final CLOSE, then drop the connection.
    let _ = tokio::time::timeout(Duration::from_millis(500), writer_task).await;
    info!(
        device = %grant.device_id,
        rx = session.counters.rx_bytes.load(Ordering::Relaxed),
        tx = session.counters.tx_bytes.load(Ordering::Relaxed),
        code = %end_code,
        "stream session closed"
    );
    Ok(())
}

pub(crate) fn acceptor(identity: &Identity) -> Result<TlsAcceptor, rustls::Error> {
    Ok(TlsAcceptor::from(Arc::new(tls::server_config(identity)?)))
}

// ---------------------------------------------------------------- client ---

type TlsStream = tokio_rustls::client::TlsStream<TcpStream>;

/// Client session over TLS/TCP. Same surface as [`crate::ClientSession`].
pub struct StreamClientSession {
    hello: nqx_proto::ServerHello,
    remote: SocketAddr,
    out: mpsc::Sender<Out>,
    reader: Mutex<Option<ReadHalf<TlsStream>>>,
    writer_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pings: Mutex<HashMap<u64, oneshot::Sender<()>>>,
    next_ping: AtomicU64,
    echoes: Mutex<HashMap<u32, oneshot::Sender<()>>>,
    next_echo: std::sync::atomic::AtomicU32,
    rtt_us: AtomicU64,
    counters: crate::client::ClientCounters,
    started: Instant,
    closing: AtomicBool,
}

fn io_to_connect_error(e: &std::io::Error, mismatch: bool, timeout: Duration) -> ConnectError {
    use std::io::ErrorKind::*;
    if mismatch {
        return ConnectError::PinMismatch;
    }
    if let Some(rustls::Error::AlertReceived(rustls::AlertDescription::NoApplicationProtocol)) =
        e.get_ref().and_then(|x| x.downcast_ref::<rustls::Error>())
    {
        return ConnectError::Incompatible;
    }
    match e.kind() {
        ConnectionRefused => ConnectError::Refused,
        TimedOut => ConnectError::Timeout(timeout),
        ConnectionReset | ConnectionAborted | UnexpectedEof | BrokenPipe => {
            ConnectError::Interrupted(format!("connection cut during setup ({})", e.kind()))
        }
        NetworkUnreachable | HostUnreachable | AddrNotAvailable => {
            ConnectError::Network(e.to_string())
        }
        _ => ConnectError::Protocol(e.to_string()),
    }
}

/// Connects over TLS/TCP. `settings.server` is the TCP address.
pub async fn connect_stream(
    settings: &ClientSettings,
    identity: &Identity,
) -> Result<Arc<StreamClientSession>, ConnectError> {
    let deadline = settings.connect_timeout;
    let sock = if settings.server.is_ipv4() {
        tokio::net::TcpSocket::new_v4()
    } else {
        tokio::net::TcpSocket::new_v6()
    }
    .map_err(|e| ConnectError::Network(e.to_string()))?;
    if let Some(hook) = &settings.socket_hook {
        hook.apply(&sock)
            .map_err(|e| ConnectError::Network(e.to_string()))?;
    }
    let tcp = match tokio::time::timeout(deadline, sock.connect(settings.server)).await {
        Err(_) => return Err(ConnectError::Timeout(deadline)),
        Ok(Err(e)) => return Err(io_to_connect_error(&e, false, deadline)),
        Ok(Ok(t)) => t,
    };
    let _ = tcp.set_nodelay(true);
    let (cfg, mismatch) = tls::client_config(identity, settings.server_pins.clone())
        .map_err(|e| ConnectError::Config(e.to_string()))?;
    let connector = TlsConnector::from(Arc::new(cfg));
    let name = ServerName::try_from("nyqorix").expect("static name");
    let mut tls = match tokio::time::timeout(deadline, connector.connect(name, tcp)).await {
        Err(_) => return Err(ConnectError::Timeout(deadline)),
        Ok(Err(e)) => {
            return Err(io_to_connect_error(
                &e,
                mismatch.load(Ordering::Relaxed),
                deadline,
            ))
        }
        Ok(Ok(t)) => t,
    };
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
    write_message(&mut tls, &hello)
        .await
        .map_err(|e| io_to_connect_error(&e, false, deadline))?;
    tls.flush()
        .await
        .map_err(|e| io_to_connect_error(&e, false, deadline))?;
    let reply = match tokio::time::timeout(deadline, read_record(&mut tls, Binding::Stream)).await {
        Err(_) => return Err(ConnectError::Timeout(deadline)),
        Ok(Err(ReadError::Io(e))) => return Err(io_to_connect_error(&e, false, deadline)),
        Ok(Err(ReadError::Closed)) => {
            return Err(ConnectError::Interrupted(
                "server closed the connection".into(),
            ))
        }
        Ok(Err(ReadError::Decode(e))) => return Err(ConnectError::Protocol(e.to_string())),
        Ok(Ok(r)) => r,
    };
    let server_hello = match reply {
        OwnedRecord::Control(ControlMessage::ServerHello(h)) => h,
        OwnedRecord::Control(ControlMessage::Error(info) | ControlMessage::Close(info)) => {
            return Err(ConnectError::Rejected {
                code: info.code,
                reason: info.reason.unwrap_or_default(),
                retry_after: info
                    .retry_after_ms
                    .map(|ms| Duration::from_millis(u64::from(ms))),
            })
        }
        other => {
            return Err(ConnectError::Protocol(format!(
                "unexpected reply {other:?}"
            )))
        }
    };
    crate::client::validate_server_hello(&server_hello, settings)
        .map_err(ConnectError::Protocol)?;
    let (rd, wr) = tokio::io::split(tls);
    let (out, out_rx) = mpsc::channel(OUT_QUEUE);
    let writer_task = tokio::spawn(writer::<WriteHalf<TlsStream>>(wr, out_rx));
    info!(server = %settings.server, mtu = server_hello.mtu, "NQX/TLS session established");
    Ok(Arc::new(StreamClientSession {
        hello: server_hello,
        remote: settings.server,
        out,
        reader: Mutex::new(Some(rd)),
        writer_task: Mutex::new(Some(writer_task)),
        pings: Mutex::new(HashMap::new()),
        next_ping: AtomicU64::new(1),
        echoes: Mutex::new(HashMap::new()),
        next_echo: std::sync::atomic::AtomicU32::new(1),
        rtt_us: AtomicU64::new(0),
        counters: Default::default(),
        started: Instant::now(),
        closing: AtomicBool::new(false),
    }))
}

impl StreamClientSession {
    pub fn server_hello(&self) -> &nqx_proto::ServerHello {
        &self.hello
    }

    pub fn remote_address(&self) -> SocketAddr {
        self.remote
    }

    pub async fn run<T: PacketIo>(self: &Arc<Self>, tun: Arc<T>) -> SessionEnd {
        let Some(mut rd) = self.reader.lock().unwrap().take() else {
            return SessionEnd::Other("run() called twice".into());
        };
        let v4 = self.hello.ipv4.map(|(a, _)| IpAddr::V4(a));
        let v6 = self.hello.ipv6.map(|(a, _)| IpAddr::V6(a));
        let idle = Duration::from_millis(u64::from(self.hello.idle_timeout_ms));
        let keepalive = Duration::from_millis(u64::from(self.hello.keepalive_ms.max(1000)));

        let me = self.clone();
        let tun_down = tun.clone();
        let down = async move {
            loop {
                let rec =
                    match tokio::time::timeout(idle, read_record(&mut rd, Binding::Stream)).await {
                        Err(_) => return SessionEnd::IdleTimeout,
                        Ok(Err(ReadError::Decode(e))) => return SessionEnd::Other(e.to_string()),
                        Ok(Err(_)) => return SessionEnd::Reset,
                        Ok(Ok(r)) => r,
                    };
                match rec {
                    OwnedRecord::Datagram(d) => {
                        let pkt = match parse_datagram(&d) {
                            Ok(Datagram::IpPacket(pkt)) => pkt,
                            Ok(Datagram::EchoReply { id, .. }) => {
                                if let Some(tx) = me.echoes.lock().unwrap().remove(&id) {
                                    let _ = tx.send(());
                                }
                                continue;
                            }
                            _ => {
                                me.counters.drops.fetch_add(1, Ordering::Relaxed);
                                continue;
                            }
                        };
                        match ip::parse(pkt) {
                            Ok(info) if Some(info.dst) == v4 || Some(info.dst) == v6 => {}
                            _ => {
                                me.counters.drops.fetch_add(1, Ordering::Relaxed);
                                continue;
                            }
                        }
                        if let Err(e) = tun_down.send(pkt).await {
                            return SessionEnd::TunError(e.to_string());
                        }
                        me.counters.rx_packets.fetch_add(1, Ordering::Relaxed);
                        me.counters
                            .rx_bytes
                            .fetch_add(pkt.len() as u64, Ordering::Relaxed);
                    }
                    OwnedRecord::Control(ControlMessage::Pong(p)) => {
                        if let Some(tx) = me.pings.lock().unwrap().remove(&p.id) {
                            let _ = tx.send(());
                        }
                    }
                    OwnedRecord::Control(
                        ControlMessage::Close(info) | ControlMessage::Error(info),
                    ) => {
                        return SessionEnd::Closed {
                            code: info.code,
                            reason: info.reason.unwrap_or_default(),
                        };
                    }
                    OwnedRecord::Control(_) => {
                        return SessionEnd::Other("unexpected control message".into())
                    }
                }
            }
        };

        let me = self.clone();
        let up = async move {
            let cap = 1 + usize::from(me.hello.mtu) + 64;
            loop {
                let mut buf = BytesMut::zeroed(cap);
                buf[0] = dgram_type::IP_PACKET;
                let n = match tun.recv(&mut buf[1..]).await {
                    Ok(n) => n,
                    Err(e) => return SessionEnd::TunError(e.to_string()),
                };
                buf.truncate(1 + n);
                if n > usize::from(me.hello.mtu) {
                    me.counters.drops.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                match me.out.try_send(Out::Datagram(buf.freeze())) {
                    Ok(()) => {
                        me.counters.tx_packets.fetch_add(1, Ordering::Relaxed);
                        me.counters.tx_bytes.fetch_add(n as u64, Ordering::Relaxed);
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        me.counters.drops.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => return SessionEnd::Reset,
                }
            }
        };

        // Application keepalive doubles as RTT measurement.
        let me = self.clone();
        let keep = async move {
            loop {
                tokio::time::sleep(keepalive).await;
                if me
                    .ping(keepalive.min(Duration::from_secs(10)))
                    .await
                    .is_none()
                    && me
                        .ping(keepalive.min(Duration::from_secs(10)))
                        .await
                        .is_none()
                {
                    return SessionEnd::IdleTimeout;
                }
            }
        };

        let end = tokio::select! { e = down => e, e = up => e, e = keep => e };
        if self.closing.load(Ordering::Relaxed) {
            return SessionEnd::Local;
        }
        end
    }

    /// ECHO over the stream (no loss measurement possible over TCP, but RTT
    /// includes the data path).
    pub async fn echo(&self, size: usize, timeout: Duration) -> Option<Duration> {
        let id = self.next_echo.fetch_add(1, Ordering::Relaxed) & 0x7fff_ffff;
        let (tx, rx) = oneshot::channel();
        self.echoes.lock().unwrap().insert(id, tx);
        let start = Instant::now();
        let sent = self
            .out
            .try_send(Out::Datagram(nqx_proto::echo_request(id, 0, size).into()))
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

    pub async fn ping(&self, timeout: Duration) -> Option<Duration> {
        let id = self.next_ping.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pings.lock().unwrap().insert(id, tx);
        let start = Instant::now();
        let msg = ControlMessage::Ping(Ping {
            id,
            timestamp_us: self.started.elapsed().as_micros() as u64,
        });
        let sent = msg
            .encode()
            .ok()
            .is_some_and(|b| self.out.try_send(Out::Control(b)).is_ok());
        let res = if sent {
            tokio::time::timeout(timeout, rx)
                .await
                .ok()
                .and_then(Result::ok)
        } else {
            None
        };
        self.pings.lock().unwrap().remove(&id);
        res.map(|_| {
            let rtt = start.elapsed();
            self.rtt_us.store(rtt.as_micros() as u64, Ordering::Relaxed);
            rtt
        })
    }

    pub fn stats(&self) -> ClientStats {
        let c = &self.counters;
        ClientStats {
            rtt: Duration::from_micros(self.rtt_us.load(Ordering::Relaxed)),
            tx_bytes: c.tx_bytes.load(Ordering::Relaxed),
            rx_bytes: c.rx_bytes.load(Ordering::Relaxed),
            tx_packets: c.tx_packets.load(Ordering::Relaxed),
            rx_packets: c.rx_packets.load(Ordering::Relaxed),
            drops: c.drops.load(Ordering::Relaxed),
            age: self.started.elapsed(),
            ..Default::default()
        }
    }

    pub async fn close(&self) {
        self.closing.store(true, Ordering::Relaxed);
        let msg = ControlMessage::Close(CloseInfo {
            code: ErrorCode::ClientShutdown,
            reason: None,
            retry_after_ms: None,
        });
        if let Ok(b) = msg.encode() {
            let _ = self.out.try_send(Out::Control(b));
        }
        let task = self.writer_task.lock().unwrap().take();
        if let Some(t) = task {
            // The writer exits once every sender is gone; give it a moment to flush.
            let _ = tokio::time::timeout(Duration::from_millis(300), t).await;
        }
    }
}

/// Reads one record from any async reader (used by tests).
#[doc(hidden)]
pub async fn read_any<R: AsyncRead + Unpin>(r: &mut R) -> Result<OwnedRecord, ReadError> {
    read_record(r, Binding::Stream).await
}
