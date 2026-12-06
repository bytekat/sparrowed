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

## Creating them (once, before the first release)

1. Run `release/keys/make-keys.sh` and follow what it prints (back up, add
   the GitHub secret, send the two public key lines to Claude, eject).
2. Claude then adds both public keys to `RELEASE_KEYS` and commits the main
   public key as `release/keys/current.pub`.

Until then the release, promote and resign jobs fail closed and the updater
rejects every manifest.

## If the main key is lost or leaks

Sign the next release with the standby key (`KEY_ID=sparrowed-2026b`, its
secret in the GitHub environments), and in that release remove
`sparrowed-2026a` from `RELEASE_KEYS` and add a new standby. Installed copies
that have not updated yet still trust the old key, so after a leak also
publish an advisory telling users to update.
