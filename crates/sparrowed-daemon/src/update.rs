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
    /// Serializes downloads/staging (auto loop vs. `sparrowed update`).
    apply_lock: tokio::sync::Mutex<()>,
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
            apply_lock: tokio::sync::Mutex::new(()),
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

    /// The newest guest we already have: an older (but still valid) manifest
    /// must not replace a newer staged update.
    fn installed(&self) -> Installed {
        let cur = self.slots.current();
        let staged = self.slots.state().staged;
        let newest = match (cur, staged) {
            (Some(c), Some(s)) => {
                let newer = match (
                    sparrowed_update::manifest::parse_version(&s),
                    sparrowed_update::manifest::parse_version(&c),
                ) {
                    (Ok(sv), Ok(cv)) => sv > cv,
                    _ => false,
                };
                Some(if newer { s } else { c })
            }
            (c, s) => c.or(s),
        };
        Installed {
            app: sparrowed_core::VERSION.to_string(),
            guest: newest,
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
        let blocked = self.slots.blocked();
        match res {
            Ok((m, mut offer)) => {
                let app_blocked = std::fs::read_to_string(self.paths.root.join("app-blocked"))
                    .unwrap_or_default();
                if offer
                    .app
                    .as_ref()
                    .is_some_and(|a| a.version == app_blocked.trim())
                {
                    info!(app = %app_blocked.trim(), "offered app version failed to start before; ignoring");
                    offer.app = None;
                }
                if let Some(g) = &offer.guest {
                    if blocked.contains(&g.version) {
                        info!(guest = %g.version, "offered guest is blocked (failed to boot or rolled back); ignoring");
                        offer.guest = None;
                    }
                }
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

    /// Whether an update download is in progress (do not install meanwhile).
    pub fn applying(&self) -> bool {
        self.apply_lock.try_lock().is_err()
    }

    /// Unpacked app release waiting for the engine to stop.
    pub fn staged_app(&self) -> Option<(String, PathBuf)> {
        let v = self.st(|s| s.staged_app.clone())?;
        let dir = self
            .paths
            .staging_dir()
            .join(format!("app-{v}"))
            .join(format!("sparrowed-{v}"));
        dir.join("bin/sparrowed-daemon")
            .exists()
            .then_some((v, dir))
    }

    /// Install a staged app release: binaries are replaced atomically by
    /// rename, `sparrowed-daemon` is re-signed with the entitlement and the menu-bar
    /// app is swapped. Only call while the engine is stopped. The caller then
    /// exits so launchd starts the new daemon.
    pub fn install_staged_app(&self) -> Result<Option<String>> {
        let Some((version, dir)) = self.staged_app() else {
            return Ok(None);
        };
        let bin = self.paths.bin_dir();
        // Keep the running binaries so a new daemon that cannot start can be
        // rolled back (see `check_app_update_health`).
        let prev = bin.join(".prev");
        let _ = std::fs::remove_dir_all(&prev);
        std::fs::create_dir_all(&prev)?;
        for entry in std::fs::read_dir(&bin)? {
            let p = entry?.path();
            if p.is_file() {
                if let Some(n) = p.file_name() {
                    std::fs::copy(&p, prev.join(n))?;
                }
            }
        }
        std::fs::write(
            self.paths.root.join("app-update.json"),
            serde_json::json!({ "version": version, "previous": sparrowed_core::VERSION, "attempts": 0 }).to_string(),
        )?;
        for entry in std::fs::read_dir(dir.join("bin"))? {
            let src = entry?.path();
            let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let tmp = bin.join(format!(".{name}.new"));
            std::fs::copy(&src, &tmp)?;
            std::fs::rename(&tmp, bin.join(&name))?;
        }
        let ent = dir.join("entitlements/sparrowed-daemon.entitlements");
        let st = std::process::Command::new("/usr/bin/codesign")
            .args(["-s", "-", "--force", "--entitlements"])
            .arg(&ent)
            .arg(bin.join("sparrowed-daemon"))
            .status()?;
        if !st.success() {
            bail!("could not re-sign sparrowed-daemon");
        }
        let new_app = dir.join("Sparrowed.app");
        if new_app.is_dir() {
            let apps = std::env::var_os("SPARROWED_APP_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    sparrowed_core::paths::home_dir()
                        .ok()
                        .map(|h| h.join("Applications"))
                });
            if let Some(apps) = apps {
                let dest = apps.join("Sparrowed.app");
                let old = apps.join("Sparrowed.app.old");
                let _ = std::fs::remove_dir_all(&old);
                if dest.exists() {
                    std::fs::rename(&dest, &old)?;
                }
                std::fs::create_dir_all(&apps)?;
                let ok = std::process::Command::new("/bin/cp")
                    .arg("-R")
                    .arg(&new_app)
                    .arg(&dest)
                    .status()?
                    .success();
                if ok {
                    let _ = std::fs::remove_dir_all(&old);
                } else if old.exists() {
                    std::fs::rename(&old, &dest)?;
                }
            }
        }
        let _ = std::fs::remove_dir_all(self.paths.staging_dir().join(format!("app-{version}")));
        self.st(|s| s.staged_app = None);
        info!(%version, "installed sparrowed app update; restarting the daemon");
        Ok(Some(version))
    }

    async fn apply_inner(&self, include_app: bool) -> Result<String> {
        let _serial = self.apply_lock.lock().await;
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
            let staged_already = self.slots.state().staged.as_deref() == Some(v.as_str());
            if !staged_already {
                tokio::task::spawn_blocking(move || {
                    stage_guest(&staging, &slots_dir, &g, &mirrors, security)
                })
                .await??;
            }
            self.st(|s| s.guest = None);
            info!(guest = %v, "guest image downloaded, verified and staged");
            done.push(format!(
                "guest image {v} staged (used at the next engine start)"
            ));
        }
        if let Some(a) =
            app.filter(|a| self.st(|s| s.staged_app.as_deref() != Some(a.version.as_str())))
        {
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
                cfg.update.check_interval.saturating_add(jitter)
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
    if Slots::new(slots_dir).blocked().contains(&g.version) {
        bail!(
            "guest {} failed to boot or was rolled back before; not downloading it",
            g.version
        );
    }
    std::fs::create_dir_all(staging)?;
    let work = staging.join(format!(
        "guest-{}.{}.partial",
        g.version,
        std::process::id()
    ));
    if work.exists() {
        std::fs::remove_dir_all(&work)?;
    }
    std::fs::create_dir_all(&work)?;
    // Remove the partial download on every error path.
    struct Cleanup<'a>(&'a Path, bool);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            if !self.1 {
                let _ = std::fs::remove_dir_all(self.0);
            }
        }
    }
    let mut cleanup = Cleanup(&work, false);
    let tag = format!("guest-{}", g.version);
    for name in GUEST_FILES {
        let a = g
            .files
            .get(name)
            .with_context(|| format!("manifest has no {name}"))?;
        let compressed = work.join(format!("{name}.zst"));
        fetch_verified(
            &mirror_urls(&a.url, mirrors, &tag),
            &a.sha256,
            a.size,
            &compressed,
        )?;
        let out = match name {
            "root" => "root.erofs",
            other => other,
        };
        unzstd(&compressed, &work.join(out))?;
        std::fs::remove_file(&compressed)?;
    }
    for f in ["Image", "initramfs", "root.erofs"] {
        let len = std::fs::metadata(work.join(f))
            .map(|m| m.len())
            .unwrap_or(0);
        if len == 0 {
            bail!("guest {}: {f} is empty after unpacking", g.version);
        }
    }
    let manifest = serde_json::json!({ "version": g.version, "source": "update" });
    std::fs::write(work.join("manifest.json"), manifest.to_string())?;
    Slots::new(slots_dir).stage(&g.version, &work, security)?;
    cleanup.1 = true;
    Ok(())
}

fn stage_app(staging: &Path, a: &AppRelease, mirrors: &[String]) -> Result<PathBuf> {
    std::fs::create_dir_all(staging)?;
    let tag = format!("app-{}", a.version);
    if a.url.ends_with(".tar.xz") || a.url.ends_with(".tar.gz") {
        // Formats /usr/bin/tar reads natively.
        let file = staging.join(format!("app-{}.archive", a.version));
        fetch_verified(
            &mirror_urls(&a.url, mirrors, &tag),
            &a.sha256,
            a.size,
            &file,
        )?;
        let r = unpack_app(staging, &a.version, &file);
        let _ = std::fs::remove_file(&file);
        return r;
    }
    let zst = staging.join(format!("app-{}.tar.zst", a.version));
    fetch_verified(&mirror_urls(&a.url, mirrors, &tag), &a.sha256, a.size, &zst)?;
    let tar = staging.join(format!("app-{}.tar", a.version));
    unzstd(&zst, &tar)?;
    std::fs::remove_file(&zst)?;
    let r = unpack_app(staging, &a.version, &tar);
    let _ = std::fs::remove_file(&tar);
    r
}

/// Unpack into `app-<v>.partial`, check the layout, then rename to `app-<v>`
/// so the idle installer never sees a half-extracted tree.
fn unpack_app(staging: &Path, version: &str, archive: &Path) -> Result<PathBuf> {
    let partial = staging.join(format!("app-{version}.partial"));
    let dir = staging.join(format!("app-{version}"));
    for d in [&partial, &dir] {
        if d.exists() {
            std::fs::remove_dir_all(d)?;
        }
    }
    std::fs::create_dir_all(&partial)?;
    // bsdtar refuses absolute paths and ".." entries by default.
    let st = std::process::Command::new("/usr/bin/tar")
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(&partial)
        .status()?;
    if !st.success() {
        let _ = std::fs::remove_dir_all(&partial);
        bail!("could not unpack the app archive");
    }
    let root = partial.join(format!("sparrowed-{version}"));
    for need in [
        "bin/sparrowed-daemon",
        "bin/sparrowed",
        "entitlements/sparrowed-daemon.entitlements",
    ] {
        if !root.join(need).is_file() {
            let _ = std::fs::remove_dir_all(&partial);
            bail!("app archive {version} is missing {need}");
        }
    }
    std::fs::rename(&partial, &dir)?;
    Ok(dir)
}

/// Called at daemon start: if the last app update keeps failing to come up,
/// restore the previous binaries. Returns a note for the log/status.
pub fn check_app_update_health(paths: &Paths) -> Option<String> {
    let marker = paths.root.join("app-update.json");
    let text = std::fs::read_to_string(&marker).ok()?;
    let mut v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let attempts = v.get("attempts").and_then(|a| a.as_u64()).unwrap_or(0) + 1;
    let version = v
        .get("version")
        .and_then(|a| a.as_str())
        .unwrap_or("?")
        .to_string();
    if attempts > 3 {
        let prev = paths.bin_dir().join(".prev");
        if let Ok(entries) = std::fs::read_dir(&prev) {
            for e in entries.flatten() {
                let _ = std::fs::copy(e.path(), paths.bin_dir().join(e.file_name()));
            }
        }
        let _ = std::fs::remove_file(&marker);
        // Never offer this version again.
        let _ = std::fs::write(paths.root.join("app-blocked"), &version);
        return Some(format!(
            "sparrowed {version} failed to start {attempts} times; restored the previous version"
        ));
    }
    v["attempts"] = serde_json::json!(attempts);
    let _ = std::fs::write(&marker, v.to_string());
    None
}

/// The daemon is up and serving: the app update is good.
pub fn app_update_succeeded(paths: &Paths) {
    if std::fs::remove_file(paths.root.join("app-update.json")).is_ok() {
        let _ = std::fs::remove_dir_all(paths.bin_dir().join(".prev"));
        info!("app update verified");
    }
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
    fn default_manifest_url_is_our_domain() {
        assert_eq!(
            manifest_url(sparrowed_core::config::DEFAULT_UPDATE_URL, "stable"),
            "https://downloads.sparrowed.com/channels/stable/manifest.json"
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
