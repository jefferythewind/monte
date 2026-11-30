//! Uniswap v3 pool replay.
//!
//! Seeds the pool from the newest snapshot at or before the requested start,
//! then applies the archived events after that snapshot's block, drawing the
//! book with the same [`PoolBook`] the live stream publishes from.
use super::Univ3Market;
use super::store::{
    ROOT_DIR, StoredEvent, StoredSnapshot, from_stored_event, from_stored_snapshot,
    incremental_partition_root, read_snapshot_file, snapshot_partition_root,
};
use crate::clmm::book::PoolBook;
use crate::replay::continuation::ReplayContinuation;
use crate::replay::onchain::{OnchainReplay, Seeded, load_packets};
use crate::replay::recorded_markets::{RecordedMarket, recorded_market};
use crate::replay::segments::Segments;
use algo_mm_core::{InstrumentId, Timestamp};
use algo_mm_engine::{MarketDataPacket, MarketDataUpdate};
use algo_mm_venues::univ3::definition::MarketDefinition;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

#[cfg(feature = "profiling")]
use crate::replay::HistoricalReplayProfile;

struct Univ3Replay {
    market: Univ3Market,
}

impl OnchainReplay for Univ3Replay {
    type Row = StoredEvent;
    type Snapshot = StoredSnapshot;
    type Book = PoolBook;
    /// Block, then the log's index within it: unique per row.
    type Position = (u64, u64);
    type Log = (i64, i64);

    const VENUE: &'static str = "UNIV3";

    fn incremental_root(&self, root: &Path) -> PathBuf {
        incremental_partition_root(root, &self.market.pool_address)
    }

    fn read_rows<'s>(&self, segments: &'s mut Segments, path: &Path) -> Result<&'s [StoredEvent]> {
        segments.rows(path).context("invalid Univ3PoolEvent")
    }

    fn newest_snapshot(&self, root: &Path, target_ns: i64) -> Result<Option<StoredSnapshot>> {
        crate::onchain::files::newest_snapshot_at_or_before(
            &snapshot_partition_root(root, &self.market.pool_address),
            target_ns,
            read_snapshot_file,
            |snapshot| snapshot.snapshot_timestamp_ns,
        )
    }

    fn seed(&self, snapshot: StoredSnapshot) -> Result<Seeded<PoolBook, Self::Position>> {
        let book = PoolBook::new(self.market.clmm(), from_stored_snapshot(&snapshot)?)?;
        let timestamp_ns = u64::try_from(snapshot.snapshot_timestamp_ns)?;
        Ok(Seeded {
            snapshot: MarketDataUpdate::recorder_book_snapshot(book.book_snapshot(timestamp_ns)),
            book,
            timestamp_ns: snapshot.snapshot_timestamp_ns,
            // The snapshot already reflects every event through its block.
            position: (u64::try_from(snapshot.block_number)?, u64::MAX),
        })
    }

    /// With no snapshot there is no pool to apply events to: refused when
    /// any event needs applying (see [`Self::apply`]).
    fn empty_book(&self) -> PoolBook {
        PoolBook::new(self.market.clmm(), crate::clmm::pool::PoolState::empty())
            .expect("an empty pool draws")
    }

    fn row_timestamp_ns(row: &StoredEvent) -> i64 {
        row.timestamp_ns
    }

    fn row_received_timestamp_ns(row: &StoredEvent) -> Option<i64> {
        row.received_timestamp_ns
    }

    fn row_position(row: &StoredEvent) -> Self::Position {
        (row.block_number as u64, row.log_index as u64)
    }

    fn row_log(row: &StoredEvent) -> Self::Log {
        (row.block_number, row.log_index)
    }

    fn apply(book: &mut PoolBook, row: StoredEvent) -> Result<Vec<MarketDataUpdate>> {
        if book.pool().is_empty() {
            bail!(
                "{} has no snapshot at or before its events: a pool cannot replay from nothing",
                book.market().instrument
            );
        }
        let (event, ctx) = from_stored_event(&row)?;
        book.apply(&event.change()?, &ctx)
    }
}

pub(crate) struct Univ3HistoricalSource;

impl Univ3HistoricalSource {
    /// The pool `instrument` names, from its market directory's newest
    /// segment header.
    fn market(&self, root: &Path, instrument: &InstrumentId) -> Result<Univ3Market> {
        let stream = root.join(ROOT_DIR).join("incremental");
        let (_, recorded) =
            recorded_market::<MarketDefinition, serde_json::Value>(&stream, instrument.as_str())?
                .with_context(|| {
                format!(
                    "no UNIV3 pool recorded under {} for instrument {instrument}",
                    stream.display()
                )
            })?;
        match recorded {
            RecordedMarket::Definition(definition) => Univ3Market::from_definition(&definition),
            RecordedMarket::Legacy(_) => {
                bail!("UNIV3 {instrument} has a sidecar, but every UNIV3 segment has a header")
            }
        }
    }

    pub(crate) fn load_packets(
        &self,
        root: &Path,
        instrument: &InstrumentId,
        start_ns: Timestamp,
        end_ns: Timestamp,
        require_end_coverage: bool,
        continuation: Option<&mut ReplayContinuation>,
        #[cfg(feature = "profiling")] _profile: Option<&mut HistoricalReplayProfile>,
    ) -> Result<Vec<MarketDataPacket>> {
        let venue = Univ3Replay {
            market: self.market(root, instrument)?,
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
}
