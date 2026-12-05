# The voice API

`galata-voice` serves on one address. `GET /health` is open; every other
route needs `Authorization: Bearer <token>` and answers `401` with an empty
body without it.

| Route | Answers |
|---|---|
| `GET /health` | whether messages are taken in, both models' states, the state of publishing, today's counts; nothing of any message |
| `POST /messages` | `202 {"taken": true}`; the entry is made afterwards, so the watcher never waits for a clip |
| `GET /feed?after=N&topics=a,b` | the entries numbered above `N`, oldest first, at most 500 |
| `GET /topics` | the five topics |
| `GET /clips/{seq}` | the entry's clip, `audio/mp4` (AAC); `404` when there is none or it is gone |
| `GET /settings`, `PUT /settings` | `{"movers": 3}`: how many movers a market update names, 3 or 5 |

## Requests

```sh
A=http://127.0.0.1:8795
H="Authorization: Bearer $(cat var/secrets/voice/voice_token)"

curl -s $A/health
# {"language_model":{"state":"off"},"last_intake_ms":null,"taking_in":true,
#  "today":{"failed_renders":0,"fallbacks":0,"unrecognised":0},
#  "voice_model":{"state":"not_answering","voice":"bf_emma"}}

curl -s -X POST $A/messages -H "$H" -H 'Content-Type: application/json' -d '{
  "id": "sl-1", "kind": "stop_loss", "topic": "risk", "time_ms": 1700000000000,
  "text": "ETH stop-loss filled on example: sold 0.5 at 2,900",
  "alert": {"id": "sl-1", "kind": "stop_loss", "market": "ETH", "side": "sell",
            "size": "0.5", "price": "2900", "account": "hyperliquid/example",
            "event_ms": 1700000000000, "detected_ms": 1700000000500, "late": false,
            "text": "ETH stop-loss filled on example: sold 0.5 at 2,900"}}'
# {"taken":true}

curl -s "$A/feed?after=0&topics=risk,ops" -H "$H"
# {"entries":[{"seq":1,"id":"sl-1","topic":"risk","kind":"stop_loss",
#   "time_ms":1700000000000,"taken_ms":1796418021180,
#   "text":"ETH stop-loss filled on example: sold 0.5 at 2,900",
#   "script":"Ethereum stop-loss filled on example, sold 0.5 at 2,900.",
#   "wording":{"by":"phrases"},"speak":true,
#   "clip":{"url":"/clips/1","ms":3200,"bytes":13000}}],"last":1,"more":false}

curl -s $A/topics -H "$H"                 # {"topics":["risk","markets","book","ops","algos"]}
curl -s -o clip.m4a $A/clips/1 -H "$H"
curl -s $A/settings -H "$H"               # {"movers":3}
curl -s -X PUT $A/settings -H "$H" -H 'Content-Type: application/json' -d '{"movers":5}'
```

A message with a field missing is `400` with the reason. A message whose
`id` was already taken is accepted and makes no second entry. `alert` is
present only for alerts; health messages and summaries carry `text` alone.

## An entry

| Field | Meaning |
|---|---|
| `seq` | its number: the feed's marker. Entries are numbered when they are complete, so a reader that asks `after` the last it saw never misses one |
| `text`, `script` | the message as written, and as spoken |
| `wording.by` | `phrases`, `model`, `fallback` (with `reason`: `late`, `not_running`, or the check that refused), `as_worded`, `unreadable` (with `reason`) |
| `speak` | `false` for a summary that repeats the last one: listed, never played |
| `clip` | `{url, ms, bytes}`; absent when not spoken or not rendered |
| `clip_error` | why a spoken entry has no clip, e.g. `no clip within 8 seconds` |

`/health` reports `voice_model.state` as `ready`, `missing` (with the path)
or `not_answering`, and `language_model.state` as `ready`, `not_ready` or
`off`. `today` counts, since local midnight, summaries that fell back to
stored phrases, messages the rules could not read, and clips that failed.

## Configuration

```text
galata-voice --data DIR [--bind ADDR:PORT] [--token-file PATH] [--words DIR]
             [--voice-url URL] [--voice-model DIR] [--voice NAME] [--voice-timeout-s N] [--converter PROGRAM]
             [--model-url URL] [--model-name NAME] [--model-timeout-s N]
             [--model-kinds market_update,pnl_summary,digest|none]
galata-voice check FILE-OR-DIRECTORY... [--since-ms N]
```

| Argument | Default | |
|---|---|---|
| `--bind` | `127.0.0.1:8795` | on a Mac the launcher binds the tailnet address |
| `--token-file` | `/run/secrets/voice_token` | |
| `--voice-url` | `http://127.0.0.1:8432` | the voice model's server |
| `--voice-model` | `var/voice/models/Kokoro-82M-bf16` | a folder, never a name to fetch |
| `--voice` | `bf_emma` | its first letter is the language |
| `--voice-timeout-s` | `8` | a clip not made in this time is listed without one |
| `--converter` | `afconvert` | makes the AAC clip |
| `--model-url` | none | without it there is no language model |
| `--model-name` | `local/inkling-2-mini` | |
| `--model-timeout-s` | `60` | a summary not worded in this time uses stored phrases |
| `--model-kinds` | all three | which summaries the model words; `none` turns it off |

**Running without the language model** is the default of the binary and a
supported way to run: every summary is worded from the stored phrases, with
the same figures. Alerts never use it.

The service renders one clip at a time and words one summary at a time, each
limit counting from the start of its own turn. It renders a word at start to
load the voice model, so the first alert after a start still has its clip.

Clips are kept 24 hours and at most 500 MB, the oldest removed first; an
entry outlives its clip. Everything is under `--data`: `entries.jsonl`,
`clips/`, `settings.json`, `spoken.json`.

## The watcher's side

The lane runs `galata-voice-offer` after `galata-notify`, for the same
message. It reads `voice.json` in the watcher's data folder:

```json
{"url": "http://<this Mac's tailnet name>:8795", "timeout_ms": 2000}
```

and its token from `/run/secrets/voice_token`. Without `voice.json` it does
nothing. Each offer's outcome is appended to `voice/offers.jsonl`: when, the
message's identifier, whether it was taken. The lane stops it after five
seconds and ignores its result.
