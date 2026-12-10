import crypto from "node:crypto";
import type { SpotifyTrack } from "../shared/types.js";
import type { SidebandDB } from "./db.js";

const SPOTIFY_AUTH_URL = "https://accounts.spotify.com/authorize";
const SPOTIFY_TOKEN_URL = "https://accounts.spotify.com/api/token";
const SPOTIFY_SCOPES = "user-read-playback-state user-read-currently-playing";

function base64Url(buf: Buffer): string {
  return buf
    .toString("base64")
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/g, "");
}

interface PendingSpotifyPkce {
  verifier: string;
  clientId: string;
  redirectUri: string;
  createdAt: number;
}

export class SpotifyQueueClient {
  private db: SidebandDB;
  private pending = new Map<string, PendingSpotifyPkce>();
  private refreshInFlight: Promise<string | null> | null = null;

  constructor(db: SidebandDB) {
    this.db = db;
  }

  createAuthorizationUrl(
    clientId: string,
    redirectUri: string
  ): { authUrl: string; state: string } {
    const verifier = base64Url(crypto.randomBytes(48));
    const challenge = base64Url(
      crypto.createHash("sha256").update(verifier).digest()
    );
    const state = base64Url(crypto.randomBytes(18));

    this.pending.set(state, {
      verifier,
      clientId: clientId.trim(),
      redirectUri,
      createdAt: Date.now(),
    });

    const params = new URLSearchParams({
      response_type: "code",
      client_id: clientId.trim(),
      scope: SPOTIFY_SCOPES,
      redirect_uri: redirectUri,
      code_challenge_method: "S256",
      code_challenge: challenge,
      state,
    });

    return { authUrl: `${SPOTIFY_AUTH_URL}?${params.toString()}`, state };
  }

  async handleCallback(code: string, state: string): Promise<void> {
    const entry = this.pending.get(state);
    if (!entry) throw new Error("Invalid or expired Spotify OAuth state.");
    this.pending.delete(state);

    const body = new URLSearchParams({
      grant_type: "authorization_code",
      client_id: entry.clientId,
      code,
      redirect_uri: entry.redirectUri,
      code_verifier: entry.verifier,
    });

    const res = await fetch(SPOTIFY_TOKEN_URL, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: body.toString(),
      signal: AbortSignal.timeout(8000),
    });
    if (!res.ok) {
      throw new Error(`Spotify token exchange failed (${res.status})`);
    }
    const data = (await res.json()) as {
      access_token: string;
      refresh_token?: string;
      expires_in?: number;
    };

    this.db.saveOAuthToken({
      provider: "spotify",
      accessToken: data.access_token,
      refreshToken: data.refresh_token,
      expiresAt: data.expires_in ? Date.now() + data.expires_in * 1000 : undefined,
      clientId: entry.clientId,
      updatedAt: new Date().toISOString(),
    });
  }

  private async getValidToken(): Promise<string | null> {
    const token = this.db.getOAuthToken("spotify");
    if (!token) return null;

    const now = Date.now();
    const expired = Boolean(token.expiresAt && token.expiresAt <= now);
    const expiringSoon = Boolean(token.expiresAt && token.expiresAt - now < 90_000);

    if (expiringSoon && token.refreshToken && token.clientId) {
      if (!this.refreshInFlight) {
        const refreshTok = token.refreshToken;
        const clientId = token.clientId;
        this.refreshInFlight = (async () => {
          try {
            const body = new URLSearchParams({
              grant_type: "refresh_token",
              client_id: clientId,
              refresh_token: refreshTok,
            });
            const res = await fetch(SPOTIFY_TOKEN_URL, {
              method: "POST",
              headers: { "Content-Type": "application/x-www-form-urlencoded" },
              body: body.toString(),
              signal: AbortSignal.timeout(6000),
            });
            if (res.ok) {
              const data = (await res.json()) as {
                access_token: string;
                refresh_token?: string;
                expires_in?: number;
              };
              this.db.saveOAuthToken({
                provider: "spotify",
                accessToken: data.access_token,
                refreshToken: data.refresh_token ?? refreshTok,
                expiresAt: data.expires_in ? Date.now() + data.expires_in * 1000 : undefined,
                clientId,
                updatedAt: new Date().toISOString(),
              });
              return data.access_token;
            }
          } catch {
            // Network offline / wake-from-sleep timeout — swallow cleanly
          }
          return expired ? null : token.accessToken;
        })().finally(() => {
          this.refreshInFlight = null;
        });
      }
      return await this.refreshInFlight;
    }

    return expired ? null : token.accessToken;
  }

  async fetchUpcomingQueue(limit = 3): Promise<SpotifyTrack[]> {
    try {
      const accessToken = await this.getValidToken();
      if (!accessToken) return [];

      const res = await fetch("https://api.spotify.com/v1/me/player/queue", {
        headers: { Authorization: `Bearer ${accessToken}` },
        signal: AbortSignal.timeout(5000),
      });
      if (!res.ok) return [];
      const data = (await res.json()) as {
        queue?: Array<{
          id?: string;
          name?: string;
          uri?: string;
          duration_ms?: number;
          artists?: Array<{ name: string }>;
          album?: {
            name?: string;
            release_date?: string;
            images?: Array<{ url: string }>;
          };
        }>;
      };

      const items = data.queue ?? [];
      const unique: SpotifyTrack[] = [];
      const seen = new Set<string>();

      for (const item of items) {
        if (!item.name || !item.artists?.length) continue;
        // Match macOS Spotify AppleScript (`artist of current track` returns primary artist)
        const artist = item.artists[0].name;
        const key = `${artist.toLowerCase()}::${item.name.toLowerCase()}`;
        if (seen.has(key)) continue;
        seen.add(key);

        const yearMatch = item.album?.release_date?.match(/^(\d{4})/);
        unique.push({
          id: item.id ?? key,
          name: item.name,
          artist,
          album: item.album?.name ?? "",
          artworkUrl: item.album?.images?.[0]?.url,
          spotifyUrl: item.uri,
          durationSec: Math.round((item.duration_ms ?? 0) / 1000),
          year: yearMatch ? Number(yearMatch[1]) : undefined,
        });
        if (unique.length >= limit) break;
      }

      return unique;
    } catch {
      return [];
    }
  }

  disconnect(): void {
    this.db.deleteOAuthToken("spotify");
  }
}
