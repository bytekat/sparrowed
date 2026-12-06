//! IPC API for the CLI and the menu-bar app: HTTP/1.1 + JSON over
//! `~/.sparrowed/run/daemon.sock` (mode 0600), versioned under `/v1`.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskCx, Poll};
use std::time::Duration;

use anyhow::Result;
use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use sparrowed_core::config::ConfigFile;
use sparrowed_proto::ipc::{ApiResult, ConfigPatch, EngineState, RepairDiskRequest, ResetRequest};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::net::UnixListener;
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::engine::Engine;

/// Response body: either a full buffer or a stream of chunks (log follow).
pub enum ApiBody {
    Full(Option<Bytes>),
    Stream(mpsc::Receiver<Bytes>),
}

impl Body for ApiBody {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut TaskCx<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.get_mut() {
            ApiBody::Full(b) => Poll::Ready(b.take().map(|b| Ok(Frame::data(b)))),
            ApiBody::Stream(rx) => rx.poll_recv(cx).map(|o| o.map(|b| Ok(Frame::data(b)))),
        }
    }
}

fn json<T: Serialize>(status: StatusCode, v: &T) -> Response<ApiBody> {
    let body = serde_json::to_vec(v).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .body(ApiBody::Full(Some(Bytes::from(body))))
        .unwrap_or_else(|_| Response::new(ApiBody::Full(None)))
}

fn ok_msg(msg: impl Into<String>) -> Response<ApiBody> {
    json(StatusCode::OK, &ApiResult::ok_msg(msg))
}

fn err(status: StatusCode, msg: impl Into<String>) -> Response<ApiBody> {
    json(status, &ApiResult::err(msg))
}

pub async fn serve(
    engine: Arc<Engine>,
    listener: UnixListener,
    shutdown: mpsc::Sender<()>,
) -> Result<()> {
    loop {
        let stream = match listener.accept().await {
            Ok((s, _)) => s,
            Err(e) => {
                // e.g. EMFILE under load: back off, never stop serving.
                tracing::warn!(error = %e, "ipc accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let engine = engine.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| {
                let engine = engine.clone();
                let shutdown = shutdown.clone();
                async move { Ok::<_, Infallible>(route(engine, shutdown, req).await) }
            });
            if let Err(e) = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await
            {
                tracing::debug!(error = %e, "ipc connection");
            }
        });
    }
}

fn query<'a>(req: &'a Request<Incoming>, key: &str) -> Option<&'a str> {
    req.uri().query()?.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == key).then_some(v)
    })
}

async fn read_json<T: serde::de::DeserializeOwned>(req: Request<Incoming>) -> Result<T, String> {
    let body = req
        .into_body()
        .collect()
        .await
        .map_err(|e| e.to_string())?
        .to_bytes();
    if body.len() > 64 * 1024 {
        return Err("request body too large".into());
    }
    serde_json::from_slice(&body).map_err(|e| format!("invalid JSON: {e}"))
}

async fn route(
    engine: Arc<Engine>,
    shutdown: mpsc::Sender<()>,
    req: Request<Incoming>,
) -> Response<ApiBody> {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    match (method, path.as_str()) {
        (Method::GET, "/v1/status") => json(StatusCode::OK, &engine.status()),
        (Method::GET, "/_ping") => ok_msg("pong"),
        (Method::POST, "/v1/start") => {
            match detached(&engine, |e| async move { e.start().await }).await {
                Ok(()) => ok_msg(format!(
                    "engine running (cold start {} ms)",
                    engine.status().last_boot_ms.unwrap_or(0)
                )),
                Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
            }
        }
        (Method::POST, "/v1/stop") => {
            match detached(&engine, |e| async move { e.stop().await }).await {
                Ok(()) => ok_msg("engine stopped"),
                Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
            }
        }
        (Method::POST, "/v1/restart") => {
            match detached(&engine, |e| async move { e.restart().await }).await {
                Ok(()) => ok_msg("engine restarted"),
                Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
            }
        }
        (Method::GET, "/v1/config") => {
            let cfg = engine.config();
            let map: serde_json::Map<String, serde_json::Value> = cfg
                .display_lines()
                .into_iter()
                .map(|(k, v)| (k, serde_json::Value::String(v)))
                .collect();
            json(StatusCode::OK, &map)
        }
        (Method::PATCH, "/v1/config") => {
            let patch: ConfigPatch = match read_json(req).await {
                Ok(p) => p,
                Err(e) => return err(StatusCode::BAD_REQUEST, e),
            };
            patch_config(&engine, patch)
        }
        (Method::GET, "/v1/ports") => json(StatusCode::OK, &engine.ports()),
        (Method::GET, "/v1/containers") => {
            match engine.docker_get_quiet("/containers/json?all=1").await {
                Ok(Some(body)) => Response::builder()
                    .header("Content-Type", "application/json")
                    .body(ApiBody::Full(Some(Bytes::from(body))))
                    .unwrap_or_else(|_| Response::new(ApiBody::Full(None))),
                Ok(None) => json(StatusCode::OK, &Vec::<serde_json::Value>::new()),
                Err(e) => err(StatusCode::BAD_GATEWAY, format!("{e:#}")),
            }
        }
        (Method::GET, "/v1/logs") => logs(&engine, &req).await,
        (Method::GET, "/v1/update") => json(StatusCode::OK, &engine.updater.info(&engine.config())),
        (Method::POST, "/v1/update/check") => match engine.updater.check(&engine.config()).await {
            Ok(msg) => ok_msg(msg),
            Err(e) => err(StatusCode::BAD_GATEWAY, format!("{e:#}")),
        },
        (Method::POST, "/v1/update/apply") => match engine.updater.apply(&engine.config()).await {
            Ok(msg) => {
                let msg = if engine.state() == EngineState::Running && msg.contains("guest image") {
                    format!("{msg}; restart the engine to use it (`sparrowed restart`)")
                } else {
                    msg
                };
                ok_msg(msg)
            }
            Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
        },
        (Method::POST, "/v1/update/rollback") => match engine.updater.rollback() {
            Ok(msg) => ok_msg(msg),
            Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
        },
        (Method::POST, "/v1/reset") => {
            let r: ResetRequest = match read_json(req).await {
                Ok(r) => r,
                Err(e) => return err(StatusCode::BAD_REQUEST, e),
            };
            if !r.confirm_wipe_data {
                return err(
                    StatusCode::BAD_REQUEST,
                    "refusing to wipe the data disk without confirm_wipe_data=true",
                );
            }
            if let Err(e) = detached(&engine, |e| async move { e.stop().await }).await {
                return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
            }
            let disk = engine.paths.data_disk();
            match std::fs::remove_file(&disk) {
                Ok(()) => {
                    info!(disk = %disk.display(), "data disk deleted (reset)");
                    ok_msg("engine stopped and Docker data deleted; the next start creates a fresh disk")
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => ok_msg("nothing to reset"),
                Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            }
        }
        (Method::POST, "/v1/repair-disk") => {
            let r: RepairDiskRequest = match read_json(req).await {
                Ok(r) => r,
                Err(e) => return err(StatusCode::BAD_REQUEST, e),
            };
            if !r.confirm {
                return err(
                    StatusCode::BAD_REQUEST,
                    "refusing to repair the data disk without confirm=true",
                );
            }
            // Detached: a client that gives up must not abort a running repair.
            match tokio::spawn({
                let engine = engine.clone();
                async move { engine.repair_disk().await }
            })
            .await
            {
                Ok(Ok(msg)) => ok_msg(msg),
                Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
                Err(e) => err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("repair task failed: {e}"),
                ),
            }
        }
        (Method::POST, "/v1/shutdown") => {
            let _ = shutdown.send(()).await;
            ok_msg("sparrowed-daemon is shutting down")
        }
        _ => err(StatusCode::NOT_FOUND, format!("no such endpoint: {path}")),
    }
}

/// Run a lifecycle operation in its own task: if the client disconnects, the
/// request future is dropped, but a half-done start/stop must still finish.
async fn detached<F, Fut>(engine: &Arc<Engine>, f: F) -> anyhow::Result<()>
where
    F: FnOnce(Arc<Engine>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
{
    match tokio::spawn(f(engine.clone())).await {
        Ok(r) => r,
        Err(e) => Err(anyhow::anyhow!("lifecycle task failed: {e}")),
    }
}

fn patch_config(engine: &Engine, patch: ConfigPatch) -> Response<ApiBody> {
    let path = engine.paths.config_file();
    let mut file = match ConfigFile::load(&path) {
        Ok(f) => f,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let r = match &patch.value {
        None => file.unset(&patch.key),
        Some(v) => file.set(&patch.key, v),
    };
    if let Err(e) = r {
        return err(StatusCode::BAD_REQUEST, e.to_string());
    }
    if let Err(e) = file.resolve(&sparrowed_core::host::HostInfo::detect()) {
        return err(StatusCode::BAD_REQUEST, e.to_string());
    }
    if let Err(e) = file.save(&path) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Err(e) = engine.reload_config() {
        warn!(error = %e, "config reload");
    }
    let needs_restart =
        (patch.key.starts_with("vm.") && patch.key != "vm.idle_stop" && patch.key != "vm.start")
            || patch.key.starts_with("files.")
            || patch.key.starts_with("network.");
    if needs_restart && engine.state() == EngineState::Running {
        ok_msg(format!(
            "{} updated; restart the engine to apply (`sparrowed restart`)",
            patch.key
        ))
    } else {
        ok_msg(format!("{} updated", patch.key))
    }
}

async fn logs(engine: &Engine, req: &Request<Incoming>) -> Response<ApiBody> {
    let file = match query(req, "source").unwrap_or("daemon") {
        "daemon" => engine.paths.daemon_log(),
        "console" => engine.paths.console_log(),
        "gvproxy" => engine.paths.gvproxy_log(),
        other => {
            return err(
                StatusCode::BAD_REQUEST,
                format!("unknown log source {other:?}"),
            )
        }
    };
    let tail: usize = query(req, "tail")
        .and_then(|t| t.parse().ok())
        .unwrap_or(200);
    let follow = query(req, "follow") == Some("true");
    let text = tokio::fs::read(&file).await.unwrap_or_default();
    let mut start = text.len();
    let mut lines = 0;
    while start > 0 {
        if text[start - 1] == b'\n' {
            lines += 1;
            if lines > tail {
                break;
            }
        }
        start -= 1;
    }
    let head = Bytes::copy_from_slice(&text[start..]);
    if !follow {
        return Response::builder()
            .header("Content-Type", "text/plain; charset=utf-8")
            .body(ApiBody::Full(Some(head)))
            .unwrap_or_else(|_| Response::new(ApiBody::Full(None)));
    }
    let (tx, rx) = mpsc::channel::<Bytes>(16);
    let mut pos = text.len() as u64;
    tokio::spawn(async move {
        if tx.send(head).await.is_err() {
            return;
        }
        loop {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let Ok(mut f) = tokio::fs::File::open(&file).await else {
                continue;
            };
            let len = f.metadata().await.map(|m| m.len()).unwrap_or(0);
            if len < pos {
                pos = 0; // rotated
            }
            if len == pos {
                if tx.is_closed() {
                    return;
                }
                continue;
            }
            if f.seek(std::io::SeekFrom::Start(pos)).await.is_err() {
                continue;
            }
            let mut buf = Vec::new();
            if f.read_to_end(&mut buf).await.is_ok() {
                pos += buf.len() as u64;
                if tx.send(Bytes::from(buf)).await.is_err() {
                    return;
                }
            }
        }
    });
    Response::builder()
        .header("Content-Type", "text/plain; charset=utf-8")
        .body(ApiBody::Stream(rx))
        .unwrap_or_else(|_| Response::new(ApiBody::Full(None)))
}
