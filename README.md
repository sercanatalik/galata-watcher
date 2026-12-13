# galata-watcher

[![MIT](https://img.shields.io/badge/licence-MIT-blue.svg)](LICENSE-MIT)
[![Rust 1.98+](https://img.shields.io/badge/rust-1.98%2B-b7410e.svg)](rust-toolchain.toml)

**An always-on watcher for your Hyperliquid and Derive accounts that tells
you on Telegram when something happens, while the trading screen is
closed.**

It sends a message when:

- a take-profit or stop-loss order fills, within seconds;
- a position is liquidated, or a Derive subaccount is placed under
  liquidation;
- a position, or a Derive subaccount's margin, comes within a set distance
  of liquidation;
- a price crosses a level you set;
- a market on the shared watchlist moves 1% (or a step you set) from where
  it was last pinned;
- an algo trades on its paper account, or is enabled or disabled;
- an algo's position is set to the venue's after a hand trade in an
  instrument only it trades (topic `algos`);
- a service of the deployment, or the host it runs on, needs attention.

It also sends a daily digest, a PnL summary every quarter of an hour through
the day, and a market update every ten minutes. Each message has a topic
(`risk`, `markets`, `book`, `ops`, `algos`), so in a Telegram group with
topics the routine ones can be muted and the alerts kept loud. What each
message looks like is in [Alerts and summaries](docs/src/alerts.md).

> **Status: 0.x.** It runs today on a Mac under Apple `container`. A Docker
> Compose deployment for an always-on NAS is written but not yet verified.
> Documentation: [the book, in `docs/`](docs/src/SUMMARY.md), also at
> <https://sercanatalik.github.io/galata-watcher/>.

---

## Part of Galata

galata-watcher is the alerting screen of
[Galata](https://github.com/sercanatalik/galata-datawatch#galata-at-a-glance),
a Rust framework for algorithmic trading. Everything it reports comes from
one place:

```text
  galata-datawatch                     galata-watcher                Telegram
  +----------------+   accounts,      +----------------+  messages  +--------+
  | galata-markets | ---------------> | stream + polls | ---------> | topics |
  |  (one token)   |   prices, risk,  |  on a cereyan  |            +--------+
  +----------------+   algos, health  |     lane       |
                                      +----------------+
                                              ^
                                              | its API: accounts watched,
                                      galata-desk   levels, switches
```

- **It reads only galata-markets**
  ([galata-datawatch](https://github.com/sercanatalik/galata-datawatch)):
  the accounts' live stream for alerts, their history and state and market
  prices for the summaries, the algo registry, and the deployment's health.
  It asks no venue anything, holds no trading key and no account's address,
  and never places, amends or cancels an order.
- **It keys an account by venue and alias**, as galata-markets lists it, and
  names it in messages by its venue label where it has one.
- **[galata-desk](https://github.com/sercanatalik/galata-desk) edits it**
  through its [API](docs/src/api.md): which accounts are watched, the call
  levels drawn on its charts, stop alerts and the near-liquidation distance.
  Anything that can make an HTTP request can do the same. The watchlist is
  not the watcher's: it is the shared one galata-markets serves, which
  galata-desk changes.

Every Galata repository is listed in
[galata-datawatch's README](https://github.com/sercanatalik/galata-datawatch#the-repositories).

---

## Quick start (Mac)

You need an Apple silicon Mac with
[Apple container](https://github.com/apple/container) 1.7 or later, a
Telegram bot (see [Quick start › Create a Telegram bot](docs/src/quick-start.md#1-create-a-telegram-bot)), and galata-markets
running with a token for the watcher (`GALATA_MARKETS_TOKEN_WATCHER`).

```sh
git clone https://github.com/sercanatalik/galata-watcher
cd galata-watcher
container system start
mkdir -p var/secrets/lane var/secrets/api && chmod 700 var/secrets var/secrets/lane var/secrets/api
(umask 077 && printf '%s' '<bot token>' > var/secrets/lane/telegram_token)
(umask 077 && printf '%s' '<watcher token>' > var/secrets/lane/markets_token)
(umask 077 && printf '%s' '<watcher token>' > var/secrets/api/markets_token)
launchd/install.sh
```

Then write a first configuration through the API, as in
[Configuration](#configuration), and the alerts
start within a minute.

---

## How it is built

```
  galata-markets /v1/accounts/live --> galata-watcher-stream --> {"alert"} and {"mark"} lines
                                         ^                           |
  cron 1m (one at a time) --> flow watch-the-stream: acknowledges each mark,
                                         |   emit_event("account.<kind>", alert)
                                         v                           |
  cron 1m  --> flow watch-the-account --> galata-watcher-poll (levels, near liquidation) --> JSON lines
                                                                       |
               emit_event("account.<kind>", alert) <-------------------+
                       |
  rule on account.*  --+--> galata-notify --> Telegram
  rule on run.failed x3 / run.completed --> galata-notify --liveness broken|ok
  cron digest time --> flow send-the-digest --> galata-watcher-poll --digest --> galata-notify
  cron every 15m --> flow send-the-pnl-summary --> galata-watcher-poll --pnl --> galata-notify
  cron every 5m  --> flow send-the-algo-book-update --> galata-watcher-poll --algos --> galata-notify (hourly)
  cron every 10m --> flow send-the-market-update --> galata-watcher-poll --markets --> galata-notify
  cron every 5m  --> flow send-move-alerts --> galata-watcher-poll --moves --> galata-notify
  cron 1m  --> flow watch-the-services --> galata-watcher-poll --services --> galata-notify
  cron every 15m --> flow watch-the-risk-limits --> galata-watcher-poll --limits --> galata-notify
  cron every 5m  --> flow watch-the-host --> galata-watcher-poll --host --> galata-notify
    (reads var/data/host-snapshot.json, written natively by launchd every 5m:
     scripts/host-snapshot.sh, since the lane's container sees only its VM;
     and var/data/boot-report.json, written once per session by
     galata-datawatch's scripts/boot-report.sh: one "rebooted" alert per boot)
```

| Part | What it does |
|---|---|
| `crates/galata-watcher` | Library: config, the galata-markets client, the stream's rules, levels, summaries, message text. Tested against recorded events and a local stand-in for galata-markets. |
| `crates/galata-watcher-stream` | Follows the account stream and prints each alert as it happens; saves its place once the lane acknowledges it. |
| `crates/galata-watcher-poll` | One scheduled check: the call levels and Hyperliquid positions near liquidation, printing new alerts, then saving state. `--digest`, `--pnl`, `--algos`, `--markets`, `--moves`, `--services` and `--host` make the daily digest, the quarter-hourly PnL summary, the hourly algo book update, the ten-minute market update, the five-minute move alerts, the deployment's health and the host's instead. |
| `crates/galata-notify` | Sends one message to Telegram, or edits the standing one it sent before under the same key (a paper algo's), and records whether it was delivered. |
| `crates/galata-watcher-api` | Reads and writes the configuration, and lists alerts and health over HTTP. |
| `lane/` | The [cereyan](https://github.com/sercanatalik/cereyan) project that schedules the checks and turns alerts into messages. It only spawns the binaries above. |
| `scripts/run-container.sh`, `scripts/rotate-logs.sh`, `launchd/` | Running on a Mac: one service under Apple `container`, the two launchd agents that keep them running, and the native host collector and log rotation. |

How each check decides, and what it keeps so that nothing is missed or sent
twice, is in [How it is built](docs/src/architecture.md) and
[Alerts and summaries](docs/src/alerts.md).

---

## Configuration

The watcher keeps one configuration, read and written through its API with
`If-Match` on the version it was based on. A change is used from the next
check, within a minute, with no restart. A full one:

<!-- example-config: a test PUTs this block verbatim -->
```json
{
  "network": "mainnet",
  "telegram_chat": "123456789",
  "telegram_topics": { "risk": 2, "markets": 3, "book": 4, "ops": 5 },
  "near_liquidation_pct": "15",
  "digest": { "time": "07:00", "zone": "Europe/Istanbul" },
  "stop_alerts": true,
  "pnl_summary": true,
  "market_update": true,
  "markets_url": "http://100.64.0.7:8780",
  "levels": [
    { "id": "btc-support", "market": "BTC", "price": "58000", "direction": "below", "note": "weekly support" },
    { "market": "xyz:NVDA", "price": "210", "direction": "above" }
  ]
}
```

Leaving a field out gives its default. `markets_url` is required for anything
but the first write. Leave `accounts` out to watch every account galata-markets
serves the watcher, or name them by venue and alias:

```json
"accounts": [
  { "venue": "hyperliquid", "alias": "example" },
  { "venue": "derive-xyz", "alias": "example_derive_s1" }
]
```

Liquidation and near-liquidation alerts have no off switch. Every field, and
the topics, are in [Configuration](docs/src/configuration.md); the routes and
their answers are in [The API](docs/src/api.md).

---

## Documentation

| Page | Covers |
|---|---|
| [Quick start](docs/src/quick-start.md) | the Telegram bot, installing on a Mac, the first configuration |
| [Alerts and summaries](docs/src/alerts.md) | every message, what triggers it, and what it looks like |
| [Configuration](docs/src/configuration.md) | every field, accounts, levels, and topics for a quiet phone |
| [The API](docs/src/api.md) | the five routes, writing with `If-Match`, the answers |
| [On a Mac](docs/src/mac.md) | the launchd agents, secrets, updating, logs, the host collector |
| [On a NAS](docs/src/nas.md) | the Docker Compose deployment |
| [How it is built](docs/src/architecture.md) | the stream, the polls, the lane, and the state each keeps |
| [Measured](docs/src/measured.md) | what the deployment was measured doing |
| [Development](docs/src/development.md) | tests, the recorded events, the book itself |

---

## Development

```sh
cargo test --workspace
uv sync --project lane && (cd lane && uv run pytest)
scripts/check-python-flows.sh
```

## Licence

MIT. See [LICENSE-MIT](LICENSE-MIT).
