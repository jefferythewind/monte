use super::*;

impl App {
    pub(super) async fn flush_and_checkpoint(&mut self) -> Result<()> {
        self.checkpoint.next_block = Some(self.next_block);
        self.checkpoint.markets = self
            .markets
            .values_mut()
            .map(|market| {
                market.event_writer.flush()?;
                market.snapshot_writer.flush()?;
                Ok(PersistedMarketState {
                    market_id: market.config.id,
                    symbol: market.config.symbol.clone(),
                    order_book_address_hex: address_hex(&market.config.order_book_address),
                    price_scale: PersistedScale::from_scale(&market.config.price_scale),
                    size_scale: PersistedScale::from_scale(&market.config.size_scale),
                    last_snapshot_minute_ns: market.last_snapshot_minute_ns,
                    next_queue_sequence: Some(market.next_queue_sequence),
                    last_position: market.last_position.clone(),
                    orders: market
                        .orders
                        .values()
                        .cloned()
                        .map(PersistedOrder::from_active_order)
                        .collect(),
                    event_file: market.event_writer.current_file_state()?,
                    snapshot_file: market.snapshot_writer.current_file_state()?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.checkpoint.save(&self.config.checkpoint_path)?;
        self.flush_diagnostics_due();
        Ok(())
    }

    pub(super) async fn finalize_and_checkpoint(&mut self) -> Result<()> {
        for market in self.markets.values_mut() {
            market.event_writer.close()?;
            market.snapshot_writer.close()?;
        }
        self.flush_and_checkpoint().await?;
        self.flush_diagnostics();
        Ok(())
    }

    pub(super) fn close_expired_writers(&mut self, now_ns: i64) -> Result<()> {
        for market in self.markets.values_mut() {
            market.event_writer.close_expired(now_ns)?;
            market.snapshot_writer.close_expired(now_ns)?;
        }
        Ok(())
    }
}
