//! OpenAI Responses API client: model discovery, the streaming call, and URL
//! citation harvesting (port of `callOpenAiResponses` / `resolveAccessibleModel`).

use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::bail;
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::research::jstext::{is_http_url, js_trim, non_empty_str, str_field, truthy};
pub use crate::types::OpenAiAuthMode as AuthMode;

/// Production API base. Tests point [`OpenAiClient::with_base_url`] at a local server.
pub const OPENAI_API_BASE: &str = "https://api.openai.com/v1";

const RESPONSES_TIMEOUT: Duration = Duration::from_secs(50);
const MODELS_TIMEOUT: Duration = Duration::from_secs(6);
const MODEL_CACHE_TTL: Duration = Duration::from_secs(30 * 60);

/// Supplies the OpenAI bearer token: a ChatGPT OAuth access token, or the API key
/// fallback. Return an error when neither is available (not signed in).
#[async_trait]
pub trait OpenAiCredentials: Send + Sync {
    async fn bearer(&self) -> anyhow::Result<(String, AuthMode)>;
}

/// The request was cancelled through its [`CancellationToken`].
#[derive(Debug, thiserror::Error)]
#[error("Aborted")]
pub struct Aborted;

/// The Responses call hit its 50s limit. v19 surfaced this as the fetch's
/// `TimeoutError` ("The operation was aborted due to timeout"), which the engine
/// treated as a silent abort; [`crate::errors`] maps it back to that message.
#[derive(Debug, thiserror::Error)]
#[error("OpenAI Responses API ({model}) timed out after 50s")]
pub struct ResponsesTimeout {
    pub model: String,
}

/// True when `err` is a cancellation (not a timeout or a server error).
pub fn is_aborted(err: &anyhow::Error) -> bool {
    err.downcast_ref::<Aborted>().is_some()
}

/// One Responses API call.
#[derive(Clone)]
pub struct LlmRequest {
    pub bearer_token: String,
    pub auth_mode: AuthMode,
    pub instructions: String,
    pub input: String,
    pub enable_web_search: bool,
    /// Skips model discovery when set.
    pub model: Option<String>,
    pub cancel: Option<CancellationToken>,
}

impl fmt::Debug for LlmRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LlmRequest")
            .field("bearer_token", &"<redacted>")
            .field("auth_mode", &self.auth_mode)
            .field("instructions", &self.instructions)
            .field("input", &self.input)
            .field("enable_web_search", &self.enable_web_search)
            .field("model", &self.model)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlCitation {
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LlmResponse {
    /// Collected output text, trimmed.
    pub text: String,
    /// Every URL web search returned, first-seen order, deduplicated by exact URL.
    pub url_citations: Vec<UrlCitation>,
    pub model: String,
}

/// The seam the research pipeline and chat call through, so tests can use a fake.
#[async_trait]
pub trait LlmClient: Send + Sync {
    async fn respond(&self, request: LlmRequest) -> anyhow::Result<LlmResponse>;
}

struct CachedModel {
    token_fingerprint: String,
    model: String,
    resolved_at: Instant,
}

pub struct OpenAiClient {
    http: reqwest::Client,
    base_url: String,
    model_override: Option<String>,
    cached_model: Mutex<Option<CachedModel>>,
}

/// The model named in `LINER_NOTES_MODEL`, if it is set and not empty.
fn model_override(env_value: Option<String>) -> Option<String> {
    env_value.filter(|m| !m.is_empty())
}

impl Default for OpenAiClient {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenAiClient {
    /// Talks to api.openai.com. `LINER_NOTES_MODEL` in the environment overrides
    /// model discovery, as in v19.
    pub fn new() -> Self {
        let mut client = Self::with_base_url(OPENAI_API_BASE);
        client.model_override = model_override(std::env::var("LINER_NOTES_MODEL").ok());
        client
    }

    /// Talks to `base_url` (e.g. `http://127.0.0.1:1234/v1`), with no model override.
    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            model_override: None,
            cached_model: Mutex::new(None),
        }
    }

    /// Picks the best model this token can use from `GET /models`, cached for 30
    /// minutes per token fingerprint. Falls back to `gpt-4.1` for API keys and
    /// `gpt-6.2-sol` for ChatGPT sign-in.
    pub async fn resolve_accessible_model(
        &self,
        bearer_token: &str,
        auth_mode: AuthMode,
    ) -> String {
        if let Some(model) = &self.model_override {
            return model.clone();
        }
        let fingerprint = hex::encode(Sha256::digest(bearer_token.as_bytes()))[..12].to_string();
        {
            let cache = self.cached_model.lock().unwrap();
            if let Some(c) = cache.as_ref() {
                if c.token_fingerprint == fingerprint && c.resolved_at.elapsed() < MODEL_CACHE_TTL {
                    return c.model.clone();
                }
            }
        }

        if let Some(model) = self.discover_model(bearer_token).await {
            *self.cached_model.lock().unwrap() = Some(CachedModel {
                token_fingerprint: fingerprint,
                model: model.clone(),
                resolved_at: Instant::now(),
            });
            return model;
        }

        if auth_mode == AuthMode::ApiKey {
            "gpt-4.1".to_string()
        } else {
            "gpt-6.2-sol".to_string()
        }
    }

    async fn discover_model(&self, bearer_token: &str) -> Option<String> {
        let res = self
            .http
            .get(format!("{}/models", self.base_url))
            .bearer_auth(bearer_token)
            .timeout(MODELS_TIMEOUT)
            .send()
            .await
            .ok()?;
        if !res.status().is_success() {
            return None;
        }
        let payload: Value = res.json().await.ok()?;
        pick_model(&payload)
    }

    async fn stream_response(&self, req: &LlmRequest, model: &str) -> anyhow::Result<LlmResponse> {
        let mut payload = json!({
            "model": model,
            "instructions": req.instructions,
            "input": [{
                "role": "user",
                "content": [{ "type": "input_text", "text": req.input }],
            }],
            "stream": true,
            "store": false,
        });
        if supports_reasoning_param(model) {
            payload["reasoning"] = json!({ "effort": "low" });
        }
        if req.enable_web_search {
            payload["tools"] = json!([{ "type": "web_search" }]);
            // ChatGPT OAuth responses leave content annotations and completed.output
            // empty; the real web_search URLs arrive on response.output_item.done ->
            // web_search_call.action.sources.
            payload["include"] = json!(["web_search_call.action.sources"]);
        }

        let res = self
            .http
            .post(format!("{}/responses", self.base_url))
            .bearer_auth(&req.bearer_token)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .body(payload.to_string())
            .send()
            .await?;

        let status = res.status();
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            if status.as_u16() == 400 && body.contains("model_not_found") {
                *self.cached_model.lock().unwrap() = None;
            }
            let snippet: String = body.chars().take(260).collect();
            bail!(
                "OpenAI Responses API ({model}, HTTP {}): {snippet}",
                status.as_u16()
            );
        }

        let mut collector = SseCollector::default();
        let mut buffer: Vec<u8> = Vec::new();
        let mut stream = res.bytes_stream();
        while let Some(chunk) = stream.next().await {
            buffer.extend_from_slice(&chunk?);
            while let Some(pos) = buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buffer.drain(..=pos).collect();
                collector.process_line(&String::from_utf8_lossy(&line));
            }
        }
        if !buffer.is_empty() {
            for line in String::from_utf8_lossy(&buffer).split('\n') {
                collector.process_line(line);
            }
        }

        if let Some(err) = collector.stream_error {
            bail!(err);
        }
        Ok(LlmResponse {
            text: js_trim(&collector.text).to_string(),
            url_citations: collector.citations,
            model: model.to_string(),
        })
    }
}

#[async_trait]
impl LlmClient for OpenAiClient {
    /// `stream: true, store: false`, list-form `input`; collects the output text and
    /// every web_search URL citation. Times out after 50s; cancellable at any point.
    async fn respond(&self, req: LlmRequest) -> anyhow::Result<LlmResponse> {
        let cancel = req.cancel.clone().unwrap_or_default();
        if cancel.is_cancelled() {
            return Err(Aborted.into());
        }
        let model = match &req.model {
            Some(m) => m.clone(),
            None => {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(Aborted.into()),
                    m = self.resolve_accessible_model(&req.bearer_token, req.auth_mode) => m,
                }
            }
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Aborted.into()),
            res = tokio::time::timeout(RESPONSES_TIMEOUT, self.stream_response(&req, &model)) => {
                res.unwrap_or_else(|_| Err(ResponsesTimeout { model: model.clone() }.into()))
            }
        }
    }
}

/// Chooses a model from a `GET /models` payload: the ChatGPT backend's `models`
/// list (prefer a listed "sol" model with web search), else the API's `data` list.
fn pick_model(payload: &Value) -> Option<String> {
    if let Some(models) = payload.get("models").and_then(Value::as_array) {
        if !models.is_empty() {
            let slug = |m: &Value| non_empty_str(m, "slug").map(str::to_string);
            let has_web_search = |m: &Value| truthy(m.get("web_search_tool_type"));
            let listed: Vec<&Value> = models
                .iter()
                .filter(|m| slug(m).is_some() && str_field(m, "visibility") == Some("list"))
                .collect();
            let candidates: Vec<&Value> = if listed.is_empty() {
                models.iter().collect()
            } else {
                listed
            };
            let preferred = candidates
                .iter()
                .find(|m| slug(m).is_some_and(|s| s.contains("sol")) && has_web_search(m))
                .or_else(|| candidates.iter().find(|m| has_web_search(m)))
                .or(candidates.first());
            if let Some(s) = preferred.and_then(|m| slug(m)) {
                return Some(s);
            }
        }
    }
    if let Some(data) = payload.get("data").and_then(Value::as_array) {
        let ids: Vec<&str> = data.iter().filter_map(|m| non_empty_str(m, "id")).collect();
        for pref in ["gpt-5.2", "gpt-5.1", "gpt-5", "gpt-4.1", "gpt-4o"] {
            if ids.contains(&pref) {
                return Some(pref.to_string());
            }
        }
    }
    None
}

/// Whether the model accepts `reasoning: { effort }` (GPT-4o / 4.1 / 4-x do not).
pub fn supports_reasoning_param(model: &str) -> bool {
    let m = model.to_lowercase();
    !(m.starts_with("gpt-4o") || m.starts_with("gpt-4.1") || m.starts_with("gpt-4-"))
}

/// Accumulates output text, citations and a stream error from SSE `data:` lines.
#[derive(Default)]
struct SseCollector {
    text: String,
    citations: Vec<UrlCitation>,
    stream_error: Option<String>,
}

impl SseCollector {
    fn record_citation(&mut self, url: Option<&str>, title: Option<&str>) {
        let Some(url) = url.filter(|u| !u.is_empty() && is_http_url(u)) else {
            return;
        };
        let Ok(parsed) = Url::parse(url) else {
            return;
        };
        let host = parsed.host_str().unwrap_or("");
        let fallback_host = host.strip_prefix("www.").unwrap_or(host);
        if self.citations.iter().any(|c| c.url == url) {
            return;
        }
        let title = title
            .map(js_trim)
            .filter(|t| !t.is_empty())
            .unwrap_or(fallback_host);
        self.citations.push(UrlCitation {
            title: title.to_string(),
            url: url.to_string(),
        });
    }

    fn record_annotations(&mut self, annotations: Option<&Value>) {
        for ann in annotations.and_then(Value::as_array).into_iter().flatten() {
            self.record_citation(str_field(ann, "url"), str_field(ann, "title"));
        }
    }

    fn harvest_item(&mut self, item: &Value) {
        if str_field(item, "type") == Some("web_search_call") && truthy(item.get("action")) {
            let action = &item["action"];
            self.record_citation(str_field(action, "url"), None);
            for src in action
                .get("sources")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                self.record_citation(str_field(src, "url"), str_field(src, "title"));
            }
        }
        for part in item
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if self.text.is_empty() {
                if let Some(text) = str_field(part, "text") {
                    self.text = text.to_string();
                }
            }
            self.record_annotations(part.get("annotations"));
        }
    }

    fn process_line(&mut self, raw_line: &str) {
        let line = js_trim(raw_line);
        let Some(rest) = line.strip_prefix("data:") else {
            return;
        };
        let json_str = js_trim(rest);
        if json_str.is_empty() || json_str == "[DONE]" {
            return;
        }
        // Partial or non-JSON frames are ignored.
        let Ok(evt) = serde_json::from_str::<Value>(json_str) else {
            return;
        };

        match str_field(&evt, "type") {
            Some("error") | Some("response.failed") => {
                let message = evt
                    .get("error")
                    .and_then(|e| non_empty_str(e, "message"))
                    .or_else(|| {
                        evt.get("response")
                            .and_then(|r| r.get("error"))
                            .and_then(|e| non_empty_str(e, "message"))
                    })
                    .or_else(|| non_empty_str(&evt, "message"))
                    .unwrap_or("OpenAI Responses stream failed");
                self.stream_error = Some(message.to_string());
            }
            Some("response.output_text.delta") if str_field(&evt, "delta").is_some() => {
                self.text
                    .push_str(str_field(&evt, "delta").unwrap_or_default());
            }
            Some("response.output_text.done")
                if self.text.is_empty() && str_field(&evt, "text").is_some() =>
            {
                self.text = str_field(&evt, "text").unwrap_or_default().to_string();
            }
            Some("response.output_text.annotation.added")
                if evt
                    .get("annotation")
                    .and_then(|a| non_empty_str(a, "url"))
                    .is_some() =>
            {
                let ann = &evt["annotation"];
                self.record_citation(str_field(ann, "url"), str_field(ann, "title"));
            }
            Some("response.content_part.done") if truthy(evt.get("part")) => {
                let part = &evt["part"];
                if self.text.is_empty() {
                    if let Some(text) = str_field(part, "text") {
                        self.text = text.to_string();
                    }
                }
                self.record_annotations(part.get("annotations"));
            }
            Some("response.output_item.done") if truthy(evt.get("item")) => {
                self.harvest_item(&evt["item"]);
            }
            Some("response.completed") => {
                let response = evt.get("response");
                if self.text.is_empty() {
                    if let Some(text) = response.and_then(|r| non_empty_str(r, "output_text")) {
                        self.text = text.to_string();
                    }
                }
                let output = response
                    .and_then(|r| r.get("output"))
                    .and_then(Value::as_array);
                for item in output.into_iter().flatten() {
                    self.harvest_item(item);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    // RES-01
    #[test]
    fn env_model_overrides_only_when_set() {
        assert_eq!(super::model_override(Some("gpt-5.5".into())).as_deref(), Some("gpt-5.5"));
        assert_eq!(super::model_override(Some(String::new())), None);
        assert_eq!(super::model_override(None), None);
    }

    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Debug, Clone)]
    struct Recorded {
        path: String,
        body: String,
    }

    struct MockReply {
        status: u16,
        content_type: &'static str,
        body: String,
    }

    fn reply(status: u16, content_type: &'static str, body: impl Into<String>) -> MockReply {
        MockReply {
            status,
            content_type,
            body: body.into(),
        }
    }

    /// Serves `replies` in order, one per connection, on 127.0.0.1. Returns the
    /// `/v1` base URL and the requests it received.
    async fn mock_server(replies: Vec<MockReply>) -> (String, Arc<Mutex<Vec<Recorded>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let log = recorded.clone();
        tokio::spawn(async move {
            for r in replies {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break None;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(p + 4);
                    }
                };
                let Some(header_end) = header_end else {
                    continue;
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let content_length = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + content_length {
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                let body = String::from_utf8_lossy(&buf[header_end..]).to_string();
                log.lock().unwrap().push(Recorded { path, body });
                let resp = format!(
                    "HTTP/1.1 {} X\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    r.status,
                    r.content_type,
                    r.body.len(),
                    r.body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                let _ = sock.shutdown().await;
            }
        });
        (format!("http://{addr}/v1"), recorded)
    }

    fn request(model: Option<&str>, web: bool) -> LlmRequest {
        LlmRequest {
            bearer_token: "fake-token".into(),
            auth_mode: AuthMode::ChatgptOauth,
            instructions: "Return JSON.".into(),
            input: "Research Vienna".into(),
            enable_web_search: web,
            model: model.map(str::to_string),
            cancel: None,
        }
    }

    fn sse(events: &[Value]) -> String {
        let mut frames: Vec<String> = events.iter().map(|e| format!("data: {e}")).collect();
        frames.push("data: [DONE]".into());
        frames.push(String::new());
        frames.join("\n\n")
    }

    #[tokio::test]
    async fn harvests_web_search_call_action_sources_from_output_item_done() {
        let body = sse(&[
            json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "web_search_call",
                    "status": "completed",
                    "action": {
                        "type": "search",
                        "sources": [
                            { "type": "url", "url": "https://www.billyjoel.com/music/stranger/" },
                            { "type": "url", "url": "https://www.allaboutjazz.com/louie-shelton" }
                        ]
                    }
                }
            }),
            json!({
                "type": "response.output_text.delta",
                "delta": "{\"facts\":[{\"claim\":\"Test\",\"sourceUrl\":\"https://www.billyjoel.com/music/stranger/\"}]}"
            }),
            json!({ "type": "response.completed", "response": { "output": [] } }),
        ]);
        let (base, recorded) = mock_server(vec![reply(200, "text/event-stream", body)]).await;
        let client = OpenAiClient::with_base_url(base);

        let res = client
            .respond(request(Some("gpt-6.2-sol"), true))
            .await
            .unwrap();

        let reqs = recorded.lock().unwrap().clone();
        assert_eq!(reqs[0].path, "/v1/responses");
        let sent: Value = serde_json::from_str(&reqs[0].body).unwrap();
        assert_eq!(sent["include"], json!(["web_search_call.action.sources"]));
        assert_eq!(sent["tools"], json!([{ "type": "web_search" }]));
        assert_eq!(sent["reasoning"], json!({ "effort": "low" }));
        assert_eq!(sent["stream"], json!(true));
        assert_eq!(sent["store"], json!(false));
        assert_eq!(sent["input"][0]["content"][0]["text"], "Research Vienna");
        let urls: Vec<&str> = res.url_citations.iter().map(|c| c.url.as_str()).collect();
        assert!(urls.contains(&"https://www.billyjoel.com/music/stranger/"));
        assert!(urls.contains(&"https://www.allaboutjazz.com/louie-shelton"));
        assert_eq!(res.url_citations[0].title, "billyjoel.com");
        assert!(res.text.starts_with("{\"facts\""));
        assert_eq!(res.model, "gpt-6.2-sol");
    }

    #[test]
    fn collects_text_and_citations_from_every_event_shape() {
        let mut c = SseCollector::default();
        for evt in [
            json!({ "type": "response.output_text.annotation.added",
                    "annotation": { "type": "url_citation", "url": "https://a.example/1", "title": " A " } }),
            json!({ "type": "response.content_part.done",
                    "part": { "text": "from part", "annotations": [{ "url": "https://b.example/2" }] } }),
            json!({ "type": "response.completed", "response": { "output_text": "ignored", "output": [
                { "type": "message", "content": [{ "text": "x", "annotations": [{ "url": "https://c.example/3", "title": "C" }] }] },
                { "type": "web_search_call", "action": { "url": "https://d.example/4" } }
            ] } }),
            json!({ "type": "response.output_text.annotation.added",
                    "annotation": { "url": "https://a.example/1", "title": "duplicate" } }),
            json!({ "type": "response.output_text.annotation.added", "annotation": { "url": "ftp://nope" } }),
        ] {
            c.process_line(&format!("data: {evt}"));
        }
        c.process_line("data: {partial");
        c.process_line("event: ignored");
        assert_eq!(c.text, "from part");
        let got: Vec<(&str, &str)> = c
            .citations
            .iter()
            .map(|x| (x.url.as_str(), x.title.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("https://a.example/1", "A"),
                ("https://b.example/2", "b.example"),
                ("https://c.example/3", "C"),
                ("https://d.example/4", "d.example"),
            ]
        );
        assert!(c.stream_error.is_none());

        let mut failed = SseCollector::default();
        failed.process_line(
            r#"data: {"type":"response.failed","response":{"error":{"message":"quota"}}}"#,
        );
        assert_eq!(failed.stream_error.as_deref(), Some("quota"));
    }

    #[tokio::test]
    async fn stream_error_event_and_http_error_become_errors() {
        let body = sse(&[json!({ "type": "error", "error": { "message": "rate limited" } })]);
        let (base, _) = mock_server(vec![reply(200, "text/event-stream", body)]).await;
        let err = OpenAiClient::with_base_url(base)
            .respond(request(Some("gpt-5"), false))
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "rate limited");

        let (base, _) = mock_server(vec![reply(
            400,
            "application/json",
            r#"{"error":{"code":"model_not_found"}}"#,
        )])
        .await;
        let err = OpenAiClient::with_base_url(base)
            .respond(request(Some("gpt-9"), false))
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            r#"OpenAI Responses API (gpt-9, HTTP 400): {"error":{"code":"model_not_found"}}"#
        );
        assert!(!is_aborted(&err));
    }

    #[tokio::test]
    async fn omits_reasoning_and_web_search_when_not_wanted() {
        let body = sse(&[json!({ "type": "response.output_text.done", "text": "  hi  " })]);
        let (base, recorded) = mock_server(vec![reply(200, "text/event-stream", body)]).await;
        let res = OpenAiClient::with_base_url(base)
            .respond(request(Some("gpt-4.1"), false))
            .await
            .unwrap();
        assert_eq!(res.text, "hi");
        let sent: Value = serde_json::from_str(&recorded.lock().unwrap()[0].body).unwrap();
        assert!(sent.get("reasoning").is_none());
        assert!(sent.get("tools").is_none());
        assert!(sent.get("include").is_none());
    }

    #[tokio::test]
    async fn resolves_model_from_models_endpoint_and_caches_per_token() {
        let models = json!({ "models": [
            { "slug": "gpt-hidden-sol", "visibility": "hide", "web_search_tool_type": "x" },
            { "slug": "gpt-6.2", "visibility": "list", "web_search_tool_type": "x" },
            { "slug": "gpt-6.2-sol", "visibility": "list", "web_search_tool_type": "x" }
        ] });
        let (base, recorded) = mock_server(vec![
            reply(200, "application/json", models.to_string()),
            reply(500, "text/plain", "down"),
        ])
        .await;
        let client = OpenAiClient::with_base_url(base);

        assert_eq!(
            client
                .resolve_accessible_model("tok-a", AuthMode::ChatgptOauth)
                .await,
            "gpt-6.2-sol"
        );
        assert_eq!(
            client
                .resolve_accessible_model("tok-a", AuthMode::ChatgptOauth)
                .await,
            "gpt-6.2-sol"
        );
        assert_eq!(
            recorded.lock().unwrap().len(),
            1,
            "second lookup is served from the cache"
        );
        // A different token misses the cache; a failed lookup falls back by auth mode.
        assert_eq!(
            client
                .resolve_accessible_model("tok-b", AuthMode::ApiKey)
                .await,
            "gpt-4.1"
        );
        let reqs = recorded.lock().unwrap().clone();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].path, "/v1/models");
    }

    #[test]
    fn picks_models_like_v19() {
        assert_eq!(
            pick_model(&json!({ "data": [{ "id": "gpt-4o" }, { "id": "gpt-5.1" }] })).as_deref(),
            Some("gpt-5.1")
        );
        assert_eq!(
            pick_model(&json!({ "models": [{ "slug": "a" }, { "slug": "b", "web_search_tool_type": "t" }] }))
                .as_deref(),
            Some("b")
        );
        assert_eq!(pick_model(&json!({ "data": [{ "id": "other" }] })), None);
        assert!(supports_reasoning_param("gpt-6.2-sol"));
        assert!(!supports_reasoning_param("GPT-4o-mini"));
        assert!(!supports_reasoning_param("gpt-4-turbo"));
    }

    #[tokio::test]
    async fn cancelled_requests_abort_without_a_network_call() {
        let token = CancellationToken::new();
        token.cancel();
        let mut req = request(None, true);
        req.cancel = Some(token);
        let err = OpenAiClient::with_base_url("http://127.0.0.1:9/v1")
            .respond(req)
            .await
            .unwrap_err();
        assert!(is_aborted(&err));
    }

    #[test]
    fn debug_output_redacts_the_token() {
        assert!(!format!("{:?}", request(None, false)).contains("fake-token"));
    }
}
