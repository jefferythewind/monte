use super::Univ4Market;
use super::chain::find_pool_key;
use super::venue::Univ4Venue;
use crate::evm_rpc::EvmRpcClient;
use crate::onchain::resolve::{ResolveAt, chain_rpc, ensure_rpc_chain, listed_chain, listed_once};
use crate::onchain::run::{RunConfig, run};
use crate::recorded_instruments::load_recorded;
use algo_mm_venues::evm::market_definition::ensure_distinct_names;
use algo_mm_venues::univ4::definition::{self, MarketDefinition};
use anyhow::{Context, Result, anyhow};
use serde::Deserialize;

const RPC_TIMEOUT_SECS: u64 = 30;

/// Recording Uniswap v4 pools through the shared on-chain engine: a bounded
/// backfill with `END_BLOCK`, or finalized-block follow mode with
/// `FOLLOW=true`.
///
/// The RPC must serve state at past blocks: a pool is found, seeded, and
/// checked by reading the pool manager's storage at a block.
pub async fn run_from_env() -> Result<()> {
    dotenvy::dotenv().ok();
    let entries = load_recorded::<RecordedPool>()?;
    let chain_id = listed_chain(
        definition::VENUE,
        &entries
            .iter()
            .map(|entry| entry.chain_id)
            .collect::<Vec<_>>(),
    )?;
    let rpc = chain_rpc(chain_id, RPC_TIMEOUT_SECS)?;
    ensure_rpc_chain(&rpc, chain_id).await?;
    let run_config = RunConfig::from_env()?;
    let (pools, definitions) =
        resolve_pools(&rpc, ResolveAt::from_env()?, chain_id, entries).await?;
    let venue = Univ4Venue::new(pools, definitions, rpc.clone());
    run(venue, rpc, &run_config, "univ4-market-data-writer").await
}

/// One entry of the recorded instruments file: a chain and a pool ID on it.
/// The instrument ID comes from the naming rule in
/// `algo_mm_venues::univ4::definition`, never from the host.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct RecordedPool {
    chain_id: u64,
    pool_id: String,
}

/// The pools `entries` list, on chain `chain_id`'s pool manager, each
/// resolved at `at`, and each one's definition as JSON for its segments'
/// headers.
async fn resolve_pools(
    rpc: &EvmRpcClient,
    at: ResolveAt,
    chain_id: u64,
    entries: Vec<RecordedPool>,
) -> Result<(Vec<Univ4Market>, Vec<String>)> {
    let manager = algo_mm_venues::univ4::pool_manager(chain_id).map_err(|error| anyhow!(error))?;
    let pool_ids = listed_once(
        "UNIV4 pool ID",
        entries
            .into_iter()
            .map(|entry| entry.pool_id.to_ascii_lowercase())
            .collect(),
    )?;
    let mut definitions: Vec<MarketDefinition> = Vec::with_capacity(pool_ids.len());
    for pool_id in &pool_ids {
        let key = find_pool_key(rpc, manager, pool_id).await?;
        let key = &key;
        let what = format!("UNIV4 pool {pool_id}");
        definitions.push(
            at.resolve(rpc, &what, move |views| async move {
                definition::fetch_definition(&views, chain_id, manager, key).await
            })
            .await?,
        );
    }
    ensure_distinct_names(
        definition::VENUE,
        definitions
            .iter()
            .map(|definition| (definition.instrument.as_str(), definition.pool_id.clone())),
    )
    .map_err(|error| anyhow!(error))?;
    let pools = definitions
        .iter()
        .map(Univ4Market::from_definition)
        .collect::<Result<Vec<_>>>()?;
    let json = definitions
        .iter()
        .map(|definition| {
            serde_json::to_string(definition).context("failed to encode a UNIV4 definition")
        })
        .collect::<Result<Vec<_>>>()?;
    for definition in &definitions {
        eprintln!(
            "UNIV4: recording {} (pool {})",
            definition.instrument, definition.pool_id
        );
    }
    Ok((pools, json))
}
