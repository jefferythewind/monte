//! Lighter's integer prices and sizes for one market: a price is a whole
//! number of `10^-price_decimals`, a size of `10^-size_decimals`, as the
//! market definition (`orderBooks`) gives them. The venue's text amounts
//! (`"250.0"`, `"0.00981"`) are read exactly, not through floating point.

use super::MarketDefinition;

/// The largest base amount a transaction carries (`MaxOrderBaseAmount`).
const MAX_BASE_AMOUNT: u64 = (1 << 48) - 1;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MarketUnits {
    pub(crate) market_index: i64,
    /// The market's symbol as the venue spells it, e.g. `MON`.
    pub(crate) symbol: String,
    size_decimals: u32,
    price_decimals: u32,
    /// The least size an order may be, in size units; 0 for none.
    pub(crate) min_base: u64,
    /// The least an order may be worth, in USDC; 0 for none.
    pub(crate) min_quote: f64,
}

impl MarketUnits {
    pub(crate) fn new(definition: &MarketDefinition) -> Result<Self, String> {
        let mut units = Self {
            market_index: definition.market_index,
            symbol: definition.venue_symbol.clone(),
            size_decimals: definition.size_decimals,
            price_decimals: definition.price_decimals,
            min_base: 0,
            min_quote: 0.0,
        };
        if let Some(text) = &definition.min_base_amount {
            units.min_base = units.reported_quantity(text)?;
        }
        if let Some(text) = &definition.min_quote_amount {
            units.min_quote = text
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite() && *value >= 0.0)
                .ok_or_else(|| format!("Lighter min_quote_amount {text} is not a number"))?;
        }
        Ok(units)
    }

    pub(crate) fn price_tick(&self) -> f64 {
        10f64.powi(-(self.price_decimals as i32))
    }

    pub(crate) fn size_step(&self) -> f64 {
        10f64.powi(-(self.size_decimals as i32))
    }

    /// Size units per unit of base.
    pub(crate) fn size_units(&self) -> f64 {
        10f64.powi(self.size_decimals as i32)
    }

    /// The strategy's tick must be a whole number of the venue's.
    pub(crate) fn check_tick_size(&self, tick_size: f64) -> Result<(), String> {
        let ticks = tick_size / self.price_tick();
        if !(tick_size > 0.0) || ticks < 0.5 || (ticks - ticks.round()).abs() > 1e-6 {
            return Err(format!(
                "tick_size {tick_size} is not a whole number of Lighter {}'s price tick {}",
                self.symbol,
                self.price_tick()
            ));
        }
        Ok(())
    }

    /// `price` in price units. A price off the grid is refused rather than
    /// rounded, since the strategy rounds its prices to its tick.
    pub(crate) fn price(&self, price: f64) -> Result<u32, String> {
        let units = price / self.price_tick();
        let whole = units.round();
        if !price.is_finite() || whole < 1.0 || whole > f64::from(u32::MAX) {
            return Err(format!("price {price} is out of Lighter's range"));
        }
        if (units - whole).abs() > 1e-6 * whole.max(1.0) {
            return Err(format!(
                "price {price} is off Lighter {}'s tick {}",
                self.symbol,
                self.price_tick()
            ));
        }
        Ok(whole as u32)
    }

    /// `quantity` in size units, refused when off the grid or out of range.
    pub(crate) fn quantity(&self, quantity: f64) -> Result<u64, String> {
        let units = quantity * self.size_units();
        let whole = units.round();
        if !quantity.is_finite() || whole < 1.0 || whole > MAX_BASE_AMOUNT as f64 {
            return Err(format!("size {quantity} is out of Lighter's range"));
        }
        if (units - whole).abs() > 1e-6 * whole.max(1.0) {
            return Err(format!(
                "size {quantity} is off Lighter {}'s size step {}",
                self.symbol,
                self.size_step()
            ));
        }
        Ok(whole as u64)
    }

    pub(crate) fn price_value(&self, units: u32) -> f64 {
        f64::from(units) / 10f64.powi(self.price_decimals as i32)
    }

    pub(crate) fn quantity_value(&self, units: u64) -> f64 {
        units as f64 / self.size_units()
    }

    /// A venue size, `"250.0"`, in size units.
    pub(crate) fn reported_quantity(&self, text: &str) -> Result<u64, String> {
        let signed = self.reported_signed_quantity(text)?;
        u64::try_from(signed).map_err(|_| format!("Lighter size {text} is negative"))
    }

    /// A signed venue size, `"-12.5"`, in size units.
    pub(crate) fn reported_signed_quantity(&self, text: &str) -> Result<i128, String> {
        decimal_units(text, self.size_decimals)
            .ok_or_else(|| format!("Lighter size {text} is not a size of {}", self.symbol))
    }

    pub(crate) fn signed_quantity_text(&self, units: i128) -> String {
        let scale = 10i128.pow(self.size_decimals);
        let sign = if units < 0 { "-" } else { "" };
        let magnitude = units.unsigned_abs();
        let scale = scale as u128;
        if self.size_decimals == 0 {
            return format!("{sign}{magnitude}");
        }
        format!(
            "{sign}{}.{:0width$}",
            magnitude / scale,
            magnitude % scale,
            width = self.size_decimals as usize
        )
    }
}

/// `text`, a decimal, as a whole number of `10^-decimals`; `None` if it is
/// not one, such as a digit past `decimals` that is not zero.
fn decimal_units(text: &str, decimals: u32) -> Option<i128> {
    let text = text.trim();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let all_digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if !all_digits(whole) || !all_digits(fraction) {
        return None;
    }
    let kept = fraction.len().min(decimals as usize);
    if fraction[kept..].bytes().any(|byte| byte != b'0') {
        return None;
    }
    let mut value: i128 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    for _ in 0..decimals {
        value = value.checked_mul(10)?;
    }
    if kept > 0 {
        let fraction_value: i128 = fraction[..kept].parse().ok()?;
        let scale = 10i128.checked_pow(decimals - kept as u32)?;
        value = value.checked_add(fraction_value.checked_mul(scale)?)?;
    }
    Some(if negative { -value } else { value })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::MarketKind;
    use super::*;

    /// The MON perp as `orderBooks` describes it.
    pub(crate) fn mon() -> MarketDefinition {
        MarketDefinition {
            schema_version: 2,
            instrument: "LIGHTER.MONUSDCP".to_owned(),
            market_index: 91,
            kind: MarketKind::Perp,
            venue_symbol: "MON".to_owned(),
            base: "MON".to_owned(),
            quote: "USDC".to_owned(),
            size_decimals: 1,
            price_decimals: 5,
            min_base_amount: Some("250.0".to_owned()),
            min_quote_amount: Some("10.000000".to_owned()),
        }
    }

    #[test]
    fn prices_and_sizes_are_whole_units() {
        let units = MarketUnits::new(&mon()).unwrap();
        assert_eq!(units.price(0.00981).unwrap(), 981);
        assert_eq!(units.quantity(2500.0).unwrap(), 25_000);
        assert_eq!(units.quantity(0.1).unwrap(), 1);
        assert_eq!(units.min_base, 2500);
        assert_eq!(units.min_quote, 10.0);
        assert!(
            units
                .price(0.009815)
                .unwrap_err()
                .contains("off Lighter MON's tick")
        );
        assert!(units.quantity(0.05).is_err());
        assert!(units.quantity(250.05).unwrap_err().contains("size step"));
        assert!(units.price(0.0).is_err());
        assert_eq!(units.price_value(981), 0.00981);
        assert_eq!(units.quantity_value(25_000), 2500.0);
    }

    #[test]
    fn venue_amounts_are_read_exactly() {
        let units = MarketUnits::new(&mon()).unwrap();
        assert_eq!(units.reported_quantity("250.0").unwrap(), 2500);
        assert_eq!(units.reported_quantity("250").unwrap(), 2500);
        assert_eq!(units.reported_quantity("0.10000").unwrap(), 1);
        assert_eq!(units.reported_signed_quantity("-12.5").unwrap(), -125);
        assert!(units.reported_quantity("0.05").is_err());
        assert!(units.reported_quantity("-1").is_err());
        assert!(units.reported_quantity("abc").is_err());
        assert_eq!(units.signed_quantity_text(-125), "-12.5");
        assert_eq!(units.signed_quantity_text(30), "3.0");
    }

    #[test]
    fn the_strategy_tick_is_a_whole_number_of_venue_ticks() {
        let units = MarketUnits::new(&mon()).unwrap();
        units.check_tick_size(0.00001).unwrap();
        units.check_tick_size(0.00002).unwrap();
        assert!(units.check_tick_size(0.000001).is_err());
        assert!(units.check_tick_size(0.000015).is_err());
        assert!(units.check_tick_size(0.0).is_err());
    }
}
