//! Sparrowed menu-bar app: engine state, start/stop, containers grouped by
//! Compose project, live CPU and memory use, update notices and a manual
//! "Check for Updates…".
//!
//! It is a thin client of `sparrowed-daemon` over IPC
//! (`~/.sparrowed/run/daemon.sock`): engine state from `/v1/status` and
//! containers from `/v1/containers`, which the daemon answers without
//! counting it as Docker activity and without booting a stopped VM.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyper::Method;
use serde::Deserialize;
use sparrowed_core::http;
use sparrowed_core::units::format_size;
use sparrowed_core::Paths;
use sparrowed_proto::ipc::{ApiResult, EngineState, Status, UpdateInfo};
use tauri::image::Image;
use tauri::menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, RunEvent, Wry};

const TRAY_ID: &str = "sparrowed";
const REFRESH: Duration = Duration::from_secs(3);
/// The daemon's update check downloads and verifies a small manifest.
const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Deserialize)]
struct Container {
    #[serde(rename = "Names", default)]
    names: Vec<String>,
    #[serde(rename = "State", default)]
    state: String,
    #[serde(rename = "Status", default)]
    status: String,
    #[serde(rename = "Labels", default)]
    labels: BTreeMap<String, String>,
    #[serde(rename = "Ports", default)]
    ports: Vec<PortInfo>,
}

#[derive(Debug, Clone, Deserialize)]
struct PortInfo {
    #[serde(rename = "PublicPort")]
    public: Option<u16>,
    #[serde(rename = "Type", default)]
    proto: String,
}

#[derive(Debug, Clone, Default)]
struct Snapshot {
    daemon_running: bool,
    status: Option<Status>,
    containers: Vec<Container>,
    /// A manual update check is in flight.
    checking_updates: bool,
    /// A manual update check failed in a way the daemon's update info does
    /// not show (no answer in time, or an error before it recorded one).
    check_failure: Option<String>,
}

/// State shared by the refresh loop and menu clicks.
#[derive(Default)]
struct Shared {
    /// What the current menu shows apart from the live numbers; the menu is
    /// rebuilt only when this changes.
    layout: Mutex<Option<String>>,
    /// The live CPU/memory and disk lines of the current menu, updated in
    /// place so an open menu is not rebuilt (and closed) every few seconds.
    live: Mutex<Option<LiveItems>>,
    checking_updates: AtomicBool,
    /// The last manual check's failure, with the daemon's `last_check` at
    /// that moment: once the daemon records a newer check, its own result
    /// replaces this one.
    check_failure: Mutex<Option<(String, Option<String>)>>,
}

#[derive(Default)]
struct LiveItems {
    usage: Option<MenuItem<Wry>>,
    disk: Option<MenuItem<Wry>>,
    text: (String, String),
}

impl Container {
    fn name(&self) -> String {
        self.names
            .first()
            .map(|n| n.trim_start_matches('/').to_string())
            .unwrap_or_else(|| "?".into())
    }
    fn project(&self) -> Option<&str> {
        self.labels
            .get("com.docker.compose.project")
            .map(String::as_str)
    }
    fn tcp_ports(&self) -> Vec<u16> {
        let mut p: Vec<u16> = self
            .ports
            .iter()
            .filter(|p| p.proto == "tcp")
            .filter_map(|p| p.public)
            .collect();
        p.sort_unstable();
        p.dedup();
        p
    }
}

/// The two live lines: CPU and memory use, then data disk use. While the
/// engine is stopped (no guest stats) they show the configured size.
fn usage_lines(s: &Status) -> (String, String) {
    let Some(st) = &s.stats else {
        return (
            format!(
                "{} CPUs · {} memory",
                s.cpus,
                format_size(s.memory_mib << 20)
            ),
            String::new(),
        );
    };
    let cpu = match st.cpu_percent {
        Some(p) => format!("CPU {p:.0}% of {}", s.cpus),
        None => format!("CPU … of {}", s.cpus),
    };
    let mem = format!(
        "Memory {} of {}",
        format_size(st.mem_used_kib() << 10),
        format_size(st.mem_total_kib << 10)
    );
    let disk = format!(
        "Data disk {} used · {} running",
        format_size(st.data_disk_used_bytes),
        match st.running_containers {
            1 => "1 container".to_string(),
            n => format!("{n} containers"),
        }
    );
    (format!("{cpu} · {mem}"), disk)
}

/// The result of the last update check, in plain words. `None` when no
/// check has run yet or an update is on offer (the offer is shown instead).
fn update_check_line(u: Option<&UpdateInfo>, manual_failure: Option<&str>) -> Option<String> {
    if let Some(e) = manual_failure {
        return Some(format!("⚠ Update check failed: {}", update_problem(e)));
    }
    let u = u?;
    if let Some(e) = &u.last_error {
        return Some(format!("⚠ Update check failed: {}", update_problem(e)));
    }
    let offered =
        u.available_app.is_some() || u.staged_guest.is_some() || u.available_guest.is_some();
    (u.last_check.is_some() && !offered).then(|| "✓ Sparrowed is up to date".to_string())
}

/// Turn a daemon update error (often curl's) into something a user can act on.
fn update_problem(err: &str) -> String {
    if err.contains("error: 404") {
        "no release has been published yet".into()
    } else if ["curl: (6)", "curl: (7)", "curl: (28)"]
        .iter()
        .any(|c| err.contains(c))
    {
        "can't reach the update server (offline?)".into()
    } else if ["curl: (35)", "curl: (60)"].iter().any(|c| err.contains(c)) {
        "no secure connection to the update server (check the Mac's date and time, or a proxy)"
            .into()
    } else if err.contains("manifest expired at") {
        "the update information has expired; try again later".into()
    } else if err.contains("issued in the future") {
        "this Mac's clock looks wrong; check the date and time".into()
    } else if err.contains("signature") || err.contains("unknown key") {
        "the update information failed its signature check and was ignored".into()
    } else {
        err.chars().take(70).collect()
    }
}

/// Group containers by Compose project; standalone containers last.
fn group(containers: &[Container]) -> Vec<(String, Vec<Container>)> {
    let mut map: BTreeMap<(bool, String), Vec<Container>> = BTreeMap::new();
    for c in containers {
        let key = match c.project() {
            Some(p) => (false, p.to_string()),
            None => (true, "Other containers".to_string()),
        };
        map.entry(key).or_default().push(c.clone());
    }
    map.into_iter()
        .map(|((_, name), mut v)| {
            v.sort_by_key(|c| c.name());
            (name, v)
        })
        .collect()
}

fn fetch(paths: &Paths) -> Snapshot {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => return Snapshot::default(),
    };
    rt.block_on(async {
        let mut snap = Snapshot::default();
        let st = http::request(
            &paths.daemon_socket(),
            Method::GET,
            "/v1/status",
            &[],
            None,
            Duration::from_secs(3),
        )
        .await;
        let Ok(resp) = st else { return snap };
        snap.daemon_running = true;
        snap.status = resp.json::<Status>().ok();
        let running = snap
            .status
            .as_ref()
            .is_some_and(|s| s.state == EngineState::Running);
        if running {
            // Through the daemon, not docker.sock: this polling must not count
            // as Docker activity (it would keep the VM from idle-stopping)
            // and must never boot a stopped VM.
            if let Ok(r) = http::request(
                &paths.daemon_socket(),
                Method::GET,
                "/v1/containers",
                &[],
                None,
                Duration::from_secs(5),
            )
            .await
            {
                snap.containers = r.json().unwrap_or_default();
            }
        }
        snap
    })
}

fn item(app: &AppHandle, id: &str, text: &str, enabled: bool) -> tauri::Result<MenuItem<Wry>> {
    MenuItem::with_id(app, id, text, enabled, None::<&str>)
}

fn build_menu(app: &AppHandle, snap: &Snapshot) -> tauri::Result<(Menu<Wry>, LiveItems)> {
    let menu = Menu::new(app)?;
    let mut live = LiveItems::default();
    let state = snap.status.as_ref().map(|s| s.state);
    let headline = match (&snap.status, snap.daemon_running) {
        (_, false) => "Sparrowed is not running".to_string(),
        (Some(s), true) => match s.state {
            EngineState::Running => format!(
                "● Engine running — Docker {}",
                s.docker_version.as_deref().unwrap_or("?")
            ),
            EngineState::Starting => "◐ Engine starting…".into(),
            EngineState::Stopping => "◑ Engine stopping…".into(),
            EngineState::Stopped => "○ Engine stopped (starts on first docker command)".into(),
            EngineState::Error => "✕ Engine error".into(),
        },
        (None, true) => "Sparrowed".into(),
    };
    menu.append(&item(app, "headline", &headline, false)?)?;
    if let Some(s) = &snap.status {
        let (usage, disk) = usage_lines(s);
        let usage_item = item(app, "usage", &usage, false)?;
        menu.append(&usage_item)?;
        live.usage = Some(usage_item);
        if !disk.is_empty() {
            let disk_item = item(app, "disk", &disk, false)?;
            menu.append(&disk_item)?;
            live.disk = Some(disk_item);
        }
        live.text = (usage, disk);
        if let Some(e) = &s.last_error {
            let short: String = e.chars().take(80).collect();
            menu.append(&item(app, "error", &format!("Last error: {short}"), false)?)?;
        }
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;

    match state {
        Some(EngineState::Running) => {
            menu.append(&item(app, "stop", "Stop Engine", true)?)?;
            menu.append(&item(app, "restart", "Restart Engine", true)?)?;
        }
        Some(EngineState::Starting) | Some(EngineState::Stopping) => {
            menu.append(&item(app, "busy", "Please wait…", false)?)?;
        }
        _ => menu.append(&item(app, "start", "Start Engine", true)?)?,
    }

    // Containers, grouped by Compose project.
    if state == Some(EngineState::Running) {
        menu.append(&PredefinedMenuItem::separator(app)?)?;
        if snap.containers.is_empty() {
            menu.append(&item(app, "none", "No containers", false)?)?;
        }
        for (project, cs) in group(&snap.containers) {
            let running = cs.iter().filter(|c| c.state == "running").count();
            let title = format!("{project} ({running}/{} running)", cs.len());
            let mut entries: Vec<MenuItem<Wry>> = Vec::new();
            for c in &cs {
                let dot = if c.state == "running" { "●" } else { "○" };
                entries.push(item(
                    app,
                    &format!("c:{}", c.name()),
                    &format!("{dot} {}  {}", c.name(), c.status),
                    false,
                )?);
                for p in c.tcp_ports() {
                    entries.push(item(
                        app,
                        &format!("open:{p}"),
                        &format!("    Open http://localhost:{p}"),
                        true,
                    )?);
                }
            }
            let refs: Vec<&dyn IsMenuItem<Wry>> =
                entries.iter().map(|e| e as &dyn IsMenuItem<Wry>).collect();
            let sub = Submenu::with_items(app, &title, true, &refs)?;
            menu.append(&sub)?;
        }
    }

    // Ports that could not be forwarded, Rosetta and update notices.
    if let Some(s) = &snap.status {
        let conflicts: Vec<_> = s.ports.iter().filter(|p| p.error.is_some()).collect();
        if !conflicts.is_empty() {
            menu.append(&PredefinedMenuItem::separator(app)?)?;
            for p in conflicts {
                menu.append(&item(
                    app,
                    &format!("conflict:{}", p.port),
                    &format!(
                        "⚠ {}: port {} is already in use on this Mac",
                        p.container_name, p.port
                    ),
                    false,
                )?)?;
            }
        }
        if !s.foreign_images.is_empty() {
            menu.append(&item(
                app,
                "rosetta",
                &format!(
                    "⚠ {} amd64 image(s) run through Rosetta (slower)",
                    s.foreign_images.len()
                ),
                false,
            )?)?;
        }
        if let Some(u) = &s.update {
            if let Some(v) = &u.staged_guest {
                let label = if u.security_restart_recommended {
                    format!("⚠ Restart engine to apply security update ({v})")
                } else {
                    format!("Guest update {v} ready — applies on next start")
                };
                menu.append(&item(
                    app,
                    "restart",
                    &label,
                    state == Some(EngineState::Running),
                )?)?;
            } else if let Some(v) = &u.available_app {
                menu.append(&item(
                    app,
                    "update",
                    &format!("Sparrowed {v} is available — Update…"),
                    true,
                )?)?;
            } else if let Some(v) = &u.available_guest {
                // Offered but not downloaded yet (automatic updates are off).
                menu.append(&item(
                    app,
                    "update",
                    &format!("Guest image {v} is available — Update…"),
                    true,
                )?)?;
            }
            if let Some(r) = &u.last_rollback {
                let short: String = r.chars().take(80).collect();
                menu.append(&item(
                    app,
                    "rollback-note",
                    &format!("Rolled back: {short}"),
                    false,
                )?)?;
            }
        }
    }

    menu.append(&PredefinedMenuItem::separator(app)?)?;
    if snap.daemon_running {
        if snap.checking_updates {
            menu.append(&item(app, "checking", "Checking for updates…", false)?)?;
        } else {
            menu.append(&item(app, "check-updates", "Check for Updates…", true)?)?;
            let info = snap.status.as_ref().and_then(|s| s.update.as_ref());
            if let Some(line) = update_check_line(info, snap.check_failure.as_deref()) {
                menu.append(&item(app, "update-result", &line, false)?)?;
            }
        }
    }
    menu.append(&item(app, "logs", "Open Logs", true)?)?;
    menu.append(&item(app, "quit", "Quit Menu Bar App", true)?)?;
    Ok((menu, live))
}

/// Ask the daemon to check for updates now. The daemon records the result in
/// the update info of `/v1/status` (offer, "up to date" or its error); an
/// `Err` here covers what it may not have recorded.
fn check_updates(paths: &Paths) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let resp = rt
        .block_on(http::request(
            &paths.daemon_socket(),
            Method::POST,
            "/v1/update/check",
            &[],
            None,
            UPDATE_CHECK_TIMEOUT,
        ))
        .map_err(|_| "sparrowed did not answer; try again".to_string())?;
    if resp.status.is_success() {
        return Ok(());
    }
    Err(resp
        .json::<ApiResult>()
        .ok()
        .and_then(|r| r.error)
        .unwrap_or_else(|| format!("sparrowed answered {}", resp.status)))
}

/// The daemon's `last_check`, if it is reachable.
fn last_check(paths: &Paths) -> Option<String> {
    fetch(paths).status?.update?.last_check
}

fn cli(paths: &Paths) -> std::path::PathBuf {
    paths.bin_dir().join("sparrowed")
}

/// Everything the menu shows except the live numbers, so the menu is rebuilt
/// only when its items change (rebuilding closes an open menu).
fn layout_key(snap: &Snapshot) -> String {
    format!(
        "{:?}|{}|{:?}|{:?}|{:?}",
        snap.daemon_running,
        snap.checking_updates,
        snap.check_failure,
        snap.status.as_ref().map(|s| (
            s.state,
            &s.docker_version,
            s.cpus,
            s.memory_mib,
            s.stats.is_some(),
            &s.ports,
            &s.update,
            &s.last_error,
            &s.foreign_images
        )),
        snap.containers
            .iter()
            .map(|c| (c.name(), c.state.clone(), c.status.clone()))
            .collect::<Vec<_>>()
    )
}

fn refresh(app: &AppHandle, paths: &Paths, shared: &Arc<Shared>) {
    let mut snap = fetch(paths);
    let handle = app.clone();
    let shared = shared.clone();
    // Decide and apply on the main thread, reading the shared flags there, so
    // a slow fetch from before a click cannot bring back an older menu.
    let _ = app.run_on_main_thread(move || {
        let Some(tray) = handle.tray_by_id(TRAY_ID) else {
            return;
        };
        snap.checking_updates = shared.checking_updates.load(Ordering::SeqCst);
        let daemon_last_check = snap
            .status
            .as_ref()
            .and_then(|s| s.update.as_ref())
            .and_then(|u| u.last_check.clone());
        if let Ok(mut f) = shared.check_failure.lock() {
            if f.as_ref().is_some_and(|(_, at)| *at != daemon_last_check) {
                *f = None;
            }
            snap.check_failure = f.as_ref().map(|(e, _)| e.clone());
        }
        let key = layout_key(&snap);
        let (Ok(mut layout), Ok(mut live)) = (shared.layout.lock(), shared.live.lock()) else {
            return;
        };
        if layout.as_deref() == Some(key.as_str()) {
            // Same items: update the live numbers in place.
            if let (Some(st), Some(l)) = (snap.status.as_ref(), live.as_mut()) {
                let text = usage_lines(st);
                if text != l.text {
                    if let Some(u) = &l.usage {
                        let _ = u.set_text(&text.0);
                    }
                    if let Some(d) = &l.disk {
                        let _ = d.set_text(&text.1);
                    }
                    l.text = text;
                }
            }
            return;
        }
        // Remember the layout only once its menu is built, so a failed build
        // is retried on the next refresh.
        if let Ok((menu, items)) = build_menu(&handle, &snap) {
            let _ = tray.set_menu(Some(menu));
            *live = Some(items);
            *layout = Some(key);
            let tip = match snap.status.as_ref().map(|s| s.state) {
                Some(s) => format!("Sparrowed — engine {s}"),
                None => "Sparrowed — daemon not running".into(),
            };
            let _ = tray.set_tooltip(Some(tip));
        }
    });
}

fn main() {
    let Ok(paths) = Paths::from_env() else {
        eprintln!("HOME is not set");
        std::process::exit(1);
    };
    let shared: Arc<Shared> = Arc::default();
    let paths2 = paths.clone();
    let shared2 = shared.clone();
    let app = tauri::Builder::default()
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let handle = app.handle().clone();
            let (menu, _) = build_menu(&handle, &Snapshot::default())?;
            let icon = Image::from_bytes(include_bytes!("../icons/tray.png"))?;
            let paths_ev = paths2.clone();
            let shared_ev = shared2.clone();
            TrayIconBuilder::with_id(TRAY_ID)
                .icon(icon)
                .icon_as_template(true)
                .tooltip("Sparrowed")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(move |app, ev| {
                    let id = ev.id.as_ref().to_string();
                    let paths = paths_ev.clone();
                    let shared = shared_ev.clone();
                    let app = app.clone();
                    std::thread::spawn(move || {
                        match id.as_str() {
                            "start" | "stop" | "restart" => {
                                let _ = Command::new(cli(&paths)).arg(&id).status();
                            }
                            "update" => {
                                let _ = Command::new(cli(&paths)).arg("update").status();
                            }
                            "check-updates" => {
                                if !shared.checking_updates.swap(true, Ordering::SeqCst) {
                                    if let Ok(mut f) = shared.check_failure.lock() {
                                        *f = None;
                                    }
                                    // Show "Checking for updates…" right away.
                                    refresh(&app, &paths, &shared);
                                    let before = last_check(&paths);
                                    if let Err(e) = check_updates(&paths) {
                                        if let Ok(mut f) = shared.check_failure.lock() {
                                            *f = Some((e, before));
                                        }
                                    }
                                    shared.checking_updates.store(false, Ordering::SeqCst);
                                }
                            }
                            "logs" => {
                                let _ = Command::new("/usr/bin/open")
                                    .args(["-a", "Console"])
                                    .arg(paths.daemon_log())
                                    .status();
                            }
                            "quit" => app.exit(0),
                            other => {
                                if let Some(port) = other.strip_prefix("open:") {
                                    let _ = Command::new("/usr/bin/open")
                                        .arg(format!("http://localhost:{port}"))
                                        .status();
                                }
                            }
                        }
                        if let Ok(mut l) = shared.layout.lock() {
                            *l = None;
                        }
                        refresh(&app, &paths, &shared);
                    });
                })
                .build(app)?;
            let paths_bg = paths2.clone();
            let shared_bg = shared2.clone();
            std::thread::spawn(move || loop {
                refresh(&handle, &paths_bg, &shared_bg);
                std::thread::sleep(REFRESH);
            });
            Ok(())
        })
        .build(tauri::generate_context!());
    let app = match app {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Sparrowed: {e}");
            std::process::exit(1);
        }
    };
    let _ = shared;
    let _ = paths;
    app.run(|_h, e| {
        if let RunEvent::ExitRequested { api, code, .. } = e {
            if code.is_none() {
                api.prevent_exit();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparrowed_proto::control::Stats;

    #[test]
    fn groups_by_compose_project() {
        let j = r#"[
          {"Names":["/compose-web-1"],"State":"running","Status":"Up 2 minutes","Labels":{"com.docker.compose.project":"compose"},"Ports":[{"PublicPort":8080,"Type":"tcp"},{"PublicPort":8080,"Type":"tcp"}]},
          {"Names":["/compose-db-1"],"State":"running","Status":"Up","Labels":{"com.docker.compose.project":"compose"},"Ports":[]},
          {"Names":["/lonely"],"State":"exited","Status":"Exited (0)","Labels":{},"Ports":[]}
        ]"#;
        let cs: Vec<Container> = serde_json::from_str(j).unwrap();
        let g = group(&cs);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].0, "compose");
        assert_eq!(g[0].1[0].name(), "compose-db-1");
        assert_eq!(g[0].1[1].tcp_ports(), vec![8080]);
        assert_eq!(g[1].0, "Other containers");
    }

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
    fn usage_lines_show_cpu_and_memory_in_use() {
        let (usage, disk) = usage_lines(&status(None));
        assert!(usage.starts_with("4 CPUs · "), "{usage}");
        assert!(disk.is_empty());

        let st = Stats {
            mem_total_kib: 4 << 20,
            mem_available_kib: 3 << 20,
            cpu_percent: Some(12.4),
            running_containers: 1,
            ..Stats::default()
        };
        let (usage, disk) = usage_lines(&status(Some(st.clone())));
        assert!(usage.starts_with("CPU 12% of 4 · Memory "), "{usage}");
        assert!(usage.contains(&format_size(1 << 30)), "1 GiB used: {usage}");
        assert!(disk.ends_with("1 container running"), "{disk}");

        let first_sample = Stats {
            cpu_percent: None,
            ..st
        };
        assert!(usage_lines(&status(Some(first_sample)))
            .0
            .starts_with("CPU … of 4"));
    }

    #[test]
    fn update_results_in_plain_words() {
        let mut u = UpdateInfo {
            channel: "stable".into(),
            current_guest: None,
            available_guest: None,
            available_app: None,
            staged_guest: None,
            previous_guest: None,
            security_restart_recommended: false,
            last_check: None,
            last_error: None,
            last_rollback: None,
        };
        assert_eq!(update_check_line(Some(&u), None), None, "never checked");
        u.last_check = Some("2026-12-06T10:00:00Z".into());
        assert_eq!(
            update_check_line(Some(&u), None).as_deref(),
            Some("✓ Sparrowed is up to date")
        );
        u.available_app = Some("0.2.0".into());
        assert_eq!(
            update_check_line(Some(&u), None),
            None,
            "the offer is shown instead"
        );
        u.last_error = Some(
            "download failed: https://downloads.sparrowed.com/stable/manifest.json: curl: (22) The requested URL returned error: 404".into(),
        );
        assert_eq!(
            update_check_line(Some(&u), None).as_deref(),
            Some("⚠ Update check failed: no release has been published yet")
        );
        assert_eq!(
            update_check_line(None, None),
            None,
            "daemon unreachable, nothing to say"
        );
        assert_eq!(
            update_check_line(Some(&u), Some("sparrowed did not answer; try again")).as_deref(),
            Some("⚠ Update check failed: sparrowed did not answer; try again"),
            "a failure the daemon did not record wins"
        );
        assert!(
            update_problem("download failed: x: curl: (6) Could not resolve host")
                .contains("can't reach")
        );
        assert!(
            update_problem(
                "download failed: x: curl: (60) SSL certificate problem: certificate has expired"
            )
            .contains("no secure connection"),
            "an expired TLS certificate is not an expired manifest"
        );
        assert!(
            update_problem("manifest expired at 2026-12-01T00:00:00Z; refusing")
                .contains("expired")
        );
        assert!(
            update_problem("manifest is issued in the future (x); check the Mac's clock")
                .contains("clock")
        );
        assert!(update_problem("manifest is signed with unknown key \"AB\"").contains("signature"));
        assert_eq!(update_problem(&"x".repeat(200)).len(), 70);
    }

    #[test]
    fn live_numbers_do_not_rebuild_the_menu() {
        let snap = |stats: Option<Stats>| Snapshot {
            daemon_running: true,
            status: Some(status(stats)),
            ..Snapshot::default()
        };
        let busy = Stats {
            cpu_percent: Some(80.0),
            mem_available_kib: 1 << 20,
            data_disk_used_bytes: 5 << 30,
            ..Stats::default()
        };
        let idle = Stats {
            cpu_percent: Some(1.0),
            mem_available_kib: 3 << 20,
            data_disk_used_bytes: 6 << 30,
            ..Stats::default()
        };
        let key = layout_key(&snap(Some(busy.clone())));
        assert_eq!(
            key,
            layout_key(&snap(Some(idle))),
            "only live numbers changed"
        );
        assert_ne!(
            key,
            layout_key(&snap(None)),
            "the disk line appears or goes"
        );
        let checking = Snapshot {
            checking_updates: true,
            ..snap(Some(busy.clone()))
        };
        assert_ne!(key, layout_key(&checking));
        let failed = Snapshot {
            check_failure: Some("x".into()),
            ..snap(Some(busy))
        };
        assert_ne!(key, layout_key(&failed));
    }
}
