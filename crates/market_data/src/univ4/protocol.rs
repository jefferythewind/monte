//! Uniswap v4 as a [`ClmmProtocol`]: what it differs in from v3.
//!
//! Every v4 pool lives in one contract, the pool manager, which logs every
//! pool's events with the pool ID in a topic and keeps every pool's state in
//! its storage. A host lists pool IDs; each one's key comes from the event
//! that created it.
use super::Univ4Market;
use super::chain::{find_pool_key, read_pool as read_pool_state};
use super::events::{
    PoolEvent, decode, modify_liquidity_topic, protocol_fee_updated_topic, swap_topic,
};
use super::store::{
    INCREMENTAL, SNAPSHOT, StoredEvent, StoredSnapshot, from_stored_event, from_stored_snapshot,
    to_stored_event, to_stored_snapshot,
};
use crate::clmm::pool::PoolState;
use crate::clmm::venue::{ClmmPool, ClmmProtocol};
use crate::clmm::{ClmmMarket, EventContext, PoolChange};
use crate::evm_rpc::{EvmRpcClient, RpcLog};
use crate::onchain::resolve::{ResolveAt, listed_once};
use algo_mm_venues::univ4::definition::{self, MarketDefinition};
use anyhow::{Result, anyhow};
use apache_avro::Schema;
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use std::collections::BTreeMap;

pub(crate) struct Univ4;

/// One entry of the recorded instruments file: a chain and a pool ID on it.
/// The instrument ID comes from the naming rule in
/// `algo_mm_venues::univ4::definition`, never from the host.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecordedPool {
    chain_id: u64,
    pool_id: String,
}

impl ClmmPool for Univ4Market {
    fn dir(&self) -> &str {
        &self.pool_id
    }

    fn instrument(&self) -> &str {
        &self.instrument
    }

    fn symbol(&self) -> &str {
        &self.symbol
    }

    fn clmm(&self) -> ClmmMarket {
        Univ4Market::clmm(self)
    }
}

impl ClmmProtocol for Univ4 {
    const VENUE: &'static str = definition::VENUE;
    const ROOT_DIR: &'static str = "univ4";

    type Market = Univ4Market;
    type Entry = RecordedPool;
    type Definition = MarketDefinition;
    type Event = PoolEvent;
    type Row = StoredEvent;
    type Snapshot = StoredSnapshot;

    fn incremental_schema() -> &'static Schema {
        &INCREMENTAL
    }

    fn snapshot_schema() -> &'static Schema {
        &SNAPSHOT
    }

    fn entry_chain(entry: &RecordedPool) -> u64 {
        entry.chain_id
    }

    /// Each pool's key is found from the event that created it, then the pool
    /// is resolved on the chain's pool manager.
    async fn resolve(
        rpc: &EvmRpcClient,
        at: ResolveAt,
        chain_id: u64,
        entries: Vec<RecordedPool>,
    ) -> Result<Vec<MarketDefinition>> {
        let manager =
            algo_mm_venues::univ4::pool_manager(chain_id).map_err(|error| anyhow!(error))?;
        let pool_ids = listed_once(
            "UNIV4 pool ID",
            entries
                .into_iter()
                .map(|entry| entry.pool_id.to_ascii_lowercase())
                .collect(),
        )?;
        let mut definitions = Vec::with_capacity(pool_ids.len());
        for pool_id in &pool_ids {
            let key = &find_pool_key(rpc, manager, pool_id).await?;
            let what = format!("UNIV4 pool {pool_id}");
            definitions.push(
                at.resolve(rpc, &what, move |views| async move {
                    definition::fetch_definition(&views, chain_id, manager, key).await
                })
                .await?,
            );
        }
        Ok(definitions)
    }

    fn definition_names(definition: &MarketDefinition) -> (String, String) {
        (definition.instrument.clone(), definition.pool_id.clone())
    }

    fn market(definition: &MarketDefinition) -> Result<Univ4Market> {
        Univ4Market::from_definition(definition)
    }

    /// One filter per pool manager, for the events of its listed pools.
    fn log_filters(pools: &[Univ4Market]) -> Vec<JsonValue> {
        let mut by_manager: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for pool in pools {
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

    /// By the pool ID topic.
    fn pool_of(pools: &[Univ4Market], log: &RpcLog) -> Option<usize> {
        let topic = log.topics.get(1)?;
        pools
            .iter()
            .position(|pool| pool.pool_id.eq_ignore_ascii_case(topic))
    }

    fn decode(log: &RpcLog) -> Result<Option<PoolEvent>> {
        decode(&log.topics, &log.data)
    }

    fn change(event: &PoolEvent) -> Result<PoolChange> {
        Ok(event.change())
    }

    fn to_row(event: &PoolEvent, ctx: &EventContext) -> StoredEvent {
        to_stored_event(event, ctx)
    }

    fn from_row(row: &StoredEvent) -> Result<(PoolEvent, EventContext)> {
        from_stored_event(row)
    }

    fn row_timestamp_ns(row: &StoredEvent) -> i64 {
        row.timestamp_ns
    }

    fn row_received_timestamp_ns(row: &StoredEvent) -> Option<i64> {
        row.received_timestamp_ns
    }

    fn row_block(row: &StoredEvent) -> i64 {
        row.block_number
    }

    fn row_log_index(row: &StoredEvent) -> i64 {
        row.log_index
    }

    async fn read_pool(
        rpc: &EvmRpcClient,
        pool: &Univ4Market,
        block: &JsonValue,
    ) -> Result<PoolState> {
        read_pool_state(rpc, pool, block).await
    }

    fn to_snapshot(
        pool: &PoolState,
        timestamp_ns: i64,
        block_number: u64,
        block_hash: &str,
    ) -> Result<StoredSnapshot> {
        to_stored_snapshot(pool, timestamp_ns, block_number, block_hash)
    }

    fn from_snapshot(snapshot: &StoredSnapshot) -> Result<PoolState> {
        from_stored_snapshot(snapshot)
    }

    fn snapshot_block(snapshot: &StoredSnapshot) -> i64 {
        snapshot.block_number
    }

    fn snapshot_timestamp_ns(snapshot: &StoredSnapshot) -> i64 {
        snapshot.snapshot_timestamp_ns
    }
}

#[cfg(test)]
#[path = "venue_tests.rs"]
mod tests;
