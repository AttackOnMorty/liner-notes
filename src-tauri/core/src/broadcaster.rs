//! Speaking over the music: ducking the player's volume, playing the host's
//! voice, and easing the music back up. Ported from the ducking half of
//! `server/spotify-bridge.ts` (`rampVolume`, `preDuckForNextTrack`,
//! `broadcastOverSpotify`, `stopPlayback`, `emergencyRestore`, ...).
//!
//! JavaScript ran each stretch between two `await`s without interruption; here
//! each such stretch takes the state lock once, and `broadcast_token` decides,
//! exactly as in TS, which of several overlapping calls still owns the volume.
//! Every timing uses tokio time so tests can run under `tokio::time::pause()`.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::task::JoinHandle;
use tokio::time::{sleep, Instant};
use tokio_util::sync::CancellationToken;

use crate::player::{AudioOut, PlayerBridge, PlayerReading};
use crate::types::{DuckingPhase, DuckingStatus, PlayerState, SentenceTiming, SpotifyState};

/// Default duck ratio, ramp-down and ramp-up times. The engine passes the
/// user's settings; these are their defaults (`duckingRatio: 0.6`, was 0.65, then briefly 0.8, until 2026-12-12;
/// `duckDownMs: 600`, `duckUpMs: 800` in server/db.ts).
pub const DEFAULT_DUCKING_RATIO: f64 = 0.6;
pub const DEFAULT_DUCK_DOWN_MS: u64 = 600;
pub const DEFAULT_DUCK_UP_MS: u64 = 800;

/// A ratio at or above this means "don't duck" (`duckingRatio >= 0.99` in
/// preDuckForNextTrack, `duckingRatio < 0.99` in broadcastOverSpotify).
pub const NO_DUCK_RATIO: f64 = 0.99;

/// Ducking never takes the music below this volume
/// (`Math.max(15, Math.min(originalVol, Math.round(originalVol * ratio)))`).
pub const DUCK_FLOOR_VOLUME: f64 = 15.0;

/// A ramp has one step per 50ms and at least 4 steps
/// (`Math.max(4, Math.round(durationMs / 50))` in rampVolume).
pub const RAMP_STEP_MS: f64 = 50.0;
pub const RAMP_MIN_STEPS: u64 = 4;

/// Stop fades the music back up over 0.8s, the same as a natural ending
/// (`stopPlayback(fadeMs = 800)`).
pub const STOP_FADE_MS: u64 = 800;

/// A pre-duck restores the volume if no voice takes over within 4.5s, e.g. on
/// Repeat One (`setTimeout(..., 4500)` in preDuckForNextTrack).
pub const PRE_DUCK_WATCHDOG_MS: u64 = 4500;

/// The engine's last poll is used instead of a fresh read if it is under 250ms
/// old and newer than the last volume change (`resolveFreshPlaybackState`).
pub const KNOWN_STATE_MAX_AGE_MS: u64 = 250;

/// Already within 3 of the duck target (a pre-duck or a handoff): skip the
/// ramp (`state.volume > duckVol + 3` in broadcastOverSpotify).
pub const ALREADY_DUCKED_TOLERANCE: f64 = 3.0;

/// Pause after the duck ramp before the voice starts (`setTimeout(r, 90)`).
pub const SETTLE_AFTER_DUCK_MS: u64 = 90;

/// Pause before the voice when the music was already ducked (`setTimeout(r, 70)`).
pub const SETTLE_ALREADY_DUCKED_MS: u64 = 70;

/// Pause after the voice ends before the music comes back up (`setTimeout(r, 130)`).
pub const RESTORE_DELAY_MS: u64 = 130;

/// Easing of a volume ramp (`curve: "easeOut" | "easeInOut"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RampCurve {
    /// Cubic ease-out, used to duck down.
    EaseOut,
    /// Cubic ease-in-out, used to restore.
    EaseInOut,
}

impl RampCurve {
    pub fn ease(self, t: f64) -> f64 {
        match self {
            RampCurve::EaseOut => 1.0 - (1.0 - t).powi(3),
            RampCurve::EaseInOut => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
                }
            }
        }
    }
}

/// `Math.round`: halves round up, also for negative numbers.
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn clamp_volume(v: f64) -> f64 {
    js_round(v).clamp(0.0, 100.0)
}

/// The volume the music ducks to.
pub fn duck_volume(original: f64, ratio: f64) -> f64 {
    DUCK_FLOOR_VOLUME.max(original.min(js_round(original * ratio)))
}

/// Number of steps in a ramp of `duration_ms`.
pub fn ramp_steps(duration_ms: u64) -> u64 {
    RAMP_MIN_STEPS.max(js_round(duration_ms as f64 / RAMP_STEP_MS) as u64)
}

/// Delay between two volume steps: `(durationMs / steps / 1000).toFixed(3)`
/// seconds, i.e. rounded to the millisecond.
pub fn ramp_step_delay(duration_ms: u64) -> Duration {
    Duration::from_millis(js_round(duration_ms as f64 / ramp_steps(duration_ms) as f64) as u64)
}

/// The volumes a ramp sets, in order, with repeats dropped and the exact target
/// last (the `targets` list in rampVolume).
pub fn ramp_targets(from: f64, to: f64, duration_ms: u64, curve: RampCurve) -> Vec<f64> {
    let steps = ramp_steps(duration_ms);
    let mut targets: Vec<f64> = Vec::new();
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let v = clamp_volume(from + (to - from) * curve.ease(t));
        if targets.last() != Some(&v) {
            targets.push(v);
        }
    }
    if targets.last() != Some(&to) {
        targets.push(clamp_volume(to));
    }
    targets
}

/// The engine's last poll, offered to skip a fresh read
/// (`knownState` / `knownStateAtMs`).
#[derive(Debug, Clone)]
pub struct KnownState {
    pub state: SpotifyState,
    /// When it was read, on the tokio clock.
    pub at: Instant,
}

/// Options for [`Broadcaster::pre_duck_for_next_track`].
#[derive(Debug, Clone)]
pub struct PreDuckOptions {
    pub ducking_enabled: bool,
    pub ducking_ratio: f64,
    pub duck_down_ms: u64,
    pub known_state: Option<KnownState>,
}

/// Options for [`Broadcaster::broadcast_over_spotify`].
#[derive(Debug, Clone)]
pub struct BroadcastOptions {
    pub ducking_enabled: bool,
    pub ducking_ratio: f64,
    pub duck_down_ms: u64,
    pub duck_up_ms: u64,
    pub note_id: Option<String>,
    pub duration_sec: Option<f64>,
    /// Passed through to the ducking status for the UI; not computed here
    /// (TS passes `opts.sentenceTimings` through as well).
    pub sentence_timings: Option<Vec<SentenceTiming>>,
    pub known_state: Option<KnownState>,
}

/// Called with every new ducking status (`onDuckingChange`).
pub type DuckingListener = Arc<dyn Fn(&DuckingStatus) + Send + Sync>;

/// Ducks the player around the host's voice. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct Broadcaster {
    inner: Arc<Inner>,
}

struct Inner {
    player: Arc<dyn PlayerBridge>,
    audio: Arc<dyn AudioOut>,
    on_ducking_change: Option<DuckingListener>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    ducking: DuckingStatus,
    active_voice: Option<(u64, CancellationToken)>,
    active_ramp: Option<(u64, CancellationToken)>,
    pre_duck_timer: Option<(u64, JoinHandle<()>)>,
    broadcast_token: u64,
    saved_volume_for_recovery: Option<f64>,
    pre_duck_in_progress: bool,
    last_volume_mutation_at: Option<Instant>,
    next_id: u64,
}

impl State {
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn claim_token(&mut self) -> u64 {
        self.broadcast_token += 1;
        self.broadcast_token
    }

    fn clear_pre_duck_timer(&mut self) {
        if let Some((_, timer)) = self.pre_duck_timer.take() {
            timer.abort();
        }
    }

    fn cancel_active_ramp(&mut self) {
        if let Some((_, ramp)) = self.active_ramp.take() {
            ramp.cancel();
        }
    }

    fn cancel_active_voice(&mut self) {
        if let Some((_, voice)) = self.active_voice.take() {
            voice.cancel();
        }
    }

    /// Takes over from whatever is running: a new broadcast, a stop, or an interrupt.
    fn supersede(&mut self) -> u64 {
        let token = self.claim_token();
        self.pre_duck_in_progress = false;
        self.clear_pre_duck_timer();
        self.cancel_active_ramp();
        self.cancel_active_voice();
        token
    }

    fn is_ducked_or_active(&self) -> bool {
        self.ducking.active || self.saved_volume_for_recovery.is_some() || self.pre_duck_in_progress
    }
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl Broadcaster {
    pub fn new(
        player: Arc<dyn PlayerBridge>,
        audio: Arc<dyn AudioOut>,
        on_ducking_change: Option<DuckingListener>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                player,
                audio,
                on_ducking_change,
                state: Mutex::new(State::default()),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap()
    }

    fn owns(&self, token: u64) -> bool {
        self.lock().broadcast_token == token
    }

    fn set_ducking(&self, next: DuckingStatus) {
        self.lock().ducking = next.clone();
        if let Some(listener) = &self.inner.on_ducking_change {
            listener(&next);
        }
    }

    fn mark_volume_mutation(&self) {
        self.lock().last_volume_mutation_at = Some(Instant::now());
    }

    /// `getLastBridgeError`.
    pub fn last_bridge_error(&self) -> Option<String> {
        self.inner.player.last_bridge_error()
    }

    /// `getDuckingStatus`.
    pub fn get_ducking_status(&self) -> DuckingStatus {
        self.lock().ducking.clone()
    }

    /// `isDuckedOrActive`: speaking, ducked, or about to duck.
    pub fn is_ducked_or_active(&self) -> bool {
        self.lock().is_ducked_or_active()
    }

    /// `dispose`: cancels timers, ramps and the voice. Leaves the volume as is.
    pub fn dispose(&self) {
        let mut st = self.lock();
        st.clear_pre_duck_timer();
        st.cancel_active_ramp();
        st.cancel_active_voice();
    }

    /// `setVolume`: rounds and clamps to 0–100.
    pub async fn set_volume(&self, volume: f64) -> anyhow::Result<()> {
        self.mark_volume_mutation();
        self.inner
            .player
            .set_volume(clamp_volume(volume) as u8)
            .await
    }

    /// `rampVolume`: steps the volume from `from` to `to`, waiting one step
    /// delay between sets. Replaces any running ramp. Returns early, without
    /// error, if cancelled or if the player stops answering (as the TS ramp
    /// resolved when its osascript process was killed or failed).
    pub async fn ramp_volume(&self, from: f64, to: f64, duration_ms: u64, curve: RampCurve) {
        self.mark_volume_mutation();
        let targets = ramp_targets(from, to, duration_ms, curve);
        let step_delay = ramp_step_delay(duration_ms);
        let cancel = CancellationToken::new();
        let id = {
            let mut st = self.lock();
            st.cancel_active_ramp();
            let id = st.next_id();
            st.active_ramp = Some((id, cancel.clone()));
            id
        };

        for (idx, volume) in targets.iter().enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            if self.inner.player.set_volume(*volume as u8).await.is_err() {
                break;
            }
            if idx + 1 < targets.len() {
                tokio::select! {
                    _ = sleep(step_delay) => {}
                    _ = cancel.cancelled() => break,
                }
            }
        }

        let mut st = self.lock();
        if matches!(st.active_ramp, Some((active, _)) if active == id) {
            st.active_ramp = None;
        }
        st.last_volume_mutation_at = Some(Instant::now());
    }

    /// The ducking settings changed while a story is read over lowered music:
    /// move the music to the new level now instead of at the next story.
    /// Turning ducking off brings it back to the original volume.
    pub async fn retarget_duck(&self, ducking_enabled: bool, ducking_ratio: f64) {
        let next = {
            let st = self.lock();
            let d = &st.ducking;
            let (DuckingPhase::Speaking, Some(original), Some(current)) =
                (d.phase, d.original_volume, d.ducked_volume)
            else {
                return;
            };
            let target = if ducking_enabled && ducking_ratio < NO_DUCK_RATIO {
                duck_volume(original, ducking_ratio)
            } else {
                original
            };
            if target == current {
                return;
            }
            DuckingStatus {
                ducked_volume: Some(target),
                ..d.clone()
            }
        };
        let target = next.ducked_volume.unwrap_or_default();
        if self.set_volume(target).await.is_ok() && self.lock().ducking.phase == DuckingPhase::Speaking {
            self.set_ducking(next);
        }
    }

    /// `interruptVoiceKeepDuck`: stops the voice at once without bringing the
    /// music back up, for a handoff straight into a prepared next track.
    pub fn interrupt_voice_keep_duck(&self) {
        self.lock().supersede();
    }

    async fn resolve_fresh_playback_state(
        &self,
        known: Option<&KnownState>,
    ) -> anyhow::Result<PlayerReading> {
        if let Some(known) = known {
            let last_mutation = self.lock().last_volume_mutation_at;
            let fresh = Instant::now().saturating_duration_since(known.at)
                < Duration::from_millis(KNOWN_STATE_MAX_AGE_MS);
            if fresh && last_mutation.is_none_or(|m| known.at > m) {
                return Ok(PlayerReading::ok(known.state.clone()));
            }
        }
        self.inner.player.get_playback_state().await
    }

    /// `preDuckForNextTrack`: gently ducks just before a natural track change
    /// into a prepared next song, so it starts already lowered. Claims the
    /// broadcast token before any await, so a skip or a Listen press always wins.
    pub async fn pre_duck_for_next_track(&self, opts: PreDuckOptions) {
        if !opts.ducking_enabled || opts.ducking_ratio >= NO_DUCK_RATIO {
            return;
        }
        let my_token = {
            let mut st = self.lock();
            if st.is_ducked_or_active() {
                return;
            }
            let token = st.claim_token();
            st.pre_duck_in_progress = true;
            st.clear_pre_duck_timer();
            token
        };

        self.pre_duck_body(my_token, &opts).await;

        let mut st = self.lock();
        if st.broadcast_token == my_token {
            st.pre_duck_in_progress = false;
        }
    }

    async fn pre_duck_body(&self, my_token: u64, opts: &PreDuckOptions) {
        let Ok(reading) = self
            .resolve_fresh_playback_state(opts.known_state.as_ref())
            .await
        else {
            return;
        };
        if !self.owns(my_token) || reading.transient_error {
            return;
        }
        let state = reading.state;
        if !state.running || state.player_state != PlayerState::Playing {
            return;
        }
        let original = state.volume;
        let duck_vol = duck_volume(original, opts.ducking_ratio);
        if original <= duck_vol {
            return;
        }

        {
            let mut st = self.lock();
            st.saved_volume_for_recovery = Some(original);
            st.last_volume_mutation_at = Some(Instant::now());
            let timer_id = st.next_id();
            let this = self.clone();
            let watchdog = tokio::spawn(async move {
                sleep(Duration::from_millis(PRE_DUCK_WATCHDOG_MS)).await;
                let fire = {
                    let mut st = this.lock();
                    // The timer has fired: forget it so stop_playback doesn't abort this task.
                    if matches!(st.pre_duck_timer, Some((id, _)) if id == timer_id) {
                        st.pre_duck_timer = None;
                    }
                    st.broadcast_token == my_token && st.saved_volume_for_recovery.is_some()
                };
                if fire {
                    this.stop_playback(STOP_FADE_MS).await;
                }
            });
            st.pre_duck_timer = Some((timer_id, watchdog));
        }

        self.ramp_volume(original, duck_vol, opts.duck_down_ms, RampCurve::EaseOut)
            .await;
    }

    /// `stopPlayback`: stops the voice at once and eases the music back up over
    /// `fade_ms`, so Stop never makes the music jump. Pass [`STOP_FADE_MS`] for
    /// the default.
    pub async fn stop_playback(&self, fade_ms: u64) {
        let (my_token, restore_to) = {
            let mut st = self.lock();
            (st.supersede(), st.saved_volume_for_recovery)
        };

        if let Some(restore_to) = restore_to.filter(|_| fade_ms > 0) {
            if let Ok(reading) = self.inner.player.get_playback_state().await {
                if !self.owns(my_token) {
                    return;
                }
                let state = reading.state;
                if state.running && !reading.transient_error && state.volume < restore_to {
                    self.set_ducking(DuckingStatus {
                        active: true,
                        phase: DuckingPhase::Restoring,
                        original_volume: Some(restore_to),
                        ..DuckingStatus::default()
                    });
                    self.ramp_volume(state.volume, restore_to, fade_ms, RampCurve::EaseInOut)
                        .await;
                }
            }
            // A newer broadcast took over mid-fade; it keeps the saved volume as the true original.
            if !self.owns(my_token) {
                return;
            }
        }
        self.emergency_restore().await;
    }

    /// `emergencyRestore`: puts the saved volume straight back and goes idle.
    pub async fn emergency_restore(&self) {
        let saved = {
            let mut st = self.lock();
            st.clear_pre_duck_timer();
            st.cancel_active_ramp();
            st.saved_volume_for_recovery.take()
        };
        if let Some(volume) = saved {
            // Ignore errors: Spotify may have quit.
            let _ = self.set_volume(volume).await;
        }
        self.set_ducking(DuckingStatus::default());
    }

    async fn play_local_file(&self, path: &Path) -> anyhow::Result<()> {
        let handle = self.inner.audio.play(path);
        let id = {
            let mut st = self.lock();
            let id = st.next_id();
            st.active_voice = Some((id, handle.stop_token()));
            id
        };
        let result = handle.finished().await;
        let mut st = self.lock();
        if matches!(st.active_voice, Some((active, _)) if active == id) {
            st.active_voice = None;
        }
        result
    }

    /// `broadcastOverSpotify`: ducks the music, plays the voice file, and eases
    /// the music back up. Arriving already ducked (a pre-duck or a handoff from
    /// a previous broadcast) keeps the true original volume, so the music never
    /// jumps back up between tracks.
    pub async fn broadcast_over_spotify(
        &self,
        audio_path: &Path,
        opts: BroadcastOptions,
    ) -> anyhow::Result<()> {
        let my_token = self.lock().supersede();

        let reading = self
            .resolve_fresh_playback_state(opts.known_state.as_ref())
            .await?;
        if !self.owns(my_token) {
            return Ok(());
        }
        let state = reading.state;
        let should_duck = opts.ducking_enabled
            && opts.ducking_ratio < NO_DUCK_RATIO
            && state.running
            && state.player_state == PlayerState::Playing;
        let original = self
            .lock()
            .saved_volume_for_recovery
            .unwrap_or(state.volume);
        let duck_vol = duck_volume(original, opts.ducking_ratio);

        let result = self
            .broadcast_body(
                my_token,
                audio_path,
                &opts,
                &state,
                should_duck,
                original,
                duck_vol,
            )
            .await;

        // Only clean up if no newer broadcast or stop has taken over.
        if self.owns(my_token) {
            if self.lock().saved_volume_for_recovery.is_some() {
                self.emergency_restore().await;
            } else {
                self.set_ducking(DuckingStatus::default());
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn broadcast_body(
        &self,
        my_token: u64,
        audio_path: &Path,
        opts: &BroadcastOptions,
        state: &SpotifyState,
        should_duck: bool,
        original: f64,
        duck_vol: f64,
    ) -> anyhow::Result<()> {
        if should_duck && original > duck_vol {
            self.lock().saved_volume_for_recovery = Some(original);
            self.set_ducking(DuckingStatus {
                active: true,
                phase: DuckingPhase::DuckingDown,
                original_volume: Some(original),
                ducked_volume: Some(duck_vol),
                ..DuckingStatus::default()
            });

            // Already near the duck target (handoff or pre-duck): skip the long ramp.
            if state.volume > duck_vol + ALREADY_DUCKED_TOLERANCE {
                self.ramp_volume(
                    state.volume,
                    duck_vol,
                    opts.duck_down_ms,
                    RampCurve::EaseOut,
                )
                .await;
                if !self.owns(my_token) {
                    return Ok(());
                }
                sleep(Duration::from_millis(SETTLE_AFTER_DUCK_MS)).await;
            } else {
                sleep(Duration::from_millis(SETTLE_ALREADY_DUCKED_MS)).await;
            }
            if !self.owns(my_token) {
                return Ok(());
            }
        } else if !should_duck {
            // Ducking was turned off mid-session: restore cleanly before speaking.
            let restore_to = self.lock().saved_volume_for_recovery.take();
            if let Some(restore_to) = restore_to {
                let _ = self.set_volume(restore_to).await;
            }
        }

        self.set_ducking(DuckingStatus {
            active: true,
            phase: DuckingPhase::Speaking,
            original_volume: should_duck.then_some(original),
            ducked_volume: should_duck.then_some(duck_vol),
            speaking_note_id: opts.note_id.clone(),
            speaking_started_at_ms: Some(now_epoch_ms()),
            speaking_duration_sec: opts.duration_sec,
            sentence_timings: opts.sentence_timings.clone(),
        });

        self.play_local_file(audio_path).await?;
        if !self.owns(my_token) {
            return Ok(());
        }

        if should_duck && self.lock().saved_volume_for_recovery.is_some() {
            sleep(Duration::from_millis(RESTORE_DELAY_MS)).await;
            if !self.owns(my_token) {
                return Ok(());
            }
            // The level may have moved since the duck (retarget_duck).
            let from = self.lock().ducking.ducked_volume.unwrap_or(duck_vol);
            self.set_ducking(DuckingStatus {
                active: true,
                phase: DuckingPhase::Restoring,
                original_volume: Some(original),
                ducked_volume: Some(from),
                ..DuckingStatus::default()
            });
            self.ramp_volume(from, original, opts.duck_up_ms, RampCurve::EaseInOut)
                .await;
            if !self.owns(my_token) {
                return Ok(());
            }
            self.lock().saved_volume_for_recovery = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use tokio::sync::{oneshot, watch};

    use super::*;
    use crate::player::VoiceHandle;

    /// A player whose volume follows `set_volume`, recording every call with
    /// its time in ms since the test started.
    struct FakePlayer {
        start: Instant,
        state: Mutex<SpotifyState>,
        sets: Mutex<Vec<(u64, u8)>>,
        reads: AtomicUsize,
        changes: watch::Sender<u64>,
    }

    impl FakePlayer {
        fn new(player_state: PlayerState, volume: f64) -> Arc<Self> {
            Arc::new(Self {
                start: Instant::now(),
                state: Mutex::new(SpotifyState {
                    running: true,
                    player_state,
                    volume,
                    position_sec: 10.0,
                    track: None,
                }),
                sets: Mutex::new(Vec::new()),
                reads: AtomicUsize::new(0),
                changes: watch::Sender::new(0),
            })
        }

        fn playing(volume: f64) -> Arc<Self> {
            Self::new(PlayerState::Playing, volume)
        }

        fn now_ms(&self) -> u64 {
            self.start.elapsed().as_millis() as u64
        }

        fn volume(&self) -> f64 {
            self.state.lock().unwrap().volume
        }

        fn sets(&self) -> Vec<(u64, u8)> {
            self.sets.lock().unwrap().clone()
        }

        fn sets_after(&self, ms: u64) -> Vec<(u64, u8)> {
            self.sets().into_iter().filter(|(t, _)| *t >= ms).collect()
        }

        fn reads(&self) -> usize {
            self.reads.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl PlayerBridge for FakePlayer {
        async fn get_state(&self) -> anyhow::Result<PlayerReading> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(PlayerReading::ok(self.state.lock().unwrap().clone()))
        }

        async fn set_volume(&self, volume: u8) -> anyhow::Result<()> {
            self.sets.lock().unwrap().push((self.now_ms(), volume));
            self.state.lock().unwrap().volume = f64::from(volume);
            Ok(())
        }

        fn last_bridge_error(&self) -> Option<String> {
            None
        }

        fn subscribe_changes(&self) -> watch::Receiver<u64> {
            self.changes.subscribe()
        }
    }

    /// Voice clips that last `duration` unless stopped.
    struct FakeAudio {
        start: Instant,
        duration: Duration,
        plays: Mutex<Vec<u64>>,
        stops: Arc<AtomicUsize>,
    }

    impl FakeAudio {
        fn new(duration_ms: u64) -> Arc<Self> {
            Arc::new(Self {
                start: Instant::now(),
                duration: Duration::from_millis(duration_ms),
                plays: Mutex::new(Vec::new()),
                stops: Arc::new(AtomicUsize::new(0)),
            })
        }

        fn play_times(&self) -> Vec<u64> {
            self.plays.lock().unwrap().clone()
        }

        fn stops(&self) -> usize {
            self.stops.load(Ordering::SeqCst)
        }
    }

    impl AudioOut for FakeAudio {
        fn play(&self, _path: &Path) -> VoiceHandle {
            self.plays
                .lock()
                .unwrap()
                .push(self.start.elapsed().as_millis() as u64);
            let stop = CancellationToken::new();
            let (tx, rx) = oneshot::channel();
            let (duration, token, stops) = (self.duration, stop.clone(), self.stops.clone());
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

    type Phases = Arc<Mutex<Vec<DuckingStatus>>>;

    fn setup(player: &Arc<FakePlayer>, audio: &Arc<FakeAudio>) -> (Broadcaster, Phases) {
        let phases: Phases = Arc::new(Mutex::new(Vec::new()));
        let sink = phases.clone();
        let listener: DuckingListener =
            Arc::new(move |s: &DuckingStatus| sink.lock().unwrap().push(s.clone()));
        let b = Broadcaster::new(player.clone(), audio.clone(), Some(listener));
        (b, phases)
    }

    fn phase_list(phases: &Phases) -> Vec<DuckingPhase> {
        phases.lock().unwrap().iter().map(|s| s.phase).collect()
    }

    fn opts() -> BroadcastOptions {
        BroadcastOptions {
            ducking_enabled: true,
            ducking_ratio: DEFAULT_DUCKING_RATIO,
            duck_down_ms: DEFAULT_DUCK_DOWN_MS,
            duck_up_ms: DEFAULT_DUCK_UP_MS,
            note_id: Some("note-1".into()),
            duration_sec: Some(3.0),
            sentence_timings: None,
            known_state: None,
        }
    }

    fn pre_duck_opts() -> PreDuckOptions {
        PreDuckOptions {
            ducking_enabled: true,
            ducking_ratio: DEFAULT_DUCKING_RATIO,
            duck_down_ms: DEFAULT_DUCK_DOWN_MS,
            known_state: None,
        }
    }

    fn voice() -> PathBuf {
        PathBuf::from("/nonexistent/voice.mp3")
    }

    fn volumes(sets: &[(u64, u8)]) -> Vec<u8> {
        sets.iter().map(|(_, v)| *v).collect()
    }

    fn assert_monotonic(values: &[u8], rising: bool) {
        for pair in values.windows(2) {
            if rising {
                assert!(pair[0] <= pair[1], "not rising: {values:?}");
            } else {
                assert!(pair[0] >= pair[1], "not falling: {values:?}");
            }
        }
    }

    #[test]
    fn easing_curves_match_ts() {
        assert_eq!(RampCurve::EaseOut.ease(0.5), 0.875);
        assert_eq!(RampCurve::EaseInOut.ease(0.5), 0.5);
        for curve in [RampCurve::EaseOut, RampCurve::EaseInOut] {
            assert_eq!(curve.ease(0.0), 0.0);
            assert_eq!(curve.ease(1.0), 1.0);
        }
        assert!((RampCurve::EaseInOut.ease(0.25) - 0.0625).abs() < 1e-12);
        assert!((RampCurve::EaseInOut.ease(0.75) - 0.9375).abs() < 1e-12);
    }

    #[test]
    fn ramp_targets_follow_the_curve() {
        assert_eq!(ramp_steps(600), 12);
        assert_eq!(ramp_steps(800), 16);
        assert_eq!(ramp_steps(100), 4, "at least four steps");
        assert_eq!(ramp_step_delay(600), Duration::from_millis(50));
        assert_eq!(ramp_step_delay(100), Duration::from_millis(25));

        let down = ramp_targets(100.0, 65.0, 600, RampCurve::EaseOut);
        assert_eq!(&down[..6], &[92.0, 85.0, 80.0, 75.0, 72.0, 69.0]);
        assert_eq!(
            down[5],
            js_round(100.0 - 35.0 * 0.875),
            "midpoint is eased 87.5%"
        );
        assert_eq!(*down.last().unwrap(), 65.0);

        let up = ramp_targets(65.0, 100.0, 800, RampCurve::EaseInOut);
        assert_eq!(up[0], 65.0);
        assert!(
            up.contains(&83.0),
            "midpoint 82.5 rounds up like Math.round"
        );
        assert_eq!(*up.last().unwrap(), 100.0);
        let as_u8 = |v: &[f64]| v.iter().map(|x| *x as u8).collect::<Vec<_>>();
        assert_monotonic(&as_u8(&up), true);
        assert_monotonic(&as_u8(&down), false);
        let mut deduped = up.clone();
        deduped.dedup();
        assert_eq!(deduped, up, "repeated volumes are dropped");
    }

    #[test]
    fn duck_volume_uses_ratio_and_floor() {
        assert_eq!(duck_volume(100.0, 0.65), 65.0);
        assert_eq!(duck_volume(50.0, 0.65), 33.0, "32.5 rounds up");
        assert_eq!(duck_volume(20.0, 0.5), 15.0, "never below 15");
        assert_eq!(duck_volume(10.0, 0.5), 15.0);
        assert_eq!(duck_volume(80.0, 1.0), 80.0);
    }

    #[tokio::test(start_paused = true)]
    async fn set_volume_rounds_and_clamps() {
        let player = FakePlayer::playing(50.0);
        let audio = FakeAudio::new(0);
        let (b, _) = setup(&player, &audio);
        for v in [52.5, 140.0, -3.0] {
            b.set_volume(v).await.unwrap();
        }
        let sets: Vec<u8> = player.sets().into_iter().map(|(_, v)| v).collect();
        assert_eq!(sets, vec![53, 100, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn ramp_steps_every_50ms_from_start_to_end() {
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(0);
        let (b, _) = setup(&player, &audio);

        b.ramp_volume(100.0, 65.0, 600, RampCurve::EaseOut).await;

        let sets = player.sets();
        let expected = ramp_targets(100.0, 65.0, 600, RampCurve::EaseOut);
        assert_eq!(
            volumes(&sets),
            expected.iter().map(|v| *v as u8).collect::<Vec<_>>()
        );
        assert_eq!(sets[0], (0, 92));
        for (i, (t, _)) in sets.iter().enumerate() {
            assert_eq!(*t, i as u64 * 50, "step {i} timing");
        }
        // Repeated volumes are dropped, so this ramp's tail of 65s collapses and
        // it ends early, exactly as the TS osascript ramp did.
        assert_eq!(expected.len(), 9);
        assert_eq!(sets.last().unwrap().0, 400);
        assert!(sets.last().unwrap().0 < 600);
        assert_eq!(player.volume(), 65.0);
    }

    #[tokio::test(start_paused = true)]
    async fn broadcast_ducks_plays_then_restores() {
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(3000);
        let (b, phases) = setup(&player, &audio);

        b.broadcast_over_spotify(&voice(), opts()).await.unwrap();

        assert_eq!(
            phase_list(&phases),
            vec![
                DuckingPhase::DuckingDown,
                DuckingPhase::Speaking,
                DuckingPhase::Restoring,
                DuckingPhase::Idle
            ]
        );
        let all = phases.lock().unwrap().clone();
        assert_eq!(all[0].original_volume, Some(100.0));
        assert_eq!(all[0].ducked_volume, Some(60.0));
        assert_eq!(all[1].speaking_note_id.as_deref(), Some("note-1"));
        assert_eq!(all[1].speaking_duration_sec, Some(3.0));
        assert_eq!(all[1].original_volume, Some(100.0));
        assert!(all[1].speaking_started_at_ms.is_some());
        assert!(!all[3].active);

        // Duck: 600ms easeOut ramp ending on 60 (its last step lands at 400ms
        // once repeats are dropped), then a 90ms settle before the voice.
        let down: Vec<_> = player
            .sets()
            .into_iter()
            .filter(|(t, _)| *t < 600)
            .collect();
        assert_eq!(*down.last().unwrap(), (400, 60));
        assert_monotonic(&volumes(&down), false);
        assert_eq!(audio.play_times(), vec![400 + 90]);

        // Restore: 130ms after the voice, an 800ms easeInOut ramp back to 100.
        let voice_end = 400 + 90 + 3000;
        let up = player.sets_after(voice_end);
        assert_eq!(up[0].0, voice_end + 130);
        assert_eq!(up.last().unwrap().1, 100);
        assert!(up.last().unwrap().0 < voice_end + 130 + 800);
        assert_monotonic(&volumes(&up), true);
        assert_eq!(player.volume(), 100.0);
        assert!(!b.is_ducked_or_active());
    }

    #[tokio::test(start_paused = true)]
    async fn broadcast_never_ducks_below_the_floor() {
        let player = FakePlayer::playing(20.0);
        let audio = FakeAudio::new(1000);
        let (b, _) = setup(&player, &audio);
        let mut o = opts();
        o.ducking_ratio = 0.5;

        b.broadcast_over_spotify(&voice(), o).await.unwrap();

        assert_eq!(volumes(&player.sets()).into_iter().min(), Some(15));
        assert_eq!(player.volume(), 20.0);
    }

    #[tokio::test(start_paused = true)]
    async fn paused_music_is_not_ducked() {
        let player = FakePlayer::new(PlayerState::Paused, 100.0);
        let audio = FakeAudio::new(1000);
        let (b, phases) = setup(&player, &audio);

        b.broadcast_over_spotify(&voice(), opts()).await.unwrap();

        assert!(player.sets().is_empty());
        assert_eq!(audio.play_times(), vec![0]);
        assert_eq!(
            phase_list(&phases),
            vec![DuckingPhase::Speaking, DuckingPhase::Idle]
        );
        assert_eq!(phases.lock().unwrap()[0].original_volume, None);
    }

    #[tokio::test(start_paused = true)]
    async fn pre_duck_then_broadcast_does_not_duck_twice() {
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(6000);
        let (b, phases) = setup(&player, &audio);

        b.pre_duck_for_next_track(pre_duck_opts()).await;
        assert_eq!(player.volume(), 60.0);
        assert!(b.is_ducked_or_active());
        let pre_duck_sets = player.sets().len();
        let t0 = player.now_ms();

        b.broadcast_over_spotify(&voice(), opts()).await.unwrap();

        // Already at the duck target: a 70ms settle, no second ramp.
        assert_eq!(audio.play_times(), vec![t0 + 70]);
        let voice_end = t0 + 70 + 6000;
        let during: Vec<_> = player.sets()[pre_duck_sets..]
            .iter()
            .filter(|(t, _)| *t < voice_end)
            .cloned()
            .collect();
        assert!(
            during.is_empty(),
            "no volume change before or during the voice, and the 4.5s watchdog stayed quiet: {during:?}"
        );
        let all = phases.lock().unwrap().clone();
        assert_eq!(all[0].phase, DuckingPhase::DuckingDown);
        assert_eq!(
            all[0].original_volume,
            Some(100.0),
            "keeps the true original"
        );
        assert_eq!(player.sets_after(voice_end)[0], (voice_end + 130, 60));
        assert_eq!(player.volume(), 100.0);
        assert!(!b.is_ducked_or_active());
    }

    #[tokio::test(start_paused = true)]
    async fn pre_duck_watchdog_restores_after_4500ms() {
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(0);
        let (b, phases) = setup(&player, &audio);

        b.pre_duck_for_next_track(pre_duck_opts()).await;
        assert_eq!(player.now_ms(), 400);
        assert_eq!(player.volume(), 60.0);

        sleep(Duration::from_millis(4499 - 400)).await;
        assert_eq!(player.volume(), 60.0, "still ducked just before 4.5s");
        assert!(b.is_ducked_or_active());

        sleep(Duration::from_millis(1000)).await;
        let restore = player.sets_after(PRE_DUCK_WATCHDOG_MS);
        assert_eq!(restore[0].0, PRE_DUCK_WATCHDOG_MS, "fade starts at 4.5s");
        assert!(
            restore.len() > 2,
            "fades up rather than jumping: {restore:?}"
        );
        assert!(restore.last().unwrap().0 < PRE_DUCK_WATCHDOG_MS + STOP_FADE_MS);
        assert_monotonic(&volumes(&restore), true);
        assert_eq!(player.volume(), 100.0);
        assert!(!b.is_ducked_or_active());
        assert_eq!(
            phase_list(&phases),
            vec![DuckingPhase::Restoring, DuckingPhase::Idle]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn pre_duck_skipped_when_disabled_or_already_ducked() {
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(0);
        let (b, _) = setup(&player, &audio);

        let mut off = pre_duck_opts();
        off.ducking_ratio = 1.0;
        b.pre_duck_for_next_track(off).await;
        assert!(player.sets().is_empty());

        b.pre_duck_for_next_track(pre_duck_opts()).await;
        let n = player.sets().len();
        b.pre_duck_for_next_track(pre_duck_opts()).await;
        assert_eq!(
            player.sets().len(),
            n,
            "second pre-duck is ignored while ducked"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stop_playback_fades_up_and_stops_the_voice() {
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(10_000);
        let (b, phases) = setup(&player, &audio);

        let task = {
            let b = b.clone();
            tokio::spawn(async move { b.broadcast_over_spotify(&voice(), opts()).await })
        };
        sleep(Duration::from_millis(2000)).await;
        assert_eq!(player.volume(), 60.0);

        b.stop_playback(STOP_FADE_MS).await;
        task.await.unwrap().unwrap();

        assert_eq!(audio.stops(), 1);
        let fade = player.sets_after(2000);
        assert_eq!(fade[0].0, 2000);
        assert!(fade.len() > 2, "fades up rather than jumping: {fade:?}");
        assert!(
            fade.last().unwrap().0 < 2000 + STOP_FADE_MS,
            "fade fits in 800ms: {fade:?}"
        );
        assert_monotonic(&volumes(&fade), true);
        assert_eq!(player.volume(), 100.0);
        assert!(!b.is_ducked_or_active());
        assert_eq!(
            phase_list(&phases),
            vec![
                DuckingPhase::DuckingDown,
                DuckingPhase::Speaking,
                DuckingPhase::Restoring,
                DuckingPhase::Idle
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stop_after_pause_restores_volume() {
        // Scene C in radio-engine.ts: pausing while ducked calls stopPlayback.
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(10_000);
        let (b, _) = setup(&player, &audio);

        let task = {
            let b = b.clone();
            tokio::spawn(async move { b.broadcast_over_spotify(&voice(), opts()).await })
        };
        sleep(Duration::from_millis(1500)).await;
        player.state.lock().unwrap().player_state = PlayerState::Paused;

        b.stop_playback(STOP_FADE_MS).await;
        task.await.unwrap().unwrap();

        assert_eq!(player.volume(), 100.0);
        assert_eq!(audio.stops(), 1);
        assert!(!b.is_ducked_or_active());
    }

    #[tokio::test(start_paused = true)]
    async fn a_ducking_change_mid_story_moves_the_music_now() {
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(10_000);
        let (b, _) = setup(&player, &audio);

        let task = {
            let b = b.clone();
            tokio::spawn(async move { b.broadcast_over_spotify(&voice(), opts()).await })
        };
        sleep(Duration::from_millis(2000)).await;
        assert_eq!(player.volume(), 60.0);

        b.retarget_duck(true, 0.3).await;
        assert_eq!(player.volume(), 30.0, "the slider is heard at once");
        assert_eq!(b.get_ducking_status().ducked_volume, Some(30.0));

        b.retarget_duck(false, 0.3).await;
        assert_eq!(player.volume(), 100.0, "ducking off brings the music back");

        b.retarget_duck(true, 0.5).await;
        assert_eq!(player.volume(), 50.0);
        sleep(Duration::from_millis(1)).await;
        let before_end = player.now_ms();
        task.await.unwrap().unwrap();
        let up = player.sets_after(before_end);
        assert!(up[0].1 < 60, "the restore starts from 50, not the old 60: {up:?}");
        assert_monotonic(&volumes(&up), true);
        assert_eq!(player.volume(), 100.0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_ducking_change_with_no_story_does_nothing() {
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(0);
        let (b, _) = setup(&player, &audio);
        b.retarget_duck(true, 0.3).await;
        assert!(player.sets().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn interrupt_stops_the_voice_but_keeps_the_duck() {
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(10_000);
        let (b, _) = setup(&player, &audio);

        let task = {
            let b = b.clone();
            tokio::spawn(async move { b.broadcast_over_spotify(&voice(), opts()).await })
        };
        sleep(Duration::from_millis(2000)).await;
        let sets_before = player.sets().len();

        b.interrupt_voice_keep_duck();
        task.await.unwrap().unwrap();
        sleep(Duration::from_millis(5000)).await;

        assert_eq!(audio.stops(), 1);
        assert_eq!(player.sets().len(), sets_before, "volume left down");
        assert_eq!(player.volume(), 60.0);
        assert!(b.is_ducked_or_active());
        assert_eq!(b.get_ducking_status().phase, DuckingPhase::Speaking);

        // The next broadcast takes over the duck and restores the true original.
        let t0 = player.now_ms();
        b.broadcast_over_spotify(&voice(), opts()).await.unwrap();
        assert_eq!(audio.play_times()[1], t0 + 70);
        assert_eq!(player.volume(), 100.0);
        assert!(!b.is_ducked_or_active());
    }

    #[tokio::test(start_paused = true)]
    async fn disabling_ducking_restores_before_speaking() {
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(1000);
        let (b, phases) = setup(&player, &audio);

        b.pre_duck_for_next_track(pre_duck_opts()).await;
        let t0 = player.now_ms();
        let pre_duck_sets = player.sets().len();
        let mut o = opts();
        o.ducking_enabled = false;
        b.broadcast_over_spotify(&voice(), o).await.unwrap();

        assert_eq!(player.sets()[pre_duck_sets..], [(t0, 100)]);
        assert_eq!(audio.play_times(), vec![t0]);
        let all = phases.lock().unwrap().clone();
        assert_eq!(all[0].phase, DuckingPhase::Speaking);
        assert_eq!(all[0].original_volume, None);
        assert!(!b.is_ducked_or_active());
    }

    #[tokio::test(start_paused = true)]
    async fn fresh_known_state_skips_the_read() {
        let player = FakePlayer::playing(100.0);
        let audio = FakeAudio::new(100);
        let (b, _) = setup(&player, &audio);
        let snapshot = player.state.lock().unwrap().clone();
        let known = |at| {
            let mut o = opts();
            o.known_state = Some(KnownState {
                state: snapshot.clone(),
                at,
            });
            o
        };

        sleep(Duration::from_millis(1)).await;
        b.broadcast_over_spotify(&voice(), known(Instant::now()))
            .await
            .unwrap();
        assert_eq!(player.reads(), 0, "fresh poll used");

        // Taken at the same moment as the last volume change: not newer, read again.
        b.broadcast_over_spotify(&voice(), known(Instant::now()))
            .await
            .unwrap();
        assert_eq!(player.reads(), 1);

        // 250ms old: stale.
        sleep(Duration::from_millis(1)).await;
        let at = Instant::now();
        sleep(Duration::from_millis(KNOWN_STATE_MAX_AGE_MS)).await;
        b.broadcast_over_spotify(&voice(), known(at)).await.unwrap();
        assert_eq!(player.reads(), 2, "250ms old poll is stale");
    }
}
