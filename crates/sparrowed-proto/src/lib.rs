//! Wire types shared by `sparrowed-daemon`, the `sparrowed` CLI, the menu-bar app and
//! `sparrowed-agent`.
//!
//! * [`control`]: host <-> guest JSON-lines RPC on vsock port [`CONTROL_PORT`].
//! * [`ipc`]: CLI/app <-> daemon HTTP/1.1 + JSON API under `/v1`.

pub mod control;
pub mod ipc;

/// vsock port of the JSON-lines control channel (agent listens).
pub const CONTROL_PORT: u32 = 6000;
/// vsock port of the Docker API stream (agent bridges to `/var/run/docker.sock`).
pub const DOCKER_PORT: u32 = 6001;

/// Version of the control protocol. Bumped on incompatible changes; the host
/// refuses agents whose major protocol version differs.
pub const PROTOCOL_VERSION: u32 = 1;
