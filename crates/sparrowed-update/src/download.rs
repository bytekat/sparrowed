//! Downloads through the system `curl` (HTTPS only, system trust store),
//! sha256 verification and zstd decompression.
//!
//! Every artifact is hashed after download; a mismatch from one source falls
//! through to the next mirror and is never installed.

use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use crate::UpdateError;

const CURL: &str = "/usr/bin/curl";

/// Plain HTTP is accepted only for 127.0.0.1 in `test-keys` builds (the
/// local manifest server used by the e2e suite).
fn proto_for(url: &str) -> Result<&'static str, UpdateError> {
    if url.starts_with("https://") {
        return Ok("=https");
    }
    #[cfg(feature = "test-keys")]
    if url.starts_with("http://127.0.0.1:") {
        return Ok("=http");
    }
    Err(UpdateError::Download(format!(
        "refusing non-HTTPS URL {url}"
    )))
}

fn curl(url: &str) -> Result<Command, UpdateError> {
    let mut c = Command::new(CURL);
    c.args([
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        proto_for(url)?,
        "--proto-redir",
        "=https",
        "--retry",
        "2",
        "--connect-timeout",
        "15",
        "--max-time",
        "1800",
        "--user-agent",
        concat!("sparrowed/", env!("CARGO_PKG_VERSION")),
    ]);
    Ok(c)
}

/// GET a small document (the manifest and its signature).
pub fn fetch_bytes(url: &str, max: usize) -> Result<Vec<u8>, UpdateError> {
    let out = curl(url)?
        .arg("--max-filesize")
        .arg(max.to_string())
        .arg(url)
        .output()
        .map_err(|e| UpdateError::Download(format!("running curl: {e}")))?;
    if !out.status.success() {
        return Err(UpdateError::Download(format!(
            "{url}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

pub fn sha256_file(p: &Path) -> Result<String, UpdateError> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Download `urls[0]` (falling back to the others) into `dest` and verify
/// its sha256. On every failure `dest` is removed.
pub fn fetch_verified(
    urls: &[String],
    sha256: &str,
    size: u64,
    dest: &Path,
) -> Result<(), UpdateError> {
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut last = UpdateError::Download("no download URL".into());
    for url in urls {
        let _ = std::fs::remove_file(dest);
        debug!(%url, "downloading");
        let st = curl(url)?
            .arg("--max-filesize")
            .arg(size.to_string())
            .arg("--output")
            .arg(dest)
            .arg(url)
            .status();
        match st {
            Ok(s) if s.success() => {}
            Ok(s) => {
                warn!(%url, status = %s, "download failed; trying the next mirror");
                // curl exit 63: --max-filesize exceeded (aborted early).
                last = if s.code() == Some(63) {
                    UpdateError::Download(format!(
                        "{url}: larger than the {size} bytes the signed manifest says; download aborted"
                    ))
                } else {
                    UpdateError::Download(format!("{url}: curl exited with {s}"))
                };
                let _ = std::fs::remove_file(dest);
                continue;
            }
            Err(e) => {
                last = UpdateError::Download(format!("running curl: {e}"));
                continue;
            }
        }
        let len = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
        if len != size {
            warn!(%url, len, size, "size differs from the signed manifest; trying the next mirror");
            last = UpdateError::Download(format!("{url}: got {len} bytes, manifest says {size}"));
            continue;
        }
        let got = sha256_file(dest)?;
        if got.eq_ignore_ascii_case(sha256) {
            return Ok(());
        }
        warn!(%url, "sha256 mismatch; trying the next mirror");
        last = UpdateError::Checksum {
            file: name.clone(),
            expected: sha256.to_string(),
            got,
        };
    }
    let _ = std::fs::remove_file(dest);
    Err(last)
}

/// Decompress a `.zst` file.
pub fn unzstd(src: &Path, dst: &Path) -> Result<(), UpdateError> {
    let input = std::io::BufReader::new(std::fs::File::open(src)?);
    let mut dec = ruzstd::decoding::StreamingDecoder::new(input)
        .map_err(|e| UpdateError::Slot(format!("{}: not zstd: {e}", src.display())))?;
    let mut out = std::io::BufWriter::new(std::fs::File::create(dst)?);
    std::io::copy(&mut dec, &mut out)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_is_allowed() {
        assert!(proto_for("https://example.com/x").is_ok());
        assert!(proto_for("ftp://example.com/x").is_err());
        assert!(proto_for("http://example.com/x").is_err());
        #[cfg(not(feature = "test-keys"))]
        assert!(proto_for("http://127.0.0.1:8000/x").is_err());
    }

    #[test]
    fn file_urls_and_checksums() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out");
        // A URL curl cannot fetch (refused scheme) -> error, nothing left behind.
        let r = fetch_verified(
            &["http://example.invalid/x".into()],
            &"0".repeat(64),
            1,
            &dest,
        );
        assert!(r.is_err());
        assert!(!dest.exists());
        std::fs::write(&dest, b"hello").unwrap();
        assert_eq!(
            sha256_file(&dest).unwrap(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn decompresses_zstd() {
        // `printf 'sparrowed\n' | zstd -19`
        let frame: &[u8] = &[
            0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x68, 0x51, 0x00, 0x00, 0x73, 0x70, 0x61, 0x72, 0x72,
            0x6f, 0x77, 0x65, 0x64, 0x0a, 0x92, 0x68, 0x5c, 0x45,
        ];
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("a.zst");
        let dst = tmp.path().join("a");
        std::fs::write(&src, frame).unwrap();
        unzstd(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"sparrowed\n");
        std::fs::write(&src, b"not zstd").unwrap();
        assert!(unzstd(&src, &dst).is_err());
    }
}
