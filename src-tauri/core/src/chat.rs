//! "Ask about this song": a short grounded chat with the host about the current
//! track. Port of `server/chat-service.ts`.

use std::sync::Arc;

use crate::llm::{LlmClient, LlmRequest, OpenAiCredentials};
use crate::store::Store;
use crate::types::{BroadcastNote, ChatMessage, ChatRole, ChatSource};

pub const CHAT_SYSTEM_PROMPT: &str = "You are the host of Liner Notes, a calm, knowledgeable independent music radio host chatting quietly with a listener.
- Keep answers concise (2-5 sentences), grounded, warm, and dry—never peppy, zero exclamation marks.
- Prioritize verified facts from the provided Fact Sheet and live web search results.
- Never invent studio credits, sample origins, or quotes. If something isn't verified, say so plainly.
- Answer in English by default (or match the listener's language if they write in Chinese, while keeping the same calm radio tone).";

/// Messages read back as context (the new question included).
pub const CHAT_CONTEXT_MESSAGES: usize = 10;
/// Of those, how many become `Listener:` / `Host:` lines in the prompt.
pub const CHAT_PROMPT_TURNS: usize = 6;
/// Citations kept as the reply's sources.
pub const CHAT_MAX_SOURCES: usize = 3;

fn message_id() -> String {
    format!("msg-{}", &uuid::Uuid::new_v4().to_string()[..10])
}

fn iso_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub struct ChatService {
    store: Arc<Store>,
    credentials: Arc<dyn OpenAiCredentials>,
    llm: Arc<dyn LlmClient>,
}

impl ChatService {
    pub fn new(
        store: Arc<Store>,
        credentials: Arc<dyn OpenAiCredentials>,
        llm: Arc<dyn LlmClient>,
    ) -> Self {
        Self {
            store,
            credentials,
            llm,
        }
    }

    /// Saves the question, answers it (from the card's facts when signed out, else with
    /// web search), saves the answer and returns it. A failed model call removes the
    /// question again and returns the error.
    pub async fn ask_about_track(
        &self,
        note: &BroadcastNote,
        question: &str,
    ) -> anyhow::Result<ChatMessage> {
        let user_msg = ChatMessage {
            id: message_id(),
            track_key: note.track_key.clone(),
            role: ChatRole::User,
            content: question.trim().to_string(),
            sources: None,
            created_at: iso_now(),
        };
        self.store.add_chat_message(&user_msg)?;

        let creds = self.credentials.bearer().await.ok();
        let history = self
            .store
            .get_chat_messages(&note.track_key, CHAT_CONTEXT_MESSAGES)?;

        let Some((token, auth_mode)) = creds else {
            let content = if note.verified_facts.is_empty() {
                format!(
                    "No extra notes on file for \"{}\" yet. Sign in with ChatGPT in Settings to look up more about this track.",
                    note.track.name
                )
            } else {
                let bullets: Vec<String> = note
                    .verified_facts
                    .iter()
                    .map(|f| format!("- {} ({})", f.claim, f.source_label))
                    .collect();
                format!(
                    "From the current liner notes for \"{}\":\n{}\n\nSign in with ChatGPT in Settings to ask follow-up questions.",
                    note.track.name,
                    bullets.join("\n")
                )
            };
            let reply = ChatMessage {
                id: message_id(),
                track_key: note.track_key.clone(),
                role: ChatRole::Assistant,
                content,
                sources: Some(
                    note.verified_facts
                        .iter()
                        .map(|f| ChatSource {
                            label: f.source_label.clone(),
                            url: f.source_url.clone(),
                        })
                        .collect(),
                ),
                created_at: iso_now(),
            };
            self.store.add_chat_message(&reply)?;
            return Ok(reply);
        };

        let start = history.len().saturating_sub(CHAT_PROMPT_TURNS);
        let recent_turns: Vec<String> = history[start..]
            .iter()
            .map(|m| {
                let who = match m.role {
                    ChatRole::User => "Listener",
                    ChatRole::Assistant => "Host",
                };
                format!("{who}: {}", m.content)
            })
            .collect();
        let prompt = chat_prompt(note, &recent_turns.join("\n"))?;

        let response = self
            .llm
            .respond(LlmRequest {
                bearer_token: token,
                auth_mode,
                instructions: CHAT_SYSTEM_PROMPT.to_string(),
                input: prompt,
                enable_web_search: true,
                model: None,
                cancel: None,
            })
            .await;
        let response = match response {
            Ok(r) => r,
            Err(err) => {
                // Roll back the unanswered question so a failed request leaves no orphan.
                self.store.delete_chat_message(&user_msg.id)?;
                return Err(err);
            }
        };

        let reply = ChatMessage {
            id: message_id(),
            track_key: note.track_key.clone(),
            role: ChatRole::Assistant,
            content: response.text.trim().to_string(),
            sources: Some(
                response
                    .url_citations
                    .into_iter()
                    .take(CHAT_MAX_SOURCES)
                    .map(|c| ChatSource {
                        label: c.title,
                        url: Some(c.url),
                    })
                    .collect(),
            ),
            created_at: iso_now(),
        };
        self.store.add_chat_message(&reply)?;
        Ok(reply)
    }
}

/// The chat input, word for word as chat-service.ts built it.
pub fn chat_prompt(note: &BroadcastNote, recent_turns: &str) -> anyhow::Result<String> {
    let track = &note.track;
    let album = if track.album.is_empty() {
        "Unknown album".to_string()
    } else {
        track.album.clone()
    };
    let year = track
        .year
        .map_or_else(|| "unknown year".to_string(), |y| y.to_string());
    let facts = serde_json::to_string_pretty(&note.verified_facts)?;
    Ok(format!(
        "Current track: {} — \"{}\" ({album}, {year}).
Verified Fact Sheet:
{facts}

Recent conversation:
{recent_turns}

Answer the listener's latest question calmly and accurately using web search when needed.",
        track.artist, track.name
    ))
}

#[cfg(test)]
mod tests;
