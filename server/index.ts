import { execFile } from "node:child_process";
import { chmodSync, createReadStream, existsSync, mkdirSync, statSync } from "node:fs";
import http, { type IncomingMessage, type ServerResponse } from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";
import type { AppSettings, VoiceId } from "../shared/types.js";
import { ChatGptAuth } from "./chatgpt-auth.js";
import { ChatService } from "./chat-service.js";
import { SidebandDB } from "./db.js";
import { RadioEngine } from "./radio-engine.js";
import { ResearchPipeline } from "./research-pipeline.js";
import { SpotifyBridge } from "./spotify-bridge.js";
import { SpotifyQueueClient } from "./spotify-queue.js";
import { TtsService } from "./tts-service.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PROJECT_ROOT =
  path.basename(__dirname) === "server" && path.basename(path.dirname(__dirname)) === "dist"
    ? path.resolve(__dirname, "../..")
    : path.resolve(__dirname, "..");
const HOST = process.env.SIDEBAND_HOST || "127.0.0.1";
const PORT = Number(process.env.SIDEBAND_PORT || "47821");
const DATA_DIR =
  process.env.SIDEBAND_DATA_DIR || path.join(PROJECT_ROOT, ".sideband-data");
const AUDIO_DIR = path.join(DATA_DIR, "audio");
const DB_PATH = path.join(DATA_DIR, "sideband.sqlite");
const WEB_DIST_DIR = path.resolve(PROJECT_ROOT, "dist", "web");
const MAX_JSON_BODY_BYTES = 1024 * 1024; // 1 MiB
export const SIDEBAND_API_VERSION = "2026-12-10-v19";
const VOICE_PREVIEW_SAMPLE =
  "You're tuned into Liner Notes. Here's the story behind the track playing now.";

const MIME_MAP: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".json": "application/json; charset=utf-8",
  ".mp3": "audio/mpeg",
  ".wav": "audio/wav",
  ".woff2": "font/woff2",
  ".woff": "font/woff",
};

export function escapeHtml(input: string): string {
  return input
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

export function isAllowedHost(hostHeader: string | undefined, port: number): boolean {
  if (!hostHeader) return true;
  const h = hostHeader.trim().toLowerCase();
  return h === `127.0.0.1:${port}` || h === `localhost:${port}` || h === "127.0.0.1" || h === "localhost";
}

const corsOriginCache = new Map<number, Set<string>>();

export function getAllowedCorsOrigin(originHeader: string | undefined, port: number): string | null {
  if (!originHeader) return null;
  let allowed = corsOriginCache.get(port);
  if (!allowed) {
    allowed = new Set([
      "tauri://localhost",
      "http://tauri.localhost",
      "https://tauri.localhost",
      "http://127.0.0.1:47820",
      "http://localhost:47820",
      `http://127.0.0.1:${port}`,
      `http://localhost:${port}`,
    ]);
    corsOriginCache.set(port, allowed);
  }
  const o = originHeader.trim().toLowerCase();
  return allowed.has(o) ? originHeader.trim() : null;
}

export function renderOAuthResultPage(opts: {
  ok: boolean;
  title: string;
  message: string;
}): string {
  const safeTitle = escapeHtml(opts.title);
  const safeMessage = escapeHtml(opts.message);
  const accentRule = opts.ok ? "#3b7a4b" : "#c2412d";
  return `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>${safeTitle} — Liner Notes</title>
  <style>
    :root {
      --desk: #a8c8bb;
      --paper: #f8f5ee;
      --ink: #2a2420;
      --soft: #4a423b;
      --dot: rgba(42, 36, 32, 0.07);
      --shadow: rgba(42, 36, 32, 0.85);
    }
    @media (prefers-color-scheme: dark) {
      :root {
        --desk: #171a18;
        --paper: #22201c;
        --ink: #ebe4d6;
        --soft: #c5bdb0;
        --dot: rgba(235, 228, 214, 0.05);
        --shadow: rgba(0, 0, 0, 0.72);
      }
    }
    body {
      margin: 0;
      min-height: 100vh;
      display: grid;
      place-items: center;
      padding: 20px;
      background:
        radial-gradient(var(--dot) 1px, transparent 0),
        var(--desk);
      background-size: 14px 14px, 100% 100%;
      color: var(--ink);
      font-family: "Iowan Old Style", Georgia, serif;
    }
    .card {
      max-width: 400px;
      width: 100%;
      background: var(--paper);
      border: 2px solid var(--ink);
      border-radius: 10px 14px 12px 11px;
      box-shadow: 4px 5px 0 var(--shadow);
      padding: 22px 24px 24px;
    }
    .brand {
      font-size: 13px;
      font-style: italic;
      opacity: 0.68;
      margin-bottom: 10px;
    }
    h1 {
      margin: 0 0 12px;
      padding-bottom: 10px;
      border-bottom: 1.75px solid ${accentRule};
      font-size: 20px;
      line-height: 1.25;
    }
    p {
      margin: 0;
      font-family: -apple-system, BlinkMacSystemFont, sans-serif;
      font-size: 14px;
      line-height: 1.6;
      color: var(--soft);
    }
  </style>
</head>
<body>
  <main class="card">
    <div class="brand">Liner Notes</div>
    <h1>${safeTitle}</h1>
    <p>${safeMessage}</p>
  </main>
</body>
</html>`;
}

export function toUserFriendlyError(err: unknown): string {
  const raw = err instanceof Error ? err.message : String(err ?? "");
  const lower = raw.toLowerCase();

  if (lower.includes("401") || lower.includes("unauthorized") || lower.includes("invalid_grant")) {
    return "Session expired — sign in with ChatGPT again in Settings.";
  }
  if (lower.includes("429") || lower.includes("rate limit") || lower.includes("quota")) {
    return "Couldn’t look up the story right now — try refreshing in a moment.";
  }
  if (lower.includes("fish audio") || lower.includes("synthesis")) {
    return "Couldn’t prepare the voice for this story.";
  }
  if (lower.includes("openai") || lower.includes("responses api") || lower.includes("empty response")) {
    return "Couldn’t look up the story right now — try refreshing in a moment.";
  }
  if (lower.includes("timeout") || lower.includes("abort") || lower.includes("fetch failed") || lower.includes("enotfound")) {
    return "Couldn’t reach the network — check your connection and try again.";
  }
  if (lower.includes("payload too large")) {
    return "Request was too large.";
  }
  return "Something went wrong — please try again in a moment.";
}

function sendJson(
  res: ServerResponse,
  status: number,
  data: unknown,
  corsOrigin: string | null = null
) {
  const body = JSON.stringify(data);
  const headers: Record<string, string> = {
    "Content-Type": "application/json; charset=utf-8",
    "Cache-Control": "no-store",
  };
  if (corsOrigin) {
    headers["Access-Control-Allow-Origin"] = corsOrigin;
    headers["Vary"] = "Origin";
  }
  res.writeHead(status, headers);
  res.end(body);
}

async function readJsonBody<T>(req: IncomingMessage): Promise<T> {
  const chunks: Buffer[] = [];
  let total = 0;
  for await (const chunk of req) {
    const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
    total += buf.length;
    if (total > MAX_JSON_BODY_BYTES) {
      throw new Error("Payload too large");
    }
    chunks.push(buf);
  }
  const text = Buffer.concat(chunks).toString("utf8").trim();
  return (text ? JSON.parse(text) : {}) as T;
}

function pipeFileSafely(
  res: ServerResponse,
  filePath: string,
  opts?: { start?: number; end?: number }
) {
  const stream = createReadStream(filePath, opts);
  stream.on("error", () => {
    if (!res.headersSent) {
      res.writeHead(500);
      res.end("File read error");
    } else {
      res.destroy();
    }
  });
  stream.pipe(res);
}

export function serveAudioFile(
  req: IncomingMessage,
  res: ServerResponse,
  filePath: string,
  corsOrigin: string | null = null
) {
  let stat;
  try {
    stat = statSync(filePath);
  } catch {
    res.writeHead(404);
    res.end("Audio not found");
    return;
  }
  if (!stat.isFile() || stat.size === 0) {
    res.writeHead(404);
    res.end("Audio not found");
    return;
  }

  const ext = path.extname(filePath).toLowerCase();
  const contentType = MIME_MAP[ext] || "application/octet-stream";
  const baseHeaders: Record<string, string | number> = {
    "Content-Type": contentType,
    "Accept-Ranges": "bytes",
  };
  if (corsOrigin) {
    baseHeaders["Access-Control-Allow-Origin"] = corsOrigin;
    baseHeaders["Vary"] = "Origin";
  }

  const range = req.headers.range;
  if (range) {
    const match = /^bytes=(\d+)-(\d*)$/.exec(range.trim());
    if (!match) {
      res.writeHead(416, { "Content-Range": `bytes */${stat.size}` });
      res.end();
      return;
    }
    const start = Number(match[1]);
    const end = match[2] ? Math.min(Number(match[2]), stat.size - 1) : stat.size - 1;
    if (Number.isNaN(start) || Number.isNaN(end) || start >= stat.size || start > end) {
      res.writeHead(416, { "Content-Range": `bytes */${stat.size}` });
      res.end();
      return;
    }
    res.writeHead(206, {
      ...baseHeaders,
      "Content-Range": `bytes ${start}-${end}/${stat.size}`,
      "Content-Length": end - start + 1,
    });
    pipeFileSafely(res, filePath, { start, end });
  } else {
    res.writeHead(200, {
      ...baseHeaders,
      "Content-Length": stat.size,
    });
    pipeFileSafely(res, filePath);
  }
}

function tightenDataPermissions() {
  try {
    mkdirSync(DATA_DIR, { recursive: true, mode: 0o700 });
    chmodSync(DATA_DIR, 0o700);
    if (existsSync(DB_PATH)) {
      chmodSync(DB_PATH, 0o600);
    }
  } catch {
    // Best-effort permission hardening
  }
}

export function createSidebandServer(opts?: { port?: number; dataDir?: string }) {
  const effectivePort = opts?.port ?? PORT;
  const effectiveDataDir = opts?.dataDir ?? DATA_DIR;
  const effectiveAudioDir = path.join(effectiveDataDir, "audio");
  const effectiveDbPath = path.join(effectiveDataDir, "sideband.sqlite");

  if (!opts?.dataDir) {
    tightenDataPermissions();
  } else {
    mkdirSync(effectiveDataDir, { recursive: true, mode: 0o700 });
  }

  const db = new SidebandDB(effectiveDbPath);
  try {
    chmodSync(effectiveDbPath, 0o600);
  } catch {
    // Ignore
  }

  const tts = new TtsService({
    audioDir: effectiveAudioDir,
    getFishApiKey: () => db.getFishApiKey(),
  });
  const chatGptAuth = new ChatGptAuth(db);
  const spotifyQueue = new SpotifyQueueClient(db);
  const pipeline = new ResearchPipeline(db, chatGptAuth);
  const chatService = new ChatService(db, chatGptAuth);

  let engine: RadioEngine;
  const spotifyBridge = new SpotifyBridge(() => {
    engine?.emit();
  });

  engine = new RadioEngine({
    db,
    spotify: spotifyBridge,
    queueClient: spotifyQueue,
    pipeline,
    tts,
  });

  const activeSseClients = new Set<ServerResponse>();
  let sharedSseUnsub: (() => void) | null = null;
  let lastSseFrame: string | null = null;
  let shuttingDown = false;

  const removeSseClient = (client: ServerResponse) => {
    if (!activeSseClients.delete(client)) return;
    if (activeSseClients.size === 0 && sharedSseUnsub) {
      sharedSseUnsub();
      sharedSseUnsub = null;
      lastSseFrame = null;
    }
  };

  const ensureSseSubscription = () => {
    if (sharedSseUnsub) return;
    let initial = true;
    sharedSseUnsub = engine.subscribe((snapshot) => {
      const frame = `data: ${JSON.stringify(snapshot)}\n\n`;
      if (initial) {
        initial = false;
        lastSseFrame = frame;
        return;
      }
      if (frame === lastSseFrame) return;
      lastSseFrame = frame;
      for (const client of activeSseClients) {
        if (client.writableEnded || client.destroyed) {
          removeSseClient(client);
          continue;
        }
        try {
          client.write(frame);
        } catch {
          removeSseClient(client);
        }
      }
    });
  };

  const gracefulClose = async (exitAfter: boolean) => {
    if (shuttingDown) return;
    shuttingDown = true;
    if (sharedSseUnsub) {
      sharedSseUnsub();
      sharedSseUnsub = null;
    }
    lastSseFrame = null;
    for (const client of activeSseClients) {
      try {
        client.end();
      } catch {
        // Ignore
      }
    }
    activeSseClients.clear();
    await engine.stopBroadcast().catch(() => {});
    engine.stop();
    try {
      db.close();
    } catch {
      // Already closed
    }
    server.close();
    if (exitAfter) {
      process.exit(0);
    }
  };

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url || "/", `http://${HOST}:${effectivePort}`);
    const pathname = url.pathname;

    // Protect loopback daemon against DNS rebinding
    if (!isAllowedHost(req.headers.host, effectivePort)) {
      res.writeHead(403, { "Content-Type": "text/plain" });
      res.end("Forbidden host");
      return;
    }

    const rawOrigin = req.headers.origin;
    const corsOrigin = getAllowedCorsOrigin(rawOrigin, effectivePort);

    // Reject cross-origin requests from untrusted browser tabs
    if (rawOrigin && !corsOrigin) {
      res.writeHead(403, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify({ error: "Forbidden origin" }));
      return;
    }

    if (req.method === "OPTIONS") {
      const headers: Record<string, string> = {
        "Access-Control-Allow-Methods": "GET,POST,PATCH,DELETE,OPTIONS",
        "Access-Control-Allow-Headers": "Content-Type",
      };
      if (corsOrigin) {
        headers["Access-Control-Allow-Origin"] = corsOrigin;
        headers["Vary"] = "Origin";
      }
      res.writeHead(204, headers);
      res.end();
      return;
    }

    try {
      // SSE Live State Stream
      if (req.method === "GET" && pathname === "/api/events") {
        const headers: Record<string, string> = {
          "Content-Type": "text/event-stream",
          "Cache-Control": "no-cache",
          Connection: "keep-alive",
        };
        if (corsOrigin) {
          headers["Access-Control-Allow-Origin"] = corsOrigin;
          headers["Vary"] = "Origin";
        }
        res.writeHead(200, headers);
        activeSseClients.add(res);
        ensureSseSubscription();

        const initialFrame = `data: ${JSON.stringify(engine.getEventSnapshot())}\n\n`;
        lastSseFrame = initialFrame;
        try {
          res.write(initialFrame);
        } catch {
          removeSseClient(res);
          return;
        }

        const cleanup = () => removeSseClient(res);
        req.on("close", cleanup);
        res.on("error", cleanup);
        return;
      }

      if (req.method === "GET" && pathname === "/api/health") {
        sendJson(
          res,
          200,
          { ok: true, apiVersion: SIDEBAND_API_VERSION, pid: process.pid },
          corsOrigin
        );
        return;
      }

      if (req.method === "POST" && pathname === "/api/shutdown") {
        res.writeHead(200, {
          "Content-Type": "application/json; charset=utf-8",
          "Cache-Control": "no-store",
        });
        res.end(JSON.stringify({ ok: true }), () => {
          void gracefulClose(true);
        });
        return;
      }

      if (req.method === "GET" && pathname === "/api/state") {
        sendJson(res, 200, engine.getSnapshot(), corsOrigin);
        return;
      }

      if (req.method === "PATCH" && pathname === "/api/settings") {
        const body = await readJsonBody<
          Partial<AppSettings> & { openAiApiKey?: string | null; fishApiKey?: string | null }
        >(req);
        if (body.openAiApiKey !== undefined) {
          db.setOpenAiApiKey(body.openAiApiKey);
        }
        if (body.fishApiKey !== undefined) {
          db.setFishApiKey(body.fishApiKey);
        }
        const updated = db.updateSettings(body);
        if (body.openAiApiKey) {
          engine.onAuthUpdated();
        } else {
          engine.emit();
        }
        sendJson(res, 200, updated, corsOrigin);
        return;
      }

      if (req.method === "POST" && pathname === "/api/broadcast/select") {
        const { id } = await readJsonBody<{ id: string }>(req);
        const note = engine.selectNoteById(id);
        if (!note) {
          sendJson(res, 404, { error: "Broadcast note not found" }, corsOrigin);
          return;
        }
        sendJson(res, 200, note, corsOrigin);
        return;
      }

      if (req.method === "POST" && pathname === "/api/broadcast/live") {
        const note = engine.returnToLiveTrack();
        sendJson(res, 200, { ok: true, note }, corsOrigin);
        return;
      }

      if (req.method === "POST" && pathname === "/api/broadcast/play") {
        const { id } = await readJsonBody<{ id?: string }>(req);
        const target = id ? engine.selectNoteById(id) : engine.getEventSnapshot().currentNote;
        if (!target) {
          sendJson(res, 404, { error: "No broadcast note selected" }, corsOrigin);
          return;
        }
        void engine.playNoteOverMac(target);
        sendJson(res, 200, { ok: true, id: target.id }, corsOrigin);
        return;
      }

      if (req.method === "POST" && pathname === "/api/broadcast/stop") {
        await engine.stopBroadcast();
        sendJson(res, 200, { ok: true }, corsOrigin);
        return;
      }

      if (req.method === "POST" && pathname === "/api/broadcast/refresh") {
        const note = await engine.refreshCurrentTrack();
        sendJson(res, 200, { ok: Boolean(note), note }, corsOrigin);
        return;
      }

      if (req.method === "POST" && pathname === "/api/broadcast/resynth") {
        const body = await readJsonBody<{ voiceId?: VoiceId; speed?: number }>(req);
        const settings = db.getSettings();
        const note = await engine.resynthesizeCurrentNote(
          body.voiceId ?? settings.voiceId,
          body.speed ?? settings.voiceSpeed
        );
        sendJson(res, 200, { ok: Boolean(note), note }, corsOrigin);
        return;
      }

      if (req.method === "POST" && pathname === "/api/voice/preview") {
        const body = await readJsonBody<{ voiceId?: VoiceId; speed?: number }>(req);
        const settings = db.getSettings();
        const voiceId = body.voiceId ?? settings.voiceId;
        const speed = body.speed ?? settings.voiceSpeed;
        const synth = await tts.synthesize(VOICE_PREVIEW_SAMPLE, voiceId, speed);
        if (!synth) {
          sendJson(
            res,
            503,
            { ok: false, error: "Connect Fish Audio in Settings to hear the voice." },
            corsOrigin
          );
          return;
        }
        sendJson(
          res,
          200,
          { ok: true, voiceId, audioUrl: synth.audioUrl, durationSec: synth.durationSec },
          corsOrigin
        );
        return;
      }

      if (req.method === "POST" && pathname === "/api/open-url") {
        const { url: targetUrl } = await readJsonBody<{ url?: string }>(req);
        if (!targetUrl || !/^https?:\/\//i.test(targetUrl)) {
          sendJson(res, 400, { error: "Only http(s) URLs are allowed" }, corsOrigin);
          return;
        }
        if (process.platform === "darwin") {
          execFile("open", [targetUrl], () => {});
        }
        sendJson(res, 200, { ok: true, openedExternally: process.platform === "darwin" }, corsOrigin);
        return;
      }

      if (req.method === "POST" && pathname === "/api/chat") {
        const { question } = await readJsonBody<{ question: string }>(req);
        const current = engine.getEventSnapshot().currentNote;
        if (!current) {
          sendJson(res, 400, { error: "No active track note" }, corsOrigin);
          return;
        }
        if (!question?.trim()) {
          sendJson(res, 400, { error: "Question is required" }, corsOrigin);
          return;
        }
        const reply = await chatService.askAboutTrack(current, question);
        engine.emit();
        sendJson(res, 200, reply, corsOrigin);
        return;
      }

      // Sign in with ChatGPT OAuth 2.0 + PKCE (127.0.0.1 loopback)
      if (req.method === "POST" && pathname === "/oauth/chatgpt/start") {
        const callbackUrl = `http://${HOST}:${effectivePort}/oauth/chatgpt/callback`;
        const { authUrl } = await chatGptAuth.createAuthorizationUrl(callbackUrl);
        if (process.platform === "darwin") {
          execFile("open", [authUrl], () => {});
        }
        sendJson(
          res,
          200,
          { authUrl, callbackUrl, openedExternally: process.platform === "darwin" },
          corsOrigin
        );
        return;
      }

      if (req.method === "GET" && pathname === "/oauth/chatgpt/callback") {
        const code = url.searchParams.get("code");
        const state = url.searchParams.get("state");
        const returnedClientId = url.searchParams.get("client_id");
        const err = url.searchParams.get("error_description") || url.searchParams.get("error");
        if (err || !code || !state) {
          res.writeHead(400, { "Content-Type": "text/html; charset=utf-8" });
          res.end(
            renderOAuthResultPage({
              ok: false,
              title: "Couldn’t finish sign-in",
              message:
                err === "access_denied"
                  ? "Sign-in was canceled. Return to Liner Notes whenever you want to try again."
                  : "Return to Liner Notes and try signing in again.",
            })
          );
          return;
        }
        try {
          const { email } = await chatGptAuth.handleCallback(code, state, returnedClientId);
          engine.onAuthUpdated();
          res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
          res.end(
            renderOAuthResultPage({
              ok: true,
              title: "Signed in",
              message: `ChatGPT is connected${email ? ` (${email})` : ""}. You can close this tab and return to Liner Notes.`,
            })
          );
        } catch (callbackErr) {
          console.error("[sideband] ChatGPT OAuth callback failed:", callbackErr);
          res.writeHead(400, { "Content-Type": "text/html; charset=utf-8" });
          res.end(
            renderOAuthResultPage({
              ok: false,
              title: "Sign-in link expired",
              message: "Return to Liner Notes and try signing in again.",
            })
          );
        }
        return;
      }

      if (req.method === "POST" && pathname === "/oauth/chatgpt/signout") {
        chatGptAuth.signOut();
        engine.emit();
        sendJson(res, 200, { ok: true }, corsOrigin);
        return;
      }

      // Optional Spotify Web API Queue OAuth
      if (req.method === "POST" && pathname === "/oauth/spotify/start") {
        const { clientId } = await readJsonBody<{ clientId: string }>(req);
        if (!clientId?.trim()) {
          sendJson(res, 400, { error: "Paste your Spotify Client ID to continue." }, corsOrigin);
          return;
        }
        db.setSetting("spotify_client_id", clientId.trim());
        const callbackUrl = `http://${HOST}:${effectivePort}/oauth/spotify/callback`;
        const { authUrl } = spotifyQueue.createAuthorizationUrl(clientId, callbackUrl);
        if (process.platform === "darwin") {
          execFile("open", [authUrl], () => {});
        }
        sendJson(
          res,
          200,
          { authUrl, callbackUrl, openedExternally: process.platform === "darwin" },
          corsOrigin
        );
        return;
      }

      if (req.method === "GET" && pathname === "/oauth/spotify/callback") {
        const code = url.searchParams.get("code");
        const state = url.searchParams.get("state");
        const err = url.searchParams.get("error");
        if (err || !code || !state) {
          res.writeHead(400, { "Content-Type": "text/html; charset=utf-8" });
          res.end(
            renderOAuthResultPage({
              ok: false,
              title: err === "access_denied" ? "Spotify connection canceled" : "Couldn’t connect Spotify",
              message:
                err === "access_denied"
                  ? "No worries — you can connect Spotify Queue anytime from Settings."
                  : "Return to Liner Notes and try connecting again.",
            })
          );
          return;
        }
        try {
          await spotifyQueue.handleCallback(code, state);
          engine.onAuthUpdated();
          res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
          res.end(
            renderOAuthResultPage({
              ok: true,
              title: "Spotify connected",
              message:
                "Liner Notes will have each story ready before the next song starts. You can close this tab and return to Liner Notes.",
            })
          );
        } catch (callbackErr) {
          console.error("[sideband] Spotify OAuth callback failed:", callbackErr);
          res.writeHead(400, { "Content-Type": "text/html; charset=utf-8" });
          res.end(
            renderOAuthResultPage({
              ok: false,
              title: "Couldn’t connect Spotify",
              message: "The authorization link expired or was rejected. Return to Liner Notes and try again.",
            })
          );
        }
        return;
      }

      if (req.method === "POST" && pathname === "/oauth/spotify/disconnect") {
        spotifyQueue.disconnect();
        engine.onSpotifyDisconnected();
        sendJson(res, 200, { ok: true }, corsOrigin);
        return;
      }

      // Audio file serving
      if (req.method === "GET" && pathname.startsWith("/audio/")) {
        let decoded = "";
        try {
          decoded = decodeURIComponent(pathname.slice("/audio/".length));
        } catch {
          res.writeHead(400);
          res.end("Bad audio path");
          return;
        }
        const filename = path.basename(decoded);
        if (!filename || filename === "." || filename === "..") {
          res.writeHead(404);
          res.end("Audio not found");
          return;
        }
        serveAudioFile(req, res, path.join(effectiveAudioDir, filename), corsOrigin);
        return;
      }

      // Production static Web UI serving (strict path prefix boundary check)
      if (req.method === "GET" && existsSync(WEB_DIST_DIR)) {
        const rel = pathname === "/" ? "index.html" : pathname.slice(1);
        const resolvedCandidate = path.resolve(WEB_DIST_DIR, rel);
        const withinWebDir =
          resolvedCandidate === WEB_DIST_DIR ||
          resolvedCandidate.startsWith(WEB_DIST_DIR + path.sep);
        const fallbackIndex = path.join(WEB_DIST_DIR, "index.html");
        const fileToServe =
          withinWebDir && existsSync(resolvedCandidate) && statSync(resolvedCandidate).isFile()
            ? resolvedCandidate
            : fallbackIndex;
        if (existsSync(fileToServe) && statSync(fileToServe).isFile()) {
          const ext = path.extname(fileToServe);
          const headers: Record<string, string> = {
            "Content-Type": MIME_MAP[ext] || "application/octet-stream",
          };
          if (pathname.startsWith("/assets/")) {
            headers["Cache-Control"] = "public, max-age=31536000, immutable";
          }
          res.writeHead(200, headers);
          pipeFileSafely(res, fileToServe);
          return;
        }
      }

      sendJson(res, 404, { error: "Not found" }, corsOrigin);
    } catch (err) {
      console.error("[sideband] Request error:", err);
      const isPayload = err instanceof Error && err.message === "Payload too large";
      sendJson(
        res,
        isPayload ? 413 : 500,
        { error: toUserFriendlyError(err) },
        corsOrigin
      );
    }
  });

  return {
    server,
    db,
    engine,
    tts,
    start: async () => {
      await new Promise<void>((resolve) => {
        server.listen(effectivePort, HOST, () => {
          console.log(`[sideband] Daemon listening on http://${HOST}:${effectivePort}`);
          resolve();
        });
      });
      engine.start();
    },
    close: () => {
      void gracefulClose(false);
    },
  };
}

// Run directly when executed as main entry
const isMain =
  process.argv[1] &&
  path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isMain) {
  const app = createSidebandServer();
  const shutdown = () => {
    app.close();
    setTimeout(() => process.exit(0), 2500).unref();
  };
  process.once("SIGINT", shutdown);
  process.once("SIGTERM", shutdown);
  void app.start();
}
