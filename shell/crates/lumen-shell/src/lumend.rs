//! The shell's side of `lumend`'s socket (decision 14; `lumend-proto`):
//! the icon copy and the Privacy panel's read, which root makes for the
//! shell. They were two scripts in Lumen's folder that the shell had
//! Homebrew Channel's `exec` run as root (docs/specs/icons.md).
//!
//! [`Lumend`] connects when first asked, checks through the kernel that
//! root is at the other end, says `hello` and keeps the connection; a lost
//! one is made again at the next ask. Its own thread does it all, so the
//! home loop never waits: an ask returns at once, and its answer comes
//! later from [`Link::answers`], an error included. Every ask is answered
//! once, within its deadline, the connect too: lumend absent, refusing,
//! silent or speaking anything but the protocol is an error, and the shell
//! goes on without the copy's icons or the Privacy panel. lumend may also
//! say unasked that a copy is new in Lumen's folder ([`Answer::NewCopy`]);
//! a kept connection that ends says so too ([`Answer::Lost`]).

use lumend_proto::{Icons, Status};

/// What the shell asks lumend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// Each part's state, Guard's counts and S1's state.
    Status,
    /// A copy of LG's icons in Lumen's folder.
    Icons,
}

/// An answer, or why there is none, short enough for the panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Status(Result<Status, String>),
    Icons(Result<Icons, String>),
    /// lumend's word, unasked, that a copy the shell did not ask for (the
    /// walk's after an install, the bus's, or one by hand) is in Lumen's
    /// folder.
    NewCopy(Icons),
    /// The kept connection ended: nothing more comes unasked until one is
    /// made again, at the next ask.
    Lost,
}

impl Answer {
    /// `ask` failed, for `why`.
    pub fn failed(ask: Ask, why: &str) -> Self {
        match ask {
            Ask::Status => Self::Status(Err(why.to_owned())),
            Ask::Icons => Self::Icons(Err(why.to_owned())),
        }
    }
}

/// A way to lumend.
pub trait Link: Send {
    /// Sends `ask`; its answer comes from `answers`.
    fn ask(&mut self, ask: Ask);
    /// The answers that came since the last look, in order.
    fn answers(&mut self) -> Vec<Answer>;
}

#[cfg(target_os = "linux")]
pub use socket::Lumend;

/// Off Linux there is no lumend: every ask fails. The simulator never asks.
#[cfg(not(target_os = "linux"))]
#[derive(Default)]
pub struct Lumend {
    failed: Vec<Answer>,
}

#[cfg(not(target_os = "linux"))]
impl Lumend {
    pub fn system() -> Self {
        Self::default()
    }
}

#[cfg(not(target_os = "linux"))]
impl Link for Lumend {
    fn ask(&mut self, ask: Ask) {
        self.failed
            .push(Answer::failed(ask, "no lumend off the TV"));
    }

    fn answers(&mut self) -> Vec<Answer> {
        std::mem::take(&mut self.failed)
    }
}

#[cfg(target_os = "linux")]
mod socket {
    use std::collections::VecDeque;
    use std::io::{BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
    use std::time::{Duration, Instant};

    use lumend_proto::{Icons, Reply, Request, SOCKET_IN_JAIL, VERSION, read_line, unix};

    use super::{Answer, Ask, Link};
    use crate::info;

    /// The longest a `status` may take: lumend runs `iptables` and four
    /// `initctl status` for it, each with a deadline of its own (5 s), one
    /// after another.
    const STATUS_WAIT: Duration = Duration::from_secs(30);
    /// The longest an `icons` may take: a first copy reads every icon, and
    /// one under way answers it too.
    const ICONS_WAIT: Duration = Duration::from_secs(60);
    /// The longest the connect may take; then the `hello`'s write and its
    /// answer, each, and each write after.
    const CONNECT_WAIT: Duration = Duration::from_secs(2);
    /// Asks waiting at once: the launcher makes one of each kind at most.
    const MAX_PENDING: usize = 4;

    /// How the thread reaches the socket: `unix::connect_checked`, but for
    /// tests.
    type Dial = fn(&Path, u32, Duration) -> std::io::Result<UnixStream>;

    /// What lumend's thread waits on: the launcher's asks, and the lines the
    /// connection's reader passes on, by the connection they came from.
    enum Msg {
        Ask(Ask),
        Line(u64, Result<String, String>),
        /// The launcher is gone.
        Stop,
    }

    /// lumend over its socket in the jail, on a thread of its own started
    /// at the first ask.
    pub struct Lumend {
        path: PathBuf,
        /// The uid that must hold the socket's other end: root.
        expect_uid: u32,
        dial: Dial,
        to_worker: Option<Sender<Msg>>,
        from_worker: Option<Receiver<Answer>>,
        /// Asks that failed before reaching the thread.
        failed: Vec<Answer>,
    }

    impl Lumend {
        /// The socket lumend makes in the shell's jail, with root at its end.
        pub fn system() -> Self {
            Self::at(Path::new(SOCKET_IN_JAIL), 0)
        }

        pub fn at(path: &Path, expect_uid: u32) -> Self {
            Self {
                path: path.to_owned(),
                expect_uid,
                dial: unix::connect_checked,
                to_worker: None,
                from_worker: None,
                failed: Vec::new(),
            }
        }

        fn start(&mut self) -> Result<&Sender<Msg>, String> {
            if self.to_worker.is_none() {
                let (to_worker, msgs) = mpsc::channel();
                let (answers, from_worker) = mpsc::channel();
                let mut worker = Worker::new(
                    &self.path,
                    self.expect_uid,
                    to_worker.clone(),
                    answers,
                    self.dial,
                );
                std::thread::Builder::new()
                    .name("lumend".to_owned())
                    .stack_size(128 << 10)
                    .spawn(move || worker.run(&msgs))
                    .map_err(|e| format!("no thread: {e}"))?;
                self.to_worker = Some(to_worker);
                self.from_worker = Some(from_worker);
            }
            self.to_worker
                .as_ref()
                .ok_or_else(|| "no thread".to_owned())
        }
    }

    impl Drop for Lumend {
        fn drop(&mut self) {
            // The thread holds a way to itself for its readers, so it would
            // not see the launcher go on its own.
            if let Some(tx) = &self.to_worker {
                let _ = tx.send(Msg::Stop);
            }
        }
    }

    impl Link for Lumend {
        fn ask(&mut self, ask: Ask) {
            let sent = self.start().and_then(|tx| {
                tx.send(Msg::Ask(ask))
                    .map_err(|_| "the thread stopped".to_owned())
            });
            if let Err(why) = sent {
                info!("lumend: {why}");
                self.to_worker = None;
                self.from_worker = None;
                self.failed.push(Answer::failed(ask, &why));
            }
        }

        fn answers(&mut self) -> Vec<Answer> {
            let mut out = std::mem::take(&mut self.failed);
            if let Some(rx) = &self.from_worker {
                loop {
                    match rx.try_recv() {
                        Ok(answer) => out.push(answer),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            self.to_worker = None;
                            self.from_worker = None;
                            break;
                        }
                    }
                }
            }
            out
        }
    }

    /// The connection, while there is one.
    struct Conn {
        id: u64,
        stream: UnixStream,
    }

    impl Drop for Conn {
        fn drop(&mut self) {
            // Ends its reader's wait.
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
        }
    }

    struct Worker {
        path: PathBuf,
        expect_uid: u32,
        dial: Dial,
        /// A connect that did not end within `CONNECT_WAIT` (lumend not
        /// accepting): while it hangs, asks fail at once and start no other.
        dialing: Option<Receiver<std::io::Result<UnixStream>>>,
        /// For the readers it starts.
        msgs: Sender<Msg>,
        answers: Sender<Answer>,
        conn: Option<Conn>,
        next_conn: u64,
        /// Asks sent and not yet answered, oldest first, with their
        /// deadlines. lumend answers each kind in order.
        pending: VecDeque<(Ask, Instant)>,
        /// Asks that passed their deadline: their answers, if they come,
        /// are dropped.
        late: Vec<Ask>,
    }

    impl Worker {
        fn new(
            path: &Path,
            expect_uid: u32,
            msgs: Sender<Msg>,
            answers: Sender<Answer>,
            dial: Dial,
        ) -> Self {
            Self {
                path: path.to_owned(),
                expect_uid,
                dial,
                dialing: None,
                msgs,
                answers,
                conn: None,
                next_conn: 0,
                pending: VecDeque::new(),
                late: Vec::new(),
            }
        }

        fn run(&mut self, msgs: &Receiver<Msg>) {
            loop {
                let next = self.pending.iter().map(|(_, at)| *at).min();
                let msg = match next {
                    Some(at) => msgs.recv_timeout(at.saturating_duration_since(Instant::now())),
                    None => msgs.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                match msg {
                    Ok(Msg::Ask(ask)) => self.ask(ask),
                    Ok(Msg::Line(id, line)) if self.conn.as_ref().is_some_and(|c| c.id == id) => {
                        match line {
                            Ok(line) => self.line(&line),
                            Err(why) => self.lost(&why),
                        }
                    }
                    // A connection already given up.
                    Ok(Msg::Line(..)) => {}
                    Err(RecvTimeoutError::Timeout) => self.overdue(),
                    Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        }

        fn answer(&self, answer: Answer) {
            let _ = self.answers.send(answer);
        }

        fn ask(&mut self, ask: Ask) {
            if self.pending.len() >= MAX_PENDING {
                self.answer(Answer::failed(ask, "too many asks"));
                return;
            }
            if self.conn.is_none() {
                match self.connect() {
                    Ok(conn) => self.conn = Some(conn),
                    Err(why) => {
                        self.answer(Answer::failed(ask, &why));
                        return;
                    }
                }
            }
            let request = match ask {
                Ask::Status => Request::Status,
                Ask::Icons => Request::Icons,
            };
            let written = self
                .conn
                .as_mut()
                .map(|c| c.stream.write_all(request.line().as_bytes()));
            match written {
                Some(Ok(())) => {
                    let wait = match ask {
                        Ask::Status => STATUS_WAIT,
                        Ask::Icons => ICONS_WAIT,
                    };
                    self.pending.push_back((ask, Instant::now() + wait));
                }
                _ => {
                    self.answer(Answer::failed(ask, "lumend's connection ended"));
                    self.lost("a write failed");
                }
            }
        }

        /// The socket's stream, within `CONNECT_WAIT`. A connect blocks while
        /// lumend's backlog is full, so it runs on a thread of its own; one
        /// that hangs is kept, and no other starts until it ends.
        fn dial(&mut self) -> Result<UnixStream, String> {
            const UNREACHABLE: &str = "lumend unreachable";
            if let Some(dialing) = &self.dialing {
                if matches!(dialing.try_recv(), Err(TryRecvError::Empty)) {
                    return Err(UNREACHABLE.to_owned());
                }
                // It ended at last; what it made, if anything, is dropped.
                self.dialing = None;
            }
            let (done, dialing) = mpsc::channel();
            let (dial, path, uid) = (self.dial, self.path.clone(), self.expect_uid);
            std::thread::Builder::new()
                .name("lumend-dial".to_owned())
                .stack_size(64 << 10)
                .spawn(move || {
                    let _ = done.send(dial(&path, uid, CONNECT_WAIT));
                })
                .map_err(|e| format!("no thread: {e}"))?;
            let dialed = match dialing.recv_timeout(CONNECT_WAIT) {
                Ok(dialed) => dialed,
                Err(RecvTimeoutError::Timeout) => {
                    info!("lumend: no connection within {CONNECT_WAIT:?}");
                    self.dialing = Some(dialing);
                    return Err(UNREACHABLE.to_owned());
                }
                Err(RecvTimeoutError::Disconnected) => return Err(UNREACHABLE.to_owned()),
            };
            dialed.map_err(|e| {
                info!("lumend: not connected: {e}");
                match e.kind() {
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
                        "no lumend".to_owned()
                    }
                    std::io::ErrorKind::PermissionDenied => "not lumend".to_owned(),
                    _ => UNREACHABLE.to_owned(),
                }
            })
        }

        /// A connection whose other end is root, greeted, with its reader
        /// started.
        fn connect(&mut self) -> Result<Conn, String> {
            let stream = self.dial()?;
            let reading = stream.try_clone().map_err(|e| e.to_string())?;
            let mut reader = BufReader::new(reading);
            let hello = (&stream)
                .write_all(Request::Hello { version: VERSION }.line().as_bytes())
                .map_err(|e| e.to_string())
                .and_then(|()| read_line(&mut reader).map_err(|e| e.to_string()))
                .and_then(|line| line.ok_or_else(|| "closed".to_owned()));
            match hello.as_deref().map(Reply::parse) {
                Ok(Ok(Reply::Hello { version })) if version == VERSION => {}
                other => {
                    info!("lumend: no hello: {other:?}");
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    return Err("lumend refused".to_owned());
                }
            }
            // The reader waits as long as lumend is silent; deadlines are
            // this thread's.
            stream.set_read_timeout(None).map_err(|e| e.to_string())?;
            self.next_conn += 1;
            let id = self.next_conn;
            let msgs = self.msgs.clone();
            std::thread::Builder::new()
                .name("lumend-read".to_owned())
                .stack_size(64 << 10)
                .spawn(move || {
                    loop {
                        let line = match read_line(&mut reader) {
                            Ok(Some(line)) => Ok(line),
                            Ok(None) => Err("lumend closed the connection".to_owned()),
                            Err(e) => Err(format!("lumend's connection: {e}")),
                        };
                        let end = line.is_err();
                        if msgs.send(Msg::Line(id, line)).is_err() || end {
                            return;
                        }
                    }
                })
                .map_err(|e| format!("no reader thread: {e}"))?;
            info!("lumend: connected");
            Ok(Conn { id, stream })
        }

        /// One line from lumend: the answer to the oldest ask of its kind.
        fn line(&mut self, line: &str) {
            let (kind, answer) = match Reply::parse(line) {
                Ok(Reply::Status(status)) => (Ask::Status, Answer::Status(Ok(status))),
                Ok(Reply::Icons(icons)) => (Ask::Icons, Answer::Icons(Ok(icons))),
                // Nothing the shell asks over this link waits on it.
                Ok(Reply::Relaunch { .. }) => return,
                Ok(Reply::Error(why)) => {
                    info!("lumend: refused: {why:?}");
                    self.lost("lumend refused");
                    return;
                }
                Ok(other) => {
                    info!("lumend: an answer nothing asked for: {other:?}");
                    self.lost("lumend's answers were out of turn");
                    return;
                }
                Err(e) => {
                    info!("lumend: {e}");
                    self.lost("lumend's answer made no sense");
                    return;
                }
            };
            if let Some(at) = self.pending.iter().position(|(ask, _)| *ask == kind) {
                self.pending.remove(at);
                self.answer(answer);
                return;
            }
            let late = self.late.iter().position(|ask| *ask == kind);
            if let Some(at) = late {
                self.late.remove(at);
            }
            match answer {
                // A copy new in Lumen's folder, told unasked, or the late
                // answer to an ask given up: the shell lists again.
                Answer::Icons(Ok(made @ (Icons::Changed { .. } | Icons::Recent))) => {
                    self.answer(Answer::NewCopy(made));
                }
                // Any other late answer, or a word on a copy unasked that
                // changed nothing, is dropped.
                Answer::Icons(_) => {}
                _ if late.is_some() => {}
                _ => {
                    info!("lumend: an answer nothing asked for: {line}");
                    self.lost("lumend's answers were out of turn");
                }
            }
        }

        /// Asks past their deadline fail; their answers are dropped if they
        /// come.
        fn overdue(&mut self) {
            let now = Instant::now();
            while let Some(at) = self.pending.iter().position(|(_, due)| *due <= now) {
                if let Some((ask, _)) = self.pending.remove(at) {
                    self.answer(Answer::failed(ask, "no answer"));
                    self.late.push(ask);
                }
            }
            // Many answers owed and none coming: start again.
            if self.late.len() > MAX_PENDING {
                self.lost("lumend stopped answering");
            }
        }

        /// The connection is gone, or given up: every ask waiting fails,
        /// and the launcher hears that nothing more comes unasked.
        fn lost(&mut self, why: &str) {
            let had = self.conn.take().is_some();
            if had {
                info!("lumend: {why}");
            }
            self.late.clear();
            while let Some((ask, _)) = self.pending.pop_front() {
                self.answer(Answer::failed(ask, why));
            }
            if had {
                self.answer(Answer::Lost);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use lumend_proto::{GuardMode, Icons, Privacy, Status};
        use std::io::BufRead;
        use std::os::unix::net::UnixListener;

        /// A stand-in lumend on a socket of its own, run by `serve` on each
        /// connection, one at a time.
        struct Fake {
            dir: PathBuf,
            path: PathBuf,
        }

        impl Fake {
            fn new(name: &str, serve: impl Fn(UnixStream) + Send + 'static) -> Self {
                let dir = std::env::temp_dir()
                    .join(format!("lumen-lumend-{}-{name}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                let path = dir.join("lumend.sock");
                let listener = UnixListener::bind(&path).unwrap();
                std::thread::spawn(move || {
                    for stream in listener.incoming() {
                        let Ok(stream) = stream else { return };
                        serve(stream);
                    }
                });
                Self { dir, path }
            }

            fn link(&self) -> Lumend {
                Lumend::at(&self.path, self.uid())
            }

            /// The tests' own uid, which holds the fake's end.
            fn uid(&self) -> u32 {
                std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&self.dir).unwrap())
            }
        }

        impl Drop for Fake {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }

        /// The line that makes the fake close the connection instead.
        const CLOSE: &str = "close";

        /// A lumend that greets and answers each request with `answer`'s
        /// lines (none: it stays silent; `CLOSE`: it hangs up), then waits
        /// for the next.
        fn lumend(
            answer: impl Fn(&str) -> Vec<String> + Send + Sync + 'static,
        ) -> impl Fn(UnixStream) {
            let answer = std::sync::Arc::new(answer);
            move |stream: UnixStream| {
                let answer = std::sync::Arc::clone(&answer);
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut out = stream;
                    let mut line = String::new();
                    while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                        let asked = line.trim_end().to_owned();
                        line.clear();
                        let lines = if asked.starts_with("hello") {
                            vec![Reply::Hello { version: VERSION }.line()]
                        } else {
                            answer(&asked)
                        };
                        for l in lines {
                            if l == CLOSE || out.write_all(l.as_bytes()).is_err() {
                                let _ = out.shutdown(std::net::Shutdown::Both);
                                return;
                            }
                        }
                    }
                });
            }
        }

        fn b9_status() -> Status {
            Status {
                privacy: Privacy {
                    guard: Some(lumend_proto::Guard {
                        mode: GuardMode::Block,
                        running: true,
                        lookups_today: 6789,
                        blocked_today: 512,
                        would_block_today: 0,
                    }),
                    port_closed: Some(true),
                    jobs_running: Some(0),
                },
                ..Status::default()
            }
        }

        /// The answers to come, waited for up to five seconds for `n`.
        fn wait(link: &mut Lumend, n: usize) -> Vec<Answer> {
            let started = Instant::now();
            let mut out = Vec::new();
            while out.len() < n {
                out.extend(link.answers());
                assert!(started.elapsed() < Duration::from_secs(5), "only {out:?}");
                std::thread::sleep(Duration::from_millis(2));
            }
            out
        }

        #[test]
        fn asks_and_pairs_the_answers_by_kind_on_one_connection() {
            let connections = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
            let counted = std::sync::Arc::clone(&connections);
            let serve = lumend(|asked| match asked {
                // The copy's answer comes after a status asked later.
                "icons" => vec![],
                "status" => vec![
                    Reply::Status(b9_status()).line(),
                    Reply::Icons(Icons::Changed {
                        copied: 30,
                        refused: 0,
                    })
                    .line(),
                ],
                _ => vec![],
            });
            let fake = Fake::new("pairs", move |s| {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                serve(s);
            });
            let mut link = fake.link();
            assert!(link.answers().is_empty(), "nothing asked");
            link.ask(Ask::Icons);
            link.ask(Ask::Status);
            let got = wait(&mut link, 2);
            assert_eq!(
                got,
                [
                    Answer::Status(Ok(b9_status())),
                    Answer::Icons(Ok(Icons::Changed {
                        copied: 30,
                        refused: 0
                    })),
                ]
            );
            assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 1);
        }

        #[test]
        fn no_lumend_is_an_answer_too() {
            let mut link = Lumend::at(Path::new("/nonexistent/lumend.sock"), 0);
            link.ask(Ask::Status);
            link.ask(Ask::Icons);
            assert_eq!(
                wait(&mut link, 2),
                [
                    Answer::Status(Err("no lumend".to_owned())),
                    Answer::Icons(Err("no lumend".to_owned())),
                ]
            );
        }

        #[test]
        fn a_socket_root_does_not_hold_is_refused_before_a_word_is_sent() {
            let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let kept = std::sync::Arc::clone(&heard);
            let fake = Fake::new("peer", move |s| {
                let mut line = String::new();
                let _ = BufReader::new(s).read_line(&mut line);
                kept.lock().unwrap().push(line);
            });
            // As if the shell expected another uid than the fake's.
            let mut link = Lumend::at(&fake.path, fake.uid().wrapping_add(1));
            link.ask(Ask::Status);
            assert_eq!(
                wait(&mut link, 1),
                [Answer::Status(Err("not lumend".to_owned()))]
            );
            std::thread::sleep(Duration::from_millis(50));
            assert!(
                heard.lock().unwrap().iter().all(String::is_empty),
                "{heard:?}"
            );
        }

        #[test]
        fn another_version_or_garbage_ends_it_and_every_ask_fails() {
            let fake = Fake::new("version", |mut s| {
                let _ = s.write_all(b"hello 1\n");
            });
            let mut link = fake.link();
            link.ask(Ask::Icons);
            assert_eq!(
                wait(&mut link, 1),
                [Answer::Icons(Err("lumend refused".to_owned()))]
            );
            for (name, reply) in [
                ("garbage", "status /etc/passwd\n"),
                ("long", &format!("status {}\n", "a".repeat(400))),
                ("unasked", "screen-off done\n"),
                ("refused", "error too-fast\n"),
            ] {
                let reply = reply.to_owned();
                let fake = Fake::new(
                    name,
                    lumend(move |asked| {
                        if asked == "status" {
                            vec![reply.clone()]
                        } else {
                            vec![]
                        }
                    }),
                );
                let mut link = fake.link();
                link.ask(Ask::Icons);
                link.ask(Ask::Status);
                let got = wait(&mut link, 3);
                assert!(
                    got[..2]
                        .iter()
                        .all(|a| matches!(a, Answer::Status(Err(_)) | Answer::Icons(Err(_)))),
                    "{name}: {got:?}"
                );
                assert_eq!(got[2..], [Answer::Lost], "{name}");
            }
        }

        #[test]
        fn a_lost_connection_fails_what_waits_and_the_next_ask_connects_again() {
            let connections = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
            let counted = std::sync::Arc::clone(&connections);
            // It hangs up at a copy, as a lumend that stopped would.
            let serve = lumend(|asked| match asked {
                "status" => vec![Reply::Status(Status::default()).line()],
                _ => vec![CLOSE.to_owned()],
            });
            let fake = Fake::new("again", move |s| {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                serve(s);
            });
            let mut link = fake.link();
            link.ask(Ask::Status);
            assert_eq!(wait(&mut link, 1), [Answer::Status(Ok(Status::default()))]);
            link.ask(Ask::Icons);
            assert_eq!(
                wait(&mut link, 2),
                [
                    Answer::Icons(Err("lumend closed the connection".to_owned())),
                    Answer::Lost
                ]
            );
            link.ask(Ask::Status);
            assert_eq!(wait(&mut link, 1), [Answer::Status(Ok(Status::default()))]);
            assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 2);
        }

        #[test]
        fn an_ask_past_its_deadline_fails_and_its_late_answer_is_dropped() {
            let (to_worker, msgs) = mpsc::channel();
            let (answers, from_worker) = mpsc::channel();
            let (ours, theirs) = UnixStream::pair().unwrap();
            let mut worker = Worker::new(
                Path::new(""),
                0,
                to_worker.clone(),
                answers,
                unix::connect_checked,
            );
            worker.conn = Some(Conn {
                id: 1,
                stream: ours,
            });
            worker.ask(Ask::Status);
            let mut sent = String::new();
            BufReader::new(&theirs).read_line(&mut sent).unwrap();
            assert_eq!(sent, "status\n");
            // Its deadline passes.
            worker.pending[0].1 = Instant::now();
            worker.overdue();
            assert_eq!(
                from_worker.try_recv(),
                Ok(Answer::Status(Err("no answer".to_owned())))
            );
            // The late answer is dropped, and the connection kept.
            worker.line(Reply::Status(Status::default()).line().trim_end());
            assert!(from_worker.try_recv().is_err());
            assert!(worker.conn.is_some());
            // A word on a copy nobody asked for: one that changed Lumen's
            // folder is news, one that didn't is dropped.
            worker.line("icons unchanged");
            worker.line("icons changed 30 0");
            assert_eq!(
                from_worker.try_recv(),
                Ok(Answer::NewCopy(Icons::Changed {
                    copied: 30,
                    refused: 0
                }))
            );
            assert!(from_worker.try_recv().is_err());
            assert!(worker.conn.is_some());
            // So is a copy's late answer that changed it.
            worker.ask(Ask::Icons);
            worker.pending[0].1 = Instant::now();
            worker.overdue();
            assert_eq!(
                from_worker.try_recv(),
                Ok(Answer::Icons(Err("no answer".to_owned())))
            );
            worker.line("icons changed 1 2");
            assert_eq!(
                from_worker.try_recv(),
                Ok(Answer::NewCopy(Icons::Changed {
                    copied: 1,
                    refused: 2
                }))
            );
            // And word of a copy another made (a `lumend icons` by hand).
            worker.line("icons recent");
            assert_eq!(from_worker.try_recv(), Ok(Answer::NewCopy(Icons::Recent)));
            // A status nobody owes ends it, and the launcher hears so.
            worker.line(Reply::Status(Status::default()).line().trim_end());
            assert!(worker.conn.is_none());
            assert_eq!(from_worker.try_recv(), Ok(Answer::Lost));
            // With no connection to lose, nothing more is said.
            worker.lost("again");
            assert!(from_worker.try_recv().is_err());
            drop(to_worker);
            drop(msgs);
        }

        /// A connect that never ends, as to a lumend whose backlog is full.
        fn hangs(_: &Path, _: u32, _: Duration) -> std::io::Result<UnixStream> {
            std::thread::sleep(Duration::from_secs(5));
            Err(std::io::Error::other("gave up"))
        }

        #[test]
        fn a_connect_that_hangs_fails_its_ask_in_time_and_starts_no_other() {
            let mut link = Lumend::at(Path::new("/nonexistent"), 0);
            link.dial = hangs;
            let started = Instant::now();
            link.ask(Ask::Status);
            assert_eq!(
                wait(&mut link, 1),
                [Answer::Status(Err("lumend unreachable".to_owned()))]
            );
            assert!(started.elapsed() < CONNECT_WAIT + Duration::from_secs(1));
            // The next fails at once while the first still hangs.
            let again = Instant::now();
            link.ask(Ask::Icons);
            assert_eq!(
                wait(&mut link, 1),
                [Answer::Icons(Err("lumend unreachable".to_owned()))]
            );
            assert!(again.elapsed() < Duration::from_millis(500));
        }

        #[test]
        fn more_asks_than_it_keeps_fail_at_once() {
            let fake = Fake::new("many", lumend(|_| vec![]));
            let mut link = fake.link();
            for _ in 0..=MAX_PENDING {
                link.ask(Ask::Status);
            }
            assert_eq!(
                wait(&mut link, 1),
                [Answer::Status(Err("too many asks".to_owned()))]
            );
        }
    }
}
