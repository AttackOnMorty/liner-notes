# Liner Notes

A small macOS window that tells you the story behind the song playing in Spotify, read aloud over the start of the track, like a late-night radio host.

https://github.com/user-attachments/assets/DEMO_VIDEO_ID

<sub>Sound on. Mazzy Star's "Look On Down From The Bridge" starts in Spotify; the music dips while its story is read, then comes back up.</sub>

Each story is researched with web search, kept only when it rests on facts with a working source link, and voiced with Fish Audio. While it is read, Spotify's volume dips and then comes back. Sources are on the card, so you can check every claim.

## How it behaves

- **Songs coming up in your queue are researched ahead of time.** When one of them starts, its story is read over the opening seconds.
- **A song that wasn't prepared stays silent.** Its story appears on the card when ready; press **Hear** to listen.
- **Pressing play at the very start of a paused song that has a story** reads it.
- **Nothing is read late in a song**, and songs without a solid, sourced story are never read aloud.
- **The speaker button at the top turns reading aloud off**: stories then stay on the card, and **Hear** still reads them.
- You can ask follow-up questions about the current song in the chat box.
- **Stories come in English or Chinese (中文)**, set under Settings → Stories → Language. The voice and the chat answers follow it. It starts in Chinese if that is your Mac's first language.

## Requirements

- macOS 13 or later, with the Spotify desktop app.
- **A ChatGPT account.** You sign in inside the app; research runs through that account.
- **A Fish Audio API key** ([fish.audio](https://fish.audio)). Fish charges by the amount of text spoken, and a story is about 300 characters; see [Fish Audio pricing](https://fish.audio/pricing).
- **Optional: Spotify Premium**, to have the songs in your queue researched before they play. Liner Notes reads your queue through your own free Spotify developer app, and Spotify only allows that for Premium accounts. Spotify's [Developer Policy](https://developer.spotify.com/policy) restricts playing other audio over its music and sending its metadata to AI models, and Liner Notes does both with your queue, so Spotify could switch off your developer app.

ChatGPT and Fish Audio are both needed: there is no offline voice, and Spotify is the only music service.

## Install

```bash
brew install --cask AttackOnMorty/tap/liner-notes
```

Or download the latest `.dmg` from [Releases](../../releases). The app updates itself.

## Setup

The first time you open Liner Notes it plays a sample story, then walks you through four steps. Each one is checked on the spot.

1. **Sign in with ChatGPT.** Your browser opens; come back to the app when it says you're signed in.
2. **Paste your Fish Audio API key**, then press **Test voice**.
3. **Allow access to Spotify.** Spotify opens, then choose **Allow** in the macOS prompt. That is how Liner Notes sees the current song and lowers the volume.
4. **Connect your Spotify queue** (or press **Later** and do it in Settings). Without it, a song you haven't heard before only gets its story on the card, and you press **Hear** to listen.
   1. Open the [Spotify developer dashboard](https://developer.spotify.com/dashboard) and create an app.
   2. Add this redirect URI (the app has a copy button): `http://127.0.0.1:47821/oauth/spotify/callback`
   3. Tick **Web API**, save, and paste the app's Client ID into Liner Notes.
   4. The app reads your queue as a test.

## Privacy

- **Sent to OpenAI:** the title, artist and album of songs being researched, and your chat questions with the song's story.
- **Sent to Fish Audio:** the text of each story, to turn it into speech. Fish Audio's [terms](https://fish.audio/terms) let it use that text to improve its models.
- **Sent to Spotify:** requests for your queue, with your own token.
- **Kept on your Mac:** everything else, including your listening history, stories, audio and settings, in `~/Library/Application Support/Liner Notes`. Sign-in tokens and keys are stored in the macOS Keychain.

There is no Liner Notes server and no analytics.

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
