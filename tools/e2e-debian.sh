#!/bin/bash
# End-to-end test: a real Debian image with systemd-lite as PID 1.
#
# Downloads debian:trixie-slim from Docker Hub (cached), installs a few packages whose
# units cover different service styles, then runs systemd-lite as PID 1 in fresh
# pid/mount/net/uts namespaces chrooted into the image - roughly what a container runtime
# does. Checks which services came up, sends SIGTERM like the kubelet does, and reports
# the shutdown time and exit code. Needs sudo, curl, python3 and util-linux.
#
# usage: tools/e2e-debian.sh [path/to/static/systemd-lite]
#   E2E_DIR   work directory (default /tmp/sl-e2e); delete it to start from a fresh image
#   E2E_WAIT  seconds to let services start (default 8)
set -uo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
bin=$(realpath "${1:-$here/target/x86_64-unknown-linux-musl/release/systemd-lite}")
work=${E2E_DIR:-/tmp/sl-e2e}
wait_s=${E2E_WAIT:-8}
root=$work/rootfs
packages="nginx openssh-server cron curl procps iproute2"

file "$bin" | grep -q 'static' || { echo "$bin is not a static binary (build with --target x86_64-unknown-linux-musl)" >&2; exit 2; }

if [ ! -x "$root/usr/sbin/nginx" ]; then
    echo "== preparing image in $work"
    mkdir -p "$work/download"
    (
        cd "$work/download" || exit 1
        tok=$(curl -fsS "https://auth.docker.io/token?service=registry.docker.io&scope=repository:library/debian:pull" |
            python3 -c 'import sys,json;print(json.load(sys.stdin)["token"])')
        accept=(-H "Accept: application/vnd.oci.image.index.v1+json"
                -H "Accept: application/vnd.docker.distribution.manifest.list.v2+json"
                -H "Accept: application/vnd.oci.image.manifest.v1+json"
                -H "Accept: application/vnd.docker.distribution.manifest.v2+json")
        curl -fsS -H "Authorization: Bearer $tok" "${accept[@]}" \
            https://registry-1.docker.io/v2/library/debian/manifests/trixie-slim > index.json
        digest=$(python3 -c 'import json;m=json.load(open("index.json"));print([x["digest"] for x in m["manifests"] if x["platform"]["architecture"]=="amd64" and x["platform"]["os"]=="linux"][0])')
        curl -fsS -H "Authorization: Bearer $tok" "${accept[@]}" \
            "https://registry-1.docker.io/v2/library/debian/manifests/$digest" > manifest.json
        for layer in $(python3 -c 'import json;print(" ".join(l["digest"] for l in json.load(open("manifest.json"))["layers"]))'); do
            out=layer-${layer#sha256:}.tar.gz
            curl -fsSL -H "Authorization: Bearer $tok" -o "$out" \
                "https://registry-1.docker.io/v2/library/debian/blobs/$layer"
            [ "sha256:$(sha256sum "$out" | cut -c1-64)" = "$layer" ] || { echo "checksum mismatch: $layer" >&2; exit 1; }
        done
    ) || exit 1
    sudo rm -rf "$root"
    sudo mkdir -p "$root"
    for layer in "$work"/download/layer-*.tar.gz; do sudo tar -xzf "$layer" -C "$root"; done
    sudo cp /etc/resolv.conf "$root/etc/resolv.conf"
    sudo unshare --mount --fork sh -c "
        mount --rbind /dev '$root/dev' && mount -t proc proc '$root/proc' &&
        chroot '$root' sh -c 'export DEBIAN_FRONTEND=noninteractive
            apt-get update -qq && apt-get install -y -qq --no-install-recommends $packages'" >/dev/null ||
        { echo "package install failed" >&2; exit 1; }
fi

sudo install -D -m755 "$bin" "$root/usr/lib/systemd-lite/systemd-lite"

log=$work/pid1.log   # the container's stderr: systemd-lite's messages, services' stderr
out=$work/pid1.out   # the container's stdout: services' stdout, syslog below warning

# Start systemd-lite as PID 1 in fresh namespaces; sets $pid1 (its pid on the host).
start_container() {
    sudo sh -c "unshare --pid --fork --mount --net --uts --kill-child sh -c '
        ip link set lo up
        mount --make-rprivate /
        mount -t proc proc $root/proc
        # a minimal /dev like container runtimes make: no /dev/log
        mount -t tmpfs -o mode=755 tmpfs $root/dev
        for n in null zero full random urandom tty; do
            touch $root/dev/\$n && mount --bind /dev/\$n $root/dev/\$n
        done
        mkdir $root/dev/pts $root/dev/shm
        mount -t tmpfs tmpfs $root/run
        mount -t tmpfs tmpfs $root/tmp
        hostname e2e
        exec env E2E_FROM_RUNTIME=hello chroot $root /usr/lib/systemd-lite/systemd-lite' > $out 2> $log; echo container-exit=\$? >> $log" &
    pid1=""
    for _ in $(seq 50); do
        pid1=$(pgrep -f '^/usr/lib/systemd-lite/systemd-lite$') && break
        sleep 0.1
    done
    [ -n "$pid1" ] || { echo "PID 1 did not start; log:" >&2; tail -20 "$log" >&2; exit 1; }
}

# Send a signal to PID 1, wait for the container to exit, report time and exit code.
stop_container() {
    local signal=$1
    local start
    start=$(date +%s.%N)
    sudo kill -s "$signal" "$pid1"
    local waited=0
    while sudo kill -0 "$pid1" 2>/dev/null && [ $waited -lt 600 ]; do
        sleep 0.05
        waited=$((waited + 1))
    done
    local took
    took=$(echo "$(date +%s.%N) - $start" | bc)
    if sudo kill -0 "$pid1" 2>/dev/null; then
        echo "  FAIL  still running 30 s after $signal; killing it"
        status=1
        sudo kill -KILL "$pid1"
        sleep 0.5
        return
    fi
    sleep 0.2
    echo "  shutdown took $(echo "$took" | cut -c1-5) s, $(tail -1 "$log")"
    check "container exited 0 after $signal" grep -q '^container-exit=0$' "$log"
}

in_ns() { sudo nsenter --target "$pid1" --pid --mount --net --root --wd "$@"; }

status=0
check() {
    local what=$1; shift
    if "$@" >/dev/null 2>&1; then echo "  ok    $what"; else echo "  FAIL  $what"; status=1; fi
}

echo "== starting systemd-lite as PID 1"
start_container
sleep "$wait_s"

echo "== processes"
in_ns ps -eo pid,ppid,user,args
echo "== listening"
in_ns ss -ltnH 2>/dev/null | awk '{print "  " $4}'

echo "== checks"
check "PID 1 is systemd-lite" in_ns sh -c '[ "$(cat /proc/1/comm)" = systemd-lite ]'
check "cron running"          in_ns pgrep -x cron
check "sshd running"          in_ns pgrep -x sshd
check "sshd listening on 22"  in_ns sh -c 'ss -ltnH | grep -q ":22 "'
check "nginx serving on 80"   in_ns curl -fsS -o /dev/null http://127.0.0.1/
check "no zombies"            in_ns sh -c '! ps -eo stat | grep -q "^Z"'
check "services see the container's environment" \
    in_ns sh -c 'tr "\0" "\n" < /proc/$(pgrep -x cron)/environ | grep -qx E2E_FROM_RUNTIME=hello'
old_sshd=$(in_ns pgrep -x sshd)
in_ns kill -KILL "$old_sshd"
sleep 1
check "sshd restarted after SIGKILL (Restart=on-failure)" \
    in_ns sh -c "p=\$(pgrep -x sshd) && [ \"\$p\" != '$old_sshd' ]"
check "no zombies after the crash" in_ns sh -c '! ps -eo stat | grep -q "^Z"'
check "/dev/log was created"  in_ns test -S /dev/log
check "sshd's syslog messages are logged" grep -Eq '^sshd\[[0-9]+\]: Server listening' "$out"
check "cron's syslog messages are logged" grep -Eq '^cron\[[0-9]+\]: ' "$out"
check "systemd-lite's messages go to stderr" grep -q '^systemd-lite: Started cron.service' "$log"
check "and not to stdout" sh -c "! grep -q '^systemd-lite:' '$out'"

echo "== SIGTERM to PID 1 (what Kubernetes sends)"
stop_container TERM
echo "== errors in log"
grep '^systemd-lite: error:' "$log" | cut -c1-200 | sort | uniq -c
echo "== container stdout (first lines)"
head -15 "$out"

echo "== again, stopped with SIGRTMIN+3 (STOPSIGNAL of systemd images)"
start_container
sleep 3
check "nginx serving on 80" in_ns curl -fsS -o /dev/null http://127.0.0.1/
stop_container RTMIN+3
check "SIGRTMIN+3 was received as such" grep -q 'Received SIGRTMIN+3' "$log"
check "units were stopped, not just killed" grep -q 'Stopped nginx.service' "$log"
exit $status
