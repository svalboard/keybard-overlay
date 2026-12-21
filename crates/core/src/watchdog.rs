//! Explain a hang: when a watched thread stops answering, write every thread's stack to the log.
//! Port of `keybard_host/watchdog.py`.
//!
//! The app's window (main) thread runs the windows, the tray and the web views; its host thread
//! runs the boards' state, the timers and the menus. If something on either blocks (a device or
//! system call that never returns), the overlay stops updating while the web server, on threads
//! of its own, still answers, and nothing says why. Each watched thread beats every
//! [`BEAT`] seconds; a thread of its own checks the beats. When a beat is more than [`STALL`]
//! seconds old, every thread's stack goes to overlay.log, again every [`REPEAT`] seconds while it
//! stays blocked (at most [`MAX_DUMPS`] times), and one line when it answers again.
//!
//! A computer asleep stops every thread: a check that comes far later than it should is a sleep,
//! not a hang, and is never reported as one.

use std::sync::Mutex;

pub const BEAT: f64 = 0.5;
pub const STALL: f64 = 5.0;
pub const REPEAT: f64 = 60.0;
pub const MAX_DUMPS: u32 = 3;
pub const CHECK: f64 = 1.0;
/// A check this much later than [`CHECK`] means the whole process was stopped: the computer slept.
pub const ASLEEP: f64 = 3.0;

/// What a check found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Report {
    /// Blocked this many seconds: write the stacks.
    Blocked(f64),
    /// A blocked thread whose stacks were written answers again, after this many seconds.
    Answered(f64),
}

struct Inner {
    beat_at: f64,
    checked_at: f64,
    blocked_since: Option<f64>,
    dumps: u32,
    dumped_at: Option<f64>,
}

/// Pure timing for one watched thread: `beat` from it, `check` from the watching one. The clock
/// is passed in (tests drive it).
pub struct Watchdog {
    pub stall: f64,
    pub repeat: f64,
    pub max_dumps: u32,
    pub asleep: f64,
    inner: Mutex<Inner>,
}

impl Watchdog {
    pub fn new(now: f64) -> Watchdog {
        Watchdog {
            stall: STALL,
            repeat: REPEAT,
            max_dumps: MAX_DUMPS,
            asleep: ASLEEP,
            inner: Mutex::new(Inner {
                beat_at: now,
                checked_at: now,
                blocked_since: None,
                dumps: 0,
                dumped_at: None,
            }),
        }
    }

    pub fn beat(&self, now: f64) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).beat_at = now;
    }

    pub fn check(&self, now: f64) -> Option<Report> {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let slept = now - s.checked_at > self.asleep;
        s.checked_at = now;
        if slept {
            // Asleep: no thread ran. Count again from now.
            s.beat_at = now;
            return recovered(&mut s, now);
        }
        let late = now - s.beat_at;
        if late <= self.stall {
            return recovered(&mut s, now);
        }
        if s.blocked_since.is_none() {
            s.blocked_since = Some(s.beat_at);
        }
        if s.dumps >= self.max_dumps {
            return None;
        }
        if s.dumped_at.is_some_and(|at| now - at < self.repeat) {
            return None;
        }
        s.dumps += 1;
        s.dumped_at = Some(now);
        Some(Report::Blocked(late))
    }
}

fn recovered(s: &mut Inner, now: f64) -> Option<Report> {
    let since = s.blocked_since.take()?;
    let dumped = s.dumps;
    s.dumps = 0;
    s.dumped_at = None;
    (dumped > 0).then_some(Report::Answered(now - since))
}

/// The line written for a report about the thread named `thread`; `stacks` is every thread's
/// stack (see the platform crate's `stacks`).
pub fn report_line(thread: &str, report: Report, stacks: &dyn Fn() -> String) -> String {
    match report {
        Report::Blocked(seconds) => format!(
            "Keybard Overlay is not responding: its {thread} has been blocked for {seconds:.0} s. Every thread's stack:\n{}",
            stacks()
        ),
        Report::Answered(seconds) => {
            format!("Keybard Overlay responds again, after {seconds:.0} s blocked ({thread})")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks once a second from `from` to `to` (exclusive), beating never; the reports seen.
    fn run(dog: &Watchdog, from: u32, to: u32) -> Vec<(u32, Report)> {
        (from..to)
            .filter_map(|t| dog.check(f64::from(t)).map(|r| (t, r)))
            .collect()
    }

    #[test]
    fn a_beating_thread_is_never_reported() {
        let dog = Watchdog::new(0.0);
        for t in 1..100 {
            dog.beat(f64::from(t) - 0.5);
            assert_eq!(dog.check(f64::from(t)), None);
        }
    }

    #[test]
    fn blocked_after_the_stall_then_each_minute_three_times() {
        let dog = Watchdog::new(0.0);
        let reports = run(&dog, 1, 300);
        let times: Vec<u32> = reports.iter().map(|(t, _)| *t).collect();
        assert_eq!(times, vec![6, 66, 126]);
        assert_eq!(reports[0].1, Report::Blocked(6.0));
    }

    #[test]
    fn answered_once_after_a_dump() {
        let dog = Watchdog::new(0.0);
        assert!(run(&dog, 1, 8).len() == 1);
        dog.beat(8.5);
        assert_eq!(dog.check(9.0), Some(Report::Answered(9.0)));
        assert_eq!(dog.check(10.0), None);
        // Blocked again later: reported again, from the start.
        assert_eq!(run(&dog, 11, 20), vec![(14, Report::Blocked(5.5))]);
    }

    #[test]
    fn a_short_block_is_not_reported_at_all() {
        let dog = Watchdog::new(0.0);
        assert_eq!(run(&dog, 1, 5), vec![]);
        dog.beat(5.0);
        assert_eq!(dog.check(6.0), None);
    }

    #[test]
    fn a_sleep_is_not_a_hang() {
        let dog = Watchdog::new(0.0);
        dog.beat(0.5);
        // The computer slept: the next check comes an hour later.
        assert_eq!(dog.check(3600.0), None);
        // Awake, beating again.
        dog.beat(3600.2);
        assert_eq!(dog.check(3601.0), None);
    }

    #[test]
    fn the_line_names_the_thread() {
        let line = report_line("window thread (main)", Report::Blocked(6.0), &|| {
            "Thread \"main\":\n  frame".into()
        });
        assert!(line.starts_with(
            "Keybard Overlay is not responding: its window thread (main) has been blocked for 6 s."
        ));
        assert!(line.ends_with("Thread \"main\":\n  frame"));
        assert_eq!(
            report_line("host thread", Report::Answered(9.0), &String::new),
            "Keybard Overlay responds again, after 9 s blocked (host thread)"
        );
    }
}
