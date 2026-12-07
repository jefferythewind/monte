//! Local order book kept by the Crypto.com (CDC) recorder for minute book
//! images and `pu`/`u` delta sequence tracking, built on the shared
//! [`crate::local_book::LocalBook`].

use crate::level_events::{Level, LevelChange};
use crate::local_book::LocalBook as SharedLocalBook;

/// Outcome of checking a Crypto.com `book.update` delta `(pu, u)` against
/// `last_update_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SequenceCheck {
    /// Delta connects contiguously to the previous update (`pu == last_u` and `u > last_u`).
    Apply,
    /// Stale or duplicate delta (`u <= last_u`); ignore without resyncing.
    Stale,
    /// Sequence gap (`pu != last_u`); caller must invalidate and resubscribe.
    Gap { expected_pu: i64, got_pu: i64 },
}

#[derive(Default)]
pub(crate) struct LocalBook {
    inner: SharedLocalBook,
    last_update_id: Option<i64>,
}

impl LocalBook {
    pub(crate) fn is_synced(&self) -> bool {
        self.last_update_id.is_some()
    }

    pub(crate) fn last_update_id(&self) -> Option<i64> {
        self.last_update_id
    }

    /// Clear state after a sequence gap so subsequent deltas are ignored until
    /// a fresh `book` snapshot arrives.
    pub(crate) fn invalidate(&mut self) {
        self.inner.clear();
        self.last_update_id = None;
    }

    /// Replace the book with a full `book` snapshot.
    pub(crate) fn reset(&mut self, bids: &[Level], asks: &[Level], update_id: i64) {
        self.inner.reset(bids, asks);
        self.last_update_id = Some(update_id);
    }

    /// Check whether a `book.update` delta `(pu, u)` connects to the current
    /// book state. Returns `None` if the book is not yet synced.
    pub(crate) fn check_sequence(&self, prev_u: i64, update_id: i64) -> Option<SequenceCheck> {
        let last_u = self.last_update_id?;
        if update_id <= last_u {
            return Some(SequenceCheck::Stale);
        }
        if prev_u != last_u {
            return Some(SequenceCheck::Gap {
                expected_pu: last_u,
                got_pu: prev_u,
            });
        }
        Some(SequenceCheck::Apply)
    }

    /// Apply incremental level changes and advance `last_update_id`.
    pub(crate) fn apply(&mut self, changes: &[LevelChange], update_id: i64) {
        self.inner.apply(changes);
        self.last_update_id = Some(update_id);
    }

    /// Snapshot the book in canonical order: bids best-first (descending),
    /// asks best-first (ascending).
    pub(crate) fn image(&self) -> (Vec<Level>, Vec<Level>) {
        self.inner.image()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_core::Side;

    #[test]
    fn reset_apply_and_sequence_checks() {
        let mut book = LocalBook::default();
        assert!(!book.is_synced());
        assert_eq!(book.check_sequence(10, 12), None);

        book.reset(
            &[
                Level { price: 100.0, size: 2.0 },
                Level { price: 99.5, size: 5.0 },
            ],
            &[
                Level { price: 100.5, size: 3.0 },
                Level { price: 101.0, size: 4.0 },
            ],
            100,
        );
        assert!(book.is_synced());
        assert_eq!(book.check_sequence(99, 100), Some(SequenceCheck::Stale));
        assert_eq!(book.check_sequence(100, 100), Some(SequenceCheck::Stale));
        assert_eq!(book.check_sequence(100, 105), Some(SequenceCheck::Apply));
        assert_eq!(
            book.check_sequence(102, 105),
            Some(SequenceCheck::Gap {
                expected_pu: 100,
                got_pu: 102,
            })
        );

        book.apply(
            &[
                LevelChange { side: Side::Buy, price: 100.0, size: 0.0 },
                LevelChange { side: Side::Buy, price: 99.8, size: 1.5 },
                LevelChange { side: Side::Sell, price: 100.5, size: 2.5 },
            ],
            105,
        );
        assert_eq!(book.last_update_id(), Some(105));
        let (bids, asks) = book.image();
        assert_eq!(
            bids,
            vec![
                Level { price: 99.8, size: 1.5 },
                Level { price: 99.5, size: 5.0 },
            ]
        );
        assert_eq!(
            asks,
            vec![
                Level { price: 100.5, size: 2.5 },
                Level { price: 101.0, size: 4.0 },
            ]
        );

        book.invalidate();
        assert!(!book.is_synced());
        assert_eq!(book.image(), (vec![], vec![]));
    }
}
