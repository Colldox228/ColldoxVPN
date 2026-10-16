//! Device profile: everything a client needs to connect (docs/PROFILE_FORMAT.md).
//!
//! A profile is JSON. It is delivered as a file, as a `nyqorix://import/<data>`
//! link (base64url without padding) or as a QR code of that link. It contains
//! the device's private keys, so it must be handled as a secret.
//!
//! Compatibility: readers ignore unknown fields (new optional fields can be
//! added without breaking older apps); incompatible changes bump `v`, which
//! readers check strictly.

use std::collections::HashSet;
use std::fmt;
use std::net::IpAddr;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ipnet::{Ipv4Net, Ipv6Net};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::secret::{Key32, Secret32};

pub const PROFILE_VERSION: u32 = 1;
pub const LINK_PREFIX: &str = "nyqorix://import/";
pub const MAX_SERVERS: usize = 32;
pub const MAX_DNS: usize = 4;
pub const MAX_LINK_LEN: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportKind {
    /// WireGuard over UDP (stable).
    Wireguard,
    /// NQX over QUIC (experimental).
    NqxQuic,
    /// NQX over TLS 1.3 / TCP (experimental; for networks without UDP).
    NqxTls,
}

impl TransportKind {
    pub fn is_experimental(self) -> bool {
        !matches!(self, TransportKind::Wireguard)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TransportKind::Wireguard => "wireguard",
            TransportKind::NqxQuic => "nqx-quic",
            TransportKind::NqxTls => "nqx-tls",
        }
    }
}

impl fmt::Display for TransportKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for TransportKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "wireguard" | "wg" => Ok(TransportKind::Wireguard),
            "nqx-quic" | "nqx" => Ok(TransportKind::NqxQuic),
            "nqx-tls" => Ok(TransportKind::NqxTls),
            other => Err(format!(
                "unknown transport '{other}' (wireguard|nqx-quic|nqx-tls)"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WgEndpoint {
    pub port: u16,
    pub public_key: Key32,
    /// Additional ports that the server redirects to `port` (configured by the
    /// administrator for networks that only allow specific ports).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alt_ports: Vec<u16>,
    pub ipv4: Option<Ipv4Net>,
    pub ipv6: Option<Ipv6Net>,
    pub mtu: u16,
    /// Server address inside the tunnel (latency probes, speed test).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<IpAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NqxEndpoint {
    pub quic_port: Option<u16>,
    pub tls_port: Option<u16>,
    /// Hex SHA-256 pins of the server's public key(s).
    pub pins: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerEntry {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// IP address or DNS name of the server.
    pub host: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egress_ips: Vec<IpAddr>,
    pub wg: Option<WgEndpoint>,
    pub nqx: Option<NqxEndpoint>,
}

/// Administrator policy embedded in the profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    /// Transports this device may use. Empty = all transports present in the profile.
    #[serde(default)]
    pub allowed_transports: Vec<TransportKind>,
    /// Whether the client may use experimental transports at all.
    #[serde(default)]
    pub allow_experimental: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub v: u32,
    pub provider: String,
    pub device_id: String,
    pub device_name: String,
    pub issued_at: u64,
    pub wg_private_key: Secret32,
    pub wg_preshared_key: Secret32,
    pub nqx_key_seed: Secret32,
    /// Separate WireGuard identity used only by diagnostics: its server-side
    /// peer has no allowed IPs (handshakes only, no traffic), so probing never
    /// disturbs the real peer's replay state or endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wg_probe_key: Option<Secret32>,
    pub dns: Vec<IpAddr>,
    pub servers: Vec<ServerEntry>,
    #[serde(default)]
    pub policy: Policy,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProfileError {
    #[error("not a Nyqorix VPN profile link")]
    NotALink,
    #[error("profile data is not valid base64")]
    Base64,
    #[error("profile is too large")]
    TooLarge,
    #[error("profile JSON is invalid: {0}")]
    Json(String),
    #[error("profile version {0} is not supported by this app (supported: {PROFILE_VERSION}); update the app")]
    Version(u32),
    #[error("invalid profile: {0}")]
    Invalid(String),
}

fn invalid(msg: impl Into<String>) -> ProfileError {
    ProfileError::Invalid(msg.into())
}

fn valid_text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}

/// Accepts IPv4/IPv6 literals and DNS names (RFC 1123 labels).
pub fn valid_host(h: &str) -> bool {
    if h.parse::<IpAddr>().is_ok() {
        return true;
    }
    h.len() <= 253
        && h.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
}

impl Profile {
    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.v != PROFILE_VERSION {
            return Err(ProfileError::Version(self.v));
        }
        if !valid_text(&self.provider, 64) {
            return Err(invalid("provider name"));
        }
        if !valid_text(&self.device_id, 64) || !valid_text(&self.device_name, 64) {
            return Err(invalid("device id/name"));
        }
        if self.dns.len() > MAX_DNS {
            return Err(invalid("too many DNS servers"));
        }
        if self.servers.is_empty() || self.servers.len() > MAX_SERVERS {
            return Err(invalid("profile must list 1..=32 servers"));
        }
        let mut ids = HashSet::new();
        for s in &self.servers {
            if !valid_text(&s.id, 64) || !ids.insert(&s.id) {
                return Err(invalid(format!(
                    "server id '{}' is empty or duplicated",
                    s.id
                )));
            }
            if !valid_text(&s.name, 64) {
                return Err(invalid("server name"));
            }
            if let Some(c) = &s.country {
                if c.len() != 2 || !c.chars().all(|c| c.is_ascii_uppercase()) {
                    return Err(invalid("country must be an ISO 3166 alpha-2 code"));
                }
            }
            if !valid_host(&s.host) {
                return Err(invalid(format!("server host '{}'", s.host)));
            }
            if s.wg.is_none() && s.nqx.is_none() {
                return Err(invalid(format!("server '{}' has no transports", s.name)));
            }
            if let Some(wg) = &s.wg {
                if wg.port == 0 || wg.alt_ports.contains(&0) || wg.alt_ports.len() > 8 {
                    return Err(invalid("WireGuard port"));
                }
                if wg.ipv4.is_none() && wg.ipv6.is_none() {
                    return Err(invalid("WireGuard endpoint without tunnel address"));
                }
                if !(1280..=1500).contains(&wg.mtu) {
                    return Err(invalid("WireGuard MTU must be 1280..=1500"));
                }
            }
            if let Some(nqx) = &s.nqx {
                if nqx.quic_port.is_none() && nqx.tls_port.is_none() {
                    return Err(invalid("NQX endpoint without ports"));
                }
                if nqx.quic_port == Some(0) || nqx.tls_port == Some(0) {
                    return Err(invalid("NQX port"));
                }
                if nqx.pins.is_empty() || nqx.pins.len() > 4 {
                    return Err(invalid("NQX endpoint needs 1..=4 key pins"));
                }
                for p in &nqx.pins {
                    if p.len() != 64
                        || !p
                            .chars()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                    {
                        return Err(invalid("NQX pin must be 64 lowercase hex characters"));
                    }
                }
            }
        }
        Ok(())
    }

    /// Transports available for a server under the profile policy.
    pub fn transports_for(
        &self,
        server: &ServerEntry,
        experimental_enabled: bool,
    ) -> Vec<TransportKind> {
        let mut out = Vec::new();
        if server.wg.is_some() {
            out.push(TransportKind::Wireguard);
        }
        if let Some(a) = &server.nqx {
            if a.quic_port.is_some() {
                out.push(TransportKind::NqxQuic);
            }
            if a.tls_port.is_some() {
                out.push(TransportKind::NqxTls);
            }
        }
        out.retain(|t| {
            self.policy.allowed_transports.is_empty() || self.policy.allowed_transports.contains(t)
        });
        out.retain(|t| {
            !t.is_experimental() || (self.policy.allow_experimental && experimental_enabled)
        });
        out
    }

    pub fn server(&self, id_or_name: &str) -> Option<&ServerEntry> {
        self.servers
            .iter()
            .find(|s| s.id == id_or_name || s.name.eq_ignore_ascii_case(id_or_name))
    }

    pub fn from_json(s: &str) -> Result<Self, ProfileError> {
        if s.len() > MAX_LINK_LEN {
            return Err(ProfileError::TooLarge);
        }
        // Check the version first so that a future profile gives a clear message.
        #[derive(Deserialize)]
        struct V {
            v: u32,
        }
        let v: V = serde_json::from_str(s).map_err(|e| ProfileError::Json(e.to_string()))?;
        if v.v != PROFILE_VERSION {
            return Err(ProfileError::Version(v.v));
        }
        let p: Profile = serde_json::from_str(s).map_err(|e| ProfileError::Json(e.to_string()))?;
        p.validate()?;
        Ok(p)
    }

    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect("profile serialises")
    }

    pub fn to_link(&self) -> String {
        let json = serde_json::to_string(self).expect("profile serialises");
        format!("{LINK_PREFIX}{}", URL_SAFE_NO_PAD.encode(json))
    }

    /// Parses a link, raw JSON or a file's contents.
    pub fn parse_any(input: &str) -> Result<Self, ProfileError> {
        let t = input.trim();
        if t.len() > MAX_LINK_LEN {
            return Err(ProfileError::TooLarge);
        }
        if t.starts_with('{') {
            return Self::from_json(t);
        }
        let data = t.strip_prefix(LINK_PREFIX).ok_or(ProfileError::NotALink)?;
        let bytes = URL_SAFE_NO_PAD
            .decode(data.trim_end_matches('='))
            .map_err(|_| ProfileError::Base64)?;
        let json = String::from_utf8(bytes).map_err(|_| ProfileError::Base64)?;
        Self::from_json(&json)
    }
}

/// wg-quick configuration of `profile` for one server (by id or name), for
/// the official WireGuard apps (iPhone, iPad, Windows, macOS, Linux,
/// Android). Contains the device's private key: handle it like the profile.
///
/// All traffic goes through the tunnel (`AllowedIPs = 0.0.0.0/0, ::/0`) even
/// if the server has no IPv6 address for the device, so IPv6 cannot leak
/// around the tunnel.
pub fn wireguard_config(profile: &Profile, server_id: &str) -> Result<String, ProfileError> {
    let s = profile
        .server(server_id)
        .ok_or_else(|| invalid(format!("server '{server_id}' is not in the profile")))?;
    let wg =
        s.wg.as_ref()
            .ok_or_else(|| invalid(format!("server '{}' has no WireGuard endpoint", s.id)))?;
    let mut addrs = Vec::new();
    if let Some(a) = wg.ipv4 {
        addrs.push(a.to_string());
    }
    if let Some(a) = wg.ipv6 {
        addrs.push(a.to_string());
    }
    if addrs.is_empty() {
        return Err(invalid("WireGuard endpoint without tunnel address"));
    }
    // Profiles are validated on parse, but this is also called on freshly
    // built ones: never emit a line break from a text field into the file.
    for t in [&profile.provider, &profile.device_name, &s.name, &s.host] {
        if t.chars().any(char::is_control) {
            return Err(invalid("control characters in profile text"));
        }
    }
    let host = if s.host.contains(':') {
        format!("[{}]", s.host)
    } else {
        s.host.clone()
    };
    let mut out = format!(
        "# {} — {} ({})\n[Interface]\nPrivateKey = {}\nAddress = {}\n",
        profile.provider,
        profile.device_name,
        s.name,
        profile.wg_private_key.to_base64(),
        addrs.join(", "),
    );
    if !profile.dns.is_empty() {
        let dns: Vec<String> = profile.dns.iter().map(|d| d.to_string()).collect();
        out.push_str(&format!("DNS = {}\n", dns.join(", ")));
    }
    out.push_str(&format!(
        "MTU = {}\n\n[Peer]\nPublicKey = {}\nPresharedKey = {}\nAllowedIPs = 0.0.0.0/0, ::/0\nEndpoint = {}:{}\nPersistentKeepalive = 25\n",
        wg.mtu,
        wg.public_key,
        profile.wg_preshared_key.to_base64(),
        host,
        wg.port
    ));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{wg_generate_private, wg_public_key};

    pub fn sample() -> Profile {
        Profile {
            v: 1,
            provider: "Nyqorix VPN".into(),
            device_id: "4f8e2a8e-0d3c-4bd3-9a51-1f0c3e9c2b10".into(),
            device_name: "Телефон".into(),
            issued_at: 1_760_000_000,
            wg_private_key: wg_generate_private(),
            wg_preshared_key: Secret32::random(),
            nqx_key_seed: Secret32::random(),
            wg_probe_key: Some(wg_generate_private()),
            dns: vec![
                "1.1.1.1".parse().unwrap(),
                "2606:4700:4700::1111".parse().unwrap(),
            ],
            servers: vec![ServerEntry {
                id: "fra-1".into(),
                name: "Frankfurt".into(),
                country: Some("DE".into()),
                host: "203.0.113.10".into(),
                egress_ips: vec!["203.0.113.10".parse().unwrap()],
                wg: Some(WgEndpoint {
                    port: 51820,
                    public_key: wg_public_key(&wg_generate_private()),
                    alt_ports: vec![],
                    ipv4: Some("10.66.0.5/16".parse().unwrap()),
                    ipv6: Some("fd42:a37b:91c0:1::5/64".parse().unwrap()),
                    mtu: 1420,
                    gateway: Some("10.66.0.1".parse().unwrap()),
                }),
                nqx: Some(NqxEndpoint {
                    quic_port: Some(8443),
                    tls_port: Some(8443),
                    pins: vec!["ab".repeat(32)],
                }),
            }],
            policy: Policy::default(),
        }
    }

    #[test]
    fn link_roundtrip_and_size() {
        let p = sample();
        let link = p.to_link();
        assert!(link.starts_with(LINK_PREFIX));
        assert!(
            link.len() < 1400,
            "fits a QR code comfortably: {}",
            link.len()
        );
        assert_eq!(Profile::parse_any(&link).unwrap(), p);
        assert_eq!(Profile::parse_any(&p.to_json_pretty()).unwrap(), p);
    }

    #[test]
    fn rejects_bad_profiles() {
        let mut p = sample();
        p.v = 2;
        assert_eq!(
            Profile::from_json(&serde_json::to_string(&p).unwrap()),
            Err(ProfileError::Version(2))
        );
        let mut p = sample();
        p.servers[0].host = "bad host".into();
        assert!(p.validate().is_err());
        let mut p = sample();
        p.servers[0].nqx.as_mut().unwrap().pins = vec!["AB".repeat(32)];
        assert!(p.validate().is_err());
        let mut p = sample();
        p.servers.push(p.servers[0].clone());
        assert!(p.validate().is_err(), "duplicate server id");
        assert_eq!(
            Profile::parse_any("https://example.com"),
            Err(ProfileError::NotALink)
        );
        assert_eq!(
            Profile::parse_any("nyqorix://import/!!!"),
            Err(ProfileError::Base64)
        );
        // Forward compatibility: unknown fields are ignored, not rejected.
        let p = sample();
        let unknown = p.to_json_pretty().replacen("{", "{\"future_field\":1,", 1);
        assert_eq!(Profile::from_json(&unknown).unwrap(), p);
    }

    #[test]
    fn transports_respect_policy() {
        let mut p = sample();
        let s = p.servers[0].clone();
        assert_eq!(p.transports_for(&s, true), vec![TransportKind::Wireguard]);
        p.policy.allow_experimental = true;
        assert_eq!(
            p.transports_for(&s, true),
            vec![
                TransportKind::Wireguard,
                TransportKind::NqxQuic,
                TransportKind::NqxTls
            ]
        );
        assert_eq!(p.transports_for(&s, false), vec![TransportKind::Wireguard]);
        p.policy.allowed_transports = vec![TransportKind::NqxTls];
        assert_eq!(p.transports_for(&s, true), vec![TransportKind::NqxTls]);
    }

    #[test]
    fn debug_output_has_no_secrets() {
        let p = sample();
        let dbg = format!("{p:?}");
        assert!(!dbg.contains(&p.wg_private_key.to_base64()));
        assert!(!dbg.contains(&p.nqx_key_seed.to_base64()));
    }

    /// Parses `key = value` lines of one wg-quick section.
    fn section<'a>(conf: &'a str, name: &str) -> Vec<(&'a str, &'a str)> {
        conf.split("\n\n")
            .find(|b| b.lines().any(|l| l == name))
            .unwrap_or_else(|| panic!("no {name} in {conf}"))
            .lines()
            .filter_map(|l| l.split_once(" = "))
            .collect()
    }

    #[test]
    fn wireguard_config_has_keys_addresses_and_endpoint() {
        let p = sample();
        let wg = p.servers[0].wg.clone().unwrap();
        let conf = wireguard_config(&p, "fra-1").unwrap();
        assert!(
            conf.starts_with("# Nyqorix VPN — Телефон (Frankfurt)\n"),
            "{conf}"
        );
        let i = section(&conf, "[Interface]");
        assert_eq!(
            i,
            vec![
                ("PrivateKey", p.wg_private_key.to_base64().as_str()),
                ("Address", "10.66.0.5/16, fd42:a37b:91c0:1::5/64"),
                ("DNS", "1.1.1.1, 2606:4700:4700::1111"),
                ("MTU", "1420"),
            ]
        );
        let peer = section(&conf, "[Peer]");
        let public = wg.public_key.to_base64();
        let psk = p.wg_preshared_key.to_base64();
        assert_eq!(
            peer,
            vec![
                ("PublicKey", public.as_str()),
                ("PresharedKey", psk.as_str()),
                ("AllowedIPs", "0.0.0.0/0, ::/0"),
                ("Endpoint", "203.0.113.10:51820"),
                ("PersistentKeepalive", "25"),
            ]
        );
        // The server can also be chosen by its name.
        assert_eq!(wireguard_config(&p, "frankfurt").unwrap(), conf);
    }

    #[test]
    fn wireguard_config_ipv6_host_ipv4_only_and_no_dns() {
        let mut p = sample();
        p.servers[0].host = "2001:db8::10".into();
        p.servers[0].wg.as_mut().unwrap().ipv6 = None;
        p.dns.clear();
        let conf = wireguard_config(&p, "fra-1").unwrap();
        let i = section(&conf, "[Interface]");
        assert!(i.contains(&("Address", "10.66.0.5/16")), "{conf}");
        assert!(!conf.contains("DNS ="), "no empty DNS line: {conf}");
        // IPv6 still goes into the tunnel (no leak around it).
        assert!(section(&conf, "[Peer]").contains(&("AllowedIPs", "0.0.0.0/0, ::/0")));
        assert!(section(&conf, "[Peer]").contains(&("Endpoint", "[2001:db8::10]:51820")));
    }

    #[test]
    fn wireguard_config_errors() {
        let mut p = sample();
        assert!(matches!(
            wireguard_config(&p, "nope"),
            Err(ProfileError::Invalid(m)) if m.contains("not in the profile")
        ));
        p.servers[0].wg = None;
        assert!(matches!(
            wireguard_config(&p, "fra-1"),
            Err(ProfileError::Invalid(m)) if m.contains("no WireGuard endpoint")
        ));
        let mut p = sample();
        p.device_name = "a\n[Peer]".into();
        assert!(wireguard_config(&p, "fra-1").is_err(), "no injected lines");
    }

    #[test]
    fn hosts() {
        assert!(valid_host("vpn.example.com"));
        assert!(valid_host("2001:db8::1"));
        assert!(!valid_host("-bad.example"));
        assert!(!valid_host(""));
        assert!(!valid_host("a..b"));
    }
}
