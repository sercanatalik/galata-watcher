#!/usr/bin/env bash
#
# Rotate the watcher's logs (var/logs/*.log) once one grows past a size.
#
#   scripts/rotate-logs.sh                 var/logs, over 20 MiB, five kept
#   LOG_DIR=… MAX_BYTES=… KEEP=… scripts/rotate-logs.sh
#
# **Copied, then emptied in place.** launchd opened each log for appending
# (StandardOutPath), so a log is never moved: its lines are copied to
# <name>.log.1 and compressed, and the file itself is cut to nothing, where
# the service goes on writing with no restart. A line written between the
# copy and the cut is lost; nothing else is.
#
# **At most KEEP copies**, the newest <name>.log.1.gz: each run shifts the
# older ones up one and drops what falls past KEEP.
#
# On 2026-12-03 var/logs/lane.log stood at 149 MB, never rotated, and its
# old errors read as current ones. Run by launchd every hour
# (com.galata.watcher.logs); a log under MAX_BYTES is left alone.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOG_DIR="${LOG_DIR:-$ROOT/var/logs}"
MAX_BYTES="${MAX_BYTES:-20971520}"
KEEP="${KEEP:-5}"

[[ -d "$LOG_DIR" ]] || { echo "rotate-logs: no folder $LOG_DIR" >&2; exit 2; }
[[ "$MAX_BYTES" =~ ^[0-9]+$ && "$KEEP" =~ ^[1-9][0-9]*$ ]] \
    || { echo "rotate-logs: MAX_BYTES and KEEP are whole numbers, KEEP at least 1" >&2; exit 2; }

shopt -s nullglob
for log in "$LOG_DIR"/*.log; do
    [[ -f "$log" ]] || continue
    size="$(wc -c < "$log" | tr -d ' ')"
    (( size > MAX_BYTES )) || continue
    # Shift the kept copies up one; the oldest past KEEP is dropped.
    rm -f "$log.$KEEP.gz"
    for (( i = KEEP - 1; i >= 1; i-- )); do
        [[ -f "$log.$i.gz" ]] && mv -f "$log.$i.gz" "$log.$(( i + 1 )).gz"
    done
    # Copy, then cut the file the service still appends to.
    cp -p "$log" "$log.1"
    : > "$log"
    gzip -f "$log.1"
    echo "rotate-logs: $(basename "$log") was $size bytes; kept as $(basename "$log").1.gz"
done
