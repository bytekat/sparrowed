//! Apple Virtualization framework wrapper for sparrowed.
//!
//! All `VZ*` objects are created by [`Vm::start`] and afterwards touched only
//! on one serial dispatch queue owned by the [`Vm`]. Callers (the tokio side
//! of `sparrowed-daemon`) use the blocking methods on [`Vm`], which post work to
//! that queue and wait on channels; wrap them in `spawn_blocking`.
//!
//! This is the only crate in the workspace that contains `unsafe` code.

use std::path::PathBuf;
use std::time::Duration;

/// What the VM is made of.
#[derive(Debug)]
pub struct VmSpec {
    /// Uncompressed arm64 kernel `Image`.
    pub kernel: PathBuf,
    pub initramfs: PathBuf,
    pub cmdline: String,
    pub cpus: u32,
    pub memory_bytes: u64,
    /// Read-only root image (becomes `/dev/vda`).
    pub root_disk: PathBuf,
    /// Read-write data disk (becomes `/dev/vdb`).
    pub data_disk: Option<PathBuf>,
    /// Guest console output is appended here, one timestamped line at a time.
    pub console_log: PathBuf,
    /// A connected `SOCK_DGRAM` socket to the user-mode network stack
    /// (gvproxy `-listen-vfkit`). `None` boots without a NIC.
    pub network: Option<NetworkSpec>,
    /// Host directories exported through one virtiofs device tagged
    /// [`SHARES_TAG`]; the key is the directory name inside the share.
    pub shares: Vec<(String, PathBuf)>,
    /// Attach the Rosetta directory share (tag [`ROSETTA_TAG`]) if installed.
    pub rosetta: bool,
}

#[derive(Debug)]
pub struct NetworkSpec {
    pub fd: std::os::fd::OwnedFd,
    pub mac: String,
    pub mtu: u32,
}

/// virtiofs tag of the shared-folders device.
pub const SHARES_TAG: &str = "sparrowed-shares";
/// virtiofs tag of the Rosetta share.
pub const ROSETTA_TAG: &str = "rosetta";

/// Lifecycle notifications from the framework.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmEvent {
    /// The guest powered itself off.
    GuestStopped,
    /// The framework stopped the VM because of an error.
    StoppedWithError(String),
    /// The NIC's file-handle attachment broke (gvproxy exited).
    NetworkDisconnected(String),
}

/// Mirror of `VZVirtualMachineState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmState {
    Stopped,
    Running,
    Paused,
    Error,
    Starting,
    Pausing,
    Resuming,
    Stopping,
    Other(isize),
}

#[derive(Debug, thiserror::Error)]
pub enum VmError {
    #[error("virtualization is not supported on this Mac")]
    Unsupported,
    #[error("{0} does not exist")]
    MissingFile(PathBuf),
    #[error("invalid VM configuration: {0}")]
    Config(String),
    #[error("VM failed to start: {0}")]
    Start(String),
    #[error("vsock connect to port {port} failed: {msg}")]
    Vsock { port: u32, msg: String },
    #[error("timed out after {0:?}")]
    Timeout(Duration),
    #[error("VM operation failed: {0}")]
    Op(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Whether Rosetta for Linux is installed (`None` if not supported).
pub fn rosetta_installed() -> Option<bool> {
    imp::rosetta_installed()
}

#[cfg(target_os = "macos")]
mod console;
#[cfg(target_os = "macos")]
mod imp;
#[cfg(target_os = "macos")]
pub mod limits;
#[cfg(target_os = "macos")]
pub mod net;
#[cfg(target_os = "macos")]
pub mod peer;
#[cfg(target_os = "macos")]
pub use imp::Vm;

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::*;
    pub fn rosetta_installed() -> Option<bool> {
        None
    }
    /// Stub: the Virtualization framework only exists on macOS.
    pub struct Vm;
    impl Vm {
        pub fn start(
            _spec: VmSpec,
            _events: std::sync::mpsc::Sender<VmEvent>,
        ) -> Result<Vm, VmError> {
            Err(VmError::Unsupported)
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub use imp::Vm;
