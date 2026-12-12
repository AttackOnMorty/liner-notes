import React, { useEffect, useRef, useState } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  CardAction,
  CardContent,
  CardDescription,
  CardFooter,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Field, FieldDescription, FieldError, FieldLabel } from "@/components/ui/field";
import { Highlight } from "@/components/ui/highlight";
import { Icon } from "@/components/ui/icon";
import { Input } from "@/components/ui/input";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from "@/components/ui/input-group";
import { ScrollArea } from "@/components/ui/scroll-area";
import { P } from "@/components/ui/typography";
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
import { cleanDisplayMeta, formatClock, formatShortSourceLabel, trackSubtitle } from "../format";
import { ClippedText } from "./ClippedText";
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
      className="text-link underline underline-offset-2 hover:text-link-hover"
      onClick={(e) => {
        e.preventDefault();
        void openExternalUrl(url);
      }}
    >
      {children} ↗
    </a>
  );
}

/** A finished step: small green status text with a check, as the library's settings blocks do. */
function Done({ children }: { children: React.ReactNode }) {
  return (
    <p role="status" className="flex items-center gap-2 text-sm font-bold text-green">
      <Icon name="circle-check" />
      {children}
    </p>
  );
}

const SPOTIFY_ACCESS_KEY = "liner-notes:spotifyAccessAllowed";

/** Whether Spotify access was granted when last seen. */
function spotifyAccessRemembered(): boolean {
  return window.localStorage.getItem(SPOTIFY_ACCESS_KEY) === "true";
}

/** macOS only answers while Spotify runs, so remember a grant and trust it while Spotify is closed. */
function rememberAccess(access: SpotifyAccess): SpotifyAccess {
  if (access === "allowed") window.localStorage.setItem(SPOTIFY_ACCESS_KEY, "true");
  else if (access !== "notRunning") window.localStorage.removeItem(SPOTIFY_ACCESS_KEY);
  else if (spotifyAccessRemembered()) return "allowed";
  return access;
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
    <div className="flex flex-col gap-4">
      <div className="flex items-center gap-3">
        <div className="grid size-12 shrink-0 place-items-center overflow-hidden rounded-sm bg-paper-shade text-muted-foreground">
          {track.artworkUrl && !coverBroken ? (
            <img src={track.artworkUrl} alt="" className="size-full object-cover" onError={() => setCoverBroken(true)} />
          ) : (
            <span className="ll-num text-sm">{track.year ?? "♪"}</span>
          )}
        </div>
        <div className="min-w-0">
          <ClippedText text={cleanDisplayMeta(track.name)} className="line-clamp-2 text-lg leading-tight font-bold" />
          <ClippedText text={trackSubtitle(track)} className="truncate text-sm text-muted-foreground" />
        </div>
      </div>

      <div>
        <Button variant="outline" size="sm" onClick={onHear} aria-label={playing ? "Stop the sample" : "Hear a sample"}>
          <Icon name={playing ? "square" : "audio-lines"} />
          {playing ? "Stop" : "Hear a sample"}
          {timeSec ? <span className="ll-num font-normal">{formatClock(timeSec)}</span> : null}
        </Button>
      </div>

      <P className="[&:not(:first-child)]:mt-0">
        {hlStart < 0 ? (
          script
        ) : (
          <>
            {script.slice(0, hlStart)}
            <Highlight>{script.slice(hlStart, hlEnd)}</Highlight>
            {script.slice(hlEnd)}
          </>
        )}
      </P>

      {sources.length > 0 && (
        <p className="flex flex-wrap gap-x-2 text-sm text-muted-foreground">
          {sources.map((src, idx) => (
            <React.Fragment key={idx}>
              {idx > 0 && <span aria-hidden="true">·</span>}
              {src.url ? (
                <a
                  href={src.url}
                  title={src.fullLabel}
                  className="underline underline-offset-2 hover:text-link-hover"
                  onClick={(e) => {
                    e.preventDefault();
                    if (src.url) void openExternalUrl(src.url);
                  }}
                >
                  {src.label} ↗
                </a>
              ) : (
                <span>{src.label}</span>
              )}
            </React.Fragment>
          ))}
        </p>
      )}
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
  const [asking, setAsking] = useState<"opening" | "asking" | null>(null);
  const [accessError, setAccessError] = useState<string | null>(null);
  useEffect(() => {
    if (step !== "spotifyAccess" || asking) return;
    let cancelled = false;
    const check = () =>
      void spotifyAccess(false).then((a) => {
        if (!cancelled) setAccess(rememberAccess(a));
      });
    check();
    const t = setInterval(check, 1000);
    return () => {
      cancelled = true;
      clearInterval(t);
    };
  }, [step, asking]);

  // macOS only asks while Spotify is running, so open it first (behind this window) if needed.
  const handleAllowAccess = async () => {
    setAccessError(null);
    try {
      if ((await spotifyAccess(false)) === "notRunning") {
        setAsking("opening");
        await openSpotify();
        const deadline = Date.now() + 15_000;
        while ((await spotifyAccess(false)) === "notRunning") {
          if (Date.now() > deadline) {
            setAccessError("Spotify didn’t open. Open it, then press Allow access again.");
            return;
          }
          await new Promise((done) => setTimeout(done, 500));
        }
      }
      setAsking("asking");
      setAccess(rememberAccess(await spotifyAccess(true)));
    } catch (err) {
      setAccessError(errorText(err));
    } finally {
      setAsking(null);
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

  // Every step is needed except the queue, which can wait (the button then reads Later):
  // without it, a song gets its story read as it starts only once the story is ready.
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

  const renderSignInStatus = (signIn: ReturnType<typeof useBrowserSignIn>) =>
    signIn.error ? (
      <FieldError ref={scrollIntoView}>{signIn.error}</FieldError>
    ) : signIn.phase === "waiting" ? (
      <FieldDescription role="status" ref={scrollIntoView}>
        Finish signing in from your browser…
      </FieldDescription>
    ) : null;

  const testVoiceButton = (
    <Button
      variant="outline"
      size="sm"
      disabled={!settings.hasFishApiKey || Boolean(fishPlayback)}
      onClick={() => void handleTestFish()}
    >
      <Icon name="volume-2" />
      {fishPlayback?.phase === "loading"
        ? "Testing…"
        : fishPlayback?.phase === "playing"
          ? `Speaking… ${formatClock(fishPlayback.remainingSec ?? 0)}`
          : "Test voice"}
    </Button>
  );

  const errorAlert = (text: string | null | undefined) =>
    text ? (
      <Alert variant="destructive" ref={scrollIntoView}>
        <Icon name="circle-alert" />
        <AlertDescription>{text}</AlertDescription>
      </Alert>
    ) : null;

  return (
    <section role="dialog" aria-label="Set up Liner Notes" className="flex min-h-0 flex-1 flex-col gap-6">
      <CardHeader>
        <CardTitle>
          <h2>{head.title}</h2>
        </CardTitle>
        {head.label && <CardDescription>{head.label}</CardDescription>}
        <CardAction>
          <Button variant="ghost" size="icon" onClick={onClose} aria-label="Close setup">
            <Icon name="x" />
          </Button>
        </CardAction>
      </CardHeader>

      {/* Keyed by step, so each step opens at its top. */}
      <ScrollArea key={step} className="min-h-0 flex-1">
      <CardContent className="flex flex-col gap-6 py-1" key={step}>
        {step === "demo" && (
          <>
            <p>Every song has a story. Here’s one:</p>
            {demoNote ? (
              <DemoCard
                note={demoNote}
                playing={demoPlaying}
                remainingSec={playback.state?.remainingSec}
                onHear={() => void handleHearDemo()}
              />
            ) : !demoError ? (
              <p className="text-sm text-muted-foreground">Loading the sample…</p>
            ) : null}
            {errorAlert(demoError)}
          </>
        )}

        {step === "chatgpt" && (
          <>
            <p>Liner Notes finds each song’s story with your ChatGPT account.</p>
            {chatGptDone ? (
              <Done>Signed in{settings.chatGptEmail ? ` as ${settings.chatGptEmail}` : ""}</Done>
            ) : (
              <Field className="gap-2">
                <div>
                  <Button disabled={chatGpt.phase === "opening"} onClick={() => void chatGpt.start(startChatGptOAuth)}>
                    {chatGpt.phase === "opening" ? "Opening…" : "Sign in"}
                  </Button>
                </div>
                {renderSignInStatus(chatGpt) ?? <FieldDescription>Opens in your browser.</FieldDescription>}
              </Field>
            )}
          </>
        )}

        {step === "fish" && (
          <>
            <p>Liner Notes reads each story aloud in a Fish Audio voice.</p>
            {/* A checklist: finished items change in place, so the next one never moves. */}
            <ol className="grid list-decimal gap-5 ps-5 marker:font-bold">
              <li>
                Open <ExternalLink url={FISH_API_KEYS_URL}>Fish Audio API keys</ExternalLink> and create a key.
              </li>
              <li>
                {settings.hasFishApiKey && !editingFishKey ? (
                  <div className="space-y-2">
                    <span>Paste the key here:</span>
                    <div className="flex flex-wrap items-center gap-3">
                      <Button variant="outline" size="sm" onClick={() => setEditingFishKey(true)}>
                        Change
                      </Button>
                      <Done>Key saved</Done>
                    </div>
                  </div>
                ) : (
                  <Field className="gap-2">
                    <FieldLabel htmlFor="fish-key" className="text-[length:inherit] leading-[inherit] font-normal">
                      Paste the key here:
                    </FieldLabel>
                    <div className="flex gap-2">
                      <Input
                        id="fish-key"
                        type="password"
                        value={fishKey}
                        onChange={(e) => setFishKey(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") void handleSaveFishKey();
                        }}
                        placeholder="API key"
                        aria-invalid={fishError ? true : undefined}
                      />
                      <Button disabled={!fishKey.trim()} onClick={() => void handleSaveFishKey()}>
                        Save
                      </Button>
                    </div>
                    {fishError && <FieldError>{fishError}</FieldError>}
                  </Field>
                )}
              </li>
              <li className="space-y-2">
                <span>Check the voice:</span>
                <div className="flex flex-wrap items-center gap-3">
                  {testVoiceButton}
                  {fishVoiceOk && !fishPlayback && <Done>Voice works</Done>}
                </div>
                {settings.hasFishApiKey && !editingFishKey && fishError && <FieldError>{fishError}</FieldError>}
              </li>
            </ol>
          </>
        )}

        {step === "spotifyAccess" && (
          <>
            <p>
              Liner Notes needs control of Spotify to follow what’s playing and lower the music during a
              story.
            </p>
            {access === "notRunning" || access === "undecided" ? (
              <Field className="gap-2">
                <div>
                  <Button disabled={Boolean(asking)} onClick={() => void handleAllowAccess()}>
                    {asking === "opening"
                      ? "Opening Spotify…"
                      : asking === "asking"
                        ? "Waiting for your answer…"
                        : "Allow access"}
                  </Button>
                </div>
                {accessError ? (
                  <FieldError>{accessError}</FieldError>
                ) : (
                  <FieldDescription>
                    {access === "notRunning"
                      ? "Spotify opens, then choose Allow in the macOS prompt."
                      : "Choose Allow in the macOS prompt."}
                  </FieldDescription>
                )}
              </Field>
            ) : access === "allowed" ? (
              <Done>Allowed</Done>
            ) : access === "denied" ? (
              <Alert variant="warning">
                <Icon name="triangle-alert" />
                <AlertDescription className="grid gap-3">
                  <span>
                    Access is turned off. Turn on <strong>Spotify</strong> under <strong>Liner Notes</strong> in
                    System Settings.
                  </span>
                  <div>
                    <Button variant="outline" size="sm" onClick={() => void openAutomationSettings()}>
                      Open System Settings
                    </Button>
                  </div>
                </AlertDescription>
              </Alert>
            ) : null}
          </>
        )}

        {step === "spotify" && (
          <>
            <p>Liner Notes uses your Spotify queue to have each story ready before its song.</p>
            {!spotifyDone ? (
              <>
                <p>You’ll need Spotify Premium and a developer app (about 3 min):</p>
                <ol className="grid list-decimal gap-5 ps-5 marker:font-bold">
                <li>
                  Open <ExternalLink url={SPOTIFY_DASHBOARD_URL}>Spotify Developer Dashboard</ExternalLink> and
                  click <strong>Create app</strong>. Any name and description will do.
                </li>
                <li className="space-y-2">
                  <span>
                    Paste this into <strong>Redirect URIs</strong>, tick <strong>Web API</strong>, then{" "}
                    <strong>Save</strong>:
                  </span>
                  <InputGroup>
                    <InputGroupInput
                      readOnly
                      value={SPOTIFY_REDIRECT_URI}
                      aria-label="Redirect URI"
                      className="font-mono text-sm"
                    />
                    <InputGroupAddon align="inline-end">
                      <InputGroupButton
                        size="icon-xs"
                        onClick={() => void handleCopyRedirect()}
                        aria-label={copiedRedirect ? "Copied Redirect URI" : "Copy Redirect URI"}
                      >
                        <Icon name={copiedRedirect ? "check" : "copy"} />
                      </InputGroupButton>
                    </InputGroupAddon>
                  </InputGroup>
                </li>
                <li>
                  <Field className="gap-2">
                    <FieldLabel htmlFor="spotify-client-id" className="text-[length:inherit] leading-[inherit] font-normal">
                      Copy your Client ID from the app’s Settings and paste it here:
                    </FieldLabel>
                    <div className="flex gap-2">
                      <Input
                        id="spotify-client-id"
                        value={spotifyClientId}
                        onChange={(e) => setSpotifyClientId(e.target.value)}
                        placeholder="Client ID"
                        aria-invalid={spotify.error ? true : undefined}
                      />
                      <Button
                        disabled={!spotifyClientId.trim() || spotify.phase === "opening"}
                        onClick={() => void spotify.start(() => startSpotifyQueueOAuth(spotifyClientId.trim()))}
                      >
                        {spotify.phase === "opening"
                          ? "Opening…"
                          : spotify.phase === "waiting"
                            ? "Waiting…"
                            : "Connect"}
                      </Button>
                    </div>
                    {/* Right under the button: further down it would be out of view. */}
                    {renderSignInStatus(spotify) ?? <FieldDescription>Opens in your browser.</FieldDescription>}
                  </Field>
                </li>
              </ol>
              </>
            ) : (
              <div className="grid gap-3">
                <Done>Connected</Done>
                <div className="flex flex-col items-start gap-2">
                  {queueTest?.busy ? (
                    <span className="text-sm text-muted-foreground">Reading your queue…</span>
                  ) : waitingForPlay ? (
                    <span className="text-sm text-muted-foreground">
                      Play a song in Spotify to check what’s up next.
                    </span>
                  ) : queueTest?.upcoming ? (
                    <span className="min-w-0 text-sm">
                      {queueTest.upcoming[0]
                        ? `Up next: ${cleanDisplayMeta(queueTest.upcoming[0].name)} · ${queueTest.upcoming[0].artist}`
                        : "Works. Your queue is empty right now."}
                    </span>
                  ) : null}
                  {queueTest && !queueTest.busy && !waitingForPlay && (
                    <Button variant="outline" size="sm" onClick={() => void handleTestQueue()}>
                      Test again
                    </Button>
                  )}
                </div>
                {queueTest && !queueTest.busy && errorAlert(queueTest.error)}
              </div>
            )}
          </>
        )}

        {step === "done" &&
          (spotifyDone ? (
            <>
              <p>When a song you’ve queued starts, the music dips and Liner Notes reads its story.</p>
              <p>
                Songs you didn’t queue still get a story on the card — press <strong>Hear</strong> to listen.
              </p>
            </>
          ) : (
            <>
              <p>
                Each song gets a story on the card — press <strong>Hear</strong> to listen. Songs that already have
                one are read as they start.
              </p>
              <p>
                To have every queued song read as it starts, connect your Spotify queue later in{" "}
                <strong>Settings</strong>.
              </p>
            </>
          ))}
      </CardContent>
      </ScrollArea>

      <CardFooter className="justify-between gap-3">
        {step !== "demo" ? (
          <Button variant="ghost" onClick={goBack}>
            <Icon name="arrow-left" />
            Back
          </Button>
        ) : (
          <span />
        )}
        {step === "demo" ? (
          <Button onClick={goNext}>Set up</Button>
        ) : step === "done" ? (
          <Button onClick={onClose}>Start listening</Button>
        ) : step === "spotify" && !spotifyDone ? (
          <Button variant="outline" onClick={goNext}>
            Later
          </Button>
        ) : (
          <Button variant={stepDone ? "default" : "outline"} disabled={!stepDone} onClick={goNext}>
            Next
          </Button>
        )}
      </CardFooter>
    </section>
  );
}
