//! The simulator's log: what the feed, operator, venue, and processes did,
//! as lines stamped with simulated seconds since the run's start.
//!
//! Two runs of a plan must log the same lines. With `SIM_LOG`, each line is
//! also printed as it happens, so it falls between the bot's own lines
//! where it belongs.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Display;

pub(super) struct Log {
    start_ns: u64,
    print: bool,
    lines: RefCell<Vec<String>>,
    /// Lines decided in advance, such as the feed's faults, each logged
    /// once the log reaches its time.
    scheduled: RefCell<VecDeque<(u64, String)>>,
}

impl Log {
    pub(super) fn new(start_ns: u64, print: bool) -> Self {
        Self {
            start_ns,
            print,
            lines: RefCell::default(),
            scheduled: RefCell::default(),
        }
    }

    /// Log each of `lines`, in time order, once the log reaches its time.
    pub(super) fn schedule(&self, lines: Vec<(u64, String)>) {
        self.scheduled.borrow_mut().extend(lines);
    }

    /// Log the scheduled lines due by `at_ns`.
    pub(super) fn reach(&self, at_ns: u64) {
        loop {
            let mut scheduled = self.scheduled.borrow_mut();
            let Some((due_ns, _)) = scheduled.front().filter(|(due_ns, _)| *due_ns <= at_ns) else {
                return;
            };
            let due_ns = *due_ns;
            let (_, text) = scheduled.pop_front().expect("a due line");
            drop(scheduled);
            self.write(due_ns, text);
        }
    }

    pub(super) fn line(&self, at_ns: u64, text: impl Display) {
        self.reach(at_ns);
        self.write(at_ns, text);
    }

    fn write(&self, at_ns: u64, text: impl Display) {
        let seconds = at_ns.saturating_sub(self.start_ns) as f64 / 1e9;
        let line = format!("{seconds:>11.6}s {text}");
        if self.print {
            eprintln!("sim {line}");
        }
        self.lines.borrow_mut().push(line);
    }

    pub(super) fn take(&self) -> Vec<String> {
        self.lines.take()
    }
}
