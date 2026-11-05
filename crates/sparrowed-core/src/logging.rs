//! `tracing` setup: structured logs to a size-rotated file and/or stderr.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

/// Rotate when the log exceeds this many bytes; keep [`KEEP`] old files.
pub const MAX_BYTES: u64 = 10 * 1024 * 1024;
pub const KEEP: usize = 3;

/// Rename `log` -> `log.1` -> ... -> `log.KEEP` if it is larger than `max`.
pub fn rotate_if_needed(log: &Path, max: u64, keep: usize) -> io::Result<bool> {
    let len = match fs::metadata(log) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if len <= max {
        return Ok(false);
    }
    for i in (1..keep).rev() {
        let from = numbered(log, i);
        if from.exists() {
            fs::rename(&from, numbered(log, i + 1))?;
        }
    }
    fs::rename(log, numbered(log, 1))?;
    Ok(true)
}

fn numbered(log: &Path, i: usize) -> PathBuf {
    let mut s = log.as_os_str().to_owned();
    s.push(format!(".{i}"));
    PathBuf::from(s)
}

/// A file writer that rotates itself once it grows past [`MAX_BYTES`].
#[derive(Clone)]
pub struct RotatingFile {
    inner: Arc<Mutex<RotState>>,
}

struct RotState {
    path: PathBuf,
    file: File,
    written: u64,
}

impl RotatingFile {
    pub fn open(path: &Path) -> io::Result<Self> {
        rotate_if_needed(path, MAX_BYTES, KEEP)?;
        let file = open_append(path)?;
        let written = file.metadata()?.len();
        Ok(Self {
            inner: Arc::new(Mutex::new(RotState {
                path: path.to_path_buf(),
                file,
                written,
            })),
        })
    }
}

fn open_append(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

impl io::Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut st = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("log writer poisoned"))?;
        if st.written > MAX_BYTES {
            let path = st.path.clone();
            rotate_if_needed(&path, MAX_BYTES, KEEP)?;
            st.file = open_append(&path)?;
            st.written = 0;
        }
        let n = st.file.write(buf)?;
        st.written += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        let mut st = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("log writer poisoned"))?;
        st.file.flush()
    }
}

impl<'a> MakeWriter<'a> for RotatingFile {
    type Writer = RotatingFile;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Where logs go.
pub enum Target<'a> {
    Stderr,
    File(&'a Path),
}

/// Install the global subscriber. `RUST_LOG` overrides `level`.
pub fn init(level: &str, target: Target<'_>) -> io::Result<()> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(format!("{level},hyper=warn,hyper_util=warn")));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true);
    let res = match target {
        Target::Stderr => builder.with_writer(io::stderr).try_init(),
        Target::File(p) => builder
            .with_ansi(false)
            .with_writer(RotatingFile::open(p)?)
            .try_init(),
    };
    res.map_err(|e| io::Error::other(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn rotation_keeps_n_files() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("x.log");
        for round in 0..5 {
            fs::write(&log, vec![b'a'; 20 + round]).unwrap();
            assert!(rotate_if_needed(&log, 10, 3).unwrap());
        }
        assert!(!log.exists());
        assert_eq!(fs::metadata(numbered(&log, 1)).unwrap().len(), 24);
        assert_eq!(fs::metadata(numbered(&log, 3)).unwrap().len(), 22);
        assert!(!numbered(&log, 4).exists());
        fs::write(&log, b"small").unwrap();
        assert!(!rotate_if_needed(&log, 10, 3).unwrap());
    }

    #[test]
    fn rotating_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("d.log");
        let mut w = RotatingFile::open(&log).unwrap();
        w.write_all(b"hello\n").unwrap();
        w.flush().unwrap();
        let mode = fs::metadata(&log).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
