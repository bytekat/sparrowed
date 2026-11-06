#!/bin/sh
# Vulnerability gate: grype over the SBOMs. Fails on ANY finding (every
# severity, with or without an upstream fix) unless it is triaged in
# security/triage.toml (non-expired entries become grype ignore rules).
set -eu
cd "$(dirname "$0")/.."
out=build/sbom
cargo xtask grype-config >"$out/grype.yaml"
rc=0
for f in guest extras host-tools rust app; do
	echo "== grype: $f"
	grype "sbom:$out/$f.spdx.json" -q -c "$out/grype.yaml" \
		-o "json=$out/$f.grype.json" -o "table=$out/$f.grype.txt"
	n=$(jq '.matches | length' "$out/$f.grype.json")
	ign=$(jq '.ignoredMatches // [] | length' "$out/$f.grype.json")
	echo "   findings: $n (triaged and ignored: $ign)"
	if [ "$n" -gt 0 ]; then
		jq -r '.matches[] | "   \(.vulnerability.severity)\t\(.vulnerability.id)\t\(.artifact.name) \(.artifact.version)\tfix: \(.vulnerability.fix.versions // [] | join(",") | if . == "" then "none" else . end)"' \
			"$out/$f.grype.json" | sort -u
		rc=1
	fi
done
[ $rc -eq 0 ] && echo "scan: no untriaged vulnerabilities" || echo "scan: FAILED (see build/sbom/*.grype.txt)"
exit $rc
