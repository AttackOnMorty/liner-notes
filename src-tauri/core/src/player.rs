//! The music player Liner Notes speaks over: reading its state and setting its
//! volume. Ported from the reading half of `server/spotify-bridge.ts`.
//!
//! [`PlayerBridge`] is the seam: Spotify on macOS is the only implementation
//! today ([`SpotifyMacPlayer`]), and Apple Music or a Windows player can be added
//! behind the same trait. The ducking and speaking logic that sits on top lives
//! in [`crate::broadcaster`].

mod audio;
mod spotify_reader;

#[cfg(target_os = "macos")]
mod spotify_mac;

use async_trait::async_trait;
use serde::Serialize;
use tokio::sync::watch;

use crate::types::{PlayerState, SpotifyState};

#[cfg(target_os = "macos")]
pub use audio::RodioAudioOut;
pub use audio::{AudioOut, VoiceHandle};
#[cfg(target_os = "macos")]
pub use spotify_mac::SpotifyMacPlayer;

/// Volume reported when the player is not running or a read failed
/// (`volume: 80` in `readState` and `handleStateError`, spotify-bridge.ts).
pub const FALLBACK_VOLUME: f64 = 80.0;

/// A transient read error is ignored until this many arrive in a row
/// (`consecutiveBridgeErrors < 3` in `pollSpotifyOnce`, radio-engine.ts).
pub const TRANSIENT_ERRORS_BEFORE_ACCEPT: u32 = 3;

/// One reading of the player: `SpotifyState & { transientError?: boolean }`
/// returned by `getState` / `getPlaybackState` in spotify-bridge.ts.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerReading {
    pub state: SpotifyState,
    /// The read failed for a reason that may clear up on its own (a timeout,
    /// the player quitting mid-read). `state` then holds the fallback
    /// "running, stopped, volume 80" reading and must not be taken as a pause.
    pub transient_error: bool,
}

impl PlayerReading {
    pub fn ok(state: SpotifyState) -> Self {
        Self {
            state,
            transient_error: false,
        }
    }

    /// The reading `handleStateError` returns: running, stopped, volume 80, no track.
    pub fn fallback(transient_error: bool) -> Self {
        Self {
            state: SpotifyState {
                running: true,
                player_state: PlayerState::Stopped,
                volume: FALLBACK_VOLUME,
                position_sec: 0.0,
                track: None,
            },
            transient_error,
        }
    }
}

/// Whether Liner Notes may control the player (macOS Automation permission).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PlayerAccess {
    /// The player isn't open, so macOS can't be asked yet.
    NotRunning,
    /// The user hasn't answered macOS yet.
    Undecided,
    Allowed,
    /// Refused; only System Settings can turn it back on.
    Denied,
}

/// A music player Liner Notes can read and duck.
#[async_trait]
pub trait PlayerBridge: Send + Sync {
    /// Full reading including the current track (`getState`).
    ///
    /// Implementations turn read failures into a [`PlayerReading`] with
    /// `transient_error` set (or a permission error in [`Self::last_bridge_error`])
    /// as the TS bridge does; `Err` is left for failures the caller cannot read
    /// past, and the broadcaster treats it like the TS `catch` paths.
    async fn get_state(&self) -> anyhow::Result<PlayerReading>;

    /// Cheaper reading of running/state/volume/position, with the last known
    /// track instead of a fresh lookup (`getPlaybackState`).
    async fn get_playback_state(&self) -> anyhow::Result<PlayerReading> {
        self.get_state().await
    }

    /// Sets the player's own volume, 0–100. A no-op if the player is not running.
    async fn set_volume(&self, volume: u8) -> anyhow::Result<()>;

    /// The last user-facing bridge error, e.g. the missing Automation permission
    /// (`getLastBridgeError`). Cleared by the next successful read.
    fn last_bridge_error(&self) -> Option<String>;

    /// Lets macOS ask for the Automation permission on the next read. Until then
    /// an undecided permission reads as a transient error, so the prompt only
    /// appears when the UI is ready to explain it.
    fn allow_permission_prompt(&self) {}

    /// Whether the player may be controlled. With `ask`, macOS asks the user if
    /// they haven't decided yet, and this waits for their answer.
    async fn access(&self, _ask: bool) -> PlayerAccess {
        PlayerAccess::Allowed
    }

    /// Bumped (debounced) whenever the player reports a playback change, so the
    /// engine can poll at once instead of waiting for its next tick
    /// (`onPlaybackHint` in spotify-bridge.ts).
    fn subscribe_changes(&self) -> watch::Receiver<u64>;
}

/// Ignores a transient read error unless it is the third or later in a row, so a
/// single AppleScript timeout is never taken as the user pressing pause
/// (`consecutiveBridgeErrors` in `pollSpotifyOnce`, radio-engine.ts).
#[derive(Debug, Default)]
pub struct TransientErrorFilter {
    consecutive: u32,
}

impl TransientErrorFilter {
    /// Whether the caller should act on this reading.
    pub fn accept(&mut self, reading: &PlayerReading) -> bool {
        if reading.transient_error {
            self.consecutive += 1;
            self.consecutive >= TRANSIENT_ERRORS_BEFORE_ACCEPT
        } else {
            self.consecutive = 0;
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_errors_are_ignored_until_the_third_in_a_row() {
        let mut filter = TransientErrorFilter::default();
        let bad = PlayerReading::fallback(true);
        let good = PlayerReading::ok(SpotifyState::default());

        assert!(!filter.accept(&bad));
        assert!(!filter.accept(&bad));
        assert!(filter.accept(&bad));
        assert!(filter.accept(&bad), "stays accepted while errors continue");
        assert!(filter.accept(&good));
        assert!(!filter.accept(&bad), "a good reading resets the count");
    }

    #[test]
    fn fallback_reading_matches_handle_state_error() {
        let r = PlayerReading::fallback(true);
        assert!(r.transient_error);
        assert!(r.state.running);
        assert_eq!(r.state.player_state, PlayerState::Stopped);
        assert_eq!(r.state.volume, 80.0);
        assert_eq!(r.state.position_sec, 0.0);
        assert!(r.state.track.is_none());
    }
}
