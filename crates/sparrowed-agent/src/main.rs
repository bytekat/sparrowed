//! `sparrowed-agent`: runs inside the guest VM, listens only on vsock.
//!
//! * port 6000: JSON-lines control channel (hello, set_time, stats, fstrim,
//!   shutdown; pushes `ready`, `port` and `docker_down` events)
//! * port 6001: every connection is spliced to `/var/run/docker.sock`

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

mod docker;
mod sysinfo;

#[cfg(target_os = "linux")]
mod guest;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    guest::run()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("sparrowed-agent only runs inside the sparrowed Linux guest");
    std::process::exit(2);
}
