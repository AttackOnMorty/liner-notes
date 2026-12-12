# Liner Notes behaviour spec (parity checklist)

Source of truth: the Node daemon at API version `2026-12-10-v19` (`server/index.ts:29`). Every rule below was read from the code; `file:line` points at it. File prefixes: `RE` = `server/radio-engine.ts`, `SB` = `server/spotify-bridge.ts`, `RP` = `server/research-pipeline.ts`, `DB` = `server/db.ts`, `IX` = `server/index.ts`, `CA` = `server/chatgpt-auth.ts`, `SQ` = `server/spotify-queue.ts`, `TS` = `server/tts-service.ts`, `CS` = `server/chat-service.ts`, `TY` = `shared/types.ts`, `T` = `tests/sideband.test.ts`.

Definitions used throughout:
- **trackKey** = `makeTrackKey(artist, name)` (STO-21). Track identity everywhere is the trackKey, not the Spotify id, except for snapshot change detection (POLL-12).
- **hasAuth** = `settings.chatGptSignedIn` (v19: `openaiAuthMode !== "none"`, which also counted an OpenAI API key).
- **audio ready for voice** = audio file exists AND `note.voiceId == settings.voiceId` (`RE:468-478`; the speed check was dropped with the speed setting).
- **speakable tier** = tier `A` or `B` (`RE:297-300`).
- **friendly(err)** = `toUserFriendlyError` (ERR-01).

Every rule ends with a `Test:` line for the Rust port to fill in. Where a vitest scenario already covers a rule, it is named in brackets.

---

## 1. Playback detection & polling (POLL)

- **POLL-01** On start: register the playback-notification handler, poll Spotify once at once, then every 500 ms (`RE:183-193`).
  Test: `core/src/engine/tests.rs::start_polls_at_once_then_every_500ms`
- **POLL-02** The upcoming-queue poll runs on its own 12 000 ms interval (`RE:195-197`).
  Test: `core/src/engine/tests.rs::the_queue_is_polled_on_its_own_12s_interval`
- **POLL-03** Polls never overlap: a poll (timer or notification) that starts while one is in flight returns immediately; same for queue polls (`RE:303-304`, `RE:481`).
  Test: `core/src/engine/tests.rs::polls_never_overlap`
- **POLL-04** The `com.spotify.client.PlaybackStateChanged` distributed notification triggers an extra poll, debounced 15 ms (trailing) (`SB:158-171`, `SB:294-301`, `RE:186-188`).
  Test: `core/src/engine/tests.rs::a_playback_hint_polls_at_once` (engine side). The 15 ms debounce of the distributed notification: manual, needs real Spotify notifications (core/src/player/spotify_mac.rs)
- **POLL-05** Spotify not running → state `{running:false, playerState:"stopped", volume:80, positionSec:0, track:null}` (`SB:30-39`).
  Test: `core/src/player/spotify_reader.rs::not_running_reads_as_stopped_at_volume_80`
- **POLL-06** `playerState` is `"playing"` or `"paused"` as reported, anything else `"stopped"`; `volume` = sound volume (NaN → 0); `positionSec` rounded to 1 decimal (`SB:42-46`).
  Test: `core/src/player/spotify_reader.rs::reads_track_and_converts_ms_duration`; `core/src/player/spotify_mac.rs::missing_value_reads_as_empty_text`
- **POLL-07** Player stopped → `track:null` and the cached track metadata is cleared (`SB:48-52`).
  Test: `core/src/player/spotify_reader.rs::stopping_or_quitting_clears_the_cache`
- **POLL-08** Track = `{id, name, artist, album, artworkUrl?, spotifyUrl?, durationSec}`; raw duration > 10 000 is treated as ms (÷1000); `durationSec` rounded to 1 decimal; empty id or empty name → `track:null`; metadata is re-read only when the track id changes (`SB:57-84`).
  Test: `core/src/player/spotify_reader.rs::reads_track_and_converts_ms_duration`; `core/src/player/spotify_reader.rs::short_duration_is_taken_as_seconds`; `core/src/player/spotify_reader.rs::metadata_is_cached_until_the_track_id_changes`; `core/src/player/spotify_reader.rs::missing_name_or_id_gives_no_track_and_no_cache`; `core/src/player/spotify_reader.rs::artwork_failure_is_tolerated`
- **POLL-09** A transient read error (any failure other than POLL-10) is ignored for the 1st and 2nd consecutive time; from the 3rd on, the fallback state `{running:true, playerState:"stopped", volume:80, positionSec:0, track:null}` is applied. Any successful read resets the counter (`RE:311-320`, `SB:457-465`).
  Test: `core/src/player.rs::transient_errors_are_ignored_until_the_third_in_a_row`; `core/src/player.rs::fallback_reading_matches_handle_state_error`; `core/src/engine/tests.rs::transient_read_errors_are_ignored_until_the_third_in_a_row`
- **POLL-10** Permission error (message contains `-1743` or, case-insensitive, `not authorized`) → `lastBridgeError = "Allow Liner Notes to read Spotify: System Settings → Privacy & Security → Automation → Liner Notes."` and state `{running:true, stopped, volume:80, pos:0, track:null}`, not transient. Any successful read clears `lastBridgeError` (`SB:444-456`, `SB:476`, `SB:489`).
  Test: `core/src/player/spotify_mac.rs::permission_errors_become_the_bridge_error`; `core/src/engine/tests.rs::snapshots_emit_only_on_real_changes_never_on_position`
- **POLL-17** (new, 2026-12-11) The Automation prompt is asked once, when the UI allows it: only once setup is complete (ChatGPT signed in and a Fish key; since 2026-12-12 the Spotify queue is optional and the onboarding's queue step offers Later) and the onboarding is closed; while setup is incomplete only the onboarding's Allow access step asks. Before that an undecided permission (`-1744`) reads as a transient error and no prompt shows; the check asks with no timeout, so an unanswered prompt is not withdrawn and re-shown every 6 s as a plain Apple Event's timeout did. Once granted it is not checked again until a send is refused (`-1743`). The onboarding also asks on purpose: its "Allow access to Spotify" step checks the permission every second without asking (macOS sends no notice when it changes) and asks only when the user presses Allow access; Spotify must be running for macOS to ask, so Allow access first launches Spotify in the background when it is not running and waits up to 15 s for it. The step remembers (in the web view's local storage) that access was granted, and while Spotify is closed shows it as allowed from that memory; any other answer from a running Spotify clears it.
  Test: `core/src/app/tests.rs::the_spotify_prompt_waits_until_the_ui_allows_it`; `core/src/app/tests.rs::spotify_access_is_read_and_asked_through_the_player` (the prompt itself is macOS's and needs the real app)
- **POLL-11** Every player request times out after 6000 ms (counts as a transient error) (`SB:341-345`).
  Test: `core/src/player/spotify_mac.rs::apple_events_give_up_after_six_seconds` (the value passed to every Apple Event; the live behaviour needs real Spotify: `reads_real_spotify`, ignored by default)
- **POLL-12** After a poll, a snapshot is emitted only if `running`, `playerState`, `track.id` or `lastBridgeError` changed; position-only changes never emit (`RE:322-331`, `RE:439-441`).
  Test: `core/src/engine/tests.rs::snapshots_emit_only_on_real_changes_never_on_position`; `core/src/engine/tests.rs::track_identity_is_the_track_key_not_the_spotify_id`
- **POLL-13** Each non-transient poll records `lastSpotifyPollAtMs` = now; it dates the known state handed to ducking (DUCK-21) (`RE:317-320`).
  Test: `core/src/engine/tests.rs::ducking_reuses_a_fresh_poll_and_reads_again_when_it_is_stale`; `core/src/broadcaster.rs::fresh_known_state_skips_the_read`
- **POLL-14** Before the first poll the state is `{running:false, playerState:"stopped", volume:80, positionSec:0, track:null}` (`RE:81-87`).
  Test: `core/src/engine/tests.rs::before_the_first_poll_spotify_reads_as_stopped`
- **POLL-15** On boot, `currentNote` = the newest stored broadcast (by `created_at`) (`RE:129`, `DB:228-230`).
  Test: `core/src/engine/tests.rs::boot_shows_the_newest_stored_story`
- **POLL-16** Stop/shutdown: cancel settle timer, queue-refresh timer and live abort; clear both intervals; drop the notification handler; dispose the player (kills voice and ramps) (`RE:238-247`, `SB:218-228`).
  Test: `core/src/engine/tests.rs::stop_cancels_pending_work_polling_and_the_voice`; `core/src/app/tests.rs::shutdown_gives_the_volume_back_and_stops_everything`

## 2. Track change handling (TRK)

- **TRK-01** A track change is: `running && track && trackKey !== lastSeenLiveTrackKey`. The first one after start is the *boot track* (`RE:359-364`).
  Test: `core/src/engine/tests.rs::a_track_change_needs_spotify_running_with_a_track`; `core/src/engine/tests.rs::mid_song_boot_starts_at_25s_and_applies_to_the_boot_track_only`
- **TRK-02** On a change: `lastSeenLiveTrackKey = activeLiveTrackKey = key`, `trackEnteredAtMs = now`, `preDuckedForKey = null` (`RE:385-388`).
  Test: `core/src/engine/tests.rs::track_identity_is_the_track_key_not_the_spotify_id`; `core/src/engine/tests.rs::disconnecting_spotify_clears_up_next_and_the_pre_duck_mark`; `core/src/engine/tests.rs::a_story_angle_counts_as_recent_only_after_12s_on_the_song`
- **TRK-03** Rapid skip: every non-boot change records its timestamp; timestamps older than 6000 ms are dropped; rapid when ≥ 2 remain (`RE:377-383`, `RE:38`).
  Test: `core/src/engine/tests.rs::rapid_skipping_lengthens_the_settle_wait`
- **TRK-04** Every live track change bumps a sequence number and cancels: the pending settle wait (resolves "not settled"), the pending queue refresh, and the active live abort controller (`RE:637-638`, `RE:200-218`).
  Test: `core/src/engine/tests.rs::skipping_mid_research_aborts_it_so_the_abandoned_track_never_reaches_tts`; `core/src/engine/tests.rs::rapidly_skipping_uncached_tracks_wastes_no_requests`; `core/src/engine/tests.rs::a_newer_queue_refresh_replaces_the_pending_one` (ported from vitest "aborts in-flight LLM request…" T:562)
- **TRK-05** Work belonging to a superseded sequence is dropped: no card update, no progress change, no speech (`RE:674`, `RE:764-769`, `RE:815`, `RE:837`).
  Test: `core/src/engine/tests.rs::hear_with_an_id_cancels_live_work_and_shows_it`; `core/src/engine/tests.rs::skipping_mid_research_aborts_it_so_the_abandoned_track_never_reaches_tts`
- **TRK-06** Mid-song boot = boot track AND not a forced upgrade AND `positionSec ≥ 25` (`RE:652-656`, `RE:41`).
  Test: `core/src/engine/tests.rs::mid_song_boot_stays_silent_and_a_cached_ready_track_speaks_with_no_settle`; `core/src/engine/tests.rs::mid_song_boot_starts_at_25s_and_applies_to_the_boot_track_only` (ported from vitest "stays silent (card only) if app boots mid-song…" T:601)
- **TRK-07** In-flight join: if not forced and a prepare (lookahead or live) for this trackKey is in flight → restore volume if ducked, set `researchProgress {phase:"searching"}`, clear `lastError`, emit, await it (a throw counts as null). Note → `currentNote`, recent-angle candidate (LOOK-13), emit, queue refresh in 1000 ms, **no speech**. Null → fall through to TRK-08 (`RE:659-685`).
  Test: `core/src/engine/tests.rs::joining_an_in_flight_lookahead_shows_the_story_without_speaking`
- **TRK-08** `needsFreshResearch = forceUpgrade || !cached || (cached.sourceMode == "minimal_id" && hasAuth)` (`RE:687-700`; v19 also re-researched a stale segue, removed with segues).
  Test: `core/src/engine/tests.rs::a_minimal_id_story_is_re_researched_only_when_signed_in`
- **TRK-09** Scene A (cached, no fresh research needed): no settle wait. If not mid-song boot and speakable tier and audio not ready for voice → `researchProgress {phase:"voicing"}`, emit, synthesize with an abort controller, save the voiced note. Then `currentNote = note`, clear progress and error, emit, auto-speak (SPK-03) unless mid-song boot, queue refresh in 1000 ms (`RE:723-780`).
  Test: `core/src/engine/tests.rs::mid_song_boot_stays_silent_and_a_cached_ready_track_speaks_with_no_settle`; `core/src/engine/tests.rs::a_cached_story_without_audio_is_voiced_then_spoken`; `core/src/engine/tests.rs::a_newer_queue_refresh_replaces_the_pending_one` (ported from vitest T:601 "plays cached Ready tracks with 0ms debounce")
- **TRK-10** Scene A synthesis failure (non-abort) is only logged; the note is still shown and auto-speak still runs (it then hits SPK-09) (`RE:757-761`).
  Test: `core/src/engine/tests.rs::a_failed_scene_a_voicing_still_shows_the_story_and_tries_to_speak`
- **TRK-11** Scene B (needs research): immediately `researchProgress {trackKey, track, phase:"searching", startedAt: ISO now}`, clear `lastError`, emit (`RE:783-790`).
  Test: `core/src/engine/tests.rs::an_uncached_song_shows_searching_at_once`
- **TRK-12** Settle wait: 0 ms if forced or mid-song boot; 1600 ms if rapid skipping; else 600 ms. Cancelled or superseded → stop (`RE:799-816`, `RE:36-37`).
  Test: `core/src/engine/tests.rs::research_waits_exactly_the_600ms_settle`; `core/src/engine/tests.rs::rapid_skipping_lengthens_the_settle_wait`; `core/src/engine/tests.rs::rapidly_skipping_uncached_tracks_wastes_no_requests`; `core/src/engine/tests.rs::mid_song_boot_stays_silent_and_a_cached_ready_track_speaks_with_no_settle` (ported from vitest "rapidly skips uncached tracks with zero wasted requests" T:519)
- **TRK-13** After settling: new abort controller; queue refresh in 500 ms for the boot track or a mid-song boot, else 2500 ms (`RE:818-824`, `RE:39`).
  Test: `core/src/engine/tests.rs::queue_refresh_follows_settling_500ms_on_boot_2500ms_otherwise`
- **TRK-14** Research call: `ensurePreparedNote(track, voiceId, forceRefresh = forceUpgrade || (minimal_id && hasAuth), seq, prevLiveNote, signal)` (`RE:827-835`).
  Test: `core/src/engine/tests.rs::a_minimal_id_story_is_re_researched_only_when_signed_in`; `core/src/engine/tests.rs::skipping_mid_research_aborts_it_so_the_abandoned_track_never_reaches_tts`
- **TRK-16** Abort: aborted research or synthesis returns null; an abandoned track never reaches TTS (`RE:919`, `RE:951`, `RE:968`, `RE:980`, `TS:79`).
  Test: `core/src/engine/tests.rs::skipping_mid_research_aborts_it_so_the_abandoned_track_never_reaches_tts`; `core/src/engine/tests.rs::stop_cancels_pending_work_polling_and_the_voice` (ported from vitest T:562)
- **TRK-17** `ensurePreparedNote`: if seq current, set `researchProgress {phase:"searching"}` + clear error + emit, unless already "searching" for this key with no error; register the task in the in-flight map under trackKey (`RE:901-916`, `RE:984-985`).
  Test: `core/src/engine/tests.rs::ensure_does_not_re_announce_a_search_already_shown`; `core/src/engine/tests.rs::lookahead_reports_preloading_while_the_song_is_prepared_elsewhere`
- **TRK-18** Inside it: use cached note unless forced or minimal_id (with auth); otherwise call the pipeline in mode `"live"` (`RE:918-949`).
  Test: `core/src/engine/tests.rs::a_minimal_id_story_is_re_researched_only_when_signed_in`; `core/src/engine/tests.rs::refresh_re_researches_from_scratch_and_never_speaks`
- **TRK-19** Inside it: speakable tier and (no audio file or `voiceId` differs) → phase `"voicing"` (keeps `startedAt`), synthesize, save voiced note (`RE:953-978`).
  Test: `core/src/engine/tests.rs::voicing_keeps_the_research_start_time`; `core/src/engine/tests.rs::uncached_song_stays_silent_and_its_voiced_story_goes_on_the_card` (ported from vitest "stays silent on an uncached song…" T:492 asserts audioUrl set)
- **TRK-20** `ensurePreparedNote` outcome: success (not aborted, seq current) → `currentNote = note`; non-abort error → `lastError = friendly` (seq current), return null; always remove the in-flight entry; if seq current clear `researchProgress` and emit (`RE:986-1009`).
  Test: `core/src/engine/tests.rs::research_errors_show_friendly_and_timeouts_stay_silent`; `core/src/engine/tests.rs::errors_are_set_and_cleared_where_v19_did`
- **TRK-21** Live track change error (non-abort): if seq current → progress null, `lastError = friendly`, emit; restore volume if ducked (`RE:844-855`).
  Test: `core/src/engine/tests.rs::an_unexpected_live_change_error_is_shown`
- **TRK-22** If ducked/speaking when a change arrives: `willSpeakImmediately` → keep the duck and cut only the voice (DUCK-13); otherwise full restore (DUCK-12). `willSpeakImmediately = !midSongBoot && !needsFreshResearch && cached && playing && within 72% window && speakable && audio ready for voice` (`RE:706-721`).
  Test: `core/src/engine/tests.rs::speaking_into_a_ready_song_keeps_the_duck_otherwise_the_music_comes_back`
- **TRK-23** Scene A superseded while it would have spoken → restore volume if ducked (`RE:764-768`).
  Test: `core/src/engine/tests.rs::a_ready_song_skipped_before_it_speaks_gives_the_volume_back` (the guard inside Scene A itself never fires: with the audio ready there is no await before its sequence check, so nothing can supersede it there; the volume comes back through the next song's TRK-22 check, which this test covers. The guard is kept as in v19)
- **TRK-24** Press play from start: previous state ≠ playing, now playing, track present, `positionSec < 1.5`, trackKey == `lastSeenLiveTrackKey`, `currentNote.trackKey` == that key, no `researchProgress` → auto-speak `currentNote` (SPK-03) (`RE:345-357`).
  Test: `core/src/engine/tests.rs::pressing_play_at_the_start_reads_the_story_but_resuming_mid_song_does_not`; `core/src/engine/tests.rs::press_play_needs_a_position_under_1_5s_and_no_research_in_progress` (ported from vitest "reads the prepared story when play is pressed at the start…" T:661)
- **TRK-25** Hear with an id (API-06) first puts that note on the card: bump seq, cancel settle/queue-refresh/live abort, `currentNote = note`, clear progress and error, emit; unknown id → null (`RE:249-260`).
  Test: `core/src/engine/tests.rs::hear_with_an_id_cancels_live_work_and_shows_it`; `core/src/app/tests.rs::hear_reports_missing_stories_and_plays_the_named_one`
- **TRK-27** Auth updated: emit, poll queue now; if a live track exists and has no stored note or a `minimal_id` note → forced live track change (0 ms settle, fresh research, no speech) (`RE:285-295`).
  Test: `core/src/engine/tests.rs::signing_in_upgrades_the_live_minimal_story_at_once_without_speaking`
- **TRK-28** Refresh: target = live track, else `currentNote.track`, else null; bump seq; `ensurePreparedNote(forceRefresh=true)` with no abort signal (skips cached note and cached fact sheet); never speaks (`RE:1012-1025`, `RP:725`).
  Test: `core/src/engine/tests.rs::refresh_re_researches_from_scratch_and_never_speaks`
- **TRK-29** All timing values (600, 1600, 6000, 2500, 12 000 ms, 25 s) are injectable for tests (`RE:21-42`, `RE:126`, `T:461-468`).
  Test: `core/src/engine/tests.rs::timings_default_to_v19_and_can_be_shortened`

## 3. When the host speaks (SPK)

- **SPK-01** Only speakable tiers (A, B) are ever spoken automatically; C and D are silent (`RE:297-300`, `RE:881-885`).
  Test: `core/src/engine/tests.rs::tier_c_and_d_stories_are_never_spoken_automatically`
- **SPK-02** Exactly two automatic triggers: Scene A cached ready note (TRK-09, `RE:775-777`); press play from start (TRK-24). (v19's third, the stale-segue rewrite, went with segues.) Nothing else speaks on its own (uncached research, in-flight join, mid-song boot, refresh, auth update, lookahead).
  Test: `core/src/engine/tests.rs::mid_song_boot_stays_silent_and_a_cached_ready_track_speaks_with_no_settle`; `core/src/engine/tests.rs::pressing_play_at_the_start_reads_the_story_but_resuming_mid_song_does_not`; `core/src/engine/tests.rs::uncached_song_stays_silent_and_its_voiced_story_goes_on_the_card`; `core/src/engine/tests.rs::joining_an_in_flight_lookahead_shows_the_story_without_speaking`; `core/src/engine/tests.rs::refresh_re_researches_from_scratch_and_never_speaks`; `core/src/engine/tests.rs::signing_in_upgrades_the_live_minimal_story_at_once_without_speaking`; `core/src/engine/tests.rs::lookahead_prepares_the_next_two_songs_in_order`
- **SPK-03** Auto-speak gates, all required: Spotify `playing`; `activeLiveTrackKey == note.trackKey`; NOT (`dur > 30 && pos > dur × 0.72`) with `dur = live durationSec || note durationSec || 240`; speakable tier. Any gate failing → restore volume if ducked, no speech (`RE:858-886`).
  Test: `core/src/engine/tests.rs::auto_speech_needs_playing_and_the_first_72_percent`; `core/src/engine/tests.rs::tier_c_and_d_stories_are_never_spoken_automatically`
- **SPK-04** Never on a mid-song boot (`RE:775`, `RE:840`).
  Test: `core/src/engine/tests.rs::mid_song_boot_stays_silent_and_a_cached_ready_track_speaks_with_no_settle`; `core/src/engine/tests.rs::mid_song_boot_starts_at_25s_and_applies_to_the_boot_track_only` (ported from vitest T:601)
- **SPK-05** Uncached song: stays silent; its researched and voiced story goes on the card (`RE:837-843`).
  Test: `core/src/engine/tests.rs::uncached_song_stays_silent_and_its_voiced_story_goes_on_the_card` (ported from vitest T:492)
- **SPK-07** Pausing and resuming mid-song never repeats the story (TRK-24 needs pos < 1.5) (`RE:351`).
  Test: `core/src/engine/tests.rs::pressing_play_at_the_start_reads_the_story_but_resuming_mid_song_does_not` (ported from vitest T:661)
- **SPK-08** Only `note.script` is spoken: no greeting, cold-open or template line exists in any spoken path.
  Test: `core/src/engine/tests.rs::only_the_story_script_is_ever_voiced`
- **SPK-09** Manual play (Hear) has no tier, position or playing gate. It ensures audio (TTS-14); still no audio → restore volume if ducked, `lastError = "Connect Fish Audio in Settings to hear the stories."`, emit (`RE:1127-1143`).
  Test: `core/src/engine/tests.rs::hear_has_no_gates_and_needs_a_fish_key`
- **SPK-10** Before speaking, a non-null `lastError` is cleared and emitted (`RE:1145-1148`).
  Test: `core/src/engine/tests.rs::speaking_clears_the_last_error_and_passes_the_ducking_settings`
- **SPK-11** Speaking passes ducking settings, `noteId`, `durationSec = audioDurationSec`, the last polled state and its timestamp (`RE:1149-1158`).
  Test: `core/src/engine/tests.rs::speaking_clears_the_last_error_and_passes_the_ducking_settings`
- **SPK-12** Speaking error → restore volume if ducked, `lastError = friendly`, emit (`RE:1159-1166`).
  Test: `core/src/engine/tests.rs::a_speaking_error_is_shown`

- **SPK-13** (new, 2026-12-12) Setting `autoSpeak` (default on). Off: neither automatic trigger speaks (SPK-02), the music is never pre-ducked for the next song, and a track change hands back any duck instead of keeping it (TRK-22). The story still goes on the card; Hear (SPK-09) still reads it.
  Test: `core/src/engine/tests.rs::with_auto_speak_off_stories_only_go_on_the_card_until_hear_is_pressed`

## 3a. Story language (LANG)

Added 2026-12-12. The UI text stays English.

- **LANG-01** Setting `storyLanguage` (`en` | `zh`). Saved once at launch, only when none is saved yet: `zh` when the first of the Mac's preferred languages (`defaults read -g AppleLanguages`) starts with `zh`, else `en`.
  Test: `core/src/app/tests.rs::the_first_preferred_mac_language_picks_the_default`; `core/src/app/tests.rs::the_default_language_is_only_written_once`
- **LANG-02** The language picks the voice (`en` → `fish_adrian`, `zh` → `fish_yuwei`); `voiceId` is not a setting of its own. Stories are saved per voice: the card, the cache and in-flight work look up a song's story in the current voice only.
- **LANG-03** Changing the language stops any story being read. If the live song has a story in the new language it goes on the card; otherwise one is made like a track change that doesn't speak (Scene B), from the saved fact sheet when there is one (no new web search). Nothing is read aloud.
  Test: `core/src/app/tests.rs::switching_language_shows_the_story_in_that_language_without_reading_it`
- **LANG-04** Chinese stories: the scriptwriter gets the Chinese style contract and is told to write the lines in Simplified Chinese (fact claims stay English). Length counts each Chinese character and each Latin word as one: cap 85, Tier A needs 30, a story 11. A Chinese script must contain Chinese and no kana or hangul. The Tier C line is Chinese too.
  Test: `core/src/research/tests.rs::chinese_length_counts_characters_and_latin_words`; `core/src/research/tests.rs::each_voice_reads_only_its_own_script`; `core/src/research/tests.rs::the_chinese_tier_c_line_names_what_the_chinese_voice_can_read`
- **LANG-05** Speech for the Chinese voice keeps Chinese text (the English voice drops non-Latin scripts, TTS normalisation). Voice preview, chat answers and the onboarding demo follow the language.
  Test: `core/src/tts.rs::normalizes_display_text_for_speech`; `core/src/tts.rs::preview_uses_the_sample_line`; `core/src/chat/tests.rs::a_chinese_story_is_discussed_in_chinese`; `core/src/app/tests.rs::the_shipped_demo_story_loads_and_plays`

## 4. Ducking & volume (DUCK)

- **DUCK-01** Ducked volume = `max(15, min(orig, round(orig × duckingRatio)))`; floor 15 (`SB:829-832`, `SB:694-697`).
  Test: `core/src/broadcaster.rs::duck_volume_uses_ratio_and_floor`; `core/src/broadcaster.rs::broadcast_never_ducks_below_the_floor`
- **DUCK-02** Duck only if `duckingEnabled && duckingRatio < 0.99 && running && playing` and `orig > duckVol` (`SB:821-825`, `SB:835`).
  Test: `core/src/broadcaster.rs::paused_music_is_not_ducked`; `core/src/broadcaster.rs::broadcast_never_ducks_below_the_floor`
- **DUCK-03** If already ducked (saved volume exists, e.g. pre-duck or previous story), the saved volume is the original, not the current one (`SB:828`).
  Test: `core/src/broadcaster.rs::pre_duck_then_broadcast_does_not_duck_twice`; `core/src/engine/tests.rs::speaking_into_a_ready_song_keeps_the_duck_otherwise_the_music_comes_back`
- **DUCK-04** Duck down: phase `ducking_down {originalVolume, duckedVolume}`; if current volume > duckVol + 3 → ramp current→duckVol over `duckDownMs` (default 600) easeOut, then wait 90 ms; else wait 70 ms (`SB:836-852`).
  Test: `core/src/broadcaster.rs::broadcast_ducks_plays_then_restores`
- **DUCK-05** Phase `speaking {active:true, originalVolume?, duckedVolume? (only when ducking), speakingNoteId, speakingStartedAtMs (epoch ms when playback starts), speakingDurationSec, sentenceTimings}`; then play the mp3 to the end (`SB:860-871`).
  Test: `core/src/broadcaster.rs::broadcast_ducks_plays_then_restores`; `core/src/engine/tests.rs::speaking_clears_the_last_error_and_passes_the_ducking_settings`
- **DUCK-06** After the voice ends: wait 130 ms, phase `restoring {originalVolume, duckedVolume}`, ramp duckVol→orig over `duckUpMs` (default 800) easeInOut, clear saved volume (`SB:874-886`).
  Test: `core/src/broadcaster.rs::broadcast_ducks_plays_then_restores`
- **DUCK-07** Ducking off (or ratio ≥ 0.99) while a saved volume exists → set Spotify straight back to it (no ramp) before speaking (`SB:853-858`).
  Test: `core/src/broadcaster.rs::disabling_ducking_restores_before_speaking`
- **DUCK-08** Supersession: each broadcast, stop, pre-duck and interrupt takes a new token; older operations bail at their next await; only the current one cleans up (saved volume left → emergency restore, else `idle {active:false}`) (`SB:812`, `SB:887-896`).
  Test: `core/src/broadcaster.rs::interrupt_stops_the_voice_but_keeps_the_duck`; `core/src/broadcaster.rs::stop_playback_fades_up_and_stops_the_voice`; `core/src/engine/tests.rs::speaking_into_a_ready_song_keeps_the_duck_otherwise_the_music_comes_back`
- **DUCK-09** Ramp: `steps = max(4, round(ms/50))`, step delay `ms/steps`; easeOut `1-(1-t)^3`; easeInOut `t<0.5 ? 4t³ : 1-(-2t+2)³/2`; each value rounded and clamped 0–100, consecutive duplicates skipped, last value forced to target. A new ramp cancels the running one (`SB:606-655`).
  Test: `core/src/broadcaster.rs::easing_curves_match_ts`; `core/src/broadcaster.rs::ramp_targets_follow_the_curve`; `core/src/broadcaster.rs::ramp_steps_every_50ms_from_start_to_end`
- **DUCK-10** Set volume rounds and clamps 0–100 (`SB:570-572`).
  Test: `core/src/broadcaster.rs::set_volume_rounds_and_clamps`
- **DUCK-11** A new broadcast first cancels pre-duck timer, ramp and current voice (`SB:812-816`).
  Test: `core/src/broadcaster.rs::pre_duck_then_broadcast_does_not_duck_twice`; `core/src/engine/tests.rs::speaking_into_a_ready_song_keeps_the_duck_otherwise_the_music_comes_back`
- **DUCK-12** Stop (default fade 800 ms): cut voice, ramp and pre-duck at once; if a saved volume exists read fresh state and, if running, non-transient and below saved → phase `restoring`, ramp to saved over 800 ms easeInOut; then (if still current) set volume = saved, clear it, phase `idle` (`SB:737-775`).
  Test: `core/src/broadcaster.rs::stop_playback_fades_up_and_stops_the_voice`; `core/src/broadcaster.rs::stop_after_pause_restores_volume`
- **DUCK-13** Interrupt-keep-duck: new token, cancel pre-duck timer, ramp and voice; saved volume and lowered level kept (`SB:661-667`).
  Test: `core/src/broadcaster.rs::interrupt_stops_the_voice_but_keeps_the_duck`; `core/src/engine/tests.rs::speaking_into_a_ready_song_keeps_the_duck_otherwise_the_music_comes_back`
- **DUCK-14** Pre-duck trigger (same track still playing): `upNext.status == "ready"`, `durationSec > 15`, not ducked/active, `0.1 < remaining ≤ 1.6 s`, not already pre-ducked for the up-next key, up-next stored note has speakable tier and an existing audio file (`RE:407-434`).
  Test: `core/src/engine/tests.rs::the_music_is_pre_ducked_1_6s_before_a_prepared_next_song`; `core/src/engine/tests.rs::no_pre_duck_for_short_songs_silent_stories_or_missing_audio`
- **DUCK-15** Pre-duck action: skip if ducking off, ratio ≥ 0.99, or already ducked; mark pre-duck in progress; needs running + playing + non-transient state; save original, ramp orig→duckVol over `duckDownMs` easeOut. Ducking status phase is not changed (`SB:674-716`).
  Test: `core/src/broadcaster.rs::pre_duck_skipped_when_disabled_or_already_ducked`; `core/src/broadcaster.rs::pre_duck_then_broadcast_does_not_duck_twice`
- **DUCK-16** Pre-duck watchdog: 4500 ms after start, if not superseded and a saved volume remains → smooth stop (DUCK-12), e.g. Repeat One (`SB:703-708`).
  Test: `core/src/broadcaster.rs::pre_duck_watchdog_restores_after_4500ms`; `core/src/engine/tests.rs::disconnecting_spotify_clears_up_next_and_the_pre_duck_mark`
- **DUCK-17** "Ducked or active" = ducking active OR saved volume present OR pre-duck in progress (`SB:379-385`).
  Test: `core/src/engine/tests.rs::pausing_while_speaking_restores_the_music`; `core/src/engine/tests.rs::the_music_is_pre_ducked_1_6s_before_a_prepared_next_song`
- **DUCK-18** Pause while ducked/speaking/pre-ducking (previous `playing` → now not `playing`) → clear `preDuckedForKey`, smooth stop (`RE:335-343`).
  Test: `core/src/engine/tests.rs::pausing_while_speaking_restores_the_music`; `core/src/broadcaster.rs::stop_after_pause_restores_volume`
- **DUCK-19** Stop command → stop (DUCK-12); emit once if nothing emitted meanwhile (`RE:1169-1175`).
  Test: `core/src/engine/tests.rs::stop_emits_once_when_nothing_else_did`
- **DUCK-20** Quit: stop broadcast (restoring volume) before disposing the engine (`IX:415-416`).
  Test: `core/src/app/tests.rs::shutdown_gives_the_volume_back_and_stops_everything`
- **DUCK-21** Fresh state for ducking: reuse the last polled state if < 250 ms old and newer than the last volume change; else read playback state (`SB:718-731`).
  Test: `core/src/broadcaster.rs::fresh_known_state_skips_the_read`; `core/src/engine/tests.rs::ducking_reuses_a_fresh_poll_and_reads_again_when_it_is_stale`
- **DUCK-22** Every ducking status change emits a snapshot (`SB:416-419`, `IX:347-349`).

- **DUCK-23** Changing `duckingRatio` or `duckingEnabled` while a story is read over ducked music moves the music to the new level at once (ducking off → the original volume); the restore then ramps up from that level. Calls are serialised and read the newest settings, so a slider burst ends on its last value. No effect outside the Speaking phase (added 2026-12-12; `broadcaster.rs` `retarget_duck`, tests `a_ducking_change_mid_story_moves_the_music_now`, `a_ducking_change_with_no_story_does_nothing`).
  Test: `core/src/engine/tests.rs::every_ducking_change_is_a_snapshot`

## 5. Queue lookahead (LOOK)

- **LOOK-01** Runs on the 12 s interval, after track changes (1000 / 500 / 2500 ms, TRK-07/09/13) and on auth updates (TRK-27). A newer scheduled refresh replaces a pending one; delay ≤ 0 polls at once (`RE:220-236`).
  Test: `core/src/engine/tests.rs::the_queue_is_polled_on_its_own_12s_interval`; `core/src/engine/tests.rs::a_newer_queue_refresh_replaces_the_pending_one`; `core/src/engine/tests.rs::queue_refresh_follows_settling_500ms_on_boot_2500ms_otherwise`; `core/src/engine/tests.rs::joining_an_in_flight_lookahead_shows_the_story_without_speaking`; `core/src/engine/tests.rs::signing_in_upgrades_the_live_minimal_story_at_once_without_speaking`
- **LOOK-02** Queue not connected → `upNext = null` (emit if it changed), stop (`RE:484-491`).
  Test: `core/src/engine/tests.rs::without_spotify_queue_access_up_next_is_cleared`
- **LOOK-03** Fetch up to 4 tracks: `GET https://api.spotify.com/v1/me/player/queue`, bearer token, 5000 ms timeout; no token, non-2xx or any error → empty list (`RE:493`, `SQ:156-210`). Changed 2026-12-11: the fetch reports the failure (403 → forbidden, anything else → failed); the engine still treats it as an empty list, and the onboarding and Settings test shows "Spotify didn’t let Liner Notes read your queue. This needs Spotify Premium." or "Couldn’t read your Spotify queue. Try again in a moment." instead of claiming the queue is empty. A 204 or a body without `currently_playing` means nothing is playing (Spotify then reports an empty queue whatever is queued): the test says "Play a song in Spotify to check what’s up next." and reads again once Spotify plays.
  Test: `core/src/queue.rs::failures_are_reported`; `core/src/queue.rs::a_403_says_the_account_is_not_allowed`; `core/src/queue.rs::an_idle_player_is_nothing_playing_not_an_empty_queue`; `core/src/app/tests.rs::queue_test_says_why_it_failed`; `core/src/app/tests.rs::queue_test_says_when_nothing_is_playing`; `core/src/queue.rs::refreshes_the_token_on_401_and_retries`; `core/src/engine/tests.rs::lookahead_prepares_the_next_two_songs_in_order`
- **LOOK-04** Item mapping: skip items without name or artists; artist = first artist; dedupe by `lower(artist)::lower(name)`; `id = item.id ?? key`; album name or `""`; artwork = first album image; `spotifyUrl = uri`; `durationSec = round(duration_ms/1000)`; `year` = first 4 digits of release_date (`SQ:181-205`).
  Test: `core/src/queue.rs::parses_a_queue_payload`
- **LOOK-05** Next track = first queued track whose trackKey ≠ `activeLiveTrackKey`; none → `upNext = null`. The first 2 such tracks are prepared, one at a time in queue order: a poll starts the first that isn't ready, and when it prepares a story the poll reads the queue again and goes on to the next; a failure waits for the next poll. `upNext` stays the next track (changed 2026-12-12: v19 prepared only the next track, so skipping it left the one after unprepared) (`RE:496-506`).
  Test: `core/src/engine/tests.rs::lookahead_prepares_the_next_two_songs_in_order`
- **LOOK-06** `needsUpgrade = existing.sourceMode == "minimal_id" && hasAuth` (`RE:508-525`).
  Test: `core/src/engine/tests.rs::lookahead_upgrades_minimal_stories`
- **LOOK-07** Ready = existing && !needsUpgrade && !stale && (tier C || audio ready for voice) → `upNext {track, "ready"}` (emit only if track id or status changed) (`RE:527-539`).
  Test: `core/src/engine/tests.rs::lookahead_prepares_the_next_two_songs_in_order`; `core/src/engine/tests.rs::lookahead_outcome_is_ready_or_queued`
- **LOOK-08** Prepare already in flight for the key → `upNext {track, "preloading"}` (emit if changed) (`RE:541-547`).
  Test: `core/src/engine/tests.rs::lookahead_reports_preloading_while_the_song_is_prepared_elsewhere`
- **LOOK-09** Else `upNext "preloading"`, emit, then: reuse the existing note if valid (voice only), else pipeline mode `"lookahead"` with recent categories, current voice, `forceRefresh = needsUpgrade`, an abort signal only LOOK-12 uses (no abort signal until 2026-12-12); speakable tier and audio not ready → synthesize, save (`RE:549-588`).
  Test: `core/src/engine/tests.rs::lookahead_prepares_the_next_two_songs_in_order`; `core/src/engine/tests.rs::lookahead_upgrades_minimal_stories`
- **LOOK-10** The task is registered in the shared in-flight map (TRK-07 can join it) and removed when done (`RE:590`, `RE:618-620`).
  Test: `core/src/engine/tests.rs::joining_an_in_flight_lookahead_shows_the_story_without_speaking`; `core/src/engine/tests.rs::lookahead_reports_preloading_while_the_song_is_prepared_elsewhere`
- **LOOK-11** Outcome, only if `upNext` still has this key: `"ready"` when tier not speakable or audio ready, else `"queued"`; a throw → `"queued"`; emit (`RE:592-617`).
  Test: `core/src/engine/tests.rs::lookahead_outcome_is_ready_or_queued`
- **LOOK-12** Lookahead work is never aborted by skips. A queue poll stops it when its song is neither among the next 2 nor the one playing (another playlist, a jump elsewhere), so the new next song starts at once; the song playing keeps it, since the card may be waiting for it (TRK-07). Only reading the queue and deciding is exclusive (POLL-03); a poll may run while a prepare does (changed 2026-12-12; v19 never stopped lookahead work) (`RE:558-566`).
  Test: `core/src/engine/tests.rs::a_skip_never_aborts_lookahead`; `core/src/engine/tests.rs::a_lookahead_the_queue_moved_past_is_stopped`; `core/src/engine/tests.rs::a_lookahead_for_the_song_now_playing_is_kept`; `core/src/engine/tests.rs::lookahead_prepares_the_next_two_songs_in_order`
- **LOOK-13** Dwell: a note's angle counts as recently used (LOOK-14) only after ≥ 12 000 ms on its track — counted once while still playing once 12 s pass, or at the track change if dwell ≥ 12 s (`RE:366-375`, `RE:396-405`, `RE:40`).
  Test: `core/src/engine/tests.rs::a_story_angle_counts_as_recent_only_after_12s_on_the_song`; `core/src/engine/tests.rs::recent_categories_keep_the_newest_three_unique`
- **LOOK-14** On promotion, the note's first fact category moves to the front of recent categories (unique, max 3) (`RE:452-461`).
  Test: `core/src/engine/tests.rs::recent_categories_keep_the_newest_three_unique`
- **LOOK-15** Spotify disconnected → `upNext = null`, `preDuckedForKey = null`, emit (`RE:279-283`).
  Test: `core/src/engine/tests.rs::disconnecting_spotify_clears_up_next_and_the_pre_duck_mark`; `core/src/app/tests.rs::signing_out_and_disconnecting_update_the_snapshot`
- **LOOK-16** Lookahead errors are swallowed (logged only) (`RE:621-622`).
  Test: `core/src/engine/tests.rs::lookahead_outcome_is_ready_or_queued`

## 6. Research pipeline (RES)

### Model selection
- **RES-02** Model cache keyed by first 12 hex of sha256(bearer token), valid 30 min (`RP:67-74`).
  Test: `core/src/llm.rs::resolves_model_from_models_endpoint_and_caches_per_token`
- **RES-03** `GET https://api.openai.com/v1/models`, bearer, 6000 ms timeout. `models[]` form: candidates = entries with slug and `visibility == "list"` (else all); pick first slug containing `sol` with `web_search_tool_type`, else first with `web_search_tool_type`, else first (`RP:76-106`).
  Test: `core/src/llm.rs::resolves_model_from_models_endpoint_and_caches_per_token`; `core/src/llm.rs::picks_models_like_v19`
- **RES-04** `data[]` form: first present of `gpt-5.2, gpt-5.1, gpt-5, gpt-4.1, gpt-4o` (`RP:108-116`).
  Test: `core/src/llm.rs::picks_models_like_v19`
- **RES-05** Otherwise (or on error): `gpt-6.2-sol` (`RP:118-122`; v19 used `gpt-4.1` for an API key).
  Test: `core/src/llm.rs::picks_models_like_v19`; `core/src/llm.rs::resolves_model_from_models_endpoint_and_caches_per_token`
- **RES-06** HTTP 400 whose body contains `model_not_found` clears the model cache (`RP:197-199`).
  Test: `core/src/llm.rs::stream_error_event_and_http_error_become_errors`
- **RES-07** `reasoning: {effort:"low"}` unless model (lowercased) starts with `gpt-4o`, `gpt-4.1` or `gpt-4-` (`RP:125-131`, `RP:169-171`).
  Test: `core/src/llm.rs::picks_models_like_v19`; `core/src/llm.rs::harvests_web_search_call_action_sources_from_output_item_done`; `core/src/llm.rs::omits_reasoning_and_web_search_when_not_wanted`

### Request & streaming
- **RES-08** `POST https://api.openai.com/v1/responses`, headers `Authorization: Bearer`, `Content-Type: application/json`, `Accept: text/event-stream`; body `{model, instructions, input:[{role:"user", content:[{type:"input_text", text}]}], stream:true, store:false}` (`RP:156-193`).
  Test: `core/src/llm.rs::harvests_web_search_call_action_sources_from_output_item_done`; `core/src/llm.rs::debug_output_redacts_the_token`
- **RES-09** Web search on → `tools:[{type:"web_search"}]`, `include:["web_search_call.action.sources"]` (`RP:173-178`).
  Test: `core/src/llm.rs::harvests_web_search_call_action_sources_from_output_item_done`; `core/src/llm.rs::omits_reasoning_and_web_search_when_not_wanted` (ported from vitest "harvests web_search_call.action.sources…" T:693)
- **RES-10** 50 000 ms total timeout combined with the caller's abort; abort checked before and after model resolution and before every chunk read (`RP:147-154`, `RP:180-182`, `RP:341-345`).
  Test: `core/src/llm.rs::cancelled_requests_abort_without_a_network_call`; `core/src/engine/tests.rs::research_errors_show_friendly_and_timeouts_stay_silent` (the 50 s timeout itself is not waited for in tests; its error reads as an abort like v19)
- **RES-11** Non-2xx → error `OpenAI Responses API (<model>, HTTP <status>): <first 260 chars of body>` (`RP:195-201`).
  Test: `core/src/llm.rs::stream_error_event_and_http_error_become_errors`
- **RES-12** SSE parsing: split on `\n`, keep the partial tail; only trimmed lines starting `data:`; skip empty and `[DONE]`; malformed JSON ignored; flush the tail at end (`RP:224-229`, `RP:336-362`).
  Test: `core/src/llm.rs::collects_text_and_citations_from_every_event_shape`
- **RES-13** Text = concatenated `response.output_text.delta`; only while still empty fall back to `output_text.done.text`, `content_part.done.part.text`, output item content text, `response.completed.response.output_text`; final text trimmed (`RP:290-335`, `RP:369`).
  Test: `core/src/llm.rs::collects_text_and_citations_from_every_event_shape`
- **RES-14** `error` / `response.failed` → message = `error.message || response.error.message || message || "OpenAI Responses stream failed"`, thrown after the stream ends (`RP:300-305`, `RP:364-366`).
  Test: `core/src/llm.rs::stream_error_event_and_http_error_become_errors`

### Citation harvesting & URL normalisation
- **RES-15** Citations come from: `output_text.annotation.added`; `content_part.done` annotations; `output_item.done` items; every item in `response.completed.response.output`. For an item of type `web_search_call`: `action.url` (no title) and every `action.sources[]`; for any item: content-part annotations (`RP:272-298`, `RP:314-335`).
  Test: `core/src/llm.rs::harvests_web_search_call_action_sources_from_output_item_done`; `core/src/llm.rs::collects_text_and_citations_from_every_event_shape` (ported from vitest T:693)
- **RES-16** Only `http(s)://` URLs; dedupe by exact URL; first title wins; missing title → hostname without `www.` (`RP:212-222`).
  Test: `core/src/llm.rs::collects_text_and_citations_from_every_event_shape`
- **RES-17** `normalizeUrlKey`: must start `http(s)://` (after trim); key = lowercase host minus leading `www.` + percent-decoded path (raw path if decoding fails) with trailing slashes removed (`/` if empty). Scheme, port, query and fragment ignored (`RP:378-395`).
  Test: `core/src/research/tests.rs::url_keys_keep_raw_paths_with_malformed_escapes_and_reject_non_http`; `core/src/research/tests.rs::normalizes_track_keys_sanitizes_display_text_and_calibrates_highlights_and_urls` (ported from vitest T:221-227)

### Prompts (port word for word)
- **RES-18** All research and rewrite calls use `instructions = STYLE_CONTRACT` (`RP:19-34`).
  Test: `core/src/research/tests.rs::live_path_keeps_only_facts_whose_url_web_search_returned`
- **RES-19** `categoryGuidance` only if recent categories non-empty (`RP:710-723`). v19's `prevContext` segue clause is gone.
  Test: `core/src/research/tests.rs::cached_fact_sheet_goes_to_the_offline_scriptwriter_without_web_search`; `core/src/research/prompts.rs::fill_substitutes_once_without_re_expanding_values`
- **RES-20** Live prompt `combinedPrompt`, web search on (`RP:815-873`).
  Test: `core/src/research/tests.rs::live_path_keeps_only_facts_whose_url_web_search_returned`
- **RES-21** Offline (fact-sheet) prompt `offlinePrompt`, web search off; facts listed as `{index, claim, category, sourceLabel}` (`RP:736-774`).
  Test: `core/src/research/tests.rs::cached_fact_sheet_goes_to_the_offline_scriptwriter_without_web_search`
- **RES-22** Length-rewrite prompt inside `capScriptLength`, web search off (`RP:619-636`).
  Test: `core/src/research/tests.rs::uses_a_shorter_grounded_rewrite_when_the_script_overshoots`

### Flow
- **RES-23** No credentials → newest stored note for the track if any; else save and return a `minimal_id` tier-C note (`RP:689-696`).
  Test: `core/src/research/tests.rs::without_credentials_returns_the_saved_note_or_a_minimal_id`
- **RES-24** Fact-sheet cache: unless `forceRefresh`, usable facts = stored facts with confidence high/medium and a `sourceUrl`; ≥ 1 → offline rewrite (no web search) (`RP:725-731`).
  Test: `core/src/research/tests.rs::cached_fact_sheet_goes_to_the_offline_scriptwriter_without_web_search`; `core/src/research/tests.rs::force_refresh_skips_the_cached_fact_sheet`
- **RES-25** Offline tier: A if any usable fact is high, else B (no word-count rule) (`RP:732-734`).
  Test: `core/src/research/tests.rs::computes_tiers_in_code`; `core/src/research/tests.rs::cached_fact_sheet_goes_to_the_offline_scriptwriter_without_web_search`
- **RES-26** Offline result kept only if JSON parses, assembled script non-empty and has no non-Latin script; then capped (RES-38/39), saved with `verifiedFacts = usable facts`, `sourceMode:"live_research"`. Otherwise fall through to live research (`RP:776-812`).
  Test: `core/src/research/tests.rs::cached_fact_sheet_goes_to_the_offline_scriptwriter_without_web_search`; `core/src/research/tests.rs::unusable_offline_output_falls_through_to_web_search`
- **RES-27** Live: unparseable JSON → save and return a `minimal_id` tier-C note (retried later, TRK-08/LOOK-06) (`RP:875-881`).
  Test: `core/src/research/tests.rs::unparseable_live_output_returns_a_retryable_minimal_id`
- **RES-28** Citation whitelist: `normalizeUrlKey(citation.url)` → first citation per key (`RP:884-890`).
  Test: `core/src/research/tests.rs::live_path_keeps_only_facts_whose_url_web_search_returned`
- **RES-29** Fact accepted only if: claim is a string with trimmed length > 8; confidence high or medium (anything else = low, dropped); `normalizeUrlKey(sourceUrl)` matches a whitelisted citation. Kept fact: claim trimmed; category if valid else `studio_craft`; `sourceLabel` = model label trimmed || citation title || citation hostname; `sourceUrl` = the **citation's** URL; original array index recorded (`RP:896-919`).
  Test: `core/src/research/tests.rs::live_path_keeps_only_facts_whose_url_web_search_returned`
- **RES-30** Grounded assembly from `lines[]`: skip non-string/empty text; a line whose integer `factRefs` are all valid is kept; a line with no refs is kept; a line with any invalid ref is dropped; needs ≥ 1 kept line with refs; joined by a space, then sanitized (RES-40). Else fall back to a flat `script` string if given (sanitized); else empty (`RP:555-596`).
  Test: `core/src/research/tests.rs::grounded_assembly_drops_unverified_sentences_and_needs_one_grounded_line`
- **RES-31** No usable facts, grounded script < 8 words, or non-Latin script in it → tier-C note with `sourceMode:"live_research"` (no story; not retried); no fact sheet saved (`RP:921-936`).
  Test: `core/src/research/tests.rs::live_path_with_no_cited_fact_returns_a_tier_c_live_research_note`
- **RES-32** Year: accept `parsed.year` if a number in 1900..(current year + 1) and the track has no year (`RP:939-946`).
  Test: `core/src/research/tests.rs::accepts_a_model_year_only_when_spotify_has_none`
- **RES-33** Fact sheet upsert `{trackKey, artist, title: clean title, album, facts, updatedAt}`; on conflict only facts, summary and updated_at change (`RP:948-955`, `DB:202-209`).
  Test: `core/src/store.rs::store_fact_sheet_round_trip`; `core/src/research/tests.rs::live_path_keeps_only_facts_whose_url_web_search_returned`
- **RES-34** Live tier: A if any kept fact is high AND capped script ≥ 22 words; else B (`RP:968-972`).
  Test: `core/src/research/tests.rs::computes_tiers_in_code`
- **RES-35** Tiers: A/B as above; C = minimal note (RES-23/27/31, `RP:521`); D is declared but never produced (`TY:1`).
  Test: `core/src/research/tests.rs::computes_tiers_in_code`; `core/src/research/tests.rs::extracts_json_from_fenced_blocks_and_builds_clean_tier_c_minimal_ids`
- **RES-36** Note fields: `id = "note-" + first 10 chars of a random UUID`; `hookDimension = parsed || "Liner Note"`; highlight calibrated (RES-41); voiceId from the request; palette from trackKey; `createdAt` ISO; saved before returning (`RP:789-808`, `RP:974-994`).
  Test: `core/src/research/tests.rs::live_path_keeps_only_facts_whose_url_web_search_returned`

### 65-word cap
- **RES-37** `MAX_SCRIPT_WORDS = 65`; words = whitespace-split non-empty tokens (`RP:17`, `RP:598-600`).
  Test: `core/src/research/tests.rs::counts_words_and_flags_non_latin_scripts`; `core/src/research/jstext.rs::matches_javascript_whitespace_and_prefix_rules`
- **RES-38** ≤ 65 words → unchanged, no model call (`RP:616-617`).
  Test: `core/src/research/tests.rs::leaves_scripts_within_the_ceiling_alone_without_calling_the_model` (ported from vitest T:770)
- **RES-39** Over 65: one rewrite call; accepted only if JSON parses, grounded assembly of its `lines` (no flat-script fallback) is non-empty, has fewer words than the original, and has no non-Latin script; then returns rewrite + its highlight. Otherwise original kept. Abort errors are re-thrown; other errors keep the original (`RP:638-656`).
  Test: `core/src/research/tests.rs::uses_a_shorter_grounded_rewrite_when_the_script_overshoots`; `core/src/research/tests.rs::keeps_the_original_when_the_rewrite_cites_no_verified_fact_or_fails`; `core/src/research/tests.rs::overlong_live_script_is_rewritten_from_the_verified_facts_only` (ported from vitest T:785, T:807)

### Sanitizing, highlight, palette, minimal notes
- **RES-40** `sanitizeDisplayScript`, in order: remove `([x](url))`; `[x](http…)` → `x`; remove bare URLs; remove `【…】`; remove `[n]`; `**x**` → `x`; drop space before `.,;:`; collapse spaces; trim; replace every `!` with `.` unless artist, name or album contains `!` (`RP:428-446`).
  Test: `core/src/research/tests.rs::sanitize_removes_markers_and_softens_exclamations`; `core/src/research/tests.rs::normalizes_track_keys_sanitizes_display_text_and_calibrates_highlights_and_urls` (ported from vitest T:209-213)
- **RES-41** `calibrateHighlightPhrase`: strip md links and URLs from the candidate, trim; length must be 10..110; compare lowercased with curly quotes straightened; must occur exactly once; return the script's own substring at that position (`RP:452-476`).
  Test: `core/src/research/tests.rs::highlight_needs_one_unambiguous_match_of_sensible_length` (ported from vitest T:215-219)
- **RES-42** `pickAccentPalette(seed)`: `hash = (hash*31 + UTF-16 code unit) mod 2^32`, palette `hash % 6` from the 6 fixed triples (`RP:478-492`). Seed = trackKey for researched notes, `"${artist}:${cleanTitle}"` for minimal notes (`RP:526`, `RP:804`, `RP:989`).
  Test: `core/src/research/tests.rs::accent_palette_hash_matches_javascript`
- **RES-43** Non-Latin = Han, Hiragana, Katakana, Hangul, Cyrillic, Arabic, Thai, Devanagari (`RP:45-46`).
  Test: `core/src/research/tests.rs::counts_words_and_flags_non_latin_scripts`
- **RES-44** Minimal note script: Latin title and artist → `Now spinning[ from YEAR]. ARTIST, "TITLE."`; only artist Latin → `Now spinning[ from YEAR]. This is ARTIST[, off ALBUM].` (album only if Latin, title-normalized); else `Now spinning[ from YEAR]. Playing on Spotify.` Tier C, hookDimension `Track ID`, no facts (`RP:494-530`).
  Test: `core/src/research/tests.rs::extracts_json_from_fenced_blocks_and_builds_clean_tier_c_minimal_ids` (ported from vitest T:150-193)
- **RES-45** `extractJsonBlock`: use the first fenced ```` ``` ```` / ```` ```json ```` block if present; take from first `{` to last `}`; must parse to a non-array object, else null (`RP:408-422`).
  Test: `core/src/research/tests.rs::extracts_json_from_fenced_blocks_and_builds_clean_tier_c_minimal_ids` (ported from vitest T:151-154)

## 7. Speech (TTS)

- **TTS-01** One voice preset: `fish_adrian` ("Adrian", Fish reference `bf322df2096a46f18c579d0baa36f41d`) (`TY:14-23`). Speed is always 1.
  Test: `core/src/tts.rs::sends_the_exact_fish_request_and_writes_the_cache`
- **TTS-02** Synthesize returns null (no error) if already aborted, voice unknown, no Fish key, or spoken text empty (`TS:79-86`).
  Test: `core/src/tts.rs::no_key_or_nothing_to_say_returns_none`; `core/src/tts.rs::cancellation_stops_a_request_in_flight`
- **TTS-03** Spoken text = `normalizeForSpeech(script)` then `[x]` → `x`, trimmed (`TS:84-85`).
  Test: `core/src/tts.rs::normalizes_display_text_for_speech`
- **TTS-04** `normalizeForSpeech`, in order: remove `([x](url))`; `[x](http…)` → `x`; remove URLs; remove `【…】`; remove `[n]`; remove any (half/full-width) parenthetical containing CJK/kana/Hangul; remove remaining non-Latin chars (RES-43 set); straighten quotes; em/en dash (with surrounding spaces) → `, `; `feat.`/`ft.` → `featuring `; `Vol. N` → `Volume N`; `No. N` → `Number N`; `Pt.` → `Part `; `A&R` → `A and R`; remove `* _ \``; drop space before `.,;:`; collapse `, ,`; collapse spaces; trim (`TS:18-40`).
  Test: `core/src/tts.rs::normalizes_display_text_for_speech` (ported from vitest T:229-232)
- **TTS-05** Cache file name = `${voiceId}-${first 16 hex of sha256("s3-pro|<referenceId>|1.00|<spoken text>")}.mp3` in the audio dir (`TS:88-93`); the fixed `1.00` keeps v19's cached files valid.
  Test: `core/src/tts.rs::cache_filename_matches_the_typescript_digest`
- **TTS-06** Existing non-empty file → cache hit, no network, `cached:true`, `genSec:0` (`TS:103-110`).
  Test: `core/src/tts.rs::cache_hit_makes_no_request`
- **TTS-07** Request: `POST https://api.fish.audio/v1/tts`, headers `Authorization: Bearer <key>`, `Content-Type: application/json`, `model: s3-pro-free`, and on a 402 or 429 the same request once more with `model: s3-pro` (free tier first, changed 2026-12-12; was `s3-pro` only); body `{text, reference_id, format:"mp3", mp3_bitrate:128, prosody:{speed:1}}`; 60 000 ms timeout combined with abort (`TS:113-130`).
  Test: `core/src/tts.rs::sends_the_exact_fish_request_and_writes_the_cache`; `core/src/tts.rs::cancellation_stops_a_request_in_flight`
- **TTS-08** Non-2xx → error `Fish Audio synthesis failed (HTTP <status>): <first 200 chars>`; empty body → `Fish Audio synthesis failed: empty audio` (`TS:131-135`).
  Test: `core/src/tts.rs::http_errors_carry_status_and_trimmed_body`
- **TTS-09** Write to `<file>.tmp`, then rename (atomic) (`TS:137-139`).
  Test: `core/src/tts.rs::sends_the_exact_fish_request_and_writes_the_cache`
- **TTS-10** Duration = `round(bytes × 8 / 128 000 × 100) / 100` seconds (`TS:98`).
  Test: `core/src/tts.rs::estimates_duration_from_size_at_128_kbps`
- **TTS-11** Stored `audioUrl = "/audio/" + encodeURIComponent(filename)`; resolving a note's audio = decode the part after `/audio/`, join with audio dir, must exist (`TS:96`, `RE:1089-1094`).
  Test: `core/src/tts.rs::cache_filename_matches_the_typescript_digest`; `core/src/glue.rs::audio_urls_resolve_inside_the_audio_folder_only`
- **TTS-12** Status: `{online:true, engine:"fish-audio", lastLatencySec?}` with a key, else `{online:false, engine:"unavailable"}`; latency updated only by network syntheses (`TS:66-70`, `TS:140-141`).
  Test: `core/src/tts.rs::sends_the_exact_fish_request_and_writes_the_cache`; `core/src/tts.rs::no_key_or_nothing_to_say_returns_none`
- **TTS-13** Pre-synthesis: every speakable story is voiced when prepared — live research (TRK-19), lookahead (LOOK-09), Scene A when audio is missing (TRK-09, not on mid-song boot). Tier C is never voiced automatically.
  Test: `core/src/engine/tests.rs::uncached_song_stays_silent_and_its_voiced_story_goes_on_the_card`; `core/src/engine/tests.rs::lookahead_prepares_the_next_two_songs_in_order`; `core/src/engine/tests.rs::a_cached_story_without_audio_is_voiced_then_spoken`; `core/src/engine/tests.rs::tier_c_and_d_stories_are_never_spoken_automatically` (ported from vitest T:492)
- **TTS-14** `ensureNoteAudio`: if `voiceId` matches and the file exists → note as is; else join an in-flight synthesis for the same note id, or start one; null synth → null; save note with new voiceId/audioUrl/duration; if it is `currentNote`, replace and emit (`RE:1101-1125`).
  Test: `core/src/engine/tests.rs::two_hear_presses_share_one_voicing`; `core/src/engine/tests.rs::hear_has_no_gates_and_needs_a_fish_key`
- **TTS-16** Fish test line (onboarding): synthesize `VOICE_PREVIEW_SAMPLE` (`IX:30-31`) in the settings voice; null → error `Connect Fish Audio in Settings to hear the voice.`; else play it without ducking and return `{durationSec}` (`IX:592-614`).
  Test: `core/src/tts.rs::preview_uses_the_sample_line`; `core/src/app/tests.rs::fish_test_line_plays_without_ducking_or_says_the_key_is_missing`
- **TTS-17** Fish key = the saved `fish_api_key` (`DB:296-298`; v19 also read env `FISH_API_KEY`, dropped).
  Test: `core/src/glue.rs::fish_key_provider_reads_the_current_key`

## 8. Storage (STO)

- **STO-01** Files: `<dataDir>/sideband.sqlite` and `<dataDir>/audio/` (created on start) (`IX:23-26`, `TS:59`).
  Test: `core/src/store.rs::store_restricts_file_permissions` (the audio folder is used by every TTS and engine test)
- **STO-02** Pragmas: `journal_mode=WAL`, `synchronous=NORMAL`, `foreign_keys=ON`, `temp_store=MEMORY`, `cache_size=-8000` (`DB:108-112`).
  Test: `core/src/store.rs::store_opens_with_the_v19_pragmas`
- **STO-03** `settings(key TEXT PK, value TEXT NOT NULL)` (`DB:119-122`).
  Test: covered indirectly: every store test runs against the created schema, e.g. `core/src/store.rs::store_persists_settings_default_voice_and_tokens`
- **STO-04** `oauth_tokens(provider TEXT PK, access_token TEXT NOT NULL, refresh_token, expires_at INTEGER (epoch ms), client_id, email, raw_json, updated_at TEXT NOT NULL)` (`DB:124-133`).
  Test: replaced on purpose: tokens live in the Keychain, not SQLite (STO-22); `core/src/secrets.rs::secrets_oauth_tokens_round_trip_per_provider`
- **STO-05** `fact_sheets(track_key PK, artist, title, album, facts_json, summary_context NULL, updated_at)` (`DB:135-143`).
  Test: `core/src/store.rs::store_fact_sheet_round_trip`
- **STO-06** `broadcasts(id PK, track_key, track_json, tier, hook_dimension, script, highlight_phrase NULL, facts_json, voice_id, audio_url NULL, audio_duration_sec REAL NULL, accent_palette_json NULL, source_mode, created_at)` + indexes on `track_key`, `created_at DESC`, `(track_key, created_at DESC)`. No `voice_speed` column (`DB:145-165`).
  Test: `core/src/store.rs::store_saves_and_reads_broadcasts`
- **STO-07** `chat_messages(id PK, track_key, role, content, sources_json NULL, created_at)` + index `(track_key, created_at ASC)` (`DB:167-176`).
  Test: `core/src/store.rs::store_chat_returns_latest_n_in_ascending_order`
- **STO-08** Broadcast upsert on `id` changes only `voice_id, audio_url, audio_duration_sec, script` (`DB:210-221`).
  Test: `core/src/store.rs::store_saves_and_reads_broadcasts`
- **STO-09** Reading a broadcast: bad `track_json` → `{id: track_key, name:"Unknown track", artist:"Unknown artist", album:"", durationSec:0}`; bad facts → `[]`; `audio_duration_sec` 0/null → undefined (`DB:455-481`).
  Test: `core/src/store.rs::store_reads_corrupt_broadcast_rows_with_fallbacks`
- **STO-10** Latest note for a track = `ORDER BY created_at DESC LIMIT 1` (ISO string order) (`DB:222-224`).
  Test: `core/src/store.rs::store_saves_and_reads_broadcasts`; `core/src/engine/tests.rs::boot_shows_the_newest_stored_story`
- **STO-12** Chat page: latest N for a track by `created_at DESC, rowid DESC`, returned oldest-first (`DB:256-258`, `DB:526-542`).
  Test: `core/src/store.rs::store_chat_returns_latest_n_in_ascending_order` (ported from vitest T:237)
- **STO-13** Settings keys: `app_settings` (JSON), `spotify_client_id`, `fish_api_key`, `chatgpt_dynamic_client_id`, `chatgpt_ext_agent_host_id` (`DB:285-305`, `DB:310`, `DB:341-351`, `CA:51-54`, `CA:70-71`, `CA:122`).
  Test: `core/src/store.rs::store_persists_settings_default_voice_and_tokens`; `core/src/glue.rs::token_store_keeps_secrets_in_the_secret_store_and_ids_in_settings`
- **STO-14** Defaults: `storyLanguage "en"` (so `voiceId "fish_adrian"`; LANG-01 sets it at first launch), `autoSpeak true` (added 2026-12-12), `duckingEnabled true`, `duckingRatio 0.6` (0.65, then briefly 0.8, until 2026-12-12), `duckDownMs 600`, `duckUpMs 800` (`DB:37-49`).
  Test: `core/src/store.rs::store_persists_settings_default_voice_and_tokens` (ported from vitest T:47)
- **STO-15** Read settings: `voiceId` comes from `storyLanguage` (LANG-02); a stored `voiceId` and a stored `voiceSpeed` from v19 are ignored.
  Test: `core/src/store.rs::store_persists_settings_default_voice_and_tokens` (ported from vitest T:62-68)
- **STO-16** Derived settings: `hasFishApiKey`, `chatGptSignedIn` (row exists), `chatGptEmail`, `spotifyQueueConnected` (Spotify row exists), `spotifyClientId = token.clientId || setting spotify_client_id` (`DB:314-342`).
  Test: `core/src/store.rs::store_persists_settings_default_voice_and_tokens` (ported from vitest T:77-87)
- **STO-17** Update settings persists exactly `storyLanguage, autoSpeak, duckingEnabled, duckingRatio, duckDownMs, duckUpMs` (patch value ?? current) into `app_settings`; other fields ignored; **no range validation or clamping** (UI slider limits ratio to 0.2–1.0 step 0.05, `web/src/components/SettingsModal.tsx:186-195`) (`DB:345-364`).
  Test: `core/src/store.rs::store_persists_settings_default_voice_and_tokens`; `core/src/store.rs::store_settings_are_clamped`. Differs from v19: the Rust store clamps to the UI ranges (store port decision)
- **STO-18** `spotifyClientId` in a patch: non-empty → store trimmed; empty/null → delete (`DB:347-353`).
  Test: `core/src/store.rs::store_persists_settings_default_voice_and_tokens`
- **STO-19** Fish key: empty after trim → delete, else store trimmed (`DB:288-306`).
  Test: `core/src/store.rs::store_persists_settings_default_voice_and_tokens`; `core/src/secrets.rs::secrets_api_keys_are_trimmed_and_blank_deletes` (ported from vitest T:69-73)
- **STO-21** `normalizeTrackTitle`: strip ` - [YEAR ]Remaster(ed)|Live[ at…]|Mono|Stereo|Single Version|Radio Edit|Album Version|Deluxe[ Edition]|Bonus Track…` suffix; strip `(feat./ft./with …)`; strip `([YEAR ]remaster…/deluxe/mono/stereo/radio edit/single version…)`; collapse spaces; empty result → original trimmed. `makeTrackKey = lower(first comma-separated artist) + "::" + lower(clean title)` (`DB:51-64`).
  Test: `core/src/keys.rs::strips_edition_noise_and_featured_artists`; `core/src/keys.rs::keys_on_primary_artist_and_clean_title` (ported from vitest T:196-200)
- **STO-22** Secrets are: ChatGPT and Spotify access/refresh tokens and `fish_api_key` (brief: Keychain in Rust) (`DB:124-133`, `DB:284-306`).
  Test: `core/src/secrets.rs::secrets_oauth_tokens_round_trip_per_provider`; `core/src/secrets.rs::secrets_api_keys_are_trimmed_and_blank_deletes`; `core/src/glue.rs::token_store_keeps_secrets_in_the_secret_store_and_ids_in_settings`

## 9. Sign-ins (AUTH)

### ChatGPT
- **AUTH-01** Endpoints: authorize `https://auth.openai.com/api/accounts/authorize`, token `https://auth.openai.com/api/accounts/oauth/token`; resource `https://api.openai.com/v1`; scopes `openid profile email offline_access resource.invoke chatgpt.tokens.use.direct` (`CA:4-9`).
  Test: `core/src/auth/chatgpt.rs::builds_a_valid_loopback_dynamic_client_registration_authorization_url` (ported from vitest T:127)
- **AUTH-02** PKCE: verifier = base64url(48 random bytes), challenge = base64url(sha256(verifier)), `S256`; state = base64url(24 bytes); nonce = base64url(18 bytes); base64url without padding (`CA:19-25`, `CA:63-68`).
  Test: `core/src/auth.rs::pkce_s256_matches_rfc_7636_appendix_b`; `core/src/auth/chatgpt.rs::builds_a_valid_loopback_dynamic_client_registration_authorization_url`
- **AUTH-03** Client id = stored `chatgpt_dynamic_client_id`, else `dynamic_agent_client`; `agent_name_hint=Liner Notes` only with `dynamic_agent_client` (`CA:70-71`, `CA:99-101`).
  Test: `core/src/auth/chatgpt.rs::builds_a_valid_loopback_dynamic_client_registration_authorization_url`; `core/src/auth/chatgpt.rs::persists_and_reuses_the_issued_client_id` (ported from vitest T:138-139)
- **AUTH-04** `ext_agent_host_id` = stored `chatgpt_ext_agent_host_id` if it starts `urn:uuid:`, else a new `urn:uuid:<uuid>` that is stored (`CA:50-56`).
  Test: `core/src/auth/chatgpt.rs::builds_a_valid_loopback_dynamic_client_registration_authorization_url` (ported from vitest T:140)
- **AUTH-05** Authorize params: `response_type=code, client_id, ext_agent_host_id, redirect_uri, scope, resource, code_challenge, code_challenge_method=S256, state, nonce[, agent_name_hint]` (`CA:86-101`).
  Test: `core/src/auth/chatgpt.rs::builds_a_valid_loopback_dynamic_client_registration_authorization_url`
- **AUTH-06** Pending sign-ins kept by state; entries older than 15 min are pruned when a new sign-in starts; a state is single-use (`CA:74-84`, `CA:114-118`).
  Test: `core/src/auth/loopback.rs::listener_receives_the_callback_serves_the_page_and_closes`; `core/src/auth/loopback.rs::one_sign_in_at_a_time_and_cancel_closes_the_port`
- **AUTH-07** Redirect URI `http://127.0.0.1:47821/oauth/chatgpt/callback`; the start command opens the authorize URL in the default browser and returns `{authUrl, callbackUrl, openedExternally}` (`IX:647-660`).
  Test: `core/src/auth/loopback.rs::redirect_uris_are_unchanged_from_v19`; `core/src/app/tests.rs::sign_ins_return_the_browser_url` (opening the browser is the Tauri crate's job)
- **AUTH-08** Callback with `error`/`error_description` or missing code/state → failure page "Couldn’t finish sign-in" with "Sign-in was canceled. Return to Liner Notes whenever you want to try again." for `access_denied`, else "Return to Liner Notes and try signing in again." (`IX:662-680`).
  Test: `core/src/auth/loopback.rs::listener_receives_the_callback_serves_the_page_and_closes`
- **AUTH-09** Unknown state → error "Invalid or expired OAuth state. Please try signing in again." → page "Sign-in link expired" / "Return to Liner Notes and try signing in again." (`CA:114-117`, `IX:692-702`).
  Test: `core/src/auth/loopback.rs::listener_receives_the_callback_serves_the_page_and_closes`
- **AUTH-10** Issued client id: effective id = callback `client_id` query param (trimmed) || pending client id; if ≠ `dynamic_agent_client`, store as `chatgpt_dynamic_client_id` (before the token exchange) (`CA:120-123`, `IX:665`).
  Test: `core/src/auth/chatgpt.rs::persists_and_reuses_the_issued_client_id`
- **AUTH-11** Token exchange: form `grant_type=authorization_code, client_id, code, redirect_uri, code_verifier, resource`; 10 000 ms timeout; non-2xx → `ChatGPT token exchange failed (<status>): <body>` (`CA:125-144`).
  Test: `core/src/auth/chatgpt.rs::persists_and_reuses_the_issued_client_id`
- **AUTH-12** Email = `email` claim of the `id_token` JWT payload, else of the access token (`CA:153-157`).
  Test: `core/src/auth.rs::decodes_jwt_payload_without_padding`; `core/src/auth/chatgpt.rs::persists_and_reuses_the_issued_client_id`
- **AUTH-13** Saved: access, refresh, `expiresAt = now + expires_in×1000` (if given), effective client id, email, `raw_json {"scope": …}`; then auth-updated (TRK-27) and page "Signed in" / "ChatGPT is connected[ (email)]. You can close this tab and return to Liner Notes." (`CA:159-170`, `IX:681-691`).
  Test: `core/src/auth/chatgpt.rs::persists_and_reuses_the_issued_client_id`; `core/src/auth/loopback.rs::listener_receives_the_callback_serves_the_page_and_closes`
- **AUTH-14** Bearer: token row present → if `expiresAt − now < 120 000 ms` and refresh token → refresh (single-flight; client id = row || stored dynamic id || `dynamic_agent_client`); else if not expired → access token; otherwise none (not signed in) (`CA:175-211`).
  Test: `core/src/auth/chatgpt.rs::refreshes_when_close_to_expiry`; `core/src/glue.rs::credentials_come_from_the_chatgpt_sign_in`
- **AUTH-15** Refresh: form `grant_type=refresh_token, client_id, refresh_token, resource`; 8000 ms; non-2xx → `Refresh failed (<status>)`; saves new access, refresh (or old one), new expiry, client id, keeps email (`CA:223-263`).
  Test: `core/src/auth/chatgpt.rs::refreshes_when_close_to_expiry`
- **AUTH-16** Refresh failure: `(400)`/`(401)` → delete the ChatGPT token (signed out); other errors → old token if not yet expired, else none (`CA:193-200`).
  Test: `core/src/auth/chatgpt.rs::rejected_refresh_signs_out`; `core/src/auth/chatgpt.rs::failed_refresh_keeps_an_unexpired_token_and_expired_tokens_are_skipped`
- **AUTH-18** Sign-out deletes only the ChatGPT token row (client id and host id stay); emit (`CA:265-267`, `IX:706-711`).
  Test: `core/src/app/tests.rs::signing_out_and_disconnecting_update_the_snapshot`

### Spotify
- **AUTH-20** Start: client id required after trim, else error `Paste your Spotify Client ID to continue.`; store as `spotify_client_id`; open the authorize URL; return `{authUrl, callbackUrl, openedExternally}` (`IX:714-733`).
  Test: `core/src/app/tests.rs::sign_ins_return_the_browser_url`
- **AUTH-21** Authorize `https://accounts.spotify.com/authorize`, params `response_type=code, client_id, scope="user-read-playback-state user-read-currently-playing", redirect_uri, code_challenge_method=S256, code_challenge, state`; verifier 48 bytes, state 18 bytes (`SQ:5-7`, `SQ:33-61`).
  Test: `core/src/auth/spotify.rs::pkce_sign_in_exchange_refresh_and_disconnect`
- **AUTH-22** Redirect URI is exactly `http://127.0.0.1:47821/oauth/spotify/callback` (users register it in their Spotify app; UI shows it for copying) (`IX:721`, `web/src/components/SettingsModal.tsx:21`).
  Test: `core/src/auth/loopback.rs::redirect_uris_are_unchanged_from_v19`
- **AUTH-23** Pending Spotify states are single-use and never expire (`SQ:43-48`, `SQ:64-66`).
  Test: `core/src/auth/spotify.rs::pkce_sign_in_exchange_refresh_and_disconnect`
- **AUTH-24** Callback with `error` or missing code/state → page "Spotify connection canceled" / "No worries — you can connect Spotify anytime from Settings." for `access_denied`, else "Couldn’t connect Spotify" / "Return to Liner Notes and try connecting again." (`IX:735-752`).
  Test: `core/src/auth/loopback.rs::spotify_denial_ends_the_sign_in_with_the_v19_page`
- **AUTH-25** Token exchange `https://accounts.spotify.com/api/token` form `grant_type=authorization_code, client_id, code, redirect_uri, code_verifier`; 8000 ms; non-2xx → `Spotify token exchange failed (<status>)`; save token with client id. Failure page "Couldn’t connect Spotify" / "The authorization link expired or was rejected. Return to Liner Notes and try again." (`SQ:63-99`, `IX:765-775`).
  Test: `core/src/auth/spotify.rs::pkce_sign_in_exchange_refresh_and_disconnect`; `core/src/auth/loopback.rs::spotify_callback_completes_the_exchange`
- **AUTH-26** Success → auth-updated (TRK-27), page "Spotify connected" / "Liner Notes will have each story ready before the next song starts. You can close this tab and return to Liner Notes." (`IX:753-764`).
  Test: `core/src/auth/loopback.rs::spotify_callback_completes_the_exchange` (the engine refresh after it: `core/src/engine/tests.rs::signing_in_upgrades_the_live_minimal_story_at_once_without_speaking`)
- **AUTH-27** Spotify token: refresh when `expiresAt − now < 90 000 ms` and refresh token and client id exist; single-flight; form `grant_type=refresh_token, client_id, refresh_token`; 6000 ms; success saves (keeps old refresh token if none); any failure → old token if not expired, else none. Never deletes the token (`SQ:101-154`).
  Test: `core/src/auth/spotify.rs::pkce_sign_in_exchange_refresh_and_disconnect`; `core/src/queue.rs::refreshes_the_token_on_401_and_retries`
- **AUTH-28** Disconnect deletes the Spotify token only (`spotify_client_id` stays) and runs LOOK-15 (`SQ:213-215`, `IX:779-784`).
  Test: `core/src/auth/spotify.rs::pkce_sign_in_exchange_refresh_and_disconnect`; `core/src/app/tests.rs::signing_out_and_disconnecting_update_the_snapshot`
- **AUTH-29** OAuth result page: title and message HTML-escaped (`& < > " '`), accent rule `#3b7a4b` ok / `#c2412d` error (`IX:46-53`, `IX:82-167`).
  Test: `core/src/auth/page.rs::escapes_oauth_html` (ported from vitest T:303-311)

## 10. Chat (CHAT)

- **CHAT-01** Needs a current note (`No active track note`) and a non-blank question (`Question is required`), checked in that order (`IX:629-639`).
  Test: `core/src/app/tests.rs::ask_needs_a_story_then_a_question_and_emits_after_answering`
- **CHAT-02** The user message (`id "msg-" + 10 uuid chars`, trimmed text, current note's trackKey) is saved before anything else (`CS:22-31`).
  Test: `core/src/chat/tests.rs::the_question_is_saved_first_trimmed_with_a_msg_id`
- **CHAT-03** History = latest 10 messages for the trackKey (includes the new question); the last 6 become `Listener: …` / `Host: …` lines (`CS:34`, `CS:61-64`).
  Test: `core/src/chat/tests.rs::the_prompt_holds_the_last_six_of_ten_messages`
- **CHAT-04** No credentials → saved assistant reply `Sign in with ChatGPT in Settings to ask about this song.` with no sources and no model call; the card's facts are not listed, since they may not answer what was asked (changed 2026-12-11; v19 listed them).
  Test: `core/src/chat/tests.rs::signed_out_says_to_sign_in_instead_of_answering`
- **CHAT-05** Online: `instructions = CHAT_SYSTEM_PROMPT` (`CS:7-11`), input = inline prompt with artist, raw name, album or `Unknown album`, year or `unknown year`, the card's story script, facts JSON (2-space), recent turns (`CS:66-73`); the instructions say to answer only what was asked (at most 5 sentences, fewer when enough), not to repeat the card's story, and to use the facts only where they bear on the question (changed 2026-12-11); web search on; no abort; 50 s timeout (RES-10).
  Test: `core/src/chat/tests.rs::online_the_request_matches_v19`
- **CHAT-06** Model call fails → delete the user message, propagate the error (shown as friendly) (`CS:84-88`, `IX:833-841`).
  Test: `core/src/chat/tests.rs::a_failed_answer_removes_the_question_and_returns_the_error`; `core/src/app/tests.rs::ask_needs_a_story_then_a_question_and_emits_after_answering`
- **CHAT-07** Reply = trimmed text; sources = first 3 citations `{label: title, url}`; saved (`CS:90-102`).
  Test: `core/src/chat/tests.rs::the_reply_keeps_the_first_three_citations`; `core/src/chat/tests.rs::the_question_is_saved_first_trimmed_with_a_msg_id`
- **CHAT-08** After answering, emit a snapshot (`IX:641`).
  Test: `core/src/app/tests.rs::ask_needs_a_story_then_a_question_and_emits_after_answering`
- **CHAT-09** Snapshot `chatMessages` = latest 30 for `researchProgress.trackKey ?? currentNote.trackKey`, oldest-first; `[]` if neither (`RE:154-158`).
  Test: `core/src/engine/tests.rs::chat_follows_the_song_being_researched_else_the_card`
- **CHAT-10** Chat is keyed by trackKey, so history survives a refresh or a new note for the same song (`CS:26`, `DB:256-258`).
  Test: `core/src/chat/tests.rs::chat_is_keyed_by_song_so_a_new_story_keeps_the_history`

## 11. UI-facing operations (API)

Each HTTP route becomes a Tauri command; the SSE stream becomes an event. Inputs/outputs below are the JSON bodies. Any thrown error → `{error: friendly(err)}` (HTTP 500) (`IX:833-841`).

- **API-01** `GET /api/state` → `RadioSnapshot`. v19 added `recentNotes`; the port drops it, since no screen lists them (`IX:515-518`, `RE:179-181`).
  Test: `core/src/engine/tests.rs::subscribers_get_the_current_snapshot_then_only_changes`
- **API-02** `GET /api/events` → stream of `RadioSnapshot`; first value sent on subscribe; every engine emit produces a value; identical consecutive payloads are skipped (`IX:373-397`, `IX:465-492`, `RE:140-147`, `RE:174-177`).
  Test: `core/src/engine/tests.rs::subscribers_get_the_current_snapshot_then_only_changes`
- **API-03** `PATCH /api/settings` in `Partial<AppSettings> & {fishApiKey?: string|null}` → `AppSettings`. The key is applied when not `undefined`, then STO-17/18; then emit (`IX:520-538`).
  Test: `core/src/app/tests.rs::settings_changes_emit`
- **API-06** `POST /api/broadcast/play {id?}` → `{ok:true, id}`; with id it first does select (TRK-25, which cancels pending live work), without id uses `currentNote`; none → `No broadcast note selected` (404). Playback is started, not awaited (`IX:557-567`).
  Test: `core/src/app/tests.rs::hear_reports_missing_stories_and_plays_the_named_one`
- **API-07** `POST /api/broadcast/stop` → `{ok:true}` after DUCK-19 completes (`IX:569-573`).
  Test: `core/src/engine/tests.rs::stop_emits_once_when_nothing_else_did`; `core/src/app/tests.rs::card_commands_forward_to_the_engine`
- **API-08** `POST /api/broadcast/refresh` → `{ok: note != null, note}` after research completes (TRK-28) (`IX:575-579`).
  Test: `core/src/engine/tests.rs::refresh_re_researches_from_scratch_and_never_speaks`; `core/src/app/tests.rs::card_commands_forward_to_the_engine`
- **API-11** `POST /api/open-url {url}` → `{ok:true, openedExternally}`; only `http(s)://` (case-insensitive) else `Only http(s) URLs are allowed` (400). Already exists as Tauri command `open_external_url` (`IX:616-627`, `src-tauri/src/lib.rs:21-34`).
  Test: `src-tauri/src/lib.rs::only_http_urls_are_opened` (the Tauri command `open_external_url`; it returns nothing on success)
- **API-12** `POST /api/chat {question}` → `ChatMessage` (assistant) (CHAT-01..08) (`IX:629-644`).
  Test: `core/src/app/tests.rs::ask_needs_a_story_then_a_question_and_emits_after_answering`
- **API-13** `POST /oauth/chatgpt/start` → `{authUrl, callbackUrl, openedExternally}` (AUTH-07) (`IX:647-660`).
  Test: `core/src/app/tests.rs::sign_ins_return_the_browser_url`
- **API-14** `POST /oauth/chatgpt/signout` → `{ok:true}` (AUTH-18) (`IX:706-711`).
  Test: `core/src/app/tests.rs::signing_out_and_disconnecting_update_the_snapshot`
- **API-15** `POST /oauth/spotify/start {clientId}` → `{authUrl, callbackUrl, openedExternally}` or 400 (AUTH-20) (`IX:714-733`).
  Test: `core/src/app/tests.rs::sign_ins_return_the_browser_url`
- **API-16** `POST /oauth/spotify/disconnect` → `{ok:true}` (AUTH-28) (`IX:779-784`).
  Test: `core/src/app/tests.rs::signing_out_and_disconnecting_update_the_snapshot`
- **API-17** `RadioSnapshot` = `{spotify: SpotifyState, currentNote: BroadcastNote|null, upNext: {track, status:"queued"|"preloading"|"ready"}|null, chatMessages: ChatMessage[], ducking: DuckingStatus, tts: TtsStatus, settings: AppSettings, researchProgress: {trackKey, track, phase:"searching"|"voicing", startedAt}|null, lastError: string|null}` (`TY:139-150`, `RE:149-172`).
  Test: `core/src/engine/tests.rs::the_snapshot_serializes_like_shared_types`; `core/src/types.rs::serializes_with_the_ui_field_names`
- **API-18** Payload field names and shapes exactly as `shared/types.ts` (`SpotifyTrack`, `BroadcastNote`, `VerifiedFact`, `ChatMessage`, `AppSettings`, `DuckingStatus`, `TtsStatus`); optional fields are **omitted** when unset; the nullable snapshot fields above are explicit `null` (`TY:25-150`).
  Test: `core/src/types.rs::serializes_with_the_ui_field_names`; `core/src/engine/tests.rs::the_snapshot_serializes_like_shared_types`
- **API-19** `lastError` in the snapshot = engine error ?? player permission error (POLL-10) (`RE:170`).
  Test: `core/src/engine/tests.rs::snapshots_emit_only_on_real_changes_never_on_position`
- **API-20** UI reads backend state as: a "Finish setting up" screen whenever ChatGPT is not signed in or there is no Fish key, whose button reopens the onboarding at the first missing step, in the order ChatGPT, Fish Audio, Spotify access (when no grant is remembered) (changed 2026-12-11, queue dropped 2026-12-12; v19: setup screen when auth none OR no Fish key OR Spotify not connected, AND no `currentNote`). ChatGPT, Fish Audio and Spotify access are required: Next stays disabled until each is done. The Spotify queue step is optional and offers Later (POLL-17, changed 2026-12-12). The onboarding opens at launch whenever setup is incomplete and has no close button or Escape: it ends only with Start listening (changed 2026-12-12; until then it could be closed, and a closed one stayed closed at later launches); voice busy = `ducking.active && phase != "restoring"`; Hear passes `currentNote.id`; tier C shows "No story for this song." without Hear (changed 2026-12-12); refresh hidden and the ask box disabled while `researchProgress`, since `currentNote` is then still the previous song's (changed 2026-12-12) (`web/src/App.tsx:683-700`, `1091-1095`, `795`).
  Test: `core/src/app/tests.rs::the_snapshot_has_what_the_setup_and_voice_busy_checks_read` (the fields the setup and voice-busy checks read; `ducking.active` stays on while restoring); `core/src/app/tests.rs::hear_reports_missing_stories_and_plays_the_named_one` (Hear with the card's id plays that card); `core/src/engine/tests.rs::tier_c_and_d_stories_are_never_spoken_automatically`; `core/src/engine/tests.rs::an_uncached_song_shows_searching_at_once` (`researchProgress` set during research). The drawing itself stays in web/src/App.tsx
- **API-21** UI fetches the full state if no event arrives within 250 ms of subscribing (`web/src/App.tsx:568-586`). In the port the UI fetches once as soon as it is listening, so no change can be missed and no 250 ms wait is needed (`web/src/App.tsx`, `subscribeRadioEvents`).
  Test: `core/src/app/tests.rs::get_snapshot_returns_the_current_state_without_waiting_for_an_event`; `core/src/engine/tests.rs::subscribers_get_the_current_snapshot_then_only_changes`

## 12. Error mapping (ERR)

- **ERR-01** First, a Fish Audio HTTP 401/403 → "Fish Audio didn’t accept this key. Check it and paste it again." 402 → "Your free Fish Audio use has run out. Add credit to your Fish Audio account to keep hearing stories, at about half a US cent each." and 429 → "Couldn’t prepare the voice for this story." (added 2026-12-11, 402 text and 429 changed 2026-12-12; v19 read a Fish 401 as an expired ChatGPT session). Then `friendly(err)` on the lowercased message, first match wins: `401`/`unauthorized`/`invalid_grant` → "Your ChatGPT sign-in has ended. Sign in again to keep finding stories." (v19: "Session expired — sign in with ChatGPT again in Settings."); `429`/`rate limit`/`quota` → "Couldn’t look up the story right now — try refreshing in a moment."; `fish audio`/`synthesis` → "Couldn’t prepare the voice for this story."; `openai`/`responses api`/`empty response` → "Couldn’t look up the story right now — try refreshing in a moment."; `timeout`/`abort`/`fetch failed`/`enotfound` → "Couldn’t reach the network — check your connection and try again."; `payload too large` → "Request was too large."; else "Something went wrong — please try again in a moment." (`IX:169-192`).
  Test: `core/src/errors.rs::maps_errors_in_v19_order_without_leaking_details`; `core/src/errors.rs::fish_key_and_credit_failures_name_fish_audio`; `core/src/errors.rs::rust_only_wordings_map_back_to_node_messages`; `core/src/errors.rs::reqwest_failures_read_as_fetch_failed_not_as_their_url` (ported from vitest T:313-318)
- **ERR-02** User-visible errors never contain model names or HTTP status codes (`IX:169-192`).
  Test: `core/src/errors.rs::maps_errors_in_v19_order_without_leaking_details`; `core/src/errors.rs::reqwest_failures_read_as_fetch_failed_not_as_their_url` (ported from vitest T:313-318)
- **ERR-03** Fixed messages: "Connect Fish Audio in Settings to hear the stories." (`RE:1062`, `RE:1140`); "Connect Fish Audio in Settings to hear the voice." (`IX:602`); permission text (POLL-10); command validation texts (API-06/11, AUTH-20, CHAT-01).
  Test: `core/src/engine/tests.rs::hear_has_no_gates_and_needs_a_fish_key`; `core/src/app/tests.rs::fish_test_line_plays_without_ducking_or_says_the_key_is_missing`; `core/src/app/tests.rs::hear_reports_missing_stories_and_plays_the_named_one`; `core/src/app/tests.rs::ask_needs_a_story_then_a_question_and_emits_after_answering`; `core/src/app/tests.rs::sign_ins_return_the_browser_url`; `core/src/player/spotify_mac.rs::permission_errors_become_the_bridge_error`
- **ERR-04** Where `lastError` is set: live track change (TRK-21), prepare (TRK-20), speaking (SPK-09/12). It is cleared by: new research start (TRK-11/17), Scene A success, Hear with an id (TRK-25), successful speak start (SPK-10), successful resynth.
  Test: `core/src/engine/tests.rs::errors_are_set_and_cleared_where_v19_did`; `core/src/engine/tests.rs::research_errors_show_friendly_and_timeouts_stay_silent`; `core/src/engine/tests.rs::an_unexpected_live_change_error_is_shown`; `core/src/engine/tests.rs::speaking_clears_the_last_error_and_passes_the_ducking_settings`; `core/src/engine/tests.rs::a_speaking_error_is_shown`

## 13. Security that still matters (SEC)

- **SEC-01** Data dir mode 0700, database file 0600 (best effort) (`IX:306-316`, `IX:324-335`).
  Test: `core/src/store.rs::store_restricts_file_permissions`
- **SEC-02** Only `http://`/`https://` URLs are opened externally (`IX:618`, `src-tauri/src/lib.rs:23-25`).
  Test: `src-tauri/src/lib.rs::only_http_urls_are_opened`
- **SEC-03** Audio file access: percent-decode, take the base name only, reject empty/`.`/`..`, serve only from the audio dir; missing or empty file = not found (`IX:787-803`, `IX:251-263`).
  Test: `core/src/glue.rs::audio_urls_resolve_inside_the_audio_folder_only`
- **SEC-04** OAuth: PKCE S256, single-use state checked on callback (AUTH-02/06/23); the temporary loopback listener binds `127.0.0.1` only (`IX:21`).
  Test: `core/src/auth.rs::pkce_s256_matches_rfc_7636_appendix_b`; `core/src/auth/loopback.rs::allows_only_loopback_hosts`; `core/src/auth/loopback.rs::foreign_host_is_refused`; `core/src/auth/loopback.rs::listener_receives_the_callback_serves_the_page_and_closes`
- **SEC-05** OAuth result pages HTML-escape all dynamic text (AUTH-29).
  Test: `core/src/auth/page.rs::escapes_oauth_html`
- **SEC-06** Secrets (STO-22) are never logged or included in user-visible errors.
  Test: `core/src/llm.rs::debug_output_redacts_the_token`; `core/src/errors.rs::reqwest_failures_read_as_fetch_failed_not_as_their_url`; `core/src/errors.rs::maps_errors_in_v19_order_without_leaking_details`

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

- `server/seed-data.ts` and everything only it uses: `sourceMode:"seeded_verified"`, the `source_mode != 'seeded_verified'` filters and `includeSeeded` variants (`DB:225-250`, `DB:488-509`), `nativeSubtitle` (`TY:34`). Test fixture only (brief).
- `isLegacyBrokenTierC` and `LEGACY_BROKEN_TIER_C_CUTOFF_ISO` (`RE:44-55`, used at `RE:513`, `RE:695`, `RE:924`): heals only tier-C rows created before 2026-12-08T05:00Z by the v5/v6 sources bug. Pure old-data repair.
- **`minimal_id` upgrade IS ported** (TRK-08, TRK-27, LOOK-06): current code still creates `minimal_id` notes when signed out (`RP:693`) or when the model's JSON fails to parse (`RP:878`), so the retry path is live behaviour, not legacy.
- The flat `script` fallback in grounded assembly (`RP:590-593`) is about model output, not stored data, so it is ported (see Open questions #12).
- Dev run-from-source daemon logic: `find_sideband_root`, `find_node_binary`, precompiled-bundle freshness, version check, port shutdown/kill, `daemon.log` (`src-tauri/src/lib.rs:41-245`); `PROJECT_ROOT`/`dist` detection and `SIDEBAND_DATA_DIR` (`IX:16-27`); `start-sideband.sh`.
- osascript one-shot and `pgrep` fallbacks, non-darwin path, the JXA worker process and its lifecycle (`SB:12-174`, `SB:230-369`, `SB:421-442`, `SB:496-567`, `SB:578-583`, `SB:595-603`): replaced by in-process Apple Events. The rules they implement (POLL-05..11) are ported.
- Segues, removed on 2026-12-11: the `prevContext` prompt clause and `usedSegue`, `segueFrom` on notes and its column, the segue label, stale-segue re-research (live and lookahead) and its auto-speak (v19 SPK-06), and `prevLiveNote` (v19 TRK-15). The 12 s dwell stays for recent categories (LOOK-13).
- Features with no screen in the app, removed on 2026-12-11: browsing past stories (`POST /api/broadcast/select` as its own command, `recentNotes` in the snapshot and the recent-notes query, `DB:241-250`), return to live (`POST /api/broadcast/live`, `RE:262-280`), and re-voicing the card in another voice or speed (`POST /api/broadcast/resynth`, `RE:1053-1078`). The select step stays inside Hear (TRK-25).
- OpenAI API key sign-in, removed on 2026-12-11: `openai_api_key`, `openaiAuthMode`, `hasOpenAiApiKey`, the bearer's API key fallback (`CA:206-211`), auth-updated on saving a key (`IX:531-535`), and the environment fallbacks (`OPENAI_API_KEY`, `FISH_API_KEY`, `SIDEBAND_MODEL`). ChatGPT sign-in is the only way in.
- The one-time copy of the Node app's `.sideband-data`, removed on 2026-12-11 after the owner's data had been copied. New installs start empty.
- Voice settings, removed on 2026-12-11: the voice preview (`POST /api/voice/preview`, API-10) and the speed setting (`voiceSpeed`). There is one voice, so Settings no longer shows a Voice section; speed is always 1.
- Unused code: `SpotifyBridge.control` (no route) (`SB:586-604`); `RadioEngine.triggerTellMeNow` (no route) (`RE:1027-1051`); the pipeline `mode` parameter (never read) (`RP:682`); `sentenceTimings` (never filled) (`SB:807`, `SB:868`).

## Open questions (ambiguous or contradictory in v19)

1. **The 65-word cap is not hard.** A rewrite is accepted if merely shorter than the original, even if still > 65 (`RP:653`); on failure the over-long original stands (`RP:643`, `RP:647`, `RP:654`). The style prompt also says "At most 60 words" (`RP:32`).
2. **Tier A rule differs by path:** live needs a high fact AND ≥ 22 words (`RP:970`); fact-sheet rewrite needs only a high fact (`RP:732-734`).
3. **Highlight length:** prompts say 12–90 characters (`RP:628`, `RP:755`, `RP:844`); code accepts 10–110 (`RP:461`).
4. *(Moot: the speed setting was removed on 2026-12-11.)* **voiceSpeed is half-tracked:** no `voice_speed` column (`DB:145-161`), so it is lost on reload (`DB:455-481`); resynth and `ensureNoteAudio` don't update it (`RE:1066-1071`, `RE:1110-1115`); the speed check runs only when it's defined (`RE:471-476`); `ensurePreparedNote` and `ensureNoteAudio` check voiceId only (`RE:956`, `RE:1102`). A speed change re-voices only via resynth or in-memory lookahead notes. (The UI exposes no speed control today.)
5. **Stale segue and auth:** lookahead treats a mismatched segue as stale even without auth (`RE:523-525`); live paths require auth (`RE:690-692`, `RE:933-935`).
6. **Hear cancels pending live work:** the UI always sends `id`, so play runs `selectNoteById`, which bumps the sequence and cancels the settle wait, live abort and pending queue refresh (`IX:559`, `RE:253-254`, `web/src/App.tsx:698`).
7. **Fish 401 is reported as a ChatGPT session expiry:** the `401` check precedes the `fish audio` check (`IX:173` vs `IX:179`).
8. **Signed in while unusable:** any ChatGPT token row counts (`DB:318-320`), even expired with no refresh token, while the bearer returns none (`CA:201-211`). (Since 2026-12-11 this is `chatGptSignedIn`; `openaiAuthMode` was removed.)
9. **Pending OAuth expiry:** ChatGPT's 15-min limit is only enforced when a new sign-in starts (`CA:82-84`), not at callback (`CA:114-118`); Spotify pending states never expire (`SQ:43-48`).
10. **Redirect port:** Spotify's redirect URI is fixed to `127.0.0.1:47821` and registered by the user in their Spotify app (`web/src/components/SettingsModal.tsx:21`, `IX:721`), so the temporary listener must bind exactly that port and path. ChatGPT's callback is also on 47821 (`IX:648`); whether the issued `oaiapp_…` client id is tied to that redirect URI is unknown, so keep 47821 there too.
11. **"Ready before it started" is not enforced in Scene A:** a cached note is spoken at any position up to 72% of the song (`RE:702-713`), and Scene A may first spend seconds voicing a cached note that lacks audio before speaking it (`RE:726-762`, `RE:775-777`).
12. **Ungrounded fallback:** if `lines` yield no grounded sentence but the model also returned a flat `script`, that unverified text is used (`RP:585-593`).
13. **Palette seed differs:** researched notes hash `trackKey` (`RP:804`, `RP:989`); minimal notes hash `"${artist}:${cleanTitle}"` (`RP:526`).
14. **Tier D** is in the type (`TY:1`) but never produced; the UI special-cases only C (`web/src/App.tsx:1091`).
15. *(Decided: dropped on 2026-12-11.)* **Env fallbacks** `OPENAI_API_KEY`, `FISH_API_KEY`, `SIDEBAND_MODEL` (`DB:285`, `DB:297`, `RP:65`) are dev conveniences; port or drop needs a decision.
16. **Removed-voice fallback** (`DB:322-334`) is partly old-data compatibility (the vitest names a removed Kokoro voice, `T:62`) and partly validation; listed as ported (STO-15).
17. **Pre-duck vs ready:** pre-duck needs only an audio file for the next note (`RE:423`), while up-next "ready" needs audio in the current voice/speed (`RE:531`).
18. **Refresh drops `raw_json`** on a ChatGPT token refresh (`CA:252-260`); harmless but differs from the sign-in record.

### What the Rust port did with these

Every open question above keeps v19's behaviour on purpose; nothing was "fixed" in the port:

1. Kept: a shorter rewrite is accepted even if still over 65 words; a failed rewrite keeps the original (RES-39).
2. Kept: the two tier-A rules differ by path (RES-25, RES-34).
3. Kept: highlights of 10–110 characters are accepted (RES-41).
4. Moot: the speed setting was removed on 2026-12-11; speed is always 1.
5. Moot: segues were removed on 2026-12-11.
6. Kept: `play_note` with an id selects first, which cancels pending live work (`AppCore::play_note`).
7. Changed 2026-12-11: a Fish 401/403 says the Fish key was not accepted, and a 402 says the account is out of credit (`core/src/errors.rs::fish_key_and_credit_failures_name_fish_audio`). Changed 2026-12-12: voicing tries Fish's free `s3-pro-free` first and retries a 402 or 429 on `s3-pro` (`core/src/tts.rs::a_refused_free_request_is_retried_on_the_paid_model`); a 402 then means the free use has run out with no credit, and a Fish 429 says the voice failed instead of the story lookup.
8. Kept: any ChatGPT token row reports signed in (`chatGptSignedIn`, STO-16).
9. Kept: the 15-minute ChatGPT limit is checked only when a new sign-in starts; Spotify states never expire.
10. The listener binds 127.0.0.1:47821 for both providers (AUTH-07, AUTH-22).
11. Kept: Scene A speaks a cached story anywhere up to 72% of the song, and may voice it first (`core/src/engine/tests.rs::a_cached_story_without_audio_is_voiced_then_spoken`, `…::auto_speech_needs_playing_and_the_first_72_percent`).
12. Kept: the flat `script` fallback in grounded assembly.
13. Kept: the two palette seeds.
14. Kept: tier D exists in the type and is never spoken (`core/src/engine/tests.rs::tier_c_and_d_stories_are_never_spoken_automatically`).
15. Dropped on 2026-12-11: the `OPENAI_API_KEY` / `FISH_API_KEY` environment fallbacks and the `SIDEBAND_MODEL` override.
16. Kept: an unknown stored voice falls back to the default voice.
17. Kept: pre-duck needs only an audio file, not one in the current voice (`core/src/engine/tests.rs::the_music_is_pre_ducked_1_6s_before_a_prepared_next_song`).
18. Kept: a ChatGPT refresh drops `raw_json`.

Other v19 behaviour kept although it looks accidental:
- The 50 s research timeout counts as an abort ("…aborted due to timeout"), so it clears progress without showing an error (`core/src/engine/tests.rs::research_errors_show_friendly_and_timeouts_stay_silent`).
- A refresh or a return to live bumps the sequence without aborting research already in flight; that research finishes and its result is dropped.
- The in-flight entry for a song is removed when any prepare for it finishes, even if a newer one replaced it.
- TRK-23's guard inside Scene A is unreachable (see its Test line) and is kept anyway; the rule's outcome is tested through TRK-22.
- A sign-in that fails in the browser is only logged, as v19 only showed it on the result page.

Where the port differs on purpose:
- STO-17: the Rust store clamps settings to the UI ranges (store port decision).
- TTS-16 and onboarding: core plays the Fish test and the demo itself, without ducking, and returns `{durationSec}` instead of an audio URL.
- A failed player read (`Err`) is treated like a transient error (POLL-09), as any thrown error was in v19.
