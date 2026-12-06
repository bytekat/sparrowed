//! Linux-only runtime of the agent.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use sparrowed_proto::control::{
    self, Call, Event, EventEnvelope, GuestMessage, HelloReply, Outcome, PortAction, Reply,
    Request, Response, Stats,
};
use sparrowed_proto::{CONTROL_PORT, DOCKER_PORT, PROTOCOL_VERSION};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_vsock::{VsockAddr, VsockListener, VsockStream, VMADDR_CID_ANY};
use tracing::{debug, info, warn};

use crate::docker;
use crate::sysinfo;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DATA_MOUNT: &str = "/mnt/data";

struct Shared {
    /// `Some(docker version)` once dockerd answers `/_ping`.
    docker: watch::Sender<Option<String>>,
    events: broadcast::Sender<Event>,
    /// container id -> its published ports (for resync on reconnect)
    ports: Mutex<BTreeMap<String, Vec<control::PortEvent>>>,
    /// container id -> eth0 splice tasks for loopback-bound ports
    splices: Mutex<BTreeMap<String, Vec<tokio::task::JoinHandle<()>>>>,
}

/// The guest's address on gvproxy's network (DHCP static lease / fallback).
const GUEST_IP: &str = "192.168.127.2";

fn snapshot(shared: &Shared) -> Event {
    let ports: Vec<control::PortEvent> = shared
        .ports
        .lock()
        .map(|p| p.values().flatten().cloned().collect())
        .unwrap_or_default();
    Event::PortSnapshot { ports }
}

pub fn run() -> Result<()> {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    // Panics land in the kernel log, which the host keeps in console.log
    // (the agent's own log is on tmpfs and is lost when the VM stops).
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        kmsg_level(3, &format!("sparrowed-agent: PANIC: {info}"));
        default_hook(info);
    }));
    // Two workers: one blocking syscall can never stall both vsock listeners.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("building tokio runtime")?;
    rt.block_on(async_main())
}

async fn async_main() -> Result<()> {
    let ctl = VsockListener::bind(VsockAddr::new(VMADDR_CID_ANY, CONTROL_PORT))
        .context("binding vsock control port")?;
    let dck = VsockListener::bind(VsockAddr::new(VMADDR_CID_ANY, DOCKER_PORT))
        .context("binding vsock docker port")?;
    info!(
        version = VERSION,
        uptime_ms = uptime_ms(),
        "agent listening on vsock {CONTROL_PORT} and {DOCKER_PORT}"
    );

    let (docker_tx, _) = watch::channel(None);
    let (events, _) = broadcast::channel(1024);
    let shared = Arc::new(Shared {
        docker: docker_tx,
        events,
        ports: Mutex::new(BTreeMap::new()),
        splices: Mutex::new(BTreeMap::new()),
    });

    tokio::spawn(docker_watch(shared.clone()));
    tokio::spawn(docker_bridge(dck));

    loop {
        match ctl.accept().await {
            Ok((stream, addr)) => {
                debug!(?addr, "control connection");
                tokio::spawn(control_conn(stream, shared.clone()));
            }
            Err(e) => {
                warn!(error = %e, "control accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

// ---------------------------------------------------------------- docker bridge

async fn docker_bridge(listener: VsockListener) {
    loop {
        let (mut vs, _) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "docker accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        tokio::spawn(async move {
            let mut us = match UnixStream::connect(docker::DOCKER_SOCK).await {
                Ok(s) => s,
                Err(e) => {
                    warn!(error = %e, "dockerd socket unavailable");
                    let _ = vs
                        .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nConnection: close\r\nContent-Length: 34\r\n\r\nsparrowed: Docker is not ready yet")
                        .await;
                    return;
                }
            };
            if let Err(e) = tokio::io::copy_bidirectional(&mut vs, &mut us).await {
                debug!(error = %e, "docker bridge connection ended");
            }
        });
    }
}

// ---------------------------------------------------------------- control

async fn control_conn(stream: VsockStream, shared: Arc<Shared>) {
    let (rd, mut wr) = tokio::io::split(stream);
    let (out_tx, mut out_rx) = mpsc::channel::<GuestMessage>(64);
    let mut events = shared.events.subscribe();

    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let line = match control::encode(&msg) {
                Ok(l) => l,
                Err(e) => {
                    warn!(error = %e, "dropping a control message that cannot be encoded");
                    continue;
                }
            };
            if wr.write_all(&line).await.is_err() {
                break;
            }
        }
    });

    let ev_tx = out_tx.clone();
    let fwd_shared = shared.clone();
    let forward = tokio::spawn(async move {
        loop {
            let ev = match events.recv().await {
                Ok(ev) => ev,
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    // Incremental events were lost: send the full state so
                    // the host can reconcile.
                    warn!(n, "control events lagged; sending a port snapshot");
                    snapshot(&fwd_shared)
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
            if ev_tx
                .send(GuestMessage::Event(EventEnvelope { event: ev }))
                .await
                .is_err()
            {
                break;
            }
        }
    });

    let mut reader = BufReader::new(rd);
    let mut line = Vec::with_capacity(512);
    loop {
        line.clear();
        let n = match (&mut reader)
            .take(control::MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
            .await
        {
            Ok(n) => n,
            Err(e) => {
                debug!(error = %e, "control read failed");
                break;
            }
        };
        if n == 0 {
            break;
        }
        let req: Request = match control::decode(&line) {
            Ok(r) => r,
            Err(e) => {
                warn!(error = %e, "bad control message; closing");
                break;
            }
        };
        let is_hello = matches!(req.call, Call::Hello { .. });
        let shutdown = matches!(req.call, Call::Shutdown);
        // Each request runs in its own task (responses carry ids), so a slow
        // fstrim or stats call never delays shutdown or set_time.
        let (sh, tx) = (shared.clone(), out_tx.clone());
        tokio::spawn(async move {
            let outcome = match handle(req.call, &sh).await {
                Ok(r) => Outcome::Result(r),
                Err(e) => Outcome::Error(format!("{e:#}")),
            };
            let _ = tx
                .send(GuestMessage::Response(Response {
                    id: req.id,
                    outcome,
                }))
                .await;
            if is_hello {
                resync(&sh, &tx).await;
            }
            if shutdown {
                tokio::spawn(power_off());
            }
        });
    }
    forward.abort();
    drop(out_tx);
    let _ = writer.await;
}

/// After `hello`, replay current state so a reconnecting host catches up.
async fn resync(shared: &Shared, out: &mpsc::Sender<GuestMessage>) {
    let version = shared.docker.borrow().clone();
    if let Some(docker_version) = version {
        let _ = out
            .send(GuestMessage::Event(EventEnvelope {
                event: Event::Ready {
                    docker_version,
                    uptime_ms: uptime_ms(),
                },
            }))
            .await;
    }
    // Authoritative: the host removes forwards for ports not listed here
    // (e.g. containers that died while the control channel was down).
    let _ = out
        .send(GuestMessage::Event(EventEnvelope {
            event: snapshot(shared),
        }))
        .await;
}

async fn handle(call: Call, shared: &Shared) -> Result<Reply> {
    match call {
        Call::Hello {
            host_version,
            protocol,
            unix_nanos,
        } => {
            let (stepped, drift) = set_clock(unix_nanos, 1000)?;
            info!(%host_version, protocol, stepped, drift_ms = drift, "hello from host");
            Ok(Reply::Hello(HelloReply {
                agent_version: VERSION.to_string(),
                protocol: PROTOCOL_VERSION,
                kernel: read_trim("/proc/sys/kernel/osrelease"),
                uptime_ms: uptime_ms(),
                docker_ready: shared.docker.borrow().is_some(),
            }))
        }
        Call::SetTime {
            unix_nanos,
            max_drift_ms,
        } => {
            let (stepped, drift_ms) = set_clock(unix_nanos, max_drift_ms)?;
            if stepped {
                info!(drift_ms, "guest clock stepped");
            }
            Ok(Reply::SetTime { stepped, drift_ms })
        }
        Call::Stats => Ok(Reply::Stats(stats().await)),
        Call::Fstrim => {
            let out = tokio::process::Command::new("fstrim")
                .args(["-v", DATA_MOUNT])
                .output()
                .await
                .context("running fstrim")?;
            let text = String::from_utf8_lossy(&out.stdout);
            if !out.status.success() {
                anyhow::bail!(
                    "fstrim failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Ok(Reply::Fstrim {
                trimmed_bytes: sysinfo::parse_fstrim(&text),
            })
        }
        Call::Shutdown => Ok(Reply::Ack),
    }
}

async fn power_off() {
    tokio::time::sleep(Duration::from_millis(50)).await;
    info!("shutdown requested by host");
    // Give freed blocks back to the Mac (the data disk is a sparse file).
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new("fstrim")
            .arg(DATA_MOUNT)
            .status(),
    )
    .await;
    let _ = tokio::process::Command::new("/sbin/poweroff")
        .status()
        .await;
}

/// Step CLOCK_REALTIME to `unix_nanos` if it is more than `max_drift_ms` off.
fn set_clock(unix_nanos: i64, max_drift_ms: u64) -> Result<(bool, i64)> {
    use nix::sys::time::TimeSpec;
    use nix::time::{clock_gettime, clock_settime, ClockId};
    let now = clock_gettime(ClockId::CLOCK_REALTIME).context("clock_gettime")?;
    let now_ns = now.tv_sec() * 1_000_000_000 + now.tv_nsec();
    let drift_ms = (unix_nanos - now_ns) / 1_000_000;
    if drift_ms.unsigned_abs() <= max_drift_ms {
        return Ok((false, drift_ms));
    }
    let ts = TimeSpec::new(
        unix_nanos.div_euclid(1_000_000_000),
        unix_nanos.rem_euclid(1_000_000_000),
    );
    clock_settime(ClockId::CLOCK_REALTIME, ts).context("clock_settime")?;
    Ok((true, drift_ms))
}

async fn stats() -> Stats {
    let mut s = Stats::default();
    sysinfo::parse_meminfo(&read_trim("/proc/meminfo"), &mut s);
    s.load1 = sysinfo::parse_loadavg(&read_trim("/proc/loadavg"));
    if let Some((busy, total)) = sysinfo::parse_proc_stat_cpu(&read_trim("/proc/stat")) {
        s.cpu_busy_ticks = busy;
        s.cpu_total_ticks = total;
    }
    s.uptime_ms = uptime_ms();
    let vfs = tokio::task::spawn_blocking(|| nix::sys::statvfs::statvfs(DATA_MOUNT)).await;
    if let Ok(Ok(v)) = vfs {
        let frsize = v.fragment_size();
        s.data_disk_total_bytes = v.blocks() * frsize;
        s.data_disk_used_bytes = v.blocks().saturating_sub(v.blocks_free()) * frsize;
    }
    if let Ok((200, body)) = docker_get("/containers/json").await {
        s.running_containers = docker::running_ids(&body)
            .map(|v| v.len() as u32)
            .unwrap_or(0);
    }
    s
}

/// Write a notice-level line to the kernel log (shown on the console when the
/// guest boots without `quiet`, e.g. in the QEMU smoke test).
fn kmsg(msg: &str) {
    kmsg_level(5, msg);
}

fn kmsg_level(level: u8, msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = writeln!(f, "<{level}>{msg}");
    }
}

fn read_trim(path: &str) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn uptime_ms() -> u64 {
    sysinfo::parse_uptime_ms(&read_trim("/proc/uptime"))
}

// ---------------------------------------------------------------- docker watch

async fn docker_get(path: &str) -> Result<(u16, Vec<u8>)> {
    let mut s = UnixStream::connect(docker::DOCKER_SOCK).await?;
    s.write_all(&docker::get_request(path)).await?;
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut raw))
        .await
        .context("docker API timeout")??;
    let (status, body) = docker::split_response(&raw).context("bad HTTP response from dockerd")?;
    Ok((status, body.to_vec()))
}

async fn docker_watch(shared: Arc<Shared>) {
    loop {
        // Fast poll while booting: readiness latency is part of cold start.
        let mut delay = Duration::from_millis(20);
        let version = loop {
            if let Ok((200, _)) = docker_get("/_ping").await {
                if let Ok((200, body)) = docker_get("/version").await {
                    break docker::version_of(&body).unwrap_or_default();
                }
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_millis(250));
        };
        info!(docker = %version, uptime_ms = uptime_ms(), "docker ready");
        kmsg(&format!(
            "sparrowed-agent: docker ready (docker {version}, {} ms after kernel start)",
            uptime_ms()
        ));
        let _ = shared.docker.send(Some(version.clone()));
        let _ = shared.events.send(Event::Ready {
            docker_version: version,
            uptime_ms: uptime_ms(),
        });

        if let Err(e) = follow_events(&shared).await {
            warn!(error = %format!("{e:#}"), "docker event stream ended");
        }
        let _ = shared.docker.send(None);
        let _ = shared.events.send(Event::DockerDown {
            reason: "docker event stream ended".into(),
        });
        let stale: Vec<control::PortEvent> = shared
            .ports
            .lock()
            .map(|mut p| std::mem::take(&mut *p).into_values().flatten().collect())
            .unwrap_or_default();
        // dockerd is gone: drop every loopback splice too (containers get new
        // addresses when they come back).
        if let Ok(mut s) = shared.splices.lock() {
            for t in std::mem::take(&mut *s).into_values().flatten() {
                t.abort();
            }
        }
        for mut p in stale {
            p.action = PortAction::Remove;
            let _ = shared.events.send(Event::Port(p));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Subscribe to container events first, then sync running containers, so no
/// start/die in between is lost.
async fn follow_events(shared: &Shared) -> Result<()> {
    let mut s = UnixStream::connect(docker::DOCKER_SOCK).await?;
    // filters={"type":["container","image"],"event":["start","die","pull"]}
    let path = "/events?filters=%7B%22type%22%3A%5B%22container%22%2C%22image%22%5D%2C%22event%22%3A%5B%22start%22%2C%22die%22%2C%22pull%22%5D%7D";
    s.write_all(&docker::get_request(path)).await?;
    let mut reader = BufReader::new(s);
    let mut header = Vec::new();
    loop {
        let mut l = Vec::new();
        if reader.read_until(b'\n', &mut l).await? == 0 {
            anyhow::bail!("dockerd closed the event stream during headers");
        }
        header.extend_from_slice(&l);
        if l == b"\r\n" {
            break;
        }
    }
    match docker::split_response(&header) {
        Some((200, _)) => {}
        other => anyhow::bail!("unexpected /events response: {:?}", other.map(|o| o.0)),
    }

    if let Ok((200, body)) = docker_get("/containers/json").await {
        for id in docker::running_ids(&body).unwrap_or_default() {
            container_started(shared, &id).await;
        }
    }

    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).await? == 0 {
            return Ok(());
        }
        let Ok(ev) = serde_json::from_slice::<docker::EventMsg>(&line) else {
            continue;
        };
        let Some(id) = ev.actor.map(|a| a.id) else {
            continue;
        };
        match (ev.kind.as_str(), ev.action.as_str()) {
            ("container", "start") => container_started(shared, &id).await,
            ("container", "die") => container_stopped(shared, &id),
            ("image", "pull") => image_pulled(shared, &id).await,
            _ => {}
        }
    }
}

async fn container_started(shared: &Shared, id: &str) {
    let Ok((200, body)) = docker_get(&format!("/containers/{id}/json")).await else {
        return;
    };
    let (ports, splices) = match docker::published_ports_with_splices(&body, GUEST_IP) {
        Ok(p) => p,
        Err(e) => {
            warn!(error = %e, "cannot parse container inspect");
            return;
        }
    };
    if ports.is_empty() {
        return;
    }
    if let Ok(mut map) = shared.ports.lock() {
        if map.contains_key(id) {
            return;
        }
        map.insert(id.to_string(), ports.clone());
    }
    let tasks: Vec<_> = splices.into_iter().map(spawn_splice).collect();
    if !tasks.is_empty() {
        if let Ok(mut s) = shared.splices.lock() {
            if let Some(old) = s.insert(id.to_string(), tasks) {
                for t in old {
                    t.abort();
                }
            }
        }
    }
    for p in ports {
        info!(port = p.port, proto = %p.proto, container = %p.container_name, "port published");
        let _ = shared.events.send(Event::Port(p));
        tokio::task::yield_now().await;
    }
}

/// Forward `GUEST_IP:host_port` to the container for bindings Docker's DNAT
/// only applies to locally (e.g. `-p 127.0.0.1:5432:5432`).
fn spawn_splice(s: docker::Splice) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Retry: a previous splice for this port may still be shutting down.
        let mut tries = 0;
        let listener = loop {
            match tokio::net::TcpListener::bind((GUEST_IP, s.host_port)).await {
                Ok(l) => break l,
                Err(e) if tries < 20 => {
                    tries += 1;
                    if tries == 1 {
                        debug!(port = s.host_port, error = %e, "splice bind failed; retrying");
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Err(e) => {
                    warn!(port = s.host_port, error = %e, "cannot splice loopback-bound port");
                    return;
                }
            }
        };
        info!(port = s.host_port, target = %format!("{}:{}", s.container_ip, s.container_port), "splicing loopback-bound port");
        // Connections live in a JoinSet owned by this task, so aborting the
        // splice (container stopped) also closes its connections.
        let mut conns = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let mut inbound = match accepted {
                        Ok((c, _)) => c,
                        Err(e) => {
                            warn!(port = s.host_port, error = %e, "splice accept failed");
                            tokio::time::sleep(Duration::from_millis(200)).await;
                            continue;
                        }
                    };
                    let target = format!("{}:{}", s.container_ip, s.container_port);
                    conns.spawn(async move {
                        if let Ok(mut out) = tokio::net::TcpStream::connect(&target).await {
                            let _ = tokio::io::copy_bidirectional(&mut inbound, &mut out).await;
                        }
                    });
                }
                Some(_) = conns.join_next(), if !conns.is_empty() => {}
            }
        }
    })
}

async fn image_pulled(shared: &Shared, image: &str) {
    let path = format!("/images/{}/json", docker::encode_segment(image));
    let Ok((200, body)) = docker_get(&path).await else {
        return;
    };
    if let Some(arch) = docker::image_arch(&body) {
        if arch != "arm64" {
            info!(%image, %arch, "pulled a non-arm64 image (runs through Rosetta)");
            let _ = shared.events.send(Event::ForeignImage {
                image: image.to_string(),
                arch,
            });
        }
    }
}

fn container_stopped(shared: &Shared, id: &str) {
    if let Some(tasks) = shared.splices.lock().ok().and_then(|mut s| s.remove(id)) {
        for t in tasks {
            t.abort();
        }
    }
    let removed = shared
        .ports
        .lock()
        .ok()
        .and_then(|mut m| m.remove(id))
        .unwrap_or_default();
    for mut p in removed {
        p.action = PortAction::Remove;
        info!(port = p.port, proto = %p.proto, container = %p.container_name, "port unpublished");
        let _ = shared.events.send(Event::Port(p));
    }
}
