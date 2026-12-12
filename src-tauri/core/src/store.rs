//! Local persistence: settings, stories (broadcasts), fact sheets and chat, in
//! `<data dir>/liner-notes.sqlite`. Port of server/db.ts. Tokens and API keys are
//! not stored here; they live in a [`SecretStore`] (the Keychain).

use crate::secrets::{OAuthProvider, SecretStore};
use crate::types::{
    AppSettings, BroadcastNote, ChatMessage, ChatSource, SpotifyTrack, StoryLanguage,
    VerifiedFact, VoiceId,
};
use anyhow::{Context, Result};
use rusqlite::types::Type;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

pub const DB_FILE_NAME: &str = "liner-notes.sqlite";

/// Settings keys.
pub const APP_SETTINGS_KEY: &str = "app_settings";
pub const SPOTIFY_CLIENT_ID_KEY: &str = "spotify_client_id";
pub const CHATGPT_DYNAMIC_CLIENT_ID_KEY: &str = "chatgpt_dynamic_client_id";

/// Limits the engine uses (db.ts defaults).
pub const CHAT_HISTORY_LIMIT: usize = 30;

/// Accepted ranges. db.ts stored any number; these bounds are the Settings slider
/// range for the music level while speaking and Fish Audio's prosody speed range.
pub const DUCKING_RATIO_RANGE: (f64, f64) = (0.2, 1.0);

const DEFAULT_STORY_LANGUAGE: StoryLanguage = StoryLanguage::En;
const DEFAULT_DUCKING_ENABLED: bool = true;
const DEFAULT_AUTO_SPEAK: bool = true;
const DEFAULT_DUCKING_RATIO: f64 = 0.65;
const DEFAULT_DUCK_DOWN_MS: u64 = 600;
const DEFAULT_DUCK_UP_MS: u64 = 800;

const SCHEMA: &str = "
  CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
  );

  CREATE TABLE IF NOT EXISTS fact_sheets (
    track_key TEXT PRIMARY KEY,
    artist TEXT NOT NULL,
    title TEXT NOT NULL,
    album TEXT NOT NULL,
    facts_json TEXT NOT NULL,
    summary_context TEXT,
    updated_at TEXT NOT NULL
  );

  CREATE TABLE IF NOT EXISTS broadcasts (
    id TEXT PRIMARY KEY,
    track_key TEXT NOT NULL,
    track_json TEXT NOT NULL,
    tier TEXT NOT NULL,
    hook_dimension TEXT NOT NULL,
    script TEXT NOT NULL,
    highlight_phrase TEXT,
    facts_json TEXT NOT NULL,
    voice_id TEXT NOT NULL,
    audio_url TEXT,
    audio_duration_sec REAL,
    accent_palette_json TEXT,
    source_mode TEXT NOT NULL,
    created_at TEXT NOT NULL
  );

  CREATE INDEX IF NOT EXISTS idx_broadcasts_track_key ON broadcasts(track_key);
  CREATE INDEX IF NOT EXISTS idx_broadcasts_created_at ON broadcasts(created_at DESC);
  CREATE INDEX IF NOT EXISTS idx_broadcasts_track_created ON broadcasts(track_key, created_at DESC);

  CREATE TABLE IF NOT EXISTS chat_messages (
    id TEXT PRIMARY KEY,
    track_key TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    sources_json TEXT,
    created_at TEXT NOT NULL
  );

  CREATE INDEX IF NOT EXISTS idx_chat_track_key ON chat_messages(track_key, created_at ASC);
";

const BROADCAST_COLUMNS: &str =
    "id, track_key, track_json, tier, hook_dimension, script, \
     highlight_phrase, facts_json, voice_id, audio_url, audio_duration_sec, \
     accent_palette_json, source_mode, created_at";

/// The research cache for one track (port of `FactSheetRecord` in db.ts).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FactSheetRecord {
    pub track_key: String,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub facts: Vec<VerifiedFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_context: Option<String>,
    pub updated_at: String,
}

/// Body of the settings update (the old `PATCH /api/settings`). Absent fields keep
/// their value. For the nullable fields, `null` (or a blank string) clears them.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    pub story_language: Option<StoryLanguage>,
    pub auto_speak: Option<bool>,
    pub ducking_enabled: Option<bool>,
    pub ducking_ratio: Option<f64>,
    pub duck_down_ms: Option<u64>,
    pub duck_up_ms: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub spotify_client_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub fish_api_key: Option<Option<String>>,
}

/// Distinguishes a field set to `null` (`Some(None)`) from an absent one (`None`).
fn present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// `~/Library/Application Support/Liner Notes`.
pub fn default_data_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support/Liner Notes"))
}

/// SQLite store, safe to share across threads (`Arc<Store>`). Queries are local
/// and fast, so methods are synchronous.
pub struct Store {
    conn: Mutex<Connection>,
    data_dir: PathBuf,
}

impl Store {
    /// Creates `data_dir` (0700) and opens `<data_dir>/liner-notes.sqlite` (0600).
    pub fn open(data_dir: &Path) -> Result<Store> {
        create_private_dir(data_dir)?;
        let db_path = data_dir.join(DB_FILE_NAME);
        // Create the file with 0600 before SQLite touches it; the -wal and -shm
        // files SQLite creates copy the main file's mode.
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&db_path)
            .with_context(|| format!("creating {}", db_path.display()))?;
        fs::set_permissions(&db_path, fs::Permissions::from_mode(0o600))?;

        let conn = Connection::open(&db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -8000;",
        )?;
        conn.execute_batch(SCHEMA)?;
        Ok(Store {
            conn: Mutex::new(conn),
            data_dir: data_dir.to_path_buf(),
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn audio_dir(&self) -> PathBuf {
        self.data_dir.join("audio")
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---- settings ----

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT value FROM settings WHERE key = ?", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn()
            .execute("DELETE FROM settings WHERE key = ?", [key])?;
        Ok(())
    }

    /// The ChatGPT client id issued by dynamic client registration. A public
    /// OAuth identifier, not a secret, so it stays in settings.
    pub fn chatgpt_dynamic_client_id(&self) -> Result<Option<String>> {
        Ok(self
            .get_setting(CHATGPT_DYNAMIC_CLIENT_ID_KEY)?
            .filter(|v| !v.is_empty()))
    }

    pub fn set_chatgpt_dynamic_client_id(&self, client_id: &str) -> Result<()> {
        self.set_setting(CHATGPT_DYNAMIC_CLIENT_ID_KEY, client_id)
    }

    /// Stored preferences merged with defaults, plus sign-in state read from `secrets`.
    pub fn get_settings(&self, secrets: &dyn SecretStore) -> Result<AppSettings> {
        let parsed = self
            .get_setting(APP_SETTINGS_KEY)?
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();

        // A stored language that no longer exists falls back to the default.
        let story_language = parsed
            .get("storyLanguage")
            .and_then(|v| serde_json::from_value::<StoryLanguage>(v.clone()).ok())
            .unwrap_or(DEFAULT_STORY_LANGUAGE);
        let ms = |key: &str, default: u64| {
            parsed
                .get(key)
                .and_then(|v| v.as_f64())
                .map(clamp_ms)
                .unwrap_or(default)
        };

        let chatgpt = secrets.oauth_token(OAuthProvider::Chatgpt)?;
        let spotify = secrets.oauth_token(OAuthProvider::Spotify)?;
        let spotify_client_id = match spotify
            .as_ref()
            .and_then(|t| t.client_id.clone())
            .filter(|c| !c.is_empty())
        {
            Some(id) => Some(id),
            None => self
                .get_setting(SPOTIFY_CLIENT_ID_KEY)?
                .filter(|c| !c.is_empty()),
        };

        Ok(AppSettings {
            voice_id: story_language.voice(),
            story_language,
            auto_speak: parsed
                .get("autoSpeak")
                .and_then(|v| v.as_bool())
                .unwrap_or(DEFAULT_AUTO_SPEAK),
            ducking_enabled: parsed
                .get("duckingEnabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(DEFAULT_DUCKING_ENABLED),
            ducking_ratio: clamp_ducking_ratio(
                parsed
                    .get("duckingRatio")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(DEFAULT_DUCKING_RATIO),
            ),
            duck_down_ms: ms("duckDownMs", DEFAULT_DUCK_DOWN_MS),
            duck_up_ms: ms("duckUpMs", DEFAULT_DUCK_UP_MS),
            has_fish_api_key: secrets.fish_api_key()?.is_some(),
            chat_gpt_signed_in: chatgpt.is_some(),
            chat_gpt_email: chatgpt.and_then(|t| t.email),
            spotify_queue_connected: spotify.is_some(),
            spotify_client_id,
        })
    }

    /// Applies `patch` (the Fish key goes to `secrets`, the Spotify client id and the
    /// preferences to settings) and returns the resulting settings.
    pub fn update_settings(
        &self,
        patch: &SettingsPatch,
        secrets: &dyn SecretStore,
    ) -> Result<AppSettings> {
        if let Some(key) = &patch.fish_api_key {
            secrets.set_fish_api_key(key.as_deref())?;
        }
        let current = self.get_settings(secrets)?;
        if let Some(client_id) = &patch.spotify_client_id {
            match client_id
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
            {
                Some(id) => self.set_setting(SPOTIFY_CLIENT_ID_KEY, id)?,
                None => self.delete_setting(SPOTIFY_CLIENT_ID_KEY)?,
            }
        }
        let persistable = serde_json::json!({
            "storyLanguage": patch.story_language.unwrap_or(current.story_language),
            "autoSpeak": patch.auto_speak.unwrap_or(current.auto_speak),
            "duckingEnabled": patch.ducking_enabled.unwrap_or(current.ducking_enabled),
            "duckingRatio": clamp_ducking_ratio(patch.ducking_ratio.unwrap_or(current.ducking_ratio)),
            "duckDownMs": patch.duck_down_ms.unwrap_or(current.duck_down_ms),
            "duckUpMs": patch.duck_up_ms.unwrap_or(current.duck_up_ms),
        });
        self.set_setting(APP_SETTINGS_KEY, &persistable.to_string())?;
        self.get_settings(secrets)
    }

    // ---- fact sheets ----

    pub fn get_fact_sheet(&self, track_key: &str) -> Result<Option<FactSheetRecord>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT track_key, artist, title, album, facts_json, summary_context, updated_at
                 FROM fact_sheets WHERE track_key = ?",
                [track_key],
                |r| {
                    Ok(FactSheetRecord {
                        track_key: r.get(0)?,
                        artist: r.get(1)?,
                        title: r.get(2)?,
                        album: r.get(3)?,
                        facts: parse_json_or(r.get::<_, Option<String>>(4)?, Vec::new()),
                        summary_context: non_empty(r.get(5)?),
                        updated_at: r.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    /// Upsert. On conflict only the facts, summary and timestamp change (as db.ts).
    pub fn save_fact_sheet(&self, record: &FactSheetRecord) -> Result<()> {
        self.conn().execute(
            "INSERT INTO fact_sheets (track_key, artist, title, album, facts_json, summary_context, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(track_key) DO UPDATE SET
               facts_json = excluded.facts_json,
               summary_context = excluded.summary_context,
               updated_at = excluded.updated_at",
            params![
                record.track_key,
                record.artist,
                record.title,
                record.album,
                serde_json::to_string(&record.facts)?,
                record.summary_context,
                record.updated_at,
            ],
        )?;
        Ok(())
    }

    // ---- broadcasts ----

    /// Upsert by id. On conflict only voice, audio and script change (as db.ts).
    pub fn save_broadcast(&self, note: &BroadcastNote) -> Result<()> {
        self.conn().execute(
            &format!(
                "INSERT INTO broadcasts ({BROADCAST_COLUMNS})
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(id) DO UPDATE SET
                   voice_id = excluded.voice_id,
                   audio_url = excluded.audio_url,
                   audio_duration_sec = excluded.audio_duration_sec,
                   script = excluded.script"
            ),
            params![
                note.id,
                note.track_key,
                serde_json::to_string(&note.track)?,
                enum_str(&note.tier)?,
                note.hook_dimension,
                note.script,
                note.highlight_phrase,
                serde_json::to_string(&note.verified_facts)?,
                note.voice_id.as_str(),
                note.audio_url,
                note.audio_duration_sec,
                note.accent_palette
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?,
                enum_str(&note.source_mode)?,
                note.created_at,
            ],
        )?;
        Ok(())
    }

    /// The newest story for this song in this voice, so in its language.
    pub fn get_latest_broadcast_for_track(
        &self,
        track_key: &str,
        voice: VoiceId,
    ) -> Result<Option<BroadcastNote>> {
        self.query_broadcast(
            &format!("SELECT {BROADCAST_COLUMNS} FROM broadcasts WHERE track_key = ? AND voice_id = ? ORDER BY created_at DESC LIMIT 1"),
            [track_key, voice.as_str()],
        )
    }

    /// Writes the story language once, on first launch, if none is saved yet.
    pub fn set_default_story_language(&self, language: StoryLanguage) -> Result<()> {
        let raw = self.get_setting(APP_SETTINGS_KEY)?;
        let mut parsed: serde_json::Map<String, serde_json::Value> = raw
            .as_deref()
            .and_then(|r| serde_json::from_str(r).ok())
            .unwrap_or_default();
        if parsed.contains_key("storyLanguage") {
            return Ok(());
        }
        parsed.insert("storyLanguage".into(), serde_json::to_value(language)?);
        self.set_setting(APP_SETTINGS_KEY, &serde_json::Value::Object(parsed).to_string())
    }

    pub fn get_latest_broadcast(&self) -> Result<Option<BroadcastNote>> {
        self.query_broadcast(
            &format!("SELECT {BROADCAST_COLUMNS} FROM broadcasts ORDER BY created_at DESC LIMIT 1"),
            [],
        )
    }

    pub fn get_broadcast_by_id(&self, id: &str) -> Result<Option<BroadcastNote>> {
        self.query_broadcast(
            &format!("SELECT {BROADCAST_COLUMNS} FROM broadcasts WHERE id = ?"),
            [id],
        )
    }

    fn query_broadcast<P: rusqlite::Params>(
        &self,
        sql: &str,
        params: P,
    ) -> Result<Option<BroadcastNote>> {
        Ok(self
            .conn()
            .query_row(sql, params, row_to_broadcast)
            .optional()?)
    }

    // ---- chat ----

    pub fn add_chat_message(&self, msg: &ChatMessage) -> Result<()> {
        self.conn().execute(
            "INSERT INTO chat_messages (id, track_key, role, content, sources_json, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![
                msg.id,
                msg.track_key,
                enum_str(&msg.role)?,
                msg.content,
                msg.sources
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?,
                msg.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_chat_message(&self, id: &str) -> Result<()> {
        self.conn()
            .execute("DELETE FROM chat_messages WHERE id = ?", [id])?;
        Ok(())
    }

    /// The latest `limit` messages for a track, oldest first.
    pub fn get_chat_messages(&self, track_key: &str, limit: usize) -> Result<Vec<ChatMessage>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT id, track_key, role, content, sources_json, created_at FROM chat_messages
             WHERE track_key = ? ORDER BY created_at DESC, rowid DESC LIMIT ?",
        )?;
        let rows = stmt.query_map(params![track_key, limit as i64], |r| {
            Ok(ChatMessage {
                id: r.get(0)?,
                track_key: r.get(1)?,
                role: enum_col(r, 2)?,
                content: r.get(3)?,
                sources: non_empty(r.get(4)?)
                    .and_then(|raw| serde_json::from_str::<Vec<ChatSource>>(&raw).ok()),
                created_at: r.get(5)?,
            })
        })?;
        let mut messages = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        messages.reverse();
        Ok(messages)
    }
}

fn clamp_ducking_ratio(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(DUCKING_RATIO_RANGE.0, DUCKING_RATIO_RANGE.1)
    } else {
        DEFAULT_DUCKING_RATIO
    }
}

fn clamp_ms(v: f64) -> u64 {
    if v.is_finite() && v > 0.0 {
        v.round() as u64
    } else {
        0
    }
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.is_empty())
}

fn parse_json_or<T: DeserializeOwned>(raw: Option<String>, fallback: T) -> T {
    raw.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(fallback)
}

/// A serde unit-variant enum as its string form ("A", "live_research", "user").
fn enum_str<T: Serialize>(v: &T) -> Result<String> {
    match serde_json::to_value(v)? {
        serde_json::Value::String(s) => Ok(s),
        other => anyhow::bail!("expected a string enum, got {other}"),
    }
}

fn enum_col<T: DeserializeOwned>(row: &Row, idx: usize) -> rusqlite::Result<T> {
    let s: String = row.get(idx)?;
    serde_json::from_value(serde_json::Value::String(s))
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, Box::new(e)))
}

fn row_to_broadcast(r: &Row) -> rusqlite::Result<BroadcastNote> {
    let track_key: String = r.get(1)?;
    let track = parse_json_or(
        r.get::<_, Option<String>>(2)?,
        SpotifyTrack {
            id: track_key.clone(),
            name: "Unknown track".into(),
            artist: "Unknown artist".into(),
            album: String::new(),
            artwork_url: None,
            spotify_url: None,
            duration_sec: 0.0,
            year: None,
            native_subtitle: None,
        },
    );
    Ok(BroadcastNote {
        id: r.get(0)?,
        track_key,
        track,
        tier: enum_col(r, 3)?,
        hook_dimension: r.get(4)?,
        script: r.get(5)?,
        highlight_phrase: non_empty(r.get(6)?),
        verified_facts: parse_json_or(r.get::<_, Option<String>>(7)?, Vec::new()),
        voice_id: enum_col(r, 8)?,
        audio_url: non_empty(r.get(9)?),
        audio_duration_sec: r.get::<_, Option<f64>>(10)?.filter(|d| *d != 0.0),
        accent_palette: r
            .get::<_, Option<String>>(11)?
            .and_then(|raw| serde_json::from_str(&raw).ok()),
        source_mode: enum_col(r, 12)?,
        created_at: r.get(13)?,
    })
}

fn create_private_dir(dir: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::make_track_key;
    use crate::secrets::{MemorySecretStore, OAuthTokenRecord};
    use crate::types::{ChatRole, Confidence, FactCategory, SourceMode, StoryTier};

    fn open_temp() -> (tempfile::TempDir, Store, MemorySecretStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).unwrap();
        (dir, store, MemorySecretStore::new())
    }

    fn fact(claim: &str) -> VerifiedFact {
        VerifiedFact {
            claim: claim.into(),
            category: FactCategory::StudioCraft,
            source_label: "Wikipedia".into(),
            source_url: Some("https://en.wikipedia.org/wiki/Untrue".into()),
            confidence: Confidence::High,
        }
    }

    fn note(id: &str, artist: &str, title: &str, created_at: &str) -> BroadcastNote {
        BroadcastNote {
            id: id.into(),
            track_key: make_track_key(artist, title),
            track: SpotifyTrack {
                id: format!("t-{id}"),
                name: title.into(),
                artist: artist.into(),
                album: "Untrue".into(),
                artwork_url: None,
                spotify_url: None,
                duration_sec: 238.0,
                year: Some(2007),
                native_subtitle: None,
            },
            tier: StoryTier::C,
            hook_dimension: "minimal_id".into(),
            script: format!("{title} by {artist}."),
            highlight_phrase: None,
            verified_facts: vec![],
            voice_id: VoiceId::FishAdrian,
            audio_url: None,
            audio_duration_sec: None,
            accent_palette: Some(["#111111".into(), "#222222".into(), "#333333".into()]),
            created_at: created_at.into(),
            source_mode: SourceMode::LiveResearch,
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn store_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Store>();
    }

    // Port of "persists settings, default voice, and OAuth tokens".
    #[test]
    fn store_persists_settings_default_voice_and_tokens() {
        let (_dir, db, secrets) = open_temp();

        let initial = db.get_settings(&secrets).unwrap();
        assert_eq!(initial.voice_id, VoiceId::FishAdrian);
        assert_eq!(initial.ducking_ratio, 0.65);
        assert!(initial.ducking_enabled);
        assert_eq!((initial.duck_down_ms, initial.duck_up_ms), (600, 800));
        assert!(!initial.chat_gpt_signed_in);

        let patch: SettingsPatch = serde_json::from_value(serde_json::json!({
            "voiceId": "fish_adrian",
            "duckingRatio": 1.0,
            "spotifyClientId": "test-spotify-client-id",
        }))
        .unwrap();
        let updated = db.update_settings(&patch, &secrets).unwrap();
        assert_eq!(updated.voice_id, VoiceId::FishAdrian);
        assert_eq!(updated.ducking_ratio, 1.0);
        assert_eq!(
            updated.spotify_client_id.as_deref(),
            Some("test-spotify-client-id")
        );

        // A voice that no longer exists (e.g. a removed Kokoro voice) falls back to
        // the default voice.
        let mut stored: serde_json::Value =
            serde_json::from_str(&db.get_setting(APP_SETTINGS_KEY).unwrap().unwrap()).unwrap();
        stored["voiceId"] = "af_nicole".into();
        db.set_setting(APP_SETTINGS_KEY, &stored.to_string())
            .unwrap();
        assert_eq!(
            db.get_settings(&secrets).unwrap().voice_id,
            VoiceId::FishAdrian
        );

        assert!(!db.get_settings(&secrets).unwrap().has_fish_api_key);
        let set_fish = |v: serde_json::Value| {
            let patch: SettingsPatch =
                serde_json::from_value(serde_json::json!({ "fishApiKey": v })).unwrap();
            db.update_settings(&patch, &secrets).unwrap()
        };
        assert!(set_fish("fish-test-key".into()).has_fish_api_key);
        assert!(!set_fish(serde_json::Value::Null).has_fish_api_key);

        secrets
            .save_oauth_token(&OAuthTokenRecord {
                provider: OAuthProvider::Chatgpt,
                access_token: "test-access-token".into(),
                refresh_token: Some("test-refresh-token".into()),
                expires_at: None,
                client_id: None,
                email: Some("listener@example.com".into()),
                raw_json: None,
                updated_at: "2026-12-07T01:00:00.000Z".into(),
            })
            .unwrap();
        let after_auth = db.get_settings(&secrets).unwrap();
        assert!(after_auth.chat_gpt_signed_in);
        assert_eq!(
            after_auth.chat_gpt_email.as_deref(),
            Some("listener@example.com")
        );
        assert!(!after_auth.spotify_queue_connected);

        // A Spotify token's client id wins over the stored setting.
        secrets
            .save_oauth_token(&OAuthTokenRecord {
                provider: OAuthProvider::Spotify,
                access_token: "spotify-access".into(),
                refresh_token: None,
                expires_at: Some(1),
                client_id: Some("token-client-id".into()),
                email: None,
                raw_json: None,
                updated_at: "2026-12-07T01:00:00.000Z".into(),
            })
            .unwrap();
        let connected = db.get_settings(&secrets).unwrap();
        assert!(connected.spotify_queue_connected);
        assert_eq!(
            connected.spotify_client_id.as_deref(),
            Some("token-client-id")
        );

        // Clearing the client id removes the setting.
        secrets.delete_oauth_token(OAuthProvider::Spotify).unwrap();
        let cleared: SettingsPatch =
            serde_json::from_value(serde_json::json!({ "spotifyClientId": null })).unwrap();
        assert_eq!(
            db.update_settings(&cleared, &secrets)
                .unwrap()
                .spotify_client_id,
            None
        );

        // Absent fields keep their values.
        let down: SettingsPatch =
            serde_json::from_value(serde_json::json!({ "duckDownMs": 400 })).unwrap();
        let s = db.update_settings(&down, &secrets).unwrap();
        assert_eq!(s.duck_down_ms, 400);
        assert_eq!(s.ducking_ratio, 1.0);

        // The dynamic client id is a setting, not a secret.
        assert_eq!(db.chatgpt_dynamic_client_id().unwrap(), None);
        db.set_chatgpt_dynamic_client_id("oaiapp_123").unwrap();
        assert_eq!(
            db.chatgpt_dynamic_client_id().unwrap().as_deref(),
            Some("oaiapp_123")
        );
    }

    #[test]
    fn store_settings_are_clamped() {
        let (_dir, db, secrets) = open_temp();
        let patch = SettingsPatch {
            ducking_ratio: Some(1.7),
            ..Default::default()
        };
        let s = db.update_settings(&patch, &secrets).unwrap();
        assert_eq!(s.ducking_ratio, DUCKING_RATIO_RANGE.1);

        let patch = SettingsPatch {
            ducking_ratio: Some(-0.5),
            ..Default::default()
        };
        let s = db.update_settings(&patch, &secrets).unwrap();
        assert_eq!(s.ducking_ratio, DUCKING_RATIO_RANGE.0);

        // Values stored out of range or with the wrong type are clamped or defaulted on read.
        db.set_setting(
            APP_SETTINGS_KEY,
            r#"{"voiceId":"fish_adrian","duckingRatio":5,"duckDownMs":-10,"duckUpMs":250.4,"duckingEnabled":"yes"}"#,
        )
        .unwrap();
        let s = db.get_settings(&secrets).unwrap();
        assert_eq!(s.ducking_ratio, 1.0);
        assert_eq!(s.duck_down_ms, 0);
        assert_eq!(s.duck_up_ms, 250);
        assert!(s.ducking_enabled);

        db.set_setting(APP_SETTINGS_KEY, "not json").unwrap();
        assert_eq!(db.get_settings(&secrets).unwrap().ducking_ratio, 0.65);
    }

    // Port of "returns the latest N chat messages in ascending chronological order".
    #[test]
    fn store_chat_returns_latest_n_in_ascending_order() {
        let (_dir, db, _) = open_temp();
        let key = make_track_key("Talking Heads", "This Must Be the Place");
        for i in 1..=16i64 {
            let created =
                chrono::DateTime::from_timestamp_millis(1_700_000_000_000 + i * 1000).unwrap();
            db.add_chat_message(&ChatMessage {
                id: format!("m-{i}"),
                track_key: key.clone(),
                role: if i % 2 == 1 {
                    ChatRole::User
                } else {
                    ChatRole::Assistant
                },
                content: format!("Message {i}"),
                sources: (i == 2).then(|| {
                    vec![ChatSource {
                        label: "Wikipedia".into(),
                        url: None,
                    }]
                }),
                created_at: created.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            })
            .unwrap();
        }

        let latest_ten = db.get_chat_messages(&key, 10).unwrap();
        assert_eq!(latest_ten.len(), 10);
        assert_eq!(latest_ten[0].content, "Message 7");
        assert_eq!(latest_ten[9].content, "Message 16");
        assert_eq!(
            db.get_chat_messages(&key, CHAT_HISTORY_LIMIT).unwrap()[1]
                .sources
                .as_ref()
                .unwrap()[0]
                .label,
            "Wikipedia"
        );

        db.delete_chat_message("m-16").unwrap();
        let after = db.get_chat_messages(&key, 10).unwrap();
        assert_eq!(after.last().unwrap().content, "Message 15");
        assert!(db.get_chat_messages("other::track", 10).unwrap().is_empty());
    }

    // Port of "deduplicates refreshed broadcasts for the same track in recent history".
    // STO-02
    #[test]
    fn store_opens_with_the_v19_pragmas() {
        let (_dir, db, _) = open_temp();
        let conn = db.conn.lock().unwrap();
        let pragma = |name: &str| -> String {
            conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get::<_, rusqlite::types::Value>(0))
                .map(|v| match v {
                    rusqlite::types::Value::Integer(i) => i.to_string(),
                    rusqlite::types::Value::Text(t) => t,
                    other => format!("{other:?}"),
                })
                .unwrap()
        };
        assert_eq!(pragma("journal_mode"), "wal");
        assert_eq!(pragma("synchronous"), "1"); // NORMAL
        assert_eq!(pragma("foreign_keys"), "1");
        assert_eq!(pragma("temp_store"), "2"); // MEMORY
        assert_eq!(pragma("cache_size"), "-8000");
    }

    // STO-09
    #[test]
    fn store_reads_corrupt_broadcast_rows_with_fallbacks() {
        let (_dir, db, _) = open_temp();
        let mut saved = note("note-bad", "Burial", "Archangel", "2026-12-07T01:00:00.000Z");
        saved.audio_duration_sec = Some(12.0);
        db.save_broadcast(&saved).unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE broadcasts SET track_json = 'not json', facts_json = '{', audio_duration_sec = 0 WHERE id = 'note-bad'",
                [],
            )
            .unwrap();

        let read = db.get_broadcast_by_id("note-bad").unwrap().unwrap();
        assert_eq!(read.track.id, saved.track_key);
        assert_eq!(read.track.name, "Unknown track");
        assert_eq!(read.track.artist, "Unknown artist");
        assert_eq!(read.track.album, "");
        assert_eq!(read.track.duration_sec, 0.0);
        assert!(read.verified_facts.is_empty());
        assert_eq!(read.audio_duration_sec, None, "0 reads as no duration");
    }

    #[test]
    fn store_saves_and_reads_broadcasts() {
        let (_dir, db, _) = open_temp();
        let older = note(
            "note-old",
            "Burial",
            "Archangel",
            "2026-12-07T01:00:00.000Z",
        );
        db.save_broadcast(&older).unwrap();
        let mut newer = note(
            "note-new",
            "Burial",
            "Archangel",
            "2026-12-07T02:00:00.000Z",
        );
        newer.script = "Updated story.".into();
        db.save_broadcast(&newer).unwrap();
        db.save_broadcast(&note(
            "note-other",
            "Portishead",
            "Glory Box",
            "2026-12-07T01:30:00.000Z",
        ))
        .unwrap();

        assert_eq!(db.get_latest_broadcast().unwrap().unwrap().id, "note-new");
        assert_eq!(
            db.get_latest_broadcast_for_track(&older.track_key, VoiceId::FishAdrian)
                .unwrap()
                .unwrap()
                .id,
            "note-new"
        );
        assert_eq!(db.get_broadcast_by_id("note-old").unwrap().unwrap(), older);
        assert_eq!(db.get_broadcast_by_id("missing").unwrap(), None);

        // Upsert by id changes only voice, audio and script.
        let mut voiced = older.clone();
        voiced.audio_url = Some("/audio/abc.mp3".into());
        voiced.audio_duration_sec = Some(21.5);
        voiced.script = "Rewritten.".into();
        voiced.hook_dimension = "ignored".into();
        db.save_broadcast(&voiced).unwrap();
        let stored = db.get_broadcast_by_id("note-old").unwrap().unwrap();
        assert_eq!(stored.audio_url.as_deref(), Some("/audio/abc.mp3"));
        assert_eq!(stored.audio_duration_sec, Some(21.5));
        assert_eq!(stored.script, "Rewritten.");
        assert_eq!(stored.hook_dimension, older.hook_dimension);
    }

    #[test]
    fn store_fact_sheet_round_trip() {
        let (_dir, db, _) = open_temp();
        let key = make_track_key("Burial", "Archangel");
        assert_eq!(db.get_fact_sheet(&key).unwrap(), None);

        let sheet = FactSheetRecord {
            track_key: key.clone(),
            artist: "Burial".into(),
            title: "Archangel".into(),
            album: "Untrue".into(),
            facts: vec![fact("Made in Sound Forge."), fact("Released in 2007.")],
            summary_context: Some("South London".into()),
            updated_at: "2026-12-07T01:00:00.000Z".into(),
        };
        db.save_fact_sheet(&sheet).unwrap();
        assert_eq!(db.get_fact_sheet(&key).unwrap().unwrap(), sheet);

        let refreshed = FactSheetRecord {
            artist: "Ignored".into(),
            facts: vec![fact("Only one now.")],
            summary_context: None,
            updated_at: "2026-12-08T01:00:00.000Z".into(),
            ..sheet.clone()
        };
        db.save_fact_sheet(&refreshed).unwrap();
        let stored = db.get_fact_sheet(&key).unwrap().unwrap();
        assert_eq!(stored.artist, "Burial");
        assert_eq!(stored.facts, refreshed.facts);
        assert_eq!(stored.summary_context, None);
        assert_eq!(stored.updated_at, refreshed.updated_at);
    }

    #[test]
    fn store_restricts_file_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("nested/Liner Notes");
        let db = Store::open(&data).unwrap();
        db.set_setting("k", "v").unwrap();
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&data.join(DB_FILE_NAME)), 0o600);
        let wal = data.join(format!("{DB_FILE_NAME}-wal"));
        assert!(wal.exists());
        assert_eq!(mode(&wal), 0o600);
        drop(db);

        // Reopening tightens permissions that were loosened.
        fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(data.join(DB_FILE_NAME), fs::Permissions::from_mode(0o644)).unwrap();
        let db = Store::open(&data).unwrap();
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&data.join(DB_FILE_NAME)), 0o600);
        assert_eq!(db.get_setting("k").unwrap().as_deref(), Some("v"));
    }
}
