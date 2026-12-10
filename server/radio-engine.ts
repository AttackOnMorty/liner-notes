import { existsSync } from "node:fs";
import path from "node:path";
import type {
  AppSettings,
  BroadcastNote,
  FactCategory,
  RadioSnapshot,
  ResearchProgress,
  SpotifyState,
  SpotifyTrack,
  UpNextItem,
  VoiceId,
} from "../shared/types.js";
import { makeTrackKey, normalizeTrackTitle, type SidebandDB } from "./db.js";
import { toUserFriendlyError } from "./index.js";
import type { ResearchPipeline } from "./research-pipeline.js";
import type { SpotifyBridge } from "./spotify-bridge.js";
import type { SpotifyQueueClient } from "./spotify-queue.js";
import type { TtsService } from "./tts-service.js";

export interface RadioEngineTimingOptions {
  /** Wait briefly on uncached tracks so rapid skips never fire wasted LLM/TTS calls. */
  settleDelayMs?: number;
  /** Longer settle window when the user is channel-surfing (2+ skips within rapidWindowMs). */
  rapidSettleDelayMs?: number;
  rapidWindowMs?: number;
  /** Delay before refreshing Spotify upcoming queue after a track change. */
  queueDelayMs?: number;
  /** Minimum listening time on a track before it counts as previous-track segue context. */
  contextDwellMs?: number;
  /** On app boot, stay quiet (card only) if the playing song is already past this position. */
  midSongBootSec?: number;
}

const DEFAULT_TIMING: Required<RadioEngineTimingOptions> = {
  settleDelayMs: 600,
  rapidSettleDelayMs: 1_600,
  rapidWindowMs: 6_000,
  queueDelayMs: 2_500,
  contextDwellMs: 12_000,
  midSongBootSec: 25,
};

// Auto-heal empty Tier C rows that were poisoned by the v5/v6 missing web_search_call.action.sources bug
const LEGACY_BROKEN_TIER_C_CUTOFF_ISO = "2026-12-08T05:00:00.000Z";

function isLegacyBrokenTierC(note: BroadcastNote | null | undefined): boolean {
  return Boolean(
    note &&
      note.tier === "C" &&
      note.verifiedFacts.length === 0 &&
      note.sourceMode === "live_research" &&
      note.createdAt < LEGACY_BROKEN_TIER_C_CUTOFF_ISO
  );
}

function isAbortError(err: unknown): boolean {
  return (
    err instanceof Error &&
    (err.name === "AbortError" || err.message.toLowerCase().includes("aborted"))
  );
}

export class RadioEngine {
  private db: SidebandDB;
  private spotify: SpotifyBridge;
  private queueClient: SpotifyQueueClient;
  private pipeline: ResearchPipeline;
  private tts: TtsService;
  private timing: Required<RadioEngineTimingOptions>;

  private listeners = new Set<(snapshot: RadioSnapshot) => void>();
  private pollTimer: ReturnType<typeof setInterval> | null = null;
  private audioInFlight = new Map<string, Promise<BroadcastNote | null>>();
  private queueTimer: ReturnType<typeof setInterval> | null = null;
  private liveSettleTimer: ReturnType<typeof setTimeout> | null = null;
  private liveSettleCancel: (() => void) | null = null;
  private queueRefreshTimer: ReturnType<typeof setTimeout> | null = null;
  private stopped = false;

  private spotifyState: SpotifyState = {
    running: false,
    playerState: "stopped",
    volume: 80,
    positionSec: 0,
    track: null,
  };
  private currentNote: BroadcastNote | null = null;
  private upNext: UpNextItem | null = null;
  private researchProgress: ResearchProgress | null = null;
  private lastError: string | null = null;

  private lastSeenLiveTrackKey: string | null = null;
  private activeLiveTrackKey: string | null = null;
  private lastLiveBroadcastNote: BroadcastNote | null = null;
  private pendingLiveNoteForContext: BroadcastNote | null = null;
  private recentPlayedCategories: FactCategory[] = [];
  private liveSequenceId = 0;
  private inFlightPrepares = new Map<string, Promise<BroadcastNote | null>>();
  private activeLiveAbort: AbortController | null = null;
  private hasReceivedFirstLiveTrack = false;
  private trackEnteredAtMs = 0;
  private recentSkipTimestamps: number[] = [];
  private pollInFlight = false;
  private queuePollInFlight = false;
  private pollTick = 0;
  private consecutiveBridgeErrors = 0;
  private preDuckedForKey: string | null = null;
  private lastSeenBridgeError: string | null = null;
  private lastSpotifyPollAtMs = 0;
  private emitCount = 0;

  constructor(deps: {
    db: SidebandDB;
    spotify: SpotifyBridge;
    queueClient: SpotifyQueueClient;
    pipeline: ResearchPipeline;
    tts: TtsService;
    timing?: RadioEngineTimingOptions;
  }) {
    this.db = deps.db;
    this.spotify = deps.spotify;
    this.queueClient = deps.queueClient;
    this.pipeline = deps.pipeline;
    this.tts = deps.tts;
    this.timing = { ...DEFAULT_TIMING, ...(deps.timing ?? {}) };

    // Only load real user history (never fake demo seeds)
    this.currentNote = this.db.getLatestBroadcast(false);
  }

  subscribe(listener: (snapshot: RadioSnapshot) => void): () => void {
    this.listeners.add(listener);
    listener(this.getEventSnapshot());
    return () => {
      this.listeners.delete(listener);
    };
  }

  emit(): void {
    this.emitCount++;
    if (this.stopped || this.listeners.size === 0) return;
    const snap = this.getEventSnapshot();
    for (const listener of this.listeners) {
      listener(snap);
    }
  }

  private buildSnapshot(includeRecentNotes: boolean): RadioSnapshot {
    const settings = this.db.getSettings();
    const recentNotes = includeRecentNotes
      ? this.db.listRecentBroadcasts(20, false)
      : [];
    const activeTrackKey =
      this.researchProgress?.trackKey ?? this.currentNote?.trackKey;
    const chatMessages = activeTrackKey
      ? this.db.getChatMessages(activeTrackKey, 30)
      : [];

    return {
      spotify: this.spotifyState,
      currentNote: this.currentNote,
      upNext: this.upNext,
      recentNotes,
      chatMessages,
      ducking: this.spotify.getDuckingStatus(),
      tts: this.tts.getStatus(),
      settings,
      researchProgress: this.researchProgress,
      lastError: this.lastError ?? this.spotify.getLastBridgeError(),
    };
  }

  /** Slim snapshot for high-frequency SSE events (UI never reads recentNotes). */
  getEventSnapshot(): RadioSnapshot {
    return this.buildSnapshot(false);
  }

  getSnapshot(): RadioSnapshot {
    return this.buildSnapshot(true);
  }

  start(): void {
    if (this.pollTimer) return;
    this.stopped = false;
    this.spotify.setPlaybackHintHandler?.(() => {
      if (!this.stopped) void this.pollSpotifyOnce();
    });
    void this.pollSpotifyOnce();

    this.pollTimer = setInterval(() => {
      void this.pollSpotifyOnce();
    }, 500);

    this.queueTimer = setInterval(() => {
      void this.pollQueueOnce();
    }, 12_000);
  }

  private cancelPendingLiveTimersAndAborts(): void {
    if (this.liveSettleTimer) {
      clearTimeout(this.liveSettleTimer);
      this.liveSettleTimer = null;
    }
    if (this.liveSettleCancel) {
      const cancel = this.liveSettleCancel;
      this.liveSettleCancel = null;
      cancel();
    }
    if (this.queueRefreshTimer) {
      clearTimeout(this.queueRefreshTimer);
      this.queueRefreshTimer = null;
    }
    if (this.activeLiveAbort) {
      this.activeLiveAbort.abort();
      this.activeLiveAbort = null;
    }
  }

  private scheduleQueueRefresh(delayMs: number): void {
    if (this.stopped) return;
    if (this.queueRefreshTimer) {
      clearTimeout(this.queueRefreshTimer);
      this.queueRefreshTimer = null;
    }
    if (delayMs <= 0) {
      void this.pollQueueOnce();
      return;
    }
    this.queueRefreshTimer = setTimeout(() => {
      this.queueRefreshTimer = null;
      if (!this.stopped) {
        void this.pollQueueOnce();
      }
    }, delayMs);
  }

  stop(): void {
    this.stopped = true;
    this.cancelPendingLiveTimersAndAborts();
    if (this.pollTimer) clearInterval(this.pollTimer);
    if (this.queueTimer) clearInterval(this.queueTimer);
    this.pollTimer = null;
    this.queueTimer = null;
    this.spotify.setPlaybackHintHandler?.(undefined);
    this.spotify.dispose?.();
  }

  selectNoteById(id: string): BroadcastNote | null {
    const found = this.db.getBroadcastById(id);
    if (!found) return null;
    // Invalidate in-flight live research UI takeover while user intentionally views history
    this.liveSequenceId++;
    this.cancelPendingLiveTimersAndAborts();
    this.currentNote = found;
    this.researchProgress = null;
    this.lastError = null;
    this.emit();
    return found;
  }

  returnToLiveTrack(): BroadcastNote | null {
    const liveTrack = this.spotifyState.track;
    if (!liveTrack) return this.currentNote;
    this.liveSequenceId++;
    const key = makeTrackKey(liveTrack.artist, liveTrack.name);
    const existing = this.db.getLatestBroadcastForTrack(key);
    if (existing) {
      this.currentNote = existing;
      this.researchProgress = null;
      this.lastError = null;
      this.emit();
      return existing;
    }
    void this.handleLiveTrackChange(liveTrack, false);
    return null;
  }

  onSpotifyDisconnected(): void {
    this.upNext = null;
    this.preDuckedForKey = null;
    this.emit();
  }

  onAuthUpdated(): void {
    this.emit();
    void this.pollQueueOnce();
    const liveTrack = this.spotifyState.track;
    if (!liveTrack) return;
    const key = makeTrackKey(liveTrack.artist, liveTrack.name);
    const existing = this.db.getLatestBroadcastForTrack(key);
    if (!existing || existing.sourceMode === "minimal_id") {
      void this.handleLiveTrackChange(liveTrack, true);
    }
  }

  private shouldSpeakOnAutoTrack(tier: string): boolean {
    // Speak whenever we found a real verified story (Tier A or B); stay quiet on empty Tier C/D.
    return tier === "A" || tier === "B";
  }

  private async pollSpotifyOnce(): Promise<void> {
    if (this.stopped || this.pollInFlight) return;
    this.pollInFlight = true;
    try {
      this.pollTick++;

      const live = await this.spotify.getState();
      if (this.stopped) return;

      // Never treat a single transient AppleScript timeout as user pressing pause
      if (live.transientError) {
        this.consecutiveBridgeErrors++;
        if (this.consecutiveBridgeErrors < 3) {
          return;
        }
      } else {
        this.consecutiveBridgeErrors = 0;
        this.lastSpotifyPollAtMs = Date.now();
      }

      const prevPlayerState = this.spotifyState.playerState;
      const currBridgeError = this.spotify.getLastBridgeError();
      const bridgeErrorChanged = currBridgeError !== this.lastSeenBridgeError;
      this.lastSeenBridgeError = currBridgeError;
      // Do NOT broadcast SSE on mere positionSec changes (UI shows no progress bar)
      const changed =
        live.running !== this.spotifyState.running ||
        live.playerState !== this.spotifyState.playerState ||
        live.track?.id !== this.spotifyState.track?.id ||
        bridgeErrorChanged;

      this.spotifyState = live;

      // Scene C: If user pauses Spotify while DJ is speaking or pre-ducked, stop & restore volume
      if (
        prevPlayerState === "playing" &&
        live.playerState !== "playing" &&
        this.spotify.isDuckedOrActive()
      ) {
        this.preDuckedForKey = null;
        await this.spotify.stopPlayback();
      }

      // Pressing play on a song from its start is the same moment as a new song starting,
      // e.g. opening the app with Spotify paused: the story was prepared while paused, so read it now.
      if (
        prevPlayerState !== "playing" &&
        live.playerState === "playing" &&
        live.track &&
        live.positionSec < 1.5 &&
        makeTrackKey(live.track.artist, live.track.name) === this.lastSeenLiveTrackKey &&
        this.currentNote?.trackKey === this.lastSeenLiveTrackKey &&
        !this.researchProgress
      ) {
        this.maybeAutoSpeak(this.currentNote, this.db.getSettings());
      }

      if (live.running && live.track) {
        const trackKey = makeTrackKey(live.track.artist, live.track.name);
        if (trackKey !== this.lastSeenLiveTrackKey) {
          const now = Date.now();
          const isBootTrack = !this.hasReceivedFirstLiveTrack;
          this.hasReceivedFirstLiveTrack = true;

          // Promote the previous song to segue context ONLY if the listener stayed on it long enough
          const prevTrackDwellMs =
            this.trackEnteredAtMs > 0 ? now - this.trackEnteredAtMs : 0;
          if (
            this.pendingLiveNoteForContext &&
            prevTrackDwellMs >= this.timing.contextDwellMs
          ) {
            this.recordLiveNote(this.pendingLiveNoteForContext);
          }
          this.pendingLiveNoteForContext = null;

          if (!isBootTrack) {
            this.recentSkipTimestamps.push(now);
            this.recentSkipTimestamps = this.recentSkipTimestamps.filter(
              (ts) => now - ts <= this.timing.rapidWindowMs
            );
          }
          const isRapidSkipping = this.recentSkipTimestamps.length >= 2;

          this.lastSeenLiveTrackKey = trackKey;
          this.activeLiveTrackKey = trackKey;
          this.trackEnteredAtMs = now;
          this.preDuckedForKey = null;

          void this.handleLiveTrackChange(live.track, false, {
            isBootTrack,
            isRapidSkipping,
            prevTrackDwellMs: isBootTrack ? undefined : prevTrackDwellMs,
          });
        } else {
          // If the listener has dwelled on the current live track long enough, promote it early
          // so Lookahead for the upcoming song has real verified previous-track context!
          if (
            this.pendingLiveNoteForContext &&
            this.pendingLiveNoteForContext.trackKey === trackKey &&
            this.lastLiveBroadcastNote?.id !== this.pendingLiveNoteForContext.id &&
            Date.now() - this.trackEnteredAtMs >= this.timing.contextDwellMs
          ) {
            this.recordLiveNote(this.pendingLiveNoteForContext);
          }

          if (
            live.playerState === "playing" &&
            this.upNext?.status === "ready" &&
            live.track.durationSec > 15 &&
            !this.spotify.isDuckedOrActive()
          ) {
            // Natural end-of-track pre-duck so the next song starts already lowered. 1.6s covers the
            // 0.5s poll interval plus the duck ramp, so the dip finishes before the track changes.
            const remainingSec = live.track.durationSec - live.positionSec;
            const upNextKey = makeTrackKey(this.upNext.track.artist, this.upNext.track.name);
            if (remainingSec > 0.1 && remainingSec <= 1.6 && this.preDuckedForKey !== upNextKey) {
              const settings = this.db.getSettings();
              const nextNote = this.db.getLatestBroadcastForTrack(upNextKey);
              if (
                nextNote &&
                this.shouldSpeakOnAutoTrack(nextNote.tier) &&
                this.resolveAudioFilePath(nextNote.audioUrl)
              ) {
                this.preDuckedForKey = upNextKey;
                void this.spotify.preDuckForNextTrack({
                  duckingEnabled: settings.duckingEnabled,
                  duckingRatio: settings.duckingRatio,
                  duckDownMs: settings.duckDownMs,
                  knownState: this.spotifyState,
                  knownStateAtMs: this.lastSpotifyPollAtMs,
                });
              }
            }
          }
        }
      }

      if (changed) {
        this.emit();
      }
    } finally {
      this.pollInFlight = false;
    }
  }

  /**
   * Lookahead Engine: reads Spotify's upcoming queue (`GET /me/player/queue`)
   * and pre-researches + pre-synthesizes the next track 2-3 minutes ahead of time
   * so switching tracks has 0ms wait and natural segues.
   */
  private recordLiveNote(note: BroadcastNote): void {
    this.lastLiveBroadcastNote = note;
    const primaryCat = note.verifiedFacts[0]?.category;
    if (primaryCat) {
      this.recentPlayedCategories = [
        primaryCat,
        ...this.recentPlayedCategories.filter((c) => c !== primaryCat),
      ].slice(0, 3);
    }
  }

  private getExpectedSegueLabel(previousNote: BroadcastNote | null): string | null {
    if (!previousNote) return null;
    return `${previousNote.track.artist} — ${normalizeTrackTitle(previousNote.track.name)}`;
  }

  private isAudioReadyForVoice(note: BroadcastNote, settings: AppSettings): boolean {
    if (!this.resolveAudioFilePath(note.audioUrl)) return false;
    if (note.voiceId !== settings.voiceId) return false;
    if (
      note.voiceSpeed !== undefined &&
      Math.abs(note.voiceSpeed - settings.voiceSpeed) > 0.01
    ) {
      return false;
    }
    return true;
  }

  async pollQueueOnce(): Promise<void> {
    if (this.stopped || this.queuePollInFlight) return;
    this.queuePollInFlight = true;
    try {
      const settings = this.db.getSettings();
      if (!settings.spotifyQueueConnected) {
        if (this.upNext !== null) {
          this.upNext = null;
          this.emit();
        }
        return;
      }

      const queue = await this.queueClient.fetchUpcomingQueue(4);
      if (this.stopped) return;

      const nextTrack = queue.find(
        (t) => makeTrackKey(t.artist, t.name) !== this.activeLiveTrackKey
      );

      if (!nextTrack) {
        if (this.upNext !== null) {
          this.upNext = null;
          this.emit();
        }
        return;
      }

      const key = makeTrackKey(nextTrack.artist, nextTrack.name);
      const existing = this.db.getLatestBroadcastForTrack(key);
      const hasAuth = settings.openaiAuthMode !== "none";
      const needsUpgrade =
        (existing?.sourceMode === "minimal_id" ||
          isLegacyBrokenTierC(existing)) &&
        hasAuth;

      // Only segue from the actual live playing track (never a History note or N-2)
      const livePrevNote =
        this.lastLiveBroadcastNote &&
        this.lastLiveBroadcastNote.trackKey === this.activeLiveTrackKey
          ? this.lastLiveBroadcastNote
          : null;
      const expectedSegue = this.getExpectedSegueLabel(livePrevNote);
      const hasStaleSegue = Boolean(
        existing?.segueFrom && existing.segueFrom !== expectedSegue
      );

      const isAlreadyReady =
        Boolean(existing) &&
        !needsUpgrade &&
        !hasStaleSegue &&
        (existing!.tier === "C" || this.isAudioReadyForVoice(existing!, settings));

      if (isAlreadyReady) {
        if (this.upNext?.track.id !== nextTrack.id || this.upNext.status !== "ready") {
          this.upNext = { track: nextTrack, status: "ready" };
          this.emit();
        }
        return;
      }

      if (this.inFlightPrepares.has(key)) {
        if (this.upNext?.track.id !== nextTrack.id || this.upNext.status !== "preloading") {
          this.upNext = { track: nextTrack, status: "preloading" };
          this.emit();
        }
        return;
      }

      this.upNext = { track: nextTrack, status: "preloading" };
      this.emit();

      const task = (async (): Promise<BroadcastNote | null> => {
        let note: BroadcastNote;
        // If we already have a valid note and only lack audio for current voice, synthesize only!
        if (existing && !needsUpgrade && !hasStaleSegue) {
          note = existing;
        } else {
          note = await this.pipeline.prepareBroadcastForTrack({
            track: nextTrack,
            previousNote: livePrevNote,
            recentCategories: this.recentPlayedCategories,
            voiceId: settings.voiceId,
            voiceSpeed: settings.voiceSpeed,
            forceRefresh: needsUpgrade,
            mode: "lookahead",
          });
        }

        // Skip synthesizing voice audio for silent Tier C minimal notes
        if (this.shouldSpeakOnAutoTrack(note.tier) && !this.isAudioReadyForVoice(note, settings)) {
          const synth = await this.tts.synthesize(
            note.script,
            settings.voiceId,
            settings.voiceSpeed
          );
          if (synth) {
            note = {
              ...note,
              voiceId: settings.voiceId,
              voiceSpeed: settings.voiceSpeed,
              audioUrl: synth.audioUrl,
              audioDurationSec: synth.durationSec,
            };
            this.db.saveBroadcast(note);
          }
        }
        return note;
      })();

      this.inFlightPrepares.set(key, task);

      try {
        const note = await task;
        const hasAudioOrSilent =
          Boolean(note) &&
          (!this.shouldSpeakOnAutoTrack(note!.tier) ||
            this.isAudioReadyForVoice(note!, settings));
        if (
          !this.stopped &&
          this.upNext &&
          makeTrackKey(this.upNext.track.artist, this.upNext.track.name) === key
        ) {
          this.upNext = {
            track: nextTrack,
            status: hasAudioOrSilent ? "ready" : "queued",
          };
          this.emit();
        }
      } catch {
        if (
          !this.stopped &&
          this.upNext &&
          makeTrackKey(this.upNext.track.artist, this.upNext.track.name) === key
        ) {
          this.upNext = { track: nextTrack, status: "queued" };
          this.emit();
        }
      } finally {
        this.inFlightPrepares.delete(key);
      }
    } catch (err) {
      console.error("[sideband] pollQueueOnce error:", err);
    } finally {
      this.queuePollInFlight = false;
    }
  }

  private async handleLiveTrackChange(
    track: SpotifyTrack,
    forceUpgrade: boolean,
    meta?: {
      isBootTrack?: boolean;
      isRapidSkipping?: boolean;
      prevTrackDwellMs?: number;
    }
  ): Promise<void> {
    const mySeq = ++this.liveSequenceId;
    this.cancelPendingLiveTimersAndAborts();

    const trackKey = makeTrackKey(track.artist, track.name);
    const settings = this.db.getSettings();
    const skippedPrevQuickly =
      meta?.prevTrackDwellMs !== undefined &&
      meta.prevTrackDwellMs < this.timing.contextDwellMs;
    const prevLiveNote =
      !skippedPrevQuickly &&
      this.lastLiveBroadcastNote &&
      this.lastLiveBroadcastNote.trackKey !== trackKey
        ? this.lastLiveBroadcastNote
        : null;

    const isMidSongBoot = Boolean(
      meta?.isBootTrack &&
        !forceUpgrade &&
        this.spotifyState.positionSec >= this.timing.midSongBootSec
    );

    try {
      // If queue lookahead is ALREADY finishing this exact track (e.g. synthesizing MP3), join it immediately (0ms debounce)!
      const inFlight = !forceUpgrade ? this.inFlightPrepares.get(trackKey) : undefined;
      if (inFlight) {
        if (this.spotify.isDuckedOrActive()) {
          await this.spotify.stopPlayback();
        }
        this.researchProgress = {
          trackKey,
          track,
          phase: "searching",
          startedAt: new Date().toISOString(),
        };
        this.lastError = null;
        this.emit();
        const note = await inFlight.catch(() => null);
        if (mySeq !== this.liveSequenceId || this.stopped) return;
        this.researchProgress = null;
        if (note) {
          this.currentNote = note;
          this.pendingLiveNoteForContext = note;
          // Lookahead hadn't finished when the song started, so the story lands mid-song:
          // show it on the card (Hear) instead of interrupting the verse.
          this.emit();
          this.scheduleQueueRefresh(1_000);
          return;
        }
      }

      const cached = this.db.getLatestBroadcastForTrack(trackKey);
      const hasAuth = settings.openaiAuthMode !== "none";
      const expectedSegue = this.getExpectedSegueLabel(prevLiveNote);
      const hasStaleSegue = Boolean(
        cached?.segueFrom && cached.segueFrom !== expectedSegue && hasAuth
      );
      const isTemporaryNote =
        cached?.sourceMode === "minimal_id" ||
        isLegacyBrokenTierC(cached);
      const needsFreshResearch =
        forceUpgrade ||
        !cached ||
        (isTemporaryNote && hasAuth) ||
        hasStaleSegue;

      const dur = this.spotifyState.track?.durationSec || cached?.track.durationSec || 240;
      const pos = this.spotifyState.positionSec;
      const withinPreloadedWindow = !(dur > 30 && pos > dur * 0.72);

      const willSpeakImmediately =
        !isMidSongBoot &&
        !needsFreshResearch &&
        Boolean(cached) &&
        this.spotifyState.playerState === "playing" &&
        withinPreloadedWindow &&
        this.shouldSpeakOnAutoTrack(cached!.tier) &&
        this.isAudioReadyForVoice(cached!, settings);

      if (this.spotify.isDuckedOrActive()) {
        if (willSpeakImmediately) {
          this.spotify.interruptVoiceKeepDuck();
        } else {
          await this.spotify.stopPlayback();
        }
      }

      // Scene A: Preloaded or cached full track -> 0ms debounce & seamless handoff right over the opening intro!
      if (!needsFreshResearch && cached) {
        let readyNote = cached;
        if (
          !isMidSongBoot &&
          this.shouldSpeakOnAutoTrack(readyNote.tier) &&
          !this.isAudioReadyForVoice(readyNote, settings)
        ) {
          const synthAbort = new AbortController();
          this.activeLiveAbort = synthAbort;
          this.researchProgress = {
            trackKey,
            track,
            phase: "voicing",
            startedAt: new Date().toISOString(),
          };
          this.emit();
          try {
            const synth = await this.tts.synthesize(
              readyNote.script,
              settings.voiceId,
              settings.voiceSpeed,
              synthAbort.signal
            );
            if (synth && !synthAbort.signal.aborted) {
              readyNote = {
                ...readyNote,
                voiceId: settings.voiceId,
                voiceSpeed: settings.voiceSpeed,
                audioUrl: synth.audioUrl,
                audioDurationSec: synth.durationSec,
              };
              this.db.saveBroadcast(readyNote);
            }
          } catch (ttsErr) {
            if (!isAbortError(ttsErr)) {
              console.error("[sideband] Scene A TTS synthesis failed:", ttsErr);
            }
          }
        }

        if (mySeq !== this.liveSequenceId || this.stopped) {
          if (this.spotify.isDuckedOrActive() && willSpeakImmediately) {
            await this.spotify.stopPlayback();
          }
          return;
        }
        this.researchProgress = null;
        this.lastError = null;
        this.currentNote = readyNote;
        this.pendingLiveNoteForContext = readyNote;
        this.emit();
        if (!isMidSongBoot) {
          this.maybeAutoSpeak(readyNote, settings);
        }
        this.scheduleQueueRefresh(1_000);
        return;
      }

      // Scene B: Uncached / cold track -> optimistically update card to the new track right away
      this.researchProgress = {
        trackKey,
        track,
        phase: "searching",
        startedAt: new Date().toISOString(),
      };
      this.lastError = null;
      this.emit();

      // A prepared story whose segue only needs a quick rewrite still counts as ready at the
      // start of the song. Anything that needs real research arrives mid-song, so it stays on
      // the card (Hear) instead of interrupting the verse.
      const onlyStaleSegue =
        Boolean(cached) && !isTemporaryNote && hasStaleSegue && !forceUpgrade;

      // Asymmetric Debounce: wait briefly so rapid track-skipping fires ZERO wasted LLM/TTS/Queue requests
      const settleMs =
        forceUpgrade || isMidSongBoot
          ? 0
          : meta?.isRapidSkipping
            ? this.timing.rapidSettleDelayMs
            : this.timing.settleDelayMs;

      if (settleMs > 0) {
        const settled = await new Promise<boolean>((resolve) => {
          this.liveSettleCancel = () => resolve(false);
          this.liveSettleTimer = setTimeout(() => {
            this.liveSettleTimer = null;
            this.liveSettleCancel = null;
            resolve(true);
          }, settleMs);
        });
        if (!settled || mySeq !== this.liveSequenceId || this.stopped) return;
      }

      const controller = new AbortController();
      this.activeLiveAbort = controller;

      // Schedule upcoming queue refresh once the listener has settled on this track
      this.scheduleQueueRefresh(
        meta?.isBootTrack || isMidSongBoot ? 500 : this.timing.queueDelayMs
      );

      // Research path (stale-segue rewrite, uncached track, mid-song boot card or manual refresh)
      const note = await this.ensurePreparedNote(
        track,
        settings.voiceId,
        settings.voiceSpeed,
        forceUpgrade || (isTemporaryNote && hasAuth),
        mySeq,
        prevLiveNote,
        controller.signal
      );

      if (mySeq !== this.liveSequenceId || controller.signal.aborted || this.stopped) return;
      if (note) {
        this.pendingLiveNoteForContext = note;
        if (!isMidSongBoot && onlyStaleSegue) {
          this.maybeAutoSpeak(note, settings);
        }
      }
    } catch (err) {
      if (isAbortError(err)) return;
      console.error("[sideband] handleLiveTrackChange error:", err);
      if (mySeq === this.liveSequenceId && !this.stopped) {
        this.researchProgress = null;
        this.lastError = toUserFriendlyError(err);
        this.emit();
      }
      if (this.spotify.isDuckedOrActive()) {
        await this.spotify.stopPlayback().catch(() => {});
      }
    }
  }

  private maybeAutoSpeak(note: BroadcastNote, settings: AppSettings): void {
    const restoreIfDucked = () => {
      if (this.spotify.isDuckedOrActive()) {
        void this.spotify.stopPlayback();
      }
    };

    if (this.spotifyState.playerState !== "playing") {
      restoreIfDucked();
      return;
    }
    if (this.activeLiveTrackKey !== note.trackKey) {
      restoreIfDucked();
      return;
    }

    const dur = this.spotifyState.track?.durationSec || note.track.durationSec || 240;
    const pos = this.spotifyState.positionSec;
    if (dur > 30 && pos > dur * 0.72) {
      restoreIfDucked();
      return;
    }

    if (this.shouldSpeakOnAutoTrack(note.tier)) {
      void this.playNoteOverMac(note, settings);
    } else {
      restoreIfDucked();
    }
  }

  async ensurePreparedNote(
    track: SpotifyTrack,
    voiceId: VoiceId,
    voiceSpeed: number,
    forceRefresh = false,
    expectedSeq?: number,
    previousNote?: BroadcastNote | null,
    signal?: AbortSignal
  ): Promise<BroadcastNote | null> {
    const trackKey = makeTrackKey(track.artist, track.name);
    const settings = this.db.getSettings();
    const hasAuth = settings.openaiAuthMode !== "none";

    if (expectedSeq === undefined || expectedSeq === this.liveSequenceId) {
      const alreadySearching =
        this.researchProgress?.trackKey === trackKey &&
        this.researchProgress.phase === "searching" &&
        this.lastError === null;
      if (!alreadySearching) {
        this.researchProgress = {
          trackKey,
          track,
          phase: "searching",
          startedAt: new Date().toISOString(),
        };
        this.lastError = null;
        this.emit();
      }
    }

    const runPrepare = async (): Promise<BroadcastNote | null> => {
      if (signal?.aborted) return null;
      const cached = forceRefresh ? null : this.db.getLatestBroadcastForTrack(trackKey);
      const shouldUpgradeMinimal =
        cached &&
        (cached.sourceMode === "minimal_id" ||
          isLegacyBrokenTierC(cached)) &&
        hasAuth;
      const prevForSegue =
        previousNote !== undefined
          ? previousNote
          : this.lastLiveBroadcastNote && this.lastLiveBroadcastNote.trackKey !== trackKey
            ? this.lastLiveBroadcastNote
            : null;
      const expectedSegue = this.getExpectedSegueLabel(prevForSegue);
      const hasStaleSegue = Boolean(
        cached?.segueFrom && cached.segueFrom !== expectedSegue && hasAuth
      );

      let note = shouldUpgradeMinimal || hasStaleSegue ? null : cached;
      if (!note) {
        note = await this.pipeline.prepareBroadcastForTrack({
          track,
          previousNote: prevForSegue,
          recentCategories: this.recentPlayedCategories,
          voiceId,
          voiceSpeed,
          forceRefresh: forceRefresh || Boolean(shouldUpgradeMinimal),
          mode: "live",
          signal,
        });
      }

      if (signal?.aborted) return null;

      // Skip TTS synthesis for silent Tier C notes on auto/cold path (synthesized on-demand on Listen)
      if (
        this.shouldSpeakOnAutoTrack(note.tier) &&
        (!this.resolveAudioFilePath(note.audioUrl) || note.voiceId !== voiceId)
      ) {
        if (expectedSeq === undefined || expectedSeq === this.liveSequenceId) {
          this.researchProgress = {
            trackKey,
            track: note.track,
            phase: "voicing",
            startedAt: this.researchProgress?.startedAt ?? new Date().toISOString(),
          };
          this.emit();
        }
        const synth = await this.tts.synthesize(note.script, voiceId, voiceSpeed, signal);
        if (synth && !signal?.aborted) {
          note = {
            ...note,
            voiceId,
            voiceSpeed,
            audioUrl: synth.audioUrl,
            audioDurationSec: synth.durationSec,
          };
          this.db.saveBroadcast(note);
        }
      }

      return signal?.aborted ? null : note;
    };

    try {
      const task = runPrepare();
      this.inFlightPrepares.set(trackKey, task);
      const note = await task;

      if (
        note &&
        !signal?.aborted &&
        (expectedSeq === undefined || expectedSeq === this.liveSequenceId)
      ) {
        this.currentNote = note;
      }
      return note;
    } catch (err) {
      if (isAbortError(err)) return null;
      console.error("[sideband] ensurePreparedNote error:", err);
      if (expectedSeq === undefined || expectedSeq === this.liveSequenceId) {
        this.lastError = toUserFriendlyError(err);
      }
      return null;
    } finally {
      this.inFlightPrepares.delete(trackKey);
      if (expectedSeq === undefined || expectedSeq === this.liveSequenceId) {
        this.researchProgress = null;
        this.emit();
      }
    }
  }

  async refreshCurrentTrack(): Promise<BroadcastNote | null> {
    const settings = this.db.getSettings();
    const targetTrack = this.spotifyState.track ?? this.currentNote?.track;
    if (!targetTrack) return null;

    const mySeq = ++this.liveSequenceId;
    return await this.ensurePreparedNote(
      targetTrack,
      settings.voiceId,
      settings.voiceSpeed,
      true,
      mySeq
    );
  }

  async triggerTellMeNow(): Promise<BroadcastNote | null> {
    const settings = this.db.getSettings();
    const targetTrack = this.spotifyState.track ?? this.currentNote?.track;
    if (!targetTrack) return null;

    const key = makeTrackKey(targetTrack.artist, targetTrack.name);
    const existing = this.db.getLatestBroadcastForTrack(key);
    const needsFresh =
      !existing ||
      existing.sourceMode === "minimal_id" ||
      existing.verifiedFacts.length === 0;

    const mySeq = ++this.liveSequenceId;
    const note = await this.ensurePreparedNote(
      targetTrack,
      settings.voiceId,
      settings.voiceSpeed,
      needsFresh,
      mySeq
    );
    if (!note || mySeq !== this.liveSequenceId) return null;

    await this.playNoteOverMac(note, settings);
    return note;
  }

  async resynthesizeCurrentNote(
    voiceId: VoiceId,
    speed: number
  ): Promise<BroadcastNote | null> {
    const targetNote = this.currentNote;
    if (!targetNote) return null;
    try {
      const synth = await this.tts.synthesize(targetNote.script, voiceId, speed);
      if (!synth) {
        this.lastError = "Connect Fish Audio in Settings to hear the stories.";
        this.emit();
        return this.currentNote;
      }
      const updated: BroadcastNote = {
        ...targetNote,
        voiceId,
        audioUrl: synth.audioUrl,
        audioDurationSec: synth.durationSec,
      };
      this.db.saveBroadcast(updated);
      if (this.currentNote?.id === targetNote.id) {
        this.currentNote = updated;
        this.lastError = null;
        this.emit();
      }
      return updated;
    } catch (err) {
      console.error("[sideband] resynthesizeCurrentNote error:", err);
      if (this.currentNote?.id === targetNote.id) {
        this.lastError = toUserFriendlyError(err);
        this.emit();
      }
      return this.currentNote;
    }
  }

  resolveAudioFilePath(audioUrl?: string): string | null {
    if (!audioUrl) return null;
    const filename = decodeURIComponent(audioUrl.replace(/^\/audio\//, ""));
    const full = path.join(this.tts.getAudioDir(), filename);
    return existsSync(full) ? full : null;
  }

  /**
   * Gives the note audio in the current voice. Audio made with an older voice is
   * re-synthesized. A second request for the same note joins the first instead of
   * paying for the same synthesis twice.
   */
  private ensureNoteAudio(note: BroadcastNote, cfg: AppSettings): Promise<BroadcastNote | null> {
    if (note.voiceId === cfg.voiceId && this.resolveAudioFilePath(note.audioUrl)) {
      return Promise.resolve(note);
    }
    const pending = this.audioInFlight.get(note.id);
    if (pending) return pending;
    const job = (async () => {
      const synth = await this.tts.synthesize(note.script, cfg.voiceId, cfg.voiceSpeed);
      if (!synth) return null;
      const updated: BroadcastNote = {
        ...note,
        voiceId: cfg.voiceId,
        audioUrl: synth.audioUrl,
        audioDurationSec: synth.durationSec,
      };
      this.db.saveBroadcast(updated);
      if (this.currentNote?.id === note.id) {
        this.currentNote = updated;
        this.emit();
      }
      return updated;
    })().finally(() => this.audioInFlight.delete(note.id));
    this.audioInFlight.set(note.id, job);
    return job;
  }

  async playNoteOverMac(note: BroadcastNote, settings?: AppSettings): Promise<void> {
    const cfg = settings ?? this.db.getSettings();
    const targetNote = note;

    try {
      const ready = await this.ensureNoteAudio(targetNote, cfg);
      const audioPath = ready ? this.resolveAudioFilePath(ready.audioUrl) : null;
      const durationSec = ready?.audioDurationSec;

      if (!audioPath) {
        if (this.spotify.isDuckedOrActive()) {
          await this.spotify.stopPlayback().catch(() => {});
        }
        this.lastError = "Connect Fish Audio in Settings to hear the stories.";
        this.emit();
        return;
      }

      if (this.lastError !== null) {
        this.lastError = null;
        this.emit();
      }
      await this.spotify.broadcastOverSpotify(audioPath, {
        duckingEnabled: cfg.duckingEnabled,
        duckingRatio: cfg.duckingRatio,
        duckDownMs: cfg.duckDownMs,
        duckUpMs: cfg.duckUpMs,
        noteId: targetNote.id,
        durationSec,
        knownState: this.spotifyState,
        knownStateAtMs: this.lastSpotifyPollAtMs,
      });
    } catch (err) {
      console.error("[sideband] playNoteOverMac error:", err);
      if (this.spotify.isDuckedOrActive()) {
        await this.spotify.stopPlayback().catch(() => {});
      }
      this.lastError = toUserFriendlyError(err);
      this.emit();
    }
  }

  async stopBroadcast(): Promise<void> {
    const before = this.emitCount;
    await this.spotify.stopPlayback();
    if (this.emitCount === before) {
      this.emit();
    }
  }
}
