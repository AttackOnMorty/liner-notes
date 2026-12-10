export type StoryTier = "A" | "B" | "C" | "D";
export type VoiceId = "fish_adrian";

export interface VoicePreset {
  id: VoiceId;
  name: string;
  accent: string;
  vibe: string;
  defaultSpeed: number;
  /** Fish Audio voice model used for synthesis. */
  fishReferenceId: string;
}

export const VOICE_PRESETS: VoicePreset[] = [
  {
    id: "fish_adrian",
    name: "Adrian",
    accent: "US · Male",
    vibe: "Deep, unhurried",
    defaultSpeed: 1,
    fishReferenceId: "bf322df2096a46f18c579d0baa36f41d",
  },
];

export interface SpotifyTrack {
  id: string;
  name: string;
  artist: string;
  album: string;
  artworkUrl?: string;
  spotifyUrl?: string;
  durationSec: number;
  year?: number;
  nativeSubtitle?: string;
}

export interface SpotifyState {
  running: boolean;
  playerState: "playing" | "paused" | "stopped";
  volume: number;
  positionSec: number;
  track: SpotifyTrack | null;
}

export type FactCategory =
  | "studio_craft"
  | "sample_archaeology"
  | "sense_of_place"
  | "creative_tension"
  | "personnel_lineage"
  | "listening_cue";

export interface VerifiedFact {
  claim: string;
  category: FactCategory;
  sourceLabel: string;
  sourceUrl?: string;
  confidence: "high" | "medium" | "low";
}

export interface BroadcastNote {
  id: string;
  trackKey: string;
  track: SpotifyTrack;
  tier: StoryTier;
  hookDimension: string;
  segueFrom?: string;
  script: string;
  highlightPhrase?: string;
  verifiedFacts: VerifiedFact[];
  voiceId: VoiceId;
  voiceSpeed?: number;
  audioUrl?: string;
  audioDurationSec?: number;
  accentPalette?: [string, string, string];
  createdAt: string;
  sourceMode: "live_research" | "seeded_verified" | "minimal_id";
}

export interface ChatMessage {
  id: string;
  trackKey: string;
  role: "user" | "assistant";
  content: string;
  sources?: Array<{ label: string; url?: string }>;
  createdAt: string;
}

export interface AppSettings {
  voiceId: VoiceId;
  voiceSpeed: number;
  duckingEnabled: boolean;
  duckingRatio: number;
  duckDownMs: number;
  duckUpMs: number;
  openaiAuthMode: "chatgpt_oauth" | "api_key" | "none";
  hasOpenAiApiKey: boolean;
  hasFishApiKey: boolean;
  chatGptSignedIn: boolean;
  chatGptEmail?: string;
  spotifyQueueConnected: boolean;
  spotifyClientId?: string;
}

export interface SentenceTiming {
  startSec: number;
  endSec: number;
}

export interface DuckingStatus {
  active: boolean;
  phase: "idle" | "ducking_down" | "speaking" | "restoring";
  originalVolume?: number;
  duckedVolume?: number;
  speakingNoteId?: string;
  speakingStartedAtMs?: number;
  speakingDurationSec?: number;
  sentenceTimings?: SentenceTiming[];
}

export interface TtsStatus {
  online: boolean;
  engine: "fish-audio" | "unavailable";
  lastLatencySec?: number;
}

export interface ResearchProgress {
  trackKey: string;
  track: SpotifyTrack;
  phase: "searching" | "voicing";
  startedAt: string;
}

export interface UpNextItem {
  track: SpotifyTrack;
  status: "queued" | "preloading" | "ready";
}

export interface RadioSnapshot {
  spotify: SpotifyState;
  currentNote: BroadcastNote | null;
  upNext: UpNextItem | null;
  recentNotes: BroadcastNote[];
  chatMessages: ChatMessage[];
  ducking: DuckingStatus;
  tts: TtsStatus;
  settings: AppSettings;
  researchProgress: ResearchProgress | null;
  lastError: string | null;
}
