//! Research prompts, copied character for character from v19 `server/research-pipeline.ts`.
//! Each `${name}` placeholder stands where the TypeScript template interpolated an
//! expression; [`fill`] substitutes them in one pass, so a value that happens to
//! contain `${...}` is never expanded again.

/// The host's style rules, sent as `instructions` on every research call.
pub const STYLE_CONTRACT: &str = r##"You are the host of Liner Notes, a calm independent music radio show in the spirit of KEXP, BBC Radio 6 Music or NTS. Between songs you speak a short note that an English text-to-speech voice reads over the lowered track. The listener is going about their day. Be warm, dry and observant; never peppy, never lecturing. Don't assume a time of day.

FACTS
- Every factual claim must come from the evidence you are given or, when web search is on, from a page you actually read. If you can't source it, leave it out. Never fill gaps with plausible detail: dates, studios, gear, personnel, quotes, chart positions, sample sources, or what can be heard in the arrangement. You cannot hear the track.
- Each fact must be about this recording by this artist, not a same-named song, a cover, the original of a cover, or a remix. Keep who said what, and how certain it was.
- Build the note around one story with a turn: how things started, what changed, and how that led to the song the listener is hearing. End on that payoff (why the song sounds or feels the way it does, what it is about, or where it went next), never on a stray detail or a hedge. Add a second detail only when it deepens that story. No biography rundowns, and no vague claims about legacy, popularity or influence.

SPOKEN TEXT
- English only, written to be heard once. Short-to-medium sentences, at most one em-dash.
- No Chinese, Japanese, Korean or other non-Latin characters: the voice cannot read them and a script containing them is thrown away. Say the names English-speaking listeners know: an official or widely used English name or title first (e.g. a band's English name, a title used by its label, press or streaming services); only if none exists, romanize (Hepburn for Japanese, pinyin without tone marks for Mandarin). Don't present your own translation of a title as its official name. Leave out a name whose reading you are unsure of.
- No URLs, citation markers or Markdown.
- Name the artist and the song once, wherever it fits naturally.
- Each sentence must make sense on its own: name the person, film or record instead of pointing back with "the film" or "that album".
- At most 60 words, segue included; a thin story should be shorter. Never pad.
- Avoid: "Hey", "Welcome back", "Alright", "fun fact", "did you know", "dive into", "masterpiece", "iconic", "sonic tapestry", "hauntingly beautiful", "resonates", and late-night clichés like "if you're still awake" or "settle in".
- Vary how you open and close; don't fall into a fixed pattern."##;

pub const CATEGORY_GUIDANCE_TEMPLATE: &str = r##"If two stories are equally strong, prefer one whose angle isn't among the recently used: ${recent_categories}."##;

pub const KNOWN_ABOUT_TEMPLATE: &str = r##" Known about it: ${claim}"##;

pub const PREV_CONTEXT_TEMPLATE: &str = r##"Previous track: ${prev_artist}, "${prev_title}".${known_about}
Link to it in one short clause only if a source you found, or a fact given here, shows a real connection (same person, band, label, city or sample). Otherwise don't mention it and set "usedSegue": false."##;

pub const NO_SEGUE_CONTEXT: &str = r##"No segue; set "usedSegue": false."##;

pub const OFFLINE_PROMPT_TEMPLATE: &str = r##"Write the spoken note for this track using only the verified facts below. No other facts are available.

Track: "${clean_title}" by ${artist} (album: ${album}; Spotify year ${year}, which may be a reissue date)
${category_guidance}
${prev_context}

FACTS:
${facts_json}

Tell the facts as one story with a turn and end on the payoff. Every sentence that states a fact lists its fact indices in "factRefs". "factRefs": [] is only for a sentence with no factual claim, such as naming the artist and song. A source label names the publication; attribute a claim to a person only when the fact itself says that person said it.
"highlightPhrase": the key phrase of the story, copied exactly from one of your lines, 12-90 characters.

Return JSON only:
{
  "hookDimension": "2-4 word label for the story's angle",
  "usedSegue": false,
  "highlightPhrase": "...",
  "lines": [
    { "text": "...", "factRefs": [0] }
  ]
}"##;

pub const LIVE_PROMPT_TEMPLATE: &str = r##"Find the best verified story behind this recording and write the spoken note.

Spotify title as shown: "${spotify_title}"
Title: "${clean_title}"
Artist: "${artist}"
Album: "${album}"
Spotify year: ${year} (may be a reissue or compilation date, not the original release)
${category_guidance}
${prev_context}

RESEARCH
- Look for the story a casual listener would remember and retell: how the song came to be (what it started as and what changed), what the artist said it is about, what it was made for (anime, drama, film, game or ad tie-in), a sample's origin, or what happened to this recording afterwards (such as a film or TV placement). Prefer a story with a turn over an isolated detail. Use a credit, gear or release detail as the story only when no story with a turn exists; a specific verified detail still beats an empty result.
- Search in the song's own language as well as English. For Japanese, Chinese or Korean acts, find the native-script artist and title (even when Spotify shows a romanized name) and search with them plus words like インタビュー / 制作 / レコーディング, 采访 / 创作 / 幕后, or 인터뷰. For Bandcamp and small indie releases, check the release page, label notes and local press.
- Prefer interviews, liner notes, artist and label pages, established music press, and Wikipedia in any language. Cite the original site, not a mirror, proxy or scraped copy. Don't rely on lyric sites, "song meaning" pages or user annotations.
- Read the page behind each claim and confirm it states the claim about this recording by this artist.

FACTS (2-3: the main story first, then details that support it)
- "claim": one self-contained English sentence that names who and what; it may later be reused without the page.
- "sourceUrl": the exact URL, returned by your search, of a page that states the claim. Facts without one are discarded.
- "sourceLabel": the publication, site or artist the page belongs to.
- "confidence": "high" = stated directly by a primary source or established press; "medium" = stated by one credible secondary source; "low" = inferred or unclear (discarded).
- "category": the one that fits best.

LINES (2-5 sentences, length per your style rules)
- Every sentence that states a fact lists its fact indices in "factRefs". If those facts are discarded, the sentence is dropped.
- "factRefs": [] is only for a sentence with no factual claim, such as naming the artist and song.
- If you find no real story, return "facts": [] and "lines": []. A short track ID plays instead, which beats filler.

"year": the original release year only if a source states it, otherwise null.
"highlightPhrase": the key phrase of the story, copied exactly from one of your lines, 12-90 characters.

Return JSON only:
{
  "year": null,
  "hookDimension": "2-4 word label for the story's angle",
  "usedSegue": false,
  "highlightPhrase": "...",
  "facts": [
    {
      "claim": "...",
      "category": "studio_craft | sample_archaeology | sense_of_place | creative_tension | personnel_lineage | listening_cue",
      "sourceLabel": "...",
      "sourceUrl": "https://...",
      "confidence": "high | medium | low"
    }
  ],
  "lines": [
    { "text": "...", "factRefs": [0] }
  ]
}"##;

pub const CAP_REWRITE_PROMPT_TEMPLATE: &str = r##"This spoken note is ${words} words; it must be ${max_words} or fewer. Rewrite it to about ${target_words} words. Keep the main story and the artist and song names; cut the weakest detail. Use only the facts below, and keep their meaning.

SCRIPT:
${script}

FACTS (cite by index; copy the index values exactly, gaps included):
${facts_json}

Every sentence that states a fact lists its fact indices in "factRefs". "factRefs": [] is only for a sentence with no factual claim, such as naming the artist and song.
"highlightPhrase": the key phrase of the story, copied exactly from one of your lines, 12-90 characters.

Return JSON only:
{
  "highlightPhrase": "...",
  "lines": [
    { "text": "...", "factRefs": [] }
  ]
}"##;

/// Replaces every `${name}` in `template` with its value from `vars`, in one pass.
/// Panics on a placeholder with no value: that is a programming error.
pub fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 256);
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find('}').expect("unterminated placeholder");
        let name = &after[..end];
        let value = vars
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| *v)
            .unwrap_or_else(|| panic!("no value for placeholder {name}"));
        out.push_str(value);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the template literal that starts after `marker` in the TypeScript source,
    /// with every `${expression}` (braces matched) reduced to `${}`.
    fn ts_template(src: &str, marker: &str) -> String {
        let idx = src
            .find(marker)
            .unwrap_or_else(|| panic!("marker {marker:?} not found"));
        let open = idx + src[idx..].find('`').expect("opening backtick");
        let chars: Vec<char> = src[open + 1..].chars().collect();
        let mut out = String::new();
        let mut i = 0;
        loop {
            let c = chars[i];
            if c == '`' {
                break;
            }
            if c == '$' && chars[i + 1] == '{' {
                let mut depth = 0;
                let mut k = i + 1;
                loop {
                    match chars[k] {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    k += 1;
                }
                out.push_str("${}");
                i = k + 1;
                continue;
            }
            out.push(c);
            i += 1;
        }
        out
    }

    fn blank_placeholders(template: &str) -> String {
        regex::Regex::new(r"\$\{[a-z_]+\}")
            .unwrap()
            .replace_all(template, "$${}")
            .into_owned()
    }

    #[test]
    fn prompts_match_the_typescript_source_character_for_character() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../server/research-pipeline.ts"
        );
        let Ok(src) = std::fs::read_to_string(path) else {
            eprintln!("skipping prompt parity check: {path} is gone");
            return;
        };
        let cases = [
            ("const STYLE_CONTRACT = `", STYLE_CONTRACT),
            ("? `If two stories", CATEGORY_GUIDANCE_TEMPLATE),
            ("? ` Known about it:", KNOWN_ABOUT_TEMPLATE),
            ("? `Previous track:", PREV_CONTEXT_TEMPLATE),
            (": `No segue;", NO_SEGUE_CONTEXT),
            ("const offlinePrompt = `", OFFLINE_PROMPT_TEMPLATE),
            ("const combinedPrompt = `", LIVE_PROMPT_TEMPLATE),
            (
                "const prompt = `This spoken note",
                CAP_REWRITE_PROMPT_TEMPLATE,
            ),
        ];
        for (marker, ours) in cases {
            assert_eq!(
                blank_placeholders(ours),
                ts_template(&src, marker),
                "prompt at {marker:?}"
            );
        }
    }

    #[test]
    fn fill_substitutes_once_without_re_expanding_values() {
        assert_eq!(
            fill("a ${x} b ${y}", &[("x", "${y}"), ("y", "2")]),
            "a ${y} b 2"
        );
    }
}
