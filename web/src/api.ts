import { invoke, type InvokeArgs } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  AppSettings,
  BroadcastNote,
  ChatMessage,
  RadioSnapshot,
  SpotifyTrack,
} from "../../shared/types";

/**
 * Calls a backend command. A failing command rejects with a user-friendly string;
 * rethrow it as an Error so callers can show `err.message`.
 */
async function call<T>(command: string, args?: InvokeArgs): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (err) {
    throw new Error(
      typeof err === "string" ? err : err instanceof Error ? err.message : String(err)
    );
  }
}

/** Subscribes to engine snapshots pushed by the backend. */
export function subscribeRadioEvents(
  onSnapshot: (snap: RadioSnapshot) => void,
  onConnectionChange?: (connected: boolean) => void
): () => void {
  let stopped = false;
  let unlisten: (() => void) | null = null;

  listen<RadioSnapshot>("radio://snapshot", (event) => onSnapshot(event.payload))
    .then((fn) => {
      if (stopped) {
        fn();
        return;
      }
      unlisten = fn;
      onConnectionChange?.(true);
    })
    .catch(() => onConnectionChange?.(false));

  return () => {
    stopped = true;
    unlisten?.();
  };
}

export async function fetchSnapshot(): Promise<RadioSnapshot> {
  return await call<RadioSnapshot>("get_snapshot");
}

export async function updateSettings(
  patch: Partial<AppSettings> & { fishApiKey?: string | null }
): Promise<AppSettings> {
  return await call<AppSettings>("update_settings", { patch });
}

export async function listenCurrentNote(id?: string): Promise<void> {
  await call("play_note", { id });
}

export async function stopListening(): Promise<void> {
  await call("stop_listening");
}

export async function refreshCurrentTrack(): Promise<void> {
  await call("refresh_current_track");
}

export async function openExternalUrl(url: string): Promise<void> {
  try {
    await call("open_external_url", { url });
  } catch {
    // Nothing else can open it
  }
}

export async function setWindowAlwaysOnTop(pinned: boolean): Promise<void> {
  try {
    await call("set_always_on_top", { pinned });
  } catch {
    // Ignore: the window keeps its current level
  }
}

export async function askDj(question: string): Promise<ChatMessage> {
  return await call<ChatMessage>("ask_dj", { question });
}

/** Opens the browser itself; the result arrives as a snapshot change. */
export async function startChatGptOAuth(): Promise<{ authUrl: string }> {
  return await call<{ authUrl: string }>("start_chatgpt_sign_in");
}

export async function signOutChatGpt(): Promise<void> {
  await call("sign_out_chatgpt");
}

/** Opens the browser itself; the result arrives as a snapshot change. */
export async function startSpotifyQueueOAuth(clientId: string): Promise<{ authUrl: string }> {
  return await call<{ authUrl: string }>("start_spotify_sign_in", { clientId });
}

export async function disconnectSpotifyQueue(): Promise<void> {
  await call("disconnect_spotify");
}

/** Speaks a short test line with the saved Fish Audio key. */
export async function testFishVoice(): Promise<{ durationSec: number }> {
  return await call<{ durationSec: number }>("test_fish_voice");
}

/** Reads the Spotify queue once with the connected account. */
export type SpotifyAccess = "notRunning" | "undecided" | "allowed" | "denied";

/** Whether Liner Notes may control Spotify; with `ask`, macOS asks once and this waits for the answer. */
export async function spotifyAccess(ask: boolean): Promise<SpotifyAccess> {
  return await call<SpotifyAccess>("spotify_access", { ask });
}

export async function openSpotify(): Promise<void> {
  await call("open_spotify");
}

/** System Settings → Privacy & Security → Automation. */
export async function openAutomationSettings(): Promise<void> {
  await call("open_automation_settings");
}

/** `playing` is false when Spotify has nothing playing, so the queue can't be read yet. */
export async function testSpotifyQueue(): Promise<{ playing: boolean; upcoming: SpotifyTrack[] }> {
  return await call<{ playing: boolean; upcoming: SpotifyTrack[] }>("test_spotify_queue");
}

/** Plays the bundled demo story (no accounts needed). */
export async function playDemo(): Promise<{ durationSec: number }> {
  return await call<{ durationSec: number }>("play_demo");
}

/** Lets macOS ask about controlling Spotify; until then the app doesn't read it. */
export async function allowSpotifyPrompt(): Promise<void> {
  await call("allow_spotify_prompt");
}

export async function getDemoNote(): Promise<BroadcastNote> {
  return await call<BroadcastNote>("get_demo_note");
}
