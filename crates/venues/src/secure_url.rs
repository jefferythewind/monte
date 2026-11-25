//! The transport rule for the endpoints a live strategy sends orders through:
//! the JSON-RPC endpoint (`RPC_URL`) and Kuru's Relay (`KURU_RELAY_URL`).
//!
//! A plain `http://` connection lets anyone on the path forge what it returns:
//! gas prices, receipts, nonces, Relay responses. So these take `https://`,
//! and `http://` only to:
//!
//! - a loopback host (`127.0.0.0/8`, `::1`, `localhost`), where nothing sits
//!   on the path: a local node, an SSH tunnel, a test's mock server; or
//! - a host named in `INSECURE_RPC_HOSTS`, a comma-separated list of exact
//!   hostnames or IPs in the `--secrets-env` file, for a node on a private
//!   network the operator vouches for. Private ranges are never allowed
//!   wholesale.
//!
//! Both endpoints are plain HTTP POSTs, so `ws://` and `wss://` are refused.
//!
//! The check runs once, when the URL is read or a client is built, at
//! startup.

use reqwest::Url;
use std::env;
use std::net::IpAddr;

/// The `--secrets-env` variable listing hosts allowed over plain `http://`.
pub const INSECURE_RPC_HOSTS: &str = "INSECURE_RPC_HOSTS";

/// `Ok` when `url` may carry order entry (see the module docs), reading the
/// opt-in list from `INSECURE_RPC_HOSTS`. `name` is the setting the URL came
/// from, for the error.
///
/// Errors name the scheme and host but never the whole URL: a provider's API
/// key often sits in its path or query.
pub fn require_secure_url(name: &str, url: &str) -> Result<(), String> {
    let insecure_hosts = env::var(INSECURE_RPC_HOSTS).ok();
    require_secure_url_allowing(name, url, insecure_hosts.as_deref())
}

/// [`require_secure_url`] with the `INSECURE_RPC_HOSTS` value given.
pub fn require_secure_url_allowing(
    name: &str,
    url: &str,
    insecure_hosts: Option<&str>,
) -> Result<(), String> {
    let parsed =
        Url::parse(url.trim()).map_err(|error| format!("{name} is not a valid URL: {error}"))?;
    let host = parsed.host_str().unwrap_or("");
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if is_loopback(host) => Ok(()),
        "http" if is_listed(host, insecure_hosts) => {
            eprintln!(
                "{name} uses plain http:// to {host}, allowed by {INSECURE_RPC_HOSTS}; \
                 anyone on the path to it could forge its responses"
            );
            Ok(())
        }
        "http" => Err(format!(
            "{name} uses http:// to the non-loopback host {host}; anyone on the path could \
             forge its responses. Use https://, or http:// only to a loopback host \
             (127.0.0.0/8, ::1, localhost). For a node on a private network you trust, \
             list its exact host in {INSECURE_RPC_HOSTS} (comma-separated) in the \
             --secrets-env file"
        )),
        scheme => Err(format!(
            "{name} uses the unsupported scheme {scheme}://; it is sent HTTP POSTs, so use \
             https://"
        )),
    }
}

fn bare(host: &str) -> &str {
    host.trim_start_matches('[').trim_end_matches(']')
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || bare(host)
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Exact, case-insensitive host matches; an IPv6 entry may have brackets or
/// not. No wildcards or ranges.
fn is_listed(host: &str, insecure_hosts: Option<&str>) -> bool {
    !host.is_empty()
        && insecure_hosts.is_some_and(|list| {
            list.split(',')
                .map(|entry| bare(entry.trim()))
                .any(|entry| !entry.is_empty() && entry.eq_ignore_ascii_case(bare(host)))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(url: &str) -> Result<(), String> {
        require_secure_url_allowing("RPC_URL", url, None)
    }

    #[test]
    fn https_is_accepted_anywhere() {
        for url in [
            "https://rpc.example.com",
            "https://rpc.example.com:8443/v1/key",
            "HTTPS://RPC.EXAMPLE.COM",
        ] {
            assert_eq!(check(url), Ok(()), "{url}");
        }
    }

    #[test]
    fn http_is_accepted_only_to_loopback() {
        for url in [
            "http://127.0.0.1:8545",
            "http://127.1.2.3",
            "http://[::1]:8545/",
            "http://localhost:8545",
            "http://LOCALHOST",
        ] {
            assert_eq!(check(url), Ok(()), "{url}");
        }
    }

    #[test]
    fn http_to_other_hosts_is_refused_without_echoing_the_url() {
        for url in [
            "http://rpc.example.com/v2/SECRETKEY",
            "http://10.0.0.5:8545/?key=SECRETKEY",
            "http://192.168.1.10/SECRETKEY",
            "http://localhost.example.com/SECRETKEY",
            "http://[::2]/SECRETKEY",
            "http://0.0.0.0/SECRETKEY",
        ] {
            let error = check(url).unwrap_err();
            assert!(error.contains("RPC_URL"), "{error}");
            assert!(error.contains("non-loopback"), "{error}");
            assert!(error.contains(INSECURE_RPC_HOSTS), "{error}");
            assert!(!error.contains("SECRETKEY"), "{error}");
        }
    }

    /// Both endpoints are HTTP POSTs through reqwest, which cannot speak
    /// websocket, so a ws URL is refused even to loopback.
    #[test]
    fn websocket_schemes_are_refused() {
        for url in [
            "wss://rpc.example.com/ws",
            "ws://rpc.example.com/ws",
            "ws://127.0.0.1:8546",
        ] {
            let error = check(url).unwrap_err();
            assert!(error.contains("unsupported scheme"), "{error}");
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
            assert!(check(url).is_err(), "{url}");
        }
    }

    #[test]
    fn insecure_rpc_hosts_allows_exactly_the_listed_hosts() {
        let list = Some(" node.internal, 10.0.0.5 ,[fd00::1]");
        let allowing = |url| require_secure_url_allowing("RPC_URL", url, list);
        for url in [
            "http://node.internal:8545",
            "http://NODE.INTERNAL/",
            "http://10.0.0.5:8545",
            "http://[fd00::1]:8545",
        ] {
            assert_eq!(allowing(url), Ok(()), "{url}");
        }
        for url in [
            "http://10.0.0.6:8545",
            "http://other.internal",
            "http://node.internal.example.com",
            "http://internal",
            "ws://node.internal",
        ] {
            assert!(allowing(url).is_err(), "{url}");
        }
        assert!(require_secure_url_allowing("RPC_URL", "http://10.0.0.5", Some("")).is_err());
        assert!(require_secure_url_allowing("RPC_URL", "http://10.0.0.5", Some(" , ")).is_err());
    }
}
