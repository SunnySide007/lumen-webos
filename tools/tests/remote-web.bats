#!/usr/bin/env bats
# tools/remote.sh web and profiles/remote/web-*.sh (R4) against a fake
# tools/tv.sh that keeps the TV's files in this test's folder, a fake
# tools/dev.sh whose lumen-remote is a script, and a fake iptables. Nothing
# reaches a TV. What `lumen-remote start` and `stop` do themselves is
# tested in Rust, against a fake TV (shell/crates/lumen-remote/src/manage/
# tests.rs); here are the doors around them.

setup() {
    T="$BATS_TEST_TMPDIR"
    R="$T/tv"
    CALLS="$T/calls"
    : >"$CALLS"
    mkdir -p "$T/bin" "$R/var/lib/lumen" "$R/etc" "$T/ca" "$T/dist"
    echo "root:x:0:0:root:/home/root:/bin/sh" >"$R/etc/passwd"
    echo "root:x:0:" >"$R/etc/group"

    chmod 755 "$R/var/lib/lumen"

    # As in remote.bats: /var/lib/, /var/luna/ and /etc/ moved under $R,
    # root's uid the test's own (FAKE_ROOT_UID: another, for the doors).
    cat >"$T/tv.sh" <<'EOF'
#!/bin/sh
printf '%s|%s\n' "$1" "$2" >>"$CALLS"
on_tv() {
    sed -e "s|\([^\"]\)/var/lib/|\1$R/var/lib/|g" -e "s|^/var/lib/|$R/var/lib/|" \
        -e "s|/var/luna/|$R/var/luna/|g" \
        -e "s|/etc/passwd|$R/etc/passwd|g" -e "s|/etc/group|$R/etc/group|g" \
        -e "s|^ROOT_UID=0\$|ROOT_UID=${FAKE_ROOT_UID:-$(id -u)}|" \
        -e 's/"\$3" != 0/"$3" != '"$(id -u)"'/' -e "s/chown -R 0:0/chown -R $(id -u):$(id -g)/"
}
case $1 in
    run) sh -c "$(printf '%s\n' "$2" | on_tv)" ;;
    script) on_tv <"$2" >"$T/script.sh" && sh "$T/script.sh" </dev/null ;;
    *) exit 3 ;;
esac
EOF
    # lumen-remote: a script that says what the real one would, and for
    # stop does it to this fake TV. FAKE_BIN=fails: a binary that crashes;
    # FAKE_BIN=ignores-term: one that ignores SIGTERM and hangs for 10 s.
    cat >"$T/lumen-remote" <<'EOF'
#!/bin/sh
echo "bin|$*" >>"$CALLS"
echo "parent|$(tr '\0' ' ' <"/proc/$PPID/cmdline")" >>"$CALLS"
case ${FAKE_BIN:-} in
    fails)
        echo "Illegal instruction" >&2
        exit 132
        ;;
    ignores-term)
        trap '' TERM
        i=0
        while [ $i -lt 100 ]; do
            sleep 0.1
            i=$((i + 1))
        done
        echo "bin|woke" >>"$CALLS"
        exit 0
        ;;
esac
case $1 in
    start)
        echo "lumen-remote start: lumen-remote runs (pid 4242), at https://192.168.86.20:8443"
        exit "${FAKE_START_STATUS:-0}"
        ;;
    stop)
        pkill -f "^$D/lumen-remote 300\$" || true
        i=0
        while pgrep -f "^$D/lumen-remote 300\$" >/dev/null && [ $i -lt 50 ]; do
            sleep 0.1
            i=$((i + 1))
        done
        [ ! -f "$T/rules" ] || sed -i '/^REJECT .*tcp dpt:8443\( \|$\)/d' "$T/rules"
        echo "lumen-remote stop: lumen-remote stopped"
        echo "lumen-remote stop: no 8443 rule"
        ;;
    *) exit 2 ;;
esac
EOF
    # make ctl web "builds" both binaries.
    cat >"$T/dev.sh" <<'EOF'
#!/bin/sh
echo "dev|$*" >>"$CALLS"
printf 'lumen-ctl build\n' >"$LUMEN_CTL_BIN"
cp "$T/lumen-remote" "$LUMEN_WEB_BIN"
EOF
    # The INPUT chain as lines in a file, listed as iptables -L -n lists it;
    # the scripts take rules out by their number.
    cat >"$T/bin/iptables" <<'EOF'
#!/bin/sh
echo "iptables $*" >>"$CALLS"
f=$T/rules
touch "$f"
case $1 in
    -L)
        if [ -n "${FAKE_NO_LIST:-}" ]; then
            echo "iptables: can't initialize iptables table \`filter'" >&2
            exit 3
        fi
        n=0
        while IFS= read -r l; do
            n=$((n + 1))
            case " $* " in
                *" --line-numbers "*) echo "$n    $l" ;;
                *) echo "$l" ;;
            esac
        done <"$f"
        ;;
    -D)
        [ $# -eq 3 ] || exit 2
        sed -i "${3}d" "$f"
        ;;
    *) exit 2 ;;
esac
EOF
    # The fake timeouts' box: PROG in the background, the signal $sig
    # after 1 s whatever the seconds asked (the tests check the box, not
    # the clock), and PROG's status.
    cat >"$T/box.sh" <<'EOF'
"$@" &
pid=$!
(
    sleep 1
    kill -s "$sig" "$pid"
) >/dev/null 2>&1 &
watch=$!
wait "$pid"
status=$?
kill "$watch" 2>/dev/null
exit "$status"
EOF
    chmod +x "$T/tv.sh" "$T/dev.sh" "$T/lumen-remote" "$T/bin/"*
    printf 'IP:192.168.86.20\nDNS:lumen-tv.lan\n' >"$T/ca/names"
    echo "the TV's certificate" >"$T/ca/server.crt"
    echo "the TV's key" >"$T/ca/server.key"
    mkdir -p "$T/ui/assets"
    echo "<!doctype html>" >"$T/ui/index.html"
    echo "app" >"$T/ui/assets/app-1a2b.js"
    D="$R/var/lib/lumen/remote"
    export T R D CALLS
    export LUMEN_TV_SH="$T/tv.sh" LUMEN_DEV_SH="$T/dev.sh" LUMEN_CTL_BIN="$T/dist/lumen-ctl"
    export LUMEN_WEB_BIN="$T/dist/lumen-remote" LUMEN_UI_DIST="$T/ui" LUMEN_CA_DIR="$T/ca"
    export LUMEN_REMOTE_OUT="$T/out" LUMEN_REMOTE_KEYDIR="$T/pc/.lumen/remote"
    REMOTE="$BATS_TEST_DIRNAME/../remote.sh"
    PROFILE="$BATS_TEST_DIRNAME/../../profiles/remote"
    ACCEPT="ACCEPT     tcp  --  192.168.86.5  0.0.0.0/0  tcp dpt:8443"
    OTHER_PORT="REJECT     tcp  --  0.0.0.0/0  0.0.0.0/0  tcp dpt:11111 reject-with icmp-port-unreachable"
}

teardown() {
    pkill -f "^$D/lumen-remote " 2>/dev/null || true
}

remote() {
    PATH="$T/bin:$PATH" run "$REMOTE" "$@"
}

# The REJECT lumen-remote start puts in, for a network.
reject() {
    echo "REJECT     tcp  --  !$1  0.0.0.0/0  tcp dpt:8443 reject-with icmp-port-unreachable"
}

# A server as lumen-remote start leaves one, played by sleep under its
# name, so the scripts find it by its command line.
serve() {
    bash -c 'exec -a "$0" sleep 300' "$D/lumen-remote" </dev/null >/dev/null 2>&1 3>&- &
    i=0
    until pgrep -f "^$D/lumen-remote 300\$" >/dev/null; do
        [ $i -lt 50 ] || return 1
        sleep 0.1
        i=$((i + 1))
    done
}

serving() {
    pgrep -f "^$D/lumen-remote " >/dev/null
}

# A file's mode as ls -ldn shows it, as the doors read it.
mode_of() {
    # shellcheck disable=SC2046,SC2012
    set -- $(ls -ldn "$1")
    echo "$1"
}

# busybox's timeout before 1.30, as on the B9: `timeout [-t SECS] [-s SIG]
# PROG ARGS`, and nothing without -t. It logs each run.
old_timeout() {
    cat >"$T/bin/timeout" <<'EOF'
#!/bin/sh
echo "timeout $*" >>"$CALLS"
sig=TERM secs=
while [ $# -gt 0 ]; do
    case $1 in
        -t) secs=$2 && shift 2 ;;
        -s) sig=$2 && shift 2 ;;
        -*) exit 1 ;;
        *) break ;;
    esac
done
[ -n "$secs" ] || exit 1
. "$T/box.sh"
EOF
    chmod +x "$T/bin/timeout"
}

# busybox's from 1.30, and coreutils': `timeout [-s SIG] SECS PROG ARGS`.
new_timeout() {
    cat >"$T/bin/timeout" <<'EOF'
#!/bin/sh
echo "timeout $*" >>"$CALLS"
sig=TERM
while [ $# -gt 0 ]; do
    case $1 in
        -s) sig=$2 && shift 2 ;;
        -*) exit 125 ;;
        *) break ;;
    esac
done
[ $# -gt 1 ] || exit 125
shift
. "$T/box.sh"
EOF
    chmod +x "$T/bin/timeout"
}

# No timeout command: what sh says for one it can't find.
no_timeout() {
    cat >"$T/bin/timeout" <<'EOF'
#!/bin/sh
echo "timeout $*" >>"$CALLS"
echo "sh: timeout: not found" >&2
exit 127
EOF
    chmod +x "$T/bin/timeout"
}

# web stop with a lumen-remote stop that ignores SIGTERM, a server and its
# rule; "$1" is the timeout run expected around the binary.
stop_a_binary_that_ignores_sigterm() {
    serve
    reject 192.168.86.0/24 >"$T/rules"
    started=$(date +%s)
    FAKE_BIN=ignores-term remote web stop
    [ "$status" -eq 0 ]
    # The box held: SIGKILL ended it within seconds, before it woke.
    grep -qx "$1" "$CALLS"
    grep -qx 'bin|stop' "$CALLS"
    ! grep -q '^bin|woke' "$CALLS"
    [ $(($(date +%s) - started)) -lt 8 ]
    [[ "$output" == *"web-stop: lumen-remote stop failed (status "* ]]
    [[ "$output" == *"web-stop: lumen-remote stopped"* ]]
    [[ "$output" == *"web-stop: no 8443 rule"* ]]
    [ ! -s "$T/rules" ]
    ! serving
}

# What tools/remote.sh install leaves, enough for web install.
installed() {
    mkdir -p "$D"
    chmod 700 "$D"
}

web_installed() {
    installed
    remote web install --allow 192.168.86.0/24
    [ "$status" -eq 0 ]
    : >"$CALLS"
}

@test "web install refuses a network that isn't NET/BITS before it runs anything" {
    for bad in "" 192.168.86.0 192.168.86.0/8 192.168.86.0/33 300.1.1.1/24 "1.2.3.4/24;reboot"; do
        remote web install --allow "$bad"
        [ "$status" -eq 1 ]
    done
    remote web install
    [ "$status" -eq 1 ]
    [ ! -s "$CALLS" ]
}

@test "web install needs the authority's certificate and the built page" {
    installed
    rm "$T/ca/server.key"
    remote web install --allow 192.168.86.0/24
    [ "$status" -eq 1 ]
    [[ "$output" == *"ca.sh init"* ]]
    echo "the TV's key" >"$T/ca/server.key"
    rm "$T/ui/index.html"
    remote web install --allow 192.168.86.0/24
    [ "$status" -eq 1 ]
    [[ "$output" == *"npm run build"* ]]
    [ ! -s "$CALLS" ]
}

@test "web install needs tools/remote.sh install first" {
    remote web install --allow 192.168.86.0/24
    [ "$status" -eq 1 ]
    [[ "$output" == *"tools/remote.sh install first"* ]]
    [ ! -e "$D" ]
}

@test "web install copies the binaries, the key and the page, checked, and writes web.conf" {
    installed
    remote web install --allow 192.168.86.0/24
    [ "$status" -eq 0 ]
    grep -qx 'dev|make ctl web' "$CALLS"
    cmp "$LUMEN_CTL_BIN" "$D/lumen-ctl"
    cmp "$LUMEN_WEB_BIN" "$D/lumen-remote"
    cmp "$T/ca/server.crt" "$D/tls/server.crt"
    cmp "$T/ca/server.key" "$D/tls/server.key"
    [ "$(stat -c %a "$D/lumen-remote")" = 700 ]
    [ "$(stat -c %a "$D/tls")" = 700 ]
    [ "$(stat -c %a "$D/tls/server.key")" = 600 ]
    [ "$(stat -c %a "$D/tls/server.crt")" = 644 ]
    cmp "$T/ui/assets/app-1a2b.js" "$D/web/assets/app-1a2b.js"
    [ "$(stat -c %a "$D/web/index.html")" = 644 ]
    [ ! -e "$D/web.tar" ] && [ ! -e "$D/web.new" ] && [ ! -e "$D/web.old" ]
    [ "$(head -n 1 "$D/web.conf")" = "# Written by tools/remote.sh web install; lumen-remote start reads it." ]
    [ "$(grep -v '^#' "$D/web.conf")" = "listen 192.168.86.20:8443
allow 192.168.86.0/24
name 192.168.86.20
name lumen-tv.lan" ]
    # The authority's key never goes.
    [ -z "$(grep -r 'lumen-ca' "$D" 2>/dev/null)" ]
    [[ "$output" == *"files"* ]]
}

@test "a second web install replaces the page whole" {
    web_installed
    rm "$T/ui/assets/app-1a2b.js"
    echo "app 2" >"$T/ui/assets/app-3c4d.js"
    remote web install --allow 192.168.86.0/24
    [ "$status" -eq 0 ]
    [ ! -e "$D/web/assets/app-1a2b.js" ]
    [ -f "$D/web/assets/app-3c4d.js" ]
}

@test "web start checks the kill switch in sh, and runs nothing" {
    web_installed
    mkdir -p "$R/var/luna/preferences"
    touch "$R/var/luna/preferences/lumen_disable"
    remote web start
    [ "$status" -eq 1 ]
    [[ "$output" == *"web-start: $R/var/luna/preferences/lumen_disable exists; nothing done"* ]]
    ! grep -q '^bin|' "$CALLS"
    ! grep -q '^iptables' "$CALLS"
}

@test "web start needs web install" {
    installed
    remote web start
    [ "$status" -eq 1 ]
    [[ "$output" == *"no $D/lumen-remote: tools/remote.sh web install first"* ]]
}

@test "web start runs nothing from a folder or binary others may change, and says why" {
    web_installed
    for f in "$R/var/lib/lumen" "$D" "$D/lumen-remote"; do
        for who in g o; do
            chmod "$who+w" "$f"
            remote web start
            [ "$status" -eq 1 ]
            [ "$output" = "web-start: $f is writable by others ($(mode_of "$f")); nothing done" ]
            chmod "$who-w" "$f"
        done
    done
    FAKE_ROOT_UID=99999 remote web start
    [ "$status" -eq 1 ]
    [ "$output" = "web-start: $R/var/lib/lumen is owned by uid $(id -u), not root; nothing done" ]
    ! grep -q '^bin|' "$CALLS"
    remote web start
    [ "$status" -eq 0 ]
}

@test "web start runs no link and nothing that isn't a program" {
    web_installed
    mv "$D/lumen-remote" "$T/real"
    ln -s "$T/real" "$D/lumen-remote"
    remote web start
    [ "$status" -eq 1 ]
    [ "$output" = "web-start: $D/lumen-remote is a link; nothing done" ]
    rm "$D/lumen-remote"
    mkdir -m 700 "$D/lumen-remote"
    remote web start
    [ "$status" -eq 1 ]
    [ "$output" = "web-start: $D/lumen-remote is not a program; nothing done" ]
    rmdir "$D/lumen-remote"
    mv "$T/real" "$D/lumen-remote"
    mv "$D" "$T/remote"
    ln -s "$T/remote" "$D"
    remote web start
    [ "$status" -eq 1 ]
    [ "$output" = "web-start: $D is a link; nothing done" ]
    ! grep -q '^bin|' "$CALLS"
}

@test "web start becomes lumen-remote start, whose status is web start's" {
    web_installed
    remote web start
    [ "$status" -eq 0 ]
    [ "$output" = "lumen-remote start: lumen-remote runs (pid 4242), at https://192.168.86.20:8443" ]
    grep -qx 'bin|start' "$CALLS"
    # exec: the binary took the door's place, so its parent is not the
    # shell that ran the door.
    grep -q '^parent|' "$CALLS"
    ! grep -q '^parent|.*script\.sh' "$CALLS"
    FAKE_START_STATUS=1 remote web start
    [ "$status" -eq 1 ]
    # The door's last line, and nothing after it.
    [ "$(grep -v '^#' "$PROFILE/web-start.sh" | grep -v '^$' | tail -n 1)" = 'exec $BIN start' ]
}

@test "web stop asks lumen-remote stop first, then does its own steps, which find nothing left" {
    web_installed
    serve
    printf '%s\n' "$ACCEPT" "$(reject 192.168.86.0/24)" >"$T/rules"
    remote web stop
    [ "$status" -eq 0 ]
    [ "${lines[0]}" = "lumen-remote stop: lumen-remote stopped" ]
    [ "${lines[1]}" = "lumen-remote stop: no 8443 rule" ]
    [ "${lines[2]}" = "web-stop: lumen-remote was not running" ]
    [ "${lines[3]}" = "web-stop: no 8443 rule" ]
    [ "${#lines[@]}" -eq 4 ]
    # The binary first, then web-stop.sh's own look at the rules.
    [ "$(grep -v '^script|\|^parent|' "$CALLS" | head -n 2)" = "bin|stop
iptables -L INPUT -n --line-numbers" ]
    [ "$(cat "$T/rules")" = "$ACCEPT" ]
    ! serving
}

@test "web stop alone stops lumen-remote and takes its rule out when the binary is gone" {
    web_installed
    serve
    printf '%s\n' "$ACCEPT" "$(reject 192.168.86.0/24)" "$(reject 10.0.0.0/8)" >"$T/rules"
    mv "$D/lumen-remote" "$T/aside"
    remote web stop
    [ "$status" -eq 0 ]
    ! grep -q '^bin|' "$CALLS"
    [[ "$output" == *"web-stop: no $D/lumen-remote; web-stop.sh does it alone"* ]]
    [[ "$output" == *"web-stop: lumen-remote stopped"* ]]
    [[ "$output" == *"web-stop: no 8443 rule"* ]]
    [ "$(cat "$T/rules")" = "$ACCEPT" ]
    ! serving
}

@test "web stop does it all itself when lumen-remote stop fails" {
    web_installed
    serve
    reject 192.168.86.0/24 >"$T/rules"
    FAKE_BIN=fails remote web stop
    [ "$status" -eq 0 ]
    grep -qx 'bin|stop' "$CALLS"
    [[ "$output" == *"web-stop: lumen-remote stop failed (status 132); web-stop.sh does it"* ]]
    [[ "$output" == *"web-stop: lumen-remote stopped"* ]]
    [[ "$output" == *"web-stop: no 8443 rule"* ]]
    [ ! -s "$T/rules" ]
    ! serving

    # And when the file there is no program at all.
    serve
    reject 192.168.86.0/24 >"$T/rules"
    printf '\177ELF\001\001\001 not a program\n' >"$D/lumen-remote"
    remote web stop
    [ "$status" -eq 0 ]
    [[ "$output" == *"web-stop: lumen-remote stop failed (status "* ]]
    [[ "$output" == *"web-stop: lumen-remote stopped"* ]]
    [ ! -s "$T/rules" ]
    ! serving
}

@test "busybox's old timeout ends a lumen-remote stop that ignores SIGTERM with SIGKILL" {
    web_installed
    old_timeout
    stop_a_binary_that_ignores_sigterm "timeout -s KILL -t 20 $D/lumen-remote stop"
}

@test "a newer timeout ends a lumen-remote stop that ignores SIGTERM with SIGKILL" {
    web_installed
    new_timeout
    stop_a_binary_that_ignores_sigterm "timeout -s KILL 20 $D/lumen-remote stop"
}

@test "without a timeout command web stop asks no binary, and does it alone" {
    web_installed
    no_timeout
    serve
    reject 192.168.86.0/24 >"$T/rules"
    FAKE_BIN=ignores-term remote web stop
    [ "$status" -eq 0 ]
    ! grep -q '^bin|' "$CALLS"
    [[ "$output" == *"web-stop: no timeout command, so lumen-remote stop is not asked; web-stop.sh does it alone"* ]]
    [[ "$output" == *"web-stop: lumen-remote stopped"* ]]
    [[ "$output" == *"web-stop: no 8443 rule"* ]]
    [ ! -s "$T/rules" ]
    ! serving
}

# web stop with a server and its rule, a binary it must not ask, and "$1"
# what it says why: the undo is web-stop.sh's alone.
stop_without_asking() {
    serve
    reject 192.168.86.0/24 >"$T/rules"
    remote web stop
    [ "$status" -eq 0 ]
    ! grep -q '^bin|' "$CALLS"
    [[ "$output" == *"web-stop: $1; web-stop.sh does it alone"* ]]
    [[ "$output" == *"web-stop: lumen-remote stopped"* ]]
    [[ "$output" == *"web-stop: no 8443 rule"* ]]
    [ ! -s "$T/rules" ]
    ! serving
}

@test "web stop asks no binary that isn't root's alone, and still does the undo" {
    web_installed
    chmod g+w "$D/lumen-remote"
    stop_without_asking "$D/lumen-remote is writable by others ($(mode_of "$D/lumen-remote")), so lumen-remote stop is not asked"
    chmod g-w "$D/lumen-remote"
    chmod o+w "$D"
    stop_without_asking "$D is writable by others ($(mode_of "$D")), so lumen-remote stop is not asked"
    chmod o-w "$D"
    export FAKE_ROOT_UID=99999
    stop_without_asking "$R/var/lib/lumen is owned by uid $(id -u), not root, so lumen-remote stop is not asked"
    unset FAKE_ROOT_UID
    mv "$D/lumen-remote" "$T/real"
    ln -s "$T/real" "$D/lumen-remote"
    stop_without_asking "$D/lumen-remote is a link, so lumen-remote stop is not asked"
    rm "$D/lumen-remote"
    mkdir -m 700 "$D/lumen-remote"
    stop_without_asking "$D/lumen-remote is not a program, so it is not asked"
}

@test "web status says so when it cannot list INPUT" {
    installed
    reject 192.168.86.0/24 >"$T/rules"
    remote web status
    [[ "$output" == *"8443 rule: in place"* ]]
    FAKE_NO_LIST=1 remote web status
    [[ "$output" == *"8443 rule: FAILED to list INPUT"* ]]
    [[ "$output" != *"8443 rule: none"* ]]
}

@test "web stop fails when it cannot list INPUT, and gives no all-clear" {
    installed
    reject 192.168.86.0/24 >"$T/rules"
    FAKE_NO_LIST=1 remote web stop
    [ "$status" -eq 1 ]
    [[ "$output" == *"web-stop: FAILED to list INPUT"* ]]
    [[ "$output" != *"no 8443 rule"* ]]
}

@test "web stop takes out a rule for any network on 8443, and no other" {
    installed
    printf '%s\n' "$OTHER_PORT" "$(reject 10.0.0.0/8)" >"$T/rules"
    remote web stop
    [ "$status" -eq 0 ]
    [ "$(cat "$T/rules")" = "$OTHER_PORT" ]
}

@test "web status sees the server and its rule; web stop is safe twice" {
    web_installed
    serve
    reject 192.168.86.0/24 >"$T/rules"
    remote web status
    [ "$status" -eq 0 ]
    [[ "$output" == *"lumen-remote: running, pid"* ]]
    [[ "$output" == *"8443 rule: in place"* ]]
    remote web stop
    [ "$status" -eq 0 ]
    remote web status
    [[ "$output" == *"lumen-remote: not running"* ]]
    [[ "$output" == *"8443 rule: none"* ]]
    remote web stop
    [ "$status" -eq 0 ]
    [[ "$output" == *"web-stop: lumen-remote was not running"* ]]
    [[ "$output" == *"web-stop: no 8443 rule"* ]]
}

@test "web stop and remove leave another rule on 8443" {
    web_installed
    printf '%s\n' "$ACCEPT" "$(reject 10.0.0.0/8)" >"$T/rules"
    remote web stop
    [ "$status" -eq 0 ]
    [ "$(cat "$T/rules")" = "$ACCEPT" ]
    remote web status
    [[ "$output" == *"8443 rule: none"* ]]
    remote remove
    [ "$status" -eq 0 ]
    [ "$(cat "$T/rules")" = "$ACCEPT" ]
}

@test "remove stops lumen-remote, takes out its rule and deletes what web install copied" {
    web_installed
    serve
    reject 192.168.86.0/24 >"$T/rules"
    remote remove
    [ "$status" -eq 0 ]
    [[ "$output" == *"stopped lumen-remote"* ]]
    [ ! -s "$T/rules" ]
    [ ! -e "$D" ]
    sleep 1
    ! serving
}

@test "web takes only its own subcommands" {
    remote web frobnicate
    [ "$status" -eq 1 ]
    remote web start now
    [ "$status" -eq 1 ]
    [ ! -s "$CALLS" ]
}
