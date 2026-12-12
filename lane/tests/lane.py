"""The lane end to end, offline, against stand-in binaries."""

from __future__ import annotations

import pytest

from flows import _runner
from flows.algos import send_the_algo_book_update
from flows.digest import send_the_digest
from flows.host import watch_the_host
from flows.limits import watch_the_risk_limits
from flows.markets import send_the_market_update
from flows.moves import send_move_alerts
from flows.options import send_the_options_digest
from flows.pnl import send_the_pnl_summary
from flows.services import watch_the_services
from flows.watch import watch_the_account

from conftest import alert_line


def a_scheduler_credential_never_reaches_a_job(tools, monkeypatch):
    monkeypatch.setenv("TELEGRAM_TOKEN", "should-not-travel")
    monkeypatch.setenv("CEREYAN_TOKEN", "also-not")
    tools.acts("galata-watcher-poll", (3, ""))
    watch_the_account()
    [call] = tools.calls("galata-watcher-poll")
    env = {k: v for k, v in call["env"].items() if k not in {"PWD", "SHLVL", "_", "OLDPWD"}}
    assert env == {"PATH": "/usr/bin:/bin", "NO_COLOR": "1"}


def the_poll_is_pointed_at_the_data_volume(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    watch_the_account()
    [call] = tools.calls("galata-watcher-poll")
    assert call["argv"] == ["--data", str(_runner.DATA)]


def two_alerts_become_two_events_and_two_messages(tools):
    tools.acts("galata-watcher-poll", (0, f"{alert_line('sl-1')}|{alert_line('tp-2', 'take_profit')}"))
    assert watch_the_account() == "2 alert(s)"
    sent = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert [c["argv"][c["argv"].index("--alert-id") + 1] for c in sent] == ["sl-1", "tp-2"]
    assert [c["stdin"] for c in sent] == ["text of sl-1", "text of tp-2"]
    assert all(c["argv"][:2] == ["--data", str(_runner.DATA)] for c in sent)


def an_alert_with_html_is_sent_as_html(tools):
    tools.acts("galata-watcher-poll", (0, alert_line("sl-1", html="<b>sl-1</b>")))
    assert watch_the_account() == "1 alert(s)"
    [call] = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert call["argv"][2:] == ["--alert-id", "sl-1", "--html"]
    assert call["stdin"] == "<b>sl-1</b>"


def an_alert_is_sent_to_the_topic_it_carries(tools):
    tools.acts("galata-watcher-poll", (0, f"{alert_line('liq-1', 'liquidation', topic='risk')}|"
                                          f"{alert_line('pnl-1', 'pnl_summary', html='<b>pnl</b>', topic='book')}"))
    assert watch_the_account() == "2 alert(s)"
    sent = [c["argv"][2:] for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert sent == [["--alert-id", "liq-1", "--topic", "risk"], ["--alert-id", "pnl-1", "--html", "--topic", "book"]]


def a_standing_alert_names_its_key_and_number(tools):
    tools.acts("galata-watcher-poll", (0, f"{alert_line('algo-1', 'algo_trade', html='<b>a1</b>', topic='algos', standing={'key': 'algo/a1', 'seq': 7})}|"
                                          f"{alert_line('sl-1', topic='risk')}"))
    assert watch_the_account() == "2 alert(s)"
    sent = [c["argv"][2:] for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert sent == [
        ["--alert-id", "algo-1", "--html", "--topic", "algos", "--standing", "algo/a1", "--standing-seq", "7"],
        ["--alert-id", "sl-1", "--topic", "risk"],
    ]


def an_alert_without_a_topic_is_sent_without_one(tools):
    tools.acts("galata-watcher-poll", (0, alert_line("sl-1")))
    watch_the_account()
    [call] = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert "--topic" not in call["argv"], "an older poll's alert: galata-notify sends it to General"


def a_quiet_minute_emits_nothing_and_succeeds(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    assert watch_the_account() == "0 alert(s)"
    assert not [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]


def a_successful_check_asks_notify_whether_to_say_recovered(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    watch_the_account()
    assert [c["argv"][2:] for c in tools.calls("galata-notify")] == [["--liveness", "ok", "--topic", "ops"]]


def a_broken_check_fails_the_run_and_asks_notify_to_say_broken(tools):
    tools.acts("galata-watcher-poll", (1, "venue: no connection"))
    with pytest.raises(_runner.Broken, match="exited 1"):
        watch_the_account()
    # Offline, cereyan does not apply `after_consecutive`; the server does
    # (see the rule spec test below, and the server test).
    assert [c["argv"][2:] for c in tools.calls("galata-notify")] == [["--liveness", "broken", "--topic", "ops"]]


def a_bad_configuration_is_a_bad_argument(tools):
    tools.acts("galata-watcher-poll", (2, ""))
    with pytest.raises(_runner.BadArgument):
        watch_the_account()


def an_unnamed_exit_code_is_broken(tools):
    tools.acts("galata-watcher-poll", (101, ""))
    with pytest.raises(_runner.Broken, match="exited 101"):
        watch_the_account()


def a_missing_binary_names_the_build(tools):
    (tools.bin / "galata-watcher-poll").unlink(missing_ok=True)
    with pytest.raises(_runner.Broken, match="no binary"):
        watch_the_account()


def the_digest_is_sent_through_the_alert_rule_when_due(tools):
    tools.acts("galata-watcher-poll", (0, alert_line("digest-2026-11-19", "digest", "Daily digest")))
    assert send_the_digest() == "sent"
    [call] = tools.calls("galata-watcher-poll")
    assert call["argv"] == ["--data", str(_runner.DATA), "--digest"]
    sent = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert [c["stdin"] for c in sent] == ["Daily digest"]


def a_digest_not_yet_due_sends_nothing(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    assert send_the_digest() == "not due"
    assert tools.calls("galata-notify") == []


def the_pnl_summary_is_sent_through_the_alert_rule_when_due(tools):
    tools.acts("galata-watcher-poll", (0, alert_line("pnl-2026-11-20T14:30", "pnl_summary", "PnL summary")))
    assert send_the_pnl_summary() == "sent"
    [call] = tools.calls("galata-watcher-poll")
    assert call["argv"] == ["--data", str(_runner.DATA), "--pnl"]
    sent = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert [c["argv"][c["argv"].index("--alert-id") + 1] for c in sent] == ["pnl-2026-11-20T14:30"]
    assert [c["stdin"] for c in sent] == ["PnL summary"]


def the_options_digest_is_sent_through_the_alert_rule_to_the_book_topic(tools):
    tools.acts(
        "galata-watcher-poll",
        (0, alert_line("options-2026-11-30T08:00", "options_digest", "Options risk · 08:00 UTC", topic="book")),
    )
    assert send_the_options_digest() == "sent"
    [call] = tools.calls("galata-watcher-poll")
    assert call["argv"] == ["--data", str(_runner.DATA), "--options"]
    sent = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert [c["argv"][c["argv"].index("--alert-id") + 1] for c in sent] == ["options-2026-11-30T08:00"]
    assert all(c["argv"][c["argv"].index("--topic") + 1] == "book" for c in sent)


def the_algo_book_update_is_sent_through_the_alert_rule_to_the_algos_topic_as_a_new_message(tools):
    tools.acts(
        "galata-watcher-poll",
        (0, alert_line("algo-book-2026-12-06T14:00", "algo_book", "Algo book, 14:00", topic="algos")),
    )
    assert send_the_algo_book_update() == "sent"
    [call] = tools.calls("galata-watcher-poll")
    assert call["argv"] == ["--data", str(_runner.DATA), "--algos"]
    sent = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert [c["argv"][c["argv"].index("--alert-id") + 1] for c in sent] == ["algo-book-2026-12-06T14:00"]
    assert all(c["argv"][c["argv"].index("--topic") + 1] == "algos" for c in sent)
    # A new message each hour: never an edit of a standing one.
    assert all("--standing" not in c["argv"] for c in sent)


def an_algo_book_update_not_due_sends_nothing(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    assert send_the_algo_book_update() == "not due"
    assert tools.calls("galata-notify") == []


def the_algo_book_update_is_asked_every_five_minutes():
    from cereyan import Cron
    from flows.algos import SCHEDULE

    assert SCHEDULE == Cron("*/5 * * * *", timezone="UTC")


def an_options_digest_not_due_sends_nothing(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    assert send_the_options_digest() == "not due"
    assert tools.calls("galata-notify") == []


def a_pnl_summary_not_due_sends_nothing(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    assert send_the_pnl_summary() == "not due"
    assert tools.calls("galata-notify") == []


def the_pnl_summary_runs_every_quarter_hour():
    from cereyan import Cron
    from flows.pnl import SCHEDULE

    assert SCHEDULE == Cron("*/15 * * * *", timezone="UTC")


def the_market_update_is_sent_through_the_alert_rule_when_due(tools):
    tools.acts("galata-watcher-poll", (0, alert_line("markets-2026-11-20T14:15", "market_update", "Markets")))
    assert send_the_market_update() == "sent"
    [call] = tools.calls("galata-watcher-poll")
    assert call["argv"] == ["--data", str(_runner.DATA), "--markets"]
    sent = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert [c["argv"][c["argv"].index("--alert-id") + 1] for c in sent] == ["markets-2026-11-20T14:15"]
    assert [c["stdin"] for c in sent] == ["Markets"]


def a_market_update_not_due_sends_nothing(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    assert send_the_market_update() == "not due"
    assert tools.calls("galata-notify") == []


def the_market_update_runs_every_ten_minutes():
    from cereyan import Cron
    from flows.markets import SCHEDULE

    assert SCHEDULE == Cron("*/10 * * * *", timezone="UTC")


def a_move_alert_is_sent_through_the_alert_rule(tools):
    tools.acts("galata-watcher-poll", (0, alert_line("moves-1795184220000", "price_move", "BTC up 3.0% to 61,800 (pinned 60,000)")))
    assert send_move_alerts() == "sent"
    [call] = tools.calls("galata-watcher-poll")
    assert call["argv"] == ["--data", str(_runner.DATA), "--moves"]
    sent = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert [c["argv"][c["argv"].index("--alert-id") + 1] for c in sent] == ["moves-1795184220000"]
    assert [c["stdin"] for c in sent] == ["BTC up 3.0% to 61,800 (pinned 60,000)"]


def no_move_sends_nothing(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    assert send_move_alerts() == "nothing moved"
    assert tools.calls("galata-notify") == []


def the_move_alerts_run_every_five_minutes_day_and_night():
    from cereyan import Cron
    from flows.moves import SCHEDULE

    assert SCHEDULE == Cron("*/5 * * * *", timezone="UTC")


def the_rules_carry_the_guards_the_design_names():
    from cereyan.rules import all_rules

    specs = {r.name: r.spec() for r in all_rules() if r.module.startswith("flows")}
    assert specs["send_alert"]["when"]["events"] == ["account.*"]
    assert specs["send_alert"]["once"] == "never"
    assert specs["watcher_broken"]["when"]["events"] == ["run.failed"]
    assert specs["watcher_broken"]["when"]["flows"] == ["watch-the-account"]
    assert specs["watcher_broken"]["after_consecutive"] == 3
    assert specs["watcher_ok"]["when"]["events"] == ["run.completed"]
    assert specs["watcher_ok"]["when"]["flows"] == ["watch-the-account"]


def a_health_finding_is_sent_through_the_alert_rule(tools):
    tools.acts("galata-watcher-poll", (0, alert_line("health-ledger:derive-xyz/held-1795790000000", "health_finding", "ledger:derive-xyz is held for a rate refusal")))
    assert watch_the_services() == "sent"
    [call] = tools.calls("galata-watcher-poll")
    assert call["argv"] == ["--data", str(_runner.DATA), "--services"]
    sent = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert [c["argv"][c["argv"].index("--alert-id") + 1] for c in sent] == ["health-ledger:derive-xyz/held-1795790000000"]


def a_quiet_minute_of_health_sends_nothing(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    assert watch_the_services() == "nothing to say"
    assert tools.calls("galata-notify") == []


def health_is_asked_every_minute_and_not_by_the_watchers_own_rule():
    from cereyan import Cron
    from cereyan.rules import all_rules
    from flows.services import SCHEDULE

    assert SCHEDULE == Cron("* * * * *", timezone="UTC")
    specs = {r.name: r.spec() for r in all_rules() if r.module.startswith("flows")}
    # An unreachable galata-markets is not a broken watcher.
    assert specs["watcher_broken"]["when"]["flows"] == ["watch-the-account"]


def a_host_alert_is_sent_through_the_alert_rule_to_ops(tools):
    tools.acts(
        "galata-watcher-poll",
        (0, alert_line("host-disk_high-1795790000000", "host_finding", "studio: Data volume 95% used", topic="ops")
         + "|" + alert_line("host-status-2026-11-30T09:00", "host_status", "studio · 09:00", topic="ops")),
    )
    assert watch_the_host() == "sent"
    [call] = tools.calls("galata-watcher-poll")
    assert call["argv"] == ["--data", str(_runner.DATA), "--host"]
    sent = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert [c["argv"][c["argv"].index("--alert-id") + 1] for c in sent] == [
        "host-disk_high-1795790000000",
        "host-status-2026-11-30T09:00",
    ]
    assert all(c["argv"][c["argv"].index("--topic") + 1] == "ops" for c in sent)


def a_quiet_host_check_sends_nothing(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    assert watch_the_host() == "nothing to say"
    assert tools.calls("galata-notify") == []


def the_host_is_asked_every_five_minutes_and_not_by_the_watchers_own_rule():
    from cereyan import Cron
    from cereyan.rules import all_rules
    from flows.host import SCHEDULE

    assert SCHEDULE == Cron("*/5 * * * *", timezone="UTC")
    specs = {r.name: r.spec() for r in all_rules() if r.module.startswith("flows")}
    # A host check failing is not a broken watcher.
    assert specs["watcher_broken"]["when"]["flows"] == ["watch-the-account"]


def a_failing_host_check_never_says_the_watcher_is_broken(tools):
    tools.acts("galata-watcher-poll", (1, "data: unreadable"))
    for _ in range(3):
        with pytest.raises(_runner.Broken, match="exited 1"):
            watch_the_host()
    assert [c for c in tools.calls("galata-notify") if "--liveness" in c["argv"]] == []


def every_run_that_can_execute_at_once_has_a_warm_engine_and_one_to_spare():
    # One engine serves every flow module (engine_scope = "project"), so warm
    # engines follow the runs executing at once: the processors, the runs
    # that hold none, and one spare for an engine being recycled
    # (lane/cereyan.toml). An isolated flow would start an engine per run
    # outside that budget.
    import importlib
    import pathlib
    import tomllib

    from cereyan.flows import Flow

    lane = pathlib.Path(__file__).resolve().parents[1]
    server = tomllib.loads((lane / "cereyan.toml").read_text())["server"]
    flows = [
        v
        for p in sorted((lane / "flows").glob("*.py"))
        if not p.name.startswith("_")
        for v in vars(importlib.import_module(f"flows.{p.stem}")).values()
        if isinstance(v, Flow)
    ]
    assert len(flows) >= 10, sorted(f.name for f in flows)
    assert server.get("engine_scope") == "project", "engines serve one module each; warm_engines would need one per module"
    assert [f.name for f in flows if f.options.get("isolated")] == []
    unheld = [f.name for f in flows if f.holds_processor is False]
    needed = server["max_engines"] + len(unheld) + 1
    assert server["warm_engines"] >= needed, f"{server['warm_engines']} warm engines; {server['max_engines']} processors, {unheld} and a spare need {needed}"
    # Every run spawns a binary that works on the container's CPUs, so more
    # processors than CPUs would only share them. cereyan 3.5 applies
    # max_engines as given, even above the CPU count, so the lane holds the
    # ceiling itself. The container has `container`'s default of 4 CPUs:
    # scripts/run-container.sh passes no --cpus.
    assert server["max_engines"] <= 4, "more processors than the container's 4 CPUs"


def the_stream_holds_no_processor_while_it_waits():
    from flows.stream import watch_the_stream

    assert getattr(watch_the_stream, "holds_processor", None) is False


def a_risk_limit_breach_is_sent_through_the_alert_rule(tools):
    tools.acts("galata-watcher-poll", (0, alert_line("risk-limit-var_99-breached-1797000000000000", "risk_limit_breached", "VaR limit breached")))
    assert watch_the_risk_limits() == "sent"
    [call] = tools.calls("galata-watcher-poll")
    assert call["argv"] == ["--data", str(_runner.DATA), "--limits"]
    sent = [c for c in tools.calls("galata-notify") if "--alert-id" in c["argv"]]
    assert [c["argv"][c["argv"].index("--alert-id") + 1] for c in sent] == ["risk-limit-var_99-breached-1797000000000000"]


def a_quiet_quarter_of_risk_limits_sends_nothing(tools):
    tools.acts("galata-watcher-poll", (3, ""))
    assert watch_the_risk_limits() == "nothing to say"
    assert tools.calls("galata-notify") == []


def the_risk_limits_are_asked_every_quarter_hour_day_and_night_and_not_by_the_watchers_own_rule():
    from cereyan import Cron
    from cereyan.rules import all_rules
    from flows.limits import SCHEDULE

    assert SCHEDULE == Cron("*/15 * * * *", timezone="UTC")
    specs = {r.name: r.spec() for r in all_rules() if r.module.startswith("flows")}
    assert specs["watcher_broken"]["when"]["flows"] == ["watch-the-account"]

