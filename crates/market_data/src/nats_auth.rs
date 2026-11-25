//! Credentials for the NATS clients in this repo, read from the NATS URL.
//!
//! A URL names its credentials the standard way: `nats://user:pass@host:port`
//! for a user and password, `nats://token@host:port` for a token. They go to
//! the server only in `CONNECT`, once per connection, so authenticating costs
//! nothing per message.
//!
//! An address handed to a client keeps its credentials (`user:pass@host:port`),
//! so it is a secret: print or log one only through [`redact_nats_url`].
//!
//! The last `@` ends the credentials, wherever it is, so a password holding
//! an unencoded `/`, `?`, or `#` is still read as a password and redacted
//! rather than mistaken for the end of the host.

use serde::Deserialize;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};

/// The credentials a client sends in `CONNECT`.
#[derive(Clone, PartialEq, Eq)]
pub enum NatsAuth {
    UserPassword { user: String, password: String },
    Token(String),
}

impl std::fmt::Debug for NatsAuth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UserPassword { user, .. } => write!(formatter, "UserPassword({user}, ***)"),
            Self::Token(_) => formatter.write_str("Token(***)"),
        }
    }
}

/// The credentials of a URL or address, if any, and its `host:port`: the
/// scheme is dropped, credentials run to the last `@`, and the host ends at
/// a path, query, or fragment.
pub(crate) fn split_authority(addr: &str) -> (Option<&str>, &str) {
    let addr = addr.trim();
    let rest = addr.split_once("://").map_or(addr, |(_, rest)| rest);
    let (userinfo, host) = match rest.rsplit_once('@') {
        Some((userinfo, host)) => (Some(userinfo), host),
        None => (None, rest),
    };
    let end = host.find(['/', '?', '#']).unwrap_or(host.len());
    (userinfo, &host[..end])
}

/// Split an address into its credentials, if any, and `host:port`. Takes a
/// bare address or a whole URL; a scheme and anything after the host are
/// dropped. User, password, and token are percent-decoded.
pub fn split_nats_addr(addr: &str) -> Result<(Option<NatsAuth>, &str), String> {
    let (userinfo, host) = split_authority(addr);
    let Some(userinfo) = userinfo else {
        return Ok((None, host));
    };
    if host.is_empty() {
        return Err("address must include host:port after the credentials".to_owned());
    }
    let auth = match userinfo.split_once(':') {
        Some((user, password)) => NatsAuth::UserPassword {
            user: percent_decode(user)?,
            password: percent_decode(password)?,
        },
        None => NatsAuth::Token(percent_decode(userinfo)?),
    };
    Ok((Some(auth), host))
}

/// `value` with any password or token replaced by `***`, for printing a NATS
/// URL or address. Everything before the last `@` of the URL is credentials,
/// so a password holding `/`, `?`, or `#` is hidden too. A user name stays,
/// so a log still says which identity connected.
pub fn redact_nats_url(value: &str) -> String {
    let start = value.find("://").map_or(0, |index| index + 3);
    let end = value[start..]
        .find(char::is_whitespace)
        .map_or(value.len(), |index| start + index);
    let Some(at) = value[start..end].rfind('@').map(|index| start + index) else {
        return value.to_owned();
    };
    let redacted = match value[start..at].split_once(':') {
        Some((user, _)) => format!("{user}:***"),
        None => "***".to_owned(),
    };
    format!("{}{redacted}{}", &value[..start], &value[at..])
}

/// The `CONNECT` line, without its terminator, carrying `auth` if any.
pub(crate) fn connect_line(client_name: &str, auth: Option<&NatsAuth>) -> String {
    let mut line = format!(
        r#"CONNECT {{"verbose":false,"pedantic":false,"name":{}"#,
        json_string(client_name)
    );
    match auth {
        Some(NatsAuth::UserPassword { user, password }) => {
            let _ = write!(
                line,
                r#","user":{},"pass":{}"#,
                json_string(user),
                json_string(password)
            );
        }
        Some(NatsAuth::Token(token)) => {
            let _ = write!(line, r#","auth_token":{}"#, json_string(token));
        }
        None => {}
    }
    line.push('}');
    line
}

/// Whether the server's `INFO` line says it requires authentication. The
/// client connects either way: a server with a `no_auth_user` advertises it
/// and still accepts a client without credentials, so only the server's
/// answer to `CONNECT` decides. It tells the client to wait for that answer.
pub(crate) fn info_requires_auth(info_line: &str) -> Result<bool, String> {
    #[derive(Deserialize)]
    struct Info {
        #[serde(default)]
        auth_required: bool,
    }
    let Some(json) = info_line.trim_end().strip_prefix("INFO ") else {
        return Err(format!(
            "expected NATS INFO line, received {}",
            info_line.trim_end()
        ));
    };
    Ok(serde_json::from_str::<Info>(json).is_ok_and(|info| info.auth_required))
}

/// After `CONNECT` and a `PING`, wait for the server's `PONG`, answering its
/// pings: a server that refuses the client answers `-ERR` instead and closes
/// the connection. Runs once per connection, never per message; the caller
/// bounds it with a read timeout.
pub(crate) fn await_connect_accepted<R: Read>(
    reader: &mut BufReader<R>,
    writer: &mut impl Write,
) -> Result<(), String> {
    loop {
        let mut line = String::new();
        let bytes = reader
            .read_line(&mut line)
            .map_err(|error| format!("NATS server did not answer CONNECT: {error}"))?;
        if bytes == 0 {
            return Err("NATS server closed the connection after CONNECT".to_owned());
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.starts_with("-ERR") {
            return Err(server_error_message(line));
        }
        if line == "PING" {
            writer
                .write_all(b"PONG\r\n")
                .and_then(|()| writer.flush())
                .map_err(|error| format!("failed to answer NATS PING: {error}"))?;
        }
        if line == "PONG" {
            return Ok(());
        }
    }
}

/// The error for a server's `-ERR` line, saying what to fix for the ones a
/// misconfigured identity gets.
pub fn server_error_message(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if lower.contains("authorization violation") || lower.contains("authentication") {
        format!(
            "NATS server rejected this client's authentication ({line}): the server \
             requires credentials, so set or check the user and password \
             (nats://user:pass@host:port) or token (nats://token@host:port) in the NATS URL"
        )
    } else if lower.contains("permissions violation") {
        format!(
            "NATS server denied a subject to this client's identity ({line}): check its \
             publish and subscribe permissions in the server config"
        )
    } else {
        format!("NATS server error: {line}")
    }
}

fn percent_decode(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let byte = bytes
                .get(index + 1..index + 3)
                .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
                .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok())
                .ok_or_else(|| "invalid percent-encoding in NATS credentials".to_owned())?;
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| "NATS credentials are not UTF-8".to_owned())
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect("a string always serializes")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(user: &str, password: &str) -> Option<NatsAuth> {
        Some(NatsAuth::UserPassword {
            user: user.to_owned(),
            password: password.to_owned(),
        })
    }

    #[test]
    fn splits_credentials_from_every_address_form() {
        assert_eq!(
            split_nats_addr("127.0.0.1:4222").unwrap(),
            (None, "127.0.0.1:4222")
        );
        assert_eq!(
            split_nats_addr("nats://127.0.0.1:4222/x?y#z").unwrap(),
            (None, "127.0.0.1:4222")
        );
        assert_eq!(
            split_nats_addr("nats://bot:s3cret@127.0.0.1:4222").unwrap(),
            (user("bot", "s3cret"), "127.0.0.1:4222")
        );
        assert_eq!(
            split_nats_addr("bot:s3cret@localhost:4222").unwrap(),
            (user("bot", "s3cret"), "localhost:4222")
        );
        assert_eq!(
            split_nats_addr("nats://t0ken@host:4222/").unwrap(),
            (Some(NatsAuth::Token("t0ken".to_owned())), "host:4222")
        );
        // Reserved characters arrive percent-encoded, and the last `@` ends
        // the credentials.
        assert_eq!(
            split_nats_addr("nats://bot:p%40ss%3Aw@rd@host:4222").unwrap(),
            (user("bot", "p@ss:w@rd"), "host:4222")
        );
        assert!(split_nats_addr("nats://bot:pass@").is_err());
        assert!(split_nats_addr("nats://bot:%zz@host:4222").is_err());
    }

    /// A password with an unencoded `/`, `?`, or `#` is still a password:
    /// the host is what follows the last `@`.
    #[test]
    fn reserved_characters_in_a_password_stay_in_the_password() {
        for password in ["pa/ss", "pa?ss", "pa#ss", "a/b?c#d"] {
            let url = format!("nats://bot:{password}@host:4222/path");
            assert_eq!(
                split_nats_addr(&url).unwrap(),
                (user("bot", password), "host:4222"),
                "{url}"
            );
            assert_eq!(redact_nats_url(&url), "nats://bot:***@host:4222/path");
            let token = format!("nats://{password}@host:4222");
            assert_eq!(redact_nats_url(&token), "nats://***@host:4222");
        }
    }

    /// `%` must be followed by two hex digits; `from_str_radix` alone also
    /// takes a sign.
    #[test]
    fn percent_escapes_need_two_hex_digits() {
        assert!(split_nats_addr("nats://bot:%+5@host:4222").is_err());
        assert!(split_nats_addr("nats://bot:%-5@host:4222").is_err());
        assert!(split_nats_addr("nats://bot:%4@host:4222").is_err());
        assert_eq!(
            split_nats_addr("nats://bot:%2f%2F@host:4222").unwrap(),
            (user("bot", "//"), "host:4222")
        );
    }

    #[test]
    fn redaction_hides_passwords_and_tokens_only() {
        assert_eq!(
            redact_nats_url("nats://bot:s3cret@127.0.0.1:4222"),
            "nats://bot:***@127.0.0.1:4222"
        );
        assert_eq!(
            redact_nats_url("nats://t0ken@127.0.0.1:4222/x"),
            "nats://***@127.0.0.1:4222/x"
        );
        assert_eq!(
            redact_nats_url("bot:s3cret@127.0.0.1:4222"),
            "bot:***@127.0.0.1:4222"
        );
        assert_eq!(
            redact_nats_url("nats://127.0.0.1:4222"),
            "nats://127.0.0.1:4222"
        );
        assert_eq!(
            redact_nats_url("nats://bot:p@ss@host:1"),
            "nats://bot:***@host:1"
        );
        assert!(!format!("{:?}", user("bot", "s3cret")).contains("s3cret"));
        assert!(!format!("{:?}", NatsAuth::Token("t0ken".to_owned())).contains("t0ken"));
    }

    #[test]
    fn connect_line_carries_only_the_given_credentials() {
        assert_eq!(
            connect_line("algo-mm-live-bot", None),
            r#"CONNECT {"verbose":false,"pedantic":false,"name":"algo-mm-live-bot"}"#
        );
        assert_eq!(
            connect_line("c", user("bot", "a\"b").as_ref()),
            r#"CONNECT {"verbose":false,"pedantic":false,"name":"c","user":"bot","pass":"a\"b"}"#
        );
        assert_eq!(
            connect_line("c", Some(&NatsAuth::Token("t".to_owned()))),
            r#"CONNECT {"verbose":false,"pedantic":false,"name":"c","auth_token":"t"}"#
        );
    }

    #[test]
    fn info_says_whether_the_server_requires_auth() {
        let info = r#"INFO {"server_id":"x","auth_required":true}"#;
        assert_eq!(info_requires_auth(info), Ok(true));
        assert_eq!(info_requires_auth("INFO {}"), Ok(false));
        assert_eq!(info_requires_auth("INFO not json"), Ok(false));
        assert!(info_requires_auth("-ERR 'x'").is_err());
    }

    #[test]
    fn server_errors_name_what_to_fix() {
        let auth = server_error_message("-ERR 'Authorization Violation'");
        assert!(auth.contains("requires credentials"), "{auth}");
        assert!(
            server_error_message("-ERR 'Permissions Violation for Publish to \"md.x\"'")
                .contains("permissions")
        );
        assert_eq!(
            server_error_message("-ERR 'Stale Connection'"),
            "NATS server error: -ERR 'Stale Connection'"
        );
    }

    /// A fake server that advertises `auth_required`. It accepts `bot`/`pw`,
    /// and a client without credentials only if `no_auth_user` is set, as a
    /// server rolling auth out gradually does; anything else gets
    /// `-ERR 'Authorization Violation'`. Returns the `CONNECT` line it read.
    fn auth_server(
        listener: std::net::TcpListener,
        no_auth_user: bool,
    ) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            writer
                .write_all(b"INFO {\"auth_required\":true}\r\n")
                .unwrap();
            let mut connect = String::new();
            if reader.read_line(&mut connect).unwrap() == 0 {
                return connect;
            }
            let anonymous = !connect.contains(r#""user""#) && !connect.contains("auth_token");
            if connect.contains(r#""user":"bot","pass":"pw""#) || (anonymous && no_auth_user) {
                writer.write_all(b"PONG\r\n").unwrap();
            } else {
                writer
                    .write_all(b"-ERR 'Authorization Violation'\r\n")
                    .unwrap();
            }
            // Hold the connection until the client closes it, so its writes
            // after the handshake never meet a closed socket.
            let mut rest = String::new();
            while reader.read_line(&mut rest).is_ok_and(|read| read > 0) {}
            connect
        })
    }

    fn fake_server(no_auth_user: bool) -> (String, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = listener.local_addr().unwrap().to_string();
        (host, auth_server(listener, no_auth_user))
    }

    #[test]
    fn a_client_authenticates_with_the_credentials_in_its_url() {
        let (host, server) = fake_server(false);
        let addr =
            crate::live_publish::nats_addr_from_url(&format!("nats://bot:pw@{host}")).unwrap();
        crate::live_consume::NatsClient::connect(&addr, "test", &[]).unwrap();
        let connect = server.join().unwrap();
        assert!(connect.contains(r#""user":"bot","pass":"pw""#), "{connect}");
    }

    #[test]
    fn wrong_credentials_fail_to_connect_without_printing_them() {
        let (host, server) = fake_server(false);
        let error =
            crate::live_consume::NatsClient::connect(&format!("bot:wrong-secret@{host}"), "t", &[])
                .err()
                .expect("rejected credentials fail the connect");
        let message = format!("{error:#}");
        assert!(
            message.contains("rejected this client's authentication"),
            "{message}"
        );
        assert!(!message.contains("wrong-secret"), "{message}");
        server.join().unwrap();
    }

    /// A server that requires auth refuses a client without credentials at
    /// connect, with the error saying credentials are needed.
    #[test]
    fn a_server_that_requires_auth_fails_a_client_without_credentials() {
        let (host, server) = fake_server(false);
        let error = crate::live_consume::NatsClient::connect(&host, "t", &[])
            .err()
            .expect("no credentials fail the connect");
        assert!(format!("{error:#}").contains("requires credentials"));
        drop(error);
        assert!(server.join().unwrap().starts_with("CONNECT "));
    }

    /// A server with a `no_auth_user` advertises `auth_required` yet accepts
    /// a client with no credentials, so the client must not refuse first.
    #[test]
    fn a_no_auth_user_server_accepts_a_client_without_credentials() {
        let (host, server) = fake_server(true);
        crate::live_consume::NatsClient::connect(&host, "t", &[]).unwrap();
        let connect = server.join().unwrap();
        assert!(!connect.contains("pass"), "{connect}");
    }
}
