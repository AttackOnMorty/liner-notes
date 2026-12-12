//! Data shapes shared with the React UI. Field names serialize exactly like
//! `shared/types.ts`, so the UI keeps its existing TypeScript types.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StoryTier {
    A,
    B,
    C,
    D,
}

/// The language stories and chat answers are written in. Each has one voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StoryLanguage {
    #[serde(rename = "en")]
    En,
    #[serde(rename = "zh")]
    Zh,
}

impl StoryLanguage {
    pub fn voice(self) -> VoiceId {
        match self {
            StoryLanguage::En => VoiceId::FishAdrian,
            StoryLanguage::Zh => VoiceId::FishYuwei,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VoiceId {
    #[serde(rename = "fish_adrian")]
    FishAdrian,
    #[serde(rename = "fish_yuwei")]
    FishYuwei,
}

impl VoiceId {
    pub const ALL: [VoiceId; 2] = [VoiceId::FishAdrian, VoiceId::FishYuwei];

    pub fn as_str(self) -> &'static str {
        match self {
            VoiceId::FishAdrian => "fish_adrian",
            VoiceId::FishYuwei => "fish_yuwei",
        }
    }

    /// Fish Audio voice model used for synthesis (both are Fish Official voices).
    pub fn fish_reference_id(self) -> &'static str {
        match self {
            VoiceId::FishAdrian => "bf322df2096a46f18c579d0baa36f41d",
            VoiceId::FishYuwei => "ebfc2bf5a84747bab0bfcba1a6c63f79",
        }
    }

    /// The language this voice reads; a story is cached per voice, so per language.
    pub fn language(self) -> StoryLanguage {
        match self {
            VoiceId::FishAdrian => StoryLanguage::En,
            VoiceId::FishYuwei => StoryLanguage::Zh,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotifyTrack {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub album: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artwork_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spotify_url: Option<String>,
    pub duration_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_subtitle: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlayerState {
    Playing,
    Paused,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotifyState {
    pub running: bool,
    pub player_state: PlayerState,
    pub volume: f64,
    pub position_sec: f64,
    pub track: Option<SpotifyTrack>,
}

impl Default for SpotifyState {
    fn default() -> Self {
        Self {
            running: false,
            player_state: PlayerState::Stopped,
            volume: 0.0,
            position_sec: 0.0,
            track: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactCategory {
    StudioCraft,
    SampleArchaeology,
    SenseOfPlace,
    CreativeTension,
    PersonnelLineage,
    ListeningCue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedFact {
    pub claim: String,
    pub category: FactCategory,
    pub source_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceMode {
    LiveResearch,
    SeededVerified,
    MinimalId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BroadcastNote {
    pub id: String,
    pub track_key: String,
    pub track: SpotifyTrack,
    pub tier: StoryTier,
    pub hook_dimension: String,
    pub script: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_phrase: Option<String>,
    pub verified_facts: Vec<VerifiedFact>,
    pub voice_id: VoiceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_duration_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_palette: Option<[String; 3]>,
    pub created_at: String,
    pub source_mode: SourceMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSource {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub id: String,
    pub track_key: String,
    pub role: ChatRole,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<ChatSource>>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    /// Always `story_language.voice()`.
    pub voice_id: VoiceId,
    pub story_language: StoryLanguage,
    /// Read a story aloud on its own at the start of a song; off, stories only go on the card.
    pub auto_speak: bool,
    pub ducking_enabled: bool,
    pub ducking_ratio: f64,
    pub duck_down_ms: u64,
    pub duck_up_ms: u64,
    pub has_fish_api_key: bool,
    pub chat_gpt_signed_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_gpt_email: Option<String>,
    pub spotify_queue_connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spotify_client_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SentenceTiming {
    pub start_sec: f64,
    pub end_sec: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuckingPhase {
    Idle,
    DuckingDown,
    Speaking,
    Restoring,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuckingStatus {
    pub active: bool,
    pub phase: DuckingPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_volume: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ducked_volume: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaking_note_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaking_started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaking_duration_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sentence_timings: Option<Vec<SentenceTiming>>,
}

impl Default for DuckingStatus {
    fn default() -> Self {
        Self {
            active: false,
            phase: DuckingPhase::Idle,
            original_volume: None,
            ducked_volume: None,
            speaking_note_id: None,
            speaking_started_at_ms: None,
            speaking_duration_sec: None,
            sentence_timings: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TtsEngine {
    FishAudio,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsStatus {
    pub online: bool,
    pub engine: TtsEngine,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_latency_sec: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResearchPhase {
    Searching,
    Voicing,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchProgress {
    pub track_key: String,
    pub track: SpotifyTrack,
    pub phase: ResearchPhase,
    pub started_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpNextStatus {
    Queued,
    Preloading,
    Ready,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpNextItem {
    pub track: SpotifyTrack,
    pub status: UpNextStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadioSnapshot {
    pub spotify: SpotifyState,
    pub current_note: Option<BroadcastNote>,
    pub up_next: Option<UpNextItem>,
    pub chat_messages: Vec<ChatMessage>,
    pub ducking: DuckingStatus,
    pub tts: TtsStatus,
    pub settings: AppSettings,
    pub research_progress: Option<ResearchProgress>,
    pub last_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_with_the_ui_field_names() {
        let settings = AppSettings {
            voice_id: VoiceId::FishAdrian,
            story_language: StoryLanguage::En,
            auto_speak: true,
            ducking_enabled: true,
            ducking_ratio: 0.6,
            duck_down_ms: 600,
            duck_up_ms: 800,
            has_fish_api_key: true,
            chat_gpt_signed_in: true,
            chat_gpt_email: None,
            spotify_queue_connected: false,
            spotify_client_id: None,
        };
        let v = serde_json::to_value(&settings).unwrap();
        assert_eq!(v["voiceId"], "fish_adrian");
        assert_eq!(v["chatGptSignedIn"], true);
        assert!(v.get("chatGptEmail").is_none());

        let tts = TtsStatus { online: true, engine: TtsEngine::FishAudio, last_latency_sec: None };
        assert_eq!(serde_json::to_value(&tts).unwrap()["engine"], "fish-audio");
        assert_eq!(serde_json::to_value(SourceMode::LiveResearch).unwrap(), "live_research");
        assert_eq!(serde_json::to_value(DuckingPhase::DuckingDown).unwrap(), "ducking_down");
    }
}
