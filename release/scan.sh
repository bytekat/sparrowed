#!/bin/sh
# Vulnerability gate: grype over the SBOMs. Fails on Critical or High
# findings that have a fix available, unless triaged in security/triage.toml
# (non-expired entries become grype ignore rules).
set -eu
cd "$(dirname "$0")/.."
out=build/sbom
cargo xtask grype-config >"$out/grype.yaml"
rc=0
for f in guest kernel host-tools rust app; do
	echo "== grype: $f"
	if ! grype "sbom:$out/$f.spdx.json" -q -c "$out/grype.yaml" --only-fixed --fail-on high \
		-o table --file "$out/$f.grype.txt"; then
		rc=1
	fi
	grep -cE "Critical|High" "$out/$f.grype.txt" | sed 's/^/   critical+high with fix: /' || true
done
[ $rc -eq 0 ] && echo "scan: no untriaged Critical/High vulnerabilities with a fix" || echo "scan: FAILED (see build/sbom/*.grype.txt)"
exit $rc
