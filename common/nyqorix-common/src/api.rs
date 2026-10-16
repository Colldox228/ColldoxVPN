//! JSON contract between `nyqorix-node` and `nyqorix-control`
//! (docs/CONTROL_PLANE_API.md §Node API).

use std::net::IpAddr;

use ipnet::{Ipv4Net, Ipv6Net};
use serde::{Deserialize, Serialize};

use crate::secret::{Key32, Secret32};

/// `GET /node/v1/state` — the complete desired state for one node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeState {
    /// Increases on every change; the node applies a state only if it is newer.
    pub revision: u64,
    pub server_id: String,
    pub devices: Vec<NodeDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDevice {
    pub id: String,
    pub name: String,
    pub addr_index: u32,
    pub wg_public_key: Key32,
    /// Needed by the node to configure the WireGuard peer.
    pub wg_preshared_key: Secret32,
    /// Hex SHA-256 of the device's NQX public key.
    pub nqx_pin: String,
    /// Diagnostics-only WireGuard key (peer without allowed IPs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wg_probe_public_key: Option<Key32>,
    /// No access. Revoked devices stay listed so the node can refuse them
    /// with a precise error and close their sessions.
    ///
    /// The control plane also sets this for *suspended* devices, so that a
    /// node that predates `suspended` fails closed (treats the device as
    /// revoked) instead of letting it in.
    pub revoked: bool,
    /// Access is paused (e.g. the subscription expired); the keys stay
    /// valid. Nodes remove the WireGuard peer, refuse NQX handshakes and
    /// close live sessions with `SUBSCRIPTION_INACTIVE`; resuming restores
    /// access without new keys. Takes precedence over `revoked` when both
    /// are set (see above).
    #[serde(default)]
    pub suspended: bool,
}

impl NodeDevice {
    /// Whether the device may use the VPN on this node.
    pub fn has_access(&self) -> bool {
        !self.revoked && !self.suspended
    }
}

/// Public facts about a node, reported by the node itself so that profiles
/// always match the real configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub wg_port: Option<u16>,
    pub wg_public_key: Option<crate::secret::Key32>,
    #[serde(default)]
    pub wg_alt_ports: Vec<u16>,
    pub wg_ipv4: Option<Ipv4Net>,
    pub wg_ipv6: Option<Ipv6Net>,
    pub wg_mtu: Option<u16>,
    pub nqx_quic_port: Option<u16>,
    pub nqx_tls_port: Option<u16>,
    #[serde(default)]
    pub nqx_pins: Vec<String>,
    #[serde(default)]
    pub public_ips: Vec<IpAddr>,
    pub node_version: String,
    /// Protocol revisions this node implements (for compatibility checks).
    pub nqx_revision_min: u16,
    pub nqx_revision_max: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionReport {
    pub device_id: String,
    /// "wireguard" | "nqx-quic" | "nqx-tls"
    pub transport: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    /// Seconds since the last WireGuard handshake / since the NQX session started.
    pub age_s: u64,
    pub rtt_ms: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeHealth {
    pub wireguard: Option<String>,
    pub nqx: Option<String>,
    pub firewall: Option<String>,
    /// Problems the administrator should know about (human-readable).
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// `POST /node/v1/report`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeReport {
    pub server_id: String,
    pub applied_revision: u64,
    pub uptime_s: u64,
    pub info: ServerInfo,
    pub sessions: Vec<SessionReport>,
    pub health: NodeHealth,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device_json(extra: &str) -> String {
        format!(
            r#"{{"id":"d1","name":"phone","addr_index":2,
            "wg_public_key":"{k}","wg_preshared_key":"{k}",
            "nqx_pin":"{pin}","revoked":false{extra}}}"#,
            k = Key32([7; 32]).to_base64(),
            pin = "ab".repeat(32),
        )
    }

    #[test]
    fn suspended_defaults_to_false_for_older_control_planes() {
        let d: NodeDevice = serde_json::from_str(&device_json("")).unwrap();
        assert!(!d.suspended);
        assert!(d.has_access());
        let d: NodeDevice = serde_json::from_str(&device_json(r#","suspended":true"#)).unwrap();
        assert!(d.suspended);
        assert!(!d.has_access());
        // Round trip keeps the flag.
        let back: NodeDevice = serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap();
        assert_eq!(back, d);
    }
}
