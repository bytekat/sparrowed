# Release signing keys

Every update sparrowed installs must be signed with the project's secret
release key; the matching public keys are compiled into `sparrowed-daemon`
(`RELEASE_KEYS` in `crates/sparrowed-update/src/keys.rs`) and written into each
`install.sh` (from `current.pub` here).

There are two keys (decision S1, option A):

| Key id | Role | Where the secret half lives |
| --- | --- | --- |
| `sparrowed-2026a` | Main key: signs every release | Password-protected backups offline (password manager + USB stick); a password-free copy as the `MINISIGN_SECRET_KEY` secret of the GitHub `release` and `resign` environments |
| `sparrowed-2026b` | Standby: trusted by every install, used only if the main key is lost or leaks | Password-protected backups offline only |

The secret keys never touch a repository or this Mac's disk: `make-keys.sh`
creates them on a RAM disk that is erased when ejected.

## Created 6 Dec 2026

| Key id | minisign key id | Public key file |
| --- | --- | --- |
| `sparrowed-2026a` (main) | `B39C388C9275ED64` | `current.pub` |
| `sparrowed-2026b` (standby) | `202866C106E6E664` | `standby.pub` |

Made with `make-keys.sh` (re-run it only to make new keys). Both public keys
are in `RELEASE_KEYS`; a unit test keeps the files and the list in sync, and
`release/sign.sh` verifies every signature against `current.pub`, so a GitHub
secret that is not the main key fails the job instead of shipping.

## If the main key is lost or leaks

Sign the next release with the standby key (`KEY_ID=sparrowed-2026b`, its
secret in the GitHub environments, `PUBKEY=release/keys/standby.pub` for
sign.sh, or swap `current.pub` and `standby.pub`), and in that release remove
`sparrowed-2026a` from `RELEASE_KEYS` and add a new standby. Installed copies
that have not updated yet still trust the old key, so after a leak also
publish an advisory telling users to update.
