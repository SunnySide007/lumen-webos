#!/usr/bin/env bats
# tools/bench.sh's lab window rules and its refusals, against a fake
# tools/tv.sh that answers the window step with canned values, and the
# window step itself (tools/bench/tv/window.sh) run here against a fake log.
# Nothing reaches a TV.

setup() {
    BENCH="$BATS_TEST_DIRNAME/../bench.sh"
    TMP=$(mktemp -d)
    export LUMEN_TV_SH="$TMP/tv.sh"
    export FAKE_WINDOW="$TMP/window.txt"
    export LUMEN_BENCH_LOCK="$TMP/tv.lock"
    export LUMEN_BENCH_PERSON="$TMP/person-at"
    cat >"$LUMEN_TV_SH" <<'EOF'
#!/bin/sh
case $1 in
    script) cat "$FAKE_WINDOW" ;;
    *) exit 1 ;;
esac
EOF
    chmod +x "$LUMEN_TV_SH"
}

teardown() {
    rm -rf "$TMP"
}

answer() {
    # now hour fg power last under [dow, 1 = Monday]
    printf 'now=%s\nhour=%s\nfg=%s\npower=%s\npid=1\nlast=%s\nunder=%s\ndow=%s\n' "$@" >"$FAKE_WINDOW"
}

APP=io.github.sunnyside007.lumen.shell
SAVER=com.webos.app.screensaver

@test "Lumen in front and 20 minutes idle in the day is a window" {
    answer 10000 14 "$APP" Active 8800 "$APP"
    run sh "$BENCH" window
    [ "$status" -eq 0 ]
    [ "$output" = "open" ]
}

@test "less than 20 minutes idle is not" {
    answer 10000 14 "$APP" Active 8801 "$APP"
    run sh "$BENCH" window
    [ "$status" -eq 1 ]
    [ "$output" = "closed: idle 1199 s of 1200" ]
}

@test "the screen stays dark from midnight to six" {
    for h in 00 03 05; do
        answer 10000 "$h" "$APP" Active 1 "$APP"
        run sh "$BENCH" window
        [ "$status" -eq 1 ]
        [[ "$output" == "closed: night ($h h TV time)"* ]]
    done
    answer 10000 06 "$APP" Active 1 "$APP"
    run sh "$BENCH" window
    [ "$status" -eq 0 ]
}

@test "another app in front is not a window" {
    answer 10000 14 netflix Active 1 netflix
    run sh "$BENCH" window
    [ "$status" -eq 1 ]
    [ "$output" = "closed: netflix is in front" ]
}

@test "LG's screensaver counts only over Lumen" {
    answer 10000 14 "$SAVER" "Screen Saver" 1 "$APP"
    run sh "$BENCH" window
    [ "$status" -eq 0 ]
    answer 10000 14 "$SAVER" "Screen Saver" 1 com.webos.app.hdmi3
    run sh "$BENCH" window
    [ "$status" -eq 1 ]
    [[ "$output" == *"over com.webos.app.hdmi3, not Lumen" ]]
}

@test "in the owner's weekday slot an HDMI input in front is a window" {
    HDMI=com.webos.app.hdmi3
    # Monday to Friday, 10:00 to 15:00, 20 minutes idle.
    for d in 1 5; do
        for h in 10 14; do
            answer 10000 "$h" "$HDMI" Active 8800 "$HDMI" "$d"
            run sh "$BENCH" window
            [ "$status" -eq 0 ]
        done
    done
    # LG's screensaver over the input counts too.
    answer 10000 12 "$SAVER" "Screen Saver" 8800 "$HDMI" 3
    run sh "$BENCH" window
    [ "$status" -eq 0 ]
    # Still 20 minutes idle.
    answer 10000 12 "$HDMI" Active 9500 "$HDMI" 3
    run sh "$BENCH" window
    [ "$output" = "closed: idle 500 s of 1200" ]
}

@test "outside the slot, or with an app in front, the slot opens nothing" {
    HDMI=com.webos.app.hdmi3
    # Before 10:00, from 15:00, and at the weekend.
    for h in 09 15; do
        answer 10000 "$h" "$HDMI" Active 8800 "$HDMI" 3
        run sh "$BENCH" window
        [ "$output" = "closed: $HDMI is in front" ]
    done
    for d in 6 7; do
        answer 10000 12 "$HDMI" Active 8800 "$HDMI" "$d"
        run sh "$BENCH" window
        [ "$output" = "closed: $HDMI is in front" ]
    done
    # An app is somebody watching: never, slot or not.
    answer 10000 12 netflix Active 8800 netflix 3
    run sh "$BENCH" window
    [ "$output" = "closed: netflix is in front" ]
    answer 10000 12 "$SAVER" "Screen Saver" 8800 netflix 3
    run sh "$BENCH" window
    [[ "$output" == *"over netflix, not Lumen" ]]
    # The night window knows no slot.
    answer 10000 03 "$HDMI" Active 8800 "$HDMI" 3
    run sh "$BENCH" window --night
    [ "$output" = "closed: $HDMI is in front" ]
    # A TV whose answer has no weekday keeps the old rule.
    answer 10000 12 "$HDMI" Active 8800 "$HDMI"
    run sh "$BENCH" window
    [ "$output" = "closed: $HDMI is in front" ]
}

@test "a screen that is off, or no record of input, is not a window" {
    answer 10000 14 "$APP" "Screen Off" 1 "$APP"
    run sh "$BENCH" window
    [ "$output" = "closed: power state Screen Off" ]
    answer 10000 14 "$APP" Active "" "$APP"
    run sh "$BENCH" window
    [ "$output" = "closed: no record of the last input" ]
}

@test "a TV that does not answer is not a window" {
    : >"$FAKE_WINDOW"
    run sh "$BENCH" window
    [ "$status" -eq 1 ]
    [ "$output" = "closed: the TV does not answer" ]
}

@test "the night window is for dark work only, with nothing else in front" {
    answer 10000 03 "$APP" "Screen Off" 8800 "$APP"
    run sh "$BENCH" window --night
    [ "$status" -eq 0 ]
    answer 10000 03 "" "Active Standby" "" ""
    run sh "$BENCH" window --night
    [ "$status" -eq 0 ]
    answer 10000 03 com.webos.app.hdmi3 Active 1 com.webos.app.hdmi3
    run sh "$BENCH" window --night
    [ "$output" = "closed: com.webos.app.hdmi3 is in front" ]
    answer 10000 03 "$APP" Active 9500 "$APP"
    run sh "$BENCH" window --night
    [ "$output" = "closed: idle 500 s of 1200" ]
    answer 10000 14 "$APP" Active 1 "$APP"
    run sh "$BENCH" window --night
    [[ "$output" == "closed: not night (14 h TV time)"* ]]
}

@test "run refuses bad options before touching the TV" {
    run sh "$BENCH" run --runs 0
    [ "$status" -eq 1 ]
    [[ "$output" == *"--runs must be 1 to 9"* ]]
    run sh "$BENCH" run --name 'a b'
    [[ "$output" == *"--name"* ]]
    run sh "$BENCH" run --ipk /nonexistent.ipk
    [[ "$output" == *"no such IPK"* ]]
    run sh "$BENCH" run --pattern /nonexistent.txt
    [[ "$output" == *"no such pattern"* ]]
    run sh "$BENCH" frobnicate
    [[ "$output" == *"unknown command"* ]]
}

@test "lean-try refuses a job that is not a candidate, or matches never-touch, before the TV" {
    mkdir -p "$TMP/lean"
    printf '# test\nvoiced  # voice, unused\naudiovoice # matches never-touch\n' >"$TMP/lean/candidates.txt"
    printf '# test\naudio\nlumen\n' >"$TMP/lean/never-touch.txt"
    export LUMEN_LEAN_PROFILE="$TMP/lean"
    run sh "$BENCH" lean-try tipsd
    [ "$status" -eq 1 ]
    [[ "$output" == *"tipsd is not in profiles/lean/candidates.txt"* ]]
    run sh "$BENCH" lean-try audiovoice
    [[ "$output" == *"matches never-touch \"audio\""* ]]
    run sh "$BENCH" lean-try 'voiced;reboot'
    [[ "$output" == *"not a plain job name"* ]]
    # A candidate passes the lists and then needs a recent backup.
    LUMEN_BACKUP_DIR="$TMP/no-backups" run sh "$BENCH" lean-try voiced
    [[ "$output" == *"no backup in the last 24 h"* ]]
}

@test "lean-plan is a dry run over the candidates" {
    mkdir -p "$TMP/lean"
    printf 'voiced  # voice, unused\naudiovoice # x\n' >"$TMP/lean/candidates.txt"
    printf 'audio\n' >"$TMP/lean/never-touch.txt"
    export LUMEN_LEAN_PROFILE="$TMP/lean"
    printf '===== jobs (name state pid rss_kB)\nvoiced start/running 812 23400\n===== processes\n' >"$TMP/survey.txt"
    run sh "$BENCH" lean-plan "$TMP/survey.txt"
    [ "$status" -eq 0 ]
    [[ "$output" == *"would stop voiced (voiced start/running 812 23400)"* ]]
    [[ "$output" == *"REFUSED audiovoice"* ]]
    : >"$TMP/lean/candidates.txt"
    run sh "$BENCH" lean-plan "$TMP/survey.txt"
    [[ "$output" == *"no candidates yet"* ]]
}

# The TV-side step, run here: lib.sh's lumen_dir finds the log in /tmp, so
# the step is given a copy that reads from a folder of the test's own.
window_step() {
    mkdir -p "$TMP/stage"
    sed -e "s|/var/lib/lumen/stage|$TMP/stage|g" \
        "$BATS_TEST_DIRNAME/../bench/tv/window.sh" >"$TMP/window-step.sh"
    {
        echo "lumen_dir() { echo '$TMP'; }"
        echo "luna() { :; }"
        echo "field() { cat >/dev/null; }"
        echo "pidof() { echo 1; }"
        cat "$TMP/window-step.sh"
    } >"$TMP/run.sh"
    sh "$TMP/run.sh"
}

@test "the window step finds the last person, skipping the bench's own runs" {
    cat >"$TMP/lumen-shell.log" <<EOF
[1000.100] key down scancode 79 keycode 0x0 (Some(Move(Right)))
[1100.000] front app $APP: last input 0.1 s ago
[1200.000] front app $SAVER: last input 120.0 s ago
[1250.000] power Screen Saver: last input 150.0 s ago
[2000.500] key down scancode 81 keycode 0x0 (Some(Move(Down)))
[2010.000] front app $APP: last input 0.0 s ago
EOF
    run window_step
    [[ "$output" == *"last=2010"* ]]
    [[ "$output" == *"under=$APP"* ]]
    # The bench ran from 1990 to 2020: its key and launch are not a person.
    echo "1990 2020" >"$TMP/stage/bench-ranges"
    run window_step
    [[ "$output" == *"last=1100"* ]]
    [[ "$output" == *"under=$APP"* ]]
}

@test "a person who stopped a run holds the window shut for 20 minutes" {
    answer 10000 14 "$APP" Active 8800 "$APP"
    echo 9500 >"$LUMEN_BENCH_PERSON"
    run sh "$BENCH" window
    [ "$status" -eq 1 ]
    [[ "$output" == *"a person stopped a run 500 s ago"* ]]
    echo 8700 >"$LUMEN_BENCH_PERSON"
    run sh "$BENCH" window
    [ "$status" -eq 0 ]
}

@test "with-lock runs its command and passes on its status" {
    run sh "$BENCH" with-lock sh -c 'cat "$LUMEN_BENCH_LOCK/pid" >/dev/null && exit 7'
    [ "$status" -eq 7 ]
}

@test "a lock whose process has gone is taken over" {
    mkdir "$LUMEN_BENCH_LOCK"
    echo 999999 >"$LUMEN_BENCH_LOCK/pid"
    run sh "$BENCH" with-lock true
    [ "$status" -eq 0 ]
    [ "$(cat "$LUMEN_BENCH_LOCK/pid")" != 999999 ]
}

@test "apps refuses odd options before it reaches the TV" {
    run sh "$BENCH" apps --apps "netflix $APP"
    [ "$status" -eq 1 ]
    [[ "$output" == *"--apps: plain app ids other than Lumen's"* ]]
    run sh "$BENCH" apps --apps ''
    [ "$status" -eq 1 ]
    [[ "$output" == *"at least one app"* ]]
    run sh "$BENCH" apps --params '[1]'
    [ "$status" -eq 1 ]
    [[ "$output" == *"--params must be one JSON object"* ]]
    run sh "$BENCH" apps --frobnicate
    [ "$status" -eq 1 ]
    [[ "$output" == *"unknown option for apps"* ]]
}

# A summary or baseline of the run pattern: platform, average frame,
# skipped per 10 s, start-up.
summary() {
    printf '{"platform": "%s", "runs": 1, "avg_frame_ms": %s, "avg_frame_ms_all": [%s], "skipped_per_10s": %s, "startup_ms": %s}\n' \
        "$1" "$2" "$2" "$3" "$4"
}

@test "gate passes, fails, or says the two do not compare, each with its own status" {
    mkdir "$TMP/report"
    summary wayland 17.00 1.30 440 >"$TMP/report/summary.json"
    summary wayland 16.95 1.00 450 >"$TMP/wayland.json"
    run sh "$BENCH" gate "$TMP/report" "$TMP/wayland.json"
    [ "$status" -eq 0 ]
    [[ "$output" == *"| average frame (ms) | 17.00 | 17.20 | pass |"* ]]
    summary wayland 16.60 1.00 450 >"$TMP/wayland.json"
    run sh "$BENCH" gate "$TMP/report" "$TMP/wayland.json"
    [ "$status" -eq 1 ]
    [[ "$output" == *"| average frame (ms) | 17.00 | 16.90 | FAIL |"* ]]
    # Wayland's 17.00 ms sits inside SDL's 16.70 + 0.3 ms: refused, not passed.
    summary sdl 16.70 0.45 562 >"$TMP/sdl.json"
    run sh "$BENCH" gate "$TMP/report" "$TMP/sdl.json"
    [ "$status" -eq 7 ]
    [ "$output" = "not comparable: the summary is on wayland and the baseline on sdl: a gate across platforms means nothing" ]
    echo '{"avg_frame_ms": 16.70, "skipped_per_10s": 0.45, "startup_ms": 562}' >"$TMP/old.json"
    run sh "$BENCH" gate "$TMP/report" "$TMP/old.json"
    [ "$status" -eq 7 ]
    [[ "$output" == "not comparable: the baseline says no platform"* ]]
}

@test "gate --rerun makes a report's numbers again from the logs it saved" {
    mkdir "$TMP/report"
    cat >"$TMP/report/run1-stats.txt" <<'EOF'
bursts (drew ... idle): 40, 2600 frames, 44.2 s
  average frame    17.00 ms (58.8 fps)
  worst frame      34.10 ms
  vsyncs skipped   6 in all, in 4 of 40 bursts
  per 10 s         1.30 over 44.2 s of motion
EOF
    echo '[1794287600.540] start: wayland 41, gl 95, renderer 130, assets 310, apps 360, first frame 440 ms' >"$TMP/report/run1.log"
    printf 'name run\nruns 1\n' >"$TMP/report/run.txt"
    printf '21:48:02Z run 1 of 1\n21:49:30Z done (exit 0)\n' >"$TMP/report/bench.log"
    # Its summary from before M4 said no platform.
    echo '{"runs": 1, "avg_frame_ms": 17.0}' >"$TMP/report/summary.json"
    summary wayland 16.95 1.00 450 >"$TMP/base.json"
    run sh "$BENCH" gate --rerun "$TMP/report" "$TMP/base.json"
    [ "$status" -eq 0 ]
    [[ "$output" == *"rerun: 1 of the run pattern, platform wayland: run1.json and summary.json written"* ]]
    [[ "$output" == *"| start-up (ms) | 440.00 | 600.00 | pass |"* ]]
    [[ "$output" == *"| runs measured | 1 of 1 | all | pass |"* ]]
    grep -q '"platform": "wayland"' "$TMP/report/summary.json"
    grep -q '"startup_ms": 440.0' "$TMP/report/run1.json"
    # The summary it replaced is kept, and the record says so.
    grep -q '"avg_frame_ms": 17.0}' "$TMP/report/summary.json.before-rerun"
    grep -qx 'kept summary.json' "$TMP/report/before-rerun.txt"
    grep -qx 'none run1.json' "$TMP/report/before-rerun.txt"
    # No saved logs: nothing to make, and no gate.
    mkdir "$TMP/empty"
    run sh "$BENCH" gate --rerun "$TMP/empty" "$TMP/base.json"
    [ "$status" -eq 2 ]
    [[ "$output" == *"no saved logs"* ]]
    run sh "$BENCH" gate "$TMP/none"
    [ "$status" -eq 2 ]
    [[ "$output" == *"no report folder"* ]]
}

@test "gate --rerun leaves a report the bench did not finish alone" {
    mkdir "$TMP/report"
    printf 'bursts (drew ... idle): 40, 2600 frames, 44.2 s\n  average frame    17.00 ms (58.8 fps)\n' >"$TMP/report/run1-stats.txt"
    echo '[1794287600.540] start: wayland 41, gl 95, renderer 130, assets 310, apps 360, first frame 440 ms' >"$TMP/report/run1.log"
    printf 'name run\nruns 3\n' >"$TMP/report/run.txt"
    # An automatic undo at run 2: the bench made no summary.
    printf '21:48:02Z run 2 of 3\n21:49:30Z AUTOMATIC UNDO\n21:49:50Z done (exit 4)\n' >"$TMP/report/bench.log"
    summary wayland 16.95 1.00 450 >"$TMP/base.json"
    run sh "$BENCH" gate --rerun "$TMP/report" "$TMP/base.json"
    [ "$status" -eq 2 ]
    [[ "$output" == *'bench.log ends `done (exit 4)`: the bench stopped early'* ]]
    [ ! -e "$TMP/report/summary.json" ]
    [ ! -e "$TMP/report/run1.json" ]
}

@test "summarize leaves no summary behind a combine that refuses, and stops with its status" {
    mkdir "$TMP/r"
    # bench.sh's functions: with no command it prints its usage and returns.
    # The job is a fake combine, run by sh -c.
    script='into_dir=$1 job=$2; set --; . "$0" >/dev/null; OUT=$into_dir; summarize "$into_dir" sh -c "$job"; echo summarized'
    run sh -c "$script" "$BENCH" "$TMP/r" 'echo "{\"partial\""; exit 7'
    [ "$status" -eq 7 ]
    [[ "$output" == *"no summary.json: the runs make none (exit 7), so no gate"* ]]
    [[ "$output" != *summarized* ]]
    [ ! -e "$TMP/r/summary.json" ]
    [ ! -e "$TMP/r/summary.json.new" ]
    grep -q 'no summary.json: the runs make none (exit 7)' "$TMP/r/bench.log"
    # One that goes through puts its summary in place whole.
    run sh -c "$script" "$BENCH" "$TMP/r" 'echo "{\"runs\": 2}"'
    [ "$status" -eq 0 ]
    [[ "$output" == *summarized* ]]
    [ "$(cat "$TMP/r/summary.json")" = '{"runs": 2}' ]
    [ ! -e "$TMP/r/summary.json.new" ]
    # A refusal then leaves that summary as it was.
    run sh -c "$script" "$BENCH" "$TMP/r" 'echo "{}"; exit 7'
    [ "$status" -eq 7 ]
    [ "$(cat "$TMP/r/summary.json")" = '{"runs": 2}' ]
    [ ! -e "$TMP/r/summary.json.new" ]
}

@test "a summary that does not read is exit 2, not a failed limit" {
    mkdir "$TMP/report"
    : >"$TMP/report/summary.json"
    summary wayland 16.95 1.00 450 >"$TMP/base.json"
    run sh "$BENCH" gate "$TMP/report" "$TMP/base.json"
    [ "$status" -eq 2 ]
    [[ "$output" == *"summary.json: Expecting value"* ]]
}

@test "gate takes the baseline of the summary's pattern" {
    out="$BATS_TEST_DIRNAME/../out/bench"
    [ ! -f "$out/baseline-front.json" ] || skip "this checkout has a front baseline"
    [ ! -f "$out/baseline-apps.json" ] || skip "this checkout has an apps baseline"
    mkdir "$TMP/report"
    echo '{"pattern": "front", "platform": "wayland"}' >"$TMP/report/summary.json"
    run sh "$BENCH" gate "$TMP/report"
    [ "$status" -eq 2 ]
    [[ "$output" == *"no baseline: "*"/tools/out/bench/baseline-front.json" ]]
    echo '{"pattern": "apps", "platform": "wayland"}' >"$TMP/report/summary.json"
    run sh "$BENCH" gate "$TMP/report"
    [[ "$output" == *"/tools/out/bench/baseline-apps.json" ]]
    # A front summary against a run baseline is no gate.
    summary wayland 16.95 1.00 450 >"$TMP/base.json"
    echo '{"pattern": "front", "platform": "wayland"}' >"$TMP/report/summary.json"
    run sh "$BENCH" gate "$TMP/report" "$TMP/base.json"
    [ "$status" -eq 7 ]
    [[ "$output" == *"the front pattern and the baseline of the run one"* ]]
}

@test "front refuses odd options before it reaches the TV" {
    run sh "$BENCH" front --runs 0
    [ "$status" -eq 1 ]
    [[ "$output" == *"--runs must be 1 to 9"* ]]
    run sh "$BENCH" front --from "$APP"
    [ "$status" -eq 1 ]
    [[ "$output" == *"--from: a plain app id other than Lumen's"* ]]
    run sh "$BENCH" front --from 'a;b'
    [ "$status" -eq 1 ]
    run sh "$BENCH" front --ipk "$TMP/none.ipk"
    [ "$status" -eq 1 ]
    [[ "$output" == *"no such IPK"* ]]
    run sh "$BENCH" front --pattern x
    [ "$status" -eq 1 ]
    [[ "$output" == *"unknown option for front"* ]]
}
