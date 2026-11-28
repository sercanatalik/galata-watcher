# Development

```sh
cargo test --workspace
uv sync --project lane && (cd lane && uv run pytest)
scripts/check-python-flows.sh
```

The library's tests run against recorded events and a local stand-in for
galata-markets (`crates/galata-watcher/tests/support`). The recorded events
are venue answers recorded from Hyperliquid mainnet's public endpoint and
from Derive, with account addresses and transaction hashes replaced, put
through galata-datawatch's own adapters into the envelopes galata-markets
streams (see `crates/galata-watcher/tests/fixtures/`). A guard test reads
every crate, the lane and the image for a venue's address or query.

A test PUTs the README's example configuration verbatim, so that example
always matches what the API accepts.

## This site

The docs are an [mdBook](https://rust-lang.github.io/mdBook/) in `docs/`.
Preview with `mdbook serve docs`. Pushing to `main` publishes them through
GitHub Actions.
