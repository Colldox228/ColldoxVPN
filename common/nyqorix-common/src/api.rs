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
    /// Revoked devices stay listed so the node can refuse them with a precise
    /// error and close their sessions.
    pub revoked: bool,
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
