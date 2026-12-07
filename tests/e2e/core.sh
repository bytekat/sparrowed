#!/bin/sh
# Core end-to-end checklist against the installed sparrowed (~/.sparrowed):
# cold start, hello-world from a stopped VM, Compose sample, bind mounts,
# amd64 via Rosetta, ports on 127.0.0.1 only, loopback-bound ports, idle stop,
# git-URL build message, clock resync, idle memory. Every docker command targets sparrowed
# explicitly (DOCKER_HOST); the user's current Docker context is untouched.
set -eu
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
export DOCKER_HOST=unix://$HOME/.sparrowed/run/docker.sock
unset DOCKER_CONTEXT
S=$HOME/.sparrowed/bin/sparrowed
D=$HOME/.sparrowed/bin/docker
DC=$HOME/.sparrowed/bin/docker-compose
G=$repo/tests/e2e/guest-exec.sh
pass=0
fail=0
ok() { pass=$((pass + 1)); echo "PASS: $*"; }
bad() { fail=$((fail + 1)); echo "FAIL: $*"; }
ms() { python3 -c 'import time; print(int(time.time()*1000))'; }

"$S" start >/dev/null

echo "== cold start (3 runs)"
worst=0
for i in 1 2 3; do
	"$S" stop >/dev/null
	"$S" start >/dev/null
	b=$("$S" status --json | python3 -c 'import sys,json; print(json.load(sys.stdin)["last_boot_ms"])')
	echo "   cold start $i: ${b} ms"
	[ "$b" -gt "$worst" ] && worst=$b
done
[ "$worst" -le 3000 ] && ok "cold start to Docker ready <= 3 s (worst ${worst} ms)" || bad "cold start ${worst} ms > 3 s"

echo "== hello-world from a stopped VM"
"$D" pull -q hello-world >/dev/null
"$S" stop >/dev/null
t0=$(ms)
"$D" run --rm hello-world | grep -q "Hello from Docker" && hw=ok || hw=bad
t1=$(ms)
el=$((t1 - t0))
[ "$hw" = ok ] && [ "$el" -lt 5000 ] && ok "hello-world from stopped VM in ${el} ms (< 5 s)" || bad "hello-world from stopped VM: $hw, ${el} ms"

echo "== Compose sample (web + Postgres + Redis)"
if ! (cd tests/e2e/compose && "$DC" --project-directory . -f compose.yaml up -d --build --wait >"$repo/build/e2e-compose.log" 2>&1); then
	bad "docker compose up failed:"
	tail -20 "$repo/build/e2e-compose.log" | sed 's/^/   /'
fi
# Check the body too: another program on this Mac may also serve port 8080.
body=$(curl -s -w ' %{http_code}' http://localhost:8080/ || true)
case "$body" in *'"postgres"'*' 200') ok "curl localhost:8080 -> 200 from the Compose app" ;; *) bad "curl localhost:8080 -> $body" ;; esac
# Only sparrowed's own listeners count (gvproxy forwards published ports).
l=$(lsof -nP -iTCP:8080 -sTCP:LISTEN | awk 'NR>1 && $1 ~ /^(gvproxy|sparrowed)/ {print $9}' | sort -u | tr '\n' ' ')
others=$(lsof -nP -iTCP:8080 -sTCP:LISTEN | awk 'NR>1 && $1 !~ /^(gvproxy|sparrowed)/ {print $1 "(" $2 ") " $9}' | sort -u | tr '\n' ' ')
[ -n "$others" ] && echo "   note: other programs also listen on 8080: $others"
case "$l" in
"") bad "sparrowed does not listen on 8080" ;;
*"*:8080"* | *"0.0.0.0:8080"* | *"[::]:8080"*) bad "port 8080 listens beyond loopback: $l" ;;
*) ok "port 8080 listens on loopback only: $l" ;;
esac
(cd tests/e2e/compose && "$DC" --project-directory . -f compose.yaml down >/dev/null 2>&1)

echo "== loopback-bound published port (-p 127.0.0.1:8082:80)"
"$D" run -d --rm --name e2e-lo -p 127.0.0.1:8082:80 nginx:alpine >/dev/null
sleep 2
code=$(curl -s -o /dev/null -w '%{http_code}' http://localhost:8082/)
"$D" stop -t 1 e2e-lo >/dev/null
[ "$code" = 200 ] && ok "127.0.0.1-bound port reachable from the Mac" || bad "127.0.0.1-bound port -> $code"

echo "== bind mount at the same absolute path"
B=$repo/build/e2e-bind
mkdir -p "$B"
echo "from-mac" >"$B/mac.txt"
"$D" run --rm -v "$B:$B" -w "$B" alpine:3.24 sh -c 'cat mac.txt > seen-in-container.txt; echo from-container > container.txt'
[ "$(cat "$B/seen-in-container.txt")" = from-mac ] && ok "Mac file visible in container" || bad "Mac -> container"
[ "$(cat "$B/container.txt")" = from-container ] && ok "container write visible on the Mac" || bad "container -> Mac"

echo "== linux/amd64 through Rosetta"
m=$("$D" run --rm --platform linux/amd64 alpine:3.24 uname -m)
[ "$m" = x86_64 ] && ok "uname -m on linux/amd64 = x86_64" || bad "uname -m = $m"

echo "== docker build from a git URL explains the clone-first workaround"
# No git in the VM (decision #14); the stand-in must reach the user, not
# BuildKit's "unknown scheme git". Fails before any network access.
out=$("$D" build -q https://github.com/docker-library/hello-world.git 2>&1 || true)
case "$out" in
*"Clone it on your Mac"*) ok "git URL build shows the clone-first message" ;;
*) bad "git URL build: $(echo "$out" | grep -m1 ERROR)" ;;
esac

echo "== clock resync"
"$G" date -u -s "$(date -u -v-1H '+%Y-%m-%d %H:%M:%S')" >/dev/null 2>&1
synced=no
for i in $(seq 1 30); do
	sleep 3
	g=$("$G" date -u +%s 2>/dev/null)
	d=$(($(date -u +%s) - g))
	[ "${d#-}" -le 2 ] && synced=yes && break
done
[ "$synced" = yes ] && ok "guest clock skewed by 1 h re-synced (drift ${d}s)" || bad "clock not re-synced"

echo "== idle memory"
mem=$(ps -o rss= -p "$(pgrep -x sparrowed-daemon | head -1)","$(pgrep -x gvproxy | head -1)" | awk '{s+=$1} END {printf "%d", s/1024}')
[ "$mem" -lt 60 ] && ok "sparrowed-daemon + gvproxy = ${mem} MB (< 60 MB)" || bad "sparrowed-daemon + gvproxy = ${mem} MB"

echo "== idle stop (1 minute) and on-demand restart"
"$S" config set vm.idle_stop 1m >/dev/null
stopped=no
for i in $(seq 1 40); do
	sleep 3
	"$S" status | grep -q "^Engine: *stopped" && stopped=yes && break
done
"$S" config unset vm.idle_stop >/dev/null
[ "$stopped" = yes ] && ok "idle stop fired" || bad "idle stop did not fire"
vz=$(pgrep -f "com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS" | grep -c . || true)
echo "   VZ VM processes while stopped: $vz (Docker Desktop's own VM counts as 1 if it runs)"
"$D" ps >/dev/null && "$S" status | grep -q "^Engine: *running" && ok "docker ps booted the VM again" || bad "on-demand restart"

echo
echo "MANUAL: clock after real sleep: pmset sleepnow; wake; then compare \`tests/e2e/guest-exec.sh date -u\` with \`date -u\` (< 2 s)."
echo "core e2e: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
