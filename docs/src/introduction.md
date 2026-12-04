# galata-watcher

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
- a service of the deployment, or the host it runs on, needs attention.

It also sends a daily digest, a market update every ten minutes and, every
quarter of an hour through the day, a PnL summary. See
[Alerts and summaries](alerts.md) for what each looks like.

It reads everything from galata-markets
([galata-datawatch](https://github.com/sercanatalik/galata-datawatch)): the
accounts' live stream for alerts, and their history and state, and market
prices, for the summaries. It keys an account by venue and alias, names it
in messages by its venue label where it has one, asks no venue anything, holds no trading key and no account's address, and never
places, amends or cancels an order.

## Status

0.x. It runs today on a Mac under Apple `container`. A Docker Compose
deployment for an always-on NAS is written but not yet verified.

## Part of Galata

Galata is a Rust framework for algorithmic trading. The watcher reads
everything from galata-markets, in
[galata-datawatch](https://github.com/sercanatalik/galata-datawatch), and
[galata-desk](https://sercanatalik.github.io/galata-desk/), the desktop app,
connects to this watcher's [API](api.md): it chooses the accounts watched,
draws the call levels on its charts and edits the levels, stop alerts and
near-liquidation distance. Anything that can make an HTTP request can do the
same. Every Galata repository is listed in
[galata-datawatch's README](https://github.com/sercanatalik/galata-datawatch#the-repositories).

The source is on [GitHub](https://github.com/sercanatalik/galata-watcher),
under the MIT licence.
