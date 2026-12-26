"""The stream flow, offline, against a stand-in ``galata-watcher-stream``.

The stand-in prints alerts and marks as the binary does, reads each
acknowledgement from its standard input, and records how many alerts
galata-notify had been asked to send when it arrived.
"""

from __future__ import annotations

import json

import pytest

from flows import _runner
from flows.stream import watch_the_stream

from conftest import alert_line

STREAM = """#!/bin/sh
here=$(dirname "$0")
env > "$here/stream.env"
printf '%s\\n' "$*" > "$here/stream.argv"
sent() {{ ls "$here" | grep -c "^galata-notify\\.call\\..*\\.argv$"; }}
echo "following 1 account(s) after 0: hyperliquid/acct" >&2
printf '%s\\n' '{first}'
printf '%s\\n' '{{"mark": 1}}'
read ack; echo "$ack $(sent)" >> "$here/stream.acks"
printf '%s\\n' '{second}'
printf '%s\\n' 'not json from a log'
printf '%s\\n' '{{"mark": 2}}'
read ack; echo "$ack $(sent)" >> "$here/stream.acks"
echo "{last}" >&2
exit {code}
"""


def stand_in(tools, code: int, last: str = "stopped") -> None:
    script = tools.bin / "galata-watcher-stream"
    first = json.dumps({"alert": json.loads(alert_line("sl-hyperliquid-acct-7", html="<b>sl</b>"))})
    second = json.dumps({"alert": json.loads(alert_line("liq-derive-xyz-purse_s3-1", "liquidation"))})
    script.write_text(STREAM.format(first=first, second=second, code=code, last=last))
    script.chmod(0o755)


def acks(tools) -> list[tuple[int, int]]:
    return [tuple(int(x) for x in line.split()) for line in (tools.bin / "stream.acks").read_text().splitlines()]


def every_alert_is_sent_as_it_is_printed_and_each_mark_acknowledged_after_it(tools):
    stand_in(tools, 0)
    assert watch_the_stream() == "2 alert(s); stopped"
    sent = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert [c["argv"][c["argv"].index("--alert-id") + 1] for c in sent] == ["sl-hyperliquid-acct-7", "liq-derive-xyz-purse_s3-1"]
    assert sent[0]["stdin"] == "<b>sl</b>"
    # Mark 1 came back once the first alert had been sent; mark 2 after both.
    assert acks(tools) == [(1, 1), (2, 2)]


def an_alert_the_server_may_not_hold_is_not_acknowledged(tools, monkeypatch):
    from cereyan import CereyanError
    from flows import stream

    emit = stream.emit_event

    def second_is_not_confirmed(name, payload, *, wait=False):
        assert wait, "an emit that does not wait returns before the alert is stored"
        if name == "account.liquidation":
            raise CereyanError("could not confirm")
        emit(name, payload, wait=wait)

    monkeypatch.setattr(stream, "emit_event", second_is_not_confirmed)
    stand_in(tools, 0)
    with pytest.raises(CereyanError):
        watch_the_stream()
    # The first alert's mark came back; the second's read an end of input.
    assert [line.strip() for line in (tools.bin / "stream.acks").read_text().splitlines()] == ["1 1", "1"]


def the_stream_is_pointed_at_the_data_volume_with_a_built_environment(tools, monkeypatch):
    monkeypatch.setenv("TELEGRAM_TOKEN", "should-not-travel")
    stand_in(tools, 0)
    watch_the_stream()
    assert (tools.bin / "stream.argv").read_text().split() == ["--data", str(_runner.DATA)]
    env = dict(l.split("=", 1) for l in (tools.bin / "stream.env").read_text().splitlines() if "=" in l)
    env = {k: v for k, v in env.items() if k not in {"PWD", "SHLVL", "_", "OLDPWD"}}
    assert env == {"PATH": "/usr/bin:/bin", "NO_COLOR": "1"}


def no_markets_url_completes_quietly(tools):
    stand_in(tools, 3, "the configuration has no markets_url")
    assert watch_the_stream().endswith("the configuration has no markets_url")


def a_broken_stream_fails_the_run_with_its_log(tools):
    stand_in(tools, 1, "data: disk full")
    with pytest.raises(_runner.Broken, match="(?s)exited 1.*not json from a log.*data: disk full"):
        watch_the_stream()


def a_bad_configuration_is_a_bad_argument(tools):
    stand_in(tools, 2, "configuration: address refused")
    with pytest.raises(_runner.BadArgument):
        watch_the_stream()


def the_stream_is_started_every_minute_and_never_twice():
    from cereyan import Cron
    from flows.stream import SCHEDULE

    assert SCHEDULE == Cron("* * * * *", timezone="UTC")
