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
| `update_settings` | `patch: Partial<AppSettings> & { fishApiKey?: string \| null }` | `AppSettings` | `PATCH /api/settings` |
| `play_note` | `id?: string` | `null` | `POST /api/broadcast/play` (Hear) |
| `stop_listening` | – | `null` | `POST /api/broadcast/stop` |
| `refresh_current_track` | – | `null` | `POST /api/broadcast/refresh` |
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
| `test_fish_voice` | – | `{ durationSec: number }` | Speak a short test line with the saved Fish key; the backend plays it itself, without ducking Spotify, and resolves once playback has started |
| `test_spotify_queue` | – | `{ playing: boolean, upcoming: SpotifyTrack[] }` | Read the queue once with the connected Spotify account; `playing` is false when nothing is playing (Spotify shares no queue then); fails with why (Premium needed, or couldn’t read) |
| `play_demo` | – | `{ durationSec: number }` | Play the bundled demo story audio (no accounts needed) |
| `get_demo_note` | – | `BroadcastNote` | The bundled demo story card |
| `allow_spotify_prompt` | – | – | Lets macOS ask to control Spotify; called when the onboarding closes, or at launch when it doesn't open |
| `spotify_access` | `{ ask: boolean }` | `"notRunning" \| "undecided" \| "allowed" \| "denied"` | Whether Liner Notes may control Spotify; with `ask`, macOS asks once and this waits for the answer |
| `open_spotify` | – | – | Launches the Spotify desktop app in the background |
| `open_automation_settings` | – | – | Opens System Settings → Privacy & Security → Automation |
