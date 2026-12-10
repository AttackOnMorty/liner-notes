use std::{
    fs::{self, create_dir_all, OpenOptions},
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    thread,
    time::Duration,
};
use tauri::{Manager, RunEvent, WindowEvent};

const EXPECTED_API_VERSION: &str = "2026-12-10-v19";
static SHUTDOWN_STARTED: AtomicBool = AtomicBool::new(false);

struct DaemonState(Mutex<Option<Child>>);

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("Only http(s) URLs are allowed".into());
    }
    #[cfg(target_os = "macos")]
    {
        // Reap `/usr/bin/open` in a short-lived thread so no zombie process lingers
        thread::spawn(move || {
            let _ = Command::new("/usr/bin/open").arg(&url).status();
        });
    }
    Ok(())
}

#[tauri::command]
fn set_always_on_top(window: tauri::Window, pinned: bool) -> Result<(), String> {
    window.set_always_on_top(pinned).map_err(|e| e.to_string())
}

fn is_port_alive(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

fn is_daemon_alive() -> bool {
    is_port_alive(47821)
}

fn daemon_matches_current_version() -> bool {
    let addr: SocketAddr = "127.0.0.1:47821".parse().unwrap();
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let req = "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:47821\r\nConnection: close\r\n\r\n";
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut resp = String::new();
    let _ = stream.read_to_string(&mut resp);
    resp.contains(EXPECTED_API_VERSION)
}

#[cfg(target_os = "macos")]
fn signal_port_listeners(port: u16, signal: &str) {
    let arg = format!("-tiTCP:{port}");
    if let Ok(out) = Command::new("/usr/sbin/lsof")
        .args([arg.as_str(), "-sTCP:LISTEN"])
        .output()
    {
        let pids = String::from_utf8_lossy(&out.stdout);
        for pid in pids.split_whitespace() {
            let _ = Command::new("/bin/kill").args([signal, pid]).status();
        }
    }
}

fn shutdown_daemon_on_port() {
    let addr: SocketAddr = "127.0.0.1:47821".parse().unwrap();
    if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(250)) {
        let req = "POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1:47821\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(req.as_bytes());
    }

    // Give Node up to ~2.2s to smoothly restore Spotify volume, and close SQLite
    for _ in 0..22 {
        if !is_daemon_alive() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    // Fallback: SIGTERM first, then SIGKILL only if still stuck
    if is_daemon_alive() {
        #[cfg(target_os = "macos")]
        {
            signal_port_listeners(47821, "-15");
            for _ in 0..5 {
                if !is_daemon_alive() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            if is_daemon_alive() {
                signal_port_listeners(47821, "-9");
                thread::sleep(Duration::from_millis(150));
            }
        }
    }

}

fn find_sideband_root() -> PathBuf {
    if let Ok(custom) = std::env::var("SIDEBAND_HOME") {
        let p = PathBuf::from(custom);
        if p.join("server/index.ts").exists() {
            return p;
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(parent) = manifest_dir.parent() {
        if parent.join("server/index.ts").exists() {
            return parent.to_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn find_node_binary() -> PathBuf {
    for candidate in [
        "/opt/homebrew/bin/node",
        "/usr/local/bin/node",
        "/usr/bin/node",
    ] {
        let p = PathBuf::from(candidate);
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("node")
}

/// Returns true if the precompiled `dist/server/index.mjs` bundle exists and is
/// at least as new as every TypeScript source under `server/` and `shared/types.ts`.
fn is_precompiled_server_fresh(root: &Path, bundle: &Path) -> bool {
    let Ok(bundle_mtime) = fs::metadata(bundle).and_then(|m| m.modified()) else {
        return false;
    };
    let shared_types = root.join("shared/types.ts");
    if let Ok(m) = fs::metadata(&shared_types).and_then(|m| m.modified()) {
        if m > bundle_mtime {
            return false;
        }
    }
    let Ok(entries) = fs::read_dir(root.join("server")) else {
        return true;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("ts") {
            if let Ok(m) = fs::metadata(&path).and_then(|m| m.modified()) {
                if m > bundle_mtime {
                    return false;
                }
            }
        }
    }
    true
}

fn ensure_daemon_running() -> Option<Child> {
    if is_daemon_alive() {
        if daemon_matches_current_version() {
            return None;
        }
        // Replace stale older daemon from a previous build automatically
        shutdown_daemon_on_port();
    }

    let root = find_sideband_root();
    let precompiled_entry = root.join("dist/server/index.mjs");
    let use_precompiled = is_precompiled_server_fresh(&root, &precompiled_entry);
    let tsx_cli = root.join("node_modules/tsx/dist/cli.mjs");
    let server_entry = root.join("server/index.ts");
    if !use_precompiled && (!tsx_cli.exists() || !server_entry.exists()) {
        return None;
    }

    let data_dir = root.join(".sideband-data");
    let _ = create_dir_all(&data_dir);
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(data_dir.join("daemon.log"))
        .ok();

    let node_bin = find_node_binary();
    let existing_path = std::env::var("PATH").unwrap_or_default();
    let full_path = format!("/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:{existing_path}");

    let mut cmd = Command::new(node_bin);
    cmd.current_dir(&root)
        .env("PATH", full_path)
        .stdin(Stdio::null());
    if use_precompiled {
        cmd.arg(precompiled_entry);
    } else {
        cmd.arg(tsx_cli).arg(server_entry);
    }

    if let Some(f) = log_file {
        if let Ok(f_err) = f.try_clone() {
            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(f_err));
        }
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }

    let child = cmd.spawn().ok()?;

    for _ in 0..150 {
        if is_daemon_alive() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    Some(child)
}

fn stop_owned_daemon(app: &tauri::AppHandle) {
    if SHUTDOWN_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    shutdown_daemon_on_port();
    if let Some(state) = app.try_state::<DaemonState>() {
        if let Ok(mut guard) = state.0.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .manage(DaemonState(Mutex::new(None)))
        .invoke_handler(tauri::generate_handler![
            open_external_url,
            set_always_on_top
        ])
        .setup(|app| {
            let owned_child = ensure_daemon_running();
            if let Ok(mut guard) = app.state::<DaemonState>().0.lock() {
                *guard = owned_child;
            }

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
        .expect("error while building Sideband Tauri application");

    app.run(|app_handle, event| match event {
        RunEvent::Reopen { .. } => {
            show_main_window(app_handle);
        }
        RunEvent::Exit => {
            stop_owned_daemon(app_handle);
        }
        _ => {}
    });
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

