//! Spotify on macOS through in-process Apple Events. Replaces the persistent JXA
//! worker (`osascript -l JavaScript`) in server/spotify-bridge.ts.
//!
//! One dedicated OS thread owns every Apple Event object, as the JXA worker
//! owned its `Application("Spotify")`: requests arrive over a channel and are
//! answered one at a time, in order, like `workerQueue`. Events are addressed to
//! Spotify's process id, found with `NSRunningApplication` first, so a read or a
//! volume change can never launch Spotify, even if it quits mid-read (the event
//! then fails with "process not found" and reads as a transient error).

use std::ptr::NonNull;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventSendOptions, NSDistributedNotificationCenter,
    NSNotification, NSObjectProtocol, NSString,
};
use tokio::sync::{oneshot, watch};

use super::spotify_reader::{read_state, SpotifyScripting, TrackCache, TrackField};
use super::{PlayerAccess, PlayerBridge, PlayerReading};
use crate::types::{PlayerState, SpotifyState};

const SPOTIFY_BUNDLE_ID: &str = "com.spotify.client";

/// Posted by Spotify on every play, pause and track change (the worker's
/// `onPlaybackChanged:` observer).
const PLAYBACK_CHANGED_NOTIFICATION: &str = "com.spotify.client.PlaybackStateChanged";

/// Playback-change hints are debounced by 15ms before waking subscribers
/// (`hintDebounceTimer`, spotify-bridge.ts).
const HINT_DEBOUNCE: Duration = Duration::from_millis(15);

/// A request gives up after 6s (`req.timer = setTimeout(..., 6000)` in
/// `pumpWorkerQueue`, and the 6000ms `runAppleScript` timeout).
const APPLE_EVENT_TIMEOUT_SECS: f64 = 6.0;

/// `AEDeterminePermissionToAutomateTarget` results (AEDataModel.h, MacErrors.h).
const ERR_AE_EVENT_NOT_PERMITTED: i32 = -1743;
const ERR_AE_EVENT_WOULD_REQUIRE_USER_CONSENT: i32 = -1744;
const TYPE_WILD_CARD: u32 = fcc(b"****");

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn AEDeterminePermissionToAutomateTarget(
        target: *const std::ffi::c_void,
        event_class: u32,
        event_id: u32,
        ask_user_if_needed: u8,
    ) -> i32;
}

/// Shown when macOS refuses the Automation permission (`handleStateError`).
const PERMISSION_ERROR: &str = "Allow Liner Notes to read Spotify: System Settings → Privacy & Security → Automation → Liner Notes.";

const fn fcc(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

// Apple Event Manager constants (AEDataModel.h, AERegistry.h, AEObjects.h).
const K_AE_CORE_SUITE: u32 = fcc(b"core");
const K_AE_GET_DATA: u32 = fcc(b"getd");
const K_AE_SET_DATA: u32 = fcc(b"setd");
const KEY_DIRECT_OBJECT: u32 = fcc(b"----");
const KEY_AE_DATA: u32 = fcc(b"data");
const KEY_ERROR_NUMBER: u32 = fcc(b"errn");
const KEY_ERROR_STRING: u32 = fcc(b"errs");
const KEY_AE_DESIRED_CLASS: u32 = fcc(b"want");
const KEY_AE_KEY_FORM: u32 = fcc(b"form");
const KEY_AE_KEY_DATA: u32 = fcc(b"seld");
const KEY_AE_CONTAINER: u32 = fcc(b"from");
const C_PROPERTY: u32 = fcc(b"prop");
const FORM_PROPERTY_ID: u32 = fcc(b"prop");
const TYPE_OBJECT_SPECIFIER: u32 = fcc(b"obj ");
const TYPE_TYPE: u32 = fcc(b"type");
const TYPE_NULL: u32 = fcc(b"null");
const C_MISSING_VALUE: u32 = fcc(b"msng");
const K_AUTO_GENERATE_RETURN_ID: i16 = -1;
const K_ANY_TRANSACTION_ID: i32 = 0;

// Spotify's scripting dictionary (Spotify.app/Contents/Resources/Spotify.sdef).
const P_CURRENT_TRACK: u32 = fcc(b"pTrk");
const P_SOUND_VOLUME: u32 = fcc(b"pVol");
const P_PLAYER_STATE: u32 = fcc(b"pPlS");
const P_PLAYER_POSITION: u32 = fcc(b"pPos");
const K_PLAYING: u32 = fcc(b"kPSP");
const K_PAUSED: u32 = fcc(b"kPSp");
const P_TRACK_ID: u32 = fcc(b"ID  ");
const P_TRACK_NAME: u32 = fcc(b"pnam");
const P_TRACK_ARTIST: u32 = fcc(b"pArt");
const P_TRACK_ALBUM: u32 = fcc(b"pAlb");
const P_TRACK_ARTWORK_URL: u32 = fcc(b"aUrl");
const P_TRACK_SPOTIFY_URL: u32 = fcc(b"spur");
const P_TRACK_DURATION: u32 = fcc(b"pDur");

enum Msg {
    State {
        include_track: bool,
        reply: oneshot::Sender<Result<SpotifyState>>,
    },
    SetVolume {
        volume: u8,
        reply: oneshot::Sender<Result<()>>,
    },
    PlaybackChanged,
    AllowPermissionPrompt,
    Access {
        ask: bool,
        reply: oneshot::Sender<PlayerAccess>,
    },
    Quit,
}

/// Spotify desktop on macOS.
pub struct SpotifyMacPlayer {
    tx: mpsc::Sender<Msg>,
    changes: Arc<watch::Sender<u64>>,
    last_bridge_error: Mutex<Option<String>>,
}

impl SpotifyMacPlayer {
    /// Starts the Apple Events thread and the playback-change observer. Sends
    /// no Apple Event until the first request.
    pub fn new() -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let changes = Arc::new(watch::Sender::new(0u64));
        let thread_tx = tx.clone();
        let thread_changes = changes.clone();
        std::thread::Builder::new()
            .name("liner-notes-apple-events".into())
            .spawn(move || apple_events_thread(rx, thread_tx, &thread_changes))?;
        Ok(Self {
            tx,
            changes,
            last_bridge_error: Mutex::new(None),
        })
    }

    async fn request_state(&self, include_track: bool) -> Result<SpotifyState> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Msg::State {
                include_track,
                reply,
            })
            .map_err(|_| anyhow!("Spotify bridge stopped"))?;
        rx.await.map_err(|_| anyhow!("Spotify bridge stopped"))?
    }

    async fn reading(&self, include_track: bool) -> PlayerReading {
        match self.request_state(include_track).await {
            Ok(state) => {
                self.set_last_bridge_error(None);
                PlayerReading::ok(state)
            }
            Err(err) => self.handle_state_error(&err),
        }
    }

    /// `handleStateError`: a refused Automation permission is reported to the
    /// user; anything else is a transient error.
    fn handle_state_error(&self, err: &anyhow::Error) -> PlayerReading {
        let msg = format!("{err:#}");
        if msg.contains("-1743") || msg.to_lowercase().contains("not authorized") {
            self.set_last_bridge_error(Some(PERMISSION_ERROR.to_string()));
            return PlayerReading::fallback(false);
        }
        self.set_last_bridge_error(None);
        PlayerReading::fallback(true)
    }

    fn set_last_bridge_error(&self, value: Option<String>) {
        *self.last_bridge_error.lock().unwrap() = value;
    }
}

impl Drop for SpotifyMacPlayer {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
    }
}

#[async_trait]
impl PlayerBridge for SpotifyMacPlayer {
    async fn get_state(&self) -> Result<PlayerReading> {
        Ok(self.reading(true).await)
    }

    async fn get_playback_state(&self) -> Result<PlayerReading> {
        Ok(self.reading(false).await)
    }

    async fn set_volume(&self, volume: u8) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Msg::SetVolume {
                volume: volume.min(100),
                reply,
            })
            .map_err(|_| anyhow!("Spotify bridge stopped"))?;
        rx.await.map_err(|_| anyhow!("Spotify bridge stopped"))?
    }

    fn last_bridge_error(&self) -> Option<String> {
        self.last_bridge_error.lock().unwrap().clone()
    }

    fn allow_permission_prompt(&self) {
        let _ = self.tx.send(Msg::AllowPermissionPrompt);
    }

    async fn access(&self, ask: bool) -> PlayerAccess {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Msg::Access { ask, reply }).is_err() {
            return PlayerAccess::NotRunning;
        }
        rx.await.unwrap_or(PlayerAccess::NotRunning)
    }

    fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }
}

/// The thread that owns every Objective-C object. It blocks on the request
/// channel, so it costs nothing while idle.
fn apple_events_thread(
    rx: mpsc::Receiver<Msg>,
    hint_tx: mpsc::Sender<Msg>,
    changes: &watch::Sender<u64>,
) {
    let observer = autoreleasepool(|_| observe_playback_changes(hint_tx));
    let mut spotify = AppleEventSpotify {
        pid: None,
        may_prompt: false,
        allowed: false,
    };
    let mut cache = TrackCache::default();
    let mut hint_deadline: Option<Instant> = None;

    loop {
        let msg = match hint_deadline {
            Some(deadline) => {
                match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(msg) => msg,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        hint_deadline = None;
                        changes.send_modify(|v| *v = v.wrapping_add(1));
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(msg) => msg,
                Err(_) => break,
            },
        };
        match msg {
            // Each notification restarts the debounce, like clearTimeout + setTimeout.
            Msg::PlaybackChanged => hint_deadline = Some(Instant::now() + HINT_DEBOUNCE),
            Msg::AllowPermissionPrompt => spotify.may_prompt = true,
            Msg::Access { ask, reply } => {
                // Asking once means later reads may ask too (the answer is remembered).
                spotify.may_prompt |= ask;
                let _ = reply.send(autoreleasepool(|_| spotify.access(ask)));
            }
            Msg::Quit => break,
            Msg::State {
                include_track,
                reply,
            } => {
                let result =
                    autoreleasepool(|_| read_state(&mut spotify, &mut cache, include_track));
                let _ = reply.send(result);
            }
            Msg::SetVolume { volume, reply } => {
                let result = autoreleasepool(|_| spotify.set_volume(volume));
                let _ = reply.send(result);
            }
        }
    }

    let observer: &AnyObject = observer.as_ref();
    // SAFETY: `observer` is the token returned by addObserverForName.
    unsafe { NSDistributedNotificationCenter::defaultCenter().removeObserver(observer) };
}

/// Registers for Spotify's PlaybackStateChanged. Distributed notifications are
/// delivered on the main thread's run loop (the app's), and the block only
/// forwards a message to the Apple Events thread, which debounces it.
fn observe_playback_changes(
    hint_tx: mpsc::Sender<Msg>,
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let center = NSDistributedNotificationCenter::defaultCenter();
    let name = NSString::from_str(PLAYBACK_CHANGED_NOTIFICATION);
    let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
        let _ = hint_tx.send(Msg::PlaybackChanged);
    });
    // SAFETY: the block only sends on a channel, which is safe from any thread;
    // a nil queue runs it on the delivering thread.
    unsafe { center.addObserverForName_object_queue_usingBlock(Some(&name), None, None, &block) }
}

/// Spotify scripting over Apple Events addressed by process id.
struct AppleEventSpotify {
    pid: Option<i32>,
    /// macOS may show the Automation prompt. Until the UI allows it, an
    /// undecided permission reads as a transient error: a plain send would
    /// prompt on every poll, and each 6s timeout withdraws and re-shows it.
    may_prompt: bool,
    /// The permission was granted; checked again only after a refusal.
    allowed: bool,
}

impl AppleEventSpotify {
    fn set_volume(&mut self, volume: u8) -> Result<()> {
        // `if (sp.running()) sp.soundVolume = ...` in the worker.
        if !self.is_running() {
            return Ok(());
        }
        let spec = property_specifier(P_SOUND_VOLUME, &NSAppleEventDescriptor::nullDescriptor())?;
        let data = NSAppleEventDescriptor::descriptorWithInt32(i32::from(volume));
        self.send(K_AE_SET_DATA, &spec, Some(&data))?;
        Ok(())
    }

    fn get_app_property(&mut self, property: u32) -> Result<Option<Retained<NSAppleEventDescriptor>>> {
        let spec = property_specifier(property, &NSAppleEventDescriptor::nullDescriptor())?;
        self.get(&spec)
    }

    fn get_track_property(
        &mut self,
        property: u32,
    ) -> Result<Option<Retained<NSAppleEventDescriptor>>> {
        let track = property_specifier(P_CURRENT_TRACK, &NSAppleEventDescriptor::nullDescriptor())?;
        let spec = property_specifier(property, &track)?;
        self.get(&spec)
    }

    fn get(
        &mut self,
        spec: &NSAppleEventDescriptor,
    ) -> Result<Option<Retained<NSAppleEventDescriptor>>> {
        let reply = self.send(K_AE_GET_DATA, spec, None)?;
        Ok(reply.paramDescriptorForKeyword(KEY_DIRECT_OBJECT))
    }

    fn send(
        &mut self,
        event_id: u32,
        direct: &NSAppleEventDescriptor,
        data: Option<&NSAppleEventDescriptor>,
    ) -> Result<Retained<NSAppleEventDescriptor>> {
        let pid = self.pid.ok_or_else(|| anyhow!("Spotify is not running"))?;
        let target = NSAppleEventDescriptor::descriptorWithProcessIdentifier(pid);
        if !self.allowed {
            let may_prompt = self.may_prompt;
            match self.permission(pid, may_prompt) {
                0 => {}
                status @ ERR_AE_EVENT_WOULD_REQUIRE_USER_CONSENT => {
                    bail!("Apple Event error {status}: waiting to ask for permission")
                }
                status @ ERR_AE_EVENT_NOT_PERMITTED => {
                    bail!("Apple Event error {status}: Not authorized")
                }
                status => bail!("Apple Event error {status}"),
            }
        }
        let event = NSAppleEventDescriptor::appleEventWithEventClass_eventID_targetDescriptor_returnID_transactionID(
            K_AE_CORE_SUITE,
            event_id,
            Some(&target),
            K_AUTO_GENERATE_RETURN_ID,
            K_ANY_TRANSACTION_ID,
        );
        event.setParamDescriptor_forKeyword(direct, KEY_DIRECT_OBJECT);
        if let Some(data) = data {
            event.setParamDescriptor_forKeyword(data, KEY_AE_DATA);
        }
        let reply = match event.sendEventWithOptions_timeout_error(
            NSAppleEventSendOptions::DefaultOptions,
            APPLE_EVENT_TIMEOUT_SECS,
        ) {
            Ok(reply) => reply,
            Err(e) => {
                // Revoked in System Settings: check (without asking) next time.
                if e.code() == ERR_AE_EVENT_NOT_PERMITTED as isize {
                    self.allowed = false;
                }
                bail!("Apple Event error {}: {}", e.code(), e.localizedDescription());
            }
        };
        if let Some(errn) = reply.paramDescriptorForKeyword(KEY_ERROR_NUMBER) {
            let code = errn.int32Value();
            if code != 0 {
                let text = reply
                    .paramDescriptorForKeyword(KEY_ERROR_STRING)
                    .and_then(|d| d.stringValue())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                bail!("Apple Event error {code}: {text}");
            }
        }
        Ok(reply)
    }
}

impl AppleEventSpotify {
    /// `AEDeterminePermissionToAutomateTarget` for Spotify at `pid`; 0 is granted
    /// (and remembered). With `ask` it blocks until the user answers, with no
    /// timeout, so the prompt is shown once.
    fn permission(&mut self, pid: i32, ask: bool) -> i32 {
        let target = NSAppleEventDescriptor::descriptorWithProcessIdentifier(pid);
        // SAFETY: `aeDesc` points into `target`, which outlives the call.
        let status = unsafe {
            AEDeterminePermissionToAutomateTarget(
                target.aeDesc().cast(),
                TYPE_WILD_CARD,
                TYPE_WILD_CARD,
                u8::from(ask),
            )
        };
        if status == 0 {
            self.allowed = true;
        }
        status
    }

    /// Whether Spotify may be controlled; macOS can only be asked while it runs.
    fn access(&mut self, ask: bool) -> PlayerAccess {
        if !self.is_running() {
            return PlayerAccess::NotRunning;
        }
        let Some(pid) = self.pid else {
            return PlayerAccess::NotRunning;
        };
        match self.permission(pid, ask) {
            0 => PlayerAccess::Allowed,
            ERR_AE_EVENT_NOT_PERMITTED => PlayerAccess::Denied,
            ERR_AE_EVENT_WOULD_REQUIRE_USER_CONSENT => PlayerAccess::Undecided,
            // procNotFound: Spotify quit in between.
            _ => PlayerAccess::NotRunning,
        }
    }
}

impl SpotifyScripting for AppleEventSpotify {
    fn is_running(&mut self) -> bool {
        let bundle_id = NSString::from_str(SPOTIFY_BUNDLE_ID);
        let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(&bundle_id);
        self.pid = (0..apps.count())
            .map(|i| apps.objectAtIndex(i))
            .find(|app| !app.isTerminated())
            .map(|app| app.processIdentifier())
            .filter(|pid| *pid > 0);
        self.pid.is_some()
    }

    fn player_state(&mut self) -> Result<PlayerState> {
        let code = self
            .get_app_property(P_PLAYER_STATE)?
            .map(|d| d.enumCodeValue())
            .unwrap_or(0);
        Ok(match code {
            K_PLAYING => PlayerState::Playing,
            K_PAUSED => PlayerState::Paused,
            _ => PlayerState::Stopped,
        })
    }

    fn sound_volume(&mut self) -> Result<f64> {
        Ok(self
            .get_app_property(P_SOUND_VOLUME)?
            .map(|d| f64::from(d.int32Value()))
            .unwrap_or(0.0))
    }

    fn player_position(&mut self) -> Result<f64> {
        let pos = self
            .get_app_property(P_PLAYER_POSITION)?
            .map(|d| d.doubleValue())
            .unwrap_or(0.0);
        Ok(if pos.is_finite() { pos } else { 0.0 })
    }

    fn track_text(&mut self, field: TrackField) -> Result<String> {
        let code = match field {
            TrackField::Id => P_TRACK_ID,
            TrackField::Name => P_TRACK_NAME,
            TrackField::Artist => P_TRACK_ARTIST,
            TrackField::Album => P_TRACK_ALBUM,
            TrackField::ArtworkUrl => P_TRACK_ARTWORK_URL,
            TrackField::SpotifyUrl => P_TRACK_SPOTIFY_URL,
        };
        Ok(self
            .get_track_property(code)?
            .map(|d| text_of(&d))
            .unwrap_or_default())
    }

    fn track_duration(&mut self) -> Result<f64> {
        Ok(self
            .get_track_property(P_TRACK_DURATION)?
            .map(|d| f64::from(d.int32Value()))
            .unwrap_or(0.0))
    }
}

/// `String(x || "")`: missing value and null read as "".
fn text_of(desc: &NSAppleEventDescriptor) -> String {
    let ty = desc.descriptorType();
    if ty == TYPE_NULL || (ty == TYPE_TYPE && desc.typeCodeValue() == C_MISSING_VALUE) {
        return String::new();
    }
    desc.stringValue()
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// The object specifier for `property of container`.
fn property_specifier(
    property: u32,
    container: &NSAppleEventDescriptor,
) -> Result<Retained<NSAppleEventDescriptor>> {
    let record = NSAppleEventDescriptor::recordDescriptor();
    record.setDescriptor_forKeyword(
        &NSAppleEventDescriptor::descriptorWithTypeCode(C_PROPERTY),
        KEY_AE_DESIRED_CLASS,
    );
    record.setDescriptor_forKeyword(
        &NSAppleEventDescriptor::descriptorWithEnumCode(FORM_PROPERTY_ID),
        KEY_AE_KEY_FORM,
    );
    record.setDescriptor_forKeyword(
        &NSAppleEventDescriptor::descriptorWithTypeCode(property),
        KEY_AE_KEY_DATA,
    );
    record.setDescriptor_forKeyword(container, KEY_AE_CONTAINER);
    record
        .coerceToDescriptorType(TYPE_OBJECT_SPECIFIER)
        .ok_or_else(|| anyhow!("could not build an object specifier"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // POLL-11: the timeout handed to every Apple Event sent to Spotify.
    #[test]
    fn apple_events_give_up_after_six_seconds() {
        assert_eq!(APPLE_EVENT_TIMEOUT_SECS, 6.0);
    }

    /// Builds descriptors only; nothing is sent to any app.
    #[test]
    fn builds_nested_property_specifiers() {
        autoreleasepool(|_| {
            let track =
                property_specifier(P_CURRENT_TRACK, &NSAppleEventDescriptor::nullDescriptor())
                    .unwrap();
            let spec = property_specifier(P_TRACK_NAME, &track).unwrap();
            assert_eq!(spec.descriptorType(), TYPE_OBJECT_SPECIFIER);
            let seld = spec.descriptorForKeyword(KEY_AE_KEY_DATA).unwrap();
            assert_eq!(seld.typeCodeValue(), P_TRACK_NAME);
            let form = spec.descriptorForKeyword(KEY_AE_KEY_FORM).unwrap();
            assert_eq!(form.enumCodeValue(), FORM_PROPERTY_ID);
            let from = spec.descriptorForKeyword(KEY_AE_CONTAINER).unwrap();
            assert_eq!(from.descriptorType(), TYPE_OBJECT_SPECIFIER);
            let inner = from.descriptorForKeyword(KEY_AE_KEY_DATA).unwrap();
            assert_eq!(inner.typeCodeValue(), P_CURRENT_TRACK);
            assert_eq!(
                from.descriptorForKeyword(KEY_AE_CONTAINER)
                    .unwrap()
                    .descriptorType(),
                TYPE_NULL
            );
        });
    }

    #[test]
    fn missing_value_reads_as_empty_text() {
        autoreleasepool(|_| {
            let missing = NSAppleEventDescriptor::descriptorWithTypeCode(C_MISSING_VALUE);
            assert_eq!(text_of(&missing), "");
            assert_eq!(text_of(&NSAppleEventDescriptor::nullDescriptor()), "");
            let s = NSAppleEventDescriptor::descriptorWithString(&NSString::from_str("Jolene"));
            assert_eq!(text_of(&s), "Jolene");
        });
    }

    #[test]
    fn permission_errors_become_the_bridge_error() {
        let (tx, _rx) = mpsc::channel();
        let player = SpotifyMacPlayer {
            tx,
            changes: Arc::new(watch::Sender::new(0)),
            last_bridge_error: Mutex::new(None),
        };
        let r = player.handle_state_error(&anyhow!("Apple Event error -1743: Not authorized"));
        assert!(!r.transient_error);
        assert_eq!(
            player.last_bridge_error().as_deref(),
            Some(PERMISSION_ERROR)
        );

        let r = player.handle_state_error(&anyhow!("Apple Event error -1712: timed out"));
        assert!(r.transient_error);
        assert_eq!(player.last_bridge_error(), None);
    }

    /// Reads the real Spotify. Sends Apple Events, so macOS may ask for the
    /// Automation permission the first time. Run by hand with Spotify open:
    /// `cargo test -p liner-notes-core reads_real_spotify -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "talks to the real Spotify app"]
    async fn reads_real_spotify() {
        let player = SpotifyMacPlayer::new().unwrap();
        let full = player.get_state().await.unwrap();
        println!("get_state: {full:#?}");
        println!("last bridge error: {:?}", player.last_bridge_error());
        let light = player.get_playback_state().await.unwrap();
        println!("get_playback_state: {light:#?}");
        assert!(!full.transient_error, "read failed: {full:?}");
        if full.state.running {
            // Writes back the volume it just read, so nothing audible changes.
            let vol = full.state.volume.round() as u8;
            player.set_volume(vol).await.unwrap();
            let again = player.get_playback_state().await.unwrap();
            assert_eq!(again.state.volume, full.state.volume);
        }
    }
}
