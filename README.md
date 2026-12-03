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
- a market on the shared watchlist moves 1% (or a step you set) from where it was last pinned.

It also sends a daily digest, every quarter of an hour through the day a PnL
summary that ends with the account's last three trades, and every ten minutes
the last price and 24-hour change of each market on galata-desk's
watchlist. Messages are
formatted (bold events, monospaced figures, aligned columns), and fall back
to plain text if Telegram refuses the formatting.

It reads everything from galata-markets
([galata-datawatch](https://github.com/sercanatalik/galata-datawatch)): the
accounts' live stream for alerts, and their history and state, and market
prices, for the summaries. It keys an account by venue and alias, names it
in messages by its venue label where it has one, asks no venue anything, holds no trading key and no account's address, and never
places, amends or cancels an order.

> **Status: 0.x.** It runs today on a Mac under Apple `container`. A Docker
> Compose deployment for an always-on NAS is written but not yet verified.
> Full documentation: <https://sercanatalik.github.io/galata-watcher/>

Part of the Galata trading framework.
[galata-desk](https://github.com/sercanatalik/galata-desk), the desktop app,
connects to this watcher's API: it chooses the accounts watched, draws the
call levels on its charts, edits the levels, stop alerts and
near-liquidation distance. The watchlist is not the watcher's: it is the
shared one galata-markets serves, which galata-desk changes. Anything that
can make an HTTP request can do the same.

## Quick start (Mac)

You need an Apple silicon Mac with
[Apple container](https://github.com/apple/container) 1.7 or later, a
Telegram bot (see [The Telegram bot](#the-telegram-bot)), and galata-markets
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
[step 4 below](#running-on-a-mac-with-apple-container), and the alerts
start within a minute.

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
  cron every 10m --> flow send-the-market-update --> galata-watcher-poll --markets --> galata-notify
  cron every 5m  --> flow send-move-alerts --> galata-watcher-poll --moves --> galata-notify
  cron 1m  --> flow watch-the-services --> galata-watcher-poll --services --> galata-notify
  cron every 5m  --> flow watch-the-host --> galata-watcher-poll --host --> galata-notify
    (reads var/data/host-snapshot.json, written natively by launchd every 5m:
     scripts/host-snapshot.sh, since the lane's container sees only its VM)
```

**Alerts from the account stream.** `galata-watcher-stream` holds
galata-markets' live account stream open for the watched accounts' fills,
order updates and Derive subaccount margin, and prints each alert as its
event arrives.
- **Take-profits and stop-losses** are told by the order update the fill's
  order names: Hyperliquid's order type, Derive's trigger type. An order's
  fills are one alert, sent once the order is stated filled, or ten seconds
  after its last fill.
- **Liquidations**: a Hyperliquid fill marked as liquidating the account, or
  a Derive subaccount stated under liquidation.
- **Near liquidation of a Derive subaccount**: its net maintenance margin
  within `near_liquidation_pct` of its value, rate-limited per subaccount.
  A Hyperliquid position's is judged every minute instead (below).
- **Nothing is missed or sent twice.** The last event handled is kept in
  `stream.json`, saved only once the lane has acknowledged every alert before
  it. On start, the watcher reads galata-markets' history from there, alerting
  what it missed as late, then follows the stream after it.
- **Which accounts.** Every account galata-markets serves the watcher, or
  those the configuration's `accounts` names; asked again every minute, so a
  new Derive subaccount is watched without a restart.

**The PnL summary** gives each watched account's PnL over rolling 24h, 30D
and all-time windows, as one grid with a row per account: Hyperliquid's as
the venue states them (perps, spot and vaults), Derive's as the change in the
subaccount's recorded value, named under the grid as a value change. An
account with no position and no change over 24 hours is left out, whatever
its balance.
Then the open positions, under `Open positions ($)`, grouped under each
account's name, each with two figures in dollars:
- `Δ`, its dollar risk, positive for long exposure: a perpetual's size times
  its mark, an option's amount times its delta times its underlying's
  Hyperliquid mark. There is no long/short marker, since the sign says it;
- `24h`, its 24-hour PnL, computed as in the digest. A Derive position's
  price a day ago is its own mark in the account's recorded positions then.

After the last trades, `Algos ($)` lists each registered algo's open
positions from its paper account, with `Δ`, unrealised PnL and 24-hour
realised PnL, and each
algo's own VaR and gross as galata-risk measures its paper account, and
`Net Δ ($)` nets the book and the algos per underlying. Neither is sent when
no algo holds a position.

An account's group ends with a `closed / other` row that makes its positions
add up to its 24h figure; then the last three trades by age (`12m`, `9h`, `2d`), fills of one
order together at their average price. Markets are named short: `ETH-PERP`
as `ETH`, a Derive option as `ETH 2400P`, with its expiry's day (`19`) only
when another expiry of the same strike is shown. Every table row is at most
32 characters, so none wraps on a phone; a name that would make a row longer
is cut and ends with `…`. It is sent for each slot at
:00, :15, :30 and :45 in the digest's time zone, day and night, within ten minutes of the slot's start or not at all. The last slot
sent is kept in `pnl.json` on the data volume, so a restart never sends one
twice. To see one now, in a slot's first ten
minutes:

```sh
galata-watcher-poll --data var/data --pnl   # exit 3: no slot due
```

**The market update** lists each Hyperliquid perpetual on the shared
watchlist — read from galata-markets' `/v1/watchlist` at each update, the one
list galata-desk and capture follow too —
with its last price (the mid, or the mark where there is no mid) and its
change over 24 hours, every ten minutes (:00, :10, :20 …), with the PnL summary's
grace and once-per-slot record (`markets.json`). It asks galata-markets
for market prices only: each market's price now, and its close a day ago from
the tape.

**Move alerts** read the shared watchlist and then each of its Hyperliquid
perpetuals' prices every five minutes, day and night, in one question to
galata-markets, and ask no price while the watchlist holds none. Options on
the watchlist are not checked for moves. When the watchlist cannot be read,
the last one read (`watchlist.json`) is checked, and every pin is kept. A market galata-markets does not serve is skipped. Each market
has a pin in `moves.json`: its first reading pins it silently, and a reading
`move_pct` or more from the pin is alerted and pins the market again at that
price. The pins are the only record, so a run repeated at once finds nothing,
and a crash between printing and saving the pins alerts the move again rather
than losing it. They are snapshots, not candles: a spike that reverses within
the five minutes is not seen.

**Call levels** are judged every minute from each armed market's highest and
lowest price since the previous check, from galata-markets' market window.

**Near liquidation of a Hyperliquid position** is judged every minute: each
watched Hyperliquid account's open positions, against each market's mark from
galata-markets' `/v1/prices`. The venue's account answer carries no mark, and
a position event comes only when the position changes, not when the price
moves, so the stream cannot judge it. A position whose mark is within
`near_liquidation_pct` of its liquidation price is alerted, rate-limited per
position (`state.json`'s `near_positions`). A mark more than five minutes old
is not used, and a position without a liquidation price is not judged. The
same marks value Hyperliquid positions in the PnL summary and the digest.

**The deployment's health** is read every minute from galata-markets'
`/v1/health` (galata-datawatch), at the configuration's `markets_url`. It
needs no token: galata-markets is on the tailnet only.
- **Each finding is said once, and its recovery once.** A service not
  reporting, refused or restarting, a ledger held or with its key near
  expiry, or the record judge's own findings are each sent when they first
  appear, and once more when they clear. What was said is kept in
  `services.json`, so a restart says nothing twice.
- **An unanswered galata-markets is counted.** After three asks in a row it
  is said once, and once again when it answers. Meanwhile nothing is alerted
  or recovered. It is not the watcher's own "broken", which is about the
  minute check.
- **Bursts are bounded.** More than five new findings at once are one
  message.
- **It is quiet until set.** Without `markets_url` the flow says nothing.

| Part | What it does |
|---|---|
| `crates/galata-watcher` | Library: config, the galata-markets client, the stream's rules, levels, summaries, message text. Tested against recorded events and a local stand-in for galata-markets. |
| `crates/galata-watcher-stream` | Follows the account stream and prints each alert as it happens; saves its place once the lane acknowledges it. |
| `crates/galata-watcher-poll` | One scheduled check: the call levels and Hyperliquid positions near liquidation, printing new alerts, then saving state. `--digest`, `--pnl`, `--markets`, `--moves`, `--services` and `--host` make the daily digest, the quarter-hourly PnL summary, the ten-minute market update, the five-minute move alerts, the deployment's health and the host's instead. |
| `crates/galata-notify` | Sends one message to Telegram and records whether it was delivered. |
| `crates/galata-watcher-api` | Reads and writes the configuration, and lists alerts and health over HTTP. |
| `lane/` | The [cereyan](https://github.com/sercanatalik/cereyan) project that schedules the checks and turns alerts into messages. It only spawns the binaries above. |
| `scripts/run-container.sh`, `scripts/rotate-logs.sh`, `launchd/` | Running on a Mac: one service under Apple `container`, the two launchd agents that keep them running, and the native host collector and log rotation. |

## The API

`galata-watcher-api` serves five routes. Every request, `/health` included,
needs `Authorization: Bearer <token>`; without it the answer is `401` with an
empty body. Publish it only on loopback, a LAN address or a Tailscale address.

| Route | Answers |
|---|---|
| `GET /config` | `200` with the configuration and `ETag: "<version>"`; `404` (with `ETag: "0"`) before the first write |
| `PUT /config` | replaces the whole configuration; see below |
| `GET /accounts` | `200` with the accounts galata-markets serves the watcher, each `{venue, alias, name, kinds, watched}`, `name` being the venue's label for it or `null`; `409` without `markets_url`, `503` without the API's galata-markets token, `502` when galata-markets refuses or does not answer |
| `GET /alerts?since=<ms>` | `200` with `{"alerts": [...]}`, newest first, each with `delivered` |
| `GET /health` | `200` with `last_ok_ms`, `last_error`, `last_error_ms`, `config_version` |

**Writing.** `PUT /config` must carry `If-Match` with the version it was
based on (`"0"` for the first write).

| Status | When |
|---|---|
| `200` | saved. The body is the new configuration, and `ETag` is the new version. |
| `428` | `If-Match` is missing. |
| `412` | another write came first. `ETag` names the current version: read it again and redo the edit. |
| `422` | `{"problems": [...]}`, one line per problem, each naming its field. Nothing is saved. |

A change is used from the next check, within a minute, with no restart. A
write naming accounts is checked against galata-markets' list first. `GET
/config` adds `problems` when the saved configuration is one the lane would
refuse, such as one saved before accounts were named by alias.

**The configuration.** `version` and each level's `generation` are set by
the API, and a writer's values for them are ignored. Leaving out
`accounts`, `near_liquidation_pct` (2 to 50, default 15), `network`,
`digest`, `stop_alerts`, `pnl_summary`, `market_update` or `levels` gives
the default. A `watchlist` an older galata-desk still writes is accepted and
ignored. `markets_url` is required for anything but the
first write. `telegram_topics` is optional: see
[Topics](#topics-a-quiet-phone). Liquidation and
near-liquidation alerts have no off switch, and a field that tries to add
one is refused.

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

**Accounts.** Leave `accounts` out to watch every account galata-markets
serves the watcher, a new one included as soon as it is served. Or name some,
by venue and alias, as galata-markets lists them (`GET /accounts`):

```json
"accounts": [
  { "venue": "hyperliquid", "alias": "main" },
  { "venue": "derive-xyz", "alias": "owner_s3" }
]
```

An address where an alias belongs is refused, and so is an account
galata-markets does not list. A configuration saved with an `address` (before
accounts were named by alias) is refused naming `accounts`: write it again
without one.

**Levels.** A read gives each level `"state": "armed"` or `"fired"`, and
`fired_at` (milliseconds) once it has fired. To re-arm a fired level, write it
back with `"state": "armed"`. A level can't be written as `"fired"`. A level
without an `id` gets one from its market, direction and price.

**Stop alerts.** `stop_alerts` switches take-profit and stop-loss alerts on
or off for every ticker at once. When on, each TP or SL order that fills
sends one alert, with its size and average price.

**PnL summary.** `pnl_summary` switches the quarter-hourly PnL summary on or
off; it is on when left out. While it is off no summary is sent, and a slot
that passed while it was off is not sent later.

**Market update.** The markets the ten-minute update lists are the
shared watchlist's Hyperliquid perpetuals, in its order, read from
galata-markets (`dynamic-watchlist-on-bus`): add or remove them in galata-desk,
or through galata-markets' `/v1/watchlist`. `market_update` switches the
update on or off; it is on when left out, and nothing is sent while the
watchlist holds none.

**Move alerts.** `move_alerts` switches move alerts on or off for every
perpetual on the shared watchlist; it is on when left out. `move_pct` is the step,
in percent of a market's pinned price: from 0.5 to 10, 1 when left out.

**galata-markets.** `markets_url` is galata-markets' address on the tailnet,
`http://<the Mac's tailnet name>:8780`. Every alert and summary is read from
it, with the watcher's token in `markets_token` (see the secrets below).
Without it nothing is watched, and the services mode is quiet.

`network` is what galata-desk compares with the network it shows before it
draws the watcher's levels on its charts. It names no endpoint.

## The Telegram bot

1. In Telegram, message `@BotFather`, send `/newbot`, and follow the prompts.
   It replies with the bot's token.
2. Open a chat with the new bot and send it any message.
3. Open `https://api.telegram.org/bot<TOKEN>/getUpdates` in a browser. The
   `chat.id` in the answer is your chat id.

A leaked bot token can only send messages as this bot. To replace it, send
`/revoke` to `@BotFather`.

### Algo trades

galata-markets' algos (`add-algo-trade-alerts`) each trade on a paper
account of their own. The watcher reads the registry (`GET /v1/algos`) every
minute, follows each algo's account, and posts each of its orders once
filled, its fills combined:

```text
🤖 a1 bought 15.61 HYPE (hyperliquid) at 64.04
position 15.61 HYPE
```

and each enable or disable, with who made it. A paper account no algo trades
is not followed, and no risk alert is ever made from an algo's account. The
watcher's galata-markets token needs paper reads, which galata-markets grants
it.

### Topics: a quiet phone

Every message has a topic, decided by its kind:

| Topic | Messages | On the phone |
|---|---|---|
| `risk` | take-profit and stop-loss fills, unclassified fills, liquidations, near liquidation, call levels | keep on |
| `markets` | the market update, move alerts | mute |
| `book` | the PnL summary, the daily digest | mute |
| `ops` | the deployment's health, the host's (its three-hourly status and its alerts), "watcher broken" and "recovered" | keep on |
| `algos` | each algo's trade on its paper account, and an algo enabled or disabled | as you like |

In a private chat with the bot they all arrive together. To give each its
own thread, which can be muted on its own:

1. Create a Telegram group, turn on **Topics** in its settings, and add the
   bot as a member.
2. Create the topics: risk, markets, book and ops, and algos if algos trade.
3. In each topic, copy a message's link. It reads
   `https://t.me/c/<group>/<thread>/<message>`: the middle number is the
   topic's thread id.
4. The group's chat id is `-100` followed by `<group>`, for example
   `-1001234567890`.
5. Write `telegram_chat` as that id and `telegram_topics` as the thread ids,
   for example `"telegram_topics": {"risk": 2, "markets": 3, "book": 4, "ops": 5}`.
6. In Telegram on the phone, mute markets and book.

A topic left out of `telegram_topics` goes to the group's General topic,
**except algos**: while it has no thread id, no algo message is sent at all.
Each is recorded in the alert history as `"unrouted": true`, so algo traffic
never fills General.
So does a message to a topic that has been deleted or closed: it is sent
again to General at once, and its delivery is recorded as having fallen
back. No message is lost to routing.

## Running on a Mac with Apple container

While galata-watcher is being developed, it runs on a Mac under
[Apple container](https://github.com/apple/container) (1.7 or later), on
Apple silicon. Two launchd agents, `com.galata.watcher.lane` and
`com.galata.watcher.api`, each run `scripts/run-container.sh`, which starts
one container in the foreground. launchd restarts it if it exits, and starts
it again at login. A third, `com.galata.watcher.host`, runs natively, outside
any container: every five minutes `scripts/host-snapshot.sh` writes a
snapshot of the Mac (memory, CPU, the Data volume) to
`var/data/host-snapshot.json`, which the lane reports. From inside its
container the lane could measure only the container's VM. A fourth,
`com.galata.watcher.logs`, also native, runs `scripts/rotate-logs.sh` every
hour: each `var/logs/*.log` over 20 MiB is copied aside compressed
(`<name>.log.1.gz`, five kept) and emptied in place, where its service goes
on writing with no restart. `scripts/check-rotate-logs.sh` proves it in a
scratch folder.

| | |
|---|---|
| Data (configuration, cursors, alert history, cereyan's store) | `var/data/` |
| Logs | `var/logs/lane.log`, `var/logs/api.log`, `var/logs/host.log` |
| Secrets, mode 0600, each folder mounted only into its own container | `var/secrets/lane/telegram_token` and `markets_token`; `var/secrets/api/api_token` and `markets_token` |
| API | `http://127.0.0.1:8790`, this Mac only |

**It only alerts while the Mac is awake.** A Mac that sleeps or is off sends
nothing. When it wakes, the watcher reads what it missed from galata-markets'
history and sends it, each alert marked late with the time it happened, and a missing 07:00 digest is the sign that
it was down. Check the Mac's sleep settings with `pmset -g`. The NAS
deployment below doesn't have this limit.

**1. Start Apple container once by hand**, so it can install its kernel:
`container system start`.

**2. Put the secrets in place**: the bot token (see the section above), and
galata-markets' token for the watcher (its `GALATA_MARKETS_TOKEN_WATCHER`) in
both services' folders, since the lane reads the stream and the summaries with
it and the API lists the accounts with it:

```sh
mkdir -p var/secrets/lane var/secrets/api && chmod 700 var/secrets var/secrets/lane var/secrets/api
(umask 077 && printf '%s' '<bot token>' > var/secrets/lane/telegram_token)
(umask 077 && printf '%s' '<watcher token>' > var/secrets/lane/markets_token)
(umask 077 && printf '%s' '<watcher token>' > var/secrets/api/markets_token)
```

The launcher refuses any other file in either folder.

**3. Install.** This builds the image (several minutes the first time),
creates `var/secrets/api/api_token` if there is none, checks both services,
and loads their agents and the host collector's:

```sh
launchd/install.sh
```

If a precondition is missing, it says which one and loads nothing.
`scripts/run-container.sh --check lane` (or `api`) checks one service the
same way.

**4. Write the first configuration** through the API, watching every account
galata-markets serves the watcher:

```sh
curl -X PUT http://127.0.0.1:8790/config \
  -H "Authorization: Bearer $(cat var/secrets/api/api_token)" \
  -H 'If-Match: "0"' \
  -d '{"telegram_chat": "<chat id>", "markets_url": "http://<galata-markets address>:8780"}'
```

If a configuration was already written, `If-Match` must carry its version:
`GET /config` returns it in `ETag`. `GET /accounts` lists the accounts it
watches. Within a minute, `GET /health` should report a `last_ok_ms`, and the
lane's `watch-the-stream` run says which accounts it follows. If the digest time has already passed that day, the
day's digest arrives on Telegram within five minutes: the first sign that
delivery works.

**Updating.** Run `git pull && launchd/install.sh`. The image is rebuilt and
the agents restart on it. `var/` is kept.

**Replacing a secret.** Overwrite the file, then restart its agent:
`launchctl kickstart -k gui/$(id -u)/com.galata.watcher.lane` (or `.api`).

**Looking at the lane.** cereyan's UI listens only inside the lane's
container. Its CLI works from there:

```sh
container exec gw-lane cereyan runs ls
container exec gw-lane cereyan runs ls --state Failed
```

**Removing it.** `launchd/install.sh --uninstall` stops and removes the
four agents and leaves `var/` alone.

**Looking at the host snapshot.** `scripts/host-snapshot.sh --print` prints
what the collector would write, without writing it. A figure it could not
read is `null`, and is shown as `?` in the status message.

## Deploying on the NAS (next)

The same image, under Docker Compose on a NAS that stays on, so alerts don't
depend on the Mac. This deployment is written but not yet verified on the
NAS. The watcher runs as two containers (`lane` and `api`), with a data volume
and three secret files. It only makes outgoing calls, to galata-markets and
to Telegram, apart from the API port.

**1. Find the NAS's CPU.** On the NAS, `uname -m` prints `x86_64` (build
for `linux/amd64`) or `aarch64` (`linux/arm64`). Building on the NAS itself
needs no flag.

**2. Create the Telegram bot** (see above).

**3. Put the secrets on the NAS**, next to `compose.yaml`, readable only by
the image's user (uid 10001):

```sh
mkdir -p secrets
printf '%s' '<bot token>' > secrets/telegram_token
printf '%s' '<watcher token>' > secrets/markets_token   # galata-markets' GALATA_MARKETS_TOKEN_WATCHER
openssl rand -hex 32 > secrets/api_token      # galata-desk will need this one
sudo chown 10001 secrets/*
chmod 600 secrets/*
```

**4. Start it**, with the API on the NAS's LAN or Tailscale address:

```sh
WATCHER_API_HOST=<NAS address> docker compose up -d --build
```

**5. Write the first configuration** through the API (see the example above):

```sh
curl -X PUT http://<NAS address>:8790/config \
  -H "Authorization: Bearer $(cat secrets/api_token)" \
  -H 'If-Match: "0"' \
  -d '{"telegram_chat": "<chat id>", "markets_url": "http://<galata-markets address>:8780"}'
```

Within a minute, `GET /health` should report a `last_ok_ms`. If the
digest time has already passed that day, the day's digest arrives on Telegram
within five minutes: the first sign that delivery works.

**Looking at the lane.** cereyan's UI is published nowhere. Its CLI works
from inside the container:

```sh
docker compose exec lane cereyan runs ls
```

**Updating.** Run `git pull && docker compose up -d --build`. The data volume
keeps the configuration, cursors and alert history across rebuilds.

## Development

```sh
cargo test --workspace
uv sync --project lane && (cd lane && uv run pytest)
scripts/check-python-flows.sh
```

## Licence

MIT. See [LICENSE-MIT](LICENSE-MIT).
