use std::{
    path::PathBuf,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
};

use liner_notes_core::{
    app::{AppConfig, AppCore, PlaybackStarted, QueueTest, SignInStarted},
    store::SettingsPatch,
    types::{AppSettings, BroadcastNote, ChatMessage, RadioSnapshot, VoiceId},
};
use tauri::{Emitter, Manager, RunEvent, State, WindowEvent};

static SHUTDOWN_STARTED: AtomicBool = AtomicBool::new(false);

struct Core(Arc<AppCore>);

type CmdResult<T> = Result<T, String>;

/// Only web pages are opened, never files or other apps' URL schemes.
fn is_web_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

fn open_in_browser(url: &str) -> CmdResult<()> {
    if !is_web_url(url) {
        return Err("Only http(s) URLs are allowed".into());
    }
    let url = url.to_string();
    // Reap `/usr/bin/open` in a short-lived thread so no zombie process lingers
    thread::spawn(move || {
        let _ = Command::new("/usr/bin/open").arg(&url).status();
    });
    Ok(())
}

#[tauri::command]
fn open_external_url(url: String) -> CmdResult<()> {
    open_in_browser(&url)
}

#[tauri::command]
fn set_always_on_top(window: tauri::Window, pinned: bool) -> CmdResult<()> {
    window.set_always_on_top(pinned).map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_snapshot(core: State<'_, Core>) -> CmdResult<RadioSnapshot> {
    core.0.get_snapshot().await
}

#[tauri::command]
async fn update_settings(core: State<'_, Core>, patch: SettingsPatch) -> CmdResult<AppSettings> {
    core.0.update_settings(patch).await
}

#[tauri::command]
async fn select_broadcast(core: State<'_, Core>, id: String) -> CmdResult<BroadcastNote> {
    core.0.select_broadcast(id).await
}

#[tauri::command]
async fn return_to_live(core: State<'_, Core>) -> CmdResult<()> {
    core.0.return_to_live().await
}

#[tauri::command]
async fn play_note(core: State<'_, Core>, id: Option<String>) -> CmdResult<()> {
    core.0.play_note(id).await
}

#[tauri::command]
async fn stop_listening(core: State<'_, Core>) -> CmdResult<()> {
    core.0.stop_listening().await
}

#[tauri::command]
async fn refresh_current_track(core: State<'_, Core>) -> CmdResult<()> {
    core.0.refresh_current_track().await
}

#[tauri::command]
async fn resynth_broadcast(core: State<'_, Core>, voice_id: VoiceId, speed: f64) -> CmdResult<()> {
    core.0.resynth_broadcast(voice_id, speed).await
}

#[tauri::command]
async fn preview_voice(
    core: State<'_, Core>,
    voice_id: VoiceId,
    speed: f64,
) -> CmdResult<PlaybackStarted> {
    core.0.preview_voice(voice_id, speed).await
}

#[tauri::command]
async fn ask_dj(core: State<'_, Core>, question: String) -> CmdResult<ChatMessage> {
    core.0.ask_dj(question).await
}

#[tauri::command]
async fn start_chatgpt_sign_in(core: State<'_, Core>) -> CmdResult<SignInStarted> {
    let started = core.0.start_chatgpt_sign_in().await?;
    open_in_browser(&started.auth_url)?;
    Ok(started)
}

#[tauri::command]
async fn sign_out_chatgpt(core: State<'_, Core>) -> CmdResult<()> {
    core.0.sign_out_chatgpt().await
}

#[tauri::command]
async fn start_spotify_sign_in(core: State<'_, Core>, client_id: String) -> CmdResult<SignInStarted> {
    let started = core.0.start_spotify_sign_in(client_id).await?;
    open_in_browser(&started.auth_url)?;
    Ok(started)
}

#[tauri::command]
async fn disconnect_spotify(core: State<'_, Core>) -> CmdResult<()> {
    core.0.disconnect_spotify().await
}

#[tauri::command]
async fn test_fish_voice(core: State<'_, Core>) -> CmdResult<PlaybackStarted> {
    core.0.test_fish_voice().await
}

#[tauri::command]
async fn test_spotify_queue(core: State<'_, Core>) -> CmdResult<QueueTest> {
    core.0.test_spotify_queue().await
}

#[tauri::command]
async fn play_demo(core: State<'_, Core>) -> CmdResult<PlaybackStarted> {
    core.0.play_demo().await
}

#[tauri::command]
async fn get_demo_note(core: State<'_, Core>) -> CmdResult<BroadcastNote> {
    core.0.get_demo_note().await
}

/// The data of the Node version this app replaced, when built from this checkout:
/// copied once into the new data folder on first launch. Absent in release builds.
fn legacy_data_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent()?.join(".sideband-data");
    dir.join("sideband.sqlite").exists().then_some(dir)
}

fn shut_down(app: &tauri::AppHandle) {
    if SHUTDOWN_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(core) = app.try_state::<Core>() {
        // Give Spotify its volume back and stop the voice before the process exits.
        tauri::async_runtime::block_on(core.0.shutdown());
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            open_external_url,
            set_always_on_top,
            get_snapshot,
            update_settings,
            select_broadcast,
            return_to_live,
            play_note,
            stop_listening,
            refresh_current_track,
            resynth_broadcast,
            preview_voice,
            ask_dj,
            start_chatgpt_sign_in,
            sign_out_chatgpt,
            start_spotify_sign_in,
            disconnect_spotify,
            test_fish_voice,
            test_spotify_queue,
            play_demo,
            get_demo_note
        ])
        .setup(|app| {
            let config = AppConfig {
                data_dir: None,
                legacy_dir: legacy_data_dir(),
                resources_dir: app.path().resource_dir().ok(),
            };
            let core = tauri::async_runtime::block_on(AppCore::start(config))
                .map_err(|err| format!("Liner Notes couldn't start: {err:#}"))?;

            // Forward every engine state change to the UI.
            let mut snapshots = core.subscribe_snapshots();
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                while snapshots.changed().await.is_ok() {
                    let snapshot = snapshots.borrow_and_update().clone();
                    let _ = handle.emit("radio://snapshot", snapshot);
                }
            });
            app.manage(Core(core));

            app.handle()
                .plugin(tauri_plugin_updater::Builder::new().build())?;
            #[cfg(not(debug_assertions))]
            tauri::async_runtime::spawn(install_update_for_next_launch(app.handle().clone()));

            if let Some(window) = app.get_webview_window("main") {
                // Draw the UI at 80% so the window sits smaller on a 1080p display;
                // the window size in tauri.conf.json is scaled to match.
                let _ = window.set_zoom(0.8);
                #[cfg(target_os = "macos")]
                stay_on_own_space(&window);
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building the Liner Notes app");

    app.run(|app_handle, event| match event {
        RunEvent::Reopen { .. } => {
            show_main_window(app_handle);
        }
        RunEvent::ExitRequested { .. } | RunEvent::Exit => {
            shut_down(app_handle);
        }
        _ => {}
    });
}

/// Downloads and installs a newer signed release, if there is one. The running
/// app is untouched; the new version starts the next time the app is opened.
#[cfg(not(debug_assertions))]
async fn install_update_for_next_launch(app: tauri::AppHandle) {
    use tauri_plugin_updater::UpdaterExt;
    let Ok(updater) = app.updater() else { return };
    if let Ok(Some(update)) = updater.check().await {
        let _ = update.download_and_install(|_, _| {}, || {}).await;
    }
}

/// A floating (always-on-top) window is not tied to a Space by default, so
/// Cmd-Tab never switches to it. Pin it to the Space the user put it on, and
/// bring it forward whenever the app is activated so macOS switches there.
#[cfg(target_os = "macos")]
fn stay_on_own_space(window: &tauri::WebviewWindow) {
    use block2::RcBlock;
    use objc2_app_kit::{NSApplicationDidBecomeActiveNotification, NSWindow, NSWindowCollectionBehavior};
    use objc2_foundation::{NSNotification, NSNotificationCenter};
    use std::ptr::NonNull;

    let Ok(ptr) = window.ns_window() else { return };
    let ns_window = unsafe { &*(ptr as *const NSWindow) };
    ns_window.setCollectionBehavior(NSWindowCollectionBehavior::Managed);

    let window = window.clone();
    let on_activate = RcBlock::new(move |_: NonNull<NSNotification>| {
        if window.is_visible().unwrap_or(false) {
            let _ = window.set_focus();
        }
    });
    let observer = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidBecomeActiveNotification),
            None,
            None,
            &on_activate,
        )
    };
    // Lives for the whole app run.
    std::mem::forget(observer);
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}


#[cfg(test)]
mod tests {
    // API-11, SEC-02
    #[test]
    fn only_http_urls_are_opened() {
        assert!(super::is_web_url("https://open.spotify.com/track/1"));
        assert!(super::is_web_url("HTTP://example.com"));
        assert!(!super::is_web_url("file:///etc/passwd"));
        assert!(!super::is_web_url("spotify:track:1"));
        assert_eq!(
            super::open_in_browser("javascript:alert(1)").unwrap_err(),
            "Only http(s) URLs are allowed"
        );
    }
}
