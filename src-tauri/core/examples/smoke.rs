//! Live smoke test against real data and services, for a human to run on purpose.
//!
//! cargo run -p liner-notes-core --example smoke -- <copy of old .sideband-data> <empty scratch dir>
//!
//! 1. Migrates a COPY of the old Node app's data into the scratch dir (never the original).
//! 2. Checks every migrated story's audio is found under the name the Rust TTS cache computes,
//!    so old voiced stories stay voiced without paying Fish again.
//! 3. Voices one short new line with Fish.
//! 4. Researches three songs the Node version already researched, through the real ChatGPT
//!    sign-in (refreshing the copied token if needed), voices each new story, and prints it
//!    next to the Node story. A refresh rotates the token, so the old app may need to sign
//!    in again afterwards.

use std::{sync::Arc, time::Instant};

use liner_notes_core::{
    auth::ChatGptAuth,
    glue::{AppTokenStore, ChatGptCredentials},
    llm::{OpenAiClient, OpenAiCredentials},
    research::{PrepareMode, PrepareOptions, ResearchPipeline},
    secrets::{MemorySecretStore, SecretStore},
    store::{migrate_legacy, Store, DB_FILE_NAME},
    tts::{cache_filename, spoken_text, FishTts, Tts},
    types::VoiceId,
};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let (legacy, scratch) = (std::path::PathBuf::from(&args[1]), std::path::PathBuf::from(&args[2]));

    // 1. Migration
    let store = Arc::new(Store::open(&scratch)?);
    let secrets = Arc::new(MemorySecretStore::new());
    let report = migrate_legacy(&legacy, &scratch, &store, &*secrets)?;
    println!("migration: {report:?}");

    // 2. Audio cache compatibility
    let (mut voiced, mut found) = (0, 0);
    let ids: Vec<String> = rusqlite::Connection::open(scratch.join(DB_FILE_NAME))?
        .prepare("SELECT id FROM broadcasts")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for note in ids.iter().filter_map(|id| store.get_broadcast_by_id(id).ok().flatten()) {
        let Some(url) = &note.audio_url else { continue };
        voiced += 1;
        let stored = url.trim_start_matches("/audio/");
        let speed = note.voice_speed.unwrap_or(1.0);
        let computed = cache_filename(note.voice_id, speed, &spoken_text(&note.script));
        if computed == stored && store.audio_dir().join(stored).exists() {
            found += 1;
        } else {
            println!("  audio name differs: stored {stored}, computed {computed}");
        }
    }
    println!("audio cache: {found}/{voiced} voiced stories map to the same file name");

    // 3. Fish
    let key_store = secrets.clone();
    let tts = FishTts::new(
        store.audio_dir(),
        Arc::new(move || key_store.fish_api_key().ok().flatten()),
    )?;
    let started = Instant::now();
    let synth = tts
        .synthesize(
            "This is the Rust build of Liner Notes, checking its voice.",
            VoiceId::FishAdrian,
            1.0,
            &CancellationToken::new(),
        )
        .await?;
    match synth {
        Some(s) => println!(
            "fish: {:.1}s audio in {:.1}s, cached={}, file={}",
            s.duration_sec,
            started.elapsed().as_secs_f64(),
            s.cached,
            s.mp3_path.display()
        ),
        None => println!("fish: no key"),
    }

    // 4. Research, compared with the Node version's story for the same song
    let tokens = Arc::new(AppTokenStore::new(store.clone(), secrets.clone()));
    let creds = Arc::new(ChatGptCredentials(Arc::new(ChatGptAuth::new(tokens))));
    if let Err(err) = creds.bearer().await {
        println!("research: not signed in ({err})");
        return Ok(());
    }
    let pipeline = ResearchPipeline::new(store.clone(), creds, Arc::new(OpenAiClient::new()));
    for key in ["eagles::lyin' eyes", "chicago::if you leave me now", "jonathan lee::陰天"] {
        let Some(node) = store.get_latest_broadcast_for_track(key)? else {
            println!("research {key}: no Node story to compare with");
            continue;
        };
        let started = Instant::now();
        let note = pipeline
            .prepare_broadcast_for_track(PrepareOptions {
                track: node.track.clone(),
                previous_note: None,
                recent_categories: vec![],
                voice_id: VoiceId::FishAdrian,
                voice_speed: Some(1.0),
                force_refresh: true,
                mode: PrepareMode::Live,
                cancel: None,
            })
            .await?;
        let research_sec = started.elapsed().as_secs_f64();
        let started = Instant::now();
        let voiced = tts
            .synthesize(&note.script, VoiceId::FishAdrian, 1.0, &CancellationToken::new())
            .await?;
        println!(
            "\n{key}\n  Node: tier {:?}, {} words, {} facts\n    {}\n  Rust: tier {:?}, {} words, {} facts, research {research_sec:.1}s, voice {}\n    {}\n    sources: {}",
            node.tier,
            node.script.split_whitespace().count(),
            node.verified_facts.len(),
            node.script,
            note.tier,
            note.script.split_whitespace().count(),
            note.verified_facts.len(),
            voiced.map_or("none".into(), |v| format!("{:.1}s audio in {:.1}s", v.duration_sec, started.elapsed().as_secs_f64())),
            note.script,
            note.verified_facts.iter().filter_map(|f| f.source_url.clone()).collect::<Vec<_>>().join(" "),
        );
    }
    Ok(())
}
