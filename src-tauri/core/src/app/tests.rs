//! AppCore command tests, with the engine's fakes and a temp data folder.
//! Rule ids refer to docs/behaviour-spec.md.

use std::sync::Arc;

use super::*;
use crate::errors::LOOKUP_FAILED;
use crate::research::is_readable;
use crate::glue::AppTokenStore;
use crate::secrets::OAuthProvider;
use crate::test_support::*;
use crate::types::{DuckingPhase, StoryTier, VoiceId};

struct App {
    h: Harness,
    llm: Arc<FakeLlm>,
    core: Arc<AppCore>,
}

fn app_with(opts: Options, resources_dir: Option<PathBuf>) -> App {
    let h = Harness::new(&opts);
    let llm = Arc::new(FakeLlm::default());
    let secrets: Arc<dyn SecretStore> = h.secrets.clone();
    let tokens = Arc::new(AppTokenStore::new(h.store.clone(), secrets.clone()));
    let core = AppCore::from_parts(AppParts {
        store: h.store.clone(),
        secrets,
        player: h.player.clone(),
        audio: h.audio.clone(),
        tts: h.tts.clone(),
        research: h.research.clone(),
        llm: llm.clone(),
        queue: h.queue.clone(),
        chatgpt: Arc::new(ChatGptAuth::new(tokens.clone())),
        spotify: Arc::new(SpotifyAuth::new(tokens)),
        sign_in_port: 0,
        resources_dir,
        timing: EngineTiming::default(),
    })
    .unwrap();
    App { h, llm, core }
}

fn app() -> App {
    app_with(Options::default(), None)
}

#[tokio::test(start_paused = true)]
async fn ask_needs_a_story_then_a_question_and_emits_after_answering() {
    let a = app();
    assert_eq!(a.core.ask_dj("  ".into()).await.unwrap_err(), NO_ACTIVE_NOTE);
    let n = a.h.unvoiced_note(&track("q", "Ask", "Me"), "n", StoryTier::A);
    a.core.engine().select_note_by_id(&n.id).unwrap();
    assert_eq!(a.core.ask_dj(" \n ".into()).await.unwrap_err(), QUESTION_REQUIRED);

    *a.llm.text.lock().unwrap() = "Calm answer.".into();
    let emits = a.core.engine().emit_count();
    let reply = a.core.ask_dj("Who sang?".into()).await.unwrap();
    assert_eq!(reply.content, "Calm answer.");
    assert_eq!(a.core.engine().emit_count(), emits + 1);
    let snap = a.core.get_snapshot().await.unwrap();
    assert_eq!(snap.chat_messages.len(), 2);

    *a.llm.fail.lock().unwrap() = Some("OpenAI Responses API (x, HTTP 500): boom".into());
    assert_eq!(a.core.ask_dj("Again?".into()).await.unwrap_err(), LOOKUP_FAILED);
}

#[tokio::test(start_paused = true)]
async fn hear_reports_missing_stories_and_plays_the_named_one() {
    let a = app();
    assert_eq!(a.core.play_note(None).await.unwrap_err(), NO_NOTE_SELECTED);
    assert_eq!(
        a.core.play_note(Some("missing".into())).await.unwrap_err(),
        NO_NOTE_SELECTED
    );

    // Hear with an id selects it first, then plays it in the background.
    let n = a.h.ready_note(&track("h", "Hear", "Me"), "n", StoryTier::A);
    a.core.play_note(Some(n.id.clone())).await.unwrap();
    assert_eq!(a.core.engine().current_note().unwrap().id, n.id);
    advance(1_000).await;
    assert_eq!(a.h.audio.play_count(), 1);
}

#[tokio::test(start_paused = true)]
async fn settings_changes_emit() {
    let a = app_with(
        Options {
            chatgpt: false,
            ..Options::default()
        },
        None,
    );
    let emits = a.core.engine().emit_count();
    let patch = SettingsPatch {
        ducking_ratio: Some(0.5),
        ..Default::default()
    };
    let s = a.core.update_settings(patch).await.unwrap();
    assert_eq!(s.ducking_ratio, 0.5);
    assert_eq!(a.core.engine().emit_count(), emits + 1);
    advance(10).await;
    assert_eq!(a.h.queue.calls(), 0);
}

#[tokio::test(start_paused = true)]
async fn shutdown_gives_the_volume_back_and_stops_everything() {
    let a = app();
    let t = track("sd", "Shut", "Down");
    a.h.ready_note(&t, "sd", StoryTier::A);
    a.h.player.set(playing(&t, 0.5));
    a.core.start_polling();
    advance(1_000).await;
    assert_eq!(a.h.player.volume(), 48.0);

    a.core.shutdown().await;
    assert_eq!(a.h.player.volume(), 80.0);
    assert!(a.h.audio.stops() >= 1);
    let reads = a.h.player.reads();
    advance(2_000).await;
    assert_eq!(a.h.player.reads(), reads, "polling stopped");
}

#[tokio::test(start_paused = true)]
async fn fish_test_line_plays_without_ducking_or_says_the_key_is_missing() {
    let a = app();
    a.h.player.set(playing(&track("p", "Pre", "View"), 30.0));
    let started = a.core.test_fish_voice().await.unwrap();
    assert_eq!(started.duration_sec, 4.2);
    assert_eq!(a.h.audio.play_count(), 1);
    assert!(a.h.player.volume_sets().is_empty(), "no ducking");
    assert_eq!(a.core.engine().broadcaster().get_ducking_status().phase, DuckingPhase::Idle);

    // A second clip replaces the first.
    a.core.test_fish_voice().await.unwrap();
    advance(10).await;
    assert_eq!(a.h.audio.stops(), 1);

    a.h.tts.set_mode(TtsMode::NoKey);
    assert_eq!(
        a.core.test_fish_voice().await.unwrap_err(),
        VOICE_PREVIEW_NEEDS_KEY
    );
    assert_eq!(
        serde_json::to_value(started).unwrap(),
        serde_json::json!({ "durationSec": 4.2 })
    );
}

#[tokio::test(start_paused = true)]
async fn queue_test_needs_spotify_and_reads_four_songs() {
    let a = app_with(
        Options {
            spotify_queue: false,
            ..Options::default()
        },
        None,
    );
    assert_eq!(a.core.test_spotify_queue().await.unwrap_err(), SPOTIFY_NOT_CONNECTED);

    let a = app();
    a.h.queue.set(vec![track("1", "A", "One"), track("2", "B", "Two")]);
    let res = a.core.test_spotify_queue().await.unwrap();
    assert!(res.playing);
    assert_eq!(res.upcoming.len(), 2);
    assert_eq!(a.h.queue.limits(), vec![QUEUE_LOOKAHEAD]);
}

#[tokio::test(start_paused = true)]
async fn queue_test_says_why_it_failed() {
    let a = app();
    a.h.queue.fail_with(QueueError::Forbidden);
    assert_eq!(a.core.test_spotify_queue().await.unwrap_err(), QUEUE_FORBIDDEN);
    a.h.queue.fail_with(QueueError::Failed);
    assert_eq!(a.core.test_spotify_queue().await.unwrap_err(), QUEUE_FAILED);
}

#[tokio::test(start_paused = true)]
async fn queue_test_says_when_nothing_is_playing() {
    let a = app();
    a.h.queue.fail_with(QueueError::NothingPlaying);
    let res = a.core.test_spotify_queue().await.unwrap();
    assert!(!res.playing);
    assert!(res.upcoming.is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_demo_needs_its_bundled_files() {
    let a = app();
    assert_eq!(a.core.get_demo_note().await.unwrap_err(), DEMO_MISSING);
    assert_eq!(a.core.play_demo().await.unwrap_err(), DEMO_MISSING);

    let res = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(res.path().join("demo")).unwrap();
    let a = app_with(Options::default(), Some(res.path().to_path_buf()));
    assert_eq!(a.core.get_demo_note().await.unwrap_err(), DEMO_MISSING);

    let mut note = note_for(&track("demo", "Demo", "Song"), "demo", StoryTier::A, "2026-12-01T00:00:00.000Z");
    note.audio_duration_sec = Some(31.5);
    std::fs::write(res.path().join(DEMO_NOTE_FILE), serde_json::to_vec(&note).unwrap()).unwrap();
    assert_eq!(a.core.get_demo_note().await.unwrap(), note);
    assert_eq!(a.core.play_demo().await.unwrap_err(), DEMO_MISSING, "no mp3");

    std::fs::write(res.path().join(DEMO_AUDIO_FILE), vec![0u8; 16_000]).unwrap();
    let started = a.core.play_demo().await.unwrap();
    assert_eq!(started.duration_sec, 31.5);
    assert_eq!(a.h.audio.plays(), vec![res.path().join(DEMO_AUDIO_FILE)]);
    assert!(a.h.player.volume_sets().is_empty());

    // Without a duration on the card, it is estimated from the file size.
    note.audio_duration_sec = None;
    std::fs::write(res.path().join(DEMO_NOTE_FILE), serde_json::to_vec(&note).unwrap()).unwrap();
    assert_eq!(a.core.play_demo().await.unwrap().duration_sec, estimate_duration_sec(16_000));
}

#[tokio::test(start_paused = true)]
async fn the_shipped_demo_story_loads_and_plays() {
    let shipped = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources");
    let a = app_with(Options::default(), Some(shipped.clone()));
    let note = a.core.get_demo_note().await.unwrap();
    assert!(note.verified_facts.iter().all(|f| f.source_url.as_deref().is_some_and(|u| u.starts_with("https://"))));
    assert!(note.audio_duration_sec.is_some());
    a.core.play_demo().await.unwrap();
    assert_eq!(a.h.audio.plays(), vec![shipped.join(DEMO_AUDIO_FILE)]);

    // In Chinese, the same story in Chinese, read by the Chinese voice.
    let patch = SettingsPatch {
        story_language: Some(StoryLanguage::Zh),
        ..Default::default()
    };
    a.core.update_settings(patch).await.unwrap();
    let zh = a.core.get_demo_note().await.unwrap();
    assert_eq!(zh.voice_id, VoiceId::FishYuwei);
    assert_eq!(zh.verified_facts, note.verified_facts);
    assert!(is_readable(&zh.script, StoryLanguage::Zh));
    a.core.play_demo().await.unwrap();
    assert_eq!(a.h.audio.plays()[1], shipped.join(DEMO_AUDIO_FILE_ZH));
}

#[tokio::test(start_paused = true)]
async fn sign_ins_return_the_browser_url() {
    let a = app();
    assert_eq!(
        a.core.start_spotify_sign_in("  ".into()).await.unwrap_err(),
        "Paste your Spotify Client ID to continue."
    );
    let spotify = a.core.start_spotify_sign_in("my-client".into()).await.unwrap();
    assert!(spotify.auth_url.starts_with("https://accounts.spotify.com/authorize?"));
    assert!(spotify.auth_url.contains("client_id=my-client"));
    let chatgpt = a.core.start_chatgpt_sign_in().await.unwrap();
    assert!(chatgpt.auth_url.starts_with("https://auth.openai.com/"));
    assert_eq!(
        serde_json::to_value(&chatgpt).unwrap()["authUrl"],
        serde_json::json!(chatgpt.auth_url)
    );
    a.core.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn signing_out_and_disconnecting_update_the_snapshot() {
    let a = app();
    assert!(a.core.get_snapshot().await.unwrap().settings.chat_gpt_signed_in);
    a.core.sign_out_chatgpt().await.unwrap();
    assert!(a.h.secrets.oauth_token(OAuthProvider::Chatgpt).unwrap().is_none());
    let rx = a.core.subscribe_snapshots();
    assert!(!rx.borrow().settings.chat_gpt_signed_in);

    let t2 = track("u", "Up", "Next");
    a.h.ready_note(&t2, "u", StoryTier::A);
    a.h.queue.set(vec![t2]);
    a.core.engine().poll_queue_once().await;
    assert!(rx.borrow().up_next.is_some());
    a.core.disconnect_spotify().await.unwrap();
    assert!(a.h.secrets.oauth_token(OAuthProvider::Spotify).unwrap().is_none());
    assert!(rx.borrow().up_next.is_none());
}

#[tokio::test(start_paused = true)]
async fn card_commands_forward_to_the_engine() {
    let a = app();
    let t = track("c", "Card", "Song");
    let n = a.h.unvoiced_note(&t, "c", StoryTier::A);
    a.core.engine().select_note_by_id(&n.id).unwrap();

    a.core.refresh_current_track().await.unwrap();
    assert_eq!(a.h.research.track_ids(), vec!["c"]);

    a.core.stop_listening().await.unwrap();
}

// API-20, backend half: the snapshot carries every field the UI's setup check
// reads, and keeps `ducking.active` on while the music fades back up, which is
// why the UI excludes "restoring" from "voice busy". (Hear passing the card's id
// is `select_and_hear_report_missing_stories`.)
#[tokio::test(start_paused = true)]
async fn the_snapshot_has_what_the_setup_and_voice_busy_checks_read() {
    let a = app_with(
        Options {
            chatgpt: false,
            spotify_queue: false,
            ..Options::default()
        },
        None,
    );
    let s = a.core.get_snapshot().await.unwrap();
    assert!(!s.settings.chat_gpt_signed_in);
    assert!(!s.settings.has_fish_api_key);
    assert!(!s.settings.spotify_queue_connected);
    assert!(s.current_note.is_none(), "nothing on the card: the UI shows setup");

    let patch = SettingsPatch {
        fish_api_key: Some(Some("fish-test".into())),
        ..Default::default()
    };
    a.core.update_settings(patch).await.unwrap();
    a.h.secrets.save_oauth_token(&token(OAuthProvider::Chatgpt)).unwrap();
    a.h.secrets.save_oauth_token(&token(OAuthProvider::Spotify)).unwrap();
    let s = a.core.get_snapshot().await.unwrap();
    assert!(s.settings.chat_gpt_signed_in);
    assert!(s.settings.has_fish_api_key);
    assert!(s.settings.spotify_queue_connected);

    let t = track("v", "Voice", "Busy");
    let n = a.h.ready_note(&t, "v", StoryTier::A);
    a.h.player.set(playing(&t, 30.0));
    a.core.play_note(Some(n.id)).await.unwrap();
    let rx = a.core.subscribe_snapshots();
    let mut saw_restoring = false;
    for _ in 0..100 {
        advance(100).await;
        let d = rx.borrow().ducking.clone();
        if d.phase == DuckingPhase::Restoring {
            assert!(d.active, "still active while the music comes back up");
            saw_restoring = true;
        }
    }
    assert!(saw_restoring);
}

// API-21, backend half: the UI asks for the state once it is listening, and
// get_snapshot returns the current state at any time, the same the events carry.
#[tokio::test(start_paused = true)]
async fn get_snapshot_returns_the_current_state_without_waiting_for_an_event() {
    let a = app();
    let n = a.h.unvoiced_note(&track("f", "Full", "State"), "f", StoryTier::A);
    a.core.engine().select_note_by_id(&n.id).unwrap();
    let full = a.core.get_snapshot().await.unwrap();
    assert_eq!(full.current_note.as_ref().unwrap().id, n.id);
    assert_eq!(full, a.core.subscribe_snapshots().borrow().clone());
}

#[tokio::test(start_paused = true)]
async fn the_spotify_prompt_waits_until_the_ui_allows_it() {
    let a = app();
    assert!(!a.h.player.prompt_allowed(), "no prompt at launch");
    a.core.allow_spotify_prompt();
    assert!(a.h.player.prompt_allowed());
}

#[tokio::test(start_paused = true)]
async fn spotify_access_is_read_and_asked_through_the_player() {
    let a = app();
    a.h.player.set_access(PlayerAccess::Undecided);
    assert_eq!(a.core.spotify_access(false).await, PlayerAccess::Undecided);
    a.h.player.set_access(PlayerAccess::Allowed);
    assert_eq!(a.core.spotify_access(true).await, PlayerAccess::Allowed);
    assert_eq!(a.h.player.access_asks(), vec![false, true]);
}

// LANG-02, LANG-03: switching the story language puts the live song's story in
// that language on the card, reusing a saved one or making one, and never reads it.
#[tokio::test(start_paused = true)]
async fn switching_language_shows_the_story_in_that_language_without_reading_it() {
    let a = app();
    let t = track("lang", "Lang", "Song");
    a.h.ready_note(&t, "en", StoryTier::A);
    a.h.player.set(playing(&t, 0.5));
    a.core.start_polling();
    advance(1_000).await;
    assert_eq!(a.core.engine().current_note().unwrap().id, "en");
    let plays = a.h.audio.play_count();
    let to = |language| SettingsPatch {
        story_language: Some(language),
        ..Default::default()
    };

    let s = a.core.update_settings(to(StoryLanguage::Zh)).await.unwrap();
    assert_eq!(s.voice_id, VoiceId::FishYuwei);
    advance(1_000).await;
    let zh = a.core.engine().current_note().unwrap();
    assert_eq!(zh.voice_id, VoiceId::FishYuwei);
    assert_eq!(a.h.research.track_ids(), vec!["lang"]);

    a.core.update_settings(to(StoryLanguage::En)).await.unwrap();
    advance(1_000).await;
    assert_eq!(a.core.engine().current_note().unwrap().id, "en");

    a.core.update_settings(to(StoryLanguage::Zh)).await.unwrap();
    advance(1_000).await;
    assert_eq!(a.core.engine().current_note().unwrap().id, zh.id);
    assert_eq!(a.h.research.track_ids().len(), 1, "the saved Chinese story is reused");
    assert_eq!(a.h.audio.play_count(), plays);
}

// LANG-01
#[test]
fn the_first_preferred_mac_language_picks_the_default() {
    assert_eq!(
        story_language_for("(\n    \"zh-Hans-CN\",\n    \"en-AU\"\n)\n"),
        StoryLanguage::Zh
    );
    assert_eq!(
        story_language_for("(\n    \"en-US\",\n    \"zh-Hans-AU\"\n)\n"),
        StoryLanguage::En
    );
    assert_eq!(story_language_for(""), StoryLanguage::En);
}

#[test]
fn the_default_language_is_only_written_once() {
    let h = Harness::new(&Options::default());
    let s = h.store.clone();
    // Settings already saved (an existing install) keep their language too.
    s.set_default_story_language(StoryLanguage::Zh).unwrap();
    s.set_default_story_language(StoryLanguage::En).unwrap();
    assert_eq!(s.get_settings(&*h.secrets).unwrap().story_language, StoryLanguage::Zh);
}
