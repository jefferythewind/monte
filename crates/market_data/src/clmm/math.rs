//! Uniswap's tick math, exactly as the pool computes it, and the depth a
//! price range holds.
//!
//! A tick's price is `1.0001^tick` (token1 per token0, in raw units), and a
//! pool stores the square root of a price scaled by `2^96`. A tick's boundary
//! price comes from [`sqrt_price_x96_at_tick`], the integer algorithm the
//! pool itself uses, so a level's price is the same on every platform and in
//! every run. Depth is then computed in `f64` from those exact boundaries.
use num_bigint::BigUint;
use num_traits::{One, ToPrimitive, Zero};

pub(crate) use algo_mm_venues::univ4::{MAX_TICK, MIN_TICK};

/// `2^96`, the scale of a `sqrtPriceX96`.
const Q96: f64 = 79_228_162_514_264_337_593_543_950_336.0;

/// The multipliers `TickMath.getSqrtPriceAtTick` applies for each set bit of
/// the tick's magnitude, after the first.
const BIT_RATIOS: [u128; 19] = [
    0xfff97272373d413259a46990580e213a,
    0xfff2e50f5f656932ef12357cf3c7fdcc,
    0xffe5caca7e10e4e61c3624eaa0941cd0,
    0xffcb9843d60f6159c9db58835c926644,
    0xff973b41fa98c081472e6896dfb254c0,
    0xff2ea16466c96a3843ec78b326b52861,
    0xfe5dee046a99a2a811c461f1969c3053,
    0xfcbe86c7900a88aedcffc83b479aa3a4,
    0xf987a7253ac413176f2b074cf7815e54,
    0xf3392b0822b70005940c7a398e4b70f3,
    0xe7159475a2c29b7443b29c7fa6e889d9,
    0xd097f3bdfd2022b8845ad8f792aa5825,
    0xa9f746462d870fdf8a65dc1f90e061e5,
    0x70d869a156d2a1b890bb3df62baf32f7,
    0x31be135f97d08fd981231505542fcfa6,
    0x9aa508b5b7a84e1c677de54f3e99bc9,
    0x5d6af8dedb81196699c329225ee604,
    0x2216e584f5fa1ea926041bedfe98,
    0x48a170391f7dc42444e8fa2,
];

/// The pool's `sqrtPriceX96` at `tick`: `TickMath.getSqrtPriceAtTick`.
pub(crate) fn sqrt_price_x96_at_tick(tick: i32) -> BigUint {
    assert!(
        (MIN_TICK..=MAX_TICK).contains(&tick),
        "tick {tick} is out of range"
    );
    let magnitude = tick.unsigned_abs();
    let mut price = match magnitude & 1 {
        0 => BigUint::one() << 128,
        _ => BigUint::from(0xfffcb933bd6fad37aa2d162d1a594001_u128),
    };
    for (bit, ratio) in BIT_RATIOS.iter().enumerate() {
        if magnitude & (2 << bit) != 0 {
            price = (price * BigUint::from(*ratio)) >> 128;
        }
    }
    if tick > 0 {
        let max = (BigUint::one() << 256) - BigUint::one();
        price = max / price;
    }
    // Round up to 160 bits.
    let rounded: BigUint = (price + BigUint::from(u32::MAX)) >> 32_u32;
    debug_assert!(!rounded.is_zero());
    rounded
}

/// A `sqrtPriceX96` as a real square-root price.
pub(crate) fn sqrt_price(sqrt_price_x96: &BigUint) -> f64 {
    sqrt_price_x96.to_f64().expect("a BigUint converts to f64") / Q96
}

/// The `token0` the pool swaps over square-root prices `lower..upper` with
/// liquidity `liquidity`, in raw units: `L * (upper - lower) / (lower * upper)`.
pub(crate) fn amount0(liquidity: f64, lower: f64, upper: f64) -> f64 {
    if upper <= lower || liquidity <= 0.0 {
        return 0.0;
    }
    liquidity * (upper - lower) / (lower * upper)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    /// The bounds and centre `TickMath` documents.
    #[test]
    fn tick_math_matches_uniswap_at_its_bounds() {
        assert_eq!(
            sqrt_price_x96_at_tick(MIN_TICK),
            BigUint::from(4_295_128_739_u64)
        );
        assert_eq!(
            sqrt_price_x96_at_tick(MAX_TICK),
            BigUint::from_str("1461446703485210103287273052203988822378723970342").unwrap()
        );
        assert_eq!(sqrt_price_x96_at_tick(0), BigUint::one() << 96);
    }

    /// Ticks and prices from MON/USDC swaps on mainnet: each price lies in
    /// its tick, `sqrt(tick) <= price < sqrt(tick + 1)`.
    #[test]
    fn swap_prices_lie_within_their_ticks() {
        for (tick, price) in [
            (-323_216, "7597852916209116465207"),
            (-323_215, "7598344900091582088618"),
            (-323_213, "7599014279547910470961"),
            (-323_665, "7429184588763490156544"),
        ] {
            let price = BigUint::from_str(price).unwrap();
            assert!(sqrt_price_x96_at_tick(tick) <= price, "{tick}");
            assert!(price < sqrt_price_x96_at_tick(tick + 1), "{tick}");
        }
    }

    /// One tick is one basis point of price.
    #[test]
    fn a_tick_is_one_basis_point() {
        let lower = sqrt_price(&sqrt_price_x96_at_tick(-323_216));
        let upper = sqrt_price(&sqrt_price_x96_at_tick(-323_215));
        let ratio = (upper / lower).powi(2);
        assert!((ratio - 1.0001).abs() < 1e-12, "{ratio}");
    }

    #[test]
    fn amount0_is_the_token0_a_range_holds() {
        // L = 1e18 over sqrt prices 1..2 holds 1e18 * (1/1 - 1/2) = 5e17.
        assert_eq!(amount0(1e18, 1.0, 2.0), 5e17);
        assert_eq!(amount0(1e18, 2.0, 2.0), 0.0);
        assert_eq!(amount0(0.0, 1.0, 2.0), 0.0);
    }
}
