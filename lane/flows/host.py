"""Tell the Mac the deployment runs on. Asked every five minutes, day and night.

``galata-watcher-poll --host`` reads the snapshot the host collector writes to
the data volume (the lane, in its container, cannot measure the host), and
decides what is new: a threshold crossed or cleared, a snapshot gone stale or
fresh again, and, every three hours of the local day, the host status
(add-host-status-report). Exit 3 means nothing to say, which includes a host
never measured. A host check is not the watcher's own health, so this flow
does not feed the watcher's "broken" rule. Each alert goes out as an
``account.host_*`` event, through the same rule as every alert.
"""

from __future__ import annotations

from cereyan import Cron, emit_event, flow, task

from . import _runner
from ._app import APP

SCHEDULE = Cron("*/5 * * * *", timezone="UTC")


@task(retries=0)
def measure() -> str:
    return _runner.run("galata-watcher-poll", ["--host"])


@flow(name="watch-the-host", schedule=SCHEDULE, max_concurrent=1, on_overlap="skip", app=APP)
def watch_the_host() -> str:
    found = _runner.alerts(measure())
    for alert in found:
        emit_event(f"account.{alert['kind']}", alert)
    return "sent" if found else "nothing to say"
