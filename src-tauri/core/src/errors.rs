//! What the user sees when something fails: `toUserFriendlyError` from
//! server/index.ts, plus the abort test the engine used (`isAbortError` in
//! server/radio-engine.ts).
//!
//! Both read the JavaScript error *message*. Rust errors word some failures
//! differently (a reqwest error names the URL, the Responses timeout is its own
//! type), so [`js_message`] first maps those to the message Node would have
//! thrown, keeping the matching order. Fish Audio's key and credit failures are
//! told apart first, so a bad Fish key never reads as an expired ChatGPT session.

use crate::llm::ResponsesTimeout;
use crate::tts::TtsError;

pub const SESSION_EXPIRED: &str = "Your ChatGPT sign-in has ended. Sign in again to keep finding stories.";
pub const FISH_KEY_REJECTED: &str = "Fish Audio didn’t accept this key. Check it and paste it again.";
pub const FISH_NO_CREDIT: &str =
    "Your free Fish Audio use has run out. Add credit to your Fish Audio account to keep hearing stories, at about half a US cent each.";
pub const LOOKUP_FAILED: &str = "Couldn’t look up the story right now — try refreshing in a moment.";
pub const VOICE_FAILED: &str = "Couldn’t prepare the voice for this story.";
pub const NETWORK_FAILED: &str = "Couldn’t reach the network — check your connection and try again.";
pub const TOO_LARGE: &str = "Request was too large.";
pub const SOMETHING_WRONG: &str = "Something went wrong — please try again in a moment.";

/// What `AbortSignal.timeout` rejected with in Node.
const JS_TIMEOUT_MESSAGE: &str = "The operation was aborted due to timeout";
/// What `fetch` rejected with when the request never got an answer.
const JS_FETCH_FAILED: &str = "fetch failed";

/// The message the Node daemon would have seen for this error.
pub fn js_message(err: &anyhow::Error) -> String {
    for cause in err.chain() {
        if cause.downcast_ref::<ResponsesTimeout>().is_some() {
            return JS_TIMEOUT_MESSAGE.to_string();
        }
        if let Some(http) = cause.downcast_ref::<reqwest::Error>() {
            return if http.is_timeout() {
                JS_TIMEOUT_MESSAGE
            } else {
                JS_FETCH_FAILED
            }
            .to_string();
        }
    }
    err.to_string()
}

/// `toUserFriendlyError`: the first matching rule wins (ERR-01).
pub fn friendly_message(raw: &str) -> &'static str {
    let lower = raw.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
    if has(&["401", "unauthorized", "invalid_grant"]) {
        SESSION_EXPIRED
    } else if has(&["429", "rate limit", "quota"]) {
        LOOKUP_FAILED
    } else if has(&["fish audio", "synthesis"]) {
        VOICE_FAILED
    } else if has(&["openai", "responses api", "empty response"]) {
        LOOKUP_FAILED
    } else if has(&["timeout", "abort", "fetch failed", "enotfound"]) {
        NETWORK_FAILED
    } else if has(&["payload too large"]) {
        TOO_LARGE
    } else {
        SOMETHING_WRONG
    }
}

/// `toUserFriendlyError(err)`, after Fish Audio's key (401/403), credit (402) and busy
/// (429) failures; a Fish 429 would otherwise read as a failed story lookup.
pub fn friendly_error(err: &anyhow::Error) -> String {
    for cause in err.chain() {
        if let Some(TtsError::Http { status, .. }) = cause.downcast_ref::<TtsError>() {
            match status {
                401 | 403 => return FISH_KEY_REJECTED.to_string(),
                402 => return FISH_NO_CREDIT.to_string(),
                429 => return VOICE_FAILED.to_string(),
                _ => {}
            }
        }
    }
    friendly_message(&js_message(err)).to_string()
}

/// `isAbortError`: a cancellation, or any error whose message says "aborted". As in
/// v19 that includes timeouts (`The operation was aborted due to timeout`), so a
/// research or voicing timeout ends the live work silently.
pub fn is_abort_error(err: &anyhow::Error) -> bool {
    crate::llm::is_aborted(err) || js_message(err).to_lowercase().contains("aborted")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Aborted;
    use anyhow::anyhow;

    #[test]
    fn maps_errors_in_v19_order_without_leaking_details() {
        let cases = [
            ("OpenAI Responses API (gpt-6.2-sol, HTTP 429): rate limit", LOOKUP_FAILED),
            ("Fish Audio synthesis failed (HTTP 500): upstream", VOICE_FAILED),
            ("Refresh failed (401)", SESSION_EXPIRED),
            ("invalid_grant", SESSION_EXPIRED),
            ("You exceeded your current quota", LOOKUP_FAILED),
            ("OpenAI Responses API (gpt-4.1, HTTP 500): boom", LOOKUP_FAILED),
            ("Empty response from model", LOOKUP_FAILED),
            ("fetch failed", NETWORK_FAILED),
            ("getaddrinfo ENOTFOUND api.openai.com", LOOKUP_FAILED),
            ("getaddrinfo ENOTFOUND example.com", NETWORK_FAILED),
            ("The operation was aborted due to timeout", NETWORK_FAILED),
            ("Payload too large", TOO_LARGE),
            ("disk I/O error", SOMETHING_WRONG),
        ];
        for (raw, want) in cases {
            assert_eq!(friendly_error(&anyhow!(raw.to_string())), want, "{raw}");
        }
        let gpt = friendly_error(&anyhow!(
            "OpenAI Responses API (gpt-6.2-sol, HTTP 429): rate limit"
        ));
        assert!(!gpt.contains("gpt-6.2-sol"));
        let fish = friendly_error(&anyhow!("Fish Audio synthesis failed (HTTP 500): upstream"));
        assert!(!fish.contains("HTTP 500"));
    }

    #[test]
    fn fish_key_and_credit_failures_name_fish_audio() {
        let fish = |status| -> anyhow::Error {
            TtsError::Http {
                status,
                body: "nope".into(),
            }
            .into()
        };
        assert_eq!(friendly_error(&fish(401)), FISH_KEY_REJECTED);
        assert_eq!(friendly_error(&fish(403)), FISH_KEY_REJECTED);
        assert_eq!(friendly_error(&fish(402)), FISH_NO_CREDIT);
        assert_eq!(friendly_error(&fish(429)), VOICE_FAILED);
        assert_eq!(friendly_error(&fish(500)), VOICE_FAILED);
    }

    #[test]
    fn rust_only_wordings_map_back_to_node_messages() {
        let timeout: anyhow::Error = ResponsesTimeout {
            model: "gpt-6.2-sol".into(),
        }
        .into();
        assert_eq!(js_message(&timeout), JS_TIMEOUT_MESSAGE);
        assert_eq!(friendly_error(&timeout), NETWORK_FAILED);
        assert!(is_abort_error(&timeout), "a research timeout is a silent abort");

        let fish_timeout: anyhow::Error = TtsError::Timeout.into();
        assert!(is_abort_error(&fish_timeout));
        let fish_cancel: anyhow::Error = TtsError::Cancelled.into();
        assert!(is_abort_error(&fish_cancel));
        assert!(is_abort_error(&anyhow::Error::from(Aborted)));
        assert!(!is_abort_error(&anyhow!("Fish Audio synthesis failed: empty audio")));
    }

    #[tokio::test]
    async fn reqwest_failures_read_as_fetch_failed_not_as_their_url() {
        // An unparseable URL fails inside reqwest without touching the network.
        let http = reqwest::Client::new()
            .get("not a url at api.openai.com")
            .send()
            .await
            .unwrap_err();
        let err: anyhow::Error = TtsError::Network(http).into();
        assert_eq!(js_message(&err), JS_FETCH_FAILED);
        assert_eq!(friendly_error(&err), NETWORK_FAILED);
    }
}
