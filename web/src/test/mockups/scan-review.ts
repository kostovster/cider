import type { components } from "@/types/api.gen";
import { makeReviewCandidate, makeReviewItem, makeReviewPage } from "@/test/fixtures";

type Schemas = components["schemas"];

const MB = 1_000_000;

const MUSHROOM_JAZZ_TRACKS = [
  ["Bosha Nova", 22.5],
  ["Remember Me", 18.7],
  ["Get This", 29.7],
  ["Pick Me Up", 19.8],
  ["Gibby Music", 37.0],
  ["Midnight Calling", 26.0],
  ["Midnight Calling (Fly Amanita mix)", 15.7],
  ["If We Lose Our Way", 37.7],
  ["In Hale", 43.7],
  ["Warm Chill", 31.6],
  ["Music Use It", 28.1],
  ["Longevity", 23.9],
] as const;

// The two causes the scan review mockup's refused Adopt names, each with the server's sentence.
const TITLE_DISAGREES = "the title disagrees with the track at this disc and number";
const NO_TRACK_AT_NUMBER =
  "the album has no track at this disc and number, and none to relocate it to";
const MUSHROOM_JAZZ_SENTENCES = {
  title_disagrees: TITLE_DISAGREES,
  no_slot: NO_TRACK_AT_NUMBER,
} as const;

function mushroomJazzCause(i: number): keyof typeof MUSHROOM_JAZZ_SENTENCES {
  return i === MUSHROOM_JAZZ_TRACKS.length - 1 ? "no_slot" : "title_disagrees";
}

const MUSHROOM_JAZZ_FILES: Schemas["ReviewFileView"][] = MUSHROOM_JAZZ_TRACKS.map(
  ([title, mb], i) => ({
    name: `Mark Farina - Mushroom Jazz - ${String(i + 1).padStart(2, "0")} - ${title}.m4a`,
    size_bytes: Math.round(mb * MB),
    format: "M4A",
    tags: { album: "Mushroom Jazz", artist: "Mark Farina", disc: 1, track: i + 1, length_ms: null },
    refusal: mushroomJazzCause(i),
  }),
);

const MATCHES_ALL: Schemas["MatchWhy"] = { artist: "matches", title: "matches", year: "matches" };

function mockupAlbum(
  id: number,
  artist: string,
  album: string,
  year: number,
  score: number,
  file: Schemas["ReviewFileView"],
): { item: Schemas["ReviewItemView"]; files: Schemas["ReviewFilesView"] } {
  return {
    item: makeReviewItem({
      id,
      media_type: "music",
      path: `/music/${artist}/${album}`,
      parsed_guess: { artist, album },
      created_at: 1_762_990_000 + id,
      folder: { file_count: 1, size_bytes: file.size_bytes, formats: [file.format] },
      candidates: [
        makeReviewCandidate({
          id: `mbid:${id}:rg`,
          title: album.replace(/ \(.*\)$/, ""),
          artist,
          year,
          poster_url: null,
          release_type: "Album",
          score,
          why: MATCHES_ALL,
        }),
      ],
    }),
    files: { files: [file], more: 0 },
  };
}

// The scan review mockup's five folders, oldest first, each with its files: Mushroom Jazz refused today at 09:14 for its top candidate, then four one-file albums.
export function makeScanReviewMockup(nowMs: number): {
  page: Schemas["ReviewPage"];
  files: ReadonlyMap<number, Schemas["ReviewFilesView"]>;
} {
  const refusedAt = new Date(nowMs);
  refusedAt.setHours(9, 14, 0, 0);
  const mushroomJazz = makeReviewItem({
    id: 101,
    media_type: "music",
    path: "/music/Mark Farina/Mushroom Jazz (1996)",
    parsed_guess: { artist: "Mark Farina", album: "Mushroom Jazz", album_year: 1996 },
    created_at: 1_762_990_000,
    folder: {
      file_count: MUSHROOM_JAZZ_FILES.length,
      size_bytes: MUSHROOM_JAZZ_FILES.reduce((sum, file) => sum + file.size_bytes, 0),
      formats: ["M4A"],
    },
    candidates: [
      makeReviewCandidate({
        id: "mbid:farina:mj1",
        title: "Mushroom Jazz",
        artist: "Mark Farina",
        year: 1996,
        poster_url: null,
        release_type: "Album",
        score: 0.92,
        why: MATCHES_ALL,
      }),
      makeReviewCandidate({
        id: "mbid:farina:mj2",
        title: "Mushroom Jazz 2",
        artist: "Mark Farina",
        year: 1998,
        poster_url: null,
        release_type: "Album",
        score: 0.41,
        why: { artist: "matches", title: "differs", year: "differs" },
      }),
    ],
    last_refusal: {
      candidate_id: "mbid:farina:mj1",
      message:
        "no file in the folder was recorded on the chosen album: " +
        `${TITLE_DISAGREES} (11 files): "${MUSHROOM_JAZZ_FILES[0]?.name ?? ""}", ` +
        `"${MUSHROOM_JAZZ_FILES[1]?.name ?? ""}", "${MUSHROOM_JAZZ_FILES[2]?.name ?? ""}" and 8 more; ` +
        `${NO_TRACK_AT_NUMBER} (1 file): "${MUSHROOM_JAZZ_FILES[11]?.name ?? ""}"`,
      refused_at: Math.floor(refusedAt.getTime() / 1000),
      files: MUSHROOM_JAZZ_FILES.map((file, i) => {
        const cause = mushroomJazzCause(i);
        return { file: file.name, reason: MUSHROOM_JAZZ_SENTENCES[cause], cause };
      }),
      retryable: false,
    },
  });
  const albums = [
    mockupAlbum(213, "Electro Deluxe", "Home", 2013, 0.94, {
      name: "Electro Deluxe - Devil (20Syl Remix) [Bonus Track].mp3",
      size_bytes: 9_508_321,
      format: "MP3",
      tags: { album: "Home", artist: "20syl", disc: 2, track: 2, length_ms: null },
      refusal: null,
    }),
    mockupAlbum(214, "Gregory Porter", "Liquid Spirit", 2013, 0.96, {
      name: "Gregory Porter - Liquid Spirit (20syl Remix).mp3",
      size_bytes: 8_371_361,
      format: "MP3",
      tags: {
        album: "Liquid Spirit",
        artist: "Gregory Porter",
        disc: 1,
        track: 18,
        length_ms: 208_000,
      },
      refusal: null,
    }),
    mockupAlbum(215, "Grödash", "Crème 2 la crème (Summertape)", 2014, 0.88, {
      name: "Grödash - Crème 2 la crème.mp3",
      size_bytes: 9_706_189,
      format: "MP3",
      tags: { album: "Crème 2 la crème", artist: "Grödash", disc: 1, track: 1, length_ms: 194_000 },
      refusal: null,
    }),
    mockupAlbum(221, "Yael Naïm", "Older", 2015, 0.95, {
      name: "Yael Naïm - Older.mp3",
      size_bytes: 7_134_451,
      format: "MP3",
      tags: { album: "Older", artist: "Yael Naïm", disc: 1, track: 1, length_ms: 236_000 },
      refusal: null,
    }),
  ];
  const files = new Map<number, Schemas["ReviewFilesView"]>([
    [mushroomJazz.id, { files: MUSHROOM_JAZZ_FILES, more: 0 }],
    ...albums.map(({ item, files: listed }) => [item.id, listed] as const),
  ]);
  return {
    page: makeReviewPage({
      items: [mushroomJazz, ...albums.map(({ item }) => item)],
      limit: 200,
    }),
    files,
  };
}

// The R3-05 running scan: movies and series wait on a TMDB key while music scans.
export function makeScanRunningMockup(): Schemas["ScanStatusView"] {
  return {
    state: "running",
    total_seen: 1312,
    confident: 1288,
    needs_review: 19,
    no_match: 5,
    tidied_albums: 0,
    named_songs: 0,
    naming: null,
    deferred: 14,
    waiting_on: "a TMDB API key",
    started_at: 1_763_052_420,
    finished_at: null,
    error: null,
    updated_at: 1_763_052_780,
    roots: [
      {
        path: "/movies",
        media_type: "movies",
        walk: { phase: "waiting", waiting_for: "tmdb_api_key" },
        done: 0,
        total: 49,
      },
      {
        path: "/tv",
        media_type: "tv",
        walk: { phase: "waiting", waiting_for: "tmdb_api_key" },
        done: 0,
        total: 50,
      },
      { path: "/music", media_type: "music", walk: { phase: "scanning" }, done: 1312, total: 3101 },
    ],
  };
}
