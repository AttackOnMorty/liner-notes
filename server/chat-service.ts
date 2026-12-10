import crypto from "node:crypto";
import type { BroadcastNote, ChatMessage } from "../shared/types.js";
import type { ChatGptAuth } from "./chatgpt-auth.js";
import type { SidebandDB } from "./db.js";
import { callOpenAiResponses } from "./research-pipeline.js";

const CHAT_SYSTEM_PROMPT = `You are the host of Liner Notes, a calm, knowledgeable independent music radio host chatting quietly with a listener.
- Keep answers concise (2-5 sentences), grounded, warm, and dry—never peppy, zero exclamation marks.
- Prioritize verified facts from the provided Fact Sheet and live web search results.
- Never invent studio credits, sample origins, or quotes. If something isn't verified, say so plainly.
- Answer in English by default (or match the listener's language if they write in Chinese, while keeping the same calm radio tone).`;

export class ChatService {
  private db: SidebandDB;
  private auth: ChatGptAuth;

  constructor(db: SidebandDB, auth: ChatGptAuth) {
    this.db = db;
    this.auth = auth;
  }

  async askAboutTrack(note: BroadcastNote, question: string): Promise<ChatMessage> {
    const trimmed = question.trim();
    const userMsg: ChatMessage = {
      id: `msg-${crypto.randomUUID().slice(0, 10)}`,
      trackKey: note.trackKey,
      role: "user",
      content: trimmed,
      createdAt: new Date().toISOString(),
    };
    this.db.addChatMessage(userMsg);

    const creds = await this.auth.getValidBearerToken();
    const history = this.db.getChatMessages(note.trackKey, 10);

    if (!creds) {
      // Grounded offline response using cached verified facts + clear Sign in with ChatGPT hint
      const factBullets = note.verifiedFacts
        .map((f) => `- ${f.claim} (${f.sourceLabel})`)
        .join("\n");
      const fallbackText =
        note.verifiedFacts.length > 0
          ? `From the current liner notes for "${note.track.name}":\n${factBullets}\n\nSign in with ChatGPT in Settings to ask follow-up questions.`
          : `No extra notes on file for "${note.track.name}" yet. Sign in with ChatGPT in Settings to look up more about this track.`;

      const assistantMsg: ChatMessage = {
        id: `msg-${crypto.randomUUID().slice(0, 10)}`,
        trackKey: note.trackKey,
        role: "assistant",
        content: fallbackText,
        sources: note.verifiedFacts.map((f) => ({
          label: f.sourceLabel,
          url: f.sourceUrl,
        })),
        createdAt: new Date().toISOString(),
      };
      this.db.addChatMessage(assistantMsg);
      return assistantMsg;
    }

    const recentTurns = history
      .slice(-6)
      .map((m) => `${m.role === "user" ? "Listener" : "Host"}: ${m.content}`)
      .join("\n");

    const prompt = `Current track: ${note.track.artist} — "${note.track.name}" (${note.track.album || "Unknown album"}, ${note.track.year ?? "unknown year"}).
Verified Fact Sheet:
${JSON.stringify(note.verifiedFacts, null, 2)}

Recent conversation:
${recentTurns}

Answer the listener's latest question calmly and accurately using web search when needed.`;

    let res;
    try {
      res = await callOpenAiResponses({
        bearerToken: creds.token,
        authMode: creds.mode,
        instructions: CHAT_SYSTEM_PROMPT,
        input: prompt,
        enableWebSearch: true,
      });
    } catch (err) {
      // Roll back the unanswered user message so failed requests don't leave orphaned history
      this.db.deleteChatMessage(userMsg.id);
      throw err;
    }

    const assistantMsg: ChatMessage = {
      id: `msg-${crypto.randomUUID().slice(0, 10)}`,
      trackKey: note.trackKey,
      role: "assistant",
      content: res.text.trim(),
      sources: res.urlCitations.slice(0, 3).map((c) => ({
        label: c.title,
        url: c.url,
      })),
      createdAt: new Date().toISOString(),
    };
    this.db.addChatMessage(assistantMsg);
    return assistantMsg;
  }
}
