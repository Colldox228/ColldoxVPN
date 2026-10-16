//! Device registry: the node's view of the desired state, used to authorise
//! NQX sessions and to build the WireGuard peer list.

use std::collections::HashMap;
use std::sync::RwLock;

use ipnet::{Ipv4Net, Ipv6Net};
use nqx_proto::ErrorCode;
use nqx_transport::{AuthDecision, DeviceGrant, DeviceRegistry, KeyPin, NqxServer, PacketIo};
use nyqorix_common::addr::{v4_host, v6_host};
use nyqorix_common::api::{NodeDevice, NodeState};
use tracing::info;

use crate::wg::PeerSpec;

struct Inner {
    state: NodeState,
    by_pin: HashMap<KeyPin, usize>,
}

pub struct Registry {
    inner: RwLock<Inner>,
    nqx_v4: Ipv4Net,
    nqx_v6: Option<Ipv6Net>,
}

/// A device that had access and lost it, with the code its live sessions
/// are closed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LostAccess {
    pub device_id: String,
    /// `DEVICE_REVOKED` (revoked or deleted) or `SUBSCRIPTION_INACTIVE`
    /// (suspended).
    pub code: ErrorCode,
}

/// What changed between two states (for closing sessions).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Devices that had access and are now revoked, suspended or deleted.
    pub lost_access: Vec<LostAccess>,
    pub total: usize,
    pub active: usize,
}

/// Why a device without access is refused (suspension wins: the control
/// plane also sets `revoked` for suspended devices, for older nodes).
fn denial_code(d: &NodeDevice) -> ErrorCode {
    if d.suspended {
        ErrorCode::SubscriptionInactive
    } else {
        ErrorCode::DeviceRevoked
    }
}

/// Closes the live NQX sessions of devices that lost access, each with the
/// code the client must show. Returns how many sessions were closed.
pub fn close_sessions<T: PacketIo>(nqx: &NqxServer<T>, lost: &[LostAccess]) -> usize {
    let mut closed = 0;
    for l in lost {
        let reason = match l.code {
            ErrorCode::SubscriptionInactive => nqx_transport::SUSPENDED_REASON,
            _ => "access for this device was revoked",
        };
        if nqx.kick_device(&l.device_id, l.code, reason) {
            info!(device = %l.device_id, code = %l.code, "closed NQX session of device without access");
            closed += 1;
        }
    }
    closed
}

impl Registry {
    pub fn new(nqx_v4: Ipv4Net, nqx_v6: Option<Ipv6Net>) -> Self {
        Self {
            inner: RwLock::new(Inner {
                state: NodeState {
                    revision: 0,
                    server_id: String::new(),
                    devices: vec![],
                },
                by_pin: HashMap::new(),
            }),
            nqx_v4,
            nqx_v6,
        }
    }

    pub fn revision(&self) -> u64 {
        self.inner.read().unwrap().state.revision
    }

    /// Replaces the state if `state.revision` is newer. Returns `None` if ignored.
    pub fn replace(&self, state: NodeState) -> Option<Changes> {
        let mut g = self.inner.write().unwrap();
        if state.revision <= g.state.revision && g.state.revision != 0 {
            return None;
        }
        let now: HashMap<&str, &NodeDevice> =
            state.devices.iter().map(|d| (d.id.as_str(), d)).collect();
        let lost_access = g
            .state
            .devices
            .iter()
            .filter(|d| d.has_access())
            .filter_map(|d| match now.get(d.id.as_str()) {
                Some(n) if n.has_access() => None,
                Some(n) => Some(LostAccess {
                    device_id: d.id.clone(),
                    code: denial_code(n),
                }),
                None => Some(LostAccess {
                    device_id: d.id.clone(),
                    code: ErrorCode::DeviceRevoked,
                }),
            })
            .collect();
        let active = state.devices.iter().filter(|d| d.has_access()).count();
        let by_pin = state
            .devices
            .iter()
            .enumerate()
            .filter_map(|(i, d)| KeyPin::from_hex(&d.nqx_pin).map(|p| (p, i)))
            .collect();
        let changes = Changes {
            lost_access,
            total: state.devices.len(),
            active,
        };
        *g = Inner { state, by_pin };
        Some(changes)
    }

    pub fn state(&self) -> NodeState {
        self.inner.read().unwrap().state.clone()
    }

    /// WireGuard peers for all devices with access (not revoked, not
    /// suspended), plus one diagnostics-only peer per such device (probe
    /// key, no allowed IPs: handshakes only, no traffic).
    pub fn wg_peers(&self, v4: Ipv4Net, v6: Option<Ipv6Net>) -> Vec<PeerSpec> {
        let g = self.inner.read().unwrap();
        let mut peers = Vec::new();
        for d in g.state.devices.iter().filter(|d| d.has_access()) {
            if let Some(p) = peer_for(d, v4, v6) {
                peers.push(p);
            }
            if let Some(k) = d.wg_probe_public_key {
                if k != d.wg_public_key {
                    peers.push(PeerSpec {
                        public_key: k,
                        psk: d.wg_preshared_key.clone(),
                        allowed_ips: vec![],
                    });
                }
            }
        }
        peers
    }
}

fn peer_for(d: &NodeDevice, v4: Ipv4Net, v6: Option<Ipv6Net>) -> Option<PeerSpec> {
    let mut allowed = vec![format!("{}/32", v4_host(v4, d.addr_index)?)];
    if let Some(a) = v6.and_then(|n| v6_host(n, d.addr_index)) {
        allowed.push(format!("{a}/128"));
    }
    allowed.sort();
    Some(PeerSpec {
        public_key: d.wg_public_key,
        psk: d.wg_preshared_key.clone(),
        allowed_ips: allowed,
    })
}

impl DeviceRegistry for Registry {
    fn authorize(&self, pin: &KeyPin) -> AuthDecision {
        let g = self.inner.read().unwrap();
        let Some(&i) = g.by_pin.get(pin) else {
            return AuthDecision::Unknown;
        };
        let d = &g.state.devices[i];
        if !d.has_access() {
            return match denial_code(d) {
                ErrorCode::SubscriptionInactive => AuthDecision::Suspended,
                _ => AuthDecision::Revoked,
            };
        }
        let ipv4 = v4_host(self.nqx_v4, d.addr_index);
        let ipv6 = self.nqx_v6.and_then(|n| v6_host(n, d.addr_index));
        if ipv4.is_none() && ipv6.is_none() {
            return AuthDecision::Unknown;
        }
        AuthDecision::Allow(DeviceGrant {
            device_id: d.id.clone(),
            ipv4,
            ipv6,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyqorix_common::{Key32, Secret32};

    fn dev(id: &str, idx: u32, pin: u8, revoked: bool) -> NodeDevice {
        NodeDevice {
            id: id.into(),
            name: id.into(),
            addr_index: idx,
            wg_public_key: Key32([idx as u8; 32]),
            wg_preshared_key: Secret32::new([1; 32]),
            nqx_pin: format!("{pin:02x}").repeat(32),
            wg_probe_public_key: Some(Key32([idx as u8 ^ 0xff; 32])),
            revoked,
            suspended: false,
        }
    }

    fn revoked(id: &str) -> LostAccess {
        LostAccess {
            device_id: id.into(),
            code: ErrorCode::DeviceRevoked,
        }
    }

    #[test]
    fn authorize_and_revocation_changes() {
        let r = Registry::new(
            "10.67.0.0/16".parse().unwrap(),
            Some("fd00:2::/64".parse().unwrap()),
        );
        let s1 = NodeState {
            revision: 1,
            server_id: "x".into(),
            devices: vec![dev("a", 2, 0xaa, false), dev("b", 3, 0xbb, false)],
        };
        let c = r.replace(s1).unwrap();
        assert_eq!(c.active, 2);
        let pin_a = KeyPin::from_hex(&"aa".repeat(32)).unwrap();
        match r.authorize(&pin_a) {
            AuthDecision::Allow(g) => {
                assert_eq!(g.ipv4, Some("10.67.0.2".parse().unwrap()));
                assert_eq!(g.ipv6, Some("fd00:2::2".parse().unwrap()));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(r.authorize(&KeyPin([0; 32])), AuthDecision::Unknown);
        // Revoke a, delete b.
        let s2 = NodeState {
            revision: 2,
            server_id: "x".into(),
            devices: vec![dev("a", 2, 0xaa, true)],
        };
        let c = r.replace(s2).unwrap();
        assert_eq!(c.lost_access, vec![revoked("a"), revoked("b")]);
        assert_eq!(r.authorize(&pin_a), AuthDecision::Revoked);
        // Older revision ignored.
        assert!(r
            .replace(NodeState {
                revision: 1,
                server_id: "x".into(),
                devices: vec![]
            })
            .is_none());
        assert!(
            r.wg_peers("10.66.0.0/16".parse().unwrap(), None).is_empty(),
            "revoked: no peers at all"
        );
        let s3 = NodeState {
            revision: 3,
            server_id: "x".into(),
            devices: vec![dev("c", 4, 0xcc, false)],
        };
        r.replace(s3).unwrap();
        let peers = r.wg_peers("10.66.0.0/16".parse().unwrap(), None);
        assert_eq!(peers.len(), 2, "main peer + probe peer");
        assert_eq!(peers[0].allowed_ips, vec!["10.66.0.4/32".to_string()]);
        assert!(
            peers[1].allowed_ips.is_empty(),
            "probe peer carries no traffic"
        );
    }
}

/// Node-level behaviour of suspension: the real registry behind a real NQX
/// server (loopback UDP + TCP, in-memory TUN), driven by desired states as
/// the control plane sends them.
#[cfg(test)]
mod suspension_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use nqx_proto::RetryClass;
    use nqx_transport::packet_io::mem;
    use nqx_transport::{
        connect_any, Binding, ClientSettings, ConnectError, Identity, ServerSettings, SessionEnd,
    };
    use nyqorix_common::{Key32, Secret32};

    use super::*;

    const NQX_V4: &str = "10.67.0.0/16";
    const WG_V4: &str = "10.66.0.0/16";

    /// A device as the control plane encodes it (suspended ⇒ also `revoked`,
    /// so that older nodes fail closed).
    fn device(pin: &KeyPin, revoked: bool, suspended: bool) -> NodeDevice {
        NodeDevice {
            id: "phone".into(),
            name: "phone".into(),
            addr_index: 7,
            wg_public_key: Key32([7; 32]),
            wg_preshared_key: Secret32::new([1; 32]),
            nqx_pin: pin.to_hex(),
            wg_probe_public_key: Some(Key32([8; 32])),
            revoked: revoked || suspended,
            suspended,
        }
    }

    fn state(revision: u64, d: NodeDevice) -> NodeState {
        NodeState {
            revision,
            server_id: "lab-1".into(),
            devices: vec![d],
        }
    }

    struct Node {
        registry: Arc<Registry>,
        nqx: NqxServer<mem::MemTun>,
        pin: KeyPin,
    }

    impl Node {
        fn client(&self, binding: Binding) -> ClientSettings {
            let addr = match binding {
                Binding::Quic => self.nqx.local_addr().unwrap(),
                Binding::Tls => self.nqx.local_tcp_addr().unwrap(),
            };
            let mut c = ClientSettings::new(addr, vec![self.pin]);
            c.want_ipv6 = false;
            c.connect_timeout = Duration::from_secs(3);
            c
        }

        /// What the node's sync loop does with a new state.
        fn apply(&self, s: NodeState) -> Changes {
            let changes = self.registry.replace(s).expect("newer revision");
            close_sessions(&self.nqx, &changes.lost_access);
            changes
        }
    }

    fn node() -> Node {
        let registry = Arc::new(Registry::new(NQX_V4.parse().unwrap(), None));
        let id = Identity::generate().unwrap();
        let settings = ServerSettings {
            listen: "127.0.0.1:0".parse().unwrap(),
            tcp_listen: Some("127.0.0.1:0".parse().unwrap()),
            ..Default::default()
        };
        let (tun, _handle) = mem::pair(64);
        let nqx = NqxServer::bind(settings, &id, registry.clone(), Arc::new(tun)).unwrap();
        let n = nqx.clone();
        tokio::spawn(async move { n.run().await });
        Node {
            registry,
            nqx,
            pin: id.pin(),
        }
    }

    fn refused_with(e: &ConnectError, want: ErrorCode) -> bool {
        matches!(e, ConnectError::Rejected { code, .. } if *code == want)
    }

    #[tokio::test]
    async fn suspended_device_is_refused_with_subscription_inactive_and_resumes() {
        let n = node();
        let dev = Identity::generate().unwrap();
        let pin = dev.pin();
        let wg = || n.registry.wg_peers(WG_V4.parse().unwrap(), None);

        // Active: both bindings work, WireGuard has the peer (+ probe peer).
        n.apply(state(1, device(&pin, false, false)));
        assert_eq!(wg().len(), 2);
        let sess = connect_any(Binding::Quic, &n.client(Binding::Quic), &dev, None)
            .await
            .unwrap();
        assert_eq!(
            sess.server_hello().ipv4,
            Some(("10.67.0.7".parse().unwrap(), 16))
        );
        let (t, _h) = mem::pair(8);
        let s2 = sess.clone();
        let run = tokio::spawn(async move { s2.run(Arc::new(t)).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(n.nqx.session_count(), 1);

        // Suspended: live session closed with SUBSCRIPTION_INACTIVE, the
        // WireGuard peers are gone, new handshakes are refused with the code.
        let changes = n.apply(state(2, device(&pin, false, true)));
        assert_eq!(
            changes.lost_access,
            vec![LostAccess {
                device_id: "phone".into(),
                code: ErrorCode::SubscriptionInactive
            }]
        );
        assert_eq!(changes.active, 0);
        let end = tokio::time::timeout(Duration::from_secs(3), run)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                end,
                SessionEnd::Closed {
                    code: ErrorCode::SubscriptionInactive,
                    ..
                }
            ),
            "{end:?}"
        );
        assert_eq!(end.retry_class(), RetryClass::Permanent);
        assert!(wg().is_empty(), "no WireGuard peer while suspended");
        assert_eq!(n.registry.authorize(&pin), AuthDecision::Suspended);
        for b in [Binding::Quic, Binding::Tls] {
            let e = connect_any(b, &n.client(b), &dev, None)
                .await
                .err()
                .unwrap();
            assert!(
                refused_with(&e, ErrorCode::SubscriptionInactive),
                "{b:?}: {e:?}"
            );
        }

        // Resumed: same keys, same address, both transports work again.
        let changes = n.apply(state(3, device(&pin, false, false)));
        assert!(changes.lost_access.is_empty());
        assert_eq!(wg().len(), 2);
        for b in [Binding::Quic, Binding::Tls] {
            let s = connect_any(b, &n.client(b), &dev, None).await.unwrap();
            assert_eq!(
                s.server_hello().ipv4,
                Some(("10.67.0.7".parse().unwrap(), 16))
            );
        }

        // Revoked (not suspended): closed and refused with DEVICE_REVOKED.
        let sess = connect_any(Binding::Tls, &n.client(Binding::Tls), &dev, None)
            .await
            .unwrap();
        let (t, _h) = mem::pair(8);
        let s2 = sess.clone();
        let run = tokio::spawn(async move { s2.run(Arc::new(t)).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let changes = n.apply(state(4, device(&pin, true, false)));
        assert_eq!(changes.lost_access[0].code, ErrorCode::DeviceRevoked);
        let end = tokio::time::timeout(Duration::from_secs(3), run)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                end,
                SessionEnd::Closed {
                    code: ErrorCode::DeviceRevoked,
                    ..
                }
            ),
            "{end:?}"
        );
        let e = connect_any(Binding::Quic, &n.client(Binding::Quic), &dev, None)
            .await
            .err()
            .unwrap();
        assert!(refused_with(&e, ErrorCode::DeviceRevoked), "{e:?}");
        assert_eq!(
            n.nqx
                .metrics()
                .auth_suspended
                .load(std::sync::atomic::Ordering::Relaxed),
            2
        );
    }

    #[test]
    fn suspension_of_inactive_or_deleted_devices() {
        let r = Registry::new(NQX_V4.parse().unwrap(), None);
        let pin = KeyPin([3; 32]);
        // Suspending an already revoked device closes nothing new.
        r.replace(state(1, device(&pin, true, false)));
        let c = r.replace(state(2, device(&pin, false, true))).unwrap();
        assert!(c.lost_access.is_empty());
        // A suspended device that is then deleted lost access earlier.
        let c = r
            .replace(NodeState {
                revision: 3,
                server_id: "lab-1".into(),
                devices: vec![],
            })
            .unwrap();
        assert!(c.lost_access.is_empty());
        // Older control plane (no `suspended` field): plain revocation.
        let mut d = device(&pin, true, false);
        d.suspended = false;
        r.replace(state(4, d));
        assert_eq!(r.authorize(&pin), AuthDecision::Revoked);
    }
}
