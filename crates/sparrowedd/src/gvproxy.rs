//! gvproxy (gvisor-tap-vsock) supervision: user-mode networking for the VM.
//!
//! * `-listen-vfkit`: the VM's NIC (one Ethernet frame per datagram)
//! * `-services`: host-only HTTP API (forwarder, DNS) on a 0600 socket; no
//!   `/connect`, so local processes cannot attach extra NICs
//! * `-api-token-file`: gvproxy also serves its forwarder API *inside* the VM
//!   at 192.168.127.1:80; the random token (never given to the guest) keeps
//!   containers from opening ports on the Mac
//! * `-ssh-port -1`: no default 2222 -> guest:22 forward

use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use hyper::Method;
use serde::Serialize;
use sparrowed_core::Paths;
use sparrowed_proto::control::PortProto;
use tokio::process::{Child, Command};
use tracing::{info, warn};

/// gvproxy defaults (no `-config`): guest 192.168.127.2 via a static DHCP
/// lease for this MAC; gateway/DNS .1; the Mac is .254.
pub const GUEST_MAC: &str = "5a:94:ef:e4:0c:ee";
pub const GUEST_IP: &str = "192.168.127.2";
pub const MTU: u32 = 1500;

pub struct Gvproxy {
    child: Child,
    api: PathBuf,
    net: PathBuf,
    local: PathBuf,
}

#[derive(Serialize)]
struct Expose<'a> {
    local: &'a str,
    remote: &'a str,
    protocol: &'a str,
}

#[derive(Serialize)]
struct Unexpose<'a> {
    local: &'a str,
    protocol: &'a str,
}

fn random_token() -> Result<String> {
    let mut buf = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .context("reading /dev/urandom")?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

impl Gvproxy {
    pub async fn spawn(paths: &Paths, bin: &Path) -> Result<Gvproxy> {
        let run = paths.run_dir();
        let api = paths.gvproxy_api_socket();
        let net = paths.gvproxy_vfkit_socket();
        let local = paths.vm_net_socket();
        let pid = run.join("gvproxy.pid");
        let token = run.join("gvproxy.token");
        // gvproxy >= 0.9 refuses to start over stale socket files.
        for p in [&api, &net, &local, &pid] {
            let _ = std::fs::remove_file(p);
        }
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&token)?;
            f.write_all(random_token()?.as_bytes())?;
        }
        let mut cmd = Command::new(bin);
        cmd.arg(format!("-listen-vfkit=unixgram://{}", net.display()))
            .arg(format!("-services=unix://{}", api.display()))
            .arg("-ssh-port=-1")
            .arg(format!("-mtu={MTU}"))
            .arg(format!("-pid-file={}", pid.display()))
            .arg(format!("-log-file={}", paths.gvproxy_log().display()))
            .arg(format!("-api-token-file={}", token.display()))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting {}", bin.display()))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !(net.exists() && api.exists()) {
            if let Some(st) = child.try_wait()? {
                bail!(
                    "gvproxy exited during startup ({st}); see {}",
                    paths.gvproxy_log().display()
                );
            }
            if Instant::now() > deadline {
                let _ = child.kill().await;
                bail!("gvproxy did not create its sockets within 10s");
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        info!(pid = child.id(), "gvproxy started");
        Ok(Gvproxy {
            child,
            api,
            net,
            local,
        })
    }

    /// The connected datagram socket for the VM's network device.
    pub fn vm_socket(&self) -> Result<OwnedFd> {
        sparrowed_vm::net::connect_vfkit(&self.local, &self.net)
            .context("connecting the VM network socket to gvproxy")
    }

    async fn post(&self, uri: &str, body: Vec<u8>) -> Result<()> {
        let r = sparrowed_core::http::request(
            &self.api,
            Method::POST,
            uri,
            &[],
            Some(body),
            Duration::from_secs(5),
        )
        .await?;
        if !r.status.is_success() {
            bail!("{}", r.text().trim());
        }
        Ok(())
    }

    /// Forward `local` (host `ip:port`) to the same port on the guest.
    pub async fn expose(&self, local: &str, port: u16, proto: PortProto) -> Result<()> {
        let remote = format!("{GUEST_IP}:{port}");
        let body = serde_json::to_vec(&Expose {
            local,
            remote: &remote,
            protocol: &proto.to_string(),
        })?;
        self.post("/services/forwarder/expose", body).await
    }

    pub async fn unexpose(&self, local: &str, proto: PortProto) -> Result<()> {
        let body = serde_json::to_vec(&Unexpose {
            local,
            protocol: &proto.to_string(),
        })?;
        self.post("/services/forwarder/unexpose", body).await
    }

    pub async fn stop(mut self) {
        if let Some(pid) = self.child.id() {
            // Graceful first (SIGTERM) so gvproxy removes its sockets; tokio's
            // Child only offers SIGKILL, so use /bin/kill.
            let _ = Command::new("/bin/kill")
                .arg("-TERM")
                .arg(pid.to_string())
                .status()
                .await;
            if tokio::time::timeout(Duration::from_secs(3), self.child.wait())
                .await
                .is_err()
            {
                warn!("gvproxy ignored SIGTERM; killing");
                let _ = self.child.kill().await;
            }
        }
        for p in [&self.api, &self.net, &self.local] {
            let _ = std::fs::remove_file(p);
        }
    }
}
