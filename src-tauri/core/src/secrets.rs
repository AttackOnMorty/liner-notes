//! Secrets (OAuth tokens and API keys) live in the macOS Keychain, not in SQLite.
//!
//! What counts as a secret: OAuth access/refresh tokens (they grant access to the
//! user's ChatGPT and Spotify accounts) and the OpenAI and Fish API keys (they bill
//! the user). Client ids (the Spotify client id, the ChatGPT dynamic client id) are
//! public OAuth identifiers that appear in authorization URLs, so they stay in the
//! settings table (see `Store`).

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

/// Keychain service name every item is stored under.
pub const KEYCHAIN_SERVICE: &str = "Liner Notes";

pub const OPENAI_API_KEY: &str = "openai_api_key";
pub const FISH_API_KEY: &str = "fish_api_key";

/// String values by key. Implementations must be cheap to read repeatedly:
/// `Store::get_settings` reads several keys on every snapshot.
pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
    /// Deleting a missing key is not an error.
    fn delete(&self, key: &str) -> Result<()>;

    fn oauth_token(&self, provider: OAuthProvider) -> Result<Option<OAuthTokenRecord>> {
        match self.get(provider.secret_key())? {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    fn save_oauth_token(&self, record: &OAuthTokenRecord) -> Result<()> {
        self.set(
            record.provider.secret_key(),
            &serde_json::to_string(record)?,
        )
    }

    fn delete_oauth_token(&self, provider: OAuthProvider) -> Result<()> {
        self.delete(provider.secret_key())
    }

    fn openai_api_key(&self) -> Result<Option<String>> {
        non_empty(self.get(OPENAI_API_KEY)?)
    }

    /// `None` or a blank key removes it; otherwise the trimmed key is stored.
    fn set_openai_api_key(&self, key: Option<&str>) -> Result<()> {
        set_or_delete(self, OPENAI_API_KEY, key)
    }

    fn fish_api_key(&self) -> Result<Option<String>> {
        non_empty(self.get(FISH_API_KEY)?)
    }

    /// `None` or a blank key removes it; otherwise the trimmed key is stored.
    fn set_fish_api_key(&self, key: Option<&str>) -> Result<()> {
        set_or_delete(self, FISH_API_KEY, key)
    }
}

fn non_empty(value: Option<String>) -> Result<Option<String>> {
    Ok(value.filter(|v| !v.is_empty()))
}

fn set_or_delete<S: SecretStore + ?Sized>(store: &S, key: &str, value: Option<&str>) -> Result<()> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => store.set(key, v),
        None => store.delete(key),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OAuthProvider {
    Chatgpt,
    Spotify,
}

impl OAuthProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            OAuthProvider::Chatgpt => "chatgpt",
            OAuthProvider::Spotify => "spotify",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "chatgpt" => Some(OAuthProvider::Chatgpt),
            "spotify" => Some(OAuthProvider::Spotify),
            _ => None,
        }
    }

    fn secret_key(self) -> &'static str {
        match self {
            OAuthProvider::Chatgpt => "oauth_token.chatgpt",
            OAuthProvider::Spotify => "oauth_token.spotify",
        }
    }
}

/// Port of `OAuthTokenRecord` from server/db.ts, stored as JSON per provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthTokenRecord {
    pub provider: OAuthProvider,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Unix epoch milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_json: Option<String>,
    pub updated_at: String,
}

/// In-memory store for tests.
#[derive(Default)]
pub struct MemorySecretStore {
    values: Mutex<HashMap<String, String>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemorySecretStore {
    fn get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.values.lock().unwrap().get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        self.values
            .lock()
            .unwrap()
            .insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<()> {
        self.values.lock().unwrap().remove(key);
        Ok(())
    }
}

/// macOS Keychain, one generic-password item per key under service "Liner Notes".
/// Values are cached in memory after the first read (as db.ts cached tokens), since
/// Keychain reads are slow and settings are read on every snapshot.
#[cfg(target_os = "macos")]
#[derive(Default)]
pub struct KeychainSecretStore {
    cache: Mutex<HashMap<String, Option<String>>>,
}

#[cfg(target_os = "macos")]
impl KeychainSecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn entry(key: &str) -> Result<keyring::Entry> {
        Ok(keyring::Entry::new(KEYCHAIN_SERVICE, key)?)
    }
}

#[cfg(target_os = "macos")]
impl SecretStore for KeychainSecretStore {
    fn get(&self, key: &str) -> Result<Option<String>> {
        let mut cache = self.cache.lock().unwrap();
        if let Some(cached) = cache.get(key) {
            return Ok(cached.clone());
        }
        let value = match Self::entry(key)?.get_password() {
            Ok(v) => Some(v),
            Err(keyring::Error::NoEntry) => None,
            Err(e) => return Err(e.into()),
        };
        cache.insert(key.to_string(), value.clone());
        Ok(value)
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        let mut cache = self.cache.lock().unwrap();
        Self::entry(key)?.set_password(value)?;
        cache.insert(key.to_string(), Some(value.to_string()));
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<()> {
        let mut cache = self.cache.lock().unwrap();
        match Self::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => return Err(e.into()),
        }
        cache.insert(key.to_string(), None);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(provider: OAuthProvider) -> OAuthTokenRecord {
        OAuthTokenRecord {
            provider,
            access_token: "access".into(),
            refresh_token: Some("refresh".into()),
            expires_at: Some(1_765_000_000_000),
            client_id: Some("client".into()),
            email: Some("listener@example.com".into()),
            raw_json: None,
            updated_at: "2026-12-07T01:00:00.000Z".into(),
        }
    }

    #[test]
    fn secrets_oauth_tokens_round_trip_per_provider() {
        let s = MemorySecretStore::new();
        assert_eq!(s.oauth_token(OAuthProvider::Chatgpt).unwrap(), None);
        s.save_oauth_token(&token(OAuthProvider::Chatgpt)).unwrap();
        assert_eq!(
            s.oauth_token(OAuthProvider::Chatgpt).unwrap(),
            Some(token(OAuthProvider::Chatgpt))
        );
        assert_eq!(s.oauth_token(OAuthProvider::Spotify).unwrap(), None);

        let json = s.get("oauth_token.chatgpt").unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["provider"], "chatgpt");
        assert_eq!(v["accessToken"], "access");
        assert!(v.get("rawJson").is_none());

        s.delete_oauth_token(OAuthProvider::Chatgpt).unwrap();
        assert_eq!(s.oauth_token(OAuthProvider::Chatgpt).unwrap(), None);
        s.delete_oauth_token(OAuthProvider::Chatgpt).unwrap();
    }

    #[test]
    fn secrets_api_keys_are_trimmed_and_blank_deletes() {
        let s = MemorySecretStore::new();
        s.set_fish_api_key(Some("  fish-key \n")).unwrap();
        assert_eq!(s.fish_api_key().unwrap().as_deref(), Some("fish-key"));
        s.set_fish_api_key(Some("   ")).unwrap();
        assert_eq!(s.fish_api_key().unwrap(), None);

        s.set_openai_api_key(Some("sk-test")).unwrap();
        assert_eq!(s.openai_api_key().unwrap().as_deref(), Some("sk-test"));
        s.set_openai_api_key(None).unwrap();
        assert_eq!(s.openai_api_key().unwrap(), None);
    }
}
