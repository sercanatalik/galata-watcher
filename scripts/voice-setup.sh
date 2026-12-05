#!/usr/bin/env bash
#
# Set up the voice server's Python environment from nothing: Python 3.12 and
# exactly the packages in launchd/voice-requirements.txt, in var/voice/env
# (or the directory given). Running it again rebuilds the environment.
#
#   scripts/voice-setup.sh [DIRECTORY]
#
# It needs `uv` and the network, once; the voice server itself then runs
# without the network (scripts/run-voice.sh). It fetches no model: place the
# voice model yourself (the book, "Voice on a Mac").
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin"
ENV_DIR="${1:-$ROOT/var/voice/env}"
refuse() { echo "voice-setup: REFUSED — $1" >&2; exit 2; }
command -v uv >/dev/null || refuse "no \`uv\` command (brew install uv)"
[[ "$(uname -sm)" == "Darwin arm64" ]] || refuse "the voice server runs on Apple silicon only"
mkdir -p "$(dirname "$ENV_DIR")"
uv venv --clear --python 3.12 "$ENV_DIR"
uv pip install --python "$ENV_DIR/bin/python" --requirement "$ROOT/launchd/voice-requirements.txt"
"$ENV_DIR/bin/python" -c 'import mlx_audio.server, fastapi; print("voice-setup: ok. mlx-audio server with fastapi", fastapi.__version__)'
