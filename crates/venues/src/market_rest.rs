//! What the market definition resolvers share: a JSON GET of a venue's public
//! API that keeps the venue's own error body, and the character rule every
//! instrument symbol follows.

/// GET `url` and parse its JSON body. A failed status reports the body,
/// where these venues say which symbol they refused. Some venues refuse a
/// request without a user agent, so this sends a generic one.
pub(crate) async fn get_json<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    venue: &str,
    url: &str,
) -> Result<T, String> {
    let response = http
        .get(url)
        .header(reqwest::header::USER_AGENT, "monte-market-data")
        .send()
        .await
        .map_err(|error| format!("{venue} request {url} failed: {error}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("{venue} request {url} failed: {error}"))?;
    if !status.is_success() {
        return Err(format!("{venue} request {url} failed: {status}: {body}"));
    }
    serde_json::from_str(&body).map_err(|error| format!("bad {venue} response from {url}: {error}"))
}

/// Whether `symbol` is a non-empty run of uppercase ASCII letters and digits,
/// which is all an instrument symbol may hold.
pub(crate) fn is_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// The part of an instrument ID after its first dot, or the whole ID if it
/// has none: `BTCUSDT` for `BINANCE.BTCUSDT`.
pub(crate) fn instrument_symbol(instrument: &str) -> &str {
    instrument
        .split_once('.')
        .map_or(instrument, |(_, symbol)| symbol)
}

/// Format `10^-decimals` as a plain decimal string (e.g. `0` -> `"1"`, `2` -> `"0.01"`).
pub(crate) fn decimal_step(venue: &str, decimals: u32) -> Result<String, String> {
    if decimals == 0 {
        return Ok("1".to_string());
    }
    if decimals > 18 {
        return Err(format!("{venue} precision {decimals} exceeds 18 decimals"));
    }
    let mut s = String::with_capacity(decimals as usize + 2);
    s.push_str("0.");
    for _ in 1..decimals {
        s.push('0');
    }
    s.push('1');
    Ok(s)
}

pub(crate) fn parse_positive_decimal(raw: &str) -> Option<f64> {
    let value: f64 = raw.trim().parse().ok()?;
    (value.is_finite() && value > 0.0).then_some(value)
}

pub(crate) fn normalize_optional_positive(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    parse_positive_decimal(trimmed).map(|_| trimmed.to_string())
}

/// One part of an instrument symbol, from a venue's spelling.
pub(crate) use crate::evm::market_definition::symbol_part;

/// Refuses two markets resolving to one instrument ID.
pub(crate) use crate::evm::market_definition::DistinctNames;
