import { DatabaseSync } from "node:sqlite";
import { mkdirSync } from "node:fs";
import path from "node:path";
import {
  VOICE_PRESETS,
  type AppSettings,
  type BroadcastNote,
  type ChatMessage,
  type SpotifyTrack,
  type VerifiedFact,
  type VoiceId,
} from "../shared/types.js";

export interface OAuthTokenRecord {
  provider: "chatgpt" | "spotify";
  accessToken: string;
  refreshToken?: string;
  expiresAt?: number;
  clientId?: string;
  email?: string;
  rawJson?: string;
  updatedAt: string;
}

export interface FactSheetRecord {
  trackKey: string;
  artist: string;
  title: string;
  album: string;
  facts: VerifiedFact[];
  summaryContext?: string;
  updatedAt: string;
}

const VALID_VOICE_IDS = new Set<VoiceId>(VOICE_PRESETS.map((v) => v.id));

const DEFAULT_SETTINGS: AppSettings = {
  voiceId: "fish_adrian",
  voiceSpeed: 1,
  duckingEnabled: true,
  duckingRatio: 0.65,
  duckDownMs: 600,
  duckUpMs: 800,
  openaiAuthMode: "none",
  hasOpenAiApiKey: false,
  hasFishApiKey: false,
  chatGptSignedIn: false,
  spotifyQueueConnected: false,
};

export function normalizeTrackTitle(title: string): string {
  return title
    .replace(/\s*[-–—]\s*(\d{4}\s*)?(remaster(?:ed)?|live(?:\s+at\b.*)?|mono|stereo|single\s+version|radio\s+edit|album\s+version|deluxe(?:\s+edition)?|bonus\s+track).*$/i, "")
    .replace(/\s*[\(\[]\s*(?:feat\.?|ft\.?|with)\s+[^\)\]]+[\)\]]/gi, "")
    .replace(/\s*[\(\[]\s*(\d{4}\s*)?(?:remaster(?:ed)?|deluxe(?:\s+edition)?|mono|stereo|radio\s+edit|single\s+version)[^\)\]]*[\)\]]/gi, "")
    .replace(/\s{2,}/g, " ")
    .trim() || title.trim();
}

export function makeTrackKey(artist: string, title: string): string {
  const primaryArtist = artist.split(/\s*,\s*/)[0]?.trim() || artist.trim();
  const cleanTitle = normalizeTrackTitle(title);
  return `${primaryArtist.toLowerCase()}::${cleanTitle.toLowerCase()}`;
}

function safeJsonParse<T>(raw: unknown, fallback: T): T {
  if (typeof raw !== "string" || !raw) return fallback;
  try {
    return JSON.parse(raw) as T;
  } catch {
    return fallback;
  }
}

type PreparedStmt = ReturnType<DatabaseSync["prepare"]>;

export class SidebandDB {
  private db: DatabaseSync;
  private stmts!: {
    getSetting: PreparedStmt;
    setSetting: PreparedStmt;
    deleteSetting: PreparedStmt;
    getOAuth: PreparedStmt;
    saveOAuth: PreparedStmt;
    deleteOAuth: PreparedStmt;
    getFactSheet: PreparedStmt;
    saveFactSheet: PreparedStmt;
    saveBroadcast: PreparedStmt;
    getLatestForTrack: PreparedStmt;
    getLatestAny: PreparedStmt;
    getLatestReal: PreparedStmt;
    getBroadcastById: PreparedStmt;
    listRecentAll: PreparedStmt;
    listRecentReal: PreparedStmt;
    addChatMessage: PreparedStmt;
    deleteChatMessage: PreparedStmt;
    getChatMessages: PreparedStmt;
  };

  private settingCache = new Map<string, string | null>();
  private parsedAppSettingsCache: Partial<AppSettings> | null = null;
  private oauthCache = new Map<"chatgpt" | "spotify", OAuthTokenRecord | null>();
  private recentCache = new Map<string, BroadcastNote[]>();

  constructor(dbPath: string) {
    mkdirSync(path.dirname(dbPath), { recursive: true });
    this.db = new DatabaseSync(dbPath);
    this.db.exec("PRAGMA journal_mode = WAL;");
    this.db.exec("PRAGMA synchronous = NORMAL;");
    this.db.exec("PRAGMA foreign_keys = ON;");
    this.db.exec("PRAGMA temp_store = MEMORY;");
    this.db.exec("PRAGMA cache_size = -8000;");
    this.migrate();
    this.prepareStatements();
  }

  private migrate() {
    this.db.exec(`
      CREATE TABLE IF NOT EXISTS settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
      );

      CREATE TABLE IF NOT EXISTS oauth_tokens (
        provider TEXT PRIMARY KEY,
        access_token TEXT NOT NULL,
        refresh_token TEXT,
        expires_at INTEGER,
        client_id TEXT,
        email TEXT,
        raw_json TEXT,
        updated_at TEXT NOT NULL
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
    `);
  }

  private prepareStatements() {
    this.stmts = {
      getSetting: this.db.prepare("SELECT value FROM settings WHERE key = ?"),
      setSetting: this.db.prepare(
        "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value"
      ),
      deleteSetting: this.db.prepare("DELETE FROM settings WHERE key = ?"),
      getOAuth: this.db.prepare("SELECT * FROM oauth_tokens WHERE provider = ?"),
      saveOAuth: this.db.prepare(
        `INSERT INTO oauth_tokens (provider, access_token, refresh_token, expires_at, client_id, email, raw_json, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(provider) DO UPDATE SET
           access_token = excluded.access_token,
           refresh_token = excluded.refresh_token,
           expires_at = excluded.expires_at,
           client_id = excluded.client_id,
           email = excluded.email,
           raw_json = excluded.raw_json,
           updated_at = excluded.updated_at`
      ),
      deleteOAuth: this.db.prepare("DELETE FROM oauth_tokens WHERE provider = ?"),
      getFactSheet: this.db.prepare("SELECT * FROM fact_sheets WHERE track_key = ?"),
      saveFactSheet: this.db.prepare(
        `INSERT INTO fact_sheets (track_key, artist, title, album, facts_json, summary_context, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(track_key) DO UPDATE SET
           facts_json = excluded.facts_json,
           summary_context = excluded.summary_context,
           updated_at = excluded.updated_at`
      ),
      saveBroadcast: this.db.prepare(
        `INSERT INTO broadcasts (
           id, track_key, track_json, tier, hook_dimension, segue_from, script,
           highlight_phrase, facts_json, voice_id, audio_url, audio_duration_sec,
           accent_palette_json, source_mode, created_at
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
           voice_id = excluded.voice_id,
           audio_url = excluded.audio_url,
           audio_duration_sec = excluded.audio_duration_sec,
           script = excluded.script`
      ),
      getLatestForTrack: this.db.prepare(
        "SELECT * FROM broadcasts WHERE track_key = ? ORDER BY created_at DESC LIMIT 1"
      ),
      getLatestAny: this.db.prepare(
        "SELECT * FROM broadcasts ORDER BY created_at DESC LIMIT 1"
      ),
      getLatestReal: this.db.prepare(
        "SELECT * FROM broadcasts WHERE source_mode != 'seeded_verified' ORDER BY created_at DESC LIMIT 1"
      ),
      getBroadcastById: this.db.prepare("SELECT * FROM broadcasts WHERE id = ?"),
      listRecentAll: this.db.prepare(`
        SELECT * FROM (
          SELECT *, ROW_NUMBER() OVER (PARTITION BY track_key ORDER BY created_at DESC) AS rn
          FROM broadcasts
        )
        WHERE rn = 1
        ORDER BY created_at DESC
        LIMIT ?
      `),
      listRecentReal: this.db.prepare(`
        SELECT * FROM (
          SELECT *, ROW_NUMBER() OVER (PARTITION BY track_key ORDER BY created_at DESC) AS rn
          FROM broadcasts
          WHERE source_mode != 'seeded_verified'
        )
        WHERE rn = 1
        ORDER BY created_at DESC
        LIMIT ?
      `),
      addChatMessage: this.db.prepare(
        `INSERT INTO chat_messages (id, track_key, role, content, sources_json, created_at)
         VALUES (?, ?, ?, ?, ?, ?)`
      ),
      deleteChatMessage: this.db.prepare("DELETE FROM chat_messages WHERE id = ?"),
      getChatMessages: this.db.prepare(
        "SELECT * FROM chat_messages WHERE track_key = ? ORDER BY created_at DESC, rowid DESC LIMIT ?"
      ),
    };
  }

  getSetting(key: string): string | null {
    if (this.settingCache.has(key)) {
      return this.settingCache.get(key) ?? null;
    }
    const row = this.stmts.getSetting.get(key) as { value: string } | undefined;
    const val = row ? row.value : null;
    this.settingCache.set(key, val);
    return val;
  }

  setSetting(key: string, value: string): void {
    this.stmts.setSetting.run(key, value);
    this.settingCache.set(key, value);
    if (key === "app_settings") this.parsedAppSettingsCache = null;
  }

  private deleteSetting(key: string): void {
    this.stmts.deleteSetting.run(key);
    this.settingCache.set(key, null);
    if (key === "app_settings") this.parsedAppSettingsCache = null;
  }

  getOpenAiApiKey(): string | null {
    return this.getSetting("openai_api_key") || process.env.OPENAI_API_KEY || null;
  }

  setOpenAiApiKey(apiKey: string | null): void {
    if (!apiKey) {
      this.deleteSetting("openai_api_key");
    } else {
      this.setSetting("openai_api_key", apiKey.trim());
    }
  }

  getFishApiKey(): string | null {
    return this.getSetting("fish_api_key") || process.env.FISH_API_KEY || null;
  }

  setFishApiKey(apiKey: string | null): void {
    if (!apiKey?.trim()) {
      this.deleteSetting("fish_api_key");
    } else {
      this.setSetting("fish_api_key", apiKey.trim());
    }
  }

  getSettings(): AppSettings {
    if (!this.parsedAppSettingsCache) {
      const raw = this.getSetting("app_settings");
      this.parsedAppSettingsCache = safeJsonParse<Partial<AppSettings>>(raw, {});
    }
    const parsed = this.parsedAppSettingsCache;
    const chatGptToken = this.getOAuthToken("chatgpt");
    const spotifyToken = this.getOAuthToken("spotify");
    const hasApiKey = Boolean(this.getOpenAiApiKey());

    let openaiAuthMode: AppSettings["openaiAuthMode"] = "none";
    if (chatGptToken) openaiAuthMode = "chatgpt_oauth";
    else if (hasApiKey) openaiAuthMode = "api_key";

    const resolvedVoiceId: VoiceId =
      parsed.voiceId && VALID_VOICE_IDS.has(parsed.voiceId)
        ? parsed.voiceId
        : DEFAULT_SETTINGS.voiceId;

    return {
      ...DEFAULT_SETTINGS,
      ...parsed,
      voiceId: resolvedVoiceId,
      voiceSpeed:
        resolvedVoiceId === parsed.voiceId
          ? parsed.voiceSpeed ?? DEFAULT_SETTINGS.voiceSpeed
          : DEFAULT_SETTINGS.voiceSpeed,
      openaiAuthMode,
      hasOpenAiApiKey: hasApiKey,
      hasFishApiKey: Boolean(this.getFishApiKey()),
      chatGptSignedIn: Boolean(chatGptToken),
      chatGptEmail: chatGptToken?.email,
      spotifyQueueConnected: Boolean(spotifyToken),
      spotifyClientId: spotifyToken?.clientId || this.getSetting("spotify_client_id") || undefined,
    };
  }

  updateSettings(patch: Partial<AppSettings>): AppSettings {
    const current = this.getSettings();
    if (patch.spotifyClientId !== undefined) {
      if (patch.spotifyClientId) {
        this.setSetting("spotify_client_id", patch.spotifyClientId.trim());
      } else {
        this.deleteSetting("spotify_client_id");
      }
    }
    const persistable = {
      voiceId: patch.voiceId ?? current.voiceId,
      voiceSpeed: patch.voiceSpeed ?? current.voiceSpeed,
      duckingEnabled: patch.duckingEnabled ?? current.duckingEnabled,
      duckingRatio: patch.duckingRatio ?? current.duckingRatio,
      duckDownMs: patch.duckDownMs ?? current.duckDownMs,
      duckUpMs: patch.duckUpMs ?? current.duckUpMs,
    };
    this.setSetting("app_settings", JSON.stringify(persistable));
    return this.getSettings();
  }

  getOAuthToken(provider: "chatgpt" | "spotify"): OAuthTokenRecord | null {
    if (this.oauthCache.has(provider)) {
      return this.oauthCache.get(provider) ?? null;
    }
    const row = this.stmts.getOAuth.get(provider) as Record<string, unknown> | undefined;
    if (!row) {
      this.oauthCache.set(provider, null);
      return null;
    }
    const rec: OAuthTokenRecord = {
      provider: row.provider as "chatgpt" | "spotify",
      accessToken: String(row.access_token),
      refreshToken: row.refresh_token ? String(row.refresh_token) : undefined,
      expiresAt: row.expires_at ? Number(row.expires_at) : undefined,
      clientId: row.client_id ? String(row.client_id) : undefined,
      email: row.email ? String(row.email) : undefined,
      rawJson: row.raw_json ? String(row.raw_json) : undefined,
      updatedAt: String(row.updated_at),
    };
    this.oauthCache.set(provider, rec);
    return rec;
  }

  saveOAuthToken(record: OAuthTokenRecord): void {
    this.stmts.saveOAuth.run(
      record.provider,
      record.accessToken,
      record.refreshToken ?? null,
      record.expiresAt ?? null,
      record.clientId ?? null,
      record.email ?? null,
      record.rawJson ?? null,
      record.updatedAt
    );
    this.oauthCache.set(record.provider, { ...record });
  }

  deleteOAuthToken(provider: "chatgpt" | "spotify"): void {
    this.stmts.deleteOAuth.run(provider);
    this.oauthCache.set(provider, null);
  }

  getFactSheet(trackKey: string): FactSheetRecord | null {
    const row = this.stmts.getFactSheet.get(trackKey) as Record<string, unknown> | undefined;
    if (!row) return null;
    return {
      trackKey: String(row.track_key),
      artist: String(row.artist),
      title: String(row.title),
      album: String(row.album),
      facts: safeJsonParse<VerifiedFact[]>(row.facts_json, []),
      summaryContext: row.summary_context ? String(row.summary_context) : undefined,
      updatedAt: String(row.updated_at),
    };
  }

  saveFactSheet(record: FactSheetRecord): void {
    this.stmts.saveFactSheet.run(
      record.trackKey,
      record.artist,
      record.title,
      record.album,
      JSON.stringify(record.facts),
      record.summaryContext ?? null,
      record.updatedAt
    );
  }

  saveBroadcast(note: BroadcastNote): void {
    this.stmts.saveBroadcast.run(
      note.id,
      note.trackKey,
      JSON.stringify(note.track),
      note.tier,
      note.hookDimension,
      note.segueFrom ?? null,
      note.script,
      note.highlightPhrase ?? null,
      JSON.stringify(note.verifiedFacts),
      note.voiceId,
      note.audioUrl ?? null,
      note.audioDurationSec ?? null,
      note.accentPalette ? JSON.stringify(note.accentPalette) : null,
      note.sourceMode,
      note.createdAt
    );
    this.recentCache.clear();
  }

  private rowToBroadcast(row: Record<string, unknown>): BroadcastNote {
    return {
      id: String(row.id),
      trackKey: String(row.track_key),
      track: safeJsonParse<SpotifyTrack>(row.track_json, {
        id: String(row.track_key),
        name: "Unknown track",
        artist: "Unknown artist",
        album: "",
        durationSec: 0,
      }),
      tier: row.tier as BroadcastNote["tier"],
      hookDimension: String(row.hook_dimension),
      segueFrom: row.segue_from ? String(row.segue_from) : undefined,
      script: String(row.script),
      highlightPhrase: row.highlight_phrase ? String(row.highlight_phrase) : undefined,
      verifiedFacts: safeJsonParse<VerifiedFact[]>(row.facts_json, []),
      voiceId: row.voice_id as BroadcastNote["voiceId"],
      audioUrl: row.audio_url ? String(row.audio_url) : undefined,
      audioDurationSec: row.audio_duration_sec ? Number(row.audio_duration_sec) : undefined,
      accentPalette: row.accent_palette_json
        ? safeJsonParse<[string, string, string] | undefined>(row.accent_palette_json, undefined)
        : undefined,
      sourceMode: row.source_mode as BroadcastNote["sourceMode"],
      createdAt: String(row.created_at),
    };
  }

  getLatestBroadcastForTrack(trackKey: string): BroadcastNote | null {
    const row = this.stmts.getLatestForTrack.get(trackKey) as Record<string, unknown> | undefined;
    return row ? this.rowToBroadcast(row) : null;
  }

  getLatestBroadcast(includeSeeded = false): BroadcastNote | null {
    const stmt = includeSeeded ? this.stmts.getLatestAny : this.stmts.getLatestReal;
    const row = stmt.get() as Record<string, unknown> | undefined;
    return row ? this.rowToBroadcast(row) : null;
  }

  getBroadcastById(id: string): BroadcastNote | null {
    const row = this.stmts.getBroadcastById.get(id) as Record<string, unknown> | undefined;
    return row ? this.rowToBroadcast(row) : null;
  }

  listRecentBroadcasts(limit = 20, includeSeeded = false): BroadcastNote[] {
    const cacheKey = `${limit}:${includeSeeded ? 1 : 0}`;
    const cached = this.recentCache.get(cacheKey);
    if (cached) return [...cached];

    const stmt = includeSeeded ? this.stmts.listRecentAll : this.stmts.listRecentReal;
    const rows = stmt.all(limit) as Record<string, unknown>[];
    const mapped = rows.map((r) => this.rowToBroadcast(r));
    this.recentCache.set(cacheKey, mapped);
    return [...mapped];
  }

  addChatMessage(msg: ChatMessage): void {
    this.stmts.addChatMessage.run(
      msg.id,
      msg.trackKey,
      msg.role,
      msg.content,
      msg.sources ? JSON.stringify(msg.sources) : null,
      msg.createdAt
    );
  }

  deleteChatMessage(id: string): void {
    this.stmts.deleteChatMessage.run(id);
  }

  getChatMessages(trackKey: string, limit = 30): ChatMessage[] {
    const rows = this.stmts.getChatMessages.all(trackKey, limit) as Record<string, unknown>[];
    rows.reverse();
    return rows.map((r) => ({
      id: String(r.id),
      trackKey: String(r.track_key),
      role: r.role as "user" | "assistant",
      content: String(r.content),
      sources: r.sources_json
        ? safeJsonParse<Array<{ label: string; url?: string }> | undefined>(
            r.sources_json,
            undefined
          )
        : undefined,
      createdAt: String(r.created_at),
    }));
  }

  close(): void {
    this.settingCache.clear();
    this.oauthCache.clear();
    this.recentCache.clear();
    this.db.close();
  }
}
