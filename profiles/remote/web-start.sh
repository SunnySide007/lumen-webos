#!/bin/sh
# Starts lumen-remote, the phone's door, by hand (docs/specs/remote.md, R4):
#
#   tools/remote.sh web start   (which runs this with tools/tv.sh script)
#
# A door (decision 14): the kill switch is checked here, in sh, so it never
# depends on the binary, and so is what root is about to run: the binary,
# its folder and /var/lib/lumen must be root's and writable by no one else,
# none of them a link (as lumend's and Guard's doors check theirs). Then
# `lumen-remote start` (shell/crates/lumen-remote/src/manage) does the
# rest. It reads web.conf (tools/remote.sh web install wrote it), checks
# that uid and gid 61101, which lumen-remote drops to, are nobody's on the
# TV and that nothing listens on tcp 8443, then rejects tcp 8443 from
# outside the home network with an INPUT rule and starts the server in a
# session of its own. It runs until web-stop.sh, `tools/remote.sh remove`
# or the TV turning off: nothing here lasts past a reboot, and nothing
# starts it at boot. Safe to run twice. busybox sh.

DIR=/var/lib/lumen/remote
BIN=$DIR/lumen-remote
ROOT_UID=0

# Why root should not run what is at $1, or nothing when it may: it must be
# there, not a link, root's, and writable by no one else.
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

if [ -e /var/luna/preferences/lumen_disable ]; then
    echo "web-start: /var/luna/preferences/lumen_disable exists; nothing done" >&2
    exit 1
fi
if [ ! -x $BIN ]; then
    echo "web-start: no $BIN: tools/remote.sh web install first" >&2
    exit 1
fi
for f in /var/lib/lumen $DIR $BIN; do
    why=$(not_roots "$f")
    if [ -n "$why" ]; then
        echo "web-start: $why; nothing done" >&2
        exit 1
    fi
done
if [ ! -f $BIN ]; then
    echo "web-start: $BIN is not a program; nothing done" >&2
    exit 1
fi
exec $BIN start
