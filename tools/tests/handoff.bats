#!/usr/bin/env bats
# tools/handoff.sh and tools/handoff/*.sh against a fake tools/tv.sh that
# keeps the TV's files in this test's folder and takes this PC's key while
# authorized_keys holds it, as dropbear would, and a fake python that plays
# tools/handoff/telnet.py (tools/tests/test_handoff_telnet.py tests that one).
# The keys are real, made for this run. Nothing reaches a TV or a network.

setup_file() {
    K="$BATS_FILE_TMPDIR/keys"
    mkdir -p "$K"
    for name in me old new; do
        ssh-keygen -q -t ed25519 -N '' -C "lumen-tv-$name" -f "$K/$name" </dev/null
    done
    ssh-keygen -q -t ed25519 -N '' -C lumen-remote -f "$K/remote" </dev/null
}

setup() {
    T="$BATS_TEST_TMPDIR"
    K="$BATS_FILE_TMPDIR/keys"
    R="$T/tv"
    CALLS="$T/calls"
    AK="$R/home/root/.ssh/authorized_keys"
    REPO="$T/repo"
    : >"$CALLS"
    mkdir -p "$T/bin" "$T/home" "$R/home/root/.ssh" "$R/var/luna/preferences" "$R/proc/1" "$R/proc/4242" "$REPO"
    chmod 700 "$R/home/root/.ssh"
    printf 'init\0' >"$R/proc/1/cmdline"
    printf 'telnetd\0-l\0/bin/sh\0' >"$R/proc/4242/cmdline"
    ME=$(cat "$K/me.pub")
    OLD=$(cat "$K/old.pub")
    NEW=$(cat "$K/new.pub")
    REMOTE="restrict,command=\"/var/lib/lumen/remote/lumen-ctl serve\" ssh-ed25519 $(cut -d' ' -f2 "$K/remote.pub") lumen-remote"
    git init -q "$REPO"
    git -C "$REPO" config core.hooksPath .githooks
    printf 'TV_HOST=192.0.2.7\nTV_KEY=%s\n' "$K/me" >"$REPO/.env"
    echo open >"$T/ssh"
    echo closed >"$T/telnet"

    # check passes while authorized_keys holds this PC's key; run and script
    # run here, with the TV's paths moved under $R, and kill only says what
    # it would stop. FAKE_SCRIPT_FAILS drops the connection under script.
    cat >"$T/tv.sh" <<'EOF'
#!/bin/sh
printf '%s|%s\n' "$1" "${2:-}" >>"$CALLS"
on_tv() {
    sed -e "s|/home/root/|$R/home/root/|g" -e "s|/var/luna/|$R/var/luna/|g" \
        -e "s|/proc/|$R/proc/|g" -e 's/^\([[:space:]]*\)kill /\1echo would kill /'
}
case $1 in
    check)
        if grep -qF "$(cut -d' ' -f2 "$ME_PUB")" "$R/home/root/.ssh/authorized_keys" 2>/dev/null; then
            echo "connected as root to LGwebOSTV"
        else
            echo "root@192.0.2.7: Permission denied (publickey)." >&2
            exit 255
        fi
        ;;
    run) sh -c "$(printf '%s\n' "$2" | on_tv)" ;;
    script)
        if [ -n "${FAKE_SCRIPT_FAILS:-}" ]; then
            echo "Connection to 192.0.2.7 closed by remote host." >&2
            exit 255
        fi
        on_tv <"$2" >"$T/script.sh" && sh "$T/script.sh" </dev/null
        ;;
    *) exit 3 ;;
esac
EOF
    # Python's version checks pass. Telnet answers while $T/telnet says open
    # and the flag that turns it off is not there (or FAKE_TELNET_STAYS says
    # it answers anyway); SSH while $T/ssh says open. addkey adds the key's
    # line as telnet.py does, or FAKE_ADDKEY_ADDS's, then sends handoff.sh
    # FAKE_ADDKEY_SIGNAL if set, as a Ctrl-C would.
    cat >"$T/bin/python" <<'EOF'
#!/bin/sh
[ "$1" = -I ] && shift
if [ "$1" = -c ]; then
    case $2 in *print*) echo "Python 3.12.3" ;; esac
    exit 0
fi
echo "python|$*" >>"$CALLS"
ak=$R/home/root/.ssh/authorized_keys
case $2 in
    probe)
        if [ "${4:-23}" = 23 ]; then
            [ "$(cat "$T/telnet")" = open ] &&
                { [ -n "${FAKE_TELNET_STAYS:-}" ] || [ ! -e "$R/var/luna/preferences/webosbrew_telnet_disabled" ]; }
        else
            [ "$(cat "$T/ssh")" = open ]
        fi
        ;;
    addkey)
        if [ -n "${FAKE_ADDKEY_FAILS:-}" ]; then
            echo "telnet.py: the TV did not confirm the key; what it said:" >&2
            exit 1
        fi
        cp -p "$ak" "$ak.before-rekey-$5"
        printf '\n%s\n' "$(cat "${FAKE_ADDKEY_ADDS:-$4}")" >>"$ak"
        echo "the TV says keys: $(grep -c . "$ak")"
        if [ -n "${FAKE_ADDKEY_SIGNAL:-}" ]; then
            kill -s "$FAKE_ADDKEY_SIGNAL" "$PPID"
        fi
        ;;
    *) exit 2 ;;
esac
EOF
    printf '#!/bin/sh\n[ -z "${FAKE_DOCKER_DOWN:-}" ]\n' >"$T/bin/docker"
    # rekey's waits for port 23 to close take no time here.
    printf '#!/bin/sh\nexit 0\n' >"$T/bin/sleep"
    chmod +x "$T/tv.sh" "$T/bin/python" "$T/bin/docker" "$T/bin/sleep"
    REAL_TAR=$(command -v tar)
    export T R CALLS ME_PUB="$K/me.pub" HOME="$T/home" PYTHON="$T/bin/python" REAL_TAR
    export LUMEN_TV_SH="$T/tv.sh" LUMEN_HANDOFF_REPO="$REPO" LUMEN_BACKUP_DIR="$T/backups"
    unset LUMEN_ENV_FILE LUMEN_HANDOFF_PASS LUMEN_REMOTE_KEYDIR
}

handoff() {
    PATH="$T/bin:$PATH" run "$BATS_TEST_DIRNAME/../handoff.sh" "$@"
}

fp() {
    ssh-keygen -l -E sha256 -f "$1" | cut -d' ' -f2
}

no_copies() {
    [ -z "$(find "$R/home/root/.ssh" -name 'authorized_keys.before-*')" ]
}

# never PATTERN: no call to the fake tv.sh or python matched PATTERN. (A
# negated command, ! grep, never fails a test: errexit ignores it.)
never() {
    [ "$(grep -c -- "$1" "$CALLS" || true)" = 0 ]
}

# The files outside git, as a PC that has run Lumen has them.
pieces() {
    mkdir -p "$1/private/guard" "$1/tools/out/bench/last-good" "$1/tools/out/handoff/import-x" \
        "$1/shell/assets/art-owner"
    echo "allow example.com" >"$1/private/guard/owner.txt"
    echo "ipk bytes" >"$1/tools/out/bench/last-good/lumen.ipk"
    echo "left by an import" >"$1/tools/out/handoff/import-x/stale"
    echo "art" >"$1/shell/assets/art-owner/one.jpg"
}

# seal DIR FILE: DIR as an archive, encrypted as export does it.
seal() {
    (cd "$1" && tar -czf - .) |
        openssl enc -aes-256-cbc -pbkdf2 -iter 600000 -md sha256 -salt -pass env:LUMEN_HANDOFF_PASS -out "$2"
}

# unseal FILE DIR: an export, opened into DIR.
unseal() {
    mkdir -p "$2"
    openssl enc -d -aes-256-cbc -pbkdf2 -iter 600000 -md sha256 -pass env:LUMEN_HANDOFF_PASS -in "$1" |
        tar -xzf - -C "$2"
}

# fake_tar deref|unread: a tar in front of the real one. deref copies what
# a link points to, as Git Bash's tar -x does with every link it unpacks.
# unread copies what it can of export's list, then fails as tar does on a
# file it cannot open (the tests run as root in the container, whom no file
# mode stops).
fake_tar() {
    case $1 in
        deref) printf '#!/bin/sh\nexec "$REAL_TAR" -h "$@"\n' >"$T/bin/tar" ;;
        unread)
            cat >"$T/bin/tar" <<'EOF'
#!/bin/sh
case " $* " in
    *" --no-recursion "*)
        "$REAL_TAR" "$@"
        echo "tar: private/guard/owner.txt: Cannot open: Permission denied" >&2
        exit 2
        ;;
esac
exec "$REAL_TAR" "$@"
EOF
            ;;
    esac
    chmod +x "$T/bin/tar"
}

# no_temp: add.sh and forget.sh left no copy of their own behind.
no_temp() {
    [ -z "$(find "$R/home/root/.ssh" -name 'authorized_keys.lumen-new.*')" ]
}

@test "an unknown command fails with usage and runs nothing" {
    handoff frobnicate
    [ "$status" -eq 1 ]
    [[ "$output" == *"unknown command: frobnicate"* ]]
    [[ "$output" == *"tools/handoff.sh rekey"* ]]
    [ ! -s "$CALLS" ]
}

@test "keys lists each key by fingerprint, and marks this PC's and Lumen Remote's" {
    printf '%s\n%s\n%s\n  # %s\n' "$OLD" "$REMOTE" "$ME" "$NEW" >"$AK"
    handoff keys
    [ "$status" -eq 0 ]
    [ "${lines[1]}" = "  line 1   $(fp "$K/old.pub")  ed25519  lumen-tv-old" ]
    [ "${lines[2]}" = "  line 2   $(fp "$K/remote.pub")  ed25519  lumen-remote   <- Lumen Remote (tools/remote.sh remove takes it out)" ]
    [ "${lines[3]}" = "  line 3   $(fp "$K/me.pub")  ed25519  lumen-tv-me   <- this PC" ]
    # A line commented out holds no key.
    [ "${#lines[@]}" -eq 5 ]
    [[ "$output" != *lumen-tv-new* ]]
}

@test "forget takes out a dead PC's key, and keeps every other line and the file as it was" {
    printf '%s\n%s\n%s\n' "$OLD" "$REMOTE" "$ME" >"$AK"
    before=$(cat "$AK")
    handoff forget "$(fp "$K/old.pub")"
    [ "$status" -eq 0 ]
    [ "$(cat "$AK")" = "$(printf '%s\n%s' "$REMOTE" "$ME")" ]
    [ "$(cat "$R"/home/root/.ssh/authorized_keys.before-forget-*)" = "$before" ]
    [[ "$output" == *"taking out $(fp "$K/old.pub") (lumen-tv-old)"* ]]
    [[ "$output" == *"this PC's key still works"* ]]
}

@test "forget refuses this PC's own key, and Lumen Remote's" {
    printf '%s\n%s\n%s\n' "$OLD" "$REMOTE" "$ME" >"$AK"
    before=$(cat "$AK")
    handoff forget "$(fp "$K/me.pub")"
    [ "$status" -eq 1 ]
    [[ "$output" == *"is this PC's own key"* ]]
    handoff forget "$(fp "$K/remote.pub")"
    [ "$status" -eq 1 ]
    [[ "$output" == *"tools/remote.sh remove takes it out"* ]]
    [ "$(cat "$AK")" = "$before" ]
    no_copies
}

@test "forget refuses a fingerprint the TV does not have, and what is not a fingerprint" {
    printf '%s\n%s\n' "$OLD" "$ME" >"$AK"
    handoff forget "$(fp "$K/new.pub")"
    [ "$status" -eq 1 ]
    [[ "$output" == *"has the fingerprint $(fp "$K/new.pub")"* ]]
    for bad in lumen-tv-old SHA256:short "SHA256:$(printf '%043d' 0 | tr 0 '!')"; do
        handoff forget "$bad"
        [ "$status" -eq 1 ]
        [[ "$output" == *"not a fingerprint"* ]]
    done
    never '^script|'
    no_copies
}

@test "forget changes nothing when this PC's key is not in the file" {
    printf '%s\n%s\n' "$OLD" "$NEW" >"$AK"
    before=$(cat "$AK")
    handoff forget "$(fp "$K/old.pub")"
    [ "$status" -eq 1 ]
    [[ "$output" == *"the key of the PC running this is not in"* ]]
    [ "$(cat "$AK")" = "$before" ]
    # Nor when it is there only in a line commented out.
    printf '%s\n# %s\n' "$OLD" "$ME" >"$AK"
    before=$(cat "$AK")
    handoff forget "$(fp "$K/old.pub")"
    [ "$status" -eq 1 ]
    [[ "$output" == *"the key of the PC running this is not in"* ]]
    [ "$(cat "$AK")" = "$before" ]
    no_copies
    no_temp
}

@test "forget, rekey, keys and check go by the key SSH logs in with, not a .pub that holds another" {
    cp "$K/me" "$T/mixed"
    cp "$K/old.pub" "$T/mixed.pub"
    printf 'TV_HOST=192.0.2.7\nTV_KEY=%s\n' "$T/mixed" >"$REPO/.env"
    printf '%s\n%s\n' "$OLD" "$ME" >"$AK"
    before=$(cat "$AK")
    # The key SSH uses is me's: the .pub would let forget take it out.
    handoff forget "$(fp "$K/me.pub")"
    [ "$status" -eq 1 ]
    [[ "$output" == *"$T/mixed.pub holds another key than $T/mixed, the one SSH logs in with"* ]]
    echo open >"$T/telnet"
    handoff rekey
    [ "$status" -eq 1 ]
    [[ "$output" == *"$T/mixed.pub holds another key"* ]]
    handoff check
    [ "$status" -eq 1 ]
    [[ "$output" == *"  missing  this PC's TV key: $T/mixed.pub holds another key"* ]]
    handoff keys
    [ "$status" -eq 0 ]
    [[ "$output" == *"no key is marked as this PC's"* ]]
    [[ "$output" != *"<- this PC"* ]]
    [ "$(cat "$AK")" = "$before" ]
    never '^script|'
    never addkey
    no_copies
}

@test "add puts another PC's key last, once, and keeps the file as it was" {
    printf '%s\n%s\n' "$ME" "$OLD" >"$AK"
    before=$(cat "$AK")
    handoff add "$K/new.pub"
    [ "$status" -eq 0 ]
    [ "$(cat "$AK")" = "$(printf '%s\n%s\n%s' "$ME" "$OLD" "$NEW")" ]
    [ "$(cat "$R"/home/root/.ssh/authorized_keys.before-add-*)" = "$before" ]
    [[ "$output" == *"the key: $(fp "$K/new.pub")"* ]]
    handoff add "$K/new.pub"
    [ "$status" -eq 0 ]
    [[ "$output" == *"has this key already"* ]]
    [ "$(grep -cF "$NEW" "$AK")" = 1 ]
}

@test "add keeps a last line without its newline apart from the new one" {
    printf '%s' "$ME" >"$AK"
    handoff add "$K/new.pub"
    [ "$status" -eq 0 ]
    [ "$(cat "$AK")" = "$(printf '%s\n%s' "$ME" "$NEW")" ]
}

@test "add refuses what is not one ed25519 key with a plain comment" {
    printf '%s\n' "$ME" >"$AK"
    printf 'ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ lumen\n' >"$T/rsa.pub"
    printf '%s\n%s\n' "$NEW" "$OLD" >"$T/two.pub"
    printf '%s; reboot\n' "$NEW" >"$T/odd.pub"
    printf 'command="sh" %s\n' "$NEW" >"$T/options.pub"
    for f in rsa two odd options; do
        handoff add "$T/$f.pub"
        [ "$status" -eq 1 ]
        [[ "$output" == *"is not one ed25519 public key"* ]]
    done
    [ "$(cat "$AK")" = "$ME" ]
    [ ! -s "$CALLS" ]
}

@test "add refuses Lumen Remote's key, by its comment or as this PC's, and so does add.sh" {
    printf '%s\n' "$ME" >"$AK"
    handoff add "$K/remote.pub"
    [ "$status" -eq 1 ]
    [[ "$output" == *"is Lumen Remote's key (its comment says so)"* ]]
    mkdir -p "$T/home/.lumen/remote"
    cp "$K/remote" "$T/home/.lumen/remote/id_ed25519"
    cp "$K/remote.pub" "$T/home/.lumen/remote/id_ed25519.pub"
    sed 's/ lumen-remote$/ phone/' "$K/remote.pub" >"$T/renamed.pub"
    handoff add "$T/renamed.pub"
    [ "$status" -eq 1 ]
    [[ "$output" == *"is this PC's Lumen Remote key, $T/home/.lumen/remote/id_ed25519.pub"* ]]
    [ ! -s "$CALLS" ]
    # add.sh checks again on the TV.
    sed -e 's|@STAMP@|20261204T000000Z|' -e "s|@LINE@|$(cat "$K/remote.pub")|" \
        "$BATS_TEST_DIRNAME/../handoff/add.sh" >"$T/add.sh"
    run "$T/tv.sh" script "$T/add.sh"
    [ "$status" -eq 1 ]
    [[ "$output" == *"that is Lumen Remote's key"* ]]
    [ "$(cat "$AK")" = "$ME" ]
    no_copies
}

@test "add counts a key that is only in lines commented out as not there" {
    printf '%s\n# %s\n  #%s\n' "$ME" "$NEW" "$NEW" >"$AK"
    handoff add "$K/new.pub"
    [ "$status" -eq 0 ]
    [[ "$output" == *"added the key"* ]]
    [ "$(cat "$AK")" = "$(printf '%s\n# %s\n  #%s\n%s' "$ME" "$NEW" "$NEW" "$NEW")" ]
}

@test "add and forget change the file through copies of their own, and leave none behind" {
    printf '%s\n%s\n' "$ME" "$OLD" >"$AK"
    # profiles/remote's scripts use this name; add and forget never touch it.
    echo "Lumen Remote's, half done" >"$AK.lumen-new"
    handoff add "$K/new.pub"
    [ "$status" -eq 0 ]
    handoff forget "$(fp "$K/old.pub")"
    [ "$status" -eq 0 ]
    [ "$(cat "$AK")" = "$(printf '%s\n%s' "$ME" "$NEW")" ]
    [ "$(cat "$AK.lumen-new")" = "Lumen Remote's, half done" ]
    no_temp
}

@test "rekey does nothing when the TV takes this PC's key and Telnet is off" {
    printf '%s\n' "$ME" >"$AK"
    handoff rekey
    [ "$status" -eq 0 ]
    [[ "$output" == *"the TV takes this PC's key already"* ]]
    never addkey
    never '^script|'
}

@test "rekey turns Telnet off when the TV takes the key and Telnet is on" {
    printf '%s\n' "$ME" >"$AK"
    echo open >"$T/telnet"
    handoff rekey
    [ "$status" -eq 0 ]
    [[ "$output" == *"its Telnet is on; turning it off"* ]]
    [ -e "$R/var/luna/preferences/webosbrew_telnet_disabled" ]
    [[ "$output" == *"would kill 4242"* ]]
    [[ "$output" != *"would kill 1"* ]]
    [[ "$output" == *"Telnet is off"* ]]
    [[ "$output" != *"may still be on"* ]]
    never addkey
}

@test "rekey with Telnet off says how to turn it on, and changes nothing" {
    printf '%s\n' "$OLD" >"$AK"
    handoff rekey
    [ "$status" -eq 1 ]
    [[ "$output" == *"turn Telnet on"* ]]
    [ "$(cat "$AK")" = "$OLD" ]
    never addkey
}

@test "rekey says so when nothing answers at the TV's address" {
    printf '%s\n' "$OLD" >"$AK"
    echo closed >"$T/ssh"
    handoff rekey
    [ "$status" -eq 1 ]
    [[ "$output" == *"nothing answers at 192.0.2.7"* ]]
    never addkey
}

@test "rekey adds the key over Telnet, checks it over SSH, then turns Telnet off" {
    printf '%s\n' "$OLD" >"$AK"
    echo open >"$T/telnet"
    handoff rekey
    [ "$status" -eq 0 ]
    # What goes is the .pub's line, once checked against the private key.
    grep -qE '/telnet\.py addkey 192\.0\.2\.7 [^ ]*/this-pc\.pub [0-9]{8}T[0-9]{6}Z$' "$CALLS"
    [[ "$output" != *"may still be on"* ]]
    [ "$(cat "$AK")" = "$(printf '%s\n\n%s' "$OLD" "$ME")" ]
    [ "$(cat "$R"/home/root/.ssh/authorized_keys.before-rekey-*)" = "$OLD" ]
    [[ "$output" == *"Telnet answers at 192.0.2.7; adding this PC's key, $(fp "$K/me.pub")"* ]]
    [[ "$output" == *"the TV takes this PC's key; authorized_keys as it was"* ]]
    [ -e "$R/var/luna/preferences/webosbrew_telnet_disabled" ]
    [[ "$output" == *"would kill 4242"* ]]
    [[ "$output" == *"Telnet is off"* ]]
}

@test "rekey says Telnet may still be on when the key does not go in" {
    printf '%s\n' "$OLD" >"$AK"
    echo open >"$T/telnet"
    FAKE_ADDKEY_FAILS=1 handoff rekey
    [ "$status" -eq 1 ]
    [[ "$output" == *"did not confirm"* ]]
    [[ "$output" == *"Telnet may still be on"* ]]
    [ ! -e "$R/var/luna/preferences/webosbrew_telnet_disabled" ]
}

@test "rekey leaves Telnet on, and says so, when SSH still refuses the key" {
    printf '%s\n' "$OLD" >"$AK"
    echo open >"$T/telnet"
    FAKE_ADDKEY_ADDS="$K/new.pub" handoff rekey
    [ "$status" -eq 1 ]
    [[ "$output" == *"SSH still refuses it"* ]]
    [[ "$output" == *"Telnet may still be on"* ]]
    [ ! -e "$R/var/luna/preferences/webosbrew_telnet_disabled" ]
}

@test "rekey says Telnet may still be on when turning it off over SSH fails" {
    printf '%s\n' "$OLD" >"$AK"
    echo open >"$T/telnet"
    FAKE_SCRIPT_FAILS=1 handoff rekey
    [ "$status" -eq 1 ]
    [[ "$output" == *"the TV takes this PC's key; authorized_keys as it was"* ]]
    [[ "$output" == *"could not turn Telnet off over SSH"* ]]
    [[ "$output" == *"Telnet may still be on"* ]]
    [[ "$output" != *"Telnet is off"* ]]
    [ ! -e "$R/var/luna/preferences/webosbrew_telnet_disabled" ]
}

@test "rekey says Telnet may still be on when port 23 still answers after five tries" {
    printf '%s\n' "$ME" >"$AK"
    echo open >"$T/telnet"
    FAKE_TELNET_STAYS=1 handoff rekey
    [ "$status" -eq 1 ]
    [ -e "$R/var/luna/preferences/webosbrew_telnet_disabled" ]
    [[ "$output" == *"Telnet still answers on 192.0.2.7 port 23"* ]]
    [[ "$output" == *"Telnet may still be on"* ]]
    [[ "$output" != *"Telnet is off"* ]]
    # The probe that found it on, then five.
    [ "$(grep -c ' probe 192\.0\.2\.7$' "$CALLS")" = 6 ]
}

@test "rekey says Telnet may still be on when it is stopped after the key went in" {
    printf '%s\n' "$OLD" >"$AK"
    echo open >"$T/telnet"
    FAKE_ADDKEY_SIGNAL=INT handoff rekey
    [ "$status" -ne 0 ]
    [[ "$output" == *"the TV says keys: 2"* ]]
    [[ "$output" == *"Telnet may still be on"* ]]
    [ "$(grep -c '^check|' "$CALLS")" = 1 ]
    [ ! -e "$R/var/luna/preferences/webosbrew_telnet_disabled" ]
    printf '%s\n' "$OLD" >"$AK"
    FAKE_ADDKEY_SIGNAL=TERM handoff rekey
    [ "$status" -ne 0 ]
    [[ "$output" == *"Telnet may still be on"* ]]
    [ "$(grep -c '^check|' "$CALLS")" = 2 ]
}

@test "export and import carry the files outside git and the newest backup" {
    pieces "$REPO"
    mkdir -p "$T/backups/20261101T000000Z" "$T/backups/20261201T000000Z" "$T/carry"
    echo older >"$T/backups/20261101T000000Z/settings.txt"
    echo newest >"$T/backups/20261201T000000Z/settings.txt"
    export LUMEN_HANDOFF_PASS='correct horse battery'
    handoff export "$T/carry/lumen.handoff"
    [ "$status" -eq 0 ]
    [[ "$output" == *"exported 5 files"* ]]
    [[ "$output" == *"the backup 20261201T000000Z"* ]]
    [ "$(head -c 8 "$T/carry/lumen.handoff")" = Salted__ ]

    mkdir "$T/other"
    LUMEN_HANDOFF_REPO="$T/other" LUMEN_BACKUP_DIR="$T/backups2" handoff import "$T/carry/lumen.handoff"
    [ "$status" -eq 0 ]
    for f in .env private/guard/owner.txt tools/out/bench/last-good/lumen.ipk shell/assets/art-owner/one.jpg; do
        cmp "$REPO/$f" "$T/other/$f"
    done
    [ ! -e "$T/other/tools/out/handoff" ]
    [ "$(cat "$T/backups2/20261201T000000Z/settings.txt")" = newest ]
    [ ! -e "$T/backups2/20261101T000000Z" ]
    [[ "$output" == *"placed 4 files in $T/other; 0 were here already"* ]]
    [[ "$output" == *"put the backup 20261201T000000Z in"* ]]
}

@test "export leaves out private keys and links" {
    pieces "$REPO"
    cp "$K/old" "$REPO/private/id_ed25519"
    printf 'PuTTY-User-Key-File-3: ssh-ed25519\n' >"$REPO/private/old.ppk"
    ln -s "$K/me" "$REPO/private/link"
    export LUMEN_HANDOFF_PASS='correct horse battery'
    handoff export "$T/lumen.handoff"
    [ "$status" -eq 0 ]
    [[ "$output" == *"left out repo/private/id_ed25519: a private key"* ]]
    [[ "$output" == *"left out repo/private/old.ppk: a private key"* ]]
    [[ "$output" == *"left out repo/private/link: a link"* ]]
    mkdir "$T/other"
    LUMEN_HANDOFF_REPO="$T/other" handoff import "$T/lumen.handoff"
    [ "$status" -eq 0 ]
    [ -f "$T/other/private/guard/owner.txt" ]
    [ ! -e "$T/other/private/id_ed25519" ]
    [ ! -e "$T/other/private/old.ppk" ]
    [ ! -e "$T/other/private/link" ]
}

@test "export leaves out the links where the files are, though tar would copy what they point to" {
    pieces "$REPO"
    mkdir -p "$T/elsewhere" "$T/backups/20261201T000000Z"
    echo "not Lumen's" >"$T/elsewhere/notes.txt"
    echo newest >"$T/backups/20261201T000000Z/settings.txt"
    ln -s "$T/elsewhere" "$REPO/tools/out/elsewhere"
    ln -s "$T/elsewhere/notes.txt" "$REPO/private/notes.txt"
    ln -s "$T/nowhere" "$REPO/private/dangling"
    ln -s "$T/elsewhere" "$T/backups/20261201T000000Z/elsewhere"
    fake_tar deref
    export LUMEN_HANDOFF_PASS='correct horse battery'
    handoff export "$T/lumen.handoff"
    [ "$status" -eq 0 ]
    [[ "$output" == *"left out repo/tools/out/elsewhere: a link"* ]]
    [[ "$output" == *"left out repo/private/notes.txt: a link"* ]]
    [[ "$output" == *"left out repo/private/dangling: a link"* ]]
    [[ "$output" == *"left out backups/20261201T000000Z/elsewhere: a link"* ]]
    [[ "$output" == *"exported 5 files"* ]]
    unseal "$T/lumen.handoff" "$T/open"
    [ -z "$(grep -rl "not Lumen's" "$T/open")" ]
    [ ! -e "$T/open/repo/tools/out/elsewhere" ]
    [ ! -e "$T/open/repo/private/notes.txt" ]
    [ "$(cat "$T/open/backups/20261201T000000Z/settings.txt")" = newest ]
}

@test "export fails when a file cannot be read, and writes nothing" {
    pieces "$REPO"
    fake_tar unread
    export LUMEN_HANDOFF_PASS='correct horse battery'
    handoff export "$T/lumen.handoff"
    [ "$status" -eq 1 ]
    [[ "$output" == *"Cannot open: Permission denied"* ]]
    [[ "$output" == *"could not read every file under $REPO"* ]]
    [[ "$output" != *exported* ]]
    [ ! -e "$T/lumen.handoff" ]
    [ ! -e "$T/lumen.handoff.part" ]
}

@test "export checks again, just before the archive goes in place, that nothing took the place" {
    pieces "$REPO"
    # An openssl that, once it has written the archive, puts a link where
    # the archive goes.
    real=$(command -v openssl)
    cat >"$T/bin/openssl" <<EOF
#!/bin/sh
"$real" "\$@" || exit
prev=
for a in "\$@"; do
    if [ "\$prev" = -out ]; then ln -s "$T/nowhere" "\${a%.part}"; fi
    prev=\$a
done
EOF
    chmod +x "$T/bin/openssl"
    export LUMEN_HANDOFF_PASS='correct horse battery'
    handoff export "$T/lumen.handoff"
    [ "$status" -eq 1 ]
    [[ "$output" == *"appeared while the archive was made"* ]]
    [ -L "$T/lumen.handoff" ]
    [ ! -e "$T/nowhere" ]
    [ ! -e "$T/lumen.handoff.part" ]
}

@test "export refuses a file inside the repository, one that is there already, and a short passphrase" {
    export LUMEN_HANDOFF_PASS='correct horse battery'
    handoff export "$REPO/lumen.handoff"
    [ "$status" -eq 1 ]
    [[ "$output" == *"refusing to write inside the repository"* ]]
    handoff export "$BATS_TEST_DIRNAME/lumen.handoff"
    [ "$status" -eq 1 ]
    [[ "$output" == *"refusing to write inside the repository"* ]]
    [ ! -e "$BATS_TEST_DIRNAME/lumen.handoff" ]
    echo keep >"$T/there"
    handoff export "$T/there"
    [ "$status" -eq 1 ]
    [[ "$output" == *"there already"* ]]
    [ "$(cat "$T/there")" = keep ]
    # A link that points nowhere is there too, and so is a .part.
    ln -s "$T/nowhere" "$T/dangling"
    handoff export "$T/dangling"
    [ "$status" -eq 1 ]
    [[ "$output" == *"there already"* ]]
    [ ! -e "$T/nowhere" ]
    echo keep >"$T/half.part"
    handoff export "$T/half"
    [ "$status" -eq 1 ]
    [[ "$output" == *"never writes through a file it did not make"* ]]
    [ "$(cat "$T/half.part")" = keep ]
    [ ! -e "$T/half" ]
    LUMEN_HANDOFF_PASS=short handoff export "$T/lumen.handoff"
    [ "$status" -eq 1 ]
    [[ "$output" == *"12 characters or more"* ]]
    LUMEN_HANDOFF_PASS="$(printf 'correct horse\nbattery staple')" handoff export "$T/lumen.handoff"
    [ "$status" -eq 1 ]
    [[ "$output" == *"holds a line break"* ]]
    [ ! -e "$T/lumen.handoff" ]
}

@test "import never replaces a file; one that differs waits in tools/out/handoff" {
    pieces "$REPO"
    export LUMEN_HANDOFF_PASS='correct horse battery'
    handoff export "$T/lumen.handoff"
    [ "$status" -eq 0 ]
    mkdir -p "$T/other/private/guard"
    echo "the other PC's rules" >"$T/other/private/guard/owner.txt"
    cp "$REPO/.env" "$T/other/.env"
    LUMEN_HANDOFF_REPO="$T/other" handoff import "$T/lumen.handoff"
    [ "$status" -eq 0 ]
    [ "$(cat "$T/other/private/guard/owner.txt")" = "the other PC's rules" ]
    [ "$(cat "$T"/other/tools/out/handoff/import-*/private/guard/owner.txt)" = "allow example.com" ]
    [[ "$output" == *"differs from the one here: private/guard/owner.txt"* ]]
    [[ "$output" == *"placed 2 files in $T/other; 1 were here already"* ]]
}

@test "import refuses a wrong passphrase, and places nothing" {
    pieces "$REPO"
    LUMEN_HANDOFF_PASS='correct horse battery' handoff export "$T/lumen.handoff"
    [ "$status" -eq 0 ]
    mkdir "$T/other"
    LUMEN_HANDOFF_PASS='wrong horse battery' LUMEN_HANDOFF_REPO="$T/other" handoff import "$T/lumen.handoff"
    [ "$status" -eq 1 ]
    [[ "$output" == *"does not open with that passphrase"* ]]
    [ -z "$(ls -A "$T/other")" ]
}

@test "import refuses an archive with a link, or with a path out of its folder" {
    export LUMEN_HANDOFF_PASS='correct horse battery'
    mkdir -p "$T/link/repo/private" "$T/other"
    ln -s /etc/passwd "$T/link/repo/private/owner.txt"
    : >"$T/link/MANIFEST"
    seal "$T/link" "$T/link.handoff"
    LUMEN_HANDOFF_REPO="$T/other" handoff import "$T/link.handoff"
    [ "$status" -eq 1 ]
    [[ "$output" == *"holds a link or a device"* ]]

    mkdir -p "$T/dots/repo"
    echo out >"$T/escape"
    : >"$T/dots/MANIFEST"
    (cd "$T/dots" && tar -czPf - ./MANIFEST ./repo/../../escape) |
        openssl enc -aes-256-cbc -pbkdf2 -iter 600000 -md sha256 -salt -pass env:LUMEN_HANDOFF_PASS -out "$T/dots.handoff"
    LUMEN_HANDOFF_REPO="$T/other" handoff import "$T/dots.handoff"
    [ "$status" -eq 1 ]
    [[ "$output" == *"holds a path with .."* ]]
    [ -z "$(ls -A "$T/other")" ]
}

@test "import places only what export takes, and nothing of git's in any letter case" {
    export LUMEN_HANDOFF_PASS='correct horse battery'
    mkdir "$T/other"
    for bad in .git/hooks/pre-push .githooks/pre-push .GIT/config Makefile shell/src/main.rs \
        private/.git/config private/.Git/hooks/pre-commit tools/out/x/.git./config private/GIT~1/config; do
        rm -rf "$T/bad"
        mkdir -p "$T/bad/repo/$(dirname "$bad")"
        echo "#!/bin/sh" >"$T/bad/repo/$bad"
        (cd "$T/bad" && sha256sum "./repo/$bad") >"$T/bad/MANIFEST"
        seal "$T/bad" "$T/bad.handoff"
        LUMEN_HANDOFF_REPO="$T/other" handoff import "$T/bad.handoff"
        [ "$status" -eq 1 ]
        [[ "$output" == *"import never places; nothing was placed"* ]]
    done
    [ -z "$(ls -A "$T/other")" ]
}

@test "import refuses an archive that its MANIFEST does not match" {
    pieces "$REPO"
    export LUMEN_HANDOFF_PASS='correct horse battery'
    handoff export "$T/lumen.handoff"
    [ "$status" -eq 0 ]
    mkdir "$T/open" "$T/other"
    openssl enc -d -aes-256-cbc -pbkdf2 -iter 600000 -md sha256 -pass env:LUMEN_HANDOFF_PASS \
        -in "$T/lumen.handoff" | tar -xzf - -C "$T/open"
    echo "allow everything" >"$T/open/repo/private/guard/owner.txt"
    seal "$T/open" "$T/changed.handoff"
    LUMEN_HANDOFF_REPO="$T/other" handoff import "$T/changed.handoff"
    [ "$status" -eq 1 ]
    [[ "$output" == *"does not match its MANIFEST"* ]]

    echo "allow example.com" >"$T/open/repo/private/guard/owner.txt"
    echo "not listed" >"$T/open/repo/private/extra.txt"
    seal "$T/open" "$T/extra.handoff"
    LUMEN_HANDOFF_REPO="$T/other" handoff import "$T/extra.handoff"
    [ "$status" -eq 1 ]
    [[ "$output" == *"files its MANIFEST does not list"* ]]
    [ -z "$(ls -A "$T/other")" ]
}

@test "check finds what this PC has, and that the TV takes its key" {
    printf '%s\n' "$ME" >"$AK"
    mkdir -p "$REPO/private/guard"
    echo rules >"$REPO/private/guard/owner.txt"
    handoff check
    [ "$status" -eq 0 ]
    [[ "$output" == *"  ok       the pre-push hook"* ]]
    [[ "$output" == *"  ok       Docker, running"* ]]
    [[ "$output" == *"  ok       Python 3.12.3"* ]]
    [[ "$output" == *"  ok       the TV's address, 192.0.2.7"* ]]
    [[ "$output" == *"  ok       this PC's TV key, $(fp "$K/me.pub")"* ]]
    [[ "$output" == *"  ok       it takes this PC's key"* ]]
    [[ "$output" == *"  here     Guard's owner rules"* ]]
    [[ "$output" == *"  none     a backup: tools/backup.sh makes one"* ]]
}

@test "check fails when the TV takes no key of this PC's, or Docker is not running" {
    printf '%s\n' "$OLD" >"$AK"
    FAKE_DOCKER_DOWN=1 handoff check
    [ "$status" -eq 1 ]
    [[ "$output" == *"  missing  Docker is here but not running"* ]]
    [[ "$output" == *"  no       it takes no key of this PC's"* ]]
}
