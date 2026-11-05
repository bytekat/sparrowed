//! Update client: signed manifest check, guest image download into a new
//! A/B slot (applied on the next VM start, rolled back automatically if it
//! does not reach Docker-ready), and app updates staged until the engine is
//! stopped.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use jiff::Timestamp;
use sparrowed_core::{Config, Paths};
use sparrowed_proto::ipc::UpdateInfo;
use sparrowed_update::download::{fetch_bytes, fetch_verified, unzstd};
use sparrowed_update::manifest::{AppRelease, GuestRelease, GUEST_FILES};
use sparrowed_update::slots::{FailOutcome, Slots};
use sparrowed_update::{verify_manifest, Installed, Manifest};
use tracing::{info, warn};

use crate::images::GuestImage;

const MAX_MANIFEST: usize = 256 * 1024;

#[derive(Default)]
struct State {
    last_check: Option<String>,
    last_error: Option<String>,
    manifest: Option<Manifest>,
    guest: Option<GuestRelease>,
    app: Option<AppRelease>,
    staged_app: Option<String>,
}

pub struct Updater {
    paths: Paths,
    slots: Slots,
    state: Mutex<State>,
}

/// URL of the channel manifest. GitHub Releases cannot hold `/` in asset
/// names, so the GitHub mirror uses `manifest-<channel>.json`.
pub fn manifest_url(base: &str, channel: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.contains("github.com/") && base.contains("/releases/") {
        format!("{base}/manifest-{channel}.json")
    } else {
        format!("{base}/channels/{channel}/manifest.json")
    }
}

/// Mirror URL for an artifact: `<mirror><tag>/<file name>`, where the tag is
/// `guest-<version>` or `app-<version>` (the GitHub Releases layout).
pub fn mirror_urls(primary: &str, mirrors: &[String], tag: &str) -> Vec<String> {
    let name = primary.rsplit('/').next().unwrap_or(primary);
    std::iter::once(primary.to_string())
        .chain(
            mirrors
                .iter()
                .map(|m| format!("{}/{tag}/{name}", m.trim_end_matches('/'))),
        )
        .collect()
}

impl Updater {
    pub fn new(paths: Paths) -> Self {
        let slots = Slots::new(paths.images_dir());
        Updater {
            paths,
            slots,
            state: Mutex::new(State::default()),
        }
    }

    fn st<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut g = self.state.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut g)
    }

    /// Image to boot now (applies a staged slot).
    pub fn prepare_boot(&self) -> Result<GuestImage> {
        let dir = self.slots.prepare_boot()?;
        GuestImage::open(&dir)
    }

    pub fn boot_succeeded(&self, img: &GuestImage) {
        if let Err(e) = self.slots.boot_succeeded() {
            warn!(error = %e, "recording successful boot");
        }
        match self.slots.gc() {
            Ok(removed) if !removed.is_empty() => info!(?removed, "removed old guest image slots"),
            Ok(_) => {}
            Err(e) => warn!(error = %e, "slot cleanup"),
        }
        info!(guest = %img.version, "guest image verified");
    }

    /// Returns true if the boot failure caused a rollback (retry the boot).
    pub fn boot_failed(&self, why: &str) -> bool {
        match self.slots.boot_failed(why) {
            Ok(FailOutcome::RolledBack { to, failed }) => {
                warn!(%failed, %to, "new guest image did not start; rolled back automatically");
                true
            }
            Ok(FailOutcome::NoRollback) => false,
            Err(e) => {
                warn!(error = %e, "rollback failed");
                false
            }
        }
    }

    pub fn take_rollback_notice(&self) -> Option<String> {
        self.slots.take_rollback_notice()
    }

    pub fn rollback(&self) -> Result<String> {
        Ok(self.slots.rollback()?)
    }

    fn installed(&self) -> Installed {
        Installed {
            app: sparrowed_core::VERSION.to_string(),
            guest: self.slots.current(),
        }
    }

    /// Fetch and verify the channel manifest.
    pub async fn check(&self, cfg: &Config) -> Result<String> {
        let url = manifest_url(&cfg.update.url, &cfg.update.channel);
        let channel = cfg.update.channel.clone();
        let installed = self.installed();
        let res = tokio::task::spawn_blocking(move || -> Result<_> {
            let raw = fetch_bytes(&url, MAX_MANIFEST)?;
            let sig = fetch_bytes(&format!("{url}.minisig"), 4096)?;
            let sig = String::from_utf8(sig).context("signature is not UTF-8")?;
            let keys = sparrowed_update::keys::trusted();
            Ok(verify_manifest(
                &raw,
                &sig,
                &keys,
                &channel,
                Timestamp::now(),
                &installed,
            )?)
        })
        .await?;
        let now = Timestamp::now().to_string();
        match res {
            Ok((m, offer)) => {
                let mut parts = Vec::new();
                if let Some(g) = &offer.guest {
                    parts.push(format!("guest image {}", g.version));
                }
                if let Some(a) = &offer.app {
                    parts.push(format!("sparrowed {}", a.version));
                }
                let msg = if parts.is_empty() {
                    "sparrowed is up to date".to_string()
                } else {
                    format!("update available: {}", parts.join(", "))
                };
                info!(%msg, "update check");
                self.st(|s| {
                    s.last_check = Some(now);
                    s.last_error = None;
                    s.manifest = Some(m);
                    s.guest = offer.guest;
                    s.app = offer.app;
                });
                Ok(msg)
            }
            Err(e) => {
                let msg = format!("{e:#}");
                warn!(error = %msg, "update check rejected");
                self.st(|s| {
                    s.last_check = Some(now);
                    s.last_error = Some(msg.clone());
                    s.guest = None;
                    s.app = None;
                });
                Err(e)
            }
        }
    }

    /// Download and stage whatever the last successful check offered.
    pub async fn apply(&self, _cfg: &Config) -> Result<String> {
        self.apply_inner(true).await
    }

    async fn apply_inner(&self, include_app: bool) -> Result<String> {
        let (manifest, guest, app) = self.st(|s| {
            (
                s.manifest.clone(),
                s.guest.clone(),
                s.app.clone().filter(|_| include_app),
            )
        });
        let Some(manifest) = manifest else {
            bail!("run `sparrowed update --check` first");
        };
        let mut done = Vec::new();
        if let Some(g) = guest {
            let staging = self.paths.staging_dir();
            let slots_dir = self.paths.images_dir();
            let mirrors = manifest.mirrors.clone();
            let security = manifest.security.prompt_restart;
            let v = g.version.clone();
            tokio::task::spawn_blocking(move || {
                stage_guest(&staging, &slots_dir, &g, &mirrors, security)
            })
            .await??;
            self.st(|s| s.guest = None);
            info!(guest = %v, "guest image downloaded, verified and staged");
            done.push(format!(
                "guest image {v} staged (used at the next engine start)"
            ));
        }
        if let Some(a) = app {
            let staging = self.paths.staging_dir();
            let mirrors = manifest.mirrors.clone();
            let v = a.version.clone();
            tokio::task::spawn_blocking(move || stage_app(&staging, &a, &mirrors)).await??;
            self.st(|s| {
                s.app = None;
                s.staged_app = Some(v.clone());
            });
            done.push(format!(
                "sparrowed {v} downloaded; it is installed when the engine is stopped"
            ));
        }
        if done.is_empty() {
            Ok("nothing to update".into())
        } else {
            Ok(done.join("; "))
        }
    }

    /// Background loop: check at start-up and every `update.check_interval`
    /// (plus jitter); download guest updates automatically when `update.auto`.
    pub async fn auto_loop(engine: std::sync::Arc<crate::engine::Engine>) {
        // Jitter without a RNG: spread clients by pid over up to an hour.
        let jitter = Duration::from_secs(u64::from(std::process::id()) % 3600);
        tokio::time::sleep(Duration::from_secs(30)).await;
        loop {
            let cfg = engine.config();
            let enabled = cfg.update.auto && !cfg.update.check_interval.is_zero();
            if enabled && engine.updater.check(&cfg).await.is_ok() {
                // Guest patches download automatically; app updates are only
                // announced (they need the engine stopped to install).
                if engine.updater.st(|s| s.guest.is_some()) {
                    if let Err(e) = engine.updater.apply_inner(false).await {
                        warn!(error = %format!("{e:#}"), "automatic guest update failed");
                    }
                }
            }
            let wait = if cfg.update.check_interval.is_zero() {
                Duration::from_secs(3600)
            } else {
                cfg.update.check_interval + jitter
            };
            tokio::time::sleep(wait).await;
        }
    }

    pub fn info(&self, cfg: &Config) -> UpdateInfo {
        let slot = self.slots.state();
        self.st(|s| UpdateInfo {
            channel: cfg.update.channel.clone(),
            current_guest: self.slots.current(),
            available_guest: s.guest.as_ref().map(|g| g.version.clone()),
            available_app: s
                .app
                .as_ref()
                .map(|a| a.version.clone())
                .or(s.staged_app.clone()),
            staged_guest: slot.staged.clone(),
            previous_guest: self.slots.previous(),
            security_restart_recommended: slot.staged.is_some() && slot.staged_security,
            last_check: s.last_check.clone(),
            last_error: s.last_error.clone(),
            last_rollback: slot.last_rollback,
        })
    }
}

fn stage_guest(
    staging: &Path,
    slots_dir: &Path,
    g: &GuestRelease,
    mirrors: &[String],
    security: bool,
) -> Result<()> {
    std::fs::create_dir_all(staging)?;
    let work = staging.join(format!("guest-{}.partial", g.version));
    if work.exists() {
        std::fs::remove_dir_all(&work)?;
    }
    std::fs::create_dir_all(&work)?;
    let tag = format!("guest-{}", g.version);
    for name in GUEST_FILES {
        let a = g
            .files
            .get(name)
            .with_context(|| format!("manifest has no {name}"))?;
        let compressed = work.join(format!("{name}.zst"));
        fetch_verified(&mirror_urls(&a.url, mirrors, &tag), &a.sha256, &compressed)?;
        let out = match name {
            "root" => "root.erofs",
            other => other,
        };
        unzstd(&compressed, &work.join(out))?;
        std::fs::remove_file(&compressed)?;
    }
    let manifest = serde_json::json!({ "version": g.version, "source": "update" });
    std::fs::write(work.join("manifest.json"), manifest.to_string())?;
    Slots::new(slots_dir).stage(&g.version, &work, security)?;
    Ok(())
}

fn stage_app(staging: &Path, a: &AppRelease, mirrors: &[String]) -> Result<PathBuf> {
    std::fs::create_dir_all(staging)?;
    let tag = format!("app-{}", a.version);
    let zst = staging.join(format!("app-{}.tar.zst", a.version));
    fetch_verified(&mirror_urls(&a.url, mirrors, &tag), &a.sha256, &zst)?;
    let tar = staging.join(format!("app-{}.tar", a.version));
    unzstd(&zst, &tar)?;
    std::fs::remove_file(&zst)?;
    let dir = staging.join(format!("app-{}", a.version));
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    let st = std::process::Command::new("/usr/bin/tar")
        .arg("-xf")
        .arg(&tar)
        .arg("-C")
        .arg(&dir)
        .status()?;
    std::fs::remove_file(&tar)?;
    if !st.success() {
        bail!("could not unpack the app archive");
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_urls() {
        assert_eq!(
            manifest_url("https://dl.example/", "stable"),
            "https://dl.example/channels/stable/manifest.json"
        );
        assert_eq!(
            manifest_url("https://github.com/o/r/releases/latest/download", "beta"),
            "https://github.com/o/r/releases/latest/download/manifest-beta.json"
        );
    }

    #[test]
    fn mirror_url_layout() {
        let urls = mirror_urls(
            "https://dl.example/guest/2026.11.2/Image.zst",
            &["https://github.com/o/r/releases/download/".into()],
            "guest-2026.11.2",
        );
        assert_eq!(
            urls,
            vec![
                "https://dl.example/guest/2026.11.2/Image.zst",
                "https://github.com/o/r/releases/download/guest-2026.11.2/Image.zst"
            ]
        );
    }
}
