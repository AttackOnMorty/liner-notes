//! Adapters that connect the ported modules to each other:
//! - [`Store`] as the research pipeline's cache ([`ResearchStore`]);
//! - [`AppTokenStore`]: sign-in tokens and the OpenAI key in the [`SecretStore`],
//!   client ids in the settings table;
//! - [`ChatGptCredentials`]: the OpenAI bearer from [`ChatGptAuth::valid_bearer`];
//! - [`fish_api_key_provider`]: the Fish Audio key from the secret store;
//! - [`EnvKeyFallback`]: v19's `OPENAI_API_KEY` / `FISH_API_KEY` environment fallbacks;
//! - [`resolve_audio_path`]: `/audio/<file>` URLs to files in the audio folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use percent_encoding::percent_decode_str;

use crate::auth::{keys, ChatGptAuth, OAuthTokenRecord, Provider, TokenStore};
use crate::llm::{AuthMode, OpenAiCredentials};
use crate::research::{FactSheetRecord, ResearchStore};
use crate::secrets::{SecretStore, FISH_API_KEY, OPENAI_API_KEY};
use crate::store::Store;
use crate::tts::ApiKeyProvider;
use crate::types::BroadcastNote;

impl ResearchStore for Store {
    fn get_fact_sheet(&self, track_key: &str) -> anyhow::Result<Option<FactSheetRecord>> {
        Store::get_fact_sheet(self, track_key)
    }

    fn save_fact_sheet(&self, record: &FactSheetRecord) -> anyhow::Result<()> {
        Store::save_fact_sheet(self, record)
    }

    fn get_latest_broadcast_for_track(
        &self,
        track_key: &str,
    ) -> anyhow::Result<Option<BroadcastNote>> {
        Store::get_latest_broadcast_for_track(self, track_key)
    }

    fn save_broadcast(&self, note: &BroadcastNote) -> anyhow::Result<()> {
        Store::save_broadcast(self, note)
    }
}

/// The sign-in [`TokenStore`]: OAuth tokens and the OpenAI API key are secrets
/// (Keychain); the ChatGPT client id and install id and the Spotify client id are
/// public identifiers kept in settings. `TokenStore` cannot fail, so storage errors
/// are logged and read as "nothing stored".
pub struct AppTokenStore {
    store: Arc<Store>,
    secrets: Arc<dyn SecretStore>,
}

impl AppTokenStore {
    pub fn new(store: Arc<Store>, secrets: Arc<dyn SecretStore>) -> Self {
        Self { store, secrets }
    }
}

fn logged<T>(what: &str, result: anyhow::Result<T>) -> Option<T> {
    match result {
        Ok(v) => Some(v),
        Err(err) => {
            eprintln!("[liner-notes] {what} failed: {err:#}");
            None
        }
    }
}

impl TokenStore for AppTokenStore {
    fn get(&self, provider: Provider) -> Option<OAuthTokenRecord> {
        logged("reading a sign-in token", self.secrets.oauth_token(provider)).flatten()
    }

    fn save(&self, rec: &OAuthTokenRecord) {
        logged("saving a sign-in token", self.secrets.save_oauth_token(rec));
    }

    fn delete(&self, provider: Provider) {
        logged(
            "deleting a sign-in token",
            self.secrets.delete_oauth_token(provider),
        );
    }

    fn get_value(&self, key: &str) -> Option<String> {
        if key == keys::OPENAI_API_KEY {
            return logged("reading the OpenAI key", self.secrets.openai_api_key()).flatten();
        }
        logged("reading a setting", self.store.get_setting(key))
            .flatten()
            .filter(|v| !v.is_empty())
    }

    fn set_value(&self, key: &str, value: Option<&str>) {
        if key == keys::OPENAI_API_KEY {
            logged(
                "saving the OpenAI key",
                self.secrets.set_openai_api_key(value),
            );
            return;
        }
        let result = match value {
            Some(v) => self.store.set_setting(key, v),
            None => self.store.delete_setting(key),
        };
        logged("saving a setting", result);
    }
}

/// No ChatGPT sign-in and no OpenAI API key.
#[derive(Debug, thiserror::Error)]
#[error("Not signed in to ChatGPT")]
pub struct NotSignedIn;

/// OpenAI credentials for research and chat: the ChatGPT token (refreshed when
/// close to expiry), else the API key (`getValidBearerToken`).
pub struct ChatGptCredentials(pub Arc<ChatGptAuth>);

#[async_trait]
impl OpenAiCredentials for ChatGptCredentials {
    async fn bearer(&self) -> anyhow::Result<(String, AuthMode)> {
        match self.0.valid_bearer().await {
            Some(bearer) => Ok((bearer.token, bearer.mode)),
            None => Err(NotSignedIn.into()),
        }
    }
}

/// The Fish Audio key, read on every synthesis so a key saved in Settings applies at once.
pub fn fish_api_key_provider(secrets: Arc<dyn SecretStore>) -> ApiKeyProvider {
    Arc::new(move || {
        logged("reading the Fish Audio key", secrets.fish_api_key()).flatten()
    })
}

/// v19 read `OPENAI_API_KEY` and `FISH_API_KEY` from the environment when no key
/// was saved (`getOpenAiApiKey` / `getFishApiKey`, server/db.ts). Wrapping the
/// secret store keeps that for every reader: settings, research and speech.
pub struct EnvKeyFallback<S> {
    inner: S,
}

impl<S: SecretStore> EnvKeyFallback<S> {
    pub fn new(inner: S) -> Self {
        Self { inner }
    }
}

impl<S: SecretStore> SecretStore for EnvKeyFallback<S> {
    fn get(&self, key: &str) -> anyhow::Result<Option<String>> {
        let stored = self.inner.get(key)?.filter(|v| !v.is_empty());
        if stored.is_some() {
            return Ok(stored);
        }
        let env_name = match key {
            OPENAI_API_KEY => "OPENAI_API_KEY",
            FISH_API_KEY => "FISH_API_KEY",
            _ => return Ok(stored),
        };
        Ok(std::env::var(env_name).ok().filter(|v| !v.is_empty()))
    }

    fn set(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.inner.set(key, value)
    }

    fn delete(&self, key: &str) -> anyhow::Result<()> {
        self.inner.delete(key)
    }
}

/// The file behind a note's `/audio/<file>` URL, if it exists. The name is
/// percent-decoded; anything that could leave the audio folder (a path separator,
/// `.` or `..`) is refused, as the v19 audio route did.
pub fn resolve_audio_path(audio_dir: &Path, audio_url: Option<&str>) -> Option<PathBuf> {
    let url = audio_url.filter(|u| !u.is_empty())?;
    let encoded = url.strip_prefix("/audio/").unwrap_or(url);
    let name = percent_decode_str(encoded).decode_utf8().ok()?;
    if name.is_empty()
        || name == "."
        || name.contains("..")
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return None;
    }
    let path = audio_dir.join(name.as_ref());
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::{MemorySecretStore, OAuthProvider};

    fn store() -> (tempfile::TempDir, Arc<Store>) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        (dir, store)
    }

    #[test]
    fn token_store_keeps_secrets_in_the_secret_store_and_ids_in_settings() {
        let (_dir, store) = store();
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
        let ts = AppTokenStore::new(store.clone(), secrets.clone());

        let rec = OAuthTokenRecord {
            provider: OAuthProvider::Spotify,
            access_token: "access".into(),
            refresh_token: Some("refresh".into()),
            expires_at: Some(1),
            client_id: Some("client".into()),
            email: None,
            raw_json: None,
            updated_at: "2026-12-10T00:00:00.000Z".into(),
        };
        ts.save(&rec);
        assert_eq!(secrets.oauth_token(OAuthProvider::Spotify).unwrap(), Some(rec.clone()));
        assert_eq!(ts.get(Provider::Spotify), Some(rec));
        ts.delete(Provider::Spotify);
        assert_eq!(ts.get(Provider::Spotify), None);

        ts.set_value(keys::OPENAI_API_KEY, Some(" sk-test "));
        assert_eq!(secrets.openai_api_key().unwrap().as_deref(), Some("sk-test"));
        assert_eq!(store.get_setting(keys::OPENAI_API_KEY).unwrap(), None);
        assert_eq!(ts.get_value(keys::OPENAI_API_KEY).as_deref(), Some("sk-test"));

        ts.set_value(keys::CHATGPT_DYNAMIC_CLIENT_ID, Some("oaiapp_1"));
        ts.set_value(keys::SPOTIFY_CLIENT_ID, Some("spotify-client"));
        assert_eq!(
            store.get_setting(keys::CHATGPT_DYNAMIC_CLIENT_ID).unwrap().as_deref(),
            Some("oaiapp_1")
        );
        assert_eq!(store.chatgpt_dynamic_client_id().unwrap().as_deref(), Some("oaiapp_1"));
        assert_eq!(ts.get_value(keys::SPOTIFY_CLIENT_ID).as_deref(), Some("spotify-client"));
        assert_eq!(
            store.get_settings(&*secrets).unwrap().spotify_client_id.as_deref(),
            Some("spotify-client")
        );
        ts.set_value(keys::SPOTIFY_CLIENT_ID, None);
        assert_eq!(ts.get_value(keys::SPOTIFY_CLIENT_ID), None);
    }

    #[tokio::test]
    async fn credentials_come_from_the_chatgpt_sign_in_or_the_api_key() {
        let (_dir, store) = store();
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
        let auth = Arc::new(ChatGptAuth::new(Arc::new(AppTokenStore::new(
            store,
            secrets.clone(),
        ))));
        let creds = ChatGptCredentials(auth);
        assert!(creds.bearer().await.is_err());

        secrets.set_openai_api_key(Some("sk-key")).unwrap();
        assert_eq!(creds.bearer().await.unwrap(), ("sk-key".into(), AuthMode::ApiKey));

        secrets
            .save_oauth_token(&OAuthTokenRecord {
                provider: OAuthProvider::Chatgpt,
                access_token: "chatgpt-token".into(),
                refresh_token: None,
                expires_at: None,
                client_id: None,
                email: None,
                raw_json: None,
                updated_at: "2026-12-10T00:00:00.000Z".into(),
            })
            .unwrap();
        assert_eq!(
            creds.bearer().await.unwrap(),
            ("chatgpt-token".into(), AuthMode::ChatgptOauth)
        );
    }

    #[test]
    fn fish_key_provider_reads_the_current_key() {
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
        let provider = fish_api_key_provider(secrets.clone());
        assert_eq!(provider(), None);
        secrets.set_fish_api_key(Some("fish")).unwrap();
        assert_eq!(provider().as_deref(), Some("fish"));
    }

    #[test]
    fn env_fallback_only_fills_missing_api_keys() {
        let secrets = EnvKeyFallback::new(MemorySecretStore::new());
        // Unique variable values are not needed: only these two names are consulted.
        let fish = std::env::var("FISH_API_KEY").ok();
        secrets.set("other", "x").unwrap();
        assert_eq!(secrets.get("other").unwrap().as_deref(), Some("x"));
        assert_eq!(secrets.get("missing").unwrap(), None);
        assert_eq!(secrets.fish_api_key().unwrap(), fish.filter(|v| !v.is_empty()));
        secrets.set_fish_api_key(Some("saved")).unwrap();
        assert_eq!(secrets.fish_api_key().unwrap().as_deref(), Some("saved"));
    }

    #[test]
    fn audio_urls_resolve_inside_the_audio_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("audio");
        std::fs::create_dir_all(&audio).unwrap();
        std::fs::write(audio.join("fish_adrian-abc.mp3"), b"mp3").unwrap();
        std::fs::write(audio.join("a b.mp3"), b"mp3").unwrap();
        std::fs::write(dir.path().join("secret.mp3"), b"x").unwrap();

        assert_eq!(
            resolve_audio_path(&audio, Some("/audio/fish_adrian-abc.mp3")),
            Some(audio.join("fish_adrian-abc.mp3"))
        );
        assert_eq!(
            resolve_audio_path(&audio, Some("/audio/a%20b.mp3")),
            Some(audio.join("a b.mp3"))
        );
        assert_eq!(resolve_audio_path(&audio, Some("/audio/missing.mp3")), None);
        assert_eq!(resolve_audio_path(&audio, None), None);
        assert_eq!(resolve_audio_path(&audio, Some("")), None);
        for bad in [
            "/audio/..%2Fsecret.mp3",
            "/audio/../secret.mp3",
            "/audio/%2E%2E",
            "/audio/.",
            "/audio/sub%5Cx.mp3",
            "/audio/%FF",
        ] {
            assert_eq!(resolve_audio_path(&audio, Some(bad)), None, "{bad}");
        }
    }
}
