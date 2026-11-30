//! Reading a v3 pool's whole state from the chain, from its storage.
//!
//! A v3 pool has views for one tick or one bitmap word at a time, so reading
//! every tick would be hundreds of calls. Its storage gives the same words,
//! and `eth_getStorageAt` batches: a pool is a few JSON-RPC batches. They read
//! state at past blocks, so they need a node that serves it.
use super::Univ3Market;
use crate::clmm::pool::PoolState;
use crate::evm_rpc::EvmRpcClient;
use algo_mm_venues::evm::abi::Word;
use algo_mm_venues::evm::hex::{decode_hex_data, hex_data};
use algo_mm_venues::univ3::{LIQUIDITY_SLOT, SLOT0_SLOT, Slot0, slot, tick_bitmap_slot, tick_slot};
use algo_mm_venues::univ4::{MAX_TICK, MIN_TICK};
use anyhow::{Context, Result, ensure};
use num_bigint::BigUint;
use serde_json::{Value as JsonValue, json};
use std::collections::BTreeMap;

/// Slots read per JSON-RPC batch. Monad's RPC refuses a batch of 1,000.
const SLOTS_PER_BATCH: usize = 100;

/// The words at `slots` in `pool`'s storage at `block`.
async fn storage(
    rpc: &EvmRpcClient,
    pool: &str,
    slots: &[Word],
    block: &JsonValue,
) -> Result<Vec<Word>> {
    let mut words = Vec::with_capacity(slots.len());
    for chunk in slots.chunks(SLOTS_PER_BATCH) {
        let params: Vec<JsonValue> = chunk
            .iter()
            .map(|slot| json!([pool, hex_data(slot), block]))
            .collect();
        let values: Vec<Option<String>> = rpc
            .rpc_batch("eth_getStorageAt", &params)
            .await
            .with_context(|| format!("reading {pool}'s storage"))?;
        for value in values {
            let value =
                value.with_context(|| format!("a storage read of {pool} went unanswered"))?;
            let bytes = decode_hex_data(&value).context("invalid storage word")?;
            ensure!(bytes.len() <= 32, "storage word {value} is too long");
            let mut word = [0u8; 32];
            word[32 - bytes.len()..].copy_from_slice(&bytes);
            words.push(word);
        }
    }
    Ok(words)
}

/// `market`'s whole state after `block`.
pub(crate) async fn read_pool(
    rpc: &EvmRpcClient,
    market: &Univ3Market,
    block: &JsonValue,
) -> Result<PoolState> {
    let pool = market.pool_address.as_str();
    let head = storage(rpc, pool, &[slot(SLOT0_SLOT), slot(LIQUIDITY_SLOT)], block).await?;
    let slot0 = Slot0::decode(&head[0]);
    ensure!(
        slot0.is_initialized(),
        "UNIV3 pool {pool} has no price at block {block}"
    );
    let liquidity = u128::from_be_bytes(head[1][16..].try_into().expect("16 bytes"));

    // Every tick some position starts or ends at has its bit set in the
    // bitmap, by tick divided by the spacing.
    let spacing = market.tick_spacing;
    let first_word = (MIN_TICK.div_euclid(spacing) >> 8) as i16;
    let last_word = (MAX_TICK.div_euclid(spacing) >> 8) as i16;
    let words: Vec<i16> = (first_word..=last_word).collect();
    let slots: Vec<Word> = words.iter().map(|word| tick_bitmap_slot(*word)).collect();
    let bitmap = storage(rpc, pool, &slots, block).await?;
    let mut ticks = Vec::new();
    for (word, bits) in words.iter().zip(&bitmap) {
        for (byte_index, byte) in bits.iter().enumerate() {
            for bit in 0..8 {
                if byte & (1 << bit) != 0 {
                    let position = (31 - byte_index) * 8 + bit;
                    ticks.push((i32::from(*word) * 256 + position as i32) * spacing);
                }
            }
        }
    }
    ticks.sort_unstable();
    let slots: Vec<Word> = ticks.iter().map(|tick| tick_slot(*tick)).collect();
    let infos = storage(rpc, pool, &slots, block).await?;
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
        protocol_fee: 0,
        net,
    })
}

/// The block number as a block parameter.
pub(crate) fn at_block(number: u64) -> JsonValue {
    json!(format!("0x{number:x}"))
}
