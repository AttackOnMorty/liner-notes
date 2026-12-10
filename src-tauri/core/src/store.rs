//! Local persistence: settings, stories (broadcasts), fact sheets and chat, in
//! `<data dir>/liner-notes.sqlite`. Port of server/db.ts. Tokens and API keys are
//! not stored here; they live in a [`SecretStore`] (the Keychain).

use crate::secrets::{OAuthProvider, SecretStore, FISH_API_KEY, OPENAI_API_KEY};
use crate::types::{
    AppSettings, BroadcastNote, ChatMessage, ChatSource, OpenAiAuthMode, SpotifyTrack,
    VerifiedFact, VoiceId,
};
use anyhow::{Context, Result};
use rusqlite::types::{Type, Value};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Row};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

pub const DB_FILE_NAME: &str = "liner-notes.sqlite";
pub const LEGACY_DB_FILE_NAME: &str = "sideband.sqlite";

/// Settings keys.
pub const APP_SETTINGS_KEY: &str = "app_settings";
pub const SPOTIFY_CLIENT_ID_KEY: &str = "spotify_client_id";
pub const CHATGPT_DYNAMIC_CLIENT_ID_KEY: &str = "chatgpt_dynamic_client_id";
pub const LEGACY_MIGRATED_AT_KEY: &str = "legacy_migrated_at";

/// Limits the engine uses (db.ts defaults).
pub const RECENT_BROADCASTS_LIMIT: usize = 20;
pub const CHAT_HISTORY_LIMIT: usize = 30;

/// Accepted ranges. db.ts stored any number; these bounds are the Settings slider
/// range for the music level while speaking and Fish Audio's prosody speed range.
pub const DUCKING_RATIO_RANGE: (f64, f64) = (0.2, 1.0);
pub const VOICE_SPEED_RANGE: (f64, f64) = (0.5, 2.0);

const DEFAULT_VOICE_ID: VoiceId = VoiceId::FishAdrian;
const DEFAULT_VOICE_SPEED: f64 = 1.0;
const DEFAULT_DUCKING_ENABLED: bool = true;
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
    segue_from TEXT,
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
    "id, track_key, track_json, tier, hook_dimension, segue_from, script, \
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
    pub voice_id: Option<VoiceId>,
    pub voice_speed: Option<f64>,
    pub ducking_enabled: Option<bool>,
    pub ducking_ratio: Option<f64>,
    pub duck_down_ms: Option<u64>,
    pub duck_up_ms: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub spotify_client_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub open_ai_api_key: Option<Option<String>>,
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

        // A stored voice that no longer exists falls back to the default voice and
        // its speed; speed is only taken from storage alongside a valid voice.
        let stored_voice = parsed
            .get("voiceId")
            .and_then(|v| serde_json::from_value::<VoiceId>(v.clone()).ok());
        let voice_speed = match stored_voice {
            Some(_) => parsed
                .get("voiceSpeed")
                .and_then(|v| v.as_f64())
                .unwrap_or(DEFAULT_VOICE_SPEED),
            None => DEFAULT_VOICE_SPEED,
        };
        let ms = |key: &str, default: u64| {
            parsed
                .get(key)
                .and_then(|v| v.as_f64())
                .map(clamp_ms)
                .unwrap_or(default)
        };

        let chatgpt = secrets.oauth_token(OAuthProvider::Chatgpt)?;
        let spotify = secrets.oauth_token(OAuthProvider::Spotify)?;
        let has_api_key = secrets.openai_api_key()?.is_some();
        let openai_auth_mode = if chatgpt.is_some() {
            OpenAiAuthMode::ChatgptOauth
        } else if has_api_key {
            OpenAiAuthMode::ApiKey
        } else {
            OpenAiAuthMode::None
        };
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
            voice_id: stored_voice.unwrap_or(DEFAULT_VOICE_ID),
            voice_speed: clamp_voice_speed(voice_speed),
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
            openai_auth_mode,
            has_open_ai_api_key: has_api_key,
            has_fish_api_key: secrets.fish_api_key()?.is_some(),
            chat_gpt_signed_in: chatgpt.is_some(),
            chat_gpt_email: chatgpt.and_then(|t| t.email),
            spotify_queue_connected: spotify.is_some(),
            spotify_client_id,
        })
    }

    /// Applies `patch` (API keys go to `secrets`, the Spotify client id and the
    /// preferences to settings) and returns the resulting settings.
    pub fn update_settings(
        &self,
        patch: &SettingsPatch,
        secrets: &dyn SecretStore,
    ) -> Result<AppSettings> {
        if let Some(key) = &patch.open_ai_api_key {
            secrets.set_openai_api_key(key.as_deref())?;
        }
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
            "voiceId": patch.voice_id.unwrap_or(current.voice_id),
            "voiceSpeed": clamp_voice_speed(patch.voice_speed.unwrap_or(current.voice_speed)),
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
    /// `voice_speed` is not persisted (db.ts had no column for it).
    pub fn save_broadcast(&self, note: &BroadcastNote) -> Result<()> {
        self.conn().execute(
            &format!(
                "INSERT INTO broadcasts ({BROADCAST_COLUMNS})
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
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
                note.segue_from,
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

    /// File names in the audio folder that stories point at (`/audio/<name>`).
    fn referenced_audio_files(&self) -> Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT DISTINCT audio_url FROM broadcasts WHERE audio_url LIKE '/audio/%'")?;
        let urls = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(urls
            .into_iter()
            .filter_map(|url| {
                let name = url.strip_prefix("/audio/")?;
                // A bare file name only, never a path out of the folder.
                (Path::new(name).file_name()? == name).then(|| name.to_string())
            })
            .collect())
    }

    pub fn get_latest_broadcast_for_track(&self, track_key: &str) -> Result<Option<BroadcastNote>> {
        self.query_broadcast(
            &format!("SELECT {BROADCAST_COLUMNS} FROM broadcasts WHERE track_key = ? ORDER BY created_at DESC LIMIT 1"),
            [track_key],
        )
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

    /// The newest story per track, newest first, at most `limit` tracks.
    pub fn list_recent_broadcasts(&self, limit: usize) -> Result<Vec<BroadcastNote>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {BROADCAST_COLUMNS} FROM (
               SELECT *, ROW_NUMBER() OVER (PARTITION BY track_key ORDER BY created_at DESC) AS rn
               FROM broadcasts
             )
             WHERE rn = 1
             ORDER BY created_at DESC
             LIMIT ?"
        ))?;
        let rows = stmt.query_map([limit as i64], row_to_broadcast)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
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

fn clamp_voice_speed(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(VOICE_SPEED_RANGE.0, VOICE_SPEED_RANGE.1)
    } else {
        DEFAULT_VOICE_SPEED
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
        segue_from: non_empty(r.get(5)?),
        script: r.get(6)?,
        highlight_phrase: non_empty(r.get(7)?),
        verified_facts: parse_json_or(r.get::<_, Option<String>>(8)?, Vec::new()),
        voice_id: enum_col(r, 9)?,
        voice_speed: None,
        audio_url: non_empty(r.get(10)?),
        audio_duration_sec: r.get::<_, Option<f64>>(11)?.filter(|d| *d != 0.0),
        accent_palette: r
            .get::<_, Option<String>>(12)?
            .and_then(|raw| serde_json::from_str(&raw).ok()),
        source_mode: enum_col(r, 13)?,
        created_at: r.get(14)?,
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

// ---- one-time migration from the Node app's .sideband-data ----

/// Rows and files copied by [`migrate_legacy`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// The migration had already run; nothing was done.
    pub already_done: bool,
    pub legacy_db_found: bool,
    pub settings: usize,
    pub broadcasts: usize,
    /// Seeded test-fixture stories and rows with an unknown tier or source mode.
    pub broadcasts_skipped: usize,
    pub fact_sheets: usize,
    pub chat_messages: usize,
    pub oauth_tokens: usize,
    pub api_keys: usize,
    pub audio_files: usize,
}

/// Copies the old app's data (`old_dir/sideband.sqlite`, and the files in
/// `old_dir/audio` that a story uses)
/// into `store` and `new_dir`, moving tokens and API keys into `secrets`. Runs
/// once: completion is recorded in the `legacy_migrated_at` setting. Never writes
/// to `old_dir`. Rows that already exist in the new store are kept.
pub fn migrate_legacy(
    old_dir: &Path,
    new_dir: &Path,
    store: &Store,
    secrets: &dyn SecretStore,
) -> Result<MigrationReport> {
    if store.get_setting(LEGACY_MIGRATED_AT_KEY)?.is_some() {
        return Ok(MigrationReport {
            already_done: true,
            ..Default::default()
        });
    }
    let mut report = MigrationReport::default();

    let legacy_db = old_dir.join(LEGACY_DB_FILE_NAME);
    if legacy_db.is_file() {
        report.legacy_db_found = true;
        // SQLite cannot open a WAL database read-only without creating a -shm file
        // next to it (unless `immutable`, which ignores un-checkpointed -wal data).
        // So read a private snapshot of the database and its -wal instead.
        let snapshot_dir = new_dir.join(".legacy-snapshot");
        let _ = fs::remove_dir_all(&snapshot_dir);
        create_private_dir(&snapshot_dir)?;
        let result = (|| {
            let snapshot = snapshot_dir.join(LEGACY_DB_FILE_NAME);
            fs::copy(&legacy_db, &snapshot)?;
            let wal = old_dir.join(format!("{LEGACY_DB_FILE_NAME}-wal"));
            if wal.is_file() {
                fs::copy(
                    &wal,
                    snapshot_dir.join(format!("{LEGACY_DB_FILE_NAME}-wal")),
                )?;
            }
            let legacy = Connection::open_with_flags(
                &snapshot,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            copy_legacy_rows(&legacy, store, secrets, &mut report)
        })();
        let _ = fs::remove_dir_all(&snapshot_dir);
        result.context("migrating the legacy database")?;
    }

    // Only the audio a story still plays. Every rewrite or re-voicing left its old
    // file behind (v19 never deleted any), so most old files are unused.
    let old_audio = old_dir.join("audio");
    let new_audio = new_dir.join("audio");
    create_private_dir(&new_audio)?;
    for name in store.referenced_audio_files()? {
        let src = old_audio.join(&name);
        let dest = new_audio.join(&name);
        if src.is_file() && !dest.exists() {
            fs::copy(&src, &dest)?;
            report.audio_files += 1;
        }
    }

    store.set_setting(
        LEGACY_MIGRATED_AT_KEY,
        &chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    )?;
    Ok(report)
}

fn copy_legacy_rows(
    legacy: &Connection,
    store: &Store,
    secrets: &dyn SecretStore,
    report: &mut MigrationReport,
) -> Result<()> {
    // Secrets first: API keys from the old settings table, then OAuth tokens.
    let settings: Vec<(String, String)> = legacy
        .prepare("SELECT key, value FROM settings")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut plain_settings = Vec::new();
    for (key, value) in settings {
        if key == OPENAI_API_KEY || key == FISH_API_KEY {
            let value = value.trim();
            if !value.is_empty() && secrets.get(&key)?.is_none() {
                secrets.set(&key, value)?;
                report.api_keys += 1;
            }
        } else if key != LEGACY_MIGRATED_AT_KEY {
            plain_settings.push((key, value));
        }
    }

    let mut stmt = legacy.prepare(
        "SELECT provider, access_token, refresh_token, expires_at, client_id, email, raw_json, updated_at
         FROM oauth_tokens",
    )?;
    let tokens = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                crate::secrets::OAuthTokenRecord {
                    provider: OAuthProvider::Chatgpt, // replaced below
                    access_token: r.get(1)?,
                    refresh_token: non_empty(r.get(2)?),
                    expires_at: r
                        .get::<_, Option<f64>>(3)?
                        .filter(|v| *v != 0.0)
                        .map(|v| v as i64),
                    client_id: non_empty(r.get(4)?),
                    email: non_empty(r.get(5)?),
                    raw_json: non_empty(r.get(6)?),
                    updated_at: r.get(7)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (provider, mut record) in tokens {
        let Some(provider) = OAuthProvider::parse(&provider) else {
            continue;
        };
        record.provider = provider;
        if secrets.oauth_token(provider)?.is_none() {
            secrets.save_oauth_token(&record)?;
            report.oauth_tokens += 1;
        }
    }

    let mut conn = store.conn();
    let tx = conn.transaction()?;
    for (key, value) in &plain_settings {
        report.settings += tx.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES (?, ?)",
            [key, value],
        )?;
    }

    report.fact_sheets += copy_rows(
        legacy,
        &tx,
        "fact_sheets",
        "track_key, artist, title, album, facts_json, summary_context, updated_at",
        "",
    )?;
    report.chat_messages += copy_rows(
        legacy,
        &tx,
        "chat_messages",
        "id, track_key, role, content, sources_json, created_at",
        "WHERE role IN ('user', 'assistant') ORDER BY rowid",
    )?;

    // Broadcasts: skip seeded fixtures and rows the typed reader would reject. A
    // story voiced with a voice that no longer exists keeps its text but loses its
    // audio, so it is re-voiced with the current voice (as v19 did on mismatch).
    let mut stmt = legacy.prepare(&format!(
        "SELECT {BROADCAST_COLUMNS} FROM broadcasts ORDER BY rowid"
    ))?;
    let mut rows = stmt.query([])?;
    let placeholders = vec!["?"; 15].join(", ");
    let insert =
        format!("INSERT OR IGNORE INTO broadcasts ({BROADCAST_COLUMNS}) VALUES ({placeholders})");
    while let Some(row) = rows.next()? {
        let mut values: Vec<Value> = (0..15)
            .map(|i| row.get::<_, Value>(i))
            .collect::<rusqlite::Result<_>>()?;
        let text = |v: &Value| match v {
            Value::Text(s) => s.clone(),
            _ => String::new(),
        };
        let tier_ok = matches!(text(&values[3]).as_str(), "A" | "B" | "C" | "D");
        let mode_ok = matches!(text(&values[13]).as_str(), "live_research" | "minimal_id");
        if !tier_ok || !mode_ok {
            report.broadcasts_skipped += 1;
            continue;
        }
        if serde_json::from_value::<VoiceId>(serde_json::Value::String(text(&values[9]))).is_err() {
            values[9] = Value::Text(DEFAULT_VOICE_ID.as_str().into());
            values[10] = Value::Null;
            values[11] = Value::Null;
        }
        report.broadcasts += tx.execute(&insert, rusqlite::params_from_iter(values))?;
    }
    tx.commit()?;
    Ok(())
}

/// `INSERT OR IGNORE` every row of `table` (selected `columns`) from `src` into `dst`.
fn copy_rows(
    src: &Connection,
    dst: &Connection,
    table: &str,
    columns: &str,
    tail: &str,
) -> Result<usize> {
    let n = columns.split(',').count();
    let mut stmt = src.prepare(&format!("SELECT {columns} FROM {table} {tail}"))?;
    let mut rows = stmt.query([])?;
    let insert = format!(
        "INSERT OR IGNORE INTO {table} ({columns}) VALUES ({})",
        vec!["?"; n].join(", ")
    );
    let mut copied = 0;
    while let Some(row) = rows.next()? {
        let values: Vec<Value> = (0..n)
            .map(|i| row.get::<_, Value>(i))
            .collect::<rusqlite::Result<_>>()?;
        copied += dst.execute(&insert, rusqlite::params_from_iter(values))?;
    }
    Ok(copied)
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
            segue_from: None,
            script: format!("{title} by {artist}."),
            highlight_phrase: None,
            verified_facts: vec![],
            voice_id: VoiceId::FishAdrian,
            voice_speed: None,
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
        assert_eq!(initial.voice_speed, 1.0);
        assert!(initial.ducking_enabled);
        assert_eq!((initial.duck_down_ms, initial.duck_up_ms), (600, 800));
        assert_eq!(initial.openai_auth_mode, OpenAiAuthMode::None);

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
        // the default voice and its speed.
        let mut stored: serde_json::Value =
            serde_json::from_str(&db.get_setting(APP_SETTINGS_KEY).unwrap().unwrap()).unwrap();
        stored["voiceId"] = "af_nicole".into();
        stored["voiceSpeed"] = 0.93.into();
        db.set_setting(APP_SETTINGS_KEY, &stored.to_string())
            .unwrap();
        assert_eq!(
            db.get_settings(&secrets).unwrap().voice_id,
            VoiceId::FishAdrian
        );
        assert_eq!(db.get_settings(&secrets).unwrap().voice_speed, 1.0);

        assert!(!db.get_settings(&secrets).unwrap().has_fish_api_key);
        let set_fish = |v: serde_json::Value| {
            let patch: SettingsPatch =
                serde_json::from_value(serde_json::json!({ "fishApiKey": v })).unwrap();
            db.update_settings(&patch, &secrets).unwrap()
        };
        assert!(set_fish("fish-test-key".into()).has_fish_api_key);
        assert!(!set_fish(serde_json::Value::Null).has_fish_api_key);

        let openai: SettingsPatch =
            serde_json::from_value(serde_json::json!({ "openAiApiKey": "sk-test" })).unwrap();
        let with_key = db.update_settings(&openai, &secrets).unwrap();
        assert!(with_key.has_open_ai_api_key);
        assert_eq!(with_key.openai_auth_mode, OpenAiAuthMode::ApiKey);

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
        assert_eq!(after_auth.openai_auth_mode, OpenAiAuthMode::ChatgptOauth);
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
        let speed: SettingsPatch =
            serde_json::from_value(serde_json::json!({ "voiceSpeed": 1.2 })).unwrap();
        let s = db.update_settings(&speed, &secrets).unwrap();
        assert_eq!(s.voice_speed, 1.2);
        assert_eq!(s.ducking_ratio, 1.0);
        assert!(s.has_open_ai_api_key);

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
            voice_speed: Some(9.0),
            ducking_ratio: Some(1.7),
            ..Default::default()
        };
        let s = db.update_settings(&patch, &secrets).unwrap();
        assert_eq!(s.voice_speed, VOICE_SPEED_RANGE.1);
        assert_eq!(s.ducking_ratio, DUCKING_RATIO_RANGE.1);

        let patch = SettingsPatch {
            voice_speed: Some(0.1),
            ducking_ratio: Some(-0.5),
            ..Default::default()
        };
        let s = db.update_settings(&patch, &secrets).unwrap();
        assert_eq!(s.voice_speed, VOICE_SPEED_RANGE.0);
        assert_eq!(s.ducking_ratio, DUCKING_RATIO_RANGE.0);

        // Values stored out of range or with the wrong type are clamped or defaulted on read.
        db.set_setting(
            APP_SETTINGS_KEY,
            r#"{"voiceId":"fish_adrian","voiceSpeed":"fast","duckingRatio":5,"duckDownMs":-10,"duckUpMs":250.4,"duckingEnabled":"yes"}"#,
        )
        .unwrap();
        let s = db.get_settings(&secrets).unwrap();
        assert_eq!(s.voice_speed, 1.0);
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
        saved.voice_speed = Some(1.3);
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
        assert_eq!(read.voice_speed, None, "voiceSpeed is never loaded");
    }

    #[test]
    fn store_recent_broadcasts_dedupe_per_track() {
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

        let recent = db.list_recent_broadcasts(RECENT_BROADCASTS_LIMIT).unwrap();
        assert_eq!(
            recent.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            ["note-new", "note-other"]
        );
        assert_eq!(recent[0], newer);
        assert_eq!(db.list_recent_broadcasts(1).unwrap().len(), 1);

        assert_eq!(db.get_latest_broadcast().unwrap().unwrap().id, "note-new");
        assert_eq!(
            db.get_latest_broadcast_for_track(&older.track_key)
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
        voiced.voice_speed = Some(1.1);
        db.save_broadcast(&voiced).unwrap();
        let stored = db.get_broadcast_by_id("note-old").unwrap().unwrap();
        assert_eq!(stored.audio_url.as_deref(), Some("/audio/abc.mp3"));
        assert_eq!(stored.audio_duration_sec, Some(21.5));
        assert_eq!(stored.script, "Rewritten.");
        assert_eq!(stored.hook_dimension, older.hook_dimension);
        assert_eq!(stored.voice_speed, None);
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

    /// The old schema, as server/db.ts created it.
    const LEGACY_SCHEMA: &str = "
      CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
      CREATE TABLE oauth_tokens (
        provider TEXT PRIMARY KEY, access_token TEXT NOT NULL, refresh_token TEXT,
        expires_at INTEGER, client_id TEXT, email TEXT, raw_json TEXT, updated_at TEXT NOT NULL);
      CREATE TABLE fact_sheets (
        track_key TEXT PRIMARY KEY, artist TEXT NOT NULL, title TEXT NOT NULL, album TEXT NOT NULL,
        facts_json TEXT NOT NULL, summary_context TEXT, updated_at TEXT NOT NULL);
      CREATE TABLE broadcasts (
        id TEXT PRIMARY KEY, track_key TEXT NOT NULL, track_json TEXT NOT NULL, tier TEXT NOT NULL,
        hook_dimension TEXT NOT NULL, segue_from TEXT, script TEXT NOT NULL, highlight_phrase TEXT,
        facts_json TEXT NOT NULL, voice_id TEXT NOT NULL, audio_url TEXT, audio_duration_sec REAL,
        accent_palette_json TEXT, source_mode TEXT NOT NULL, created_at TEXT NOT NULL);
      CREATE TABLE chat_messages (
        id TEXT PRIMARY KEY, track_key TEXT NOT NULL, role TEXT NOT NULL, content TEXT NOT NULL,
        sources_json TEXT, created_at TEXT NOT NULL);
    ";

    fn legacy_broadcast(legacy: &Connection, n: &BroadcastNote, voice: &str, source_mode: &str) {
        legacy
            .execute(
                &format!("INSERT INTO broadcasts ({BROADCAST_COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"),
                params![
                    n.id,
                    n.track_key,
                    serde_json::to_string(&n.track).unwrap(),
                    "B",
                    n.hook_dimension,
                    "Portishead — Glory Box",
                    n.script,
                    "Sound Forge",
                    serde_json::to_string(&vec![fact("Made in Sound Forge.")]).unwrap(),
                    voice,
                    "/audio/story.mp3",
                    27.35,
                    r##"["#6e462d","#283952","#3d2229"]"##,
                    source_mode,
                    n.created_at,
                ],
            )
            .unwrap();
    }

    fn snapshot_dir(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .flat_map(|p| {
                if p.is_dir() {
                    snapshot_dir(&p)
                } else {
                    vec![(p.display().to_string(), fs::read(&p).unwrap())]
                }
            })
            .collect();
        files.sort();
        files
    }

    #[test]
    fn store_migrates_legacy_data_once_without_touching_it() {
        let tmp = tempfile::tempdir().unwrap();
        let old_dir = tmp.path().join(".sideband-data");
        fs::create_dir_all(old_dir.join("audio")).unwrap();
        fs::write(old_dir.join("audio/story.mp3"), b"mp3-a").unwrap();
        fs::write(old_dir.join("audio/other.mp3"), b"mp3-b").unwrap();
        fs::write(old_dir.join("audio/unused.mp3"), b"mp3-c").unwrap();

        // Built in WAL mode and left open, so the latest rows sit only in -wal
        // (as when the Node daemon is still running or was killed).
        let legacy = Connection::open(old_dir.join(LEGACY_DB_FILE_NAME)).unwrap();
        legacy.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        legacy.execute_batch(LEGACY_SCHEMA).unwrap();
        for (k, v) in [
            (
                "app_settings",
                r#"{"voiceId":"fish_adrian","voiceSpeed":1,"duckingEnabled":true,"duckingRatio":0.4,"duckDownMs":600,"duckUpMs":800}"#,
            ),
            ("spotify_client_id", "legacy-spotify-client"),
            ("chatgpt_dynamic_client_id", "oaiapp_legacy"),
            ("chatgpt_ext_agent_host_id", "urn:uuid:1234"),
            ("fish_api_key", "fish-legacy-key"),
            ("openai_api_key", "sk-legacy"),
        ] {
            legacy
                .execute("INSERT INTO settings (key, value) VALUES (?, ?)", [k, v])
                .unwrap();
        }
        legacy
            .execute(
                "INSERT INTO oauth_tokens VALUES ('chatgpt', 'legacy-access', 'legacy-refresh', 1765000000000, 'oaiapp_legacy', 'listener@example.com', '{\"scope\":\"openid\"}', '2026-12-07T01:00:00.000Z')",
                [],
            )
            .unwrap();
        let sheet_key = make_track_key("Burial", "Archangel");
        legacy
            .execute(
                "INSERT INTO fact_sheets VALUES (?, 'Burial', 'Archangel', 'Untrue', ?, NULL, '2026-12-07T01:00:00.000Z')",
                params![sheet_key, serde_json::to_string(&vec![fact("Made in Sound Forge.")]).unwrap()],
            )
            .unwrap();
        let real = note(
            "note-real",
            "Burial",
            "Archangel",
            "2026-12-07T02:00:00.000Z",
        );
        legacy_broadcast(&legacy, &real, "fish_adrian", "live_research");
        let old_voice = note(
            "note-kokoro",
            "Portishead",
            "Glory Box",
            "2026-12-07T01:00:00.000Z",
        );
        legacy_broadcast(&legacy, &old_voice, "af_nicole", "live_research");
        let seeded = note(
            "note-seeded",
            "Massive Attack",
            "Teardrop",
            "2026-12-07T03:00:00.000Z",
        );
        legacy_broadcast(&legacy, &seeded, "fish_adrian", "seeded_verified");
        for i in 1..=3 {
            legacy
                .execute(
                    "INSERT INTO chat_messages VALUES (?, ?, ?, ?, NULL, ?)",
                    params![
                        format!("m-{i}"),
                        sheet_key,
                        if i == 2 { "assistant" } else { "user" },
                        format!("Message {i}"),
                        format!("2026-12-07T01:00:0{i}.000Z")
                    ],
                )
                .unwrap();
        }
        assert!(old_dir.join(format!("{LEGACY_DB_FILE_NAME}-wal")).exists());
        let before = snapshot_dir(&old_dir);

        let new_dir = tmp.path().join("Liner Notes");
        let store = Store::open(&new_dir).unwrap();
        let secrets = MemorySecretStore::new();
        fs::create_dir_all(new_dir.join("audio")).unwrap();
        fs::write(new_dir.join("audio/other.mp3"), b"already here").unwrap();

        let report = migrate_legacy(&old_dir, &new_dir, &store, &secrets).unwrap();
        assert_eq!(
            report,
            MigrationReport {
                already_done: false,
                legacy_db_found: true,
                settings: 4,
                broadcasts: 2,
                broadcasts_skipped: 1,
                fact_sheets: 1,
                chat_messages: 3,
                oauth_tokens: 1,
                api_keys: 2,
                audio_files: 1,
            }
        );

        // Secrets moved to the SecretStore, not into SQLite.
        assert_eq!(
            secrets.fish_api_key().unwrap().as_deref(),
            Some("fish-legacy-key")
        );
        assert_eq!(
            secrets.openai_api_key().unwrap().as_deref(),
            Some("sk-legacy")
        );
        let token = secrets
            .oauth_token(OAuthProvider::Chatgpt)
            .unwrap()
            .unwrap();
        assert_eq!(token.access_token, "legacy-access");
        assert_eq!(token.refresh_token.as_deref(), Some("legacy-refresh"));
        assert_eq!(token.expires_at, Some(1_765_000_000_000));
        assert_eq!(token.email.as_deref(), Some("listener@example.com"));
        assert_eq!(token.raw_json.as_deref(), Some("{\"scope\":\"openid\"}"));
        assert_eq!(store.get_setting(FISH_API_KEY).unwrap(), None);
        assert_eq!(store.get_setting(OPENAI_API_KEY).unwrap(), None);
        let raw_db = fs::read(new_dir.join(DB_FILE_NAME)).unwrap();
        assert!(!raw_db
            .windows(b"legacy-access".len())
            .any(|w| w == b"legacy-access"));

        // Data copied.
        let settings = store.get_settings(&secrets).unwrap();
        assert_eq!(settings.ducking_ratio, 0.4);
        assert_eq!(
            settings.spotify_client_id.as_deref(),
            Some("legacy-spotify-client")
        );
        assert!(settings.chat_gpt_signed_in && settings.has_fish_api_key);
        assert_eq!(
            store.chatgpt_dynamic_client_id().unwrap().as_deref(),
            Some("oaiapp_legacy")
        );
        assert_eq!(
            store
                .get_setting("chatgpt_ext_agent_host_id")
                .unwrap()
                .as_deref(),
            Some("urn:uuid:1234")
        );
        assert_eq!(
            store
                .get_fact_sheet(&sheet_key)
                .unwrap()
                .unwrap()
                .facts
                .len(),
            1
        );
        let migrated = store.get_broadcast_by_id("note-real").unwrap().unwrap();
        assert_eq!(migrated.audio_url.as_deref(), Some("/audio/story.mp3"));
        assert_eq!(migrated.tier, StoryTier::B);
        assert_eq!(
            migrated.segue_from.as_deref(),
            Some("Portishead — Glory Box")
        );
        let revoiced = store.get_broadcast_by_id("note-kokoro").unwrap().unwrap();
        assert_eq!(revoiced.voice_id, VoiceId::FishAdrian);
        assert_eq!(revoiced.audio_url, None);
        assert_eq!(store.get_broadcast_by_id("note-seeded").unwrap(), None);
        let chat = store
            .get_chat_messages(&sheet_key, CHAT_HISTORY_LIMIT)
            .unwrap();
        assert_eq!(
            chat.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(),
            ["Message 1", "Message 2", "Message 3"]
        );
        assert_eq!(fs::read(new_dir.join("audio/story.mp3")).unwrap(), b"mp3-a");
        assert_eq!(
            fs::read(new_dir.join("audio/other.mp3")).unwrap(),
            b"already here"
        );
        assert!(!new_dir.join("audio/unused.mp3").exists(), "no story uses it");
        assert!(!new_dir.join(".legacy-snapshot").exists());

        // Runs once.
        let again = migrate_legacy(&old_dir, &new_dir, &store, &secrets).unwrap();
        assert_eq!(
            again,
            MigrationReport {
                already_done: true,
                ..Default::default()
            }
        );
        assert!(store.get_setting(LEGACY_MIGRATED_AT_KEY).unwrap().is_some());

        // The legacy folder is byte-for-byte unchanged, with no new files.
        assert_eq!(snapshot_dir(&old_dir), before);
        drop(legacy);
    }

    #[test]
    fn store_migration_without_legacy_data_is_marked_done() {
        let tmp = tempfile::tempdir().unwrap();
        let new_dir = tmp.path().join("Liner Notes");
        let store = Store::open(&new_dir).unwrap();
        let secrets = MemorySecretStore::new();
        let report =
            migrate_legacy(&tmp.path().join("missing"), &new_dir, &store, &secrets).unwrap();
        assert_eq!(report, MigrationReport::default());
        assert!(
            migrate_legacy(&tmp.path().join("missing"), &new_dir, &store, &secrets)
                .unwrap()
                .already_done
        );
    }
}
