# systemd-lite

A drop-in stand-in for systemd inside a container image running under Kubernetes.
It reads ordinary unit files, starts and supervises the services they describe, and
starts up and shuts down the way a container should.

Unlike systemd, it:

- runs as **any PID**: PID 1 of the container, or a child of some other entrypoint
- needs **no cgroups**, no D-Bus, no journald and no privileges beyond the container's
- treats the container's lifetime as the thing it manages. It doesn't manage a machine.

Status: forked from [rustysd](https://github.com/KillingSpark/rustysd). Working, and
tested end to end (`tools/e2e-debian.sh`) on a stock Debian trixie image with nginx
(Type=forking), openssh-server (Type=notify) and cron, with systemd-lite as PID 1:

- unit loading along systemd's search path, masks, aliases, `.wants/`/`.requires/`,
  built-in standard targets for images without systemd, systemd's own units skipped
- exec environment: the container's environment is passed to services (unlike
  systemd; switchable), Environment=/EnvironmentFile=/PassEnvironment=/
  UnsetEnvironment=, `$VAR` expansion, User=/Group=,
  WorkingDirectory=, RuntimeDirectory= & co, PATH lookup, argv[0]
- Type=simple/exec/notify/forking/oneshot, Restart= (all policies), RestartSec=,
  start limits, FailureAction=/SuccessAction= with exit statuses
- container lifecycle: SIGTERM stops units in reverse order within an overall deadline,
  leftovers are killed, exit status follows the failing or finishing unit
- offline `systemctl enable/disable/mask/...`, identical to systemd's
- Condition*=/Assert*= (all of systemd's checks; inside a container,
  ConditionVirtualization= sees `container`), SIGRTMIN+n shutdown signals
- logging: services' stdout to stdout, systemd-lite's messages and services' stderr to
  stderr, every line labelled; syslog (`/dev/log`) and journal-socket messages are
  received; `<N>` level prefixes; optional JSON lines

Not yet: drop-ins, templates, RemainAfterExit=, KillMode=/KillSignal=, the
live `systemctl` verbs and a readiness file.

## Why Rust, and not systemd's own C parsers

Reusing systemd's parser would buy exact compatibility, but in practice:

- **It's tangled with the rest of systemd.** `src/core/load-fragment.c` writes straight
  into the `Unit`/`Service` structs in `src/core`, and `conf-parser.c` pulls in
  `src/basic` and `src/shared` (hashmaps, specifiers, logging, path utilities). Pulling
  it out means vendoring a large part of systemd and keeping up with its changes.
- **Linking `libsystemd-shared-NNN.so` doesn't work for this.** It's private, its ABI
  isn't stable, it runs to several MB, and it isn't present in a minimal image anyway.
- **The format is small.** Unit files are INI-like, with a handful of documented quirks.
  A Rust parser is a few hundred lines.

Instead of reusing the code, we check that we behave the same: the
[differential tests](#testing) compare our parsed result with what real systemd
reports for the same file.

## Scope

### Unit files

- Search paths: `/etc/systemd/system`, `/run/systemd/system`, `/usr/lib/systemd/system`
  (and `/lib/...`), with systemd's precedence and masking (symlinks to `/dev/null`)
- Drop-ins: `foo.service.d/*.conf`, plus the `service.d/` and `foo-.service.d/` prefix
  forms
- Templates and instances (`foo@.service` → `foo@bar.service`) and the specifiers
  (`%n %N %p %i %I %f %H %t %S %C %L %h %u %U` and so on)
- Syntax quirks: `#`/`;` comments, backslash line continuation, and an empty assignment
  (`ExecStart=`) resetting a list
- `ExecStart` prefixes (`@ - : + !`), quoting, and `$VAR` / `${VAR}` expansion
- `Environment=`, `EnvironmentFile=` (with `-`), `WorkingDirectory=`, `User=`, `Group=`,
  `UMask=`, `StandardOutput=`/`StandardError=`

### Dependencies and targets

- `Requires`, `Wants`, `Requisite`, `BindsTo`, `PartOf`, `Conflicts`, `After`, `Before`
- `[Install]`: `WantedBy`/`RequiredBy` through `*.wants/` and `*.requires/` symlinks, so
  a `systemctl enable` run at image build time works as it would on a full system
- Default target: `default.target` → usually `multi-user.target`. Can be overridden on
  the command line.

### Service types

`simple`, `exec`, `oneshot` (+ `RemainAfterExit`), `forking` (+ `PIDFile`) and
`notify`. For `notify` we provide `NOTIFY_SOCKET`; `READY=1`, `STATUS=`, `MAINPID=`,
`STOPPING=1` and `WATCHDOG=1` are cheap to support and widely used.

`Restart=` (all policies), `RestartSec=`, `StartLimitIntervalSec=`/`StartLimitBurst=`,
`TimeoutStartSec=`, `TimeoutStopSec=`, `ExecStartPre/Post`, `ExecStop/StopPost`,
`ExecReload`, `KillMode=`, `KillSignal=`, `SuccessExitStatus=`.

### Recognised but ignored, with a warning

Anything that needs cgroups, namespaces or privileges the container doesn't have:
`MemoryMax=`, `CPUQuota=`, `Delegate=`, `PrivateTmp=`, `ProtectSystem=`, `ProtectHome=`,
`NoNewPrivileges=`, `CapabilityBoundingSet=`, `SystemCallFilter=` and similar. Each one
gets a single warning line at load time. Some (`NoNewPrivileges`, `UMask`, capability
dropping) are cheap and may be implemented properly later.

### Not in scope (at least initially)

D-Bus, logind, user managers (`--user`), `.mount`/`.automount`/`.swap`/`.device`,
journald. `.socket` and `.timer` units are plausible later additions.

## Running without cgroups

systemd uses one cgroup per service to know which processes belong to it. We don't have
that, so:

- **Every service runs in its own session** (`setsid`), and its process group is the
  unit of ownership. `KillMode=control-group` and `mixed` signal the whole process
  group; `process` signals only the main PID.
- **We become a subreaper** (`PR_SET_CHILD_SUBREAPER`) when we aren't PID 1, so orphaned
  grandchildren are reparented to us and don't escape to the real PID 1.
- **Stragglers are found by scanning `/proc`**: on stop we look for processes still in
  the service's session or process group. A daemon that calls `setsid()` again escapes
  this. That's a documented limitation, and `forking` services with a `PIDFile` cover
  the common case.
- **pidfds** (`pidfd_open`) are used where the kernel has them, so signals can't hit a
  recycled PID.

## Container lifecycle

### Startup

1. Detect our role: PID 1 (reap everything) or not (become a subreaper).
2. Load units, resolve the transaction for the default target, and log a one-line plan.
3. Start units in dependency order, in parallel where ordering allows.
4. Write a readiness marker (for example `/run/systemd-lite/ready`) once the target is
   reached, so a Kubernetes `readinessProbe` / `startupProbe` can `exec` against it.

### Shutdown

Kubernetes sends `SIGTERM` to PID 1, waits `terminationGracePeriodSeconds` (30 s by
default), then sends `SIGKILL`. The kernel drops default-action signals sent to PID 1,
so we have to handle these ourselves.

- `SIGTERM`, `SIGINT` and `SIGPWR`: orderly shutdown. Stop units in reverse dependency
  order, honour `ExecStop` and `TimeoutStopSec`, but cap the total at a **global
  budget** (default: 25 s, under the Kubernetes grace period) so we get to escalate to
  `SIGKILL` and exit cleanly ourselves, before the kubelet kills us.
- `SIGRTMIN+3` / `systemctl poweroff|halt|reboot`: also orderly shutdown, which makes
  `docker stop --signal SIGRTMIN+3` (systemd's own convention) work.
- After the last unit stops: `SIGKILL` any remaining descendants, reap them, and exit.

### When does the container exit, and with what code?

A machine never "finishes", but a container has to. We reuse systemd's own knobs:

- `SuccessAction=exit` / `FailureAction=exit` (and `exit-force`) on a unit end the
  container with that unit's exit status (or `SuccessActionExitStatus=` /
  `FailureActionExitStatus=`)
- by default, a unit in the default target that fails permanently (its restart limit
  is exhausted) shuts the container down with a non-zero exit code, so Kubernetes
  restarts the pod instead of keeping a half-dead one around. This can be switched off
  globally.
- if every unit has exited and nothing is `RemainAfterExit`, we exit 0.

### Logging

There's no journal; everything goes to the container's output. Streams are kept apart
so collectors can tell them apart: services' stdout to our stdout; our own messages
and services' stderr to our stderr. Each line starts with its source
(`nginx.service: ...`, `systemd-lite: ...`, `sshd[41]: ...`), or is a JSON object with
`source`, `level`, `stream` and `msg` (`log.format=json`).

Services' pipes are read by one output thread that keeps its own line buffers, so it
never waits on a service's state lock (a service still starting can't fill its pipe
and stall). On a process exit its pipes are drained and a partial last line flushed.

Daemons that log through syslog(3) would be silent otherwise, so we bind
`/run/systemd/journal/dev-log` (and link `/dev/log` to it as PID 1) and journald's
native `/run/systemd/journal/socket`. Warning and worse go to stderr.
`StandardOutput=journal`/`kmsg`/`syslog` are treated as `inherit`; `file:`,
`append:`, `truncate:` and `null` work as documented.

## Binary layout

One static binary (musl target, size-optimised release profile). It picks its role
from the name it was started as, like busybox, so a package is one file plus symlinks
at the paths images and scripts already use:

| Path                                | Role                                                                    |
|-------------------------------------|-------------------------------------------------------------------------|
| `/usr/lib/systemd-lite/systemd-lite` | the binary                                                              |
| `/usr/lib/systemd/systemd`          | → manager (systemd's own path; a common `CMD` in systemd images)        |
| `/sbin/init`                        | → manager                                                               |
| `/usr/bin/systemctl`                | → `systemctl`                                                           |
| `/usr/bin/systemd-notify`           | → `systemd-notify` (not implemented yet)                                |

Any name other than `systemctl` starts the manager; `systemd-lite systemctl ...` works
without the symlink. Services are started through the same binary (as `exec_helper`),
so nothing else needs to be installed.

`systemctl enable/disable/reenable/mask/unmask/is-enabled/get-default/set-default`
work offline (they only manage symlinks, `--root=` supported), so they run during
`docker build` with no manager present. `tools/compare-systemctl.sh` checks them against
the host's real systemctl: output, exit codes and resulting symlinks must be identical.
The other verbs will talk to the manager over a Unix socket in `/run/systemd-lite/`.

A `.deb` would have to `Conflicts:`/`Replaces:` `systemd` and `systemd-sysv`, since it
owns `/sbin/init` and `/usr/bin/systemctl`. Images don't need the real systemd package:
unit files come with the application packages, and `deb-systemd-helper` (from
`init-system-helpers`) creates the enable links without systemd present.

Open question: whether the manager should create `/run/systemd/system/`, which is how
programs detect a running systemd (`sd_booted()`). Debian maintainer scripts then call
`systemctl start/daemon-reload` instead of init scripts, so that has to wait until the
live systemctl verbs work.

Target size: well under 1 MB. That means no async runtime: a single-threaded `epoll`
loop over `signalfd`, pidfds, timerfds, the notify socket and the control socket.

## Testing

- **Parser differential tests**: for a corpus of unit files (systemd's own test units
  plus real units from distro packages), compare our parsed result with
  `systemd-analyze` / `systemctl show` output from real systemd.
- **Supervisor tests**: run the manager as non-PID-1 (subreaper) in plain `cargo test`,
  and as PID 1 inside `unshare --pid --fork` or a container.
- **End-to-end**: a `kind` cluster running images with stock Debian/Ubuntu packages
  (nginx, postgres, sshd), checking startup, readiness, `kubectl delete pod` timing and
  exit codes.

## Prior art

- `docker-systemctl-replacement` (Python): replaces `systemctl` and can run as PID 1.
  Closest in intent, but it needs Python in the image.
- `rustysd`: a Rust systemd-compatible service manager, and the base of this fork.
- `tini`, `dumb-init`, `catatonit`: PID 1 reapers and signal forwarders only. They don't
  read unit files.
- `s6-overlay`: full supervision for containers, but with its own service format.
