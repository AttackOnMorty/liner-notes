//! `readState` from the persistent JXA worker in server/spotify-bridge.ts, kept
//! apart from Apple Events so the running check and the track-metadata cache can
//! be tested without Spotify.

// Only the macOS player and the tests use this module.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use anyhow::Result;

use super::FALLBACK_VOLUME;
use crate::types::{PlayerState, SpotifyState, SpotifyTrack};

/// Spotify reports `duration` in milliseconds although its dictionary says
/// seconds; anything above this is treated as ms (`rawDur > 10000 ? rawDur / 1000
/// : rawDur` in readState).
pub(crate) const DURATION_MS_THRESHOLD: f64 = 10_000.0;

/// A text property of Spotify's current track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackField {
    Id,
    Name,
    Artist,
    Album,
    ArtworkUrl,
    SpotifyUrl,
}

/// The scripting calls `readState` makes. Each one is a single Apple Event in
/// the macOS implementation.
pub(crate) trait SpotifyScripting {
    /// `sp.running()`: checks without launching Spotify.
    fn is_running(&mut self) -> bool;
    /// `player state`, already mapped: anything but playing/paused is stopped.
    fn player_state(&mut self) -> Result<PlayerState>;
    /// `sound volume` (`Number(p.soundVolume) || 0`).
    fn sound_volume(&mut self) -> Result<f64>;
    /// `player position` in seconds.
    fn player_position(&mut self) -> Result<f64>;
    /// A text property of the current track; a missing value reads as "".
    fn track_text(&mut self, field: TrackField) -> Result<String>;
    /// `duration` of the current track as reported (usually ms).
    fn track_duration(&mut self) -> Result<f64>;
}

/// The worker's `lastTrackId` / `lastTrackMeta`: track metadata is fetched once
/// per track id and reused until the id changes.
#[derive(Debug, Default)]
pub(crate) struct TrackCache {
    last_track_id: String,
    last_meta: Option<SpotifyTrack>,
}

impl TrackCache {
    fn clear(&mut self) {
        self.last_track_id.clear();
        self.last_meta = None;
    }
}

/// `Number(x.toFixed(1))`.
pub(crate) fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn non_empty(s: String) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// `readState(includeTrack)`: `include_track` is the `state` op, otherwise the
/// lighter `playback` op that returns the cached track.
pub(crate) fn read_state(
    s: &mut impl SpotifyScripting,
    cache: &mut TrackCache,
    include_track: bool,
) -> Result<SpotifyState> {
    if !s.is_running() {
        cache.clear();
        return Ok(SpotifyState {
            running: false,
            player_state: PlayerState::Stopped,
            volume: FALLBACK_VOLUME,
            position_sec: 0.0,
            track: None,
        });
    }
    let player_state = s.player_state()?;
    let volume = s.sound_volume()?;
    let position_sec = round1(s.player_position()?);
    let reading = |track| SpotifyState {
        running: true,
        player_state,
        volume,
        position_sec,
        track,
    };

    if player_state == PlayerState::Stopped {
        cache.clear();
        return Ok(reading(None));
    }
    if !include_track {
        return Ok(reading(cache.last_meta.clone()));
    }

    let id = s.track_text(TrackField::Id)?;
    if id.is_empty() {
        return Ok(reading(None));
    }
    if id != cache.last_track_id || cache.last_meta.is_none() {
        let artwork_url = s.track_text(TrackField::ArtworkUrl).unwrap_or_default();
        let spotify_url = s.track_text(TrackField::SpotifyUrl).unwrap_or_default();
        let raw_dur = s.track_duration()?;
        let duration_sec = if raw_dur > DURATION_MS_THRESHOLD {
            raw_dur / 1000.0
        } else {
            raw_dur
        };
        let name = s.track_text(TrackField::Name)?;
        if name.is_empty() {
            return Ok(reading(None));
        }
        // Read everything before touching the cache, so a failed read never
        // leaves a new id paired with the previous track's metadata.
        let artist = s.track_text(TrackField::Artist)?;
        let album = s.track_text(TrackField::Album)?;
        cache.last_track_id = id.clone();
        cache.last_meta = Some(SpotifyTrack {
            id,
            name,
            artist,
            album,
            artwork_url: non_empty(artwork_url),
            spotify_url: non_empty(spotify_url),
            duration_sec: round1(duration_sec),
            year: None,
            native_subtitle: None,
        });
    }
    Ok(reading(cache.last_meta.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    struct FakeSpotify {
        running: bool,
        state: PlayerState,
        volume: f64,
        position: f64,
        id: String,
        name: String,
        duration: f64,
        artwork_fails: bool,
        metadata_reads: usize,
    }

    impl FakeSpotify {
        fn playing(id: &str) -> Self {
            Self {
                running: true,
                state: PlayerState::Playing,
                volume: 72.0,
                position: 12.345,
                id: id.into(),
                name: "Song".into(),
                duration: 215_400.0,
                artwork_fails: false,
                metadata_reads: 0,
            }
        }
    }

    impl SpotifyScripting for FakeSpotify {
        fn is_running(&mut self) -> bool {
            self.running
        }
        fn player_state(&mut self) -> Result<PlayerState> {
            Ok(self.state)
        }
        fn sound_volume(&mut self) -> Result<f64> {
            Ok(self.volume)
        }
        fn player_position(&mut self) -> Result<f64> {
            Ok(self.position)
        }
        fn track_text(&mut self, field: TrackField) -> Result<String> {
            Ok(match field {
                TrackField::Id => self.id.clone(),
                TrackField::Name => {
                    self.metadata_reads += 1;
                    self.name.clone()
                }
                TrackField::Artist => "Artist".into(),
                TrackField::Album => "Album".into(),
                TrackField::ArtworkUrl if self.artwork_fails => return Err(anyhow!("no art")),
                TrackField::ArtworkUrl => "https://i.scdn.co/image/x".into(),
                TrackField::SpotifyUrl => String::new(),
            })
        }
        fn track_duration(&mut self) -> Result<f64> {
            Ok(self.duration)
        }
    }

    #[test]
    fn not_running_reads_as_stopped_at_volume_80() {
        let mut s = FakeSpotify::playing("a");
        s.running = false;
        let state = read_state(&mut s, &mut TrackCache::default(), true).unwrap();
        assert!(!state.running);
        assert_eq!(state.player_state, PlayerState::Stopped);
        assert_eq!(state.volume, 80.0);
        assert!(state.track.is_none());
    }

    #[test]
    fn reads_track_and_converts_ms_duration() {
        let mut s = FakeSpotify::playing("spotify:track:a");
        let state = read_state(&mut s, &mut TrackCache::default(), true).unwrap();
        assert_eq!(state.position_sec, 12.3);
        assert_eq!(state.volume, 72.0);
        let t = state.track.unwrap();
        assert_eq!(t.id, "spotify:track:a");
        assert_eq!(t.duration_sec, 215.4);
        assert_eq!(t.artwork_url.as_deref(), Some("https://i.scdn.co/image/x"));
        assert_eq!(t.spotify_url, None, "empty spotify url becomes undefined");
    }

    #[test]
    fn short_duration_is_taken_as_seconds() {
        let mut s = FakeSpotify::playing("a");
        s.duration = 9_999.0;
        let state = read_state(&mut s, &mut TrackCache::default(), true).unwrap();
        assert_eq!(state.track.unwrap().duration_sec, 9_999.0);
    }

    #[test]
    fn metadata_is_cached_until_the_track_id_changes() {
        let mut s = FakeSpotify::playing("a");
        let mut cache = TrackCache::default();
        read_state(&mut s, &mut cache, true).unwrap();
        read_state(&mut s, &mut cache, true).unwrap();
        assert_eq!(s.metadata_reads, 1);

        s.id = "b".into();
        s.name = "Other".into();
        let state = read_state(&mut s, &mut cache, true).unwrap();
        assert_eq!(s.metadata_reads, 2);
        assert_eq!(state.track.unwrap().name, "Other");
    }

    #[test]
    fn playback_op_returns_the_cached_track_without_reading_it() {
        let mut s = FakeSpotify::playing("a");
        let mut cache = TrackCache::default();
        assert!(read_state(&mut s, &mut cache, false)
            .unwrap()
            .track
            .is_none());
        read_state(&mut s, &mut cache, true).unwrap();
        s.id = "b".into();
        let state = read_state(&mut s, &mut cache, false).unwrap();
        assert_eq!(state.track.unwrap().id, "a");
        assert_eq!(s.metadata_reads, 1);
    }

    #[test]
    fn stopping_or_quitting_clears_the_cache() {
        let mut s = FakeSpotify::playing("a");
        let mut cache = TrackCache::default();
        read_state(&mut s, &mut cache, true).unwrap();
        s.state = PlayerState::Stopped;
        assert!(read_state(&mut s, &mut cache, true)
            .unwrap()
            .track
            .is_none());
        s.state = PlayerState::Playing;
        read_state(&mut s, &mut cache, true).unwrap();
        assert_eq!(s.metadata_reads, 2);
    }

    #[test]
    fn missing_name_or_id_gives_no_track_and_no_cache() {
        let mut s = FakeSpotify::playing("");
        let mut cache = TrackCache::default();
        assert!(read_state(&mut s, &mut cache, true)
            .unwrap()
            .track
            .is_none());
        s.id = "a".into();
        s.name = String::new();
        assert!(read_state(&mut s, &mut cache, true)
            .unwrap()
            .track
            .is_none());
        s.name = "Song".into();
        assert!(read_state(&mut s, &mut cache, true)
            .unwrap()
            .track
            .is_some());
    }

    #[test]
    fn artwork_failure_is_tolerated() {
        let mut s = FakeSpotify::playing("a");
        s.artwork_fails = true;
        let t = read_state(&mut s, &mut TrackCache::default(), true)
            .unwrap()
            .track
            .unwrap();
        assert_eq!(t.artwork_url, None);
    }
}
