//! Credentials for the NATS clients in this repo, read from the NATS URL.
//!
//! A URL names its credentials the standard way: `nats://user:pass@host:port`
//! for a user and password, `nats://token@host:port` for a token. They go to
//! the server only in `CONNECT`, once per connection, so authenticating costs
//! nothing per message.
//!
//! An address handed to a client keeps its credentials (`user:pass@host:port`),
//! so it is a secret: print or log one only through [`redact_nats_url`].

use serde::Deserialize;
use std::fmt::Write as _;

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

/// Split an address into its credentials, if any, and `host:port`. Takes a
/// bare address or a whole URL; a scheme and anything after the authority are
/// dropped. User, password, and token are percent-decoded.
pub fn split_nats_addr(addr: &str) -> Result<(Option<NatsAuth>, &str), String> {
    let authority = authority(addr.trim());
    let Some((userinfo, host)) = authority.rsplit_once('@') else {
        return Ok((None, authority));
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
/// URL or address, or an error that quotes one. A user name stays, so a log
/// still says which identity connected.
pub fn redact_nats_url(value: &str) -> String {
    let start = value.find("://").map_or(0, |index| index + 3);
    let authority_len = value[start..]
        .find(['/', '?', '#', ' ', '\t', '\r', '\n'])
        .unwrap_or(value.len() - start);
    let authority = &value[start..start + authority_len];
    let Some((userinfo, _)) = authority.rsplit_once('@') else {
        return value.to_owned();
    };
    let redacted = match userinfo.split_once(':') {
        Some((user, _)) => format!("{user}:***"),
        None => "***".to_owned(),
    };
    format!(
        "{}{redacted}{}",
        &value[..start],
        &value[start + userinfo.len()..]
    )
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

/// Check the server's `INFO` line before connecting: a server that requires
/// credentials refuses a client without them, and saying so here is clearer
/// than the `Authorization Violation` that would follow.
pub(crate) fn check_info(info_line: &str, auth: Option<&NatsAuth>) -> Result<(), String> {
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
    // An INFO this cannot read still lets the client try; the server decides.
    let required = serde_json::from_str::<Info>(json).is_ok_and(|info| info.auth_required);
    if required && auth.is_none() {
        return Err(
            "NATS server requires authentication, but the NATS URL has no \
                    credentials: use nats://user:pass@host:port or nats://token@host:port"
                .to_owned(),
        );
    }
    Ok(())
}

/// The error for a server's `-ERR` line, saying what to fix for the ones a
/// misconfigured identity gets.
pub fn server_error_message(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if lower.contains("authorization violation") || lower.contains("authentication") {
        format!(
            "NATS server rejected this client's credentials ({line}): check the user, \
             password, or token in the NATS URL"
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

fn authority(addr: &str) -> &str {
    let rest = addr.split_once("://").map_or(addr, |(_, rest)| rest);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    &rest[..end]
}

fn percent_decode(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = value
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .ok_or_else(|| "invalid percent-encoding in NATS credentials".to_owned())?;
            decoded.push(hex);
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
    fn a_server_that_requires_auth_refuses_a_client_without_credentials() {
        let info = r#"INFO {"server_id":"x","auth_required":true}"#;
        let error = check_info(info, None).unwrap_err();
        assert!(error.contains("requires authentication"), "{error}");
        assert!(check_info(info, user("bot", "pw").as_ref()).is_ok());
        assert!(check_info("INFO {}", None).is_ok());
        assert!(check_info("-ERR 'x'", None).is_err());
    }

    #[test]
    fn server_errors_name_what_to_fix() {
        assert!(server_error_message("-ERR 'Authorization Violation'").contains("credentials"));
        assert!(
            server_error_message("-ERR 'Permissions Violation for Publish to \"md.x\"'")
                .contains("permissions")
        );
        assert_eq!(
            server_error_message("-ERR 'Stale Connection'"),
            "NATS server error: -ERR 'Stale Connection'"
        );
    }

    /// A fake server that requires `bot`/`pw`: it answers a client's
    /// `CONNECT` and `PING` with `PONG`, or with `-ERR`, and returns the
    /// `CONNECT` line it read.
    fn auth_server(listener: std::net::TcpListener) -> std::thread::JoinHandle<String> {
        use std::io::{BufRead, BufReader, Write};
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
            if connect.contains(r#""user":"bot","pass":"pw""#) {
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

    fn fake_server() -> (String, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = listener.local_addr().unwrap().to_string();
        (host, auth_server(listener))
    }

    #[test]
    fn a_client_authenticates_with_the_credentials_in_its_url() {
        let (host, server) = fake_server();
        let addr =
            crate::live_publish::nats_addr_from_url(&format!("nats://bot:pw@{host}")).unwrap();
        crate::live_consume::NatsClient::connect(&addr, "test", &[]).unwrap();
        let connect = server.join().unwrap();
        assert!(connect.contains(r#""user":"bot","pass":"pw""#), "{connect}");
    }

    #[test]
    fn wrong_credentials_fail_to_connect_without_printing_them() {
        let (host, server) = fake_server();
        let error =
            crate::live_consume::NatsClient::connect(&format!("bot:wrong-secret@{host}"), "t", &[])
                .err()
                .expect("rejected credentials fail the connect");
        let message = format!("{error:#}");
        assert!(
            message.contains("rejected this client's credentials"),
            "{message}"
        );
        assert!(!message.contains("wrong-secret"), "{message}");
        server.join().unwrap();
    }

    #[test]
    fn a_server_that_requires_auth_fails_a_client_without_credentials() {
        let (host, server) = fake_server();
        let error = crate::live_consume::NatsClient::connect(&host, "t", &[])
            .err()
            .expect("no credentials fail the connect");
        assert!(format!("{error:#}").contains("requires authentication"));
        drop(error);
        // The client sent nothing before closing.
        assert_eq!(server.join().unwrap(), "");
    }
}
