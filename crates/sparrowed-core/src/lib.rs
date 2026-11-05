//! Shared building blocks for the sparrowed host programs: configuration with
//! host-sized defaults, the `~/.sparrowed` layout, logging setup and a few
//! small parsers.

pub mod config;
pub mod host;
pub mod http;
pub mod logging;
pub mod paths;
pub mod units;

pub use config::Config;
pub use paths::Paths;

/// Version of the host programs (daemon, CLI): Cargo's, unless the build sets
/// `SPARROWED_VERSION` (release tooling and the app-update e2e test).
pub const VERSION: &str = match option_env!("SPARROWED_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// Name of the Docker CLI context `sparrowed setup` creates.
pub const DOCKER_CONTEXT: &str = "sparrowed";

/// launchd label of the daemon's LaunchAgent.
pub const LAUNCHD_LABEL: &str = "dev.sparrowed.sparrowedd";
