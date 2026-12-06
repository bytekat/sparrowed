//! `setup`, `doctor`, `uninstall` and starting the daemon.
//!
//! Ground rules (CLAUDE.md): nothing runs as root except the opt-in
//! `--system-socket`; the user's Docker setup is not touched beyond adding the
//! `sparrowed` context and CLI-plugin symlinks, and existing plugins are never
//! replaced without asking.

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::Args;
use sparrowed_core::paths::home_dir;
use sparrowed_core::{Paths, DOCKER_CONTEXT, LAUNCHD_LABEL};
use sparrowed_proto::ipc::Status;

use crate::client::Client;
use crate::confirm;

#[derive(Args)]
pub struct SetupArgs {
    /// Make `sparrowed` the current Docker context without asking.
    #[arg(long, conflicts_with = "no_use_context")]
    use_context: bool,
    /// Do not make `sparrowed` the current Docker context.
    #[arg(long)]
    no_use_context: bool,
    /// Also create /var/run/docker.sock -> ~/.sparrowed/run/docker.sock (asks for sudo once).
    #[arg(long)]
    system_socket: bool,
    /// Do not install the LaunchAgent (start the daemon by hand with `sparrowed start`).
    #[arg(long)]
    no_launch_agent: bool,
    /// Answer yes to every question.
    #[arg(long, short)]
    yes: bool,
}

#[derive(Args)]
pub struct UninstallArgs {
    /// Keep the Docker data disk (~/.sparrowed/vm/data.img).
    #[arg(long, conflicts_with = "delete_data")]
    keep_data: bool,
    /// Delete the Docker data disk without asking.
    #[arg(long)]
    delete_data: bool,
    /// Do not ask for confirmation.
    #[arg(long, short)]
    yes: bool,
}

/// The Docker CLI config dir: `$DOCKER_CONFIG` or `~/.docker`.
fn docker_config_dir() -> Result<PathBuf> {
    match std::env::var_os("DOCKER_CONFIG").filter(|v| !v.is_empty()) {
        Some(d) => Ok(PathBuf::from(d)),
        None => Ok(home_dir()?.join(".docker")),
    }
}

/// Where Sparrowed.app lives: `$SPARROWED_APP_DIR` or `~/Applications`.
fn app_dir() -> Result<PathBuf> {
    match std::env::var_os("SPARROWED_APP_DIR").filter(|v| !v.is_empty()) {
        Some(d) => Ok(PathBuf::from(d)),
        None => Ok(home_dir()?.join("Applications")),
    }
}

/// Entries `sparrowed` creates in its home; uninstall removes only these.
const OWNED_ENTRIES: &[&str] = &[
    "bin",
    "run",
    "images",
    "logs",
    "staging",
    "vm",
    "config.toml",
    "config.toml.tmp",
    "state.json",
    "system-socket.previous",
];

/// Refuse to operate on a home that could be the user's own directory.
fn check_root_is_safe(root: &Path) -> Result<()> {
    if !root.is_absolute() {
        bail!(
            "SPARROWED_HOME must be an absolute path (got {})",
            root.display()
        );
    }
    let home = home_dir()?;
    let canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if canon == Path::new("/") || canon == home || home.starts_with(&canon) {
        bail!(
            "refusing to uninstall from {}: it is / or contains your home folder",
            canon.display()
        );
    }
    Ok(())
}

/// The SPARROWED_HOME a LaunchAgent plist was written for.
fn plist_home(plist: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(plist).ok()?;
    let after = text.split("<key>SPARROWED_HOME</key>").nth(1)?;
    let start = after.find("<string>")? + "<string>".len();
    let end = after[start..].find("</string>")? + start;
    Some(PathBuf::from(&after[start..end]))
}

/// Whether the `sparrowed` Docker context points at this home's socket.
fn context_is_ours(docker: &Path, paths: &Paths) -> bool {
    Command::new(docker)
        .args([
            "context",
            "inspect",
            DOCKER_CONTEXT,
            "-f",
            "{{.Endpoints.docker.Host}}",
        ])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout).trim()
                == format!("unix://{}", paths.docker_socket().display())
        })
        .unwrap_or(false)
}

fn is_default_home(paths: &Paths) -> bool {
    home_dir()
        .map(|h| h.join(".sparrowed") == paths.root)
        .unwrap_or(false)
}

fn launch_agent_plist() -> Result<PathBuf> {
    Ok(home_dir()?
        .join("Library/LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist")))
}

fn uid() -> String {
    Command::new("/usr/bin/id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "501".into())
}

/// The sparrowed-daemon binary: next to this CLI, else in ~/.sparrowed/bin.
fn daemon_binary(paths: &Paths) -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("sparrowed-daemon");
            if p.exists() {
                return p;
            }
        }
    }
    paths.bin_dir().join("sparrowed-daemon")
}

fn docker_cli(paths: &Paths) -> PathBuf {
    let ours = paths.bin_dir().join("docker");
    if ours.exists() {
        ours
    } else {
        PathBuf::from("docker")
    }
}

pub fn start_daemon(paths: &Paths) -> Result<()> {
    paths.ensure()?;
    let plist = launch_agent_plist()?;
    // Use launchd only if its agent belongs to this sparrowed home.
    if plist.exists() && plist_home(&plist).as_deref() == Some(paths.root.as_path()) {
        let target = format!("gui/{}/{LAUNCHD_LABEL}", uid());
        let st = Command::new("/bin/launchctl")
            .args(["kickstart", &target])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if matches!(st, Ok(s) if s.success()) {
            return Ok(());
        }
        // Not loaded yet: bootstrap it; start directly if that fails.
        if run_ok(
            Command::new("/bin/launchctl")
                .args(["bootstrap", &format!("gui/{}", uid())])
                .arg(&plist),
        ) {
            return Ok(());
        }
    }
    let bin = daemon_binary(paths);
    if !bin.exists() {
        bail!("{} not found; is sparrowed installed?", bin.display());
    }
    Command::new(&bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("starting {}", bin.display()))?;
    Ok(())
}

fn plist_body(paths: &Paths, daemon: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LAUNCHD_LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{daemon}</string>
	</array>
	<key>EnvironmentVariables</key>
	<dict>
		<key>SPARROWED_HOME</key>
		<string>{home}</string>{app_dir}
	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ProcessType</key>
	<string>Background</string>
	<key>ExitTimeOut</key>
	<integer>75</integer>
	<key>SoftResourceLimits</key>
	<dict>
		<key>NumberOfFiles</key>
		<integer>10240</integer>
	</dict>
	<key>StandardErrorPath</key>
	<string>{logs}/daemon.stderr.log</string>
</dict>
</plist>
"#,
        daemon = daemon.display(),
        home = paths.root.display(),
        logs = paths.logs_dir().display(),
        app_dir = std::env::var("SPARROWED_APP_DIR")
            .ok()
            .filter(|d| !d.is_empty())
            .map(|d| format!("\n\t\t<key>SPARROWED_APP_DIR</key>\n\t\t<string>{d}</string>"))
            .unwrap_or_default(),
    )
}

fn run_ok(cmd: &mut Command) -> bool {
    cmd.stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub async fn setup(paths: &Paths, a: SetupArgs) -> Result<()> {
    paths.ensure()?;
    let docker = docker_cli(paths);
    let sock = paths.docker_socket();

    // 1. Docker context.
    let exists = run_ok(Command::new(&docker).args(["context", "inspect", DOCKER_CONTEXT]));
    if exists {
        println!("✓ Docker context `{DOCKER_CONTEXT}` already exists");
    } else {
        let ok = Command::new(&docker)
            .args([
                "context",
                "create",
                DOCKER_CONTEXT,
                "--description",
                "sparrowed (local VM)",
                "--docker",
            ])
            .arg(format!("host=unix://{}", sock.display()))
            .stdout(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            bail!(
                "could not create the Docker context with {}",
                docker.display()
            );
        }
        println!(
            "✓ Created Docker context `{DOCKER_CONTEXT}` -> unix://{}",
            sock.display()
        );
    }
    let make_current = if a.use_context {
        true
    } else if a.no_use_context {
        false
    } else {
        a.yes || confirm("Make `sparrowed` your current Docker context?")?
    };
    if make_current {
        if run_ok(Command::new(&docker).args(["context", "use", DOCKER_CONTEXT])) {
            println!(
                "✓ `docker` now talks to sparrowed (switch back with `docker context use default`)"
            );
        }
    } else {
        println!("  Use it per command with `docker --context {DOCKER_CONTEXT} …` or `docker context use {DOCKER_CONTEXT}`");
    }

    // 2. CLI plugins (compose, buildx): symlink, never overwrite.
    let plugins = docker_config_dir()?.join("cli-plugins");
    std::fs::create_dir_all(&plugins)?;
    for name in ["docker-compose", "docker-buildx"] {
        let ours = paths.bin_dir().join(name);
        if !ours.exists() {
            continue;
        }
        let link = plugins.join(name);
        match std::fs::read_link(&link) {
            Ok(t) if t == ours => println!("✓ {name} plugin already linked"),
            // A link into a sparrowed home that no longer exists: replace it.
            Ok(t) if !t.exists() && t.to_string_lossy().contains("sparrowed") => {
                std::fs::remove_file(&link)?;
                std::os::unix::fs::symlink(&ours, &link)?;
                println!("✓ Re-linked {} -> {}", link.display(), ours.display());
            }
            Ok(t) => println!(
                "  {name}: keeping your existing plugin ({}); sparrowed's copy is at {}",
                t.display(),
                ours.display()
            ),
            Err(_) if link.exists() => println!(
                "  {name}: keeping your existing plugin at {}",
                link.display()
            ),
            Err(_) => {
                std::os::unix::fs::symlink(&ours, &link)?;
                println!("✓ Linked {} -> {}", link.display(), ours.display());
            }
        }
    }

    // 3. LaunchAgent.
    if !a.no_launch_agent {
        let plist = launch_agent_plist()?;
        let daemon = paths.bin_dir().join("sparrowed-daemon");
        let daemon = if daemon.exists() {
            daemon
        } else {
            daemon_binary(paths)
        };
        if let Some(other) = plist_home(&plist).filter(|h| h != &paths.root) {
            bail!(
                "a LaunchAgent for another sparrowed home ({}) is installed; uninstall that one first or use --no-launch-agent",
                other.display()
            );
        }
        if let Some(dir) = plist.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let body = plist_body(paths, &daemon);
        let domain = format!("gui/{}", uid());
        let unchanged = std::fs::read_to_string(&plist).ok().as_deref() == Some(body.as_str());
        let loaded = run_ok(
            Command::new("/bin/launchctl").args(["print", &format!("{domain}/{LAUNCHD_LABEL}")]),
        );
        if unchanged && loaded {
            // Re-running setup (e.g. to switch context) must not restart the engine.
            println!("✓ sparrowed-daemon already starts at login (LaunchAgent {LAUNCHD_LABEL})");
        } else {
            if let Ok(c) = Client::connect(paths).await {
                if let Ok(st) = c.get_json::<Status>("/v1/status").await {
                    let running = st.stats.as_ref().map(|s| s.running_containers).unwrap_or(0);
                    if running > 0
                        && !a.yes
                        && !confirm(&format!(
                            "Installing the LaunchAgent restarts sparrowed-daemon and stops {running} running container(s). Continue?"
                        ))?
                    {
                        bail!("aborted; run `sparrowed setup` again when your containers can stop");
                    }
                }
            }
            std::fs::write(&plist, body)?;
            let _ = Command::new("/bin/launchctl")
                .args(["bootout", &format!("{domain}/{LAUNCHD_LABEL}")])
                .stderr(Stdio::null())
                .status();
            // Stop a manually started daemon so launchd owns the socket.
            if let Ok(c) = Client::connect(paths).await {
                let _ = c.post("/v1/shutdown", None, Duration::from_secs(90)).await;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if run_ok(
                Command::new("/bin/launchctl")
                    .args(["bootstrap", &domain])
                    .arg(&plist),
            ) {
                println!("✓ sparrowed-daemon starts at login (LaunchAgent {LAUNCHD_LABEL}); the VM stays off until Docker is used");
            } else {
                println!(
                    "! could not load the LaunchAgent; start the daemon with `sparrowed start`"
                );
            }
        }
    }

    // 4. Rosetta for linux/amd64 images.
    let rosetta = Path::new("/Library/Apple/usr/libexec/oah/libRosettaRuntime").exists();
    if rosetta {
        println!("✓ Rosetta is installed: linux/amd64 images run through Rosetta");
    } else if a.yes
        || confirm("Rosetta is not installed. Install it now (needed for linux/amd64 images)?")?
    {
        let ok = Command::new("/usr/sbin/softwareupdate")
            .args(["--install-rosetta", "--agree-to-license"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        println!(
            "{}",
            if ok {
                "✓ Rosetta installed"
            } else {
                "! Rosetta installation failed"
            }
        );
    }

    // 5. Optional /var/run/docker.sock (the only sudo in sparrowed).
    if a.system_socket {
        if let Ok(prev) = std::fs::read_link("/var/run/docker.sock") {
            if prev != sock {
                println!(
                    "/var/run/docker.sock currently points at {} (another Docker tool).",
                    prev.display()
                );
                // Never implied by --yes: this changes another tool's setup.
                if !confirm("Replace it with sparrowed's socket? (uninstall can restore it)")? {
                    bail!("left /var/run/docker.sock unchanged");
                }
                std::fs::write(
                    paths.root.join("system-socket.previous"),
                    prev.to_string_lossy().as_bytes(),
                )?;
            }
        }
        println!("Creating /var/run/docker.sock -> {} (sudo)", sock.display());
        let ok = Command::new("/usr/bin/sudo")
            .args(["/bin/ln", "-sfn"])
            .arg(&sock)
            .arg("/var/run/docker.sock")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            bail!("could not create /var/run/docker.sock");
        }
        println!("✓ /var/run/docker.sock now points at sparrowed");
    }

    // 6. Credentials hint (we do not edit ~/.docker/config.json).
    let cfg = std::fs::read_to_string(docker_config_dir()?.join("config.json")).unwrap_or_default();
    if !cfg.contains("credsStore") {
        println!(
            "  Tip: to keep registry passwords in the macOS Keychain, add \"credsStore\": \"osxkeychain\" to ~/.docker/config.json\n       and put {} on your PATH.",
            paths.bin_dir().display()
        );
    }
    println!("\nDone. Try: docker --context {DOCKER_CONTEXT} run --rm hello-world");
    Ok(())
}

pub async fn uninstall(paths: &Paths, a: UninstallArgs) -> Result<()> {
    check_root_is_safe(&paths.root)?;
    println!("Uninstalling sparrowed from {}", paths.root.display());
    if !a.yes && !confirm("Remove sparrowed from this Mac?")? {
        bail!("aborted");
    }
    let data = paths.data_disk();
    let delete_data = if a.keep_data {
        false
    } else if a.delete_data {
        true
    } else if data.exists() {
        confirm("Also delete the Docker data disk (all images, containers and volumes)?")?
    } else {
        true
    };

    // Stop the daemon (launchd first so it is not restarted).
    let plist = launch_agent_plist()?;
    // Only touch the LaunchAgent if it belongs to this sparrowed home.
    let had_agent = plist.exists() && plist_home(&plist).as_deref() == Some(paths.root.as_path());
    if had_agent {
        let _ = Command::new("/bin/launchctl")
            .args(["bootout", &format!("gui/{}/{LAUNCHD_LABEL}", uid())])
            .stderr(Stdio::null())
            .status();
    }
    let pid = std::fs::read_to_string(paths.daemon_pid())
        .ok()
        .and_then(|p| p.trim().parse::<u32>().ok());
    if let Ok(c) = Client::connect(paths).await {
        let _ = c.post("/v1/shutdown", None, Duration::from_secs(60)).await;
    }
    // Wait for the process itself, not just its socket (it finishes stopping
    // the VM and gvproxy after the socket is gone).
    if let Some(pid) = pid {
        for _ in 0..300 {
            if !run_ok(Command::new("/bin/kill").args(["-0", &pid.to_string()])) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    if had_agent {
        let _ = std::fs::remove_file(&plist);
        println!("✓ Stopped sparrowed-daemon and removed the LaunchAgent");
    } else {
        println!("✓ Stopped sparrowed-daemon");
    }

    // Docker context: only if it points at this home; switch away first if
    // it is current.
    let docker = docker_cli(paths);
    let ours = context_is_ours(&docker, paths);
    let current = Command::new(&docker)
        .args(["context", "show"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if ours {
        if current == DOCKER_CONTEXT {
            let _ = run_ok(Command::new(&docker).args(["context", "use", "default"]));
        }
        if run_ok(Command::new(&docker).args(["context", "rm", "-f", DOCKER_CONTEXT])) {
            println!("✓ Removed Docker context `{DOCKER_CONTEXT}`");
        }
    }

    // Plugin symlinks we created (only if they point into ~/.sparrowed).
    if let Ok(cfg_dir) = docker_config_dir() {
        for name in ["docker-compose", "docker-buildx"] {
            let link = cfg_dir.join("cli-plugins").join(name);
            if let Ok(t) = std::fs::read_link(&link) {
                if t.starts_with(&paths.root) {
                    let _ = std::fs::remove_file(&link);
                    println!("✓ Removed {}", link.display());
                }
            }
        }
    }
    if let Ok(t) = std::fs::read_link("/var/run/docker.sock") {
        if t.starts_with(&paths.root) {
            match std::fs::read_to_string(paths.root.join("system-socket.previous")) {
                Ok(prev) => println!(
                    "  /var/run/docker.sock points at sparrowed; restore the previous link with: sudo ln -sfn {prev} /var/run/docker.sock"
                ),
                Err(_) => println!(
                    "  /var/run/docker.sock points at sparrowed; remove it with: sudo rm /var/run/docker.sock"
                ),
            }
        }
    }

    // Files: only what sparrowed created; anything else is left alone.
    if paths.root.exists() {
        for name in OWNED_ENTRIES {
            let p = paths.root.join(name);
            if std::fs::symlink_metadata(&p).is_err() {
                continue;
            }
            if p == paths.vm_dir() && !delete_data {
                for e in std::fs::read_dir(&p)? {
                    let q = e?.path();
                    if q != data {
                        let _ = remove_any(&q);
                    }
                }
                continue;
            }
            remove_any(&p)?;
        }
        let leftovers: Vec<_> = std::fs::read_dir(&paths.root)?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "vm" || delete_data)
            .collect();
        if !leftovers.is_empty() {
            println!(
                "  Left files sparrowed did not create in {}: {}",
                paths.root.display(),
                leftovers.join(", ")
            );
        }
        if delete_data {
            std::fs::remove_dir(&paths.root).ok();
            println!("✓ Removed {}", paths.root.display());
        } else {
            println!(
                "✓ Removed {} (kept the Docker data disk {})",
                paths.root.display(),
                data.display()
            );
        }
    }
    // The app bundle is global: remove it only for the default home or an
    // explicitly given SPARROWED_APP_DIR.
    let app_dir_set = std::env::var_os("SPARROWED_APP_DIR").is_some_and(|v| !v.is_empty());
    let apps = app_dir()
        .ok()
        .filter(|_| app_dir_set || is_default_home(paths));
    if let Some(apps) = apps {
        let app = apps.join("Sparrowed.app");
        if app.exists() {
            remove_any(&app)?;
            println!("✓ Removed {}", app.display());
        }
    }
    Ok(())
}

fn remove_any(p: &Path) -> Result<()> {
    let md = std::fs::symlink_metadata(p)?;
    if md.is_dir() {
        std::fs::remove_dir_all(p)?;
    } else {
        std::fs::remove_file(p)?;
    }
    Ok(())
}

pub async fn doctor(paths: &Paths) -> Result<()> {
    let mut problems = 0;
    let mut check = |ok: bool, good: &str, bad: &str| {
        if ok {
            println!("✓ {good}");
        } else {
            problems += 1;
            println!("✗ {bad}");
        }
    };
    let arch = Command::new("/usr/bin/uname")
        .arg("-m")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    check(
        arch == "arm64",
        "Apple silicon",
        "sparrowed needs an Apple-silicon Mac",
    );
    let macos = Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let major: u32 = macos
        .split('.')
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0);
    check(
        major >= 14,
        &format!("macOS {macos}"),
        &format!("macOS {macos}: needs 14 or later"),
    );

    let daemon = paths.bin_dir().join("sparrowed-daemon");
    let daemon = if daemon.exists() {
        daemon
    } else {
        daemon_binary(paths)
    };
    let ent = Command::new("/usr/bin/codesign")
        .args(["-d", "--entitlements", "-"])
        .arg(&daemon)
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout).contains("com.apple.security.virtualization")
                || String::from_utf8_lossy(&o.stderr).contains("com.apple.security.virtualization")
        })
        .unwrap_or(false);
    check(
        ent,
        "sparrowed-daemon has the virtualization entitlement",
        &format!(
            "{} lacks com.apple.security.virtualization; re-sign: codesign -s - --force --entitlements sparrowed-daemon.entitlements {}",
            daemon.display(),
            daemon.display()
        ),
    );
    check(
        paths.bin_dir().join("gvproxy").exists(),
        "gvproxy installed",
        "gvproxy missing in ~/.sparrowed/bin: containers will have no network",
    );
    check(
        paths.current_image().exists(),
        "guest image installed",
        "no guest image in ~/.sparrowed/images/current (run `sparrowed update`)",
    );
    let rosetta = Path::new("/Library/Apple/usr/libexec/oah/libRosettaRuntime").exists();
    check(
        rosetta,
        "Rosetta installed (linux/amd64 images work)",
        "Rosetta not installed: run `softwareupdate --install-rosetta` for linux/amd64 images",
    );
    let run_mode = std::fs::metadata(paths.run_dir())
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0);
    check(
        run_mode == 0o700,
        "~/.sparrowed/run is private (0700)",
        &format!(
            "~/.sparrowed/run has mode {run_mode:o}; run `chmod 700 {}`",
            paths.run_dir().display()
        ),
    );
    if let Ok(m) = std::fs::metadata(paths.docker_socket()) {
        let mode = m.permissions().mode() & 0o777;
        check(
            mode == 0o600,
            "docker.sock is private (0600)",
            &format!("docker.sock has mode {mode:o}"),
        );
    }
    let ctx = Command::new(docker_cli(paths))
        .args(["context", "inspect", DOCKER_CONTEXT])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    check(
        ctx,
        "Docker context `sparrowed` exists",
        "no `sparrowed` Docker context: run `sparrowed setup`",
    );

    match Client::connect(paths).await {
        Ok(c) => {
            println!("✓ sparrowed-daemon is running");
            if let Ok(s) = c.get_json::<Status>("/v1/status").await {
                for p in s.ports.iter().filter(|p| p.error.is_some()) {
                    problems += 1;
                    println!(
                        "✗ {}/{} for {}: {}",
                        p.port,
                        p.proto,
                        p.container_name,
                        p.error.as_deref().unwrap_or_default()
                    );
                }
                if let Some(e) = &s.last_error {
                    println!("! last error: {e}");
                }
            }
        }
        Err(_) => println!(
            "- sparrowed-daemon is not running (it starts on `sparrowed start` or at login after setup)"
        ),
    }

    // Advice, not failures.
    let file = sparrowed_core::config::ConfigFile::load(&paths.config_file())?;
    if let Ok(cfg) = file.resolve(&sparrowed_core::host::HostInfo::detect()) {
        if let Ok(home) = home_dir() {
            if cfg.files.shares.iter().any(|s| s == &home) {
                println!(
                    "- Your whole home folder is shared with containers. To narrow it: sparrowed config set files.shares \"~/code,/private/tmp,/private/var/folders\""
                );
            }
        }
        println!("- Tip: use named volumes for write-heavy folders (node_modules, database data); they run at native speed in the VM.");
    }
    let data = paths.data_disk();
    if let Ok(m) = std::fs::metadata(&data) {
        use std::os::unix::fs::MetadataExt;
        println!(
            "- Data disk uses {} on this Mac (max {})",
            sparrowed_core::units::format_size(m.blocks() * 512),
            sparrowed_core::units::format_size(m.len())
        );
    }
    if problems > 0 {
        bail!("{problems} problem(s) found");
    }
    println!("No problems found.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_dangerous_roots() {
        let home = home_dir().unwrap();
        assert!(check_root_is_safe(Path::new("/")).is_err());
        assert!(check_root_is_safe(&home).is_err());
        assert!(check_root_is_safe(home.parent().unwrap()).is_err());
        assert!(check_root_is_safe(Path::new("relative/dir")).is_err());
        assert!(check_root_is_safe(&home.join(".sparrowed")).is_ok());
    }

    #[test]
    fn reads_home_from_plist() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("x.plist");
        let paths = Paths::new("/Users/x/.sparrowed");
        std::fs::write(&p, plist_body(&paths, Path::new("/bin/true"))).unwrap();
        assert_eq!(
            plist_home(&p).unwrap(),
            PathBuf::from("/Users/x/.sparrowed")
        );
    }

    #[test]
    fn plist_is_well_formed() {
        let p = Paths::new("/Users/x/.sparrowed");
        let body = plist_body(&p, Path::new("/Users/x/.sparrowed/bin/sparrowed-daemon"));
        assert!(body.contains(&format!("<string>{LAUNCHD_LABEL}</string>")));
        assert!(body.contains("<string>/Users/x/.sparrowed/bin/sparrowed-daemon</string>"));
        assert!(body.contains("<key>SuccessfulExit</key>"));
        let out = Command::new("/usr/bin/plutil")
            .args(["-lint", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write;
                c.stdin.take().map(|mut s| s.write_all(body.as_bytes()));
                c.wait_with_output()
            })
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}
