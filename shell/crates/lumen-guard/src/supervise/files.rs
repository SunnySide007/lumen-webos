//! The files the supervisor reads and writes, each as the boot hook's shell
//! did until M7 (the hook's own helper is named beside each), with the paths
//! passed in so the tests can use a folder of their own:
//!
//! * the upstream, from connman's saved services or the owner's file
//!   (`upstream`);
//! * the log, rotated to `.1`, in a folder only root can write (`folder_ok`
//!   and `log_to`);
//! * the lock: one supervisor at a time, by an `flock` on a root-only file
//!   that also holds its pid;
//! * the pid file of a Guard already running (`running`);
//! * Guard's `resolv.conf` (`write_ours`), whether `/etc/resolv.conf` names
//!   Guard, and whether the mount is there (`mounted`).

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::sys;

/// The most read of any one file: connman's settings, resolv.conf, a pid.
const MAX_READ: u64 = 64 << 10;
/// /proc/mounts lists every jail's mounts too.
const MAX_MOUNTS: u64 = 1 << 20;

/// At most `max` bytes of `path`, as text.
pub fn read_capped(path: &Path, max: u64) -> io::Result<String> {
    let mut bytes = Vec::new();
    File::open(path)?.take(max).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `[[:space:]]`, as sed has it.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0B' | '\x0C' | '\r')
}

/// The run of digits and dots `text` starts with.
fn leading_address(text: &str) -> &str {
    let end = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    &text[..end]
}

/// The resolver connman forwards to: the newest `Nameservers=` line among its
/// saved services (`connman`/*/settings, a file counting only if one of its
/// lines starts `Nameservers=` and a digit; a tie in seconds keeps the first
/// by name), else the address on the first line of the owner's `upstream`
/// file. The text as found, maybe empty; [`valid_upstream`] judges it.
pub fn upstream(connman: &Path, owner_file: &Path) -> String {
    let mut services: Vec<PathBuf> = fs::read_dir(connman)
        .map(|dir| {
            dir.flatten()
                .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                .map(|e| e.path().join("settings"))
                .collect()
        })
        .unwrap_or_default();
    services.sort();
    let mut best: Option<(i64, String)> = None;
    for settings in services {
        let Ok(text) = read_capped(&settings, MAX_READ) else {
            continue;
        };
        let numbered = text.split('\n').any(|line| {
            line.strip_prefix("Nameservers=")
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        });
        let Ok(meta) = fs::metadata(&settings) else {
            continue;
        };
        if numbered && best.as_ref().is_none_or(|(mtime, _)| meta.mtime() > *mtime) {
            best = Some((meta.mtime(), text));
        }
    }
    if let Some((_, text)) = best {
        return text
            .split('\n')
            .find_map(|line| line.strip_prefix("Nameservers="))
            .map(|rest| leading_address(rest).to_owned())
            .unwrap_or_default();
    }
    read_capped(owner_file, MAX_READ)
        .ok()
        .and_then(|text| {
            let first = text.split('\n').next()?;
            Some(leading_address(first.trim_start_matches(is_space)).to_owned())
        })
        .unwrap_or_default()
}

/// The upstream as Guard may use it: digits and dots only, an IPv4 address,
/// and neither loopback nor 0.x (Guard would ask connman, which asks Guard).
pub fn valid_upstream(text: &str) -> Option<std::net::Ipv4Addr> {
    if text.is_empty()
        || text.contains(|c: char| !(c.is_ascii_digit() || c == '.'))
        || text.starts_with("127.")
        || text.starts_with("0.")
    {
        return None;
    }
    text.parse().ok()
}

/// `mode` as `ls -l` prints it, for a message.
fn mode_string(mode: u32) -> String {
    let mut text = String::from(if mode & 0o170_000 == 0o040_000 {
        'd'
    } else {
        '-'
    });
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        text.push(if bits & 4 != 0 { 'r' } else { '-' });
        text.push(if bits & 2 != 0 { 'w' } else { '-' });
        text.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    text
}

/// The hook's `folder_ok`: a real folder, not a link, owned by `root` and
/// writable by no one else. The error says which, in the hook's words.
pub fn folder_ok(dir: &Path, root: u32) -> Result<(), String> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => meta,
        _ => return Err(format!("{} is not a real folder", dir.display())),
    };
    if meta.mode() & 0o022 != 0 {
        return Err(format!(
            "{} is writable by others ({})",
            dir.display(),
            mode_string(meta.mode())
        ));
    }
    if meta.uid() != root {
        return Err(format!(
            "{} is owned by uid {}, not root",
            dir.display(),
            meta.uid()
        ));
    }
    Ok(())
}

/// The hook's `log_to`: `log`, opened for appending, in `log_dir` (made
/// root's alone, 0700) under `lumen`, once both folders pass `folder_ok`.
/// The last run's log moves to `log.1` first, which keeps one earlier run.
/// Root writes nothing into /tmp, which every app's jail shares. The error
/// says why there is no log; the supervisor then runs unlogged, as the hook
/// did.
pub fn open_log(lumen: &Path, log_dir: &Path, log: &Path, root: u32) -> Result<File, String> {
    // As `mkdir -p`: a failure shows in the check that follows.
    let _ = fs::create_dir_all(lumen);
    folder_ok(lumen, root)?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(log_dir)
        .map_err(|e| format!("cannot make {}: {e}", log_dir.display()))?;
    folder_ok(log_dir, root)?;
    // Whatever is there, a link included, moves aside; nothing is written
    // through it.
    if fs::symlink_metadata(log).is_ok() {
        let mut before = log.as_os_str().to_owned();
        before.push(".1");
        fs::rename(log, &before)
            .map_err(|e| format!("cannot move {} aside: {e}", log.display()))?;
    }
    OpenOptions::new()
        .append(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(sys::O_NOFOLLOW)
        .open(log)
        .map_err(|e| format!("cannot make {}: {e}", log.display()))
}

/// What taking the lock found.
#[derive(Debug)]
pub enum Lock {
    /// Ours now, until this process ends: the file stays open.
    Mine(File),
    /// Another supervisor holds it; the pid its file names, or `?`.
    Held(String),
}

/// One supervisor at a time: an `flock` on `path`, a plain file of `root`'s
/// that no one else may read or write, made 0600 if missing, never through a
/// link. The lock is the open file's, so it ends with its holder, however
/// that ends; the file itself stays.
pub fn take_lock(path: &Path, root: u32) -> Result<Lock, String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(sys::O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() || meta.uid() != root || meta.nlink() != 1 || meta.mode() & 0o077 != 0 {
        return Err(format!(
            "{} is not a plain file of root's alone ({}, uid {})",
            path.display(),
            mode_string(meta.mode()),
            meta.uid()
        ));
    }
    match file.try_lock() {
        Ok(()) => Ok(Lock::Mine(file)),
        Err(fs::TryLockError::WouldBlock) => {
            let mut text = String::new();
            let _ = (&file).take(32).read_to_string(&mut text);
            let pid = text.trim();
            Ok(Lock::Held(
                if !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) {
                    pid.to_owned()
                } else {
                    "?".to_owned()
                },
            ))
        }
        Err(fs::TryLockError::Error(e)) => Err(format!("cannot lock {}: {e}", path.display())),
    }
}

/// Puts `text` in the lock's file, in place of what was there.
pub fn rewrite(mut file: &File, text: &str) -> io::Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(text.as_bytes())
}

/// The hook's `running`: the pid in `pid_file`, if it names a running Guard
/// on `listen`. The file outlives a reboot, so its pid may belong to
/// anything by now; only a command line naming `lumen-guard --listen` on
/// that address counts.
pub fn guard_running(pid_file: &Path, listen: &str) -> Option<u32> {
    let text = read_capped(pid_file, 32).ok()?;
    let pid = text.trim_end_matches('\n');
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let pid: u32 = pid.parse().ok()?;
    let cmdline = read_capped(Path::new(&format!("/proc/{pid}/cmdline")), 4096).ok()?;
    cmdline
        .replace('\0', " ")
        .contains(&format!("lumen-guard --listen {listen}"))
        .then_some(pid)
}

/// The hook's `write_ours`: Guard's resolv.conf, rewritten in place (never
/// replaced by another file, since the mount shows this one's inode), never
/// through a link, and readable by every program, since it is the TV's
/// resolver once mounted.
pub fn write_ours(path: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .custom_flags(sys::O_NOFOLLOW)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    file.set_permissions(fs::Permissions::from_mode(0o644))
}

/// Whether `resolv` has a line that is exactly `line` (grep -qx).
pub fn names(resolv: &Path, line: &str) -> bool {
    read_capped(resolv, MAX_READ).is_ok_and(|text| text.split('\n').any(|l| l == line))
}

/// The hook's `mounted`: `ours` shows at `resolv`, or a mount over `resolv`
/// is listed in `mounts`.
pub fn mounted(resolv: &Path, ours: &Path, mounts: &Path) -> bool {
    let same = match (fs::metadata(resolv), fs::metadata(ours)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    };
    same || read_capped(mounts, MAX_MOUNTS)
        .is_ok_and(|text| text.contains(&format!(" {} ", resolv.display())))
}

/// The pid file: the forwarder's pid and a newline, as the hook wrote it.
pub fn write_pid(path: &Path, pid: u32) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .custom_flags(sys::O_NOFOLLOW)
        .open(path)?;
    file.write_all(format!("{pid}\n").as_bytes())
}

/// Removes the pid file only if it still names `pid`: a newer Guard's stays.
pub fn remove_pid(path: &Path, pid: u32) {
    if read_capped(path, 32).is_ok_and(|text| text.trim_end_matches('\n') == pid.to_string()) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A folder of this test's own, removed when it goes.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "lumen-guard-supervise-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&dir);
            DirBuilder::new().mode(0o755).create(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
            Self(dir)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn me() -> u32 {
        sys::euid()
    }

    /// A saved connman service with `text` as its settings, `age` seconds old.
    fn service(connman: &Path, name: &str, text: &str, age: u64) {
        let dir = connman.join(name);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings");
        fs::write(&path, text).unwrap();
        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    #[test]
    fn the_newest_saved_service_with_a_nameserver_wins() {
        let s = Scratch::new();
        let connman = s.path("connman");
        service(
            &connman,
            "wifi_old_managed_psk",
            "[wifi_old]\nNameservers=192.0.2.9;\n",
            3600,
        );
        service(
            &connman,
            "wifi_new_managed_psk",
            "[wifi_new]\nName=home\nNameservers=192.0.2.1;192.0.2.2;\n",
            60,
        );
        // Newer, but with no nameserver of its own: connman uses the lease's.
        service(
            &connman,
            "wifi_dhcp_managed_psk",
            "[wifi_dhcp]\nName=lease\n",
            0,
        );
        service(&connman, ".hidden", "Nameservers=192.0.2.66;\n", 0);
        assert_eq!(upstream(&connman, &s.path("upstream")), "192.0.2.1");
    }

    #[test]
    fn without_connmans_nameserver_the_owners_file_says() {
        let s = Scratch::new();
        let connman = s.path("connman");
        service(&connman, "wifi_dhcp_managed_psk", "Nameservers=;\n", 0);
        fs::write(
            s.path("upstream"),
            "  192.0.2.53  # the router\n192.0.2.54\n",
        )
        .unwrap();
        assert_eq!(upstream(&connman, &s.path("upstream")), "192.0.2.53");
        fs::write(s.path("upstream"), "the router\n").unwrap();
        assert_eq!(upstream(&connman, &s.path("upstream")), "");
        fs::remove_file(s.path("upstream")).unwrap();
        assert_eq!(upstream(&s.path("no-connman"), &s.path("upstream")), "");
    }

    #[test]
    fn an_upstream_must_be_an_address_and_not_loopback() {
        assert_eq!(
            valid_upstream("192.0.2.1"),
            Some(std::net::Ipv4Addr::new(192, 0, 2, 1))
        );
        for bad in [
            "",
            "127.0.0.1",
            "0.0.0.0",
            "192.0.2",
            "192.0.2.1:53",
            "a.b.c.d",
            "1.2.3.4.5",
        ] {
            assert_eq!(valid_upstream(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_log_moves_to_dot_one_and_starts_anew_in_a_folder_of_roots_alone() {
        let s = Scratch::new();
        let (lumen, logs) = (s.path("lumen"), s.path("lumen/log"));
        let log = logs.join("lumen-guard.log");
        let mut file = open_log(&lumen, &logs, &log, me()).unwrap();
        writeln!(file, "boot one").unwrap();
        assert_eq!(fs::metadata(&logs).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&log).unwrap().mode() & 0o777, 0o600);

        let mut file = open_log(&lumen, &logs, &log, me()).unwrap();
        writeln!(file, "boot two").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "boot two\n");
        assert_eq!(
            fs::read_to_string(logs.join("lumen-guard.log.1")).unwrap(),
            "boot one\n"
        );
    }

    #[test]
    fn an_unsafe_log_folder_means_no_log_and_writes_nothing() {
        let s = Scratch::new();
        let (lumen, logs) = (s.path("lumen"), s.path("lumen/log"));
        let log = logs.join("lumen-guard.log");
        fs::create_dir_all(&logs).unwrap();
        fs::set_permissions(&logs, fs::Permissions::from_mode(0o777)).unwrap();
        let err = open_log(&lumen, &logs, &log, me()).unwrap_err();
        assert!(
            err.ends_with("log is writable by others (drwxrwxrwx)"),
            "{err}"
        );
        assert!(!log.exists());

        // A link in the log folder's place, to somewhere else.
        fs::remove_dir(&logs).unwrap();
        fs::create_dir(s.path("elsewhere")).unwrap();
        symlink(s.path("elsewhere"), &logs).unwrap();
        let err = open_log(&lumen, &logs, &log, me()).unwrap_err();
        assert!(err.ends_with("log is not a real folder"), "{err}");
        assert_eq!(fs::read_dir(s.path("elsewhere")).unwrap().count(), 0);

        // /var/lib/lumen owned by someone else.
        let err = open_log(&lumen, &logs, &log, me() + 1).unwrap_err();
        assert!(
            err.ends_with(&format!("lumen is owned by uid {}, not root", me())),
            "{err}"
        );
    }

    #[test]
    fn a_link_where_the_log_was_moves_aside_and_nothing_is_written_through_it() {
        let s = Scratch::new();
        let (lumen, logs) = (s.path("lumen"), s.path("lumen/log"));
        let log = logs.join("lumen-guard.log");
        open_log(&lumen, &logs, &log, me()).unwrap();
        fs::remove_file(&log).unwrap();
        symlink(s.path("target"), &log).unwrap();
        open_log(&lumen, &logs, &log, me()).unwrap();
        assert!(!s.path("target").exists());
        assert!(
            fs::symlink_metadata(logs.join("lumen-guard.log.1"))
                .unwrap()
                .is_symlink()
        );
    }

    #[test]
    fn a_second_lock_is_refused_and_names_the_first_holder() {
        let s = Scratch::new();
        let path = s.path("supervisor.pid");
        let Lock::Mine(first) = take_lock(&path, me()).unwrap() else {
            panic!("the first lock was refused");
        };
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        rewrite(&first, "4242\n").unwrap();
        let Lock::Held(holder) = take_lock(&path, me()).unwrap() else {
            panic!("a second supervisor got the lock");
        };
        assert_eq!(holder, "4242");
        drop(first);
        assert!(matches!(take_lock(&path, me()).unwrap(), Lock::Mine(_)));
    }

    #[test]
    fn the_lock_is_never_a_link_or_a_file_others_can_open() {
        let s = Scratch::new();
        let path = s.path("supervisor.pid");
        symlink(s.path("elsewhere"), &path).unwrap();
        assert!(take_lock(&path, me()).is_err());
        assert!(!s.path("elsewhere").exists());
        fs::remove_file(&path).unwrap();
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(take_lock(&path, me()).unwrap_err().contains("root's alone"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(take_lock(&path, me() + 1).is_err());
    }

    #[test]
    fn a_pid_file_counts_only_when_it_names_a_running_guard() {
        let s = Scratch::new();
        let pid_file = s.path("lumen-guard.pid");
        assert_eq!(guard_running(&pid_file, "127.0.0.2:53"), None);
        // This test's own pid: running, but not Guard.
        fs::write(&pid_file, format!("{}\n", std::process::id())).unwrap();
        assert_eq!(guard_running(&pid_file, "127.0.0.2:53"), None);
        for junk in ["", "12 34\n", "-1\n", "99999999999999999999\n"] {
            fs::write(&pid_file, junk).unwrap();
            assert_eq!(guard_running(&pid_file, "127.0.0.2:53"), None, "{junk:?}");
        }
        // A command line that names Guard on the address, as the hook's own
        // check reads it. The `; :` keeps sh from becoming `sleep` by exec.
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                "sleep 5; :",
                "lumen-guard",
                "--listen",
                "127.0.0.2:53",
            ])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        fs::write(&pid_file, format!("{pid}\n")).unwrap();
        let found = guard_running(&pid_file, "127.0.0.2:53");
        let other = guard_running(&pid_file, "127.0.0.2:5353");
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(found, Some(pid));
        assert_eq!(other, None);
    }

    #[test]
    fn guards_resolv_conf_is_rewritten_in_place_and_readable_by_all() {
        let s = Scratch::new();
        let ours = s.path("resolv.conf");
        fs::write(&ours, "nameserver 127.0.0.1\n").unwrap();
        fs::set_permissions(&ours, fs::Permissions::from_mode(0o600)).unwrap();
        let before = fs::metadata(&ours).unwrap().ino();
        let text = "# Lumen Guard\nnameserver 127.0.0.2\nnameserver 127.0.0.1\n";
        write_ours(&ours, text).unwrap();
        assert_eq!(fs::read_to_string(&ours).unwrap(), text);
        let meta = fs::metadata(&ours).unwrap();
        assert_eq!(meta.ino(), before);
        assert_eq!(meta.mode() & 0o777, 0o644);
        assert!(names(&ours, "nameserver 127.0.0.2"));
        assert!(!names(&ours, "nameserver 127.0.0"));

        fs::remove_file(&ours).unwrap();
        symlink(s.path("elsewhere"), &ours).unwrap();
        assert!(write_ours(&ours, text).is_err());
        assert!(!s.path("elsewhere").exists());
    }

    #[test]
    fn the_mount_shows_as_one_file_at_both_paths_or_in_the_mount_list() {
        let s = Scratch::new();
        let (ours, resolv, mounts) = (s.path("ours"), s.path("resolv"), s.path("mounts"));
        fs::write(&ours, "x").unwrap();
        fs::write(&resolv, "y").unwrap();
        fs::write(&mounts, "/dev/root / squashfs ro 0 0\n").unwrap();
        assert!(!mounted(&resolv, &ours, &mounts));
        fs::write(
            &mounts,
            format!("/dev/fake {} ext4 ro 0 0\n", resolv.display()),
        )
        .unwrap();
        assert!(mounted(&resolv, &ours, &mounts));
        fs::write(&mounts, "").unwrap();
        fs::remove_file(&resolv).unwrap();
        fs::hard_link(&ours, &resolv).unwrap();
        assert!(mounted(&resolv, &ours, &mounts));
    }

    #[test]
    fn the_pid_file_names_the_forwarder_and_goes_only_while_it_does() {
        let s = Scratch::new();
        let path = s.path("lumen-guard.pid");
        write_pid(&path, 4242).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "4242\n");
        remove_pid(&path, 4343);
        assert!(path.exists());
        remove_pid(&path, 4242);
        assert!(!path.exists());
    }
}
