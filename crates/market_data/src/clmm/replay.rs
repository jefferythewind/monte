//! Concentrated-liquidity pool replay.
//!
//! Seeds the pool from the newest snapshot at or before the requested start,
//! then applies the archived events after that snapshot's block, drawing the
//! book with the same [`PoolBook`] the live stream publishes from.
use super::book::PoolBook;
use super::pool::PoolState;
use super::venue::{ClmmPool, ClmmProtocol, incremental_root, read_snapshots, snapshot_root};
use crate::replay::continuation::ReplayContinuation;
use crate::replay::onchain::{OnchainReplay, Seeded, load_packets};
use crate::replay::recorded_markets::{RecordedMarket, recorded_market};
use crate::replay::segments::Segments;
use algo_mm_core::{InstrumentId, Timestamp};
use algo_mm_engine::{MarketDataPacket, MarketDataUpdate};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

struct PoolReplay<P: ClmmProtocol> {
    market: P::Market,
}

impl<P: ClmmProtocol> OnchainReplay for PoolReplay<P> {
    type Row = P::Row;
    type Snapshot = P::Snapshot;
    type Book = PoolBook;
    /// Block, then the log's index within it: unique per row.
    type Position = (u64, u64);
    type Log = (i64, i64);

    const VENUE: &'static str = P::VENUE;

    fn incremental_root(&self, root: &Path) -> PathBuf {
        incremental_root::<P>(root, &self.market)
    }

    fn read_rows<'s>(&self, segments: &'s mut Segments, path: &Path) -> Result<&'s [P::Row]> {
        segments
            .rows(path)
            .with_context(|| format!("invalid {} event row", P::VENUE))
    }

    fn newest_snapshot(&self, root: &Path, target_ns: i64) -> Result<Option<P::Snapshot>> {
        crate::onchain::files::newest_snapshot_at_or_before(
            &snapshot_root::<P>(root, &self.market),
            target_ns,
            read_snapshots::<P>,
            P::snapshot_timestamp_ns,
        )
    }

    fn seed(&self, snapshot: P::Snapshot) -> Result<Seeded<PoolBook, Self::Position>> {
        let book = PoolBook::new(self.market.clmm(), P::from_snapshot(&snapshot)?)?;
        let timestamp_ns = P::snapshot_timestamp_ns(&snapshot);
        Ok(Seeded {
            snapshot: MarketDataUpdate::recorder_book_snapshot(
                book.book_snapshot(u64::try_from(timestamp_ns)?),
            ),
            book,
            timestamp_ns,
            // The snapshot already reflects every event through its block.
            position: (u64::try_from(P::snapshot_block(&snapshot))?, u64::MAX),
        })
    }

    /// With no snapshot there is no pool to apply events to: refused when
    /// any event needs applying (see [`Self::apply`]).
    fn empty_book(&self) -> PoolBook {
        PoolBook::new(self.market.clmm(), PoolState::empty()).expect("an empty pool draws")
    }

    fn row_timestamp_ns(row: &P::Row) -> i64 {
        P::row_timestamp_ns(row)
    }

    fn row_received_timestamp_ns(row: &P::Row) -> Option<i64> {
        P::row_received_timestamp_ns(row)
    }

    fn row_position(row: &P::Row) -> Self::Position {
        (P::row_block(row) as u64, P::row_log_index(row) as u64)
    }

    fn row_log(row: &P::Row) -> Self::Log {
        (P::row_block(row), P::row_log_index(row))
    }

    fn apply(book: &mut PoolBook, row: P::Row) -> Result<Vec<MarketDataUpdate>> {
        if book.pool().is_empty() {
            bail!(
                "{} has no snapshot at or before its events: a pool cannot replay from nothing",
                book.market().instrument
            );
        }
        let (event, ctx) = P::from_row(&row)?;
        book.apply(&P::change(&event)?, &ctx)
    }
}

/// The pool `instrument` names, from its market directory's newest segment
/// header.
fn market<P: ClmmProtocol>(root: &Path, instrument: &InstrumentId) -> Result<P::Market> {
    let stream = root.join(P::ROOT_DIR).join("incremental");
    let venue = P::VENUE;
    let (_, recorded) =
        recorded_market::<P::Definition, serde_json::Value>(&stream, instrument.as_str())?
            .with_context(|| {
                format!(
                    "no {venue} pool recorded under {} for instrument {instrument}",
                    stream.display()
                )
            })?;
    match recorded {
        RecordedMarket::Definition(definition) => P::market(&definition),
        RecordedMarket::Legacy(_) => {
            bail!("{venue} {instrument} has a sidecar, but every {venue} segment has a header")
        }
    }
}

/// The packets `instrument`'s pool replays over `start_ns..end_ns`.
pub(crate) fn load_pool_packets<P: ClmmProtocol>(
    root: &Path,
    instrument: &InstrumentId,
    start_ns: Timestamp,
    end_ns: Timestamp,
    require_end_coverage: bool,
    continuation: Option<&mut ReplayContinuation>,
) -> Result<Vec<MarketDataPacket>> {
    let venue = PoolReplay::<P> {
        market: market::<P>(root, instrument)?,
    };
    load_packets(
        &venue,
        root,
        instrument,
        start_ns,
        end_ns,
        require_end_coverage,
        continuation,
    )
}
