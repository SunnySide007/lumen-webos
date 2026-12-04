#!/usr/bin/env bats
# Lumen Guard's boot hook (profiles/privacy/lumen-guard), guard-apply.sh and
# guard-undo.sh against a fake lumen-guard, iptables, mount, umount and sleep,
# and tools/guard.sh against a fake tools/tv.sh that keeps the TV's files in
# this test's folder. Nothing reaches a TV.

PROFILES="$BATS_TEST_DIRNAME/../../profiles/privacy"
# The rules for an upstream of 192.0.2.1, as the hook adds them.
UDP_RULE='-p udp --dport 53 ! -o lo ! -d 192.0.2.1 -m dscp ! --dscp 7 -j DNAT --to-destination 127.0.0.2:53'
TCP_RULE='-p tcp --dport 53 ! -o lo ! -d 192.0.2.1 -m dscp ! --dscp 7 -j DNAT --to-destination 127.0.0.2:53'
CONNMAN='nameserver 127.0.0.1'
OURS='# Lumen Guard
nameserver 127.0.0.2
nameserver 127.0.0.1'

setup() {
    T="$BATS_TEST_TMPDIR"
    CALLS="$T/calls"
    REAL_SLEEP=$(command -v sleep)
    export T CALLS REAL_SLEEP
    : >"$CALLS"
    mkdir -p "$T/bin" "$T/tmp" "$T/guard/rules" "$T/connman" "$T/misc" "$T/etc" "$T/mstack"
    # /var/lib/lumen as on the TV: root's, writable by no one else.
    mkdir -m 755 "$T/lumen"

    # The scripts with every TV path moved into this test's folder.
    for f in lumen-guard guard-apply.sh guard-undo.sh; do
        sed -e "s|/var/luna/preferences/lumen_disable|$T/lumen_disable|g" \
            -e "s|/var/lib/lumen/log|$T/lumen/log|g" \
            -e "s|^ROOT_UID=0\$|ROOT_UID=$(id -u)|" \
            -e "s|/var/lib/lumen/guard|$T/guard|g" \
            -e "s|/var/lib/connman|$T/connman|g" \
            -e "s|/var/lib/misc/resolv.conf|$T/misc/resolv.conf|g" \
            -e "s|/etc/resolv.conf|$T/etc/resolv.conf|g" \
            -e "s|/proc/mounts|$T/mounts|g" \
            "$PROFILES/$f" >"$T/$f"
    done
    cp "$T/lumen-guard" "$T/guard/boot-hook"
    : >"$T/guard/rules/allowlist.txt"
    # connman's resolv.conf, and /etc/resolv.conf linked to it as on the TV.
    echo "$CONNMAN" >"$T/misc/resolv.conf"
    ln -s "$T/misc/resolv.conf" "$T/etc/resolv.conf"
    : >"$T/mounts"

    # iptables keeps the nat rules, one spec per line, in $T/nat.
    cat >"$T/bin/iptables" <<'EOF'
#!/bin/sh
echo "iptables $*" >>"$CALLS"
touch "$T/nat"
case "$*" in
    "-t nat -A OUTPUT "*)
        [ -z "${FAKE_ADD_FAILS:-}" ] || exit 1
        echo "${*#-t nat -A OUTPUT }" >>"$T/nat" ;;
    "-t nat -D OUTPUT "*)
        spec=${*#-t nat -D OUTPUT }
        case $spec in
            *[!0-9]*)
                [ -z "${FAKE_DELETE_BY_SPEC_FAILS:-}" ] || exit 1
                grep -qxF -- "$spec" "$T/nat" || exit 1
                awk -v s="$spec" '!done && $0 == s { done = 1; next } { print }' "$T/nat" >"$T/nat.new" ;;
            *)
                [ "$spec" -ge 1 ] && [ "$spec" -le "$(wc -l <"$T/nat")" ] || exit 1
                awk -v n="$spec" 'NR != n' "$T/nat" >"$T/nat.new" ;;
        esac
        mv "$T/nat.new" "$T/nat" ;;
    "-t nat -S OUTPUT")
        echo "-P OUTPUT ACCEPT"
        sed 's/^/-A OUTPUT /' "$T/nat" ;;
    "-t nat -L"*)
        echo "Chain OUTPUT (policy ACCEPT)"
        sed 's/^-p \([a-z]*\).*--to-destination \(.*\)$/DNAT \1 -- 0.0.0.0\/0 0.0.0.0\/0 \1 dpt:53 DSCP match !0x07 to:\2/' "$T/nat" |
            if [ "${*%--line-numbers}" != "$*" ]; then awk '{ print NR, $0 }'; else cat; fi ;;
esac
EOF
    # lumen-guard: runs until SIGTERM. --probe answers unless told not to;
    # a probe for a name takes its turn's line from $T/named, where `miss`
    # means no answer.
    cat >"$T/guard/lumen-guard" <<'EOF'
#!/bin/sh
echo "guard $*" >>"$CALLS"
if [ "$1" = --probe ]; then
    [ -z "${FAKE_PROBE_FAILS:-}${FAKE_GUARD_DIES:-}" ] || exit 1
    if [ "${3:-}" = --name ]; then
        n=$(grep -c -- '^guard --probe .* --name ' "$CALLS")
        [ "$(sed -n "${n}p" "$T/named" 2>/dev/null)" != miss ] || exit 1
    fi
    exit 0
fi
[ -z "${FAKE_GUARD_DIES:-}" ] || exit 1
trap 'echo "guard stopped" >>"$CALLS"; exit 0' TERM
# `wait` returns as soon as SIGTERM comes, so the trap runs at once.
while :; do "$REAL_SLEEP" 0.2 & wait $!; done
EOF
    # mount --bind: the source is hard-linked in place of the target, so the
    # two are one file as through a bind mount, and the target's file goes on
    # a stack for umount to put back. /proc/mounts gets a line unless told not.
    # With no arguments it lists the mounts.
    cat >"$T/bin/mount" <<'EOF'
#!/bin/sh
if [ $# -eq 0 ]; then
    cat "$T/mounts"
    exit 0
fi
echo "mount $*" >>"$CALLS"
if [ "$1" = -o ] && [ "$2" = remount,bind,ro ]; then
    [ -z "${FAKE_REMOUNT_FAILS:-}" ] || exit 1
    grep -q " $4 " "$T/mounts" || exit 1
    sed "s| $4 ext4 rw | $4 ext4 ro |" "$T/mounts" >"$T/mounts.new"
    mv "$T/mounts.new" "$T/mounts"
    exit 0
fi
[ "$1" = --bind ] && [ -z "${FAKE_MOUNT_FAILS:-}" ] || exit 1
n=$(ls "$T/mstack" | wc -l)
ln -f "$3" "$T/mstack/$n"
ln -f "$2" "$3"
[ -n "${FAKE_MOUNT_UNLISTED:-}" ] || echo "/dev/fake $3 ext4 rw 0 0" >>"$T/mounts"
EOF
    cat >"$T/bin/umount" <<'EOF'
#!/bin/sh
echo "umount $*" >>"$CALLS"
[ -z "${FAKE_UMOUNT_FAILS:-}" ] || exit 1
last=$(ls "$T/mstack" | sort -n | tail -n 1)
if [ -z "$last" ]; then
    echo "umount: $1: not mounted" >&2
    exit 1
fi
# A copy over a copy is one file with the one under it: mv won't, so rm first.
rm -f "$1"
mv "$T/mstack/$last" "$1"
awk -v m=" $1 " 'index($0, m) { k = NR } { l[NR] = $0 } END { for (i = 1; i <= NR; i++) if (i != k) print l[i] }' \
    "$T/mounts" >"$T/mounts.new"
mv "$T/mounts.new" "$T/mounts"
EOF
    printf '#!/bin/sh\nexec "$REAL_SLEEP" 0.01\n' >"$T/bin/sleep"
    printf '#!/bin/sh\necho "initctl $*" >>"$CALLS"\n' >"$T/bin/initctl"
    chmod +x "$T/bin/"* "$T/guard/lumen-guard"
}

teardown() {
    p=$(cat "$T/guard/lumen-guard.pid" 2>/dev/null) && kill "$p" 2>/dev/null
    # A hook still watching Guard fails open and removes the pid file. A
    # second run moves the first one's log, which it goes on writing.
    if grep -qs 'Guard started' "$T/lumen/log/lumen-guard.log" "$T/lumen/log/lumen-guard.log.1"; then
        for _ in $(seq 40); do
            [ -e "$T/guard/lumen-guard.pid" ] || break
            sleep 0.05
        done
    fi
    true
}

# Fails if the command succeeds: a bare `!` never fails a bats test.
not() {
    if "$@"; then
        echo "should have failed: $*"
        return 1
    fi
}

# The number of the first or last line in $CALLS that matches.
first() {
    grep -n -- "$1" "$CALLS" | head -n 1 | cut -d: -f1
}
last() {
    grep -n -- "$1" "$CALLS" | tail -n 1 | cut -d: -f1
}

# Two saved connman services; the newer one's first nameserver wins.
connman() {
    mkdir -p "$T/connman/wifi_old_managed_psk" "$T/connman/wifi_new_managed_psk"
    printf '[wifi_old]\nNameservers=192.0.2.9;\n' >"$T/connman/wifi_old_managed_psk/settings"
    touch -d '2026-01-01 00:00' "$T/connman/wifi_old_managed_psk/settings"
    printf '[wifi_new]\nName=home\nNameservers=192.0.2.1;192.0.2.2;\n' >"$T/connman/wifi_new_managed_psk/settings"
}

# FD 3 closed: what the hook leaves running must not hold bats' output open.
run_hook() {
    PATH="$T/bin:$PATH" run sh "$T/lumen-guard" 3>&-
}

# The hook works in the background; wait for a line in its log.
wait_for() {
    for _ in $(seq 200); do
        grep -q -- "$1" "$T/lumen/log/lumen-guard.log" 2>/dev/null && return 0
        sleep 0.05
    done
    echo "never logged: $1"
    cat "$T/lumen/log/lumen-guard.log"
    return 1
}

stop_guard() {
    kill "$(cat "$T/guard/lumen-guard.pid")"
    wait_for 'Guard exited'
}

# connman's resolv.conf is back, and nothing is mounted over it.
connmans() {
    [ "$(cat "$T/etc/resolv.conf")" = "$CONNMAN" ]
    [ ! -s "$T/mounts" ]
    [ -z "$(ls "$T/mstack")" ]
}

@test "the hook returns at once; once Guard answers it mounts Guard's resolv.conf, checks a real name, then adds the rules" {
    connman
    run_hook
    [ "$status" -eq 0 ]
    [ -z "$output" ]
    wait_for 'goes through Guard'
    grep -qxF "guard --listen 127.0.0.2:53 --upstream 192.0.2.1:53 --rules $T/guard/rules --log $T/guard --status $T/guard/status --dscp 7 --mode-file $T/guard/mode --owner $T/guard/owner.txt --learn $T/guard/learn --tls-file $T/guard/tls" "$CALLS"
    [ "$(cat "$T/guard/lumen-guard.pid")" -gt 1 ]
    [ "$(cat "$T/guard/resolv.conf")" = "$OURS" ]
    grep -qxF "mount --bind $T/guard/resolv.conf $T/misc/resolv.conf" "$CALLS"
    [ "$(cat "$T/etc/resolv.conf")" = "$OURS" ]
    [ "$(cat "$T/nat")" = "$UDP_RULE
$TCP_RULE" ]
    [ "$(grep -c -- '-t nat -A' "$CALLS")" -eq 2 ]
    # In this order: Guard answers, the mount, a real name through Guard,
    # the rules.
    probe=$(first '^guard --probe 127.0.0.2:53$')
    mount=$(first '^mount ')
    named=$(first '^guard --probe 127.0.0.2:53 --name us.lgtvsdp.com$')
    add=$(first '-t nat -A')
    [ "$probe" -lt "$mount" ]
    [ "$mount" -lt "$named" ]
    [ "$named" -lt "$add" ]
}

@test "when Guard exits the hook unmounts first, then removes the rules" {
    connman
    run_hook
    wait_for 'goes through Guard'
    stop_guard
    connmans
    [ ! -s "$T/nat" ]
    [ ! -e "$T/guard/lumen-guard.pid" ]
    [ -n "$(first '^umount ')" ]
    [ "$(last '^umount ')" -lt "$(first '-t nat -D')" ]
    grep -q "Guard exited; resolv.conf is connman's, no nat rules, Guard stopped (fail open)" "$T/lumen/log/lumen-guard.log"
}

@test "two heartbeats in a row without an answer change nothing" {
    connman
    printf 'ok\nmiss\nmiss\nok\nmiss\nmiss\nok\n' >"$T/named"
    run_hook
    wait_for 'goes through Guard'
    # The start's check of the real name, then seven heartbeats of the
    # probe's own name, which tools/guard.sh log leaves out.
    for _ in $(seq 200); do
        [ "$(grep -c -- '--name heartbeat.lumen.invalid' "$CALLS")" -ge 7 ] && break
        sleep 0.05
    done
    [ "$(grep -c -- '--name us.lgtvsdp.com' "$CALLS")" -eq 1 ]
    [ "$(grep -c -- '--name heartbeat.lumen.invalid' "$CALLS")" -ge 7 ]
    [ "$(grep -c 'heartbeat: no answer for heartbeat.lumen.invalid' "$T/lumen/log/lumen-guard.log")" -eq 4 ]
    grep -q '(2 of 3)' "$T/lumen/log/lumen-guard.log"
    not grep -q '(3 of 3)\|fail open' "$T/lumen/log/lumen-guard.log"
    not grep -q '^umount\|-t nat -D' "$CALLS"
    [ "$(cat "$T/etc/resolv.conf")" = "$OURS" ]
    [ "$(cat "$T/nat")" = "$UDP_RULE
$TCP_RULE" ]
}

@test "three heartbeats in a row without an answer fail open: resolv.conf, then the rules, then Guard" {
    connman
    printf 'ok\nmiss\nok\nmiss\nmiss\nmiss\n' >"$T/named"
    run_hook
    wait_for 'three heartbeats in a row got no answer'
    [ "$(grep -c '(1 of 3)' "$T/lumen/log/lumen-guard.log")" -eq 2 ]
    grep -q '(3 of 3)' "$T/lumen/log/lumen-guard.log"
    grep -q "resolv.conf is connman's, no nat rules, Guard stopped (fail open)" "$T/lumen/log/lumen-guard.log"
    connmans
    [ ! -s "$T/nat" ]
    [ ! -e "$T/guard/lumen-guard.pid" ]
    [ "$(last '^umount ')" -lt "$(first '-t nat -D')" ]
    [ "$(last '-t nat -D')" -lt "$(first '^guard stopped$')" ]
}

@test "the kill switch appearing while Guard runs fails open" {
    connman
    run_hook
    wait_for 'goes through Guard'
    touch "$T/lumen_disable"
    wait_for 'the kill switch appeared'
    connmans
    [ ! -s "$T/nat" ]
    grep -qx 'guard stopped' "$CALLS"
}

@test "without connman's nameserver the hook uses the owner's upstream file, and the rules pass it" {
    printf '  192.0.2.53  # the router\n' >"$T/guard/upstream"
    run_hook
    wait_for 'goes through Guard'
    grep -q -- '--upstream 192.0.2.53:53 ' "$CALLS"
    grep -qxF -- "${UDP_RULE/192.0.2.1/192.0.2.53}" "$T/nat"
    grep -qxF -- "${TCP_RULE/192.0.2.1/192.0.2.53}" "$T/nat"
}

@test "with no upstream the hook starts nothing, mounts nothing and adds no rule" {
    run_hook
    wait_for 'fail open'
    grep -q 'no upstream resolver' "$T/lumen/log/lumen-guard.log"
    not grep -q '^guard\|^iptables\|^mount' "$CALLS"
}

@test "a loopback upstream is refused: Guard would ask connman, which asks Guard" {
    echo 127.0.0.1 >"$T/guard/upstream"
    run_hook
    wait_for 'fail open'
    not grep -q '^guard --listen' "$CALLS"
}

@test "a Guard that never answers is stopped after its tries; nothing mounted, no rules" {
    connman
    FAKE_PROBE_FAILS=1 run_hook
    wait_for 'did not answer'
    grep -q 'fail open' "$T/lumen/log/lumen-guard.log"
    [ "$(grep -c -- '^guard --probe 127.0.0.2:53$' "$CALLS")" -eq 40 ]
    not grep -q '^mount\|^umount\|-t nat -A' "$CALLS"
    grep -qx 'guard stopped' "$CALLS"
    connmans
    [ ! -e "$T/guard/lumen-guard.pid" ]
}

@test "a Guard that dies at start is noticed; nothing mounted, no rules" {
    connman
    FAKE_GUARD_DIES=1 run_hook
    wait_for "Guard exited; resolv.conf is connman's, no nat rules, Guard stopped (fail open)"
    not grep -q '^mount\|-t nat -A' "$CALLS"
}

@test "a mount that fails leaves connman's file, no rules and Guard stopped" {
    connman
    FAKE_MOUNT_FAILS=1 run_hook
    wait_for 'FAILED to mount'
    grep -q 'fail open' "$T/lumen/log/lumen-guard.log"
    connmans
    not grep -q -- '-t nat -A' "$CALLS"
    grep -qx 'guard stopped' "$CALLS"
}

@test "when /etc/resolv.conf doesn't show the mount it comes out again, with no rules" {
    connman
    rm "$T/etc/resolv.conf"
    echo "$CONNMAN" >"$T/etc/resolv.conf"
    run_hook
    wait_for 'does not name 127.0.0.2 after the mount'
    grep -q 'fail open' "$T/lumen/log/lumen-guard.log"
    [ "$(cat "$T/misc/resolv.conf")" = "$CONNMAN" ]
    [ ! -s "$T/mounts" ]
    not grep -q -- '-t nat -A' "$CALLS"
    grep -qx 'guard stopped' "$CALLS"
}

@test "with no answer for the real name through Guard the mount comes out, with no rules" {
    connman
    echo miss >"$T/named"
    run_hook
    wait_for 'no answer for us.lgtvsdp.com through Guard'
    connmans
    not grep -q -- '-t nat -A' "$CALLS"
    grep -qx 'guard stopped' "$CALLS"
}

@test "rules that fail to go in: the mount comes out, no rules, Guard stopped" {
    connman
    FAKE_ADD_FAILS=1 run_hook
    wait_for 'FAILED to add the nat rules'
    connmans
    [ ! -s "$T/nat" ]
    grep -qx 'guard stopped' "$CALLS"
}

@test "a mount that won't come out is logged, and the rules and Guard still go" {
    connman
    printf 'ok\nmiss\nmiss\nmiss\n' >"$T/named"
    FAKE_UMOUNT_FAILS=1 run_hook
    wait_for 'three heartbeats in a row got no answer'
    grep -q "no answer; FAILED to unmount $T/misc/resolv.conf, Guard stopped (fail open)" "$T/lumen/log/lumen-guard.log"
    [ "$(grep -c '^umount ' "$CALLS")" -eq 10 ]
    [ ! -s "$T/nat" ]
    grep -qx 'guard stopped' "$CALLS"
    [ ! -e "$T/guard/lumen-guard.pid" ]
}

@test "a mount left from an earlier run comes out before the hook mounts, so copies never stack" {
    connman
    printf '%s\n' "$OURS" >"$T/guard/resolv.conf"
    PATH="$T/bin:$PATH" mount --bind "$T/guard/resolv.conf" "$T/misc/resolv.conf"
    run_hook
    wait_for 'goes through Guard'
    [ "$(grep -c '^mount --bind ' "$CALLS")" -eq 2 ]
    [ "$(first '^umount ')" -lt "$(last '^mount --bind ')" ]
    [ "$(wc -l <"$T/mounts")" -eq 1 ]
    [ "$(ls "$T/mstack")" = 0 ]
}

@test "after the mount the hook makes it read-only, before the real name's check and the rules" {
    connman
    run_hook
    wait_for 'goes through Guard'
    grep -q "the mount over $T/misc/resolv.conf is read-only" "$T/lumen/log/lumen-guard.log"
    grep -q "/dev/fake $T/misc/resolv.conf ext4 ro " "$T/mounts"
    [ "$(first '^mount --bind ')" -lt "$(first '^mount -o remount,bind,ro ')" ]
    [ "$(first '^mount -o remount,bind,ro ')" -lt "$(first '^guard --probe 127.0.0.2:53 --name us.lgtvsdp.com$')" ]
    [ "$(first '^mount -o remount,bind,ro ')" -lt "$(first '-t nat -A')" ]
}

@test "a remount that fails is noted and Guard still goes through" {
    connman
    FAKE_REMOUNT_FAILS=1 run_hook
    wait_for 'goes through Guard'
    grep -q 'note: could not make the mount' "$T/lumen/log/lumen-guard.log"
    [ "$(cat "$T/etc/resolv.conf")" = "$OURS" ]
    [ -s "$T/nat" ]
}

@test "when connman writes its file over Guard's through the mount, the watchdog restores it" {
    connman
    run_hook
    wait_for 'goes through Guard'
    # Through the fake mount the two paths are one file, as on the TV.
    echo "$CONNMAN" >"$T/misc/resolv.conf"
    wait_for "Guard's file restored"
    [ "$(cat "$T/etc/resolv.conf")" = "$OURS" ]
    [ "$(cat "$T/guard/resolv.conf")" = "$OURS" ]
    not grep -q 'fail open' "$T/lumen/log/lumen-guard.log"
    not grep -q '^umount\|-t nat -D' "$CALLS"
}

@test "when the mount is gone the hook fails open: rules out, Guard stopped" {
    connman
    run_hook
    wait_for 'goes through Guard'
    PATH="$T/bin:$PATH" umount "$T/misc/resolv.conf"
    wait_for "the mount over $T/misc/resolv.conf is gone"
    wait_for '(fail open)'
    connmans
    [ ! -s "$T/nat" ]
    grep -qx 'guard stopped' "$CALLS"
    [ ! -e "$T/guard/lumen-guard.pid" ]
}

@test "a rule iptables won't delete by its own spec is deleted by its number" {
    connman
    FAKE_DELETE_BY_SPEC_FAILS=1 run_hook
    wait_for 'goes through Guard'
    stop_guard
    wait_for "resolv.conf is connman's, no nat rules, Guard stopped (fail open)"
    [ ! -s "$T/nat" ]
    grep -q -- '-t nat -L OUTPUT -n --line-numbers' "$CALLS"
    [ "$(grep -c -- '-t nat -D OUTPUT [0-9]' "$CALLS")" -eq 2 ]
}

@test "with Guard already running the hook does nothing" {
    connman
    "$T/guard/lumen-guard" --listen 127.0.0.2:53 3>&- &
    echo $! >"$T/guard/lumen-guard.pid"
    run_hook
    wait_for 'already runs'
    [ "$(grep -c '^guard --listen' "$CALLS")" -eq 1 ]
    not grep -q '^iptables\|^mount' "$CALLS"
}

@test "a pid file left from an earlier boot, its pid now another program's, doesn't stop the hook" {
    connman
    # A shell whose command line names the hook, as the hook's own does.
    sh -c 'sleep 5; :' "$T/guard/lumen-guard" 3>&- &
    other=$!
    echo "$other" >"$T/guard/lumen-guard.pid"
    run_hook
    wait_for 'goes through Guard'
    [ "$(cat "$T/guard/lumen-guard.pid")" != "$other" ]
    kill -0 "$other"
    kill "$other"
}

@test "with the kill switch the hook does nothing at all" {
    connman
    touch "$T/lumen_disable"
    run_hook
    [ "$status" -eq 0 ]
    sleep 0.3
    [ ! -s "$CALLS" ]
    [ ! -e "$T/lumen/log/lumen-guard.log" ]
}

# The scripts without comments and with their messages blanked, so only the
# commands they run are left to check. The log helpers the boot hooks share
# are checked in hook-logs.bats.
commands() {
    sed -e '/^folder_ok() {/,/^}/d' -e '/^log_to() {/,/^}/d' -e 's/^[[:space:]]*#.*//' -e 's/[[:space:]]#.*//' \
        -e 's/\(say\|fail_open\|state=\|echo\) *"[^"]*"/\1 ""/g' "$1"
}

@test "the hook writes only its log, its pid file and Guard's resolv.conf, and mounts only that over connman's" {
    connman
    run_hook
    wait_for 'goes through Guard'
    stop_guard
    not grep -q '^initctl' "$CALLS"

    hook="$PROFILES/lumen-guard"
    code=$(commands "$hook")
    not grep -Eq '\b(initctl|luna-send|reboot)\b' <<<"$code"
    grep -qx 'LOGDIR=/var/lib/lumen/log' "$hook"
    grep -qx 'LOG=$LOGDIR/lumen-guard.log' "$hook"
    grep -qx 'DIR=/var/lib/lumen/guard' "$hook"
    grep -qx 'PIDFILE=$DIR/lumen-guard.pid' "$hook"
    grep -qx 'OURS=$DIR/resolv.conf' "$hook"
    grep -qx 'RESOLV=/var/lib/misc/resolv.conf' "$hook"
    # Every redirection goes to the log, the pid file, Guard's resolv.conf
    # or /dev/null ...
    run grep -Eo '>>?[[:space:]]*[^[:space:]&;)|]+' <<<"$code"
    [ "${#lines[@]}" -gt 0 ]
    for target in "${lines[@]}"; do
        [[ "$target" =~ ^\>\>?[[:space:]]*(\"\$OUT\"|\"\$PIDFILE\"|\"\$OURS\"|/dev/null)$ ]] || {
            echo "writes to $target"
            return 1
        }
    done
    # ... the only file command removes the pid file ...
    run grep -Eo '\b(rm|mv|cp|touch|mkdir|ln|chmod|tee|dd|truncate)\b[^;|&]*' <<<"$code"
    for cmd in "${lines[@]}"; do
        [ "$cmd" = 'rm -f "$PIDFILE"' ] || {
            echo "unexpected: $cmd"
            return 1
        }
    done
    # ... and the only mounts are Guard's file over connman's, that mount
    # made read-only, and its undoing.
    run grep -Eo '\bu?mount\b[^;|&]*[^;|&[:space:]]' <<<"$code"
    [ "${#lines[@]}" -eq 3 ]
    [ "${lines[0]}" = 'umount "$RESOLV"' ]
    [ "${lines[1]}" = 'mount --bind "$OURS" "$RESOLV"' ]
    [ "${lines[2]}" = 'mount -o remount,bind,ro "$OURS" "$RESOLV" 2>/dev/null' ]
    grep -qF -- '--log "$DIR" --status "$DIR/status"' "$hook"
}

@test "guard-undo.sh writes nothing but removes the pid file, adds nothing, and only unmounts" {
    undo="$PROFILES/guard-undo.sh"
    code=$(commands "$undo")
    run grep -Eo '>>?[[:space:]]*[^[:space:]&;)|]+' <<<"$code"
    for target in "${lines[@]}"; do
        [ "$target" = '>/dev/null' ] || {
            echo "writes to $target"
            return 1
        }
    done
    run grep -Eo '\b(rm|mv|cp|touch|mkdir|ln|chmod|tee|dd|truncate)\b[^;|&]*' <<<"$code"
    [ "${#lines[@]}" -eq 1 ]
    [ "${lines[0]}" = 'rm -f "$PIDFILE"' ]
    run grep -Eo '\bu?mount\b[^;|&]*[^;|&[:space:]]' <<<"$code"
    [ "${#lines[@]}" -eq 1 ]
    [ "${lines[0]}" = 'umount "$RESOLV"' ]
    not grep -Eq -- '-[AIP] OUTPUT|\b(initctl|luna-send|reboot)\b' <<<"$code"
}

@test "the hook and guard-undo.sh share their paths and their mount, rule and pid helpers" {
    for fn in remove_rules mounted unmount alive running; do
        hook=$(sed -n "/^$fn() {/,/^}/p" "$PROFILES/lumen-guard")
        undo=$(sed -n "/^$fn() {/,/^}/p" "$PROFILES/guard-undo.sh")
        [ -n "$hook" ] || {
            echo "no $fn in the hook"
            return 1
        }
        [ "$hook" = "$undo" ] || {
            echo "$fn differs"
            return 1
        }
    done
    for line in 'DIR=/var/lib/lumen/guard' 'PIDFILE=$DIR/lumen-guard.pid' \
        'OURS=$DIR/resolv.conf' 'RESOLV=/var/lib/misc/resolv.conf' 'LISTEN=127.0.0.2:53'; do
        grep -qxF "$line" "$PROFILES/lumen-guard"
        grep -qxF "$line" "$PROFILES/guard-undo.sh"
    done
}

@test "guard-apply.sh runs the pushed hook and reports Guard running, with resolv.conf and the mount" {
    connman
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 0 ]
    [[ "$output" == *"goes through Guard"* ]]
    [[ "$output" == *"nameserver 127.0.0.2"* ]]
    [[ "$output" == *"/dev/fake $T/misc/resolv.conf ext4"* ]]
    [[ "$output" == *"to:127.0.0.2:53"* ]]
    [[ "$output" == *"guard: running"* ]]

    # Run twice, it leaves the first Guard alone. The first run's log, which
    # that Guard's watchdog goes on writing, is now the run before.
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 0 ]
    [[ "$output" == *"already runs"* ]]
    [ "$(grep -c '^guard --listen' "$CALLS")" -eq 1 ]
    [ "$(grep -c '^mount --bind ' "$CALLS")" -eq 1 ]
    grep -q 'goes through Guard' "$T/lumen/log/lumen-guard.log.1"
    not grep -q 'Guard started' "$T/lumen/log/lumen-guard.log"
    [ "$(stat -c %a "$T/lumen/log")" = 700 ]
}

@test "guard-apply.sh says when this run left no log, even with an earlier run's log there" {
    connman
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 0 ]
    chmod 777 "$T/lumen/log"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"$T/lumen/log is writable by others"* ]]
    [[ "$output" == *"guard: no log from this run"* ]]
    not grep -q 'already runs' "$T/lumen/log/lumen-guard.log"
    [ ! -e "$T/lumen/log/lumen-guard.log.1" ]
}

@test "with a log folder that is a link the hook logs nothing, says why, and Guard still goes through" {
    connman
    mkdir "$T/elsewhere"
    ln -s "$T/elsewhere" "$T/lumen/log"
    run_hook
    [ "$status" -eq 0 ]
    [[ "$output" == *"$T/lumen/log is not a real folder"* ]]
    [[ "$output" == *"no log: this run's output goes to /dev/null"* ]]
    # No log to wait on: the tcp rule is the start-up's last step.
    for _ in $(seq 200); do
        grep -q -- '-A OUTPUT -p tcp' "$CALLS" && break
        sleep 0.05
    done
    grep -qF -- "iptables -t nat -A OUTPUT $TCP_RULE" "$CALLS"
    [ "$(cat "$T/etc/resolv.conf")" = "$OURS" ]
    # Its watchdog still fails open when Guard goes.
    kill "$(cat "$T/guard/lumen-guard.pid")"
    for _ in $(seq 200); do
        [ -e "$T/guard/lumen-guard.pid" ] || break
        sleep 0.05
    done
    [ ! -e "$T/guard/lumen-guard.pid" ]
    connmans
    [ -z "$(ls -A "$T/elsewhere")" ]
}

@test "guard-apply.sh reports a start that failed open" {
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"no upstream resolver"* ]]
    [[ "$output" == *"$CONNMAN"* ]]
    [[ "$output" == *"no mount over resolv.conf"* ]]
    [[ "$output" == *"guard: not running; resolv.conf is connman's, no nat rules"* ]]
}

@test "guard-apply.sh needs tools/guard.sh push first, and respects the kill switch" {
    rm "$T/guard/boot-hook"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh"
    [ "$status" -eq 1 ]
    [[ "$output" == *"run tools/guard.sh push first"* ]]
    touch "$T/lumen_disable"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh"
    [ "$status" -eq 1 ]
    [[ "$output" == *"lumen_disable exists"* ]]
    [ ! -s "$CALLS" ]
}

@test "guard-undo.sh unmounts every copy, then removes Guard's rules, then stops Guard, and shows connman's file" {
    printf '%s\n' "$OURS" >"$T/guard/resolv.conf"
    PATH="$T/bin:$PATH" mount --bind "$T/guard/resolv.conf" "$T/misc/resolv.conf"
    # A second copy /proc/mounts doesn't list is still found: connman's path
    # shows Guard's file.
    FAKE_MOUNT_UNLISTED=1 PATH="$T/bin:$PATH" mount --bind "$T/guard/resolv.conf" "$T/misc/resolv.conf"
    printf '%s\n%s\n%s\n' "$UDP_RULE" "$UDP_RULE" "$TCP_RULE" >"$T/nat"
    other='-p udp --dport 53 -j DNAT --to-destination 192.0.2.99:53'
    echo "$other" >>"$T/nat"
    "$T/guard/lumen-guard" --listen 127.0.0.2:53 3>&- &
    echo $! >"$T/guard/lumen-guard.pid"
    PATH="$T/bin:$PATH" run sh "$T/guard-undo.sh"
    [ "$status" -eq 0 ]
    [[ "$output" == *"nothing mounted over $T/misc/resolv.conf"* ]]
    [[ "$output" == *"no nat rules to 127.0.0.2:53"* ]]
    [[ "$output" == *"Guard (pid "*") stopped"* ]]
    [[ "${lines[-1]}" == "$CONNMAN" ]]
    connmans
    [ "$(grep -c '^umount ' "$CALLS")" -eq 2 ]
    # Someone else's rule stays.
    [ "$(cat "$T/nat")" = "$other" ]
    [ ! -e "$T/guard/lumen-guard.pid" ]
    [ "$(last '^umount ')" -lt "$(first '-t nat -D')" ]
    [ "$(last '-t nat -D')" -lt "$(first '^guard stopped$')" ]
}

@test "guard-undo.sh with nothing to undo says so" {
    PATH="$T/bin:$PATH" run sh "$T/guard-undo.sh"
    [ "$status" -eq 0 ]
    [[ "$output" == *"nothing mounted over"* ]]
    [[ "$output" == *"no nat rules to 127.0.0.2:53"* ]]
    [[ "$output" == *"Guard not running"* ]]
    not grep -q '^umount\|-t nat -D' "$CALLS"
}

@test "guard-undo.sh leaves a pid file's other process alone" {
    sh -c 'sleep 5; :' "$T/guard/lumen-guard" 3>&- &
    other=$!
    echo "$other" >"$T/guard/lumen-guard.pid"
    PATH="$T/bin:$PATH" run sh "$T/guard-undo.sh"
    [ "$status" -eq 0 ]
    [[ "$output" == *"Guard not running"* ]]
    kill -0 "$other"
    kill "$other"
}

# tools/guard.sh against a fake tv.sh: `push` copies into $R, `run` and
# `script` run here with /tmp/, /var/lib/, /etc/resolv.conf and /proc/mounts
# moved under $R and $T, and the hook's own path is only recorded.
fake_tv() {
    R="$T/tv"
    mkdir -p "$R/tmp" "$R/var/lib/webosbrew/init.d" "$R/var/lib/misc" "$R/var/lib/lumen/guard" "$R/etc"
    echo "$CONNMAN" >"$R/var/lib/misc/resolv.conf"
    ln -s "$R/var/lib/misc/resolv.conf" "$R/etc/resolv.conf"
    cat >"$T/tv.sh" <<'EOF'
#!/bin/sh
printf '%s|%s|%s\n' "$1" "$2" "${3:-}" >>"$CALLS"
on_tv() {
    sed -e "s|/tmp/|$R/tmp/|g" -e "s|/var/lib/|$R/var/lib/|g" \
        -e "s|/etc/resolv.conf|$R/etc/resolv.conf|g" -e "s|/proc/mounts|$T/mounts|g"
}
case $1 in
    push)
        mkdir -p "$(dirname "$R$3")" && cp "$2" "$R$3"
        # Something else on the TV rewrites the staged copy.
        case $3 in *"${FAKE_TAMPER:-no such file}") echo tampered >>"$R$3" ;; esac ;;
    run)
        [ "$2" = /var/lib/webosbrew/init.d/lumen-guard ] && exit 0
        # guard.sh log's listing of the log files, answered with other lines.
        case $2 in *'set -- $(ls -lni $f)'*) [ -z "${FAKE_LOG_LIST:-}" ] || { printf '%s\n' "$FAKE_LOG_LIST"; exit 0; } ;; esac
        cmd=$(printf '%s\n' "$2" | on_tv)
        case $2 in
            *"${FAKE_BAD_SHA:-no such command}"*) sh -c "$cmd" | sed '1s/^[0-9a-f]*/0000/' ;;
            *) sh -c "$cmd" ;;
        esac
        rc=$?
        g=$R/var/lib/lumen/guard
        case $2 in
            "cat /var/lib/lumen/guard/lookups.log.1")
                # Guard rotates its log just after the copy of lookups.log.1:
                # on the Nth such copy, or on every one.
                n=$(($(cat "$T/copies.1" 2>/dev/null || echo 0) + 1))
                echo "$n" >"$T/copies.1"
                case ${FAKE_ROTATE_AFTER:-} in
                    "$n" | every)
                        mv "$g/lookups.log" "$g/lookups.log.1"
                        echo "1793318500 A rotated$n.example allow" >"$g/lookups.log" ;;
                esac ;;
            "cat /var/lib/lumen/guard/${FAKE_KILL_AT:-no such file}")
                # The owner presses Ctrl-C (here, a TERM) during this copy.
                kill -TERM "$PPID" ;;
        esac
        exit "$rc" ;;
    script) on_tv <"$2" >"$R/script.sh" && sh "$R/script.sh" ;;
esac
EOF
    chmod +x "$T/tv.sh"
    echo "not really an ARM binary" >"$T/lumen-guard.bin"
    export R LUMEN_TV_SH="$T/tv.sh" LUMEN_GUARD_BIN="$T/lumen-guard.bin" LUMEN_GUARD_OUT="$T/out" \
        LUMEN_GUARD_OWNER="$T/private/guard/owner.txt"
    GUARDCTL="$BATS_TEST_DIRNAME/../guard.sh"
}

guardctl() {
    PATH="$T/bin:$PATH" run "$GUARDCTL" "$@"
}

@test "guard.sh: an unknown command fails with usage" {
    fake_tv
    guardctl frobnicate
    [ "$status" -eq 2 ]
    [[ "$output" == *"tools/guard.sh install"* ]]
    [ ! -s "$CALLS" ]
}

@test "guard.sh push puts the binary, the rules and the hook in place, checked" {
    fake_tv
    guardctl push
    [ "$status" -eq 0 ]
    [[ "$output" == *"SHA-256 checked"* ]]
    d="$R/var/lib/lumen/guard"
    cmp "$T/lumen-guard.bin" "$d/lumen-guard"
    [ -x "$d/lumen-guard" ]
    guard_profile="$BATS_TEST_DIRNAME/../../profiles/guard"
    for f in allowlist.txt required-blocks.txt carve-outs.txt imported/hagezi-lgwebos.txt \
        imported/perflyst-smarttv.txt imported/glasshouse.txt; do
        cmp "$guard_profile/$f" "$d/rules/$f"
    done
    # Only the rule files: no licence or README, and nothing left over.
    [ "$(cd "$d/rules" && find . -type f | sort | tr '\n' ' ')" = \
        "./allowlist.txt ./carve-outs.txt ./imported/glasshouse.txt ./imported/hagezi-lgwebos.txt ./imported/perflyst-smarttv.txt ./required-blocks.txt " ]
    [ ! -e "$d/rules.new" ] && [ ! -e "$d/rules.old" ]
    cmp "$PROFILES/lumen-guard" "$d/boot-hook"
    [ ! -e "$R/var/lib/lumen/stage/guard" ]
    # Uploads go only to the root-only stage, never /tmp, and nothing goes
    # into init.d.
    [ -z "$(grep '^push|' "$CALLS" | grep -v '|/var/lib/lumen/stage/guard/')" ]
    [ -z "$(ls "$R/var/lib/webosbrew/init.d")" ]
}

@test "guard.sh push moves nothing into place when a staged copy changes on the TV" {
    fake_tv
    FAKE_TAMPER=stage/guard/boot-hook guardctl push
    [ "$status" -eq 1 ]
    [[ "$output" == *"are not this checkout's"* ]]
    for f in lumen-guard boot-hook rules/allowlist.txt; do
        [ ! -e "$R/var/lib/lumen/guard/$f" ]
    done
    [ ! -e "$R/var/lib/lumen/stage/guard" ]
}

@test "guard.sh push stops when a file on the TV differs, or nothing is built" {
    fake_tv
    FAKE_BAD_SHA='mkdir -p' guardctl push
    [ "$status" -eq 1 ]
    [[ "$output" == *"are not this checkout's"* ]]
    LUMEN_GUARD_BIN="$T/nothing" guardctl push
    [ "$status" -eq 1 ]
    [[ "$output" == *"tools/dev.sh make guard"* ]]
}

@test "guard.sh install pushes, moves the hook into place whole, then runs it once" {
    fake_tv
    guardctl install
    [ "$status" -eq 0 ]
    [[ "$output" == *"installed /var/lib/webosbrew/init.d/lumen-guard"* ]]
    cmp "$PROFILES/lumen-guard" "$R/var/lib/webosbrew/init.d/lumen-guard"
    [ -x "$R/var/lib/webosbrew/init.d/lumen-guard" ]
    [ -f "$R/var/lib/lumen/guard/lumen-guard" ]
    [ "$(tail -n 1 "$CALLS")" = "run|/var/lib/webosbrew/init.d/lumen-guard|" ]
    grep -q '^run|sh -n /var/lib/lumen/stage/guard.hook && \[ .* \] && cp .*&& mv /var/lib/webosbrew/init.d/lumen-guard.tmp /var/lib/webosbrew/init.d/lumen-guard' "$CALLS"
    [ ! -e "$R/var/lib/lumen/stage/guard.hook" ]
}

@test "guard.sh install installs nothing when the staged hook changes on the TV" {
    fake_tv
    FAKE_TAMPER=stage/guard.hook guardctl install
    [ "$status" -eq 1 ]
    [[ "$output" == *"is not this checkout's"* ]]
    [ ! -e "$R/var/lib/webosbrew/init.d/lumen-guard" ]
    [ ! -e "$R/var/lib/webosbrew/init.d/lumen-guard.tmp" ]
    [ ! -e "$R/var/lib/lumen/stage/guard.hook" ]
    not grep -qx 'run|/var/lib/webosbrew/init.d/lumen-guard|' "$CALLS"
}

@test "guard.sh install stops if the TV's copy of the hook differs, and doesn't run it" {
    fake_tv
    FAKE_BAD_SHA='init.d/lumen-guard.tmp' guardctl install
    [ "$status" -eq 1 ]
    [[ "$output" == *"is not this checkout's"* ]]
    not grep -qx 'run|/var/lib/webosbrew/init.d/lumen-guard|' "$CALLS"
}

@test "guard.sh remove deletes the hook, then unmounts, removes the rules and stops Guard" {
    fake_tv
    touch "$R/var/lib/webosbrew/init.d/lumen-guard" "$R/var/lib/webosbrew/init.d/lumen-privacy"
    printf '%s\n' "$OURS" >"$R/var/lib/lumen/guard/resolv.conf"
    PATH="$T/bin:$PATH" mount --bind "$R/var/lib/lumen/guard/resolv.conf" "$R/var/lib/misc/resolv.conf"
    printf '%s\n%s\n' "$UDP_RULE" "$TCP_RULE" >"$T/nat"
    guardctl remove
    [ "$status" -eq 0 ]
    [ ! -e "$R/var/lib/webosbrew/init.d/lumen-guard" ]
    [ -e "$R/var/lib/webosbrew/init.d/lumen-privacy" ]
    [ "$(cat "$R/etc/resolv.conf")" = "$CONNMAN" ]
    [ ! -s "$T/mounts" ]
    [ ! -s "$T/nat" ]
    run grep -v '^mount \|^umount \|^iptables ' "$CALLS"
    [[ "${lines[0]}" == "run|rm -f /var/lib/webosbrew/init.d/lumen-guard && echo"* ]]
    [[ "${lines[1]}" == "script|"*"/profiles/privacy/guard-undo.sh|" ]]
}

# This PC's day, for guard.sh log's folders: $FAKE_DAY.
fake_day() {
    REAL_DATE=$(command -v date)
    export REAL_DATE FAKE_DAY="$1"
    cat >"$T/bin/date" <<'EOF'
#!/bin/sh
if [ "$*" = +%Y-%m-%d ]; then echo "$FAKE_DAY"; else exec "$REAL_DATE" "$@"; fi
EOF
    chmod +x "$T/bin/date"
}

@test "guard.sh log fetches both files into a dated folder and prints the names by count" {
    fake_tv
    fake_day 2026-12-04
    printf '1793318400 A www.netflix.com allow\n' >"$R/var/lib/lumen/guard/lookups.log.1"
    printf '1793318460 A www.netflix.com allow\n1793318461 A snu.lge.com would-block\n' \
        >"$R/var/lib/lumen/guard/lookups.log"
    guardctl log
    [ "$status" -eq 0 ]
    cmp "$R/var/lib/lumen/guard/lookups.log" "$T/out/2026-12-04/lookups.log"
    cmp "$R/var/lib/lumen/guard/lookups.log.1" "$T/out/2026-12-04/lookups.log.1"
    [ "$(ls "$T/out" | tr '\n' ' ')" = "2026-12-04 " ]
    [ "$(ls "$T/out/2026-12-04" | tr '\n' ' ')" = "lookups.log lookups.log.1 " ]
    [[ "$output" == *"fetched lookups.log.1 lookups.log into $T/out/2026-12-04"* ]]
    [[ "$output" == *"1 pull(s), 2 file(s): 3 lines read, 0 of them left out"* ]]
    [[ "$output" == *"3 lookups of 2 names"* ]]
    [[ "$output" == *"| www.netflix.com | 2 | A |"* ]]
    [[ "$output" == *"| snu.lge.com | 1 | A |"*"| would-block | block | required |"* ]]
    [[ "$output" == *"| allow | allow | allowlist |"* ]]
    [[ "$output" == *"| 2026-10-30 | 3 | 2 | 1 | 1 |"* ]]
}

@test "guard.sh log keeps every pull, a second one the same day as .2, and counts each line once" {
    fake_tv
    fake_day 2026-12-04
    g="$R/var/lib/lumen/guard"
    printf '1793318400 A www.netflix.com allow\n' >"$g/lookups.log.1"
    printf '1793318460 A www.netflix.com allow\n' >"$g/lookups.log"
    guardctl log
    [ "$status" -eq 0 ]
    cp -R "$T/out/2026-12-04" "$T/first"
    printf '1793318461 A snu.lge.com would-block\n' >>"$g/lookups.log"
    guardctl log
    [ "$status" -eq 0 ]
    diff -r "$T/first" "$T/out/2026-12-04"
    cmp "$g/lookups.log" "$T/out/2026-12-04.2/lookups.log"
    cmp "$g/lookups.log.1" "$T/out/2026-12-04.2/lookups.log.1"
    [[ "$output" == *"fetched lookups.log.1 lookups.log into $T/out/2026-12-04.2"* ]]
    [[ "$output" == *"2 pull(s), 4 file(s): 5 lines read, 2 of them left out as overlap"* ]]
    [[ "$output" == *"3 lookups of 2 names"* ]]
    # A rotation, then a pull the next day: the first pull's lookups.log.1 is
    # in no later pull, and still counts once.
    mv "$g/lookups.log" "$g/lookups.log.1"
    printf '1793404800 A www.netflix.com allow\n' >"$g/lookups.log"
    FAKE_DAY=2026-12-05 guardctl log
    [ "$status" -eq 0 ]
    [ "$(ls "$T/out" | tr '\n' ' ')" = "2026-12-04 2026-12-04.2 2026-12-05 " ]
    diff -r "$T/first" "$T/out/2026-12-04"
    [[ "$output" == *"3 pull(s), 6 file(s): 8 lines read, 4 of them left out as overlap"* ]]
    [[ "$output" == *"4 lookups of 2 names"* ]]
    [[ "$output" == *"| www.netflix.com | 3 | A |"* ]]
    [[ "$output" == *"| 2026-10-30 | 3 | 2 | 1 | 1 |"*"| 2026-10-31 | 1 | 1 | 0 | 0 |"* ]]
}

@test "guard.sh log goes after the day's highest suffix, and counts .10 after .9" {
    fake_tv
    fake_day 2026-12-04
    a='1793318400 A a.example allow' b='1793318401 A b.example allow'
    c='1793318402 A c.example allow' d='1793318403 A d.example allow'
    mkdir -p "$T/out/2026-12-04" "$T/out/2026-12-04.9" "$T/out/2026-12-04.10"
    printf '%s\n' "$a" >"$T/out/2026-12-04/lookups.log"
    printf '%s\n' "$a" "$b" >"$T/out/2026-12-04.9/lookups.log"
    printf '%s\n' "$a" "$b" "$c" >"$T/out/2026-12-04.10/lookups.log"
    # Not pulls: left alone and not counted.
    mkdir -p "$T/out/2026-12-04.x" "$T/out/notes"
    printf '%s\n' "$d" >"$T/out/2026-12-04.x/lookups.log"
    printf '%s\n' "$a" "$b" "$c" "$d" >"$R/var/lib/lumen/guard/lookups.log"
    guardctl log
    [ "$status" -eq 0 ]
    cmp "$R/var/lib/lumen/guard/lookups.log" "$T/out/2026-12-04.11/lookups.log"
    [ ! -e "$T/out/2026-12-04.2" ]
    # Each pull is the one before and a line more: 1 + 2 + 3 + 4 read, 6 shared.
    [[ "$output" == *"4 pull(s), 4 file(s): 10 lines read, 6 of them left out as overlap"* ]]
    [[ "$output" == *"4 lookups of 4 names"* ]]
}

@test "guard.sh log refuses odd file names from the TV, and fetches and keeps nothing" {
    fake_tv
    fake_day 2026-12-04
    mkdir -p "$T/out/2026-12-04"
    echo kept >"$T/out/2026-12-04/lookups.log"
    for list in '../../etc/passwd 1 2' $'lookups.log 1 2\nlookups.log.2 3 4' 'lookups.log;reboot 1 2' \
        '/var/lib/lumen/guard/lookups.log 1 2' '.lookups.log 1 2' 'lookups.log 1 2 3' 'lookups.log x 2' \
        'lookups.log'; do
        : >"$CALLS"
        FAKE_LOG_LIST="$list" guardctl log
        [ "$status" -eq 1 ]
        [[ "$output" == *"unexpected file name from the TV"* ]]
        not grep -q '^run|cat ' "$CALLS"
        [ "$(ls -A "$T/out")" = 2026-12-04 ]
        [ "$(ls -A "$T/out/2026-12-04")" = lookups.log ]
        [ "$(cat "$T/out/2026-12-04/lookups.log")" = kept ]
    done
}

@test "guard.sh log keeps nothing of a pull whose fetch fails" {
    fake_tv
    fake_day 2026-12-04
    printf '1793318400 A www.netflix.com allow\n' >"$R/var/lib/lumen/guard/lookups.log.1"
    # Listed, but gone by the time it is fetched.
    FAKE_LOG_LIST=$'lookups.log.1 1 10\nlookups.log 2 10' guardctl log
    [ "$status" -eq 1 ]
    [[ "$output" == *"could not fetch /var/lib/lumen/guard/lookups.log; nothing kept from this pull"* ]]
    [ -z "$(ls -A "$T/out")" ]
}

@test "guard.sh log fetches again when Guard's log rotates mid-fetch, so no pull is torn" {
    fake_tv
    fake_day 2026-12-04
    g="$R/var/lib/lumen/guard"
    printf '1793318400 A a.example allow\n1793318401 A b.example allow\n' >"$g/lookups.log.1"
    printf '1793318402 A c.example allow\n' >"$g/lookups.log"
    guardctl log
    [ "$status" -eq 0 ]
    printf '1793318403 A d.example allow\n' >>"$g/lookups.log"
    # Just after this pull copies lookups.log.1 (the test's second copy of
    # it), lookups.log becomes it and a new one begins: the copy so far would
    # be the old .1 and the new log.
    FAKE_ROTATE_AFTER=2 guardctl log
    [ "$status" -eq 0 ]
    [[ "$output" == *"Guard's log rotated during the fetch; fetching it again"* ]]
    cmp "$g/lookups.log.1" "$T/out/2026-12-04.2/lookups.log.1"
    cmp "$g/lookups.log" "$T/out/2026-12-04.2/lookups.log"
    [ "$(ls -A "$T/out/2026-12-04.2" | tr '\n' ' ')" = "lookups.log lookups.log.1 " ]
    # a to d once each, and the line after the rotation: 5. The second pull
    # is c and d, then that line, and shares c with the first.
    [[ "$output" == *"2 pull(s), 4 file(s): 6 lines read, 1 of them left out as overlap"* ]]
    [[ "$output" == *"5 lookups of 5 names"* ]]
    [[ "$output" != *"torn by a rotation"* ]]
}

@test "guard.sh log keeps nothing when Guard's log rotates during every fetch" {
    fake_tv
    fake_day 2026-12-04
    mkdir -p "$T/out/2026-12-04"
    echo kept >"$T/out/2026-12-04/lookups.log"
    printf '1793318400 A a.example allow\n' >"$R/var/lib/lumen/guard/lookups.log.1"
    printf '1793318401 A b.example allow\n' >"$R/var/lib/lumen/guard/lookups.log"
    FAKE_ROTATE_AFTER=every guardctl log
    [ "$status" -eq 1 ]
    [[ "$output" == *"rotated during each of 3 fetches; nothing kept from this pull"* ]]
    [ "$(grep -c '^run|cat /var/lib/lumen/guard/lookups.log.1|' "$CALLS")" -eq 3 ]
    [ "$(ls -A "$T/out")" = 2026-12-04 ]
    [ "$(cat "$T/out/2026-12-04/lookups.log")" = kept ]
}

@test "guard.sh log keeps nothing of a pull interrupted mid-fetch" {
    fake_tv
    fake_day 2026-12-04
    mkdir -p "$T/out/2026-12-04"
    echo kept >"$T/out/2026-12-04/lookups.log"
    printf '1793318400 A a.example allow\n' >"$R/var/lib/lumen/guard/lookups.log.1"
    printf '1793318401 A b.example allow\n' >"$R/var/lib/lumen/guard/lookups.log"
    # TERM while lookups.log comes in, lookups.log.1.part already here.
    FAKE_KILL_AT=lookups.log guardctl log
    [ "$status" -ne 0 ]
    grep -q '^run|cat /var/lib/lumen/guard/lookups.log|' "$CALLS"
    [ "$(ls -A "$T/out")" = 2026-12-04 ]
    [ "$(cat "$T/out/2026-12-04/lookups.log")" = kept ]
}

@test "guard.sh log never puts a pull before the latest kept, though this PC's date is earlier" {
    fake_tv
    g="$R/var/lib/lumen/guard"
    add() {
        for i in "$@"; do echo "$((1793318400 + i)) A n$i.example allow" >>"$g/lookups.log"; done
    }
    add 1 2 3 4
    fake_day 2026-12-03
    guardctl log
    [ "$status" -eq 0 ]
    add 5 6 7
    # The clock ran a week ahead for this one.
    FAKE_DAY=2026-12-10 guardctl log
    [ "$status" -eq 0 ]
    add 8 9 10
    FAKE_DAY=2026-12-05 guardctl log
    [ "$status" -eq 0 ]
    [[ "$output" == *"this PC's date, 2026-12-05, is before the latest pull kept, 2026-12-10: this pull goes after it, under 2026-12-10"* ]]
    add 11 12 13
    FAKE_DAY=2026-12-11 guardctl log
    [ "$status" -eq 0 ]
    [ "$(ls "$T/out" | tr '\n' ' ')" = "2026-12-03 2026-12-10 2026-12-10.2 2026-12-11 " ]
    [[ "$output" == *"4 pull(s), 4 file(s): 34 lines read, 21 of them left out as overlap"* ]]
    [[ "$output" == *"13 lookups of 13 names"* ]]
}

@test "guard.sh log says when a pull from before the dated folders isn't counted" {
    fake_tv
    fake_day 2026-12-04
    printf '1793318300 A old.example allow\n' >"$T/out.old"
    mkdir -p "$T/out"
    cp "$T/out.old" "$T/out/lookups.log"
    printf '1793318400 A www.netflix.com allow\n' >"$R/var/lib/lumen/guard/lookups.log"
    guardctl log
    [ "$status" -eq 0 ]
    [[ "$output" == *"is a pull from before the dated folders, not counted"* ]]
    [[ "$output" == *"1 lookups of 1 names"* ]]
    cmp "$T/out.old" "$T/out/lookups.log"
}

@test "guard.sh log with no log on the TV says so" {
    fake_tv
    guardctl log
    [ "$status" -eq 1 ]
    [[ "$output" == *"no lookup log on the TV"* ]]
    [ ! -e "$T/out" ]
}

@test "guard.sh status shows both hashes, Guard, resolv.conf and the mount, the rules and the status file" {
    fake_tv
    cp "$PROFILES/lumen-guard" "$R/var/lib/webosbrew/init.d/lumen-guard"
    printf 'mode log\nlookups 12\n' >"$R/var/lib/lumen/guard/status"
    printf '%s\n' "$OURS" >"$R/var/lib/lumen/guard/resolv.conf"
    PATH="$T/bin:$PATH" mount --bind "$R/var/lib/lumen/guard/resolv.conf" "$R/var/lib/misc/resolv.conf"
    printf '%s\n' "$UDP_RULE" >"$T/nat"
    guardctl status
    [ "$status" -eq 0 ]
    sha=$(sha256sum <"$PROFILES/lumen-guard" | cut -d' ' -f1)
    [[ "$output" == *"this checkout: hook $sha"* ]]
    [[ "$output" == *"on the TV:    hook $sha"* ]]
    [[ "$output" == *"on the TV:    no binary"* ]]
    [[ "$output" == *"Guard: not running"* ]]
    [[ "$output" == *"$R/etc/resolv.conf:nameserver 127.0.0.2"* ]]
    [[ "$output" == *"/dev/fake $R/var/lib/misc/resolv.conf ext4"* ]]
    [[ "$output" == *"DNAT udp"*"to:127.0.0.2:53"* ]]
    [[ "$output" == *"lookups 12"* ]]
    [[ "$output" == *"no log: the hook has not run, or its log folder failed its check:"* ]]
}

@test "guard.sh status shows the hook's log and the run before, from /var/lib/lumen/log" {
    fake_tv
    mkdir -p "$R/var/lib/lumen/log"
    printf 'boot two: start\nboot two: goes through Guard\n' >"$R/var/lib/lumen/log/lumen-guard.log"
    printf 'boot one: start\nboot one: fail open\n' >"$R/var/lib/lumen/log/lumen-guard.log.1"
    guardctl status
    [ "$status" -eq 0 ]
    [[ "$output" == *"/var/lib/lumen/log/lumen-guard.log, the latest run:"*"boot two: goes through Guard"* ]]
    [[ "$output" == *"/var/lib/lumen/log/lumen-guard.log.1, the run before:"*"boot one: fail open"* ]]
    [[ "$output" != *"no log"* ]]
}

@test "guard.sh status says when Guard runs, by the pid file under /var/lib/lumen/guard" {
    fake_tv
    "$T/guard/lumen-guard" --listen 127.0.0.2:53 3>&- &
    pid=$!
    echo "$pid" >"$R/var/lib/lumen/guard/lumen-guard.pid"
    guardctl status
    kill "$pid"
    [ "$status" -eq 0 ]
    [[ "$output" == *"Guard: running, pid $pid"* ]]
    [[ "$output" == *"no mount over resolv.conf"* ]]
}

# The owner's controls (G2): the mode file, the learning window and the
# owner's own rules, written on the fake TV as Guard reads them.

@test "guard.sh block trial, on and off write and remove the mode file, root's alone" {
    fake_tv
    guardctl block trial
    [ "$status" -eq 0 ]
    [[ "$output" == *"until the TV next boots"* ]]
    m="$R/var/lib/lumen/guard/mode"
    [ "$(cat "$m")" = "block $(cat /proc/sys/kernel/random/boot_id)" ]
    [[ "$(ls -l "$m")" == "-rw-------"* ]]
    guardctl block on
    [ "$status" -eq 0 ]
    [ "$(cat "$m")" = "block" ]
    [ ! -e "$m.tmp" ]
    guardctl block off
    [ "$status" -eq 0 ]
    [ ! -e "$m" ]
    guardctl block maybe
    [ "$status" -eq 1 ]
}

@test "guard.sh tls trial, on and off write and remove the TLS file, root's alone" {
    fake_tv
    guardctl tls trial
    [ "$status" -eq 0 ]
    [[ "$output" == *"until the TV next boots"* ]]
    f="$R/var/lib/lumen/guard/tls"
    [ "$(cat "$f")" = "tls $(cat /proc/sys/kernel/random/boot_id)" ]
    [[ "$(ls -l "$f")" == "-rw-------"* ]]
    guardctl tls on
    [ "$status" -eq 0 ]
    [ "$(cat "$f")" = "tls" ]
    [ ! -e "$f.tmp" ]
    guardctl tls off
    [ "$status" -eq 0 ]
    [[ "$output" == *"in clear"* ]]
    [ ! -e "$f" ]
    guardctl tls maybe
    [ "$status" -eq 1 ]
}

@test "guard.sh block on refuses an owner file that would block a paid app" {
    fake_tv
    mkdir -p "$T/private/guard"
    printf '!=www.youtube.com\n' >"$LUMEN_GUARD_OWNER"
    guardctl block on
    [ "$status" -eq 1 ]
    [[ "$output" == *"www.youtube.com is not allowed (owner)"* ]]
    [ ! -e "$R/var/lib/lumen/guard/mode" ]
}

@test "guard.sh learn opens one window at a time, by the TV's clock, and learn stop closes it" {
    fake_tv
    guardctl learn
    [ "$status" -eq 0 ]
    [[ "$output" == *"learning for 15 minutes"* ]]
    l="$R/var/lib/lumen/guard/learn"
    read -r start end <"$l"
    [ $((end - start)) -eq 900 ]
    [[ "$(ls -l "$l")" == "-rw-------"* ]]
    guardctl learn 5
    [ "$status" -eq 1 ]
    [[ "$output" == *"already open, until $end"* ]]
    [ "$(cat "$l")" = "$start $end" ]
    guardctl learn stop
    [ "$status" -eq 0 ]
    [ ! -e "$l" ]
    guardctl learn 61
    [ "$status" -eq 1 ]
    guardctl learn soon
    [ "$status" -eq 1 ]
    # A window that has ended doesn't stop a new one.
    echo "100 200" >"$l"
    guardctl learn 1
    [ "$status" -eq 0 ]
    read -r start end <"$l"
    [ $((end - start)) -eq 60 ]
}

@test "guard.sh learned lists the names the latest window learned" {
    fake_tv
    g="$R/var/lib/lumen/guard"
    echo "2000 2900" >"$g/learn"
    printf '1999 A before.example learn\n2001 A new.example learn\n2002 AAAA new.example learn\n2003 A cdn.example learn\n2004 A www.netflix.com allow\n2005 A odd|name learn\n' >"$g/lookups.log"
    guardctl learned
    [ "$status" -eq 0 ]
    [[ "$output" == *"2  new.example"* ]]
    [[ "$output" == *"1  cdn.example"* ]]
    [[ "$output" == *"odd characters, left out"* ]]
    [[ "$output" != *"before.example"* ]]
    [[ "$output" != *"www.netflix.com"* ]]
    rm "$g/lookups.log"
    guardctl learned
    [ "$status" -eq 0 ]
    [[ "$output" == *"no names learned"* ]]
}

@test "guard.sh keep and drop change the owner's file here and push it to the TV, checked" {
    fake_tv
    guardctl keep new.example cdn.new.example
    [ "$status" -eq 0 ]
    [[ "$output" == *"kept: new.example"* ]]
    [[ "$output" == *"SHA-256 checked"* ]]
    grep -q '^=new.example  # kept ' "$LUMEN_GUARD_OWNER"
    grep -q '^=cdn.new.example  # kept ' "$LUMEN_GUARD_OWNER"
    tv="$R/var/lib/lumen/guard/owner.txt"
    cmp "$LUMEN_GUARD_OWNER" "$tv"
    [[ "$(ls -l "$tv")" == "-rw-------"* ]]
    [ ! -e "$R/var/lib/lumen/stage/guard.owner" ]
    guardctl keep new.example
    [[ "$output" == *"already kept: new.example"* ]]
    [ "$(grep -c '^=new.example' "$LUMEN_GUARD_OWNER")" -eq 1 ]
    guardctl drop new.example gone.example
    [ "$status" -eq 0 ]
    [[ "$output" == *"dropped: new.example"* ]]
    [[ "$output" == *"not in the owner's file: gone.example"* ]]
    not grep -q '^=new.example' "$LUMEN_GUARD_OWNER"
    grep -q '^=cdn.new.example' "$LUMEN_GUARD_OWNER"
    cmp "$LUMEN_GUARD_OWNER" "$tv"
    for bad in 'Up.Example' 'a b' '../x' '.x' 'x..y' "x';rm"; do
        guardctl keep "$bad"
        [ "$status" -eq 1 ]
    done
    guardctl keep
    [ "$status" -eq 1 ]
}

@test "guard.sh keep refuses a push that would block the store, and owner pull fetches the TV's copy" {
    fake_tv
    mkdir -p "$T/private/guard"
    printf '!lgtvsdp.com\n' >"$LUMEN_GUARD_OWNER"
    guardctl keep new.example
    [ "$status" -eq 1 ]
    [[ "$output" == *"us.lgtvsdp.com is not allowed (owner)"* ]]
    [ ! -e "$R/var/lib/lumen/guard/owner.txt" ]
    printf '=from-the-tv.example\n' >"$R/var/lib/lumen/guard/owner.txt"
    guardctl owner pull
    [ "$status" -eq 0 ]
    [ "$(cat "$LUMEN_GUARD_OWNER")" = "=from-the-tv.example" ]
    grep -q '^!lgtvsdp.com' "$LUMEN_GUARD_OWNER.bak"
    guardctl owner
    [ "$status" -eq 0 ]
    cmp "$LUMEN_GUARD_OWNER" "$R/var/lib/lumen/guard/owner.txt"
}
