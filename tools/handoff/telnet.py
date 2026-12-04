#!/usr/bin/env python3
"""Homebrew Channel's telnet, for tools/handoff.sh rekey: the way back into the
TV when no SSH key works because the PC that held it is gone.

    python3 -I tools/handoff/telnet.py probe HOST [PORT]
    python3 -I tools/handoff/telnet.py addkey HOST PUBKEY_FILE STAMP [PORT]

probe exits 0 when the port takes a connection, 1 when it does not. addkey
keeps root's authorized_keys as it was in authorized_keys.before-rekey-STAMP,
adds the key unless a line that is not a comment holds it already, and exits 0
once the TV says it did. Telnet is a root shell for anyone on the network,
without a password: it is the owner's own switch in Homebrew Channel, and
rekey turns it off again over SSH right after.
"""

import re
import socket
import sys
import time

IAC, DONT, DO, WONT, WILL, SB, SE = 255, 254, 253, 252, 251, 250, 240

# One ed25519 public key on one line, with a plain comment: nothing in it can
# mean anything to the TV's shell inside single quotes.
KEY_LINE = re.compile(r'^ssh-ed25519 ([A-Za-z0-9+/]+={0,2})( [A-Za-z0-9._@-]+)?$')
STAMP = re.compile(r'^[0-9]{8}T[0-9]{6}Z$')
MARKER = 'KEY-ADDED'
# Seconds for the greeting and option requests, then for the TV's answer.
GREETING_WAIT = 1.5
ANSWER_WAIT = 6.0


def strip_iac(sock, data):
    """Refuses every option the server offers or asks for. Returns the data
    without telnet's commands, and the start of a command that a read cut
    off, to go in front of the next read."""
    out, i = bytearray(), 0
    while i < len(data):
        b = data[i]
        if b != IAC:
            out.append(b)
            i += 1
            continue
        if i + 1 >= len(data):
            return bytes(out), data[i:]
        cmd = data[i + 1]
        if cmd in (DO, DONT, WILL, WONT):
            if i + 2 >= len(data):
                return bytes(out), data[i:]
            opt = data[i + 2]
            if cmd == DO:
                sock.sendall(bytes([IAC, WONT, opt]))
            elif cmd == WILL:
                sock.sendall(bytes([IAC, DONT, opt]))
            i += 3
        elif cmd == SB:
            end = data.find(bytes([IAC, SE]), i + 2)
            if end < 0:
                return bytes(out), data[i:]
            i = end + 2
        elif cmd == IAC:
            out.append(IAC)
            i += 2
        else:
            i += 2
    return bytes(out), b''


def read_until(sock, marker, seconds):
    """What the server sends, until the marker shows or the time is up."""
    sock.settimeout(0.2)
    end, got, rest = time.monotonic() + seconds, bytearray(), b''
    while time.monotonic() < end:
        try:
            data = sock.recv(4096)
        except socket.timeout:
            continue
        if not data:
            break
        clean, rest = strip_iac(sock, rest + data)
        got += clean
        if marker and marker.encode('ascii') in got:
            break
    return got.decode('utf-8', 'replace')


def add_command(key_line, stamp):
    """The one line the TV's shell runs. The key counts as there only on a
    line that is not a comment (# first, after any blanks), as sshd and
    dropbear read the file. KEY''-ADDED: the shell's echo of the command
    can't match the marker; only what echo prints can."""
    blob = KEY_LINE.match(key_line).group(1)
    return (
        "umask 077; d=/home/root/.ssh; f=$d/authorized_keys; mkdir -p $d; chmod 700 $d; "
        "[ -f $f ] && cp -p $f $f.before-rekey-" + stamp + "; "
        "grep -v '^[[:space:]]*#' $f 2>/dev/null | grep -qF '" + blob + "' || "
        "printf '\\n%s\\n' '" + key_line + "' >> $f; "
        "chmod 600 $f; echo keys: $(grep -c . $f); echo KEY''-ADDED"
    )


# Control characters, but for line breaks and tabs: what the TV says is
# printed here, and must not move the cursor or change the terminal.
CONTROL = re.compile('[\x00-\x08\x0b-\x1f\x7f-\x9f]')


def printable(text):
    """text without the control characters a terminal would act on."""
    return CONTROL.sub('', text.replace('\r\n', '\n'))


def probe(host, port):
    try:
        socket.create_connection((host, port), timeout=4).close()
    except OSError:
        return 1
    return 0


def addkey(host, keyfile, stamp, port):
    with open(keyfile, encoding='ascii') as f:
        lines = [line.strip() for line in f if line.strip()]
    if len(lines) != 1 or not KEY_LINE.match(lines[0]):
        print(f'telnet.py: {keyfile} is not one ed25519 public key with a plain comment', file=sys.stderr)
        return 2
    if not STAMP.match(stamp):
        print(f'telnet.py: the stamp must look like 20261203T221500Z, not {stamp}', file=sys.stderr)
        return 2
    try:
        sock = socket.create_connection((host, port), timeout=8)
    except OSError as e:
        print(f'telnet.py: no telnet on {host}:{port} ({e})', file=sys.stderr)
        return 1
    with sock:
        read_until(sock, None, GREETING_WAIT)
        sock.sendall(add_command(lines[0], stamp).encode('ascii') + b'\n')
        said = read_until(sock, MARKER, ANSWER_WAIT)
        sock.sendall(b'exit\n')
    for line in said.splitlines():
        if re.fullmatch(r'keys: [0-9]+', line.strip()):
            print(f'the TV says {line.strip()}')
    if MARKER not in said:
        print('telnet.py: the TV did not confirm the key; what it said:', file=sys.stderr)
        print(printable(said), file=sys.stderr)
        return 1
    return 0


def main(argv):
    if len(argv) >= 2 and argv[0] == 'probe' and len(argv) <= 3:
        return probe(argv[1], int(argv[2]) if len(argv) == 3 else 23)
    if len(argv) >= 4 and argv[0] == 'addkey' and len(argv) <= 5:
        return addkey(argv[1], argv[2], argv[3], int(argv[4]) if len(argv) == 5 else 23)
    print(__doc__.strip().split('\n\n')[1], file=sys.stderr)
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
