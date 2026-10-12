//! QUIC transport parameters for NQX (NQX_SPEC.md §4.2).

use std::sync::Arc;
use std::time::Duration;

use quinn::congestion::{BbrConfig, CubicConfig, NewRenoConfig};
use quinn::{IdleTimeout, MtuDiscoveryConfig, TransportConfig, VarInt};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Congestion {
    Cubic,
    Bbr,
    NewReno,
}

impl std::str::FromStr for Congestion {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "cubic" => Ok(Congestion::Cubic),
            "bbr" => Ok(Congestion::Bbr),
            "newreno" | "new_reno" => Ok(Congestion::NewReno),
            other => Err(format!(
                "unknown congestion controller '{other}' (cubic|bbr|newreno)"
            )),
        }
    }
}

#[derive(Debug, Clone)]
pub struct QuicParams {
    /// QUIC PING interval; keeps NAT mappings alive and detects dead paths.
    pub keepalive: Duration,
    /// Connection is considered dead after this long without any packet.
    pub idle_timeout: Duration,
    /// Initial UDP payload size. PMTUD probes upwards to `max_udp_payload`.
    pub initial_mtu: u16,
    /// Floor for the QUIC path MTU. QUIC's black-hole detection resets the
    /// path MTU to this value; under congestion it can misread loss of
    /// full-size packets as an MTU black hole. The floor must therefore be big
    /// enough for the tunnel MTU, so a false detection never makes tunnel
    /// packets undeliverable. 1400 → ~1362-byte datagrams → tunnel MTU 1361.
    pub min_mtu: u16,
    pub max_udp_payload: u16,
    pub congestion: Congestion,
    pub datagram_send_buffer: usize,
    pub datagram_recv_buffer: usize,
}

impl Default for QuicParams {
    fn default() -> Self {
        Self {
            keepalive: Duration::from_secs(20),
            idle_timeout: Duration::from_secs(60),
            initial_mtu: 1400,
            min_mtu: 1400,
            max_udp_payload: 1452,
            // BBR, not CUBIC: tunnel datagrams share the QUIC congestion
            // controller, and loss-based CUBIC collapses on random loss
            // (lab, 1 % loss, 20 ms: CUBIC 3 Mbit/s vs BBR 86 Mbit/s;
            // benchmarks/results). quinn marks its BBR experimental.
            congestion: Congestion::Bbr,
            datagram_send_buffer: 2 * 1024 * 1024,
            datagram_recv_buffer: 2 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Client,
    Server,
}

impl QuicParams {
    pub(crate) fn transport_config(&self, side: Side) -> TransportConfig {
        let mut t = TransportConfig::default();
        // Only the client opens exactly one bidirectional (control) stream.
        let bidi = if side == Side::Server { 1u32 } else { 0 };
        t.max_concurrent_bidi_streams(VarInt::from_u32(bidi));
        t.max_concurrent_uni_streams(VarInt::from_u32(0));
        t.max_idle_timeout(Some(
            IdleTimeout::try_from(self.idle_timeout)
                .unwrap_or(IdleTimeout::from(VarInt::from_u32(60_000))),
        ));
        t.keep_alive_interval((!self.keepalive.is_zero()).then_some(self.keepalive));
        t.min_mtu(self.min_mtu.max(1200));
        t.initial_mtu(self.initial_mtu.max(self.min_mtu));
        let mut mtu = MtuDiscoveryConfig::default();
        mtu.upper_bound(self.max_udp_payload.max(self.initial_mtu));
        t.mtu_discovery_config(Some(mtu));
        t.datagram_send_buffer_size(self.datagram_send_buffer);
        t.datagram_receive_buffer_size(Some(self.datagram_recv_buffer));
        match self.congestion {
            Congestion::Cubic => t.congestion_controller_factory(Arc::new(CubicConfig::default())),
            Congestion::Bbr => t.congestion_controller_factory(Arc::new(BbrConfig::default())),
            Congestion::NewReno => {
                t.congestion_controller_factory(Arc::new(NewRenoConfig::default()))
            }
        };
        t
    }
}
