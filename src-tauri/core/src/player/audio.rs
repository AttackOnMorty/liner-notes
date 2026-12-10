//! Playing the host's voice file, replacing `afplay` in `playLocalFile`
//! (server/spotify-bridge.ts).

use std::path::Path;

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// One voice clip being played.
pub struct VoiceHandle {
    stop: CancellationToken,
    done: oneshot::Receiver<anyhow::Result<()>>,
}

impl VoiceHandle {
    /// `stop` is cancelled to cut the clip off; `done` receives the outcome once
    /// playback has ended, either naturally or because it was stopped.
    pub fn new(stop: CancellationToken, done: oneshot::Receiver<anyhow::Result<()>>) -> Self {
        Self { stop, done }
    }

    /// Cancelling this token stops the clip (`activePlayback.kill("SIGTERM")`).
    pub fn stop_token(&self) -> CancellationToken {
        self.stop.clone()
    }

    /// Resolves when the clip has ended. A stopped clip ends with `Ok`, like
    /// afplay's `close` after SIGTERM.
    pub async fn finished(self) -> anyhow::Result<()> {
        self.done
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("voice playback ended without a result")))
    }
}

/// Plays a local audio file.
pub trait AudioOut: Send + Sync {
    fn play(&self, path: &Path) -> VoiceHandle;
}

#[cfg(target_os = "macos")]
pub use rodio_out::RodioAudioOut;

#[cfg(target_os = "macos")]
mod rodio_out {
    use std::fs::File;
    use std::io::BufReader;
    use std::path::Path;
    use std::time::Duration;

    use anyhow::Context;
    use tokio::sync::oneshot;
    use tokio_util::sync::CancellationToken;

    use super::{AudioOut, VoiceHandle};

    /// How often the playback thread checks for the end of the clip or a stop.
    const POLL_INTERVAL: Duration = Duration::from_millis(10);

    /// Plays mp3 files on the default output device, one thread per clip (rodio's
    /// output stream cannot leave the thread that opened it). Opening the device
    /// per clip, as afplay did, follows the current output device.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct RodioAudioOut;

    impl AudioOut for RodioAudioOut {
        fn play(&self, path: &Path) -> VoiceHandle {
            let stop = CancellationToken::new();
            let (tx, rx) = oneshot::channel();
            let path = path.to_path_buf();
            let thread_stop = stop.clone();
            // If the thread cannot start, `tx` is dropped and `finished` reports it.
            let _ = std::thread::Builder::new()
                .name("liner-notes-voice".into())
                .spawn(move || {
                    let _ = tx.send(play_blocking(&path, &thread_stop));
                });
            VoiceHandle::new(stop, rx)
        }
    }

    fn play_blocking(path: &Path, stop: &CancellationToken) -> anyhow::Result<()> {
        // No output device is the equivalent of afplay failing to spawn: an error.
        let (_stream, handle) =
            rodio::OutputStream::try_default().context("could not open the audio output")?;
        let sink = rodio::Sink::try_new(&handle).context("could not open the audio output")?;
        // afplay exits non-zero on a missing or unreadable file, which the TS
        // bridge treats as the clip ending (`close` resolves). Do the same.
        let Ok(file) = File::open(path) else {
            return Ok(());
        };
        let Ok(source) = rodio::Decoder::new(BufReader::new(file)) else {
            return Ok(());
        };
        sink.append(source);
        while !sink.empty() {
            if stop.is_cancelled() {
                sink.stop();
                break;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
        Ok(())
    }
}
