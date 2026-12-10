//! Live smoke test against real data and services, for a human to run on purpose.
//!
//! cargo run -p liner-notes-core --example smoke -- <copy of old .sideband-data> <empty scratch dir>
//!
//! 1. Migrates a COPY of the old Node app's data into the scratch dir (never the original).
//! 2. Checks every migrated story's audio is found under the name the Rust TTS cache computes,
//!    so old voiced stories stay voiced without paying Fish again.
//! 3. Voices one short new line with Fish.
//! 4. Researches a few songs with ChatGPT, but only if the copied access token is still valid:
//!    it never refreshes, because a refresh rotates the token and would sign the real app out.

use std::{sync::Arc, time::Instant};

use async_trait::async_trait;
use liner_notes_core::{
    keys::make_track_key,
    llm::{AuthMode, OpenAiClient, OpenAiCredentials},
    research::{PrepareMode, PrepareOptions, ResearchPipeline},
    secrets::{MemorySecretStore, OAuthProvider, SecretStore},
    store::{migrate_legacy, Store},
    tts::{cache_filename, spoken_text, FishTts, Tts},
    types::{SpotifyTrack, VoiceId},
};
use tokio_util::sync::CancellationToken;

struct NoRefresh(Arc<MemorySecretStore>);

#[async_trait]
impl OpenAiCredentials for NoRefresh {
    async fn bearer(&self) -> anyhow::Result<(String, AuthMode)> {
        let rec = self
            .0
            .oauth_token(OAuthProvider::Chatgpt)?
            .ok_or_else(|| anyhow::anyhow!("no ChatGPT token"))?;
        let now = chrono::Utc::now().timestamp_millis();
        match rec.expires_at {
            Some(exp) if exp - now > 120_000 => Ok((rec.access_token, AuthMode::ChatgptOauth)),
            _ => anyhow::bail!("ChatGPT access token expired; not refreshing"),
        }
    }
}

fn track(id: &str, artist: &str, name: &str, album: &str, dur: f64) -> SpotifyTrack {
    SpotifyTrack {
        id: id.into(),
        name: name.into(),
        artist: artist.into(),
        album: album.into(),
        artwork_url: None,
        spotify_url: None,
        duration_sec: dur,
        year: None,
        native_subtitle: None,
    }
}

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
    for note in store.list_recent_broadcasts(1000)? {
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

    // 4. Research (skipped if the token would need a refresh)
    let creds = Arc::new(NoRefresh(secrets.clone()));
    if let Err(err) = creds.bearer().await {
        println!("research: skipped ({err})");
        return Ok(());
    }
    let pipeline = ResearchPipeline::new(store.clone(), creds, Arc::new(OpenAiClient::new()));
    for t in [
        track("t1", "TOTO", "Africa", "Toto IV", 295.0),
        track("t2", "周杰倫", "晴天", "葉惠美", 269.0),
        track("t3", "Hall & Oates", "Sara Smile", "Daryl Hall & John Oates", 189.0),
    ] {
        let started = Instant::now();
        let key = make_track_key(&t.artist, &t.name);
        let note = pipeline
            .prepare_broadcast_for_track(PrepareOptions {
                track: t,
                previous_note: None,
                recent_categories: vec![],
                voice_id: VoiceId::FishAdrian,
                voice_speed: Some(1.0),
                force_refresh: true,
                mode: PrepareMode::Live,
                cancel: None,
            })
            .await?;
        println!(
            "research {key}: {:.1}s tier {:?}, {} facts, {} words\n  {}",
            started.elapsed().as_secs_f64(),
            note.tier,
            note.verified_facts.len(),
            note.script.split_whitespace().count(),
            note.script
        );
    }
    Ok(())
}
