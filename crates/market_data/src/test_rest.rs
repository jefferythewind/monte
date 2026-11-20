//! Test stand-ins for the venues that resolve markets over REST (Binance,
//! Bybit, OKX), and a runner for their recorders whose recorded instruments
//! file lists native IDs.

use serde_json::Value as JsonValue;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Serve GET requests on a local port, answering each with what `respond`
/// gives its path and query: a status and a JSON body. Returns the base URL.
pub(crate) async fn fake_rest(
    respond: impl Fn(&str) -> (u16, JsonValue) + Send + Sync + 'static,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let respond = Arc::new(respond);
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let respond = respond.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                loop {
                    let Some(target) = next_get(&mut stream, &mut buffer).await else {
                        return;
                    };
                    let (status, body) = respond(&target);
                    let body = body.to_string();
                    let response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n\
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

/// The target of the next bodiless request on a keep-alive connection.
async fn next_get(stream: &mut tokio::net::TcpStream, buffer: &mut Vec<u8>) -> Option<String> {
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

/// Write a recorded instruments file listing native-ID `entries` under `dir`,
/// and return its path.
pub(crate) fn write_entries(dir: &std::path::Path, entries: &[JsonValue]) -> String {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("recorded-instruments.json");
    std::fs::write(
        &path,
        serde_json::json!({ "instruments": entries }).to_string(),
    )
    .unwrap();
    path.to_string_lossy().into_owned()
}

/// Run `body` over a scratch root `name`, unregistered, with `entries` as the
/// recorded instruments and `vars` set. Removes the root afterwards.
pub(crate) fn with_recorder_env(
    name: &str,
    entries: &[JsonValue],
    vars: &[(&str, Option<&str>)],
    body: impl FnOnce(&std::path::Path),
) {
    let root = std::env::temp_dir().join(format!("{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let instruments = write_entries(&root, entries);
    let market_data = root.join("market_data").to_string_lossy().into_owned();
    let mut all_vars = vec![
        ("MARKET_DATA_ROOT", Some(market_data.as_str())),
        ("DATA_DIR", None),
        ("MARKET_DATA_SEGMENT_SPOOL", Some("none")),
        (
            crate::recorded_instruments::RECORDED_INSTRUMENTS_ENV,
            Some(instruments.as_str()),
        ),
        ("MARKET_DATA_CONFIG", None),
        ("WS_URL", None),
        ("RUN_SECONDS", None),
        ("CAPTURE_SECONDS", None),
        ("SEGMENT_SECONDS", None),
        ("AVRO_CODEC", Some("null")),
        ("AVRO_ZSTD_LEVEL", None),
        ("MARKET_DATA_NATS_URL", None),
        ("NATS_URL", None),
        ("NATS_ADDR", None),
        ("MARKET_DATA_CONFIG_REFRESH_SECONDS", Some("0")),
        ("CONFIG_REFRESH_SECONDS", None),
    ];
    all_vars.extend_from_slice(vars);
    crate::test_env::with_env(&all_vars, || body(&root));
    let _ = std::fs::remove_dir_all(&root);
}

/// Run a recorder until it returns, failing after 20 seconds: that is the
/// hang a closed connection must not cause.
pub(crate) fn run_until_done<F>(
    runtime: &tokio::runtime::Runtime,
    run: impl FnOnce() -> F,
) -> anyhow::Result<()>
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(20), run())
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("recorder still running after 20s")))
    })
}

/// Every `.avro` file under `dir`.
pub(crate) fn avro_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(avro_files(&path));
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

/// The `market_definition` header of the segment at `path`.
pub(crate) fn segment_definition<D: serde::de::DeserializeOwned>(path: &std::path::Path) -> D {
    let reader = apache_avro::Reader::new(std::fs::File::open(path).unwrap()).unwrap();
    serde_json::from_slice(&reader.user_metadata()["market_definition"]).unwrap()
}

/// A websocket that reads `reads` client messages (subscribes), sends
/// `messages`, then a Close frame. Every later connection is held open and
/// silent. Returns its URL and the connections accepted so far.
pub(crate) async fn scripted_socket(
    reads: usize,
    messages: Vec<JsonValue>,
) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::Ordering;
    use tokio_tungstenite::tungstenite::Message;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let accepted = connections.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let index = accepted.fetch_add(1, Ordering::SeqCst);
            let messages = messages.clone();
            tokio::spawn(async move {
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                if index == 0 {
                    for _ in 0..reads {
                        socket.next().await;
                    }
                    for message in messages {
                        let text = message.to_string();
                        socket.send(Message::Text(text.into())).await.unwrap();
                    }
                    let _ = socket.send(Message::Close(None)).await;
                }
                while socket.next().await.is_some() {}
            });
        }
    });
    (url, connections)
}
