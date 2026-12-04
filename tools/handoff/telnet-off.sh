#!/bin/sh
# Turns Homebrew Channel's Telnet off again, for tools/handoff.sh rekey once
# the PC's key works over SSH (it runs this with tools/tv.sh script). Telnet
# is a root shell for anyone on the network, without a password.
#
# The flag is the one Homebrew Channel's own Telnet switch writes, so its
# settings show the switch off and Telnet stays off after a reboot. Then the
# telnetd it started stops; a session still open runs on until it ends, and
# rekey has closed its own. Homebrew Channel's switch turns Telnet on again.
# busybox sh.
set -eu

FLAG=/var/luna/preferences/webosbrew_telnet_disabled

touch $FLAG
n=0
for p in /proc/[0-9]*; do
    cmd=$(tr '\0' ' ' 2>/dev/null <"$p/cmdline") || continue
    case $cmd in
        telnetd\ * | */telnetd\ * | busybox\ telnetd\ * | */busybox\ telnetd\ *) ;;
        *) continue ;;
    esac
    kill "${p#/proc/}" 2>/dev/null && n=$((n + 1))
done
echo "Telnet off: $FLAG is there, and $n telnetd stopped"
