import { mkdirSync, statSync } from "node:fs";
import { rename, writeFile } from "node:fs/promises";
import { createHash } from "node:crypto";
import path from "node:path";
import { VOICE_PRESETS, type TtsStatus, type VoiceId } from "../shared/types.js";

const FISH_TTS_URL = "https://api.fish.audio/v1/tts";
const FISH_MODEL = "s3-pro";
const FISH_MP3_KBPS = 128;

const NON_LATIN_FOR_TTS_RE =
  /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\p{Script=Cyrillic}\p{Script=Arabic}\p{Script=Thai}\p{Script=Devanagari}]/gu;

/**
 * Converts a display liner-note script into clean spoken English prose while
 * leaving the card's display typography untouched.
 */
export function normalizeForSpeech(text: string): string {
  return text
    .replace(/\(\s*\[[^\]]*\]\([^)]*\)\s*\)/g, "") // ([site](url))
    .replace(/\[([^\]]+)\]\((https?:\/\/[^)]+)\)/g, "$1") // [label](url) -> label
    .replace(/https?:\/\/\S+/g, "")
    .replace(/【[^】]*】/g, "")
    .replace(/\[\d+\]/g, "")
    .replace(/[(（][^)）]*[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}][^)）]*[)）]/gu, "")
    .replace(NON_LATIN_FOR_TTS_RE, "")
    .replace(/[“”]/g, '"')
    .replace(/[‘’]/g, "'")
    .replace(/\s*[—–]\s*/g, ", ")
    .replace(/\b(?:feat|ft)\.\s*/gi, "featuring ")
    .replace(/\bVol\.\s*(\d+)/gi, "Volume $1")
    .replace(/\bNo\.\s*(\d+)/gi, "Number $1")
    .replace(/\bPt\.\s*/gi, "Part ")
    .replace(/\bA&R\b/g, "A and R")
    .replace(/[*_`]/g, "")
    .replace(/\s+([.,;:])/g, "$1")
    .replace(/,\s*,+/g, ", ")
    .replace(/\s{2,}/g, " ")
    .trim();
}

export interface SynthesizeResult {
  mp3Path: string;
  audioUrl: string;
  durationSec: number;
  genSec: number;
  cached: boolean;
}

/** Speaks liner notes through the Fish Audio cloud TTS API. */
export class TtsService {
  private audioDir: string;
  private getFishApiKey: () => string | null;
  private lastLatencySec?: number;

  constructor(opts: { audioDir: string; getFishApiKey: () => string | null }) {
    this.audioDir = opts.audioDir;
    this.getFishApiKey = opts.getFishApiKey;
    mkdirSync(this.audioDir, { recursive: true });
  }

  getAudioDir(): string {
    return this.audioDir;
  }

  getStatus(): TtsStatus {
    return this.getFishApiKey()
      ? { online: true, engine: "fish-audio", lastLatencySec: this.lastLatencySec }
      : { online: false, engine: "unavailable" };
  }

  /** Returns null when there is nothing to say or no Fish Audio key; throws on API errors. */
  async synthesize(
    text: string,
    voice: VoiceId,
    speed: number,
    signal?: AbortSignal
  ): Promise<SynthesizeResult | null> {
    if (signal?.aborted) return null;
    const referenceId = VOICE_PRESETS.find((v) => v.id === voice)?.fishReferenceId;
    const apiKey = this.getFishApiKey();
    if (!referenceId || !apiKey) return null;

    // Fish reads [brackets] as delivery cues, so drop any that survive normalization.
    const spokenText = normalizeForSpeech(text).replace(/\[([^\]]*)\]/g, "$1").trim();
    if (!spokenText) return null;

    const digest = createHash("sha256")
      .update(`${FISH_MODEL}|${referenceId}|${speed.toFixed(2)}|${spokenText}`)
      .digest("hex")
      .slice(0, 16);
    const filename = `${voice}-${digest}.mp3`;
    const mp3Path = path.join(this.audioDir, filename);
    const buildResult = (sizeBytes: number, genSec: number, cached: boolean): SynthesizeResult => ({
      mp3Path,
      audioUrl: `/audio/${encodeURIComponent(filename)}`,
      // Fish returns constant-bitrate MP3, so duration follows from the file size.
      durationSec: Math.round(((sizeBytes * 8) / (FISH_MP3_KBPS * 1000)) * 100) / 100,
      genSec,
      cached,
    });

    try {
      const existingStat = statSync(mp3Path);
      if (existingStat.isFile() && existingStat.size > 0) {
        return buildResult(existingStat.size, 0, true);
      }
    } catch {
      // Cache miss
    }

    const started = Date.now();
    const res = await fetch(FISH_TTS_URL, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${apiKey}`,
        "Content-Type": "application/json",
        model: FISH_MODEL,
      },
      body: JSON.stringify({
        text: spokenText,
        reference_id: referenceId,
        format: "mp3",
        mp3_bitrate: FISH_MP3_KBPS,
        prosody: { speed },
      }),
      signal: signal
        ? AbortSignal.any([signal, AbortSignal.timeout(60_000)])
        : AbortSignal.timeout(60_000),
    });
    if (!res.ok) {
      throw new Error(`Fish Audio synthesis failed (HTTP ${res.status}): ${(await res.text()).slice(0, 200)}`);
    }
    const audio = Buffer.from(await res.arrayBuffer());
    if (audio.length === 0) throw new Error("Fish Audio synthesis failed: empty audio");

    const tmpPath = `${mp3Path}.tmp`;
    await writeFile(tmpPath, audio);
    await rename(tmpPath, mp3Path);
    const genSec = (Date.now() - started) / 1000;
    this.lastLatencySec = genSec;
    return buildResult(audio.length, genSec, false);
  }
}
