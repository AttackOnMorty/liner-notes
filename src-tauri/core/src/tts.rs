//! Speech: Fish Audio cloud TTS with a content-hash mp3 cache.
//! Port of `server/tts-service.ts` (plus the voice-preview sample from `server/index.ts`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use regex::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::types::{StoryLanguage, TtsEngine, TtsStatus, VoiceId};

pub const FISH_TTS_URL: &str = "https://api.fish.audio/v1/tts";
pub const FISH_MODEL: &str = "s3-pro";
/// The same model at $0 under Fish Audio's fair-use limits, and it works on a $0
/// balance. Tried first; a refusal (402 or 429) falls back to [`FISH_MODEL`].
pub const FISH_FREE_MODEL: &str = "s3-pro-free";
pub const FISH_MP3_KBPS: u32 = 128;
pub const FISH_TIMEOUT: Duration = Duration::from_secs(60);

/// What "Preview voice" in Settings says (`/api/voice/preview` in v19).
pub const VOICE_PREVIEW_SAMPLE: &str =
    "You're tuned into Liner Notes. Here's the story behind the track playing now.";
/// The same line for a Chinese voice.
pub const VOICE_PREVIEW_SAMPLE_ZH: &str = "你正在收听 Liner Notes。接下来，讲讲正在播放的这首歌背后的故事。";
/// Shown when a preview is asked for without a Fish Audio key (v19 answered HTTP 503 with this).
pub const VOICE_PREVIEW_NEEDS_KEY: &str = "Connect Fish Audio in Settings to hear the voice.";

/// Supplies the Fish Audio API key on every call, so a key saved in Settings applies at once.
pub type ApiKeyProvider = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// A voiced script on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct Synth {
    pub mp3_path: PathBuf,
    /// `/audio/<filename>`, the form stored on notes since v19.
    pub audio_url: String,
    pub duration_sec: f64,
    pub gen_sec: f64,
    pub cached: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum TtsError {
    #[error("This operation was aborted")]
    Cancelled,
    #[error("The operation was aborted due to timeout")]
    Timeout,
    #[error("Fish Audio synthesis failed (HTTP {status}): {body}")]
    Http { status: u16, body: String },
    #[error("Fish Audio synthesis failed: empty audio")]
    EmptyAudio,
    #[error("fetch failed: {0}")]
    Network(#[from] reqwest::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[async_trait]
pub trait Tts: Send + Sync {
    /// `Ok(None)` when there is nothing to say, no Fish Audio key, or `cancel` already fired.
    async fn synthesize(
        &self,
        text: &str,
        voice: VoiceId,
        cancel: &CancellationToken,
    ) -> Result<Option<Synth>, TtsError>;

    fn status(&self) -> TtsStatus;
}

/// Voices the preview sample (the TTS half of `/api/voice/preview`).
/// `Ok(None)` means no Fish Audio key: show [`VOICE_PREVIEW_NEEDS_KEY`].
pub async fn synthesize_preview(
    tts: &dyn Tts,
    voice: VoiceId,
) -> Result<Option<Synth>, TtsError> {
    let sample = match voice.language() {
        StoryLanguage::En => VOICE_PREVIEW_SAMPLE,
        StoryLanguage::Zh => VOICE_PREVIEW_SAMPLE_ZH,
    };
    tts.synthesize(sample, voice, &CancellationToken::new())
        .await
}

const SPEECH_SCRIPTS: &str =
    r"\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}";

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid regex")
}

/// Each step of `normalizeForSpeech`, in order. JS `\d` and `\b` are ASCII-only, hence
/// `[0-9]` and `(?-u:\b)`.
/// The third field marks the steps only English speech takes: they drop
/// non-Latin text an English voice would stumble over.
static SPEECH_RULES: LazyLock<Vec<(Regex, &'static str, bool)>> = LazyLock::new(|| {
    vec![
        (re(r"\(\s*\[[^\]]*\]\([^)]*\)\s*\)"), "", false), // ([site](url))
        (re(r"\[([^\]]+)\]\((https?://[^)]+)\)"), "${1}", false), // [label](url) -> label
        (re(r"https?://\S+"), "", false),
        (re(r"【[^】]*】"), "", false),
        (re(r"\[[0-9]+\]"), "", false),
        (
            re(&format!(r"[(（][^)）]*[{SPEECH_SCRIPTS}][^)）]*[)）]")),
            "",
            true,
        ),
        (
            re(&format!(
                r"[{SPEECH_SCRIPTS}\p{{Script=Cyrillic}}\p{{Script=Arabic}}\p{{Script=Thai}}\p{{Script=Devanagari}}]"
            )),
            "",
            true,
        ),
        (re(r"[“”]"), "\"", false),
        (re(r"[‘’]"), "'", false),
        (re(r"\s*[—–]\s*"), ", ", false),
        (re(r"(?i)(?-u:\b)(?:feat|ft)\.\s*"), "featuring ", false),
        (re(r"(?i)(?-u:\b)Vol\.\s*([0-9]+)"), "Volume ${1}", false),
        (re(r"(?i)(?-u:\b)No\.\s*([0-9]+)"), "Number ${1}", false),
        (re(r"(?i)(?-u:\b)Pt\.\s*"), "Part ", false),
        (re(r"(?-u:\b)A&R(?-u:\b)"), "A and R", false),
        (re(r"[*_`]"), "", false),
        (re(r"\s+([.,;:])"), "${1}", false),
        (re(r",\s*,+"), ", ", false),
        (re(r"\s{2,}"), " ", false),
    ]
});

static BRACKET_CUE_RE: LazyLock<Regex> = LazyLock::new(|| re(r"\[([^\]]*)\]"));

/// Converts a display liner-note script into clean spoken prose in `language`
/// while leaving the card's display typography untouched.
pub fn normalize_for_speech(text: &str, language: StoryLanguage) -> String {
    let mut s = text.to_string();
    for (pattern, replacement, english_only) in SPEECH_RULES.iter() {
        if *english_only && language != StoryLanguage::En {
            continue;
        }
        s = pattern.replace_all(&s, *replacement).into_owned();
    }
    s.trim().to_string()
}

/// The exact text sent to Fish: normalized, with any surviving `[brackets]` unwrapped
/// because Fish reads them as delivery cues.
pub fn spoken_text(text: &str, language: StoryLanguage) -> String {
    BRACKET_CUE_RE
        .replace_all(&normalize_for_speech(text, language), "${1}")
        .trim()
        .to_string()
}

/// `<voice>-<first 16 hex of sha256("s3-pro|<referenceId>|1.00|<spoken>")>.mp3`. The
/// `1.00` is the speed, always 1 since the speed setting was removed; it stays in
/// the hash so files voiced by v19 are still found. The free tier is the same
/// model, so it keeps the `s3-pro` name here too.
pub fn cache_filename(voice: VoiceId, spoken: &str) -> String {
    let reference_id = voice.fish_reference_id();
    let digest = Sha256::digest(format!("{FISH_MODEL}|{reference_id}|1.00|{spoken}"));
    let hex = hex::encode(digest);
    format!("{}-{}.mp3", voice.as_str(), &hex[..16])
}

/// Fish returns constant-bitrate MP3, so duration follows from the file size (rounded to 0.01 s).
pub fn estimate_duration_sec(size_bytes: u64) -> f64 {
    let sec = (size_bytes as f64 * 8.0) / (FISH_MP3_KBPS as f64 * 1000.0);
    (sec * 100.0).round() / 100.0
}

/// `encodeURIComponent` leaves `A-Z a-z 0-9 - _ . ! ~ * ' ( )` alone.
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

pub fn audio_url(filename: &str) -> String {
    format!("/audio/{}", utf8_percent_encode(filename, URI_COMPONENT))
}

#[derive(Serialize)]
struct FishRequest<'a> {
    text: &'a str,
    reference_id: &'a str,
    format: &'static str,
    mp3_bitrate: u32,
    prosody: Prosody,
}

#[derive(Serialize)]
struct Prosody {
    speed: u8,
}

/// Speaks liner notes through the Fish Audio cloud TTS API.
pub struct FishTts {
    audio_dir: PathBuf,
    api_key: ApiKeyProvider,
    endpoint: String,
    http: reqwest::Client,
    last_latency_sec: Mutex<Option<f64>>,
}

impl FishTts {
    pub fn new(audio_dir: impl Into<PathBuf>, api_key: ApiKeyProvider) -> std::io::Result<Self> {
        let audio_dir = audio_dir.into();
        std::fs::create_dir_all(&audio_dir)?;
        Ok(Self {
            audio_dir,
            api_key,
            endpoint: FISH_TTS_URL.to_string(),
            http: reqwest::Client::new(),
            last_latency_sec: Mutex::new(None),
        })
    }

    /// Points synthesis at another URL (tests use a local mock server).
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    pub fn audio_dir(&self) -> &Path {
        &self.audio_dir
    }

    fn key(&self) -> Option<String> {
        (self.api_key)().filter(|k| !k.is_empty())
    }

    async fn request_audio(
        &self,
        api_key: &str,
        spoken: &str,
        reference_id: &str,
    ) -> Result<Vec<u8>, TtsError> {
        match self
            .request_model(api_key, spoken, reference_id, FISH_FREE_MODEL)
            .await
        {
            Err(TtsError::Http {
                status: 402 | 429, ..
            }) => {
                self.request_model(api_key, spoken, reference_id, FISH_MODEL)
                    .await
            }
            other => other,
        }
    }

    async fn request_model(
        &self,
        api_key: &str,
        spoken: &str,
        reference_id: &str,
        model: &str,
    ) -> Result<Vec<u8>, TtsError> {
        let body = serde_json::to_vec(&FishRequest {
            text: spoken,
            reference_id,
            format: "mp3",
            mp3_bitrate: FISH_MP3_KBPS,
            prosody: Prosody { speed: 1 },
        })
        .expect("request serializes");
        let res = self
            .http
            .post(&self.endpoint)
            .header("Authorization", format!("Bearer {api_key}"))
            .header("Content-Type", "application/json")
            .header("model", model)
            .body(body)
            .send()
            .await?;
        let status = res.status();
        if !status.is_success() {
            let text = res.text().await.unwrap_or_default();
            return Err(TtsError::Http {
                status: status.as_u16(),
                body: text.chars().take(200).collect(),
            });
        }
        Ok(res.bytes().await?.to_vec())
    }
}

#[async_trait]
impl Tts for FishTts {
    async fn synthesize(
        &self,
        text: &str,
        voice: VoiceId,
        cancel: &CancellationToken,
    ) -> Result<Option<Synth>, TtsError> {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let reference_id = voice.fish_reference_id();
        let Some(api_key) = self.key() else {
            return Ok(None);
        };
        let spoken = spoken_text(text, voice.language());
        if spoken.is_empty() {
            return Ok(None);
        }

        let filename = cache_filename(voice, &spoken);
        let mp3_path = self.audio_dir.join(&filename);
        let build = |size: u64, gen_sec: f64, cached: bool| Synth {
            mp3_path: mp3_path.clone(),
            audio_url: audio_url(&filename),
            duration_sec: estimate_duration_sec(size),
            gen_sec,
            cached,
        };

        if let Ok(meta) = tokio::fs::metadata(&mp3_path).await {
            if meta.is_file() && meta.len() > 0 {
                return Ok(Some(build(meta.len(), 0.0, true)));
            }
        }

        let started = Instant::now();
        let audio = tokio::select! {
            _ = cancel.cancelled() => return Err(TtsError::Cancelled),
            res = tokio::time::timeout(
                FISH_TIMEOUT,
                self.request_audio(&api_key, &spoken, reference_id),
            ) => res.map_err(|_| TtsError::Timeout)??,
        };
        if audio.is_empty() {
            return Err(TtsError::EmptyAudio);
        }

        let mut tmp_name = mp3_path.clone().into_os_string();
        tmp_name.push(".tmp");
        let tmp_path = PathBuf::from(tmp_name);
        tokio::fs::write(&tmp_path, &audio).await?;
        tokio::fs::rename(&tmp_path, &mp3_path).await?;
        let gen_sec = started.elapsed().as_secs_f64();
        *self.last_latency_sec.lock().unwrap() = Some(gen_sec);
        Ok(Some(build(audio.len() as u64, gen_sec, false)))
    }

    fn status(&self) -> TtsStatus {
        if self.key().is_some() {
            TtsStatus {
                online: true,
                engine: TtsEngine::FishAudio,
                last_latency_sec: *self.last_latency_sec.lock().unwrap(),
            }
        } else {
            TtsStatus {
                online: false,
                engine: TtsEngine::Unavailable,
                last_latency_sec: None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::test_server::{MockServer, Reply};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fish(dir: &Path, url: &str, key: Option<&str>) -> FishTts {
        let key = key.map(str::to_string);
        FishTts::new(dir.join("audio"), Arc::new(move || key.clone()))
            .unwrap()
            .with_endpoint(url)
    }

    #[test]
    fn normalizes_display_text_for_speech() {
        let spoken = normalize_for_speech(
            "Yorushika (ヨルシカ) — feat. Vol. 2, No. 1 [link](https://example.com).",
            StoryLanguage::En,
        );
        assert_eq!(spoken, "Yorushika, featuring Volume 2, Number 1 link.");
        assert_eq!(
            spoken_text("The [warmly] A&R man’s pick", StoryLanguage::En),
            "The warmly A and R man's pick"
        );
        assert_eq!(
            spoken_text("王菲的《暧昧》【1】收在专辑里[1]。", StoryLanguage::Zh),
            "王菲的《暧昧》收在专辑里。"
        );
    }

    #[test]
    fn cache_filename_matches_the_typescript_digest() {
        // Computed in Node: sha256("s3-pro|bf322df2096a46f18c579d0baa36f41d|1.00|Hello world.")
        // = bf6af2ea7be8363c83d6aa32...
        assert_eq!(
            cache_filename(VoiceId::FishAdrian, "Hello world."),
            "fish_adrian-bf6af2ea7be8363c.mp3"
        );
        assert_eq!(
            audio_url("fish_adrian-bf6af2ea7be8363c.mp3"),
            "/audio/fish_adrian-bf6af2ea7be8363c.mp3"
        );
    }

    #[test]
    fn estimates_duration_from_size_at_128_kbps() {
        assert_eq!(estimate_duration_sec(16_000), 1.0);
        assert_eq!(estimate_duration_sec(12_345), 0.77); // 0.7715625
        assert_eq!(estimate_duration_sec(80), 0.01); // 0.005 rounds half up like Math.round
        assert_eq!(estimate_duration_sec(0), 0.0);
    }

    #[tokio::test]
    async fn sends_the_exact_fish_request_and_writes_the_cache() {
        let server =
            MockServer::start(|_| Reply::bytes(200, "audio/mpeg", vec![7u8; 16_000])).await;
        let dir = tempfile::tempdir().unwrap();
        let tts = fish(dir.path(), &server.url("/v1/tts"), Some("fish-key"));

        let synth = tts
            .synthesize("Hello — world.", VoiceId::FishAdrian, &CancellationToken::new())
            .await
            .unwrap()
            .unwrap();

        let reqs = server.requests();
        assert_eq!(reqs.len(), 1);
        let req = &reqs[0];
        assert_eq!(req.method, "POST");
        assert_eq!(req.target, "/v1/tts");
        assert_eq!(req.header("authorization"), Some("Bearer fish-key"));
        assert_eq!(req.header("content-type"), Some("application/json"));
        assert_eq!(req.header("model"), Some("s3-pro-free"));
        assert_eq!(req.header("latency"), None);
        assert_eq!(
            String::from_utf8(req.body.clone()).unwrap(),
            r#"{"text":"Hello, world.","reference_id":"bf322df2096a46f18c579d0baa36f41d","format":"mp3","mp3_bitrate":128,"prosody":{"speed":1}}"#
        );
        assert!(!String::from_utf8_lossy(&req.body).contains("latency"));

        let expected = cache_filename(VoiceId::FishAdrian, "Hello, world.");
        assert_eq!(synth.mp3_path, dir.path().join("audio").join(&expected));
        assert_eq!(synth.audio_url, format!("/audio/{expected}"));
        assert_eq!(synth.duration_sec, 1.0);
        assert!(!synth.cached);
        assert_eq!(std::fs::read(&synth.mp3_path).unwrap().len(), 16_000);
        assert!(!dir
            .path()
            .join("audio")
            .join(format!("{expected}.tmp"))
            .exists());
        let status = tts.status();
        assert!(status.online);
        assert_eq!(status.engine, TtsEngine::FishAudio);
        assert!(status.last_latency_sec.is_some());
    }

    #[tokio::test]
    async fn cache_hit_makes_no_request() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let server = MockServer::start(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Reply::bytes(200, "audio/mpeg", vec![1u8; 32_000])
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let tts = fish(dir.path(), &server.url("/v1/tts"), Some("k"));
        let cancel = CancellationToken::new();

        let first = tts
            .synthesize("Same line.", VoiceId::FishAdrian, &cancel)
            .await
            .unwrap()
            .unwrap();
        let second = tts
            .synthesize("Same line.", VoiceId::FishAdrian, &cancel)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(!first.cached);
        assert!(second.cached);
        assert_eq!(second.gen_sec, 0.0);
        assert_eq!(second.duration_sec, 2.0);
        assert_eq!(second.mp3_path, first.mp3_path);
    }

    #[tokio::test]
    async fn no_key_or_nothing_to_say_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let tts = fish(dir.path(), "http://127.0.0.1:9/never", None);
        let cancel = CancellationToken::new();
        assert!(tts
            .synthesize("Hi.", VoiceId::FishAdrian, &cancel)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            tts.status(),
            TtsStatus {
                online: false,
                engine: TtsEngine::Unavailable,
                last_latency_sec: None
            }
        );

        let tts = fish(dir.path(), "http://127.0.0.1:9/never", Some("k"));
        assert!(tts
            .synthesize("ヨルシカ", VoiceId::FishAdrian, &cancel)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn a_refused_free_request_is_retried_on_the_paid_model() {
        for refused in [402, 429] {
            let server = MockServer::start(move |req| {
                if req.header("model") == Some("s3-pro-free") {
                    Reply::text(refused, "fair use")
                } else {
                    Reply::bytes(200, "audio/mpeg", vec![7u8; 16_000])
                }
            })
            .await;
            let dir = tempfile::tempdir().unwrap();
            let tts = fish(dir.path(), &server.url("/v1/tts"), Some("k"));
            let synth = tts
                .synthesize("Hi.", VoiceId::FishAdrian, &CancellationToken::new())
                .await
                .unwrap()
                .unwrap();
            let models: Vec<_> = server
                .requests()
                .iter()
                .map(|r| r.header("model").unwrap().to_string())
                .collect();
            assert_eq!(models, ["s3-pro-free", "s3-pro"]);
            assert_eq!(std::fs::read(&synth.mp3_path).unwrap().len(), 16_000);
        }
    }

    #[tokio::test]
    async fn other_free_failures_are_not_retried() {
        let server = MockServer::start(|_| Reply::text(401, "bad key")).await;
        let dir = tempfile::tempdir().unwrap();
        let tts = fish(dir.path(), &server.url("/v1/tts"), Some("k"));
        let err = tts
            .synthesize("Hi.", VoiceId::FishAdrian, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, TtsError::Http { status: 401, .. }));
        assert_eq!(server.requests().len(), 1);
    }

    #[tokio::test]
    async fn http_errors_carry_status_and_trimmed_body() {
        let server = MockServer::start(|_| Reply::text(402, &"x".repeat(500))).await;
        let dir = tempfile::tempdir().unwrap();
        let tts = fish(dir.path(), &server.url("/v1/tts"), Some("k"));
        let err = tts
            .synthesize("Hi.", VoiceId::FishAdrian, &CancellationToken::new())
            .await
            .unwrap_err();
        match err {
            TtsError::Http { status, ref body } => {
                assert_eq!(status, 402);
                assert_eq!(body.len(), 200);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(err
            .to_string()
            .starts_with("Fish Audio synthesis failed (HTTP 402): "));
    }

    #[tokio::test]
    async fn cancellation_stops_a_request_in_flight() {
        // A server that accepts and never answers.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/tts", listener.local_addr().unwrap());
        let _hold = tokio::spawn(async move {
            let mut conns = Vec::new();
            while let Ok((s, _)) = listener.accept().await {
                conns.push(s);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let tts = fish(dir.path(), &url, Some("k"));

        let pre = CancellationToken::new();
        pre.cancel();
        assert!(tts
            .synthesize("Hi.", VoiceId::FishAdrian, &pre)
            .await
            .unwrap()
            .is_none());

        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            trigger.cancel();
        });
        let started = Instant::now();
        let err = tts
            .synthesize("Hi.", VoiceId::FishAdrian, &cancel)
            .await
            .unwrap_err();
        assert!(matches!(err, TtsError::Cancelled), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            std::fs::read_dir(dir.path().join("audio")).unwrap().count(),
            0
        );
    }

    #[tokio::test]
    async fn preview_uses_the_sample_line() {
        let server = MockServer::start(|_| Reply::bytes(200, "audio/mpeg", vec![1u8; 100])).await;
        let dir = tempfile::tempdir().unwrap();
        let tts = fish(dir.path(), &server.url("/v1/tts"), Some("k"));
        synthesize_preview(&tts, VoiceId::FishAdrian)
            .await
            .unwrap()
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&server.requests()[0].body).unwrap();
        assert_eq!(body["text"], VOICE_PREVIEW_SAMPLE);
        synthesize_preview(&tts, VoiceId::FishYuwei)
            .await
            .unwrap()
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&server.requests()[1].body).unwrap();
        assert_eq!(body["text"], VOICE_PREVIEW_SAMPLE_ZH);
    }
}
