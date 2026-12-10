# Sideband

> A local-first, late-night independent radio liner-notes companion for `Spotify.app` on macOS.

Sideband sits quietly beside your IDE while Spotify plays your own playlists. It never recommends or interrupts your queue—instead, it researches real, verified studio stories, sample origins, and scene context behind the music you listen to, then speaks calmly over smoothly ducked Spotify audio using Fish Audio cloud TTS.

## Core Architecture

- **Companion Playback & Radio Ducking (`server/spotify-bridge.ts`)**: Reads `Spotify.app` via native macOS AppleScript (`Spotify.sdef`). Smoothly eases Spotify's internal `sound volume` down (`600ms` cubic ease-out to 60% of the current volume, never below 15), plays local DJ voice audio via `afplay`, and eases volume back up (`800ms` ease-in-out)—without touching macOS system volume.
- **Anti-Hallucination Two-Stage Pipeline (`server/research-pipeline.ts`)**:
  1. **Stage 0**: MusicBrainz metadata baseline.
  2. **Stage 1 (Researcher)**: OpenAI Responses API (`stream: true, store: false`, `web_search` enabled) with bilingual search support for CJK/non-English tracks, outputting strict confidence-graded JSON Fact Sheets with source citations.
  3. **Stage 2 (Offline Scriptwriter)**: Writes calm, dry late-night radio scripts (KEXP / BBC Radio 6 Music / NTS tone, zero exclamation marks) strictly bound to high-confidence verified facts, with Tier A/B/C/D graceful degradation and real-thread segue checks.
- **Sign in with ChatGPT (`server/chatgpt-auth.ts`)**: OAuth 2.0 + PKCE with `127.0.0.1` loopback Dynamic Client Registration (`dynamic_agent_client`), plus optional `OPENAI_API_KEY` fallback.
- **Voice (`server/tts-service.ts`)**: Fish Audio TTS API (`s3-pro`), voice `Adrian`. Requires a Fish Audio API key, added under Settings → Connections; there is no local fallback.
- **Dual Live Themes**:
  - **A · Glisse (`web/src/themes/GlisseView.tsx`)**: Built with [`glisse`](https://glisse.kelvinzhang.ca) Apple Liquid Glass optical surfaces over nocturnal album-art color blooms.
  - **B · Looseleaf (`web/src/themes/LooseleafView.tsx`)**: Hand-drawn paper liner notes with Daylight Cream Paper and Late-Night Charcoal Paper modes.
- **Local Single-File SQLite (`server/db.ts`)**: Uses Node's built-in `node:sqlite` for verified fact sheets, broadcasts, chat history, OAuth tokens, and preferences.
- **Native macOS Desktop Shell (`src-tauri/`)**: Tauri v2 app with macOS Menu Bar tray icon (click to show/hide Sideband beside your editor).

## Quick Start

### 1. Run as Local Web Companion (Daemon + React UI)

```bash
pnpm install
pnpm run dev
# Open http://127.0.0.1:47820
```

Or production single-port mode (`http://127.0.0.1:47821`):

```bash
pnpm run build
pnpm start
```

### 2. Run / Build the Native macOS Tauri App

```bash
# Development mode (opens native macOS window + Menu Bar tray)
pnpm run tauri:dev

# Production macOS .app bundle -> src-tauri/target/release/bundle/macos/Sideband.app
pnpm run tauri:build
```

### 3. Run Automated Tests

```bash
pnpm test
```
