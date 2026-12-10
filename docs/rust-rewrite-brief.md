# Rust rewrite and release prep: brief

Goal: rewrite Liner Notes' backend in Rust inside the Tauri app, then get it ready for an open-source macOS release. Work unattended, verify everything you can yourself, and stop before anything outward-facing.

## Project
- Root: the repository root (internal names still say "sideband"; the product is "Liner Notes").
- What it does: while Spotify plays on macOS, it researches a verified backstory for the song (ChatGPT + web search, every fact must match a real cited URL), voices it with Fish Audio, and reads it at the start of the song while smoothly lowering Spotify's volume.
- Today: Tauri 2 shell (src-tauri, Rust) launches a separate Node daemon (server/*.ts, ~5400 lines, HTTP + SSE on 127.0.0.1:47821) that the React UI (web/src) talks to. Tests: vitest, 17 passing (tests/sideband.test.ts). The current code (API version 2026-12-10-v19) is the source of truth for behaviour and every timing value.
- Live user data: .sideband-data/sideband.sqlite (settings, stories, fact sheets, chat, OAuth tokens, Fish API key) and .sideband-data/audio. Never print, log or commit secrets. Never delete or modify this folder; back it up before reading it for migration tests.

## Decisions already made (do not revisit)
- macOS only for now. Keep Tauri and the React UI. The whole backend moves into the Tauri process in Rust. No Node at runtime, no local HTTP server, no browser mode. The UI talks to Rust through Tauri commands and events. The only listener is a temporary loopback port during an OAuth sign-in, closed afterwards.
- Three required services, all kept: ChatGPT sign-in (keep the existing OpenAI API key fallback), Fish Audio (model s3-pro, same voice, same quality settings as today; do not switch to a lower-quality latency mode), and a Spotify Web API client ID for queue lookahead.
- When the host speaks, exactly as in v19:
  - Only at the start of a song whose story was ready before it started.
  - An uncached song stays silent. Its researched, pre-voiced story goes on the card, and Hear plays it at once.
  - Pressing play at the start (under 1.5s) of a paused song reads its prepared story.
  - No template cold-open line or greeting.
  - Silent on a mid-song boot and on tier C/D stories.
  - A stale-segue rewrite of a prepared story still speaks.
  - Ducking, pre-duck, settle and rapid-skip timings are exactly the current values.
- Research: port the prompts word for word, along with:
  - the URL-citation verification, including the percent-decoding in normalizeUrlKey;
  - the tiers;
  - the 65-word hard cap with its grounded rewrite;
  - the fact-sheet cache and the offline segue rewrite.
- Speech: content-hash mp3 cache. Pre-synthesize every story that will be shown.
- Window: unchanged. Always-on-top, Cmd-Tab works, closing hides it, Cmd-Q quits. No menu bar icon (already removed).
- Keep the "Ask about this song" chat feature and port it.
- Do not port: server/seed-data.ts (test fixture only), compatibility code for old or broken data, the dev "run from source folder" daemon logic.

## Plan, in priority order
If time runs short, finish earlier items properly rather than starting later ones.

0. Setup.
   - git init if needed. Commit the current state as the baseline on main.
   - Do all further work on a branch named rust-rewrite. Commit after each step.
   - Never push, never create a remote repo, never publish anything.
   - Write docs/behaviour-spec.md: every rule the app follows (speaking, ducking, skipping/aborting, lookahead, research, verification, caching, chat, settings, sign-ins), read from the current code and tests. This is the parity checklist.

1. Rust core, module by module, each with tests. Use fakes for Spotify, Fish and OpenAI so tests are deterministic.
   - store: rusqlite with the current schema.
     - Data dir: ~/Library/Application Support/Liner Notes.
     - Tokens and API keys go in the macOS Keychain (keyring crate).
     - First-run migration from the old .sideband-data copies data across and never alters the original.
   - player: a PlayerBridge trait with a Spotify implementation. Use in-process Apple Events, not an osascript subprocess per call. It covers:
     - reading state, position and track;
     - setting the volume and the smooth ramps;
     - the PlaybackStateChanged notification.

     Design the trait so Apple Music or Windows can be added later.
   - voice: Fish client, cache, playback (e.g. rodio), and ducking around playback.
   - auth: ChatGPT dynamic-client OAuth and Spotify PKCE, with token refresh.
   - research: streaming Responses API parsing and citation harvesting, plus everything listed under Research above.
   - engine: an explicit state machine implementing behaviour-spec.md, replacing the flag-and-sequence-number logic of radio-engine.ts.
   - chat.

2. Port all 17 vitest scenarios to Rust tests. Then add a test for every behaviour-spec rule not yet covered. Map each rule to its test in behaviour-spec.md.

3. Live smoke test, headless, no GUI.
   - Run the Rust research and speech path for 2–3 well-known songs (one Chinese), using the existing credentials read programmatically.
   - Compare the output with the Node version for the same songs.
   - Record timings and the scripts in the report. Keep the cost to a few cents.

4. Switch the UI to Tauri commands and events. The look stays the same. Then delete server/, tsx, the server Vite config, the Node-launching code in src-tauri, and Node-only dependencies.

5. Rename every remaining "Sideband"/"sideband" to Liner Notes, except the migration code that reads the old data. This covers the bundle identifier, package names, start-sideband.sh and stale .gitignore entries.

6. First-run onboarding in the existing UI style.
   - A demo first, before any setup: a bundled sample story with its audio, generated once with the existing Fish key for a well-known song with real sources.
   - Then three steps, each validated on the spot:
     - ChatGPT sign-in.
     - Fish key, then speak a test line.
     - Spotify client ID, with step-by-step instructions, a copy button for the redirect URI, then read the queue as a test.

7. Open-source files.
   - MIT LICENSE, with the copyright holder left as a TODO for me.
   - README in English:
     - what it is, with a placeholder for a demo video;
     - requirements (Spotify Premium, ChatGPT, a Fish key) and rough costs;
     - setup and privacy (song titles go to OpenAI and Fish; everything else stays local);
     - build from source.
   - Check that no secret or personal data is tracked in git.

8. Release prep, files only, nothing executed against Apple or GitHub:
   - a GitHub Actions workflow that builds, signs, notarizes and uploads a .dmg on a tag (credentials from repo secrets);
   - Tauri updater config;
   - a Homebrew cask draft;
   - docs/RELEASING.md listing the secrets I must add.

## Rules
- Do not launch the GUI app. GUI launches from this shell get killed, and macOS permission prompts would block. Build it with `pnpm run tauri:build` and inspect the bundle instead.
- Definition of done for the code:
  - cargo test, cargo clippy -D warnings, and the web build all pass;
  - tauri:build succeeds;
  - the bundle contains no Node;
  - report the app size.
- When a decision is not covered here, pick the option closest to current v19 behaviour, and log it in the report.
- Don't add features or settings beyond this list.
- Commit messages in English, ending with: Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>

## Morning report
Write docs/morning-report.md in Chinese, for a non-technical read. It covers:
- what is done, with test results, app size and smoke-test output;
- what is not done and why;
- every decision you made on my behalf;
- a checklist of what I must do myself:
  - sign in to ChatGPT and Spotify;
  - allow the Spotify control permission;
  - listen to a few songs and check the speaking and ducking timing against behaviour-spec.md;
  - fill in the LICENSE holder;
  - add release secrets;
  - record the demo video;
  - create the GitHub repo and push.
