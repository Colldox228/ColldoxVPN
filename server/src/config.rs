//! Node configuration (`/etc/aethervpn/node.toml`). See deploy/node.example.toml.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use ipnet::{Ipv4Net, Ipv6Net};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_product")]
    pub product_name: String,
    pub server_id: String,
    #[serde(default = "default_state_dir")]
    pub state_dir: PathBuf,
    #[serde(default = "default_key_dir")]
    pub key_dir: PathBuf,
    pub control: ControlConfig,
    pub network: NetworkConfig,
    #[serde(default)]
    pub wireguard: WgConfig,
    #[serde(default)]
    pub avp: AvpConfig,
    #[serde(default)]
    pub firewall: FirewallConfig,
    #[serde(default)]
    pub metrics: MetricsConfig,
    #[serde(default)]
    pub services: ServicesConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlConfig {
    /// Base URL of the control plane node API (http://127.0.0.1:7801).
    pub url: String,
    pub token_file: PathBuf,
    #[serde(default = "default_poll")]
    pub poll_interval_s: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkConfig {
    /// Interface towards the internet; empty = detect from the default route.
    #[serde(default)]
    pub egress_interface: String,
    /// Public addresses of this server (shown to users as "your IP").
    #[serde(default)]
    pub public_ips: Vec<IpAddr>,
    pub dns: Vec<IpAddr>,
    /// Whether the server can route IPv6 to the internet. If false, client
    /// IPv6 is rejected with ICMPv6 so it never bypasses the tunnel.
    #[serde(default)]
    pub ipv6_egress: bool,
    /// Block traffic between VPN clients.
    #[serde(default = "yes")]
    pub isolate_clients: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InterfaceMode {
    /// Create the interface with the kernel WireGuard module.
    Create,
    /// Use an existing interface (e.g. created by wireguard-go); only configure it.
    Existing,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WgConfig {
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "default_wg_if")]
    pub interface: String,
    #[serde(default = "default_mode")]
    pub mode: InterfaceMode,
    #[serde(default = "default_wg_port")]
    pub listen_port: u16,
    /// Extra UDP ports redirected to `listen_port` (only ports the
    /// administrator chose to offer).
    #[serde(default)]
    pub alt_ports: Vec<u16>,
    #[serde(default = "default_wg_v4")]
    pub ipv4: Ipv4Net,
    pub ipv6: Option<Ipv6Net>,
    #[serde(default = "default_wg_mtu")]
    pub mtu: u16,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AvpConfig {
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "default_avp_listen")]
    pub listen: SocketAddr,
    /// TLS/TCP fallback listener; omit to disable.
    pub tcp_listen: Option<SocketAddr>,
    #[serde(default = "default_avp_if")]
    pub interface: String,
    #[serde(default = "default_avp_v4")]
    pub ipv4: Ipv4Net,
    pub ipv6: Option<Ipv6Net>,
    #[serde(default = "default_avp_mtu")]
    pub max_mtu: u16,
    #[serde(default = "default_max_sessions")]
    pub max_sessions: usize,
    #[serde(default = "default_cc")]
    pub congestion: String,
    #[serde(default = "default_keepalive")]
    pub keepalive_s: u64,
    #[serde(default = "default_idle")]
    pub idle_timeout_s: u64,
    /// Handshakes allowed per source address (IPv4 /32, IPv6 /64): burst and
    /// sustained rate. Mobile carriers put many users behind one CGNAT
    /// address, so these must not be too strict.
    #[serde(default = "default_hs_burst")]
    pub handshake_burst: u32,
    #[serde(default = "default_hs_rate")]
    pub handshakes_per_minute: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirewallConfig {
    /// Manage the `inet aethervpn` nftables table (NAT, forwarding, MSS clamp).
    #[serde(default)]
    pub manage: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsConfig {
    #[serde(default = "default_metrics")]
    pub listen: SocketAddr,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServicesConfig {
    /// UDP echo on tunnel gateway addresses (latency/loss probes). 0 = off.
    #[serde(default = "default_echo")]
    pub echo_port: u16,
    /// TCP speed test on tunnel gateway addresses. 0 = off.
    #[serde(default = "default_speed")]
    pub speedtest_port: u16,
    #[serde(default = "default_speed_max")]
    pub speedtest_max_bytes: u64,
}

fn yes() -> bool {
    true
}
/// Without kernel IPv6, the unspecified address `[::]` falls back to
/// `0.0.0.0` (same port); a specific IPv6 address is an error.
pub fn ipv4_fallback(addr: SocketAddr) -> Result<SocketAddr> {
    match addr.ip() {
        IpAddr::V6(v6) if v6.is_unspecified() => Ok(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            addr.port(),
        )),
        IpAddr::V6(_) => bail!("listen address {addr} is IPv6, but the kernel has IPv6 disabled"),
        IpAddr::V4(_) => Ok(addr),
    }
}

fn default_product() -> String {
    aether_common::DEFAULT_PRODUCT_NAME.into()
}
fn default_state_dir() -> PathBuf {
    "/var/lib/aethervpn".into()
}
fn default_key_dir() -> PathBuf {
    "/etc/aethervpn/keys".into()
}
fn default_poll() -> u64 {
    5
}
fn default_wg_if() -> String {
    "wg0".into()
}
fn default_mode() -> InterfaceMode {
    InterfaceMode::Create
}
fn default_wg_port() -> u16 {
    51820
}
fn default_wg_v4() -> Ipv4Net {
    "10.66.0.0/16".parse().unwrap()
}
fn default_wg_mtu() -> u16 {
    1420
}
fn default_avp_listen() -> SocketAddr {
    "[::]:8443".parse().unwrap()
}
fn default_avp_if() -> String {
    "avp0".into()
}
fn default_avp_v4() -> Ipv4Net {
    "10.67.0.0/16".parse().unwrap()
}
fn default_avp_mtu() -> u16 {
    1380
}
fn default_max_sessions() -> usize {
    1024
}
fn default_cc() -> String {
    // Measured: CUBIC collapses on random loss (see QuicParams::default).
    "bbr".into()
}
fn default_keepalive() -> u64 {
    20
}
fn default_idle() -> u64 {
    60
}
fn default_hs_burst() -> u32 {
    60
}
fn default_hs_rate() -> u32 {
    300
}
fn default_metrics() -> SocketAddr {
    "127.0.0.1:9810".parse().unwrap()
}
fn default_echo() -> u16 {
    7
}
fn default_speed() -> u16 {
    7001
}
fn default_speed_max() -> u64 {
    256 * 1024 * 1024
}

impl Default for WgConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}
impl Default for AvpConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}
impl Default for MetricsConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}
impl Default for ServicesConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}

fn valid_ifname(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 15
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let cfg: Config =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.server_id.is_empty()
            || self.server_id.len() > 64
            || self
                .server_id
                .chars()
                .any(|c| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        {
            bail!("server_id must be 1..64 characters [A-Za-z0-9_-]");
        }
        if !self.control.url.starts_with("http://") {
            bail!("control.url must start with http:// (control plane on localhost or reached through a management WireGuard tunnel)");
        }
        if !self.network.egress_interface.is_empty()
            && !valid_ifname(&self.network.egress_interface)
        {
            bail!("network.egress_interface is not a valid interface name");
        }
        if self.network.dns.is_empty() || self.network.dns.len() > 4 {
            bail!("network.dns must list 1..4 resolvers");
        }
        if self.wireguard.enabled {
            if !valid_ifname(&self.wireguard.interface) {
                bail!("wireguard.interface is not a valid interface name");
            }
            if !(1280..=1500).contains(&self.wireguard.mtu) {
                bail!("wireguard.mtu must be 1280..1500");
            }
            if self.wireguard.ipv4.prefix_len() > 30 {
                bail!("wireguard.ipv4 network is too small");
            }
        }
        if self.avp.enabled {
            if !valid_ifname(&self.avp.interface) {
                bail!("avp.interface is not a valid interface name");
            }
            if !(1280..=9000).contains(&self.avp.max_mtu) {
                bail!("avp.max_mtu must be 1280..9000");
            }
            self.avp
                .congestion
                .parse::<avp_transport::Congestion>()
                .map_err(anyhow::Error::msg)?;
        }
        if self.wireguard.enabled && self.avp.enabled {
            if self.wireguard.ipv4.contains(&self.avp.ipv4.network())
                || self.avp.ipv4.contains(&self.wireguard.ipv4.network())
            {
                bail!("wireguard.ipv4 and avp.ipv4 must not overlap");
            }
            if let (Some(a), Some(b)) = (self.wireguard.ipv6, self.avp.ipv6) {
                if a.contains(&b.network()) || b.contains(&a.network()) {
                    bail!("wireguard.ipv6 and avp.ipv6 must not overlap");
                }
            }
        }
        Ok(())
    }

    pub fn wg_gateway_v4(&self) -> Ipv4Addr {
        aether_common::addr::v4_host(self.wireguard.ipv4, 1).expect("validated network")
    }
    pub fn wg_gateway_v6(&self) -> Option<Ipv6Addr> {
        self.wireguard
            .ipv6
            .and_then(|n| aether_common::addr::v6_host(n, 1))
    }
    pub fn avp_gateway_v4(&self) -> Ipv4Addr {
        aether_common::addr::v4_host(self.avp.ipv4, 1).expect("validated network")
    }
    pub fn avp_gateway_v6(&self) -> Option<Ipv6Addr> {
        self.avp
            .ipv6
            .and_then(|n| aether_common::addr::v6_host(n, 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: &str = r#"
server_id = "fra-1"
[control]
url = "http://127.0.0.1:7801"
token_file = "/etc/aethervpn/node.token"
[network]
dns = ["1.1.1.1"]
"#;

    #[test]
    fn ipv4_fallback_without_kernel_ipv6() {
        let any6: SocketAddr = "[::]:8443".parse().unwrap();
        assert_eq!(
            super::ipv4_fallback(any6).unwrap(),
            "0.0.0.0:8443".parse().unwrap()
        );
        let v4: SocketAddr = "192.0.2.1:443".parse().unwrap();
        assert_eq!(super::ipv4_fallback(v4).unwrap(), v4);
        assert!(super::ipv4_fallback("[2001:db8::1]:8443".parse().unwrap()).is_err());
    }

    #[test]
    fn minimal_config_gets_defaults() {
        let c: Config = toml::from_str(MIN).unwrap();
        c.validate().unwrap();
        assert_eq!(c.wireguard.listen_port, 51820);
        assert_eq!(c.avp.listen.port(), 8443);
        assert_eq!(c.wg_gateway_v4(), Ipv4Addr::new(10, 66, 0, 1));
        assert!(!c.firewall.manage, "firewall changes are opt-in");
        assert!(c.network.isolate_clients);
    }

    #[test]
    fn rejects_overlap_and_unknown_keys() {
        let bad = format!("{MIN}\n[avp]\nipv4 = \"10.66.128.0/17\"\n");
        let c: Config = toml::from_str(&bad).unwrap();
        assert!(c.validate().is_err());
        assert!(toml::from_str::<Config>(&format!("{MIN}\nbogus = 1\n")).is_err());
        let bad_if = MIN.replace(
            "[network]",
            "[network]\negress_interface = \"eth0; rm -rf /\"",
        );
        let c: Config = toml::from_str(&bad_if).unwrap();
        assert!(c.validate().is_err());
    }
}
