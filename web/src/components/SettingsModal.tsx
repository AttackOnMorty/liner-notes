import React, { useEffect, useRef, useState } from "react";
import { Check, Copy, Square, Volume2, X } from "lucide-react";
import type { AppSettings, VoiceId } from "../../../shared/types";
import { VOICE_PRESETS } from "../../../shared/types";
import {
  disconnectSpotifyQueue,
  openExternalUrl,
  previewVoice,
  signOutChatGpt,
  startChatGptOAuth,
  startSpotifyQueueOAuth,
  updateSettings,
} from "../api";

interface SettingsModalProps {
  settings: AppSettings;
  initialOpenSpotifySetup?: boolean;
  onClose: () => void;
}

const SPOTIFY_REDIRECT_URI = "http://127.0.0.1:47821/oauth/spotify/callback";

export function SettingsModal({
  settings,
  initialOpenSpotifySetup = false,
  onClose,
}: SettingsModalProps) {
  const [spotifyExpanded, setSpotifyExpanded] = useState(
    initialOpenSpotifySetup && !settings.spotifyQueueConnected
  );
  const [spotifyClientId, setSpotifyClientId] = useState(
    settings.spotifyClientId ?? ""
  );
  const [copiedRedirect, setCopiedRedirect] = useState(false);
  const [fishKey, setFishKey] = useState("");
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [previewingVoice, setPreviewingVoice] = useState<VoiceId | null>(null);
  const previewAudioRef = useRef<HTMLAudioElement | null>(null);
  const previewSeqRef = useRef(0);

  const stopPreviewAudio = () => {
    previewSeqRef.current++;
    if (previewAudioRef.current) {
      previewAudioRef.current.pause();
      previewAudioRef.current.currentTime = 0;
      previewAudioRef.current = null;
    }
    setPreviewingVoice(null);
  };

  useEffect(() => {
    return () => {
      stopPreviewAudio();
    };
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const duckPct = Math.round(settings.duckingRatio * 100);

  const handlePreview = async () => {
    const voiceId = settings.voiceId;
    stopPreviewAudio();
    const mySeq = ++previewSeqRef.current;
    setPreviewingVoice(voiceId);
    setStatusMsg(null);

    try {
      const { audioUrl } = await previewVoice(voiceId, settings.voiceSpeed);
      if (mySeq !== previewSeqRef.current) return;
      const audio = new Audio(audioUrl);
      previewAudioRef.current = audio;
      const done = () => {
        if (previewAudioRef.current === audio) {
          previewAudioRef.current = null;
          setPreviewingVoice(null);
        }
      };
      audio.onended = done;
      audio.onerror = done;
      await audio.play();
    } catch {
      if (mySeq === previewSeqRef.current) {
        setPreviewingVoice(null);
        setStatusMsg(
          settings.hasFishApiKey
            ? "Couldn’t play the preview right now."
            : "Connect Fish Audio to hear the voice."
        );
        setTimeout(() => setStatusMsg(null), 2400);
      }
    }
  };

  const handleChatGptLogin = async () => {
    setStatusMsg("Opening browser…");
    try {
      const { authUrl, openedExternally } = await startChatGptOAuth();
      if (!openedExternally && authUrl) {
        window.open(authUrl, "_blank", "noopener,noreferrer");
      }
    } catch {
      setStatusMsg("Couldn’t start ChatGPT sign-in. Try again.");
      return;
    }
    setTimeout(() => setStatusMsg(null), 2000);
  };

  const handleSpotifyConnect = async () => {
    if (!spotifyClientId.trim()) return;
    setStatusMsg("Opening browser…");
    try {
      const { authUrl, openedExternally } = await startSpotifyQueueOAuth(
        spotifyClientId.trim()
      );
      if (!openedExternally && authUrl) {
        window.open(authUrl, "_blank", "noopener,noreferrer");
      }
    } catch {
      setStatusMsg("Couldn’t connect Spotify. Check your Client ID.");
      return;
    }
    setTimeout(() => setStatusMsg(null), 2000);
  };

  const handleSaveFishKey = async () => {
    const key = fishKey.trim();
    if (!key) return;
    try {
      await updateSettings({ fishApiKey: key });
      setFishKey("");
    } catch {
      setStatusMsg("Couldn’t save the Fish Audio key. Try again.");
    }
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

  const voice = VOICE_PRESETS.find((v) => v.id === settings.voiceId) ?? VOICE_PRESETS[0];
  const previewing = previewingVoice === voice.id;

  return (
    <div className="ll-side-view ll-settings-page" role="dialog" aria-label="Settings">
      <div className="ll-settings-head">
        <h2 className="ll-page-title">Settings</h2>
        <button className="ll-icon-btn" onClick={onClose} aria-label="Close settings">
          <X size={14} />
        </button>
      </div>

      {/* Voice: what you come back to adjust */}
      <div className="settings-section">
        <div className="ll-section-label">Voice</div>
        <div className="settings-row">
          <div className="ll-settings-item">
            <strong>{voice.name}</strong>
            <span className="ll-hint">{voice.vibe}</span>
          </div>
          <button
            className="ll-seg-btn with-icon"
            onClick={() => (previewing ? stopPreviewAudio() : void handlePreview())}
          >
            {previewing ? <Square size={11} /> : <Volume2 size={13} />}
            {previewing ? "Stop" : "Preview"}
          </button>
        </div>
        <div className="settings-row">
          <span className="ll-settings-item">
            Music while speaking
            <span className="ll-settings-value">{duckPct >= 100 ? "Full" : `${duckPct}%`}</span>
          </span>
          <input
            type="range"
            className="ll-range"
            aria-label="Music volume while speaking"
            min={0.2}
            max={1.0}
            step={0.05}
            value={settings.duckingRatio}
            onChange={(e) => void updateSettings({ duckingRatio: Number(e.target.value) })}
          />
        </div>
      </div>

      {/* Connections: set once, in the same order as onboarding (least setup effort first):
          ChatGPT writes the story, Fish reads it, Spotify readies it before the song. */}
      <div className="settings-section">
        <div className="ll-section-label">Connections</div>

        <div className="settings-row">
          <div className="ll-settings-item">
            <strong>ChatGPT</strong>
            <span className="ll-hint">
              {settings.chatGptSignedIn
                ? `✓ ${settings.chatGptEmail ?? "Signed in"}`
                : "Finds each song’s story"}
            </span>
          </div>
          {settings.chatGptSignedIn ? (
            <button className="ll-seg-btn" onClick={() => void signOutChatGpt()}>
              Sign out
            </button>
          ) : (
            <button className="ll-listen-btn small" onClick={() => void handleChatGptLogin()}>
              Sign in
            </button>
          )}
        </div>

        <div className="settings-row">
          <div className="ll-settings-item">
            <strong>Fish Audio</strong>
            <span className="ll-hint">
              {settings.hasFishApiKey ? "✓ Connected" : "The voice that reads each story"}
            </span>
          </div>
          {settings.hasFishApiKey ? (
            <button className="ll-seg-btn" onClick={() => void updateSettings({ fishApiKey: null })}>
              Remove
            </button>
          ) : (
            <button
              className="ll-seg-btn"
              onClick={() => void openExternalUrl("https://fish.audio/app/api-keys/")}
            >
              Get key
            </button>
          )}
        </div>
        {!settings.hasFishApiKey && (
          <div className="ll-settings-form">
            <input
              className="ll-ask-input small"
              type="password"
              value={fishKey}
              onChange={(e) => setFishKey(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") void handleSaveFishKey();
              }}
              placeholder="Paste Fish Audio API key"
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
        )}

        <div className="settings-row">
          <div className="ll-settings-item">
            <strong>Spotify</strong>
            <span className="ll-hint">
              {settings.spotifyQueueConnected ? "✓ Connected" : "Readies each story ahead"}
            </span>
          </div>
          {settings.spotifyQueueConnected ? (
            <button className="ll-seg-btn" onClick={() => void disconnectSpotifyQueue()}>
              Disconnect
            </button>
          ) : (
            <button className="ll-seg-btn" onClick={() => setSpotifyExpanded((v) => !v)}>
              {spotifyExpanded ? "Cancel" : "Connect"}
            </button>
          )}
        </div>

        {spotifyExpanded && !settings.spotifyQueueConnected && (
          <div className="ll-guide-box">
            <div>
              <strong>1.</strong> Open{" "}
              <a
                href="https://developer.spotify.com/dashboard"
                className="ll-source-link wide"
                onClick={(e) => {
                  e.preventDefault();
                  void openExternalUrl("https://developer.spotify.com/dashboard");
                }}
              >
                Spotify Developer Dashboard ↗
              </a>{" "}
              and click <strong>Create app</strong> (select <em>Web API</em>).
            </div>

            <div>
              <strong>2.</strong> Add this Redirect URI and save:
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
              <strong>3.</strong> Copy your <strong>Client ID</strong> from the app’s Settings and
              paste below:
              <div className="ll-settings-form">
                <input
                  className="ll-ask-input small"
                  value={spotifyClientId}
                  onChange={(e) => setSpotifyClientId(e.target.value)}
                  placeholder="Paste Spotify Client ID"
                />
                <button
                  className="ll-listen-btn small"
                  disabled={!spotifyClientId.trim()}
                  onClick={() => void handleSpotifyConnect()}
                >
                  Authorize
                </button>
              </div>
            </div>
          </div>
        )}
      </div>

      {statusMsg && <div className="ll-hint ll-settings-status">{statusMsg}</div>}
    </div>
  );
}
