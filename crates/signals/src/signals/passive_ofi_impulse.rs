//! `PassiveOFIImpulse` signal.
//!
//! Packet-level impulse measuring passive (non-trade) order flow imbalance near
//! the touch, designed to compose with `EMA`, `Accumulator`, `Aggregate`, and
//! `EOPSignalSampler`.
//!
//! Parameters:
//! - `instrument`: feed instrument to observe.
//! - `band_bps`: non-negative width in basis points around the pre-update
//!   midpoint (default `15.0`). `0.0` selects canonical BBO mode
//!   (Cont–Kukanov–Stoikov 2014); positive values sum signed level quantity
//!   changes for all levels within `±band_bps` of the pre-update midpoint.
//! - `unit`: `"notional"` (default, `Δq * p`), `"base"` (`Δq`), or
//!   `"normalized"` (`ΔOFI_notional / prev_band_depth_notional`, dimensionless).
//! - `component`: `"net"` (default, adds + cancels), `"add"` (passive adds
//!   only), or `"cancel"` (passive removals/cancels only).
//! - `passive_only`: boolean (default `true`). When `true`, excludes
//!   trade-induced book removals so passive OFI does not double-count
//!   aggressive trade flow.

use algo_mm_config::SignalConfig;
use algo_mm_core::{InstrumentId, Side, SignalId};
use algo_mm_feed::{Feed, FeedBookUpdate, FeedMultiLevelBookUpdate, FeedTradeUpdate};

use crate::{
    BuildError, MutableSignalState, Signal, SignalContext, SignalUpdate, SignalValue,
    optional_bool_param, optional_f64_param, required_id, required_string_param,
};

const DEFAULT_BAND_BPS: f64 = 15.0;
const EXTRA_RETAIN_BPS: f64 = 50.0;
const BBO_PRICE_EPS_REL: f64 = 1e-9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OfiUnit {
    Notional,
    Base,
    Normalized,
}

impl OfiUnit {
    fn parse(config: &SignalConfig) -> Result<Self, BuildError> {
        let Some(raw) = config.params.get("unit") else {
            return Ok(Self::Notional);
        };
        let Some(s) = raw.as_str() else {
            return Err(BuildError::InvalidField {
                signal: config.id.clone(),
                field: "unit".to_owned(),
                message: "must be a string".to_owned(),
            });
        };
        match s {
            "notional" => Ok(Self::Notional),
            "base" => Ok(Self::Base),
            "normalized" => Ok(Self::Normalized),
            other => Err(BuildError::InvalidField {
                signal: config.id.clone(),
                field: "unit".to_owned(),
                message: format!("must be notional, base, or normalized, got {other}"),
            }),
        }
    }

    fn price_weight(self, price: f64) -> f64 {
        match self {
            Self::Base => 1.0,
            Self::Notional | Self::Normalized => price,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OfiComponent {
    Net,
    Add,
    Cancel,
}

impl OfiComponent {
    fn parse(config: &SignalConfig) -> Result<Self, BuildError> {
        let Some(raw) = config.params.get("component") else {
            return Ok(Self::Net);
        };
        let Some(s) = raw.as_str() else {
            return Err(BuildError::InvalidField {
                signal: config.id.clone(),
                field: "component".to_owned(),
                message: "must be a string".to_owned(),
            });
        };
        match s {
            "net" => Ok(Self::Net),
            "add" => Ok(Self::Add),
            "cancel" => Ok(Self::Cancel),
            other => Err(BuildError::InvalidField {
                signal: config.id.clone(),
                field: "component".to_owned(),
                message: format!("must be net, add, or cancel, got {other}"),
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct OfiDelta {
    add: f64,
    cancel: f64,
    prev_depth_notional: f64,
    new_depth_notional: f64,
}

impl OfiDelta {
    fn norm_denom(self) -> f64 {
        self.prev_depth_notional.max(self.new_depth_notional)
    }
}

#[derive(Clone, Copy, Debug)]
struct BboState {
    bid_price: f64,
    bid_qty: f64,
    ask_price: f64,
    ask_qty: f64,
}

#[derive(Clone, Debug)]
struct PassiveOfiImpulseSignal {
    id: SignalId,
    book_update_subscriptions: Vec<InstrumentId>,
    trade_update_subscriptions: Vec<InstrumentId>,
    band_bps: f64,
    retain_bps: f64,
    decay_bps: Option<f64>,
    unit: OfiUnit,
    component: OfiComponent,
    passive_only: bool,
    seeded: bool,
    prev_mid: f64,
    prev_bbo: Option<BboState>,
    prev_bids: Vec<(f64, f64)>,
    prev_asks: Vec<(f64, f64)>,
    packet_ofi: f64,
    value: SignalValue,
    is_valid: bool,
    dependencies: Vec<SignalId>,
}

impl Signal for PassiveOfiImpulseSignal {
    fn id(&self) -> &SignalId {
        &self.id
    }

    fn dependencies(&self) -> &[SignalId] {
        &self.dependencies
    }

    fn book_update_subscriptions(&self) -> &[InstrumentId] {
        &self.book_update_subscriptions
    }

    fn trade_update_subscriptions(&self) -> &[InstrumentId] {
        &self.trade_update_subscriptions
    }

    fn after_packet_subscribed(&self) -> bool {
        true
    }

    fn on_book_update(&mut self, _ctx: &SignalContext, event: &FeedBookUpdate) -> SignalUpdate {
        if event.is_synthetic && self.passive_only {
            return self.sync_without_impulse(event.feed);
        }
        self.apply_book_transition(event.feed)
    }

    fn on_multi_level_book_update(
        &mut self,
        _ctx: &SignalContext,
        event: &FeedMultiLevelBookUpdate,
    ) -> SignalUpdate {
        if event.is_snapshot {
            return self.sync_without_impulse(event.feed);
        }
        self.apply_book_transition(event.feed)
    }

    fn on_trade_update(&mut self, _ctx: &SignalContext, event: &FeedTradeUpdate) -> SignalUpdate {
        if !self.passive_only {
            return SignalUpdate::none();
        }
        let Some((mid, bbo)) = valid_book_bbo(event.feed) else {
            return self.invalidate();
        };
        if !self.seeded {
            self.seed_from_feed(event.feed, mid, bbo);
            return self.set_number_and_validity(Some(self.packet_ofi));
        }

        // On leading-trade venues, `MarketDataEngine` applies `apply_trade_impact`
        // to `event.feed` immediately before `on_trade_update`. Measuring the
        // difference between `prev_book` and `event.feed` captures the exact
        // trade-induced removal already applied to the feed.
        let synthetic_delta = self.compute_delta(event.feed, bbo);
        let in_scope = self.trade_in_scope(event.update.side, event.update.price);
        let dist_weight = self.distance_weight(event.update.price);
        self.seed_from_feed(event.feed, mid, bbo);

        if !in_scope || self.component == OfiComponent::Add {
            return SignalUpdate::none();
        }

        let trade_ofi_raw = side_sign(event.update.side)
            * event.update.size
            * self.unit.price_weight(event.update.price)
            * dist_weight;
        // Trade impact removes resting liquidity, so its book-side counterpart
        // lives in `synthetic_delta.cancel`. Subtracting only the unmatched
        // remainder satisfies:
        //   (raw_book_ofi - synthetic_cancel) - (trade_ofi - synthetic_cancel)
        //   == raw_book_ofi - trade_ofi
        // across both leading-trade and non-leading-trade venues.
        let unmatched_raw = trade_ofi_raw - synthetic_delta.cancel;
        let deduction = match self.unit {
            OfiUnit::Notional | OfiUnit::Base => unmatched_raw,
            OfiUnit::Normalized => {
                let denom = synthetic_delta
                    .norm_denom()
                    .max(event.update.size * event.update.price * dist_weight);
                if denom > 0.0 {
                    unmatched_raw / denom
                } else {
                    0.0
                }
            }
        };
        if deduction == 0.0 || !deduction.is_finite() {
            return SignalUpdate::none();
        }
        self.packet_ofi -= deduction;
        self.set_number_and_validity(Some(self.packet_ofi))
    }

    fn on_after_packet(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        self.packet_ofi = 0.0;
        if self.seeded {
            self.set_number_and_validity(Some(0.0))
        } else {
            self.set_number_and_validity(None)
        }
    }

    fn value(&self) -> SignalValue {
        self.value.clone()
    }

    fn is_valid(&self) -> bool {
        self.is_valid
    }
}

impl PassiveOfiImpulseSignal {
    fn invalidate(&mut self) -> SignalUpdate {
        self.seeded = false;
        self.prev_mid = 0.0;
        self.prev_bbo = None;
        self.prev_bids.clear();
        self.prev_asks.clear();
        self.packet_ofi = 0.0;
        self.set_number_and_validity(None)
    }

    fn sync_without_impulse(&mut self, feed: &Feed) -> SignalUpdate {
        let Some((mid, bbo)) = valid_book_bbo(feed) else {
            return self.invalidate();
        };
        self.seed_from_feed(feed, mid, bbo);
        self.set_number_and_validity(Some(self.packet_ofi))
    }

    fn apply_book_transition(&mut self, feed: &Feed) -> SignalUpdate {
        let Some((mid, bbo)) = valid_book_bbo(feed) else {
            return self.invalidate();
        };
        if !self.seeded {
            self.seed_from_feed(feed, mid, bbo);
            return self.set_number_and_validity(Some(self.packet_ofi));
        }

        let delta = self.compute_delta(feed, bbo);
        self.seed_from_feed(feed, mid, bbo);
        let inc = self.select_delta(delta);
        if inc.is_finite() {
            self.packet_ofi += inc;
        }
        self.set_number_and_validity(Some(self.packet_ofi))
    }

    fn seed_from_feed(&mut self, feed: &Feed, mid: f64, bbo: BboState) {
        self.seeded = true;
        self.prev_mid = mid;
        self.prev_bbo = Some(bbo);
        if self.band_bps > 0.0 {
            let low = mid * (1.0 - self.retain_bps / 10_000.0);
            let high = mid * (1.0 + self.retain_bps / 10_000.0);
            self.prev_bids.clear();
            for level in feed.buy_book().levels() {
                if level.price < low {
                    break;
                }
                if level.price <= high {
                    self.prev_bids.push((level.price, level.quantity()));
                }
            }
            self.prev_asks.clear();
            for level in feed.sell_book().levels() {
                if level.price > high {
                    break;
                }
                if level.price >= low {
                    self.prev_asks.push((level.price, level.quantity()));
                }
            }
        }
    }

    fn distance_weight(&self, price: f64) -> f64 {
        let Some(decay_bps) = self.decay_bps else {
            return 1.0;
        };
        if self.band_bps == 0.0 || self.prev_mid <= 0.0 {
            return 1.0;
        }
        let dist_bps = ((price - self.prev_mid).abs() / self.prev_mid) * 10_000.0;
        (-dist_bps / decay_bps).exp()
    }

    fn trade_in_scope(&self, side: Side, price: f64) -> bool {
        if self.band_bps > 0.0 {
            if self.prev_mid <= 0.0 {
                return false;
            }
            ((price - self.prev_mid).abs() / self.prev_mid) * 10_000.0 <= self.band_bps
        } else {
            let Some(prev) = self.prev_bbo else {
                return false;
            };
            match side {
                Side::Buy => price <= prev.ask_price * (1.0 + BBO_PRICE_EPS_REL),
                Side::Sell => price >= prev.bid_price * (1.0 - BBO_PRICE_EPS_REL),
            }
        }
    }

    fn compute_delta(&self, feed: &Feed, new_bbo: BboState) -> OfiDelta {
        if self.band_bps == 0.0 {
            self.compute_bbo_delta(new_bbo)
        } else {
            self.compute_band_delta(feed)
        }
    }

    fn compute_bbo_delta(&self, new_bbo: BboState) -> OfiDelta {
        let Some(prev) = self.prev_bbo else {
            return OfiDelta::default();
        };
        let mut add = 0.0;
        let mut cancel = 0.0;

        // Bid side (Cont-Kukanov-Stoikov 2014):
        // P_new^b > P_prev^b => +q_new^b (add)
        // P_new^b < P_prev^b => -q_prev^b (cancel)
        // P_new^b == P_prev^b => q_new^b - q_prev^b
        if new_bbo.bid_price > prev.bid_price {
            add += new_bbo.bid_qty * self.unit.price_weight(new_bbo.bid_price);
        } else if new_bbo.bid_price < prev.bid_price {
            cancel -= prev.bid_qty * self.unit.price_weight(prev.bid_price);
        } else {
            let dq = new_bbo.bid_qty - prev.bid_qty;
            let w = self.unit.price_weight(new_bbo.bid_price);
            if dq > 0.0 {
                add += dq * w;
            } else if dq < 0.0 {
                cancel += dq * w;
            }
        }

        // Ask side (negated so ask add is bearish and ask cancel is bullish):
        // P_new^a < P_prev^a => -q_new^a (add)
        // P_new^a > P_prev^a => +q_prev^a (cancel)
        // P_new^a == P_prev^a => -(q_new^a - q_prev^a)
        if new_bbo.ask_price < prev.ask_price {
            add -= new_bbo.ask_qty * self.unit.price_weight(new_bbo.ask_price);
        } else if new_bbo.ask_price > prev.ask_price {
            cancel += prev.ask_qty * self.unit.price_weight(prev.ask_price);
        } else {
            let dq = new_bbo.ask_qty - prev.ask_qty;
            let w = self.unit.price_weight(new_bbo.ask_price);
            if dq > 0.0 {
                add -= dq * w;
            } else if dq < 0.0 {
                cancel -= dq * w;
            }
        }

        let prev_depth_notional = prev.bid_price * prev.bid_qty + prev.ask_price * prev.ask_qty;
        let new_depth_notional =
            new_bbo.bid_price * new_bbo.bid_qty + new_bbo.ask_price * new_bbo.ask_qty;
        OfiDelta {
            add,
            cancel,
            prev_depth_notional,
            new_depth_notional,
        }
    }

    fn compute_band_delta(&self, feed: &Feed) -> OfiDelta {
        let low = self.prev_mid * (1.0 - self.band_bps / 10_000.0);
        let high = self.prev_mid * (1.0 + self.band_bps / 10_000.0);
        let mut add = 0.0;
        let mut cancel = 0.0;
        let mut prev_depth_notional = 0.0;
        let mut new_depth_notional = 0.0;

        // Bid side: sorted descending by price.
        let prev_bids = &self.prev_bids;
        let new_bids = feed.buy_book().levels();
        let mut i = 0;
        let mut j = 0;
        while i < prev_bids.len() && prev_bids[i].0 > high {
            i += 1;
        }
        while j < new_bids.len() && new_bids[j].price > high {
            j += 1;
        }
        loop {
            let prev_item = prev_bids.get(i).copied().filter(|(p, _)| *p >= low);
            let new_item = new_bids
                .get(j)
                .map(|l| (l.price, l.quantity()))
                .filter(|(p, _)| *p >= low);
            let (price, pq, nq) = match (prev_item, new_item) {
                (Some((pp, pq)), Some((np, nq))) if pp == np => {
                    i += 1;
                    j += 1;
                    (pp, pq, nq)
                }
                (Some((pp, pq)), Some((np, _))) if pp > np => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (Some(_), Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (Some((pp, pq)), None) => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (None, Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (None, None) => break,
            };
            let dw = self.distance_weight(price);
            prev_depth_notional += price * pq * dw;
            new_depth_notional += price * nq * dw;
            let weighted = (nq - pq) * self.unit.price_weight(price) * dw;
            if weighted > 0.0 {
                add += weighted;
            } else if weighted < 0.0 {
                cancel += weighted;
            }
        }

        // Ask side: sorted ascending by price.
        let prev_asks = &self.prev_asks;
        let new_asks = feed.sell_book().levels();
        let mut i = 0;
        let mut j = 0;
        while i < prev_asks.len() && prev_asks[i].0 < low {
            i += 1;
        }
        while j < new_asks.len() && new_asks[j].price < low {
            j += 1;
        }
        loop {
            let prev_item = prev_asks.get(i).copied().filter(|(p, _)| *p <= high);
            let new_item = new_asks
                .get(j)
                .map(|l| (l.price, l.quantity()))
                .filter(|(p, _)| *p <= high);
            let (price, pq, nq) = match (prev_item, new_item) {
                (Some((pp, pq)), Some((np, nq))) if pp == np => {
                    i += 1;
                    j += 1;
                    (pp, pq, nq)
                }
                (Some((pp, pq)), Some((np, _))) if pp < np => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (Some(_), Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (Some((pp, pq)), None) => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (None, Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (None, None) => break,
            };
            let dw = self.distance_weight(price);
            prev_depth_notional += price * pq * dw;
            new_depth_notional += price * nq * dw;
            let weighted = (nq - pq) * self.unit.price_weight(price) * dw;
            if weighted > 0.0 {
                add -= weighted;
            } else if weighted < 0.0 {
                cancel -= weighted;
            }
        }

        OfiDelta {
            add,
            cancel,
            prev_depth_notional,
            new_depth_notional,
        }
    }

    fn select_delta(&self, delta: OfiDelta) -> f64 {
        let raw = match self.component {
            OfiComponent::Net => delta.add + delta.cancel,
            OfiComponent::Add => delta.add,
            OfiComponent::Cancel => delta.cancel,
        };
        match self.unit {
            OfiUnit::Notional | OfiUnit::Base => raw,
            OfiUnit::Normalized => {
                let denom = delta.norm_denom();
                if denom > 0.0 {
                    raw / denom
                } else {
                    0.0
                }
            }
        }
    }
}

impl MutableSignalState for PassiveOfiImpulseSignal {
    fn value_mut(&mut self) -> &mut SignalValue {
        &mut self.value
    }

    fn valid_mut(&mut self) -> &mut bool {
        &mut self.is_valid
    }
}

fn valid_book_bbo(feed: &Feed) -> Option<(f64, BboState)> {
    if !feed.is_valid() {
        return None;
    }
    let bid = feed.best_bid()?;
    let ask = feed.best_ask()?;
    if bid.price > 0.0 && ask.price > 0.0 && bid.price <= ask.price {
        Some((
            (bid.price + ask.price) * 0.5,
            BboState {
                bid_price: bid.price,
                bid_qty: bid.quantity,
                ask_price: ask.price,
                ask_qty: ask.quantity,
            },
        ))
    } else {
        None
    }
}

fn side_sign(side: Side) -> f64 {
    match side {
        Side::Buy => 1.0,
        Side::Sell => -1.0,
    }
}

pub(crate) fn build_passive_ofi_impulse_signal(
    config: &SignalConfig,
) -> Result<Box<dyn Signal>, BuildError> {
    let instrument: InstrumentId = required_string_param(config, "instrument")?.into();
    let band_bps = optional_f64_param(config, "band_bps")?.unwrap_or(DEFAULT_BAND_BPS);
    if !band_bps.is_finite() || band_bps < 0.0 {
        return Err(BuildError::InvalidField {
            signal: config.id.clone(),
            field: "band_bps".to_owned(),
            message: "must be finite and non-negative".to_owned(),
        });
    }
    let decay_bps = optional_f64_param(config, "decay_bps")?;
    if let Some(d) = decay_bps
        && (!d.is_finite() || d <= 0.0)
    {
        return Err(BuildError::InvalidField {
            signal: config.id.clone(),
            field: "decay_bps".to_owned(),
            message: "must be finite and positive".to_owned(),
        });
    }
    let unit = OfiUnit::parse(config)?;
    let component = OfiComponent::parse(config)?;
    let passive_only = optional_bool_param(config, "passive_only", true)?;
    let retain_bps = (band_bps * 2.0).max(band_bps + EXTRA_RETAIN_BPS);

    let trade_update_subscriptions = if passive_only {
        vec![instrument.clone()]
    } else {
        Vec::new()
    };

    Ok(Box::new(PassiveOfiImpulseSignal {
        id: required_id(config)?,
        book_update_subscriptions: vec![instrument],
        trade_update_subscriptions,
        band_bps,
        retain_bps,
        decay_bps,
        unit,
        component,
        passive_only,
        seeded: false,
        prev_mid: 0.0,
        prev_bbo: None,
        prev_bids: Vec::new(),
        prev_asks: Vec::new(),
        packet_ofi: 0.0,
        value: SignalValue::default(),
        is_valid: false,
        dependencies: Vec::new(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_signal_number_close, signal_config},
    };
    use algo_mm_core::Side;
    use algo_mm_feed::{
        BookUpdate, Feed, FeedBookLevel, FeedBookUpdate, FeedMultiLevelBookUpdate, FeedTradeUpdate,
        MultiLevelBookUpdate, TradeUpdate,
    };
    use serde_json::{Value, json};

    fn seeded_feed(graph: &SignalGraph, bids: &[(f64, f64)], asks: &[(f64, f64)]) -> Feed {
        let mut feed = Feed::from_levels(
            "EX.A",
            bids.iter()
                .map(|&(p, q)| FeedBookLevel::aggregate(p, q))
                .collect::<Vec<_>>(),
            asks.iter()
                .map(|&(p, q)| FeedBookLevel::aggregate(p, q))
                .collect::<Vec<_>>(),
        );
        graph.apply_feed_subscriptions(&mut feed);
        feed
    }

    fn book_upd(side: Side, price: f64, qty: f64, ts: u64) -> BookUpdate {
        BookUpdate::new(ts, side, price, 0.0, qty)
    }

    fn send_snapshot(graph: &mut SignalGraph, feed: &Feed, ts: u64) {
        graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(feed, ts));
        graph.on_after_packet();
    }

    fn send_book_delta(
        graph: &mut SignalGraph,
        feed: &Feed,
        side: Side,
        price: f64,
        qty: f64,
        ts: u64,
    ) {
        graph.on_book_update(&FeedBookUpdate::new(feed, book_upd(side, price, qty, ts)));
    }

    #[test]
    fn band_mode_signs_units_and_components() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "PassiveOFIImpulse:notional",
                    "PassiveOFIImpulse",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("notional")),
                    ],
                ),
                signal_config(
                    "PassiveOFIImpulse:base",
                    "PassiveOFIImpulse",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("base")),
                    ],
                ),
                signal_config(
                    "PassiveOFIImpulse:norm",
                    "PassiveOFIImpulse",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("normalized")),
                    ],
                ),
                signal_config(
                    "PassiveOFIImpulse:add",
                    "PassiveOFIImpulse",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("base")),
                        ("component", json!("add")),
                    ],
                ),
                signal_config(
                    "PassiveOFIImpulse:cancel",
                    "PassiveOFIImpulse",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("base")),
                        ("component", json!("cancel")),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        // Initial snapshot: mid = 100.0, band = [99.8, 100.2].
        // Depth in band: bid 99.9 * 10 = 999, ask 100.1 * 10 = 1001 => total = 2000.
        let mut feed = seeded_feed(&graph, &[(99.9, 10.0), (99.0, 50.0)], &[(100.1, 10.0), (101.0, 50.0)]);
        send_snapshot(&mut graph, &feed, 1);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:notional", 0.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:base", 0.0);

        // 1. Bid add inside band (+5 @ 99.9) => positive OFI.
        feed.apply_book_update(&book_upd(Side::Buy, 99.9, 15.0, 2));
        send_book_delta(&mut graph, &feed, Side::Buy, 99.9, 15.0, 2);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:base", 5.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:notional", 5.0 * 99.9);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:add", 5.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:cancel", 0.0);
        // new_depth = 15 * 99.9 + 10 * 100.1 = 2499.5
        assert_signal_number_close(
            &graph,
            "PassiveOFIImpulse:norm",
            (5.0 * 99.9) / (15.0 * 99.9 + 10.0 * 100.1),
        );
        graph.on_after_packet();
        assert_signal_number_close(&graph, "PassiveOFIImpulse:base", 0.0);

        // 2. Bid cancel inside band (-3 @ 99.9) => negative OFI.
        feed.apply_book_update(&book_upd(Side::Buy, 99.9, 12.0, 3));
        send_book_delta(&mut graph, &feed, Side::Buy, 99.9, 12.0, 3);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:base", -3.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:add", 0.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:cancel", -3.0);
        graph.on_after_packet();

        // 3. Ask add inside band (+4 @ 100.1) => negative OFI.
        feed.apply_book_update(&book_upd(Side::Sell, 100.1, 14.0, 4));
        send_book_delta(&mut graph, &feed, Side::Sell, 100.1, 14.0, 4);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:base", -4.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:add", -4.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:cancel", 0.0);
        graph.on_after_packet();

        // 4. Ask cancel inside band (-6 @ 100.1) => positive OFI.
        feed.apply_book_update(&book_upd(Side::Sell, 100.1, 8.0, 5));
        send_book_delta(&mut graph, &feed, Side::Sell, 100.1, 8.0, 5);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:base", 6.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:add", 0.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:cancel", 6.0);
        graph.on_after_packet();

        // 5. Update outside band (99.0 is 100 bps away > 20 bps) => 0.0 OFI.
        feed.apply_book_update(&book_upd(Side::Buy, 99.0, 200.0, 6));
        send_book_delta(&mut graph, &feed, Side::Buy, 99.0, 200.0, 6);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:base", 0.0);
        graph.on_after_packet();
    }

    #[test]
    fn bbo_mode_step_up_and_down_signs() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "PassiveOFIImpulse:bbo",
                    "PassiveOFIImpulse",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(0.0)),
                        ("unit", json!("base")),
                    ],
                ),
                signal_config(
                    "PassiveOFIImpulse:bbo_add",
                    "PassiveOFIImpulse",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(0.0)),
                        ("unit", json!("base")),
                        ("component", json!("add")),
                    ],
                ),
                signal_config(
                    "PassiveOFIImpulse:bbo_cancel",
                    "PassiveOFIImpulse",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(0.0)),
                        ("unit", json!("base")),
                        ("component", json!("cancel")),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        let mut feed = seeded_feed(&graph, &[(100.0, 10.0), (99.0, 25.0)], &[(102.0, 12.0), (103.0, 30.0)]);
        send_snapshot(&mut graph, &feed, 1);

        // Bid steps UP to 101.0 (qty 7) => +7 (add).
        feed.apply_book_update(&book_upd(Side::Buy, 101.0, 7.0, 2));
        send_book_delta(&mut graph, &feed, Side::Buy, 101.0, 7.0, 2);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo", 7.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo_add", 7.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo_cancel", 0.0);
        graph.on_after_packet();

        // Bid steps DOWN from 101.0 (qty 7) to 100.0 (qty 10) => -7 (cancel of old BBO).
        feed.apply_book_update(&book_upd(Side::Buy, 101.0, 0.0, 3));
        send_book_delta(&mut graph, &feed, Side::Buy, 101.0, 0.0, 3);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo", -7.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo_add", 0.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo_cancel", -7.0);
        graph.on_after_packet();

        // Ask steps DOWN (undercut) to 101.5 (qty 9) => -9 (add).
        feed.apply_book_update(&book_upd(Side::Sell, 101.5, 9.0, 4));
        send_book_delta(&mut graph, &feed, Side::Sell, 101.5, 9.0, 4);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo", -9.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo_add", -9.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo_cancel", 0.0);
        graph.on_after_packet();

        // Ask steps UP from 101.5 (qty 9) to 102.0 (qty 12) => +9 (cancel of old BBO).
        feed.apply_book_update(&book_upd(Side::Sell, 101.5, 0.0, 5));
        send_book_delta(&mut graph, &feed, Side::Sell, 101.5, 0.0, 5);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo", 9.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo_add", 0.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:bbo_cancel", 9.0);
        graph.on_after_packet();
    }

    #[test]
    fn excludes_trade_induced_removals_on_both_leading_and_non_leading_venues() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "PassiveOFIImpulse:passive",
                    "PassiveOFIImpulse",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("base")),
                        ("passive_only", json!(true)),
                    ],
                ),
                signal_config(
                    "PassiveOFIImpulse:total",
                    "PassiveOFIImpulse",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("base")),
                        ("passive_only", json!(false)),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        let mut feed = seeded_feed(&graph, &[(99.9, 20.0)], &[(100.1, 20.0)]);
        send_snapshot(&mut graph, &feed, 1);

        // Case 1: Order-by-order / non-leading-trade venue (book removal + trade in same packet).
        // Buy trade of size 6 @ 100.1 reduces ask from 20 -> 14.
        feed.apply_book_update(&book_upd(Side::Sell, 100.1, 14.0, 2));
        send_book_delta(&mut graph, &feed, Side::Sell, 100.1, 14.0, 2);
        graph.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(2, Side::Buy, 100.1, 6.0),
        ));
        assert_signal_number_close(&graph, "PassiveOFIImpulse:passive", 0.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:total", 6.0);
        graph.on_after_packet();

        // Case 2: Leading-trade venue (Engine applies `apply_trade_impact` before `on_trade_update`,
        // then emits synthetic book callback, then later the venue sends the matching level update).
        let trade = TradeUpdate::new(3, Side::Sell, 99.9, 5.0);
        assert!(feed.apply_trade_impact(&trade));
        graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 3));
        assert_signal_number_close(&graph, "PassiveOFIImpulse:passive", 0.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:total", -5.0);
        graph.on_after_packet();

        // Later venue book update arrives with the exact reduced bid qty (15.0) + a passive ask add (+4.0).
        let batch = MultiLevelBookUpdate::new(
            4,
            vec![
                book_upd(Side::Buy, 99.9, 15.0, 4),
                book_upd(Side::Sell, 100.1, 18.0, 4),
            ],
        );
        feed.apply_multi_level_book_update(&batch);
        graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::new(&feed, batch));
        // Only the passive ask add (+4 => -4 OFI) should be emitted.
        assert_signal_number_close(&graph, "PassiveOFIImpulse:passive", -4.0);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:total", -4.0);
        graph.on_after_packet();
    }

    #[test]
    fn snapshot_invalidation_and_recovery_emit_no_spurious_spike() {
        let mut graph = SignalGraph::from_configs(
            &[signal_config(
                "PassiveOFIImpulse:net",
                "PassiveOFIImpulse",
                vec![
                    ("instrument", json!("EX.A")),
                    ("band_bps", json!(20.0)),
                    ("unit", json!("base")),
                ],
            )],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        let net_id = SignalId::from("PassiveOFIImpulse:net");

        // Starts invalid before feed is seeded.
        assert!(!graph.signal_snapshot(&net_id).unwrap().is_valid);

        let mut feed = seeded_feed(&graph, &[(99.9, 10.0)], &[(100.1, 10.0)]);
        send_snapshot(&mut graph, &feed, 1);
        assert!(graph.signal_snapshot(&net_id).unwrap().is_valid);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:net", 0.0);

        // Reseed snapshot with completely different quantities must emit 0.0, not a spike.
        let resync_feed = seeded_feed(&graph, &[(99.9, 500.0)], &[(100.1, 2.0)]);
        graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&resync_feed, 2));
        assert_signal_number_close(&graph, "PassiveOFIImpulse:net", 0.0);
        graph.on_after_packet();

        // Crossed / empty book invalidates signal and clears reference state.
        let empty_feed = seeded_feed(&graph, &[], &[(100.1, 2.0)]);
        send_book_delta(&mut graph, &empty_feed, Side::Buy, 99.9, 0.0, 3);
        assert!(!graph.signal_snapshot(&net_id).unwrap().is_valid);
        graph.on_after_packet();
        assert!(!graph.signal_snapshot(&net_id).unwrap().is_valid);

        // Recovery via non-snapshot update re-seeds cleanly at 0.0 without spiking.
        feed = seeded_feed(&graph, &[(99.9, 100.0)], &[(100.1, 100.0)]);
        send_book_delta(&mut graph, &feed, Side::Buy, 99.9, 100.0, 4);
        assert!(graph.signal_snapshot(&net_id).unwrap().is_valid);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:net", 0.0);
    }

    #[test]
    fn decay_bps_weights_levels_by_distance_from_midpoint() {
        let mut graph = SignalGraph::from_configs(
            &[signal_config(
                "PassiveOFIImpulse:decayed",
                "PassiveOFIImpulse",
                vec![
                    ("instrument", json!("EX.A")),
                    ("band_bps", json!(20.0)),
                    ("decay_bps", json!(10.0)),
                    ("unit", json!("base")),
                ],
            )],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        // Mid = 100.0; level at 99.9 is 10 bps away => exp(-10/10) = exp(-1).
        let mut feed = seeded_feed(&graph, &[(99.9, 10.0)], &[(100.1, 10.0)]);
        send_snapshot(&mut graph, &feed, 1);

        feed.apply_book_update(&book_upd(Side::Buy, 99.9, 20.0, 2));
        send_book_delta(&mut graph, &feed, Side::Buy, 99.9, 20.0, 2);
        assert_signal_number_close(&graph, "PassiveOFIImpulse:decayed", 10.0 * (-1.0_f64).exp());
    }

    #[test]
    fn rejects_invalid_parameters() {
        for (field, bad_val) in [
            ("band_bps", json!(-1.0)),
            ("decay_bps", json!(0.0)),
            ("decay_bps", json!(-5.0)),
            ("unit", json!("usd")),
            ("component", json!("both")),
        ] {
            let mut params = vec![("instrument", Value::String("EX.A".to_owned()))];
            params.push((field, bad_val));
            let cfg = signal_config("PassiveOFIImpulse:bad", "PassiveOFIImpulse", params);
            assert!(
                build_passive_ofi_impulse_signal(&cfg).is_err(),
                "expected error for invalid {field}"
            );
        }
    }
}
