"""Send the options risk digest. Asked every five minutes, day and night.

Whether a digest is due (00:00, 08:00 or 16:00 UTC began less than fifteen
minutes ago, and none has gone for it) is decided by
``galata-watcher-poll --options`` (add-options-risk-digest). Exit 3 means not
due, or switched off. Each digest goes out as an ``account.options_digest``
event, through the same rule as every alert, to the book topic.
"""

from __future__ import annotations

from cereyan import Cron, emit_event, flow, task

from . import _runner
from ._app import APP

SCHEDULE = Cron("*/5 * * * *", timezone="UTC")


@task(retries=0)
def digest() -> str:
    return _runner.run("galata-watcher-poll", ["--options"])


@flow(name="send-the-options-digest", schedule=SCHEDULE, max_concurrent=1, on_overlap="skip", app=APP)
def send_the_options_digest() -> str:
    found = _runner.alerts(digest())
    for alert in found:
        emit_event(f"account.{alert['kind']}", alert)
    return "sent" if found else "not due"
