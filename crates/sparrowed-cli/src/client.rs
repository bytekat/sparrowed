//! IPC client for `sparrowed-daemon` (HTTP over `~/.sparrowed/run/daemon.sock`).

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use http_body_util::BodyExt;
use hyper::Method;
use sparrowed_core::http;
use sparrowed_core::Paths;
use sparrowed_proto::ipc::ApiResult;

pub struct Client {
    socket: PathBuf,
}

impl Client {
    /// Connect to a running daemon.
    pub async fn connect(paths: &Paths) -> Result<Client> {
        let socket = paths.daemon_socket();
        let c = Client { socket };
        c.ping().await.context(
            "sparrowed-daemon is not running (run `sparrowed start`, or `sparrowed setup` to start it at login)",
        )?;
        Ok(c)
    }

    /// Connect, starting the daemon first if needed (via launchd when the
    /// LaunchAgent is installed, otherwise as a detached background process).
    pub async fn ensure_daemon(paths: &Paths) -> Result<Client> {
        let c = Client {
            socket: paths.daemon_socket(),
        };
        if c.ping().await.is_ok() {
            return Ok(c);
        }
        crate::setup::start_daemon(paths)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if c.ping().await.is_ok() {
                return Ok(c);
            }
            if Instant::now() > deadline {
                bail!(
                    "sparrowed-daemon did not start; see {}",
                    paths.daemon_log().display()
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn ping(&self) -> Result<()> {
        let r = http::request(
            &self.socket,
            Method::GET,
            "/_ping",
            &[],
            None,
            Duration::from_secs(2),
        )
        .await?;
        if !r.status.is_success() {
            bail!("daemon answered {}", r.status);
        }
        Ok(())
    }

    pub async fn get_json<T: serde::de::DeserializeOwned>(&self, uri: &str) -> Result<T> {
        let r = http::request(
            &self.socket,
            Method::GET,
            uri,
            &[],
            None,
            Duration::from_secs(10),
        )
        .await?;
        Ok(r.json()?)
    }

    pub async fn post(
        &self,
        uri: &str,
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<ApiResult> {
        let r = http::request(&self.socket, Method::POST, uri, &[], body, timeout).await?;
        Ok(r.json()?)
    }

    pub async fn patch(&self, uri: &str, body: Vec<u8>) -> Result<ApiResult> {
        let r = http::request(
            &self.socket,
            Method::PATCH,
            uri,
            &[],
            Some(body),
            Duration::from_secs(10),
        )
        .await?;
        Ok(r.json()?)
    }

    pub async fn stream_to_stdout(&self, uri: &str) -> Result<()> {
        let (status, mut body) = http::open(&self.socket, Method::GET, uri, &[], None).await?;
        if !status.is_success() {
            let mut buf = Vec::new();
            while let Some(f) = body.frame().await {
                if let Ok(d) = f?.into_data() {
                    buf.extend_from_slice(&d);
                }
            }
            let r: ApiResult = serde_json::from_slice(&buf)?;
            bail!("{}", r.error.unwrap_or_default());
        }
        let mut out = std::io::stdout();
        while let Some(f) = body.frame().await {
            if let Ok(d) = f?.into_data() {
                out.write_all(&d)?;
                out.flush()?;
            }
        }
        Ok(())
    }
}
