//! The per-market book the engine recovers and snapshots.
use super::*;

pub(super) struct DrakeMarketState {
    pub(super) market_id: u64,
    pub(super) orders: HashMap<u64, ActiveOrder>,
    /// Orders removed as stale by crossing evidence, until a removal event
    /// names them. A cancel names no market, so it is attributed by the book
    /// holding its order; this keeps a late one archived under its market.
    /// Not persisted, so a restart forgets them.
    pub(super) stale_orders: HashSet<u64>,
    pub(super) next_queue_sequence: u64,
    pub(super) last_position: Option<PersistedPosition>,
}

impl DrakeMarketState {
    /// An empty book. Queue sequences start at one, as Drake's archived
    /// snapshots already number them.
    pub(super) fn new(market_id: u64) -> Self {
        Self {
            market_id,
            orders: HashMap::new(),
            stale_orders: HashSet::new(),
            next_queue_sequence: 1,
            last_position: None,
        }
    }

    /// Whether this market's book holds `order_id`, or did until crossing
    /// evidence removed it.
    pub(super) fn knows_order(&self, order_id: u64) -> bool {
        self.orders.contains_key(&order_id) || self.stale_orders.contains(&order_id)
    }
}

/// Every configured market's book, in config order.
#[derive(Default)]
pub(super) struct DrakeState {
    pub(super) markets: Vec<DrakeMarketState>,
}

/// Where in the chain a market's book was last moved. Archived in the
/// snapshot so a restart can resume from it.
#[derive(Clone)]
pub(super) struct PersistedPosition {
    pub(super) block_number: u64,
    pub(super) log_index: u64,
    pub(super) transaction_hash_hex: String,
}

impl PersistedPosition {
    pub(super) fn from_event(event: &DecodedEvent) -> Self {
        Self {
            block_number: event.block_number,
            log_index: event.log_index,
            transaction_hash_hex: hash_hex(&event.transaction_hash),
        }
    }
}
