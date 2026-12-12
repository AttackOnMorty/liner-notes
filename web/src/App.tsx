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
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Bubble, BubbleContent } from "@/components/ui/bubble";
import {
  Card,
  CardContent,
  CardDescription,
  CardFooter,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Highlight } from "@/components/ui/highlight";
import { Icon } from "@/components/ui/icon";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from "@/components/ui/input-group";
import { Message, MessageContent, MessageFooter, MessageGroup } from "@/components/ui/message";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Skeleton } from "@/components/ui/skeleton";
import { Spinner } from "@/components/ui/spinner";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { P } from "@/components/ui/typography";
import { cn } from "@/lib/utils";
import type { RadioSnapshot, SentenceTiming } from "../../shared/types";
import {
  allowSpotifyPrompt,
  askDj,
  fetchSnapshot,
  listenCurrentNote,
  openExternalUrl,
  refreshCurrentTrack,
  setWindowAlwaysOnTop,
  stopListening,
  subscribeRadioEvents,
  updateSettings,
} from "./api";
import { cleanDisplayMeta, formatClock, formatShortSourceLabel, trackSubtitle } from "./format";
import { ClippedText } from "./components/ClippedText";
import { Onboarding, type OnboardingStep } from "./components/Onboarding";

const loadSettingsModal = () =>
  import("./components/SettingsModal").then((m) => ({ default: m.SettingsModal }));
const SettingsModal = lazy(loadSettingsModal);

const ONBOARDING_DISMISSED_KEY = "liner-notes:onboardingDismissed";

function onboardingDismissed(): boolean {
  try {
    return window.localStorage.getItem(ONBOARDING_DISMISSED_KEY) === "true";
  } catch {
    return false;
  }
}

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
const CJK_RE = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/gu;

/** Roughly how long `text` takes to say, in Latin characters: a Chinese character takes about as long as 3.5. */
function spokenWeight(text: string): number {
  const trimmed = text.trim();
  const cjk = trimmed.match(CJK_RE)?.length ?? 0;
  return trimmed.length + cjk * 2.5;
}

function splitScriptIntoSentences(script: string): SentenceSlice[] {
  const slices: SentenceSlice[] = [];
  let start = 0;
  const re = /[.!?]["”’)\]]*(?=\s+|$)|[。！？]["”’」』）)\]]*|\n+/g;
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
  // Keep short/medium sentences intact as one smooth beat
  if (spokenWeight(sentence.text) < 52) return [sentence];

  const breaks: number[] = [];
  const clauseRe = /(?:,\s+|;\s+|:\s+|\s+—\s+|—+\s*|\s+–\s+|[，；：])/g;
  let m: RegExpExecArray | null;
  while ((m = clauseRe.exec(sentence.text)) !== null) {
    breaks.push(m.index + m[0].length);
  }
  if (breaks.length === 0) return [sentence];

  const pieces: SentenceSlice[] = [];
  let cursor = 0;
  for (const brk of breaks) {
    const leftLen = spokenWeight(sentence.text.slice(cursor, brk));
    const rightLen = spokenWeight(sentence.text.slice(brk));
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
    const weights = sentences.map((s) => Math.max(8, spokenWeight(s.text)));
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
    const cWeights = clauses.map((c) => Math.max(8, spokenWeight(c.text)));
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
      <Highlight>{slice.text.slice(localStart, localEnd)}</Highlight>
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
  return <span className="ll-num font-normal">{label}</span>;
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
          <Highlight>{script.slice(hlStart, hlEnd)}</Highlight>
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
        className="text-link underline underline-offset-2 hover:text-link-hover"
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

export function App() {
  const [snapshot, setSnapshot] = useState<RadioSnapshot | null>(null);
  const [daemonOnline, setDaemonOnline] = useState(true);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [onboardingStep, setOnboardingStep] = useState<OnboardingStep | null>(null);
  const onboardingCheckedRef = useRef(false);
  const [pinned, setPinned] = useState<boolean>(() => {
    try {
      const saved = window.localStorage.getItem("liner-notes:alwaysOnTop");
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
  const chatEndRef = useRef<HTMLDivElement | null>(null);
  const lastQuestionRef = useRef<HTMLDivElement | null>(null);

  const liveNoteId = snapshot?.currentNote?.id ?? null;
  useEffect(() => {
    if (!liveNoteId) return;
    if (lastNoteIdRef.current && lastNoteIdRef.current !== liveNoteId) setSoakNoteId(liveNoteId);
    lastNoteIdRef.current = liveNoteId;
  }, [liveNoteId]);

  useEffect(() => {
    try {
      window.localStorage.setItem("liner-notes:alwaysOnTop", String(pinned));
    } catch {
      // Ignore storage errors
    }
    void setWindowAlwaysOnTop(pinned);
  }, [pinned]);

  const loadSnapshotNow = useCallback(() => {
    void fetchSnapshot()
      .then((s) => {
        // A pushed snapshot that arrived first is newer: keep it.
        setSnapshot((prev) => prev ?? s);
        setDaemonOnline(true);
      })
      .catch(() => setDaemonOnline(false));
  }, []);

  useEffect(() => {
    return subscribeRadioEvents(
      (next) => {
        setSnapshot(next);
        setDaemonOnline(true);
      },
      (connected) => {
        setDaemonOnline(connected);
        // Listening now, so no change is missed: fetch the current state once.
        if (connected) loadSnapshotNow();
      }
    );
  }, [loadSnapshotNow]);

  // On launch, show the setup guide once if setup is incomplete and it was never dismissed.
  useEffect(() => {
    if (!snapshot || onboardingCheckedRef.current) return;
    onboardingCheckedRef.current = true;
    const s = snapshot.settings;
    // The Spotify queue is optional, so it doesn't bring the guide back.
    const incomplete = !s.hasFishApiKey || !s.chatGptSignedIn;
    if (incomplete && !onboardingDismissed()) setOnboardingStep("demo");
  }, [snapshot]);

  // macOS may ask about controlling Spotify on its own only once setup is done and the
  // guide is closed; until then the guide's Allow access step asks, with its reason beside it.
  const setupComplete = Boolean(snapshot?.settings.hasFishApiKey && snapshot.settings.chatGptSignedIn);
  useEffect(() => {
    if (setupComplete && !onboardingStep) void allowSpotifyPrompt();
  }, [setupComplete, onboardingStep]);

  const closeOnboarding = useCallback(() => {
    try {
      window.localStorage.setItem(ONBOARDING_DISMISSED_KEY, "true");
    } catch {
      // Ignore storage errors
    }
    setOnboardingStep(null);
  }, []);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        chatInputRef.current?.focus();
      } else if (e.key === "Escape" && cardSide === "back" && !settingsOpen && !onboardingStep) {
        setCardSide("front");
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [cardSide, settingsOpen, onboardingStep]);

  const activeTrackId =
    snapshot?.researchProgress?.track.id ?? snapshot?.currentNote?.track.id ?? null;

  useEffect(() => {
    setCardSide("front");
    setPendingQuestion(null);
    setChatError(null);
  }, [activeTrackId]);

  // A question just sent: show it and the "Looking that up…" line at the bottom.
  useEffect(() => {
    if (pendingQuestion) chatEndRef.current?.scrollIntoView({ block: "end" });
  }, [pendingQuestion]);

  // An answer arrived, or the thread opened: put the latest question at the top, so the
  // answer is read from its first line.
  const lastChatMessageId = snapshot?.chatMessages.at(-1)?.id;
  useEffect(() => {
    if (cardSide === "back") lastQuestionRef.current?.scrollIntoView({ block: "start" });
  }, [lastChatMessageId, cardSide]);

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


  /** The desk around the card. macOS draws its window buttons in the top-left corner,
   *  so the toolbar starts after them, and the whole strip drags the window. */
  const desk = (card: React.ReactNode, tools?: React.ReactNode) => (
    <div className="ll-desk flex h-full flex-col gap-1 px-3 pb-3">
      <header data-tauri-drag-region className="flex h-11 shrink-0 items-center justify-between gap-2 ps-[72px]">
        <span data-tauri-drag-region className="font-script text-xl leading-none font-bold">
          Liner Notes
        </span>
        <div className="flex items-center gap-1">{tools}</div>
      </header>
      {card}
    </div>
  );

  if (!snapshot) {
    return desk(
      <Card className="min-h-0 flex-1">
        <CardContent className="grid flex-1 place-content-center justify-items-center gap-4 text-muted-foreground">
          {daemonOnline ? (
            <p className="flex items-center gap-2">
              <Spinner />
              Starting Liner Notes…
            </p>
          ) : (
            <>
              <p>Couldn’t reach Liner Notes.</p>
              <Button variant="outline" onClick={loadSnapshotNow}>
                Retry
              </Button>
            </>
          )}
        </CardContent>
      </Card>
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
  // ChatGPT and Fish are needed for any story, so the card waits until both are set;
  // the button resumes at the first missing one. The Spotify queue is optional.
  const firstMissingStep: OnboardingStep | null = !settings.chatGptSignedIn
    ? "chatgpt"
    : !settings.hasFishApiKey
      ? "fish"
      : null;
  const needsSetup = firstMissingStep !== null;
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
    if (!q || chatBusy || !currentNote || researchProgress) return;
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

  const sourceLinks = (sources: Array<{ label: string; title: string; url?: string }>) =>
    sources.map((src, idx) => (
      <React.Fragment key={idx}>
        {idx > 0 && <span aria-hidden="true">·</span>}
        {src.url ? (
          <a
            href={src.url}
            title={src.title}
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
    ));

  const errorAlert = (text: string | null | undefined) =>
    text ? (
      <Alert variant="destructive">
        <Icon name="circle-alert" />
        <AlertDescription>{text}</AlertDescription>
      </Alert>
    ) : null;

  // Shown on every view of the card: the app lost its core, or the last action failed.
  const banners = (
    <>
      {!daemonOnline && (
        <Alert>
          <Spinner />
          <AlertDescription>Reconnecting to Liner Notes…</AlertDescription>
        </Alert>
      )}
      {errorAlert(snapshot.lastError)}
    </>
  );

  const askForm = (placeholder: string, showThreadButton: boolean) => (
    <CardFooter>
      <form onSubmit={handleChatSubmit} className="w-full">
        <InputGroup>
          <InputGroupInput
            ref={chatInputRef}
            value={chatInput}
            onChange={(e) => setChatInput(e.target.value)}
            placeholder={placeholder}
            aria-label={placeholder}
            // While a new song loads, currentNote is still the previous song's story.
            disabled={chatBusy || !currentNote || Boolean(researchProgress)}
          />
          {showThreadButton && qaTurnCount > 0 && chatInput.trim().length === 0 && (
            <InputGroupAddon align="inline-end">
              <InputGroupButton
                onClick={() => setCardSide("back")}
                aria-label={qaTurnCount === 1 ? "Open 1 follow-up Q&A" : `Open ${qaTurnCount} follow-up Q&As`}
              >
                <Icon name="message-square" />
                <span className="ll-num">{qaTurnCount}</span>
              </InputGroupButton>
            </InputGroupAddon>
          )}
          {chatInput.trim().length > 0 && (
            <InputGroupAddon align="inline-end">
              <InputGroupButton
                type="submit"
                variant="default"
                disabled={chatBusy || !currentNote || Boolean(researchProgress)}
              >
                Ask
              </InputGroupButton>
            </InputGroupAddon>
          )}
        </InputGroup>
      </form>
    </CardFooter>
  );

  const noteDurationSec = ducking.speakingDurationSec ?? currentNote?.audioDurationSec;

  const showCoverImage =
    Boolean(displayTrack?.artworkUrl) && displayTrack?.artworkUrl !== brokenCoverUrl;

  const tools = (
    <>
      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            variant="ghost"
            size="icon"
            onClick={() => void updateSettings({ autoSpeak: !settings.autoSpeak })}
            aria-label="Read stories aloud"
            aria-pressed={settings.autoSpeak}
          >
            <Icon name={settings.autoSpeak ? "volume-2" : "volume-off"} />
          </Button>
        </TooltipTrigger>
        <TooltipContent>
          {settings.autoSpeak ? "Reading stories aloud" : "Stories stay on the card"}
        </TooltipContent>
      </Tooltip>
      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            variant="ghost"
            size="icon"
            onClick={() => setPinned((prev) => !prev)}
            aria-label="Keep on top"
            aria-pressed={pinned}
          >
            {pinned ? PINNED_SVG : UNPINNED_SVG}
          </Button>
        </TooltipTrigger>
        <TooltipContent>{pinned ? "Kept on top" : "Keep on top"}</TooltipContent>
      </Tooltip>
      {!settingsOpen && !onboardingStep && (
        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              variant="ghost"
              size="icon"
              onClick={() => setSettingsOpen(true)}
              onMouseEnter={() => void loadSettingsModal()}
              onFocus={() => void loadSettingsModal()}
              aria-label="Settings"
            >
              <Icon name="settings" />
            </Button>
          </TooltipTrigger>
          <TooltipContent>Settings</TooltipContent>
        </Tooltip>
      )}
    </>
  );

  let card: React.ReactNode;
  if (settingsOpen) {
    card = (
      <Card className="min-h-0 flex-1">
        <Suspense fallback={null}>
          <SettingsModal settings={settings} onClose={closeSettings} />
        </Suspense>
      </Card>
    );
  } else if (onboardingStep) {
    card = (
      <Card className="min-h-0 flex-1">
        <Onboarding snapshot={snapshot} initialStep={onboardingStep} onClose={closeOnboarding} />
      </Card>
    );
  } else if (needsSetup) {
    card = (
      <Card className="min-h-0 flex-1">
        <CardHeader>
          <CardTitle>
            <h1>Finish setting up</h1>
          </CardTitle>
        </CardHeader>
        <CardContent className="flex flex-1 flex-col gap-4">
          {banners}
          <p>
            {firstMissingStep === "chatgpt"
              ? "Sign in with ChatGPT so Liner Notes can look up each song’s story."
              : "Connect Fish Audio so Liner Notes can read each story aloud."}
          </p>
        </CardContent>
        <CardFooter className="justify-end">
          <Button onClick={() => firstMissingStep && setOnboardingStep(firstMissingStep)}>
            Continue setup
          </Button>
        </CardFooter>
      </Card>
    );
  } else if (!displayTrack) {
    card = (
      <Card className="min-h-0 flex-1">
        <CardHeader>
          <CardTitle>
            <h1>Waiting for Spotify</h1>
          </CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-4">
          {banners}
          <p>
            {spotify.running
              ? "Press play in Spotify — the story will appear here."
              : "Open Spotify and play a song to begin."}
          </p>
        </CardContent>
      </Card>
    );
  } else if (cardSide === "back") {
    const lastQuestionId = chatMessages.findLast((m) => m.role === "user")?.id;
    card = (
      <Card key="back" className="min-h-0 flex-1">
        <CardHeader>
          <div>
            <Button variant="ghost" size="sm" className="-ms-3" onClick={() => setCardSide("front")}>
              <Icon name="arrow-left" />
              Back to note
            </Button>
          </div>
          <CardDescription className="min-w-0">
            <ClippedText text={`${cleanDisplayMeta(displayTrack.name)} · ${displayTrack.artist}`} className="truncate" />
          </CardDescription>
        </CardHeader>
        <ScrollArea className="min-h-0 flex-1">
          <CardContent className="flex flex-col gap-4 py-1">
            {banners}
            <MessageGroup>
              {chatMessages.map((msg) => (
                <Message
                  key={msg.id}
                  ref={msg.id === lastQuestionId ? lastQuestionRef : undefined}
                  className="scroll-mt-2"
                  align={msg.role === "user" ? "end" : "start"}
                >
                  <MessageContent>
                    <Bubble variant={msg.role === "user" ? "default" : "muted"}>
                      <BubbleContent>
                        {msg.role === "assistant"
                          ? renderRichText(
                              msg.sources && msg.sources.length > 0
                                ? stripCitationParens(msg.content)
                                : msg.content
                            )
                          : msg.content}
                      </BubbleContent>
                    </Bubble>
                    {msg.role === "assistant" && msg.sources && msg.sources.length > 0 && (
                      <MessageFooter className="flex-wrap">
                        {sourceLinks(
                          msg.sources.slice(0, 3).map((src) => ({
                            label: formatShortSourceLabel(src.label, src.url),
                            title: src.label,
                            url: src.url,
                          }))
                        )}
                      </MessageFooter>
                    )}
                  </MessageContent>
                </Message>
              ))}

              {pendingQuestion &&
                !chatMessages.some((m) => m.role === "user" && m.content === pendingQuestion) && (
                  <Message align="end">
                    <MessageContent>
                      <Bubble variant="default">
                        <BubbleContent>{pendingQuestion}</BubbleContent>
                      </Bubble>
                    </MessageContent>
                  </Message>
                )}

              {chatBusy && (
                <p className="flex items-center gap-2 text-sm text-muted-foreground">
                  <Spinner />
                  Looking that up…
                </p>
              )}
            </MessageGroup>
            {errorAlert(chatError)}
            <div ref={chatEndRef} />
          </CardContent>
        </ScrollArea>
        {askForm("Ask a follow-up…", false)}
      </Card>
    );
  } else {
    card = (
      <Card key="front" className="min-h-0 flex-1">
        {/* Cover first, then title, as on the welcome sample and in music players. */}
        <CardHeader>
          <div className="flex min-w-0 items-center gap-4">
            <div className="grid size-14 shrink-0 place-items-center overflow-hidden rounded-sm bg-paper-shade text-muted-foreground">
              {showCoverImage ? (
                <img
                  src={displayTrack.artworkUrl}
                  alt=""
                  className="size-full object-cover"
                  onError={() => setBrokenCoverUrl(displayTrack.artworkUrl ?? null)}
                />
              ) : (
                <span className="ll-num text-sm">{displayTrack.year ?? "♪"}</span>
              )}
            </div>
            {/* At most two lines of title and one of artist and album, so a long name
                never pushes the story down; hovering shows what was cut. */}
            <div className="flex min-w-0 flex-col gap-2">
              <CardTitle>
                <ClippedText text={cleanDisplayMeta(displayTrack.name)} className="line-clamp-2 leading-tight text-balance" />
              </CardTitle>
              <CardDescription>
                <ClippedText text={trackSubtitle(displayTrack)} className="truncate" />
              </CardDescription>
            </div>
          </div>
        </CardHeader>

        {/* Keyed by song, so a new story starts at its top rather than where the last one was scrolled to. */}
        <ScrollArea key={displayTrack.id} className="min-h-0 flex-1">
          <CardContent className="flex flex-col gap-4 pt-1 pb-2">
            {banners}
            {researchProgress ? (
              <div className="grid gap-3" aria-busy="true">
                <p className="text-sm text-muted-foreground">
                  {researchProgress.phase === "voicing" ? "Preparing voice…" : "Looking up the story…"}
                </p>
                <Skeleton className="h-4 w-[92%]" />
                <Skeleton className="h-4 w-[84%]" />
                <Skeleton className="h-4 w-[66%]" />
              </div>
            ) : currentNote ? (
              currentNote.tier === "C" ? (
                <p className="text-muted-foreground">
                  No story for this song.
                </p>
              ) : (
                <>
                  <div>
                    <Button
                      size="sm"
                      onClick={handlePrimaryListen}
                      aria-label={voiceBusy ? "Stop reading the story" : "Hear this story"}
                    >
                      <Icon name={voiceBusy ? "square" : "audio-lines"} />
                      {voiceBusy ? "Stop" : "Hear"}
                      <SpeakingCountdown
                        durationSec={noteDurationSec}
                        voiceBusy={voiceBusy}
                        isSpeaking={isSpeakingCurrentNote}
                        startedAtMs={ducking.speakingStartedAtMs}
                      />
                    </Button>
                  </div>
                  <P
                    className={cn("[&:not(:first-child)]:mt-0", soakNoteId === currentNote.id && "animate-soak")}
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
                  </P>
                </>
              )
            ) : null}

            {/* Sources stay right under the story, with a way to look the song up again. */}
            <div className="flex items-center justify-between gap-3 text-sm text-muted-foreground">
              <p className="flex min-w-0 flex-wrap gap-x-2">
                {researchProgress
                  ? null
                  : sourceLinks(uniqueSources.map((s) => ({ label: s.label, title: s.fullLabel, url: s.url })))}
              </p>
              {/* Hidden while a story loads: the skeleton already says so. */}
              {!researchProgress && (
                <Tooltip>
                  <TooltipTrigger asChild>
                    <Button
                      variant="ghost"
                      size="icon-sm"
                      onClick={() => void handleRefresh()}
                      disabled={refreshing}
                      aria-label="Look this song up again"
                    >
                      <Icon name="rotate-cw" />
                    </Button>
                  </TooltipTrigger>
                  <TooltipContent>Look this song up again</TooltipContent>
                </Tooltip>
              )}
            </div>
          </CardContent>
        </ScrollArea>

        {askForm("Ask about this song…", true)}
      </Card>
    );
  }

  return desk(<main className="flex min-h-0 flex-1 flex-col">{card}</main>, tools);
}
