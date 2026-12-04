"""Tests for tools/guard/lookups.py: python3 -I -m unittest discover -s tools/tests

The logs here are written in the format lumen-guard writes, with example names.
"""

import io
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'guard'))

import lookups  # noqa: E402

T0 = 1793318400  # 2026-10-30 00:00:00Z
DAY = 86400


def line(t, name, verdict='allow', qtype='A'):
    """One log line, `t` seconds after T0."""
    return f'{T0 + t} {qtype} {name} {verdict}\n'


class GuardLogTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        os.makedirs(os.path.join(self.dir.name, 'rules', 'imported'))
        self.write('rules/allowlist.txt', 'netflix.com\nlumen.invalid\n')
        self.write('rules/carve-outs.txt', '=logs.netflix.com\n')
        self.write('rules/required-blocks.txt', 'snu.lge.com\n')
        self.write('rules/imported/list.txt', '*.ads.example\n')

    def write(self, name, text):
        path = os.path.join(self.dir.name, name)
        with open(path, 'w', encoding='ascii', newline='') as f:
            f.write(text)
        return path

    def pull(self, name, rotated=None, live=None):
        """A pull folder as tools/guard.sh log keeps it: lookups.log.1 and
        lookups.log, each given as its lines, or left out."""
        os.makedirs(os.path.join(self.dir.name, name))
        if rotated is not None:
            self.write(f'{name}/lookups.log.1', ''.join(rotated))
        if live is not None:
            self.write(f'{name}/lookups.log', ''.join(live))
        return os.path.join(self.dir.name, name)

    def run_main(self, *logs, owner=None):
        """The report; what went to stderr is left in self.err."""
        args = [*logs, '--rules', os.path.join(self.dir.name, 'rules')]
        if owner:
            args += ['--owner', self.write('owner.txt', owner)]
        with redirect_stdout(io.StringIO()) as out, redirect_stderr(io.StringIO()) as err:
            code = lookups.main(args)
        self.assertEqual(code, 0)
        self.err = err.getvalue()
        return out.getvalue()

    def test_counts_names_across_both_files(self):
        old = self.write('lookups.log.1', f'{T0} A www.netflix.com allow\n'
                                          f'{T0 + 1} AAAA www.netflix.com allow\n')
        new = self.write('lookups.log', f'{T0 + 60} A www.netflix.com allow\n'
                                        f'{T0 + 61} A snu.lge.com block\n'
                                        f'{T0 + 62} A new.example learn\n'
                                        f'{T0 + 63} A x.ads.example would-block\n'
                                        f'{T0 + 64} A logs.netflix.com allow\n'
                                        f'{T0 + 65} - - block\n')
        report = self.run_main(old, new)
        self.assertIn('1 pull(s), 2 file(s): 8 lines read, 0 of them left out as overlap '
                      'with an earlier pull. 8 lookups of 6 names', report)
        self.assertIn('Logged block or would-block: 3 lookups of 3 names; '
                      'learned: 1 lookups of 1 names.', report)
        self.assertIn('These G2 rules block 4 lookups of 4 names.', report)
        self.assertIn('| www.netflix.com | 3 | A, AAAA | 2026-10-30 00:00:00Z | 2026-10-30 00:01:00Z '
                      '| allow | allow | allowlist |', report)
        self.assertIn('| block | block | required |', report)
        self.assertIn('| new.example | 1 | A |', report)
        self.assertIn('| learn | block | default |', report)
        self.assertIn('| would-block | block | list |', report)
        # Allowed when Guard logged it, carved out now.
        self.assertIn('| logs.netflix.com | 1 | A |', report)
        self.assertIn('| allow | block | carve-outs |', report)
        self.assertIn('| - | 1 | - |', report)
        # Most looked-up first.
        self.assertLess(report.index('www.netflix.com'), report.index('snu.lge.com'))
        # The day: 8 lookups of 6 names, 3 logged as refused, 4 the rules block now.
        self.assertIn('| 2026-10-30 | 8 | 6 | 3 | 4 |', report)

    def test_the_owners_file_counts(self):
        log = self.write('lookups.log', f'{T0} A new.example learn\n')
        report = self.run_main(log, owner='=new.example\n')
        self.assertIn('| learn | allow | owner |', report)
        self.assertIn('These G2 rules block 0 lookups of 0 names.', report)
        self.assertIn('| 2026-10-30 | 1 | 1 | 0 | 0 |', report)

    def test_bad_lines_are_skipped_and_counted(self):
        log = self.write('lookups.log', f'{T0} A a.example allow\nhalf a line\n'
                                        f'{T0} A two words allow extra\nnot-a-time A b.example allow\n'
                                        '99999999999999999999 A c.example allow\n'
                                        f'{"9" * 5000} A d.example allow\n')
        report = self.run_main(log)
        self.assertIn('1 lookups of 1 names', report)
        self.assertIn('5 of 6 lines skipped', report)

    def test_the_hooks_heartbeat_probes_are_left_out(self):
        log = self.write('lookups.log', f'{T0} A www.netflix.com allow\n'
                                        f'{T0 + 60} A heartbeat.lumen.invalid allow\n'
                                        f'{T0 + 120} A heartbeat.lumen.invalid allow\n'
                                        f'{T0 + 121} A lumen-probe.invalid allow\n')
        report = self.run_main(log)
        self.assertIn('2 lookups of 2 names', report)
        self.assertIn('0 of 4 lines skipped, 2 heartbeat probes (*.lumen.invalid) left out', report)
        self.assertNotIn('heartbeat.lumen.invalid', report.split('left out', 1)[1])
        self.assertIn('| lumen-probe.invalid | 1 | A |', report)
        # Not under lumen.invalid, so no rule allows it.
        self.assertIn('| 2026-10-30 | 2 | 2 | 0 | 1 |', report)

    def test_names_stay_in_one_cell(self):
        log = self.write('lookups.log', f'{T0} TXT evil|name allow\n')
        self.assertIn('| evil\\|name | 1 | TXT |', self.run_main(log))

    def test_an_empty_log_says_so(self):
        report = self.run_main(self.write('lookups.log', ''))
        self.assertIn('0 lookups of 0 names', report)
        self.assertIn('| none | | | | | | | |', report)
        self.assertIn('| none | | | | |\n', report)

    def test_a_missing_file_fails(self):
        with redirect_stderr(io.StringIO()) as err:
            self.assertEqual(lookups.main([os.path.join(self.dir.name, 'nope.log')]), 1)
        self.assertIn('lookups.py:', err.getvalue())

    # Pulls: tools/guard.sh log's dated folders.

    def test_one_pull_alone_counts_as_its_files_do(self):
        rotated = [line(0, 'www.netflix.com'), line(1, 'snu.lge.com', 'would-block')]
        live = [line(60, 'www.netflix.com'), line(61, 'new.example', 'learn')]
        folder = self.pull('2026-12-04', rotated, live)
        report = self.run_main(folder)
        self.assertIn('1 pull(s), 2 file(s): 4 lines read, 0 of them left out', report)
        self.assertIn('4 lookups of 3 names', report)
        self.assertEqual(report, self.run_main(os.path.join(folder, 'lookups.log.1'),
                                               os.path.join(folder, 'lookups.log')))
        # Files of one folder are one pull, lookups.log.1 first, in any order given.
        self.assertEqual(report, self.run_main(os.path.join(folder, 'lookups.log'),
                                               os.path.join(folder, 'lookups.log.1')))

    def test_overlapping_pulls_count_each_line_once(self):
        a, b, c, d, e = (line(i, f'{n}.example') for i, n in enumerate('abcde'))
        first = self.pull('2026-12-04', [a, b], [c])
        second = self.pull('2026-12-06', [a, b], [c, d, e])
        report = self.run_main(first, second)
        self.assertIn('2 pull(s), 4 file(s): 8 lines read, 3 of them left out as overlap', report)
        self.assertIn('5 lookups of 5 names', report)
        self.assertIn('0 of 5 lines skipped', report)

    def test_the_same_pull_twice_counts_once(self):
        folder = self.pull('2026-12-04', [line(0, 'a.example')], [line(1, 'b.example')])
        report = self.run_main(folder, folder)
        self.assertIn('2 pull(s), 4 file(s): 4 lines read, 2 of them left out', report)
        self.assertIn('2 lookups of 2 names', report)

    def test_a_rotation_between_pulls(self):
        a, b, c, d, e, f = (line(i, f'{n}.example') for i, n in enumerate('abcdef'))
        # Then lookups.log, grown, became lookups.log.1, and a new one began:
        # a and b are in the first pull alone, and still count.
        first = self.pull('2026-12-04', [a, b], [c, d])
        second = self.pull('2026-12-14', [c, d, e], [f])
        report = self.run_main(first, second)
        self.assertIn('2 pull(s), 4 file(s): 8 lines read, 2 of them left out as overlap', report)
        self.assertIn('6 lookups of 6 names', report)
        for n in 'abcdef':
            self.assertIn(f'| {n}.example | 1 | A |', report)

    def test_a_pull_with_one_file_then_a_rotation(self):
        a, b, c = (line(i, f'{n}.example') for i, n in enumerate('abc'))
        first = self.pull('2026-12-04', live=[a, b])
        second = self.pull('2026-12-14', [a, b, c], [])
        report = self.run_main(first, second)
        self.assertIn('2 pull(s), 3 file(s): 5 lines read, 2 of them left out', report)
        self.assertIn('3 lookups of 3 names', report)

    def test_disjoint_pulls_all_count(self):
        # Two rotations or more between them: nothing in common.
        a, b, c, d = (line(i * DAY, f'{n}.example') for i, n in enumerate('abcd'))
        report = self.run_main(self.pull('2026-11-01', [a], [b]), self.pull('2026-12-04', [c], [d]))
        self.assertIn('2 pull(s), 4 file(s): 4 lines read, 0 of them left out', report)
        self.assertIn('4 lookups of 4 names', report)

    def test_identical_lines_in_one_second_all_count(self):
        x = line(5, 'x.example')
        # Asked twice in one second, then once more in that second after the
        # first pull: three lookups, not one.
        report = self.run_main(self.pull('2026-12-04', [], [x, x]),
                               self.pull('2026-12-04.2', [], [x, x, x, line(6, 'y.example')]))
        self.assertIn('6 lines read, 2 of them left out', report)
        self.assertIn('| x.example | 3 | A |', report)
        self.assertIn('4 lookups of 2 names', report)

    def test_identical_lines_across_a_rotation_all_count(self):
        x = line(5, 'x.example')
        # A rotation fell in the burst: the first pull's lookups.log.1 ends as
        # the second's begins. The second shares only the first's lookups.log.
        report = self.run_main(self.pull('2026-12-04', [x], [x]),
                               self.pull('2026-12-04.2', [x, x], [x]))
        self.assertIn('5 lines read, 1 of them left out', report)
        self.assertIn('| x.example | 4 | A |', report)

    def test_a_line_guard_was_still_writing_is_skipped(self):
        a, b = line(0, 'a.example'), line(1, 'b.example')
        first = self.pull('2026-12-04', [], [a, b[:12]])
        report = self.run_main(first)
        self.assertIn('1 lookups of 1 names', report)
        self.assertIn('1 of 2 lines skipped', report)
        # Whole in the next pull, which still matches the first.
        report = self.run_main(first, self.pull('2026-12-05', [], [a, b]))
        self.assertIn('4 lines read, 1 of them left out', report)
        self.assertIn('2 lookups of 2 names', report)
        self.assertIn('1 of 3 lines skipped', report)

    def test_loose_files_make_one_pull_per_folder(self):
        a, b, c = (line(i, f'{n}.example') for i, n in enumerate('abc'))
        first = self.pull('2026-12-04', [a], [b])
        second = self.pull('2026-12-05', [a], [b, c])
        files = [os.path.join(p, f) for p in (first, second) for f in ('lookups.log', 'lookups.log.1')]
        self.assertEqual(self.run_main(*files), self.run_main(first, second))
        self.assertIn('2 pull(s), 4 file(s): 5 lines read, 2 of them left out',
                      self.run_main(*files))

    def test_a_folder_without_a_log_is_left_out_and_said(self):
        empty = os.path.join(self.dir.name, 'empty')
        os.makedirs(empty)
        self.write('empty/notes.txt', line(0, 'a.example'))
        folder = self.pull('2026-12-04', live=[line(0, 'b.example')])
        report = self.run_main(empty, folder)
        self.assertIn(f'no lookups.log in {empty}; left out', self.err)
        self.assertIn('1 pull(s), 1 file(s): 1 lines read', report)
        self.assertIn('| b.example | 1 | A |', report)

    def test_a_folder_of_pulls_is_taken_in_logs_order(self):
        lines = [line(i, f'n{i}.example') for i in range(6)]
        # Each pull the one before and a line more, made out of name order.
        for n, name in enumerate(['2026-12-04', '2026-12-04.2', '2026-12-04.9', '2026-12-04.10',
                                  '2026-12-05']):
            self.pull(name, live=lines[:n + 2])
        # Not pulls: left alone.
        self.pull('2026-12-04.x', live=[line(9, 'x.example')])
        self.pull('notes', live=[line(9, 'y.example')])
        report = self.run_main(self.dir.name)
        self.assertIn('5 pull(s), 5 file(s): 20 lines read, 14 of them left out as overlap', report)
        self.assertIn('6 lookups of 6 names', report)
        self.assertNotIn('x.example', report)
        self.assertEqual(self.err, '')

    def test_a_pull_from_before_the_dated_folders_is_said_and_not_counted(self):
        self.pull('2026-12-04', live=[line(0, 'a.example')])
        self.write('lookups.log', line(0, 'old.example'))
        report = self.run_main(self.dir.name)
        self.assertIn('lookups.log* is a pull from before the dated folders, not counted', self.err)
        self.assertIn('1 lookups of 1 names', report)
        self.assertNotIn('old.example', report)

    def test_an_older_pull_out_of_order_counts_none_of_its_lines(self):
        # Pulled in this order, the second named by a clock a week ahead, so
        # it sorts third: 12-03, 12-10, 12-05, then 12-11 after a rotation.
        # Nine lines in all.
        n = [line(i, f'n{i}.example') for i in range(9)]
        self.pull('2026-12-03', n[0:1], n[1:3])
        self.pull('2026-12-10', n[0:1], n[1:5])
        self.pull('2026-12-05', n[0:1], n[1:7])
        self.pull('2026-12-11', n[1:7], n[7:9])
        report = self.run_main(self.dir.name)
        self.assertIn('2026-12-10 holds only lines the pull before it holds', self.err)
        self.assertNotIn('torn', self.err)
        # Read 3 + 7 + 5 + 8; left out 3, then all 5 of 12-10, then 6.
        self.assertIn('4 pull(s), 8 file(s): 23 lines read, 14 of them left out as overlap', report)
        self.assertIn('9 lookups of 9 names', report)

    def test_a_torn_pull_is_said(self):
        a, b, c = (line(i, f'{n}.example') for i, n in enumerate('abc'))
        # The old lookups.log.1 beside the new lookups.log: a rotation came
        # between the two copies, and b is missing.
        report = self.run_main(self.pull('2026-12-04', [a], [b]), self.pull('2026-12-05', [a], [c]))
        self.assertIn('2026-12-05 shares no lines with the pull before it, yet begins at '
                      '2026-10-30 00:00:00Z, no later than that one ends (2026-10-30 00:00:01Z): '
                      'torn by a rotation', self.err)
        self.assertIn('0 of them left out', report)

    def test_disjoint_pulls_in_order_are_not_said(self):
        a, b, c, d = (line(i, f'{n}.example') for i, n in enumerate('abcd'))
        self.run_main(self.pull('2026-12-04', [a], [b]), self.pull('2026-12-05', [c], [d]))
        self.assertEqual(self.err, '')

    def test_the_lookups_per_day(self):
        report = self.run_main(self.pull('2026-12-04', [
            line(0, 'www.netflix.com'),
            line(1, 'snu.lge.com', 'would-block'),
            line(DAY - 1, 'x.ads.example'),
        ], [
            line(DAY, 'www.netflix.com'),
            line(DAY + 1, 'snu.lge.com', 'block'),
            line(DAY + 2, 'snu.lge.com', 'block'),
            line(DAY + 3, 'new.example', 'learn'),
            line(3 * DAY, 'heartbeat.lumen.invalid'),
        ]))
        days = report.split('## By day (UTC)', 1)[1]
        self.assertIn("Days by the TV's clock, in UTC", days)
        self.assertIn('| Day (UTC) | Lookups | Names | Logged block or would-block | G2 block |', days)
        # x.ads.example was allowed then, and these rules block it now.
        self.assertIn('| 2026-10-30 | 3 | 3 | 1 | 2 |\n| 2026-10-31 | 4 | 3 | 2 | 3 |\n', days)
        # A day with only the heartbeat has no row.
        self.assertNotIn('2026-11-02', days)


if __name__ == '__main__':
    unittest.main()
