//! Privacy stage S2's home-network rules (docs/specs/privacy.md: "The home
//! network", layer 7, P9 and P10): `INPUT` rules rejecting, from everything
//! but loopback, the TV's tcp ports nobody at home uses. Each group of ports
//! is its own switch, `ports <group> on` in lumend.conf (`ports:<group>` to
//! `tools/lumend.sh`), and every group is off by default: closing a port
//! that casting might use is tier C in docs/safety.md, so each group is
//! tried by hand, with a casting check, before the owner's yes.
//!
//! | Group | Ports | Decided |
//! |---|---|---|
//! | `gateway` | tcp 3000 and 3001, the second-screen gateway behind xinetd | P10 |
//! | `airplay` | tcp 7000 | P9 |
//! | `homekit` | the port `/usr/sbin/homekit` listens on | P9 |
//! | `dlna` | the tcp ports `/usr/sbin/upnpd` listens on | keep unless nobody casts by DLNA |
//!
//! **Found, not named.** HomeKit's port and the DLNA ports move between
//! boots (b9.md, "Ports"), and both programs are dynamic luna services the
//! hub may start again at any time. So their ports are looked up at every
//! round: the listening tcp and tcp6 sockets outside loopback
//! (`/proc/net/tcp`, `tcp6`) whose inodes a process of the program holds
//! (`/proc/<pid>/fd`), a process being the program's when `/proc/<pid>/exe`
//! leads to it, and a socket counting only if its uid (the tables' `uid`
//! column) is that process's real uid (`/proc/<pid>/status`). docs/device
//! doesn't say which uid either program runs as, so no uid is named here.
//! A program that doesn't run, or listens on nothing, is said so in the
//! status and gets no rule until a later round finds it; its rules stay,
//! unless another program listens on their port now. One that moved has
//! its old ports' rules taken out, and a rule that won't come out is held
//! as leaving, in the note, and tried again each round. Whatever is found,
//! the ports the household uses ([`KEEP`]) are never closed.
//!
//! **The rules.** One a port, as S1's for 11111:
//! `-p tcp --dport N ! -i lo -j REJECT`, inserted at the top of `INPUT`. A
//! port inside the ephemeral range (`ip_local_port_range`, 32768 to 60999
//! on the B9) also matches `--syn`, so only connections from outside are
//! refused, never the replies to the TV's own (privacy.md, layer 7); if the
//! range can't be read, every rule matches `--syn`. The B9's kernel has no
//! comment, multiport or connection-state match (the survey of 2026-10-28),
//! so the rules are stateless and one a port.
//!
//! **IPv6.** No `ip6tables`. HomeKit listens on a tcp6 socket: the IPv4 rule
//! covers its IPv4 side, since IPv4 connections to `::` pass IPv4's
//! netfilter. The B9 has `/usr/sbin/ip6tables`, but its kernel has no IPv6
//! netfilter (no `/proc/net/ip6_tables_names`, no `CONFIG_IP6_NF_*`), so
//! nothing can close the IPv6 side: HomeKit's port stays reachable over
//! IPv6 whenever the TV has an IPv6 address on the LAN (it had one on
//! `wlan0` in the survey of 2026-10-28, before IPv6 was switched off in
//! LG's settings; privacy.md, layer 6). The status says so if an interface
//! other than loopback has an IPv6 address.
//!
//! **Rounds.** Rules are added once, then checked on S1's rounds (every
//! 10 s for ten minutes, then every five): a rule gone, after LG's own
//! iptables changes for example, is put back and logged. After any rule is
//! added the chain is listed again, and a rule iptables took that the
//! listing doesn't show (an iptables printing other than this module reads)
//! stops its group with its rules taken out, so no copies pile up.
//!
//! **Undo.** Exactly lumend's rules: lumend's shape on a group's port, by
//! lumend's own spec first (every copy), then whatever of that shape the
//! listing still shows, by the spec `iptables -S INPUT` prints for it.
//! Never by number: another program's `-I` in between would shift the
//! numbers onto S1's rule or R4's. The ports are the fixed ones, the ones
//! the programs listen on now, and every port lumend added a rule for this
//! boot, which it notes in `ports.rules` in its own folder with the boot's
//! id: so a rule left on a port a program has since left still goes. The
//! kill switch and the daemon's exit take out the rules it holds. An
//! iptables step that fails is tried once more a second later, as
//! lumen-guard's supervisor does, for the xtables lock. Nothing outlasts the
//! next boot: iptables lives in RAM, and a note from another boot is void.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::fsat::{Dir, check_private, open_regular, read_capped};
use crate::paths::{DIR, PORTS_NAME, Root};
use crate::run::{Program, Runner};

/// How a group's ports are known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Find {
    /// Always these.
    Fixed(&'static [u16]),
    /// The tcp ports this program listens on outside loopback, now.
    Program(&'static str),
}

/// Ports behind one switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Group {
    /// Its switch: `ports <name> on` in lumend.conf.
    pub name: &'static str,
    pub find: Find,
}

pub const GROUPS: &[Group] = &[
    Group {
        name: "gateway",
        find: Find::Fixed(&[3000, 3001]),
    },
    Group {
        name: "airplay",
        find: Find::Fixed(&[7000]),
    },
    Group {
        name: "homekit",
        find: Find::Program("/usr/sbin/homekit"),
    },
    Group {
        name: "dlna",
        find: Find::Program("/usr/sbin/upnpd"),
    },
];

/// The group named `name`.
pub fn group(name: &str) -> Option<&'static Group> {
    GROUPS.iter().find(|g| g.name == name)
}

/// The groups' names, one space apart, for messages.
pub fn names() -> String {
    GROUPS.iter().map(|g| g.name).collect::<Vec<_>>().join(" ")
}

/// Ports never closed, whatever program is found on them: those privacy.md
/// keeps (SSH, the TV's own DNS, Lumen Remote, Netflix, DIAL), and S1's
/// 11111, whose rule is S1's to take out.
pub const KEEP: [u16; 7] = [22, 53, 8443, 9080, 11111, 18181, 36866];

/// The most ports one program may hold (upnpd held six): more, and its
/// sockets are not what they were, so none is taken.
const MAX_FOUND: usize = 16;
/// The most copies of one rule taken out by lumend's spec, and the most
/// rules taken out by the spec `iptables -S` prints, in one go.
const MAX_COPIES: usize = 10;
/// The wait before an iptables step that failed is tried again: the xtables
/// lock is held a moment at a time (lumen-guard's supervisor waits as long).
#[cfg(not(test))]
const RETRY_PAUSE: Duration = Duration::from_secs(1);
#[cfg(test)]
const RETRY_PAUSE: Duration = Duration::ZERO;
pub const RANGE_FILE: &str = "/proc/sys/net/ipv4/ip_local_port_range";
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";
const IF_INET6: &str = "/proc/net/if_inet6";
/// The socket tables, and whether each is IPv6's.
const TABLES: [(&str, bool); 2] = [("/proc/net/tcp", false), ("/proc/net/tcp6", true)];
/// The most read of one socket table: a line is 150 bytes.
const MAX_TABLE: usize = 1 << 20;
const MAX_PROCS: usize = 8192;
const MAX_FDS: usize = 4096;
/// `ports.rules`: its size, and the rules read from it.
const MAX_NOTE_BYTES: usize = 4 << 10;
const MAX_NOTED: usize = 64;

/// One of lumend's rules: `-p tcp --dport PORT [--syn] ! -i lo -j REJECT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rule {
    pub port: u16,
    /// New connections only: for a port inside the ephemeral range.
    pub syn: bool,
}

impl Rule {
    /// `port`'s rule: `--syn` inside `range`, and when no range is known.
    pub fn for_port(port: u16, range: Option<(u16, u16)>) -> Self {
        Self {
            port,
            syn: range.is_none_or(|(lo, hi)| (lo..=hi).contains(&port)),
        }
    }

    /// iptables' words after `-I`, `-D` or `-C`.
    pub fn args(self) -> Vec<String> {
        let mut args: Vec<String> = ["INPUT", "-p", "tcp", "--dport"]
            .map(str::to_owned)
            .to_vec();
        args.push(self.port.to_string());
        if self.syn {
            args.push("--syn".to_owned());
        }
        args.extend(["!", "-i", "lo", "-j", "REJECT"].map(str::to_owned));
        args
    }

    pub fn describe(self) -> String {
        format!("tcp {}{}", self.port, if self.syn { " --syn" } else { "" })
    }
}

/// `tcp 3000, 3001, 40404 --syn`.
fn describe(rules: &BTreeSet<Rule>) -> String {
    let words: Vec<String> = rules
        .iter()
        .map(|r| format!("{}{}", r.port, if r.syn { " --syn" } else { "" }))
        .collect();
    format!("tcp {}", words.join(", "))
}

fn join<'a>(ports: impl IntoIterator<Item = &'a u16>) -> String {
    ports
        .into_iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// What iptables said on stderr, on one line.
fn said(stderr: &str) -> String {
    let words = crate::log::clean(stderr.trim());
    if words.is_empty() {
        "it failed, and said nothing".to_owned()
    } else {
        words
    }
}

/// `step`, and once more after [`RETRY_PAUSE`] if it fails.
fn retried<T>(mut step: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    step().or_else(|_| {
        std::thread::sleep(RETRY_PAUSE);
        step()
    })
}

/// `iptables ARGS`: its stdout, or what it said if it failed.
fn iptables(runner: &dyn Runner, args: &[&str]) -> Result<String, String> {
    let out = runner.run(Program::Iptables, args)?;
    if out.success {
        Ok(out.stdout)
    } else {
        Err(said(&out.stderr))
    }
}

/// `iptables OP …` with `rule`'s words, once.
fn change_once(runner: &dyn Runner, op: &str, rule: Rule) -> Result<(), String> {
    let words = rule.args();
    let mut args = vec![op];
    args.extend(words.iter().map(String::as_str));
    iptables(runner, &args).map(drop)
}

/// `iptables OP …` with `rule`'s words, tried again once if it fails.
fn change(runner: &dyn Runner, op: &str, rule: Rule) -> Result<(), String> {
    retried(|| change_once(runner, op, rule))
}

/// The rule a line of `iptables -L INPUT -n -v` shows, if it is one of
/// lumend's shape: REJECT, tcp, in on anything but `lo`, any source and
/// destination, one destination port, `--syn` or not, iptables' default
/// reject, and nothing else. As iptables prints it:
///
/// ```text
///  pkts bytes target     prot opt in     out     source               destination
///     0     0 REJECT     tcp  --  !lo    *       0.0.0.0/0            0.0.0.0/0            tcp dpt:40404 flags:0x17/0x02 reject-with icmp-port-unreachable
/// ```
fn shape(line: &str) -> Option<Rule> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let [
        _pkts,
        _bytes,
        "REJECT",
        "tcp",
        "--",
        "!lo",
        "*",
        "0.0.0.0/0",
        "0.0.0.0/0",
        "tcp",
        dpt,
        rest @ ..,
    ] = words.as_slice()
    else {
        return None;
    };
    let port = dpt.strip_prefix("dpt:")?;
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port.parse().ok()?;
    let syn = match rest {
        ["flags:0x17/0x02", "reject-with", "icmp-port-unreachable"] => true,
        ["reject-with", "icmp-port-unreachable"] => false,
        _ => return None,
    };
    Some(Rule { port, syn })
}

/// lumend's rules in `INPUT`, as `iptables -L INPUT -n -v` shows them.
fn listed(runner: &dyn Runner) -> Result<BTreeSet<Rule>, String> {
    let text = iptables(runner, &["-L", "INPUT", "-n", "-v"])
        .map_err(|e| format!("iptables -L failed: {e}"))?;
    Ok(text.lines().filter_map(shape).collect())
}

/// The rule a line of `iptables -S INPUT` is, with its spec after `-A `
/// (which `-D` takes as it is: the shape has no quoted word), if it is one
/// of lumend's shape. As iptables saves it:
///
/// ```text
/// -A INPUT ! -i lo -p tcp -m tcp --dport 40404 --tcp-flags FIN,SYN,RST,ACK SYN -j REJECT --reject-with icmp-port-unreachable
/// ```
fn saved(line: &str) -> Option<(Rule, &str)> {
    let spec = line.strip_prefix("-A ")?;
    let words: Vec<&str> = spec.split_whitespace().collect();
    let [
        "INPUT",
        "!",
        "-i",
        "lo",
        "-p",
        "tcp",
        "-m",
        "tcp",
        "--dport",
        port,
        rest @ ..,
    ] = words.as_slice()
    else {
        return None;
    };
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port.parse().ok()?;
    let syn = match rest {
        [
            "--tcp-flags",
            "FIN,SYN,RST,ACK",
            "SYN",
            "-j",
            "REJECT",
            "--reject-with",
            "icmp-port-unreachable",
        ] => true,
        ["-j", "REJECT", "--reject-with", "icmp-port-unreachable"] => false,
        _ => return None,
    };
    Some((Rule { port, syn }, spec))
}

/// What [`take_out`] did.
#[derive(Debug)]
struct Out {
    /// How many rules it deleted, and which of lumend's shape.
    n: usize,
    deleted: BTreeSet<Rule>,
    /// The ports still holding one of lumend's rules after, as `INPUT`'s
    /// listing shows them; why that isn't known, if it couldn't be listed.
    left: Result<BTreeSet<u16>, String>,
    /// Why one the listing shows wasn't deleted.
    trouble: Option<String>,
}

impl Out {
    /// Of `rules`, those the listing after shows gone: none, if it
    /// couldn't be listed.
    fn gone(&self, rules: &BTreeSet<Rule>) -> BTreeSet<Rule> {
        match &self.left {
            Ok(left) => rules
                .iter()
                .filter(|r| !left.contains(&r.port))
                .copied()
                .collect(),
            Err(_) => BTreeSet::new(),
        }
    }

    /// Why a rule isn't seen gone, on one line.
    fn why(&self) -> String {
        match (&self.left, &self.trouble) {
            (Err(e), _) => format!("not checked: {e}"),
            (Ok(_), Some(t)) => t.clone(),
            (Ok(_), None) => "still in INPUT".to_owned(),
        }
    }

    /// What was done, a line each, for `lumend undo ports` and the exit.
    fn lines(&self) -> Vec<String> {
        let clean = matches!(&self.left, Ok(left) if left.is_empty());
        let mut lines = vec![match self.n {
            0 if clean => "ports: no rule of lumend's to take out".to_owned(),
            0 => "ports: took out no rule".to_owned(),
            n => format!(
                "ports: took out {n} rule(s) of lumend's: {}",
                describe(&self.deleted)
            ),
        }];
        match &self.left {
            Ok(left) if !left.is_empty() => lines.push(format!(
                "ports: FAILED: still in INPUT: tcp {}{}",
                join(left),
                self.trouble
                    .as_ref()
                    .map(|t| format!(" ({t})"))
                    .unwrap_or_default()
            )),
            Ok(_) => {}
            Err(e) => lines.push(format!("ports: not checked: {e}")),
        }
        lines
    }
}

/// `rules` out of `INPUT`: each by lumend's own spec, every copy; then
/// whatever of lumend's shape the listing still shows on their ports (one a
/// busy lock kept, or one added in another way that lists the same), each
/// by the spec `iptables -S INPUT` prints for it. A delete by spec can't
/// hit another rule if the chain changes in between, as a number could.
/// Each listing, and each delete of the second kind, is tried again once.
fn take_out(runner: &dyn Runner, rules: &BTreeSet<Rule>) -> Out {
    let ports: BTreeSet<u16> = rules.iter().map(|r| r.port).collect();
    let mut out = Out {
        n: 0,
        deleted: BTreeSet::new(),
        left: Ok(BTreeSet::new()),
        trouble: None,
    };
    // A failure here is most often the end of the copies; what else it
    // was, the listing below finds.
    for &rule in rules {
        for _ in 0..MAX_COPIES {
            if change_once(runner, "-D", rule).is_err() {
                break;
            }
            out.n += 1;
            out.deleted.insert(rule);
        }
    }
    for pass in 0..=MAX_COPIES {
        let left: BTreeSet<Rule> = match retried(|| listed(runner)) {
            Ok(all) => all
                .into_iter()
                .filter(|r| ports.contains(&r.port))
                .collect(),
            Err(e) => {
                out.left = Err(e);
                return out;
            }
        };
        out.left = Ok(left.iter().map(|r| r.port).collect());
        if left.is_empty() || pass == MAX_COPIES {
            return out;
        }
        let found = retried(|| iptables(runner, &["-S", "INPUT"])).map(|text| {
            text.lines()
                .filter_map(saved)
                .find(|(r, _)| left.contains(r))
                .map(|(r, spec)| (r, spec.to_owned()))
        });
        let (rule, spec) = match found {
            Ok(Some(found)) => found,
            Ok(None) => {
                out.trouble =
                    Some("iptables -S INPUT shows none of them in lumend's shape".to_owned());
                return out;
            }
            Err(e) => {
                out.trouble = Some(format!("iptables -S failed: {e}"));
                return out;
            }
        };
        let mut args = vec!["-D"];
        args.extend(spec.split_whitespace());
        if let Err(e) = retried(|| iptables(runner, &args)) {
            out.trouble = Some(format!("iptables -D {spec} failed: {e}"));
            return out;
        }
        out.n += 1;
        out.deleted.insert(rule);
    }
    out
}

/// A small file under `root` (in `/proc`), at most `max` bytes, cut at its
/// last whole line if longer.
fn read_small(root: &Root, path: &str, max: usize) -> Option<String> {
    let mut file = open_regular(&root.path(path)).ok()?;
    let (bytes, over) = read_capped(&mut file, max).ok()?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if over {
        text.truncate(text.rfind('\n').map_or(0, |i| i + 1));
    }
    Some(text)
}

/// The ephemeral range, if it reads as two ports, the low one first.
pub fn read_range(root: &Root) -> Option<(u16, u16)> {
    let text = read_small(root, RANGE_FILE, 64)?;
    let mut words = text.split_whitespace();
    let lo: u16 = words.next()?.parse().ok()?;
    let hi: u16 = words.next()?.parse().ok()?;
    (lo <= hi && words.next().is_none()).then_some((lo, hi))
}

/// The boot's id, which a note must carry to count.
fn boot_id(root: &Root) -> String {
    read_small(root, BOOT_ID, 64)
        .map(|t| t.trim().to_owned())
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 40
                && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

/// The interfaces other than loopback with an IPv6 address.
fn v6_interfaces(root: &Root) -> Vec<String> {
    let Some(text) = read_small(root, IF_INET6, 64 << 10) else {
        return Vec::new();
    };
    let names: BTreeSet<&str> = text
        .lines()
        .filter_map(|l| l.split_whitespace().nth(5))
        .filter(|n| {
            *n != "lo"
                && n.len() <= 16
                && n.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        .collect();
    names.into_iter().map(str::to_owned).collect()
}

/// A listening socket outside loopback, and the uid the table gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Socket {
    port: u16,
    inode: u64,
    uid: u32,
}

/// Whether a socket table's address is loopback's. The kernel prints each
/// 32-bit word in the CPU's order, little-endian on the B9 as on a PC, so
/// 127.0.0.1 is `0100007F`; IPv6's loopback is `::1`, or IPv4's mapped.
fn loopback(addr: &str, v6: bool) -> Option<bool> {
    let addr = addr.to_ascii_uppercase();
    if !addr.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match (v6, addr.len()) {
        (false, 8) => Some(addr.ends_with("7F")),
        (true, 32) => Some(
            addr == "00000000000000000000000001000000"
                || (addr.starts_with("0000000000000000FFFF0000") && addr.ends_with("7F")),
        ),
        _ => None,
    }
}

/// A line of `/proc/net/tcp` or `tcp6`, if it is a socket listening
/// outside loopback.
fn socket_line(line: &str, v6: bool) -> Option<Socket> {
    let words: Vec<&str> = line.split_whitespace().collect();
    if words.len() < 10 || words[3] != "0A" {
        return None;
    }
    let (addr, port) = words[1].split_once(':')?;
    if loopback(addr, v6)? {
        return None;
    }
    Some(Socket {
        port: u16::from_str_radix(port, 16).ok()?,
        inode: words[9].parse().ok()?,
        uid: words[7].parse().ok()?,
    })
}

fn listening(root: &Root) -> Vec<Socket> {
    let mut sockets = Vec::new();
    for (table, v6) in TABLES {
        if let Some(text) = read_small(root, table, MAX_TABLE) {
            sockets.extend(text.lines().skip(1).filter_map(|l| socket_line(l, v6)));
        }
    }
    sockets
}

/// `socket:[12345]`'s inode.
fn socket_inode(link: &Path) -> Option<u64> {
    link.to_str()?
        .strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

/// A process holding a socket: its executable and its real uid.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Owner {
    exe: PathBuf,
    uid: u32,
}

impl Owner {
    /// `/usr/sbin/xinetd (uid 0)`, and the socket's uid if it differs.
    fn describe(&self, socket_uid: u32) -> String {
        if self.uid == socket_uid {
            format!("{} (uid {})", self.exe.display(), self.uid)
        } else {
            format!(
                "{} (uid {}, the socket's uid {socket_uid})",
                self.exe.display(),
                self.uid
            )
        }
    }
}

/// A process's real uid, from `/proc/<pid>/status`.
fn real_uid(root: &Root, pid: &str) -> Option<u32> {
    let text = read_small(root, &format!("/proc/{pid}/status"), 8 << 10)?;
    text.lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// The sockets held by the processes running `program` (every process,
/// with `None`), each with every process that holds it; and how many
/// processes ran it. A process whose real uid can't be read holds none.
fn holders(root: &Root, program: Option<&str>) -> (usize, BTreeMap<u64, BTreeSet<Owner>>) {
    let mut procs = 0;
    let mut sockets: BTreeMap<u64, BTreeSet<Owner>> = BTreeMap::new();
    let Ok(dir) = std::fs::read_dir(root.path("/proc")) else {
        return (procs, sockets);
    };
    for entry in dir.take(MAX_PROCS).flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let Ok(exe) = std::fs::read_link(root.path(&format!("/proc/{pid}/exe"))) else {
            continue;
        };
        if program.is_some_and(|p| exe != Path::new(p)) {
            continue;
        }
        procs += 1;
        let Some(uid) = real_uid(root, pid) else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(root.path(&format!("/proc/{pid}/fd"))) else {
            continue;
        };
        let owner = Owner { exe, uid };
        for fd in fds.take(MAX_FDS).flatten() {
            if let Some(inode) = std::fs::read_link(fd.path())
                .ok()
                .and_then(|l| socket_inode(&l))
            {
                sockets.entry(inode).or_default().insert(owner.clone());
            }
        }
    }
    (procs, sockets)
}

/// Every listening socket outside loopback, and every process holding one:
/// who listens on a port.
struct Scan {
    sockets: Vec<Socket>,
    owners: BTreeMap<u64, BTreeSet<Owner>>,
}

impl Scan {
    fn read(root: &Root) -> Self {
        Self {
            sockets: listening(root),
            owners: holders(root, None).1,
        }
    }

    fn on(&self, port: u16) -> Vec<&Socket> {
        self.sockets.iter().filter(|s| s.port == port).collect()
    }

    /// Every holder of the sockets on `port`, one after another; `None` if
    /// nothing listens there.
    fn who(&self, port: u16) -> Option<String> {
        let on = self.on(port);
        if on.is_empty() {
            return None;
        }
        let names: BTreeSet<String> = on
            .iter()
            .flat_map(|s| match self.owners.get(&s.inode) {
                Some(owners) if !owners.is_empty() => {
                    owners.iter().map(|o| o.describe(s.uid)).collect()
                }
                _ => vec![format!("a program not found (the socket's uid {})", s.uid)],
            })
            .collect();
        Some(names.into_iter().collect::<Vec<_>>().join(", "))
    }

    /// Who listens on `port`, if a process other than `program`'s does (a
    /// process of it counts under the socket's uid only) and `program`
    /// doesn't. A socket whose holder isn't seen says nothing: it may be
    /// `program`'s, in a process going away.
    fn other_than(&self, port: u16, program: &str) -> Option<String> {
        let mut other = false;
        for s in self.on(port) {
            let Some(owners) = self.owners.get(&s.inode) else {
                continue;
            };
            if owners
                .iter()
                .any(|o| o.exe == Path::new(program) && o.uid == s.uid)
            {
                return None;
            }
            other |= !owners.is_empty();
        }
        if other { self.who(port) } else { None }
    }
}

/// What a program's lookup found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// No process runs it.
    NotRunning,
    /// It runs, and listens on no tcp port outside loopback under its own
    /// uid; how many of the sockets it holds there are another uid's.
    NoPort(usize),
    /// More ports than [`MAX_FOUND`]: none is taken.
    TooMany(usize),
    /// Its ports, in order.
    Ports(Vec<u16>),
}

impl Found {
    fn why(&self, program: &str) -> String {
        match self {
            Self::NotRunning => format!("not found: {program} doesn't run"),
            Self::NoPort(0) => {
                format!("not found: {program} listens on no tcp port outside loopback")
            }
            Self::NoPort(n) => format!(
                "not found: {program} listens on no tcp port outside loopback under its own uid ({n} socket(s) it holds are another uid's, none taken)"
            ),
            Self::TooMany(n) => {
                format!("refused: {program} listens on {n} tcp ports, more than {MAX_FOUND}")
            }
            Self::Ports(ports) => format!("{program} listens on tcp {}", join(ports)),
        }
    }
}

/// The tcp ports `program` listens on outside loopback: those of the
/// sockets a process of it holds, whose uid is that process's real uid.
pub fn found(root: &Root, program: &str) -> Found {
    let (procs, held) = holders(root, Some(program));
    if procs == 0 {
        return Found::NotRunning;
    }
    let mut ports = BTreeSet::new();
    let mut other_uid = 0;
    for s in listening(root) {
        let Some(owners) = held.get(&s.inode) else {
            continue;
        };
        if owners.iter().any(|o| o.uid == s.uid) {
            ports.insert(s.port);
        } else {
            other_uid += 1;
        }
    }
    match ports.len() {
        0 => Found::NoPort(other_uid),
        n if n > MAX_FOUND => Found::TooMany(n),
        _ => Found::Ports(ports.into_iter().collect()),
    }
}

/// The rules noted in `ports.rules` as added this boot: none if the note
/// is missing, from another boot, not root's own plain file, or in a folder
/// that isn't root's alone. A line in `lines` if it held more than
/// [`MAX_NOTED`].
fn noted(root: &Root, lines: &mut Vec<String>) -> BTreeSet<Rule> {
    let read = || -> Option<String> {
        let me = crate::sys::os::euid();
        let dir = Dir::open_path(&root.path(DIR)).ok()?;
        check_private(&dir.meta().ok()?, me, DIR).ok()?;
        let name = OsStr::new(PORTS_NAME);
        let meta = dir.stat_opt(name).ok()??;
        if !meta.is_file() || meta.uid != me || meta.shared_write() {
            return None;
        }
        let mut file = dir.open_read(name).ok()?;
        let (bytes, over) = read_capped(&mut file, MAX_NOTE_BYTES).ok()?;
        (!over).then(|| String::from_utf8_lossy(&bytes).into_owned())
    };
    let Some(text) = read() else {
        return BTreeSet::new();
    };
    let mut entries = text.lines();
    if entries.next() != Some(format!("boot {}", boot_id(root)).as_str()) {
        return BTreeSet::new();
    }
    let entries: Vec<&str> = entries.collect();
    if entries.len() > MAX_NOTED {
        lines.push(format!(
            "ports: {PORTS_NAME} holds {} lines; only the first {MAX_NOTED} read",
            entries.len()
        ));
    }
    entries
        .into_iter()
        .take(MAX_NOTED)
        .filter_map(|l| {
            let words: Vec<&str> = l.split_whitespace().collect();
            let (port, syn) = match words.as_slice() {
                [port] => (port, false),
                [port, "syn"] => (port, true),
                _ => return None,
            };
            Some(Rule {
                port: port.parse().ok()?,
                syn,
            })
        })
        .collect()
}

/// `ports.rules` rewritten whole to hold `rules`, under this boot's id;
/// removed when there are none. A line in `lines` for any past
/// [`MAX_NOTED`], which it can't hold.
fn write_note(root: &Root, rules: &BTreeSet<Rule>, lines: &mut Vec<String>) -> Result<(), String> {
    let dir = Dir::open_path(&root.path(DIR)).map_err(|e| format!("{DIR}: {e}"))?;
    check_private(
        &dir.meta().map_err(|e| e.to_string())?,
        crate::sys::os::euid(),
        DIR,
    )?;
    let name = OsStr::new(PORTS_NAME);
    if rules.is_empty() {
        return match dir.unlink(name) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    let mut text = format!("boot {}\n", boot_id(root));
    for r in rules.iter().take(MAX_NOTED) {
        text.push_str(&format!("{}{}\n", r.port, if r.syn { " syn" } else { "" }));
    }
    if rules.len() > MAX_NOTED {
        let past: BTreeSet<Rule> = rules.iter().skip(MAX_NOTED).copied().collect();
        lines.push(format!(
            "ports: {PORTS_NAME} holds {MAX_NOTED} rules at most; not noted: {}, which `lumend undo ports` finds only on a group's port",
            describe(&past)
        ));
    }
    let tmp = OsStr::new("ports.rules.new");
    let _ = dir.unlink(tmp);
    let mut file = dir.create(tmp, 0o600).map_err(|e| e.to_string())?;
    file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    dir.rename(tmp, name).map_err(|e| e.to_string())
}

/// The note brought from `before` to `after`: what was taken out forgotten,
/// what was added noted, and the rest (a `try`'s) kept. Whether it was
/// written.
fn renote(
    root: &Root,
    before: &BTreeSet<Rule>,
    after: &BTreeSet<Rule>,
    lines: &mut Vec<String>,
) -> bool {
    if before == after {
        return true;
    }
    let mut all = noted(root, lines);
    for r in before.difference(after) {
        all.remove(r);
    }
    all.extend(after.iter().copied());
    match write_note(root, &all, lines) {
        Ok(()) => true,
        Err(e) => {
            lines.push(format!("ports: {PORTS_NAME} not written: {e}"));
            false
        }
    }
}

fn range_line(range: Option<(u16, u16)>) -> String {
    match range {
        Some((lo, hi)) => {
            format!(
                "ports: the ephemeral range is {lo}-{hi}; a rule for a port inside it matches --syn"
            )
        }
        None => "ports: the ephemeral range can't be read; every rule matches --syn".to_owned(),
    }
}

fn v6_line(v6: &[String]) -> String {
    if v6.is_empty() {
        "ports: no IPv6 address outside loopback".to_owned()
    } else {
        format!(
            "ports: an IPv6 address on {}: a tcp6 socket's IPv6 side stays open (no IPv6 netfilter in this kernel)",
            v6.join(", ")
        )
    }
}

/// A group switched on, as this run holds it.
#[derive(Debug)]
struct Held {
    group: &'static Group,
    /// Its rules in place, as this run knows them.
    rules: BTreeSet<Rule>,
    /// Rules it let go (its program left their port, or another program
    /// listens there now) that didn't come out: tried again each round,
    /// kept in the note, and taken out with the rest at the exit.
    leaving: BTreeSet<Rule>,
    /// Its line in the status file, after `ports <group>: `.
    status: String,
    /// Stopped: a rule it added didn't show (`check_added`).
    failed: bool,
}

impl Held {
    /// The status, and a log line when it changes.
    fn set(&mut self, status: String, lines: &mut Vec<String>) {
        if status != self.status {
            lines.push(format!("ports {}: {status}", self.group.name));
            self.status = status;
        }
    }

    /// Every rule it answers for: in place, and leaving.
    fn all(&self) -> BTreeSet<Rule> {
        self.rules.union(&self.leaving).copied().collect()
    }

    /// What its status adds while a rule it let go won't come out.
    fn leaving_note(&self) -> String {
        if self.leaving.is_empty() {
            String::new()
        } else {
            format!(
                "; FAILED to take out {}: trying again each round",
                describe(&self.leaving)
            )
        }
    }

    /// `go`'s rules let go, each with why: out of `INPUT`, and forgotten
    /// only once a fresh listing shows them gone; until then each is held
    /// as leaving. A port another group holds (`others`) keeps its rule,
    /// which that group answers for.
    fn let_go(
        &mut self,
        go: &BTreeMap<Rule, String>,
        others: &BTreeSet<u16>,
        runner: &dyn Runner,
        lines: &mut Vec<String>,
    ) {
        let name = self.group.name;
        let mut out_now = BTreeSet::new();
        for (&rule, why) in go {
            if others.contains(&rule.port) {
                self.rules.remove(&rule);
                self.leaving.remove(&rule);
                lines.push(format!(
                    "ports {name}: {}: {why}; its rule stays, another group's too",
                    rule.describe()
                ));
            } else {
                out_now.insert(rule);
            }
        }
        if out_now.is_empty() {
            return;
        }
        let out = take_out(runner, &out_now);
        let gone = out.gone(&out_now);
        for (rule, why) in go.iter().filter(|(r, _)| out_now.contains(r)) {
            self.rules.remove(rule);
            if gone.contains(rule) {
                self.leaving.remove(rule);
                let what = if out.deleted.iter().any(|r| r.port == rule.port) {
                    "its rule taken out"
                } else {
                    "its rule was gone already"
                };
                lines.push(format!("ports {name}: {}: {why}; {what}", rule.describe()));
            } else if self.leaving.insert(*rule) {
                lines.push(format!(
                    "ports {name}: {}: {why}; FAILED to take its rule out ({}); trying again each round",
                    rule.describe(),
                    out.why()
                ));
            }
        }
    }
}

/// The `ports` part: the groups switched on, held round after round.
#[derive(Debug)]
pub struct Ports {
    held: Vec<Held>,
    range: Option<(u16, u16)>,
    v6: Vec<String>,
    /// The rules this run last brought the note to.
    noted: BTreeSet<Rule>,
}

impl Ports {
    /// The groups in `on` (names from [`GROUPS`]), none held yet.
    pub fn new(root: &Root, on: &BTreeSet<&str>) -> Self {
        Self {
            held: GROUPS
                .iter()
                .filter(|g| on.contains(g.name))
                .map(|group| Held {
                    group,
                    rules: BTreeSet::new(),
                    leaving: BTreeSet::new(),
                    status: "starting".to_owned(),
                    failed: false,
                })
                .collect(),
            range: read_range(root),
            v6: v6_interfaces(root),
            noted: BTreeSet::new(),
        }
    }

    /// Whether any group is still held: more rounds are due.
    pub fn live(&self) -> bool {
        self.held.iter().any(|h| !h.failed)
    }

    fn rules(&self) -> BTreeSet<Rule> {
        self.held.iter().flat_map(Held::all).collect()
    }

    /// Whether this run answers for no rule, in place or leaving: after
    /// [`Ports::remove`], that every one came out.
    pub fn holds_none(&self) -> bool {
        self.rules().is_empty()
    }

    /// One round: each group's rules looked for in `INPUT`, and added or
    /// put back where they are not; a program's ports looked up again, and
    /// the rules it no longer needs let go. A line for each thing done or
    /// changed.
    pub fn round(&mut self, root: &Root, runner: &dyn Runner) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.live() {
            return lines;
        }
        let listed = match listed(runner) {
            Ok(listed) => listed,
            Err(e) => {
                for h in self.held.iter_mut().filter(|h| !h.failed) {
                    h.set(
                        format!("waiting: {e}; looking again next round"),
                        &mut lines,
                    );
                }
                return lines;
            }
        };
        let range = self.range;
        // The ports each group answers for as the round starts.
        let held_ports: Vec<BTreeSet<u16>> = self
            .held
            .iter()
            .map(|h| h.all().iter().map(|r| r.port).collect())
            .collect();
        let mut scan: Option<Scan> = None;
        let mut added = Vec::new();
        for (i, h) in self.held.iter_mut().enumerate() {
            if h.failed {
                continue;
            }
            let others: BTreeSet<u16> = held_ports
                .iter()
                .enumerate()
                .filter(|&(j, _)| j != i)
                .flat_map(|(_, ports)| ports.iter().copied())
                .collect();
            let name = h.group.name;
            let (ports, program) = match h.group.find {
                Find::Fixed(ports) => (ports.to_vec(), None),
                Find::Program(path) => match found(root, path) {
                    Found::Ports(found) => (found, Some(path)),
                    other => {
                        // Rules on ports nothing listens on now are kept:
                        // the program may come back on them. One on a port
                        // another program listens on now goes.
                        let scan = scan.get_or_insert_with(|| Scan::read(root));
                        let mut go: BTreeMap<Rule, String> = h
                            .rules
                            .iter()
                            .filter_map(|&r| {
                                scan.other_than(r.port, path)
                                    .map(|who| (r, format!("{who} listens on it now")))
                            })
                            .collect();
                        for &r in &h.leaving {
                            go.entry(r).or_insert_with(|| format!("{path} left it"));
                        }
                        h.let_go(&go, &others, runner, &mut lines);
                        let stay: BTreeSet<Rule> = h.rules.intersection(&listed).copied().collect();
                        let rules = if stay.is_empty() {
                            "no rule".to_owned()
                        } else {
                            format!("its rules stay: {}", describe(&stay))
                        };
                        h.set(
                            format!(
                                "{}; {rules}{}; looking again each round",
                                other.why(path),
                                h.leaving_note()
                            ),
                            &mut lines,
                        );
                        continue;
                    }
                },
            };
            let (kept_open, ports): (Vec<u16>, Vec<u16>) =
                ports.into_iter().partition(|p| KEEP.contains(p));
            let want: BTreeSet<Rule> = ports.iter().map(|&p| Rule::for_port(p, range)).collect();
            // A program that moved: the ports it left lose their rules,
            // and a rule that didn't come out before is tried again.
            let who = program.unwrap_or("its program");
            let go: BTreeMap<Rule, String> = h
                .all()
                .into_iter()
                .filter(|r| !want.contains(r))
                .map(|r| (r, format!("{who} left it")))
                .collect();
            h.leaving.retain(|r| !want.contains(r));
            h.let_go(&go, &others, runner, &mut lines);
            let mut status = String::new();
            let mut in_place = BTreeSet::new();
            for &rule in &want {
                if listed.contains(&rule) {
                    if h.rules.insert(rule) {
                        lines.push(format!(
                            "ports {name}: {}: the rule was in place already",
                            rule.describe()
                        ));
                    }
                    in_place.insert(rule);
                    continue;
                }
                match change(runner, "-I", rule) {
                    Ok(()) => {
                        let what = if h.rules.insert(rule) {
                            "rejected from the LAN"
                        } else {
                            "the rule was gone; put back"
                        };
                        lines.push(format!("ports {name}: {}: {what}", rule.describe()));
                        added.push((i, rule));
                        in_place.insert(rule);
                    }
                    // Held still, so the next round tries it again.
                    Err(e) => {
                        status.push_str(&format!("FAILED to add {}: {e}; ", rule.describe()));
                    }
                }
            }
            if in_place.is_empty() {
                status.push_str("no rule in place");
            } else {
                status.push_str(&format!("in place: {}", describe(&in_place)));
            }
            if let Some(path) = program {
                status.push_str(&format!(", found as {path}'s"));
            }
            if !kept_open.is_empty() {
                status.push_str(&format!(
                    "; tcp {} left open: the household uses it",
                    join(&kept_open)
                ));
            }
            status.push_str(&h.leaving_note());
            h.set(status, &mut lines);
        }
        if !added.is_empty() {
            self.check_added(runner, &added, &mut lines);
        }
        self.renote(root, &mut lines);
        lines
    }

    /// The note brought to the rules this run answers for now; if it can't
    /// be written, it is tried again the next time.
    fn renote(&mut self, root: &Root, lines: &mut Vec<String>) {
        let after = self.rules();
        if renote(root, &self.noted, &after, lines) {
            self.noted = after;
        }
    }

    /// The rules just added, looked for in a fresh listing. One iptables
    /// took that the listing doesn't show would be added again each round,
    /// so its group stops, with its rules taken out.
    fn check_added(
        &mut self,
        runner: &dyn Runner,
        added: &[(usize, Rule)],
        lines: &mut Vec<String>,
    ) {
        let shown = match listed(runner) {
            Ok(shown) => shown,
            Err(e) => {
                lines.push(format!("ports: the rules just added not checked: {e}"));
                return;
            }
        };
        for (i, h) in self.held.iter_mut().enumerate() {
            let unseen: BTreeSet<Rule> = added
                .iter()
                .filter(|(j, r)| *j == i && !shown.contains(r))
                .map(|&(_, r)| r)
                .collect();
            if unseen.is_empty() {
                continue;
            }
            // One `-D` each: copies the listing can't show can't be counted.
            for &rule in &unseen {
                if change(runner, "-D", rule).is_ok() {
                    h.rules.remove(&rule);
                }
            }
            let seen: BTreeSet<Rule> = h.all().difference(&unseen).copied().collect();
            if !seen.is_empty() {
                let out = take_out(runner, &seen);
                lines.extend(out.lines());
                for r in out.gone(&seen) {
                    h.rules.remove(&r);
                    h.leaving.remove(&r);
                }
            }
            h.failed = true;
            h.set(
                format!(
                    "FAILED, stopped: iptables took {} but INPUT's listing doesn't show it, so it would be added again each round; taken out",
                    describe(&unseen)
                ),
                lines,
            );
        }
    }

    /// The status file's lines: one for each group switched on, then what
    /// leaves a port less closed than its line says.
    pub fn status(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .held
            .iter()
            .map(|h| format!("ports {}: {}", h.group.name, h.status))
            .collect();
        if self.range.is_none() {
            lines.push(range_line(None));
        }
        if !self.v6.is_empty() {
            lines.push(v6_line(&self.v6));
        }
        lines
    }

    /// Every rule this run answers for taken out: the kill switch's and
    /// the daemon's exit. [`Ports::holds_none`] after says whether every
    /// one came out.
    pub fn remove(&mut self, root: &Root, runner: &dyn Runner) -> Vec<String> {
        let rules = self.rules();
        if rules.is_empty() {
            return vec!["ports: no rule of this run's to take out".to_owned()];
        }
        let out = take_out(runner, &rules);
        let mut lines = out.lines();
        let gone = out.gone(&rules);
        for h in &mut self.held {
            h.rules.retain(|r| !gone.contains(r));
            h.leaving.retain(|r| !gone.contains(r));
            h.status = if h.rules.is_empty() && h.leaving.is_empty() {
                "taken out".to_owned()
            } else {
                format!("FAILED to take out {} ({})", describe(&h.all()), out.why())
            };
        }
        self.noted.extend(rules.iter().copied());
        self.renote(root, &mut lines);
        lines
    }
}

/// `lumend undo ports`: every rule of lumend's taken out, of every group,
/// whether the daemon or a `try` added it, as the header says.
pub fn undo(root: &Root, runner: &dyn Runner) -> Vec<String> {
    let mut lines = Vec::new();
    let mut ports = BTreeSet::new();
    for g in GROUPS {
        match g.find {
            Find::Fixed(fixed) => ports.extend(fixed.iter().copied()),
            Find::Program(path) => match found(root, path) {
                Found::Ports(found) => ports.extend(found),
                other => lines.push(format!("ports {}: {}", g.name, other.why(path))),
            },
        }
    }
    let note = noted(root, &mut lines);
    ports.extend(note.iter().map(|r| r.port));
    // Never one of the household's, nor S1's, whatever a note says.
    ports.retain(|p| !KEEP.contains(p));
    let rules: BTreeSet<Rule> = ports
        .iter()
        .flat_map(|&port| [false, true].map(|syn| Rule { port, syn }))
        .collect();
    let out = take_out(runner, &rules);
    lines.extend(out.lines());
    let gone = out.gone(&rules);
    let still: BTreeSet<Rule> = note.difference(&gone).copied().collect();
    if still != note
        && let Err(e) = write_note(root, &still, &mut lines)
    {
        lines.push(format!("ports: {PORTS_NAME} not written: {e}"));
    }
    lines
}

/// What `lumend check` says of the part, changing nothing: the range,
/// IPv6, the note, and each group's ports with every process listening on
/// each (and its uid) and whether lumend's rule is in.
pub fn look(root: &Root, runner: &dyn Runner) -> Vec<String> {
    let range = read_range(root);
    let mut lines = vec![range_line(range), v6_line(&v6_interfaces(root))];
    let note = noted(root, &mut lines);
    if !note.is_empty() {
        lines.push(format!("ports: added this boot: {}", describe(&note)));
    }
    let listed = listed(runner);
    if let Err(e) = &listed {
        lines.push(format!("ports: {e}"));
    }
    let scan = Scan::read(root);
    for g in GROUPS {
        let ports = match g.find {
            Find::Fixed(fixed) => fixed.to_vec(),
            Find::Program(path) => match found(root, path) {
                Found::Ports(found) => found,
                other => {
                    lines.push(format!("ports {}: {}", g.name, other.why(path)));
                    continue;
                }
            },
        };
        for port in ports {
            let rule = Rule::for_port(port, range);
            let who = scan
                .who(port)
                .map_or_else(|| "nothing listens".to_owned(), |w| format!("{w} listens"));
            let rule_state = match &listed {
                Ok(l) if l.contains(&rule) => "lumend's rule is in",
                Ok(l) if l.iter().any(|r| r.port == port) => {
                    "a rule of lumend's is in, --syn or not unlike this range says"
                }
                Ok(_) => "no rule",
                Err(_) => "rules unknown",
            };
            let keep = if KEEP.contains(&port) {
                "; kept open whatever: the household uses it"
            } else {
                ""
            };
            lines.push(format!(
                "ports {}: {}: {who}; {rule_state}{keep}",
                g.name,
                rule.describe()
            ));
        }
    }
    lines
}

/// An `INPUT` chain kept in memory, for the tests here and the daemon's.
#[cfg(test)]
pub mod fake {
    use super::*;
    use crate::run::Output;
    use std::sync::Mutex;

    /// A rule in the chain: its words after `-I INPUT`, how `-L -n -v`
    /// shows it after the counters, how `-S` prints it after `-A `, and
    /// whether `-D` by lumend's spec misses it (a rule added in some other
    /// way that lists the same; its `-S` spec still hits it).
    #[derive(Debug, Clone)]
    pub struct Entry {
        pub spec: String,
        pub shown: String,
        pub saved: String,
        pub hidden: bool,
    }

    /// iptables' `INPUT`: `-I` of lumend's rules, `-D` by spec (lumend's,
    /// or the one `-S` prints), `-L INPUT -n -v` printed as iptables prints
    /// it, and `-S INPUT`. It logs every call.
    #[derive(Debug, Default)]
    pub struct FakeIptables {
        pub chain: Mutex<Vec<Entry>>,
        pub log: Mutex<Vec<String>>,
        /// `-I` works, but the listing shows the rule in another shape.
        pub unlisted_adds: Mutex<bool>,
        /// `-L` and `-S` fail.
        pub list_fails: Mutex<bool>,
        pub add_fails: Mutex<bool>,
        /// The next this many `-I` and `-D` fail, as with the xtables lock
        /// held.
        pub busy: Mutex<usize>,
        /// Inserted at the top just after the next `-S` answers: another
        /// program's `-I` between a listing and a delete.
        pub after_save: Mutex<Vec<Entry>>,
    }

    /// lumend's rule, as `-L -n -v` shows it after the counters.
    pub fn shown(rule: Rule) -> String {
        format!(
            "REJECT     tcp  --  !lo    *       0.0.0.0/0            0.0.0.0/0            tcp dpt:{}{} reject-with icmp-port-unreachable",
            rule.port,
            if rule.syn { " flags:0x17/0x02" } else { "" }
        )
    }

    /// lumend's rule, as `-S` prints it after `-A `.
    pub fn saved_spec(rule: Rule) -> String {
        format!(
            "INPUT ! -i lo -p tcp -m tcp --dport {}{} -j REJECT --reject-with icmp-port-unreachable",
            rule.port,
            if rule.syn {
                " --tcp-flags FIN,SYN,RST,ACK SYN"
            } else {
                ""
            }
        )
    }

    /// S1's rule for 11111, which has lumend's shape.
    pub const S1_SPEC: &str = "INPUT -p tcp --dport 11111 ! -i lo -j REJECT";
    /// Lumen Remote's rule for 8443 (R4), which hasn't.
    pub const R4_SPEC: &str = "INPUT -p tcp --dport 8443 ! -s 192.168.50.0/24 -j REJECT";
    pub const R4_SHOWN: &str = "REJECT     tcp  --  *      *      !192.168.50.0/24      0.0.0.0/0            tcp dpt:8443 reject-with icmp-port-unreachable";
    pub const R4_SAVED: &str = "INPUT ! -s 192.168.50.0/24 -p tcp -m tcp --dport 8443 -j REJECT --reject-with icmp-port-unreachable";

    impl FakeIptables {
        pub fn ran(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }

        /// The calls that started with `prefix`.
        pub fn ran_like(&self, prefix: &str) -> Vec<String> {
            self.ran()
                .into_iter()
                .filter(|l| l.starts_with(prefix))
                .collect()
        }

        /// A rule at the end of the chain.
        pub fn seed(&self, spec: &str, shown: &str, saved: &str, hidden: bool) {
            self.chain.lock().unwrap().push(Entry {
                spec: spec.to_owned(),
                shown: shown.to_owned(),
                saved: saved.to_owned(),
                hidden,
            });
        }

        pub fn seed_ours(&self, rule: Rule, hidden: bool) {
            self.seed(
                &rule.args().join(" "),
                &shown(rule),
                &saved_spec(rule),
                hidden,
            );
        }

        /// S1's and R4's rules, which nothing here may touch.
        pub fn seed_others(&self) {
            let s1 = Rule {
                port: 11111,
                syn: false,
            };
            self.seed(S1_SPEC, &shown(s1), &saved_spec(s1), false);
            self.seed(R4_SPEC, R4_SHOWN, R4_SAVED, false);
        }

        /// The specs in the chain, in order.
        pub fn specs(&self) -> Vec<String> {
            self.chain
                .lock()
                .unwrap()
                .iter()
                .map(|e| e.spec.clone())
                .collect()
        }

        /// lumend's rules in the chain, by their specs.
        pub fn ours(&self) -> BTreeSet<Rule> {
            self.specs()
                .iter()
                .filter_map(|s| {
                    let words: Vec<&str> = s.split(' ').collect();
                    let port: u16 = words.get(4)?.parse().ok()?;
                    let rule = Rule {
                        port,
                        syn: words.contains(&"--syn"),
                    };
                    (rule.args().join(" ") == *s && port != 11111).then_some(rule)
                })
                .collect()
        }

        /// Everything gone, as an `iptables -F INPUT` of LG's would leave it.
        pub fn flush(&self) {
            self.chain.lock().unwrap().clear();
        }

        fn listing(&self) -> String {
            let mut out = String::from("Chain INPUT (policy ACCEPT 5358K packets, 8017M bytes)\n");
            out.push_str(
                " pkts bytes target     prot opt in     out     source               destination         \n",
            );
            for (i, e) in self.chain.lock().unwrap().iter().enumerate() {
                // Counters as iptables shortens them.
                let (pkts, bytes) = if i % 2 == 0 {
                    ("0", "0")
                } else {
                    ("12K", "620K")
                };
                out.push_str(&format!("{pkts:>5} {bytes:>5} {}\n", e.shown));
            }
            out
        }

        fn saving(&self) -> String {
            let mut out = String::from("-P INPUT ACCEPT\n");
            for e in self.chain.lock().unwrap().iter() {
                out.push_str(&format!("-A {}\n", e.saved));
            }
            out
        }

        /// Whether this change meets the lock.
        fn meets_busy(&self) -> bool {
            let mut busy = self.busy.lock().unwrap();
            if *busy == 0 {
                return false;
            }
            *busy -= 1;
            true
        }
    }

    fn answer(success: bool, stdout: String, stderr: &str) -> Result<Output, String> {
        Ok(Output {
            success,
            stdout,
            stderr: stderr.to_owned(),
        })
    }

    const LOCKED: &str = "Another app is currently holding the xtables lock. Perhaps you want to use the -w option?\n";

    impl Runner for FakeIptables {
        fn run(&self, program: Program, args: &[&str]) -> Result<Output, String> {
            self.log
                .lock()
                .unwrap()
                .push(format!("{} {}", program.name(), args.join(" ")));
            if program != Program::Iptables {
                return Err("no fake answer".to_owned());
            }
            match args {
                ["-L", "INPUT", "-n", "-v"] | ["-S", "INPUT"] => {
                    if *self.list_fails.lock().unwrap() {
                        return answer(
                            false,
                            String::new(),
                            "iptables: Resource temporarily unavailable.\n",
                        );
                    }
                    let text = if args[0] == "-S" {
                        let text = self.saving();
                        let late: Vec<Entry> = self.after_save.lock().unwrap().drain(..).collect();
                        let mut chain = self.chain.lock().unwrap();
                        for e in late {
                            chain.insert(0, e);
                        }
                        text
                    } else {
                        self.listing()
                    };
                    answer(true, text, "")
                }
                ["-I", "INPUT", rest @ ..] => {
                    let spec = format!("INPUT {}", rest.join(" "));
                    let rule = rest
                        .get(3)
                        .and_then(|p| p.parse::<u16>().ok())
                        .map(|port| Rule {
                            port,
                            syn: rest.contains(&"--syn"),
                        });
                    let Some(rule) = rule.filter(|r| r.args().join(" ") == spec) else {
                        return answer(false, String::new(), "iptables: not a rule of lumend's\n");
                    };
                    if self.meets_busy() {
                        return answer(false, String::new(), LOCKED);
                    }
                    if *self.add_fails.lock().unwrap() {
                        return answer(
                            false,
                            String::new(),
                            "iptables: No chain/target/match by that name.\n",
                        );
                    }
                    let shown = if *self.unlisted_adds.lock().unwrap() {
                        format!(
                            "REJECT tcp -- !lo * 0.0.0.0/0 0.0.0.0/0 tcp dpt:{} (printed otherwise)",
                            rule.port
                        )
                    } else {
                        shown(rule)
                    };
                    self.chain.lock().unwrap().insert(
                        0,
                        Entry {
                            spec,
                            shown,
                            saved: saved_spec(rule),
                            hidden: false,
                        },
                    );
                    answer(true, String::new(), "")
                }
                ["-D", "INPUT", rest @ ..] => {
                    if self.meets_busy() {
                        return answer(false, String::new(), LOCKED);
                    }
                    let spec = format!("INPUT {}", rest.join(" "));
                    let mut chain = self.chain.lock().unwrap();
                    match chain
                        .iter()
                        .position(|e| (!e.hidden && e.spec == spec) || e.saved == spec)
                    {
                        Some(i) => {
                            chain.remove(i);
                            answer(true, String::new(), "")
                        }
                        None => answer(
                            false,
                            String::new(),
                            "iptables: Bad rule (does a matching rule exist in that chain?).\n",
                        ),
                    }
                }
                _ => answer(false, String::new(), "iptables: unknown arguments\n"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{self, FakeIptables, R4_SPEC, S1_SPEC, saved_spec, shown};
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    const HOMEKIT: &str = "/usr/sbin/homekit";
    const UPNPD: &str = "/usr/sbin/upnpd";
    const BOOT_A: &str = "0f1e2d3c-4b5a-4978-8796-a5b4c3d2e1f0";
    const BOOT_B: &str = "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";

    /// A made-up `/proc` and root's folder under a scratch root: the range,
    /// the boot's id, two socket tables, and processes holding sockets.
    struct Procs {
        base: PathBuf,
        root: Root,
    }

    impl Drop for Procs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    impl Procs {
        fn new(tag: &str) -> Self {
            let base = crate::fsat::scratch(tag);
            let root = Root::at(&base);
            for d in ["proc/net", "proc/sys/net/ipv4", "proc/sys/kernel/random"] {
                std::fs::create_dir_all(base.join(d)).unwrap();
            }
            let dir = root.path(DIR);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let p = Self { base, root };
            p.write("proc/sys/net/ipv4/ip_local_port_range", "32768\t60999\n");
            p.boot(BOOT_A);
            let head = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
            p.write("proc/net/tcp", head);
            p.write("proc/net/tcp6", head);
            p
        }

        fn write(&self, path: &str, text: &str) {
            std::fs::write(self.base.join(path), text).unwrap();
        }

        fn boot(&self, id: &str) {
            self.write("proc/sys/kernel/random/boot_id", &format!("{id}\n"));
        }

        /// A socket in a table, root's: listening (`0A`) or not, on any
        /// address or loopback.
        fn socket(&self, v6: bool, port: u16, inode: u64, state: &str, loopback: bool) {
            self.socket_as(v6, port, inode, state, loopback, 0);
        }

        /// A socket in a table under `uid`.
        fn socket_as(
            &self,
            v6: bool,
            port: u16,
            inode: u64,
            state: &str,
            loopback: bool,
            uid: u32,
        ) {
            let addr = match (v6, loopback) {
                (false, false) => "00000000",
                (false, true) => "0100007F",
                (true, false) => "00000000000000000000000000000000",
                (true, true) => "00000000000000000000000001000000",
            };
            let zero = if v6 { "0".repeat(32) } else { "0".repeat(8) };
            let table = self
                .base
                .join(if v6 { "proc/net/tcp6" } else { "proc/net/tcp" });
            let mut text = std::fs::read_to_string(&table).unwrap();
            let n = text.lines().count() - 1;
            text.push_str(&format!(
                "{n:>4}: {addr}:{port:04X} {zero}:0000 {state} 00000000:00000000 00:00000000 00000000 {uid:>5}        0 {inode} 1 0000000000000000 100 0 0 10 0\n"
            ));
            std::fs::write(table, text).unwrap();
        }

        fn listen(&self, v6: bool, port: u16, inode: u64) {
            self.socket(v6, port, inode, "0A", false);
        }

        fn listen_as(&self, v6: bool, port: u16, inode: u64, uid: u32) {
            self.socket_as(v6, port, inode, "0A", false, uid);
        }

        /// A process of root's running `exe`, holding stdin and the sockets
        /// `inodes`.
        fn process(&self, pid: u32, exe: &str, inodes: &[u64]) {
            self.process_as(pid, exe, 0, inodes);
        }

        /// A process running `exe` with the real uid `uid`.
        fn process_as(&self, pid: u32, exe: &str, uid: u32, inodes: &[u64]) {
            let dir = self.base.join(format!("proc/{pid}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("fd")).unwrap();
            std::fs::write(
                dir.join("status"),
                format!(
                    "Name:\tfake\nState:\tS (sleeping)\nPid:\t{pid}\nUid:\t{uid}\t0\t0\t0\nGid:\t0\t0\t0\t0\n"
                ),
            )
            .unwrap();
            symlink(exe, dir.join("exe")).unwrap();
            symlink("/dev/null", dir.join("fd/0")).unwrap();
            for (n, inode) in inodes.iter().enumerate() {
                symlink(
                    format!("socket:[{inode}]"),
                    dir.join(format!("fd/{}", n + 3)),
                )
                .unwrap();
            }
        }

        fn gone(&self, pid: u32) {
            std::fs::remove_dir_all(self.base.join(format!("proc/{pid}"))).unwrap();
        }

        fn ports(&self, on: &[&str]) -> Ports {
            Ports::new(&self.root, &on.iter().copied().collect())
        }

        fn note_text(&self) -> Option<String> {
            std::fs::read_to_string(self.root.path(DIR).join(PORTS_NAME)).ok()
        }
    }

    fn rule(port: u16, syn: bool) -> Rule {
        Rule { port, syn }
    }

    fn rules(list: &[(u16, bool)]) -> BTreeSet<Rule> {
        list.iter().map(|&(p, s)| rule(p, s)).collect()
    }

    fn noted_now(root: &Root) -> BTreeSet<Rule> {
        noted(root, &mut Vec::new())
    }

    #[test]
    fn each_group_has_its_rules() {
        let p = Procs::new("ports-groups");
        // HomeKit on a tcp6 socket inside the range; upnpd on three tcp
        // ports below it and one on loopback; another program on 1204.
        p.listen(true, 40404, 501);
        p.process(310, HOMEKIT, &[501]);
        for (port, inode) in [(1201, 601), (1202, 602), (1203, 603)] {
            p.listen(false, port, inode);
        }
        p.socket(false, 45000, 604, "0A", true);
        p.process(320, UPNPD, &[601, 602, 603, 604]);
        p.listen(false, 1204, 701);
        p.process(330, "/usr/sbin/xinetd", &[701]);
        let ipt = FakeIptables::default();
        ipt.seed_others();
        let mut ports = p.ports(&["gateway", "airplay", "homekit", "dlna"]);
        ports.round(&p.root, &ipt);
        assert_eq!(
            ipt.ours(),
            rules(&[
                (3000, false),
                (3001, false),
                (7000, false),
                (40404, true),
                (1201, false),
                (1202, false),
                (1203, false),
            ])
        );
        assert!(
            ipt.ran()
                .contains(&"iptables -I INPUT -p tcp --dport 3000 ! -i lo -j REJECT".to_owned())
        );
        assert!(ipt.ran().contains(
            &"iptables -I INPUT -p tcp --dport 40404 --syn ! -i lo -j REJECT".to_owned()
        ));
        assert!(ipt.specs().contains(&S1_SPEC.to_owned()));
        assert!(ipt.specs().contains(&R4_SPEC.to_owned()));
    }

    #[test]
    fn syn_only_inside_the_ephemeral_range() {
        let range = Some((32768, 60999));
        for (port, syn) in [
            (3000, false),
            (32767, false),
            (32768, true),
            (40404, true),
            (60999, true),
            (61000, false),
        ] {
            assert_eq!(Rule::for_port(port, range).syn, syn, "{port}");
        }
        // No range known: --syn always, which never hits a reply.
        assert!(Rule::for_port(3000, None).syn);
        assert_eq!(
            rule(40404, true).args().join(" "),
            "INPUT -p tcp --dport 40404 --syn ! -i lo -j REJECT"
        );
        assert_eq!(
            rule(3000, false).args().join(" "),
            "INPUT -p tcp --dport 3000 ! -i lo -j REJECT"
        );

        let p = Procs::new("ports-range");
        assert_eq!(read_range(&p.root), range);
        p.write("proc/sys/net/ipv4/ip_local_port_range", "60999 32768\n");
        assert_eq!(read_range(&p.root), None);
        p.write("proc/sys/net/ipv4/ip_local_port_range", "garbage\n");
        let ipt = FakeIptables::default();
        let mut ports = p.ports(&["gateway"]);
        ports.round(&p.root, &ipt);
        assert_eq!(ipt.ours(), rules(&[(3000, true), (3001, true)]));
        assert!(ports.status().iter().any(|l| l.contains("can't be read")));
    }

    #[test]
    fn homekit_found_not_found_and_found_later() {
        let p = Procs::new("ports-homekit");
        let ipt = FakeIptables::default();
        let mut ports = p.ports(&["homekit"]);
        let lines = ports.round(&p.root, &ipt);
        assert_eq!(
            lines,
            [
                "ports homekit: not found: /usr/sbin/homekit doesn't run; no rule; looking again each round"
            ]
        );
        assert!(ipt.ran_like("iptables -I").is_empty());
        // Running, but listening on nothing yet.
        p.process(310, HOMEKIT, &[]);
        let lines = ports.round(&p.root, &ipt);
        assert!(lines[0].contains("listens on no tcp port"), "{lines:?}");
        // The same again: nothing logged twice.
        assert!(ports.round(&p.root, &ipt).is_empty());
        // Found later.
        p.listen(true, 40404, 501);
        p.process(310, HOMEKIT, &[501]);
        let lines = ports.round(&p.root, &ipt);
        assert_eq!(
            lines,
            [
                "ports homekit: tcp 40404 --syn: rejected from the LAN",
                "ports homekit: in place: tcp 40404 --syn, found as /usr/sbin/homekit's",
            ]
        );
        assert_eq!(ipt.ours(), rules(&[(40404, true)]));
        // Gone again: its rule stays, and says so.
        p.gone(310);
        let lines = ports.round(&p.root, &ipt);
        assert!(
            lines[0].contains("doesn't run; its rules stay: tcp 40404 --syn"),
            "{lines:?}"
        );
        assert_eq!(ipt.ours(), rules(&[(40404, true)]));
    }

    #[test]
    fn a_program_that_moved_has_its_old_rule_taken_out() {
        let p = Procs::new("ports-moved");
        p.listen(true, 40404, 501);
        p.process(310, HOMEKIT, &[501]);
        let ipt = FakeIptables::default();
        let mut ports = p.ports(&["homekit"]);
        ports.round(&p.root, &ipt);
        p.listen(true, 41414, 502);
        p.process(311, HOMEKIT, &[502]);
        p.gone(310);
        let lines = ports.round(&p.root, &ipt);
        assert!(
            lines.contains(
                &"ports homekit: tcp 40404 --syn: /usr/sbin/homekit left it; its rule taken out"
                    .to_owned()
            ),
            "{lines:?}"
        );
        assert_eq!(ipt.ours(), rules(&[(41414, true)]));
    }

    #[test]
    fn a_moved_rule_that_wont_come_out_is_held_and_tried_again() {
        let p = Procs::new("ports-leaving");
        p.listen(true, 40404, 501);
        p.process(310, HOMEKIT, &[501]);
        let ipt = FakeIptables::default();
        ipt.seed_others();
        let mut ports = p.ports(&["homekit"]);
        ports.round(&p.root, &ipt);
        // HomeKit moves while the lock is held for each delete: once by
        // lumend's spec, twice by the spec -S prints.
        p.listen(true, 41414, 502);
        p.process(310, HOMEKIT, &[502]);
        *ipt.busy.lock().unwrap() = 3;
        let lines = ports.round(&p.root, &ipt);
        let failed = lines
            .iter()
            .find(|l| l.starts_with("ports homekit: tcp 40404 --syn: /usr/sbin/homekit left it; "))
            .unwrap_or_else(|| panic!("{lines:#?}"));
        assert!(
            failed.contains("; FAILED to take its rule out (iptables -D INPUT ! -i lo -p tcp -m tcp --dport 40404 --tcp-flags FIN,SYN,RST,ACK SYN -j REJECT --reject-with icmp-port-unreachable failed: Another app is currently holding the xtables lock")
                && failed.ends_with("; trying again each round"),
            "{failed}"
        );
        assert_eq!(
            ports.status()[0],
            "ports homekit: in place: tcp 41414 --syn, found as /usr/sbin/homekit's; FAILED to take out tcp 40404 --syn: trying again each round"
        );
        // Not forgotten: still in the note, for the exit and for undo.
        assert_eq!(ipt.ours(), rules(&[(40404, true), (41414, true)]));
        assert_eq!(noted_now(&p.root), rules(&[(40404, true), (41414, true)]));
        // The same next round: tried again, logged once.
        *ipt.busy.lock().unwrap() = 3;
        assert!(ports.round(&p.root, &ipt).is_empty());
        // The lock free, the next round takes it out.
        let lines = ports.round(&p.root, &ipt);
        assert_eq!(
            lines,
            [
                "ports homekit: tcp 40404 --syn: /usr/sbin/homekit left it; its rule taken out",
                "ports homekit: in place: tcp 41414 --syn, found as /usr/sbin/homekit's",
            ]
        );
        assert_eq!(ipt.ours(), rules(&[(41414, true)]));
        assert_eq!(noted_now(&p.root), rules(&[(41414, true)]));
        // A rule still leaving at the exit goes with the rest.
        p.listen(true, 42424, 503);
        p.process(310, HOMEKIT, &[503]);
        *ipt.busy.lock().unwrap() = 3;
        ports.round(&p.root, &ipt);
        assert_eq!(ipt.ours(), rules(&[(41414, true), (42424, true)]));
        let lines = ports.remove(&p.root, &ipt);
        assert_eq!(
            lines,
            ["ports: took out 2 rule(s) of lumend's: tcp 41414 --syn, 42424 --syn"]
        );
        assert!(ports.holds_none());
        assert_eq!(ipt.specs(), [S1_SPEC, R4_SPEC]);
        assert!(p.note_text().is_none());
    }

    #[test]
    fn a_moved_rule_its_spec_misses_goes_by_the_spec_iptables_prints() {
        let p = Procs::new("ports-moved-hidden");
        p.listen(true, 40404, 501);
        p.process(310, HOMEKIT, &[501]);
        let ipt = FakeIptables::default();
        // Listed as lumend's, taken over, but lumend's spec misses it.
        ipt.seed_ours(rule(40404, true), true);
        let mut ports = p.ports(&["homekit"]);
        let lines = ports.round(&p.root, &ipt);
        assert_eq!(
            lines[0],
            "ports homekit: tcp 40404 --syn: the rule was in place already"
        );
        p.listen(true, 41414, 502);
        p.process(310, HOMEKIT, &[502]);
        let lines = ports.round(&p.root, &ipt);
        assert!(
            lines.contains(
                &"ports homekit: tcp 40404 --syn: /usr/sbin/homekit left it; its rule taken out"
                    .to_owned()
            ),
            "{lines:#?}"
        );
        assert_eq!(ipt.ours(), rules(&[(41414, true)]));
        assert!(ipt.ran().contains(
            &"iptables -D INPUT ! -i lo -p tcp -m tcp --dport 40404 --tcp-flags FIN,SYN,RST,ACK SYN -j REJECT --reject-with icmp-port-unreachable".to_owned()
        ));
    }

    #[test]
    fn a_kept_rule_goes_when_another_program_listens_on_its_port() {
        let p = Procs::new("ports-taken-over");
        p.listen(true, 40404, 501);
        p.process(310, HOMEKIT, &[501]);
        let ipt = FakeIptables::default();
        let mut ports = p.ports(&["homekit"]);
        ports.round(&p.root, &ipt);
        // HomeKit gone, its socket held by nobody seen: the rule stays.
        p.gone(310);
        ports.round(&p.root, &ipt);
        assert_eq!(ipt.ours(), rules(&[(40404, true)]));
        // An AirPlay session lands on the port HomeKit left.
        p.process(320, "/usr/sbin/airplay", &[501]);
        let lines = ports.round(&p.root, &ipt);
        assert_eq!(
            lines,
            [
                "ports homekit: tcp 40404 --syn: /usr/sbin/airplay (uid 0) listens on it now; its rule taken out",
                "ports homekit: not found: /usr/sbin/homekit doesn't run; no rule; looking again each round",
            ]
        );
        assert!(ipt.ours().is_empty());
        assert!(p.note_text().is_none());
    }

    #[test]
    fn a_socket_counts_only_under_its_holders_uid() {
        let p = Procs::new("ports-uid");
        // HomeKit run by uid 1000, holding a socket root's.
        p.listen(true, 40404, 501);
        p.process_as(310, HOMEKIT, 1000, &[501]);
        assert_eq!(found(&p.root, HOMEKIT), Found::NoPort(1));
        let ipt = FakeIptables::default();
        let mut ports = p.ports(&["homekit"]);
        ports.round(&p.root, &ipt);
        assert!(ipt.ours().is_empty());
        assert_eq!(
            ports.status()[0],
            "ports homekit: not found: /usr/sbin/homekit listens on no tcp port outside loopback under its own uid (1 socket(s) it holds are another uid's, none taken); no rule; looking again each round"
        );
        // Its own socket, under its own uid, counts.
        p.listen_as(true, 41414, 502, 1000);
        p.process_as(310, HOMEKIT, 1000, &[501, 502]);
        assert_eq!(found(&p.root, HOMEKIT), Found::Ports(vec![41414]));
        // A process whose uid can't be read holds nothing.
        std::fs::remove_file(p.base.join("proc/310/status")).unwrap();
        assert_eq!(found(&p.root, HOMEKIT), Found::NoPort(0));
    }

    #[test]
    fn a_busy_lock_is_waited_out_once() {
        let p = Procs::new("ports-busy");
        let ipt = FakeIptables::default();
        ipt.seed_others();
        let mut ports = p.ports(&["gateway"]);
        // An add that meets the lock is tried again.
        *ipt.busy.lock().unwrap() = 1;
        ports.round(&p.root, &ipt);
        assert_eq!(ipt.ours(), rules(&[(3000, false), (3001, false)]));
        assert_eq!(ports.status()[0], "ports gateway: in place: tcp 3000, 3001");
        assert_eq!(ipt.ran_like("iptables -I").len(), 3);
        // Two collisions in a row at the exit leave nothing in: what the
        // deletes by lumend's spec missed goes by the spec -S prints, and a
        // delete that meets the lock again is tried again.
        *ipt.busy.lock().unwrap() = 3;
        let lines = ports.remove(&p.root, &ipt);
        assert_eq!(
            lines,
            ["ports: took out 2 rule(s) of lumend's: tcp 3000, 3001"]
        );
        assert!(ports.holds_none());
        assert_eq!(ipt.specs(), [S1_SPEC, R4_SPEC]);
        assert_eq!(ports.status()[0], "ports gateway: taken out");
        // A lock held throughout: said, and held still.
        let mut ports = p.ports(&["gateway"]);
        ports.round(&p.root, &ipt);
        *ipt.busy.lock().unwrap() = 100;
        let lines = ports.remove(&p.root, &ipt);
        assert_eq!(lines[0], "ports: took out no rule");
        assert!(
            lines[1].starts_with("ports: FAILED: still in INPUT: tcp 3000, 3001 (iptables -D INPUT ! -i lo -p tcp -m tcp --dport 3001 -j REJECT --reject-with icmp-port-unreachable failed: Another app"),
            "{lines:#?}"
        );
        assert!(!ports.holds_none());
        assert!(
            ports.status()[0].starts_with("ports gateway: FAILED to take out tcp 3000, 3001 ("),
            "{:?}",
            ports.status()
        );
        assert_eq!(noted_now(&p.root), rules(&[(3000, false), (3001, false)]));
    }

    #[test]
    fn a_rule_gone_is_put_back_and_logged() {
        let p = Procs::new("ports-back");
        let ipt = FakeIptables::default();
        let mut ports = p.ports(&["gateway"]);
        ports.round(&p.root, &ipt);
        // All in place: a quiet round, one listing, nothing added.
        let calls = ipt.ran().len();
        assert!(ports.round(&p.root, &ipt).is_empty());
        assert_eq!(ipt.ran()[calls..], ["iptables -L INPUT -n -v"]);
        // LG's own iptables changes empty the chain.
        ipt.flush();
        ipt.seed_others();
        let lines = ports.round(&p.root, &ipt);
        assert_eq!(
            lines,
            [
                "ports gateway: tcp 3000: the rule was gone; put back",
                "ports gateway: tcp 3001: the rule was gone; put back",
            ]
        );
        assert_eq!(ipt.ours(), rules(&[(3000, false), (3001, false)]));
        assert_eq!(ipt.specs().len(), 4);
    }

    #[test]
    fn a_rule_in_place_already_is_taken_over_not_added_again() {
        let p = Procs::new("ports-taken");
        let ipt = FakeIptables::default();
        ipt.seed_ours(rule(7000, false), false);
        let mut ports = p.ports(&["airplay"]);
        let lines = ports.round(&p.root, &ipt);
        assert_eq!(
            lines[0],
            "ports airplay: tcp 7000: the rule was in place already"
        );
        assert!(ipt.ran_like("iptables -I").is_empty());
        assert_eq!(ipt.specs().len(), 1);
    }

    #[test]
    fn nothing_is_added_for_a_group_that_is_off() {
        let p = Procs::new("ports-off");
        p.listen(true, 40404, 501);
        p.process(310, HOMEKIT, &[501]);
        let ipt = FakeIptables::default();
        let mut none = p.ports(&[]);
        assert!(!none.live());
        assert!(none.round(&p.root, &ipt).is_empty());
        assert!(ipt.ran().is_empty(), "not even a listing");
        assert!(none.status().is_empty());
        let mut airplay = p.ports(&["airplay"]);
        airplay.round(&p.root, &ipt);
        assert_eq!(ipt.ours(), rules(&[(7000, false)]));
    }

    #[test]
    fn status_lines_say_what_is_in_place_and_what_failed() {
        let p = Procs::new("ports-status");
        p.listen(true, 40404, 501);
        p.process(310, HOMEKIT, &[501]);
        let ipt = FakeIptables::default();
        let mut ports = p.ports(&["gateway", "homekit", "dlna"]);
        assert_eq!(
            ports.status(),
            [
                "ports gateway: starting",
                "ports homekit: starting",
                "ports dlna: starting"
            ]
        );
        ports.round(&p.root, &ipt);
        assert_eq!(
            ports.status(),
            [
                "ports gateway: in place: tcp 3000, 3001",
                "ports homekit: in place: tcp 40404 --syn, found as /usr/sbin/homekit's",
                "ports dlna: not found: /usr/sbin/upnpd doesn't run; no rule; looking again each round",
            ]
        );
        // An add that fails is said, and tried again next round.
        ipt.flush();
        *ipt.add_fails.lock().unwrap() = true;
        ports.round(&p.root, &ipt);
        assert!(
            ports.status()[0].starts_with(
                "ports gateway: FAILED to add tcp 3000: iptables: No chain/target/match by that name.; FAILED to add tcp 3001:"
            ),
            "{:?}",
            ports.status()
        );
        *ipt.add_fails.lock().unwrap() = false;
        ports.round(&p.root, &ipt);
        assert_eq!(ports.status()[0], "ports gateway: in place: tcp 3000, 3001");
        // A listing that fails: nothing added blind.
        *ipt.list_fails.lock().unwrap() = true;
        ipt.flush();
        let adds = ipt.ran_like("iptables -I").len();
        ports.round(&p.root, &ipt);
        assert_eq!(ipt.ran_like("iptables -I").len(), adds);
        assert!(ports.status()[0].starts_with("ports gateway: waiting: iptables -L failed"));
        // An IPv6 address outside loopback is said.
        p.write("proc/net/if_inet6", "fe800000000000000000000000000001 03 40 20 80 wlan0\n00000000000000000000000000000001 01 80 10 80       lo\n");
        let ports = p.ports(&["homekit"]);
        assert_eq!(
            ports.status()[1],
            "ports: an IPv6 address on wlan0: a tcp6 socket's IPv6 side stays open (no IPv6 netfilter in this kernel)"
        );
    }

    #[test]
    fn a_rule_the_listing_does_not_show_stops_its_group() {
        let p = Procs::new("ports-unseen");
        let ipt = FakeIptables::default();
        *ipt.unlisted_adds.lock().unwrap() = true;
        let mut ports = p.ports(&["gateway", "airplay"]);
        ports.round(&p.root, &ipt);
        assert!(ipt.specs().is_empty(), "taken out: {:?}", ipt.specs());
        assert!(!ports.live());
        assert!(
            ports.status()[0]
                .starts_with("ports gateway: FAILED, stopped: iptables took tcp 3000, 3001")
        );
        let adds = ipt.ran_like("iptables -I").len();
        assert!(ports.round(&p.root, &ipt).is_empty());
        assert_eq!(ipt.ran_like("iptables -I").len(), adds, "never added again");
    }

    #[test]
    fn ports_the_household_uses_are_never_closed() {
        let p = Procs::new("ports-keep");
        p.listen(false, 22, 501);
        p.listen(true, 40404, 502);
        p.process(310, HOMEKIT, &[501, 502]);
        let ipt = FakeIptables::default();
        let mut ports = p.ports(&["homekit"]);
        ports.round(&p.root, &ipt);
        assert_eq!(ipt.ours(), rules(&[(40404, true)]));
        assert!(ports.status()[0].ends_with("; tcp 22 left open: the household uses it"));
        // Nor does undo touch S1's rule, whatever the note says.
        ipt.seed_others();
        let dir = p.root.path(DIR);
        std::fs::write(
            dir.join(PORTS_NAME),
            format!("boot {BOOT_A}\n11111\n40404 syn\n"),
        )
        .unwrap();
        undo(&p.root, &ipt);
        assert_eq!(ipt.specs(), [S1_SPEC, R4_SPEC]);
    }

    #[test]
    fn undo_takes_out_exactly_lumends_rules_by_spec_then_by_the_spec_iptables_prints() {
        let p = Procs::new("ports-undo");
        let ipt = FakeIptables::default();
        ipt.seed_others();
        // A rule of someone's on 3000 in another shape: not lumend's.
        let theirs = "INPUT -p tcp --dport 3000 -s 192.168.50.7 -j REJECT";
        ipt.seed(
            theirs,
            "REJECT     tcp  --  *      *       192.168.50.7         0.0.0.0/0            tcp dpt:3000 reject-with icmp-port-unreachable",
            "INPUT -s 192.168.50.7/32 -p tcp -m tcp --dport 3000 -j REJECT --reject-with icmp-port-unreachable",
            false,
        );
        ipt.seed_ours(rule(3000, false), false);
        ipt.seed_ours(rule(3001, false), false);
        ipt.seed_ours(rule(3001, false), false);
        ipt.seed_ours(rule(7000, false), false);
        // One that lists as lumend's but that its spec misses.
        ipt.seed_ours(rule(7000, false), true);
        // Another program's rule lands at the top between the listing and
        // the delete: a number would have shifted onto S1's rule.
        let late = Rule {
            port: 11111,
            syn: false,
        };
        ipt.after_save.lock().unwrap().push(fake::Entry {
            spec: S1_SPEC.to_owned(),
            shown: shown(late),
            saved: saved_spec(late),
            hidden: false,
        });
        let lines = undo(&p.root, &ipt);
        assert_eq!(ipt.specs(), [S1_SPEC, S1_SPEC, R4_SPEC, theirs]);
        assert_eq!(
            lines.last().unwrap(),
            "ports: took out 5 rule(s) of lumend's: tcp 3000, 3001, 7000"
        );
        // The hidden one went by the spec `-S` printed, after lumend's
        // missed it; nothing went by number.
        let ran = ipt.ran();
        let by_saved = ran
            .iter()
            .position(|l| {
                l == "iptables -D INPUT ! -i lo -p tcp -m tcp --dport 7000 -j REJECT --reject-with icmp-port-unreachable"
            })
            .expect("a delete by the spec -S printed");
        assert!(
            ran[..by_saved]
                .iter()
                .any(|l| l == "iptables -D INPUT -p tcp --dport 7000 ! -i lo -j REJECT")
        );
        assert!(ran.contains(&"iptables -S INPUT".to_owned()));
        assert!(
            !ran.iter().any(|l| {
                l.strip_prefix("iptables -D INPUT ")
                    .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
            }),
            "{ran:#?}"
        );
        // Nothing left: undo again finds nothing.
        let lines = undo(&p.root, &ipt);
        assert_eq!(
            lines.last().unwrap(),
            "ports: no rule of lumend's to take out"
        );
    }

    #[test]
    fn reads_the_spec_iptables_saves() {
        assert_eq!(
            saved(&format!("-A {}", saved_spec(rule(40404, true)))),
            Some((
                rule(40404, true),
                "INPUT ! -i lo -p tcp -m tcp --dport 40404 --tcp-flags FIN,SYN,RST,ACK SYN -j REJECT --reject-with icmp-port-unreachable"
            ))
        );
        assert_eq!(
            saved(&format!("-A {}", saved_spec(rule(3000, false)))).map(|(r, _)| r),
            Some(rule(3000, false))
        );
        for other in [
            "-P INPUT ACCEPT",
            &format!("-A {}", fake::R4_SAVED),
            "-A INPUT -i lo -p tcp -m tcp --dport 3000 -j REJECT --reject-with icmp-port-unreachable",
            "-A INPUT ! -i lo -p tcp -m tcp --dport 3000 -j REJECT --reject-with tcp-reset",
            "-A INPUT ! -i lo -p tcp -m tcp --dport 3000:3001 -j REJECT --reject-with icmp-port-unreachable",
            "-A INPUT ! -i lo -p tcp -m tcp --dport 3000 -m comment --comment \"x y\" -j REJECT --reject-with icmp-port-unreachable",
            "-A OUTPUT ! -i lo -p tcp -m tcp --dport 3000 -j REJECT --reject-with icmp-port-unreachable",
        ] {
            assert_eq!(saved(other), None, "{other}");
        }
    }

    #[test]
    fn undo_finds_a_rule_left_on_a_port_the_program_has_left() {
        let p = Procs::new("ports-note");
        p.listen(true, 40404, 501);
        p.process(310, HOMEKIT, &[501]);
        let ipt = FakeIptables::default();
        // `try ports homekit`: its rule, noted for this boot.
        let mut ports = p.ports(&["homekit"]);
        ports.round(&p.root, &ipt);
        assert_eq!(
            p.note_text().unwrap(),
            format!("boot {BOOT_A}\n40404 syn\n")
        );
        // HomeKit starts again on another port before the undo.
        p.listen(true, 41414, 502);
        p.process(310, HOMEKIT, &[502]);
        undo(&p.root, &ipt);
        assert!(ipt.ours().is_empty());
        assert!(p.note_text().is_none(), "nothing left to note");
    }

    #[test]
    fn a_note_from_another_boot_is_void() {
        let p = Procs::new("ports-boot");
        let ipt = FakeIptables::default();
        let mut ports = p.ports(&["gateway"]);
        ports.round(&p.root, &ipt);
        assert_eq!(noted_now(&p.root), rules(&[(3000, false), (3001, false)]));
        p.boot(BOOT_B);
        assert!(noted_now(&p.root).is_empty());
        // Nor is a note others could write read, nor one in a folder others
        // could write, as none is written there.
        p.boot(BOOT_A);
        assert!(!noted_now(&p.root).is_empty());
        let dir = p.root.path(DIR);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(noted_now(&p.root).is_empty());
        let mut lines = Vec::new();
        assert!(write_note(&p.root, &rules(&[(7000, false)]), &mut lines).is_err());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let note = dir.join(PORTS_NAME);
        std::fs::set_permissions(&note, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(noted_now(&p.root).is_empty());
    }

    #[test]
    fn the_note_says_what_it_drops_past_64() {
        let p = Procs::new("ports-note-full");
        let many: BTreeSet<Rule> = (2000..2070).map(|port| rule(port, false)).collect();
        let mut lines = Vec::new();
        write_note(&p.root, &many, &mut lines).unwrap();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with(
                "ports: ports.rules holds 64 rules at most; not noted: tcp 2064, 2065, 2066, 2067, 2068, 2069"
            ),
            "{lines:?}"
        );
        assert_eq!(noted_now(&p.root).len(), MAX_NOTED);
        // A note longer than that, read: the rest said, not read.
        let mut text = format!("boot {BOOT_A}\n");
        for port in 2000..2070 {
            text.push_str(&format!("{port}\n"));
        }
        std::fs::write(p.root.path(DIR).join(PORTS_NAME), text).unwrap();
        let mut lines = Vec::new();
        assert_eq!(noted(&p.root, &mut lines).len(), MAX_NOTED);
        assert_eq!(
            lines,
            ["ports: ports.rules holds 70 lines; only the first 64 read"]
        );
    }

    #[test]
    fn the_note_keeps_a_trys_rules_beside_the_daemons() {
        let p = Procs::new("ports-notes");
        let ipt = FakeIptables::default();
        // `try ports airplay`, then the daemon with gateway alone.
        p.ports(&["airplay"]).round(&p.root, &ipt);
        let mut daemon = p.ports(&["gateway"]);
        daemon.round(&p.root, &ipt);
        assert_eq!(
            noted_now(&p.root),
            rules(&[(3000, false), (3001, false), (7000, false)])
        );
        // Its exit takes out its own, and the note keeps the try's.
        let lines = daemon.remove(&p.root, &ipt);
        assert_eq!(
            lines[0],
            "ports: took out 2 rule(s) of lumend's: tcp 3000, 3001"
        );
        assert_eq!(ipt.ours(), rules(&[(7000, false)]));
        assert_eq!(noted_now(&p.root), rules(&[(7000, false)]));
    }

    #[test]
    fn remove_takes_out_this_runs_rules_and_leaves_others() {
        let p = Procs::new("ports-remove");
        p.listen(true, 40404, 501);
        p.process(310, HOMEKIT, &[501]);
        let ipt = FakeIptables::default();
        ipt.seed_others();
        let mut ports = p.ports(&["gateway", "homekit"]);
        ports.round(&p.root, &ipt);
        let lines = ports.remove(&p.root, &ipt);
        assert_eq!(
            lines,
            ["ports: took out 3 rule(s) of lumend's: tcp 3000, 3001, 40404 --syn"]
        );
        assert_eq!(ipt.specs(), [S1_SPEC, R4_SPEC]);
        assert!(p.note_text().is_none());
        assert_eq!(
            ports.remove(&p.root, &ipt),
            ["ports: no rule of this run's to take out"]
        );
    }

    #[test]
    fn too_many_ports_are_none_taken() {
        let p = Procs::new("ports-many");
        let inodes: Vec<u64> = (0..17).map(|i| 800 + i).collect();
        for (i, inode) in inodes.iter().enumerate() {
            p.listen(false, 1300 + i as u16, *inode);
        }
        p.process(320, UPNPD, &inodes);
        assert_eq!(found(&p.root, UPNPD), Found::TooMany(17));
        let ipt = FakeIptables::default();
        let mut ports = p.ports(&["dlna"]);
        ports.round(&p.root, &ipt);
        assert!(ipt.ours().is_empty());
        assert_eq!(
            ports.status()[0],
            "ports dlna: refused: /usr/sbin/upnpd listens on 17 tcp ports, more than 16; no rule; looking again each round"
        );
    }

    #[test]
    fn reads_the_listing_as_iptables_prints_it() {
        let s = |tail: &str| format!("    0     0 {tail}");
        assert_eq!(
            shape(&s(&shown(rule(3000, false)))),
            Some(rule(3000, false))
        );
        assert_eq!(
            shape(&s(&shown(rule(40404, true)))),
            Some(rule(40404, true))
        );
        assert_eq!(
            shape(&format!("5358K 8017M {}", shown(rule(7000, false)))),
            Some(rule(7000, false))
        );
        let numbered = format!("7    5358K 8017M {}", shown(rule(7000, false)));
        for other in [
            // The headers.
            " pkts bytes target     prot opt in     out     source               destination",
            "num   pkts bytes target     prot opt in     out     source               destination",
            // A numbered line: lumend never lists so.
            numbered.as_str(),
            // Another source, interface, target, match or reject.
            "    0     0 REJECT     tcp  --  *      *      !192.168.50.0/24      0.0.0.0/0            tcp dpt:8443 reject-with icmp-port-unreachable",
            "    0     0 REJECT     tcp  --  *      *       0.0.0.0/0            0.0.0.0/0            tcp dpt:3000 reject-with icmp-port-unreachable",
            "    0     0 DROP       tcp  --  !lo    *       0.0.0.0/0            0.0.0.0/0            tcp dpt:3000",
            "    0     0 REJECT     tcp  --  !lo    *       0.0.0.0/0            0.0.0.0/0            tcp spt:5 dpt:3000 reject-with icmp-port-unreachable",
            "    0     0 REJECT     tcp  --  !lo    *       0.0.0.0/0            0.0.0.0/0            tcp dpts:3000:3001 reject-with icmp-port-unreachable",
            "    0     0 REJECT     tcp  --  !lo    *       0.0.0.0/0            0.0.0.0/0            tcp dpt:3000 reject-with tcp-reset",
            "    0     0 REJECT     tcp  --  !lo    *       0.0.0.0/0            0.0.0.0/0            tcp dpt:+3000 reject-with icmp-port-unreachable",
        ] {
            assert_eq!(shape(other), None, "{other}");
        }
    }

    #[test]
    fn reads_sockets_from_proc() {
        let any4 = "   0: 00000000:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 4242 1 0 100 0 0 10 0";
        assert_eq!(
            socket_line(any4, false),
            Some(Socket {
                port: 3000,
                inode: 4242,
                uid: 0
            })
        );
        let lan4 = "   1: 0A32A8C0:1B58 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4243 1";
        assert_eq!(
            socket_line(lan4, false),
            Some(Socket {
                port: 7000,
                inode: 4243,
                uid: 1000
            })
        );
        let lo4 = "   2: 0100007F:AFC8 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 4244 1";
        assert_eq!(socket_line(lo4, false), None);
        let talking = "   3: 0A32A8C0:9C40 0B32A8C0:01BB 01 00000000:00000000 00:00000000 00000000     0        0 4245 1";
        assert_eq!(socket_line(talking, false), None);
        let any6 = "   0: 00000000000000000000000000000000:9DD4 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 4246 1";
        assert_eq!(
            socket_line(any6, true),
            Some(Socket {
                port: 40404,
                inode: 4246,
                uid: 0
            })
        );
        let lo6 = "   1: 00000000000000000000000001000000:0035 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 4247 1";
        assert_eq!(socket_line(lo6, true), None);
        let mapped = "   2: 0000000000000000FFFF00000100007F:0035 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 4248 1";
        assert_eq!(socket_line(mapped, true), None);
        let no_uid = "   0: 00000000:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000     x        0 4242 1";
        assert_eq!(socket_line(no_uid, false), None);
        assert_eq!(socket_line("garbage", false), None);
        assert_eq!(socket_inode(Path::new("socket:[4246]")), Some(4246));
        assert_eq!(socket_inode(Path::new("pipe:[4246]")), None);
    }

    #[test]
    fn look_says_who_listens_and_which_rules_are_in() {
        let p = Procs::new("ports-look");
        p.listen(false, 3000, 701);
        p.process(330, "/usr/sbin/xinetd", &[701]);
        // A child that holds its parent's socket too, under another uid.
        p.process_as(331, "/usr/sbin/helper", 1000, &[701]);
        p.listen(true, 40404, 501);
        p.process(310, HOMEKIT, &[501]);
        let ipt = FakeIptables::default();
        ipt.seed_ours(rule(40404, true), false);
        let lines = look(&p.root, &ipt);
        for want in [
            "ports: the ephemeral range is 32768-60999; a rule for a port inside it matches --syn",
            "ports: no IPv6 address outside loopback",
            "ports gateway: tcp 3000: /usr/sbin/helper (uid 1000, the socket's uid 0), /usr/sbin/xinetd (uid 0) listens; no rule",
            "ports gateway: tcp 3001: nothing listens; no rule",
            "ports homekit: tcp 40404 --syn: /usr/sbin/homekit (uid 0) listens; lumend's rule is in",
            "ports airplay: tcp 7000: nothing listens; no rule",
            "ports dlna: not found: /usr/sbin/upnpd doesn't run",
        ] {
            assert!(lines.contains(&want.to_owned()), "{want}: {lines:#?}");
        }
        assert_eq!(ipt.ran(), ["iptables -L INPUT -n -v"], "only a listing");
    }

    #[test]
    fn tools_lumend_sh_knows_every_group() {
        let script = include_str!("../../../../tools/lumend.sh");
        let line = script
            .lines()
            .find_map(|l| l.strip_prefix("PORTS=\""))
            .and_then(|l| l.strip_suffix('"'))
            .expect("a PORTS= line in tools/lumend.sh");
        assert_eq!(line, names());
    }
}
