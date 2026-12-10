import { copyFileSync, existsSync, mkdirSync } from "node:fs";
import path from "node:path";
import type { BroadcastNote } from "../shared/types.js";
import { makeTrackKey, type SidebandDB } from "./db.js";

export function seedVerifiedShowcase(
  db: SidebandDB,
  audioDir: string,
  workspaceAuditionsDir: string
): BroadcastNote[] {
  mkdirSync(audioDir, { recursive: true });

  const copyAudio = (filename: string): string | undefined => {
    const srcMp3 = path.join(workspaceAuditionsDir, `${filename}.mp3`);
    const srcWav = path.join(workspaceAuditionsDir, `${filename}.wav`);
    const dstMp3 = path.join(audioDir, `${filename}.mp3`);
    const dstWav = path.join(audioDir, `${filename}.wav`);
    if (existsSync(srcMp3) && !existsSync(dstMp3)) copyFileSync(srcMp3, dstMp3);
    if (existsSync(srcWav) && !existsSync(dstWav)) copyFileSync(srcWav, dstWav);
    return existsSync(dstMp3) ? `/audio/${encodeURIComponent(`${filename}.mp3`)}` : undefined;
  };

  const seeded: BroadcastNote[] = [
    {
      id: "seed-01-talking-heads",
      trackKey: makeTrackKey("Talking Heads", "This Must Be the Place (Naive Melody)"),
      track: {
        id: "seed:talking-heads:naive-melody",
        name: "This Must Be the Place (Naive Melody)",
        artist: "Talking Heads",
        album: "Speaking in Tongues",
        year: 1983,
        durationSec: 296,
        nativeSubtitle: "Blank Tapes NYC · 1983",
      },
      tier: "A",
      hookDimension: "Studio Craft & Creative Tension",
      script:
        'Before this track had a title, Talking Heads just called it "Naive Melody." In the studio, they swapped instruments on purpose so nobody could lean on muscle memory—bassist Tina Weymouth picked up rhythm guitar, Jerry Harrison played the bassline on a Prophet-5 synth. Out of that deliberate clumsiness, David Byrne wrote his first straight-faced love song. No irony, no twist. Just "This Must Be the Place."',
      highlightPhrase: "swapped instruments on purpose so nobody could lean on muscle memory",
      verifiedFacts: [
        {
          claim:
            "Basic tracks for Speaking in Tongues (1983) were recorded at Blank Tapes in NYC; the band deliberately swapped instruments so nobody could rely on muscle memory (Tina Weymouth on guitar, Jerry Harrison on Prophet-5 synth bass).",
          category: "studio_craft",
          sourceLabel: "Discogs / Wikipedia — Speaking in Tongues",
          confidence: "high",
        },
        {
          claim:
            'Working title was "Naive Melody"; David Byrne described it in the Stop Making Sense self-interview as his first honest love song without irony or a twist.',
          category: "creative_tension",
          sourceLabel: "Stop Making Sense Self-Interview (David Byrne)",
          confidence: "high",
        },
      ],
      voiceId: "fish_adrian",
      audioUrl: copyAudio("track-01-talking-heads-bm_george"),
      audioDurationSec: 25.38,
      accentPalette: ["#7a4320", "#3b2c44", "#20333b"],
      sourceMode: "seeded_verified",
      createdAt: "2026-12-07T10:00:00.000Z",
    },
    {
      id: "seed-02-omnipotent-youth-society",
      trackKey: makeTrackKey(
        "Omnipotent Youth Society",
        "Kill the One from Shijiazhuang"
      ),
      track: {
        id: "seed:oys:shijiazhuang",
        name: "Kill the One from Shijiazhuang",
        artist: "Omnipotent Youth Society",
        album: "Omnipotent Youth Society",
        year: 2010,
        durationSec: 344,
        nativeSubtitle: "万能青年旅店 · 杀死那个石家庄人 · Hebei",
      },
      tier: "A",
      hookDimension: "Sense of Place & Active Listening Cue",
      script:
        "Out of Shijiazhuang—an industrial city in northern China better known for pharmaceutical plants than indie rock. Omnipotent Youth Society spent fourteen years together before putting this on their 2010 debut. It opens at six in the evening, a worker changing out of his factory uniform while an entire generation's certainty quietly unravels. Give it a minute, and wait for the trumpet to cut through.",
      highlightPhrase: "Give it a minute, and wait for the trumpet to cut through.",
      verifiedFacts: [
        {
          claim:
            "Formed in Shijiazhuang, Hebei in 1996 (originally as The Nico, renamed 2002) and released their self-titled debut in November 2010.",
          category: "sense_of_place",
          sourceLabel: "The World of Chinese",
          confidence: "high",
        },
        {
          claim:
            "Bassist/lyricist Ji Geng opens the song at 6 p.m. with a worker changing out of a pharmaceutical-factory uniform amid 1990s state-enterprise layoffs; Shi Li's trumpet drives the defining arrangement turn.",
          category: "listening_cue",
          sourceLabel: "Sixth Tone — Shijiazhuang Profile",
          confidence: "high",
        },
      ],
      voiceId: "fish_adrian",
      audioUrl: copyAudio("track-02-omnipotent-youth-society-bm_george"),
      audioDurationSec: 26.15,
      accentPalette: ["#2a4959", "#4b4135", "#1b2832"],
      sourceMode: "seeded_verified",
      createdAt: "2026-12-07T10:05:00.000Z",
    },
    {
      id: "seed-03-burial-archangel",
      trackKey: makeTrackKey("Burial", "Archangel"),
      track: {
        id: "seed:burial:archangel",
        name: "Archangel",
        artist: "Burial",
        album: "Untrue",
        year: 2007,
        durationSec: 238,
        nativeSubtitle: "Hyperdub · South London",
      },
      tier: "A",
      hookDimension: "Production Craft & Sample Archaeology",
      script:
        'Burial didn\'t make this on a standard studio grid. He dragged every drum hit by eye in Sound Forge, an old waveform editor—once telling The Wire he knew a beat was right when it looked like a fishbone. That bruised vocal hook is Ray J\'s "One Wish," pitched and sliced beyond recognition, drifting over textures pulled from Metal Gear Solid. From 2007\'s Untrue, Burial, "Archangel."',
      highlightPhrase: "knew a beat was right when it looked like a fishbone",
      verifiedFacts: [
        {
          claim:
            "Produced inside Sony Sound Forge (an audio waveform editor without a conventional DAW grid); Burial placed drum hits visually by eye.",
          category: "studio_craft",
          sourceLabel: "The Wire — Mark Fisher Interview",
          confidence: "high",
        },
        {
          claim:
            'Vocal refrain is heavily pitch-shifted and sliced from Ray J\'s 2005 ballad "One Wish", layered over textures inspired by Metal Gear Solid.',
          category: "sample_archaeology",
          sourceLabel: "MusicRadar / Songfacts — Untrue Notes",
          confidence: "high",
        },
      ],
      voiceId: "fish_adrian",
      audioUrl: copyAudio("track-03-burial-archangel-bm_george"),
      audioDurationSec: 25.32,
      accentPalette: ["#2d3861", "#1f4752", "#3a2540"],
      sourceMode: "seeded_verified",
      createdAt: "2026-12-07T10:10:00.000Z",
    },
    {
      id: "seed-04-portishead-glory-box",
      trackKey: makeTrackKey("Portishead", "Glory Box"),
      track: {
        id: "seed:portishead:glory-box",
        name: "Glory Box",
        artist: "Portishead",
        album: "Dummy",
        year: 1994,
        durationSec: 306,
        nativeSubtitle: "Go! Discs · Bristol",
      },
      tier: "A",
      hookDimension: "Continuity Bridge & Sample Archaeology",
      segueFrom: "Burial — Archangel (2007)",
      script:
        'That was Burial, pulling static and rain out of South London in 2007. Stepping back thirteen years to Bristol, where Geoff Barrow lifted the spine of this next one from a trashed, sun-warped vinyl copy of Isaac Hayes—the exact same loop Tricky was cutting up across town. Portishead actually argued with their label not to release it as a single. Barrow later joked they lost the argument, but they bought houses. Portishead, "Glory Box."',
      highlightPhrase: "lost the argument, but they bought houses",
      verifiedFacts: [
        {
          claim:
            'Anchored by Isaac Hayes\'s 1971 "Ike\'s Rap II" (Black Moses), lifted by Geoff Barrow from a trashed, thin, sun-warped vinyl copy.',
          category: "sample_archaeology",
          sourceLabel: "Story of Song — Geoff Barrow on Dummy",
          confidence: "high",
        },
        {
          claim:
            'Fellow Bristol artist Tricky independently used the exact same loop on "Hell Is Round the Corner" (1995). Portishead argued against releasing "Glory Box" as a single; Barrow later joked: "We lost the argument really. But we bought houses."',
          category: "creative_tension",
          sourceLabel: "909 Originals / Wikipedia — Glory Box",
          confidence: "high",
        },
      ],
      voiceId: "fish_adrian",
      audioUrl: copyAudio("track-04-portishead-glory-box-segue-bm_george"),
      audioDurationSec: 27.35,
      accentPalette: ["#6e462d", "#283952", "#3d2229"],
      sourceMode: "seeded_verified",
      createdAt: "2026-12-07T10:15:00.000Z",
    },
  ];

  for (const note of seeded) {
    if (!db.getFactSheet(note.trackKey)) {
      db.saveFactSheet({
        trackKey: note.trackKey,
        artist: note.track.artist,
        title: note.track.name,
        album: note.track.album,
        facts: note.verifiedFacts,
        updatedAt: note.createdAt,
      });
    }
    if (!db.getBroadcastById(note.id)) {
      db.saveBroadcast(note);
    }
  }

  return seeded;
}
