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
                                            the logs it saved

Exit status: 0 done, or every limit held; 1 a limit failed; 2 a usage
error, or no saved logs for `rerun`; 7 not comparable: runs of more than
one platform (`combine`, `rerun`), or a summary and a baseline of
different platforms or patterns, or either one without a platform
(`check`, which says why in one line instead of the table). 7 is none of
tools/bench.sh's own exit statuses.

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
600 ms; RSS at most the baseline + 5 MB. M4's (2026-12-04), from the B9's
numbers of 2026-11-08 and 2026-11-10, likewise: the Home press to Lumen's
first frame (target 5, the robot's 180 ms hold included), median, at most
the baseline + 30 ms and at most 250 ms, with every press measured; coming
back in front, the fade's vsyncs skipped at most the baseline + 2 and at
most 4, slow frames at most the baseline + 1 and at most 2, and every trip
reaching its fade.
"""

import glob
import json
import os
import re
import statistics
import sys

AVG_OVER_BASE_MS = 0.3
AVG_CEILING_MS = 17.2
SKIP_FLOOR = 12.0
SKIP_FACTOR = 1.5
STARTUP_MS = 600.0
RSS_OVER_BASE_KB = 5 * 1024
# Target 5 with the robot's 180 ms hold read 192 to 230 ms on the B9, on
# both paths (2026-11-08 and 2026-11-10): 12 to 50 ms after the release.
T5_OVER_BASE_MS = 30.0
T5_CEILING_MS = 250.0
# Coming back in front, a433623 (2026-11-10): 2 vsyncs skipped in the fade
# and at most one slow frame; before the fix, 8 to 10 and 3 or 4.
FADE_SKIP_OVER_BASE = 2
FADE_SKIP_CEILING = 4
SLOW_OVER_BASE = 1
SLOW_CEILING = 2

NOT_COMPARABLE = 7
PATTERNS = ('run', 'front', 'apps')

NUMBER = r'([0-9]+(?:\.[0-9]+)?)'
START = re.compile(r'\] start: (sdl|wayland) (.*)')


class Mixed(ValueError):
    """Runs of more than one platform, which make no summary."""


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
    """The robot's moves: frames, start-up and, settled, memory."""
    rows = [at_most('average frame (ms)', summary.get('avg_frame_ms'),
                    over_base(baseline.get('avg_frame_ms'), AVG_OVER_BASE_MS, AVG_CEILING_MS))]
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


def target5_rows(summary, baseline):
    """Target 5: the median press, and every press measured (as many
    numbers as presses)."""
    runs = summary.get('runs')
    measured = len(summary.get('target5_ms_all', []))
    return [
        at_most('Home press to Lumen, median (ms)', summary.get('target5_ms'),
                over_base(baseline.get('target5_ms'), T5_OVER_BASE_MS, T5_CEILING_MS)),
        ('Home presses measured', f'{measured} of {runs}' if runs else None, 'all',
         bool(runs) and measured == runs),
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


def rerun(d):
    """A report folder's numbers again, from the logs it saved, written
    where tools/bench.sh writes them: run<N>.json from run<N>-stats.txt and
    run<N>.log (and run<N>-play.jsonl, run<N>-proc.txt); front<N>.json from
    front<N>.log, front<N>-home.jsonl and start.log; home-*.json from
    home-*.jsonl, home-*.log and start.log. Returns (pattern, files,
    summary); writes no summary.json, which is the caller's. Raises Mixed
    for runs of more than one platform, LookupError for no saved logs."""
    def at(name):
        return os.path.join(d, name)

    def numbered(pattern, beside):
        return [n for n in range(1, 10)
                if os.path.isfile(at(pattern.format(n))) and os.path.isfile(at(beside.format(n)))]

    start = platform_from_log(read(at('start.log'))) if os.path.isfile(at('start.log')) else None
    runs = numbered('run{}-stats.txt', 'run{}.log')
    if runs:
        numbers, names = [], []
        for n in runs:
            play = read(at(f'run{n}-play.jsonl')).splitlines() \
                if os.path.isfile(at(f'run{n}-play.jsonl')) else []
            proc = first_values(read(at(f'run{n}-proc.txt'))) \
                if os.path.isfile(at(f'run{n}-proc.txt')) else {}
            rss = proc.get('rss_kb', '')
            cpu = proc.get('cpu_pct', '')
            one = run_numbers(read(at(f'run{n}-stats.txt')), read(at(f'run{n}.log')), play,
                              int(rss) if rss.isdigit() else None,
                              float(cpu) if re.fullmatch(NUMBER, cpu) else None)
            write_json(at(f'run{n}.json'), one)
            numbers.append(one)
            names.append(f'run{n}.json')
        return 'run', names, combine(numbers, names=names)
    trips = numbered('front{}.log', 'front{}-home.jsonl')
    if trips:
        # front.py's cut, the one `tools/bench.sh front` ran; -I leaves
        # this folder out of the path.
        here = os.path.dirname(os.path.abspath(__file__))
        if here not in sys.path:
            sys.path.insert(0, here)
        import front
        cuts, names = [], []
        for n in trips:
            press = press_from(at(f'front{n}-home.jsonl'))
            one = front.cut(read(at(f'front{n}.log')), press) if press is not None \
                else {'complete': False, 'error': 'the Home press failed'}
            write_json(at(f'front{n}.json'), one)
            cuts.append(one)
            names.append(f'front{n}.json')
        summary = combine(cuts, pattern='front', platform=start, names=names)
        # As front.py's combine.
        summary['complete'] = all(c.get('complete') for c in cuts)
        return 'front', names, summary
    presses = sorted(glob.glob(os.path.join(glob.escape(d), 'home-*.jsonl')))
    if presses:
        homes, names = [], []
        for path in presses:
            stem = path[:-len('.jsonl')]
            press = press_from(path)
            if press is None:
                one = {'line': None, 'error': 'the Home press failed'}
            elif os.path.isfile(stem + '.log'):
                one = home_press(read(stem + '.log'), press)
            else:
                one = {'line': None, 'error': 'no log saved after the press'}
            write_json(stem + '.json', one)
            homes.append(one)
            names.append(os.path.basename(stem) + '.json')
        return 'apps', names, combine(homes, pattern='apps', platform=start, names=names)
    raise LookupError(f'no saved logs in {d}: run<N>-stats.txt with run<N>.log, '
                      'front<N>.log with front<N>-home.jsonl, or home-*.jsonl')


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
        summary, baseline = json.loads(read(rest[0])), json.loads(read(rest[1]))
        why = refusal(summary, baseline)
        if why:
            print(f'not comparable: {why}')
            return NOT_COMPARABLE
        rows = check(summary, baseline)
        print(table(rows))
        return 0 if all(ok for *_, ok in rows) else 1
    if cmd == 'rerun' and len(rest) == 1:
        if not os.path.isdir(rest[0]):
            print(f'gate.py rerun: no such folder: {rest[0]}', file=sys.stderr)
            return 2
        try:
            pattern, names, summary = rerun(rest[0])
        except LookupError as e:
            print(f'gate.py rerun: {e}', file=sys.stderr)
            return 2
        except Mixed as e:
            print(f'gate.py rerun: {e}; no summary.json written', file=sys.stderr)
            return NOT_COMPARABLE
        write_json(os.path.join(rest[0], 'summary.json'), summary)
        print(f'rerun: {len(names)} of the {pattern} pattern, platform '
              f'{summary.get("platform") or "none"}: {" ".join(names)} and summary.json written')
        return 0
    print(__doc__.strip(), file=sys.stderr)
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
