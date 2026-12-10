//! The strategy's decimal prices and sizes in a venue's integer units, written
//! exactly or not at all.

/// `value` scaled by `10^decimals`, refusing anything that does not land on
/// an integer: rounding an order silently would trade a size or price the
/// strategy did not ask for.
pub(crate) fn to_raw(value: f64, decimals: u32) -> Result<u128, String> {
    if !value.is_finite() || value < 0.0 {
        return Err("must be a finite, non-negative number".to_owned());
    }
    let scaled = value * 10f64.powi(decimals as i32);
    // Past 2^53 an f64 cannot tell neighbouring integers apart.
    if scaled >= (1u64 << 53) as f64 {
        return Err("is too large to write exactly".to_owned());
    }
    let raw = scaled.round();
    // Scaling a decimal costs at most a few units in the last place.
    if (scaled - raw).abs() > scaled * 4.0 * f64::EPSILON {
        return Err(format!("has more than {decimals} decimal places"));
    }
    Ok(raw as u128)
}

/// `raw / 10^decimals` as a plain decimal string without trailing zeros.
pub(crate) fn decimal_text(raw: u128, decimals: u32) -> String {
    let scale = 10u128.pow(decimals);
    let whole = raw / scale;
    let fraction = raw % scale;
    if fraction == 0 {
        return whole.to_string();
    }
    let digits = format!("{fraction:0width$}", width = decimals as usize);
    format!("{whole}.{}", digits.trim_end_matches('0'))
}

/// Format an arbitrary-precision `BigUint` scaled by `10^-decimals` with no
/// trailing fractional zeros.
pub(crate) fn format_biguint_decimal(raw: num_bigint::BigUint, decimals: u32) -> String {
    let digits = raw.to_string();
    if decimals == 0 {
        return digits;
    }
    let digits = format!("{digits:0>width$}", width = decimals as usize + 1);
    let split = digits.len() - decimals as usize;
    let fraction = digits[split..].trim_end_matches('0');
    if fraction.is_empty() {
        digits[..split].into()
    } else {
        format!("{}.{fraction}", &digits[..split])
    }
}

/// Exact positive decimal grid step (`scaled * 10^-decimals`), used by CEX
/// adapters to validate and format prices/sizes without floating-point noise.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DecimalStep {
    value: f64,
    decimals: u32,
    scaled: u128,
}

impl DecimalStep {
    pub(crate) fn parse(text: &str, venue: &str, label: &str) -> Result<Self, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            return Err(format!("invalid {venue} {label} {text:?}"));
        }
        let (whole, frac) = match trimmed.split_once('.') {
            Some((w, f)) => (w, f.trim_end_matches('0')),
            None => (trimmed, ""),
        };
        if whole.is_empty()
            || !whole.bytes().all(|b| b.is_ascii_digit())
            || !frac.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!("invalid {venue} {label} {text:?}"));
        }
        let decimals = u32::try_from(frac.len())
            .ok()
            .filter(|&d| d <= 38)
            .ok_or_else(|| format!("{venue} {label} {text:?} has too many decimals"))?;
        let combined = format!("{whole}{frac}");
        let scaled = combined
            .parse::<u128>()
            .map_err(|_| format!("{venue} {label} {text:?} overflows"))?;
        if scaled == 0 {
            return Err(format!("{venue} {label} {text:?} must be positive"));
        }
        let value = trimmed
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or_else(|| format!("invalid {venue} {label} {text:?}"))?;
        Ok(Self {
            value,
            decimals,
            scaled,
        })
    }

    pub(crate) fn value(&self) -> f64 {
        self.value
    }

    pub(crate) fn decimals(&self) -> u32 {
        self.decimals
    }

    pub(crate) fn scaled(&self) -> u128 {
        self.scaled
    }

    /// Format `count` multiples of this step without trailing zeros or
    /// scientific notation.
    pub(crate) fn format_units(&self, count: u64) -> String {
        let raw = u128::from(count) * self.scaled;
        decimal_text(raw, self.decimals)
    }

    /// Validate and quantize a positive `f64` onto this grid, returning
    /// `(steps, formatted_str)`.
    pub(crate) fn quantize_positive(
        &self,
        value: f64,
        label: &str,
    ) -> Result<(u64, String), String> {
        if !value.is_finite() || value <= 0.0 {
            return Err(format!("{label} must be finite and positive"));
        }
        let raw = to_raw(value, self.decimals).map_err(|error| format!("{label} {error}"))?;
        if raw == 0 || !raw.is_multiple_of(self.scaled) {
            return Err(format!(
                "{label} {value} is not a multiple of step {}",
                self.value
            ));
        }
        let steps = u64::try_from(raw / self.scaled)
            .map_err(|_| format!("{label} {value} is too large"))?;
        Ok((steps, decimal_text(raw, self.decimals)))
    }

    /// Format a positive `f64` on this grid, refusing anything off-grid or
    /// non-positive.
    pub(crate) fn format_positive(&self, value: f64, label: &str) -> Result<String, String> {
        self.quantize_positive(value, label).map(|(_, text)| text)
    }

    /// Parse a wire decimal string into `(numerator, denominator)` where the
    /// exact count of this step is `numerator / denominator`.
    fn parse_ratio(&self, text: &str) -> Result<(u128, u128), String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok((0, 1));
        }
        let (int_part, frac_part) = match trimmed.split_once('.') {
            Some((i, f)) => (i, f.trim_end_matches('0')),
            None => (trimmed, ""),
        };
        let frac_len = u32::try_from(frac_part.len())
            .map_err(|_| format!("too many decimals in {text:?}"))?;
        let digits = format!("{int_part}{frac_part}");
        let raw = digits
            .parse::<u128>()
            .map_err(|_| format!("not a non-negative decimal: {text:?}"))?;
        if frac_len <= self.decimals {
            let factor = 10u128
                .checked_pow(self.decimals - frac_len)
                .ok_or("decimal overflow")?;
            Ok((
                raw.checked_mul(factor).ok_or("decimal overflow")?,
                self.scaled,
            ))
        } else {
            let factor = 10u128
                .checked_pow(frac_len - self.decimals)
                .ok_or("decimal overflow")?;
            Ok((
                raw,
                self.scaled.checked_mul(factor).ok_or("decimal overflow")?,
            ))
        }
    }

    /// Parse a wire decimal string into an exact count of this step.
    pub(crate) fn parse_units(&self, text: &str) -> Result<u64, String> {
        let (lhs, rhs) = self.parse_ratio(text)?;
        if lhs % rhs != 0 {
            return Err(format!("{text:?} is not a multiple of step {}", self.value));
        }
        u64::try_from(lhs / rhs).map_err(|_| format!("{text:?} overflows u64 steps"))
    }

    /// Parse a wire decimal string into `ceil(value / step)` using exact
    /// integer arithmetic (avoids `f64` rounding `0.00001 / 1e-8 = 1000.0000000000001`
    /// up to `1001`).
    pub(crate) fn parse_units_ceil(&self, text: &str) -> Result<u64, String> {
        let (lhs, rhs) = self.parse_ratio(text)?;
        if lhs == 0 {
            return Ok(0);
        }
        let quot = lhs / rhs;
        let ceil = if lhs % rhs == 0 {
            quot
        } else {
            quot.checked_add(1).ok_or("decimal overflow")?
        };
        u64::try_from(ceil).map_err(|_| format!("{text:?} overflows u64 steps"))
    }

    /// Parse a signed wire decimal string into signed steps.
    pub(crate) fn parse_signed_units(&self, text: &str) -> Result<i128, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed == "0" {
            return Ok(0);
        }
        if let Some(rest) = trimmed.strip_prefix('-') {
            let mag = self.parse_units(rest)?;
            Ok(-i128::from(mag))
        } else {
            let mag = self.parse_units(trimmed.trim_start_matches('+'))?;
            Ok(i128::from(mag))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_step_parse_units_ceil_avoids_float_overshoot() {
        let step = DecimalStep::parse("0.00000001", "test", "step").unwrap();
        assert_eq!(step.parse_units_ceil("0.00001").unwrap(), 1000);
        assert_eq!(step.parse_units_ceil("0.000010001").unwrap(), 1001);
        assert_eq!(step.parse_units_ceil("0").unwrap(), 0);
    }

    #[test]
    fn decimal_step_quantize_and_format() {
        let step = DecimalStep::parse("0.05", "test", "tick").unwrap();
        assert_eq!(step.quantize_positive(1.25, "price").unwrap(), (25, "1.25".to_owned()));
        assert!(step.quantize_positive(1.23, "price").is_err());
        assert_eq!(step.format_units(20), "1");
    }
}
