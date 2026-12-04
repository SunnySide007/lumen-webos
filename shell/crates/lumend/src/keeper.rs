//! The shell kept resident: decision 15's lumend layer. lumend starts the
//! shell hidden after boot's first app is up, and again if it is closed,
//! unless it said it was leaving on purpose.
//!
//! Boot's first app is the TV's last input (b9.md, "Boot"), and on the B9
//! it is often in front before lumend's bus is up, about 37 s into a boot:
//! its `foreground` event came before the subscription. So when the bus
//! comes up, `boot_start` asks SAM what runs and what is in front. An app in
//! front other than LG's Home starts the shell at once; a shell that runs
//! already is left alone; anything else waits, as before, for the first
//! app's `foreground`, and `BOOT_WAIT` at most (157 s into a boot before).
//!
//! What the wait protected stays: the shell starts only behind an app that
//! is up, never over nothing or LG's Home in the middle of a boot; a running
//! shell is never launched again, since a second launch is a relaunch,
//! which shows a hidden shell; a tool's hold is checked when the start is
//! due (daemon.rs); and the start is hidden, so the app or input in front,
//! a person's or boot's, keeps the screen. A boot start SAM itself refuses
//! (`returnValue` false) is tried once more, `BOOT_RETRY` later, since no
//! event follows a refused launch; the retry asks SAM's running list first,
//! and the first app's `foreground` does not bring it sooner. A start with
//! no answer is never tried again: SAM may have started the shell.
//! The log names no app in front, only what kind it is (`kind`), as
//! daemon.rs logs SAM's events for Lumen and LG's Home alone.
//!
//! "Hidden" is the launch parameter lane L's shell reads (bus.rs): it starts
//! and draws nothing until a Home press. A shell without that change would
//! come to the front over the owner's film, so this part waits for `lumend
//! try shell` on the TV with the shell that has it. Restarts are at most
//! three in ten minutes; after that a shell that keeps dying is left alone
//! until the next boot. The shell's own deliberate exits (lane L's
//! `exitAfter`, Back on the top row) say `leaving` first.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::bus::{self, Bus, LifeEvent};
use crate::paths::{APP_ID, LG_HOME};

/// The latest the boot start waits for the first app.
pub const BOOT_WAIT: Duration = Duration::from_secs(120);
/// How long after a boot start SAM refused it is tried again, once.
pub const BOOT_RETRY: Duration = Duration::from_secs(30);
const RESTART_DELAY: Duration = Duration::from_secs(5);
/// A `leaving` this recent means a close was the shell's own.
const LEAVING_GRACE: Duration = Duration::from_secs(15);
const WINDOW: Duration = Duration::from_secs(600);
const MAX_RESTARTS: usize = 3;

/// The longest a tool's hold is believed. The B9 has no clock chip and
/// boots in 2019, so a time further ahead than this is a stale file or a
/// clock that has not been set yet, not a hold.
pub const MAX_HOLD: Duration = Duration::from_secs(900);

/// How long the hold file still holds: its first word is the unix time the
/// hold ends. Nothing when it is past, absurdly far ahead, or not a number.
pub fn hold_left(text: &str, now_unix: u64) -> Option<Duration> {
    let until: u64 = text.split_whitespace().next()?.parse().ok()?;
    let left = Duration::from_secs(until.checked_sub(now_unix)?);
    (!left.is_zero() && left <= MAX_HOLD).then_some(left)
}

/// What the log says of an app in front: its kind, never its id.
fn kind(app: &str) -> &'static str {
    if app.starts_with("com.webos.app.hdmi") {
        "an HDMI input"
    } else {
        "an app"
    }
}

/// What SAM said when lumend's bus came up, for the boot start.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Boot {
    /// An app of this kind (`kind`), not LG's Home, is in front already:
    /// start now.
    Now(&'static str),
    /// The shell runs already: no boot start.
    Running,
    /// Wait for the first app's `foreground`, for this reason.
    Wait(String),
}

/// What an event asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Nothing,
    /// Boot's first app is up: start the shell now.
    BootLaunch,
    /// The shell was closed: start it again then.
    RestartAt(Instant),
    /// SAM started the shell again while it ran.
    Relaunched {
        home_key: bool,
    },
}

#[derive(Debug, Default)]
pub struct Keeper {
    /// The boot start was made (or the shell was seen running).
    pub started: bool,
    running: bool,
    /// lumend launched it and SAM's `launch` for that has yet to come.
    awaited: bool,
    leaving: Option<Instant>,
    restarts: VecDeque<Instant>,
    pub gave_up: bool,
    /// SAM itself refused the last boot start (`returnValue` false).
    refused: bool,
    /// The boot start's one retry is spent.
    retried: bool,
    /// The retry is armed and has not launched yet.
    retry_due: bool,
}

impl Keeper {
    /// When the boot start is due, asked of SAM once lumend's bus is up,
    /// and a line for the log: now when an app is in front already, never
    /// when the shell runs, else `BOOT_WAIT` after lumend's start (`now` if
    /// that is past), unless the first app's `foreground` comes sooner.
    /// The start itself is the caller's timer, which checks a tool's hold.
    pub fn boot_start(
        &mut self,
        bus: &dyn Bus,
        lumend_started: Instant,
        now: Instant,
    ) -> (Option<Instant>, String) {
        match self.at_bus_up(bus) {
            Boot::Now(app) => (
                Some(now),
                format!("shell: {app} is in front already; starting the shell hidden behind it"),
            ),
            Boot::Running => (None, "shell: runs already; no start after boot".to_owned()),
            Boot::Wait(why) => {
                let when = (lumend_started + BOOT_WAIT).max(now);
                (
                    Some(when),
                    format!(
                        "shell: {why}; starting it when an app comes in front, or in {} s",
                        when.saturating_duration_since(now).as_secs()
                    ),
                )
            }
        }
    }

    /// The running list first, so a shell that runs is never launched
    /// again; then the app in front, which counts as the event does: any
    /// app but LG's Home. A question SAM does not answer waits, as before.
    fn at_bus_up(&mut self, bus: &dyn Bus) -> Boot {
        match bus::running(bus) {
            Ok(list) if list.iter().any(|r| r.id == APP_ID) => return self.seen_running(),
            Ok(_) => {}
            Err(e) => return Boot::Wait(format!("SAM's running list: {e}")),
        }
        match bus::foreground(bus) {
            Ok(Some(app)) if app == APP_ID => self.seen_running(),
            Ok(Some(app)) if app != LG_HOME => Boot::Now(kind(&app)),
            Ok(Some(_)) => Boot::Wait("LG's Home is in front".to_owned()),
            Ok(None) => Boot::Wait("nothing is in front".to_owned()),
            Err(e) => Boot::Wait(format!("the app in front: {e}")),
        }
    }

    /// SAM says the shell runs: as if its events had said so.
    fn seen_running(&mut self) -> Boot {
        self.started = true;
        self.running = true;
        self.awaited = false;
        self.retry_due = false;
        Boot::Running
    }

    pub fn on_event(&mut self, e: &LifeEvent, now: Instant) -> Ask {
        if e.app != APP_ID {
            let first_app = e.event == "foreground" && e.app != LG_HOME;
            // An armed retry keeps its wait: the first app does not spend it.
            if !self.started && !self.retry_due && first_app {
                return Ask::BootLaunch;
            }
            return Ask::Nothing;
        }
        match e.event.as_str() {
            "launch" | "relaunch" if self.running && !self.awaited => Ask::Relaunched {
                home_key: e.home_key,
            },
            "launch" | "relaunch" | "splash" | "preload" | "foreground" | "background" => {
                if matches!(e.event.as_str(), "launch" | "relaunch") {
                    self.awaited = false;
                }
                self.running = true;
                self.started = true;
                Ask::Nothing
            }
            "stop" | "close" => {
                self.running = false;
                self.awaited = false;
                if self
                    .leaving
                    .is_some_and(|t| now.duration_since(t) < LEAVING_GRACE)
                {
                    self.leaving = None;
                    return Ask::Nothing;
                }
                if self.gave_up {
                    return Ask::Nothing;
                }
                Ask::RestartAt(now + RESTART_DELAY)
            }
            _ => Ask::Nothing,
        }
    }

    /// Whether SAM's events say the shell runs now.
    pub fn running(&self) -> bool {
        self.running
    }

    /// The shell said it is about to exit on purpose.
    pub fn leaving(&mut self, now: Instant) {
        self.leaving = Some(now);
    }

    /// Starts the shell hidden; `restart` counts against the limit.
    pub fn launch(&mut self, bus: &dyn Bus, now: Instant, restart: bool) -> String {
        if restart {
            while self
                .restarts
                .front()
                .is_some_and(|t| now.duration_since(*t) > WINDOW)
            {
                self.restarts.pop_front();
            }
            if self.restarts.len() >= MAX_RESTARTS {
                self.gave_up = true;
                return format!(
                    "shell: closed {MAX_RESTARTS} times in ten minutes; not started again until the next boot"
                );
            }
            self.restarts.push_back(now);
        }
        self.started = true;
        let (uri, payload) = bus::launch_shell_hidden();
        let what = if restart {
            "started again"
        } else {
            "started after boot"
        };
        self.refused = false;
        match bus.call(uri, &payload) {
            Ok(reply) if bus::ok(&reply) => {
                // Before SAM's own event says so: a second launch in the
                // meantime would be a relaunch, which shows a hidden shell.
                self.running = true;
                self.awaited = true;
                format!("shell: {what}, hidden")
            }
            // SAM's own refusal: the shell did not start.
            Ok(reply) => {
                self.refused = !restart;
                format!("shell: FAILED to start: {}", bus::refusal(&reply))
            }
            // No answer (a timeout, the bus thread gone): SAM may have
            // started it all the same, its events lost, and a second launch
            // would show it. Never tried again.
            Err(e) if restart => format!("shell: FAILED to start: {e}"),
            Err(e) => format!("shell: FAILED to start: {e}; not tried again, as it may run"),
        }
    }

    /// After a boot start SAM itself refused, the wait before its one
    /// retry. The start is unmade, so the retry's timer launches; the first
    /// app's `foreground` leaves it to that timer. Nothing after any other
    /// launch, a launch with no answer, or once the retry is spent.
    pub fn boot_retry(&mut self) -> Option<Duration> {
        if !std::mem::take(&mut self.refused) || self.retried {
            return None;
        }
        self.retried = true;
        self.retry_due = true;
        self.started = false;
        Some(BOOT_RETRY)
    }

    /// Before the retry's launch, as at bus up: SAM's running list, since
    /// the shell may have started after all and a second launch would show
    /// it. A line, and no launch, when the list has the shell (counted as
    /// running from now on) or SAM does not answer; nothing when the launch
    /// may go ahead or this is no retry.
    pub fn skip_retry(&mut self, bus: &dyn Bus) -> Option<String> {
        if !std::mem::take(&mut self.retry_due) {
            return None;
        }
        match bus::running(bus) {
            Ok(list) if list.iter().any(|r| r.id == APP_ID) => {
                self.seen_running();
                Some("shell: runs after all; not started again".to_owned())
            }
            Ok(_) => None,
            Err(e) => {
                self.started = true;
                Some(format!(
                    "shell: SAM's running list: {e}; not tried again, as it may run"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::fake::FakeBus;
    use serde_json::json;

    fn ev(app: &str, event: &str) -> LifeEvent {
        LifeEvent {
            app: app.to_owned(),
            event: event.to_owned(),
            home_key: false,
        }
    }

    #[test]
    fn starts_after_boots_first_app_once() {
        let mut k = Keeper::default();
        let now = Instant::now();
        assert_eq!(k.on_event(&ev(LG_HOME, "foreground"), now), Ask::Nothing);
        assert_eq!(
            k.on_event(&ev("com.webos.app.hdmi3", "foreground"), now),
            Ask::BootLaunch
        );
        let bus = FakeBus::default();
        bus.reply(bus::LAUNCH, Ok(json!({"returnValue": true})));
        assert_eq!(
            k.launch(&bus, now, false),
            "shell: started after boot, hidden"
        );
        assert_eq!(
            bus.calls_to(bus::LAUNCH),
            [json!({"id": APP_ID, "params": {"hidden": true, "platform": "wayland"}})]
        );
        assert_eq!(k.on_event(&ev("netflix", "foreground"), now), Ask::Nothing);
    }

    #[test]
    fn restarts_a_closed_shell_but_not_one_that_left_or_keeps_dying() {
        let mut k = Keeper::default();
        let bus = FakeBus::default();
        bus.reply(bus::LAUNCH, Ok(json!({"returnValue": true})));
        let t0 = Instant::now();
        k.on_event(&ev(APP_ID, "launch"), t0);
        assert_eq!(
            k.on_event(&ev(APP_ID, "close"), t0),
            Ask::RestartAt(t0 + RESTART_DELAY)
        );
        k.on_event(&ev(APP_ID, "launch"), t0);
        k.leaving(t0);
        assert_eq!(
            k.on_event(&ev(APP_ID, "stop"), t0 + Duration::from_secs(1)),
            Ask::Nothing
        );
        for n in 0..3 {
            assert!(
                k.launch(&bus, t0 + Duration::from_secs(n), true)
                    .contains("started again")
            );
        }
        assert!(
            k.launch(&bus, t0 + Duration::from_secs(4), true)
                .contains("until the next boot")
        );
        assert!(k.gave_up);
        k.on_event(&ev(APP_ID, "launch"), t0);
        assert_eq!(k.on_event(&ev(APP_ID, "close"), t0), Ask::Nothing);
    }

    #[test]
    fn a_tools_hold_lasts_to_its_time_and_no_further_than_fifteen_minutes() {
        assert_eq!(
            hold_left("1794280120\n", 1_794_280_000),
            Some(Duration::from_secs(120))
        );
        // Past, or exactly now.
        assert_eq!(hold_left("1794280000", 1_794_280_000), None);
        assert_eq!(hold_left("1794279999", 1_794_280_000), None);
        // The TV's clock still reads 2019 after a boot: not a hold of years.
        assert_eq!(hold_left("1794280120", 1_546_300_800), None);
        assert_eq!(
            hold_left("1794280900", 1_794_280_000),
            Some(Duration::from_secs(900))
        );
        assert_eq!(hold_left("1794280901", 1_794_280_000), None);
        // Not a time.
        assert_eq!(hold_left("", 1), None);
        assert_eq!(hold_left("soon", 1), None);
        assert_eq!(hold_left("-5", 1), None);
    }

    #[test]
    fn a_shell_it_just_started_counts_as_running_before_sam_says_so() {
        let mut k = Keeper::default();
        let bus = FakeBus::default();
        bus.reply(bus::LAUNCH, Ok(json!({"returnValue": true})));
        let now = Instant::now();
        k.on_event(&ev(APP_ID, "launch"), now);
        k.on_event(&ev(APP_ID, "close"), now);
        assert!(!k.running());
        k.launch(&bus, now, true);
        assert!(k.running());
        // SAM's events for that launch are not a relaunch; the next is.
        assert_eq!(k.on_event(&ev(APP_ID, "splash"), now), Ask::Nothing);
        assert_eq!(k.on_event(&ev(APP_ID, "launch"), now), Ask::Nothing);
        assert_eq!(
            k.on_event(&ev(APP_ID, "launch"), now),
            Ask::Relaunched { home_key: false }
        );
    }

    #[test]
    fn says_whether_the_shell_runs() {
        let mut k = Keeper::default();
        let now = Instant::now();
        assert!(!k.running());
        k.on_event(&ev(APP_ID, "launch"), now);
        assert!(k.running());
        k.on_event(&ev(APP_ID, "close"), now);
        assert!(!k.running());
    }

    const HDMI: &str = "com.webos.app.hdmi3";

    /// SAM's running list and app in front, as the fake bus answers them.
    fn sam(running: &[&str], front: serde_json::Value) -> FakeBus {
        let bus = FakeBus::default();
        let list: Vec<_> = running
            .iter()
            .map(|id| json!({"id": id, "processid": "900"}))
            .collect();
        bus.reply(
            bus::RUNNING,
            Ok(json!({"returnValue": true, "running": list})),
        );
        bus.reply(bus::FOREGROUND, Ok(front));
        bus
    }

    #[test]
    fn an_input_in_front_before_lumend_starts_the_shell_at_once() {
        // The B9's boot: HDMI 3 came in front before lumend, 37 s in.
        let mut k = Keeper::default();
        let bus = sam(&[HDMI], json!({"returnValue": true, "appId": HDMI}));
        let t0 = Instant::now();
        let now = t0 + Duration::from_secs(37);
        let (when, line) = k.boot_start(&bus, t0, now);
        assert_eq!(when, Some(now));
        assert_eq!(
            line,
            "shell: an HDMI input is in front already; starting the shell hidden behind it"
        );
        assert_eq!(bus.uris(), [bus::RUNNING, bus::FOREGROUND]);
        // The start is the daemon's timer's, which checks a tool's hold
        // first: nothing launched here, and the boot start not yet made.
        assert!(bus.calls_to(bus::LAUNCH).is_empty());
        assert!(!k.started);
        assert!(!k.running());
    }

    #[test]
    fn a_shell_that_runs_already_is_not_launched_again() {
        // lumend started again while the shell ran hidden: a launch would
        // be a relaunch, which shows it over the app in front.
        let mut k = Keeper::default();
        let bus = sam(&[HDMI, APP_ID], json!({"returnValue": true, "appId": HDMI}));
        let t0 = Instant::now();
        let (when, line) = k.boot_start(&bus, t0, t0);
        assert_eq!(when, None);
        assert_eq!(line, "shell: runs already; no start after boot");
        assert_eq!(bus.uris(), [bus::RUNNING], "the app in front is not asked");
        assert!(k.started && k.running());
        assert_eq!(k.on_event(&ev("netflix", "foreground"), t0), Ask::Nothing);
        let mut home = ev(APP_ID, "launch");
        home.home_key = true;
        assert_eq!(k.on_event(&home, t0), Ask::Relaunched { home_key: true });
        // Closed later, it is started again as any shell is.
        assert_eq!(
            k.on_event(&ev(APP_ID, "close"), t0),
            Ask::RestartAt(t0 + RESTART_DELAY)
        );
    }

    #[test]
    fn lumen_in_front_counts_as_running() {
        let mut k = Keeper::default();
        let bus = sam(&[], json!({"returnValue": true, "appId": APP_ID}));
        let t0 = Instant::now();
        assert_eq!(k.boot_start(&bus, t0, t0).0, None);
        assert!(k.started && k.running());
    }

    #[test]
    fn lg_home_or_nothing_in_front_waits_for_the_first_app() {
        let t0 = Instant::now();
        let now = t0 + Duration::from_secs(37);
        for (front, why) in [
            (
                json!({"returnValue": true, "appId": LG_HOME}),
                "LG's Home is in front",
            ),
            (
                json!({"returnValue": true, "appId": ""}),
                "nothing is in front",
            ),
            (json!({"returnValue": true}), "nothing is in front"),
        ] {
            let mut k = Keeper::default();
            let bus = sam(&[LG_HOME], front);
            let (when, line) = k.boot_start(&bus, t0, now);
            assert_eq!(when, Some(t0 + BOOT_WAIT), "{why}");
            assert_eq!(
                line,
                format!("shell: {why}; starting it when an app comes in front, or in 83 s")
            );
            assert!(!k.started);
            // Then the first app's event starts it, as before.
            assert_eq!(k.on_event(&ev(HDMI, "foreground"), now), Ask::BootLaunch);
        }
    }

    #[test]
    fn a_wait_already_past_is_due_now() {
        let mut k = Keeper::default();
        let bus = sam(&[], json!({"returnValue": true}));
        let t0 = Instant::now();
        let now = t0 + BOOT_WAIT + Duration::from_secs(5);
        let (when, line) = k.boot_start(&bus, t0, now);
        assert_eq!(when, Some(now));
        assert!(line.ends_with("or in 0 s"), "{line}");
    }

    #[test]
    fn when_sam_does_not_say_it_waits_as_before() {
        let t0 = Instant::now();
        // No answer to the running list: the app in front is not asked,
        // since a shell that runs must never be launched again.
        let mut k = Keeper::default();
        let bus = FakeBus::default();
        bus.reply(
            bus::FOREGROUND,
            Ok(json!({"returnValue": true, "appId": HDMI})),
        );
        let (when, line) = k.boot_start(&bus, t0, t0);
        assert_eq!(when, Some(t0 + BOOT_WAIT));
        assert!(line.starts_with("shell: SAM's running list: "), "{line}");
        assert_eq!(bus.uris(), [bus::RUNNING]);
        // LG's refusal of either question.
        let refused =
            json!({"returnValue": false, "errorCode": -1027, "errorText": "Invalid permissions"});
        let bus = FakeBus::default();
        bus.reply(bus::RUNNING, Ok(refused.clone()));
        let (when, line) = Keeper::default().boot_start(&bus, t0, t0);
        assert_eq!(when, Some(t0 + BOOT_WAIT));
        assert!(line.contains("Invalid permissions -1027"), "{line}");
        let bus = sam(&[HDMI], refused);
        let mut k = Keeper::default();
        let (when, line) = k.boot_start(&bus, t0, t0);
        assert_eq!(when, Some(t0 + BOOT_WAIT));
        assert!(
            line.starts_with("shell: the app in front: Invalid permissions"),
            "{line}"
        );
        assert!(!k.started);
    }

    #[test]
    fn the_log_names_no_app_in_front() {
        // The log and the status file's `last shell` say what kind of app
        // is in front, never which: what a household watches is its own.
        let t0 = Instant::now();
        for (front, kind) in [
            (HDMI, "an HDMI input"),
            ("com.webos.app.hdmi1", "an HDMI input"),
            ("netflix", "an app"),
            ("youtube.leanback.v4", "an app"),
        ] {
            let bus = sam(&[front], json!({"returnValue": true, "appId": front}));
            let (when, line) = Keeper::default().boot_start(&bus, t0, t0);
            assert_eq!(when, Some(t0));
            assert_eq!(
                line,
                format!("shell: {kind} is in front already; starting the shell hidden behind it")
            );
            assert!(!line.contains(front), "{line}");
        }
    }

    /// SAM's own refusal of a launch.
    fn refused() -> serde_json::Value {
        json!({"returnValue": false, "errorCode": -101, "errorText": "Failed to launch"})
    }

    #[test]
    fn a_boot_start_sam_refuses_is_tried_once_more() {
        let now = Instant::now();
        let mut k = Keeper::default();
        let bus = sam(&[HDMI], json!({"returnValue": true, "appId": HDMI}));
        bus.reply(bus::LAUNCH, Ok(refused()));
        bus.reply(bus::LAUNCH, Ok(refused()));
        bus.reply(bus::LAUNCH, Ok(json!({"returnValue": true})));
        assert_eq!(
            k.launch(&bus, now, false),
            "shell: FAILED to start: Failed to launch -101"
        );
        assert!(!k.running());
        // No event follows a refused launch, so the keeper asks for a retry,
        // and the start is unmade for the retry's timer.
        assert_eq!(k.boot_retry(), Some(BOOT_RETRY));
        assert!(!k.started);
        assert_eq!(k.boot_retry(), None, "asked once per refusal");
        // The first app's event leaves the retry its wait.
        assert_eq!(k.on_event(&ev(HDMI, "foreground"), now), Ask::Nothing);
        // Due, the retry asks SAM first; the shell is not listed, so it goes.
        assert_eq!(k.skip_retry(&bus), None);
        assert_eq!(k.skip_retry(&bus), None, "asked once");
        assert_eq!(bus.calls_to(bus::RUNNING).len(), 1);
        // Refused again: no second retry.
        assert!(k.launch(&bus, now, false).starts_with("shell: FAILED"));
        assert_eq!(k.boot_retry(), None);
        assert!(k.started);
        assert_eq!(k.on_event(&ev(HDMI, "foreground"), now), Ask::Nothing);

        // A start that went through, or a refused restart, asks for none.
        let mut k = Keeper::default();
        assert_eq!(
            k.launch(&bus, now, false),
            "shell: started after boot, hidden"
        );
        assert_eq!(k.boot_retry(), None);
        let bus = FakeBus::default();
        bus.reply(bus::LAUNCH, Ok(refused()));
        let mut k = Keeper::default();
        assert!(k.launch(&bus, now, true).starts_with("shell: FAILED"));
        assert_eq!(k.boot_retry(), None);
    }

    #[test]
    fn a_boot_start_with_no_answer_is_never_tried_again() {
        // A timeout or a lost bus thread: SAM may have started it hidden.
        let now = Instant::now();
        for answer in ["no reply in 5000 ms", "the bus thread is gone"] {
            let bus = FakeBus::default();
            bus.reply(bus::LAUNCH, Err(answer.to_owned()));
            let mut k = Keeper::default();
            assert_eq!(
                k.launch(&bus, now, false),
                format!("shell: FAILED to start: {answer}; not tried again, as it may run")
            );
            assert_eq!(k.boot_retry(), None);
            assert!(k.started);
            assert_eq!(k.on_event(&ev(HDMI, "foreground"), now), Ask::Nothing);
        }
    }

    #[test]
    fn a_retry_finds_the_shell_running_or_sam_silent_and_launches_nothing() {
        let now = Instant::now();
        // The shell started in the retry's wait, its events lost.
        let mut k = Keeper::default();
        let bus = sam(&[HDMI, APP_ID], json!({"returnValue": true, "appId": HDMI}));
        bus.reply(bus::LAUNCH, Ok(refused()));
        k.launch(&bus, now, false);
        assert_eq!(k.boot_retry(), Some(BOOT_RETRY));
        assert_eq!(
            k.skip_retry(&bus).as_deref(),
            Some("shell: runs after all; not started again")
        );
        assert!(k.started && k.running());
        let mut home = ev(APP_ID, "launch");
        home.home_key = true;
        assert_eq!(k.on_event(&home, now), Ask::Relaunched { home_key: true });
        // SAM does not answer the list: not tried, as it may run.
        let mut k = Keeper::default();
        let bus = FakeBus::default();
        bus.reply(bus::LAUNCH, Ok(refused()));
        k.launch(&bus, now, false);
        assert_eq!(k.boot_retry(), Some(BOOT_RETRY));
        let line = k.skip_retry(&bus).unwrap();
        assert!(line.starts_with("shell: SAM's running list: "), "{line}");
        assert!(k.started);
        assert_eq!(k.on_event(&ev(HDMI, "foreground"), now), Ask::Nothing);
    }

    #[test]
    fn a_launch_while_running_is_a_relaunch() {
        let mut k = Keeper::default();
        let now = Instant::now();
        k.on_event(&ev(APP_ID, "foreground"), now);
        let mut home = ev(APP_ID, "launch");
        home.home_key = true;
        assert_eq!(k.on_event(&home, now), Ask::Relaunched { home_key: true });
    }
}
