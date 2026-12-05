# Voice on a Mac

Three more launchd agents, all native (the models need the Mac's GPU, which
a container does not see):

| Agent | Runs | Listens |
|---|---|---|
| `com.galata.watcher.voice.speech` | the voice model's server, mlx-audio with Kokoro-82M | `127.0.0.1:8432` |
| `com.galata.watcher.voice.words` | the language model's server, Splash with Inkling-2-Mini, at most 24 GB | `127.0.0.1:8431` |
| `com.galata.watcher.voice.service` | `galata-voice` | this Mac's tailnet address, port 8795 |

They are installed and removed apart from the watcher's own four agents, and
doing either never restarts the lane or the API. Apple silicon only.

## 1. The voice server's environment

```sh
scripts/voice-setup.sh
```

builds `var/voice/env` from nothing: Python 3.12 and exactly the packages in
`launchd/voice-requirements.txt`. It needs `uv` and the network, this once.
(`fastapi` is held below 0.130; from there the server answers `500` to
everything.)

## 2. The models

Place them yourself; nothing fetches them at run time.

```text
var/voice/models/Kokoro-82M-bf16/         config.json, kokoro-v1_0.safetensors, voices/
var/voice/models/inkling-2-mini/          Inkling-2-Mini-UD-Q4_K_M.gguf
var/voice/models/inkling-2-mini/draft/    config.json, model.safetensors
```

- The voice model is the Hugging Face repository `mlx-community/Kokoro-82M-bf16`, whole.
- The language model is the `UD-Q4_K_M` file of `unsloth/Inkling-2-Mini-GGUF`
  (16 GB), with the draft model Splash pairs with it.

Check them against the checksums of the files this was measured with:

```sh
(cd var/voice/models && shasum -a 256 -c ../../../launchd/voice-models.sha256)
```

The installer runs the same check and refuses on a difference.

## 3. Splash

```sh
brew tap incoai/tap
brew trust --formula incoai/tap/splash   # that one formula, not the whole tap
brew install incoai/tap/splash
brew pin splash
```

The launcher refuses any version but the one it names (`SPLASH_VERSION` in
`scripts/run-voice.sh`, 1.7.6): a newer Splash is a change to make on
purpose. It is started with the local files, `--offline`, on loopback, with
`--max-memory 24G`.

The language model is optional. To run without it, write
`var/voice/service.args`:

```text
--model-kinds none
```

and restart the service; summaries are then worded from stored phrases. The
same file takes any other argument of `galata-voice`, one `--name value` a
line.

## 4. Install

```sh
launchd/install.sh --voice
```

builds `galata-voice`, creates `var/secrets/voice/voice_token` if there is
none, checks the models and every precondition, and loads the three agents.
Then:

```sh
curl -s http://<this Mac's tailnet name>:8795/health
```

reads `"voice_model":{"state":"ready"…}` at once and
`"language_model":{"state":"ready"…}` after about half a minute. Logs are
`var/logs/voice-speech.log`, `voice-words.log` and `voice-service.log`.

`scripts/run-voice.sh --check speech|words|service` checks one of them the
way launchd would start it. `launchd/install.sh --voice-uninstall` removes
the three agents and keeps `var/`.

## 5. Tell the watcher

```sh
cp var/secrets/voice/voice_token var/secrets/lane/voice_token   # mode 600
echo '{"url": "http://<this Mac's tailnet name>:8795", "timeout_ms": 2000}' > var/data/voice.json
launchd/install.sh
```

The last line rebuilds the image, which now holds `galata-voice-offer`, and
restarts the lane. From then each Telegram message is offered to
`galata-voice`; `var/data/voice/offers.jsonl` records each offer. Removing
`var/data/voice.json` turns it off again without a rebuild.

galata-controlroom takes the same address and token in its settings.

## Words of your own

`var/voice/words/names.json` and `phrases.json` are laid over the built-in
ones ([Voice](voice.md)). Put real account and book names there.
