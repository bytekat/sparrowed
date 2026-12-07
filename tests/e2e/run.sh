#!/bin/sh
# `make e2e`: the Mac-only end-to-end suite (boots VMs). Needs `make guest`,
# `make host-tools` and an installed dev build (`make install-dev`).
set -u
here=$(cd "$(dirname "$0")" && pwd)
results=""
rc=0
for t in core update fresh-install app-update repair-disk split-dns; do
	echo "################ $t"
	if "$here/$t.sh"; then results="$results\n  PASS  $t"; else results="$results\n  FAIL  $t"; rc=1; fi
done
printf "\ne2e summary:$results\n"
exit $rc
