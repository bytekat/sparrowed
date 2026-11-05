//! A/B guest image slots under `~/.sparrowed/images/`:
//!
//! ```text
//! images/<version>/        Image, initramfs, root.erofs, manifest.json
//! images/current  -> <version>     active slot
//! images/previous -> <version>     rollback slot
//! images/state.json                staged / pending / failed bookkeeping
//! ```
//!
//! A downloaded update is *staged*; the next VM start switches `current` to
//! it and remembers the old slot as *pending verification*. If Docker does
//! not come up, the daemon calls [`Slots::boot_failed`], which switches back
//! and records the failed version so it is not retried. The data disk is
//! never touched.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::UpdateError;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SlotState {
    /// Verified slot waiting for the next VM start.
    #[serde(default)]
    pub staged: Option<String>,
    /// Slot booted for the first time; `previous` is where to roll back to.
    #[serde(default)]
    pub pending: Option<Pending>,
    /// Versions that failed to boot and must not be retried.
    #[serde(default)]
    pub failed: Vec<String>,
    /// Versions the user rolled back from; not offered again (only a newer
    /// release replaces them).
    #[serde(default)]
    pub skipped: Vec<String>,
    /// Human-readable note about the last automatic rollback.
    #[serde(default)]
    pub last_rollback: Option<String>,
    /// Security note for the staged update (prompt the user to restart).
    #[serde(default)]
    pub staged_security: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub version: String,
    pub previous: Option<String>,
}

pub struct Slots {
    dir: PathBuf,
}

/// Result of [`Slots::boot_failed`].
#[derive(Debug, PartialEq)]
pub enum FailOutcome {
    /// Switched back to this version; boot it.
    RolledBack { to: String, failed: String },
    /// Nothing to roll back to.
    NoRollback,
}

impl Slots {
    pub fn new(images_dir: impl Into<PathBuf>) -> Slots {
        Slots {
            dir: images_dir.into(),
        }
    }

    fn state_path(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    pub fn state(&self) -> SlotState {
        std::fs::read(self.state_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self, st: &SlotState) -> Result<(), UpdateError> {
        let tmp = self.dir.join("state.json.tmp");
        let body = serde_json::to_vec_pretty(st).map_err(|e| UpdateError::Slot(e.to_string()))?;
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, self.state_path())?;
        Ok(())
    }

    pub fn slot_dir(&self, version: &str) -> PathBuf {
        self.dir.join(version)
    }

    fn link(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn read_link(&self, name: &str) -> Option<String> {
        std::fs::read_link(self.link(name))
            .ok()
            .and_then(|t| t.file_name().map(|n| n.to_string_lossy().into_owned()))
    }

    /// Atomically point `name` at `version` (or remove it).
    fn set_link(&self, name: &str, version: Option<&str>) -> Result<(), UpdateError> {
        let link = self.link(name);
        match version {
            None => {
                let _ = std::fs::remove_file(&link);
            }
            Some(v) => {
                let tmp = self.dir.join(format!(".{name}.tmp"));
                let _ = std::fs::remove_file(&tmp);
                std::os::unix::fs::symlink(v, &tmp)?;
                std::fs::rename(&tmp, &link)?;
            }
        }
        Ok(())
    }

    pub fn current(&self) -> Option<String> {
        self.read_link("current")
    }

    pub fn previous(&self) -> Option<String> {
        self.read_link("previous")
    }

    /// Install a verified, unpacked image directory as slot `version` and
    /// stage it for the next start.
    pub fn stage(&self, version: &str, unpacked: &Path, security: bool) -> Result<(), UpdateError> {
        let mut st = self.state();
        if st.failed.iter().any(|f| f == version) {
            return Err(UpdateError::Slot(format!(
                "guest {version} failed to boot before; not staging it again"
            )));
        }
        if st.skipped.iter().any(|f| f == version) {
            return Err(UpdateError::Slot(format!(
                "guest {version} was rolled back by the user; waiting for a newer release"
            )));
        }
        if let Some(staged) = &st.staged {
            if crate::manifest::parse_version(version)? < crate::manifest::parse_version(staged)? {
                return Err(UpdateError::Slot(format!(
                    "refusing to replace staged guest {staged} with older {version}"
                )));
            }
        }
        let dest = self.slot_dir(version);
        if Some(version) == self.current().as_deref() {
            return Err(UpdateError::Slot(format!(
                "guest {version} is already active"
            )));
        }
        if dest.exists() {
            std::fs::remove_dir_all(&dest)?;
        }
        std::fs::rename(unpacked, &dest)?;
        st.staged = Some(version.to_string());
        st.staged_security = security;
        self.save(&st)
    }

    /// Called right before the VM boots: apply a staged slot. Returns the
    /// directory to boot.
    pub fn prepare_boot(&self) -> Result<PathBuf, UpdateError> {
        let mut st = self.state();
        if let Some(v) = st.staged.take() {
            if self.slot_dir(&v).is_dir() {
                let old = self.current();
                if let Some(o) = &old {
                    self.set_link("previous", Some(o))?;
                }
                self.set_link("current", Some(&v))?;
                st.pending = Some(Pending {
                    version: v,
                    previous: old,
                });
                st.staged_security = false;
            }
            self.save(&st)?;
        }
        match self.current() {
            Some(v) => Ok(self.slot_dir(&v)),
            None => Err(UpdateError::Slot(
                "no guest image installed (images/current is missing)".into(),
            )),
        }
    }

    pub fn boot_succeeded(&self) -> Result<(), UpdateError> {
        let mut st = self.state();
        if st.pending.take().is_some() {
            self.save(&st)?;
        }
        Ok(())
    }

    /// The VM did not get to Docker-ready. Roll back if the slot was new.
    pub fn boot_failed(&self, reason: &str) -> Result<FailOutcome, UpdateError> {
        let mut st = self.state();
        let Some(p) = st.pending.take() else {
            return Ok(FailOutcome::NoRollback);
        };
        let Some(prev) = p.previous.clone() else {
            self.save(&st)?;
            return Ok(FailOutcome::NoRollback);
        };
        self.set_link("current", Some(&prev))?;
        self.set_link("previous", None)?;
        if !st.failed.contains(&p.version) {
            st.failed.push(p.version.clone());
        }
        st.last_rollback = Some(format!(
            "guest {} failed to start ({reason}); rolled back to {prev}",
            p.version
        ));
        self.save(&st)?;
        Ok(FailOutcome::RolledBack {
            to: prev,
            failed: p.version,
        })
    }

    /// `sparrowed rollback`: make the previous slot current again (takes
    /// effect at the next VM start).
    pub fn rollback(&self) -> Result<String, UpdateError> {
        let prev = self.previous().ok_or_else(|| {
            UpdateError::Slot("there is no previous guest image to roll back to".into())
        })?;
        let cur = self.current();
        self.set_link("current", Some(&prev))?;
        self.set_link("previous", cur.as_deref())?;
        let mut st = self.state();
        st.staged = None;
        st.pending = None;
        if let Some(c) = &cur {
            if !st.skipped.contains(c) {
                st.skipped.push(c.clone());
            }
        }
        self.save(&st)?;
        Ok(match cur {
            Some(c) => format!("switched guest image {c} -> {prev}; restart the engine to use it"),
            None => format!("switched to guest image {prev}"),
        })
    }

    /// Versions that must not be offered: failed to boot or rolled back.
    pub fn blocked(&self) -> Vec<String> {
        let st = self.state();
        st.failed.into_iter().chain(st.skipped).collect()
    }

    pub fn take_rollback_notice(&self) -> Option<String> {
        let st = self.state();
        st.last_rollback
    }

    /// Delete slot directories that are neither current, previous nor staged.
    pub fn gc(&self) -> Result<Vec<String>, UpdateError> {
        let st = self.state();
        let keep: Vec<String> = [self.current(), self.previous(), st.staged.clone()]
            .into_iter()
            .flatten()
            .collect();
        let mut removed = Vec::new();
        for e in std::fs::read_dir(&self.dir)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            let ft = e.file_type()?;
            if ft.is_dir() && !name.starts_with('.') && !keep.contains(&name) {
                std::fs::remove_dir_all(e.path())?;
                removed.push(name);
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_slot(dir: &Path, v: &str) -> PathBuf {
        let p = dir.join(format!("unpacked-{v}"));
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("Image"), v).unwrap();
        p
    }

    fn setup() -> (tempfile::TempDir, Slots) {
        let tmp = tempfile::tempdir().unwrap();
        let s = Slots::new(tmp.path().join("images"));
        std::fs::create_dir_all(tmp.path().join("images/2026.11.1")).unwrap();
        std::os::unix::fs::symlink("2026.11.1", tmp.path().join("images/current")).unwrap();
        (tmp, s)
    }

    #[test]
    fn stage_then_boot_switches_slots() {
        let (tmp, s) = setup();
        s.stage("2026.11.2", &make_slot(tmp.path(), "2026.11.2"), false)
            .unwrap();
        assert_eq!(
            s.current().as_deref(),
            Some("2026.11.1"),
            "staging does not switch yet"
        );
        let dir = s.prepare_boot().unwrap();
        assert!(dir.ends_with("2026.11.2"));
        assert_eq!(s.previous().as_deref(), Some("2026.11.1"));
        assert!(s.state().pending.is_some());
        s.boot_succeeded().unwrap();
        assert!(s.state().pending.is_none());
        assert_eq!(
            s.boot_failed("late").unwrap(),
            FailOutcome::NoRollback,
            "verified slots stay"
        );
    }

    #[test]
    fn failed_boot_rolls_back_and_is_not_retried() {
        let (tmp, s) = setup();
        s.stage("2026.11.3", &make_slot(tmp.path(), "2026.11.3"), true)
            .unwrap();
        s.prepare_boot().unwrap();
        let out = s.boot_failed("Docker not ready within 30s").unwrap();
        assert_eq!(
            out,
            FailOutcome::RolledBack {
                to: "2026.11.1".into(),
                failed: "2026.11.3".into()
            }
        );
        assert_eq!(s.current().as_deref(), Some("2026.11.1"));
        let note = s.take_rollback_notice().unwrap();
        assert!(note.contains("2026.11.3 failed to start"), "{note}");
        let again = s.stage("2026.11.3", &make_slot(tmp.path(), "2026.11.3b"), false);
        assert!(
            again.is_err(),
            "a version that failed to boot is never staged again"
        );
    }

    #[test]
    fn manual_rollback_swaps_slots() {
        let (tmp, s) = setup();
        assert!(s.rollback().is_err(), "nothing to roll back to");
        s.stage("2026.11.2", &make_slot(tmp.path(), "2026.11.2"), false)
            .unwrap();
        s.prepare_boot().unwrap();
        s.boot_succeeded().unwrap();
        let msg = s.rollback().unwrap();
        assert!(msg.contains("2026.11.2 -> 2026.11.1"), "{msg}");
        assert_eq!(s.current().as_deref(), Some("2026.11.1"));
        assert_eq!(s.previous().as_deref(), Some("2026.11.2"));
        assert!(s.blocked().contains(&"2026.11.2".to_string()));
        let again = s.stage("2026.11.2", &make_slot(tmp.path(), "2026.11.2b"), false);
        assert!(
            again.is_err(),
            "rolled-back version is not re-staged by auto update"
        );
    }

    #[test]
    fn older_offer_cannot_replace_a_staged_update() {
        let (tmp, s) = setup();
        s.stage("2026.11.5", &make_slot(tmp.path(), "2026.11.5"), true)
            .unwrap();
        let r = s.stage("2026.11.4", &make_slot(tmp.path(), "2026.11.4"), false);
        assert!(r.is_err());
        assert_eq!(s.state().staged.as_deref(), Some("2026.11.5"));
    }

    #[test]
    fn gc_keeps_current_previous_and_staged() {
        let (tmp, s) = setup();
        for v in ["2026.10.1", "2026.10.2"] {
            std::fs::create_dir_all(tmp.path().join("images").join(v)).unwrap();
        }
        s.stage("2026.11.2", &make_slot(tmp.path(), "2026.11.2"), false)
            .unwrap();
        let mut removed = s.gc().unwrap();
        removed.sort();
        assert_eq!(removed, vec!["2026.10.1", "2026.10.2"]);
        assert!(s.slot_dir("2026.11.1").is_dir());
        assert!(s.slot_dir("2026.11.2").is_dir());
    }

    #[test]
    fn missing_current_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("images")).unwrap();
        let s = Slots::new(tmp.path().join("images"));
        assert!(s.prepare_boot().is_err());
    }
}
