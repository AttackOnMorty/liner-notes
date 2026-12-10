//! The temporary OAuth callback listener. While a sign-in runs, 127.0.0.1:47821 answers
//! the provider's redirect with the same result page v19 served, completes the token
//! exchange, and closes. One sign-in at a time; it ends on the callback, after five
//! minutes, or when cancelled.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{render_oauth_result_page, AuthError, AuthorizationRequest, ChatGptAuth, SpotifyAuth};

pub const LOOPBACK_HOST: &str = "127.0.0.1";
/// The port users registered in their Spotify app's redirect URI. Do not change.
pub const LOOPBACK_PORT: u16 = 47821;
pub const CHATGPT_CALLBACK_PATH: &str = "/oauth/chatgpt/callback";
pub const SPOTIFY_CALLBACK_PATH: &str = "/oauth/spotify/callback";
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUEST_HEAD: usize = 16 * 1024;

/// `http://127.0.0.1:<port><path>`, e.g. `http://127.0.0.1:47821/oauth/spotify/callback`.
pub fn redirect_uri(port: u16, callback_path: &str) -> String {
    format!("http://{LOOPBACK_HOST}:{port}{callback_path}")
}

/// DNS-rebinding guard: only loopback `Host` headers (or none) are served.
pub fn is_allowed_host(host_header: Option<&str>, port: u16) -> bool {
    let Some(host) = host_header else {
        return true;
    };
    let h = host.trim().to_ascii_lowercase();
    h == format!("127.0.0.1:{port}")
        || h == format!("localhost:{port}")
        || h == "127.0.0.1"
        || h == "localhost"
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInSuccess {
    ChatGpt { email: Option<String> },
    Spotify,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignInError {
    #[error("Sign-in was canceled.")]
    Cancelled,
    #[error("Sign-in timed out.")]
    TimedOut,
    /// The user declined in the browser (`error=access_denied`).
    #[error("Sign-in was declined.")]
    Denied,
    #[error("{0}")]
    Failed(String),
}

type Outcome = Result<SignInSuccess, SignInError>;

/// A running sign-in: open `auth_url` in the browser, then await [`SignInSession::finished`].
pub struct SignInSession {
    pub auth_url: String,
    pub callback_url: String,
    outcome: oneshot::Receiver<Outcome>,
}

impl SignInSession {
    /// Resolves once the listener has closed: on the callback, timeout or cancellation.
    pub async fn finished(self) -> Outcome {
        self.outcome.await.unwrap_or(Err(SignInError::Cancelled))
    }
}

struct Active {
    cancel: CancellationToken,
    /// Its sender drops once the listener socket is closed.
    closed: oneshot::Receiver<()>,
}

/// Runs sign-ins, one at a time, each behind its own short-lived loopback listener.
pub struct SignInManager {
    chatgpt: Arc<ChatGptAuth>,
    spotify: Arc<SpotifyAuth>,
    port: u16,
    active: tokio::sync::Mutex<Option<Active>>,
}

enum Flow {
    ChatGpt(Arc<ChatGptAuth>),
    Spotify(Arc<SpotifyAuth>),
}

impl SignInManager {
    pub fn new(chatgpt: Arc<ChatGptAuth>, spotify: Arc<SpotifyAuth>) -> Self {
        Self {
            chatgpt,
            spotify,
            port: LOOPBACK_PORT,
            active: tokio::sync::Mutex::new(None),
        }
    }

    /// Listens on another port (0 picks a free one). Tests only: the redirect URIs users
    /// registered use [`LOOPBACK_PORT`].
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    pub fn chatgpt(&self) -> &Arc<ChatGptAuth> {
        &self.chatgpt
    }

    pub fn spotify(&self) -> &Arc<SpotifyAuth> {
        &self.spotify
    }

    /// Starts "Sign in with ChatGPT". Any sign-in already running is cancelled first.
    pub async fn start_chatgpt(&self) -> Result<SignInSession, AuthError> {
        let auth = self.chatgpt.clone();
        self.start(CHATGPT_CALLBACK_PATH, move |callback_url| {
            (
                auth.create_authorization_url(callback_url),
                Flow::ChatGpt(auth),
            )
        })
        .await
    }

    /// Starts the Spotify connection with the user's client id, which is saved first.
    pub async fn start_spotify(&self, client_id: &str) -> Result<SignInSession, AuthError> {
        let client_id = client_id.trim().to_string();
        if client_id.is_empty() {
            return Err(AuthError::MissingClientId);
        }
        self.spotify.remember_client_id(&client_id);
        let auth = self.spotify.clone();
        self.start(SPOTIFY_CALLBACK_PATH, move |callback_url| {
            (
                auth.create_authorization_url(&client_id, callback_url),
                Flow::Spotify(auth),
            )
        })
        .await
    }

    /// Cancels the running sign-in, if any, and waits for its port to close.
    pub async fn cancel(&self) {
        if let Some(prev) = self.active.lock().await.take() {
            prev.cancel.cancel();
            let _ = prev.closed.await;
        }
    }

    async fn start(
        &self,
        callback_path: &'static str,
        authorize: impl FnOnce(&str) -> (AuthorizationRequest, Flow),
    ) -> Result<SignInSession, AuthError> {
        let mut active = self.active.lock().await;
        if let Some(prev) = active.take() {
            prev.cancel.cancel();
            let _ = prev.closed.await;
        }

        let listener = TcpListener::bind((LOOPBACK_HOST, self.port))
            .await
            .map_err(|source| AuthError::Bind {
                port: self.port,
                source,
            })?;
        let port = listener
            .local_addr()
            .map_err(|source| AuthError::Bind {
                port: self.port,
                source,
            })?
            .port();
        let callback_url = redirect_uri(port, callback_path);
        let (request, flow) = authorize(&callback_url);

        let cancel = CancellationToken::new();
        let (outcome_tx, outcome_rx) = oneshot::channel();
        let (closed_tx, closed_rx) = oneshot::channel();
        let callback = Callback {
            flow,
            state: request.state,
            path: callback_path,
        };
        tokio::spawn(run_listener(
            listener,
            port,
            callback,
            cancel.clone(),
            outcome_tx,
            closed_tx,
        ));

        *active = Some(Active {
            cancel,
            closed: closed_rx,
        });
        Ok(SignInSession {
            auth_url: request.auth_url,
            callback_url,
            outcome: outcome_rx,
        })
    }
}

async fn run_listener(
    listener: TcpListener,
    port: u16,
    callback: Callback,
    cancel: CancellationToken,
    outcome_tx: oneshot::Sender<Outcome>,
    closed_tx: oneshot::Sender<()>,
) {
    let deadline = Instant::now() + SIGN_IN_TIMEOUT;
    let (tx, mut rx) = mpsc::channel::<(String, TcpStream)>(4);
    let mut conns = JoinSet::new();

    let outcome = loop {
        tokio::select! {
            _ = cancel.cancelled() => break Err(SignInError::Cancelled),
            _ = tokio::time::sleep_until(deadline) => break Err(SignInError::TimedOut),
            accepted = listener.accept() => {
                if let Ok((stream, _)) = accepted {
                    conns.spawn(serve_connection(stream, port, callback.path, tx.clone()));
                }
            }
            Some((target, mut stream)) = rx.recv() => {
                let (status, page, done) = callback.handle(&target).await;
                write_response(&mut stream, status, "text/html; charset=utf-8", &page).await;
                if let Some(outcome) = done {
                    break outcome;
                }
            }
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
        }
    };

    drop(listener);
    conns.shutdown().await;
    let _ = outcome_tx.send(outcome);
    drop(closed_tx);
}

/// Reads one request; answers anything but `GET <callback path>` itself and hands the
/// callback (request target + connection) to the listener loop.
async fn serve_connection(
    mut stream: TcpStream,
    port: u16,
    callback_path: &'static str,
    tx: mpsc::Sender<(String, TcpStream)>,
) {
    let Ok(Some(head)) =
        tokio::time::timeout(REQUEST_READ_TIMEOUT, read_request_head(&mut stream)).await
    else {
        return;
    };
    if !is_allowed_host(head.host.as_deref(), port) {
        write_response(&mut stream, 403, "text/plain", "Forbidden host").await;
        return;
    }
    if head.method == "GET" && target_url(&head.target).is_some_and(|u| u.path() == callback_path) {
        let _ = tx.send((head.target, stream)).await;
        return;
    }
    write_response(
        &mut stream,
        404,
        "application/json; charset=utf-8",
        r#"{"error":"Not found"}"#,
    )
    .await;
}

struct RequestHead {
    method: String,
    target: String,
    host: Option<String>,
}

async fn read_request_head(stream: &mut TcpStream) -> Option<RequestHead> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > MAX_REQUEST_HEAD {
            return None;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let mut request_line = lines.next()?.split(' ');
    let method = request_line.next()?.to_string();
    let target = request_line.next()?.to_string();
    let host = lines
        .take_while(|l| !l.is_empty())
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("host"))
        .map(|(_, v)| v.trim().to_string());
    Some(RequestHead {
        method,
        target,
        host,
    })
}

fn target_url(target: &str) -> Option<url::Url> {
    if !target.starts_with('/') {
        return None;
    }
    url::Url::parse(&format!("http://{LOOPBACK_HOST}{target}")).ok()
}

async fn write_response(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        _ => "Not Found",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

struct Callback {
    flow: Flow,
    state: String,
    path: &'static str,
}

impl Callback {
    /// Status, page and, when the sign-in is over, its outcome. Texts are v19's.
    async fn handle(&self, target: &str) -> (u16, String, Option<Outcome>) {
        // URLSearchParams.get: first value wins, empty counts as missing.
        let mut params: HashMap<String, String> = HashMap::new();
        if let Some(url) = target_url(target) {
            for (k, v) in url.query_pairs() {
                params
                    .entry(k.into_owned())
                    .or_insert_with(|| v.into_owned());
            }
        }
        let param = |name: &str| params.get(name).filter(|v| !v.is_empty()).cloned();
        let code = param("code");
        let state = param("state");
        // A redirect from an earlier, abandoned attempt must not end this one.
        let stale = state.as_deref().is_some_and(|s| s != self.state);

        match &self.flow {
            Flow::ChatGpt(auth) => {
                let expired = || {
                    render_oauth_result_page(
                        false,
                        "Sign-in link expired",
                        "Return to Liner Notes and try signing in again.",
                    )
                };
                if stale {
                    return (400, expired(), None);
                }
                let err = param("error_description").or_else(|| param("error"));
                let (Some(code), Some(state), true) = (code, state, err.is_none()) else {
                    let denied = err.as_deref() == Some("access_denied");
                    let page = render_oauth_result_page(
                        false,
                        "Couldn’t finish sign-in",
                        if denied {
                            "Sign-in was canceled. Return to Liner Notes whenever you want to try again."
                        } else {
                            "Return to Liner Notes and try signing in again."
                        },
                    );
                    return (400, page, Some(Err(failure(denied, err))));
                };
                match auth
                    .handle_callback(&code, &state, param("client_id").as_deref())
                    .await
                {
                    Ok(email) => {
                        let account = email
                            .as_ref()
                            .map(|e| format!(" ({e})"))
                            .unwrap_or_default();
                        let page = render_oauth_result_page(
                            true,
                            "Signed in",
                            &format!("ChatGPT is connected{account}. You can close this tab and return to Liner Notes."),
                        );
                        (200, page, Some(Ok(SignInSuccess::ChatGpt { email })))
                    }
                    Err(e) => (
                        400,
                        expired(),
                        Some(Err(SignInError::Failed(e.to_string()))),
                    ),
                }
            }
            Flow::Spotify(auth) => {
                let rejected = || {
                    render_oauth_result_page(
                        false,
                        "Couldn’t connect Spotify",
                        "The authorization link expired or was rejected. Return to Liner Notes and try again.",
                    )
                };
                if stale {
                    return (400, rejected(), None);
                }
                let err = param("error");
                let (Some(code), Some(state), true) = (code, state, err.is_none()) else {
                    let denied = err.as_deref() == Some("access_denied");
                    let page = if denied {
                        render_oauth_result_page(
                            false,
                            "Spotify connection canceled",
                            "No worries — you can connect Spotify Queue anytime from Settings.",
                        )
                    } else {
                        render_oauth_result_page(
                            false,
                            "Couldn’t connect Spotify",
                            "Return to Liner Notes and try connecting again.",
                        )
                    };
                    return (400, page, Some(Err(failure(denied, err))));
                };
                match auth.handle_callback(&code, &state).await {
                    Ok(()) => {
                        let page = render_oauth_result_page(
                            true,
                            "Spotify connected",
                            "Liner Notes will have each story ready before the next song starts. You can close this tab and return to Liner Notes.",
                        );
                        (200, page, Some(Ok(SignInSuccess::Spotify)))
                    }
                    Err(e) => (
                        400,
                        rejected(),
                        Some(Err(SignInError::Failed(e.to_string()))),
                    ),
                }
            }
        }
    }
}

fn failure(denied: bool, err: Option<String>) -> SignInError {
    if denied {
        SignInError::Denied
    } else {
        SignInError::Failed(
            err.unwrap_or_else(|| "The sign-in response was incomplete.".to_string()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::test_server::{MockServer, Reply};
    use crate::auth::{
        base64_url, keys, ChatGptEndpoints, MemoryTokenStore, Provider, SpotifyEndpoints,
        TokenStore, OPENAI_AUTHORIZE_URL, SPOTIFY_AUTH_URL,
    };

    async fn manager() -> (SignInManager, Arc<MemoryTokenStore>, MockServer) {
        let id_token = format!("h.{}.s", base64_url(br#"{"email":"me@example.com"}"#));
        let server = MockServer::start(move |_| {
            Reply::json(
                200,
                serde_json::json!({ "access_token": "at", "refresh_token": "rt", "id_token": id_token, "expires_in": 3600 }),
            )
        })
        .await;
        let store = Arc::new(MemoryTokenStore::default());
        let chatgpt = Arc::new(ChatGptAuth::with_endpoints(
            store.clone(),
            ChatGptEndpoints {
                authorize_url: OPENAI_AUTHORIZE_URL.into(),
                token_url: server.url("/token"),
            },
        ));
        let spotify = Arc::new(SpotifyAuth::with_endpoints(
            store.clone(),
            SpotifyEndpoints {
                authorize_url: SPOTIFY_AUTH_URL.into(),
                token_url: server.url("/api/token"),
            },
        ));
        (
            SignInManager::new(chatgpt, spotify).with_port(0),
            store,
            server,
        )
    }

    fn state_of(session: &SignInSession) -> String {
        url::Url::parse(&session.auth_url)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned()
    }

    fn port_of(session: &SignInSession) -> u16 {
        url::Url::parse(&session.callback_url)
            .unwrap()
            .port()
            .unwrap()
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    #[test]
    fn redirect_uris_are_unchanged_from_v19() {
        assert_eq!(
            redirect_uri(LOOPBACK_PORT, CHATGPT_CALLBACK_PATH),
            "http://127.0.0.1:47821/oauth/chatgpt/callback"
        );
        assert_eq!(
            redirect_uri(LOOPBACK_PORT, SPOTIFY_CALLBACK_PATH),
            "http://127.0.0.1:47821/oauth/spotify/callback"
        );
    }

    #[test]
    fn allows_only_loopback_hosts() {
        assert!(is_allowed_host(Some("127.0.0.1:47821"), 47821));
        assert!(is_allowed_host(Some("localhost"), 47821));
        assert!(is_allowed_host(None, 47821));
        assert!(!is_allowed_host(Some("evil.example:47821"), 47821));
    }

    #[tokio::test]
    async fn listener_receives_the_callback_serves_the_page_and_closes() {
        let (manager, store, _server) = manager().await;
        let mut session = manager.start_chatgpt().await.unwrap();
        let port = port_of(&session);
        assert_eq!(
            session.callback_url,
            format!("http://127.0.0.1:{port}/oauth/chatgpt/callback")
        );
        let state = state_of(&session);
        let http = client();

        // Unknown paths are answered and do not end the sign-in.
        let res = http
            .get(format!("http://127.0.0.1:{port}/favicon.ico"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 404);
        // Neither does a callback from an older attempt.
        let res = http
            .get(format!("{}?code=x&state=old", session.callback_url))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 400);
        assert!(res.text().await.unwrap().contains("Sign-in link expired"));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut session.outcome)
                .await
                .is_err()
        );

        let res = http
            .get(format!(
                "{}?code=abc&state={state}&client_id=oaiapp_issued",
                session.callback_url
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        assert_eq!(res.headers()["content-type"], "text/html; charset=utf-8");
        let html = res.text().await.unwrap();
        assert!(html.contains("<h1>Signed in</h1>"));
        assert!(html.contains("ChatGPT is connected (me@example.com). You can close this tab and return to Liner Notes."));

        assert_eq!(
            session.finished().await,
            Ok(SignInSuccess::ChatGpt {
                email: Some("me@example.com".into())
            })
        );
        assert_eq!(store.get(Provider::Chatgpt).unwrap().access_token, "at");
        assert_eq!(
            store.get_value(keys::CHATGPT_DYNAMIC_CLIENT_ID).as_deref(),
            Some("oaiapp_issued")
        );

        // The port is free again.
        std::net::TcpListener::bind(("127.0.0.1", port)).expect("port released");
    }

    #[tokio::test]
    async fn spotify_denial_ends_the_sign_in_with_the_v19_page() {
        let (manager, store, _server) = manager().await;
        assert!(matches!(
            manager.start_spotify("  ").await,
            Err(AuthError::MissingClientId)
        ));
        let session = manager.start_spotify(" my-client ").await.unwrap();
        assert_eq!(
            store.get_value(keys::SPOTIFY_CLIENT_ID).as_deref(),
            Some("my-client")
        );
        let port = port_of(&session);
        let state = state_of(&session);

        let res = client()
            .get(format!(
                "{}?error=access_denied&state={state}",
                session.callback_url
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 400);
        let html = res.text().await.unwrap();
        assert!(html.contains("Spotify connection canceled"));
        assert!(html.contains("No worries — you can connect Spotify Queue anytime from Settings."));
        assert_eq!(session.finished().await, Err(SignInError::Denied));
        assert!(store.get(Provider::Spotify).is_none());
        std::net::TcpListener::bind(("127.0.0.1", port)).expect("port released");
    }

    #[tokio::test]
    async fn spotify_callback_completes_the_exchange() {
        let (manager, store, _server) = manager().await;
        let session = manager.start_spotify("my-client").await.unwrap();
        let state = state_of(&session);
        let res = client()
            .get(format!("{}?code=c&state={state}", session.callback_url))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        assert!(res.text().await.unwrap().contains("Spotify connected"));
        assert_eq!(session.finished().await, Ok(SignInSuccess::Spotify));
        assert_eq!(
            store.get(Provider::Spotify).unwrap().client_id.as_deref(),
            Some("my-client")
        );
    }

    #[tokio::test]
    async fn foreign_host_is_refused() {
        let (manager, _store, _server) = manager().await;
        let mut session = manager.start_chatgpt().await.unwrap();
        let port = port_of(&session);
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let state = state_of(&session);
        stream
            .write_all(format!("GET /oauth/chatgpt/callback?code=a&state={state} HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 403 Forbidden"));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut session.outcome)
                .await
                .is_err()
        );
        manager.cancel().await;
        assert_eq!(session.finished().await, Err(SignInError::Cancelled));
    }

    #[tokio::test]
    async fn one_sign_in_at_a_time_and_cancel_closes_the_port() {
        let (manager, _store, _server) = manager().await;
        let first = manager.start_chatgpt().await.unwrap();
        let second = manager.start_spotify("my-client").await.unwrap();
        assert_eq!(first.finished().await, Err(SignInError::Cancelled));
        let port = port_of(&second);
        manager.cancel().await;
        assert_eq!(second.finished().await, Err(SignInError::Cancelled));
        std::net::TcpListener::bind(("127.0.0.1", port)).expect("port released");
    }
}
