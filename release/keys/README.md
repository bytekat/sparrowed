# Release public keys

`current.pub` is the minisign public key whose secret half lives only in the
protected GitHub `release` environment (`MINISIGN_SECRET_KEY`). It is used by
CI to verify manifests before re-signing them (resign.yml) and is embedded in
`install.sh`. Keep it in sync with `RELEASE_KEYS` in
`crates/sparrowed-update/src/keys.rs`.

**Not created yet** (see docs/DECISIONS.md #12): the maintainer generates the
key in the release environment, commits `current.pub` here and pastes the
base64 line into `keys.rs`. Until then the release, promote and resign jobs
fail closed.
