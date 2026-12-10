//! Bitget v3 public market-data recorder for Spot and USDT-settled perpetual
//! futures.
//!
//! Each category (`spot` or `perp`) runs on its own WebSocket connection to
//! `wss://ws.bitget.com/v3/ws/public`, subscribing to `books50` (20 ms cadence,
//! 50-level-per-side snapshot + `seq`/`pseq` incremental diffs; or `books` for
//! full depth at 50 ms) and `publicTrade`.
//!
//! A local order book per market verifies `seq`/`pseq` sequence continuity,
//! resubscribes on a gap to trigger a fresh `action: "snapshot"`, and writes a
//! periodic minute book image so replay can seed close to any start time.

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
use crate::local_book::{PrevSequenceCheck, SequencedLocalBook};
use crate::recorded_instruments::RECORDED_INSTRUMENTS_ENV;
use crate::recorder_common::{
    IMAGE_TICK, ShutdownSignal, next_image_ns, now_timestamp_ns, optional_long_value,
    periodic_images_enabled,
};
use crate::recorder_websocket::{ReadyFrames, connect_websocket};
use crate::rotating_writer::{RotatingAvroWriter, RotatingWriterSpec};
use anyhow::{Context, Result, bail};
use apache_avro::{Codec, Schema, types::Value};
use config::{Config, MarketConfig};
use dotenvy::dotenv;
use futures_util::{Sink, SinkExt, StreamExt, future::try_join_all};
use monte_venues::bitget::{self, Category};
use parse::{BitgetPayload, BookUpdate, ParsedMessage, ParsedTrade, parse_message};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::time::{Duration, Instant, interval, sleep_until};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

/// Exit if no WebSocket frame arrives within 3x the 20 s ping cadence so the
/// service manager restarts a silently half-open connection.
const SILENCE_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });
/// Consecutive book sequence gaps on one market before exiting with an error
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
        Schema::parse_str(include_str!("../../schemas/bitget_market_event.avsc"))
            .context("failed to parse Bitget Avro schema")?,
    ));
    let apps = CategoryApp::from_config(config, schema)?;
    try_join_all(apps.into_iter().map(CategoryApp::run)).await?;
    Ok(())
}

struct CategoryApp {
    category: Category,
    ws_url: String,
    book_channel: String,
    data_dir: PathBuf,
    avro_codec: Codec,
    segment_duration: Option<Duration>,
    run_seconds: Option<Duration>,
    schema: &'static Schema,
    markets: HashMap<String, MarketRuntime>,
    resubscribe: Vec<String>,
    min_event_timestamp_ns: i64,
    publisher: BestEffortNatsPublisher,
    publisher_session_id: String,
}

impl CategoryApp {
    fn from_config(config: Config, schema: &'static Schema) -> Result<Vec<Self>> {
        let lookback_ns = config.initial_lookback.as_nanos().min(i64::MAX as u128) as i64;
        let recording_start_ns = now_timestamp_ns()?;
        let min_event_timestamp_ns = recording_start_ns.saturating_sub(lookback_ns);
        let publisher = BestEffortNatsPublisher::from_env("bitget-market-data-writer");
        let publisher_session_id = new_publisher_session_id("bitget");
        let mut apps = Vec::new();
        for category in [Category::Spot, Category::Perp] {
            let markets = config
                .markets
                .iter()
                .filter(|market| market.category == category)
                .map(|market| {
                    Ok((
                        market.venue_symbol.clone(),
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
                book_channel: config.book_channel.clone(),
                data_dir: config.data_dir.clone(),
                avro_codec: config.avro_codec.codec(),
                segment_duration: config.segment_duration,
                run_seconds: config.run_seconds,
                schema,
                markets,
                resubscribe: Vec::new(),
                min_event_timestamp_ns,
                publisher: publisher.clone(),
                publisher_session_id: publisher_session_id.clone(),
            });
        }
        if apps.is_empty() {
            bail!("the recorded instruments list no Bitget market");
        }
        Ok(apps)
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

        let symbols: Vec<String> = self.markets.keys().cloned().collect();
        self.subscribe(&mut ws, &symbols).await?;

        let stop_at = self.run_seconds.map(|duration| Instant::now() + duration);
        let mut last_message = Instant::now();
        let heartbeat_period = Duration::from_secs(20);
        let mut heartbeat =
            tokio::time::interval_at(Instant::now() + heartbeat_period, heartbeat_period);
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
                            "Bitget {} websocket silent for {:?}",
                            self.category.as_str(),
                            last_message.elapsed()
                        );
                    }
                    self.close_expired_writers(now_timestamp_ns()?)?;
                }
                _ = image_tick.tick(), if periodic_images_enabled() => {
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
                    ws.send(Message::Text("ping".into()))
                        .await
                        .with_context(|| format!("failed to send Bitget {} ping", self.category.as_str()))?;
                }
                message = ws.next() => {
                    let mut ready = ReadyFrames::new();
                    let mut frame = (message, receive_clock.last_read_ns());
                    loop {
                        let (message, received_timestamp_ns) = frame;
                        let Some(message) = message else {
                            bail!("Bitget websocket closed for {}", self.category.as_str());
                        };
                        last_message = Instant::now();
                        match message.context("Bitget websocket error")? {
                            Message::Text(text) => self.handle_text(&text, received_timestamp_ns)?,
                            Message::Binary(bytes) => {
                                let text = std::str::from_utf8(&bytes)
                                    .context("Bitget websocket binary message is not UTF-8")?;
                                self.handle_text(text, received_timestamp_ns)?;
                            }
                            Message::Ping(payload) => {
                                ws.send(Message::Pong(payload))
                                    .await
                                    .context("failed to send Bitget pong")?;
                            }
                            Message::Close(frame) => bail!(
                                "Bitget {} websocket closed by the venue: {frame:?}",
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

    async fn subscribe<S>(&self, ws: &mut S, symbols: &[String]) -> Result<()>
    where
        S: Sink<Message, Error = WsError> + Unpin,
    {
        let inst_type = self.category.ws_inst_type();
        let mut args = Vec::with_capacity(symbols.len() * 2);
        for symbol in symbols {
            args.push(json!({
                "instType": inst_type,
                "topic": self.book_channel,
                "symbol": symbol,
            }));
            args.push(json!({
                "instType": inst_type,
                "topic": "publicTrade",
                "symbol": symbol,
            }));
        }
        // Keep each subscribe frame well below Bitget's 4096-byte frame limit.
        for chunk in args.chunks(20) {
            self.send_ws(ws, json!({ "op": "subscribe", "args": chunk }))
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
        let symbols = std::mem::take(&mut self.resubscribe);
        let inst_type = self.category.ws_inst_type();
        let args: Vec<serde_json::Value> = symbols
            .iter()
            .map(|symbol| {
                json!({
                    "instType": inst_type,
                    "topic": self.book_channel,
                    "symbol": symbol,
                })
            })
            .collect();
        for chunk in args.chunks(20) {
            self.send_ws(ws, json!({ "op": "unsubscribe", "args": chunk }))
                .await?;
            self.send_ws(ws, json!({ "op": "subscribe", "args": chunk }))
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
            .with_context(|| format!("failed to send Bitget {} request", self.category.as_str()))
    }

    async fn refresh_config<S>(&mut self, ws: &mut S, new_config: Config) -> Result<()>
    where
        S: Sink<Message, Error = WsError> + Unpin,
    {
        if new_config.ws_url_for(self.category) != self.ws_url
            || new_config.book_channel != self.book_channel
        {
            eprintln!(
                "Bitget websocket or book channel changed; restart required to apply settings"
            );
            return Ok(());
        }
        let new_markets: Vec<MarketConfig> = new_config
            .markets
            .into_iter()
            .filter(|m| m.category == self.category && !self.markets.contains_key(&m.venue_symbol))
            .collect();
        if new_markets.is_empty() {
            return Ok(());
        }
        let recording_start_ns = now_timestamp_ns()?;
        let mut added_symbols = Vec::with_capacity(new_markets.len());
        for market in new_markets {
            let symbol = market.venue_symbol.clone();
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
            self.markets.insert(symbol.clone(), runtime);
            added_symbols.push(symbol);
        }
        self.subscribe(ws, &added_symbols).await?;
        eprintln!(
            "hot-added Bitget {} markets: {}",
            self.category.as_str(),
            added_symbols.join(", ")
        );
        Ok(())
    }

    fn handle_text(&mut self, text: &str, received_timestamp_ns: i64) -> Result<()> {
        match parse_message(text)? {
            ParsedMessage::Control => Ok(()),
            ParsedMessage::Error(err) => {
                bail!("Bitget {} websocket error: {err}", self.category.as_str())
            }
            ParsedMessage::Books(books) => {
                for book in books {
                    self.handle_book(book, received_timestamp_ns)?;
                }
                Ok(())
            }
            ParsedMessage::Trades(trades) => self.handle_trades(trades, received_timestamp_ns),
        }
    }

    fn handle_book(&mut self, update: BookUpdate, received_timestamp_ns: i64) -> Result<()> {
        let Some(market) = self.markets.get_mut(&update.venue_symbol) else {
            return Ok(());
        };
        if update.snapshot {
            market.book.reset(&update.bids, &update.asks, update.seq);
            market.last_book_received_ns = Some(received_timestamp_ns);
            market.next_image_ns = Some(next_image_ns(received_timestamp_ns));
            market.append_event(
                update.timestamp_ns,
                update.event_timestamp_ns,
                received_timestamp_ns,
                Some(update.seq),
                BitgetPayload::Snapshot {
                    bids: update.bids,
                    asks: update.asks,
                },
            )?;
            return Ok(());
        }
        if !market.book.is_synced() {
            return Ok(());
        }
        match market.book.check_prev_sequence(update.pseq, update.seq) {
            None | Some(PrevSequenceCheck::Stale) => return Ok(()),
            Some(PrevSequenceCheck::Gap {
                expected_prev,
                got_prev,
            }) => {
                let got_pseq = got_prev.unwrap_or(-1);
                market.consecutive_gaps += 1;
                if market.consecutive_gaps >= MAX_CONSECUTIVE_GAPS {
                    bail!(
                        "Bitget {} {} {} hit {} consecutive sequence gaps (expected pseq={expected_prev}, got pseq={got_pseq}, seq={})",
                        self.category.as_str(),
                        update.venue_symbol,
                        self.book_channel,
                        market.consecutive_gaps,
                        update.seq
                    );
                }
                eprintln!(
                    "Bitget {} {} {} sequence gap ({}/{}): expected pseq={expected_prev}, got pseq={got_pseq} (seq={}); resubscribing",
                    self.category.as_str(),
                    update.venue_symbol,
                    self.book_channel,
                    market.consecutive_gaps,
                    MAX_CONSECUTIVE_GAPS,
                    update.seq
                );
                market.book.invalidate();
                market.next_image_ns = None;
                market.last_book_received_ns = None;
                // Emit an empty snapshot marker so live and replay consumers
                // unseed the book until the resubscribe snapshot arrives.
                market.append_event(
                    update.timestamp_ns,
                    update.event_timestamp_ns,
                    received_timestamp_ns,
                    None,
                    BitgetPayload::Snapshot {
                        bids: Vec::new(),
                        asks: Vec::new(),
                    },
                )?;
                if !self.resubscribe.contains(&update.venue_symbol) {
                    self.resubscribe.push(update.venue_symbol);
                }
                return Ok(());
            }
            Some(PrevSequenceCheck::Apply) => {
                market.consecutive_gaps = 0;
                market.last_book_received_ns = Some(received_timestamp_ns);
            }
        }
        let timestamp_ns = update.timestamp_ns;
        let event_timestamp_ns = update.event_timestamp_ns;
        let seq = update.seq;
        let changes = update.into_changes();
        market.book.apply(&changes, seq);
        if changes.is_empty() {
            return Ok(());
        }
        market.append_event(
            timestamp_ns,
            event_timestamp_ns,
            received_timestamp_ns,
            Some(seq),
            BitgetPayload::L2Update { changes },
        )
    }

    fn handle_trades(
        &mut self,
        trades: Vec<ParsedTrade>,
        received_timestamp_ns: i64,
    ) -> Result<()> {
        for trade in trades {
            if trade.timestamp_ns < self.min_event_timestamp_ns {
                continue;
            }
            let Some(market) = self.markets.get_mut(&trade.venue_symbol) else {
                continue;
            };
            market.append_event(
                trade.timestamp_ns,
                trade.event_timestamp_ns,
                received_timestamp_ns,
                None,
                BitgetPayload::Trade {
                    side: trade.side,
                    price: trade.price,
                    size: trade.size,
                    trade_id: trade.trade_id,
                    extra: (),
                },
            )?;
        }
        Ok(())
    }

    fn write_due_images(&mut self, now_ns: i64) -> Result<()> {
        for market in self.markets.values_mut() {
            if !market.book.is_synced()
                || market.next_image_ns.is_none_or(|due_ns| now_ns < due_ns)
            {
                continue;
            }
            let Some(last_received_ns) = market.last_book_received_ns else {
                continue;
            };
            market.next_image_ns = Some(next_image_ns(now_ns));
            let (bids, asks) = market.book.image();
            // Synthetic minute image: timestamp_ns == received_timestamp_ns so
            // replay::venue_time returns None, and event_timestamp_ns is None.
            market.append_minute_image(
                now_ns,
                last_received_ns,
                market.book.last_update_id(),
                BitgetPayload::Snapshot { bids, asks },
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
    book: SequencedLocalBook,
    consecutive_gaps: u32,
    next_image_ns: Option<i64>,
    last_book_received_ns: Option<i64>,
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
                bitget::VENUE,
                &config.instrument_symbol,
                Some(config.category.as_str()),
                publisher_session_id,
            ),
        );
        let writer = RotatingAvroWriter::spawn(
            "bitget-avro-writer",
            RotatingWriterSpec {
                schema,
                codec,
                dataset_dir: data_dir.join(config.category.as_str()).join("events"),
                market_dir: config.venue_symbol.clone(),
                metadata: vec![
                    ("dataset_kind".to_string(), "events".to_string()),
                    ("exchange".to_string(), "bitget".to_string()),
                    ("category".to_string(), config.category.as_str().to_string()),
                    ("venue_symbol".to_string(), config.venue_symbol.clone()),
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
                label: "Bitget",
            },
        )?;
        Ok(Self {
            config,
            book: SequencedLocalBook::default(),
            consecutive_gaps: 0,
            next_image_ns: None,
            last_book_received_ns: None,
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
        payload: BitgetPayload,
    ) -> Result<()> {
        self.append_event_with_live_time(
            timestamp_ns,
            event_timestamp_ns,
            received_timestamp_ns,
            timestamp_ns,
            received_timestamp_ns,
            source_sequence,
            payload,
        )
    }

    fn append_minute_image(
        &mut self,
        now_ns: i64,
        live_received_ns: i64,
        source_sequence: Option<i64>,
        payload: BitgetPayload,
    ) -> Result<()> {
        self.append_event_with_live_time(
            now_ns,
            None,
            now_ns,
            live_received_ns,
            live_received_ns,
            source_sequence,
            payload,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn append_event_with_live_time(
        &mut self,
        timestamp_ns: i64,
        event_timestamp_ns: Option<i64>,
        received_timestamp_ns: i64,
        live_timestamp_ns: i64,
        live_received_timestamp_ns: i64,
        source_sequence: Option<i64>,
        payload: BitgetPayload,
    ) -> Result<()> {
        let updates = payload.live_updates(ArchivedTradeSide::Aggressor);
        let sequence_number = self.live.add(
            live_timestamp_ns,
            live_received_timestamp_ns,
            source_sequence,
            updates,
        );
        let category = self.config.category.as_str().to_string();
        let venue_symbol = self.config.venue_symbol.clone();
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
                ("venueSymbol".to_string(), Value::String(venue_symbol)),
                ("symbol".to_string(), Value::String(symbol)),
                ("payload".to_string(), payload_value),
            ])
        });
        Ok(())
    }
}
