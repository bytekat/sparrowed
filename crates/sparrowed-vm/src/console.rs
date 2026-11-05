//! Guest console capture: the VM writes `hvc0` output into a pipe; a thread
//! appends it to `console.log` with a time offset per line and remembers the
//! last `sparrowed-initramfs: FATAL` message so start failures can be reported.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Shared slot holding the last fatal initramfs message, if any.
pub type FatalSlot = Arc<Mutex<Option<String>>>;

pub fn spawn_reader(read_end: OwnedFd, log: &Path, fatal: FatalSlot) -> std::io::Result<()> {
    // Keep the previous boot's console for diagnosis.
    if log.exists() {
        let prev = log.with_extension("log.1");
        let _ = std::fs::rename(log, prev);
    }
    let mut out = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(log)?;
    let start = Instant::now();
    std::thread::Builder::new()
        .name("vm-console".into())
        .spawn(move || {
            let reader = BufReader::new(std::fs::File::from(read_end));
            for line in reader.split(b'\n') {
                let Ok(line) = line else { break };
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_end_matches('\r');
                if let Some(msg) = text
                    .find("sparrowed-initramfs: FATAL: ")
                    .map(|i| &text[i + "sparrowed-initramfs: FATAL: ".len()..])
                {
                    if let Ok(mut f) = fatal.lock() {
                        *f = Some(msg.to_string());
                    }
                }
                let t = start.elapsed();
                let _ = writeln!(
                    out,
                    "[{:>4}.{:03}] {}",
                    t.as_secs(),
                    t.subsec_millis(),
                    text
                );
            }
        })?;
    Ok(())
}
