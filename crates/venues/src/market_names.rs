//! Pieces the market definition resolvers share: the character rule every
//! instrument symbol follows, and a GET of a venue's public JSON API.

/// `value` uppercased, keeping only ASCII letters and digits: one part of an
/// instrument symbol. Refuses a value with none.
pub(crate) fn symbol_part(venue: &str, value: &str) -> Result<String, String> {
    let part: String = value
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_uppercase())
        .collect();
    if part.is_empty() {
        return Err(format!("{venue} name {value:?} has no letters or digits"));
    }
    Ok(part)
}

/// GET `url` and decode its JSON body. Some venues refuse a request without a
/// user agent, so this sends a generic one.
pub(crate) async fn get_json<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
    venue: &str,
) -> Result<T, String> {
    let response = http
        .get(url)
        .header(reqwest::header::USER_AGENT, "algo-mm-market-data")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| format!("{venue} request {url} failed: {error}"))?;
    response
        .json()
        .await
        .map_err(|error| format!("bad {venue} response from {url}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_symbol_part_is_uppercase_letters_and_digits() {
        assert_eq!(symbol_part("V", "weETH").unwrap(), "WEETH");
        assert_eq!(symbol_part("V", "BRK.B").unwrap(), "BRKB");
        assert_eq!(symbol_part("V", "1000PEPE").unwrap(), "1000PEPE");
        assert!(symbol_part("V", "/-").is_err());
    }
}
