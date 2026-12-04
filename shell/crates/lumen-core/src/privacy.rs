//! What the Control Center's Privacy panel says (docs/specs/privacy.md, G5;
//! decision 12): Lumen Guard's mode and today's counts, and how privacy
//! stage S1 stands. It only reads: loosening anything comes from the
//! owner's phone or PC, never from the TV.
//!
//! lumend reads it all as root (Guard's status file, the `INPUT` chain and
//! the four jobs S1 stops), judges each part as `lumen-ctl`'s
//! `privacy.state` does, and answers the shell's `status` with it
//! (`lumen-shell`'s `lumend.rs`). This module turns it into the panel's
//! lines.

use std::fmt::Write as _;

/// How many jobs privacy stage S1 stops (privacy.md, S1).
pub const JOBS: usize = 4;

/// Guard's mode, as its status file says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// G1: it only logs.
    Log,
    /// G2: it blocks.
    Block,
    /// A word lumend doesn't know.
    Other,
}

/// Guard's status file, the parts the panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guard {
    pub mode: Mode,
    pub lookups_today: u64,
    /// Names refused today (G2), and those G1 would have refused.
    pub blocked_today: u64,
    pub would_block_today: u64,
    /// Whether the file was rewritten lately, by lumend's judgement.
    pub running: bool,
}

/// Everything the panel shows, as read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// `None` without a status file: Guard is not installed, or never ran.
    pub guard: Option<Guard>,
    /// Whether the rule rejecting tcp 11111 from the LAN is in; `None` if
    /// the chain could not be listed.
    pub port_closed: Option<bool>,
    /// How many of the `JOBS` run; `None` if `initctl` said nothing of any
    /// of them.
    pub jobs_running: Option<usize>,
}

/// Where the panel's reading stands.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Reading {
    /// Not asked for yet.
    #[default]
    Unread,
    /// Asked for; the answer is on its way.
    Reading,
    Read(State),
    /// The read failed, and why, short.
    Failed(String),
}

/// One line of the panel: a label on the left, its value on the right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub label: &'static str,
    pub value: String,
    /// Something the owner may want to look at: the value is drawn in the
    /// warning colour.
    pub warn: bool,
}

/// `1234567` as `1,234,567`.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The panel's lines for `reading`.
pub fn lines(reading: &Reading) -> Vec<Line> {
    let line = |label, value: &str, warn| Line {
        label,
        value: value.to_owned(),
        warn,
    };
    match reading {
        Reading::Unread | Reading::Reading => vec![
            line("Lumen Guard", "Reading…", false),
            line("Today", "", false),
            line("LG's reporting", "", false),
            line("Port 11111", "", false),
        ],
        Reading::Failed(why) => vec![line("Lumen Guard", &format!("Can't read: {why}"), true)],
        Reading::Read(state) => {
            let mut out = Vec::new();
            match &state.guard {
                None => {
                    out.push(line("Lumen Guard", "Not installed", true));
                    out.push(line("Today", "No lookups counted", false));
                }
                Some(g) => {
                    let (mode, warn) = match (g.running, g.mode) {
                        (false, _) => ("Not running", true),
                        (true, Mode::Block) => ("Blocking", false),
                        (true, Mode::Log) => ("Logging only", false),
                        (true, Mode::Other) => ("Unknown mode", true),
                    };
                    out.push(line("Lumen Guard", mode, warn));
                    let mut today = String::new();
                    let (n, verb) = if g.mode == Mode::Block {
                        (g.blocked_today, "blocked")
                    } else {
                        (g.would_block_today, "would be blocked")
                    };
                    let _ = write!(
                        today,
                        "{} of {} lookups {verb}",
                        thousands(n),
                        thousands(g.lookups_today)
                    );
                    out.push(line("Today", &today, false));
                }
            }
            let (jobs, warn) = match state.jobs_running {
                Some(0) => ("All stopped".to_owned(), false),
                Some(n) => (format!("{n} of {JOBS} jobs running"), true),
                None => ("Unknown".to_owned(), true),
            };
            out.push(line("LG's reporting", &jobs, warn));
            let (port, warn) = match state.port_closed {
                Some(true) => ("Closed", false),
                Some(false) => ("Open", true),
                None => ("Unknown", true),
            };
            out.push(line("Port 11111", port, warn));
            out
        }
    }
}

/// The B9 with G2 blocking and S1 in place, made-up counts: the simulator's
/// answer, and the tests'.
pub fn b9() -> State {
    State {
        guard: Some(Guard {
            mode: Mode::Block,
            lookups_today: 6789,
            blocked_today: 512,
            would_block_today: 0,
            running: true,
        }),
        port_closed: Some(true),
        jobs_running: Some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(state: State) -> Vec<(&'static str, String, bool)> {
        lines(&Reading::Read(state))
            .into_iter()
            .map(|l| (l.label, l.value, l.warn))
            .collect()
    }

    #[test]
    fn the_b9s_answer_reads_as_the_panel_says_it() {
        let state = State {
            jobs_running: Some(1),
            ..b9()
        };
        assert_eq!(
            shown(state),
            [
                ("Lumen Guard", "Blocking".to_owned(), false),
                ("Today", "512 of 6,789 lookups blocked".to_owned(), false),
                ("LG's reporting", "1 of 4 jobs running".to_owned(), true),
                ("Port 11111", "Closed".to_owned(), false),
            ]
        );
        assert_eq!(shown(b9())[2].1, "All stopped");
    }

    #[test]
    fn g1_logs_and_a_quiet_file_means_guard_stopped() {
        let g1 = Guard {
            mode: Mode::Log,
            lookups_today: 10,
            blocked_today: 0,
            would_block_today: 4,
            running: true,
        };
        let state = |guard: Guard| State {
            guard: Some(guard),
            ..b9()
        };
        let lines = shown(state(g1.clone()));
        assert_eq!(lines[0].1, "Logging only");
        assert_eq!(lines[1].1, "4 of 10 lookups would be blocked");
        let stopped = shown(state(Guard {
            running: false,
            ..g1.clone()
        }));
        assert_eq!((stopped[0].1.as_str(), stopped[0].2), ("Not running", true));
        let odd = shown(state(Guard {
            mode: Mode::Other,
            ..g1
        }));
        assert_eq!((odd[0].1.as_str(), odd[0].2), ("Unknown mode", true));
    }

    #[test]
    fn nothing_there_reads_as_not_installed_and_unknown() {
        let lines = shown(State {
            guard: None,
            port_closed: None,
            jobs_running: None,
        });
        assert_eq!(lines[0].1, "Not installed");
        assert_eq!(lines[1].1, "No lookups counted");
        assert_eq!(lines[2].1, "Unknown");
        assert_eq!(lines[3].1, "Unknown");
        let open = shown(State {
            port_closed: Some(false),
            ..b9()
        });
        assert_eq!((open[3].1.as_str(), open[3].2), ("Open", true));
    }

    #[test]
    fn counts_read_with_their_thousands() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(thousands(999_999_999), "999,999,999");
    }

    #[test]
    fn reading_and_failing_say_so() {
        assert_eq!(lines(&Reading::Reading)[0].value, "Reading…");
        let failed = lines(&Reading::Failed("no lumend".to_owned()));
        assert_eq!(failed.len(), 1);
        assert!(failed[0].warn && failed[0].value.contains("no lumend"));
    }
}
