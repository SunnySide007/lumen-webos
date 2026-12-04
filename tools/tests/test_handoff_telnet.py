"""Tests for tools/handoff/telnet.py: python3 -I -m unittest discover -s tools/tests

A fake telnetd on 127.0.0.1 plays Homebrew Channel's busybox telnetd -l
/bin/sh: it asks for options, prints a prompt, echoes each line it gets and
runs it with sh, with /home/root moved into this test's folder. Nothing
reaches a TV. The keys are made up.
"""

import io
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'handoff'))

import telnet  # noqa: E402

IAC, DONT, DO, WONT, WILL, SB, SE = 255, 254, 253, 252, 251, 250, 240
TTYPE, ECHO, SGA = 24, 1, 3
KEY = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForLumenHandoffTestsOnly0123456789ab lumen-tv-argon'
OLD = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAnOldPCsFakeKeyThatDiedWithIt0123456789abcd lumen-tv'
STAMP = '20261203T221500Z'
SH = shutil.which('sh')
PROMPT = b'root@LGwebOSTV:/# '


def closed_port():
    s = socket.socket()
    s.bind(('127.0.0.1', 0))
    port = s.getsockname()[1]
    s.close()
    return port


def on_tv(line, tv_root):
    """The line as the fake TV's shell runs it: /home/root/ under tv_root."""
    return line.replace('/home/root/', tv_root.as_posix() + '/home/root/')


class Recorder:
    def __init__(self):
        self.sent = bytearray()

    def sendall(self, data):
        self.sent += data


class FakeTelnetd:
    """One connection, as busybox telnetd -l /bin/sh: options first, cut in
    two, then a prompt; each line it gets is echoed and answered, until exit.
    reply(line) answers in place of the shell when given."""

    def __init__(self, tv_root=None, reply=None):
        self.tv_root = tv_root
        self.reply = reply
        self.lines = []
        self.options = bytearray()
        self.listener = socket.socket()
        self.listener.bind(('127.0.0.1', 0))
        self.listener.listen(1)
        self.port = self.listener.getsockname()[1]
        self.thread = threading.Thread(target=self.serve, daemon=True)
        self.thread.start()

    def serve(self):
        conn, _ = self.listener.accept()
        with conn:
            conn.settimeout(10)
            try:
                conn.sendall(bytes([IAC, DO, TTYPE, IAC, WILL]))
                time.sleep(0.05)
                conn.sendall(bytes([ECHO, IAC, WILL, SGA]) + b'\r\n' + PROMPT)
                self.talk(conn)
            except OSError:
                pass

    def talk(self, conn):
        buf = bytearray()
        while True:
            data = conn.recv(4096)
            if not data:
                return
            buf += data
            while len(buf) >= 3 and buf[0] == IAC:
                self.options += buf[:3]
                del buf[:3]
            while b'\n' in buf:
                raw, _, rest = bytes(buf).partition(b'\n')
                buf = bytearray(rest)
                line = raw.decode('ascii').rstrip('\r')
                self.lines.append(line)
                if line == 'exit':
                    return
                conn.sendall(raw + b'\r\n' + self.answer(line).replace(b'\n', b'\r\n') + PROMPT)

    def answer(self, line):
        if self.reply is not None:
            return self.reply(line)
        done = subprocess.run([SH, '-c', on_tv(line, self.tv_root)], capture_output=True, timeout=10)
        return done.stdout + done.stderr

    def close(self):
        self.thread.join(5)
        self.listener.close()


class StripIacTest(unittest.TestCase):
    def test_refuses_every_option_offered_or_asked_for(self):
        sock = Recorder()
        data, rest = telnet.strip_iac(sock, bytes([
            IAC, DO, TTYPE, IAC, WILL, ECHO, IAC, WILL, SGA, IAC, DONT, 5, IAC, WONT, 6]) + b'# ')
        self.assertEqual((data, rest), (b'# ', b''))
        self.assertEqual(bytes(sock.sent), bytes([IAC, WONT, TTYPE, IAC, DONT, ECHO, IAC, DONT, SGA]))

    def test_drops_subnegotiation_and_unescapes_255(self):
        data, rest = telnet.strip_iac(Recorder(), b'a' + bytes([IAC, SB, TTYPE, 1, IAC, SE]) +
                                      b'b' + bytes([IAC, IAC]) + b'c')
        self.assertEqual((data, rest), (b'ab\xffc', b''))

    def test_keeps_a_command_a_read_cut_off_for_the_next(self):
        sock = Recorder()
        data, rest = telnet.strip_iac(sock, b'x' + bytes([IAC, DO]))
        self.assertEqual((data, rest), (b'x', bytes([IAC, DO])))
        data, rest = telnet.strip_iac(sock, rest + bytes([TTYPE]) + b'y')
        self.assertEqual((data, rest), (b'y', b''))
        self.assertEqual(bytes(sock.sent), bytes([IAC, WONT, TTYPE]))
        for cut in (bytes([IAC]), bytes([IAC, SB, TTYPE, 1])):
            self.assertEqual(telnet.strip_iac(sock, b'z' + cut), (b'z', cut))


@unittest.skipUnless(SH, 'needs sh')
class AddCommandTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tv = Path(tmp.name)
        self.ssh = self.tv / 'home' / 'root' / '.ssh'
        self.ssh.mkdir(parents=True)
        self.ak = self.ssh / 'authorized_keys'
        self.ak.write_bytes((OLD + '\n').encode())

    def run_on_tv(self, line):
        return subprocess.run([SH, '-c', on_tv(line, self.tv)], capture_output=True, text=True, timeout=10)

    def test_adds_the_key_once_and_keeps_the_file_as_it_was(self):
        done = self.run_on_tv(telnet.add_command(KEY, STAMP))
        self.assertIn('keys: 2\nKEY-ADDED\n', done.stdout)
        self.assertEqual(self.ak.read_bytes(), (OLD + '\n\n' + KEY + '\n').encode())
        self.assertEqual((self.ssh / f'authorized_keys.before-rekey-{STAMP}').read_bytes(), (OLD + '\n').encode())
        done = self.run_on_tv(telnet.add_command(KEY, '20261203T221600Z'))
        self.assertIn('keys: 2\nKEY-ADDED\n', done.stdout)
        self.assertEqual(self.ak.read_text().count(KEY), 1)

    def test_makes_the_folder_and_the_file_when_neither_is_there(self):
        shutil.rmtree(self.ssh)
        done = self.run_on_tv(telnet.add_command(KEY, STAMP))
        self.assertIn('keys: 1\nKEY-ADDED\n', done.stdout)
        self.assertEqual(self.ak.read_bytes(), ('\n' + KEY + '\n').encode())
        self.assertEqual(sorted(p.name for p in self.ssh.iterdir()), ['authorized_keys'])
        if os.name == 'posix':
            self.assertEqual(self.ssh.stat().st_mode & 0o777, 0o700)
            self.assertEqual(self.ak.stat().st_mode & 0o777, 0o600)

    def test_a_key_only_in_lines_commented_out_is_not_there(self):
        self.ak.write_bytes(('# ' + KEY + '\n  #' + KEY + '\n' + OLD + '\n').encode())
        done = self.run_on_tv(telnet.add_command(KEY, STAMP))
        self.assertIn('keys: 4\nKEY-ADDED\n', done.stdout)
        lines = self.ak.read_text().splitlines()
        self.assertEqual(lines[-1], KEY)
        self.assertEqual(lines.count(KEY), 1)

    def test_only_what_echo_prints_holds_the_marker(self):
        self.assertNotIn(telnet.MARKER, telnet.add_command(KEY, STAMP))


class PrintableTest(unittest.TestCase):
    def test_drops_what_a_terminal_would_act_on(self):
        self.assertEqual(telnet.printable('a\r\nb\x1b[2J\tc\x07\x08\x9b\x00d\n'), 'a\nb[2J\tcd\n')


@mock.patch.object(telnet, 'GREETING_WAIT', 0.3)
@mock.patch.object(telnet, 'ANSWER_WAIT', 1.0)
class AddkeyTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.pub = self.dir / 'lumen_tv.pub'
        self.pub.write_bytes((KEY + '\n').encode())

    def addkey(self, port, stamp=STAMP):
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = telnet.addkey('127.0.0.1', str(self.pub), stamp, port)
        return code, out.getvalue(), err.getvalue()

    @unittest.skipUnless(SH, 'needs sh')
    def test_adds_the_key_and_refuses_every_option(self):
        ssh = self.dir / 'tv' / 'home' / 'root' / '.ssh'
        ssh.mkdir(parents=True)
        (ssh / 'authorized_keys').write_bytes((OLD + '\n').encode())
        tv = FakeTelnetd(tv_root=self.dir / 'tv')
        code, out, err = self.addkey(tv.port)
        tv.close()
        self.assertEqual(code, 0, err)
        self.assertEqual(out, 'the TV says keys: 2\n')
        self.assertEqual((ssh / 'authorized_keys').read_bytes(), (OLD + '\n\n' + KEY + '\n').encode())
        self.assertEqual(tv.lines, [telnet.add_command(KEY, STAMP), 'exit'])
        self.assertEqual(bytes(tv.options), bytes([IAC, WONT, TTYPE, IAC, DONT, ECHO, IAC, DONT, SGA]))

    def test_the_echo_of_the_command_is_not_its_answer(self):
        tv = FakeTelnetd(reply=lambda line: b'')
        code, out, err = self.addkey(tv.port)
        tv.close()
        self.assertEqual(code, 1)
        self.assertIn('the TV did not confirm the key', err)
        self.assertEqual(tv.lines[-1], 'exit')

    def test_an_error_from_the_shell_fails(self):
        tv = FakeTelnetd(reply=lambda line: b'sh: syntax error: unexpected "("\n')
        code, out, err = self.addkey(tv.port)
        tv.close()
        self.assertEqual(code, 1)
        self.assertIn('syntax error', err)

    def test_prints_what_the_tv_said_without_control_characters(self):
        tv = FakeTelnetd(reply=lambda line: b'\x1b]0;owned\x07\x1b[2Jsh: oops\x08!\n')
        code, out, err = self.addkey(tv.port)
        tv.close()
        self.assertEqual(code, 1)
        self.assertIn(']0;owned[2Jsh: oops!', err)
        for c in '\x1b\x07\x08\r':
            self.assertNotIn(c, err)

    def test_refuses_what_is_not_one_plain_ed25519_key(self):
        port = closed_port()
        for text in ('ssh-rsa AAAAB3NzaC1yc2E lumen\n', KEY + '\n' + KEY + '\n',
                     KEY + "'; reboot; '\n", 'command="sh" ' + KEY + '\n', ''):
            self.pub.write_bytes(text.encode())
            code, out, err = self.addkey(port)
            self.assertEqual(code, 2, text)
            self.assertIn('is not one ed25519 public key', err)

    def test_refuses_a_stamp_that_is_not_a_time(self):
        code, out, err = self.addkey(closed_port(), stamp='now; reboot')
        self.assertEqual(code, 2)
        self.assertIn('the stamp must look like', err)

    def test_says_so_when_nothing_answers(self):
        code, out, err = self.addkey(closed_port())
        self.assertEqual(code, 1)
        self.assertIn('no telnet on 127.0.0.1', err)


class ProbeTest(unittest.TestCase):
    def test_open_and_closed(self):
        listener = socket.socket()
        listener.bind(('127.0.0.1', 0))
        listener.listen(1)
        self.addCleanup(listener.close)
        self.assertEqual(telnet.probe('127.0.0.1', listener.getsockname()[1]), 0)
        self.assertEqual(telnet.probe('127.0.0.1', closed_port()), 1)


class MainTest(unittest.TestCase):
    def test_usage(self):
        err = io.StringIO()
        with redirect_stderr(err):
            self.assertEqual(telnet.main([]), 2)
            self.assertEqual(telnet.main(['addkey', 'host']), 2)
        self.assertIn('telnet.py probe HOST [PORT]', err.getvalue())


if __name__ == '__main__':
    unittest.main()
