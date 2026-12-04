#!/bin/sh
# Moves Lumen from one PC to another, and gets back into the TV when the PC
# that held its key is gone (docs/setup.md, "Another PC, or one that died").
# A PC's private keys never move: each PC makes its own TV key
# (docs/setup.md, section 2), which a PC the TV takes adds, or rekey does.
#
#   tools/handoff.sh check         what this PC has for Lumen, and whether the
#                                  TV takes its key
#   tools/handoff.sh add FILE.pub  add another PC's public key to root's
#                                  authorized_keys, from a PC the TV takes
#   tools/handoff.sh rekey         add this PC's own key when no PC the TV
#                                  takes is left, through Homebrew Channel's
#                                  Telnet, which the owner turns on first;
#                                  then turn Telnet off again over SSH
#   tools/handoff.sh keys          the keys in root's authorized_keys, by
#                                  fingerprint, with this PC's and Lumen
#                                  Remote's marked
#   tools/handoff.sh forget SHA256:<fingerprint>
#                                  take one key out of authorized_keys, such
#                                  as a dead PC's; never this PC's, nor Lumen
#                                  Remote's (tools/remote.sh remove does that)
#   tools/handoff.sh export FILE   what lives outside git, in one archive
#                                  encrypted with a passphrase: .env,
#                                  private/, shell/assets/art-owner/,
#                                  tools/out/ and the newest backup, never a
#                                  PC's private key or a link (the backup
#                                  holds the TV's own host keys). FILE goes
#                                  outside the repository
#   tools/handoff.sh import FILE   unpack an export here: each file goes where
#                                  none is, and one that differs from what is
#                                  here waits in tools/out/handoff/
#
# add, rekey and forget keep authorized_keys as it was beside it on the TV,
# as authorized_keys.before-<command>-<time>. Which keys open the TV is the
# owner's to say (docs/safety.md, rule 6). This PC's key is the one SSH logs
# in with, $TV_KEY, and its .pub must hold the same key. The passphrase is
# typed here, or comes from LUMEN_HANDOFF_PASS.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
TV=${LUMEN_TV_SH:-$ROOT/tools/tv.sh}
HERE=$ROOT/tools/handoff
# Where the files outside git are, and go: this repository, unless a test
# says otherwise.
REPO=${LUMEN_HANDOFF_REPO:-$ROOT}
ENV_FILE=${LUMEN_ENV_FILE:-$REPO/.env}
BACKUPS=${LUMEN_BACKUP_DIR:-$HOME/Documents/Lumen-backups}
AK=/home/root/.ssh/authorized_keys
# Lumen Remote's own line, as profiles/remote/remove.sh finds it, and this
# PC's key for it, as tools/remote.sh keeps it.
REMOTE_LINE='^restrict,command="/var/lib/lumen/remote/lumen-ctl serve" ssh-ed25519 [A-Za-z0-9+/]*=* lumen-remote$'
REMOTE_KEY=${LUMEN_REMOTE_KEYDIR:-$HOME/.lumen/remote}/id_ed25519

usage() {
    sed -n '2,/^set -eu$/{/^set -eu$/d;s/^# \{0,1\}//;p;}' "$0"
}

die() {
    echo "handoff.sh: $*" >&2
    exit 1
}

no_args() {
    [ $# -eq 0 ] || die "unexpected argument: $1"
}

WORK=
ECHO_OFF=
# Set from the moment rekey finds Telnet on until it finds port 23 closed:
# while it is set, every way out says that Telnet may still be on.
TELNET_ON=
# export's half-written archive, while openssl writes it.
PART=
cleanup() {
    if [ -n "$ECHO_OFF" ]; then
        stty echo 2>/dev/null || true
    fi
    if [ -n "$TELNET_ON" ]; then
        echo "handoff.sh: Telnet may still be on, a root shell for anyone on the network without a password: turn it off in Homebrew Channel's settings, or run tools/handoff.sh rekey again once SSH takes this PC's key" >&2
    fi
    if [ -n "$PART" ]; then
        rm -f "$PART"
    fi
    if [ -n "$WORK" ]; then
        rm -rf "$WORK"
    fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

# A folder of this run's own, removed when it ends: export stages its files
# in it before they are encrypted, and import unpacks into it and checks
# everything before a file is placed.
work() {
    WORK=$(mktemp -d "${TMPDIR:-/tmp}/lumen-handoff.XXXXXX")
    chmod 700 "$WORK"
}

stamp() {
    date -u +%Y%m%dT%H%M%SZ
}

# .env as tools/tv.sh reads it: TV_HOST, and TV_KEY with "~/" expanded.
load_env() {
    if [ -f "$ENV_FILE" ]; then
        # shellcheck disable=SC1090
        . "$ENV_FILE"
    fi
    TV_HOST=${TV_HOST:-}
    TV_PORT=${TV_PORT:-22}
    TV_KEY=${TV_KEY:-$HOME/.ssh/lumen_tv}
    # shellcheck disable=SC2088
    case $TV_KEY in "~/"*) TV_KEY=$HOME/${TV_KEY#"~/"} ;; esac
}

# key_line FILE: the one public key in FILE, as its line, checked, since it
# lands in the TV's authorized_keys: an ed25519 key's base64, then a comment
# of letters, digits and ._@- if there is one.
key_line() {
    [ -f "$1" ] || return 1
    [ "$(grep -c '[^[:space:]]' "$1")" = 1 ] || return 1
    l=$(grep '[^[:space:]]' "$1" | tr -d '\r')
    t=${l%% *}
    r=${l#"$t"}
    r=${r# }
    b=${r%% *}
    c=${r#"$b"}
    c=${c# }
    [ "$t" = ssh-ed25519 ] || return 1
    case $b in
        '' | *[!A-Za-z0-9+/]*) return 1 ;;
        AAAAC3NzaC1lZDI1NTE5AAAAI*) ;;
        *) return 1 ;;
    esac
    [ ${#b} -eq 68 ] || return 1
    case $c in
        *[!A-Za-z0-9._@-]*) return 1 ;;
    esac
    echo "$t $b${c:+ $c}"
}

# fingerprint LINE: the SHA256 fingerprint of a public key's line, as
# ssh-keygen -l prints it.
fingerprint() {
    printf '%s\n' "$1" >"$WORK/key.pub"
    ssh-keygen -l -E sha256 -f "$WORK/key.pub" 2>/dev/null | cut -d' ' -f2
}

# this_pc: this PC's TV key into ME_LINE, as its .pub's line, once ssh-keygen
# finds the same key in $TV_KEY, the private key SSH logs in with; else why
# not into WHY. Every "never this PC's key" check goes by it, so a .pub that
# holds another key never lets forget take out the key SSH uses. A key with
# a passphrase asks for it here.
this_pc() {
    ME_LINE=''
    WHY=''
    if [ ! -f "$TV_KEY" ]; then
        WHY="no SSH key at $TV_KEY (docs/setup.md, section 2, makes one)"
        return 1
    fi
    if ! pub=$(key_line "$TV_KEY.pub"); then
        WHY="$TV_KEY.pub is not one ed25519 public key with a plain comment (letters, digits and ._@-)"
        return 1
    fi
    if ! priv=$(ssh-keygen -y -f "$TV_KEY" 2>/dev/null); then
        WHY="ssh-keygen -y -f $TV_KEY could not read the key in it"
        return 1
    fi
    if [ "$(printf '%s\n' "$priv" | tr -d '\r' | cut -d' ' -f1,2)" != "$(printf '%s\n' "$pub" | cut -d' ' -f1,2)" ]; then
        WHY="$TV_KEY.pub holds another key than $TV_KEY, the one SSH logs in with (ssh-keygen -y -f $TV_KEY prints its own)"
        return 1
    fi
    ME_LINE=$pub
}

# A Python 3 that runs: PYTHON if set, else python3 or python. Windows's
# Store alias answers to both names without being Python, so each is tried.
find_python() {
    if [ -n "${PYTHON:-}" ]; then
        set -- "$PYTHON"
    else
        set -- python3 python
    fi
    for p in "$@"; do
        if "$p" -I -c 'import sys; sys.exit(sys.version_info < (3, 8))' >/dev/null 2>&1; then
            echo "$p"
            return 0
        fi
    done
    return 1
}

telnet_py() {
    "$PY" -I "$HERE/telnet.py" "$@"
}

# The physical path of $1, which need not exist yet (as tools/backup.sh).
resolve() {
    dir=$1 rest=
    case $dir in
        /* | [A-Za-z]:*) ;;
        *) dir=$PWD/$dir ;;
    esac
    while [ ! -d "$dir" ]; do
        rest=/${dir##*/}$rest
        dir=$(dirname "$dir")
    done
    printf '%s%s\n' "$(cd "$dir" && pwd -P)" "$rest"
}

# under PATH DIR: is PATH DIR itself, or inside it? Letter case does not
# count, as on Windows.
under() {
    p=$(printf '%s/' "$1" | tr '[:upper:]' '[:lower:]')
    d=$(printf '%s/' "$2" | tr '[:upper:]' '[:lower:]')
    case $p in "$d"*) return 0 ;; esac
    return 1
}

# gitless PATH: does no part of PATH name git's folder? In any letter case,
# which Windows folds, with the dots and blanks Windows drops from the end of
# a name, or by its short name.
gitless() {
    ! printf '%s\n' "$1" | grep -iqE '(^|/)(\.git[. ]*|git~[0-9]+)(/|:|$)'
}

# placeable PATH: is PATH, in the repository, one that export takes and
# import may place? Never .git, .githooks or anything else git reads.
placeable() {
    case $1 in
        .env | private/?* | shell/assets/art-owner/?* | tools/out/?*) gitless "$1" ;;
        *) return 1 ;;
    esac
}

# The newest of tools/backup.sh's folders, which are named for the time.
newest_backup() {
    newest=
    for b in "$BACKUPS"/[0-9]*T[0-9]*Z; do
        if [ -d "$b" ]; then newest=$b; fi
    done
    echo "$newest"
}

need_openssl() {
    command -v openssl >/dev/null 2>&1 || die "no openssl here (Git Bash and the build container have it)"
    openssl enc -help 2>&1 | grep -q -- -pbkdf2 || die "this openssl has no -pbkdf2; it needs OpenSSL 1.1.1 or newer"
}

# openssl enc with the archive's settings: AES-256-CBC, with the key made
# from the passphrase by PBKDF2, 600,000 rounds of SHA-256 and a random salt.
# The passphrase comes on stdin, never on a command line.
crypt() {
    openssl enc -aes-256-cbc -pbkdf2 -iter 600000 -md sha256 -salt -pass stdin "$@"
}

# ask_pass [twice]: the passphrase into PASS, from LUMEN_HANDOFF_PASS or typed
# here without echo; twice for a new archive.
ask_pass() {
    if [ -n "${LUMEN_HANDOFF_PASS:-}" ]; then
        PASS=$LUMEN_HANDOFF_PASS
        # openssl -pass stdin reads one line: the rest would not count.
        case $PASS in
            *'
'*) die "LUMEN_HANDOFF_PASS holds a line break, and only its first line would count; nothing was written" ;;
        esac
        return 0
    fi
    [ -t 0 ] || die "the passphrase is typed in a terminal, or comes from LUMEN_HANDOFF_PASS"
    ECHO_OFF=1
    stty -echo
    printf 'passphrase: ' >&2
    IFS= read -r PASS || PASS=
    echo >&2
    if [ "${1:-}" = twice ]; then
        printf 'the same again: ' >&2
        IFS= read -r again || again=
        echo >&2
        [ "$PASS" = "$again" ] || die "the two passphrases differ; nothing was written"
    fi
    stty echo
    ECHO_OFF=
}

row() {
    printf '  %-8s %s\n' "$1" "$2"
}

# piece PATH WHAT HOW: one of the things outside git, here or not.
piece() {
    if [ -e "$1" ]; then
        row here "$2"
    else
        row none "$2: $3"
    fi
}

cmd_check() {
    no_args "$@"
    load_env
    work
    need=0
    echo "this PC:"
    if [ "$(git -C "$REPO" config core.hooksPath 2>/dev/null || true)" = .githooks ]; then
        row ok "the pre-push hook"
    else
        row missing "the pre-push hook: git config core.hooksPath .githooks"
        need=1
    fi
    if ! command -v docker >/dev/null 2>&1; then
        row missing "Docker, for tools/dev.sh (docs/setup.md, section 1)"
        need=1
    elif docker info >/dev/null 2>&1; then
        row ok "Docker, running"
    else
        row missing "Docker is here but not running: start Docker Desktop"
        need=1
    fi
    if PY=$(find_python); then
        row ok "$("$PY" -I -c 'import sys; print("Python", sys.version.split()[0])')"
    else
        row missing "Python 3, from python.org (Windows's Store alias is not Python)"
        need=1
    fi
    if command -v pwsh >/dev/null 2>&1; then
        row ok "PowerShell 7, for tools/sim.ps1"
    else
        row optional "PowerShell 7, for tools/sim.ps1"
    fi
    if [ -n "$TV_HOST" ]; then
        row ok "the TV's address, $TV_HOST"
    else
        row missing "TV_HOST: copy .env.example to .env and fill it in"
        need=1
    fi
    if this_pc; then
        row ok "this PC's TV key, $(fingerprint "$ME_LINE")"
    else
        row missing "this PC's TV key: $WHY"
        need=1
    fi
    echo "the TV:"
    if [ -n "$TV_HOST" ] && [ -f "$TV_KEY" ] && "$TV" check >/dev/null 2>&1; then
        row ok "it takes this PC's key"
    else
        row no "it takes no key of this PC's: tools/handoff.sh add on a PC it takes, or rekey"
        need=1
    fi
    echo "outside git (export takes these, import puts them back):"
    piece "$REPO/private/guard/owner.txt" "Guard's owner rules" "tools/guard.sh owner pull copies them from the TV"
    piece "$REPO/tools/out/bench/last-good" "the bench's last good build" "tools/bench.sh last-good makes it"
    piece "$REPO/shell/assets/art-owner" "the owner's Top Shelf art" "only if the owner has some"
    b=$(newest_backup)
    if [ -n "$b" ]; then
        row here "a backup, ${b##*/}"
    else
        row none "a backup: tools/backup.sh makes one"
    fi
    echo "never moved (each PC makes its own):"
    piece "$REMOTE_KEY" "Lumen Remote's key" "tools/remote.sh keygen, then install"
    return $need
}

cmd_add() {
    [ $# -eq 1 ] || die "usage: tools/handoff.sh add FILE.pub"
    line=$(key_line "$1") ||
        die "$1 is not one ed25519 public key with a plain comment (letters, digits and ._@-)"
    # Lumen Remote's key opens the TV only through its own restricted line,
    # which tools/remote.sh install writes; as a line of add's it would be a
    # root shell for the phone.
    case $line in
        *" lumen-remote") die "$1 is Lumen Remote's key (its comment says so): tools/remote.sh install gives it its own restricted line" ;;
    esac
    if [ -f "$REMOTE_KEY.pub" ] &&
        [ "$(tr -d '\r' <"$REMOTE_KEY.pub" | awk 'NF >= 2 { print $2; exit }')" = "$(echo "$line" | cut -d' ' -f2)" ]; then
        die "$1 is this PC's Lumen Remote key, $REMOTE_KEY.pub: tools/remote.sh install gives it its own restricted line"
    fi
    load_env
    work
    s=$(stamp)
    # @LINE@ last: a comment may hold @, but never | or &.
    sed -e "s|@STAMP@|$s|" -e "s|@LINE@|$line|" "$HERE/add.sh" >"$WORK/add.sh"
    "$TV" script "$WORK/add.sh"
    echo "the key: $(fingerprint "$line")"
    echo "on that PC, tools/handoff.sh check now finds that the TV takes it"
}

# Telnet off over SSH, then up to 5 s for port 23 to close. Only a closed
# port clears TELNET_ON; until then, every way out warns (cleanup).
telnet_off() {
    "$TV" script "$HERE/telnet-off.sh" ||
        die "could not turn Telnet off over SSH (tools/tv.sh script $HERE/telnet-off.sh failed)"
    i=0
    while telnet_py probe "$TV_HOST"; do
        i=$((i + 1))
        [ $i -lt 5 ] || die "Telnet still answers on $TV_HOST port 23 after telnet-off.sh"
        sleep 1
    done
    TELNET_ON=
    echo "Telnet is off: nothing answers on $TV_HOST port 23"
}

cmd_rekey() {
    no_args "$@"
    load_env
    [ -n "$TV_HOST" ] || die "TV_HOST is not set: copy .env.example to .env and fill it in"
    this_pc || die "$WHY"
    PY=$(find_python) ||
        die "rekey needs Python 3, from python.org (Windows's Store alias is not Python); PYTHON may name it"
    work
    # What goes to the TV is the line just checked against $TV_KEY.
    printf '%s\n' "$ME_LINE" >"$WORK/this-pc.pub"
    if "$TV" check >/dev/null 2>&1; then
        echo "the TV takes this PC's key already"
        if telnet_py probe "$TV_HOST"; then
            TELNET_ON=1
            echo "its Telnet is on; turning it off"
            telnet_off
        fi
        return 0
    fi
    if ! telnet_py probe "$TV_HOST"; then
        if ! telnet_py probe "$TV_HOST" "$TV_PORT"; then
            die "nothing answers at $TV_HOST, on SSH (port $TV_PORT) or Telnet: is the TV on, and at that address?"
        fi
        cat >&2 <<EOF
handoff.sh: the TV at $TV_HOST takes no key of this PC's, and its Telnet is off.
On the TV, open Homebrew Channel, then Settings, and turn Telnet on. If it
still does not answer, unplug the TV for 30 seconds and start it again. Then
run tools/handoff.sh rekey again: it adds this PC's key over Telnet, and
turns Telnet off over SSH once the key works.
EOF
        exit 1
    fi
    TELNET_ON=1
    s=$(stamp)
    echo "Telnet answers at $TV_HOST; adding this PC's key, $(fingerprint "$ME_LINE")"
    # telnet.py says why when it fails; cleanup says Telnet may still be on.
    telnet_py addkey "$TV_HOST" "$WORK/this-pc.pub" "$s" || exit 1
    "$TV" check || die "the key went in over Telnet, but SSH still refuses it"
    echo "the TV takes this PC's key; authorized_keys as it was: $AK.before-rekey-$s"
    telnet_off
}

# The TV's authorized_keys, read into $WORK/ak, and its keys in $WORK/keys,
# one line each: line number, fingerprint, "remote" for Lumen Remote's own
# line or "-", type, base64, then the comment. Options before the type, such
# as a forced command, are left out; quoted ones may hold spaces. A line
# that starts with #, after any blanks, is a comment to sshd and dropbear,
# and holds no key.
fetch_keys() {
    "$TV" run "cat $AK" </dev/null >"$WORK/ak" || die "could not read $AK on the TV"
    tr -d '\r' <"$WORK/ak" | awk -v pat="$REMOTE_LINE" '/^[ \t]*#/ { next } {
        for (i = 1; i < NF; i++)
            if ($i ~ /^(ssh-|ecdsa-|sk-)/ && $(i + 1) ~ /^AAAA[A-Za-z0-9+\/]+=*$/) {
                c = ""
                for (j = i + 2; j <= NF; j++) c = c " " $j
                print NR, ($0 ~ pat ? "remote" : "-"), $i, $(i + 1) c
                next
            }
    }' >"$WORK/lines"
    while read -r n kind ktype b64 comment; do
        fp=$(fingerprint "$ktype $b64")
        echo "$n ${fp:-?} $kind $ktype $b64 $comment"
    done <"$WORK/lines" >"$WORK/keys"
}

cmd_keys() {
    no_args "$@"
    load_env
    work
    mine=
    if this_pc; then
        mine=$(echo "$ME_LINE" | cut -d' ' -f2)
    else
        echo "handoff.sh: $WHY; no key is marked as this PC's" >&2
    fi
    fetch_keys
    echo "root's keys on the TV, in $AK:"
    while read -r n fp kind ktype b64 comment; do
        note=
        if [ -n "$mine" ] && [ "$b64" = "$mine" ]; then
            note="   <- this PC"
        elif [ "$kind" = remote ]; then
            note="   <- Lumen Remote (tools/remote.sh remove takes it out)"
        fi
        printf '  line %-3s %s  %s  %s%s\n' "$n" "$fp" "${ktype#ssh-}" "${comment:-(no comment)}" "$note"
    done <"$WORK/keys"
    [ -s "$WORK/keys" ] || echo "  none"
    echo "tools/handoff.sh forget <fingerprint> takes one out, if it is not this PC's"
}

cmd_forget() {
    [ $# -eq 1 ] || die "usage: tools/handoff.sh forget SHA256:<fingerprint> (tools/handoff.sh keys lists them)"
    want=$1
    case $want in
        SHA256:*) ;;
        *) die "not a fingerprint: $want (tools/handoff.sh keys lists them as SHA256:...)" ;;
    esac
    case ${want#SHA256:} in
        '' | *[!A-Za-z0-9+/]*) die "not a fingerprint: $want" ;;
    esac
    [ ${#want} -eq 50 ] || die "not a fingerprint: $want (SHA256: and 43 characters)"
    load_env
    this_pc || die "$WHY"
    mine=$(echo "$ME_LINE" | cut -d' ' -f2)
    work
    fetch_keys
    drop=
    while read -r _ fp kind _ b64 comment; do
        [ "$fp" = "$want" ] || continue
        [ "$b64" != "$mine" ] || die "$want is this PC's own key; forget it from another PC the TV takes"
        [ "$kind" != remote ] ||
            die "$want is Lumen Remote's key: tools/remote.sh remove takes it out, and lumen-ctl with it"
        drop=$b64
        what=${comment:-no comment}
    done <"$WORK/keys"
    [ -n "$drop" ] || die "no key in $AK on the TV has the fingerprint $want (tools/handoff.sh keys lists them)"
    s=$(stamp)
    sed -e "s|@STAMP@|$s|" -e "s|@DROP@|$drop|" -e "s|@KEEP@|$mine|" "$HERE/forget.sh" >"$WORK/forget.sh"
    echo "taking out $want ($what)"
    "$TV" script "$WORK/forget.sh"
    "$TV" check >/dev/null 2>&1 ||
        die "this PC's key no longer works; authorized_keys as it was is $AK.before-forget-$s on the TV, and tools/handoff.sh rekey gets back in"
    echo "this PC's key still works"
}

# plain FROM TO SHOWN NAME...: the plain files under each NAME in FROM,
# copied into TO through a list made in FROM before anything is copied.
# Links, and whatever else is neither a plain file nor a folder, are left
# out, and said so (SHOWN, then the name). Copying the folders whole would
# not do: Git Bash's tar -x writes what a link points to in place of the
# link, a whole folder for a folder's or a junction's, so the copy would
# hold no link to find. tools/out/handoff/, what imports set aside, stays.
# Fails, saying so, when a file cannot be listed or read.
plain() {
    from=$1 to=$2 shown=$3
    shift 3
    (cd "$from" && find "$@" -path tools/out/handoff -prune -o ! -type d ! -type f -print) >"$WORK/odd" ||
        die "could not list every file under $from; nothing was written"
    while IFS= read -r f; do
        if [ -L "$from/$f" ]; then
            echo "left out $shown$f: a link"
        else
            echo "left out $shown$f: not a plain file"
        fi
    done <"$WORK/odd"
    (cd "$from" && find "$@" -path tools/out/handoff -prune -o -type f -print0) >"$WORK/list" ||
        die "could not list every file under $from; nothing was written"
    [ -s "$WORK/list" ] || return 0
    # Only the last command of a pipeline counts, so the reading side marks
    # its own failure.
    rm -f "$WORK/unread"
    { (cd "$from" && tar -cf - --no-recursion --null -T "$WORK/list") || : >"$WORK/unread"; } |
        (cd "$to" && tar -xf -) || die "could not copy the files under $from; nothing was written"
    [ ! -e "$WORK/unread" ] || die "could not read every file under $from (tar said which); nothing was written"
}

cmd_export() {
    [ $# -eq 1 ] || die "usage: tools/handoff.sh export FILE (outside the repository)"
    out=$(resolve "$1")
    if under "$out" "$ROOT" || under "$out" "$REPO"; then
        die "refusing to write inside the repository ($out): the archive holds .env and the owner's files"
    fi
    if [ -e "$out" ] || [ -L "$out" ]; then
        die "$out is there already, and export never replaces a file"
    fi
    if [ -e "$out.part" ] || [ -L "$out.part" ]; then
        die "$out.part is there already, and export never writes through a file it did not make"
    fi
    [ -d "${out%/*}" ] || die "no folder ${out%/*} for the archive"
    need_openssl
    work
    s=$WORK/stage
    mkdir -p "$s/repo" "$s/backups"
    set --
    for p in .env private shell/assets/art-owner tools/out; do
        if [ -e "$REPO/$p" ] || [ -L "$REPO/$p" ]; then set -- "$@" "$p"; fi
    done
    if [ $# -gt 0 ]; then
        plain "$REPO" "$s/repo" repo/ "$@"
    fi
    b=$(newest_backup)
    if [ -n "$b" ]; then
        plain "$(dirname "$b")" "$s/backups" backups/ "${b##*/}"
    fi
    # No link went in; this finds one that took a file's place while it was
    # copied, which could point anywhere.
    find "$s" -type l >"$WORK/links"
    while IFS= read -r f; do
        echo "left out ${f#"$s"/}: a link"
        rm -f "$f"
    done <"$WORK/links"
    # Never a PC's private key. grep sees no further than the plain files:
    # the backup's archives hold the TV's own host keys and root's .ssh,
    # which are the TV's, and go with it.
    grep -rlE -- '-----BEGIN ([A-Z0-9]+ )*PRIVATE KEY-----|^PuTTY-User-Key-File-' "$s" >"$WORK/keys" || true
    while IFS= read -r f; do
        echo "left out ${f#"$s"/}: a private key, which never moves"
        rm -f "$f"
    done <"$WORK/keys"
    files=$(find "$s" -type f | wc -l | tr -d ' ')
    [ "$files" -gt 0 ] || die "nothing outside git here to export"
    (cd "$s" && find . -type f -exec sha256sum {} + | sort -k2) >"$WORK/MANIFEST"
    mv "$WORK/MANIFEST" "$s/MANIFEST"
    ask_pass twice
    [ ${#PASS} -ge 12 ] ||
        die "a passphrase of 12 characters or more, please: the archive holds the TV's Wi-Fi password and sign-ins"
    (cd "$s" && tar -czf - .) >"$WORK/archive.tar.gz"
    PART=$out.part
    printf '%s\n' "$PASS" | crypt -in "$WORK/archive.tar.gz" -out "$PART" ||
        die "openssl could not encrypt the archive; nothing was written"
    # Once more, as late as can be: a file, or a link, that appeared there
    # since would be replaced, and a folder would take the archive inside.
    if [ -e "$out" ] || [ -L "$out" ]; then
        die "$out appeared while the archive was made, and export never replaces a file; nothing was written"
    fi
    mv "$PART" "$out"
    PART=
    echo "exported $files files to $out:"
    for p in .env private shell/assets/art-owner tools/out; do
        if [ -e "$s/repo/$p" ]; then echo "  $p"; fi
    done
    if [ -n "$b" ]; then echo "  the backup ${b##*/}, which holds the TV's own SSH host keys"; fi
    echo "tools/handoff.sh import $out puts them in place on the other PC"
}

cmd_import() {
    [ $# -eq 1 ] || die "usage: tools/handoff.sh import FILE"
    [ -f "$1" ] || die "no such file: $1"
    base=$(resolve "$BACKUPS")
    if under "$base" "$ROOT" || under "$base" "$REPO"; then
        die "refusing to put backups inside the repository ($base): they hold secrets"
    fi
    need_openssl
    work
    ask_pass
    printf '%s\n' "$PASS" | crypt -d -in "$1" -out "$WORK/archive.tar.gz" 2>/dev/null ||
        die "$1 does not open with that passphrase, or it is not an export"
    if ! tar -tvzf "$WORK/archive.tar.gz" >"$WORK/types" 2>/dev/null ||
        ! tar -tzf "$WORK/archive.tar.gz" >"$WORK/names" 2>/dev/null; then
        die "$1 does not open with that passphrase, or it is not an export"
    fi
    # Only folders and plain files, under MANIFEST, repo/ and backups/: no
    # links, devices or paths out of the folder it unpacks into. Under repo/,
    # only what export takes, and nothing of git's anywhere.
    if grep -v '^[-d]' "$WORK/types" | grep -q . || grep -qE ' (->|link to) ' "$WORK/types"; then
        die "$1 holds a link or a device, which an export never does; nothing was placed"
    fi
    while IFS= read -r name; do
        case /$name/ in
            */../*) die "$1 holds a path with ..: $name; nothing was placed" ;;
        esac
        gitless "$name" || die "$1 holds $name, something of git's, which import never places; nothing was placed"
        r=${name#./repo/}
        case $name in
            ./ | ./MANIFEST | ./backups/ | ./backups/?*) ;;
            ./repo/ | ./repo/private/ | ./repo/shell/ | ./repo/shell/assets/ | ./repo/shell/assets/art-owner/ | \
                ./repo/tools/ | ./repo/tools/out/) ;;
            ./repo/?*)
                placeable "${r%/}" ||
                    die "$1 holds $name, which export never takes and import never places; nothing was placed"
                ;;
            *) die "$1 holds $name, which an export never does; nothing was placed" ;;
        esac
    done <"$WORK/names"
    x=$WORK/x
    mkdir "$x"
    tar -xzf "$WORK/archive.tar.gz" -C "$x"
    [ -f "$x/MANIFEST" ] || die "$1 has no MANIFEST; nothing was placed"
    (cd "$x" && sha256sum -c --quiet MANIFEST) || die "$1 does not match its MANIFEST; nothing was placed"
    listed=$(grep -c '' "$x/MANIFEST")
    found=$(cd "$x" && find . -type f ! -path ./MANIFEST | wc -l | tr -d ' ')
    [ "$listed" = "$found" ] || die "$1 holds files its MANIFEST does not list; nothing was placed"

    placed=0 same=0 differ=0
    keep=$REPO/tools/out/handoff/import-$(stamp)
    : >"$WORK/files"
    if [ -d "$x/repo" ]; then
        (cd "$x/repo" && find . -type f) | sed 's|^\./||' | sort >"$WORK/files"
    fi
    while IFS= read -r f; do
        placeable "$f" || die "$1 holds repo/$f, which import never places"
        if [ -L "$REPO/$f" ]; then
            mkdir -p "$(dirname "$keep/$f")"
            cp -p "$x/repo/$f" "$keep/$f"
            echo "a link is here, which import never writes through: $f"
            differ=$((differ + 1))
        elif [ ! -e "$REPO/$f" ]; then
            mkdir -p "$(dirname "$REPO/$f")"
            cp -p "$x/repo/$f" "$REPO/$f"
            placed=$((placed + 1))
        elif cmp -s "$x/repo/$f" "$REPO/$f"; then
            same=$((same + 1))
        else
            mkdir -p "$(dirname "$keep/$f")"
            cp -p "$x/repo/$f" "$keep/$f"
            echo "differs from the one here: $f"
            differ=$((differ + 1))
        fi
    done <"$WORK/files"
    echo "placed $placed files in $REPO; $same were here already"
    if [ $differ -gt 0 ]; then
        echo "$differ differ from the ones here; the archive's copies wait in $keep to compare"
    fi
    for b in "$x/backups"/*; do
        [ -d "$b" ] || continue
        if [ -e "$base/${b##*/}" ]; then
            echo "the backup ${b##*/} is in $base already"
        else
            mkdir -p "$base"
            chmod 700 "$base" 2>/dev/null || true
            cp -Rp "$b" "$base/${b##*/}"
            echo "put the backup ${b##*/} in $base"
        fi
    done
}

command=${1:-help}
[ $# -gt 0 ] && shift

case $command in
    help | -h | --help) usage ;;
    check) cmd_check "$@" ;;
    add) cmd_add "$@" ;;
    rekey) cmd_rekey "$@" ;;
    keys) cmd_keys "$@" ;;
    forget) cmd_forget "$@" ;;
    export) cmd_export "$@" ;;
    import) cmd_import "$@" ;;
    *)
        usage >&2
        die "unknown command: $command"
        ;;
esac
