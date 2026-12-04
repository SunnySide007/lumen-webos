//! The real thing behind [`Os`]: the TV's files, its mount table, its
//! iptables, and the forwarder as a child process. The tests use a fake
//! instead (tests.rs); this file is what only the TV runs, so it holds no
//! logic of its own beyond calling the right thing.
//!
//! iptables is found once, in `/usr/sbin`, `/sbin`, `/usr/bin` or `/bin`,
//! and run only if it and its folder are root's and writable by no one else.
//! It runs with fixed arguments, without a shell, with stdin from /dev/null,
//! an environment of only `PATH`, and a deadline of 5 s; its output is
//! capped. (lumend's `run.rs` is the pattern, copied rather than shared.)

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::files::{self, Lock};
use super::{
    BIN, CONNMAN, DIR, ETC_RESOLV, GUARD_LINE, LOCK, LOG, LOG_DIR, LUMEN, MOUNTS, OURS, OURS_TEXT,
    Os, Output, PID_FILE, RESOLV, Taken, UPSTREAM_FILE,
};
use crate::guard::unix_now;
use crate::sys;

/// How long one iptables run may take.
const RUN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: u64 = 64 << 10;
const CHILD_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const SEARCH: [&str; 4] = ["/usr/sbin", "/sbin", "/usr/bin", "/bin"];
const WAIT_TICK: Duration = Duration::from_millis(10);
/// How often a sleep looks for SIGTERM.
const STOP_TICK: Duration = Duration::from_millis(100);
/// How long a forwarder that was sent SIGKILL is waited for.
const REAP_WAIT: Duration = Duration::from_secs(5);
const ROOT: u32 = 0;

/// The supervisor on the TV.
#[derive(Default)]
pub struct Tv {
    lock: Option<File>,
    child: Option<Child>,
    /// The child has been waited for: its pid is no longer ours to signal.
    reaped: bool,
    iptables: Option<Result<PathBuf, String>>,
}

impl Os for Tv {
    fn say(&mut self, line: &str) {
        // Never a panic over a closed stderr: the line is only lost.
        let _ = writeln!(
            io::stderr().lock(),
            "[{}] lumen-guard supervise: {line}",
            unix_now()
        );
    }

    fn kill_switch(&mut self) -> bool {
        Path::new(super::KILL).exists()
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
        files::folder_ok(Path::new(DIR), ROOT)?;
        match files::take_lock(Path::new(LOCK), ROOT)? {
            Lock::Mine(file) => {
                files::rewrite(&file, &format!("{}\n", std::process::id()))
                    .map_err(|e| format!("cannot write {LOCK}: {e}"))?;
                self.lock = Some(file);
                Ok(Taken::Mine)
            }
            Lock::Held(pid) => Ok(Taken::Held(pid)),
        }
    }

    fn open_log(&mut self) {
        let null = OpenOptions::new().read(true).write(true).open("/dev/null");
        let log = files::open_log(Path::new(LUMEN), Path::new(LOG_DIR), Path::new(LOG), ROOT);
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
        files::guard_running(Path::new(PID_FILE), super::LISTEN)
    }

    fn binary_ok(&mut self) -> bool {
        fs::metadata(BIN).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
    }

    fn upstream(&mut self) -> String {
        files::upstream(Path::new(CONNMAN), Path::new(UPSTREAM_FILE))
    }

    fn spawn(&mut self, args: &[String]) -> Result<u32, String> {
        // stdout and stderr are this process's, so the log's.
        let child = Command::new(BIN)
            .args(args)
            .stdin(Stdio::null())
            .spawn()
            .map_err(|e| format!("{BIN}: {e}"))?;
        let pid = child.id();
        self.child = Some(child);
        self.reaped = false;
        Ok(pid)
    }

    fn alive(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        if self.reaped {
            return false;
        }
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) | Err(_) => {
                self.reaped = true;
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
        files::write_pid(Path::new(PID_FILE), pid).map_err(|e| format!("{PID_FILE}: {e}"))
    }

    fn remove_pid(&mut self, pid: u32) {
        files::remove_pid(Path::new(PID_FILE), pid);
    }

    fn probe(&mut self, name: &str) -> bool {
        let listen = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), 53);
        matches!(crate::ask(listen, name), Ok(true))
    }

    fn write_ours(&mut self) -> Result<(), String> {
        files::write_ours(Path::new(OURS), OURS_TEXT).map_err(|e| format!("{OURS}: {e}"))
    }

    fn mounted(&mut self) -> bool {
        files::mounted(Path::new(RESOLV), Path::new(OURS), Path::new(MOUNTS))
    }

    fn umount(&mut self) -> Result<(), String> {
        sys::unmount(Path::new(RESOLV)).map_err(|e| format!("umount {RESOLV}: {e}"))
    }

    fn bind_mount(&mut self) -> Result<(), String> {
        sys::bind_mount(Path::new(OURS), Path::new(RESOLV))
            .map_err(|e| format!("mount --bind {OURS} {RESOLV}: {e}"))
    }

    fn remount_read_only(&mut self) -> Result<(), String> {
        sys::remount_bind_read_only(Path::new(OURS), Path::new(RESOLV))
            .map_err(|e| format!("mount -o remount,bind,ro {OURS} {RESOLV}: {e}"))
    }

    fn names_guard(&mut self) -> bool {
        files::names(Path::new(ETC_RESOLV), GUARD_LINE)
    }

    fn iptables(&mut self, args: &[&str]) -> Result<Output, String> {
        let program = self
            .iptables
            .get_or_insert_with(|| find_program(&SEARCH, "iptables", ROOT))
            .clone()?;
        run(&program, args, RUN_TIMEOUT)
    }

    fn release(&mut self) {
        if let Some(file) = &self.lock {
            let _ = files::rewrite(file, "");
        }
    }
}

/// Root's, and writable by no one else.
fn roots_alone(meta: &fs::Metadata, root: u32) -> bool {
    meta.uid() == root && meta.mode() & 0o022 == 0
}

/// Where `name` is, in the first of `dirs` that has it: the path to run (its
/// own name kept, since multi-call binaries read it), if the file it leads to
/// is an executable `root` alone can change, in a folder `root` alone can
/// change, and the folder named is `root`'s alone too.
pub fn find_program(dirs: &[&str], name: &str, root: u32) -> Result<PathBuf, String> {
    for dir in dirs {
        let path = Path::new(dir).join(name);
        if fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let real = fs::canonicalize(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let file_ok = fs::metadata(&real)
            .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0 && roots_alone(&m, root));
        let folder_ok = |p: &Path| fs::metadata(p).is_ok_and(|m| roots_alone(&m, root));
        if file_ok && real.parent().is_some_and(folder_ok) && folder_ok(Path::new(dir)) {
            return Ok(path);
        }
        return Err(format!(
            "{} is not a program only root can change",
            path.display()
        ));
    }
    Err(format!("no {name} in {}", dirs.join(", ")))
}

/// Runs `program` with `args` as the header says, and kills it at `timeout`.
/// Its output is read once it has ended: iptables's is a few lines, and one
/// that filled the pipe would only meet the deadline.
pub fn run(program: &Path, args: &[&str], timeout: Duration) -> Result<Output, String> {
    let name = program.display();
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", CHILD_PATH)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{name}: {e}"))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(WAIT_TICK),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{name} gave no answer in {} s", timeout.as_secs()));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{name}: {e}"));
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

    #[test]
    fn runs_a_program_with_only_path_and_reads_its_output() {
        let out = run(
            Path::new("/bin/sh"),
            &[
                "-c",
                "echo \"$PATH\"; echo \"$HOME\"; echo oops >&2; exit 3",
            ],
            RUN_TIMEOUT,
        )
        .unwrap();
        assert!(!out.success);
        assert_eq!(out.stdout, format!("{CHILD_PATH}\n\n"));
        assert_eq!(out.stderr, "oops\n");
    }

    #[test]
    fn kills_a_program_at_its_deadline() {
        let started = Instant::now();
        let err = run(
            Path::new("/bin/sh"),
            &["-c", "sleep 5; :"],
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(err.contains("no answer"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn finds_only_a_program_root_alone_can_change() {
        let dir = std::env::temp_dir().join(format!("lumen-guard-find-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let prog = dir.join("iptables");
        fs::write(&prog, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&prog, fs::Permissions::from_mode(0o755)).unwrap();
        let me = sys::euid();
        let dirs = [dir.to_str().unwrap()];
        assert_eq!(find_program(&dirs, "iptables", me), Ok(prog.clone()));
        // Someone else's root.
        assert!(
            find_program(&dirs, "iptables", me + 1)
                .unwrap_err()
                .contains("only root")
        );
        fs::set_permissions(&prog, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(
            find_program(&dirs, "iptables", me)
                .unwrap_err()
                .contains("only root")
        );
        fs::set_permissions(&prog, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            find_program(&dirs, "iptables", me)
                .unwrap_err()
                .contains("only root")
        );
        assert!(
            find_program(&dirs, "nothing-here", me)
                .unwrap_err()
                .starts_with("no ")
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
