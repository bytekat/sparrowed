//! Public keys trusted for update manifests, compiled into `sparrowed-daemon`.
//!
//! The private release key lives only in the protected GitHub `release`
//! environment (never on a developer machine). To rotate: add the next key
//! here one release before signing with it, then remove the old one.
//!
//! **Before the first release:** the maintainer generates the release key in
//! the `release` environment (`minisign -G`) and pastes its public key below
//! and into `release/install.sh`. Until then the list is empty and every
//! manifest is rejected (fail closed).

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
