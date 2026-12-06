//! `sparrowed`: command-line client of `sparrowed-daemon`.

/// `println!` that ignores a closed stdout (`sparrowed status | head`)
/// instead of panicking with "failed printing to stdout: Broken pipe".
macro_rules! println {
    () => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout());
    }};
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

mod client;
mod setup;

use std::io::Write;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use sparrowed_core::units::format_size;
use sparrowed_core::Paths;
use sparrowed_proto::ipc::{
    ApiResult, ConfigPatch, EngineState, RepairDiskRequest, ResetRequest, Status,
};

use crate::client::Client;

#[derive(Parser)]
#[command(
    name = "sparrowed",
    version = sparrowed_core::VERSION,
    about = "A minimal container engine for Apple-silicon Macs",
    long_about = "sparrowed runs the upstream Docker Engine in a small Linux VM.\n\
                  Use the normal `docker` and `docker compose` commands with the `sparrowed` context."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// One-time setup: Docker context, CLI plugins, LaunchAgent, Rosetta check.
    Setup(setup::SetupArgs),
    /// Boot the VM now (it otherwise boots on the first Docker command).
    Start,
    /// Stop the VM (containers stop; data is kept).
    Stop,
    /// Stop and start the VM.
    Restart,
    /// Engine state, versions, resources and published ports.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Show daemon, console or gvproxy logs.
    Logs {
        /// daemon, console or gvproxy
        #[arg(long, short, default_value = "daemon")]
        source: String,
        #[arg(long, short)]
        follow: bool,
        #[arg(long, short = 'n', default_value_t = 100)]
        tail: usize,
    },
    /// Read or change settings in ~/.sparrowed/config.toml.
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Check for and download updates.
    Update {
        /// Only check; do not download.
        #[arg(long)]
        check: bool,
    },
    /// Switch back to the previous guest image.
    Rollback,
    /// Delete all containers, images, volumes and build cache (the data disk).
    Reset {
        #[arg(long)]
        yes: bool,
    },
    /// Repair the data disk after "[data-disk]" errors (keeps a copy first).
    RepairDisk {
        #[arg(long)]
        yes: bool,
    },
    /// Check the installation and suggest fixes.
    Doctor,
    /// Remove sparrowed from this Mac.
    Uninstall(setup::UninstallArgs),
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Print the effective configuration (defaults included).
    Show,
    /// Print one value.
    Get { key: String },
    /// Set a value, e.g. `sparrowed config set vm.memory 4GiB`.
    Set { key: String, value: String },
    /// Remove a value so the default applies again.
    Unset { key: String },
}

fn main() {
    let cli = Cli::parse();
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("sparrowed: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = rt.block_on(run(cli)) {
        eprintln!("sparrowed: {e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    let paths = Paths::from_env()?;
    match cli.cmd {
        Cmd::Setup(a) => setup::setup(&paths, a).await,
        Cmd::Uninstall(a) => setup::uninstall(&paths, a).await,
        Cmd::Doctor => setup::doctor(&paths).await,
        Cmd::Start => {
            let c = Client::ensure_daemon(&paths).await?;
            println!("Starting the sparrowed engine…");
            print_result(c.post("/v1/start", None, Duration::from_secs(120)).await?)
        }
        Cmd::Stop => {
            let c = Client::connect(&paths).await?;
            print_result(c.post("/v1/stop", None, Duration::from_secs(60)).await?)
        }
        Cmd::Restart => {
            let c = Client::ensure_daemon(&paths).await?;
            print_result(
                c.post("/v1/restart", None, Duration::from_secs(120))
                    .await?,
            )
        }
        Cmd::Status { json } => {
            let c = match Client::connect(&paths).await {
                Ok(c) => c,
                Err(_) if !json => {
                    println!("sparrowed-daemon is not running (start it with `sparrowed start`).");
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            let s: Status = c.get_json("/v1/status").await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else {
                print_status(&s);
            }
            Ok(())
        }
        Cmd::Logs {
            source,
            follow,
            tail,
        } => {
            let c = Client::connect(&paths).await?;
            let uri = format!("/v1/logs?source={source}&tail={tail}&follow={follow}");
            c.stream_to_stdout(&uri).await
        }
        Cmd::Config { cmd } => config(&paths, cmd).await,
        Cmd::Update { check } => {
            let c = Client::ensure_daemon(&paths).await?;
            let r = c
                .post("/v1/update/check", None, Duration::from_secs(120))
                .await?;
            let checked = r.ok;
            print_result(r)?;
            if !check && checked {
                print_result(
                    c.post("/v1/update/apply", None, Duration::from_secs(600))
                        .await?,
                )?;
            }
            Ok(())
        }
        Cmd::Rollback => {
            let c = Client::connect(&paths).await?;
            print_result(
                c.post("/v1/update/rollback", None, Duration::from_secs(30))
                    .await?,
            )
        }
        Cmd::RepairDisk { yes } => {
            if !yes && !confirm(
                "This stops sparrowed (running containers stop), keeps a copy of the data disk \
                     (instant, no extra space), then checks and repairs it. Continue?",
            )? {
                bail!("aborted");
            }
            println!("Repairing the data disk; a large disk can take several minutes…");
            let c = Client::connect(&paths).await?;
            let body = serde_json::to_vec(&RepairDiskRequest { confirm: true })?;
            print_result(
                c.post("/v1/repair-disk", Some(body), Duration::from_secs(35 * 60))
                    .await?,
            )
        }
        Cmd::Reset { yes } => {
            if !yes
                && !confirm(
                    "This deletes ALL containers, images, volumes and build cache in sparrowed. Continue?",
                )?
            {
                bail!("aborted");
            }
            let c = Client::connect(&paths).await?;
            let body = serde_json::to_vec(&ResetRequest {
                confirm_wipe_data: true,
            })?;
            print_result(
                c.post("/v1/reset", Some(body), Duration::from_secs(60))
                    .await?,
            )
        }
    }
}

async fn config(paths: &Paths, cmd: ConfigCmd) -> Result<()> {
    match cmd {
        ConfigCmd::Show | ConfigCmd::Get { .. } => {
            // Works without the daemon: resolve locally.
            let file = sparrowed_core::config::ConfigFile::load(&paths.config_file())?;
            let cfg = file.resolve(&sparrowed_core::host::HostInfo::detect())?;
            let lines = cfg.display_lines();
            if let ConfigCmd::Get { key } = cmd {
                let v = lines
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.clone())
                    .with_context(|| format!("unknown key {key:?}"))?;
                println!("{v}");
            } else {
                for (k, v) in lines {
                    println!("{k} = {v}");
                }
            }
            Ok(())
        }
        ConfigCmd::Set { key, value } => patch(paths, key, Some(value)).await,
        ConfigCmd::Unset { key } => patch(paths, key, None).await,
    }
}

async fn patch(paths: &Paths, key: String, value: Option<String>) -> Result<()> {
    if let Ok(c) = Client::connect(paths).await {
        let body = serde_json::to_vec(&ConfigPatch { key, value })?;
        return print_result(c.patch("/v1/config", body).await?);
    }
    // Daemon not running: edit the file directly (same validation).
    let path = paths.config_file();
    let mut file = sparrowed_core::config::ConfigFile::load(&path)?;
    match &value {
        None => file.unset(&key)?,
        Some(v) => file.set(&key, v)?,
    }
    file.resolve(&sparrowed_core::host::HostInfo::detect())?;
    paths.ensure()?;
    file.save(&path)?;
    println!("{key} updated");
    Ok(())
}

fn print_result(r: ApiResult) -> Result<()> {
    if r.ok {
        if let Some(m) = r.message {
            println!("{m}");
        }
        Ok(())
    } else {
        bail!("{}", r.error.unwrap_or_else(|| "request failed".into()))
    }
}

pub fn confirm(question: &str) -> Result<bool> {
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes" | "YES" | "Yes"))
}

fn human_duration(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m{}s", s / 60, s % 60),
        s => format!("{}h{}m", s / 3600, (s % 3600) / 60),
    }
}

fn print_status(s: &Status) {
    let state = match s.state {
        EngineState::Running => {
            let mut d = String::from("running");
            if let Some(ms) = s.last_boot_ms {
                d.push_str(&format!(" (cold start {ms} ms"));
                if let Some(up) = s.uptime_secs {
                    d.push_str(&format!(", up {}", human_duration(up)));
                }
                d.push(')');
            }
            d
        }
        other => other.to_string(),
    };
    println!("Engine:      {state}");
    println!(
        "Versions:    sparrowed-daemon {} · guest {} · Docker {}",
        s.daemon_version,
        s.guest_version.as_deref().unwrap_or("-"),
        s.docker_version.as_deref().unwrap_or("-")
    );
    let res = resources_line(s);
    println!("Resources:   {res}");
    println!(
        "Socket:      unix://{}  (docker context: sparrowed)",
        s.docker_socket
    );
    if s.ports.is_empty() {
        println!("Ports:       none published");
    } else {
        for (i, p) in s.ports.iter().enumerate() {
            let label = if i == 0 { "Ports:" } else { "" };
            let err = p
                .error
                .as_ref()
                .map(|e| format!("  NOT FORWARDED: {e}"))
                .unwrap_or_default();
            println!(
                "{label:<12} {}:{}/{} -> {}{err}",
                p.host_ip, p.port, p.proto, p.container_name
            );
        }
    }
    if let Some(u) = &s.update {
        if let Some(v) = &u.staged_guest {
            let why = if u.security_restart_recommended {
                " — security update: restart the engine to apply"
            } else {
                ""
            };
            println!("Update:      guest {v} is ready and applies on the next start{why}");
        }
        if let Some(r) = &u.last_rollback {
            println!("Rollback:    {r}");
        }
    }
    if !s.foreign_images.is_empty() {
        println!(
            "Note:        {} run through Rosetta (slower than arm64 images): {}",
            if s.foreign_images.len() == 1 {
                "this image will"
            } else {
                "these images will"
            },
            s.foreign_images.join(", ")
        );
    }
    if let Some(e) = &s.last_error {
        println!("Last error:  {e}");
    }
}

/// `4 CPUs (12% in use) · 4.0 GiB memory (3.1 GiB available) · …`
fn resources_line(s: &Status) -> String {
    let cpu = s
        .stats
        .as_ref()
        .and_then(|st| st.cpu_percent)
        .map(|p| format!(" ({p:.0}% in use)"))
        .unwrap_or_default();
    let mut res = format!(
        "{} CPUs{cpu} · {} memory",
        s.cpus,
        format_size(s.memory_mib << 20)
    );
    if let Some(st) = &s.stats {
        res.push_str(&format!(
            " ({} available) · {} running containers · data disk {} used",
            format_size(st.mem_available_kib << 10),
            st.running_containers,
            format_size(st.data_disk_used_bytes)
        ));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparrowed_proto::control::Stats;
    use sparrowed_proto::ipc::EngineState;

    fn status(stats: Option<Stats>) -> Status {
        Status {
            state: EngineState::Running,
            daemon_version: "0".into(),
            guest_version: None,
            docker_version: None,
            cpus: 4,
            memory_mib: 4096,
            last_boot_ms: None,
            uptime_secs: None,
            docker_socket: String::new(),
            last_error: None,
            ports: vec![],
            update: None,
            stats,
            api_connections: 0,
            foreign_images: vec![],
        }
    }

    #[test]
    fn resources_line_shows_cpu_use_when_known() {
        assert!(!resources_line(&status(None)).contains("in use"));
        let st = Stats {
            cpu_percent: Some(12.4),
            mem_available_kib: 3 << 20,
            ..Stats::default()
        };
        let line = resources_line(&status(Some(st)));
        assert!(line.starts_with("4 CPUs (12% in use) · "), "{line}");
        assert!(line.contains("available"), "{line}");
    }
}
