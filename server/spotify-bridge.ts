import { execFile, spawn, type ChildProcess } from "node:child_process";
import { promisify } from "node:util";
import type { DuckingStatus, SentenceTiming, SpotifyState } from "../shared/types.js";

const execFileAsync = promisify(execFile);

/**
 * Persistent JXA worker running on NSRunLoop (drains ObjC autorelease pools each turn).
 * Eliminates 240/min pgrep + osascript process spawns and caches track metadata until track ID changes.
 * Also forwards com.spotify.client.PlaybackStateChanged notifications for immediate wake-ups.
 */
const PERSISTENT_JXA_WORKER = `
ObjC.import("Foundation");
ObjC.import("stdlib");

const stdin = $.NSFileHandle.fileHandleWithStandardInput;
const stdout = $.NSFileHandle.fileHandleWithStandardOutput;
const sp = Application("Spotify");

let buf = "";
let lastTrackId = "";
let lastTrackMeta = null;

function writeLine(obj) {
  const str = JSON.stringify(obj) + "\\n";
  stdout.writeData($(str).dataUsingEncoding($.NSUTF8StringEncoding));
}

function readState(includeTrack) {
  if (!sp.running()) {
    lastTrackId = "";
    lastTrackMeta = null;
    return {
      running: false,
      playerState: "stopped",
      volume: 80,
      positionSec: 0,
      track: null,
    };
  }
  const p = sp.properties();
  const rawState = String(p.playerState || "stopped");
  const playerState =
    rawState === "playing" || rawState === "paused" ? rawState : "stopped";
  const volume = Number(p.soundVolume) || 0;
  const positionSec = Number((Number(p.playerPosition) || 0).toFixed(1));

  if (playerState === "stopped") {
    lastTrackId = "";
    lastTrackMeta = null;
    return { running: true, playerState, volume, positionSec, track: null };
  }
  if (!includeTrack) {
    return { running: true, playerState, volume, positionSec, track: lastTrackMeta };
  }

  const t = sp.currentTrack;
  const tId = String(t.id() || "");
  if (!tId) {
    return { running: true, playerState, volume, positionSec, track: null };
  }
  if (tId !== lastTrackId || !lastTrackMeta) {
    let art = "";
    let surl = "";
    try { art = String(t.artworkUrl() || ""); } catch (e) {}
    try { surl = String(t.spotifyUrl() || ""); } catch (e) {}
    const rawDur = Number(t.duration()) || 0;
    const durationSec = rawDur > 10000 ? rawDur / 1000 : rawDur;
    const name = String(t.name() || "");
    if (!name) {
      return { running: true, playerState, volume, positionSec, track: null };
    }
    lastTrackId = tId;
    lastTrackMeta = {
      id: tId,
      name: name,
      artist: String(t.artist() || ""),
      album: String(t.album() || ""),
      artworkUrl: art || undefined,
      spotifyUrl: surl || undefined,
      durationSec: Number(durationSec.toFixed(1)),
    };
  }
  return { running: true, playerState, volume, positionSec, track: lastTrackMeta };
}

function handleRequest(req) {
  switch (req.op) {
    case "state":
      return readState(true);
    case "playback":
      return readState(false);
    case "running":
      return Boolean(sp.running());
    case "setVolume":
      if (sp.running()) {
        sp.soundVolume = Number(req.volume) || 0;
      }
      return true;
    case "control":
      if (sp.running()) {
        if (req.action === "next") sp.nextTrack();
        else if (req.action === "previous") sp.previousTrack();
        else sp.playpause();
      }
      return true;
    default:
      throw new Error("Unknown op: " + String(req.op));
  }
}

ObjC.registerSubclass({
  name: "SidebandSpotifyWorker",
  methods: {
    "onStdinData:": {
      types: ["void", ["id"]],
      implementation: function () {
        const data = stdin.availableData;
        if (!data || data.length === 0) {
          $.exit(0);
        }
        const chunk = $.NSString.alloc.initWithDataEncoding(data, $.NSUTF8StringEncoding);
        if (chunk) buf += chunk.js;
        let nl;
        while ((nl = buf.indexOf("\\n")) !== -1) {
          const line = buf.slice(0, nl).trim();
          buf = buf.slice(nl + 1);
          if (!line) continue;
          let req;
          try {
            req = JSON.parse(line);
          } catch (e) {
            continue;
          }
          if (req.op === "quit") {
            $.exit(0);
          }
          try {
            const result = handleRequest(req);
            writeLine({ id: req.id, ok: true, data: result });
          } catch (err) {
            writeLine({ id: req.id, ok: false, error: String(err) });
          }
        }
        stdin.waitForDataInBackgroundAndNotify;
      },
    },
    "onPlaybackChanged:": {
      types: ["void", ["id"]],
      implementation: function () {
        writeLine({ event: "playback_changed" });
      },
    },
  },
});

const worker = $.SidebandSpotifyWorker.alloc.init;
$.NSNotificationCenter.defaultCenter.addObserverSelectorNameObject(
  worker,
  "onStdinData:",
  $.NSFileHandleDataAvailableNotification,
  stdin
);
try {
  $.NSDistributedNotificationCenter.defaultCenter.addObserverSelectorNameObject(
    worker,
    "onPlaybackChanged:",
    $("com.spotify.client.PlaybackStateChanged"),
    $()
  );
} catch (e) {}
stdin.waitForDataInBackgroundAndNotify;
$.NSRunLoop.currentRunLoop.run;
`;

interface PendingWorkerRequest {
  id: number;
  payload: string;
  resolve: (data: unknown) => void;
  reject: (err: Error) => void;
  timer?: ReturnType<typeof setTimeout>;
}

export class SpotifyBridge {
  private duckingState: DuckingStatus = { active: false, phase: "idle" };
  private activePlayback: ReturnType<typeof spawn> | null = null;
  private activeRampProc: ReturnType<typeof spawn> | null = null;
  private preDuckTimer: ReturnType<typeof setTimeout> | null = null;
  private broadcastToken = 0;
  private savedVolumeForRecovery: number | null = null;
  private preDuckInProgress = false;
  private lastBridgeError: string | null = null;
  private onDuckingChange?: (status: DuckingStatus) => void;
  private onPlaybackHint?: () => void;

  // Persistent JXA worker state
  private worker: ChildProcess | null = null;
  private workerBuf = "";
  private workerNextId = 1;
  private workerQueue: PendingWorkerRequest[] = [];
  private workerActiveReq: PendingWorkerRequest | null = null;
  private disposed = false;
  private hintDebounceTimer: ReturnType<typeof setTimeout> | null = null;
  private lastVolumeMutationAtMs = 0;

  constructor(
    onDuckingChange?: (status: DuckingStatus) => void,
    onPlaybackHint?: () => void
  ) {
    this.onDuckingChange = onDuckingChange;
    this.onPlaybackHint = onPlaybackHint;
  }

  setPlaybackHintHandler(handler: (() => void) | undefined): void {
    this.onPlaybackHint = handler;
  }

  dispose(): void {
    this.disposed = true;
    if (this.hintDebounceTimer) {
      clearTimeout(this.hintDebounceTimer);
      this.hintDebounceTimer = null;
    }
    this.clearPreDuckTimer();
    this.cancelActiveRamp();
    this.cancelActiveVoice();
    this.teardownWorker("SpotifyBridge disposed", true);
  }

  private teardownWorker(reason: string, graceful = false): void {
    const proc = this.worker;
    this.worker = null;
    this.workerBuf = "";

    const err = new Error(reason);
    if (this.workerActiveReq) {
      if (this.workerActiveReq.timer) clearTimeout(this.workerActiveReq.timer);
      const req = this.workerActiveReq;
      this.workerActiveReq = null;
      req.reject(err);
    }
    while (this.workerQueue.length > 0) {
      const req = this.workerQueue.shift()!;
      if (req.timer) clearTimeout(req.timer);
      req.reject(err);
    }

    if (proc) {
      try {
        if (graceful && proc.stdin && !proc.stdin.destroyed) {
          proc.stdin.end('{"op":"quit"}\n');
          // Escalate only if worker somehow hangs past 400ms
          const killTimer = setTimeout(() => {
            try {
              if (proc.exitCode === null) proc.kill("SIGTERM");
            } catch {
              // Already exited
            }
          }, 400);
          killTimer.unref();
          proc.once("exit", () => clearTimeout(killTimer));
        } else {
          proc.kill("SIGTERM");
        }
      } catch {
        // Already exited
      }
    }
  }

  private ensureWorker(): ChildProcess {
    if (this.worker && this.worker.exitCode === null && !this.worker.killed) {
      return this.worker;
    }
    const proc = spawn("osascript", ["-l", "JavaScript", "-e", PERSISTENT_JXA_WORKER], {
      stdio: ["pipe", "pipe", "ignore"],
    });
    this.worker = proc;
    this.workerBuf = "";

    proc.stdout?.on("data", (chunk: Buffer) => {
      this.workerBuf += chunk.toString("utf8");
      let nl: number;
      while ((nl = this.workerBuf.indexOf("\n")) !== -1) {
        const line = this.workerBuf.slice(0, nl).trim();
        this.workerBuf = this.workerBuf.slice(nl + 1);
        if (!line) continue;
        let msg: { id?: number; ok?: boolean; data?: unknown; error?: string; event?: string };
        try {
          msg = JSON.parse(line);
        } catch {
          continue;
        }
        if (msg.event === "playback_changed") {
          if (this.onPlaybackHint && !this.disposed) {
            if (this.hintDebounceTimer) clearTimeout(this.hintDebounceTimer);
            this.hintDebounceTimer = setTimeout(() => {
              this.hintDebounceTimer = null;
              if (!this.disposed) this.onPlaybackHint?.();
            }, 15);
          }
          continue;
        }
        if (this.workerActiveReq && msg.id === this.workerActiveReq.id) {
          const req = this.workerActiveReq;
          this.workerActiveReq = null;
          if (req.timer) clearTimeout(req.timer);
          if (msg.ok) {
            req.resolve(msg.data);
          } else {
            req.reject(new Error(msg.error || "Spotify worker error"));
          }
          this.pumpWorkerQueue();
        }
      }
    });

    const onEnd = () => {
      if (this.worker === proc) {
        this.teardownWorker("Spotify worker exited");
      }
    };
    proc.on("error", onEnd);
    proc.on("exit", onEnd);
    proc.stdin?.on("error", onEnd);

    return proc;
  }

  private pumpWorkerQueue(): void {
    if (this.workerActiveReq || this.workerQueue.length === 0) return;
    if (this.disposed) {
      this.teardownWorker("SpotifyBridge disposed");
      return;
    }

    const req = this.workerQueue.shift()!;
    this.workerActiveReq = req;

    const proc = this.ensureWorker();
    req.timer = setTimeout(() => {
      if (this.workerActiveReq === req) {
        this.teardownWorker("Spotify worker request timed out");
      }
    }, 6000);

    try {
      proc.stdin?.write(req.payload);
    } catch {
      this.teardownWorker("Spotify worker stdin write failed");
    }
  }

  private callWorker<T>(op: string, params?: Record<string, unknown>): Promise<T> {
    if (this.disposed) {
      return Promise.reject(new Error("SpotifyBridge disposed"));
    }
    return new Promise<T>((resolve, reject) => {
      const id = this.workerNextId++;
      const payload = JSON.stringify({ id, op, ...(params ?? {}) }) + "\n";
      this.workerQueue.push({
        id,
        payload,
        resolve: resolve as (data: unknown) => void,
        reject,
      });
      this.pumpWorkerQueue();
    });
  }

  getLastBridgeError(): string | null {
    return this.lastBridgeError;
  }

  getDuckingStatus(): DuckingStatus {
    return this.duckingState;
  }

  isDuckedOrActive(): boolean {
    return (
      this.duckingState.active ||
      this.savedVolumeForRecovery !== null ||
      this.preDuckInProgress
    );
  }

  private clearPreDuckTimer(): void {
    if (this.preDuckTimer) {
      clearTimeout(this.preDuckTimer);
      this.preDuckTimer = null;
    }
  }

  private cancelActiveRamp(): void {
    if (this.activeRampProc) {
      try {
        this.activeRampProc.kill("SIGTERM");
      } catch {
        // Already exited
      }
      this.activeRampProc = null;
    }
  }

  private cancelActiveVoice(): void {
    if (this.activePlayback) {
      try {
        this.activePlayback.kill("SIGTERM");
      } catch {
        // Already exited
      }
      this.activePlayback = null;
    }
  }

  private setDucking(next: DuckingStatus) {
    this.duckingState = next;
    this.onDuckingChange?.(next);
  }

  private async runAppleScript(script: string): Promise<string> {
    const { stdout } = await execFileAsync("osascript", ["-e", script], {
      timeout: 6000,
    });
    return stdout.trim();
  }

  async isSpotifyRunning(): Promise<boolean> {
    if (process.platform === "darwin" && !this.disposed) {
      try {
        return await this.callWorker<boolean>("running");
      } catch {
        // Fallback to pgrep
      }
    }
    try {
      await execFileAsync("pgrep", ["-x", "Spotify"], { timeout: 2000 });
      return true;
    } catch {
      return false;
    }
  }

  private handleStateError(err: unknown): SpotifyState & { transientError?: boolean } {
    const msg = err instanceof Error ? err.message : String(err);
    if (msg.includes("-1743") || msg.toLowerCase().includes("not authorized")) {
      this.lastBridgeError =
        "Allow Liner Notes to read Spotify: System Settings → Privacy & Security → Automation → Liner Notes.";
      return {
        running: true,
        playerState: "stopped",
        volume: 80,
        positionSec: 0,
        track: null,
      };
    }
    this.lastBridgeError = null;
    return {
      running: true,
      playerState: "stopped",
      volume: 80,
      positionSec: 0,
      track: null,
      transientError: true,
    };
  }

  /**
   * Lightweight single-AppleEvent query for running/playerState/volume/position
   * without fetching current track metadata (~8ms vs ~242ms for one-shot osascript).
   */
  async getPlaybackState(): Promise<SpotifyState & { transientError?: boolean }> {
    if (process.platform === "darwin" && !this.disposed) {
      try {
        const res = await this.callWorker<SpotifyState>("playback");
        this.lastBridgeError = null;
        return res;
      } catch (err) {
        return this.handleStateError(err);
      }
    }
    return await this.getState();
  }

  async getState(): Promise<SpotifyState & { transientError?: boolean }> {
    if (process.platform === "darwin" && !this.disposed) {
      try {
        const res = await this.callWorker<SpotifyState>("state");
        this.lastBridgeError = null;
        return res;
      } catch (err) {
        return this.handleStateError(err);
      }
    }

    const running = await this.isSpotifyRunning();
    if (!running) {
      return {
        running: false,
        playerState: "stopped",
        volume: 80,
        positionSec: 0,
        track: null,
      };
    }

    const sep = "|||";
    const script = `
      tell application "Spotify"
        set pState to (player state as text)
        set pVol to (sound volume as text)
        set pPos to (player position as text)
        if pState is not "stopped" then
          set tId to (id of current track as text)
          set tName to (name of current track as text)
          set tArtist to (artist of current track as text)
          set tAlbum to (album of current track as text)
          set tArt to ""
          try
            set tArt to (artwork url of current track as text)
          end try
          set tUrl to ""
          try
            set tUrl to (spotify url of current track as text)
          end try
          set tDur to (duration of current track as text)
          return pState & "${sep}" & pVol & "${sep}" & pPos & "${sep}" & tId & "${sep}" & tName & "${sep}" & tArtist & "${sep}" & tAlbum & "${sep}" & tArt & "${sep}" & tUrl & "${sep}" & tDur
        else
          return pState & "${sep}" & pVol & "${sep}" & pPos
        end if
      end tell
    `;

    try {
      const raw = await this.runAppleScript(script);
      this.lastBridgeError = null;
      const parts = raw.split(sep);
      const playerState =
        parts[0] === "playing" || parts[0] === "paused" ? parts[0] : "stopped";
      const volume = Number((parts[1] ?? "").replace(",", ".")) || 0;
      const positionSec = Number((parts[2] ?? "").replace(",", ".")) || 0;

      if (parts.length < 10 || !parts[4]) {
        return { running: true, playerState, volume, positionSec, track: null };
      }

      const rawDur = Number((parts[9] ?? "").replace(",", ".")) || 0;
      const durationSec = rawDur > 10000 ? rawDur / 1000 : rawDur;

      return {
        running: true,
        playerState,
        volume,
        positionSec: Number(positionSec.toFixed(1)),
        track: {
          id: parts[3],
          name: parts[4],
          artist: parts[5],
          album: parts[6],
          artworkUrl: parts[7] || undefined,
          spotifyUrl: parts[8] || undefined,
          durationSec: Number(durationSec.toFixed(1)),
        },
      };
    } catch (err) {
      return this.handleStateError(err);
    }
  }

  async setVolume(volume: number): Promise<void> {
    this.lastVolumeMutationAtMs = Date.now();
    const clamped = Math.max(0, Math.min(100, Math.round(volume)));
    if (process.platform === "darwin" && !this.disposed) {
      try {
        await this.callWorker<boolean>("setVolume", { volume: clamped });
        return;
      } catch {
        // Fallback to one-shot AppleScript
      }
    }
    await this.runAppleScript(
      `if application "Spotify" is running then tell application "Spotify" to set sound volume to ${clamped}`
    );
  }

  async control(action: "playpause" | "next" | "previous"): Promise<void> {
    if (process.platform === "darwin" && !this.disposed) {
      try {
        await this.callWorker<boolean>("control", { action });
        return;
      } catch {
        // Fallback to one-shot AppleScript
      }
    }
    const running = await this.isSpotifyRunning();
    if (!running) return;
    const cmd =
      action === "next"
        ? "next track"
        : action === "previous"
          ? "previous track"
          : "playpause";
    await this.runAppleScript(`tell application "Spotify" to ${cmd}`);
  }

  async rampVolume(
    fromVol: number,
    toVol: number,
    durationMs: number,
    curve: "easeOut" | "easeInOut"
  ): Promise<void> {
    this.lastVolumeMutationAtMs = Date.now();
    const steps = Math.max(4, Math.round(durationMs / 50));
    const stepDelay = (durationMs / steps / 1000).toFixed(3);
    const targets: number[] = [];

    for (let i = 1; i <= steps; i++) {
      const t = i / steps;
      const eased =
        curve === "easeOut"
          ? 1 - Math.pow(1 - t, 3)
          : t < 0.5
            ? 4 * t * t * t
            : 1 - Math.pow(-2 * t + 2, 3) / 2;
      const v = Math.max(
        0,
        Math.min(100, Math.round(fromVol + (toVol - fromVol) * eased))
      );
      if (targets[targets.length - 1] !== v) targets.push(v);
    }
    if (targets[targets.length - 1] !== toVol) {
      targets.push(Math.max(0, Math.min(100, Math.round(toVol))));
    }

    const lines = targets.map(
      (v, idx) =>
        `set sound volume to ${v}${idx < targets.length - 1 ? `\ndelay ${stepDelay}` : ""}`
    );
    const script = `tell application "Spotify"\n${lines.join("\n")}\nend tell`;

    this.cancelActiveRamp();
    await new Promise<void>((resolve) => {
      const proc = spawn("osascript", ["-e", script], { stdio: "ignore" });
      this.activeRampProc = proc;
      const done = () => {
        if (this.activeRampProc === proc) {
          this.activeRampProc = null;
        }
        this.lastVolumeMutationAtMs = Date.now();
        resolve();
      };
      proc.on("error", done);
      proc.on("close", done);
    });
  }

  /**
   * Stops the current DJ voice immediately WITHOUT popping Spotify volume back to 100%,
   * used when seamlessly handing off directly into an already-preloaded next track.
   */
  interruptVoiceKeepDuck(): void {
    this.broadcastToken++;
    this.preDuckInProgress = false;
    this.clearPreDuckTimer();
    this.cancelActiveRamp();
    this.cancelActiveVoice();
  }

  /**
   * Gently pre-ducks Spotify right before a natural end-of-track transition into
   * a preloaded next song, claiming broadcastToken BEFORE any await so concurrent
   * manual skips or Listen presses always supersede cleanly.
   */
  async preDuckForNextTrack(opts: {
    duckingEnabled: boolean;
    duckingRatio: number;
    duckDownMs: number;
    knownState?: SpotifyState;
    knownStateAtMs?: number;
  }): Promise<void> {
    if (!opts.duckingEnabled || opts.duckingRatio >= 0.99) return;
    if (this.isDuckedOrActive()) return;

    const myToken = ++this.broadcastToken;
    this.preDuckInProgress = true;
    this.clearPreDuckTimer();

    try {
      const state = await this.resolveFreshPlaybackState(opts.knownState, opts.knownStateAtMs);
      if (myToken !== this.broadcastToken || state.transientError) return;
      if (!state.running || state.playerState !== "playing") return;

      const originalVol = state.volume;
      const duckVol = Math.max(
        15,
        Math.min(originalVol, Math.round(originalVol * opts.duckingRatio))
      );
      if (originalVol <= duckVol) return;

      this.savedVolumeForRecovery = originalVol;
      this.lastVolumeMutationAtMs = Date.now();

      // Watchdog: restore volume smoothly if the track never switches (e.g. Repeat One)
      this.preDuckTimer = setTimeout(() => {
        if (this.broadcastToken === myToken && this.savedVolumeForRecovery !== null) {
          void this.stopPlayback();
        }
      }, 4500);

      await this.rampVolume(originalVol, duckVol, opts.duckDownMs, "easeOut");
    } finally {
      if (myToken === this.broadcastToken) {
        this.preDuckInProgress = false;
      }
    }
  }

  private async resolveFreshPlaybackState(
    knownState?: SpotifyState,
    knownStateAtMs?: number
  ): Promise<SpotifyState & { transientError?: boolean }> {
    if (
      knownState &&
      knownStateAtMs &&
      Date.now() - knownStateAtMs < 250 &&
      knownStateAtMs > this.lastVolumeMutationAtMs
    ) {
      return knownState;
    }
    return await this.getPlaybackState();
  }

  /**
   * Stops the voice at once and eases the music back up over `fadeMs` (the same 0.8s
   * as a natural ending), so Stop never makes the music jump.
   */
  async stopPlayback(fadeMs = 800): Promise<void> {
    const myToken = ++this.broadcastToken;
    this.preDuckInProgress = false;
    this.clearPreDuckTimer();
    this.cancelActiveRamp();
    this.cancelActiveVoice();

    const restoreTo = this.savedVolumeForRecovery;
    if (restoreTo !== null && fadeMs > 0) {
      try {
        const state = await this.getPlaybackState();
        if (myToken !== this.broadcastToken) return;
        if (state.running && !state.transientError && state.volume < restoreTo) {
          this.setDucking({ active: true, phase: "restoring", originalVolume: restoreTo });
          await this.rampVolume(state.volume, restoreTo, fadeMs, "easeInOut");
        }
      } catch {
        // Fall through to the hard restore below
      }
      // A newer broadcast took over mid-fade; it keeps savedVolumeForRecovery as the true original.
      if (myToken !== this.broadcastToken) return;
    }
    await this.emergencyRestore();
  }

  async emergencyRestore(): Promise<void> {
    this.clearPreDuckTimer();
    this.cancelActiveRamp();
    if (this.savedVolumeForRecovery !== null) {
      const vol = this.savedVolumeForRecovery;
      this.savedVolumeForRecovery = null;
      try {
        await this.setVolume(vol);
      } catch {
        // Ignore recovery errors if Spotify quit
      }
    }
    this.setDucking({ active: false, phase: "idle" });
  }

  private playLocalFile(audioPath: string): Promise<void> {
    return new Promise((resolve, reject) => {
      const proc = spawn("afplay", [audioPath], { stdio: "ignore" });
      this.activePlayback = proc;
      proc.on("error", (err) => {
        if (this.activePlayback === proc) this.activePlayback = null;
        reject(err);
      });
      proc.on("close", () => {
        if (this.activePlayback === proc) this.activePlayback = null;
        resolve();
      });
    });
  }

  /**
   * Smoothly ducks Spotify's internal volume, plays local DJ voice clip via afplay,
   * and eases Spotify volume back to its original level.
   * Preserves existing ducked state when seamlessly handing off from a previous
   * broadcast or pre-duck so Spotify never spikes back to 100% between tracks.
   */
  async broadcastOverSpotify(
    audioPath: string,
    opts: {
      duckingEnabled: boolean;
      duckingRatio: number;
      duckDownMs: number;
      duckUpMs: number;
      noteId?: string;
      durationSec?: number;
      sentenceTimings?: SentenceTiming[];
      knownState?: SpotifyState;
      knownStateAtMs?: number;
    }
  ): Promise<void> {
    const myToken = ++this.broadcastToken;
    this.preDuckInProgress = false;
    this.clearPreDuckTimer();
    this.cancelActiveRamp();
    this.cancelActiveVoice();

    const state = await this.resolveFreshPlaybackState(opts.knownState, opts.knownStateAtMs);
    if (myToken !== this.broadcastToken) return;

    const shouldDuck =
      opts.duckingEnabled &&
      opts.duckingRatio < 0.99 &&
      state.running &&
      state.playerState === "playing";

    // Preserve true un-ducked original volume if we arrived here already ducked
    const originalVol = this.savedVolumeForRecovery ?? state.volume;
    const duckVol = Math.max(
      15,
      Math.min(originalVol, Math.round(originalVol * opts.duckingRatio))
    );

    try {
      if (shouldDuck && originalVol > duckVol) {
        this.savedVolumeForRecovery = originalVol;
        this.setDucking({
          active: true,
          phase: "ducking_down",
          originalVolume: originalVol,
          duckedVolume: duckVol,
        });

        // If already near target duck volume (seamless handoff / pre-duck), skip long ramp
        if (state.volume > duckVol + 3) {
          await this.rampVolume(state.volume, duckVol, opts.duckDownMs, "easeOut");
          if (myToken !== this.broadcastToken) return;
          await new Promise((r) => setTimeout(r, 90));
        } else {
          await new Promise((r) => setTimeout(r, 70));
        }
        if (myToken !== this.broadcastToken) return;
      } else if (!shouldDuck && this.savedVolumeForRecovery !== null) {
        // User disabled ducking mid-session: restore cleanly before speaking
        const restoreTo = this.savedVolumeForRecovery;
        this.savedVolumeForRecovery = null;
        await this.setVolume(restoreTo).catch(() => {});
      }

      this.setDucking({
        active: true,
        phase: "speaking",
        originalVolume: shouldDuck ? originalVol : undefined,
        duckedVolume: shouldDuck ? duckVol : undefined,
        speakingNoteId: opts.noteId,
        speakingStartedAtMs: Date.now(),
        speakingDurationSec: opts.durationSec,
        sentenceTimings: opts.sentenceTimings,
      });

      await this.playLocalFile(audioPath);
      if (myToken !== this.broadcastToken) return;

      if (shouldDuck && this.savedVolumeForRecovery !== null) {
        await new Promise((r) => setTimeout(r, 130));
        if (myToken !== this.broadcastToken) return;
        this.setDucking({
          active: true,
          phase: "restoring",
          originalVolume: originalVol,
          duckedVolume: duckVol,
        });
        await this.rampVolume(duckVol, originalVol, opts.duckUpMs, "easeInOut");
        if (myToken !== this.broadcastToken) return;
        this.savedVolumeForRecovery = null;
      }
    } finally {
      // Only clean up if no newer broadcast/stop has superseded this one
      if (myToken === this.broadcastToken) {
        if (this.savedVolumeForRecovery !== null) {
          await this.emergencyRestore();
        } else {
          this.setDucking({ active: false, phase: "idle" });
        }
      }
    }
  }
}
