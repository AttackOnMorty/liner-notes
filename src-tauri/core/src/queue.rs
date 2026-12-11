//! Spotify queue lookahead: `GET /me/player/queue`. Port of `fetchUpcomingQueue` in
//! `server/spotify-queue.ts` (the sign-in half lives in `auth`).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use crate::auth::SpotifyAuth;
use crate::types::SpotifyTrack;

pub const SPOTIFY_API_BASE: &str = "https://api.spotify.com/v1";
const QUEUE_TIMEOUT: Duration = Duration::from_secs(5);

#[async_trait]
pub trait QueueSource: Send + Sync {
    /// Up to `limit` upcoming tracks, de-duplicated by artist and title. The engine treats
    /// any failure as an empty queue (as v19 did); the Settings test shows why it failed.
    async fn fetch_upcoming(&self, limit: usize) -> Result<Vec<SpotifyTrack>, QueueError>;
}

/// Why the queue couldn't be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueError {
    /// Spotify answered 403: the account can't use this endpoint (Premium is required).
    Forbidden,
    /// Spotify has no song playing or paused (it answers 204, or no `currently_playing`), and
    /// then it reports an empty queue whatever is queued.
    NothingPlaying,
    /// Not connected, a token that can't be refreshed, a network failure or another status.
    Failed,
}

#[derive(Deserialize)]
struct QueueResponse {
    currently_playing: Option<serde_json::Value>,
    queue: Option<Vec<QueueItem>>,
}

/// True when the body says nothing is playing: empty, or no `currently_playing`.
fn nothing_playing(body: &[u8]) -> bool {
    serde_json::from_slice::<QueueResponse>(body)
        .map(|data| data.currently_playing.map_or(true, |v| v.is_null()))
        .unwrap_or(body.is_empty())
}

#[derive(Deserialize)]
struct QueueItem {
    id: Option<String>,
    name: Option<String>,
    uri: Option<String>,
    duration_ms: Option<f64>,
    artists: Option<Vec<QueueArtist>>,
    album: Option<QueueAlbum>,
}

#[derive(Deserialize)]
struct QueueArtist {
    name: String,
}

#[derive(Deserialize)]
struct QueueAlbum {
    name: Option<String>,
    release_date: Option<String>,
    images: Option<Vec<QueueImage>>,
}

#[derive(Deserialize)]
struct QueueImage {
    url: Option<String>,
}

/// Parses a `/me/player/queue` body into at most `limit` tracks (at least one when any is
/// usable, as in v19). Items without a name or artists (podcast episodes) are skipped.
pub fn parse_queue(body: &[u8], limit: usize) -> Vec<SpotifyTrack> {
    let Ok(data) = serde_json::from_slice::<QueueResponse>(body) else {
        return Vec::new();
    };
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for item in data.queue.unwrap_or_default() {
        let Some(name) = item.name.filter(|n| !n.is_empty()) else {
            continue;
        };
        // Match macOS Spotify AppleScript (`artist of current track` returns the primary artist).
        let Some(artist) = item
            .artists
            .and_then(|a| a.into_iter().next())
            .map(|a| a.name)
        else {
            continue;
        };
        let key = format!("{}::{}", artist.to_lowercase(), name.to_lowercase());
        if !seen.insert(key.clone()) {
            continue;
        }

        let album = item.album;
        let year = album
            .as_ref()
            .and_then(|a| a.release_date.as_deref())
            .and_then(|d| d.get(..4))
            .filter(|y| y.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|y| y.parse().ok());
        unique.push(SpotifyTrack {
            id: item.id.unwrap_or(key),
            name,
            artist,
            album: album
                .as_ref()
                .and_then(|a| a.name.clone())
                .unwrap_or_default(),
            artwork_url: album
                .as_ref()
                .and_then(|a| a.images.as_ref())
                .and_then(|i| i.first())
                .and_then(|i| i.url.clone()),
            spotify_url: item.uri,
            duration_sec: (item.duration_ms.unwrap_or(0.0) / 1000.0).round(),
            year,
            native_subtitle: None,
        });
        if unique.len() >= limit {
            break;
        }
    }
    unique
}

/// Reads the queue with the Spotify token from [`SpotifyAuth`]; a 401 refreshes the token
/// and retries once.
pub struct SpotifyQueue {
    auth: Arc<SpotifyAuth>,
    api_base: String,
    http: reqwest::Client,
}

impl SpotifyQueue {
    pub fn new(auth: Arc<SpotifyAuth>) -> Self {
        Self {
            auth,
            api_base: SPOTIFY_API_BASE.to_string(),
            http: reqwest::Client::new(),
        }
    }

    /// Points at another Web API base URL (tests use a local mock server).
    pub fn with_api_base(mut self, api_base: impl Into<String>) -> Self {
        self.api_base = api_base.into();
        self
    }

    async fn get_queue(&self, token: &str) -> reqwest::Result<reqwest::Response> {
        self.http
            .get(format!("{}/me/player/queue", self.api_base))
            .header("Authorization", format!("Bearer {token}"))
            .timeout(QUEUE_TIMEOUT)
            .send()
            .await
    }
}

#[async_trait]
impl QueueSource for SpotifyQueue {
    async fn fetch_upcoming(&self, limit: usize) -> Result<Vec<SpotifyTrack>, QueueError> {
        let token = self.auth.valid_token().await.ok_or(QueueError::Failed)?;
        let mut res = self.get_queue(&token).await.map_err(|_| QueueError::Failed)?;
        if res.status() == reqwest::StatusCode::UNAUTHORIZED {
            let fresh = self
                .auth
                .refresh_after_unauthorized(&token)
                .await
                .ok_or(QueueError::Failed)?;
            res = self.get_queue(&fresh).await.map_err(|_| QueueError::Failed)?;
        }
        if res.status() == reqwest::StatusCode::FORBIDDEN {
            return Err(QueueError::Forbidden);
        }
        if res.status() == reqwest::StatusCode::NO_CONTENT {
            return Err(QueueError::NothingPlaying);
        }
        if !res.status().is_success() {
            return Err(QueueError::Failed);
        }
        match tokio::time::timeout(QUEUE_TIMEOUT, res.bytes()).await {
            Ok(Ok(body)) if nothing_playing(&body) => Err(QueueError::NothingPlaying),
            Ok(Ok(body)) => Ok(parse_queue(&body, limit)),
            _ => Err(QueueError::Failed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::test_server::{MockServer, Reply};
    use crate::auth::{
        MemoryTokenStore, OAuthTokenRecord, Provider, SpotifyEndpoints, TokenStore,
        SPOTIFY_AUTH_URL,
    };

    fn sample() -> serde_json::Value {
        serde_json::json!({
            "currently_playing": { "name": "Now" },
            "queue": [
                {
                    "id": "1", "name": "Heroes", "uri": "spotify:track:1", "duration_ms": 371_500,
                    "artists": [{ "name": "David Bowie" }, { "name": "Brian Eno" }],
                    "album": { "name": "\"Heroes\"", "release_date": "1977-10-14",
                               "images": [{ "url": "https://i.scdn.co/big" }, { "url": "https://i.scdn.co/small" }] }
                },
                { "id": "dup", "name": "HEROES", "artists": [{ "name": "david bowie" }] },
                { "id": "ep", "name": "A podcast episode", "show": { "name": "Show" } },
                { "name": "", "artists": [{ "name": "Nobody" }] },
                {
                    "name": "夜に駆ける", "duration_ms": 261_000,
                    "artists": [{ "name": "YOASOBI" }],
                    "album": { "name": "THE BOOK", "release_date": "20xx" }
                },
                { "id": "4", "name": "Fourth", "artists": [{ "name": "X" }], "album": { "release_date": "2001" } }
            ]
        })
    }

    #[test]
    fn parses_a_queue_payload() {
        let tracks = parse_queue(sample().to_string().as_bytes(), 3);
        assert_eq!(tracks.len(), 3);
        assert_eq!(
            tracks[0],
            SpotifyTrack {
                id: "1".into(),
                name: "Heroes".into(),
                artist: "David Bowie".into(),
                album: "\"Heroes\"".into(),
                artwork_url: Some("https://i.scdn.co/big".into()),
                spotify_url: Some("spotify:track:1".into()),
                duration_sec: 372.0,
                year: Some(1977),
                native_subtitle: None,
            }
        );
        // No id falls back to the de-dup key; a non-numeric date gives no year.
        assert_eq!(tracks[1].id, "yoasobi::夜に駆ける");
        assert_eq!(tracks[1].duration_sec, 261.0);
        assert_eq!(tracks[1].year, None);
        assert_eq!(tracks[1].artwork_url, None);
        assert_eq!(tracks[2].album, "");
        assert_eq!(tracks[2].year, Some(2001));

        assert_eq!(parse_queue(sample().to_string().as_bytes(), 4).len(), 3);
        assert_eq!(parse_queue(b"{}", 4), vec![]);
        assert_eq!(parse_queue(b"not json", 4), vec![]);
    }

    fn spotify_record(access: &str, expires_at: Option<i64>) -> OAuthTokenRecord {
        OAuthTokenRecord {
            provider: Provider::Spotify,
            access_token: access.into(),
            refresh_token: Some("sr".into()),
            expires_at,
            client_id: Some("my-client".into()),
            email: None,
            raw_json: None,
            updated_at: "2026-12-10T00:00:00.000Z".into(),
        }
    }

    async fn setup(server: &MockServer) -> (SpotifyQueue, Arc<MemoryTokenStore>) {
        let store = Arc::new(MemoryTokenStore::default());
        let auth = Arc::new(SpotifyAuth::with_endpoints(
            store.clone(),
            SpotifyEndpoints {
                authorize_url: SPOTIFY_AUTH_URL.into(),
                token_url: server.url("/api/token"),
            },
        ));
        (
            SpotifyQueue::new(auth).with_api_base(server.url("/v1")),
            store,
        )
    }

    #[tokio::test]
    async fn refreshes_the_token_on_401_and_retries() {
        let body = sample();
        let server = MockServer::start(move |req| match req.target.as_str() {
            "/api/token" => Reply::json(200, serde_json::json!({ "access_token": "fresh", "expires_in": 3600 })),
            "/v1/me/player/queue" if req.header("authorization") == Some("Bearer fresh") => Reply::json(200, body.clone()),
            _ => Reply::json(401, serde_json::json!({ "error": { "status": 401, "message": "The access token expired" } })),
        })
        .await;
        let (queue, store) = setup(&server).await;
        store.save(&spotify_record(
            "stale",
            Some(crate::auth::now_ms() + 3_600_000),
        ));

        let tracks = queue.fetch_upcoming(4).await.unwrap();
        assert_eq!(tracks.len(), 3);
        let targets: Vec<String> = server.requests().iter().map(|r| r.target.clone()).collect();
        assert_eq!(
            targets,
            ["/v1/me/player/queue", "/api/token", "/v1/me/player/queue"]
        );
        assert_eq!(
            server.requests()[0].header("authorization"),
            Some("Bearer stale")
        );
        let rec = store.get(Provider::Spotify).unwrap();
        assert_eq!(rec.access_token, "fresh");
        assert_eq!(rec.refresh_token.as_deref(), Some("sr"));
    }

    #[tokio::test]
    async fn failures_are_reported() {
        let server = MockServer::start(|req| match req.target.as_str() {
            "/api/token" => Reply::text(400, "invalid_grant"),
            _ => Reply::text(401, "nope"),
        })
        .await;
        let (queue, store) = setup(&server).await;
        assert_eq!(queue.fetch_upcoming(4).await, Err(QueueError::Failed)); // not connected
        assert!(server.requests().is_empty());

        store.save(&spotify_record("stale", None));
        assert_eq!(queue.fetch_upcoming(4).await, Err(QueueError::Failed));
        assert_eq!(server.requests().len(), 2); // queue (401) + refresh (400), no retry
        assert!(store.get(Provider::Spotify).is_some()); // v19 never deleted Spotify tokens on refresh failure
    }

    #[tokio::test]
    async fn a_403_says_the_account_is_not_allowed() {
        let server = MockServer::start(|_| {
            Reply::json(403, serde_json::json!({ "error": { "status": 403, "message": "Premium required" } }))
        })
        .await;
        let (queue, store) = setup(&server).await;
        store.save(&spotify_record("ok", Some(crate::auth::now_ms() + 3_600_000)));
        assert_eq!(queue.fetch_upcoming(4).await, Err(QueueError::Forbidden));
    }

    #[tokio::test]
    async fn an_idle_player_is_nothing_playing_not_an_empty_queue() {
        let server = MockServer::start(|req| match req.header("authorization") {
            Some("Bearer idle") => Reply::json(200, serde_json::json!({ "currently_playing": null, "queue": [] })),
            _ => Reply::text(204, ""),
        })
        .await;
        let (queue, store) = setup(&server).await;
        let later = Some(crate::auth::now_ms() + 3_600_000);
        store.save(&spotify_record("paused", later));
        assert_eq!(queue.fetch_upcoming(4).await, Err(QueueError::NothingPlaying));
        store.save(&spotify_record("idle", later));
        assert_eq!(queue.fetch_upcoming(4).await, Err(QueueError::NothingPlaying));
    }
}
