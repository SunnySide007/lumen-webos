//! `lumen-guard supervise` itself: the real binary, run as root with every
//! path under a folder of this test's own (`--root`), and the real forwarder
//! behind it on 127.0.0.2:53. What the fake TV in src/supervise/tests.rs
//! can't show: the lock between two processes, SIGTERM, the log on disk, a
//! mount refused, what the supervisor writes, and that it leaves no child
//! behind.
//!
//! These are meant for the build container (`tools/dev.sh make check`),
//! which runs as root in a throwaway filesystem; elsewhere they are skipped
//! unless root, and as root they bind 127.0.0.2:53 and run a real
//! supervisor, so run them there only on a machine of your own. The mount
//! test also needs a mount namespace of its own (`unshare -m`, so
//! CAP_SYS_ADMIN), which the container doesn't grant: there it says
//! "skipped" and passes. One at a time, since each forwarder takes
//! 127.0.0.2:53. Made-up addresses only (192.0.2.0/24, RFC 5737).
//!
//! The upstream, 192.0.2.1, never answers, so Guard answers only what its
//! rules block (in block mode, with these rules, the start-up's probe name)
//! and the supervisor never gets past the check of `us.lgtvsdp.com`.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const GUARD: &str = "var/lib/lumen/guard";
const LOG: &str = "var/lib/lumen/log/lumen-guard.log";
/// Allowed exactly, so Guard can block by default; the start-up's probe
/// name is on no list, so Guard answers it with 0.0.0.0 itself.
const MUST_RESOLVE: &[&str] = &[
    "us.lgtvsdp.com",
    "lgtvsdp.com",
    "us.lgeapi.com",
    "www.netflix.com",
    "www.amazon.com",
    "atv-ps.amazon.com",
    "plex.tv",
    "www.googleapis.com",
    "www.youtube.com",
    "spclient.wg.spotify.com",
    "heartbeat.lumen.invalid",
];
const FAILED_OPEN: &str = "resolv.conf is connman's, no nat rules, Guard stopped (fail open)";

fn root_user() -> bool {
    fs::read_to_string("/proc/self/status").is_ok_and(|status| {
        status
            .lines()
            .any(|line| line.starts_with("Uid:") && line.split_whitespace().nth(2) == Some("0"))
    })
}

/// The lock, or None (and a note) when this test can't run here.
fn as_root() -> Option<std::sync::MutexGuard<'static, ()>> {
    if !root_user() {
        eprintln!("skipped: not root");
        return None;
    }
    Some(ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner()))
}

fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn write(path: &Path, text: &str, bits: u32) {
    fs::write(path, text).unwrap();
    mode(path, bits);
}

/// A TV under a folder of its own: Guard's folder with the binary, rules and
/// an upstream file, connman's resolv.conf and the link to it, an empty
/// mount list, and a fake iptables that keeps the nat table in a file
/// beside the root.
struct Tv {
    base: PathBuf,
    root: PathBuf,
    running: Vec<Child>,
}

impl Tv {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "lumen-guard-supervise-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        for dir in [
            "",
            "var",
            "var/lib",
            "var/lib/lumen",
            GUARD,
            "var/lib/lumen/guard/rules",
            "var/lib/lumen/guard/rules/imported",
            "var/lib/misc",
            "var/luna",
            "var/luna/preferences",
            "etc",
            "proc",
            "proc/self",
            "usr",
            "usr/sbin",
        ] {
            let dir = root.join(dir);
            fs::create_dir_all(&dir).unwrap();
            mode(&dir, 0o755);
        }
        let tv = Self {
            base,
            root,
            running: Vec::new(),
        };
        let bin = tv.path(&format!("{GUARD}/lumen-guard"));
        fs::copy(env!("CARGO_BIN_EXE_lumen-guard"), &bin).unwrap();
        mode(&bin, 0o755);
        let allow: String = MUST_RESOLVE.iter().map(|n| format!("={n}\n")).collect();
        write(
            &tv.path(&format!("{GUARD}/rules/allowlist.txt")),
            &allow,
            0o644,
        );
        for empty in ["carve-outs.txt", "required-blocks.txt"] {
            write(&tv.path(&format!("{GUARD}/rules/{empty}")), "", 0o644);
        }
        write(&tv.path(&format!("{GUARD}/upstream")), "192.0.2.1\n", 0o644);
        write(
            &tv.path("var/lib/misc/resolv.conf"),
            "nameserver 127.0.0.1\n",
            0o644,
        );
        symlink(
            tv.path("var/lib/misc/resolv.conf"),
            tv.path("etc/resolv.conf"),
        )
        .unwrap();
        write(&tv.path("proc/mounts"), "", 0o644);
        write(&tv.path(OOM), "0\n", 0o644);
        let (calls, nat) = (tv.base.join("calls"), tv.base.join("nat"));
        write(&nat, "", 0o644);
        write(
            &tv.path("usr/sbin/iptables"),
            &format!(
                "#!/bin/sh\n\
                 echo \"$*\" >>{calls}\n\
                 nat={nat}\n\
                 case \"$*\" in\n\
                 \"-t nat -S OUTPUT\") echo '-P OUTPUT ACCEPT'; sed 's/^/-A OUTPUT /' \"$nat\" ;;\n\
                 \"-t nat -A OUTPUT \"*) echo \"${{*#-t nat -A OUTPUT }}\" >>\"$nat\" ;;\n\
                 \"-t nat -D OUTPUT \"*) spec=${{*#-t nat -D OUTPUT }}; grep -qxF -- \"$spec\" \"$nat\" || exit 1; \
                 grep -vxF -- \"$spec\" \"$nat\" >\"$nat.new\"; mv \"$nat.new\" \"$nat\" ;;\n\
                 *) exit 2 ;;\n\
                 esac\n",
                calls = calls.display(),
                nat = nat.display()
            ),
            0o755,
        );
        tv
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn block_mode(&self) {
        write(&self.path(&format!("{GUARD}/mode")), "block\n", 0o644);
    }

    fn supervise(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lumen-guard"));
        command.args(["supervise", "--root"]).arg(&self.root);
        command
    }

    /// A supervisor in the background; its pid.
    fn start(&mut self) -> u32 {
        let child = self
            .supervise()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        self.running.push(child);
        pid
    }

    fn log(&self) -> String {
        fs::read_to_string(self.path(LOG)).unwrap_or_default()
    }

    /// Waits up to `secs` for the log to hold `text`.
    fn wait_for(&self, text: &str, secs: u64) {
        let end = Instant::now() + Duration::from_secs(secs);
        while !self.log().contains(text) {
            assert!(
                Instant::now() < end,
                "never logged {text:?}:\n{}",
                self.log()
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// The forwarder's pid, from the supervisor's line about it.
    fn forwarder(&self) -> u32 {
        let log = self.log();
        let rest = log
            .split("Guard started (pid ")
            .nth(1)
            .unwrap_or_else(|| panic!("no forwarder in the log:\n{log}"));
        rest.split(')').next().unwrap().parse().unwrap()
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.base.join("calls")).unwrap_or_default()
    }

    /// Every path under the root: what it is, its mode, and its text (or,
    /// for a large file, its size and time).
    fn snapshot(&self) -> BTreeMap<String, String> {
        fn walk(dir: &Path, root: &Path, into: &mut BTreeMap<String, String>) {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                let meta = fs::symlink_metadata(&path).unwrap();
                let rel = path.strip_prefix(root).unwrap().display().to_string();
                let what = if meta.is_symlink() {
                    format!("link {}", fs::read_link(&path).unwrap().display())
                } else if meta.is_dir() {
                    walk(&path, root, into);
                    format!("dir {:o}", meta.mode() & 0o7777)
                } else if meta.len() < 65_536 {
                    format!(
                        "file {:o} {:?}",
                        meta.mode() & 0o7777,
                        fs::read_to_string(&path).unwrap_or_default()
                    )
                } else {
                    format!(
                        "file {:o} {} bytes at {}",
                        meta.mode() & 0o7777,
                        meta.len(),
                        meta.mtime()
                    )
                };
                into.insert(rel, what);
            }
        }
        let mut all = BTreeMap::new();
        walk(&self.root, &self.root, &mut all);
        all
    }
}

impl Drop for Tv {
    fn drop(&mut self) {
        for child in &mut self.running {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Ok(pid) = fs::read_to_string(self.path(&format!("{GUARD}/lumen-guard.pid"))) {
            let _ = Command::new("kill")
                .args(["-KILL", pid.trim()])
                .stderr(Stdio::null())
                .status();
        }
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn wait_exit(child: &mut Child, secs: u64) -> ExitStatus {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        assert!(Instant::now() < end, "still running after {secs} s");
        thread::sleep(Duration::from_millis(50));
    }
}

fn gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

/// The supervisor's own OOM score adjustment, as /proc shows it.
const OOM: &str = "proc/self/oom_score_adj";

/// What a run may leave changed under the root: its log folder and log,
/// its lock, Guard's resolv.conf, Guard's own status and lookup log, and
/// the supervisor's OOM score.
const ITS_FILES: &[&str] = &[
    "var/lib/lumen/log",
    LOG,
    "var/lib/lumen/guard/supervisor.pid",
    "var/lib/lumen/guard/resolv.conf",
    "var/lib/lumen/guard/status",
    "var/lib/lumen/guard/lookups.log",
    OOM,
];

#[test]
fn a_mount_refused_fails_open_and_the_run_writes_only_its_own_files() {
    let Some(_one) = as_root() else { return };
    let mut tv = Tv::new("mount");
    tv.block_mode();
    // A link where connman's file should be: the supervisor won't mount over
    // it.
    let resolv = tv.path("var/lib/misc/resolv.conf");
    fs::rename(&resolv, tv.path("var/lib/misc/resolv.conf.real")).unwrap();
    symlink(tv.path("var/lib/misc/resolv.conf.real"), &resolv).unwrap();
    let before = tv.snapshot();

    tv.start();
    let status = wait_exit(tv.running.last_mut().unwrap(), 60);
    assert_eq!(status.code(), Some(0), "{}", tv.log());
    let log = tv.log();
    assert!(log.contains("lumen-guard supervise: start\n"), "{log}");
    assert!(
        log.contains("/var/lib/misc/resolv.conf is not a plain file of root's"),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "FAILED to mount /var/lib/lumen/guard/resolv.conf over /var/lib/misc/resolv.conf; {FAILED_OPEN}"
        )),
        "{log}"
    );
    // Every line of the supervisor's, each whole, with its time first.
    for line in log.lines().filter(|l| l.contains("lumen-guard supervise:")) {
        assert!(line.starts_with('['), "{line:?}");
    }
    // The forwarder was waited for, its pid file went, the lock is empty.
    assert!(gone(tv.forwarder()));
    assert!(!tv.path(&format!("{GUARD}/lumen-guard.pid")).exists());
    assert_eq!(
        fs::read_to_string(tv.path(&format!("{GUARD}/supervisor.pid"))).unwrap(),
        ""
    );
    // Root's alone: the log folder and the log; the resolver readable by all.
    let meta = |p: &str| fs::metadata(tv.path(p)).unwrap().mode() & 0o777;
    assert_eq!(meta("var/lib/lumen/log"), 0o700);
    assert_eq!(meta(LOG), 0o600);
    assert_eq!(meta(&format!("{GUARD}/resolv.conf")), 0o644);
    // Only a listing of the rules, on the way out; none added.
    assert!(
        tv.calls().lines().all(|l| l == "-t nat -S OUTPUT"),
        "{}",
        tv.calls()
    );

    let after = tv.snapshot();
    for (path, was) in &before {
        if !ITS_FILES.contains(&path.as_str()) {
            assert_eq!(after.get(path), Some(was), "{path} changed");
        }
    }
    for path in after.keys() {
        assert!(
            before.contains_key(path) || ITS_FILES.contains(&path.as_str()),
            "{path} is new"
        );
    }
}

#[test]
fn a_second_supervisor_is_refused_and_leaves_the_first_ones_log_alone() {
    let Some(_one) = as_root() else { return };
    let mut tv = Tv::new("second");
    // Log mode: the probe goes to the silent upstream, so the first
    // supervisor waits in its start-up.
    let first = tv.start();
    tv.wait_for("Guard started (pid", 10);
    let log = tv.log();
    let inode = fs::metadata(tv.path(LOG)).unwrap().ino();

    let mut second = tv
        .supervise()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = wait_exit(&mut second, 10);
    let mut said = String::new();
    std::io::Read::read_to_string(&mut second.stderr.take().unwrap(), &mut said).unwrap();
    assert_eq!(status.code(), Some(1));
    assert!(
        said.contains(&format!(
            "lumen-guard supervise: another supervisor runs (pid {first}); nothing done"
        )),
        "{said}"
    );
    assert_eq!(fs::metadata(tv.path(LOG)).unwrap().ino(), inode);
    assert!(tv.log().starts_with(&log));
    assert!(!tv.log().contains("another supervisor"));
    assert!(!tv.path(&format!("{LOG}.1")).exists());
}

#[test]
fn sigterm_fails_open_then_ends_with_its_forwarder_waited_for() {
    let Some(_one) = as_root() else { return };
    let mut tv = Tv::new("sigterm");
    let supervisor = tv.start();
    tv.wait_for("Guard started (pid", 10);
    let forwarder = tv.forwarder();
    assert!(!gone(forwarder));
    assert_eq!(
        fs::read_to_string(tv.path(&format!("{GUARD}/supervisor.pid"))).unwrap(),
        format!("{supervisor}\n")
    );
    // Lowered once the forwarder runs, so the forwarder keeps its own.
    assert_eq!(fs::read_to_string(tv.path(OOM)).unwrap(), "-900\n");
    assert!(
        tv.log()
            .contains("OOM score adjustment: 0 inherited; the supervisor's -900, Guard's 0"),
        "{}",
        tv.log()
    );

    let killed = Command::new("kill")
        .args(["-TERM", &supervisor.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = wait_exit(tv.running.last_mut().unwrap(), 20);
    assert_eq!(status.code(), Some(0), "{}", tv.log());
    assert!(
        tv.log().contains(&format!(
            "the supervisor was asked to stop (SIGTERM); {FAILED_OPEN}"
        )),
        "{}",
        tv.log()
    );
    // No zombie, no orphan: the forwarder ended and was waited for.
    assert!(gone(forwarder));
    // It wrote its status as SIGTERM ended it.
    assert!(tv.path(&format!("{GUARD}/status")).exists());
    assert!(!tv.path(&format!("{GUARD}/lumen-guard.pid")).exists());
    assert_eq!(
        fs::read_to_string(tv.path(&format!("{GUARD}/supervisor.pid"))).unwrap(),
        ""
    );
}

#[test]
fn in_a_mount_namespace_the_mount_goes_in_read_only_and_comes_out() {
    let Some(_one) = as_root() else { return };
    let unshare = ["-m", "--propagation", "private"];
    let can = Command::new("unshare")
        .args(unshare)
        .arg("true")
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !can {
        eprintln!("skipped: no mount namespace here (unshare -m)");
        return;
    }
    let mut tv = Tv::new("namespace");
    tv.block_mode();
    let mut command = Command::new("unshare");
    command
        .args(unshare)
        .arg(env!("CARGO_BIN_EXE_lumen-guard"))
        .args(["supervise", "--root"])
        .arg(&tv.root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    tv.running.push(command.spawn().unwrap());
    let status = wait_exit(tv.running.last_mut().unwrap(), 60);
    assert_eq!(status.code(), Some(0), "{}", tv.log());
    let log = tv.log();
    assert!(
        log.contains("the mount over /var/lib/misc/resolv.conf is read-only"),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "no answer for us.lgtvsdp.com through Guard; {FAILED_OPEN}"
        )),
        "{log}"
    );
    assert!(gone(tv.forwarder()));
}
