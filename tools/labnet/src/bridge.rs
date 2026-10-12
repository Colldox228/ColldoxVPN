//! L2 impairment bridge between two interfaces using AF_PACKET sockets —
//! a small, deterministic replacement for `tc netem` (unavailable in some
//! kernels). Protocol-agnostic: WireGuard, QUIC and TCP see the same network.
//!
//! The interfaces must have no IP addresses and offloads disabled (the lab
//! script runs `ethtool -K <if> tso off gso off gro off tx off`) so that every
//! frame is a real, fully checksummed packet.

use std::collections::{BinaryHeap, VecDeque};
use std::ffi::CString;
use std::io;
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Params {
    /// Packet loss probability in percent.
    pub loss_pct: f64,
    /// Mean loss burst length (1 = independent losses; >1 = Gilbert–Elliott bursts).
    pub loss_burst: f64,
    pub delay_ms: f64,
    pub jitter_ms: f64,
    /// Bottleneck rate in Mbit/s (0 = unlimited).
    pub rate_mbit: f64,
    /// Bottleneck queue size; frames beyond it are dropped (tail drop).
    pub queue_kb: usize,
    pub duplicate_pct: f64,
    /// Re-inject a copy of frames this long after the original (replay test).
    pub replay_ms: f64,
    pub replay_pct: f64,
}

#[derive(Default, Serialize)]
pub struct DirStats {
    pub received: AtomicU64,
    pub forwarded: AtomicU64,
    pub dropped_loss: AtomicU64,
    pub dropped_queue: AtomicU64,
    pub duplicated: AtomicU64,
    pub replayed: AtomicU64,
    pub bytes: AtomicU64,
}

struct Raw {
    fd: i32,
    ifindex: i32,
}

impl Raw {
    fn open(ifname: &str) -> io::Result<Raw> {
        let proto = (libc::ETH_P_ALL as u16).to_be() as i32;
        let fd = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_RAW, proto) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let name = CString::new(ifname)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ifname"))?;
        let ifindex = unsafe { libc::if_nametoindex(name.as_ptr()) } as i32;
        if ifindex == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("interface {ifname} not found"),
            ));
        }
        let mut sll: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        sll.sll_family = libc::AF_PACKET as u16;
        sll.sll_protocol = (libc::ETH_P_ALL as u16).to_be();
        sll.sll_ifindex = ifindex;
        let r = unsafe {
            libc::bind(
                fd,
                &sll as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            )
        };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
        let one: i32 = 1;
        // Do not see our own transmissions (would loop frames back).
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_PACKET,
                23, /* PACKET_IGNORE_OUTGOING */
                &one as *const _ as *const libc::c_void,
                4,
            );
            let buf: i32 = 16 * 1024 * 1024;
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVBUFFORCE,
                &buf as *const _ as *const libc::c_void,
                4,
            );
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_SNDBUFFORCE,
                &buf as *const _ as *const libc::c_void,
                4,
            );
        }
        Ok(Raw { fd, ifindex })
    }

    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut sll: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
            let mut len = std::mem::size_of::<libc::sockaddr_ll>() as u32;
            let n = unsafe {
                libc::recvfrom(
                    self.fd,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    0,
                    &mut sll as *mut _ as *mut libc::sockaddr,
                    &mut len,
                )
            };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if sll.sll_pkttype == libc::PACKET_OUTGOING {
                continue;
            }
            return Ok(n as usize);
        }
    }

    fn send(&self, frame: &[u8]) -> io::Result<()> {
        let mut sll: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        sll.sll_family = libc::AF_PACKET as u16;
        sll.sll_ifindex = self.ifindex;
        sll.sll_halen = 6;
        let n = unsafe {
            libc::sendto(
                self.fd,
                frame.as_ptr() as *const libc::c_void,
                frame.len(),
                0,
                &sll as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

struct Queued {
    at: Instant,
    frame: Vec<u8>,
}

struct Replay(Instant, Vec<u8>);
impl PartialEq for Replay {
    fn eq(&self, o: &Self) -> bool {
        self.0 == o.0
    }
}
impl Eq for Replay {}
impl PartialOrd for Replay {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Replay {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        o.0.cmp(&self.0) // min-heap
    }
}

struct Pipe {
    queue: Mutex<(VecDeque<Queued>, usize)>,
    cv: Condvar,
    replays: Mutex<BinaryHeap<Replay>>,
}

/// Runs one direction: frames read from `from` are impaired and sent to `to`.
fn direction(
    from: Arc<Raw>,
    to: Arc<Raw>,
    params: Arc<RwLock<Params>>,
    stats: Arc<DirStats>,
    seed: u64,
) {
    let pipe = Arc::new(Pipe {
        queue: Mutex::new((VecDeque::new(), 0)),
        cv: Condvar::new(),
        replays: Mutex::new(BinaryHeap::new()),
    });

    // Sender: honours delay ordering and the bottleneck rate.
    {
        let pipe = pipe.clone();
        let params = params.clone();
        let stats = stats.clone();
        let to = to.clone();
        std::thread::spawn(move || {
            let mut link_free = Instant::now();
            loop {
                let item = {
                    let mut q = pipe.queue.lock().unwrap();
                    loop {
                        if let Some(f) = q.0.pop_front() {
                            q.1 -= f.frame.len();
                            break f;
                        }
                        q = pipe.cv.wait_timeout(q, Duration::from_millis(5)).unwrap().0;
                        // Release due replays even when idle.
                        drop(q);
                        release_replays(&pipe, &to, &stats);
                        q = pipe.queue.lock().unwrap();
                    }
                };
                let rate = params.read().unwrap().rate_mbit;
                let mut send_at = item.at;
                if rate > 0.0 {
                    send_at = send_at.max(link_free);
                    link_free = send_at
                        + Duration::from_secs_f64(item.frame.len() as f64 * 8.0 / (rate * 1e6));
                }
                let now = Instant::now();
                if send_at > now {
                    std::thread::sleep(send_at - now);
                }
                if to.send(&item.frame).is_ok() {
                    stats.forwarded.fetch_add(1, Ordering::Relaxed);
                    stats
                        .bytes
                        .fetch_add(item.frame.len() as u64, Ordering::Relaxed);
                }
                release_replays(&pipe, &to, &stats);
            }
        });
    }

    // Reader: applies loss / duplication / replay and enqueues with a due time.
    let mut rng = StdRng::seed_from_u64(seed);
    let mut bad_state = false;
    let mut last_due = Instant::now();
    let mut buf = vec![0u8; 65536];
    loop {
        let Ok(n) = from.recv(&mut buf) else { continue };
        stats.received.fetch_add(1, Ordering::Relaxed);
        let p = params.read().unwrap().clone();
        // Gilbert–Elliott: in the bad state every frame is lost; transition
        // probabilities give the requested mean loss and mean burst length.
        let loss = (p.loss_pct / 100.0).clamp(0.0, 1.0);
        let lost = if loss >= 1.0 {
            true
        } else if p.loss_burst <= 1.0 {
            rng.random::<f64>() < loss
        } else {
            let p_bg = 1.0 / p.loss_burst; // leave bad state
            let p_gb = (loss * p_bg / (1.0 - loss)).min(1.0); // enter bad state
            bad_state = if bad_state {
                rng.random::<f64>() >= p_bg
            } else {
                rng.random::<f64>() < p_gb
            };
            bad_state
        };
        if lost {
            stats.dropped_loss.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let jitter = if p.jitter_ms > 0.0 {
            (rng.random::<f64>() * 2.0 - 1.0) * p.jitter_ms
        } else {
            0.0
        };
        let delay = Duration::from_secs_f64(((p.delay_ms + jitter).max(0.0)) / 1000.0);
        // FIFO: never reorder frames.
        let due = (Instant::now() + delay).max(last_due);
        last_due = due;
        let frame = buf[..n].to_vec();
        if p.replay_pct > 0.0 && rng.random::<f64>() * 100.0 < p.replay_pct {
            let at = Instant::now() + Duration::from_secs_f64(p.replay_ms.max(0.0) / 1000.0);
            pipe.replays.lock().unwrap().push(Replay(at, frame.clone()));
        }
        let copies = if p.duplicate_pct > 0.0 && rng.random::<f64>() * 100.0 < p.duplicate_pct {
            2
        } else {
            1
        };
        let mut q = pipe.queue.lock().unwrap();
        for i in 0..copies {
            if q.1 + n > p.queue_kb * 1024 {
                stats.dropped_queue.fetch_add(1, Ordering::Relaxed);
                break;
            }
            if i == 1 {
                stats.duplicated.fetch_add(1, Ordering::Relaxed);
            }
            q.1 += n;
            q.0.push_back(Queued {
                at: due,
                frame: frame.clone(),
            });
        }
        drop(q);
        pipe.cv.notify_one();
    }
}

fn release_replays(pipe: &Pipe, to: &Raw, stats: &DirStats) {
    let now = Instant::now();
    let mut r = pipe.replays.lock().unwrap();
    while r.peek().is_some_and(|x| x.0 <= now) {
        let Replay(_, f) = r.pop().unwrap();
        if to.send(&f).is_ok() {
            stats.replayed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Serialize)]
struct StatsOut<'a> {
    params: Params,
    a_to_b: &'a DirStats,
    b_to_a: &'a DirStats,
}

pub fn run(
    a: &str,
    b: &str,
    params: Params,
    seed: u64,
    control: Option<&str>,
) -> anyhow::Result<()> {
    let ra = Arc::new(Raw::open(a)?);
    let rb = Arc::new(Raw::open(b)?);
    let params = Arc::new(RwLock::new(params));
    let s_ab = Arc::new(DirStats::default());
    let s_ba = Arc::new(DirStats::default());
    {
        let (ra, rb, p, s) = (ra.clone(), rb.clone(), params.clone(), s_ab.clone());
        std::thread::spawn(move || direction(ra, rb, p, s, seed));
    }
    {
        let (ra, rb, p, s) = (ra.clone(), rb.clone(), params.clone(), s_ba.clone());
        std::thread::spawn(move || {
            direction(rb, ra, p, s, seed.wrapping_add(0x9e37_79b9_7f4a_7c15))
        });
    }
    eprintln!("labnet: bridging {a} <-> {b}");
    match control {
        Some(path) => {
            let _ = std::fs::remove_file(path);
            let l = UnixListener::bind(path)?;
            for conn in l.incoming() {
                let Ok(mut c) = conn else { continue };
                use std::io::{BufRead, Write};
                let mut line = String::new();
                let _ = std::io::BufReader::new(&c).read_line(&mut line);
                let mut it = line.split_whitespace();
                let reply = match (it.next(), it.next().and_then(|v| v.parse::<f64>().ok())) {
                    (Some("stats"), _) => serde_json::to_string(&StatsOut { params: params.read().unwrap().clone(), a_to_b: &s_ab, b_to_a: &s_ba })?,
                    (Some(k), Some(v)) => {
                        let mut p = params.write().unwrap();
                        match k {
                            "loss" => p.loss_pct = v,
                            "burst" => p.loss_burst = v,
                            "delay" => p.delay_ms = v,
                            "jitter" => p.jitter_ms = v,
                            "rate" => p.rate_mbit = v,
                            "duplicate" => p.duplicate_pct = v,
                            "replay" => p.replay_pct = v,
                            "replay_ms" => p.replay_ms = v,
                            "queue" => p.queue_kb = v as usize,
                            _ => {}
                        }
                        serde_json::to_string(&*p)?
                    }
                    _ => "{\"error\":\"usage: stats | <loss|burst|delay|jitter|rate|duplicate|replay|replay_ms|queue> <value>\"}".into(),
                };
                let _ = writeln!(c, "{reply}");
            }
        }
        None => loop {
            std::thread::park();
        },
    }
    Ok(())
}
