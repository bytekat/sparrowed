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
}
