//! Guest image slots and the data disk.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use sparrowed_core::Paths;

/// The three boot files of one guest image slot.
#[derive(Debug, Clone)]
pub struct GuestImage {
    pub version: String,
    pub kernel: PathBuf,
    pub initramfs: PathBuf,
    pub root: PathBuf,
}

impl GuestImage {
    pub fn open(dir: &Path) -> Result<GuestImage> {
        let dir = dir
            .canonicalize()
            .with_context(|| format!("guest image {} not found", dir.display()))?;
        let img = GuestImage {
            version: read_version(&dir),
            kernel: dir.join("Image"),
            initramfs: dir.join("initramfs"),
            root: dir.join("root.erofs"),
        };
        for f in [&img.kernel, &img.initramfs, &img.root] {
            if !f.is_file() {
                bail!("guest image is incomplete: {} is missing", f.display());
            }
        }
        Ok(img)
    }
}

fn read_version(dir: &Path) -> String {
    #[derive(serde::Deserialize)]
    struct M {
        version: String,
    }
    std::fs::read(dir.join("manifest.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<M>(&b).ok())
        .map(|m| m.version)
        .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "unknown".into())
}

/// The active slot (`images/current`).
pub fn current(paths: &Paths) -> Result<GuestImage> {
    let cur = paths.current_image();
    if !cur.exists() {
        bail!(
            "no guest image installed ({} is missing); run `make install-dev` or `sparrowed update`",
            cur.display()
        );
    }
    GuestImage::open(&cur)
}

/// Create the sparse data disk on first use, and grow it (never shrink) when
/// `vm.disk_max` was raised. The guest grows the filesystem on boot.
pub fn ensure_data_disk(paths: &Paths, max_bytes: u64) -> Result<PathBuf> {
    let p = paths.data_disk();
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&p)
        .with_context(|| format!("opening {}", p.display()))?;
    let len = f.metadata()?.len();
    if len < max_bytes {
        f.set_len(max_bytes)
            .with_context(|| format!("sizing {}", p.display()))?;
    }
    Ok(p)
}

/// Keep the data disk as it is now, next to it, before `repair-disk` changes
/// it: an APFS clone (`cp -c`, instant, no extra space until either copy
/// changes). Refuses to go on without a backup.
pub fn backup_data_disk(disk: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let stamp = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S").to_string();
    let backup = disk.with_file_name(format!("data.img.before-repair-{stamp}"));
    if backup.exists() {
        bail!("{} already exists; try again in a second", backup.display());
    }
    let out = std::process::Command::new("/bin/cp")
        .arg("-c")
        .arg(disk)
        .arg(&backup)
        .output()
        .context("running cp -c")?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&backup);
        bail!(
            "could not back up the data disk ({}); not repairing without a backup",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o600))?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_disk_is_sparse_and_only_grows() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::new(tmp.path());
        paths.ensure().unwrap();
        let p = ensure_data_disk(&paths, 64 << 30).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), 64 << 30);
        use std::os::unix::fs::MetadataExt;
        let allocated = std::fs::metadata(&p).unwrap().blocks() * 512;
        assert!(allocated < 1 << 20, "should be sparse");
        ensure_data_disk(&paths, 8 << 30).unwrap();
        assert_eq!(
            std::fs::metadata(&p).unwrap().len(),
            64 << 30,
            "never shrinks"
        );
    }

    #[test]
    fn opens_slot_and_reads_version() {
        let tmp = tempfile::tempdir().unwrap();
        let slot = tmp.path().join("2026.11.1");
        std::fs::create_dir(&slot).unwrap();
        assert!(GuestImage::open(&slot).is_err());
        for f in ["Image", "initramfs", "root.erofs"] {
            std::fs::write(slot.join(f), b"x").unwrap();
        }
        assert_eq!(GuestImage::open(&slot).unwrap().version, "2026.11.1");
        std::fs::write(slot.join("manifest.json"), br#"{"version":"2026.12.0"}"#).unwrap();
        assert_eq!(GuestImage::open(&slot).unwrap().version, "2026.12.0");
    }

    #[test]
    fn data_disk_backup_is_a_private_copy_next_to_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path().join("data.img");
        std::fs::write(&disk, b"ext4 bytes").unwrap();
        let b = backup_data_disk(&disk).unwrap();
        assert_eq!(b.parent(), disk.parent());
        let name = b.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("data.img.before-repair-"), "{name}");
        assert_eq!(std::fs::read(&b).unwrap(), b"ext4 bytes");
        assert_eq!(
            std::fs::metadata(&b).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // The original is untouched and still writable on its own.
        std::fs::write(&disk, b"changed").unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), b"ext4 bytes");
    }

    #[test]
    fn data_disk_backup_fails_without_a_disk() {
        let dir = tempfile::tempdir().unwrap();
        let err = backup_data_disk(&dir.path().join("data.img")).unwrap_err();
        assert!(format!("{err:#}").contains("not repairing without a backup"));
    }
}
