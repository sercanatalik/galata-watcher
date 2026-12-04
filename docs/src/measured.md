# Measured

What the deployment was measured doing, with the date and the code it ran.

## The account stream, end to end (2026-11-28)

`move-watcher-onto-markets`, task 8.2. The watcher at `f13fd5a`, galata-markets
and the ledgers at galata-datawatch `01c56c2`, on the Mac. The owner placed
the orders; the watcher placed nothing. Each delay is from the venue's time for
the change (`at_ms`) to when the watcher handled it (`seen_ms`), both as
`stream.json` keeps them for the order.

| Venue, account | What happened | Venue's time (UTC) | Handled (UTC) | Delay |
|---|---|---|---|---|
| Hyperliquid `example` | an ordinary limit order placed (`open`) | 09:45:30.920 | 09:45:32.381 | 1.46 s |
| Hyperliquid `example` | the same order cancelled, nothing filled | 09:46:33.915 | 09:46:35.178 | 1.26 s |
| Derive `example_derive_s1` | an order filled at once (its update stated final) | 09:48:06.782 | 09:48:07.224 | 0.44 s |
| Derive `example_derive_s1` | that order's fill | 09:48:06.782 | 09:48:07.226 | 0.44 s |

- **Every update reached the watcher within 1.5 s**, against the ten seconds
  `account-alerts` allows.
- **No alert was sent, as none was due**: each order was ordinary, and an
  ordinary order's fill is not alerted.
- **Not exercised here**: a Derive cancel (the order filled at once, and the
  position was kept), and an alert end to end, which needs a take-profit or
  stop-loss to fill. The alert rules themselves are tested against recorded
  events (`crates/galata-watcher/tests/stream.rs`).
