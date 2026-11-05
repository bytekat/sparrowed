//! The signed channel manifest (`channels/<channel>/manifest.json` plus
//! `manifest.json.minisig`).

use std::collections::BTreeMap;

use jiff::Timestamp;
use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};

use crate::UpdateError;

/// Accepted clock skew for `issued_at`.
const ISSUED_SKEW_SECS: i64 = 600;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    pub channel: String,
    pub issued_at: String,
    pub expires_at: String,
    pub key_id: String,
    #[serde(default)]
    pub app: Option<AppRelease>,
    #[serde(default)]
    pub guest: Option<GuestRelease>,
    #[serde(default)]
    pub security: Security,
    #[serde(default)]
    pub mirrors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppRelease {
    pub version: String,
    pub min_macos: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuestRelease {
    pub version: String,
    pub min_app: String,
    /// `Image`, `initramfs`, `root`.
    pub files: BTreeMap<String, Artifact>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Artifact {
    /// zstd-compressed artifact.
    pub url: String,
    /// sha256 of the bytes at `url`.
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Security {
    #[serde(default)]
    pub advisories: Vec<String>,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub prompt_restart: bool,
}

/// What is installed now.
#[derive(Debug, Clone)]
pub struct Installed {
    pub app: String,
    pub guest: Option<String>,
}

/// What a verified manifest offers beyond what is installed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Offer {
    pub guest: Option<GuestRelease>,
    pub app: Option<AppRelease>,
}

pub const GUEST_FILES: [&str; 3] = ["Image", "initramfs", "root"];

/// Parse a guest/app version (`2026.11.1`, `1.2.0`) for ordering.
pub fn parse_version(v: &str) -> Result<semver::Version, UpdateError> {
    semver::Version::parse(v.trim_start_matches('v'))
        .map_err(|e| UpdateError::Malformed(format!("version {v:?}: {e}")))
}

fn ts(s: &str, field: &str) -> Result<Timestamp, UpdateError> {
    s.parse::<Timestamp>()
        .map_err(|e| UpdateError::Malformed(format!("{field} {s:?}: {e}")))
}

/// Verify `raw` (the exact manifest bytes) against `sig` (the `.minisig`
/// text) and the trusted keys, then check channel, validity window and
/// versions. Returns the manifest and what it offers.
pub fn verify_manifest(
    raw: &[u8],
    sig: &str,
    keys: &[(String, String)],
    channel: &str,
    now: Timestamp,
    installed: &Installed,
) -> Result<(Manifest, Offer), UpdateError> {
    // 1. Signature over the raw bytes, before trusting any field. The key is
    //    chosen by the minisign key id embedded in the signature, then the
    //    manifest's `key_id` must name that same key.
    let signature = Signature::decode(sig).map_err(|e| UpdateError::BadSignature(e.to_string()))?;
    let mut verified_as = None;
    let mut last_err = None;
    for (id, b64) in keys {
        let Ok(pk) = PublicKey::from_base64(b64) else {
            continue;
        };
        match pk.verify(raw, &signature, false) {
            Ok(()) => {
                verified_as = Some(id.clone());
                break;
            }
            Err(e) => last_err = Some(e.to_string()),
        }
    }
    let Some(key_name) = verified_as else {
        if keys.is_empty() {
            return Err(UpdateError::UnknownKey(
                "(no trusted keys compiled in)".into(),
            ));
        }
        return Err(UpdateError::BadSignature(
            last_err.unwrap_or_else(|| "no trusted key matches".into()),
        ));
    };

    // 2. Content.
    let m: Manifest =
        serde_json::from_slice(raw).map_err(|e| UpdateError::Malformed(e.to_string()))?;
    if m.key_id != key_name {
        return Err(UpdateError::UnknownKey(m.key_id));
    }
    if m.schema != 1 {
        return Err(UpdateError::Schema(m.schema));
    }
    if m.channel != channel {
        return Err(UpdateError::Channel {
            got: m.channel,
            want: channel.into(),
        });
    }
    let expires = ts(&m.expires_at, "expires_at")?;
    if expires <= now {
        return Err(UpdateError::Expired(m.expires_at));
    }
    let issued = ts(&m.issued_at, "issued_at")?;
    if issued.as_second() > now.as_second() + ISSUED_SKEW_SECS {
        return Err(UpdateError::NotYetValid(m.issued_at));
    }

    // 3. Versions only move forward.
    let app_installed = parse_version(&installed.app)?;
    let mut offer = Offer::default();
    if let Some(app) = &m.app {
        let v = parse_version(&app.version)?;
        if v < app_installed {
            return Err(UpdateError::Downgrade {
                what: "app",
                offered: app.version.clone(),
                installed: installed.app.clone(),
            });
        }
        if v > app_installed {
            check_hex(&app.sha256, "app")?;
            check_size(app.size, "app")?;
            offer.app = Some(app.clone());
        }
    }
    if let Some(g) = &m.guest {
        let v = parse_version(&g.version)?;
        let newer = match &installed.guest {
            None => true,
            Some(cur) => {
                let cur_v = parse_version(cur)?;
                if v < cur_v {
                    return Err(UpdateError::Downgrade {
                        what: "guest image",
                        offered: g.version.clone(),
                        installed: cur.clone(),
                    });
                }
                v > cur_v
            }
        };
        if newer {
            let min_app = parse_version(&g.min_app)?;
            // The app that will run the guest: the offered app if any.
            let effective_app = offer
                .app
                .as_ref()
                .and_then(|a| parse_version(&a.version).ok())
                .unwrap_or(app_installed);
            if effective_app < min_app {
                return Err(UpdateError::AppTooOld {
                    guest: g.version.clone(),
                    min_app: g.min_app.clone(),
                    app: installed.app.clone(),
                });
            }
            for name in GUEST_FILES {
                let a = g.files.get(name).ok_or_else(|| {
                    UpdateError::Malformed(format!("guest.files has no {name:?}"))
                })?;
                check_hex(&a.sha256, name)?;
                check_size(a.size, name)?;
            }
            offer.guest = Some(g.clone());
        }
    }
    Ok((m, offer))
}

/// Signed artifact sizes cap downloads (a compromised mirror cannot fill
/// the disk before the sha256 check rejects the file).
pub const MAX_ARTIFACT: u64 = 2 << 30;

fn check_size(size: u64, what: &str) -> Result<(), UpdateError> {
    if size == 0 || size > MAX_ARTIFACT {
        return Err(UpdateError::Malformed(format!(
            "{what}: size {size} must be between 1 byte and {MAX_ARTIFACT}"
        )));
    }
    Ok(())
}

fn check_hex(s: &str, what: &str) -> Result<(), UpdateError> {
    if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(UpdateError::Malformed(format!(
            "{what}: sha256 {s:?} is not 64 hex digits"
        )))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // A throwaway keypair generated with `minisign -G -W` for these tests only
    // (it signs nothing real). Signatures below were made with
    // `minisign -S -s test.key -m manifest.json`.
    pub const TEST_PUB: &str = include_str!("../testdata/test.pub.b64");
    pub const OTHER_PUB: &str = include_str!("../testdata/other.pub.b64");

    fn now() -> Timestamp {
        "2026-11-06T00:00:00Z".parse().unwrap()
    }

    fn keys() -> Vec<(String, String)> {
        vec![("test".into(), TEST_PUB.trim().into())]
    }

    fn installed() -> Installed {
        Installed {
            app: "0.1.0".into(),
            guest: Some("2026.11.1".into()),
        }
    }

    fn fixture(name: &str) -> (Vec<u8>, String) {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/");
        let raw = std::fs::read(format!("{dir}{name}.json")).unwrap();
        let sig = std::fs::read_to_string(format!("{dir}{name}.json.minisig")).unwrap();
        (raw, sig)
    }

    #[test]
    fn accepts_valid_newer_guest() {
        let (raw, sig) = fixture("good");
        let (m, offer) =
            verify_manifest(&raw, &sig, &keys(), "stable", now(), &installed()).unwrap();
        assert_eq!(m.key_id, "test");
        assert_eq!(offer.guest.unwrap().version, "2026.11.2");
        assert!(offer.app.is_none(), "same app version is not an update");
    }

    #[test]
    fn up_to_date_is_not_an_error() {
        let (raw, sig) = fixture("good");
        let inst = Installed {
            app: "0.1.0".into(),
            guest: Some("2026.11.2".into()),
        };
        let (_, offer) = verify_manifest(&raw, &sig, &keys(), "stable", now(), &inst).unwrap();
        assert_eq!(offer, Offer::default());
    }

    #[test]
    fn rejects_tampered_manifest() {
        let (mut raw, sig) = fixture("good");
        let s = String::from_utf8(raw.clone())
            .unwrap()
            .replace("2026.11.2", "2026.11.9");
        raw = s.into_bytes();
        let e = verify_manifest(&raw, &sig, &keys(), "stable", now(), &installed()).unwrap_err();
        assert!(matches!(e, UpdateError::BadSignature(_)), "{e}");
    }

    #[test]
    fn rejects_signature_from_untrusted_key() {
        let (raw, sig) = fixture("good");
        let other = vec![("test".to_string(), OTHER_PUB.trim().to_string())];
        let e = verify_manifest(&raw, &sig, &other, "stable", now(), &installed()).unwrap_err();
        assert!(matches!(e, UpdateError::BadSignature(_)), "{e}");
    }

    #[test]
    fn rejects_when_no_keys_are_compiled_in() {
        let (raw, sig) = fixture("good");
        let e = verify_manifest(&raw, &sig, &[], "stable", now(), &installed()).unwrap_err();
        assert!(matches!(e, UpdateError::UnknownKey(_)), "{e}");
    }

    #[test]
    fn rejects_garbage_signature() {
        let (raw, _) = fixture("good");
        let e = verify_manifest(
            &raw,
            "not a minisig",
            &keys(),
            "stable",
            now(),
            &installed(),
        )
        .unwrap_err();
        assert!(matches!(e, UpdateError::BadSignature(_)), "{e}");
    }

    #[test]
    fn rejects_expired_manifest() {
        let (raw, sig) = fixture("good");
        let later: Timestamp = "2026-12-31T00:00:00Z".parse().unwrap();
        let e = verify_manifest(&raw, &sig, &keys(), "stable", later, &installed()).unwrap_err();
        assert!(matches!(e, UpdateError::Expired(_)), "{e}");
    }

    #[test]
    fn rejects_manifest_from_the_future() {
        let (raw, sig) = fixture("good");
        let earlier: Timestamp = "2026-10-01T00:00:00Z".parse().unwrap();
        let e = verify_manifest(&raw, &sig, &keys(), "stable", earlier, &installed()).unwrap_err();
        assert!(matches!(e, UpdateError::NotYetValid(_)), "{e}");
    }

    #[test]
    fn rejects_guest_downgrade() {
        let (raw, sig) = fixture("good");
        let inst = Installed {
            app: "0.1.0".into(),
            guest: Some("2026.12.0".into()),
        };
        let e = verify_manifest(&raw, &sig, &keys(), "stable", now(), &inst).unwrap_err();
        assert!(
            matches!(
                e,
                UpdateError::Downgrade {
                    what: "guest image",
                    ..
                }
            ),
            "{e}"
        );
    }

    #[test]
    fn rejects_app_downgrade() {
        let (raw, sig) = fixture("good");
        let inst = Installed {
            app: "9.0.0".into(),
            guest: Some("2026.11.1".into()),
        };
        let e = verify_manifest(&raw, &sig, &keys(), "stable", now(), &inst).unwrap_err();
        assert!(
            matches!(e, UpdateError::Downgrade { what: "app", .. }),
            "{e}"
        );
    }

    #[test]
    fn rejects_wrong_channel() {
        let (raw, sig) = fixture("good");
        let e = verify_manifest(&raw, &sig, &keys(), "beta", now(), &installed()).unwrap_err();
        assert!(matches!(e, UpdateError::Channel { .. }), "{e}");
    }

    #[test]
    fn versions_order_numerically() {
        assert!(parse_version("2026.11.10").unwrap() > parse_version("2026.11.9").unwrap());
        assert!(parse_version("v1.2.0").unwrap() > parse_version("1.1.9").unwrap());
        assert!(parse_version("latest").is_err());
    }
}
