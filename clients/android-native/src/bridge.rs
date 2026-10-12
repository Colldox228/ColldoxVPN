//! Platform-independent part of the bridge: configuration, one session per
//! [`Tunnel`], JSON status. Unit-tested on the host; `jni_api` only converts
//! between Java and these types.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use nqx_proto::Platform;
use nqx_transport::{
    AnySession, Binding, ClientSettings, ConnectError, Identity, KeyPin, SessionEnd, SocketHook,
};
use serde::{Deserialize, Serialize};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::fdtun::FdTun;

/// Socket callback: `VpnService.protect(fd)` on Android.
pub type Protect = Arc<dyn Fn(i32) -> bool + Send + Sync>;

/// One shared runtime for all sessions (2 workers are plenty for a phone).
pub fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("nqx")
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

/// Connection parameters from Kotlin (`NativeConfig`). Unknown fields are
/// ignored so older libraries accept newer apps.
#[derive(Deserialize)]
pub struct Config {
    pub host: String,
    pub port: u16,
    /// "quic" or "tls".
    pub binding: String,
    /// Hex SHA-256 pins of the server key(s).
    pub pins: Vec<String>,
    /// Base64 32-byte identity seed (secret).
    seed: Zeroizing<String>,
    #[serde(default = "default_mtu")]
    pub mtu: u16,
    #[serde(default = "yes")]
    pub want_ipv6: bool,
}

fn default_mtu() -> u16 {
    1380
}
fn yes() -> bool {
    true
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("binding", &self.binding)
            .field("seed", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// A configuration problem, reported as a failed status (kind `config`).
#[derive(Debug)]
pub struct ConfigError(pub String);

struct Prepared {
    binding: Binding,
    pins: Vec<KeyPin>,
    identity: Identity,
}

impl Config {
    pub fn parse(json: &str) -> Result<Config, ConfigError> {
        serde_json::from_str(json).map_err(|e| ConfigError(format!("invalid configuration: {e}")))
    }

    fn prepare(&self) -> Result<Prepared, ConfigError> {
        let binding = match self.binding.as_str() {
            "quic" => Binding::Quic,
            "tls" => Binding::Tls,
            other => return Err(ConfigError(format!("unknown binding {other:?}"))),
        };
        let pins: Vec<KeyPin> = self
            .pins
            .iter()
            .filter_map(|p| KeyPin::from_hex(p))
            .collect();
        if pins.is_empty() || pins.len() != self.pins.len() {
            return Err(ConfigError("invalid server key pins".into()));
        }
        let raw = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(self.seed.as_bytes())
                .map_err(|_| ConfigError("identity seed is not base64".into()))?,
        );
        let seed: Zeroizing<[u8; 32]> = Zeroizing::new(
            raw.as_slice()
                .try_into()
                .map_err(|_| ConfigError("identity seed must be 32 bytes".into()))?,
        );
        let identity = Identity::from_seed(&seed, "nyqorix-device")
            .map_err(|e| ConfigError(format!("identity: {e}")))?;
        Ok(Prepared {
            binding,
            pins,
            identity,
        })
    }
}

/// Status as JSON for Kotlin (`NativeStatus`).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Status {
    /// connecting | connected | failed | closed
    pub state: &'static str,
    /// Failure identifier (same table as `FailureKind.fromIdentifier`).
    pub kind: Option<String>,
    pub detail: Option<String>,
    pub retry_after_ms: Option<u64>,
    pub ipv4: Option<String>,
    pub ipv6: Option<String>,
    pub mtu: Option<u16>,
    pub dns: Vec<String>,
    pub egress: Vec<String>,
    /// Routes to send through the tunnel; empty = everything.
    pub routes: Vec<String>,
    pub rx: u64,
    pub tx: u64,
    pub rtt_ms: Option<f64>,
    /// Cumulative QUIC packets sent / declared lost (path loss estimate;
    /// zero for the TLS binding).
    pub sent_packets: u64,
    pub lost_packets: u64,
}

impl Status {
    fn new(state: &'static str) -> Self {
        Status {
            state,
            kind: None,
            detail: None,
            retry_after_ms: None,
            ipv4: None,
            ipv6: None,
            mtu: None,
            dns: Vec::new(),
            egress: Vec::new(),
            routes: Vec::new(),
            rx: 0,
            tx: 0,
            rtt_ms: None,
            sent_packets: 0,
            lost_packets: 0,
        }
    }

    fn failed(kind: &str, detail: String, retry_after_ms: Option<u64>) -> Self {
        Status {
            kind: Some(kind.into()),
            detail: Some(detail),
            retry_after_ms,
            ..Status::new("failed")
        }
    }
}

fn settings(
    cfg: &Config,
    server: SocketAddr,
    pins: Vec<KeyPin>,
    protect: &Protect,
) -> ClientSettings {
    let mut cs = ClientSettings::new(server, pins);
    cs.platform = Platform::ANDROID;
    cs.software = concat!("nyqorix-android/", env!("CARGO_PKG_VERSION")).into();
    cs.requested_mtu = cfg.mtu;
    cs.want_ipv6 = cfg.want_ipv6;
    cs.socket_hook = Some(SocketHook(protect.clone()));
    cs
}

/// Resolves the server; a DNS failure gets its own identifier.
async fn resolve(host: &str, port: u16) -> Result<SocketAddr, (String, String)> {
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    match tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host, port)),
    )
    .await
    {
        Ok(Ok(mut it)) => it
            .next()
            .ok_or_else(|| ("dns_failure".into(), format!("{host}: no addresses"))),
        Ok(Err(e)) => Err(("dns_failure".into(), format!("{host}: {e}"))),
        Err(_) => Err(("dns_failure".into(), format!("{host}: DNS timeout"))),
    }
}

fn connect_failure(e: &ConnectError) -> Status {
    let retry = match e {
        ConnectError::Rejected { retry_after, .. } => retry_after.map(|d| d.as_millis() as u64),
        _ => None,
    };
    Status::failed(e.kind(), e.to_string(), retry)
}

fn end_kind(end: &SessionEnd) -> &'static str {
    match end {
        SessionEnd::Closed { code, .. } => code.name(),
        SessionEnd::IdleTimeout => "idle_timeout",
        SessionEnd::Reset => "reset",
        SessionEnd::Local => "local",
        SessionEnd::TunError(_) => "tun",
        SessionEnd::Other(_) => "interrupted",
    }
}

/// One NQX session driven by the app.
pub struct Tunnel {
    status: Mutex<Status>,
    session: Mutex<Option<AnySession>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    server: Mutex<Option<SocketAddr>>,
    protect: Protect,
}

impl Tunnel {
    /// Starts connecting in the background. Configuration errors give a
    /// tunnel in the `failed` state (so Kotlin shows the reason).
    pub fn start(config_json: &str, protect: Protect) -> Arc<Tunnel> {
        let t = Arc::new(Tunnel {
            status: Mutex::new(Status::new("connecting")),
            session: Mutex::new(None),
            tasks: Mutex::new(Vec::new()),
            server: Mutex::new(None),
            protect,
        });
        let prepared = Config::parse(config_json).and_then(|c| c.prepare().map(|p| (c, p)));
        let (cfg, p) = match prepared {
            Ok(v) => v,
            Err(ConfigError(msg)) => {
                *t.status.lock().unwrap() = Status::failed("config", msg, None);
                return t;
            }
        };
        let me = t.clone();
        let task = runtime().spawn(async move {
            let server = match resolve(&cfg.host, cfg.port).await {
                Ok(a) => a,
                Err((kind, detail)) => {
                    *me.status.lock().unwrap() = Status::failed(&kind, detail, None);
                    return;
                }
            };
            *me.server.lock().unwrap() = Some(server);
            let cs = settings(&cfg, server, p.pins, &me.protect);
            match nqx_transport::connect_any(p.binding, &cs, &p.identity, None).await {
                Ok(sess) => {
                    let h = sess.server_hello();
                    let mut st = Status::new("connected");
                    st.ipv4 = h.ipv4.map(|(a, l)| format!("{a}/{l}"));
                    st.ipv6 = h.ipv6.map(|(a, l)| format!("{a}/{l}"));
                    st.mtu = Some(h.mtu);
                    st.dns = h.dns.iter().map(|d| d.to_string()).collect();
                    st.egress = h.egress_ips.iter().map(|d| d.to_string()).collect();
                    st.routes = h
                        .routes
                        .iter()
                        .map(|r| format!("{}/{}", r.addr, r.len))
                        .collect();
                    *me.session.lock().unwrap() = Some(sess);
                    *me.status.lock().unwrap() = st;
                }
                Err(e) => *me.status.lock().unwrap() = connect_failure(&e),
            }
        });
        t.tasks.lock().unwrap().push(task);
        t
    }

    /// Current status with live counters.
    pub fn status(&self) -> Status {
        let mut st = self.status.lock().unwrap().clone();
        if st.state == "connected" {
            if let Some(s) = self.session.lock().unwrap().as_ref() {
                let stats = s.stats();
                st.rx = stats.rx_bytes;
                st.tx = stats.tx_bytes;
                st.rtt_ms = Some(stats.rtt.as_secs_f64() * 1000.0);
                st.sent_packets = stats.sent_packets;
                st.lost_packets = stats.lost_packets;
            }
        }
        st
    }

    pub fn status_json(&self) -> String {
        serde_json::to_string(&self.status())
            .unwrap_or_else(|_| r#"{"state":"failed","kind":"local_error"}"#.into())
    }

    /// Starts moving packets between the TUN descriptor and the session.
    /// Takes ownership of `fd` (closed on failure or when the session ends).
    pub fn attach_tun(self: &Arc<Self>, fd: i32) -> bool {
        let sess = self.session.lock().unwrap().clone();
        let Some(sess) = sess else {
            // SAFETY: ownership of fd was transferred to us; close it.
            unsafe { libc::close(fd) };
            return false;
        };
        let me = self.clone();
        let task = runtime().spawn(async move {
            // SAFETY: Kotlin detached the descriptor (ParcelFileDescriptor.detachFd).
            let tun = match unsafe { FdTun::from_raw(fd) } {
                Ok(t) => Arc::new(t),
                Err(e) => {
                    *me.status.lock().unwrap() = Status::failed("tun", e.to_string(), None);
                    return;
                }
            };
            let end = sess.run(tun).await;
            let mut st = me.status.lock().unwrap();
            if st.state == "connected" {
                let detail = format!("{end:?}");
                *st = Status {
                    state: "closed",
                    kind: Some(end_kind(&end).into()),
                    detail: Some(detail),
                    ..Status::new("closed")
                };
            }
        });
        self.tasks.lock().unwrap().push(task);
        true
    }

    /// The phone switched networks: QUIC migrates to a new protected socket,
    /// keeping the session. TLS/TCP cannot migrate (returns false).
    pub fn rebind(&self) -> bool {
        let sess = self.session.lock().unwrap().clone();
        let server = *self.server.lock().unwrap();
        let (Some(sess), Some(server)) = (sess, server) else {
            return false;
        };
        let local: SocketAddr = if server.is_ipv4() {
            "0.0.0.0:0".parse().unwrap()
        } else {
            "[::]:0".parse().unwrap()
        };
        let sock = match std::net::UdpSocket::bind(local) {
            Ok(s) => s,
            Err(_) => return false,
        };
        if sock.set_nonblocking(true).is_err() {
            return false;
        }
        if SocketHook(self.protect.clone()).apply(&sock).is_err() {
            return false;
        }
        let _guard = runtime().enter();
        matches!(sess.rebind(sock), Ok(true))
    }

    /// Closes the session (politely, up to 1 s) and stops all tasks.
    pub fn stop(&self) {
        let sess = self.session.lock().unwrap().take();
        if let Some(s) = sess {
            runtime().block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(1), s.close()).await;
            });
        }
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        let mut st = self.status.lock().unwrap();
        if st.state == "connecting" || st.state == "connected" {
            *st = Status {
                kind: Some("local".into()),
                ..Status::new("closed")
            };
        }
    }
}

/// Probe result as JSON for Kotlin diagnostics.
#[derive(Debug, Serialize, PartialEq)]
pub struct ProbeResult {
    /// "ok" or "failed"
    pub outcome: &'static str,
    pub rtt_ms: Option<f64>,
    pub kind: Option<String>,
    pub detail: Option<String>,
}

impl ProbeResult {
    fn failed(kind: &str, detail: String) -> Self {
        ProbeResult {
            outcome: "failed",
            rtt_ms: None,
            kind: Some(kind.into()),
            detail: Some(detail),
        }
    }
}

/// Diagnostics: authenticated handshake without a tunnel (probe-only), then
/// a few PINGs. Blocks the calling thread (Kotlin calls it on Dispatchers.IO).
pub fn probe(config_json: &str, protect: Protect) -> ProbeResult {
    let (cfg, p) = match Config::parse(config_json).and_then(|c| c.prepare().map(|p| (c, p))) {
        Ok(v) => v,
        Err(ConfigError(msg)) => return ProbeResult::failed("config", msg),
    };
    runtime().block_on(async move {
        let server = match resolve(&cfg.host, cfg.port).await {
            Ok(a) => a,
            Err((kind, detail)) => return ProbeResult::failed(&kind, detail),
        };
        let mut cs = settings(&cfg, server, p.pins, &protect);
        cs.probe_only = true;
        cs.connect_timeout = Duration::from_secs(5);
        let sess = match nqx_transport::connect_any(p.binding, &cs, &p.identity, None).await {
            Ok(s) => s,
            Err(e) => return ProbeResult::failed(e.kind(), e.to_string()),
        };
        // The session loop must run for PONGs to be processed.
        let (tun, _h) = nqx_transport::packet_io::mem::pair(1);
        let runner = sess.clone();
        let task = tokio::spawn(async move { runner.run(Arc::new(tun)).await });
        let mut rtts = Vec::new();
        for _ in 0..3 {
            if let Some(r) = sess.ping(Duration::from_millis(1500)).await {
                rtts.push(r.as_secs_f64() * 1000.0);
            }
        }
        sess.close().await;
        task.abort();
        if rtts.is_empty() {
            return ProbeResult::failed("timeout", "no PONG from the server".into());
        }
        rtts.sort_by(|a, b| a.total_cmp(b));
        ProbeResult {
            outcome: "ok",
            rtt_ms: Some(rtts[rtts.len() / 2]),
            kind: None,
            detail: None,
        }
    })
}
