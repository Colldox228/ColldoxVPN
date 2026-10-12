//! Packet I/O on a TUN file descriptor handed over by Android's VpnService.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use avp_transport::PacketIo;
use tokio::io::unix::AsyncFd;

/// A TUN device owned by this library (the descriptor is closed on drop).
/// One read returns one IP packet; one write sends one IP packet.
pub struct FdTun {
    fd: AsyncFd<OwnedFd>,
}

impl FdTun {
    /// Takes ownership of `fd`. Must be called inside a Tokio runtime.
    ///
    /// # Safety
    /// `fd` must be an open descriptor that nothing else will close or use.
    pub unsafe fn from_raw(fd: RawFd) -> io::Result<Self> {
        let owned = OwnedFd::from_raw_fd(fd);
        let flags = libc::fcntl(owned.as_raw_fd(), libc::F_GETFL);
        if flags < 0 || libc::fcntl(owned.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            fd: AsyncFd::new(owned)?,
        })
    }
}

fn read_fd(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
    // SAFETY: buf is valid for writes of buf.len() bytes.
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

fn write_fd(fd: RawFd, pkt: &[u8]) -> io::Result<usize> {
    // SAFETY: pkt is valid for reads of pkt.len() bytes.
    let n = unsafe { libc::write(fd, pkt.as_ptr().cast(), pkt.len()) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

impl PacketIo for FdTun {
    async fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut guard = self.fd.readable().await?;
            match guard.try_io(|fd| read_fd(fd.get_ref().as_raw_fd(), buf)) {
                Ok(r) => return r,
                Err(_would_block) => continue,
            }
        }
    }

    async fn send(&self, pkt: &[u8]) -> io::Result<usize> {
        loop {
            let mut guard = self.fd.writable().await?;
            match guard.try_io(|fd| write_fd(fd.get_ref().as_raw_fd(), pkt)) {
                Ok(r) => return r,
                Err(_would_block) => continue,
            }
        }
    }
}
