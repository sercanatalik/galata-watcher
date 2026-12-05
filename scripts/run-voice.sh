#!/usr/bin/env bash
#
# Start one of the three voice processes on this Mac, in the foreground, for
# launchd (add-voice-notes). They run on the host, not in a container: the
# models need the Mac's GPU.
#
#   run-voice.sh speech     the voice model's server (mlx-audio), loopback
#   run-voice.sh words      the language model's server (Splash), loopback
#   run-voice.sh service    galata-voice, on this Mac's tailnet address
#   run-voice.sh --check speech|words|service
#                           every precondition, and start nothing
#
#   what                         where
#   voice model                  var/voice/models/Kokoro-82M-bf16
#   language model and draft     var/voice/models/inkling-2-mini
#   voice server's environment   var/voice/env (scripts/voice-setup.sh)
#   galata-voice                 target/release/galata-voice
#   its data                     var/voice/data
#   its token                    var/secrets/voice/voice_token, mode 600
#   the deployment's words       var/voice/words (optional)
#   more arguments               var/voice/service.args (optional), one
#                                `--name value` a line; the last wins
#
# **Both model servers listen on loopback and nothing else reaches them**;
# galata-voice is the only process others reach, on the tailnet address and
# on no other, and it admits by token. A tailnet that is down is a reason
# not to start, never a reason to listen elsewhere.
#
# **Neither model is fetched from here.** Each is loaded from its folder,
# with the network refused to the libraries that would fetch.
#
# `exec`, so launchd's SIGTERM reaches the process.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin"

VOICE="$ROOT/var/voice"
MODELS="$VOICE/models"
SPEECH_PORT="${GALATA_VOICE_SPEECH_PORT:-8432}"
WORDS_PORT="${GALATA_VOICE_WORDS_PORT:-8431}"
SERVICE_PORT="${GALATA_VOICE_PORT:-8795}"
# The one Splash this was measured with; another is a change to make on
# purpose, here.
SPLASH_VERSION="1.7.6"
WORDS_MEMORY="24G"

refuse() { echo "run-voice: REFUSED — $1" >&2; exit 2; }

CHECK=0
if [[ "${1:-}" == --check ]]; then CHECK=1; shift; fi
WHAT="${1:-}"

# This machine's tailnet IPv4 address, when the tailnet is up.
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

ready() { echo "ready: $1"; exit 0; }

case "$WHAT" in
    speech)
        PY="$VOICE/env/bin/python"
        [[ -x "$PY" ]] || refuse "no voice server environment at $VOICE/env (scripts/voice-setup.sh)"
        [[ -f "$MODELS/Kokoro-82M-bf16/kokoro-v1_0.safetensors" ]] || refuse "no voice model at $MODELS/Kokoro-82M-bf16"
        (( CHECK )) && ready "voice server from $VOICE/env on 127.0.0.1:$SPEECH_PORT"
        # No fetching: galata-voice names the model by its folder.
        export HF_HUB_OFFLINE=1 TRANSFORMERS_OFFLINE=1 HF_HUB_DISABLE_TELEMETRY=1
        cd "$VOICE"
        exec "$PY" -m mlx_audio.server --host 127.0.0.1 --port "$SPEECH_PORT"
        ;;
    words)
        command -v splash >/dev/null || refuse "no \`splash\` command (the book, \"Voice on a Mac\")"
        have="$(splash --version 2>/dev/null | awk '{print $2}')"
        [[ "$have" == "$SPLASH_VERSION" ]] || refuse "splash is ${have:-unknown}; this is pinned to $SPLASH_VERSION (brew pin splash)"
        MODEL="$MODELS/inkling-2-mini"
        [[ -f "$MODEL/Inkling-2-Mini-UD-Q4_K_M.gguf" ]] || refuse "no language model at $MODEL"
        [[ -f "$MODEL/draft/model.safetensors" ]] || refuse "no draft model at $MODEL/draft"
        (( CHECK )) && ready "splash $have with $MODEL on 127.0.0.1:$WORDS_PORT, at most $WORDS_MEMORY"
        export HF_HUB_OFFLINE=1 HF_HUB_DISABLE_TELEMETRY=1
        exec splash serve --model local/inkling-2-mini --model-dir "$MODEL/Inkling-2-Mini-UD-Q4_K_M.gguf" \
            --draft-model "$MODEL/draft" --offline --language-only --no-webui \
            --host 127.0.0.1 --port "$WORDS_PORT" --max-memory "$WORDS_MEMORY"
        ;;
    service)
        BIN="$ROOT/target/release/galata-voice"
        TOKEN="$ROOT/var/secrets/voice/voice_token"
        [[ -x "$BIN" ]] || refuse "no binary at $BIN (cargo build --release -p galata-voice)"
        [[ -s "$TOKEN" ]] || refuse "no token at $TOKEN (launchd/install.sh --voice creates it)"
        mode="$(stat -f '%Lp' "$TOKEN")"
        [[ "$mode" == 600 ]] || refuse "$TOKEN is mode $mode; it must be 600 (chmod 600)"
        [[ -d "$MODELS/Kokoro-82M-bf16" ]] || refuse "no voice model at $MODELS/Kokoro-82M-bf16"
        ADDRESS="$(tailnet_address)" || refuse "galata-voice listens on the tailnet address only"
        ARGS=(--data "$VOICE/data" --bind "$ADDRESS:$SERVICE_PORT" --token-file "$TOKEN"
              --voice-url "http://127.0.0.1:$SPEECH_PORT" --voice-model "$MODELS/Kokoro-82M-bf16"
              --model-url "http://127.0.0.1:$WORDS_PORT" --model-name local/inkling-2-mini)
        [[ -d "$VOICE/words" ]] && ARGS+=(--words "$VOICE/words")
        if [[ -f "$VOICE/service.args" ]]; then
            while read -r name value; do
                [[ -z "$name" || "$name" == \#* ]] && continue
                [[ "$name" == --* && -n "$value" ]] || refuse "$VOICE/service.args: \`$name $value\` is not \`--name value\`"
                ARGS+=("$name" "$value")
            done < "$VOICE/service.args"
        fi
        (( CHECK )) && ready "galata-voice on $ADDRESS:$SERVICE_PORT, data $VOICE/data"
        mkdir -p "$VOICE/data"
        exec "$BIN" "${ARGS[@]}"
        ;;
    *)
        refuse "usage: run-voice.sh [--check] speech|words|service"
        ;;
esac
