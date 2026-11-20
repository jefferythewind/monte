//! What the centralized venues' market lookups share: a JSON GET that keeps
//! the venue's own error body, and the symbol check their naming rules use.

/// GET `url` and parse its JSON body. A failed status reports the body,
/// where these venues say which symbol they refused.
pub(crate) async fn get_json<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    venue: &str,
    url: &str,
) -> Result<T, String> {
    let response = http
        .get(url)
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
