# On a Mac

While galata-watcher is being developed, it runs on a Mac under
[Apple container](https://github.com/apple/container) (1.7 or later), on
Apple silicon. Two launchd agents, `com.galata.watcher.lane` and
`com.galata.watcher.api`, each run `scripts/run-container.sh`, which starts
one container in the foreground. launchd restarts it if it exits, and starts
it again at login. A third, `com.galata.watcher.host`, runs natively, outside
any container: every five minutes `scripts/host-snapshot.sh` writes a
snapshot of the Mac (memory, CPU, the Data volume) to
`var/data/host-snapshot.json`, which the lane reports. From inside its
container the lane could measure only the container's VM. A fourth,
`com.galata.watcher.logs`, also native, runs `scripts/rotate-logs.sh` every
hour: each `var/logs/*.log` over 20 MiB is copied aside compressed
(`<name>.log.1.gz`, five kept) and emptied in place, where its service goes
on writing with no restart. `scripts/check-rotate-logs.sh` proves it in a
scratch folder.

**After a reboot**, galata-datawatch's `com.galata.boot-report` waits up to
five minutes for every kept-alive `com.galata.*` job, these four's included,
and writes `var/data/boot-report.json`. The lane's host check sends it once
per boot, in the ops topic: either "rebooted: back in 47s", or which jobs
aren't running and why, plus any setting that a reboot with nobody present
needs and that doesn't hold (automatic login, screen lock, restart after
power loss). If the lane itself didn't come back, nothing is sent.

| | |
|---|---|
| Data (configuration, cursors, alert history, cereyan's store) | `var/data/` |
| Logs | `var/logs/lane.log`, `var/logs/api.log`, `var/logs/host.log` |
| Secrets, mode 0600, each folder mounted only into its own container | `var/secrets/lane/telegram_token` and `markets_token`; `var/secrets/api/api_token` and `markets_token` |
| API | `http://127.0.0.1:8790`, this Mac only |

**It only alerts while the Mac is awake.** A Mac that sleeps or is off sends
nothing. When it wakes, the watcher sends what it missed, each alert marked
late with the time it happened, and a missing 07:00 digest is the sign that
it was down. Check the Mac's sleep settings with `pmset -g`. The NAS
deployment below doesn't have this limit.

**1. Start Apple container once by hand**, so it can install its kernel:
`container system start`.

**2. Put the secrets in place**: the bot token (see
[Quick start](quick-start.md#1-create-a-telegram-bot)), and galata-markets'
token for the watcher (its `GALATA_MARKETS_TOKEN_WATCHER`) in both services'
folders:

```sh
mkdir -p var/secrets/lane var/secrets/api && chmod 700 var/secrets var/secrets/lane var/secrets/api
(umask 077 && printf '%s' '<bot token>' > var/secrets/lane/telegram_token)
(umask 077 && printf '%s' '<watcher token>' > var/secrets/lane/markets_token)
(umask 077 && printf '%s' '<watcher token>' > var/secrets/api/markets_token)
```

The launcher refuses any other file in either folder.

**3. Install.** This builds the image (several minutes the first time),
creates `var/secrets/api/api_token` if there is none, checks both services,
and loads their agents and the host collector's:

```sh
launchd/install.sh
```

If a precondition is missing, it says which one and loads nothing.
`scripts/run-container.sh --check lane` (or `api`) checks one service the
same way.

**4. Write the first configuration** through the API, watching every account galata-markets serves the watcher:

```sh
curl -X PUT http://127.0.0.1:8790/config \
  -H "Authorization: Bearer $(cat var/secrets/api/api_token)" \
  -H 'If-Match: "0"' \
  -d '{"telegram_chat": "<chat id>", "markets_url": "http://<galata-markets address>:8780"}'
```

To route messages into a group's topics, add `telegram_topics` (see
[Topics](configuration.md#topics-a-quiet-phone)).

If a configuration was already written, `If-Match` must carry its version:
`GET /config` returns it in `ETag`. Within a minute, `GET /health` should
report a `last_ok_ms`. If the digest time has already passed that day, the
day's digest arrives on Telegram within five minutes: the first sign that
delivery works.

**Silent.** A Mac that should watch but send nothing, such as a
development Mac beside the production one, or a new one being rehearsed,
runs its lane silent. Write `silent` in `var/lane-delivery` and restart the
lane:

```sh
echo silent > var/lane-delivery
launchctl kickstart -k gui/$(id -u)/com.galata.watcher.lane
```

A silent lane composes every message as it would, routed to its topic, and
asks nothing of Telegram: no post, no edit, no retry. Each one is recorded as
held, so the API's `/alerts` lists it with `"held": true` and the desk sees
what would have gone out. `/health` reports `"delivery": "silent"`. It starts
without `var/secrets/lane/telegram_token`. The configuration still names a
chat, which a silent lane never uses.

The mode is this Mac's, not the configuration's: only the file and a restart
change it, and no save through the API or the desk can. To send again, write
`send` (or remove the file) and restart the lane, with the bot token in
place. `scripts/run-container.sh --check lane` says which mode the lane
would start in.

**Updating.** Run `git pull && launchd/install.sh`. The image is rebuilt and
the agents restart on it. `var/` is kept.

**From cereyan 3 to 4.** An image built before the lane moved to cereyan 4
kept the scheduler's store in `var/data/cereyan`. The new one starts a store in
`var/data/cereyan-4`, because cereyan 4 does not open an older one. Run history
starts again; the configuration, cursors and alert history are not in it and
carry on. Once the new lane has run for a while, the old folder can be
deleted.

**Replacing a secret.** Overwrite the file, then restart its agent:
`launchctl kickstart -k gui/$(id -u)/com.galata.watcher.lane` (or `.api`).

**Looking at the lane.** cereyan's UI listens only inside the lane's
container. Its CLI works from there:

```sh
container exec gw-lane cereyan runs ls
container exec gw-lane cereyan runs ls --state Failed
```

**Removing it.** `launchd/install.sh --uninstall` stops and removes the
four agents and leaves `var/` alone.

**Looking at the host snapshot.** `scripts/host-snapshot.sh --print` prints
what the collector would write, without writing it. A figure it could not
read is `null`, and is shown as `?` in the status message.
