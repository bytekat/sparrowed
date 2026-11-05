//! The `~/.sparrowed` directory layout.
//!
//! ```text
//! ~/.sparrowed/
//!   config.toml          user settings (every key optional)
//!   bin/                 docker, docker-credential-osxkeychain, gvproxy
//!   run/                 docker.sock, sparrowedd.sock, gvproxy sockets   (0700)
//!   images/<version>/    kernel Image, initramfs, root.erofs (+ manifest copy)
//!   images/current  ->   active slot;  images/previous -> rollback slot
//!   vm/data.img          persistent Docker data disk
//!   logs/                sparrowedd.log, console.log (rotated)
//!   staging/             in-progress update downloads
//! ```
//!
//! `SPARROWED_HOME` overrides the root (used by tests and the e2e suite).

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    /// `$SPARROWED_HOME`, else `$HOME/.sparrowed`.
    pub fn from_env() -> io::Result<Self> {
        if let Some(p) = std::env::var_os("SPARROWED_HOME").filter(|v| !v.is_empty()) {
            return Ok(Self::new(PathBuf::from(p)));
        }
        let home = home_dir()?;
        Ok(Self::new(home.join(".sparrowed")))
    }

    pub fn new(root: impl Into<PathBuf>) -> Self {
        Paths { root: root.into() }
    }

    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }
    pub fn bin_dir(&self) -> PathBuf {
        self.root.join("bin")
    }
    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }
    pub fn docker_socket(&self) -> PathBuf {
        self.run_dir().join("docker.sock")
    }
    pub fn daemon_socket(&self) -> PathBuf {
        self.run_dir().join("sparrowedd.sock")
    }
    pub fn daemon_pid(&self) -> PathBuf {
        self.run_dir().join("sparrowedd.pid")
    }
    pub fn gvproxy_api_socket(&self) -> PathBuf {
        self.run_dir().join("gvproxy-api.sock")
    }
    pub fn gvproxy_vfkit_socket(&self) -> PathBuf {
        self.run_dir().join("gvproxy-net.sock")
    }
    pub fn vm_net_socket(&self) -> PathBuf {
        self.run_dir().join("vm-net.sock")
    }
    pub fn images_dir(&self) -> PathBuf {
        self.root.join("images")
    }
    pub fn image_slot(&self, version: &str) -> PathBuf {
        self.images_dir().join(version)
    }
    pub fn current_image(&self) -> PathBuf {
        self.images_dir().join("current")
    }
    pub fn previous_image(&self) -> PathBuf {
        self.images_dir().join("previous")
    }
    pub fn vm_dir(&self) -> PathBuf {
        self.root.join("vm")
    }
    pub fn data_disk(&self) -> PathBuf {
        self.vm_dir().join("data.img")
    }
    pub fn machine_id(&self) -> PathBuf {
        self.vm_dir().join("machine-id")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn daemon_log(&self) -> PathBuf {
        self.logs_dir().join("sparrowedd.log")
    }
    pub fn console_log(&self) -> PathBuf {
        self.logs_dir().join("console.log")
    }
    pub fn gvproxy_log(&self) -> PathBuf {
        self.logs_dir().join("gvproxy.log")
    }
    pub fn staging_dir(&self) -> PathBuf {
        self.root.join("staging")
    }
    pub fn state_file(&self) -> PathBuf {
        self.root.join("state.json")
    }

    /// Create the layout with safe permissions. `run/` is always forced to
    /// 0700 (it holds the Docker socket, i.e. root in the VM).
    pub fn ensure(&self) -> io::Result<()> {
        for dir in [
            self.root.clone(),
            self.bin_dir(),
            self.images_dir(),
            self.vm_dir(),
            self.logs_dir(),
            self.staging_dir(),
        ] {
            fs::create_dir_all(&dir)?;
        }
        fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))?;
        ensure_private_dir(&self.run_dir())
    }
}

/// Create `dir` (and parents) and force mode 0700 on it.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

/// The user's home directory from `$HOME`.
pub fn home_dir() -> io::Result<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))
}

/// Expand a leading `~` to `$HOME`.
pub fn expand_tilde(p: &str) -> io::Result<PathBuf> {
    if p == "~" {
        return home_dir();
    }
    if let Some(rest) = p.strip_prefix("~/") {
        return Ok(home_dir()?.join(rest));
    }
    Ok(PathBuf::from(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_and_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Paths::new(tmp.path().join("sp"));
        p.ensure().unwrap();
        let mode = |d: &Path| fs::metadata(d).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&p.run_dir()), 0o700);
        assert_eq!(mode(&p.root), 0o700);
        assert!(p.images_dir().is_dir());
        assert_eq!(p.docker_socket(), p.root.join("run/docker.sock"));
        // Re-running tightens loosened permissions.
        fs::set_permissions(p.run_dir(), fs::Permissions::from_mode(0o755)).unwrap();
        p.ensure().unwrap();
        assert_eq!(mode(&p.run_dir()), 0o700);
    }

    #[test]
    fn tilde_expansion() {
        let home = home_dir().unwrap();
        assert_eq!(expand_tilde("~").unwrap(), home);
        assert_eq!(expand_tilde("~/code").unwrap(), home.join("code"));
        assert_eq!(expand_tilde("/opt").unwrap(), PathBuf::from("/opt"));
    }
}
