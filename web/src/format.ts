/** Display helpers shared by the story card and the onboarding demo card. */

export function formatClock(sec: number): string {
  const s = Math.max(0, Math.round(sec));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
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

export function formatShortSourceLabel(rawLabel: string, url?: string): string {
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

export function cleanDisplayMeta(raw: string): string {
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

/** "Artist · Album (Year)", as far as each is known. */
export function trackSubtitle(track: { artist: string; album?: string | null; year?: number | null }): string {
  return (
    track.artist +
    (track.album ? ` · ${cleanDisplayMeta(track.album)}` : "") +
    (track.year ? ` (${track.year})` : "")
  );
}
