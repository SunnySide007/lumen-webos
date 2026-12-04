#!/usr/bin/env bats
# Lumen Guard's door (profiles/privacy/lumen-guard), guard-apply.sh and
# guard-undo.sh against a fake lumen-guard (its `supervise` mode and its
# forwarder), iptables, mount, umount and sleep, and tools/guard.sh against a
# fake tools/tv.sh that keeps the TV's files in this test's folder. The
# supervisor itself, which does what the hook's shell did until M7, is
# tested in Rust against a fake TV (shell/crates/lumen-guard/src/supervise/).
# Nothing reaches a TV.

ROOT="$BATS_TEST_DIRNAME/../.."
PROFILES="$ROOT/profiles/privacy"
SUPERVISE="$ROOT/shell/crates/lumen-guard/src/supervise"
# The rules for an upstream of 192.0.2.1, as the supervisor adds them.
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
    export T CALLS REAL_SLEEP UDP_RULE TCP_RULE
    : >"$CALLS"
    mkdir -p "$T/bin" "$T/tmp" "$T/guard/rules" "$T/connman" "$T/misc" "$T/etc" "$T/mstack"
    # /var/lib/lumen and Guard's folder as on the TV: root's (here, this
    # test's user's), writable by no one else.
    mkdir -m 755 "$T/lumen"
    chmod 755 "$T/guard"

    # The scripts with every TV path moved into this test's folder, and this
    # test's user in root's place.
    for f in lumen-guard guard-apply.sh guard-undo.sh; do
        sed -e "s|/var/luna/preferences/lumen_disable|$T/lumen_disable|g" \
            -e "s|^ROOT_UID=0\$|ROOT_UID=$(id -u)|" \
            -e "s|/var/lib/lumen/log|$T/lumen/log|g" \
            -e "s|/var/lib/lumen/guard|$T/guard|g" \
            -e "s|/var/lib/lumen |$T/lumen |g" \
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
    # lumen-guard. `supervise` shows what the real supervisor shows from
    # outside: its pid in its lock file, its log made anew (the last one moved
    # to .1) or, with FAKE_NO_LOG, why not on stderr, then Guard in place
    # through the fake mount and iptables, and a fail-open on SIGTERM.
    # FAKE_SAYS makes it say that line and end instead; FAKE_STARTING, stay
    # in its start-up with nothing in place (or, =mounted, only the mount).
    # `--listen` is a forwarder, an old hook's, that runs until SIGTERM.
    cat >"$T/guard/lumen-guard" <<'EOF'
#!/bin/sh
echo "guard $*" >>"$CALLS"
if [ "$1" = supervise ]; then
    # Read before any redirection here changes them.
    in=$(readlink /proc/$$/fd/0)
    out=$(readlink /proc/$$/fd/1)
    ign=$(sed -n 's/^SigIgn:[[:space:]]*//p' /proc/$$/status)
    {
        echo "supervise stdin $in"
        echo "supervise stdout $out"
        echo "supervise sigign $ign"
    } >>"$CALLS"
    log=$T/lumen/log/lumen-guard.log
    if [ -n "${FAKE_NO_LOG:-}" ]; then
        echo "lumen-guard supervise: $T/lumen/log is writable by others (drwxrwxrwx)" >&2
        echo "lumen-guard supervise: no log: this run's output goes to /dev/null" >&2
        exec >/dev/null 2>&1
    else
        mkdir -p "$T/lumen/log"
        [ ! -e "$log" ] || mv -f "$log" "$log.1"
        exec >>"$log" 2>&1
    fi
    echo $$ >"$T/guard/supervisor.pid"
    say() {
        echo "[1793318400] lumen-guard supervise: $*"
    }
    say start
    if [ -n "${FAKE_SAYS:-}" ]; then
        say "$FAKE_SAYS"
        exit 0
    fi
    if [ -n "${FAKE_STARTING:-}" ]; then
        # =mounted: as while its check through Guard waits, before the rules.
        if [ "$FAKE_STARTING" = mounted ]; then
            printf '# Lumen Guard\nnameserver 127.0.0.2\nnameserver 127.0.0.1\n' >"$T/guard/resolv.conf"
            mount --bind "$T/guard/resolv.conf" "$T/misc/resolv.conf"
        fi
        trap 'exit 0' TERM
        while :; do "$REAL_SLEEP" 0.2 & wait $!; done
    fi
    printf '# Lumen Guard\nnameserver 127.0.0.2\nnameserver 127.0.0.1\n' >"$T/guard/resolv.conf"
    mount --bind "$T/guard/resolv.conf" "$T/misc/resolv.conf"
    # shellcheck disable=SC2086
    iptables -t nat -A OUTPUT $UDP_RULE
    # shellcheck disable=SC2086
    iptables -t nat -A OUTPUT $TCP_RULE
    say "Guard answers and resolv.conf names it: the TV's DNS goes through Guard"
    fail_open() {
        umount "$T/misc/resolv.conf"
        # shellcheck disable=SC2086
        iptables -t nat -D OUTPUT $UDP_RULE
        # shellcheck disable=SC2086
        iptables -t nat -D OUTPUT $TCP_RULE
        echo "supervisor failed open" >>"$CALLS"
        say "the supervisor was asked to stop (SIGTERM); resolv.conf is connman's, no nat rules, Guard stopped (fail open)"
        exit 0
    }
    if [ -n "${FAKE_IGNORES_TERM:-}" ]; then trap '' TERM; else trap fail_open TERM; fi
    # `wait` returns as soon as SIGTERM comes, so the trap runs at once.
    while :; do "$REAL_SLEEP" 0.2 & wait $!; done
fi
trap 'echo "guard stopped" >>"$CALLS"; exit 0' TERM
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
[ "$1" = --bind ] || exit 1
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
    for f in "$T/guard/supervisor.pid" "$T/guard/lumen-guard.pid"; do
        p=$(cat "$f" 2>/dev/null) && kill -KILL "$p" 2>/dev/null
    done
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

# FD 3 closed: what the door leaves running must not hold bats' output open.
run_door() {
    PATH="$T/bin:$PATH" run sh "$T/lumen-guard" 3>&-
}

# Waits for a line in $CALLS.
wait_call() {
    for _ in $(seq 200); do
        grep -q -- "$1" "$CALLS" 2>/dev/null && return 0
        sleep 0.05
    done
    echo "never called: $1"
    cat "$CALLS"
    return 1
}

# A running supervisor (the fake), started by hand with its lock file.
start_supervisor() {
    PATH="$T/bin:$PATH" "$T/guard/lumen-guard" supervise </dev/null >/dev/null 2>&1 3>&- &
    wait_call 'goes through Guard\|^iptables -t nat -A OUTPUT -p tcp' || true
    for _ in $(seq 200); do
        [ -s "$T/guard/supervisor.pid" ] && return 0
        sleep 0.05
    done
    return 1
}

# connman's resolv.conf is back, and nothing is mounted over it.
connmans() {
    [ "$(cat "$T/etc/resolv.conf")" = "$CONNMAN" ]
    [ ! -s "$T/mounts" ]
    [ -z "$(ls "$T/mstack")" ]
}

# The scripts without comments and with their messages blanked, so only the
# commands they run are left to check.
commands() {
    sed -e 's/^[[:space:]]*#.*//' -e 's/[[:space:]]#.*//' \
        -e 's/\(echo\) *"[^"]*"/\1 ""/g' "$1"
}

@test "the door starts the supervisor in the background, stdin and stdout /dev/null, SIGHUP ignored, and returns at once" {
    run_door
    [ "$status" -eq 0 ]
    [ -z "$output" ]
    wait_call '^supervise sigign'
    grep -qx 'guard supervise' "$CALLS"
    grep -qx 'supervise stdin /dev/null' "$CALLS"
    grep -qx 'supervise stdout /dev/null' "$CALLS"
    # SIGHUP is signal 1: the lowest bit of the ignored set.
    ign=$(sed -n 's/^supervise sigign //p' "$CALLS")
    [ $((0x$ign & 1)) -eq 1 ]
    # The door has returned; the supervisor goes on.
    for _ in $(seq 200); do
        [ -s "$T/guard/supervisor.pid" ] && break
        sleep 0.05
    done
    kill -0 "$(cat "$T/guard/supervisor.pid")"
    [ "$(grep -c '^guard ' "$CALLS")" -eq 1 ]
}

@test "with the kill switch the door does nothing at all" {
    touch "$T/lumen_disable"
    run_door
    [ "$status" -eq 0 ]
    [ -z "$output" ]
    sleep 0.3
    [ ! -s "$CALLS" ]
    [ ! -e "$T/lumen/log" ]
}

@test "without the binary the door says so and starts nothing" {
    rm "$T/guard/lumen-guard"
    run_door
    [ "$status" -eq 0 ]
    [[ "$output" == *"no $T/guard/lumen-guard, or a link; nothing done"* ]]
    [ ! -s "$CALLS" ]
}

# The door, run, says $1 and starts nothing.
door_refuses() {
    run_door
    [ "$status" -eq 0 ]
    [[ "$output" == *"$1"* ]] || {
        echo "said: $output"
        return 1
    }
    sleep 0.1
    [ ! -s "$CALLS" ]
}

@test "the door starts nothing from a binary or folder others can write, or that is a link" {
    chmod 775 "$T/guard/lumen-guard"
    door_refuses "$T/guard/lumen-guard is writable by others (-rwxrwxr-x"
    chmod 757 "$T/guard/lumen-guard"
    door_refuses "$T/guard/lumen-guard is writable by others (-rwxr-xrwx"
    chmod 755 "$T/guard/lumen-guard"
    chmod 775 "$T/guard"
    door_refuses "$T/guard is writable by others (drwxrwxr-x"
    chmod 755 "$T/guard"
    chmod 777 "$T/lumen"
    door_refuses "$T/lumen is writable by others (drwxrwxrwx"
    chmod 755 "$T/lumen"

    mv "$T/guard/lumen-guard" "$T/elsewhere"
    ln -s "$T/elsewhere" "$T/guard/lumen-guard"
    door_refuses "no $T/guard/lumen-guard, or a link; nothing done"
    rm "$T/guard/lumen-guard"
    mv "$T/elsewhere" "$T/guard/lumen-guard"
    mv "$T/lumen" "$T/lumen.real"
    ln -s "$T/lumen.real" "$T/lumen"
    door_refuses "no $T/lumen, or a link; nothing done"
    rm "$T/lumen"
    mv "$T/lumen.real" "$T/lumen"

    chmod 644 "$T/guard/lumen-guard"
    door_refuses "$T/guard/lumen-guard is not a program; nothing done"
    chmod 755 "$T/guard/lumen-guard"
    rm "$T/guard/lumen-guard"
    mkdir -m 755 "$T/guard/lumen-guard"
    door_refuses "$T/guard/lumen-guard is not a program; nothing done"
}

@test "the door starts nothing that is not root's" {
    sed -i "s|^ROOT_UID=.*|ROOT_UID=$(($(id -u) + 1))|" "$T/lumen-guard"
    door_refuses "$T/lumen is owned by uid $(id -u), not root; nothing done"
}

@test "the door runs only the supervisor: no mount, rule, file written or /tmp" {
    door="$PROFILES/lumen-guard"
    code=$(commands "$door")
    not grep -Eq '\b(mount|umount|iptables|initctl|luna-send|reboot|rm|mv|cp|mkdir|ln|chmod)\b' <<<"$code"
    not grep -q /tmp <<<"$code"
    # Its lines that do anything: the kill switch, the checks of the folders
    # and the binary, the hangup ignored, and the supervisor in the background.
    run grep -Ev '^($|#|KILL=|DIR=|BIN=|ROOT_UID=|echo |exit 0$|fi$|done$|esac$|;;$|\*\)$)' \
        <(sed 's/^[[:space:]]*//' "$door")
    want=(
        '[ -e "$KILL" ] && exit 0'
        'for f in /var/lib/lumen "$DIR" "$BIN"; do'
        'if [ ! -e "$f" ] || [ -L "$f" ]; then'
        'set -- $(ls -ldn "$f")'
        'case $1 in'
        '?????[!w]??[!w]*) ;;'
        'if [ "$3" != "$ROOT_UID" ]; then'
        'if [ ! -f "$BIN" ] || [ ! -x "$BIN" ]; then'
        "trap '' HUP"
        '"$BIN" supervise </dev/null >/dev/null &'
    )
    for i in "${!want[@]}"; do
        [ "${lines[$i]}" = "${want[$i]}" ] || {
            echo "line $i: ${lines[$i]}, not ${want[$i]}"
            return 1
        }
    done
    [ "${#lines[@]}" -eq "${#want[@]}" ]
    # The supervisor checks the same kill switch and folders, and runs from
    # the same path.
    const() {
        sed -n "s/^pub const $1: &str = \"\(.*\)\";\$/\1/p" "$SUPERVISE/mod.rs"
    }
    grep -qxF "KILL=$(const KILL)" "$door"
    grep -qxF "DIR=$(const DIR)" "$door"
    grep -qxF 'BIN=$DIR/lumen-guard' "$door"
    [ "$(const BIN)" = "$(const DIR)/lumen-guard" ]
    [ "$(const LUMEN)" = /var/lib/lumen ]
    grep -qxF 'ROOT_UID=0' "$door"
}

@test "guard-apply.sh runs the pushed door and reports Guard running, with resolv.conf, the mount and the rules" {
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 0 ]
    [[ "$output" == *"lumen-guard supervise: start"* ]]
    [[ "$output" == *"goes through Guard"* ]]
    [[ "$output" == *"nameserver 127.0.0.2"* ]]
    [[ "$output" == *"/dev/fake $T/misc/resolv.conf ext4"* ]]
    [[ "$output" == *"to:127.0.0.2:53"* ]]
    [[ "$output" == *"guard: running"* ]]
    grep -qx 'guard supervise' "$CALLS"

    # Run twice, it starts nothing, and the running supervisor's log stays.
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 0 ]
    [[ "$output" == *"guard: the supervisor already runs (pid $(cat "$T/guard/supervisor.pid")); nothing done"* ]]
    [[ "$output" == *"guard: running"* ]]
    [ "$(grep -c '^guard supervise' "$CALLS")" -eq 1 ]
    [ "$(grep -c '^mount --bind ' "$CALLS")" -eq 1 ]
    [ ! -e "$T/lumen/log/lumen-guard.log.1" ]
}

@test "guard-apply.sh says when this run left no log, and why, even with an earlier run's log there" {
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 0 ]
    kill "$(cat "$T/guard/supervisor.pid")"
    wait_call '^supervisor failed open'
    FAKE_NO_LOG=1 PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    # The supervisor's reason, on the door's stderr.
    [[ "$output" == *"$T/lumen/log is writable by others"* ]]
    [[ "$output" == *"guard: no log from this run"* ]]
    [[ "$output" == *"$T/lumen/log"* ]]
}

@test "guard-apply.sh reports a start that failed open" {
    FAKE_SAYS="no upstream resolver (''); Guard not started, nothing changed (fail open)" \
        PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"no upstream resolver"* ]]
    [[ "$output" == *"$CONNMAN"* ]]
    [[ "$output" == *"no mount over resolv.conf"* ]]
    [[ "$output" == *"guard: not running; resolv.conf is connman's, no nat rules"* ]]
}

@test "guard-apply.sh starts nothing beside a Guard with no supervisor, and says what takes it down" {
    # An old hook's Guard: no supervisor, only its pid file.
    "$T/guard/lumen-guard" --listen 127.0.0.2:53 3>&- &
    g=$!
    echo "$g" >"$T/guard/lumen-guard.pid"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"guard: Guard (pid $g) runs with no supervisor; tools/guard.sh remove or guard-undo.sh first"* ]]
    [[ "$output" == *"guard: not started; a Guard with no supervisor runs"* ]]
    not grep -q '^guard supervise' "$CALLS"
    kill -0 "$g"
    kill "$g"
}

@test "guard-apply.sh says when the supervisor is still starting, and so does a second run" {
    FAKE_STARTING=1 PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"lumen-guard supervise: start"* ]]
    [[ "$output" == *"guard: still starting; tools/guard.sh status says when Guard is in place"* ]]
    spid=$(cat "$T/guard/supervisor.pid")
    kill -0 "$spid"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"guard: the supervisor (pid $spid) is still starting: Guard is not in place yet; nothing done"* ]]
    [[ "$output" == *"guard: still starting"* ]]
    [ "$(grep -c '^guard supervise' "$CALLS")" -eq 1 ]
}

@test "guard-apply.sh counts the mount without the rules as still starting" {
    FAKE_STARTING=mounted PATH="$T/bin:$PATH" "$T/guard/lumen-guard" supervise </dev/null >/dev/null 2>&1 3>&- &
    wait_call '^mount --bind '
    spid=$(cat "$T/guard/supervisor.pid")
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"guard: the supervisor (pid $spid) is still starting: Guard is not in place yet; nothing done"* ]]
    # With one rule in, still not; with both, it runs.
    echo "$UDP_RULE" >"$T/nat"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"is still starting"* ]]
    echo "$TCP_RULE" >>"$T/nat"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 0 ]
    [[ "$output" == *"guard: the supervisor already runs (pid $spid); nothing done"* ]]
}

@test "guard-apply.sh runs the pushed door only from folders and a file that are root's alone" {
    chmod 666 "$T/guard/boot-hook"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"guard: $T/guard/boot-hook is writable by others (-rw-rw-rw-"*"; nothing run"* ]]
    chmod 644 "$T/guard/boot-hook"
    mv "$T/guard/boot-hook" "$T/hook.real"
    ln -s "$T/hook.real" "$T/guard/boot-hook"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"guard: no $T/guard/boot-hook, or a link; nothing run"* ]]
    rm "$T/guard/boot-hook"
    mv "$T/hook.real" "$T/guard/boot-hook"
    chmod 775 "$T/guard"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"guard: $T/guard is writable by others (drwxrwxr-x"* ]]
    chmod 755 "$T/guard"
    sed -i "s|^ROOT_UID=.*|ROOT_UID=$(($(id -u) + 1))|" "$T/guard-apply.sh"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" == *"guard: $T/lumen is owned by uid $(id -u), not root; nothing run"* ]]
    not grep -q '^guard supervise' "$CALLS"
}

@test "guard-apply.sh and guard-undo.sh count only root's processes as the supervisor or Guard" {
    for f in guard-apply.sh guard-undo.sh; do
        sed -i "s|^ROOT_UID=.*|ROOT_UID=$(($(id -u) + 1))|" "$T/$f"
    done
    FAKE_STARTING=1 PATH="$T/bin:$PATH" "$T/guard/lumen-guard" supervise </dev/null >/dev/null 2>&1 3>&- &
    "$T/guard/lumen-guard" --listen 127.0.0.2:53 3>&- &
    g=$!
    echo "$g" >"$T/guard/lumen-guard.pid"
    for _ in $(seq 200); do
        [ -s "$T/guard/supervisor.pid" ] && break
        sleep 0.05
    done
    spid=$(cat "$T/guard/supervisor.pid")
    PATH="$T/bin:$PATH" run sh "$T/guard-undo.sh"
    [ "$status" -eq 0 ]
    [[ "$output" == *"no supervisor running"* ]]
    [[ "$output" == *"Guard not running"* ]]
    kill -0 "$spid"
    kill -0 "$g"
    # guard-apply.sh sees neither, so it goes on to start one, and gets as
    # far as the folders, which by the same uid are not root's.
    echo "$g" >"$T/guard/lumen-guard.pid"
    PATH="$T/bin:$PATH" run sh "$T/guard-apply.sh" 3>&-
    [ "$status" -eq 1 ]
    [[ "$output" != *"runs with no supervisor"* ]]
    [[ "$output" != *"already runs"* ]]
    [[ "$output" != *"still starting"* ]]
    [[ "$output" == *"not root; nothing run"* ]]
    kill "$g"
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

@test "guard-undo.sh asks a running supervisor to fail open, waits for it, then finds nothing left" {
    start_supervisor
    spid=$(cat "$T/guard/supervisor.pid")
    PATH="$T/bin:$PATH" run sh "$T/guard-undo.sh"
    [ "$status" -eq 0 ]
    [[ "$output" == *"the supervisor (pid $spid) failed open and ended"* ]]
    [[ "$output" == *"nothing mounted over $T/misc/resolv.conf"* ]]
    [[ "$output" == *"no nat rules to 127.0.0.2:53"* ]]
    [[ "$output" == *"Guard not running"* ]]
    [[ "${lines[-1]}" == "$CONNMAN" ]]
    connmans
    [ ! -s "$T/nat" ]
    not kill -0 "$spid" 2>/dev/null
    # Its own steps came after the supervisor had failed open, and found
    # nothing to do: the one unmount and the two deletes are the supervisor's.
    [ "$(first '^supervisor failed open')" -lt "$(first '-t nat -S OUTPUT')" ]
    [ "$(grep -c '^umount ' "$CALLS")" -eq 1 ]
    [ "$(grep -c -- '-t nat -D' "$CALLS")" -eq 2 ]
}

@test "guard-undo.sh goes on without a supervisor that won't end, and undoes everything itself" {
    FAKE_IGNORES_TERM=1 start_supervisor
    spid=$(cat "$T/guard/supervisor.pid")
    PATH="$T/bin:$PATH" run sh "$T/guard-undo.sh"
    [ "$status" -eq 0 ]
    [[ "$output" == *"the supervisor (pid $spid) still runs after 30 s; undoing without it"* ]]
    [[ "$output" == *"nothing mounted over $T/misc/resolv.conf"* ]]
    [[ "$output" == *"no nat rules to 127.0.0.2:53"* ]]
    connmans
    [ ! -s "$T/nat" ]
}

@test "guard-undo.sh, with no supervisor, unmounts every copy, then removes Guard's rules, then stops Guard, and shows connman's file" {
    printf '%s\n' "$OURS" >"$T/guard/resolv.conf"
    PATH="$T/bin:$PATH" mount --bind "$T/guard/resolv.conf" "$T/misc/resolv.conf"
    # A second copy /proc/mounts doesn't list is still found: connman's path
    # shows Guard's file.
    FAKE_MOUNT_UNLISTED=1 PATH="$T/bin:$PATH" mount --bind "$T/guard/resolv.conf" "$T/misc/resolv.conf"
    printf '%s\n%s\n%s\n' "$UDP_RULE" "$UDP_RULE" "$TCP_RULE" >"$T/nat"
    other='-p udp --dport 53 -j DNAT --to-destination 192.0.2.99:53'
    echo "$other" >>"$T/nat"
    # An old hook's Guard: no supervisor, only its pid file.
    "$T/guard/lumen-guard" --listen 127.0.0.2:53 3>&- &
    echo $! >"$T/guard/lumen-guard.pid"
    PATH="$T/bin:$PATH" run sh "$T/guard-undo.sh"
    [ "$status" -eq 0 ]
    [[ "$output" == *"no supervisor running"* ]]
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

@test "guard-undo.sh deletes a rule iptables won't take back by its spec by its number" {
    printf '%s\n%s\n' "$UDP_RULE" "$TCP_RULE" >"$T/nat"
    FAKE_DELETE_BY_SPEC_FAILS=1 PATH="$T/bin:$PATH" run sh "$T/guard-undo.sh"
    [ "$status" -eq 0 ]
    [[ "$output" == *"no nat rules to 127.0.0.2:53"* ]]
    [ ! -s "$T/nat" ]
    [ "$(grep -c -- '-t nat -D OUTPUT [0-9]' "$CALLS")" -eq 2 ]
}

@test "guard-undo.sh with nothing to undo says so" {
    PATH="$T/bin:$PATH" run sh "$T/guard-undo.sh"
    [ "$status" -eq 0 ]
    [[ "$output" == *"no supervisor running"* ]]
    [[ "$output" == *"nothing mounted over"* ]]
    [[ "$output" == *"no nat rules to 127.0.0.2:53"* ]]
    [[ "$output" == *"Guard not running"* ]]
    not grep -q '^umount\|-t nat -D' "$CALLS"
}

@test "guard-undo.sh leaves other programs its pid files name alone" {
    # Command lines that name the paths, as a shell's would.
    sh -c 'sleep 5; :' "$T/guard/lumen-guard" 3>&- &
    other=$!
    echo "$other" >"$T/guard/lumen-guard.pid"
    echo "$other" >"$T/guard/supervisor.pid"
    PATH="$T/bin:$PATH" run sh "$T/guard-undo.sh"
    [ "$status" -eq 0 ]
    [[ "$output" == *"no supervisor running"* ]]
    [[ "$output" == *"Guard not running"* ]]
    kill -0 "$other"
    kill "$other"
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

@test "guard-undo.sh's paths and the rules it removes are the supervisor's" {
    undo="$PROFILES/guard-undo.sh"
    const() {
        sed -n "s/^pub const $1: &str = \"\(.*\)\";\$/\1/p" "$SUPERVISE/mod.rs"
    }
    [ "$(const DIR)" = /var/lib/lumen/guard ]
    grep -qxF "DIR=$(const DIR)" "$undo"
    for pair in "PIDFILE PID_FILE" "SUPERVISOR LOCK" "OURS OURS"; do
        set -- $pair
        [ "$(const "$2")" = "$(const DIR)/$(sed -n "s|^$1=\\\$DIR/||p" "$undo")" ] || {
            echo "$1 differs from the supervisor's $2"
            return 1
        }
    done
    grep -qxF "RESOLV=$(const RESOLV)" "$undo"
    grep -qxF "LISTEN=$(const LISTEN)" "$undo"
    # The supervisor's rule ends in what remove_rules looks for.
    grep -qF '"--to-destination",' "$SUPERVISE/mod.rs"
    grep -qF 'sed -n "s/^-A \(OUTPUT .* --to-destination $LISTEN\)\$/\1/p"' "$undo"
}

# tools/guard.sh against a fake tv.sh: `push` copies into $R, `run` and
# `script` run here with /tmp/, /var/lib/, /etc/resolv.conf and /proc/mounts
# moved under $R and $T and this test's user in root's place, and the hook's
# own path is only recorded.
fake_tv() {
    R="$T/tv"
    mkdir -p "$R/tmp" "$R/var/lib/webosbrew/init.d" "$R/var/lib/misc" "$R/var/lib/lumen/guard" "$R/etc"
    chmod 755 "$R/var/lib/lumen" "$R/var/lib/lumen/guard"
    echo "$CONNMAN" >"$R/var/lib/misc/resolv.conf"
    ln -s "$R/var/lib/misc/resolv.conf" "$R/etc/resolv.conf"
    cat >"$T/tv.sh" <<'EOF'
#!/bin/sh
printf '%s|%s|%s\n' "$1" "$2" "${3:-}" >>"$CALLS"
on_tv() {
    sed -e "s|/tmp/|$R/tmp/|g" -e "s|/var/lib/|$R/var/lib/|g" \
        -e "s|/etc/resolv.conf|$R/etc/resolv.conf|g" -e "s|/proc/mounts|$T/mounts|g" \
        -e "s|root_uid=0|root_uid=$(id -u)|g" -e "s|^ROOT_UID=0\$|ROOT_UID=$(id -u)|"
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

@test "guard.sh push stops, and pushes nothing, when a folder the door checks would make it start nothing" {
    fake_tv
    l="$R/var/lib/lumen"
    chmod 775 "$l/guard"
    guardctl push
    [ "$status" -eq 1 ]
    [[ "$output" == *"/var/lib/lumen/guard is writable by others (drwxrwxr-x"*"fix it on the TV (for example chmod go-w), then push again"* ]]
    chmod 755 "$l/guard"
    chmod 757 "$l"
    guardctl push
    [ "$status" -eq 1 ]
    [[ "$output" == *"/var/lib/lumen is writable by others (drwxr-xrwx"* ]]
    chmod 755 "$l"
    mv "$l/guard" "$l/guard.real"
    ln -s "$l/guard.real" "$l/guard"
    guardctl push
    [ "$status" -eq 1 ]
    [[ "$output" == *"/var/lib/lumen/guard is a link, or not a folder"* ]]
    rm "$l/guard"
    mv "$l/guard.real" "$l/guard"
    sed -i "s|root_uid=\$(id -u)|root_uid=$(($(id -u) + 1))|" "$T/tv.sh"
    guardctl push
    [ "$status" -eq 1 ]
    [[ "$output" == *"/var/lib/lumen is owned by uid $(id -u), not root"* ]]
    not grep -q '^push|' "$CALLS"
    [ -z "$(ls -A "$l/guard")" ]
}

@test "guard.sh push only checks the folders, and makes Guard's, root's, when it isn't there yet" {
    fake_tv
    rmdir "$R/var/lib/lumen/guard"
    guardctl push
    [ "$status" -eq 0 ]
    [[ "$output" == *"SHA-256 checked"* ]]
    [ "$(stat -c '%a %u' "$R/var/lib/lumen/guard")" = "755 $(id -u)" ]
    # The check itself makes and changes nothing: only push's own copy does.
    grep -qx 'run|root_uid=0' "$CALLS"
    check=$(sed -n '/^run|root_uid=0$/,/done|$/p' "$CALLS")
    [[ "$check" == *"for f in /var/lib/lumen /var/lib/lumen/guard"* ]]
    not grep -Eq '\b(mkdir|chmod|chown|rm|mv|cp|touch)\b' <<<"$check"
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
    [[ "$output" == *"Supervisor: not running"* ]]
    [[ "$output" != *"Supervisor, last line"* ]]
    [[ "$output" == *"no log: the supervisor has not run, or its log folder failed its check:"* ]]
}

@test "guard.sh status shows the supervisor, by its lock file, starting until Guard is in place, and its log's last line" {
    fake_tv
    # A process whose command line is the supervisor's, as /proc shows it.
    sh -c "sleep 5; :" lumen-guard supervise 3>&- &
    pid=$!
    echo "$pid" >"$R/var/lib/lumen/guard/supervisor.pid"
    mkdir -p "$R/var/lib/lumen/log"
    {
        echo "[1793318400] lumen-guard supervise: start"
        echo "[1793318401] lumen-guard: listening on 127.0.0.2:53"
        echo "[1793318410] lumen-guard supervise: Guard answers and resolv.conf names it: the TV's DNS goes through Guard"
        echo "[1793318420] lumen-guard: a line of Guard's own"
    } >"$R/var/lib/lumen/log/lumen-guard.log"
    guardctl status
    [ "$status" -eq 0 ]
    [[ "$output" == *"Supervisor: starting, pid $pid (Guard is not in place yet)"* ]]
    printf '%s\n' "$OURS" >"$R/var/lib/lumen/guard/resolv.conf"
    PATH="$T/bin:$PATH" mount --bind "$R/var/lib/lumen/guard/resolv.conf" "$R/var/lib/misc/resolv.conf"
    # The mount alone: its check through Guard still waits, no rules yet.
    guardctl status
    [ "$status" -eq 0 ]
    [[ "$output" == *"Supervisor: starting, pid $pid"* ]]
    printf '%s\n%s\n' "$UDP_RULE" "$TCP_RULE" >"$T/nat"
    guardctl status
    kill "$pid"
    [ "$status" -eq 0 ]
    [[ "$output" == *"Supervisor: running, pid $pid"* ]]
    [[ "$output" == *"Supervisor, last line: [1793318410] lumen-guard supervise: Guard answers"* ]]
}

@test "guard.sh status counts a lock file naming another program, or not root's, as no supervisor" {
    fake_tv
    sh -c "sleep 5; :" something else 3>&- &
    pid=$!
    echo "$pid" >"$R/var/lib/lumen/guard/supervisor.pid"
    guardctl status
    kill "$pid"
    [ "$status" -eq 0 ]
    [[ "$output" == *"Supervisor: not running"* ]]
    sh -c "sleep 5; :" lumen-guard supervise 3>&- &
    pid=$!
    echo "$pid" >"$R/var/lib/lumen/guard/supervisor.pid"
    sed -i "s|root_uid=\$(id -u)|root_uid=$(($(id -u) + 1))|" "$T/tv.sh"
    guardctl status
    kill "$pid"
    [ "$status" -eq 0 ]
    [[ "$output" == *"Supervisor: not running"* ]]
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

@test "guard.sh status says when Guard runs, by the pid file under /var/lib/lumen/guard, and when it has no supervisor" {
    fake_tv
    "$T/guard/lumen-guard" --listen 127.0.0.2:53 3>&- &
    pid=$!
    echo "$pid" >"$R/var/lib/lumen/guard/lumen-guard.pid"
    guardctl status
    [ "$status" -eq 0 ]
    [[ "$output" == *"Guard: running, pid $pid"* ]]
    [[ "$output" == *"Guard runs with no supervisor; tools/guard.sh remove or guard-undo.sh first"* ]]
    [[ "$output" == *"no mount over resolv.conf"* ]]
    sh -c "sleep 5; :" lumen-guard supervise 3>&- &
    spid=$!
    echo "$spid" >"$R/var/lib/lumen/guard/supervisor.pid"
    guardctl status
    kill "$pid" "$spid"
    [ "$status" -eq 0 ]
    [[ "$output" == *"Guard: running, pid $pid"* ]]
    [[ "$output" != *"no supervisor"* ]]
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
