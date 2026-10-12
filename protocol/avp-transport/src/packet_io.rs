//! Abstraction over the local packet interface (TUN device or a test double).

use std::future::Future;
use std::io;

/// Reads and writes whole IP packets.
pub trait PacketIo: Send + Sync + 'static {
    fn recv(&self, buf: &mut [u8]) -> impl Future<Output = io::Result<usize>> + Send;
    fn send(&self, pkt: &[u8]) -> impl Future<Output = io::Result<usize>> + Send;
}

#[cfg(feature = "tun")]
impl PacketIo for tun_rs::AsyncDevice {
    fn recv(&self, buf: &mut [u8]) -> impl Future<Output = io::Result<usize>> + Send {
        tun_rs::AsyncDevice::recv(self, buf)
    }
    fn send(&self, pkt: &[u8]) -> impl Future<Output = io::Result<usize>> + Send {
        tun_rs::AsyncDevice::send(self, pkt)
    }
}

/// In-memory packet interface for tests: `inject` simulates packets coming
/// from the OS, `take` returns packets the tunnel delivered to the OS.
pub mod mem {
    use super::*;
    use tokio::sync::{mpsc, Mutex};

    pub struct MemTun {
        from_os: Mutex<mpsc::Receiver<Vec<u8>>>,
        to_os: mpsc::Sender<Vec<u8>>,
    }

    pub struct MemTunHandle {
        pub inject: mpsc::Sender<Vec<u8>>,
        pub delivered: mpsc::Receiver<Vec<u8>>,
    }

    pub fn pair(capacity: usize) -> (MemTun, MemTunHandle) {
        let (inject, from_os) = mpsc::channel(capacity);
        let (to_os, delivered) = mpsc::channel(capacity);
        (
            MemTun {
                from_os: Mutex::new(from_os),
                to_os,
            },
            MemTunHandle { inject, delivered },
        )
    }

    impl PacketIo for MemTun {
        async fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
            let pkt = self
                .from_os
                .lock()
                .await
                .recv()
                .await
                .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
            let n = pkt.len().min(buf.len());
            buf[..n].copy_from_slice(&pkt[..n]);
            Ok(n)
        }

        async fn send(&self, pkt: &[u8]) -> io::Result<usize> {
            self.to_os
                .send(pkt.to_vec())
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
            Ok(pkt.len())
        }
    }
}
