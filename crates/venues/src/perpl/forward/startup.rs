//! Startup in forwarded mode: the API's view of the account's open orders,
//! and cancelling them through the forwarder before the strategy trades.

use super::signing::{ApiKey, request_nonce};
use super::{ForwardReport, ForwardedOrder, OrderForwarder, PerplApiConfig};
use crate::perpl::{PerplCall, Result, error};
use crate::resting_at_startup::{RestingAtStartup, RestingOrders};
use serde_json::Value;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const REST_TIMEOUT: Duration = Duration::from_secs(15);
/// How long startup waits for the API to report each cancel.
const CANCEL_WAIT: Duration = Duration::from_secs(15);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// The first request ID a run uses: above the account's last forwarded one,
/// and the time in milliseconds, so a restart never repeats one.
pub(crate) fn first_request_id(last_forwarded: u64) -> u64 {
    now_ms().max(last_forwarded + 1)
}

/// A signed GET of `target` (`/v1/trading/orders`) on the REST API.
pub(crate) fn rest_get(config: &PerplApiConfig, target: &str) -> Result<Value> {
    let key = ApiKey::new(&config.api_key, &config.api_secret_hex).map_err(error)?;
    let nonce = request_nonce().map_err(error)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(REST_TIMEOUT)
        .build()
        .map_err(|e| error(format!("Perpl REST client: {e}")))?;
    let url = format!("{}{target}", config.api_url.trim_end_matches('/'));
    let mut request = client.get(&url).header("User-Agent", "monte");
    for (name, value) in key.rest_headers(config.chain_id, "GET", target, b"", now_ms(), &nonce) {
        request = request.header(name, value);
    }
    let response = request
        .send()
        .map_err(|e| error(format!("Perpl GET {target}: {}", e.without_url())))?;
    let status = response.status();
    let text = response
        .text()
        .map_err(|e| error(format!("Perpl GET {target}: {}", e.without_url())))?;
    if !status.is_success() {
        return Err(error(format!(
            "Perpl GET {target} answered {status}: {text}"
        )));
    }
    serde_json::from_str(&text).map_err(|e| error(format!("Perpl GET {target}: {e}: {text}")))
}

/// One order the API lists as open for the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenOrder {
    pub oid: u64,
    pub market: u64,
}

/// The account's open orders, from the API's snapshot (`mt` 23).
pub(crate) fn open_orders(config: &PerplApiConfig, account: u64) -> Result<Vec<OpenOrder>> {
    parse_open_orders(&rest_get(config, "/v1/trading/orders")?, account)
}

pub(crate) fn parse_open_orders(snapshot: &Value, account: u64) -> Result<Vec<OpenOrder>> {
    snapshot["d"]
        .as_array()
        .ok_or_else(|| error("Perpl open orders snapshot has no list"))?
        .iter()
        .filter(|order| order["acc"].as_u64().is_none_or(|acc| acc == account))
        .map(|order| {
            Ok(OpenOrder {
                oid: order["oid"]
                    .as_u64()
                    .ok_or_else(|| error("Perpl open order has no oid"))?,
                market: order["mkt"]
                    .as_u64()
                    .ok_or_else(|| error("Perpl open order has no market"))?,
            })
        })
        .collect()
}

/// The account's open orders at startup or during a fatal sweep, cancelled
/// through the forwarder. When `strict_other_markets` is true (at startup),
/// an order on another perpetual is reported so startup still refuses after
/// cancelling this perpetual; when false (fatal sweep), orders on other
/// perpetuals are ignored so the sweep never aborts before cancelling our own.
pub(crate) struct RestingForwardedOrders<'a> {
    pub api: &'a PerplApiConfig,
    pub forwarder: &'a mut dyn OrderForwarder,
    pub account: u64,
    pub perp_id: u64,
    pub leverage_hdths: u128,
    pub ttl_blocks: u64,
    /// The next request ID, which the venue continues from.
    pub next_rq: &'a mut u64,
    pub strict_other_markets: bool,
}

impl RestingAtStartup for RestingForwardedOrders<'_> {
    type Order = OpenOrder;

    fn resting_orders(&mut self) -> Result<RestingOrders<OpenOrder>> {
        let orders = open_orders(self.api, self.account)?;
        Ok(partition_open_orders(
            orders,
            self.account,
            self.perp_id,
            self.strict_other_markets,
        ))
    }

    fn cancel(&mut self, orders: &[OpenOrder]) -> Result<()> {
        let mut waiting: Vec<(u64, u64)> = Vec::new();
        for order in orders {
            let rq = *self.next_rq;
            *self.next_rq += 1;
            let request = ForwardedOrder::new(
                &PerplCall::Cancel { order_id: 0 },
                rq,
                self.perp_id,
                self.account,
                Some(order.oid),
                self.leverage_hdths,
                self.forwarder.head_block() + self.ttl_blocks,
            );
            self.forwarder.send(request)?;
            waiting.push((rq, order.oid));
        }
        let deadline = Instant::now() + CANCEL_WAIT;
        while !waiting.is_empty() && Instant::now() < deadline {
            for report in self.forwarder.take_reports() {
                if let ForwardReport::Order {
                    rq, oid, status, ..
                } = report
                {
                    // The cancel answered: it failed (its own request), or
                    // the order it names ended.
                    waiting.retain(|&(cancel_rq, target)| {
                        !(rq == cancel_rq || (oid == target && (4..=7).contains(&status)))
                    });
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // What is left shows on the next read of the open orders.
        Ok(())
    }
}

pub(crate) fn partition_open_orders(
    orders: Vec<OpenOrder>,
    account: u64,
    perp_id: u64,
    strict_other_markets: bool,
) -> RestingOrders<OpenOrder> {
    let mut own = Vec::new();
    let mut other_market = None;
    for order in orders {
        if order.market != perp_id {
            if strict_other_markets && other_market.is_none() {
                other_market = Some(error(format!(
                    "Perpl account {account} rests API order {} on perpetual {}, not this \
                     strategy's {perp_id}; one account trades one strategy",
                    order.oid, order.market
                )));
            }
            continue;
        }
        own.push(order);
    }
    RestingOrders::with_other_market(own, other_market)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_open_orders_reports_other_perp_in_strict_mode_and_filters_in_sweep_mode() {
        let orders = vec![
            OpenOrder { oid: 11, market: 1 },
            OpenOrder { oid: 22, market: 10 },
        ];
        let strict = partition_open_orders(orders.clone(), 8100, 1, true);
        assert_eq!(strict.own, [OpenOrder { oid: 11, market: 1 }]);
        let foreign = strict.other_market.expect("strict mode reports other perp");
        assert!(foreign.message().contains("on perpetual 10"), "{foreign:?}");

        let sweep = partition_open_orders(orders, 8100, 1, false);
        assert_eq!(sweep.own, [OpenOrder { oid: 11, market: 1 }]);
        assert!(sweep.other_market.is_none());
    }
}
