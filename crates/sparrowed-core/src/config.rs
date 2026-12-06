//! `~/.sparrowed/config.toml`: every key is optional. Missing keys get
//! defaults sized for the Mac we run on (see the "Optimized defaults" table in
//! `docs/ARCHITECTURE.md`).
//!
//! ```toml
//! [vm]
//! cpus = 4
//! memory = "3GiB"
//! start = "on-demand"      # or "manual"
//! idle_stop = "15m"        # "0" disables
//! disk_max = "64GiB"
//! rosetta = true
//!
//! [network]
//! expose_to_lan = false
//!
//! [files]
//! shares = ["~", "/private/tmp", "/private/var/folders"]
//!
//! [update]
//! auto = true
//! channel = "stable"
//! url = "https://downloads.sparrowed.com"
//! check_interval = "24h"
//!
//! [log]
//! level = "info"
//! ```

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::host::HostInfo;
use crate::units::{format_duration, format_size, parse_duration, parse_size, UnitError};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// Raw file contents; every field optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    #[serde(default)]
    pub vm: VmFile,
    #[serde(default)]
    pub network: NetworkFile,
    #[serde(default)]
    pub files: FilesFile,
    #[serde(default)]
    pub update: UpdateFile,
    #[serde(default)]
    pub log: LogFile,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VmFile {
    pub cpus: Option<u32>,
    pub memory: Option<String>,
    pub start: Option<StartMode>,
    pub idle_stop: Option<String>,
    pub disk_max: Option<String>,
    pub rosetta: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkFile {
    pub expose_to_lan: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilesFile {
    pub shares: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateFile {
    pub auto: Option<bool>,
    pub channel: Option<String>,
    pub url: Option<String>,
    pub check_interval: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogFile {
    pub level: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StartMode {
    /// The first Docker API call boots the VM.
    OnDemand,
    /// Only `sparrowed start` (or the app) boots the VM.
    Manual,
}

/// Fully resolved configuration.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Config {
    pub vm: VmConfig,
    pub network: NetworkConfig,
    pub files: FilesConfig,
    pub update: UpdateConfig,
    pub log_level: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VmConfig {
    pub cpus: u32,
    pub memory_bytes: u64,
    pub start: StartMode,
    pub idle_stop: Duration,
    pub disk_max_bytes: u64,
    pub rosetta: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NetworkConfig {
    pub expose_to_lan: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FilesConfig {
    /// Absolute host paths shared into the guest at the same path.
    pub shares: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpdateConfig {
    pub auto: bool,
    pub channel: String,
    pub url: String,
    pub check_interval: Duration,
}

/// Default update base URL: the R2 bucket behind our own domain (see "Custom
/// domain for R2" in the open decisions table). Every installed version keeps
/// checking this address, so it never names a hosting provider: R2 can be
/// swapped for a redirect without touching installs. No trailing slash; the
/// channel path is appended by the daemon.
pub const DEFAULT_UPDATE_URL: &str = "https://downloads.sparrowed.com";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("parsing {path}: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("{key}: {source}")]
    Unit { key: String, source: UnitError },
    #[error("{key}: {msg}")]
    Invalid { key: String, msg: String },
    #[error("unknown config key {0:?} (see `sparrowed config show`)")]
    UnknownKey(String),
}

/// Defaults from the "Optimized defaults" table.
pub fn default_cpus(host: &HostInfo) -> u32 {
    (host.cpus / 2).clamp(1, 4)
}

/// 37.5% of RAM, clamped to 2–8 GiB, rounded down to 256 MiB.
pub fn default_memory(host: &HostInfo) -> u64 {
    let m = (host.memory_bytes / 8 * 3).clamp(2 * GIB, 8 * GIB);
    m / (256 * MIB) * (256 * MIB)
}

pub fn default_shares() -> Vec<String> {
    vec![
        "~".to_string(),
        "/private/tmp".to_string(),
        "/private/var/folders".to_string(),
    ]
}

impl ConfigFile {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(s) => Self::parse(&s, path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    pub fn parse(s: &str, path: &Path) -> Result<Self, ConfigError> {
        toml::from_str(s).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })
    }

    pub fn resolve(&self, host: &HostInfo) -> Result<Config, ConfigError> {
        let unit = |key: &str| {
            let key = key.to_string();
            move |source| ConfigError::Unit { key, source }
        };
        let cpus = self.vm.cpus.unwrap_or_else(|| default_cpus(host));
        if cpus == 0 || cpus > host.cpus {
            return Err(ConfigError::Invalid {
                key: "vm.cpus".into(),
                msg: format!("must be between 1 and {}", host.cpus),
            });
        }
        let memory_bytes = match &self.vm.memory {
            Some(m) => parse_size(m).map_err(unit("vm.memory"))?,
            None => default_memory(host),
        };
        let memory_bytes = memory_bytes / MIB * MIB;
        if memory_bytes < 512 * MIB || memory_bytes > host.memory_bytes / 4 * 3 {
            return Err(ConfigError::Invalid {
                key: "vm.memory".into(),
                msg: format!(
                    "must be between 512MiB and 75% of RAM ({})",
                    format_size(host.memory_bytes / 4 * 3 / MIB * MIB)
                ),
            });
        }
        let idle_stop = match &self.vm.idle_stop {
            Some(d) => parse_duration(d).map_err(unit("vm.idle_stop"))?,
            None => Duration::from_secs(15 * 60),
        };
        let disk_max_bytes = match &self.vm.disk_max {
            Some(d) => parse_size(d).map_err(unit("vm.disk_max"))?,
            None => 64 * GIB,
        };
        if disk_max_bytes < 4 * GIB {
            return Err(ConfigError::Invalid {
                key: "vm.disk_max".into(),
                msg: "must be at least 4GiB".into(),
            });
        }
        let raw_shares = self.files.shares.clone().unwrap_or_else(default_shares);
        let mut shares = Vec::new();
        for s in raw_shares {
            let p = crate::paths::expand_tilde(&s).map_err(|e| ConfigError::Invalid {
                key: "files.shares".into(),
                msg: e.to_string(),
            })?;
            if !p.is_absolute() {
                return Err(ConfigError::Invalid {
                    key: "files.shares".into(),
                    msg: format!("{s:?} must be absolute or start with ~"),
                });
            }
            if p == Path::new("/") {
                return Err(ConfigError::Invalid {
                    key: "files.shares".into(),
                    msg: "sharing / is not allowed".into(),
                });
            }
            if !shares.contains(&p) {
                shares.push(p);
            }
        }
        let check_interval = match &self.update.check_interval {
            Some(d) => parse_duration(d).map_err(unit("update.check_interval"))?,
            None => Duration::from_secs(24 * 3600),
        };
        const MAX_INTERVAL: Duration = Duration::from_secs(30 * 86400);
        for (key, d) in [
            ("vm.idle_stop", idle_stop),
            ("update.check_interval", check_interval),
        ] {
            if d > MAX_INTERVAL {
                return Err(ConfigError::Invalid {
                    key: key.into(),
                    msg: "must be at most 30d".into(),
                });
            }
        }
        let channel = self
            .update
            .channel
            .clone()
            .unwrap_or_else(|| "stable".into());
        if !matches!(channel.as_str(), "stable" | "beta") {
            return Err(ConfigError::Invalid {
                key: "update.channel".into(),
                msg: "must be \"stable\" or \"beta\"".into(),
            });
        }
        let log_level = self.log.level.clone().unwrap_or_else(|| "info".into());
        if !matches!(
            log_level.as_str(),
            "error" | "warn" | "info" | "debug" | "trace"
        ) {
            return Err(ConfigError::Invalid {
                key: "log.level".into(),
                msg: "must be one of error, warn, info, debug, trace".into(),
            });
        }
        Ok(Config {
            vm: VmConfig {
                cpus,
                memory_bytes,
                start: self.vm.start.unwrap_or(StartMode::OnDemand),
                idle_stop,
                disk_max_bytes,
                rosetta: self.vm.rosetta.unwrap_or(true),
            },
            network: NetworkConfig {
                expose_to_lan: self.network.expose_to_lan.unwrap_or(false),
            },
            files: FilesConfig { shares },
            update: UpdateConfig {
                auto: self.update.auto.unwrap_or(true),
                channel,
                url: self
                    .update
                    .url
                    .clone()
                    .unwrap_or_else(|| DEFAULT_UPDATE_URL.into()),
                check_interval,
            },
            log_level,
        })
    }

    /// Set one dotted key from a string value (`sparrowed config set`).
    /// Validation happens in [`ConfigFile::resolve`]; callers should resolve
    /// before saving.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), ConfigError> {
        let invalid = |msg: &str| ConfigError::Invalid {
            key: key.to_string(),
            msg: msg.to_string(),
        };
        if value.trim().is_empty() {
            return Err(invalid(
                "empty value; use `sparrowed config unset` to restore the default",
            ));
        }
        let boolean = |v: &str| match v {
            "true" | "yes" | "on" => Ok(true),
            "false" | "no" | "off" => Ok(false),
            _ => Err(invalid("expected true or false")),
        };
        match key {
            "vm.cpus" => {
                self.vm.cpus = Some(value.parse().map_err(|_| invalid("expected a number"))?)
            }
            "vm.memory" => self.vm.memory = Some(value.to_string()),
            "vm.start" => {
                self.vm.start = Some(match value {
                    "on-demand" => StartMode::OnDemand,
                    "manual" => StartMode::Manual,
                    _ => return Err(invalid("expected on-demand or manual")),
                })
            }
            "vm.idle_stop" => self.vm.idle_stop = Some(value.to_string()),
            "vm.disk_max" => self.vm.disk_max = Some(value.to_string()),
            "vm.rosetta" => self.vm.rosetta = Some(boolean(value)?),
            "network.expose_to_lan" => self.network.expose_to_lan = Some(boolean(value)?),
            "files.shares" => {
                // "none" shares nothing (an explicit empty list).
                let list: Vec<String> = if value.trim() == "none" {
                    Vec::new()
                } else {
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect()
                };
                if list.is_empty() && value.trim() != "none" {
                    return Err(invalid(
                        "give a comma-separated list, or \"none\" to share nothing",
                    ));
                }
                self.files.shares = Some(list)
            }
            "update.auto" => self.update.auto = Some(boolean(value)?),
            "update.channel" => self.update.channel = Some(value.to_string()),
            "update.url" => self.update.url = Some(value.to_string()),
            "update.check_interval" => self.update.check_interval = Some(value.to_string()),
            "log.level" => self.log.level = Some(value.to_string()),
            _ => return Err(ConfigError::UnknownKey(key.to_string())),
        }
        Ok(())
    }

    /// Remove a key so its default applies again.
    pub fn unset(&mut self, key: &str) -> Result<(), ConfigError> {
        match key {
            "vm.cpus" => self.vm.cpus = None,
            "vm.memory" => self.vm.memory = None,
            "vm.start" => self.vm.start = None,
            "vm.idle_stop" => self.vm.idle_stop = None,
            "vm.disk_max" => self.vm.disk_max = None,
            "vm.rosetta" => self.vm.rosetta = None,
            "network.expose_to_lan" => self.network.expose_to_lan = None,
            "files.shares" => self.files.shares = None,
            "update.auto" => self.update.auto = None,
            "update.channel" => self.update.channel = None,
            "update.url" => self.update.url = None,
            "update.check_interval" => self.update.check_interval = None,
            "log.level" => self.log.level = None,
            _ => return Err(ConfigError::UnknownKey(key.to_string())),
        }
        Ok(())
    }

    /// Atomically write the file (temp file + rename).
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let io = |source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        };
        let body = toml::to_string_pretty(self).map_err(|e| ConfigError::Invalid {
            key: "<file>".into(),
            msg: e.to_string(),
        })?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, body).map_err(io)?;
        std::fs::rename(&tmp, path).map_err(io)
    }
}

impl Config {
    /// Render the resolved config as `key = value` lines.
    pub fn display_lines(&self) -> Vec<(String, String)> {
        vec![
            ("vm.cpus".into(), self.vm.cpus.to_string()),
            ("vm.memory".into(), format_size(self.vm.memory_bytes)),
            (
                "vm.start".into(),
                match self.vm.start {
                    StartMode::OnDemand => "on-demand".into(),
                    StartMode::Manual => "manual".into(),
                },
            ),
            ("vm.idle_stop".into(), format_duration(self.vm.idle_stop)),
            ("vm.disk_max".into(), format_size(self.vm.disk_max_bytes)),
            ("vm.rosetta".into(), self.vm.rosetta.to_string()),
            (
                "network.expose_to_lan".into(),
                self.network.expose_to_lan.to_string(),
            ),
            (
                "files.shares".into(),
                self.files
                    .shares
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            ("update.auto".into(), self.update.auto.to_string()),
            ("update.channel".into(), self.update.channel.clone()),
            ("update.url".into(), self.update.url.clone()),
            (
                "update.check_interval".into(),
                format_duration(self.update.check_interval),
            ),
            ("log.level".into(), self.log_level.clone()),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M1_8GB: HostInfo = HostInfo {
        memory_bytes: 8 * GIB,
        cpus: 8,
    };

    #[test]
    fn defaults_on_reference_mac() {
        let c = ConfigFile::default().resolve(&M1_8GB).unwrap();
        assert_eq!(c.vm.cpus, 4);
        assert_eq!(c.vm.memory_bytes, 3 * GIB);
        assert_eq!(c.vm.start, StartMode::OnDemand);
        assert_eq!(c.vm.idle_stop, Duration::from_secs(900));
        assert_eq!(c.vm.disk_max_bytes, 64 * GIB);
        assert!(c.vm.rosetta);
        assert!(!c.network.expose_to_lan);
        assert_eq!(c.update.channel, "stable");
        assert_eq!(c.files.shares.len(), 3);
        assert!(c.files.shares.iter().all(|p| p.is_absolute()));
    }

    #[test]
    fn defaults_scale_with_host() {
        let small = HostInfo {
            memory_bytes: 4 * GIB,
            cpus: 2,
        };
        let c = ConfigFile::default().resolve(&small).unwrap();
        assert_eq!(c.vm.cpus, 1);
        assert_eq!(c.vm.memory_bytes, 2 * GIB, "clamped up to 2 GiB");
        let big = HostInfo {
            memory_bytes: 64 * GIB,
            cpus: 12,
        };
        let c = ConfigFile::default().resolve(&big).unwrap();
        assert_eq!(c.vm.cpus, 4);
        assert_eq!(c.vm.memory_bytes, 8 * GIB, "clamped down to 8 GiB");
        let m16 = HostInfo {
            memory_bytes: 16 * GIB,
            cpus: 8,
        };
        assert_eq!(default_memory(&m16), 6 * GIB);
    }

    #[test]
    fn parses_full_file() {
        let s = r#"
            [vm]
            cpus = 2
            memory = "2GiB"
            start = "manual"
            idle_stop = "1m"
            [network]
            expose_to_lan = true
            [files]
            shares = ["~/code", "/Volumes/work"]
            [update]
            channel = "beta"
        "#;
        let c = ConfigFile::parse(s, Path::new("t"))
            .unwrap()
            .resolve(&M1_8GB)
            .unwrap();
        assert_eq!(c.vm.cpus, 2);
        assert_eq!(c.vm.memory_bytes, 2 * GIB);
        assert_eq!(c.vm.start, StartMode::Manual);
        assert_eq!(c.vm.idle_stop, Duration::from_secs(60));
        assert!(c.network.expose_to_lan);
        assert_eq!(c.files.shares[1], PathBuf::from("/Volumes/work"));
        assert_eq!(c.update.channel, "beta");
    }

    #[test]
    fn rejects_bad_values() {
        let bad = [
            "[vm]\ncpus = 0",
            "[vm]\ncpus = 64",
            "[vm]\nmemory = \"100MiB\"",
            "[vm]\nmemory = \"7GiB\"",
            "[vm]\nidle_stop = \"soon\"",
            "[vm]\nidle_stop = \"400d\"",
            "[update]\ncheck_interval = \"18446744073709551615s\"",
            "[files]\nshares = [\"/\"]",
            "[files]\nshares = [\"relative/dir\"]",
            "[update]\nchannel = \"nightly\"",
            "[log]\nlevel = \"loud\"",
        ];
        for s in bad {
            let f = ConfigFile::parse(s, Path::new("t")).unwrap();
            assert!(f.resolve(&M1_8GB).is_err(), "accepted {s:?}");
        }
        assert!(ConfigFile::parse("[vm]\ncpu = 2", Path::new("t")).is_err());
        assert!(ConfigFile::parse("[gpu]\non = true", Path::new("t")).is_err());
    }

    #[test]
    fn set_unset_save_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        let mut f = ConfigFile::load(&path).unwrap();
        assert_eq!(f, ConfigFile::default());
        f.set("vm.memory", "2GiB").unwrap();
        f.set("vm.idle_stop", "1m").unwrap();
        f.set("network.expose_to_lan", "true").unwrap();
        f.set("files.shares", "~/code, /tmp/x").unwrap();
        assert!(f.set("vm.gpu", "1").is_err());
        assert!(f.set("vm.rosetta", "maybe").is_err());
        assert!(
            f.set("files.shares", "").is_err(),
            "empty set must not silently unset"
        );
        assert!(f.set("update.url", "  ").is_err());
        let mut none = ConfigFile::default();
        none.set("files.shares", "none").unwrap();
        assert!(none.resolve(&M1_8GB).unwrap().files.shares.is_empty());
        f.save(&path).unwrap();
        let g = ConfigFile::load(&path).unwrap();
        assert_eq!(f, g);
        let mut g = g;
        g.unset("vm.memory").unwrap();
        assert_eq!(g.resolve(&M1_8GB).unwrap().vm.memory_bytes, 3 * GIB);
    }
}
