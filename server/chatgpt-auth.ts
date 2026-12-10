import crypto from "node:crypto";
import type { SidebandDB } from "./db.js";

const OPENAI_AUTHORIZE_URL = "https://auth.openai.com/api/accounts/authorize";
const OPENAI_TOKEN_URL = "https://auth.openai.com/api/accounts/oauth/token";
const OPENAI_RESOURCE = "https://api.openai.com/v1";
const OPENAI_SCOPES =
  "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const DYNAMIC_CLIENT_ID = "dynamic_agent_client";

interface PendingPkce {
  verifier: string;
  state: string;
  clientId: string;
  redirectUri: string;
  createdAt: number;
}

function base64Url(buf: Buffer): string {
  return buf
    .toString("base64")
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/g, "");
}

function decodeJwtPayload(token: string): Record<string, unknown> | null {
  try {
    const parts = token.split(".");
    if (parts.length < 2) return null;
    const json = Buffer.from(
      parts[1].replace(/-/g, "+").replace(/_/g, "/"),
      "base64"
    ).toString("utf8");
    return JSON.parse(json) as Record<string, unknown>;
  } catch {
    return null;
  }
}

export class ChatGptAuth {
  private db: SidebandDB;
  private pending = new Map<string, PendingPkce>();
  private refreshInFlight: Promise<string> | null = null;

  constructor(db: SidebandDB) {
    this.db = db;
  }

  private getOrCreateHostId(): string {
    const existing = this.db.getSetting("chatgpt_ext_agent_host_id");
    if (existing && existing.startsWith("urn:uuid:")) return existing;
    const generated = `urn:uuid:${crypto.randomUUID()}`;
    this.db.setSetting("chatgpt_ext_agent_host_id", generated);
    return generated;
  }

  /**
   * Starts OpenAI "Sign in with ChatGPT" OAuth 2.0 + PKCE using loopback Dynamic
   * Client Registration (`dynamic_agent_client` -> issued `oaiapp_...` client_id).
   */
  createAuthorizationUrl(callbackUrl: string): { authUrl: string; state: string } {
    const verifier = base64Url(crypto.randomBytes(48));
    const challenge = base64Url(
      crypto.createHash("sha256").update(verifier).digest()
    );
    const state = base64Url(crypto.randomBytes(24));
    const nonce = base64Url(crypto.randomBytes(18));

    const savedClientId =
      this.db.getSetting("chatgpt_dynamic_client_id") || DYNAMIC_CLIENT_ID;
    const hostId = this.getOrCreateHostId();

    this.pending.set(state, {
      verifier,
      state,
      clientId: savedClientId,
      redirectUri: callbackUrl,
      createdAt: Date.now(),
    });

    for (const [k, v] of this.pending.entries()) {
      if (Date.now() - v.createdAt > 15 * 60_000) this.pending.delete(k);
    }

    const params = new URLSearchParams({
      response_type: "code",
      client_id: savedClientId,
      ext_agent_host_id: hostId,
      redirect_uri: callbackUrl,
      scope: OPENAI_SCOPES,
      resource: OPENAI_RESOURCE,
      code_challenge: challenge,
      code_challenge_method: "S256",
      state,
      nonce,
    });

    if (savedClientId === DYNAMIC_CLIENT_ID) {
      params.set("agent_name_hint", "Liner Notes");
    }

    return {
      authUrl: `${OPENAI_AUTHORIZE_URL}?${params.toString()}`,
      state,
    };
  }

  async handleCallback(
    code: string,
    state: string,
    returnedClientId?: string | null
  ): Promise<{ email?: string }> {
    const entry = this.pending.get(state);
    if (!entry) {
      throw new Error("Invalid or expired OAuth state. Please try signing in again.");
    }
    this.pending.delete(state);

    const effectiveClientId = returnedClientId?.trim() || entry.clientId;
    if (effectiveClientId && effectiveClientId !== DYNAMIC_CLIENT_ID) {
      this.db.setSetting("chatgpt_dynamic_client_id", effectiveClientId);
    }

    const body = new URLSearchParams({
      grant_type: "authorization_code",
      client_id: effectiveClientId,
      code,
      redirect_uri: entry.redirectUri,
      code_verifier: entry.verifier,
      resource: OPENAI_RESOURCE,
    });

    const res = await fetch(OPENAI_TOKEN_URL, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: body.toString(),
      signal: AbortSignal.timeout(10_000),
    });

    if (!res.ok) {
      const errText = await res.text();
      throw new Error(`ChatGPT token exchange failed (${res.status}): ${errText}`);
    }

    const tokenData = (await res.json()) as {
      access_token: string;
      refresh_token?: string;
      id_token?: string;
      expires_in?: number;
    };

    const idClaims = tokenData.id_token
      ? decodeJwtPayload(tokenData.id_token)
      : decodeJwtPayload(tokenData.access_token);
    const email =
      typeof idClaims?.email === "string" ? idClaims.email : undefined;

    this.db.saveOAuthToken({
      provider: "chatgpt",
      accessToken: tokenData.access_token,
      refreshToken: tokenData.refresh_token,
      expiresAt: tokenData.expires_in
        ? Date.now() + tokenData.expires_in * 1000
        : undefined,
      clientId: effectiveClientId,
      email,
      rawJson: JSON.stringify({ scope: OPENAI_SCOPES }),
      updatedAt: new Date().toISOString(),
    });

    return { email };
  }

  async getValidBearerToken(): Promise<{
    token: string;
    mode: "chatgpt_oauth" | "api_key";
  } | null> {
    const oauth = this.db.getOAuthToken("chatgpt");
    if (oauth) {
      const now = Date.now();
      const expired = Boolean(oauth.expiresAt && oauth.expiresAt <= now);
      const expiringSoon = Boolean(oauth.expiresAt && oauth.expiresAt - now < 120_000);

      if (expiringSoon && oauth.refreshToken) {
        try {
          const clientId =
            oauth.clientId ||
            this.db.getSetting("chatgpt_dynamic_client_id") ||
            DYNAMIC_CLIENT_ID;
          const refreshed = await this.refreshTokenSingleFlight(oauth.refreshToken, clientId);
          return { token: refreshed, mode: "chatgpt_oauth" };
        } catch (err) {
          const msg = err instanceof Error ? err.message : "";
          if (msg.includes("(400)") || msg.includes("(401)")) {
            this.db.deleteOAuthToken("chatgpt");
          } else if (!expired) {
            return { token: oauth.accessToken, mode: "chatgpt_oauth" };
          }
        }
      } else if (!expired) {
        return { token: oauth.accessToken, mode: "chatgpt_oauth" };
      }
    }

    const apiKey = this.db.getOpenAiApiKey();
    if (apiKey) {
      return { token: apiKey, mode: "api_key" };
    }

    return null;
  }

  private refreshTokenSingleFlight(refreshToken: string, clientId: string): Promise<string> {
    if (!this.refreshInFlight) {
      this.refreshInFlight = this.refreshToken(refreshToken, clientId).finally(() => {
        this.refreshInFlight = null;
      });
    }
    return this.refreshInFlight;
  }

  private async refreshToken(
    refreshToken: string,
    clientId: string
  ): Promise<string> {
    const body = new URLSearchParams({
      grant_type: "refresh_token",
      client_id: clientId,
      refresh_token: refreshToken,
      resource: OPENAI_RESOURCE,
    });

    const res = await fetch(OPENAI_TOKEN_URL, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: body.toString(),
      signal: AbortSignal.timeout(8000),
    });

    if (!res.ok) {
      throw new Error(`Refresh failed (${res.status})`);
    }

    const data = (await res.json()) as {
      access_token: string;
      refresh_token?: string;
      expires_in?: number;
    };

    const existing = this.db.getOAuthToken("chatgpt");
    this.db.saveOAuthToken({
      provider: "chatgpt",
      accessToken: data.access_token,
      refreshToken: data.refresh_token ?? refreshToken,
      expiresAt: data.expires_in ? Date.now() + data.expires_in * 1000 : undefined,
      clientId,
      email: existing?.email,
      updatedAt: new Date().toISOString(),
    });

    return data.access_token;
  }

  signOut(): void {
    this.db.deleteOAuthToken("chatgpt");
  }
}
