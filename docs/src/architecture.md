# How it is built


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
  cron every 15m --> flow watch-the-risk-limits --> galata-watcher-poll --limits --> galata-notify
  cron every 5m  --> flow watch-the-host --> galata-watcher-poll --host --> galata-notify
    (reads var/data/host-snapshot.json, written natively by launchd every 5m:
     scripts/host-snapshot.sh, since the lane's container sees only its VM;
     and var/data/boot-report.json, written once per session by
     galata-datawatch's scripts/boot-report.sh: one "rebooted" alert per boot)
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
- **Recorded liquidations**: the `liquidations` kind, the ledger's own row of
  each one, alerted once by its identity (account, phase, id), which is
  remembered for 35 days. A Derive liquidation takes a share of the
  subaccount with no fill, and the five-minute snapshot often misses the
  flag, so this is the alert that says it: the share taken and up to four
  instruments, never cash or a value. An auction's opening is said unless
  the subaccount is already alerted as under liquidation. Hyperliquid's
  record names the fills that carried it out and is dropped where those
  fills raise the alert. The ledger reads Derive's history every five
  minutes, so the alert is usually marked late, with the venue's time. A
  liquidation from before the watcher first followed the kind is the
  record's history and raises nothing. galata-markets must serve the kind
  before a watcher that follows it is started: an older one refuses the
  stream.
- **Near liquidation of a Derive subaccount**: its net maintenance margin
  within `near_liquidation_pct` of its value, rate-limited per subaccount.
  A Hyperliquid position's is judged every minute instead (below).
- **Nothing is missed or sent twice.** The last event handled is kept in
  `stream.json`, saved only once the lane has acknowledged every alert before
  it. On start, the watcher reads galata-markets' history from there, alerting
  what it missed as late, then follows the stream after it.
- **A paper algo's standing message.** `stream.json` also keeps each paper
  algo's positions and last trade, and numbers each standing message it
  makes. The alert carries `standing` (`algo/<name>` and that number); the
  lane passes them to galata-notify as `--standing KEY --standing-seq N`.
  galata-notify keeps the message it last delivered under each key in
  `notify/standing.json` and edits it (`editMessageText`) where it was sent to
  the same chat and thread; otherwise, or when Telegram cannot edit it, it
  posts and remembers the new one. A number older than the one kept is not
  sent. One lock, `notify/standing.lock`, is held from reading that file to
  writing it, so two messages under one key never both post.
- **Which accounts.** Every account galata-markets serves the watcher, or
  those the configuration's `accounts` names; asked again every minute, so a
  new Derive subaccount is watched without a restart.

**The PnL summary** gives each watched account's PnL over rolling 24h, 30D
and all-time windows: Hyperliquid's as the venue states them (perps, spot and
vaults), Derive's as the change in the subaccount's recorded value. Then each open position's
24-hour PnL, computed as in the digest, a `Closed / other` line that
makes the positions add up to the 24h figure, and the last three trades
(fills of one order together, at their average price). It is sent for each slot at
:00, :15, :30 and :45 in the digest's time zone, day and night, within ten minutes of the slot's start or not at all. The last slot
sent is kept in `pnl.json` on the data volume, so a restart never sends one
twice. To see one now, in a slot's first ten
minutes:

```sh
galata-watcher-poll --data var/data --pnl   # exit 3: no slot due
```

**The algo book update** states each algo's PnL, by its strategy on the
account it trades on, live and paper, with each strategy's open
positions and the last three trades, all from galata-markets' strategy
drill-down (`/v1/strategies/{venue}/{alias}` and its strategy and fills
levels) and its algo registry. It is sent at the start of every hour of the
digest's time zone, with the PnL summary's grace; the last hour sent is kept
in `algo-book.json` on the data volume. An hour with nothing to state is
recorded there and sends nothing.

**The market update** lists each Hyperliquid perpetual on the shared
watchlist — read from galata-markets' `/v1/watchlist` at each update, the one
list galata-desk and capture follow too —
with its last price (the mid, or the mark where there is no mid) and its
change over 24 hours, every ten minutes (:00, :10, :20 …), with the PnL summary's
grace and once-per-slot record (`markets.json`). It asks galata-markets
for market prices only: each market's price now, and its close a day ago and
its 24-hour range from the tape. Those reads go out together, up to eight
markets at a time, so an update waits on its slowest market rather than on
every market in turn; the moved markets' ranges for a move alert are asked
the same way.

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

**The book's risk limits** are read every quarter hour, day and night, from
galata-markets' `/v1/risk`, with the watcher's galata-markets token, in a
flow of their own (`watch-the-risk-limits`), not the PnL summary's, which is
quiet overnight.
- **A set limit changing state is said once:** breached, unmeasured, or
  within again. galata-risk owns the recovery band; the watcher adds none.
  A limit not set is never said.
- **Each limit's state last seen is kept in `limits.json`,** written after
  the alerts are recorded in `alerts.jsonl`, so a crash between the two says
  one again rather than losing it. An alert's id names the limit, the state
  and the measurement's time, so the repeat is deduplicated.
- **No usable answer judges nothing** and keeps `limits.json`: galata-markets
  or galata-risk being down is the health check's to say.

**The deployment's health** is read every minute from galata-markets'
`/v1/health` (galata-datawatch), at the configuration's `markets_url`. It
needs no token: galata-markets is on the tailnet only.
- **Each finding is said once, and its recovery once.** A service not
  reporting, refused or restarting, a ledger held or with its key near
  expiry, or the record judge's own findings are each sent when they first
  appear, and once more when they clear. What was said is kept in
  `services.json`, so a restart says nothing twice.
- **A finding of kind `adopted` is said once and never recovered.** It states
  a position on an algo account taken as the hand's; health lowers no state
  for it. `services.json` marks it a note, so its going is silent.
- **A finding of kind `resynced` is an algo message.** It states an algo's
  position set to the venue's. Its identity ends in the resync's time, so a
  later one in the same instrument is said again. It is an alert of kind
  `algo_resync`, in the algos topic; with no algos thread it is recorded in
  `alerts.jsonl` as unrouted and still marked said.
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
| `scripts/run-container.sh`, `launchd/` | Running on a Mac: one service under Apple `container`, and the two launchd agents that keep them running. |
