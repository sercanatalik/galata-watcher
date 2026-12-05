#!/usr/bin/env bash
#
# Install galata-watcher on this Mac as two launchd agents running Apple
# containers (design decision 11), and two native ones: one that measures the
# host for them (add-host-status-report), one that rotates var/logs hourly
# (scripts/rotate-logs.sh); or remove all four.
#
#   launchd/install.sh              build the image, check, load the agents
#   launchd/install.sh --no-build   the same with the image already built
#   launchd/install.sh --uninstall  stop and remove the agents (keeps var/)
#   launchd/install.sh --voice      build galata-voice, check, and load the
#                                   three voice agents; the four above are
#                                   not touched
#   launchd/install.sh --voice-uninstall
#                                   stop and remove the voice agents only
#
# **Voice is installed apart** (add-voice-notes): galata-voice and its two
# model servers run natively, and loading or removing them never restarts
# the lane or the API. It needs the voice server's environment
# (scripts/voice-setup.sh) and the models in var/voice/models, checked
# against launchd/voice-models.sha256; it creates var/secrets/voice/voice_token
# if there is none. Copy that token to var/secrets/lane/voice_token and
# write var/data/voice.json yourself, then reinstall the lane, for the
# watcher to offer its messages (the book, "Voice on a Mac").
#
# Reinstalling is how an update is applied: the image is rebuilt and both
# agents restart on it. var/data (configuration, cursors, alert history) and
# var/secrets are kept.
#
# It never writes the Telegram token or galata-markets' token: create
# var/secrets/lane/telegram_token, and the watcher's galata-markets token as
# both var/secrets/lane/markets_token and var/secrets/api/markets_token,
# yourself (README, "Running on a Mac with Apple container"). It creates
# var/secrets/api/api_token if there is none, since any random value works.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin"
IMAGE="${GALATA_WATCHER_IMAGE:-galata-watcher:latest}"
AGENTS="$HOME/Library/LaunchAgents"
DOMAIN="gui/$(id -u)"
# The container services, and every agent: those plus the host collector,
# which runs natively (a container sees only its VM), and the hourly log
# rotation (scripts/rotate-logs.sh), native too.
SERVICES=(lane api)
AGENT_NAMES=("${SERVICES[@]}" host logs)

say() { echo "install: $*"; }
refuse() { echo "install: REFUSED — $1" >&2; exit 2; }

VOICE_NAMES=(speech words service)

unload() {
    local label="com.galata.watcher.$1"
    if launchctl print "$DOMAIN/$label" >/dev/null 2>&1; then
        launchctl bootout "$DOMAIN/$label" 2>/dev/null || true
        # bootout returns before the job is gone; wait so a reload can't race it.
        for _ in $(seq 1 30); do
            launchctl print "$DOMAIN/$label" >/dev/null 2>&1 || break
            sleep 1
        done
        say "unloaded $label"
    fi
}

BUILD=1
case "${1:-}" in
    "") ;;
    --no-build) BUILD=0 ;;
    --uninstall)
        for s in "${AGENT_NAMES[@]}"; do
            unload "$s"
            rm -f "$AGENTS/com.galata.watcher.$s.plist"
        done
        say "removed the agents; var/ is untouched"
        exit 0
        ;;
    --voice-uninstall)
        for s in "${VOICE_NAMES[@]}"; do
            unload "voice.$s"
            rm -f "$AGENTS/com.galata.watcher.voice.$s.plist"
        done
        say "removed the voice agents; var/ is untouched"
        exit 0
        ;;
    --voice)
        command -v cargo >/dev/null || export PATH="$HOME/.cargo/bin:$PATH"
        command -v cargo >/dev/null || refuse "no \`cargo\` command; galata-voice is built on this Mac"
        say "building galata-voice"
        (cd "$ROOT" && cargo build --release --locked -p galata-voice --bin galata-voice)
        mkdir -p "$ROOT/var/logs" "$ROOT/var/voice/data" "$ROOT/var/secrets/voice"
        chmod 700 "$ROOT/var/secrets" "$ROOT/var/secrets/voice"
        if [[ ! -e "$ROOT/var/secrets/voice/voice_token" ]]; then
            (umask 077 && openssl rand -hex 32 | tr -d '\n' > "$ROOT/var/secrets/voice/voice_token")
            say "created var/secrets/voice/voice_token (the lane and galata-controlroom will need it)"
        fi
        say "checking the models against launchd/voice-models.sha256 (the language model takes a minute)"
        (cd "$ROOT/var/voice/models" && shasum -a 256 -c --quiet "$ROOT/launchd/voice-models.sha256") \
            || refuse "a model file in var/voice/models is missing or is not the one measured"
        for s in "${VOICE_NAMES[@]}"; do
            /bin/bash "$ROOT/scripts/run-voice.sh" --check "$s"
        done
        mkdir -p "$AGENTS"
        for s in "${VOICE_NAMES[@]}"; do
            label="com.galata.watcher.voice.$s"
            unload "voice.$s"
            sed "s|@ROOT@|$ROOT|g" "$ROOT/launchd/$label.plist" > "$AGENTS/$label.plist"
            plutil -lint -s "$AGENTS/$label.plist"
            launchctl bootstrap "$DOMAIN" "$AGENTS/$label.plist"
            say "loaded $label (log: var/logs/voice-$s.log)"
        done
        say "done. galata-voice answers GET /health on this Mac's tailnet address, port ${GALATA_VOICE_PORT:-8795}."
        exit 0
        ;;
    *) refuse "usage: install.sh [--no-build | --uninstall | --voice | --voice-uninstall]" ;;
esac

command -v container >/dev/null || refuse "no \`container\` command; install Apple container (github.com/apple/container)"
container system status >/dev/null 2>&1 || container system start --disable-kernel-install \
    || refuse "container system start failed; run it once by hand"

if (( BUILD )); then
    say "building $IMAGE (a first build takes several minutes)"
    container build -t "$IMAGE" "$ROOT"
fi

mkdir -p "$ROOT/var/data" "$ROOT/var/logs" "$ROOT/var/secrets/lane" "$ROOT/var/secrets/api"
chmod 700 "$ROOT/var/secrets" "$ROOT/var/secrets/lane" "$ROOT/var/secrets/api"
if [[ ! -e "$ROOT/var/secrets/api/api_token" ]]; then
    (umask 077 && openssl rand -hex 32 | tr -d '\n' > "$ROOT/var/secrets/api/api_token")
    say "created var/secrets/api/api_token (galata-desk will need it)"
fi

# Every precondition of both services before either is loaded.
for s in "${SERVICES[@]}"; do
    /bin/bash "$ROOT/scripts/run-container.sh" --check "$s"
done

mkdir -p "$AGENTS"
for s in "${AGENT_NAMES[@]}"; do
    label="com.galata.watcher.$s"
    unload "$s"
    sed "s|@ROOT@|$ROOT|g" "$ROOT/launchd/$label.plist" > "$AGENTS/$label.plist"
    plutil -lint -s "$AGENTS/$label.plist"
    launchctl bootstrap "$DOMAIN" "$AGENTS/$label.plist"
    say "loaded $label (log: var/logs/$s.log)"
done
say "done. The API answers on http://127.0.0.1:${GALATA_WATCHER_API_PORT:-8790} within a few seconds."
