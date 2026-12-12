import React, { useEffect, useId, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { CardAction, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import {
  Field,
  FieldContent,
  FieldDescription,
  FieldError,
  FieldGroup,
  FieldLabel,
  FieldLegend,
  FieldSet,
  FieldTitle,
} from "@/components/ui/field";
import { Icon } from "@/components/ui/icon";
import { Input } from "@/components/ui/input";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from "@/components/ui/input-group";
import { Separator } from "@/components/ui/separator";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Slider } from "@/components/ui/slider";
import type { AppSettings, StoryLanguage } from "../../../shared/types";
import {
  disconnectSpotifyQueue,
  openExternalUrl,
  signOutChatGpt,
  startChatGptOAuth,
  startSpotifyQueueOAuth,
  testFishVoice,
  testSpotifyQueue,
  updateSettings,
} from "../api";
import { cleanDisplayMeta } from "../format";
import { FISH_API_KEYS_URL, SPOTIFY_DASHBOARD_URL, SPOTIFY_REDIRECT_URI } from "../links";

type Connection = "chatgpt" | "fish" | "spotify";
interface Status {
  on: Connection;
  text: string;
  error?: boolean;
  /** A check passed: shown with the green check, like the setup steps. */
  ok?: boolean;
}

interface SettingsModalProps {
  settings: AppSettings;
  onClose: () => void;
}

/** A connected service: the same green check the setup steps use. */
function connected(text: string) {
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      <Icon name="circle-check" className="shrink-0 text-green" />
      <span className="truncate">{text}</span>
    </span>
  );
}

const STORY_LANGUAGES: Array<{ value: StoryLanguage; label: string }> = [
  { value: "en", label: "English" },
  { value: "zh", label: "中文" },
];

export function SettingsModal({
  settings,
  onClose,
}: SettingsModalProps) {
  const [spotifyExpanded, setSpotifyExpanded] = useState(false);
  const [spotifyClientId, setSpotifyClientId] = useState(
    settings.spotifyClientId ?? ""
  );
  const [copiedRedirect, setCopiedRedirect] = useState(false);
  const [fishKey, setFishKey] = useState("");
  // Each message sits under the connection it is about, as the library's Field does.
  const [status, setStatus] = useState<Status | null>(null);
  const ids = useId();

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const duckPct = Math.round(settings.duckingRatio * 100);

  // Check a new connection on the spot, as onboarding does: a key that saves but
  // can't speak should say so now, not when the first story fails.
  const checkFish = async () => {
    setStatus({ on: "fish", text: "Testing the voice…" });
    try {
      await testFishVoice();
      setStatus({ on: "fish", text: "Fish Audio works.", ok: true });
    } catch (err) {
      setStatus({ on: "fish", text: err instanceof Error ? err.message : String(err), error: true });
    }
  };

  const spotifyWasConnected = useRef(settings.spotifyQueueConnected);
  useEffect(() => {
    const justConnected = settings.spotifyQueueConnected && !spotifyWasConnected.current;
    spotifyWasConnected.current = settings.spotifyQueueConnected;
    if (!justConnected) return;
    setSpotifyExpanded(false);
    setStatus({ on: "spotify", text: "Reading your queue…" });
    testSpotifyQueue()
      .then(({ playing, upcoming }) =>
        setStatus({
          on: "spotify",
          text: !playing
            ? "Spotify connected. Play a song to check what’s up next."
            : upcoming[0]
              ? `Spotify works. Up next: ${cleanDisplayMeta(upcoming[0].name)} · ${upcoming[0].artist}`
              : "Spotify works. Your queue is empty right now.",
          ok: true,
        })
      )
      .catch((err) => setStatus({ on: "spotify", text: err instanceof Error ? err.message : String(err), error: true }));
  }, [settings.spotifyQueueConnected]);

  const handleChatGptLogin = async () => {
    setStatus({ on: "chatgpt", text: "Opening browser…" });
    try {
      await startChatGptOAuth();
    } catch {
      setStatus({ on: "chatgpt", text: "Couldn’t start ChatGPT sign-in. Try again.", error: true });
      return;
    }
    setTimeout(() => setStatus(null), 2000);
  };

  const handleSpotifyConnect = async () => {
    if (!spotifyClientId.trim()) return;
    setStatus({ on: "spotify", text: "Opening browser…" });
    try {
      await startSpotifyQueueOAuth(spotifyClientId.trim());
    } catch {
      setStatus({ on: "spotify", text: "Couldn’t connect Spotify. Check your Client ID.", error: true });
      return;
    }
    setTimeout(() => setStatus(null), 2000);
  };

  const handleSaveFishKey = async () => {
    const key = fishKey.trim();
    if (!key) return;
    try {
      await updateSettings({ fishApiKey: key });
      setFishKey("");
    } catch {
      setStatus({ on: "fish", text: "Couldn’t save the Fish Audio key. Try again.", error: true });
      return;
    }
    await checkFish();
  };

  const handleCopyRedirect = async () => {
    try {
      await navigator.clipboard.writeText(SPOTIFY_REDIRECT_URI);
      setCopiedRedirect(true);
      setTimeout(() => setCopiedRedirect(false), 1600);
    } catch {
      // Ignore clipboard failures
    }
  };

  const statusFor = (on: Connection) =>
    status?.on === on ? (
      status.error ? (
        <FieldError>{status.text}</FieldError>
      ) : status.ok ? (
        <FieldDescription role="status" className="flex items-start gap-1.5 font-bold text-green">
          <Icon name="circle-check" className="mt-0.5 shrink-0" />
          {status.text}
        </FieldDescription>
      ) : (
        <FieldDescription role="status">{status.text}</FieldDescription>
      )
    ) : null;

  return (
    <section role="dialog" aria-labelledby={`${ids}-title`} className="flex min-h-0 flex-1 flex-col gap-6">
      <CardHeader>
        <CardTitle>
          <h2 id={`${ids}-title`}>Settings</h2>
        </CardTitle>
        <CardAction>
          <Button variant="ghost" size="icon" onClick={onClose} aria-label="Close settings">
            <Icon name="x" />
          </Button>
        </CardAction>
      </CardHeader>

      <ScrollArea className="min-h-0 flex-1">
      <CardContent className="pb-1">
        <FieldGroup>
          {/* Sound: the one thing you come back to adjust */}
          <FieldSet>
            <FieldLegend>Sound</FieldLegend>
            <Field>
              <div className="flex items-baseline justify-between gap-3">
                <FieldLabel id={`${ids}-duck`}>Music volume during stories</FieldLabel>
                <span className="ll-num text-sm text-muted-foreground">
                  {duckPct >= 100 ? "Full" : `${duckPct}%`}
                </span>
              </div>
              <Slider
                aria-labelledby={`${ids}-duck`}
                min={0.2}
                max={1.0}
                step={0.05}
                value={[settings.duckingRatio]}
                onValueChange={([v]) => void updateSettings({ duckingRatio: v })}
              />
            </Field>
            <Field orientation="horizontal">
              <FieldContent>
                <FieldTitle>Story language</FieldTitle>
                <FieldDescription>Stories, the voice and answers</FieldDescription>
              </FieldContent>
              <div role="group" aria-label="Story language" className="flex gap-1.5">
                {STORY_LANGUAGES.map(({ value, label }) => (
                  <Button
                    key={value}
                    size="sm"
                    variant={settings.storyLanguage === value ? "default" : "outline"}
                    aria-pressed={settings.storyLanguage === value}
                    onClick={() => void updateSettings({ storyLanguage: value })}
                  >
                    {label}
                  </Button>
                ))}
              </div>
            </Field>
          </FieldSet>

          <Separator variant="dashed" />

          {/* Connections: set once, in the same order as onboarding (least setup effort first):
              ChatGPT writes the story, Fish reads it, Spotify readies it before the song. */}
          <FieldSet>
            <FieldLegend>Connections</FieldLegend>
            <FieldGroup className="gap-5">
              <Field orientation="horizontal">
                <FieldContent>
                  <FieldTitle>ChatGPT</FieldTitle>
                  <FieldDescription>
                    {settings.chatGptSignedIn
                      ? connected(settings.chatGptEmail ?? "Signed in")
                      : "Finds each song’s story"}
                  </FieldDescription>
                  {statusFor("chatgpt")}
                </FieldContent>
                {settings.chatGptSignedIn ? (
                  <Button variant="outline" size="sm" onClick={() => void signOutChatGpt()}>
                    Sign out
                  </Button>
                ) : (
                  <Button variant="outline" size="sm" onClick={() => void handleChatGptLogin()}>
                    Sign in
                    <Icon name="external-link" />
                  </Button>
                )}
              </Field>

              <Field orientation="horizontal">
                <FieldContent>
                  <FieldTitle>Fish Audio</FieldTitle>
                  <FieldDescription>
                    {settings.hasFishApiKey ? connected("Connected") : "The voice that reads each story"}
                  </FieldDescription>
                  {settings.hasFishApiKey && statusFor("fish")}
                </FieldContent>
                {settings.hasFishApiKey ? (
                  <Button variant="outline" size="sm" onClick={() => void updateSettings({ fishApiKey: null })}>
                    Remove
                  </Button>
                ) : (
                  <Button variant="outline" size="sm" onClick={() => void openExternalUrl(FISH_API_KEYS_URL)}>
                    Get key
                    <Icon name="external-link" />
                  </Button>
                )}
              </Field>
              {!settings.hasFishApiKey && (
                <Field>
                  <FieldLabel htmlFor={`${ids}-fish`}>API key</FieldLabel>
                  <div className="flex gap-2">
                    <Input
                      id={`${ids}-fish`}
                      type="password"
                      value={fishKey}
                      onChange={(e) => setFishKey(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") void handleSaveFishKey();
                      }}
                      aria-invalid={status?.on === "fish" && status.error ? true : undefined}
                    />
                    <Button variant="outline" disabled={!fishKey.trim()} onClick={() => void handleSaveFishKey()}>
                      Save
                    </Button>
                  </div>
                  {statusFor("fish")}
                </Field>
              )}

              <Field orientation="horizontal">
                <FieldContent>
                  <FieldTitle>Spotify</FieldTitle>
                  <FieldDescription>
                    {settings.spotifyQueueConnected ? connected("Connected") : "Has each story ready before the song"}
                  </FieldDescription>
                  {!spotifyExpanded && statusFor("spotify")}
                </FieldContent>
                {settings.spotifyQueueConnected ? (
                  <Button variant="outline" size="sm" onClick={() => void disconnectSpotifyQueue()}>
                    Disconnect
                  </Button>
                ) : (
                  <Button variant="outline" size="sm" onClick={() => setSpotifyExpanded((v) => !v)}>
                    {spotifyExpanded ? "Cancel" : "Connect"}
                  </Button>
                )}
              </Field>

              {spotifyExpanded && !settings.spotifyQueueConnected && (
                <ol className="grid list-decimal gap-4 ps-5 marker:font-bold">
                  <li>
                    Open{" "}
                    <a
                      href={SPOTIFY_DASHBOARD_URL}
                      className="text-link underline underline-offset-2 hover:text-link-hover"
                      onClick={(e) => {
                        e.preventDefault();
                        void openExternalUrl(SPOTIFY_DASHBOARD_URL);
                      }}
                    >
                      Spotify Developer Dashboard ↗
                    </a>{" "}
                    and click <strong>Create app</strong>. Any name and description will do.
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
                      <FieldLabel htmlFor={`${ids}-client`} className="text-[length:inherit] leading-[inherit] font-normal">
                        Copy your Client ID from the app’s Settings and paste it here:
                      </FieldLabel>
                      <div className="flex gap-2">
                        <Input
                          id={`${ids}-client`}
                          value={spotifyClientId}
                          onChange={(e) => setSpotifyClientId(e.target.value)}
                          placeholder="Client ID"
                          aria-invalid={status?.on === "spotify" && status.error ? true : undefined}
                        />
                        <Button
                          variant="outline"
                          disabled={!spotifyClientId.trim()}
                          onClick={() => void handleSpotifyConnect()}
                        >
                          Connect
                          <Icon name="external-link" />
                        </Button>
                      </div>
                      {statusFor("spotify")}
                    </Field>
                  </li>
                </ol>
              )}
            </FieldGroup>
          </FieldSet>
        </FieldGroup>
      </CardContent>
      </ScrollArea>
    </section>
  );
}
