//! Track identity: the key every story, fact sheet and chat thread is stored under.

use regex::Regex;
use std::sync::LazyLock;

static SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s*[-–—]\s*(\d{4}\s*)?(remaster(?:ed)?|live(?:\s+at\b.*)?|mono|stereo|single\s+version|radio\s+edit|album\s+version|deluxe(?:\s+edition)?|bonus\s+track).*$").unwrap()
});
static FEAT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s*[\(\[]\s*(?:feat\.?|ft\.?|with)\s+[^\)\]]+[\)\]]").unwrap()
});
static EDITION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s*[\(\[]\s*(\d{4}\s*)?(?:remaster(?:ed)?|deluxe(?:\s+edition)?|mono|stereo|radio\s+edit|single\s+version)[^\)\]]*[\)\]]").unwrap()
});
static MULTI_SPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s{2,}").unwrap());
static ARTIST_SPLIT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*,\s*").unwrap());

/// Strips edition noise ("- 2011 Remaster", "(feat. X)", "(Deluxe)") from a title.
pub fn normalize_track_title(title: &str) -> String {
    let s = SUFFIX_RE.replace(title, "");
    let s = FEAT_RE.replace_all(&s, "");
    let s = EDITION_RE.replace_all(&s, "");
    let s = MULTI_SPACE_RE.replace_all(&s, " ");
    let trimmed = s.trim();
    if trimmed.is_empty() {
        title.trim().to_string()
    } else {
        trimmed.to_string()
    }
}

/// `primary artist::clean title`, lowercased.
pub fn make_track_key(artist: &str, title: &str) -> String {
    let primary = ARTIST_SPLIT_RE
        .split(artist)
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| artist.trim());
    format!(
        "{}::{}",
        primary.to_lowercase(),
        normalize_track_title(title).to_lowercase()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_edition_noise_and_featured_artists() {
        assert_eq!(normalize_track_title("Heroes - 2017 Remaster"), "Heroes");
        assert_eq!(normalize_track_title("Song (feat. Someone)"), "Song");
        assert_eq!(normalize_track_title("Song [Deluxe Edition]"), "Song");
        assert_eq!(normalize_track_title("Song - Live at Wembley 1986"), "Song");
        assert_eq!(normalize_track_title("晴天"), "晴天");
    }

    #[test]
    fn keys_on_primary_artist_and_clean_title() {
        assert_eq!(
            make_track_key("Daft Punk, Pharrell Williams", "Get Lucky - Radio Edit"),
            "daft punk::get lucky"
        );
        assert_eq!(make_track_key("Airplay", "Cryin' All Night"), "airplay::cryin' all night");
    }
}
