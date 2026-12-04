"""Tests for tools/bench/gate.py: python3 -I -m unittest discover -s tools/tests

The frame-stats.sh text below is the B9's 2026-11-07 run of lane J's build
with {"look":"plain"} (OLED55B9PUA, firmware 05.50.00), cut to the sections
gate.py reads. The summaries and report folders are made up from the
numbers docs/device/bench.md records.
"""

import contextlib
import io
import json
import os
import shutil
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'bench'))

import gate  # noqa: E402

STATS = '''\
windows (fps lines): 24, 1065 frames, 24.3 s
  average frame    22.80 ms (43.9 fps)
  worst frame      49.41 ms
bursts (drew ... idle): 43, 2021 frames, 42.8 s
  average frame    21.61 ms (46.3 fps)
  worst frame      49.41 ms
  burst worst      p50 38.14  p95 42.12  p99 49.41 ms
  missed vsync     42 of 43 bursts had a frame over 25 ms
  skip count       43 of 43 bursts carry it
  vsyncs skipped   563 in all, in 31 of 43 bursts
  per 10 s         131.69 over 42.8 s of motion
  worst burst      64 skipped, 210 frames at 1794098154.961
key repeats (SDL repeat lines): 40 lines from 8 holds
key presses (key ...: lines): 46 shown, 0 not shown, 0 more not timed
  shown after      p50 1  p95 33  max 33 ms
  target 2         46 of 46 within 33 ms
'''

LOG = '''\
[1794095823.499] start: sdl 125, gl 193, renderer 261, assets 433, apps 498, first frame 536 ms
[1794095864.367] key down scancode 80 keycode 0x40000050 (Some(Move(Left)))
[1794095864.934] key down scancode 79 keycode 0x4000004f (Some(Move(Right)))
[1794095900.000] start: sdl 1, gl 1, renderer 1, assets 1, apps 1, first frame 9 ms
'''


class RunNumbers(unittest.TestCase):
    def test_reads_the_bursts_keys_and_start_up(self):
        play = ['{"ready":"Lumen robot remote"}',
                '{"done":96,"first":1.0,"last":46.0,"late_ms":3,"echoes":0}']
        n = gate.run_numbers(STATS, LOG, play, rss_kb=61000, cpu_pct=0.4)
        self.assertEqual(n['bursts'], 43)
        self.assertEqual(n['frames'], 2021)
        self.assertEqual(n['avg_frame_ms'], 21.61)
        self.assertEqual(n['worst_frame_ms'], 49.41)
        self.assertEqual(n['skipped_per_10s'], 131.69)
        self.assertEqual(n['skipped'], 563)
        self.assertEqual(n['bursts_with_miss'], 42)
        self.assertEqual((n['key_p50_ms'], n['key_p95_ms'], n['key_max_ms']), (1.0, 33.0, 33.0))
        self.assertEqual(n['startup_ms'], 536.0, 'the first start line only')
        self.assertEqual(n['platform'], 'sdl')
        self.assertEqual(n['key_downs'], 2)
        self.assertEqual(n['robot_presses'], 96)
        self.assertEqual((n['rss_kb'], n['idle_cpu_pct']), (61000, 0.4))
        self.assertNotIn('yielded', n)

    def test_the_icon_count_of_the_start(self):
        log = ('[1794288397.500] 30 tiles, 4 with icons; left out 0 launch points\n'
               '[1794288460.500] 30 tiles, 30 with icons; left out 0 launch points\n')
        n = gate.run_numbers(STATS, log)
        self.assertEqual((n['tiles'], n['icons']), (30, 4))
        self.assertNotIn('icons', gate.run_numbers(STATS, LOG))

    def test_a_yield_is_kept(self):
        n = gate.run_numbers('', '', ['{"yield":{"node":"event3"},"played":4}'])
        self.assertEqual(n['yielded'], {'node': 'event3'})
        self.assertNotIn('avg_frame_ms', n)

    def test_a_wayland_start_line(self):
        log = '[1.0] start: wayland 40, gl 90, renderer 120, assets 300, apps 350, first frame 410 ms\n'
        self.assertEqual(gate.startup_from_log(log), {'platform': 'wayland', 'startup_ms': 410.0})

    def test_the_platform_is_the_start_lines_after_a_fallback(self):
        log = ('[1.0] platform: wayland (from /x/platform)\n'
               '[1.1] platform: the Wayland path did not start; sdl instead\n'
               '[1.6] start: sdl 150, gl 200, renderer 260, assets 430, apps 490, first frame 530 ms\n')
        self.assertEqual(gate.run_numbers('', log)['platform'], 'sdl')
        self.assertNotIn('platform', gate.run_numbers('', '[1.0] platform: wayland (from x)\n'))

    def test_a_hidden_start_has_a_platform_and_no_start_up(self):
        log = ('[1.0] start: wayland 40, gl 90, renderer -, assets -, apps - ms; '
               'no first frame: started hidden\n'
               '[9.0] start: sdl 1, gl 1, renderer 1, assets 1, apps 1, first frame 9 ms\n')
        self.assertEqual(gate.startup_from_log(log), {'platform': 'wayland'})
        self.assertEqual(gate.platform_from_log(log), 'wayland')
        self.assertIsNone(gate.platform_from_log('[1.0] foreground: first frame after 3 ms\n'))


class HomePress(unittest.TestCase):
    LOG = '''\
[1000.500] foreground: first frame after 3 ms
[1010.250] front app io.github.sunnyside007.lumen.shell: last input 0.1 s ago
[1010.871] foreground: first frame after 12 ms
[1020.000] foreground: not shown after 900 ms: the window lost focus
'''

    def test_the_first_foreground_frame_after_the_press(self):
        n = gate.home_press(self.LOG, 1010.123)
        self.assertEqual(n['target5_ms'], 748)
        self.assertEqual(n['shell_ms'], 12)
        self.assertEqual(n['event'], 'foreground')

    def test_a_frame_not_shown_has_no_target(self):
        n = gate.home_press(self.LOG, 1015.0)
        self.assertNotIn('target5_ms', n)
        self.assertIn('not shown', n['line'])
        self.assertEqual(gate.home_press(self.LOG, 2000.0), {'line': None})


def quiet(fn, *args):
    """fn(*args) with its stdout and stderr kept: (result, out, err)."""
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        result = fn(*args)
    return result, out.getvalue(), err.getvalue()


class Combine(unittest.TestCase):
    def test_medians_over_the_runs(self):
        s = gate.combine([{'avg_frame_ms': 16.9, 'platform': 'sdl'},
                          {'avg_frame_ms': 17.4, 'platform': 'sdl'},
                          {'avg_frame_ms': 16.8, 'platform': 'sdl', 'yielded': {}}])
        self.assertEqual(s['runs'], 3)
        self.assertEqual(s['avg_frame_ms'], 16.9)
        self.assertEqual(s['avg_frame_ms_all'], [16.9, 17.4, 16.8])
        self.assertEqual(s['platform'], 'sdl')
        self.assertNotIn('pattern', s)
        self.assertTrue(s['yielded'])

    def test_refuses_runs_of_more_than_one_platform(self):
        with self.assertRaises(gate.Mixed) as said:
            gate.combine([{'platform': 'sdl'}, {'platform': 'wayland'}],
                         names=['run1.json', 'run2.json'])
        self.assertIn('run1.json sdl, run2.json wayland', str(said.exception))
        # A run that says none, beside runs that say one, is no better.
        with self.assertRaises(gate.Mixed) as said:
            gate.combine([{'platform': 'sdl'}, {'avg_frame_ms': 17.0}])
        self.assertIn('run 2 none', str(said.exception))

    def test_runs_that_say_no_platform_make_a_summary_without_one(self):
        s = gate.combine([{'avg_frame_ms': 17.0}, {'avg_frame_ms': 17.2}])
        self.assertNotIn('platform', s)

    def test_trips_take_the_start_lines_platform_and_the_pattern(self):
        s = gate.combine([{'target5_ms': 198}, {'target5_ms': 212}], pattern='front',
                         platform='wayland')
        self.assertEqual((s['platform'], s['pattern'], s['target5_ms']), ('wayland', 'front', 205))
        with self.assertRaises(gate.Mixed) as said:
            gate.combine([{'platform': 'sdl'}], platform='wayland')
        self.assertIn("the shell's start line wayland", str(said.exception))

    def test_the_command_exits_7_for_mixed_runs_and_writes_nothing(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        paths = []
        for n, platform in [(1, 'sdl'), (2, 'wayland')]:
            paths.append(os.path.join(d, f'run{n}.json'))
            with open(paths[-1], 'w', encoding='utf-8') as f:
                json.dump({'avg_frame_ms': 17.0, 'platform': platform}, f)
        rc, out, err = quiet(gate.main, ['combine'] + paths)
        self.assertEqual(rc, gate.NOT_COMPARABLE)
        self.assertEqual(out, '')
        self.assertIn('run1.json sdl, run2.json wayland', err)
        log = os.path.join(d, 'start.log')
        with open(log, 'w', encoding='utf-8') as f:
            f.write('[1.0] start: wayland 40, gl 90, renderer 120, assets 300, apps 350, '
                    'first frame 410 ms\n')
        rc, out, _ = quiet(gate.main, ['combine', '--pattern', 'apps', '--start', log, paths[1]])
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out)['pattern'], 'apps')
        self.assertEqual(quiet(gate.main, ['combine', '--pattern', 'odd', paths[1]])[0], 2)


class Refusal(unittest.TestCase):
    RUN = {'platform': 'wayland', 'avg_frame_ms': 17.0}

    def test_one_pattern_and_one_platform_compare(self):
        self.assertIsNone(gate.refusal(self.RUN, dict(self.RUN, pattern='run')))
        front = {'pattern': 'front', 'platform': 'wayland'}
        self.assertIsNone(gate.refusal(front, front))

    def test_another_platform_does_not(self):
        why = gate.refusal(self.RUN, {'platform': 'sdl', 'avg_frame_ms': 16.7})
        self.assertEqual(why, 'the summary is on wayland and the baseline on sdl: '
                              'a gate across platforms means nothing')

    def test_a_platform_either_side_lacks_does_not(self):
        self.assertIn('the summary says no platform', gate.refusal({}, self.RUN))
        self.assertIn('the baseline says no platform', gate.refusal(self.RUN, {}))
        self.assertIn('neither', gate.refusal({}, {}))
        # The summaries of before M4 joined the platforms of mixed runs.
        self.assertIn('mixes platforms (sdl,wayland)',
                      gate.refusal({'platform': 'sdl,wayland'}, self.RUN))

    def test_another_pattern_does_not(self):
        why = gate.refusal({'pattern': 'front', 'platform': 'wayland'}, self.RUN)
        self.assertEqual(why, 'the summary is of the front pattern and the baseline of the run one')
        self.assertIn('not a pattern', gate.refusal({'pattern': 'odd', 'platform': 'sdl'}, {}))

    def test_check_says_why_and_exits_7_not_1(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        summary, sdl, wayland = (os.path.join(d, n) for n in ('s.json', 'sdl.json', 'w.json'))
        for path, data in [(summary, {'platform': 'wayland', 'avg_frame_ms': 17.0,
                                      'skipped_per_10s': 1.3, 'startup_ms': 440}),
                           (sdl, {'platform': 'sdl', 'avg_frame_ms': 16.70,
                                  'skipped_per_10s': 0.45, 'startup_ms': 562}),
                           (wayland, {'platform': 'wayland', 'avg_frame_ms': 16.6,
                                      'skipped_per_10s': 0.5, 'startup_ms': 450})]:
            with open(path, 'w', encoding='utf-8') as f:
                json.dump(data, f)
        # Wayland's 17.00 ms would pass SDL's 16.70 + 0.3 ms: refused, not passed.
        rc, out, _ = quiet(gate.main, ['check', summary, sdl])
        self.assertEqual(rc, gate.NOT_COMPARABLE)
        self.assertTrue(out.startswith('not comparable: the summary is on wayland'), out)
        self.assertNotIn('| Limit |', out)
        # The same platform: a limit that fails is 1.
        rc, out, _ = quiet(gate.main, ['check', summary, wayland])
        self.assertEqual(rc, 1)
        self.assertIn('| average frame (ms) | 17.00 | 16.90 | FAIL |', out)


class Gate(unittest.TestCase):
    BASE = {'avg_frame_ms': 16.88, 'skipped_per_10s': 4.7, 'startup_ms': 540, 'rss_kb': 60000}

    def test_the_handoffs_limits(self):
        good = {'runs': 3, 'avg_frame_ms': 17.1, 'avg_frame_ms_all': [17.0, 17.1, 17.15],
                'skipped_per_10s': 12.0, 'startup_ms': 600, 'rss_kb': 65120}
        rows = gate.check(good, self.BASE)
        self.assertTrue(all(ok for *_, ok in rows), rows)
        limits = {name: limit for name, _, limit, _ in rows}
        self.assertAlmostEqual(limits['average frame (ms)'], 17.18)
        self.assertEqual(limits['vsyncs skipped per 10 s'], 12.0)

    def test_each_limit_can_fail(self):
        for key, value in [('avg_frame_ms', 17.19), ('skipped_per_10s', 12.1),
                           ('startup_ms', 601), ('rss_kb', 65121)]:
            bad = {'avg_frame_ms': 16.9, 'skipped_per_10s': 4.0, 'startup_ms': 500,
                   'rss_kb': 60000, key: value}
            self.assertFalse(all(ok for *_, ok in gate.check(bad, self.BASE)), key)

    def test_the_ceiling_and_the_skip_factor(self):
        base = {'avg_frame_ms': 17.1, 'skipped_per_10s': 20.0, 'startup_ms': 500}
        rows = {name: limit for name, _, limit, _ in gate.check({}, base)}
        self.assertEqual(rows['average frame (ms)'], 17.2)
        self.assertEqual(rows['vsyncs skipped per 10 s'], 30.0)

    def test_rss_only_for_a_settled_run(self):
        moving = {'avg_frame_ms': 16.9, 'skipped_per_10s': 4.0, 'startup_ms': 500}
        names = [name for name, *_ in gate.check(moving, self.BASE)]
        self.assertNotIn('RSS after 5 min (kB)', names)
        settled = dict(moving, idle_cpu_pct=0.3)
        rows = {name: ok for name, _, _, ok in gate.check(settled, self.BASE)}
        self.assertFalse(rows['RSS after 5 min (kB)'])
        rows = {name: ok for name, _, _, ok in gate.check(dict(settled, rss_kb=61000), {})}
        self.assertFalse(rows['RSS after 5 min (kB)'], 'no baseline RSS')

    def test_every_run_measured(self):
        good = {'runs': 3, 'avg_frame_ms': 16.9, 'avg_frame_ms_all': [16.9, 16.8, 17.0],
                'skipped_per_10s': 4.0, 'startup_ms': 500}
        self.assertTrue(all(oks(gate.check(good, self.BASE)).values()))
        # A run with no frame numbers: the medians are the others', and fail.
        rows = gate.check(dict(good, avg_frame_ms_all=[16.9, 16.8]), self.BASE)
        self.assertEqual([n for n, ok in oks(rows).items() if not ok], ['runs measured'])
        self.assertIn('| runs measured | 2 of 3 | all | FAIL |', gate.table(rows))
        self.assertFalse(oks(gate.check({'avg_frame_ms': 16.9}, self.BASE))['runs measured'])

    def test_nothing_passes_unmeasured_and_a_yield_fails(self):
        rows = gate.check({'yielded': True}, self.BASE)
        self.assertFalse(any(ok for *_, ok in rows))
        self.assertIn('not measured', gate.table(rows))


def oks(rows):
    return {name: ok for name, _, _, ok in rows}


def limits(rows):
    return {name: limit for name, _, limit, _ in rows}


class FrontGate(unittest.TestCase):
    """Coming back in front: a433623's trips (2026-11-10) as the baseline."""
    BASE = {'pattern': 'front', 'platform': 'wayland', 'runs': 3, 'target5_ms': 211,
            'target5_ms_all': [211, 205, 214], 'fade_skipped': 2, 'slow_frames': 1,
            'complete': True}

    def test_todays_numbers_pass(self):
        rows = gate.check(dict(self.BASE, target5_ms=217, fade_skipped=1, slow_frames=0),
                          self.BASE)
        self.assertTrue(all(oks(rows).values()), rows)
        self.assertEqual(limits(rows), {
            'Home press to Lumen, median (ms)': 241.0,
            'Home presses measured': 'all',
            'vsyncs skipped in the fade, median': 4,
            'slow frames back in front, median': 2,
            'every trip reached its fade': 'yes',
        })
        self.assertNotIn('average frame (ms)', limits(rows))

    def test_the_stutter_before_the_fix_fails(self):
        # 57c4831: 8 vsyncs skipped in the fade, 3 slow frames, 194 ms.
        old = dict(self.BASE, target5_ms=194, fade_skipped=8, slow_frames=3)
        self.assertEqual(oks(gate.check(old, self.BASE)), {
            'Home press to Lumen, median (ms)': True,
            'Home presses measured': True,
            'vsyncs skipped in the fade, median': False,
            'slow frames back in front, median': False,
            'every trip reached its fade': True,
        })

    def test_each_limit_can_fail(self):
        for change, name in [({'target5_ms': 242}, 'Home press to Lumen, median (ms)'),
                             ({'target5_ms_all': [211, 205]}, 'Home presses measured'),
                             ({'fade_skipped': 5}, 'vsyncs skipped in the fade, median'),
                             ({'slow_frames': 3}, 'slow frames back in front, median'),
                             ({'complete': False}, 'every trip reached its fade')]:
            rows = oks(gate.check(dict(self.BASE, **change), self.BASE))
            self.assertFalse(rows.pop(name), name)
            self.assertTrue(all(rows.values()), (name, rows))

    def test_the_ceilings_hold_whatever_the_baseline(self):
        base = dict(self.BASE, target5_ms=235, fade_skipped=3, slow_frames=2)
        found = limits(gate.check(base, base))
        self.assertEqual(found['Home press to Lumen, median (ms)'], 250.0)
        self.assertEqual(found['vsyncs skipped in the fade, median'], 4)
        self.assertEqual(found['slow frames back in front, median'], 2)

    def test_nothing_passes_unmeasured(self):
        rows = gate.check({'pattern': 'front'}, self.BASE)
        self.assertFalse(any(oks(rows).values()))
        no_base = oks(gate.check(self.BASE, {'pattern': 'front'}))
        self.assertFalse(no_base['Home press to Lumen, median (ms)'])
        self.assertFalse(no_base['vsyncs skipped in the fade, median'])


class AppsGate(unittest.TestCase):
    """Target 5 after each app: 3a89955's six presses (2026-11-08)."""
    BASE = {'pattern': 'apps', 'platform': 'sdl', 'runs': 6, 'target5_ms': 222.0,
            'target5_ms_all': [216, 229, 220, 224, 218, 226]}

    def test_target_5_alone(self):
        rows = gate.check(dict(self.BASE, target5_ms=225.0), self.BASE)
        self.assertEqual(list(oks(rows)), ['Home press to Lumen, median (ms)',
                                           'Home presses measured'])
        self.assertTrue(all(oks(rows).values()))

    def test_over_the_baseline_or_the_ceiling_fails(self):
        self.assertFalse(oks(gate.check(dict(self.BASE, target5_ms=252.5), self.BASE))[
            'Home press to Lumen, median (ms)'])
        self.assertEqual(limits(gate.check(self.BASE, self.BASE))[
            'Home press to Lumen, median (ms)'], 250.0)
        rows = gate.check(dict(self.BASE, target5_ms=230.0), dict(self.BASE, target5_ms=199.0))
        self.assertFalse(oks(rows)['Home press to Lumen, median (ms)'])

    def test_a_press_not_measured_fails(self):
        rows = gate.check(dict(self.BASE, target5_ms_all=[216, 229, 220, 224, 218]), self.BASE)
        self.assertFalse(oks(rows)['Home presses measured'])
        self.assertIn('| Home presses measured | 5 of 6 | all | FAIL |', gate.table(rows))


STATS_SDL = STATS
LOG_WAYLAND = '''\
[1794095823.499] start: wayland 40, gl 90, renderer 120, assets 300, apps 350, first frame 410 ms
[1794095864.367] key down scancode 80 keycode 0x40000050 (Some(Move(Left)))
'''
PLAY = ('{"ready":"Lumen robot remote","via":"event3"}\n'
        '{"done":96,"first":1.0,"last":46.0,"late_ms":3,"echoes":192}\n')
FRONT_PRESS = 1794287716.972
FRONT_LOG = '''\
[1794287717.165] lifecycle: relaunch (launchType homeKey)
[1794287717.170] foreground: first frame after 5 ms
[1794287717.170] drew 1 frames in 0 ms (avg 0.00 ms, worst 0.00 ms, 137 quads); 0 vsyncs skipped; idle
[1794287717.562] hero hero-ambient: 3 layers, 7085 KB; decoded in 324.5 ms, uploaded in 41.6 ms
[1794287717.603] slow frame 2: 37.52 ms = loop 0.09 + batch 0.65 + upload 0.00 + submit 36.29 + swap 0.49 ms; 0 uploads, 0 KB, 0 glyphs; faults 4 minor, 0 major
[1794287718.235] drew 37 frames in 670 ms (avg 18.60 ms, worst 37.52 ms, 139 quads); first 37.52, 18.65, 14.35 ms; 2 vsyncs skipped; idle
[1794287718.238] crossfade gradient to hero-ambient: 37 frames; textures 15277 KB at most
'''


def key_output(press):
    """`lumen-ctl key home`'s lines for a press at `press`, or a failed one."""
    if press is None:
        return '{"ready":"Lumen robot remote","via":"event3"}\n{"error":"no remote node"}\n'
    return ('{"ready":"Lumen robot remote","via":"event3"}\n'
            f'{{"done":1,"first":{press},"last":{press + 0.18:.3f},"late_ms":0,"echoes":2}}\n')


def bench_log(status):
    """A report's bench.log, as tools/bench.sh's `say` writes it."""
    return ('21:48:02Z report in tools/out/bench/20261108T214802Z-run\n'
            '21:48:30Z run 1 of 3\n'
            f'21:52:11Z done (exit {status})\n')


class Rerun(unittest.TestCase):
    BASE = {'platform': 'sdl', 'runs': 2, 'avg_frame_ms': 21.6,
            'avg_frame_ms_all': [21.6, 21.6], 'skipped_per_10s': 130.0, 'startup_ms': 540}

    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.dir)

    def put(self, name, text):
        with open(os.path.join(self.dir, name), 'w', encoding='utf-8') as f:
            f.write(text)

    def got(self, name):
        with open(os.path.join(self.dir, name), encoding='utf-8') as f:
            return json.load(f)

    def there(self, name):
        return os.path.exists(os.path.join(self.dir, name))

    def finished(self, planned, status=0):
        """run.txt's planned count and bench.log's last line."""
        self.put('run.txt', f'name test\n{planned}\nmodelName:"OLED55B9PUA"\n')
        self.put('bench.log', bench_log(status))

    def two_runs(self):
        self.put('run1-stats.txt', STATS_SDL)
        self.put('run1.log', LOG)
        self.put('run1-play.jsonl', PLAY)
        self.put('run2-stats.txt', STATS_SDL)
        self.put('run2.log', LOG)
        self.put('run2-proc.txt', 'rss_kb=61000\ncpu_pct=0.40\nmem=310000\n')

    def test_a_run_report_gains_its_platform(self):
        # A report of before M4: its summary says no platform.
        old = json.dumps({'runs': 2, 'avg_frame_ms': 21.61})
        self.put('summary.json', old)
        self.put('run1.json', '{"avg_frame_ms": 21.61}')
        self.two_runs()
        self.finished('runs 2')
        rc, out, _ = quiet(gate.main, ['rerun', self.dir])
        self.assertEqual(rc, 0)
        self.assertIn('rerun: 2 of the run pattern, platform sdl', out)
        self.assertEqual(self.got('run1.json'),
                         gate.run_numbers(STATS_SDL, LOG, PLAY.splitlines()))
        s = self.got('summary.json')
        self.assertEqual((s['runs'], s['platform'], s['avg_frame_ms']), (2, 'sdl', 21.61))
        self.assertEqual((s['rss_kb'], s['idle_cpu_pct']), (61000, 0.4))
        self.assertNotIn('pattern', s)
        self.assertNotIn('missing', s)
        self.assertTrue(oks(gate.check(s, self.BASE))['runs measured'])
        # The first rerun keeps the bench's own files, and says which it
        # had not written.
        self.assertIn('the old ones kept as *.before-rerun: run1.json summary.json; '
                      'not there before: run2.json (before-rerun.txt)', out)
        self.assertEqual(self.got('summary.json.before-rerun'), json.loads(old))
        self.assertEqual(self.got('run1.json.before-rerun'), {'avg_frame_ms': 21.61})
        self.assertFalse(self.there('run2.json.before-rerun'), 'run2.json was not there')
        with open(os.path.join(self.dir, 'before-rerun.txt'), encoding='utf-8') as f:
            self.assertEqual(f.read().splitlines()[1:],
                             ['kept run1.json', 'kept summary.json', 'none run2.json'])
        # A second rerun keeps nothing: run2.json is the first rerun's now,
        # not the bench's, and the copies stay the bench's own.
        rc, out, _ = quiet(gate.main, ['rerun', self.dir])
        self.assertEqual(rc, 0)
        self.assertIn("the bench's own files were kept by the first rerun", out)
        self.assertFalse(self.there('run2.json.before-rerun'))
        self.assertEqual(self.got('summary.json.before-rerun'), json.loads(old))
        self.assertEqual(self.got('run1.json.before-rerun'), {'avg_frame_ms': 21.61})

    def test_done_exit_7_is_a_finished_report(self):
        # The bench says `done (exit 7)` after every run when the runs make
        # no summary: finished, so rerun reads them, and finds them mixed.
        self.put('run1-stats.txt', STATS_SDL)
        self.put('run1.log', LOG)
        self.put('run2-stats.txt', STATS_SDL)
        self.put('run2.log', LOG_WAYLAND)
        self.finished('runs 2', 7)
        rc, _, err = quiet(gate.main, ['rerun', self.dir])
        self.assertEqual(rc, gate.NOT_COMPARABLE)
        self.assertIn('run1.json sdl, run2.json wayland', err)
        self.assertNotIn('stopped early', err)
        self.assertFalse(self.there('before-rerun.txt'))
        # Logs of one platform (a run log saved again) make a summary.
        self.put('run2.log', LOG)
        self.assertEqual(quiet(gate.main, ['rerun', self.dir])[0], 0)
        self.assertEqual(self.got('summary.json')['platform'], 'sdl')

    def test_a_saved_file_that_does_not_read_is_exit_2(self):
        # Not a limit that failed (1): a file it could not read, or one of
        # the wrong shape.
        self.two_runs()
        self.finished('runs 2')
        for error, said in [(PermissionError(13, 'Permission denied'), 'PermissionError'),
                            (TypeError('not a list'), 'TypeError: not a list')]:
            with mock.patch.object(gate, 'remake', side_effect=error):
                rc, _, err = quiet(gate.main, ['rerun', self.dir])
            self.assertEqual(rc, 2, said)
            self.assertIn('a saved file that does not read', err)
            self.assertIn(said, err)
        self.assertFalse(self.there('summary.json'))

    def test_a_report_the_bench_stopped_is_left_alone(self):
        # An automatic undo at run 3 (exit 4): the bench wrote no summary,
        # and two runs' medians would pass a gate it never reached.
        self.two_runs()
        self.put('run3.log', '[1.0] platform: wayland (from x)\n')
        for status in (1, 3, 4, 6):
            self.finished('runs 3', status)
            rc, _, err = quiet(gate.main, ['rerun', self.dir])
            self.assertEqual(rc, 2, status)
            self.assertIn(f'bench.log ends `done (exit {status})`: the bench stopped early', err)
            self.assertIn('nothing written', err)
        for name in ('run1.json', 'run2.json', 'summary.json', 'summary.json.before-rerun'):
            self.assertFalse(self.there(name), name)

    def test_without_the_done_line_every_planned_run_must_be_there(self):
        # A bench that was killed: bench.log stops short of `done (exit N)`.
        self.two_runs()
        self.put('run.txt', 'name test\nruns 3\n')
        self.put('bench.log', '21:48:02Z report in x\n21:50:30Z run 3 of 3\n')
        rc, _, err = quiet(gate.main, ['rerun', self.dir])
        self.assertEqual(rc, 2)
        self.assertIn('of the 3 runs run.txt planned, run3 saved no logs', err)
        self.put('run.txt', 'name test\nruns 2\n')
        self.assertEqual(quiet(gate.main, ['rerun', self.dir])[0], 0)
        # And with no plan to count against, nothing shows it is whole.
        os.remove(os.path.join(self.dir, 'run.txt'))
        os.remove(os.path.join(self.dir, 'bench.log'))
        rc, _, err = quiet(gate.main, ['rerun', self.dir])
        self.assertEqual(rc, 2)
        self.assertIn('run.txt says no planned count', err)

    def test_a_planned_run_with_no_logs_or_numbers_is_not_measured(self):
        self.two_runs()
        self.finished('runs 3')
        rc, out, _ = quiet(gate.main, ['rerun', self.dir])
        self.assertEqual(rc, 0)
        self.assertIn('; no logs for run3', out)
        s = self.got('summary.json')
        self.assertEqual((s['runs'], s['missing'], len(s['avg_frame_ms_all'])), (3, ['run3'], 2))
        rows = gate.check(s, self.BASE)
        self.assertFalse(oks(rows)['runs measured'])
        self.assertIn('| runs measured | 2 of 3 | all | FAIL |', gate.table(rows))
        # A run whose log has no frame numbers (no key reached the shell)
        # no longer leaves run 1's numbers to stand for the report.
        self.finished('runs 2')
        self.put('run2-stats.txt', 'no key down in the log\n')
        self.assertEqual(quiet(gate.main, ['rerun', self.dir])[0], 0)
        s = self.got('summary.json')
        self.assertFalse(oks(gate.check(s, self.BASE))['runs measured'])

    def test_runs_of_two_platforms_write_no_summary(self):
        self.put('run1-stats.txt', STATS_SDL)
        self.put('run1.log', LOG)
        self.put('run2-stats.txt', STATS_SDL)
        self.put('run2.log', LOG_WAYLAND)
        self.finished('runs 2')
        rc, _, err = quiet(gate.main, ['rerun', self.dir])
        self.assertEqual(rc, gate.NOT_COMPARABLE)
        self.assertIn('run1.json sdl, run2.json wayland', err)
        for name in ('run1.json', 'run2.json', 'summary.json'):
            self.assertFalse(self.there(name), name)

    def test_a_front_report(self):
        self.put('start.log', LOG_WAYLAND)
        self.put('front1.log', FRONT_LOG)
        self.put('front1-home.jsonl', key_output(FRONT_PRESS))
        self.put('front2.log', FRONT_LOG)
        self.put('front2-home.jsonl', key_output(FRONT_PRESS + 0.05))
        self.finished('what coming back in front from netflix, 2 Home presses of 180 ms')
        rc, out, _ = quiet(gate.main, ['rerun', self.dir])
        self.assertEqual(rc, 0, out)
        self.assertEqual(self.got('front1.json')['target5_ms'], 198)
        self.assertEqual(self.got('front2.json')['target5_ms'], 148)
        s = self.got('summary.json')
        self.assertEqual((s['pattern'], s['platform'], s['runs'], s['complete']),
                         ('front', 'wayland', 2, True))
        self.assertEqual((s['fade_skipped'], s['slow_frames'], s['target5_ms']), (2, 1, 173))
        # A press that failed is a trip that did not reach its fade.
        self.put('front2-home.jsonl', key_output(None))
        self.assertEqual(quiet(gate.main, ['rerun', self.dir])[0], 0)
        self.assertFalse(self.got('summary.json')['complete'])
        self.assertEqual(self.got('front2.json')['error'], 'the Home press failed')

    def test_a_front_report_that_yielded_or_lacks_a_trip(self):
        self.put('start.log', LOG_WAYLAND)
        for n in (1, 2):
            self.put(f'front{n}.log', FRONT_LOG)
            self.put(f'front{n}-home.jsonl', key_output(FRONT_PRESS))
        plan = 'what coming back in front from netflix, 3 Home presses of 180 ms'
        # A person pressed on trip 3 (exit 3): not "2 of 2 measured".
        self.put('front3-home.jsonl', '{"yield":{"at":1794287800}}\n')
        self.finished(plan, 3)
        self.assertEqual(quiet(gate.main, ['rerun', self.dir])[0], 2)
        self.assertFalse(self.there('summary.json'))
        # Finished, yet trip 3 saved no log: it counts, and fails.
        self.finished(plan)
        self.assertEqual(quiet(gate.main, ['rerun', self.dir])[0], 0)
        s = self.got('summary.json')
        self.assertEqual((s['runs'], s['missing'], s['complete']), (3, ['front3'], False))
        rows = oks(gate.check(s, dict(s, runs=3, target5_ms=198, missing=[], complete=True)))
        self.assertFalse(rows['Home presses measured'])
        self.assertFalse(rows['every trip reached its fade'])

    def test_an_apps_report(self):
        self.put('start.log', LOG)
        self.put('home-netflix-cold.jsonl', key_output(1010.651))
        self.put('home-netflix-cold.log', '[1010.871] foreground: first frame after 12 ms\n')
        self.put('home-netflix-warm.jsonl', key_output(None))
        self.finished('apps netflix')
        rc, out, _ = quiet(gate.main, ['rerun', self.dir])
        self.assertEqual(rc, 0, out)
        self.assertEqual(self.got('home-netflix-cold.json')['target5_ms'], 220)
        self.assertEqual(self.got('home-netflix-warm.json')['error'], 'the Home press failed')
        s = self.got('summary.json')
        self.assertEqual((s['pattern'], s['platform'], s['runs'], s['target5_ms_all']),
                         ('apps', 'sdl', 2, [220]))
        self.assertFalse(oks(gate.check(s, dict(s, runs=2)))['Home presses measured'])
        # Two apps planned, one's presses not saved: four presses, one measured.
        self.finished('apps netflix youtube.leanback.v4')
        self.assertEqual(quiet(gate.main, ['rerun', self.dir])[0], 0)
        s = self.got('summary.json')
        self.assertEqual((s['runs'], s['missing']), (4, ['home-youtube.leanback.v4-cold',
                                                         'home-youtube.leanback.v4-warm']))

    def test_a_folder_with_no_saved_logs(self):
        self.assertEqual(quiet(gate.main, ['rerun', self.dir])[0], 2)
        self.finished('runs 3')
        rc, _, err = quiet(gate.main, ['rerun', self.dir])
        self.assertEqual(rc, 2)
        self.assertIn('no saved logs', err)
        self.assertEqual(quiet(gate.main, ['rerun', os.path.join(self.dir, 'none')])[0], 2)


class CheckReads(unittest.TestCase):
    """A summary or baseline that does not read is exit 2, not a FAIL."""

    def test_an_empty_missing_or_odd_file_is_exit_2(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        good, empty, listed = (os.path.join(d, n) for n in ('good.json', 'empty.json', 'l.json'))
        with open(good, 'w', encoding='utf-8') as f:
            json.dump({'platform': 'wayland', 'avg_frame_ms': 17.0}, f)
        open(empty, 'w').close()
        with open(listed, 'w', encoding='utf-8') as f:
            f.write('[1]')
        for summary, baseline, said in [(empty, good, 'empty.json: Expecting value'),
                                        (good, os.path.join(d, 'none.json'), 'none.json'),
                                        (good, listed, 'l.json: not a JSON object')]:
            rc, out, err = quiet(gate.main, ['check', summary, baseline])
            self.assertEqual(rc, 2, said)
            self.assertEqual(out, '')
            self.assertIn(said, err)

    def test_a_value_of_the_wrong_kind_is_exit_2(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        run = {'platform': 'wayland', 'runs': 1, 'avg_frame_ms': 17.0,
               'avg_frame_ms_all': [17.0], 'skipped_per_10s': 1.0, 'startup_ms': 440}
        apps = {'pattern': 'apps', 'platform': 'sdl', 'runs': 2, 'target5_ms': 220,
                'target5_ms_all': [218, 222]}
        for summary, baseline in [(dict(run, avg_frame_ms='17.0'), run),
                                  (run, dict(run, skipped_per_10s='1.0')),
                                  (dict(apps, target5_ms_all=5), apps),
                                  (dict(apps, runs=[2]), apps)]:
            paths = []
            for name, data in (('s.json', summary), ('b.json', baseline)):
                paths.append(os.path.join(d, name))
                with open(paths[-1], 'w', encoding='utf-8') as f:
                    json.dump(data, f)
            rc, out, err = quiet(gate.main, ['check'] + paths)
            self.assertEqual(rc, 2, (summary, baseline, out))
            self.assertEqual(out, '')
            self.assertIn('a value of the wrong kind', err)


class Params(unittest.TestCase):
    def test_merges_later_wins(self):
        self.assertEqual(gate.main(['params', '{"look":"plain"}', '{"saver":"hold","look":"x"}']), 0)

    def test_refuses_a_list(self):
        with open(os.devnull, 'w') as null:
            old, sys.stderr = sys.stderr, null
            try:
                self.assertEqual(gate.main(['params', '[1]']), 2)
            finally:
                sys.stderr = old


if __name__ == '__main__':
    unittest.main()
