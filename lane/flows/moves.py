"""Send move alerts. Asked every five minutes, day and night.

Whether a watched market moved ``move_pct`` from its pinned price, and the
re-pinning after each alert, are decided by ``galata-watcher-poll --moves``.
Exit 3 means nothing moved. The alert goes out as an ``account.price_move``
event, through the same rule as every alert.
"""

from __future__ import annotations

from cereyan import Cron, emit_event, flow, task

from . import _runner
from ._app import APP

SCHEDULE = Cron("*/5 * * * *", timezone="UTC")


@task(retries=0)
def judge() -> str:
    return _runner.run("galata-watcher-poll", ["--moves"])


@flow(name="send-move-alerts", schedule=SCHEDULE, max_concurrent=1, on_overlap="skip", app=APP)
def send_move_alerts() -> str:
    found = _runner.alerts(judge())
    for alert in found:
        emit_event(f"account.{alert['kind']}", alert)
    return "sent" if found else "nothing moved"
