//! Signing Perpl API requests with an Ed25519 API key, as Perpl's API
//! reference describes: REST requests sign a canonical string of six fields,
//! the trading socket's sign-in one of four. Ed25519 signatures are
//! deterministic (RFC 8032), so no signing nonce can repeat or leak.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

/// An enrolled API key: the opaque token Perpl issued and the Ed25519 secret
/// it was enrolled with. Deliberately no `Debug`.
pub(crate) struct ApiKey {
    token: String,
    signing: SigningKey,
}

impl ApiKey {
    /// `secret_hex` is the 32-byte Ed25519 private key, hex, with or without
    /// `0x`.
    pub(crate) fn new(token: &str, secret_hex: &str) -> Result<Self, String> {
        if token.trim().is_empty() {
            return Err("the Perpl API key token is empty".to_owned());
        }
        let mut bytes = hex::decode(secret_hex.trim().trim_start_matches("0x"))
            .map_err(|_| "the Perpl API secret is not hex".to_owned())?;
        let secret: Result<[u8; 32], _> = bytes.as_slice().try_into();
        bytes.zeroize();
        let mut secret = secret.map_err(|_| "the Perpl API secret is not 32 bytes".to_owned())?;
        let signing = SigningKey::from_bytes(&secret);
        secret.zeroize();
        Ok(Self {
            token: token.trim().to_owned(),
            signing,
        })
    }

    fn sign(&self, canonical: &str) -> String {
        URL_SAFE_NO_PAD.encode(self.signing.sign(canonical.as_bytes()).to_bytes())
    }

    /// The four `X-API-*` headers for a REST request: `target` is the path
    /// and query as sent, without the `/api` prefix (`/v1/trading/orders`).
    pub(crate) fn rest_headers(
        &self,
        chain_id: u64,
        method: &str,
        target: &str,
        body: &[u8],
        timestamp_ms: u64,
        nonce: &str,
    ) -> [(&'static str, String); 4] {
        let canonical = format!(
            "{chain_id}\n{method}\n{target}\n{timestamp_ms}\n{nonce}\n{}",
            hex::encode(Sha256::digest(body))
        );
        [
            ("X-API-Key", self.token.clone()),
            ("X-API-Timestamp", timestamp_ms.to_string()),
            ("X-API-Nonce", nonce.to_owned()),
            ("X-API-Signature", self.sign(&canonical)),
        ]
    }

    /// The trading socket's first frame (`ApiKeySignIn`, `mt` 29).
    pub(crate) fn sign_in_frame(&self, chain_id: u64, timestamp_ms: u64, nonce: &str) -> Value {
        let canonical = format!("{chain_id}\ntrading-ws-signin\n{timestamp_ms}\n{nonce}");
        json!({
            "mt": 29,
            "chain_id": chain_id,
            "api_key": self.token,
            "timestamp": timestamp_ms.to_string(),
            "nonce": nonce,
            "signature": self.sign(&canonical),
        })
    }
}

/// A fresh request nonce: 16 random bytes, base64url.
pub(crate) fn request_nonce() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| format!("no randomness from the OS: {error}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
