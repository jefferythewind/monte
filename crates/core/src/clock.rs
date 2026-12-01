//! Wall time for live code. A simulation test installs a [`SimulatedClock`]
//! on its thread to replace it there.

use crate::Timestamp;
use std::cell::Cell;
use std::marker::PhantomData;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct Simulated {
    now_ns: Timestamp,
    base_ns: Timestamp,
    base: Instant,
}

thread_local! {
    static SIMULATED: Cell<Option<Simulated>> = const { Cell::new(None) };
}

pub fn simulated_now_ns() -> Option<Timestamp> {
    SIMULATED.with(|cell| cell.get().map(|simulated| simulated.now_ns))
}

pub fn instant_now() -> Instant {
    match SIMULATED.with(Cell::get) {
        Some(simulated) => {
            simulated.base + Duration::from_nanos(simulated.now_ns - simulated.base_ns)
        }
        None => Instant::now(),
    }
}

pub fn sleep(duration: Duration) {
    if SIMULATED.with(|cell| cell.get().is_some()) {
        advance_by(duration);
    } else {
        std::thread::sleep(duration);
    }
}

fn advance_by(duration: Duration) {
    SIMULATED.with(|cell| {
        if let Some(mut simulated) = cell.get() {
            let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
            simulated.now_ns = simulated.now_ns.saturating_add(nanos);
            cell.set(Some(simulated));
        }
    });
}

/// Installed on the current thread until dropped.
pub struct SimulatedClock {
    _thread: PhantomData<*const ()>,
}

impl SimulatedClock {
    pub fn install(start_ns: Timestamp) -> Self {
        SIMULATED.with(|cell| {
            assert!(
                cell.get().is_none(),
                "a simulated clock is already installed on this thread"
            );
            cell.set(Some(Simulated {
                now_ns: start_ns,
                base_ns: start_ns,
                base: Instant::now(),
            }));
        });
        Self {
            _thread: PhantomData,
        }
    }

    pub fn now_ns(&self) -> Timestamp {
        simulated_now_ns().expect("the simulated clock is installed")
    }

    /// Never moves time back.
    pub fn advance_to(&self, at_ns: Timestamp) {
        let now = self.now_ns();
        if at_ns > now {
            advance_by(Duration::from_nanos(at_ns - now));
        }
    }
}

impl Drop for SimulatedClock {
    fn drop(&mut self) {
        SIMULATED.with(|cell| cell.set(None));
    }
}
