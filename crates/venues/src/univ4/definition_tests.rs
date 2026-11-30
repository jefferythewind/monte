use super::*;
use crate::clmm::MONAD_CHAIN_ID;
use crate::evm::abi::Word;
use crate::evm::hex::parse_address;
use crate::evm::market_definition::testing::RecordedViews;
use crate::univ4::tests::{MON_USDC_POOL, USDC, mon_usdc_key};
use crate::univ4::{MONAD_POOL_MANAGER, MONAD_WRAPPED_NATIVE};

const USDC_SYMBOL: &str = "0x\
    0000000000000000000000000000000000000000000000000000000000000020\
    0000000000000000000000000000000000000000000000000000000000000004\
    5553444300000000000000000000000000000000000000000000000000000000";
const SIX: &str = "0x0000000000000000000000000000000000000000000000000000000000000006";
/// The MON/USDC pool's `Slot0` at block 126,600,000.
const SLOT0: &str = "0x0000000001f4000000fb0faf000000000000000000000192bca5b5f936500000";

fn recorded(slot0: &str) -> RecordedViews {
    let none: &[Word] = &[];
    let slot = [state_slot(&mon_usdc_key().id())];
    RecordedViews::new(&[
        (MONAD_POOL_MANAGER, "extsload(bytes32)", &slot, slot0),
        (USDC, "symbol()", none, USDC_SYMBOL),
        (USDC, "decimals()", none, SIX),
    ])
}

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn token(address: &str, symbol: &str, decimals: u32) -> Token {
    Token {
        address: address.to_owned(),
        symbol: symbol.to_owned(),
        decimals,
    }
}

/// Every pool recorded so far keeps its name. MON/USDC 0.05% was the first.
#[test]
fn recorded_pools_keep_their_names() {
    let definition = block_on(fetch_definition(
        &recorded(SLOT0),
        MONAD_CHAIN_ID,
        MONAD_POOL_MANAGER,
        &mon_usdc_key(),
    ))
    .unwrap();
    assert_eq!(definition.instrument, "UNIV4.143.MONUSDC_500");
    assert_eq!(definition.symbol(), "143.MONUSDC_500");
    assert_eq!(definition.pool_id, MON_USDC_POOL);
    assert_eq!(definition.pool_manager, MONAD_POOL_MANAGER);
    assert_eq!(definition.base, "MON");
    assert_eq!(
        definition.base_token,
        "0x0000000000000000000000000000000000000000"
    );
    assert_eq!(
        (definition.base_decimals, definition.quote_decimals),
        (18, 6)
    );
    assert_eq!(definition.quote, "USDC");
    assert_eq!(definition.quote_token, USDC);
    assert_eq!((definition.fee, definition.tick_spacing), (500, 10));
    assert_eq!(definition.chain_id, 143);
    assert_eq!(definition.kind, MarketKind::Spot);
    assert_eq!(definition.key().unwrap(), mon_usdc_key());
}

#[test]
fn a_definition_round_trips_through_json() {
    let definition = block_on(fetch_definition(
        &recorded(SLOT0),
        MONAD_CHAIN_ID,
        MONAD_POOL_MANAGER,
        &mon_usdc_key(),
    ))
    .unwrap();
    let json = serde_json::to_string(&definition).unwrap();
    assert_eq!(
        serde_json::from_str::<MarketDefinition>(&json).unwrap(),
        definition
    );
}

#[test]
fn a_pool_the_manager_does_not_have_is_refused() {
    let zero = "0x0000000000000000000000000000000000000000000000000000000000000000";
    let error = block_on(fetch_definition(
        &recorded(zero),
        MONAD_CHAIN_ID,
        MONAD_POOL_MANAGER,
        &mon_usdc_key(),
    ))
    .unwrap_err();
    assert!(error.contains("has no pool"), "{error}");
}

/// WMON is named for the native token, so a WMON pool shares its name with
/// a native MON pool of the same fee, and the recorder refuses the second.
#[test]
fn wrapped_mon_is_named_mon() {
    let key = PoolKey {
        currency0: parse_address(MONAD_WRAPPED_NATIVE).unwrap(),
        ..mon_usdc_key()
    };
    let definition = resolve(
        MONAD_CHAIN_ID,
        MONAD_POOL_MANAGER,
        &key,
        &token(MONAD_WRAPPED_NATIVE, "WMON", 18),
        &token(USDC, "USDC", 6),
    )
    .unwrap();
    assert_eq!(definition.instrument, "UNIV4.143.MONUSDC_500");
    assert_eq!(definition.base, "MON");
    assert_eq!(definition.base_token, MONAD_WRAPPED_NATIVE);
}

#[test]
fn a_symbol_keeps_only_letters_and_digits() {
    let weth = "0xee8c0e9f1bffb4eb878d8f15f368a02a35481242";
    let cbbtc = "0xd18b7ec58cdf4876f6afebd3ed1730e4ce10414b";
    let key = PoolKey {
        currency0: parse_address(cbbtc).unwrap(),
        currency1: parse_address(weth).unwrap(),
        fee: 3000,
        tick_spacing: 60,
        hooks: [0; 20],
    };
    let definition = resolve(
        MONAD_CHAIN_ID,
        MONAD_POOL_MANAGER,
        &key,
        &token(cbbtc, "cbBTC", 8),
        &token(weth, "WETH", 18),
    )
    .unwrap();
    assert_eq!(definition.instrument, "UNIV4.143.CBBTCWETH_3000");
}

#[test]
fn a_pool_with_hooks_is_refused() {
    let key = PoolKey {
        hooks: [0x11; 20],
        ..mon_usdc_key()
    };
    let error = resolve(
        MONAD_CHAIN_ID,
        MONAD_POOL_MANAGER,
        &key,
        &Token::native(),
        &token(USDC, "USDC", 6),
    )
    .unwrap_err();
    assert!(error.contains("hooks"), "{error}");
}

#[test]
fn a_dynamic_fee_is_refused() {
    let key = PoolKey {
        fee: DYNAMIC_FEE_FLAG,
        ..mon_usdc_key()
    };
    let error = resolve(
        MONAD_CHAIN_ID,
        MONAD_POOL_MANAGER,
        &key,
        &Token::native(),
        &token(USDC, "USDC", 6),
    )
    .unwrap_err();
    assert!(error.contains("not a static fee"), "{error}");
}

/// USDC sorts below WETH, so a USDC/WETH pool's `currency0` is the quote.
#[test]
fn a_pool_quoted_in_currency0_is_refused() {
    let weth = "0xee8c0e9f1bffb4eb878d8f15f368a02a35481242";
    let key = PoolKey {
        currency0: parse_address(USDC).unwrap(),
        currency1: parse_address(weth).unwrap(),
        ..mon_usdc_key()
    };
    let error = resolve(
        MONAD_CHAIN_ID,
        MONAD_POOL_MANAGER,
        &key,
        &token(USDC, "USDC", 6),
        &token(weth, "WETH", 18),
    )
    .unwrap_err();
    assert!(error.contains("wrong way"), "{error}");
}

/// A stable pair is named `currency0` first, as any other.
#[test]
fn a_pool_of_two_quote_currencies_is_named_in_key_order() {
    let ausd = "0x00000000efe302beaa2b3e6e1b18d08d69a9012a";
    let key = PoolKey {
        currency0: parse_address(ausd).unwrap(),
        currency1: parse_address(USDC).unwrap(),
        fee: 9,
        tick_spacing: 1,
        hooks: [0; 20],
    };
    let definition = resolve(
        MONAD_CHAIN_ID,
        MONAD_POOL_MANAGER,
        &key,
        &token(ausd, "AUSD", 6),
        &token(USDC, "USDC", 6),
    )
    .unwrap();
    assert_eq!(definition.instrument, "UNIV4.143.AUSDUSDC_9");
}

/// The chain ID is the namespace, and only Monad's tokens are known.
#[test]
fn a_pool_on_another_chain_is_refused() {
    let error = resolve(
        1,
        MONAD_POOL_MANAGER,
        &mon_usdc_key(),
        &Token::native(),
        &token(USDC, "USDC", 6),
    )
    .unwrap_err();
    assert!(error.contains("chain 1 is not supported"), "{error}");
}
