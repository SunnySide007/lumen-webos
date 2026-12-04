//! The real thing behind [`Os`]: the TV's files, its mount table, its
//! iptables, and the forwarder as a child process. The unit tests use a fake
//! instead (tests.rs); tests/supervise.rs runs this one, as root, with every
//! path under a folder of its own ([`Paths::under`]).
//!
//! iptables is found once, in `/usr/sbin`, `/sbin`, `/usr/bin` or `/bin`,
//! and run only if it and its folder are root's and writable by no one else.
//! It runs by the path that was checked (any link resolved, with `iptables`
//! as its name, which a multi-call binary reads), with fixed arguments,
//! without a shell, with stdin from /dev/null, an environment of only
//! `PATH`, and a deadline of 5 s; its output is capped. (lumend's `run.rs` is
//! the pattern, copied rather than shared.)
//!
//! A panic would end the supervisor without its fail-open (the release build
//! aborts), so a panic hook does a best-effort one, with the normal path's
//! retries: [`arm_panic_hook`]. Once the forwarder runs, the supervisor
//! lowers its own OOM score adjustment to -900 unless it is lower already,
//! and raises the forwarder's to 0 if it inherited less, so short of memory
//! the kernel ends Guard, which the supervisor fails open for, first.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use super::files::{self, Lock};
use super::{GUARD_LINE, OURS_TEXT, Os, Output, Taken};
use crate::guard::unix_now;
use crate::sys;

/// How long one iptables run may take.
const RUN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: u64 = 64 << 10;
const CHILD_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
/// Where iptables may be, under the root.
const SEARCH: [&str; 4] = ["usr/sbin", "sbin", "usr/bin", "bin"];
const WAIT_TICK: Duration = Duration::from_millis(10);
/// How often a sleep looks for SIGTERM.
const STOP_TICK: Duration = Duration::from_millis(100);
/// How long a forwarder that was sent SIGKILL is waited for.
const REAP_WAIT: Duration = Duration::from_secs(5);
const ROOT: u32 = 0;
/// The supervisor's own OOM score adjustment, as /proc shows it.
const OOM_SCORE_ADJ_FILE: &str = "/proc/self/oom_score_adj";
/// What the supervisor lowers its own to once the forwarder runs, unless it
/// is lower already.
const OOM_SUPERVISOR: i32 = -900;
/// What the forwarder's is raised to when it inherited less.
const OOM_FORWARDER: i32 = 0;
/// Between two unmounts in the panic hook's fail-open, when one fails.
const PANIC_UNMOUNT_PAUSE: Duration = Duration::from_millis(200);

/// Every path the supervisor uses, under one root: `/` on the TV.
#[derive(Debug, Clone)]
pub struct Paths {
    pub kill: PathBuf,
    pub lumen: PathBuf,
    pub log_dir: PathBuf,
    pub log: PathBuf,
    pub dir: PathBuf,
    pub bin: PathBuf,
    pub pid_file: PathBuf,
    pub lock: PathBuf,
    pub ours: PathBuf,
    pub resolv: PathBuf,
    pub etc_resolv: PathBuf,
    pub mounts: PathBuf,
    pub connman: PathBuf,
    pub upstream_file: PathBuf,
    pub oom_score_adj: PathBuf,
    /// /proc, for the forwarder's OOM score adjustment.
    pub proc: PathBuf,
    pub search: Vec<PathBuf>,
}

impl Paths {
    /// The TV's paths (mod.rs's constants) under `root`.
    pub fn under(root: &Path) -> Self {
        let at = |path: &str| root.join(path.trim_start_matches('/'));
        Self {
            kill: at(super::KILL),
            lumen: at(super::LUMEN),
            log_dir: at(super::LOG_DIR),
            log: at(super::LOG),
            dir: at(super::DIR),
            bin: at(super::BIN),
            pid_file: at(super::PID_FILE),
            lock: at(super::LOCK),
            ours: at(super::OURS),
            resolv: at(super::RESOLV),
            etc_resolv: at(super::ETC_RESOLV),
            mounts: at(super::MOUNTS),
            connman: at(super::CONNMAN),
            upstream_file: at(super::UPSTREAM_FILE),
            oom_score_adj: at(OOM_SCORE_ADJ_FILE),
            proc: at("/proc"),
            search: SEARCH.iter().map(|dir| root.join(dir)).collect(),
        }
    }
}

/// The paths, for the panic hook.
static PANIC_PATHS: OnceLock<Paths> = OnceLock::new();
/// Set just before the forwarder starts, cleared when this run's own
/// fail-open is done: whether a panic has anything to undo.
static ARMED: AtomicBool = AtomicBool::new(false);
/// The forwarder's pid while it is this process's child and not yet waited
/// for (0 otherwise), so a panic never signals a pid someone else has now.
static CHILD: AtomicU32 = AtomicU32::new(0);

/// One line for the log, in one write: the log is open for appending, so
/// the forwarder's lines and these never interleave within a line.
fn say_line(line: &str) {
    let text = format!("[{}] lumen-guard supervise: {line}\n", unix_now());
    // Never a panic over a closed stderr: the line is only lost.
    let _ = io::stderr().lock().write_all(text.as_bytes());
}

/// The supervisor on the TV.
pub struct Tv {
    paths: Paths,
    lock: Option<File>,
    child: Option<Child>,
    /// The child has been waited for: its pid is no longer ours to signal.
    reaped: bool,
    iptables: Option<Result<PathBuf, String>>,
}

impl Tv {
    pub fn new(paths: Paths) -> Self {
        Self {
            paths,
            lock: None,
            child: None,
            reaped: false,
            iptables: None,
        }
    }

    fn mark_reaped(&mut self) {
        self.reaped = true;
        CHILD.store(0, Ordering::SeqCst);
    }
}

impl Os for Tv {
    fn say(&mut self, line: &str) {
        say_line(line);
    }

    fn kill_switch(&mut self) -> bool {
        self.paths.kill.exists()
    }

    fn stopping(&mut self) -> bool {
        sys::stopping()
    }

    fn sleep(&mut self, time: Duration) {
        thread::sleep(time);
    }

    fn sleep_or_stop(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while !sys::stopping() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            thread::sleep(left.min(STOP_TICK));
        }
    }

    fn lock(&mut self) -> Result<Taken, String> {
        // The binary root runs and every file of Guard's live under these:
        // unless both are root's alone, nothing is started at all.
        files::folder_ok(&self.paths.lumen, ROOT)?;
        files::folder_ok(&self.paths.dir, ROOT)?;
        match files::take_lock(&self.paths.lock, ROOT)? {
            Lock::Mine(file) => {
                files::rewrite(&file, &format!("{}\n", std::process::id()))
                    .map_err(|e| format!("cannot write {}: {e}", self.paths.lock.display()))?;
                self.lock = Some(file);
                Ok(Taken::Mine)
            }
            Lock::Held(pid) => Ok(Taken::Held(pid)),
        }
    }

    fn open_log(&mut self) {
        let null = OpenOptions::new().read(true).write(true).open("/dev/null");
        let paths = &self.paths;
        let log = files::open_log(&paths.lumen, &paths.log_dir, &paths.log, ROOT);
        let Ok(null) = null else {
            self.say("cannot open /dev/null; output stays where it was");
            return;
        };
        let moved = match &log {
            Ok(file) => sys::redirect_stdio(null.as_fd(), file.as_fd()),
            Err(why) => {
                self.say(why);
                self.say("no log: this run's output goes to /dev/null");
                sys::redirect_stdio(null.as_fd(), null.as_fd())
            }
        };
        if let Err(err) = moved {
            self.say(&format!("cannot move output to the log: {err}"));
        }
    }

    fn guard_running(&mut self) -> Option<u32> {
        files::guard_running(&self.paths.pid_file, super::LISTEN, ROOT)
    }

    fn binary_ok(&mut self) -> bool {
        files::program_ok(&self.paths.bin, ROOT)
    }

    fn upstream(&mut self) -> String {
        match files::upstream(&self.paths.connman, &self.paths.upstream_file, ROOT) {
            Ok(found) => found,
            Err(why) => {
                self.say(&format!("note: {why}"));
                String::new()
            }
        }
    }

    fn spawn(&mut self, upstream: Ipv4Addr) -> Result<u32, String> {
        ARMED.store(true, Ordering::SeqCst);
        let bin = &self.paths.bin;
        // stdout and stderr are this process's, so the log's.
        let child = Command::new(bin)
            .args(super::forwarder_args(&self.paths.dir, upstream))
            .stdin(Stdio::null())
            .spawn()
            .map_err(|e| format!("{}: {e}", bin.display()))?;
        let pid = child.id();
        CHILD.store(pid, Ordering::SeqCst);
        self.child = Some(child);
        self.reaped = false;
        for line in order_oom_scores(&self.paths, pid) {
            self.say(&line);
        }
        Ok(pid)
    }

    fn alive(&mut self) -> bool {
        if self.reaped {
            return false;
        }
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) | Err(_) => {
                self.mark_reaped();
                false
            }
        }
    }

    fn terminate(&mut self) {
        if let Some(child) = self.child.as_ref().filter(|_| !self.reaped) {
            let _ = sys::terminate(child.id());
        }
    }

    fn kill(&mut self) {
        if let Some(child) = self.child.as_mut().filter(|_| !self.reaped) {
            let _ = child.kill();
        }
    }

    fn reap(&mut self) {
        let end = Instant::now() + REAP_WAIT;
        while self.alive() && Instant::now() < end {
            thread::sleep(WAIT_TICK);
        }
    }

    fn write_pid(&mut self, pid: u32) -> Result<(), String> {
        let path = &self.paths.pid_file;
        files::write_pid(path, pid).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn remove_pid(&mut self, pid: u32) {
        files::remove_pid(&self.paths.pid_file, pid);
    }

    fn probe(&mut self, name: &str) -> bool {
        let listen = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), 53);
        matches!(crate::ask(listen, name), Ok(true))
    }

    fn write_ours(&mut self) -> Result<(), String> {
        let path = &self.paths.ours;
        files::write_ours(path, OURS_TEXT).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn mounted(&mut self) -> bool {
        files::mounted(&self.paths.resolv, &self.paths.ours, &self.paths.mounts)
    }

    fn umount(&mut self) -> Result<(), String> {
        let resolv = &self.paths.resolv;
        sys::unmount(resolv).map_err(|e| format!("umount {}: {e}", resolv.display()))
    }

    fn bind_mount(&mut self) -> Result<(), String> {
        let (ours, resolv) = (&self.paths.ours, &self.paths.resolv);
        // Checked just before: the mount covers connman's own file, never
        // what a link in its place would send it to.
        files::mount_target_ok(resolv, ROOT)?;
        sys::bind_mount(ours, resolv)
            .map_err(|e| format!("mount --bind {} {}: {e}", ours.display(), resolv.display()))
    }

    fn remount_read_only(&mut self) -> Result<(), String> {
        let (ours, resolv) = (&self.paths.ours, &self.paths.resolv);
        sys::remount_bind_read_only(ours, resolv).map_err(|e| {
            format!(
                "mount -o remount,bind,ro {} {}: {e}",
                ours.display(),
                resolv.display()
            )
        })
    }

    fn names_guard(&mut self) -> bool {
        files::names(&self.paths.etc_resolv, GUARD_LINE)
    }

    fn iptables(&mut self, args: &[&str]) -> Result<Output, String> {
        let search = &self.paths.search;
        let program = self
            .iptables
            .get_or_insert_with(|| find_program(search, "iptables", ROOT))
            .clone()?;
        run(&program, "iptables", args, RUN_TIMEOUT)
    }

    fn release(&mut self) {
        ARMED.store(false, Ordering::SeqCst);
        if let Some(file) = &self.lock {
            let _ = files::rewrite(file, "");
        }
    }
}

/// Once the forwarder (`pid`) runs: short of memory, the kernel should end
/// Guard, which the supervisor sees and fails open for, before the
/// supervisor, whose end would leave Guard in place with no one watching
/// it. From the score both inherited, the supervisor's is only ever lowered
/// and the forwarder's only ever raised ([`oom_scores`]). The lines to log:
/// what each is now, after a note for any write that failed.
fn order_oom_scores(paths: &Paths, pid: u32) -> Vec<String> {
    let mine = &paths.oom_score_adj;
    let inherited = match read_score(mine) {
        Ok(score) => score,
        Err(e) => {
            return vec![format!(
                "note: cannot read {}: {e}; OOM scores left as they are",
                mine.display()
            )];
        }
    };
    let (lower, raise) = oom_scores(inherited);
    let mut lines = Vec::new();
    let (mut supervisor, mut forwarder) = (inherited, inherited);
    if let Some(score) = raise {
        let path = paths.proc.join(pid.to_string()).join("oom_score_adj");
        match write_score(&path, score) {
            Ok(()) => forwarder = score,
            Err(e) => lines.push(format!(
                "note: cannot raise Guard's OOM score ({}): {e}",
                path.display()
            )),
        }
    }
    if let Some(score) = lower {
        match write_score(mine, score) {
            Ok(()) => supervisor = score,
            Err(e) => lines.push(format!(
                "note: cannot lower the supervisor's OOM score ({}): {e}",
                mine.display()
            )),
        }
    }
    lines.push(format!(
        "OOM score adjustment: {inherited} inherited; the supervisor's {supervisor}, Guard's {forwarder}"
    ));
    lines
}

/// From the OOM score adjustment the supervisor and the forwarder both
/// inherited: what to set the supervisor's to (only ever lower) and the
/// forwarder's (only ever higher); `None` leaves one as it is.
fn oom_scores(inherited: i32) -> (Option<i32>, Option<i32>) {
    (
        (inherited > OOM_SUPERVISOR).then_some(OOM_SUPERVISOR),
        (inherited < OOM_FORWARDER).then_some(OOM_FORWARDER),
    )
}

fn read_score(path: &Path) -> io::Result<i32> {
    let text = fs::read_to_string(path)?;
    let text = text.trim();
    text.parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("not a number: {text:?}"),
        )
    })
}

/// `score` into a /proc file that is there already (never a new file).
fn write_score(path: &Path, score: i32) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .open(path)?
        .write_all(format!("{score}\n").as_bytes())
}

/// After the usual panic message (into the log), a best-effort fail-open if
/// this run has started the forwarder and not yet failed open itself.
pub fn arm_panic_hook(paths: Paths) {
    let _ = PANIC_PATHS.set(paths);
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        if ARMED.swap(false, Ordering::SeqCst)
            && let Some(paths) = PANIC_PATHS.get()
        {
            fail_open_after_panic(paths, CHILD.load(Ordering::SeqCst));
        }
    }));
}

/// The fail-open in its order, as far as a panicking process can take it,
/// with the normal path's retries: every copy of the mount out (a short
/// pause after an unmount that fails), then Guard's rules (each listing
/// tried again a second later, and a rule iptables won't delete by its spec
/// deleted by its number), then SIGTERM to `child` (the forwarder, if it is
/// still this process's; 0 if not). It waits for nothing after the SIGTERM,
/// and one line says how it went.
pub fn fail_open_after_panic(paths: &Paths, child: u32) {
    for _ in 0..super::UNMOUNT_TRIES {
        if !files::mounted(&paths.resolv, &paths.ours, &paths.mounts) {
            break;
        }
        if sys::unmount(&paths.resolv).is_err() {
            thread::sleep(PANIC_UNMOUNT_PAUSE);
        }
    }
    let unmounted = !files::mounted(&paths.resolv, &paths.ours, &paths.mounts);
    let rules_out = remove_rules_after_panic(paths);
    let stopped = child > 1 && sys::terminate(child).is_ok();
    say_line(&format!(
        "the supervisor panicked; {}, {}, {} (fail open, best effort)",
        if unmounted {
            "resolv.conf is connman's"
        } else {
            "FAILED to unmount the mount over resolv.conf"
        },
        if rules_out {
            "no nat rules"
        } else {
            "FAILED to remove a nat rule"
        },
        if stopped {
            "Guard sent SIGTERM"
        } else {
            "no forwarder of this run's to stop"
        }
    ));
}

/// Guard's rules out, as `remove_rules` takes them out, without the
/// supervisor's state (only its paths).
fn remove_rules_after_panic(paths: &Paths) -> bool {
    let Ok(program) = find_program(&paths.search, "iptables", ROOT) else {
        return false;
    };
    let once = |args: &[&str]| {
        run(&program, "iptables", args, RUN_TIMEOUT)
            .ok()
            .filter(|out| out.success)
    };
    // A listing that fails (the xtables lock held a moment) gets a second
    // try, as in the normal path.
    let retried = |args: &[&str]| {
        once(args).or_else(|| {
            thread::sleep(super::ONE_SECOND);
            once(args)
        })
    };
    let mut n = 0;
    loop {
        let Some(listed) = retried(&["-t", "nat", "-S", "OUTPUT"]) else {
            return false;
        };
        let Some(spec) = listed.stdout.lines().find_map(super::guards_spec) else {
            return true;
        };
        if n >= super::RULE_TRIES {
            return false;
        }
        let mut args = vec!["-t", "nat", "-D"];
        args.extend(spec.split_whitespace());
        if once(&args).is_none() {
            let Some(listed) = retried(&["-t", "nat", "-L", "OUTPUT", "-n", "--line-numbers"])
            else {
                return false;
            };
            let Some(num) = super::guards_rule_number(&listed.stdout) else {
                return false;
            };
            // Never tried twice: a second try could hit another rule.
            if once(&["-t", "nat", "-D", "OUTPUT", num]).is_none() {
                return false;
            }
        }
        n += 1;
    }
}

/// Where `name` is, in the first of `dirs` that has it: the file it leads
/// to, any link resolved, if that is an executable `root` alone can change,
/// in a folder `root` alone can change, and the folder named is `root`'s
/// alone too. The caller runs that file, under `name`.
pub fn find_program(dirs: &[PathBuf], name: &str, root: u32) -> Result<PathBuf, String> {
    for dir in dirs {
        let path = dir.join(name);
        if fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let real = fs::canonicalize(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let file_ok = files::program_ok(&real, root);
        let folder_ok = |p: &Path| fs::metadata(p).is_ok_and(|m| files::roots_alone(&m, root));
        if file_ok && real.parent().is_some_and(folder_ok) && folder_ok(dir) {
            return Ok(real);
        }
        return Err(format!(
            "{} is not a program only root can change",
            path.display()
        ));
    }
    let dirs: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    Err(format!("no {name} in {}", dirs.join(", ")))
}

/// Runs `program`, named `name`, with `args` as the header says, and kills
/// it at `timeout`. Its output is read once it has ended: iptables's is a few
/// lines, and one that filled the pipe would only meet the deadline.
pub fn run(program: &Path, name: &str, args: &[&str], timeout: Duration) -> Result<Output, String> {
    let shown = program.display();
    let mut child = Command::new(program)
        .arg0(name)
        .args(args)
        .env_clear()
        .env("PATH", CHILD_PATH)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{shown}: {e}"))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(WAIT_TICK),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{shown} gave no answer in {} s", timeout.as_secs()));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{shown}: {e}"));
            }
        }
    };
    Ok(Output {
        success: status.success(),
        stdout: read_pipe(child.stdout.take()),
        stderr: read_pipe(child.stderr.take()),
    })
}

/// What an ended program left in its pipe, capped.
fn read_pipe(pipe: Option<impl Read>) -> String {
    let mut bytes = Vec::new();
    if let Some(pipe) = pipe {
        let _ = pipe.take(MAX_OUTPUT).read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;

    /// A folder of this test's own, 0755, removed when it goes.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(what: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("lumen-guard-tv-{what}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn executable(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn the_tvs_paths_are_the_constants_and_a_root_moves_them_all() {
        let tv = Paths::under(Path::new("/"));
        assert_eq!(tv.lock, Path::new(super::super::LOCK));
        assert_eq!(tv.bin, Path::new(super::super::BIN));
        assert_eq!(tv.kill, Path::new(super::super::KILL));
        assert_eq!(tv.search[0], Path::new("/usr/sbin"));
        assert_eq!(tv.oom_score_adj, Path::new("/proc/self/oom_score_adj"));
        assert_eq!(tv.proc, Path::new("/proc"));
        let test = Paths::under(Path::new("/scratch"));
        assert_eq!(test.resolv, Path::new("/scratch/var/lib/misc/resolv.conf"));
        assert_eq!(test.search[3], Path::new("/scratch/bin"));
    }

    #[test]
    fn runs_a_program_with_only_path_under_its_name_and_reads_its_output() {
        let out = run(
            Path::new("/bin/sh"),
            "iptables",
            &[
                "-c",
                "echo \"$PATH\"; echo \"$HOME\"; echo \"$0\"; echo oops >&2; exit 3",
            ],
            RUN_TIMEOUT,
        )
        .unwrap();
        assert!(!out.success);
        assert_eq!(out.stdout, format!("{CHILD_PATH}\n\niptables\n"));
        assert_eq!(out.stderr, "oops\n");
    }

    #[test]
    fn kills_a_program_at_its_deadline() {
        let started = Instant::now();
        let err = run(
            Path::new("/bin/sh"),
            "sh",
            &["-c", "sleep 5; :"],
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(err.contains("no answer"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn finds_only_a_program_root_alone_can_change_and_gives_its_real_path() {
        let s = Scratch::new("find");
        let prog = s.0.join("xtables-multi");
        executable(&prog, "#!/bin/sh\n");
        std::os::unix::fs::symlink("xtables-multi", s.0.join("iptables")).unwrap();
        let me = sys::euid();
        let dirs = [s.0.clone()];
        assert_eq!(find_program(&dirs, "iptables", me), Ok(prog.clone()));
        // Someone else's root.
        let refused = |root| find_program(&dirs, "iptables", root).unwrap_err();
        assert!(refused(me + 1).contains("only root"));
        fs::set_permissions(&prog, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(refused(me).contains("only root"));
        fs::set_permissions(&prog, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&s.0, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(refused(me).contains("only root"));
        fs::set_permissions(&s.0, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            find_program(&dirs, "nothing-here", me)
                .unwrap_err()
                .starts_with("no ")
        );
    }

    /// A panic after the start: Guard's rules out by their spec, someone
    /// else's left, and the forwarder sent SIGTERM. Root only: iptables is
    /// run only if root owns it.
    #[test]
    fn a_panic_takes_the_rules_out_and_stops_the_forwarder() {
        if sys::euid() != ROOT {
            eprintln!("skipped: not root");
            return;
        }
        let s = Scratch::new("panic");
        let root = &s.0;
        let sbin = root.join("usr/sbin");
        fs::create_dir_all(&sbin).unwrap();
        fs::set_permissions(&sbin, fs::Permissions::from_mode(0o755)).unwrap();
        let nat = root.join("nat");
        let guards = "-p udp --dport 53 ! -o lo ! -d 192.0.2.1 -m dscp ! --dscp 7 -j DNAT --to-destination 127.0.0.2:53";
        let others = "-p udp --dport 53 -j DNAT --to-destination 192.0.2.99:53";
        fs::write(&nat, format!("{guards}\n{others}\n")).unwrap();
        executable(
            &sbin.join("iptables"),
            &format!(
                "#!/bin/sh\nnat={nat}\ncase \"$*\" in\n\
                 \"-t nat -S OUTPUT\") echo '-P OUTPUT ACCEPT'; sed 's/^/-A OUTPUT /' \"$nat\" ;;\n\
                 \"-t nat -D OUTPUT \"*) spec=${{*#-t nat -D OUTPUT }}; grep -qxF -- \"$spec\" \"$nat\" || exit 1; \
                 grep -vxF -- \"$spec\" \"$nat\" >\"$nat.new\"; mv \"$nat.new\" \"$nat\" ;;\n\
                 *) exit 2 ;;\nesac\n",
                nat = nat.display()
            ),
        );
        let paths = Paths::under(root);
        let mut forwarder = Command::new("sleep").arg("30").spawn().unwrap();
        fail_open_after_panic(&paths, forwarder.id());
        let status = forwarder.wait().unwrap();
        assert_eq!(status.signal(), Some(libc::SIGTERM));
        assert_eq!(fs::read_to_string(&nat).unwrap(), format!("{others}\n"));
    }

    #[test]
    fn a_panic_lists_again_after_a_lock_clash_and_deletes_by_number_when_it_must() {
        if sys::euid() != ROOT {
            eprintln!("skipped: not root");
            return;
        }
        let s = Scratch::new("panic-retry");
        let root = &s.0;
        let sbin = root.join("usr/sbin");
        fs::create_dir_all(&sbin).unwrap();
        fs::set_permissions(&sbin, fs::Permissions::from_mode(0o755)).unwrap();
        let (nat, calls) = (root.join("nat"), root.join("calls"));
        let guards = "-p udp --dport 53 ! -o lo ! -d 192.0.2.1 -m dscp ! --dscp 7 -j DNAT --to-destination 127.0.0.2:53";
        let others = "-p udp --dport 53 -j DNAT --to-destination 192.0.2.99:53";
        fs::write(&nat, format!("{guards}\n{others}\n")).unwrap();
        // The first listing meets the xtables lock; a delete by spec is
        // refused, as by an iptables whose -S doesn't feed back into -D.
        executable(
            &sbin.join("iptables"),
            &format!(
                "#!/bin/sh\nnat={nat}\necho \"$*\" >>{calls}\ncase \"$*\" in\n\
                 \"-t nat -S OUTPUT\") if [ ! -e \"$nat.listed\" ]; then : >\"$nat.listed\"; \
                 echo 'Another app is currently holding the xtables lock.' >&2; exit 4; fi; \
                 echo '-P OUTPUT ACCEPT'; sed 's/^/-A OUTPUT /' \"$nat\" ;;\n\
                 \"-t nat -L OUTPUT -n --line-numbers\") echo 'Chain OUTPUT (policy ACCEPT)'; \
                 awk '{{ print NR, \"DNAT\", \"to:\" $NF }}' \"$nat\" ;;\n\
                 \"-t nat -D OUTPUT \"[0-9]*) n=${{*#-t nat -D OUTPUT }}; \
                 awk -v n=\"$n\" 'NR != n' \"$nat\" >\"$nat.new\"; mv \"$nat.new\" \"$nat\" ;;\n\
                 *) exit 1 ;;\nesac\n",
                nat = nat.display(),
                calls = calls.display()
            ),
        );
        fail_open_after_panic(&Paths::under(root), 0);
        assert_eq!(fs::read_to_string(&nat).unwrap(), format!("{others}\n"));
        let calls = fs::read_to_string(&calls).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        let by_spec = format!("-t nat -D OUTPUT {guards}");
        assert_eq!(
            lines,
            [
                "-t nat -S OUTPUT",
                "-t nat -S OUTPUT",
                by_spec.as_str(),
                "-t nat -L OUTPUT -n --line-numbers",
                "-t nat -D OUTPUT 1",
                "-t nat -S OUTPUT",
            ]
        );
    }

    #[test]
    fn the_supervisors_oom_score_only_goes_down_and_guards_only_up() {
        assert_eq!(oom_scores(0), (Some(-900), None));
        assert_eq!(oom_scores(-900), (None, Some(0)));
        assert_eq!(oom_scores(-1000), (None, Some(0)));
        assert_eq!(oom_scores(300), (Some(-900), None));

        let s = Scratch::new("oom");
        let paths = Paths::under(&s.0);
        fs::create_dir_all(s.0.join("proc/self")).unwrap();
        fs::create_dir_all(s.0.join("proc/4242")).unwrap();
        let guards = s.0.join("proc/4242/oom_score_adj");
        // As the door's boot path would give it: the supervisor's stays,
        // Guard's goes up to 0.
        fs::write(&paths.oom_score_adj, "-1000\n").unwrap();
        fs::write(&guards, "").unwrap();
        assert_eq!(
            order_oom_scores(&paths, 4242),
            ["OOM score adjustment: -1000 inherited; the supervisor's -1000, Guard's 0"]
        );
        assert_eq!(fs::read_to_string(&paths.oom_score_adj).unwrap(), "-1000\n");
        assert_eq!(fs::read_to_string(&guards).unwrap(), "0\n");
        // From 0: the supervisor's goes down, Guard's is left.
        fs::write(&paths.oom_score_adj, "0\n").unwrap();
        fs::write(&guards, "").unwrap();
        assert_eq!(
            order_oom_scores(&paths, 4242),
            ["OOM score adjustment: 0 inherited; the supervisor's -900, Guard's 0"]
        );
        assert_eq!(fs::read_to_string(&paths.oom_score_adj).unwrap(), "-900\n");
        assert_eq!(fs::read_to_string(&guards).unwrap(), "");
        // Unreadable: nothing written.
        fs::write(&paths.oom_score_adj, "lots\n").unwrap();
        let said = order_oom_scores(&paths, 4242);
        assert_eq!(said.len(), 1);
        assert!(said[0].contains("OOM scores left as they are"), "{said:?}");
        assert_eq!(fs::read_to_string(&paths.oom_score_adj).unwrap(), "lots\n");
        // Guard's file gone (it exited): said, and the supervisor's still
        // goes down only.
        fs::write(&paths.oom_score_adj, "-950\n").unwrap();
        fs::remove_file(&guards).unwrap();
        let said = order_oom_scores(&paths, 4242);
        assert!(
            said[0].starts_with("note: cannot raise Guard's OOM score"),
            "{said:?}"
        );
        assert_eq!(
            said[1],
            "OOM score adjustment: -950 inherited; the supervisor's -950, Guard's -950"
        );
    }
}
