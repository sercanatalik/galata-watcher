"""How the lane runs one of the watcher's binaries: as a subprocess, and nothing else.

**The only module that imports ``subprocess``**, which
``scripts/check-python-flows.sh`` asserts. The leading underscore keeps it
out of ``cereyan serve``'s flow discovery.

**A job's environment is built, never inherited.** It gets exactly
:func:`job_env`, so a token or password in cereyan's own environment cannot
reach a tool. The tools need none: ``galata-notify`` reads its token from a
file of its own.

**The exit code is the tools' interface**, read by table:

    tool                   0          1                2            3
    galata-watcher-poll    alerts     Broken           BadArgument  nothing new
    galata-watcher-stream  done       Broken           BadArgument  nothing to follow
    galata-notify          sent       NotDelivered     BadArgument  —
    galata-voice-offer     offered    NotOffered       BadArgument  —
    anything else          Broken

``3`` from the poll is success with nothing to say, not a failure: a quiet
minute is the normal case.
"""

from __future__ import annotations

import json
import subprocess
import tomllib
from pathlib import Path

# lane/flows/_runner.py -> lane/flows -> lane.
LANE = Path(__file__).resolve().parents[1]
SETTINGS = LANE / "lane.toml"


def _paths() -> tuple[Path, Path]:
    with SETTINGS.open("rb") as f:
        paths = tomllib.load(f)["paths"]
    return (LANE / paths["bin"]).resolve(), (LANE / paths["data"]).resolve()


# Resolved at import; the lane is restarted to pick up a changed lane.toml.
BIN, DATA = _paths()

PATH = "/usr/bin:/bin"
NO_COLOR = "1"
NOTHING = 3


class Refused(RuntimeError):
    """A tool did not do its work. Carries the tool's own output."""


class Broken(Refused):
    """Exit 1 from the poll, or a code the table does not name."""


class BadArgument(Refused):
    """Exit 2. The invocation or the configuration is wrong; repeating it will not help."""


class NotDelivered(Refused):
    """Exit 1 from galata-notify: Telegram did not take the message after retries."""


class NotOffered(Refused):
    """Exit 1 from galata-voice-offer: the voice service did not take the message."""


TABLES = {
    "galata-watcher-poll": {1: Broken, 2: BadArgument},
    "galata-watcher-stream": {1: Broken, 2: BadArgument},
    "galata-notify": {1: NotDelivered, 2: BadArgument},
    "galata-voice-offer": {1: NotOffered, 2: BadArgument},
}

# How long the lane waits on an offer to the voice service before it stops
# the tool. The tool gives up on the service sooner, at its own limit.
OFFER_SECONDS = 5


# Tools whose exit 3 is success with nothing to say.
QUIET = {"galata-watcher-poll", "galata-watcher-stream"}

# How many of a followed tool's log lines a failure carries.
KEPT = 40


def job_env() -> dict[str, str]:
    """Exactly what a job receives. Nothing is inherited."""
    return {"PATH": PATH, "NO_COLOR": NO_COLOR}


def binary(name: str) -> Path:
    path = BIN / name
    if not path.exists():
        raise Broken(f"no binary at {path}: build the image, or point lane.toml's bin at target/release")
    return path


def run(tool: str, args: list[str], stdin: str | None = None) -> str:
    """Run one tool to completion and return what it printed on stdout.

    Raises a :class:`Refused` chosen by the tool's table, carrying stdout and
    stderr.
    """
    table = TABLES[tool]
    finished = subprocess.run(
        [str(binary(tool)), "--data", str(DATA), *args],
        cwd=str(LANE),
        env=job_env(),
        input=stdin,
        capture_output=True,
        text=True,
    )
    code = finished.returncode
    if code == 0 or (code == NOTHING and tool in QUIET):
        return finished.stdout or ""
    said = ((finished.stdout or "") + (finished.stderr or "")).strip()
    raise table.get(code, Broken)(f"{tool} exited {code}\n{said}")


def offer(args: list[str], stdin: str | None = None) -> str | None:
    """Offer the message just sent to Telegram to the voice service too.

    **Voice never costs a Telegram message.** This is called after
    ``galata-notify`` has returned, it is stopped after ``OFFER_SECONDS``,
    and it raises nothing: an absent binary, a voice service that is down or
    slow, a refusal. The tool records each failed offer itself, in the data
    volume's ``voice/offers.jsonl``. Returns what went wrong, or ``None``.
    """
    tool = "galata-voice-offer"
    try:
        finished = subprocess.run(
            [str(binary(tool)), "--data", str(DATA), *args],
            cwd=str(LANE),
            env=job_env(),
            input=stdin,
            capture_output=True,
            text=True,
            timeout=OFFER_SECONDS,
        )
    except subprocess.TimeoutExpired:
        return f"{tool} did not finish in {OFFER_SECONDS}s"
    except (Refused, OSError) as e:
        return str(e)
    if finished.returncode == 0:
        return None
    return f"{tool} exited {finished.returncode}: {(finished.stderr or '').strip()}"


def alerts(printed: str) -> list[dict]:
    """The alerts the poll printed, one JSON object per line."""
    return [json.loads(line) for line in printed.splitlines() if line.strip()]


def follow(tool: str, args: list[str], on_alert) -> str:
    """Run a tool that runs until it is done, handing each alert it prints to
    ``on_alert`` as it is printed (``galata-watcher-stream``, design D1).

    The tool prints JSON lines: ``{"alert": {...}}``, and ``{"mark": n}``
    once every alert before it is printed. **A mark is written back on the
    tool's standard input only after ``on_alert`` has returned for every alert
    before it**, so the tool saves its place only once the lane holds each
    alert. Anything else it prints is its log, kept for a failure's message.

    Its standard error is read with its output, so neither pipe fills while
    the other is read. Returns the log's last line when the tool ends well;
    raises a :class:`Refused` from the tool's table when it does not.
    """
    table = TABLES[tool]
    process = subprocess.Popen(
        [str(binary(tool)), "--data", str(DATA), *args],
        cwd=str(LANE),
        env=job_env(),
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        bufsize=1,
    )
    said: list[str] = []
    try:
        for line in process.stdout:
            message = None
            if line.startswith("{"):
                try:
                    message = json.loads(line)
                except json.JSONDecodeError:
                    message = None
            if isinstance(message, dict) and "alert" in message:
                on_alert(message["alert"])
            elif isinstance(message, dict) and "mark" in message:
                try:
                    process.stdin.write(f"{message['mark']}\n")
                    process.stdin.flush()
                except BrokenPipeError:
                    break
            elif line.strip():
                print(line.rstrip())
                said = (said + [line.rstrip()])[-KEPT:]
    finally:
        if process.stdin:
            process.stdin.close()
        code = process.wait()
    if code == 0 or (code == NOTHING and tool in QUIET):
        return said[-1] if said else ""
    raise table.get(code, Broken)(f"{tool} exited {code}\n" + "\n".join(said))
