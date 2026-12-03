#!/usr/bin/env bash
#
# Prove scripts/rotate-logs.sh in a scratch folder, with a writer that holds
# its log open for appending as launchd does:
#
#   - a log under the size is left alone;
#   - one over it is kept compressed, emptied, and written on where the
#     writer left off, by the same open file;
#   - no more than KEEP copies stay, the newest .1.gz.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/rotate-logs.XXXXXX")"
trap 'exec 3>&- 2>/dev/null || true; rm -rf "$scratch"' EXIT
fail=0
say() { echo "check-rotate-logs: $1" >&2; fail=1; }
rotate() { LOG_DIR="$scratch" MAX_BYTES=100 KEEP=2 /bin/bash "$ROOT/scripts/rotate-logs.sh" >/dev/null; }

printf 'small\n' > "$scratch/quiet.log"
exec 3>>"$scratch/busy.log"
for round in 1 2 3; do
    for _ in $(seq 1 20); do printf 'round %s line\n' "$round" >&3; done
    rotate
    [[ -s "$scratch/busy.log" ]] && say "round $round: busy.log was not emptied"
    printf 'after %s\n' "$round" >&3
done
exec 3>&-

[[ "$(cat "$scratch/quiet.log")" == small ]] || say "a log under the size was touched"
[[ "$(cat "$scratch/busy.log")" == "after 3" ]] || say "the open writer did not go on in the emptied file: $(cat "$scratch/busy.log")"
gzip -dc "$scratch/busy.log.1.gz" | grep -q "^round 3 line" || say "the newest copy is not .1.gz"
gzip -dc "$scratch/busy.log.2.gz" | grep -q "^round 2 line" || say "the copy before it is not .2.gz"
[[ -e "$scratch/busy.log.3.gz" ]] && say "more than KEEP=2 copies stayed"
[[ -e "$scratch/busy.log.1" ]] && say "an uncompressed copy was left"

(( fail )) && exit 1
echo "check-rotate-logs: ok — a small log is left alone; a large one is kept compressed and emptied, its open writer goes on in it, and two copies stay"
