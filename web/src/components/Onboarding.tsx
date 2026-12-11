import React, { useEffect, useRef, useState } from "react";
import { ArrowLeft, AudioLines, Check, Copy, Square, Volume2, X } from "lucide-react";
import type { BroadcastNote, RadioSnapshot, SpotifyTrack } from "../../../shared/types";
import {
  getDemoNote,
  openAutomationSettings,
  openExternalUrl,
  openSpotify,
  playDemo,
  spotifyAccess,
  type SpotifyAccess,
  startChatGptOAuth,
  startSpotifyQueueOAuth,
  testFishVoice,
  testSpotifyQueue,
  updateSettings,
} from "../api";
import { cleanDisplayMeta, formatClock, formatShortSourceLabel } from "../format";
import { FISH_API_KEYS_URL, SPOTIFY_DASHBOARD_URL, SPOTIFY_REDIRECT_URI } from "../links";
import { useTimedPlayback } from "../usePlayback";

export type OnboardingStep = "demo" | "chatgpt" | "fish" | "spotifyAccess" | "spotify" | "done";

const STEPS: OnboardingStep[] = ["demo", "chatgpt", "fish", "spotifyAccess", "spotify", "done"];

interface OnboardingProps {
  snapshot: RadioSnapshot;
  initialStep: OnboardingStep;
  onClose: () => void;
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

/**
 * A sign-in that finishes in the browser: the command only opens it, and the outcome
 * arrives in a later snapshot (done flag, or a new lastError).
 */
function useBrowserSignIn(done: boolean, lastError: string | null) {
  const [phase, setPhase] = useState<"idle" | "opening" | "waiting">("idle");
  const [error, setError] = useState<string | null>(null);
  const errorAtStartRef = useRef<string | null>(null);

  useEffect(() => {
    if (done) {
      setPhase("idle");
      setError(null);
    }
  }, [done]);

  useEffect(() => {
    if (phase === "waiting" && lastError && lastError !== errorAtStartRef.current) {
      setError(lastError);
      setPhase("idle");
    }
  }, [phase, lastError]);

  const start = async (open: () => Promise<unknown>) => {
    setError(null);
    setPhase("opening");
    errorAtStartRef.current = lastError;
    try {
      await open();
      setPhase("waiting");
    } catch (err) {
      setError(errorText(err));
      setPhase("idle");
    }
  };

  return { phase, error, start };
}

/** The setup window is small: bring a status line that just appeared into view. */
function scrollIntoView(el: HTMLElement | null) {
  el?.scrollIntoView({ block: "nearest" });
}

function ExternalLink({ url, children }: { url: string; children: React.ReactNode }) {
  return (
    <a
      href={url}
      className="ll-step-link"
      onClick={(e) => {
        e.preventDefault();
        void openExternalUrl(url);
      }}
    >
      {children} ↗
    </a>
  );
}

function DemoCard({
  note,
  playing,
  remainingSec,
  onHear,
}: {
  note: BroadcastNote;
  playing: boolean;
  remainingSec: number | undefined;
  onHear: () => void;
}) {
  const [coverBroken, setCoverBroken] = useState(false);
  const { track, script, highlightPhrase } = note;

  const hlStart = highlightPhrase ? script.indexOf(highlightPhrase) : -1;
  const hlEnd = hlStart >= 0 && highlightPhrase ? hlStart + highlightPhrase.length : -1;

  const sources: Array<{ label: string; fullLabel: string; url?: string }> = [];
  const seen = new Set<string>();
  for (const fact of note.verifiedFacts) {
    const label = formatShortSourceLabel(fact.sourceLabel, fact.sourceUrl);
    if (!label || seen.has(label.toLowerCase())) continue;
    seen.add(label.toLowerCase());
    sources.push({ label, fullLabel: fact.sourceLabel, url: fact.sourceUrl });
    if (sources.length >= 2) break;
  }

  const timeSec = playing ? remainingSec : note.audioDurationSec;

  return (
    <div className="ll-onboard-demo">
      <div className="ll-track-identity">
        <div className="ll-cover">
          {track.artworkUrl && !coverBroken ? (
            <img src={track.artworkUrl} alt="" onError={() => setCoverBroken(true)} />
          ) : (
            <span>{track.year ?? "♪"}</span>
          )}
        </div>
        <div className="ll-track-meta">
          <div className="ll-track-title">{cleanDisplayMeta(track.name)}</div>
          <div className="ll-track-sub">
            {track.artist}
            {track.year ? ` (${track.year})` : ""}
          </div>
        </div>
      </div>

      <div className="ll-story-rail">
        <button
          type="button"
          className={`ll-note-play ${playing ? "speaking" : ""}`}
          onClick={onHear}
          aria-label={playing ? "Stop the sample" : "Hear a sample"}
        >
          {playing ? <Square size={10} /> : <AudioLines size={13} />}
          <span>{playing ? "Stop" : "Hear a sample"}</span>
          {timeSec ? <span className="ll-note-play-time">{formatClock(timeSec)}</span> : null}
        </button>
        <div className="ll-story-text">
          {hlStart < 0 ? (
            script
          ) : (
            <>
              {script.slice(0, hlStart)}
              <span className="ll-hl">{script.slice(hlStart, hlEnd)}</span>
              {script.slice(hlEnd)}
            </>
          )}
        </div>
        {sources.length > 0 && (
          <div className="ll-sources">
            {sources.map((src, idx) => (
              <React.Fragment key={idx}>
                {idx > 0 && <span className="ll-source-sep" aria-hidden="true">·</span>}
                {src.url ? (
                  <a
                    href={src.url}
                    onClick={(e) => {
                      e.preventDefault();
                      if (src.url) void openExternalUrl(src.url);
                    }}
                    className="ll-source-link"
                    title={src.fullLabel}
                  >
                    <span className="ll-source-text">{src.label}</span>
                    <span className="ll-source-arrow" aria-hidden="true">↗</span>
                  </a>
                ) : (
                  <span className="ll-source-text">{src.label}</span>
                )}
              </React.Fragment>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}

export function Onboarding({ snapshot, initialStep, onClose }: OnboardingProps) {
  const { settings, lastError } = snapshot;
  const [step, setStep] = useState<OnboardingStep>(initialStep);
  const playback = useTimedPlayback();

  const [demoNote, setDemoNote] = useState<BroadcastNote | null>(null);
  const [demoError, setDemoError] = useState<string | null>(null);

  const [fishKey, setFishKey] = useState("");
  const [editingFishKey, setEditingFishKey] = useState(false);
  const [fishError, setFishError] = useState<string | null>(null);
  const [fishVoiceOk, setFishVoiceOk] = useState(false);

  const [spotifyClientId, setSpotifyClientId] = useState(settings.spotifyClientId ?? "");
  const [copiedRedirect, setCopiedRedirect] = useState(false);
  const [queueTest, setQueueTest] = useState<
    | { busy: true }
    | { busy: false; playing?: boolean; upcoming?: SpotifyTrack[]; error?: string }
    | null
  >(null);

  const chatGptDone = settings.chatGptSignedIn;
  const fishDone = settings.hasFishApiKey;
  const spotifyDone = settings.spotifyQueueConnected;
  const chatGpt = useBrowserSignIn(chatGptDone, lastError);
  const spotify = useBrowserSignIn(spotifyDone, lastError);

  useEffect(() => {
    let cancelled = false;
    getDemoNote()
      .then((note) => {
        if (!cancelled) setDemoNote(note);
      })
      .catch((err) => {
        if (!cancelled) setDemoError(errorText(err));
      });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  // A new key has not been heard yet.
  useEffect(() => {
    if (!settings.hasFishApiKey) setFishVoiceOk(false);
  }, [settings.hasFishApiKey]);

  useEffect(() => {
    if (!spotifyDone) setQueueTest(null);
  }, [spotifyDone]);

  const stepIdx = STEPS.indexOf(step);
  const goBack = () => setStep(STEPS[Math.max(0, stepIdx - 1)]);
  const goNext = () => setStep(STEPS[Math.min(STEPS.length - 1, stepIdx + 1)]);

  const demoPlaying = playback.state?.key === "demo";
  const fishPlayback = playback.state?.key === "fish" ? playback.state : null;

  const handleHearDemo = async () => {
    if (demoPlaying) {
      playback.stop();
      return;
    }
    setDemoError(null);
    try {
      await playback.start("demo", playDemo);
    } catch (err) {
      setDemoError(errorText(err));
    }
  };

  const handleSaveFishKey = async () => {
    const key = fishKey.trim();
    if (!key) return;
    setFishError(null);
    try {
      await updateSettings({ fishApiKey: key });
      setFishKey("");
      setEditingFishKey(false);
      setFishVoiceOk(false);
    } catch (err) {
      setFishError(errorText(err));
    }
  };

  const handleTestFish = async () => {
    setFishError(null);
    setFishVoiceOk(false);
    try {
      if (await playback.start("fish", testFishVoice)) setFishVoiceOk(true);
    } catch (err) {
      setFishError(errorText(err));
    }
  };

  const handleTestQueue = async () => {
    setQueueTest({ busy: true });
    try {
      const { playing, upcoming } = await testSpotifyQueue();
      setQueueTest({ busy: false, playing, upcoming });
    } catch (err) {
      setQueueTest({ busy: false, error: errorText(err) });
    }
  };

  // Read the queue as soon as Spotify is connected, so a failure shows right away.
  useEffect(() => {
    if (step === "spotify" && spotifyDone && queueTest === null) void handleTestQueue();
  }, [step, spotifyDone, queueTest]);

  // macOS sends no notice when the permission changes (e.g. in System Settings), so
  // check it every second while this step is open.
  const [access, setAccess] = useState<SpotifyAccess | null>(null);
  const [asking, setAsking] = useState(false);
  useEffect(() => {
    if (step !== "spotifyAccess" || asking) return;
    let cancelled = false;
    const check = () =>
      void spotifyAccess(false).then((a) => {
        if (!cancelled) setAccess(a);
      });
    check();
    const t = setInterval(check, 1000);
    return () => {
      cancelled = true;
      clearInterval(t);
    };
  }, [step, asking]);

  const handleAllowAccess = async () => {
    setAsking(true);
    try {
      setAccess(await spotifyAccess(true));
    } finally {
      setAsking(false);
    }
  };

  // Spotify only shares the queue while a song is playing, so read it again once one starts.
  const spotifyPlaying = snapshot.spotify?.playerState === "playing";
  const waitingForPlay = queueTest?.busy === false && queueTest.playing === false;
  useEffect(() => {
    if (step !== "spotify" || !spotifyPlaying || !waitingForPlay) return;
    const t = setTimeout(() => void handleTestQueue(), 2000);
    return () => clearTimeout(t);
  }, [step, spotifyPlaying, waitingForPlay, queueTest]);

  const handleCopyRedirect = async () => {
    try {
      await navigator.clipboard.writeText(SPOTIFY_REDIRECT_URI);
      setCopiedRedirect(true);
      setTimeout(() => setCopiedRedirect(false), 1600);
    } catch {
      // Ignore clipboard failures
    }
  };

  // Every step is needed: without any one of them songs don't get a story read as they start.
  const stepDone =
    step === "chatgpt"
      ? chatGptDone
      : step === "fish"
        ? fishDone
        : step === "spotifyAccess"
          ? access === "allowed"
          : step === "spotify"
            ? spotifyDone
            : true;

  const head =
    step === "demo"
      ? { label: null, title: "Welcome to Liner Notes" }
      : step === "chatgpt"
        ? { label: "Step 1 of 4", title: "Sign in with ChatGPT" }
        : step === "fish"
          ? { label: "Step 2 of 4", title: "Connect Fish Audio" }
          : step === "spotifyAccess"
            ? { label: "Step 3 of 4", title: "Allow access to Spotify" }
            : step === "spotify"
              ? { label: "Step 4 of 4", title: "Connect your Spotify queue" }
              : { label: null, title: "You’re set" };

  const renderSignInStatus = (
    signIn: ReturnType<typeof useBrowserSignIn>,
    done: boolean,
    doneText: string
  ) =>
    done ? (
      <div className="ll-onboard-ok">✓ {doneText}</div>
    ) : signIn.error ? (
      <div className="ll-error-banner" role="alert" ref={scrollIntoView}>
        {signIn.error}
      </div>
    ) : signIn.phase === "waiting" ? (
      <div className="ll-hint" ref={scrollIntoView}>
        Finish signing in from your browser…
      </div>
    ) : null;

  return (
    <div className="ll-side-view ll-onboard" role="dialog" aria-label="Set up Liner Notes">
      <div className="ll-onboard-head">
        <div>
          {head.label && <div className="ll-section-label">{head.label}</div>}
          <h2 className="ll-page-title">{head.title}</h2>
        </div>
        <button className="ll-icon-btn" onClick={onClose} aria-label="Close setup">
          <X size={14} />
        </button>
      </div>

      <div className="ll-onboard-body" key={step}>
        {step === "demo" && (
          <>
            <div className="ll-onboarding-lede">
              Each song’s real story, read as it starts:
            </div>
            {demoNote ? (
              <DemoCard
                note={demoNote}
                playing={demoPlaying}
                remainingSec={playback.state?.remainingSec}
                onHear={() => void handleHearDemo()}
              />
            ) : !demoError ? (
              <div className="ll-hint">Loading the sample…</div>
            ) : null}
            {demoError && (
              <div className="ll-error-banner" role="alert">
                {demoError}
              </div>
            )}
          </>
        )}

        {step === "chatgpt" && (
          <>
            <div className="ll-onboarding-lede">
              Liner Notes looks up each song’s story with your ChatGPT account. Your browser
              opens to sign in.
            </div>
            {!chatGptDone && (
              <button
                className="ll-listen-btn ll-onboard-action"
                disabled={chatGpt.phase === "opening"}
                onClick={() => void chatGpt.start(startChatGptOAuth)}
              >
                {chatGpt.phase === "opening" ? "Opening…" : "Sign in"}
              </button>
            )}
            {renderSignInStatus(
              chatGpt,
              chatGptDone,
              `Signed in${settings.chatGptEmail ? ` as ${settings.chatGptEmail}` : ""}`
            )}
          </>
        )}

        {step === "fish" && (
          <>
            <div className="ll-onboarding-lede">
              Fish Audio reads each story aloud.
            </div>
            <div className="ll-guide-box">
              <div>
                <strong>1.</strong> Open <ExternalLink url={FISH_API_KEYS_URL}>Fish Audio API keys</ExternalLink>{" "}
                and create a key.
              </div>
              <div>
                <strong>2.</strong> Paste it here:
                {settings.hasFishApiKey && !editingFishKey ? (
                  <div className="ll-onboard-inline">
                    <span className="ll-onboard-ok">✓ Key saved</span>
                    <button className="ll-seg-btn" onClick={() => setEditingFishKey(true)}>
                      Change
                    </button>
                  </div>
                ) : (
                  <>
                    <div className="ll-settings-form">
                      <input
                        className="ll-ask-input small"
                        type="password"
                        value={fishKey}
                        onChange={(e) => setFishKey(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") void handleSaveFishKey();
                        }}
                        placeholder="API key"
                        aria-label="Fish Audio API key"
                      />
                      <button
                        className="ll-listen-btn small"
                        disabled={!fishKey.trim()}
                        onClick={() => void handleSaveFishKey()}
                      >
                        Save
                      </button>
                    </div>
                  </>
                )}
              </div>
              <div>
                <strong>3.</strong> Check the voice:
                <div className="ll-onboard-inline">
                  <button
                    className="ll-seg-btn with-icon"
                    disabled={!settings.hasFishApiKey || Boolean(fishPlayback)}
                    onClick={() => void handleTestFish()}
                  >
                    <Volume2 size={13} />
                    {fishPlayback?.phase === "loading"
                      ? "Testing…"
                      : fishPlayback?.phase === "playing"
                        ? `Speaking… ${formatClock(fishPlayback.remainingSec ?? 0)}`
                        : "Test voice"}
                  </button>
                  {fishVoiceOk && !fishPlayback && <span className="ll-onboard-ok">✓ Voice works</span>}
                </div>
              </div>
            </div>
            {fishError && (
              <div className="ll-error-banner" role="alert">
                {fishError}
              </div>
            )}
          </>
        )}

        {step === "spotifyAccess" && (
          <>
            <div className="ll-onboarding-lede">
              Liner Notes needs to see which song is playing in Spotify, and lower its volume
              while a story is read. macOS asks you once.
            </div>
            <div className="ll-guide-box">
              {access === "notRunning" ? (
                <div className="ll-onboard-inline">
                  <span>Open Spotify first.</span>
                  <button className="ll-seg-btn" onClick={() => void openSpotify()}>
                    Open Spotify
                  </button>
                </div>
              ) : access === "undecided" ? (
                <button
                  className="ll-listen-btn ll-onboard-action"
                  disabled={asking}
                  onClick={() => void handleAllowAccess()}
                >
                  {asking ? "Waiting for your answer…" : "Allow access"}
                </button>
              ) : access === "allowed" ? (
                <div className="ll-onboard-ok">✓ Allowed</div>
              ) : access === "denied" ? (
                <>
                  <div>
                    It’s turned off. In System Settings, turn on <strong>Spotify</strong> under{" "}
                    <strong>Liner Notes</strong>.
                  </div>
                  <button
                    className="ll-seg-btn ll-onboard-action"
                    onClick={() => void openAutomationSettings()}
                  >
                    Open System Settings
                  </button>
                </>
              ) : null}
            </div>
          </>
        )}

        {step === "spotify" && (
          <>
            <div className="ll-onboarding-lede">
              Needs Spotify Premium. Spotify asks you to make a small developer app first (about 3
              min) — then each story is ready as the song starts.
            </div>
            {!spotifyDone ? (
              <div className="ll-guide-box">
                <div>
                  <strong>1.</strong> Open{" "}
                  <ExternalLink url={SPOTIFY_DASHBOARD_URL}>Spotify Developer Dashboard</ExternalLink>{" "}
                  and click <strong>Create app</strong>. Any name and description will do.
                </div>
                <div>
                  <strong>2.</strong> Paste this into <strong>Redirect URIs</strong>, tick{" "}
                  <strong>Web API</strong>, then <strong>Save</strong>:
                  <div className="ll-redirect-row">
                    <span className="ll-redirect-uri">{SPOTIFY_REDIRECT_URI}</span>
                    <button
                      className="ll-icon-btn small"
                      onClick={() => void handleCopyRedirect()}
                      title={copiedRedirect ? "Copied" : "Copy Redirect URI"}
                      aria-label={copiedRedirect ? "Copied Redirect URI" : "Copy Redirect URI"}
                    >
                      {copiedRedirect ? <Check size={12} /> : <Copy size={12} />}
                    </button>
                  </div>
                </div>
                <div>
                  <strong>3.</strong> Copy your <strong>Client ID</strong> from the app’s Settings
                  and paste below:
                  <div className="ll-settings-form">
                    <input
                      className="ll-ask-input small"
                      value={spotifyClientId}
                      onChange={(e) => setSpotifyClientId(e.target.value)}
                      placeholder="Client ID"
                      aria-label="Spotify Client ID"
                    />
                    <button
                      className="ll-listen-btn small"
                      disabled={!spotifyClientId.trim() || spotify.phase === "opening"}
                      onClick={() =>
                        void spotify.start(() => startSpotifyQueueOAuth(spotifyClientId.trim()))
                      }
                    >
                      {spotify.phase === "opening"
                        ? "Opening…"
                        : spotify.phase === "waiting"
                          ? "Waiting…"
                          : "Connect"}
                    </button>
                  </div>
                  {/* Right under the button: below the box it would be out of view. */}
                  {renderSignInStatus(spotify, false, "")}
                </div>
              </div>
            ) : (
              <div className="ll-guide-box">
                <div className="ll-onboard-ok">✓ Connected</div>
                <div className="ll-onboard-inline">
                  {queueTest?.busy ? (
                    <span className="ll-hint">Reading your queue…</span>
                  ) : waitingForPlay ? (
                    <span className="ll-hint">Play a song in Spotify to check what’s up next.</span>
                  ) : (
                    queueTest?.upcoming && (
                      <span className="ll-onboard-ok ll-onboard-track">
                        {queueTest.upcoming[0]
                          ? `✓ Up next: ${cleanDisplayMeta(queueTest.upcoming[0].name)} · ${queueTest.upcoming[0].artist}`
                          : "✓ Works. Your queue is empty right now."}
                      </span>
                    )
                  )}
                  {queueTest && !queueTest.busy && !waitingForPlay && (
                    <button className="ll-seg-btn" onClick={() => void handleTestQueue()}>
                      Test again
                    </button>
                  )}
                </div>
              </div>
            )}
            {queueTest && !queueTest.busy && queueTest.error && (
              <div className="ll-error-banner" role="alert">
                {queueTest.error}
              </div>
            )}
          </>
        )}

        {step === "done" && (
          <>
            <div className="ll-onboarding-lede">
              Stories play at the start of songs you’ve queued in Spotify, while the music dips.
            </div>
            <div className="ll-onboarding-lede">
              A song that starts out of the blue still gets its story on the card. Press{" "}
              <strong>Hear</strong> to listen.
            </div>
          </>
        )}
      </div>

      <div className="ll-onboard-foot">
        {step !== "demo" ? (
          <button className="ll-back-btn" onClick={goBack}>
            <ArrowLeft size={14} />
            Back
          </button>
        ) : (
          <span />
        )}
        {step === "demo" ? (
          <button className="ll-listen-btn" onClick={goNext}>
            Set up
          </button>
        ) : step === "done" ? (
          <button className="ll-listen-btn" onClick={onClose}>
            Start listening
          </button>
        ) : (
          <button className="ll-listen-btn" disabled={!stepDone} onClick={goNext}>
            Next
          </button>
        )}
      </div>
    </div>
  );
}
