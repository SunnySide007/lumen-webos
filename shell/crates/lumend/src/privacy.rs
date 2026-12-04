//! What the shell's Privacy panel shows (docs/specs/privacy.md, G5), read
//! by lumend for the shell's `status`: Lumen Guard's status file, the
//! `INPUT` rule privacy stage S1 adds, and the four jobs S1 holds down.
//!
//! It replaces `packaging/shell/lumen-privacy-read.sh`, which the shell had
//! Homebrew Channel's `exec` run as root from Lumen's folder, a folder LG's
//! developer mode makes 0777 at every boot (b9.md, "Platform"). It judges
//! each part as the panel did (`lumen-ctl`'s `privacy.state` too), and it
//! only reads: it writes, starts and stops nothing, and a part it cannot
//! read is unknown.
//!
//! * Guard's file, `/var/lib/lumen/guard/status`, is reached one folder at
//!   a time with no link followed, and read only if it is a regular file of
//!   root's with one link, at most 16 KB, opened without following a link or
//!   waiting on a pipe. Only its mode (as a fixed word), its `updated` time
//!   and today's three counts (capped at nine digits) leave this module.
//! * `iptables -L INPUT -n` and `initctl status <job>` run through
//!   [`Runner`]: fixed programs found where only root can change them,
//!   fixed arguments, a deadline each.

use std::ffi::OsStr;

use lumend_proto::{GUARD_STALE_SECS, Guard, GuardMode, MAX_COUNT, Privacy, S1_JOBS};

use crate::fsat::{Dir, read_capped};
use crate::paths::Root;
use crate::run::{Program, Runner};
use crate::s1::JOBS;

/// Lumen Guard's folder and its status file, rewritten every 10 s.
pub const GUARD_DIR: &str = "/var/lib/lumen/guard";
pub const GUARD_STATUS: &str = "status";
/// Guard's file is under 1 KB.
const MAX_GUARD_FILE: usize = 16 << 10;

/// One read of everything the panel shows, `now` seconds after the epoch
/// (to judge whether Guard still writes its file).
pub fn read(root: &Root, runner: &dyn Runner, now: u64) -> Privacy {
    Privacy {
        guard: guard_file(root).and_then(|text| guard(&text, now)),
        port_closed: port_closed(runner),
        jobs_running: jobs_running(runner),
    }
}

/// Guard's status file, if it is one lumend trusts.
fn guard_file(root: &Root) -> Option<String> {
    let me = crate::sys::os::euid();
    let dir = Dir::open_path(&root.path(GUARD_DIR)).ok()?;
    let name = OsStr::new(GUARD_STATUS);
    let meta = dir.stat_opt(name).ok()??;
    if !meta.is_file() || meta.uid != me || meta.nlink != 1 {
        return None;
    }
    let mut file = dir.open_read(name).ok()?;
    let opened = file.metadata().ok()?;
    {
        use std::os::unix::fs::MetadataExt;
        if (opened.dev(), opened.ino()) != meta.id() || opened.uid() != me {
            return None;
        }
    }
    let (bytes, over) = read_capped(&mut file, MAX_GUARD_FILE).ok()?;
    if over {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Guard's `key value` lines, if they hold at least its mode, its time and
/// today's lookups.
fn guard(text: &str, now: u64) -> Option<Guard> {
    let field = |key: &str| {
        text.lines().find_map(|l| {
            let (k, v) = l.split_once(' ')?;
            (k == key).then(|| v.trim())
        })
    };
    let number = |key: &str| field(key).and_then(|v| v.parse::<u64>().ok());
    let count = |key: &str| number(key).map(|n| n.min(u64::from(MAX_COUNT)) as u32);
    let mode = match field("mode")? {
        "log" => GuardMode::Log,
        "block" => GuardMode::Block,
        _ => GuardMode::Other,
    };
    let updated = number("updated")?;
    Some(Guard {
        mode,
        running: now.saturating_sub(updated) <= GUARD_STALE_SECS,
        lookups_today: count("lookups_today")?,
        blocked_today: count("blocked_today").unwrap_or(0),
        would_block_today: count("would_block_today").unwrap_or(0),
    })
}

/// Whether `iptables -L INPUT -n` lists the rule; `None` if it failed.
fn port_closed(runner: &dyn Runner) -> Option<bool> {
    let out = runner.run(Program::Iptables, &["-L", "INPUT", "-n"]).ok()?;
    out.success.then(|| rejects_11111(&out.stdout))
}

/// As the panel judged it, and `lumen-ctl`: a `REJECT` or `DROP` line for
/// tcp with `dpt:11111`.
fn rejects_11111(listing: &str) -> bool {
    listing.lines().any(|l| {
        let mut words = l.split_whitespace();
        matches!(words.next(), Some("REJECT" | "DROP"))
            && words.next() == Some("tcp")
            && l.split_whitespace().any(|w| w == "dpt:11111")
    })
}

/// How many of S1's jobs run; `None` if `initctl` printed no line for any
/// of them.
fn jobs_running(runner: &dyn Runner) -> Option<u8> {
    let mut named = 0;
    let mut running = 0;
    for job in JOBS {
        let Ok(out) = runner.run(Program::Initctl, &["status", job]) else {
            continue;
        };
        if let Some(line) = job_line(&out.stdout, job) {
            named += 1;
            // ` start/`: running, or on its way. A job upstart does not
            // know prints no line, and does not run.
            if line.contains(" start/") {
                running += 1;
            }
        }
    }
    (named > 0).then_some(running.min(S1_JOBS))
}

/// `initctl status`'s line for `job`, if it printed one.
fn job_line<'a>(text: &'a str, job: &str) -> Option<&'a str> {
    text.lines()
        .find(|l| l.split_whitespace().next() == Some(job))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::fake::FakeRunner;
    use std::path::PathBuf;

    /// A fake root with Guard's folder, and the B9's answers with G2
    /// blocking and S1 in place but one job back (made-up counts).
    fn b9() -> (PathBuf, Root, FakeRunner) {
        let base = crate::fsat::scratch("privacy");
        let root = Root::at(&base);
        std::fs::create_dir_all(root.path(GUARD_DIR)).unwrap();
        std::fs::write(
            root.path(GUARD_DIR).join(GUARD_STATUS),
            "version 0.2.0\nmode block\nblock_refused none\nlisten 127.0.0.2:53\n\
             pid 1234\nstarted 1794100000\nupdated 1794172190\nlookups 51234\n\
             day 2026-11-08\nlookups_today 6789\nwould_block_today 0\nblocked_today 512\n",
        )
        .unwrap();
        let r = FakeRunner::default();
        r.answer(
            "iptables -L INPUT -n",
            true,
            "Chain INPUT (policy ACCEPT)\n\
             target     prot opt source               destination\n\
             REJECT     tcp  --  0.0.0.0/0            0.0.0.0/0            tcp dpt:11111 reject-with icmp-port-unreachable\n",
        );
        r.answer(
            "initctl status remotelogger",
            true,
            "remotelogger start/running, process 912\n",
        );
        r.answer("initctl status rdxd", false, "");
        r.answer(
            "initctl status crashreportd",
            true,
            "crashreportd stop/waiting\n",
        );
        r.answer("initctl status uploadd", true, "uploadd stop/waiting\n");
        (base, root, r)
    }

    #[test]
    fn reads_what_the_panel_shows_as_the_script_did() {
        let (base, root, r) = b9();
        let read = read(&root, &r, 1_794_172_200);
        assert_eq!(
            read,
            Privacy {
                guard: Some(Guard {
                    mode: GuardMode::Block,
                    running: true,
                    lookups_today: 6789,
                    blocked_today: 512,
                    would_block_today: 0,
                }),
                port_closed: Some(true),
                jobs_running: Some(1),
            }
        );
        // The rule, then each job, with fixed words only.
        assert_eq!(
            r.ran(),
            [
                "iptables -L INPUT -n",
                "initctl status crashreportd",
                "initctl status rdxd",
                "initctl status uploadd",
                "initctl status remotelogger",
            ]
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn what_it_cannot_read_is_unknown() {
        let base = crate::fsat::scratch("privacy-none");
        let root = Root::at(&base);
        // No Guard folder; iptables refuses; initctl knows none of the jobs.
        let r = FakeRunner::default();
        r.answer("iptables", false, "");
        r.answer("initctl status", false, "");
        assert_eq!(read(&root, &r, 0), Privacy::default());
        // A program that can't be run at all is unknown too.
        let r = FakeRunner::default();
        assert_eq!(read(&root, &r, 0), Privacy::default());
        // Jobs all stopped, as S1 leaves them, one unknown to upstart.
        let r = FakeRunner::default();
        r.answer(
            "initctl status crashreportd",
            true,
            "crashreportd stop/waiting\n",
        );
        r.answer("initctl status uploadd", true, "uploadd stop/waiting\n");
        assert_eq!(read(&root, &r, 0).jobs_running, Some(0));
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Every entry under `dir` with its kind, size and mode, for "writes
    /// nothing".
    fn tree(dir: &std::path::Path) -> Vec<String> {
        use std::os::unix::fs::MetadataExt;
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(p) = stack.pop() {
            let m = std::fs::symlink_metadata(&p).unwrap();
            out.push(format!(
                "{} {:o} {} {}",
                p.display(),
                m.mode(),
                m.len(),
                m.mtime()
            ));
            if m.is_dir() {
                for e in std::fs::read_dir(&p).unwrap() {
                    stack.push(e.unwrap().path());
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn it_writes_nothing() {
        let (base, root, r) = b9();
        let before = tree(&base);
        let _ = read(&root, &r, 1_794_172_200);
        assert_eq!(tree(&base), before);
        assert!(
            r.ran()
                .iter()
                .all(|l| l.starts_with("iptables -L ") || l.starts_with("initctl status ")),
            "only reads: {:?}",
            r.ran()
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn guards_file_is_read_only_if_it_is_a_small_regular_file_of_its_own() {
        use std::os::unix::fs::symlink;
        let (base, root, r) = b9();
        let dir = root.path(GUARD_DIR);
        let file = dir.join(GUARD_STATUS);
        let now = 1_794_172_200;
        assert!(read(&root, &r, now).guard.is_some());
        // A link to a file that looks right.
        std::fs::rename(&file, dir.join("real")).unwrap();
        symlink("real", &file).unwrap();
        assert_eq!(read(&root, &r, now).guard, None, "a link");
        std::fs::remove_file(&file).unwrap();
        // A hard link to it.
        std::fs::hard_link(dir.join("real"), &file).unwrap();
        assert_eq!(read(&root, &r, now).guard, None, "two links");
        std::fs::remove_file(&file).unwrap();
        // Too big, though it starts right.
        let mut big = std::fs::read_to_string(dir.join("real")).unwrap();
        big.push_str(&"x".repeat(MAX_GUARD_FILE));
        std::fs::write(&file, big).unwrap();
        assert_eq!(read(&root, &r, now).guard, None, "over 16 KB");
        std::fs::remove_file(&file).unwrap();
        // A folder on the way that is a link.
        std::fs::rename(&dir, base.join("elsewhere")).unwrap();
        std::fs::rename(base.join("elsewhere/real"), base.join("elsewhere/status")).unwrap();
        symlink(base.join("elsewhere"), &dir).unwrap();
        assert_eq!(read(&root, &r, now).guard, None, "a link on the way");
        std::fs::remove_file(&dir).unwrap();
        // A pipe in its place, which must not hang the read.
        std::fs::create_dir_all(&dir).unwrap();
        let made = crate::run::spawn(
            std::path::Path::new("/bin/sh"),
            &["-c", "mkfifo \"$0\"", file.to_str().unwrap()],
            crate::run::RUN_TIMEOUT,
        );
        if made.is_ok_and(|o| o.success) {
            assert_eq!(read(&root, &r, now).guard, None, "a pipe");
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_file_another_user_owns_is_not_trusted() {
        if crate::sys::os::euid() != 0 {
            return;
        }
        let (base, root, r) = b9();
        let file = root.path(GUARD_DIR).join(GUARD_STATUS);
        std::os::unix::fs::chown(&file, Some(5727), Some(5727)).unwrap();
        assert_eq!(read(&root, &r, 1_794_172_200).guard, None);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn guard_reads_its_mode_as_a_fixed_word_and_its_counts_capped() {
        let g1 = "mode log\nupdated 100\nlookups_today 10\nwould_block_today 4\n";
        let read = guard(g1, 120).unwrap();
        assert_eq!(read.mode, GuardMode::Log);
        assert_eq!((read.lookups_today, read.would_block_today), (10, 4));
        assert_eq!(read.blocked_today, 0, "absent is none");
        assert!(read.running);
        // A quiet file means Guard stopped; one from the future does not.
        assert!(!guard(g1, 100 + GUARD_STALE_SECS + 1).unwrap().running);
        assert!(guard(g1, 50).unwrap().running);
        // Anything but its two words is "other", and goes no further.
        let odd = guard("mode b\u{1b}[2Jlock\nupdated 1\nlookups_today 0\n", 1).unwrap();
        assert_eq!(odd.mode, GuardMode::Other);
        // Counts past nine digits are capped, not refused.
        let huge = guard(
            "mode block\nupdated 1\nlookups_today 98765432109876\nblocked_today 18446744073709551615\n",
            1,
        )
        .unwrap();
        assert_eq!(
            (huge.lookups_today, huge.blocked_today),
            (MAX_COUNT, MAX_COUNT)
        );
        // A file without its mode, its time or today's lookups is no Guard.
        for bad in [
            "updated 5\nlookups_today 1\n",
            "mode block\nlookups_today 1\n",
            "mode block\nupdated 5\n",
            "mode block\nupdated soon\nlookups_today 1\n",
            "mode block\nupdated 5\nlookups_today -1\n",
        ] {
            assert_eq!(guard(bad, 5), None, "{bad:?}");
        }
    }

    #[test]
    fn the_rule_and_the_jobs_are_judged_as_the_panel_judged_them() {
        assert!(!rejects_11111(
            "REJECT tcp -- 0.0.0.0/0 0.0.0.0/0 tcp dpt:111110"
        ));
        assert!(!rejects_11111(
            "REJECT udp -- 0.0.0.0/0 0.0.0.0/0 udp dpt:11111"
        ));
        assert!(!rejects_11111(
            "ACCEPT tcp -- 0.0.0.0/0 0.0.0.0/0 tcp dpt:11111"
        ));
        assert!(rejects_11111(
            "DROP tcp -- 0.0.0.0/0 0.0.0.0/0 tcp dpt:11111"
        ));
        let r = FakeRunner::default();
        r.answer("initctl status uploadd", true, "uploadd start/pre-start\n");
        r.answer(
            "initctl status rdxd",
            true,
            "initctl: Unknown job: rdxd\nrdxd2 start/running\n",
        );
        r.answer("initctl status", true, "");
        assert_eq!(jobs_running(&r), Some(1), "on its way counts");
    }

    #[test]
    fn s1_holds_as_many_jobs_as_the_protocol_says() {
        assert_eq!(JOBS.len(), usize::from(S1_JOBS));
    }
}
