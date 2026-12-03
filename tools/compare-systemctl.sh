#!/bin/bash
# Compare systemd-lite's offline systemctl with the host's real one.
#
# Builds two identical image-like trees from this machine's unit files, runs the same
# sequence of systemctl --root commands with each implementation, and diffs the output,
# exit codes and the resulting symlinks under etc/. Needs a host with systemd and the
# units listed below (Debian/Ubuntu).
#
# usage: tools/compare-systemctl.sh [path/to/systemd-lite]
set -uo pipefail  # no -e: several steps are expected to fail

here=$(cd "$(dirname "$0")/.." && pwd)
bin=$(realpath "${1:-$here/target/debug/systemd-lite}")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

ln -s "$bin" "$work/systemctl"
units=(cron.service ssh.service ssh.socket rsyslog.service syslog.socket dbus.service
       dbus.socket multi-user.target graphical.target basic.target sockets.target
       rescue.target sysinit.target getty.target)

for root in real lite; do
    mkdir -p "$work/$root/usr/lib/systemd/system" "$work/$root/etc/systemd/system"
    ln -s usr/lib "$work/$root/lib"
    for u in "${units[@]}"; do
        src=/usr/lib/systemd/system/$u
        [ -e "$src" ] || src=/lib/systemd/system/$u
        [ -e "$src" ] || { echo "missing on this host: $u" >&2; exit 2; }
        cp -P "$src" "$work/$root/usr/lib/systemd/system/"
    done
done

run_sequence() {
    local systemctl=$1 root=$2
    step() {
        echo "\$ systemctl $*"
        "$systemctl" --root="$root" "$@" 2>&1 | sed "s#$root##g"
        echo "exit=${PIPESTATUS[0]}"
    }
    step enable cron rsyslog ssh ssh.socket
    step is-enabled cron ssh ssh.socket sshd.service multi-user.target dbus.service nope.service
    step enable cron
    step disable ssh
    step is-enabled ssh ssh.socket
    step mask cron
    step is-enabled cron
    step enable cron
    step unmask cron
    step is-enabled cron
    step set-default multi-user.target
    step get-default
    step disable rsyslog
    step start cron
}

run_sequence /usr/bin/systemctl "$work/real" > "$work/out.real"
run_sequence "$work/systemctl" "$work/lite" > "$work/out.lite"
tree() { (cd "$1" && find etc -printf '%p -> %l\n' | sort); }

status=0
diff -u "$work/out.real" "$work/out.lite" || status=1
diff -u <(tree "$work/real") <(tree "$work/lite") || status=1
if [ $status = 0 ]; then
    echo "systemctl: output, exit codes and symlinks identical to $(systemctl --version | head -1)"
fi
exit $status
