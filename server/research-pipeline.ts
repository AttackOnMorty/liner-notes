import crypto from "node:crypto";
import type {
  BroadcastNote,
  FactCategory,
  SpotifyTrack,
  StoryTier,
  VerifiedFact,
  VoiceId,
} from "../shared/types.js";
import type { ChatGptAuth } from "./chatgpt-auth.js";
import { makeTrackKey, normalizeTrackTitle, type SidebandDB } from "./db.js";

const OPENAI_API_BASE = "https://api.openai.com/v1";
const OPENAI_RESPONSES_URL = `${OPENAI_API_BASE}/responses`;

/** Hard ceiling for a spoken script (~25s of speech). */
export const MAX_SCRIPT_WORDS = 65;

const STYLE_CONTRACT = `You are the host of Liner Notes, a calm independent music radio show in the spirit of KEXP, BBC Radio 6 Music or NTS. Between songs you speak a short note that an English text-to-speech voice reads over the lowered track. The listener is going about their day. Be warm, dry and observant; never peppy, never lecturing. Don't assume a time of day.

FACTS
- Every factual claim must come from the evidence you are given or, when web search is on, from a page you actually read. If you can't source it, leave it out. Never fill gaps with plausible detail: dates, studios, gear, personnel, quotes, chart positions, sample sources, or what can be heard in the arrangement. You cannot hear the track.
- Each fact must be about this recording by this artist, not a same-named song, a cover, the original of a cover, or a remix. Keep who said what, and how certain it was.
- Build the note around one story with a turn: how things started, what changed, and how that led to the song the listener is hearing. End on that payoff (why the song sounds or feels the way it does, what it is about, or where it went next), never on a stray detail or a hedge. Add a second detail only when it deepens that story. No biography rundowns, and no vague claims about legacy, popularity or influence.

SPOKEN TEXT
- English only, written to be heard once. Short-to-medium sentences, at most one em-dash.
- No Chinese, Japanese, Korean or other non-Latin characters: the voice cannot read them and a script containing them is thrown away. Say the names English-speaking listeners know: an official or widely used English name or title first (e.g. a band's English name, a title used by its label, press or streaming services); only if none exists, romanize (Hepburn for Japanese, pinyin without tone marks for Mandarin). Don't present your own translation of a title as its official name. Leave out a name whose reading you are unsure of.
- No URLs, citation markers or Markdown.
- Name the artist and the song once, wherever it fits naturally.
- Each sentence must make sense on its own: name the person, film or record instead of pointing back with "the film" or "that album".
- At most 60 words, segue included; a thin story should be shorter. Never pad.
- Avoid: "Hey", "Welcome back", "Alright", "fun fact", "did you know", "dive into", "masterpiece", "iconic", "sonic tapestry", "hauntingly beautiful", "resonates", and late-night clichés like "if you're still awake" or "settle in".
- Vary how you open and close; don't fall into a fixed pattern.`;

const ALL_CATEGORIES: FactCategory[] = [
  "studio_craft",
  "sample_archaeology",
  "sense_of_place",
  "creative_tension",
  "personnel_lineage",
  "listening_cue",
];

const NON_LATIN_SCRIPT_RE =
  /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\p{Script=Cyrillic}\p{Script=Arabic}\p{Script=Thai}\p{Script=Devanagari}]/u;

interface CachedModelSelection {
  tokenFingerprint: string;
  model: string;
  resolvedAt: number;
}

let cachedModel: CachedModelSelection | null = null;

/**
 * Dynamically discovers the best accessible model from GET /v1/models so both
 * Sign in with ChatGPT subscriptions (e.g. gpt-6.2-sol) and standard OpenAI API
 * keys work seamlessly without hardcoded stale model IDs.
 */
export async function resolveAccessibleModel(
  bearerToken: string,
  authMode: "chatgpt_oauth" | "api_key" = "chatgpt_oauth"
): Promise<string> {
  if (process.env.SIDEBAND_MODEL) return process.env.SIDEBAND_MODEL;

  const fp = crypto.createHash("sha256").update(bearerToken).digest("hex").slice(0, 12);
  if (
    cachedModel &&
    cachedModel.tokenFingerprint === fp &&
    Date.now() - cachedModel.resolvedAt < 30 * 60_000
  ) {
    return cachedModel.model;
  }

  try {
    const res = await fetch(`${OPENAI_API_BASE}/models`, {
      headers: { Authorization: `Bearer ${bearerToken}` },
      signal: AbortSignal.timeout(6000),
    });
    if (res.ok) {
      const payload = (await res.json()) as {
        models?: Array<{
          slug?: string;
          visibility?: string;
          web_search_tool_type?: string;
        }>;
        data?: Array<{ id?: string }>;
      };

      if (Array.isArray(payload.models) && payload.models.length > 0) {
        const listed = payload.models.filter((m) => m.slug && m.visibility === "list");
        const candidates = listed.length > 0 ? listed : payload.models;
        const preferred =
          candidates.find((m) => m.slug?.includes("sol") && m.web_search_tool_type) ||
          candidates.find((m) => m.web_search_tool_type) ||
          candidates[0];
        if (preferred?.slug) {
          cachedModel = {
            tokenFingerprint: fp,
            model: preferred.slug,
            resolvedAt: Date.now(),
          };
          return preferred.slug;
        }
      }

      if (Array.isArray(payload.data) && payload.data.length > 0) {
        const ids = new Set(payload.data.map((m) => m.id).filter(Boolean));
        for (const pref of ["gpt-5.2", "gpt-5.1", "gpt-5", "gpt-4.1", "gpt-4o"]) {
          if (ids.has(pref)) {
            cachedModel = { tokenFingerprint: fp, model: pref, resolvedAt: Date.now() };
            return pref;
          }
        }
      }
    }
  } catch {
    // Fall through to mode-appropriate default
  }

  return authMode === "api_key" ? "gpt-4.1" : "gpt-6.2-sol";
}

function supportsReasoningParam(model: string): boolean {
  const m = model.toLowerCase();
  if (m.startsWith("gpt-4o") || m.startsWith("gpt-4.1") || m.startsWith("gpt-4-")) {
    return false;
  }
  return true;
}

/**
 * Calls OpenAI Responses API (`stream: true, store: false`, list-form `input`)
 * and collects output text + ALL web_search URL citations from both incremental
 * annotation events and the final `response.completed` output array.
 */
export async function callOpenAiResponses(opts: {
  bearerToken: string;
  authMode?: "chatgpt_oauth" | "api_key";
  instructions: string;
  input: string;
  enableWebSearch: boolean;
  model?: string;
  signal?: AbortSignal;
}): Promise<{ text: string; urlCitations: Array<{ title: string; url: string }>; model: string }> {
  if (opts.signal?.aborted) {
    throw opts.signal.reason ?? new DOMException("Aborted", "AbortError");
  }
  const model =
    opts.model ?? (await resolveAccessibleModel(opts.bearerToken, opts.authMode));
  if (opts.signal?.aborted) {
    throw opts.signal.reason ?? new DOMException("Aborted", "AbortError");
  }

  const payload: Record<string, unknown> = {
    model,
    instructions: opts.instructions,
    input: [
      {
        role: "user",
        content: [{ type: "input_text", text: opts.input }],
      },
    ],
    stream: true,
    store: false,
  };

  if (supportsReasoningParam(model)) {
    payload.reasoning = { effort: "low" };
  }

  if (opts.enableWebSearch) {
    payload.tools = [{ type: "web_search" }];
    // ChatGPT OAuth JSON responses emit empty content annotations and empty completed.output;
    // the real verified web_search URLs arrive on response.output_item.done -> web_search_call.action.sources.
    payload.include = ["web_search_call.action.sources"];
  }

  const combinedSignal = opts.signal
    ? AbortSignal.any([opts.signal, AbortSignal.timeout(50_000)])
    : AbortSignal.timeout(50_000);

  const res = await fetch(OPENAI_RESPONSES_URL, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${opts.bearerToken}`,
      "Content-Type": "application/json",
      Accept: "text/event-stream",
    },
    body: JSON.stringify(payload),
    signal: combinedSignal,
  });

  if (!res.ok) {
    const errBody = await res.text();
    if (res.status === 400 && errBody.includes("model_not_found")) {
      cachedModel = null;
    }
    throw new Error(`OpenAI Responses API (${model}, HTTP ${res.status}): ${errBody.slice(0, 260)}`);
  }

  const reader = res.body?.getReader();
  if (!reader) throw new Error("Empty response stream from OpenAI Responses API");

  const decoder = new TextDecoder();
  let buffer = "";
  let accumulatedText = "";
  const citations = new Map<string, string>();
  let streamError: string | null = null;

  const recordCitation = (url?: string, title?: string) => {
    if (!url || !/^https?:\/\//i.test(url)) return;
    try {
      const fallbackHost = new URL(url).hostname.replace(/^www\./, "");
      if (!citations.has(url)) {
        citations.set(url, title?.trim() || fallbackHost);
      }
    } catch {
      // Ignore invalid URL
    }
  };

  const processLine = (rawLine: string) => {
    const line = rawLine.trim();
    if (!line.startsWith("data:")) return;
    const jsonStr = line.slice(5).trim();
    if (!jsonStr || jsonStr === "[DONE]") return;

    try {
      const evt = JSON.parse(jsonStr) as {
        type?: string;
        delta?: string;
        text?: string;
        message?: string;
        error?: { message?: string };
        annotation?: { type?: string; title?: string; url?: string };
        part?: {
          text?: string;
          annotations?: Array<{ type?: string; title?: string; url?: string }>;
        };
        item?: {
          type?: string;
          action?: {
            type?: string;
            url?: string;
            sources?: Array<{ type?: string; title?: string; url?: string }>;
          };
          content?: Array<{
            text?: string;
            annotations?: Array<{ type?: string; title?: string; url?: string }>;
          }>;
        };
        response?: {
          output_text?: string;
          error?: { message?: string };
          output?: Array<{
            type?: string;
            action?: {
              type?: string;
              url?: string;
              sources?: Array<{ type?: string; title?: string; url?: string }>;
            };
            content?: Array<{
              text?: string;
              annotations?: Array<{ type?: string; title?: string; url?: string }>;
            }>;
          }>;
        };
      };

      const harvestItem = (item?: {
        type?: string;
        action?: {
          url?: string;
          sources?: Array<{ title?: string; url?: string }>;
        };
        content?: Array<{
          text?: string;
          annotations?: Array<{ title?: string; url?: string }>;
        }>;
      }) => {
        if (!item) return;
        if (item.type === "web_search_call" && item.action) {
          recordCitation(item.action.url);
          for (const src of item.action.sources ?? []) {
            recordCitation(src.url, src.title);
          }
        }
        for (const part of item.content ?? []) {
          if (!accumulatedText && typeof part.text === "string") {
            accumulatedText = part.text;
          }
          for (const ann of part.annotations ?? []) {
            recordCitation(ann.url, ann.title);
          }
        }
      };

      if (evt.type === "error" || evt.type === "response.failed") {
        streamError =
          evt.error?.message ||
          evt.response?.error?.message ||
          evt.message ||
          "OpenAI Responses stream failed";
      } else if (evt.type === "response.output_text.delta" && typeof evt.delta === "string") {
        accumulatedText += evt.delta;
      } else if (
        evt.type === "response.output_text.done" &&
        !accumulatedText &&
        typeof evt.text === "string"
      ) {
        accumulatedText = evt.text;
      } else if (
        evt.type === "response.output_text.annotation.added" &&
        evt.annotation?.url
      ) {
        recordCitation(evt.annotation.url, evt.annotation.title);
      } else if (evt.type === "response.content_part.done" && evt.part) {
        if (!accumulatedText && typeof evt.part.text === "string") {
          accumulatedText = evt.part.text;
        }
        for (const ann of evt.part.annotations ?? []) {
          recordCitation(ann.url, ann.title);
        }
      } else if (evt.type === "response.output_item.done" && evt.item) {
        harvestItem(evt.item);
      } else if (evt.type === "response.completed") {
        if (!accumulatedText && evt.response?.output_text) {
          accumulatedText = evt.response.output_text;
        }
        for (const item of evt.response?.output ?? []) {
          harvestItem(item);
        }
      }
    } catch {
      // Ignore partial non-JSON frames
    }
  };

  while (true) {
    if (opts.signal?.aborted) {
      await reader.cancel().catch(() => {});
      throw opts.signal.reason ?? new DOMException("Aborted", "AbortError");
    }
    const { done, value } = await reader.read();
    if (done) break;
    buffer += decoder.decode(value, { stream: true });

    const lines = buffer.split("\n");
    buffer = lines.pop() ?? "";
    for (const rawLine of lines) {
      processLine(rawLine);
    }
  }

  buffer += decoder.decode();
  if (buffer.trim()) {
    for (const rawLine of buffer.split("\n")) {
      processLine(rawLine);
    }
  }

  if (streamError) {
    throw new Error(streamError);
  }

  return {
    text: accumulatedText.trim(),
    urlCitations: Array.from(citations.entries()).map(([url, title]) => ({
      title,
      url,
    })),
    model,
  };
}

export function normalizeUrlKey(rawUrl?: string): string | null {
  if (!rawUrl || !/^https?:\/\//i.test(rawUrl.trim())) return null;
  try {
    const u = new URL(rawUrl.trim());
    const host = u.hostname.toLowerCase().replace(/^www\./, "");
    // Decode so "Airplay_(album)" and "Airplay_%28album%29" match.
    let path = u.pathname;
    try {
      path = decodeURIComponent(path);
    } catch {
      // Keep the raw path if it has a malformed escape
    }
    const cleanPath = path.replace(/\/+$/, "") || "/";
    return `${host}${cleanPath}`;
  } catch {
    return null;
  }
}

function fallbackSourceLabel(url?: string): string {
  if (url) {
    try {
      return new URL(url).hostname.replace(/^www\./, "");
    } catch {
      // Fall through
    }
  }
  return "Source";
}

export function extractJsonBlock<T>(raw: string): T | null {
  const fenced = raw.match(/```(?:json)?\s*([\s\S]*?)```/i);
  const candidate = fenced ? fenced[1] : raw;
  const start = candidate.indexOf("{");
  const end = candidate.lastIndexOf("}");
  if (start === -1 || end === -1 || end <= start) return null;
  try {
    const parsed = JSON.parse(candidate.slice(start, end + 1)) as unknown;
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as T)
      : null;
  } catch {
    return null;
  }
}

/**
 * Cleans model-generated display script without damaging real artist/track names
 * containing `!` or Latin diacritics (e.g. "Panic! at the Disco", "Björk").
 */
export function sanitizeDisplayScript(raw: string, track: SpotifyTrack): string {
  let text = raw
    .replace(/\(\s*\[[^\]]*\]\([^)]*\)\s*\)/g, "") // ([site](url))
    .replace(/\[([^\]]+)\]\((https?:\/\/[^)]+)\)/g, "$1") // [text](url) -> text
    .replace(/https?:\/\/\S+/g, "")
    .replace(/【[^】]*】/g, "")
    .replace(/\[\d+\]/g, "")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/\s+([.,;:])/g, "$1")
    .replace(/\s{2,}/g, " ")
    .trim();

  const hasBangInMeta =
    track.artist.includes("!") || track.name.includes("!") || track.album.includes("!");
  if (!hasBangInMeta) {
    text = text.replace(/!/g, ".");
  }
  return text;
}

/**
 * Calibrates highlightPhrase against the finalized display script so curly/straight
 * quotes or casing differences never silently break card highlighting.
 */
export function calibrateHighlightPhrase(
  script: string,
  candidate?: string
): string | undefined {
  if (!candidate || !script) return undefined;
  const cleanCand = candidate
    .replace(/\[([^\]]+)\]\((https?:\/\/[^)]+)\)/g, "$1")
    .replace(/https?:\/\/\S+/g, "")
    .trim();
  if (cleanCand.length < 10 || cleanCand.length > 110) return undefined;

  const normalize = (s: string) =>
    s
      .toLowerCase()
      .replace(/[“”]/g, '"')
      .replace(/[‘’]/g, "'");

  const normScript = normalize(script);
  const normCand = normalize(cleanCand);
  const firstIdx = normScript.indexOf(normCand);
  if (firstIdx === -1) return undefined;
  // Only highlight when the phrase matches unambiguously once
  if (normScript.indexOf(normCand, firstIdx + 1) !== -1) return undefined;
  return script.slice(firstIdx, firstIdx + cleanCand.length);
}

export function pickAccentPalette(seed: string): [string, string, string] {
  const palettes: Array<[string, string, string]> = [
    ["#7a4320", "#3b2c44", "#20333b"],
    ["#2a4959", "#4b4135", "#1b2832"],
    ["#2d3861", "#1f4752", "#3a2540"],
    ["#6e462d", "#283952", "#3d2229"],
    ["#2f4a3c", "#3a324d", "#1c2529"],
    ["#57333e", "#2b3e4f", "#241d26"],
  ];
  let hash = 0;
  for (let i = 0; i < seed.length; i++) {
    hash = (hash * 31 + seed.charCodeAt(i)) >>> 0;
  }
  return palettes[hash % palettes.length];
}

export function buildMinimalIdNote(
  track: SpotifyTrack,
  voiceId: VoiceId,
  sourceMode: BroadcastNote["sourceMode"] = "minimal_id"
): BroadcastNote {
  const cleanTitle = normalizeTrackTitle(track.name);
  const yearPart = track.year ? ` from ${track.year}` : "";
  const hasNonLatinTitle = NON_LATIN_SCRIPT_RE.test(cleanTitle);
  const hasNonLatinArtist = NON_LATIN_SCRIPT_RE.test(track.artist);
  const albumPart =
    track.album && !NON_LATIN_SCRIPT_RE.test(track.album)
      ? `, off ${normalizeTrackTitle(track.album)}`
      : "";

  let script: string;
  if (!hasNonLatinTitle && !hasNonLatinArtist) {
    script = `Now spinning${yearPart}. ${track.artist}, "${cleanTitle}."`;
  } else if (!hasNonLatinArtist) {
    script = `Now spinning${yearPart}. This is ${track.artist}${albumPart}.`;
  } else {
    script = `Now spinning${yearPart}. Playing on Spotify.`;
  }

  return {
    id: `note-${crypto.randomUUID().slice(0, 10)}`,
    trackKey: makeTrackKey(track.artist, track.name),
    track,
    tier: "C",
    hookDimension: "Track ID",
    script,
    verifiedFacts: [],
    voiceId,
    accentPalette: pickAccentPalette(`${track.artist}:${cleanTitle}`),
    sourceMode,
    createdAt: new Date().toISOString(),
  };
}

const VALID_CATEGORIES = new Set<FactCategory>(ALL_CATEGORIES);

interface ParsedScriptLine {
  text?: string;
  factRefs?: number[];
}

interface ParsedResearchOutput {
  year?: number;
  hookDimension?: string;
  usedSegue?: boolean;
  highlightPhrase?: string;
  facts?: Array<{
    claim?: string;
    category?: FactCategory;
    sourceLabel?: string;
    sourceUrl?: string;
    confidence?: "high" | "medium" | "low";
  }>;
  lines?: ParsedScriptLine[];
  script?: string;
}

function assembleGroundedScript(
  parsed: ParsedResearchOutput,
  validFactIndices: Set<number>,
  track: SpotifyTrack
): string {
  // Preferred path: sentence-level grounding via `lines: [{ text, factRefs }]`
  if (Array.isArray(parsed.lines) && parsed.lines.length > 0) {
    const kept: string[] = [];
    let hasGroundedLine = false;

    for (const line of parsed.lines) {
      if (!line || typeof line.text !== "string") continue;
      const text = line.text.trim();
      if (!text) continue;
      const refs = Array.isArray(line.factRefs)
        ? line.factRefs.filter((n) => typeof n === "number" && Number.isInteger(n))
        : [];

      if (refs.length > 0) {
        // Drop any sentence that relies on a dropped/unverified fact!
        if (refs.every((idx) => validFactIndices.has(idx))) {
          kept.push(text);
          hasGroundedLine = true;
        }
      } else {
        // Framing / closing line with no extra factual claims (e.g. artist & title sign-off)
        kept.push(text);
      }
    }

    if (hasGroundedLine && kept.length > 0) {
      return sanitizeDisplayScript(kept.join(" "), track);
    }
  }

  // Compatibility fallback when model returns flat `script` alongside verified facts
  if (typeof parsed.script === "string" && parsed.script.trim()) {
    return sanitizeDisplayScript(parsed.script, track);
  }

  return "";
}

export function countWords(text: string): number {
  return text.split(/\s+/).filter(Boolean).length;
}

/**
 * Enforces MAX_SCRIPT_WORDS: when the model overshoots, ask it once to rewrite
 * from the same verified facts and keep the rewrite only if it is shorter and
 * still grounded. Otherwise the original script stands.
 */
export async function capScriptLength(opts: {
  script: string;
  highlightPhrase?: string;
  facts: Array<{ index: number; claim: string }>;
  validFactIndices: Set<number>;
  track: SpotifyTrack;
  rewrite: (prompt: string) => Promise<string>;
}): Promise<{ script: string; highlightPhrase?: string }> {
  const original = { script: opts.script, highlightPhrase: opts.highlightPhrase };
  const words = countWords(opts.script);
  if (words <= MAX_SCRIPT_WORDS) return original;

  const prompt = `This spoken note is ${words} words; it must be ${MAX_SCRIPT_WORDS} or fewer. Rewrite it to about ${MAX_SCRIPT_WORDS - 10} words. Keep the main story and the artist and song names; cut the weakest detail. Use only the facts below, and keep their meaning.

SCRIPT:
${opts.script}

FACTS (cite by index; copy the index values exactly, gaps included):
${JSON.stringify(opts.facts, null, 2)}

Every sentence that states a fact lists its fact indices in "factRefs". "factRefs": [] is only for a sentence with no factual claim, such as naming the artist and song.
"highlightPhrase": the key phrase of the story, copied exactly from one of your lines, 12-90 characters.

Return JSON only:
{
  "highlightPhrase": "...",
  "lines": [
    { "text": "...", "factRefs": [] }
  ]
}`;

  let raw: string;
  try {
    raw = await opts.rewrite(prompt);
  } catch (err) {
    if (err instanceof Error && err.name === "AbortError") throw err;
    return original;
  }

  const parsed = extractJsonBlock<ParsedResearchOutput>(raw);
  if (!parsed) return original;
  const shorter = assembleGroundedScript(
    { lines: parsed.lines },
    opts.validFactIndices,
    opts.track
  );
  if (!shorter || countWords(shorter) >= words || NON_LATIN_SCRIPT_RE.test(shorter)) {
    return original;
  }
  return { script: shorter, highlightPhrase: parsed.highlightPhrase };
}

export class ResearchPipeline {
  private db: SidebandDB;
  private auth: ChatGptAuth;

  constructor(db: SidebandDB, auth: ChatGptAuth) {
    this.db = db;
    this.auth = auth;
  }

  /**
   * Produces a verified BroadcastNote with a lean 3-step pipeline:
   * - No upfront serial MusicBrainz hop (saves 1-3s & eliminates misattribution).
   * - Reuses cached FactSheet for fast offline rewrites (e.g. fresh segue on replay).
   * - Live lookup enforces real `urlCitations` whitelist + sentence-level `factRefs`
   *   grounding and code-computed Tier A/B/C.
   */
  async prepareBroadcastForTrack(opts: {
    track: SpotifyTrack;
    previousNote?: BroadcastNote | null;
    recentCategories?: FactCategory[];
    voiceId: VoiceId;
    voiceSpeed?: number;
    forceRefresh?: boolean;
    mode?: "live" | "lookahead";
    signal?: AbortSignal;
  }): Promise<BroadcastNote> {
    const trackKey = makeTrackKey(opts.track.artist, opts.track.name);
    const cleanTitle = normalizeTrackTitle(opts.track.name);
    const enrichedTrack: SpotifyTrack = { ...opts.track };

    const creds = await this.auth.getValidBearerToken();
    if (!creds) {
      const existing = this.db.getLatestBroadcastForTrack(trackKey);
      if (existing) return existing;
      const minimal = buildMinimalIdNote(enrichedTrack, opts.voiceId, "minimal_id");
      this.db.saveBroadcast(minimal);
      return minimal;
    }

    const rewriteScript = async (input: string) =>
      (
        await callOpenAiResponses({
          bearerToken: creds.token,
          authMode: creds.mode,
          instructions: STYLE_CONTRACT,
          input,
          enableWebSearch: false,
          signal: opts.signal,
        })
      ).text;

    const recentCats = opts.recentCategories ?? [];
    const categoryGuidance =
      recentCats.length > 0
        ? `If two stories are equally strong, prefer one whose angle isn't among the recently used: ${recentCats.join(", ")}.`
        : "";

    const prevFactSnippet = opts.previousNote?.verifiedFacts?.[0]?.claim
      ? ` Known about it: ${opts.previousNote.verifiedFacts[0].claim}`
      : "";
    const hasPrev = Boolean(opts.previousNote && opts.previousNote.trackKey !== trackKey);
    const prevContext = hasPrev
      ? `Previous track: ${opts.previousNote!.track.artist}, "${normalizeTrackTitle(opts.previousNote!.track.name)}".${prevFactSnippet}
Link to it in one short clause only if a source you found, or a fact given here, shows a real connection (same person, band, label, city or sample). Otherwise don't mention it and set "usedSegue": false.`
      : `No segue; set "usedSegue": false.`;

    const cachedSheet = opts.forceRefresh ? null : this.db.getFactSheet(trackKey);
    const usableCachedFacts = (cachedSheet?.facts ?? []).filter(
      (f) => (f.confidence === "high" || f.confidence === "medium") && Boolean(f.sourceUrl)
    );

    // Fast path: cached verified FactSheet -> offline scriptwriter (~1.5-3s, no web_search)
    if (cachedSheet && usableCachedFacts.length > 0) {
      const targetTier: StoryTier = usableCachedFacts.some((f) => f.confidence === "high")
        ? "A"
        : "B";

      const offlinePrompt = `Write the spoken note for this track using only the verified facts below. No other facts are available.

Track: "${cleanTitle}" by ${enrichedTrack.artist} (album: ${enrichedTrack.album || "Unknown"}; Spotify year ${enrichedTrack.year ?? "Unknown"}, which may be a reissue date)
${categoryGuidance}
${prevContext}

FACTS:
${JSON.stringify(
  usableCachedFacts.map((f, index) => ({
    index,
    claim: f.claim,
    category: f.category,
    sourceLabel: f.sourceLabel,
  })),
  null,
  2
)}

Tell the facts as one story with a turn and end on the payoff. Every sentence that states a fact lists its fact indices in "factRefs". "factRefs": [] is only for a sentence with no factual claim, such as naming the artist and song. A source label names the publication; attribute a claim to a person only when the fact itself says that person said it.
"highlightPhrase": the key phrase of the story, copied exactly from one of your lines, 12-90 characters.

Return JSON only:
{
  "hookDimension": "2-4 word label for the story's angle",
  "usedSegue": false,
  "highlightPhrase": "...",
  "lines": [
    { "text": "...", "factRefs": [0] }
  ]
}`;

      const scriptRes = await callOpenAiResponses({
        bearerToken: creds.token,
        authMode: creds.mode,
        instructions: STYLE_CONTRACT,
        input: offlinePrompt,
        enableWebSearch: false,
        signal: opts.signal,
      });

      const parsed = extractJsonBlock<ParsedResearchOutput>(scriptRes.text);
      if (parsed) {
        const validSet = new Set(usableCachedFacts.map((_, i) => i));
        const assembled = assembleGroundedScript(parsed, validSet, enrichedTrack);
        if (assembled && !NON_LATIN_SCRIPT_RE.test(assembled)) {
          const { script, highlightPhrase } = await capScriptLength({
            script: assembled,
            highlightPhrase: parsed.highlightPhrase,
            facts: usableCachedFacts.map((f, index) => ({ index, claim: f.claim })),
            validFactIndices: validSet,
            track: enrichedTrack,
            rewrite: rewriteScript,
          });
          const note: BroadcastNote = {
            id: `note-${crypto.randomUUID().slice(0, 10)}`,
            trackKey,
            track: enrichedTrack,
            tier: targetTier,
            hookDimension: parsed.hookDimension || "Liner Note",
            segueFrom:
              parsed.usedSegue && opts.previousNote
                ? `${opts.previousNote.track.artist} — ${normalizeTrackTitle(opts.previousNote.track.name)}`
                : undefined,
            script,
            highlightPhrase: calibrateHighlightPhrase(script, highlightPhrase),
            verifiedFacts: usableCachedFacts,
            voiceId: opts.voiceId,
            voiceSpeed: opts.voiceSpeed,
            accentPalette: pickAccentPalette(trackKey),
            sourceMode: "live_research",
            createdAt: new Date().toISOString(),
          };
          this.db.saveBroadcast(note);
          return note;
        }
      }
    }

    // Live web_search Fact Extraction + Grounded Line-Level Script
    const combinedPrompt = `Find the best verified story behind this recording and write the spoken note.

Spotify title as shown: "${enrichedTrack.name}"
Title: "${cleanTitle}"
Artist: "${enrichedTrack.artist}"
Album: "${enrichedTrack.album || "Unknown"}"
Spotify year: ${enrichedTrack.year ?? "Unknown"} (may be a reissue or compilation date, not the original release)
${categoryGuidance}
${prevContext}

RESEARCH
- Look for the story a casual listener would remember and retell: how the song came to be (what it started as and what changed), what the artist said it is about, what it was made for (anime, drama, film, game or ad tie-in), a sample's origin, or what happened to this recording afterwards (such as a film or TV placement). Prefer a story with a turn over an isolated detail. Use a credit, gear or release detail as the story only when no story with a turn exists; a specific verified detail still beats an empty result.
- Search in the song's own language as well as English. For Japanese, Chinese or Korean acts, find the native-script artist and title (even when Spotify shows a romanized name) and search with them plus words like インタビュー / 制作 / レコーディング, 采访 / 创作 / 幕后, or 인터뷰. For Bandcamp and small indie releases, check the release page, label notes and local press.
- Prefer interviews, liner notes, artist and label pages, established music press, and Wikipedia in any language. Cite the original site, not a mirror, proxy or scraped copy. Don't rely on lyric sites, "song meaning" pages or user annotations.
- Read the page behind each claim and confirm it states the claim about this recording by this artist.

FACTS (2-3: the main story first, then details that support it)
- "claim": one self-contained English sentence that names who and what; it may later be reused without the page.
- "sourceUrl": the exact URL, returned by your search, of a page that states the claim. Facts without one are discarded.
- "sourceLabel": the publication, site or artist the page belongs to.
- "confidence": "high" = stated directly by a primary source or established press; "medium" = stated by one credible secondary source; "low" = inferred or unclear (discarded).
- "category": the one that fits best.

LINES (2-5 sentences, length per your style rules)
- Every sentence that states a fact lists its fact indices in "factRefs". If those facts are discarded, the sentence is dropped.
- "factRefs": [] is only for a sentence with no factual claim, such as naming the artist and song.
- If you find no real story, return "facts": [] and "lines": []. A short track ID plays instead, which beats filler.

"year": the original release year only if a source states it, otherwise null.
"highlightPhrase": the key phrase of the story, copied exactly from one of your lines, 12-90 characters.

Return JSON only:
{
  "year": null,
  "hookDimension": "2-4 word label for the story's angle",
  "usedSegue": false,
  "highlightPhrase": "...",
  "facts": [
    {
      "claim": "...",
      "category": "studio_craft | sample_archaeology | sense_of_place | creative_tension | personnel_lineage | listening_cue",
      "sourceLabel": "...",
      "sourceUrl": "https://...",
      "confidence": "high | medium | low"
    }
  ],
  "lines": [
    { "text": "...", "factRefs": [0] }
  ]
}`;

    const liveRes = await callOpenAiResponses({
      bearerToken: creds.token,
      authMode: creds.mode,
      instructions: STYLE_CONTRACT,
      input: combinedPrompt,
      enableWebSearch: true,
      signal: opts.signal,
    });

    const parsed = extractJsonBlock<ParsedResearchOutput>(liveRes.text);
    // Distinguish transient JSON parse failure (retryable "minimal_id") from confirmed no-backstory ("live_research")
    if (!parsed) {
      const retryable = buildMinimalIdNote(enrichedTrack, opts.voiceId, "minimal_id");
      this.db.saveBroadcast(retryable);
      return retryable;
    }

    // Build strict whitelist of REAL URLs actually returned by OpenAI web_search
    const citedByKey = new Map<string, { title: string; url: string }>();
    for (const c of liveRes.urlCitations) {
      const key = normalizeUrlKey(c.url);
      if (key && !citedByKey.has(key)) {
        citedByKey.set(key, c);
      }
    }

    const rawFacts = Array.isArray(parsed.facts) ? parsed.facts : [];
    const usableFacts: VerifiedFact[] = [];
    const validFactIndices = new Set<number>();

    rawFacts.forEach((f, idx) => {
      if (!f || typeof f.claim !== "string" || f.claim.trim().length <= 8) return;
      const modelConf =
        f.confidence === "high" || f.confidence === "medium" ? f.confidence : "low";
      if (modelConf === "low") return;

      // Never launder citations: fact MUST match a real URL actually returned by web_search!
      const urlKey = normalizeUrlKey(f.sourceUrl);
      const matchedCitation = urlKey ? citedByKey.get(urlKey) : undefined;
      if (!matchedCitation) return;

      validFactIndices.add(idx);
      usableFacts.push({
        claim: f.claim.trim(),
        category:
          f.category && VALID_CATEGORIES.has(f.category) ? f.category : "studio_craft",
        sourceLabel:
          f.sourceLabel?.trim() ||
          matchedCitation.title ||
          fallbackSourceLabel(matchedCitation.url),
        sourceUrl: matchedCitation.url,
        confidence: modelConf,
      });
    });

    const groundedScript =
      usableFacts.length > 0
        ? assembleGroundedScript(parsed, validFactIndices, enrichedTrack)
        : "";
    const wordCount = groundedScript ? countWords(groundedScript) : 0;

    if (
      usableFacts.length === 0 ||
      wordCount < 8 ||
      NON_LATIN_SCRIPT_RE.test(groundedScript)
    ) {
      // Confirmed online lookup with insufficient verified evidence -> cache as Tier C `live_research`
      const minimal = buildMinimalIdNote(enrichedTrack, opts.voiceId, "live_research");
      this.db.saveBroadcast(minimal);
      return minimal;
    }

    // Only accept model-reported year when backed by verified search facts
    if (
      typeof parsed.year === "number" &&
      parsed.year >= 1900 &&
      parsed.year <= new Date().getFullYear() + 1 &&
      !enrichedTrack.year
    ) {
      enrichedTrack.year = parsed.year;
    }

    this.db.saveFactSheet({
      trackKey,
      artist: enrichedTrack.artist,
      title: cleanTitle,
      album: enrichedTrack.album,
      facts: usableFacts,
      updatedAt: new Date().toISOString(),
    });

    const capped = await capScriptLength({
      script: groundedScript,
      highlightPhrase: parsed.highlightPhrase,
      facts: rawFacts.flatMap((f, index) =>
        validFactIndices.has(index) ? [{ index, claim: f.claim!.trim() }] : []
      ),
      validFactIndices,
      track: enrichedTrack,
      rewrite: rewriteScript,
    });

    // Compute Tier strictly in code from verified fact strength
    const tier: StoryTier =
      usableFacts.some((f) => f.confidence === "high") && countWords(capped.script) >= 22
        ? "A"
        : "B";

    const note: BroadcastNote = {
      id: `note-${crypto.randomUUID().slice(0, 10)}`,
      trackKey,
      track: enrichedTrack,
      tier,
      hookDimension: parsed.hookDimension || "Liner Note",
      segueFrom:
        parsed.usedSegue && opts.previousNote
          ? `${opts.previousNote.track.artist} — ${normalizeTrackTitle(opts.previousNote.track.name)}`
          : undefined,
      script: capped.script,
      highlightPhrase: calibrateHighlightPhrase(capped.script, capped.highlightPhrase),
      verifiedFacts: usableFacts,
      voiceId: opts.voiceId,
      voiceSpeed: opts.voiceSpeed,
      accentPalette: pickAccentPalette(trackKey),
      sourceMode: "live_research",
      createdAt: new Date().toISOString(),
    };

    this.db.saveBroadcast(note);
    return note;
  }
}
