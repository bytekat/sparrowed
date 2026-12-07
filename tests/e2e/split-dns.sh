#!/bin/sh
# Split DNS as corporate VPNs set it up: macOS sends one domain to its own DNS
# server (/etc/resolver/<domain>, the same mechanism VPN clients use). Checks
# that containers, including musl/Alpine ones that ask for A and AAAA at once,
# resolve such names through sparrowed (gvproxy follows the macOS resolver).
#
# Needs a one-time rule, created with admin rights (sudo is never used here):
#   sudo sh -c 'printf "nameserver 127.0.0.1\nport 15353\n" > /etc/resolver/sparrowed-test.internal'
# Remove it afterwards: sudo rm /etc/resolver/sparrowed-test.internal
# Without the rule the test is skipped.
set -eu
repo=$(cd "$(dirname "$0")/../.." && pwd)
export DOCKER_HOST=unix://$HOME/.sparrowed/run/docker.sock
unset DOCKER_CONTEXT
S=$HOME/.sparrowed/bin/sparrowed
D=$HOME/.sparrowed/bin/docker
ZONE=sparrowed-test.internal
RULE=/etc/resolver/$ZONE
if ! grep -q 'port 15353' "$RULE" 2>/dev/null; then
	echo "SKIP: split DNS (no $RULE; see the header of this script)"
	exit 0
fi
pass=0
fail=0
ok() { pass=$((pass + 1)); echo "PASS: $*"; }
bad() { fail=$((fail + 1)); echo "FAIL: $*"; }

log=$repo/build/e2e-testdns.log
python3 -I "$repo/tests/e2e/testdns.py" "$ZONE" 15353 >"$log" 2>&1 &
dns=$!
trap 'kill $dns 2>/dev/null || true' EXIT
sleep 1
"$S" start >/dev/null

name=app.$ZONE
[ "$(dscacheutil -q host -a name "$name" | awk '/ip_address/ {print $2; exit}')" = 10.99.0.7 ] &&
	ok "the Mac resolves $name through $RULE" || bad "the Mac does not resolve $name (is the rule loaded?)"
out=$("$D" run --rm node:22-alpine node -e "require('dns').lookup('$name',{all:true},(e,a)=>console.log(e?e.code:a.map(x=>x.address).join(' ')))" 2>&1)
[ "$out" = 10.99.0.7 ] && ok "Alpine/musl (node, A+AAAA): $name -> $out" || bad "Alpine/musl (node): $name -> $out"
out=$("$D" run --rm debian:bookworm-slim getent ahosts "$name" 2>&1 | awk 'NR==1 {print $1}')
[ "$out" = 10.99.0.7 ] && ok "Debian/glibc: $name -> $out" || bad "Debian/glibc: $name -> $out"
out=$("$D" run --rm alpine:3.24 nslookup "$name" 2>&1)
case "$out" in *NXDOMAIN*) bad "nslookup $name reports NXDOMAIN for some record type" ;; *10.99.0.7*) ok "nslookup $name: A answered, no NXDOMAIN" ;; *) bad "nslookup $name: $out" ;; esac
out=$("$D" run --rm node:22-alpine node -e "require('dns').lookup('github.com',(e,a)=>console.log(e?e.code:'ok'))" 2>&1)
[ "$out" = ok ] && ok "public names still resolve" || bad "github.com -> $out"
out=$("$D" run --rm node:22-alpine node -e "require('dns').lookup('does-not-exist.invalid',(e,a)=>console.log(e?e.code:a))" 2>&1)
[ "$out" = ENOTFOUND ] && ok "unknown names still fail" || bad "does-not-exist.invalid -> $out"

echo
echo "split-dns e2e: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
