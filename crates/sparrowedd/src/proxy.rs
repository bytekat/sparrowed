//! `~/.sparrowed/run/docker.sock`: every client connection becomes one vsock
//! stream to the agent, which splices it to dockerd. The first connection
//! boots the VM when `vm.start = on-demand`.

use std::sync::Arc;

use anyhow::Result;
use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};
use tracing::{debug, warn};

use crate::engine::Engine;

pub async fn serve(engine: Arc<Engine>, listener: UnixListener) -> Result<()> {
    loop {
        let (client, _) = listener.accept().await?;
        let engine = engine.clone();
        tokio::spawn(async move {
            let _guard = engine.conn_guard();
            if let Err(e) = handle(engine.clone(), client).await {
                debug!(error = %format!("{e:#}"), "docker proxy connection ended");
            }
        });
    }
}

async fn handle(engine: Arc<Engine>, mut client: UnixStream) -> Result<()> {
    let mut guest = match engine.docker_stream().await {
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
    tokio::io::copy_bidirectional(&mut client, &mut guest).await?;
    Ok(())
}
