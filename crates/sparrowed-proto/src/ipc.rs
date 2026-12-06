//! CLI / menu-bar app <-> `sparrowed-daemon` API: HTTP/1.1 + JSON over
//! `~/.sparrowed/run/daemon.sock`, versioned under `/v1`.

use serde::{Deserialize, Serialize};

pub const API_PREFIX: &str = "/v1";

/// Engine lifecycle state as reported by `GET /v1/status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    Stopped,
    Starting,
    Running,
    Stopping,
    Error,
}

impl std::fmt::Display for EngineState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            EngineState::Stopped => "stopped",
            EngineState::Starting => "starting",
            EngineState::Running => "running",
            EngineState::Stopping => "stopping",
            EngineState::Error => "error",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub state: EngineState,
    pub daemon_version: String,
    pub guest_version: Option<String>,
    pub docker_version: Option<String>,
    pub cpus: u32,
    pub memory_mib: u64,
    /// Wall-clock milliseconds of the last cold start (power-on to Docker ready).
    pub last_boot_ms: Option<u64>,
    pub uptime_secs: Option<u64>,
    pub docker_socket: String,
    pub last_error: Option<String>,
    pub ports: Vec<ForwardedPort>,
    pub update: Option<UpdateInfo>,
    pub stats: Option<crate::control::Stats>,
    /// Active Docker API connections through the proxy.
    pub api_connections: u32,
    /// Recently pulled images that are not linux/arm64 (run via Rosetta).
    #[serde(default)]
    pub foreign_images: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardedPort {
    pub proto: crate::control::PortProto,
    pub host_ip: String,
    pub port: u16,
    pub container_name: String,
    pub container_id: String,
    /// `None` when the forward is active; otherwise why it is not.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub channel: String,
    pub current_guest: Option<String>,
    pub available_guest: Option<String>,
    pub available_app: Option<String>,
    /// A downloaded guest image will be used on the next VM start.
    pub staged_guest: Option<String>,
    pub previous_guest: Option<String>,
    pub security_restart_recommended: bool,
    pub last_check: Option<String>,
    pub last_error: Option<String>,
    pub last_rollback: Option<String>,
}

/// Generic `{ "ok": true }` / `{ "error": "..." }` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ApiResult {
    pub fn ok() -> Self {
        Self {
            ok: true,
            error: None,
            message: None,
        }
    }
    pub fn ok_msg(msg: impl Into<String>) -> Self {
        Self {
            ok: true,
            error: None,
            message: Some(msg.into()),
        }
    }
    pub fn err(e: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(e.into()),
            message: None,
        }
    }
}

/// `PATCH /v1/config` body: dotted key and its new value (as typed on the
/// command line). `value: None` removes the key so its default applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigPatch {
    pub key: String,
    #[serde(default)]
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetRequest {
    /// Must be `true`; the daemon refuses to wipe the data disk otherwise.
    pub confirm_wipe_data: bool,
}

/// `POST /v1/repair-disk` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairDiskRequest {
    /// Must be `true`: the repair stops the engine and changes the data disk
    /// (after keeping an APFS clone of it).
    pub confirm: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_state_is_snake_case() {
        assert_eq!(
            serde_json::to_string(&EngineState::Running).unwrap(),
            "\"running\""
        );
        assert_eq!(EngineState::Stopping.to_string(), "stopping");
    }

    #[test]
    fn api_result_omits_empty_fields() {
        assert_eq!(
            serde_json::to_string(&ApiResult::ok()).unwrap(),
            "{\"ok\":true}"
        );
        let e: ApiResult = serde_json::from_str("{\"ok\":false,\"error\":\"x\"}").unwrap();
        assert_eq!(e, ApiResult::err("x"));
    }
}
