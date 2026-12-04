#!/bin/sh
# Takes one key out of root's authorized_keys, such as a dead PC's:
#
#   tools/handoff.sh forget SHA256:...   (which fills in the placeholders
#                                         below and runs this with
#                                         tools/tv.sh script)
#
# Every line that holds that key goes, and no other. It refuses, changing
# nothing, unless the key of the PC running it is in the file, on a line that
# is not a comment, and stays there, so it never locks out tools/tv.sh. The
# file as it was is kept beside it, in authorized_keys.before-forget-<time>.
# It changes only through a copy of this run's own that is checked and then
# moved over it whole. busybox sh.
set -eu

DROP='@DROP@'
KEEP='@KEEP@'
STAMP='@STAMP@'
AK=/home/root/.ssh/authorized_keys
NEW=$AK.lumen-new.$$

trap 'rm -f "$NEW"' EXIT
trap 'exit 1' HUP INT TERM

fail() {
    echo "forget.sh: $*; authorized_keys was not changed" >&2
    exit 1
}

# Both keys went through tools/handoff.sh's checks already; check them again.
for k in "$DROP" "$KEEP"; do
    case $k in
        '' | *[!A-Za-z0-9+/=]*) fail "a key is not base64: were the placeholders filled in?" ;;
    esac
done
[ "$DROP" != "$KEEP" ] || fail "that is the key of the PC running this"
case $STAMP in
    [0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]T[0-9][0-9][0-9][0-9][0-9][0-9]Z) ;;
    *) fail "the stamp is not a time: were the placeholders filled in?" ;;
esac
if [ ! -f $AK ] || [ -L $AK ]; then
    fail "$AK is not a plain file"
fi

# holds KEY FILE [open]: how many lines of FILE hold KEY as a whole field, as
# sshd and dropbear read them; with "open", only lines that are not comments
# (# first, after any blanks), the ones that open the TV.
holds() {
    awk -v k="$1" -v act="${3:-}" 'act != "" && /^[ \t]*#/ { next }
        { for (i = 1; i <= NF; i++) if ($i == k) { n++; next } } END { print n + 0 }' "$2"
}

drop=$(holds "$DROP" $AK)
keep=$(holds "$KEEP" $AK open)
if [ "$drop" = 0 ]; then
    echo "no line in $AK holds that key; nothing to do"
    exit 0
fi
[ "$keep" -gt 0 ] || fail "the key of the PC running this is not in $AK"

lines=$(grep -c '' $AK || true)
rm -f "$NEW"
cp -p $AK "$NEW"
awk -v k="$DROP" '{ for (i = 1; i <= NF; i++) if ($i == k) next } { print }' $AK >"$NEW"
if [ "$(holds "$DROP" "$NEW")" != 0 ] || [ "$(holds "$KEEP" "$NEW" open)" != "$keep" ] ||
    [ "$(grep -c '' "$NEW" || true)" != $((lines - drop)) ]; then
    fail "the copy without that key came out wrong"
fi
cp -p $AK "$AK.before-forget-$STAMP"
mv "$NEW" $AK
echo "took $drop line(s) with that key out of $AK; the file as it was: $AK.before-forget-$STAMP"
