import { useEffect, useRef, useState } from "react";
import { stopListening } from "./api";

export interface PlaybackState {
  /** Which button started it, e.g. a voice id or "demo". */
  key: string;
  phase: "loading" | "playing";
  remainingSec?: number;
}

/**
 * Tracks a sample the backend plays itself (voice preview, demo, test line):
 * "loading" while the command runs, then "playing" for the returned durationSec.
 * Stop (or unmounting while active) asks the backend to stop speaking.
 */
export function useTimedPlayback() {
  const [state, setState] = useState<PlaybackState | null>(null);
  const seqRef = useRef(0);
  const stoppedSeqRef = useRef(-1);
  const activeRef = useRef(false);
  const timerRef = useRef<number | undefined>(undefined);

  const reset = () => {
    seqRef.current++;
    window.clearInterval(timerRef.current);
    timerRef.current = undefined;
    activeRef.current = false;
    setState(null);
  };

  const stop = () => {
    if (!activeRef.current) return;
    stoppedSeqRef.current = seqRef.current;
    reset();
    void stopListening().catch(() => {});
  };

  /** Resolves true once playback has started; rejects with the command's error. */
  const start = async (
    key: string,
    play: () => Promise<{ durationSec: number }>
  ): Promise<boolean> => {
    reset();
    const seq = seqRef.current;
    activeRef.current = true;
    setState({ key, phase: "loading" });
    try {
      const { durationSec } = await play();
      if (seq !== seqRef.current) {
        // Stopped while the backend was still preparing: it has just started playing.
        if (stoppedSeqRef.current === seq) void stopListening().catch(() => {});
        return false;
      }
      const endsAtMs = Date.now() + durationSec * 1000;
      const tick = () => {
        const remainingSec = Math.max(0, (endsAtMs - Date.now()) / 1000);
        if (remainingSec <= 0) {
          reset();
          return;
        }
        setState({ key, phase: "playing", remainingSec });
      };
      tick();
      timerRef.current = window.setInterval(tick, 250);
      return true;
    } catch (err) {
      if (seq === seqRef.current) reset();
      throw err;
    }
  };

  useEffect(() => {
    return () => stop();
  }, []);

  return { state, start, stop };
}
