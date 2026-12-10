import React, {
  Suspense,
  lazy,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  ArrowLeft,
  AudioLines,
  MessageSquare,
  RefreshCw,
  Settings,
  Square,
} from "lucide-react";
import type { RadioSnapshot, SentenceTiming } from "../../shared/types";
import {
  askDj,
  fetchSnapshot,
  listenCurrentNote,
  openExternalUrl,
  refreshCurrentTrack,
  setWindowAlwaysOnTop,
  startChatGptOAuth,
  stopListening,
  subscribeRadioEvents,
} from "./api";

const loadSettingsModal = () =>
  import("./components/SettingsModal").then((m) => ({ default: m.SettingsModal }));
const SettingsModal = lazy(loadSettingsModal);

const PINNED_SVG = (
  <svg
    className="ll-pin-svg"
    viewBox="0 0 32 32"
    width="28"
    height="28"
    aria-hidden="true"
  >
    <ellipse cx="18.5" cy="24.5" rx="6.5" ry="2.2" className="ll-pin-shadow" />
    <path
      d="M16 17.5 L16 24.2"
      className="ll-pin-needle"
      strokeWidth="2.1"
      strokeLinecap="round"
    />
    <ellipse cx="16" cy="15.8" rx="6.6" ry="2.6" className="ll-pin-body" />
    <path
      d="M12.4 10.5 L12.8 15.2 Q16 16.5 19.2 15.2 L19.6 10.5 Z"
      className="ll-pin-body"
    />
    <ellipse cx="16" cy="9.2" rx="7.8" ry="4.4" className="ll-pin-cap" />
    <ellipse cx="13.2" cy="8" rx="2.3" ry="1.1" className="ll-pin-glint" />
  </svg>
);

const UNPINNED_SVG = (
  <svg
    className="ll-pin-svg"
    viewBox="0 0 32 32"
    width="28"
    height="28"
    aria-hidden="true"
  >
    <circle cx="16" cy="23.5" r="2.1" className="ll-pin-hole" />
    <ellipse cx="16" cy="9.2" rx="7.2" ry="4" className="ll-pin-ghost" />
    <path d="M16 13.5 L16 20.5" className="ll-pin-ghost" />
  </svg>
);

interface SentenceSlice {
  start: number;
  end: number;
  text: string;
}

const ABBREV_END_RE = /\b(?:Mr|Mrs|Ms|Dr|St|Jr|Sr|Vol|No|ft|feat|vs)\.$/i;

function splitScriptIntoSentences(script: string): SentenceSlice[] {
  const slices: SentenceSlice[] = [];
  let start = 0;
  const re = /[.!?]["”’)\]]*(?=\s+|$)|\n+/g;
  let match: RegExpExecArray | null;

  while ((match = re.exec(script)) !== null) {
    const end = match.index + match[0].length;
    const candidate = script.slice(start, end);
    if (match[0].startsWith(".") && ABBREV_END_RE.test(candidate.trim())) {
      continue;
    }
    let sliceEnd = end;
    while (sliceEnd < script.length && script[sliceEnd] === " ") {
      sliceEnd++;
    }
    if (sliceEnd > start) {
      slices.push({ start, end: sliceEnd, text: script.slice(start, sliceEnd) });
      start = sliceEnd;
    }
  }

  if (start < script.length) {
    slices.push({ start, end: script.length, text: script.slice(start) });
  }
  return slices.length > 0 ? slices : [{ start: 0, end: script.length, text: script }];
}

interface TimedClauseSlice extends SentenceSlice {
  startSec: number;
  endSec: number;
}

function splitSentenceIntoClauses(sentence: SentenceSlice): SentenceSlice[] {
  const trimmed = sentence.text.trim();
  // Keep short/medium sentences intact as one smooth beat
  if (trimmed.length < 52) return [sentence];

  const breaks: number[] = [];
  const clauseRe = /(?:,\s+|;\s+|:\s+|\s+—\s+|—\s*|\s+–\s+)/g;
  let m: RegExpExecArray | null;
  while ((m = clauseRe.exec(sentence.text)) !== null) {
    breaks.push(m.index + m[0].length);
  }
  if (breaks.length === 0) return [sentence];

  const pieces: SentenceSlice[] = [];
  let cursor = 0;
  for (const brk of breaks) {
    const leftLen = sentence.text.slice(cursor, brk).trim().length;
    const rightLen = sentence.text.slice(brk).trim().length;
    // Only split when both halves carry a real semantic phrase (~18+ chars)
    if (leftLen >= 18 && rightLen >= 18) {
      pieces.push({
        start: sentence.start + cursor,
        end: sentence.start + brk,
        text: sentence.text.slice(cursor, brk),
      });
      cursor = brk;
    }
  }

  if (cursor < sentence.text.length) {
    pieces.push({
      start: sentence.start + cursor,
      end: sentence.end,
      text: sentence.text.slice(cursor),
    });
  }
  return pieces.length > 0 ? pieces : [sentence];
}

function buildTimedClauseSlices(
  sentences: SentenceSlice[],
  exactTimings?: SentenceTiming[],
  totalDurationSec?: number
): TimedClauseSlice[] {
  const pauseSec = 0.14;
  let sentenceWindows: SentenceTiming[];

  if (exactTimings && exactTimings.length === sentences.length) {
    sentenceWindows = exactTimings;
  } else {
    const weights = sentences.map((s) => Math.max(8, s.text.trim().length));
    const totalWeight = weights.reduce((a, b) => a + b, 0);
    const estTotal =
      totalDurationSec && totalDurationSec > 0.5
        ? totalDurationSec
        : Math.max(3, totalWeight / 13.5);
    const speechBudget = Math.max(0.8, estTotal - pauseSec * Math.max(0, sentences.length - 1));

    let cursor = 0;
    sentenceWindows = sentences.map((_, i) => {
      const dur = (weights[i] / totalWeight) * speechBudget;
      const win = { startSec: cursor, endSec: cursor + dur };
      cursor += dur + pauseSec;
      return win;
    });
  }

  const out: TimedClauseSlice[] = [];
  sentences.forEach((sent, idx) => {
    const win = sentenceWindows[idx];
    const clauses = splitSentenceIntoClauses(sent);
    if (clauses.length === 1) {
      out.push({ ...sent, startSec: win.startSec, endSec: win.endSec });
      return;
    }
    const cWeights = clauses.map((c) => Math.max(8, c.text.trim().length));
    const cTotal = cWeights.reduce((a, b) => a + b, 0);
    const sentDur = Math.max(0.2, win.endSec - win.startSec);
    let cCursor = win.startSec;
    clauses.forEach((clause, cIdx) => {
      const cDur = (cWeights[cIdx] / cTotal) * sentDur;
      out.push({ ...clause, startSec: cCursor, endSec: cCursor + cDur });
      cCursor += cDur;
    });
  });

  return out;
}

function renderSliceWithHighlight(
  slice: SentenceSlice,
  hlStart: number,
  hlEnd: number
): React.ReactNode {
  if (hlStart < 0 || hlEnd <= slice.start || hlStart >= slice.end) {
    return slice.text;
  }
  const localStart = Math.max(0, hlStart - slice.start);
  const localEnd = Math.min(slice.text.length, hlEnd - slice.start);
  return (
    <>
      {slice.text.slice(0, localStart)}
      <span className="ll-hl">{slice.text.slice(localStart, localEnd)}</span>
      {slice.text.slice(localEnd)}
    </>
  );
}

function computeActiveClauseIdx(
  clauses: TimedClauseSlice[],
  elapsedSec: number
): number {
  let activeIdx = 0;
  for (let i = 0; i < clauses.length; i++) {
    if (elapsedSec >= clauses[i].startSec - 0.05) {
      activeIdx = i;
    } else {
      break;
    }
  }
  return activeIdx;
}

function formatClock(sec: number): string {
  const s = Math.max(0, Math.round(sec));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

interface SpeakingCountdownProps {
  durationSec: number | undefined;
  voiceBusy: boolean;
  isSpeaking: boolean;
  startedAtMs: number | undefined;
}

/**
 * Isolated leaf timer: wakes only on whole-second countdown boundaries instead of
 * polling the whole App tree every 80ms.
 */
const SpeakingCountdown = memo(function SpeakingCountdown({
  durationSec,
  voiceBusy,
  isSpeaking,
  startedAtMs,
}: SpeakingCountdownProps) {
  const computeCeilRemaining = () => {
    if (!durationSec) return 0;
    if (!voiceBusy || !isSpeaking || !startedAtMs) return Math.ceil(durationSec);
    const elapsedSec = Math.max(0, (Date.now() - startedAtMs) / 1000);
    return Math.ceil(Math.max(0, durationSec - elapsedSec));
  };

  const [shownSec, setShownSec] = useState<number>(computeCeilRemaining);

  // Layout effect: sync the shown second before paint, so a replay never flashes the last run's value.
  useLayoutEffect(() => {
    if (!durationSec || !voiceBusy || !isSpeaking || !startedAtMs) return;
    let timerId: number | undefined;
    const tick = () => {
      const now = Date.now();
      const elapsedSec = Math.max(0, (now - startedAtMs) / 1000);
      const remSec = Math.max(0, durationSec - elapsedSec);
      const sec = Math.ceil(remSec);
      setShownSec(sec);
      if (sec <= 0) return;
      const nextAtMs =
        now < startedAtMs
          ? startedAtMs + 5
          : startedAtMs + (durationSec - (sec - 1)) * 1000 + 5;
      timerId = window.setTimeout(tick, Math.max(16, nextAtMs - now));
    };
    tick();
    return () => {
      if (timerId !== undefined) window.clearTimeout(timerId);
    };
  }, [durationSec, voiceBusy, isSpeaking, startedAtMs]);

  if (!durationSec) return null;
  const label = voiceBusy
    ? formatClock(isSpeaking && startedAtMs ? shownSec : Math.ceil(durationSec))
    : formatClock(durationSec);
  return <span className="ll-note-play-time">{label}</span>;
});

interface SpotlightScriptProps {
  script: string;
  highlightPhrase: string | undefined;
  isSpeaking: boolean;
  startedAtMs: number | undefined;
  exactTimings: SentenceTiming[] | undefined;
  totalDurationSec: number | undefined;
}

/**
 * Memoizes sentence/clause parsing + highlight fragments once per note and schedules
 * exact clause-boundary timeouts instead of re-parsing the script every 80ms.
 */
const SpotlightScript = memo(function SpotlightScript({
  script,
  highlightPhrase,
  isSpeaking,
  startedAtMs,
  exactTimings,
  totalDurationSec,
}: SpotlightScriptProps) {
  const prepared = useMemo(() => {
    const hlStart = highlightPhrase ? script.indexOf(highlightPhrase) : -1;
    const hlEnd = hlStart >= 0 && highlightPhrase ? hlStart + highlightPhrase.length : -1;
    const staticNode =
      hlStart < 0 ? (
        script
      ) : (
        <>
          {script.slice(0, hlStart)}
          <span className="ll-hl">{script.slice(hlStart, hlEnd)}</span>
          {script.slice(hlEnd)}
        </>
      );
    const sentences = splitScriptIntoSentences(script);
    const clauses = buildTimedClauseSlices(sentences, exactTimings, totalDurationSec);
    const clauseNodes = clauses.map((slice) => renderSliceWithHighlight(slice, hlStart, hlEnd));
    return { staticNode, clauses, clauseNodes };
  }, [script, highlightPhrase, exactTimings, totalDurationSec]);

  const [activeIdx, setActiveIdx] = useState<number>(() => {
    if (!isSpeaking || !startedAtMs || prepared.clauses.length <= 1) return 0;
    return computeActiveClauseIdx(
      prepared.clauses,
      Math.max(0, (Date.now() - startedAtMs) / 1000)
    );
  });

  // Layout effect: pick the active clause before paint, so a replay never flashes the last run's clause.
  useLayoutEffect(() => {
    if (!isSpeaking || !startedAtMs || prepared.clauses.length <= 1) return;
    let timerId: number | undefined;
    const scheduleNext = () => {
      const now = Date.now();
      const elapsedSec = Math.max(0, (now - startedAtMs) / 1000);
      const idx = computeActiveClauseIdx(prepared.clauses, elapsedSec);
      setActiveIdx(idx);
      const nextClause = prepared.clauses[idx + 1];
      if (!nextClause) return;
      const nextAtMs = startedAtMs + (nextClause.startSec - 0.05) * 1000 + 5;
      timerId = window.setTimeout(scheduleNext, Math.max(16, nextAtMs - now));
    };
    scheduleNext();
    return () => {
      if (timerId !== undefined) window.clearTimeout(timerId);
    };
  }, [isSpeaking, startedAtMs, prepared.clauses]);

  if (!isSpeaking || !startedAtMs || prepared.clauses.length <= 1) {
    return <>{prepared.staticNode}</>;
  }

  return (
    <>
      {prepared.clauseNodes.map((node, idx) => (
        <span
          key={idx}
          className={`ll-sent ${idx === activeIdx ? "active" : "dimmed"}`}
        >
          {node}
        </span>
      ))}
    </>
  );
});

/**
 * Renders inline Markdown links `[label](https://...)` inside DJ chat replies
 * as clickable wavy-underlined links opened in the system browser.
 */
function renderRichText(text: string): React.ReactNode {
  const regex = /\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g;
  const nodes: React.ReactNode[] = [];
  let lastIndex = 0;
  let match: RegExpExecArray | null;

  while ((match = regex.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(text.slice(lastIndex, match.index));
    }
    const label = match[1];
    const url = match[2];
    nodes.push(
      <a
        key={`${match.index}-${url}`}
        href={url}
        className="ll-inline-link"
        onClick={(e) => {
          e.preventDefault();
          void openExternalUrl(url);
        }}
      >
        {label} ↗
      </a>
    );
    lastIndex = match.index + match[0].length;
  }

  if (lastIndex < text.length) {
    nodes.push(text.slice(lastIndex));
  }
  return nodes;
}

/**
 * Removes parenthetical citations like ` ([site](url))` from a reply whose
 * sources are already listed under it, so the prose reads cleanly.
 */
function stripCitationParens(text: string): string {
  return text.replace(
    /\s*\((?:\s*\[[^\]]+\]\(https?:\/\/[^)\s]+\)[\s,;]*)+\)/g,
    ""
  );
}

const KNOWN_SOURCE_NAMES: Record<string, string> = {
  "pitchfork.com": "Pitchfork",
  "billboard.com": "Billboard",
  "rollingstone.com": "Rolling Stone",
  "allmusic.com": "AllMusic",
  "npr.org": "NPR",
  "theguardian.com": "The Guardian",
  "nytimes.com": "NY Times",
  "bbc.co.uk": "BBC",
  "bbc.com": "BBC",
  "nme.com": "NME",
  "stereogum.com": "Stereogum",
  "consequence.net": "Consequence",
  "genius.com": "Genius",
  "songfacts.com": "Songfacts",
  "discogs.com": "Discogs",
  "en.wikipedia.org": "Wikipedia",
  "wikipedia.org": "Wikipedia",
  "youtube.com": "YouTube",
  "youtu.be": "YouTube",
  "allaboutjazz.com": "All About Jazz",
  "guitarplayer.com": "Guitar Player",
  "soundonsound.com": "Sound On Sound",
  "tapeop.com": "Tape Op",
  "american-songwriter.com": "American Songwriter",
  "americansongwriter.com": "American Songwriter",
  "uproxx.com": "Uproxx",
  "variety.com": "Variety",
  "vulture.com": "Vulture",
};

function formatShortSourceLabel(rawLabel: string, url?: string): string {
  const cleaned = rawLabel
    .split(/\s*[—–|:]\s*/)[0]
    .replace(/\s*\([^)]*\)\s*$/g, "")
    .trim();

  if (cleaned && cleaned.length <= 22) {
    return cleaned;
  }

  if (url) {
    try {
      const host = new URL(url).hostname.replace(/^www\./i, "").toLowerCase();
      if (KNOWN_SOURCE_NAMES[host]) return KNOWN_SOURCE_NAMES[host];
      const parts = host.split(".");
      const root = parts.length >= 2 ? parts.slice(-2).join(".") : host;
      if (KNOWN_SOURCE_NAMES[root]) return KNOWN_SOURCE_NAMES[root];
      return host;
    } catch {
      // Fall through to cleaned label
    }
  }

  return cleaned || rawLabel.trim();
}

function cleanDisplayMeta(raw: string): string {
  return (
    raw
      .replace(
        /\s*[-–—]\s*(\d{4}\s*)?(remaster(?:ed)?|mono|stereo|single\s+version|radio\s+edit|album\s+version|deluxe(?:\s+edition)?|legacy\s+edition|anniversary\s+edition|expanded\s+edition|bonus\s+track).*$/i,
        ""
      )
      .replace(
        /\s*[\(\[]\s*(\d{4}\s*)?(remaster(?:ed)?|deluxe(?:\s+edition)?|legacy\s+edition|anniversary\s+edition|expanded\s+edition|mono|stereo|radio\s+edit|single\s+version)[^\)\]]*[\)\]]/gi,
        ""
      )
      .replace(/\s{2,}/g, " ")
      .trim() || raw.trim()
  );
}

export function App() {
  const [snapshot, setSnapshot] = useState<RadioSnapshot | null>(null);
  const [daemonOnline, setDaemonOnline] = useState(true);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [openSpotifyInSettings, setOpenSpotifyInSettings] = useState(false);
  const [pinned, setPinned] = useState<boolean>(() => {
    try {
      const saved = window.localStorage.getItem("sideband:alwaysOnTop");
      return saved === null ? true : saved === "true";
    } catch {
      return true;
    }
  });
  const [cardSide, setCardSide] = useState<"front" | "back">("front");
  const [chatInput, setChatInput] = useState("");
  const [chatBusy, setChatBusy] = useState(false);
  const [chatError, setChatError] = useState<string | null>(null);
  const [pendingQuestion, setPendingQuestion] = useState<string | null>(null);
  const [signInBusy, setSignInBusy] = useState(false);
  const [signInError, setSignInError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [brokenCoverUrl, setBrokenCoverUrl] = useState<string | null>(null);
  // A note that arrives while the app is open soaks in once; flipping the card doesn't replay it.
  const [soakNoteId, setSoakNoteId] = useState<string | null>(null);
  const lastNoteIdRef = useRef<string | null>(null);

  // Fetch the Settings chunk right after first paint so opening Settings never shows an empty card.
  useEffect(() => {
    void loadSettingsModal();
  }, []);

  const chatInputRef = useRef<HTMLInputElement | null>(null);
  const chatThreadRef = useRef<HTMLDivElement | null>(null);

  const liveNoteId = snapshot?.currentNote?.id ?? null;
  useEffect(() => {
    if (!liveNoteId) return;
    if (lastNoteIdRef.current && lastNoteIdRef.current !== liveNoteId) setSoakNoteId(liveNoteId);
    lastNoteIdRef.current = liveNoteId;
  }, [liveNoteId]);

  useEffect(() => {
    try {
      window.localStorage.setItem("sideband:alwaysOnTop", String(pinned));
    } catch {
      // Ignore storage errors
    }
    void setWindowAlwaysOnTop(pinned);
  }, [pinned]);

  const loadSnapshotNow = useCallback(() => {
    void fetchSnapshot()
      .then((s) => {
        setSnapshot(s);
        setDaemonOnline(true);
      })
      .catch(() => setDaemonOnline(false));
  }, []);

  useEffect(() => {
    let receivedInitial = false;
    const fallbackTimer = window.setTimeout(() => {
      if (!receivedInitial) loadSnapshotNow();
    }, 250);
    const unsubscribe = subscribeRadioEvents(
      (next) => {
        receivedInitial = true;
        window.clearTimeout(fallbackTimer);
        setSnapshot(next);
        setDaemonOnline(true);
      },
      (connected) => setDaemonOnline(connected)
    );
    return () => {
      window.clearTimeout(fallbackTimer);
      unsubscribe();
    };
  }, [loadSnapshotNow]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        chatInputRef.current?.focus();
      } else if (e.key === "Escape" && cardSide === "back" && !settingsOpen) {
        setCardSide("front");
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [cardSide, settingsOpen]);

  const activeTrackId =
    snapshot?.researchProgress?.track.id ?? snapshot?.currentNote?.track.id ?? null;

  useEffect(() => {
    setCardSide("front");
    setPendingQuestion(null);
    setChatError(null);
  }, [activeTrackId]);

  useEffect(() => {
    if (chatThreadRef.current) {
      chatThreadRef.current.scrollTop = chatThreadRef.current.scrollHeight;
    }
  }, [snapshot?.chatMessages.length, cardSide, pendingQuestion]);

  const isSpeakingCurrentNote = Boolean(
    snapshot?.ducking.phase === "speaking" &&
      snapshot.ducking.speakingStartedAtMs &&
      snapshot.currentNote &&
      (!snapshot.ducking.speakingNoteId ||
        snapshot.ducking.speakingNoteId === snapshot.currentNote.id)
  );

  const closeSettings = useCallback(() => setSettingsOpen(false), []);

  const currentNoteForMemo = snapshot?.currentNote ?? null;
  const researchProgressForMemo = snapshot?.researchProgress ?? null;
  const chatMessagesForMemo = snapshot?.chatMessages;

  // Deduplicate and normalize source citations into crisp publication names
  const uniqueSources = useMemo(() => {
    if (!currentNoteForMemo || researchProgressForMemo) return [];
    const seen = new Set<string>();
    const out: Array<{ label: string; fullLabel: string; url?: string }> = [];
    for (const fact of currentNoteForMemo.verifiedFacts) {
      const label = formatShortSourceLabel(fact.sourceLabel, fact.sourceUrl);
      const key = label.toLowerCase();
      if (!label || seen.has(key)) continue;
      seen.add(key);
      out.push({ label, fullLabel: fact.sourceLabel, url: fact.sourceUrl });
      if (out.length >= 2) break;
    }
    return out;
  }, [currentNoteForMemo, researchProgressForMemo]);

  const qaTurnCount = useMemo(() => {
    if (!chatMessagesForMemo || chatMessagesForMemo.length === 0) return 0;
    let userCount = 0;
    for (const m of chatMessagesForMemo) {
      if (m.role === "user") userCount++;
    }
    return userCount || Math.ceil(chatMessagesForMemo.length / 2);
  }, [chatMessagesForMemo]);

  if (!snapshot) {
    return (
      <div className="ll-window">
        <div className="ll-drag-strip" data-tauri-drag-region />
        <div className="ll-stack-wrap">
          <div className="ll-paper-card ll-loading-card">
            <span className="ll-hint">
              {daemonOnline ? "Starting Liner Notes…" : "Couldn’t reach Liner Notes. Retrying…"}
            </span>
            {!daemonOnline && (
              <button className="ll-seg-btn" onClick={loadSnapshotNow}>
                Retry
              </button>
            )}
          </div>
        </div>
      </div>
    );
  }

  const {
    settings,
    spotify,
    currentNote,
    researchProgress,
    ducking,
    chatMessages,
  } = snapshot;
  const needsSetup =
    (settings.openaiAuthMode === "none" ||
      !settings.hasFishApiKey ||
      !settings.spotifyQueueConnected) &&
    !currentNote;
  const displayTrack = researchProgress?.track ?? currentNote?.track ?? null;

  // The voice owns the button while music ducks down and while it speaks; once it is
  // done and the music is only fading back up, the note can be played again.
  const voiceBusy = ducking.active && ducking.phase !== "restoring";

  const handlePrimaryListen = () => {
    if (voiceBusy) {
      void stopListening();
    } else if (currentNote) {
      void listenCurrentNote(currentNote.id);
    }
  };

  const handleRefresh = async () => {
    if (refreshing || researchProgress) return;
    setRefreshing(true);
    try {
      await refreshCurrentTrack();
    } finally {
      setRefreshing(false);
    }
  };

  const handleChatSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const q = chatInput.trim();
    if (!q || chatBusy) return;
    setChatInput("");
    setChatError(null);
    setPendingQuestion(q);
    setCardSide("back");
    setChatBusy(true);
    try {
      await askDj(q);
    } catch (err) {
      setChatInput(q);
      setChatError(
        err instanceof Error
          ? err.message
          : "Couldn’t send that question — try again in a moment."
      );
    } finally {
      setChatBusy(false);
      setPendingQuestion(null);
    }
  };

  const handleQuickChatGptSignIn = async () => {
    setSignInBusy(true);
    setSignInError(null);
    try {
      const { authUrl, openedExternally } = await startChatGptOAuth();
      if (!openedExternally && authUrl) {
        window.open(authUrl, "_blank", "noopener,noreferrer");
      }
    } catch {
      setSignInError("Couldn’t start ChatGPT sign-in. Try again.");
    } finally {
      setSignInBusy(false);
    }
  };

  const openSettings = (focusSpotify = false) => {
    setOpenSpotifyInSettings(focusSpotify);
    setSettingsOpen(true);
  };

  const renderSourcesRow = () => (
    <footer className="ll-card-footer">
      <div className="ll-sources">
        {researchProgress ? null : uniqueSources.length > 0 ? (
          uniqueSources.map((src, idx) => (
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
          ))
        ) : settings.openaiAuthMode === "none" ? (
          <button
            type="button"
            className="ll-source-action"
            onClick={() => void handleQuickChatGptSignIn()}
          >
            Sign in to unlock liner notes →
          </button>
        ) : null}
      </div>

      <button
        className="ll-pencil-icon"
        onClick={() => void handleRefresh()}
        disabled={Boolean(researchProgress) || refreshing}
        title="Look this song up again"
        aria-label="Look this song up again"
      >
        <RefreshCw size={12.5} className={refreshing ? "ll-spinning" : ""} />
      </button>
    </footer>
  );

  const noteDurationSec = ducking.speakingDurationSec ?? currentNote?.audioDurationSec;

  const showCoverImage =
    Boolean(displayTrack?.artworkUrl) && displayTrack?.artworkUrl !== brokenCoverUrl;

  return (
    <div className="ll-window">
      <div className="ll-drag-strip" data-tauri-drag-region />

      <div className="ll-stack-wrap">
        <button
          type="button"
          className={`ll-edge-pin ${pinned ? "pinned" : "unpinned"}`}
          onClick={() => setPinned((prev) => !prev)}
          title={pinned ? "Pinned on top — click to unpin" : "Pin card on top"}
          aria-label={pinned ? "Unpin card from top" : "Pin card on top"}
          aria-pressed={pinned}
        >
          {pinned ? PINNED_SVG : UNPINNED_SVG}
        </button>

        <main className="ll-paper-card">
          {settingsOpen ? (
            <Suspense fallback={null}>
              <SettingsModal
                settings={settings}
                initialOpenSpotifySetup={openSpotifyInSettings}
                onClose={closeSettings}
              />
            </Suspense>
          ) : (
          <>
            {/* 1. Top Utility Header (draggable) */}
            <header className="ll-topbar" data-tauri-drag-region>
              <span className="ll-brand" data-tauri-drag-region>
                Liner Notes
              </span>

              <div className="ll-top-controls">
                <button
                  type="button"
                  className="ll-icon-btn"
                  onClick={() => openSettings(false)}
                  onMouseEnter={() => {
                    void loadSettingsModal();
                  }}
                  onFocus={() => {
                    void loadSettingsModal();
                  }}
                  title="Settings"
                  aria-label="Settings"
                >
                  <Settings size={14} />
                </button>
              </div>
            </header>

            {!daemonOnline && (
              <div className="ll-reconnect-strip" role="status">
                Reconnecting to Liner Notes…
              </div>
            )}

            {/* Shared Error Banner (visible across Onboarding, Waiting, Front, and Back) */}
            {(snapshot.lastError || signInError) && (
              <div className="ll-error-banner" role="alert">
                {signInError ?? snapshot.lastError}
              </div>
            )}

            {/* MAIN BODY: Onboarding | Waiting | Looseleaf 3×5 Index Card */}
            {needsSetup ? (
              <section className="ll-onboarding">
                <div className="ll-onboarding-head">
                  <h1 className="ll-page-title">Welcome to Liner Notes</h1>
                  <div className="ll-onboarding-lede">
                    Hear the story behind every song you play on Spotify.
                  </div>
                </div>

                <div className="ll-setup-step">
                  <div>
                    <div className="ll-step-title">1. Sign in with ChatGPT</div>
                    <div className="ll-hint ll-step-hint">
                      {settings.openaiAuthMode !== "none"
                        ? "✓ Signed in"
                        : "Finds each song’s story and answers your questions"}
                    </div>
                  </div>
                  {settings.openaiAuthMode === "none" && (
                    <button
                      className="ll-listen-btn"
                      disabled={signInBusy}
                      onClick={() => void handleQuickChatGptSignIn()}
                    >
                      {signInBusy ? "Opening…" : "Sign in"}
                    </button>
                  )}
                </div>

                <div className="ll-setup-step">
                  <div>
                    <div className="ll-step-title">2. Connect Fish Audio</div>
                    <div className="ll-hint ll-step-hint">
                      {settings.hasFishApiKey
                        ? "✓ Connected"
                        : "The voice that reads each story · under 1¢ a song"}
                    </div>
                  </div>
                  {!settings.hasFishApiKey && (
                    <button className="ll-listen-btn" onClick={() => openSettings()}>
                      Add key
                    </button>
                  )}
                </div>

                <div className="ll-setup-step">
                  <div>
                    <div className="ll-step-title">3. Connect Spotify</div>
                    <div className="ll-hint ll-step-hint">
                      {settings.spotifyQueueConnected
                        ? "✓ Connected"
                        : "So each story is ready when the song starts · takes ~3 min"}
                    </div>
                  </div>
                  {!settings.spotifyQueueConnected && (
                    <button className="ll-listen-btn" onClick={() => openSettings(true)}>
                      Connect
                    </button>
                  )}
                </div>
              </section>
            ) : !displayTrack ? (
              <section className="ll-waiting">
                <h1 className="ll-page-title">Waiting for Spotify</h1>
                <div className="ll-waiting-text">
                  {spotify.running
                    ? "Press play in Spotify — the story will appear here."
                    : "Open Spotify and play a song to begin."}
                </div>
              </section>
            ) : cardSide === "back" ? (
              /* BACK OF INDEX CARD: Full-height Ruled Q&A Sheet */
              <div key="back" className="ll-side-view">
                <div className="ll-back-header">
                  <button
                    className="ll-back-btn"
                    onClick={() => setCardSide("front")}
                  >
                    <ArrowLeft size={14} />
                    Back to note
                  </button>
                  <span className="ll-back-track">
                    {cleanDisplayMeta(displayTrack.name)} · {displayTrack.artist}
                  </span>
                </div>

                <div className="ll-chat-full" ref={chatThreadRef}>
                  {chatMessages.map((msg) => (
                    <div key={msg.id} className={`ll-bubble ${msg.role}`}>
                      <div>
                        {msg.role === "assistant"
                          ? renderRichText(
                              msg.sources && msg.sources.length > 0
                                ? stripCitationParens(msg.content)
                                : msg.content
                            )
                          : msg.content}
                      </div>
                      {msg.role === "assistant" && msg.sources && msg.sources.length > 0 && (
                        <div className="ll-bubble-sources">
                          {msg.sources.slice(0, 3).map((src, idx) => (
                            <React.Fragment key={idx}>
                              {idx > 0 && <span className="ll-source-sep" aria-hidden="true">·</span>}
                              {src.url ? (
                                <a
                                  href={src.url}
                                  className="ll-source-link"
                                  onClick={(e) => {
                                    e.preventDefault();
                                    if (src.url) void openExternalUrl(src.url);
                                  }}
                                  title={src.label}
                                >
                                  <span className="ll-source-text">
                                    {formatShortSourceLabel(src.label, src.url)}
                                  </span>
                                  <span className="ll-source-arrow" aria-hidden="true">↗</span>
                                </a>
                              ) : (
                                <span className="ll-source-text">{formatShortSourceLabel(src.label)}</span>
                              )}
                            </React.Fragment>
                          ))}
                        </div>
                      )}
                    </div>
                  ))}

                  {pendingQuestion &&
                    !chatMessages.some(
                      (m) => m.role === "user" && m.content === pendingQuestion
                    ) && (
                      <div className="ll-bubble user">{pendingQuestion}</div>
                    )}

                  {chatBusy && (
                    <div className="ll-hint ll-chat-pending">
                      Looking that up…
                    </div>
                  )}

                  {chatError && (
                    <div className="ll-error-banner" role="alert">
                      {chatError}
                    </div>
                  )}
                </div>

                <section className="ll-ask-section">
                  <form onSubmit={handleChatSubmit} className="ll-ask-form">
                    <input
                      ref={chatInputRef}
                      className="ll-ask-input"
                      value={chatInput}
                      onChange={(e) => setChatInput(e.target.value)}
                      placeholder="Ask a follow-up…"
                      disabled={chatBusy || !currentNote}
                    />
                    {chatInput.trim().length > 0 && (
                      <button type="submit" className="ll-ask-send" disabled={chatBusy}>
                        {chatBusy ? "…" : "Ask"}
                      </button>
                    )}
                  </form>
                </section>
              </div>
            ) : (
              /* FRONT OF INDEX CARD: Liner Note */
              <div key="front" className="ll-side-view">
                {/* 2. CardHeader + CardAction */}
                <section className="ll-card-header">
                  <div className="ll-track-identity">
                    <div className="ll-cover">
                      {showCoverImage ? (
                        <img
                          src={displayTrack.artworkUrl}
                          alt=""
                          onError={() => setBrokenCoverUrl(displayTrack.artworkUrl ?? null)}
                        />
                      ) : (
                        <span>{displayTrack.year ?? "♪"}</span>
                      )}
                    </div>
                    <div className="ll-track-meta">
                      <div className="ll-track-title">{cleanDisplayMeta(displayTrack.name)}</div>
                      <div className="ll-track-sub">
                        {displayTrack.artist}
                        {displayTrack.album ? ` · ${cleanDisplayMeta(displayTrack.album)}` : ""}
                        {displayTrack.year ? ` (${displayTrack.year})` : ""}
                      </div>
                    </div>
                  </div>

                </section>

                {/* 3. Clean Editorial Reading Sheet (Left Red Quote Rail + Inline Citations) */}
                <section className="ll-story-scroll">
                  <div className="ll-story-rail">
                    {researchProgress ? (
                      <>
                        <div className="ll-tier-note">
                          {researchProgress.phase === "voicing"
                            ? "Preparing voice…"
                            : "Looking up the story…"}
                        </div>
                        <div className="ll-skeleton-row">
                          <div className="research-skeleton-line" style={{ width: "92%" }} />
                        </div>
                        <div className="ll-skeleton-row">
                          <div className="research-skeleton-line" style={{ width: "84%" }} />
                        </div>
                        <div className="ll-skeleton-row">
                          <div className="research-skeleton-line" style={{ width: "66%" }} />
                        </div>
                      </>
                    ) : currentNote ? (
                      currentNote.tier === "C" ? (
                        <div className="ll-empty-pressing">
                          No liner notes for this pressing — just letting it spin.
                        </div>
                      ) : (
                        <>
                        <button
                          type="button"
                          className={`ll-note-play ${voiceBusy ? "speaking" : ""}`}
                          onClick={handlePrimaryListen}
                          aria-label={voiceBusy ? "Stop reading the story" : "Hear this story"}
                        >
                          {voiceBusy ? <Square size={10} /> : <AudioLines size={13} />}
                          <span>{voiceBusy ? "Stop" : "Hear"}</span>
                          <SpeakingCountdown
                            durationSec={noteDurationSec}
                            voiceBusy={voiceBusy}
                            isSpeaking={isSpeakingCurrentNote}
                            startedAtMs={ducking.speakingStartedAtMs}
                          />
                        </button>
                        <div
                          className={`ll-story-text ${soakNoteId === currentNote.id ? "ll-soak" : ""}`}
                          onAnimationEnd={() => setSoakNoteId(null)}
                        >
                          <SpotlightScript
                            script={currentNote.script}
                            highlightPhrase={currentNote.highlightPhrase}
                            isSpeaking={isSpeakingCurrentNote}
                            startedAtMs={ducking.speakingStartedAtMs}
                            exactTimings={ducking.sentenceTimings}
                            totalDurationSec={noteDurationSec}
                          />
                        </div>
                        </>
                      )
                    ) : null}

                    {/* Citations stay attached directly beneath the text, even when window is stretched */}
                    {renderSourcesRow()}
                  </div>
                </section>

                {/* 4. Quiet 1-Line Bottom Ask Bar */}
                <section className="ll-ask-section">
                  <form onSubmit={handleChatSubmit} className="ll-ask-form">
                    <input
                      ref={chatInputRef}
                      className="ll-ask-input"
                      value={chatInput}
                      onChange={(e) => setChatInput(e.target.value)}
                      placeholder="Ask about this song…"
                      disabled={chatBusy || !currentNote}
                    />
                    {qaTurnCount > 0 && chatInput.trim().length === 0 && (
                      <button
                        type="button"
                        className="ll-chat-badge"
                        onClick={() => setCardSide("back")}
                        title={
                          qaTurnCount === 1
                            ? "1 follow-up Q&A — click to view"
                            : `${qaTurnCount} follow-up Q&As — click to view`
                        }
                        aria-label={
                          qaTurnCount === 1
                            ? "Open 1 follow-up Q&A"
                            : `Open ${qaTurnCount} follow-up Q&As`
                        }
                      >
                        <MessageSquare size={12} />
                        {qaTurnCount}
                      </button>
                    )}
                    {chatInput.trim().length > 0 && (
                      <button type="submit" className="ll-ask-send" disabled={chatBusy}>
                        {chatBusy ? "…" : "Ask"}
                      </button>
                    )}
                  </form>
                </section>
              </div>
            )}
          </>
          )}
        </main>
      </div>

    </div>
  );
}
