//! `lumen-guard supervise`: what Guard's boot hook did in busybox sh until
//! M7, in the same order and with the same fail-open, as a mode of the same
//! binary. The hook (profiles/privacy/lumen-guard) is now a door that starts
//! this and returns. docs/specs/privacy.md, "Lumen Guard", says why each
//! step is there; the hook's old helpers are named where they live on.
//!
//! 1. **Start-up checks.** The kill switch (`/var/luna/preferences/
//!    lumen_disable`) ends it at once with nothing changed. Then the lock:
//!    `/var/lib/lumen` and `/var/lib/lumen/guard` must be root's alone, and
//!    one supervisor runs at a time, by an `flock` on a root-only file there
//!    that it holds for its whole life, so a second one refuses and two can
//!    never undo each other's work (the hook's watchdog races, as on the B9
//!    on 2026-11-10). A lock it can't take or trust is said on stderr only:
//!    the log may be another supervisor's. Then the log, `/var/lib/lumen/log/lumen-guard.log`,
//!    the run before kept as `.1`, in a folder only root can write; with
//!    none, it runs unlogged. A Guard already running with no supervisor
//!    (the pid file names one: an old hook's) means nothing is done; so do a
//!    binary that isn't root's alone and a missing or loopback upstream.
//! 2. **Starting Guard:** the forwarder, `lumen-guard --listen 127.0.0.2:53
//!    …`, as a child process whose pid goes in the pid file. The supervisor
//!    outlives it, so it can fail open when it dies.
//! 3. **Putting Guard in place**, once it answers (about five minutes at
//!    most): Guard's `resolv.conf`, bind-mounted over connman's, made
//!    read-only, a real name asked through it, then the two nat rules.
//!    Start-up ends with Guard in place or nothing changed.
//! 4. **The watch, every 5 s:** Guard lives, the kill switch is absent, the
//!    mount is there, and `resolv.conf` names Guard (Guard's file rewritten
//!    if connman wrote over it). Every 60 s a heartbeat name; three missed
//!    in a row fail open.
//! 5. **Fail open,** in this order: connman's `resolv.conf` back (every copy
//!    of the mount out), the rules out, Guard stopped (SIGTERM, so it writes
//!    its status, then SIGKILL after 5 s); then one line says how each went
//!    (`resolv.conf is connman's` or `FAILED to unmount …`, then `no nat
//!    rules` or `FAILED to remove a nat rule`).
//!    SIGTERM to the supervisor does the same, then it exits.
//!
//! Everything the TV does goes through [`Os`], so the tests (tests.rs) run
//! all of it against a fake: the order, each trigger and each failure. The
//! real one is tv.rs; files.rs reads and writes the files; tests/supervise.rs
//! runs the real binary as root with every path under a folder of its own.

mod files;
#[cfg(test)]
mod tests;
mod tv;

use std::net::Ipv4Addr;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use crate::args::DEFAULT_PROBE_NAME;
use crate::sys;

pub const KILL: &str = "/var/luna/preferences/lumen_disable";
pub const LUMEN: &str = "/var/lib/lumen";
pub const LOG_DIR: &str = "/var/lib/lumen/log";
pub const LOG: &str = "/var/lib/lumen/log/lumen-guard.log";
pub const DIR: &str = "/var/lib/lumen/guard";
pub const BIN: &str = "/var/lib/lumen/guard/lumen-guard";
/// The forwarder's pid, for `tools/guard.sh status`, guard-undo.sh and an
/// old hook's checks: its meaning is unchanged since G1.
pub const PID_FILE: &str = "/var/lib/lumen/guard/lumen-guard.pid";
/// The supervisor's pid, and its lock (`flock`) for its whole life.
pub const LOCK: &str = "/var/lib/lumen/guard/supervisor.pid";
/// Guard's resolv.conf, and connman's, which /etc/resolv.conf links to.
pub const OURS: &str = "/var/lib/lumen/guard/resolv.conf";
pub const RESOLV: &str = "/var/lib/misc/resolv.conf";
pub const ETC_RESOLV: &str = "/etc/resolv.conf";
pub const MOUNTS: &str = "/proc/mounts";
pub const CONNMAN: &str = "/var/lib/connman";
pub const UPSTREAM_FILE: &str = "/var/lib/lumen/guard/upstream";
pub const LISTEN: &str = "127.0.0.2:53";
/// Guard marks the packets it sends upstream with this DSCP value, and the
/// rules leave those alone, so Guard's own lookups are not sent back to it.
pub const DSCP: &str = "7";
/// On the allowlist, and asked of the router: Guard sends nothing back when
/// the router doesn't answer, so an answer proves both.
pub const CHECK: &str = "us.lgtvsdp.com";
/// The watch's name, once a minute: under .invalid, so the router answers
/// NXDOMAIN (an answer all the same) and `tools/guard.sh log` leaves these
/// lines out of the week's summary.
pub const HEARTBEAT: &str = "heartbeat.lumen.invalid";
/// Guard first, then connman's proxy. App jails copy resolv.conf at launch
/// and keep the copy, so after a fail-open an app launched under Guard still
/// asks 127.0.0.2; with nothing there glibc moves on to connman at once
/// (measured on the B9: privacy.md, P11).
pub const OURS_TEXT: &str = "# Lumen Guard\nnameserver 127.0.0.2\nnameserver 127.0.0.1\n";
const GUARD_LINE: &str = "nameserver 127.0.0.2";

/// The network comes up during the boot: about five minutes for Guard, and
/// the router behind it, to answer.
const PROBE_TRIES: u32 = 40;
const PROBE_PAUSE: Duration = Duration::from_secs(5);
const WATCH_TICK: Duration = Duration::from_secs(5);
/// Ticks between heartbeats: 60 s.
const HEARTBEAT_TICKS: u32 = 12;
const MISSES: u32 = 3;
/// Seconds a forwarder has after SIGTERM before SIGKILL.
const STOP_SECONDS: u32 = 5;
const UNMOUNT_TRIES: u32 = 10;
const RULE_TRIES: u32 = 10;
/// An iptables step that fails is tried once more, a second later: another
/// program may hold the xtables lock for a moment.
const IPTABLES_TRIES: u32 = 2;
const ONE_SECOND: Duration = Duration::from_secs(1);

const KILL_SWITCH: &str = "the kill switch appeared";
const ASKED_TO_STOP: &str = "the supervisor was asked to stop (SIGTERM)";

/// What a finished program left.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// What taking the supervisor's lock found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Taken {
    Mine,
    /// Another supervisor's, with the pid its file names.
    Held(String),
}

/// How an iptables step is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Tried once more after a failure; its errors said.
    Retried,
    /// Tried once, its errors said: a delete by number, which a second try
    /// could aim at another rule if the first had gone through.
    Once,
    /// Tried once and silent: it has a fallback of its own.
    Quiet,
}

/// Everything the supervisor does to the TV, one call each.
pub trait Os {
    /// One line for the log (for stderr, before the log is open).
    fn say(&mut self, line: &str);
    fn kill_switch(&mut self) -> bool;
    /// SIGTERM (or SIGINT) has come.
    fn stopping(&mut self) -> bool;
    fn sleep(&mut self, time: Duration);
    /// A sleep that ends early when SIGTERM comes.
    fn sleep_or_stop(&mut self, time: Duration);
    /// Guard's folders checked, then the lock taken (or found held).
    fn lock(&mut self) -> Result<Taken, String>;
    /// The log rotated and opened, with this process's output moved there
    /// (or to /dev/null, saying why on stderr first).
    fn open_log(&mut self);
    /// A Guard of root's the pid file names that runs now.
    fn guard_running(&mut self) -> Option<u32>;
    /// The binary is a program only root can change.
    fn binary_ok(&mut self) -> bool;
    fn upstream(&mut self) -> String;
    /// Starts the forwarder ([`forwarder_args`]); its pid.
    fn spawn(&mut self, upstream: Ipv4Addr) -> Result<u32, String>;
    fn alive(&mut self) -> bool;
    fn terminate(&mut self);
    fn kill(&mut self);
    /// Waits for the forwarder once it has been killed.
    fn reap(&mut self);
    fn write_pid(&mut self, pid: u32) -> Result<(), String>;
    /// Removes the pid file if it still names `pid`.
    fn remove_pid(&mut self, pid: u32);
    /// Whether Guard answers `name` within 2 s.
    fn probe(&mut self, name: &str) -> bool;
    fn write_ours(&mut self) -> Result<(), String>;
    fn mounted(&mut self) -> bool;
    fn umount(&mut self) -> Result<(), String>;
    fn bind_mount(&mut self) -> Result<(), String>;
    fn remount_read_only(&mut self) -> Result<(), String>;
    /// /etc/resolv.conf has the line `nameserver 127.0.0.2`.
    fn names_guard(&mut self) -> bool;
    fn iptables(&mut self, args: &[&str]) -> Result<Output, String>;
    /// The lock's file emptied of the pid, at the end.
    fn release(&mut self);
}

/// The forwarder's command line, as the hook started it, with Guard's
/// folder `dir` (DIR on the TV). The owner's files (tools/guard.sh block,
/// owner, learn, tls): Guard reads each within a second of a change and only
/// if it is root's alone.
pub fn forwarder_args(dir: &Path, upstream: Ipv4Addr) -> Vec<String> {
    let dir = dir.display();
    vec![
        "--listen".to_owned(),
        LISTEN.to_owned(),
        "--upstream".to_owned(),
        format!("{upstream}:53"),
        "--rules".to_owned(),
        format!("{dir}/rules"),
        "--log".to_owned(),
        dir.to_string(),
        "--status".to_owned(),
        format!("{dir}/status"),
        "--dscp".to_owned(),
        DSCP.to_owned(),
        "--mode-file".to_owned(),
        format!("{dir}/mode"),
        "--owner".to_owned(),
        format!("{dir}/owner.txt"),
        "--learn".to_owned(),
        format!("{dir}/learn"),
        "--tls-file".to_owned(),
        format!("{dir}/tls"),
    ]
}

/// A nat rule's arguments after `-t nat -A OUTPUT`: lookups for `proto` to
/// any resolver but loopback and the upstream go to Guard. connman's
/// forwards to the router must pass: its sockets are bound to wlan0, so it
/// never takes a reply from loopback. iptables takes one -d a rule, so
/// loopback is left out by its interface.
pub fn rule(proto: &str, upstream: Ipv4Addr) -> Vec<String> {
    let upstream = upstream.to_string();
    [
        "-p",
        proto,
        "--dport",
        "53",
        "!",
        "-o",
        "lo",
        "!",
        "-d",
        upstream.as_str(),
        "-m",
        "dscp",
        "!",
        "--dscp",
        DSCP,
        "-j",
        "DNAT",
        "--to-destination",
        LISTEN,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The spec in an `iptables -t nat -S OUTPUT` line that sends lookups to
/// Guard: `OUTPUT …` without the `-A `.
fn guards_spec(line: &str) -> Option<&str> {
    let spec = line.strip_prefix("-A ")?;
    let tail = format!(" --to-destination {LISTEN}");
    (spec.starts_with("OUTPUT ") && spec.ends_with(&tail) && spec.len() > tail.len() + 6)
        .then_some(spec)
}

pub struct Supervisor<O: Os> {
    os: O,
    /// The forwarder this run started.
    pid: Option<u32>,
}

impl<O: Os> Supervisor<O> {
    pub fn new(os: O) -> Self {
        Self { os, pid: None }
    }

    fn say(&mut self, line: &str) {
        self.os.say(line);
    }

    /// Everything, start to end; the exit status.
    pub fn run(&mut self) -> u8 {
        if self.os.kill_switch() {
            return 0;
        }
        match self.os.lock() {
            Ok(Taken::Mine) => {}
            // Said on stderr only: the log is the running supervisor's.
            Ok(Taken::Held(pid)) => {
                self.say(&format!(
                    "another supervisor runs (pid {pid}); nothing done"
                ));
                return 1;
            }
            // Guard's folders not root's alone, or a lock that can't be
            // trusted: said on the caller's stderr only. Without a lock to
            // trust, another supervisor may be running, so its log is not
            // opened or moved aside.
            Err(err) => {
                self.say(&format!("{err}; nothing done"));
                return 1;
            }
        }
        self.os.open_log();
        self.say("start");
        let end = self.start();
        self.os.release();
        end
    }

    fn start(&mut self) -> u8 {
        // Left alone, whatever it is: a fresh supervisor never takes down a
        // Guard it didn't start (an old hook's, during the swap, has its own
        // watchdog; one whose supervisor died needs a person).
        if let Some(pid) = self.os.guard_running() {
            self.say(&format!(
                "Guard (pid {pid}) runs with no supervisor; tools/guard.sh remove or guard-undo.sh first; nothing done"
            ));
            return 0;
        }
        if !self.os.binary_ok() {
            self.say(&format!(
                "{BIN} is missing, or not a program only root can change; nothing done"
            ));
            return 0;
        }
        let found = self.os.upstream();
        let Some(upstream) = files::valid_upstream(&found) else {
            self.say(&format!(
                "no upstream resolver ('{found}'); Guard not started, nothing changed (fail open)"
            ));
            return 0;
        };
        // The kill switch or a SIGTERM since the start: nothing is running
        // yet, so nothing needs undoing.
        if let Some(why) = self.halted() {
            self.say(&format!(
                "{why}; Guard not started, nothing changed (fail open)"
            ));
            return 0;
        }
        let pid = match self.os.spawn(upstream) {
            Ok(pid) => pid,
            Err(err) => {
                self.say(&format!(
                    "{err}; Guard not started, nothing changed (fail open)"
                ));
                return 0;
            }
        };
        self.pid = Some(pid);
        if let Err(err) = self.os.write_pid(pid) {
            self.say(&format!("note: no pid file: {err}"));
        }
        self.say(&format!(
            "Guard started (pid {pid}), upstream {upstream}:53"
        ));
        if let Err(reason) = self.put_in_place(upstream) {
            return self.fail_open(&reason);
        }
        self.say("Guard answers and resolv.conf names it: the TV's DNS goes through Guard");
        let reason = self.watch();
        self.fail_open(&reason)
    }

    /// Why the start-up or the watch must stop now: the kill switch, or
    /// SIGTERM.
    fn halted(&mut self) -> Option<String> {
        if self.os.kill_switch() {
            return Some(KILL_SWITCH.to_owned());
        }
        self.os.stopping().then(|| ASKED_TO_STOP.to_owned())
    }

    /// Steps 3: Guard answers, then its resolv.conf in place, then the rules.
    fn put_in_place(&mut self, upstream: Ipv4Addr) -> Result<(), String> {
        let mut tries = 0;
        while !self.os.probe(DEFAULT_PROBE_NAME) {
            tries += 1;
            if !self.os.alive() {
                return Err("Guard exited".to_owned());
            }
            if tries >= PROBE_TRIES {
                return Err("Guard did not answer".to_owned());
            }
            if let Some(why) = self.halted() {
                return Err(why);
            }
            self.os.sleep_or_stop(PROBE_PAUSE);
            if self.os.stopping() {
                return Err(ASKED_TO_STOP.to_owned());
            }
        }
        // The kill switch or a SIGTERM while the last probe waited for its
        // answer: nothing is in place yet, so the fail-open only stops Guard.
        if let Some(why) = self.halted() {
            return Err(why);
        }

        if let Err(err) = self.os.write_ours() {
            self.say(&err);
            return Err(format!("FAILED to write {OURS}"));
        }
        if !self.unmount() {
            return Err(format!("FAILED to unmount an earlier mount over {RESOLV}"));
        }
        if let Err(err) = self.os.bind_mount() {
            self.say(&err);
            return Err(format!("FAILED to mount {OURS} over {RESOLV}"));
        }
        if !self.os.names_guard() {
            return Err(format!(
                "{ETC_RESOLV} does not name 127.0.0.2 after the mount"
            ));
        }
        // Read-only, so connman's in-place rewrite of its file (open,
        // truncate, write) fails instead of landing in Guard's file. Best
        // effort: the watch also puts the file right if it changes.
        if self.os.remount_read_only().is_ok() {
            self.say(&format!("the mount over {RESOLV} is read-only"));
        } else {
            self.say(&format!(
                "note: could not make the mount over {RESOLV} read-only"
            ));
        }
        if !self.os.probe(CHECK) {
            return Err(format!("no answer for {CHECK} through Guard"));
        }
        // Earlier rules out first, so none is doubled; and a rule is added
        // only once the rules can be listed, since the fail-open finds them
        // by that listing.
        if !self.remove_rules() {
            return Err("FAILED to list or remove earlier nat rules, so none is added".to_owned());
        }
        if !(self.add_rule("udp", upstream) && self.add_rule("tcp", upstream)) {
            return Err("FAILED to add the nat rules".to_owned());
        }
        Ok(())
    }

    /// Step 4, until something fails; why it did.
    fn watch(&mut self) -> String {
        let (mut misses, mut tick) = (0, 0);
        while self.os.alive() {
            if let Some(why) = self.halted() {
                return why;
            }
            self.os.sleep_or_stop(WATCH_TICK);
            if self.os.stopping() {
                return ASKED_TO_STOP.to_owned();
            }
            if !self.os.mounted() {
                return format!("the mount over {RESOLV} is gone");
            }
            if !self.os.names_guard() {
                if let Err(err) = self.os.write_ours() {
                    self.say(&err);
                    return format!("FAILED to restore {OURS}");
                }
                self.say(
                    "resolv.conf no longer named Guard (connman wrote it?); Guard's file restored",
                );
            }
            tick += 1;
            if tick < HEARTBEAT_TICKS {
                continue;
            }
            tick = 0;
            if !self.os.alive() {
                break;
            }
            if self.os.probe(HEARTBEAT) {
                misses = 0;
            } else {
                misses += 1;
                self.say(&format!(
                    "heartbeat: no answer for {HEARTBEAT} ({misses} of {MISSES})"
                ));
                if misses >= MISSES {
                    return "three heartbeats in a row got no answer".to_owned();
                }
            }
        }
        "Guard exited".to_owned()
    }

    /// Step 5: back to connman, in this order: its resolv.conf, the rules,
    /// then Guard (SIGTERM, so it writes its status; SIGKILL after 5 s).
    fn fail_open(&mut self, reason: &str) -> u8 {
        let mount = if self.unmount() {
            "resolv.conf is connman's".to_owned()
        } else {
            format!("FAILED to unmount {RESOLV}")
        };
        let rules = if self.remove_rules() {
            "no nat rules"
        } else {
            "FAILED to remove a nat rule"
        };
        let state = format!("{mount}, {rules}");
        if self.os.alive() {
            self.os.terminate();
            let mut waited = 0;
            while self.os.alive() && waited < STOP_SECONDS {
                self.os.sleep(ONE_SECOND);
                waited += 1;
            }
            if self.os.alive() {
                self.os.kill();
            }
        }
        self.os.reap();
        // Only this run's own pid file: a newer Guard may have written its.
        if let Some(pid) = self.pid {
            self.os.remove_pid(pid);
        }
        self.say(&format!("{reason}; {state}, Guard stopped (fail open)"));
        0
    }

    /// The hook's `unmount`: every copy of the mount, until connman's file
    /// shows again.
    fn unmount(&mut self) -> bool {
        let mut n = 0;
        while self.os.mounted() {
            if n >= UNMOUNT_TRIES {
                return false;
            }
            if let Err(err) = self.os.umount() {
                self.say(&err);
                self.os.sleep(ONE_SECOND);
            }
            n += 1;
        }
        true
    }

    /// One iptables step, run as `step` says; what the last try left (None
    /// if iptables couldn't be run at all).
    fn iptables(&mut self, args: &[&str], step: Step) -> Option<Output> {
        let tries = if step == Step::Retried {
            IPTABLES_TRIES
        } else {
            1
        };
        let mut last = None;
        for n in 1..=tries {
            if n > 1 {
                self.os.sleep(ONE_SECOND);
            }
            match self.os.iptables(args) {
                Ok(out) if out.success => return Some(out),
                Ok(out) => {
                    let err = out.stderr.trim();
                    if step != Step::Quiet && !err.is_empty() {
                        let err = err.to_owned();
                        self.say(&format!("iptables {}: {err}", args.join(" ")));
                    }
                    last = Some(out);
                }
                Err(err) => {
                    if step != Step::Quiet {
                        self.say(&err);
                    }
                    last = None;
                }
            }
        }
        last
    }

    fn add_rule(&mut self, proto: &str, upstream: Ipv4Addr) -> bool {
        let rule = rule(proto, upstream);
        let mut args = vec!["-t", "nat", "-A", "OUTPUT"];
        args.extend(rule.iter().map(String::as_str));
        self.iptables(&args, Step::Retried)
            .is_some_and(|out| out.success)
    }

    /// The hook's `remove_rules`: every rule that sends lookups to Guard,
    /// deleted by the spec iptables prints for it, so it needs no upstream;
    /// by its number when iptables won't take its own spec back. Unlike the
    /// hook, a listing that fails (twice) counts as a failure, not as "no
    /// rules".
    fn remove_rules(&mut self) -> bool {
        let mut n = 0;
        loop {
            let Some(listed) = self
                .iptables(&["-t", "nat", "-S", "OUTPUT"], Step::Retried)
                .filter(|out| out.success)
            else {
                return false;
            };
            let Some(spec) = listed.stdout.lines().find_map(guards_spec) else {
                return true;
            };
            if n >= RULE_TRIES {
                return false;
            }
            let mut args = vec!["-t", "nat", "-D"];
            args.extend(spec.split_whitespace());
            let gone = self
                .iptables(&args, Step::Quiet)
                .is_some_and(|out| out.success);
            if !gone && !self.remove_rule_by_number() {
                return false;
            }
            n += 1;
        }
    }

    /// The hook's `remove_rule_by_number`: the last rule to Guard, by the
    /// number `-L --line-numbers` gives it.
    fn remove_rule_by_number(&mut self) -> bool {
        let Some(listed) = self
            .iptables(
                &["-t", "nat", "-L", "OUTPUT", "-n", "--line-numbers"],
                Step::Retried,
            )
            .filter(|out| out.success)
        else {
            return false;
        };
        let Some(num) = guards_rule_number(&listed.stdout) else {
            return false;
        };
        let num = num.to_owned();
        self.iptables(&["-t", "nat", "-D", "OUTPUT", &num], Step::Once)
            .is_some_and(|out| out.success)
    }
}

/// The number of the last rule to Guard in an `iptables -t nat -L OUTPUT -n
/// --line-numbers` listing.
fn guards_rule_number(listing: &str) -> Option<&str> {
    let to = format!("to:{LISTEN}");
    listing
        .lines()
        .filter(|line| line.contains(&to))
        .filter_map(|line| line.split_whitespace().next())
        .next_back()
        .filter(|num| !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()))
}

/// `lumen-guard supervise`, on the TV, with every path under `root` (`/`;
/// another folder only in tests/supervise.rs). main.rs has closed every
/// descriptor it inherited past stderr.
pub fn main(root: &Path) -> ExitCode {
    let paths = tv::Paths::under(root);
    let mut os = tv::Tv::new(paths.clone());
    for (what, result) in [
        ("SIGHUP", sys::ignore_hangup()),
        ("SIGCHLD", sys::default_child_signal()),
        ("SIGTERM", sys::catch_stop_signals()),
    ] {
        if let Err(err) = result {
            os.say(&format!(
                "cannot set {what}'s handling: {err}; nothing done"
            ));
            return ExitCode::FAILURE;
        }
    }
    tv::arm_panic_hook(paths);
    ExitCode::from(Supervisor::new(os).run())
}
