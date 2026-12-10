//! The radio engine: watches the player, prepares a verified story for every
//! song, decides when the host speaks, and looks one song ahead in the queue.
//! Port of `server/radio-engine.ts` (API v19); rule ids (POLL-, TRK-, SPK-,
//! DUCK-, LOOK-, ERR-) refer to docs/behaviour-spec.md.
//!
//! # State machine
//!
//! v19 coordinated live work with a sequence number plus a handful of loose
//! fields (`liveSequenceId`, `liveSettleTimer`/`liveSettleCancel`,
//! `activeLiveAbort`, `pendingLiveNoteForContext`, `preDuckedForKey`,
//! `lastSeenLiveTrackKey`/`activeLiveTrackKey`, `trackEnteredAtMs`,
//! `hasReceivedFirstLiveTrack`). Here they are two values:
//!
//! - [`LiveTrack`]: the song Spotify is on (`None` until the first one, which
//!   is the boot track). It carries when it started, the note that becomes
//!   segue context once the listener has stayed long enough, and the up-next
//!   key it was already pre-ducked for.
//! - [`LiveJob`]: the one piece of live work that may still change the card.
//!   Its `seq` is the generation every async step re-checks (work for an older
//!   generation is dropped, TRK-05); its `cancel` token stops the settle wait
//!   and aborts research and voicing; its [`LivePhase`] says what it is doing:
//!
//! ```text
//!            track change / return to live (no story) / auth update (forced)
//!   any ───────────────────────────────────────────────────────────────┐
//!                                                                      v
//!   Joining ──note──> Idle        Voicing ──> Idle        Settling ──timer──> Researching ──> Idle
//!      └──no note──> (Scene A or B, same job)                └──cancelled──> (dropped)
//!
//!   any ──select history──> Viewing      any ──refresh──> Refreshing ──> Idle
//!   any ──return to live (story on file)──> Idle
//! ```
//!
//! A track change, a history selection and stop cancel the current job's
//! token (TRK-04). A refresh or a return to live with a stored story only move
//! to a new generation: as in v19, the older research keeps running and its
//! result is ignored.
//!
//! JavaScript ran each stretch between two `await`s atomically; here each such
//! stretch holds the state lock once, and never across an `await`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use tokio::sync::watch;
use tokio::time::{sleep, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::broadcaster::{
    BroadcastOptions, Broadcaster, DuckingListener, KnownState, PreDuckOptions, STOP_FADE_MS,
};
use crate::errors::{friendly_error, is_abort_error};
use crate::glue::resolve_audio_path;
use crate::keys::make_track_key;
use crate::player::{AudioOut, PlayerBridge, PlayerReading, TransientErrorFilter};
use crate::queue::QueueSource;
use crate::research::{expected_segue_label, PrepareMode, PrepareOptions, ResearchPipeline};
use crate::secrets::SecretStore;
use crate::store::{Store, CHAT_HISTORY_LIMIT, RECENT_BROADCASTS_LIMIT};
use crate::tts::Tts;
use crate::types::{
    AppSettings, BroadcastNote, FactCategory, OpenAiAuthMode, PlayerState, RadioSnapshot,
    ResearchPhase, ResearchProgress, SourceMode, SpotifyState, SpotifyTrack, StoryTier,
    UpNextItem, UpNextStatus, VoiceId,
};

/// Spotify is polled every 500ms (POLL-01).
pub const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// The upcoming queue is polled every 12s (POLL-02).
pub const QUEUE_POLL_INTERVAL: Duration = Duration::from_millis(12_000);
/// Queue refresh after a joined or cached story lands (TRK-07, TRK-09).
pub const QUEUE_DELAY_AFTER_READY: Duration = Duration::from_millis(1_000);
/// Queue refresh after settling on the boot track or a mid-song boot (TRK-13).
pub const QUEUE_DELAY_AFTER_BOOT: Duration = Duration::from_millis(500);
/// Tracks read from the queue (LOOK-03).
pub const QUEUE_LOOKAHEAD: usize = 4;
/// Pressing play below this position reads the prepared story (TRK-24).
pub const PRESS_PLAY_MAX_POSITION_SEC: f64 = 1.5;
/// Past this share of a song (longer than [`PRELOADED_MIN_DURATION_SEC`]) the host stays quiet (SPK-03).
pub const PRELOADED_WINDOW: f64 = 0.72;
pub const PRELOADED_MIN_DURATION_SEC: f64 = 30.0;
/// Duration assumed when neither Spotify nor the note knows it (SPK-03).
pub const FALLBACK_DURATION_SEC: f64 = 240.0;
/// End-of-track pre-duck window: `0.1 < remaining <= 1.6`s, songs over 15s (DUCK-14).
pub const PRE_DUCK_LEAD_SEC: f64 = 1.6;
pub const PRE_DUCK_MIN_REMAINING_SEC: f64 = 0.1;
pub const PRE_DUCK_MIN_TRACK_SEC: f64 = 15.0;
/// Recent fact categories remembered for variety (LOOK-14).
pub const RECENT_CATEGORIES: usize = 3;
/// What Hear shows without a Fish Audio key (SPK-09, TTS-15).
pub const NEEDS_FISH_KEY: &str = "Connect Fish Audio in Settings to hear the stories.";

/// The timings tests may shorten (TRK-29). Defaults are v19's.
#[derive(Debug, Clone)]
pub struct EngineTiming {
    /// Settle wait before researching an uncached song, so skips cost nothing.
    pub settle_delay: Duration,
    /// Longer settle while channel-surfing (2+ skips within `rapid_window`).
    pub rapid_settle_delay: Duration,
    pub rapid_window: Duration,
    /// Queue refresh after settling on a song.
    pub queue_delay: Duration,
    /// Listening time before a song's story counts as segue context.
    pub context_dwell: Duration,
    /// On the boot track, past this position the host stays quiet (card only).
    pub mid_song_boot_sec: f64,
}

impl Default for EngineTiming {
    fn default() -> Self {
        Self {
            settle_delay: Duration::from_millis(600),
            rapid_settle_delay: Duration::from_millis(1_600),
            rapid_window: Duration::from_millis(6_000),
            queue_delay: Duration::from_millis(2_500),
            context_dwell: Duration::from_millis(12_000),
            mid_song_boot_sec: 25.0,
        }
    }
}

/// Turns a track into a verified story (the research pipeline, or a fake in tests).
#[async_trait]
pub trait NotePreparer: Send + Sync {
    async fn prepare_broadcast_for_track(
        &self,
        opts: PrepareOptions,
    ) -> anyhow::Result<BroadcastNote>;
}

#[async_trait]
impl NotePreparer for ResearchPipeline {
    async fn prepare_broadcast_for_track(
        &self,
        opts: PrepareOptions,
    ) -> anyhow::Result<BroadcastNote> {
        ResearchPipeline::prepare_broadcast_for_track(self, opts).await
    }
}

pub struct EngineDeps {
    pub store: Arc<Store>,
    pub secrets: Arc<dyn SecretStore>,
    pub player: Arc<dyn PlayerBridge>,
    pub audio: Arc<dyn AudioOut>,
    pub queue: Arc<dyn QueueSource>,
    pub research: Arc<dyn NotePreparer>,
    pub tts: Arc<dyn Tts>,
    pub timing: EngineTiming,
}

/// What the live job is doing (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LivePhase {
    Idle,
    /// Waiting for a lookahead or earlier prepare of this song (TRK-07).
    Joining { track_key: String },
    /// Voicing a cached story before speaking it (TRK-09).
    Voicing { track_key: String },
    /// The settle wait before research (TRK-12).
    Settling { track_key: String, delay: Duration },
    /// Researching and voicing the live song (TRK-14).
    Researching { track_key: String },
    /// A manual refresh (TRK-28).
    Refreshing { track_key: String },
    /// A history story is on the card (TRK-25).
    Viewing,
}

struct LiveJob {
    seq: u64,
    phase: LivePhase,
    cancel: CancellationToken,
}

/// The song Spotify is on.
struct LiveTrack {
    key: String,
    entered_at: Instant,
    /// This song's story, promoted to segue context after the dwell (LOOK-13).
    context_candidate: Option<BroadcastNote>,
    /// The up-next key already pre-ducked for (DUCK-14).
    pre_ducked_for: Option<String>,
}

/// How the poll saw a track change (the `meta` of `handleLiveTrackChange`).
#[derive(Debug, Clone, Copy)]
struct ChangeMeta {
    is_boot_track: bool,
    is_rapid_skipping: bool,
    /// Time spent on the previous song (`None` for the boot track).
    prev_track_dwell: Option<Duration>,
}

type PrepareResult = Result<Option<BroadcastNote>, Arc<anyhow::Error>>;
type SharedPrepare = Shared<BoxFuture<'static, PrepareResult>>;

struct State {
    stopped: bool,
    started: bool,
    spotify: SpotifyState,
    current_note: Option<BroadcastNote>,
    up_next: Option<UpNextItem>,
    research_progress: Option<ResearchProgress>,
    last_error: Option<String>,
    live_track: Option<LiveTrack>,
    job: LiveJob,
    /// The last song's story that counts as segue context (`lastLiveBroadcastNote`).
    segue_context: Option<BroadcastNote>,
    recent_categories: Vec<FactCategory>,
    recent_skips: Vec<Instant>,
    transient: TransientErrorFilter,
    last_seen_bridge_error: Option<String>,
    last_poll_at: Option<Instant>,
    in_flight_prepares: HashMap<String, SharedPrepare>,
    audio_in_flight: HashMap<String, SharedPrepare>,
    queue_refresh: Option<(u64, CancellationToken)>,
    next_timer_id: u64,
    loops: Option<CancellationToken>,
}

impl State {
    fn seq_ok(&self, expected: Option<u64>) -> bool {
        expected.is_none_or(|s| s == self.job.seq)
    }

    fn live_key(&self) -> Option<&str> {
        self.live_track.as_ref().map(|t| t.key.as_str())
    }

    /// `cancelPendingLiveTimersAndAborts` (TRK-04).
    fn cancel_pending(&mut self) {
        self.job.cancel.cancel();
        if let Some((_, timer)) = self.queue_refresh.take() {
            timer.cancel();
        }
    }

    /// Starts a new generation. Cancelling ends the previous job's settle wait,
    /// research and voicing; without it they run on and are ignored.
    fn next_job(&mut self, phase: LivePhase, cancel_previous: bool) -> (u64, CancellationToken) {
        if cancel_previous {
            self.cancel_pending();
            self.job.cancel = CancellationToken::new();
        }
        self.job.seq += 1;
        self.job.phase = phase;
        (self.job.seq, self.job.cancel.clone())
    }

    fn set_phase(&mut self, seq: u64, phase: LivePhase) {
        if self.job.seq == seq {
            self.job.phase = phase;
        }
    }

    /// `recordLiveNote` (LOOK-14).
    fn record_live_note(&mut self, note: BroadcastNote) {
        if let Some(cat) = note.verified_facts.first().map(|f| f.category) {
            self.recent_categories.retain(|c| *c != cat);
            self.recent_categories.insert(0, cat);
            self.recent_categories.truncate(RECENT_CATEGORIES);
        }
        self.segue_context = Some(note);
    }
}

fn iso_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn is_speakable(tier: StoryTier) -> bool {
    matches!(tier, StoryTier::A | StoryTier::B)
}

fn has_auth(settings: &AppSettings) -> bool {
    settings.openai_auth_mode != OpenAiAuthMode::None
}

/// JavaScript `a || b` on durations: zero falls through.
fn or_nonzero(v: f64, fallback: f64) -> f64 {
    if v != 0.0 && !v.is_nan() {
        v
    } else {
        fallback
    }
}

fn progress(key: &str, track: &SpotifyTrack, phase: ResearchPhase) -> ResearchProgress {
    ResearchProgress {
        track_key: key.to_string(),
        track: track.clone(),
        phase,
        started_at: iso_now(),
    }
}

fn log_error(context: &str, err: &anyhow::Error) {
    eprintln!("[liner-notes] {context}: {err:#}");
}

/// Resets the in-flight flag of a poll when it ends, however it ends.
struct InFlight<'a>(&'a AtomicBool);

impl<'a> InFlight<'a> {
    fn claim(flag: &'a AtomicBool) -> Option<Self> {
        (!flag.swap(true, Ordering::SeqCst)).then_some(Self(flag))
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Everything a live track change decided before its first `await` (the
/// synchronous prefix of `handleLiveTrackChange`).
struct LiveChange {
    seq: u64,
    cancel: CancellationToken,
    track: SpotifyTrack,
    track_key: String,
    force_upgrade: bool,
    meta: Option<ChangeMeta>,
    settings: AppSettings,
    prev_live_note: Option<BroadcastNote>,
    is_mid_song_boot: bool,
    in_flight: Option<SharedPrepare>,
}

pub struct RadioEngine {
    store: Arc<Store>,
    secrets: Arc<dyn SecretStore>,
    player: Arc<dyn PlayerBridge>,
    broadcaster: Broadcaster,
    queue: Arc<dyn QueueSource>,
    research: Arc<dyn NotePreparer>,
    tts: Arc<dyn Tts>,
    timing: EngineTiming,
    state: Mutex<State>,
    snapshot_tx: watch::Sender<RadioSnapshot>,
    emit_count: AtomicU64,
    poll_in_flight: AtomicBool,
    queue_poll_in_flight: AtomicBool,
}

impl RadioEngine {
    /// Builds the engine and its broadcaster. The card starts on the newest stored
    /// story (POLL-15); nothing is polled until [`RadioEngine::start`].
    pub fn new(deps: EngineDeps) -> anyhow::Result<Arc<Self>> {
        let current_note = deps.store.get_latest_broadcast()?;
        let engine = Arc::new_cyclic(|weak: &Weak<RadioEngine>| {
            let weak = weak.clone();
            // Every ducking change is a snapshot (DUCK-22).
            let listener: DuckingListener = Arc::new(move |_| {
                if let Some(engine) = weak.upgrade() {
                    engine.emit();
                }
            });
            let broadcaster = Broadcaster::new(deps.player.clone(), deps.audio, Some(listener));
            let state = State {
                stopped: false,
                started: false,
                spotify: SpotifyState {
                    running: false,
                    player_state: PlayerState::Stopped,
                    volume: 80.0,
                    position_sec: 0.0,
                    track: None,
                },
                current_note,
                up_next: None,
                research_progress: None,
                last_error: None,
                live_track: None,
                job: LiveJob {
                    seq: 0,
                    phase: LivePhase::Idle,
                    cancel: CancellationToken::new(),
                },
                segue_context: None,
                recent_categories: Vec::new(),
                recent_skips: Vec::new(),
                transient: TransientErrorFilter::default(),
                last_seen_bridge_error: None,
                last_poll_at: None,
                in_flight_prepares: HashMap::new(),
                audio_in_flight: HashMap::new(),
                queue_refresh: None,
                next_timer_id: 0,
                loops: None,
            };
            RadioEngine {
                store: deps.store,
                secrets: deps.secrets,
                player: deps.player,
                broadcaster,
                queue: deps.queue,
                research: deps.research,
                tts: deps.tts,
                timing: deps.timing,
                state: Mutex::new(state),
                snapshot_tx: watch::Sender::new(placeholder_snapshot()),
                emit_count: AtomicU64::new(0),
                poll_in_flight: AtomicBool::new(false),
                queue_poll_in_flight: AtomicBool::new(false),
            }
        });
        let first = engine.build_snapshot(&engine.lock(), false)?;
        engine.snapshot_tx.send_replace(first);
        Ok(engine)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn broadcaster(&self) -> &Broadcaster {
        &self.broadcaster
    }

    pub fn timing(&self) -> &EngineTiming {
        &self.timing
    }

    fn settings(&self) -> anyhow::Result<AppSettings> {
        self.store.get_settings(&*self.secrets)
    }

    fn audio_path(&self, audio_url: Option<&str>) -> Option<PathBuf> {
        resolve_audio_path(&self.store.audio_dir(), audio_url)
    }

    /// The file a note's `/audio/...` URL points at, if it exists (TTS-11).
    pub fn resolve_audio_file_path(&self, audio_url: Option<&str>) -> Option<PathBuf> {
        self.audio_path(audio_url)
    }

    /// Audio exists in the current voice (and speed, when the note knows it).
    fn is_audio_ready_for_voice(&self, note: &BroadcastNote, settings: &AppSettings) -> bool {
        self.audio_path(note.audio_url.as_deref()).is_some()
            && note.voice_id == settings.voice_id
            && note
                .voice_speed
                .is_none_or(|s| (s - settings.voice_speed).abs() <= 0.01)
    }

    // ---- snapshots -------------------------------------------------------

    fn build_snapshot(&self, st: &State, include_recent: bool) -> anyhow::Result<RadioSnapshot> {
        let settings = self.settings()?;
        let recent_notes = if include_recent {
            self.store.list_recent_broadcasts(RECENT_BROADCASTS_LIMIT)?
        } else {
            Vec::new()
        };
        let chat_key = st
            .research_progress
            .as_ref()
            .map(|p| p.track_key.as_str())
            .or(st.current_note.as_ref().map(|n| n.track_key.as_str()));
        let chat_messages = match chat_key {
            Some(key) => self.store.get_chat_messages(key, CHAT_HISTORY_LIMIT)?,
            None => Vec::new(),
        };
        Ok(RadioSnapshot {
            spotify: st.spotify.clone(),
            current_note: st.current_note.clone(),
            up_next: st.up_next.clone(),
            recent_notes,
            chat_messages,
            ducking: self.broadcaster.get_ducking_status(),
            tts: self.tts.status(),
            settings,
            research_progress: st.research_progress.clone(),
            last_error: st
                .last_error
                .clone()
                .or_else(|| self.player.last_bridge_error()),
        })
    }

    /// The full snapshot, with recent stories (API-01).
    pub fn snapshot(&self) -> anyhow::Result<RadioSnapshot> {
        self.build_snapshot(&self.lock(), true)
    }

    /// The slim snapshot the event stream carries (`recentNotes: []`).
    pub fn event_snapshot(&self) -> anyhow::Result<RadioSnapshot> {
        self.build_snapshot(&self.lock(), false)
    }

    /// Snapshots as they change: the current value at once, then one per change.
    /// Identical consecutive snapshots are not repeated (API-02).
    pub fn subscribe(&self) -> watch::Receiver<RadioSnapshot> {
        self.snapshot_tx.subscribe()
    }

    /// How many times the engine has emitted (counts every `emit()` call, as v19 did).
    pub fn emit_count(&self) -> u64 {
        self.emit_count.load(Ordering::SeqCst)
    }

    pub fn current_note(&self) -> Option<BroadcastNote> {
        self.lock().current_note.clone()
    }

    pub fn live_phase(&self) -> LivePhase {
        self.lock().job.phase.clone()
    }

    /// `emit()`: publishes the current state.
    pub fn emit(&self) {
        let st = self.lock();
        self.emit_locked(&st);
    }

    fn emit_locked(&self, st: &State) {
        self.emit_count.fetch_add(1, Ordering::SeqCst);
        if st.stopped {
            return;
        }
        match self.build_snapshot(st, false) {
            Ok(snap) => {
                self.snapshot_tx.send_if_modified(|cur| {
                    if *cur == snap {
                        false
                    } else {
                        *cur = snap;
                        true
                    }
                });
            }
            Err(err) => log_error("building a snapshot", &err),
        }
    }

    // ---- lifecycle -------------------------------------------------------

    /// Polls Spotify now, then every 500ms and on every playback-change hint, and
    /// the queue every 12s (POLL-01, POLL-02, POLL-04).
    pub fn start(self: &Arc<Self>) {
        let loops = {
            let mut st = self.lock();
            if st.started {
                return;
            }
            st.started = true;
            st.stopped = false;
            let loops = CancellationToken::new();
            st.loops = Some(loops.clone());
            loops
        };

        let engine = self.clone();
        let stop = loops.clone();
        let mut hints = self.player.subscribe_changes();
        tokio::spawn(async move {
            tokio::spawn(engine.clone().poll_spotify_task());
            let mut tick = tokio::time::interval_at(Instant::now() + POLL_INTERVAL, POLL_INTERVAL);
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let mut hints_open = true;
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = tick.tick() => {}
                    changed = hints.changed(), if hints_open => {
                        if changed.is_err() {
                            hints_open = false;
                            continue;
                        }
                    }
                }
                tokio::spawn(engine.clone().poll_spotify_task());
            }
        });

        let engine = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval_at(
                Instant::now() + QUEUE_POLL_INTERVAL,
                QUEUE_POLL_INTERVAL,
            );
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = loops.cancelled() => break,
                    _ = tick.tick() => {
                        tokio::spawn(engine.clone().poll_queue_task());
                    }
                }
            }
        });
    }

    /// Stops polling and every pending live step, and cuts the voice (POLL-16).
    /// The volume is left as it is: call [`RadioEngine::stop_broadcast`] first to
    /// restore it (DUCK-20).
    pub fn stop(&self) {
        {
            let mut st = self.lock();
            st.stopped = true;
            st.started = false;
            st.cancel_pending();
            if let Some(loops) = st.loops.take() {
                loops.cancel();
            }
        }
        self.broadcaster.dispose();
    }

    async fn poll_spotify_task(self: Arc<Self>) {
        if let Err(err) = self.poll_spotify_once().await {
            log_error("polling Spotify", &err);
        }
    }

    async fn poll_queue_task(self: Arc<Self>) {
        self.poll_queue_once().await;
    }

    // ---- commands --------------------------------------------------------

    /// Shows a history story (TRK-25). `None` if the id is unknown.
    pub fn select_note_by_id(&self, id: &str) -> anyhow::Result<Option<BroadcastNote>> {
        let Some(found) = self.store.get_broadcast_by_id(id)? else {
            return Ok(None);
        };
        let mut st = self.lock();
        st.next_job(LivePhase::Viewing, true);
        st.current_note = Some(found.clone());
        st.research_progress = None;
        st.last_error = None;
        self.emit_locked(&st);
        Ok(Some(found))
    }

    /// Back to the song that is playing (TRK-26).
    pub fn return_to_live_track(self: &Arc<Self>) -> anyhow::Result<Option<BroadcastNote>> {
        let mut st = self.lock();
        let Some(live) = st.spotify.track.clone() else {
            return Ok(st.current_note.clone());
        };
        st.next_job(LivePhase::Idle, false);
        let key = make_track_key(&live.artist, &live.name);
        if let Some(existing) = self.store.get_latest_broadcast_for_track(&key)? {
            st.current_note = Some(existing.clone());
            st.research_progress = None;
            st.last_error = None;
            self.emit_locked(&st);
            return Ok(Some(existing));
        }
        self.spawn_live_change(&mut st, live, false, None)?;
        Ok(None)
    }

    /// The Spotify queue was disconnected (LOOK-15).
    pub fn on_spotify_disconnected(&self) {
        let mut st = self.lock();
        st.up_next = None;
        if let Some(t) = st.live_track.as_mut() {
            t.pre_ducked_for = None;
        }
        self.emit_locked(&st);
    }

    /// A sign-in or API key changed (TRK-27).
    pub fn on_auth_updated(self: &Arc<Self>) -> anyhow::Result<()> {
        self.emit();
        tokio::spawn(self.clone().poll_queue_task());
        let mut st = self.lock();
        let Some(live) = st.spotify.track.clone() else {
            return Ok(());
        };
        let key = make_track_key(&live.artist, &live.name);
        let existing = self.store.get_latest_broadcast_for_track(&key)?;
        if existing.is_none_or(|n| n.source_mode == SourceMode::MinimalId) {
            self.spawn_live_change(&mut st, live, true, None)?;
        }
        Ok(())
    }

    /// Re-researches the live song (or the card's song) from scratch, without
    /// speaking (TRK-28).
    pub async fn refresh_current_track(
        self: &Arc<Self>,
    ) -> anyhow::Result<Option<BroadcastNote>> {
        let settings = self.settings()?;
        let (target, seq) = {
            let mut st = self.lock();
            let Some(target) = st
                .spotify
                .track
                .clone()
                .or_else(|| st.current_note.as_ref().map(|n| n.track.clone()))
            else {
                return Ok(None);
            };
            let key = make_track_key(&target.artist, &target.name);
            let (seq, _) = st.next_job(LivePhase::Refreshing { track_key: key }, false);
            (target, seq)
        };
        let note = self
            .ensure_prepared_note(
                &target,
                settings.voice_id,
                settings.voice_speed,
                true,
                Some(seq),
                None,
                None,
            )
            .await;
        self.lock().set_phase(seq, LivePhase::Idle);
        note
    }

    /// Re-voices the card's story (TTS-15).
    pub async fn resynthesize_current_note(
        &self,
        voice_id: VoiceId,
        speed: f64,
    ) -> Option<BroadcastNote> {
        let target = self.lock().current_note.clone()?;
        let synth = self
            .tts
            .synthesize(&target.script, voice_id, speed, &CancellationToken::new())
            .await;
        let result: anyhow::Result<Option<BroadcastNote>> = async {
            let Some(synth) = synth? else {
                return Ok(None);
            };
            let updated = BroadcastNote {
                voice_id,
                audio_url: Some(synth.audio_url),
                audio_duration_sec: Some(synth.duration_sec),
                ..target.clone()
            };
            self.store.save_broadcast(&updated)?;
            Ok(Some(updated))
        }
        .await;

        let mut st = self.lock();
        let still_current = st.current_note.as_ref().is_some_and(|n| n.id == target.id);
        match result {
            Ok(None) => {
                st.last_error = Some(NEEDS_FISH_KEY.to_string());
                self.emit_locked(&st);
                st.current_note.clone()
            }
            Ok(Some(updated)) => {
                if still_current {
                    st.current_note = Some(updated.clone());
                    st.last_error = None;
                    self.emit_locked(&st);
                }
                Some(updated)
            }
            Err(err) => {
                log_error("re-voicing the story", &err);
                if still_current {
                    st.last_error = Some(friendly_error(&err));
                    self.emit_locked(&st);
                }
                st.current_note.clone()
            }
        }
    }

    /// Stop: cuts the voice and eases the music back up (DUCK-19).
    pub async fn stop_broadcast(&self) {
        let before = self.emit_count();
        self.broadcaster.stop_playback(STOP_FADE_MS).await;
        if self.emit_count() == before {
            self.emit();
        }
    }

    // ---- polling ---------------------------------------------------------

    /// One Spotify poll (`pollSpotifyOnce`). Returns at once if one is running.
    pub async fn poll_spotify_once(self: &Arc<Self>) -> anyhow::Result<()> {
        if self.lock().stopped {
            return Ok(());
        }
        let Some(_guard) = InFlight::claim(&self.poll_in_flight) else {
            return Ok(());
        };

        let reading = match self.player.get_state().await {
            Ok(r) => r,
            Err(err) => {
                log_error("reading Spotify", &err);
                PlayerReading::fallback(true)
            }
        };

        let (live, prev_state, changed, stop_voice) = {
            let mut st = self.lock();
            if st.stopped {
                return Ok(());
            }
            // A single transient AppleScript error is never taken as a pause (POLL-09).
            if !st.transient.accept(&reading) {
                return Ok(());
            }
            if !reading.transient_error {
                st.last_poll_at = Some(Instant::now());
            }
            let live = reading.state;
            let prev_state = st.spotify.player_state;
            let bridge_error = self.player.last_bridge_error();
            let bridge_error_changed = bridge_error != st.last_seen_bridge_error;
            st.last_seen_bridge_error = bridge_error;
            // Position-only changes are not news (POLL-12).
            let changed = live.running != st.spotify.running
                || live.player_state != st.spotify.player_state
                || live.track.as_ref().map(|t| &t.id) != st.spotify.track.as_ref().map(|t| &t.id)
                || bridge_error_changed;
            st.spotify = live.clone();

            // Pausing while the host speaks or the music is pre-ducked (DUCK-18).
            let stop_voice = prev_state == PlayerState::Playing
                && live.player_state != PlayerState::Playing
                && self.broadcaster.is_ducked_or_active();
            if stop_voice {
                if let Some(t) = st.live_track.as_mut() {
                    t.pre_ducked_for = None;
                }
            }
            (live, prev_state, changed, stop_voice)
        };
        if stop_voice {
            self.broadcaster.stop_playback(STOP_FADE_MS).await;
        }

        let mut st = self.lock();

        // Pressing play at the start of the song reads its prepared story (TRK-24).
        if let Some(track) = live.track.as_ref() {
            let key = make_track_key(&track.artist, &track.name);
            let pressed_play_from_start = prev_state != PlayerState::Playing
                && live.player_state == PlayerState::Playing
                && live.position_sec < PRESS_PLAY_MAX_POSITION_SEC
                && st.live_key() == Some(key.as_str())
                && st.current_note.as_ref().map(|n| n.track_key.as_str()) == Some(key.as_str())
                && st.research_progress.is_none();
            if pressed_play_from_start {
                let note = st.current_note.clone().expect("checked above");
                let settings = self.settings()?;
                self.maybe_auto_speak(&st, note, settings);
            }
        }

        if let (true, Some(track)) = (live.running, live.track.as_ref()) {
            let key = make_track_key(&track.artist, &track.name);
            if st.live_key() != Some(key.as_str()) {
                self.on_track_change(&mut st, track.clone(), key)?;
            } else {
                self.on_same_track(&mut st, &live, &key)?;
            }
        }

        if changed {
            self.emit_locked(&st);
        }
        Ok(())
    }

    /// A new song (TRK-01..03): settle the previous one's context, then start the live job.
    fn on_track_change(
        self: &Arc<Self>,
        st: &mut State,
        track: SpotifyTrack,
        key: String,
    ) -> anyhow::Result<()> {
        let now = Instant::now();
        let is_boot_track = st.live_track.is_none();
        let mut prev_track_dwell = None;
        if let Some(prev) = st.live_track.take() {
            // The previous song becomes segue context only if the listener stayed (LOOK-13).
            let dwell = now.saturating_duration_since(prev.entered_at);
            prev_track_dwell = Some(dwell);
            if let Some(candidate) = prev.context_candidate {
                if dwell >= self.timing.context_dwell {
                    st.record_live_note(candidate);
                }
            }
        }
        if !is_boot_track {
            st.recent_skips.push(now);
            let window = self.timing.rapid_window;
            st.recent_skips
                .retain(|ts| now.saturating_duration_since(*ts) <= window);
        }
        let is_rapid_skipping = st.recent_skips.len() >= 2;

        st.live_track = Some(LiveTrack {
            key,
            entered_at: now,
            context_candidate: None,
            pre_ducked_for: None,
        });
        self.spawn_live_change(
            st,
            track,
            false,
            Some(ChangeMeta {
                is_boot_track,
                is_rapid_skipping,
                prev_track_dwell,
            }),
        )
    }

    /// Same song as last poll: promote its context after the dwell, and pre-duck
    /// just before a natural change into a prepared next song (DUCK-14).
    fn on_same_track(
        self: &Arc<Self>,
        st: &mut State,
        live: &SpotifyState,
        key: &str,
    ) -> anyhow::Result<()> {
        let dwell = self.timing.context_dwell;
        let segue_id = st.segue_context.as_ref().map(|n| n.id.clone());
        let promote = st.live_track.as_ref().and_then(|t| {
            let c = t.context_candidate.as_ref()?;
            (c.track_key == key
                && segue_id.as_deref() != Some(c.id.as_str())
                && Instant::now().saturating_duration_since(t.entered_at) >= dwell)
                .then(|| c.clone())
        });
        if let Some(note) = promote {
            st.record_live_note(note);
        }

        let Some(track) = live.track.as_ref() else {
            return Ok(());
        };
        let Some(up_next) = st.up_next.as_ref() else {
            return Ok(());
        };
        if live.player_state != PlayerState::Playing
            || up_next.status != UpNextStatus::Ready
            || track.duration_sec <= PRE_DUCK_MIN_TRACK_SEC
            || self.broadcaster.is_ducked_or_active()
        {
            return Ok(());
        }
        let remaining = track.duration_sec - live.position_sec;
        let up_next_key = make_track_key(&up_next.track.artist, &up_next.track.name);
        let already = st
            .live_track
            .as_ref()
            .and_then(|t| t.pre_ducked_for.as_deref())
            == Some(up_next_key.as_str());
        if remaining <= PRE_DUCK_MIN_REMAINING_SEC || remaining > PRE_DUCK_LEAD_SEC || already {
            return Ok(());
        }
        let settings = self.settings()?;
        let Some(next_note) = self.store.get_latest_broadcast_for_track(&up_next_key)? else {
            return Ok(());
        };
        // Only an audio file is needed here, not one in the current voice (open question 17).
        if !is_speakable(next_note.tier) || self.audio_path(next_note.audio_url.as_deref()).is_none()
        {
            return Ok(());
        }
        if let Some(t) = st.live_track.as_mut() {
            t.pre_ducked_for = Some(up_next_key);
        }
        let opts = PreDuckOptions {
            ducking_enabled: settings.ducking_enabled,
            ducking_ratio: settings.ducking_ratio,
            duck_down_ms: settings.duck_down_ms,
            known_state: self.known_state(st),
        };
        let broadcaster = self.broadcaster.clone();
        tokio::spawn(async move { broadcaster.pre_duck_for_next_track(opts).await });
        Ok(())
    }

    fn known_state(&self, st: &State) -> Option<KnownState> {
        st.last_poll_at.map(|at| KnownState {
            state: st.spotify.clone(),
            at,
        })
    }

    // ---- live track change -----------------------------------------------

    /// Runs the synchronous start of `handleLiveTrackChange` now (new generation,
    /// pending work cancelled), and the rest as a task.
    fn spawn_live_change(
        self: &Arc<Self>,
        st: &mut State,
        track: SpotifyTrack,
        force_upgrade: bool,
        meta: Option<ChangeMeta>,
    ) -> anyhow::Result<()> {
        let track_key = make_track_key(&track.artist, &track.name);
        let (seq, cancel) = st.next_job(LivePhase::Idle, true);
        let settings = self.settings()?;
        // The previous song's story is segue context unless it was skipped quickly (TRK-15).
        let skipped_prev_quickly = meta
            .and_then(|m| m.prev_track_dwell)
            .is_some_and(|d| d < self.timing.context_dwell);
        let prev_live_note = st
            .segue_context
            .clone()
            .filter(|n| !skipped_prev_quickly && n.track_key != track_key);
        let is_mid_song_boot = meta.is_some_and(|m| m.is_boot_track)
            && !force_upgrade
            && st.spotify.position_sec >= self.timing.mid_song_boot_sec;
        let in_flight = if force_upgrade {
            None
        } else {
            st.in_flight_prepares.get(&track_key).cloned()
        };
        let change = LiveChange {
            seq,
            cancel,
            track,
            track_key,
            force_upgrade,
            meta,
            settings,
            prev_live_note,
            is_mid_song_boot,
            in_flight,
        };
        tokio::spawn(self.clone().run_live_change(change));
        Ok(())
    }

    async fn run_live_change(self: Arc<Self>, change: LiveChange) {
        let Err(err) = self.live_change_body(&change).await else {
            return;
        };
        if is_abort_error(&err) {
            return;
        }
        log_error("live track change", &err);
        {
            let mut st = self.lock();
            if st.job.seq == change.seq && !st.stopped {
                st.research_progress = None;
                st.last_error = Some(friendly_error(&err));
                self.emit_locked(&st);
            }
        }
        if self.broadcaster.is_ducked_or_active() {
            self.broadcaster.stop_playback(STOP_FADE_MS).await;
        }
    }

    async fn live_change_body(self: &Arc<Self>, c: &LiveChange) -> anyhow::Result<()> {
        let key = c.track_key.as_str();
        let settings = &c.settings;

        // A prepare for this song is already running (usually lookahead): join it.
        // The story lands mid-song, so it goes on the card without speaking (TRK-07).
        if let Some(in_flight) = c.in_flight.clone() {
            if self.broadcaster.is_ducked_or_active() {
                self.broadcaster.stop_playback(STOP_FADE_MS).await;
            }
            {
                let mut st = self.lock();
                st.research_progress = Some(progress(key, &c.track, ResearchPhase::Searching));
                st.last_error = None;
                st.set_phase(
                    c.seq,
                    LivePhase::Joining {
                        track_key: key.to_string(),
                    },
                );
                self.emit_locked(&st);
            }
            let note = in_flight.await.ok().flatten();
            let mut st = self.lock();
            if st.job.seq != c.seq || st.stopped {
                return Ok(());
            }
            st.research_progress = None;
            if let Some(note) = note {
                st.current_note = Some(note.clone());
                if let Some(t) = st.live_track.as_mut() {
                    t.context_candidate = Some(note);
                }
                st.set_phase(c.seq, LivePhase::Idle);
                self.emit_locked(&st);
                self.schedule_queue_refresh(&mut st, QUEUE_DELAY_AFTER_READY);
                return Ok(());
            }
        }

        let cached = self.store.get_latest_broadcast_for_track(key)?;
        let auth = has_auth(settings);
        let expected_segue = expected_segue_label(c.prev_live_note.as_ref());
        let has_stale_segue = auth
            && cached
                .as_ref()
                .and_then(|n| n.segue_from.as_ref())
                .is_some_and(|from| Some(from) != expected_segue.as_ref());
        let is_temporary = cached
            .as_ref()
            .is_some_and(|n| n.source_mode == SourceMode::MinimalId);
        let needs_fresh_research =
            c.force_upgrade || cached.is_none() || (is_temporary && auth) || has_stale_segue;

        let will_speak_immediately = {
            let st = self.lock();
            let dur = or_nonzero(
                st.spotify.track.as_ref().map_or(0.0, |t| t.duration_sec),
                or_nonzero(
                    cached.as_ref().map_or(0.0, |n| n.track.duration_sec),
                    FALLBACK_DURATION_SEC,
                ),
            );
            let pos = st.spotify.position_sec;
            let within_window = !(dur > PRELOADED_MIN_DURATION_SEC && pos > dur * PRELOADED_WINDOW);
            !c.is_mid_song_boot
                && !needs_fresh_research
                && st.spotify.player_state == PlayerState::Playing
                && within_window
                && cached.as_ref().is_some_and(|n| {
                    is_speakable(n.tier) && self.is_audio_ready_for_voice(n, settings)
                })
        };

        // Ducked or speaking for the previous song: hand the duck straight over if
        // this song speaks at once, else bring the music back up (TRK-22).
        if self.broadcaster.is_ducked_or_active() {
            if will_speak_immediately {
                self.broadcaster.interrupt_voice_keep_duck();
            } else {
                self.broadcaster.stop_playback(STOP_FADE_MS).await;
            }
        }

        // Scene A: the story is ready, so no settle wait (TRK-09).
        if let (false, Some(cached)) = (needs_fresh_research, cached.as_ref()) {
            let mut ready = cached.clone();
            if !c.is_mid_song_boot
                && is_speakable(ready.tier)
                && !self.is_audio_ready_for_voice(&ready, settings)
            {
                {
                    let mut st = self.lock();
                    st.set_phase(
                        c.seq,
                        LivePhase::Voicing {
                            track_key: key.to_string(),
                        },
                    );
                    st.research_progress = Some(progress(key, &c.track, ResearchPhase::Voicing));
                    self.emit_locked(&st);
                }
                let synth = self
                    .tts
                    .synthesize(&ready.script, settings.voice_id, settings.voice_speed, &c.cancel)
                    .await;
                match synth {
                    Ok(Some(synth)) if !c.cancel.is_cancelled() => {
                        ready = BroadcastNote {
                            voice_id: settings.voice_id,
                            voice_speed: Some(settings.voice_speed),
                            audio_url: Some(synth.audio_url),
                            audio_duration_sec: Some(synth.duration_sec),
                            ..ready
                        };
                        if let Err(err) = self.store.save_broadcast(&ready) {
                            log_error("Scene A save", &err);
                        }
                    }
                    Ok(_) => {}
                    // A failed voicing is only logged; the story still shows (TRK-10).
                    Err(err) => {
                        let err = anyhow::Error::from(err);
                        if !is_abort_error(&err) {
                            log_error("Scene A synthesis", &err);
                        }
                    }
                }
            }

            {
                let mut st = self.lock();
                if st.job.seq == c.seq && !st.stopped {
                    st.research_progress = None;
                    st.last_error = None;
                    st.current_note = Some(ready.clone());
                    if let Some(t) = st.live_track.as_mut() {
                        t.context_candidate = Some(ready.clone());
                    }
                    st.set_phase(c.seq, LivePhase::Idle);
                    self.emit_locked(&st);
                    if !c.is_mid_song_boot {
                        self.maybe_auto_speak(&st, ready, settings.clone());
                    }
                    self.schedule_queue_refresh(&mut st, QUEUE_DELAY_AFTER_READY);
                    return Ok(());
                }
            }
            // Superseded while it would have spoken: give the volume back (TRK-23).
            if self.broadcaster.is_ducked_or_active() && will_speak_immediately {
                self.broadcaster.stop_playback(STOP_FADE_MS).await;
            }
            return Ok(());
        }

        // Scene B: research needed. The card switches to this song at once (TRK-11).
        {
            let mut st = self.lock();
            st.research_progress = Some(progress(key, &c.track, ResearchPhase::Searching));
            st.last_error = None;
            self.emit_locked(&st);
        }

        // Only a stale segue to rewrite: still ready at the start of the song (SPK-06).
        let only_stale_segue = cached.is_some() && !is_temporary && has_stale_segue && !c.force_upgrade;

        let settle = if c.force_upgrade || c.is_mid_song_boot {
            Duration::ZERO
        } else if c.meta.is_some_and(|m| m.is_rapid_skipping) {
            self.timing.rapid_settle_delay
        } else {
            self.timing.settle_delay
        };
        if !settle.is_zero() {
            self.lock().set_phase(
                c.seq,
                LivePhase::Settling {
                    track_key: key.to_string(),
                    delay: settle,
                },
            );
            let settled = tokio::select! {
                _ = sleep(settle) => true,
                _ = c.cancel.cancelled() => false,
            };
            let st = self.lock();
            if !settled || st.job.seq != c.seq || st.stopped {
                return Ok(());
            }
        }

        {
            let mut st = self.lock();
            let boot = c.meta.is_some_and(|m| m.is_boot_track);
            let delay = if boot || c.is_mid_song_boot {
                QUEUE_DELAY_AFTER_BOOT
            } else {
                self.timing.queue_delay
            };
            self.schedule_queue_refresh(&mut st, delay);
            st.set_phase(
                c.seq,
                LivePhase::Researching {
                    track_key: key.to_string(),
                },
            );
        }

        let note = self
            .ensure_prepared_note(
                &c.track,
                settings.voice_id,
                settings.voice_speed,
                c.force_upgrade || (is_temporary && auth),
                Some(c.seq),
                Some(c.prev_live_note.clone()),
                Some(c.cancel.clone()),
            )
            .await?;

        let mut st = self.lock();
        if st.job.seq != c.seq || c.cancel.is_cancelled() || st.stopped {
            return Ok(());
        }
        st.set_phase(c.seq, LivePhase::Idle);
        if let Some(note) = note {
            if let Some(t) = st.live_track.as_mut() {
                t.context_candidate = Some(note.clone());
            }
            if !c.is_mid_song_boot && only_stale_segue {
                self.maybe_auto_speak(&st, note, settings.clone());
            }
        }
        Ok(())
    }

    /// Speaks `note` if every gate passes (SPK-03); otherwise gives the volume back.
    fn maybe_auto_speak(self: &Arc<Self>, st: &State, note: BroadcastNote, settings: AppSettings) {
        let restore_if_ducked = || {
            if self.broadcaster.is_ducked_or_active() {
                let broadcaster = self.broadcaster.clone();
                tokio::spawn(async move { broadcaster.stop_playback(STOP_FADE_MS).await });
            }
        };
        if st.spotify.player_state != PlayerState::Playing {
            return restore_if_ducked();
        }
        if st.live_key() != Some(note.track_key.as_str()) {
            return restore_if_ducked();
        }
        let dur = or_nonzero(
            st.spotify.track.as_ref().map_or(0.0, |t| t.duration_sec),
            or_nonzero(note.track.duration_sec, FALLBACK_DURATION_SEC),
        );
        let pos = st.spotify.position_sec;
        if dur > PRELOADED_MIN_DURATION_SEC && pos > dur * PRELOADED_WINDOW {
            return restore_if_ducked();
        }
        if is_speakable(note.tier) {
            tokio::spawn(self.clone().play_note_over_mac(note, Some(settings)));
        } else {
            restore_if_ducked();
        }
    }

    /// `ensurePreparedNote`: the live song's story, researched and voiced if needed
    /// (TRK-17..20). `previous_note`: `None` uses the last segue context (if it is
    /// another song); `Some(x)` uses `x`.
    #[allow(clippy::too_many_arguments)]
    async fn ensure_prepared_note(
        self: &Arc<Self>,
        track: &SpotifyTrack,
        voice_id: VoiceId,
        voice_speed: f64,
        force_refresh: bool,
        expected_seq: Option<u64>,
        previous_note: Option<Option<BroadcastNote>>,
        cancel: Option<CancellationToken>,
    ) -> anyhow::Result<Option<BroadcastNote>> {
        let key = make_track_key(&track.artist, &track.name);
        let settings = self.settings()?;
        let auth = has_auth(&settings);

        let shared = {
            let mut st = self.lock();
            if st.seq_ok(expected_seq) {
                let already_searching = st.research_progress.as_ref().is_some_and(|p| {
                    p.track_key == key && p.phase == ResearchPhase::Searching
                }) && st.last_error.is_none();
                if !already_searching {
                    st.research_progress = Some(progress(&key, track, ResearchPhase::Searching));
                    st.last_error = None;
                    self.emit_locked(&st);
                }
            }

            // What the prepare reads before its first await, read now.
            let cached = if force_refresh {
                None
            } else {
                self.store.get_latest_broadcast_for_track(&key)?
            };
            let upgrade_minimal = auth
                && cached
                    .as_ref()
                    .is_some_and(|n| n.source_mode == SourceMode::MinimalId);
            let prev_for_segue = match previous_note {
                Some(given) => given,
                None => st.segue_context.clone().filter(|n| n.track_key != key),
            };
            let expected_segue = expected_segue_label(prev_for_segue.as_ref());
            let has_stale_segue = auth
                && cached
                    .as_ref()
                    .and_then(|n| n.segue_from.as_ref())
                    .is_some_and(|from| Some(from) != expected_segue.as_ref());
            let base = cached.filter(|_| !upgrade_minimal && !has_stale_segue);
            let opts = PrepareOptions {
                track: track.clone(),
                previous_note: prev_for_segue,
                recent_categories: st.recent_categories.clone(),
                voice_id,
                voice_speed: Some(voice_speed),
                force_refresh: force_refresh || upgrade_minimal,
                mode: PrepareMode::Live,
                cancel: cancel.clone(),
            };
            let job = self.clone().run_prepare(
                key.clone(),
                base,
                opts,
                voice_id,
                voice_speed,
                expected_seq,
                cancel.clone(),
            );
            let shared = job.boxed().shared();
            st.in_flight_prepares.insert(key.clone(), shared.clone());
            tokio::spawn(shared.clone());
            shared
        };

        let result = shared.await;
        let aborted = cancel.as_ref().is_some_and(|c| c.is_cancelled());
        let mut st = self.lock();
        let mut out = None;
        match result {
            Ok(note) => {
                if let (Some(note), false, true) = (note.as_ref(), aborted, st.seq_ok(expected_seq))
                {
                    st.current_note = Some(note.clone());
                }
                out = note;
            }
            Err(err) => {
                if !is_abort_error(&err) {
                    log_error("preparing the story", &err);
                    if st.seq_ok(expected_seq) {
                        st.last_error = Some(friendly_error(&err));
                    }
                }
            }
        }
        // Removed by key, whoever registered it last (as v19).
        st.in_flight_prepares.remove(&key);
        if st.seq_ok(expected_seq) {
            st.research_progress = None;
            self.emit_locked(&st);
        }
        Ok(out)
    }

    /// `runPrepare`: research unless a usable story is cached, then voice a
    /// speakable story whose audio is missing or in another voice (TRK-18, TRK-19).
    #[allow(clippy::too_many_arguments)]
    async fn run_prepare(
        self: Arc<Self>,
        key: String,
        base: Option<BroadcastNote>,
        opts: PrepareOptions,
        voice_id: VoiceId,
        voice_speed: f64,
        expected_seq: Option<u64>,
        cancel: Option<CancellationToken>,
    ) -> PrepareResult {
        let cancel = cancel.unwrap_or_default();
        let result: anyhow::Result<Option<BroadcastNote>> = async {
            if cancel.is_cancelled() {
                return Ok(None);
            }
            let mut note = match base {
                Some(note) => note,
                None => self.research.prepare_broadcast_for_track(opts).await?,
            };
            if cancel.is_cancelled() {
                return Ok(None);
            }
            if is_speakable(note.tier)
                && (self.audio_path(note.audio_url.as_deref()).is_none()
                    || note.voice_id != voice_id)
            {
                {
                    let mut st = self.lock();
                    if st.seq_ok(expected_seq) {
                        let started_at = st
                            .research_progress
                            .as_ref()
                            .map(|p| p.started_at.clone())
                            .unwrap_or_else(iso_now);
                        st.research_progress = Some(ResearchProgress {
                            track_key: key.clone(),
                            track: note.track.clone(),
                            phase: ResearchPhase::Voicing,
                            started_at,
                        });
                        self.emit_locked(&st);
                    }
                }
                let synth = self
                    .tts
                    .synthesize(&note.script, voice_id, voice_speed, &cancel)
                    .await?;
                if let (Some(synth), false) = (synth, cancel.is_cancelled()) {
                    note = BroadcastNote {
                        voice_id,
                        voice_speed: Some(voice_speed),
                        audio_url: Some(synth.audio_url),
                        audio_duration_sec: Some(synth.duration_sec),
                        ..note
                    };
                    self.store.save_broadcast(&note)?;
                }
            }
            Ok((!cancel.is_cancelled()).then_some(note))
        }
        .await;
        result.map_err(Arc::new)
    }

    // ---- speaking --------------------------------------------------------

    /// `ensureNoteAudio`: the note with audio in the current voice, voicing it if
    /// needed; a second request for the same note joins the first (TTS-14).
    async fn ensure_note_audio(
        self: &Arc<Self>,
        note: &BroadcastNote,
        cfg: &AppSettings,
    ) -> PrepareResult {
        if note.voice_id == cfg.voice_id && self.audio_path(note.audio_url.as_deref()).is_some() {
            return Ok(Some(note.clone()));
        }
        let shared = {
            let mut st = self.lock();
            if let Some(pending) = st.audio_in_flight.get(&note.id) {
                pending.clone()
            } else {
                let engine = self.clone();
                let note_id = note.id.clone();
                let (note, cfg) = (note.clone(), cfg.clone());
                let job = async move {
                    let result: anyhow::Result<Option<BroadcastNote>> = async {
                        let Some(synth) = engine
                            .tts
                            .synthesize(
                                &note.script,
                                cfg.voice_id,
                                cfg.voice_speed,
                                &CancellationToken::new(),
                            )
                            .await?
                        else {
                            return Ok(None);
                        };
                        let updated = BroadcastNote {
                            voice_id: cfg.voice_id,
                            audio_url: Some(synth.audio_url),
                            audio_duration_sec: Some(synth.duration_sec),
                            ..note.clone()
                        };
                        engine.store.save_broadcast(&updated)?;
                        let mut st = engine.lock();
                        if st.current_note.as_ref().is_some_and(|n| n.id == note.id) {
                            st.current_note = Some(updated.clone());
                            engine.emit_locked(&st);
                        }
                        Ok(Some(updated))
                    }
                    .await;
                    engine.lock().audio_in_flight.remove(&note.id);
                    result.map_err(Arc::new)
                };
                let shared = job.boxed().shared();
                st.audio_in_flight.insert(note_id, shared.clone());
                tokio::spawn(shared.clone());
                shared
            }
        };
        shared.await
    }

    /// `playNoteOverMac`: voices the note if needed and speaks it over the music.
    /// Hear calls it directly: no tier, position or playing gate (SPK-09).
    pub async fn play_note_over_mac(
        self: Arc<Self>,
        note: BroadcastNote,
        settings: Option<AppSettings>,
    ) {
        let result: Result<(), Arc<anyhow::Error>> = async {
            let cfg = match settings {
                Some(s) => s,
                None => self.settings().map_err(Arc::new)?,
            };
            let ready = self.ensure_note_audio(&note, &cfg).await?;
            let audio_path = ready
                .as_ref()
                .and_then(|n| self.audio_path(n.audio_url.as_deref()));
            let duration_sec = ready.as_ref().and_then(|n| n.audio_duration_sec);

            let Some(audio_path) = audio_path else {
                if self.broadcaster.is_ducked_or_active() {
                    self.broadcaster.stop_playback(STOP_FADE_MS).await;
                }
                let mut st = self.lock();
                st.last_error = Some(NEEDS_FISH_KEY.to_string());
                self.emit_locked(&st);
                return Ok(());
            };

            let known_state = {
                let mut st = self.lock();
                if st.last_error.is_some() {
                    st.last_error = None;
                    self.emit_locked(&st);
                }
                self.known_state(&st)
            };
            self.broadcaster
                .broadcast_over_spotify(
                    &audio_path,
                    BroadcastOptions {
                        ducking_enabled: cfg.ducking_enabled,
                        ducking_ratio: cfg.ducking_ratio,
                        duck_down_ms: cfg.duck_down_ms,
                        duck_up_ms: cfg.duck_up_ms,
                        note_id: Some(note.id.clone()),
                        duration_sec,
                        sentence_timings: None,
                        known_state,
                    },
                )
                .await
                .map_err(Arc::new)
        }
        .await;

        if let Err(err) = result {
            log_error("speaking the story", &err);
            if self.broadcaster.is_ducked_or_active() {
                self.broadcaster.stop_playback(STOP_FADE_MS).await;
            }
            let mut st = self.lock();
            st.last_error = Some(friendly_error(&err));
            self.emit_locked(&st);
        }
    }

    // ---- queue lookahead -------------------------------------------------

    fn schedule_queue_refresh(self: &Arc<Self>, st: &mut State, delay: Duration) {
        if st.stopped {
            return;
        }
        if let Some((_, timer)) = st.queue_refresh.take() {
            timer.cancel();
        }
        if delay.is_zero() {
            tokio::spawn(self.clone().poll_queue_task());
            return;
        }
        st.next_timer_id += 1;
        let id = st.next_timer_id;
        let token = CancellationToken::new();
        st.queue_refresh = Some((id, token.clone()));
        let engine = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = token.cancelled() => {}
                _ = sleep(delay) => {
                    let mut st = engine.lock();
                    if st.queue_refresh.as_ref().is_some_and(|(t, _)| *t == id) {
                        st.queue_refresh = None;
                    }
                    if !st.stopped {
                        tokio::spawn(engine.clone().poll_queue_task());
                    }
                }
            }
        });
    }

    /// Reads the upcoming queue and prepares the next song's story ahead of time
    /// (`pollQueueOnce`, LOOK-02..12). Errors are logged only (LOOK-16).
    pub async fn poll_queue_once(self: &Arc<Self>) {
        if self.lock().stopped {
            return;
        }
        let Some(_guard) = InFlight::claim(&self.queue_poll_in_flight) else {
            return;
        };
        if let Err(err) = self.poll_queue_body().await {
            log_error("polling the queue", &err);
        }
    }

    fn set_up_next(&self, st: &mut State, next: Option<UpNextItem>) {
        st.up_next = next;
        self.emit_locked(st);
    }

    async fn poll_queue_body(self: &Arc<Self>) -> anyhow::Result<()> {
        let settings = self.settings()?;
        if !settings.spotify_queue_connected {
            let mut st = self.lock();
            if st.up_next.is_some() {
                self.set_up_next(&mut st, None);
            }
            return Ok(());
        }

        let queue = self.queue.fetch_upcoming(QUEUE_LOOKAHEAD).await;

        let (next_track, key, shared) = {
            let mut st = self.lock();
            if st.stopped {
                return Ok(());
            }
            let active = st.live_key().map(str::to_string);
            let Some(next_track) = queue
                .into_iter()
                .find(|t| Some(make_track_key(&t.artist, &t.name)) != active)
            else {
                if st.up_next.is_some() {
                    self.set_up_next(&mut st, None);
                }
                return Ok(());
            };

            let key = make_track_key(&next_track.artist, &next_track.name);
            let existing = self.store.get_latest_broadcast_for_track(&key)?;
            let needs_upgrade = has_auth(&settings)
                && existing
                    .as_ref()
                    .is_some_and(|n| n.source_mode == SourceMode::MinimalId);
            // Segue only from the song actually playing (LOOK-06).
            let live_prev = st
                .segue_context
                .clone()
                .filter(|n| Some(&n.track_key) == active.as_ref());
            let expected_segue = expected_segue_label(live_prev.as_ref());
            // No auth check here, unlike the live path (open question 5).
            let has_stale_segue = existing
                .as_ref()
                .and_then(|n| n.segue_from.as_ref())
                .is_some_and(|from| Some(from) != expected_segue.as_ref());
            let usable = existing.clone().filter(|_| !needs_upgrade && !has_stale_segue);

            let already_ready = usable.as_ref().is_some_and(|n| {
                n.tier == StoryTier::C || self.is_audio_ready_for_voice(n, &settings)
            });
            let same = |st: &State, status: UpNextStatus| {
                st.up_next
                    .as_ref()
                    .is_some_and(|u| u.track.id == next_track.id && u.status == status)
            };
            if already_ready {
                if !same(&st, UpNextStatus::Ready) {
                    self.set_up_next(
                        &mut st,
                        Some(UpNextItem {
                            track: next_track,
                            status: UpNextStatus::Ready,
                        }),
                    );
                }
                return Ok(());
            }
            if st.in_flight_prepares.contains_key(&key) {
                if !same(&st, UpNextStatus::Preloading) {
                    self.set_up_next(
                        &mut st,
                        Some(UpNextItem {
                            track: next_track,
                            status: UpNextStatus::Preloading,
                        }),
                    );
                }
                return Ok(());
            }
            self.set_up_next(
                &mut st,
                Some(UpNextItem {
                    track: next_track.clone(),
                    status: UpNextStatus::Preloading,
                }),
            );

            let opts = PrepareOptions {
                track: next_track.clone(),
                previous_note: live_prev,
                recent_categories: st.recent_categories.clone(),
                voice_id: settings.voice_id,
                voice_speed: Some(settings.voice_speed),
                force_refresh: needs_upgrade,
                mode: PrepareMode::Lookahead,
                // Never aborted by skips (LOOK-12).
                cancel: None,
            };
            let job = self
                .clone()
                .run_lookahead(usable, opts, settings.clone())
                .boxed()
                .shared();
            st.in_flight_prepares.insert(key.clone(), job.clone());
            tokio::spawn(job.clone());
            (next_track, key, job)
        };

        let result = shared.await;
        let mut st = self.lock();
        let still_up_next = st
            .up_next
            .as_ref()
            .is_some_and(|u| make_track_key(&u.track.artist, &u.track.name) == key);
        if !st.stopped && still_up_next {
            let status = match &result {
                Ok(Some(note))
                    if !is_speakable(note.tier) || self.is_audio_ready_for_voice(note, &settings) =>
                {
                    UpNextStatus::Ready
                }
                _ => UpNextStatus::Queued,
            };
            self.set_up_next(
                &mut st,
                Some(UpNextItem {
                    track: next_track,
                    status,
                }),
            );
        }
        if let Err(err) = &result {
            log_error("lookahead", err);
        }
        st.in_flight_prepares.remove(&key);
        Ok(())
    }

    async fn run_lookahead(
        self: Arc<Self>,
        usable: Option<BroadcastNote>,
        opts: PrepareOptions,
        settings: AppSettings,
    ) -> PrepareResult {
        let result: anyhow::Result<Option<BroadcastNote>> = async {
            let mut note = match usable {
                // Only the voice is missing.
                Some(note) => note,
                None => self.research.prepare_broadcast_for_track(opts).await?,
            };
            if is_speakable(note.tier) && !self.is_audio_ready_for_voice(&note, &settings) {
                let synth = self
                    .tts
                    .synthesize(
                        &note.script,
                        settings.voice_id,
                        settings.voice_speed,
                        &CancellationToken::new(),
                    )
                    .await?;
                if let Some(synth) = synth {
                    note = BroadcastNote {
                        voice_id: settings.voice_id,
                        voice_speed: Some(settings.voice_speed),
                        audio_url: Some(synth.audio_url),
                        audio_duration_sec: Some(synth.duration_sec),
                        ..note
                    };
                    self.store.save_broadcast(&note)?;
                }
            }
            Ok(Some(note))
        }
        .await;
        result.map_err(Arc::new)
    }
}

fn placeholder_snapshot() -> RadioSnapshot {
    RadioSnapshot {
        spotify: SpotifyState::default(),
        current_note: None,
        up_next: None,
        recent_notes: Vec::new(),
        chat_messages: Vec::new(),
        ducking: Default::default(),
        tts: crate::types::TtsStatus {
            online: false,
            engine: crate::types::TtsEngine::Unavailable,
            last_latency_sec: None,
        },
        settings: AppSettings {
            voice_id: VoiceId::FishAdrian,
            voice_speed: 1.0,
            ducking_enabled: true,
            ducking_ratio: 0.65,
            duck_down_ms: 600,
            duck_up_ms: 800,
            openai_auth_mode: OpenAiAuthMode::None,
            has_open_ai_api_key: false,
            has_fish_api_key: false,
            chat_gpt_signed_in: false,
            chat_gpt_email: None,
            spotify_queue_connected: false,
            spotify_client_id: None,
        },
        research_progress: None,
        last_error: None,
    }
}

#[cfg(test)]
mod tests;
