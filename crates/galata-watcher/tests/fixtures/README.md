# Fixtures

Recorded 2026-11-19 from Hyperliquid mainnet's public info endpoint, with
read-only queries of public accounts. No key was used and no order was placed.
Account addresses are replaced: the watched account is
`0x00000000000000000000000000000000000000aa`, any other is `…bb`. Transaction
hashes are replaced by numbered placeholders (`0x…01`, `0x…02`, …), keeping
fills that shared a hash sharing one.

| File | What it holds |
|---|---|
| `historicalOrders_triggers.json` | Every status row of six triggered orders (`Stop Market`, `Stop Limit`, `Take Profit Market`, `Take Profit Limit`; position-attached and standalone), each `open` → `triggered` → `filled`, plus the rows of three ordinary limit orders. |
| `userFillsByTime_triggers.json` | The fills of those orders. A triggered order's fills carry its own `oid`, between 1 and 7 fills each. Also three ordinary fills. |
| `userFills_liquidation.json` | Six liquidation fills from three accounts (`dir` stays `Close Long`; a `liquidation` object marks them), all with `liquidatedUser` set to the watched account. The last row is **synthetic**: a copy of the first with `liquidatedUser` set to another account, `tid` 1, `dir` `Open Long`, standing for the liquidator's side of a fill. |
| `clearinghouseState.json` | Copied from galata-desk-core's fixtures: a perps state with positions and `liquidationPx`. |
| `candleSnapshot_BTC.json` | Copied from galata-desk-core's fixtures: BTC candles. |
| `portfolio.json` | Copied from galata-desk-core's fixtures: an account's PnL and value history for `day`, `week`, `month`, `allTime` and the `perp` versions. |
| `risk_strategies.json` | **Synthetic**, copied from galata-datawatch's galata-risk golden recording (`valuation_golden.json`, its `measured` book, at the commit that added strategies): a schema 3 measurement carrying the strategies section, as `/v1/risk` answers it. Its book has no strategy, so all of it is `unattributed`. |

## `stream/`: the account stream's envelopes

Made 2026-11-28 by putting recorded venue answers through galata-datawatch's
own adapters (branch `markets-prices`), so each line is an envelope as
galata-markets streams it. Hyperliquid's are this folder's recordings above,
for the account `acct`; Derive's are galata-datawatch's recorded
`derive_xyz/ledger` answers, for the subaccount `purse_s3`.

| File | What it holds |
|---|---|
| `hyperliquid_triggers.jsonl` | The order updates of `historicalOrders_triggers.json` (each order's `open`, `triggered` and `filled`), then the fills of `userFillsByTime_triggers.json`. |
| `hyperliquid_liquidation.jsonl` | The fills of `userFills_liquidation.json`, normalised with the account's fingerprint: six `liquidated: true`, the synthetic liquidator's `false`. |
| `hyperliquid_pnl_history.jsonl` | `portfolio.json`'s points, one per window and time. |
| `derive_stop.jsonl` | Derive's recorded order history and trades. **Altered before normalising**: the filled call order made a `stoploss` trigger order, its size its trade's; the call trade made its fill, the put trade the recorded put limit order's. |
| `derive_value_history.jsonl` | Derive's recorded hourly value history. |
