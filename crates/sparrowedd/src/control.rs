//! Host side of the vsock control channel (JSON lines, see
//! `sparrowed_proto::control`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use sparrowed_proto::control::{self, Call, Event, GuestMessage, Outcome, Reply, Request};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Outcome>>>>;

#[derive(Clone)]
pub struct ControlClient {
    out: mpsc::Sender<Request>,
    pending: Pending,
    next_id: Arc<AtomicU64>,
}

impl ControlClient {
    /// Wrap a connected vsock stream. Returns the client and the stream of
    /// unsolicited events; the event channel closes when the connection does.
    pub fn new(stream: UnixStream) -> (ControlClient, mpsc::Receiver<Event>) {
        let (rd, mut wr) = stream.into_split();
        let (out_tx, mut out_rx) = mpsc::channel::<Request>(32);
        let (ev_tx, ev_rx) = mpsc::channel::<Event>(256);
        let pending: Pending = Arc::default();

        tokio::spawn(async move {
            while let Some(req) = out_rx.recv().await {
                let Ok(line) = control::encode(&req) else {
                    continue;
                };
                if wr.write_all(&line).await.is_err() {
                    break;
                }
            }
        });

        let p = pending.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(rd);
            let mut line = Vec::with_capacity(1024);
            loop {
                line.clear();
                match (&mut reader)
                    .take(control::MAX_LINE as u64 + 1)
                    .read_until(b'\n', &mut line)
                    .await
                {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                match control::decode::<GuestMessage>(&line) {
                    Ok(GuestMessage::Response(r)) => {
                        let tx = p.lock().ok().and_then(|mut m| m.remove(&r.id));
                        if let Some(tx) = tx {
                            let _ = tx.send(r.outcome);
                        }
                    }
                    Ok(GuestMessage::Event(e)) => {
                        if ev_tx.send(e.event).await.is_err() {
                            debug!("control event receiver dropped");
                        }
                    }
                    Err(e) => {
                        let shown: String = String::from_utf8_lossy(&line)
                            .chars()
                            .take(160)
                            .map(|c| if c.is_control() { '.' } else { c })
                            .collect();
                        warn!(error = %e, bytes = line.len(), line = %shown, "bad message from agent; closing control channel");
                        break;
                    }
                }
            }
            // Fail all outstanding calls.
            if let Ok(mut m) = p.lock() {
                m.clear();
            }
        });

        (
            ControlClient {
                out: out_tx,
                pending,
                next_id: Arc::new(AtomicU64::new(1)),
            },
            ev_rx,
        )
    }

    pub async fn call(&self, call: Call, timeout: Duration) -> Result<Reply> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| anyhow!("control state poisoned"))?
            .insert(id, tx);
        self.out
            .send(Request { id, call })
            .await
            .map_err(|_| anyhow!("control channel closed"))?;
        let outcome = tokio::time::timeout(timeout, rx)
            .await
            .context("agent did not answer in time")?
            .map_err(|_| anyhow!("control channel closed"))?;
        match outcome {
            Outcome::Result(r) => Ok(r),
            Outcome::Error(e) => bail!("agent: {e}"),
        }
    }
}

/// Current host time in Unix nanoseconds.
pub fn now_unix_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparrowed_proto::control::{EventEnvelope, Response};

    #[tokio::test]
    async fn request_response_and_events() {
        let (a, b) = UnixStream::pair().unwrap();
        let (client, mut events) = ControlClient::new(a);
        // Fake agent.
        tokio::spawn(async move {
            let (rd, mut wr) = b.into_split();
            let mut lines = BufReader::new(rd).lines();
            let ev = GuestMessage::Event(EventEnvelope {
                event: Event::Ready {
                    docker_version: "29".into(),
                    uptime_ms: 5,
                },
            });
            wr.write_all(&control::encode(&ev).unwrap()).await.unwrap();
            while let Ok(Some(l)) = lines.next_line().await {
                let req: Request = control::decode(l.as_bytes()).unwrap();
                let outcome = match req.call {
                    Call::Stats => Outcome::Error("boom".into()),
                    _ => Outcome::Result(Reply::Ack),
                };
                let resp = GuestMessage::Response(Response {
                    id: req.id,
                    outcome,
                });
                wr.write_all(&control::encode(&resp).unwrap())
                    .await
                    .unwrap();
            }
        });
        assert!(matches!(events.recv().await, Some(Event::Ready { .. })));
        let r = client
            .call(Call::Shutdown, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(r, Reply::Ack);
        let e = client
            .call(Call::Stats, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("boom"));
    }
}
