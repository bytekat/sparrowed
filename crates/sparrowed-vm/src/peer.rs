//! Who is on the other end of a Unix socket (libc FFI, kept in this crate
//! with the other `unsafe`).

use std::os::fd::RawFd;
use std::path::PathBuf;

/// PID and executable path of the process connected to `fd`.
pub fn peer_process(fd: RawFd) -> Option<(i32, PathBuf)> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `pid` is a writable pid_t and `len` holds its size; the socket
    // is only read.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut len,
        )
    };
    if rc != 0 || pid <= 0 {
        return None;
    }
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is writable for the size passed.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return Some((pid, PathBuf::new()));
    }
    buf.truncate(n as usize);
    Some((
        pid,
        PathBuf::from(String::from_utf8_lossy(&buf).into_owned()),
    ))
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn finds_our_own_process() {
        let (a, _b) = UnixStream::pair().unwrap();
        let (pid, exe) = super::peer_process(a.as_raw_fd()).unwrap();
        assert_eq!(pid as u32, std::process::id());
        assert!(exe.is_absolute(), "{}", exe.display());
    }
}
