#!/bin/sh
# Fail unless the guest kernel provides every feature sparrowed needs.
#
#   check-kernel.sh <kernel .config> [<lib/modules/KVER dir>]
#
# An option set to "m" also requires the module file to exist in the image
# when a modules dir is given (it may have been pruned by build.sh).
# Exit status: 0 = all present, 1 = something missing, 2 = usage error.
set -eu

config=${1:?usage: check-kernel.sh <config> [modules-dir]}
moddir=${2:-}
[ -r "$config" ] || { echo "check-kernel: cannot read $config" >&2; exit 2; }

# option[:module-name]  — module name is only checked when the option is "m".
REQUIRED='
VIRTIO_PCI
VIRTIO_BLK:virtio_blk
VIRTIO_NET:virtio_net
VIRTIO_CONSOLE:virtio_console
VIRTIO_BALLOON:virtio_balloon
HW_RANDOM_VIRTIO:virtio-rng
VIRTIO_FS:virtiofs
FUSE_FS:fuse
VSOCKETS:vsock
VIRTIO_VSOCKETS:vmw_vsock_virtio_transport
EROFS_FS:erofs
EROFS_FS_ZIP
EXT4_FS:ext4
OVERLAY_FS:overlay
BLK_DEV_INITRD
RD_ZSTD
DEVTMPFS
TMPFS
CGROUPS
MEMCG
CGROUP_PIDS
CPUSETS
CGROUP_BPF
CGROUP_SCHED
CFS_BANDWIDTH
BLK_CGROUP
CGROUP_DEVICE
NAMESPACES
USER_NS
PID_NS
NET_NS
IPC_NS
UTS_NS
POSIX_MQUEUE
KEYS
SECCOMP
SECCOMP_FILTER
NETFILTER
NF_TABLES:nf_tables
NFT_COMPAT:nft_compat
NF_NAT:nf_nat
NF_CONNTRACK:nf_conntrack
NFT_NAT:nft_nat
NFT_MASQ:nft_masq
NETFILTER_XT_MATCH_ADDRTYPE:xt_addrtype
NETFILTER_XT_MATCH_CONNTRACK:xt_conntrack
NETFILTER_XT_TARGET_MASQUERADE:xt_MASQUERADE
NETFILTER_XT_MARK:xt_mark
IP_NF_NAT:iptable_nat
IP_NF_FILTER:iptable_filter
BRIDGE:bridge
BRIDGE_NETFILTER:br_netfilter
VETH:veth
BINFMT_MISC:binfmt_misc
PACKET:af_packet
ZRAM:zram
ZRAM_BACKEND_ZSTD
ZSTD_COMPRESS
'

missing=0
present=0
value_of() {
	# Prints y, m, or nothing.
	sed -n "s/^CONFIG_$1=\(.*\)$/\1/p" "$config" | head -n1
}
module_exists() {
	[ -z "$moddir" ] && return 0
	# Accept either spelling (dash/underscore) and any compression suffix,
	# and treat modules.builtin entries as present.
	name_us=$(echo "$1" | tr '-' '_')
	name_dash=$(echo "$1" | tr '_' '-')
	if [ -f "$moddir/modules.builtin" ] &&
		grep -Eq "/($name_us|$name_dash)\.ko$" "$moddir/modules.builtin"; then
		return 0
	fi
	find "$moddir" \( -name "$name_us.ko*" -o -name "$name_dash.ko*" \) | grep -q .
}

for entry in $REQUIRED; do
	opt=${entry%%:*}
	mod=
	[ "$entry" != "$opt" ] && mod=${entry#*:}
	val=$(value_of "$opt")
	case "$val" in
	y)
		present=$((present + 1))
		;;
	m)
		if [ -n "$mod" ] && ! module_exists "$mod"; then
			echo "check-kernel: MISSING CONFIG_$opt=m but module $mod is not in the image" >&2
			missing=$((missing + 1))
		else
			present=$((present + 1))
		fi
		;;
	*)
		echo "check-kernel: MISSING CONFIG_$opt (value: ${val:-not set})" >&2
		missing=$((missing + 1))
		;;
	esac
done

if [ "$missing" -ne 0 ]; then
	echo "check-kernel: FAIL — $missing required feature(s) missing, $present present" >&2
	exit 1
fi
echo "check-kernel: OK — all $present required features present"
