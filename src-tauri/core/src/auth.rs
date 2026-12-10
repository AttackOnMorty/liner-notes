//! Sign-ins: "Sign in with ChatGPT" (dynamic-client OAuth + PKCE) and Spotify PKCE,
//! token refresh, and the temporary loopback listener that receives the OAuth callback.
//! Ported from `server/chatgpt-auth.ts`, the Spotify half of `server/spotify-queue.ts`
//! and the `/oauth/*` routes of `server/index.ts`.

mod chatgpt;
mod loopback;
mod page;
mod spotify;
#[cfg(test)]
pub(crate) mod test_server;

use std::collections::HashMap;
use std::sync::Mutex;

use base64::alphabet;
use base64::engine::{
    general_purpose::URL_SAFE_NO_PAD, DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig,
};
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};

pub use chatgpt::{
    Bearer, ChatGptAuth, ChatGptEndpoints, CHATGPT_REFRESH_MARGIN_MS, DYNAMIC_CLIENT_ID,
    OPENAI_AUTHORIZE_URL, OPENAI_RESOURCE, OPENAI_SCOPES, OPENAI_TOKEN_URL,
};
pub use loopback::{
    is_allowed_host, redirect_uri, SignInError, SignInManager, SignInSession, SignInSuccess,
    CHATGPT_CALLBACK_PATH, LOOPBACK_HOST, LOOPBACK_PORT, SIGN_IN_TIMEOUT, SPOTIFY_CALLBACK_PATH,
};
pub use page::{escape_html, render_oauth_result_page};
pub use spotify::{
    SpotifyAuth, SpotifyEndpoints, SPOTIFY_AUTH_URL, SPOTIFY_REFRESH_MARGIN_MS, SPOTIFY_SCOPES,
    SPOTIFY_TOKEN_URL,
};

/// Settings keys read and written through [`TokenStore::get_value`] / [`TokenStore::set_value`].
pub mod keys {
    /// The `oaiapp_...` client id OpenAI issued on the first sign-in.
    pub const CHATGPT_DYNAMIC_CLIENT_ID: &str = "chatgpt_dynamic_client_id";
    /// `urn:uuid:...` identifying this install to OpenAI.
    pub const CHATGPT_EXT_AGENT_HOST_ID: &str = "chatgpt_ext_agent_host_id";
    /// The user's own Spotify app client id.
    pub const SPOTIFY_CLIENT_ID: &str = "spotify_client_id";
    /// The OpenAI API key fallback used when ChatGPT is not signed in.
    pub const OPENAI_API_KEY: &str = "openai_api_key";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    Chatgpt,
    Spotify,
}

impl Provider {
    /// The `oauth_tokens.provider` column value.
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Chatgpt => "chatgpt",
            Provider::Spotify => "spotify",
        }
    }
}

/// Mirrors `OAuthTokenRecord` in `server/db.ts` (one row of `oauth_tokens`).
#[derive(Debug, Clone, PartialEq)]
pub struct OAuthTokenRecord {
    pub provider: Provider,
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix epoch milliseconds.
    pub expires_at: Option<i64>,
    pub client_id: Option<String>,
    pub email: Option<String>,
    pub raw_json: Option<String>,
    /// ISO-8601 with milliseconds, like `new Date().toISOString()`.
    pub updated_at: String,
}

/// Where tokens and sign-in settings live. The app implements this over the store and Keychain.
pub trait TokenStore: Send + Sync {
    fn get(&self, provider: Provider) -> Option<OAuthTokenRecord>;
    fn save(&self, rec: &OAuthTokenRecord);
    fn delete(&self, provider: Provider);
    fn get_value(&self, key: &str) -> Option<String>;
    fn set_value(&self, key: &str, value: Option<&str>);
}

/// An in-memory [`TokenStore`], for tests.
#[derive(Default)]
pub struct MemoryTokenStore {
    tokens: Mutex<HashMap<Provider, OAuthTokenRecord>>,
    values: Mutex<HashMap<String, String>>,
}

impl TokenStore for MemoryTokenStore {
    fn get(&self, provider: Provider) -> Option<OAuthTokenRecord> {
        self.tokens.lock().unwrap().get(&provider).cloned()
    }
    fn save(&self, rec: &OAuthTokenRecord) {
        self.tokens
            .lock()
            .unwrap()
            .insert(rec.provider, rec.clone());
    }
    fn delete(&self, provider: Provider) {
        self.tokens.lock().unwrap().remove(&provider);
    }
    fn get_value(&self, key: &str) -> Option<String> {
        self.values.lock().unwrap().get(key).cloned()
    }
    fn set_value(&self, key: &str, value: Option<&str>) {
        let mut values = self.values.lock().unwrap();
        match value {
            Some(v) => values.insert(key.to_string(), v.to_string()),
            None => values.remove(key),
        };
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("{0}")]
    InvalidState(&'static str),
    #[error("ChatGPT token exchange failed ({status}): {body}")]
    ChatGptExchange { status: u16, body: String },
    #[error("Spotify token exchange failed ({0})")]
    SpotifyExchange(u16),
    #[error("Refresh failed ({0})")]
    RefreshRejected(u16),
    #[error("Paste your Spotify Client ID to continue.")]
    MissingClientId,
    #[error("Couldn't open the sign-in port {port}: {source}")]
    Bind { port: u16, source: std::io::Error },
    #[error("fetch failed: {0}")]
    Http(#[from] reqwest::Error),
}

/// An authorization URL and the `state` it carries.
#[derive(Debug, Clone)]
pub struct AuthorizationRequest {
    pub auth_url: String,
    pub state: String,
}

pub(crate) fn base64_url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn random_base64_url(len: usize) -> String {
    let mut buf = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut buf);
    base64_url(&buf)
}

/// RFC 7636 S256: base64url(sha256(verifier)) without padding.
pub fn pkce_challenge(verifier: &str) -> String {
    base64_url(&Sha256::digest(verifier.as_bytes()))
}

/// A PKCE verifier (48 random bytes, base64url) and its S256 challenge.
pub(crate) fn new_pkce() -> (String, String) {
    let verifier = random_base64_url(48);
    let challenge = pkce_challenge(&verifier);
    (verifier, challenge)
}

const LENIENT_URL_SAFE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// The JSON payload of a JWT, without verifying it (only used to read the email claim).
pub(crate) fn decode_jwt_payload(token: &str) -> Option<serde_json::Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = LENIENT_URL_SAFE.decode(payload).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub(crate) fn iso_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// `expires_in ? Date.now() + expires_in * 1000 : undefined`
pub(crate) fn expires_at(expires_in: Option<f64>) -> Option<i64> {
    expires_in
        .filter(|s| *s != 0.0 && s.is_finite())
        .map(|s| now_ms() + (s * 1000.0) as i64)
}

pub(crate) fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|v| !v.is_empty())
}

pub(crate) fn form_body(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_matches_rfc_7636_appendix_b() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let (verifier, challenge) = new_pkce();
        assert_eq!(verifier.len(), 64); // 48 bytes -> 64 base64url chars
        assert!(verifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_eq!(challenge, pkce_challenge(&verifier));
        assert_eq!(challenge.len(), 43);
    }

    #[test]
    fn decodes_jwt_payload_without_padding() {
        let payload = base64_url(br#"{"email":"a@b.co"}"#);
        let token = format!("h.{payload}.s");
        assert_eq!(decode_jwt_payload(&token).unwrap()["email"], "a@b.co");
        assert!(decode_jwt_payload("nodots").is_none());
    }
}
