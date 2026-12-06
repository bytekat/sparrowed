//! The engine: VM lifecycle (stopped -> starting -> running -> stopping),
//! gvproxy, the control channel, published ports, clock sync and idle stop.

use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use sparrowed_core::config::{ConfigFile, StartMode};
use sparrowed_core::host::HostInfo;
use sparrowed_core::{Config, Paths};
use sparrowed_proto::control::{Call, Event, PortAction, PortEvent, Reply, Stats};
use sparrowed_proto::ipc::{EngineState, ForwardedPort, Status};
use sparrowed_proto::{CONTROL_PORT, DOCKER_PORT, PROTOCOL_VERSION};
use sparrowed_vm::{NetworkSpec, Vm, VmEvent, VmSpec};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};

use crate::control::{now_unix_nanos, ControlClient};
use crate::gvproxy::{self, Gvproxy};
use crate::images;

const BOOT_TIMEOUT: Duration = Duration::from_secs(30);
/// A repair boot runs `e2fsck -fy` over the whole data disk first.
const REPAIR_BOOT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// fstrim (≤10 s) + dockerd stopping containers (TERM/20/KILL/5) + margin.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(45);

/// A boot failure caused by the guest image itself (as opposed to the host:
/// gvproxy, disk space, VM configuration). Only these roll a freshly applied
/// guest image back.
#[derive(Debug)]
pub struct ImageFault(pub String);

impl std::fmt::Display for ImageFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ImageFault {}

fn image_fault(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow::Error::new(ImageFault(e.to_string()))
}
const CLOCK_TICK: Duration = Duration::from_secs(5);
const CLOCK_RESYNC: Duration = Duration::from_secs(60);
const TRIM_INTERVAL: Duration = Duration::from_secs(3600);

/// The Mac slept if the wall clock advanced noticeably more than the
/// monotonic clock (`Instant` stops while the Mac sleeps).
pub fn woke_from_sleep(mono: Duration, wall: Duration) -> bool {
    wall > mono + Duration::from_secs(2)
}

/// Everything that exists only while the VM runs.
struct Running {
    vm: Arc<Vm>,
    control: Arc<StdMutex<ControlClient>>,
    gvproxy: Arc<Mutex<Option<Gvproxy>>>,
    stopped: watch::Receiver<bool>,
    tasks: Vec<JoinHandle<()>>,
}

#[derive(Default)]
struct Info {
    last_boot_ms: Option<u64>,
    docker_version: Option<String>,
    guest_version: Option<String>,
    started_at: Option<Instant>,
    last_error: Option<String>,
    stats: Option<Stats>,
    ports: Vec<ForwardedPort>,
    last_rollback: Option<String>,
    foreign_images: Vec<String>,
}

pub struct Engine {
    pub paths: Paths,
    host: HostInfo,
    config: RwLock<Config>,
    lifecycle: Mutex<Option<Running>>,
    vm_fast: StdMutex<Option<Arc<Vm>>>,
    state: watch::Sender<EngineState>,
    info: StdMutex<Info>,
    api_conns: AtomicU32,
    last_activity: StdMutex<Instant>,
    /// Activity clocks of open proxy connections (see `ConnGuard`).
    conns: StdMutex<Vec<std::sync::Weak<std::sync::atomic::AtomicU64>>>,
    epoch: Instant,
    /// Pre-start hook for guest updates (A/B slot switch, rollback).
    pub updater: crate::update::Updater,
    /// The next boot runs a full `e2fsck -fy` on the data disk (repair-disk).
    repair_boot: std::sync::atomic::AtomicBool,
}

/// One proxied Docker API connection. `activity` holds the last time (ms
/// since daemon start) bytes moved in either direction.
pub struct ConnGuard {
    engine: Arc<Engine>,
    pub activity: Arc<std::sync::atomic::AtomicU64>,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.engine.api_conns.fetch_sub(1, Ordering::Relaxed);
        self.engine.touch();
    }
}

impl Engine {
    pub fn new(paths: Paths, host: HostInfo, config: Config) -> Arc<Engine> {
        let (state, _) = watch::channel(EngineState::Stopped);
        let updater = crate::update::Updater::new(paths.clone());
        Arc::new(Engine {
            paths,
            host,
            config: RwLock::new(config),
            lifecycle: Mutex::new(None),
            repair_boot: std::sync::atomic::AtomicBool::new(false),
            vm_fast: StdMutex::new(None),
            state,
            info: StdMutex::new(Info::default()),
            api_conns: AtomicU32::new(0),
            last_activity: StdMutex::new(Instant::now()),
            conns: StdMutex::new(Vec::new()),
            epoch: Instant::now(),
            updater,
        })
    }

    pub fn config(&self) -> Config {
        self.config
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|p| p.into_inner().clone())
    }

    /// Re-read `config.toml` (after `PATCH /v1/config`).
    pub fn reload_config(&self) -> Result<Config> {
        let file = ConfigFile::load(&self.paths.config_file())?;
        let cfg = file.resolve(&self.host)?;
        if let Ok(mut c) = self.config.write() {
            *c = cfg.clone();
        }
        Ok(cfg)
    }

    pub fn state(&self) -> EngineState {
        *self.state.borrow()
    }

    fn set_state(&self, s: EngineState) {
        info!(state = %s, "engine state");
        self.state.send_replace(s);
    }

    fn with_info<R>(&self, f: impl FnOnce(&mut Info) -> R) -> R {
        let mut g = self.info.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut g)
    }

    pub fn touch(&self) {
        if let Ok(mut t) = self.last_activity.lock() {
            *t = Instant::now();
        }
    }

    pub fn idle_for(&self) -> Duration {
        let mut last = self
            .last_activity
            .lock()
            .map(|t| *t)
            .unwrap_or_else(|_| Instant::now());
        if let Some(io) = self.last_connection_io() {
            last = last.max(io);
        }
        last.elapsed()
    }

    pub fn conn_guard(self: &Arc<Self>) -> ConnGuard {
        self.api_conns.fetch_add(1, Ordering::Relaxed);
        self.touch();
        let activity = Arc::new(std::sync::atomic::AtomicU64::new(self.now_ms()));
        if let Ok(mut c) = self.conns.lock() {
            c.retain(|w| w.strong_count() > 0);
            c.push(Arc::downgrade(&activity));
        }
        ConnGuard {
            engine: self.clone(),
            activity,
        }
    }

    /// Milliseconds since the daemon started (the connections' clock).
    pub fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// Open connections that moved data within `window`. A connection that
    /// stays open but silent (a finished client's BuildKit session, a quiet
    /// `docker events`) does not keep the VM from idle-stopping.
    pub fn active_connections(&self, window: Duration) -> u32 {
        let now = self.now_ms();
        let win = window.as_millis() as u64;
        self.conns
            .lock()
            .map(|c| {
                c.iter()
                    .filter_map(|w| w.upgrade())
                    .filter(|a| now.saturating_sub(a.load(Ordering::Relaxed)) < win)
                    .count() as u32
            })
            .unwrap_or(0)
    }

    /// Latest data movement on any open connection, as an `Instant`.
    fn last_connection_io(&self) -> Option<Instant> {
        let newest = self
            .conns
            .lock()
            .ok()?
            .iter()
            .filter_map(|w| w.upgrade())
            .map(|a| a.load(Ordering::Relaxed))
            .max()?;
        Some(self.epoch + Duration::from_millis(newest))
    }

    pub fn api_connections(&self) -> u32 {
        self.api_conns.load(Ordering::Relaxed)
    }

    pub fn status(&self) -> Status {
        let cfg = self.config();
        let state = self.state();
        let update = Some(self.updater.info(&cfg));
        self.with_info(|i| Status {
            state,
            daemon_version: sparrowed_core::VERSION.to_string(),
            guest_version: i
                .guest_version
                .clone()
                .or_else(|| images::current(&self.paths).ok().map(|g| g.version)),
            docker_version: i.docker_version.clone(),
            cpus: cfg.vm.cpus,
            memory_mib: cfg.vm.memory_bytes >> 20,
            last_boot_ms: i.last_boot_ms,
            uptime_secs: i.started_at.map(|t| t.elapsed().as_secs()),
            docker_socket: self.paths.docker_socket().display().to_string(),
            last_error: i.last_error.clone(),
            ports: i.ports.clone(),
            update: update.map(|mut u| {
                u.last_rollback = i.last_rollback.clone().or(u.last_rollback);
                u
            }),
            stats: i.stats.clone(),
            api_connections: self.api_connections(),
            foreign_images: i.foreign_images.clone(),
        })
    }

    pub fn ports(&self) -> Vec<ForwardedPort> {
        self.with_info(|i| i.ports.clone())
    }

    /// The running VM, if any (lock-free path for the Docker proxy).
    pub fn vm(&self) -> Option<Arc<Vm>> {
        self.vm_fast.lock().ok().and_then(|v| v.clone())
    }

    /// Return the running VM, booting it first if `vm.start = on-demand`.
    pub async fn ensure_running(self: &Arc<Self>) -> Result<Arc<Vm>> {
        if let Some(vm) = self.vm() {
            return Ok(vm);
        }
        if self.config().vm.start == StartMode::Manual {
            bail!("the sparrowed engine is stopped (vm.start = manual); run `sparrowed start`");
        }
        self.start().await?;
        self.vm()
            .ok_or_else(|| anyhow!("engine stopped while starting"))
    }

    /// GET a Docker API path for the menu-bar app without counting as user
    /// activity (so polling never keeps the VM from idle-stopping) and
    /// without booting a stopped VM. Returns `None` when the engine is off.
    pub async fn docker_get_quiet(&self, path: &str) -> Result<Option<Vec<u8>>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let Some(vm) = self.vm() else {
            return Ok(None);
        };
        let fd =
            tokio::task::spawn_blocking(move || vm.connect(DOCKER_PORT, Duration::from_secs(3)))
                .await??;
        let mut s = fd_to_stream(fd)?;
        let req =
            format!("GET {path} HTTP/1.0\r\nHost: docker\r\nUser-Agent: sparrowed-daemon\r\n\r\n");
        s.write_all(req.as_bytes()).await?;
        let mut raw = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut raw))
            .await
            .context("docker API timeout")??;
        let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            bail!("bad response from dockerd");
        };
        Ok(Some(raw[end + 4..].to_vec()))
    }

    /// A Docker API stream into the guest, but only if the VM is already
    /// running: the VM state is read once and the VM is never booted. Used for
    /// passive clients (background monitors). If the VM stops between the
    /// read and the connect, the connect fails; it still never boots.
    pub async fn docker_stream_if_running(&self) -> Result<Option<UnixStream>> {
        let Some(vm) = self.vm() else {
            return Ok(None);
        };
        let fd =
            tokio::task::spawn_blocking(move || vm.connect(DOCKER_PORT, Duration::from_secs(5)))
                .await??;
        Ok(Some(fd_to_stream(fd)?))
    }

    /// Open a new Docker API stream into the guest.
    pub async fn docker_stream(self: &Arc<Self>) -> Result<UnixStream> {
        let vm = self.ensure_running().await?;
        let fd =
            tokio::task::spawn_blocking(move || vm.connect(DOCKER_PORT, Duration::from_secs(5)))
                .await??;
        fd_to_stream(fd)
    }

    pub async fn start(self: &Arc<Self>) -> Result<()> {
        let mut guard = self.lifecycle.lock().await;
        self.start_locked(&mut guard).await
    }

    /// `start` with the lifecycle lock already held.
    async fn start_locked(self: &Arc<Self>, guard: &mut Option<Running>) -> Result<()> {
        if guard.is_some() {
            return Ok(());
        }
        self.set_state(EngineState::Starting);
        self.touch();
        let first = self.boot().await;
        let result = match first {
            Ok(r) => Ok(r),
            Err(e) => {
                // A freshly applied guest image that does not reach
                // Docker-ready is rolled back and the previous one booted.
                // Host-side failures leave the new image pending so it is
                // tried again on the next start.
                let image_problem = e.downcast_ref::<ImageFault>().is_some();
                if image_problem && self.updater.boot_failed(&format!("{e:#}")) {
                    warn!(error = %format!("{e:#}"), "booting the previous guest image after rollback");
                    self.boot().await
                } else {
                    Err(e)
                }
            }
        };
        match result {
            Ok(r) => {
                if let Ok(mut v) = self.vm_fast.lock() {
                    *v = Some(r.vm.clone());
                }
                *guard = Some(r);
                self.with_info(|i| i.last_error = None);
                self.set_state(EngineState::Running);
                Ok(())
            }
            Err(e) => {
                let msg = format!("{e:#}");
                error!(error = %msg, "engine failed to start");
                self.with_info(|i| i.last_error = Some(msg));
                self.set_state(EngineState::Error);
                Err(e)
            }
        }
    }

    pub async fn stop(self: &Arc<Self>) -> Result<()> {
        let mut guard = self.lifecycle.lock().await;
        self.stop_locked(&mut guard).await
    }

    /// `stop` with the lifecycle lock already held.
    async fn stop_locked(self: &Arc<Self>, guard: &mut Option<Running>) -> Result<()> {
        let Some(r) = guard.take() else {
            if self.state() == EngineState::Error {
                self.set_state(EngineState::Stopped);
            }
            return Ok(());
        };
        self.set_state(EngineState::Stopping);
        if let Ok(mut v) = self.vm_fast.lock() {
            *v = None;
        }
        self.teardown(r, true).await;
        self.set_state(EngineState::Stopped);
        Ok(())
    }

    pub async fn restart(self: &Arc<Self>) -> Result<()> {
        self.stop().await?;
        self.start().await
    }

    /// `sparrowed repair-disk`: stop the engine, keep an APFS clone of the
    /// data disk, then boot once with a full `e2fsck -fy`. Holds the lifecycle
    /// lock throughout, so nothing can boot the VM between the stop, the
    /// backup and the repair boot.
    pub async fn repair_disk(self: &Arc<Self>) -> Result<String> {
        let mut guard = self.lifecycle.lock().await;
        self.stop_locked(&mut guard).await?;
        let disk = self.paths.data_disk();
        if !disk.exists() {
            return Ok("there is no data disk yet; nothing to repair".into());
        }
        let backup = images::backup_data_disk(&disk)?;
        info!(backup = %backup.display(), "data disk backed up; booting with e2fsck -fy");
        self.repair_boot.store(true, Ordering::SeqCst);
        let started = self.start_locked(&mut guard).await;
        self.repair_boot.store(false, Ordering::SeqCst);
        let report = std::fs::read_to_string(self.paths.console_log())
            .ok()
            .and_then(|log| fsck_report(&log));
        let report = report.unwrap_or_else(|| "e2fsck reported nothing".into());
        match started {
            Ok(()) => Ok(format!(
                "{report}; the engine is running. The disk as it was before the repair is kept at {} \
                 (it uses no extra space until things change); delete it once everything works: rm '{}'",
                backup.display(),
                backup.display()
            )),
            Err(e) => Err(e.context(format!(
                "{report}; the engine did not start. The disk as it was before the repair is kept at {}",
                backup.display()
            ))),
        }
    }

    async fn boot(self: &Arc<Self>) -> Result<Running> {
        let t0 = Instant::now();
        let cfg = self.config();
        self.paths.ensure()?;
        let image = self
            .updater
            .prepare_boot()
            .map_err(|e| image_fault(format!("{e:#}")))?;
        let data = images::ensure_data_disk(&self.paths, cfg.vm.disk_max_bytes)?;

        let gv_bin = self.paths.bin_dir().join("gvproxy");
        let gvproxy = if gv_bin.exists() {
            Some(Gvproxy::spawn(&self.paths, &gv_bin).await?)
        } else {
            warn!(path = %gv_bin.display(), "gvproxy not installed; the VM has no network");
            None
        };
        let network = match &gvproxy {
            Some(g) => Some(NetworkSpec {
                fd: g.vm_socket()?,
                mac: gvproxy::GUEST_MAC.into(),
                mtu: gvproxy::MTU,
            }),
            None => None,
        };
        let shares: Vec<(String, PathBuf)> = cfg
            .files
            .shares
            .iter()
            .filter(|p| p.is_dir())
            .enumerate()
            .map(|(i, p)| (format!("s{i}"), p.clone()))
            .collect();
        let rosetta = cfg.vm.rosetta && sparrowed_vm::rosetta_installed() == Some(true);
        let repair = self.repair_boot.load(Ordering::SeqCst);
        if cfg.vm.rosetta && !rosetta {
            warn!("Rosetta is not installed; linux/amd64 images will not run (sparrowed setup can install it)");
        }
        let spec = VmSpec {
            kernel: image.kernel.clone(),
            initramfs: image.initramfs.clone(),
            cmdline: kernel_cmdline(&shares, rosetta, repair),
            cpus: cfg.vm.cpus,
            memory_bytes: cfg.vm.memory_bytes,
            root_disk: image.root.clone(),
            data_disk: Some(data),
            console_log: self.paths.console_log(),
            network,
            shares,
            rosetta,
        };
        info!(
            guest = %image.version,
            cpus = spec.cpus,
            memory_mib = spec.memory_bytes >> 20,
            rosetta,
            shares = spec.shares.len(),
            "booting VM"
        );

        let (ev_tx, ev_rx) = std::sync::mpsc::channel::<VmEvent>();
        let vm = match tokio::task::spawn_blocking(move || Vm::start(spec, ev_tx)).await? {
            Ok(vm) => Arc::new(vm),
            Err(e) => {
                if let Some(g) = gvproxy {
                    g.stop().await;
                }
                return Err(match e {
                    // The framework could not start this kernel/initramfs.
                    // (A start timeout is host-side, e.g. memory pressure.)
                    sparrowed_vm::VmError::Start(_) | sparrowed_vm::VmError::MissingFile(_) => {
                        image_fault(e)
                    }
                    other => other.into(),
                });
            }
        };
        let vm_started_ms = t0.elapsed().as_millis();

        // Bridge framework events into tokio.
        let (stop_tx, stop_rx) = watch::channel(false);
        let (vmev_tx, vmev_rx) = mpsc::unbounded_channel::<VmEvent>();
        std::thread::Builder::new()
            .name("vm-events".into())
            .spawn(move || {
                for ev in ev_rx {
                    let stopped =
                        matches!(ev, VmEvent::GuestStopped | VmEvent::StoppedWithError(_));
                    let _ = vmev_tx.send(ev);
                    if stopped {
                        let _ = stop_tx.send(true);
                    }
                }
            })?;

        let gvproxy = Arc::new(Mutex::new(gvproxy));
        let timeout = if repair {
            REPAIR_BOOT_TIMEOUT
        } else {
            BOOT_TIMEOUT
        };
        let ready = self
            .connect_and_wait_ready(&vm, &stop_rx, t0, timeout)
            .await;
        let (control, events, docker_version) = match ready {
            Ok(r) => r,
            Err(e) => {
                // Data-disk problems are not the image's fault: never roll
                // back (and block) a guest update because of them.
                let data_disk = vm
                    .fatal_message()
                    .is_some_and(|m| m.starts_with("[data-disk]"));
                let e = if data_disk {
                    anyhow!("{e:#}")
                } else {
                    image_fault(format!("{e:#}"))
                };
                let _ = vm.force_stop(Duration::from_secs(10));
                if let Some(g) = gvproxy.lock().await.take() {
                    g.stop().await;
                }
                return Err(e);
            }
        };
        let boot_ms = t0.elapsed().as_millis() as u64;
        info!(
            boot_ms,
            vm_started_ms = vm_started_ms as u64,
            docker = %docker_version,
            "engine ready"
        );
        self.updater.boot_succeeded(&image);
        self.with_info(|i| {
            i.last_boot_ms = Some(boot_ms);
            i.docker_version = Some(docker_version);
            i.guest_version = Some(image.version.clone());
            i.started_at = Some(Instant::now());
            i.ports.clear();
            i.last_rollback = self.updater.take_rollback_notice();
        });

        let control = Arc::new(StdMutex::new(control));
        let tasks = vec![
            tokio::spawn(event_loop(
                self.clone(),
                vm.clone(),
                control.clone(),
                gvproxy.clone(),
                events,
                vmev_rx,
                stop_rx.clone(),
            )),
            tokio::spawn(clock_and_stats(self.clone(), control.clone())),
        ];
        Ok(Running {
            vm,
            control,
            gvproxy,
            stopped: stop_rx,
            tasks,
        })
    }

    async fn connect_and_wait_ready(
        self: &Arc<Self>,
        vm: &Arc<Vm>,
        stopped: &watch::Receiver<bool>,
        t0: Instant,
        timeout: Duration,
    ) -> Result<(ControlClient, mpsc::Receiver<Event>, String)> {
        let deadline = t0 + timeout;
        let (control, mut events) = connect_control(vm, stopped, deadline).await?;
        let reply = control
            .call(
                Call::Hello {
                    host_version: sparrowed_core::VERSION.into(),
                    protocol: PROTOCOL_VERSION,
                    unix_nanos: now_unix_nanos(),
                },
                Duration::from_secs(5),
            )
            .await
            .context("agent hello")?;
        let Reply::Hello(h) = reply else {
            bail!("unexpected reply to hello: {reply:?}");
        };
        if h.protocol != PROTOCOL_VERSION {
            bail!(
                "guest agent speaks protocol {} but sparrowed-daemon needs {PROTOCOL_VERSION}; update the guest image",
                h.protocol
            );
        }
        info!(
            agent = %h.agent_version,
            kernel = %h.kernel,
            guest_uptime_ms = h.uptime_ms,
            host_ms = t0.elapsed().as_millis() as u64,
            "agent hello"
        );
        let mut stopped = stopped.clone();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            tokio::select! {
                ev = events.recv() => match ev {
                    Some(Event::Ready { docker_version, uptime_ms }) => {
                        info!(guest_uptime_ms = uptime_ms, "docker ready");
                        return Ok((control, events, docker_version));
                    }
                    Some(other) => debug!(?other, "event before ready"),
                    None => bail!("control channel closed before Docker was ready"),
                },
                _ = stopped.changed() => {
                    bail!("VM stopped while starting{}", fatal_suffix(vm));
                }
                _ = tokio::time::sleep(remaining) => {
                    bail!(
                        "Docker did not become ready within {}s (see {})",
                        timeout.as_secs(),
                        self.paths.console_log().display()
                    );
                }
            }
        }
    }

    async fn teardown(&self, r: Running, graceful: bool) {
        let Running {
            vm,
            control,
            gvproxy,
            mut stopped,
            tasks,
        } = r;
        if !*stopped.borrow() {
            let mut clean = false;
            if graceful {
                let c = control.lock().map(|c| c.clone()).ok();
                if let Some(c) = c {
                    if c.call(Call::Shutdown, Duration::from_secs(3)).await.is_ok() {
                        clean = tokio::time::timeout(SHUTDOWN_TIMEOUT, async {
                            while !*stopped.borrow() {
                                if stopped.changed().await.is_err() {
                                    break;
                                }
                            }
                        })
                        .await
                        .is_ok();
                    }
                }
                if !clean {
                    warn!("guest did not power off in time; forcing stop");
                }
            }
            if !clean {
                let vm2 = vm.clone();
                let _ =
                    tokio::task::spawn_blocking(move || vm2.force_stop(Duration::from_secs(10)))
                        .await;
            }
        }
        for t in tasks {
            t.abort();
        }
        if let Some(g) = gvproxy.lock().await.take() {
            g.stop().await;
        }
        self.with_info(|i| {
            i.ports.clear();
            i.started_at = None;
            i.stats = None;
            i.docker_version = None;
        });
        info!(age_s = vm.age().as_secs(), "VM stopped");
    }

    /// Install a staged app release while holding the lifecycle lock (so no
    /// VM can start meanwhile), then hand over to the new binary.
    async fn install_app_update(self: Arc<Self>) {
        let guard = self.lifecycle.lock().await;
        if guard.is_some() || self.state() != EngineState::Stopped {
            return;
        }
        let me = self.clone();
        let res = tokio::task::spawn_blocking(move || me.updater.install_staged_app()).await;
        match res {
            Ok(Ok(Some(v))) => {
                for p in [
                    self.paths.docker_socket(),
                    self.paths.daemon_socket(),
                    self.paths.daemon_pid(),
                ] {
                    let _ = std::fs::remove_file(p);
                }
                let under_launchd = std::env::var("XPC_SERVICE_NAME")
                    .map(|n| n == sparrowed_core::LAUNCHD_LABEL)
                    .unwrap_or(false);
                if under_launchd {
                    info!(version = %v, "exiting so launchd starts the updated sparrowed-daemon");
                } else {
                    // Started by `sparrowed start`: launch the new daemon ourselves.
                    use std::os::unix::process::CommandExt;
                    let spawned =
                        std::process::Command::new(self.paths.bin_dir().join("sparrowed-daemon"))
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .process_group(0)
                            .spawn();
                    info!(version = %v, ok = spawned.is_ok(), "started the updated sparrowed-daemon");
                }
                drop(guard);
                std::process::exit(75);
            }
            Ok(Ok(None)) => {}
            Ok(Err(e)) => warn!(error = %format!("{e:#}"), "installing the app update failed"),
            Err(e) => warn!(error = %e, "app update task failed"),
        }
    }

    /// Called when the VM stops on its own (guest poweroff, crash).
    async fn on_vm_exit(self: Arc<Self>, vm: Arc<Vm>, reason: String) {
        let mut guard = self.lifecycle.lock().await;
        let same = guard.as_ref().is_some_and(|r| Arc::ptr_eq(&r.vm, &vm));
        if !same {
            return;
        }
        let Some(r) = guard.take() else { return };
        if let Ok(mut v) = self.vm_fast.lock() {
            *v = None;
        }
        warn!(%reason, "VM exited unexpectedly");
        self.teardown(r, false).await;
        self.with_info(|i| i.last_error = Some(format!("VM exited: {reason}")));
        self.set_state(EngineState::Stopped);
    }

    /// Make the forwards match the agent's full list of published ports.
    async fn reconcile_ports(&self, gv: &Mutex<Option<Gvproxy>>, ports: Vec<PortEvent>) {
        let stale: Vec<ForwardedPort> = self.with_info(|i| {
            i.ports
                .iter()
                .filter(|p| {
                    !ports.iter().any(|n| {
                        n.port == p.port && n.proto == p.proto && n.container_id == p.container_id
                    })
                })
                .cloned()
                .collect()
        });
        for p in stale {
            self.handle_port(
                gv,
                PortEvent {
                    action: PortAction::Remove,
                    proto: p.proto,
                    port: p.port,
                    requested_host_ip: String::new(),
                    container_id: p.container_id,
                    container_name: p.container_name,
                },
            )
            .await;
        }
        for p in ports {
            self.handle_port(gv, p).await;
        }
    }

    async fn handle_port(&self, gv: &Mutex<Option<Gvproxy>>, ev: PortEvent) {
        let lan = self.config().network.expose_to_lan;
        let host_ip = if lan { "0.0.0.0" } else { "127.0.0.1" };
        let local = format!("{host_ip}:{}", ev.port);
        match ev.action {
            PortAction::Add => {
                // Same port already forwarded: keep it if it is the same
                // container, otherwise the old owner is gone; replace it.
                let existing = self.with_info(|i| {
                    i.ports
                        .iter()
                        .find(|p| p.port == ev.port && p.proto == ev.proto)
                        .cloned()
                });
                if let Some(old) = existing {
                    if old.container_id == ev.container_id {
                        return;
                    }
                    Box::pin(self.handle_port(
                        gv,
                        PortEvent {
                            action: PortAction::Remove,
                            proto: old.proto,
                            port: old.port,
                            requested_host_ip: String::new(),
                            container_id: old.container_id,
                            container_name: old.container_name,
                        },
                    ))
                    .await;
                }
                let result = match gv.lock().await.as_ref() {
                    Some(g) => {
                        let r = g.expose(&local, ev.port, ev.proto).await;
                        // macOS resolves `localhost` to ::1 first; some
                        // clients never fall back to 127.0.0.1.
                        if r.is_ok() && !lan {
                            let v6 = format!("[::1]:{}", ev.port);
                            if let Err(e) = g.expose(&v6, ev.port, ev.proto).await {
                                debug!(error = %e, "IPv6 loopback forward");
                            }
                        }
                        r
                    }
                    None => Err(anyhow!("no network (gvproxy not running)")),
                };
                let error = match result {
                    Ok(()) => {
                        info!(%local, proto = %ev.proto, container = %ev.container_name, "port forwarded");
                        None
                    }
                    Err(e) => {
                        let msg = port_error(ev.port, &format!("{e:#}"));
                        warn!(port = ev.port, container = %ev.container_name, error = %msg, "port forward failed");
                        Some(msg)
                    }
                };
                self.with_info(|i| {
                    i.ports.push(ForwardedPort {
                        proto: ev.proto,
                        host_ip: host_ip.into(),
                        port: ev.port,
                        container_name: ev.container_name.clone(),
                        container_id: ev.container_id.clone(),
                        error,
                    });
                    i.ports.sort_by_key(|p| (p.port, p.proto));
                });
            }
            PortAction::Remove => {
                let removed = self.with_info(|i| {
                    let pos = i.ports.iter().position(|p| {
                        p.port == ev.port
                            && p.proto == ev.proto
                            && p.container_id == ev.container_id
                    });
                    pos.map(|p| i.ports.remove(p))
                });
                if let Some(p) = removed {
                    if p.error.is_none() {
                        let local = format!("{}:{}", p.host_ip, p.port);
                        if let Some(g) = gv.lock().await.as_ref() {
                            if let Err(e) = g.unexpose(&local, p.proto).await {
                                debug!(error = %e, "unexpose");
                            }
                            if p.host_ip == "127.0.0.1" {
                                let _ = g.unexpose(&format!("[::1]:{}", p.port), p.proto).await;
                            }
                        }
                        info!(%local, proto = %p.proto, "port forward removed");
                    }
                }
            }
        }
    }
}

fn port_error(port: u16, raw: &str) -> String {
    if raw.contains("address already in use") {
        format!("port {port} is already in use on this Mac")
    } else {
        raw.to_string()
    }
}

fn fatal_suffix(vm: &Vm) -> String {
    vm.fatal_message()
        .map(|m| format!(": {m}"))
        .unwrap_or_default()
}

fn fd_to_stream(fd: OwnedFd) -> Result<UnixStream> {
    let std = std::os::unix::net::UnixStream::from(fd);
    std.set_nonblocking(true)?;
    Ok(UnixStream::from_std(std)?)
}

async fn connect_control(
    vm: &Arc<Vm>,
    stopped: &watch::Receiver<bool>,
    deadline: Instant,
) -> Result<(ControlClient, mpsc::Receiver<Event>)> {
    loop {
        let v = vm.clone();
        match tokio::task::spawn_blocking(move || v.connect(CONTROL_PORT, Duration::from_secs(2)))
            .await?
        {
            Ok(fd) => return Ok(ControlClient::new(fd_to_stream(fd)?)),
            Err(e) => debug!(error = %e, "agent not listening yet"),
        }
        if *stopped.borrow() {
            bail!("VM stopped during boot{}", fatal_suffix(vm));
        }
        if Instant::now() > deadline {
            bail!(
                "the guest agent did not start within {}s",
                BOOT_TIMEOUT.as_secs()
            );
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

/// Kernel command line: console, quiet, the share/Rosetta parameters the
/// guest's `sparrowed-mounts` service reads, and `sparrowed.fsck=repair`
/// (the initramfs runs `e2fsck -fy` instead of `-p`).
pub fn kernel_cmdline(shares: &[(String, PathBuf)], rosetta: bool, repair: bool) -> String {
    let mut s = String::from("console=hvc0 quiet");
    if repair {
        s.push_str(" sparrowed.fsck=repair");
    }
    if !shares.is_empty() {
        let list: Vec<String> = shares
            .iter()
            .map(|(name, p)| format!("{name}:{}", pct_encode(&p.to_string_lossy())))
            .collect();
        s.push_str(" sparrowed.shares=");
        s.push_str(&list.join(","));
    }
    if rosetta {
        s.push_str(" sparrowed.rosetta=1");
    }
    s
}

/// The initramfs's repair summary from this boot's console log.
fn fsck_report(console: &str) -> Option<String> {
    const TAG: &str = "sparrowed-initramfs: repair: ";
    console
        .lines()
        .rev()
        .find_map(|l| l.find(TAG).map(|i| l[i + TAG.len()..].trim().to_string()))
}

fn pct_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn event_loop(
    engine: Arc<Engine>,
    vm: Arc<Vm>,
    control: Arc<StdMutex<ControlClient>>,
    gvproxy: Arc<Mutex<Option<Gvproxy>>>,
    mut events: mpsc::Receiver<Event>,
    mut vm_events: mpsc::UnboundedReceiver<VmEvent>,
    stopped: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Some(Event::Port(p)) => engine.handle_port(&gvproxy, p).await,
                Some(Event::PortSnapshot { ports }) => engine.reconcile_ports(&gvproxy, ports).await,
                Some(Event::Ready { docker_version, .. }) => {
                    engine.with_info(|i| i.docker_version = Some(docker_version));
                }
                Some(Event::ForeignImage { image, arch }) => {
                    warn!(%image, %arch, "image is linux/{arch}: it runs through Rosetta and is slower than a native arm64 image");
                    engine.with_info(|i| {
                        let label = format!("{image} (linux/{arch})");
                        i.foreign_images.retain(|x| x != &label);
                        i.foreign_images.push(label);
                        if i.foreign_images.len() > 20 {
                            i.foreign_images.remove(0);
                        }
                    });
                }
                Some(Event::DockerDown { reason }) => {
                    warn!(%reason, "dockerd went away inside the guest");
                    engine.with_info(|i| i.docker_version = None);
                }
                None => {
                    if *stopped.borrow() {
                        // VM is gone; wait for the VM event below.
                        events = mpsc::channel(1).1;
                        continue;
                    }
                    warn!("control channel closed; reconnecting to the agent");
                    let deadline = Instant::now() + BOOT_TIMEOUT;
                    match connect_control(&vm, &stopped, deadline).await {
                        Ok((c, e)) => {
                            let _ = c.call(Call::Hello {
                                host_version: sparrowed_core::VERSION.into(),
                                protocol: PROTOCOL_VERSION,
                                unix_nanos: now_unix_nanos(),
                            }, Duration::from_secs(5)).await;
                            if let Ok(mut g) = control.lock() {
                                *g = c;
                            }
                            info!("reconnected to the guest agent");
                            events = e;
                        }
                        Err(e) => {
                            error!(error = %e, "agent reconnect failed");
                            events = mpsc::channel(1).1;
                        }
                    }
                }
            },
            ev = vm_events.recv() => match ev {
                Some(VmEvent::GuestStopped) => {
                    tokio::spawn(engine.clone().on_vm_exit(vm.clone(), "guest powered off".into()));
                }
                Some(VmEvent::StoppedWithError(e)) => {
                    tokio::spawn(engine.clone().on_vm_exit(vm.clone(), e));
                }
                Some(VmEvent::NetworkDisconnected(e)) => {
                    error!(error = %e, "VM network disconnected (gvproxy exited?)");
                    engine.with_info(|i| i.last_error = Some(format!("network disconnected: {e}")));
                }
                None => return,
            },
        }
    }
}

/// Clock sync (every 60 s and right after the Mac wakes from sleep) and a
/// Fill `s.cpu_percent` from the previous sample of this boot, then keep `s`
/// as the next previous sample.
fn add_cpu_percent(prev: &mut Option<Stats>, s: &mut Stats) {
    s.cpu_percent = prev.as_ref().and_then(|p| s.cpu_percent_since(p));
    *prev = Some(s.clone());
}

/// stats poll used for status and idle detection.
///
/// Wake detection: `Instant` (mach_absolute_time) does not advance while the
/// Mac sleeps but the wall clock does, so a gap between the two means we just
/// woke up.
async fn clock_and_stats(engine: Arc<Engine>, control: Arc<StdMutex<ControlClient>>) {
    let mut last_mono = Instant::now();
    let mut last_wall = SystemTime::now();
    let mut last_sync = Instant::now();
    let mut last_trim = Instant::now();
    let mut ticks: u64 = 0;
    // Previous stats sample of this boot (this task runs once per boot), for
    // CPU use between samples.
    let mut prev_stats: Option<Stats> = None;
    loop {
        tokio::time::sleep(CLOCK_TICK).await;
        ticks += 1;
        let mono = last_mono.elapsed();
        let wall = last_wall.elapsed().unwrap_or_default();
        let woke = woke_from_sleep(mono, wall);
        last_mono = Instant::now();
        last_wall = SystemTime::now();
        let Some(c) = control.lock().ok().map(|c| c.clone()) else {
            continue;
        };
        if woke || last_sync.elapsed() >= CLOCK_RESYNC {
            let call = Call::SetTime {
                unix_nanos: now_unix_nanos(),
                max_drift_ms: 1000,
            };
            match c.call(call, Duration::from_secs(5)).await {
                Ok(Reply::SetTime { stepped, drift_ms }) => {
                    if stepped || woke {
                        info!(woke, stepped, drift_ms, "guest clock sync");
                    }
                }
                Ok(other) => debug!(?other, "unexpected set_time reply"),
                Err(e) => debug!(error = %e, "set_time failed"),
            }
            last_sync = Instant::now();
        }
        if last_trim.elapsed() >= TRIM_INTERVAL {
            match c.call(Call::Fstrim, Duration::from_secs(120)).await {
                Ok(Reply::Fstrim { trimmed_bytes }) => debug!(trimmed_bytes, "periodic fstrim"),
                Ok(_) => {}
                Err(e) => debug!(error = %e, "fstrim failed"),
            }
            last_trim = Instant::now();
        }
        if ticks % 2 == 0 {
            if let Ok(Reply::Stats(mut s)) = c.call(Call::Stats, Duration::from_secs(5)).await {
                if s.running_containers > 0 {
                    engine.touch();
                }
                add_cpu_percent(&mut prev_stats, &mut s);
                engine.with_info(|i| i.stats = Some(s));
            }
        }
    }
}

/// Stop the VM after `vm.idle_stop` with no running containers and no API
/// connections.
pub async fn idle_watch(engine: Arc<Engine>) {
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        // A downloaded app update installs only while the engine is stopped,
        // so it never interrupts running containers.
        if engine.updater.staged_app().is_some() && !engine.updater.applying() {
            engine.clone().install_app_update().await;
        }
        let limit = engine.config().vm.idle_stop;
        if limit.is_zero() || engine.state() != EngineState::Running {
            continue;
        }
        let running = engine
            .with_info(|i| i.stats.as_ref().map(|s| s.running_containers))
            .unwrap_or(1);
        if running == 0 && engine.active_connections(limit) == 0 && engine.idle_for() >= limit {
            info!(idle_s = engine.idle_for().as_secs(), "idle stop");
            if let Err(e) = engine.stop().await {
                warn!(error = %e, "idle stop failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_needs_two_samples_of_the_same_boot() {
        let at = |busy, total| Stats {
            cpu_busy_ticks: busy,
            cpu_total_ticks: total,
            ..Stats::default()
        };
        let mut prev = None;
        let mut s = at(100, 1000);
        add_cpu_percent(&mut prev, &mut s);
        assert_eq!(s.cpu_percent, None, "first sample");
        let mut s = at(300, 2000);
        add_cpu_percent(&mut prev, &mut s);
        assert_eq!(s.cpu_percent, Some(20.0));
        assert_eq!(prev.map(|p| p.cpu_total_ticks), Some(2000));
    }

    #[test]
    fn cmdline_encodes_shares() {
        let shares = vec![
            ("s0".to_string(), PathBuf::from("/Users/me")),
            ("s1".to_string(), PathBuf::from("/Volumes/My Disk,2")),
        ];
        assert_eq!(
            kernel_cmdline(&shares, true, false),
            "console=hvc0 quiet sparrowed.shares=s0:/Users/me,s1:/Volumes/My%20Disk%2C2 sparrowed.rosetta=1"
        );
        assert_eq!(kernel_cmdline(&[], false, false), "console=hvc0 quiet");
        assert_eq!(
            kernel_cmdline(&[], false, true),
            "console=hvc0 quiet sparrowed.fsck=repair"
        );
    }

    #[test]
    fn fsck_report_takes_the_last_repair_line() {
        let log = "[   0.100] boot\n\
                   [   1.200] sparrowed-initramfs: repair: e2fsck -fy found and fixed errors (exit 1)\r\n\
                   [   1.300] other";
        assert_eq!(
            fsck_report(log).as_deref(),
            Some("e2fsck -fy found and fixed errors (exit 1)")
        );
        assert_eq!(fsck_report("[   0.1] nothing here"), None);
    }

    #[test]
    fn wake_detection() {
        let s = Duration::from_secs;
        assert!(!woke_from_sleep(s(5), s(5)));
        assert!(!woke_from_sleep(s(5), s(6)), "small jitter is not a wake");
        assert!(
            woke_from_sleep(s(5), s(3600)),
            "an hour of wall time in 5 s of uptime"
        );
    }

    #[test]
    fn port_errors_are_friendly() {
        assert_eq!(
            port_error(
                8080,
                "listen tcp 127.0.0.1:8080: bind: address already in use"
            ),
            "port 8080 is already in use on this Mac"
        );
    }
}
