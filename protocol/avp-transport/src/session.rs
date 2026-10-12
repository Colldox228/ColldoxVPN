//! One client-session type over either binding.

use std::sync::Arc;
use std::time::Duration;

use crate::client::{
    connect, ClientSession, ClientSettings, ClientStats, ConnectError, SessionEnd,
};
use crate::identity::Identity;
use crate::packet_io::PacketIo;
use crate::stream::{connect_stream, StreamClientSession};

/// Which AVP binding to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    Quic,
    Tls,
}

#[derive(Clone)]
pub enum AnySession {
    Quic(Arc<ClientSession>),
    Tls(Arc<StreamClientSession>),
}

/// Connects with the given binding. For QUIC, `socket` may supply a
/// pre-configured UDP socket.
pub async fn connect_any(
    binding: Binding,
    settings: &ClientSettings,
    identity: &Identity,
    socket: Option<std::net::UdpSocket>,
) -> Result<AnySession, ConnectError> {
    match binding {
        Binding::Quic => connect(settings, identity, socket)
            .await
            .map(AnySession::Quic),
        Binding::Tls => connect_stream(settings, identity)
            .await
            .map(AnySession::Tls),
    }
}

impl AnySession {
    pub fn server_hello(&self) -> &avp_proto::ServerHello {
        match self {
            AnySession::Quic(s) => s.server_hello(),
            AnySession::Tls(s) => s.server_hello(),
        }
    }

    pub fn remote_address(&self) -> std::net::SocketAddr {
        match self {
            AnySession::Quic(s) => s.remote_address(),
            AnySession::Tls(s) => s.remote_address(),
        }
    }

    pub async fn run<T: PacketIo>(&self, tun: Arc<T>) -> SessionEnd {
        match self {
            AnySession::Quic(s) => s.run(tun).await,
            AnySession::Tls(s) => s.run(tun).await,
        }
    }

    pub async fn ping(&self, timeout: Duration) -> Option<Duration> {
        match self {
            AnySession::Quic(s) => s.ping(timeout).await,
            AnySession::Tls(s) => s.ping(timeout).await,
        }
    }

    /// Data-plane echo (see [`ClientSession::echo`]).
    pub async fn echo(&self, size: usize, timeout: Duration) -> Option<Duration> {
        match self {
            AnySession::Quic(s) => s.echo(size, timeout).await,
            AnySession::Tls(s) => s.echo(size, timeout).await,
        }
    }

    pub fn stats(&self) -> ClientStats {
        match self {
            AnySession::Quic(s) => s.stats(),
            AnySession::Tls(s) => s.stats(),
        }
    }

    pub async fn close(&self) {
        match self {
            AnySession::Quic(s) => s.close().await,
            AnySession::Tls(s) => s.close().await,
        }
    }

    /// QUIC only: move to a new local socket (network change).
    pub fn rebind(&self, socket: std::net::UdpSocket) -> std::io::Result<bool> {
        match self {
            AnySession::Quic(s) => s.rebind(socket).map(|_| true),
            AnySession::Tls(_) => Ok(false),
        }
    }
}
