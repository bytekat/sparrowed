//! Public keys trusted for update manifests, compiled into `sparrowed-daemon`.
//!
//! The private release key is made by the maintainer on a RAM disk outside
//! any repository (decision S1), backed up offline with a password, and kept
//! for CI only in the protected GitHub `release` and `resign` environments.
//! It never touches a repository. There are two keys: a main key that signs,
//! and a standby that can take over if the main key is lost or leaks. To
//! rotate: add the next key here one release before signing with it, then
//! remove the old one.
//!
//! The main key's public half is also `release/keys/current.pub`
//! (`make-install.sh` reads it into each `install.sh`, and `release/sign.sh`
//! checks every signature against it), the standby's is
//! `release/keys/standby.pub`. A test keeps those files and this list in sync.

/// `(key_id, minisign public key in base64)`.
/// The first entry is the key releases are signed with.
pub const RELEASE_KEYS: &[(&str, &str)] = &[
    // Main, minisign key id B39C388C9275ED64 (created 6 Dec 2026).
    (
        "sparrowed-2026a",
        "RWTtdZKMOJyz0/Ni4uWiVQZJmkwbJp8tTdjm/5yibMyxvU1iw9bbQ1Nl",
    ),
    // Standby, minisign key id 202866C106E6E664 (created 6 Dec 2026).
    (
        "sparrowed-2026b",
        "RWTm5gbBZiggAEyQbkeXjx1RWIEiNgtjRTyOLWDKkmZPNIvdkICU/ONz",
    ),
];

/// Keys to trust: the compiled-in release keys, plus (only in builds with the
/// `test-keys` feature) `$SPARROWED_UPDATE_TEST_PUBKEY` as key id `test`.
pub fn trusted() -> Vec<(String, String)> {
    #[allow(unused_mut)]
    let mut keys: Vec<(String, String)> = RELEASE_KEYS
        .iter()
        .map(|(id, k)| (id.to_string(), k.to_string()))
        .collect();
    #[cfg(feature = "test-keys")]
    if let Ok(k) = std::env::var("SPARROWED_UPDATE_TEST_PUBKEY") {
        keys.push(("test".into(), k));
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::RELEASE_KEYS;
    use minisign_verify::PublicKey;
    use std::path::Path;

    fn pub_file(name: &str) -> String {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../release/keys");
        let text = std::fs::read_to_string(root.join(name)).unwrap();
        text.lines().nth(1).unwrap().trim().to_string()
    }

    #[test]
    fn release_keys_are_valid_and_distinct() {
        assert_eq!(RELEASE_KEYS.len(), 2, "a main key and a standby");
        for (id, b64) in RELEASE_KEYS {
            assert!(
                PublicKey::from_base64(b64).is_ok(),
                "{id} is not a minisign public key"
            );
        }
        assert_ne!(RELEASE_KEYS[0].1, RELEASE_KEYS[1].1);
        assert_ne!(RELEASE_KEYS[0].0, RELEASE_KEYS[1].0);
    }

    #[test]
    fn pub_files_match_release_keys() {
        assert_eq!(pub_file("current.pub"), RELEASE_KEYS[0].1);
        assert_eq!(pub_file("standby.pub"), RELEASE_KEYS[1].1);
    }

    #[test]
    fn manifest_default_key_id_is_the_main_key() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../release/make-manifest.sh");
        let script = std::fs::read_to_string(root).unwrap();
        assert!(script.contains(&format!("key_id=${{KEY_ID:-{}}}", RELEASE_KEYS[0].0)));
    }
}
