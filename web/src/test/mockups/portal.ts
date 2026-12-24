import type {
  MeResponse,
  MovieCardView,
  RequestView,
  SeriesBrowseDetailView,
  SeriesCardView,
} from "@/lib/requestApi";
import {
  makeEpisodesReady,
  makeMeResponse,
  makeMovieCard,
  makeRequestView,
  makeSeriesBrowseDetail,
  makeSeriesCard,
} from "@/test/fixtures";

// R2-17's requester, drawn by the initial "O".
export const PORTAL_USER: MeResponse = makeMeResponse({ id: 4, username: "owen" });

// R2-17's trending movies, each in the state the Browse grid draws under it.
export function makePortalTrendingMovies(): MovieCardView[] {
  const movie = (overrides: Partial<MovieCardView>) =>
    makeMovieCard({ poster_url: null, requestable: false, year: 2026, ...overrides });
  return [
    movie({ tmdb_id: 101, title: "Wild Horse Nine", state: "requested", requested_by_me: true }),
    movie({ tmdb_id: 102, title: "Wildwood", state: "downloading", download_progress: 0.62 }),
    movie({ tmdb_id: 103, title: "Ali G: Who Iz I?", state: "have" }),
    movie({ tmdb_id: 104, title: "Klara and the Sun", state: "requested" }),
  ];
}

// R2-17's trending series, each in the state the Browse grid draws under it.
export function makePortalTrendingSeries(): SeriesCardView[] {
  const series = (overrides: Partial<SeriesCardView>) =>
    makeSeriesCard({ poster_url: null, requestable: false, ...overrides });
  return [
    series({
      tvdb_id: 201,
      tmdb_id: 301,
      title: "MobLand",
      year: 2025,
      state: "partial",
      episodes: makeEpisodesReady(8, 9),
    }),
    series({
      tvdb_id: 202,
      tmdb_id: 302,
      title: "Alien: Earth",
      year: 2025,
      state: "have",
      episodes: makeEpisodesReady(8, 8),
    }),
    series({ tvdb_id: 203, tmdb_id: 303, title: "The Altruists", year: 2026, state: "requested" }),
    series({
      tvdb_id: 204,
      tmdb_id: 304,
      title: "The Rookie",
      year: 2018,
      state: "missing",
      requestable: true,
    }),
    series({
      tvdb_id: 205,
      tmdb_id: 305,
      title: "Blade Runner 2099",
      year: 2026,
      state: "missing",
      requestable: true,
    }),
    series({
      tvdb_id: 206,
      tmdb_id: 306,
      title: "Andor",
      year: 2022,
      state: "downloading",
      download_progress: 0.18,
    }),
    series({
      tvdb_id: 207,
      tmdb_id: 307,
      title: "Tulsa King",
      year: 2022,
      state: "have",
      episodes: makeEpisodesReady(29, 29),
    }),
    series({ tvdb_id: 208, tmdb_id: 308, title: "Neuromancer", year: 2026, state: "requested" }),
  ];
}

const ROOKIE_EPISODES = [20, 20, 14, 22, 22, 10, 18, 9];

// R2-17's title page: The Rookie, not in the library, eight seasons and 135 episodes.
export function makeRookieDetail(
  overrides: Partial<SeriesBrowseDetailView> = {},
): SeriesBrowseDetailView {
  return makeSeriesBrowseDetail({
    tvdb_id: 204,
    tmdb_id: 304,
    title: "The Rookie",
    year: 2018,
    network: "ABC",
    genres: ["Drama", "Crime"],
    overview:
      "At 40, John Nolan joins the LAPD as its oldest rookie, and his new bosses expect him to wash out.",
    poster_url: null,
    backdrop_url: null,
    status: "continuing",
    season_states: [
      {
        number: 0,
        episode_count: 4,
        episodes: null,
        requested: false,
        wanted: false,
        requestable: true,
      },
      ...ROOKIE_EPISODES.map((episodes, index) => ({
        number: index + 1,
        episode_count: episodes,
        episodes: null,
        requested: false,
        wanted: false,
        requestable: true,
      })),
    ],
    season_count: 8,
    episode_count: 135,
    ...overrides,
  });
}

// R2-17's My requests: three on the way, two in the library.
export function makePortalRequests(): RequestView[] {
  const request = (overrides: Partial<RequestView>) =>
    makeRequestView({ poster_url: null, year: 2026, status: "approved", ...overrides });
  return [
    request({
      id: 11,
      title: "Wildwood",
      tmdb_id: 102,
      created_at: 1_762_600_000,
      progress: { kind: "downloading", progress: 0.62 },
    }),
    request({
      id: 12,
      title: "Wild Horse Nine",
      tmdb_id: 101,
      created_at: 1_762_500_000,
      progress: { kind: "waiting_for_release", release: "digital", on: "2026-12-03T00:00:00Z" },
    }),
    request({
      id: 13,
      title: "Street Fighter",
      tmdb_id: 105,
      created_at: 1_762_400_000,
      progress: { kind: "waiting_for_release", release: null, on: null },
    }),
    request({
      id: 14,
      title: "Ali G: Who Iz I?",
      tmdb_id: 103,
      status: "completed",
      created_at: 1_761_000_000,
      progress: { kind: "available", since: "2026-11-02T10:00:00Z" },
    }),
    request({
      id: 15,
      kind: "series",
      title: "Avatar: The Last Airbender",
      year: 2024,
      tmdb_id: null,
      tvdb_id: 209,
      status: "completed",
      created_at: 1_760_000_000,
      progress: { kind: "episodes", ...makeEpisodesReady(16, 16), download_progress: null },
    }),
  ];
}
