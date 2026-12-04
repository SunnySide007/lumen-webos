#!/bin/sh
# Stops lumen-remote and takes out its INPUT rule (docs/specs/remote.md,
# R4), which leaves the TV as it was before web-start.sh:
#
#   tools/remote.sh web stop    (which runs this with tools/tv.sh script)
#
# It asks `lumen-remote stop` first, time-boxed, when the binary is there
# and root's alone. Then, whatever that did, it does the same itself:
# SIGTERM to every lumen-remote server, SIGKILL after 5 s, and every
# REJECT on tcp 8443 out. So it is enough alone with a binary that is
# broken, hangs, is gone or isn't root's alone, and it can be run by hand
# from Homebrew Channel's failsafe telnet
# (decision 14). Its lumen-ctl ends with it, as its link closes. Paired
# phones stay paired (devices.json); they reach nothing until lumen-remote
# runs again. Safe to run twice. busybox sh.

DIR=/var/lib/lumen/remote
BIN=$DIR/lumen-remote
PORT=8443
ROOT_UID=0

# Why root should not run what is at $1, or nothing when it may: it must be
# there, not a link, root's, and writable by no one else (as web-start.sh).
not_roots() {
    if [ -L "$1" ]; then
        echo "$1 is a link"
    elif [ ! -e "$1" ]; then
        echo "no $1"
    else
        # shellcheck disable=SC2046,SC2012 # ls -ldn's mode and owner, as words
        set -- "$1" $(ls -ldn "$1")
        case $2 in
            ?????[!w]??[!w]*) [ "$4" = "$ROOT_UID" ] || echo "$1 is owned by uid $4, not root" ;;
            *) echo "$1 is writable by others ($2)" ;;
        esac
    fi
}

# The binary's stop, at most 20 s, then SIGKILL, which no binary can
# ignore: busybox before 1.30 (the B9's) takes `timeout -s SIG -t
# SECONDS`, later ones and coreutils `timeout -s SIG SECONDS`. It is not
# asked when root shouldn't run it (web-start.sh's check), nor without a
# timeout command, since a hang would hold the undo.
binary_stop() {
    if [ ! -x $BIN ]; then
        echo "web-stop: no $BIN; web-stop.sh does it alone"
        return 0
    fi
    for f in /var/lib/lumen $DIR $BIN; do
        why=$(not_roots "$f")
        if [ -n "$why" ]; then
            echo "web-stop: $why, so lumen-remote stop is not asked; web-stop.sh does it alone" >&2
            return 0
        fi
    done
    if [ ! -f $BIN ]; then
        echo "web-stop: $BIN is not a program, so it is not asked; web-stop.sh does it alone" >&2
        return 0
    fi
    if timeout -s KILL -t 1 true 2>/dev/null; then
        set -- timeout -s KILL -t 20
    elif timeout -s KILL 1 true 2>/dev/null; then
        set -- timeout -s KILL 20
    else
        echo "web-stop: no timeout command, so lumen-remote stop is not asked; web-stop.sh does it alone"
        return 0
    fi
    "$@" $BIN stop </dev/null ||
        echo "web-stop: lumen-remote stop failed (status $?); web-stop.sh does it"
}

binary_stop

pids() {
    for p in /proc/[0-9]*; do
        if tr '\0' ' ' 2>/dev/null <"$p/cmdline" | grep -q "^$DIR/lumen-remote "; then
            echo "${p#/proc/}"
        fi
    done
}

list=$(pids)
if [ -n "$list" ]; then
    # shellcheck disable=SC2086
    kill $list 2>/dev/null
    i=0
    while [ -n "$(pids)" ] && [ $i -lt 5 ]; do
        sleep 1
        i=$((i + 1))
    done
    list=$(pids)
    # shellcheck disable=SC2086
    [ -z "$list" ] || kill -9 $list 2>/dev/null
    echo "web-stop: lumen-remote stopped"
else
    echo "web-stop: lumen-remote was not running"
fi

# Every REJECT on the port, by its number, whatever network it names (the
# home network may have changed since); any other rule on it isn't ours.
n=0
while [ $n -lt 10 ]; do
    num=$(iptables -L INPUT -n --line-numbers | grep -E "^[0-9]+ +REJECT .*tcp dpt:$PORT( |\$)" | head -n 1 | cut -d' ' -f1)
    [ -n "$num" ] || break
    iptables -D INPUT "$num" || break
    n=$((n + 1))
done
# A list that can't be read is no all-clear.
rules=$(iptables -L INPUT -n) || {
    echo "web-stop: FAILED to list INPUT" >&2
    exit 1
}
if printf '%s\n' "$rules" | grep -Eq "^REJECT .*tcp dpt:$PORT( |\$)"; then
    echo "web-stop: FAILED to take out the $PORT rule" >&2
    exit 1
fi
echo "web-stop: no $PORT rule"
