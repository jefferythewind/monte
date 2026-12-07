//! Wire parser for KuCoin UTA WebSocket V2 public channels (`obu` and `trade`).

use crate::level_events::{Level, LevelChange, LevelPayload};
use anyhow::{Context, Result, anyhow, bail};
use monte_core::Side;
use serde::Deserialize;
use serde_json::Value as JsonValue;

pub(crate) type KucoinPayload = LevelPayload<()>;

#[derive(Debug, PartialEq)]
pub(crate) enum ParsedMessage {
    /// Welcome handshake carrying KuCoin's `pingInterval` in milliseconds.
    Welcome { ping_interval_ms: Option<u64> },
    /// Subscription ack, pong, or other control frame with no market data.
    Control,
    /// Server-reported subscription or protocol error (`result: false` or `type: "error"`).
    Error(String),
    /// Order-book snapshot or incremental delta from `obu.SPOT` / `obu.FUTURES`.
    Obu(ObuUpdate),
    /// Public trade from `trade.SPOT` / `trade.FUTURES`.
    Trade(ParsedTrade),
}

#[derive(Debug, PartialEq)]
pub(crate) struct ObuUpdate {
    pub(crate) pair: String,
    /// `true` for a `t: "snapshot"` full book image; `false` for `t: "delta"`.
    pub(crate) full: bool,
    /// First sequence number covered by this message (`d.O`).
    pub(crate) first_seq: i64,
    /// Last sequence number covered by this message (`d.C`).
    pub(crate) last_seq: i64,
    /// Matching-engine timestamp (`d.M`) in Unix epoch nanoseconds.
    pub(crate) timestamp_ns: i64,
    /// Outer publish/push timestamp (`P`) in Unix epoch nanoseconds.
    pub(crate) event_timestamp_ns: Option<i64>,
    pub(crate) bids: Vec<Level>,
    pub(crate) asks: Vec<Level>,
}

impl ObuUpdate {
    pub(crate) fn into_changes(self) -> Vec<LevelChange> {
        let mut changes = Vec::with_capacity(self.bids.len() + self.asks.len());
        for level in self.bids {
            changes.push(LevelChange {
                side: Side::Buy,
                price: level.price,
                size: level.size,
            });
        }
        for level in self.asks {
            changes.push(LevelChange {
                side: Side::Sell,
                price: level.price,
                size: level.size,
            });
        }
        changes
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct ParsedTrade {
    pub(crate) pair: String,
    pub(crate) side: Side,
    pub(crate) price: f64,
    pub(crate) size: f64,
    pub(crate) trade_id: String,
    pub(crate) source_sequence: Option<i64>,
    /// Matching-engine timestamp (`d.M`) in Unix epoch nanoseconds.
    pub(crate) timestamp_ns: i64,
    /// Outer publish/push timestamp (`P`) in Unix epoch nanoseconds.
    pub(crate) event_timestamp_ns: Option<i64>,
}

#[derive(Deserialize)]
struct Envelope {
    /// Topic (`"obu.SPOT"`, `"obu.FUTURES"`, `"trade.SPOT"`, `"trade.FUTURES"`).
    #[serde(rename = "T", default)]
    topic: Option<String>,
    /// OBU message kind (`"snapshot"` or `"delta"`).
    #[serde(rename = "t", default)]
    kind: Option<String>,
    /// Outer publish timestamp in Unix epoch nanoseconds.
    #[serde(rename = "P", default)]
    publish_ns: Option<i64>,
    /// Data payload for `obu` or `trade`.
    #[serde(rename = "d", default)]
    data: Option<JsonValue>,
    /// Control frame type (`"pong"`, `"error"`).
    #[serde(rename = "type", default)]
    msg_type: Option<String>,
    /// Welcome handshake message (`"welcome"`).
    #[serde(default)]
    message: Option<String>,
    /// Welcome handshake ping interval in milliseconds.
    #[serde(rename = "pingInterval", default)]
    ping_interval: Option<u64>,
    /// Subscribe/unsubscribe acknowledgement result (`true` / `false`).
    #[serde(default)]
    result: Option<bool>,
    #[serde(default)]
    code: Option<JsonValue>,
    /// Error detail on `type: "error"` frames when `message` is absent.
    #[serde(rename = "data", default)]
    error_data: Option<JsonValue>,
}

fn is_success_code(code: &JsonValue) -> bool {
    match code {
        JsonValue::Number(n) => matches!(n.as_u64(), Some(0 | 200 | 200_000)),
        JsonValue::String(s) => matches!(s.trim(), "0" | "200" | "200000"),
        _ => false,
    }
}

#[derive(Deserialize)]
struct ObuData {
    #[serde(rename = "s")]
    symbol: String,
    #[serde(rename = "O")]
    seq_start: i64,
    #[serde(rename = "C")]
    seq_end: i64,
    #[serde(rename = "M")]
    match_ns: i64,
    #[serde(rename = "b", default)]
    bids: Vec<Vec<String>>,
    #[serde(rename = "a", default)]
    asks: Vec<Vec<String>>,
}

#[derive(Deserialize)]
struct TradeData {
    #[serde(rename = "s")]
    symbol: String,
    #[serde(rename = "S")]
    side: String,
    #[serde(rename = "p")]
    price: String,
    #[serde(rename = "q")]
    size: String,
    #[serde(rename = "ti", default)]
    trade_id: Option<String>,
    #[serde(rename = "E", default)]
    event_seq: Option<i64>,
    #[serde(rename = "M")]
    match_ns: i64,
}

pub(crate) fn parse_message(raw: &str) -> Result<ParsedMessage> {
    let env: Envelope = serde_json::from_str(raw).context("invalid KuCoin websocket JSON")?;

    if env.message.as_deref() == Some("welcome") {
        return Ok(ParsedMessage::Welcome {
            ping_interval_ms: env.ping_interval,
        });
    }
    if env.msg_type.as_deref() == Some("pong") {
        return Ok(ParsedMessage::Control);
    }
    let has_error_code = env.code.as_ref().is_some_and(|code| !is_success_code(code));
    if env.msg_type.as_deref() == Some("error") || env.result == Some(false) || has_error_code {
        let detail = env
            .message
            .or_else(|| {
                env.error_data.map(|d| match d {
                    JsonValue::String(s) => s,
                    other => other.to_string(),
                })
            })
            .unwrap_or_else(|| raw.to_string());
        return Ok(ParsedMessage::Error(detail));
    }
    if env.result == Some(true) {
        return Ok(ParsedMessage::Control);
    }

    let Some(topic) = env.topic.as_deref() else {
        return Ok(ParsedMessage::Control);
    };

    if topic.starts_with("obu.") {
        let data = env
            .data
            .ok_or_else(|| anyhow!("KuCoin {topic} message missing d payload"))?;
        let obu: ObuData = serde_json::from_value(data)
            .with_context(|| format!("invalid KuCoin {topic} payload"))?;
        let full = match env.kind.as_deref() {
            Some("snapshot") => true,
            Some("delta") => false,
            other => bail!("unsupported KuCoin {topic} message kind {other:?}"),
        };
        let bids = parse_levels(&obu.bids, full)?;
        let asks = parse_levels(&obu.asks, full)?;
        return Ok(ParsedMessage::Obu(ObuUpdate {
            pair: obu.symbol,
            full,
            first_seq: obu.seq_start,
            last_seq: obu.seq_end,
            timestamp_ns: normalize_ns(obu.match_ns),
            event_timestamp_ns: env.publish_ns.map(normalize_ns),
            bids,
            asks,
        }));
    }

    if topic.starts_with("trade.") {
        let data = env
            .data
            .ok_or_else(|| anyhow!("KuCoin {topic} message missing d payload"))?;
        let trade: TradeData = serde_json::from_value(data)
            .with_context(|| format!("invalid KuCoin {topic} payload"))?;
        let side = parse_side(&trade.side)?;
        let price = parse_f64(&trade.price, "KuCoin trade price")?;
        let size = parse_f64(&trade.size, "KuCoin trade size")?;
        let trade_id = trade
            .trade_id
            .or_else(|| trade.event_seq.map(|id| id.to_string()))
            .unwrap_or_default();
        return Ok(ParsedMessage::Trade(ParsedTrade {
            pair: trade.symbol,
            side,
            price,
            size,
            trade_id,
            source_sequence: trade.event_seq,
            timestamp_ns: normalize_ns(trade.match_ns),
            event_timestamp_ns: env.publish_ns.map(normalize_ns),
        }));
    }

    Ok(ParsedMessage::Control)
}

fn parse_levels(raw: &[Vec<String>], drop_zero: bool) -> Result<Vec<Level>> {
    let mut levels = Vec::with_capacity(raw.len());
    for entry in raw {
        if entry.len() < 2 {
            bail!("KuCoin OBU level must have at least [price, size], got {entry:?}");
        }
        let price = parse_f64(&entry[0], "KuCoin OBU price")?;
        let size = parse_f64(&entry[1], "KuCoin OBU size")?;
        if price <= 0.0 || size < 0.0 {
            continue;
        }
        if drop_zero && size == 0.0 {
            continue;
        }
        levels.push(Level { price, size });
    }
    Ok(levels)
}

fn parse_f64(raw: &str, label: &str) -> Result<f64> {
    let value: f64 = raw
        .trim()
        .parse()
        .with_context(|| format!("invalid {label} {raw:?}"))?;
    if !value.is_finite() {
        bail!("non-finite {label} {raw:?}");
    }
    Ok(value)
}

fn parse_side(raw: &str) -> Result<Side> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "buy" => Ok(Side::Buy),
        "sell" => Ok(Side::Sell),
        other => bail!("unsupported KuCoin trade side {other:?}"),
    }
}

/// KuCoin UTA timestamps (`M` and `P`) are Unix epoch nanoseconds, though
/// older examples occasionally show milliseconds or microseconds. Normalize to
/// nanoseconds defensively.
fn normalize_ns(raw: i64) -> i64 {
    if raw < 10_000_000_000_000 {
        // milliseconds -> nanoseconds
        raw.saturating_mul(1_000_000)
    } else if raw < 10_000_000_000_000_000 {
        // microseconds -> nanoseconds
        raw.saturating_mul(1_000)
    } else {
        raw
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_welcome_ack_pong_and_error() {
        assert_eq!(
            parse_message(r#"{"sessionId":"abc","message":"welcome","pingInterval":18000}"#)
                .unwrap(),
            ParsedMessage::Welcome {
                ping_interval_ms: Some(18_000)
            }
        );
        assert_eq!(
            parse_message(r#"{"id":"1","result":true}"#).unwrap(),
            ParsedMessage::Control
        );
        assert_eq!(
            parse_message(r#"{"type":"pong","id":"p1","ts":1796658199197277911}"#).unwrap(),
            ParsedMessage::Control
        );
        assert_eq!(
            parse_message(r#"{"id":"1","result":false,"message":"invalid symbol"}"#).unwrap(),
            ParsedMessage::Error("invalid symbol".to_string())
        );
        assert_eq!(
            parse_message(r#"{"id":"1","type":"error","code":404,"data":"topic is invalid"}"#)
                .unwrap(),
            ParsedMessage::Error("topic is invalid".to_string())
        );
        assert_eq!(
            parse_message(r#"{"id":"1","code":400001,"message":"rate limit exceeded"}"#).unwrap(),
            ParsedMessage::Error("rate limit exceeded".to_string())
        );
        assert_eq!(
            parse_message(r#"{"id":"1","code":"200000"}"#).unwrap(),
            ParsedMessage::Control
        );
    }

    #[test]
    fn parses_spot_and_futures_obu_snapshot_and_delta() {
        let snap = r#"{
            "T": "obu.SPOT",
            "dp": "increment@10ms",
            "t": "snapshot",
            "P": 1796658183076127700,
            "d": {
                "s": "BTC-USDT",
                "M": 1796658183067000000,
                "O": 42321755864,
                "C": 42321755864,
                "b": [["47682.4", "0.25"], ["47682.0", "0"]],
                "a": [["47682.5", "0.5"]]
            }
        }"#;
        let ParsedMessage::Obu(obu) = parse_message(snap).unwrap() else {
            panic!("expected obu");
        };
        assert!(obu.full);
        assert_eq!(obu.pair, "BTC-USDT");
        assert_eq!(obu.first_seq, 42321755864);
        assert_eq!(obu.last_seq, 42321755864);
        assert_eq!(obu.timestamp_ns, 1_796_658_183_067_000_000);
        assert_eq!(obu.event_timestamp_ns, Some(1_796_658_183_076_127_700));
        assert_eq!(obu.bids, vec![Level { price: 47682.4, size: 0.25 }]);
        assert_eq!(obu.asks, vec![Level { price: 47682.5, size: 0.5 }]);

        let delta = r#"{
            "T": "obu.FUTURES",
            "dp": "increment@10ms",
            "t": "delta",
            "P": 1796658181361294000,
            "d": {
                "s": "XBTUSDTM",
                "M": 1796658181360000000,
                "O": 1751220938084,
                "C": 1751220938165,
                "b": [["47667.5", "0"]],
                "a": [["47670.6", "11"]]
            }
        }"#;
        let ParsedMessage::Obu(obu) = parse_message(delta).unwrap() else {
            panic!("expected obu");
        };
        assert!(!obu.full);
        assert_eq!(obu.pair, "XBTUSDTM");
        assert_eq!(obu.first_seq, 1751220938084);
        assert_eq!(obu.last_seq, 1751220938165);
        assert_eq!(
            obu.into_changes(),
            vec![
                LevelChange {
                    side: Side::Buy,
                    price: 47667.5,
                    size: 0.0,
                },
                LevelChange {
                    side: Side::Sell,
                    price: 47670.6,
                    size: 11.0,
                },
            ]
        );
    }

    #[test]
    fn parses_spot_and_futures_trades() {
        let spot_trade = r#"{
            "T": "trade.SPOT",
            "P": 1796658166955291621,
            "d": {
                "E": 25713189193138176,
                "M": 1796658166953000000,
                "S": "buy",
                "p": "47744.6",
                "q": "0.00002889",
                "s": "BTC-USDT",
                "ti": "25713189193138176"
            }
        }"#;
        let ParsedMessage::Trade(trade) = parse_message(spot_trade).unwrap() else {
            panic!("expected trade");
        };
        assert_eq!(trade.pair, "BTC-USDT");
        assert_eq!(trade.side, Side::Buy);
        assert_eq!(trade.price, 47744.6);
        assert_eq!(trade.size, 0.00002889);
        assert_eq!(trade.trade_id, "25713189193138176");
        assert_eq!(trade.source_sequence, Some(25713189193138176));
        assert_eq!(trade.timestamp_ns, 1_796_658_166_953_000_000);
        assert_eq!(trade.event_timestamp_ns, Some(1_796_658_166_955_291_621));

        let fut_trade = r#"{
            "T": "trade.FUTURES",
            "P": 1796658168058621623,
            "d": {
                "p": "47730.8",
                "q": "7",
                "s": "XBTUSDTM",
                "S": "sell",
                "E": 1960544761735,
                "ti": "1960544761735",
                "rpi": false,
                "M": 1796658168057000000
            }
        }"#;
        let ParsedMessage::Trade(trade) = parse_message(fut_trade).unwrap() else {
            panic!("expected trade");
        };
        assert_eq!(trade.pair, "XBTUSDTM");
        assert_eq!(trade.side, Side::Sell);
        assert_eq!(trade.price, 47730.8);
        assert_eq!(trade.size, 7.0);
        assert_eq!(trade.trade_id, "1960544761735");
        assert_eq!(trade.source_sequence, Some(1960544761735));
    }
}
