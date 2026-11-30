#!/usr/bin/env bash
#
# A snapshot of the Mac the watcher runs on, for the lane to read
# (add-host-status-report; spec `host-status`). The lane runs in an Apple
# `container` micro-VM and sees only the VM, so the host is measured here,
# natively, by a launchd agent every five minutes
# (launchd/com.galata.watcher.host.plist).
#
#   host-snapshot.sh              write var/data/host-snapshot.json
#   host-snapshot.sh --print      print the snapshot instead
#   host-snapshot.sh --out PATH   write it to PATH
#
# **Each figure on its own.** A source that fails leaves its field `null`;
# the snapshot is still written, so the watcher shows that figure as unknown
# rather than calling the host unmeasured.
#
# **Disk is the Data volume, never `/`.** On APFS, `/` is the sealed system
# volume (a few GB) and every volume draws on one container. The share
# reported is the Data volume's use against its use plus the container's
# free space, which is what `df /System/Volumes/Data` reports, and reaches
# 100% when the container is full.
#
# **Replaced whole.** Written beside the target and renamed over it, so the
# lane never reads half a snapshot.
#
# macOS only, and only tools that ship with it: sysctl, vm_stat, diskutil,
# plutil, top, scutil.

set -uo pipefail

# The system tools are appended, not imposed: launchd's PATH is nearly
# empty, and a caller may put a stand-in first to see a source fail.
export PATH="${PATH:+$PATH:}/usr/sbin:/usr/bin:/bin:/sbin"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

OUT="$ROOT/var/data/host-snapshot.json"
PRINT=0
while (($#)); do
    case "$1" in
        --print) PRINT=1 ;;
        --out)
            shift
            OUT="${1:?--out needs a path}"
            ;;
        *)
            echo "usage: host-snapshot.sh [--print | --out PATH]" >&2
            exit 2
            ;;
    esac
    shift
done

# A number, or null when it could not be read.
num() { [[ "${1:-}" =~ ^[0-9]+(\.[0-9]+)?$ ]] && printf '%s' "$1" || printf 'null'; }
# A JSON string, or null. Host names carry no quotes or backslashes; any
# that did are dropped rather than escaped.
str() { [[ -n "${1:-}" ]] && printf '"%s"' "${1//[\"\\]/}" || printf 'null'; }

now_s="$(date +%s)"

host="$(scutil --get LocalHostName 2>/dev/null || hostname -s 2>/dev/null)"

boot_s="$(sysctl -n kern.boottime 2>/dev/null | sed -n 's/^{ sec = \([0-9]*\),.*/\1/p')"
uptime_s=""
[[ -n "$boot_s" ]] && uptime_s=$((now_s - boot_s))

mem_total="$(sysctl -n hw.memsize 2>/dev/null)"
cores="$(sysctl -n hw.ncpu 2>/dev/null)"

# Memory used as Activity Monitor counts it: active, wired and what the
# compressor occupies.
mem_used="$(vm_stat 2>/dev/null | awk '
    /page size of/            { for (i = 1; i <= NF; i++) if ($i == "of") size = $(i + 1) }
    /^Pages active:/          { gsub(/\./, "", $3); active = $3 }
    /^Pages wired down:/      { gsub(/\./, "", $4); wired = $4 }
    /^Pages occupied by compressor:/ { gsub(/\./, "", $5); comp = $5 }
    END { if (size && active != "") printf "%.0f", (active + wired + comp) * size }')"

case "$(sysctl -n kern.memorystatus_vm_pressure_level 2>/dev/null)" in
    1) pressure=normal ;;
    2) pressure=warn ;;
    4) pressure=critical ;;
    *) pressure="" ;;
esac

# `total = 2048.00M  used = 915.00M  free = ...`, in MiB.
read -r swap_total swap_used < <(sysctl -n vm.swapusage 2>/dev/null | awk '{
    for (i = 1; i <= NF; i++) {
        if ($i == "total") t = $(i + 2)
        if ($i == "used") u = $(i + 2)
    }
    sub(/M$/, "", t); sub(/M$/, "", u)
    if (t != "") printf "%.0f %.0f\n", t * 1048576, u * 1048576 }')

read -r load1 load5 load15 < <(sysctl -n vm.loadavg 2>/dev/null | tr -d '{}')

# Two samples a second apart; the second is the one over that second.
idle="$(top -l 2 -n 0 -s 1 2>/dev/null | awk '/^CPU usage/ { for (i = 1; i <= NF; i++) if ($(i + 1) == "idle") v = $i } END { sub(/%$/, "", v); print v }')"
cpu_busy=""
[[ "$idle" =~ ^[0-9]+(\.[0-9]+)?$ ]] && cpu_busy="$(awk -v i="$idle" 'BEGIN { printf "%.1f", 100 - i }')"

plist="$(mktemp "${TMPDIR:-/tmp}/host-snapshot.XXXXXX")"
trap 'rm -f "$plist"' EXIT
data_used="" container_size="" container_free=""
if diskutil info -plist /System/Volumes/Data >"$plist" 2>/dev/null; then
    data_used="$(plutil -extract CapacityInUse raw "$plist" 2>/dev/null)"
    container_size="$(plutil -extract APFSContainerSize raw "$plist" 2>/dev/null)"
    container_free="$(plutil -extract APFSContainerFree raw "$plist" 2>/dev/null)"
fi

json="$(printf '{"schema":1,"taken_ms":%s,"host":%s,"uptime_s":%s,"mem_total_b":%s,"mem_used_b":%s,"pressure":%s,"swap_total_b":%s,"swap_used_b":%s,"load":[%s,%s,%s],"cores":%s,"cpu_busy_pct":%s,"data_used_b":%s,"container_size_b":%s,"container_free_b":%s}\n' \
    "$((now_s * 1000))" "$(str "$host")" "$(num "$uptime_s")" \
    "$(num "$mem_total")" "$(num "$mem_used")" "$(str "$pressure")" \
    "$(num "${swap_total:-}")" "$(num "${swap_used:-}")" \
    "$(num "${load1:-}")" "$(num "${load5:-}")" "$(num "${load15:-}")" "$(num "$cores")" \
    "$(num "$cpu_busy")" "$(num "$data_used")" "$(num "$container_size")" "$(num "$container_free")")"

if ((PRINT)); then
    printf '%s\n' "$json"
    exit 0
fi

dir="$(dirname "$OUT")"
[[ -d "$dir" ]] || { echo "host-snapshot: no folder at $dir" >&2; exit 2; }
tmp="$(mktemp "$dir/.host-snapshot.XXXXXX")" || exit 1
if ! { printf '%s\n' "$json" >"$tmp" && mv -f "$tmp" "$OUT"; }; then
    rm -f "$tmp"
    exit 1
fi
