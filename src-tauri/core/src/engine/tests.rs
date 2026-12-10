//! Engine tests. Time is paused (`start_paused`), so every timing below is
//! v19's real value unless a test says otherwise, and runs are deterministic.
//! Rule ids refer to docs/behaviour-spec.md.

use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::errors::{LOOKUP_FAILED, SOMETHING_WRONG, VOICE_FAILED};
use crate::secrets::{OAuthProvider, SecretStore};
use crate::test_support::*;
use crate::types::{DuckingPhase, FactCategory};

fn setup() -> (Harness, Arc<RadioEngine>) {
    setup_with(Options::default())
}

fn setup_with(opts: Options) -> (Harness, Arc<RadioEngine>) {
    let h = Harness::new(&opts);
    let e = h.engine(opts.timing.clone());
    (h, e)
}

async fn poll(h: &Harness, e: &Arc<RadioEngine>, s: SpotifyState) {
    h.player.set(s);
    e.poll_spotify_once().await.unwrap();
}

fn spawn_queue_poll(e: &Arc<RadioEngine>) {
    let e = e.clone();
    tokio::spawn(async move { e.poll_queue_once().await });
}

fn snap(e: &RadioEngine) -> RadioSnapshot {
    e.event_snapshot().unwrap()
}

fn ducking_phase(e: &RadioEngine) -> DuckingPhase {
    e.broadcaster().get_ducking_status().phase
}

// ===================================================================
// Ported from tests/sideband.test.ts: "Live track changes: when the host
// speaks, rapid-skip debounce & AbortSignal"
// ===================================================================

#[tokio::test(start_paused = true)]
async fn uncached_song_stays_silent_and_its_voiced_story_goes_on_the_card() {
    let (h, e) = setup();
    let t1 = track("s1", "Radiohead", "Weird Fishes");
    poll(&h, &e, playing(&t1, 1.0)).await;
    advance(1_000).await;

    // The story arrives mid-song: no speech, no volume change.
    assert_eq!(h.research.track_ids(), vec!["s1"]);
    assert!(h.player.volume_sets().is_empty());
    assert_eq!(h.audio.play_count(), 0);
    let s = e.snapshot().unwrap();
    let note = s.current_note.unwrap();
    assert_eq!(note.source_mode, SourceMode::LiveResearch);
    assert_eq!(note.verified_facts.len(), 1);
    // Voiced already, so Hear plays at once.
    assert!(note.audio_url.is_some());
    assert!(e.resolve_audio_file_path(note.audio_url.as_deref()).is_some());
}

#[tokio::test(start_paused = true)]
async fn rapidly_skipping_uncached_tracks_wastes_no_requests() {
    let (h, e) = setup();
    let t1 = track("r1", "Artist One", "Song One");
    let t2 = track("r2", "Artist Two", "Song Two");
    let t3 = track("r3", "Artist Three", "Song Three");
    poll(&h, &e, playing(&t1, 1.0)).await;
    advance(10).await; // < 600ms settle
    poll(&h, &e, playing(&t2, 1.0)).await;
    advance(10).await;
    poll(&h, &e, playing(&t3, 1.0)).await;
    advance(2_000).await; // rapid settle (1600ms) + research

    assert_eq!(h.research.track_ids(), vec!["r3"]);
    assert_eq!(
        h.tts.texts(),
        vec!["Verified studio story for Song Three by Artist Three."]
    );
}

#[tokio::test(start_paused = true)]
async fn skipping_mid_research_aborts_it_so_the_abandoned_track_never_reaches_tts() {
    let (h, e) = setup();
    let t1 = track("a1", "Slow Artist", "Abandoned Song");
    let t2 = track("a2", "Next Artist", "Kept Song");
    h.research.set_delay(Duration::from_millis(800));
    poll(&h, &e, playing(&t1, 1.0)).await;
    advance(650).await; // settled (600ms): a1 research in flight
    let calls = h.research.calls();
    assert_eq!(calls.len(), 1);
    let a1_cancel = calls[0].cancel.clone().expect("live research is abortable");
    assert!(!a1_cancel.is_cancelled());

    h.research.set_delay(Duration::ZERO);
    poll(&h, &e, playing(&t2, 1.0)).await;
    assert!(a1_cancel.is_cancelled(), "the skip aborts a1 at once");
    advance(1_000).await;

    let texts = h.tts.texts();
    assert!(!texts.iter().any(|t| t.contains("Abandoned Song")));
    assert!(texts[0].contains("Kept Song"));
    assert_eq!(snap(&e).last_error, None, "an abort is silent");
}

#[tokio::test(start_paused = true)]
async fn mid_song_boot_stays_silent_and_a_cached_ready_track_speaks_with_no_settle() {
    let (h, e) = setup();
    let t1 = track("m1", "Mid Artist", "Already Playing");
    poll(&h, &e, playing(&t1, 45.0)).await; // already well into the song at boot
    advance(60).await;
    assert_eq!(h.audio.play_count(), 0);
    assert_eq!(
        snap(&e).current_note.unwrap().source_mode,
        SourceMode::LiveResearch,
        "card only, researched with no settle wait"
    );

    let t2 = track("m2", "Ready Artist", "Preloaded Song");
    let ready = h.ready_note(&t2, "ready-m2", StoryTier::A);
    poll(&h, &e, playing(&t2, 0.5)).await;
    advance(10).await; // far below the 600ms settle
    assert_eq!(ducking_phase(&e), DuckingPhase::DuckingDown, "speaking began at once");
    assert_eq!(h.research.calls().len(), 1, "no research for the cached song");
    assert_eq!(snap(&e).current_note.unwrap().id, "ready-m2");
    advance(1_000).await;
    assert_eq!(h.audio.plays(), vec![e.resolve_audio_file_path(ready.audio_url.as_deref()).unwrap()]);
}

#[tokio::test(start_paused = true)]
async fn pressing_play_at_the_start_reads_the_story_but_resuming_mid_song_does_not() {
    let (h, e) = setup();
    let t1 = track("p1", "Paused Artist", "Waiting Song");
    // The app opens while Spotify is paused: the story is researched and voiced meanwhile.
    poll(&h, &e, paused(&t1, 0.0)).await;
    advance(1_000).await;
    assert!(snap(&e).current_note.unwrap().audio_url.is_some());
    assert_eq!(h.audio.play_count(), 0);

    // Play from the start reads it right away.
    poll(&h, &e, playing(&t1, 0.4)).await;
    advance(1_000).await;
    assert_eq!(h.audio.play_count(), 1);

    // Pausing and resuming mid-song doesn't repeat it.
    poll(&h, &e, paused(&t1, 40.0)).await;
    poll(&h, &e, playing(&t1, 40.3)).await;
    advance(1_000).await;
    assert_eq!(h.audio.play_count(), 1);
}

// ===================================================================
// POLL
// ===================================================================

#[tokio::test(start_paused = true)]
async fn start_polls_at_once_then_every_500ms() {
    let (h, e) = setup();
    e.start();
    advance(1).await;
    assert_eq!(h.player.reads(), 1);
    advance(498).await; // t = 499
    assert_eq!(h.player.reads(), 1);
    advance(2).await; // t = 501
    assert_eq!(h.player.reads(), 2);
    advance(500).await; // t = 1001
    assert_eq!(h.player.reads(), 3);
    e.stop();
}

#[tokio::test(start_paused = true)]
async fn the_queue_is_polled_on_its_own_12s_interval() {
    let (h, e) = setup();
    e.start();
    advance(11_999).await;
    assert_eq!(h.queue.calls(), 0);
    advance(2).await;
    assert_eq!(h.queue.calls(), 1);
    advance(12_000).await;
    assert_eq!(h.queue.calls(), 2);
    e.stop();
}

#[tokio::test(start_paused = true)]
async fn polls_never_overlap() {
    let (h, e) = setup();
    h.player.set_read_delay(Duration::from_millis(1_000));
    let (a, b) = tokio::join!(e.poll_spotify_once(), e.poll_spotify_once());
    a.unwrap();
    b.unwrap();
    assert_eq!(h.player.reads(), 1);

    h.queue.set_delay(Duration::from_millis(1_000));
    tokio::join!(e.poll_queue_once(), e.poll_queue_once());
    assert_eq!(h.queue.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_playback_hint_polls_at_once() {
    let (h, e) = setup();
    e.start();
    advance(1).await;
    assert_eq!(h.player.reads(), 1);
    h.player.hint();
    advance(1).await;
    assert_eq!(h.player.reads(), 2, "no wait for the 500ms tick");
    e.stop();
}

#[tokio::test(start_paused = true)]
async fn transient_read_errors_are_ignored_until_the_third_in_a_row() {
    let (h, e) = setup();
    let t1 = track("t1", "Artist", "Song");
    h.unvoiced_note(&t1, "c-t1", StoryTier::C);
    poll(&h, &e, playing(&t1, 10.0)).await;
    advance(10).await;

    h.player.fail_transient();
    e.poll_spotify_once().await.unwrap();
    e.poll_spotify_once().await.unwrap();
    assert_eq!(snap(&e).spotify.player_state, PlayerState::Playing);
    e.poll_spotify_once().await.unwrap();
    let s = snap(&e).spotify;
    assert_eq!(s.player_state, PlayerState::Stopped);
    assert!(s.running && s.track.is_none() && s.volume == 80.0);

    // A good read resets the count; a failed read (Err) counts as transient too.
    poll(&h, &e, playing(&t1, 12.0)).await;
    h.player.fail_hard();
    e.poll_spotify_once().await.unwrap();
    assert_eq!(snap(&e).spotify.player_state, PlayerState::Playing);
}

#[tokio::test(start_paused = true)]
async fn snapshots_emit_only_on_real_changes_never_on_position() {
    let (h, e) = setup();
    let mut idle = paused(&track("x", "A", "B"), 0.0);
    idle.track = None;
    let before = e.emit_count();
    poll(&h, &e, idle.clone()).await;
    let after_running = e.emit_count();
    assert_eq!(after_running, before + 1, "running changed");

    idle.position_sec = 5.0;
    poll(&h, &e, idle.clone()).await;
    assert_eq!(e.emit_count(), after_running, "position only");

    h.player.set_bridge_error(Some("Allow Liner Notes to read Spotify"));
    poll(&h, &e, idle.clone()).await;
    assert_eq!(e.emit_count(), after_running + 1, "bridge error changed");
    poll(&h, &e, idle.clone()).await;
    assert_eq!(e.emit_count(), after_running + 1, "same bridge error");
    assert_eq!(
        snap(&e).last_error.as_deref(),
        Some("Allow Liner Notes to read Spotify"),
        "the bridge error shows when the engine has none (API-19)"
    );
    h.player.set_bridge_error(None);
    poll(&h, &e, idle).await;
    assert_eq!(e.emit_count(), after_running + 2);
    assert_eq!(snap(&e).last_error, None);
}

#[tokio::test(start_paused = true)]
async fn ducking_reuses_a_fresh_poll_and_reads_again_when_it_is_stale() {
    let (h, e) = setup();
    let t1 = track("k1", "Known", "State");
    let note = h.ready_note(&t1, "k1-note", StoryTier::A);
    poll(&h, &e, playing(&t1, 0.5)).await;
    advance(1_000).await;
    assert_eq!(h.audio.play_count(), 1);
    assert_eq!(h.player.reads(), 1, "the broadcast used the poll's reading");
    advance(5_000).await; // speech over, volume restored

    // A transient read does not refresh the poll time, so a later Hear reads again.
    h.player.fail_transient();
    e.poll_spotify_once().await.unwrap();
    h.player.set(playing(&t1, 7.0));
    let reads = h.player.reads();
    tokio::spawn(e.clone().play_note_over_mac(note, None));
    advance(10).await;
    assert_eq!(h.player.reads(), reads + 1);
}

#[tokio::test(start_paused = true)]
async fn before_the_first_poll_spotify_reads_as_stopped() {
    let (_h, e) = setup();
    let s = e.subscribe().borrow().clone();
    assert_eq!(
        s.spotify,
        SpotifyState {
            running: false,
            player_state: PlayerState::Stopped,
            volume: 80.0,
            position_sec: 0.0,
            track: None
        }
    );
    assert!(s.current_note.is_none() && s.up_next.is_none() && s.research_progress.is_none());
}

#[tokio::test(start_paused = true)]
async fn boot_shows_the_newest_stored_story() {
    let h = Harness::new(&Options::default());
    let old = note_for(&track("o", "Old", "Song"), "old", StoryTier::A, "2026-12-01T00:00:00.000Z");
    let new = note_for(&track("n", "New", "Song"), "new", StoryTier::B, "2026-12-02T00:00:00.000Z");
    h.store.save_broadcast(&new).unwrap();
    h.store.save_broadcast(&old).unwrap();
    let e = h.engine(EngineTiming::default());
    assert_eq!(e.current_note().unwrap().id, "new");
}

#[tokio::test(start_paused = true)]
async fn stop_cancels_pending_work_polling_and_the_voice() {
    let (h, e) = setup();
    let t1 = track("v1", "Voice", "Speaking");
    h.ready_note(&t1, "v1-note", StoryTier::A);
    h.player.set(playing(&t1, 0.5));
    e.start();
    advance(1_000).await;
    assert_eq!(h.audio.play_count(), 1);

    e.stop();
    advance(10).await;
    assert_eq!(h.audio.stops(), 1, "the voice is cut");
    let reads = h.player.reads();
    advance(3_000).await;
    assert_eq!(h.player.reads(), reads, "no more polls");

    // A settle wait pending at stop never turns into research.
    let (h, e) = setup();
    h.player.set(playing(&track("u", "Un", "Cached"), 1.0));
    e.start();
    advance(100).await;
    assert!(matches!(e.live_phase(), LivePhase::Settling { .. }));
    e.stop();
    advance(3_000).await;
    assert!(h.research.calls().is_empty());
}

// ===================================================================
// TRK
// ===================================================================

#[tokio::test(start_paused = true)]
async fn a_track_change_needs_spotify_running_with_a_track() {
    let (h, e) = setup();
    let t1 = track("n1", "Not", "Running");
    poll(&h, &e, SpotifyState { running: false, ..playing(&t1, 1.0) }).await;
    let mut no_track = playing(&t1, 1.0);
    no_track.track = None;
    poll(&h, &e, no_track).await;
    advance(2_000).await;
    assert!(h.research.calls().is_empty());
    assert_eq!(e.live_phase(), LivePhase::Idle);
}

#[tokio::test(start_paused = true)]
async fn track_identity_is_the_track_key_not_the_spotify_id() {
    let (h, e) = setup();
    poll(&h, &e, playing(&track("id-a", "David Bowie", "Heroes - 2017 Remaster"), 1.0)).await;
    advance(1_000).await;
    let emits = e.emit_count();
    poll(&h, &e, playing(&track("id-b", "David Bowie", "Heroes"), 2.0)).await;
    advance(2_000).await;
    assert_eq!(h.research.calls().len(), 1, "same song, no new live work");
    assert_eq!(e.emit_count(), emits + 1, "the id change is still news (POLL-12)");
}

#[tokio::test(start_paused = true)]
async fn rapid_skipping_lengthens_the_settle_wait() {
    let (h, e) = setup();
    let settle = |e: &RadioEngine| match e.live_phase() {
        LivePhase::Settling { delay, .. } => delay,
        other => panic!("not settling: {other:?}"),
    };
    poll(&h, &e, playing(&track("1", "A", "One"), 1.0)).await;
    advance(1).await;
    assert_eq!(settle(&e), Duration::from_millis(600), "boot track");
    advance(10).await;
    poll(&h, &e, playing(&track("2", "A", "Two"), 1.0)).await;
    advance(1).await;
    assert_eq!(settle(&e), Duration::from_millis(600), "one skip");
    advance(10).await;
    poll(&h, &e, playing(&track("3", "A", "Three"), 1.0)).await;
    advance(1).await;
    assert_eq!(settle(&e), Duration::from_millis(1_600), "two skips within 6s");
    advance(6_000).await;
    poll(&h, &e, playing(&track("4", "A", "Four"), 1.0)).await;
    advance(1).await;
    assert_eq!(settle(&e), Duration::from_millis(600), "older skips fell out of the window");
}

#[tokio::test(start_paused = true)]
async fn mid_song_boot_starts_at_25s_and_applies_to_the_boot_track_only() {
    for (pos, silent) in [(25.0, true), (24.9, false)] {
        let (h, e) = setup();
        let t = track("b", "Boot", "Song");
        h.ready_note(&t, "b-note", StoryTier::A);
        poll(&h, &e, playing(&t, pos)).await;
        advance(1_000).await;
        assert_eq!(h.audio.play_count() == 0, silent, "pos {pos}");
    }

    // A later song at 45s is not a boot: it settles normally (and stays silent
    // because uncached).
    let (h, e) = setup();
    poll(&h, &e, paused(&track("0", "First", "Song"), 0.0)).await;
    advance(1_000).await;
    poll(&h, &e, playing(&track("1", "Second", "Song"), 45.0)).await;
    advance(1).await;
    assert!(matches!(e.live_phase(), LivePhase::Settling { .. }));
}

#[tokio::test(start_paused = true)]
async fn joining_an_in_flight_lookahead_shows_the_story_without_speaking() {
    let (h, e) = setup();
    let t2 = track("j2", "Join", "Me");
    h.queue.set(vec![t2.clone()]);
    h.research.set_delay(Duration::from_millis(3_000));
    spawn_queue_poll(&e);
    advance(10).await;
    assert_eq!(h.research.calls().len(), 1);
    assert_eq!(h.research.calls()[0].mode, PrepareMode::Lookahead);
    assert_eq!(snap(&e).up_next.unwrap().status, UpNextStatus::Preloading);

    poll(&h, &e, playing(&t2, 0.5)).await;
    advance(1).await;
    assert_eq!(
        e.live_phase(),
        LivePhase::Joining {
            track_key: key_of(&t2)
        }
    );
    let progress = snap(&e).research_progress.unwrap();
    assert_eq!((progress.track_key, progress.phase), (key_of(&t2), ResearchPhase::Searching));

    let queue_calls = h.queue.calls();
    advance(3_100).await;
    assert_eq!(h.research.calls().len(), 1, "joined, not researched twice");
    let s = snap(&e);
    assert_eq!(s.current_note.unwrap().track_key, key_of(&t2));
    assert!(s.research_progress.is_none());
    advance(3_000).await;
    assert_eq!(h.audio.play_count(), 0, "a story that lands mid-song stays on the card");
    assert_eq!(h.queue.calls(), queue_calls + 1, "queue refreshed 1s after it landed");
}

#[tokio::test(start_paused = true)]
async fn a_minimal_id_story_is_re_researched_only_when_signed_in() {
    let (h, e) = setup();
    let t = track("mi", "Minimal", "Song");
    h.unvoiced_note(&t, "min", StoryTier::C);
    poll(&h, &e, playing(&t, 1.0)).await;
    advance(1).await;
    assert!(matches!(e.live_phase(), LivePhase::Settling { .. }), "Scene B with settle");
    advance(1_000).await;
    let calls = h.research.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].force_refresh);
    assert_eq!(calls[0].mode, PrepareMode::Live);
    assert_eq!(h.audio.play_count(), 0, "an upgraded story arrives mid-song: no speech");

    let (h, e) = setup_with(Options {
        chatgpt: false,
        ..Options::default()
    });
    h.unvoiced_note(&t, "min", StoryTier::C);
    poll(&h, &e, playing(&t, 1.0)).await;
    advance(2_000).await;
    assert!(h.research.calls().is_empty(), "no auth: the minimal story stands");
    assert_eq!(snap(&e).current_note.unwrap().id, "min");
}

#[tokio::test(start_paused = true)]
async fn a_cached_story_without_audio_is_voiced_then_spoken() {
    let (h, e) = setup();
    let t = track("va", "Voice", "Missing");
    let note = h.unvoiced_note(&t, "va-note", StoryTier::B);
    h.tts.set_delay(Duration::from_millis(200));
    poll(&h, &e, playing(&t, 0.5)).await;
    advance(1).await;
    assert_eq!(e.live_phase(), LivePhase::Voicing { track_key: key_of(&t) });
    assert_eq!(snap(&e).research_progress.unwrap().phase, ResearchPhase::Voicing);
    advance(1_200).await;
    assert!(h.research.calls().is_empty());
    assert_eq!(h.tts.texts(), vec![note.script.clone()]);
    assert_eq!(h.audio.play_count(), 1);
    let s = snap(&e);
    assert!(s.research_progress.is_none());
    let stored = h.store.get_broadcast_by_id("va-note").unwrap().unwrap();
    assert!(stored.audio_url.is_some(), "the voiced story is saved");
}

#[tokio::test(start_paused = true)]
async fn a_failed_scene_a_voicing_still_shows_the_story_and_tries_to_speak() {
    let (h, e) = setup();
    let t = track("vf", "Voice", "Fails");
    h.unvoiced_note(&t, "vf-note", StoryTier::A);
    h.tts.set_mode(TtsMode::Http(500));
    poll(&h, &e, playing(&t, 0.5)).await;
    advance(1_000).await;
    let s = snap(&e);
    assert_eq!(s.current_note.unwrap().id, "vf-note");
    // Auto-speak ran, hit the Hear path, and its voicing failed too.
    assert_eq!(h.tts.calls().len(), 2);
    assert_eq!(s.last_error.as_deref(), Some(VOICE_FAILED));
    assert_eq!(h.audio.play_count(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_uncached_song_shows_searching_at_once() {
    let (h, e) = setup();
    let t = track("sb", "Scene", "B");
    poll(&h, &e, playing(&t, 1.0)).await;
    advance(1).await;
    let s = snap(&e);
    let p = s.research_progress.unwrap();
    assert_eq!((p.track_key.as_str(), p.phase), (key_of(&t).as_str(), ResearchPhase::Searching));
    assert_eq!(s.last_error, None);
    assert!(h.research.calls().is_empty(), "still settling");
}

#[tokio::test(start_paused = true)]
async fn research_waits_exactly_the_600ms_settle() {
    let (h, e) = setup();
    poll(&h, &e, playing(&track("s", "Settle", "Song"), 1.0)).await;
    advance(599).await;
    assert!(h.research.calls().is_empty());
    advance(2).await;
    assert_eq!(h.research.calls().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn queue_refresh_follows_settling_500ms_on_boot_2500ms_otherwise() {
    let (h, e) = setup();
    h.research.set_delay(Duration::from_millis(10_000));
    poll(&h, &e, playing(&track("1", "Boot", "Track"), 1.0)).await;
    advance(1_099).await; // settle 600 + 499
    assert_eq!(h.queue.calls(), 0);
    advance(2).await;
    assert_eq!(h.queue.calls(), 1);

    poll(&h, &e, playing(&track("2", "Next", "Track"), 1.0)).await;
    advance(3_099).await; // settle 600 + 2499
    assert_eq!(h.queue.calls(), 1);
    advance(2).await;
    assert_eq!(h.queue.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn segue_context_needs_12s_on_the_previous_song() {
    let (h, e) = setup();
    let t0 = track("t0", "Zero", "Song");
    let t1 = track("t1", "One", "Song");
    let t2 = track("t2", "Two", "Song");
    let t3 = track("t3", "Three", "Song");
    poll(&h, &e, playing(&t0, 1.0)).await;
    advance(12_000).await;
    poll(&h, &e, playing(&t1, 1.0)).await; // left t0 after 12s: context
    advance(1_000).await;
    assert_eq!(h.research.calls()[1].previous_track_key, Some(key_of(&t0)));

    advance(4_000).await; // 5s on t1, then skip: no context at all
    poll(&h, &e, playing(&t2, 1.0)).await;
    advance(2_000).await; // two skips within 6s: the longer settle
    assert_eq!(h.research.calls()[2].previous_track_key, None);

    // Listening 12s promotes the song while it still plays (LOOK-13).
    advance(10_000).await;
    poll(&h, &e, playing(&t2, 13.0)).await;
    poll(&h, &e, playing(&t3, 1.0)).await;
    advance(1_000).await;
    assert_eq!(h.research.calls()[3].previous_track_key, Some(key_of(&t2)));
}

#[tokio::test(start_paused = true)]
async fn voicing_keeps_the_research_start_time() {
    let (h, e) = setup();
    h.research.set_delay(Duration::from_millis(100));
    h.tts.set_delay(Duration::from_millis(1_000));
    poll(&h, &e, playing(&track("vs", "Voicing", "Start"), 1.0)).await;
    advance(650).await;
    let searching = snap(&e).research_progress.unwrap();
    assert_eq!(searching.phase, ResearchPhase::Searching);
    advance(100).await;
    let voicing = snap(&e).research_progress.unwrap();
    assert_eq!(voicing.phase, ResearchPhase::Voicing);
    assert_eq!(voicing.started_at, searching.started_at);
}

#[tokio::test(start_paused = true)]
async fn ensure_does_not_re_announce_a_search_already_shown() {
    let (h, e) = setup();
    h.research.set_delay(Duration::from_millis(5_000));
    poll(&h, &e, playing(&track("ae", "Already", "Searching"), 1.0)).await;
    advance(599).await;
    let before = e.emit_count();
    advance(2).await;
    assert_eq!(h.research.calls().len(), 1);
    assert_eq!(e.emit_count(), before, "research started without a second 'searching'");
}

#[tokio::test(start_paused = true)]
async fn research_errors_show_friendly_and_timeouts_stay_silent() {
    let (h, e) = setup();
    h.research
        .fail_with(Some("OpenAI Responses API (gpt-6.2-sol, HTTP 500): boom"));
    poll(&h, &e, playing(&track("re", "Research", "Error"), 1.0)).await;
    advance(1_000).await;
    let s = snap(&e);
    assert_eq!(s.last_error.as_deref(), Some(LOOKUP_FAILED));
    assert!(s.research_progress.is_none());
    assert!(s.current_note.is_none());

    // v19 saw a timeout as "aborted": no error, progress cleared.
    let (h, e) = setup();
    h.research.time_out(true);
    poll(&h, &e, playing(&track("rt", "Research", "Timeout"), 1.0)).await;
    advance(1_000).await;
    let s = snap(&e);
    assert_eq!(s.last_error, None);
    assert!(s.research_progress.is_none());
}

#[tokio::test(start_paused = true)]
async fn an_unexpected_live_change_error_is_shown() {
    let (h, e) = setup();
    // Break the database under the engine.
    let raw = rusqlite::Connection::open(h.dir.path().join(crate::store::DB_FILE_NAME)).unwrap();
    raw.execute_batch("DROP TABLE broadcasts;").unwrap();
    poll(&h, &e, playing(&track("db", "Broken", "Store"), 1.0)).await;
    advance(1_000).await;
    let s = snap(&e);
    assert_eq!(s.last_error.as_deref(), Some(SOMETHING_WRONG));
    assert!(s.research_progress.is_none());
}

#[tokio::test(start_paused = true)]
async fn speaking_into_a_ready_song_keeps_the_duck_otherwise_the_music_comes_back() {
    let (h, e) = setup();
    let t1 = track("h1", "Hand", "Off");
    let t2 = track("h2", "Hand", "Over");
    h.ready_note(&t1, "h1-note", StoryTier::A);
    h.ready_note(&t2, "h2-note", StoryTier::A);
    poll(&h, &e, playing(&t1, 0.5)).await;
    advance(1_000).await;
    assert_eq!(h.player.volume(), 52.0, "ducked to 80 x 0.65");

    poll(&h, &e, playing(&t2, 0.2)).await;
    advance(50).await;
    assert_eq!(h.audio.stops(), 1, "the first voice is cut");
    assert_eq!(h.player.volume(), 52.0, "no jump back up between songs");
    advance(200).await;
    assert_eq!(h.audio.play_count(), 2);
    advance(6_000).await;
    assert_eq!(h.player.volume(), 80.0, "the true original comes back at the end");

    // Into an uncached song: the music fades back up at once.
    let (h, e) = setup();
    h.ready_note(&t1, "h1-note", StoryTier::A);
    poll(&h, &e, playing(&t1, 0.5)).await;
    advance(1_000).await;
    poll(&h, &e, playing(&track("u", "Un", "Cached"), 0.2)).await;
    advance(900).await;
    assert_eq!(h.player.volume(), 80.0);
    assert_eq!(ducking_phase(&e), DuckingPhase::Idle);
}

// TRK-23: a ready song that would have spoken is replaced before its voice
// starts, by a song with nothing ready: the duck it was handed is given back.
// (Inside Scene A nothing can supersede it, so the guard there never fires;
// the next song's TRK-22 check is what restores the volume.)
#[tokio::test(start_paused = true)]
async fn a_ready_song_skipped_before_it_speaks_gives_the_volume_back() {
    let (h, e) = setup();
    let t1 = track("s1", "Skip", "One");
    let t2 = track("s2", "Skip", "Two");
    h.ready_note(&t1, "s1-note", StoryTier::A);
    h.ready_note(&t2, "s2-note", StoryTier::A);
    poll(&h, &e, playing(&t1, 0.5)).await;
    advance(1_000).await;
    assert_eq!(h.player.volume(), 52.0);

    poll(&h, &e, playing(&t2, 0.2)).await;
    advance(10).await;
    assert_eq!(h.player.volume(), 52.0, "duck handed over to the ready song");
    poll(&h, &e, playing(&track("s3", "Not", "Ready"), 0.1)).await;
    advance(1_000).await;
    assert_eq!(h.player.volume(), 80.0);
    assert_eq!(ducking_phase(&e), DuckingPhase::Idle);
    assert_eq!(h.audio.play_count(), 1, "the skipped song never spoke");
}

#[tokio::test(start_paused = true)]
async fn press_play_needs_a_position_under_1_5s_and_no_research_in_progress() {
    let (h, e) = setup();
    let t = track("pp", "Press", "Play");
    h.ready_note(&t, "pp-note", StoryTier::A);
    poll(&h, &e, paused(&t, 0.0)).await;
    advance(100).await;
    poll(&h, &e, playing(&t, 1.5)).await;
    advance(1_000).await;
    assert_eq!(h.audio.play_count(), 0, "1.5s is too late");

    poll(&h, &e, paused(&t, 1.6)).await;
    poll(&h, &e, paused(&t, 0.0)).await;
    poll(&h, &e, playing(&t, 1.4)).await;
    advance(1_000).await;
    assert_eq!(h.audio.play_count(), 1);
}

#[tokio::test(start_paused = true)]
async fn selecting_a_history_story_cancels_live_work_and_shows_it() {
    let (h, e) = setup();
    let old = h.unvoiced_note(&track("hx", "History", "Song"), "hist", StoryTier::A);
    assert_eq!(e.select_note_by_id("nope").unwrap(), None);

    h.research.set_delay(Duration::from_millis(2_000));
    poll(&h, &e, playing(&track("lv", "Live", "Song"), 1.0)).await;
    advance(700).await; // researching
    let cancel = h.research.calls()[0].cancel.clone().unwrap();
    let shown = e.select_note_by_id("hist").unwrap().unwrap();
    assert_eq!(shown.id, old.id);
    assert!(cancel.is_cancelled());
    assert_eq!(e.live_phase(), LivePhase::Viewing);
    advance(3_000).await;
    let s = snap(&e);
    assert_eq!(s.current_note.unwrap().id, "hist", "superseded work never lands");
    assert!(s.research_progress.is_none());
    assert_eq!(s.last_error, None);
    assert!(h.tts.calls().is_empty());

    // Selecting also stops a pending settle wait.
    let (h, e) = setup();
    h.unvoiced_note(&track("hx", "History", "Song"), "hist", StoryTier::A);
    poll(&h, &e, playing(&track("lv", "Live", "Song"), 1.0)).await;
    advance(100).await;
    e.select_note_by_id("hist").unwrap();
    advance(2_000).await;
    assert!(h.research.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn return_to_live_shows_the_stored_story_or_researches_it() {
    // No live track: the card stays as it is.
    let (h, e) = setup();
    let hist = h.unvoiced_note(&track("hx", "History", "Song"), "hist", StoryTier::A);
    assert_eq!(e.return_to_live_track().unwrap(), None, "empty card stays empty");
    e.select_note_by_id(&hist.id).unwrap();
    assert_eq!(e.return_to_live_track().unwrap().unwrap().id, hist.id);

    // A stored story for the live song: shown, not spoken.
    let t = track("lv", "Live", "Song");
    let live = h.ready_note(&t, "live-note", StoryTier::A);
    poll(&h, &e, paused(&t, 30.0)).await;
    advance(100).await;
    e.select_note_by_id("hist").unwrap();
    h.player.set(playing(&t, 31.0));
    let back = e.return_to_live_track().unwrap().unwrap();
    assert_eq!(back.id, live.id);
    assert_eq!(snap(&e).current_note.unwrap().id, live.id);
    advance(2_000).await;
    assert_eq!(h.audio.play_count(), 0);

    // No stored story: a live track change with the normal settle.
    let (h, e) = setup();
    h.unvoiced_note(&track("hx", "History", "Song"), "hist", StoryTier::A);
    let t2 = track("nw", "New", "Song");
    poll(&h, &e, paused(&t2, 1.0)).await;
    e.select_note_by_id("hist").unwrap(); // cancels the boot settle
    assert_eq!(e.return_to_live_track().unwrap(), None);
    advance(599).await;
    assert!(h.research.calls().is_empty());
    advance(500).await;
    assert_eq!(h.research.track_ids(), vec!["nw"]);
    assert_eq!(snap(&e).current_note.unwrap().track_key, key_of(&t2));
}

#[tokio::test(start_paused = true)]
async fn signing_in_upgrades_the_live_minimal_story_at_once_without_speaking() {
    let (h, e) = setup_with(Options {
        chatgpt: false,
        ..Options::default()
    });
    let t = track("au", "Auth", "Song");
    h.unvoiced_note(&t, "min", StoryTier::C);
    poll(&h, &e, playing(&t, 1.0)).await;
    advance(2_000).await;
    assert!(h.research.calls().is_empty());

    h.secrets
        .save_oauth_token(&token(OAuthProvider::Chatgpt))
        .unwrap();
    let emits = e.emit_count();
    let queue_calls = h.queue.calls();
    e.on_auth_updated().unwrap();
    assert!(e.emit_count() > emits);
    advance(1).await;
    assert_eq!(h.queue.calls(), queue_calls + 1, "the queue is read at once");
    let calls = h.research.calls();
    assert_eq!(calls.len(), 1, "forced: no settle wait");
    assert!(calls[0].force_refresh);
    advance(3_000).await;
    assert_eq!(h.audio.play_count(), 0);
    assert_eq!(snap(&e).current_note.unwrap().source_mode, SourceMode::LiveResearch);

    // A real story is left alone.
    e.on_auth_updated().unwrap();
    advance(2_000).await;
    assert_eq!(h.research.calls().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn refresh_re_researches_from_scratch_and_never_speaks() {
    let (h, e) = setup();
    assert_eq!(e.refresh_current_track().await.unwrap(), None, "nothing to refresh");

    let t = track("rf", "Refresh", "Me");
    h.ready_note(&t, "cached", StoryTier::A);
    poll(&h, &e, playing(&t, 40.0)).await; // mid-song boot: card only
    advance(100).await;
    let refreshed = e.refresh_current_track().await.unwrap().unwrap();
    let calls = h.research.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].force_refresh);
    assert!(calls[0].cancel.is_none(), "a refresh is not abortable");
    assert_ne!(refreshed.id, "cached");
    assert_eq!(snap(&e).current_note.unwrap().id, refreshed.id);
    advance(3_000).await;
    assert_eq!(h.audio.play_count(), 0);
    assert_eq!(e.live_phase(), LivePhase::Idle);

    // With Spotify gone, the card's song is refreshed.
    let (h, e) = setup();
    let hist = h.unvoiced_note(&track("hc", "Card", "Song"), "card", StoryTier::B);
    e.select_note_by_id(&hist.id).unwrap();
    e.refresh_current_track().await.unwrap();
    assert_eq!(h.research.track_ids(), vec!["hc"]);
}

#[tokio::test(start_paused = true)]
async fn timings_default_to_v19_and_can_be_shortened() {
    let t = EngineTiming::default();
    assert_eq!(t.settle_delay, Duration::from_millis(600));
    assert_eq!(t.rapid_settle_delay, Duration::from_millis(1_600));
    assert_eq!(t.rapid_window, Duration::from_millis(6_000));
    assert_eq!(t.queue_delay, Duration::from_millis(2_500));
    assert_eq!(t.context_dwell, Duration::from_millis(12_000));
    assert_eq!(t.mid_song_boot_sec, 25.0);
    assert_eq!(POLL_INTERVAL, Duration::from_millis(500));
    assert_eq!(QUEUE_POLL_INTERVAL, Duration::from_millis(12_000));

    // The vitest timings.
    let (h, e) = setup_with(Options {
        timing: EngineTiming {
            settle_delay: Duration::from_millis(35),
            rapid_settle_delay: Duration::from_millis(70),
            rapid_window: Duration::from_millis(500),
            queue_delay: Duration::from_millis(60),
            context_dwell: Duration::from_millis(120),
            mid_song_boot_sec: 25.0,
        },
        ..Options::default()
    });
    poll(&h, &e, playing(&track("f", "Fast", "Song"), 1.0)).await;
    advance(34).await;
    assert!(h.research.calls().is_empty());
    advance(2).await;
    assert_eq!(h.research.calls().len(), 1);
}

// ===================================================================
// SPK
// ===================================================================

#[tokio::test(start_paused = true)]
async fn tier_c_and_d_stories_are_never_spoken_automatically() {
    for tier in [StoryTier::C, StoryTier::D] {
        let (h, e) = setup_with(Options {
            chatgpt: false, // keep the minimal story as it is
            ..Options::default()
        });
        let t = track("c", "Tier", "C");
        h.ready_note(&t, "c-note", tier);
        poll(&h, &e, playing(&t, 0.5)).await;
        advance(2_000).await;
        assert_eq!(h.audio.play_count(), 0, "{tier:?}");
        assert!(h.tts.calls().is_empty(), "{tier:?} is never voiced automatically");
    }
}

#[tokio::test(start_paused = true)]
async fn auto_speech_needs_playing_and_the_first_72_percent() {
    // (duration, position, speaks)
    let cases = [
        (210.0, 151.0, true),
        (210.0, 152.0, false), // past 72% of 210s = 151.2s
        (30.0, 29.0, true),    // 30s or shorter: no window
        (0.0, 172.0, true),    // unknown duration: 240s assumed (172.8s)
        (0.0, 173.0, false),
    ];
    for (duration, pos, speaks) in cases {
        let (h, e) = setup();
        poll(&h, &e, paused(&track("0", "Boot", "Song"), 0.0)).await; // so the next is not a boot
        advance(1_000).await;
        let mut t = track("w", "Window", "Song");
        t.duration_sec = duration;
        let mut note = h.ready_note(&t, "w-note", StoryTier::A);
        note.track.duration_sec = 0.0;
        h.store.save_broadcast(&note).unwrap();
        poll(&h, &e, playing(&t, pos)).await;
        advance(1_000).await;
        assert_eq!(h.audio.play_count() == 1, speaks, "{duration}s at {pos}s");
    }

    // Paused: shown, not spoken.
    let (h, e) = setup();
    let t = track("p", "Paused", "Song");
    h.ready_note(&t, "p-note", StoryTier::A);
    poll(&h, &e, paused(&t, 0.5)).await;
    advance(2_000).await;
    assert_eq!(h.audio.play_count(), 0);
    assert_eq!(snap(&e).current_note.unwrap().id, "p-note");
}

#[tokio::test(start_paused = true)]
async fn a_stale_segue_rewrite_still_speaks() {
    let (h, e) = setup();
    let t0 = track("s0", "Before", "Song");
    let t1 = track("s1", "After", "Song");
    let mut stale = h.ready_note(&t1, "stale", StoryTier::A);
    stale.segue_from = Some("Somebody — Else".into());
    h.store.save_broadcast(&stale).unwrap();
    // `save_broadcast` keeps segue_from of an existing row; write a fresh one.
    let raw = rusqlite::Connection::open(h.dir.path().join(crate::store::DB_FILE_NAME)).unwrap();
    raw.execute("UPDATE broadcasts SET segue_from = 'Somebody — Else' WHERE id = 'stale'", [])
        .unwrap();

    poll(&h, &e, playing(&t0, 1.0)).await;
    advance(12_100).await;
    h.research.use_segue(true);
    poll(&h, &e, playing(&t1, 0.3)).await;
    advance(1).await;
    assert!(matches!(e.live_phase(), LivePhase::Settling { .. }));
    advance(2_000).await;
    let calls = h.research.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].previous_track_key, Some(key_of(&t0)));
    let note = snap(&e).current_note.unwrap();
    assert_eq!(note.segue_from.as_deref(), Some("Before — Song"));
    assert_eq!(h.audio.play_count(), 1, "rewritten at the start of the song: spoken");
}

#[tokio::test(start_paused = true)]
async fn only_the_story_script_is_ever_voiced() {
    let (h, e) = setup();
    let t = track("sc", "Script", "Only");
    poll(&h, &e, paused(&t, 0.0)).await;
    advance(1_000).await;
    let note = snap(&e).current_note.unwrap();
    poll(&h, &e, playing(&t, 0.2)).await;
    advance(1_000).await;
    assert_eq!(h.tts.texts(), vec![note.script.clone()]);
    assert_eq!(
        h.audio.plays(),
        vec![e.resolve_audio_file_path(note.audio_url.as_deref()).unwrap()],
        "the story's own audio, nothing before it"
    );
}

#[tokio::test(start_paused = true)]
async fn hear_has_no_gates_and_needs_a_fish_key() {
    // Signed out, so the minimal story is not re-researched underneath.
    let (h, e) = setup_with(Options {
        chatgpt: false,
        ..Options::default()
    });
    let t = track("hr", "Hear", "Me");
    let note = h.unvoiced_note(&t, "hear", StoryTier::C);
    poll(&h, &e, paused(&t, 150.0)).await;
    advance(100).await;
    tokio::spawn(e.clone().play_note_over_mac(note.clone(), None));
    advance(1_000).await;
    assert_eq!(h.audio.play_count(), 1, "paused, tier C, late in the song: still plays");
    assert_eq!(h.tts.texts(), vec![note.script.clone()]);

    let (h, e) = setup();
    let note = h.unvoiced_note(&t, "hear", StoryTier::A);
    h.tts.set_mode(TtsMode::NoKey);
    tokio::spawn(e.clone().play_note_over_mac(note, None));
    advance(1_000).await;
    assert_eq!(h.audio.play_count(), 0);
    assert_eq!(snap(&e).last_error.as_deref(), Some(NEEDS_FISH_KEY));
}

#[tokio::test(start_paused = true)]
async fn speaking_clears_the_last_error_and_passes_the_ducking_settings() {
    let (h, e) = setup();
    h.research.fail_with(Some("OpenAI Responses API (x, HTTP 500): boom"));
    let t = track("sp", "Speak", "Now");
    poll(&h, &e, playing(&t, 1.0)).await;
    advance(1_000).await;
    assert!(snap(&e).last_error.is_some());

    let patch = crate::store::SettingsPatch {
        ducking_ratio: Some(0.5),
        ..Default::default()
    };
    h.store.update_settings(&patch, &*h.secrets).unwrap();
    let note = h.ready_note(&t, "sp-note", StoryTier::A);
    let reads = h.player.reads();
    poll(&h, &e, playing(&t, 1.2)).await;
    tokio::spawn(e.clone().play_note_over_mac(note, None));
    advance(10).await;
    assert_eq!(snap(&e).last_error, None);
    advance(700).await;
    let ducking = e.broadcaster().get_ducking_status();
    assert_eq!(ducking.phase, DuckingPhase::Speaking);
    assert_eq!(ducking.speaking_note_id.as_deref(), Some("sp-note"));
    assert_eq!(ducking.speaking_duration_sec, Some(5.0));
    assert_eq!(ducking.ducked_volume, Some(40.0), "80 x 0.5");
    assert_eq!(h.player.reads(), reads + 1, "only the poll read Spotify");
}

#[tokio::test(start_paused = true)]
async fn a_speaking_error_is_shown() {
    let (h, e) = setup();
    let note = h.unvoiced_note(&track("se", "Speak", "Error"), "se", StoryTier::A);
    h.player.fail_hard();
    tokio::spawn(e.clone().play_note_over_mac(note, None));
    advance(1_000).await;
    assert_eq!(snap(&e).last_error.as_deref(), Some(SOMETHING_WRONG));
    assert_eq!(ducking_phase(&e), DuckingPhase::Idle);
}

// ===================================================================
// DUCK (engine side)
// ===================================================================

async fn ready_up_next(h: &Harness, e: &Arc<RadioEngine>, t1: &SpotifyTrack, t2: &SpotifyTrack) {
    h.queue.set(vec![t2.clone()]);
    poll(h, e, paused(t1, 100.0)).await;
    advance(1_000).await;
    e.poll_queue_once().await;
    assert_eq!(snap(e).up_next.unwrap().status, UpNextStatus::Ready);
}

#[tokio::test(start_paused = true)]
async fn the_music_is_pre_ducked_1_6s_before_a_prepared_next_song() {
    let (h, e) = setup();
    let t1 = track("e1", "End", "Of Song");
    let t2 = track("e2", "Next", "Ready");
    h.ready_note(&t2, "e2-note", StoryTier::A);
    ready_up_next(&h, &e, &t1, &t2).await;

    poll(&h, &e, playing(&t1, 208.3)).await; // 1.7s left: too early
    advance(100).await;
    assert!(h.player.volume_sets().is_empty());
    poll(&h, &e, playing(&t1, 208.5)).await; // 1.5s left
    advance(700).await;
    assert_eq!(h.player.volume(), 52.0);
    let sets = h.player.volume_sets().len();
    poll(&h, &e, playing(&t1, 209.0)).await;
    advance(100).await;
    assert_eq!(h.player.volume_sets().len(), sets, "pre-ducked once per up-next song");

    // The next song starts already lowered and speaks without a second duck.
    poll(&h, &e, playing(&t2, 0.2)).await;
    advance(1_000).await;
    assert_eq!(h.audio.play_count(), 1);
    assert_eq!(h.player.volume_sets().len(), sets, "no ramp down again");
    advance(5_000).await;
    assert_eq!(h.player.volume(), 80.0);
}

#[tokio::test(start_paused = true)]
async fn no_pre_duck_for_short_songs_silent_stories_or_missing_audio() {
    let t1 = track("e1", "End", "Of Song");
    let t2 = track("e2", "Next", "Song");
    for variant in ["short", "tier-d", "no-audio"] {
        let (h, e) = setup();
        let mut current = t1.clone();
        match variant {
            "short" => {
                h.ready_note(&t2, "n", StoryTier::A);
                current.duration_sec = 15.0;
            }
            "tier-d" => {
                h.ready_note(&t2, "n", StoryTier::D);
            }
            _ => {
                h.unvoiced_note(&t2, "n", StoryTier::A);
            }
        }
        h.queue.set(vec![t2.clone()]);
        poll(&h, &e, paused(&current, 1.0)).await;
        advance(1_000).await;
        e.poll_queue_once().await;
        if variant == "no-audio" {
            // Lookahead voiced it; the file has gone since.
            for f in std::fs::read_dir(h.store.audio_dir()).unwrap() {
                std::fs::remove_file(f.unwrap().path()).unwrap();
            }
        }
        // Force "ready" even where lookahead would not call it ready.
        {
            let mut st = e.lock();
            st.up_next = Some(UpNextItem {
                track: t2.clone(),
                status: UpNextStatus::Ready,
            });
        }
        let pos = current.duration_sec - 1.0;
        poll(&h, &e, playing(&current, pos)).await;
        advance(700).await;
        assert!(h.player.volume_sets().is_empty(), "{variant}");
    }
}

#[tokio::test(start_paused = true)]
async fn pausing_while_speaking_restores_the_music() {
    let (h, e) = setup();
    let t = track("pz", "Pause", "Me");
    h.ready_note(&t, "pz-note", StoryTier::A);
    poll(&h, &e, playing(&t, 0.5)).await;
    advance(1_000).await;
    assert!(e.broadcaster().is_ducked_or_active());
    poll(&h, &e, paused(&t, 1.5)).await;
    assert_eq!(h.audio.stops(), 1);
    advance(1_000).await;
    assert_eq!(h.player.volume(), 80.0);
    assert_eq!(ducking_phase(&e), DuckingPhase::Idle);
}

#[tokio::test(start_paused = true)]
async fn stop_emits_once_when_nothing_else_did() {
    let (h, e) = setup();
    let before = e.emit_count();
    e.stop_broadcast().await;
    assert_eq!(e.emit_count(), before + 1);

    // While speaking, the ducking changes are the emits.
    let t = track("st", "Stop", "Me");
    h.ready_note(&t, "st-note", StoryTier::A);
    poll(&h, &e, playing(&t, 0.5)).await;
    advance(1_000).await;
    let before = e.emit_count();
    e.stop_broadcast().await;
    assert_eq!(h.player.volume(), 80.0);
    assert!(e.emit_count() >= before + 2, "restoring, then idle");
}

#[tokio::test(start_paused = true)]
async fn every_ducking_change_is_a_snapshot() {
    let (h, e) = setup();
    let t = track("dk", "Duck", "Status");
    h.ready_note(&t, "dk-note", StoryTier::A);
    let rx = e.subscribe();
    poll(&h, &e, playing(&t, 0.5)).await;
    advance(10).await;
    assert_eq!(rx.borrow().ducking.phase, DuckingPhase::DuckingDown);
    advance(700).await;
    assert_eq!(rx.borrow().ducking.phase, DuckingPhase::Speaking);
    advance(3_000).await;
    assert_eq!(rx.borrow().ducking.phase, DuckingPhase::Restoring);
    advance(1_000).await;
    assert_eq!(rx.borrow().ducking.phase, DuckingPhase::Idle);
}

// ===================================================================
// LOOK
// ===================================================================

#[tokio::test(start_paused = true)]
async fn a_newer_queue_refresh_replaces_the_pending_one() {
    let (h, e) = setup();
    let t1 = track("q1", "Queue", "One");
    let t2 = track("q2", "Queue", "Two");
    h.ready_note(&t1, "q1-note", StoryTier::D);
    h.ready_note(&t2, "q2-note", StoryTier::D);
    poll(&h, &e, playing(&t1, 0.5)).await; // refresh in 1000ms
    advance(400).await;
    poll(&h, &e, playing(&t2, 0.5)).await; // replaces it: refresh at 1400ms
    advance(700).await; // t = 1100
    assert_eq!(h.queue.calls(), 0);
    advance(400).await; // t = 1500
    assert_eq!(h.queue.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn without_spotify_queue_access_up_next_is_cleared() {
    let (h, e) = setup();
    let t2 = track("u2", "Up", "Next");
    h.ready_note(&t2, "u2", StoryTier::A);
    h.queue.set(vec![t2]);
    e.poll_queue_once().await;
    assert!(snap(&e).up_next.is_some());
    h.secrets.delete_oauth_token(OAuthProvider::Spotify).unwrap();
    let emits = e.emit_count();
    e.poll_queue_once().await;
    assert!(snap(&e).up_next.is_none());
    assert_eq!(e.emit_count(), emits + 1);
    e.poll_queue_once().await;
    assert_eq!(e.emit_count(), emits + 1, "already clear: no emit");
}

#[tokio::test(start_paused = true)]
async fn lookahead_prepares_only_the_first_queued_song_after_the_live_one() {
    let (h, e) = setup();
    let t1 = track("l1", "Live", "Song");
    let t2 = track("l2", "Next", "Song");
    let t3 = track("l3", "Later", "Song");
    h.ready_note(&t1, "l1-note", StoryTier::C);
    poll(&h, &e, paused(&t1, 1.0)).await;
    h.queue.set(vec![t1.clone(), t2.clone(), t3]);
    let emits = e.emit_count();
    e.poll_queue_once().await;
    assert_eq!(h.queue.limits(), vec![QUEUE_LOOKAHEAD]);
    assert_eq!(QUEUE_LOOKAHEAD, 4);
    let calls = h.research.calls();
    assert_eq!(h.research.track_ids(), vec!["l2"]);
    assert_eq!(calls[0].mode, PrepareMode::Lookahead);
    assert!(calls[0].cancel.is_none(), "lookahead is never aborted (LOOK-12)");
    assert!(!calls[0].force_refresh);
    assert_eq!(h.tts.calls().len(), 1, "voiced ahead of time");
    let up = snap(&e).up_next.unwrap();
    assert_eq!((up.track.id.as_str(), up.status), ("l2", UpNextStatus::Ready));
    assert!(e.emit_count() >= emits + 2, "preloading, then ready");

    // Already ready: no work and no emit.
    let emits = e.emit_count();
    e.poll_queue_once().await;
    assert_eq!(h.research.calls().len(), 1);
    assert_eq!(e.emit_count(), emits);

    // Nothing queued but the live song: up next clears.
    h.queue.set(vec![t1]);
    e.poll_queue_once().await;
    assert!(snap(&e).up_next.is_none());
}

#[tokio::test(start_paused = true)]
async fn lookahead_upgrades_minimal_stories_and_segues_only_from_the_live_song() {
    let (h, e) = setup();
    let t1 = track("g1", "Live", "Song");
    let t2 = track("g2", "Next", "Song");
    h.unvoiced_note(&t2, "min", StoryTier::C);
    h.queue.set(vec![t2.clone()]);
    poll(&h, &e, playing(&t1, 1.0)).await;
    advance(1_000).await;
    e.poll_queue_once().await;
    let c = h.research.calls();
    let lookahead = c.iter().find(|c| c.mode == PrepareMode::Lookahead).unwrap();
    assert!(lookahead.force_refresh, "minimal_id with auth is upgraded");
    assert_eq!(lookahead.previous_track_key, None, "t1 is not context yet");

    // After 12s on t1, its story is the segue base.
    advance(12_000).await;
    poll(&h, &e, playing(&t1, 14.0)).await;
    let t3 = track("g3", "Third", "Song");
    h.queue.set(vec![t3]);
    e.poll_queue_once().await;
    let last = h.research.calls().last().cloned().unwrap();
    assert_eq!(last.previous_track_key, Some(key_of(&t1)));
}

#[tokio::test(start_paused = true)]
async fn lookahead_treats_a_mismatched_segue_as_stale_even_signed_out() {
    let (h, e) = setup_with(Options {
        chatgpt: false,
        ..Options::default()
    });
    let t2 = track("ss", "Stale", "Segue");
    h.ready_note(&t2, "seg", StoryTier::A);
    let raw = rusqlite::Connection::open(h.dir.path().join(crate::store::DB_FILE_NAME)).unwrap();
    raw.execute("UPDATE broadcasts SET segue_from = 'Old — Song' WHERE id = 'seg'", [])
        .unwrap();
    h.queue.set(vec![t2]);
    e.poll_queue_once().await;
    assert_eq!(h.research.calls().len(), 1, "open question 5: no auth check here");
}

#[tokio::test(start_paused = true)]
async fn lookahead_reports_preloading_while_the_song_is_prepared_elsewhere() {
    let (h, e) = setup();
    let t2 = track("pl", "Pre", "Loading");
    let card = h.unvoiced_note(&t2, "card", StoryTier::A);
    e.select_note_by_id(&card.id).unwrap();
    h.research.set_delay(Duration::from_millis(5_000));
    let refresh = {
        let e = e.clone();
        tokio::spawn(async move { e.refresh_current_track().await })
    };
    advance(10).await;
    h.queue.set(vec![t2]);
    e.poll_queue_once().await;
    assert_eq!(snap(&e).up_next.unwrap().status, UpNextStatus::Preloading);
    assert_eq!(h.research.calls().len(), 1, "not prepared twice");
    refresh.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn lookahead_outcome_is_ready_or_queued() {
    // Silent tier C: ready without audio.
    let (h, e) = setup();
    h.research.set_tier(StoryTier::C);
    h.queue.set(vec![track("o1", "Out", "Come")]);
    e.poll_queue_once().await;
    assert_eq!(snap(&e).up_next.unwrap().status, UpNextStatus::Ready);
    assert!(h.tts.calls().is_empty());

    // Speakable but no voice (no Fish key): queued.
    let (h, e) = setup();
    h.tts.set_mode(TtsMode::NoKey);
    h.queue.set(vec![track("o2", "Out", "Come")]);
    e.poll_queue_once().await;
    assert_eq!(snap(&e).up_next.unwrap().status, UpNextStatus::Queued);

    // Research fails: queued, and the error is not shown (LOOK-16).
    let (h, e) = setup();
    h.research.fail_with(Some("OpenAI Responses API (x, HTTP 500): boom"));
    h.queue.set(vec![track("o3", "Out", "Come")]);
    e.poll_queue_once().await;
    let s = snap(&e);
    assert_eq!(s.up_next.unwrap().status, UpNextStatus::Queued);
    assert_eq!(s.last_error, None);

    // Up next changed meanwhile: the old outcome is dropped.
    let (h, e) = setup();
    h.research.set_delay(Duration::from_millis(1_000));
    h.queue.set(vec![track("o4", "Out", "Come")]);
    spawn_queue_poll(&e);
    advance(10).await;
    e.on_spotify_disconnected();
    advance(2_000).await;
    assert!(snap(&e).up_next.is_none());
}

#[tokio::test(start_paused = true)]
async fn a_skip_never_aborts_lookahead() {
    let (h, e) = setup();
    let t2 = track("nx", "Next", "Song");
    h.queue.set(vec![t2.clone()]);
    h.research.set_delay(Duration::from_millis(2_000));
    spawn_queue_poll(&e);
    advance(10).await;
    poll(&h, &e, playing(&track("o", "Other", "Song"), 1.0)).await;
    poll(&h, &e, playing(&track("p", "Another", "Song"), 1.0)).await;
    advance(3_000).await;
    assert!(h.store.get_latest_broadcast_for_track(&key_of(&t2)).unwrap().is_some());
    assert_eq!(snap(&e).up_next.unwrap().status, UpNextStatus::Ready);
}

#[tokio::test(start_paused = true)]
async fn recent_categories_keep_the_newest_three_unique() {
    let (h, e) = setup();
    let cats = [
        FactCategory::StudioCraft,
        FactCategory::SenseOfPlace,
        FactCategory::StudioCraft,
        FactCategory::CreativeTension,
        FactCategory::ListeningCue,
    ];
    for (i, cat) in cats.iter().enumerate() {
        h.research.set_category(*cat);
        poll(&h, &e, playing(&track(&format!("c{i}"), "Cat", &format!("Song {i}")), 1.0)).await;
        advance(12_100).await;
    }
    poll(&h, &e, playing(&track("last", "Cat", "Last"), 1.0)).await;
    advance(1_000).await;
    let calls = h.research.calls();
    assert_eq!(calls[2].recent_categories, vec![FactCategory::SenseOfPlace, FactCategory::StudioCraft]);
    assert_eq!(
        calls[3].recent_categories,
        vec![FactCategory::StudioCraft, FactCategory::SenseOfPlace],
        "a repeat moves to the front"
    );
    assert_eq!(
        calls.last().unwrap().recent_categories,
        vec![
            FactCategory::ListeningCue,
            FactCategory::CreativeTension,
            FactCategory::StudioCraft
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn disconnecting_spotify_clears_up_next_and_the_pre_duck_mark() {
    let (h, e) = setup();
    let t1 = track("d1", "End", "Song");
    let t2 = track("d2", "Next", "Song");
    h.ready_note(&t2, "d2-note", StoryTier::A);
    ready_up_next(&h, &e, &t1, &t2).await;
    poll(&h, &e, playing(&t1, 208.8)).await;
    advance(7_000).await; // pre-duck, then the watchdog restores
    assert_eq!(h.player.volume(), 80.0);
    let sets = h.player.volume_sets().len();

    let emits = e.emit_count();
    e.on_spotify_disconnected();
    assert!(snap(&e).up_next.is_none());
    assert_eq!(e.emit_count(), emits + 1);

    // With up next ready again, the same song can be pre-ducked again.
    e.poll_queue_once().await;
    poll(&h, &e, playing(&t1, 209.0)).await;
    advance(700).await;
    assert!(h.player.volume_sets().len() > sets);
}

// ===================================================================
// Snapshots, chat key, API-facing engine behaviour
// ===================================================================

#[tokio::test(start_paused = true)]
async fn subscribers_get_the_current_snapshot_then_only_changes() {
    let (h, e) = setup();
    let mut rx = e.subscribe();
    assert!(rx.borrow_and_update().current_note.is_none());
    e.emit();
    assert!(!rx.has_changed().unwrap(), "identical snapshot not repeated");
    h.unvoiced_note(&track("n", "New", "Note"), "n", StoryTier::A);
    e.select_note_by_id("n").unwrap();
    assert!(rx.has_changed().unwrap());
    assert_eq!(rx.borrow_and_update().current_note.as_ref().unwrap().id, "n");
    assert!(rx.borrow().recent_notes.is_empty(), "the event snapshot is slim");
    assert_eq!(e.snapshot().unwrap().recent_notes.len(), 1, "the full one lists stories");
}

#[tokio::test(start_paused = true)]
async fn chat_follows_the_song_being_researched_else_the_card() {
    let (h, e) = setup();
    let card = h.unvoiced_note(&track("c", "Card", "Song"), "card", StoryTier::A);
    let live = track("l", "Live", "Song");
    for (key, content) in [(card.track_key.clone(), "about card"), (key_of(&live), "about live")] {
        h.store
            .add_chat_message(&crate::types::ChatMessage {
                id: content.into(),
                track_key: key,
                role: crate::types::ChatRole::User,
                content: content.into(),
                sources: None,
                created_at: "2026-12-10T00:00:00.000Z".into(),
            })
            .unwrap();
    }
    e.select_note_by_id("card").unwrap();
    assert_eq!(snap(&e).chat_messages[0].content, "about card");
    poll(&h, &e, playing(&live, 1.0)).await;
    advance(1).await;
    assert_eq!(snap(&e).chat_messages[0].content, "about live");

    let (_h, e) = setup();
    assert!(snap(&e).chat_messages.is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_snapshot_serializes_like_shared_types() {
    let (h, e) = setup();
    let t = track("js", "Json", "Shape");
    poll(&h, &e, playing(&t, 1.0)).await;
    advance(1).await;
    let v = serde_json::to_value(snap(&e)).unwrap();
    for key in [
        "spotify",
        "currentNote",
        "upNext",
        "recentNotes",
        "chatMessages",
        "ducking",
        "tts",
        "settings",
        "researchProgress",
        "lastError",
    ] {
        assert!(v.get(key).is_some(), "{key}");
    }
    assert!(v["currentNote"].is_null() && v["upNext"].is_null() && v["lastError"].is_null());
    assert_eq!(v["researchProgress"]["phase"], "searching");
    assert_eq!(v["spotify"]["playerState"], "playing");
    assert_eq!(v["ducking"], serde_json::json!({ "active": false, "phase": "idle" }));
    assert!(v["spotify"]["track"].get("artworkUrl").is_none(), "unset optionals are omitted");
    assert_eq!(v["tts"]["engine"], "fish-audio");
}

#[tokio::test(start_paused = true)]
async fn resynth_re_voices_the_card_or_says_fish_is_missing() {
    let (h, e) = setup();
    let note = h.unvoiced_note(&track("rs", "Re", "Synth"), "rs", StoryTier::A);
    e.select_note_by_id("rs").unwrap();
    let updated = e
        .resynthesize_current_note(VoiceId::FishAdrian, 1.2)
        .await
        .unwrap();
    assert!(updated.audio_url.is_some());
    assert_eq!(updated.voice_speed, None, "open question 4: speed is not recorded");
    assert_eq!(h.tts.calls()[0].speed, 1.2);
    assert_eq!(h.tts.calls()[0].text, note.script);
    assert_eq!(snap(&e).current_note.unwrap().audio_url, updated.audio_url);

    h.tts.set_mode(TtsMode::NoKey);
    let same = e.resynthesize_current_note(VoiceId::FishAdrian, 1.0).await;
    assert_eq!(same.unwrap().id, "rs");
    assert_eq!(snap(&e).last_error.as_deref(), Some(NEEDS_FISH_KEY));

    h.tts.set_mode(TtsMode::Http(500));
    e.resynthesize_current_note(VoiceId::FishAdrian, 1.0).await;
    assert_eq!(snap(&e).last_error.as_deref(), Some(VOICE_FAILED));

    h.tts.set_mode(TtsMode::Ok);
    e.resynthesize_current_note(VoiceId::FishAdrian, 1.0).await;
    assert_eq!(snap(&e).last_error, None, "success clears the error");
}

#[tokio::test(start_paused = true)]
async fn two_hear_presses_share_one_voicing() {
    let (h, e) = setup();
    let note = h.unvoiced_note(&track("tw", "Two", "Presses"), "tw", StoryTier::A);
    e.select_note_by_id("tw").unwrap();
    h.tts.set_delay(Duration::from_millis(500));
    tokio::spawn(e.clone().play_note_over_mac(note.clone(), None));
    tokio::spawn(e.clone().play_note_over_mac(note, None));
    advance(2_000).await;
    assert_eq!(h.tts.calls().len(), 1);
    assert!(snap(&e).current_note.unwrap().audio_url.is_some(), "the card gets the audio");
}

#[tokio::test(start_paused = true)]
async fn errors_are_set_and_cleared_where_v19_did() {
    let (h, e) = setup();
    h.research.fail_with(Some("Fish Audio synthesis failed (HTTP 401): bad key"));
    poll(&h, &e, playing(&track("e1", "Err", "One"), 1.0)).await;
    advance(1_000).await;
    assert_eq!(
        snap(&e).last_error.as_deref(),
        Some(crate::errors::SESSION_EXPIRED),
        "open question 7: a Fish 401 reads as a ChatGPT session expiry"
    );
    // A new search clears it.
    h.research.fail_with(None);
    h.research.set_delay(Duration::from_millis(1_000));
    poll(&h, &e, playing(&track("e2", "Err", "Two"), 1.0)).await;
    advance(1).await;
    assert_eq!(snap(&e).last_error, None);
    advance(2_000).await;
    // Selecting history clears it too.
    {
        e.lock().last_error = Some("x".into());
    }
    let n = h.unvoiced_note(&track("e3", "Err", "Three"), "e3", StoryTier::A);
    e.select_note_by_id(&n.id).unwrap();
    assert_eq!(snap(&e).last_error, None);
}
