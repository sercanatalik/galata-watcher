# Configuration

The watcher keeps one configuration, read and written through the [API](api.md).

**The configuration.** `version` and each level's `generation` are set by
the API, and a writer's values for them are ignored. Leaving out
`accounts`, `near_liquidation_pct` (2 to 50, default 15), `network`,
`digest`, `stop_alerts`, `pnl_summary`, `market_update`, `market_classes`, `move_alerts`,
`move_pct` (0.5 to 10, default 1), `telegram_topics` or `levels` gives the default. A
`watchlist` an older galata-desk still writes is accepted and ignored. `markets_url` is galata-markets' address, `http://` or `https://`:
everything is read from it, so without it nothing is watched. Liquidation and
near-liquidation alerts have no off switch, and a field that tries to add
one is refused.

```json
{
  "accounts": [
    { "venue": "hyperliquid", "alias": "example" },
    { "venue": "derive-xyz", "alias": "example_derive_s1" }
  ],
  "network": "mainnet",
  "telegram_chat": "123456789",
  "telegram_topics": { "risk": 2, "markets": 3, "book": 4, "ops": 5 },
  "near_liquidation_pct": "15",
  "digest": { "time": "07:00", "zone": "Europe/Istanbul" },
  "stop_alerts": true,
  "pnl_summary": true,
  "market_update": true,
  "market_classes": { "xyz:TLT": "Rates" },
  "move_alerts": true,
  "move_pct": "1",
  "markets_url": "http://100.64.0.7:8780",
  "levels": [
    { "id": "btc-support", "market": "BTC", "price": "58000", "direction": "below", "note": "weekly support" },
    { "market": "xyz:NVDA", "price": "210", "direction": "above" }
  ]
}
```

**Telegram topics.** `telegram_topics` maps a topic (`risk`, `markets`,
`book`, `ops`) to its thread id in the group `telegram_chat` names. A topic
name other than those four, or a thread id that is not a whole number above
0, is refused. 1 is General's id. See below.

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

**Algo book update.** `algo_book` switches the hourly algo book update in
the `algos` topic on or off; it is on when left out. While it is off no
update is sent, and an hour that passed while it was off is not sent later. `algo_book_hide` is a list of algo names the update leaves out, for a
live algo that should not reach Telegram; none when left out. A hidden
algo is not read and counts in no total.

**Market update.** The markets the ten-minute update lists are the
shared watchlist's Hyperliquid perpetuals, in its order, read from
galata-markets: add or remove them in galata-desk, or through
galata-markets' `/v1/watchlist`. `market_update` switches the update on or
off; it is on when left out, and nothing is sent while the watchlist holds
none. The update groups the markets by asset class (see
[the update](alerts.md#market-update)); `market_classes` puts a market in
another class than its built-in one, by its full name: `{"xyz:TLT":
"Stocks"}`. A class is one of `Crypto`, `Indices`, `Stocks`, `Rates`, `FX`,
`Commodities` and `Other`; any other is refused.

**Move alerts.** `move_alerts` switches [move alerts](alerts.md#move-alerts)
on or off for every perpetual on the shared watchlist; it is on when left out.
`move_pct` is the move, in percent of a market's pinned price, that sends an
alert and pins the market again: from 0.5 to 10, 1 when left out. Switching
move alerts off forgets every pin, so switching them back on pins each market
afresh, silently.

**Accounts.** Leave `accounts` out to watch every account galata-markets
serves the watcher, a new Derive subaccount included as soon as it is
served. Or name some, by venue and alias, as galata-markets lists them
(`GET /accounts`). An address where an alias belongs is refused, and so is an
account galata-markets does not list. A configuration saved with an
`address`, before accounts were named by alias, is refused naming `accounts`:
write it again without one.

**galata-markets' token.** Both services read the watcher's token for
galata-markets from a secret of their own, `markets_token`: the lane for the
stream and the summaries, the API to list the accounts. See
[On a Mac](mac.md) and [On a NAS](nas.md).

**Network.** `network` is what galata-desk compares with the network it shows
before drawing the watcher's levels on its charts. It names no endpoint.

## Topics: a quiet phone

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

**Going back.** Remove `telegram_topics`, or set `telegram_chat` back to the
private chat. Both are a configuration write. A watcher older than topics
refuses a configuration that has `telegram_topics`, so remove it before
installing an older version.
