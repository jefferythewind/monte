//! Wire types shared between the strategy runtime (publisher) and the live
//! viewer (subscriber) on `strategy.<id>.status`.

use crate::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyFeedSnapshot {
    pub instrument: String,
    /// Seeded, not stale, not gapped, and not crossed; whether the strategy
    /// may price against it.
    pub valid: bool,
    /// Its data is arriving too old. A stale feed is also invalid.
    #[serde(default)]
    pub stale: bool,
    /// Its best bid is above its best ask. A crossed feed is also invalid.
    #[serde(default)]
    pub crossed: bool,
    /// It lost messages on the way here and is held for a moment. A gapped
    /// feed is also invalid.
    #[serde(default)]
    pub gapped: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StrategyPositionSnapshot {
    pub instrument: String,
    pub position: f64,
    pub starting_position: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StrategyOrderSnapshot {
    pub internal_order_id: String,
    pub venue_order_id: Option<String>,
    pub actor_id: String,
    pub instrument: String,
    pub side: String,
    pub order_type: String,
    pub time_in_force: String,
    pub price: f64,
    pub quantity: f64,
    pub remaining_quantity: f64,
    pub filled_quantity: f64,
    pub fee_quote: f64,
    pub status: String,
    pub created_timestamp: Timestamp,
    pub updated_timestamp: Timestamp,
}
