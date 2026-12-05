# Voice

`galata-voice` turns each message the watcher sends to Telegram into a short
spoken clip, for the Squawk section of galata-controlroom. It is optional: a
watcher with no `voice.json` in its data folder never looks for it, and
Telegram is sent first and the same whatever happens to voice.

```text
lane rule ──> galata-notify ──> Telegram
          └─> galata-voice-offer ──> galata-voice ──> clips, feed ──> galata-controlroom
                                        ├─> voice model server   (loopback)
                                        └─> language model server (loopback, optional)
```

Nothing leaves the Mac: both models are loaded from local folders and their
servers listen on loopback.

## How each message is spoken

| Message | Spoken as | Worded by |
|---|---|---|
| stop-loss, take-profit, trigger, fill, liquidation, near liquidation, level, price move, algo trade, algo switch | one sentence from the alert's fields: market by name, side, size, price, account | stored phrases, always |
| a late alert | the same, opening with how late | stored phrases |
| service and host findings and recoveries, watcher broken and recovered | the message as written | as written |
| hourly host status | one fixed line | stored phrases |
| market update | the movers of at least 1% over 24 hours, biggest first, three or five of them; the leader with its price | the language model, or stored phrases |
| PnL summary | the day's total, the book that drives it, the book against it, the position moving most, gross and VaR, warnings | the language model, or stored phrases |
| daily digest | positions and accounts, best and worst, positions without a stop-loss, the nearest liquidation, alert counts | the language model, or stored phrases |
| options digest, and any message the rules cannot read | "… arrived and could not be read out", once | stored phrases |

A PnL summary always opens with the rules' own sentence naming the period
("P and L over twenty-four hours"), whichever way the rest is worded. The
model is told the day is over: it says a book is down or up by its figure,
total first, and a continuing tense ("is falling") is refused. A book the
summary notes as a value change is said to be one when it is named, and a
risk note names the market it is about ("no daily history for Solana").

Five alerts keep part of what happened only in their one line of text, and
that part is read from the line: a price move's direction, size and the
day's low or high ("Bitcoin is down 1.1 percent to 60,350, daily low 60,210"),
the side of a level, how far a position is
from liquidation, the share of an account a liquidation took ("Liquidation on
example: 10 percent of the account was taken"; the instruments are not read
out), and which algo was switched, on or off, and by whom. The
line is used only when it is exactly the layout the watcher writes and agrees
with the alert's market and price; otherwise the alert is said from its fields
alone. No other alert's text is read.

**The rules choose every fact and figure; the language model only words
them.** A summary is parsed line by line. The rules pick what is said and
round each figure, then either fill stored phrases or ask the language model
for sentences around those same figures. The model's answer is checked: every
figure appears once and beside its own name, no other number or name appears,
and the direction word agrees with the figure. A script that fails a check, a
model that is late or one that is not running all fall back to the stored
phrases with the same figures; the entry records which.

**A summary is spoken only when it says something new.** A market update is
spoken when the movers or their order change, or one moves a further 1%; a
PnL summary when anything it would say changes: its rounded total, its
leading book, the position moving most, the risk line or a warning. The
daily digest is always spoken, and so is the first of each kind after a
start. One that repeats the last is listed in the feed, unspoken.

**A layout the rules do not know is never guessed at.** The message is
listed with the fixed line, and counted in `/health` as `unrecognised`.
`galata-voice check FILE-OR-DIRECTORY...` runs the rules over stored messages
(the watcher's `alerts.jsonl`) and names each line they cannot read, digits
masked; `crates/galata-voice/fixtures/` holds one message of every kind and
layout, and the tests fail when one stops being read.

## Rounding

| Amount | Said |
|---|---|
| 950 and over | whole thousands: 3,420 is "3k", 1,500 is "2k", 123,456 is "123k" |
| 50 to 949 | the nearest hundred dollars: 370 is "400 dollars", 949 is "900 dollars" |
| under 50 | not said as a figure |
| a percentage | one decimal, dropped when zero: 9.18 is "9.2 percent", 8.04 is "8 percent" |
| a price | as written |

The sign is never said: the direction is a word ("up", "lower by"). In the
clip, "3k" is pronounced "3 K"; the script in the feed keeps "3k".

## Names and phrases

The built-in words are in `crates/galata-voice/words/`:

- `names.json`: `markets` (`"BTC": "Bitcoin"`) and `books` (`"Main": "the
  main book"`). A market with no entry is said as its ticker, an account by
  its alias.
- `phrases.json`: each key holds the alternatives one is drawn from, with
  `{slots}` the rules fill, `{Capitalised}` for a sentence's first word and
  `[optional groups]`.
- `model.json`: the language model's instructions, word limit and the word
  lists its answers are checked against.

A deployment adds its own in a folder given as `--words` (on a Mac,
`var/voice/words/`): its `names.json` and `phrases.json` are laid over the
built-in ones key by key; its `model.json` replaces the built-in one whole.
The files are read on every message, so an edit is heard on the next one. A
file that does not parse is ignored and the built-in words are used.

Real account, book and strategy names belong in that folder, which is not in
the repository.
