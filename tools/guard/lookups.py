#!/usr/bin/env python3
"""Summarises Lumen Guard's lookup log as markdown: names by count, then days.

    python3 -I tools/guard/lookups.py PULL... [--owner FILE]
    python3 -I tools/guard/lookups.py tools/out/guard

tools/guard.sh log fetches the TV's lookups.log.1 and lookups.log into a new
dated folder under tools/out/guard/, a pull, and runs this on that folder.
Each argument is a folder of pulls, taken in tools/guard.sh log's order
(YYYY-MM-DD, then YYYY-MM-DD.2, .3 and on, .10 after .9); a pull folder; or
a log file. Files in one folder make one pull, lookups.log.1 before
lookups.log. The arguments are taken in the order given.

Each log line is `<unix seconds> <type> <name> <verdict>`; this counts the
lookups of each name, the types asked, when it was first and last seen (UTC),
Guard's verdict at the time (allow, learn, block, or would-block in log mode),
and what this checkout's G2 rules (profiles/guard, plus the owner's file if
given) decide now, with the rule that decides: tools/guard/rules.py, the same
rules as Guard's. Then, for each day by the TV's clock in UTC, the lookups,
those Guard logged as block or would-block, and those these rules would block
now. Guard sits behind connman's cache only for the programs that still ask
connman, so a count is at least once per answer's lifetime, not once per app
lookup.

Pulls overlap, and each line counts once. Guard only appends to lookups.log,
and at 4 MiB moves it to lookups.log.1, dropping the one before. So a newer
pull holds an older one's files from one of them on: the same lookups.log.1
and its lookups.log grown (no rotation between the pulls), or its lookups.log
grown into the newer lookups.log.1 (one rotation), or nothing of it (two or
more: what came between is gone). Each pull is matched against the one before
it, in order, as a sequence of lines in just those ways, and the lines it
shares are left out. Lines are never matched one by one, so a name asked
twice in one second, two identical lines, counts twice; and lines that only
an older pull holds, from before a rotation, still count once. A pull the one
before it holds whole (an older pull, out of order) counts none of its lines,
and the next is matched against that one before it. A pull that shares
nothing with the one before it, yet begins no later than that one ends, is
said on stderr: torn by a rotation during its fetch, or out of order, its
shared lines count twice. A last line without its newline, which Guard was
still writing, is skipped.
"""

import argparse
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, '..', 'capture'))
sys.path.insert(0, HERE)

from summarize import Seen, cell, when  # noqa: E402

import rules  # noqa: E402


class Name:
    __slots__ = ('seen', 'types', 'verdicts')

    def __init__(self):
        self.seen, self.types, self.verdicts = Seen(), set(), set()


class Day:
    __slots__ = ('names', 'refused')

    def __init__(self):
        # Lookups of each name that day, and those Guard logged as refused.
        self.names, self.refused = {}, 0


# Lumen's own probes (`lumen-guard supervise`, which the boot hook starts:
# its heartbeat once a minute) end in this; they are Guard's, not the TV's.
PROBE_SUFFIX = '.lumen.invalid'
REFUSED = ('block', 'would-block')
# A log file as Guard names it in a pull folder.
LOG_NAME = re.compile(r'lookups\.log(\.[0-9]+)?')
# A pull folder as tools/guard.sh log names it: the day, then a number for a
# later pull that day.
PULL_NAME = re.compile(r'([0-9]{4}-[0-9]{2}-[0-9]{2})(?:\.([1-9][0-9]*))?')
# Later than any clock Guard reads, and as late as the dates shown go on
# every system: a line with a later time is skipped. Its digits, at most.
MAX_TS = 32503679999  # 2999-12-31 23:59:59Z
MAX_TS_DIGITS = len(str(MAX_TS))


def rotation(path):
    """A pull's files sort oldest first: lookups.log.2, lookups.log.1, lookups.log."""
    m = re.search(r'\.([0-9]+)$', os.path.basename(path))
    return -int(m.group(1)) if m else 0


def pull_order(name):
    """Pull folders sort as tools/guard.sh log makes them: by day, then number."""
    day, n = PULL_NAME.fullmatch(name).groups()
    return day, int(n or 0)


def log_files(folder, entries):
    names = [e for e in entries if LOG_NAME.fullmatch(e) and os.path.isfile(os.path.join(folder, e))]
    return sorted((os.path.join(folder, e) for e in names), key=rotation)


def pulls_of(paths):
    """The arguments as pulls, in the order given: [(where, [file, ...])].

    A folder holding pull folders gives those, in tools/guard.sh log's order.
    Any other folder is one pull, of the log files in it. Files are one pull
    per folder they sit in, placed where the first of them is given."""
    pulls, groups = [], {}
    for path in paths:
        if os.path.isdir(path):
            entries = os.listdir(path)
            kept = sorted((e for e in entries if PULL_NAME.fullmatch(e)
                           and os.path.isdir(os.path.join(path, e))), key=pull_order)
            if not kept:
                pulls.append((path, log_files(path, entries)))
                continue
            if log_files(path, entries):
                print(f'lookups.py: {os.path.join(path, "lookups.log*")} is a pull from before '
                      'the dated folders, not counted: move it into one, named for the day it '
                      'was fetched, to count it', file=sys.stderr)
            for e in kept:
                folder = os.path.join(path, e)
                pulls.append((folder, log_files(folder, os.listdir(folder))))
            continue
        folder = os.path.dirname(os.path.abspath(path))
        if folder not in groups:
            groups[folder] = []
            pulls.append((folder, groups[folder]))
        groups[folder].append(path)
    for files in groups.values():
        files.sort(key=rotation)
    return pulls


def read_pull(paths):
    """A pull's files, oldest first, each as its lines, and how many last
    lines had no newline yet (left out)."""
    files, partial = [], 0
    for path in paths:
        lines = []
        with open(path, encoding='ascii', errors='replace') as f:
            for line in f:
                if line.endswith('\n'):
                    lines.append(line[:-1])
                else:
                    partial += 1
        files.append(lines)
    return files, partial


def parse(line):
    """(time, type, name, verdict), or None for a line Guard did not write."""
    fields = line.split()
    if (len(fields) != 4 or not fields[0].isdigit() or len(fields[0]) > MAX_TS_DIGITS
            or int(fields[0]) > MAX_TS):
        return None
    return int(fields[0]), fields[1], fields[2], fields[3]


def times(files):
    """A pull's first and last times, from the lines that parse."""
    lines = [line for f in files for line in f]
    first = next((p[0] for p in map(parse, lines) if p), None)
    last = next((p[0] for p in map(parse, reversed(lines)) if p), None)
    return first, last


def overlap(older, newer):
    """How many of `newer`'s first lines `older` holds too; each a pull's
    files, oldest first, as lists of lines.

    `newer` holds `older`'s files from one of them on: those Guard had closed
    whole and unchanged, then the one it was writing, perhaps grown since.
    The first file of `older` from which that fits is where the shared lines
    start; if none fits, the pulls share nothing."""
    for start in range(len(older)):
        closed, live = older[start:-1], older[-1]
        if (len(newer) > len(closed) and newer[:len(closed)] == closed
                and newer[len(closed)][:len(live)] == live):
            return sum(len(f) for f in older[start:])
    return 0


class Log:
    """Every pull's lines, each counted once."""

    def __init__(self):
        self.names, self.days = {}, {}
        self.pulls = self.files = self.read = self.overlap = 0
        self.skipped = self.probes = 0

    @property
    def lines(self):
        """The lines read, less those left out as overlap."""
        return self.read - self.overlap

    def add_pull(self, where, files, partial, before):
        """Counts the lines of a pull, `files`, that `before`, the pull
        before it (or None), lacks. Returns the pull to match the next one
        against."""
        self.pulls += 1
        self.files += len(files)
        total = sum(len(f) for f in files)
        self.read += total + partial
        self.skipped += partial
        shared = overlap(before, files) if before else 0
        if before and shared < total and overlap(files, before) == total:
            # An older pull than the one before it: its lines are counted already.
            self.overlap += total
            print(f'lookups.py: {where} holds only lines the pull before it holds, an older '
                  'pull out of order; none of it counted', file=sys.stderr)
            return before
        if before and total and not shared:
            first, last = times(files)[0], times(before)[1]
            if first is not None and last is not None and first <= last:
                print(f'lookups.py: {where} shares no lines with the pull before it, yet begins '
                      f'at {when(first)}, no later than that one ends ({when(last)}): torn by a '
                      'rotation during its fetch, or out of order? Lines in both count twice',
                      file=sys.stderr)
        self.overlap += shared
        for line in [line for f in files for line in f][shared:]:
            self.add_line(line)
        return files

    def add_line(self, line):
        fields = parse(line)
        if fields is None:
            self.skipped += 1
            return
        ts, qtype, name, verdict = fields
        if name.endswith(PROBE_SUFFIX):
            self.probes += 1
            return
        entry = self.names.setdefault(name, Name())
        entry.seen.add(ts)
        entry.types.add(qtype)
        entry.verdicts.add(verdict)
        day = self.days.setdefault(when(ts)[:10], Day())
        day.names[name] = day.names.get(name, 0) + 1
        if verdict in REFUSED:
            day.refused += 1


def read_log(paths):
    """Reads the pulls given, oldest first, into a Log."""
    log, before = Log(), None
    for where, files in pulls_of(paths):
        if not files:
            print(f'lookups.py: no lookups.log in {where}; left out', file=sys.stderr)
            continue
        lines, partial = read_pull(files)
        before = log.add_pull(where, lines, partial, before)
    return log


def lookups_of(names):
    return sum(n.seen.count for n in names.values())


def render(log, decide):
    """`decide(name)` gives (verdict, source) under this checkout's rules."""
    names = log.names
    first = min((n.seen.first for n in names.values()), default=None)
    last = max((n.seen.last for n in names.values()), default=None)
    refused = {k: n for k, n in names.items() if n.verdicts & set(REFUSED)}
    learned = {k: n for k, n in names.items() if 'learn' in n.verdicts}
    now = {k: decide(k) for k in names if k != '-'}
    blocked_now = {k: names[k] for k, (v, _) in now.items() if v == 'block'}
    out = ['# Guard lookups', '']
    out.append(f'{log.pulls} pull(s), {log.files} file(s): {log.read} lines read, '
               f'{log.overlap} of them left out as overlap with an earlier pull. '
               f'{lookups_of(names)} lookups of {len(names)} names, '
               f'{when(first)} to {when(last)}; {log.skipped} of {log.lines} lines skipped, '
               f'{log.probes} heartbeat probes (*{PROBE_SUFFIX}) left out. '
               f'Logged block or would-block: {lookups_of(refused)} lookups of '
               f'{len(refused)} names; learned: {lookups_of(learned)} lookups of '
               f'{len(learned)} names. These G2 rules block {lookups_of(blocked_now)} '
               f'lookups of {len(blocked_now)} names.')
    out.append('Counts are lookups that reached Guard, each log line once however the pulls '
               'overlap. Logged is what Guard said at the time; G2 is what this checkout\'s '
               'rules (profiles/guard and the owner\'s file, if given) decide now, and Rule '
               'the rule that decides ("-" for a query Guard could not read).')
    out += ['', '| Name | Lookups | Types | First seen | Last seen | Logged | G2 | Rule |',
            '|---|---:|---|---|---|---|---|---|']
    for name, n in sorted(names.items(), key=lambda x: (-x[1].seen.count, x[0])):
        verdict, source = now.get(name, ('-', '-'))
        out.append(f'| {cell(name)} | {n.seen.count} | {cell(", ".join(sorted(n.types)))} '
                   f'| {when(n.seen.first)} | {when(n.seen.last)} '
                   f'| {cell(", ".join(sorted(n.verdicts)))} | {verdict} | {cell(source)} |')
    if not names:
        out.append('| none | | | | | | | |')
    out += ['', '## By day (UTC)', '',
            'Days by the TV\'s clock, in UTC: each line\'s unix time. Logged is the lookups '
            'Guard logged as block or would-block that day; G2 those these rules would '
            'block now.',
            '', '| Day (UTC) | Lookups | Names | Logged block or would-block | G2 block |',
            '|---|---:|---:|---:|---:|']
    for day, d in sorted(log.days.items()):
        g2 = sum(c for k, c in d.names.items() if k in blocked_now)
        out.append(f'| {day} | {sum(d.names.values())} | {len(d.names)} | {d.refused} | {g2} |')
    if not log.days:
        out.append('| none | | | | |')
    return '\n'.join(out) + '\n'


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split('\n\n', 1)[0])
    parser.add_argument('logs', nargs='+', metavar='PULL',
                        help="tools/guard.sh log's folder of pulls, pull folders (oldest first) "
                             'or log files')
    parser.add_argument('--rules', default=rules.PROFILE, help='default: profiles/guard')
    parser.add_argument('--owner', help="the owner's file, if any")
    args = parser.parse_args(argv)
    try:
        log = read_log(args.logs)
        owner = None
        if args.owner:
            with open(args.owner, encoding='utf-8', errors='replace') as f:
                owner = rules.parse_owner(f.read())
    except OSError as e:
        print(f'lookups.py: {e}', file=sys.stderr)
        return 1
    profile = rules.Rules(args.rules)
    for w in profile.warnings:
        print(f'lookups.py: {w}', file=sys.stderr)
    sys.stdout.write(render(log, lambda name: profile.decide(name, owner)))
    return 0


if __name__ == '__main__':
    sys.exit(main())
