#!/bin/sh
# Starts lumen-remote, the phone's door, by hand (docs/specs/remote.md, R4):
#
#   tools/remote.sh web start   (which runs this with tools/tv.sh script)
#
# A door (decision 14): the kill switch is checked here, in sh, so it never
# depends on the binary; then `lumen-remote start`
# (shell/crates/lumen-remote/src/manage) does the rest. It reads web.conf
# (tools/remote.sh web install wrote it), checks that uid and gid 61101,
# which lumen-remote drops to, are nobody's on the TV and that nothing
# listens on tcp 8443, then rejects tcp 8443 from outside the home network
# with an INPUT rule and starts the server in a session of its own. It
# runs until web-stop.sh, `tools/remote.sh remove` or the TV turning off:
# nothing here lasts past a reboot, and nothing starts it at boot. Safe to
# run twice. busybox sh.

BIN=/var/lib/lumen/remote/lumen-remote

if [ -e /var/luna/preferences/lumen_disable ]; then
    echo "web-start: /var/luna/preferences/lumen_disable exists; nothing done" >&2
    exit 1
fi
if [ ! -x $BIN ]; then
    echo "web-start: no $BIN: tools/remote.sh web install first" >&2
    exit 1
fi
exec $BIN start
