use super::*;
use crate::mock_rpc::mock_rpc;

fn client(url: String) -> CrystalRpcTransport {
    // Public test key, used only against the in-process mock RPC server.
    let key = format!("{:064x}", 1);
    CrystalRpcTransport {
        http: reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap(),
        config: CrystalRpcConfig {
            rpc_url: url,
            private_key_hex: String::new(),
            router_address: super::super::DEFAULT_ROUTER.into(),
            confirmations: 2,
            gas_limit_cap: 1_000_000,
            max_fee_per_gas: 10,
            max_priority_fee_per_gas: 1,
            pending_timeout: Duration::from_secs(60),
        },
        signer: EvmLocalSigner::from_private_key_hex(&key).unwrap(),
        market: super::super::MON_USDC_MARKET.into(),
        target: super::super::DEFAULT_ROUTER.into(),
        owner: "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf".into(),
        next_nonce: 0,
        next_block: 10,
        anchor: None,
        pending: HashMap::new(),
        uncertain_send: None,
        estimate_gas_next: false,
        nonce_stale: false,
    }
}

#[test]
fn ambiguous_broadcast_reserves_nonce_and_does_not_report_rejection() {
    let (url, server) = mock_rpc(vec![(
        "eth_sendRawTransactionSync",
        json!({"error":{"code":-32000,"message":"upstream timeout"}}),
    )]);
    let mut client = client(url);
    let hash = client.send(vec![1, 2, 3, 4], 1).unwrap();
    assert_eq!(hash.len(), 66);
    assert_eq!(client.next_nonce, 1);
    assert!(client.pending.contains_key(&hash));
    assert_eq!(client.uncertain_send, Some(hash));
    assert!(client.estimate_gas_next);
    assert!(client.send(vec![1, 2, 3, 4], 1).is_err());
    server.join().unwrap();
}

#[test]
fn preflight_revert_never_broadcasts_or_reserves_nonce() {
    let (url, server) = mock_rpc(vec![(
        "eth_estimateGas",
        json!({"error":{"code":3,"message":"execution reverted"}}),
    )]);
    let mut client = client(url);
    client.estimate_gas_next = true;
    assert!(client.send(vec![1], 1).is_err());
    assert!(client.estimate_gas_next);
    assert_eq!(client.next_nonce, 0);
    assert!(client.pending.is_empty());
    server.join().unwrap();
}

#[test]
fn nonce_error_refetches_before_the_next_send() {
    let (url, server) = mock_rpc(vec![
        (
            "eth_sendRawTransactionSync",
            json!({"error":{"code":-32000,"message":"nonce too low"}}),
        ),
        ("eth_getTransactionCount", json!({"result":"0x9"})),
        ("eth_estimateGas", json!({"result":"0x5208"})),
        (
            "eth_sendRawTransactionSync",
            json!({"error":{"code":-32000,"message":"upstream timeout"}}),
        ),
    ]);
    let mut client = client(url);
    assert!(client.send(vec![1], 1).is_err());
    assert!(client.nonce_stale);
    assert!(client.send(vec![1], 1).is_ok());
    assert_eq!(client.next_nonce, 10);
    assert!(!client.nonce_stale);
    assert_eq!(client.pending.len(), 1);
    server.join().unwrap();
}

#[test]
fn fixed_gas_limit_scales_with_underlying_action_count() {
    let (url, server) = mock_rpc(vec![]);
    let mut first = client(url);
    first.config.gas_limit_cap = 249_999;
    assert!(first.send(vec![1], 2).is_err());
    assert_eq!(first.next_nonce, 0);
    server.join().unwrap();

    let (url, server) = mock_rpc(vec![(
        "eth_sendRawTransactionSync",
        json!({"error":{"code":-32000,"message":"upstream timeout"}}),
    )]);
    let mut second = client(url);
    second.config.gas_limit_cap = 250_000;
    assert!(second.send(vec![1], 2).is_ok());
    server.join().unwrap();
}

#[test]
fn fallback_estimate_adds_fifty_thousand_gas() {
    let (url, server) = mock_rpc(vec![("eth_estimateGas", json!({"result":"0x5208"}))]);
    let mut first = client(url);
    first.config.gas_limit_cap = 70_999;
    first.estimate_gas_next = true;
    assert!(first.send(vec![1], 1).is_err());
    assert_eq!(first.next_nonce, 0);
    server.join().unwrap();

    let (url, server) = mock_rpc(vec![
        ("eth_estimateGas", json!({"result":"0x5208"})),
        (
            "eth_sendRawTransactionSync",
            json!({"error":{"code":-32000,"message":"upstream timeout"}}),
        ),
    ]);
    let mut second = client(url);
    second.config.gas_limit_cap = 71_000;
    second.estimate_gas_next = true;
    assert!(second.send(vec![1], 1).is_ok());
    server.join().unwrap();
}

#[test]
fn reads_crystal_vault_balances() {
    let data = [
        uint(6_000_000),
        uint(3_000_000_000_000_000_000),
        uint(4_000_000),
        uint(2_000_000_000_000_000_000),
    ]
    .concat();
    let (url, server) = mock_rpc(vec![(
        "eth_call",
        json!({"result":format!("0x{}", hex::encode(data))}),
    )]);
    assert_eq!(
        client(url).vault_balances().unwrap(),
        [
            6_000_000,
            3_000_000_000_000_000_000,
            4_000_000,
            2_000_000_000_000_000_000,
        ]
    );
    server.join().unwrap();
}

#[test]
fn poll_failure_does_not_advance_the_block_cursor() {
    let hash_a = format!("0x{:064x}", 10);
    let hash_b = format!("0x{:064x}", 11);
    let (url, server) = mock_rpc(vec![
        ("eth_blockNumber", json!({"result":"0xd"})),
        (
            "eth_getBlockByNumber",
            json!({"result":{"hash":hash_a,"timestamp":"0x64"}}),
        ),
        ("eth_getLogs", json!({"result":[]})),
        (
            "eth_getBlockByNumber",
            json!({"result":{"hash":hash_b,"parentHash":hash_a,"timestamp":"0x65"}}),
        ),
        (
            "eth_getLogs",
            json!({"error":{"code":-32000,"message":"temporary failure"}}),
        ),
    ]);
    let mut client = client(url);
    let error = client.poll().unwrap_err();
    assert!(error.to_string().contains("temporary failure"), "{error}");
    assert_eq!(client.next_block, 10);
    assert!(client.anchor.is_none());
    server.join().unwrap();
}

#[test]
fn confirmed_revert_is_returned_and_pending_hash_is_removed() {
    let hash = format!("0x{:064x}", 10);
    let tx = format!("0x{:064x}", 999);
    let (url, server) = mock_rpc(vec![
        ("eth_blockNumber", json!({"result":"0xc"})),
        (
            "eth_getTransactionReceipt",
            json!({"result":{"blockNumber":"0xa","blockHash":hash,
            "transactionIndex":"0x0","transactionHash":tx,"status":"0x0","logs":[]}}),
        ),
        (
            "eth_getBlockByNumber",
            json!({"result":{"hash":hash,"timestamp":"0x64"}}),
        ),
        ("eth_getLogs", json!({"result":[]})),
    ]);
    let mut client = client(url);
    client.pending.insert(
        tx.clone(),
        Pending {
            submitted: Instant::now(),
        },
    );
    client.uncertain_send = Some(tx.clone());
    let receipts = client.poll().unwrap();
    assert_eq!(receipts.len(), 1);
    assert!(!receipts[0].success);
    assert_eq!(receipts[0].transaction_hash, tx);
    assert_eq!(client.next_block, 11);
    assert!(client.pending.is_empty());
    assert!(client.uncertain_send.is_none());
    assert!(client.estimate_gas_next);
    server.join().unwrap();
}

#[test]
fn confirmed_reorg_stops_before_loading_new_events() {
    let (url, server) = mock_rpc(vec![(
        "eth_getBlockByNumber",
        json!({"result":{"hash":"0xchanged"}}),
    )]);
    let mut client = client(url);
    client.anchor = Some((9, "0xoriginal".into()));
    assert!(client.poll().is_err());
    assert_eq!(client.next_block, 10);
    server.join().unwrap();
}
