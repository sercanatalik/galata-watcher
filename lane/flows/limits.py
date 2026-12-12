"""Tell a change in the book's risk limits. Asked every quarter hour, day and night.

``galata-watcher-poll --limits`` asks galata-markets' ``/v1/risk`` and
decides, for each limit that is set, whether its state changed since it was
last seen: breached, unmeasured, or within again (alert-risk-limit-changes).
It is its own flow, not part of the PnL summary, because the summary is quiet
overnight and can be switched off, and a breach must not wait for morning.
Exit 3 means nothing to say, which includes no answer from ``/v1/risk``:
galata-markets or galata-risk being down is the services flow's to say, so
this flow does not feed the watcher's "broken" rule. Each alert goes out as
an ``account.risk_limit_*`` event, through the same rule as every alert.
"""

from __future__ import annotations

from cereyan import Cron, emit_event, flow, task

from . import _runner
from ._app import APP

SCHEDULE = Cron("*/15 * * * *", timezone="UTC")


@task(retries=0)
def judge() -> str:
    return _runner.run("galata-watcher-poll", ["--limits"])


@flow(name="watch-the-risk-limits", schedule=SCHEDULE, max_concurrent=1, on_overlap="skip", app=APP)
def watch_the_risk_limits() -> str:
    found = _runner.alerts(judge())
    for alert in found:
        emit_event(f"account.{alert['kind']}", alert)
    return "sent" if found else "nothing to say"
