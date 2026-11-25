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
use std::collections::HashSet;
use std::env;
use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};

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
    // A malformed list is an error even when this URL does not need it.
    let insecure_hosts = parse_insecure_hosts(insecure_hosts.unwrap_or(""))?;
    let parsed =
        Url::parse(url.trim()).map_err(|error| format!("{name} is not a valid URL: {error}"))?;
    let host = parsed.host_str().unwrap_or("");
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if is_loopback(host) => Ok(()),
        "http" if !host.is_empty() && insecure_hosts.contains(&normalize_host(host)) => {
            warn_once(&parsed.origin().ascii_serialization(), || {
                eprintln!(
                    "{name} uses plain http:// to {host}, allowed by {INSECURE_RPC_HOSTS}; \
                     anyone on the path to it could forge its responses"
                );
            });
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

/// A host as compared: an IP in canonical form (an IPv6 one without
/// brackets), else lowercase without a trailing dot.
fn normalize_host(host: &str) -> String {
    let host = bare(host.trim());
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.to_string(),
        Err(_) => host.trim_end_matches('.').to_ascii_lowercase(),
    }
}

/// The `INSECURE_RPC_HOSTS` entries, normalized. Exact hosts only: no
/// wildcards or ranges, and an entry with a port is refused rather than
/// silently never matching.
fn parse_insecure_hosts(list: &str) -> Result<Vec<String>, String> {
    let mut hosts = Vec::new();
    for entry in list
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        let bracketed_with_port = entry.starts_with('[') && !entry.ends_with(']');
        let is_ip = bare(entry).parse::<IpAddr>().is_ok();
        if bracketed_with_port || (!is_ip && entry.contains(':')) {
            return Err(format!(
                "{INSECURE_RPC_HOSTS} entry {entry} has a port; list the host only, without :port"
            ));
        }
        if entry.contains(['/', '*', ' ']) {
            return Err(format!(
                "{INSECURE_RPC_HOSTS} entry {entry} is not a host; list exact hostnames or IPs, \
                 comma-separated"
            ));
        }
        hosts.push(normalize_host(entry));
    }
    Ok(hosts)
}

/// Runs `warn` the first time `key` is seen in this process: the same URL is
/// checked by each client built from it.
fn warn_once(key: &str, warn: impl FnOnce()) {
    static WARNED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let mut warned = WARNED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if warned.insert(key.to_owned()) {
        warn();
    }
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

    /// A port in an entry would never match a host, so it is refused, even
    /// when the URL itself does not need the list.
    #[test]
    fn insecure_rpc_hosts_entries_with_a_port_are_refused() {
        for list in [
            "10.0.0.5:8545",
            "node.internal:8545",
            "[fd00::1]:8545",
            "a,b:1",
        ] {
            for url in ["http://10.0.0.5:8545", "https://rpc.example.com"] {
                let error = require_secure_url_allowing("RPC_URL", url, Some(list)).unwrap_err();
                assert!(error.contains("without :port"), "{list}: {error}");
            }
        }
        for list in ["10.0.0.0/8", "*.internal"] {
            let error =
                require_secure_url_allowing("RPC_URL", "http://10.0.0.5", Some(list)).unwrap_err();
            assert!(error.contains("not a host"), "{list}: {error}");
        }
    }

    #[test]
    fn warn_once_runs_once_per_key() {
        let mut count = 0;
        for _ in 0..3 {
            warn_once("http://warn-once-test", || count += 1);
        }
        warn_once("http://warn-once-other", || count += 1);
        assert_eq!(count, 2);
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
        // Entries and hosts are compared normalized.
        let normalized = Some("Node.Internal., FD00:0:0::1");
        for url in [
            "http://node.internal",
            "http://node.internal.",
            "http://[fd00::1]",
        ] {
            assert_eq!(
                require_secure_url_allowing("RPC_URL", url, normalized),
                Ok(()),
                "{url}"
            );
        }
        assert!(require_secure_url_allowing("RPC_URL", "http://10.0.0.5", Some(" , ")).is_err());
    }
}
