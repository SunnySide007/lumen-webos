//! The supervisor against a fake TV that keeps the nat table, the mount
//! stack, Guard's resolv.conf and the forwarder in memory, and a clock that
//! moves only when the supervisor sleeps or a probe waits out its 2 s. Each
//! test checks what was done and in which order, as the hook's bats tests
//! did. Made-up addresses only (192.0.2.0/24, RFC 5737).

use std::collections::VecDeque;
use std::time::Duration;

use super::*;

const UP: &str = "192.0.2.1";
const UDP_RULE: &str = "-p udp --dport 53 ! -o lo ! -d 192.0.2.1 -m dscp ! --dscp 7 -j DNAT --to-destination 127.0.0.2:53";
const TCP_RULE: &str = "-p tcp --dport 53 ! -o lo ! -d 192.0.2.1 -m dscp ! --dscp 7 -j DNAT --to-destination 127.0.0.2:53";
/// Someone else's rule, which no fail-open touches.
const OTHER_RULE: &str = "-p udp --dport 53 -j DNAT --to-destination 192.0.2.99:53";
const CONNMANS: &str = "nameserver 127.0.0.1\n";
const PID: u32 = 4242;
/// When the tests that need an end send SIGTERM: an hour in.
const HOUR: u64 = 3_600_000;
const FAILED_OPEN: &str = "resolv.conf is connman's, no nat rules, Guard stopped (fail open)";

#[derive(Default)]
struct Fake {
    /// Milliseconds since the start.
    t: u64,
    /// What was done, in order, each with its time.
    done: Vec<(u64, String)>,

    kill_at: Option<u64>,
    stop_at: Option<u64>,
    lock_held: Option<String>,
    lock_fails: bool,
    running: Option<u32>,
    no_binary: bool,
    upstream: String,
    spawn_fails: bool,

    /// Whether the forwarder runs.
    alive: bool,
    dies_at_once: bool,
    dies_at: Option<u64>,
    ignores_term: bool,
    /// Default-name probes that fail before the first answer.
    probe_fails: u32,
    probes: u32,
    /// How long the default-name probe that answers takes, in ms.
    answer_ms: u64,
    check_fails: bool,
    /// Heartbeat answers in turn; an answer once they run out.
    heartbeats: VecDeque<bool>,

    ours: Option<String>,
    write_fails: bool,
    write_fails_at: Option<u64>,
    /// Copies of the mount over connman's file.
    mounts: u32,
    read_only: bool,
    mount_fails: bool,
    umount_fails: bool,
    remount_fails: bool,
    /// /etc/resolv.conf doesn't show the mount (not the link it should be).
    etc_unchanged: bool,
    mount_gone_at: Option<u64>,
    connman_writes_at: Option<u64>,

    nat: Vec<String>,
    /// `-A` runs that fail before one goes through.
    add_failures: u32,
    /// `-S` listings that fail before one goes through.
    list_failures: u32,
    delete_by_spec_fails: bool,
    delete_by_number_fails: bool,
    pid_file: Option<String>,
    pid_file_replaced_at: Option<u64>,
}

fn fake() -> Fake {
    Fake {
        upstream: UP.to_owned(),
        stop_at: Some(HOUR),
        ..Fake::default()
    }
}

fn run(fake: Fake) -> (u8, Fake) {
    let mut supervisor = Supervisor::new(fake);
    let code = supervisor.run();
    (code, supervisor.os)
}

impl Fake {
    fn record(&mut self, what: impl Into<String>) {
        self.done.push((self.t, what.into()));
    }

    /// The world's own changes, once their time has come.
    fn tick(&mut self) {
        if self.dies_at.is_some_and(|at| self.t >= at) {
            self.alive = false;
            self.dies_at = None;
        }
        if self.mount_gone_at.is_some_and(|at| self.t >= at) {
            self.mounts = 0;
            self.mount_gone_at = None;
        }
        if self.connman_writes_at.is_some_and(|at| self.t >= at) {
            if self.mounts > 0 {
                self.ours = Some(CONNMANS.to_owned());
            }
            self.connman_writes_at = None;
        }
        if self.pid_file_replaced_at.is_some_and(|at| self.t >= at) {
            self.pid_file = Some("5151".to_owned());
            self.pid_file_replaced_at = None;
        }
    }

    fn at(&self, what: &str) -> usize {
        self.done
            .iter()
            .position(|(_, d)| d.starts_with(what))
            .unwrap_or_else(|| panic!("never did {what:?}: {:#?}", self.done))
    }

    fn last(&self, what: &str) -> usize {
        self.done
            .iter()
            .rposition(|(_, d)| d.starts_with(what))
            .unwrap_or_else(|| panic!("never did {what:?}: {:#?}", self.done))
    }

    fn did(&self, what: &str) -> bool {
        self.done.iter().any(|(_, d)| d.starts_with(what))
    }

    fn count(&self, what: &str) -> usize {
        self.done
            .iter()
            .filter(|(_, d)| d.starts_with(what))
            .count()
    }

    fn time_of(&self, what: &str) -> u64 {
        self.done[self.at(what)].0
    }

    fn said(&self, line: &str) -> bool {
        self.did(&format!("say {line}"))
    }

    /// Connman's resolver back, no rule of Guard's, the forwarder stopped and
    /// its pid file gone, in the fail-open order, and the line that says so.
    fn failed_open(&self, reason: &str) {
        assert!(
            self.said(&format!("{reason}; {FAILED_OPEN}")),
            "no fail-open line for {reason:?}: {:#?}",
            self.done
        );
        assert_eq!(self.mounts, 0);
        assert!(self.nat.iter().all(|r| r == OTHER_RULE), "{:?}", self.nat);
        assert!(!self.alive);
        assert_eq!(self.pid_file, None);
        let fail_open = self.at(&format!("say {reason}; "));
        let undo: Vec<usize> = ["umount", "iptables -t nat -D", "TERM"]
            .iter()
            .filter_map(|what| {
                self.done
                    .iter()
                    .rposition(|(_, d)| d.starts_with(what))
                    .filter(|&i| i < fail_open)
            })
            .collect();
        assert!(undo.windows(2).all(|w| w[0] < w[1]), "{:#?}", self.done);
    }
}

impl Os for Fake {
    fn say(&mut self, line: &str) {
        self.record(format!("say {line}"));
    }

    fn kill_switch(&mut self) -> bool {
        self.tick();
        self.kill_at.is_some_and(|at| self.t >= at)
    }

    fn stopping(&mut self) -> bool {
        self.stop_at.is_some_and(|at| self.t >= at)
    }

    fn sleep(&mut self, time: Duration) {
        self.t += time.as_millis() as u64;
    }

    fn sleep_or_stop(&mut self, time: Duration) {
        let end = self.t + time.as_millis() as u64;
        self.t = match self.stop_at {
            Some(stop) if stop > self.t && stop < end => stop,
            _ => end,
        };
    }

    fn lock(&mut self) -> Result<Taken, String> {
        if self.lock_fails {
            return Err(format!("{DIR} is writable by others (drwxrwxrwx)"));
        }
        if let Some(pid) = &self.lock_held {
            return Ok(Taken::Held(pid.clone()));
        }
        self.record("lock");
        Ok(Taken::Mine)
    }

    fn open_log(&mut self) {
        self.record("log");
    }

    fn guard_running(&mut self) -> Option<u32> {
        self.running
    }

    fn binary_ok(&mut self) -> bool {
        !self.no_binary
    }

    fn upstream(&mut self) -> String {
        self.upstream.clone()
    }

    fn spawn(&mut self, upstream: Ipv4Addr) -> Result<u32, String> {
        let args = forwarder_args(std::path::Path::new(DIR), upstream);
        self.record(format!("spawn {}", args.join(" ")));
        if self.spawn_fails {
            return Err(format!("{BIN}: No such file or directory"));
        }
        self.alive = !self.dies_at_once;
        Ok(PID)
    }

    fn alive(&mut self) -> bool {
        self.tick();
        self.alive
    }

    fn terminate(&mut self) {
        self.record("TERM");
        if !self.ignores_term {
            self.alive = false;
        }
    }

    fn kill(&mut self) {
        self.record("KILL");
        self.alive = false;
    }

    fn reap(&mut self) {
        self.record("reap");
    }

    fn write_pid(&mut self, pid: u32) -> Result<(), String> {
        self.record(format!("pid file {pid}"));
        self.pid_file = Some(pid.to_string());
        Ok(())
    }

    fn remove_pid(&mut self, pid: u32) {
        if self.pid_file.as_deref() == Some(&pid.to_string()) {
            self.record("rm pid file");
            self.pid_file = None;
        }
    }

    fn probe(&mut self, name: &str) -> bool {
        self.tick();
        self.record(format!("probe {name}"));
        let answer = self.alive
            && match name {
                CHECK => !self.check_fails,
                HEARTBEAT => self.heartbeats.pop_front().unwrap_or(true),
                _ => {
                    self.probes += 1;
                    self.probes > self.probe_fails
                }
            };
        if !answer {
            self.t += 2000;
        } else if name == DEFAULT_PROBE_NAME {
            self.t += self.answer_ms;
        }
        answer
    }

    fn write_ours(&mut self) -> Result<(), String> {
        self.record("write ours");
        if self.write_fails || self.write_fails_at.is_some_and(|at| self.t >= at) {
            return Err(format!("{OURS}: Read-only file system"));
        }
        self.ours = Some(OURS_TEXT.to_owned());
        Ok(())
    }

    fn mounted(&mut self) -> bool {
        self.tick();
        self.mounts > 0
    }

    fn umount(&mut self) -> Result<(), String> {
        self.record("umount");
        if self.umount_fails {
            return Err(format!("umount {RESOLV}: Device or resource busy"));
        }
        if self.mounts == 0 {
            return Err(format!("umount {RESOLV}: Invalid argument"));
        }
        self.mounts -= 1;
        self.read_only &= self.mounts > 0;
        Ok(())
    }

    fn bind_mount(&mut self) -> Result<(), String> {
        self.record("mount --bind");
        if self.mount_fails {
            return Err(format!("mount --bind {OURS} {RESOLV}: Permission denied"));
        }
        self.mounts += 1;
        Ok(())
    }

    fn remount_read_only(&mut self) -> Result<(), String> {
        self.record("remount ro");
        if self.remount_fails || self.mounts == 0 {
            return Err("Invalid argument".to_owned());
        }
        self.read_only = true;
        Ok(())
    }

    fn names_guard(&mut self) -> bool {
        self.tick();
        self.mounts > 0
            && !self.etc_unchanged
            && self
                .ours
                .as_deref()
                .is_some_and(|text| text.split('\n').any(|l| l == "nameserver 127.0.0.2"))
    }

    fn iptables(&mut self, args: &[&str]) -> Result<Output, String> {
        let line = args.join(" ");
        self.record(format!("iptables {line}"));
        let ok = |stdout: String| {
            Ok(Output {
                success: true,
                stdout,
                stderr: String::new(),
            })
        };
        let refused = |stderr: &str| {
            Ok(Output {
                success: false,
                stdout: String::new(),
                stderr: stderr.to_owned(),
            })
        };
        if let Some(spec) = line.strip_prefix("-t nat -A OUTPUT ") {
            if self.add_failures > 0 {
                self.add_failures -= 1;
                return refused("iptables: No chain/target/match by that name.");
            }
            self.nat.push(spec.to_owned());
            return ok(String::new());
        }
        if let Some(rest) = line.strip_prefix("-t nat -D OUTPUT ") {
            if let Ok(n) = rest.parse::<usize>() {
                if !self.delete_by_number_fails && (1..=self.nat.len()).contains(&n) {
                    self.nat.remove(n - 1);
                    return ok(String::new());
                }
                return refused("iptables: Index of deletion too big.");
            }
            if !self.delete_by_spec_fails
                && let Some(i) = self.nat.iter().position(|r| r == rest)
            {
                self.nat.remove(i);
                return ok(String::new());
            }
            return refused("iptables: Bad rule (does a matching rule exist in that chain?).");
        }
        match line.as_str() {
            "-t nat -S OUTPUT" if self.list_failures > 0 => {
                self.list_failures -= 1;
                refused("iptables: Resource temporarily unavailable.")
            }
            "-t nat -S OUTPUT" => {
                let mut out = "-P OUTPUT ACCEPT\n".to_owned();
                for rule in &self.nat {
                    out.push_str(&format!("-A OUTPUT {rule}\n"));
                }
                ok(out)
            }
            "-t nat -L OUTPUT -n --line-numbers" => {
                let mut out =
                    "Chain OUTPUT (policy ACCEPT)\nnum  target  prot opt source  destination\n"
                        .to_owned();
                for (i, rule) in self.nat.iter().enumerate() {
                    let to = rule.rsplit(' ').next().unwrap_or("");
                    out.push_str(&format!(
                        "{}    DNAT    udp  --  0.0.0.0/0  0.0.0.0/0  udp dpt:53 to:{to}\n",
                        i + 1
                    ));
                }
                ok(out)
            }
            _ => Err(format!("no fake answer for iptables {line}")),
        }
    }

    fn release(&mut self) {
        self.record("release");
    }
}

#[test]
fn the_rules_are_privacy_mds() {
    let up: Ipv4Addr = UP.parse().unwrap();
    assert_eq!(rule("udp", up).join(" "), UDP_RULE);
    assert_eq!(rule("tcp", up).join(" "), TCP_RULE);
    assert_eq!(DSCP, crate::args::DEFAULT_DSCP.to_string());
    assert_eq!(
        guards_spec(&format!("-A OUTPUT {UDP_RULE}")),
        Some(format!("OUTPUT {UDP_RULE}").as_str())
    );
    assert_eq!(guards_spec(&format!("-A OUTPUT {OTHER_RULE}")), None);
    assert_eq!(guards_spec("-P OUTPUT ACCEPT"), None);
}

#[test]
fn starts_in_the_hooks_order_and_puts_guard_in_place() {
    let (code, tv) = run(fake());
    assert_eq!(code, 0);
    let spawn = format!(
        "spawn --listen 127.0.0.2:53 --upstream 192.0.2.1:53 --rules {DIR}/rules --log {DIR} \
         --status {DIR}/status --dscp 7 --mode-file {DIR}/mode --owner {DIR}/owner.txt \
         --learn {DIR}/learn --tls-file {DIR}/tls"
    );
    let order = [
        "lock",
        "log",
        "say start",
        spawn.as_str(),
        "pid file 4242",
        "say Guard started (pid 4242), upstream 192.0.2.1:53",
        "probe lumen-probe.invalid",
        "write ours",
        "mount --bind",
        "remount ro",
        "say the mount over /var/lib/misc/resolv.conf is read-only",
        "probe us.lgtvsdp.com",
        "iptables -t nat -S OUTPUT",
        &format!("iptables -t nat -A OUTPUT {UDP_RULE}"),
        &format!("iptables -t nat -A OUTPUT {TCP_RULE}"),
        "say Guard answers and resolv.conf names it: the TV's DNS goes through Guard",
    ];
    let at: Vec<usize> = order.iter().map(|what| tv.at(what)).collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "{:#?}", tv.done);
    // Guard answered at once, so the start took no time, and nothing came
    // undone until the hour's SIGTERM.
    assert_eq!(tv.time_of("say Guard answers"), 0);
    assert_eq!(tv.time_of("iptables -t nat -D"), HOUR);
    assert_eq!(tv.count("iptables -t nat -A"), 2);
    // The heartbeat once a minute; the SIGTERM at the hour comes before the
    // 60th.
    assert_eq!(tv.count("probe heartbeat.lumen.invalid"), 59);
    assert_eq!(tv.count("probe us.lgtvsdp.com"), 1);
    tv.failed_open(ASKED_TO_STOP);
    assert!(tv.did("release"));
}

#[test]
fn a_guard_that_never_answers_is_stopped_within_five_minutes_with_nothing_changed() {
    let (code, tv) = run(Fake {
        probe_fails: u32::MAX,
        ..fake()
    });
    assert_eq!(code, 0);
    assert_eq!(tv.count("probe lumen-probe.invalid"), 40);
    assert!(
        tv.time_of("say Guard did not answer") <= 300_000,
        "{}",
        tv.t
    );
    for never in ["write ours", "mount --bind", "iptables -t nat -A"] {
        assert!(!tv.did(never), "{never}");
    }
    assert!(tv.did("TERM"));
    tv.failed_open("Guard did not answer");
}

#[test]
fn a_guard_that_answers_late_in_the_boot_is_put_in_place() {
    let (_, tv) = run(Fake {
        probe_fails: 20,
        ..fake()
    });
    assert_eq!(tv.count("probe lumen-probe.invalid"), 21);
    assert!(tv.said("Guard answers and resolv.conf names it"));
}

#[test]
fn a_guard_that_dies_at_start_is_noticed_with_nothing_changed() {
    let (_, tv) = run(Fake {
        dies_at_once: true,
        ..fake()
    });
    assert!(!tv.did("mount --bind") && !tv.did("iptables -t nat -A"));
    assert!(!tv.did("TERM"));
    tv.failed_open("Guard exited");
}

#[test]
fn the_forwarder_exiting_fails_open_and_leaves_other_rules() {
    let (_, tv) = run(Fake {
        dies_at: Some(90_000),
        nat: vec![OTHER_RULE.to_owned()],
        ..fake()
    });
    assert_eq!(tv.nat, vec![OTHER_RULE.to_owned()]);
    assert!(!tv.did("TERM"));
    assert!(tv.time_of("umount") <= 95_000);
    assert!(tv.at("umount") < tv.at("iptables -t nat -D"));
    tv.failed_open("Guard exited");
}

#[test]
fn the_kill_switch_fails_open_within_five_seconds() {
    let (_, tv) = run(Fake {
        kill_at: Some(17_000),
        ..fake()
    });
    let undone = tv.time_of("umount");
    assert!((17_000..=22_000).contains(&undone), "{undone}");
    assert!(tv.did("TERM"));
    tv.failed_open(KILL_SWITCH);
}

#[test]
fn the_kill_switch_during_the_start_fails_open_before_anything_is_in_place() {
    let (_, tv) = run(Fake {
        probe_fails: u32::MAX,
        kill_at: Some(10_000),
        ..fake()
    });
    assert!(!tv.did("mount --bind"));
    tv.failed_open(KILL_SWITCH);
}

#[test]
fn the_mount_gone_fails_open() {
    let (_, tv) = run(Fake {
        mount_gone_at: Some(31_000),
        ..fake()
    });
    assert!((31_000..=36_000).contains(&tv.time_of("iptables -t nat -D")));
    tv.failed_open("the mount over /var/lib/misc/resolv.conf is gone");
}

#[test]
fn three_missed_heartbeats_in_a_row_fail_open() {
    let (_, tv) = run(Fake {
        heartbeats: [false, true, false, false, false].into(),
        ..fake()
    });
    assert_eq!(
        tv.count("say heartbeat: no answer for heartbeat.lumen.invalid (1 of 3)"),
        2
    );
    assert!(tv.said("heartbeat: no answer for heartbeat.lumen.invalid (3 of 3)"));
    // The fifth heartbeat, about five minutes in: each miss waited its 2 s,
    // and the next minute counts from then, as in the hook.
    assert_eq!(tv.time_of("umount"), 308_000);
    tv.failed_open("three heartbeats in a row got no answer");
}

#[test]
fn two_missed_heartbeats_in_a_row_change_nothing() {
    let (_, tv) = run(Fake {
        heartbeats: [true, false, false, true, false, false, true].into(),
        stop_at: Some(600_000),
        ..fake()
    });
    assert_eq!(tv.count("say heartbeat: no answer"), 4);
    assert!(!tv.said("heartbeat: no answer for heartbeat.lumen.invalid (3 of 3)"));
    assert_eq!(tv.time_of("umount"), 600_000);
    tv.failed_open(ASKED_TO_STOP);
}

#[test]
fn sigterm_fails_open_at_once_then_ends() {
    let (code, tv) = run(Fake {
        stop_at: Some(17_000),
        ..fake()
    });
    assert_eq!(code, 0);
    assert_eq!(tv.time_of("umount"), 17_000);
    assert!(tv.did("TERM"));
    tv.failed_open(ASKED_TO_STOP);
    // Nothing after the fail-open but the lock's release.
    assert_eq!(tv.done.last().unwrap().1, "release");
}

#[test]
fn sigterm_during_the_start_fails_open_with_nothing_in_place() {
    let (_, tv) = run(Fake {
        probe_fails: u32::MAX,
        stop_at: Some(12_000),
        ..fake()
    });
    assert_eq!(tv.count("probe lumen-probe.invalid"), 2);
    assert!(!tv.did("mount --bind"));
    tv.failed_open(ASKED_TO_STOP);
}

#[test]
fn connmans_rewrite_is_repaired_without_failing_open() {
    let (_, tv) = run(Fake {
        connman_writes_at: Some(42_000),
        stop_at: Some(120_000),
        ..fake()
    });
    let restored =
        "say resolv.conf no longer named Guard (connman wrote it?); Guard's file restored";
    assert_eq!(tv.count(restored), 1);
    assert!((42_000..=47_000).contains(&tv.time_of(restored)));
    assert_eq!(tv.count("write ours"), 2);
    assert_eq!(tv.ours.as_deref(), Some(OURS_TEXT));
    // Nothing came undone until the SIGTERM two minutes in.
    assert_eq!(tv.time_of("umount"), 120_000);
    tv.failed_open(ASKED_TO_STOP);
}

#[test]
fn a_repair_that_fails_fails_open() {
    let (_, tv) = run(Fake {
        connman_writes_at: Some(42_000),
        write_fails_at: Some(40_000),
        ..fake()
    });
    assert!((42_000..=47_000).contains(&tv.time_of("umount")));
    tv.failed_open("FAILED to restore /var/lib/lumen/guard/resolv.conf");
}

#[test]
fn a_second_supervisor_is_refused_and_changes_nothing() {
    let (code, tv) = run(Fake {
        lock_held: Some("4141".to_owned()),
        ..fake()
    });
    assert_eq!(code, 1);
    assert!(tv.said("another supervisor runs (pid 4141); nothing done"));
    assert_eq!(tv.done.len(), 1, "{:#?}", tv.done);
}

#[test]
fn a_lock_that_cannot_be_trusted_is_refused_too() {
    let (code, tv) = run(Fake {
        lock_fails: true,
        ..fake()
    });
    assert_eq!(code, 1);
    // Said on the caller's stderr only: another supervisor may own the log,
    // so it is neither opened nor moved aside. Nothing else is done.
    let done: Vec<&str> = tv.done.iter().map(|(_, d)| d.as_str()).collect();
    let said = format!("say {DIR} is writable by others (drwxrwxrwx); nothing done");
    assert_eq!(done, [said.as_str()]);
}

#[test]
fn the_kill_switch_at_the_start_does_nothing_at_all() {
    let (code, tv) = run(Fake {
        kill_at: Some(0),
        ..fake()
    });
    assert_eq!(code, 0);
    assert!(tv.done.is_empty(), "{:#?}", tv.done);
}

#[test]
fn a_guard_with_no_supervisor_is_left_alone_and_said() {
    // An old hook's, during the swap, or one whose supervisor died: never
    // taken down by a fresh supervisor.
    let (code, tv) = run(Fake {
        running: Some(777),
        ..fake()
    });
    assert_eq!(code, 0);
    assert!(tv.said(
        "Guard (pid 777) runs with no supervisor; tools/guard.sh remove or guard-undo.sh first; nothing done"
    ));
    assert!(!tv.did("spawn") && !tv.did("iptables") && !tv.did("umount") && !tv.did("TERM"));
}

#[test]
fn without_a_binary_or_an_upstream_nothing_is_started() {
    let (_, tv) = run(Fake {
        no_binary: true,
        ..fake()
    });
    assert!(tv.said(
        "/var/lib/lumen/guard/lumen-guard is missing, or not a program only root can change; nothing done"
    ));
    assert!(!tv.did("spawn"));
    for (found, shown) in [("", ""), ("127.0.0.1", "127.0.0.1"), ("0.0.0.0", "0.0.0.0")] {
        let (_, tv) = run(Fake {
            upstream: found.to_owned(),
            ..fake()
        });
        assert!(
            tv.said(&format!(
                "no upstream resolver ('{shown}'); Guard not started, nothing changed (fail open)"
            )),
            "{:#?}",
            tv.done
        );
        assert!(!tv.did("spawn") && !tv.did("iptables") && !tv.did("mount"));
    }
    let (_, tv) = run(Fake {
        spawn_fails: true,
        ..fake()
    });
    assert!(tv.said(
        "/var/lib/lumen/guard/lumen-guard: No such file or directory; Guard not started, nothing changed (fail open)"
    ));
    assert!(!tv.did("pid file") && !tv.did("iptables"));
}

#[test]
fn each_failed_step_of_the_start_fails_open_with_nothing_left() {
    let cases = [
        (
            Fake {
                write_fails: true,
                ..fake()
            },
            "FAILED to write /var/lib/lumen/guard/resolv.conf",
        ),
        (
            Fake {
                mount_fails: true,
                ..fake()
            },
            "FAILED to mount /var/lib/lumen/guard/resolv.conf over /var/lib/misc/resolv.conf",
        ),
        (
            Fake {
                etc_unchanged: true,
                ..fake()
            },
            "/etc/resolv.conf does not name 127.0.0.2 after the mount",
        ),
        (
            Fake {
                check_fails: true,
                ..fake()
            },
            "no answer for us.lgtvsdp.com through Guard",
        ),
        (
            Fake {
                add_failures: u32::MAX,
                ..fake()
            },
            "FAILED to add the nat rules",
        ),
    ];
    for (tv, reason) in cases {
        let (_, tv) = run(tv);
        tv.failed_open(reason);
        assert!(tv.did("TERM"), "{reason}");
        assert!(
            !tv.said("Guard answers and resolv.conf names it"),
            "{reason}"
        );
    }
}

#[test]
fn a_mount_that_will_not_come_out_is_said_and_the_rules_and_guard_still_go() {
    let (_, tv) = run(Fake {
        umount_fails: true,
        heartbeats: [false, false, false].into(),
        ..fake()
    });
    assert_eq!(tv.count("umount"), 10);
    assert!(tv.said(&format!(
        "three heartbeats in a row got no answer; FAILED to unmount {RESOLV}, no nat rules, Guard stopped (fail open)"
    )));
    assert!(tv.nat.is_empty());
    assert!(!tv.alive);
    assert_eq!(tv.pid_file, None);
    assert!(tv.last("umount") < tv.at("iptables -t nat -D"));
    assert!(tv.last("iptables -t nat -D") < tv.at("TERM"));
}

#[test]
fn an_earlier_mount_comes_out_before_the_mount_so_copies_never_stack() {
    let mut tv = Fake {
        mounts: 2,
        nat: vec![UDP_RULE.to_owned()],
        stop_at: Some(60_000),
        ..fake()
    };
    tv.ours = Some(OURS_TEXT.to_owned());
    let (_, tv) = run(tv);
    // Both old copies out, then one mount; the old rule out before the two.
    assert!(tv.count("umount") >= 2);
    assert!(tv.at("umount") < tv.at("mount --bind"));
    assert_eq!(tv.count("mount --bind"), 1);
    assert!(tv.at("iptables -t nat -D") < tv.at("iptables -t nat -A"));
    tv.failed_open(ASKED_TO_STOP);
}

#[test]
fn a_failed_remount_is_noted_and_guard_still_goes_through() {
    let (_, tv) = run(Fake {
        remount_fails: true,
        ..fake()
    });
    assert!(tv.said("note: could not make the mount over /var/lib/misc/resolv.conf read-only"));
    assert!(tv.said("Guard answers and resolv.conf names it"));
    assert_eq!(tv.time_of("umount"), HOUR);
}

#[test]
fn a_rule_iptables_will_not_delete_by_its_spec_goes_by_its_number() {
    let (_, tv) = run(Fake {
        delete_by_spec_fails: true,
        stop_at: Some(30_000),
        ..fake()
    });
    assert_eq!(tv.count("iptables -t nat -L OUTPUT -n --line-numbers"), 2);
    assert!(tv.did("iptables -t nat -D OUTPUT 2"));
    assert!(tv.did("iptables -t nat -D OUTPUT 1"));
    tv.failed_open(ASKED_TO_STOP);
}

#[test]
fn a_forwarder_that_ignores_sigterm_is_killed_after_five_seconds() {
    let (_, tv) = run(Fake {
        ignores_term: true,
        stop_at: Some(30_000),
        ..fake()
    });
    assert_eq!(tv.time_of("KILL") - tv.time_of("TERM"), 5_000);
    assert!(tv.at("KILL") < tv.at("reap"));
    tv.failed_open(ASKED_TO_STOP);
}

#[test]
fn the_pid_file_goes_only_while_it_names_this_runs_forwarder() {
    // Someone wrote another Guard's pid there while this one ran. The hook
    // then undid nothing at all ("another Guard runs now, so nothing is
    // undone"), guessing the mount and rules were the newer Guard's; the
    // supervisor holds the lock, so no other supervisor's Guard can be in
    // place, and it fails open in full. Only the pid file, which now names
    // the other Guard, stays.
    let (_, tv) = run(Fake {
        dies_at: Some(10_000),
        pid_file_replaced_at: Some(5_000),
        ..fake()
    });
    assert_eq!(tv.pid_file.as_deref(), Some("5151"));
    assert!(!tv.did("rm pid file"));
    assert!(tv.said(&format!("Guard exited; {FAILED_OPEN}")));
    let (_, tv) = run(Fake {
        dies_at: Some(10_000),
        ..fake()
    });
    assert!(tv.did("rm pid file"));
    assert_eq!(tv.pid_file, None);
}

#[test]
fn sigterm_before_the_forwarder_starts_starts_nothing() {
    let (code, tv) = run(Fake {
        stop_at: Some(0),
        ..fake()
    });
    assert_eq!(code, 0);
    assert!(tv.said(&format!(
        "{ASKED_TO_STOP}; Guard not started, nothing changed (fail open)"
    )));
    assert!(!tv.did("spawn") && !tv.did("iptables") && !tv.did("umount"));
    assert!(tv.did("release"));
}

#[test]
fn sigterm_while_the_answering_probe_waits_fails_open_with_nothing_in_place() {
    // The first probe answers 1.5 s in; the SIGTERM came at 1 s.
    let (_, tv) = run(Fake {
        answer_ms: 1_500,
        stop_at: Some(1_000),
        ..fake()
    });
    for never in ["write ours", "mount --bind", "iptables -t nat -A"] {
        assert!(!tv.did(never), "{never}");
    }
    assert!(tv.did("TERM"));
    tv.failed_open(ASKED_TO_STOP);
}

#[test]
fn the_kill_switch_while_the_answering_probe_waits_fails_open_with_nothing_in_place() {
    let (_, tv) = run(Fake {
        answer_ms: 1_500,
        kill_at: Some(1_000),
        ..fake()
    });
    assert!(!tv.did("write ours") && !tv.did("mount --bind"));
    tv.failed_open(KILL_SWITCH);
}

#[test]
fn a_listing_that_fails_once_is_tried_again_a_second_later() {
    let (_, tv) = run(Fake {
        list_failures: 1,
        stop_at: Some(60_000),
        ..fake()
    });
    assert!(tv.said("iptables -t nat -S OUTPUT: iptables: Resource temporarily unavailable."));
    let lists: Vec<u64> = tv
        .done
        .iter()
        .filter(|(_, d)| d == "iptables -t nat -S OUTPUT")
        .map(|(t, _)| *t)
        .collect();
    assert_eq!(lists[1] - lists[0], 1_000);
    assert!(tv.said("Guard answers and resolv.conf names it"));
    tv.failed_open(ASKED_TO_STOP);
}

#[test]
fn a_rule_that_fails_to_go_in_once_is_tried_again() {
    let (_, tv) = run(Fake {
        add_failures: 1,
        stop_at: Some(60_000),
        ..fake()
    });
    assert_eq!(tv.count("iptables -t nat -A"), 3);
    assert!(tv.said("Guard answers and resolv.conf names it"));
    tv.failed_open(ASKED_TO_STOP);
}

#[test]
fn rules_that_cannot_be_listed_are_never_added_and_the_failure_is_said() {
    // The hook took a failed listing for "no rules" and added its own, which
    // its fail-open could then not find. Twice failed, it counts as failed.
    let (_, tv) = run(Fake {
        list_failures: u32::MAX,
        ..fake()
    });
    assert!(!tv.did("iptables -t nat -A"));
    assert!(tv.said(
        "FAILED to list or remove earlier nat rules, so none is added; \
         resolv.conf is connman's, FAILED to remove a nat rule, Guard stopped (fail open)"
    ));
    assert_eq!(tv.mounts, 0);
    assert!(!tv.alive);
    assert!(tv.at("umount") < tv.at("TERM"));
}

#[test]
fn a_delete_by_number_that_fails_is_never_tried_twice() {
    // Had the first gone through after all, a second try would take out
    // whatever rule moved up to that number: someone else's, here.
    let (_, tv) = run(Fake {
        nat: vec![OTHER_RULE.to_owned()],
        delete_by_spec_fails: true,
        delete_by_number_fails: true,
        stop_at: Some(30_000),
        ..fake()
    });
    assert_eq!(tv.count("iptables -t nat -D OUTPUT 3"), 1);
    assert!(tv.nat.contains(&OTHER_RULE.to_owned()));
    assert!(tv.said(&format!(
        "{ASKED_TO_STOP}; resolv.conf is connman's, FAILED to remove a nat rule, Guard stopped (fail open)"
    )));
}
