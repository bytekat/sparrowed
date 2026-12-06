//! Sparrowed menu-bar app: engine state, start/stop, containers grouped by
//! Compose project, resource use and update notices.
//!
//! It is a thin client of `sparrowed-daemon` over IPC
//! (`~/.sparrowed/run/daemon.sock`): engine state from `/v1/status` and
//! containers from `/v1/containers`, which the daemon answers without
//! counting it as Docker activity and without booting a stopped VM.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyper::Method;
use serde::Deserialize;
use sparrowed_core::http;
use sparrowed_core::units::format_size;
use sparrowed_core::Paths;
use sparrowed_proto::ipc::{EngineState, Status};
use tauri::image::Image;
use tauri::menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, RunEvent, Wry};

const TRAY_ID: &str = "sparrowed";
const REFRESH: Duration = Duration::from_secs(3);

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
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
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

fn build_menu(app: &AppHandle, snap: &Snapshot) -> tauri::Result<Menu<Wry>> {
    let menu = Menu::new(app)?;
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
        let mut res = format!("{} CPUs · {} memory", s.cpus, format_size(s.memory_mib << 20));
        if let Some(st) = &s.stats {
            res = format!(
                "{} CPUs · {} of {} free · load {:.2} · disk {} used",
                s.cpus,
                format_size(st.mem_available_kib << 10),
                format_size(s.memory_mib << 20),
                st.load1,
                format_size(st.data_disk_used_bytes)
            );
        }
        menu.append(&item(app, "resources", &res, false)?)?;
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
                entries.push(item(app, &format!("c:{}", c.name()), &format!("{dot} {}  {}", c.name(), c.status), false)?);
                for p in c.tcp_ports() {
                    entries.push(item(app, &format!("open:{p}"), &format!("    Open http://localhost:{p}"), true)?);
                }
            }
            let refs: Vec<&dyn IsMenuItem<Wry>> = entries.iter().map(|e| e as &dyn IsMenuItem<Wry>).collect();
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
                    &format!("⚠ {}: port {} is already in use on this Mac", p.container_name, p.port),
                    false,
                )?)?;
            }
        }
        if !s.foreign_images.is_empty() {
            menu.append(&item(
                app,
                "rosetta",
                &format!("⚠ {} amd64 image(s) run through Rosetta (slower)", s.foreign_images.len()),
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
                menu.append(&item(app, "restart", &label, state == Some(EngineState::Running))?)?;
            } else if let Some(v) = &u.available_app {
                menu.append(&item(app, "update", &format!("Sparrowed {v} is available — Update…"), true)?)?;
            }
            if let Some(r) = &u.last_rollback {
                let short: String = r.chars().take(80).collect();
                menu.append(&item(app, "rollback-note", &format!("Rolled back: {short}"), false)?)?;
            }
        }
    }

    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&item(app, "logs", "Open Logs", true)?)?;
    menu.append(&item(app, "quit", "Quit Menu Bar App", true)?)?;
    Ok(menu)
}

fn cli(paths: &Paths) -> std::path::PathBuf {
    paths.bin_dir().join("sparrowed")
}

fn refresh(app: &AppHandle, paths: &Paths, last: &Arc<Mutex<Option<String>>>) {
    let snap = fetch(paths);
    // Rebuild only when something visible changed.
    let key = format!(
        "{:?}|{:?}|{:?}",
        snap.daemon_running,
        snap.status.as_ref().map(|s| (
            s.state,
            &s.docker_version,
            s.stats.as_ref().map(|st| (st.mem_available_kib >> 14, st.running_containers, (st.load1 * 10.0) as i64)),
            &s.ports,
            &s.update,
            &s.last_error,
            &s.foreign_images
        )),
        snap.containers.iter().map(|c| (c.name(), c.state.clone(), c.status.clone())).collect::<Vec<_>>()
    );
    if let Ok(mut l) = last.lock() {
        if l.as_deref() == Some(key.as_str()) {
            return;
        }
        *l = Some(key);
    }
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let (Ok(menu), Some(tray)) = (build_menu(&handle, &snap), handle.tray_by_id(TRAY_ID)) {
            let _ = tray.set_menu(Some(menu));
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
    let last: Arc<Mutex<Option<String>>> = Arc::default();
    let paths2 = paths.clone();
    let last2 = last.clone();
    let app = tauri::Builder::default()
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let handle = app.handle().clone();
            let menu = build_menu(&handle, &Snapshot::default())?;
            let icon = Image::from_bytes(include_bytes!("../icons/tray.png"))?;
            let paths_ev = paths2.clone();
            let last_ev = last2.clone();
            TrayIconBuilder::with_id(TRAY_ID)
                .icon(icon)
                .icon_as_template(true)
                .tooltip("Sparrowed")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(move |app, ev| {
                    let id = ev.id.as_ref().to_string();
                    let paths = paths_ev.clone();
                    let last = last_ev.clone();
                    let app = app.clone();
                    std::thread::spawn(move || {
                        match id.as_str() {
                            "start" | "stop" | "restart" => {
                                let _ = Command::new(cli(&paths)).arg(&id).status();
                            }
                            "update" => {
                                let _ = Command::new(cli(&paths)).arg("update").status();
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
                        if let Ok(mut l) = last.lock() {
                            *l = None;
                        }
                        refresh(&app, &paths, &last);
                    });
                })
                .build(app)?;
            let paths_bg = paths2.clone();
            let last_bg = last2.clone();
            std::thread::spawn(move || loop {
                refresh(&handle, &paths_bg, &last_bg);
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
    let _ = last;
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
}
