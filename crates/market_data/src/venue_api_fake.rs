//! Local stand-ins for a venue's public REST API and websocket, for tests
//! that run a recorder which resolves its own market definitions.

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

/// Serve GET requests with `route`, which maps a path and query such as
/// `/products` to a JSON body; `None` answers 404. Returns the base URL.
pub(crate) async fn serve_json(
    route: impl Fn(&str) -> Option<Value> + Send + Sync + 'static,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let route = Arc::new(route);
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let route = route.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                while let Some(target) = next_request_target(&mut stream, &mut buffer).await {
                    let (status, body) = match route(&target) {
                        Some(body) => ("200 OK", body.to_string()),
                        None => ("404 Not Found", r#"{"message":"NotFound"}"#.to_owned()),
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    if stream.write_all(response.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    url
}

/// The target of the next request on a keep-alive connection: `/products`.
async fn next_request_target(
    stream: &mut tokio::net::TcpStream,
    buffer: &mut Vec<u8>,
) -> Option<String> {
    loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
            buffer.drain(..end + 4);
            return head.split_whitespace().nth(1).map(str::to_owned);
        }
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

/// A websocket that reads `subscriptions` client messages, sends each of
/// `messages`, and closes. Returns its URL.
pub(crate) async fn scripted_socket(subscriptions: usize, messages: Vec<Value>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        for _ in 0..subscriptions {
            socket.next().await;
        }
        for message in messages {
            socket
                .send(Message::Text(message.to_string().into()))
                .await
                .unwrap();
        }
        let _ = socket.send(Message::Close(None)).await;
        while socket.next().await.is_some() {}
    });
    url
}

/// Write a recorded instruments file of native-ID `entries` under `dir`, and
/// return its path.
pub(crate) fn write_native_instruments(dir: &Path, entries: &[Value]) -> String {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("recorded-instruments.json");
    std::fs::write(
        &path,
        serde_json::json!({ "instruments": entries }).to_string(),
    )
    .unwrap();
    path.to_string_lossy().into_owned()
}

/// Every segment under `dir`, sorted.
pub(crate) fn segment_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(segment_files(&path));
        } else if path
            .extension()
            .is_some_and(|extension| extension == "avro")
        {
            files.push(path);
        }
    }
    files.sort();
    files
}

/// The `market_definition` header of the segment at `path`, and its row count.
pub(crate) fn segment_definition<T: serde::de::DeserializeOwned>(path: &Path) -> (T, usize) {
    let reader = apache_avro::Reader::new(std::fs::File::open(path).unwrap()).unwrap();
    let definition = serde_json::from_slice(&reader.user_metadata()["market_definition"])
        .expect("the segment carries a market definition");
    (definition, reader.count())
}

/// The packets replay builds for `instrument` from the archive under
/// `market_data_root`, from a minute before now to a minute after.
pub(crate) fn replay_recent(
    market_data_root: &Path,
    instrument: &str,
) -> anyhow::Result<Vec<algo_mm_engine::MarketDataPacket>> {
    let now = crate::recorder_common::now_timestamp_ns()?;
    let reader =
        crate::replay::HistoricalMarketDataReader::new(Some(market_data_root.to_path_buf()), None)?;
    reader.load_packets(
        &algo_mm_core::InstrumentId::from(instrument),
        (now - 600_000_000_000) as u64,
        (now + 60_000_000_000) as u64,
    )
}
