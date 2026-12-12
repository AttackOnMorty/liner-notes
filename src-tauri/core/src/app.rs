//! `AppCore`: everything the app runs, behind one method per UI command
//! (docs/ipc-contract.md). The Tauri crate forwards its commands here and the
//! snapshot stream to the `radio://snapshot` event; `open_external_url` and
//! `set_always_on_top` stay in the Tauri crate.
//!
//! Errors come back as the user-facing string the UI shows: either a fixed
//! command message (as the v19 HTTP routes sent) or `toUserFriendlyError` of
//! the failure (ERR-01).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::auth::{ChatGptAuth, SignInManager, SignInSession, SpotifyAuth};
use crate::chat::ChatService;
use crate::engine::{EngineDeps, EngineTiming, NotePreparer, RadioEngine, QUEUE_LOOKAHEAD};
use crate::errors::friendly_error;
use crate::glue::ChatGptCredentials;
use crate::llm::LlmClient;
use crate::player::{AudioOut, PlayerAccess, PlayerBridge};
use crate::queue::{QueueError, QueueSource};
use crate::secrets::SecretStore;
use crate::store::{SettingsPatch, Store};
use crate::tts::{estimate_duration_sec, synthesize_preview, Tts, VOICE_PREVIEW_NEEDS_KEY};
use crate::types::{
    AppSettings, BroadcastNote, ChatMessage, RadioSnapshot, SpotifyTrack, StoryLanguage,
};

/// The bundled demo story, relative to the resources folder.
pub const DEMO_NOTE_FILE: &str = "demo/demo-note.json";
pub const DEMO_AUDIO_FILE: &str = "demo/demo-note.mp3";
pub const DEMO_NOTE_FILE_ZH: &str = "demo/demo-note-zh.json";
pub const DEMO_AUDIO_FILE_ZH: &str = "demo/demo-note-zh.mp3";

pub const NO_NOTE_SELECTED: &str = "No broadcast note selected";
pub const NO_ACTIVE_NOTE: &str = "No active track note";
pub const QUESTION_REQUIRED: &str = "Question is required";
pub const SPOTIFY_NOT_CONNECTED: &str = "Connect Spotify in Settings to read the queue.";
pub const QUEUE_FORBIDDEN: &str =
    "Spotify didn’t let Liner Notes read your queue. This needs Spotify Premium.";
pub const QUEUE_FAILED: &str = "Couldn’t read your Spotify queue. Try again in a moment.";
pub const DEMO_MISSING: &str = "The demo story isn't included in this build.";

/// `{ durationSec }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackStarted {
    pub duration_sec: f64,
}

/// `{ authUrl }`: the Tauri layer opens it in the browser.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInStarted {
    pub auth_url: String,
}

/// `{ playing, upcoming }`: `playing` is false when Spotify has nothing playing, so the
/// queue can't be read yet.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueTest {
    pub playing: bool,
    pub upcoming: Vec<SpotifyTrack>,
}

/// Where [`AppCore::start`] keeps and finds things.
#[derive(Debug, Clone, Default)]
pub struct AppConfig {
    /// Defaults to `~/Library/Application Support/Liner Notes`.
    pub data_dir: Option<PathBuf>,
    /// Bundled resources (the demo story).
    pub resources_dir: Option<PathBuf>,
}

/// The pieces [`AppCore::from_parts`] wires together (fakes in tests).
pub struct AppParts {
    pub store: Arc<Store>,
    pub secrets: Arc<dyn SecretStore>,
    pub player: Arc<dyn PlayerBridge>,
    pub audio: Arc<dyn AudioOut>,
    pub tts: Arc<dyn Tts>,
    pub research: Arc<dyn NotePreparer>,
    pub llm: Arc<dyn LlmClient>,
    pub queue: Arc<dyn QueueSource>,
    pub chatgpt: Arc<ChatGptAuth>,
    pub spotify: Arc<SpotifyAuth>,
    /// The OAuth loopback port: [`crate::auth::LOOPBACK_PORT`] in the app, 0 in tests.
    pub sign_in_port: u16,
    pub resources_dir: Option<PathBuf>,
    pub timing: EngineTiming,
}

pub struct AppCore {
    store: Arc<Store>,
    secrets: Arc<dyn SecretStore>,
    engine: Arc<RadioEngine>,
    chat: ChatService,
    sign_in: SignInManager,
    chatgpt: Arc<ChatGptAuth>,
    spotify: Arc<SpotifyAuth>,
    tts: Arc<dyn Tts>,
    audio: Arc<dyn AudioOut>,
    queue: Arc<dyn QueueSource>,
    player: Arc<dyn PlayerBridge>,
    resources_dir: Option<PathBuf>,
    /// The voice preview or demo clip playing, so a new one (or shutdown) stops it.
    unducked_clip: Mutex<Option<CancellationToken>>,
}

fn friendly(err: anyhow::Error) -> String {
    eprintln!("[liner-notes] command failed: {err:#}");
    friendly_error(&err)
}

impl AppCore {
    /// The real app: the data folder, the Keychain, Spotify through Apple Events,
    /// rodio, and the OpenAI, Fish and Spotify HTTP clients; then starts polling
    /// Spotify and the queue.
    #[cfg(target_os = "macos")]
    pub async fn start(config: AppConfig) -> anyhow::Result<Arc<AppCore>> {
        use crate::glue::{fish_api_key_provider, AppTokenStore};
        use crate::llm::OpenAiClient;
        use crate::player::{RodioAudioOut, SpotifyMacPlayer};
        use crate::queue::SpotifyQueue;
        use crate::research::ResearchPipeline;
        use crate::secrets::KeychainSecretStore;
        use crate::tts::FishTts;

        let data_dir = match config.data_dir {
            Some(dir) => dir,
            None => crate::store::default_data_dir()
                .ok_or_else(|| anyhow::anyhow!("HOME is not set"))?,
        };
        let store = Arc::new(Store::open(&data_dir)?);
        store.set_default_story_language(system_story_language())?;
        let secrets: Arc<dyn SecretStore> = Arc::new(KeychainSecretStore::new());

        let tokens = Arc::new(AppTokenStore::new(store.clone(), secrets.clone()));
        let chatgpt = Arc::new(ChatGptAuth::new(tokens.clone()));
        let spotify = Arc::new(SpotifyAuth::new(tokens));
        let llm: Arc<dyn LlmClient> = Arc::new(OpenAiClient::new());
        let research = Arc::new(ResearchPipeline::new(
            store.clone(),
            Arc::new(ChatGptCredentials(chatgpt.clone())),
            llm.clone(),
        ));
        let tts = Arc::new(FishTts::new(
            store.audio_dir(),
            fish_api_key_provider(secrets.clone()),
        )?);
        let core = AppCore::from_parts(AppParts {
            store,
            secrets,
            player: Arc::new(SpotifyMacPlayer::new()?),
            audio: Arc::new(RodioAudioOut),
            tts,
            research,
            llm,
            queue: Arc::new(SpotifyQueue::new(spotify.clone())),
            chatgpt,
            spotify,
            sign_in_port: crate::auth::LOOPBACK_PORT,
            resources_dir: config.resources_dir,
            timing: EngineTiming::default(),
        })?;
        core.engine.start();
        Ok(core)
    }

    /// Wires `parts` together without starting the poll loops (tests drive them;
    /// [`AppCore::start_polling`] starts them).
    pub fn from_parts(parts: AppParts) -> anyhow::Result<Arc<AppCore>> {
        let engine = RadioEngine::new(EngineDeps {
            store: parts.store.clone(),
            secrets: parts.secrets.clone(),
            player: parts.player.clone(),
            audio: parts.audio.clone(),
            queue: parts.queue.clone(),
            research: parts.research,
            tts: parts.tts.clone(),
            timing: parts.timing,
        })?;
        let chat = ChatService::new(
            parts.store.clone(),
            Arc::new(ChatGptCredentials(parts.chatgpt.clone())),
            parts.llm,
        );
        let sign_in = SignInManager::new(parts.chatgpt.clone(), parts.spotify.clone())
            .with_port(parts.sign_in_port);
        Ok(Arc::new(AppCore {
            store: parts.store,
            secrets: parts.secrets,
            engine,
            chat,
            sign_in,
            chatgpt: parts.chatgpt,
            spotify: parts.spotify,
            tts: parts.tts,
            audio: parts.audio,
            queue: parts.queue,
            player: parts.player,
            resources_dir: parts.resources_dir,
            unducked_clip: Mutex::new(None),
        }))
    }

    /// The UI is ready for macOS to ask about controlling Spotify: when the
    /// onboarding closes, or at launch once set up.
    pub fn allow_spotify_prompt(&self) {
        self.player.allow_permission_prompt();
    }

    /// Onboarding: whether Liner Notes may control Spotify. With `ask`, macOS asks
    /// the user (once) and this waits for the answer.
    pub async fn spotify_access(&self, ask: bool) -> PlayerAccess {
        self.player.access(ask).await
    }

    pub fn start_polling(&self) {
        self.engine.start();
    }

    pub fn engine(&self) -> &Arc<RadioEngine> {
        &self.engine
    }

    /// Every snapshot change, for the `radio://snapshot` event (current value first).
    pub fn subscribe_snapshots(&self) -> watch::Receiver<RadioSnapshot> {
        self.engine.subscribe()
    }

    /// Quit: stops sign-in, gives the volume back if ducked (DUCK-20), stops the
    /// voice and any preview, and stops polling.
    pub async fn shutdown(&self) {
        self.sign_in.cancel().await;
        self.stop_unducked_clip();
        self.engine.stop_broadcast().await;
        self.engine.stop();
    }

    fn settings(&self) -> Result<AppSettings, String> {
        self.store.get_settings(&*self.secrets).map_err(friendly)
    }

    // ---- commands (docs/ipc-contract.md) ---------------------------------

    pub async fn get_snapshot(&self) -> Result<RadioSnapshot, String> {
        self.engine.snapshot().map_err(friendly)
    }

    pub async fn update_settings(&self, patch: SettingsPatch) -> Result<AppSettings, String> {
        let before = self.store.get_settings(&*self.secrets).map_err(friendly)?.story_language;
        let updated = self
            .store
            .update_settings(&patch, &*self.secrets)
            .map_err(friendly)?;
        if updated.story_language != before {
            // The old-language story stops; the card switches without speaking.
            self.engine.stop_broadcast().await;
            self.engine.on_language_changed().map_err(friendly)?;
        } else {
            self.engine.emit();
            if patch.ducking_enabled.is_some() || patch.ducking_ratio.is_some() {
                self.engine.apply_ducking_settings().await;
            }
        }
        Ok(updated)
    }

    /// Hear: with an id it first selects that story (which cancels pending live
    /// work, open question 6); playback starts in the background.
    pub async fn play_note(&self, id: Option<String>) -> Result<(), String> {
        let target = match id {
            Some(id) => self.engine.select_note_by_id(&id).map_err(friendly)?,
            None => self.engine.current_note(),
        };
        let target = target.ok_or_else(|| NO_NOTE_SELECTED.to_string())?;
        tokio::spawn(self.engine.clone().play_note_over_mac(target, None));
        Ok(())
    }

    /// Stop: the story voice, and any preview, test line or demo clip.
    pub async fn stop_listening(&self) -> Result<(), String> {
        self.stop_unducked_clip();
        self.engine.stop_broadcast().await;
        Ok(())
    }

    pub async fn refresh_current_track(&self) -> Result<(), String> {
        self.engine.refresh_current_track().await.map_err(friendly)?;
        Ok(())
    }

    pub async fn ask_dj(&self, question: String) -> Result<ChatMessage, String> {
        let current = self
            .engine
            .current_note()
            .ok_or_else(|| NO_ACTIVE_NOTE.to_string())?;
        if question.trim().is_empty() {
            return Err(QUESTION_REQUIRED.to_string());
        }
        let reply = self
            .chat
            .ask_about_track(&current, &question)
            .await
            .map_err(friendly)?;
        self.engine.emit();
        Ok(reply)
    }

    pub async fn start_chatgpt_sign_in(&self) -> Result<SignInStarted, String> {
        let session = self
            .sign_in
            .start_chatgpt()
            .await
            .map_err(|e| friendly(e.into()))?;
        Ok(self.follow_sign_in(session))
    }

    pub async fn sign_out_chatgpt(&self) -> Result<(), String> {
        self.chatgpt.sign_out();
        self.engine.emit();
        Ok(())
    }

    pub async fn start_spotify_sign_in(&self, client_id: String) -> Result<SignInStarted, String> {
        let session = self
            .sign_in
            .start_spotify(&client_id)
            .await
            .map_err(|e| match e {
                crate::auth::AuthError::MissingClientId => e.to_string(),
                other => friendly(other.into()),
            })?;
        Ok(self.follow_sign_in(session))
    }

    pub async fn disconnect_spotify(&self) -> Result<(), String> {
        self.spotify.disconnect();
        self.engine.on_spotify_disconnected();
        Ok(())
    }

    /// Onboarding: speak the test line with the saved Fish key, without ducking;
    /// resolves once it plays.
    pub async fn test_fish_voice(&self) -> Result<PlaybackStarted, String> {
        let settings = self.settings()?;
        let synth = synthesize_preview(&*self.tts, settings.voice_id)
            .await
            .map_err(|e| friendly(e.into()))?
            .ok_or_else(|| VOICE_PREVIEW_NEEDS_KEY.to_string())?;
        self.play_unducked(&synth.mp3_path);
        Ok(PlaybackStarted {
            duration_sec: synth.duration_sec,
        })
    }

    /// Onboarding: read the queue once with the connected Spotify account.
    pub async fn test_spotify_queue(&self) -> Result<QueueTest, String> {
        if !self.settings()?.spotify_queue_connected {
            return Err(SPOTIFY_NOT_CONNECTED.to_string());
        }
        match self.queue.fetch_upcoming(QUEUE_LOOKAHEAD).await {
            Ok(upcoming) => Ok(QueueTest {
                playing: true,
                upcoming,
            }),
            Err(QueueError::NothingPlaying) => Ok(QueueTest {
                playing: false,
                upcoming: Vec::new(),
            }),
            Err(QueueError::Forbidden) => Err(QUEUE_FORBIDDEN.to_string()),
            Err(QueueError::Failed) => Err(QUEUE_FAILED.to_string()),
        }
    }

    /// Onboarding: the bundled demo story card, in the story language.
    pub async fn get_demo_note(&self) -> Result<BroadcastNote, String> {
        let path = self.demo_file(self.demo_files()?.0)?;
        let raw = std::fs::read(&path).map_err(|_| DEMO_MISSING.to_string())?;
        serde_json::from_slice(&raw).map_err(|_| DEMO_MISSING.to_string())
    }

    /// Onboarding: plays the bundled demo story (no accounts needed, no ducking).
    pub async fn play_demo(&self) -> Result<PlaybackStarted, String> {
        let audio = self.demo_file(self.demo_files()?.1)?;
        let size = std::fs::metadata(&audio)
            .ok()
            .filter(|m| m.is_file() && m.len() > 0)
            .ok_or_else(|| DEMO_MISSING.to_string())?
            .len();
        let duration_sec = self
            .get_demo_note()
            .await
            .ok()
            .and_then(|n| n.audio_duration_sec)
            .unwrap_or_else(|| estimate_duration_sec(size));
        self.play_unducked(&audio);
        Ok(PlaybackStarted { duration_sec })
    }

    // ---- helpers ---------------------------------------------------------

    /// The demo story and its audio for the story language.
    fn demo_files(&self) -> Result<(&'static str, &'static str), String> {
        Ok(match self.settings()?.story_language {
            StoryLanguage::En => (DEMO_NOTE_FILE, DEMO_AUDIO_FILE),
            StoryLanguage::Zh => (DEMO_NOTE_FILE_ZH, DEMO_AUDIO_FILE_ZH),
        })
    }

    fn demo_file(&self, relative: &str) -> Result<PathBuf, String> {
        let path = self
            .resources_dir
            .as_ref()
            .map(|dir| dir.join(relative))
            .ok_or_else(|| DEMO_MISSING.to_string())?;
        if path.is_file() {
            Ok(path)
        } else {
            Err(DEMO_MISSING.to_string())
        }
    }

    fn stop_unducked_clip(&self) {
        if let Some(stop) = self.unducked_clip.lock().unwrap().take() {
            stop.cancel();
        }
    }

    /// Plays a clip outside the broadcaster: the music is not ducked and the
    /// ducking status does not change. A newer clip replaces it.
    fn play_unducked(&self, path: &Path) {
        let handle = self.audio.play(path);
        let previous = self
            .unducked_clip
            .lock()
            .unwrap()
            .replace(handle.stop_token());
        if let Some(previous) = previous {
            previous.cancel();
        }
        tokio::spawn(async move {
            if let Err(err) = handle.finished().await {
                eprintln!("[liner-notes] clip playback failed: {err:#}");
            }
        });
    }

    /// Waits for the browser to come back; a completed sign-in refreshes what
    /// depends on it (TRK-27), like the v19 callback routes.
    fn follow_sign_in(&self, session: SignInSession) -> SignInStarted {
        let auth_url = session.auth_url.clone();
        let engine = self.engine.clone();
        tokio::spawn(async move {
            match session.finished().await {
                Ok(_) => {
                    if let Err(err) = engine.on_auth_updated() {
                        eprintln!("[liner-notes] after sign-in: {err:#}");
                    }
                }
                Err(err) => eprintln!("[liner-notes] sign-in ended: {err}"),
            }
        });
        SignInStarted { auth_url }
    }
}

#[cfg(test)]
mod tests;

/// Chinese when the first of the Mac's preferred languages is Chinese, else English.
fn system_story_language() -> StoryLanguage {
    std::process::Command::new("defaults")
        .args(["read", "-g", "AppleLanguages"])
        .output()
        .ok()
        .map(|out| story_language_for(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or(StoryLanguage::En)
}

/// Reads `defaults read -g AppleLanguages` output, e.g. `("zh-Hans-CN", "en-AU")`.
fn story_language_for(apple_languages: &str) -> StoryLanguage {
    let first = apple_languages
        .split(|c: char| c == '"' || c == ',' || c == '(' || c.is_whitespace())
        .find(|s| !s.is_empty());
    match first {
        Some(tag) if tag.starts_with("zh") => StoryLanguage::Zh,
        _ => StoryLanguage::En,
    }
}
