import type { ArtistView } from "@/lib/api";
import { makeArtist } from "@/test/fixtures";

// A drawn artist: album count, monitored albums, and missing albums among them.
type MockupArtist = readonly [name: string, albums: number, monitored: number, missing: number];

// The 02-music-artists rows, in the order the mockup draws them.
const MOCKUP_ARTISTS: readonly MockupArtist[] = [
  ["The 2 Bears", 8, 8, 1],
  ["20syl", 7, 7, 0],
  ["6th Borough Project", 3, 0, 0],
  ["Actraiser", 3, 0, 0],
  ["Adam F", 3, 0, 0],
  ["Akshin Alizadeh", 3, 0, 0],
  ["Alaska & Paradox", 2, 0, 0],
  ["All Good Funk Alliance", 3, 0, 0],
  ["The Allergies", 10, 0, 0],
  ["Alligatorz", 1, 1, 0],
  ["AllttA", 16, 16, 0],
  ["Andy Caldwell", 4, 4, 0],
  ["Aquanote", 1, 1, 0],
  ["Aquarius", 2, 2, 0],
  ["Art Department", 3, 3, 0],
  ["Artemis", 3, 3, 0],
  ["ARTEMIS", 4, 0, 0],
  ["Axel Boman", 4, 0, 0],
  ["Azari & III", 3, 3, 0],
  // The 02-music-missing groups. 194 missing albums across 106 artists leave room for
  // only 94 in the six drawn groups, so the smaller ones hold fewer than drawn.
  ["Sun Ra", 60, 41, 41],
  ["Blu", 35, 28, 28],
  ["Johnny Clarke", 12, 9, 9],
  ["Paco Moreno", 8, 6, 6],
  ["Little Feat", 14, 5, 5],
  ["Röyksopp", 9, 5, 5],
];

// The drawn missing albums, by title.
const MOCKUP_MISSING: Readonly<Record<string, readonly string[]>> = {
  "Sun Ra": ["Astro Black", "Lanquidity", "Space Is the Place"],
  Blu: ["Afrika", "Bad News", "Good to Be Home"],
  "Johnny Clarke": ["Authorized Version", "None Shall Escape"],
  "Paco Moreno": ["No Problemo", "Tom Selleck"],
  "Little Feat": ["Dixie Chicken", "Feats Don't Fail Me Now"],
  Röyksopp: ["Junior", "Melody A.M.", "The Understanding"],
};

const FILLER_WORDS = [
  "Bassline",
  "Cassette",
  "Delta",
  "Echo",
  "Folk",
  "Groove",
  "Harbor",
  "Indigo",
  "Jade",
  "Kinetic",
  "Lumen",
  "Motif",
  "Nova",
  "Orbit",
  "Pulse",
  "Quartz",
  "Rhythm",
  "Static",
  "Tempo",
  "Unison",
  "Velvet",
  "Wave",
  "Xylo",
  "Yard",
  "Zenith",
] as const;
const FILLER_KINDS = ["Ensemble", "Collective", "Quartet", "Trio", "Orchestra", "Club"] as const;

// 409 artists: 280 monitored (106 of them missing an album), 129 not; 2,539
// albums: 698 monitored, 194 of them missing.
const FILLER_MISSING = 99;
const FILLER_COMPLETE = 165;
const FILLER_UNMONITORED = 120;
const FILLER_UNMONITORED_ALBUMS = 8;
const FILLER_EXTRA_ALBUMS = 802;
const FILLER_EXTRA_MONITORED = 28;

function fillerName(i: number): string {
  const word = FILLER_WORDS[i % FILLER_WORDS.length] ?? "";
  const kind = FILLER_KINDS[Math.floor(i / FILLER_WORDS.length) % FILLER_KINDS.length] ?? "";
  const round = Math.floor(i / (FILLER_WORDS.length * FILLER_KINDS.length));
  return round === 0 ? `${word} ${kind}` : `${word} ${kind} ${round + 1}`;
}

function fillerArtists(): MockupArtist[] {
  const monitored = FILLER_MISSING + FILLER_COMPLETE;
  const extra = (i: number) =>
    Math.floor(FILLER_EXTRA_ALBUMS / monitored) + (i < FILLER_EXTRA_ALBUMS % monitored ? 1 : 0);
  return [
    ...Array.from({ length: monitored }, (_, i): MockupArtist => {
      const kept = 2 + (i < FILLER_EXTRA_MONITORED ? 1 : 0);
      return [fillerName(i), kept + extra(i), kept, i < FILLER_MISSING ? 1 : 0];
    }),
    ...Array.from({ length: FILLER_UNMONITORED }, (_, i): MockupArtist => [
      fillerName(monitored + i),
      FILLER_UNMONITORED_ALBUMS,
      0,
      0,
    ]),
  ];
}

// The 02 music mockups' library: 409 artists (Missing 106, Monitored 280, Not monitored 129) and 2,539 albums (Missing 194 across 106 artists), with the drawn artist rows and missing groups. A monitored artist holds its monitored albums but the missing ones; one not monitored holds all but one of its albums, every fourth such artist one of them in part.
export function makeMusicMockup(): ArtistView[] {
  return [...MOCKUP_ARTISTS, ...fillerArtists()].map(([name, count, monitored, missing], i) => {
    const id = i + 1;
    const drawn = MOCKUP_MISSING[name] ?? [];
    const held = monitored > 0 ? monitored - missing : count - 1;
    return makeArtist({
      id,
      name,
      sort_name: name.replace(/^The /, ""),
      mb_id: null,
      album_count: count,
      monitored_album_count: monitored,
      held_album_count: held,
      complete_album_count: monitored > 0 || i % 4 > 0 ? held : held - 1,
      missing_albums: Array.from({ length: missing }, (_, j) => ({
        id: id * 100 + j,
        title: drawn[j] ?? `${name} LP ${j + 1}`,
        missing_tracks: 1 + (j % 12),
      })),
      monitored: monitored > 0,
      state: missing > 0 ? "missing" : "available",
    });
  });
}
