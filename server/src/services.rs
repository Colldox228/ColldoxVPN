//! In-tunnel measurement services, bound only to tunnel gateway addresses:
//!
//! * UDP echo — latency and loss probes from clients (`echo_port`);
//! * TCP speed test — throughput between client and server through the tunnel
//!   (`speedtest_port`). Request: 1 byte ('D' download / 'U' upload) + u64
//!   byte count (big-endian). Download: server sends N bytes. Upload: client
//!   sends N bytes, server answers with u64 elapsed microseconds.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::Semaphore;
use tracing::{debug, info, warn};

pub async fn echo(addr: IpAddr, port: u16) {
    let sock = match UdpSocket::bind(SocketAddr::new(addr, port)).await {
        Ok(s) => s,
        Err(e) => {
            warn!(%addr, port, error = %e, "echo service not started");
            return;
        }
    };
    info!(%addr, port, "echo service listening");
    let mut buf = [0u8; 512];
    // Global budget: at most 2000 replies per second.
    let mut window = (Instant::now(), 0u32);
    loop {
        let Ok((n, from)) = sock.recv_from(&mut buf).await else {
            continue;
        };
        if window.0.elapsed() > Duration::from_secs(1) {
            window = (Instant::now(), 0);
        }
        window.1 += 1;
        if n > 256 || window.1 > 2000 {
            continue;
        }
        let _ = sock.send_to(&buf[..n], from).await;
    }
}

pub async fn speedtest(addr: IpAddr, port: u16, max_bytes: u64) {
    let listener = match TcpListener::bind(SocketAddr::new(addr, port)).await {
        Ok(l) => l,
        Err(e) => {
            warn!(%addr, port, error = %e, "speed test service not started");
            return;
        }
    };
    info!(%addr, port, "speed test service listening");
    let slots = Arc::new(Semaphore::new(4));
    loop {
        let Ok((mut s, from)) = listener.accept().await else {
            continue;
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            drop(s);
            continue;
        };
        tokio::spawn(async move {
            let _permit = permit;
            let r = tokio::time::timeout(Duration::from_secs(120), async {
                let mut hdr = [0u8; 9];
                s.read_exact(&mut hdr).await?;
                let n = u64::from_be_bytes(hdr[1..].try_into().unwrap()).min(max_bytes);
                let start = Instant::now();
                match hdr[0] {
                    b'D' => {
                        let chunk = vec![0u8; 64 * 1024];
                        let mut left = n;
                        while left > 0 {
                            let k = left.min(chunk.len() as u64) as usize;
                            s.write_all(&chunk[..k]).await?;
                            left -= k as u64;
                        }
                        s.shutdown().await?;
                    }
                    b'U' => {
                        let mut chunk = vec![0u8; 64 * 1024];
                        let mut left = n;
                        while left > 0 {
                            let k = s.read(&mut chunk[..left.min(65536) as usize]).await?;
                            if k == 0 {
                                break;
                            }
                            left -= k as u64;
                        }
                        s.write_all(&(start.elapsed().as_micros() as u64).to_be_bytes())
                            .await?;
                    }
                    _ => {}
                }
                debug!(%from, bytes = n, ms = start.elapsed().as_millis(), "speed test done");
                Ok::<_, std::io::Error>(())
            })
            .await;
            if let Ok(Err(e)) = r {
                debug!(%from, error = %e, "speed test aborted");
            }
        });
    }
}
