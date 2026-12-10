# Liner Notes behaviour spec (parity checklist)

Source of truth: the Node daemon at API version `2026-12-10-v19` (`server/index.ts:29`). Every rule below was read from the code; `file:line` points at it. File prefixes: `RE` = `server/radio-engine.ts`, `SB` = `server/spotify-bridge.ts`, `RP` = `server/research-pipeline.ts`, `DB` = `server/db.ts`, `IX` = `server/index.ts`, `CA` = `server/chatgpt-auth.ts`, `SQ` = `server/spotify-queue.ts`, `TS` = `server/tts-service.ts`, `CS` = `server/chat-service.ts`, `TY` = `shared/types.ts`, `T` = `tests/sideband.test.ts`.

Definitions used throughout:
- **trackKey** = `makeTrackKey(artist, name)` (STO-21). Track identity everywhere is the trackKey, not the Spotify id, except for snapshot change detection (POLL-12).
- **hasAuth** = `settings.openaiAuthMode !== "none"`.
- **audio ready for voice** = audio file exists AND `note.voiceId == settings.voiceId` AND (`note.voiceSpeed` undefined OR `|note.voiceSpeed − settings.voiceSpeed| ≤ 0.01`) (`RE:468-478`).
- **speakable tier** = tier `A` or `B` (`RE:297-300`).
- **segue label** of a note = `` `${track.artist} — ${normalizeTrackTitle(track.name)}` `` (space, em dash, space) (`RE:463-466`, `RP:796-797`).
- **friendly(err)** = `toUserFriendlyError` (ERR-01).

Every rule ends with a `Test:` line for the Rust port to fill in. Where a vitest scenario already covers a rule, it is named in brackets.

---

## 1. Playback detection & polling (POLL)

- **POLL-01** On start: register the playback-notification handler, poll Spotify once at once, then every 500 ms (`RE:183-193`).
  Test: TODO
- **POLL-02** The upcoming-queue poll runs on its own 12 000 ms interval (`RE:195-197`).
  Test: TODO
- **POLL-03** Polls never overlap: a poll (timer or notification) that starts while one is in flight returns immediately; same for queue polls (`RE:303-304`, `RE:481`).
  Test: TODO
- **POLL-04** The `com.spotify.client.PlaybackStateChanged` distributed notification triggers an extra poll, debounced 15 ms (trailing) (`SB:158-171`, `SB:294-301`, `RE:186-188`).
  Test: TODO
- **POLL-05** Spotify not running → state `{running:false, playerState:"stopped", volume:80, positionSec:0, track:null}` (`SB:30-39`).
  Test: TODO
- **POLL-06** `playerState` is `"playing"` or `"paused"` as reported, anything else `"stopped"`; `volume` = sound volume (NaN → 0); `positionSec` rounded to 1 decimal (`SB:42-46`).
  Test: TODO
- **POLL-07** Player stopped → `track:null` and the cached track metadata is cleared (`SB:48-52`).
  Test: TODO
- **POLL-08** Track = `{id, name, artist, album, artworkUrl?, spotifyUrl?, durationSec}`; raw duration > 10 000 is treated as ms (÷1000); `durationSec` rounded to 1 decimal; empty id or empty name → `track:null`; metadata is re-read only when the track id changes (`SB:57-84`).
  Test: TODO
- **POLL-09** A transient read error (any failure other than POLL-10) is ignored for the 1st and 2nd consecutive time; from the 3rd on, the fallback state `{running:true, playerState:"stopped", volume:80, positionSec:0, track:null}` is applied. Any successful read resets the counter (`RE:311-320`, `SB:457-465`).
  Test: TODO
- **POLL-10** Permission error (message contains `-1743` or, case-insensitive, `not authorized`) → `lastBridgeError = "Allow Liner Notes to read Spotify: System Settings → Privacy & Security → Automation → Liner Notes."` and state `{running:true, stopped, volume:80, pos:0, track:null}`, not transient. Any successful read clears `lastBridgeError` (`SB:444-456`, `SB:476`, `SB:489`).
  Test: TODO
- **POLL-11** Every player request times out after 6000 ms (counts as a transient error) (`SB:341-345`).
  Test: TODO
- **POLL-12** After a poll, a snapshot is emitted only if `running`, `playerState`, `track.id` or `lastBridgeError` changed; position-only changes never emit (`RE:322-331`, `RE:439-441`).
  Test: TODO
- **POLL-13** Each non-transient poll records `lastSpotifyPollAtMs` = now; it dates the known state handed to ducking (DUCK-21) (`RE:317-320`).
  Test: TODO
- **POLL-14** Before the first poll the state is `{running:false, playerState:"stopped", volume:80, positionSec:0, track:null}` (`RE:81-87`).
  Test: TODO
- **POLL-15** On boot, `currentNote` = the newest stored broadcast (by `created_at`) (`RE:129`, `DB:228-230`).
  Test: TODO
- **POLL-16** Stop/shutdown: cancel settle timer, queue-refresh timer and live abort; clear both intervals; drop the notification handler; dispose the player (kills voice and ramps) (`RE:238-247`, `SB:218-228`).
  Test: TODO

## 2. Track change handling (TRK)

- **TRK-01** A track change is: `running && track && trackKey !== lastSeenLiveTrackKey`. The first one after start is the *boot track* (`RE:359-364`).
  Test: TODO
- **TRK-02** On a change: `lastSeenLiveTrackKey = activeLiveTrackKey = key`, `trackEnteredAtMs = now`, `preDuckedForKey = null` (`RE:385-388`).
  Test: TODO
- **TRK-03** Rapid skip: every non-boot change records its timestamp; timestamps older than 6000 ms are dropped; rapid when ≥ 2 remain (`RE:377-383`, `RE:38`).
  Test: TODO
- **TRK-04** Every live track change bumps a sequence number and cancels: the pending settle wait (resolves "not settled"), the pending queue refresh, and the active live abort controller (`RE:637-638`, `RE:200-218`).
  Test: TODO [vitest "aborts in-flight LLM request…" T:562]
- **TRK-05** Work belonging to a superseded sequence is dropped: no card update, no progress change, no speech (`RE:674`, `RE:764-769`, `RE:815`, `RE:837`).
  Test: TODO
- **TRK-06** Mid-song boot = boot track AND not a forced upgrade AND `positionSec ≥ 25` (`RE:652-656`, `RE:41`).
  Test: TODO [vitest "stays silent (card only) if app boots mid-song…" T:601]
- **TRK-07** In-flight join: if not forced and a prepare (lookahead or live) for this trackKey is in flight → restore volume if ducked, set `researchProgress {phase:"searching"}`, clear `lastError`, emit, await it (a throw counts as null). Note → `currentNote`, segue-context candidate, emit, queue refresh in 1000 ms, **no speech**. Null → fall through to TRK-08 (`RE:659-685`).
  Test: TODO
- **TRK-08** `needsFreshResearch = forceUpgrade || !cached || (cached.sourceMode == "minimal_id" && hasAuth) || hasStaleSegue`, with `hasStaleSegue = cached.segueFrom set && cached.segueFrom != expected segue label of prevLiveNote (null if none) && hasAuth` (`RE:687-700`).
  Test: TODO
- **TRK-09** Scene A (cached, no fresh research needed): no settle wait. If not mid-song boot and speakable tier and audio not ready for voice → `researchProgress {phase:"voicing"}`, emit, synthesize with an abort controller, save the voiced note. Then `currentNote = note`, clear progress and error, emit, auto-speak (SPK-03) unless mid-song boot, queue refresh in 1000 ms (`RE:723-780`).
  Test: TODO [vitest T:601 "plays cached Ready tracks with 0ms debounce"]
- **TRK-10** Scene A synthesis failure (non-abort) is only logged; the note is still shown and auto-speak still runs (it then hits SPK-09) (`RE:757-761`).
  Test: TODO
- **TRK-11** Scene B (needs research): immediately `researchProgress {trackKey, track, phase:"searching", startedAt: ISO now}`, clear `lastError`, emit (`RE:783-790`).
  Test: TODO
- **TRK-12** Settle wait: 0 ms if forced or mid-song boot; 1600 ms if rapid skipping; else 600 ms. Cancelled or superseded → stop (`RE:799-816`, `RE:36-37`).
  Test: TODO [vitest "rapidly skips uncached tracks with zero wasted requests" T:519]
- **TRK-13** After settling: new abort controller; queue refresh in 500 ms for the boot track or a mid-song boot, else 2500 ms (`RE:818-824`, `RE:39`).
  Test: TODO
- **TRK-14** Research call: `ensurePreparedNote(track, voiceId, voiceSpeed, forceRefresh = forceUpgrade || (minimal_id && hasAuth), seq, prevLiveNote, signal)` (`RE:827-835`).
  Test: TODO
- **TRK-15** `prevLiveNote` = last segue-context note, but null when the previous track was left after < 12 000 ms or when that note is for this same trackKey (`RE:642-650`).
  Test: TODO
- **TRK-16** Abort: aborted research or synthesis returns null; an abandoned track never reaches TTS (`RE:919`, `RE:951`, `RE:968`, `RE:980`, `TS:79`).
  Test: TODO [vitest T:562]
- **TRK-17** `ensurePreparedNote`: if seq current, set `researchProgress {phase:"searching"}` + clear error + emit, unless already "searching" for this key with no error; register the task in the in-flight map under trackKey (`RE:901-916`, `RE:984-985`).
  Test: TODO
- **TRK-18** Inside it: use cached note unless forced, minimal_id (with auth) or stale segue (same rule as TRK-08, segue base = given previous note, else last context note if different key); otherwise call the pipeline in mode `"live"` (`RE:918-949`).
  Test: TODO
- **TRK-19** Inside it: speakable tier and (no audio file or `voiceId` differs) → phase `"voicing"` (keeps `startedAt`), synthesize, save voiced note (`RE:953-978`).
  Test: TODO [vitest "stays silent on an uncached song…" T:492 asserts audioUrl set]
- **TRK-20** `ensurePreparedNote` outcome: success (not aborted, seq current) → `currentNote = note`; non-abort error → `lastError = friendly` (seq current), return null; always remove the in-flight entry; if seq current clear `researchProgress` and emit (`RE:986-1009`).
  Test: TODO
- **TRK-21** Live track change error (non-abort): if seq current → progress null, `lastError = friendly`, emit; restore volume if ducked (`RE:844-855`).
  Test: TODO
- **TRK-22** If ducked/speaking when a change arrives: `willSpeakImmediately` → keep the duck and cut only the voice (DUCK-13); otherwise full restore (DUCK-12). `willSpeakImmediately = !midSongBoot && !needsFreshResearch && cached && playing && within 72% window && speakable && audio ready for voice` (`RE:706-721`).
  Test: TODO
- **TRK-23** Scene A superseded while it would have spoken → restore volume if ducked (`RE:764-768`).
  Test: TODO
- **TRK-24** Press play from start: previous state ≠ playing, now playing, track present, `positionSec < 1.5`, trackKey == `lastSeenLiveTrackKey`, `currentNote.trackKey` == that key, no `researchProgress` → auto-speak `currentNote` (SPK-03) (`RE:345-357`).
  Test: TODO [vitest "reads the prepared story when play is pressed at the start…" T:661]
- **TRK-25** Select history note: bump seq, cancel settle/queue-refresh/live abort, `currentNote = note`, clear progress and error, emit; unknown id → null (`RE:249-260`).
  Test: TODO
- **TRK-26** Return to live: no live track → return `currentNote` unchanged; else bump seq; a stored note for the live key → show it (no speech), clear progress/error, emit; else run a live track change with no meta (600 ms settle, not boot, not rapid) and return null (`RE:262-277`).
  Test: TODO
- **TRK-27** Auth updated: emit, poll queue now; if a live track exists and has no stored note or a `minimal_id` note → forced live track change (0 ms settle, fresh research, no speech) (`RE:285-295`).
  Test: TODO
- **TRK-28** Refresh: target = live track, else `currentNote.track`, else null; bump seq; `ensurePreparedNote(forceRefresh=true)` with no abort signal (skips cached note and cached fact sheet); never speaks (`RE:1012-1025`, `RP:725`).
  Test: TODO
- **TRK-29** All timing values (600, 1600, 6000, 2500, 12 000 ms, 25 s) are injectable for tests (`RE:21-42`, `RE:126`, `T:461-468`).
  Test: TODO

## 3. When the host speaks (SPK)

- **SPK-01** Only speakable tiers (A, B) are ever spoken automatically; C and D are silent (`RE:297-300`, `RE:881-885`).
  Test: TODO
- **SPK-02** Exactly three automatic triggers: Scene A cached ready note (TRK-09, `RE:775-777`); stale-segue-only rewrite (SPK-06); press play from start (TRK-24). Nothing else speaks on its own (uncached research, in-flight join, mid-song boot, refresh, auth update, lookahead).
  Test: TODO
- **SPK-03** Auto-speak gates, all required: Spotify `playing`; `activeLiveTrackKey == note.trackKey`; NOT (`dur > 30 && pos > dur × 0.72`) with `dur = live durationSec || note durationSec || 240`; speakable tier. Any gate failing → restore volume if ducked, no speech (`RE:858-886`).
  Test: TODO
- **SPK-04** Never on a mid-song boot (`RE:775`, `RE:840`).
  Test: TODO [vitest T:601]
- **SPK-05** Uncached song: stays silent; its researched and voiced story goes on the card (`RE:837-843`).
  Test: TODO [vitest T:492]
- **SPK-06** Stale-segue rewrite still speaks: when cached note exists, is not `minimal_id`, has a stale segue, and not forced → after research, auto-speak (SPK-03) unless mid-song boot (`RE:795-796`, `RE:840-842`).
  Test: TODO
- **SPK-07** Pausing and resuming mid-song never repeats the story (TRK-24 needs pos < 1.5) (`RE:351`).
  Test: TODO [vitest T:661]
- **SPK-08** Only `note.script` is spoken: no greeting, cold-open or template line exists in any spoken path.
  Test: TODO
- **SPK-09** Manual play (Hear) has no tier, position or playing gate. It ensures audio (TTS-14); still no audio → restore volume if ducked, `lastError = "Connect Fish Audio in Settings to hear the stories."`, emit (`RE:1127-1143`).
  Test: TODO
- **SPK-10** Before speaking, a non-null `lastError` is cleared and emitted (`RE:1145-1148`).
  Test: TODO
- **SPK-11** Speaking passes ducking settings, `noteId`, `durationSec = audioDurationSec`, the last polled state and its timestamp (`RE:1149-1158`).
  Test: TODO
- **SPK-12** Speaking error → restore volume if ducked, `lastError = friendly`, emit (`RE:1159-1166`).
  Test: TODO

## 4. Ducking & volume (DUCK)

- **DUCK-01** Ducked volume = `max(15, min(orig, round(orig × duckingRatio)))`; floor 15 (`SB:829-832`, `SB:694-697`).
  Test: TODO
- **DUCK-02** Duck only if `duckingEnabled && duckingRatio < 0.99 && running && playing` and `orig > duckVol` (`SB:821-825`, `SB:835`).
  Test: TODO
- **DUCK-03** If already ducked (saved volume exists, e.g. pre-duck or previous story), the saved volume is the original, not the current one (`SB:828`).
  Test: TODO
- **DUCK-04** Duck down: phase `ducking_down {originalVolume, duckedVolume}`; if current volume > duckVol + 3 → ramp current→duckVol over `duckDownMs` (default 600) easeOut, then wait 90 ms; else wait 70 ms (`SB:836-852`).
  Test: TODO
- **DUCK-05** Phase `speaking {active:true, originalVolume?, duckedVolume? (only when ducking), speakingNoteId, speakingStartedAtMs (epoch ms when playback starts), speakingDurationSec, sentenceTimings}`; then play the mp3 to the end (`SB:860-871`).
  Test: TODO
- **DUCK-06** After the voice ends: wait 130 ms, phase `restoring {originalVolume, duckedVolume}`, ramp duckVol→orig over `duckUpMs` (default 800) easeInOut, clear saved volume (`SB:874-886`).
  Test: TODO
- **DUCK-07** Ducking off (or ratio ≥ 0.99) while a saved volume exists → set Spotify straight back to it (no ramp) before speaking (`SB:853-858`).
  Test: TODO
- **DUCK-08** Supersession: each broadcast, stop, pre-duck and interrupt takes a new token; older operations bail at their next await; only the current one cleans up (saved volume left → emergency restore, else `idle {active:false}`) (`SB:812`, `SB:887-896`).
  Test: TODO
- **DUCK-09** Ramp: `steps = max(4, round(ms/50))`, step delay `ms/steps`; easeOut `1-(1-t)^3`; easeInOut `t<0.5 ? 4t³ : 1-(-2t+2)³/2`; each value rounded and clamped 0–100, consecutive duplicates skipped, last value forced to target. A new ramp cancels the running one (`SB:606-655`).
  Test: TODO
- **DUCK-10** Set volume rounds and clamps 0–100 (`SB:570-572`).
  Test: TODO
- **DUCK-11** A new broadcast first cancels pre-duck timer, ramp and current voice (`SB:812-816`).
  Test: TODO
- **DUCK-12** Stop (default fade 800 ms): cut voice, ramp and pre-duck at once; if a saved volume exists read fresh state and, if running, non-transient and below saved → phase `restoring`, ramp to saved over 800 ms easeInOut; then (if still current) set volume = saved, clear it, phase `idle` (`SB:737-775`).
  Test: TODO
- **DUCK-13** Interrupt-keep-duck: new token, cancel pre-duck timer, ramp and voice; saved volume and lowered level kept (`SB:661-667`).
  Test: TODO
- **DUCK-14** Pre-duck trigger (same track still playing): `upNext.status == "ready"`, `durationSec > 15`, not ducked/active, `0.1 < remaining ≤ 1.6 s`, not already pre-ducked for the up-next key, up-next stored note has speakable tier and an existing audio file (`RE:407-434`).
  Test: TODO
- **DUCK-15** Pre-duck action: skip if ducking off, ratio ≥ 0.99, or already ducked; mark pre-duck in progress; needs running + playing + non-transient state; save original, ramp orig→duckVol over `duckDownMs` easeOut. Ducking status phase is not changed (`SB:674-716`).
  Test: TODO
- **DUCK-16** Pre-duck watchdog: 4500 ms after start, if not superseded and a saved volume remains → smooth stop (DUCK-12), e.g. Repeat One (`SB:703-708`).
  Test: TODO
- **DUCK-17** "Ducked or active" = ducking active OR saved volume present OR pre-duck in progress (`SB:379-385`).
  Test: TODO
- **DUCK-18** Pause while ducked/speaking/pre-ducking (previous `playing` → now not `playing`) → clear `preDuckedForKey`, smooth stop (`RE:335-343`).
  Test: TODO
- **DUCK-19** Stop command → stop (DUCK-12); emit once if nothing emitted meanwhile (`RE:1169-1175`).
  Test: TODO
- **DUCK-20** Quit: stop broadcast (restoring volume) before disposing the engine (`IX:415-416`).
  Test: TODO
- **DUCK-21** Fresh state for ducking: reuse the last polled state if < 250 ms old and newer than the last volume change; else read playback state (`SB:718-731`).
  Test: TODO
- **DUCK-22** Every ducking status change emits a snapshot (`SB:416-419`, `IX:347-349`).
  Test: TODO

## 5. Queue lookahead (LOOK)

- **LOOK-01** Runs on the 12 s interval, after track changes (1000 / 500 / 2500 ms, TRK-07/09/13) and on auth updates (TRK-27). A newer scheduled refresh replaces a pending one; delay ≤ 0 polls at once (`RE:220-236`).
  Test: TODO
- **LOOK-02** Queue not connected → `upNext = null` (emit if it changed), stop (`RE:484-491`).
  Test: TODO
- **LOOK-03** Fetch up to 4 tracks: `GET https://api.spotify.com/v1/me/player/queue`, bearer token, 5000 ms timeout; no token, non-2xx or any error → empty list (`RE:493`, `SQ:156-210`).
  Test: TODO
- **LOOK-04** Item mapping: skip items without name or artists; artist = first artist; dedupe by `lower(artist)::lower(name)`; `id = item.id ?? key`; album name or `""`; artwork = first album image; `spotifyUrl = uri`; `durationSec = round(duration_ms/1000)`; `year` = first 4 digits of release_date (`SQ:181-205`).
  Test: TODO
- **LOOK-05** Next track = first queued track whose trackKey ≠ `activeLiveTrackKey`; none → `upNext = null`. Only that one track is prepared (`RE:496-506`).
  Test: TODO
- **LOOK-06** `needsUpgrade = existing.sourceMode == "minimal_id" && hasAuth`; segue base = last context note only if its key == `activeLiveTrackKey`; `hasStaleSegue = existing.segueFrom && != expected label` (no hasAuth check) (`RE:508-525`).
  Test: TODO
- **LOOK-07** Ready = existing && !needsUpgrade && !stale && (tier C || audio ready for voice) → `upNext {track, "ready"}` (emit only if track id or status changed) (`RE:527-539`).
  Test: TODO
- **LOOK-08** Prepare already in flight for the key → `upNext {track, "preloading"}` (emit if changed) (`RE:541-547`).
  Test: TODO
- **LOOK-09** Else `upNext "preloading"`, emit, then: reuse the existing note if valid (voice only), else pipeline mode `"lookahead"` with segue base, recent categories, current voice/speed, `forceRefresh = needsUpgrade`, no abort signal; speakable tier and audio not ready → synthesize, save (`RE:549-588`).
  Test: TODO
- **LOOK-10** The task is registered in the shared in-flight map (TRK-07 can join it) and removed when done (`RE:590`, `RE:618-620`).
  Test: TODO
- **LOOK-11** Outcome, only if `upNext` still has this key: `"ready"` when tier not speakable or audio ready, else `"queued"`; a throw → `"queued"`; emit (`RE:592-617`).
  Test: TODO
- **LOOK-12** Lookahead work is never aborted by skips (`RE:558-566`).
  Test: TODO
- **LOOK-13** Segue-context dwell: a note becomes segue context only after ≥ 12 000 ms on its track — promoted while still playing once 12 s pass, or at the track change if dwell ≥ 12 s (`RE:366-375`, `RE:396-405`, `RE:40`).
  Test: TODO
- **LOOK-14** On promotion, the note's first fact category moves to the front of recent categories (unique, max 3) (`RE:452-461`).
  Test: TODO
- **LOOK-15** Spotify disconnected → `upNext = null`, `preDuckedForKey = null`, emit (`RE:279-283`).
  Test: TODO
- **LOOK-16** Lookahead errors are swallowed (logged only) (`RE:621-622`).
  Test: TODO

## 6. Research pipeline (RES)

### Model selection
- **RES-01** Env `SIDEBAND_MODEL`, if set, is the model (`RP:65`).
  Test: TODO
- **RES-02** Model cache keyed by first 12 hex of sha256(bearer token), valid 30 min (`RP:67-74`).
  Test: TODO
- **RES-03** `GET https://api.openai.com/v1/models`, bearer, 6000 ms timeout. `models[]` form: candidates = entries with slug and `visibility == "list"` (else all); pick first slug containing `sol` with `web_search_tool_type`, else first with `web_search_tool_type`, else first (`RP:76-106`).
  Test: TODO
- **RES-04** `data[]` form: first present of `gpt-5.2, gpt-5.1, gpt-5, gpt-4.1, gpt-4o` (`RP:108-116`).
  Test: TODO
- **RES-05** Otherwise (or on error): `gpt-4.1` for API key, `gpt-6.2-sol` for ChatGPT (`RP:118-122`).
  Test: TODO
- **RES-06** HTTP 400 whose body contains `model_not_found` clears the model cache (`RP:197-199`).
  Test: TODO
- **RES-07** `reasoning: {effort:"low"}` unless model (lowercased) starts with `gpt-4o`, `gpt-4.1` or `gpt-4-` (`RP:125-131`, `RP:169-171`).
  Test: TODO

### Request & streaming
- **RES-08** `POST https://api.openai.com/v1/responses`, headers `Authorization: Bearer`, `Content-Type: application/json`, `Accept: text/event-stream`; body `{model, instructions, input:[{role:"user", content:[{type:"input_text", text}]}], stream:true, store:false}` (`RP:156-193`).
  Test: TODO
- **RES-09** Web search on → `tools:[{type:"web_search"}]`, `include:["web_search_call.action.sources"]` (`RP:173-178`).
  Test: TODO [vitest "harvests web_search_call.action.sources…" T:693]
- **RES-10** 50 000 ms total timeout combined with the caller's abort; abort checked before and after model resolution and before every chunk read (`RP:147-154`, `RP:180-182`, `RP:341-345`).
  Test: TODO
- **RES-11** Non-2xx → error `OpenAI Responses API (<model>, HTTP <status>): <first 260 chars of body>` (`RP:195-201`).
  Test: TODO
- **RES-12** SSE parsing: split on `\n`, keep the partial tail; only trimmed lines starting `data:`; skip empty and `[DONE]`; malformed JSON ignored; flush the tail at end (`RP:224-229`, `RP:336-362`).
  Test: TODO
- **RES-13** Text = concatenated `response.output_text.delta`; only while still empty fall back to `output_text.done.text`, `content_part.done.part.text`, output item content text, `response.completed.response.output_text`; final text trimmed (`RP:290-335`, `RP:369`).
  Test: TODO
- **RES-14** `error` / `response.failed` → message = `error.message || response.error.message || message || "OpenAI Responses stream failed"`, thrown after the stream ends (`RP:300-305`, `RP:364-366`).
  Test: TODO

### Citation harvesting & URL normalisation
- **RES-15** Citations come from: `output_text.annotation.added`; `content_part.done` annotations; `output_item.done` items; every item in `response.completed.response.output`. For an item of type `web_search_call`: `action.url` (no title) and every `action.sources[]`; for any item: content-part annotations (`RP:272-298`, `RP:314-335`).
  Test: TODO [vitest T:693]
- **RES-16** Only `http(s)://` URLs; dedupe by exact URL; first title wins; missing title → hostname without `www.` (`RP:212-222`).
  Test: TODO
- **RES-17** `normalizeUrlKey`: must start `http(s)://` (after trim); key = lowercase host minus leading `www.` + percent-decoded path (raw path if decoding fails) with trailing slashes removed (`/` if empty). Scheme, port, query and fragment ignored (`RP:378-395`).
  Test: TODO [vitest T:221-227]

### Prompts (port word for word)
- **RES-18** All research and rewrite calls use `instructions = STYLE_CONTRACT` (`RP:19-34`).
  Test: TODO
- **RES-19** `categoryGuidance` (only if recent categories non-empty) and `prevContext` (segue clause only if previous note exists with a different trackKey, with ` Known about it: <first fact claim>` when present; else `No segue; set "usedSegue": false.`) (`RP:710-723`).
  Test: TODO
- **RES-20** Live prompt `combinedPrompt`, web search on (`RP:815-873`).
  Test: TODO
- **RES-21** Offline (fact-sheet) prompt `offlinePrompt`, web search off; facts listed as `{index, claim, category, sourceLabel}` (`RP:736-774`).
  Test: TODO
- **RES-22** Length-rewrite prompt inside `capScriptLength`, web search off (`RP:619-636`).
  Test: TODO

### Flow
- **RES-23** No credentials → newest stored note for the track if any; else save and return a `minimal_id` tier-C note (`RP:689-696`).
  Test: TODO
- **RES-24** Fact-sheet cache: unless `forceRefresh`, usable facts = stored facts with confidence high/medium and a `sourceUrl`; ≥ 1 → offline rewrite (no web search) (`RP:725-731`).
  Test: TODO
- **RES-25** Offline tier: A if any usable fact is high, else B (no word-count rule) (`RP:732-734`).
  Test: TODO
- **RES-26** Offline result kept only if JSON parses, assembled script non-empty and has no non-Latin script; then capped (RES-38/39), saved with `verifiedFacts = usable facts`, `sourceMode:"live_research"`. Otherwise fall through to live research (`RP:776-812`).
  Test: TODO
- **RES-27** Live: unparseable JSON → save and return a `minimal_id` tier-C note (retried later, TRK-08/LOOK-06) (`RP:875-881`).
  Test: TODO
- **RES-28** Citation whitelist: `normalizeUrlKey(citation.url)` → first citation per key (`RP:884-890`).
  Test: TODO
- **RES-29** Fact accepted only if: claim is a string with trimmed length > 8; confidence high or medium (anything else = low, dropped); `normalizeUrlKey(sourceUrl)` matches a whitelisted citation. Kept fact: claim trimmed; category if valid else `studio_craft`; `sourceLabel` = model label trimmed || citation title || citation hostname; `sourceUrl` = the **citation's** URL; original array index recorded (`RP:896-919`).
  Test: TODO
- **RES-30** Grounded assembly from `lines[]`: skip non-string/empty text; a line whose integer `factRefs` are all valid is kept; a line with no refs is kept; a line with any invalid ref is dropped; needs ≥ 1 kept line with refs; joined by a space, then sanitized (RES-40). Else fall back to a flat `script` string if given (sanitized); else empty (`RP:555-596`).
  Test: TODO
- **RES-31** No usable facts, grounded script < 8 words, or non-Latin script in it → tier-C note with `sourceMode:"live_research"` (no story; not retried); no fact sheet saved (`RP:921-936`).
  Test: TODO
- **RES-32** Year: accept `parsed.year` if a number in 1900..(current year + 1) and the track has no year (`RP:939-946`).
  Test: TODO
- **RES-33** Fact sheet upsert `{trackKey, artist, title: clean title, album, facts, updatedAt}`; on conflict only facts, summary and updated_at change (`RP:948-955`, `DB:202-209`).
  Test: TODO
- **RES-34** Live tier: A if any kept fact is high AND capped script ≥ 22 words; else B (`RP:968-972`).
  Test: TODO
- **RES-35** Tiers: A/B as above; C = minimal note (RES-23/27/31, `RP:521`); D is declared but never produced (`TY:1`).
  Test: TODO
- **RES-36** Note fields: `id = "note-" + first 10 chars of a random UUID`; `hookDimension = parsed || "Liner Note"`; `segueFrom = segue label of previous note` only if `parsed.usedSegue` and a previous note was given; highlight calibrated (RES-41); voiceId/voiceSpeed from the request; palette from trackKey; `createdAt` ISO; saved before returning (`RP:789-808`, `RP:974-994`).
  Test: TODO

### 65-word cap
- **RES-37** `MAX_SCRIPT_WORDS = 65`; words = whitespace-split non-empty tokens (`RP:17`, `RP:598-600`).
  Test: TODO
- **RES-38** ≤ 65 words → unchanged, no model call (`RP:616-617`).
  Test: TODO [vitest T:770]
- **RES-39** Over 65: one rewrite call; accepted only if JSON parses, grounded assembly of its `lines` (no flat-script fallback) is non-empty, has fewer words than the original, and has no non-Latin script; then returns rewrite + its highlight. Otherwise original kept. Abort errors are re-thrown; other errors keep the original (`RP:638-656`).
  Test: TODO [vitest T:785, T:807]

### Sanitizing, highlight, palette, minimal notes
- **RES-40** `sanitizeDisplayScript`, in order: remove `([x](url))`; `[x](http…)` → `x`; remove bare URLs; remove `【…】`; remove `[n]`; `**x**` → `x`; drop space before `.,;:`; collapse spaces; trim; replace every `!` with `.` unless artist, name or album contains `!` (`RP:428-446`).
  Test: TODO [vitest T:209-213]
- **RES-41** `calibrateHighlightPhrase`: strip md links and URLs from the candidate, trim; length must be 10..110; compare lowercased with curly quotes straightened; must occur exactly once; return the script's own substring at that position (`RP:452-476`).
  Test: TODO [vitest T:215-219]
- **RES-42** `pickAccentPalette(seed)`: `hash = (hash*31 + UTF-16 code unit) mod 2^32`, palette `hash % 6` from the 6 fixed triples (`RP:478-492`). Seed = trackKey for researched notes, `"${artist}:${cleanTitle}"` for minimal notes (`RP:526`, `RP:804`, `RP:989`).
  Test: TODO
- **RES-43** Non-Latin = Han, Hiragana, Katakana, Hangul, Cyrillic, Arabic, Thai, Devanagari (`RP:45-46`).
  Test: TODO
- **RES-44** Minimal note script: Latin title and artist → `Now spinning[ from YEAR]. ARTIST, "TITLE."`; only artist Latin → `Now spinning[ from YEAR]. This is ARTIST[, off ALBUM].` (album only if Latin, title-normalized); else `Now spinning[ from YEAR]. Playing on Spotify.` Tier C, hookDimension `Track ID`, no facts (`RP:494-530`).
  Test: TODO [vitest T:150-193]
- **RES-45** `extractJsonBlock`: use the first fenced ```` ``` ```` / ```` ```json ```` block if present; take from first `{` to last `}`; must parse to a non-array object, else null (`RP:408-422`).
  Test: TODO [vitest T:151-154]

## 7. Speech (TTS)

- **TTS-01** One voice preset: `fish_adrian` ("Adrian", Fish reference `bf322df2096a46f18c579d0baa36f41d`, default speed 1) (`TY:14-23`).
  Test: TODO
- **TTS-02** Synthesize returns null (no error) if already aborted, voice unknown, no Fish key, or spoken text empty (`TS:79-86`).
  Test: TODO
- **TTS-03** Spoken text = `normalizeForSpeech(script)` then `[x]` → `x`, trimmed (`TS:84-85`).
  Test: TODO
- **TTS-04** `normalizeForSpeech`, in order: remove `([x](url))`; `[x](http…)` → `x`; remove URLs; remove `【…】`; remove `[n]`; remove any (half/full-width) parenthetical containing CJK/kana/Hangul; remove remaining non-Latin chars (RES-43 set); straighten quotes; em/en dash (with surrounding spaces) → `, `; `feat.`/`ft.` → `featuring `; `Vol. N` → `Volume N`; `No. N` → `Number N`; `Pt.` → `Part `; `A&R` → `A and R`; remove `* _ \``; drop space before `.,;:`; collapse `, ,`; collapse spaces; trim (`TS:18-40`).
  Test: TODO [vitest T:229-232]
- **TTS-05** Cache file name = `${voiceId}-${first 16 hex of sha256("s3-pro|<referenceId>|<speed with 2 decimals>|<spoken text>")}.mp3` in the audio dir (`TS:88-93`).
  Test: TODO
- **TTS-06** Existing non-empty file → cache hit, no network, `cached:true`, `genSec:0` (`TS:103-110`).
  Test: TODO
- **TTS-07** Request: `POST https://api.fish.audio/v1/tts`, headers `Authorization: Bearer <key>`, `Content-Type: application/json`, `model: s3-pro`; body `{text, reference_id, format:"mp3", mp3_bitrate:128, prosody:{speed}}`; 60 000 ms timeout combined with abort (`TS:113-130`).
  Test: TODO
- **TTS-08** Non-2xx → error `Fish Audio synthesis failed (HTTP <status>): <first 200 chars>`; empty body → `Fish Audio synthesis failed: empty audio` (`TS:131-135`).
  Test: TODO
- **TTS-09** Write to `<file>.tmp`, then rename (atomic) (`TS:137-139`).
  Test: TODO
- **TTS-10** Duration = `round(bytes × 8 / 128 000 × 100) / 100` seconds (`TS:98`).
  Test: TODO
- **TTS-11** Stored `audioUrl = "/audio/" + encodeURIComponent(filename)`; resolving a note's audio = decode the part after `/audio/`, join with audio dir, must exist (`TS:96`, `RE:1089-1094`).
  Test: TODO
- **TTS-12** Status: `{online:true, engine:"fish-audio", lastLatencySec?}` with a key, else `{online:false, engine:"unavailable"}`; latency updated only by network syntheses (`TS:66-70`, `TS:140-141`).
  Test: TODO
- **TTS-13** Pre-synthesis: every speakable story is voiced when prepared — live research (TRK-19), lookahead (LOOK-09), Scene A when audio is missing (TRK-09, not on mid-song boot). Tier C is never voiced automatically.
  Test: TODO [vitest T:492]
- **TTS-14** `ensureNoteAudio`: if `voiceId` matches and the file exists → note as is; else join an in-flight synthesis for the same note id, or start one; null synth → null; save note with new voiceId/audioUrl/duration; if it is `currentNote`, replace and emit (`RE:1101-1125`).
  Test: TODO
- **TTS-15** Re-voice command (resynth): voice/speed from input or settings; synth null → `lastError = "Connect Fish Audio in Settings to hear the stories."`, emit, return `currentNote`; success → save with new voiceId/audioUrl/duration, and if still current replace, clear error, emit; error → `lastError = friendly` if still current (`RE:1053-1087`, `IX:581-590`).
  Test: TODO
- **TTS-16** Voice preview: synthesize `VOICE_PREVIEW_SAMPLE` (`IX:30-31`) with input or settings voice/speed; null → error `Connect Fish Audio in Settings to hear the voice.`; else `{ok:true, voiceId, audioUrl, durationSec}` (`IX:592-614`).
  Test: TODO
- **TTS-17** Fish key = setting `fish_api_key`, else env `FISH_API_KEY` (`DB:296-298`).
  Test: TODO

## 8. Storage (STO)

- **STO-01** Files: `<dataDir>/sideband.sqlite` and `<dataDir>/audio/` (created on start) (`IX:23-26`, `TS:59`).
  Test: TODO
- **STO-02** Pragmas: `journal_mode=WAL`, `synchronous=NORMAL`, `foreign_keys=ON`, `temp_store=MEMORY`, `cache_size=-8000` (`DB:108-112`).
  Test: TODO
- **STO-03** `settings(key TEXT PK, value TEXT NOT NULL)` (`DB:119-122`).
  Test: TODO
- **STO-04** `oauth_tokens(provider TEXT PK, access_token TEXT NOT NULL, refresh_token, expires_at INTEGER (epoch ms), client_id, email, raw_json, updated_at TEXT NOT NULL)` (`DB:124-133`).
  Test: TODO
- **STO-05** `fact_sheets(track_key PK, artist, title, album, facts_json, summary_context NULL, updated_at)` (`DB:135-143`).
  Test: TODO
- **STO-06** `broadcasts(id PK, track_key, track_json, tier, hook_dimension, segue_from NULL, script, highlight_phrase NULL, facts_json, voice_id, audio_url NULL, audio_duration_sec REAL NULL, accent_palette_json NULL, source_mode, created_at)` + indexes on `track_key`, `created_at DESC`, `(track_key, created_at DESC)`. No `voice_speed` column (`DB:145-165`).
  Test: TODO
- **STO-07** `chat_messages(id PK, track_key, role, content, sources_json NULL, created_at)` + index `(track_key, created_at ASC)` (`DB:167-176`).
  Test: TODO
- **STO-08** Broadcast upsert on `id` changes only `voice_id, audio_url, audio_duration_sec, script` (`DB:210-221`).
  Test: TODO
- **STO-09** Reading a broadcast: bad `track_json` → `{id: track_key, name:"Unknown track", artist:"Unknown artist", album:"", durationSec:0}`; bad facts → `[]`; `audio_duration_sec` 0/null → undefined; `voiceSpeed` never loaded (`DB:455-481`).
  Test: TODO
- **STO-10** Latest note for a track = `ORDER BY created_at DESC LIMIT 1` (ISO string order) (`DB:222-224`).
  Test: TODO
- **STO-11** Recent notes: newest note per `track_key`, newest first, limit 20 in the full snapshot (`DB:241-250`, `RE:152`).
  Test: TODO [vitest "deduplicates refreshed broadcasts…" T:263]
- **STO-12** Chat page: latest N for a track by `created_at DESC, rowid DESC`, returned oldest-first (`DB:256-258`, `DB:526-542`).
  Test: TODO [vitest T:237]
- **STO-13** Settings keys: `app_settings` (JSON), `spotify_client_id`, `openai_api_key`, `fish_api_key`, `chatgpt_dynamic_client_id`, `chatgpt_ext_agent_host_id` (`DB:285-305`, `DB:310`, `DB:341-351`, `CA:51-54`, `CA:70-71`, `CA:122`).
  Test: TODO
- **STO-14** Defaults: `voiceId "fish_adrian"`, `voiceSpeed 1`, `duckingEnabled true`, `duckingRatio 0.65`, `duckDownMs 600`, `duckUpMs 800` (`DB:37-49`).
  Test: TODO [vitest T:47]
- **STO-15** Read settings: stored `voiceId` not in presets → default voice AND default speed (`DB:322-334`).
  Test: TODO [vitest T:62-68]
- **STO-16** Derived settings: `openaiAuthMode = "chatgpt_oauth"` if a ChatGPT token row exists, else `"api_key"` if an OpenAI key exists, else `"none"`; `hasOpenAiApiKey`, `hasFishApiKey`, `chatGptSignedIn` (row exists), `chatGptEmail`, `spotifyQueueConnected` (Spotify row exists), `spotifyClientId = token.clientId || setting spotify_client_id` (`DB:314-342`).
  Test: TODO [vitest T:77-87]
- **STO-17** Update settings persists exactly `voiceId, voiceSpeed, duckingEnabled, duckingRatio, duckDownMs, duckUpMs` (patch value ?? current) into `app_settings`; other fields ignored; **no range validation or clamping** (UI slider limits ratio to 0.2–1.0 step 0.05, `web/src/components/SettingsModal.tsx:186-195`) (`DB:345-364`).
  Test: TODO
- **STO-18** `spotifyClientId` in a patch: non-empty → store trimmed; empty/null → delete (`DB:347-353`).
  Test: TODO
- **STO-19** OpenAI key: falsy → delete, else store trimmed. Fish key: empty after trim → delete, else store trimmed (`DB:288-306`).
  Test: TODO [vitest T:69-73]
- **STO-20** OpenAI key = setting `openai_api_key`, else env `OPENAI_API_KEY` (`DB:284-286`).
  Test: TODO
- **STO-21** `normalizeTrackTitle`: strip ` - [YEAR ]Remaster(ed)|Live[ at…]|Mono|Stereo|Single Version|Radio Edit|Album Version|Deluxe[ Edition]|Bonus Track…` suffix; strip `(feat./ft./with …)`; strip `([YEAR ]remaster…/deluxe/mono/stereo/radio edit/single version…)`; collapse spaces; empty result → original trimmed. `makeTrackKey = lower(first comma-separated artist) + "::" + lower(clean title)` (`DB:51-64`).
  Test: TODO [vitest T:196-200]
- **STO-22** Secrets are: ChatGPT and Spotify access/refresh tokens, `openai_api_key`, `fish_api_key` (brief: Keychain in Rust) (`DB:124-133`, `DB:284-306`).
  Test: TODO

## 9. Sign-ins (AUTH)

### ChatGPT
- **AUTH-01** Endpoints: authorize `https://auth.openai.com/api/accounts/authorize`, token `https://auth.openai.com/api/accounts/oauth/token`; resource `https://api.openai.com/v1`; scopes `openid profile email offline_access resource.invoke chatgpt.tokens.use.direct` (`CA:4-9`).
  Test: TODO [vitest T:127]
- **AUTH-02** PKCE: verifier = base64url(48 random bytes), challenge = base64url(sha256(verifier)), `S256`; state = base64url(24 bytes); nonce = base64url(18 bytes); base64url without padding (`CA:19-25`, `CA:63-68`).
  Test: TODO
- **AUTH-03** Client id = stored `chatgpt_dynamic_client_id`, else `dynamic_agent_client`; `agent_name_hint=Liner Notes` only with `dynamic_agent_client` (`CA:70-71`, `CA:99-101`).
  Test: TODO [vitest T:138-139]
- **AUTH-04** `ext_agent_host_id` = stored `chatgpt_ext_agent_host_id` if it starts `urn:uuid:`, else a new `urn:uuid:<uuid>` that is stored (`CA:50-56`).
  Test: TODO [vitest T:140]
- **AUTH-05** Authorize params: `response_type=code, client_id, ext_agent_host_id, redirect_uri, scope, resource, code_challenge, code_challenge_method=S256, state, nonce[, agent_name_hint]` (`CA:86-101`).
  Test: TODO
- **AUTH-06** Pending sign-ins kept by state; entries older than 15 min are pruned when a new sign-in starts; a state is single-use (`CA:74-84`, `CA:114-118`).
  Test: TODO
- **AUTH-07** Redirect URI `http://127.0.0.1:47821/oauth/chatgpt/callback`; the start command opens the authorize URL in the default browser and returns `{authUrl, callbackUrl, openedExternally}` (`IX:647-660`).
  Test: TODO
- **AUTH-08** Callback with `error`/`error_description` or missing code/state → failure page "Couldn’t finish sign-in" with "Sign-in was canceled. Return to Liner Notes whenever you want to try again." for `access_denied`, else "Return to Liner Notes and try signing in again." (`IX:662-680`).
  Test: TODO
- **AUTH-09** Unknown state → error "Invalid or expired OAuth state. Please try signing in again." → page "Sign-in link expired" / "Return to Liner Notes and try signing in again." (`CA:114-117`, `IX:692-702`).
  Test: TODO
- **AUTH-10** Issued client id: effective id = callback `client_id` query param (trimmed) || pending client id; if ≠ `dynamic_agent_client`, store as `chatgpt_dynamic_client_id` (before the token exchange) (`CA:120-123`, `IX:665`).
  Test: TODO
- **AUTH-11** Token exchange: form `grant_type=authorization_code, client_id, code, redirect_uri, code_verifier, resource`; 10 000 ms timeout; non-2xx → `ChatGPT token exchange failed (<status>): <body>` (`CA:125-144`).
  Test: TODO
- **AUTH-12** Email = `email` claim of the `id_token` JWT payload, else of the access token (`CA:153-157`).
  Test: TODO
- **AUTH-13** Saved: access, refresh, `expiresAt = now + expires_in×1000` (if given), effective client id, email, `raw_json {"scope": …}`; then auth-updated (TRK-27) and page "Signed in" / "ChatGPT is connected[ (email)]. You can close this tab and return to Liner Notes." (`CA:159-170`, `IX:681-691`).
  Test: TODO
- **AUTH-14** Bearer: token row present → if `expiresAt − now < 120 000 ms` and refresh token → refresh (single-flight; client id = row || stored dynamic id || `dynamic_agent_client`); else if not expired → access token, mode `chatgpt_oauth` (`CA:175-204`).
  Test: TODO
- **AUTH-15** Refresh: form `grant_type=refresh_token, client_id, refresh_token, resource`; 8000 ms; non-2xx → `Refresh failed (<status>)`; saves new access, refresh (or old one), new expiry, client id, keeps email (`CA:223-263`).
  Test: TODO
- **AUTH-16** Refresh failure: `(400)`/`(401)` → delete the ChatGPT token (signed out) and fall to API key; other errors → old token if not yet expired, else fall to API key (`CA:193-200`).
  Test: TODO
- **AUTH-17** API-key mode: no usable OAuth token and an OpenAI key → `{token: key, mode:"api_key"}`; neither → null (`CA:206-211`).
  Test: TODO
- **AUTH-18** Sign-out deletes only the ChatGPT token row (client id and host id stay); emit (`CA:265-267`, `IX:706-711`).
  Test: TODO
- **AUTH-19** Saving a non-empty OpenAI key via settings triggers auth-updated (TRK-27) (`IX:531-535`).
  Test: TODO

### Spotify
- **AUTH-20** Start: client id required after trim, else error `Paste your Spotify Client ID to continue.`; store as `spotify_client_id`; open the authorize URL; return `{authUrl, callbackUrl, openedExternally}` (`IX:714-733`).
  Test: TODO
- **AUTH-21** Authorize `https://accounts.spotify.com/authorize`, params `response_type=code, client_id, scope="user-read-playback-state user-read-currently-playing", redirect_uri, code_challenge_method=S256, code_challenge, state`; verifier 48 bytes, state 18 bytes (`SQ:5-7`, `SQ:33-61`).
  Test: TODO
- **AUTH-22** Redirect URI is exactly `http://127.0.0.1:47821/oauth/spotify/callback` (users register it in their Spotify app; UI shows it for copying) (`IX:721`, `web/src/components/SettingsModal.tsx:21`).
  Test: TODO
- **AUTH-23** Pending Spotify states are single-use and never expire (`SQ:43-48`, `SQ:64-66`).
  Test: TODO
- **AUTH-24** Callback with `error` or missing code/state → page "Spotify connection canceled" / "No worries — you can connect Spotify Queue anytime from Settings." for `access_denied`, else "Couldn’t connect Spotify" / "Return to Liner Notes and try connecting again." (`IX:735-752`).
  Test: TODO
- **AUTH-25** Token exchange `https://accounts.spotify.com/api/token` form `grant_type=authorization_code, client_id, code, redirect_uri, code_verifier`; 8000 ms; non-2xx → `Spotify token exchange failed (<status>)`; save token with client id. Failure page "Couldn’t connect Spotify" / "The authorization link expired or was rejected. Return to Liner Notes and try again." (`SQ:63-99`, `IX:765-775`).
  Test: TODO
- **AUTH-26** Success → auth-updated (TRK-27), page "Spotify connected" / "Liner Notes will have each story ready before the next song starts. You can close this tab and return to Liner Notes." (`IX:753-764`).
  Test: TODO
- **AUTH-27** Spotify token: refresh when `expiresAt − now < 90 000 ms` and refresh token and client id exist; single-flight; form `grant_type=refresh_token, client_id, refresh_token`; 6000 ms; success saves (keeps old refresh token if none); any failure → old token if not expired, else none. Never deletes the token (`SQ:101-154`).
  Test: TODO
- **AUTH-28** Disconnect deletes the Spotify token only (`spotify_client_id` stays) and runs LOOK-15 (`SQ:213-215`, `IX:779-784`).
  Test: TODO
- **AUTH-29** OAuth result page: title and message HTML-escaped (`& < > " '`), accent rule `#3b7a4b` ok / `#c2412d` error (`IX:46-53`, `IX:82-167`).
  Test: TODO [vitest T:303-311]

## 10. Chat (CHAT)

- **CHAT-01** Needs a current note (`No active track note`) and a non-blank question (`Question is required`), checked in that order (`IX:629-639`).
  Test: TODO
- **CHAT-02** The user message (`id "msg-" + 10 uuid chars`, trimmed text, current note's trackKey) is saved before anything else (`CS:22-31`).
  Test: TODO
- **CHAT-03** History = latest 10 messages for the trackKey (includes the new question); the last 6 become `Listener: …` / `Host: …` lines (`CS:34`, `CS:61-64`).
  Test: TODO
- **CHAT-04** No credentials → saved assistant reply: with facts `From the current liner notes for "<raw name>":\n- <claim> (<sourceLabel>)…\n\nSign in with ChatGPT in Settings to ask follow-up questions.`; without facts `No extra notes on file for "<raw name>" yet. Sign in with ChatGPT in Settings to look up more about this track.`; sources = all facts `{label: sourceLabel, url: sourceUrl}` (`CS:36-59`).
  Test: TODO
- **CHAT-05** Online: `instructions = CHAT_SYSTEM_PROMPT` (`CS:7-11`), input = inline prompt with artist, raw name, album or `Unknown album`, year or `unknown year`, facts JSON (2-space), recent turns (`CS:66-73`); web search on; no abort; 50 s timeout (RES-10).
  Test: TODO
- **CHAT-06** Model call fails → delete the user message, propagate the error (shown as friendly) (`CS:84-88`, `IX:833-841`).
  Test: TODO
- **CHAT-07** Reply = trimmed text; sources = first 3 citations `{label: title, url}`; saved (`CS:90-102`).
  Test: TODO
- **CHAT-08** After answering, emit a snapshot (`IX:641`).
  Test: TODO
- **CHAT-09** Snapshot `chatMessages` = latest 30 for `researchProgress.trackKey ?? currentNote.trackKey`, oldest-first; `[]` if neither (`RE:154-158`).
  Test: TODO
- **CHAT-10** Chat is keyed by trackKey, so history survives a refresh or a new note for the same song (`CS:26`, `DB:256-258`).
  Test: TODO

## 11. UI-facing operations (API)

Each HTTP route becomes a Tauri command; the SSE stream becomes an event. Inputs/outputs below are the JSON bodies. Any thrown error → `{error: friendly(err)}` (HTTP 500) (`IX:833-841`).

- **API-01** `GET /api/state` → full `RadioSnapshot` with `recentNotes` (STO-11) (`IX:515-518`, `RE:179-181`).
  Test: TODO
- **API-02** `GET /api/events` → stream of `RadioSnapshot` with `recentNotes: []`; first value sent on subscribe; every engine emit produces a value; identical consecutive payloads are skipped (`IX:373-397`, `IX:465-492`, `RE:140-147`, `RE:174-177`).
  Test: TODO
- **API-03** `PATCH /api/settings` in `Partial<AppSettings> & {openAiApiKey?: string|null, fishApiKey?: string|null}` → `AppSettings`. Keys applied when not `undefined`, then STO-17/18; non-empty `openAiApiKey` → auth-updated, else emit (`IX:520-538`).
  Test: TODO
- **API-04** `POST /api/broadcast/select {id}` → `BroadcastNote` (TRK-25) or error `Broadcast note not found` (404) (`IX:540-549`).
  Test: TODO
- **API-05** `POST /api/broadcast/live` → `{ok:true, note: BroadcastNote|null}` (TRK-26) (`IX:551-555`).
  Test: TODO
- **API-06** `POST /api/broadcast/play {id?}` → `{ok:true, id}`; with id it first does select (TRK-25, which cancels pending live work), without id uses `currentNote`; none → `No broadcast note selected` (404). Playback is started, not awaited (`IX:557-567`).
  Test: TODO
- **API-07** `POST /api/broadcast/stop` → `{ok:true}` after DUCK-19 completes (`IX:569-573`).
  Test: TODO
- **API-08** `POST /api/broadcast/refresh` → `{ok: note != null, note}` after research completes (TRK-28) (`IX:575-579`).
  Test: TODO
- **API-09** `POST /api/broadcast/resynth {voiceId?, speed?}` → `{ok: note != null, note}` (TTS-15) (`IX:581-590`).
  Test: TODO
- **API-10** `POST /api/voice/preview {voiceId?, speed?}` → `{ok:true, voiceId, audioUrl, durationSec}` or `{ok:false, error}` (503) (TTS-16). The UI plays `audioUrl`, so the Rust side must give the UI a playable URL/bytes for files in the audio dir (`web/src/api.ts:139-155`).
  Test: TODO
- **API-11** `POST /api/open-url {url}` → `{ok:true, openedExternally}`; only `http(s)://` (case-insensitive) else `Only http(s) URLs are allowed` (400). Already exists as Tauri command `open_external_url` (`IX:616-627`, `src-tauri/src/lib.rs:21-34`).
  Test: TODO
- **API-12** `POST /api/chat {question}` → `ChatMessage` (assistant) (CHAT-01..08) (`IX:629-644`).
  Test: TODO
- **API-13** `POST /oauth/chatgpt/start` → `{authUrl, callbackUrl, openedExternally}` (AUTH-07) (`IX:647-660`).
  Test: TODO
- **API-14** `POST /oauth/chatgpt/signout` → `{ok:true}` (AUTH-18) (`IX:706-711`).
  Test: TODO
- **API-15** `POST /oauth/spotify/start {clientId}` → `{authUrl, callbackUrl, openedExternally}` or 400 (AUTH-20) (`IX:714-733`).
  Test: TODO
- **API-16** `POST /oauth/spotify/disconnect` → `{ok:true}` (AUTH-28) (`IX:779-784`).
  Test: TODO
- **API-17** `RadioSnapshot` = `{spotify: SpotifyState, currentNote: BroadcastNote|null, upNext: {track, status:"queued"|"preloading"|"ready"}|null, recentNotes: BroadcastNote[], chatMessages: ChatMessage[], ducking: DuckingStatus, tts: TtsStatus, settings: AppSettings, researchProgress: {trackKey, track, phase:"searching"|"voicing", startedAt}|null, lastError: string|null}` (`TY:139-150`, `RE:149-172`).
  Test: TODO
- **API-18** Payload field names and shapes exactly as `shared/types.ts` (`SpotifyTrack`, `BroadcastNote`, `VerifiedFact`, `ChatMessage`, `AppSettings`, `DuckingStatus`, `TtsStatus`); optional fields are **omitted** when unset; the nullable snapshot fields above are explicit `null` (`TY:25-150`).
  Test: TODO
- **API-19** `lastError` in the snapshot = engine error ?? player permission error (POLL-10) (`RE:170`).
  Test: TODO
- **API-20** UI reads backend state as: setup screen when (auth none OR no Fish key OR Spotify not connected) AND no `currentNote`; voice busy = `ducking.active && phase != "restoring"`; Hear passes `currentNote.id`; tier C shows "No liner notes for this pressing — just letting it spin." without Hear; refresh disabled while `researchProgress` (`web/src/App.tsx:683-700`, `1091-1095`, `795`).
  Test: TODO
- **API-21** UI fetches the full state if no event arrives within 250 ms of subscribing (`web/src/App.tsx:568-586`).
  Test: TODO

## 12. Error mapping (ERR)

- **ERR-01** `friendly(err)` on the lowercased message, first match wins: `401`/`unauthorized`/`invalid_grant` → "Session expired — sign in with ChatGPT again in Settings."; `429`/`rate limit`/`quota` → "Couldn’t look up the story right now — try refreshing in a moment."; `fish audio`/`synthesis` → "Couldn’t prepare the voice for this story."; `openai`/`responses api`/`empty response` → "Couldn’t look up the story right now — try refreshing in a moment."; `timeout`/`abort`/`fetch failed`/`enotfound` → "Couldn’t reach the network — check your connection and try again."; `payload too large` → "Request was too large."; else "Something went wrong — please try again in a moment." (`IX:169-192`).
  Test: TODO [vitest T:313-318]
- **ERR-02** User-visible errors never contain model names or HTTP status codes (`IX:169-192`).
  Test: TODO [vitest T:313-318]
- **ERR-03** Fixed messages: "Connect Fish Audio in Settings to hear the stories." (`RE:1062`, `RE:1140`); "Connect Fish Audio in Settings to hear the voice." (`IX:602`); permission text (POLL-10); command validation texts (API-04/06/11, AUTH-20, CHAT-01).
  Test: TODO
- **ERR-04** Where `lastError` is set: live track change (TRK-21), prepare (TRK-20), resynth (TTS-15), speaking (SPK-09/12). It is cleared by: new research start (TRK-11/17), Scene A success, select/return-to-live, successful speak start (SPK-10), successful resynth.
  Test: TODO

## 13. Security that still matters (SEC)

- **SEC-01** Data dir mode 0700, database file 0600 (best effort) (`IX:306-316`, `IX:324-335`).
  Test: TODO
- **SEC-02** Only `http://`/`https://` URLs are opened externally (`IX:618`, `src-tauri/src/lib.rs:23-25`).
  Test: TODO
- **SEC-03** Audio file access: percent-decode, take the base name only, reject empty/`.`/`..`, serve only from the audio dir; missing or empty file = not found (`IX:787-803`, `IX:251-263`).
  Test: TODO
- **SEC-04** OAuth: PKCE S256, single-use state checked on callback (AUTH-02/06/23); the temporary loopback listener binds `127.0.0.1` only (`IX:21`).
  Test: TODO
- **SEC-05** OAuth result pages HTML-escape all dynamic text (AUTH-29).
  Test: TODO
- **SEC-06** Secrets (STO-22) are never logged or included in user-visible errors.
  Test: TODO

---

## Transport-only (not ported)

Exist only because of the HTTP daemon; no tests needed.
- Host allowlist against DNS rebinding (`IX:55-59`, `IX:433-437`).
- CORS origin allowlist, 403 on foreign origin, OPTIONS preflight (`IX:61-80`, `IX:439-461`).
- 1 MiB JSON body limit → 413 (`IX:28`, `IX:213-226`, `IX:835-838`).
- `GET /api/health` with `apiVersion`/pid, `POST /api/shutdown`, graceful close, SIGINT/SIGTERM handlers, 2.5 s exit fallback (`IX:494-513`, `IX:399-426`, `IX:866-879`).
- SSE plumbing: shared subscription, per-client write, initial frame, cleanup (`IX:359-397`, `IX:465-492`); UI EventSource reconnect backoff `min(4000, 500×1.6^n)` ms (`web/src/api.ts:43-87`).
- Static web UI serving and `/assets/` cache headers (`IX:806-830`); audio HTTP Range serving, MIME map (`IX:33-44`, `IX:245-304`).
- `HOST`/`PORT` env and the fixed port 47821 for the API (`IX:21-22`) — but see Open questions #10 for the OAuth redirect port.
- `API_BASE` URL logic in the UI (`web/src/api.ts:10-16`).

## Not ported

- `server/seed-data.ts` and everything only it uses: `sourceMode:"seeded_verified"`, the `source_mode != 'seeded_verified'` filters and `includeSeeded` variants (`DB:225-250`, `DB:488-509`), `nativeSubtitle` (`TY:34`). Test fixture only (brief). Migration should skip `seeded_verified` rows.
- `isLegacyBrokenTierC` and `LEGACY_BROKEN_TIER_C_CUTOFF_ISO` (`RE:44-55`, used at `RE:513`, `RE:695`, `RE:924`): heals only tier-C rows created before 2026-12-08T05:00Z by the v5/v6 sources bug. Pure old-data repair.
- **`minimal_id` upgrade IS ported** (TRK-08, TRK-27, LOOK-06): current code still creates `minimal_id` notes when signed out (`RP:693`) or when the model's JSON fails to parse (`RP:878`), so the retry path is live behaviour, not legacy.
- The flat `script` fallback in grounded assembly (`RP:590-593`) is about model output, not stored data, so it is ported (see Open questions #12).
- Dev run-from-source daemon logic: `find_sideband_root`, `find_node_binary`, precompiled-bundle freshness, version check, port shutdown/kill, `daemon.log` (`src-tauri/src/lib.rs:41-245`); `PROJECT_ROOT`/`dist` detection and `SIDEBAND_DATA_DIR` (`IX:16-27`); `start-sideband.sh`.
- osascript one-shot and `pgrep` fallbacks, non-darwin path, the JXA worker process and its lifecycle (`SB:12-174`, `SB:230-369`, `SB:421-442`, `SB:496-567`, `SB:578-583`, `SB:595-603`): replaced by in-process Apple Events. The rules they implement (POLL-05..11) are ported.
- Unused code: `SpotifyBridge.control` (no route) (`SB:586-604`); `RadioEngine.triggerTellMeNow` (no route) (`RE:1027-1051`); the pipeline `mode` parameter (never read) (`RP:682`); `sentenceTimings` (never filled) (`SB:807`, `SB:868`).

## Open questions (ambiguous or contradictory in v19)

1. **The 65-word cap is not hard.** A rewrite is accepted if merely shorter than the original, even if still > 65 (`RP:653`); on failure the over-long original stands (`RP:643`, `RP:647`, `RP:654`). The style prompt also says "At most 60 words" (`RP:32`).
2. **Tier A rule differs by path:** live needs a high fact AND ≥ 22 words (`RP:970`); fact-sheet rewrite needs only a high fact (`RP:732-734`).
3. **Highlight length:** prompts say 12–90 characters (`RP:628`, `RP:755`, `RP:844`); code accepts 10–110 (`RP:461`).
4. **voiceSpeed is half-tracked:** no `voice_speed` column (`DB:145-161`), so it is lost on reload (`DB:455-481`); resynth and `ensureNoteAudio` don't update it (`RE:1066-1071`, `RE:1110-1115`); the speed check runs only when it's defined (`RE:471-476`); `ensurePreparedNote` and `ensureNoteAudio` check voiceId only (`RE:956`, `RE:1102`). A speed change re-voices only via resynth or in-memory lookahead notes. (The UI exposes no speed control today.)
5. **Stale segue and auth:** lookahead treats a mismatched segue as stale even without auth (`RE:523-525`); live paths require auth (`RE:690-692`, `RE:933-935`).
6. **Hear cancels pending live work:** the UI always sends `id`, so play runs `selectNoteById`, which bumps the sequence and cancels the settle wait, live abort and pending queue refresh (`IX:559`, `RE:253-254`, `web/src/App.tsx:698`).
7. **Fish 401 is reported as a ChatGPT session expiry:** the `401` check precedes the `fish audio` check (`IX:173` vs `IX:179`).
8. **`openaiAuthMode` says `chatgpt_oauth` while unusable:** any ChatGPT token row counts (`DB:318-320`), even expired with no refresh token, while the bearer falls back to the API key or none (`CA:201-211`).
9. **Pending OAuth expiry:** ChatGPT's 15-min limit is only enforced when a new sign-in starts (`CA:82-84`), not at callback (`CA:114-118`); Spotify pending states never expire (`SQ:43-48`).
10. **Redirect port:** Spotify's redirect URI is fixed to `127.0.0.1:47821` and registered by the user in their Spotify app (`web/src/components/SettingsModal.tsx:21`, `IX:721`), so the temporary listener must bind exactly that port and path. ChatGPT's callback is also on 47821 (`IX:648`); whether the issued `oaiapp_…` client id is tied to that redirect URI is unknown, so keep 47821 there too.
11. **"Ready before it started" is not enforced in Scene A:** a cached note is spoken at any position up to 72% of the song (`RE:702-713`), and Scene A may first spend seconds voicing a cached note that lacks audio before speaking it (`RE:726-762`, `RE:775-777`).
12. **Ungrounded fallback:** if `lines` yield no grounded sentence but the model also returned a flat `script`, that unverified text is used (`RP:585-593`).
13. **Palette seed differs:** researched notes hash `trackKey` (`RP:804`, `RP:989`); minimal notes hash `"${artist}:${cleanTitle}"` (`RP:526`).
14. **Tier D** is in the type (`TY:1`) but never produced; the UI special-cases only C (`web/src/App.tsx:1091`).
15. **Env fallbacks** `OPENAI_API_KEY`, `FISH_API_KEY`, `SIDEBAND_MODEL` (`DB:285`, `DB:297`, `RP:65`) are dev conveniences; port or drop needs a decision.
16. **Removed-voice fallback** (`DB:322-334`) is partly old-data compatibility (the vitest names a removed Kokoro voice, `T:62`) and partly validation; listed as ported (STO-15).
17. **Pre-duck vs ready:** pre-duck needs only an audio file for the next note (`RE:423`), while up-next "ready" needs audio in the current voice/speed (`RE:531`).
18. **Refresh drops `raw_json`** on a ChatGPT token refresh (`CA:252-260`); harmless but differs from the sign-in record.
