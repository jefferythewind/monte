//! Local order book kept by the Bitget recorder for minute book images and
//! `seq`/`pseq` sequence tracking, built on the shared [`crate::local_book::LocalBook`].

use crate::level_events::{Level, LevelChange};
use crate::local_book::LocalBook as SharedLocalBook;

/// Outcome of applying a Bitget v3 incremental order-book update against `last_seq`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SequenceCheck {
    /// Update connects cleanly to the previous `seq` (`pseq == last_seq`).
    Apply,
    /// Stale or duplicate update (`seq <= last_seq`); ignore without resyncing.
    Stale,
    /// Sequence gap (`pseq != last_seq`); caller must mark unsynced and resubscribe.
    Gap { expected_pseq: i64, got_pseq: i64 },
}

#[derive(Default)]
pub(crate) struct LocalBook {
    inner: SharedLocalBook,
    last_seq: Option<i64>,
}

impl LocalBook {
    pub(crate) fn is_synced(&self) -> bool {
        self.last_seq.is_some()
    }

    pub(crate) fn last_seq(&self) -> Option<i64> {
        self.last_seq
    }

    /// Clear state after a sequence gap so subsequent incrementals are ignored
    /// until a fresh `action: "snapshot"` arrives.
    pub(crate) fn invalidate(&mut self) {
        self.inner.clear();
        self.last_seq = None;
    }

    /// Replace the book with a full venue snapshot.
    pub(crate) fn reset(&mut self, bids: &[Level], asks: &[Level], seq: i64) {
        self.inner.reset(bids, asks);
        self.last_seq = Some(seq);
    }

    /// Check whether an incremental update `(pseq, seq)` connects to the
    /// current book state. Because Bitget's `seq` advances by arbitrary
    /// increments, `pseq` is required to prove continuity with `last_seq`.
    pub(crate) fn check_sequence(&self, pseq: Option<i64>, seq: i64) -> Option<SequenceCheck> {
        let prev = self.last_seq?;
        if seq <= prev {
            return Some(SequenceCheck::Stale);
        }
        match pseq {
            Some(pseq) if pseq == prev => Some(SequenceCheck::Apply),
            Some(pseq) => Some(SequenceCheck::Gap {
                expected_pseq: prev,
                got_pseq: pseq,
            }),
            None => Some(SequenceCheck::Gap {
                expected_pseq: prev,
                got_pseq: -1,
            }),
        }
    }

    /// Apply incremental level changes and advance `last_seq`.
    pub(crate) fn apply(&mut self, changes: &[LevelChange], seq: i64) {
        self.inner.apply(changes);
        self.last_seq = Some(seq);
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
        assert_eq!(book.check_sequence(Some(10), 12), None);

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
        assert_eq!(book.check_sequence(Some(99), 100), Some(SequenceCheck::Stale));
        assert_eq!(book.check_sequence(Some(100), 105), Some(SequenceCheck::Apply));
        assert_eq!(
            book.check_sequence(Some(102), 105),
            Some(SequenceCheck::Gap {
                expected_pseq: 100,
                got_pseq: 102,
            })
        );
        assert_eq!(
            book.check_sequence(None, 105),
            Some(SequenceCheck::Gap {
                expected_pseq: 100,
                got_pseq: -1,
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
        assert_eq!(book.last_seq(), Some(105));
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
