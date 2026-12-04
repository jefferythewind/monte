//! The simulator's log: what the feed, operator, venue, and processes did,
//! as lines stamped with simulated seconds since the run's start.
//!
//! Two runs of a plan must log the same lines. With `SIM_LOG`, each line is
//! also printed as it happens, so it falls between the bot's own lines
//! where it belongs.

use std::cell::RefCell;
use std::fmt::Display;

pub(super) struct Log {
    start_ns: u64,
    print: bool,
    lines: RefCell<Vec<String>>,
}

impl Log {
    pub(super) fn new(start_ns: u64, print: bool) -> Self {
        Self {
            start_ns,
            print,
            lines: RefCell::default(),
        }
    }

    pub(super) fn line(&self, at_ns: u64, text: impl Display) {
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
