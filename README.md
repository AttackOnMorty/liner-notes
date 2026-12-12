<div align="center">
  <img src="src-tauri/icons/128x128@2x.png" width="128" height="128" alt="Liner Notes icon">
  <h1>Liner Notes</h1>
  <p><b>A late-night radio host for Spotify on your Mac, telling the story behind the songs you play.</b></p>

  [![Download](https://img.shields.io/github/v/release/AttackOnMorty/liner-notes?label=download&style=flat-square)](https://github.com/AttackOnMorty/liner-notes/releases/latest)
  ![macOS 13+](https://img.shields.io/badge/macOS-13%2B-blue?style=flat-square)
  [![License: MIT](https://img.shields.io/github/license/AttackOnMorty/liner-notes?style=flat-square)](LICENSE)

  English | [简体中文](README.zh-CN.md)
</div>

https://github.com/user-attachments/assets/6c92b8d1-49a2-4a16-ad62-7cf1ba34c727

<sub>Sound on. Mazzy Star's "Look On Down From The Bridge" starts in Spotify; the music dips while its story is read, then comes back up.</sub>

## Features

- **A story at the start of the song.** Liner Notes reads a short, true story about the track over its opening seconds. The next couple of songs Spotify will play are prepared ahead of time; if you jump to another song, its story appears on the card and **Hear** reads it.
- **Every claim has a source.** Stories are researched with web search and kept only when the facts have working source links, which are on the card.
- **The music makes room.** Spotify's volume dips while the story is read, then comes back up.
- **Ask about the song.** Type a follow-up question and get a short answer.
- **English or Chinese (中文).** The story, the voice and the answers follow your choice.

## Requirements

- **macOS 13 or later**, with the Spotify desktop app. Spotify is the only music service supported.
- **A ChatGPT account.** You sign in inside the app; research runs through that account.
- **A Fish Audio API key** from [fish.audio](https://fish.audio). It voices the stories, and a free account is enough; see the [FAQ](#what-does-it-cost).
- **Optional: Spotify Premium**, to have the next songs prepared before they play. See the [FAQ](#is-this-allowed-by-spotify).

## Install

```bash
brew install --cask AttackOnMorty/tap/liner-notes
```

Or download the `.dmg` from [Releases](https://github.com/AttackOnMorty/liner-notes/releases/latest). The app updates itself.

## Setup

The first time you open Liner Notes it plays a sample story, then walks you through four steps, each checked on the spot: sign in with ChatGPT, paste your Fish Audio key, allow access to Spotify, and connect your Spotify queue (you can skip this one).

<details>
<summary>Connecting the Spotify queue</summary>

1. Open the [Spotify developer dashboard](https://developer.spotify.com/dashboard) and create an app.
2. Add this redirect URI (the app has a copy button): `http://127.0.0.1:47821/oauth/spotify/callback`
3. Tick **Web API**, save, and paste the app's Client ID into Liner Notes.
4. The app reads your queue as a test.

</details>

## Privacy

- **Sent to OpenAI:** the title, artist and album of songs being researched, and your chat questions with the song's story.
- **Sent to Fish Audio:** the text of each story, to turn it into speech. Fish Audio's [terms](https://fish.audio/terms) let it use that text to improve its models.
- **Sent to Spotify:** requests for your queue, with your own token.
- **Kept on your Mac:** everything else, including your listening history, stories, audio and settings, in `~/Library/Application Support/Liner Notes`. Sign-in tokens and keys are stored in the macOS Keychain.

There is no Liner Notes server and no analytics.

## FAQ

### What does it cost?

Usually nothing. Liner Notes is free, research runs through your own ChatGPT account, and the voice uses Fish Audio's free `s3-pro-free` model, which works on an account with no credit. Fish Audio offers it "under fair-use limits" without saying what they are ([pricing](https://docs.fish.audio/developer-guide/models-pricing/pricing-and-rate-limits), December 2026). If it turns a story down, Liner Notes voices it with the paid `s3-pro` model instead: about **half a US cent per story**, roughly $4 per 1,000, from your Fish Audio credit. Each story is voiced once and then kept on your Mac.

### Is this allowed by Spotify?

Reading the current song and changing the volume use the Spotify desktop app on your Mac. Reading your queue goes through your own free Spotify developer app, which Spotify only allows for Premium accounts. Spotify's [Developer Policy](https://developer.spotify.com/policy) restricts playing other audio over its music and sending its metadata to AI models, and Liner Notes does both with your queue, so Spotify could switch off your developer app. Without it, everything still works except preparing stories ahead of time.

### Why was a song not read aloud?

It wasn't prepared ahead of time, it was already well under way, or no story could be backed by a source. If the card has a story, **Hear** reads it.

## Build from source

You need Rust (stable), Node.js 22 with pnpm (only to build the interface), and the Xcode command line tools.

```bash
pnpm install
pnpm run tauri:dev      # run with live reload
pnpm run tauri:build    # -> src-tauri/target/release/bundle/macos/Liner Notes.app
pnpm test               # Rust tests
```

The app is a Tauri window: the interface is React (`web/`), and everything else (Spotify control, research, voice, storage) is Rust in `src-tauri/core`. `docs/behaviour-spec.md` lists every speaking and ducking rule with the test that covers it.

## License

[MIT](LICENSE).

The interface is built on [Looseleaf](https://github.com/kevintngo/looseleaf): the components in `web/src/components/ui`, the drawing code in `web/src/lib/ink` and the KevinSans font come from it, under its MIT license in [`web/src/styles/fonts/LICENSE-looseleaf.txt`](web/src/styles/fonts/LICENSE-looseleaf.txt).
