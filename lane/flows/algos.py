"""Send the algo book update. Asked every five minutes, day and night.

Whether an update is due (an hour of the digest's zone began less than ten
minutes ago, and none has gone for it) is decided by
``galata-watcher-poll --algos`` (add-algo-book-update). Exit 3 means not due,
switched off, no algos topic configured, or an hour with nothing to state.
Asking every five minutes gives a second ask inside the hour's grace when
the algo registry could not be read at the first. Each update goes out as an
``account.algo_book`` event, through the same rule as every alert, to the
algos topic, as a new message.
"""

from __future__ import annotations

from cereyan import Cron, emit_event, flow, task

from . import _runner
from ._app import APP

SCHEDULE = Cron("*/5 * * * *", timezone="UTC")


@task(retries=0)
def update() -> str:
    return _runner.run("galata-watcher-poll", ["--algos"])


@flow(name="send-the-algo-book-update", schedule=SCHEDULE, max_concurrent=1, on_overlap="skip", app=APP)
def send_the_algo_book_update() -> str:
    found = _runner.alerts(update())
    for alert in found:
        emit_event(f"account.{alert['kind']}", alert)
    return "sent" if found else "not due"
