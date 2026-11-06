//! `~/.sparrowed/run/docker.sock`: every client connection becomes one vsock
//! stream to the agent, which splices it to dockerd. The first connection
//! boots the VM when `vm.start = on-demand`.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::io::{AsyncWriteExt, Interest};
use tokio::net::{UnixListener, UnixStream};
use tracing::{debug, warn};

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
    let name = exe.file_name()?.to_string_lossy().into_owned();
    PASSIVE_CLIENTS.contains(&name.as_str()).then_some(name)
}

/// Serve a background monitor only while the engine already runs, without
/// counting it as activity.
async fn handle_passive(engine: Arc<Engine>, mut client: UnixStream, name: &str) -> Result<()> {
    if engine.vm().is_none() {
        let body = serde_json::json!({ "message": "sparrowed: engine is stopped (it starts on the next docker command)" }).to_string();
        let resp = format!(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = client.write_all(resp.as_bytes()).await;
        return Ok(());
    }
    debug!(client = %name, "passive docker client (not counted for idle)");
    let guest = engine.docker_stream().await?;
    splice(client, guest, None).await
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
    use tokio::io::AsyncReadExt;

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
