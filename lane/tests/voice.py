"""The voice offer beside each Telegram message: it never costs one.

Each message the lane sends to Telegram is offered to the voice service
afterwards, by ``galata-voice-offer``. Whatever that tool does (takes the
message, fails, hangs, is not there), ``galata-notify`` is called exactly as
it is without it.
"""

from __future__ import annotations

import json
import stat

import pytest

from flows import _runner
from flows.services import watch_the_services
from flows.watch import watch_the_account

from conftest import alert_line

VOICE = "galata-voice-offer"


def notify_calls(tools) -> list[tuple[list[str], str]]:
    return [(c["argv"], c["stdin"]) for c in tools.calls("galata-notify")]


def _two_alerts(tools) -> str:
    tools.acts("galata-watcher-poll", (0, f"{alert_line('sl-1', topic='risk')}|{alert_line('pnl-1', 'pnl_summary', html='<b>pnl</b>', topic='book')}"))
    return watch_the_account()


@pytest.fixture
def without_voice(tools) -> list[tuple[list[str], str]]:
    """What galata-notify is asked when there is no voice tool at all."""
    assert _two_alerts(tools) == "2 alert(s)"
    asked = notify_calls(tools)
    for call in tools.bin.glob("*.call.*"):
        call.unlink()
    return asked


def a_message_is_offered_after_it_is_sent_with_voice_up(tools, without_voice):
    tools.acts(VOICE, (0, ""))
    assert _two_alerts(tools) == "2 alert(s)"
    assert notify_calls(tools) == without_voice, "the Telegram calls are unchanged"
    offered = tools.calls(VOICE)
    assert [c["argv"] for c in offered if "--alert" in c["argv"]] == [["--data", str(_runner.DATA), "--alert"]] * 2
    alerts = [json.loads(c["stdin"]) for c in offered if "--alert" in c["argv"]]
    assert [(a["id"], a["kind"], a["topic"]) for a in alerts] == [("sl-1", "stop_loss", "risk"), ("pnl-1", "pnl_summary", "book")]
    assert alerts[0]["text"] == "text of sl-1", "the alert as it was printed, whole"
    assert offered[0]["env"].get("PATH") == "/usr/bin:/bin" and "CEREYAN_HOME" not in offered[0]["env"], "a built environment"


def a_voice_service_that_is_down_leaves_telegram_as_usual(tools, without_voice):
    tools.acts(VOICE, (1, ""))
    assert _two_alerts(tools) == "2 alert(s)", "the run succeeds"
    assert notify_calls(tools) == without_voice
    assert len([c for c in tools.calls(VOICE) if "--alert" in c["argv"]]) == 2, "each was still offered"


def a_misconfigured_voice_offer_leaves_telegram_as_usual(tools, without_voice):
    tools.acts(VOICE, (2, ""))
    assert _two_alerts(tools) == "2 alert(s)"
    assert notify_calls(tools) == without_voice


def a_slow_voice_offer_is_abandoned_and_telegram_is_unaffected(tools, without_voice, monkeypatch):
    monkeypatch.setattr(_runner, "OFFER_SECONDS", 0.3)
    slow = tools.bin / VOICE
    slow.write_text("#!/bin/sh\nexec sleep 30\n")
    slow.chmod(slow.stat().st_mode | stat.S_IXUSR)
    assert _two_alerts(tools) == "2 alert(s)"
    assert notify_calls(tools) == without_voice
    assert "did not finish" in _runner.offer(["--alert"], stdin="{}")


def no_voice_tool_raises_nothing(tools):
    assert not (tools.bin / VOICE).exists()
    assert "no binary" in _runner.offer(["--alert"], stdin="{}")


def a_message_telegram_did_not_take_is_still_offered(tools):
    tools.acts("galata-notify", (1, ""))
    tools.acts(VOICE, (0, ""))
    tools.acts("galata-watcher-poll", (0, alert_line("sl-1", topic="risk")))
    watch_the_account()
    assert [c["argv"][2:4] for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]] == [["--alert-id", "sl-1"]]
    assert [json.loads(c["stdin"])["id"] for c in tools.calls(VOICE) if "--alert" in c["argv"]] == ["sl-1"]


def a_health_message_reaches_the_voice_service_under_ops(tools):
    tools.acts(VOICE, (0, ""))
    tools.acts("galata-watcher-poll", (0, alert_line("health-1", "health_finding", "ledger:example is held for a rate refusal", topic="ops")))
    assert watch_the_services() == "sent"
    [offered] = [json.loads(c["stdin"]) for c in tools.calls(VOICE) if "--alert" in c["argv"]]
    assert (offered["id"], offered["kind"], offered["topic"]) == ("health-1", "health_finding", "ops")
    assert offered["text"] == "ledger:example is held for a rate refusal"


def the_watchers_own_liveness_is_offered_too(tools):
    tools.acts(VOICE, (0, ""))
    tools.acts("galata-watcher-poll", (3, ""))
    watch_the_account()
    assert [c["argv"][2:] for c in tools.calls(VOICE)] == [["--liveness", "ok"]]
    assert [c["argv"][2:] for c in tools.calls("galata-notify")] == [["--liveness", "ok", "--topic", "ops"]]
    tools.acts("galata-watcher-poll", (1, "venue: no connection"))
    with pytest.raises(_runner.Broken):
        watch_the_account()
    assert [c["argv"][2:] for c in tools.calls(VOICE)][-1] == ["--liveness", "broken"]
