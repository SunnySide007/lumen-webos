#!/bin/sh
# Adds one PC's public key to root's authorized_keys:
#
#   tools/handoff.sh add FILE.pub   (which fills in the placeholders below
#                                    and runs this with tools/tv.sh script)
#
# The line is the key alone, ed25519 with a plain comment, last in the file.
# The file as it was is kept beside it, in authorized_keys.before-add-<time>.
# It changes only through a copy of this run's own that is checked and then
# moved over it whole, so a dropped connection never leaves half a file, and
# a key that is there already is not added again. Every other line stays as
# it was. Lumen Remote's key is never added this way: as a plain line it
# would be a root shell for the phone. busybox sh.
set -eu

LINE='@LINE@'
STAMP='@STAMP@'
AK=/home/root/.ssh/authorized_keys
NEW=$AK.lumen-new.$$

trap 'rm -f "$NEW"' EXIT
trap 'exit 1' HUP INT TERM

fail() {
    echo "add.sh: $*; authorized_keys was not changed" >&2
    exit 1
}

case $STAMP in
    [0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]T[0-9][0-9][0-9][0-9][0-9][0-9]Z) ;;
    *) fail "the stamp is not a time: were the placeholders filled in?" ;;
esac

# The line went through tools/handoff.sh's check already; it lands in the
# file, so check it again here.
type=${LINE%% *}
rest=${LINE#"$type"}
rest=${rest# }
key=${rest%% *}
comment=${rest#"$key"}
[ "$type" = ssh-ed25519 ] || fail "not an ed25519 key: were the placeholders filled in?"
case $key in
    *[!A-Za-z0-9+/]*) fail "the key is not base64" ;;
    AAAAC3NzaC1lZDI1NTE5AAAAI*) ;;
    *) fail "the key is not an ed25519 key" ;;
esac
[ ${#key} -eq 68 ] || fail "the key is not 68 characters long"
case ${comment# } in
    *[!A-Za-z0-9._@-]*) fail "the comment has more than letters, digits and ._@-" ;;
    lumen-remote) fail "that is Lumen Remote's key, which tools/remote.sh install gives its own restricted line" ;;
esac

if [ ! -f $AK ] || [ -L $AK ]; then
    fail "$AK is not a plain file"
fi
# A key counts as there when a line holds it as a whole field, as sshd and
# dropbear read the file; a line that starts with #, after any blanks, is a
# comment to both, and opens nothing.
if awk -v k="$key" '/^[ \t]*#/ { next } { for (i = 1; i <= NF; i++) if ($i == k) found = 1 } END { exit !found }' $AK; then
    echo "authorized_keys has this key already"
    exit 0
fi

others=$(grep -vxF "$LINE" $AK | sha256sum)
rm -f "$NEW"
cp -p $AK "$NEW"
# A last line without its newline would run into this one.
if [ -s "$NEW" ] && [ -n "$(tail -c 1 "$NEW")" ]; then
    echo >>"$NEW"
fi
printf '%s\n' "$LINE" >>"$NEW"
if [ "$(grep -vxF "$LINE" "$NEW" | sha256sum)" != "$others" ] ||
    [ "$(grep -cxF "$LINE" "$NEW")" != 1 ]; then
    fail "the new file's other lines differ from the old one's"
fi
cp -p $AK "$AK.before-add-$STAMP"
mv "$NEW" $AK
echo "added the key to $AK; the file as it was: $AK.before-add-$STAMP"
