# UI ↔ backend contract (Tauri commands and events)

Replaces the HTTP routes and SSE stream of the Node daemon. Payload shapes are the TypeScript types in `shared/types.ts`, which `src-tauri/core/src/types.rs` serializes identically. Command arguments are camelCase on the JS side (Tauri's default mapping to snake_case Rust parameters).

Errors: a failing command rejects with a plain string message, already user-friendly. That is the same text the HTTP API put in `{ error }`.

## Event
| Event | Payload | When |
|---|---|---|
| `radio://snapshot` | `RadioSnapshot` | Every time the engine state changes (replaces SSE `/api/events`) |

## Commands
| Command | Args | Returns | Replaces |
|---|---|---|---|
| `get_snapshot` | – | `RadioSnapshot` | `GET /api/state` |
| `update_settings` | `patch: Partial<AppSettings> & { openAiApiKey?: string \| null; fishApiKey?: string \| null }` | `AppSettings` | `PATCH /api/settings` |
| `select_broadcast` | `id: string` | `BroadcastNote` | `POST /api/broadcast/select` |
| `return_to_live` | – | `null` | `POST /api/broadcast/live` |
| `play_note` | `id?: string` | `null` | `POST /api/broadcast/play` (Hear) |
| `stop_listening` | – | `null` | `POST /api/broadcast/stop` |
| `refresh_current_track` | – | `null` | `POST /api/broadcast/refresh` |
| `resynth_broadcast` | `voiceId: VoiceId, speed: number` | `null` | `POST /api/broadcast/resynth` |
| `preview_voice` | `voiceId: VoiceId, speed: number` | `{ durationSec: number }` | `POST /api/voice/preview`. The backend synthesizes the sample and plays it itself, without ducking Spotify. The command resolves once playback has started. |
| `ask_dj` | `question: string` | `ChatMessage` | `POST /api/chat` |
| `start_chatgpt_sign_in` | – | `{ authUrl: string }` | `POST /oauth/chatgpt/start`. The backend opens the browser itself and starts the temporary loopback listener. The outcome arrives as a snapshot change (settings.chatGptSignedIn / lastError). |
| `sign_out_chatgpt` | – | `null` | `POST /oauth/chatgpt/signout` |
| `start_spotify_sign_in` | `clientId: string` | `{ authUrl: string }` | `POST /oauth/spotify/start`. The rest works as for ChatGPT. |
| `disconnect_spotify` | – | `null` | `POST /oauth/spotify/disconnect` |
| `open_external_url` | `url: string` | `null` | existing Tauri command |
| `set_always_on_top` | `pinned: boolean` | `null` | existing Tauri command |

## Onboarding validation (step 6 of the brief)
| Command | Args | Returns | Purpose |
|---|---|---|---|
| `test_fish_voice` | – | `{ durationSec: number }` | Speak a short test line with the saved Fish key (like `preview_voice`) |
| `test_spotify_queue` | – | `{ upcoming: SpotifyTrack[] }` | Read the queue once with the connected Spotify account |
| `play_demo` | – | `{ durationSec: number }` | Play the bundled demo story audio (no accounts needed) |
| `get_demo_note` | – | `BroadcastNote` | The bundled demo story card |
