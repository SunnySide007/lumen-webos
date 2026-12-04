#!/usr/bin/env python3
"""The bench's numbers and its speed gate (docs/device/bench.md).

    gate.py params JSON [JSON ...]          merge launch parameters, later wins
    gate.py run --stats F --log F [--play F] [--rss KB] [--cpu PCT]
                                            one run's numbers, as JSON
    gate.py home PRESS LOG                  target 5: the robot's Home press
                                            (epoch s) to the shell's next
                                            foreground frame, as JSON
    gate.py combine [--pattern P] [--start LOG] RUN.json [RUN.json ...]
                                            the median of the runs, as JSON,
                                            with their one platform; LOG is
                                            the shell's start, for runs that
                                            have no start line of their own
    gate.py check SUMMARY.json BASELINE.json
                                            the gate: a table, exit 0 if
                                            every limit holds, 1 if not
    gate.py rerun DIR                       a report folder's run<N>.json,
                                            front<N>.json or home-*.json and
                                            its summary.json, again, from
                                            the logs it saved; the first
                                            rerun keeps the bench's own as
                                            <name>.before-rerun, listed in
                                            before-rerun.txt

Exit status: 0 done, or every limit held; 1 a limit failed; 2 a usage
error, a summary or baseline that does not read as a JSON object or has
a value of the wrong kind (`check`), or for `rerun` no saved logs, a
saved file that does not read, or a report the bench did not finish; 7
not comparable: runs of more than one platform (`combine`, `rerun`), or a
summary and a baseline of different platforms or patterns, or either one
without a platform (`check`, which says why in one line instead of the
table). tools/bench.sh's run, front and apps pass on 7 from `combine`: no
summary.json, and no gate.

`rerun` works only on a report the bench finished: its bench.log ends
`done (exit 0)`, or `done (exit 7)`, which the bench says after every run
when the runs make no summary (and `rerun` then finds them mixed again,
unless the logs say otherwise now). A report that stopped early (a person
pressed, an automatic undo, no key, a failure) has the runs before the
stop and no summary, and a summary of those alone would pass a gate the
bench never reached. A report whose bench.log has no such last line (the
bench was killed) is taken only if every run, trip or press its run.txt
planned saved its logs. A planned one with no logs counts in the
summary's `runs` and is listed in its `missing`, so the gate's
"measured" row fails.

The first rerun of a folder copies each file it is about to replace to
<name>.before-rerun and writes before-rerun.txt: `kept NAME` for those,
`none NAME` for those the bench had not written. Later reruns keep
nothing, so the copies stay the bench's own, and a file that was not
there at first is never taken for one.

`run` reads tools/frame-stats.sh's text (its bursts and key presses
sections) for the frames, and the run's own log lines (from its launch on)
for the start-up and the platform. It never computes frame times itself,
so the numbers always match what frame-stats.sh prints.

The platform is the shell's own word: the first `start: wayland N` or
`start: sdl N` line, written after any fallback from Wayland to SDL. On
the B9 the same build read 17.00 ms on the Wayland path and 16.70 ms on
SDL (2026-11-10), right at SDL's limit of 16.70 + 0.3 ms, so a gate across
the two paths says nothing about the build.

A summary's `pattern` says which gate it takes: none (or `run`) for the
robot's moves, `front` for coming back in front, `apps` for target 5 after
each app. Each is gated against a baseline of its own pattern and platform.

The limits are the handoff's (2026-11-08), to tune once the noise is known:
average frame at most the baseline + 0.3 ms and at most 17.2 ms; vsyncs
skipped per 10 s at most max(12, 1.5 x the baseline's); start-up at most
600 ms; RSS at most the baseline + 5 MB; every run measured. M4's
(2026-12-04), from the B9's numbers of 2026-11-08 and 2026-11-10,
likewise: the Home press to Lumen's first frame (target 5, the robot's
180 ms hold included), median, at most the baseline + 30 ms and at most
250 ms, with every press measured; coming back in front, the fade's vsyncs
skipped at most the baseline + 2 and at most 4, slow frames at most the
baseline + 1 and at most 2, and every trip reaching its fade.
"""

import glob
import json
import os
import re
import shutil
import statistics
import sys

AVG_OVER_BASE_MS = 0.3
AVG_CEILING_MS = 17.2
SKIP_FLOOR = 12.0
SKIP_FACTOR = 1.5
STARTUP_MS = 600.0
RSS_OVER_BASE_KB = 5 * 1024
# Target 5 with the robot's 180 ms hold, single presses on the B9: 192 to
# 229 ms on both paths (2026-11-08 and 2026-11-10), 12 to 49 ms after the
# release. The medians of three trips in bench.md's fix table: 194 to 230.
T5_OVER_BASE_MS = 30.0
T5_CEILING_MS = 250.0
# Coming back in front, a433623 (2026-11-10): 2 vsyncs skipped in the fade
# and at most one slow frame; before the fix, 7 to 10 a trip (medians 8 and
# 9, 57c4831 and f6d2025) and 3 or 4.
FADE_SKIP_OVER_BASE = 2
FADE_SKIP_CEILING = 4
SLOW_OVER_BASE = 1
SLOW_CEILING = 2

NOT_COMPARABLE = 7
PATTERNS = ('run', 'front', 'apps')

NUMBER = r'([0-9]+(?:\.[0-9]+)?)'
START = re.compile(r'\] start: (sdl|wayland) (.*)')
# bench.log's last line, from tools/bench.sh's cleanup (its `say`).
DONE = re.compile(r'done \(exit ([0-9]+)\)$')
# The bench's statuses after every run, trip or press: 0, and 7 from its
# `summarize` when the runs were of two platforms (remake says so again).
FINISHED = (0, NOT_COMPARABLE)
BEFORE = '.before-rerun'
# The first rerun's record of what it kept (keep_first).
KEPT = 'before-rerun.txt'


class Mixed(ValueError):
    """Runs of more than one platform, which make no summary."""


class Unfinished(LookupError):
    """A report the bench did not finish, which `rerun` leaves alone."""


def section(text, title):
    """The lines of frame-stats.sh's section starting with `title`."""
    out, inside = [], False
    for line in text.splitlines():
        if line.startswith(title):
            inside = True
            out.append(line)
        elif inside and line.startswith('  '):
            out.append(line)
        elif inside:
            break
    return out


def find(lines, pattern):
    for line in lines:
        m = re.search(pattern, line)
        if m:
            return m
    return None


def frames_from_stats(text):
    """The bursts and key presses numbers frame-stats.sh printed."""
    out = {}
    bursts = section(text, 'bursts (')
    head = find(bursts, r'^bursts \(drew \.\.\. idle\): ([0-9]+), ([0-9]+) frames, ' + NUMBER + ' s')
    if head:
        out['bursts'] = int(head.group(1))
        out['frames'] = int(head.group(2))
        out['motion_s'] = float(head.group(3))
    m = find(bursts, r'average frame +' + NUMBER + ' ms')
    if m:
        out['avg_frame_ms'] = float(m.group(1))
    m = find(bursts, r'worst frame +' + NUMBER + ' ms')
    if m:
        out['worst_frame_ms'] = float(m.group(1))
    m = find(bursts, r'missed vsync +([0-9]+) of ([0-9]+) bursts')
    if m:
        out['bursts_with_miss'] = int(m.group(1))
    m = find(bursts, r'per 10 s +' + NUMBER)
    if m:
        out['skipped_per_10s'] = float(m.group(1))
    m = find(bursts, r'vsyncs skipped +([0-9]+) in all')
    if m:
        out['skipped'] = int(m.group(1))
    keys = section(text, 'key presses (')
    m = find(keys, r'shown after +p50 ' + NUMBER + r' +p95 ' + NUMBER + r' +max ' + NUMBER)
    if m:
        out['key_p50_ms'] = float(m.group(1))
        out['key_p95_ms'] = float(m.group(2))
        out['key_max_ms'] = float(m.group(3))
    return out


def startup_from_log(text):
    """The first `start:` line's platform, and its first frame in ms if it
    drew one: a hidden start has none, and a later start's frame is not
    this one's."""
    for line in text.splitlines():
        m = START.search(line)
        if m:
            out = {'platform': m.group(1)}
            shown = re.search(r'first frame ([0-9]+) ms', m.group(2))
            if shown:
                out['startup_ms'] = float(shown.group(1))
            return out
    return {}


def platform_from_log(text):
    """The platform of the log's first `start:` line, or None."""
    return startup_from_log(text).get('platform')


def icons_from_log(text):
    """The first `N tiles, M with icons` line: icon tiles cost more to draw
    than letter tiles, so runs with different counts do not compare."""
    m = re.search(r'\] ([0-9]+) tiles, ([0-9]+) with icons', text)
    return {'tiles': int(m.group(1)), 'icons': int(m.group(2))} if m else {}


def home_press(text, press):
    """Target 5 from the robot's Home press at `press` (epoch seconds, the
    TV's clock): the first `foreground:` or `relaunch:` line after it. Its
    stamp is logged right after the frame's swap, so the stamp minus the
    press is the press to the swap; the line's own ms is the shell's half."""
    for line in text.splitlines():
        m = re.match(r'\[([0-9]+\.[0-9]+)\] (foreground|relaunch): (.*)', line)
        if not m or float(m.group(1)) < press:
            continue
        out = {'event': m.group(2), 'line': m.group(3)}
        shown = re.match(r'first frame after ([0-9]+) ms', m.group(3))
        if shown:
            out['target5_ms'] = round((float(m.group(1)) - press) * 1000)
            out['shell_ms'] = int(shown.group(1))
        return out
    return {'line': None}


def keys_in_log(text):
    downs = [line for line in text.splitlines() if '] key down scancode ' in line]
    return {'key_downs': len(downs)}


def run_numbers(stats_text, log_text, play_lines=(), rss_kb=None, cpu_pct=None):
    out = {}
    out.update(frames_from_stats(stats_text))
    out.update(startup_from_log(log_text))
    out.update(icons_from_log(log_text))
    out.update(keys_in_log(log_text))
    for line in play_lines:
        line = line.strip()
        if not line.startswith('{'):
            continue
        try:
            said = json.loads(line)
        except ValueError:
            continue
        if 'done' in said:
            out['robot_presses'] = said['done']
            out['robot_late_ms'] = said.get('late_ms')
            out['robot_echoes'] = said.get('echoes')
        if 'yield' in said:
            out['yielded'] = said['yield']
    if rss_kb is not None:
        out['rss_kb'] = rss_kb
    if cpu_pct is not None:
        out['idle_cpu_pct'] = cpu_pct
    return out


def is_number(v):
    return isinstance(v, (int, float)) and not isinstance(v, bool)


def combine(runs, pattern=None, platform=None, names=None):
    """The median of each number over the runs that have it, with the runs'
    one platform. `platform` is the shell's start line's, for runs that
    have none of their own (the trips of `front` and `apps`). Runs that say
    different platforms, or another than `platform`, or a run that says
    none beside runs that say one, raise Mixed."""
    names = names or [f'run {i}' for i in range(1, len(runs) + 1)]
    said = [r.get('platform') or platform for r in runs]
    known = set(said) | ({platform} if platform else set())
    if len(known) > 1:
        parts = [f'{n} {r.get("platform") or "none"}' for n, r in zip(names, runs)]
        if platform:
            parts.append(f"the shell's start line {platform}")
        raise Mixed('runs of more than one platform (' + ', '.join(parts) +
                    '): a gate across platforms means nothing')
    keys = sorted({k for r in runs for k, v in r.items() if is_number(v)})
    out = {'runs': len(runs)}
    for k in keys:
        values = [r[k] for r in runs if is_number(r.get(k))]
        if values:
            out[k] = statistics.median(values)
            out[k + '_all'] = values
    one = next(iter(known), None)
    if one:
        out['platform'] = one
    if pattern:
        out['pattern'] = pattern
    if any('yielded' in r for r in runs):
        out['yielded'] = True
    return out


# What `check` reads of a summary or baseline, by kind; null is a number
# not measured.
NUMBERS = ('runs', 'avg_frame_ms', 'skipped_per_10s', 'startup_ms', 'rss_kb', 'idle_cpu_pct',
           'target5_ms', 'fade_skipped', 'slow_frames')
NUMBER_LISTS = ('avg_frame_ms_all', 'target5_ms_all')
STRINGS = ('pattern', 'platform')


def wrong_kind(data):
    """The first value `check` reads that is of the wrong kind (a string
    for a number, a number for a list), or None: such a summary or baseline
    is not one, rather than a limit that failed."""
    for k in NUMBERS:
        if data.get(k) is not None and not is_number(data[k]):
            return f'"{k}" is {json.dumps(data[k])}, not a number'
    for k in NUMBER_LISTS:
        if k in data and not (isinstance(data[k], list) and all(map(is_number, data[k]))):
            return f'"{k}" is {json.dumps(data[k])}, not a list of numbers'
    for k in STRINGS:
        if k in data and not isinstance(data[k], str):
            return f'"{k}" is {json.dumps(data[k])}, not a string'
    if data.get('complete') is not None and not isinstance(data['complete'], bool):
        return f'"complete" is {json.dumps(data["complete"])}, not true or false'
    return None


def refusal(summary, baseline):
    """Why the summary and the baseline do not compare, or None: both must
    be of one pattern and one platform, and say which platform."""
    pattern, base_pattern = summary.get('pattern', 'run'), baseline.get('pattern', 'run')
    for p in (pattern, base_pattern):
        if p not in PATTERNS:
            return f'{p!r} is not a pattern the gate knows ({", ".join(PATTERNS)})'
    if pattern != base_pattern:
        return f'the summary is of the {pattern} pattern and the baseline of the {base_pattern} one'
    platform, base_platform = summary.get('platform'), baseline.get('platform')
    if not platform and not base_platform:
        return 'neither the summary nor the baseline says its platform'
    if not platform:
        return ('the summary says no platform: `gate.py rerun` on its report folder '
                'reads it from the shell\'s start line')
    if not base_platform:
        return ('the baseline says no platform: `gate.py rerun` on its report folder '
                'reads it from the shell\'s start line; then copy its summary.json again')
    for which, p in (('summary', platform), ('baseline', base_platform)):
        if ',' in str(p):
            return f'the {which} mixes platforms ({p})'
    if platform != base_platform:
        return (f'the summary is on {platform} and the baseline on {base_platform}: '
                'a gate across platforms means nothing')
    return None


def row(name, value, limit, ok):
    """One row; a value or limit either side lacks fails it."""
    return (name, value, limit, bool(ok) if value is not None and limit is not None else False)


def at_most(name, value, limit):
    return row(name, value, limit, value is not None and limit is not None and value <= limit)


def over_base(base, over, ceiling):
    """The baseline's number + `over`, never above `ceiling`; None without
    a baseline number."""
    return None if base is None else min(base + over, ceiling)


def run_rows(summary, baseline):
    """The robot's moves: frames, every run measured, start-up and,
    settled, memory. A run with no frame numbers (frame-stats.sh failed,
    or no key reached the shell) leaves the medians to the others, so it
    fails the "runs measured" row."""
    rows = [at_most('average frame (ms)', summary.get('avg_frame_ms'),
                    over_base(baseline.get('avg_frame_ms'), AVG_OVER_BASE_MS, AVG_CEILING_MS)),
            measured_row('runs measured', summary, 'avg_frame_ms')]
    base_skip = baseline.get('skipped_per_10s')
    rows.append(at_most('vsyncs skipped per 10 s', summary.get('skipped_per_10s'),
                        None if base_skip is None else max(SKIP_FLOOR, SKIP_FACTOR * base_skip)))
    rows.append(at_most('start-up (ms)', summary.get('startup_ms'), STARTUP_MS))
    # Only a settled run (--settle) reads the shell's memory; its CPU line
    # marks it, so a settled run whose RSS read failed still fails here.
    if 'rss_kb' in summary or 'idle_cpu_pct' in summary:
        base_rss = baseline.get('rss_kb')
        rows.append(at_most('RSS after 5 min (kB)', summary.get('rss_kb'),
                            None if base_rss is None else base_rss + RSS_OVER_BASE_KB))
    return rows


def measured_row(name, summary, key):
    """Every run measured: as many `key` numbers as the summary's runs, a
    planned run with no logs (`rerun`'s `missing`) among them."""
    runs = summary.get('runs')
    measured = len(summary.get(key + '_all', []))
    return (name, f'{measured} of {runs}' if runs else None, 'all',
            bool(runs) and measured == runs)


def target5_rows(summary, baseline):
    """Target 5: the median press, and every press measured."""
    return [
        at_most('Home press to Lumen, median (ms)', summary.get('target5_ms'),
                over_base(baseline.get('target5_ms'), T5_OVER_BASE_MS, T5_CEILING_MS)),
        measured_row('Home presses measured', summary, 'target5_ms'),
    ]


def front_rows(summary, baseline):
    """Coming back in front: target 5, the fade's skips, the slow frames,
    and a fade in every trip."""
    rows = target5_rows(summary, baseline)
    rows.append(at_most('vsyncs skipped in the fade, median', summary.get('fade_skipped'),
                        over_base(baseline.get('fade_skipped'), FADE_SKIP_OVER_BASE,
                                  FADE_SKIP_CEILING)))
    rows.append(at_most('slow frames back in front, median', summary.get('slow_frames'),
                        over_base(baseline.get('slow_frames'), SLOW_OVER_BASE, SLOW_CEILING)))
    complete = summary.get('complete')
    rows.append(('every trip reached its fade',
                 None if complete is None else ('yes' if complete else 'no'), 'yes',
                 complete is True))
    return rows


def check(summary, baseline):
    """The gate's rows for the summary's pattern: (name, value, limit,
    passed); a number either side lacks is a row that fails, so nothing
    passes unmeasured. Whether the two compare at all is refusal()'s."""
    pattern = summary.get('pattern', 'run')
    rows = {'front': front_rows, 'apps': target5_rows}.get(pattern, run_rows)(summary, baseline)
    if summary.get('yielded'):
        rows.append(('yielded to a person', 'yes', 'no', False))
    return rows


def table(rows):
    lines = ['| Limit | Value | Allowed | |', '|---|---|---|---|']
    for name, value, limit, ok in rows:
        def show(v):
            if v is None:
                return 'not measured'
            return f'{v:.2f}' if isinstance(v, float) else str(v)
        lines.append(f'| {name} | {show(value)} | {show(limit)} | {"pass" if ok else "FAIL"} |')
    return '\n'.join(lines)


def read(path):
    with open(path, encoding='utf-8', errors='replace') as f:
        return f.read()


def write_json(path, data):
    with open(path, 'w', encoding='utf-8', newline='\n') as f:
        f.write(json.dumps(data, indent=2, sort_keys=True) + '\n')


def first_values(text):
    """`key=value` lines, as tools/bench.sh's `value` reads them: the first
    line of each key."""
    out = {}
    for line in text.splitlines():
        key, sep, value = line.partition('=')
        if sep and key not in out:
            out[key] = value.strip()
    return out


def press_from(path):
    """The robot's press stamp (`"first"`) in `lumen-ctl key`'s output, as
    tools/bench.sh reads it; None when the press failed."""
    for line in read(path).splitlines():
        line = line.strip()
        if not line.startswith('{'):
            continue
        try:
            said = json.loads(line)
        except ValueError:
            continue
        if isinstance(said, dict) and is_number(said.get('first')):
            return float(said['first'])
    return None


NOUNS = {'run': 'runs', 'front': 'trips', 'apps': 'presses'}


def plan(text):
    """What run.txt says the bench set out to measure: (pattern, the
    names of its runs, trips or presses), or (None, None)."""
    m = re.search(r'^runs ([0-9]+)$', text, re.M)
    if m:
        return 'run', [f'run{n}' for n in range(1, int(m.group(1)) + 1)]
    m = re.search(r'^what coming back in front from \S+, ([0-9]+) Home presses', text, re.M)
    if m:
        return 'front', [f'front{n}' for n in range(1, int(m.group(1)) + 1)]
    m = re.search(r'^apps (.+)$', text, re.M)
    if m:
        return 'apps', [f'home-{app}-{mode}' for app in m.group(1).split()
                        for mode in ('cold', 'warm')]
    return None, None


def saved(d, pattern):
    """The runs, trips or presses of `pattern` whose logs the folder saved,
    by name: run<N> (run<N>-stats.txt and run<N>.log), front<N>
    (front<N>.log and front<N>-home.jsonl) or home-APP-MODE (its .jsonl)."""
    def there(*names):
        return all(os.path.isfile(os.path.join(d, n)) for n in names)
    if pattern == 'run':
        return [f'run{n}' for n in range(1, 10) if there(f'run{n}-stats.txt', f'run{n}.log')]
    if pattern == 'front':
        return [f'front{n}' for n in range(1, 10) if there(f'front{n}.log', f'front{n}-home.jsonl')]
    return sorted(os.path.basename(p)[:-len('.jsonl')]
                  for p in glob.glob(os.path.join(glob.escape(d), 'home-*.jsonl')))


def bench_exit(d):
    """The status in bench.log's last line, `done (exit N)`, or None when
    the log or that line is not there."""
    path = os.path.join(d, 'bench.log')
    if not os.path.isfile(path):
        return None
    lines = [line.strip() for line in read(path).splitlines() if line.strip()]
    m = DONE.search(lines[-1]) if lines else None
    return int(m.group(1)) if m else None


def remake(d):
    """A report folder's numbers again, from the logs it saved:
    run<N>.json from run<N>-stats.txt and run<N>.log (and
    run<N>-play.jsonl, run<N>-proc.txt); front<N>.json from front<N>.log,
    front<N>-home.jsonl and start.log; home-*.json from home-*.jsonl,
    home-*.log and start.log. Returns (pattern, {file name: numbers},
    summary) and writes nothing. Raises Unfinished for a report the bench
    did not finish, LookupError for no saved logs, Mixed for runs of more
    than one platform."""
    def at(name):
        return os.path.join(d, name)

    pattern, planned = plan(read(at('run.txt'))) if os.path.isfile(at('run.txt')) else (None, None)
    if pattern is None:
        pattern = next((p for p in PATTERNS if saved(d, p)), None)
    found = saved(d, pattern) if pattern else []
    if not found:
        raise LookupError(f'no saved logs in {d}: run<N>-stats.txt with run<N>.log, '
                          'front<N>.log with front<N>-home.jsonl, or home-*.jsonl')
    missing = [n for n in planned or [] if n not in found]
    status = bench_exit(d)
    if status is None:
        if planned is None:
            raise Unfinished('bench.log does not end `done (exit 0)` and run.txt says no '
                             'planned count, so nothing shows the report is whole')
        if missing:
            raise Unfinished(f'bench.log does not end `done (exit 0)`, and of the '
                             f'{len(planned)} {NOUNS[pattern]} run.txt planned, '
                             f'{", ".join(missing)} saved no logs: the bench stopped early')
    elif status not in FINISHED:
        raise Unfinished(f'bench.log ends `done (exit {status})`: the bench stopped early, '
                         f'and a summary of the {NOUNS[pattern]} before the stop would pass '
                         'a gate the bench never reached')

    start = platform_from_log(read(at('start.log'))) if os.path.isfile(at('start.log')) else None
    files = {}
    if pattern == 'run':
        for n in found:
            play = read(at(f'{n}-play.jsonl')).splitlines() \
                if os.path.isfile(at(f'{n}-play.jsonl')) else []
            proc = first_values(read(at(f'{n}-proc.txt'))) \
                if os.path.isfile(at(f'{n}-proc.txt')) else {}
            rss = proc.get('rss_kb', '')
            cpu = proc.get('cpu_pct', '')
            files[f'{n}.json'] = run_numbers(
                read(at(f'{n}-stats.txt')), read(at(f'{n}.log')), play,
                int(rss) if rss.isdigit() else None,
                float(cpu) if re.fullmatch(NUMBER, cpu) else None)
        summary = combine(list(files.values()), names=list(files))
    elif pattern == 'front':
        # front.py's cut, the one `tools/bench.sh front` ran; -I leaves
        # this folder out of the path.
        here = os.path.dirname(os.path.abspath(__file__))
        if here not in sys.path:
            sys.path.insert(0, here)
        import front
        for n in found:
            press = press_from(at(f'{n}-home.jsonl'))
            files[f'{n}.json'] = front.cut(read(at(f'{n}.log')), press) if press is not None \
                else {'complete': False, 'error': 'the Home press failed'}
        summary = combine(list(files.values()), pattern='front', platform=start,
                          names=list(files))
        # As front.py's combine, and a planned trip with no logs is one
        # that did not reach its fade.
        summary['complete'] = all(c.get('complete') for c in files.values()) and not missing
    else:
        for n in found:
            press = press_from(at(f'{n}.jsonl'))
            if press is None:
                one = {'line': None, 'error': 'the Home press failed'}
            elif os.path.isfile(at(f'{n}.log')):
                one = home_press(read(at(f'{n}.log')), press)
            else:
                one = {'line': None, 'error': 'no log saved after the press'}
            files[f'{n}.json'] = one
        summary = combine(list(files.values()), pattern='apps', platform=start,
                          names=list(files))
    if missing:
        summary['runs'] = len(found) + len(missing)
        summary['missing'] = missing
    return pattern, files, summary


def keep_first(d, names):
    """At a folder's first rerun, each of `names` the bench wrote is kept
    as <name>.before-rerun, and KEPT says which were kept and which the
    bench had not written. Returns (kept, absent), or None at a later
    rerun, which keeps nothing: the copies are the bench's own, and a file
    that was not there then is a rerun's now."""
    record = os.path.join(d, KEPT)
    if os.path.exists(record):
        return None
    kept, absent = [], []
    for name in names:
        path = os.path.join(d, name)
        if os.path.isfile(path):
            shutil.copyfile(path, path + BEFORE)
            kept.append(name)
        else:
            absent.append(name)
    with open(record, 'w', encoding='utf-8', newline='\n') as f:
        f.write("# gate.py rerun, the first: the bench's own files, kept as "
                f'<name>{BEFORE}, and those it had not written\n')
        f.writelines([f'kept {n}\n' for n in kept] + [f'none {n}\n' for n in absent])
    return kept, absent


def rerun(d):
    """remake(d), then its files and summary.json written where
    tools/bench.sh writes them, the bench's own kept first (keep_first).
    Nothing is written when remake raises. Returns (pattern, file names,
    summary, keep_first's answer)."""
    pattern, files, summary = remake(d)
    kept = keep_first(d, list(files) + ['summary.json'])
    for name, data in files.items():
        write_json(os.path.join(d, name), data)
    write_json(os.path.join(d, 'summary.json'), summary)
    return pattern, list(files), summary, kept


def said_kept(kept):
    """rerun's words on what it kept."""
    if kept is None:
        return f"the bench's own files were kept by the first rerun ({KEPT})"
    parts = []
    if kept[0]:
        parts.append(f'the old ones kept as *{BEFORE}: {" ".join(kept[0])}')
    if kept[1]:
        parts.append(f'not there before: {" ".join(kept[1])}')
    return '; '.join(parts) + f' ({KEPT})'


def flags(args, known):
    """Leading `--flag value` pairs among `known`, and the arguments after
    them; (None, args) for an unknown flag or one with no value."""
    opts, i = {}, 0
    while i < len(args) and args[i].startswith('--'):
        if args[i] not in known or i + 1 >= len(args):
            return None, args
        opts[args[i]] = args[i + 1]
        i += 2
    return opts, args[i:]


def main(argv):
    if not argv:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    cmd, rest = argv[0], argv[1:]
    if cmd == 'params':
        merged = {}
        for text in rest:
            said = json.loads(text) if text.strip() else {}
            if not isinstance(said, dict):
                print('gate.py: launch parameters must be JSON objects', file=sys.stderr)
                return 2
            merged.update(said)
        print(json.dumps(merged, separators=(',', ':')))
        return 0
    if cmd == 'run':
        opts = {'--stats': None, '--log': None, '--play': None, '--rss': None, '--cpu': None}
        it = iter(rest)
        for flag in it:
            if flag not in opts:
                print(f'gate.py: unknown flag {flag}', file=sys.stderr)
                return 2
            opts[flag] = next(it, None)
        if not opts['--stats'] or not opts['--log']:
            print('gate.py run needs --stats and --log', file=sys.stderr)
            return 2
        play = read(opts['--play']).splitlines() if opts['--play'] else []
        rss = int(opts['--rss']) if opts['--rss'] else None
        cpu = float(opts['--cpu']) if opts['--cpu'] else None
        print(json.dumps(run_numbers(read(opts['--stats']), read(opts['--log']), play, rss, cpu),
                         indent=2, sort_keys=True))
        return 0
    if cmd == 'home' and len(rest) == 2:
        print(json.dumps(home_press(read(rest[1]), float(rest[0])), sort_keys=True))
        return 0
    if cmd == 'combine':
        opts, paths = flags(rest, ('--pattern', '--start'))
        if opts is None or not paths or opts.get('--pattern', 'run') not in PATTERNS:
            print(__doc__.strip(), file=sys.stderr)
            return 2
        platform = platform_from_log(read(opts['--start'])) if '--start' in opts else None
        try:
            out = combine([json.loads(read(p)) for p in paths], pattern=opts.get('--pattern'),
                          platform=platform, names=[os.path.basename(p) for p in paths])
        except Mixed as e:
            print(f'gate.py combine: {e}', file=sys.stderr)
            return NOT_COMPARABLE
        print(json.dumps(out, indent=2, sort_keys=True))
        return 0
    if cmd == 'check' and len(rest) == 2:
        said = []
        for path in rest:
            try:
                said.append(json.loads(read(path)))
            except (OSError, ValueError) as e:
                print(f'gate.py check: {path}: {e}', file=sys.stderr)
                return 2
            if not isinstance(said[-1], dict):
                print(f'gate.py check: {path}: not a JSON object', file=sys.stderr)
                return 2
            odd = wrong_kind(said[-1])
            if odd:
                print(f'gate.py check: {path}: a value of the wrong kind: {odd}', file=sys.stderr)
                return 2
        summary, baseline = said
        try:
            why = refusal(summary, baseline)
            rows = [] if why else check(summary, baseline)
            text = table(rows)
        except (TypeError, AttributeError, KeyError) as e:
            # A string where a number belongs, a number for a list: not a
            # limit that failed.
            print(f'gate.py check: a value of the wrong kind in {rest[0]} or {rest[1]}: '
                  f'{type(e).__name__}: {e}', file=sys.stderr)
            return 2
        if why:
            print(f'not comparable: {why}')
            return NOT_COMPARABLE
        print(text)
        return 0 if all(ok for *_, ok in rows) else 1
    if cmd == 'rerun' and len(rest) == 1:
        if not os.path.isdir(rest[0]):
            print(f'gate.py rerun: no such folder: {rest[0]}', file=sys.stderr)
            return 2
        try:
            pattern, names, summary, kept = rerun(rest[0])
        except Mixed as e:
            print(f'gate.py rerun: {e}; nothing written', file=sys.stderr)
            return NOT_COMPARABLE
        except LookupError as e:
            print(f'gate.py rerun: {e}; nothing written', file=sys.stderr)
            return 2
        except (OSError, ValueError, TypeError, AttributeError, KeyError) as e:
            print(f'gate.py rerun: a saved file that does not read: {type(e).__name__}: {e}',
                  file=sys.stderr)
            return 2
        missing = summary.get('missing', [])
        print(f'rerun: {len(names)} of the {pattern} pattern, platform '
              f'{summary.get("platform") or "none"}: {" ".join(names)} and summary.json written'
              f'{"; no logs for " + " ".join(missing) if missing else ""}; {said_kept(kept)}')
        return 0
    print(__doc__.strip(), file=sys.stderr)
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
