use super::*;
use crate::crystal::store::{StoredSnapshot, write_test_file};

fn market(byte: &str) -> CrystalMarket {
    CrystalMarket {
        symbol: format!("M{byte}USDC"),
        address: format!("0x{}", byte.repeat(20)),
        base_decimals: 18,
        quote_decimals: 6,
        scale_factor: "1000000000000000000000".into(),
        distance: 100,
        max_levels: 100,
    }
}

/// A writer stopped partway through publishing a window left market `b` a
/// window behind `a`. Each market resumes from its own newest snapshot: `b`
/// is walked at the block it reached, and `a` at its own later one, which the
/// engine holds it back through.
#[test]
fn each_market_resumes_at_its_own_newest_snapshot() {
    const WINDOW_NS: i64 = 900 * 1_000_000_000;
    let window = |index: i64| {
        let start = 1_699_999_200_000_000_000 + index * WINDOW_NS;
        (start, start + WINDOW_NS)
    };
    let root = std::env::temp_dir().join(format!("crystal-frontier-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (a, b) = (market("11"), market("22"));
    let write = |market: &CrystalMarket, index: i64, block: i64| {
        let snapshot = StoredSnapshot {
            snapshot_timestamp_ns: window(index).0,
            block_number: block,
            block_hash: format!("0x{block:x}"),
            orders: Vec::new(),
        };
        write_test_file(
            &root,
            "snapshot",
            &market.address.to_ascii_lowercase(),
            &[snapshot],
            window(index),
        );
    };
    write(&a, 0, 10);
    write(&a, 1, 20);
    write(&b, 0, 10);

    let config = CrystalConfig {
        router_address: format!("0x{}", "33".repeat(20)),
        markets: vec![a, b],
    };
    let rpc = EvmRpcClient::new("http://127.0.0.1:1".to_owned(), None, 1).unwrap();
    let venue = CrystalVenue::new(config, rpc);
    assert_eq!(
        venue.archived_frontiers(&root).unwrap(),
        vec![Some((20, "0x14".to_owned())), Some((10, "0xa".to_owned()))]
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn orders_in_walk_range_catches_empty_gaps_inside_distance_and_ignores_deeper_orders() {
    let rules = crate::crystal::event_book::Rules {
        market_type: 0,
        tick_size: 1,
        max_price: 10_000,
    };
    let order = |side, price_raw, order_id, size_raw| SeedOrder {
        side,
        price_raw,
        order_id,
        size_raw,
    };
    // Chain scanned bids down to tick 90 (distance=10 from best bid 100) and
    // asks up to tick 111 (distance=10 from best ask 101), finding orders only
    // at 100 and 101.
    let walk = WalkedBook {
        orders: vec![
            order(Side::Buy, 100, 1, 10),
            order(Side::Sell, 101, 3, 15),
        ],
        rules: rules.clone(),
        bid_min_tick: Some(90),
        ask_max_tick: Some(111),
    };
    let local = vec![
        order(Side::Buy, 100, 1, 10),
        order(Side::Buy, 50, 9, 99), // deeper than bid_min_tick (90): ignored
        order(Side::Sell, 101, 3, 15),
        order(Side::Sell, 200, 10, 88), // deeper than ask_max_tick (111): ignored
    ];
    assert_eq!(
        sorted(&orders_in_walk_range(&local, &walk)),
        sorted(&walk.orders)
    );

    // A stale local bid at 95 (inside walked distance 90..=100, even though
    // below the lowest occupied chain bid 100) IS caught.
    let mut stale_gap = local.clone();
    stale_gap.push(order(Side::Buy, 95, 11, 5));
    assert_ne!(
        sorted(&orders_in_walk_range(&stale_gap, &walk)),
        sorted(&walk.orders)
    );

    // If a side is empty on chain, any local order on that side is caught.
    let asks_only = WalkedBook {
        orders: vec![order(Side::Sell, 101, 3, 15)],
        rules,
        bid_min_tick: None,
        ask_max_tick: Some(111),
    };
    let local_with_stale_bid = vec![order(Side::Buy, 50, 9, 99), order(Side::Sell, 101, 3, 15)];
    assert_ne!(
        sorted(&orders_in_walk_range(&local_with_stale_bid, &asks_only)),
        sorted(&asks_only.orders)
    );
}

#[tokio::test]
async fn verify_skips_old_blocks_and_logs_rpc_errors_for_recent_blocks() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let server_hits = Arc::clone(&hits);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            server_hits.fetch_add(1, Ordering::SeqCst);
            let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"boom"}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });

    let config = CrystalConfig {
        router_address: format!("0x{}", "33".repeat(20)),
        markets: vec![market("11")],
    };
    let rpc = EvmRpcClient::new(format!("http://{addr}"), None, 1).unwrap();
    let venue = CrystalVenue::new(config, rpc);
    let mut state = venue.empty_state();

    let old = BlockRef {
        number: 100,
        hash: format!("0x{:064x}", 100),
        timestamp_ns: 1_700_000_000_000_000_000,
    };
    venue.verify(&mut state, &old).await.unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 0, "old block must not hit RPC");

    let now_ns = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    )
    .unwrap();
    let recent = BlockRef {
        number: 100,
        hash: format!("0x{:064x}", 100),
        timestamp_ns: now_ns,
    };
    venue.verify(&mut state, &recent).await.unwrap();
    assert!(
        hits.load(Ordering::SeqCst) > 0,
        "recent block must attempt RPC and swallow errors non-fatally"
    );
    server.abort();
}
