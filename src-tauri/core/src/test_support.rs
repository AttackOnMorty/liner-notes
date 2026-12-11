//! Fakes for the engine and app tests: a scripted player, a silent audio out,
//! TTS that writes small files, research that returns a verified story, a
//! scripted queue and a scripted LLM. No network, no Apple Events.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{oneshot, watch};
use tokio::time::{sleep, Instant};
use tokio_util::sync::CancellationToken;

use crate::engine::{EngineDeps, EngineTiming, NotePreparer, RadioEngine};
use crate::keys::make_track_key;
use crate::llm::{Aborted, LlmClient, LlmRequest, LlmResponse, UrlCitation};
use crate::player::{AudioOut, PlayerAccess, PlayerBridge, PlayerReading, VoiceHandle};
use crate::queue::{QueueError, QueueSource};
use crate::research::{PrepareMode, PrepareOptions};
use crate::secrets::{MemorySecretStore, OAuthProvider, OAuthTokenRecord, SecretStore};
use crate::store::Store;
use crate::tts::{Synth, Tts, TtsError};
use crate::types::{
    BroadcastNote, Confidence, FactCategory, PlayerState, SourceMode, SpotifyState, SpotifyTrack,
    StoryTier, TtsEngine, TtsStatus, VerifiedFact, VoiceId,
};

pub fn track(id: &str, artist: &str, name: &str) -> SpotifyTrack {
    SpotifyTrack {
        id: id.into(),
        name: name.into(),
        artist: artist.into(),
        album: "Test Album".into(),
        artwork_url: None,
        spotify_url: None,
        duration_sec: 210.0,
        year: None,
        native_subtitle: None,
    }
}

pub fn key_of(t: &SpotifyTrack) -> String {
    make_track_key(&t.artist, &t.name)
}

pub fn state(player_state: PlayerState, position_sec: f64, track: &SpotifyTrack) -> SpotifyState {
    SpotifyState {
        running: true,
        player_state,
        volume: 80.0,
        position_sec,
        track: Some(track.clone()),
    }
}

pub fn playing(track: &SpotifyTrack, position_sec: f64) -> SpotifyState {
    state(PlayerState::Playing, position_sec, track)
}

pub fn paused(track: &SpotifyTrack, position_sec: f64) -> SpotifyState {
    state(PlayerState::Paused, position_sec, track)
}

pub fn fact(category: FactCategory) -> VerifiedFact {
    VerifiedFact {
        claim: "Recorded live to tape in one take.".into(),
        category,
        source_label: "Pitchfork".into(),
        source_url: Some("https://pitchfork.com/reviews/test".into()),
        confidence: Confidence::High,
    }
}

/// A story as the research pipeline would save it, without audio.
pub fn note_for(t: &SpotifyTrack, id: &str, tier: StoryTier, created_at: &str) -> BroadcastNote {
    BroadcastNote {
        id: id.into(),
        track_key: key_of(t),
        track: t.clone(),
        tier,
        hook_dimension: "Studio Craft".into(),
        script: format!("Verified studio story for {} by {}.", t.name, t.artist),
        highlight_phrase: None,
        verified_facts: if tier == StoryTier::C {
            Vec::new()
        } else {
            vec![fact(FactCategory::StudioCraft)]
        },
        voice_id: VoiceId::FishAdrian,
        audio_url: None,
        audio_duration_sec: None,
        accent_palette: None,
        created_at: created_at.into(),
        source_mode: if tier == StoryTier::C {
            SourceMode::MinimalId
        } else {
            SourceMode::LiveResearch
        },
    }
}

// ---------------------------------------------------------------- player

/// A player whose reading the test sets; volume follows `set_volume`.
pub struct FakePlayer {
    state: Mutex<SpotifyState>,
    /// When set, reads fail with a transient error (true) or an `Err` (false).
    failing: Mutex<Option<bool>>,
    bridge_error: Mutex<Option<String>>,
    read_delay: Mutex<Duration>,
    reads: AtomicUsize,
    prompt_allowed: AtomicBool,
    access: Mutex<PlayerAccess>,
    access_asks: Mutex<Vec<bool>>,
    sets: Mutex<Vec<u8>>,
    changes: watch::Sender<u64>,
}

impl FakePlayer {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SpotifyState {
                running: false,
                player_state: PlayerState::Stopped,
                volume: 80.0,
                position_sec: 0.0,
                track: None,
            }),
            failing: Mutex::new(None),
            bridge_error: Mutex::new(None),
            read_delay: Mutex::new(Duration::ZERO),
            reads: AtomicUsize::new(0),
            prompt_allowed: AtomicBool::new(false),
            access: Mutex::new(PlayerAccess::Allowed),
            access_asks: Mutex::new(Vec::new()),
            sets: Mutex::new(Vec::new()),
            changes: watch::Sender::new(0),
        })
    }

    /// Sets what the next reads return. The volume stays where ducking left it.
    pub fn set(&self, next: SpotifyState) {
        let mut st = self.state.lock().unwrap();
        let volume = st.volume;
        *st = SpotifyState { volume, ..next };
        *self.failing.lock().unwrap() = None;
    }

    pub fn fail_transient(&self) {
        *self.failing.lock().unwrap() = Some(true);
    }

    pub fn fail_hard(&self) {
        *self.failing.lock().unwrap() = Some(false);
    }

    pub fn set_bridge_error(&self, err: Option<&str>) {
        *self.bridge_error.lock().unwrap() = err.map(str::to_string);
    }

    pub fn set_read_delay(&self, delay: Duration) {
        *self.read_delay.lock().unwrap() = delay;
    }

    pub fn hint(&self) {
        self.changes.send_modify(|v| *v += 1);
    }

    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    pub fn prompt_allowed(&self) -> bool {
        self.prompt_allowed.load(Ordering::SeqCst)
    }

    /// What `access` answers.
    pub fn set_access(&self, access: PlayerAccess) {
        *self.access.lock().unwrap() = access;
    }

    /// The `ask` flag of every `access` call.
    pub fn access_asks(&self) -> Vec<bool> {
        self.access_asks.lock().unwrap().clone()
    }

    pub fn volume(&self) -> f64 {
        self.state.lock().unwrap().volume
    }

    pub fn volume_sets(&self) -> Vec<u8> {
        self.sets.lock().unwrap().clone()
    }
}

#[async_trait]
impl PlayerBridge for FakePlayer {
    async fn get_state(&self) -> anyhow::Result<PlayerReading> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let delay = *self.read_delay.lock().unwrap();
        if !delay.is_zero() {
            sleep(delay).await;
        }
        match *self.failing.lock().unwrap() {
            Some(true) => Ok(PlayerReading::fallback(true)),
            Some(false) => Err(anyhow::anyhow!("Spotify bridge stopped")),
            None => Ok(PlayerReading::ok(self.state.lock().unwrap().clone())),
        }
    }

    async fn set_volume(&self, volume: u8) -> anyhow::Result<()> {
        self.sets.lock().unwrap().push(volume);
        self.state.lock().unwrap().volume = f64::from(volume);
        Ok(())
    }

    fn last_bridge_error(&self) -> Option<String> {
        self.bridge_error.lock().unwrap().clone()
    }

    fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn allow_permission_prompt(&self) {
        self.prompt_allowed.store(true, Ordering::SeqCst);
    }

    async fn access(&self, ask: bool) -> PlayerAccess {
        self.access_asks.lock().unwrap().push(ask);
        *self.access.lock().unwrap()
    }
}

// ---------------------------------------------------------------- audio

/// Voice clips that last `duration` unless stopped.
pub struct FakeAudio {
    duration: Mutex<Duration>,
    plays: Mutex<Vec<(Instant, PathBuf)>>,
    stops: Arc<AtomicUsize>,
}

impl FakeAudio {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            duration: Mutex::new(Duration::from_secs(3)),
            plays: Mutex::new(Vec::new()),
            stops: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn plays(&self) -> Vec<PathBuf> {
        self.plays.lock().unwrap().iter().map(|(_, p)| p.clone()).collect()
    }

    pub fn play_count(&self) -> usize {
        self.plays.lock().unwrap().len()
    }

    pub fn stops(&self) -> usize {
        self.stops.load(Ordering::SeqCst)
    }
}

impl AudioOut for FakeAudio {
    fn play(&self, path: &Path) -> VoiceHandle {
        self.plays
            .lock()
            .unwrap()
            .push((Instant::now(), path.to_path_buf()));
        let stop = CancellationToken::new();
        let (tx, rx) = oneshot::channel();
        let duration = *self.duration.lock().unwrap();
        let (token, stops) = (stop.clone(), self.stops.clone());
        tokio::spawn(async move {
            tokio::select! {
                _ = sleep(duration) => {}
                _ = token.cancelled() => { stops.fetch_add(1, Ordering::SeqCst); }
            }
            let _ = tx.send(Ok(()));
        });
        VoiceHandle::new(stop, rx)
    }
}

// ---------------------------------------------------------------- tts

#[derive(Debug, Clone, PartialEq)]
pub struct TtsCall {
    pub text: String,
    pub voice: VoiceId,
    pub cancelled_at_start: bool,
}

#[derive(Debug, Clone)]
pub enum TtsMode {
    Ok,
    /// No Fish key: `Ok(None)`.
    NoKey,
    /// `Fish Audio synthesis failed (HTTP <status>)`.
    Http(u16),
}

/// Writes `<audio dir>/fake-<n>.mp3` per distinct text and returns it.
pub struct FakeTts {
    audio_dir: PathBuf,
    mode: Mutex<TtsMode>,
    delay: Mutex<Duration>,
    calls: Mutex<Vec<TtsCall>>,
}

impl FakeTts {
    pub fn new(audio_dir: PathBuf) -> Arc<Self> {
        std::fs::create_dir_all(&audio_dir).unwrap();
        Arc::new(Self {
            audio_dir,
            mode: Mutex::new(TtsMode::Ok),
            delay: Mutex::new(Duration::ZERO),
            calls: Mutex::new(Vec::new()),
        })
    }

    pub fn set_mode(&self, mode: TtsMode) {
        *self.mode.lock().unwrap() = mode;
    }

    pub fn set_delay(&self, d: Duration) {
        *self.delay.lock().unwrap() = d;
    }

    pub fn calls(&self) -> Vec<TtsCall> {
        self.calls.lock().unwrap().clone()
    }

    pub fn texts(&self) -> Vec<String> {
        self.calls().into_iter().map(|c| c.text).collect()
    }

    fn file_for(&self, text: &str) -> String {
        let digest = crate::tts::cache_filename(VoiceId::FishAdrian, text);
        format!("fake-{digest}")
    }
}

#[async_trait]
impl Tts for FakeTts {
    async fn synthesize(
        &self,
        text: &str,
        voice: VoiceId,
        cancel: &CancellationToken,
    ) -> Result<Option<Synth>, TtsError> {
        self.calls.lock().unwrap().push(TtsCall {
            text: text.to_string(),
            voice,
            cancelled_at_start: cancel.is_cancelled(),
        });
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::select! {
                _ = sleep(delay) => {}
                _ = cancel.cancelled() => return Err(TtsError::Cancelled),
            }
        }
        match self.mode.lock().unwrap().clone() {
            TtsMode::NoKey => return Ok(None),
            TtsMode::Http(status) => {
                return Err(TtsError::Http {
                    status,
                    body: "upstream".into(),
                })
            }
            TtsMode::Ok => {}
        }
        let file = self.file_for(text);
        let path = self.audio_dir.join(&file);
        std::fs::write(&path, b"fake-mp3").unwrap();
        Ok(Some(Synth {
            mp3_path: path,
            audio_url: format!("/audio/{file}"),
            duration_sec: 4.2,
            gen_sec: 0.4,
            cached: false,
        }))
    }

    fn status(&self) -> TtsStatus {
        TtsStatus {
            online: true,
            engine: TtsEngine::FishAudio,
            last_latency_sec: None,
        }
    }
}

// ---------------------------------------------------------------- research

#[derive(Debug, Clone)]
pub struct ResearchCall {
    pub track_id: String,
    pub mode: PrepareMode,
    pub force_refresh: bool,
    pub recent_categories: Vec<FactCategory>,
    pub cancel: Option<CancellationToken>,
}

/// Returns a verified tier-A story (configurable) after `delay`, saved to the store.
pub struct FakeResearch {
    store: Arc<Store>,
    delay: Mutex<Duration>,
    tier: Mutex<StoryTier>,
    category: Mutex<FactCategory>,
    fail: Mutex<Option<String>>,
    time_out: Mutex<bool>,
    calls: Mutex<Vec<ResearchCall>>,
    counter: AtomicUsize,
}

impl FakeResearch {
    pub fn new(store: Arc<Store>) -> Arc<Self> {
        Arc::new(Self {
            store,
            delay: Mutex::new(Duration::from_millis(15)),
            tier: Mutex::new(StoryTier::A),
            category: Mutex::new(FactCategory::StudioCraft),
            fail: Mutex::new(None),
            time_out: Mutex::new(false),
            calls: Mutex::new(Vec::new()),
            counter: AtomicUsize::new(0),
        })
    }

    pub fn set_delay(&self, d: Duration) {
        *self.delay.lock().unwrap() = d;
    }

    pub fn set_tier(&self, tier: StoryTier) {
        *self.tier.lock().unwrap() = tier;
    }

    pub fn set_category(&self, c: FactCategory) {
        *self.category.lock().unwrap() = c;
    }

    pub fn fail_with(&self, msg: Option<&str>) {
        *self.fail.lock().unwrap() = msg.map(str::to_string);
    }

    /// Fails like a Responses call that hit its 50s limit.
    pub fn time_out(&self, on: bool) {
        *self.time_out.lock().unwrap() = on;
    }

    pub fn calls(&self) -> Vec<ResearchCall> {
        self.calls.lock().unwrap().clone()
    }

    pub fn track_ids(&self) -> Vec<String> {
        self.calls().into_iter().map(|c| c.track_id).collect()
    }
}

#[async_trait]
impl NotePreparer for FakeResearch {
    async fn prepare_broadcast_for_track(
        &self,
        opts: PrepareOptions,
    ) -> anyhow::Result<BroadcastNote> {
        self.calls.lock().unwrap().push(ResearchCall {
            track_id: opts.track.id.clone(),
            mode: opts.mode,
            force_refresh: opts.force_refresh,
            recent_categories: opts.recent_categories.clone(),
            cancel: opts.cancel.clone(),
        });
        let cancel = opts.cancel.clone().unwrap_or_default();
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::select! {
                _ = sleep(delay) => {}
                _ = cancel.cancelled() => return Err(Aborted.into()),
            }
        }
        if cancel.is_cancelled() {
            return Err(Aborted.into());
        }
        if let Some(msg) = self.fail.lock().unwrap().clone() {
            return Err(anyhow::anyhow!(msg));
        }
        if *self.time_out.lock().unwrap() {
            return Err(crate::llm::ResponsesTimeout {
                model: "gpt-6.2-sol".into(),
            }
            .into());
        }
        let n = self.counter.fetch_add(1, Ordering::SeqCst);
        let tier = *self.tier.lock().unwrap();
        // Later stories sort after every story a test saves by hand.
        let created_at = format!("2026-12-11T00:00:{:02}.{:03}Z", n / 1000, n % 1000);
        let mut note = note_for(&opts.track, &format!("enriched-{}-{n}", opts.track.id), tier, &created_at);
        note.source_mode = SourceMode::LiveResearch;
        note.voice_id = opts.voice_id;
        if tier != StoryTier::C {
            note.verified_facts = vec![fact(*self.category.lock().unwrap())];
        }
        self.store.save_broadcast(&note)?;
        Ok(note)
    }
}

// ---------------------------------------------------------------- queue

pub struct FakeQueue {
    tracks: Mutex<Vec<SpotifyTrack>>,
    delay: Mutex<Duration>,
    calls: Mutex<Vec<usize>>,
    fail: Mutex<Option<QueueError>>,
}

impl FakeQueue {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            tracks: Mutex::new(Vec::new()),
            delay: Mutex::new(Duration::ZERO),
            calls: Mutex::new(Vec::new()),
            fail: Mutex::new(None),
        })
    }

    pub fn set(&self, tracks: Vec<SpotifyTrack>) {
        *self.tracks.lock().unwrap() = tracks;
    }

    pub fn fail_with(&self, err: QueueError) {
        *self.fail.lock().unwrap() = Some(err);
    }

    pub fn set_delay(&self, d: Duration) {
        *self.delay.lock().unwrap() = d;
    }

    pub fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    pub fn limits(&self) -> Vec<usize> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl QueueSource for FakeQueue {
    async fn fetch_upcoming(&self, limit: usize) -> Result<Vec<SpotifyTrack>, QueueError> {
        self.calls.lock().unwrap().push(limit);
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            sleep(delay).await;
        }
        if let Some(err) = *self.fail.lock().unwrap() {
            return Err(err);
        }
        Ok(self.tracks.lock().unwrap().iter().take(limit).cloned().collect())
    }
}

// ---------------------------------------------------------------- llm

/// Answers every call with `text` and `citations`, or fails with `fail`.
#[derive(Default)]
pub struct FakeLlm {
    pub text: Mutex<String>,
    pub citations: Mutex<Vec<UrlCitation>>,
    pub fail: Mutex<Option<String>>,
    pub requests: Mutex<Vec<LlmRequest>>,
}

#[async_trait]
impl LlmClient for FakeLlm {
    async fn respond(&self, request: LlmRequest) -> anyhow::Result<LlmResponse> {
        self.requests.lock().unwrap().push(request);
        if let Some(msg) = self.fail.lock().unwrap().clone() {
            return Err(anyhow::anyhow!(msg));
        }
        Ok(LlmResponse {
            text: self.text.lock().unwrap().clone(),
            url_citations: self.citations.lock().unwrap().clone(),
            model: "fake-model".into(),
        })
    }
}

// ---------------------------------------------------------------- harness

pub fn token(provider: OAuthProvider) -> OAuthTokenRecord {
    OAuthTokenRecord {
        provider,
        access_token: format!("{}-token", provider.as_str()),
        refresh_token: Some("refresh".into()),
        expires_at: None,
        client_id: Some("test-client".into()),
        email: None,
        raw_json: None,
        updated_at: "2026-12-10T00:00:00.000Z".into(),
    }
}

pub struct Options {
    pub chatgpt: bool,
    pub spotify_queue: bool,
    pub timing: EngineTiming,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            chatgpt: true,
            spotify_queue: true,
            timing: EngineTiming::default(),
        }
    }
}

pub struct Harness {
    pub dir: tempfile::TempDir,
    pub store: Arc<Store>,
    pub secrets: Arc<MemorySecretStore>,
    pub player: Arc<FakePlayer>,
    pub audio: Arc<FakeAudio>,
    pub tts: Arc<FakeTts>,
    pub research: Arc<FakeResearch>,
    pub queue: Arc<FakeQueue>,
}

impl Harness {
    pub fn new(opts: &Options) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        let secrets = Arc::new(MemorySecretStore::new());
        if opts.chatgpt {
            secrets.save_oauth_token(&token(OAuthProvider::Chatgpt)).unwrap();
        }
        if opts.spotify_queue {
            secrets.save_oauth_token(&token(OAuthProvider::Spotify)).unwrap();
        }
        let tts = FakeTts::new(store.audio_dir());
        let research = FakeResearch::new(store.clone());
        Self {
            dir,
            store,
            secrets,
            player: FakePlayer::new(),
            audio: FakeAudio::new(),
            tts,
            research,
            queue: FakeQueue::new(),
        }
    }

    pub fn engine_deps(&self, timing: EngineTiming) -> EngineDeps {
        EngineDeps {
            store: self.store.clone(),
            secrets: self.secrets.clone(),
            player: self.player.clone(),
            audio: self.audio.clone(),
            queue: self.queue.clone(),
            research: self.research.clone(),
            tts: self.tts.clone(),
            timing,
        }
    }

    pub fn engine(&self, timing: EngineTiming) -> Arc<RadioEngine> {
        RadioEngine::new(self.engine_deps(timing)).unwrap()
    }

    /// A stored, voiced story for `t` (audio file present, current voice).
    pub fn ready_note(&self, t: &SpotifyTrack, id: &str, tier: StoryTier) -> BroadcastNote {
        let file = format!("{id}.mp3");
        std::fs::create_dir_all(self.store.audio_dir()).unwrap();
        std::fs::write(self.store.audio_dir().join(&file), b"fake-mp3").unwrap();
        let mut note = note_for(t, id, tier, "2026-12-01T00:00:00.000Z");
        note.audio_url = Some(format!("/audio/{file}"));
        note.audio_duration_sec = Some(5.0);
        self.store.save_broadcast(&note).unwrap();
        note
    }

    /// A stored story for `t` with no audio.
    pub fn unvoiced_note(&self, t: &SpotifyTrack, id: &str, tier: StoryTier) -> BroadcastNote {
        let note = note_for(t, id, tier, "2026-12-01T00:00:00.000Z");
        self.store.save_broadcast(&note).unwrap();
        note
    }
}

/// Lets spawned tasks and timers run for `ms` of (paused) tokio time.
pub async fn advance(ms: u64) {
    sleep(Duration::from_millis(ms)).await;
}
