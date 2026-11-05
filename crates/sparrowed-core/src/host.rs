//! Facts about the Mac we run on, used to size the VM.
//!
//! Uses `/usr/sbin/sysctl` rather than FFI so that `unsafe` stays confined to
//! `sparrowed-vm`.

/// Physical memory in bytes and logical CPU count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostInfo {
    pub memory_bytes: u64,
    pub cpus: u32,
}

impl HostInfo {
    /// Query the running host. Falls back to an 8 GB / 8-core M1 (the
    /// reference machine) if sysctl fails, which only happens off macOS.
    pub fn detect() -> Self {
        HostInfo {
            memory_bytes: sysctl_u64("hw.memsize").unwrap_or(8 << 30),
            cpus: sysctl_u64("hw.ncpu")
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(8),
        }
    }
}

fn sysctl_u64(name: &str) -> Option<u64> {
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", name])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_returns_plausible_values() {
        let h = HostInfo::detect();
        assert!(h.cpus >= 1);
        assert!(h.memory_bytes >= 1 << 30);
    }
}
