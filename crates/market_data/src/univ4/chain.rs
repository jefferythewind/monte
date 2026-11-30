//! Reading a pool from the chain: its whole state at a block, through the
//! pool manager's `extsload`, and its key, from the event that created it.
//!
//! State reads are of the manager's storage, so they need a node that can
//! serve state at past blocks for anything but the head.
use super::Univ4Market;
use super::events::initialize_topic;
use crate::clmm::pool::PoolState;
use crate::evm_rpc::EvmRpcClient;
use algo_mm_venues::evm::abi::{Word, encode_call, uint_word};
use algo_mm_venues::evm::hex::{decode_hex_data, hex_data};
use algo_mm_venues::univ4::{
    MAX_TICK, MIN_TICK, PoolKey, Slot0, liquidity_slot, state_slot, tick_bitmap_slot, tick_slot,
};
use anyhow::{Context, Result, bail, ensure};
use num_bigint::BigUint;
use serde_json::{Value as JsonValue, json};
use std::collections::BTreeMap;

/// Slots read per `extsload(bytes32[])` call.
const SLOTS_PER_CALL: usize = 1_000;

/// The words at `slots` in the manager's storage at `block`.
async fn extsload(
    rpc: &EvmRpcClient,
    manager: &str,
    slots: &[Word],
    block: &JsonValue,
) -> Result<Vec<Word>> {
    let mut words = Vec::with_capacity(slots.len());
    for chunk in slots.chunks(SLOTS_PER_CALL) {
        let mut args = vec![uint_word(32), uint_word(chunk.len() as u128)];
        args.extend_from_slice(chunk);
        let data = encode_call("extsload(bytes32[])", &args);
        let returned = rpc
            .eth_call(manager, &hex_data(&data), block.clone())
            .await
            .with_context(|| format!("extsload on {manager}"))?;
        ensure!(
            returned.len() == 64 + 32 * chunk.len(),
            "extsload on {manager} returned {} bytes for {} slots",
            returned.len(),
            chunk.len()
        );
        words.extend(
            returned[64..]
                .chunks(32)
                .map(|word| Word::try_from(word).expect("32 bytes")),
        );
    }
    Ok(words)
}

/// `market`'s whole state after `block`.
pub(crate) async fn read_pool(
    rpc: &EvmRpcClient,
    market: &Univ4Market,
    block: &JsonValue,
) -> Result<PoolState> {
    let manager = market.pool_manager.as_str();
    let pool = &market.pool;
    let head = extsload(
        rpc,
        manager,
        &[state_slot(pool), liquidity_slot(pool)],
        block,
    )
    .await?;
    let slot0 = Slot0::decode(&head[0]);
    ensure!(
        slot0.is_initialized(),
        "UNIV4 pool {} does not exist at block {block}",
        market.pool_id
    );
    ensure!(
        slot0.lp_fee == market.lp_fee,
        "UNIV4 pool {} charges {} pips at block {block}, not the {} its definition says",
        market.pool_id,
        slot0.lp_fee,
        market.lp_fee
    );
    let liquidity = u128::from_be_bytes(head[1][16..].try_into().expect("16 bytes"));

    // Every tick some position starts or ends at has its bit set in the
    // bitmap, by tick divided by the spacing.
    let spacing = market.tick_spacing;
    let first_word = (MIN_TICK.div_euclid(spacing) >> 8) as i16;
    let last_word = (MAX_TICK.div_euclid(spacing) >> 8) as i16;
    let words: Vec<i16> = (first_word..=last_word).collect();
    let slots: Vec<Word> = words
        .iter()
        .map(|word| tick_bitmap_slot(pool, *word))
        .collect();
    let bitmap = extsload(rpc, manager, &slots, block).await?;
    let mut ticks = Vec::new();
    for (word, bits) in words.iter().zip(&bitmap) {
        for (byte_index, byte) in bits.iter().enumerate() {
            for bit in 0..8 {
                if byte & (1 << bit) != 0 {
                    let position = (31 - byte_index) * 8 + bit;
                    let compressed = i32::from(*word) * 256 + position as i32;
                    ticks.push(compressed * spacing);
                }
            }
        }
    }
    ticks.sort_unstable();
    let slots: Vec<Word> = ticks.iter().map(|tick| tick_slot(pool, *tick)).collect();
    let infos = extsload(rpc, manager, &slots, block).await?;
    let mut net = BTreeMap::new();
    for (tick, info) in ticks.iter().zip(&infos) {
        // `liquidityNet` is the word's high 128 bits.
        let value = i128::from_be_bytes(info[..16].try_into().expect("16 bytes"));
        if value != 0 {
            net.insert(*tick, value);
        }
    }
    Ok(PoolState {
        sqrt_price_x96: BigUint::from_bytes_be(&slot0.sqrt_price_x96),
        tick: slot0.tick,
        liquidity,
        protocol_fee: slot0.protocol_fee,
        net,
    })
}

/// The block number as an `eth_call` block parameter.
pub(crate) fn at_block(number: u64) -> JsonValue {
    json!(format!("0x{number:x}"))
}

/// The key of the pool `pool_id` names on `manager`, from the `Initialize`
/// event that created it. The event's block is found by searching for the
/// first block the pool's state exists at, so one log request covers it
/// whatever range limit the RPC sets.
pub(crate) async fn find_pool_key(
    rpc: &EvmRpcClient,
    manager: &str,
    pool_id: &str,
) -> Result<PoolKey> {
    let pool = algo_mm_venues::evm::hex::parse_hash32(pool_id)
        .with_context(|| format!("invalid UNIV4 pool ID {pool_id}"))?;
    let exists_at = |block: u64| async move {
        let word = extsload(rpc, manager, &[state_slot(&pool)], &at_block(block)).await?;
        Ok::<_, anyhow::Error>(Slot0::decode(&word[0]).is_initialized())
    };
    let head = rpc.block_number().await?;
    ensure!(
        exists_at(head).await?,
        "UNIV4 pool manager {manager} has no pool {pool_id}"
    );
    // The first block it exists at: `low` never has it, `high` always does.
    let (mut low, mut high) = (0u64, head);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        match exists_at(middle).await {
            Ok(true) => high = middle,
            Ok(false) => low = middle,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "searching for UNIV4 pool {pool_id}'s creation needs state at past \
                         blocks; block {middle} could not be read"
                    )
                });
            }
        }
    }
    let logs = rpc.logs(manager, &[initialize_topic()], high, high).await?;
    let Some(log) = logs.iter().find(|log| {
        log.topics
            .get(1)
            .is_some_and(|topic| topic.eq_ignore_ascii_case(pool_id))
    }) else {
        bail!("UNIV4 pool {pool_id} has no Initialize event in block {high}, where it appears");
    };
    let data = decode_hex_data(&log.data).context("invalid Initialize data")?;
    PoolKey::from_initialize(&log.topics, &data).map_err(|error| anyhow::anyhow!(error))
}
