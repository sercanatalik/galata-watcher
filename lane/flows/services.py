"""Tell the deployment's health. Asked every minute, day and night.

``galata-watcher-poll --services`` asks galata-markets' ``/v1/health`` and
decides what is new, what has recovered and whether health could not be read
three times in a row (add-service-health-monitoring). Exit 3 means nothing
to say, which includes an unanswered ask short of three: an unreachable
galata-markets is the deployment's news, not a broken watcher, so this flow
does not feed the watcher's own "broken" rule. Each alert goes out as an
``account.health_*`` event, through the same rule as every alert.
"""

from __future__ import annotations

from cereyan import Cron, emit_event, flow, task

from . import _runner
from ._app import APP

SCHEDULE = Cron("* * * * *", timezone="UTC")


@task(retries=0)
def judge() -> str:
    return _runner.run("galata-watcher-poll", ["--services"])


@flow(name="watch-the-services", schedule=SCHEDULE, max_concurrent=1, on_overlap="skip", app=APP)
def watch_the_services() -> str:
    found = _runner.alerts(judge())
    for alert in found:
        emit_event(f"account.{alert['kind']}", alert)
    return "sent" if found else "nothing to say"
