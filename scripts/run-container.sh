#!/usr/bin/env bash
#
# Run one of the watcher's two services on this Mac, under Apple `container`
# (design decision 11). The launchd agents in launchd/ run this; so can you.
#
#   run-container.sh lane
#   run-container.sh api
#   run-container.sh --check lane|api    every precondition, then `ready`;
#                                        starts nothing
#
# **The NAS image, unchanged.** compose.yaml's two services, with what compose
# would provide done here instead:
#
#   compose                      here
#   restart: unless-stopped      launchd KeepAlive (this script stays in the
#                                foreground)
#   volume `data`                var/data, a host folder: Apple volumes are
#                                block devices, and two containers can't
#                                attach one at once
#   secrets                      var/secrets/<service>/, mounted at
#                                /run/secrets in that service's container only:
#                                the lane's Telegram token, the API's own token,
#                                and each one's copy of galata-markets' token
#                                for the watcher (markets_token); and, where
#                                the deployment has a voice service, the
#                                lane's token for it (voice_token), which the
#                                lane starts without
#
# **Sending or silent.** The lane sends to
# Telegram unless this machine's var/lane-delivery reads `silent`. That file
# is the deployment's, untracked, and nothing else writes it: not the API,
# not a configuration save. At every lane start it is copied to
# var/data/notify/delivery, which galata-notify and the API read; absent, the
# lane sends, and `send` is written. A silent lane holds every message (no
# request to Telegram) and starts without telegram_token.
#
# **Where the API is reached.** On this Mac's loopback, unless this
# machine's var/api-publish reads `tailnet`: then on its tailnet address too,
# at port 8791 (GALATA_WATCHER_API_TAILNET_PORT), so galata-markets, in a
# container of its own, can pass the desk's requests on (galata-datawatch's
# admit-desk-by-tailnet-login, D9). Apple's container refuses one host port
# published on two addresses, hence a second port. Every request still needs
# the API's token. The file is the deployment's, untracked; absent,
# `loopback`.
#
# **`exec`, so a stop reaches the service.** launchd stops a job with
# SIGTERM. `container run` in the foreground passes it to the container's
# process, and --rm removes the container once that exits.
#
# launchd's environment is nearly empty, so PATH is set here and every path
# is absolute from this file's location.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin"

IMAGE="${GALATA_WATCHER_IMAGE:-galata-watcher:latest}"
API_PORT="${GALATA_WATCHER_API_PORT:-8790}"
API_TAILNET_PORT="${GALATA_WATCHER_API_TAILNET_PORT:-8791}"
DATA="$ROOT/var/data"

refuse() { echo "run-container: REFUSED — $1" >&2; exit 2; }

# This Mac's tailnet address, from Tailscale's own command line.
tailnet_address() {
    local ts="" path state address
    for path in "${GALATA_TAILSCALE_BIN:-}" /Applications/Tailscale.app/Contents/MacOS/Tailscale \
                /opt/homebrew/bin/tailscale /usr/local/bin/tailscale; do
        [[ -n "$path" && -x "$path" ]] && { ts="$path"; break; }
    done
    [[ -n "$ts" ]] || { echo "no Tailscale command line found (set GALATA_TAILSCALE_BIN)" >&2; return 1; }
    state="$("$ts" status --json 2>/dev/null </dev/null | awk -F'"' '/"BackendState"/ { print $4; exit }')"
    [[ "$state" == Running ]] || { echo "the tailnet is down (Tailscale reports '${state:-nothing}')" >&2; return 1; }
    address="$("$ts" ip -4 2>/dev/null </dev/null | head -1)"
    [[ "$address" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Tailscale gave no tailnet address" >&2; return 1; }
    printf '%s' "$address"
}

CHECK=0
if [[ "${1:-}" == --check ]]; then CHECK=1; shift; fi
SERVICE="${1:-}"

DELIVERY_FILE="$ROOT/var/lane-delivery"
PUBLISH_FILE="$ROOT/var/api-publish"
PUBLISH=loopback
DELIVERY=send
if [[ "$SERVICE" == lane && -e "$DELIVERY_FILE" ]]; then
    DELIVERY="$(tr -d '[:space:]' < "$DELIVERY_FILE")"
    [[ "$DELIVERY" == send || "$DELIVERY" == silent ]] \
        || refuse "$DELIVERY_FILE reads \`$DELIVERY\`; it must be \`send\` or \`silent\`"
fi

case "$SERVICE" in
    lane)
        if [[ "$DELIVERY" == silent ]]; then
            SECRETS_NEEDED=(markets_token)
            SECRETS_ALLOWED=(telegram_token voice_token)
        else
            SECRETS_NEEDED=(telegram_token markets_token)
            SECRETS_ALLOWED=(voice_token)
        fi
        # The image's own command: cereyan serves the lane on the
        # container's loopback only.
        ARGS=()
        ;;
    api)
        SECRETS_NEEDED=(api_token markets_token)
        SECRETS_ALLOWED=()
        # Bound to all of the container's interfaces so the published port
        # reaches it; published on the Mac's loopback, and its tailnet
        # address where var/api-publish says so (below).
        ARGS=(galata-watcher-api --data /data --bind "0.0.0.0:$API_PORT")
        if [[ -e "$PUBLISH_FILE" ]]; then
            PUBLISH="$(tr -d '[:space:]' < "$PUBLISH_FILE")"
            [[ "$PUBLISH" == loopback || "$PUBLISH" == tailnet ]] \
                || refuse "$PUBLISH_FILE reads \`$PUBLISH\`; it must be \`loopback\` or \`tailnet\`"
        fi
        if [[ "$PUBLISH" == tailnet ]]; then
            TAILNET="$(tailnet_address)" || refuse "var/api-publish says tailnet: $(tailnet_address 2>&1)"
        fi
        ;;
    *)
        refuse "usage: run-container.sh [--check] lane|api"
        ;;
esac
SECRETS="$ROOT/var/secrets/$SERVICE"
NAME="gw-$SERVICE"

command -v container >/dev/null || refuse "no \`container\` command; install Apple container (github.com/apple/container)"

# Start the container services if this login has not yet. A launchd agent
# can't answer a prompt, so the kernel is never installed from here.
if ! container system status >/dev/null 2>&1; then
    if (( CHECK )); then
        refuse "container services are stopped (container system start)"
    fi
    container system start --disable-kernel-install >/dev/null \
        || refuse "container system start failed; run it once by hand"
fi

container image inspect "$IMAGE" >/dev/null 2>&1 \
    || refuse "no image $IMAGE; build it with launchd/install.sh or \`container build -t $IMAGE .\`"
[[ -d "$DATA" ]] || refuse "no data folder at $DATA (mkdir -p var/data)"
for SECRET in "${SECRETS_NEEDED[@]}"; do
    [[ -f "$SECRETS/$SECRET" ]] || refuse "no secret file at $SECRETS/$SECRET"
    [[ -s "$SECRETS/$SECRET" ]] || refuse "the secret file $SECRETS/$SECRET is empty"
    mode="$(stat -f '%Lp' "$SECRETS/$SECRET")"
    [[ "$mode" == 600 ]] || refuse "$SECRETS/$SECRET is mode $mode; it must be 600 (chmod 600)"
done
# A secret the service runs without, where it is there, is held to the same
# rules.
for SECRET in ${SECRETS_ALLOWED[@]+"${SECRETS_ALLOWED[@]}"}; do
    [[ -e "$SECRETS/$SECRET" ]] || continue
    [[ -f "$SECRETS/$SECRET" && -s "$SECRETS/$SECRET" ]] || refuse "the secret file $SECRETS/$SECRET is empty or not a file"
    mode="$(stat -f '%Lp' "$SECRETS/$SECRET")"
    [[ "$mode" == 600 ]] || refuse "$SECRETS/$SECRET is mode $mode; it must be 600 (chmod 600)"
done
# Only this service's secrets go into its container: the folder is mounted
# whole, so anything else in it would be too.
names=()
for SECRET in "${SECRETS_NEEDED[@]}" ${SECRETS_ALLOWED[@]+"${SECRETS_ALLOWED[@]}"}; do names+=(! -name "$SECRET"); done
extra="$(find "$SECRETS" -mindepth 1 "${names[@]}" | head -1)"
[[ -z "$extra" ]] || refuse "$SECRETS holds more than ${SECRETS_NEEDED[*]} ${SECRETS_ALLOWED[*]-} ($extra); only those files are mounted"

if (( CHECK )); then
    if [[ "$SERVICE" == lane ]]; then
        echo "ready: $NAME from $IMAGE, data $DATA, secrets ${SECRETS_NEEDED[*]} in $SECRETS, delivery $DELIVERY"
    else
        echo "ready: $NAME from $IMAGE, data $DATA, secrets ${SECRETS_NEEDED[*]} in $SECRETS, on 127.0.0.1:$API_PORT${TAILNET:+ and $TAILNET:$API_TAILNET_PORT}"
    fi
    exit 0
fi

# The lane's delivery, where galata-notify and the API read it: written whole
# and renamed into place at every start, so a restart is what changes it.
if [[ "$SERVICE" == lane ]]; then
    mkdir -p "$DATA/notify"
    printf '%s\n' "$DELIVERY" > "$DATA/notify/.delivery.tmp"
    mv -f "$DATA/notify/.delivery.tmp" "$DATA/notify/delivery"
fi

# A container left over from a crash or a lost client still holds the name.
container rm -f "$NAME" >/dev/null 2>&1 || true

run=(container run --rm --name "$NAME"
     -v "$DATA:/data"
     -v "$SECRETS:/run/secrets")
if [[ "$SERVICE" == api ]]; then
    run+=(-p "127.0.0.1:$API_PORT:$API_PORT")
    [[ -n "${TAILNET:-}" ]] && run+=(-p "$TAILNET:$API_TAILNET_PORT:$API_PORT")
fi
exec "${run[@]}" "$IMAGE" "${ARGS[@]+"${ARGS[@]}"}"
