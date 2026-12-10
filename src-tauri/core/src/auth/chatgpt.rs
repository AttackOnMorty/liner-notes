//! "Sign in with ChatGPT": OAuth 2.0 + PKCE with loopback Dynamic Client Registration
//! (`dynamic_agent_client` -> issued `oaiapp_...` client id). Port of `server/chatgpt-auth.ts`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;

use super::{
    decode_jwt_payload, expires_at, form_body, iso_now, keys, new_pkce, non_empty, now_ms,
    random_base64_url, AuthError, AuthorizationRequest, OAuthTokenRecord, Provider, TokenStore,
};
use crate::types::OpenAiAuthMode;

pub const OPENAI_AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
pub const OPENAI_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
pub const OPENAI_RESOURCE: &str = "https://api.openai.com/v1";
pub const OPENAI_SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
pub const DYNAMIC_CLIENT_ID: &str = "dynamic_agent_client";
/// Refresh when the access token has less than this long left.
pub const CHATGPT_REFRESH_MARGIN_MS: i64 = 120_000;
const PENDING_TTL_MS: i64 = 15 * 60_000;
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(10);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone)]
pub struct ChatGptEndpoints {
    pub authorize_url: String,
    pub token_url: String,
}

impl Default for ChatGptEndpoints {
    fn default() -> Self {
        Self {
            authorize_url: OPENAI_AUTHORIZE_URL.to_string(),
            token_url: OPENAI_TOKEN_URL.to_string(),
        }
    }
}

/// A bearer token for the OpenAI API and where it came from
/// (`ChatgptOauth` or `ApiKey`; never `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bearer {
    pub token: String,
    pub mode: OpenAiAuthMode,
}

struct PendingPkce {
    verifier: String,
    client_id: String,
    redirect_uri: String,
    created_at: i64,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<f64>,
}

pub struct ChatGptAuth {
    store: Arc<dyn TokenStore>,
    endpoints: ChatGptEndpoints,
    http: reqwest::Client,
    pending: Mutex<HashMap<String, PendingPkce>>,
    refresh_lock: tokio::sync::Mutex<()>,
}

impl ChatGptAuth {
    pub fn new(store: Arc<dyn TokenStore>) -> Self {
        Self::with_endpoints(store, ChatGptEndpoints::default())
    }

    pub fn with_endpoints(store: Arc<dyn TokenStore>, endpoints: ChatGptEndpoints) -> Self {
        Self {
            store,
            endpoints,
            http: reqwest::Client::new(),
            pending: Mutex::new(HashMap::new()),
            refresh_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn get_or_create_host_id(&self) -> String {
        if let Some(existing) = self.store.get_value(keys::CHATGPT_EXT_AGENT_HOST_ID) {
            if existing.starts_with("urn:uuid:") {
                return existing;
            }
        }
        let generated = format!("urn:uuid:{}", uuid::Uuid::new_v4());
        self.store
            .set_value(keys::CHATGPT_EXT_AGENT_HOST_ID, Some(&generated));
        generated
    }

    /// The authorize URL for a sign-in whose callback lands on `callback_url`.
    pub fn create_authorization_url(&self, callback_url: &str) -> AuthorizationRequest {
        let (verifier, challenge) = new_pkce();
        let state = random_base64_url(24);
        let nonce = random_base64_url(18);

        let saved_client_id = non_empty(self.store.get_value(keys::CHATGPT_DYNAMIC_CLIENT_ID))
            .unwrap_or_else(|| DYNAMIC_CLIENT_ID.to_string());
        let host_id = self.get_or_create_host_id();

        {
            let mut pending = self.pending.lock().unwrap();
            let now = now_ms();
            pending.insert(
                state.clone(),
                PendingPkce {
                    verifier,
                    client_id: saved_client_id.clone(),
                    redirect_uri: callback_url.to_string(),
                    created_at: now,
                },
            );
            pending.retain(|_, v| now - v.created_at <= PENDING_TTL_MS);
        }

        let mut params = url::form_urlencoded::Serializer::new(String::new());
        params
            .append_pair("response_type", "code")
            .append_pair("client_id", &saved_client_id)
            .append_pair("ext_agent_host_id", &host_id)
            .append_pair("redirect_uri", callback_url)
            .append_pair("scope", OPENAI_SCOPES)
            .append_pair("resource", OPENAI_RESOURCE)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("nonce", &nonce);
        if saved_client_id == DYNAMIC_CLIENT_ID {
            params.append_pair("agent_name_hint", "Liner Notes");
        }

        AuthorizationRequest {
            auth_url: format!("{}?{}", self.endpoints.authorize_url, params.finish()),
            state,
        }
    }

    /// Exchanges the callback's code for tokens and saves them. Returns the account email if known.
    pub async fn handle_callback(
        &self,
        code: &str,
        state: &str,
        returned_client_id: Option<&str>,
    ) -> Result<Option<String>, AuthError> {
        let entry = self
            .pending
            .lock()
            .unwrap()
            .remove(state)
            .ok_or(AuthError::InvalidState(
                "Invalid or expired OAuth state. Please try signing in again.",
            ))?;

        let effective_client_id = returned_client_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(entry.client_id);
        if !effective_client_id.is_empty() && effective_client_id != DYNAMIC_CLIENT_ID {
            self.store
                .set_value(keys::CHATGPT_DYNAMIC_CLIENT_ID, Some(&effective_client_id));
        }

        let body = form_body(&[
            ("grant_type", "authorization_code"),
            ("client_id", &effective_client_id),
            ("code", code),
            ("redirect_uri", &entry.redirect_uri),
            ("code_verifier", &entry.verifier),
            ("resource", OPENAI_RESOURCE),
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
            let status = res.status().as_u16();
            let body = res.text().await.unwrap_or_default();
            return Err(AuthError::ChatGptExchange { status, body });
        }
        let data: TokenResponse = res.json().await?;

        let claims = match non_empty(data.id_token) {
            Some(id_token) => decode_jwt_payload(&id_token),
            None => decode_jwt_payload(&data.access_token),
        };
        let email =
            claims.and_then(|c| c.get("email").and_then(|e| e.as_str()).map(str::to_string));

        self.store.save(&OAuthTokenRecord {
            provider: Provider::Chatgpt,
            access_token: data.access_token,
            refresh_token: data.refresh_token,
            expires_at: expires_at(data.expires_in),
            client_id: Some(effective_client_id),
            email: email.clone(),
            raw_json: Some(serde_json::json!({ "scope": OPENAI_SCOPES }).to_string()),
            updated_at: iso_now(),
        });
        Ok(email)
    }

    /// A usable OpenAI bearer: the ChatGPT token (refreshed when under two minutes from expiry),
    /// else the saved OpenAI API key, else `None`. Port of `getValidBearerToken`.
    pub async fn valid_bearer(&self) -> Option<Bearer> {
        if let Some(oauth) = self.store.get(Provider::Chatgpt) {
            let now = now_ms();
            let expired = oauth.expires_at.is_some_and(|e| e <= now);
            let expiring_soon = oauth
                .expires_at
                .is_some_and(|e| e - now < CHATGPT_REFRESH_MARGIN_MS);
            let oauth_bearer = |token: String| Bearer {
                token,
                mode: OpenAiAuthMode::ChatgptOauth,
            };

            match non_empty(oauth.refresh_token.clone()) {
                Some(refresh_token) if expiring_soon => {
                    let client_id = non_empty(oauth.client_id.clone())
                        .or_else(|| {
                            non_empty(self.store.get_value(keys::CHATGPT_DYNAMIC_CLIENT_ID))
                        })
                        .unwrap_or_else(|| DYNAMIC_CLIENT_ID.to_string());
                    match self
                        .refresh_single_flight(&oauth.access_token, &refresh_token, &client_id)
                        .await
                    {
                        Ok(token) => return Some(oauth_bearer(token)),
                        Err(AuthError::RefreshRejected(400 | 401)) => {
                            self.store.delete(Provider::Chatgpt)
                        }
                        Err(_) if !expired => return Some(oauth_bearer(oauth.access_token)),
                        Err(_) => {}
                    }
                }
                _ if !expired => return Some(oauth_bearer(oauth.access_token)),
                _ => {}
            }
        }

        non_empty(self.store.get_value(keys::OPENAI_API_KEY)).map(|token| Bearer {
            token,
            mode: OpenAiAuthMode::ApiKey,
        })
    }

    /// One refresh at a time: a caller that waited behind another refresh reuses its result.
    async fn refresh_single_flight(
        &self,
        seen_access_token: &str,
        refresh_token: &str,
        client_id: &str,
    ) -> Result<String, AuthError> {
        let _guard = self.refresh_lock.lock().await;
        match self.store.get(Provider::Chatgpt) {
            // The refresh we waited on was rejected and signed out.
            None => return Err(AuthError::RefreshRejected(401)),
            Some(current) if current.access_token != seen_access_token => {
                return Ok(current.access_token)
            }
            Some(_) => {}
        }
        self.refresh(refresh_token, client_id).await
    }

    async fn refresh(&self, refresh_token: &str, client_id: &str) -> Result<String, AuthError> {
        let body = form_body(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", refresh_token),
            ("resource", OPENAI_RESOURCE),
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

        let existing = self.store.get(Provider::Chatgpt);
        self.store.save(&OAuthTokenRecord {
            provider: Provider::Chatgpt,
            access_token: data.access_token.clone(),
            refresh_token: Some(
                data.refresh_token
                    .unwrap_or_else(|| refresh_token.to_string()),
            ),
            expires_at: expires_at(data.expires_in),
            client_id: Some(client_id.to_string()),
            email: existing.and_then(|e| e.email),
            raw_json: None,
            updated_at: iso_now(),
        });
        Ok(data.access_token)
    }

    pub fn sign_out(&self) {
        self.store.delete(Provider::Chatgpt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::test_server::{MockServer, Reply};
    use crate::auth::{base64_url, pkce_challenge, MemoryTokenStore};
    use std::collections::HashMap as Map;

    fn query(url: &str) -> Map<String, String> {
        url::Url::parse(url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    fn auth_with(store: Arc<MemoryTokenStore>, server: &MockServer) -> ChatGptAuth {
        ChatGptAuth::with_endpoints(
            store,
            ChatGptEndpoints {
                authorize_url: OPENAI_AUTHORIZE_URL.to_string(),
                token_url: server.url("/token"),
            },
        )
    }

    fn token_record(access: &str, expires_at: Option<i64>) -> OAuthTokenRecord {
        OAuthTokenRecord {
            provider: Provider::Chatgpt,
            access_token: access.to_string(),
            refresh_token: Some("refresh-1".to_string()),
            expires_at,
            client_id: Some("oaiapp_issued".to_string()),
            email: Some("me@example.com".to_string()),
            raw_json: None,
            updated_at: iso_now(),
        }
    }

    #[test]
    fn builds_a_valid_loopback_dynamic_client_registration_authorization_url() {
        let store = Arc::new(MemoryTokenStore::default());
        let auth = ChatGptAuth::new(store.clone());

        let req = auth.create_authorization_url("http://127.0.0.1:47821/oauth/chatgpt/callback");
        let parsed = url::Url::parse(&req.auth_url).unwrap();
        assert_eq!(
            parsed.origin().ascii_serialization(),
            "https://auth.openai.com"
        );
        assert_eq!(parsed.path(), "/api/accounts/authorize");
        let q = query(&req.auth_url);
        assert_eq!(q["client_id"], "dynamic_agent_client");
        assert_eq!(q["agent_name_hint"], "Liner Notes");
        assert!(q["ext_agent_host_id"].starts_with("urn:uuid:"));
        assert_eq!(q["resource"], "https://api.openai.com/v1");
        assert_eq!(q["code_challenge_method"], "S256");
        assert!(q["scope"].contains("chatgpt.tokens.use.direct"));
        assert_eq!(q["scope"], OPENAI_SCOPES);
        assert_eq!(q["response_type"], "code");
        assert_eq!(
            q["redirect_uri"],
            "http://127.0.0.1:47821/oauth/chatgpt/callback"
        );
        assert_eq!(q["state"], req.state);
        assert_eq!(q["state"].len(), 32); // 24 bytes
        assert_eq!(q["nonce"].len(), 24); // 18 bytes
        assert_eq!(q["code_challenge"].len(), 43);
        // Same host id on the next sign-in.
        let again = query(&auth.create_authorization_url("http://x/cb").auth_url);
        assert_eq!(again["ext_agent_host_id"], q["ext_agent_host_id"]);
    }

    #[tokio::test]
    async fn persists_and_reuses_the_issued_client_id() {
        let id_token = format!("h.{}.s", base64_url(br#"{"email":"me@example.com"}"#));
        let server = MockServer::start(move |_| {
            Reply::json(
                200,
                serde_json::json!({
                    "access_token": "at-1", "refresh_token": "rt-1", "id_token": id_token, "expires_in": 3600
                }),
            )
        })
        .await;
        let store = Arc::new(MemoryTokenStore::default());
        let auth = auth_with(store.clone(), &server);
        let callback = "http://127.0.0.1:47821/oauth/chatgpt/callback";

        let req = auth.create_authorization_url(callback);
        let email = auth
            .handle_callback("code-1", &req.state, Some(" oaiapp_issued "))
            .await
            .unwrap();
        assert_eq!(email.as_deref(), Some("me@example.com"));
        assert_eq!(
            store.get_value(keys::CHATGPT_DYNAMIC_CLIENT_ID).as_deref(),
            Some("oaiapp_issued")
        );

        let form = server.requests()[0].form();
        let verifier = form
            .iter()
            .find(|(k, _)| k == "code_verifier")
            .unwrap()
            .1
            .clone();
        assert_eq!(
            pkce_challenge(&verifier),
            query(&req.auth_url)["code_challenge"]
        );
        let keys_in_order: Vec<&str> = form.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys_in_order,
            [
                "grant_type",
                "client_id",
                "code",
                "redirect_uri",
                "code_verifier",
                "resource"
            ]
        );
        assert_eq!(form[0].1, "authorization_code");
        assert_eq!(form[1].1, "oaiapp_issued");
        assert_eq!(form[3].1, callback);
        assert_eq!(form[5].1, OPENAI_RESOURCE);
        assert_eq!(
            server.requests()[0].header("content-type"),
            Some("application/x-www-form-urlencoded")
        );

        let rec = store.get(Provider::Chatgpt).unwrap();
        assert_eq!(rec.access_token, "at-1");
        assert_eq!(rec.refresh_token.as_deref(), Some("rt-1"));
        assert_eq!(rec.client_id.as_deref(), Some("oaiapp_issued"));
        assert_eq!(rec.email.as_deref(), Some("me@example.com"));
        assert_eq!(
            rec.raw_json.as_deref(),
            Some(
                r#"{"scope":"openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"}"#
            )
        );
        let left = rec.expires_at.unwrap() - now_ms();
        assert!((3_590_000..=3_600_000).contains(&left));

        // The next sign-in uses the issued id and drops the registration hint.
        let next = query(&auth.create_authorization_url(callback).auth_url);
        assert_eq!(next["client_id"], "oaiapp_issued");
        assert!(!next.contains_key("agent_name_hint"));

        // A state that was already used is rejected.
        let err = auth
            .handle_callback("code-2", &req.state, None)
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Invalid or expired OAuth state. Please try signing in again."
        );
    }

    #[tokio::test]
    async fn refreshes_when_close_to_expiry() {
        let server = MockServer::start(|_| {
            Reply::json(
                200,
                serde_json::json!({ "access_token": "at-new", "expires_in": 3600 }),
            )
        })
        .await;
        let store = Arc::new(MemoryTokenStore::default());
        let auth = auth_with(store.clone(), &server);

        // Plenty of time left: no refresh.
        store.save(&token_record("at-old", Some(now_ms() + 10 * 60_000)));
        let bearer = auth.valid_bearer().await.unwrap();
        assert_eq!(
            bearer,
            Bearer {
                token: "at-old".into(),
                mode: OpenAiAuthMode::ChatgptOauth
            }
        );
        assert!(server.requests().is_empty());

        // Under two minutes left: refresh.
        store.save(&token_record("at-old", Some(now_ms() + 60_000)));
        let bearer = auth.valid_bearer().await.unwrap();
        assert_eq!(bearer.token, "at-new");
        let form = server.requests()[0].form();
        assert_eq!(
            form,
            vec![
                ("grant_type".into(), "refresh_token".into()),
                ("client_id".into(), "oaiapp_issued".into()),
                ("refresh_token".into(), "refresh-1".into()),
                ("resource".into(), OPENAI_RESOURCE.into()),
            ]
        );
        let rec = store.get(Provider::Chatgpt).unwrap();
        assert_eq!(rec.access_token, "at-new");
        assert_eq!(rec.refresh_token.as_deref(), Some("refresh-1")); // kept when not rotated
        assert_eq!(rec.email.as_deref(), Some("me@example.com"));
    }

    #[tokio::test]
    async fn rejected_refresh_signs_out_and_falls_back_to_the_api_key() {
        let server = MockServer::start(|_| Reply::text(400, "invalid_grant")).await;
        let store = Arc::new(MemoryTokenStore::default());
        let auth = auth_with(store.clone(), &server);
        store.set_value(keys::OPENAI_API_KEY, Some("sk-test"));
        store.save(&token_record("at-old", Some(now_ms() + 30_000)));

        let bearer = auth.valid_bearer().await.unwrap();
        assert_eq!(
            bearer,
            Bearer {
                token: "sk-test".into(),
                mode: OpenAiAuthMode::ApiKey
            }
        );
        assert!(store.get(Provider::Chatgpt).is_none());
    }

    #[tokio::test]
    async fn failed_refresh_keeps_an_unexpired_token_and_expired_tokens_are_skipped() {
        let server = MockServer::start(|_| Reply::text(503, "down")).await;
        let store = Arc::new(MemoryTokenStore::default());
        let auth = auth_with(store.clone(), &server);

        store.save(&token_record("at-old", Some(now_ms() + 30_000)));
        assert_eq!(auth.valid_bearer().await.unwrap().token, "at-old");
        assert!(store.get(Provider::Chatgpt).is_some());

        let mut expired = token_record("at-dead", Some(now_ms() - 1));
        expired.refresh_token = None;
        store.save(&expired);
        assert!(auth.valid_bearer().await.is_none());

        auth.sign_out();
        assert!(store.get(Provider::Chatgpt).is_none());
    }
}
