//! `start` and `stop` against a fake TV: files in a map, processes in a
//! list, the INPUT chain as the lines `iptables -L INPUT -n` prints, and a
//! server that listens, fails or hangs. Addresses are made up.

use std::collections::BTreeMap;

use super::*;

const NET: &str = "192.168.86.0/24";
const WEB_CONF: &str = "# Written by tools/remote.sh web install; lumen-remote start reads it.
listen 192.168.86.20:8443
allow 192.168.86.0/24
name 192.168.86.20
name lumen-tv.lan
";
const SERVER_ARGS: [&str; 8] = [
    "--listen",
    "192.168.86.20:8443",
    "--allow",
    "192.168.86.0/24",
    "--name",
    "192.168.86.20",
    "--name",
    "lumen-tv.lan",
];
const TCP_HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
/// sshd on 22, listening, and a connection from a phone to 8443 that is
/// not a listener.
const TCP: &str = "   0: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1234 1 0 100 0 0 10 0
   1: 1456A8C0:20FB 0756A8C0:C350 06 00000000:00000000 00:00000000 00000000     0        0 0 3 0
";

fn ours_line(net: &str, port: u32) -> String {
    format!(
        "REJECT     tcp  --  !{net}      0.0.0.0/0            tcp dpt:{port} reject-with icmp-port-unreachable"
    )
}

/// A source as iptables 1.4 lists it: the address with the host bits
/// cleared, then `/BITS`, which it leaves out for a single address.
fn iptables_shows(net: &str) -> String {
    let (ip, bits) = net.split_once('/').unwrap();
    let ip: std::net::Ipv4Addr = ip.parse().unwrap();
    let bits: u32 = bits.parse().unwrap();
    let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
    let shown = std::net::Ipv4Addr::from(u32::from(ip) & mask);
    if bits == 32 {
        shown.to_string()
    } else {
        format!("{shown}/{bits}")
    }
}

const ACCEPT_8443: &str =
    "ACCEPT     tcp  --  192.168.86.5         0.0.0.0/0            tcp dpt:8443";

/// How the fake server behaves once spawned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Server {
    /// Says it listens after this many ticks.
    ListensAfter(u32),
    /// Says why not and ends at once.
    Fails,
    /// Says nothing and runs on.
    Hangs(Dies),
}

/// What a signal does to a fake process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dies {
    OnSigterm,
    OnSigkill,
    Never,
}

struct FakeProc {
    proc: Proc,
    dies: Dies,
}

struct Fake {
    kill_switch: bool,
    /// The remote folder, or one above it, is a link, not root's, or
    /// writable by others.
    unsafe_dir: bool,
    files: BTreeMap<String, String>,
    procs: Vec<FakeProc>,
    rules: Vec<String>,
    /// `iptables -I` fails.
    no_insert: bool,
    /// `iptables -L` fails.
    no_list: bool,
    /// `iptables -D N` says it worked and leaves the rule.
    sticky_rules: bool,
    server: Server,
    spawned: Option<u32>,
    spawned_args: Vec<String>,
    ticks_since_spawn: u32,
    next_pid: u32,
    /// What it did, in order: iptables runs, spawns, signals, and sleeps
    /// (one line for sleeps in a row).
    log: Vec<String>,
    said: Vec<String>,
    warned: Vec<String>,
}

impl Fake {
    /// What `tools/remote.sh web install` leaves, on a TV where uid 61101
    /// is free and nothing listens on 8443.
    fn installed() -> Self {
        let mut files = BTreeMap::new();
        for f in FILES {
            files.insert(format!("{DIR}/{f}"), String::new());
        }
        files.insert(CONF.to_owned(), WEB_CONF.to_owned());
        files.insert(
            PASSWD.to_owned(),
            "root:x:0:0:root:/home/root:/bin/sh\nnobody:x:65534:65534::/:/bin/false\n".to_owned(),
        );
        files.insert(GROUP.to_owned(), "root:x:0:\nnogroup:x:65534:\n".to_owned());
        files.insert(NET_TCP[0].to_owned(), format!("{TCP_HEADER}{TCP}"));
        files.insert(NET_TCP[1].to_owned(), TCP_HEADER.to_owned());
        let mut fake = Self {
            kill_switch: false,
            unsafe_dir: false,
            files,
            procs: Vec::new(),
            rules: Vec::new(),
            no_insert: false,
            no_list: false,
            sticky_rules: false,
            server: Server::ListensAfter(0),
            spawned: None,
            spawned_args: Vec::new(),
            ticks_since_spawn: 0,
            next_pid: 5000,
            log: Vec::new(),
            said: Vec::new(),
            warned: Vec::new(),
        };
        fake.add(1, &["/sbin/init"], 0, Dies::Never);
        fake.add(700, &["/usr/sbin/sshd", "-D"], 0, Dies::OnSigterm);
        fake
    }

    fn add(&mut self, pid: u32, cmdline: &[&str], uid: u32, dies: Dies) {
        self.procs.push(FakeProc {
            proc: Proc {
                pid,
                cmdline: cmdline.iter().map(|s| (*s).to_owned()).collect(),
                uid: Some(uid),
            },
            dies,
        });
    }

    /// A server as web-start.sh started it, running as 61101.
    fn add_server(&mut self, pid: u32, dies: Dies) {
        let mut cmdline = vec![BIN];
        cmdline.extend(SERVER_ARGS);
        self.add(pid, &cmdline, 61_101, dies);
    }

    fn pids(&self) -> Vec<u32> {
        self.procs.iter().map(|p| p.proc.pid).collect()
    }

    fn listing(&self, numbers: bool) -> String {
        let mut out = String::from("Chain INPUT (policy ACCEPT)\n");
        out.push_str(if numbers {
            "num  target     prot opt source               destination\n"
        } else {
            "target     prot opt source               destination\n"
        });
        for (i, rule) in self.rules.iter().enumerate() {
            if numbers {
                out.push_str(&format!("{:<4} {rule}\n", i + 1));
            } else {
                out.push_str(&format!("{rule}\n"));
            }
        }
        out
    }

    fn write_listening(&mut self) {
        self.files.insert(
            OUT.to_owned(),
            "lumen-remote: listening on 192.168.86.20:8443\n".to_owned(),
        );
    }
}

fn ok(stdout: String) -> Result<Output, String> {
    Ok(Output {
        success: true,
        stdout,
        stderr: String::new(),
    })
}

fn failed(stderr: &str) -> Result<Output, String> {
    Ok(Output {
        success: false,
        stdout: String::new(),
        stderr: stderr.to_owned(),
    })
}

impl Os for Fake {
    fn say(&mut self, line: &str) {
        self.said.push(line.to_owned());
    }

    fn warn(&mut self, line: &str) {
        self.warned.push(line.to_owned());
    }

    fn kill_switch(&mut self) -> bool {
        self.kill_switch
    }

    fn root_only(&mut self, folder: &str) -> bool {
        assert_eq!(folder, DIR);
        !self.unsafe_dir
    }

    fn is_file(&mut self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    fn read(&mut self, path: &str) -> Option<String> {
        self.files.get(path).cloned()
    }

    fn processes(&mut self) -> Vec<Proc> {
        self.procs.iter().map(|p| p.proc.clone()).collect()
    }

    fn iptables(&mut self, args: &[&str]) -> Result<Output, String> {
        self.log.push(format!("iptables {}", args.join(" ")));
        match args {
            ["-L", "INPUT", "-n"] | ["-L", "INPUT", "-n", "--line-numbers"] => {
                if self.no_list {
                    return failed("iptables: can't initialize iptables table `filter'\n");
                }
                ok(self.listing(args.len() == 4))
            }
            [
                "-I",
                "INPUT",
                "-p",
                "tcp",
                "--dport",
                port,
                "!",
                "-s",
                net,
                "-j",
                "REJECT",
            ] => {
                if self.no_insert {
                    return failed("iptables: No chain/target/match by that name.\n");
                }
                let line = ours_line(&iptables_shows(net), port.parse().unwrap());
                self.rules.insert(0, line);
                ok(String::new())
            }
            [
                "-D",
                "INPUT",
                "-p",
                "tcp",
                "--dport",
                _,
                "!",
                "-s",
                net,
                "-j",
                "REJECT",
            ] => match self.rules.iter().position(|r| is_ours(r, net)) {
                Some(at) => {
                    self.rules.remove(at);
                    ok(String::new())
                }
                None => failed("iptables: Bad rule (does a matching rule exist in that chain?).\n"),
            },
            ["-D", "INPUT", num] => {
                let n: usize = num.parse().unwrap();
                if n == 0 || n > self.rules.len() {
                    return failed("iptables: Index of deletion too big.\n");
                }
                if !self.sticky_rules {
                    self.rules.remove(n - 1);
                }
                ok(String::new())
            }
            _ => Err(format!("the fake knows no iptables {}", args.join(" "))),
        }
    }

    fn spawn(&mut self, program: &str, args: &[String]) -> Result<u32, String> {
        self.log.push(format!("spawn {program} {}", args.join(" ")));
        self.files.remove(OUT);
        self.files.insert(OUT.to_owned(), String::new());
        let pid = self.next_pid;
        self.next_pid += 1;
        self.spawned = Some(pid);
        self.spawned_args = args.to_vec();
        self.ticks_since_spawn = 0;
        let mut cmdline = vec![program.to_owned()];
        cmdline.extend(args.iter().cloned());
        let proc = Proc {
            pid,
            cmdline,
            uid: Some(61_101),
        };
        match self.server {
            Server::ListensAfter(ticks) => {
                self.procs.push(FakeProc {
                    proc,
                    dies: Dies::OnSigterm,
                });
                if ticks == 0 {
                    self.write_listening();
                }
            }
            Server::Fails => {
                self.files.insert(
                    OUT.to_owned(),
                    "lumen-remote: 192.168.86.20:8443: Address in use (os error 98)\n".to_owned(),
                );
            }
            Server::Hangs(dies) => self.procs.push(FakeProc { proc, dies }),
        }
        Ok(pid)
    }

    fn spawned_running(&mut self) -> bool {
        self.spawned.is_some_and(|pid| self.pids().contains(&pid))
    }

    fn signal(&mut self, pid: u32, hard: bool) -> Result<(), String> {
        self.log.push(format!(
            "{} {pid}",
            if hard { "SIGKILL" } else { "SIGTERM" }
        ));
        let at = self
            .procs
            .iter()
            .position(|p| p.proc.pid == pid)
            .ok_or("No such process")?;
        let dies = match self.procs[at].dies {
            Dies::OnSigterm => true,
            Dies::OnSigkill => hard,
            Dies::Never => false,
        };
        if dies {
            self.procs.remove(at);
        }
        Ok(())
    }

    fn sleep(&mut self, time: Duration) {
        let ms = time.as_millis() as u64;
        let before = self
            .log
            .last()
            .and_then(|l| l.strip_prefix("sleep "))
            .and_then(|l| l.strip_suffix(" ms"))
            .and_then(|n| n.parse::<u64>().ok());
        match before {
            Some(n) => *self.log.last_mut().unwrap() = format!("sleep {} ms", n + ms),
            None => self.log.push(format!("sleep {ms} ms")),
        }
        self.ticks_since_spawn += 1;
        if let Server::ListensAfter(ticks) = self.server
            && self.spawned_running()
            && self.ticks_since_spawn == ticks
        {
            self.write_listening();
        }
    }
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// A refusal: exit 1, the one line, and nothing done.
fn refused(os: &mut Fake, why: &str) {
    assert_eq!(start(os), 1);
    assert_eq!(os.warned, [format!("lumen-remote start: {why}")]);
    assert!(os.log.is_empty(), "{:?}", os.log);
    assert!(os.said.is_empty(), "{:?}", os.said);
}

#[test]
fn the_paths_are_in_the_remote_folder() {
    for path in [BIN, CONF, OUT] {
        assert!(path.starts_with(&format!("{DIR}/")), "{path}");
    }
    assert_eq!(BIN, format!("{DIR}/{}", FILES[0]));
    assert_eq!(USER, (61_101, 61_101));
}

#[test]
fn start_refuses_while_the_kill_switch_exists() {
    let mut os = Fake::installed();
    os.kill_switch = true;
    refused(
        &mut os,
        "/var/luna/preferences/lumen_disable exists; nothing done",
    );
}

#[test]
fn start_says_so_when_a_server_runs_already() {
    let mut os = Fake::installed();
    os.add_server(4242, Dies::OnSigterm);
    // Even with the files gone: the check comes first, as in web-start.sh.
    os.files.clear();
    assert_eq!(start(&mut os), 0);
    assert_eq!(
        os.said,
        ["lumen-remote start: lumen-remote is running already (pid 4242)"]
    );
    assert!(os.log.is_empty() && os.warned.is_empty());
}

#[test]
fn its_own_runs_and_other_programs_are_not_servers() {
    let line = |list: &[&str]| strings(list);
    let mut server = vec![BIN];
    server.extend(SERVER_ARGS);
    assert!(is_server_line(&line(&server)));
    assert!(is_server_line(&line(&[BIN, "--listen", "10.0.0.2:8443"])));
    assert!(is_server_line(&line(&[BIN])));
    assert!(!is_server_line(&line(&[BIN, "start"])));
    assert!(!is_server_line(&line(&[BIN, "stop"])));
    assert!(!is_server_line(&line(&["lumen-remote", "--listen", "x"])));
    assert!(!is_server_line(&line(&[
        "/var/lib/lumen/remote/lumen-ctl",
        "serve"
    ])));
    assert!(!is_server_line(&line(&["/bin/sh", BIN, "stop"])));
    assert!(!is_server_line(&[]));

    // As root before the drop, as 61101 after; never anyone else.
    let proc = |uid| Proc {
        pid: 4242,
        cmdline: line(&server),
        uid,
    };
    assert!(is_server(&proc(Some(0))));
    assert!(is_server(&proc(Some(61_101))));
    assert!(!is_server(&proc(Some(5000))));
    assert!(!is_server(&proc(None)));

    // A `lumen-remote stop` running doesn't make start think one serves.
    let mut os = Fake::installed();
    os.add(4300, &[BIN, "stop"], 0, Dies::OnSigterm);
    assert_eq!(start(&mut os), 0);
    assert!(os.log.iter().any(|l| l.starts_with("spawn ")));
}

#[test]
fn a_program_that_calls_itself_lumen_remote_is_left_alone() {
    let mut impostor = vec![BIN];
    impostor.extend(SERVER_ARGS);
    // An app's process, by its uid.
    let mut os = Fake::installed();
    os.add(3333, &impostor, 5017, Dies::OnSigterm);
    assert_eq!(start(&mut os), 0, "{:?}", os.warned);
    assert!(os.said[1].starts_with("lumen-remote start: lumen-remote runs (pid 5000)"));

    let mut os = Fake::installed();
    os.add(3333, &impostor, 5017, Dies::OnSigterm);
    assert_eq!(stop(&mut os), 0);
    assert!(!os.log.iter().any(|l| l.starts_with("SIG")));
    assert_eq!(
        os.said[0],
        "lumen-remote stop: lumen-remote was not running"
    );
    assert!(os.pids().contains(&3333));
}

#[test]
fn start_refuses_without_each_file_web_install_copies() {
    for f in FILES {
        let mut os = Fake::installed();
        os.files.remove(&format!("{DIR}/{f}"));
        refused(
            &mut os,
            &format!("no {DIR}/{f}: tools/remote.sh web install first"),
        );
    }
}

#[test]
fn start_reads_and_runs_nothing_from_a_folder_others_may_change() {
    let mut os = Fake::installed();
    os.unsafe_dir = true;
    // A web.conf it read would be refused for what it says instead.
    os.files.insert(CONF.to_owned(), String::new());
    refused(
        &mut os,
        "/var/lib/lumen/remote, or a folder above it, is a link, not root's, or others may write it; nothing done",
    );

    // Not installed is still said as such.
    let mut os = Fake::installed();
    os.unsafe_dir = true;
    os.files.remove(BIN);
    refused(
        &mut os,
        "no /var/lib/lumen/remote/lumen-remote: tools/remote.sh web install first",
    );
}

#[test]
fn web_conf_is_read_as_strictly_as_the_sed_patterns() {
    let conf = Conf::parse(WEB_CONF).unwrap();
    assert_eq!(conf.listen, "192.168.86.20:8443");
    assert_eq!(conf.allow, NET);
    assert_eq!(conf.names, ["192.168.86.20", "lumen-tv.lan"]);

    // The last listen and allow win, every name counts in order, and any
    // other line is passed over.
    let conf = Conf::parse(
        "listen 10.0.0.9:8443\nallow 10.0.0.0/8\nname b.lan\n# listen 1.1.1.1:8443\nport 1\nlisten 192.168.86.20:8443\nallow 192.168.86.0/24\nname a.lan",
    )
    .unwrap();
    assert_eq!(
        (conf.listen.as_str(), conf.allow.as_str()),
        ("192.168.86.20:8443", NET)
    );
    assert_eq!(conf.names, ["b.lan", "a.lan"]);

    // Lines a sed pattern doesn't match are not taken, so these lack one.
    let lacks = format!("{CONF} lacks listen, allow or name");
    for bad in [
        "",
        "listen 192.168.86.20:8443\nallow 192.168.86.0/24\n",
        "listen 192.168.86.20:8443\nname a.lan\n",
        "allow 192.168.86.0/24\nname a.lan\n",
        "listen 192.168.86.20:8443 \nallow 192.168.86.0/24\nname a.lan\n",
        "listen  192.168.86.20:8443\nallow 192.168.86.0/24\nname a.lan\n",
        " listen 192.168.86.20:8443\nallow 192.168.86.0/24\nname a.lan\n",
        "Listen 192.168.86.20:8443\nallow 192.168.86.0/24\nname a.lan\n",
        "listen 192.168.86.20:8443\r\nallow 192.168.86.0/24\r\nname a.lan\r\n",
        "listen 192.168.86.20:8443;reboot\nallow 192.168.86.0/24\nname a.lan\n",
        "listen 192.168.86.20:8443\nallow 192.168.86.0/24 -j ACCEPT\nname a.lan\n",
        "listen 192.168.86.20:8443\nallow 192.168.86.0/24\nname Lumen-TV\n",
        "listen 192.168.86.20:8443\nallow 192.168.86.0/24\nname lumen tv\n",
        "listen 192.168.86.20:8443\nallow 192.168.86.0/24\nname lumen_tv\n",
        "listen 192.168.86.20:8443\nallow 192.168.86.0/24\nname $(reboot)\n",
        "listen [::1]:8443\nallow 192.168.86.0/24\nname a.lan\n",
        "listen 192.168.86.20:84:43\nallow 192.168.86.0/24\nname a.lan\n",
        "listen 192.168.86.20:8443\nallow 192.168.86.0/2/4\nname a.lan\n",
    ] {
        assert_eq!(Conf::parse(bad), Err(lacks.clone()), "{bad:?}");
    }

    // The port, as web-start.sh compared it: as text.
    for (listen, port) in [
        ("192.168.86.20:8080", "8080"),
        ("192.168.86.20:08443", "08443"),
        ("192.168.86.20:", ""),
    ] {
        assert_eq!(
            Conf::parse(&format!("listen {listen}\nallow {NET}\nname a.lan\n")),
            Err(format!("{CONF} listens on {port}, not 8443"))
        );
    }

    // The right shape, but a value the server's flags refuse.
    for (text, why) in [
        (
            "listen 999.1.1.1:8443\nallow 192.168.86.0/24\nname a.lan\n",
            "listen line is not an IPv4 address and port: 999.1.1.1:8443",
        ),
        (
            "listen :8443\nallow 192.168.86.0/24\nname a.lan\n",
            "listen line is not an IPv4 address and port: :8443",
        ),
        (
            "listen 192.168.86.20:8443\nallow 192.168.86.0/33\nname a.lan\n",
            "allow line is not a network as NET/BITS: 192.168.86.0/33",
        ),
        (
            "listen 192.168.86.20:8443\nallow /24\nname a.lan\n",
            "allow line is not a network as NET/BITS: /24",
        ),
        (
            "listen 192.168.86.20:8443\nallow 192.168.86.0/24\nname \n",
            "name line is not an address or a DNS name: \"\"",
        ),
        (
            "listen 192.168.86.20:8443\nallow 192.168.86.0/24\nname a.lan\nname -lumen.lan\n",
            "name line is not an address or a DNS name: \"-lumen.lan\"",
        ),
        (
            "listen 192.168.86.20:8443\nallow 192.168.86.0/24\nname lumen..lan\n",
            "name line is not an address or a DNS name: \"lumen..lan\"",
        ),
    ] {
        assert_eq!(
            Conf::parse(text),
            Err(format!("{CONF}'s {why}")),
            "{text:?}"
        );
    }
}

#[test]
fn a_bad_web_conf_starts_nothing() {
    let mut os = Fake::installed();
    os.files.insert(
        CONF.to_owned(),
        "listen 192.168.86.20:8443\nallow 192.168.86.0/24\n".to_owned(),
    );
    refused(&mut os, &format!("{CONF} lacks listen, allow or name"));
    let mut os = Fake::installed();
    os.files.insert(
        CONF.to_owned(),
        "listen 192.168.86.20:9443\nallow 192.168.86.0/24\nname a.lan\n".to_owned(),
    );
    refused(&mut os, &format!("{CONF} listens on 9443, not 8443"));
}

#[test]
fn start_refuses_when_uid_or_gid_61101_is_taken() {
    let mut os = Fake::installed();
    os.files
        .get_mut(PASSWD)
        .unwrap()
        .push_str("app:x:61101:61101::/home/app:/bin/false\n");
    refused(
        &mut os,
        "uid 61101 is in /etc/passwd; lumen-remote needs a uid nothing on the TV uses",
    );

    let mut os = Fake::installed();
    os.files.get_mut(GROUP).unwrap().push_str("app:x:61101:\n");
    refused(
        &mut os,
        "gid 61101 is in /etc/group; lumen-remote needs a gid nothing on the TV uses",
    );

    let mut os = Fake::installed();
    os.add(812, &["/usr/bin/someone"], 61_101, Dies::OnSigterm);
    refused(&mut os, "a process runs as uid 61101 (812)");

    // Only the third field counts, as in web-start.sh's grep.
    let mut os = Fake::installed();
    os.files
        .get_mut(PASSWD)
        .unwrap()
        .push_str("app:x:1000:61101::/home/app:/bin/false\nodd:x:61101\n");
    os.files
        .get_mut(GROUP)
        .unwrap()
        .push_str("app:x:1000:61101\n");
    assert_eq!(start(&mut os), 0, "{:?}", os.warned);
}

#[test]
fn passwd_and_group_lines_by_their_third_field() {
    assert!(third_field_is("a:x:61101:1:\n", 61_101));
    assert!(third_field_is("root:x:0:0\na:x:61101:", 61_101));
    assert!(!third_field_is("a:x:61101", 61_101));
    assert!(!third_field_is("a:x:611010:1:", 61_101));
    assert!(!third_field_is("a:x:1:61101:", 61_101));
    assert!(!third_field_is("61101:x:1:1:", 61_101));
    assert!(!third_field_is("", 61_101));
}

#[test]
fn start_refuses_when_something_listens_on_8443() {
    let listener = "   2: 00000000:20FB 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 99 1 0 100 0 0 10 0\n";
    let mut os = Fake::installed();
    os.files.get_mut(NET_TCP[0]).unwrap().push_str(listener);
    refused(&mut os, "something listens on tcp 8443 already");

    let listener6 = "   0: 00000000000000000000000000000000:20FB 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 98 1 0 100 0 0 10 0\n";
    let mut os = Fake::installed();
    os.files.get_mut(NET_TCP[1]).unwrap().push_str(listener6);
    refused(&mut os, "something listens on tcp 8443 already");
}

#[test]
fn listeners_by_their_state_and_port() {
    let table = |row: &str| format!("{TCP_HEADER}{row}\n");
    assert!(listens(&table("0: 0100007F:20FB 00000000:0000 0A"), 8443));
    assert!(!listens(&table("0: 0100007F:20FB 0756A8C0:C350 01"), 8443));
    assert!(!listens(&table("0: 0100007F:4823 00000000:0000 0A"), 8443));
    assert!(!listens(&table("0: 0100007F:20FB"), 8443));
    assert!(!listens(&table("garbage"), 8443));
    // The header is never a row.
    assert!(!listens("0: 00000000:20FB 00000000:0000 0A\n", 8443));
    assert!(!listens(TCP, 8443));
}

#[test]
fn start_puts_the_rule_on_top_when_ours_is_absent() {
    let mut os = Fake::installed();
    // An ACCEPT on 8443, a REJECT for another network and one on another
    // port: none is ours.
    os.rules = vec![
        ACCEPT_8443.to_owned(),
        ours_line("10.0.0.0/8", 8443),
        ours_line(NET, 18443),
    ];
    assert_eq!(start(&mut os), 0, "{:?}", os.warned);
    assert_eq!(os.rules[0], ours_line(NET, 8443));
    assert_eq!(os.rules.len(), 4);
    assert_eq!(
        os.log[..2],
        [
            "iptables -L INPUT -n",
            "iptables -I INPUT -p tcp --dport 8443 ! -s 192.168.86.0/24 -j REJECT"
        ]
    );
    assert_eq!(
        os.said[0],
        "lumen-remote start: rejecting tcp 8443 from outside 192.168.86.0/24"
    );
}

#[test]
fn start_adds_no_rule_when_ours_is_there() {
    let mut os = Fake::installed();
    os.rules = vec![ACCEPT_8443.to_owned(), ours_line(NET, 8443)];
    assert_eq!(start(&mut os), 0, "{:?}", os.warned);
    assert_eq!(os.rules, [ACCEPT_8443.to_owned(), ours_line(NET, 8443)]);
    assert!(!os.log.iter().any(|l| l.starts_with("iptables -I")));
    assert_eq!(
        os.said[0],
        "lumen-remote start: the 8443 rule is already in place"
    );

    // For one address, which iptables lists without /32, and for a network
    // written with host bits, which it lists cleared.
    for (allow, shown) in [
        ("192.168.86.5/32", "192.168.86.5"),
        ("192.168.86.77/24", NET),
    ] {
        let mut os = Fake::installed();
        let conf = WEB_CONF.replace(&format!("allow {NET}"), &format!("allow {allow}"));
        os.files.insert(CONF.to_owned(), conf);
        os.rules = vec![ours_line(shown, 8443)];
        assert_eq!(start(&mut os), 0, "{:?}", os.warned);
        assert_eq!(os.rules, [ours_line(shown, 8443)], "{allow}");
        assert!(!os.log.iter().any(|l| l.starts_with("iptables -I")));
    }
}

#[test]
fn ours_is_a_reject_from_outside_the_network_on_the_port() {
    assert!(is_ours(&ours_line(NET, 8443), NET));
    assert!(is_ours(
        "REJECT     tcp  --  !192.168.86.0/24      0.0.0.0/0            tcp dpt:8443",
        NET
    ));
    assert!(!is_ours(&ours_line(NET, 84430), NET));
    assert!(!is_ours(&ours_line(NET, 18443), NET));
    assert!(!is_ours(&ours_line("192.168.86.0/25", 8443), NET));
    assert!(!is_ours(&ours_line(NET, 8443), "192.168.86.0/2"));
    // As iptables lists them: a single address without /32, and a network
    // with its host bits cleared.
    let host = "REJECT     tcp  --  !192.168.86.5         0.0.0.0/0            tcp dpt:8443 reject-with icmp-port-unreachable";
    assert!(is_ours(host, "192.168.86.5/32"));
    assert!(!is_ours(host, "192.168.86.50/32"));
    assert!(!is_ours(
        &ours_line("192.168.86.50", 8443),
        "192.168.86.5/32"
    ));
    assert!(is_ours(&ours_line(NET, 8443), "192.168.86.77/24"));
    assert!(!is_ours(&ours_line(NET, 8443), "192.168.87.77/24"));
    assert_eq!(listed("10.1.2.3/8"), "10.0.0.0/8");
    assert_eq!(listed("10.1.2.3/32"), "10.1.2.3");
    assert_eq!(listed(NET), NET);
    assert!(!is_ours(
        "ACCEPT     tcp  --  !192.168.86.0/24      0.0.0.0/0            tcp dpt:8443",
        NET
    ));
    assert!(!is_ours(
        "DROP       tcp  --  !192.168.86.0/24      0.0.0.0/0            tcp dpt:8443",
        NET
    ));

    assert!(is_reject(&ours_line("10.0.0.0/8", 8443)));
    assert!(is_reject("REJECT tcp dpt:8443"));
    assert!(!is_reject(&ours_line(NET, 8444)));
    assert!(!is_reject(ACCEPT_8443));
    assert!(!is_reject(&format!(" {}", ours_line(NET, 8443))));

    assert_eq!(
        reject_number(&format!("3    {}", ours_line(NET, 8443))),
        Some("3")
    );
    assert_eq!(
        reject_number(&format!("12 {}", ours_line(NET, 8443))),
        Some("12")
    );
    assert_eq!(reject_number(&ours_line(NET, 8443)), None);
    assert_eq!(reject_number(&format!("3{}", ours_line(NET, 8443))), None);
    assert_eq!(reject_number(&format!("3    {ACCEPT_8443}")), None);
    assert_eq!(
        reject_number(&format!("3    {}", ours_line(NET, 18443))),
        None
    );
    assert_eq!(
        reject_number("num  target     prot opt source               destination"),
        None
    );
}

#[test]
fn start_starts_nothing_when_the_rule_cannot_go_in() {
    let mut os = Fake::installed();
    os.no_insert = true;
    assert_eq!(start(&mut os), 1);
    assert_eq!(
        os.warned,
        [
            "lumen-remote start: iptables: iptables: No chain/target/match by that name.",
            "lumen-remote start: could not add the 8443 rule; lumen-remote not started"
        ]
    );
    assert!(!os.log.iter().any(|l| l.starts_with("spawn")));
    assert!(os.rules.is_empty());
}

#[test]
fn start_runs_the_server_with_the_same_command_line_as_web_start_sh() {
    let mut os = Fake::installed();
    os.server = Server::ListensAfter(30);
    assert_eq!(start(&mut os), 0, "{:?}", os.warned);
    assert_eq!(os.spawned_args, strings(&SERVER_ARGS));
    assert_eq!(
        os.log,
        [
            "iptables -L INPUT -n",
            "iptables -I INPUT -p tcp --dport 8443 ! -s 192.168.86.0/24 -j REJECT",
            "spawn /var/lib/lumen/remote/lumen-remote --listen 192.168.86.20:8443 --allow 192.168.86.0/24 --name 192.168.86.20 --name lumen-tv.lan",
            "sleep 3000 ms",
        ]
    );
    assert_eq!(
        os.said,
        [
            "lumen-remote start: rejecting tcp 8443 from outside 192.168.86.0/24",
            "lumen-remote start: lumen-remote runs (pid 5000), at https://192.168.86.20:8443",
            "lumen-remote start: stop it with tools/remote.sh web stop",
        ]
    );
    assert!(os.warned.is_empty());
    // status.sh, remove.sh and web-stop.sh find it by that line.
    let server = os.procs.iter().find(|p| p.proc.pid == 5000).unwrap();
    assert!(is_server_line(&server.proc.cmdline));
    assert_eq!(
        server.proc.cmdline.join(" "),
        "/var/lib/lumen/remote/lumen-remote --listen 192.168.86.20:8443 --allow 192.168.86.0/24 --name 192.168.86.20 --name lumen-tv.lan"
    );
}

#[test]
fn a_failed_start_takes_out_the_rule_it_added() {
    let mut os = Fake::installed();
    os.rules = vec![ACCEPT_8443.to_owned()];
    os.server = Server::Fails;
    assert_eq!(start(&mut os), 1);
    assert_eq!(
        os.warned,
        [
            "lumen-remote start: lumen-remote did not start:",
            "lumen-remote: 192.168.86.20:8443: Address in use (os error 98)",
        ]
    );
    assert_eq!(os.rules, [ACCEPT_8443]);
    // It ended by itself: nothing to signal.
    assert!(!os.log.iter().any(|l| l.starts_with("SIG")));
    assert_eq!(
        os.log.last().unwrap(),
        "iptables -D INPUT -p tcp --dport 8443 ! -s 192.168.86.0/24 -j REJECT"
    );
}

#[test]
fn a_failed_start_leaves_a_rule_it_did_not_add() {
    let mut os = Fake::installed();
    os.rules = vec![ours_line(NET, 8443)];
    os.server = Server::Fails;
    assert_eq!(start(&mut os), 1);
    assert_eq!(os.rules, [ours_line(NET, 8443)]);
    assert!(!os.log.iter().any(|l| l.starts_with("iptables -D")));
    assert!(!os.log.iter().any(|l| l.starts_with("iptables -I")));
}

#[test]
fn a_server_that_never_listens_is_stopped_after_ten_seconds() {
    let mut os = Fake::installed();
    os.server = Server::Hangs(Dies::OnSigterm);
    assert_eq!(start(&mut os), 1);
    assert_eq!(
        os.log[2..],
        [
            "spawn /var/lib/lumen/remote/lumen-remote --listen 192.168.86.20:8443 --allow 192.168.86.0/24 --name 192.168.86.20 --name lumen-tv.lan",
            "sleep 10000 ms",
            "SIGTERM 5000",
            "iptables -D INPUT -p tcp --dport 8443 ! -s 192.168.86.0/24 -j REJECT",
        ]
    );
    assert_eq!(
        os.warned,
        ["lumen-remote start: lumen-remote did not start:"]
    );
    assert!(os.rules.is_empty());
    assert_eq!(os.pids(), [1, 700]);

    // One that ignores SIGTERM gets SIGKILL 5 s later.
    let mut os = Fake::installed();
    os.server = Server::Hangs(Dies::OnSigkill);
    assert_eq!(start(&mut os), 1);
    assert_eq!(
        os.log[3..],
        [
            "sleep 10000 ms",
            "SIGTERM 5000",
            "sleep 5000 ms",
            "SIGKILL 5000",
            "iptables -D INPUT -p tcp --dport 8443 ! -s 192.168.86.0/24 -j REJECT",
        ]
    );
    assert_eq!(os.pids(), [1, 700]);

    // One that outlives SIGKILL is named, and keeps the rule in front of
    // it: start fails closed.
    let mut os = Fake::installed();
    os.server = Server::Hangs(Dies::Never);
    assert_eq!(start(&mut os), 1);
    assert_eq!(
        os.warned[1..],
        [
            "lumen-remote start: lumen-remote (pid 5000) still runs after SIGKILL",
            "lumen-remote start: the 8443 rule stays while it runs; tools/remote.sh web stop stops it and takes the rule out",
        ]
    );
    assert_eq!(os.rules, [ours_line(NET, 8443)]);
    assert!(!os.log.iter().any(|l| l.starts_with("iptables -D")));
}

#[test]
fn stop_signals_then_kills_then_takes_the_rules_out_by_number() {
    let mut os = Fake::installed();
    os.add_server(4242, Dies::OnSigterm);
    os.add_server(4243, Dies::OnSigkill);
    // Not servers: this stop itself, and lumen-ctl.
    os.add(4300, &[BIN, "stop"], 0, Dies::OnSigterm);
    os.add(
        4244,
        &["/var/lib/lumen/remote/lumen-ctl", "serve", "--link", "web"],
        0,
        Dies::OnSigterm,
    );
    let other = ours_line(NET, 11111);
    os.rules = vec![
        ACCEPT_8443.to_owned(),
        ours_line(NET, 8443),
        ours_line("10.0.0.0/8", 8443),
        other.clone(),
    ];
    assert_eq!(stop(&mut os), 0, "{:?}", os.warned);
    assert_eq!(
        os.log,
        [
            "SIGTERM 4242",
            "SIGTERM 4243",
            "sleep 5000 ms",
            "SIGKILL 4243",
            "iptables -L INPUT -n --line-numbers",
            "iptables -D INPUT 2",
            "iptables -L INPUT -n --line-numbers",
            "iptables -D INPUT 2",
            "iptables -L INPUT -n --line-numbers",
            "iptables -L INPUT -n",
        ]
    );
    assert_eq!(
        os.said,
        [
            "lumen-remote stop: lumen-remote stopped",
            "lumen-remote stop: no 8443 rule"
        ]
    );
    assert!(os.warned.is_empty());
    assert_eq!(os.rules, [ACCEPT_8443.to_owned(), other]);
    assert_eq!(os.pids(), [1, 700, 4300, 4244]);
}

#[test]
fn stop_waits_no_longer_than_it_has_to() {
    let mut os = Fake::installed();
    os.add_server(4242, Dies::OnSigterm);
    assert_eq!(stop(&mut os), 0);
    assert_eq!(
        os.log[..2],
        ["SIGTERM 4242", "iptables -L INPUT -n --line-numbers"]
    );
}

#[test]
fn stop_with_nothing_running_still_takes_the_rule_out() {
    let mut os = Fake::installed();
    os.rules = vec![ours_line("10.1.0.0/16", 8443)];
    assert_eq!(stop(&mut os), 0);
    assert_eq!(
        os.said,
        [
            "lumen-remote stop: lumen-remote was not running",
            "lumen-remote stop: no 8443 rule"
        ]
    );
    assert!(os.rules.is_empty());
    // Twice is the same, with nothing to take out.
    os.said.clear();
    assert_eq!(stop(&mut os), 0);
    assert_eq!(
        os.said,
        [
            "lumen-remote stop: lumen-remote was not running",
            "lumen-remote stop: no 8443 rule"
        ]
    );
}

#[test]
fn stop_tries_ten_times_then_says_the_rule_stayed() {
    let mut os = Fake::installed();
    os.rules = vec![ours_line(NET, 8443)];
    os.sticky_rules = true;
    assert_eq!(stop(&mut os), 1);
    assert_eq!(
        os.log
            .iter()
            .filter(|l| *l == "iptables -D INPUT 1")
            .count(),
        10
    );
    assert_eq!(
        os.warned,
        ["lumen-remote stop: FAILED to take out the 8443 rule"]
    );
}

#[test]
fn stop_says_so_when_it_cannot_look_at_the_rules() {
    let mut os = Fake::installed();
    os.no_list = true;
    assert_eq!(stop(&mut os), 1);
    assert_eq!(
        os.warned,
        [
            "lumen-remote stop: iptables: iptables: can't initialize iptables table `filter'",
            "lumen-remote stop: iptables: iptables: can't initialize iptables table `filter'",
            "lumen-remote stop: FAILED to check that no 8443 rule is left",
        ]
    );
}

#[test]
fn stop_names_a_server_that_outlives_sigkill_and_still_takes_the_rule_out() {
    let mut os = Fake::installed();
    os.add_server(4242, Dies::Never);
    os.rules = vec![ours_line(NET, 8443)];
    assert_eq!(stop(&mut os), 1);
    assert_eq!(
        os.log[..5],
        [
            "SIGTERM 4242",
            "sleep 5000 ms",
            "SIGKILL 4242",
            "sleep 1000 ms",
            "iptables -L INPUT -n --line-numbers"
        ]
    );
    assert_eq!(
        os.warned,
        ["lumen-remote stop: FAILED to stop lumen-remote (pid 4242): it outlived SIGKILL"]
    );
    assert!(os.rules.is_empty());
}

#[test]
fn proc_files_read_as_web_start_sh_read_them() {
    assert_eq!(
        split_cmdline(b"/var/lib/lumen/remote/lumen-remote\0--listen\x0010.0.0.2:8443\0"),
        [
            "/var/lib/lumen/remote/lumen-remote",
            "--listen",
            "10.0.0.2:8443"
        ]
    );
    assert_eq!(split_cmdline(b"no-nul-at-the-end"), ["no-nul-at-the-end"]);
    assert_eq!(split_cmdline(b"a\0\0b\0"), ["a", "", "b"]);
    assert!(split_cmdline(b"").is_empty());
    assert_eq!(
        real_uid("Name:\tlumen-remote\nUid:\t61101\t61101\t61101\t61101\nGid:\t61101\n"),
        Some(61_101)
    );
    assert_eq!(real_uid("Uid:\t0\t61101\t0\t0\n"), Some(0));
    assert_eq!(real_uid("Name:\tx\n"), None);
}
