//! `sparrowed-daemon`: the sparrowed daemon. Runs as the user (normally under a
//! launchd LaunchAgent), owns the VM, serves the Docker socket and the IPC API.

mod control;
mod engine;
mod gvproxy;
mod images;
mod ipc;
mod proxy;
mod update;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sparrowed_core::config::ConfigFile;
use sparrowed_core::host::HostInfo;
use sparrowed_core::logging::{self, Target};
use sparrowed_core::Paths;
use tokio::net::UnixListener;
use tracing::{error, info};

fn main() -> Result<()> {
    let foreground = std::env::args().any(|a| a == "--foreground" || a == "-f");
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("sparrowed-daemon {}", sparrowed_core::VERSION);
        return Ok(());
    }
    let paths = Paths::from_env()?;
    paths.ensure()?;
    let host = HostInfo::detect();
    let file = ConfigFile::load(&paths.config_file())?;
    let config = file.resolve(&host)?;
    if foreground {
        logging::init(&config.log_level, Target::Stderr)?;
    } else {
        logging::init(&config.log_level, Target::File(&paths.daemon_log()))?;
    }
    match sparrowed_vm::limits::raise_nofile(10240) {
        Ok(n) => tracing::debug!(nofile = n, "open file limit"),
        Err(e) => tracing::warn!(error = %e, "could not raise the open file limit"),
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .enable_all()
        .build()?;
    let res = rt.block_on(run(paths, host, config));
    if let Err(e) = &res {
        error!(error = %format!("{e:#}"), "sparrowed-daemon exiting");
    }
    rt.shutdown_timeout(Duration::from_secs(2));
    res
}

/// Bind a Unix socket at `path` with mode 0600, refusing to steal it from a
/// live daemon.
async fn bind_private(path: &Path) -> Result<UnixListener> {
    if path.exists() {
        if tokio::net::UnixStream::connect(path).await.is_ok() {
            bail!(
                "{} is in use: another sparrowed-daemon is running",
                path.display()
            );
        }
        std::fs::remove_file(path).with_context(|| format!("removing stale {}", path.display()))?;
    }
    let l = UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(l)
}

async fn run(paths: Paths, host: HostInfo, config: sparrowed_core::Config) -> Result<()> {
    info!(
        version = sparrowed_core::VERSION,
        home = %paths.root.display(),
        cpus = config.vm.cpus,
        memory_mib = config.vm.memory_bytes >> 20,
        "sparrowed-daemon starting"
    );
    if let Some(note) = update::check_app_update_health(&paths) {
        tracing::warn!(%note, "app update rollback");
    }
    let ipc_listener = bind_private(&paths.daemon_socket()).await?;
    let docker_listener = bind_private(&paths.docker_socket()).await?;
    std::fs::write(paths.daemon_pid(), std::process::id().to_string())?;

    let engine = engine::Engine::new(paths.clone(), host, config);
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::mpsc::channel::<()>(1);
    tokio::spawn({
        let e = engine.clone();
        async move {
            if let Err(err) = proxy::serve(e, docker_listener).await {
                error!(error = %err, "docker proxy stopped");
            }
        }
    });
    tokio::spawn({
        let e = engine.clone();
        async move {
            if let Err(err) = ipc::serve(e, ipc_listener, shutdown_tx).await {
                error!(error = %err, "ipc server stopped");
            }
        }
    });
    tokio::spawn(engine::idle_watch(engine.clone()));
    tokio::spawn(update::Updater::auto_loop(engine.clone()));
    // Serving: a just-installed app update is good.
    update::app_update_succeeded(&paths);

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => info!("SIGINT"),
        _ = term.recv() => info!("SIGTERM"),
        _ = shutdown_rx.recv() => info!("shutdown requested over IPC"),
    }
    if let Err(e) = engine.stop().await {
        error!(error = %e, "stopping engine");
    }
    for p in [
        paths.docker_socket(),
        paths.daemon_socket(),
        paths.daemon_pid(),
    ] {
        let _ = std::fs::remove_file(p);
    }
    info!("sparrowed-daemon stopped");
    Ok(())
}
