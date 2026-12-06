//! `~/.sparrowed/run/docker.sock`: every client connection becomes one vsock
//! stream to the agent, which splices it to dockerd. The first connection
//! boots the VM when `vm.start = on-demand`.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use sparrowed_core::config::StartMode;
use tokio::io::{AsyncWriteExt, Interest};
use tokio::net::{UnixListener, UnixStream};
use tracing::{debug, info, warn};

use crate::engine::Engine;

pub async fn serve(engine: Arc<Engine>, listener: UnixListener) -> Result<()> {
    loop {
        let client = match listener.accept().await {
            Ok((c, _)) => c,
            Err(e) => {
                // e.g. EMFILE under load: back off, never stop serving.
                warn!(error = %e, "docker proxy accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let engine = engine.clone();
        tokio::spawn(async move {
            if let Some(name) = passive_client(&client) {
                // Background monitors (e.g. Docker Desktop's build view, which
                // watches every Docker context) must neither boot the VM nor
                // keep it from idle-stopping.
                if let Err(e) = handle_passive(engine, client, &name).await {
                    debug!(error = %format!("{e:#}"), "passive docker client ended");
                }
                return;
            }
            let guard = engine.conn_guard();
            let activity = Activity {
                clock: guard.activity.clone(),
                engine: engine.clone(),
            };
            if let Err(e) = handle(engine.clone(), client, activity).await {
                debug!(error = %format!("{e:#}"), "docker proxy connection ended");
            }
        });
    }
}

/// Executables that poll every Docker context in the background.
const PASSIVE_CLIENTS: &[&str] = &["com.docker.build", "com.docker.backend", "Docker Desktop"];

/// The client's executable name, if it is a known background monitor.
fn passive_client(client: &UnixStream) -> Option<String> {
    use std::os::fd::AsRawFd;
    let (_, exe) = sparrowed_vm::peer::peer_process(client.as_raw_fd())?;
    is_passive(&exe).then(|| exe.file_name().map(|n| n.to_string_lossy().into_owned()))?
}

/// Whether an executable path is one of the known background monitors.
/// Matches the file name exactly; a user's own `docker` never matches.
fn is_passive(exe: &std::path::Path) -> bool {
    exe.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| PASSIVE_CLIENTS.contains(&n))
}

/// Serve a background monitor only while the engine already runs, without
/// counting it as activity. This path never boots the VM: it reads the VM
/// state once (`docker_stream_if_running`) and never calls `ensure_running`.
async fn handle_passive(engine: Arc<Engine>, mut client: UnixStream, name: &str) -> Result<()> {
    let reason = match engine.docker_stream_if_running().await {
        Ok(Some(guest)) => {
            debug!(client = %name, "passive docker client (not counted for idle)");
            return splice(client, guest, None).await;
        }
        Ok(None) => "stopped",
        // The VM stopped between the state read and the connect.
        Err(_) => "stopping",
    };
    note_turned_away(name, reason);
    let resp = passive_unavailable(engine.config().vm.start);
    let _ = client.write_all(resp.as_bytes()).await;
    Ok(())
}

/// Log the first refusal per process lifetime at info (so it shows up in
/// daemon.log), later ones at debug: Docker Desktop polls every few seconds.
fn note_turned_away(name: &str, reason: &str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        info!(client = %name, engine = reason, "background Docker monitor turned away; it never starts the VM (further ones are logged at debug)");
    } else {
        debug!(client = %name, engine = reason, "background Docker monitor turned away");
    }
}

/// The 503 a passive client gets while the engine is not running.
fn passive_unavailable(mode: StartMode) -> String {
    let hint = match mode {
        StartMode::OnDemand => "it starts on the next docker command",
        StartMode::Manual => "vm.start = manual; start it with `sparrowed start`",
    };
    let body = serde_json::json!({ "message": format!("sparrowed: engine is stopped ({hint})") })
        .to_string();
    format!(
        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

/// Records "bytes moved" on a connection for idle accounting.
#[derive(Clone)]
pub struct Activity {
    clock: Arc<std::sync::atomic::AtomicU64>,
    engine: Arc<Engine>,
}

impl Activity {
    fn bump(&self) {
        self.clock
            .store(self.engine.now_ms(), std::sync::atomic::Ordering::Relaxed);
    }
}

/// Copy until EOF, bumping the activity clock on every chunk.
async fn copy_counting<R, W>(r: &mut R, w: &mut W, act: Option<&Activity>) -> std::io::Result<u64>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            return Ok(total);
        }
        if let Some(a) = act {
            a.bump();
        }
        w.write_all(&buf[..n]).await?;
        total += n as u64;
    }
}

async fn handle(engine: Arc<Engine>, mut client: UnixStream, activity: Activity) -> Result<()> {
    let guest = match engine.docker_stream().await {
        Ok(s) => s,
        Err(e) => {
            let msg = format!("sparrowed: {e:#}");
            warn!(error = %msg, "cannot reach Docker in the VM");
            // Answer like dockerd would so `docker` prints the reason.
            let body = serde_json::json!({ "message": msg }).to_string();
            let resp = format!(
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = client.write_all(resp.as_bytes()).await;
            return Ok(());
        }
    };
    splice(client, guest, Some(activity)).await
}

/// Copy both ways. A client half-close (EOF, e.g. stdin closed for
/// `docker run -i`) is forwarded and the response keeps streaming; but once
/// the client has hung up entirely, the guest side is torn down too.
/// Otherwise hijacked streams (BuildKit sessions, attach) whose dockerd side
/// never closes would hold the connection open forever and keep the VM from
/// idle-stopping.
async fn splice(client: UnixStream, guest: UnixStream, act: Option<Activity>) -> Result<()> {
    // A second descriptor for the same client socket, only to watch for the
    // client hanging up while the copy tasks own the stream.
    let watch = {
        use std::os::fd::AsFd;
        let fd = client.as_fd().try_clone_to_owned()?;
        let std = std::os::unix::net::UnixStream::from(fd);
        std.set_nonblocking(true)?;
        UnixStream::from_std(std)?
    };
    let (mut cr, mut cw) = client.into_split();
    let (mut gr, mut gw) = guest.into_split();
    let (c2g_done_tx, c2g_done_rx) = tokio::sync::oneshot::channel::<()>();

    let act2 = act.clone();
    let c2g = async move {
        let r = copy_counting(&mut cr, &mut gw, act2.as_ref()).await;
        let _ = gw.shutdown().await;
        let _ = c2g_done_tx.send(());
        r
    };
    let g2c = async {
        let r = copy_counting(&mut gr, &mut cw, act.as_ref()).await;
        let _ = cw.shutdown().await;
        r
    };
    let hangup = async {
        if c2g_done_rx.await.is_err() {
            return;
        }
        // The client sent EOF. Wait until it also stops reading (full close).
        loop {
            match watch.ready(Interest::WRITABLE).await {
                Ok(r) if r.is_write_closed() => return,
                Ok(_) => tokio::time::sleep(Duration::from_millis(500)).await,
                Err(_) => return,
            }
        }
    };
    tokio::select! {
        (a, b) = async { tokio::join!(c2g, g2c) } => {
            a?;
            b?;
        }
        _ = hangup => debug!("docker client hung up; closing the guest stream"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparrowed_core::config::ConfigFile;
    use sparrowed_core::host::HostInfo;
    use sparrowed_core::Paths;
    use sparrowed_proto::ipc::EngineState;
    use std::path::Path;
    use tokio::io::AsyncReadExt;

    fn engine(config_toml: &str) -> (Arc<Engine>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let host = HostInfo {
            memory_bytes: 8 << 30,
            cpus: 8,
        };
        let cfg = ConfigFile::parse(config_toml, Path::new("config.toml"))
            .unwrap()
            .resolve(&host)
            .unwrap();
        (Engine::new(Paths::new(dir.path()), host, cfg), dir)
    }

    #[test]
    fn passive_clients_match_by_exact_file_name() {
        assert!(is_passive(Path::new(
            "/Applications/Docker.app/Contents/MacOS/com.docker.build"
        )));
        assert!(is_passive(Path::new("/x/com.docker.backend")));
        assert!(is_passive(Path::new(
            "/Applications/Docker.app/Contents/MacOS/Docker Desktop"
        )));
        assert!(!is_passive(Path::new("/usr/local/bin/docker")));
        assert!(!is_passive(Path::new("/x/com.docker.build-helper")));
        assert!(!is_passive(Path::new("/x/my com.docker.build")));
    }

    #[tokio::test]
    async fn passive_client_never_boots_a_stopped_engine() {
        let (engine, _dir) = engine("");
        let (client, peer) = UnixStream::pair().unwrap();
        handle_passive(engine.clone(), peer, "com.docker.build")
            .await
            .unwrap();
        let mut out = String::new();
        let mut client = client;
        client.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 503 "), "{out}");
        assert!(
            out.contains("it starts on the next docker command"),
            "{out}"
        );
        // Nothing tried to start the VM, and the check was not activity.
        assert_eq!(engine.state(), EngineState::Stopped);
        assert!(engine.vm().is_none());
        assert_eq!(engine.api_connections(), 0);
    }

    #[tokio::test]
    async fn passive_503_names_manual_mode() {
        let (engine, _dir) = engine("[vm]\nstart = \"manual\"\n");
        let (mut client, peer) = UnixStream::pair().unwrap();
        handle_passive(engine, peer, "com.docker.build")
            .await
            .unwrap();
        let mut out = String::new();
        client.read_to_string(&mut out).await.unwrap();
        assert!(out.contains("sparrowed start"), "{out}");
        let body = out.split("\r\n\r\n").nth(1).unwrap();
        let len: usize = out
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(body.len(), len);
    }

    #[tokio::test]
    async fn stream_if_running_is_none_without_a_vm() {
        let (engine, _dir) = engine("");
        assert!(engine.docker_stream_if_running().await.unwrap().is_none());
        assert_eq!(engine.state(), EngineState::Stopped);
    }

    #[tokio::test]
    async fn half_close_still_streams_the_response() {
        let (client, client_peer) = UnixStream::pair().unwrap();
        let (guest, mut guest_peer) = UnixStream::pair().unwrap();
        let task = tokio::spawn(splice(client_peer, guest, None));
        let (mut c_rd, mut c_wr) = client.into_split();
        c_wr.write_all(b"request").await.unwrap();
        c_wr.shutdown().await.unwrap(); // half-close, like `docker run -i </dev/null`
        let mut buf = [0u8; 7];
        guest_peer.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"request");
        tokio::time::sleep(Duration::from_millis(1200)).await;
        guest_peer.write_all(b"late output").await.unwrap();
        drop(guest_peer);
        let mut out = Vec::new();
        c_rd.read_to_end(&mut out).await.unwrap();
        assert_eq!(out, b"late output");
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn full_client_hangup_closes_the_guest_side() {
        let (client, client_peer) = UnixStream::pair().unwrap();
        let (guest, mut guest_peer) = UnixStream::pair().unwrap();
        let task = tokio::spawn(splice(client_peer, guest, None));
        drop(client); // the docker CLI exited
                      // The guest never closes its side (hijacked stream) ...
        let done = tokio::time::timeout(Duration::from_secs(5), task).await;
        assert!(done.is_ok(), "splice must end when the client is gone");
        // ... and sees EOF from us.
        let mut buf = Vec::new();
        let n = guest_peer.read_to_end(&mut buf).await.unwrap();
        assert_eq!(n, 0);
    }
}
