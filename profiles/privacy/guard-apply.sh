#!/bin/sh
# Lumen Guard, started by hand (docs/specs/privacy.md, "Lumen Guard"):
#
#   tools/guard.sh push
#   tools/tv.sh script profiles/privacy/guard-apply.sh
#
# Runs the door, from the copy tools/guard.sh push left in
# /var/lib/lumen/guard/boot-hook, which starts the supervisor
# (`lumen-guard supervise`) from the binary beside it; it runs that copy
# only if it, Guard's folder and /var/lib/lumen are root's, writable by no
# one else and not links, as the door checks the binary. That copy is not in
# init.d, so a reboot undoes everything; guard-undo.sh does without one. It
# follows the supervisor's log (/var/lib/lumen/log/lumen-guard.log) until the
# start-up ends, at most about five minutes, then prints it,
# /etc/resolv.conf, the mount over connman's copy, the nat rules and Guard's
# status file. Exit status 0 means the TV's DNS goes through Guard. A
# supervisor with no safe log folder (it says why) starts Guard unlogged, so
# there is nothing to follow: exit status 1, and tools/guard.sh status after
# five minutes. It starts nothing while a supervisor runs (it says whether
# that one has put Guard in place, the mount and both nat rules, or is still
# starting), nor beside a Guard
# that runs with no supervisor (an old hook's, or one whose supervisor
# died), which guard-undo.sh takes down first. Safe to run twice. busybox sh.

DIR=/var/lib/lumen/guard
LOG=/var/lib/lumen/log/lumen-guard.log
SUPERVISOR=$DIR/supervisor.pid
PIDFILE=$DIR/lumen-guard.pid
OURS=$DIR/resolv.conf
RESOLV=/var/lib/misc/resolv.conf
LISTEN=127.0.0.2:53
ROOT_UID=0

if [ -e /var/luna/preferences/lumen_disable ]; then
    echo "guard: /var/luna/preferences/lumen_disable exists; nothing done"
    exit 1
fi
for f in "$DIR/boot-hook" "$DIR/lumen-guard" "$DIR/rules/allowlist.txt"; do
    if [ ! -f "$f" ]; then
        echo "guard: no $f; run tools/guard.sh push first"
        exit 1
    fi
done

# The file's inode, or nothing.
inode() {
    # shellcheck disable=SC2046,SC2012
    set -- $(ls -id "$1" 2>/dev/null)
    echo "${1:-}"
}

# Whether process $1 is root's: an app can take a stale pid and copy a
# command line, but it can't run as root.
roots() {
    # shellcheck disable=SC2046,SC2012 # ls -ldn's mode and owner, as words
    set -- $(ls -ldn "/proc/$1" 2>/dev/null)
    [ "${3:-}" = "$ROOT_UID" ]
}

# The pid in file $1, if it names a running process of root's whose command
# line has $2. The files outlive a reboot, so a pid may belong to anything.
named() {
    p=$(cat "$1" 2>/dev/null) || return 1
    case $p in '' | *[!0-9]*) return 1 ;; esac
    roots "$p" || return 1
    tr '\0' ' ' 2>/dev/null <"/proc/$p/cmdline" | grep -q "$2" || return 1
    echo "$p"
}

# Guard is in place: its resolv.conf shows at connman's path, and both nat
# rules are in, which the supervisor adds last, after its check through
# Guard (the mount alone shows while that check still waits).
in_place() {
    # shellcheck disable=SC3013 # busybox's test has -ef
    [ "$RESOLV" -ef "$OURS" ] || return 1
    n=$(iptables -t nat -S OUTPUT 2>/dev/null | grep -c -- "--to-destination $LISTEN\$")
    [ "${n:-0}" -ge 2 ]
}

# Why root shouldn't run what is at $1, or nothing: it must be there, not a
# link, root's and writable by no one else (the door's own checks).
unsafe_path() {
    if [ ! -e "$1" ] || [ -L "$1" ]; then
        echo "no $1, or a link"
        return
    fi
    # shellcheck disable=SC2046,SC2012 # ls -ldn's mode and owner, as words
    set -- "$1" $(ls -ldn "$1")
    case $2 in
        ?????[!w]??[!w]*) ;;
        *)
            echo "$1 is writable by others ($2)"
            return
            ;;
    esac
    [ "$4" = "$ROOT_UID" ] || echo "$1 is owned by uid $4, not root"
}

outcome=
if p=$(named "$SUPERVISOR" "lumen-guard supervise"); then
    # A second one would only refuse: say how this one is doing.
    if in_place; then
        echo "guard: the supervisor already runs (pid $p); nothing done"
        outcome=on
    else
        echo "guard: the supervisor (pid $p) is still starting: Guard is not in place yet; nothing done"
        outcome=starting
    fi
elif g=$(named "$PIDFILE" "lumen-guard --listen $LISTEN"); then
    # The supervisor would leave it alone and do nothing; so does this.
    echo "guard: Guard (pid $g) runs with no supervisor; tools/guard.sh remove or guard-undo.sh first"
    outcome=alone
else
    # Root runs the pushed door only as the door runs the binary: from
    # folders and a file that are root's alone.
    for f in /var/lib/lumen "$DIR" "$DIR/boot-hook"; do
        why=$(unsafe_path "$f")
        if [ -n "$why" ]; then
            echo "guard: $why; nothing run"
            exit 1
        fi
    done
    # The supervisor moves its last log to $LOG.1 and makes $LOG anew in its
    # first moments, after the door has returned: only a $LOG that is not
    # the file there before is this run's.
    was=$(inode "$LOG")
    sh "$DIR/boot-hook"
    i=0
    now=$(inode "$LOG")
    while { [ -z "$now" ] || [ "$now" = "$was" ]; } && [ "$i" -lt 10 ]; do
        sleep 1
        i=$((i + 1))
        now=$(inode "$LOG")
    done
    if [ -z "$now" ] || [ "$now" = "$was" ]; then
        echo "guard: no log from this run; tools/guard.sh status in five minutes says whether Guard runs"
        ls -ld /var/lib/lumen /var/lib/lumen/log 2>&1
        exit 1
    fi
    i=0
    outcome=starting
    while [ "$i" -lt 330 ]; do
        case $(cat "$LOG") in
            *"goes through Guard"*) outcome=on; break ;;
            *"fail open"* | *"nothing done"*) outcome=off; break ;;
        esac
        sleep 1
        i=$((i + 1))
    done
    cat "$LOG"
fi

echo "/etc/resolv.conf:"
cat /etc/resolv.conf
mount | grep resolv || echo "no mount over resolv.conf"
iptables -t nat -L OUTPUT -n -v
[ -f "$DIR/status" ] && cat "$DIR/status"
case $outcome in
    on) echo "guard: running; guard-undo.sh or a reboot undoes it" ;;
    off) echo "guard: not running; resolv.conf is connman's, no nat rules"; exit 1 ;;
    alone) echo "guard: not started; a Guard with no supervisor runs"; exit 1 ;;
    *) echo "guard: still starting; tools/guard.sh status says when Guard is in place, and $LOG how"; exit 1 ;;
esac
