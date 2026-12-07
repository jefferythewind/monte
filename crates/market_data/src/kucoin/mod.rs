//! KuCoin UTA public market-data recorder for Spot and linear perpetual
//! futures.
//!
//! Each category (`spot` or `perp`) runs on its own WebSocket connection
//! (`wss://x-push-spot.kucoin.com` for spot, `wss://x-push-futures.kucoin.com`
//! for futures), subscribing to `obu` (`depth: "increment@10ms"`, 500-level
//! in-band snapshot + 10 ms incremental deltas) and `trade`.
//!
//! A local order book per market verifies OBU `O`/`C` sequence continuity,
//! resubscribes on a gap to trigger a fresh `snapshot`, and writes a periodic
//! minute book image so replay can seed close to any start time.

mod config;
mod parse;
#[cfg(test)]
mod tests;

use crate::background_avro_writer::BackgroundAvroWriter;
use crate::config_refresh::{recv_refresh, spawn_config_watcher};
use crate::level_events::ArchivedTradeSide;
use crate::live_publish::{
    BestEffortNatsPublisher, LiveBatcher, LiveEnvelopeHeader, new_publisher_session_id,
};
use crate::local_book::{SequenceCheck, SequencedLocalBook as LocalBook};
use crate::recorded_instruments::RECORDED_INSTRUMENTS_ENV;
use crate::recorder_common::{
    IMAGE_TICK, ShutdownSignal, next_image_ns, now_timestamp_ns, optional_long_value,
};
use crate::recorder_websocket::{ReadyFrames, connect_websocket};
use crate::rotating_writer::{RotatingAvroWriter, RotatingWriterSpec};
use anyhow::{Context, Result, bail};
use apache_avro::{Codec, Schema, types::Value};
use config::{Config, MarketConfig};
use dotenvy::dotenv;
use futures_util::{Sink, SinkExt, StreamExt, future::try_join_all};
use monte_venues::kucoin::{self, Category};
use parse::{KucoinPayload, ObuUpdate, ParsedMessage, ParsedTrade, parse_message};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::time::{Duration, Instant, interval, sleep_until};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

/// Default client ping period (matches KuCoin UTA's `pingInterval: 18000`).
const DEFAULT_HEARTBEAT_PERIOD: Duration = Duration::from_secs(18);
/// Exit if no WebSocket frame arrives within ~3x the 18 s ping cadence so the
/// service manager restarts a silently half-open connection.
const SILENCE_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });
/// Consecutive OBU sequence gaps on one market before exiting with an error
/// rather than resubscribing forever.
const MAX_CONSECUTIVE_GAPS: u32 = 3;

pub async fn run_from_env() -> Result<()> {
    dotenv().ok();

    let config = Config::from_env().await?;
    match config.category {
        Some(category) => crate::archive_lock::claim_category(&config.data_dir, category.as_str())?,
        None => crate::archive_lock::claim(&config.data_dir)?,
    }
    let schema = Box::leak(Box::new(
        Schema::parse_str(include_str!("../../schemas/kucoin_market_event.avsc"))
            .context("failed to parse KuCoin Avro schema")?,
    ));
    let apps = CategoryApp::from_config(config, schema)?;
    try_join_all(apps.into_iter().map(CategoryApp::run)).await?;
    Ok(())
}

struct CategoryApp {
    category: Category,
    ws_url: String,
    obu_depth: String,
    data_dir: PathBuf,
    avro_codec: Codec,
    segment_duration: Option<Duration>,
    run_seconds: Option<Duration>,
    schema: &'static Schema,
    markets: HashMap<String, MarketRuntime>,
    resubscribe: Vec<String>,
    next_request_id: u64,
    min_event_timestamp_ns: i64,
    publisher: BestEffortNatsPublisher,
    publisher_session_id: String,
}

impl CategoryApp {
    fn from_config(config: Config, schema: &'static Schema) -> Result<Vec<Self>> {
        let lookback_ns = config.initial_lookback.as_nanos().min(i64::MAX as u128) as i64;
        let recording_start_ns = now_timestamp_ns()?;
        let min_event_timestamp_ns = recording_start_ns.saturating_sub(lookback_ns);
        let publisher = BestEffortNatsPublisher::from_env("kucoin-market-data-writer");
        let publisher_session_id = new_publisher_session_id("kucoin");
        let mut apps = Vec::new();
        for category in [Category::Spot, Category::Perp] {
            let markets = config
                .markets
                .iter()
                .filter(|market| market.category == category)
                .map(|market| {
                    Ok((
                        market.pair.clone(),
                        MarketRuntime::new(
                            market.clone(),
                            schema,
                            config.avro_codec.codec(),
                            config.data_dir.clone(),
                            recording_start_ns,
                            config.segment_duration,
                            publisher.clone(),
                            &publisher_session_id,
                        )?,
                    ))
                })
                .collect::<Result<HashMap<_, _>>>()?;
            if markets.is_empty() {
                continue;
            }
            apps.push(Self {
                category,
                ws_url: config.ws_url_for(category).to_string(),
                obu_depth: config.obu_depth.clone(),
                data_dir: config.data_dir.clone(),
                avro_codec: config.avro_codec.codec(),
                segment_duration: config.segment_duration,
                run_seconds: config.run_seconds,
                schema,
                markets,
                resubscribe: Vec::new(),
                next_request_id: 1,
                min_event_timestamp_ns,
                publisher: publisher.clone(),
                publisher_session_id: publisher_session_id.clone(),
            });
        }
        if apps.is_empty() {
            bail!("the recorded instruments list no KuCoin market");
        }
        Ok(apps)
    }

    fn alloc_request_id(&mut self) -> String {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1);
        id.to_string()
    }

    async fn run(mut self) -> Result<()> {
        let result = self.run_loop().await;
        let flush_result = self.flush_live();
        let close_result = self.close_writers();
        result.and(flush_result).and(close_result)
    }

    async fn run_loop(&mut self) -> Result<()> {
        let mut shutdown = ShutdownSignal::new()?;
        let (mut ws, receive_clock) = connect_websocket(&self.ws_url)
            .await
            .with_context(|| format!("failed to connect {}", self.ws_url))?;

        let mut pairs: Vec<String> = self.markets.keys().cloned().collect();
        pairs.sort();
        self.subscribe(&mut ws, &pairs).await?;

        let stop_at = self.run_seconds.map(|duration| Instant::now() + duration);
        let mut last_message = Instant::now();
        let mut heartbeat = tokio::time::interval_at(
            Instant::now() + DEFAULT_HEARTBEAT_PERIOD,
            DEFAULT_HEARTBEAT_PERIOD,
        );
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut image_tick = interval(IMAGE_TICK);
        image_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut rotate_tick = interval(Duration::from_secs(1));
        rotate_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut config_refresh =
            spawn_config_watcher(&[RECORDED_INSTRUMENTS_ENV], Config::from_env)?;

        loop {
            tokio::select! {
                _ = rotate_tick.tick() => {
                    if last_message.elapsed() > SILENCE_LIMIT {
                        bail!(
                            "KuCoin {} websocket silent for {:?}",
                            self.category.as_str(),
                            last_message.elapsed()
                        );
                    }
                    self.close_expired_writers(now_timestamp_ns()?)?;
                }
                _ = image_tick.tick() => {
                    self.write_due_images(now_timestamp_ns()?)?;
                }
                refresh = recv_refresh(&mut config_refresh) => {
                    if let Some(new_config) = refresh {
                        self.refresh_config(&mut ws, new_config).await?;
                    } else {
                        config_refresh = None;
                    }
                }
                _ = shutdown.recv() => break,
                _ = async {
                    if let Some(stop_at) = stop_at {
                        sleep_until(stop_at).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => break,
                _ = heartbeat.tick() => {
                    let id = self.alloc_request_id();
                    let ping = json!({
                        "id": id,
                        "type": "ping",
                    });
                    ws.send(Message::Text(ping.to_string().into()))
                        .await
                        .with_context(|| format!("failed to send KuCoin {} ping", self.category.as_str()))?;
                }
                message = ws.next() => {
                    let mut ready = ReadyFrames::new();
                    let mut frame = (message, receive_clock.last_read_ns());
                    loop {
                        let (message, received_timestamp_ns) = frame;
                        let Some(message) = message else {
                            bail!("KuCoin websocket closed for {}", self.category.as_str());
                        };
                        last_message = Instant::now();
                        match message.context("KuCoin websocket error")? {
                            Message::Text(text) => {
                                self.handle_text(&text, received_timestamp_ns, &mut heartbeat)?
                            }
                            Message::Binary(bytes) => {
                                let text = std::str::from_utf8(&bytes)
                                    .context("KuCoin websocket binary message is not UTF-8")?;
                                self.handle_text(text, received_timestamp_ns, &mut heartbeat)?;
                            }
                            Message::Ping(payload) => {
                                ws.send(Message::Pong(payload))
                                    .await
                                    .context("failed to send KuCoin pong")?;
                            }
                            Message::Close(frame) => bail!(
                                "KuCoin {} websocket closed by the venue: {frame:?}",
                                self.category.as_str()
                            ),
                            Message::Pong(_) | Message::Frame(_) => {}
                        }
                        self.resubscribe_lost_books(&mut ws).await?;
                        let Some(next) = ready.next(&mut ws, &receive_clock) else {
                            break;
                        };
                        frame = (next.message, next.received_ns);
                    }
                }
            }
            self.flush_live()?;
        }

        Ok(())
    }

    async fn subscribe<S>(&mut self, ws: &mut S, pairs: &[String]) -> Result<()>
    where
        S: Sink<Message, Error = WsError> + Unpin,
    {
        let trade_type = self.category.uta_trade_type();
        let depth = self.obu_depth.clone();
        for pair in pairs {
            let obu_id = self.alloc_request_id();
            self.send_ws(
                ws,
                json!({
                    "id": obu_id,
                    "action": "SUBSCRIBE",
                    "channel": "obu",
                    "tradeType": trade_type,
                    "symbol": pair,
                    "depth": depth,
                    "rpiFilter": 0,
                }),
            )
            .await?;
            let trade_id = self.alloc_request_id();
            self.send_ws(
                ws,
                json!({
                    "id": trade_id,
                    "action": "SUBSCRIBE",
                    "channel": "trade",
                    "tradeType": trade_type,
                    "symbol": pair,
                }),
            )
            .await?;
        }
        Ok(())
    }

    async fn resubscribe_lost_books<S>(&mut self, ws: &mut S) -> Result<()>
    where
        S: Sink<Message, Error = WsError> + Unpin,
    {
        if self.resubscribe.is_empty() {
            return Ok(());
        }
        let pairs = std::mem::take(&mut self.resubscribe);
        let trade_type = self.category.uta_trade_type();
        let depth = self.obu_depth.clone();
        for pair in pairs {
            let unsub_id = self.alloc_request_id();
            self.send_ws(
                ws,
                json!({
                    "id": unsub_id,
                    "action": "UNSUBSCRIBE",
                    "channel": "obu",
                    "tradeType": trade_type,
                    "symbol": pair,
                    "depth": depth,
                    "rpiFilter": 0,
                }),
            )
            .await?;
            let sub_id = self.alloc_request_id();
            self.send_ws(
                ws,
                json!({
                    "id": sub_id,
                    "action": "SUBSCRIBE",
                    "channel": "obu",
                    "tradeType": trade_type,
                    "symbol": pair,
                    "depth": depth,
                    "rpiFilter": 0,
                }),
            )
            .await?;
        }
        Ok(())
    }

    async fn send_ws<S>(&self, ws: &mut S, body: serde_json::Value) -> Result<()>
    where
        S: Sink<Message, Error = WsError> + Unpin,
    {
        ws.send(Message::Text(body.to_string().into()))
            .await
            .with_context(|| format!("failed to send KuCoin {} request", self.category.as_str()))
    }

    async fn refresh_config<S>(&mut self, ws: &mut S, new_config: Config) -> Result<()>
    where
        S: Sink<Message, Error = WsError> + Unpin,
    {
        if new_config.ws_url_for(self.category) != self.ws_url
            || new_config.obu_depth != self.obu_depth
        {
            eprintln!("KuCoin websocket or OBU depth changed; restart required to apply settings");
            return Ok(());
        }
        let new_markets: Vec<MarketConfig> = new_config
            .markets
            .into_iter()
            .filter(|m| m.category == self.category && !self.markets.contains_key(&m.pair))
            .collect();
        if new_markets.is_empty() {
            return Ok(());
        }
        let recording_start_ns = now_timestamp_ns()?;
        let mut added_pairs = Vec::with_capacity(new_markets.len());
        for market in new_markets {
            let pair = market.pair.clone();
            let runtime = MarketRuntime::new(
                market,
                self.schema,
                self.avro_codec,
                self.data_dir.clone(),
                recording_start_ns,
                self.segment_duration,
                self.publisher.clone(),
                &self.publisher_session_id,
            )?;
            self.markets.insert(pair.clone(), runtime);
            added_pairs.push(pair);
        }
        self.subscribe(ws, &added_pairs).await?;
        eprintln!(
            "hot-added KuCoin {} markets: {}",
            self.category.as_str(),
            added_pairs.join(", ")
        );
        Ok(())
    }

    fn handle_text(
        &mut self,
        text: &str,
        received_timestamp_ns: i64,
        heartbeat: &mut tokio::time::Interval,
    ) -> Result<()> {
        match parse_message(text)? {
            ParsedMessage::Welcome { ping_interval_ms } => {
                if let Some(ms) = ping_interval_ms {
                    let period = Duration::from_millis(ms)
                        .clamp(Duration::from_secs(5), Duration::from_secs(30));
                    *heartbeat = tokio::time::interval_at(Instant::now() + period, period);
                    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                }
                Ok(())
            }
            ParsedMessage::Control => Ok(()),
            ParsedMessage::Error(err) => {
                bail!("KuCoin {} websocket error: {err}", self.category.as_str())
            }
            ParsedMessage::Obu(obu) => self.handle_obu(obu, received_timestamp_ns),
            ParsedMessage::Trade(trade) => self.handle_trade(trade, received_timestamp_ns),
        }
    }

    fn handle_obu(&mut self, obu: ObuUpdate, received_timestamp_ns: i64) -> Result<()> {
        let Some(market) = self.markets.get_mut(&obu.pair) else {
            return Ok(());
        };
        if obu.full {
            market.book.reset(&obu.bids, &obu.asks, obu.last_seq);
            market.next_image_ns = Some(next_image_ns(received_timestamp_ns));
            market.append_event(
                obu.timestamp_ns,
                obu.event_timestamp_ns,
                received_timestamp_ns,
                Some(obu.last_seq),
                KucoinPayload::Snapshot {
                    bids: obu.bids,
                    asks: obu.asks,
                },
            )?;
            return Ok(());
        }
        if !market.book.is_synced() {
            return Ok(());
        }
        match market.book.check_sequence(obu.first_seq, obu.last_seq) {
            None | Some(SequenceCheck::Stale) => return Ok(()),
            Some(SequenceCheck::Gap {
                expected_next,
                got_first,
            }) => {
                market.consecutive_gaps += 1;
                if market.consecutive_gaps >= MAX_CONSECUTIVE_GAPS {
                    bail!(
                        "KuCoin {} {} OBU hit {} consecutive sequence gaps (expected O <= {expected_next}, got O={got_first}, C={})",
                        self.category.as_str(),
                        obu.pair,
                        market.consecutive_gaps,
                        obu.last_seq
                    );
                }
                eprintln!(
                    "KuCoin {} {} OBU sequence gap ({}/{}): expected O <= {expected_next}, got O={got_first} (C={}); resubscribing",
                    self.category.as_str(),
                    obu.pair,
                    market.consecutive_gaps,
                    MAX_CONSECUTIVE_GAPS,
                    obu.last_seq
                );
                market.book.invalidate();
                market.next_image_ns = None;
                // Emit an empty snapshot marker so live and replay consumers
                // unseed the book until the resubscribe snapshot arrives.
                market.append_event(
                    obu.timestamp_ns,
                    obu.event_timestamp_ns,
                    received_timestamp_ns,
                    None,
                    KucoinPayload::Snapshot {
                        bids: Vec::new(),
                        asks: Vec::new(),
                    },
                )?;
                if !self.resubscribe.contains(&obu.pair) {
                    self.resubscribe.push(obu.pair);
                }
                return Ok(());
            }
            Some(SequenceCheck::Apply) => {
                market.consecutive_gaps = 0;
            }
        }
        let timestamp_ns = obu.timestamp_ns;
        let event_timestamp_ns = obu.event_timestamp_ns;
        let last_seq = obu.last_seq;
        let changes = obu.into_changes();
        market.book.apply(&changes, last_seq);
        if changes.is_empty() {
            return Ok(());
        }
        market.append_event(
            timestamp_ns,
            event_timestamp_ns,
            received_timestamp_ns,
            Some(last_seq),
            KucoinPayload::L2Update { changes },
        )
    }

    fn handle_trade(&mut self, trade: ParsedTrade, received_timestamp_ns: i64) -> Result<()> {
        if trade.timestamp_ns < self.min_event_timestamp_ns {
            return Ok(());
        }
        let Some(market) = self.markets.get_mut(&trade.pair) else {
            return Ok(());
        };
        market.append_event(
            trade.timestamp_ns,
            trade.event_timestamp_ns,
            received_timestamp_ns,
            trade.source_sequence,
            KucoinPayload::Trade {
                side: trade.side,
                price: trade.price,
                size: trade.size,
                trade_id: trade.trade_id,
                extra: (),
            },
        )
    }

    fn write_due_images(&mut self, now_ns: i64) -> Result<()> {
        for market in self.markets.values_mut() {
            if !market.book.is_synced()
                || market.next_image_ns.is_none_or(|due_ns| now_ns < due_ns)
            {
                continue;
            }
            market.next_image_ns = Some(next_image_ns(now_ns));
            let (bids, asks) = market.book.image();
            // Synthetic minute image: timestamp_ns == received_timestamp_ns so
            // replay::venue_time returns None, and event_timestamp_ns is None.
            market.append_event(
                now_ns,
                None,
                now_ns,
                market.book.last_update_id(),
                KucoinPayload::Snapshot { bids, asks },
            )?;
        }
        Ok(())
    }

    fn close_expired_writers(&mut self, now_ns: i64) -> Result<()> {
        for market in self.markets.values_mut() {
            market.writer.close_expired(now_ns)?;
        }
        Ok(())
    }

    fn flush_live(&mut self) -> Result<()> {
        for market in self.markets.values_mut() {
            market.live.flush();
            market.writer.release()?;
        }
        Ok(())
    }

    fn close_writers(&mut self) -> Result<()> {
        for market in self.markets.values_mut() {
            market.writer.close()?;
        }
        Ok(())
    }
}

struct MarketRuntime {
    config: MarketConfig,
    book: LocalBook,
    consecutive_gaps: u32,
    next_image_ns: Option<i64>,
    live: LiveBatcher,
    writer: BackgroundAvroWriter,
}

impl MarketRuntime {
    #[allow(clippy::too_many_arguments)]
    fn new(
        config: MarketConfig,
        schema: &'static Schema,
        codec: Codec,
        data_dir: PathBuf,
        recording_start_ns: i64,
        segment_duration: Option<Duration>,
        publisher: BestEffortNatsPublisher,
        publisher_session_id: &str,
    ) -> Result<Self> {
        let live = LiveBatcher::new(
            publisher,
            LiveEnvelopeHeader::for_market(
                kucoin::VENUE,
                &config.instrument_symbol,
                Some(config.category.as_str()),
                publisher_session_id,
            ),
        );
        let writer = RotatingAvroWriter::spawn(
            "kucoin-avro-writer",
            RotatingWriterSpec {
                schema,
                codec,
                dataset_dir: data_dir.join(config.category.as_str()).join("events"),
                market_dir: config.pair.clone(),
                metadata: vec![
                    ("dataset_kind".to_string(), "events".to_string()),
                    ("exchange".to_string(), "kucoin".to_string()),
                    ("category".to_string(), config.category.as_str().to_string()),
                    ("pair".to_string(), config.pair.clone()),
                    ("symbol".to_string(), config.instrument_symbol.clone()),
                    ("instrument".to_string(), config.instrument.clone()),
                    (
                        "market_definition".to_string(),
                        config.definition_json.clone(),
                    ),
                    ("schema_version".to_string(), "v1".to_string()),
                ],
                recording_start_ns,
                segment_duration,
                label: "KuCoin",
            },
        )?;
        Ok(Self {
            config,
            book: LocalBook::default(),
            consecutive_gaps: 0,
            next_image_ns: None,
            live,
            writer,
        })
    }

    fn append_event(
        &mut self,
        timestamp_ns: i64,
        event_timestamp_ns: Option<i64>,
        received_timestamp_ns: i64,
        source_sequence: Option<i64>,
        payload: KucoinPayload,
    ) -> Result<()> {
        let updates = payload.live_updates(ArchivedTradeSide::Aggressor);
        let sequence_number = self.live.add(
            timestamp_ns,
            received_timestamp_ns,
            source_sequence,
            updates,
        );
        let category = self.config.category.as_str().to_string();
        let pair = self.config.pair.clone();
        let symbol = self.config.instrument_symbol.clone();
        self.writer.hold_with(received_timestamp_ns, move || {
            let event_type = payload.event_type();
            let payload_value = payload.to_avro();
            Value::Record(vec![
                ("eventType".to_string(), event_type),
                ("sequenceNumber".to_string(), Value::Long(sequence_number)),
                (
                    "sourceSequence".to_string(),
                    optional_long_value(source_sequence),
                ),
                (
                    "eventTimestampNs".to_string(),
                    optional_long_value(event_timestamp_ns),
                ),
                ("timestampNs".to_string(), Value::Long(timestamp_ns)),
                (
                    "receivedTimestampNs".to_string(),
                    Value::Long(received_timestamp_ns),
                ),
                ("category".to_string(), Value::String(category)),
                ("pair".to_string(), Value::String(pair)),
                ("symbol".to_string(), Value::String(symbol)),
                ("payload".to_string(), payload_value),
            ])
        });
        Ok(())
    }
}
