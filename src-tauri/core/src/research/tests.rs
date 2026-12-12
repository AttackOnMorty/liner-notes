use super::*;
use crate::llm::{Aborted, LlmResponse};
use async_trait::async_trait;
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Mutex;

fn track(id: &str, name: &str, artist: &str, album: &str, year: Option<i32>) -> SpotifyTrack {
    SpotifyTrack {
        id: id.into(),
        name: name.into(),
        artist: artist.into(),
        album: album.into(),
        artwork_url: None,
        spotify_url: None,
        duration_sec: 240.0,
        year,
        native_subtitle: None,
    }
}

fn fact(claim: &str, confidence: Confidence, url: &str) -> VerifiedFact {
    VerifiedFact {
        claim: claim.into(),
        category: FactCategory::CreativeTension,
        source_label: "Pitchfork".into(),
        source_url: Some(url.into()),
        confidence,
    }
}

// --- Ported from tests/sideband.test.ts: "Anti-hallucination research helpers" ---

#[test]
fn extracts_json_from_fenced_blocks_and_builds_clean_tier_c_minimal_ids() {
    let parsed =
        extract_json_block("Here is the output:\n```json\n{\"facts\": [\"verified\"]}\n```")
            .unwrap();
    assert_eq!(parsed["facts"], json!(["verified"]));

    let minimal = build_minimal_id_note(
        &track(
            "t1",
            "Lamp - 2011 Remaster",
            "Haruka Nakamura",
            "Grace",
            Some(2008),
        ),
        VoiceId::FishAdrian,
        SourceMode::MinimalId,
    );
    assert_eq!(minimal.tier, StoryTier::C);
    assert!(minimal.script.contains("Haruka Nakamura"));
    assert!(minimal.script.contains("\"Lamp.\""));
    assert!(!minimal.script.contains("Remaster"));
    assert!(!minimal.script.contains('!'));
    assert_eq!(
        minimal.script,
        "Now spinning from 2008. Haruka Nakamura, \"Lamp.\""
    );
    assert_eq!(minimal.source_mode, SourceMode::MinimalId);
    assert!(minimal.id.starts_with("note-") && minimal.id.len() == 15);
    assert_eq!(pick_accent_palette("Haruka Nakamura::Lamp").len(), 3);

    // Preserves Latin diacritics instead of treating them as non-Latin.
    let bjork = build_minimal_id_note(
        &track("t2", "Jóga", "Björk", "Homogenic", Some(1997)),
        VoiceId::FishAdrian,
        SourceMode::LiveResearch,
    );
    assert!(bjork.script.contains("Björk"));
    assert!(bjork.script.contains("Jóga"));
    assert_eq!(bjork.source_mode, SourceMode::LiveResearch);

    // Handles CJK cleanly without filler or an invented country.
    let cjk = build_minimal_id_note(
        &track("t3", "深夜", "某乐队", "", Some(2024)),
        VoiceId::FishAdrian,
        SourceMode::LiveResearch,
    );
    assert!(!cjk.script.contains("breathe"));
    assert!(!cjk.script.contains("out of"));
    assert!(cjk.script.contains("2024"));
    assert_eq!(cjk.script, "Now spinning from 2024. Playing on Spotify.");

    let latin_artist = build_minimal_id_note(
        &track("t4", "晴天", "Jay Chou", "Ye Hui Mei (Remastered)", None),
        VoiceId::FishAdrian,
        SourceMode::MinimalId,
    );
    assert_eq!(
        latin_artist.script,
        "Now spinning. This is Jay Chou, off Ye Hui Mei."
    );
}

#[test]
fn normalizes_track_keys_sanitizes_display_text_and_calibrates_highlights_and_urls() {
    assert_eq!(normalize_track_title("Time - 2011 Remaster"), "Time");
    assert_eq!(
        normalize_track_title("Get Lucky (feat. Pharrell Williams)"),
        "Get Lucky"
    );
    assert_eq!(
        make_track_key("Daft Punk, Pharrell Williams", "Get Lucky (Radio Edit)"),
        make_track_key("Daft Punk", "Get Lucky")
    );

    let panic_track = track(
        "p1",
        "I Write Sins Not Tragedies",
        "Panic! at the Disco",
        "A Fever You Can't Sweat Out",
        None,
    );
    let cleaned = sanitize_display_script(
        "Recorded in Las Vegas ([pitchfork.com](https://pitchfork.com/a))【4:0†source】 by Panic! at the Disco.",
        &panic_track,
    );
    assert_eq!(cleaned, "Recorded in Las Vegas by Panic! at the Disco.");

    let hl = calibrate_highlight_phrase(
        "She recorded \"without a click track\" in the mountains.",
        Some("“without a click track”"),
    );
    assert_eq!(hl.as_deref(), Some("\"without a click track\""));

    assert_eq!(
        normalize_url_key("https://www.Pitchfork.com/reviews/123/?utm_source=x").as_deref(),
        Some("pitchfork.com/reviews/123")
    );
    // A cited URL and the model's copy of it may differ only in percent-encoding.
    assert_eq!(
        normalize_url_key("https://en.wikipedia.org/wiki/Airplay_(album)"),
        normalize_url_key("https://en.wikipedia.org/wiki/Airplay_%28album%29")
    );
    assert!(normalize_url_key("https://en.wikipedia.org/wiki/Airplay_(album)").is_some());
}

// --- Further helper coverage ---

#[test]
fn sanitize_removes_markers_and_softens_exclamations() {
    let t = track("x", "Song", "Artist", "Album", None);
    assert_eq!(
        sanitize_display_script(
            "A **bold** claim [1] , see [the page](https://x.example/a) and https://y.example/b !",
            &t
        ),
        "A bold claim, see the page and ."
    );
}

#[test]
fn highlight_needs_one_unambiguous_match_of_sensible_length() {
    let script = "It was cut live in one take. It was cut live in one take.";
    assert_eq!(
        calibrate_highlight_phrase(script, Some("cut live in one take")),
        None
    );
    assert_eq!(
        calibrate_highlight_phrase("short text here", Some("short")),
        None
    );
    assert_eq!(calibrate_highlight_phrase("abc", None), None);
    assert_eq!(
        calibrate_highlight_phrase("They Recorded It At Night.", Some("recorded it at night"))
            .as_deref(),
        Some("Recorded It At Night")
    );
}

#[test]
fn url_keys_keep_raw_paths_with_malformed_escapes_and_reject_non_http() {
    assert_eq!(
        normalize_url_key("https://example.com/a%zz/").as_deref(),
        Some("example.com/a%zz")
    );
    assert_eq!(
        normalize_url_key("https://example.com").as_deref(),
        Some("example.com/")
    );
    assert_eq!(
        normalize_url_key("  HTTPS://WWW.Example.com/x/// ").as_deref(),
        Some("example.com/x")
    );
    assert_eq!(normalize_url_key("ftp://example.com/x"), None);
    assert_eq!(normalize_url_key(""), None);
}

#[test]
fn accent_palette_hash_matches_javascript() {
    // Indices computed with Node from the v19 loop.
    assert_eq!(pick_accent_palette("Haruka Nakamura::Lamp")[0], "#2f4a3c");
    assert_eq!(
        pick_accent_palette("talking heads::this must be the place")[0],
        "#2a4959"
    );
    assert_eq!(pick_accent_palette("周杰伦::晴天😀")[0], "#2f4a3c");
}

#[test]
fn counts_words_and_flags_non_latin_scripts() {
    assert_eq!(count_words("  one two\n\tthree  "), 3);
    assert_eq!(count_words(""), 0);
    assert!(has_non_latin_script("Yorushika ヨルシカ"));
    assert!(has_non_latin_script("Кино"));
    assert!(!has_non_latin_script("Sigur Rós, Björk"));
}

#[test]
fn computes_tiers_in_code() {
    let high = fact(
        "A high-confidence fact here.",
        Confidence::High,
        "https://a.example",
    );
    let medium = fact(
        "A medium-confidence fact here.",
        Confidence::Medium,
        "https://b.example",
    );
    let long_script = vec!["word"; 22].join(" ");
    let short_script = vec!["word"; 21].join(" ");
    assert_eq!(
        live_tier(&[high.clone(), medium.clone()], &long_script, StoryLanguage::En),
        StoryTier::A
    );
    assert_eq!(
        live_tier(std::slice::from_ref(&high), &short_script, StoryLanguage::En),
        StoryTier::B
    );
    assert_eq!(
        live_tier(std::slice::from_ref(&medium), &long_script, StoryLanguage::En),
        StoryTier::B
    );
    assert_eq!(cached_tier(std::slice::from_ref(&high)), StoryTier::A);
    assert_eq!(cached_tier(&[medium]), StoryTier::B);
}

#[test]
fn grounded_assembly_drops_unverified_sentences_and_needs_one_grounded_line() {
    let t = track("x", "Song", "Artist", "Album", None);
    let valid: HashSet<usize> = [0, 2].into_iter().collect();
    let lines = json!([
        { "text": " Verified one. ", "factRefs": [0] },
        { "text": "Unverified.", "factRefs": [1] },
        { "text": "Mixed.", "factRefs": [0, 1] },
        { "text": "Artist, Song.", "factRefs": [] },
        { "text": "Gap index.", "factRefs": [2.0] },
        { "text": 5 },
        null
    ]);
    assert_eq!(
        assemble_grounded_script(Some(&lines), None, &valid, &t),
        "Verified one. Artist, Song. Gap index."
    );
    let only_framing = json!([{ "text": "Artist, Song.", "factRefs": [] }]);
    assert_eq!(
        assemble_grounded_script(Some(&only_framing), None, &valid, &t),
        ""
    );
    let flat = json!("Flat script!");
    assert_eq!(
        assemble_grounded_script(Some(&only_framing), Some(&flat), &valid, &t),
        "Flat script."
    );
}

// --- Ported from tests/sideband.test.ts: "Spoken script length ceiling" ---

fn th_track() -> SpotifyTrack {
    track(
        "spotify:track:th",
        "This Must Be the Place (Naive Melody)",
        "Talking Heads",
        "Speaking in Tongues",
        None,
    )
}

fn th_facts() -> Vec<IndexedClaim> {
    vec![
        IndexedClaim {
            index: 0,
            claim: "The band swapped instruments while recording it.".into(),
        },
        IndexedClaim {
            index: 1,
            claim: "David Byrne called it his first straight love song.".into(),
        },
    ]
}

fn long_script() -> String {
    (0..80)
        .map(|i| format!("word{i}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn both_valid() -> HashSet<usize> {
    [0, 1].into_iter().collect()
}

#[tokio::test]
async fn leaves_scripts_within_the_ceiling_alone_without_calling_the_model() {
    let calls = Mutex::new(0);
    let script =
        "Talking Heads swapped instruments for this one. Talking Heads, This Must Be the Place.";
    let res = cap_script_length(
        script,
        Some("swapped instruments"),
        &th_facts(),
        &both_valid(),
        &th_track(),
        StoryLanguage::En,
        |_| {
            *calls.lock().unwrap() += 1;
            async { Ok("{}".to_string()) }
        },
    )
    .await
    .unwrap();
    assert_eq!(res.script, script);
    assert_eq!(res.highlight_phrase.as_deref(), Some("swapped instruments"));
    assert_eq!(*calls.lock().unwrap(), 0);
}

#[tokio::test]
async fn uses_a_shorter_grounded_rewrite_when_the_script_overshoots() {
    let prompts = Mutex::new(Vec::new());
    let res = cap_script_length(&long_script(), None, &th_facts(), &both_valid(), &th_track(), StoryLanguage::En, |p| {
        prompts.lock().unwrap().push(p);
        async {
            Ok(json!({
                "highlightPhrase": "swapped instruments on purpose",
                "lines": [
                    { "text": "Talking Heads swapped instruments on purpose for this one.", "factRefs": [0] },
                    { "text": "Talking Heads, This Must Be the Place.", "factRefs": [] }
                ]
            })
            .to_string())
        }
    })
    .await
    .unwrap();
    let prompts = prompts.into_inner().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(count_words(&res.script) <= MAX_SCRIPT_WORDS);
    assert_eq!(
        res.highlight_phrase.as_deref(),
        Some("swapped instruments on purpose")
    );
    assert!(prompts[0].starts_with(
        "This spoken note is 80 words; it must be 65 or fewer. Rewrite it to about 55 words."
    ));
    assert!(prompts[0].contains(
        "FACTS (cite by index; copy the index values exactly, gaps included):\n[\n  {\n    \"index\": 0,\n    \"claim\": \"The band swapped instruments while recording it.\"\n  },"
    ));
}

#[tokio::test]
async fn keeps_the_original_when_the_rewrite_cites_no_verified_fact_or_fails() {
    let ungrounded = cap_script_length(
        &long_script(),
        None,
        &th_facts(),
        &both_valid(),
        &th_track(),
        StoryLanguage::En,
        |_| async {
            Ok(
                json!({ "lines": [{ "text": "An invented detail.", "factRefs": [7] }] })
                    .to_string(),
            )
        },
    )
    .await
    .unwrap();
    assert_eq!(ungrounded.script, long_script());

    let failed = cap_script_length(
        &long_script(),
        None,
        &th_facts(),
        &both_valid(),
        &th_track(),
        StoryLanguage::En,
        |_| async { Err(anyhow::anyhow!("network down")) },
    )
    .await
    .unwrap();
    assert_eq!(failed.script, long_script());

    let aborted = cap_script_length(
        &long_script(),
        None,
        &th_facts(),
        &both_valid(),
        &th_track(),
        StoryLanguage::En,
        |_| async { Err(Aborted.into()) },
    )
    .await;
    assert!(aborted.is_err_and(|e| is_aborted(&e)));
}

// --- Pipeline with fakes ---

struct FakeCreds(bool);

#[async_trait]
impl OpenAiCredentials for FakeCreds {
    async fn bearer(&self) -> anyhow::Result<String> {
        if self.0 {
            Ok("secret-token".into())
        } else {
            anyhow::bail!("not signed in")
        }
    }
}

#[derive(Default)]
struct FakeLlm {
    replies: Mutex<VecDeque<LlmResponse>>,
    requests: Mutex<Vec<LlmRequest>>,
}

impl FakeLlm {
    fn with(replies: Vec<(Value, Vec<&str>)>) -> Arc<Self> {
        let llm = Self::default();
        for (body, urls) in replies {
            llm.replies.lock().unwrap().push_back(LlmResponse {
                text: format!("```json\n{body}\n```"),
                url_citations: urls
                    .into_iter()
                    .map(|u| UrlCitation {
                        title: "Cited Title".into(),
                        url: u.into(),
                    })
                    .collect(),
                model: "fake".into(),
            });
        }
        Arc::new(llm)
    }

    fn requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmClient for FakeLlm {
    async fn respond(&self, request: LlmRequest) -> anyhow::Result<LlmResponse> {
        self.requests.lock().unwrap().push(request);
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("no scripted reply"))
    }
}

#[derive(Default)]
struct MemStore {
    sheets: Mutex<HashMap<String, FactSheetRecord>>,
    broadcasts: Mutex<Vec<BroadcastNote>>,
}

impl ResearchStore for MemStore {
    fn get_fact_sheet(&self, track_key: &str) -> anyhow::Result<Option<FactSheetRecord>> {
        Ok(self.sheets.lock().unwrap().get(track_key).cloned())
    }
    fn save_fact_sheet(&self, record: &FactSheetRecord) -> anyhow::Result<()> {
        self.sheets
            .lock()
            .unwrap()
            .insert(record.track_key.clone(), record.clone());
        Ok(())
    }
    fn get_latest_broadcast_for_track(
        &self,
        track_key: &str,
        voice: VoiceId,
    ) -> anyhow::Result<Option<BroadcastNote>> {
        Ok(self
            .broadcasts
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|n| n.track_key == track_key && n.voice_id == voice)
            .cloned())
    }
    fn save_broadcast(&self, note: &BroadcastNote) -> anyhow::Result<()> {
        self.broadcasts.lock().unwrap().push(note.clone());
        Ok(())
    }
}

fn airplay() -> SpotifyTrack {
    track(
        "a1",
        "Should We Ever Part - 2008 Remaster",
        "Airplay",
        "Airplay",
        Some(2008),
    )
}

fn options(track: SpotifyTrack) -> PrepareOptions {
    PrepareOptions {
        track,
        recent_categories: Vec::new(),
        voice_id: VoiceId::FishAdrian,
        force_refresh: false,
        mode: PrepareMode::Live,
        cancel: None,
    }
}

const STORY_LINE: &str =
    "David Foster and Jay Graydon built Airplay as a studio project after years of session work for other artists.";

fn live_reply() -> Value {
    json!({
        "year": 1980,
        "hookDimension": "Session Pros",
        "highlightPhrase": "built Airplay as a studio project",
        "facts": [
            { "claim": "David Foster and Jay Graydon formed Airplay as a studio project.",
              "category": "personnel_lineage", "sourceLabel": " Wikipedia ",
              "sourceUrl": "https://en.wikipedia.org/wiki/Airplay_%28album%29", "confidence": "high" },
            { "claim": "The album was recorded in a single weekend in Paris.",
              "category": "sense_of_place", "sourceLabel": "Made Up",
              "sourceUrl": "https://not-cited.example/paris", "confidence": "high" },
            { "claim": "Graydon played most of the guitar parts himself.",
              "category": "not_a_category", "sourceUrl": "https://www.jaygraydon.com/airplay/",
              "confidence": "medium" },
            { "claim": "Short.", "sourceUrl": "https://www.jaygraydon.com/airplay/", "confidence": "high" },
            { "claim": "A guess about the drummer that nobody confirmed.",
              "sourceUrl": "https://www.jaygraydon.com/airplay/", "confidence": "low" }
        ],
        "lines": [
            { "text": STORY_LINE, "factRefs": [0] },
            { "text": "They cut it in a single weekend in Paris.", "factRefs": [1] },
            { "text": "Jay Graydon handled the guitars.", "factRefs": [2] },
            { "text": "Airplay, Should We Ever Part.", "factRefs": [] }
        ]
    })
}

#[tokio::test]
async fn live_path_keeps_only_facts_whose_url_web_search_returned() {
    let store = Arc::new(MemStore::default());
    let llm = FakeLlm::with(vec![(
        live_reply(),
        vec![
            "https://en.wikipedia.org/wiki/Airplay_(album)",
            "https://jaygraydon.com/airplay",
        ],
    )]);
    let pipeline = ResearchPipeline::new(store.clone(), Arc::new(FakeCreds(true)), llm.clone());

    let note = pipeline
        .prepare_broadcast_for_track(options(airplay()))
        .await
        .unwrap();

    let reqs = llm.requests();
    assert_eq!(reqs.len(), 1, "a script under the ceiling needs no rewrite");
    assert!(reqs[0].enable_web_search);
    assert_eq!(reqs[0].instructions, STYLE_CONTRACT);
    assert_eq!(reqs[0].bearer_token, "secret-token");
    assert!(reqs[0]
        .input
        .starts_with("Find the best verified story behind this recording"));
    assert!(reqs[0].input.contains(
        "Spotify title as shown: \"Should We Ever Part - 2008 Remaster\"\nTitle: \"Should We Ever Part\"\nArtist: \"Airplay\"\nAlbum: \"Airplay\"\nSpotify year: 2008 (may be"
    ));
    assert!(reqs[0]
        .input
        .contains("not the original release)\n\n\nRESEARCH"));

    // The uncited Paris fact, the short claim and the low-confidence guess are gone.
    let claims: Vec<&str> = note
        .verified_facts
        .iter()
        .map(|f| f.claim.as_str())
        .collect();
    assert_eq!(
        claims,
        vec![
            "David Foster and Jay Graydon formed Airplay as a studio project.",
            "Graydon played most of the guitar parts himself."
        ]
    );
    let first = &note.verified_facts[0];
    assert_eq!(
        first.source_url.as_deref(),
        Some("https://en.wikipedia.org/wiki/Airplay_(album)")
    );
    assert_eq!(first.source_label, "Wikipedia");
    assert_eq!(first.category, FactCategory::PersonnelLineage);
    let second = &note.verified_facts[1];
    assert_eq!(second.source_label, "Cited Title");
    assert_eq!(second.category, FactCategory::StudioCraft);
    assert_eq!(
        second.source_url.as_deref(),
        Some("https://jaygraydon.com/airplay")
    );

    assert_eq!(
        note.script,
        format!("{STORY_LINE} Jay Graydon handled the guitars. Airplay, Should We Ever Part.")
    );
    assert_eq!(note.tier, StoryTier::A);
    assert_eq!(note.source_mode, SourceMode::LiveResearch);
    assert_eq!(note.hook_dimension, "Session Pros");
    assert_eq!(
        note.highlight_phrase.as_deref(),
        Some("built Airplay as a studio project")
    );
    assert_eq!(
        note.track.year,
        Some(2008),
        "Spotify's year is never overwritten"
    );
    assert_eq!(
        note.accent_palette,
        Some(pick_accent_palette(&note.track_key))
    );

    let sheet = store
        .get_fact_sheet(&note.track_key)
        .unwrap()
        .expect("fact sheet saved");
    assert_eq!(sheet.title, "Should We Ever Part");
    assert_eq!(sheet.facts, note.verified_facts);
    assert_eq!(
        store
            .get_latest_broadcast_for_track(&note.track_key, note.voice_id)
            .unwrap(),
        Some(note)
    );
}

#[tokio::test]
async fn live_path_with_no_cited_fact_returns_a_tier_c_live_research_note() {
    let store = Arc::new(MemStore::default());
    let llm = FakeLlm::with(vec![(live_reply(), vec!["https://elsewhere.example/page"])]);
    let pipeline = ResearchPipeline::new(store.clone(), Arc::new(FakeCreds(true)), llm);

    let note = pipeline
        .prepare_broadcast_for_track(options(airplay()))
        .await
        .unwrap();

    assert_eq!(note.tier, StoryTier::C);
    assert_eq!(note.source_mode, SourceMode::LiveResearch);
    assert!(note.verified_facts.is_empty());
    assert!(
        store.sheets.lock().unwrap().is_empty(),
        "nothing verified, nothing cached"
    );
}

#[tokio::test]
async fn unparseable_live_output_returns_a_retryable_minimal_id() {
    let llm = Arc::new(FakeLlm::default());
    llm.replies.lock().unwrap().push_back(LlmResponse {
        text: "Sorry, I could not find anything.".into(),
        url_citations: vec![],
        model: "fake".into(),
    });
    let pipeline = ResearchPipeline::new(
        Arc::new(MemStore::default()),
        Arc::new(FakeCreds(true)),
        llm,
    );
    let note = pipeline
        .prepare_broadcast_for_track(options(airplay()))
        .await
        .unwrap();
    assert_eq!(note.source_mode, SourceMode::MinimalId);
    assert_eq!(note.tier, StoryTier::C);
}

#[tokio::test]
async fn cached_fact_sheet_goes_to_the_offline_scriptwriter_without_web_search() {
    let store = Arc::new(MemStore::default());
    let key = make_track_key("Airplay", "Should We Ever Part");
    store
        .save_fact_sheet(&FactSheetRecord {
            track_key: key.clone(),
            artist: "Airplay".into(),
            title: "Should We Ever Part".into(),
            album: "Airplay".into(),
            facts: vec![
                fact(
                    "Old low fact that must not be offered.",
                    Confidence::Low,
                    "https://a.example/low",
                ),
                fact(
                    "Airplay began as a studio project.",
                    Confidence::Medium,
                    "https://a.example/1",
                ),
                VerifiedFact {
                    source_url: None,
                    ..fact("Uncited fact.", Confidence::High, "")
                },
            ],
            summary_context: None,
            updated_at: "2026-12-01T00:00:00.000Z".into(),
        })
        .unwrap();
    let llm = FakeLlm::with(vec![(
        json!({
            "hookDimension": "Studio Project",
            "highlightPhrase": "began as a studio project",
            "lines": [
                { "text": "Airplay began as a studio project.", "factRefs": [0] },
                { "text": "It also topped the charts.", "factRefs": [1] },
                { "text": "Airplay, Should We Ever Part.", "factRefs": [] }
            ]
        }),
        vec![],
    )]);
    let pipeline = ResearchPipeline::new(store.clone(), Arc::new(FakeCreds(true)), llm.clone());

    let mut opts = options(airplay());
    opts.recent_categories = vec![FactCategory::StudioCraft, FactCategory::SenseOfPlace];

    let note = pipeline.prepare_broadcast_for_track(opts).await.unwrap();

    let reqs = llm.requests();
    assert_eq!(reqs.len(), 1);
    assert!(!reqs[0].enable_web_search);
    let expected_prompt =
        "Write the spoken note for this track using only the verified facts below. No other facts are available.\n\n\
Track: \"Should We Ever Part\" by Airplay (album: Airplay; Spotify year 2008, which may be a reissue date)\n\
If two stories are equally strong, prefer one whose angle isn't among the recently used: studio_craft, sense_of_place.\n\n\
FACTS:\n[\n  {\n    \"index\": 0,\n    \"claim\": \"Airplay began as a studio project.\",\n    \"category\": \"creative_tension\",\n    \"sourceLabel\": \"Pitchfork\"\n  }\n]\n\n\
Tell the facts as one story";
    assert!(
        reqs[0].input.starts_with(expected_prompt),
        "offline prompt was:\n{}",
        reqs[0].input
    );

    assert_eq!(
        note.script,
        "Airplay began as a studio project. Airplay, Should We Ever Part."
    );
    assert_eq!(note.tier, StoryTier::B, "only a medium fact is cached");
    assert_eq!(note.verified_facts.len(), 1);
    assert_eq!(note.hook_dimension, "Studio Project");
    assert_eq!(
        note.highlight_phrase.as_deref(),
        Some("began as a studio project")
    );
}

#[tokio::test]
async fn unusable_offline_output_falls_through_to_web_search() {
    let store = Arc::new(MemStore::default());
    let key = make_track_key("Airplay", "Should We Ever Part");
    store
        .save_fact_sheet(&FactSheetRecord {
            track_key: key,
            artist: "Airplay".into(),
            title: "Should We Ever Part".into(),
            album: "Airplay".into(),
            facts: vec![fact(
                "Airplay began as a studio project.",
                Confidence::High,
                "https://a.example/1",
            )],
            summary_context: None,
            updated_at: "2026-12-01T00:00:00.000Z".into(),
        })
        .unwrap();
    let llm = FakeLlm::with(vec![
        (
            json!({ "lines": [{ "text": "Nothing grounded.", "factRefs": [3] }] }),
            vec![],
        ),
        (
            live_reply(),
            vec!["https://en.wikipedia.org/wiki/Airplay_(album)"],
        ),
    ]);
    let pipeline = ResearchPipeline::new(store, Arc::new(FakeCreds(true)), llm.clone());

    let note = pipeline
        .prepare_broadcast_for_track(options(airplay()))
        .await
        .unwrap();

    let web: Vec<bool> = llm.requests().iter().map(|r| r.enable_web_search).collect();
    assert_eq!(web, vec![false, true]);
    assert_eq!(note.verified_facts.len(), 1);
}

#[tokio::test]
async fn force_refresh_skips_the_cached_fact_sheet() {
    let store = Arc::new(MemStore::default());
    store
        .save_fact_sheet(&FactSheetRecord {
            track_key: make_track_key("Airplay", "Should We Ever Part"),
            artist: "Airplay".into(),
            title: "Should We Ever Part".into(),
            album: "Airplay".into(),
            facts: vec![fact(
                "Airplay began as a studio project.",
                Confidence::High,
                "https://a.example/1",
            )],
            summary_context: None,
            updated_at: "2026-12-01T00:00:00.000Z".into(),
        })
        .unwrap();
    let llm = FakeLlm::with(vec![(
        live_reply(),
        vec!["https://en.wikipedia.org/wiki/Airplay_(album)"],
    )]);
    let pipeline = ResearchPipeline::new(store, Arc::new(FakeCreds(true)), llm.clone());
    let mut opts = options(airplay());
    opts.force_refresh = true;
    pipeline.prepare_broadcast_for_track(opts).await.unwrap();
    assert!(llm.requests()[0].enable_web_search);
}

#[tokio::test]
async fn overlong_live_script_is_rewritten_from_the_verified_facts_only() {
    let long_line = format!("{} {}", STORY_LINE, vec!["more"; 60].join(" "));
    let mut reply = live_reply();
    reply["lines"][0]["text"] = json!(long_line);
    let llm = FakeLlm::with(vec![
        (
            reply,
            vec![
                "https://en.wikipedia.org/wiki/Airplay_(album)",
                "https://jaygraydon.com/airplay",
            ],
        ),
        (
            json!({
                "highlightPhrase": "a studio project",
                "lines": [{ "text": "Airplay was a studio project of two session players, David Foster and Jay Graydon.", "factRefs": [0] }]
            }),
            vec![],
        ),
    ]);
    let pipeline = ResearchPipeline::new(
        Arc::new(MemStore::default()),
        Arc::new(FakeCreds(true)),
        llm.clone(),
    );

    let note = pipeline
        .prepare_broadcast_for_track(options(airplay()))
        .await
        .unwrap();

    let reqs = llm.requests();
    assert_eq!(reqs.len(), 2);
    assert!(!reqs[1].enable_web_search);
    // The rewrite prompt lists the verified facts under their original indices (gaps included).
    assert!(reqs[1].input.contains("\"index\": 0,"));
    assert!(reqs[1].input.contains("\"index\": 2,"));
    assert!(!reqs[1].input.contains("\"index\": 1,"));
    assert_eq!(
        note.script,
        "Airplay was a studio project of two session players, David Foster and Jay Graydon."
    );
    assert_eq!(note.tier, StoryTier::B, "under 22 words after the rewrite");
    assert_eq!(note.highlight_phrase.as_deref(), Some("a studio project"));
}

#[tokio::test]
async fn without_credentials_returns_the_saved_note_or_a_minimal_id() {
    let store = Arc::new(MemStore::default());
    let llm = Arc::new(FakeLlm::default());
    let pipeline = ResearchPipeline::new(store.clone(), Arc::new(FakeCreds(false)), llm.clone());

    let first = pipeline
        .prepare_broadcast_for_track(options(airplay()))
        .await
        .unwrap();
    assert_eq!(first.source_mode, SourceMode::MinimalId);
    assert_eq!(first.tier, StoryTier::C);
    let again = pipeline
        .prepare_broadcast_for_track(options(airplay()))
        .await
        .unwrap();
    assert_eq!(again.id, first.id, "the saved note is returned");
    assert!(llm.requests().is_empty());
}

#[tokio::test]
async fn cancellation_propagates_as_aborted() {
    struct AbortingLlm;
    #[async_trait]
    impl LlmClient for AbortingLlm {
        async fn respond(&self, _: LlmRequest) -> anyhow::Result<LlmResponse> {
            Err(Aborted.into())
        }
    }
    let store = Arc::new(MemStore::default());
    let pipeline = ResearchPipeline::new(
        store.clone(),
        Arc::new(FakeCreds(true)),
        Arc::new(AbortingLlm),
    );
    let mut opts = options(airplay());
    opts.cancel = Some(CancellationToken::new());
    let err = pipeline
        .prepare_broadcast_for_track(opts)
        .await
        .unwrap_err();
    assert!(is_aborted(&err));
    assert!(store.broadcasts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn accepts_a_model_year_only_when_spotify_has_none() {
    let llm = FakeLlm::with(vec![(
        live_reply(),
        vec!["https://en.wikipedia.org/wiki/Airplay_(album)"],
    )]);
    let pipeline = ResearchPipeline::new(
        Arc::new(MemStore::default()),
        Arc::new(FakeCreds(true)),
        llm.clone(),
    );
    let mut t = airplay();
    t.year = None;
    let note = pipeline
        .prepare_broadcast_for_track(options(t))
        .await
        .unwrap();
    assert_eq!(note.track.year, Some(1980));
    assert!(llm.requests()[0]
        .input
        .contains("Spotify year: Unknown (may be"));
}

// --- Chinese ---

#[test]
fn chinese_length_counts_characters_and_latin_words() {
    assert_eq!(
        spoken_length("Mazzy Star 的《Look On Down》响起。", StoryLanguage::Zh),
        2 + 1 + 3 + 2
    );
    assert_eq!(spoken_length("Two words", StoryLanguage::En), 2);
}

#[test]
fn each_voice_reads_only_its_own_script() {
    assert!(is_readable("王菲在 1994 年录下这首歌。", StoryLanguage::Zh));
    assert!(!is_readable("Only English here.", StoryLanguage::Zh));
    assert!(!is_readable("ヨルシカの歌。", StoryLanguage::Zh));
    assert!(is_readable("Only English here.", StoryLanguage::En));
    assert!(!is_readable("王菲在 1994 年录下这首歌。", StoryLanguage::En));
}

#[test]
fn the_chinese_tier_c_line_names_what_the_chinese_voice_can_read() {
    let id = |name: &str, artist: &str, year| {
        build_minimal_id_note(
            &track("z", name, artist, "", year),
            VoiceId::FishYuwei,
            SourceMode::MinimalId,
        )
        .script
    };
    assert_eq!(id("晴天 - 2003 Remaster", "周杰伦", Some(2003)), "正在播放一首 2003 年的歌：周杰伦 的《晴天》。");
    assert_eq!(id("Lamp", "Haruka Nakamura", None), "正在播放：Haruka Nakamura 的《Lamp》。");
    assert_eq!(id("夜に駆ける", "YOASOBI", None), "正在播放：YOASOBI 的作品。");
    assert_eq!(id("밤편지", "아이유", Some(2017)), "正在播放一首 2017 年的歌。");
}

#[test]
fn chinese_lines_join_without_spaces() {
    assert_eq!(join_lines(&["第一句。", "第二句。"]), "第一句。第二句。");
    assert_eq!(join_lines(&["One.", "Two."]), "One. Two.");
}

// LANG-03, LANG-04: a Chinese story is written offline from the saved fact sheet,
// in Chinese, keeping the year an earlier English story found.
#[tokio::test]
async fn a_chinese_story_reuses_the_fact_sheet_and_the_english_storys_year() {
    let store = Arc::new(MemStore::default());
    let key = make_track_key("Airplay", "Should We Ever Part");
    store
        .save_fact_sheet(&FactSheetRecord {
            track_key: key.clone(),
            artist: "Airplay".into(),
            title: "Should We Ever Part".into(),
            album: "Airplay".into(),
            facts: vec![fact(
                "Airplay began as a studio project.",
                Confidence::High,
                "https://a.example/1",
            )],
            summary_context: None,
            updated_at: "2026-12-01T00:00:00.000Z".into(),
        })
        .unwrap();
    let mut live = airplay();
    live.year = None;
    let mut english = crate::test_support::note_for(&live, "en", StoryTier::A, "2026-12-01T00:00:00.000Z");
    english.track.year = Some(1980);
    store.save_broadcast(&english).unwrap();
    let llm = FakeLlm::with(vec![(
        json!({
            "highlightPhrase": "录音室项目",
            "lines": [
                { "text": "Airplay 一开始只是一个录音室项目。", "factRefs": [0] },
                { "text": "这首是《Should We Ever Part》。", "factRefs": [] }
            ]
        }),
        vec![],
    )]);
    let pipeline = ResearchPipeline::new(store, Arc::new(FakeCreds(true)), llm.clone());
    let mut opts = options(live);
    opts.voice_id = VoiceId::FishYuwei;

    let note = pipeline.prepare_broadcast_for_track(opts).await.unwrap();

    let reqs = llm.requests();
    assert_eq!(reqs.len(), 1);
    assert!(!reqs[0].enable_web_search);
    assert_eq!(reqs[0].instructions, STYLE_CONTRACT_ZH);
    assert!(reqs[0].input.contains("Spotify year 1980"));
    assert!(reqs[0].input.contains(LINES_IN_CHINESE));
    assert_eq!(note.script, "Airplay 一开始只是一个录音室项目。这首是《Should We Ever Part》。");
    assert_eq!(note.voice_id, VoiceId::FishYuwei);
    assert_eq!(note.track.year, Some(1980));
}
