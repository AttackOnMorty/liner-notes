//! Adapters that connect the ported modules to each other:
//! - [`Store`] as the research pipeline's cache ([`ResearchStore`]);
//! - [`AppTokenStore`]: sign-in tokens in the [`SecretStore`],
//!   client ids in the settings table;
//! - [`ChatGptCredentials`]: the OpenAI bearer from [`ChatGptAuth::valid_bearer`];
//! - [`fish_api_key_provider`]: the Fish Audio key from the secret store;
//! - [`resolve_audio_path`]: `/audio/<file>` URLs to files in the audio folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use percent_encoding::percent_decode_str;

use crate::auth::{ChatGptAuth, OAuthTokenRecord, Provider, TokenStore};
use crate::llm::OpenAiCredentials;
use crate::research::{FactSheetRecord, ResearchStore};
use crate::secrets::SecretStore;
use crate::store::Store;
use crate::tts::ApiKeyProvider;
use crate::types::{BroadcastNote, VoiceId};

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
        voice: VoiceId,
    ) -> anyhow::Result<Option<BroadcastNote>> {
        Store::get_latest_broadcast_for_track(self, track_key, voice)
    }

    fn save_broadcast(&self, note: &BroadcastNote) -> anyhow::Result<()> {
        Store::save_broadcast(self, note)
    }
}

/// The sign-in [`TokenStore`]: OAuth tokens are secrets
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
        logged("reading a setting", self.store.get_setting(key))
            .flatten()
            .filter(|v| !v.is_empty())
    }

    fn set_value(&self, key: &str, value: Option<&str>) {
        let result = match value {
            Some(v) => self.store.set_setting(key, v),
            None => self.store.delete_setting(key),
        };
        logged("saving a setting", result);
    }
}

/// No ChatGPT sign-in.
#[derive(Debug, thiserror::Error)]
#[error("Not signed in to ChatGPT")]
pub struct NotSignedIn;

/// OpenAI credentials for research and chat: the ChatGPT token, refreshed when
/// close to expiry (`getValidBearerToken`).
pub struct ChatGptCredentials(pub Arc<ChatGptAuth>);

#[async_trait]
impl OpenAiCredentials for ChatGptCredentials {
    async fn bearer(&self) -> anyhow::Result<String> {
        self.0.valid_bearer().await.ok_or_else(|| NotSignedIn.into())
    }
}

/// The Fish Audio key, read on every synthesis so a key saved in Settings applies at once.
pub fn fish_api_key_provider(secrets: Arc<dyn SecretStore>) -> ApiKeyProvider {
    Arc::new(move || {
        logged("reading the Fish Audio key", secrets.fish_api_key()).flatten()
    })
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
    use crate::auth::keys;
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
    async fn credentials_come_from_the_chatgpt_sign_in() {
        let (_dir, store) = store();
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
        let auth = Arc::new(ChatGptAuth::new(Arc::new(AppTokenStore::new(
            store,
            secrets.clone(),
        ))));
        let creds = ChatGptCredentials(auth);
        assert!(creds.bearer().await.is_err());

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
        assert_eq!(creds.bearer().await.unwrap(), "chatgpt-token");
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
