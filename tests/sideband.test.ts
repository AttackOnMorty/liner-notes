import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ChatGptAuth } from "../server/chatgpt-auth.js";
import { makeTrackKey, normalizeTrackTitle, SidebandDB } from "../server/db.js";
import {
  escapeHtml,
  getAllowedCorsOrigin,
  isAllowedHost,
  renderOAuthResultPage,
  toUserFriendlyError,
} from "../server/index.js";
import { RadioEngine } from "../server/radio-engine.js";
import {
  buildMinimalIdNote,
  calibrateHighlightPhrase,
  callOpenAiResponses,
  capScriptLength,
  countWords,
  MAX_SCRIPT_WORDS,
  extractJsonBlock,
  normalizeUrlKey,
  pickAccentPalette,
  sanitizeDisplayScript,
} from "../server/research-pipeline.js";
import { seedVerifiedShowcase } from "../server/seed-data.js";
import { normalizeForSpeech } from "../server/tts-service.js";
import type { BroadcastNote, SpotifyState, SpotifyTrack } from "../shared/types.js";

const tempDirs: string[] = [];

function createTempDir(): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), "sideband-test-"));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

describe("Sideband SQLite persistence", () => {
  it("persists settings, default voice, and OAuth tokens", () => {
    const dir = createTempDir();
    const db = new SidebandDB(path.join(dir, "sideband.sqlite"));

    const initial = db.getSettings();
    expect(initial.voiceId).toBe("fish_adrian");
    expect(initial.duckingRatio).toBe(0.65);

    const updated = db.updateSettings({
      voiceId: "fish_adrian",
      duckingRatio: 1.0,
      spotifyClientId: "test-spotify-client-id",
    });
    expect(updated.voiceId).toBe("fish_adrian");

    // A voice that no longer exists (e.g. a removed Kokoro voice) falls back to the default voice and its speed.
    db.setSetting(
      "app_settings",
      JSON.stringify({ ...JSON.parse(db.getSetting("app_settings")!), voiceId: "af_nicole", voiceSpeed: 0.93 })
    );
    expect(db.getSettings().voiceId).toBe("fish_adrian");
    expect(db.getSettings().voiceSpeed).toBe(1);
    expect(db.getSettings().hasFishApiKey).toBe(false);
    db.setFishApiKey("fish-test-key");
    expect(db.getSettings().hasFishApiKey).toBe(true);
    db.setFishApiKey(null);
    expect(db.getSettings().hasFishApiKey).toBe(false);
    expect(updated.duckingRatio).toBe(1.0);
    expect(updated.spotifyClientId).toBe("test-spotify-client-id");

    db.saveOAuthToken({
      provider: "chatgpt",
      accessToken: "test-access-token",
      refreshToken: "test-refresh-token",
      email: "listener@example.com",
      updatedAt: new Date().toISOString(),
    });
    const afterAuth = db.getSettings();
    expect(afterAuth.chatGptSignedIn).toBe(true);
    expect(afterAuth.openaiAuthMode).toBe("chatgpt_oauth");
    expect(afterAuth.chatGptEmail).toBe("listener@example.com");

    db.close();
  });

  it("keeps real listening history separate from seeded test fixtures", () => {
    const dir = createTempDir();
    const db = new SidebandDB(path.join(dir, "sideband.sqlite"));
    const seeded = seedVerifiedShowcase(
      db,
      path.join(dir, "audio"),
      path.join(dir, "no-auditions")
    );

    expect(seeded).toHaveLength(4);
    expect(db.listRecentBroadcasts(10, false)).toHaveLength(0);
    expect(db.listRecentBroadcasts(10, true)).toHaveLength(4);

    const burialKey = makeTrackKey("Burial", "Archangel");
    const factSheet = db.getFactSheet(burialKey);
    expect(factSheet?.facts.length).toBeGreaterThanOrEqual(2);
    expect(factSheet?.facts.every((f) => f.confidence === "high")).toBe(true);

    for (const note of seeded) {
      expect(note.script.includes("!")).toBe(false);
    }

    db.addChatMessage({
      id: "msg-1",
      trackKey: burialKey,
      role: "user",
      content: "What software did Burial use?",
      createdAt: new Date().toISOString(),
    });
    expect(db.getChatMessages(burialKey)).toHaveLength(1);
    db.close();
  });
});

describe("Sign in with ChatGPT OAuth 2.0 + PKCE", () => {
  it("builds a valid loopback Dynamic Client Registration authorization URL", () => {
    const dir = createTempDir();
    const db = new SidebandDB(path.join(dir, "sideband.sqlite"));
    const auth = new ChatGptAuth(db);

    const { authUrl } = auth.createAuthorizationUrl(
      "http://127.0.0.1:47821/oauth/chatgpt/callback"
    );
    const parsed = new URL(authUrl);
    expect(parsed.origin).toBe("https://auth.openai.com");
    expect(parsed.pathname).toBe("/api/accounts/authorize");
    expect(parsed.searchParams.get("client_id")).toBe("dynamic_agent_client");
    expect(parsed.searchParams.get("agent_name_hint")).toBe("Liner Notes");
    expect(parsed.searchParams.get("ext_agent_host_id")).toMatch(/^urn:uuid:/);
    expect(parsed.searchParams.get("resource")).toBe("https://api.openai.com/v1");
    expect(parsed.searchParams.get("code_challenge_method")).toBe("S256");
    expect(parsed.searchParams.get("scope")).toContain("chatgpt.tokens.use.direct");

    db.close();
  });
});

describe("Anti-hallucination research helpers", () => {
  it("extracts JSON from fenced markdown blocks and builds clean Tier C Minimal IDs", () => {
    const parsed = extractJsonBlock<{ facts: string[] }>(
      "Here is the output:\n```json\n{\"facts\": [\"verified\"]}\n```"
    );
    expect(parsed?.facts).toEqual(["verified"]);

    const minimal = buildMinimalIdNote(
      {
        id: "t1",
        name: "Lamp - 2011 Remaster",
        artist: "Haruka Nakamura",
        album: "Grace",
        year: 2008,
        durationSec: 240,
      },
      "fish_adrian"
    );
    expect(minimal.tier).toBe("C");
    expect(minimal.script).toContain("Haruka Nakamura");
    expect(minimal.script).toContain('"Lamp."');
    expect(minimal.script).not.toContain("Remaster");
    expect(minimal.script).not.toContain("!");
    expect(pickAccentPalette("Haruka Nakamura::Lamp")).toHaveLength(3);

    // Preserves Latin diacritics (Björk / Sigur Rós) instead of dropping them as non-Latin
    const bjork = buildMinimalIdNote(
      { id: "t2", name: "Jóga", artist: "Björk", album: "Homogenic", year: 1997, durationSec: 305 },
      "fish_adrian",
      "live_research"
    );
    expect(bjork.script).toContain("Björk");
    expect(bjork.script).toContain("Jóga");
    expect(bjork.sourceMode).toBe("live_research");

    // Handles CJK cleanly without awkward filler or invented country
    const cjk = buildMinimalIdNote(
      { id: "t3", name: "深夜", artist: "某乐队", album: "", year: 2024, durationSec: 200 },
      "fish_adrian",
      "live_research"
    );
    expect(cjk.script).not.toContain("breathe");
    expect(cjk.script).not.toContain("out of");
    expect(cjk.script).toContain("2024");
  });

  it("normalizes track keys, sanitizes display/spoken text, and calibrates highlights & URLs", () => {
    expect(normalizeTrackTitle("Time - 2011 Remaster")).toBe("Time");
    expect(normalizeTrackTitle("Get Lucky (feat. Pharrell Williams)")).toBe("Get Lucky");
    expect(makeTrackKey("Daft Punk, Pharrell Williams", "Get Lucky (Radio Edit)")).toBe(
      makeTrackKey("Daft Punk", "Get Lucky")
    );

    const panicTrack = {
      id: "p1",
      name: "I Write Sins Not Tragedies",
      artist: "Panic! at the Disco",
      album: "A Fever You Can't Sweat Out",
      durationSec: 187,
    };
    const cleanedDisplay = sanitizeDisplayScript(
      "Recorded in Las Vegas ([pitchfork.com](https://pitchfork.com/a))【4:0†source】 by Panic! at the Disco.",
      panicTrack
    );
    expect(cleanedDisplay).toBe("Recorded in Las Vegas by Panic! at the Disco.");

    const hl = calibrateHighlightPhrase(
      'She recorded "without a click track" in the mountains.',
      '“without a click track”'
    );
    expect(hl).toBe('"without a click track"');

    expect(normalizeUrlKey("https://www.Pitchfork.com/reviews/123/?utm_source=x")).toBe(
      "pitchfork.com/reviews/123"
    );
    // A cited URL and the model's copy of it may differ only in percent-encoding
    expect(normalizeUrlKey("https://en.wikipedia.org/wiki/Airplay_(album)")).toBe(
      normalizeUrlKey("https://en.wikipedia.org/wiki/Airplay_%28album%29")
    );

    const spoken = normalizeForSpeech(
      "Yorushika (ヨルシカ) — feat. Vol. 2, No. 1 [link](https://example.com)."
    );
    expect(spoken).toBe("Yorushika, featuring Volume 2, Number 1 link.");
  });
});

describe("Chat pagination & broadcast deduplication regressions", () => {
  it("returns the latest N chat messages in ascending chronological order", () => {
    const dir = createTempDir();
    const db = new SidebandDB(path.join(dir, "sideband.sqlite"));
    const key = makeTrackKey("Talking Heads", "This Must Be the Place");

    for (let i = 1; i <= 16; i++) {
      db.addChatMessage({
        id: `m-${i}`,
        trackKey: key,
        role: i % 2 === 1 ? "user" : "assistant",
        content: `Message ${i}`,
        createdAt: new Date(1_700_000_000_000 + i * 1000).toISOString(),
      });
    }

    const latestTen = db.getChatMessages(key, 10);
    expect(latestTen).toHaveLength(10);
    expect(latestTen[0].content).toBe("Message 7");
    expect(latestTen[9].content).toBe("Message 16");

    db.deleteChatMessage("m-16");
    const afterDelete = db.getChatMessages(key, 10);
    expect(afterDelete[afterDelete.length - 1].content).toBe("Message 15");
    db.close();
  });

  it("deduplicates refreshed broadcasts for the same track in recent history", () => {
    const dir = createTempDir();
    const db = new SidebandDB(path.join(dir, "sideband.sqlite"));

    const track = {
      id: "t-dup",
      name: "Archangel",
      artist: "Burial",
      album: "Untrue",
      year: 2007,
      durationSec: 238,
    };

    const older = buildMinimalIdNote(track, "fish_adrian", "live_research");
    older.id = "note-old";
    older.createdAt = "2026-12-07T01:00:00.000Z";
    db.saveBroadcast(older);

    const newer = buildMinimalIdNote(track, "fish_adrian", "live_research");
    newer.id = "note-new";
    newer.script = "Updated story.";
    newer.createdAt = "2026-12-07T02:00:00.000Z";
    db.saveBroadcast(newer);

    const recent = db.listRecentBroadcasts(20, false);
    expect(recent).toHaveLength(1);
    expect(recent[0].id).toBe("note-new");
    db.close();
  });
});

describe("Local HTTP security & user-friendly error mapping", () => {
  it("enforces strict loopback Origin/Host allowlists and escapes OAuth HTML", () => {
    expect(isAllowedHost("127.0.0.1:47821", 47821)).toBe(true);
    expect(isAllowedHost("evil.example:47821", 47821)).toBe(false);

    expect(getAllowedCorsOrigin("tauri://localhost", 47821)).toBe("tauri://localhost");
    expect(getAllowedCorsOrigin("http://127.0.0.1:47820", 47821)).toBe("http://127.0.0.1:47820");
    expect(getAllowedCorsOrigin("https://malicious.site", 47821)).toBeNull();

    const html = renderOAuthResultPage({
      ok: false,
      title: "Sign-in <script>alert(1)</script>",
      message: `Error: "bad" & <img src=x onerror=alert(1)>`,
    });
    expect(html).not.toContain("<script>");
    expect(html).not.toContain("<img");
    expect(html).toContain("&lt;script&gt;");
    expect(escapeHtml(`"a" & <b'>`)).toBe("&quot;a&quot; &amp; &lt;b&#39;&gt;");

    expect(
      toUserFriendlyError(new Error("OpenAI Responses API (gpt-6.2-sol, HTTP 429): rate limit"))
    ).not.toContain("gpt-6.2-sol");
    expect(
      toUserFriendlyError(new Error("Fish Audio synthesis failed (HTTP 500): upstream"))
    ).not.toContain("HTTP 500");
  });
});

describe("Live track changes: when the host speaks, rapid-skip debounce & AbortSignal", () => {
  const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

  function makeTrack(id: string, artist: string, name: string, album = "Test Album"): SpotifyTrack {
    return { id, artist, name, album, durationSec: 210 };
  }

  function createEngineHarness(
    initialState: SpotifyState,
    opts?: { spotifyQueueConnected?: boolean }
  ) {
    const dir = createTempDir();
    const db = new SidebandDB(path.join(dir, "sideband.sqlite"));
    db.saveOAuthToken({
      provider: "chatgpt",
      accessToken: "test-token",
      refreshToken: "test-refresh",
      updatedAt: new Date().toISOString(),
    });
    if (opts?.spotifyQueueConnected !== false) {
      db.saveOAuthToken({
        provider: "spotify",
        accessToken: "spotify-token",
        refreshToken: "spotify-refresh",
        clientId: "test-client",
        updatedAt: new Date().toISOString(),
      });
    }

    let liveState = initialState;
    const broadcasts: Array<{ mp3Path: string; duckDownMs: number }> = [];
    const fullResearchCalls: Array<{
      trackId: string;
      mode?: string;
      previousTrackKey?: string | null;
      signal?: AbortSignal;
    }> = [];
    const ttsCalls: Array<{ text: string; abortedAtStart: boolean }> = [];

    const mp3Path = path.join(dir, "clip.mp3");
    writeFileSync(mp3Path, "fake-mp3");

    const spotify = {
      getState: vi.fn(async () => liveState),
      getDuckingStatus: vi.fn(() => ({ active: false, phase: "idle" as const })),
      getLastBridgeError: vi.fn(() => null),
      isDuckedOrActive: vi.fn(() => false),
      stopPlayback: vi.fn(async () => {}),
      interruptVoiceKeepDuck: vi.fn(() => {}),
      preDuckForNextTrack: vi.fn(async () => {}),
      broadcastOverSpotify: vi.fn(
        async (filePath: string, opts: { duckDownMs: number }) => {
          broadcasts.push({ mp3Path: filePath, duckDownMs: opts.duckDownMs });
        }
      ),
    };

    const queueClient = {
      fetchUpcomingQueue: vi.fn(async () => [] as SpotifyTrack[]),
    };

    let enrichDelayMs = 15;

    const pipeline = {
      prepareBroadcastForTrack: vi.fn(
        async (opts: {
          track: SpotifyTrack;
          previousNote?: BroadcastNote | null;
          voiceId: "fish_adrian";
          voiceSpeed?: number;
          mode?: "live" | "lookahead";
          signal?: AbortSignal;
        }): Promise<BroadcastNote> => {
          fullResearchCalls.push({
            trackId: opts.track.id,
            mode: opts.mode,
            previousTrackKey: opts.previousNote?.trackKey ?? null,
            signal: opts.signal,
          });
          if (enrichDelayMs > 0) {
            await sleep(enrichDelayMs);
          }
          if (opts.signal?.aborted) {
            throw new DOMException("Aborted", "AbortError");
          }
          const enriched: BroadcastNote = {
            id: `enriched-${opts.track.id}`,
            trackKey: makeTrackKey(opts.track.artist, opts.track.name),
            track: opts.track,
            tier: "A",
            hookDimension: "Studio Craft",
            script: `Verified studio story for ${opts.track.name} by ${opts.track.artist}.`,
            verifiedFacts: [
              {
                claim: "Recorded live to tape in one take.",
                category: "studio_craft",
                sourceLabel: "Pitchfork",
                sourceUrl: "https://pitchfork.com/reviews/test",
                confidence: "high",
              },
            ],
            voiceId: opts.voiceId,
            voiceSpeed: opts.voiceSpeed,
            sourceMode: "live_research",
            createdAt: new Date().toISOString(),
          };
          db.saveBroadcast(enriched);
          return enriched;
        }
      ),
    };

    const tts = {
      getAudioDir: () => dir,
      getStatus: vi.fn(() => ({
        online: true,
        engine: "fish-audio" as const,
      })),
      synthesize: vi.fn(
        async (text: string, _voice: string, _speed: number, signal?: AbortSignal) => {
          ttsCalls.push({ text, abortedAtStart: Boolean(signal?.aborted) });
          if (signal?.aborted) return null;
          return {
            mp3Path,
            audioUrl: `/audio/${path.basename(mp3Path)}`,
            durationSec: 4.2,
            genSec: 0.4,
            cached: false,
          };
        }
      ),
    };

    const engine = new RadioEngine({
      db,
      spotify: spotify as never,
      queueClient: queueClient as never,
      pipeline: pipeline as never,
      tts: tts as never,
      timing: {
        settleDelayMs: 35,
        rapidSettleDelayMs: 70,
        rapidWindowMs: 500,
        queueDelayMs: 60,
        contextDwellMs: 120,
        midSongBootSec: 25,
      },
    });

    const triggerPoll = async (nextState?: SpotifyState) => {
      if (nextState) liveState = nextState;
      await (engine as unknown as { pollSpotifyOnce: () => Promise<void> }).pollSpotifyOnce();
    };

    return {
      db,
      engine,
      spotify,
      dir,
      mp3Path,
      broadcasts,
      fullResearchCalls,
      ttsCalls,
      setEnrichDelay: (ms: number) => {
        enrichDelayMs = ms;
      },
      triggerPoll,
    };
  }

  it("stays silent on an uncached song and puts its researched, voiced story on the card", async () => {
    const t1 = makeTrack("s1", "Radiohead", "Weird Fishes", "In Rainbows");
    const h = createEngineHarness({
      running: true,
      playerState: "playing",
      volume: 80,
      positionSec: 1,
      track: t1,
    });

    await h.triggerPoll();
    await sleep(120);

    // The story arrives mid-song, so the host doesn't interrupt the verse or touch the volume
    expect(h.fullResearchCalls).toHaveLength(1);
    expect(h.spotify.preDuckForNextTrack).not.toHaveBeenCalled();
    expect(h.broadcasts).toHaveLength(0);
    const snap = h.engine.getSnapshot();
    expect(snap.currentNote?.sourceMode).toBe("live_research");
    expect(snap.currentNote?.verifiedFacts).toHaveLength(1);
    // Voiced already, so pressing Hear plays at once
    expect(snap.currentNote?.audioUrl).toBeTruthy();

    h.engine.stop();
    h.db.close();
  });

  it("rapidly skips uncached tracks with zero wasted requests", async () => {
    const t1 = makeTrack("r1", "Artist One", "Song One");
    const t2 = makeTrack("r2", "Artist Two", "Song Two");
    const t3 = makeTrack("r3", "Artist Three", "Song Three");
    const h = createEngineHarness({
      running: true,
      playerState: "playing",
      volume: 80,
      positionSec: 1,
      track: t1,
    });

    await h.triggerPoll();
    await sleep(10); // < 35ms settle
    await h.triggerPoll({
      running: true,
      playerState: "playing",
      volume: 80,
      positionSec: 1,
      track: t2,
    });
    await sleep(10); // < rapidSettle
    await h.triggerPoll({
      running: true,
      playerState: "playing",
      volume: 80,
      positionSec: 1,
      track: t3,
    });

    // Wait for rapid settle (70ms) + research
    await sleep(140);

    // Zero requests fired for skipped tracks r1 and r2!
    expect(h.fullResearchCalls.map((c) => c.trackId)).toEqual(["r3"]);
    expect(h.ttsCalls.map((c) => c.text)).toEqual([
      "Verified studio story for Song Three by Artist Three.",
    ]);

    h.engine.stop();
    h.db.close();
  });

  it("aborts in-flight LLM request when skipping mid-load so abandoned track never calls TTS", async () => {
    const t1 = makeTrack("a1", "Slow Artist", "Abandoned Song");
    const t2 = makeTrack("a2", "Next Artist", "Kept Song");
    const h = createEngineHarness({
      running: true,
      playerState: "playing",
      volume: 80,
      positionSec: 1,
      track: t1,
    });
    h.setEnrichDelay(80);

    await h.triggerPoll();
    await sleep(50); // Settled (35ms), so a1 research is now in-flight!
    expect(h.fullResearchCalls).toHaveLength(1);
    const a1Signal = h.fullResearchCalls[0].signal;
    expect(a1Signal?.aborted).toBe(false);

    // Skip to t2 while a1 is still in-flight!
    h.setEnrichDelay(0);
    await h.triggerPoll({
      running: true,
      playerState: "playing",
      volume: 80,
      positionSec: 1,
      track: t2,
    });

    expect(a1Signal?.aborted).toBe(true);
    await sleep(100);

    // Only t2 reached TTS
    expect(h.ttsCalls.some((c) => c.text.includes("Abandoned Song"))).toBe(false);
    expect(h.ttsCalls[0].text).toContain("Kept Song");

    h.engine.stop();
    h.db.close();
  });

  it("stays silent (card only) if app boots mid-song, and plays cached Ready tracks with 0ms debounce", async () => {
    const t1 = makeTrack("m1", "Mid Artist", "Already Playing");
    const h = createEngineHarness({
      running: true,
      playerState: "playing",
      volume: 80,
      positionSec: 45, // Already halfway into the song at boot!
      track: t1,
    });

    await h.triggerPoll();
    await sleep(60);

    // Did NOT interrupt mid-song, quietly loaded verified card
    expect(h.broadcasts).toHaveLength(0);
    expect(h.engine.getSnapshot().currentNote?.sourceMode).toBe("live_research");

    // Pre-cache a Ready track t2 -> should fire with 0ms debounce and speak immediately!
    const t2 = makeTrack("m2", "Ready Artist", "Preloaded Song");
    const readyNote: BroadcastNote = {
      id: "ready-m2",
      trackKey: makeTrackKey(t2.artist, t2.name),
      track: t2,
      tier: "A",
      hookDimension: "Studio Craft",
      script: "Preloaded verified story for Ready Artist.",
      verifiedFacts: [
        {
          claim: "Preloaded verified claim.",
          category: "studio_craft",
          sourceLabel: "NPR",
          sourceUrl: "https://npr.org/test",
          confidence: "high",
        },
      ],
      voiceId: "fish_adrian",
      voiceSpeed: 1,
      audioUrl: `/audio/${path.basename(h.mp3Path)}`,
      audioDurationSec: 5,
      sourceMode: "live_research",
      createdAt: new Date().toISOString(),
    };
    h.db.saveBroadcast(readyNote);

    await h.triggerPoll({
      running: true,
      playerState: "playing",
      volume: 80,
      positionSec: 0.5,
      track: t2,
    });
    await sleep(10); // Way less than 35ms settle delay -> proves 0ms debounce!

    expect(h.broadcasts).toHaveLength(1);
    expect(h.engine.getSnapshot().currentNote?.id).toBe("ready-m2");

    h.engine.stop();
    h.db.close();
  });

  it("reads the prepared story when play is pressed at the start of a paused song, not when resuming mid-song", async () => {
    const t1 = makeTrack("p1", "Paused Artist", "Waiting Song");
    const paused: SpotifyState = {
      running: true,
      playerState: "paused",
      volume: 80,
      positionSec: 0,
      track: t1,
    };
    const h = createEngineHarness(paused);

    // App opens while Spotify is paused: the story is researched and voiced in the meantime
    await h.triggerPoll();
    await sleep(120);
    expect(h.engine.getSnapshot().currentNote?.audioUrl).toBeTruthy();
    expect(h.broadcasts).toHaveLength(0);

    // Pressing play from the start reads it right away
    await h.triggerPoll({ ...paused, playerState: "playing", positionSec: 0.4 });
    await sleep(10);
    expect(h.broadcasts).toHaveLength(1);

    // Pausing and resuming mid-song doesn't repeat it
    await h.triggerPoll({ ...paused, positionSec: 40 });
    await h.triggerPoll({ ...paused, playerState: "playing", positionSec: 40.3 });
    await sleep(10);
    expect(h.broadcasts).toHaveLength(1);

    h.engine.stop();
    h.db.close();
  });

  it("harvests web_search_call.action.sources from response.output_item.done when annotations and completed.output are empty", async () => {
    const capturedBodies: Array<Record<string, unknown>> = [];
    const ssePayload = [
      `data: ${JSON.stringify({
        type: "response.output_item.done",
        item: {
          type: "web_search_call",
          status: "completed",
          action: {
            type: "search",
            sources: [
              { type: "url", url: "https://www.billyjoel.com/music/stranger/" },
              { type: "url", url: "https://www.allaboutjazz.com/louie-shelton" },
            ],
          },
        },
      })}`,
      `data: ${JSON.stringify({
        type: "response.output_text.delta",
        delta: '{"facts":[{"claim":"Test","sourceUrl":"https://www.billyjoel.com/music/stranger/"}]}',
      })}`,
      `data: ${JSON.stringify({
        type: "response.completed",
        response: { output: [] },
      })}`,
      "data: [DONE]",
      "",
    ].join("\n\n");

    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementationOnce(async (_url, init) => {
      capturedBodies.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
      const stream = new ReadableStream({
        start(controller) {
          controller.enqueue(new TextEncoder().encode(ssePayload));
          controller.close();
        },
      });
      return new Response(stream, { status: 200, headers: { "Content-Type": "text/event-stream" } });
    });

    try {
      const res = await callOpenAiResponses({
        bearerToken: "fake-token",
        authMode: "chatgpt_oauth",
        model: "gpt-6.2-sol",
        instructions: "Return JSON.",
        input: "Research Vienna",
        enableWebSearch: true,
      });

      expect(capturedBodies[0]?.include).toEqual(["web_search_call.action.sources"]);
      expect(res.urlCitations.map((c) => c.url)).toContain(
        "https://www.billyjoel.com/music/stranger/"
      );
      expect(res.urlCitations.map((c) => c.url)).toContain(
        "https://www.allaboutjazz.com/louie-shelton"
      );
    } finally {
      fetchSpy.mockRestore();
    }
  });
});

describe("Spoken script length ceiling", () => {
  const track: SpotifyTrack = {
    id: "spotify:track:th",
    name: "This Must Be the Place (Naive Melody)",
    artist: "Talking Heads",
    album: "Speaking in Tongues",
    durationSec: 296,
  };
  const facts = [
    { index: 0, claim: "The band swapped instruments while recording it." },
    { index: 1, claim: "David Byrne called it his first straight love song." },
  ];
  const longScript = Array.from({ length: 80 }, (_, i) => `word${i}`).join(" ");

  it("leaves scripts within the ceiling alone without calling the model", async () => {
    const rewrite = vi.fn(async () => "{}");
    const script = "Talking Heads swapped instruments for this one. Talking Heads, This Must Be the Place.";
    const res = await capScriptLength({
      script,
      highlightPhrase: "swapped instruments",
      facts,
      validFactIndices: new Set([0, 1]),
      track,
      rewrite,
    });
    expect(res.script).toBe(script);
    expect(rewrite).not.toHaveBeenCalled();
  });

  it("uses a shorter grounded rewrite when the script overshoots", async () => {
    const rewrite = vi.fn(async () =>
      JSON.stringify({
        highlightPhrase: "swapped instruments on purpose",
        lines: [
          { text: "Talking Heads swapped instruments on purpose for this one.", factRefs: [0] },
          { text: "Talking Heads, This Must Be the Place.", factRefs: [] },
        ],
      })
    );
    const res = await capScriptLength({
      script: longScript,
      facts,
      validFactIndices: new Set([0, 1]),
      track,
      rewrite,
    });
    expect(rewrite).toHaveBeenCalledOnce();
    expect(countWords(res.script)).toBeLessThanOrEqual(MAX_SCRIPT_WORDS);
    expect(res.highlightPhrase).toBe("swapped instruments on purpose");
  });

  it("keeps the original when the rewrite cites no verified fact or fails", async () => {
    const ungrounded = await capScriptLength({
      script: longScript,
      facts,
      validFactIndices: new Set([0, 1]),
      track,
      rewrite: async () =>
        JSON.stringify({ lines: [{ text: "An invented detail.", factRefs: [7] }] }),
    });
    expect(ungrounded.script).toBe(longScript);

    const failed = await capScriptLength({
      script: longScript,
      facts,
      validFactIndices: new Set([0, 1]),
      track,
      rewrite: async () => {
        throw new Error("network down");
      },
    });
    expect(failed.script).toBe(longScript);
  });
});
