//! Process limits (libc FFI kept in this crate with the other `unsafe`).

/// Raise the soft open-file limit to `want` (capped at the hard limit).
/// launchd starts agents with a soft limit of 256; every proxied Docker
/// connection holds two descriptors. Returns the new soft limit.
pub fn raise_nofile(want: u64) -> std::io::Result<u64> {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `lim` is a valid, writable rlimit struct.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // macOS rejects RLIM_INFINITY / values above kern.maxfilesperproc for the
    // soft limit; OPEN_MAX (10240) is always accepted.
    let target = want.min(lim.rlim_max).min(10240);
    if lim.rlim_cur >= target {
        return Ok(lim.rlim_cur);
    }
    lim.rlim_cur = target;
    // SAFETY: `lim` is a valid rlimit struct; only the soft limit changes.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    #[test]
    fn raises_soft_limit() {
        let n = super::raise_nofile(4096).unwrap();
        assert!(n >= 256);
    }
}
