#!/bin/sh
# Make the release signing keys (decision S1, option A). Run this yourself;
# it never uploads anything and nothing it creates touches a repository.
#
# It creates a 16 MB RAM disk, generates a main key (sparrowed-2026a) and a
# standby key (sparrowed-2026b), each protected by its own password, plus a
# password-free copy of the main key for GitHub Actions. When you eject the
# RAM disk, everything on it is gone, so back the keys up first (the steps
# are printed at the end).
set -eu
vol=/Volumes/SparrowedKeys
command -v minisign >/dev/null || { echo "install minisign first: brew install minisign"; exit 1; }
[ ! -e "$vol" ] || { echo "$vol already exists; eject it first: hdiutil detach $vol"; exit 1; }
# 16 MB, HFS+: APFS refuses volumes this small (error -69850).
dev=$(hdiutil attach -nomount ram://32768 | awk '{print $1}')
# If anything below fails, remove the RAM disk (and any partial key on it).
ok=0
trap '[ "$ok" = 1 ] || { cd /; hdiutil detach "$dev" -force >/dev/null 2>&1; echo "failed; the RAM disk was removed, nothing was kept"; }' EXIT
diskutil erasevolume HFS+ SparrowedKeys "$dev" >/dev/null
# Keep Spotlight from indexing the key files.
mdutil -i off "$vol" >/dev/null 2>&1 || true
cd "$vol"
umask 077

echo
echo "1/3  Main key (sparrowed-2026a). Choose a strong password and save it in your password manager."
minisign -G -p sparrowed-2026a.pub -s sparrowed-2026a.key
echo
echo "2/3  Standby key (sparrowed-2026b). Use a DIFFERENT password and save it too."
minisign -G -p sparrowed-2026b.pub -s sparrowed-2026b.key
echo
echo "3/3  Password-free copy of the main key for GitHub. Type the MAIN key's password:"
cp sparrowed-2026a.key ci-sparrowed-2026a.key
minisign -C -s ci-sparrowed-2026a.key -W

cat <<TXT

Done. The keys are on the RAM disk $vol (Finder shows it as SparrowedKeys).

A. Back up (both copies stay password-protected):
   - Attach sparrowed-2026a.key and sparrowed-2026b.key to an entry in your
     password manager.
   - Copy the same two files to a USB stick you keep somewhere safe.
   Never back up ci-sparrowed-2026a.key: it has no password.

B. GitHub: repo Settings > Environments. In BOTH "release" and "resign",
   add a secret named MINISIGN_SECRET_KEY:
     pbcopy < $vol/ci-sparrowed-2026a.key     # copies it; paste it as the secret value
     pbcopy < /dev/null                         # clears the clipboard afterwards

C. Public keys (safe to share). Send these two lines to Claude:
TXT
for k in sparrowed-2026a sparrowed-2026b; do printf '   %s %s\n' "$k" "$(tail -1 "$k.pub")"; done
cat <<TXT

D. When A to C are done, eject the RAM disk (this erases it):
     hdiutil detach $vol
TXT
ok=1
