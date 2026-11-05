//! Updates for sparrowed: signed manifests, verified downloads, and A/B
//! guest image slots with automatic rollback.
//!
//! The client rejects a manifest unless **all** of these hold
//! (docs/ARCHITECTURE.md, "What the client does"):
//!
//! 1. its minisign (Ed25519) signature verifies against a key compiled into
//!    the daemon, named by `key_id`;
//! 2. `expires_at` is in the future (and `issued_at` is not far in the future);
//! 3. every offered version is newer than the installed one (no downgrades);
//! 4. every downloaded artifact matches its sha256.

pub mod download;
pub mod keys;
pub mod manifest;
pub mod slots;

pub use manifest::{verify_manifest, Installed, Manifest, Offer};

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("manifest signature is invalid: {0}")]
    BadSignature(String),
    #[error("manifest is signed with unknown key {0:?}")]
    UnknownKey(String),
    #[error("manifest is malformed: {0}")]
    Malformed(String),
    #[error("manifest schema {0} is not supported (expected 1)")]
    Schema(u32),
    #[error("manifest is for channel {got:?}, expected {want:?}")]
    Channel { got: String, want: String },
    #[error("manifest expired at {0}; refusing a stale or frozen update channel")]
    Expired(String),
    #[error("manifest is issued in the future ({0}); check the Mac's clock")]
    NotYetValid(String),
    #[error("refusing downgrade of {what}: offered {offered}, installed {installed}")]
    Downgrade {
        what: &'static str,
        offered: String,
        installed: String,
    },
    #[error("guest {guest} needs app {min_app} or newer (installed {app})")]
    AppTooOld {
        guest: String,
        min_app: String,
        app: String,
    },
    #[error("sha256 mismatch for {file}: expected {expected}, got {got}")]
    Checksum {
        file: String,
        expected: String,
        got: String,
    },
    #[error("download failed: {0}")]
    Download(String),
    #[error("{0}")]
    Slot(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
