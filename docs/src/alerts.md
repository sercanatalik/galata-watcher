# Alerts and summaries

**How an account is named.** A message names an account by the label its
venue gives it, such as the label of a Derive subaccount set on derive.xyz,
and by its alias (`example_derive_s1`, `example`) where it has none. A label two accounts
share, or one that is another account's alias, names neither: both are named
by alias. A changed label is used from the first message after galata-datawatch's
next wallet snapshot. Configuration, history and the API keep the alias.

Every message goes to the Telegram chat in the
[configuration](configuration.md), into its topic's thread when the chat is
a group with [topics](configuration.md#topics-a-quiet-phone): fills,
liquidations, near liquidation, call levels and the book's risk limits to `risk`, the market update
and move alerts to `markets`, the PnL summary and the digest to `book`, and
health, the deployment's and the host's, to `ops`, and each algo's trades,
switches and resyncs to `algos`. Fills, liquidations and a Derive subaccount's
near liquidation come from galata-markets' live account stream and are sent
within seconds; call levels, and a Hyperliquid position's near liquidation
(against its market's mark), are judged every minute; the summaries are sent
on their schedules.

Messages are sent formatted: an icon for the kind of message, the event in
bold, figures in monospace and lists in aligned columns. The examples below
are the plain wording, which is also what the alert history keeps and
galata-desk shows. If Telegram ever refuses a message's formatting, it is
sent again at once as plain text.

## Alerts

| When | Message |
|---|---|
| A take-profit fills | 🟢 `ETH take-profit filled on example: sold 0.5 at 3,400` |
| A stop-loss fills | 🔴 `ETH stop-loss filled on example: sold 0.5 at 2,900` |
| A position is liquidated | 🚨 `BTC long LIQUIDATED on example: 0.1 at 52,000` |
| A Derive subaccount is placed under liquidation | 🚨 `example_derive_s1 UNDER LIQUIDATION: the venue is liquidating the subaccount` |
| Derive opens a liquidation auction on a subaccount | 🚨 `example_derive_s1 LIQUIDATION OPENED: the venue opened an auction on the subaccount` |
| A share of a Derive subaccount is taken | 🚨 `example_derive_s1 LIQUIDATED: 10% taken: ETH-PERP, ETH-20261225-4000-C` |
| A position nears liquidation | ⚠️ `BTC near liquidation on example: mark 54,000, liquidation 52,000, 3.7% away` |
| A Derive subaccount nears liquidation | ⚠️ `example_derive_s1 near liquidation: value 10,000, net maintenance margin 1,200, 12% of value` |
| A price crosses a call level | 🔔 `BTC crossed below 58,000: weekly support` |
| A watched market moves the step from its pin | ▲ `ETH up 1.3% to 3,412.5 (pinned 3,368.7), daily high 3,420` |

- **Each alert names the account** by its alias: `example`, `example_derive_s1`.
- **Stop alerts** (take-profit and stop-loss) have one switch for every
  ticker: `stop_alerts`. A stop or take-profit is told by its order: on
  Hyperliquid by the order type, on Derive by its trigger type. An order's
  fills are one alert, at their average price.
- **Liquidation and near-liquidation alerts** can't be switched off. The
  near-liquidation distance is `near_liquidation_pct`, 2 to 50, 15 by
  default: a Hyperliquid position's mark that close to its liquidation price,
  or a Derive subaccount's net maintenance margin that small a share of its
  value. Derive liquidates a subaccount, not a position. The Derive alert is
  the one alert that names an account's value.
- **Each share Derive takes of a subaccount is its own alert**, from the
  ledger's record of it, naming the share and up to four of the instruments
  and no cash or value. The record is read every five minutes, so the alert
  usually says `[late: happened …]` with the venue's time.
- **A call level** fires once, then waits to be re-armed.
- **A move alert** re-arms itself: see [Move alerts](#move-alerts).

An alert missed while the Mac was asleep or the watcher was down is read from
galata-markets' history when it starts again, and sent marked `[late:
happened <time>]`. Nothing is missed or sent twice: the watcher keeps the last
event it handled.

## Daily digest

Once a day at `digest.time` in `digest.zone`: a table of open positions,
grouped under each account's name as in the PnL summary, with
their dollar risk (`Δ`, as in the PnL summary: a perpetual's size times its
mark, an option's amount times its delta times its underlying's mark), their
24-hour PnL, whether a stop-loss (SL) and a take-profit (TP) rest, and
the distance from liquidation; a warning naming every position without a
stop-loss; markets are named as in the PnL summary (`ETH`, `ETH 1600P`); an option's
distance from liquidation is measured from its underlying's price, since
Derive states its liquidation price in the underlying's terms; the number of armed levels; and how many alerts went since the
last digest.

```text
🗓 Daily digest, 2026-11-20
Open positions
           Δ  24h SL TP  Liq
example
 BTC +$30.0k +$120 ✓  ✗  8.2%
 ETH -$12.0k  -$45 ✗  ✓   21%
⚠️ No stop-loss: ETH
Armed call levels: 2
Alerts since the last digest: 3
```

A missing digest is the sign that the watcher was down.

## PnL summary

At :00, :15, :30 and :45 in the digest's time zone, day and night: each watched account's PnL over 24h, 30D and all-time windows, each
open position's dollar risk (`Δ`) and 24-hour PnL, a `closed / other` line
that makes the positions add up to the 24h figure, and the last three trades as a reminder of what was
done. A Hyperliquid account's windows are the venue's own (perps, spot and
vaults). A Derive subaccount's are the change in its recorded value over each
window: a deposit or withdrawal in the window moves it too, and the summary
does not label it. With more than one account, each account's windows come under its
alias. Each registered algo has a row of its own after the accounts: its
paper account's PnL since its last reset, as its positions are marked now,
less the PnL at each window's start (a window older than the reset counts
from zero), with a line saying so. Fills of
one order count as one trade, at their average price.

```text
📊 PnL summary, 14:30
24h        +$1,235
30D        -$4,102
All-time  +$18,870
Open positions ($)
                    Δ  24h
example
 BTC           +30.0k +912
 ETH           -12.0k -140
 closed / other       +463
example_derive_s1
 ETH 2400P     +11.8k -235
Last trades ($)
 9m BTC     +2,965 @59,300  +40
 1h ETH     -6,024 @3,012   -88
 7h HYPE sp -12.8k @64     +117
Algos ($)
                 Δ  All
a1
 BTC        -2,000  +11
 HYPE       +1,002   +2
 SOL                +31
 total        -998  +44
a1: VaR 99% $95, gross $3,002
Net Δ ($)
          Book  Algos    Net
BTC     +30.0k -2,000 +28.0k
ETH      -362         -362
HYPE           +1,002 +1,002
total   +29.6k   -998 +28.6k
Book risk
1-day VaR 99%         $1,250
Gross                $48,211
Largest      BTC 72% of VaR
Gamma 99%               $195
Vega         $300 at +5 vol
Strategies (- hedges)
trend            $1,500    150%
carry             -$500    -50%
Diversification          $1,000
```

**Algos ($)** lists each registered algo's open positions, from its paper
account, under the algo's name: each one's dollar risk (`Δ`, size times
mark) and what the algo has made in it since its last reset (`All`: its
fills' closed PnL less their fees, its unrealised PnL and the funding it
received), a market closed out since the reset on a row of its own with a
blank `Δ`. The total's `All` is the algo's own PnL, the figure in the grid,
and a `closed / other` row states whatever the markets' rows do not hold of
it (funding on a market since closed). Then a
line per algo with its own 1-day VaR at 99% and gross, from galata-risk's
measurement of its paper account (`/v1/risk/paper/{alias}`), which is apart
from the book's: `risk unavailable` where it cannot be had. Then
**Net Δ ($)** nets the book and the algos per underlying: a market's name
less its dex prefix and a perpetual's `-PERP`, an option counted in its
underlying (`ETH 2400P` nets as `ETH`), a side holding none of it left blank.
With no algo holding a position neither table is sent; a registry or account
that cannot be read reads `Algos: could not be read.`, and the rest of the
summary is sent as ever. Paper accounts stay out of the book's own windows,
positions and digest.

In **Last trades ($)** each trade reads its age, its market, its dollar
notional (size times average price, positive bought, negative sold), its
average price (to five significant figures) and what it has made since at
its market's mark now: the held position's mark, else Hyperliquid's. A
Derive market no longer held has no mark and reads `n/a`. A market drops its
`xyz:` prefix here (`BRENTOIL`, not `xyz:BRENTOIL`), so its name fits, as it
does under Open positions. A
Hyperliquid spot pair, which the venue names by index (`@107`), reads as its
base and `sp` where quoted in USDC (`HYPE sp`), from galata-markets' spot
pairs, and is marked by them where their mark is no more than ten minutes
old; where they cannot be had it keeps the venue's name and reads `n/a`.

An account that holds no position and has gained or lost nothing over 24
hours is left out, whatever its balance; one emptied today is still shown,
with the day's change. Every table row is at most 32 characters, so none
wraps on a phone: a name that would make a row longer is cut and ends with
`…`.

In **Open positions ($)** both figures are dollars:
- **Δ** is the position's dollar risk, positive for long exposure. A
  perpetual's is its size times its mark. An option's is its amount times its
  delta times its underlying's Hyperliquid mark, so a short put reads positive
  and a short call negative. There is no long/short marker: the sign says it.
- **24h** is its PnL over the last 24 hours: the price move, trades and fees,
  and funding. A Derive position's price a day ago is its own mark in the
  account's recorded positions from then; with none recorded, it reads `n/a`.

B is a buy and S a sell. Trade times are the time for today, the weekday
within the last week, and the date before that.

The **book risk** is the whole book's, across every venue, as galata-risk last
measured it and galata-markets serves it (`/v1/risk`):
- the 1-day value at risk at 99%;
- the gross exposure;
- the factor carrying the largest share of the VaR.

When the book holds options, two more lines follow, as book totals:
- **Gamma 99%**, the loss a 1-day move at 99% would cost the options'
  gamma, beside the VaR and not in it;
- **Vega**, the loss of a rise in implied volatility of the stated points
  (5 unless the deployment sets another), for a book short volatility, or of
  a fall, for one long it.

A figure galata-risk could not measure reads "not measured". The per-ticker
breakdown of spot, perpetual and options is in galata-desk, not here.

A measurement more than fifteen minutes old says its age. A book that could
not be measured says why, for example a held market with no daily history.
When galata-markets has no answer, the line reads "Book risk unavailable."
None of these stops the summary.

Beneath the book risk, **Strategies** lists the book's strategies as
galata-risk measured them (`add-strategy-risk-summary`), each strategy summed
across every account under its name:
- each strategy's **share of the VaR**, in dollars and as a percentage of
  it, largest first. The shares add up to the VaR. A negative share hedges
  the book, and the heading says so with `(- hedges)`;
- at most five by name; any more are one row, such as `2 more`, with their
  shares added together;
- **unattributed**, what no strategy accounts for (a fill between two
  reads), where there is any;
- the **diversification**: how much less the VaR is than the strategies'
  VaRs alone added up.

A long strategy name is shortened with `…`; its figures never are. When
galata-risk cannot measure a strategy, one line names the first reason
instead, and no strategy figure is shown. A galata-risk that states no
strategies leaves the summary as it was. Strategies are reported, never
alerted on. Each strategy's VaR alone and exposure are in galata-desk.


A slot is sent within ten minutes of its start or not at all, and never
twice, even across a restart. `pnl_summary: false` turns it off.

## Market update

Every ten minutes in the digest's time zone, day and night: each market on the watchlist with its last price, its change over
24 hours, and where it sits in its range over the day, grouped by asset
class. The watchlist is the shared one, galata-markets' `/v1/watchlist`,
which galata-desk and capture follow too; its Hyperliquid perpetuals are
listed, and its options are not.

```text
📈 Markets, 14:10
         last  24h%   H%   L%
Crypto
BTC  64,798.5 +0.29 -0.9 +1.4
ETH   3,100.5 +3.35 -0.2 +4.0
Stocks
NVDA   157.63 -2.32 -2.7 +0.5
```

- **The classes** come in this order: Crypto, Indices, Stocks, Rates, FX,
  Commodities, Other. A class nothing is watched in is left out, and the
  markets of one class keep the watchlist's order. A main-dex market is
  Crypto and a `para:` market Rates. An `xyz:` market is a stock, except
  SP500 and XYZ100 (Indices), TLT (Rates), EUR, JPY and GBP (FX), and CL,
  BRENTOIL, GOLD and SILVER (Commodities). A market of any other dex is
  Other. `market_classes` in the [configuration](configuration.md) puts a
  market in another class.
- **24h%** is the change from the price 24 hours ago, to two places.
- **H%** is how far the last is below its 24-hour high, and **L%** how far
  above its 24-hour low, to one place: `-0.9` and `+1.4` sit 0.9% under the
  high and 1.4% over the low; `+0.0` under H% is at the high. The range is
  the tape's hour bars from the hour holding a day ago to the hour still
  forming, so it reaches back 24 to 25 hours, and it always includes the
  last.
- The header carries the `%`; the figures do not.
- Markets are named without `xyz:` (`NVDA`), unless two watched markets
  would then read alike, when both keep their full names. The alert history
  and galata-desk keep full names.

A market galata-markets does not serve reads `n/a` throughout; a change
over 24 hours its tape holds no price for reads `n/a`, and so do H% and L%
for a market the tape holds no hour bars of over the day. Like the PnL summary, a slot
is sent within ten minutes of its start or not at all, and never twice.
Nothing is sent while the watchlist is empty, and `market_update: false`
turns it off.

## Move alerts

Every five minutes, day and night, the watcher reads the last price (the
mid, or the mark where there is no mid) of each market on the watchlist and
compares it with the price it last pinned for that market:

- A market's first reading pins it, and sends nothing.
- A reading `move_pct` (1% by default) or more from the pin, up or down,
  sends an alert and pins the market again at that price. A steady 3% climb
  is told as three alerts, and a 2.7% jump between two readings as one.
- Markets that moved in the same five minutes share one message, ▲ when all
  rose, ▼ when all fell, ↕ when mixed:

```text
↕ BTC down 1.1% to 60,350 (pinned 61,000), daily low 60,210
ETH up 1.3% to 3,412.5 (pinned 3,368.7), daily high 3,420
```

A market that fell is followed by its low over the last 24 hours, one that
rose by its high, from the tape's hour bars. The range is asked only of a
market that moved; where the tape has none, or cannot be read, the line ends
at the pin.

Pins survive a restart, so a move made while the watcher was down is sent
when it is back. A market taken off the watchlist forgets its pin, and so
does every market when `move_alerts` is set to `false`; either way the next
reading pins afresh. The readings are five minutes apart, so a spike that
turns back within them is not seen. There are no quiet hours.

## Algo trades

galata-markets' algos (`add-algo-trade-alerts`) each trade on a paper
account of their own. The watcher reads the registry (`GET /v1/algos`) every
minute and follows each algo's account. Each algo has **one standing
message** (`edit-algo-position-message`), edited after each of its orders
fills (its fills combined) to state its open positions, as its fills state
them, and its last trade:

```text
🤖 a1
ETH (hyperliquid) -0.5
HYPE (hyperliquid) 10
last: sold 0.5 ETH at 3,400 · 2026-12-06 09:41 UTC
```

or `🤖 a1 flat` above the last trade. Telegram does not notify an edit; the
alert history still keeps each trade as its own alert. A market whose fills
never stated where it stood reads `?`; at most 40 markets are listed. The
algo's first trade, or one whose message was deleted or sits in a topic
other than `algos` now, posts a new standing message, which later trades
edit. An algo trading on a real account, its orders told apart by client
id, still posts each order as a new message:

```text
🤖 a3 bought 2 HYPE (hyperliquid) at 64
position 3 HYPE
```

Each enable or disable is a new message, with who made it. A paper account no algo trades
is not followed, and no risk alert is ever made from an algo's account. The
watcher's galata-markets token needs paper reads, which galata-markets grants
it. Each goes to the `algos` topic, and to nowhere while that topic has no
thread (see [Topics](configuration.md#topics-a-quiet-phone)).

## Algo book update

Every hour on the hour in the digest's time zone, day and night, as a new
message in the `algos` topic (`add-algo-book-update`): how the algos stand.
It covers every account a registered algo trades on, enabled or not: a real
account under `Live`, an algo's paper account under `Paper`. A paper account
no algo names is left out.

```text
🤖 Algo book, 14:00
PnL ($)  3h   6h  24h  30D  All
Live    +20  +45 +120 +573 +610
 a1     +20  +45 +120 +573 +610
Paper    +0  +70  +70  +70  +87
 a2      +0 +100 +100 +100 +104
 a3      +0  -30  -30  -30  -17
Positions ($)      Δ uPnL
a1
 BTC          +12.0k +480
a2
 ETH            -574   +3
Last trades ($)
a2
 ETH 2h   -574 @1,451.2
a1
 BTC 5h +2,000 @61,240
3h-30D realised; All with open.
a1: All from 16 Dec 04:33.
```

- **PnL by strategy.** One row for each algo's strategy, as galata-markets'
  strategy drill-down states it for the account the algo trades on, over
  3, 6 and 24 hours, 30 days and all of its history. What else the drill-down states
  for a shared real account, orders placed by hand and opening holdings, is
  no algo's and is left out. 3h to 30D are realised, with fees and funding; only All holds the open
  positions' unrealised PnL as well. A paper account's All counts from its
  last reset. A figure the drill-down does not state reads `n/a`, as do 3h
  and 6h from a galata-markets that does not offer them. Figures are five
  characters at most so that five periods fit a phone: whole dollars below
  $1,000, then `+1.2k`, `+12k`, `+123k`, `+1.2M`.
- **A strategy's PnL start.** A strategy given a start in galata-markets
  (`add-strategy-pnl-start`) counts from it in every period, and a line
  beneath the grid says when, in the digest's time zone:
  `a1: All from 16 Dec 04:33.`
- **Live and Paper** are each the sum of the algos' strategies on that
  side, one with no row included; `n/a` where a part is not stated. A side
  on which no algo has traded is left out.
- **A strategy holding nothing, with nothing over 24 hours, has no row.**
  An hour in which no strategy has a row sends nothing.
- **Positions** are each strategy's instruments with a size: its dollar
  exposure (`Δ`) and its unrealised PnL (`uPnL`), which is where a strategy
  that only holds shows its day.
- **Last trades** are the three newest orders of the last 30 days across
  those strategies, newest first, each run of one strategy's trades under
  its name: the market, its age, its dollar size (bought positive) and its
  average price. Fills of one order are one trade.
- An account whose drill-down cannot be read is named in a line, its side's
  total reads `n/a`, and the rest is sent. When the algo registry itself
  cannot be read nothing is sent, and the next ask, five minutes later and
  still inside the hour's ten minutes, tries again.

It is sent within ten minutes of the hour's start or not at all, once, by
`algo-book.json` on the data volume. `algo_book: false` in the configuration
switches it off; it is on when absent. Like every algo message it goes to
nowhere while the `algos` topic has no thread. The voice service keeps it
and never says it. To see one now, in an hour's first ten minutes:

```sh
galata-watcher-poll --data var/data --algos   # exit 3: no hour due, or nothing to state
```

## The deployment's health

Every minute the watcher asks galata-markets' `/v1/health`, at `markets_url`,
how the deployment's services stand: capture, the ledgers, the jobs lane and
the record's judge.
- **When a finding appears**, it is sent once: which service, what was
  observed, what was expected. Examples are a ledger not reporting, a venue
  held for a rate refusal, a session key near its expiry, and a service
  refused at start or restarting in a loop.
- **When it clears**, a recovery is sent once.
- **Across restarts:** what was said is kept, so a restart repeats nothing.
- **Bursts:** more than five new findings at once are one message.
- **A position adopted as the hand's** on an algo account is a statement, not
  a fault: galata-exec found a position no algo holds and now reconciles
  around it, sending no order. It is said once, marked ℹ️, never folded into
  a burst, and nothing is sent when the position is closed.
- **An algo's position resynced to the venue's** is a statement too, and
  the algo's matter (`alert-on-algo-resync`): someone traded by hand in an
  instrument only that algo trades, so galata-exec gave the trade to the
  algo and the algo reset that leg. No order was sent. It goes to `algos`,
  never to `ops`: one message naming the account, the algo, the instrument,
  the time and whether a hand fill or an adoption made it, with no size or
  price. Several fills between two checks are one message; a later hand
  trade in the same instrument is another. Nothing is sent when health stops
  stating it, and nothing at all while the `algos` topic has no thread.

If galata-markets does not answer three times in a row, the watcher sends
**the deployment's health cannot be read**, once, with the last error, and
**can be read again** when it answers. That is not **watcher broken**, below:
the watcher is well, and galata-markets is not.

## The book's risk limits

Every quarter hour, day and night, the watcher asks galata-markets'
`/v1/risk` for the state of each risk limit galata-risk evaluates: VaR,
gross and concentration (`[risk]` in galata-datawatch's overlay). It is not
part of the PnL summary, so a breach at night is not held until morning.
- **A set limit becomes breached:** one message in `risk`, with the figure
  against the limit and the factor with the largest share of VaR.
- **It can no longer be judged** because the book is not measured: one
  message naming the first reason.
- **It is within again:** one message. galata-risk puts a limit back within
  only at 95% of it, so a figure hovering at the line does not alert again
  and again.
- **A limit that is not set** is never alerted, and removing one says
  nothing.
- **The first check, or after `limits.json` is lost,** keeps each state
  without a message, except a limit already breached, which is sent once.
- **No answer from `/v1/risk`** says nothing and keeps the states. galata-
  markets or galata-risk being down is the deployment's health, below.
- **An answer more than 15 minutes old** is still judged, and the message
  says how old it is.

| When | Message |
|---|---|
| breached | `VaR limit breached` / `$1,200 of $1,000 (120%)` / `largest: AAA 62%` |
| within again | `VaR limit within again` / `$900 of $1,000` |
| unmeasured | `VaR limit unmeasured` / `XYZ: no daily history` |

Gross reads `Gross limit`, and the concentration limit `Concentration
limit`, in percent: `62% of 50% (123%)`. The figures above are examples.

```sh
galata-watcher-poll --data var/data --limits   # exit 3: no limit changed state
```

## The host

On a Mac, the watcher also reports on the Mac itself, from the snapshot the
host collector writes every five minutes ([On a Mac](mac.md)).
- **Every three hours**, at 00:00, 03:00, 06:00 and so on in the digest's
  time zone, a status message: memory used and its pressure, swap, load
  against the cores and CPU busy, the Data volume's use, uptime, and how old
  the snapshot is. Through the night too; a slot missed by more than ten
  minutes is not sent late.
- **The Data volume over 90% full**, or **memory pressure at warn or
  critical**, is sent once, and its clearing once. Going from warn to
  critical is one more message.
- **A snapshot more than 15 minutes old**, or gone, is sent once as the host
  not being measured, and a fresh snapshot once. While it is old, its
  figures are not judged.
- **Across restarts:** what was said is kept, so a restart repeats nothing.

A deployment with no collector, such as the NAS, has never measured its
host and sends none of these.

## Health

If the minute checks fail three times in a row, the watcher sends **watcher
broken** with the last error, once. When a check succeeds again, it sends
**recovered**.
