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

/// The sparrowedd binary: next to this CLI, else in ~/.sparrowed/bin.
fn daemon_binary(paths: &Paths) -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("sparrowedd");
            if p.exists() {
                return p;
            }
        }
    }
    paths.bin_dir().join("sparrowedd")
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
    if plist.exists() {
        let target = format!("gui/{}/{LAUNCHD_LABEL}", uid());
        let st = Command::new("/bin/launchctl")
            .args(["kickstart", &target])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if matches!(st, Ok(s) if s.success()) {
            return Ok(());
        }
        // Not loaded yet: bootstrap it.
        let _ = Command::new("/bin/launchctl")
            .args(["bootstrap", &format!("gui/{}", uid())])
            .arg(&plist)
            .status();
        return Ok(());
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
		<string>{home}</string>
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
	<key>StandardErrorPath</key>
	<string>{logs}/sparrowedd.stderr.log</string>
</dict>
</plist>
"#,
        daemon = daemon.display(),
        home = paths.root.display(),
        logs = paths.logs_dir().display(),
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
    let plugins = home_dir()?.join(".docker/cli-plugins");
    std::fs::create_dir_all(&plugins)?;
    for name in ["docker-compose", "docker-buildx"] {
        let ours = paths.bin_dir().join(name);
        if !ours.exists() {
            continue;
        }
        let link = plugins.join(name);
        match std::fs::read_link(&link) {
            Ok(t) if t == ours => println!("✓ {name} plugin already linked"),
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
        let daemon = paths.bin_dir().join("sparrowedd");
        let daemon = if daemon.exists() {
            daemon
        } else {
            daemon_binary(paths)
        };
        if let Some(dir) = plist.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&plist, plist_body(paths, &daemon))?;
        let domain = format!("gui/{}", uid());
        let _ = Command::new("/bin/launchctl")
            .args(["bootout", &format!("{domain}/{LAUNCHD_LABEL}")])
            .stderr(Stdio::null())
            .status();
        // Stop a manually started daemon so launchd owns the socket.
        if let Ok(c) = Client::connect(paths).await {
            let _ = c.post("/v1/shutdown", None, Duration::from_secs(30)).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        if run_ok(
            Command::new("/bin/launchctl")
                .args(["bootstrap", &domain])
                .arg(&plist),
        ) {
            println!("✓ sparrowedd starts at login (LaunchAgent {LAUNCHD_LABEL}); the VM stays off until Docker is used");
        } else {
            println!("! could not load the LaunchAgent; start the daemon with `sparrowed start`");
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
    let cfg = std::fs::read_to_string(home_dir()?.join(".docker/config.json")).unwrap_or_default();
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
    let _ = Command::new("/bin/launchctl")
        .args(["bootout", &format!("gui/{}/{LAUNCHD_LABEL}", uid())])
        .stderr(Stdio::null())
        .status();
    if let Ok(c) = Client::connect(paths).await {
        let _ = c.post("/v1/shutdown", None, Duration::from_secs(60)).await;
        for _ in 0..100 {
            if !paths.daemon_socket().exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let _ = std::fs::remove_file(&plist);
    println!("✓ Stopped sparrowedd and removed the LaunchAgent");

    // Docker context: switch away first if it is current.
    let docker = docker_cli(paths);
    let current = Command::new(&docker)
        .args(["context", "show"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if current == DOCKER_CONTEXT {
        let _ = run_ok(Command::new(&docker).args(["context", "use", "default"]));
    }
    if run_ok(Command::new(&docker).args(["context", "rm", "-f", DOCKER_CONTEXT])) {
        println!("✓ Removed Docker context `{DOCKER_CONTEXT}`");
    }

    // Plugin symlinks we created (only if they point into ~/.sparrowed).
    if let Ok(home) = home_dir() {
        for name in ["docker-compose", "docker-buildx"] {
            let link = home.join(".docker/cli-plugins").join(name);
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
            println!("  /var/run/docker.sock points at sparrowed; remove it with: sudo rm /var/run/docker.sock");
        }
    }

    // Files.
    if paths.root.exists() {
        for entry in std::fs::read_dir(&paths.root)? {
            let p = entry?.path();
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
    if let Ok(home) = home_dir() {
        let app = home.join("Applications/Sparrowed.app");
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

    let daemon = paths.bin_dir().join("sparrowedd");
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
        "sparrowedd has the virtualization entitlement",
        &format!(
            "{} lacks com.apple.security.virtualization; re-sign: codesign -s - --force --entitlements sparrowedd.entitlements {}",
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
            println!("✓ sparrowedd is running");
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
            "- sparrowedd is not running (it starts on `sparrowed start` or at login after setup)"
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
    fn plist_is_well_formed() {
        let p = Paths::new("/Users/x/.sparrowed");
        let body = plist_body(&p, Path::new("/Users/x/.sparrowed/bin/sparrowedd"));
        assert!(body.contains("<string>dev.sparrowed.sparrowedd</string>"));
        assert!(body.contains("<string>/Users/x/.sparrowed/bin/sparrowedd</string>"));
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
