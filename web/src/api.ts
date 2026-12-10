import { invoke } from "@tauri-apps/api/core";
import type {
  AppSettings,
  BroadcastNote,
  ChatMessage,
  RadioSnapshot,
  VoiceId,
} from "../../shared/types";

const API_BASE =
  typeof window !== "undefined" &&
  (window.location.protocol === "tauri:" ||
    window.location.hostname === "tauri.localhost" ||
    window.location.protocol === "file:")
    ? "http://127.0.0.1:47821"
    : "";

async function parseErrorMessage(res: Response): Promise<string> {
  const text = await res.text().catch(() => "");
  if (text) {
    try {
      const parsed = JSON.parse(text) as { error?: string };
      if (parsed.error) return parsed.error;
    } catch {
      return text;
    }
  }
  return `Request failed (${res.status})`;
}

async function apiJson<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(`${API_BASE}${path}`, init);
  if (!res.ok) {
    throw new Error(await parseErrorMessage(res));
  }
  return (await res.json()) as T;
}

/**
 * Subscribes to the local SSE stream with automatic exponential-backoff reconnection
 * if WKWebView transitions EventSource into CLOSED during daemon startup/restart.
 */
export function subscribeRadioEvents(
  onSnapshot: (snap: RadioSnapshot) => void,
  onConnectionChange?: (connected: boolean) => void
): () => void {
  let stopped = false;
  let es: EventSource | null = null;
  let retryTimer: ReturnType<typeof setTimeout> | null = null;
  let attempt = 0;

  const connect = () => {
    if (stopped) return;
    es = new EventSource(`${API_BASE}/api/events`);
    es.onopen = () => {
      attempt = 0;
      onConnectionChange?.(true);
    };
    es.onmessage = (evt) => {
      attempt = 0;
      onConnectionChange?.(true);
      try {
        onSnapshot(JSON.parse(evt.data) as RadioSnapshot);
      } catch {
        // Ignore malformed frame
      }
    };
    es.onerror = () => {
      onConnectionChange?.(false);
      if (es && es.readyState === EventSource.CLOSED && !stopped) {
        es.close();
        es = null;
        const delayMs = Math.min(4000, 500 * Math.pow(1.6, attempt));
        attempt++;
        retryTimer = setTimeout(connect, delayMs);
      }
    };
  };

  connect();

  return () => {
    stopped = true;
    if (retryTimer) clearTimeout(retryTimer);
    es?.close();
  };
}

export async function fetchSnapshot(): Promise<RadioSnapshot> {
  return await apiJson<RadioSnapshot>("/api/state");
}

export async function updateSettings(
  patch: Partial<AppSettings> & { openAiApiKey?: string | null; fishApiKey?: string | null }
): Promise<AppSettings> {
  return await apiJson<AppSettings>("/api/settings", {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
}

export async function selectBroadcast(id: string): Promise<BroadcastNote> {
  return await apiJson<BroadcastNote>("/api/broadcast/select", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ id }),
  });
}

export async function returnToLiveTrack(): Promise<void> {
  await apiJson("/api/broadcast/live", { method: "POST" });
}

export async function listenCurrentNote(id?: string): Promise<void> {
  await apiJson("/api/broadcast/play", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ id }),
  });
}

export async function stopListening(): Promise<void> {
  await apiJson("/api/broadcast/stop", { method: "POST" });
}

export async function refreshCurrentTrack(): Promise<void> {
  await apiJson("/api/broadcast/refresh", { method: "POST" });
}

export async function resynthBroadcast(voiceId: VoiceId, speed: number): Promise<void> {
  await apiJson("/api/broadcast/resynth", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ voiceId, speed }),
  });
}

export async function previewVoice(
  voiceId: VoiceId,
  speed: number
): Promise<{ audioUrl: string; durationSec: number }> {
  const data = await apiJson<{ ok: boolean; audioUrl: string; durationSec: number }>(
    "/api/voice/preview",
    {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ voiceId, speed }),
    }
  );
  return {
    audioUrl: `${API_BASE}${data.audioUrl}`,
    durationSec: data.durationSec,
  };
}

export async function openExternalUrl(url: string): Promise<void> {
  if (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window) {
    try {
      await invoke("open_external_url", { url });
      return;
    } catch {
      // Fall through to daemon / browser fallback
    }
  }
  try {
    const data = await apiJson<{ openedExternally?: boolean }>("/api/open-url", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ url }),
    });
    if (data.openedExternally) return;
  } catch {
    // Fall through
  }
  window.open(url, "_blank", "noopener,noreferrer");
}

export async function setWindowAlwaysOnTop(pinned: boolean): Promise<void> {
  if (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window) {
    try {
      await invoke("set_always_on_top", { pinned });
    } catch {
      // Ignore outside Tauri runtime
    }
  }
}

export async function askDj(question: string): Promise<ChatMessage> {
  return await apiJson<ChatMessage>("/api/chat", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ question }),
  });
}

export async function startChatGptOAuth(): Promise<{
  authUrl: string;
  openedExternally?: boolean;
}> {
  return await apiJson<{ authUrl: string; openedExternally?: boolean }>(
    "/oauth/chatgpt/start",
    { method: "POST" }
  );
}

export async function signOutChatGpt(): Promise<void> {
  await apiJson("/oauth/chatgpt/signout", { method: "POST" });
}

export async function startSpotifyQueueOAuth(clientId: string): Promise<{
  authUrl: string;
  openedExternally?: boolean;
}> {
  return await apiJson<{ authUrl: string; openedExternally?: boolean }>(
    "/oauth/spotify/start",
    {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ clientId }),
    }
  );
}

export async function disconnectSpotifyQueue(): Promise<void> {
  await apiJson("/oauth/spotify/disconnect", { method: "POST" });
}
