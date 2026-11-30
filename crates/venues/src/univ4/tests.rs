use super::*;
use crate::evm::hex::decode_hex_data;

/// The MON/USDC 0.05% pool on Monad mainnet.
pub(crate) const MON_USDC_POOL: &str =
    "0x18a9fc874581f3ba12b7898f80a683c66fd5877fd74b26a85ba9a3a79c549954";
pub(crate) const USDC: &str = "0x754704bc059f8c67012fed69bc8a327a5aafb603";

pub(crate) fn mon_usdc_key() -> PoolKey {
    PoolKey {
        currency0: [0; 20],
        currency1: crate::evm::hex::parse_address(USDC).unwrap(),
        fee: 500,
        tick_spacing: 10,
        hooks: [0; 20],
    }
}

#[test]
fn a_pool_id_is_the_hash_of_its_key() {
    assert_eq!(mon_usdc_key().id_hex(), MON_USDC_POOL);
}

/// A key with any field wrong hashes to another pool, and is refused.
#[test]
fn a_key_must_hash_to_its_pool_id() {
    assert!(mon_usdc_key().ensure_id(MON_USDC_POOL).is_ok());
    let wrong = PoolKey {
        fee: 3000,
        ..mon_usdc_key()
    };
    let error = wrong.ensure_id(MON_USDC_POOL).unwrap_err();
    assert!(error.contains("hashes to"), "{error}");
    assert!(mon_usdc_key().ensure_id("0x18a9").is_err());
}

/// The pool's `Slot0` at block 126,600,000, read through `extsload`.
#[test]
fn slot0_unpacks_price_tick_and_fees() {
    let word: Word =
        decode_hex_data("0x0000000001f4000000fb0faf000000000000000000000192bca5b5f936500000")
            .unwrap()
            .try_into()
            .unwrap();
    let slot0 = Slot0::decode(&word);
    assert_eq!(slot0.tick, -323_665);
    assert_eq!(slot0.lp_fee, 500);
    assert_eq!(slot0.protocol_fee, 0);
    assert!(slot0.is_initialized());
    assert_eq!(
        hex::encode(slot0.sqrt_price_x96),
        "000000000000000000000192bca5b5f936500000"
    );
}

#[test]
fn slot0_reads_each_direction_of_the_protocol_fee() {
    let mut word = [0u8; 32];
    // lpFee 3000 (0x000bb8), protocolFee one-for-zero 0x020, zero-for-one
    // 0x010, tick 1.
    word[3..6].copy_from_slice(&[0x00, 0x0b, 0xb8]);
    word[6..9].copy_from_slice(&[0x02, 0x00, 0x10]);
    word[9..12].copy_from_slice(&[0x00, 0x00, 0x01]);
    word[31] = 1;
    let slot0 = Slot0::decode(&word);
    assert_eq!((slot0.lp_fee, slot0.tick), (3000, 1));
    assert_eq!(slot0.protocol_fee, 0x020010);
    assert_eq!(
        zero_for_one_fee(slot0.protocol_fee, slot0.lp_fee),
        // 16 * 3000 / 1e6 rounds down to nothing.
        3000 + 16
    );
    assert_eq!(
        one_for_zero_fee(slot0.protocol_fee, slot0.lp_fee),
        3000 + 32
    );
}

/// Slots match the ones read on mainnet: the pool's state slot, and its
/// liquidity three slots on.
#[test]
fn state_slots_follow_the_pool_managers_layout() {
    let pool = parse_hash32(MON_USDC_POOL).unwrap();
    assert_eq!(
        hex::encode(state_slot(&pool)),
        "01e7b865852a0f23b6c695f5d584b0f98fe7c5af94c2e831e907371ac44d6e6d"
    );
    assert_eq!(
        hex::encode(liquidity_slot(&pool)),
        "01e7b865852a0f23b6c695f5d584b0f98fe7c5af94c2e831e907371ac44d6e70"
    );
}

#[test]
fn slot_addition_carries() {
    let mut slot = [0u8; 32];
    slot[31] = 0xff;
    slot[30] = 0xff;
    let sum = slot_plus(slot, 1);
    assert_eq!(&sum[29..], &[1, 0, 0]);
}
