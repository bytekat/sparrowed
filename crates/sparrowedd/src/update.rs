//! Guest image slots on the boot path. Full update logic (manifest
//! verification, downloads, A/B switch, automatic rollback) is added in M5.

use anyhow::Result;
use sparrowed_core::{Config, Paths};
use sparrowed_proto::ipc::UpdateInfo;

use crate::images::{self, GuestImage};

pub struct Updater {
    paths: Paths,
}

impl Updater {
    pub fn new(paths: Paths) -> Self {
        Updater { paths }
    }

    /// Image to boot now.
    pub fn prepare_boot(&self) -> Result<GuestImage> {
        images::current(&self.paths)
    }

    pub fn boot_succeeded(&self, _img: &GuestImage) {}

    pub fn boot_failed(&self, _img: &GuestImage, _why: &str) {}

    pub fn take_rollback_notice(&self) -> Option<String> {
        None
    }

    pub async fn check(&self, _cfg: &Config) -> Result<String> {
        anyhow::bail!("updates are not available yet")
    }

    pub async fn apply(&self, _cfg: &Config) -> Result<String> {
        anyhow::bail!("updates are not available yet")
    }

    pub fn rollback(&self) -> Result<String> {
        anyhow::bail!("no previous guest image")
    }

    pub fn info(&self, cfg: &Config) -> UpdateInfo {
        UpdateInfo {
            channel: cfg.update.channel.clone(),
            current_guest: images::current(&self.paths).ok().map(|g| g.version),
            available_guest: None,
            available_app: None,
            staged_guest: None,
            previous_guest: None,
            security_restart_recommended: false,
            last_check: None,
            last_error: None,
            last_rollback: None,
        }
    }
}
