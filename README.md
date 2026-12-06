# systemd-lite

A small service manager for containers that runs ordinary systemd unit files. Install
your packages as usual (nginx, sshd, cron, your own `.service` files), make
systemd-lite the container's entrypoint, and it starts and supervises those services
the way systemd would. It needs no cgroups, no D-Bus, no journal and no privileges
beyond the container's own, and it starts, stops and exits the way a container
should under Kubernetes.

It is one static binary of about 1.6 MB.

**Status:** early, but it works end to end. A stock Debian trixie image running nginx,
openssh-server and cron, with systemd-lite as PID 1, starts all three, restarts sshd
after a crash and shuts down cleanly on `SIGTERM` or `SIGRTMIN+3` (see
[Tests](#tests)). Some unit settings are not implemented yet; see
[Unit file support](#unit-file-support). The design and roadmap are in
[DESIGN.md](DESIGN.md).

systemd-lite is a fork of [rustysd](https://github.com/KillingSpark/rustysd) by Moritz
Borcherding.

## Getting it

Releases have static binaries for amd64 and arm64 on the
[releases page](https://github.com/solarkennedy/systemd-lite/releases), with a
`SHA256SUMS` file. The arm64 binary is built but not yet tested.

To build it yourself you need Rust 1.85 or newer:

```sh
rustup target add x86_64-unknown-linux-musl
cargo build --release --locked --target x86_64-unknown-linux-musl \
    --features linux_eventfd --bin systemd-lite
# -> target/x86_64-unknown-linux-musl/release/systemd-lite
```

For arm64, use `aarch64-unknown-linux-musl`; it links with Rust's own linker, so no
cross compiler is needed.

Release builds are reproducible. To check that a release's binaries come from its
source:

```sh
git checkout v0.3.0
tools/build-release.sh
curl -sL https://github.com/solarkennedy/systemd-lite/releases/download/v0.3.0/SHA256SUMS \
    | diff - dist/SHA256SUMS
```

## Using it in an image

The binary takes on a role depending on the name it is started under, so it is
installed once and linked to the paths images and scripts already use:

| Path | What it is |
|---|---|
| `/usr/lib/systemd-lite/systemd-lite` | the binary |
| `/sbin/init` or `/usr/lib/systemd/systemd` | link: the service manager |
| `/usr/bin/systemctl` | link: `systemctl` (only if the image has no real one) |
| `/usr/bin/journalctl` | link: explains where the logs are (optional) |

For example:

```Dockerfile
FROM debian:trixie-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends nginx openssh-server cron \
 && rm -rf /var/lib/apt/lists/*
ARG TARGETARCH
ADD --chmod=755 https://github.com/solarkennedy/systemd-lite/releases/download/v0.3.0/systemd-lite-${TARGETARCH} \
    /usr/lib/systemd-lite/systemd-lite
RUN ln -sf /usr/lib/systemd-lite/systemd-lite /sbin/init
ENTRYPOINT ["/sbin/init"]
```

`TARGETARCH` is set by `docker buildx`/BuildKit (`amd64` or `arm64`), so the same
Dockerfile works for both.

Packages enable their services when installed (Debian's `deb-systemd-helper` creates
the `.wants/` links without systemd running), so there is usually nothing else to do.
To enable or disable services yourself, use `systemctl enable/disable` in the
Dockerfile; systemd-lite's `systemctl` does this offline too.

The image does not need the systemd package. If it has one anyway (some packages
pull it in), systemd-lite skips systemd's own services; see [Startup](#startup).

### Kubernetes

Nothing special is needed. Kubernetes stops a container with `SIGTERM`, waits
`terminationGracePeriodSeconds` (30 by default), then sends `SIGKILL`. systemd-lite
stops all units in reverse order on `SIGTERM` and gives itself 25 seconds for that,
so it finishes and exits cleanly first. If you raise the shutdown timeout, raise the
grace period with it.

## How it behaves in a container

### Startup

- It starts `default.target` (configurable). Unit files are found like systemd finds
  them: `/etc/systemd/system`, `/run/systemd/system`, `/usr/local/lib/systemd/system`,
  `/usr/lib/systemd/system` and `/lib/systemd/system`, in that order. It honours
  masks, aliases and the `.wants/`/`.requires/` links, and only starts what the target
  pulls in.
- Images without the systemd package have no `multi-user.target`, `network.target` and
  so on, but packages still hook into them. systemd-lite has built-in versions of the
  standard targets, used when there is no file for them; `default.target` falls back
  to `multi-user.target`.
- systemd's own units (`systemd-*`: journald, udevd, logind, networkd, ...) and
  console/boot services (gettys, plymouth, ...) are skipped. They can't work in a
  container, and they would otherwise be pulled in when an image contains the systemd
  package.
- A unit that is missing, masked, of an unsupported type or fails to parse is logged
  and left out. Only the target itself has to load.

### Logging

There is no journal: everything goes to the container's output, where `kubectl logs`
and log collectors pick it up. Every line says where it came from:

```
systemd-lite: Started nginx.service                       (stderr)
systemd-lite: Started myapp.service                       (stderr)
myapp.service: listening on :8080                         (stdout)
myapp.service: no config file, using defaults             (stderr)
sshd[41]: Server listening on 0.0.0.0 port 22.            (stdout)
sshd[52]: error: maximum authentication attempts exceeded (stderr)
```

- **The streams are kept apart.** systemd-lite's own messages go to stderr, and so does
  each service's stderr. A service's stdout goes to stdout. Log collectors, which see
  each line's stream, can tell the services' output from the supervisor's.
- **syslog works.** Daemons like cron and sshd log through syslog(3), not stdout.
  systemd-lite receives what is sent to `/dev/log` (which it creates as PID 1 if the
  image has none) and to journald's socket (`sd_journal_print()`). These lines are
  labelled `name[pid]`. Messages at warning level and worse go to stderr, the rest to
  stdout. If another program already listens there, systemd-lite leaves it alone.
- **Levels.** A service can mark a line's level with a `<N>` prefix, as `sd-daemon.h`
  does (`<3>` is an error); the prefix is removed. `SyslogLevel=` sets the level of
  unmarked lines (default `info`), and `SyslogLevelPrefix=no` turns the prefixes off.
  The level shows in the JSON format; it doesn't change a line's stream.
- **JSON.** With `SYSTEMD_LITE_LOG_FORMAT=json` every line is a JSON object, which
  Loki, Fluent Bit or Cloud Logging read as structured fields:

  ```json
  {"source":"myapp.service","level":"err","stream":"stdout","msg":"disk full"}
  {"source":"sshd","pid":41,"level":"info","stream":"stdout","msg":"Server listening on 0.0.0.0 port 22."}
  ```

- A last line without a newline is still logged when the process exits. Lines longer
  than 48 KiB are split, like journald does.
- `StandardOutput=`/`StandardError=` set to `journal`, `syslog`, `kmsg` or `tty` mean
  the default above. `null`, `file:`, `append:` and `truncate:` work as in systemd, and
  `StandardError=` goes wherever `StandardOutput=` goes unless it is set itself.
- `journalctl` (linked like `systemctl`) prints a note that the logs are in the
  container's output and exits 0, so scripts calling it carry on.

### Environment

Services inherit the container's environment: the variables the runtime gives PID 1
(Kubernetes `env:`/`envFrom:`, `docker run -e`) reach every service. This differs from
systemd, which starts services with a clean environment, but it's how containers are
configured. The unit's own settings still win. In order, each step overriding the
ones before:

1. `PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`
2. the container's environment, except systemd-lite's own `SYSTEMD_LITE_*` settings and
   the per-service `NOTIFY_SOCKET`, `LISTEN_*` and `MAINPID`
3. `USER`, `LOGNAME`, `HOME` and `SHELL` of `User=`, if set
4. `RUNTIME_DIRECTORY` and the other `*_DIRECTORY` variables
5. `Environment=`, then `EnvironmentFile=`
6. `UnsetEnvironment=` removes variables

Set `pass_environment` to `false` for systemd's behaviour: then only the variables a
unit names in `PassEnvironment=` are passed.

### Signals

| Signal | Effect |
|---|---|
| `SIGTERM`, `SIGINT`, `SIGQUIT` | stop all units, then exit |
| `SIGRTMIN+3` to `+6` (systemd's halt, poweroff, reboot, kexec) | stop all units, then exit |
| `SIGRTMIN+13` to `+16` (the same, immediately) | exit at once |

So both Kubernetes' `SIGTERM` and the `STOPSIGNAL SIGRTMIN+3` that systemd images
usually set work. Stopping is bounded by the shutdown timeout (25 s by default). As
PID 1, anything still running after the units are stopped is killed and reaped before
exiting.

### When it exits, and with what status

A container has to end at some point, so systemd-lite decides when:

| What happened | Exit status |
|---|---|
| Stopped by a signal | 0 |
| A unit failed for good (see below) | the unit's `FailureActionExitStatus=`, else its process's exit status (128 + signal number if killed), else 1 |
| A unit with `SuccessAction=exit` finished | its `SuccessActionExitStatus=`, else its exit status |
| Startup finished and nothing is left running (e.g. the image only runs oneshot jobs) | 0 |
| Configuration or target can't be loaded | 1 |

"Failed for good" means the unit failed and won't be restarted: `Restart=` doesn't
apply, or it was restarted more than `StartLimitBurst=` times (5) within
`StartLimitIntervalSec=` (10 s). Unless the unit says otherwise with `FailureAction=`,
this stops the container, so that Kubernetes restarts the pod instead of keeping a
half-working one. Set `failure.action` to `none` to keep systemd's behaviour of
carrying on without the failed unit.

### Not PID 1

systemd-lite can also run under another init (tini, a shell, a test harness). It then
registers as a subreaper, so orphaned processes of its services are still reparented
to it and reaped.

## Configuration

Settings come from environment variables, or from a config file: `--conf DIR` reads
`DIR/systemd_lite_config.toml`; without `--conf`, `./config/systemd_lite_config.toml`
is read if it exists. Environment variables win.

| Environment variable | Config file key | Default | Meaning |
|---|---|---|---|
| `SYSTEMD_LITE_TARGET_UNIT` | `target_unit` | `default.target` | the unit to start |
| `SYSTEMD_LITE_UNIT_DIRS` | `unit_dirs` (list) | systemd's search path | where to look for unit files (one directory in the variable) |
| `SYSTEMD_LITE_PASS_ENVIRONMENT` | `pass_environment` | `true` | pass the container's environment to all services (`false`: only `PassEnvironment=` names) |
| `SYSTEMD_LITE_FAILURE_ACTION` | `failure_action` | `exit` | what a unit failing for good does without its own `FailureAction=`: `exit` or `none` |
| `SYSTEMD_LITE_SHUTDOWN_TIMEOUT` | `shutdown_timeout` | `25` | seconds allowed for stopping everything |
| `SYSTEMD_LITE_LOG_LEVEL` | `log_level` | `info` | systemd-lite's own messages: `off`, `error`, `warn`, `info`, `debug` or `trace` |
| `SYSTEMD_LITE_LOG_FORMAT` | `log_format` | `text` | `text` or `json` (see [Logging](#logging)) |
| `SYSTEMD_LITE_SYSLOG` | `syslog` | `true` | receive syslog and journal messages |
| `SYSTEMD_LITE_JOURNAL_DIR` | `journal_dir` | `/run/systemd/journal` | where the syslog (`dev-log`) and journal (`socket`) sockets go |
| `SYSTEMD_LITE_NOTIFICATIONS_DIR` | `notifications_dir` | `/run/systemd-lite/notify` | where the `sd_notify` sockets go |

`systemd-lite --dry-run` loads the units, prints which ones would be started and
exits, which is handy for checking an image.

## systemctl

Started as `systemctl` (via a link), the binary implements the commands that only
manage symlinks, so they work while building an image, with no manager running:
`enable`, `disable`, `reenable`, `mask`, `unmask`, `is-enabled`, `get-default` and
`set-default`, with `--root=`, `--force` and `--quiet`. For enabling, disabling and
masking services with `WantedBy=`, `RequiredBy=` and `Alias=`, and for the default
target, their output, exit statuses and the links they create match systemd 255's;
`tools/compare-systemctl.sh` checks this against the host's systemctl. Template units
can't be enabled yet. Without a symlink, use
`systemd-lite systemctl ...`.

Commands that talk to a running manager (`start`, `stop`, `status`, ...) are not
implemented yet. Without a manager they fail the way systemd's systemctl does.

## Unit file support

The parser follows systemd.syntax(7). Settings it doesn't know are logged as a
warning and ignored, so real distribution unit files load.

**Supported**

- Unit types: `.service`, `.socket`, `.target`. Dependencies on other types (`.mount`,
  `.timer`, `.slice`, ...) are ignored.
- `[Unit]`: `Description=`, `Wants=`, `Requires=`, `After=`, `Before=`, all
  `Condition*=`/`Assert*=` checks, `FailureAction=`, `SuccessAction=`,
  `FailureActionExitStatus=`, `SuccessActionExitStatus=`, `StartLimitIntervalSec=`,
  `StartLimitBurst=`
- `[Service]`: `Type=` simple, exec, notify, forking (with `PIDFile=`) and oneshot;
  `ExecStart=` with `$VAR`/`${VAR}` expansion and the `-`, `@` and `:` prefixes;
  `ExecStartPre=`, `ExecStartPost=`, `ExecStop=`, `ExecStopPost=`, where `+` and `!`
  (run with full privileges) work as well;
  `Restart=` (all policies), `RestartSec=`, `TimeoutStartSec=`, `TimeoutStopSec=`,
  `TimeoutSec=`, `NotifyAccess=`, `Sockets=`
- Process settings: `User=`, `Group=`, `SupplementaryGroups=`, `Environment=`,
  `EnvironmentFile=`, `PassEnvironment=`, `UnsetEnvironment=`, `WorkingDirectory=`, `StandardOutput=`, `StandardError=`, `SyslogLevel=`, `SyslogLevelPrefix=`,
  `RuntimeDirectory=`, `StateDirectory=`, `CacheDirectory=`, `LogsDirectory=`,
  `ConfigurationDirectory=` (and their `*Mode=`), `RuntimeDirectoryPreserve=`
- `[Socket]`: `ListenStream=`, `ListenDatagram=`, `ListenSequentialPacket=`,
  `ListenFIFO=`, `FileDescriptorName=`, `Service=`
- `sd_notify`: `READY=1` and `STATUS=` (other messages are logged and ignored)

**Ignored with a warning**

Settings that need cgroups, namespaces or privileges a container doesn't have:
`MemoryMax=`, `CPUQuota=`, `ProtectSystem=`, `PrivateTmp=`, `NoNewPrivileges=`,
`CapabilityBoundingSet=`, `SystemCallFilter=` and similar.

**Not implemented yet**

- Drop-in files (`foo.service.d/*.conf`) and template units (`foo@.service`)
- `BindsTo=`, `PartOf=`, `Requisite=`, `Conflicts=`, `OnFailure=` and the implicit
  default dependencies
- `RemainAfterExit=`, `KillMode=`, `KillSignal=` (stopping sends `SIGKILL` after
  `ExecStop=`), `ExecReload=`, `UMask=`
- `.timer` and `.path` units, `Type=dbus` (needs the `dbus_support` build feature)
- The live `systemctl` commands, and a readiness file for Kubernetes probes
- `+`/`!` on `ExecStart=` (accepted, but the main process still runs as `User=`)
- `sd_notify` messages other than `READY=1` and `STATUS=` (`MAINPID=`, `RELOADING=1`,
  `WATCHDOG=1`, ...)
- Several `ExecStart=` lines in a `Type=oneshot` service
- `IgnoreSIGPIPE=no` (services always start with `SIGPIPE` ignored, systemd's default)

## Deliberate differences from systemd

- **`SIGTERM` stops everything.** systemd as PID 1 re-executes itself on `SIGTERM`,
  which is why systemd images need `STOPSIGNAL SIGRTMIN+3`. Kubernetes always sends
  `SIGTERM`, so systemd-lite treats it as shutdown.
- **A unit failing for good stops the container** by default (see above).
- **Services inherit the container's environment** (see [Environment](#environment)).
- **Logs go to the container's output**, not a journal: services' stdout to stdout,
  everything else to stderr (see [Logging](#logging)).
- **No cgroups.** Each service runs in its own session and process group, and that is
  how its processes are found and killed. A daemon that calls `setsid()` again escapes
  this; for `Type=forking` services the daemon's own process group is used instead.
- **`Requires=`** also stops the requiring units when a required service exits for
  good, which systemd only does for `BindsTo=`.

## Releasing

Releases are cut locally; GitHub only stores them.

```sh
tools/release.sh 0.3.0 --dry-run   # everything except commit, tag, push and publish
tools/release.sh 0.3.0
```

The script checks that `master` is clean and pushed, sets the version, runs the tests
and the Debian container test, builds both binaries with `tools/build-release.sh` (a
pinned toolchain, so the binaries are reproducible), then tags, pushes, and creates the
GitHub Release with `gh`, with the binaries, `SHA256SUMS` and notes listing the commits
since the last release.

## Tests

```sh
cargo test --features linux_eventfd   # unit tests and tests/lifecycle.rs
tools/compare-systemctl.sh            # systemctl vs. the host's systemd (Debian/Ubuntu)
tools/e2e-debian.sh                   # a Debian image with systemd-lite as PID 1 (needs sudo)
```

`tests/lifecycle.rs` runs the binary against small unit sets and checks how it ends:
start limits, `FailureAction=`/`SuccessAction=` exit statuses, conditions, signals,
the environment and the log output.
`tools/e2e-debian.sh` downloads `debian:trixie-slim`, installs nginx, openssh-server
and cron, runs systemd-lite as PID 1 in fresh PID, mount, network and UTS namespaces
(roughly what a container runtime does), checks the services and that sshd's and cron's
syslog messages reach the container's output, kills sshd to test the restart, and stops the container with `SIGTERM` and then `SIGRTMIN+3`.

## License and credits

MIT, see [LICENSE](LICENSE). systemd-lite started as a fork of
[rustysd](https://github.com/KillingSpark/rustysd) by Moritz Borcherding; its original
README and feature comparison are in [doc/rustysd/](doc/rustysd/).
