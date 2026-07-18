use super::*;

pub(super) struct App {
    pub(super) config: Config,
    pub(super) event_schema: &'static Schema,
    pub(super) snapshot_schema: &'static Schema,
    pub(super) rpc: RpcClient,
    pub(super) clickhouse: Option<ClickHouseClient>,
    pub(super) markets: HashMap<u64, MarketRuntime>,
    pub(super) order_book_markets: HashMap<String, u64>,
    pub(super) checkpoint: CheckpointFile,
    pub(super) next_block: u64,
    pub(super) latest_head: u64,
    pub(super) block_cache: HashMap<u64, BlockInfo>,
    pub(super) unconfigured_market_diagnostics: SummarizedDiagnostics<u64>,
    pub(super) unknown_order_diagnostics: SummarizedDiagnostics<u64>,
    pub(super) publisher: BestEffortNatsPublisher,
    pub(super) publisher_session_id: String,
}

pub(super) struct DrakeConfigRefresh {
    pub(super) config: Config,
    pub(super) markets: Vec<MarketConfig>,
}

impl App {
    pub(super) async fn new(
        config: Config,
        event_schema: &'static Schema,
        snapshot_schema: &'static Schema,
    ) -> Result<Self> {
        fs::create_dir_all(&config.data_dir)
            .with_context(|| format!("failed to create {}", config.data_dir.display()))?;

        let rpc = RpcClient::new(
            config.http_rpc_url.clone(),
            config.ws_rpc_url.clone(),
            config.rpc_timeout_secs,
        )?;
        let clickhouse = match (config.end_block, config.clickhouse_url.as_deref()) {
            (Some(_), Some(url)) => Some(ClickHouseClient::new(url, config.rpc_timeout_secs)?),
            _ => None,
        };
        if clickhouse.is_some() {
            eprintln!("using ClickHouse as the Drake historical log source");
        }
        let publisher = BestEffortNatsPublisher::from_env("drake-market-data-writer");
        let publisher_session_id = new_publisher_session_id("drake");
        let latest_head = if let (Some(end_block), Some(_)) = (config.end_block, &clickhouse) {
            end_block
        } else {
            rpc.block_number().await?
        };
        let confirmed_head = if let (Some(end_block), Some(_)) = (config.end_block, &clickhouse) {
            end_block
        } else {
            latest_head.saturating_sub(config.confirmations)
        };
        let checkpoint = CheckpointFile::load(&config.checkpoint_path)?;
        let next_block = checkpoint.next_block.unwrap_or_else(|| {
            config
                .start_block
                .unwrap_or(confirmed_head.saturating_add(1))
        });
        let prepared_markets = prepare_markets(&rpc, &config).await?;

        let mut app = Self {
            config,
            event_schema,
            snapshot_schema,
            rpc,
            clickhouse,
            markets: HashMap::new(),
            order_book_markets: HashMap::new(),
            checkpoint,
            next_block,
            latest_head,
            block_cache: HashMap::new(),
            unconfigured_market_diagnostics: SummarizedDiagnostics::new(Duration::from_secs(
                DIAGNOSTIC_FLUSH_INTERVAL_SECS,
            )),
            unknown_order_diagnostics: SummarizedDiagnostics::new(Duration::from_secs(
                DIAGNOSTIC_FLUSH_INTERVAL_SECS,
            )),
            publisher,
            publisher_session_id,
        };
        for market in prepared_markets {
            app.add_market(market)?;
        }
        app.seed_historical_order_books(confirmed_head).await?;
        app.seed_snapshot_cursors(confirmed_head).await?;
        Ok(app)
    }

    pub(super) async fn run(&mut self) -> Result<()> {
        self.catch_up_to_confirmed().await?;
        self.flush_and_checkpoint().await?;

        if self.config.end_block.is_some() {
            self.finalize_and_checkpoint().await?;
            return Ok(());
        }

        loop {
            match self.live_loop().await {
                Ok(()) => {
                    self.finalize_and_checkpoint().await?;
                    return Ok(());
                }
                Err(error) => {
                    eprintln!("Drake websocket loop failed: {error:#}");
                    time::sleep(Duration::from_secs(3)).await;
                }
            }
        }
    }

    pub(super) async fn live_loop(&mut self) -> Result<()> {
        let (mut ws, subscription_id) = self.rpc.subscribe_new_heads().await?;
        eprintln!("subscribed to Drake new heads: {subscription_id}");

        let mut tick = time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let refresh_rpc = self.rpc.clone();
        let mut config_refresh = spawn_config_watcher(
            &["DRAKE_MARKET_DATA_CONFIG", "MARKET_DATA_CONFIG"],
            move || {
                let rpc = refresh_rpc.clone();
                async move {
                    let config = Config::from_env()?;
                    let markets = prepare_markets(&rpc, &config).await?;
                    Ok(DrakeConfigRefresh { config, markets })
                }
            },
        )?;

        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let now_ns = Utc::now()
                        .timestamp_nanos_opt()
                        .context("system clock returned no nanos")?;
                    self.close_expired_writers(now_ns)?;
                    self.flush_and_checkpoint().await?;
                }
                refresh = recv_refresh(&mut config_refresh) => {
                    if let Some(refresh) = refresh {
                        self.refresh_config(refresh)?;
                    } else {
                        config_refresh = None;
                    }
                }
                message = ws.next() => {
                    let message = message.ok_or_else(|| anyhow!("websocket closed"))??;
                    if let Some(head_number) = parse_new_head_message(message, &subscription_id)? {
                        if head_number > self.latest_head {
                            self.latest_head = head_number;
                        }
                        self.catch_up_to_confirmed().await?;
                        self.flush_and_checkpoint().await?;
                    }
                }
            }
        }
    }

    pub(super) fn refresh_config(&mut self, refresh: DrakeConfigRefresh) -> Result<()> {
        let DrakeConfigRefresh {
            config: new_config,
            markets,
        } = refresh;
        if new_config.trading_address != self.config.trading_address {
            eprintln!("Drake trading address changed; restart required to apply it");
            return Ok(());
        }
        for market in markets {
            if self.markets.contains_key(&market.id) {
                continue;
            }
            let symbol = market.symbol.clone();
            let id = market.id;
            self.add_market(market)?;
            eprintln!("hot-added Drake market {symbol} id {id}");
        }
        self.config.markets = new_config.markets;
        Ok(())
    }

    pub(super) fn add_market(&mut self, market_cfg: MarketConfig) -> Result<()> {
        let cp_market = self.checkpoint.market(market_cfg.id);
        let orders = cp_market
            .map(|market| {
                market
                    .orders
                    .iter()
                    .map(|order| {
                        let active = order.to_active_order()?;
                        Ok((active.order_id, active))
                    })
                    .collect::<Result<HashMap<_, _>>>()
            })
            .transpose()?
            .unwrap_or_default();
        let codec = self.config.avro_codec.codec();
        let event_writer = RotatingAvroWriter::new_background(
            DatasetKind::OrderEvent,
            self.event_schema,
            codec,
            self.config.data_dir.clone(),
            &market_cfg,
            self.config.trading_address,
            self.config.segment_duration,
            cp_market.and_then(|market| market.event_file.clone()),
        )?;
        let snapshot_writer = RotatingAvroWriter::new_background(
            DatasetKind::OrderBookSnapshot,
            self.snapshot_schema,
            codec,
            self.config.data_dir.clone(),
            &market_cfg,
            self.config.trading_address,
            self.config.segment_duration,
            cp_market.and_then(|market| market.snapshot_file.clone()),
        )?;
        self.order_book_markets
            .insert(address_hex(&market_cfg.order_book_address), market_cfg.id);
        self.markets.insert(
            market_cfg.id,
            MarketRuntime {
                config: market_cfg,
                publisher: self.publisher.clone(),
                publisher_session_id: self.publisher_session_id.clone(),
                live_sequence_number: 0,
                orders,
                next_queue_sequence: cp_market
                    .and_then(|market| market.next_queue_sequence)
                    .unwrap_or(1),
                last_position: cp_market
                    .and_then(|market| market.last_position.clone())
                    .map(|position| position.to_position())
                    .transpose()?,
                last_snapshot_minute_ns: cp_market.and_then(|m| m.last_snapshot_minute_ns),
                event_writer,
                snapshot_writer,
            },
        );
        Ok(())
    }

    pub(super) async fn catch_up_to_confirmed(&mut self) -> Result<()> {
        if !self.uses_clickhouse_history() {
            let latest_head = self.rpc.block_number().await?;
            if latest_head > self.latest_head {
                self.latest_head = latest_head;
            }
        }

        let confirmed_head = if self.uses_clickhouse_history() {
            self.config.end_block.unwrap_or(self.latest_head)
        } else {
            self.latest_head.saturating_sub(self.config.confirmations)
        };
        let upper_bound = self
            .config
            .end_block
            .map(|end_block| confirmed_head.min(end_block))
            .unwrap_or(confirmed_head);
        if self.next_block > upper_bound {
            return Ok(());
        }

        while self.next_block <= upper_bound {
            let from_block = self.next_block;
            let to_block = upper_bound
                .min(from_block.saturating_add(self.config.rpc_log_block_span.saturating_sub(1)));
            self.process_range(from_block, to_block).await?;
            self.next_block = to_block.saturating_add(1);
            self.flush_and_checkpoint().await?;
        }
        Ok(())
    }

    pub(super) async fn process_range(&mut self, from_block: u64, to_block: u64) -> Result<()> {
        let raw_logs = self.logs_for_range(from_block, to_block).await?;
        let mut events = Vec::new();
        for raw_log in raw_logs {
            if raw_log.removed.unwrap_or(false) {
                continue;
            }
            if let Some(event) = self.decode_log(raw_log).await? {
                events.push(event);
            }
        }
        events.sort_by_key(|event| (event.block_number, event.transaction_index, event.log_index));

        let range_end_timestamp_ns = self.block_info(to_block).await?.timestamp_ns;
        for event in events {
            let snapshot_target_ns = floor_to_minute(event.timestamp_ns.saturating_sub(1));
            self.emit_snapshots_through(snapshot_target_ns)?;
            self.apply_event(event)?;
        }
        self.emit_snapshots_through(floor_to_minute(range_end_timestamp_ns))?;
        Ok(())
    }

    pub(super) async fn decode_log(&mut self, raw: RpcLog) -> Result<Option<DecodedEvent>> {
        let contract_address = parse_address(
            raw.address
                .as_deref()
                .ok_or_else(|| anyhow!("Drake log is missing address"))?,
        )?;
        let contract_key = address_hex(&contract_address);
        let contract_kind = if contract_address == self.config.trading_address {
            ContractKind::Trading
        } else if self.order_book_markets.contains_key(&contract_key) {
            ContractKind::OrderBook
        } else {
            bail!("received Drake log for unconfigured contract {contract_key}");
        };

        let block_number = parse_hex_u64(&raw.block_number)?;
        let transaction_index = parse_hex_u64(&raw.transaction_index)?;
        let log_index = parse_hex_u64(&raw.log_index)?;
        let transaction_hash = parse_hash32(&raw.transaction_hash)?;
        let block_hash = raw.block_hash.as_deref().map(parse_hash32).transpose()?;
        let timestamp_ns = if let Some(block_timestamp) = raw.block_timestamp.as_deref() {
            hex_seconds_to_ns(block_timestamp)?
        } else {
            self.block_info(block_number).await?.timestamp_ns
        };
        let topic0 = raw
            .topics
            .first()
            .map(|topic| topic.to_ascii_lowercase())
            .ok_or_else(|| anyhow!("Drake log missing topic0"))?;
        let words = abi_words(&raw.data)?;
        let Some(payload) = decode_payload(contract_kind, &topic0, &raw.topics, &words)? else {
            return Ok(None);
        };
        Ok(Some(DecodedEvent {
            contract_kind,
            contract_address,
            block_number,
            transaction_index,
            log_index,
            timestamp_ns,
            received_timestamp_ns: raw.received_timestamp_ns.unwrap_or(timestamp_ns),
            transaction_hash,
            block_hash,
            payload,
        }))
    }

    pub(super) fn apply_event(&mut self, event: DecodedEvent) -> Result<()> {
        let Some(market_id) = self.market_id_for_event(&event) else {
            self.record_unknown_order(event.payload.order_id(), &event);
            return Ok(());
        };
        if !self.markets.contains_key(&market_id) {
            self.record_unconfigured_market(market_id, &event);
            return Ok(());
        }
        let should_write = self.should_write_timestamp(event.timestamp_ns);
        let market = self
            .markets
            .get_mut(&market_id)
            .ok_or_else(|| anyhow!("missing Drake market {market_id}"))?;
        let avro_value = if should_write {
            Some(build_order_event_avro(&event, market)?)
        } else {
            None
        };
        let live_updates = if should_write {
            Some(market.live_event_updates(&event))
        } else {
            None
        };
        market.last_position = Some(PersistedPosition::from_event(&event));

        match &event.payload {
            EventPayload::LimitOrderCreated(created) => market.insert_order(&event, created),
            EventPayload::LimitOrderModified(modified) => {
                if !market.orders.contains_key(&modified.order_id) {
                    eprintln!(
                        "Drake LimitOrderModified for unknown order {} on {}",
                        modified.order_id, market.config.symbol
                    );
                }
                market.modify_order(&event, modified);
            }
            EventPayload::OrderCancelled(cancelled) => {
                if !market.remove_order(cancelled.order_id) {
                    eprintln!(
                        "Drake OrderCancelled for unknown order {} on {}",
                        cancelled.order_id, market.config.symbol
                    );
                }
            }
            EventPayload::MakerOrderMatched(fill) => {
                if !market.orders.contains_key(&fill.order_id) {
                    eprintln!(
                        "Drake MakerOrderMatched for unknown order {} on {}",
                        fill.order_id, market.config.symbol
                    );
                }
                market.fill_order(&event, fill);
            }
            EventPayload::OrderRejectedAndRemoved(rejected) => {
                if !market.remove_order(rejected.order_id) {
                    eprintln!(
                        "Drake OrderRejectedAndRemoved for unknown order {} on {}",
                        rejected.order_id, market.config.symbol
                    );
                }
            }
            EventPayload::OrderStateChanged(changed)
                if changed.new_state == TERMINAL_ORDER_STATE =>
            {
                if !market.remove_order(changed.order_id) {
                    eprintln!(
                        "Drake OrderStateChanged terminal removal for unknown order {} on {}",
                        changed.order_id, market.config.symbol
                    );
                }
            }
            EventPayload::TakerOrderExecuted(_)
            | EventPayload::TriggerOrderCreated(_)
            | EventPayload::OrderStateChanged(_)
            | EventPayload::OrderSkipped(_) => {}
        }

        if let Some(avro_value) = avro_value {
            market
                .event_writer
                .append(event.timestamp_ns, avro_value)
                .with_context(|| {
                    format!(
                        "failed to append Drake order event for {}",
                        market.config.symbol
                    )
                })?;
            if let Some(live_updates) = live_updates {
                match live_updates {
                    Ok(updates) if !updates.is_empty() => {
                        market.publish_live_updates(
                            event.timestamp_ns,
                            event.received_timestamp_ns,
                            updates,
                        );
                    }
                    Ok(_) => {}
                    Err(error) => eprintln!(
                        "failed to build Drake live market-data update for {}: {error:#}",
                        market.config.symbol
                    ),
                }
            }
        }
        Ok(())
    }

    fn market_id_for_event(&self, event: &DecodedEvent) -> Option<u64> {
        event.payload.market_id().or_else(|| {
            let order_id = event.payload.order_id();
            self.markets.iter().find_map(|(market_id, market)| {
                market.orders.contains_key(&order_id).then_some(*market_id)
            })
        })
    }

    pub(super) fn emit_snapshots_through(&mut self, target_minute_ns: i64) -> Result<()> {
        let write_start_ns = self.config.write_start_ns;
        let write_end_ns = self.config.write_end_ns;
        for market in self.markets.values_mut() {
            while market.next_snapshot_boundary(target_minute_ns) {
                let snapshot_time = market
                    .last_snapshot_minute_ns
                    .expect("snapshot boundary set");
                if should_write_timestamp(snapshot_time, write_start_ns, write_end_ns) {
                    let snapshot_value = build_snapshot_avro(snapshot_time, market)?;
                    market
                        .snapshot_writer
                        .append(snapshot_time, snapshot_value)
                        .with_context(|| {
                            format!(
                                "failed to append Drake orderbook snapshot for {}",
                                market.config.symbol
                            )
                        })?;
                    market.publish_live_snapshot(snapshot_time);
                }
            }
        }
        Ok(())
    }
}
