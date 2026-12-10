//! Research pipeline: turns a track into a verified, grounded BroadcastNote
//! (port of `server/research-pipeline.ts`, API v19).
//!
//! - A cached fact sheet goes to the offline scriptwriter (no web search).
//! - Otherwise one web_search call extracts facts and lines; every fact must cite a
//!   URL that web search actually returned, every sentence that states a fact must
//!   reference only verified facts, and the tier is computed in code.
//! - Scripts over [`MAX_SCRIPT_WORDS`] get one grounded rewrite.

pub(crate) mod jstext;
pub mod prompts;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, LazyLock};

use chrono::{Datelike, SecondsFormat};
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::keys::{make_track_key, normalize_track_title};
use crate::llm::{is_aborted, LlmClient, LlmRequest, OpenAiCredentials, UrlCitation};
use crate::types::{
    BroadcastNote, Confidence, FactCategory, SourceMode, SpotifyTrack, StoryTier, VerifiedFact,
    VoiceId,
};
use jstext::{is_http_url, is_js_space, js_trim, non_empty_str, str_field, truthy, utf16_len, WS};
use prompts::{
    fill, CAP_REWRITE_PROMPT_TEMPLATE, CATEGORY_GUIDANCE_TEMPLATE, KNOWN_ABOUT_TEMPLATE,
    LIVE_PROMPT_TEMPLATE, NO_SEGUE_CONTEXT, OFFLINE_PROMPT_TEMPLATE, PREV_CONTEXT_TEMPLATE,
    STYLE_CONTRACT,
};

/// Hard ceiling for a spoken script (~25s of speech).
pub const MAX_SCRIPT_WORDS: usize = 65;

static NON_LATIN_SCRIPT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\p{Script=Cyrillic}\p{Script=Arabic}\p{Script=Thai}\p{Script=Devanagari}]",
    )
    .unwrap()
});
static FENCED_JSON_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"```(?:[jJ][sS][oO][nN])?[{WS}]*([\s\S]*?)```")).unwrap()
});
static CITATION_LINK_IN_PARENS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\([{WS}]*\[[^\]]*\]\([^)]*\)[{WS}]*\)")).unwrap());
static MARKDOWN_LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]+)\]\((https?://[^)]+)\)").unwrap());
static BARE_URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"https?://[^{WS}]+")).unwrap());
static LENTICULAR_MARKER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"【[^】]*】").unwrap());
static NUMERIC_MARKER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[0-9]+\]").unwrap());
static BOLD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\*\*([^*]+)\*\*").unwrap());
static SPACE_BEFORE_PUNCT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"[{WS}]+([.,;:])")).unwrap());
static MULTI_SPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"[{WS}]{{2,}}")).unwrap());

const ACCENT_PALETTES: [[&str; 3]; 6] = [
    ["#7a4320", "#3b2c44", "#20333b"],
    ["#2a4959", "#4b4135", "#1b2832"],
    ["#2d3861", "#1f4752", "#3a2540"],
    ["#6e462d", "#283952", "#3d2229"],
    ["#2f4a3c", "#3a324d", "#1c2529"],
    ["#57333e", "#2b3e4f", "#241d26"],
];

// ---------------------------------------------------------------------------
// Persistence and options
// ---------------------------------------------------------------------------

/// A track's verified facts, reused for offline rewrites (mirrors `FactSheetRecord` in db.ts).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FactSheetRecord {
    pub track_key: String,
    pub artist: String,
    /// The normalized title.
    pub title: String,
    pub album: String,
    pub facts: Vec<VerifiedFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_context: Option<String>,
    pub updated_at: String,
}

/// What the pipeline reads and writes. The store module implements it.
pub trait ResearchStore: Send + Sync {
    fn get_fact_sheet(&self, track_key: &str) -> anyhow::Result<Option<FactSheetRecord>>;
    fn save_fact_sheet(&self, record: &FactSheetRecord) -> anyhow::Result<()>;
    fn get_latest_broadcast_for_track(
        &self,
        track_key: &str,
    ) -> anyhow::Result<Option<BroadcastNote>>;
    fn save_broadcast(&self, note: &BroadcastNote) -> anyhow::Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrepareMode {
    #[default]
    Live,
    Lookahead,
}

#[derive(Debug, Clone)]
pub struct PrepareOptions {
    pub track: SpotifyTrack,
    pub previous_note: Option<BroadcastNote>,
    pub recent_categories: Vec<FactCategory>,
    pub voice_id: VoiceId,
    pub voice_speed: Option<f64>,
    pub force_refresh: bool,
    /// Carried for the caller's bookkeeping; the pipeline behaves the same in both modes.
    pub mode: PrepareMode,
    pub cancel: Option<CancellationToken>,
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

/// True when `text` contains a script the English voice cannot read (CJK, Cyrillic, ...).
pub fn has_non_latin_script(text: &str) -> bool {
    NON_LATIN_SCRIPT_RE.is_match(text)
}

/// The snake_case name used in prompts and JSON.
pub fn category_name(category: FactCategory) -> &'static str {
    match category {
        FactCategory::StudioCraft => "studio_craft",
        FactCategory::SampleArchaeology => "sample_archaeology",
        FactCategory::SenseOfPlace => "sense_of_place",
        FactCategory::CreativeTension => "creative_tension",
        FactCategory::PersonnelLineage => "personnel_lineage",
        FactCategory::ListeningCue => "listening_cue",
    }
}

fn parse_category(name: &str) -> Option<FactCategory> {
    serde_json::from_value(Value::String(name.to_string())).ok()
}

/// `decodeURIComponent`: `None` on a malformed escape or invalid UTF-8.
fn decode_uri_component(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        let well_formed = bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
            && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit);
        if *b == b'%' && !well_formed {
            return None;
        }
    }
    percent_decode_str(s)
        .decode_utf8()
        .ok()
        .map(|c| c.into_owned())
}

/// Comparison key for a URL: lowercase host without `www.`, percent-decoded path
/// without trailing slashes; query and fragment dropped. `None` if not http(s).
pub fn normalize_url_key(raw_url: &str) -> Option<String> {
    let trimmed = js_trim(raw_url);
    if raw_url.is_empty() || !is_http_url(trimmed) {
        return None;
    }
    let u = Url::parse(trimmed).ok()?;
    let host = u.host_str().unwrap_or("").to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    // Decode so "Airplay_(album)" and "Airplay_%28album%29" match.
    let path = decode_uri_component(u.path()).unwrap_or_else(|| u.path().to_string());
    let clean = path.trim_end_matches('/');
    let clean = if clean.is_empty() { "/" } else { clean };
    Some(format!("{host}{clean}"))
}

fn fallback_source_label(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.strip_prefix("www.").unwrap_or(h).to_string())
        })
        .unwrap_or_else(|| "Source".to_string())
}

/// The first JSON object in `raw`, preferring a fenced ```json block.
pub fn extract_json_block(raw: &str) -> Option<Map<String, Value>> {
    let candidate = FENCED_JSON_RE
        .captures(raw)
        .and_then(|c| c.get(1))
        .map_or(raw, |m| m.as_str());
    let start = candidate.find('{')?;
    let end = candidate.rfind('}')?;
    if end <= start {
        return None;
    }
    match serde_json::from_str::<Value>(&candidate[start..=end]) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// Cleans model-generated display script (citation markers, links, Markdown) without
/// damaging real names containing `!` or Latin diacritics ("Panic! at the Disco", "Björk").
pub fn sanitize_display_script(raw: &str, track: &SpotifyTrack) -> String {
    let text = CITATION_LINK_IN_PARENS_RE.replace_all(raw, "");
    let text = MARKDOWN_LINK_RE.replace_all(&text, "${1}");
    let text = BARE_URL_RE.replace_all(&text, "");
    let text = LENTICULAR_MARKER_RE.replace_all(&text, "");
    let text = NUMERIC_MARKER_RE.replace_all(&text, "");
    let text = BOLD_RE.replace_all(&text, "${1}");
    let text = SPACE_BEFORE_PUNCT_RE.replace_all(&text, "${1}");
    let text = MULTI_SPACE_RE.replace_all(&text, " ");
    let text = js_trim(&text);

    let has_bang_in_meta =
        track.artist.contains('!') || track.name.contains('!') || track.album.contains('!');
    if has_bang_in_meta {
        text.to_string()
    } else {
        text.replace('!', ".")
    }
}

fn find_utf16(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    (from..=haystack.len() - needle.len()).find(|&i| haystack[i..i + needle.len()] == *needle)
}

/// Matches the model's highlight phrase against the final script, tolerating curly
/// quotes and case, and returns the script's own text. `None` unless it occurs exactly once.
pub fn calibrate_highlight_phrase(script: &str, candidate: Option<&str>) -> Option<String> {
    let candidate = candidate.filter(|c| !c.is_empty())?;
    if script.is_empty() {
        return None;
    }
    let clean = MARKDOWN_LINK_RE.replace_all(candidate, "${1}");
    let clean = BARE_URL_RE.replace_all(&clean, "");
    let clean = js_trim(&clean);
    let len = utf16_len(clean);
    if !(10..=110).contains(&len) {
        return None;
    }

    // Indices are UTF-16 offsets, as in the JavaScript original.
    let normalize = |s: &str| -> Vec<u16> {
        s.to_lowercase()
            .replace(['“', '”'], "\"")
            .replace(['‘', '’'], "'")
            .encode_utf16()
            .collect()
    };
    let norm_script = normalize(script);
    let norm_cand = normalize(clean);
    let first = find_utf16(&norm_script, &norm_cand, 0)?;
    // Only highlight when the phrase matches unambiguously once.
    if find_utf16(&norm_script, &norm_cand, first + 1).is_some() {
        return None;
    }
    let units: Vec<u16> = script.encode_utf16().collect();
    let end = (first + len).min(units.len());
    Some(String::from_utf16_lossy(&units[first.min(end)..end]))
}

/// One of six dark three-colour palettes, chosen by a stable hash of `seed`.
pub fn pick_accent_palette(seed: &str) -> [String; 3] {
    let hash = seed
        .encode_utf16()
        .fold(0u32, |h, c| h.wrapping_mul(31).wrapping_add(u32::from(c)));
    ACCENT_PALETTES[hash as usize % ACCENT_PALETTES.len()].map(str::to_string)
}

fn new_note_id() -> String {
    format!("note-{}", &uuid::Uuid::new_v4().to_string()[..10])
}

/// `new Date().toISOString()`.
fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// A Tier C note that only names the track; used when there is no verified story.
pub fn build_minimal_id_note(
    track: &SpotifyTrack,
    voice_id: VoiceId,
    source_mode: SourceMode,
) -> BroadcastNote {
    let clean_title = normalize_track_title(&track.name);
    let year_part = match track.year {
        Some(y) if y != 0 => format!(" from {y}"),
        _ => String::new(),
    };
    let non_latin_title = has_non_latin_script(&clean_title);
    let non_latin_artist = has_non_latin_script(&track.artist);
    let album_part = if !track.album.is_empty() && !has_non_latin_script(&track.album) {
        format!(", off {}", normalize_track_title(&track.album))
    } else {
        String::new()
    };

    let script = if !non_latin_title && !non_latin_artist {
        format!(
            "Now spinning{year_part}. {}, \"{clean_title}.\"",
            track.artist
        )
    } else if !non_latin_artist {
        format!(
            "Now spinning{year_part}. This is {}{album_part}.",
            track.artist
        )
    } else {
        format!("Now spinning{year_part}. Playing on Spotify.")
    };

    BroadcastNote {
        id: new_note_id(),
        track_key: make_track_key(&track.artist, &track.name),
        track: track.clone(),
        tier: StoryTier::C,
        hook_dimension: "Track ID".to_string(),
        segue_from: None,
        script,
        highlight_phrase: None,
        verified_facts: Vec::new(),
        voice_id,
        voice_speed: None,
        audio_url: None,
        audio_duration_sec: None,
        accent_palette: Some(pick_accent_palette(&format!(
            "{}:{clean_title}",
            track.artist
        ))),
        created_at: now_iso(),
        source_mode,
    }
}

/// `text.split(/\s+/).filter(Boolean).length`.
pub fn count_words(text: &str) -> usize {
    text.split(is_js_space).filter(|w| !w.is_empty()).count()
}

/// The `segueFrom` label a note gets when it links from `previous`
/// ("Artist — Clean Title"). A cached note whose label differs is stale.
pub fn expected_segue_label(previous: Option<&BroadcastNote>) -> Option<String> {
    previous.map(|p| {
        format!(
            "{} — {}",
            p.track.artist,
            normalize_track_title(&p.track.name)
        )
    })
}

/// Tier for a live-researched note: A needs a high-confidence fact and at least 22 words.
pub fn live_tier(facts: &[VerifiedFact], script: &str) -> StoryTier {
    if facts.iter().any(|f| f.confidence == Confidence::High) && count_words(script) >= 22 {
        StoryTier::A
    } else {
        StoryTier::B
    }
}

/// Tier for a note rewritten from a cached fact sheet: A if any fact is high-confidence.
pub fn cached_tier(facts: &[VerifiedFact]) -> StoryTier {
    if facts.iter().any(|f| f.confidence == Confidence::High) {
        StoryTier::A
    } else {
        StoryTier::B
    }
}

/// Joins the model's `lines`, keeping a sentence only if every fact it cites is
/// verified, and only if at least one grounded sentence survives. Falls back to a
/// flat `script` field. Empty when nothing usable remains.
fn assemble_grounded_script(
    lines: Option<&Value>,
    flat_script: Option<&Value>,
    valid_fact_indices: &HashSet<usize>,
    track: &SpotifyTrack,
) -> String {
    if let Some(lines) = lines.and_then(Value::as_array).filter(|l| !l.is_empty()) {
        let mut kept: Vec<&str> = Vec::new();
        let mut has_grounded_line = false;
        for line in lines {
            let Some(text) = str_field(line, "text") else {
                continue;
            };
            let text = js_trim(text);
            if text.is_empty() {
                continue;
            }
            let refs: Vec<f64> = line
                .get("factRefs")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_f64)
                        .filter(|n| n.is_finite() && n.fract() == 0.0)
                        .collect()
                })
                .unwrap_or_default();
            if refs.is_empty() {
                // A framing line with no factual claim (e.g. the artist and title).
                kept.push(text);
            } else if refs
                .iter()
                .all(|n| *n >= 0.0 && valid_fact_indices.contains(&(*n as usize)))
            {
                kept.push(text);
                has_grounded_line = true;
            }
            // Otherwise the sentence relies on a dropped or unverified fact: drop it.
        }
        if has_grounded_line && !kept.is_empty() {
            return sanitize_display_script(&kept.join(" "), track);
        }
    }

    match flat_script.and_then(Value::as_str) {
        Some(script) if !js_trim(script).is_empty() => sanitize_display_script(script, track),
        _ => String::new(),
    }
}

/// A verified fact as the rewrite prompt shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IndexedClaim {
    pub index: usize,
    pub claim: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CappedScript {
    pub script: String,
    pub highlight_phrase: Option<String>,
}

/// Enforces [`MAX_SCRIPT_WORDS`]: when the script overshoots, asks `rewrite` once
/// for a shorter version from the same verified facts, and keeps it only if it is
/// shorter, still grounded and Latin-script. Otherwise the original stands.
/// Only a cancellation ([`crate::llm::Aborted`]) is returned as an error.
pub async fn cap_script_length<F, Fut>(
    script: &str,
    highlight_phrase: Option<&str>,
    facts: &[IndexedClaim],
    valid_fact_indices: &HashSet<usize>,
    track: &SpotifyTrack,
    rewrite: F,
) -> anyhow::Result<CappedScript>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = anyhow::Result<String>>,
{
    let original = CappedScript {
        script: script.to_string(),
        highlight_phrase: highlight_phrase.map(str::to_string),
    };
    let words = count_words(script);
    if words <= MAX_SCRIPT_WORDS {
        return Ok(original);
    }

    let facts_json = serde_json::to_string_pretty(facts)?;
    let prompt = fill(
        CAP_REWRITE_PROMPT_TEMPLATE,
        &[
            ("words", &words.to_string()),
            ("max_words", &MAX_SCRIPT_WORDS.to_string()),
            ("target_words", &(MAX_SCRIPT_WORDS - 10).to_string()),
            ("script", script),
            ("facts_json", &facts_json),
        ],
    );

    let raw = match rewrite(prompt).await {
        Ok(raw) => raw,
        Err(err) if is_aborted(&err) => return Err(err),
        Err(_) => return Ok(original),
    };
    let Some(parsed) = extract_json_block(&raw) else {
        return Ok(original);
    };
    let shorter = assemble_grounded_script(parsed.get("lines"), None, valid_fact_indices, track);
    if shorter.is_empty() || count_words(&shorter) >= words || has_non_latin_script(&shorter) {
        return Ok(original);
    }
    Ok(CappedScript {
        script: shorter,
        highlight_phrase: parsed
            .get("highlightPhrase")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// A cached fact as the offline prompt shows it (key order matters for the prompt text).
#[derive(Serialize)]
struct OfflineFact<'a> {
    index: usize,
    claim: &'a str,
    category: FactCategory,
    #[serde(rename = "sourceLabel")]
    source_label: &'a str,
}

// ---------------------------------------------------------------------------
// Pipeline
// ---------------------------------------------------------------------------

pub struct ResearchPipeline {
    store: Arc<dyn ResearchStore>,
    credentials: Arc<dyn OpenAiCredentials>,
    llm: Arc<dyn LlmClient>,
}

impl ResearchPipeline {
    pub fn new(
        store: Arc<dyn ResearchStore>,
        credentials: Arc<dyn OpenAiCredentials>,
        llm: Arc<dyn LlmClient>,
    ) -> Self {
        Self {
            store,
            credentials,
            llm,
        }
    }

    /// Produces a verified BroadcastNote and saves it. Without credentials, returns
    /// the track's latest saved note or a minimal track ID.
    pub async fn prepare_broadcast_for_track(
        &self,
        opts: PrepareOptions,
    ) -> anyhow::Result<BroadcastNote> {
        let track_key = make_track_key(&opts.track.artist, &opts.track.name);
        let clean_title = normalize_track_title(&opts.track.name);
        let mut track = opts.track.clone();

        let Ok((token, auth_mode)) = self.credentials.bearer().await else {
            if let Some(existing) = self.store.get_latest_broadcast_for_track(&track_key)? {
                return Ok(existing);
            }
            let minimal = build_minimal_id_note(&track, opts.voice_id, SourceMode::MinimalId);
            self.store.save_broadcast(&minimal)?;
            return Ok(minimal);
        };

        let request = |input: String, enable_web_search: bool| LlmRequest {
            bearer_token: token.clone(),
            auth_mode,
            instructions: STYLE_CONTRACT.to_string(),
            input,
            enable_web_search,
            model: None,
            cancel: opts.cancel.clone(),
        };
        let rewrite = |prompt: String| {
            let req = request(prompt, false);
            async move { Ok(self.llm.respond(req).await?.text) }
        };

        let category_guidance = if opts.recent_categories.is_empty() {
            String::new()
        } else {
            let names: Vec<&str> = opts
                .recent_categories
                .iter()
                .map(|c| category_name(*c))
                .collect();
            fill(
                CATEGORY_GUIDANCE_TEMPLATE,
                &[("recent_categories", &names.join(", "))],
            )
        };

        let previous = opts.previous_note.as_ref();
        let prev_context = match previous.filter(|p| p.track_key != track_key) {
            Some(prev) => {
                let known_about = match prev.verified_facts.first() {
                    Some(f) if !f.claim.is_empty() => {
                        fill(KNOWN_ABOUT_TEMPLATE, &[("claim", &f.claim)])
                    }
                    _ => String::new(),
                };
                fill(
                    PREV_CONTEXT_TEMPLATE,
                    &[
                        ("prev_artist", &prev.track.artist),
                        ("prev_title", &normalize_track_title(&prev.track.name)),
                        ("known_about", &known_about),
                    ],
                )
            }
            None => NO_SEGUE_CONTEXT.to_string(),
        };
        let segue_from = |parsed: &Map<String, Value>| {
            if truthy(parsed.get("usedSegue")) {
                expected_segue_label(previous)
            } else {
                None
            }
        };
        let hook_dimension = |parsed: &Map<String, Value>| {
            parsed
                .get("hookDimension")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Liner Note")
                .to_string()
        };
        let album = if track.album.is_empty() {
            "Unknown".to_string()
        } else {
            track.album.clone()
        };
        let year = track
            .year
            .map_or_else(|| "Unknown".to_string(), |y| y.to_string());

        let cached_sheet = if opts.force_refresh {
            None
        } else {
            self.store.get_fact_sheet(&track_key)?
        };
        let usable_cached: Vec<VerifiedFact> = cached_sheet
            .map(|s| s.facts)
            .unwrap_or_default()
            .into_iter()
            .filter(|f| {
                matches!(f.confidence, Confidence::High | Confidence::Medium)
                    && f.source_url.as_deref().is_some_and(|u| !u.is_empty())
            })
            .collect();

        // Fast path: cached verified fact sheet -> offline scriptwriter, no web search.
        if !usable_cached.is_empty() {
            let offline_facts: Vec<OfflineFact> = usable_cached
                .iter()
                .enumerate()
                .map(|(index, f)| OfflineFact {
                    index,
                    claim: &f.claim,
                    category: f.category,
                    source_label: &f.source_label,
                })
                .collect();
            let prompt = fill(
                OFFLINE_PROMPT_TEMPLATE,
                &[
                    ("clean_title", &clean_title),
                    ("artist", &track.artist),
                    ("album", &album),
                    ("year", &year),
                    ("category_guidance", &category_guidance),
                    ("prev_context", &prev_context),
                    ("facts_json", &serde_json::to_string_pretty(&offline_facts)?),
                ],
            );
            let res = self.llm.respond(request(prompt, false)).await?;

            if let Some(parsed) = extract_json_block(&res.text) {
                let valid: HashSet<usize> = (0..usable_cached.len()).collect();
                let assembled = assemble_grounded_script(
                    parsed.get("lines"),
                    parsed.get("script"),
                    &valid,
                    &track,
                );
                if !assembled.is_empty() && !has_non_latin_script(&assembled) {
                    let claims: Vec<IndexedClaim> = usable_cached
                        .iter()
                        .enumerate()
                        .map(|(index, f)| IndexedClaim {
                            index,
                            claim: f.claim.clone(),
                        })
                        .collect();
                    let capped = cap_script_length(
                        &assembled,
                        parsed.get("highlightPhrase").and_then(Value::as_str),
                        &claims,
                        &valid,
                        &track,
                        rewrite,
                    )
                    .await?;
                    let note = BroadcastNote {
                        id: new_note_id(),
                        track_key: track_key.clone(),
                        track: track.clone(),
                        tier: cached_tier(&usable_cached),
                        hook_dimension: hook_dimension(&parsed),
                        segue_from: segue_from(&parsed),
                        highlight_phrase: calibrate_highlight_phrase(
                            &capped.script,
                            capped.highlight_phrase.as_deref(),
                        ),
                        script: capped.script,
                        verified_facts: usable_cached,
                        voice_id: opts.voice_id,
                        voice_speed: opts.voice_speed,
                        audio_url: None,
                        audio_duration_sec: None,
                        accent_palette: Some(pick_accent_palette(&track_key)),
                        created_at: now_iso(),
                        source_mode: SourceMode::LiveResearch,
                    };
                    self.store.save_broadcast(&note)?;
                    return Ok(note);
                }
            }
        }

        // Live web_search fact extraction + grounded line-level script.
        let prompt = fill(
            LIVE_PROMPT_TEMPLATE,
            &[
                ("spotify_title", &track.name),
                ("clean_title", &clean_title),
                ("artist", &track.artist),
                ("album", &album),
                ("year", &year),
                ("category_guidance", &category_guidance),
                ("prev_context", &prev_context),
            ],
        );
        let live = self.llm.respond(request(prompt, true)).await?;

        // Unparseable output is a transient failure: a retryable minimal_id note.
        let Some(parsed) = extract_json_block(&live.text) else {
            let retryable = build_minimal_id_note(&track, opts.voice_id, SourceMode::MinimalId);
            self.store.save_broadcast(&retryable)?;
            return Ok(retryable);
        };

        let (usable_facts, valid_fact_indices, claims) =
            verify_facts(parsed.get("facts"), &live.url_citations);

        let grounded_script = if usable_facts.is_empty() {
            String::new()
        } else {
            assemble_grounded_script(
                parsed.get("lines"),
                parsed.get("script"),
                &valid_fact_indices,
                &track,
            )
        };
        if usable_facts.is_empty()
            || count_words(&grounded_script) < 8
            || has_non_latin_script(&grounded_script)
        {
            // A confirmed lookup without enough verified evidence: a Tier C live_research note.
            let minimal = build_minimal_id_note(&track, opts.voice_id, SourceMode::LiveResearch);
            self.store.save_broadcast(&minimal)?;
            return Ok(minimal);
        }

        // Accept the model's year only alongside verified facts, and never over Spotify's.
        if let Some(y) = parsed.get("year").and_then(Value::as_f64) {
            let max_year = f64::from(chrono::Local::now().year() + 1);
            if (1900.0..=max_year).contains(&y) && track.year.unwrap_or(0) == 0 {
                track.year = Some(y as i32);
            }
        }

        self.store.save_fact_sheet(&FactSheetRecord {
            track_key: track_key.clone(),
            artist: track.artist.clone(),
            title: clean_title.clone(),
            album: track.album.clone(),
            facts: usable_facts.clone(),
            summary_context: None,
            updated_at: now_iso(),
        })?;

        let capped = cap_script_length(
            &grounded_script,
            parsed.get("highlightPhrase").and_then(Value::as_str),
            &claims,
            &valid_fact_indices,
            &track,
            rewrite,
        )
        .await?;

        let note = BroadcastNote {
            id: new_note_id(),
            track_key: track_key.clone(),
            track,
            tier: live_tier(&usable_facts, &capped.script),
            hook_dimension: hook_dimension(&parsed),
            segue_from: segue_from(&parsed),
            highlight_phrase: calibrate_highlight_phrase(
                &capped.script,
                capped.highlight_phrase.as_deref(),
            ),
            script: capped.script,
            verified_facts: usable_facts,
            voice_id: opts.voice_id,
            voice_speed: opts.voice_speed,
            audio_url: None,
            audio_duration_sec: None,
            accent_palette: Some(pick_accent_palette(&track_key)),
            created_at: now_iso(),
            source_mode: SourceMode::LiveResearch,
        };
        self.store.save_broadcast(&note)?;
        Ok(note)
    }
}

/// Keeps a model fact only if its claim is substantive, its confidence is high or
/// medium, and its `sourceUrl` matches (by [`normalize_url_key`]) a URL web search
/// actually returned; the cited URL replaces the model's copy. Returns the facts,
/// their original indices, and the indexed claims for the rewrite prompt.
fn verify_facts(
    raw_facts: Option<&Value>,
    citations: &[UrlCitation],
) -> (Vec<VerifiedFact>, HashSet<usize>, Vec<IndexedClaim>) {
    let mut cited_by_key: HashMap<String, &UrlCitation> = HashMap::new();
    for c in citations {
        if let Some(key) = normalize_url_key(&c.url) {
            cited_by_key.entry(key).or_insert(c);
        }
    }

    let mut facts = Vec::new();
    let mut valid = HashSet::new();
    let mut claims = Vec::new();
    for (idx, f) in raw_facts
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let Some(claim) = str_field(f, "claim").map(js_trim) else {
            continue;
        };
        if utf16_len(claim) <= 8 {
            continue;
        }
        let confidence = match str_field(f, "confidence") {
            Some("high") => Confidence::High,
            Some("medium") => Confidence::Medium,
            _ => continue,
        };
        // Never launder citations: the fact must match a URL web search returned.
        let Some(matched) = str_field(f, "sourceUrl")
            .and_then(normalize_url_key)
            .and_then(|k| cited_by_key.get(&k).copied())
        else {
            continue;
        };

        valid.insert(idx);
        claims.push(IndexedClaim {
            index: idx,
            claim: claim.to_string(),
        });
        let source_label = non_empty_str(f, "sourceLabel")
            .map(js_trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| Some(matched.title.clone()).filter(|t| !t.is_empty()))
            .unwrap_or_else(|| fallback_source_label(&matched.url));
        facts.push(VerifiedFact {
            claim: claim.to_string(),
            category: str_field(f, "category")
                .and_then(parse_category)
                .unwrap_or(FactCategory::StudioCraft),
            source_label,
            source_url: Some(matched.url.clone()),
            confidence,
        });
    }
    (facts, valid, claims)
}

#[cfg(test)]
mod tests;
