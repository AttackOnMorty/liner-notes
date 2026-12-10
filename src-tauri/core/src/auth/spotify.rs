//! Spotify Web API sign-in (PKCE with the user's own client id) and token refresh.
//! Port of the OAuth half of `server/spotify-queue.ts`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;

use super::{
    expires_at, form_body, iso_now, keys, new_pkce, non_empty, now_ms, random_base64_url,
    AuthError, AuthorizationRequest, OAuthTokenRecord, Provider, TokenStore,
};

pub const SPOTIFY_AUTH_URL: &str = "https://accounts.spotify.com/authorize";
pub const SPOTIFY_TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
pub const SPOTIFY_SCOPES: &str = "user-read-playback-state user-read-currently-playing";
/// Refresh when the access token has less than this long left.
pub const SPOTIFY_REFRESH_MARGIN_MS: i64 = 90_000;
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(8);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Debug, Clone)]
pub struct SpotifyEndpoints {
    pub authorize_url: String,
    pub token_url: String,
}

impl Default for SpotifyEndpoints {
    fn default() -> Self {
        Self {
            authorize_url: SPOTIFY_AUTH_URL.to_string(),
            token_url: SPOTIFY_TOKEN_URL.to_string(),
        }
    }
}

struct PendingSpotifyPkce {
    verifier: String,
    client_id: String,
    redirect_uri: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<f64>,
}

pub struct SpotifyAuth {
    store: Arc<dyn TokenStore>,
    endpoints: SpotifyEndpoints,
    http: reqwest::Client,
    pending: Mutex<HashMap<String, PendingSpotifyPkce>>,
    refresh_lock: tokio::sync::Mutex<()>,
}

impl SpotifyAuth {
    pub fn new(store: Arc<dyn TokenStore>) -> Self {
        Self::with_endpoints(store, SpotifyEndpoints::default())
    }

    pub fn with_endpoints(store: Arc<dyn TokenStore>, endpoints: SpotifyEndpoints) -> Self {
        Self {
            store,
            endpoints,
            http: reqwest::Client::new(),
            pending: Mutex::new(HashMap::new()),
            refresh_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Saves the client id the user pasted (v19 did this when "Connect" was pressed).
    pub fn remember_client_id(&self, client_id: &str) {
        self.store
            .set_value(keys::SPOTIFY_CLIENT_ID, Some(client_id.trim()));
    }

    pub fn create_authorization_url(
        &self,
        client_id: &str,
        redirect_uri: &str,
    ) -> AuthorizationRequest {
        let client_id = client_id.trim();
        let (verifier, challenge) = new_pkce();
        let state = random_base64_url(18);

        self.pending.lock().unwrap().insert(
            state.clone(),
            PendingSpotifyPkce {
                verifier,
                client_id: client_id.to_string(),
                redirect_uri: redirect_uri.to_string(),
            },
        );

        let params = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("scope", SPOTIFY_SCOPES)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge)
            .append_pair("state", &state)
            .finish();
        AuthorizationRequest {
            auth_url: format!("{}?{}", self.endpoints.authorize_url, params),
            state,
        }
    }

    pub async fn handle_callback(&self, code: &str, state: &str) -> Result<(), AuthError> {
        let entry = self
            .pending
            .lock()
            .unwrap()
            .remove(state)
            .ok_or(AuthError::InvalidState(
                "Invalid or expired Spotify OAuth state.",
            ))?;

        let body = form_body(&[
            ("grant_type", "authorization_code"),
            ("client_id", &entry.client_id),
            ("code", code),
            ("redirect_uri", &entry.redirect_uri),
            ("code_verifier", &entry.verifier),
        ]);
        let res = self
            .http
            .post(&self.endpoints.token_url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .timeout(EXCHANGE_TIMEOUT)
            .send()
            .await?;
        if !res.status().is_success() {
            return Err(AuthError::SpotifyExchange(res.status().as_u16()));
        }
        let data: TokenResponse = res.json().await?;
        self.store.save(&OAuthTokenRecord {
            provider: Provider::Spotify,
            access_token: data.access_token,
            refresh_token: data.refresh_token,
            expires_at: expires_at(data.expires_in),
            client_id: Some(entry.client_id),
            email: None,
            raw_json: None,
            updated_at: iso_now(),
        });
        Ok(())
    }

    /// The access token, refreshed when under 90 s from expiry. A failed refresh keeps the old
    /// token while it is still valid. `None` when not connected or expired.
    pub async fn valid_token(&self) -> Option<String> {
        let token = self.store.get(Provider::Spotify)?;
        let now = now_ms();
        let expired = token.expires_at.is_some_and(|e| e <= now);
        let expiring_soon = token
            .expires_at
            .is_some_and(|e| e - now < SPOTIFY_REFRESH_MARGIN_MS);

        if let (true, Some(refresh_token), Some(client_id)) = (
            expiring_soon,
            non_empty(token.refresh_token.clone()),
            non_empty(token.client_id.clone()),
        ) {
            let _guard = self.refresh_lock.lock().await;
            // Another caller refreshed while we waited.
            if let Some(current) = self.store.get(Provider::Spotify) {
                if current.access_token != token.access_token {
                    return Some(current.access_token);
                }
            }
            return match self.refresh(&refresh_token, &client_id).await {
                Ok(access_token) => Some(access_token),
                Err(_) => (!expired).then_some(token.access_token),
            };
        }

        (!expired).then_some(token.access_token)
    }

    /// After the API answered 401 to `rejected_token`: refresh once and return the new token.
    pub async fn refresh_after_unauthorized(&self, rejected_token: &str) -> Option<String> {
        let _guard = self.refresh_lock.lock().await;
        let token = self.store.get(Provider::Spotify)?;
        if token.access_token != rejected_token {
            return Some(token.access_token);
        }
        let refresh_token = non_empty(token.refresh_token)?;
        let client_id = non_empty(token.client_id)?;
        self.refresh(&refresh_token, &client_id).await.ok()
    }

    async fn refresh(&self, refresh_token: &str, client_id: &str) -> Result<String, AuthError> {
        let body = form_body(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", refresh_token),
        ]);
        let res = self
            .http
            .post(&self.endpoints.token_url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .timeout(REFRESH_TIMEOUT)
            .send()
            .await?;
        if !res.status().is_success() {
            return Err(AuthError::RefreshRejected(res.status().as_u16()));
        }
        let data: TokenResponse = res.json().await?;
        self.store.save(&OAuthTokenRecord {
            provider: Provider::Spotify,
            access_token: data.access_token.clone(),
            refresh_token: Some(
                data.refresh_token
                    .unwrap_or_else(|| refresh_token.to_string()),
            ),
            expires_at: expires_at(data.expires_in),
            client_id: Some(client_id.to_string()),
            email: None,
            raw_json: None,
            updated_at: iso_now(),
        });
        Ok(data.access_token)
    }

    pub fn disconnect(&self) {
        self.store.delete(Provider::Spotify);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::test_server::{MockServer, Reply};
    use crate::auth::{pkce_challenge, MemoryTokenStore};

    #[tokio::test]
    async fn pkce_sign_in_exchange_refresh_and_disconnect() {
        let server = MockServer::start(|req| {
            let grant = req.form().into_iter().find(|(k, _)| k == "grant_type").unwrap().1;
            if grant == "authorization_code" {
                Reply::json(200, serde_json::json!({ "access_token": "sp-1", "refresh_token": "sr-1", "expires_in": 60 }))
            } else {
                Reply::json(200, serde_json::json!({ "access_token": "sp-2", "expires_in": 3600 }))
            }
        })
        .await;
        let store = Arc::new(MemoryTokenStore::default());
        let auth = SpotifyAuth::with_endpoints(
            store.clone(),
            SpotifyEndpoints {
                authorize_url: SPOTIFY_AUTH_URL.into(),
                token_url: server.url("/api/token"),
            },
        );
        let redirect = "http://127.0.0.1:47821/oauth/spotify/callback";

        let req = auth.create_authorization_url(" my-client ", redirect);
        let url = url::Url::parse(&req.auth_url).unwrap();
        assert_eq!(url.as_str().split('?').next().unwrap(), SPOTIFY_AUTH_URL);
        let q: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        let get = |k: &str| q.iter().find(|(key, _)| key == k).unwrap().1.clone();
        assert_eq!(get("client_id"), "my-client");
        assert_eq!(
            get("scope"),
            "user-read-playback-state user-read-currently-playing"
        );
        assert_eq!(get("redirect_uri"), redirect);
        assert_eq!(get("code_challenge_method"), "S256");
        assert_eq!(get("state"), req.state);
        assert_eq!(req.state.len(), 24); // 18 bytes

        auth.handle_callback("code-1", &req.state).await.unwrap();
        let form = server.requests()[0].form();
        let verifier = &form.iter().find(|(k, _)| k == "code_verifier").unwrap().1;
        assert_eq!(pkce_challenge(verifier), get("code_challenge"));
        assert_eq!(
            form.iter().find(|(k, _)| k == "client_id").unwrap().1,
            "my-client"
        );
        let rec = store.get(Provider::Spotify).unwrap();
        assert_eq!(rec.access_token, "sp-1");
        assert_eq!(rec.client_id.as_deref(), Some("my-client"));

        // 60 s left is inside the 90 s margin: refresh.
        assert_eq!(auth.valid_token().await.as_deref(), Some("sp-2"));
        let rec = store.get(Provider::Spotify).unwrap();
        assert_eq!(rec.refresh_token.as_deref(), Some("sr-1"));
        assert_eq!(server.requests().len(), 2);
        // Now an hour left: no refresh.
        assert_eq!(auth.valid_token().await.as_deref(), Some("sp-2"));
        assert_eq!(server.requests().len(), 2);

        assert!(auth.handle_callback("code-1", &req.state).await.is_err());
        auth.disconnect();
        assert!(auth.valid_token().await.is_none());
    }
}
