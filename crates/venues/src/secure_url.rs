//! The transport rule for the endpoints a live strategy sends orders through.
//!
//! A plain `http://` or `ws://` connection lets anyone on the path forge what
//! it returns: gas prices, receipts, nonces, Relay responses. Order entry
//! therefore takes only `https://` or `wss://`, except to a loopback host
//! (`127.0.0.0/8`, `::1`, `localhost`), where nothing sits on the path: a
//! local node, an SSH tunnel, or a test's mock server.
//!
//! The check runs once, when the URL is read at startup.

use reqwest::Url;
use std::net::IpAddr;

/// `Ok` when `url` is `https://` or `wss://`, or `http://` or `ws://` to a
/// loopback host. `name` is the setting it came from, for the error.
///
/// Errors name the scheme and host but never the whole URL: a provider's API
/// key often sits in its path or query.
pub fn require_secure_url(name: &str, url: &str) -> Result<(), String> {
    let parsed =
        Url::parse(url.trim()).map_err(|error| format!("{name} is not a valid URL: {error}"))?;
    let scheme = parsed.scheme();
    match scheme {
        "https" | "wss" => Ok(()),
        "http" | "ws" if is_loopback(&parsed) => Ok(()),
        "http" | "ws" => Err(format!(
            "{name} uses {scheme}:// to the non-loopback host {host}; anyone on the path could \
             forge its responses. Use {secure}://, or {scheme}:// only to a loopback host \
             (127.0.0.0/8, ::1, localhost)",
            host = parsed.host_str().unwrap_or(""),
            secure = if scheme == "http" { "https" } else { "wss" },
        )),
        _ => Err(format!(
            "{name} uses the unsupported scheme {scheme}://; use https:// or wss://"
        )),
    }
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_schemes_are_accepted_anywhere() {
        for url in [
            "https://rpc.example.com",
            "https://rpc.example.com:8443/v1/key",
            "wss://rpc.example.com/ws",
            "HTTPS://RPC.EXAMPLE.COM",
        ] {
            assert_eq!(require_secure_url("RPC_URL", url), Ok(()), "{url}");
        }
    }

    #[test]
    fn plain_schemes_are_accepted_only_to_loopback() {
        for url in [
            "http://127.0.0.1:8545",
            "http://127.1.2.3",
            "http://[::1]:8545/",
            "http://localhost:8545",
            "http://LOCALHOST",
            "ws://127.0.0.1:8546",
            "ws://localhost/ws",
        ] {
            assert_eq!(require_secure_url("RPC_URL", url), Ok(()), "{url}");
        }
    }

    #[test]
    fn plain_schemes_to_other_hosts_are_refused_without_echoing_the_url() {
        for url in [
            "http://rpc.example.com/v2/SECRETKEY",
            "http://10.0.0.5:8545/?key=SECRETKEY",
            "ws://rpc.example.com/SECRETKEY",
            "http://localhost.example.com/SECRETKEY",
            "http://[::2]/SECRETKEY",
            "http://0.0.0.0/SECRETKEY",
        ] {
            let error = require_secure_url("RPC_URL", url).unwrap_err();
            assert!(error.contains("RPC_URL"), "{error}");
            assert!(error.contains("non-loopback"), "{error}");
            assert!(!error.contains("SECRETKEY"), "{error}");
        }
    }

    #[test]
    fn other_schemes_and_garbage_are_refused() {
        for url in [
            "ftp://rpc.example.com",
            "file:///tmp/x",
            "rpc.example.com",
            "",
        ] {
            assert!(require_secure_url("RPC_URL", url).is_err(), "{url}");
        }
    }
}
