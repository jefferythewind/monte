//! Uniswap v4 pools as an [`OnchainVenue`] for the shared recorder engine.
//!
//! Each pool's state is read from the pool manager's storage to seed it and,
//! once per window, to check it; between those it follows the manager's
//! events. A mismatch at a check is logged and the chain wins. The archive
//! holds the events as logged and the pool's whole state every minute; the
//! live stream carries the book [`PoolBook`] draws.
use super::chain::{at_block, read_pool};
use super::events::{decode, modify_liquidity_topic, protocol_fee_updated_topic, swap_topic};
use super::store::{
    INCREMENTAL, ROOT_DIR, SNAPSHOT, read_snapshot_file, snapshot_partition_root, to_stored_event,
    to_stored_snapshot,
};
use super::{EventContext, Univ4Market};
use crate::avro_files::discover_avro_files_at_or_before;
use crate::clmm::book::PoolBook;
use crate::clmm::pool::PoolState;
use crate::evm_rpc::{EvmRpcClient, RpcLog, parse_hex_u64};
use crate::onchain::source::{STATE_LAG_DELAYS, retry_state_lag};
use crate::onchain::{
    BlockOutput, BlockRef, DatasetSpec, Datasets, HeldMarkets, MarketKey, OnchainVenue, Seed,
    SeedBlock,
};
use algo_mm_engine::MarketDataUpdate;
use anyhow::{Context, Result};
use apache_avro::types::Value as AvroValue;
use serde_json::{Value as JsonValue, json};
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) struct Univ4Venue {
    pools: Vec<Univ4Market>,
    rpc: EvmRpcClient,
    markets: Vec<MarketKey>,
}

/// Every pool's book, in the order the pools are listed.
#[derive(Clone)]
pub(crate) struct Univ4State {
    books: Vec<PoolBook>,
}

impl Univ4State {
    #[cfg(test)]
    pub(crate) fn books(&self) -> &[PoolBook] {
        &self.books
    }
}

impl Univ4Venue {
    /// `definitions` is each pool's market definition as JSON, for its
    /// segments' headers, in the same order as `pools`.
    pub(crate) fn new(
        pools: Vec<Univ4Market>,
        definitions: Vec<String>,
        rpc: EvmRpcClient,
    ) -> Self {
        let markets = pools
            .iter()
            .zip(definitions)
            .map(|(pool, definition)| MarketKey {
                dir: pool.pool_id.clone(),
                instrument: pool.instrument.clone(),
                symbol: pool.symbol.clone(),
                definition: Some(definition),
            })
            .collect();
        Self {
            pools,
            rpc,
            markets,
        }
    }

    /// One pool's state after block `number`, read from the chain.
    async fn read_one(&self, pool: &Univ4Market, number: u64) -> Result<PoolState> {
        let block = at_block(number);
        retry_state_lag(|| read_pool(&self.rpc, pool, &block), &STATE_LAG_DELAYS)
            .await
            .with_context(|| format!("reading UNIV4 {} at block {number}", pool.instrument))
    }

    /// Each pool's newest archived snapshot block, which is how far recording
    /// got for it, in pool order; `None` for a pool with nothing archived.
    fn archived_frontiers(&self, root: &Path) -> Result<Vec<Option<u64>>> {
        let mut frontiers = Vec::with_capacity(self.pools.len());
        for pool in &self.pools {
            let partition = snapshot_partition_root(root, &pool.pool_id);
            let files = discover_avro_files_at_or_before(&partition, i64::MAX)?;
            let snapshot = match files.first() {
                Some(path) => read_snapshot_file(path)?.into_iter().next_back(),
                None => None,
            };
            frontiers.push(match snapshot {
                Some(snapshot) => Some(u64::try_from(snapshot.block_number)?),
                None => None,
            });
        }
        Ok(frontiers)
    }

    /// The pool a log is for, by its pool ID topic.
    fn pool_of(&self, log: &RpcLog) -> Option<usize> {
        let topic = log.topics.get(1)?;
        self.pools
            .iter()
            .position(|pool| pool.pool_id.eq_ignore_ascii_case(topic))
    }
}

impl OnchainVenue for Univ4Venue {
    type State = Univ4State;

    fn exchange(&self) -> &'static str {
        algo_mm_venues::univ4::definition::VENUE
    }

    fn market_type(&self) -> &'static str {
        "spot"
    }

    fn datasets(&self) -> Datasets {
        Datasets {
            root_dir: ROOT_DIR,
            incremental: DatasetSpec {
                name: "incremental",
                schema: &INCREMENTAL,
            },
            snapshot: DatasetSpec {
                name: "snapshot",
                schema: &SNAPSHOT,
            },
        }
    }

    fn markets(&self) -> &[MarketKey] {
        &self.markets
    }

    /// One filter per pool manager, for the events of its listed pools.
    fn log_filters(&self) -> Vec<JsonValue> {
        let mut by_manager: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for pool in &self.pools {
            by_manager
                .entry(pool.pool_manager.as_str())
                .or_default()
                .push(pool.pool_id.as_str());
        }
        let topics = [
            swap_topic(),
            modify_liquidity_topic(),
            protocol_fee_updated_topic(),
        ];
        by_manager
            .into_iter()
            .map(|(manager, pools)| json!({"address": manager, "topics": [topics, pools]}))
            .collect()
    }

    fn empty_state(&self) -> Univ4State {
        let books = self
            .pools
            .iter()
            .map(|pool| {
                PoolBook::new(pool.clmm(), PoolState::empty()).expect("an empty pool draws")
            })
            .collect();
        Univ4State { books }
    }

    /// A pool's state is on chain, so recovery reads it there. A bounded
    /// backfill reads every pool at the block before its start. Resuming live
    /// recording reads each pool at its own newest archived snapshot block,
    /// and a pool with nothing archived at the oldest of them. With nothing
    /// archived at all, recording starts at the finalized head.
    async fn seed(&self, root: &Path, at: Option<&BlockRef>) -> Result<Option<Seed<Univ4State>>> {
        let mut frontiers = match at {
            Some(at) => vec![Some(at.number); self.pools.len()],
            None => self.archived_frontiers(root)?,
        };
        if frontiers.iter().all(Option::is_none) {
            let (head, _) = self.rpc.finalized_head().await?;
            eprintln!("UNIV4: nothing archived; starting from the pools at finalized block {head}");
            frontiers = vec![Some(head); self.pools.len()];
        }
        let oldest = frontiers.iter().flatten().min().copied();
        let Some(oldest) = oldest else {
            return Ok(None);
        };
        let mut books = Vec::with_capacity(self.pools.len());
        let mut ahead = Vec::new();
        for (index, (pool, frontier)) in self.pools.iter().zip(frontiers).enumerate() {
            let number = frontier.unwrap_or(oldest);
            if number > oldest {
                ahead.push((index, number));
            }
            let state = self.read_one(pool, number).await?;
            books.push(PoolBook::new(pool.clmm(), state)?);
        }
        Ok(Some(Seed {
            at: SeedBlock::At(oldest),
            state: Univ4State { books },
            ahead,
        }))
    }

    fn apply_block(
        &mut self,
        state: &mut Univ4State,
        block: &BlockRef,
        logs: &[RpcLog],
        held: &HeldMarkets,
    ) -> Result<BlockOutput> {
        let mut output = BlockOutput::default();
        for log in logs {
            let Some(index) = self.pool_of(log).filter(|index| !held.contains(*index)) else {
                continue;
            };
            let Some(event) = decode(&log.topics, &log.data)? else {
                continue;
            };
            let ctx = EventContext {
                timestamp_ns: u64::try_from(block.timestamp_ns)?,
                block_number: block.number,
                transaction_index: parse_hex_u64(&log.transaction_index)?,
                log_index: parse_hex_u64(&log.log_index)?,
                transaction_hash: log.transaction_hash.to_ascii_lowercase(),
            };
            let row = apache_avro::to_value(to_stored_event(&event, &ctx))?;
            output.rows.push((index, row));
            let updates = state.books[index]
                .apply(&event.change(), &ctx)
                .with_context(|| {
                    format!(
                        "UNIV4 {} block {} log {}",
                        self.pools[index].instrument, ctx.block_number, ctx.log_index
                    )
                })?;
            output
                .live
                .extend(updates.into_iter().map(|update| (index, update)));
        }
        Ok(output)
    }

    fn snapshot(
        &self,
        state: &Univ4State,
        market: usize,
        at: &BlockRef,
        timestamp_ns: i64,
    ) -> Result<Option<AvroValue>> {
        let snapshot = to_stored_snapshot(
            state.books[market].pool(),
            timestamp_ns,
            at.number,
            &at.hash,
        )?;
        apache_avro::to_value(snapshot)
            .context("failed to encode a UNIV4 snapshot")
            .map(Some)
    }

    fn live_snapshot(
        &self,
        state: &Univ4State,
        market: usize,
        timestamp_ns: i64,
    ) -> Option<MarketDataUpdate> {
        let snapshot = state.books[market].book_snapshot(u64::try_from(timestamp_ns).ok()?);
        Some(MarketDataUpdate::recorder_book_snapshot(snapshot))
    }

    async fn verify(&self, state: &mut Univ4State, at: &BlockRef) -> Result<()> {
        for (pool, book) in self.pools.iter().zip(&mut state.books) {
            let chain = self.read_one(pool, at.number).await?;
            if *book.pool() != chain {
                eprintln!(
                    "UNIV4 {}: pool state differs from the chain after block {}; taking the \
                     chain's",
                    pool.instrument, at.number
                );
                book.reset(chain)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "venue_tests.rs"]
mod tests;
