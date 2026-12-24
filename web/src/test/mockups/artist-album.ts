import type {
  AcquisitionStatusView,
  AlbumDetailView,
  ArtistDetailView,
  HistoryLineView,
  TrackFileView,
} from "@/lib/api";
import {
  makeAcquisitionStatus,
  makeAlbum,
  makeAlbumDetail,
  makeArtist,
  makeArtistDetail,
  makeTrackFileAggregate,
  makeTrackView,
} from "@/test/fixtures";
import { DAY_SECS } from "@/test/mockups/measures";

const BEARS_ID = 1;
const BEARS = "The 2 Bears";
const LOOK_AROUND_ID = 105;

// A drawn release: title, type, year, tracks, tracks with a file.
type MockupRelease = readonly [
  title: string,
  type: string,
  year: number,
  tracks: number,
  have: number,
];

const BEARS_RELEASES: readonly MockupRelease[] = [
  ["Be Strong", "Album", 2012, 24, 24],
  ["The Night Is Young", "Album", 2014, 12, 12],
  ["Curious Nature Remixes", "Ep", 2011, 5, 5],
  ["Be Strong (Remixes)", "Ep", 2012, 3, 3],
  ["The Todd Terry Mixes", "Ep", 2012, 4, 4],
  ["Take a Look Around (Remixes)", "Single", 2012, 5, 4],
  ["Warm & Easy", "Single", 2012, 5, 5],
  ["Angel (Touch Me)", "Single", 2014, 5, 5],
];

const BEARS_BIO =
  'The 2 Bears are a British musical duo formed in 2009, composed of Joe Goddard and Raf Rundell. The duo produces original material amalgamating various styles, including 2-step, house, and soul, and also hosts a radio show on Ministry of Sound Radio entitled Follow the Bears. Critics offer various descriptions of The 2 Bears\' sound, including "pop-hip-house", "liquid-bmore-house-step" and "rave-garage".';

const BEARS_LOOK_AROUND_RELEASE = "The 2 Bears - Take a Look Around (Remixes) [2012] [MP3 320]";

function historyLine(
  albumId: number,
  event: string,
  release: string | null,
  tracks: number,
  daysAgo: number,
): HistoryLineView {
  return {
    album_id: albumId,
    event,
    release_title: release,
    note: null,
    track_count: tracks,
    at: new Date(Date.now() - daysAgo * DAY_SECS * 1000).toISOString(),
  };
}

// The 03 artist mockup: The 2 Bears, 8 releases, 7 complete, one single missing a track, and its History lines of the last weeks.
export function makeArtistPageMockup(): ArtistDetailView {
  const albums = BEARS_RELEASES.map(([title, type, year, tracks, have], i) =>
    makeAlbum({
      id: 100 + i,
      artist_id: BEARS_ID,
      title,
      release_type: type,
      released_at: `${year}-06-01T00:00:00Z`,
      track_count: tracks,
      have_track_count: have,
      state: have < tracks ? "missing" : "available",
    }),
  );
  return makeArtistDetail({
    artist: makeArtist({
      id: BEARS_ID,
      name: BEARS,
      sort_name: "2 Bears",
      album_count: albums.length,
      monitored_album_count: albums.length,
      state: "missing",
      path: "/music/The 2 Bears",
    }),
    albums,
    complete_album_count: 7,
    track_total: 63,
    genres: ["House"],
    country: "GB",
    history: [
      historyLine(LOOK_AROUND_ID, "imported", null, 4, 2),
      historyLine(LOOK_AROUND_ID, "grabbed", BEARS_LOOK_AROUND_RELEASE, 5, 2.1),
      historyLine(100, "imported", null, 24, 40),
      historyLine(100, "failed", "The 2 Bears - Be Strong (2012) FLAC", 24, 43),
    ],
    bio: BEARS_BIO,
    bio_source_url: "https://en.wikipedia.org/wiki/The_2_Bears",
  });
}

// A drawn track: title, length in seconds, size in bytes (none for the missing track 1).
type MockupTrack = readonly [title: string, secs: number, bytes: number | null];

const LOOK_AROUND_TRACKS: readonly MockupTrack[] = [
  ["Take a Look Around", 316, null],
  ["Take a Look Around (The 2 Bears vs. House of House remix)", 415, 16_800_000],
  ["Take a Look Around (The Wild Geese Swedger dub)", 430, 17_500_000],
  ["Take a Look Around (The Wild Geese Totally Swedged Out)", 410, 16_600_000],
  ["Take a Look Around (Caze Nove mix)", 400, 16_200_000],
];

const LOOK_AROUND_FOLDER = "/music/The 2 Bears/Take a Look Around (Remixes) (2012)";

// The 03 album mockup: Take a Look Around (Remixes), 4 of 5 tracks with an MP3 each, track 1 missing; its files, and the history and last search `now` dates.
export function makeAlbumPageMockup(now: Date): {
  detail: AlbumDetailView;
  files: TrackFileView[];
  acquisition: AcquisitionStatusView;
} {
  const tracks = LOOK_AROUND_TRACKS.map(([title, secs, bytes], i) =>
    makeTrackView({
      id: 500 + i,
      number: i + 1,
      title,
      duration_ms: secs * 1000,
      has_file: bytes !== null,
      state: bytes === null ? "missing" : "available",
    }),
  );
  const imported = new Date(now.getTime() - 270 * DAY_SECS * 1000).toISOString();
  const searched = new Date(now.getTime() - 6 * DAY_SECS * 1000).toISOString();
  const files = LOOK_AROUND_TRACKS.flatMap(([title, , bytes], i) =>
    bytes === null
      ? []
      : [
          {
            id: 900 + i,
            track_id: 500 + i,
            track_number: i + 1,
            track_title: title,
            path: `${LOOK_AROUND_FOLDER}/0${i + 1} - ${title}.mp3`,
            size_bytes: bytes,
            quality: "Mp3_320",
            imported_at: imported,
            grabbed_alone: false,
          },
        ],
  );
  const history: HistoryLineView[] = [
    {
      album_id: LOOK_AROUND_ID,
      event: "imported",
      release_title: null,
      note: null,
      track_count: files.length,
      at: imported,
    },
  ];
  const album = makeArtistPageMockup().albums[LOOK_AROUND_ID - 100];
  return {
    detail: makeAlbumDetail({
      album: { ...makeAlbum(), ...album, id: LOOK_AROUND_ID },
      artist_id: BEARS_ID,
      artist_name: BEARS,
      tracks,
      history,
      files: makeTrackFileAggregate({
        track_file_count: files.length,
        quality: "Mp3_320",
        total_size_bytes: files.reduce((sum, file) => sum + file.size_bytes, 0),
        latest_imported_at: imported,
      }),
    }),
    files,
    acquisition: makeAcquisitionStatus({
      last_search_at: searched,
      next_search_at: new Date(now.getTime() + DAY_SECS * 1000).toISOString(),
      search_tier: "daily",
      last_outcome: { since: searched, season_pack: false, result: { reason: "no_results" } },
    }),
  };
}
