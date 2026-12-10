use crate::{ActorConfig, FeedConfig, ValidationError};
use monte_core::InstrumentId;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Each per-instrument price collar names an instrument traded by at least one
/// actor (with a feed) and sets a strictly positive, finite maximum deviation
/// in basis points.
pub(crate) fn validate_max_order_price_deviation_bps(
    max_order_price_deviation_bps: &BTreeMap<InstrumentId, f64>,
    actors: &[ActorConfig],
    feeds: &[FeedConfig],
    errors: &mut Vec<ValidationError>,
) {
    let subscribed: BTreeSet<&str> = feeds
        .iter()
        .filter_map(|feed| feed.params.get("instrument").and_then(Value::as_str))
        .collect();
    let traded: BTreeSet<&str> = actors
        .iter()
        .map(|actor| actor.fields().instrument.as_str())
        .collect();
    for (instrument, bps) in max_order_price_deviation_bps {
        let owner = format!("max_order_price_deviation_bps.{instrument}");
        if !subscribed.contains(instrument.as_str()) {
            errors.push(ValidationError::new(
                owner.clone(),
                "names an instrument with no feed",
            ));
        } else if !traded.contains(instrument.as_str()) {
            errors.push(ValidationError::new(
                owner.clone(),
                "names an instrument no actor trades",
            ));
        }
        if !(bps.is_finite() && *bps > 0.0) {
            errors.push(ValidationError::new(
                owner,
                "must be a positive number of basis points",
            ));
        }
    }
}
