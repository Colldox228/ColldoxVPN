//! Firewall/NAT rules in a dedicated nftables table `inet aethervpn`.
//!
//! The node never touches other tables. The table is replaced atomically and
//! removed with `aether-node teardown`. Note: in nftables a packet dropped by
//! *any* base chain is dropped, so a restrictive policy in another firewall
//! (ufw, firewalld) still applies; the installer detects and reports this.

use std::fmt::Write as _;
use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

use crate::config::Config;

pub const TABLE: &str = "aethervpn";

fn set<T: ToString>(items: &[T]) -> String {
    let v: Vec<String> = items.iter().map(|i| i.to_string()).collect();
    format!("{{ {} }}", v.join(", "))
}

/// Builds the complete table definition.
pub fn ruleset(cfg: &Config, egress: &str) -> String {
    let mut tunnels = Vec::new();
    let mut v4_nets = Vec::new();
    let mut v6_nets = Vec::new();
    let mut udp_ports = Vec::new();
    let mut tcp_ports = Vec::new();
    if cfg.wireguard.enabled {
        tunnels.push(format!("\"{}\"", cfg.wireguard.interface));
        v4_nets.push(cfg.wireguard.ipv4.trunc().to_string());
        if let Some(n) = cfg.wireguard.ipv6 {
            v6_nets.push(n.trunc().to_string());
        }
        udp_ports.push(cfg.wireguard.listen_port);
        udp_ports.extend(cfg.wireguard.alt_ports.iter().copied());
    }
    if cfg.avp.enabled {
        tunnels.push(format!("\"{}\"", cfg.avp.interface));
        v4_nets.push(cfg.avp.ipv4.trunc().to_string());
        if let Some(n) = cfg.avp.ipv6 {
            v6_nets.push(n.trunc().to_string());
        }
        udp_ports.push(cfg.avp.listen.port());
        if let Some(t) = cfg.avp.tcp_listen {
            tcp_ports.push(t.port());
        }
    }
    udp_ports.sort_unstable();
    udp_ports.dedup();
    let tun_set = set(&tunnels);
    let mut r = String::new();
    let _ = writeln!(r, "table inet {TABLE} {{");

    // Input: allow VPN ports and in-tunnel services. Policy accept: we only add
    // permissions, we never close anything the administrator relies on.
    let _ = writeln!(
        r,
        "  chain input {{\n    type filter hook input priority filter; policy accept;"
    );
    if !udp_ports.is_empty() {
        let _ = writeln!(r, "    udp dport {} accept", set(&udp_ports));
    }
    if !tcp_ports.is_empty() {
        let _ = writeln!(r, "    tcp dport {} accept", set(&tcp_ports));
    }
    let mut svc_udp = Vec::new();
    let mut svc_tcp = Vec::new();
    if cfg.services.echo_port != 0 {
        svc_udp.push(cfg.services.echo_port);
    }
    if cfg.services.speedtest_port != 0 {
        svc_tcp.push(cfg.services.speedtest_port);
    }
    if !tunnels.is_empty() {
        if !svc_udp.is_empty() {
            let _ = writeln!(
                r,
                "    iifname {tun_set} udp dport {} accept",
                set(&svc_udp)
            );
            let _ = writeln!(
                r,
                "    iifname != {tun_set} udp dport {} drop",
                set(&svc_udp)
            );
        }
        if !svc_tcp.is_empty() {
            let _ = writeln!(
                r,
                "    iifname {tun_set} tcp dport {} accept",
                set(&svc_tcp)
            );
            // In-tunnel services are not reachable from the internet.
            let _ = writeln!(
                r,
                "    iifname != {tun_set} tcp dport {} drop",
                set(&svc_tcp)
            );
        }
    }
    let _ = writeln!(r, "  }}");

    // Forwarding between tunnels and the internet.
    let _ = writeln!(
        r,
        "  chain forward {{\n    type filter hook forward priority filter; policy accept;"
    );
    if !tunnels.is_empty() {
        let _ = writeln!(
            r,
            "    tcp flags syn / syn,rst tcp option maxseg size set rt mtu"
        );
        if cfg.network.isolate_clients {
            let _ = writeln!(r, "    iifname {tun_set} oifname {tun_set} drop");
        }
        if !cfg.network.ipv6_egress {
            // IPv6 from clients must fail fast, never leak or hang.
            let _ = writeln!(
                r,
                "    iifname {tun_set} meta nfproto ipv6 reject with icmpv6 type addr-unreachable"
            );
        }
        let _ = writeln!(r, "    iifname {tun_set} oifname \"{egress}\" accept");
        let _ = writeln!(
            r,
            "    iifname \"{egress}\" oifname {tun_set} ct state established,related accept"
        );
    }
    let _ = writeln!(r, "  }}");

    // NAT.
    let _ = writeln!(
        r,
        "  chain postrouting {{\n    type nat hook postrouting priority srcnat; policy accept;"
    );
    if !v4_nets.is_empty() {
        let _ = writeln!(
            r,
            "    oifname \"{egress}\" ip saddr {} masquerade",
            set(&v4_nets)
        );
    }
    if !v6_nets.is_empty() && cfg.network.ipv6_egress {
        let _ = writeln!(
            r,
            "    oifname \"{egress}\" ip6 saddr {} masquerade",
            set(&v6_nets)
        );
    }
    let _ = writeln!(r, "  }}");
    if cfg.wireguard.enabled && !cfg.wireguard.alt_ports.is_empty() {
        let _ = writeln!(
            r,
            "  chain prerouting {{\n    type nat hook prerouting priority dstnat; policy accept;"
        );
        let _ = writeln!(
            r,
            "    iifname \"{egress}\" udp dport {} redirect to :{}",
            set(&cfg.wireguard.alt_ports),
            cfg.wireguard.listen_port
        );
        let _ = writeln!(r, "  }}");
    }
    let _ = writeln!(r, "}}");
    r
}

fn nft(script: &str, check_only: bool) -> Result<()> {
    let mut args = vec!["-f", "-"];
    if check_only {
        args.insert(0, "-c");
    }
    let mut child = Command::new("nft")
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("running nft (is nftables installed?)")?;
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(script.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("nft: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Replaces the table atomically (one nft transaction).
pub fn apply(cfg: &Config, egress: &str) -> Result<()> {
    let script = format!(
        "table inet {TABLE}\ndelete table inet {TABLE}\n{}",
        ruleset(cfg, egress)
    );
    nft(&script, false)
}

/// Validates the rules without applying them.
pub fn check(cfg: &Config, egress: &str) -> Result<()> {
    nft(
        &format!(
            "table inet {TABLE}\ndelete table inet {TABLE}\n{}",
            ruleset(cfg, egress)
        ),
        true,
    )
}

pub fn remove() -> Result<()> {
    nft(
        &format!("table inet {TABLE}\ndelete table inet {TABLE}\n"),
        false,
    )
}

/// Interface of the default route.
pub fn detect_egress() -> Option<String> {
    for fam in ["-4", "-6"] {
        if let Ok(out) = Command::new("ip")
            .args([fam, "route", "show", "default"])
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            let words: Vec<&str> = text.split_whitespace().collect();
            if let Some(i) = words.iter().position(|w| *w == "dev") {
                if let Some(d) = words.get(i + 1) {
                    return Some(d.to_string());
                }
            }
        }
    }
    None
}

/// Enables forwarding in the running kernel (persisted by the installer via
/// /etc/sysctl.d). Returns warnings for the health report.
pub fn ensure_forwarding(want_v6: bool) -> Vec<String> {
    let mut warn = Vec::new();
    let mut set = |path: &str| {
        if std::fs::read_to_string(path)
            .map(|v| v.trim() != "1")
            .unwrap_or(true)
            && std::fs::write(path, "1").is_err()
        {
            warn.push(format!("could not enable {path}"));
        }
    };
    set("/proc/sys/net/ipv4/ip_forward");
    if want_v6 {
        set("/proc/sys/net/ipv6/conf/all/forwarding");
    }
    warn
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(extra: &str) -> Config {
        let text = format!(
            "server_id = \"t\"\n[control]\nurl = \"http://127.0.0.1:7801\"\ntoken_file = \"/x\"\n[network]\ndns = [\"1.1.1.1\"]\n{extra}"
        );
        let c: Config = toml::from_str(&text).unwrap();
        c.validate().unwrap();
        c
    }

    #[test]
    fn ruleset_contains_expected_rules() {
        let c = cfg("[wireguard]\nipv6 = \"fd42:a37b:91c0:1::/64\"\nalt_ports = [4500]\n[avp]\ntcp_listen = \"[::]:8443\"\n");
        let r = ruleset(&c, "eth0");
        assert!(r.contains("udp dport { 4500, 8443, 51820 } accept"), "{r}");
        assert!(r.contains("tcp dport { 8443 } accept"));
        assert!(r.contains("oifname \"eth0\" ip saddr { 10.66.0.0/16, 10.67.0.0/16 } masquerade"));
        assert!(
            r.contains("reject with icmpv6"),
            "IPv6 rejected without egress"
        );
        assert!(!r.contains("ip6 saddr"), "no NAT66 without IPv6 egress");
        assert!(r.contains("iifname { \"wg0\", \"avp0\" } oifname { \"wg0\", \"avp0\" } drop"));
        assert!(r.contains("redirect to :51820"));
        assert!(r.contains("maxseg size set rt mtu"));
    }

    #[test]
    fn ipv6_egress_enables_nat66() {
        let text = "server_id = \"t\"\n[control]\nurl = \"http://x\"\ntoken_file = \"/x\"\n[network]\ndns = [\"1.1.1.1\"]\nipv6_egress = true\n[wireguard]\nipv6 = \"fd42:a37b:91c0:1::/64\"\n";
        let c: Config = toml::from_str(text).unwrap();
        let r = ruleset(&c, "ens3");
        assert!(r.contains("ip6 saddr { fd42:a37b:91c0:1::/64 } masquerade"));
        assert!(!r.contains("reject with icmpv6"));
    }
}
