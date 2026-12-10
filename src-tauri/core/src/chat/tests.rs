//! Chat tests. Rule ids refer to docs/behaviour-spec.md (CHAT).

use std::sync::Arc;

use async_trait::async_trait;

use super::*;
use crate::llm::{AuthMode, UrlCitation};
use crate::test_support::{fact, note_for, track, FakeLlm};
use crate::types::{FactCategory, StoryTier};

struct Creds(Option<AuthMode>);

#[async_trait]
impl OpenAiCredentials for Creds {
    async fn bearer(&self) -> anyhow::Result<(String, AuthMode)> {
        match self.0 {
            Some(mode) => Ok(("bearer-token".into(), mode)),
            None => anyhow::bail!("not signed in"),
        }
    }
}

struct Setup {
    _dir: tempfile::TempDir,
    store: Arc<Store>,
    llm: Arc<FakeLlm>,
    chat: ChatService,
}

fn setup(signed_in: bool) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    let llm = Arc::new(FakeLlm::default());
    let creds = Arc::new(Creds(signed_in.then_some(AuthMode::ChatgptOauth)));
    let chat = ChatService::new(store.clone(), creds, llm.clone());
    Setup {
        _dir: dir,
        store,
        llm,
        chat,
    }
}

fn note(tier: StoryTier) -> BroadcastNote {
    let mut t = track("c1", "Talk Talk", "Life's What You Make It");
    t.album = "The Colour of Spring".into();
    t.year = Some(1986);
    note_for(&t, "note-1", tier, "2026-12-10T00:00:00.000Z")
}

#[tokio::test]
async fn the_question_is_saved_first_trimmed_with_a_msg_id() {
    let s = setup(true);
    *s.llm.text.lock().unwrap() = "  It was cut live.  ".into();
    let n = note(StoryTier::A);
    let reply = s.chat.ask_about_track(&n, "  Who played piano?  ").await.unwrap();
    let saved = s.store.get_chat_messages(&n.track_key, 30).unwrap();
    assert_eq!(saved.len(), 2);
    let q = &saved[0];
    assert_eq!((q.role, q.content.as_str()), (ChatRole::User, "Who played piano?"));
    assert_eq!(q.track_key, n.track_key);
    assert!(q.id.starts_with("msg-") && q.id.len() == 14, "{}", q.id);
    assert_eq!(saved[1], reply);
    assert_eq!(reply.role, ChatRole::Assistant);
    assert_eq!(reply.content, "It was cut live.");
}

#[tokio::test]
async fn the_prompt_holds_the_last_six_of_ten_messages() {
    let s = setup(true);
    let n = note(StoryTier::A);
    for i in 0..12 {
        s.store
            .add_chat_message(&ChatMessage {
                id: format!("old-{i}"),
                track_key: n.track_key.clone(),
                role: if i % 2 == 0 {
                    ChatRole::User
                } else {
                    ChatRole::Assistant
                },
                content: format!("turn {i}"),
                sources: None,
                created_at: format!("2026-12-10T00:00:{i:02}.000Z"),
            })
            .unwrap();
    }
    *s.llm.text.lock().unwrap() = "Answer.".into();
    s.chat.ask_about_track(&n, "Latest?").await.unwrap();
    let input = s.llm.requests.lock().unwrap()[0].input.clone();
    // 10 read back (turn 3..11 plus the question), the last 6 used.
    assert!(!input.contains("turn 6"));
    for line in [
        "Host: turn 7",
        "Listener: turn 8",
        "Host: turn 9",
        "Listener: turn 10",
        "Host: turn 11",
        "Listener: Latest?",
    ] {
        assert!(input.contains(line), "{line}");
    }
    assert_eq!((CHAT_CONTEXT_MESSAGES, CHAT_PROMPT_TURNS), (10, 6));
}

#[tokio::test]
async fn signed_out_answers_from_the_card_facts() {
    let s = setup(false);
    let mut n = note(StoryTier::A);
    n.verified_facts.push(unsourced_fact());
    let reply = s.chat.ask_about_track(&n, "Tell me more").await.unwrap();
    assert_eq!(
        reply.content,
        "From the current liner notes for \"Life's What You Make It\":\n\
         - Recorded live to tape in one take. (Pitchfork)\n\
         - A second fact. (Liner notes)\n\n\
         Sign in with ChatGPT in Settings to ask follow-up questions."
    );
    assert_eq!(
        reply.sources.unwrap(),
        vec![
            ChatSource {
                label: "Pitchfork".into(),
                url: Some("https://pitchfork.com/reviews/test".into())
            },
            ChatSource {
                label: "Liner notes".into(),
                url: None
            }
        ]
    );
    assert!(s.llm.requests.lock().unwrap().is_empty());
    assert_eq!(s.store.get_chat_messages(&n.track_key, 30).unwrap().len(), 2);

    let bare = note(StoryTier::C);
    let reply = s.chat.ask_about_track(&bare, "Anything?").await.unwrap();
    assert_eq!(
        reply.content,
        "No extra notes on file for \"Life's What You Make It\" yet. Sign in with ChatGPT in Settings to look up more about this track."
    );
    assert_eq!(reply.sources, Some(Vec::new()));
}

fn unsourced_fact() -> crate::types::VerifiedFact {
    crate::types::VerifiedFact {
        claim: "A second fact.".into(),
        source_label: "Liner notes".into(),
        source_url: None,
        ..fact(FactCategory::SenseOfPlace)
    }
}

#[tokio::test]
async fn online_the_request_matches_v19() {
    let s = setup(true);
    *s.llm.text.lock().unwrap() = "Answer.".into();
    let n = note(StoryTier::A);
    s.chat.ask_about_track(&n, "Who produced it?").await.unwrap();
    let req = s.llm.requests.lock().unwrap()[0].clone();
    assert_eq!(req.instructions, CHAT_SYSTEM_PROMPT);
    assert!(req.enable_web_search);
    assert!(req.cancel.is_none(), "chat is never aborted");
    assert_eq!(req.model, None);
    assert_eq!((req.bearer_token.as_str(), req.auth_mode), ("bearer-token", AuthMode::ChatgptOauth));
    let facts = serde_json::to_string_pretty(&n.verified_facts).unwrap();
    assert_eq!(
        req.input,
        format!(
            "Current track: Talk Talk — \"Life's What You Make It\" (The Colour of Spring, 1986).\n\
             Verified Fact Sheet:\n{facts}\n\n\
             Recent conversation:\nListener: Who produced it?\n\n\
             Answer the listener's latest question calmly and accurately using web search when needed."
        )
    );

    let mut unknown = note(StoryTier::C);
    unknown.track.album.clear();
    unknown.track.year = None;
    let prompt = chat_prompt(&unknown, "").unwrap();
    assert!(prompt.starts_with(
        "Current track: Talk Talk — \"Life's What You Make It\" (Unknown album, unknown year).\nVerified Fact Sheet:\n[]"
    ));
}

#[tokio::test]
async fn a_failed_answer_removes_the_question_and_returns_the_error() {
    let s = setup(true);
    *s.llm.fail.lock().unwrap() = Some("OpenAI Responses API (x, HTTP 500): boom".into());
    let n = note(StoryTier::A);
    let err = s.chat.ask_about_track(&n, "Hello?").await.unwrap_err();
    assert!(err.to_string().contains("HTTP 500"));
    assert!(s.store.get_chat_messages(&n.track_key, 30).unwrap().is_empty());
}

#[tokio::test]
async fn the_reply_keeps_the_first_three_citations() {
    let s = setup(true);
    *s.llm.text.lock().unwrap() = "Answer.".into();
    *s.llm.citations.lock().unwrap() = (1..=5)
        .map(|i| UrlCitation {
            title: format!("Source {i}"),
            url: format!("https://example.com/{i}"),
        })
        .collect();
    let reply = s.chat.ask_about_track(&note(StoryTier::A), "Q").await.unwrap();
    let sources = reply.sources.unwrap();
    assert_eq!(sources.len(), CHAT_MAX_SOURCES);
    assert_eq!(sources[2].label, "Source 3");
    assert_eq!(sources[2].url.as_deref(), Some("https://example.com/3"));
}

#[tokio::test]
async fn chat_is_keyed_by_song_so_a_new_story_keeps_the_history() {
    let s = setup(false);
    let first = note(StoryTier::A);
    s.chat.ask_about_track(&first, "One").await.unwrap();
    let mut refreshed = note(StoryTier::B);
    refreshed.id = "note-2".into();
    s.chat.ask_about_track(&refreshed, "Two").await.unwrap();
    let all = s.store.get_chat_messages(&first.track_key, 30).unwrap();
    assert_eq!(all.len(), 4);
    assert_eq!(all[0].content, "One");
}
