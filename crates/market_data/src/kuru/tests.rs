use super::*;
use chrono::Timelike;

#[test]
fn window_floor_aligns_to_midnight_utc() {
    let ts = Utc
        .with_ymd_and_hms(2026, 5, 27, 5, 17, 42)
        .single()
        .unwrap()
        .timestamp_nanos_opt()
        .unwrap();
    let floored = floor_to_window_start(ts);
    let dt = Utc.timestamp_nanos(floored);
    assert_eq!(dt.hour(), 3);
    assert_eq!(dt.minute(), 0);
    assert_eq!(dt.second(), 0);
}

#[test]
fn scale_rounding_matches_expected_examples() {
    let raw = BigUint::from(2_461_900u64);
    let scale = BigUint::from(100_000_000u64);
    let scaled = round_to_scale_6(&raw, &scale);
    assert_eq!(scaled.to_str_radix(10), "24619");
}

#[test]
fn parses_market_data_config_markets() {
    let config: KuruMarketDataConfigFile = serde_json::from_str(
        r#"{
          "markets": [
            {
              "symbol": "MON/USDC",
              "address": "0x065c9d28e428a0db40191a54d33d5b7c71a9c394"
            },
            {
              "symbol": "WETH/USDC",
              "address": "0xa6aFD386135B7D41A6C40C525abC4A1019b0D132"
            }
          ]
        }"#,
    )
    .unwrap();

    let markets = market_configs_from_file(&config.markets).unwrap();
    assert_eq!(markets.len(), 2);
    assert_eq!(markets[0].symbol, "MON/USDC");
    assert_eq!(
        address_hex(&markets[1].address),
        "0xa6afd386135b7d41a6c40c525abc4a1019b0d132"
    );
}

#[test]
fn decodes_flipped_order_created_as_order_created() {
    let data_words = abi_words(
        "0x\
         0000000000000000000000000000000000000000000000000000000002ec7130\
         0000000000000000000000000000000000000000000000000000000000000000\
         000000000000000000000000f7fb0e8ee62d9fcb03400da745ca6e7bf3ca4a09\
         000000000000000000000000000000000000000000000000000001e264acb54f\
         000000000000000000000000000000000000000000000000000000000024eb2c\
         000000000000000000000000000000000000000000000000000000000024ed20\
         0000000000000000000000000000000000000000000000000000000000000001",
    )
    .unwrap();

    let payload =
        decode_flip_order_created_payload(&data_words, FLIPPED_ORDER_CREATED_TOPIC0).unwrap();
    match payload {
        EventPayload::OrderCreated {
            source_event_type,
            order_id,
            owner,
            side,
            price_raw,
            size_raw,
            flipped_id,
            flipped_price_raw,
        } => {
            assert_eq!(source_event_type, SourceEventType::FlippedOrderCreated);
            assert_eq!(order_id, 49_049_904);
            assert_eq!(
                address_hex(&owner),
                "0xf7fb0e8ee62d9fcb03400da745ca6e7bf3ca4a09"
            );
            assert_eq!(side, Side::Buy);
            assert_eq!(price_raw, 2_419_500);
            assert_eq!(size_raw, BigUint::from(2_071_863_276_879u64));
            assert_eq!(flipped_id, 0);
            assert_eq!(flipped_price_raw, 2_420_000);
        }
        _ => panic!("expected normalized OrderCreated payload"),
    }
}

#[test]
fn snapshot_metadata_uses_last_applied_market_position() {
    let market_cfg = MarketConfig {
        symbol: "MON/USDC".to_string(),
        address: [0; 20],
    };
    let schema: &'static Schema = Box::leak(Box::new(
        Schema::parse_str(include_str!("../../schemas/kuru_orderbook_snapshot.avsc")).unwrap(),
    ));
    let incremental_writer = RotatingAvroWriter::new(
        DatasetKind::Snapshot,
        schema,
        Codec::Null,
        PathBuf::from("unused"),
        &market_cfg,
        None,
        None,
    );
    let snapshot_writer = RotatingAvroWriter::new(
        DatasetKind::Snapshot,
        schema,
        Codec::Null,
        PathBuf::from("unused"),
        &market_cfg,
        None,
        None,
    );
    let market = MarketRuntime {
        config: market_cfg,
        params: MarketParams {
            price_precision: 100_000_000,
            size_precision: BigUint::from(1_000_000_000u64),
        },
        publisher: BestEffortNatsPublisher::disabled(),
        publisher_session_id: "test-session".to_string(),
        live_sequence_number: 0,
        orders: HashMap::new(),
        normalizer: KuruBookState::default(),
        last_position: Some(PersistedPosition {
            block_number: 82779718,
            transaction_index: 2,
            log_index: 2,
            transaction_hash_hex: format!("0x{}", "11".repeat(32)),
            block_hash_hex: None,
        }),
        last_snapshot_minute_ns: Some(1_782_061_500_000_000_000),
        incremental_writer,
        snapshot_writer,
    };

    let value = build_snapshot_avro(1_782_061_500_000_000_000, &market).unwrap();
    let fields = match value {
        Value::Record(fields) => fields,
        other => panic!("expected snapshot record, got {other:?}"),
    };

    assert_eq!(optional_long(&fields, "lastBlockNumber"), Some(82779718));
    assert_eq!(optional_long(&fields, "lastLogIndex"), Some(2));
}

#[test]
fn background_writer_flush_waits_for_queued_appends() {
    let temp_dir = std::env::temp_dir().join(format!(
        "algo-mm-kuru-bg-writer-{}",
        Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let market_cfg = MarketConfig {
        symbol: "MON/USDC".to_string(),
        address: [9; 20],
    };
    let schema: &'static Schema = Box::leak(Box::new(
        Schema::parse_str(include_str!("../../schemas/kuru_market_event.avsc")).unwrap(),
    ));
    let timestamp_ns = 1_782_061_500_000_000_000;
    let params = MarketParams {
        price_precision: 100_000_000,
        size_precision: BigUint::from(1_000_000_000u64),
    };
    let event = DecodedEvent {
        market_address: market_cfg.address,
        block_number: 82779718,
        transaction_index: 2,
        log_index: 2,
        timestamp_ns,
        received_timestamp_ns: timestamp_ns + 1,
        transaction_hash: [1; 32],
        block_hash: None,
        payload: EventPayload::OrderCreated {
            source_event_type: SourceEventType::OrderCreated,
            order_id: 42,
            owner: [2; 20],
            side: Side::Buy,
            price_raw: 1_000_000,
            size_raw: BigUint::from(2_000_000_000u64),
            flipped_id: 0,
            flipped_price_raw: 0,
        },
    };
    let value = build_incremental_avro(&event, &params).unwrap();

    let mut writer = RotatingAvroWriter::new_background(
        DatasetKind::Incremental,
        schema,
        Codec::Null,
        temp_dir.clone(),
        &market_cfg,
        None,
        None,
    )
    .unwrap();
    writer.append(timestamp_ns, value).unwrap();
    writer.flush().unwrap();

    let state = writer.current_file_state().unwrap().unwrap();
    let expected_window_start_ns = floor_to_window_start(timestamp_ns);
    assert_eq!(state.window_start_ns, expected_window_start_ns);
    let expected_path = market_window_dir(
        &temp_dir.join(DatasetKind::Incremental.as_str()),
        &market_cfg.address,
        expected_window_start_ns,
    )
    .join(format!("{expected_window_start_ns}.avro"));
    assert!(expected_path.exists(), "{}", expected_path.display());

    writer.close().unwrap();
    let _ = std::fs::remove_dir_all(temp_dir);
}

fn optional_long(fields: &[(String, Value)], name: &str) -> Option<i64> {
    let value = fields
        .iter()
        .find_map(|(field_name, value)| (field_name == name).then_some(value))?;
    match value {
        Value::Union(_, value) => match value.as_ref() {
            Value::Long(value) => Some(*value),
            Value::Null => None,
            other => panic!("expected optional long for {name}, got {other:?}"),
        },
        other => panic!("expected optional long for {name}, got {other:?}"),
    }
}
