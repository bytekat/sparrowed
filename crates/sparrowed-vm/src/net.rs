//! Host side of the VM's network card: a connected `SOCK_DGRAM` Unix socket
//! to gvproxy's `-listen-vfkit` endpoint (one raw Ethernet frame per datagram).

use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::path::Path;

const SNDBUF: libc::c_int = 1 << 20;
const RCVBUF: libc::c_int = 4 << 20;

/// Bind `local`, connect to gvproxy's socket at `remote`, size the buffers as
/// VZ and gvproxy recommend (rcvbuf = 4 x sndbuf) and send the "VFKT"
/// handshake so gvproxy learns our address immediately. `local` must stay on
/// disk while the VM runs (gvproxy `sendto`s it for every frame).
pub fn connect_vfkit(local: &Path, remote: &Path) -> std::io::Result<OwnedFd> {
    let _ = std::fs::remove_file(local);
    let sock = UnixDatagram::bind(local)?;
    sock.connect(remote)?;
    for (opt, val) in [(libc::SO_SNDBUF, SNDBUF), (libc::SO_RCVBUF, RCVBUF)] {
        // SAFETY: valid socket descriptor; `val` lives for the call and its
        // size is passed correctly.
        let rc = unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                libc::SOL_SOCKET,
                opt,
                (&val as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    sock.send(b"VFKT")?;
    Ok(OwnedFd::from(sock))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connects_and_sends_handshake() {
        let dir = tempfile::Builder::new()
            .prefix("sp")
            .tempdir_in("/tmp")
            .unwrap();
        let server_path = dir.path().join("g.sock");
        let server = UnixDatagram::bind(&server_path).unwrap();
        let fd = connect_vfkit(&dir.path().join("c.sock"), &server_path).unwrap();
        let mut buf = [0u8; 16];
        let (n, addr) = server.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"VFKT");
        assert!(
            addr.as_pathname().is_some(),
            "client must have a named address"
        );
        // Frames flow back to the named client socket.
        server
            .send_to(b"frame", addr.as_pathname().unwrap())
            .unwrap();
        let client = UnixDatagram::from(fd);
        let n = client.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"frame");
    }
}
