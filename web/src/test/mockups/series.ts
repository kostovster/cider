import type {
  EpisodeFileView,
  EpisodeHistoryView,
  EpisodeView,
  SeriesDetailView,
  SeriesView,
} from "@/lib/api";
import {
  makeEpisodeView,
  makeSeasonDetailView,
  makeSeriesDetailView,
  makeSeriesView,
} from "@/test/fixtures";
import { GB, localDay } from "@/test/mockups/measures";

// A drawn series row: title, network, seasons, files, episodes, missing, days to its next
// airing with that episode (none when nothing is announced), and its broadcast status.
type MockupSeriesRow = readonly [
  title: string,
  network: string,
  seasons: number,
  files: number,
  episodes: number,
  missing: number,
  next: readonly [days: number, season: number, episode: number] | null,
  status: "continuing" | "ended",
];

const SERIES_ROWS: readonly MockupSeriesRow[] = [
  ["MobLand", "Paramount+", 2, 4, 20, 3, [2, 2, 9], "continuing"],
  ["Tulsa King", "Paramount+", 4, 31, 38, 2, [2, 4, 5], "continuing"],
  ["The Altruists", "Netflix", 1, 6, 8, 0, [8, 1, 7], "continuing"],
  ["Blade Runner 2099", "Prime Video", 1, 2, 10, 0, [11, 1, 3], "continuing"],
  ["South Park", "Comedy Central", 29, 6, 333, 1, [14, 29, 6], "continuing"],
  ["The Rookie", "ABC", 9, 0, 2, 0, [20, 9, 3], "continuing"],
  ["Ahsoka", "Disney+", 2, 8, 16, 3, null, "continuing"],
  ["Neuromancer", "Apple TV", 1, 0, 10, 0, [24, 1, 1], "continuing"],
  ["A Knight of the Seven Kingdoms", "HBO", 1, 6, 6, 0, null, "continuing"],
  ["Alien: Earth", "FX", 1, 8, 8, 0, null, "continuing"],
  ["Andor", "Disney+", 2, 24, 24, 0, null, "ended"],
  ["Avatar: The Last Airbender", "Netflix", 2, 16, 16, 0, null, "continuing"],
];

// Beyond the drawn rows, so the lenses count All 43, Monitored 16 and Not monitored 27.
const MORE_MONITORED_SERIES = ["Severance", "Slow Horses", "The Bear", "Shrinking"] as const;
const UNMONITORED_SERIES = [
  "Abbott Elementary",
  "Barry",
  "Better Call Saul",
  "Black Mirror",
  "Bluey",
  "Bosch",
  "Breaking Bad",
  "Chernobyl",
  "Dark",
  "Fargo",
  "Fleabag",
  "Hacks",
  "Industry",
  "Mr. Robot",
  "Mindhunter",
  "Ozark",
  "Reservation Dogs",
  "Succession",
  "Ted Lasso",
  "The Americans",
  "The Expanse",
  "The Leftovers",
  "The Wire",
  "True Detective",
  "Twin Peaks",
  "Veep",
  "Yellowjackets",
] as const;

// The R2-03 series list: the drawn rows, then the rest of its 43 series; dates count from `now`.
export function makeSeriesListMockup(now: Date): SeriesView[] {
  const drawn = SERIES_ROWS.map(
    ([title, network, seasons, files, episodes, missing, next, status], i): SeriesView =>
      makeSeriesView({
        id: i + 1,
        title,
        network,
        status,
        year: 2025,
        tvdb_id: 400_000 + i,
        tmdb_id: 200_000 + i,
        season_count: seasons,
        downloaded_episodes: files,
        total_episodes: episodes,
        missing_episodes: missing,
        state: missing > 0 ? "missing" : next === null ? "available" : "upcoming",
        next_airing:
          next === null
            ? null
            : {
                at: localDay(now, { days: next[0], hours: 21 }),
                season_number: next[1],
                episode_number: next[2],
              },
        added_at: localDay(now, { days: -30 - i }),
      }),
  );
  const more = [...MORE_MONITORED_SERIES, ...UNMONITORED_SERIES].map((title, i) =>
    makeSeriesView({
      id: 100 + i,
      title,
      network: "Netflix",
      monitored: i < MORE_MONITORED_SERIES.length,
      year: 2015 + (i % 10),
      tvdb_id: 410_000 + i,
      tmdb_id: 210_000 + i,
      season_count: 1 + (i % 5),
      downloaded_episodes: 10,
      total_episodes: i === 0 ? 20 : 10,
      // Severance is the eighth series with an episode coming, past the drawn rows.
      state: i === 0 ? "upcoming" : "available",
      status: i === 0 ? "continuing" : "ended",
      next_airing:
        i === 0
          ? { at: localDay(now, { days: 40, hours: 21 }), season_number: 3, episode_number: 1 }
          : null,
      added_at: localDay(now, { days: -120 - i }),
    }),
  );
  return [...drawn, ...more];
}

// A drawn season 2 episode: title, days from now it aired (or airs), size in GB when filed.
type MockupEpisode = readonly [title: string, days: number, gb: number | null];

const MOBLAND_SEASON_2: readonly MockupEpisode[] = [
  ["I Wanna Be Your Dog", -54, null],
  ["Song 2", -47, null],
  ["Bonzo Goes to Bitburg", -40, null],
  ["Blank Curtain", -33, null],
  ["Birdland", -26, 2.9],
  ["A Different Corner", -19, 1.7],
  ["Ace of Spades", -12, 2.1],
  ["We Don't Talk Anymore", -5, 3.2],
  ["Nervous Breakdown", 2, null],
  ["Episode 10", 9, null],
];

// The drawn history's four rows (event, episode id, days ago, release or imported file, as
// served); 75 earlier ones follow.
const MOBLAND_HISTORY: readonly (readonly [string, number, number, string])[] = [
  [
    "imported",
    208,
    5,
    "/library/tv/MobLand/Season 02/MobLand - S02E08 - We Don't Talk Anymore WEBDL-1080p.mkv",
  ],
  ["grabbed", 208, 5, "MobLand S02E08 We Dont Talk Anymore 1080p AMZN WEB-DL DDP5 1 H 264-RAWR"],
  [
    "imported",
    207,
    11,
    "/library/tv/MobLand/Season 02/MobLand - S02E07 - Ace of Spades WEBDL-1080p.mkv",
  ],
  ["grabbed", 207, 11, "MobLand S02E07 Ace of Spades 1080P AMZN WEB-DL DDP5.1. X265 POOTLED"],
];

function mobLandSeason2(now: Date): EpisodeView[] {
  return MOBLAND_SEASON_2.map(([title, days, gb], i) => {
    const number = i + 1;
    const filed = gb !== null;
    return makeEpisodeView({
      id: 200 + number,
      series_id: 1,
      season_id: 2,
      number,
      title,
      aired_at: localDay(now, { days, hours: 21 }),
      monitored: days > 0,
      has_file: filed,
      size_bytes: filed ? Math.round(gb * GB) : null,
      quality: filed ? "WebDl1080p" : null,
      best_quality_reached: filed,
      removal:
        number <= 4
          ? {
              at: localDay(now, { days: days + 3 }),
              quality: number === 4 ? "WebDl1080p" : null,
              after_watching: true,
            }
          : null,
      state: filed ? "available" : days > 0 ? "upcoming" : "missing",
    });
  });
}

// The R2-04 series page, which R2-05 and R2-07 open over: MobLand's two seasons (season 1 searched next as a pack), its 20 episodes, one file per filed episode and 79 history rows; dates count from `now`.
export function makeMobLandMockup(now: Date = new Date()): {
  detail: SeriesDetailView;
  episodes: EpisodeView[];
  files: EpisodeFileView[];
  history: EpisodeHistoryView[];
} {
  const season1 = Array.from({ length: 10 }, (_, i) =>
    makeEpisodeView({
      id: 101 + i,
      series_id: 1,
      season_id: 1,
      number: i + 1,
      title: `Episode ${i + 1}`,
      aired_at: localDay(now, { days: -400 + 7 * i, hours: 21 }),
      monitored: i >= 7,
      state: "missing",
    }),
  );
  const season2 = mobLandSeason2(now);
  const detail = makeSeriesDetailView({
    series: makeSeriesView({
      title: "MobLand",
      year: 2025,
      network: "Paramount+",
      status: "continuing",
      tvdb_id: 448_501,
      tmdb_id: 247_718,
      path: "/library/tv/MobLand",
      season_count: 2,
      total_episodes: 20,
      downloaded_episodes: 4,
      missing_episodes: 3,
      next_airing: {
        at: localDay(now, { days: 2, hours: 21 }),
        season_number: 2,
        episode_number: 9,
      },
      state: "missing",
    }),
    new_seasons: { monitored: true, season_number: 3 },
    seasons: [
      makeSeasonDetailView({
        id: 1,
        number: 1,
        total_episodes: 10,
        downloaded_episodes: 0,
        state: "missing",
        pack_fallback: true,
      }),
      makeSeasonDetailView({
        id: 2,
        number: 2,
        total_episodes: 10,
        downloaded_episodes: 4,
        state: "upcoming",
      }),
    ],
  });
  const files = season2
    .filter((episode) => episode.has_file)
    .map((episode, i): EpisodeFileView => ({
      episode_ids: [episode.id],
      id: i + 1,
      imported_at: localDay(now, { days: -20 }),
      path: `/library/tv/MobLand/Season 02/MobLand - S02E0${episode.number} - ${episode.title ?? ""} WEBDL-1080p.mkv`,
      quality: "WebDl1080p",
      size_bytes: episode.size_bytes ?? 0,
    }));
  const drawn = MOBLAND_HISTORY.map(
    ([event, episodeId, daysAgo, release], i): EpisodeHistoryView => ({
      id: i + 1,
      episode_id: episodeId,
      event,
      created_at: localDay(now, { days: -daysAgo, hours: 4 }),
      quality: null,
      release_title: release,
    }),
  );
  const earlier = Array.from({ length: 75 }, (_, i): EpisodeHistoryView => ({
    id: 10 + i,
    episode_id: 201 + (i % 6),
    event: i % 2 === 0 ? "imported" : "grabbed",
    created_at: localDay(now, { days: -20 - i }),
    quality: "WebDl1080p",
    release_title: null,
  }));
  return { detail, episodes: [...season1, ...season2], files, history: [...drawn, ...earlier] };
}
