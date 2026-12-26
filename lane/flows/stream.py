"""Alert from galata-markets' account stream, as it arrives.

``galata-watcher-stream`` holds the account stream open for as long as it
runs, and prints each take-profit, stop-loss, liquidation and
near-liquidation alert as its event arrives (move-watcher-onto-markets,
design D1). This flow emits each one as ``account.<kind>`` the moment it is
printed, through the same rule as every alert, and acknowledges the
binary's marks so it saves its place only once the lane holds what came
before. ``wait=True`` is what makes that so: the emit returns once the server
has stored the alert, and raises when it cannot say so. The run then fails
with the mark unacknowledged, and the next one is given the alert again.

**One run lasts as long as the stream.** The schedule is a restart: due
every minute, skipped while a run is still going, so a binary that stops is
started again within a minute and resumes after the last event it handled.
Exit 3, no ``markets_url`` yet, completes quietly. It holds no processor
(cereyan 3.4): it waits on the stream, and would otherwise keep one of the
container's four for good.
"""

from __future__ import annotations

from cereyan import Cron, emit_event, flow

from . import _runner
from ._app import APP

SCHEDULE = Cron("* * * * *", timezone="UTC")


@flow(
    name="watch-the-stream",
    schedule=SCHEDULE,
    max_concurrent=1,
    on_overlap="skip",
    holds_processor=False,
    app=APP,
)
def watch_the_stream() -> str:
    sent = 0

    def alert(a: dict) -> None:
        nonlocal sent
        emit_event(f"account.{a['kind']}", a, wait=True)
        sent += 1

    said = _runner.follow("galata-watcher-stream", [], alert)
    return f"{sent} alert(s); {said}" if said else f"{sent} alert(s)"
