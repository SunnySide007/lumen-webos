//! `lumen-remote start` and `lumen-remote stop`, as root on the TV: what
//! profiles/remote/web-start.sh and web-stop.sh did in busybox sh until M9
//! (docs/specs/remote.md, R4), in the same order, with the same refusals
//! and messages. Each line names who said it (`lumen-remote start:`), where
//! the scripts said `web-start:`.
//!
//! The scripts stay as doors (decision 14). web-start.sh checks the kill
//! switch in sh, so the kill switch never depends on this binary, then runs
//! `start`. web-stop.sh runs `stop`, then does the same again in sh, so the
//! undo works with a broken binary, or none.
//!
//! `start`, in order, stopping at the first refusal:
//!
//! 1. the kill switch: nothing done;
//! 2. a server running already: say so, with its pid, and succeed. A
//!    server is found by its command line, as the scripts find it, and
//!    must run as root or uid 61101 ([`is_server`]);
//! 3. every file `tools/remote.sh web install` copies; the remote folder
//!    and each above it real folders, root's, that no one else may write,
//!    before anything in it is read or run; and `web.conf`'s `listen`,
//!    `allow` and `name` lines, read as web-start.sh's sed did and then
//!    checked as the server checks its flags, with the port 8443;
//! 4. uid and gid 61101 in neither /etc/passwd nor /etc/group, and no
//!    process running as uid 61101;
//! 5. nothing listening on tcp 8443 (/proc/net/tcp and tcp6);
//! 6. the INPUT rule rejecting tcp 8443 from outside the home network, put
//!    on top unless ours is there already;
//! 7. the server, with web-start.sh's command line, in a session of its
//!    own, its output in lumen-remote.out; up to 10 s for its `listening`
//!    line. If it doesn't come, its output is shown, the server stopped and
//!    the rule taken out again, if this start put it in, but never while
//!    the server still runs.
//!
//! `stop`: SIGTERM to every server, SIGKILL to any left after 5 s, then
//! every REJECT on tcp 8443 taken out by its number (at most ten), and a
//! last look that none is left. Any other rule on the port isn't ours.
//!
//! The logic is here, against [`Os`]. `tv.rs` is the TV behind it, and the
//! tests (tests.rs) use a fake.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;

use crate::args::{self, DIR, USER};

pub mod tv;

#[cfg(test)]
mod tests;

/// The server, as web-start.sh started it and the scripts find it.
pub const BIN: &str = "/var/lib/lumen/remote/lumen-remote";
pub const CONF: &str = "/var/lib/lumen/remote/web.conf";
/// The server's stdout and stderr: its `listening` line, or why not.
pub const OUT: &str = "/var/lib/lumen/remote/lumen-remote.out";
pub const KILL: &str = "/var/luna/preferences/lumen_disable";
const PASSWD: &str = "/etc/passwd";
const GROUP: &str = "/etc/group";
const NET_TCP: [&str; 2] = ["/proc/net/tcp", "/proc/net/tcp6"];
pub const PORT: u16 = 8443;
/// What `tools/remote.sh web install` leaves in DIR.
pub const FILES: [&str; 6] = [
    "lumen-remote",
    "lumen-ctl",
    "web/index.html",
    "tls/server.crt",
    "tls/server.key",
    "web.conf",
];
/// The server's one line on stdout once it serves (main.rs).
const LISTENING: &str = "lumen-remote: listening on";

const TICK: Duration = Duration::from_millis(100);
/// 10 s for the server's `listening` line.
const START_TICKS: u32 = 100;
/// 5 s after SIGTERM, before SIGKILL.
const STOP_TICKS: u32 = 50;
/// 1 s after SIGKILL.
const KILL_TICKS: u32 = 10;
/// The most REJECT rules on the port `stop` takes out.
const MAX_RULES: usize = 10;

const START: &str = "lumen-remote start";
const STOP: &str = "lumen-remote stop";

/// What a finished iptables left.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// One process, as /proc shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    /// Its arguments, `/proc/PID/cmdline` split at each NUL.
    pub cmdline: Vec<String>,
    /// Its real uid, from `/proc/PID/status`.
    pub uid: Option<u32>,
}

/// The TV, as `start` and `stop` use it.
pub trait Os {
    /// A line on stdout.
    fn say(&mut self, line: &str);
    /// A line on stderr.
    fn warn(&mut self, line: &str);
    fn kill_switch(&mut self) -> bool;
    /// A real folder, root's, that no one else may write, as is every
    /// folder above it, with no link on the way.
    fn root_only(&mut self, folder: &str) -> bool;
    /// A plain file, through any link, as `[ -f ]`.
    fn is_file(&mut self, path: &str) -> bool;
    /// A file's text, capped, or `None` if it can't be read.
    fn read(&mut self, path: &str) -> Option<String>;
    fn processes(&mut self) -> Vec<Proc>;
    /// iptables with these arguments, time-boxed.
    fn iptables(&mut self, args: &[&str]) -> Result<Output, String>;
    /// Starts `program` with `args` in a session of its own, its stdout
    /// and stderr into [`OUT`], made anew. Its pid.
    fn spawn(&mut self, program: &str, args: &[String]) -> Result<u32, String>;
    /// Whether what `spawn` started still runs; false once it has ended.
    fn spawned_running(&mut self) -> bool;
    /// SIGTERM, or SIGKILL when `hard`.
    fn signal(&mut self, pid: u32, hard: bool) -> Result<(), String>;
    fn sleep(&mut self, time: Duration);
}

/// `web.conf`'s lines, as the server gets them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conf {
    pub listen: String,
    pub allow: String,
    pub names: Vec<String>,
}

impl Conf {
    /// web-start.sh's sed patterns, exactly: `listen [0-9.]*:[0-9]*`,
    /// `allow [0-9.]*/[0-9]*` and `name [a-z0-9.-]*`, whole lines, the
    /// last listen and allow and every name; any other line is passed
    /// over. Then the port must be 8443, as web-start.sh checked, and each
    /// value what the server's own flags accept (args.rs), since they go
    /// on its command line: a value the server would refuse is refused
    /// here, before the rule goes in.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (mut listen, mut allow, mut names) = (None, None, Vec::new());
        for line in text.split('\n') {
            if let Some(v) = line.strip_prefix("listen ") {
                if shaped(v, ':') {
                    listen = Some(v);
                }
            } else if let Some(v) = line.strip_prefix("allow ") {
                if shaped(v, '/') {
                    allow = Some(v);
                }
            } else if let Some(v) = line.strip_prefix("name ")
                && v.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
            {
                names.push(v);
            }
        }
        let (Some(listen), Some(allow), false) = (listen, allow, names.is_empty()) else {
            return Err(format!("{CONF} lacks listen, allow or name"));
        };
        let port = listen.rsplit_once(':').map_or("", |(_, p)| p);
        if port != PORT.to_string() {
            return Err(format!("{CONF} listens on {port}, not {PORT}"));
        }
        if listen.parse::<SocketAddrV4>().is_err() {
            return Err(format!(
                "{CONF}'s listen line is not an IPv4 address and port: {listen}"
            ));
        }
        if args::Net::parse(allow).is_err() {
            return Err(format!(
                "{CONF}'s allow line is not a network as NET/BITS: {allow}"
            ));
        }
        if let Some(bad) = names.iter().find(|n| args::check_name(n).is_err()) {
            return Err(format!(
                "{CONF}'s name line is not an address or a DNS name: \"{bad}\""
            ));
        }
        Ok(Self {
            listen: listen.to_owned(),
            allow: allow.to_owned(),
            names: names.into_iter().map(str::to_owned).collect(),
        })
    }

    /// The server's arguments, as web-start.sh gave them.
    pub fn command_line(&self) -> Vec<String> {
        let mut args = vec![
            "--listen".to_owned(),
            self.listen.clone(),
            "--allow".to_owned(),
            self.allow.clone(),
        ];
        for name in &self.names {
            args.push("--name".to_owned());
            args.push(name.clone());
        }
        args
    }
}

/// `[0-9.]*`, `sep`, then `[0-9]*`, and nothing else.
fn shaped(value: &str, sep: char) -> bool {
    value.split_once(sep).is_some_and(|(left, right)| {
        left.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && right.bytes().all(|b| b.is_ascii_digit())
    })
}

/// A lumen-remote server's command line, as status.sh, remove.sh and
/// web-stop.sh find one (`^/var/lib/lumen/remote/lumen-remote `): [`BIN`]
/// first, then any arguments. But not `start` or `stop`, this program's
/// own runs, which those scripts would count too for the moment they last.
pub fn is_server_line(cmdline: &[String]) -> bool {
    cmdline.first().is_some_and(|a| a == BIN)
        && !matches!(cmdline.get(1).map(String::as_str), Some("start" | "stop"))
}

/// A lumen-remote server: its command line, and running as root (before
/// it drops) or as uid 61101 (after). Any program can name itself
/// lumen-remote, and one that does is neither taken for a running server
/// nor signalled by root.
pub fn is_server(p: &Proc) -> bool {
    is_server_line(&p.cmdline) && matches!(p.uid, Some(uid) if uid == 0 || uid == USER.0)
}

/// `/proc/PID/cmdline` as arguments: split at each NUL, the last one
/// ending the last argument.
pub fn split_cmdline(raw: &[u8]) -> Vec<String> {
    let raw = raw.strip_suffix(b"\0").unwrap_or(raw);
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(|b| *b == 0)
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect()
}

/// The real uid in `/proc/PID/status`: its `Uid:` line's first number.
pub fn real_uid(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|uid| uid.parse().ok())
}

/// Whether a line of /etc/passwd or /etc/group has `id` as its third
/// field, as `grep "^[^:]*:[^:]*:61101:"`: the uid, or the gid.
fn third_field_is(text: &str, id: u32) -> bool {
    let id = id.to_string();
    text.split('\n').any(|line| {
        let mut fields = line.splitn(4, ':');
        fields.nth(2) == Some(id.as_str()) && fields.next().is_some()
    })
}

/// Whether a /proc/net/tcp or tcp6 table has a socket listening (state
/// `0A`) on `port`, as `netstat -lnt | grep ":8443 "` found one.
fn listens(table: &str, port: u16) -> bool {
    table.lines().skip(1).any(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        f.len() > 3
            && f[3] == "0A"
            && f[1]
                .rsplit_once(':')
                .is_some_and(|(_, p)| u16::from_str_radix(p, 16) == Ok(port))
    })
}

/// `tcp dpt:8443` followed by a space or the end of the line, as
/// `grep -E "tcp dpt:8443( |$)"`.
fn names_port(line: &str) -> bool {
    let want = format!("tcp dpt:{PORT}");
    line.match_indices(&want)
        .any(|(at, _)| matches!(line[at + want.len()..].bytes().next(), None | Some(b' ')))
}

/// `allow` as `iptables -L -n` shows a source: host bits cleared, and no
/// `/32`. web-start.sh's `ours` looked for it as written, so it missed its
/// own rule for 192.168.86.5/32 or 192.168.86.5/24.
fn listed(allow: &str) -> String {
    match args::Net::parse(allow) {
        Ok(net) if net.bits == 32 => Ipv4Addr::from(net.addr).to_string(),
        Ok(net) => format!("{}/{}", Ipv4Addr::from(net.addr), net.bits),
        Err(_) => allow.to_owned(),
    }
}

/// Ours, as web-start.sh's `ours` read `iptables -L INPUT -n`: a REJECT
/// from outside `allow` (as [`listed`]) on the port. Another rule on the
/// port (an ACCEPT someone added) doesn't count, and ours goes above it.
fn is_ours(line: &str, allow: &str) -> bool {
    line.starts_with("REJECT ")
        && line.contains(&format!("!{} ", listed(allow)))
        && names_port(line)
}

/// Any REJECT on the port, whatever network it names (the home network may
/// have changed since): `^REJECT .*tcp dpt:8443( |$)`.
fn is_reject(line: &str) -> bool {
    line.strip_prefix("REJECT ").is_some_and(names_port)
}

/// With `--line-numbers`, a REJECT on the port's number:
/// `^[0-9]+ +REJECT .*tcp dpt:8443( |$)`.
fn reject_number(line: &str) -> Option<&str> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let (num, rest) = line.split_at(digits);
    let rule = rest.trim_start_matches(' ');
    (digits > 0 && rule.len() < rest.len() && is_reject(rule)).then_some(num)
}

/// iptables' stdout when it worked, or why not, on one line.
fn run_iptables(os: &mut dyn Os, args: &[&str]) -> Result<String, String> {
    let out = os.iptables(args)?;
    if out.success {
        return Ok(out.stdout);
    }
    let why: Vec<&str> = out
        .stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    Err(if why.is_empty() {
        "it failed, and said nothing".to_owned()
    } else {
        why.join("; ")
    })
}

/// `iptables OP INPUT -p tcp --dport 8443 ! -s ALLOW -j REJECT`.
fn rule(os: &mut dyn Os, op: &str, allow: &str) -> Result<String, String> {
    let port = PORT.to_string();
    run_iptables(
        os,
        &[
            op, "INPUT", "-p", "tcp", "--dport", &port, "!", "-s", allow, "-j", "REJECT",
        ],
    )
}

/// The servers running, in pid order.
fn servers(os: &mut dyn Os) -> Vec<u32> {
    let mut pids: Vec<u32> = os
        .processes()
        .into_iter()
        .filter(is_server)
        .map(|p| p.pid)
        .collect();
    pids.sort_unstable();
    pids
}

/// `lumen-remote start`: 0 once a server runs, this one or one before.
pub fn start(os: &mut dyn Os) -> u8 {
    match check(os) {
        Ok(None) => 0,
        Ok(Some(conf)) => serve(os, &conf),
        Err(why) => {
            os.warn(&format!("{START}: {why}"));
            1
        }
    }
}

/// Steps 1 to 5: the conf to start with, or `None` when a server runs.
fn check(os: &mut dyn Os) -> Result<Option<Conf>, String> {
    if os.kill_switch() {
        return Err(format!("{KILL} exists; nothing done"));
    }
    if let Some(pid) = servers(os).first() {
        os.say(&format!(
            "{START}: lumen-remote is running already (pid {pid})"
        ));
        return Ok(None);
    }
    for f in FILES {
        let path = format!("{DIR}/{f}");
        if !os.is_file(&path) {
            return Err(format!("no {path}: tools/remote.sh web install first"));
        }
    }
    if !os.root_only(DIR) {
        return Err(format!(
            "{DIR}, or a folder above it, is a link, not root's, or others may write it; nothing done"
        ));
    }
    let conf = Conf::parse(&os.read(CONF).unwrap_or_default())?;
    let (uid, gid) = USER;
    if third_field_is(&os.read(PASSWD).unwrap_or_default(), uid) {
        return Err(format!(
            "uid {uid} is in {PASSWD}; lumen-remote needs a uid nothing on the TV uses"
        ));
    }
    if third_field_is(&os.read(GROUP).unwrap_or_default(), gid) {
        return Err(format!(
            "gid {gid} is in {GROUP}; lumen-remote needs a gid nothing on the TV uses"
        ));
    }
    if let Some(p) = os.processes().iter().find(|p| p.uid == Some(uid)) {
        return Err(format!("a process runs as uid {uid} ({})", p.pid));
    }
    for table in NET_TCP {
        if os.read(table).is_some_and(|t| listens(&t, PORT)) {
            return Err(format!("something listens on tcp {PORT} already"));
        }
    }
    Ok(Some(conf))
}

/// Steps 6 and 7: the rule, then the server.
fn serve(os: &mut dyn Os, conf: &Conf) -> u8 {
    let ours = run_iptables(os, &["-L", "INPUT", "-n"])
        .is_ok_and(|list| list.lines().any(|l| is_ours(l, &conf.allow)));
    let added = if ours {
        os.say(&format!("{START}: the {PORT} rule is already in place"));
        false
    } else if let Err(why) = rule(os, "-I", &conf.allow) {
        os.warn(&format!("{START}: iptables: {why}"));
        os.warn(&format!(
            "{START}: could not add the {PORT} rule; lumen-remote not started"
        ));
        return 1;
    } else {
        os.say(&format!(
            "{START}: rejecting tcp {PORT} from outside {}",
            conf.allow
        ));
        true
    };

    let spawned = os.spawn(BIN, &conf.command_line());
    if let Ok(pid) = spawned {
        for _ in 0..START_TICKS {
            if listening(os) || !os.spawned_running() {
                break;
            }
            os.sleep(TICK);
        }
        if os.spawned_running() && listening(os) {
            os.say(&format!(
                "{START}: lumen-remote runs (pid {pid}), at https://{}:{PORT}",
                conf.names[0]
            ));
            os.say(&format!("{START}: stop it with tools/remote.sh web stop"));
            return 0;
        }
    }
    os.warn(&format!("{START}: lumen-remote did not start:"));
    let ended = match spawned {
        Err(why) => {
            os.warn(&why);
            true
        }
        Ok(pid) => {
            for line in os.read(OUT).unwrap_or_default().lines() {
                os.warn(line);
            }
            end_spawned(os, pid)
        }
    };
    if !added {
        return 1;
    }
    // Fail closed: while what it started runs, the rule stays in front of
    // it.
    if !ended {
        os.warn(&format!(
            "{START}: the {PORT} rule stays while it runs; tools/remote.sh web stop stops it and takes the rule out"
        ));
    } else if let Err(why) = rule(os, "-D", &conf.allow) {
        os.warn(&format!("{START}: iptables: {why}"));
        os.warn(&format!(
            "{START}: the {PORT} rule is still there; tools/remote.sh web stop takes it out"
        ));
    }
    1
}

fn listening(os: &mut dyn Os) -> bool {
    os.read(OUT)
        .is_some_and(|out| out.lines().any(|l| l.starts_with(LISTENING)))
}

/// The server this start began, stopped as `stop` would: signalled only
/// while it runs, since an ended child's pid is no longer ours. Whether it
/// has ended.
fn end_spawned(os: &mut dyn Os, pid: u32) -> bool {
    for (hard, ticks) in [(false, STOP_TICKS), (true, KILL_TICKS)] {
        if !os.spawned_running() {
            return true;
        }
        let _ = os.signal(pid, hard);
        for _ in 0..ticks {
            if !os.spawned_running() {
                return true;
            }
            os.sleep(TICK);
        }
    }
    os.warn(&format!(
        "{START}: lumen-remote (pid {pid}) still runs after SIGKILL"
    ));
    false
}

/// Waits up to `ticks` for every server to end.
fn wait_gone(os: &mut dyn Os, ticks: u32) {
    for _ in 0..ticks {
        if servers(os).is_empty() {
            return;
        }
        os.sleep(TICK);
    }
}

fn pid_list(pids: &[u32]) -> String {
    pids.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// `lumen-remote stop`: 0 when no server and no REJECT on the port is left.
pub fn stop(os: &mut dyn Os) -> u8 {
    let mut failed = false;
    let pids = servers(os);
    if pids.is_empty() {
        os.say(&format!("{STOP}: lumen-remote was not running"));
    } else {
        for pid in pids {
            let _ = os.signal(pid, false);
        }
        wait_gone(os, STOP_TICKS);
        let left = servers(os);
        if !left.is_empty() {
            for &pid in &left {
                let _ = os.signal(pid, true);
            }
            wait_gone(os, KILL_TICKS);
        }
        let still = servers(os);
        if still.is_empty() {
            os.say(&format!("{STOP}: lumen-remote stopped"));
        } else {
            os.warn(&format!(
                "{STOP}: FAILED to stop lumen-remote (pid {}): it outlived SIGKILL",
                pid_list(&still)
            ));
            failed = true;
        }
    }

    for _ in 0..MAX_RULES {
        let list = match run_iptables(os, &["-L", "INPUT", "-n", "--line-numbers"]) {
            Ok(list) => list,
            Err(why) => {
                os.warn(&format!("{STOP}: iptables: {why}"));
                break;
            }
        };
        let Some(num) = list.lines().find_map(reject_number) else {
            break;
        };
        if let Err(why) = run_iptables(os, &["-D", "INPUT", num]) {
            os.warn(&format!("{STOP}: iptables: {why}"));
            break;
        }
    }
    match run_iptables(os, &["-L", "INPUT", "-n"]) {
        Ok(list) if !list.lines().any(is_reject) => {
            os.say(&format!("{STOP}: no {PORT} rule"));
        }
        Ok(_) => {
            os.warn(&format!("{STOP}: FAILED to take out the {PORT} rule"));
            failed = true;
        }
        Err(why) => {
            os.warn(&format!("{STOP}: iptables: {why}"));
            os.warn(&format!(
                "{STOP}: FAILED to check that no {PORT} rule is left"
            ));
            failed = true;
        }
    }
    u8::from(failed)
}
