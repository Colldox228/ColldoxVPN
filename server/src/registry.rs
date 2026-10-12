//! Device registry: the node's view of the desired state, used to authorise
//! NQX sessions and to build the WireGuard peer list.

use std::collections::HashMap;
use std::sync::RwLock;

use ipnet::{Ipv4Net, Ipv6Net};
use nqx_transport::{AuthDecision, DeviceGrant, DeviceRegistry, KeyPin};
use nyqorix_common::addr::{v4_host, v6_host};
use nyqorix_common::api::{NodeDevice, NodeState};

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

/// What changed between two states (for closing sessions).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Devices that were active and are now revoked or deleted.
    pub lost_access: Vec<String>,
    pub total: usize,
    pub active: usize,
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
        let was_active: Vec<String> = g
            .state
            .devices
            .iter()
            .filter(|d| !d.revoked)
            .map(|d| d.id.clone())
            .collect();
        let now_active: std::collections::HashSet<&str> = state
            .devices
            .iter()
            .filter(|d| !d.revoked)
            .map(|d| d.id.as_str())
            .collect();
        let lost_access = was_active
            .into_iter()
            .filter(|id| !now_active.contains(id.as_str()))
            .collect();
        let by_pin = state
            .devices
            .iter()
            .enumerate()
            .filter_map(|(i, d)| KeyPin::from_hex(&d.nqx_pin).map(|p| (p, i)))
            .collect();
        let changes = Changes {
            lost_access,
            total: state.devices.len(),
            active: now_active.len(),
        };
        *g = Inner { state, by_pin };
        Some(changes)
    }

    pub fn state(&self) -> NodeState {
        self.inner.read().unwrap().state.clone()
    }

    /// WireGuard peers for all active devices, plus one diagnostics-only peer
    /// per device (probe key, no allowed IPs: handshakes only, no traffic).
    pub fn wg_peers(&self, v4: Ipv4Net, v6: Option<Ipv6Net>) -> Vec<PeerSpec> {
        let g = self.inner.read().unwrap();
        let mut peers = Vec::new();
        for d in g.state.devices.iter().filter(|d| !d.revoked) {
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
        if d.revoked {
            return AuthDecision::Revoked;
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
        assert_eq!(c.lost_access, vec!["a".to_string(), "b".to_string()]);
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
