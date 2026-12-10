import { invoke, type InvokeArgs } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  AppSettings,
  BroadcastNote,
  ChatMessage,
  RadioSnapshot,
  SpotifyTrack,
  VoiceId,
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
  patch: Partial<AppSettings> & { openAiApiKey?: string | null; fishApiKey?: string | null }
): Promise<AppSettings> {
  return await call<AppSettings>("update_settings", { patch });
}

export async function selectBroadcast(id: string): Promise<BroadcastNote> {
  return await call<BroadcastNote>("select_broadcast", { id });
}

export async function returnToLiveTrack(): Promise<void> {
  await call("return_to_live");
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

export async function resynthBroadcast(voiceId: VoiceId, speed: number): Promise<void> {
  await call("resynth_broadcast", { voiceId, speed });
}

/** The backend synthesizes the sample and plays it; resolves once playback has started. */
export async function previewVoice(
  voiceId: VoiceId,
  speed: number
): Promise<{ durationSec: number }> {
  return await call<{ durationSec: number }>("preview_voice", { voiceId, speed });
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
export async function testSpotifyQueue(): Promise<{ upcoming: SpotifyTrack[] }> {
  return await call<{ upcoming: SpotifyTrack[] }>("test_spotify_queue");
}

/** Plays the bundled demo story (no accounts needed). */
export async function playDemo(): Promise<{ durationSec: number }> {
  return await call<{ durationSec: number }>("play_demo");
}

export async function getDemoNote(): Promise<BroadcastNote> {
  return await call<BroadcastNote>("get_demo_note");
}
