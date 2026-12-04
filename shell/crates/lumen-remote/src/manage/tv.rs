//! The TV behind [`Os`]: its files, `/proc`, iptables, signals, and the
//! server as a child. Nothing here decides anything; the tests use a fake
//! instead (tests.rs).
//!
//! * iptables is found once, in `/sbin`, `/usr/sbin`, `/bin` or `/usr/bin`,
//!   and used only if it and every folder above it (through any link, to
//!   the file itself) are root's and writable by no one else. It runs with
//!   fixed arguments, without a shell, with stdin from /dev/null, an
//!   environment of only `PATH`, and a deadline of 5 s; its output is read
//!   on threads of its own and capped. lumend's `run.rs` is the pattern,
//!   copied rather than shared.
//! * The remote folder passes the same test, with no link at all, before
//!   `start` reads web.conf or runs the server from it.
//! * The server gets the same clean environment, stdin from /dev/null, and
//!   a session of its own (`setsid`), so it outlives the SSH session that
//!   ran `start`. Its stdout and stderr go to a new lumen-remote.out.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::{KILL, OUT, Os, Output, Proc, real_uid, split_cmdline};
use crate::sys;

/// How long one iptables run may take.
const RUN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: usize = 64 << 10;
/// The most read of any one file: web.conf, /etc/passwd, /proc's tables.
const MAX_READ: u64 = 1 << 20;
const MAX_CMDLINE: u64 = 64 << 10;
const CHILD_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const WAIT_TICK: Duration = Duration::from_millis(5);
const SEARCH: [&str; 4] = ["/sbin", "/usr/sbin", "/bin", "/usr/bin"];

/// The TV, for `start` and `stop`.
pub struct Tv {
    /// Where the server's output goes: [`OUT`], or a test's file.
    out: PathBuf,
    child: Option<Child>,
    /// The child has been waited for: its pid is no longer ours to signal.
    reaped: bool,
    iptables: Option<Result<PathBuf, String>>,
}

impl Default for Tv {
    fn default() -> Self {
        Self {
            out: PathBuf::from(OUT),
            child: None,
            reaped: false,
            iptables: None,
        }
    }
}

fn read_capped(path: &Path, max: u64) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    File::open(path)
        .ok()?
        .take(max)
        .read_to_end(&mut buf)
        .ok()?;
    Some(buf)
}

impl Os for Tv {
    fn say(&mut self, line: &str) {
        // Never a panic over a closed stdout: the line is only lost.
        let _ = writeln!(io::stdout().lock(), "{line}");
    }

    fn warn(&mut self, line: &str) {
        let _ = writeln!(io::stderr().lock(), "{line}");
    }

    fn kill_switch(&mut self) -> bool {
        // Even a link that leads nowhere counts.
        fs::symlink_metadata(KILL).is_ok()
    }

    fn root_only(&mut self, folder: &str) -> bool {
        let folder = Path::new(folder);
        chain_ok(folder) && fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir())
    }

    fn is_file(&mut self, path: &str) -> bool {
        fs::metadata(path).is_ok_and(|m| m.is_file())
    }

    fn read(&mut self, path: &str) -> Option<String> {
        let bytes = read_capped(Path::new(path), MAX_READ)?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn processes(&mut self) -> Vec<Proc> {
        let Ok(dir) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        dir.filter_map(|entry| {
            let name = entry.ok()?.file_name();
            let name = name.to_str()?;
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let pid: u32 = name.parse().ok()?;
            let at = Path::new("/proc").join(name);
            let cmdline = read_capped(&at.join("cmdline"), MAX_CMDLINE)
                .map(|raw| split_cmdline(&raw))
                .unwrap_or_default();
            let uid = read_capped(&at.join("status"), MAX_CMDLINE)
                .and_then(|raw| real_uid(&String::from_utf8_lossy(&raw)));
            Some(Proc { pid, cmdline, uid })
        })
        .collect()
    }

    fn iptables(&mut self, args: &[&str]) -> Result<Output, String> {
        let path = self
            .iptables
            .get_or_insert_with(|| find("iptables"))
            .clone()?;
        run(&path, args, RUN_TIMEOUT)
    }

    fn spawn(&mut self, program: &str, args: &[String]) -> Result<u32, String> {
        let out_name = self.out.display().to_string();
        match fs::remove_file(&self.out) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{out_name}: {e}")),
        }
        let out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&self.out)
            .map_err(|e| format!("{out_name}: {e}"))?;
        let err = out.try_clone().map_err(|e| format!("{out_name}: {e}"))?;
        let mut command = Command::new(program);
        command
            .args(args)
            .env_clear()
            .env("PATH", CHILD_PATH)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));
        sys::new_session(&mut command);
        let child = command.spawn().map_err(|e| format!("{program}: {e}"))?;
        let pid = child.id();
        self.child = Some(child);
        self.reaped = false;
        Ok(pid)
    }

    fn spawned_running(&mut self) -> bool {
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

    fn signal(&mut self, pid: u32, hard: bool) -> Result<(), String> {
        sys::kill(pid, hard).map_err(|e| e.to_string())
    }

    fn sleep(&mut self, time: Duration) {
        thread::sleep(time);
    }
}

/// Whether a file or folder only root can change: root's, and not
/// writable by its group or others.
fn roots_alone(meta: &fs::Metadata) -> bool {
    meta.uid() == 0 && meta.mode() & 0o022 == 0
}

/// `/`, every folder from it down to `path`'s parent, and `path` itself,
/// by `lstat`: all root's alone, none a link.
fn chain_ok(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let mut at = PathBuf::from("/");
    let mut parts = path.components();
    loop {
        match fs::symlink_metadata(&at) {
            Ok(m) if !m.file_type().is_symlink() && roots_alone(&m) => {}
            _ => return false,
        }
        match parts.next() {
            Some(std::path::Component::RootDir) => continue,
            Some(part) => at.push(part),
            None => return true,
        }
    }
}

/// Where `name` is, checked as the header says: the path to run, its own
/// name kept, since a multi-call binary reads it.
pub fn find(name: &str) -> Result<PathBuf, String> {
    for dir in SEARCH {
        let path = Path::new(dir).join(name);
        if fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let bad = || format!("{} is not a program only root can change", path.display());
        let real = fs::canonicalize(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let dir_real = fs::canonicalize(dir).map_err(|_| bad())?;
        let file_ok = fs::metadata(&real).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0);
        if file_ok && chain_ok(&real) && chain_ok(&dir_real) {
            return Ok(path);
        }
        return Err(bad());
    }
    Err(format!("no {name} in {}", SEARCH.join(", ")))
}

fn read_pipe(mut pipe: impl Read, max: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut buf = [0u8; 4096];
    let mut over = false;
    loop {
        match pipe.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = max.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
                over |= n > room;
            }
        }
    }
    (kept, over)
}

/// Runs `program` with `args` as the header says, and kills it at
/// `timeout`.
pub fn run(program: &Path, args: &[&str], timeout: Duration) -> Result<Output, String> {
    if !program.is_absolute() {
        return Err(format!("{} is not an absolute path", program.display()));
    }
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", CHILD_PATH)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        thread::Builder::new()
            .name("pipe".to_owned())
            .stack_size(64 << 10)
            .spawn(move || pipe.map_or((Vec::new(), false), |p| read_pipe(p, MAX_OUTPUT)))
    };
    let out = reader(child.stdout.take().map(|p| Box::new(p) as _));
    let err = reader(child.stderr.take().map(|p| Box::new(p) as _));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!(
                    "{} gave no answer in {} ms",
                    program.display(),
                    timeout.as_millis()
                ));
            }
            Ok(None) => thread::sleep(WAIT_TICK),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("{}: {e}", program.display()));
            }
        }
    };
    // A program killed at its deadline may have left a child that holds its
    // pipes open: its readers are left to end with the pipes, not waited on.
    let status = status?;
    let join = |handle: io::Result<thread::JoinHandle<(Vec<u8>, bool)>>| {
        handle.ok().and_then(|h| h.join().ok()).unwrap_or_default()
    };
    let (stdout, over) = join(out);
    let (stderr, _) = join(err);
    if over {
        return Err(format!("{} wrote too much", program.display()));
    }
    Ok(Output {
        success: status.success(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_a_program_with_a_clean_environment() {
        let out = run(
            Path::new("/bin/sh"),
            &["-c", "echo $PATH; echo $HOME; echo oops >&2; exit 3"],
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
            &["-c", "sleep 5"],
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(err.contains("no answer"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn refuses_a_relative_program_and_names_a_missing_one() {
        assert!(run(Path::new("sh"), &[], RUN_TIMEOUT).is_err());
        assert!(
            find("no-such-program-here")
                .unwrap_err()
                .starts_with("no no-such-program-here in /sbin")
        );
    }

    #[test]
    fn a_folder_anyone_may_write_is_no_place_for_a_program() {
        // The temp folder is everyone's (sticky, 1777).
        let dir = std::env::temp_dir();
        assert!(!chain_ok(&dir.join("iptables")));
        assert!(!chain_ok(Path::new("relative/iptables")));
    }

    #[test]
    fn folders_and_programs_only_root_can_change_pass() {
        assert!(chain_ok(Path::new("/")));
        assert!(chain_ok(Path::new("/usr/bin")));
        let sh = find("sh").unwrap();
        assert_eq!(sh.file_name(), Some("sh".as_ref()));
        assert!(
            SEARCH.iter().any(|d| sh.parent() == Some(Path::new(d))),
            "{}",
            sh.display()
        );
    }

    #[test]
    fn the_remote_folder_must_be_roots_alone_all_the_way_down() {
        let mut tv = Tv::default();
        assert!(tv.root_only("/"));
        assert!(tv.root_only("/usr/bin"));
        let tmp = std::env::temp_dir();
        assert!(!tv.root_only(&tmp.to_string_lossy()), "everyone's");
        assert!(!tv.root_only("/proc/self"), "a link");
        assert!(!tv.root_only("/etc/passwd"), "a file");
        assert!(!tv.root_only("/no/such/folder"));
        assert!(!tv.root_only("usr/bin"));
    }

    /// The fields of `/proc/PID/stat` after the command's name.
    fn stat(pid: u32) -> Vec<String> {
        let text = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let after = &text[text.rfind(')').unwrap() + 1..];
        after.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn starts_the_server_in_a_session_of_its_own_with_a_clean_environment() {
        let dir = std::env::temp_dir().join(format!("lumen-remote-manage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("lumen-remote.out");
        fs::write(&out, "the run before\n").unwrap();
        let mut tv = Tv {
            out: out.clone(),
            ..Tv::default()
        };
        let script =
            "echo \"lumen-remote: listening on $0 $PATH $HOME\"; echo err >&2; exec sleep 30";
        let pid = tv
            .spawn(
                "/bin/sh",
                &["-c".to_owned(), script.to_owned(), "x".to_owned()],
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !fs::read_to_string(&out).unwrap().contains("err") && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            fs::read_to_string(&out).unwrap(),
            format!("lumen-remote: listening on x {CHILD_PATH} \nerr\n")
        );
        assert_eq!(fs::metadata(&out).unwrap().mode() & 0o777, 0o600);
        assert!(tv.spawned_running());
        // Its session is its own: the session id is its pid.
        assert_eq!(stat(pid)[3], pid.to_string());
        tv.signal(pid, false).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while tv.spawned_running() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!tv.spawned_running());
        let _ = fs::remove_dir_all(&dir);
    }

    /// What `spawn` starts is found again as `stop` and web-stop.sh find a
    /// server: by `/proc/PID/cmdline`, its first argument the program.
    #[test]
    fn what_it_starts_is_found_by_its_command_line() {
        let dir = std::env::temp_dir().join(format!("lumen-remote-cmdline-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut tv = Tv {
            out: dir.join("lumen-remote.out"),
            ..Tv::default()
        };
        let pid = tv.spawn("/bin/sleep", &["30".to_owned()]).unwrap();
        let found = tv.processes().into_iter().find(|p| p.pid == pid);
        let script = format!("tr '\\0' ' ' </proc/{pid}/cmdline | grep -q '^/bin/sleep '");
        let shell = run(Path::new("/bin/sh"), &["-c", &script], RUN_TIMEOUT);
        tv.signal(pid, true).unwrap();
        let found = found.expect("the child in /proc");
        assert_eq!(found.cmdline, ["/bin/sleep", "30"]);
        assert_eq!(found.uid, Some(sys::euid()));
        assert!(shell.unwrap().success, "web-stop.sh's pattern misses it");
        let deadline = Instant::now() + Duration::from_secs(5);
        while tv.spawned_running() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_this_process_from_proc() {
        let me = std::process::id();
        let procs = Tv::default().processes();
        let mine = procs.iter().find(|p| p.pid == me).unwrap();
        assert!(!mine.cmdline.is_empty());
        assert_eq!(mine.uid, Some(sys::euid()));
    }
}
