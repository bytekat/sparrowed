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
//! **Before the first release:** the maintainer follows
//! `release/keys/README.md`, adds both public keys below and commits the main
//! public key as `release/keys/current.pub` (`make-install.sh` reads it into
//! each `install.sh`). Until then the list is empty and every manifest is
//! rejected (fail closed).

/// `(key_id, minisign public key in base64)`.
pub const RELEASE_KEYS: &[(&str, &str)] = &[];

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
