//! A scripted Kuru Relay for tests: login over HTTP, submissions over its
//! websocket, on one listener.

// tungstenite's handshake callback returns its `ErrorResponse` unboxed.
#![allow(clippy::result_large_err)]

use serde_json::Value;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

/// One request or socket message the mock Relay received.
#[derive(Debug)]
pub(crate) struct Received {
    pub at: Instant,
    /// The HTTP path, or `/relay` for a socket message.
    pub path: String,
    /// The `Authorization` header of the request, or of the socket's upgrade.
    pub authorization: Option<String>,
    /// The upgrade's path and query, for a socket message.
    pub upgrade: Option<String>,
    /// Which socket a message came on, counting from 0 in order of opening.
    pub socket: Option<usize>,
    /// When that socket finished its upgrade handshake, for a socket message.
    pub socket_opened_at: Option<Instant>,
    pub body: Value,
}

/// A script entry: `(path, status, reply)`.
///
/// - `/auth/...`: the next HTTP request, answered with `status` and `reply`
///   (a string `reply` is sent raw, not as JSON).
/// - `/relay`: the next socket message, on any open socket or one opened for
///   it. An object `reply` is sent with the message's `id` added; an array
///   sends each element as its own frame, so outcomes can come first; `null`
///   reads the message and drops the connection without answering.
/// - `/relay/ws`: the next socket upgrade, refused with `status` and `reply`.
/// - `close`: Relay closes the socket the last message came on.
pub(crate) type Step = (&'static str, u16, Value);

struct Open {
    ws: WebSocket<TcpStream>,
    index: usize,
    opened_at: Instant,
    upgrade: String,
    authorization: Option<String>,
}

/// Answer each step of `script` in order, and return what was received.
pub(crate) fn mock_relay(script: Vec<Step>) -> (String, JoinHandle<Vec<Received>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let mut received = Vec::new();
        let mut sockets: Vec<Open> = Vec::new();
        let mut opened = 0;
        let mut last_socket = None;
        for (path, status, reply) in script {
            let deadline = Instant::now() + Duration::from_secs(10);
            match path {
                "close" => {
                    let index = last_socket.expect("close needs a socket");
                    sockets.retain_mut(|open| {
                        if open.index == index {
                            let _ = open.ws.close(None);
                            let _ = open.ws.flush();
                            false
                        } else {
                            true
                        }
                    });
                }
                "/relay/ws" => {
                    let stream = accept(&listener, deadline, path);
                    let refused = reply_text(&reply);
                    let mut authorization = None;
                    let result = tungstenite::accept_hdr(stream, |request: &Request, _| {
                        authorization = header(request, "authorization");
                        let mut response = ErrorResponse::new(Some(refused.clone()));
                        *response.status_mut() = StatusCode::from_u16(status).unwrap();
                        Err(response)
                    });
                    assert!(result.is_err(), "the upgrade should have been refused");
                    received.push(Received {
                        at: Instant::now(),
                        path: path.to_owned(),
                        authorization,
                        upgrade: None,
                        socket: None,
                        socket_opened_at: None,
                        body: Value::Null,
                    });
                }
                "/relay" => {
                    let (index, message) = loop {
                        if let Some(found) = next_message(&mut sockets) {
                            break found;
                        }
                        match listener.accept() {
                            Ok((stream, _)) => {
                                sockets.push(upgrade(stream, opened));
                                opened += 1;
                            }
                            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                                assert!(Instant::now() < deadline, "mock Relay got no message");
                                std::thread::sleep(Duration::from_millis(2));
                            }
                            Err(e) => panic!("mock Relay accept failed: {e}"),
                        }
                    };
                    last_socket = Some(index);
                    let position = sockets.iter().position(|open| open.index == index).unwrap();
                    let open = &mut sockets[position];
                    received.push(Received {
                        at: Instant::now(),
                        path: path.to_owned(),
                        authorization: open.authorization.clone(),
                        upgrade: Some(open.upgrade.clone()),
                        socket: Some(index),
                        socket_opened_at: Some(open.opened_at),
                        body: message.clone(),
                    });
                    let frames = match reply {
                        Value::Null => {
                            // The reply is lost: drop the TCP connection.
                            sockets.remove(position);
                            continue;
                        }
                        Value::Array(frames) => frames,
                        reply => vec![reply],
                    };
                    for mut frame in frames {
                        if let Value::Object(fields) = &mut frame {
                            fields.entry("id").or_insert_with(|| message["id"].clone());
                        }
                        open.ws.send(Message::text(reply_text(&frame))).unwrap();
                    }
                }
                _ => {
                    let mut stream = accept(&listener, deadline, path);
                    let (request_path, authorization, body) = read_http(&mut stream);
                    assert_eq!(request_path, path);
                    received.push(Received {
                        at: Instant::now(),
                        path: request_path,
                        authorization,
                        upgrade: None,
                        socket: None,
                        socket_opened_at: None,
                        body: serde_json::from_slice(&body).unwrap(),
                    });
                    let body = reply_text(&reply);
                    write!(
                        stream,
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                         Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
            }
        }
        received
    });
    (url, handle)
}

/// Accept each socket, read one message, and drop the connection without
/// answering, as when it is lost after the message was sent. Waits up to
/// 10 s for the first connection, then counts any that follow within 300 ms,
/// three times the default retry wait. Returns the count.
pub(crate) fn dropping_relay() -> (String, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let mut deadline = Instant::now() + Duration::from_secs(10);
        let mut connections = 0;
        while Instant::now() < deadline {
            let Ok((stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            connections += 1;
            let mut open = upgrade(stream, connections);
            open.ws
                .get_ref()
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            // A client that gives up first only ends this one.
            let _ = open.ws.read();
            deadline = Instant::now() + Duration::from_millis(300);
        }
        connections
    });
    (url, handle)
}

fn accept(listener: &TcpListener, deadline: Instant, path: &str) -> TcpStream {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                return stream;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("mock Relay did not receive {path}: {e}"),
        }
    }
}

fn upgrade(stream: TcpStream, index: usize) -> Open {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut upgrade = String::new();
    let mut authorization = None;
    let ws = tungstenite::accept_hdr(stream, |request: &Request, response: Response| {
        upgrade = request.uri().to_string();
        authorization = header(request, "authorization");
        Ok(response)
    })
    .unwrap_or_else(|error| panic!("mock Relay expected a socket upgrade: {error}"));
    // Short reads, so the mock can poll every socket and the listener.
    ws.get_ref()
        .set_read_timeout(Some(Duration::from_millis(2)))
        .unwrap();
    Open {
        ws,
        index,
        opened_at: Instant::now(),
        upgrade,
        authorization,
    }
}

/// The next text message any open socket has, dropping sockets that closed.
fn next_message(sockets: &mut Vec<Open>) -> Option<(usize, Value)> {
    let mut found = None;
    sockets.retain_mut(|open| {
        if found.is_some() {
            return true;
        }
        match open.ws.read() {
            Ok(Message::Text(text)) => {
                found = Some((open.index, serde_json::from_str(&text).unwrap()));
                true
            }
            Ok(Message::Close(_)) => false,
            Ok(_) => true,
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                true
            }
            Err(_) => false,
        }
    });
    found
}

fn header(request: &Request, name: &str) -> Option<String> {
    request
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn reply_text(reply: &Value) -> String {
    match reply {
        Value::String(text) => text.clone(),
        reply => reply.to_string(),
    }
}

/// One HTTP request's path, `Authorization` header, and body.
fn read_http(stream: &mut TcpStream) -> (String, Option<String>, Vec<u8>) {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        request.push(byte[0]);
    }
    let headers = String::from_utf8(request).unwrap();
    let header = |name: &str| {
        headers.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
    };
    let length: usize = header("content-length").map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    let path = headers
        .lines()
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .to_owned();
    (path, header("authorization"), body)
}
