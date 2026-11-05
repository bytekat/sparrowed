#!/bin/sh
# Guest smoke test for CI (ubuntu-24.04-arm): boot the image in QEMU and wait
# until the agent reports that dockerd answers /_ping. The agent writes a
# "sparrowed-agent: docker ready" notice to the kernel log, which QEMU's
# serial console shows. Uses KVM when available, TCG otherwise.
#
#   tests/smoke/qemu-smoke.sh build/guest
set -eu
dir=${1:?usage: qemu-smoke.sh <guest dir>}
timeout=${SMOKE_TIMEOUT:-240}
work=$(mktemp -d)
trap 'kill $qpid 2>/dev/null || true; rm -rf "$work"' EXIT

truncate -s 8G "$work/data.img"
accel=tcg
cpu=max
if [ -w /dev/kvm ]; then accel=kvm; cpu=host; fi

qemu-system-aarch64 -M virt -accel "$accel" -cpu "$cpu" -smp 2 -m 2048 -nographic \
	-kernel "$dir/Image" -initrd "$dir/initramfs" \
	-append "console=ttyAMA0 loglevel=5" \
	-drive "if=none,id=root,format=raw,readonly=on,file=$dir/root.erofs" -device virtio-blk-pci,drive=root \
	-drive "if=none,id=data,format=raw,file=$work/data.img" -device virtio-blk-pci,drive=data \
	-device virtio-rng-pci \
	>"$work/console.log" 2>&1 &
qpid=$!

start=$(date +%s)
while :; do
	if grep -q "sparrowed-agent: docker ready" "$work/console.log"; then
		echo "smoke: docker ready after $(($(date +%s) - start))s ($accel)"
		grep -E "check-kernel|sparrowed|docker ready" "$work/console.log" || true
		exit 0
	fi
	if grep -qE "FATAL|Kernel panic" "$work/console.log" || ! kill -0 "$qpid" 2>/dev/null; then
		echo "smoke: guest failed"
		cat "$work/console.log"
		exit 1
	fi
	if [ $(($(date +%s) - start)) -gt "$timeout" ]; then
		echo "smoke: timeout after ${timeout}s"
		cat "$work/console.log"
		exit 1
	fi
	sleep 2
done
