#!/bin/sh
# Run a command in the guest's root namespaces (debug/e2e helper; the guest
# has no SSH or getty by design). Requires the engine to be running.
#   tests/e2e/guest-exec.sh cat /proc/swaps
set -eu
DOCKER_HOST=${DOCKER_HOST:-unix://$HOME/.sparrowed/run/docker.sock}
export DOCKER_HOST
exec "$HOME/.sparrowed/bin/docker" run --rm --privileged --pid=host --net=host alpine:3.24 \
	nsenter -t 1 -m -u -n -i "$@"
