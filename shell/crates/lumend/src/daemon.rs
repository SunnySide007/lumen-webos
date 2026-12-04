//! `lumend run`: the daemon. One thread decides; the others only wait on
//! something and tell it, through one channel:
//!
//! * `signals`: SIGTERM, SIGINT and SIGHUP, through `sigwait`;
//! * `inotify`: the kill switch appearing, and mode changes in Lumen's
//!   folders;
//! * `luna`: the bus thread's subscription messages (SAM's life events, the
//!   hub's word on the held-down senders);
//! * `link-accept` and `link-read`: the shell's connection and requests;
//! * `icons`: one icon copy at a time;
//! * `privacy`: one read at a time of what the shell's Privacy panel shows.
//!
//! Each part starts only if lumend.conf switches it on. A part that fails
//! says so in the log and the status file and stops; the others go on.
//!
//! The icon copy runs when the bus comes up, at the shell's `icons`, and
//! when the file-mode walk finds Lumen's folder without one, as an install
//! leaves it (`AutoIcons` paces those); never two starts within
//! `ICONS_PACE`. A copy the shell did not ask for that changes the folder
//! is told to it unasked (`icons changed`), and so is one the walk finds
//! that lumend did not make (`icons recent`), so it lists again.
//!
//! The kill switch (`/var/luna/preferences/lumen_disable`) is watched: when
//! it appears lumend takes its stand-ins away, the `ports` part's rules out
//! of `INPUT` and its socket out of the jail, and exits within a second.
//! What S1 stopped stays stopped until the reboot, which then starts the TV
//! without Lumen (docs/safety.md, rule 5). A plain SIGTERM ends lumend with
//! the `ports` part's rules taken out, since no round would keep them up to
//! date, and changes nothing else.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use lumend_proto::{
    Icons, IconsFault, Part, Parts, Privacy, Refusal, Reply, Request, ScreenOff, State, Status,
    VERSION,
};
use serde_json::Value;

use crate::bus::{self, Bus};
use crate::conf::Conf;
use crate::fsat::Dir;
use crate::keeper::{Ask, Keeper};
use crate::lg_home::{self, LgHome, Next};
use crate::link::{self, Conn, JailSocket, LinkEvent};
use crate::paths::{
    APP_ID, BUS_NAME, DIR, KILL_DIR, KILL_NAME, LG_HOME, LOCK_NAME, Root, STATUS_NAME,
};
use crate::ports::Ports;
use crate::run::{Runner, Spawn};
use crate::senders::{self, SENDERS, System, Tv};
use crate::sys::inotify::{self, Inotify};
use crate::{icons, modes, privacy, s1, say};

/// Subscription ids: SAM's life events, then one per sender.
const SUB_LIFE: u32 = 1;
const SUB_SENDER: u32 = 100;
/// The quiet after the last mode change before the walk.
const MODES_QUIET: Duration = Duration::from_secs(3);
/// The longest a stream of changes delays the walk.
const MODES_MAX_DELAY: Duration = Duration::from_secs(30);
const BUS_RETRY: Duration = Duration::from_secs(5);
const BUS_TRIES: u32 = 24;
const RESUBSCRIBE: Duration = Duration::from_secs(30);
/// Requests the shell may make in ten seconds.
const MAX_REQUESTS: usize = 20;
/// Requests of one kind that may wait for the same slow answer (a copy, a
/// Privacy read); one more is too fast.
const MAX_WAITING: usize = 4;
/// The least time between the starts of two icon copies, whatever came of
/// the first: a shell's `icons` inside it hears the last answer again, so
/// one that keeps finding the copy busy can't spin threads, log lines or
/// status rewrites.
const ICONS_PACE: Duration = Duration::from_secs(5);
/// How long a copy that worked answers the shell's `icons` with `icons
/// recent`, while Lumen's folder still holds it.
const ICONS_ASK_GAP: Duration = Duration::from_secs(30);
/// How long a Privacy read answers `status` before another is made.
const PRIVACY_FRESH: Duration = Duration::from_secs(5);
const SCREEN_OFF_GAP: Duration = Duration::from_secs(60);
/// How many times a sender's stand-in is mounted again in one run.
const MAX_REMOUNTS: u32 = 3;
const MODE_MASK: u32 = inotify::IN_ATTRIB
    | inotify::IN_CREATE
    | inotify::IN_MOVED_TO
    | inotify::IN_MOVED_FROM
    | inotify::IN_DELETE
    | inotify::IN_ONLYDIR;

/// What the threads tell the deciding one.
#[derive(Debug)]
pub enum Event {
    Stop(&'static str),
    KillSwitch,
    ModesDirty,
    Luna(u32, Result<Value, String>),
    Link(LinkEvent),
    IconsDone(Result<Icons, (IconsFault, String)>),
    PrivacyDone(Privacy),
}

impl From<LinkEvent> for Event {
    fn from(e: LinkEvent) -> Self {
        Self::Link(e)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Timer {
    S1Round,
    PortsRound,
    LgLook,
    LgVerify(Option<String>),
    LgFallback(u32),
    ShellBoot,
    ShellRestart,
    ModesWalk,
    SenderKill(usize),
    BusRetry,
    Resubscribe(u32),
    /// The walk's copy, once its pace allows another.
    IconsAuto,
}

/// When the walk may start an icon copy of its own: at once the first time,
/// and whenever the last one it started left a copy (an install took that
/// away), then less and less often while they fail. A copy changes Lumen's
/// folder, which wakes the walk again, so without this a copy that can't be
/// made would be tried in a loop.
#[derive(Debug, Default)]
struct AutoIcons {
    /// When it last started one.
    last: Option<Instant>,
    /// How many it started in a row that left no copy.
    fails: u32,
}

impl AutoIcons {
    /// The least time between two, while they work.
    const MIN_GAP: Duration = Duration::from_secs(10);
    /// After the first failure; it doubles with each one after.
    const BACKOFF: Duration = Duration::from_secs(60);
    const MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);

    fn gap(&self) -> Duration {
        match self.fails {
            0 => Self::MIN_GAP,
            n => Self::BACKOFF
                .saturating_mul(1 << (n - 1).min(16))
                .min(Self::MAX_BACKOFF),
        }
    }

    /// `Ok` if one may start at `now`; else when one may.
    fn may_start(&self, now: Instant) -> Result<(), Instant> {
        match self.last {
            Some(last) if now < last + self.gap() => Err(last + self.gap()),
            _ => Ok(()),
        }
    }

    fn started(&mut self, now: Instant) {
        self.last = Some(now);
    }

    /// How the one it started ended: with a copy in Lumen's folder, or not.
    fn ended(&mut self, made: bool) {
        self.fails = if made {
            0
        } else {
            self.fails.saturating_add(1)
        };
    }

    /// A copy is there, whoever made it.
    fn found(&mut self) {
        self.fails = 0;
    }
}

/// The link's state on the deciding thread.
struct Link {
    socket: JailSocket,
    stop: Arc<AtomicBool>,
    hello: Option<u64>,
    requests: Vec<Instant>,
}

pub struct Daemon {
    root: Root,
    conf: Conf,
    parts: Parts,
    tx: Sender<Event>,
    bus: Option<Arc<dyn Bus>>,
    bus_tries: u32,
    runner: Arc<dyn Runner>,
    sys: Arc<dyn System>,
    timers: BTreeMap<(Instant, u64), Timer>,
    seq: u64,
    started: Instant,
    lg: LgHome,
    keeper: Keeper,
    inotify: Option<Arc<Inotify>>,
    kill_wd: Arc<AtomicI32>,
    mode_wds: Vec<i32>,
    modes_first_dirty: Option<Instant>,
    modes_walked: bool,
    link: Option<Link>,
    conn: Arc<Conn>,
    icons_busy: bool,
    /// The shell's `icons` requests the copy under way answers, one each.
    icons_waiting: Vec<u64>,
    icons_after_modes: bool,
    /// When the last copy started, for `ICONS_PACE`.
    icons_started: Option<Instant>,
    /// When the last copy ended, and its answer.
    icons_last: Option<(Instant, Icons)>,
    icons_auto: AutoIcons,
    /// The copy under way is the walk's.
    icons_auto_running: bool,
    /// The walk wanted a copy while one ran: it looks again at its end.
    icons_again: bool,
    /// A copy nobody asks for (the bus's, the one after a mode fix) that
    /// the pace or a copy under way held off: it starts once they allow.
    icons_wanted: bool,
    /// Whether Lumen's folder held a copy when lumend last looked or made
    /// one: a copy that appears without it (a `lumend icons` by hand) is
    /// told to the shell.
    icons_seen: Option<bool>,
    privacy_busy: bool,
    /// The shell's `status` requests the read under way answers.
    privacy_waiting: Vec<u64>,
    privacy_last: Option<(Instant, Privacy)>,
    screen_last: Option<Instant>,
    remounts: u32,
    /// The `ports` part, while a group is switched on.
    ports: Option<Ports>,
    last: BTreeMap<&'static str, String>,
    _lock: File,
}

/// The lock file (`lumend.pid` in root's folder), opened, not locked.
fn lock_file(root: &Root) -> Result<File, String> {
    let me = crate::sys::os::euid();
    let dir = Dir::open_path(&root.path(DIR)).map_err(|e| format!("{DIR}: {e}"))?;
    crate::fsat::check_private(&dir.meta().map_err(|e| e.to_string())?, me, DIR)?;
    let name = OsStr::new(LOCK_NAME);
    match dir.stat_opt(name).map_err(|e| e.to_string())? {
        None => dir.create(name, 0o600).map_err(|e| e.to_string()),
        Some(m) if m.is_file() && m.uid == me && m.nlink == 1 => {
            dir.open_rw(name).map_err(|e| e.to_string())
        }
        Some(_) => Err(format!("{LOCK_NAME} is not a plain file of root's")),
    }
}

/// Takes the daemon's lock: `None` while a daemon (or a `lumend try`) holds
/// it. The lock is the file's `flock`, so it is gone with its holder,
/// whatever ended it. `pid` writes this process's id in the file.
pub fn lock(root: &Root, pid: bool) -> Result<Option<File>, String> {
    let file = lock_file(root)?;
    match file.try_lock() {
        Ok(()) => {
            if pid {
                file.set_len(0).map_err(|e| e.to_string())?;
                (&file)
                    .write_all(format!("{}\n", std::process::id()).as_bytes())
                    .map_err(|e| e.to_string())?;
            }
            Ok(Some(file))
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.to_string()),
    }
}

/// The running daemon's pid: `None` when the lock is free. The pid is the
/// file's, checked against `/proc` to be lumend's own binary.
pub fn running(root: &Root) -> Result<Option<u32>, String> {
    let mut file = lock_file(root)?;
    match file.try_lock() {
        Ok(()) => return Ok(None),
        Err(std::fs::TryLockError::WouldBlock) => {}
        Err(std::fs::TryLockError::Error(e)) => return Err(e.to_string()),
    }
    let (bytes, _) = crate::fsat::read_capped(&mut file, 32).map_err(|e| e.to_string())?;
    let pid: u32 = String::from_utf8_lossy(&bytes)
        .trim()
        .parse()
        .map_err(|_| format!("{LOCK_NAME} holds no pid"))?;
    let exe =
        std::fs::read_link(format!("/proc/{pid}/exe")).map_err(|e| format!("pid {pid}: {e}"))?;
    let exe = exe.to_string_lossy();
    if root.is_tv() && exe.trim_end_matches(" (deleted)") != crate::paths::BIN {
        return Err(format!("pid {pid} in {LOCK_NAME} is not lumend ({exe})"));
    }
    Ok(Some(pid))
}

/// How long a tool's hold on the shell still lasts (`HOLD_NAME` in root's
/// folder, a plain file of root's alone); nothing when there is none, it
/// is past, or it can't be trusted.
pub fn shell_hold(root: &Root) -> Option<Duration> {
    use std::ffi::OsStr;
    let me = crate::sys::os::euid();
    let dir = Dir::open_path(&root.path(DIR)).ok()?;
    let name = OsStr::new(crate::paths::HOLD_NAME);
    let meta = dir.stat_opt(name).ok()??;
    if !meta.is_file() || meta.uid != me || meta.shared_write() {
        return None;
    }
    let mut file = dir.open_read(name).ok()?;
    let (bytes, _) = crate::fsat::read_capped(&mut file, 32).ok()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    crate::keeper::hold_left(&String::from_utf8_lossy(&bytes), now)
}

/// The kill switch's state, by `lstat` (a link there counts).
pub fn kill_switch(root: &Root) -> bool {
    std::fs::symlink_metadata(root.path(KILL_DIR).join(KILL_NAME)).is_ok()
}

impl Daemon {
    fn new(root: Root, conf: Conf, tx: Sender<Event>, lock: File) -> Self {
        Self {
            root,
            conf,
            parts: Parts::default(),
            tx,
            bus: None,
            bus_tries: 0,
            runner: Arc::new(Spawn),
            sys: Arc::new(Tv),
            timers: BTreeMap::new(),
            seq: 0,
            started: Instant::now(),
            lg: LgHome::default(),
            keeper: Keeper::default(),
            inotify: None,
            kill_wd: Arc::new(AtomicI32::new(-1)),
            mode_wds: Vec::new(),
            modes_first_dirty: None,
            modes_walked: false,
            link: None,
            conn: Arc::new(Conn::default()),
            icons_busy: false,
            icons_waiting: Vec::new(),
            icons_after_modes: false,
            icons_started: None,
            icons_last: None,
            icons_auto: AutoIcons::default(),
            icons_auto_running: false,
            icons_again: false,
            icons_wanted: false,
            icons_seen: None,
            privacy_busy: false,
            privacy_waiting: Vec::new(),
            privacy_last: None,
            screen_last: None,
            remounts: 0,
            ports: None,
            last: BTreeMap::new(),
            _lock: lock,
        }
    }

    fn at(&mut self, when: Instant, timer: Timer) {
        self.seq += 1;
        self.timers.insert((when, self.seq), timer);
    }

    /// `timer` at `when`, unless the same one is due sooner.
    fn at_most(&mut self, when: Instant, timer: Timer) {
        let sooner = self
            .timers
            .iter()
            .any(|((t, _), x)| *x == timer && *t <= when);
        if !sooner {
            self.timers.retain(|_, x| *x != timer);
            self.at(when, timer);
        }
    }

    fn on(&self, part: Part) -> bool {
        self.conf.on(part) && self.parts.get(part) != State::Failed
    }

    /// One line in the log, kept as the part's last word in the status.
    fn note(&mut self, key: &'static str, line: String) {
        say!("{line}");
        self.last.insert(key, line);
        self.write_status();
    }

    fn fail(&mut self, part: Part, why: String) {
        self.parts.set(part, State::Failed);
        self.note(
            part.name(),
            format!("{}: FAILED, stopped: {why}", part.name()),
        );
    }

    /// `status` in root's folder, rewritten whole: for `lumend status` and
    /// `tools/lumend.sh status`. The shell asks over its link instead.
    fn write_status(&self) {
        let mut text = format!(
            "pid {}\nversion {}\nup {}s\n",
            std::process::id(),
            env!("CARGO_PKG_VERSION"),
            self.started.elapsed().as_secs()
        );
        text.push_str(&format!("status {}\n", self.parts.words()));
        for line in self.ports.iter().flat_map(Ports::status) {
            text.push_str(&format!("{}\n", crate::log::clean(&line)));
        }
        for (key, line) in &self.last {
            text.push_str(&format!("last {key} {}\n", crate::log::clean(line)));
        }
        let write = || -> std::io::Result<()> {
            let dir = Dir::open_path(&self.root.path(DIR))?;
            let tmp = OsStr::new("status.new");
            let _ = dir.unlink(tmp);
            let mut f = dir.create(tmp, 0o600)?;
            f.write_all(text.as_bytes())?;
            dir.rename(tmp, OsStr::new(STATUS_NAME))
        };
        if let Err(e) = write() {
            say!("status: not written: {e}");
        }
    }

    /// Everything that needs no bus, then the bus.
    fn start(&mut self) {
        for part in Part::ALL {
            if self.conf.on(part) {
                self.parts.set(part, State::On);
            }
        }
        if self.on(Part::S1) {
            match s1::add_rule(self.runner.as_ref()) {
                Ok(line) => self.note("s1", format!("s1: {line}")),
                Err(e) => self.note("s1", format!("s1: {e}")),
            }
            self.at(Instant::now(), Timer::S1Round);
        }
        if !self.conf.ports.is_empty() {
            self.ports = Some(Ports::new(&self.root, &self.conf.ports));
            self.ports_round();
        }
        if self.on(Part::Senders) {
            if self.conf.senders.is_empty() {
                self.note(
                    "senders",
                    "senders: on, but no sender is switched on".to_owned(),
                );
            }
            for (i, sender) in SENDERS.iter().enumerate() {
                if !self.conf.senders.contains(sender.name) {
                    continue;
                }
                match senders::hold(sender, self.sys.as_ref()) {
                    Ok(lines) => {
                        for line in lines {
                            self.note("senders", line);
                        }
                        self.at(
                            Instant::now() + Duration::from_secs(2),
                            Timer::SenderKill(i),
                        );
                    }
                    Err(e) => self.note("senders", format!("senders: {e}")),
                }
            }
        }
        if self.on(Part::Modes) {
            self.at(Instant::now(), Timer::ModesWalk);
        }
        if self.on(Part::Link) {
            self.start_link();
        }
        if self.needs_bus() {
            self.at(Instant::now(), Timer::BusRetry);
        }
        self.write_status();
    }

    /// The `ports` part's round, and the next one, on S1's pace, while a
    /// group is held.
    fn ports_round(&mut self) {
        let Some(mut ports) = self.ports.take() else {
            return;
        };
        let lines = ports.round(&self.root, self.runner.as_ref());
        let live = ports.live();
        self.ports = Some(ports);
        for line in lines {
            self.note("ports", line);
        }
        if live {
            self.at(
                Instant::now() + s1::next_round(self.started.elapsed()),
                Timer::PortsRound,
            );
        }
    }

    /// The `ports` part's rules out of `INPUT`: the kill switch's, and the
    /// daemon's exit's. Whether every one came out.
    fn ports_out(&mut self) -> bool {
        let Some(ports) = &mut self.ports else {
            return true;
        };
        for line in ports.remove(&self.root, self.runner.as_ref()) {
            say!("{line}");
        }
        ports.holds_none()
    }

    /// The line the daemon stops with, after [`Daemon::ports_out`] said
    /// `out`.
    fn stop_line(&self, signal: &str, out: bool) -> String {
        match (self.ports.is_some(), out) {
            (false, _) => format!("stopping on {signal}; nothing undone"),
            (true, true) => {
                format!("stopping on {signal}; the ports' rules taken out, nothing else undone")
            }
            (true, false) => format!(
                "stopping on {signal}; FAILED to take out every ports rule (above; `lumend undo ports` or a reboot takes them out), nothing else undone"
            ),
        }
    }

    fn needs_bus(&self) -> bool {
        [Part::LgHome, Part::Icons, Part::Shell, Part::ScreenOff]
            .iter()
            .any(|p| self.on(*p))
            || (self.on(Part::Senders) && !self.conf.senders.is_empty())
    }

    fn start_link(&mut self) {
        if let Some(old) = self.link.take() {
            old.stop.store(true, Ordering::SeqCst);
            crate::sys::os::shutdown_listener(&old.socket.listener);
        }
        match link::make(&self.root) {
            Ok(socket) => {
                let stop = Arc::new(AtomicBool::new(false));
                let (listener, conn, tx, s) = (
                    Arc::clone(&socket.listener),
                    Arc::clone(&self.conn),
                    self.tx.clone(),
                    Arc::clone(&stop),
                );
                let uid = socket.shell_uid;
                let spawned = std::thread::Builder::new()
                    .name("link-accept".to_owned())
                    .stack_size(64 << 10)
                    .spawn(move || link::serve(listener, uid, conn, tx, s));
                if let Err(e) = spawned {
                    self.fail(Part::Link, format!("no thread: {e}"));
                    return;
                }
                // On again if an earlier try failed it.
                self.parts.set(Part::Link, State::On);
                self.note(
                    "link",
                    format!("link: listening in Lumen's jail for uid {uid}"),
                );
                self.link = Some(Link {
                    socket,
                    stop,
                    hello: None,
                    requests: Vec::new(),
                });
            }
            Err(e) => self.fail(Part::Link, e),
        }
    }

    fn start_bus(&mut self) {
        self.bus_tries += 1;
        let tx = Mutex::new(self.tx.clone());
        let sink: crate::sys::luna::Sink = Arc::new(move |id, msg| {
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(Event::Luna(id, msg));
            }
        });
        match crate::sys::luna::Luna::start(BUS_NAME, sink) {
            Ok(luna) => {
                say!("bus: registered as {BUS_NAME}");
                self.bus = Some(Arc::new(luna));
                self.bus_up();
            }
            Err(e) if self.bus_tries < BUS_TRIES => {
                if self.bus_tries == 1 {
                    say!("bus: not yet ({e}); trying every {}s", BUS_RETRY.as_secs());
                }
                self.at(Instant::now() + BUS_RETRY, Timer::BusRetry);
            }
            Err(e) => {
                for part in [Part::LgHome, Part::Icons, Part::Shell, Part::ScreenOff] {
                    if self.on(part) {
                        self.fail(part, format!("no bus after {} tries: {e}", self.bus_tries));
                    }
                }
            }
        }
    }

    fn subscribe(&mut self, id: u32) {
        let Some(bus) = self.bus.clone() else {
            return;
        };
        let (uri, payload) = if id == SUB_LIFE {
            bus::subscribe_life_events()
        } else {
            let Some(sender) = SENDERS.get((id - SUB_SENDER) as usize) else {
                return;
            };
            bus::server_status(sender.service)
        };
        if let Err(e) = bus.subscribe(id, uri, &payload) {
            say!("bus: FAILED to subscribe to {uri}: {e}");
        }
    }

    fn bus_up(&mut self) {
        // The link's by its conf alone: a socket that failed is tried again
        // at the shell's next launch.
        if self.on(Part::LgHome) || self.on(Part::Shell) || self.conf.on(Part::Link) {
            self.subscribe(SUB_LIFE);
        }
        if self.on(Part::Senders) {
            for (i, sender) in SENDERS.iter().enumerate() {
                if self.conf.senders.contains(sender.name) {
                    self.subscribe(SUB_SENDER + i as u32);
                }
            }
        }
        let now = Instant::now();
        if self.on(Part::LgHome) {
            self.at(now, Timer::LgLook);
        }
        if self.on(Part::Icons) {
            if self.on(Part::Modes) && !self.modes_walked {
                self.icons_after_modes = true;
            } else {
                self.start_icons(None);
            }
        }
        // Boot's first app is often in front before the bus is up, its
        // `foreground` gone before the subscription: SAM says what runs and
        // what is in front now, instead of a wait of BOOT_WAIT (keeper.rs).
        if self.on(Part::Shell)
            && let Some(bus) = self.bus.clone()
        {
            let (when, line) = self.keeper.boot_start(bus.as_ref(), self.started, now);
            self.note("shell", line);
            if let Some(when) = when {
                self.at(when, Timer::ShellBoot);
            }
        }
    }

    /// When `ICONS_PACE` allows the next copy, if not yet at `now`.
    fn icons_paced(&self, now: Instant) -> Option<Instant> {
        self.icons_started
            .map(|t| t + ICONS_PACE)
            .filter(|when| now < *when)
    }

    /// The answer an ask hears when it starts no copy: the last one again,
    /// inside `ICONS_PACE`, or for `ICONS_ASK_GAP` after a failure, so asks
    /// can't spin copies that fail. A copy that worked but has gone since
    /// (an install took it) is `busy` instead: the shell asks again soon,
    /// and that ask copies.
    fn icons_replay(&self, now: Instant) -> Option<Icons> {
        let (ended, last) = self.icons_last?;
        let failed_lately = matches!(last, Icons::Failed(_))
            && now.saturating_duration_since(ended) < ICONS_ASK_GAP;
        if self.icons_paced(now).is_none() && !failed_lately {
            return None;
        }
        if matches!(last, Icons::Changed { .. } | Icons::Unchanged)
            && icons::has_copy(&self.root) != Ok(true)
        {
            return Some(Icons::Busy);
        }
        Some(last)
    }

    /// An icon copy, unless one is under way; `reply_to` is a shell request
    /// it answers, with the one under way if there is one. Inside
    /// `ICONS_PACE` none starts: the asks waiting hear `icons_replay`, and
    /// a copy nobody asked for starts once the pace allows.
    fn start_icons(&mut self, reply_to: Option<u64>) {
        match reply_to {
            Some(id) => self.icons_waiting.push(id),
            // Kept until one starts: one under way may have begun before
            // what calls for this one (a mode fix).
            None => self.icons_wanted = true,
        }
        if self.icons_busy {
            return;
        }
        let now = Instant::now();
        if let Some(when) = self.icons_paced(now) {
            let last = self.icons_replay(now).unwrap_or(Icons::Busy);
            for id in std::mem::take(&mut self.icons_waiting) {
                self.conn.send(id, &Reply::Icons(last));
            }
            self.at_most(when, Timer::IconsAuto);
            return;
        }
        self.icons_wanted = false;
        let Some(bus) = self.bus.clone() else {
            self.finish_icons(Ok(Icons::Busy));
            return;
        };
        self.icons_started = Some(now);
        self.icons_busy = true;
        let (root, tx) = (self.root.clone(), self.tx.clone());
        let spawned = std::thread::Builder::new()
            .name("icons".to_owned())
            .stack_size(256 << 10)
            .spawn(move || {
                let result = icons::copy(&root, bus.as_ref());
                let _ = tx.send(Event::IconsDone(result));
            });
        if spawned.is_err() {
            self.icons_busy = false;
            self.finish_icons(Err((IconsFault::Io, "no thread".to_owned())));
        }
    }

    fn finish_icons(&mut self, result: Result<Icons, (IconsFault, String)>) {
        self.icons_busy = false;
        let line = icons::describe(&result);
        let answer = match result {
            Ok(icons) => icons,
            Err((fault, _)) => Icons::Failed(fault),
        };
        // A busy copy changed nothing: the log, not the status file.
        if answer == Icons::Busy {
            say!("{line}");
        } else {
            self.note("icons", line);
        }
        self.icons_last = Some((Instant::now(), answer));
        if matches!(answer, Icons::Changed { .. } | Icons::Unchanged) {
            self.icons_seen = Some(true);
        }
        let waiting = std::mem::take(&mut self.icons_waiting);
        for id in &waiting {
            self.conn.send(*id, &Reply::Icons(answer));
        }
        // A copy the shell did not ask for (the walk's, the bus's) changed
        // what it may show: told unasked, the shell lists again.
        if waiting.is_empty() && matches!(answer, Icons::Changed { .. }) {
            self.tell_shell(&Reply::Icons(answer));
        }
        let mut again = std::mem::take(&mut self.icons_again);
        if std::mem::take(&mut self.icons_auto_running) {
            match answer {
                // One that changed Lumen's folder wakes the walk.
                Icons::Changed { .. } | Icons::Unchanged => self.icons_auto.ended(true),
                // Another copy held the lock (a `lumend icons`, the old
                // script): no failure, so no backoff; it looks again soon.
                Icons::Busy => again = true,
                // One that failed may not wake it, so it looks again when
                // its backoff allows.
                _ => {
                    self.icons_auto.ended(false);
                    again = true;
                }
            }
        }
        // One wanted while this ran: now, or once the pace allows.
        if self.icons_wanted {
            self.start_icons(None);
        }
        if again {
            self.auto_icons();
        }
    }

    /// A line the shell did not ask for, to the connection that said
    /// `hello`, if it is still the current one.
    fn tell_shell(&self, reply: &Reply) {
        if let Some(id) = self.link.as_ref().and_then(|l| l.hello) {
            self.conn.send(id, reply);
        }
    }

    /// The shell's `icons`. One copy under way answers it; inside
    /// `ICONS_PACE`, or soon after a failure, it hears `icons_replay`; a
    /// copy that worked within `ICONS_ASK_GAP` and is still in Lumen's
    /// folder answers `recent`; anything else starts a copy.
    fn ask_icons(&mut self, id: u64, now: Instant) {
        if !self.on(Part::Icons) {
            self.conn.send(id, &Reply::Icons(Icons::Off));
            return;
        }
        if self.icons_waiting.len() >= MAX_WAITING {
            self.refuse(id, Refusal::TooFast);
            return;
        }
        if !self.icons_busy {
            if let Some(last) = self.icons_replay(now) {
                self.conn.send(id, &Reply::Icons(last));
                return;
            }
            if let Some((ended, Icons::Changed { .. } | Icons::Unchanged)) = self.icons_last
                && now.duration_since(ended) < ICONS_ASK_GAP
                && icons::has_copy(&self.root) == Ok(true)
            {
                self.conn.send(id, &Reply::Icons(Icons::Recent));
                return;
            }
        }
        self.start_icons(Some(id));
    }

    /// The walk's own copy, when Lumen's folder has none: an install
    /// leaves it so, and the shell then shows only the icons its package
    /// carries. `AutoIcons` keeps a copy that can't be made from running in
    /// a loop.
    fn auto_icons(&mut self) {
        if !self.on(Part::Icons) || self.bus.is_none() {
            return;
        }
        if self.icons_busy {
            self.icons_again = true;
            return;
        }
        match icons::has_copy(&self.root) {
            Ok(true) => {
                self.icons_auto.found();
                // Made by another than this lumend (a `lumend icons` by
                // hand): the shell lists again, as for one of its own.
                if self.icons_seen == Some(false) {
                    say!("icons: a copy came into Lumen's folder; telling the shell");
                    self.tell_shell(&Reply::Icons(Icons::Recent));
                }
                self.icons_seen = Some(true);
                return;
            }
            Ok(false) => self.icons_seen = Some(false),
            Err(e) => {
                say!("icons: not looked for a copy: {e}");
                return;
            }
        }
        let now = Instant::now();
        let allowed = self
            .icons_auto
            .may_start(now)
            .and_then(|()| self.icons_paced(now).map_or(Ok(()), Err));
        match allowed {
            Ok(()) => {
                say!("icons: no copy in Lumen's folder; making one");
                self.icons_auto.started(now);
                self.icons_auto_running = true;
                self.start_icons(None);
            }
            Err(when) => self.at_most(when, Timer::IconsAuto),
        }
    }

    /// The shell's `status`: the parts, and the Privacy panel's fields read
    /// on their own thread, one read at a time, kept for `PRIVACY_FRESH`.
    fn ask_status(&mut self, id: u64, now: Instant) {
        if let Some((at, privacy)) = self.privacy_last
            && now.duration_since(at) < PRIVACY_FRESH
        {
            let status = Status {
                parts: self.parts,
                privacy,
            };
            self.conn.send(id, &Reply::Status(status));
            return;
        }
        if self.privacy_waiting.len() >= MAX_WAITING {
            self.refuse(id, Refusal::TooFast);
            return;
        }
        self.privacy_waiting.push(id);
        if self.privacy_busy {
            return;
        }
        self.privacy_busy = true;
        let (root, runner, tx) = (self.root.clone(), Arc::clone(&self.runner), self.tx.clone());
        let spawned = std::thread::Builder::new()
            .name("privacy".to_owned())
            .stack_size(256 << 10)
            .spawn(move || {
                let now = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let _ = tx.send(Event::PrivacyDone(privacy::read(
                    &root,
                    runner.as_ref(),
                    now,
                )));
            });
        if spawned.is_err() {
            say!("privacy: no thread; answered unknown");
            self.privacy_busy = false;
            self.answer_status(Privacy::default());
        }
    }

    fn finish_privacy(&mut self, privacy: Privacy) {
        self.privacy_busy = false;
        self.privacy_last = Some((Instant::now(), privacy));
        self.answer_status(privacy);
    }

    fn answer_status(&mut self, privacy: Privacy) {
        let status = Status {
            parts: self.parts,
            privacy,
        };
        for id in std::mem::take(&mut self.privacy_waiting) {
            self.conn.send(id, &Reply::Status(status));
        }
    }

    fn walk_modes(&mut self) {
        self.modes_first_dirty = None;
        let first = !self.modes_walked;
        self.modes_walked = true;
        let mut seen = Vec::new();
        let ino = self.inotify.clone();
        let result = modes::fix(&self.root, &mut |dir: &Dir| {
            if let Some(ino) = &ino
                && let Ok(wd) = ino.add(&dir.proc_path(), MODE_MASK)
            {
                seen.push(wd);
            }
        });
        if let Some(ino) = &self.inotify {
            for wd in self.mode_wds.iter().filter(|w| !seen.contains(w)) {
                ino.remove(*wd);
            }
        }
        self.mode_wds = seen;
        match result {
            Ok(report) => {
                if first || report.fixed > 0 || report.suspicious() {
                    self.note("modes", report.describe());
                }
                // A copy that refused for the folders' modes can go now.
                if self.icons_after_modes
                    || (report.fixed > 0 && self.on(Part::Icons) && self.icons_failed_folders())
                {
                    self.icons_after_modes = false;
                    if self.bus.is_some() {
                        self.start_icons(None);
                    }
                }
                self.auto_icons();
            }
            Err(e) => self.note("modes", format!("modes: {e}")),
        }
    }

    fn icons_failed_folders(&self) -> bool {
        self.last
            .get("icons")
            .is_some_and(|l| l.contains("FAILED (Folders)"))
    }

    fn on_life(&mut self, msg: &Value) {
        if msg.get("returnValue") == Some(&Value::Bool(false)) {
            let why = bus::refusal(msg);
            say!("bus: SAM's life events refused or ended: {why}");
            if self.on(Part::LgHome) {
                // As lumen-home did: five looks a minute apart.
                self.at(Instant::now(), Timer::LgFallback(0));
            }
            self.at(Instant::now() + RESUBSCRIBE, Timer::Resubscribe(SUB_LIFE));
            return;
        }
        let Some(event) = bus::life_event(msg) else {
            return;
        };
        let now = Instant::now();
        if event.app == APP_ID || event.app == LG_HOME {
            say!(
                "sam: {} {}{}",
                event.app,
                event.event,
                if event.home_key { " (homeKey)" } else { "" }
            );
        }
        if self.on(Part::LgHome) && lg_home::wants_look(&event) {
            self.at_most(now + lg_home::GRACE, Timer::LgLook);
        }
        let ask = self.keeper.on_event(&event, now);
        match ask {
            Ask::BootLaunch if self.on(Part::Shell) => {
                self.timers.retain(|_, t| *t != Timer::ShellBoot);
                self.at(now, Timer::ShellBoot);
            }
            Ask::RestartAt(when) if self.on(Part::Shell) => {
                self.note(
                    "shell",
                    "shell: closed; starting it again in 5 s".to_owned(),
                );
                // One restart, however many events one close makes (SAM
                // says both `stop` and `close`).
                self.timers.retain(|_, t| *t != Timer::ShellRestart);
                self.at(when, Timer::ShellRestart);
            }
            Ask::Relaunched { home_key } => {
                self.conn.send_current(&Reply::Relaunch { home_key });
            }
            _ => {}
        }
        if event.app == APP_ID && event.event == "launch" && self.conf.on(Part::Link) {
            match &self.link {
                Some(link) if link.socket.still_there(&self.root) => {}
                Some(_) => {
                    say!("link: the jail changed; making the socket again");
                    self.start_link();
                }
                // The last try failed (the jail not there yet, or not as
                // it must be): each launch tries again.
                None => {
                    say!("link: no socket; trying again as the shell launches");
                    self.start_link();
                }
            }
        }
    }

    fn on_sender(&mut self, i: usize, msg: &Value) {
        let Some(sender) = SENDERS.get(i) else {
            return;
        };
        if msg.get("returnValue") == Some(&Value::Bool(false)) {
            say!(
                "senders: the hub refused to report {}: {}",
                sender.service,
                bus::refusal(msg)
            );
            return;
        }
        if msg.get("connected") != Some(&Value::Bool(true)) {
            return;
        }
        say!("senders: {} connected", sender.service);
        if !senders::held(sender, self.sys.as_ref()) {
            if self.remounts >= MAX_REMOUNTS {
                self.note(
                    "senders",
                    format!(
                        "senders: {}: the stand-in's mount went again; left alone",
                        sender.name
                    ),
                );
                return;
            }
            self.remounts += 1;
            self.note(
                "senders",
                format!(
                    "senders: {}: the stand-in's mount was gone; mounting it again",
                    sender.name
                ),
            );
            match senders::hold(sender, self.sys.as_ref()) {
                Ok(lines) => lines.into_iter().for_each(|l| self.note("senders", l)),
                Err(e) => self.note("senders", format!("senders: {e}")),
            }
        } else if let Ok(lines) = senders::stop_originals(sender, self.sys.as_ref(), false) {
            lines.into_iter().for_each(|l| self.note("senders", l));
        }
        self.at(
            Instant::now() + Duration::from_secs(2),
            Timer::SenderKill(i),
        );
    }

    fn on_link(&mut self, event: LinkEvent) {
        match event {
            LinkEvent::Up(id) => {
                say!("link: the shell connected");
                if let Some(link) = &mut self.link {
                    link.hello = None;
                    link.requests.clear();
                }
                // The old connection's requests go unanswered; a copy or a
                // read under way answers the new one's.
                self.icons_waiting.clear();
                self.privacy_waiting.clear();
                let _ = id;
            }
            LinkEvent::Down(_, why) => say!("link: the connection ended: {why}"),
            LinkEvent::Request(id, req) => self.on_request(id, req),
        }
    }

    fn refuse(&self, id: u64, why: Refusal) {
        self.conn.send(id, &Reply::Error(why));
        self.conn.drop_conn(id);
        say!("link: refused the shell's request ({why:?}); connection closed");
    }

    fn on_request(&mut self, id: u64, req: Request) {
        let Some(link) = &mut self.link else {
            return;
        };
        let now = Instant::now();
        link.requests
            .retain(|t| now.duration_since(*t) < Duration::from_secs(10));
        link.requests.push(now);
        if link.requests.len() > MAX_REQUESTS {
            self.refuse(id, Refusal::TooFast);
            return;
        }
        let greeted = link.hello == Some(id);
        match req {
            Request::Hello { version } if version == VERSION => {
                link.hello = Some(id);
                self.conn.send(id, &Reply::Hello { version: VERSION });
            }
            Request::Hello { .. } => self.refuse(id, Refusal::Version),
            _ if !greeted => self.refuse(id, Refusal::Unknown),
            Request::Status => self.ask_status(id, now),
            Request::Icons => self.ask_icons(id, now),
            Request::ScreenOff => {
                let answer = self.screen_off(now);
                self.conn.send(id, &Reply::ScreenOff(answer));
            }
            Request::Leaving => {
                self.keeper.leaving(now);
                self.conn.send(id, &Reply::Leaving);
            }
        }
    }

    /// Decision 16's Screen Off, asked by the shell after two hours of its
    /// screensaver: only while Lumen is in front, once a minute at most.
    fn screen_off(&mut self, now: Instant) -> ScreenOff {
        if !self.on(Part::ScreenOff) {
            return ScreenOff::Off;
        }
        if self
            .screen_last
            .is_some_and(|t| now.duration_since(t) < SCREEN_OFF_GAP)
        {
            return ScreenOff::Refused;
        }
        let Some(bus) = self.bus.clone() else {
            return ScreenOff::Failed;
        };
        match bus::foreground(bus.as_ref()) {
            Ok(Some(app)) if app == APP_ID => {}
            _ => {
                self.note(
                    "screen-off",
                    "screen-off: refused, Lumen is not in front".to_owned(),
                );
                return ScreenOff::Refused;
            }
        }
        self.screen_last = Some(now);
        let (uri, payload) = bus::screen_off();
        match bus::checked(bus.as_ref(), uri, &payload) {
            Ok(_) => {
                self.note(
                    "screen-off",
                    "screen-off: LG's Screen Off, at the shell's request".to_owned(),
                );
                ScreenOff::Done
            }
            Err(e) => {
                self.note("screen-off", format!("screen-off: FAILED: {e}"));
                ScreenOff::Failed
            }
        }
    }

    fn on_timer(&mut self, timer: Timer) {
        let now = Instant::now();
        match timer {
            Timer::S1Round => {
                for line in s1::stop_jobs(self.runner.as_ref()) {
                    self.note("s1", format!("s1: {line}"));
                }
                self.at(now + s1::next_round(self.started.elapsed()), Timer::S1Round);
            }
            Timer::PortsRound => self.ports_round(),
            Timer::LgLook | Timer::LgFallback(_) => {
                let Some(bus) = self.bus.clone() else {
                    return;
                };
                let (lines, next) = self.lg.look(bus.as_ref(), now);
                for line in lines {
                    self.note("lg-home", line);
                }
                match next {
                    Next::Nothing => {}
                    Next::LookAt(when) => self.at_most(when, Timer::LgLook),
                    Next::VerifyAt(when, pid) => self.at(when, Timer::LgVerify(pid)),
                }
                if let Timer::LgFallback(n) = timer
                    && n < 4
                {
                    self.at(now + Duration::from_secs(60), Timer::LgFallback(n + 1));
                }
            }
            Timer::LgVerify(pid) => {
                if let Some(bus) = self.bus.clone() {
                    let line = lg_home::verify(bus.as_ref(), pid.as_deref());
                    self.note("lg-home", line);
                }
            }
            Timer::ShellBoot | Timer::ShellRestart => {
                let restart = timer == Timer::ShellRestart;
                if !restart && self.keeper.started {
                    return;
                }
                // A tool launched it again meanwhile: a second launch would
                // be a relaunch, which shows a hidden shell.
                if restart && self.keeper.running() {
                    return;
                }
                // A tool closed it on purpose (an install, a bench run):
                // look again when its hold ends.
                if let Some(left) = shell_hold(&self.root) {
                    self.note(
                        "shell",
                        format!(
                            "shell: a tool holds it closed for {} s more; looking again then",
                            left.as_secs()
                        ),
                    );
                    self.timers.retain(|_, t| *t != timer);
                    self.at(now + left + Duration::from_secs(1), timer);
                    return;
                }
                if let Some(bus) = self.bus.clone() {
                    // The retry asks SAM first: the shell may run after all.
                    if !restart && let Some(line) = self.keeper.skip_retry(bus.as_ref()) {
                        self.note("shell", line);
                        return;
                    }
                    let mut line = self.keeper.launch(bus.as_ref(), now, restart);
                    // No event follows a boot start SAM refused: once more.
                    if !restart && let Some(wait) = self.keeper.boot_retry() {
                        line.push_str(&format!("; trying once more in {} s", wait.as_secs()));
                        self.at(now + wait, Timer::ShellBoot);
                    }
                    self.note("shell", line);
                }
            }
            Timer::ModesWalk => self.walk_modes(),
            Timer::SenderKill(i) => {
                if let Some(sender) = SENDERS.get(i)
                    && let Ok(lines) = senders::stop_originals(sender, self.sys.as_ref(), true)
                {
                    lines.into_iter().for_each(|l| self.note("senders", l));
                }
            }
            Timer::BusRetry => self.start_bus(),
            Timer::Resubscribe(id) => self.subscribe(id),
            Timer::IconsAuto => {
                if self.icons_wanted && self.on(Part::Icons) {
                    self.start_icons(None);
                }
                self.auto_icons();
            }
        }
    }

    fn on_modes_dirty(&mut self) {
        if !self.on(Part::Modes) {
            return;
        }
        let now = Instant::now();
        let first = *self.modes_first_dirty.get_or_insert(now);
        let when = (now + MODES_QUIET).min(first + MODES_MAX_DELAY);
        self.timers.retain(|_, t| *t != Timer::ModesWalk);
        self.at(when, Timer::ModesWalk);
    }

    /// The kill switch: stand-ins, port rules and socket away, then out.
    fn kill_switch(&mut self) -> ! {
        say!(
            "kill switch: {KILL_DIR}/{KILL_NAME} exists; taking lumend's RAM changes away and stopping"
        );
        if self.on(Part::Senders) {
            for sender in SENDERS
                .iter()
                .filter(|s| self.conf.senders.contains(s.name))
            {
                for line in senders::release(sender, self.sys.as_ref()) {
                    say!("{line}");
                }
            }
        }
        self.ports_out();
        // `lumend status` reads this after: no stale "in place".
        self.write_status();
        if self.link.is_some() {
            match link::remove(&self.root) {
                Ok(lines) => lines.iter().for_each(|l| say!("{l}")),
                Err(e) => say!("link: {e}"),
            }
        }
        say!("kill switch: lumend stopped; what S1 stopped stays so until the next boot");
        crate::log::close();
        std::process::exit(0)
    }

    fn run(mut self, rx: &Receiver<Event>) -> ! {
        self.start();
        loop {
            let next = self
                .timers
                .keys()
                .next()
                .map(|(t, _)| t.saturating_duration_since(Instant::now()));
            // Without inotify the kill switch is looked at every second.
            let wait = match (next, self.inotify.is_none()) {
                (Some(wait), true) => Some(wait.min(Duration::from_secs(1))),
                (None, true) => Some(Duration::from_secs(1)),
                (next, false) => next,
            };
            let event = match wait {
                Some(wait) => match rx.recv_timeout(wait) {
                    Ok(event) => Some(event),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => Some(Event::Stop("a lost channel")),
                },
                None => Some(rx.recv().unwrap_or(Event::Stop("a lost channel"))),
            };
            match event {
                None => {
                    if let Some(key) = self.timers.keys().next().copied()
                        && key.0 <= Instant::now()
                        && let Some(timer) = self.timers.remove(&key)
                    {
                        self.on_timer(timer);
                    }
                }
                Some(Event::Stop(signal)) => {
                    let out = self.ports_out();
                    say!("{}", self.stop_line(signal, out));
                    self.write_status();
                    crate::log::close();
                    std::process::exit(0);
                }
                Some(Event::KillSwitch) => self.kill_switch(),
                Some(Event::ModesDirty) => self.on_modes_dirty(),
                Some(Event::Luna(SUB_LIFE, Ok(msg))) => self.on_life(&msg),
                Some(Event::Luna(id, Ok(msg))) if id >= SUB_SENDER => {
                    self.on_sender((id - SUB_SENDER) as usize, &msg);
                }
                Some(Event::Luna(id, Err(e))) => {
                    say!("bus: subscription {id} failed: {e}");
                    self.at(Instant::now() + RESUBSCRIBE, Timer::Resubscribe(id));
                }
                Some(Event::Luna(..)) => {}
                Some(Event::Link(e)) => self.on_link(e),
                Some(Event::IconsDone(result)) => self.finish_icons(result),
                Some(Event::PrivacyDone(privacy)) => self.finish_privacy(privacy),
            }
            if kill_switch(&self.root) {
                self.kill_switch();
            }
        }
    }
}

/// Starts the thread that turns inotify events into `ModesDirty` and
/// `KillSwitch`, and watches the kill switch's folder.
fn start_inotify(
    root: &Root,
    tx: Sender<Event>,
    kill_wd: Arc<AtomicI32>,
) -> Result<Arc<Inotify>, String> {
    let ino = Arc::new(Inotify::new().map_err(|e| format!("inotify: {e}"))?);
    let prefs = Dir::open_path(&root.path(KILL_DIR)).map_err(|e| format!("{KILL_DIR}: {e}"))?;
    let wd = ino
        .add(
            &prefs.proc_path(),
            inotify::IN_CREATE | inotify::IN_MOVED_TO | inotify::IN_ONLYDIR,
        )
        .map_err(|e| format!("watching {KILL_DIR}: {e}"))?;
    kill_wd.store(wd, Ordering::SeqCst);
    let reader = Arc::clone(&ino);
    std::thread::Builder::new()
        .name("inotify".to_owned())
        .stack_size(64 << 10)
        .spawn(move || {
            loop {
                let Ok(events) = reader.read() else {
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                };
                let kill = kill_wd.load(Ordering::SeqCst);
                let mut dirty = false;
                for e in events {
                    if e.wd == kill {
                        if e.name.as_deref() == Some(OsStr::new(KILL_NAME))
                            && tx.send(Event::KillSwitch).is_err()
                        {
                            return;
                        }
                    } else {
                        dirty = true;
                    }
                }
                if dirty && tx.send(Event::ModesDirty).is_err() {
                    return;
                }
            }
        })
        .map_err(|e| format!("no inotify thread: {e}"))?;
    Ok(ino)
}

/// `lumend run`: everything above. `ready` is called once the parts that
/// need no bus have started, so `lumend start` can return.
pub fn run(root: Root, ready: impl FnOnce()) -> Result<std::convert::Infallible, String> {
    crate::sys::os::block_stop_signals().map_err(|e| format!("signals: {e}"))?;
    if kill_switch(&root) {
        return Err(format!(
            "the kill switch {KILL_DIR}/{KILL_NAME} exists; nothing started"
        ));
    }
    let Some(lock) = lock(&root, true)? else {
        return Err("lumend runs already".to_owned());
    };
    let (conf, warnings) = Conf::load(&root)?;
    say!(
        "lumend {} (pid {}): {}",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        conf.describe()
    );
    for w in warnings {
        say!("lumend.conf: {w}");
    }
    let (tx, rx) = mpsc::channel();
    let signals = tx.clone();
    std::thread::Builder::new()
        .name("signals".to_owned())
        .stack_size(32 << 10)
        .spawn(move || {
            let _ = signals.send(Event::Stop(crate::sys::os::wait_stop_signal()));
        })
        .map_err(|e| format!("no signal thread: {e}"))?;
    let mut daemon = Daemon::new(root.clone(), conf, tx.clone(), lock);
    match start_inotify(&root, tx, Arc::clone(&daemon.kill_wd)) {
        Ok(ino) => daemon.inotify = Some(ino),
        Err(e) => {
            say!("inotify: {e}; the kill switch is checked after each event instead");
            if daemon.conf.on(Part::Modes) {
                daemon.fail(Part::Modes, "no inotify".to_owned());
            }
        }
    }
    ready();
    daemon.run(&rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::fake::FakeBus;
    use crate::keeper::BOOT_RETRY;
    use crate::paths::{DEV_APPS, HOLD_NAME, JAILS};
    use crate::run::fake::FakeRunner;
    use lumend_proto::{Guard, GuardMode};
    use serde_json::json;
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;

    const HDMI: &str = "com.webos.app.hdmi3";

    /// A daemon with the shell part alone on, its root a scratch folder and
    /// SAM a fake that says what runs and what is in front. The boot start's
    /// wiring as `run` drives it: `bus_up`, then each timer as its time
    /// comes, and SAM's life events. Nothing reaches a bus or the TV.
    struct Rig {
        d: Daemon,
        bus: Arc<FakeBus>,
        base: PathBuf,
        _rx: Receiver<Event>,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    const SECOND: Duration = Duration::from_secs(1);

    /// A daemon on a scratch tree holding Lumen's folder as an install
    /// leaves it (no icon copy), with the parts named switched on, a fake
    /// bus and a fake runner. Nothing starts until a test calls it.
    struct Tv {
        base: PathBuf,
        d: Daemon,
        rx: Receiver<Event>,
        bus: Arc<FakeBus>,
        runner: Arc<FakeRunner>,
    }

    impl Tv {
        fn new(parts: &[Part]) -> Self {
            let base = crate::fsat::scratch("daemon");
            let root = Root::at(&base);
            let app = root.path(&format!("{DEV_APPS}/usr/palm/applications/{APP_ID}"));
            std::fs::create_dir_all(&app).unwrap();
            for d in ["usr", "usr/palm", "usr/palm/applications"] {
                let p = root.path(&format!("{DEV_APPS}/{d}"));
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(app.join("appinfo.json"), "{}").unwrap();
            // Root's own folder: the copy's lock and the status file.
            std::fs::create_dir_all(root.path(DIR)).unwrap();
            std::fs::set_permissions(root.path(DIR), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            let mut conf = Conf::default();
            for part in parts {
                conf.set(*part, true);
            }
            let lock = File::create(base.join("lock")).unwrap();
            let (tx, rx) = mpsc::channel();
            let mut d = Daemon::new(root, conf, tx, lock);
            for part in parts {
                d.parts.set(*part, State::On);
            }
            let bus = Arc::new(FakeBus::default());
            bus.reply(
                bus::LAUNCH_POINTS,
                Ok(json!({"returnValue": true, "launchPoints": []})),
            );
            d.bus = Some(Arc::clone(&bus) as Arc<dyn Bus>);
            let runner = Arc::new(FakeRunner::default());
            d.runner = Arc::clone(&runner) as Arc<dyn Runner>;
            Self {
                base,
                d,
                rx,
                bus,
                runner,
            }
        }

        fn app(&self) -> PathBuf {
            self.d
                .root
                .path(&format!("{DEV_APPS}/usr/palm/applications/{APP_ID}"))
        }

        /// The shell's end of a connection lumend knows as `id`.
        fn shell(&self, id: u64) -> BufReader<UnixStream> {
            let (ours, theirs) = UnixStream::pair().unwrap();
            theirs.set_read_timeout(Some(5 * SECOND)).unwrap();
            self.d.conn.replace(id, ours);
            BufReader::new(theirs)
        }

        /// The worker's event, handled as the daemon's loop handles it.
        fn worker_done(&mut self) {
            match self.rx.recv_timeout(10 * SECOND) {
                Ok(Event::IconsDone(result)) => self.d.finish_icons(result),
                Ok(Event::PrivacyDone(privacy)) => self.d.finish_privacy(privacy),
                other => panic!("no worker event: {other:?}"),
            }
        }

        fn copies(&self) -> usize {
            self.bus.calls_to(bus::LAUNCH_POINTS).len()
        }

        fn timer(&self, timer: &Timer) -> Option<Instant> {
            self.d
                .timers
                .iter()
                .find(|(_, t)| *t == timer)
                .map(|((at, _), _)| *at)
        }

        /// `timer` fired now, taken off the list first as the loop does.
        fn fire(&mut self, timer: Timer) {
            self.d.timers.retain(|_, t| *t != timer);
            self.d.on_timer(timer);
        }

        /// The last copy started and ended `d` ago.
        fn copied_ago(&mut self, d: Duration) {
            self.d.icons_started = Some(ago(d));
            if let Some((_, answer)) = self.d.icons_last {
                self.d.icons_last = Some((ago(d), answer));
            }
            if self.d.icons_auto.last.is_some() {
                self.d.icons_auto.last = Some(ago(d));
            }
        }

        /// The link made, with the shell's connection `id` greeted.
        fn greeted(&mut self, id: u64) -> BufReader<UnixStream> {
            let socket = crate::link::JailSocket::at(&self.base.join("s.sock"));
            self.d.link = Some(Link {
                socket,
                stop: Arc::new(AtomicBool::new(false)),
                hello: None,
                requests: Vec::new(),
            });
            let mut shell = self.shell(id);
            self.d
                .on_link(LinkEvent::Request(id, Request::Hello { version: VERSION }));
            assert_eq!(line(&mut shell), Reply::Hello { version: VERSION }.line());
            shell
        }

        /// Another copy holds the lock, until this is dropped, the file
        /// first; no program starts meanwhile (run.rs, `forks`).
        fn hold_lock(&self) -> (File, crate::run::forks::Locking) {
            let forks = crate::run::forks::locking();
            let file = File::create(
                self.d
                    .root
                    .path(&format!("{DIR}/{}", crate::paths::ICONS_LOCK_NAME)),
            )
            .unwrap();
            file.try_lock().unwrap();
            (file, forks)
        }
    }

    impl Drop for Tv {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn rig(tag: &str, running: &[&str], front: &str) -> Rig {
        let base = crate::fsat::scratch(tag);
        let root = Root::at(&base);
        let dir = root.path(DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let lock = File::create(dir.join(LOCK_NAME)).unwrap();
        let mut conf = Conf::default();
        conf.set(Part::Shell, true);
        let (tx, rx) = mpsc::channel();
        let mut d = Daemon::new(root, conf, tx, lock);
        d.parts.set(Part::Shell, State::On);
        let bus = Arc::new(FakeBus::default());
        let list: Vec<_> = running
            .iter()
            .map(|id| json!({"id": id, "processid": "900"}))
            .collect();
        bus.reply(
            bus::RUNNING,
            Ok(json!({"returnValue": true, "running": list})),
        );
        bus.reply(
            bus::FOREGROUND,
            Ok(json!({"returnValue": true, "appId": front})),
        );
        d.bus = Some(Arc::clone(&bus) as Arc<dyn Bus>);
        Rig {
            d,
            bus,
            base,
            _rx: rx,
        }
    }

    impl Rig {
        /// The next timer, as if its time had come.
        fn fire(&mut self) -> Option<Timer> {
            let key = *self.d.timers.keys().next()?;
            let timer = self.d.timers.remove(&key)?;
            self.d.on_timer(timer.clone());
            Some(timer)
        }

        /// When the boot starts are due.
        fn boot_timers(&self) -> Vec<Instant> {
            self.d
                .timers
                .iter()
                .filter(|(_, t)| **t == Timer::ShellBoot)
                .map(|((at, _), _)| *at)
                .collect()
        }

        fn launches(&self) -> usize {
            self.bus.calls_to(bus::LAUNCH).len()
        }

        /// The shell's last line, as the status file keeps it.
        fn last_shell(&self) -> String {
            self.d.last.get("shell").cloned().unwrap_or_default()
        }

        fn life(&mut self, app: &str, event: &str) {
            self.d
                .on_life(&json!({"returnValue": true, "appId": app, "event": event}));
        }

        fn hold_path(&self) -> PathBuf {
            self.d.root.path(DIR).join(HOLD_NAME)
        }

        /// A tool's hold on the shell for `secs` more seconds.
        fn hold(&self, secs: u64) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            std::fs::write(self.hold_path(), format!("{}\n", now + secs)).unwrap();
            std::fs::set_permissions(self.hold_path(), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
    }

    #[test]
    fn a_tools_hold_is_kept_from_bus_up_to_the_launch() {
        let mut r = rig("boot-hold", &[HDMI], HDMI);
        r.bus.reply(bus::LAUNCH, Ok(json!({"returnValue": true})));
        r.hold(60);
        let before = Instant::now();
        r.d.bus_up();
        assert!(r.bus.subs.lock().unwrap().iter().any(|s| s.0 == SUB_LIFE));
        assert_eq!(
            r.last_shell(),
            "shell: an HDMI input is in front already; starting the shell hidden behind it"
        );
        let due = r.boot_timers();
        assert_eq!(due.len(), 1);
        assert!(due[0] <= Instant::now(), "due at once");
        // Due, but a tool holds the shell closed: looked at again after it.
        assert_eq!(r.fire(), Some(Timer::ShellBoot));
        assert_eq!(r.launches(), 0);
        assert!(
            r.last_shell()
                .starts_with("shell: a tool holds it closed for "),
            "{}",
            r.last_shell()
        );
        let due = r.boot_timers();
        assert_eq!(due.len(), 1);
        assert!(due[0] >= before + Duration::from_secs(59));
        // The hold gone, the start: hidden, once.
        std::fs::remove_file(r.hold_path()).unwrap();
        assert_eq!(r.fire(), Some(Timer::ShellBoot));
        assert_eq!(
            r.bus.calls_to(bus::LAUNCH),
            [json!({"id": APP_ID, "params": {"hidden": true, "platform": "wayland"}})]
        );
        assert_eq!(r.last_shell(), "shell: started after boot, hidden");
        assert!(r.d.timers.is_empty());
        let status = std::fs::read_to_string(r.d.root.path(DIR).join(STATUS_NAME)).unwrap();
        assert!(
            status.contains("last shell shell: started after boot, hidden\n"),
            "{status}"
        );
    }

    #[test]
    fn the_first_app_after_a_start_at_bus_up_launches_nothing_more() {
        // Its event before the start is due: still one start.
        let mut r = rig("boot-once", &[HDMI], HDMI);
        r.bus.reply(bus::LAUNCH, Ok(json!({"returnValue": true})));
        r.d.bus_up();
        r.life(HDMI, "foreground");
        assert_eq!(r.boot_timers().len(), 1);
        while r.fire().is_some() {}
        assert_eq!(r.launches(), 1);
        // SAM's own events for that launch, then other apps: nothing more.
        r.life(APP_ID, "launch");
        r.life(APP_ID, "foreground");
        r.life("netflix", "foreground");
        assert!(r.d.timers.is_empty());
        assert_eq!(r.launches(), 1);

        // Its event after the start: nothing.
        let mut r = rig("boot-once-after", &[HDMI], HDMI);
        r.bus.reply(bus::LAUNCH, Ok(json!({"returnValue": true})));
        r.d.bus_up();
        assert_eq!(r.fire(), Some(Timer::ShellBoot));
        r.life(HDMI, "foreground");
        assert!(r.d.timers.is_empty());
        assert_eq!(r.launches(), 1);
    }

    #[test]
    fn a_shell_that_runs_is_left_alone_and_an_app_in_front_starts_it() {
        // lumend started again while the shell ran hidden.
        let mut r = rig("boot-running", &[HDMI, APP_ID], HDMI);
        r.d.bus_up();
        assert_eq!(r.last_shell(), "shell: runs already; no start after boot");
        assert!(r.boot_timers().is_empty());
        r.life(HDMI, "foreground");
        assert!(r.d.timers.is_empty());
        assert_eq!(r.launches(), 0);
        assert_eq!(r.bus.uris(), [bus::RUNNING]);

        // The same app in front, the shell not running: started now.
        let mut r = rig("boot-now", &[HDMI], HDMI);
        r.bus.reply(bus::LAUNCH, Ok(json!({"returnValue": true})));
        r.d.bus_up();
        assert_eq!(r.boot_timers().len(), 1);
        assert_eq!(r.fire(), Some(Timer::ShellBoot));
        assert_eq!(r.launches(), 1);
        assert_eq!(r.bus.uris(), [bus::RUNNING, bus::FOREGROUND, bus::LAUNCH]);
    }

    fn refused() -> Value {
        json!({"returnValue": false, "errorCode": -101, "errorText": "Failed to launch"})
    }

    #[test]
    fn a_refused_boot_start_is_tried_once_more_30_s_later() {
        let refused = refused();
        let mut r = rig("boot-retry", &[HDMI], HDMI);
        r.bus.reply(bus::LAUNCH, Ok(refused.clone()));
        r.bus.reply(bus::LAUNCH, Ok(json!({"returnValue": true})));
        r.d.bus_up();
        let before = Instant::now();
        assert_eq!(r.fire(), Some(Timer::ShellBoot));
        assert_eq!(r.launches(), 1);
        let line = r.last_shell();
        assert_eq!(
            line,
            "shell: FAILED to start: Failed to launch -101; trying once more in 30 s"
        );
        let due = r.boot_timers();
        assert_eq!(due.len(), 1);
        assert!(due[0] >= before + BOOT_RETRY);
        // The first app's event in the wait spends nothing: the retry keeps
        // its 30 s.
        r.life(HDMI, "foreground");
        assert_eq!(r.boot_timers(), due);
        assert_eq!(r.launches(), 1);
        // Due: SAM's list first (the shell is not in it), then the launch.
        assert_eq!(r.fire(), Some(Timer::ShellBoot));
        assert_eq!(r.launches(), 2);
        assert_eq!(r.last_shell(), "shell: started after boot, hidden");
        assert!(r.d.timers.is_empty());
        assert_eq!(
            r.bus.uris(),
            [
                bus::RUNNING,
                bus::FOREGROUND,
                bus::LAUNCH,
                bus::RUNNING,
                bus::LAUNCH
            ]
        );

        // Refused twice: the retry was the last.
        let mut r = rig("boot-retry-twice", &[HDMI], HDMI);
        r.bus.reply(bus::LAUNCH, Ok(refused));
        r.d.bus_up();
        while r.fire().is_some() {}
        assert_eq!(r.launches(), 2);
        let line = r.last_shell();
        assert!(
            line.starts_with("shell: FAILED to start: ") && !line.contains("once more"),
            "{line}"
        );
        r.life(HDMI, "foreground");
        assert!(r.d.timers.is_empty());
        assert_eq!(r.launches(), 2);
    }

    #[test]
    fn a_boot_start_with_no_answer_is_not_tried_again() {
        // SAM answered too late but started the shell hidden, and its life
        // events are not coming (a subscription that failed, or the gap
        // before a resubscribe): a second launch would show the shell over
        // the input in front. So nothing launches it again.
        let mut r = rig("boot-timeout", &[HDMI], HDMI);
        r.bus
            .reply(bus::LAUNCH, Err("no reply in 5000 ms".to_owned()));
        r.d.bus_up();
        assert_eq!(r.fire(), Some(Timer::ShellBoot));
        assert_eq!(
            r.last_shell(),
            "shell: FAILED to start: no reply in 5000 ms; not tried again, as it may run"
        );
        assert!(r.d.timers.is_empty());
        r.life(HDMI, "foreground");
        r.life("netflix", "foreground");
        assert!(r.d.timers.is_empty());
        assert_eq!(r.launches(), 1);
    }

    #[test]
    fn a_shell_that_started_in_the_retrys_wait_is_not_launched_again() {
        let mut r = rig("boot-retry-runs", &[HDMI], HDMI);
        // SAM's list at bus up, then once the retry is due.
        r.bus.reply(
            bus::RUNNING,
            Ok(json!({"returnValue": true, "running": [{"id": HDMI}, {"id": APP_ID}]})),
        );
        r.bus.reply(bus::LAUNCH, Ok(refused()));
        r.d.bus_up();
        assert_eq!(r.fire(), Some(Timer::ShellBoot));
        assert_eq!(r.fire(), Some(Timer::ShellBoot));
        assert_eq!(r.launches(), 1);
        assert_eq!(r.last_shell(), "shell: runs after all; not started again");
        assert!(r.d.timers.is_empty());
        assert!(r.d.keeper.running());
        r.life("netflix", "foreground");
        assert!(r.d.timers.is_empty());
        assert_eq!(r.launches(), 1);
    }

    fn line(shell: &mut BufReader<UnixStream>) -> String {
        let mut line = String::new();
        shell.read_line(&mut line).unwrap();
        line
    }

    fn ago(d: Duration) -> Instant {
        Instant::now().checked_sub(d).unwrap()
    }

    #[test]
    fn the_walks_copies_are_paced_and_back_off_while_they_fail() {
        let t0 = Instant::now();
        let mut auto = AutoIcons::default();
        assert_eq!(auto.may_start(t0), Ok(()), "the first at once");
        auto.started(t0);
        assert_eq!(auto.may_start(t0 + 9 * SECOND), Err(t0 + 10 * SECOND));
        assert_eq!(auto.may_start(t0 + 10 * SECOND), Ok(()));
        auto.ended(false);
        assert_eq!(auto.may_start(t0 + 59 * SECOND), Err(t0 + 60 * SECOND));
        auto.ended(false);
        assert_eq!(auto.gap(), 120 * SECOND);
        auto.ended(false);
        assert_eq!(auto.gap(), 240 * SECOND);
        for _ in 0..100 {
            auto.ended(false);
        }
        assert_eq!(auto.gap(), AutoIcons::MAX_BACKOFF);
        auto.fails = u32::MAX;
        auto.ended(false);
        assert_eq!(auto.gap(), AutoIcons::MAX_BACKOFF, "no overflow");
        auto.found();
        assert_eq!(auto.gap(), AutoIcons::MIN_GAP);
        auto.ended(false);
        auto.ended(true);
        assert_eq!(auto.gap(), AutoIcons::MIN_GAP);
    }

    #[test]
    fn the_walk_copies_the_icons_when_an_install_left_none_and_only_then() {
        let mut tv = Tv::new(&[Part::Icons, Part::Modes]);
        tv.d.walk_modes();
        assert!(tv.d.icons_busy && tv.d.icons_auto_running);
        tv.worker_done();
        assert_eq!(icons::has_copy(&tv.d.root), Ok(true));
        assert_eq!(tv.copies(), 1);
        assert!(tv.d.last["icons"].starts_with("icons: changed"));
        // The copy changed Lumen's folder, which wakes the walk: a copy is
        // there, so nothing more.
        tv.d.walk_modes();
        assert!(!tv.d.icons_busy);
        assert_eq!(tv.copies(), 1);
        assert_eq!(tv.timer(&Timer::IconsAuto), None);
        // An install takes the copy away moments later: the walk copies
        // again once ten seconds have passed since the last.
        std::fs::remove_dir_all(tv.app().join(icons::OUT)).unwrap();
        tv.d.walk_modes();
        assert!(!tv.d.icons_busy);
        let at = tv.timer(&Timer::IconsAuto).expect("a copy later");
        assert!(at <= Instant::now() + AutoIcons::MIN_GAP);
        tv.copied_ago(11 * SECOND);
        tv.fire(Timer::IconsAuto);
        assert!(tv.d.icons_busy);
        tv.worker_done();
        assert_eq!(tv.copies(), 2);
        assert_eq!(icons::has_copy(&tv.d.root), Ok(true));
    }

    #[test]
    fn the_walk_starts_no_copy_with_icons_off_without_a_bus_or_beside_one_under_way() {
        let mut tv = Tv::new(&[Part::Modes]);
        tv.d.walk_modes();
        assert!(!tv.d.icons_busy);
        let mut tv = Tv::new(&[Part::Icons, Part::Modes]);
        tv.d.bus = None;
        tv.d.walk_modes();
        assert!(!tv.d.icons_busy);
        assert_eq!(tv.timer(&Timer::IconsAuto), None);
        // One under way (the bus's, at boot): the walk looks again when it
        // ends, and finds the copy it made.
        let mut tv = Tv::new(&[Part::Icons, Part::Modes]);
        tv.d.start_icons(None);
        tv.d.walk_modes();
        assert!(tv.d.icons_again && !tv.d.icons_auto_running);
        tv.worker_done();
        assert!(!tv.d.icons_busy && !tv.d.icons_again);
        assert_eq!(tv.copies(), 1);
    }

    #[test]
    fn a_copy_the_walk_cant_make_is_tried_again_less_and_less_often() {
        let mut tv = Tv::new(&[Part::Icons, Part::Modes]);
        tv.bus.replies.lock().unwrap().clear();
        tv.bus
            .reply(bus::LAUNCH_POINTS, Ok(json!({"returnValue": false})));
        tv.d.walk_modes();
        tv.worker_done();
        assert_eq!(tv.d.icons_auto.fails, 1);
        assert!(tv.d.last["icons"].contains("FAILED (Luna)"));
        let at = tv.timer(&Timer::IconsAuto).expect("tried again later");
        assert!(at > Instant::now() + 50 * SECOND && at <= Instant::now() + 60 * SECOND);
        // Walks meanwhile change nothing.
        tv.d.walk_modes();
        assert!(!tv.d.icons_busy);
        assert_eq!(tv.timer(&Timer::IconsAuto), Some(at));
        // The next one fails too: twice as long.
        tv.copied_ago(61 * SECOND);
        tv.fire(Timer::IconsAuto);
        tv.worker_done();
        assert_eq!(tv.d.icons_auto.fails, 2);
        let at = tv.timer(&Timer::IconsAuto).unwrap();
        assert!(at > Instant::now() + 110 * SECOND);
        assert_eq!(tv.copies(), 2);
    }

    #[test]
    fn the_shells_icons_starts_one_copy_in_a_while_and_shares_one_under_way() {
        let mut tv = Tv::new(&[Part::Icons]);
        let mut shell = tv.shell(7);
        let now = Instant::now();
        tv.d.ask_icons(7, now);
        assert!(tv.d.icons_busy);
        tv.d.ask_icons(7, now);
        tv.worker_done();
        let made = Reply::Icons(Icons::Changed {
            copied: 0,
            refused: 0,
        })
        .line();
        assert_eq!(line(&mut shell), made);
        assert_eq!(line(&mut shell), made);
        assert_eq!(tv.copies(), 1);
        // Inside the pace: the last answer again, and no copy.
        tv.d.ask_icons(7, Instant::now());
        assert_eq!(line(&mut shell), made);
        assert!(!tv.d.icons_busy);
        // Past it, the copy that worked is still there: recent.
        tv.copied_ago(ICONS_PACE + SECOND);
        tv.d.ask_icons(7, Instant::now());
        assert_eq!(line(&mut shell), Reply::Icons(Icons::Recent).line());
        assert!(!tv.d.icons_busy);
        // Once the gap has passed: a copy.
        tv.copied_ago(ICONS_ASK_GAP + SECOND);
        tv.d.ask_icons(7, Instant::now());
        tv.worker_done();
        assert_eq!(line(&mut shell), Reply::Icons(Icons::Unchanged).line());
        assert_eq!(tv.copies(), 2);
    }

    #[test]
    fn recent_is_only_a_copy_that_worked_and_is_still_in_lumens_folder() {
        let mut tv = Tv::new(&[Part::Icons]);
        let mut shell = tv.shell(7);
        // A copy that failed: asks hear it again for ICONS_ASK_GAP, and
        // start none; the next after copies again.
        tv.bus.replies.lock().unwrap().clear();
        tv.bus
            .reply(bus::LAUNCH_POINTS, Ok(json!({"returnValue": false})));
        tv.d.ask_icons(7, Instant::now());
        tv.worker_done();
        let failed = Reply::Icons(Icons::Failed(IconsFault::Luna)).line();
        assert_eq!(line(&mut shell), failed);
        tv.bus.replies.lock().unwrap().clear();
        tv.bus.reply(
            bus::LAUNCH_POINTS,
            Ok(json!({"returnValue": true, "launchPoints": []})),
        );
        tv.copied_ago(ICONS_PACE + SECOND);
        tv.d.ask_icons(7, Instant::now());
        assert_eq!(line(&mut shell), failed);
        assert!(!tv.d.icons_busy);
        assert_eq!(tv.copies(), 1);
        tv.copied_ago(ICONS_ASK_GAP + SECOND);
        tv.d.ask_icons(7, Instant::now());
        assert!(tv.d.icons_busy, "a copy, not recent");
        tv.worker_done();
        assert!(line(&mut shell).starts_with("icons changed"));
        // One that worked, but an install took it away since: a copy too.
        std::fs::remove_dir_all(tv.app().join(icons::OUT)).unwrap();
        tv.copied_ago(ICONS_PACE + SECOND);
        tv.d.ask_icons(7, Instant::now());
        assert!(tv.d.icons_busy, "a copy, not recent");
        tv.worker_done();
        assert!(line(&mut shell).starts_with("icons changed"));
        assert_eq!(tv.copies(), 3);
    }

    #[test]
    fn a_busy_copy_is_logged_not_noted_paced_and_no_failure_for_the_walk() {
        let mut tv = Tv::new(&[Part::Icons, Part::Modes]);
        let mut shell = tv.shell(7);
        let held = tv.hold_lock();
        // The walk's copy finds the lock held: no backoff, a look soon.
        tv.d.walk_modes();
        tv.worker_done();
        assert_eq!(tv.d.icons_auto.fails, 0);
        assert!(!tv.d.last.contains_key("icons"), "no status rewrite");
        let at = tv.timer(&Timer::IconsAuto).expect("looks again");
        assert!(at <= Instant::now() + AutoIcons::MIN_GAP);
        // The shell's asks inside the pace hear busy and start nothing.
        for _ in 0..3 {
            tv.d.ask_icons(7, Instant::now());
            assert_eq!(line(&mut shell), Reply::Icons(Icons::Busy).line());
        }
        assert!(!tv.d.icons_busy);
        assert_eq!(tv.copies(), 0, "a busy copy asks luna nothing");
        // The lock let go and the pace past, the walk copies.
        drop(held);
        tv.copied_ago(AutoIcons::MIN_GAP + SECOND);
        tv.fire(Timer::IconsAuto);
        tv.worker_done();
        assert_eq!(icons::has_copy(&tv.d.root), Ok(true));
        assert!(tv.d.last["icons"].starts_with("icons: changed"));
    }

    #[test]
    fn a_copy_the_shell_did_not_ask_for_is_told_to_it_unasked() {
        let mut tv = Tv::new(&[Part::Icons, Part::Modes, Part::Link]);
        let mut shell = tv.greeted(7);
        tv.d.walk_modes();
        tv.worker_done();
        assert_eq!(
            line(&mut shell),
            Reply::Icons(Icons::Changed {
                copied: 0,
                refused: 0
            })
            .line()
        );
        // One it asked for is its answer, once, not an event too.
        std::fs::remove_dir_all(tv.app().join(icons::OUT)).unwrap();
        tv.copied_ago(ICONS_ASK_GAP + SECOND);
        tv.d.on_link(LinkEvent::Request(7, Request::Icons));
        tv.worker_done();
        assert!(line(&mut shell).starts_with("icons changed"));
        // One that changed nothing, or found the lock held, is not told.
        tv.copied_ago(ICONS_ASK_GAP + SECOND);
        tv.d.start_icons(None);
        tv.worker_done();
        assert_eq!(tv.d.icons_last.map(|(_, a)| a), Some(Icons::Unchanged));
        let held = tv.hold_lock();
        tv.copied_ago(ICONS_ASK_GAP + SECOND);
        tv.d.start_icons(None);
        tv.worker_done();
        assert_eq!(tv.d.icons_last.map(|(_, a)| a), Some(Icons::Busy));
        drop(held);
        tv.d.on_link(LinkEvent::Request(7, Request::Leaving));
        assert_eq!(line(&mut shell), Reply::Leaving.line(), "nothing before it");
        // A connection that hasn't said hello hears nothing unasked.
        tv.d.on_link(LinkEvent::Up(8));
        let mut other = tv.shell(8);
        std::fs::remove_dir_all(tv.app().join(icons::OUT)).unwrap();
        tv.copied_ago(ICONS_ASK_GAP + SECOND);
        tv.d.start_icons(None);
        tv.worker_done();
        assert!(matches!(tv.d.icons_last, Some((_, Icons::Changed { .. }))));
        tv.d.on_link(LinkEvent::Request(8, Request::Hello { version: VERSION }));
        assert_eq!(line(&mut other), Reply::Hello { version: VERSION }.line());
    }

    #[test]
    fn an_ask_in_the_pace_after_an_install_took_the_copy_hears_busy_not_changed() {
        let mut tv = Tv::new(&[Part::Icons]);
        let mut shell = tv.shell(7);
        tv.d.ask_icons(7, Instant::now());
        tv.worker_done();
        assert!(line(&mut shell).starts_with("icons changed"));
        // An install takes the copy moments later, inside the pace: busy,
        // so the shell asks again, and no copy starts yet.
        std::fs::remove_dir_all(tv.app().join(icons::OUT)).unwrap();
        tv.d.ask_icons(7, Instant::now());
        assert_eq!(line(&mut shell), Reply::Icons(Icons::Busy).line());
        assert!(!tv.d.icons_busy);
        // Its ask again, past the pace, copies.
        tv.copied_ago(ICONS_PACE + SECOND);
        tv.d.ask_icons(7, Instant::now());
        assert!(tv.d.icons_busy);
        tv.worker_done();
        assert!(line(&mut shell).starts_with("icons changed"));
        assert_eq!(tv.copies(), 2);
    }

    #[test]
    fn a_copy_wanted_in_the_pace_or_beside_one_under_way_starts_when_they_allow() {
        let mut tv = Tv::new(&[Part::Icons]);
        tv.d.start_icons(None);
        tv.worker_done();
        assert_eq!(tv.copies(), 1);
        // Wanted inside the pace (the one after a mode fix), with a copy
        // there, which the walk's look alone would leave: it starts once
        // the pace allows.
        tv.d.start_icons(None);
        assert!(!tv.d.icons_busy && tv.d.icons_wanted);
        let at = tv.timer(&Timer::IconsAuto).expect("once the pace allows");
        assert!(at <= Instant::now() + ICONS_PACE);
        tv.copied_ago(ICONS_PACE + SECOND);
        tv.fire(Timer::IconsAuto);
        assert!(tv.d.icons_busy && !tv.d.icons_wanted);
        tv.worker_done();
        assert_eq!(tv.copies(), 2);
        // Wanted while one runs, which may have begun before the fix: it
        // follows that one.
        tv.copied_ago(ICONS_PACE + SECOND);
        tv.d.start_icons(None);
        tv.d.start_icons(None);
        assert!(tv.d.icons_busy && tv.d.icons_wanted);
        tv.copied_ago(ICONS_PACE + SECOND);
        tv.worker_done();
        assert!(tv.d.icons_busy, "the one wanted");
        tv.worker_done();
        assert!(!tv.d.icons_busy && !tv.d.icons_wanted);
        assert_eq!(tv.copies(), 4);
    }

    #[test]
    fn a_copy_another_made_is_told_to_the_shell_once() {
        let mut tv = Tv::new(&[Part::Icons, Part::Modes, Part::Link]);
        let mut shell = tv.greeted(7);
        // A `lumend icons` by hand holds the lock: the walk's copy is busy.
        let held = tv.hold_lock();
        tv.d.walk_modes();
        tv.worker_done();
        assert_eq!(tv.d.icons_last.map(|(_, a)| a), Some(Icons::Busy));
        // Its copy lands, and wakes the walk: the shell hears of it.
        std::fs::create_dir(tv.app().join(icons::OUT)).unwrap();
        drop(held);
        tv.d.walk_modes();
        assert_eq!(line(&mut shell), Reply::Icons(Icons::Recent).line());
        // Once: the next walk finds the copy it knows.
        tv.d.walk_modes();
        tv.d.on_link(LinkEvent::Request(7, Request::Leaving));
        assert_eq!(line(&mut shell), Reply::Leaving.line(), "nothing before it");
        assert_eq!(tv.copies(), 0);
    }

    #[test]
    fn a_socket_not_made_is_tried_again_at_the_shells_next_launch() {
        if crate::sys::os::euid() != 0 {
            return;
        }
        let mut tv = Tv::new(&[Part::Link]);
        // No jail yet.
        tv.d.start_link();
        assert!(tv.d.link.is_none());
        assert_eq!(tv.d.parts.get(Part::Link), State::Failed);
        let launch = json!({"returnValue": true, "appId": APP_ID, "event": "launch"});
        tv.d.on_life(&launch);
        assert!(tv.d.link.is_none());
        // The jail made, as the shell's launch makes it: the socket too.
        let jail = tv.d.root.path(&format!("{JAILS}/{APP_ID}"));
        std::fs::create_dir_all(jail.join("var")).unwrap();
        std::fs::set_permissions(
            tv.d.root.path(JAILS),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::os::unix::fs::chown(&jail, Some(5727), Some(5000)).unwrap();
        tv.d.on_life(&launch);
        assert!(tv.d.link.is_some());
        assert_eq!(tv.d.parts.get(Part::Link), State::On);
        assert!(tv.d.last["link"].starts_with("link: listening"));
        if let Some(link) = tv.d.link.take() {
            link.stop.store(true, Ordering::SeqCst);
            crate::sys::os::shutdown_listener(&link.socket.listener);
        }
    }

    #[test]
    fn requests_need_hello_first_and_too_many_close_the_connection() {
        let mut tv = Tv::new(&[Part::Icons, Part::Link]);
        tv.greeted(7);
        // A new connection: its requests before hello are refused.
        tv.d.on_link(LinkEvent::Up(8));
        let mut shell = tv.shell(8);
        tv.d.on_link(LinkEvent::Request(8, Request::Icons));
        assert_eq!(line(&mut shell), Reply::Error(Refusal::Unknown).line());
        assert_eq!(tv.d.conn.current(), None);
        // Another version is refused.
        tv.d.on_link(LinkEvent::Up(9));
        let mut shell = tv.shell(9);
        tv.d.on_link(LinkEvent::Request(9, Request::Hello { version: 1 }));
        assert_eq!(line(&mut shell), Reply::Error(Refusal::Version).line());
        // Greeted, it is answered, up to MAX_REQUESTS in ten seconds.
        tv.d.on_link(LinkEvent::Up(10));
        let mut shell = tv.shell(10);
        tv.d.on_link(LinkEvent::Request(10, Request::Hello { version: VERSION }));
        assert_eq!(line(&mut shell), Reply::Hello { version: VERSION }.line());
        if let Some(link) = &mut tv.d.link {
            link.requests.clear();
        }
        for _ in 0..MAX_REQUESTS {
            tv.d.on_link(LinkEvent::Request(10, Request::Leaving));
            assert_eq!(line(&mut shell), Reply::Leaving.line());
        }
        tv.d.on_link(LinkEvent::Request(10, Request::Leaving));
        assert_eq!(line(&mut shell), Reply::Error(Refusal::TooFast).line());
        assert_eq!(tv.d.conn.current(), None, "the connection is closed");
    }

    #[test]
    fn the_shells_icons_is_off_with_the_part_and_too_fast_past_the_waiting_list() {
        let mut tv = Tv::new(&[Part::Modes]);
        let mut shell = tv.shell(7);
        tv.d.ask_icons(7, Instant::now());
        assert_eq!(line(&mut shell), Reply::Icons(Icons::Off).line());
        assert_eq!(tv.copies(), 0);

        let mut tv = Tv::new(&[Part::Icons]);
        let mut shell = tv.shell(7);
        let now = Instant::now();
        for _ in 0..=MAX_WAITING {
            tv.d.ask_icons(7, now);
        }
        assert_eq!(line(&mut shell), Reply::Error(Refusal::TooFast).line());
        assert_eq!(tv.d.conn.current(), None, "the connection is closed");
        assert_eq!(tv.d.icons_waiting.len(), MAX_WAITING);
        // A new connection: the old one's requests are dropped, and the
        // copy under way answers the new one's.
        tv.d.on_link(LinkEvent::Up(8));
        assert!(tv.d.icons_waiting.is_empty());
        let mut shell = tv.shell(8);
        tv.d.ask_icons(8, now);
        tv.worker_done();
        assert!(line(&mut shell).starts_with("icons changed"));
        assert_eq!(tv.copies(), 1);
    }

    fn s1_answers(runner: &FakeRunner) {
        runner.answer(
            "iptables -L INPUT -n",
            true,
            "Chain INPUT (policy ACCEPT)\n\
             REJECT     tcp  --  0.0.0.0/0            0.0.0.0/0            tcp dpt:11111\n",
        );
        runner.answer("initctl status uploadd", true, "uploadd start/running\n");
        for job in ["crashreportd", "rdxd", "remotelogger"] {
            runner.answer(
                &format!("initctl status {job}"),
                true,
                &format!("{job} stop/waiting\n"),
            );
        }
    }

    #[test]
    fn status_carries_the_privacy_panels_fields_read_once_in_a_while() {
        let mut tv = Tv::new(&[Part::S1, Part::Link]);
        s1_answers(&tv.runner);
        let mut shell = tv.shell(7);
        let now = Instant::now();
        tv.d.ask_status(7, now);
        tv.d.ask_status(7, now);
        assert!(tv.d.privacy_busy);
        tv.worker_done();
        let mut parts = Parts::default();
        parts.set(Part::S1, State::On);
        parts.set(Part::Link, State::On);
        let want = Reply::Status(Status {
            parts,
            privacy: Privacy {
                guard: None,
                port_closed: Some(true),
                jobs_running: Some(1),
            },
        })
        .line();
        assert_eq!(line(&mut shell), want);
        assert_eq!(line(&mut shell), want);
        assert_eq!(tv.runner.ran().len(), 5, "one read for both");
        // Within PRIVACY_FRESH the read is kept.
        tv.d.ask_status(7, Instant::now());
        assert_eq!(line(&mut shell), want);
        assert!(!tv.d.privacy_busy);
        assert_eq!(tv.runner.ran().len(), 5);
        // After it, read again: Guard's file is there now.
        let guard = tv.d.root.path(privacy::GUARD_DIR);
        std::fs::create_dir_all(&guard).unwrap();
        let updated = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        std::fs::write(
            guard.join(privacy::GUARD_STATUS),
            format!(
                "mode log\nupdated {updated}\nlookups_today 12\nblocked_today 0\nwould_block_today 3\n"
            ),
        )
        .unwrap();
        tv.d.privacy_last = Some((ago(PRIVACY_FRESH + SECOND), Privacy::default()));
        tv.d.ask_status(7, Instant::now());
        tv.worker_done();
        let Ok(Reply::Status(status)) = Reply::parse(line(&mut shell).trim_end()) else {
            panic!("no status");
        };
        assert_eq!(
            status.privacy.guard,
            Some(Guard {
                mode: GuardMode::Log,
                running: true,
                lookups_today: 12,
                blocked_today: 0,
                would_block_today: 3,
            })
        );
        assert_eq!(tv.runner.ran().len(), 10);
    }

    #[test]
    fn status_is_too_fast_past_the_waiting_list_and_unknown_when_nothing_answers() {
        let mut tv = Tv::new(&[Part::Link]);
        let mut shell = tv.shell(7);
        let now = Instant::now();
        for _ in 0..=MAX_WAITING {
            tv.d.ask_status(7, now);
        }
        assert_eq!(line(&mut shell), Reply::Error(Refusal::TooFast).line());
        tv.d.on_link(LinkEvent::Up(8));
        assert!(tv.d.privacy_waiting.is_empty());
        let mut shell = tv.shell(8);
        tv.d.ask_status(8, now);
        tv.worker_done();
        let mut parts = Parts::default();
        parts.set(Part::Link, State::On);
        // The fake runner answers nothing: every field unknown.
        assert_eq!(
            line(&mut shell),
            Reply::Status(Status {
                parts,
                privacy: Privacy::default(),
            })
            .line()
        );
    }

    #[test]
    fn the_status_file_names_every_part() {
        let tv = Tv::new(&[Part::Icons]);
        let dir = tv.d.root.path(DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        tv.d.write_status();
        let text = std::fs::read_to_string(dir.join(STATUS_NAME)).unwrap();
        assert!(
            text.contains(
                "\nstatus s1=off senders=off lg-home=off icons=on modes=off shell=off screen-off=off link=off\n"
            ),
            "{text}"
        );
        assert!(!text.contains("\nports "), "{text}");
    }

    #[test]
    fn the_ports_part_holds_its_groups_puts_rules_back_and_takes_them_out() {
        use crate::ports::Rule;
        use crate::ports::fake::{FakeIptables, R4_SPEC, S1_SPEC};
        use std::collections::BTreeSet;
        let mut tv = Tv::new(&[]);
        let range = tv.base.join("proc/sys/net/ipv4");
        std::fs::create_dir_all(&range).unwrap();
        std::fs::write(range.join("ip_local_port_range"), "32768\t60999\n").unwrap();
        let ipt = Arc::new(FakeIptables::default());
        ipt.seed_others();
        tv.d.runner = Arc::clone(&ipt) as Arc<dyn Runner>;
        tv.d.conf.ports.insert("gateway");
        tv.d.start();
        let gateway: BTreeSet<Rule> = [3000, 3001].map(|port| Rule { port, syn: false }).into();
        assert_eq!(ipt.ours(), gateway);
        assert!(tv.timer(&Timer::PortsRound).is_some());
        let status_file = tv.d.root.path(DIR).join(STATUS_NAME);
        let status = || std::fs::read_to_string(&status_file).unwrap();
        let text = status();
        assert!(
            text.contains("\nports gateway: in place: tcp 3000, 3001\n"),
            "{text}"
        );
        assert!(text.contains("\nstatus s1=off senders=off lg-home=off icons=off modes=off shell=off screen-off=off link=off\n"));
        // LG's own iptables changes empty the chain: the next round puts the
        // rules back, and says so.
        ipt.flush();
        ipt.seed_others();
        tv.fire(Timer::PortsRound);
        assert_eq!(ipt.ours(), gateway);
        assert_eq!(
            tv.d.last["ports"],
            "ports gateway: tcp 3001: the rule was gone; put back"
        );
        assert!(tv.timer(&Timer::PortsRound).is_some());
        // The kill switch's and the exit's undo: lumend's rules out, the
        // others' kept, and the exit's line says so.
        assert!(tv.d.ports_out());
        assert!(ipt.ours().is_empty());
        assert_eq!(ipt.specs(), [S1_SPEC, R4_SPEC]);
        tv.d.write_status();
        assert!(status().contains("\nports gateway: taken out\n"));
        assert_eq!(
            tv.d.stop_line("SIGTERM", true),
            "stopping on SIGTERM; the ports' rules taken out, nothing else undone"
        );
        // A rule that won't come out: the exit's line says that instead.
        tv.fire(Timer::PortsRound);
        assert_eq!(ipt.ours(), gateway);
        *ipt.busy.lock().unwrap() = 100;
        assert!(!tv.d.ports_out());
        assert_eq!(
            tv.d.stop_line("SIGTERM", false),
            "stopping on SIGTERM; FAILED to take out every ports rule (above; `lumend undo ports` or a reboot takes them out), nothing else undone"
        );
        tv.d.write_status();
        assert!(
            status().contains("\nports gateway: FAILED to take out tcp 3000, 3001 ("),
            "{}",
            status()
        );
    }

    #[test]
    fn no_ports_part_without_a_group_switched_on() {
        let mut tv = Tv::new(&[]);
        tv.d.start();
        assert!(tv.d.ports.is_none());
        assert!(tv.timer(&Timer::PortsRound).is_none());
        assert!(tv.runner.ran().is_empty(), "no iptables at all");
        tv.d.ports_out();
        assert!(tv.runner.ran().is_empty());
    }
}
